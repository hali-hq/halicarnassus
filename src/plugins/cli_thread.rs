//! `hal thread …`: start Claude threads in the app, send them messages, and
//! read what they did. Lets one thread hand work to another that the user can
//! watch in the sidebar. Messages go through the app like typed ones, marked
//! with the thread that sent them (see [`crate::thread::Sender`]).

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::Path,
    time::{Duration, Instant},
};

use gpui::{App, AsyncApp, Entity};

use super::cli::{Progress, Reply, fail, ok};
use crate::{
    agent::{ContextUsage, PermissionMode},
    app_state, store,
    thread::{Item, ItemKind, PermissionState, Sender, Thread, ThreadParent},
};

pub const HELP: &str = "\
  hal thread list                   threads, most recent first: id, status, age, context used, project, title
  hal thread list --archived [query…]  archived threads, most recently archived first; a query
                                    matches their title, first message or project
  hal thread archive <id>           put it away: out of the sidebar, kept on disk
  hal thread unarchive <id>         bring an archived thread back (and show it)
  hal thread delete <id>            delete an archived thread for good
  hal thread new [options] <prompt…>  start a thread and send it the prompt;
                                    from another thread it opens as a tab in the caller's pane.
                                    --background (alias --silent) starts a background thread:
                                    skips opening a tab (unless --workspace/--pane is given),
                                    mutes finished/error alerts and unseen badges (needs-input
                                    prompts still alert), and passes background mode to subthreads
                                    it starts. Messaging it directly moves it to the foreground.
                                    Started from a thread, it works for that thread: it sends
                                    its questions and results there instead of asking the user.
                                    Options: --cwd <dir> (default: here),
                                    --worktree <name> (in a new git worktree of that repository,
                                    <main checkout>/.hal/worktrees/<name>, on branch <name>;
                                    the thread stays in the main checkout's project),
                                    --model <m> (`<provider>:<model>`, or a model only one
                                    provider offers; checked before the thread starts;
                                    `hal models` lists them),
                                    --effort <e> (it always starts in auto mode),
                                    --account <id> (an account of the model's provider, as
                                    `hal models` lists them; default: its default account),
                                    --role <id> (a role from Settings → Roles, `hal call
                                    orchestrator roles`: the first of its models that can be
                                    used and has allowance left, with that model's effort and
                                    account, and its prompt added to the instructions; a
                                    --model given wins, and then the role gives only its
                                    prompt; fails, starting nothing, when none can be used),
                                    --title <t>, --instructions <text> or --instructions-file
                                    <path> (added to its system prompt), --env KEY=VALUE
                                    (repeatable; set for every process it starts, resumes and
                                    forks included, not for subthreads; a thread on an account
                                    also gets its account's variables, under these, at its first
                                    launch), --allow/--deny/--ask
                                    <rule> (repeatable, Claude Code rule syntax such as
                                    'Bash(git push:*)'), --parent <id>|none (default: the
                                    thread running `hal`, which it nests under). Omitted model
                                    and effort choices come from that parent. It keeps the
                                    deny and ask rules of its parent and of the thread running
                                    `hal`. --workspace <n|name|new> or --pane <pane> (show it
                                    there in a new tab, as `hal open --tab` does, leaving the
                                    window as it is), --focus (show it in the window and go
                                    there), --wait (until it's done)
  hal thread background <id> [on|off]  put a thread in background mode (default: on) or move it
                                    back to the foreground (`off`; alias `silent`)
  hal thread send <id> [--queue] [--wait] <text…>  send a message. While it's working the
                                    message steers (its agent reads it at its next step); while
                                    it waits for the user to answer a prompt, it goes once they
                                    do. Reports, findings and sign-offs go this way. --queue
                                    holds it until the turn ends instead: only for FYIs it
                                    shouldn't act on mid-turn. Sent means the app took the
                                    message; a reply shows it was read. Run by a thread's
                                    Claude, `send` and `new` mark the message as from that
                                    thread, for the recipient and in the transcript
  hal thread interrupt <id>         stop its running turn, as the Stop button does (alias
                                    `stop`); `send` then starts a new one
  hal thread fork <id> [--focus]    a new thread from its conversation so far (it must be idle)
  hal thread rename <id> <title…>   give it a new title
  hal thread env <id> [KEY=VALUE…] [--clear]  show its extra environment, or replace it with
                                    these variables (--clear: none). Its process must not be
                                    busy (a turn, background task, queued message, question
                                    or wakeup); a process that's up stops, and the next message
                                    resumes the conversation with the new environment
  hal thread effort <id> <level>    change its effort to one its model takes (`hal models`
                                    lists each model's levels), as the composer's picker does: from
                                    its next request, without restarting it or stopping a turn
  hal thread move <id> <folder>     have it work in another folder from now on, which puts it
                                    in that folder's project (a worktree's is its repository's).
                                    It must be idle (no turn, background task, queued message,
                                    question or scheduled wakeup). Its next message resumes the
                                    conversation there, and its agent is told it moved. Subthreads
                                    it started in its folder go with it. A started thread can't
                                    move when its provider keeps the folder a session began in
                                    (the refusal says which)
  hal thread show <id> [--last N]   status, context window used and compactions, and the last N
                                    transcript entries (default 10)
  hal thread wait <id> [--timeout S]  until its turn ends or it needs the user; prints its reply.
                                    Default 600 s; --timeout 0 waits as long as it takes
  <id> is a thread id or any unique prefix of one (`list` shows 8 characters), and can also
  be given as `thread:<id>`, as an `@thread:<title-slug>` mention, or by its Claude session
  id (the `session` in a mention's <thread-context>).
  Text that starts with `--`, or is `-h`, goes after a `--` (`hal thread send <id> -- --x`);
  other words starting with `--` are refused as unknown options. `--help` (or `-h`) shows a
  subcommand's usage.
  A paired computer's threads: give one's `remote:<computer>:<id>`, or `--on <computer>` (its
  id or a unique prefix of 4+ characters, as `hal computers` lists them; never its name) for
  `list` and `new`; the command runs there and prints its ids as `remote:` ones. `new` there
  needs `--cwd <absolute folder there>` (`hal project --on <computer>` lists its projects)
  and, without --model, takes that computer's default (`hal models --on <computer>`). A
  worker started there reports back to this thread.";

/// A `hal thread` subcommand by its full name: aliases (`ls`, `rm`, `mv`)
/// spelled out. Permission rules match on these (`hal_rules::canonical`), so
/// every alias the dispatcher below accepts must be here.
pub(super) fn subcommand(sub: &str) -> &str {
    match sub {
        "ls" => "list",
        "rm" => "delete",
        "mv" => "move",
        "stop" => "interrupt",
        "silent" => "background",
        sub => sub,
    }
}

/// `hal thread <sub> --help`: that subcommand's lines of [`HELP`] (and what
/// `<id>` can be, when its usage line takes one). All of it for an unknown one.
fn usage(sub: Option<&str>) -> String {
    let Some(sub) = sub.map(subcommand) else { return HELP.to_owned() };
    let Some(lines) = super::cli::usage(HELP, &format!("hal thread {sub}")) else {
        return HELP.to_owned();
    };
    match HELP.find("  <id> is ").and_then(|ix| HELP.get(ix..)) {
        Some(note) if lines.lines().next().is_some_and(|first| first.contains("<id>")) => {
            format!("{lines}\n{note}")
        }
        _ => lines,
    }
}

/// How long `--wait` and `wait` wait by default.
const DEFAULT_WAIT: Duration = Duration::from_secs(600);

/// What a thread on another computer is called here when it ran `hal`
/// through its link: `reply:<device>:<thread id>`. A worker it starts
/// reports there, and `hal thread send` to one goes back over that link.
pub const REPLY_PREFIX: &str = "reply:";

/// Who runs a `hal thread` command.
#[derive(Clone, Copy)]
pub enum Caller<'a> {
    /// Nobody in particular: the user, in a terminal.
    None,
    /// This app's thread whose agent ran `hal` (`HAL_THREAD`).
    Local(&'a str),
    /// A paired computer, for a thread of its own (forwarded over its link).
    Remote(&'a RemoteCaller),
}

/// A paired computer that sent a `hal` command over its link
/// ([`hal_remote_proto::Request::Hal`]).
#[derive(Clone)]
pub struct RemoteCaller {
    /// Its device id here (32 hex digits) and the name it paired with.
    pub device: String,
    pub device_name: String,
    /// The thread there that ran `hal`, if one did.
    pub from: Option<hal_remote_proto::FromThread>,
    /// This app's own id there (`Welcome::mac_id`): the thread ids it
    /// prints are qualified with it, so its agent can pass them back.
    pub server: String,
}

impl RemoteCaller {
    /// Where its thread's replies go ([`REPLY_PREFIX`]).
    pub fn reply_to(&self) -> Option<String> {
        self.from.as_ref().map(|f| format!("{REPLY_PREFIX}{}:{}", self.device, f.id))
    }

    /// Who its messages are from: its thread, or the user at that computer.
    fn sender(&self) -> Sender {
        match (&self.from, self.reply_to()) {
            (Some(from), Some(id)) => Sender::Thread {
                id,
                title: Some(format!(
                    "{} on {}",
                    from.title.as_deref().unwrap_or("New thread"),
                    self.device_name
                )),
            },
            _ => Sender::Mobile {
                device: self.device.clone(),
                name: self.device_name.clone(),
                computer: true,
            },
        }
    }
}

impl<'a> Caller<'a> {
    pub fn of(thread: Option<&'a str>) -> Self {
        thread.map_or(Caller::None, Caller::Local)
    }

    /// The local thread running `hal`, if one is.
    fn local(self) -> Option<&'a str> {
        match self {
            Caller::Local(id) => Some(id),
            _ => None,
        }
    }

    /// Thread `id` as this caller passes it back: qualified for another
    /// computer, as given otherwise.
    fn q(self, id: &str) -> String {
        match self {
            Caller::Remote(remote) => crate::computers::ids::qualify(&remote.server, id),
            _ => id.to_owned(),
        }
    }

    /// The `hal thread list<extra>` that lists the threads it can name.
    fn list_hint(self, extra: &str) -> String {
        match self {
            Caller::Remote(remote) => format!("`hal thread list{extra} --on {}`", remote.server),
            _ => format!("`hal thread list{extra}`"),
        }
    }

    /// Who a message it sends is from ([`caller_sender`] for a local one).
    fn sender(self, cx: &App) -> Option<Sender> {
        match self {
            Caller::Remote(remote) => Some(remote.sender()),
            caller => caller_sender(caller.local(), cx),
        }
    }
}

/// `path` resolved against `cwd`. A remote caller that gave no folder has
/// an empty `cwd`: then only an absolute path will do.
fn resolve(cwd: &Path, path: &str) -> Result<std::path::PathBuf, String> {
    let given = Path::new(path);
    if given.is_absolute() || !cwd.as_os_str().is_empty() {
        return Ok(cwd.join(given));
    }
    Err(format!("“{path}” is relative: give an absolute path on this computer, or --cwd."))
}

/// `caller`: who ran `hal` (see [`Caller`]).
/// `progress`: told when a command starts waiting on a thread, so a client
/// that loses the app mid-wait can pick it back up.
pub(super) async fn run(
    args: &[String],
    cwd: &Path,
    caller: Caller<'_>,
    progress: &Progress,
    cx: &mut AsyncApp,
) -> Reply {
    let sub = args.first().map(String::as_str);
    if matches!(sub, Some("-h" | "--help" | "help")) {
        return ok(HELP);
    }
    let mut opts = match Options::parse(args.get(1..).unwrap_or_default()) {
        Ok(opts) => opts,
        Err(err) => return fail(format!("{err}\n\n{}", usage(sub))),
    };
    // Before anything runs: `new --help` used to start a thread saying "--help".
    if opts.help {
        return ok(usage(sub));
    }
    match sub {
        Some("list" | "ls") if opts.archived => {
            cx.update(|cx| list_archived(&opts.text(), caller, cx))
        }
        Some("list" | "ls") => cx.update(|cx| list(caller, cx)),
        Some("archive") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread archive <id>`");
            };
            cx.update(|cx| {
                let id = match find_in(&id, caller, cx) {
                    Ok(thread) => thread.read(cx).id.clone(),
                    Err(err) => return fail(err),
                };
                match app_state::get(cx).update(cx, |state, cx| state.archive_thread(&id, cx)) {
                    Ok(_) => ok(format!("Archived {}.", caller.q(&id))),
                    Err(err) => fail(err),
                }
            })
        }
        Some("unarchive") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread unarchive <id>`");
            };
            cx.update(|cx| {
                let id = match find_archived_in(&id, caller, cx) {
                    Ok(id) => id,
                    Err(err) => return fail(err),
                };
                match app_state::get(cx).update(cx, |state, cx| state.unarchive_thread(&id, cx)) {
                    Ok(_) => ok(format!("Unarchived {}.", caller.q(&id))),
                    Err(err) => fail(err),
                }
            })
        }
        Some("delete" | "rm") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread delete <id>`");
            };
            cx.update(|cx| {
                let id = match find_archived_in(&id, caller, cx) {
                    Ok(id) => id,
                    Err(err) if find_in(&id, caller, cx).is_ok() => {
                        return fail(format!("{err} Only archived threads can be deleted: `hal thread archive` it first."));
                    }
                    Err(err) => return fail(err),
                };
                app_state::get(cx).update(cx, |state, cx| state.delete_thread(&id, cx));
                ok(format!("Deleted {}.", caller.q(&id)))
            })
        }
        Some("new") => new(&mut opts, cwd, caller, progress, cx).await,
        Some("send") => send(&mut opts, caller, progress, cx).await,
        Some("interrupt" | "stop") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread interrupt <id>`");
            };
            cx.update(|cx| {
                let thread = match find_in(&id, caller, cx) {
                    Ok(thread) => thread,
                    Err(err) => return fail(err),
                };
                thread.update(cx, |t, cx| {
                    if caller.local() == Some(t.id.as_str()) {
                        return fail("That's this thread: it would stop the turn running `hal`.");
                    }
                    let id = caller.q(&t.id);
                    if !t.is_running() {
                        return ok(format!("{id} isn't working: there's no turn to stop."));
                    }
                    if let Err(err) = t.interrupt(cx) {
                        return fail(err);
                    }
                    ok(format!(
                        "Stopping {id}'s turn. `hal thread wait {id}` returns once it has ended."
                    ))
                })
            })
        }
        Some("fork") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread fork <id>`");
            };
            cx.update(|cx| {
                let thread = match find_in(&id, caller, cx) {
                    Ok(thread) => thread,
                    Err(err) => return fail(err),
                };
                let id = thread.read(cx).id.clone();
                match app_state::get(cx)
                    .update(cx, |state, cx| state.fork_thread(&id, opts.focus, cx))
                {
                    Ok(fork) => {
                        ok(format!("Forked {} as {}.", caller.q(&id), caller.q(&fork.read(cx).id)))
                    }
                    Err(err) => fail(err),
                }
            })
        }
        Some("move" | "mv") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread move <id> <folder>`");
            };
            let folder = opts.text();
            if folder.trim().is_empty() {
                return fail("Which folder? `hal thread move <id> <folder>`");
            }
            let folder = match resolve(cwd, folder.trim()) {
                Ok(folder) => folder,
                Err(err) => return fail(err),
            };
            let tidy = {
                let folder = folder.clone();
                cx.background_executor().spawn(async move { app_state::move_folder(&folder) })
            };
            let tidy = tidy.await;
            cx.update(|cx| {
                let id = match find_in(&id, caller, cx) {
                    Ok(thread) => thread.read(cx).id.clone(),
                    Err(err) => return fail(err),
                };
                let tidy = match tidy {
                    Ok(tidy) => tidy,
                    Err(err) => return fail(err),
                };
                match app_state::get(cx)
                    .update(cx, |state, cx| state.move_thread_to_folder(&id, &tidy, cx))
                {
                    Ok(()) => ok(format!("Moved {} to {}.", caller.q(&id), folder.display())),
                    Err(err) => fail(err),
                }
            })
        }
        Some("rename") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread rename <id> <title…>`");
            };
            let title = opts.text();
            if title.trim().is_empty() {
                return fail("What title? `hal thread rename <id> <title…>`");
            }
            cx.update(|cx| match find_in(&id, caller, cx) {
                Ok(thread) => thread.update(cx, |t, cx| {
                    t.rename(&title, cx);
                    ok(format!("Renamed {} to \"{}\".", caller.q(&t.id), title.trim()))
                }),
                Err(err) => fail(err),
            })
        }
        Some("background" | "silent") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread background <id> [on|off]`");
            };
            let on = match opts.text().trim() {
                "" | "on" => true,
                "off" => false,
                other => {
                    return fail(format!(
                        "Expected `on` or `off`, not `{other}`: `hal thread background <id> [on|off]`"
                    ));
                }
            };
            cx.update(|cx| match find_in(&id, caller, cx) {
                Ok(thread) => thread.update(cx, |t, cx| {
                    t.set_background(on, cx);
                    let id = caller.q(&t.id);
                    ok(if on {
                        format!("{id} runs in the background now.")
                    } else {
                        format!("{id} is in the foreground now.")
                    })
                }),
                Err(err) => fail(err),
            })
        }
        Some("effort") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread effort <id> <level>`");
            };
            let level = opts.text().trim().to_owned();
            cx.update(|cx| {
                let thread = match find_in(&id, caller, cx) {
                    Ok(thread) => thread,
                    Err(err) => return fail(err),
                };
                // The model's own levels, as the picker offers them; these when
                // the catalog doesn't know the model.
                let levels = crate::thread::effort_levels(thread.read(cx).model.as_deref())
                    .unwrap_or_else(|| {
                        ["low", "medium", "high", "xhigh", "max"].map(str::to_owned).to_vec()
                    });
                if !levels.contains(&level) {
                    return fail(format!(
                        "\"{level}\" isn't an effort its model takes: {}.",
                        levels.join(", ")
                    ));
                }
                thread.update(cx, |t, cx| match t.set_effort(Some(level.clone()), cx) {
                    Ok(()) => ok(format!("{} works at {level} effort now.", caller.q(&t.id))),
                    Err(err) => fail(err),
                })
            })
        }
        Some("env") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread env <id> [KEY=VALUE…] [--clear]`");
            };
            let mut given = std::mem::take(&mut opts.words);
            given.append(&mut opts.env);
            let env = match (opts.clear, given.is_empty()) {
                (true, false) => return fail("Give variables or --clear, not both."),
                (true, true) => Some(BTreeMap::new()),
                (false, false) => match parse_env(&given) {
                    Ok(env) => Some(env),
                    Err(err) => return fail(err),
                },
                (false, true) => None,
            };
            cx.update(|cx| {
                let thread = match find_in(&id, caller, cx) {
                    Ok(thread) => thread,
                    Err(err) => return fail(err),
                };
                thread.update(cx, |t, cx| {
                    let id = caller.q(&t.id);
                    let Some(env) = env else {
                        return ok(if t.env.is_empty() {
                            format!("{id} has no extra environment.")
                        } else {
                            env_list(&t.env, "\n")
                        });
                    };
                    match t.set_env(env, cx) {
                        Ok(()) if t.env.is_empty() => {
                            ok(format!("{id} has no extra environment now."))
                        }
                        Ok(()) => ok(format!(
                            "{id} runs with this from its next message:\n{}",
                            env_list(&t.env, "\n")
                        )),
                        Err(err) => fail(err),
                    }
                })
            })
        }
        Some("show") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread show <id>`");
            };
            let thread = match cx.update(|cx| find_in(&id, caller, cx)) {
                Ok(thread) => thread,
                Err(err) => return fail(err),
            };
            if let Err(err) = load_history(&thread, cx).await {
                return fail(err);
            }
            cx.update(|cx| ok(show(&thread, opts.last.unwrap_or(10), caller, cx)))
        }
        Some("wait") => {
            let Some(id) = opts.take_id() else {
                return fail("Which thread? `hal thread wait <id>`");
            };
            match cx.update(|cx| find_in(&id, caller, cx)) {
                Ok(thread) => {
                    let id = cx.update(|cx| thread.read(cx).id.clone());
                    progress.waiting(&id, "", opts.timeout());
                    wait(&thread, opts.timeout(), caller, cx).await
                }
                Err(err) => fail(err),
            }
        }
        None => ok(HELP),
        Some(other) => fail(format!("Unknown `hal thread {other}`.\n\n{HELP}")),
    }
}

// ---- Options ---------------------------------------------------------------------------

#[derive(Default)]
#[expect(clippy::struct_excessive_bools, reason = "independent command-line flags, not one state")]
struct Options {
    cwd: Option<String>,
    /// `--worktree <name>`: in a new git worktree of `cwd`'s repository.
    worktree: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    /// `--account <id>`: the Claude account it runs on.
    account: Option<String>,
    /// `--role <id>`: a role of the orchestrator plugin.
    role: Option<String>,
    focus: bool,
    background: bool,
    wait: bool,
    archived: bool,
    queue: bool,
    timeout: Option<u64>,
    last: Option<usize>,
    title: Option<String>,
    instructions: Option<String>,
    instructions_file: Option<String>,
    /// `--env KEY=VALUE`, repeatable.
    env: Vec<String>,
    /// `--clear`: `thread env` with no variables.
    clear: bool,
    allow: Vec<String>,
    deny: Vec<String>,
    ask: Vec<String>,
    /// A thread id, or "none".
    parent: Option<String>,
    /// `--workspace <n|name|new>`, `--pane <pane>`: where `new` shows the
    /// thread (see `hal open`).
    workspace: Option<String>,
    pane: Option<String>,
    /// `--help` or `-h`: show the usage instead.
    help: bool,
    /// Everything that isn't an option, in order.
    words: Vec<String>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut opts = Options::default();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value =
                |name: &str| it.next().cloned().ok_or_else(|| format!("`{name}` needs a value."));
            match arg.as_str() {
                "--cwd" => opts.cwd = Some(value("--cwd")?),
                "--worktree" => opts.worktree = Some(value("--worktree")?),
                "--model" => opts.model = Some(value("--model")?),
                "--effort" => opts.effort = Some(value("--effort")?.trim().to_owned()),
                "--account" => opts.account = Some(value("--account")?.trim().to_owned()),
                "--role" => opts.role = Some(value("--role")?.trim().to_owned()),
                // Gone: plan threads couldn't build or report back, and ask
                // ones stalled on every read. Old briefs fail loudly.
                "--mode" => {
                    return Err("`--mode` is gone: threads always start in auto mode. Limit \
                                one with --deny or --ask rules instead."
                        .to_owned());
                }
                "--title" => opts.title = Some(value("--title")?),
                "--instructions" => opts.instructions = Some(value("--instructions")?),
                "--instructions-file" => {
                    opts.instructions_file = Some(value("--instructions-file")?)
                }
                "--env" => opts.env.push(value("--env")?),
                "--clear" => opts.clear = true,
                "--allow" => opts.allow.push(value("--allow")?),
                "--deny" => opts.deny.push(value("--deny")?),
                "--ask" => opts.ask.push(value("--ask")?),
                "--parent" => opts.parent = Some(value("--parent")?),
                "--workspace" => opts.workspace = Some(value("--workspace")?),
                "--pane" => opts.pane = Some(value("--pane")?),
                "--focus" => opts.focus = true,
                "--background" | "--silent" => opts.background = true,
                "--wait" => opts.wait = true,
                "--queue" => opts.queue = true,
                "--archived" => opts.archived = true,
                "--help" | "-h" => opts.help = true,
                "--timeout" => {
                    let v = value("--timeout")?;
                    opts.timeout =
                        Some(v.parse().map_err(|_| format!("`--timeout {v}`: seconds, please."))?);
                }
                "--last" => {
                    let v = value("--last")?;
                    opts.last =
                        Some(v.parse().map_err(|_| format!("`--last {v}`: a number, please."))?);
                }
                "--" => {
                    opts.words.extend(it.by_ref().cloned());
                    break;
                }
                other if other.starts_with("--") => {
                    return Err(format!(
                        "Unknown option `{other}`. (Put `--` before text that starts with `--`.)"
                    ));
                }
                _ => opts.words.push(arg.clone()),
            }
        }
        Ok(opts)
    }

    fn take_id(&mut self) -> Option<String> {
        (!self.words.is_empty()).then(|| self.words.remove(0))
    }

    fn text(&self) -> String {
        self.words.join(" ")
    }

    /// How long to wait; `None` (`--timeout 0`) is as long as it takes.
    fn timeout(&self) -> Option<Duration> {
        match self.timeout {
            Some(0) => None,
            Some(secs) => Some(Duration::from_secs(secs)),
            None => Some(DEFAULT_WAIT),
        }
    }
}

// ---- Commands ----------------------------------------------------------------------------

fn threads(cx: &App) -> Vec<Entity<Thread>> {
    let mut threads: Vec<Entity<Thread>> =
        app_state::get(cx).read(cx).all_threads().cloned().collect();
    threads.sort_by_key(|t| std::cmp::Reverse(t.read(cx).updated_at));
    threads
}

/// A thread the way people and mentions refer to one: its id or a unique
/// prefix (also as `thread:<id>`), an `@thread:<title-slug>` mention, or its
/// Claude session id.
fn find(given: &str, cx: &App) -> Result<Entity<Thread>, String> {
    find_in(given, Caller::None, cx)
}

/// [`find`], its errors worded for `caller` (another computer's ids).
fn find_in(given: &str, caller: Caller<'_>, cx: &App) -> Result<Entity<Thread>, String> {
    let key = given.trim().trim_start_matches('@');
    let key = key.strip_prefix("thread:").unwrap_or(key);
    // Before any prefix or title matching: never a local thread instead.
    refuse_remote(key)?;
    let all = threads(cx);
    let pick = |matches: Vec<Entity<Thread>>, what: &str| match matches.as_slice() {
        [one] => Some(Ok(one.clone())),
        [] => None,
        _ => Some(Err(format!(
            "{} threads match {what} “{}”; be more specific.",
            matches.len(),
            caller.q(key)
        ))),
    };
    if key.len() >= 4 {
        let by_id = all.iter().filter(|t| t.read(cx).id.starts_with(key)).cloned().collect();
        if let Some(found) = pick(by_id, "the id") {
            return found;
        }
        let by_session = all
            .iter()
            .filter(|t| t.read(cx).session_id.as_deref().is_some_and(|s| s.starts_with(key)))
            .cloned()
            .collect();
        if let Some(found) = pick(by_session, "the session id") {
            return found;
        }
    }
    let by_title = all
        .iter()
        .filter(|t| t.read(cx).title.as_ref().is_some_and(|title| title_slug(title) == key))
        .cloned()
        .collect();
    pick(by_title, "the title").unwrap_or_else(|| {
        Err(format!(
            "No thread “{}” (by id, session id or title). {} shows them.",
            caller.q(given.trim()),
            caller.list_hint("")
        ))
    })
}

/// A thread on another computer isn't one of this app's: one named by its
/// qualified id (`remote:`, which `hal` sends over that computer's link
/// before it gets here) or its reply address (`reply:`, which only `send`
/// takes) is refused, not matched against local ones.
fn refuse_remote(key: &str) -> Result<(), String> {
    if key.starts_with(REPLY_PREFIX) {
        return Err(format!(
            "“{key}” is a thread on another computer that wrote to this one: only `hal thread \
             send` reaches it."
        ));
    }
    if crate::computers::ids::is_remote(key) {
        return Err(format!(
            "“{key}” is a thread on another computer: `hal thread` works on this computer's \
             threads only."
        ));
    }
    Ok(())
}

/// A title as `@thread:` mentions spell it: "Fix the build!" -> "fix-the-build".
/// The composer's `slug` (plugins/composer) must stay the same.
fn title_slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out: String = out.trim_end_matches('-').chars().take(48).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "untitled".into() } else { out }
}

/// An archived thread's full id, by id or unique id prefix.
fn find_archived_in(id: &str, caller: Caller<'_>, cx: &App) -> Result<String, String> {
    let id = id.trim();
    refuse_remote(id.strip_prefix("thread:").unwrap_or(id))?;
    if id.len() < 4 {
        return Err(format!(
            "“{}” is too short to identify a thread (use 4+ characters of its id).",
            caller.q(id)
        ));
    }
    let state = app_state::get(cx);
    let matches: Vec<&str> = state
        .read(cx)
        .archived
        .iter()
        .map(|a| a.id.as_str())
        .filter(|a| a.starts_with(id))
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(format!(
            "No archived thread with id {}. {} shows them.",
            caller.q(id),
            caller.list_hint(" --archived")
        )),
        _ => Err(format!(
            "{} archived threads start with {}; give more of the id.",
            matches.len(),
            caller.q(id)
        )),
    }
}

fn status(thread: &Thread) -> &'static str {
    if thread.needs_user() {
        "needs you"
    } else if thread.is_running() {
        "working"
    } else {
        "idle"
    }
}

/// `hal models`: every provider's models as `hal thread new --model` takes
/// them, with their effort levels, the default for a new thread in `cwd`
/// marked. Run by a thread, it also names the model its subthreads inherit.
pub(super) async fn models(cwd: &Path, caller: Caller<'_>, cx: &mut AsyncApp) -> Reply {
    // Which project a new thread here goes to, found as `new` finds it (it
    // reads the disk: not on the main thread).
    let projects = cx.update(|cx| app_state::get(cx).read(cx).project_paths());
    let dir = cwd.to_path_buf();
    let project = cx
        .background_executor()
        .spawn(async move {
            let dir = dunce::canonicalize(&dir).unwrap_or(dir);
            let project = app_state::project_folder_for(dir, &projects);
            // Fills the settings' path cache, so reading them again on the
            // main thread stays in memory.
            let _ = crate::settings::project_settings(&project);
            project
        })
        .await;
    cx.update(|cx| {
        let default = app_state::get(cx).read(cx).new_thread_model(&project, cx);
        let providers = crate::agent::plugins::model_providers(cx);
        let mut out = crate::agent::model_check::list(&providers, default.as_deref());
        for (provider, accounts) in crate::agent::accounts::all(cx) {
            if accounts.list.len() < 2 {
                continue;
            }
            let ids: Vec<_> = accounts.list.iter().map(|a| a.id.as_str()).collect();
            #[expect(clippy::let_underscore_must_use, reason = "writing to a String can't fail")]
            let _ = write!(
                out,
                "\n{} accounts (`hal thread new --account`): {} (default: {}).",
                crate::agent::plugins::name(Some(&provider)),
                ids.join(", "),
                accounts.default
            );
            for account in accounts.list.iter().filter(|a| !a.models.is_empty()) {
                let ids: Vec<_> =
                    account.models.iter().map(|m| format!("{provider}:{m}")).collect();
                let _ = write!(out, "\n  {}: {}", account.id, ids.join(", "));
            }
        }
        let inherited = caller.local().and_then(|id| find(id, cx).ok()).map(|t| {
            let t = t.read(cx);
            (t.effective_model(cx).map(crate::agent::plugins::qualify_model), t.provider.clone())
        });
        match inherited {
            Some((Some(model), _)) => {
                write!(out,
                "\n`hal thread new` from this thread without --model takes its model: `{model}`."
            ).ok();
            }
            Some((None, Some(provider))) => {
                write!(
                    out,
                    "\n`hal thread new` from this thread without --model takes its provider, \
                 `{provider}` (that provider's default model)."
                )
                .ok();
            }
            _ => {}
        }
        ok(out)
    })
}

/// Who a message `hal` sends is from: the thread whose Claude ran it (its
/// exact id, as `HAL_THREAD` gave it), or nobody, the user, when run from
/// elsewhere. One archived mid-turn is still the sender, under its last
/// title. An id the app doesn't know counts only if it is one (a uuid): it's
/// read back to Claude in the header, so it can't be any text.
pub fn caller_sender(caller: Option<&str>, cx: &App) -> Option<Sender> {
    let id = caller?.trim();
    let state = app_state::get(cx).read(cx);
    if let Some(thread) = state.thread(id, cx) {
        return Some(thread_sender(thread.read(cx)));
    }
    let title = state.archived.iter().find(|a| a.id == id).map(|a| a.title.clone());
    (title.is_some() || uuid::Uuid::parse_str(id).is_ok())
        .then(|| Sender::Thread { id: id.to_owned(), title: title.flatten() })
}

fn thread_sender(thread: &Thread) -> Sender {
    Sender::Thread { id: thread.id.clone(), title: thread.title.as_ref().map(ToString::to_string) }
}

fn title(thread: &Thread) -> String {
    thread.title.as_ref().map_or_else(|| "New thread".to_owned(), ToString::to_string)
}

fn list(caller: Caller<'_>, cx: &mut App) -> Reply {
    let now = store::now_unix();
    let rows: Vec<String> = threads(cx)
        .iter()
        .map(|t| {
            let t = t.read(cx);
            let project = t
                .cwd
                .file_name()
                .map_or_else(|| t.cwd.display().to_string(), |n| n.to_string_lossy().into_owned());
            format!(
                "{}  {:<9}  {:>4}  {:>4}  {:<20}  {}",
                caller.q(short(&t.id)),
                status(t),
                age(now.saturating_sub(t.updated_at)),
                t.context
                    .as_ref()
                    .and_then(context_percent)
                    .map_or_else(|| "-".to_owned(), |p| format!("{p}%")),
                truncate(&project, 20),
                title(t)
            )
        })
        .collect();
    if rows.is_empty() {
        return ok("No threads.");
    }
    ok(rows.join("\n"))
}

fn list_archived(query: &str, caller: Caller<'_>, cx: &mut App) -> Reply {
    let now = store::now_unix();
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let state = app_state::get(cx);
    let rows: Vec<String> = state
        .read(cx)
        .archived
        .iter()
        .filter(|a| {
            let haystack = format!(
                "{} {} {}",
                a.title.as_deref().unwrap_or_default(),
                a.preview,
                a.project.display()
            )
            .to_lowercase();
            words.iter().all(|w| haystack.contains(w.as_str()))
        })
        .map(|a| {
            let project = app_state::display_project_name(&a.project);
            format!(
                "{}  archived  {:>4}  {:<20}  {}",
                caller.q(short(&a.id)),
                age(now.saturating_sub(a.archived_at)),
                truncate(&project, 20),
                a.title.as_deref().unwrap_or("New thread")
            )
        })
        .collect();
    if rows.is_empty() {
        return ok(if words.is_empty() {
            "No archived threads."
        } else {
            "No archived threads match."
        });
    }
    ok(rows.join("\n"))
}

async fn new(
    opts: &mut Options,
    cwd: &Path,
    caller: Caller<'_>,
    progress: &Progress,
    cx: &mut AsyncApp,
) -> Reply {
    // For another computer, where it works is said, never assumed.
    let remote = match caller {
        Caller::Remote(remote) => Some(remote),
        _ => None,
    };
    if remote.is_some() && !opts.cwd.as_deref().is_some_and(|d| Path::new(d).is_absolute()) {
        return fail(
            "Give the folder it works in on this computer: --cwd <absolute path> \
             (`hal project` lists the projects here).",
        );
    }
    let dir = match opts.cwd.as_deref().map(|d| resolve(cwd, d)) {
        Some(Ok(dir)) => dir,
        Some(Err(err)) => return fail(err),
        None => cwd.to_path_buf(),
    };
    opts.model = opts.model.take().filter(|m| !m.trim().is_empty());
    let worktree = opts.worktree.take();
    let given = (opts.instructions.take(), opts.instructions_file.take());
    // The folder and the instructions file are on the disk: not on the main
    // thread.
    let base = cwd.to_path_buf();
    let projects = cx.update(|cx| app_state::get(cx).read(cx).project_paths());
    let read = cx.background_executor().spawn(async move {
        let dir = match dunce::canonicalize(&dir) {
            Ok(dir) if dir.is_dir() => dir,
            _ => return Err(format!("{} isn't a folder.", dir.display())),
        };
        // Its project, for the default model an `--account` is checked
        // against; this fills the settings' path cache, so reading them on
        // the main thread stays in memory (as `models` does).
        let project = app_state::project_folder_for(dir.clone(), &projects);
        let _ = crate::settings::project_settings(&project);
        // Where it goes, checked once, and the project it's filed under,
        // whose roles it takes.
        let place = match worktree {
            Some(name) => Where::Worktree(crate::git::new_worktree(&dir, &name)?),
            None => Where::Folder(app_state::place(dir, &projects)),
        };
        let role_project = match &place {
            Where::Worktree(w) => app_state::role_project(None, Some(w.main.clone()), &projects),
            Where::Folder(placed) => app_state::role_project(Some(placed), None, &projects),
        };
        let instructions = match given {
            (Some(_), Some(_)) => {
                return Err("Give --instructions or --instructions-file, not both.".to_owned());
            }
            (Some(text), None) => Some(text),
            (None, Some(path)) => match resolve(&base, &path)
                .and_then(|file| super::fs::open_regular_file(&file).map_err(|e| e.to_string()))
                .and_then(|(file, _)| std::io::read_to_string(file).map_err(|e| e.to_string()))
            {
                Ok(text) => Some(text),
                Err(err) => return Err(format!("Couldn't read {path}: {err}")),
            },
            (None, None) => None,
        };
        Ok((instructions, project, place, role_project))
    });
    let (instructions, project, place, role_project) = match read.await {
        Ok(read) => read,
        Err(err) => return fail(err),
    };
    // A role, asked about before anything else is checked: what it gives
    // goes through the same checks as what was typed.
    let role = match opts.role.take() {
        Some(role) => {
            let answer = cx
                .update(|cx| ask_role(&role, opts.model.is_some(), role_project.as_deref(), cx))
                .and_then(|answer| answer.apply(opts).map(|()| answer));
            match answer {
                Ok(answer) => Some(answer),
                Err(err) => return fail(err),
            }
        }
        None => None,
    };
    let instructions = match &role {
        Some(role) => role.instructions(instructions),
        None => instructions,
    };
    let env = match parse_env(&std::mem::take(&mut opts.env)) {
        Ok(env) => env,
        Err(err) => return fail(err),
    };
    // The model, checked before there's a thread on the wrong provider.
    if let Some(model) = opts.model.take().filter(|m| !m.trim().is_empty()) {
        let effort = opts.effort.as_deref();
        match cx.update(|cx| crate::agent::plugins::check_new_model(&model, effort, cx)) {
            Ok(model) => opts.model = Some(model),
            Err(err) => return fail(err),
        }
    }
    if let Some(account) = &opts.account {
        let checked = cx.update(|cx| {
            let model = opts
                .model
                .clone()
                .or_else(|| app_state::get(cx).read(cx).new_thread_model(&project, cx));
            crate::agent::accounts::check_new(account, model.as_deref(), cx)
        });
        if let Err(err) = checked {
            return fail(err);
        }
    }
    // What the prompt is from: the thread running `hal` (see `caller_sender`).
    let sender = cx.update(|cx| caller.sender(cx));
    // The thread running `hal`, if it's still here (not archived mid-turn).
    // Only a local one: another computer's thread gives attribution, where
    // reports go and its deny and ask rules, not a parent or a place for the
    // tab.
    let local = caller.local().and_then(|id| cx.update(|cx| find(id, cx).ok()));
    let caller_id = local.as_ref().map(|t| cx.update(|cx| t.read(cx).id.clone()));
    let reports_to = match remote {
        Some(remote) => remote.reply_to(),
        None => caller_id.clone(),
    };
    // The parent is the caller unless told otherwise.
    let parent = match opts.parent.take() {
        Some(p) if p == "none" => None,
        Some(p) => match cx.update(|cx| find_in(&p, caller, cx)) {
            Ok(thread) => Some(cx.update(|cx| thread.read(cx).id.clone())),
            Err(err) => return fail(err),
        },
        None => caller_id.clone(),
    };
    let mut rules = crate::thread::PermissionRules {
        allow: std::mem::take(&mut opts.allow),
        deny: std::mem::take(&mut opts.deny),
        ask: std::mem::take(&mut opts.ask),
    };
    // The calling thread's limits go along whatever the parent is (the
    // parent's own are added by `start_thread_with`): `--parent none` or
    // naming another thread must not be a way around them. A background caller
    // or parent passes background mode down to subthreads it spawns.
    let from = remote.and_then(|r| r.from.as_ref());
    let mut caller_background = from.is_some_and(|from| from.background);
    if let Some(from) = from {
        app_state::inherit(&mut rules.deny, &from.deny);
        app_state::inherit(&mut rules.ask, &from.ask);
    }
    if let Some(caller) = &local {
        cx.update(|cx| {
            let caller = caller.read(cx);
            let limits = &caller.rules;
            app_state::inherit(&mut rules.deny, &limits.deny);
            app_state::inherit(&mut rules.ask, &limits.ask);
            caller_background = caller.background();
        });
    }
    let parent_background = parent.as_deref().is_some_and(|id| {
        cx.update(|cx| {
            app_state::get(cx).read(cx).thread(id, cx).is_some_and(|t| t.read(cx).background())
        })
    });
    let background = opts.background || caller_background || parent_background;
    let setup = app_state::NewThread {
        model: opts.model.take(),
        effort: opts.effort.take(),
        // Always auto, not None: None takes the app's new-thread default,
        // which may be plan or ask, and those threads can't work unattended.
        mode: Some(PermissionMode::Auto),
        title: opts.title.take(),
        instructions,
        env,
        rules,
        parent: parent.map(ThreadParent::Thread),
        // The thread running `hal` delegated it, whatever its sidebar parent.
        reports_to: reports_to.clone(),
        background,
    };
    let prompt = opts.text();
    // Where to show it, checked before there's a thread to leave behind.
    let mut show = super::cli::OpenArgs {
        reference: "thread:".into(),
        how: Some(super::cli::How::Tab),
        workspace: opts.workspace.take(),
        pane: opts.pane.take(),
        focus: opts.focus,
    };
    let targeted = show.targeted();
    let route = match remote {
        Some(caller) if targeted || opts.focus => {
            Some(super::cli::panes::Destination::forwarded(&caller.device))
        }
        _ => cx.update(|cx| super::cli::panes::destination(caller_id.as_deref(), cx)),
    };
    if route.is_none() && crate::headless() && (opts.focus || targeted) {
        return fail(
            "This computer has no window: --focus, --workspace and --pane don't apply here.",
        );
    }
    if background && opts.focus {
        let msg = if opts.background {
            "Choose --background or --focus."
        } else {
            "Can't use --focus from a background thread (its subthreads stay in the background)."
        };
        return fail(msg);
    }
    let near = caller_id.as_deref().filter(|_| !targeted && !background);
    if let Some(route) = &route {
        if targeted && let Err(err) = route.request(show.layout_args(), true, cx).await {
            return fail(err);
        }
    } else if let Err(err) = cx.update(|cx| super::cli::check_target(&show, cx)) {
        return fail(err);
    }
    let thread = cx.update(|cx| {
        let state = app_state::get(cx);
        let thread = match place {
            Where::Worktree(worktree) => {
                state.update(cx, |state, cx| state.start_in_worktree(worktree, None, setup, cx))?
            }
            Where::Folder(placed) => {
                state.update(cx, |state, cx| state.start_thread_placed(placed, None, setup, cx))
            }
        };
        if let Some(account) = opts.account.take() {
            thread.update(cx, |t, cx| t.set_account(Some(account), cx));
        }
        // A model the role chose with no effort runs at its own default,
        // not at the parent's, which may be another provider's.
        if role.as_ref().is_some_and(RoleAnswer::clears_effort) {
            thread.update(cx, |t, _| t.effort = None);
        }
        // Recorded in the update that makes it, before plugins hear of the
        // thread (a worker start is a checkpoint for allowance alerts), with
        // the model and account it really got, whether its message goes out
        // or not.
        let recorded = role.as_ref().map(|role| role.record_thread(&thread, cx));
        if !prompt.trim().is_empty() {
            thread.update(cx, |t, cx| t.send_initial(prompt.clone(), Vec::new(), sender, cx));
        }
        // Shown somewhere in particular, `--focus` goes there below.
        if opts.focus && !targeted && near.is_none() && route.is_none() {
            state.update(cx, |state, cx| state.activate(thread.clone(), cx));
        }
        Ok::<_, String>((thread, recorded))
    });
    let (thread, recorded) = match thread {
        Ok(made) => made,
        Err(err) => return fail(err),
    };
    let (id, started, folder, worktree) = cx.update(|cx| {
        let t = thread.read(cx);
        let worktree = t
            .checkout
            .as_ref()
            .filter(|c| c.is_linked())
            .map(|c| (c.root.clone(), c.branch.clone()));
        (t.id.clone(), last_notice_error(t), t.cwd.clone(), worktree)
    });
    // A first message that didn't go out, on purpose (tests only).
    #[cfg(test)]
    let started = started.or_else(|| tests::SEND_FAILS.get().then(|| "refused".to_owned()));
    let shown_id = caller.q(&id);
    if let Some(err) = started {
        return fail(format!("Created thread {shown_id}, but its message didn't go out:\n{err}"));
    }
    let mut header = format!("Started thread {shown_id} in {}.", folder.display());
    if let Some((root, branch)) = worktree {
        let branch = branch.map(|b| format!(" on branch {b}")).unwrap_or_default();
        header = format!("{header} It works in the new worktree {}{branch}.", root.display());
    }
    if let (Some(role), Some((recorded, reason))) = (&role, recorded) {
        header = format!("{header}\nRole {} ({}): {reason}.", role.title, role.role);
        if let Err(err) = recorded {
            header = format!("{header} (The role wasn't recorded: {err})");
        }
    }
    if background && reports_to.is_some() {
        header = format!(
            "{header}\nIt runs in the background and works for this thread: it sends its questions and results here rather than asking the user. Questions only the user can answer, and showing them its screenshots, are this thread's to do."
        );
    }
    if targeted || near.is_some() || (opts.focus && route.is_some()) {
        show.reference = format!("thread:{id}");
        match super::cli::panes::show(&show, near, route.as_ref(), cx).await {
            Ok(shown) => header = format!("{header}\n{shown}"),
            Err(err) => return fail(format!("{header}\nBut it isn't shown: {err}")),
        }
    }
    if opts.wait && !prompt.trim().is_empty() {
        progress.waiting(&id, &header, opts.timeout());
        let reply = wait(&thread, opts.timeout(), caller, cx).await;
        return Reply { output: format!("{header}\n{}", reply.output), ..reply };
    }
    ok(header)
}

/// The orchestrator plugin, which owns roles (`--role`).
const ORCHESTRATOR: &str = "hal.orchestrator";

/// Where the orchestrator plugin says which projects' new threads start
/// with Orchestrate on: key `projects`, a JSON array of their folders.
pub(crate) const ORCHESTRATE_NEW: &str = "hal.orchestrator.orchestrate-new/v1";

/// The projects (as plugins see their folders) whose new threads start with
/// Orchestrate on. `None`: the orchestrator plugin is off, so none can.
pub(crate) fn orchestrate_new(cx: &App) -> Option<Vec<String>> {
    super::registry::instance(ORCHESTRATOR, cx)?;
    let published = super::channels::published(ORCHESTRATE_NEW, None, cx);
    let value = published.iter().find(|v| v.plugin == ORCHESTRATOR && v.key == "projects");
    Some(value.and_then(|v| serde_json::from_str(&v.value).ok()).unwrap_or_default())
}

/// What a role gives a new thread: `hal call orchestrator resolve`'s answer.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct RoleAnswer {
    role: String,
    title: String,
    prompt: String,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) account: Option<String>,
    reason: String,
}

impl RoleAnswer {
    /// Take the model, effort and account the role chose, together. With a
    /// model given, the role gives only its prompt (it was asked for no
    /// model then); without one, an effort or account given would split
    /// what was chosen together, so it's refused.
    fn apply(&self, opts: &mut Options) -> Result<(), String> {
        if opts.model.is_some() {
            return Ok(());
        }
        if opts.effort.is_some() || opts.account.is_some() {
            return Err("`--role` chooses the effort and account with its model. Give --model \
                        too, or leave out --effort and --account."
                .to_owned());
        }
        opts.model.clone_from(&self.model);
        opts.effort.clone_from(&self.effort);
        opts.account.clone_from(&self.account);
        Ok(())
    }

    /// The role chose a model and no effort for it (the model takes none).
    fn clears_effort(&self) -> bool {
        self.model.is_some() && self.effort.is_none()
    }

    /// Why the thread runs on what it got: the role's reason, and the model
    /// and account when the role didn't choose them.
    fn reason_for(&self, model: Option<&str>, account: Option<&str>) -> String {
        if self.model.is_some() {
            return self.reason.clone();
        }
        let account = account.map(|a| format!(" on account {a}")).unwrap_or_default();
        format!("{}: {}{account}", self.reason, model.unwrap_or("its provider's default"))
    }

    /// `given` instructions with the role's prompt after them.
    pub(crate) fn instructions(&self, given: Option<String>) -> Option<String> {
        let prompt = self.prompt.trim();
        if prompt.is_empty() {
            return given;
        }
        match given.filter(|g| !g.trim().is_empty()) {
            // Given again after a refused first send: once is enough.
            Some(given) if given.ends_with(prompt) => Some(given),
            Some(given) => Some(format!("{given}\n\n{prompt}")),
            None => Some(prompt.to_owned()),
        }
    }

    /// Tell the plugin `thread` was started with this role, on the model and
    /// account it got: whether it was recorded, and the reason recorded.
    pub(crate) fn record_thread(
        &self,
        thread: &Entity<Thread>,
        cx: &mut App,
    ) -> (Result<String, String>, String) {
        let (id, model, account) = {
            let t = thread.read(cx);
            (t.id.clone(), t.effective_model(cx), t.account_id(cx))
        };
        let (model, account) = (model.as_deref(), account.as_deref());
        let reason = self.reason_for(model, account);
        (self.record(&id, model, account, &reason, cx), reason)
    }

    /// Tell the plugin thread `thread` was started with this role.
    fn record(
        &self,
        thread: &str,
        model: Option<&str>,
        account: Option<&str>,
        reason: &str,
        cx: &mut App,
    ) -> Result<String, String> {
        let record = serde_json::json!({
            "role": self.role,
            "title": self.title,
            "model": model,
            "account": account,
            "reason": reason,
        });
        call_orchestrator("record", &[thread.to_owned(), record.to_string()], cx)
    }
}

/// The composer's Orchestrate first send ([`crate::thread::ROLE_META`]) on
/// thread `id`, before its message goes out: role `role` applied as `--role`
/// applies it (the model, effort and account it chose, its prompt after the
/// thread's instructions), then, with `worktree`, the move to a new worktree
/// named from `text`, then the record. A thread that has started is left alone.
/// An error leaves the thread unsent, to send again.
#[expect(
    clippy::significant_drop_tightening,
    reason = "a false positive: the app state's read is a borrow that ends with the statement"
)]
pub(crate) fn start_with_role(
    id: &str,
    role: &str,
    worktree: bool,
    text: &str,
    cx: &mut App,
) -> Result<(), String> {
    let found = app_state::get(cx).read(cx).thread(id, cx);
    let thread = found.ok_or_else(|| format!("There's no thread {id}."))?;
    if thread.read(cx).item_count() != 0 || thread.read(cx).has_started() {
        return Ok(());
    }
    // The repository from what the thread knows already: no git on this
    // thread, and nothing applied when there's none.
    let main = match worktree {
        true => Some(thread.read(cx).checkout.as_ref().and_then(|c| c.main.clone()).ok_or(
            "Its folder isn't in a git repository with a main checkout, so it can't start in \
             a new worktree. Choose Main checkout, or try again in a repository.",
        )?),
        false => None,
    };
    // Before the role's changes: a thread that can't move stays as it was.
    if main.is_some() {
        thread.read(cx).ensure_fresh_for_worktree()?;
    }
    let project = app_state::get(cx).read(cx).project_of(&thread);
    let answer = ask_role(role, false, project.as_deref(), cx)?;
    thread.update(cx, |t, cx| {
        if let Some(model) = &answer.model {
            t.set_model_and_account(model.clone(), answer.account.clone(), cx)?;
            t.set_effort(answer.effort.clone(), cx)?;
        }
        t.set_instructions(answer.instructions(t.instructions.clone()));
        Ok::<_, String>(())
    })?;
    if let Some(main) = main {
        thread.update(cx, |t, cx| t.move_to_titled_worktree_in(main, text, cx))?;
    }
    // Last: a refused start leaves no coordinator.
    if let (Err(err), _) = answer.record_thread(&thread, cx) {
        log::warn!("[orchestrate] thread {id}: the role wasn't recorded: {err}");
    }
    Ok(())
}

/// [`start_with_role`] refused `thread`'s first message (`why`): say so, and
/// put the draft back in the composer.
pub(crate) fn refuse_first_send(thread: &str, why: &str, cx: &mut App) {
    // A toast that opens nothing: one that opens the thread on screen is
    // held back as seen already.
    let spec = super::runtime::t::NotificationSpec {
        key: format!("orchestrate-{thread}"),
        kind: "orchestrate".into(),
        level: super::runtime::t::NotificationLevel::Error,
        title: "The message wasn't sent".into(),
        body: Some(format!("The thread couldn't start as the coordinator: {why}")),
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    if let Err(err) = super::notifications::notify_from_hal(spec, cx) {
        log::warn!("[orchestrate] {err}");
    }
    let back = [thread.to_owned()];
    if let Err(err) = call_composer("restore-draft", &back, cx) {
        log::warn!("[orchestrate] restore-draft: {err}");
    }
}

/// Call the composer plugin (tests see the call: `tests::COMPOSER_CALLS`).
fn call_composer(method: &str, args: &[String], cx: &mut App) -> Result<String, String> {
    #[cfg(test)]
    if let Some(answer) = tests::COMPOSER_CALLS.with_borrow_mut(|calls| {
        calls
            .as_mut()
            .map(|calls| calls.push((method.to_owned(), args.to_vec())))
            .map(|()| Ok(String::new()))
    }) {
        return answer;
    }
    super::registry::call_as_host_quiet("hal.composer", method, args, cx)
}

/// `--role <role>`: what the orchestrator plugin gives a new thread with it
/// now, from the roles of `project` (the one the thread is filed under;
/// `None`: the computer's); `prompt_only` when the model was given.
pub(crate) fn ask_role(
    role: &str,
    prompt_only: bool,
    project: Option<&Path>,
    cx: &mut App,
) -> Result<RoleAnswer, String> {
    let mut args = vec![role.to_owned()];
    if prompt_only {
        args.push("--prompt-only".to_owned());
    }
    // As plugins see project folders (`host::projects`).
    if let Some(project) = project {
        args.extend(["--project".to_owned(), super::paths::PluginPath::plugin_path(project)]);
    }
    let answer = call_orchestrator("resolve", &args, cx)?;
    serde_json::from_str(&answer).map_err(|e| format!("The Orchestrator plugin's answer: {e}"))
}

/// Why a role can't be had here: the Orchestrator plugin is off.
pub(crate) const PLUGIN_OFF: &str = "Roles need the Orchestrator plugin (hal.orchestrator), which isn't on. Turn it on in \
     Settings → Plugins.";

/// Call the orchestrator plugin, which must be on.
fn call_orchestrator(method: &str, args: &[String], cx: &mut App) -> Result<String, String> {
    #[cfg(test)]
    if let Some(answer) = tests::FAKE_ORCHESTRATOR
        .with_borrow_mut(|fake| fake.as_mut().map(|fake| fake(method, args)))
    {
        return answer;
    }
    if super::registry::instance(ORCHESTRATOR, cx).is_none() {
        return Err(PLUGIN_OFF.to_owned());
    }
    super::registry::call_as_host_quiet(ORCHESTRATOR, method, args, cx)
}

async fn send(
    opts: &mut Options,
    caller: Caller<'_>,
    progress: &Progress,
    cx: &mut AsyncApp,
) -> Reply {
    let Some(id) = opts.take_id() else {
        return fail("Which thread? `hal thread send <id> <text…>`");
    };
    let text = opts.text();
    if text.trim().is_empty() {
        return fail("Nothing to send.");
    }
    if id.trim().starts_with(REPLY_PREFIX) {
        return send_reply(id.trim(), text, opts, caller, cx).await;
    }
    let thread = match cx.update(|cx| find_in(&id, caller, cx)) {
        Ok(thread) => thread,
        Err(err) => return fail(err),
    };
    let (local_id, sender) = cx.update(|cx| (thread.read(cx).id.clone(), caller.sender(cx)));
    let shown = caller.q(&local_id);
    let result = deliver(&thread, &shown, text, opts.queue, sender, cx)
        .await
        .map(|(header, behind)| (local_id, header, behind));
    match result {
        // Waiting would only report that it needs the user, as a failure,
        // though the message is safely queued.
        Ok((id, header, true)) if opts.wait => ok(format!(
            "{header}\nNot waiting: it needs the user to answer first. `hal thread wait {}` once they have.",
            caller.q(&id)
        )),
        Ok((id, header, _)) if opts.wait => {
            progress.waiting(&id, &header, opts.timeout());
            let reply = wait(&thread, opts.timeout(), caller, cx).await;
            Reply { output: format!("{header}\n{}", reply.output), ..reply }
        }
        Ok((_, header, _)) => ok(header),
        Err(err) => fail(err),
    }
}

/// Send `text` to `thread` from `sender`, as `hal thread send` does: its
/// history read in first, steering a running turn unless `queue`. Its
/// header (`shown`: the thread's id as the caller reads it), and whether it
/// waits behind a prompt for the user.
pub(crate) async fn deliver(
    thread: &Entity<Thread>,
    shown: &str,
    text: String,
    queue: bool,
    sender: Option<Sender>,
    cx: &mut AsyncApp,
) -> Result<(String, bool), String> {
    load_history(thread, cx).await?;
    cx.update(|cx| {
        thread.update(cx, |t, cx| {
            let behind_prompt = behind_prompt(shown, t.has_pending_permission(), t.is_running())?;
            t.prepare_history()?;
            let before = t.item_count();
            if queue {
                t.queue_from(text, Vec::new(), sender, cx);
            } else if behind_prompt {
                t.queue_until_answered(text, Vec::new(), sender, cx);
            } else {
                t.send_from(text, Vec::new(), sender, cx);
            }
            match last_notice_error(t) {
                Some(err) if t.item_count() > before => Err(err),
                _ if behind_prompt => Ok((behind_prompt_header(shown, queue), true)),
                _ => Ok((format!("Sent to {shown}."), false)),
            }
        })
    })
}

/// `reply:<device>:<thread>`'s device id and thread id, if well formed: 32
/// hex digits and a UUID.
pub(super) fn reply_address(address: &str) -> Option<(&str, &str)> {
    let (device, thread) = address.strip_prefix(REPLY_PREFIX)?.split_once(':')?;
    let hex = device.len() == 32 && device.bytes().all(|b| b.is_ascii_hexdigit());
    (hex && uuid::Uuid::parse_str(thread).is_ok()).then_some((device, thread))
}

/// `hal thread send reply:<device>:<thread> …`: back over that computer's
/// link to its thread that wrote here. Only from a thread here, and without
/// `--wait`. Nothing is held: if that computer isn't connected, it fails.
async fn send_reply(
    address: &str,
    text: String,
    opts: &Options,
    caller: Caller<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    let Some((device, thread)) = reply_address(address) else {
        return fail(format!("“{address}” isn't a thread on another computer."));
    };
    if opts.wait {
        return fail(
            "`--wait` doesn't reach a thread on another computer: send the message, and it \
             answers with `hal thread send` if it needs to.",
        );
    }
    let Some(from) = caller.local() else {
        return fail("Only a thread's agent replies to a thread on another computer.");
    };
    let from = cx.update(|cx| {
        let found = find(from, cx).ok().map(|t| t.read(cx));
        hal_remote_proto::FromThread {
            id: from.to_owned(),
            title: found.and_then(|t| t.title.as_ref().map(ToString::to_string)),
            background: found.is_some_and(Thread::background),
            ..Default::default()
        }
    });
    let sent =
        cx.update(|cx| crate::remote::thread_message(device, thread, text, opts.queue, from, cx));
    let answer = match sent {
        Ok(answer) => answer,
        Err(err) => return fail(err),
    };
    match answer.await {
        Ok(None) => ok(format!("Sent to {address}.")),
        Ok(Some(err)) => fail(err),
        Err(_) => fail(
            "The other computer went away before it said whether the message arrived: it may \
             or may not have. Don't send it again; its thread can ask for it.",
        ),
    }
}

/// Whether a message to thread `id` is held behind a prompt waiting for the
/// user (`Ok(true)`), goes as usual (`Ok(false)`) or is refused. A steer
/// would land in a turn stopped on the user, so it's held: until the user
/// answers (a plain send) or the turn ends (`--queue`). A prompt on an idle
/// thread (a background agent's) has no turn to wait for, and a new turn
/// would settle it unanswered.
fn behind_prompt(id: &str, prompt: bool, running: bool) -> Result<bool, String> {
    match (prompt, running) {
        (false, _) => Ok(false),
        (true, true) => Ok(true),
        (true, false) => Err(format!("{id} is waiting for the user to answer a prompt.")),
    }
}

/// What `hal thread send` says of a message held behind a prompt.
fn behind_prompt_header(shown: &str, queue: bool) -> String {
    if queue {
        format!(
            "Queued for {shown}: it's waiting for the user to answer a prompt, and reads the message once that turn ends."
        )
    } else {
        format!(
            "Queued for {shown}: it waits for the user to answer a prompt, and goes to {shown} as soon as they do."
        )
    }
}

async fn load_history(thread: &Entity<Thread>, cx: &mut AsyncApp) -> Result<(), String> {
    if let Some(load) = cx.update(|cx| thread.update(cx, |thread, cx| thread.load_history(cx))) {
        load.await?;
    }
    Ok(())
}

/// Why a thread waits for the user, if it does: the rest of "Needs the
/// user:".
pub(crate) fn needs_you(t: &Thread) -> Option<&'static str> {
    if t.has_pending_permission() {
        Some("")
    } else if t.has_unconfirmed() {
        // The queue, the message just sent included, waits on it.
        Some(
            " a queued message may have been delivered before its agent stopped. \
             Nothing more is sent until the user sends it again or removes it.",
        )
    } else if t.waits_for_folder() {
        Some(
            " its folder is gone; the message waits until the user recreates the worktree \
             or moves the thread.",
        )
    } else {
        None
    }
}

/// Wait until the thread is idle or needs the user, then report. `None`:
/// no time limit.
async fn wait(
    thread: &Entity<Thread>,
    timeout: Option<Duration>,
    caller: Caller<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    if let Err(err) = load_history(thread, cx).await {
        return fail(err);
    }
    let deadline = timeout.map(|t| Instant::now() + t);
    // The turn may not have registered as running yet: give it a moment.
    let settle = Instant::now() + Duration::from_millis(1500);
    loop {
        let (running, needs_you) = cx.update(|cx| {
            let t = thread.read(cx);
            // A steered message Claude hasn't read yet starts a turn of its own,
            // and a held dispatch (worktree, resume, skills, or provider startup)
            // hasn't started its turn yet.
            let steering =
                t.outbox.iter().any(|o| o.state == crate::thread::OutgoingState::Steering);
            (t.is_running() || steering || t.has_pending_dispatch(), needs_you(t))
        });
        if let Some(why) = needs_you {
            return cx.update(|cx| {
                fail(format!("Needs the user:{why}\n{}", show(thread, 3, caller, cx)))
            });
        }
        if !running && Instant::now() > settle {
            return cx.update(|cx| ok(finished(thread, caller, cx)));
        }
        if let (Some(deadline), Some(timeout)) = (deadline, timeout)
            && Instant::now() > deadline
        {
            return cx.update(|cx| {
                fail(format!(
                    "Still working after {}s.\n{}",
                    timeout.as_secs(),
                    show(thread, 3, caller, cx)
                ))
            });
        }
        cx.background_executor().timer(Duration::from_millis(250)).await;
    }
}

/// The last turn's reply (and how it ended).
fn finished(thread: &Entity<Thread>, caller: Caller<'_>, cx: &App) -> String {
    let t = thread.read(cx);
    let mut out = format!("{} is idle.", caller.q(&t.id));
    let items = match t.history() {
        Ok(items) => items,
        Err(err) => return err,
    };
    let last_user =
        items.iter().rposition(|i| matches!(i.kind, ItemKind::User { .. })).unwrap_or(0);
    for item in &items[last_user..] {
        match &item.kind {
            ItemKind::Assistant { text, .. } if !text.trim().is_empty() => {
                out.push_str("\n\n");
                out.push_str(text.trim());
            }
            ItemKind::TurnEnd { result, .. } if result.is_error => {
                write!(out, "\n\nThe turn ended with an error ({}).", result.subtype).ok();
            }
            ItemKind::Notice { text, error: true, .. } => {
                out.push_str("\n\n");
                out.push_str(text.trim());
            }
            _ => {}
        }
    }
    out
}

/// `KEY=VALUE` words as a thread's environment ([`Thread::env`]).
fn parse_env(words: &[String]) -> Result<BTreeMap<String, String>, String> {
    words
        .iter()
        .map(|word| {
            let (key, value) =
                word.split_once('=').ok_or_else(|| format!("`{word}` isn't KEY=VALUE."))?;
            if !crate::thread::env_var_ok(key, value) {
                return Err(format!("`{word}` isn't a usable variable."));
            }
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Its `KEY=VALUE`s, joined by `sep`.
fn env_list(env: &BTreeMap<String, String>, sep: &str) -> String {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(sep)
}

fn show(thread: &Entity<Thread>, last: usize, caller: Caller<'_>, cx: &App) -> String {
    let t = thread.read(cx);
    let mut out = format!(
        "{}  {}\n{}  ·  {}  ·  {}{}",
        caller.q(&t.id),
        title(t),
        status(t),
        t.cwd.display(),
        t.model.as_deref().unwrap_or("default model"),
        if t.total_cost > 0. { format!("  ·  ${:.4}", t.total_cost) } else { String::new() },
    );
    if let Some(checkout) = &t.checkout {
        let head = checkout.branch.as_deref().or(checkout.commit.as_deref()).unwrap_or("?");
        let kind = if checkout.is_linked() { "worktree, " } else { "" };
        write!(out, "\nworking in {} ({kind}branch {head})", t.work_dir().display()).ok();
    } else if t.work_dir.is_some() {
        write!(out, "\nworking in {}", t.work_dir().display()).ok();
    }
    if let Some(line) = context_line(t.context.as_ref(), t.compactions) {
        out.push('\n');
        out.push_str(&line);
    }
    match &t.parent {
        Some(ThreadParent::Thread(id)) => {
            write!(out, "\nstarted by thread {}", caller.q(id)).ok();
        }
        Some(ThreadParent::Plugin(id)) => {
            write!(out, "\nstarted by plugin {id}").ok();
        }
        None => {}
    }
    if t.background() {
        out.push_str("\nbackground thread (finished alerts muted)");
        if let Some(id) = &t.reports_to {
            // A reply address stays as it is: it's what `send` takes.
            let id = if id.starts_with(REPLY_PREFIX) { id.clone() } else { caller.q(id) };
            write!(out, ", works for thread {id}").ok();
        }
    }
    for (kind, rules) in [("allow", &t.rules.allow), ("deny", &t.rules.deny), ("ask", &t.rules.ask)]
    {
        if !rules.is_empty() {
            write!(out, "\n{kind}: {}", rules.join(", ")).ok();
        }
    }
    if !t.env.is_empty() {
        let _ = write!(out, "\nenv: {}", env_list(&t.env, " "));
    }
    let running: Vec<_> =
        t.tasks.all().iter().filter(|task| task.background && task.is_running()).collect();
    if !running.is_empty() {
        write!(out, "\nrunning in the background ({}):", running.len()).ok();
        let now = crate::store::now_unix();
        for task in running {
            let secs = now.saturating_sub(task.started_at);
            write!(
                out,
                "\n  {}  {}  ({}, {}m {:02}s)",
                task.id,
                task.description,
                task.kind,
                secs / 60,
                secs % 60
            )
            .ok();
        }
    }
    let items = match t.history() {
        Ok(items) => items,
        Err(err) => return err,
    };
    let entries: Vec<String> = items.iter().filter_map(entry).collect();
    let skip = entries.len().saturating_sub(last);
    if skip > 0 {
        write!(out, "\n\n… {skip} earlier entries").ok();
    }
    for entry in &entries[skip..] {
        out.push_str("\n\n");
        out.push_str(entry);
    }
    out
}

/// How full the context window is, in whole percent (`None` when the
/// window's size isn't known).
fn context_percent(c: &ContextUsage) -> Option<u64> {
    (c.max_tokens > 0).then(|| c.total_tokens.saturating_mul(100) / c.max_tokens)
}

/// `show`'s line on the context window: what's used of how much, and how
/// often it was compacted. `None` when neither is known.
fn context_line(context: Option<&ContextUsage>, compactions: u32) -> Option<String> {
    let compacted = match compactions {
        0 => None,
        1 => Some("compacted once".to_owned()),
        n => Some(format!("compacted {n} times")),
    };
    let used = context.map(|c| {
        let mut used = format!("context: {} tokens", short_tokens(c.total_tokens));
        if c.max_tokens > 0 {
            write!(used, " of {}", short_tokens(c.max_tokens)).ok();
        }
        if let Some(percent) = context_percent(c) {
            write!(used, " ({percent}%)").ok();
        }
        if let Some(at) = c.auto_compact_at {
            write!(used, ", compacts at {}", short_tokens(at)).ok();
        }
        used
    });
    match (used, compacted) {
        (Some(used), Some(compacted)) => Some(format!("{used}  ·  {compacted}")),
        (Some(used), None) => Some(used),
        (None, Some(compacted)) => Some(format!("context: unknown  ·  {compacted}")),
        (None, None) => None,
    }
}

/// A token count, short: `950`, `12.3k`, `245k`, `1M`, `1.5M`.
fn short_tokens(n: u64) -> String {
    fn trim(x: f64, unit: &str) -> String {
        let s = if x < 100. { format!("{x:.1}") } else { format!("{x:.0}") };
        format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
    }
    // Rounding up to the next unit (999_999 is 1M, not 1000k).
    if n < 1_000 {
        n.to_string()
    } else if n < 999_500 {
        trim(n as f64 / 1e3, "k")
    } else {
        trim(n as f64 / 1e6, "M")
    }
}

/// One transcript item as text, or `None` for ones not worth showing.
fn entry(item: &Item) -> Option<String> {
    Some(match &item.kind {
        ItemKind::User { text, attachments, sender, .. } => {
            let from = sender.as_ref().map(|s| format!("from {}: ", s.name())).unwrap_or_default();
            let mut s = format!("› {from}{}", truncate(text.trim(), 2000));
            if !attachments.is_empty() {
                write!(s, " (+{} attachment(s))", attachments.len()).ok();
            }
            s
        }
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => truncate(text.trim(), 4000),
        ItemKind::Tool(tool) => {
            let mut s = format!(
                "[{}] {}",
                tool.name,
                truncate(&tool_summary(&tool.name, &tool.input), 160)
            );
            match &tool.permission {
                Some(PermissionState::Pending(_)) => {
                    s.push_str("  ← waiting for the user to allow it")
                }
                Some(PermissionState::Denied) => s.push_str("  (denied)"),
                _ => {}
            }
            if let Some(output) = &tool.output {
                let first = output.content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                let lines = output.content.lines().count();
                write!(
                    s,
                    "\n  {}{}{}",
                    if output.is_error { "error: " } else { "→ " },
                    truncate(first.trim(), 160),
                    if lines > 1 { format!(" (+{} lines)", lines - 1) } else { String::new() }
                )
                .ok();
            }
            s
        }
        ItemKind::TurnEnd { result, turn_cost } => format!(
            "— turn ended: {}{}",
            result.subtype,
            turn_cost.map(|c| format!(", ${c:.4}")).unwrap_or_default()
        ),
        ItemKind::Notice { text, error, .. } => {
            format!("{} {}", if *error { "! " } else { "· " }, truncate(text.trim(), 500))
        }
        _ => return None,
    })
}

/// The most telling field of a tool's input.
fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    if name == super::hal_rules::TOOL
        && let Some(command) = crate::ui::hal_command_line(input)
    {
        return command;
    }
    for key in ["command", "file_path", "path", "pattern", "url", "query", "description", "prompt"]
    {
        if let Some(value) = input.get(key).and_then(|v| v.as_str()) {
            return value.replace('\n', " ");
        }
    }
    let text = input.to_string();
    if text == "null" { String::new() } else { text }
}

/// An error notice the last action added (e.g. the CLI couldn't start).
fn last_notice_error(thread: &Thread) -> Option<String> {
    match thread.history().ok()?.last().map(|i| &i.kind) {
        Some(ItemKind::Notice { text, error: true, .. }) => Some(text.clone()),
        _ => None,
    }
}

/// The first 8 characters of an id (what `list` shows).
fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn age(secs: u64) -> String {
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// Where `hal thread new` starts a thread.
enum Where {
    /// In a new git worktree.
    Worktree(crate::git::NewWorktree),
    /// In a folder, placed off the main thread.
    Folder(app_state::Placed),
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::plugins::paths::PluginPath as _;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn sized(total_tokens: u64, max_tokens: u64, auto_compact_at: Option<u64>) -> ContextUsage {
        ContextUsage {
            categories: vec![],
            message_parts: vec![],
            total_tokens,
            max_tokens,
            auto_compact_at,
        }
    }

    const SERVER: &str = "0123456789abcdef";
    const DEVICE: &str = "00112233445566778899aabbccddeeff";
    const FROM: &str = "5d2c0000-1111-2222-3333-444455556666";

    fn remote(background: bool) -> RemoteCaller {
        RemoteCaller {
            device: DEVICE.into(),
            device_name: "Ada's MacBook Pro".into(),
            from: Some(hal_remote_proto::FromThread {
                id: FROM.into(),
                title: Some("Coordinator".into()),
                background,
                deny: vec!["Bash(rm:*)".into()],
                ask: vec!["Bash(git push:*)".into()],
            }),
            server: SERVER.into(),
        }
    }

    /// A git repository at `repo` with one commit, and its folder `sub`.
    pub(crate) fn repo_with_sub(repo: &Path) {
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let ok =
                std::process::Command::new("git").args(git).current_dir(repo).status().unwrap();
            assert!(ok.success());
        }
    }

    /// With /repo and /repo/sub both open, a named worktree started from
    /// /repo/sub is filed under /repo, so its role comes from /repo's
    /// roles; a thread in /repo/sub itself takes /repo/sub's.
    #[test]
    fn a_named_worktree_takes_the_roles_of_its_main_checkouts_project() {
        let app = crate::plugins::registry::tests::bare_app();
        let base = setting_up(&app);
        repo_with_sub(&base.join("repo"));
        let repo = dunce::canonicalize(base.join("repo")).unwrap();
        let sub = repo.join("sub");
        app.update(|cx| {
            app_state::get(cx).update(cx, |s, cx| {
                s.add_project_now(repo.clone(), cx);
                s.add_project_now(sub.clone(), cx);
            });
        });
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Vec<String>>::new()));
        let seen = calls.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, args| {
            if method == "resolve" {
                seen.borrow_mut().push(args.to_vec());
            }
            Ok(r#"{"role":"builder","title":"Builder","prompt":"Build it.","model":null,
                "effort":null,"account":null,"reason":"it lists no models"}"#
                .to_owned())
        })));
        let new = |extra: &str| {
            run_in(
                &app,
                &format!("new --cwd {} {extra} --role builder", sub.display()),
                &remote(true),
            )
        };
        let (ok, out) = new("--worktree w1");
        assert!(ok, "{out}");
        let (ok, out) = new("");
        assert!(ok, "{out}");
        FAKE_ORCHESTRATOR.set(None);
        let calls = calls.borrow();
        assert_eq!(calls[0], ["builder", "--project", &repo.plugin_path()]);
        assert_eq!(calls[1], ["builder", "--project", &sub.plugin_path()]);
        std::fs::remove_dir_all(&base).ok();
    }

    /// `hal thread <args>` run for `caller` in a bare app, to the end.
    fn run_in(app: &gpui::TestAppContext, args_: &str, caller: &RemoteCaller) -> (bool, String) {
        let out = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (o, words, caller) = (out.clone(), args(args_), caller.clone());
        app.to_async()
            .spawn(async move |cx| {
                let reply =
                    run(&words, Path::new(""), Caller::Remote(&caller), &Progress::default(), cx)
                        .await;
                *o.borrow_mut() = Some((reply.ok, reply.output));
            })
            .detach();
        app.run_until_parked();
        out.borrow_mut().take().expect("it finished")
    }

    /// The thread a remote caller started.
    fn worker(cx: &App) -> Entity<Thread> {
        threads(cx).into_iter().find(|t| t.read(cx).reports_to.is_some()).expect("a worker")
    }

    #[test]
    fn a_remote_callers_worker_reports_back_and_has_no_parent() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = std::env::temp_dir().join(format!("hal-330-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let caller = remote(true);
        // No folder there: refused, nothing made.
        let (ok, out) = run_in(&app, "new go", &caller);
        assert!(!ok && out.contains("--cwd"), "{out}");
        let (ok, out) = run_in(&app, "new --cwd relative go", &caller);
        assert!(!ok && out.contains("--cwd"), "{out}");
        let (ok, out) = run_in(&app, &format!("new --cwd {}", dir.display()), &caller);
        assert!(ok, "{out}");
        // Its id comes back qualified, and it works for the caller.
        assert!(out.starts_with(&format!("Started thread remote:{SERVER}:")), "{out}");
        assert!(out.contains("works for this thread"), "{out}");
        app.update(|cx| {
            let worker = worker(cx);
            let worker = worker.read(cx);
            assert_eq!(worker.reports_to.as_deref(), Some(&*format!("reply:{DEVICE}:{FROM}")));
            assert_eq!(worker.parent, None);
            // The caller's deny and ask rules, as a local caller's would.
            assert_eq!(worker.rules.deny, ["Bash(rm:*)"]);
            assert_eq!(worker.rules.ask, ["Bash(git push:*)"]);
            assert!(worker.rules.allow.is_empty());
            // Background, as its caller is.
            assert!(worker.background());
            let note = worker.worker_prompt().unwrap();
            assert!(note.contains(&format!("hal thread send reply:{DEVICE}:{FROM}")), "{note}");
            assert!(note.contains("final reply"), "{note}");
        });
        // Listed and shown with qualified ids; its reply address as it is.
        let (_, list) = run_in(&app, "list", &caller);
        assert!(list.lines().all(|l| l.starts_with(&format!("remote:{SERVER}:"))), "{list}");
        let id = app.update(|cx| worker(cx).read(cx).id.clone());
        let (ok, shown) = run_in(&app, &format!("show {id}"), &caller);
        assert!(ok && shown.starts_with(&format!("remote:{SERVER}:{id}")), "{shown}");
        assert!(shown.contains(&format!("works for thread reply:{DEVICE}:{FROM}")), "{shown}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_remote_caller_is_told_of_missing_threads_in_its_own_ids() {
        let app = crate::plugins::registry::tests::bare_app();
        let (ok, out) = run_in(&app, "show zzzz", &remote(false));
        assert!(!ok, "{out}");
        assert!(out.contains(&format!("“remote:{SERVER}:zzzz”")), "{out}");
        assert!(out.contains(&format!("`hal thread list --on {SERVER}`")), "{out}");
        let (_, out) = run_in(&app, "unarchive zzzz", &remote(false));
        assert!(out.contains(&format!("`hal thread list --archived --on {SERVER}`")), "{out}");
    }

    #[test]
    fn a_remote_callers_messages_are_its_threads_not_the_users() {
        let sender = remote(false).sender();
        let Sender::Thread { id, title } = &sender else { panic!("{sender:?}") };
        assert_eq!(id, &format!("reply:{DEVICE}:{FROM}"));
        assert_eq!(title.as_deref(), Some("Coordinator on Ada's MacBook Pro"));
        // Not the user: it doesn't move a background thread to the front.
        assert!(!sender.is_user());
        // From a terminal there (no thread): the user at that computer.
        let user = RemoteCaller { from: None, ..remote(false) };
        assert!(user.sender().is_user());
        assert_eq!(user.reply_to(), None);
        assert_eq!(Caller::Remote(&user).q("t1"), format!("remote:{SERVER}:t1"));
        assert_eq!(Caller::Local("x").q("t1"), "t1");
    }

    #[test]
    fn reply_addresses_and_remote_ids_are_never_local() {
        let address = format!("reply:{DEVICE}:{FROM}");
        assert_eq!(reply_address(&address), Some((DEVICE, FROM)));
        for bad in [
            format!("reply:{DEVICE}:not-a-uuid"),
            format!("reply:abc:{FROM}"),
            format!("remote:{SERVER}:{FROM}"),
            FROM.to_owned(),
        ] {
            assert_eq!(reply_address(&bad), None, "{bad}");
        }
        assert!(refuse_remote(&address).unwrap_err().contains("send"));
        assert!(refuse_remote(&format!("remote:{SERVER}:{FROM}")).is_err());
        assert!(refuse_remote(FROM).is_ok());
    }

    #[test]
    #[cfg_attr(windows, ignore = "assumes POSIX paths, symlinks or the Mac's modifiers (#531)")]
    fn relative_paths_need_a_folder() {
        assert_eq!(resolve(Path::new(""), "/srv/a"), Ok("/srv/a".into()));
        assert!(resolve(Path::new(""), "a").is_err());
        assert_eq!(resolve(Path::new("/w"), "a"), Ok("/w/a".into()));
    }

    #[test]
    fn messages_wait_behind_a_running_turns_prompt() {
        assert_eq!(behind_prompt("t", false, true), Ok(false));
        assert_eq!(behind_prompt("t", false, false), Ok(false));
        assert_eq!(behind_prompt("t", true, true), Ok(true));
        // A background agent's prompt on an idle thread: nothing to wait for.
        let idle = behind_prompt("t", true, false).unwrap_err();
        assert_eq!(idle, "t is waiting for the user to answer a prompt.");
    }

    #[test]
    fn a_held_message_says_when_it_goes() {
        let plain = behind_prompt_header("t", false);
        assert!(plain.contains("as soon as they do"), "{plain}");
        let queued = behind_prompt_header("t", true);
        assert!(queued.contains("once that turn ends"), "{queued}");
    }

    #[test]
    fn token_counts_read_short() {
        let cases = [
            (950, "950"),
            (12_345, "12.3k"),
            (245_300, "245k"),
            (999_999, "1M"),
            (1_000_000, "1M"),
            (1_500_000, "1.5M"),
        ];
        for (n, want) in cases {
            assert_eq!(short_tokens(n), want, "{n}");
        }
    }

    #[test]
    fn context_line_says_how_full_and_how_often_compacted() {
        assert_eq!(context_line(None, 0), None);
        assert_eq!(
            context_line(Some(&sized(870_000, 1_000_000, Some(967_000))), 2).as_deref(),
            Some("context: 870k tokens of 1M (87%), compacts at 967k  ·  compacted 2 times")
        );
        assert_eq!(
            context_line(Some(&sized(19_859, 258_400, None)), 0).as_deref(),
            Some("context: 19.9k tokens of 258k (7%)")
        );
        assert_eq!(context_line(None, 1).as_deref(), Some("context: unknown  ·  compacted once"));
        assert_eq!(context_percent(&sized(5, 0, None)), None);
    }

    #[test]
    fn new_thread_setup_options() {
        let opts = Options::parse(&args(
            "--title Worker --deny Bash(git_push:*) --deny Bash(git_merge:*) --ask WebFetch \
             --allow Edit --parent none --instructions-file notes.md fix the bug",
        ))
        .unwrap();
        assert_eq!(opts.title.as_deref(), Some("Worker"));
        assert_eq!(opts.deny, ["Bash(git_push:*)", "Bash(git_merge:*)"]);
        assert_eq!(opts.ask, ["WebFetch"]);
        assert_eq!(opts.allow, ["Edit"]);
        assert_eq!(opts.parent.as_deref(), Some("none"));
        assert_eq!(opts.instructions_file.as_deref(), Some("notes.md"));
        assert_eq!(opts.text(), "fix the bug");
        assert!(Options::parse(&args("--deny")).is_err());
    }

    pub(crate) type Fake = Box<dyn FnMut(&str, &[String]) -> Result<String, String>>;

    /// A call to the composer: (method, args).
    pub(super) type ComposerCall = (String, Vec<String>);

    thread_local! {
        /// Makes a new thread's first message fail (`new`).
        pub(super) static SEND_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// The composer's calls, instead of making them, while set.
        pub(super) static COMPOSER_CALLS: std::cell::RefCell<Option<Vec<ComposerCall>>> =
            const { std::cell::RefCell::new(None) };
        /// Stands in for the orchestrator plugin (`call_orchestrator`).
        pub(crate) static FAKE_ORCHESTRATOR: std::cell::RefCell<Option<Fake>> =
            std::cell::RefCell::new(None);
    }

    fn answer() -> RoleAnswer {
        RoleAnswer {
            role: "builder".into(),
            title: "Builder".into(),
            prompt: "Role: you are the builder.".into(),
            model: Some("hal.claude:claude-opus-5-5".into()),
            effort: Some("medium".into()),
            account: Some("work".into()),
            reason: "Opus 5.5 on Work (1st choice, 82% left)".into(),
        }
    }

    /// `--role`'s choice is taken whole: model, effort and account.
    #[test]
    fn a_roles_choice_is_taken_whole() {
        let answer = answer();
        let mut opts = Options::parse(&args("--role builder go")).unwrap();
        assert_eq!(opts.role.as_deref(), Some("builder"));
        answer.apply(&mut opts).unwrap();
        assert_eq!(opts.model.as_deref(), Some("hal.claude:claude-opus-5-5"));
        assert_eq!(
            (opts.effort.as_deref(), opts.account.as_deref()),
            (Some("medium"), Some("work"))
        );
        // An effort or account given would split the choice: refused.
        for given in ["--effort high", "--account personal"] {
            let mut opts = Options::parse(&args(&format!("--role builder {given} go"))).unwrap();
            let err = answer.apply(&mut opts).unwrap_err();
            assert!(err.contains("Give --model too"), "{err}");
        }
        // A model given: the role gives only its prompt.
        let mut opts =
            Options::parse(&args("--role builder --model hal.codex:x --effort high go")).unwrap();
        answer.apply(&mut opts).unwrap();
        assert_eq!(opts.model.as_deref(), Some("hal.codex:x"));
        assert_eq!((opts.effort.as_deref(), opts.account), (Some("high"), None));
        assert_eq!(
            answer.instructions(Some("Mine.".into())).as_deref(),
            Some("Mine.\n\nRole: you are the builder.")
        );
        assert_eq!(answer.instructions(None).as_deref(), Some("Role: you are the builder."));
        let blank = RoleAnswer { prompt: " ".into(), ..RoleAnswer::default() };
        assert_eq!(blank.instructions(Some("Mine.".into())).as_deref(), Some("Mine."));
        // A model the role didn't choose is named in the reason.
        let inherited = RoleAnswer { model: None, reason: "it lists no models".into(), ..answer };
        assert_eq!(
            inherited.reason_for(Some("hal.claude:opus"), Some("personal")),
            "it lists no models: hal.claude:opus on account personal"
        );
    }

    /// A thread folder for one test, and the app with whatever it starts
    /// with already there.
    fn setting_up(app: &gpui::TestAppContext) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-709-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        run_in(app, "list", &remote(true));
        dir
    }

    /// With the orchestrator plugin off, `--role` says so and starts nothing;
    /// without it, a thread starts as before.
    #[test]
    fn a_role_without_the_plugin_starts_nothing() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let caller = remote(true);
        let count = || app.update(|cx| threads(cx).len());
        let before = count();
        let (ok, out) =
            run_in(&app, &format!("new --cwd {} --role builder go", dir.display()), &caller);
        assert!(!ok, "{out}");
        assert!(out.contains("need the Orchestrator plugin"), "{out}");
        assert_eq!(count(), before, "no thread was started: {out}");
        let (ok, out) = run_in(&app, &format!("new --cwd {}", dir.display()), &caller);
        assert!(ok, "{out}");
        assert_eq!(count(), before + 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The plugin refusing a role (unknown, or none of its models usable)
    /// starts nothing and passes its reasons on.
    #[test]
    fn a_refused_role_starts_nothing() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let count = || app.update(|cx| threads(cx).len());
        let before = count();
        for refusal in [
            "No role “nope”. The roles: coordinator, builder.",
            "No model of role “Builder” can be used now:\n- 1st, Opus 5.5: its model isn't offered now",
        ] {
            FAKE_ORCHESTRATOR.set(Some(Box::new(move |_, _| Err(refusal.to_owned()))));
            let (ok, out) =
                run_in(&app, &format!("new --cwd {} --role nope go", dir.display()), &remote(true));
            assert!(!ok && out.contains(refusal), "{out}");
            assert_eq!(count(), before, "{out}");
        }
        FAKE_ORCHESTRATOR.set(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A started thread is recorded with what it really got, its message
    /// sent or not, and the reason says it.
    #[test]
    fn a_started_thread_is_recorded() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, Vec<String>)>::new()));
        let seen = calls.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, args| {
            seen.borrow_mut().push((method.to_owned(), args.to_vec()));
            Ok(match method {
                // A role with no models: the parent's.
                "resolve" => r#"{"role":"builder","title":"Builder","prompt":"Build it.",
                    "model":null,"effort":null,"account":null,
                    "reason":"it lists no models: its parent's model"}"#
                    .to_owned(),
                _ => String::new(),
            })
        })));
        // Its first message fails: it exists all the same, so it's recorded.
        SEND_FAILS.set(true);
        let (ok, out) =
            run_in(&app, &format!("new --cwd {} --role builder go", dir.display()), &remote(true));
        SEND_FAILS.set(false);
        FAKE_ORCHESTRATOR.set(None);
        assert!(!ok && out.contains("didn't go out"), "{out}");
        let calls = calls.borrow();
        // The role from the roles of the project it's filed under.
        let project = dunce::canonicalize(&dir).unwrap().plugin_path();
        assert_eq!(calls[0], ("resolve".to_owned(), args(&format!("builder --project {project}"))));
        let (method, args) = calls.last().expect("recorded");
        assert_eq!(method, "record", "{out}");
        let id = app.update(|cx| worker(cx).read(cx).id.clone());
        assert_eq!(args[0], id);
        let record: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
        assert_eq!(record["role"], "builder");
        let reason = record["reason"].as_str().unwrap();
        assert!(reason.starts_with("it lists no models: its parent's model: "), "{reason}");
        // Its instructions carry the role's prompt.
        let instructions = app.update(|cx| worker(cx).read(cx).instructions.clone());
        assert_eq!(instructions.as_deref(), Some("Build it."));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `hal thread <args>` run from no thread (a shell), to the end.
    fn run_here(app: &gpui::TestAppContext, args_: &str) -> (bool, String) {
        let out = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (o, words) = (out.clone(), args(args_));
        app.to_async()
            .spawn(async move |cx| {
                let reply =
                    run(&words, Path::new(""), Caller::None, &Progress::default(), cx).await;
                *o.borrow_mut() = Some((reply.ok, reply.output));
            })
            .detach();
        app.run_until_parked();
        out.borrow_mut().take().expect("it finished")
    }

    /// A model the role chose with no effort doesn't take its parent's
    /// effort, and the record holds the model and account it got, also
    /// when its first message didn't go out.
    #[test]
    fn a_role_chosen_model_keeps_its_own_effort() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        // Two providers: the parent's model takes xhigh, the role's none.
        let (big, small) = ("test.r709-big", "test.r709-small");
        for (id, effort) in [(big, r#"["high","xhigh"]"#), (small, "[]")] {
            let info = format!(
                r#"{{"name":"{id}","available":true,"models":[{{"value":"m1",
                    "display_name":"M1","description":"","effort_levels":{effort}}}]}}"#
            );
            crate::agent::plugins::provide(id, &info).unwrap();
            crate::agent::plugins::load_for_test(id);
        }
        app.update(|cx| {
            let json = r#"{"default":"main","list":[{"id":"main","name":"Main"},
                {"id":"work","name":"Work"}]}"#;
            crate::plugins::channels::publish_for_test(small, "hal.accounts/v1", "list", json, cx);
        });
        let (ok, out) =
            run_here(&app, &format!("new --cwd {} --model {big}:m1 --effort xhigh", dir.display()));
        assert!(ok, "{out}");
        let parent = out.split_whitespace().nth(2).unwrap().trim_end_matches('.').to_owned();
        let records = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let seen = records.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, args| {
            if method == "record" {
                seen.borrow_mut().push(args[1].clone());
            }
            Ok(format!(
                r#"{{"role":"builder","title":"Builder","prompt":"Build it.",
                    "model":"{small}:m1","effort":null,"account":"work",
                    "reason":"M1 on Work (1st choice)"}}"#
            ))
        })));
        SEND_FAILS.set(true);
        let (ok, out) = run_here(
            &app,
            &format!("new --cwd {} --parent {parent} --role builder go", dir.display()),
        );
        SEND_FAILS.set(false);
        FAKE_ORCHESTRATOR.set(None);
        assert!(!ok && out.contains("didn't go out"), "{out}");
        let (effort, model, account) = app.update(|cx| {
            let mine = |t: &Entity<Thread>| {
                t.read(cx).parent == Some(ThreadParent::Thread(parent.clone()))
            };
            let read = |child: Entity<Thread>| {
                let t = child.read(cx);
                (t.effort.clone(), t.effective_model(cx), t.account_id(cx))
            };
            threads(cx).into_iter().find(mine).map(read).expect("the role's thread")
        });
        assert_eq!(effort, None, "not the parent's xhigh");
        assert_eq!(model.as_deref(), Some(format!("{small}:m1").as_str()));
        assert_eq!(account.as_deref(), Some("work"));
        let record: serde_json::Value = serde_json::from_str(&records.borrow()[0]).unwrap();
        assert_eq!(record["model"], format!("{small}:m1"));
        assert_eq!(record["account"], "work");
        for id in [big, small] {
            crate::agent::plugins::forget(id);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn subcommand_usage() {
        let new = usage(Some("new"));
        assert!(
            new.starts_with("  hal thread new [options]") && new.contains("(until it's done)"),
            "{new}"
        );
        assert!(!new.contains("hal thread send"), "{new}");
        // It takes no <id>, so no note about them; `wait` does.
        assert!(!new.contains("<id> is"));
        let wait = usage(Some("wait"));
        assert!(
            wait.starts_with("  hal thread wait") && wait.contains("<id> is a thread id"),
            "{wait}"
        );
        // Aliases, and both `list` entries.
        assert_eq!(usage(Some("ls")).matches("hal thread list").count(), 2);
        assert!(usage(Some("background")).starts_with("  hal thread background"));
        assert!(usage(Some("silent")).starts_with("  hal thread background"));
        assert_eq!(usage(Some("nope")), HELP);
    }

    #[test]
    fn slugs_match_mentions() {
        assert_eq!(
            title_slug("Let's build a few new themes for the app, add li…"),
            "let-s-build-a-few-new-themes-for-the-app-add-li"
        );
        assert_eq!(title_slug("Fix the build!"), "fix-the-build");
        assert_eq!(title_slug("…"), "untitled");
    }

    #[test]
    fn timeout_zero_means_no_limit() {
        let opts = Options::parse(&args("wait abc --timeout 0")).unwrap();
        assert_eq!(opts.timeout(), None);
        let opts = Options::parse(&args("wait abc")).unwrap();
        assert_eq!(opts.timeout(), Some(DEFAULT_WAIT));
    }

    #[test]
    fn options_split_flags_from_words() {
        let o = Options::parse(&args("--cwd sub --wait fix the bug --last 3")).unwrap();
        assert_eq!(o.cwd.as_deref(), Some("sub"));
        assert!(o.wait);
        assert_eq!(o.last, Some(3));
        assert_eq!(o.text(), "fix the bug");
        let o = Options::parse(&args("--workspace new --pane pane-5 go")).unwrap();
        assert_eq!((o.workspace.as_deref(), o.pane.as_deref()), (Some("new"), Some("pane-5")));
        assert!(Options::parse(&args("--workspace")).is_err());
        // `--` ends options.
        let o = Options::parse(&args("abcd -- --wait is text")).unwrap();
        assert!(!o.wait);
        assert_eq!(o.words, args("abcd --wait is text"));
        // `--mode` is gone, and says so rather than becoming part of a prompt.
        let err = Options::parse(&args("--mode plan go")).err().unwrap();
        assert!(err.contains("auto"), "{err}");
        // Unknown options aren't text: they'd become a prompt.
        assert!(Options::parse(&args("abcd --bogus")).is_err());
        assert!(Options::parse(&args("abcd -- --bogus")).is_ok());
        assert!(Options::parse(&args("--help")).unwrap().help);
        assert!(Options::parse(&args("abcd -h")).unwrap().help);
        assert!(Options::parse(&args("--background go")).unwrap().background);
        assert!(Options::parse(&args("--silent go")).unwrap().background);
        assert!(Options::parse(&args("--model")).is_err());
        let opts = Options::parse(&args("new --env A=1 --env B=x=y hi")).unwrap();
        assert_eq!(opts.env, ["A=1", "B=x=y"]);
        assert_eq!(
            parse_env(&opts.env).unwrap(),
            BTreeMap::from([("A".into(), "1".into()), ("B".into(), "x=y".into())])
        );
        assert_eq!(parse_env(&["C=".into()]).unwrap()["C"], "");
        assert!(parse_env(&["NOVALUE".into()]).is_err());
        assert!(parse_env(&["=1".into()]).is_err());
    }

    #[test]
    fn tool_summary_picks_the_telling_field() {
        assert_eq!(
            tool_summary("Bash", &serde_json::json!({"command": "ls\n-la", "description": "x"})),
            "ls -la"
        );
        assert_eq!(tool_summary("Read", &serde_json::json!({"file_path": "/a"})), "/a");
        assert_eq!(tool_summary("X", &serde_json::Value::Null), "");
        // Only the `hal` tool's `args` are a `hal` command.
        let args = serde_json::json!({"args": ["thread", "list"]});
        assert_eq!(tool_summary("mcp__hal__hal", &args), "hal thread list");
        assert_eq!(tool_summary("mcp__other__run", &args), r#"{"args":["thread","list"]}"#);
    }
    /// A fresh thread with Orchestrate on, as `hal.composer` sends it.
    fn first_send(app: &gpui::TestAppContext, dir: &Path) -> String {
        run_in(app, &format!("new --cwd {}", dir.display()), &remote(true));
        app.update(|cx| threads(cx)[0].read(cx).id.clone())
    }

    fn orchestrate(app: &gpui::TestAppContext, id: &str, worktree: bool) {
        let mut envelope = crate::thread::Envelope::default();
        envelope.meta.insert(crate::thread::ROLE_META.to_owned(), "coordinator".to_owned());
        if worktree {
            envelope.meta.insert(crate::thread::ROLE_WORKTREE_META.to_owned(), String::new());
        }
        let attachment = super::super::runtime::t::Attachment {
            path: "/tmp/example-mock.png".to_owned(),
            media_type: "image/png".to_owned(),
            name: "example-mock.png".to_owned(),
        };
        let send = super::super::runtime::Effect::Send {
            thread: id.to_owned(),
            text: "Add a CSV export.".to_owned(),
            attachments: vec![attachment],
            envelope,
        };
        app.update(|cx| super::super::registry::apply_effects("hal.composer", vec![send], cx));
    }

    fn find(app: &gpui::TestAppContext, id: &str) -> Entity<Thread> {
        app.update(|cx| app_state::get(cx).read(cx).thread(id, cx).expect("the thread"))
    }

    /// The composer's Orchestrate toggle: the host applies the role to the
    /// draft thread at its first send, records it, then sends.
    #[test]
    fn the_first_send_applies_the_role() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let id = first_send(&app, &dir);
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, Vec<String>)>::new()));
        let seen = calls.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, args| {
            seen.borrow_mut().push((method.to_owned(), args.to_vec()));
            Ok(match method {
                "resolve" => r#"{"role":"coordinator","title":"Coordinator","prompt":"Coordinate.",
                    "model":"hal.claude:sonnet","effort":"high","account":null,
                    "reason":"Sonnet (1st choice, 80% left)"}"#
                    .to_owned(),
                _ => String::new(),
            })
        })));
        let draft = find(&app, &id);
        app.update(|cx| find_mut_instructions(&draft, cx));
        orchestrate(&app, &id, false);
        FAKE_ORCHESTRATOR.set(None);
        let thread = find(&app, &id);
        let (model, effort, instructions, sent) = app.update(|cx| {
            let t = thread.read(cx);
            (
                t.model.clone(),
                t.effort.clone(),
                t.instructions.clone(),
                t.item_count() > 0 || !t.outbox.is_empty(),
            )
        });
        assert_eq!(model.as_deref(), Some("hal.claude:sonnet"));
        assert_eq!(effort.as_deref(), Some("high"));
        assert_eq!(instructions.as_deref(), Some("Mine.\n\nCoordinate."));
        assert!(sent, "the message went out");
        let calls = calls.borrow();
        let project = app.update(|cx| app_state::get(cx).read(cx).project_of(&thread)).unwrap();
        let project = project.plugin_path();
        assert_eq!(calls[0].1, ["coordinator", "--project", &project], "its project's roles");
        let (method, args) = &calls[1];
        assert_eq!((method.as_str(), args[0].as_str()), ("record", id.as_str()));
        assert!(args[1].contains("\"role\":\"coordinator\""), "{}", args[1]);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn find_mut_instructions(thread: &Entity<Thread>, cx: &mut App) {
        thread.update(cx, |t, _| t.set_instructions(Some("Mine.".into())));
    }

    /// Notifications as `hal notifications` lists them.
    fn toasts(app: &gpui::TestAppContext) -> String {
        app.update(|cx| super::super::notifications::describe(cx))
    }

    /// A role the plugin refuses (or the plugin off): nothing is sent, the
    /// thread stays as it was, no worktree is started, the composer gets its
    /// draft back (text and attachment) and a toast says why, opening
    /// nothing, so it shows on the thread on screen too.
    #[test]
    fn a_refused_role_sends_nothing_and_leaves_the_draft() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let id = first_send(&app, &dir);
        let snapshot = |app: &gpui::TestAppContext| {
            let thread = find(app, &id);
            app.update(|cx| {
                let t = thread.read(cx);
                (
                    t.model.clone(),
                    t.instructions.clone(),
                    t.item_count(),
                    t.outbox.len(),
                    t.cwd.clone(),
                )
            })
        };
        let before = snapshot(&app);
        COMPOSER_CALLS.set(Some(Vec::new()));
        // The plugin isn't on in this app: refused with that reason.
        orchestrate(&app, &id, false);
        assert_eq!(snapshot(&app), before);
        let shown = toasts(&app);
        assert!(shown.contains("need the Orchestrator plugin"), "{shown}");
        assert!(!shown.contains("opens"), "it opens nothing: {shown}");
        FAKE_ORCHESTRATOR.set(Some(Box::new(|_, _| {
            Err("No model of role “Coordinator” can be used now".to_owned())
        })));
        orchestrate(&app, &id, false);
        FAKE_ORCHESTRATOR.set(None);
        assert_eq!(snapshot(&app), before, "still a draft: no items, nothing queued, same folder");
        assert!(toasts(&app).contains("can be used now"));
        let back = ("restore-draft".to_owned(), vec![id.clone()]);
        let calls = COMPOSER_CALLS.take().expect("spied");
        assert_eq!(calls, [back.clone(), back], "the draft went back to the composer");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new worktree chosen in a folder with no git checkout: refused
    /// before the role is asked for, so nothing changes and nothing is sent.
    #[test]
    fn a_missing_checkout_refuses_before_the_role() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let id = first_send(&app, &dir);
        let asked = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = asked.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |_, _| {
            seen.set(true);
            Ok(r#"{"role":"coordinator","title":"Coordinator","prompt":"Coordinate.",
                "model":null,"effort":null,"account":null,"reason":"r"}"#
                .to_owned())
        })));
        COMPOSER_CALLS.set(Some(Vec::new()));
        orchestrate(&app, &id, true);
        FAKE_ORCHESTRATOR.set(None);
        assert!(!asked.get(), "the role wasn't applied");
        let thread = find(&app, &id);
        let (instructions, sent) =
            app.update(|cx| (thread.read(cx).instructions.clone(), thread.read(cx).item_count()));
        assert_eq!((instructions, sent), (None, 0));
        let calls = COMPOSER_CALLS.take().expect("spied");
        assert_eq!(calls, [("restore-draft".to_owned(), vec![id])]);
        assert!(toasts(&app).contains("main checkout"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The move to the new worktree refused: the message isn't sent, and
    /// nothing of the role stays on the draft, so that with Orchestrate off
    /// it goes out as an ordinary conversation.
    #[test]
    fn a_refused_worktree_leaves_no_coordinator() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let id = first_send(&app, &dir);
        let thread = find(&app, &id);
        let draft = || {
            app.update(|cx| {
                let t = thread.read(cx);
                let picks = (t.effective_model(cx), t.account_id(cx), t.effort.clone());
                (t.instructions.clone(), picks)
            })
        };
        app.update(|cx| {
            thread.update(cx, |t, _| {
                t.checkout = Some(crate::git::Checkout {
                    root: dir.clone(),
                    branch: Some("main".into()),
                    commit: None,
                    main: Some(dir.clone()),
                });
                t.pend_worktree_for_test();
            });
        });
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let seen = calls.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, _| {
            seen.borrow_mut().push(method.to_owned());
            Ok(r#"{"role":"coordinator","title":"Coordinator","prompt":"Coordinate.",
                "model":"hal.claude:opus","effort":"high","account":"work","reason":"r"}"#
                .to_owned())
        })));
        COMPOSER_CALLS.set(Some(Vec::new()));
        let before = draft();
        orchestrate(&app, &id, true);
        FAKE_ORCHESTRATOR.set(None);
        assert!(calls.borrow().is_empty(), "neither given nor recorded");
        assert_eq!(draft(), before);
        assert_eq!(app.update(|cx| thread.read(cx).item_count()), 0);
        let back = COMPOSER_CALLS.take().expect("spied");
        assert_eq!(back, [("restore-draft".to_owned(), vec![id])]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `--role` records the worker before plugins hear it was made: its
    /// first checkpoint knows its role.
    #[test]
    fn a_worker_is_recorded_before_it_is_announced() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let order = std::rc::Rc::new(std::cell::RefCell::new(Vec::<&str>::new()));
        let seen = order.clone();
        app.update(|cx| {
            cx.subscribe(&app_state::get(cx), move |_, event, _| {
                if matches!(event, app_state::AppEvent::ThreadCreated(_)) {
                    seen.borrow_mut().push("created");
                }
            })
            .detach();
        });
        let seen = order.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, _| {
            seen.borrow_mut().push(if method == "record" { "recorded" } else { "resolved" });
            Ok(match method {
                "resolve" => r#"{"role":"builder","title":"Builder","prompt":"Build it.",
                    "model":null,"effort":null,"account":null,"reason":"r"}"#
                    .to_owned(),
                _ => String::new(),
            })
        })));
        let (ok, out) =
            run_in(&app, &format!("new --cwd {} --role builder", dir.display()), &remote(true));
        FAKE_ORCHESTRATOR.set(None);
        assert!(ok, "{out}");
        assert_eq!(*order.borrow(), ["resolved", "recorded", "created"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The toggle on a thread that has started does nothing: the message
    /// goes as it would, and the plugin isn't asked.
    #[test]
    fn a_started_thread_keeps_its_model() {
        let app = crate::plugins::registry::tests::bare_app();
        let dir = setting_up(&app);
        let id = first_send(&app, &dir);
        let thread = find(&app, &id);
        app.update(|cx| thread.update(cx, |t, _| t.session_id = Some("s".into())));
        let asked = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = asked.clone();
        FAKE_ORCHESTRATOR.set(Some(Box::new(move |_, _| {
            seen.set(true);
            Err("asked".to_owned())
        })));
        let applied = app.update(|cx| start_with_role(&id, "coordinator", true, "go", cx));
        FAKE_ORCHESTRATOR.set(None);
        assert_eq!(applied, Ok(()));
        assert!(!asked.get());
        std::fs::remove_dir_all(&dir).ok();
    }
}
