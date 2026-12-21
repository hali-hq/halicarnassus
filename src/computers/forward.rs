//! `hal` commands for a paired computer's threads (#330,
//! `docs/design/agents-on-remote-threads.md`): `hal thread …` naming a
//! `remote:<server>:…` thread or folder, or any of `thread`, `models` and
//! `project` with `--on <computer>`, goes over that computer's link as
//! [`Request::Hal`], and its output comes back as it printed it there. A
//! thread there that a local thread wrote to can reply
//! ([`Event::ThreadMessage`](hal_remote_proto::Event::ThreadMessage)),
//! delivered here as `hal thread send` would.

use futures::channel::oneshot;
use gpui::{App, AsyncApp, Entity};
use hal_remote_client::Error;
use hal_remote_proto::{Feature, FromThread, Request, Response};

use super::{Global_, Msg, ServerState, ids, panels::Session};
use crate::thread::{Sender, Thread};

/// A command for another computer, as [`plan`] read it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// `--on`'s computer (its id or an id prefix), if given.
    on: Option<String>,
    /// The computer the `remote:` ids name, if any do.
    server: Option<String>,
    /// The command as that computer runs it: `--on` left out, and its
    /// `remote:<server>:` prefixes taken off.
    args: Vec<String>,
    /// `--cwd`'s folder there: where its relative paths resolve.
    cwd: Option<String>,
}

/// `thread` options that take a value (`cli_thread`'s `Options::parse`).
const VALUE_OPTIONS: &[&str] = &[
    "--cwd",
    "--worktree",
    "--model",
    "--effort",
    "--account",
    "--role",
    "--title",
    "--instructions",
    "--instructions-file",
    "--env",
    "--allow",
    "--deny",
    "--ask",
    "--parent",
    "--workspace",
    "--pane",
    "--timeout",
    "--last",
];

/// The methods of `hal call orchestrator` that `--on` forwards: those that
/// read or change roles (`roles` and `plugins/orchestrator/src/edit.rs`'s).
/// Not `status`, `record` or `resolve`, which are about a thread here.
pub const ROLE_METHODS: [&str; 11] = [
    "roles",
    "list",
    "role",
    "set-title",
    "set-prompt",
    "set-models",
    "add-role",
    "remove-role",
    "set-floor",
    "set-warn",
    "use-computer-roles",
];

/// The Orchestrator plugin, whose role methods are forwarded.
pub const ORCHESTRATOR: &str = "hal.orchestrator";

/// Whether `args` are for another computer, and how. `Ok(None)`: they run
/// here. Only parsed target operands are unwrapped (a thread id, `--cwd`,
/// `--parent`, a move's folder), never message text or what follows `--`.
pub fn plan(args: &[String]) -> Result<Option<Plan>, String> {
    let Some((command, rest)) = args.split_first() else { return Ok(None) };
    if command == "call" {
        return plan_call(rest);
    }
    if !matches!(command.as_str(), "thread" | "models" | "project") {
        return Ok(None);
    }
    let mut plan = Plan { args: vec![command.clone()], ..Plan::default() };
    let mut servers: Vec<String> = Vec::new();
    // Positional words before any `--`: (their place in `plan.args`).
    let mut words: Vec<usize> = Vec::new();
    let unwrap = |value: &str, servers: &mut Vec<String>| -> Result<String, String> {
        let key = value.trim_start_matches('@');
        let key = key.strip_prefix("thread:").unwrap_or(key);
        match ids::target(key)? {
            ids::Target::Remote(remote) => {
                servers.push(remote.server.to_owned());
                Ok(remote.id.to_owned())
            }
            ids::Target::Local(_) => Ok(value.to_owned()),
        }
    };
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                plan.args.push(arg.clone());
                plan.args.extend(it.by_ref().cloned());
                break;
            }
            "--on" => {
                let on = it
                    .next()
                    .ok_or("`--on` needs a computer's id (`hal computers` lists them).")?;
                plan.on = Some(on.clone());
            }
            option if command == "thread" && VALUE_OPTIONS.contains(&option) => {
                plan.args.push(arg.clone());
                let Some(value) = it.next() else { break };
                let value = match option {
                    "--cwd" => {
                        let folder = unwrap(value, &mut servers)?;
                        plan.cwd = Some(folder.clone());
                        folder
                    }
                    "--parent" => unwrap(value, &mut servers)?,
                    _ => value.clone(),
                };
                plan.args.push(value);
            }
            _ => {
                if !arg.starts_with("--") {
                    words.push(plan.args.len());
                }
                plan.args.push(arg.clone());
            }
        }
    }
    if command == "thread" {
        let sub = words.first().map(|&ix| plan.args[ix].as_str());
        // The id `<sub> <id>` takes, and a move's folder after it.
        let takes_id = !matches!(sub, None | Some("list" | "ls" | "new" | "help"));
        let targets = match sub {
            Some("move" | "mv") => 2,
            _ if takes_id => 1,
            _ => 0,
        };
        for &ix in words.iter().skip(1).take(targets) {
            plan.args[ix] = unwrap(&plan.args[ix].clone(), &mut servers)?;
        }
    }
    servers.sort();
    servers.dedup();
    match servers.as_slice() {
        [] if plan.on.is_none() => return Ok(None),
        [] => {}
        [server] => plan.server = Some(server.clone()),
        _ => return Err("Those name threads or folders on different computers.".into()),
    }
    Ok(Some(plan))
}

