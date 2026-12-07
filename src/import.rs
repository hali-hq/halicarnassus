//! Importing conversations from other apps as threads (see
//! `docs/design/importers.md`).
//!
//! An *importer* is a plugin that declares the `importer` capability. It
//! knows one or more other apps' stores (Claude Code's transcripts, Claude
//! Desktop's sessions, T3 Code's database, …). The host drives it through its
//! `call` export:
//!
//! - `import.list []`: say what you can import. The plugin answers with
//!   `import-offer(offers, complete)`, as often as it likes while it looks.
//! - `import.load [id]`: hand offer `id` over. The plugin answers with
//!   `import-deliver(id, conversation)`, and the host makes it a thread.
//!
//! Both answer at once and report back later, so an importer can read big
//! files over several calls or wait for a process (`sqlite3`, say).
//!
//! The conversation names the agent session to carry on (a Claude Code
//! session id and the config folder it's in, or a provider plugin's
//! session), and its transcript as provider-neutral items. The thread's
//! first message forks that session (`--fork-session`), so the original is
//! never written to: the other app can keep using it.
//!
//! A window that lists what can be imported (`hal.import`'s) reads it all
//! with `importable`, asks for a fresh look with `import-refresh` and starts
//! an import with `import-conversation`. State is process-wide, like the
//! provider plugins' (`agent::plugins`): host functions get only `&App`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

use gpui::{App, AppContext as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    agent::TurnResult,
    app_state,
    plugins::{
        config::UiConfig,
        registry::{self, PluginRegistry},
        runtime::t,
    },
    thread::{ItemKind, SubStatus, SubStep, ToolCall, ToolOutput},
    ui::tool_summary,
};

/// The capability that makes a plugin an importer.
pub const CAPABILITY: &str = "importer";

/// The most offers kept from one importer.
const MAX_OFFERS: usize = 20_000;

// ---- What importers send ------------------------------------------------------------

/// Something an importer can import: one conversation, listed before it's read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Offer {
    /// The importer's id for it (what `import.load` gets).
    pub id: String,
    /// The app it's from ("Claude Code", "T3 Code"), for grouping.
    pub source: String,
    pub title: String,
    /// The start of its first message.
    pub preview: String,
    /// The folder it ran in.
    pub cwd: String,
    /// Unix seconds; 0 if unknown.
    pub created: u64,
    pub updated: u64,
    /// The agent session it continues, if it has one: an offer whose
    /// session a thread already has (the app's own) isn't listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// More to show beside it (its size, the model, …).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// A conversation, delivered: what the thread is made from.
#[derive(Debug, Deserialize)]
pub struct Conversation {
    #[serde(default)]
    pub title: Option<String>,
    /// The folder it ran in: the thread runs there too, so its session
    /// resumes where it was written.
    pub cwd: PathBuf,
    /// Where to carry on if `cwd` is gone (the repository a deleted
    /// worktree was of, say).
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// Unix seconds.
    #[serde(default)]
    pub created: Option<u64>,
    #[serde(default)]
    pub updated: Option<u64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// The agent provider plugin that carries it on (`hal.codex`); none for
    /// Claude Code.
    #[serde(default)]
    pub provider: Option<String>,
    /// The provider's session to carry on from. None: the transcript is all
    /// there is, and the thread's first message starts a new session.
    #[serde(default)]
    pub session: Option<String>,
    /// For a Claude Code session: the config folder its transcript is in.
    #[serde(default)]
    pub claude_config_dir: Option<PathBuf>,
    /// The transcript, as [`ImportItem`]s. Kinds the host doesn't know are
    /// skipped, so a newer SDK can send more.
    #[serde(default)]
    pub items: Vec<Value>,
}

