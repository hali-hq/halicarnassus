//! Importers: bring conversations from other apps (Claude Code, Claude
//! Desktop, T3 Code, …) in as threads.
//!
//! Add `.capability("importer")` to your manifest (it needs no approval),
//! and whatever reading the other app's store takes: `read-files`, or
//! `process` to run a tool such as `sqlite3`. Then answer the host's
//! requests, which come through your plugin's `call` (hand them to
//! [`Request::parse`]):
//!
//! - [`Request::List`]: say what you can import with [`offer`]. Looking may
//!   take a while: offer what you have as you go (`complete: false`), then
//!   all of it with `complete: true`.
//! - [`Request::Load`]: read that offer and hand it over with [`deliver`].
//!   The host makes it a thread.
//!
//! Answer each at once and do the work afterwards (on timers, or as a
//! process's output comes in): a call has a time limit.
//!
//! A [`Conversation`] names the agent session it continues, if any (a Claude
//! Code session id and its config folder, or a provider plugin's session),
//! so the thread carries on where it left off. Its first message forks that
//! session, so the other app's copy is never written to. Its transcript is
//! a list of [`Item`]s, which the thread shows as if it had happened there.
//!
//! ```ignore
//! fn call(&mut self, method: &str, args: Vec<String>, _: &Caller) -> Result<String, String> {
//!     match import::Request::parse(method, &args) {
//!         Some(Ok(import::Request::List)) => self.start_looking(),
//!         Some(Ok(import::Request::Load { id })) => self.start_loading(id),
//!         Some(Err(err)) => return Err(err),
//!         None => return Err(format!("unknown method {method}")),
//!     }
//!     Ok(String::new())
//! }
//! ```
//!
//! A window that lists what can be imported uses the other side:
//! [`importable`], [`refresh`] and [`import`].

use std::collections::BTreeMap;

use crate::{
    host,
    json::{Persist, Value},
    persist,
};

/// The capability that makes a plugin an importer.
pub const CAPABILITY: &str = "importer";

// ---- What you offer ---------------------------------------------------------------

/// A conversation you can import, listed before it's read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    /// Your id for it: what [`Request::Load`] gets. Keep it stable.
    pub id: String,
    /// The app it's from ("Claude Code", "T3 Code"), for grouping.
    pub source: String,
    /// What to call it in the list.
    pub title: String,
    /// The start of its first message.
    pub preview: String,
    /// The folder it ran in.
    pub cwd: String,
    /// Unix seconds; 0 if unknown.
    pub created: u64,
    /// When it last changed, in Unix seconds; 0 if unknown.
    pub updated: u64,
    /// The agent session it continues, if any: once a thread has that
    /// session (the app's own sessions, say), it isn't listed.
    pub session: Option<String>,
    /// Anything else worth showing beside it (its size, the model, …).
    pub detail: String,
}
persist!(Offer { id, source, title, preview, cwd, created, updated, session, detail });

/// Say what you can import, replacing what you offered before. `complete`
/// is false while you're still looking.
pub fn offer(offers: &[Offer], complete: bool) -> Result<(), String> {
    host::import_offer(&offers.to_vec().to_json().to_string(), complete)
}

// ---- What you deliver -------------------------------------------------------------

