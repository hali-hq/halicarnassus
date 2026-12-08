//! Secrets an agent asks the user for (`hal secret ask NAME --why …`).
//!
//! The ask returns at once. A card shows in the thread, on the desktop (the
//! conversation plugin draws it from [`CHANNEL`] and opens [`editor`]) and
//! on a paired phone (its thread summary's `secret_requests`). The user's
//! answer is stored for the thread's project ([`store`]) and the thread gets
//! a message without the value: `NAME provided` or `NAME declined`. The
//! agent then reads it in its shell with `hal secret get NAME`.
//!
//! Requests live in memory: a restart forgets them, and the agent asks again.
//! The value never goes into a log, a message, plugin state or an error.

pub mod editor;
#[cfg(test)]
mod panel_tests;
pub mod store;

use std::{path::Path, sync::Arc};

use gpui::{App, AppContext as _, AsyncApp, Global};

use crate::{app_state, thread};

/// Where the desktop's conversation plugin reads the open requests: one value
/// per request, keyed by its id: `{"thread", "name", "why"}`.
pub const CHANNEL: &str = "hal.secrets/v1";

/// Where the Secrets panel reads a project's names: one value per scope
/// (keyed by it, `""` with no project), `{"names": [..], "error": "..",
/// "revision": n}`.
/// Never a value.
pub const NAMES_CHANNEL: &str = "hal.secrets.names/v1";

/// Who the Secrets panel calls (`call-plugin`): the host, which keeps the
/// store. Methods: `secrets-list <scope>` and `secrets-delete <scope> <name>`.
pub const HOST_TARGET: &str = "hal.host";

/// One request waiting on the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub thread: String,
    /// The owning project's folder, `""` with no project (see [`scope_of`]).
    scope: String,
    pub name: String,
    pub why: String,
    /// `--replace`: the old value goes once the new one is given.
    replace: bool,
    /// An answer is being stored: another one is refused meanwhile.
    answering: bool,
}

/// The open requests, and the store.
struct Secrets {
    vault: Arc<dyn store::Vault>,
    requests: Vec<Request>,
    /// For request ids, which a restart mustn't reuse: it starts at the
    /// time the app did.
    next: u64,
}

impl Global for Secrets {}

fn secrets(cx: &mut App) -> &mut Secrets {
    if !cx.has_global::<Secrets>() {
        let vault: Arc<dyn store::Vault> = Arc::from(store::system());
        let next = crate::store::now_unix_ms();
        cx.set_global(Secrets { vault, requests: Vec::new(), next });
    }
    cx.global_mut::<Secrets>()
}

/// The open requests on `thread`, oldest first.
pub fn requests_for(thread: &str, cx: &App) -> Vec<Request> {
    cx.try_global::<Secrets>()
        .map(|s| s.requests.iter().filter(|r| r.thread == thread).cloned().collect())
        .unwrap_or_default()
}

/// An open request, by id.
pub fn request(id: &str, cx: &App) -> Option<Request> {
    cx.try_global::<Secrets>()?.requests.iter().find(|r| r.id == id).cloned()
}

/// Whether `name` is one a secret may have: letters, digits, `_`, `-`, `.`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// The scope a thread's secrets are kept in: its project's folder, so the
/// project's worktrees share them, or `""` with no project. A caller with
/// no thread (the user's own shell) gets the project `cwd` is in.
fn scope_of(thread: Option<&str>, cwd: &Path, cx: &App) -> Result<String, String> {
    let state = app_state::get(cx).read(cx);
    let project = match thread {
        Some(id) => {
            let entity = state.thread(id, cx).ok_or("The calling thread isn't open here.")?;
            state.project_of(&entity)
        }
        None => state
            .projects
            .iter()
            .filter(|p| cwd.starts_with(&p.path))
            .max_by_key(|p| p.path.as_os_str().len())
            .map(|p| p.path.clone()),
    };
    Ok(project.map(|p| p.display().to_string()).unwrap_or_default())
}

