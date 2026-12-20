//! The socket the `hal` command talks to (see `src/bin/hal/main.rs`).
//!
//! One request per connection: a JSON line `{"args": [...], "cwd": "..."}`,
//! answered with `{"ok": bool, "output": "..."}`. Connections are read on
//! their own threads; commands run on the app's main thread like any other
//! UI action, so `hal` sees and changes exactly what the window shows.
//!
//! A client that can pick a wait back up after the app restarts in place
//! adds `"resume": true`. It may then get [`Progress`] lines before the
//! reply: `{"waiting": "<thread id>", "output": "...", "timeout": secs|null}`
//! when a command starts waiting on a thread. A reply with `"shutdown": true`
//! means the app went away before the command finished.

use std::{
    fmt::Write as _,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
    future::{self, Either},
};
use gpui::{App, AppContext as _, AsyncApp};

use super::{
    config::UiConfig,
    hal_rules::{self, Decision},
    manager,
    registry::{self, PluginRegistry},
    runtime::{Effect, t},
};
use crate::{app_state, locations, store};

pub fn socket_path() -> PathBuf {
    locations::socket_path(&store::data_dir())
}

pub(super) mod panes;
pub(crate) use panes::desktop_pane;

struct Request {
    args: Vec<String>,
    cwd: PathBuf,
    /// The app thread whose Claude ran `hal` (`HAL_THREAD`), if any.
    thread: Option<String>,
    /// From the `hal` MCP tool (`"tool": true`): the thread's rules apply.
    tool: bool,
    progress: Progress,
    reply: oneshot::Sender<Reply>,
}

/// Lines a command sends its client before the reply, if the client asked
/// for them (`"resume": true`); otherwise nothing.
#[derive(Clone, Default)]
pub(super) struct Progress(Option<mpsc::UnboundedSender<serde_json::Value>>);

impl Progress {
    /// About to wait on `thread`: if the connection drops now (the app
    /// restarted in place), the client can reconnect and wait on it again,
    /// for what's left of `timeout` (`None`: no limit). `output`: what the
    /// command has to say so far, which the reply would have started with.
    pub fn waiting(&self, thread: &str, output: &str, timeout: Option<Duration>) {
        if let Some(tx) = &self.0 {
            let line = serde_json::json!({
                "waiting": thread,
                "output": output,
                "timeout": timeout.map(|t| t.as_secs()),
            });
            // The client hung up: nobody to tell.
            let _ = tx.unbounded_send(line);
        }
    }
}

pub(super) struct Reply {
    pub ok: bool,
    pub output: String,
    /// Signaled once the reply line has been written and flushed to the socket.
    pub(super) flushed: Option<oneshot::Sender<()>>,
}

impl Reply {
    fn with_flushed(mut self, tx: oneshot::Sender<()>) -> Self {
        self.flushed = Some(tx);
        self
    }
}

pub(super) fn ok(output: impl Into<String>) -> Reply {
    Reply { ok: true, output: output.into(), flushed: None }
}

pub(super) fn fail(output: impl Into<String>) -> Reply {
    Reply { ok: false, output: output.into(), flushed: None }
}

/// Start listening, unless another instance of the app already is.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(blocking_io_on_foreground, reason = "startup: sets up the hal socket once")
)]
pub fn start(cx: &mut App) {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        log!("[hal] another Halicarnassus is answering on {}", path.display());
        return;
    }
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(err) => {
            log!("[hal] couldn't listen on {}: {err}", path.display());
            return;
        }
    };
    let (tx, mut rx) = mpsc::unbounded::<Request>();
    std::thread::Builder::new()
        .name("hal-socket".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                std::thread::spawn(move || serve(stream, tx));
            }
        })
        .ok();
    cx.spawn(async move |cx| {
        while let Some(request) = rx.next().await {
            cx.spawn(async move |cx| {
                // The permission hook has asked already; this holds if it didn't run.
                let refused = request
                    .tool
                    .then(|| {
                        cx.update(|cx| tool_decision(&request.args, request.thread.as_deref(), cx))
                    })
                    .flatten()
                    .filter(|decision| matches!(decision, Decision::Deny(_)));
                let reply = match refused {
                    Some(decision) => fail(decision.reason()),
                    // Its result would go straight to the model.
                    None if request.tool && super::cli_secret::is_get(&request.args) => {
                        fail(super::cli_secret::TOOL_REFUSAL)
                    }
                    None => {
                        run(&request.args, &request.cwd, request.thread, &request.progress, cx)
                            .await
                    }
                };
                // Its client may have gone meanwhile: nobody to answer.
                let _gone = request.reply.send(reply);
            })
            .detach();
        }
    })
    .detach();
}