/// `hal call <plugin> <method> … --on <computer>`: forwarded for the
/// Orchestrator's role methods only. Another plugin's call runs here, as it
/// always has, `--on` and all.
fn plan_call(rest: &[String]) -> Result<Option<Plan>, String> {
    if !matches!(rest.first().map(String::as_str), Some("orchestrator" | ORCHESTRATOR)) {
        return Ok(None);
    }
    let mut on = None;
    let mut args = vec!["call".to_owned()];
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                args.push(arg.clone());
                args.extend(it.by_ref().cloned());
            }
            "--on" => {
                let computer = it
                    .next()
                    .ok_or("`--on` needs a computer's id (`hal computers` lists them).")?;
                on = Some(computer.clone());
            }
            _ => args.push(arg.clone()),
        }
    }
    let Some(on) = on else { return Ok(None) };
    if !args.get(2).is_some_and(|m| ROLE_METHODS.contains(&m.as_str())) {
        return Err(format!(
            "`--on` runs only the role methods of `hal call orchestrator` on another computer: \
             {}.",
            ROLE_METHODS.join(", ")
        ));
    }
    Ok(Some(Plan { on: Some(on), args, ..Plan::default() }))
}

/// ` --project <folder>` when a role method's `args` name a project
/// (before `--`), for the text that says how to read its roles again.
fn project_option(args: &[String]) -> String {
    let mut it = args.iter().take_while(|a| *a != "--").skip_while(|a| *a != "--project");
    it.nth(1).map(|folder| format!(" --project {folder}")).unwrap_or_default()
}

/// Which paired computer `on` names: its id, or a unique prefix of it of
/// 4 or more characters. Never its name, so saved commands outlive a rename.
fn find_server(on: &str, cx: &App) -> Result<(String, String), String> {
    let mirror = super::mirror(cx).ok_or("No computers are paired.")?;
    let ids: Vec<&str> = mirror.servers().iter().map(|s| s.info.id.as_str()).collect();
    let id = match_server(on, &ids)?;
    let name = super::actions::server_name(&id, cx);
    Ok((id, name))
}

/// The one of `ids` that `on` is, or begins.
fn match_server(on: &str, ids: &[&str]) -> Result<String, String> {
    let on = on.trim();
    if let Some(id) = ids.iter().find(|id| **id == on) {
        return Ok((*id).to_owned());
    }
    if on.len() < 4 {
        return Err(format!(
            "“{on}” is too short: give a computer's id, or 4 or more of its first characters \
             (`hal computers` lists them)."
        ));
    }
    let found: Vec<_> = ids.iter().filter(|id| id.starts_with(on)).collect();
    match found.as_slice() {
        [one] => Ok((**one).to_owned()),
        [] => {
            Err(format!("No paired computer's id starts with “{on}”: `hal computers` lists them."))
        }
        _ => Err(format!(
            "Several paired computers' ids start with “{on}”: give more of it (`hal computers`)."
        )),
    }
}