/// `hal secret ask`: open a request on `thread` (or say it's there already).
pub async fn ask(
    thread: &str,
    name: &str,
    why: &str,
    replace: bool,
    cwd: &Path,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let pending = "pending: end your turn; you'll get a message when the user answers.";
    let (scope, vault) = cx.update(|cx| {
        let scope = scope_of(Some(thread), cwd, cx)?;
        let open = requests_for(thread, cx).iter().any(|r| r.name == name);
        Ok::<_, String>((scope, (!open).then(|| secrets(cx).vault.clone())))
    })?;
    // Asked already: the same card stays.
    let Some(vault) = vault else { return Ok(pending.to_owned()) };
    if !replace {
        let found = {
            let (scope, name) = (scope.clone(), name.to_owned());
            cx.background_spawn(async move { vault.get(&scope, &name) }).await
        };
        match found {
            Ok(Some(_)) => {
                return Ok(format!(
                    "exists: {name} is stored for this project. Read it with `hal secret get \
                     {name}`, or ask with --replace for a new value."
                ));
            }
            Ok(None) => {}
            Err(err) => return Err(format!("Couldn't read the secrets: {err}")),
        }
    }
    cx.update(|cx| {
        // Asked twice at once: the first one's card stays.
        if requests_for(thread, cx).iter().any(|r| r.name == name) {
            return;
        }
        let secrets = secrets(cx);
        secrets.next += 1;
        let request = Request {
            id: secrets.next.to_string(),
            thread: thread.to_owned(),
            scope,
            name: name.to_owned(),
            why: why.to_owned(),
            replace,
            answering: false,
        };
        secrets.requests.push(request.clone());
        waiting(thread, cx);
        let card = serde_json::json!({ "thread": thread, "name": name, "why": why }).to_string();
        crate::plugins::channels::host_publish(CHANNEL, &request.id, &card, cx);
        crate::remote::threads_restated(&[thread.to_owned()], cx);
        crate::remote::secret_requested(thread, cx);
    });
    Ok(pending.to_owned())
}

/// `hal secret get`: the value of `name` in the caller's project.
pub async fn get(
    thread: Option<&str>,
    name: &str,
    cwd: &Path,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (scope, vault) =
        cx.update(|cx| Ok::<_, String>((scope_of(thread, cwd, cx)?, secrets(cx).vault.clone())))?;
    let key = name.to_owned();
    match cx.background_spawn(async move { vault.get(&scope, &key) }).await {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(format!(
            "No secret {name} in this project. Ask the user for it with `hal secret ask {name} \
             --why …`."
        )),
        Err(err) => Err(format!("Couldn't read the secrets: {err}")),
    }
}

/// The user answered request `id` on `thread`: store `value` (none:
/// declined), then tell the thread without the value. Errors are fixed text,
/// plus a position or an `io::Error`, never a value; on one the request stays
/// open.
pub async fn answer(
    thread: &str,
    id: &str,
    value: Option<String>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let taken = cx.update(|cx| {
        let secrets = secrets(cx);
        let request = secrets
            .requests
            .iter_mut()
            .find(|r| r.id == id && r.thread == thread && !r.answering)?;
        request.answering = true;
        Some((request.clone(), secrets.vault.clone()))
    });
    let Some((request, vault)) = taken else {
        return Err("This request was already answered.".to_owned());
    };
    if let Some(value) = value {
        let (scope, name, replace) = (request.scope.clone(), request.name.clone(), request.replace);
        let stored = cx
            .background_spawn(async move {
                if replace {
                    vault.delete(&scope, &name)?;
                }
                vault.add(&scope, &name, &value)
            })
            .await;
        // Stored meanwhile (another thread of the project asked too): it's
        // there for the agent all the same. The stores' errors are fixed text,
        // plus a position or an `io::Error`, never a value.
        if let Err(err) = stored {
            cx.update(|cx| {
                if let Some(r) = secrets(cx).requests.iter_mut().find(|r| r.id == request.id) {
                    r.answering = false;
                }
            });
            return Err(err.to_string());
        }
        cx.update(|cx| settle(&request, "provided", cx));
        list(request.scope.clone(), None, cx).await;
    } else {
        cx.update(|cx| settle(&request, "declined", cx));
    }
    Ok(())
}

/// The Secrets panel called the host ([`HOST_TARGET`]): list a scope's
/// names, or delete one, then publish its names on [`NAMES_CHANNEL`].
pub fn called(method: &str, args: &[String], cx: &mut App) {
    match (method, args) {
        ("secrets-list", [scope]) => {
            let scope = scope.clone();
            cx.spawn(async move |cx| list(scope, None, cx).await).detach();
        }
        ("secrets-delete", [scope, name]) => {
            let (scope, name) = (scope.clone(), name.clone());
            cx.spawn(async move |cx| delete(scope, name, cx).await).detach();
        }
        _ => log!("[secrets] unknown call {method} with {} arguments", args.len()),
    }
}

/// Delete `name` from `scope` and publish what's left; a failure is said
/// there (the name stays). A name that's gone already isn't an error.
pub async fn delete(scope: String, name: String, cx: &mut AsyncApp) {
    let vault = cx.update(|cx| secrets(cx).vault.clone());
    let deleted = {
        let (scope, name) = (scope.clone(), name.clone());
        cx.background_spawn(async move { vault.delete(&scope, &name) }).await
    };
    let error = deleted.err().map(|err| format!("Couldn't delete {name}: {err}"));
    list(scope, error, cx).await;
}