fn serve(stream: UnixStream, tx: mpsc::UnboundedSender<Request>) {
    let mut line = String::new();
    let Ok(read) = stream.try_clone() else { return };
    if BufReader::new(read).read_line(&mut line).is_err() {
        return;
    }
    let mut stream = stream;
    let mut shutdown = false;
    let reply = match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(value) => {
            let args = value["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let cwd = PathBuf::from(value["cwd"].as_str().unwrap_or("/"));
            let thread = value["thread"].as_str().map(str::to_owned);
            let tool = value["tool"].as_bool() == Some(true);
            let (reply_tx, reply_rx) = oneshot::channel();
            let (progress_tx, progress_rx) = if value["resume"].as_bool() == Some(true) {
                let (tx, rx) = mpsc::unbounded();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
            if tx
                .unbounded_send(Request {
                    args,
                    cwd,
                    thread,
                    tool,
                    progress: Progress(progress_tx),
                    reply: reply_tx,
                })
                .is_err()
            {
                return;
            }
            match futures::executor::block_on(relay(&mut stream, progress_rx, reply_rx)) {
                Ok(reply) => reply,
                Err(oneshot::Canceled) => {
                    shutdown = true;
                    fail("The app is shutting down.")
                }
            }
        }
        Err(err) => fail(format!("Bad request: {err}")),
    };
    let json = serde_json::json!({ "ok": reply.ok, "output": reply.output, "shutdown": shutdown });
    let _ = writeln!(stream, "{json}");
    let _ = stream.flush();
    if let Some(flushed) = reply.flushed {
        flushed.send(()).ok();
    }
}

/// Wait for the reply, passing progress lines on to the client meanwhile.
async fn relay(
    stream: &mut UnixStream,
    mut progress: Option<mpsc::UnboundedReceiver<serde_json::Value>>,
    mut reply: oneshot::Receiver<Reply>,
) -> Result<Reply, oneshot::Canceled> {
    while let Some(lines) = progress.as_mut() {
        match future::select(lines.next(), &mut reply).await {
            Either::Left((Some(line), _)) => {
                // A client that's gone finds out from the reply's write too.
                let _ = writeln!(stream, "{line}").and_then(|()| stream.flush());
            }
            Either::Left((None, _)) => progress = None,
            Either::Right((reply, _)) => return reply,
        }
    }
    reply.await
}

/// What the calling thread's rules (or the pre-approved commands) say about
/// running `hal <command…>` through the `hal` tool. `None`: no opinion.
fn tool_decision(command: &[String], thread: Option<&str>, cx: &App) -> Option<Decision> {
    let rules = thread
        .and_then(|id| app_state::get(cx).read(cx).thread(id, cx))
        .map(|t| t.read(cx).rules.clone())
        .unwrap_or_default();
    hal_rules::decide(&rules, command, &|name| registry::resolve_id(name, cx).ok())
}

pub(super) const HELP: &str = "\
hal: drive the running Halicarnassus app.

  hal query [--format json|csv] <SQL>  run one read-only SELECT on saved conversation data (WITH is supported).
                                    JSON returns column names and positional rows. CSV includes a header.
                                    thread_stats: id, title, provider, cwd, project, archived, created_at, updated_at
                                    (project '' for a conversation with no project).
                                    turn_usage: per-turn reconciled usage & coverage (thread_id, thread_title, cwd,
                                    project, archived, turn_index, turn_id, user_item_id, end_item_id, provider,
                                    requested_model, resolved_model, models, effort, status, submitted_at_ms,
                                    dispatched_at_ms, first_response_at_ms, ended_at_ms, activity_at, queue_ms,
                                    response_latency_ms, token_coverage, tokens_measured, usd_coverage, usd_measured,
                                    input_tokens, output_tokens, cache_read_tokens, cache_written_5m_tokens,
                                    cache_written_1h_tokens, total_tokens, main_*_tokens, sub_*_tokens, cost_usd,
                                    main_cost_usd, sub_cost_usd, saved_usd, request_count, main_request_count,
                                    sub_request_count, tool_call_count).
                                    Coverage values: provider_reported, reported_zero, derived, estimated,
                                    incomplete, missing_price, unreported, unknown_historical.
                                    Times are Unix seconds (activity_at, created_at, updated_at) or ms (*_at_ms).
                                    items: thread_id, position, item_id, payload (JSON).
                                    Up to 10,000 rows or 4 MiB. Aggregate or LIMIT larger results.
                                    Example: SELECT date(activity_at,'unixepoch','localtime') AS day, provider, count(*) AS turns, sum(tokens_measured) AS measured_turns, sum(total_tokens) AS tokens, sum(cost_usd) AS usd FROM turn_usage WHERE activity_at IS NOT NULL GROUP BY day, provider
  hal whoami                        this instance: version, build, app path, data dir, and whether
                                    its host is behind its source (host changes need a rebuild and
                                    restart; plugin changes only `hal build`)
  hal restart [--force]             restart in place on the current binary (e.g. a new build),
                                    keeping conversations, turns in progress and terminals running.
                                    On Windows it quits and opens the app again instead, which ends
                                    turns and terminals: it lists them and refuses unless --force
  hal update                        whether this copy updates itself from GitHub releases (release
                                    builds only), its channel, and the newer release it found
  hal update check                  look for a newer release now, and wait for the answer
  hal update install                download the newer release, put it in place of this copy
                                    and restart in place
  hal update channel <production|off>  follow the latest release, or don't look
  hal update install-mode <automatic|ask>  install a newer release by itself (restarting in
                                    place when the app is idle), or offer it first
  hal thread …                      start threads, message them, read them (`hal thread`)
  hal models [--on <computer>]      the models `hal thread new --model` takes, by provider
                                    (`<provider>:<model>`), with each one's effort levels and the
                                    default marked; providers that are off or logged out say so.
                                    --on: a paired computer's (its id or a 4+ character
                                    prefix, as `hal computers` lists them), with its providers' accounts
  hal quota [--json] [--cached]     how much of each provider's allowance is left, per account:
                                    each window's share used and left and when it resets, and
                                    whether the account can take requests now (cooling down,
                                    signed out) and why. Reads stale sources again first (up to
                                    10 s) unless --cached; --json for agents choosing a provider
  hal remote                        remote access: on or off, how clients reach it (Tailscale,
                                    local network), paired devices and any pairing under way
  hal remote on|off                 let paired phones (and computers) connect, or stop
  hal remote pair                   pair a phone: shows a QR code to scan, then asks you to
                                    compare the digits the phone shows (a terminal only)
  hal remote forget <device>        unpair a device (its id or name, as `hal remote` lists them)
  hal remote lan on|off             let clients on the local network connect too, or stop (needs
                                    remote access on; `hal remote` shows the address)
  hal remote serve                  set up `tailscale serve` for remote access again
  hal computers                     computers this one is a client of (Settings → Remote):
                                    their state and how many projects and threads they share
  hal project [--on <computer>]     the projects: name, folder and how many threads (--on: a
                                    paired computer's, by its id or a 4+ character prefix as `hal
                                    computers` lists them, for `hal thread new --cwd` there)
  hal project add <folder>          open a folder as a project, so clients can start threads in it
                                    (--on <computer>: a full path on that computer)
  hal project remove <folder|name>  close a project, archiving its threads (--on works here too)
  hal secret ask <NAME> --why <reason…> [--replace]
                                    ask the user for a secret the calling thread needs (a token,
                                    a password): a password box shows in the thread, on the
                                    desktop and the phone. Answers `pending` at once: end your
                                    turn, and a message says `NAME provided` or `NAME declined`.
                                    `exists` if this project has NAME already; --replace asks
                                    for a new value anyway. Kept per project, never in the
                                    conversation
  hal secret get <NAME>             print this project's secret NAME, exactly, with no newline.
                                    Only in a shell, and only inside $(…) or into a file, never
                                    bare (what a command prints goes into the conversation):
                                    TOKEN=\"$(hal secret get API_TOKEN)\" some-command, or
                                    hal secret get API_TOKEN > .secrets/token. The hal tool
                                    refuses it
  hal call <plugin> <method> [args…]  run a plugin's own command (e.g. `hal call github-pr help`)
  hal status [id]                   plugins: state, source, which build (when, git commit, worktree), errors
  hal panels                        layouts, panels, and the kinds of reference plugins show
  hal new <name> [idea…]            scaffold a plugin (opened in a pane); prints its folder
  hal customize <id>                the folder to edit for a plugin (copies a built-in if needed)
  hal build <id>                    publish: build, load and wait; prints compiler errors, fails if it fails
  hal layout <layout>               switch layout
  hal open <ref> [--beside|--replace|--tab] [--focus]  show thread:<id>, file:<path>,
                                    panel:<plugin>/<panel>, a web page (https://…)… Run by a
                                    thread, it goes in that thread's workspace, beside it (a web
                                    page in a pane showing one), without going there or taking
                                    the focus, unless --focus; so do panes a plugin it calls
                                    opens. Run elsewhere, the layout picks: the pane used last
  hal open <ref> --workspace <n|name|new> | --pane <pane> [--beside|--replace|--tab] [--focus]
                                    put it in that workspace (its number, name or project; new:
                                    a new one) or pane (as `hal views` lists them) without going
                                    there or taking the focus, unless --focus. In a pane: --tab
                                    a new tab, --replace instead of what it shows, --beside a
                                    pane next to it; by default, shown there (its tab, if any)
  hal browser list                  web pages open in the app: number, address, title;
                                    * = has the keyboard, + = on screen
  hal browser read [--page <n>]     a page's address, title and text (default: the one with
                                    the keyboard, else one on screen, else the newest)
  hal browser eval [--page <n>] <js>  run JavaScript in a page and print the result (text as
                                    it is, other values as JSON)
  hal browser screenshot [--page <n>] <file.png>  save a picture of a page
  hal views                         every view on screen: what it shows, where; * = focused;
                                    then every workspace's panes and what their tabs show
  hal commands                      plugin commands
  hal run <command>                 run a plugin command
  hal screenshot <file.png>         capture the window
  hal ui [plugin] [--text]          what's on screen to click or type into (and its text)
  hal click <action> [plugin]       click the element with that action (or the one containing it)
  hal keys <keys…>                  type into whatever has focus; {enter}, {cmd-k}, {escape}…
  hal modifiers [cmd-shift…]        hold modifier keys (ctrl, alt, shift, cmd, fn), as a real
                                    modifiers-changed event; none given releases them all
  hal input <plugin> <id> [text…]   set an input's text, as if typed (empty text clears it)
  hal focus <plugin> <id>           focus an input
  hal mouse click <x> <y> [--fast] [--cmd]  a real press and release at window point x,y
                                    (hit-tested; --fast: press before the frame after arriving
                                    is drawn; --cmd: with ⌘ held; --right: right button;
                                    --middle: middle button);
                                    keys `hal modifiers` holds are held for it too
  hal mouse drag <x1> <y1> <x2> <y2>  press, move there with the button held, release
  hal mouse down|up|move <x> <y>    one pointer event (move --pressed: with the button held)
  hal mouse scroll <x> <y> <dy>     scroll what's at x,y by dy points (positive: up, toward the start)
  hal merge <id>                    merge a pending update to a customized built-in, in a new thread
  hal reset <id>                    drop your copy of a built-in (moved to a backup folder)
  hal processes [id]                processes plugins have started (all, or one plugin's)
  hal log [id] [-n <lines>]         the app's log: what it said about builds, loads, crashes and
                                    errors (last 100 lines). With a plugin id: what that plugin
                                    printed (stdout, stderr, host::log), and the app's lines about
                                    it marked `app:`. Kept in memory while the app runs
  hal log [id] --follow             keep printing new lines as they come, until stopped (a
                                    terminal only: in the hal tool, run `hal log` again)
  hal log --disk [minutes|off]      also write every log to a file for that long (default 30, at
                                    most 480), once the user allows it in the window; off: stop
  hal notify <title…> [--body <text>] [--level info|success|warning|error] [--open <ref>]
             [--key <key>] [--kind <kind>] [--sticky]
                                    tell the user something: a toast in the window's corner. A
                                    click opens <ref>; a later one with the same --key replaces
                                    it; --sticky (or a warning or error) stays until dismissed
  hal notifications                 the notifications not yet dismissed, oldest first: id,
                                    level, source, title [kind, key, opens, sticky, quiet]
  hal notifications click <id> [action]  as if the user clicked it (or one of its actions)
  hal notifications dismiss <id>|all  close one, or all of them
  hal notifications withdraw <key>  take back `hal notify --key <key>`'s notification
  hal grant <id> [capability]       allow a plugin a capability (default: process;
                                    also read-files, write-files, threads, web,
                                    local-network)
  hal grant <folder> project-plugins  trust the plugins a project's folder brings
  hal revoke <id> [capability]      decline it (stops the plugin's processes)

`hal <command> --help` (or `-h`) shows one command's usage. Options start with `--`; put `--`
before text that starts with `--` itself, or is `-h` (`hal keys -- --x`).";

/// The lines of `help` about `command` (`"hal open"`, `"hal thread new"`):
/// each entry that starts with it, with its continuation lines. `None` if
/// none does.
pub(super) fn usage(help: &str, command: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut taking = false;
    for line in help.lines() {
        let entry = line.trim_start();
        // Entries are indented by two; their continuations by more.
        if line.len() - entry.len() <= 2 {
            taking = entry
                .strip_prefix(command)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        }
        if taking {
            out.push(line);
        }
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

/// A `hal` command a paired computer sent over its link for one of its
/// threads (`Request::Hal`): `thread`, `models` and `project` (list, add and
/// remove) only.
/// Whether it succeeded, and its output.
pub async fn run_forwarded(
    args: &[String],
    cwd: &Path,
    caller: &super::cli_thread::RemoteCaller,
    cx: &mut AsyncApp,
) -> (bool, String) {
    let reply = forwarded(args, cwd, caller, cx).await;
    (reply.ok, reply.output)
}

async fn forwarded(
    args: &[String],
    cwd: &Path,
    caller: &super::cli_thread::RemoteCaller,
    cx: &mut AsyncApp,
) -> Reply {
    if let Some((command, rest)) = args.split_first()
        && let Some(reply) = check_options(command, rest)
    {
        return reply;
    }
    let args = hal_rules::without_options_end(args);
    let caller = super::cli_thread::Caller::Remote(caller);
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["thread", rest @ ..] => {
            let rest: Vec<String> = rest.iter().map(|&a| a.to_owned()).collect();
            super::cli_thread::run(&rest, cwd, caller, &Progress::default(), cx).await
        }
        ["models"] => super::cli_thread::models(cwd, caller, cx).await,
        ["project"] | ["project", "list"] => ok(cx.update(super::cli_server::list_projects)),
        // As the other computer's own Open folder does it.
        ["project", "add", folder] => {
            crate::remote::projects::add(folder, cwd, cx).await.map_or_else(fail, ok)
        }
        ["project", "remove", _] => super::cli_server::project(&args[1..], cwd, cx).await,
        ["project", ..] => fail("Another computer may list, add and remove projects here."),
        // The Orchestrator's roles: read and changed here, as Settings → Roles does.
        ["call", "orchestrator" | crate::computers::forward::ORCHESTRATOR, method, ..]
            if crate::computers::forward::ROLE_METHODS.contains(method) =>
        {
            let caller = super::runtime::t::Caller {
                plugin: None,
                thread: None,
                cwd: super::paths::PluginPath::plugin_path(cwd),
            };
            let plugin = crate::computers::forward::ORCHESTRATOR;
            cx.update(|cx| super::registry::call_method(plugin, method, &args[3..], &caller, cx))
                .map_or_else(fail, ok)
        }
        ["models", ..] => fail("`hal models` takes no arguments."),
        _ => fail(
            "Another computer may run only `hal thread`, `hal models`, `hal project` and \
                 the role methods of `hal call orchestrator` here.",
        ),
    }
}

/// The `--options` each command takes. Any other argument starting with `--`
/// (before a `--`) is refused, rather than taken as a name or text.
fn known_options(command: &str) -> &'static [&'static str] {
    match command {
        "query" => &["--format"],
        "open" => &["--beside", "--replace", "--tab", "--workspace", "--pane", "--focus"],
        "ui" => &["--text"],
        "mouse" => &["--fast", "--cmd", "--right", "--middle", "--pressed"],
        "browser" => &["--page"],
        "quota" => &["--json", "--cached"],
        // On Windows: restart even though it ends turns and terminals.
        "restart" => &["--force"],
        "notify" => &["--body", "--level", "--open", "--key", "--kind", "--sticky"],
        // `--after` and `--cursor`: how `hal log --follow` asks for what's new.
        "log" => &["--follow", "--lines", "--disk", "--after", "--cursor"],
        "secret" => &["--why", "--replace"],
        _ => &[],
    }
}

/// What `hal <command> <args…>` should answer before it runs: its usage for
/// `--help`/`-h`, or a refusal for an option it doesn't take. Plugins'
/// methods (`call`) and `thread` read their own options.
fn check_options(command: &str, args: &[String]) -> Option<Reply> {
    if matches!(command, "call" | "thread") {
        return None;
    }
    let usage = usage(HELP, &format!("hal {command}"))?;
    for arg in args.iter().take_while(|a| *a != "--") {
        if arg == "--help" || arg == "-h" {
            return Some(ok(usage));
        }
        if arg.starts_with("--") && !known_options(command).contains(&arg.as_str()) {
            return Some(fail(format!(
                "`hal {command}` has no option `{arg}`. (Put `--` before text that starts with `--`.)\n\n{usage}"
            )));
        }
    }
    None
}

/// Await a local plugin read, including a pending operation, with the
/// destination project as the caller's folder.
pub(crate) async fn plugin_read(
    plugin: &str,
    method: &str,
    args: &[String],
    cwd: &Path,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let caller = super::runtime::t::Caller {
        plugin: None,
        thread: None,
        cwd: super::paths::PluginPath::plugin_path(cwd),
    };
    let started = cx.background_executor().now();
    let out = cx.update(|cx| super::registry::call_method(plugin, method, args, &caller, cx))?;
    match super::cli_pending::wait(plugin, &out, started, cx, |pending, cx| {
        super::cli_pending::poll(plugin, pending, &caller, cx)
    })
    .await
    {
        Some(reply)
            if !reply.ok
                && (super::cli_pending::parse(&reply.output).is_some()
                    || reply.output.contains("`hal call`")) =>
        {
            Err("The computer could not load the mention. Try again.".into())
        }
        Some(reply) if !reply.ok => Err(reply.output),
        Some(reply) => Ok(reply.output),
        None => Ok(out),
    }
}

async fn run(
    args: &[String],
    cwd: &Path,
    thread: Option<String>,
    progress: &Progress,
    cx: &mut AsyncApp,
) -> Reply {
    // For a paired computer's threads: run there, over its link.
    match crate::computers::forward::plan(args) {
        Ok(None) => {}
        Ok(Some(plan)) => {
            let (ok, output) = crate::computers::forward::run(plan, thread.as_deref(), cx).await;
            return Reply { ok, output, flushed: None };
        }
        Err(err) => return fail(err),
    }
    if let Some((command, rest)) = args.split_first()
        && let Some(reply) = check_options(command, rest)
    {
        return reply;
    }
    // Options are checked: the first `--` has done its job. Rules for the
    // `hal` tool judge the command after this same step.
    let args = hal_rules::without_options_end(args);
    let args = args.as_slice();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let rest = |i: usize| args.get(i..).map(|a| a.join(" ")).unwrap_or_default();
    match (arg(0), arg(1)) {
        (None | Some("help" | "-h" | "--help"), _) => ok(HELP),
        (Some("query"), _) => {
            let args = args[1..].to_vec();
            match cx.background_spawn(async move { crate::store::query::run(&args).await }).await {
                Ok(result) => ok(result),
                Err(error) => fail(format!("{error:#}")),
            }
        }
        (Some("whoami"), _) => ok(crate::instance::describe(cx).await),
        (Some("remote"), _) => super::cli_server::remote(&args[1..], thread.as_deref(), cx).await,
        (Some("computers"), _) => super::cli_server::computers(&args[1..], cx).await,
        (Some("project"), _) => super::cli_server::project(&args[1..], cwd, cx).await,
        (Some("models"), None) => {
            super::cli_thread::models(cwd, super::cli_thread::Caller::of(thread.as_deref()), cx)
                .await
        }
        (Some("models"), Some(_)) => fail(format!(
            "`hal models` takes no arguments.\n\n{}",
            usage(HELP, "hal models").unwrap_or_default()
        )),
        (Some("quota"), _) => super::cli_quota::run(&args[1..], cx).await,
        (Some("secret"), _) => {
            super::cli_secret::run(&args[1..], cwd, thread.as_deref(), cx).await
        }
        (Some("thread"), _) => {
            let caller = super::cli_thread::Caller::of(thread.as_deref());
            super::cli_thread::run(&args[1..], cwd, caller, progress, cx).await
        }
        (Some("call"), None | Some("-h" | "--help")) => {
            ok(usage(HELP, "hal call").unwrap_or_else(|| HELP.to_owned()))
        }
        (Some("call"), Some(plugin)) => {
            let Some(method) = arg(2) else {
                return fail(format!("Usage: hal call {plugin} <method> [args…]"));
            };
            if let Err(err) = super::cli_server::may_call(method, thread.as_deref()) {
                return fail(err);
            }
            let caller = super::runtime::t::Caller { plugin: None,
                thread,
                cwd: super::paths::PluginPath::plugin_path(cwd),
            };
            // An agent's preview never opens by itself: it waits on a
            // notification of its own (see `held`).
            if let Some(thread) = &caller.thread
                && matches!(method, "show" | "show-at")
                && cx.update(|cx| super::registry::resolve_id(plugin, cx)).as_deref()
                    == Ok(hal_call::PREVIEW)
            {
                return cx.update(|cx| hold_preview(thread, method, &args[3..], caller.cwd.clone(), cx));
            }
            let route = cx.update(|cx| panes::destination(caller.thread.as_deref(), cx));
            let mut opens = panes::Opens::default();
            let collect = route.is_some() || (caller.thread.is_some() && crate::headless());
            let started = cx.background_executor().now();
            let reply = cx.update(|cx| {
                let id = super::registry::resolve_id(plugin, cx).unwrap_or_default();
                let reply = match opens.during(collect, || {
                    super::registry::call_method(plugin, method, &args[3..], &caller, cx)
                }) {
                    Ok(out) => ok(out),
                    Err(err) => fail(err),
                };
                (id, reply)
            });
            // Its effects ran once that update ended: a window it opened for
            // a thread the user isn't looking at waits on a notification.
            // Only the first call's: polls below are asked for by `hal`.
            let (id, reply) = reply;
            let held = cx.update(|cx| super::held::just_held(&id, cx));
            // A pending operation (`hal-pending/1 …`): asked about again,
            // each time in an update of its own, until it's done.
            let waited = if reply.ok {
                super::cli_pending::wait(&id, &reply.output, started, cx, |pending, cx| {
                    opens.during(collect, || super::cli_pending::poll(&id, pending, &caller, cx))
                })
                .await
            } else {
                None
            };
            let mut reply = waited.unwrap_or(reply);
            for open in opens.0 {
                let shown = match open {
                    Ok(opts) => panes::show(&opts, caller.thread.as_deref(), route.as_ref(), cx).await,
                    Err(e) => Err(e),
                };
                match shown {
                    Ok(s) => { write!(reply.output, "\n{s}").ok(); }
                    Err(e) => return fail(format!("{}\nPane request failed: {e}", reply.output)),
                }
            }
            if held {
                reply.output.push_str(
                    "\n(It opens a window, but the user isn't looking at this thread: a \
                     notification offers it instead, and it opens when they click it.)",
                );
            }
            reply
        }
        (Some("restart"), force) => {
            if force.is_some_and(|f| f != "--force") {
                return fail("Usage: hal restart [--force]");
            }
            let (flushed_tx, flushed_rx) = oneshot::channel();
            let done = if cfg!(windows) {
                "Restarting: the app quits and opens again on the current binary."
            } else {
                "Restarting in place. Conversations and terminals keep running."
            };
            cx.update(|cx| match crate::handoff::restart_after(flushed_rx, force.is_some(), cx) {
                Ok(()) => ok(done).with_flushed(flushed_tx),
                Err(err) => fail(err),
            })
        }
        (Some("update"), None) => ok(cx.update(|cx| crate::updater::describe(cx))),
        (Some("update"), Some("check")) => {
            if !crate::updater::supported() {
                return fail(cx.update(|cx| crate::updater::describe(cx)));
            }
            cx.update(crate::updater::check).await;
            ok(cx.update(|cx| crate::updater::describe(cx)))
        }
        (Some("update"), Some("install")) => {
            let (flushed_tx, flushed_rx) = oneshot::channel();
            cx.update(|cx| match crate::updater::install_after(flushed_rx, cx) {
                Ok(()) => ok("Installing: the app restarts in place once the new build is in.")
                    .with_flushed(flushed_tx),
                Err(err) => fail(err),
            })
        }
        (Some("update"), Some("channel")) => {
            let Some(name) = arg(2) else {
                return fail("Usage: hal update channel <production|off>");
            };
            cx.update(|cx| {
                match crate::updater::parse_channel(name)
                    .and_then(|channel| crate::updater::set_channel(channel, cx))
                {
                    Ok(()) => ok(format!("Update channel: {name}")),
                    Err(err) => fail(err),
                }
            })
        }
        (Some("update"), Some("install-mode")) => {
            let Some(name) = arg(2) else {
                return fail("Usage: hal update install-mode <automatic|ask>");
            };
            cx.update(|cx| {
                match crate::updater::parse_install_mode(name)
                    .and_then(|mode| crate::updater::set_install_mode(mode, cx))
                {
                    Ok(()) => ok(format!("Install mode: {name}")),
                    Err(err) => fail(err),
                }
            })
        }
        (Some("update"), Some(other)) => fail(format!(
            "No `hal update {other}`.\n\n{}",
            usage(HELP, "hal update").unwrap_or_default()
        )),
        (Some("status"), id) => cx.update(|cx| status(id, cx)),
        (Some("panels"), _) => cx.update(panels),
        (Some("new"), Some(name)) => {
            // Run by a thread: its panel opens in that thread's workspace.
            let route = cx.update(|cx| panes::destination(thread.as_deref(), cx));
            let created = manager::create_files(name, &rest(2), thread.is_none(), cx).await;
            if route.is_none() && !crate::headless()
                && let (Ok((id, _)), Some(thread)) = (&created, thread.as_deref())
            {
                cx.update(|cx| {
                    let panel = format!("panel:{id}/main");
                    if registry::open_near(&panel, None, thread, false, cx).is_err() {
                        registry::open(panel, t::Placement::Beside, "hal", cx);
                    }
                });
            }
            match created {
                Ok((id, dir)) => {
                    let key = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let built = manager::rebuild_now(&key, cx).await;
                    if route.is_some() || (thread.is_some() && crate::headless()) {
                        let header = format!("Created {id} in {}", dir.display());
                        if let Err(err) = built { return fail(format!("{header}\nBuild failed: {err}")); }
                        let opts = OpenArgs { reference: format!("panel:{id}/main"), ..OpenArgs::default() };
                        return match panes::show(&opts, thread.as_deref(), route.as_ref(), cx).await {
                            Ok(s) => ok(format!("{header}\n{s}")),
                            Err(e) => fail(format!("{header}\n{e}")),
                        };
                    }
                    let header = format!(
                        "Created {id} in {}\nIts panel {id}/main is open in a pane.",
                        dir.display()
                    );
                    match built {
                        Ok(()) => ok(format!("{header}\nBuilt and loaded.")),
                        Err(err) => fail(format!("{header}\nBut it doesn't build yet:\n{err}")),
                    }
                }
                Err(err) => fail(err),
            }
        }
        (Some("customize"), Some(id)) => cx.update(|cx| match manager::source_for_editing(id, cx) {
            Ok((plugin_id, _, dir)) => ok(format!(
                "Edit {plugin_id} in {}\nSaving doesn't change the running app: run `hal build {plugin_id}` \
                 when a round of edits is done to load it (or see the compiler errors).",
                dir.display()
            )),
            Err(err) => fail(err),
        }),
        (Some("build"), Some(id)) => match manager::rebuild_now(id, cx).await {
            Ok(()) => ok(format!("{id} built and loaded.")),
            Err(err) => fail(err),
        },
        (Some("layout"), Some(layout)) => cx.update(|cx| {
            if !registry::has_surface(layout, cx) {
                return fail(format!("There's no layout {layout}. `hal panels` lists them."));
            }
            registry::apply_effects("hal", vec![Effect::SetLayout(layout.to_owned())], cx);
            ok(format!("Switched to {layout}."))
        }),
        (Some("open"), Some(_)) => {
            let opts = match OpenArgs::parse(&args[1..]) {
                Ok(opts) => opts,
                Err(why) => {
                    let usage = usage(HELP, "hal open").unwrap_or_default();
                    return fail(format!("{why}\n\n{usage}"));
                }
            };
            let route = cx.update(|cx| panes::destination(thread.as_deref(), cx));
            let reply = panes::show(&opts, thread.as_deref(), route.as_ref(), cx).await;
            settled(reply, cx).await
        }
        (Some("views"), _) => {
            if let Some(route) = cx.update(|cx| panes::destination(thread.as_deref(), cx)) {
                return route.request(Vec::new(), false, cx).await.map_or_else(fail, ok);
            }
            settled(Ok(String::new()), cx).await;
            cx.update(|cx| ok(views(cx)))
        }
        (Some("commands"), _) => cx.update(|cx| {
            let commands = cx.global::<PluginRegistry>().commands_with(cx.global::<UiConfig>());
            ok(commands
                .iter()
                .map(|c| {
                    let keys = c.keys.as_deref().map(|k| format!("  [{k}]")).unwrap_or_default();
                    let on = match c.on {
                        Some(true) => "  (on)",
                        Some(false) => "  (off)",
                        None => "",
                    };
                    format!("{}  {}{on}{keys}", c.id, c.title)
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }),
        // Like `click` and `keys`, it returns once the UI has caught up, so
        // keys typed next land where the command put the focus.
        (Some("run"), Some(command)) => {
            // As if picked in ⌘K: input, so it counts as `hal`'s (see `drive`).
            let reply = super::drive::input(cx, |cx| {
                let known = cx
                    .global::<PluginRegistry>()
                    .commands_with(cx.global::<UiConfig>())
                    .iter()
                    .any(|c| c.id == command);
                if !known {
                    return Err(format!("There's no command {command}. `hal commands` lists them."));
                }
                registry::run_command(command, cx);
                // Said below, unless something it set off was refused.
                Ok(String::new())
            });
            settled(reply.map(|_| format!("Ran {command}.")), cx).await
        }
        (Some("ui"), _) => {
            let with_text = args.iter().any(|a| a == "--text");
            let plugin = args.iter().skip(1).find(|a| *a != "--text").cloned();
            // Describe what's drawn after the latest changes, not the last frame.
            settled(Ok(String::new()), cx).await;
            cx.update(|cx| ok(super::drive::describe(plugin.as_deref(), with_text, cx)))
        }
        (Some("click"), Some(action)) => {
            let reply = super::drive::input(cx, |cx| super::drive::click(action, arg(2), cx));
            settled(reply, cx).await
        }
        (Some("keys"), Some(_)) => {
            let spec = rest(1);
            let reply = super::drive::input(cx, |cx| super::drive::keys(&spec, cx));
            settled(reply, cx).await
        }
        (Some("modifiers"), _) => {
            let spec = rest(1);
            let reply = super::drive::input(cx, |cx| super::drive::modifiers(&spec, cx));
            settled(reply, cx).await
        }
        (Some("input"), Some(plugin)) if arg(2).is_some() => {
            let (id, text) = (arg(2).unwrap_or_default().to_owned(), rest(3));
            let reply = super::drive::input(cx, |cx| super::drive::set_input(plugin, &id, &text, cx));
            settled(reply, cx).await
        }
        (Some("focus"), Some(plugin)) if arg(2).is_some() => {
            let id = arg(2).unwrap_or_default().to_owned();
            let reply = super::drive::input(cx, |cx| super::drive::focus(plugin, &id, cx));
            settled(reply, cx).await
        }
        (Some("mouse"), Some(kind)) => {
            let num = |i: usize| args.get(i).and_then(|a| a.parse::<f32>().ok());
            let usage = "Usage: hal mouse click|down|up|move <x> <y>, hal mouse drag <x1> <y1> <x2> <y2>, \
                         or hal mouse scroll <x> <y> <dy>";
            let (Some(x), Some(y)) = (num(2), num(3)) else { return fail(usage) };
            if kind == "scroll" {
                let Some(dy) = num(4) else { return fail(usage) };
                let reply = super::drive::input(cx, |cx| super::drive::scroll(x, y, dy, cx));
                return settled(reply, cx).await;
            }
            // Real input arrives over several frames: let each step render, as
            // the app would between a press and a release.
            let mut steps: Vec<(&str, f32, f32, bool)> = Vec::new();
            match kind {
                "click" => steps.extend([("move", x, y, false), ("down", x, y, false), ("up", x, y, false)]),
                "drag" => {
                    let (Some(x2), Some(y2)) = (num(4), num(5)) else { return fail(usage) };
                    steps.extend([("move", x, y, false), ("down", x, y, false)]);
                    for i in 1..=10 {
                        let f = i as f32 / 10.;
                        steps.push(("move", x + (x2 - x) * f, y + (y2 - y) * f, true));
                    }
                    steps.push(("up", x2, y2, false));
                }
                "down" | "up" => steps.push((kind, x, y, false)),
                "move" => steps.push(("move", x, y, args.iter().any(|a| a == "--pressed"))),
                _ => return fail(usage),
            }
            // --fast: press right after arriving, before a frame is drawn, as a
            // quick hand does (hover handlers haven't re-rendered yet).
            let fast = args.iter().any(|a| a == "--fast");
            // --cmd: with ⌘ held.
            let cmd = args.iter().any(|a| a == "--cmd");
            // --right, --middle: another button (click only).
            let button = if args.iter().any(|a| a == "--right") {
                gpui::MouseButton::Right
            } else if args.iter().any(|a| a == "--middle") {
                gpui::MouseButton::Middle
            } else {
                gpui::MouseButton::Left
            };
            let mut done = Vec::new();
            // Every step is sent even after one fails (a terminal refusing
            // the press): a press without its release leaves the window,
            // and what it pressed on, waiting for one.
            let mut failed = None;
            for (ix, (step, x, y, pressed)) in steps.into_iter().enumerate() {
                match super::drive::input(cx, |cx| super::drive::mouse(step, x, y, pressed, cmd, button, cx)) {
                    Ok(line) => done.push(line),
                    Err(err) => {
                        failed.get_or_insert(err);
                    }
                }
                if !(fast && ix == 0) {
                    settled(Ok(String::new()), cx).await;
                }
            }
            match failed {
                Some(err) => fail(err),
                None => ok(format!("Sent: {}", done.join(", "))),
            }
        }
        (Some("screenshot"), Some(path)) => {
            let path = cwd.join(path);
            screenshot(&path, cx).await
        }
        (Some("merge"), Some(id)) => cx.update(|cx| match manager::merge_update(id, cx) {
            Ok(dir) => ok(format!(
                "Merged the new version into {} (conflict markers included) and opened a thread to finish it.",
                dir.display()
            )),
            Err(err) => fail(err),
        }),
        (Some("reset"), Some(id)) => cx.update(|cx| match manager::reset(id, cx) {
            Ok(backup) => ok(format!("Back to the built-in {id}. Your copy was moved to {}", backup.display())),
            Err(err) => fail(err),
        }),
        (Some("processes"), plugin) => ok(processes(plugin)),
        (Some("log"), _) => super::cli_log::run(&args[1..], &usage(HELP, "hal log").unwrap_or_default(), cx).await,
        (Some("notify"), _) => match notify_spec(&args[1..]) {
            Ok(spec) => cx.update(|cx| match super::notifications::notify_from_hal(spec, cx) {
                Ok(id) => ok(format!("Sent notification {id}.")),
                Err(err) => fail(err),
            }),
            Err(why) => fail(format!("{why}\n\n{}", usage(HELP, "hal notify").unwrap_or_default())),
        },
        (Some("notifications"), _) => cx.update(|cx| notifications(&args[1..], cx)),
        (Some("browser"), _) => browser(&args[1..], cwd, cx).await,
        // For `hal hook hal-tool` (not in the help: sessions ask it): what to
        // do about a call of the `hal` tool, given as a JSON list of words.
        (Some("hal-tool-permission"), Some(command)) => {
            let Ok(command) = serde_json::from_str::<Vec<String>>(command) else {
                return fail(format!("Not a JSON list of words: {command}"));
            };
            cx.update(|cx| {
                let decision = tool_decision(&command, thread.as_deref(), cx);
                ok(serde_json::json!({
                    "decision": decision.as_ref().map(Decision::name),
                    "reason": decision.as_ref().map(Decision::reason),
                })
                .to_string())
            })
        }
        // For `hal hook send-message` (not in the help: sessions ask it,
        // people don't): whether a Claude process is one of our threads'.
        (Some("peer-is-thread"), Some(pid)) => {
            let Ok(pid) = pid.parse::<i32>() else { return fail(format!("Not a process id: {pid}")) };
            cx.update(|cx| {
                let ours = app_state::get(cx).read(cx).all_threads().any(|t| t.read(cx).session_pid() == Some(pid));
                if ours { ok("yes") } else { fail("no") }
            })
        }
        // For `hal hook send-message` too: the line naming the calling thread
        // that goes above its message to another thread.
        (Some("message-header"), _) => cx.update(|cx| match super::cli_thread::caller_sender(thread.as_deref(), cx) {
            Some(sender) => ok(sender.header()),
            None => fail("Not run by one of the app's threads."),
        }),
        (Some(verb @ ("grant" | "revoke")), Some(id)) => {
            let capability = arg(2).unwrap_or(crate::processes::CAPABILITY).to_owned();
            let allow = verb == "grant";
            cx.update(|cx| {
                // Trusting a project's plugins names the project's folder.
                if capability == super::manager::TRUST {
                    crate::processes::grants::set_project_trust(id, allow, cx);
                } else {
                    // The answer is for where the plugin came from, not its id.
                    let Some(grantee) = crate::processes::grants::grantee_named(id, cx) else {
                        return fail(format!("There's no plugin {id}. `hal status` lists them."));
                    };
                    crate::processes::grant(&grantee, &capability, allow, cx);
                }
                ok(if allow {
                    format!("{id} may use “{capability}”.")
                } else {
                    format!("{id} may not use “{capability}”.")
                })
            })
        }
        (
            Some(
                command @ ("new" | "customize" | "build" | "layout" | "mouse" | "run" | "screenshot" | "merge"
                | "reset" | "grant" | "revoke" | "open"),
            ),
            None,
        ) => {
            let usage = usage(HELP, &format!("hal {command}")).unwrap_or_else(|| HELP.to_owned());
            fail(format!("`hal {command}` needs an argument.\n\n{usage}"))
        }
        (Some(other), _) => fail(format!("Unknown command `{other}`.\n\n{HELP}")),
    }
}

/// `hal call preview show` (or `show-at`) from thread `thread`, run in
/// folder `cwd`: checked now, and held behind a notification of its own
/// until the user clicks it ([`super::held::hold_call`]).
fn hold_preview(thread: &str, method: &str, args: &[String], cwd: String, cx: &mut App) -> Reply {
    let show = match hal_call::preview_show(method, args) {
        Ok(show) => show,
        Err(why) => return fail(why),
    };
    let Some(first) = show.files.first() else {
        return fail(format!("Name the files to show: {}.", hal_call::PREVIEW_USAGE));
    };
    let count = show.files.len();
    let what = if count > 1 {
        format!("{count} files")
    } else {
        hal_call::file_name(first.path.trim()).to_owned()
    };
    // The title, else the first caption, cut so the file count stays.
    let about = (show.title.as_deref())
        .or_else(|| show.files.iter().find_map(|f| f.caption.as_deref()))
        .map(super::held::one_line)
        .filter(|about| !about.is_empty())
        .map(|about| if count > 1 { format!("{about} ({count} files)") } else { about });
    let args = args.to_vec();
    super::held::hold_call(hal_call::PREVIEW, thread, method, args, cwd, about.as_deref(), cx);
    let mut reply = format!(
        "Sent the preview ({what}) to the user as a notification. It opens when they click it."
    );
    if !show.is_described() {
        reply.push_str(
            "\nNext time, say what the user is looking at: --title <what this is> and \
             --caption <what changed, what to look at> before each path.",
        );
    }
    ok(reply)
}

/// `hal notify`'s arguments as a notification: the words that aren't
/// options make the title.
fn notify_spec(args: &[String]) -> Result<t::NotificationSpec, String> {
    let mut spec = t::NotificationSpec {
        key: String::new(),
        kind: "hal.notify".into(),
        level: t::NotificationLevel::Info,
        title: String::new(),
        body: None,
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    let mut title = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().cloned().ok_or_else(|| format!("`{arg}` needs a value."));
        match arg.as_str() {
            "--body" => spec.body = Some(value()?),
            "--level" => {
                let level = value()?;
                spec.level = super::notifications::parse_level(&level).ok_or_else(|| {
                    format!("No level “{level}”: info, success, warning or error.")
                })?;
            }
            "--open" => spec.open = Some(value()?),
            "--key" => spec.key = value()?,
            "--kind" => spec.kind = value()?,
            "--sticky" => spec.sticky = true,
            _ => title.push(arg.as_str()),
        }
    }
    spec.title = title.join(" ");
    if spec.title.trim().is_empty() {
        return Err("A notification needs a title.".into());
    }
    Ok(spec)
}

/// `hal notifications [click <id> [action] | dismiss <id>|all | withdraw <key>]`.
fn notifications(args: &[String], cx: &mut App) -> Reply {
    use super::notifications as n;
    let arg = |i: usize| args.get(i).map(String::as_str);
    let id = |i: usize| arg(i).and_then(|a| a.parse::<u64>().ok());
    let exists = |id: u64, cx: &App| {
        cx.try_global::<n::Notifications>()
            .is_some_and(|all| all.items().iter().any(|x| x.id == id))
    };
    match (arg(0), arg(1)) {
        (None, _) => ok(n::describe(cx)),
        (Some("click"), Some(_)) => match id(1) {
            Some(id) if exists(id, cx) => {
                n::activate(id, arg(2).map(str::to_owned), cx);
                ok(format!("Clicked notification {id}."))
            }
            _ => fail(format!(
                "There's no notification {}. `hal notifications` lists them.",
                arg(1).unwrap_or_default()
            )),
        },
        (Some("dismiss"), Some("all")) => {
            let ids: Vec<u64> = cx
                .try_global::<n::Notifications>()
                .map(|all| all.items().iter().map(|x| x.id).collect())
                .unwrap_or_default();
            for id in &ids {
                n::dismiss(*id, cx);
            }
            ok(format!("Dismissed {} notifications.", ids.len()))
        }
        (Some("dismiss"), Some(_)) => match id(1) {
            Some(id) if exists(id, cx) => {
                n::dismiss(id, cx);
                ok(format!("Dismissed notification {id}."))
            }
            _ => fail(format!(
                "There's no notification {}. `hal notifications` lists them.",
                arg(1).unwrap_or_default()
            )),
        },
        (Some("withdraw"), Some(key)) => {
            n::withdraw(n::HAL, key, cx);
            ok(format!("Withdrew {key}, if it was there."))
        }
        _ => fail(usage(HELP, "hal notifications").unwrap_or_else(|| HELP.to_owned())),
    }
}

/// How `hal open` shows something: `--beside`, `--replace` or `--tab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum How {
    Beside,
    Replace,
    Tab,
}

impl How {
    fn from_flag(flag: &str) -> Option<Self> {
        match flag {
            "--beside" => Some(How::Beside),
            "--replace" => Some(How::Replace),
            "--tab" => Some(How::Tab),
            _ => None,
        }
    }

    fn flag(self) -> &'static str {
        match self {
            How::Beside => "--beside",
            How::Replace => "--replace",
            How::Tab => "--tab",
        }
    }
}