/// An offer, read: what the thread is made from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conversation {
    /// The thread's title; `None` or blank: none.
    pub title: Option<String>,
    /// The folder it ran in (absolute). The thread runs there too, so its
    /// session resumes where it was written.
    pub cwd: String,
    /// Where to carry on if `cwd` is gone (the repository a deleted
    /// worktree was of, say).
    pub project: Option<String>,
    /// Unix seconds.
    pub created: Option<u64>,
    /// When it last changed, in Unix seconds.
    pub updated: Option<u64>,
    /// The model the thread runs on (the provider's model value); `None`: the
    /// default.
    pub model: Option<String>,
    /// The model's effort level; `None`: the default.
    pub effort: Option<String>,
    /// The agent provider plugin that carries it on (`hal.codex`); `None`
    /// for Claude Code.
    pub provider: Option<String>,
    /// The provider's session to carry on from. `None`: the transcript is
    /// all there is, and the thread's first message starts a new session.
    pub session: Option<String>,
    /// For a Claude Code session: the config folder its transcript is in
    /// (`~/.claude`, or whatever `CLAUDE_CONFIG_DIR` was). Older apps read
    /// only this; send `session_state` too.
    pub claude_config_dir: Option<String>,
    /// The provider's own state for `session`, as its provider plugin
    /// keeps it (`agent::Event::SessionState`). For Claude Code:
    /// `{"config_dir": <the config folder>}`.
    pub session_state: Option<Value>,
    /// The transcript, oldest first.
    pub items: Vec<Item>,
}
persist!(Conversation {
    title,
    cwd,
    project,
    created,
    updated,
    model,
    effort,
    provider,
    session,
    claude_config_dir,
    session_state,
    items
});

/// One entry of a conversation's transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// What the user said.
    User(String),
    /// What the agent said (markdown).
    Assistant(String),
    /// The agent's thinking.
    Thinking(String),
    /// A tool call and how it went.
    Tool(Tool),
    /// Something that happened, not said by anyone ("Compacted").
    Notice {
        /// What happened.
        text: String,
        /// It reports an error.
        error: bool,
    },
    /// The end of a turn.
    TurnEnd(TurnEnd),
}

/// A tool call and how it went.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tool {
    /// Unique in the conversation (the agent's tool-use id).
    pub id: String,
    /// The agent's tool name (`Bash`, `Edit`, `mcp__server__tool`, …):
    /// Claude Code's names get their usual look.
    pub name: String,
    /// The tool's input (a JSON object).
    pub input: Value,
    /// Its result; `None` if it never finished.
    pub output: Option<String>,
    /// The result is an error.
    pub error: bool,
    /// For a subagent (Agent/Task): what it did.
    pub subagent: Vec<Step>,
    /// For AskUserQuestion: (question, answer).
    pub answers: Option<Vec<(String, String)>>,
}

/// One step of a subagent's work.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// What the subagent said.
    Text(String),
    /// A tool call it made.
    Tool {
        /// Unique in the conversation (the agent's tool-use id).
        id: String,
        /// The tool's name.
        name: String,
        /// The tool's input (a JSON object).
        input: Value,
        /// The call failed.
        failed: bool,
    },
}

/// How a turn ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnEnd {
    /// The turn failed.
    pub error: bool,
    /// The agent's word for how it ended (`success`, `error_during_execution`
    /// for an interrupted one, …).
    pub subtype: Option<String>,
    /// How long the turn took, in milliseconds.
    pub duration_ms: Option<u64>,
    /// What the turn cost, in US dollars.
    pub cost_usd: Option<f64>,
    /// Tokens the turn generated.
    pub output_tokens: Option<u64>,
}

fn object(kind: &str, fields: Vec<(&str, Value)>) -> Value {
    let mut map: BTreeMap<String, Value> =
        fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    map.insert("kind".into(), Value::String(kind.into()));
    Value::Object(map)
}

fn text(kind: &str, text: &str) -> Value {
    object(kind, vec![("text", text.to_owned().to_json())])
}