/// Publish `scope`'s names on [`NAMES_CHANNEL`], with `error` (what just
/// failed). If they can't be read, the names shown before stay.
pub async fn list(scope: String, error: Option<String>, cx: &mut AsyncApp) {
    let vault = cx.update(|cx| secrets(cx).vault.clone());
    let listed = {
        let scope = scope.clone();
        cx.background_spawn(async move { vault.names(&scope) }).await
    };
    cx.update(|cx| {
        let (names, error): (Vec<String>, _) = match listed {
            Ok(names) => (names, error),
            Err(err) => {
                let shown = crate::plugins::channels::published(NAMES_CHANNEL, None, cx)
                    .into_iter()
                    .find(|v| v.plugin == "hal.host" && v.key == scope)
                    .and_then(|v| serde_json::from_str::<serde_json::Value>(&v.value).ok())
                    .and_then(|v| serde_json::from_value(v["names"].clone()).ok())
                    .unwrap_or_default();
                (shown, Some(error.unwrap_or_else(|| format!("Couldn't read the secrets: {err}"))))
            }
        };
        // A new revision each time, so the same answer twice (the same
        // failure again) is news to the panel waiting on it.
        static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let revision = REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let value =
            serde_json::json!({ "names": names, "error": error, "revision": revision }).to_string();
        crate::plugins::channels::host_publish(NAMES_CHANNEL, &scope, &value, cx);
    });
}

/// Show `thread` as waiting on the user while it has open requests (as for
/// a question), and as before once they're answered.
fn waiting(thread: &str, cx: &mut App) {
    let open = requests_for(thread, cx).len();
    if let Some(entity) = app_state::get(cx).read(cx).thread(thread, cx) {
        entity.update(cx, |t, cx| {
            t.secret_requests = open;
            cx.notify();
        });
    }
}

/// `thread` was archived or deleted: its open requests go, cards and boxes
/// with them. Brought back, it asks again.
pub fn forget_thread(thread: &str, cx: &mut App) {
    let Some(open) = cx.try_global::<Secrets>() else { return };
    let gone: Vec<String> =
        open.requests.iter().filter(|r| r.thread == thread).map(|r| r.id.clone()).collect();
    if gone.is_empty() {
        return;
    }
    secrets(cx).requests.retain(|r| r.thread != thread);
    for id in &gone {
        crate::plugins::channels::host_publish(CHANNEL, id, "", cx);
        editor::closed(id, cx);
    }
    waiting(thread, cx);
}

/// Close `request` everywhere and tell its thread `NAME <outcome>`.
fn settle(request: &Request, outcome: &str, cx: &mut App) {
    secrets(cx).requests.retain(|r| r.id != request.id);
    waiting(&request.thread, cx);
    crate::plugins::channels::host_publish(CHANNEL, &request.id, "", cx);
    crate::remote::threads_restated(std::slice::from_ref(&request.thread), cx);
    crate::remote::secret_settled(&request.thread, cx);
    editor::closed(&request.id, cx);
    let Some(thread) = app_state::get(cx).read(cx).thread(&request.thread, cx) else { return };
    let name = &request.name;
    let text = match outcome {
        "provided" => format!("{name} provided. Read it in your shell: `hal secret get {name}`."),
        _ => format!("{name} declined."),
    };
    let sender = thread::Sender::Plugin { id: "hal.secrets".into(), name: "Secrets".into() };
    let envelope = thread::Envelope { sender: Some(sender), ..thread::Envelope::default() };
    thread.update(cx, |t, cx| t.queue_with(text, Vec::new(), envelope, cx));
}

/// Show paired computer `server`'s open requests, as its threads were last
/// heard of, as cards here too: keyed `remote:<server>:<id>`, which
/// [`editor::open`] answers on that computer.
pub fn mirror_cards(server: &str, cx: &mut App) {
    use crate::computers::ids::qualify;
    let cards: Vec<(String, String)> = (crate::computers::mirror(cx))
        .and_then(|m| m.server(server))
        .into_iter()
        .flat_map(|s| &s.threads)
        .flat_map(|(thread, summary)| {
            summary.secret_requests.iter().map(move |r| {
                let card = serde_json::json!({
                    "thread": qualify(server, thread), "name": r.name, "why": r.why,
                });
                (qualify(server, &r.id), card.to_string())
            })
        })
        .collect();
    let prefix = qualify(server, "");
    let shown = crate::plugins::channels::published(CHANNEL, None, cx);
    for gone in shown.iter().filter(|v| v.plugin == "hal.host" && v.key.starts_with(&prefix)) {
        if !cards.iter().any(|(key, _)| *key == gone.key) {
            crate::plugins::channels::host_publish(CHANNEL, &gone.key, "", cx);
            editor::closed(&gone.key, cx);
        }
    }
    for (key, card) in cards {
        crate::plugins::channels::host_publish(CHANNEL, &key, &card, cx);
    }
}

/// Keep secrets in `vault` (a test's own).
#[cfg(test)]
pub fn use_vault(vault: Arc<dyn store::Vault>, cx: &mut App) {
    cx.set_global(Secrets { vault, requests: Vec::new(), next: 0 });
}