/// `hal open`'s arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct OpenArgs {
    pub reference: String,
    /// None: reveal it, else show it in the pane.
    pub how: Option<How>,
    /// `--workspace <n|name|new>`.
    pub workspace: Option<String>,
    /// `--pane <pane>`.
    pub pane: Option<String>,
    pub focus: bool,
}

impl OpenArgs {
    /// From the words after `open` (options already checked by name).
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut out = OpenArgs::default();
        let mut reference = None;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = || it.next().cloned().ok_or_else(|| format!("`{arg}` needs a value."));
            if let Some(how) = How::from_flag(arg) {
                if out.how.is_some_and(|h| h != how) {
                    return Err("Give one of --beside, --replace and --tab.".into());
                }
                out.how = Some(how);
                continue;
            }
            match arg.as_str() {
                "--workspace" => out.workspace = Some(value()?),
                "--pane" => out.pane = Some(value()?),
                "--focus" => out.focus = true,
                _ if reference.is_none() => reference = Some(arg.clone()),
                _ => return Err(format!("`hal open` shows one thing: “{arg}” is one too many.")),
            }
        }
        out.reference = reference.ok_or("`hal open` needs a reference.")?;
        Ok(out)
    }

    /// Whether it names where to put it (`--workspace`, `--pane`), rather
    /// than leaving it to the layout.
    pub(super) fn targeted(&self) -> bool {
        self.workspace.is_some() || self.pane.is_some()
    }

    /// The layout's `open-at` arguments: the reference, then the options.
    pub(super) fn layout_args(&self) -> Vec<String> {
        let mut args = vec![self.reference.clone()];
        args.extend(self.how.map(|h| h.flag().to_owned()));
        for (option, value) in [("--workspace", &self.workspace), ("--pane", &self.pane)] {
            if let Some(value) = value {
                args.extend([option.to_owned(), value.clone()]);
            }
        }
        if self.focus {
            args.push("--focus".into());
        }
        args
    }
}