impl Persist for Item {
    fn to_json(&self) -> Value {
        match self {
            Item::User(t) => text("user", t),
            Item::Assistant(t) => text("assistant", t),
            Item::Thinking(t) => text("thinking", t),
            Item::Notice { text, error } => {
                object("notice", vec![("text", text.to_json()), ("error", error.to_json())])
            }
            Item::Tool(tool) => object(
                "tool",
                vec![
                    ("id", tool.id.to_json()),
                    ("name", tool.name.to_json()),
                    ("input", tool.input.clone()),
                    ("output", tool.output.to_json()),
                    ("error", tool.error.to_json()),
                    ("subagent", tool.subagent.to_json()),
                    ("answers", tool.answers.to_json()),
                ],
            ),
            Item::TurnEnd(end) => object(
                "turn-end",
                vec![
                    ("error", end.error.to_json()),
                    ("subtype", end.subtype.to_json()),
                    ("duration_ms", end.duration_ms.to_json()),
                    ("cost_usd", end.cost_usd.to_json()),
                    ("output_tokens", end.output_tokens.to_json()),
                ],
            ),
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let s = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let b = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let field = |key: &str| value.get(key).cloned().unwrap_or_default();
        Some(match value.get("kind")?.as_str()? {
            "user" => Item::User(s("text")?),
            "assistant" => Item::Assistant(s("text")?),
            "thinking" => Item::Thinking(s("text")?),
            "notice" => Item::Notice { text: s("text")?, error: b("error") },
            "tool" => Item::Tool(Tool {
                id: s("id").unwrap_or_default(),
                name: s("name")?,
                input: field("input"),
                output: s("output"),
                error: b("error"),
                subagent: Persist::from_json(&field("subagent")).unwrap_or_default(),
                answers: Persist::from_json(&field("answers")).flatten(),
            }),
            "turn-end" => Item::TurnEnd(TurnEnd {
                error: b("error"),
                subtype: s("subtype"),
                duration_ms: Persist::from_json(&field("duration_ms")).flatten(),
                cost_usd: Persist::from_json(&field("cost_usd")).flatten(),
                output_tokens: Persist::from_json(&field("output_tokens")).flatten(),
            }),
            _ => return None,
        })
    }
}

impl Persist for Step {
    fn to_json(&self) -> Value {
        match self {
            Step::Text(t) => text("text", t),
            Step::Tool { id, name, input, failed } => object(
                "tool",
                vec![
                    ("id", id.to_json()),
                    ("name", name.to_json()),
                    ("input", input.clone()),
                    ("failed", failed.to_json()),
                ],
            ),
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let s = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(match value.get("kind")?.as_str()? {
            "text" => Step::Text(s("text")?),
            "tool" => Step::Tool {
                id: s("id").unwrap_or_default(),
                name: s("name")?,
                input: value.get("input").cloned().unwrap_or_default(),
                failed: value.get("failed").and_then(Value::as_bool).unwrap_or(false),
            },
            _ => return None,
        })
    }
}

/// Hand over offer `id`: the conversation, or why it can't be imported
/// (shown beside the offer).
pub fn deliver(id: &str, conversation: Result<&Conversation, String>) -> Result<(), String> {
    match conversation {
        Ok(c) => host::import_deliver(id, Ok(&c.to_json().to_string())),
        Err(err) => host::import_deliver(id, Err(&err)),
    }
}

// ---- What the host asks -------------------------------------------------------------

/// A request from the host, through your plugin's `call`.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// `import.list`: say what you can import ([`offer`]).
    List,
    /// `import.load`: hand this offer over ([`deliver`]).
    Load {
        /// The offer's [`Offer::id`].
        id: String,
    },
}

impl Request {
    /// Read a `call`: `None` if it isn't an `import.*` method, an error if
    /// its arguments don't make sense.
    pub fn parse(method: &str, args: &[String]) -> Option<Result<Request, String>> {
        Some(match method {
            "import.list" => Ok(Request::List),
            "import.load" => args
                .first()
                .map(|id| Request::Load { id: id.clone() })
                .ok_or_else(|| "import.load: which offer?".to_owned()),
            _ => return None,
        })
    }
}

// ---- Listing and importing (an import window) -------------------------------------------

/// Everything the importers offer ([`importable`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Importable {
    /// The importers, with what each offers.
    pub importers: Vec<Importer>,
}
persist!(Importable { importers });