/// Run `plan` on its computer for local thread `caller` (if one ran `hal`):
/// whether it succeeded, and what it printed there. Its output comes back
/// as that computer printed it, its thread ids already `remote:` ones.
pub async fn run(plan: Plan, caller: Option<&str>, cx: &mut AsyncApp) -> (bool, String) {
    match send(plan, caller, cx).await {
        Ok(done) => done,
        Err(err) => (false, err),
    }
}

async fn send(
    plan: Plan,
    caller: Option<&str>,
    cx: &mut AsyncApp,
) -> Result<(bool, String), String> {
    let call = plan.args.first().is_some_and(|c| c == "call");
    let project = project_option(&plan.args);
    let (name, rx) = cx.update(|cx| {
        let (server, name) = match (&plan.on, &plan.server) {
            (Some(on), named) => {
                let (server, name) = find_server(on, cx)?;
                if named.as_ref().is_some_and(|named| *named != server) {
                    return Err(format!("`--on {on}` isn't the computer those ids are on."));
                }
                (server, name)
            }
            (None, Some(server)) => {
                let name = super::actions::server_name(server, cx);
                (server.clone(), name)
            }
            (None, None) => return Err("Which computer? Give `--on <computer>`.".to_owned()),
        };
        let connected = super::mirror(cx)
            .and_then(|m| m.server(&server))
            .is_some_and(|s| s.info.state == ServerState::Connected);
        if !connected {
            return Err(format!("{name} isn't connected."));
        }
        let from = caller.and_then(|id| from_thread(id, cx));
        let global = cx.global::<Global_>();
        let tx = global.tx.clone();
        let (answer, rx) = oneshot::channel();
        let allow = from.as_ref().map(|f| f.id.clone());
        let request = Request::Hal { args: plan.args, from, cwd: plan.cwd };
        let for_server = server.clone();
        let updating = format!("{name}'s Halicarnassus needs updating to take `hal` commands.");
        global.model.run_on(
            &server,
            Box::new(move |s: &mut Session| {
                if s.ready() && !s.granted(Feature::HalCommands) {
                    let _ = answer.send(Err(Error::Host { reason: updating }));
                    return;
                }
                // Taken to send: from now on that computer knows the
                // thread's address. Told the main thread before anything
                // that computer answers can reach it (the same channel).
                if s.ready()
                    && let Some(thread) = allow
                {
                    let _ = tx.unbounded_send(Msg::AllowReplies { server: for_server, thread });
                }
                s.request(request, answer, None);
            }),
        );
        Ok((name, rx))
    })?;
    match rx.await {
        Ok(Ok(Response::HalOutput { ok, output })) => Ok((ok, output)),
        Ok(Ok(_)) => Err(format!("{name} answered something this app doesn't understand.")),
        Ok(Err(Error::NotConnected)) | Err(oneshot::Canceled) => {
            Err(format!("{name} isn't connected."))
        }
        Ok(Err(Error::Disconnected)) if call => Err(format!(
            "The connection to {name} was lost before it answered: the change may or may not \
             have been made there. Read the roles there before you repeat it (`hal call \
             orchestrator roles --on …{project}`, or `role <role> --on …{project}`)."
        )),
        Ok(Err(Error::Disconnected)) => Err(format!(
            "The connection to {name} was lost before it answered: the command may or may not \
             have run there. Look before running it again (`hal thread list --on …`)."
        )),
        Ok(Err(err)) => Err(err.to_string()),
    }
}