/// Why `hal open` from a thread can't open a terminal on another computer.
pub(super) const AGENT_REMOTE_TERMINAL: &str = "A thread can't open a terminal on another \
     computer: only the user can, from the pane picker.";

/// `hal open` (and `hal thread new --workspace/--pane`): show a reference.
/// Aimed at a workspace or pane, the layout's `open-at` puts it there,
/// without taking the user anywhere unless `--focus`. Run by a thread
/// (`thread`), it goes to that thread's workspace, just as quietly (see
/// [`registry::open_near`]). Otherwise it goes where `host::open` puts
/// things. Returns what to say.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        non_local_effect_before_unhandled_error,
        reason = "a reference that can't open near the thread opens elsewhere instead"
    )
)]
pub(super) fn open(opts: &OpenArgs, thread: Option<&str>, cx: &mut App) -> Result<String, String> {
    // A web link a plugin shows itself (a GitHub pull request, say).
    let claimed;
    let opts = match registry::claimed_link(&opts.reference, cx) {
        Some(reference) => {
            claimed = OpenArgs { reference, ..opts.clone() };
            &claimed
        }
        None => opts,
    };
    let reference = &opts.reference;
    // A shell on another computer runs whatever it's typed, whatever a
    // thread's Bash rules say: an agent can't open one.
    if thread.is_some()
        && crate::computers::panels::parse(reference).is_some_and(|r| r.reference == "terminal:new")
    {
        return Err(AGENT_REMOTE_TERMINAL.into());
    }
    crate::computers::panels::reopened(reference, cx);
    // Another computer's panel is resolved there, never by a plugin here:
    // it goes in a pane, as any reference does.
    let remote = crate::computers::panels::parse(reference).is_some();
    let panel = if remote { String::new() } else { registry::resolve_reference(reference, cx)? };
    if !remote && registry::window_of(&panel, cx).is_some() {
        // For a thread the user isn't looking at: held behind a notification.
        if let Some(thread) = thread
            && !opts.focus
            && !super::held::on_screen(thread, cx)
        {
            let owner = panel.split_once('/').map_or(panel.as_str(), |(plugin, _)| plugin);
            super::held::hold(owner, thread, Effect::OpenModal(panel.clone(), "{}".into()), cx);
            super::held::just_held(owner, cx);
            return Ok(format!(
                "{reference} is a window: the user isn't looking at this thread, so a \
                 notification offers it instead."
            ));
        }
        registry::apply_effects(
            "hal",
            vec![Effect::Open(reference.clone(), t::Placement::Auto)],
            cx,
        );
        return Ok(format!("Opened {reference} (a window)."));
    }
    if opts.targeted() {
        let landed = registry::call_layout("open-at", &opts.layout_args(), cx)?;
        registry::bump_epoch(cx);
        return Ok(format!("Opened {reference} in {landed}."));
    }
    if let Some(thread) = thread
        && let Ok(landed) =
            registry::open_near(reference, opts.how.map(How::flag), thread, opts.focus, cx)
    {
        return Ok(format!("Opened {reference} in {landed}."));
    }
    let web = reference.starts_with("https:") || reference.starts_with("http:");
    if web && opts.how.is_none() {
        // Like a clicked link: in a pane showing a page, else beside.
        registry::open_link(reference, cx);
        return Ok(format!("Asked the layout to open {reference}."));
    }
    let effect = match opts.how {
        Some(How::Tab) => Effect::OpenInTab(reference.clone()),
        Some(How::Beside) => Effect::Open(reference.clone(), t::Placement::Beside),
        Some(How::Replace) => Effect::Open(reference.clone(), t::Placement::Replace),
        None => Effect::Open(reference.clone(), t::Placement::Auto),
    };
    registry::apply_effects("hal", vec![effect], cx);
    Ok(format!("Asked the layout to open {reference}."))
}