/// One transcript entry of a [`Conversation`].
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum ImportItem {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        #[serde(default)]
        id: String,
        name: String,
        #[serde(default)]
        input: Value,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        error: bool,
        /// What a subagent (Agent/Task) did, as [`ImportStep`]s.
        #[serde(default)]
        subagent: Vec<Value>,
        /// For AskUserQuestion: (question, answer).
        #[serde(default)]
        answers: Option<Vec<(String, String)>>,
    },
    Notice {
        text: String,
        #[serde(default)]
        error: bool,
    },
    TurnEnd {
        #[serde(default)]
        error: bool,
        #[serde(default)]
        subtype: Option<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        cost_usd: Option<f64>,
        #[serde(default)]
        output_tokens: Option<u64>,
    },
}

/// One step of a subagent's work under its tool call.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum ImportStep {
    Text {
        text: String,
    },
    Tool {
        #[serde(default)]
        id: String,
        name: String,
        #[serde(default)]
        input: Value,
        #[serde(default)]
        failed: bool,
    },
}

/// The transcript as thread items. `cwd` shortens paths in subagent steps'
/// summaries.
pub fn items(values: Vec<Value>, cwd: &Path) -> Vec<ItemKind> {
    let mut out = Vec::with_capacity(values.len());
    for (ix, value) in values.into_iter().enumerate() {
        let item = match serde_json::from_value::<ImportItem>(value) {
            Ok(item) => item,
            Err(err) => {
                log!("[import] skipped transcript entry {ix}: {err}");
                continue;
            }
        };
        out.push(match item {
            ImportItem::User { text } => ItemKind::User {
                text,
                attachments: Vec::new(),
                sender: None,
                meta: Default::default(),
            },
            ImportItem::Assistant { text } => ItemKind::Assistant { text, streaming: false },
            ImportItem::Thinking { text } => {
                ItemKind::Thinking { text, streaming: false, expanded: false }
            }
            ImportItem::Tool { id, name, input, output, error, subagent, answers } => {
                ItemKind::Tool(Box::new(ToolCall {
                    // Tool calls are found by id: give an unnamed one its own.
                    id: if id.is_empty() { format!("import-{ix}") } else { id },
                    name,
                    partial_input: String::new(),
                    input,
                    output: output.map(|content| ToolOutput { content, is_error: error }),
                    permission: None,
                    subagent: subagent.into_iter().filter_map(|v| step(v, cwd)).collect(),
                    answers,
                    expanded: false,
                }))
            }
            ImportItem::Notice { text, error } => ItemKind::Notice { text, error },
            ImportItem::TurnEnd { error, subtype, duration_ms, cost_usd, output_tokens } => {
                ItemKind::TurnEnd {
                    result: TurnResult {
                        is_error: error,
                        subtype: subtype
                            .unwrap_or_else(|| if error { "error" } else { "success" }.into()),
                        result: None,
                        cost_usd,
                        duration_ms,
                        output_tokens,
                    },
                    turn_cost: cost_usd,
                }
            }
        });
    }
    out
}

fn step(value: Value, cwd: &Path) -> Option<SubStep> {
    Some(match serde_json::from_value::<ImportStep>(value).ok()? {
        ImportStep::Text { text } => SubStep::Text(text),
        ImportStep::Tool { id, name, input, failed } => SubStep::Tool {
            summary: tool_summary(&name, &input, cwd),
            id,
            name,
            status: if failed { SubStatus::Failed } else { SubStatus::Done },
        },
    })
}

// ---- State ---------------------------------------------------------------------------

/// Where an imported thread came from (kept with it, so the offer shows as
/// imported and isn't imported twice).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOrigin {
    /// The importer plugin.
    pub plugin: String,
    /// Its offer id.
    pub id: String,
    /// The session it was imported from: the thread's own changes once it
    /// forks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// What one importer offers.
#[derive(Default)]
struct Offered {
    offers: Vec<Offer>,
    /// It said it has finished looking.
    complete: bool,
    /// Asked, and hasn't answered yet.
    asked: bool,
    /// Why `import.list` failed.
    error: Option<String>,
}

/// How an import is going.
#[derive(Clone, Debug)]
enum Load {
    /// Asked for (`import.load`), waiting for the importer to deliver it.
    Importing,
    /// Delivered, becoming a thread (see [`create`]): a second delivery
    /// isn't taken, so one offer makes one thread.
    Creating,
    Failed(String),
}