/// Local thread `id` as the other computer hears of it, as `caller_sender`
/// takes it: one archived mid-turn is still the caller, under its last
/// title, and an unknown id counts only if it's a uuid. `None`: nobody's
/// (a terminal), so the other computer takes it for the user.
fn from_thread(id: &str, cx: &App) -> Option<FromThread> {
    let state = crate::app_state::get(cx).read(cx);
    if let Some(t) = state.thread(id, cx) {
        let t = t.read(cx);
        return Some(FromThread {
            id: t.id.clone(),
            title: t.title.as_ref().map(ToString::to_string),
            background: t.background(),
            deny: t.rules.deny.clone(),
            ask: t.rules.ask.clone(),
        });
    }
    let archived = state.archived.iter().find(|a| a.id == id);
    (archived.is_some() || uuid::Uuid::parse_str(id).is_ok()).then(|| FromThread {
        id: id.to_owned(),
        title: archived.and_then(|a| a.title.clone()),
        ..FromThread::default()
    })
}

/// Server `server` may message local thread `thread` back from now on
/// ([`Thread::reply_from`]).
pub(super) fn allow_replies(server: &str, thread: &str, cx: &mut App) {
    if let Some(entity) = crate::app_state::get(cx).read(cx).thread(thread, cx) {
        entity.update(cx, |t, cx| t.allow_replies_from(server, cx));
    }
}

/// Whether `thread` takes messages from server `server`: it wrote there.
fn takes_from(thread: &Thread, server: &str) -> bool {
    thread.reply_from.iter().any(|s| s == server)
}

/// [`Event::ThreadMessage`](hal_remote_proto::Event::ThreadMessage) from
/// server `server`: thread `from` there sends `text` to local thread
/// `thread`. Delivered as `hal thread send` would, if `thread` wrote to that
/// server; the server hears what became of it either way.
pub(super) fn deliver(
    server: &str,
    op: String,
    thread: String,
    text: String,
    queue: bool,
    from: FromThread,
    cx: &mut App,
) {
    let found = crate::app_state::get(cx)
        .read(cx)
        .thread(&thread, cx)
        .filter(|t| takes_from(t.read(cx), server));
    let Some(entity) = found else {
        // Read on the computer that sent it.
        let error = "That thread isn't open there (archived or deleted), or never sent this \
                     computer a command."
            .to_owned();
        return answer(server, op, Some(error), cx);
    };
    let name = super::actions::server_name(server, cx);
    let sender = Sender::Thread {
        id: ids::qualify(server, &from.id),
        title: Some(format!("{} on {name}", from.title.as_deref().unwrap_or("New thread"))),
    };
    let server = server.to_owned();
    cx.spawn(async move |cx| {
        let delivered = deliver_to(&entity, text, queue, sender, cx).await;
        cx.update(|cx| answer(&server, op, delivered.err(), cx));
    })
    .detach();
}

async fn deliver_to(
    thread: &Entity<Thread>,
    text: String,
    queue: bool,
    sender: Sender,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    // Read on the other computer, where this thread's id means nothing.
    crate::plugins::cli_thread::deliver(thread, "That thread", text, queue, Some(sender), cx)
        .await
        .map(|_| ())
}

/// Tell server `server` what became of its message `op`.
fn answer(server: &str, op: String, error: Option<String>, cx: &App) {
    respond(server, Request::ThreadMessageResult { op, error }, cx);
}