/// One importer and what it offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Importer {
    /// Its plugin id (for [`import`]).
    pub plugin: String,
    /// What to call it (its plugin's name).
    pub name: String,
    /// Asked, and still looking.
    pub looking: bool,
    /// Why asking failed.
    pub error: Option<String>,
    /// What it offers.
    pub offers: Vec<Listed>,
}
persist!(Importer { plugin, name, looking, error, offers });

/// An offer, and where its import stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    /// The offer.
    pub offer: Offer,
    /// The thread it was imported as, if it was.
    pub thread: Option<String>,
    /// Being imported now.
    pub importing: bool,
    /// Why importing it failed.
    pub failed: Option<String>,
}

impl Persist for Listed {
    fn to_json(&self) -> Value {
        let mut value = self.offer.to_json();
        if let Value::Object(map) = &mut value {
            map.insert("thread".into(), self.thread.to_json());
            map.insert("importing".into(), self.importing.to_json());
            map.insert("failed".into(), self.failed.to_json());
        }
        value
    }

    fn from_json(value: &Value) -> Option<Self> {
        let s = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Listed {
            offer: Offer::from_json(value)?,
            thread: s("thread"),
            importing: value.get("importing").and_then(Value::as_bool).unwrap_or(false),
            failed: s("failed"),
        })
    }
}

/// What every importer offers now.
pub fn importable() -> Importable {
    Value::parse(&host::importable()).and_then(|v| Importable::from_json(&v)).unwrap_or_default()
}

/// Ask every importer what it can import now; read the answers with
/// [`importable`] as they come in.
pub fn refresh() {
    host::import_refresh();
}

/// Import `plugin`'s offer `id` as a thread (needs the "threads"
/// capability). [`importable`] has the thread once it's made.
pub fn import(plugin: &str, id: &str) -> Result<(), String> {
    host::import_conversation(plugin, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_round_trip() {
        let items = vec![
            Item::User("hi".into()),
            Item::Assistant("hello".into()),
            Item::Thinking("hmm".into()),
            Item::Notice { text: "Compacted".into(), error: false },
            Item::Tool(Tool {
                id: "t1".into(),
                name: "Agent".into(),
                input: Value::parse(r#"{"prompt": "look"}"#).unwrap(),
                output: Some("found".into()),
                error: false,
                subagent: vec![
                    Step::Text("looking".into()),
                    Step::Tool {
                        id: "t2".into(),
                        name: "Read".into(),
                        input: Value::Null,
                        failed: true,
                    },
                ],
                answers: Some(vec![("Which?".into(), "That".into())]),
            }),
            Item::TurnEnd(TurnEnd { duration_ms: Some(1200), ..TurnEnd::default() }),
        ];
        let json = items.to_json().to_string();
        assert_eq!(Vec::<Item>::from_json(&Value::parse(&json).unwrap()), Some(items));
    }

    #[test]
    fn listed_offers_carry_their_state() {
        let json = r#"{"importers": [{"plugin": "p", "name": "P", "looking": true, "offers": [
            {"id": "a", "title": "A", "updated": 5, "thread": "t", "importing": false}
        ]}]}"#;
        let importable = Importable::from_json(&Value::parse(json).unwrap()).unwrap();
        let listed = &importable.importers[0].offers[0];
        assert_eq!(listed.offer.id, "a");
        assert_eq!(listed.offer.updated, 5);
        assert_eq!(listed.thread.as_deref(), Some("t"));
        assert!(importable.importers[0].looking);
    }

    #[test]
    fn requests() {
        assert_eq!(Request::parse("import.list", &[]), Some(Ok(Request::List)));
        assert_eq!(
            Request::parse("import.load", &["x".into()]),
            Some(Ok(Request::Load { id: "x".into() }))
        );
        assert!(matches!(Request::parse("import.load", &[]), Some(Err(_))));
        assert_eq!(Request::parse("agent.start", &[]), None);
    }
}