impl Load {
    /// Under way, as the importers' list shows it.
    fn under_way(&self) -> bool {
        matches!(self, Load::Importing | Load::Creating)
    }
}

static OFFERED: LazyLock<Mutex<BTreeMap<String, Offered>>> = LazyLock::new(Default::default);

/// Imports under way or failed, by (plugin, offer id). Done ones are
/// threads, found through their [`ImportOrigin`].
static LOADS: LazyLock<Mutex<HashMap<(String, String), Load>>> = LazyLock::new(Default::default);

fn lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The plugins that are importers now: (id, name).
fn importers(cx: &App) -> Vec<(String, String)> {
    let (Some(registry), Some(config)) =
        (cx.try_global::<PluginRegistry>(), cx.try_global::<UiConfig>())
    else {
        return Vec::new();
    };
    registry
        .manifests(config)
        .into_iter()
        .filter(|m| m.capabilities.iter().any(|c| c == CAPABILITY))
        .map(|m| (m.id.clone(), m.name.clone()))
        .collect()
}

// ---- Host functions -------------------------------------------------------------------

/// `import-offer`: what `plugin` can import.
pub fn offer(plugin: &str, offers: &str, complete: bool) -> Result<(), String> {
    let values: Vec<Value> = serde_json::from_str(offers)
        .map_err(|err| format!("Offers must be a JSON array: {err}"))?;
    let mut offers: Vec<Offer> = values
        .into_iter()
        .filter_map(|value| match serde_json::from_value::<Offer>(value) {
            Ok(offer) if !offer.id.is_empty() => Some(offer),
            Ok(_) => None,
            Err(err) => {
                plugin_log!(
                    plugin,
                    "[import] {plugin} offered something the app doesn't understand: {err}"
                );
                None
            }
        })
        .collect();
    offers.truncate(MAX_OFFERS);
    let mut offered = lock(&OFFERED);
    let entry = offered.entry(plugin.to_owned()).or_default();
    entry.offers = offers;
    entry.complete = complete;
    entry.asked = !complete;
    entry.error = None;
    Ok(())
}

/// `import-deliver`: `plugin`'s offer `id`, read, or why it couldn't be.
/// Returns what to make a thread of, or `None` when the importer couldn't
/// (recorded as failed). A conversation the host can't read fails too, and
/// is the importer's error to hear about, and so is one nobody asked for:
/// an importer needs no approval, so it only makes the threads the user
/// picked (`import-conversation`, which needs "threads").
pub fn deliver(
    plugin: &str,
    id: &str,
    conversation: Result<String, String>,
) -> Result<Option<Conversation>, String> {
    let asked =
        matches!(lock(&LOADS).get(&(plugin.to_owned(), id.to_owned())), Some(Load::Importing));
    if !asked {
        return Err(format!("Nobody asked to import “{id}”: wait for `import.load`."));
    }
    let json = match conversation {
        Ok(json) => json,
        Err(err) => {
            fail(plugin, id, err);
            return Ok(None);
        }
    };
    let conversation = serde_json::from_str::<Conversation>(&json)
        .map_err(|err| format!("Not a conversation the app can read: {err}"))
        .and_then(|c| match &c.session {
            // It names a file (`<session>.jsonl`) when the thread resumes.
            Some(s)
                if s.is_empty()
                    || !s.chars().all(|ch| ch.is_ascii_alphanumeric() || "-_.".contains(ch))
                    || s.contains("..") =>
            {
                Err(format!("“{s}” isn't a session id."))
            }
            _ => Ok(c),
        });
    let conversation = conversation.inspect_err(|err| fail(plugin, id, err.clone()))?;
    lock(&LOADS).insert((plugin.to_owned(), id.to_owned()), Load::Creating);
    Ok(Some(conversation))
}

fn fail(plugin: &str, id: &str, error: String) {
    plugin_log!(plugin, "[import] {plugin} couldn't import {id}: {error}");
    lock(&LOADS).insert((plugin.to_owned(), id.to_owned()), Load::Failed(error));
}