/// Whether the workspace and pane `opts` aims at are there (the layout's
/// `open-at --check`), before anything is made to show there: `hal thread
/// new` checks before it starts a thread. Nothing to check if it isn't aimed.
pub(super) fn check_target(opts: &OpenArgs, cx: &mut App) -> Result<(), String> {
    if !opts.targeted() {
        return Ok(());
    }
    let mut args = opts.layout_args();
    args.push("--check".into());
    registry::call_layout("open-at", &args, cx).map(drop)
}

/// The view tree as of the last frame, indented by depth; then every
/// workspace's panes, if the layout has workspaces (else what's off screen).
fn views(cx: &mut App) -> String {
    let Some(screen) = cx.try_global::<super::screen::Screen>() else {
        return "Nothing has been drawn yet.".into();
    };
    fn walk(
        views: &[super::screen::ViewRecord],
        parent: Option<u64>,
        depth: usize,
        focused: Option<u64>,
        out: &mut Vec<String>,
    ) {
        for v in views.iter().filter(|v| v.parent == parent) {
            let mark = if focused == Some(v.id) { "*" } else { " " };
            let shows =
                if v.reference.is_empty() { String::new() } else { format!("  {}", v.reference) };
            let props = if v.props.is_empty() || v.props == "{}" {
                String::new()
            } else {
                format!("  {}", v.props)
            };
            out.push(format!(
                "{mark}{}{} {}/{}  [{}]{shows}{props}",
                "  ".repeat(depth),
                v.id,
                v.plugin,
                v.surface,
                v.slot
            ));
            walk(views, Some(v.id), depth + 1, focused, out);
        }
    }
    let mut out = Vec::new();
    walk(&screen.views, None, 0, screen.focused, &mut out);
    if out.is_empty() {
        out.push("No views on screen.".into());
    }
    if let Some(super::screen::WorkspaceContext { project, thread }) =
        super::screen::current_workspace(cx)
    {
        let none = || "none".to_owned();
        out.push(format!(
            "\nThis workspace is about: project {}, thread {}",
            project.unwrap_or_else(none),
            thread.unwrap_or_else(none)
        ));
    }
    match registry::call_layout("workspaces", &[], cx) {
        Ok(workspaces) => out.push(format!("\n{workspaces}")),
        Err(_) => {
            let offscreen = super::screen::offscreen(cx);
            if !offscreen.is_empty() {
                out.push(format!(
                    "\nOff screen (in a tab behind another, or another workspace):\n  {}",
                    offscreen.join("\n  ")
                ));
            }
        }
    }
    out.join("\n")
}