pub(super) fn respond(server: &str, request: Request, cx: &App) {
    let Some(global) = cx.try_global::<Global_>() else { return };
    global.model.run_on(
        server,
        Box::new(move |s: &mut Session| {
            // Not connected now: it hears nothing, its outcome unknown.
            let _ = s.call(request, None);
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "0123456789abcdef";

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn planned(s: &str) -> Plan {
        plan(&args(s)).unwrap().unwrap()
    }

    #[test]
    fn on_takes_an_id_or_a_unique_prefix_never_a_name() {
        let ids = [SERVER, "0123ffffffffffff", "fedcba9876543210"];
        assert_eq!(match_server(SERVER, &ids).unwrap(), SERVER);
        assert_eq!(match_server("fedc", &ids).unwrap(), "fedcba9876543210");
        assert_eq!(match_server("01234", &ids).unwrap(), SERVER);
        let err = match_server("0123", &ids).unwrap_err();
        assert!(err.contains("Several") && err.contains("hal computers"), "{err}");
        let err = match_server("fed", &ids).unwrap_err();
        assert!(err.contains("too short") && err.contains("hal computers"), "{err}");
        let err = match_server("Ada's MacBook Pro", &ids).unwrap_err();
        assert!(err.contains("No paired computer") && err.contains("hal computers"), "{err}");
    }

    #[test]
    fn local_commands_stay_here() {
        for local in
            ["thread list", "thread send abcd hi", "models", "project", "whoami", "query x"]
        {
            assert_eq!(plan(&args(local)), Ok(None), "{local}");
        }
        // Text that looks like an id isn't one.
        assert_eq!(plan(&args(&format!("thread send abcd remote:{SERVER}:x"))), Ok(None));
        assert_eq!(plan(&args(&format!("thread new remote:{SERVER}:x go"))), Ok(None));
    }

    /// `hal call orchestrator <role method> --on` goes; another plugin's call
    /// runs here as before; the other methods with `--on` are refused.
    #[test]
    fn only_the_role_methods_of_call_go() {
        let p = planned("call orchestrator set-floor 15 --on box");
        assert_eq!(
            (p.on.as_deref(), p.args),
            (Some("box"), args("call orchestrator set-floor 15"))
        );
        let p = planned("call hal.orchestrator set-prompt builder --on box -- Build it --on x");
        assert_eq!(p.args, args("call hal.orchestrator set-prompt builder -- Build it --on x"));
        assert_eq!(p.on.as_deref(), Some("box"), "after `--` it's text");
        assert_eq!(plan(&args("call orchestrator roles")), Ok(None));
        assert_eq!(plan(&args("call github-pr issue-list --on box")), Ok(None));
        assert_eq!(plan(&args("call github-pr issue-list --on")), Ok(None), "its own text");
        let p = planned("call orchestrator roles --on box");
        assert_eq!(p.args, args("call orchestrator roles"));
        // A project there goes as it is, and is named again after a lost
        // connection; text after `--` names none.
        let p = planned("call orchestrator set-models builder --project /work/a --on box");
        assert_eq!(p.args, args("call orchestrator set-models builder --project /work/a"));
        assert_eq!(project_option(&p.args), " --project /work/a");
        assert_eq!(project_option(&args("call orchestrator roles")), "");
        let text = args("call orchestrator set-prompt builder -- --project /x");
        assert_eq!(project_option(&text), "");
        let p = planned("call orchestrator use-computer-roles --project /work/a --on box");
        assert_eq!(p.args[2], "use-computer-roles");
        for here in ["status Building", "record t {}", "resolve builder", "help"] {
            let err = plan(&args(&format!("call orchestrator {here} --on box"))).unwrap_err();
            assert!(err.contains("only the role methods"), "{here}: {err}");
        }
        assert!(plan(&args("call orchestrator role builder --on")).is_err());
    }

    #[test]
    fn on_names_the_computer_and_goes() {
        let p = planned("models --on box");
        assert_eq!((p.on.as_deref(), p.args), (Some("box"), args("models")));
        let p = planned("thread list --on box");
        assert_eq!(p.args, args("thread list"));
        assert!(plan(&args("thread list --on")).is_err());
    }

    #[test]
    fn target_operands_are_unwrapped_and_text_is_not() {
        let t = format!("remote:{SERVER}:5d2c");
        let p = planned(&format!("thread send {t} --queue see {t} -- --x {t}"));
        assert_eq!(p.server.as_deref(), Some(SERVER));
        assert_eq!(p.args, args(&format!("thread send 5d2c --queue see {t} -- --x {t}")));
        let p = planned(&format!("thread move {t} remote:{SERVER}:/srv/app"));
        assert_eq!(p.args, args("thread move 5d2c /srv/app"));
        let p = planned(&format!(
            "thread new --cwd remote:{SERVER}:/srv/app --parent thread:{t} --title {t} go"
        ));
        assert_eq!(p.cwd.as_deref(), Some("/srv/app"));
        assert_eq!(
            p.args,
            args(&format!("thread new --cwd /srv/app --parent 5d2c --title {t} go"))
        );
    }

    /// A local thread that wrote to `SERVER` only, in a bare app.
    fn app_with_writer() -> (gpui::TestAppContext, Entity<Thread>) {
        use gpui::AppContext as _;
        let app = crate::plugins::registry::tests::bare_app();
        let thread = app.update(|cx| {
            let thread = cx.new(|_| {
                let mut t =
                    Thread::new("/tmp".into(), None, None, crate::agent::PermissionMode::Auto);
                t.reply_from = vec![SERVER.into()];
                t
            });
            let state = crate::app_state::get(cx);
            state.update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
            thread
        });
        (app, thread)
    }

    fn messages_from(thread: &Entity<Thread>, app: &gpui::TestAppContext) -> Vec<Sender> {
        // Shown in the transcript, or waiting in its outbox (a bare app
        // has no provider to take it).
        app.update(|cx| {
            let t = thread.read(cx);
            let items = t.history().unwrap();
            let shown = items.iter().filter_map(|i| match &i.kind {
                crate::thread::ItemKind::User { sender, .. } => sender.clone(),
                _ => None,
            });
            shown.chain(t.outbox.iter().filter_map(|o| o.envelope.sender.clone())).collect()
        })
    }

    #[test]
    fn replies_come_only_from_a_computer_the_thread_wrote_to() {
        let (app, thread) = app_with_writer();
        let id = app.update(|cx| thread.read(cx).id.clone());
        let from = FromThread {
            id: "w-1".into(),
            title: Some("Worker".into()),
            background: true,
            ..FromThread::default()
        };
        let other = "fedcba9876543210";
        app.update(|cx| {
            deliver(other, "op".into(), id.clone(), "hi".into(), false, from.clone(), cx)
        });
        app.run_until_parked();
        assert!(messages_from(&thread, &app).is_empty(), "refused");
        app.update(|cx| deliver(SERVER, "op".into(), id.clone(), "hi".into(), true, from, cx));
        app.run_until_parked();
        let messages = messages_from(&thread, &app);
        let [Sender::Thread { id: sender, title }] = messages.as_slice() else {
            panic!("one message from the worker: {messages:?}")
        };
        assert_eq!(sender, &format!("remote:{SERVER}:w-1"));
        assert!(title.as_deref().is_some_and(|t| t.starts_with("Worker on ")), "{title:?}");
    }

    #[test]
    fn a_caller_archived_mid_turn_is_still_the_sender() {
        let (app, thread) = app_with_writer();
        let id = app.update(|cx| thread.read(cx).id.clone());
        let gone = "5d2c0000-1111-2222-3333-444455556666";
        app.update(|cx| {
            assert_eq!(from_thread(&id, cx).unwrap().id, id);
            // Not live, but a thread's id: still a thread, not the user.
            let archived = from_thread(gone, cx).unwrap();
            assert_eq!((archived.id.as_str(), archived.background), (gone, false));
            assert_eq!(from_thread("not-a-thread", cx), None);
        });
    }

    #[test]
    fn writing_grants_replies_once() {
        let (app, thread) = app_with_writer();
        let id = app.update(|cx| thread.read(cx).id.clone());
        app.update(|cx| {
            allow_replies("fedcba9876543210", &id, cx);
            allow_replies(SERVER, &id, cx);
            assert_eq!(thread.read(cx).reply_from, [SERVER, "fedcba9876543210"]);
        });
    }

    #[test]
    fn ids_on_different_computers_or_malformed_are_refused() {
        let other = "fedcba9876543210";
        let two = format!("thread new --cwd remote:{SERVER}:/a --parent remote:{other}:t go");
        assert!(plan(&args(&two)).is_err());
        assert!(plan(&args("thread show remote:nothex:t")).is_err());
        assert!(plan(&args("thread new --cwd remote:x go")).is_err());
    }
}