/// An offer of `plugin` as the host reports it.
#[derive(Serialize)]
struct Listed<'a> {
    #[serde(flatten)]
    offer: &'a Offer,
    /// The thread it was imported as, if it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    importing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
}

#[derive(Serialize)]
struct ListedImporter<'a> {
    plugin: String,
    name: String,
    /// Still looking (asked and not finished).
    looking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    offers: Vec<Listed<'a>>,
}

/// `importable`: every importer's offers, as JSON.
pub fn importable(cx: &App) -> String {
    // The threads imported already, and every session a thread has.
    let state = app_state::get(cx).read(cx);
    let mut by_origin: HashMap<(&str, &str), String> = HashMap::new();
    let mut sessions: HashSet<&str> = HashSet::new();
    for thread in state.all_threads() {
        let thread = thread.read(cx);
        if let Some(origin) = &thread.imported {
            by_origin.insert((&origin.plugin, &origin.id), thread.id.clone());
            sessions.extend(origin.session.as_deref());
        }
        sessions.extend(thread.session_id.as_deref());
    }
    let offered = lock(&OFFERED);
    let loads = lock(&LOADS);
    let importers: Vec<ListedImporter> = importers(cx)
        .into_iter()
        .map(|(plugin, name)| {
            let entry = offered.get(&plugin);
            let offers = entry
                .map(|e| {
                    e.offers
                        .iter()
                        // A session a thread has already (the app's own, or a
                        // fork of an import) isn't anything to import.
                        .filter(|offer| {
                            by_origin.contains_key(&(plugin.as_str(), offer.id.as_str()))
                                || offer.session.as_deref().is_none_or(|s| !sessions.contains(s))
                        })
                        .map(|offer| {
                            let thread =
                                by_origin.get(&(plugin.as_str(), offer.id.as_str())).cloned();
                            let load = loads.get(&(plugin.clone(), offer.id.clone()));
                            Listed {
                                offer,
                                importing: thread.is_none() && load.is_some_and(Load::under_way),
                                failed: match load {
                                    Some(Load::Failed(err)) if thread.is_none() => {
                                        Some(err.clone())
                                    }
                                    _ => None,
                                },
                                thread,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            ListedImporter {
                looking: entry.is_some_and(|e| e.asked),
                error: entry.and_then(|e| e.error.as_deref()),
                plugin,
                name,
                offers,
            }
        })
        .collect();
    serde_json::json!({ "importers": importers }).to_string()
}

// ---- Effects (applied after the calling plugin returns) --------------------------------

/// Calls from the host itself come from no thread, in the active thread's
/// folder (as `call-plugin`'s do).
fn caller(cx: &App) -> t::Caller {
    let state = app_state::get(cx).read(cx);
    let cwd = state
        .active_id(cx)
        .and_then(|id| state.thread(&id, cx))
        .map(|t| t.read(cx).cwd.display().to_string())
        .unwrap_or_default();
    t::Caller { plugin: None, thread: None, cwd }
}

/// Ask every importer what it can import.
pub fn refresh(cx: &mut App) {
    let caller = caller(cx);
    for (plugin, _) in importers(cx) {
        lock(&OFFERED).entry(plugin.clone()).or_default().asked = true;
        if let Err(err) = registry::call_method(&plugin, "import.list", &[], &caller, cx) {
            plugin_log!(plugin, "[import] {plugin} import.list: {err}");
            let mut offered = lock(&OFFERED);
            let entry = offered.entry(plugin).or_default();
            entry.asked = false;
            entry.error = Some(err);
        }
    }
}

/// Ask `plugin` for its offer `id`.
pub fn load(plugin: &str, id: &str, cx: &mut App) {
    let key = (plugin.to_owned(), id.to_owned());
    if lock(&LOADS).get(&key).is_some_and(Load::under_way) {
        return;
    }
    lock(&LOADS).insert(key, Load::Importing);
    if let Err(err) =
        registry::call_method(plugin, "import.load", &[id.to_owned()], &caller(cx), cx)
    {
        fail(plugin, id, err);
    }
}

/// Make `plugin`'s delivered offer `id` a thread, once the folder it carries
/// on in is found off the main thread (see [`app_state::import_folder`]).
pub fn create(plugin: &str, id: &str, conversation: Conversation, cx: &mut App) {
    let origin = ImportOrigin {
        plugin: plugin.to_owned(),
        id: id.to_owned(),
        session: conversation.session.clone(),
    };
    let fallback = app_state::get(cx).read(cx).projects.first().map(|p| p.path.clone());
    let (cwd, project) = (conversation.cwd.clone(), conversation.project.clone());
    let folder = cx.background_spawn(async move {
        app_state::import_folder(&cwd, project.as_deref(), fallback.as_deref())
    });
    cx.spawn(async move |cx| {
        let folder = folder.await;
        cx.update(|cx| {
            match folder {
                Ok(folder) if needs_guard_first(&conversation) => {
                    guard_then_import(origin, conversation, folder, cx);
                }
                Ok(folder) => import_now(origin, conversation, folder, cx),
                Err(err) => fail(&origin.plugin, &origin.id, err),
            }
            registry::bump_epoch(cx);
        });
    })
    .detach();
}

/// Whether `conversation` waits for its folder's account and the store
/// isn't marked as needing accounts yet: it must be, before its row is
/// saved, so an older build never resumes it from wherever it finds the
/// session. One whose folder's owner is known (`main`'s, nobody's,
/// another account's) binds at once and marks nothing (`Thread::imported`).
fn needs_guard_first(conversation: &Conversation) -> bool {
    use crate::{agent::accounts, thread::Thread};
    let Some(dir) = conversation.claude_config_dir.as_deref() else { return false };
    let provider = Thread::imported_provider(
        conversation.provider.clone().filter(|p| !p.is_empty()),
        conversation.model.as_deref().filter(|m| !m.trim().is_empty()),
    );
    Thread::import_waits_for_account(&provider, None, true)
        && accounts::owner_of_folder(&provider, dir) == accounts::Owner::Unknown
        && !accounts::guarded()
}

/// Write the store's guard off the main thread, then make the thread: an
/// import whose folder's owner isn't known yet. Its folder was found
/// first, so a failure there leaves no mark.
fn guard_then_import(
    origin: ImportOrigin,
    conversation: Conversation,
    folder: app_state::ImportFolder,
    cx: &mut App,
) {
    let written = cx.background_spawn(async { crate::store::database::require_accounts() });
    cx.spawn(async move |cx| {
        let written = written.await;
        cx.update(|cx| {
            match written {
                Ok(()) => {
                    crate::agent::accounts::guard_written();
                    import_now(origin, conversation, folder, cx);
                }
                Err(err) => fail(
                    &origin.plugin,
                    &origin.id,
                    format!("The app couldn't mark its store as needing accounts: {err:#}"),
                ),
            }
            registry::bump_epoch(cx);
        });
    })
    .detach();
}

/// Make `conversation` a thread in `folder`.
fn import_now(
    origin: ImportOrigin,
    conversation: Conversation,
    folder: app_state::ImportFolder,
    cx: &mut App,
) {
    let (plugin, id) = (origin.plugin.clone(), origin.id.clone());
    let thread = app_state::get(cx)
        .update(cx, |state, cx| state.import_thread(origin, conversation, folder, cx));
    plugin_log!(plugin, "[import] {plugin} {id} is thread {thread}");
    lock(&LOADS).remove(&(plugin, id));
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn transcript_entries_become_items() {
        let values = vec![
            json!({"kind": "user", "text": "hi"}),
            json!({"kind": "thinking", "text": "hmm"}),
            json!({"kind": "assistant", "text": "hello"}),
            json!({"kind": "tool", "id": "t1", "name": "Bash", "input": {"command": "ls"}, "output": "a\nb", "error": true}),
            json!({"kind": "tool", "name": "Agent", "input": {}, "subagent": [
                {"kind": "text", "text": "looking"},
                {"kind": "tool", "name": "Read", "input": {"file_path": "/p/src/x.rs"}, "failed": true},
                {"kind": "unknown"}
            ]}),
            json!({"kind": "notice", "text": "Compacted"}),
            json!({"kind": "turn-end", "duration_ms": 1200}),
            json!({"kind": "from-the-future", "text": "?"}),
        ];
        let items = items(values, Path::new("/p"));
        assert_eq!(items.len(), 7);
        assert!(matches!(&items[0], ItemKind::User { text, .. } if text == "hi"));
        assert!(
            matches!(&items[1], ItemKind::Thinking { text, streaming: false, .. } if text == "hmm")
        );
        assert!(
            matches!(&items[2], ItemKind::Assistant { text, streaming: false } if text == "hello")
        );
        let ItemKind::Tool(bash) = &items[3] else { panic!("not a tool") };
        assert_eq!(bash.id, "t1");
        assert!(bash.output.as_ref().is_some_and(|o| o.is_error && o.content == "a\nb"));
        let ItemKind::Tool(agent) = &items[4] else { panic!("not a tool") };
        assert_eq!(agent.id, "import-4");
        assert!(agent.output.is_none());
        assert_eq!(agent.subagent.len(), 2);
        assert!(matches!(
            &agent.subagent[1],
            SubStep::Tool { status: SubStatus::Failed, summary, .. } if summary == "src/x.rs"
        ));
        assert!(matches!(&items[5], ItemKind::Notice { error: false, .. }));
        assert!(matches!(
            &items[6],
            ItemKind::TurnEnd { result, .. } if result.duration_ms == Some(1200) && result.subtype == "success"
        ));
    }

    #[test]
    fn offers_replace_and_keep_what_they_dont_know() {
        offer(
            "test.importer",
            r#"[{"id": "a", "title": "A", "session": "s1", "new-field": 1}, {"title": "no id"}]"#,
            false,
        )
        .unwrap();
        {
            let offered = lock(&OFFERED);
            let entry = &offered["test.importer"];
            assert_eq!(entry.offers.len(), 1);
            assert_eq!(entry.offers[0].session.as_deref(), Some("s1"));
            assert!(entry.asked && !entry.complete);
        }
        offer("test.importer", "[]", true).unwrap();
        let offered = lock(&OFFERED);
        assert!(offered["test.importer"].offers.is_empty() && !offered["test.importer"].asked);
        assert!(offer("test.importer", "{}", true).is_err());
    }

    #[test]
    fn a_bad_delivery_fails_the_import() {
        let key = |id: &str| ("test.deliver".to_owned(), id.to_owned());
        let failed = |id: &str| matches!(lock(&LOADS).get(&key(id)), Some(Load::Failed(_)));
        let ask = |id: &str| lock(&LOADS).insert(key(id), Load::Importing);
        // Nobody asked for it: no thread, whatever it is.
        assert!(deliver("test.deliver", "unasked", Ok(r#"{"cwd": "/tmp"}"#.into())).is_err());
        assert!(!failed("unasked"));
        // One the host can't read: the importer hears why.
        ask("x");
        assert!(deliver("test.deliver", "x", Ok("{}".into())).is_err());
        assert!(failed("x"));
        // A session id that would reach outside the config folder.
        ask("bad-session");
        assert!(
            deliver(
                "test.deliver",
                "bad-session",
                Ok(r#"{"cwd": "/tmp", "session": "../../x"}"#.into())
            )
            .is_err()
        );
        assert!(failed("bad-session"));
        // One the importer couldn't read.
        ask("z");
        assert!(deliver("test.deliver", "z", Err("gone".into())).unwrap().is_none());
        assert!(failed("z"));
        ask("y");
        let conversation = deliver(
            "test.deliver",
            "y",
            Ok(r#"{"cwd": "/tmp", "session": "a-1", "items": []}"#.into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(conversation.cwd, Path::new("/tmp"));
        // Delivered: on its way to a thread, so a second delivery isn't taken.
        assert!(lock(&LOADS).get(&key("y")).is_some_and(Load::under_way));
        assert!(deliver("test.deliver", "y", Ok(r#"{"cwd": "/tmp"}"#.into())).is_err());
    }
}