fn processes(plugin: Option<&str>) -> String {
    let rows: Vec<String> = crate::processes::global()
        .list_all()
        .into_iter()
        .filter(|row| plugin.is_none_or(|p| p == row.plugin))
        .map(|row| {
            let p = &row.info;
            let state = match (p.running, p.exit_code) {
                (true, _) => "running".to_owned(),
                (false, Some(code)) => format!("exited {code}"),
                (false, None) => "killed".to_owned(),
            };
            format!(
                "{}/{}  pid {}  {}  {}  {} bytes\n    {}  (in {})",
                row.plugin,
                p.id,
                row.pid,
                if p.pty { "pty" } else { "pipe" },
                state,
                p.output_len,
                p.command.join(" "),
                p.cwd,
            )
        })
        .collect();
    if rows.is_empty() {
        match plugin {
            Some(p) => format!("{p} has no processes."),
            None => "No plugin has started a process.".into(),
        }
    } else {
        rows.join("\n")
    }
}

fn state_name(p: &t::PluginStatus) -> &'static str {
    match p.state {
        t::PluginState::Loaded if p.paused => "paused (the built-in is running instead)",
        t::PluginState::Loaded if p.error.is_some() => "running, last build failed",
        t::PluginState::Loaded => "running",
        t::PluginState::Building => "building",
        // Never loaded, and nothing went wrong: new, waiting to be published.
        t::PluginState::Failed if p.error.is_none() && p.build.is_none() => "not loaded yet",
        t::PluginState::Failed => "failed",
        t::PluginState::Disabled => "off",
    }
}

fn status(id: Option<&str>, cx: &mut App) -> Reply {
    let statuses = cx.global::<PluginRegistry>().statuses(cx);
    let sources = cx.global::<PluginRegistry>().sources(cx.global::<super::config::UiConfig>());
    let source = |p: &t::PluginStatus| sources.iter().find(|s| s.id == p.id);
    let unpublished = |p: &t::PluginStatus| {
        source(p).filter(|s| s.unpublished).map(|_| {
            format!("unpublished changes: saving doesn't load them; `hal build {}` does", p.id)
        })
    };
    let live = |p: &t::PluginStatus| source(p).is_some_and(|s| s.live_reload);
    let kind = |p: &t::PluginStatus| {
        if p.customized {
            "built-in, customized"
        } else if p.builtin {
            "built-in"
        } else if p.source_dir.as_deref().is_some_and(|d| d.contains("/.halicarnassus/plugins/")) {
            "project"
        } else {
            "user"
        }
    };
    let now = unix_now();
    let Some(id) = id else {
        let mut out = Vec::with_capacity(statuses.len());
        let mut warnings = Vec::new();
        for p in &statuses {
            let mut line = format!("{}  {}  [{}]  {}", p.id, p.name, kind(p), state_name(p));
            if let Some(dir) = &p.source_dir {
                write!(line, "\n    source: {dir}").ok();
                if live(p) {
                    line.push_str(" (live reload: saving loads it)");
                }
            }
            if let Some(note) = unpublished(p) {
                write!(line, "\n    {note}").ok();
            }
            if let Some(build) = &p.build {
                write!(line, "\n    build: {}", build_line(build, now)).ok();
                // Built-ins share a source tree: say it once, up top.
                if let Some(warning) = off_main_warning(build)
                    && !warnings.contains(&warning)
                {
                    warnings.push(warning);
                }
            }
            if let Some(err) = &p.error {
                write!(line, "\n    error: {}", err.lines().next().unwrap_or_default()).ok();
            }
            if p.update.is_some() {
                write!(
                    line,
                    "\n    update pending: a newer built-in needs merging (`hal merge {}`)",
                    p.id
                )
                .ok();
            }
            out.push(line);
        }
        let mut text = String::new();
        for w in &warnings {
            // Writing to a String can't fail.
            let _ = write!(text, "⚠ {w}\n\n");
        }
        text.push_str(&out.join("\n"));
        return ok(text);
    };
    let Some(p) = statuses.iter().find(|p| p.id == id) else {
        return fail(format!("There's no plugin {id}. `hal status` lists them."));
    };
    let registry = cx.global::<PluginRegistry>();
    let surfaces: Vec<String> = registry
        .surfaces()
        .into_iter()
        .filter(|s| s.id.starts_with(&format!("{id}/")))
        .map(|s| format!("{}{}", s.id, if s.is_layout { " (layout)" } else { "" }))
        .collect();
    let mut out =
        format!("{}  {}\n  kind: {}\n  state: {}\n", p.id, p.name, kind(p), state_name(p));
    if p.checking_requirements {
        out.push_str("  Checking requirements…\n");
    }
    if let Some(note) = &p.setup_error {
        out.push_str("  Setup: ");
        out.push_str(note);
        out.push('\n');
    }
    if !p.description.is_empty() {
        writeln!(out, "  description: {}", p.description).ok();
    }
    if !p.version.is_empty() {
        writeln!(out, "  version: {}", p.version).ok();
    }
    if let Some(dir) = &p.source_dir {
        writeln!(out, "  source: {dir}").ok();
        if live(p) {
            out.push_str("  live reload: on (saving its source rebuilds and loads it)\n");
        }
    }
    if let Some(note) = unpublished(p) {
        writeln!(out, "  {note}").ok();
    }
    if let Some(build) = &p.build {
        out.push_str(&build_details(build, now));
    }
    if !surfaces.is_empty() {
        writeln!(out, "  provides: {}", surfaces.join(", ")).ok();
    }
    let asks: Vec<String> = registry
        .named(id)
        .and_then(|e| e.manifest.as_ref())
        .map(|m| m.capabilities.clone())
        .unwrap_or_default();
    let grantee = crate::processes::grants::grantee_named(id, cx);
    if !asks.is_empty() {
        let described: Vec<String> = asks
            .iter()
            .map(|c| match grantee.as_ref().and_then(|g| crate::processes::is_allowed(g, c, cx)) {
                _ if crate::processes::grants::active_builtin_has(id, c, cx) => {
                    format!("{c} (built-in: always allowed)")
                }
                Some(true) => format!("{c} (allowed)"),
                Some(false) => format!("{c} (declined; `hal grant {id} {c}`)"),
                None if grantee
                    .as_ref()
                    .is_some_and(|g| crate::processes::grants::is_pending(g, c, cx)) =>
                {
                    format!("{c} (waiting for the user to answer)")
                }
                None => format!("{c} (not asked yet)"),
            })
            .collect();
        writeln!(out, "  capabilities: {}", described.join(", ")).ok();
    }
    if let Some(update) = &p.update {
        out.push_str("  update pending: a newer built-in couldn't be merged automatically\n");
        if !update.conflicts.is_empty() {
            writeln!(out, "    conflicts in: {}", update.conflicts.join(", ")).ok();
        }
        if let Some(err) = &update.build_error {
            write!(out, "    the clean merge doesn't build:\n{err}\n").ok();
        }
    }
    if let Some(err) = &p.error {
        write!(out, "  error:\n{err}\n").ok();
    }
    if let Some(tail) = super::cli_log::tail(&p.id, 8) {
        write!(out, "  log (the last lines; `hal log {}` for more):\n{tail}\n", p.id).ok();
    }
    ok(out)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "just now", "40 s ago", "3 min ago", "2 h ago", "5 days ago".
pub(crate) fn ago(then: u64, now: u64) -> String {
    match now.saturating_sub(then) {
        0..5 => "just now".into(),
        s @ 5..60 => format!("{s} s ago"),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86400 => "1 day ago".into(),
        s => format!("{} days ago", s / 86400),
    }
}

/// The source changed after the running build (a rebuild is pending or failed).
fn source_newer(build: &t::PluginBuild) -> bool {
    matches!((build.source_modified_at, build.built_at), (Some(src), Some(bin)) if src > bin)
}

/// "tasks worktree, tasks @ 1a2b3c4" or "main @ abcdef0".
fn checkout_label(git: &t::SourceGit) -> String {
    let at = format!("{} @ {}", git.branch.as_deref().unwrap_or("detached"), git.commit);
    match &git.main_checkout {
        Some(_) => {
            let name = std::path::Path::new(&git.root)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            format!("{} worktree, {at}", name.unwrap_or_else(|| git.root.clone()))
        }
        None => at,
    }
}

/// One line: when it was built, from which checkout and commit, and what
/// isn't committed.
fn build_line(build: &t::PluginBuild, now: u64) -> String {
    let mut parts = vec![match build.built_at {
        Some(at) => format!("built {}", ago(at, now)),
        None => "built at an unknown time".into(),
    }];
    if let Some(git) = &build.git {
        parts.push(checkout_label(git));
        match git.uncommitted {
            Some(0) => parts.push("committed".into()),
            Some(1) => parts.push("1 uncommitted change".into()),
            Some(n) => parts.push(format!("{n} uncommitted changes")),
            None => {}
        }
    }
    if source_newer(build) {
        parts.push("source changed since".into());
    }
    parts.join(" · ")
}

/// Why a built-in's source is out of the ordinary (`plugin-build.off-main`).
fn off_main_warning(build: &t::PluginBuild) -> Option<String> {
    let git = build.git.as_ref().filter(|_| build.off_main)?;
    let from = match (&git.main_checkout, &git.branch) {
        (Some(main), _) => format!("the worktree {}, not the main checkout ({main})", git.root),
        (None, Some(branch)) => format!("branch {branch}, not the default branch"),
        (None, None) => format!("a detached HEAD ({}), not the default branch", git.commit),
    };
    Some(format!("Built-in plugins are built from {from}: changes on main won't reach this app."))
}

/// `hal status <id>`'s build section.
fn build_details(build: &t::PluginBuild, now: u64) -> String {
    let mut out = vec![format!("  build: {}", build.wasm)];
    let when = build.built_at.map_or_else(|| "unknown".into(), |at| ago(at, now));
    let by = if build.fresh { "by this app" } else { "before the app loaded it" };
    out.push(format!("    built: {when}, {by}"));
    let code = if build.from_cache { "from the compiled cache" } else { "compiled when loaded" };
    out.push(format!("    machine code: {code}"));
    if let Some(at) = build.source_modified_at {
        let after = if source_newer(build) {
            " (after this build: a rebuild is pending or failed)"
        } else {
            ""
        };
        out.push(format!("    source last changed: {}{after}", ago(at, now)));
    }
    match &build.git {
        Some(git) => {
            let place = match &git.main_checkout {
                Some(main) => format!("worktree of {main}"),
                None => "main checkout".into(),
            };
            out.push(format!("    git: {} in {} ({place})", checkout_label(git), git.root));
            out.push(match git.uncommitted {
                Some(n) => format!(
                    "    uncommitted changes: {n} (in its folder and the SDK it builds against)"
                ),
                None => "    uncommitted changes: unknown (git isn't installed)".into(),
            });
        }
        None => out.push("    git: not in a git checkout".into()),
    }
    if let Some(warning) = off_main_warning(build) {
        out.push(format!("    ⚠ {warning}"));
    }
    out.iter().fold(String::new(), |mut text, line| {
        text.push_str(line);
        text.push('\n');
        text
    })
}

fn panels(cx: &mut App) -> Reply {
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<UiConfig>();
    let surfaces = registry.surfaces_with(config);
    let current = registry::current_layout(cx).unwrap_or_default();
    let mut out = String::from("Layouts:\n");
    for s in surfaces.iter().filter(|s| s.is_layout) {
        let mark = if s.id == current { "*" } else { " " };
        writeln!(out, " {mark} {}  {}", s.id, s.title).ok();
    }
    out.push_str("\nPanels:\n");
    for s in surfaces.iter().filter(|s| !s.is_layout) {
        writeln!(out, "   {}  {}", s.id, s.title).ok();
    }
    out.push_str("\nSettings sections:\n");
    for s in registry.settings_sections_with(config) {
        writeln!(out, "   {}  {}", s.panel, s.title).ok();
    }
    out.push_str(
        "\nReferences (`hal open <kind>:<id>`):\n   panel:<plugin-id>/<panel>  any panel above\n",
    );
    let mut viewers: Vec<(String, String)> = registry
        .loaded_ids(config)
        .iter()
        .filter_map(|id| registry.active(id, config)?.manifest.clone())
        .flat_map(|m| {
            m.viewers
                .iter()
                .map(|v| (v.kind.clone(), format!("{}/{}", m.id, v.panel)))
                .collect::<Vec<_>>()
        })
        .collect();
    viewers.sort();
    for (kind, panel) in viewers {
        writeln!(out, "   {kind}:…  shown by {panel}").ok();
    }
    ok(out)
}

/// Reply once the UI has caught up with a driving command: plugins handle the
/// event, re-render, and focus/timer effects (often a frame or two later) run.
async fn settled(result: Result<String, String>, cx: &mut AsyncApp) -> Reply {
    if result.is_ok() {
        for _ in 0..3 {
            cx.update(super::drive::settle);
            cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
        }
    }
    match result {
        Ok(out) => ok(out),
        Err(err) => fail(err),
    }
}

/// Capture the app's window: rendered by the app itself when it can (no
/// Screen Recording permission, which macOS ties to each ad-hoc signed build),
/// else with `screencapture`.
/// `hal browser …`: the app's web pages (see `src/ui/webview.rs`).
#[cfg(target_os = "macos")]
async fn browser(args: &[String], cwd: &Path, cx: &mut AsyncApp) -> Reply {
    use crate::ui::webview;
    let usage = || usage(HELP, "hal browser").unwrap_or_default();
    // `--page <n>` anywhere before `--`; the rest are the command's words.
    let mut page = None;
    let mut words: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                words.extend(it.by_ref().map(String::as_str));
            }
            "--page" => match it.next().and_then(|n| n.parse::<u32>().ok()) {
                Some(n) => page = Some(n),
                None => {
                    return fail(format!(
                        "`--page` takes a page number (`hal browser list`).\n\n{}",
                        usage()
                    ));
                }
            },
            word => words.push(word),
        }
    }
    let Some((&command, rest)) = words.split_first() else {
        return cx.update(|_| ok(browser_list()));
    };
    if command == "list" {
        return cx.update(|_| ok(browser_list()));
    }
    let Some(page) = page.or_else(|| cx.update(|_| webview::default_page())) else {
        return fail("No web pages are open. Open one with `hal open https://…`.");
    };
    match (command, rest) {
        ("read", []) => {
            let js = "JSON.stringify({url: location.href, title: document.title, \
                      text: document.body ? document.body.innerText : ''})";
            let rx = cx.update(|_| webview::eval(page, js));
            match rx.await {
                Ok(Ok(json)) => {
                    let value: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
                    let field = |k: &str| {
                        value.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_owned()
                    };
                    ok(format!("{}\n{}\n\n{}", field("title"), field("url"), field("text").trim()))
                }
                Ok(Err(err)) => fail(err),
                Err(_) => fail("The page went away."),
            }
        }
        ("eval", [_, ..]) => {
            let js = rest.join(" ");
            let rx = cx.update(|_| webview::eval(page, &js));
            match rx.await {
                Ok(Ok(result)) => ok(result),
                Ok(Err(err)) => fail(err),
                Err(_) => fail("The page went away."),
            }
        }
        ("screenshot", [path]) => {
            let path = cwd.join(path);
            let rx = cx.update(|_| webview::screenshot(page, path.clone()));
            match rx.await {
                Ok(Ok(())) => ok(format!("Saved {}", path.display())),
                Ok(Err(err)) => fail(err),
                Err(_) => fail("The page went away."),
            }
        }
        _ => fail(usage()),
    }
}

#[cfg(target_os = "macos")]
fn browser_list() -> String {
    let pages = crate::ui::webview::list();
    if pages.is_empty() {
        return "No web pages are open. Open one with `hal open https://…`.".to_owned();
    }
    pages
        .iter()
        .map(|p| {
            let mark = if p.focused {
                "*"
            } else if p.shown {
                "+"
            } else {
                " "
            };
            let title = if p.title.is_empty() { String::new() } else { format!("  {}", p.title) };
            format!("{mark} {}  {}{title}  ({})", p.number, p.url, p.plugin)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(not(target_os = "macos"))]
async fn browser(_args: &[String], _cwd: &Path, _cx: &mut AsyncApp) -> Reply {
    fail("Web pages aren't available on this device.")
}

async fn screenshot(path: &Path, cx: &mut AsyncApp) -> Reply {
    if cfg!(feature = "window-capture") {
        let Some(window) = cx.update(|cx| cx.windows().first().copied()) else {
            return fail("There's no Halicarnassus window to capture.");
        };
        return match crate::dev::capture_with_pages(window, path, 0, cx).await {
            Ok(()) => ok(format!("Saved {}", path.display())),
            Err(err) => fail(err),
        };
    }
    screencapture(path, cx).await
}

/// Capture the app's window with `screencapture`. macOS asks for the Screen
/// Recording permission.
async fn screencapture(path: &Path, cx: &mut AsyncApp) -> Reply {
    let Some(window) = cx.update(|_| window_number()) else {
        return fail("There's no visible Halicarnassus window to capture.");
    };
    let path = path.to_owned();
    let result = cx
        .background_spawn(async move {
            std::process::Command::new("/usr/sbin/screencapture")
                .args(["-x", "-o", &format!("-l{window}")])
                .arg(&path)
                .output()
                .map(|out| (out, path))
        })
        .await;
    match result {
        Ok((out, path)) if out.status.success() && path.exists() => {
            ok(format!("Saved {}", path.display()))
        }
        Ok((out, _)) => fail(format!(
            "screencapture failed: {}. If the system denied Screen Recording, allow Halicarnassus in System \
             Settings → Privacy & Security → Screen Recording.",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(err) => fail(format!("Couldn't run screencapture: {err}")),
    }
}

/// The window server's number for the app's largest visible window.
#[cfg(target_os = "macos")]
fn window_number() -> Option<isize> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.windows()
        .iter()
        .filter(|w| w.isVisible())
        .max_by(|a, b| {
            let (a, b) = (a.frame().size, b.frame().size);
            (a.width * a.height).total_cmp(&(b.width * b.height))
        })
        .map(|w| w.windowNumber())
}

#[cfg(not(target_os = "macos"))]
fn window_number() -> Option<isize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `hal <args>` as a paired computer sends it, in a bare app, to the end.
    fn forwarded_in(app: &gpui::TestAppContext, args: &str) -> (bool, String) {
        let out = std::rc::Rc::new(std::cell::RefCell::new(None));
        let words: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        let o = out.clone();
        app.to_async()
            .spawn(async move |cx| {
                let caller = super::super::cli_thread::RemoteCaller {
                    device: "00112233445566778899aabbccddeeff".into(),
                    device_name: "Ada's MacBook Pro".into(),
                    from: None,
                    server: "0123456789abcdef".into(),
                };
                *o.borrow_mut() = Some(run_forwarded(&words, Path::new(""), &caller, cx).await);
            })
            .detach();
        app.run_until_parked();
        out.borrow_mut().take().expect("it finished")
    }

    #[test]
    fn a_paired_computer_runs_only_thread_models_and_project() {
        let app = super::super::registry::tests::bare_app();
        for allowed in ["thread list", "models", "project", "project list"] {
            let (ok, out) = forwarded_in(&app, allowed);
            assert!(ok, "{allowed}: {out}");
        }
        for refused in ["project add rel", "project rename x", "call hal.x y", "query x", ""] {
            let (ok, out) = forwarded_in(&app, refused);
            assert!(!ok, "{refused}: {out}");
        }
        let (_, out) = forwarded_in(&app, "project add rel");
        assert!(out.contains("full path"), "{out}");
        // Adding and removing run `hal project`'s own code.
        let (ok, out) = forwarded_in(&app, "project remove /nowhere/x");
        assert!(!ok && out.contains("No project"), "{out}");
        let (_, out) = forwarded_in(&app, "models foo");
        assert!(out.contains("no arguments"), "{out}");
    }

    /// An agent's preview is checked at once and held, never opened.
    #[test]
    fn an_agents_preview_waits_on_a_notification() {
        let app = super::super::registry::tests::bare_app();
        let count = |app: &gpui::TestAppContext| {
            app.update(|cx| {
                cx.try_global::<super::super::notifications::Notifications>()
                    .map_or(0, |n| n.items().len())
            })
        };
        let hold = |app: &gpui::TestAppContext, method: &str, words: &str| {
            app.update(|cx| hold_preview("t1", method, &args(words), "/w".into(), cx))
        };
        for (method, bad) in
            [("show", ""), ("show", "--caption x"), ("show-at", "x a.png"), ("show", "--loud a")]
        {
            let reply = hold(&app, method, bad);
            assert!(!reply.ok, "{method} {bad}: {}", reply.output);
        }
        assert_eq!(count(&app), 0);
        let reply = hold(&app, "show", "--caption dark a.png b.png");
        assert!(reply.ok && reply.output.contains("(2 files)"), "{}", reply.output);
        assert!(!reply.output.contains("Next time"), "{}", reply.output);
        let reply = hold(&app, "show-at", "0 a.png");
        assert!(reply.output.contains("(a.png)") && reply.output.contains("Next time"));
        assert_eq!(count(&app), 2);
    }

    #[gpui::test]
    fn a_thread_cant_open_a_terminal_on_another_computer(cx: &mut gpui::TestAppContext) {
        let opts = OpenArgs {
            reference: "remote:0123456789abcdef:terminal:new".into(),
            ..OpenArgs::default()
        };
        let refused = cx.update(|cx| open(&opts, Some("thread-1"), cx));
        assert_eq!(refused, Err(AGENT_REMOTE_TERMINAL.to_owned()));
    }

    fn build(git: Option<t::SourceGit>, off_main: bool) -> t::PluginBuild {
        t::PluginBuild {
            wasm: "/x.wasm".into(),
            fresh: true,
            from_cache: false,
            built_at: Some(1000),
            source_modified_at: Some(990),
            git,
            off_main,
        }
    }

    fn git(main_checkout: Option<&str>, uncommitted: Option<u32>) -> t::SourceGit {
        t::SourceGit {
            root: "/repo/.claude/worktrees/tasks".into(),
            main_checkout: main_checkout.map(str::to_owned),
            branch: Some("tasks".into()),
            default_branch: false,
            commit: "1a2b3c4".into(),
            uncommitted,
        }
    }

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn usage_picks_a_commands_entries() {
        assert_eq!(
            usage(HELP, "hal build").as_deref(),
            Some(
                "  hal build <id>                    publish: build, load and wait; prints compiler errors, fails if it fails"
            )
        );
        // Continuation lines come along; every `hal mouse …` entry does.
        let mouse = usage(HELP, "hal mouse").unwrap();
        assert!(
            mouse.contains("--right: right button") && mouse.contains("hal mouse drag"),
            "{mouse}"
        );
        // A prefix of another command's name isn't that command.
        assert!(usage(HELP, "hal re").is_none());
        assert!(!usage(HELP, "hal reset").unwrap().contains("restart"));
        assert!(usage(HELP, "hal nonsense").is_none());
    }

    #[test]
    fn help_and_unknown_options_are_answered_before_running() {
        let check = |line: &str| {
            let a = args(line);
            check_options(&a[0], &a[1..]).map(|r| (r.ok, r.output))
        };
        // `--help` and `-h` anywhere among the options: the usage, nothing run.
        let (ok, out) = check("restart --help").unwrap();
        assert!(ok && out.starts_with("  hal restart"), "{out}");
        assert!(check("open thread:abc -h").unwrap().0);
        // Unknown options are refused, known ones pass.
        let (ok, out) = check("open thread:abc --besides").unwrap();
        assert!(!ok && out.contains("no option `--besides`"), "{out}");
        assert!(check("open thread:abc --beside").is_none());
        assert!(check("open thread:abc --workspace 2 --pane pane-3 --tab --focus").is_none());
        assert!(check("mouse move -5 10 --pressed").is_none());
        assert!(check("restart --force").is_none());
        assert!(check("keys --verbose").is_some());
        // After `--`, it's text.
        assert!(check("keys -- --help").is_none());
        assert!(check("input hal.palette palette -- --x").is_none());
        // Plugins' methods and `thread` read their own options.
        assert!(check("call tasks list --all").is_none());
        assert!(check("thread new --help").is_none());
        // Unknown commands are left to say so themselves.
        assert!(check("frobnicate --help").is_none());
    }

    #[test]
    fn notify_takes_the_title_from_the_words_that_arent_options() {
        let spec =
            notify_spec(&args("Build done --level success --open thread:t1 --key build --sticky"))
                .unwrap();
        assert_eq!(spec.title, "Build done");
        assert_eq!(spec.level, t::NotificationLevel::Success);
        assert_eq!(spec.open.as_deref(), Some("thread:t1"));
        assert_eq!(spec.key, "build");
        assert_eq!(spec.kind, "hal.notify");
        assert!(spec.sticky && spec.body.is_none());
        assert!(notify_spec(&args("--level loud hi")).unwrap_err().contains("loud"));
        assert!(notify_spec(&args("hi --body")).unwrap_err().contains("--body"));
        assert!(notify_spec(&args("--body text")).is_err());
    }

    #[test]
    fn ago_reads_naturally() {
        assert_eq!(ago(100, 102), "just now");
        assert_eq!(ago(100, 140), "40 s ago");
        assert_eq!(ago(0, 180), "3 min ago");
        assert_eq!(ago(0, 7200), "2 h ago");
        assert_eq!(ago(0, 90_000), "1 day ago");
        assert_eq!(ago(0, 5 * 86400), "5 days ago");
        assert_eq!(ago(200, 100), "just now");
    }

    #[test]
    fn build_line_names_the_worktree_and_changes() {
        let b = build(Some(git(Some("/repo"), Some(3))), true);
        assert_eq!(
            build_line(&b, 1120),
            "built 2 min ago · tasks worktree, tasks @ 1a2b3c4 · 3 uncommitted changes"
        );
        let mut stale = build(None, false);
        stale.source_modified_at = Some(1010);
        assert_eq!(build_line(&stale, 1000), "built just now · source changed since");
    }

    #[test]
    fn warns_only_when_off_main() {
        assert!(off_main_warning(&build(Some(git(Some("/repo"), None)), false)).is_none());
        let warning = off_main_warning(&build(Some(git(Some("/repo"), None)), true)).unwrap();
        assert!(
            warning.contains("/repo/.claude/worktrees/tasks")
                && warning.contains("not the main checkout (/repo)")
        );
        let branch = off_main_warning(&build(Some(git(None, None)), true)).unwrap();
        assert!(branch.contains("branch tasks, not the default branch"));
    }

    #[test]
    fn open_reads_where_to_put_it() {
        let parse =
            |line: &str| OpenArgs::parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>());
        // Options go anywhere around the reference.
        let opts = parse("--workspace Workers thread:abc --tab --focus").unwrap();
        assert_eq!(
            opts,
            OpenArgs {
                reference: "thread:abc".into(),
                how: Some(How::Tab),
                workspace: Some("Workers".into()),
                pane: None,
                focus: true,
            }
        );
        assert!(opts.targeted());
        assert_eq!(
            opts.layout_args(),
            ["thread:abc", "--tab", "--workspace", "Workers", "--focus"]
        );
        let opts = parse("file:/a.rs --pane pane-7 --beside").unwrap();
        assert_eq!(opts.layout_args(), ["file:/a.rs", "--beside", "--pane", "pane-7"]);
        // Left to the layout, as before.
        let opts = parse("thread:abc --replace").unwrap();
        assert!(!opts.targeted() && opts.how == Some(How::Replace));
        for bad in ["--tab", "thread:a thread:b", "thread:a --tab --beside", "thread:a --pane"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn serve_signals_flushed_after_writing_reply() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let handle = std::thread::spawn(move || serve(server, tx));
        writeln!(client, r#"{{"args":["restart"],"cwd":"/tmp"}}"#).unwrap();
        client.flush().unwrap();

        let request = futures::executor::block_on(rx.next()).expect("request received");
        assert_eq!(request.args, ["restart"]);
        let (flushed_tx, flushed_rx) = oneshot::channel();
        request.reply.send(ok("Restarting").with_flushed(flushed_tx)).ok().unwrap();

        assert!(futures::executor::block_on(flushed_rx).is_ok());
        handle.join().unwrap();

        let mut response = String::new();
        BufReader::new(client).read_line(&mut response).unwrap();
        let value: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["output"], "Restarting");
        assert_eq!(value["shutdown"], false);
    }
}
