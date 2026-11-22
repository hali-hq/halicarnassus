//! The socket the `hal` command talks to (see `src/bin/hal/main.rs`).
//!
//! One request per connection: a JSON line `{"args": [...], "cwd": "..."}`,
//! answered with `{"ok": bool, "output": "..."}`. Connections are read on
//! their own threads; commands run on the app's main thread like any other
//! UI action, so `hal` sees and changes exactly what the window shows.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{App, AppContext as _, AsyncApp};

use super::{
    config::UiConfig,
    manager,
    registry::{self, PluginRegistry},
    runtime::{Effect, t},
};
use crate::{app_state, locations, store};

pub fn socket_path() -> PathBuf {
    locations::socket_path(&store::data_dir())
}

struct Request {
    args: Vec<String>,
    cwd: PathBuf,
    /// The app thread whose Claude ran `hal` (`HAL_THREAD`), if any.
    thread: Option<String>,
    reply: oneshot::Sender<Reply>,
}

pub(super) struct Reply {
    pub ok: bool,
    pub output: String,
}

pub(super) fn ok(output: impl Into<String>) -> Reply {
    Reply {
        ok: true,
        output: output.into(),
    }
}

pub(super) fn fail(output: impl Into<String>) -> Reply {
    Reply {
        ok: false,
        output: output.into(),
    }
}

/// Start listening, unless another instance of the app already is.
pub fn start(cx: &mut App) {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        eprintln!(
            "[hal] another Halicarnassus is answering on {}",
            path.display()
        );
        return;
    }
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("[hal] couldn't listen on {}: {err}", path.display());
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
                let reply = run(&request.args, &request.cwd, request.thread, cx).await;
                let _ = request.reply.send(reply);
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
    let reply = match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(value) => {
            let args = value["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = PathBuf::from(value["cwd"].as_str().unwrap_or("/"));
            let thread = value["thread"].as_str().map(str::to_owned);
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .unbounded_send(Request {
                    args,
                    cwd,
                    thread,
                    reply: reply_tx,
                })
                .is_err()
            {
                return;
            }
            futures::executor::block_on(reply_rx)
                .unwrap_or_else(|_| fail("The app is shutting down."))
        }
        Err(err) => fail(format!("Bad request: {err}")),
    };
    let json = serde_json::json!({ "ok": reply.ok, "output": reply.output });
    let mut stream = stream;
    let _ = writeln!(stream, "{json}");
    let _ = stream.flush();
}

const HELP: &str = "\
hal: drive the running Halicarnassus app.

  hal whoami                        this instance: version, build, app path, data dir
  hal restart                       restart in place on the current binary (e.g. a new build),
                                    keeping conversations, turns in progress and terminals running
  hal thread …                      start Claude threads, message them, read them (`hal thread`)
  hal status [id]                   plugins: state, source folder, errors, pending updates
  hal panels                        layouts, panels, and the kinds of reference plugins show
  hal new <name> [idea…]            scaffold a plugin (opened in a pane); prints its folder
  hal customize <id>                the folder to edit for a plugin (copies a built-in if needed)
  hal build <id>                    build now and wait; prints compiler errors, fails if it fails
  hal layout <layout>               switch layout
  hal open <ref> [--beside|--replace]  show thread:<id>, file:<path>, panel:<plugin>/<panel>…
                                    (the layout picks the pane)
  hal views                         every view on screen: what it shows, where; * = focused
  hal commands                      plugin commands
  hal run <command>                 run a plugin command
  hal screenshot <file.png>         capture the window
  hal ui [plugin] [--text]          what's on screen to click or type into (and its text)
  hal click <action> [plugin]       click the element with that action (or the one containing it)
  hal keys <keys…>                  type into whatever has focus; {enter}, {cmd-k}, {escape}…
  hal input <plugin> <id> [text…]   set an input's text, as if typed (empty text clears it)
  hal focus <plugin> <id>           focus an input
  hal mouse click <x> <y> [--fast] [--cmd]  a real press and release at window point x,y
                                    (hit-tested; --fast: press before the frame after arriving
                                    is drawn; --cmd: with ⌘ held; --right: right button)
  hal mouse drag <x1> <y1> <x2> <y2>  press, move there with the button held, release
  hal mouse down|up|move <x> <y>    one pointer event (move --pressed: with the button held)
  hal merge <id>                    merge a pending update to a customized built-in, in a new Claude thread
  hal reset <id>                    drop your copy of a built-in (moved to a backup folder)
  hal processes [id]                processes plugins have started (all, or one plugin's)
  hal grant <id> [capability]       allow a plugin a capability (default: process;
                                    also read-files, write-files, threads)
  hal revoke <id> [capability]      decline it (stops the plugin's processes)";

async fn run(args: &[String], cwd: &Path, thread: Option<String>, cx: &mut AsyncApp) -> Reply {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let rest = |i: usize| args.get(i..).map(|a| a.join(" ")).unwrap_or_default();
    match (arg(0), arg(1)) {
        (None | Some("help" | "-h" | "--help"), _) => ok(HELP),
        (Some("whoami"), _) => ok(crate::instance::describe()),
        (Some("thread"), _) => super::cli_thread::run(&args[1..], cwd, thread.as_deref(), cx).await,
        (Some("call"), Some(plugin)) => {
            let Some(method) = arg(2) else {
                return fail(format!("Usage: hal call {plugin} <method> [args…]"));
            };
            let caller = super::runtime::t::Caller {
                thread,
                cwd: cwd.display().to_string(),
            };
            cx.update(|cx| match super::registry::call_method(plugin, method, &args[3..], &caller, cx) {
                Ok(out) => ok(out),
                Err(err) => fail(err),
            })
        }
        (Some("restart"), _) => cx.update(|cx| match crate::handoff::restart(cx) {
            Ok(()) => ok("Restarting in place. Conversations and terminals keep running."),
            Err(err) => fail(err),
        }),
        (Some("status"), id) => cx.update(|cx| status(id, cx)),
        (Some("panels"), _) => cx.update(panels),
        (Some("new"), Some(name)) => {
            let created = cx.update(|cx| manager::create_files(name, &rest(2), true, cx));
            match created {
                Ok((id, dir)) => {
                    let key = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let built = manager::rebuild_now(&key, cx).await;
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
                "Edit {plugin_id} in {}\nSaved changes rebuild and hot-reload; run `hal build {plugin_id}` \
                 to see errors.",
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
        (Some("open"), Some(reference)) => {
            let placement = if args.iter().any(|a| a == "--beside") {
                t::Placement::Beside
            } else if args.iter().any(|a| a == "--replace") {
                t::Placement::Replace
            } else {
                t::Placement::Auto
            };
            let reference = reference.to_owned();
            let reply = cx.update(|cx| match registry::resolve_reference(&reference, cx) {
                Ok(panel) => {
                    let window = registry::window_of(&panel, cx).is_some();
                    registry::apply_effects("hal", vec![Effect::Open(reference.clone(), placement)], cx);
                    Ok(if window {
                        format!("Opened {reference} (a window).")
                    } else {
                        format!("Asked the layout to open {reference}.")
                    })
                }
                Err(why) => Err(why),
            });
            settled(reply, cx).await
        }
        (Some("views"), _) => {
            settled(Ok(String::new()), cx).await;
            cx.update(|cx| ok(views(cx)))
        }
        (Some("commands"), _) => cx.update(|cx| {
            let commands = cx.global::<PluginRegistry>().commands_with(cx.global::<UiConfig>());
            ok(commands
                .iter()
                .map(|c| {
                    let keys = c.keys.as_deref().map(|k| format!("  [{k}]")).unwrap_or_default();
                    format!("{}  {}{keys}", c.id, c.title)
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }),
        (Some("run"), Some(command)) => cx.update(|cx| {
            let known = cx
                .global::<PluginRegistry>()
                .commands_with(cx.global::<UiConfig>())
                .iter()
                .any(|c| c.id == command);
            if !known {
                return fail(format!("There's no command {command}. `hal commands` lists them."));
            }
            registry::run_command(command, cx);
            ok(format!("Ran {command}."))
        }),
        (Some("ui"), _) => {
            let with_text = args.iter().any(|a| a == "--text");
            let plugin = args.iter().skip(1).find(|a| *a != "--text").cloned();
            // Describe what's drawn after the latest changes, not the last frame.
            settled(Ok(String::new()), cx).await;
            cx.update(|cx| ok(super::drive::describe(plugin.as_deref(), with_text, cx)))
        }
        (Some("click"), Some(action)) => {
            let reply = cx.update(|cx| super::drive::click(action, arg(2), cx));
            settled(reply, cx).await
        }
        (Some("keys"), Some(_)) => {
            let spec = rest(1);
            let reply = cx.update(|cx| super::drive::keys(&spec, cx));
            settled(reply, cx).await
        }
        (Some("input"), Some(plugin)) if arg(2).is_some() => {
            let (id, text) = (arg(2).unwrap_or_default().to_owned(), rest(3));
            let reply = cx.update(|cx| super::drive::set_input(plugin, &id, &text, cx));
            settled(reply, cx).await
        }
        (Some("focus"), Some(plugin)) if arg(2).is_some() => {
            let id = arg(2).unwrap_or_default().to_owned();
            let reply = cx.update(|cx| super::drive::focus(plugin, &id, cx));
            settled(reply, cx).await
        }
        (Some("mouse"), Some(kind)) => {
            let num = |i: usize| args.get(i).and_then(|a| a.parse::<f32>().ok());
            let usage = "Usage: hal mouse click|down|up|move <x> <y>, or hal mouse drag <x1> <y1> <x2> <y2>";
            let (Some(x), Some(y)) = (num(2), num(3)) else { return fail(usage) };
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
            // --right: the right button (click only).
            let right = args.iter().any(|a| a == "--right");
            let mut done = Vec::new();
            for (ix, (step, x, y, pressed)) in steps.into_iter().enumerate() {
                match cx.update(|cx| super::drive::mouse(step, x, y, pressed, cmd, right, cx)) {
                    Ok(line) => done.push(line),
                    Err(err) => return fail(err),
                }
                if !(fast && ix == 0) {
                    settled(Ok(String::new()), cx).await;
                }
            }
            ok(format!("Sent: {}", done.join(", ")))
        }
        (Some("screenshot"), Some(path)) => {
            let path = cwd.join(path);
            screenshot(&path, cx).await
        }
        (Some("merge"), Some(id)) => cx.update(|cx| match manager::merge_update(id, cx) {
            Ok(dir) => ok(format!(
                "Merged the new version into {} (conflict markers included) and opened a Claude thread to finish it.",
                dir.display()
            )),
            Err(err) => fail(err),
        }),
        (Some("reset"), Some(id)) => cx.update(|cx| match manager::reset(id, cx) {
            Ok(backup) => ok(format!("Back to the built-in {id}. Your copy was moved to {}", backup.display())),
            Err(err) => fail(err),
        }),
        (Some("processes"), plugin) => ok(processes(plugin)),
        // For `hal hook send-message` (not in the help: sessions ask it,
        // people don't): whether a Claude process is one of our threads'.
        (Some("peer-is-thread"), Some(pid)) => {
            let Ok(pid) = pid.parse::<i32>() else { return fail(format!("Not a process id: {pid}")) };
            cx.update(|cx| {
                let ours = app_state::get(cx).read(cx).all_threads().any(|t| t.read(cx).session_pid() == Some(pid));
                if ours { ok("yes") } else { fail("no") }
            })
        }
        (Some(verb @ ("grant" | "revoke")), Some(id)) => {
            let capability = arg(2).unwrap_or(crate::processes::CAPABILITY).to_owned();
            let allow = verb == "grant";
            cx.update(|cx| {
                // Trusting a project's plugins names the project's folder.
                let known = capability == super::manager::TRUST
                    || cx.global::<PluginRegistry>().entries.iter().any(|e| e.id() == Some(id));
                if !known {
                    return fail(format!("There's no plugin {id}. `hal status` lists them."));
                }
                crate::processes::grant(id, &capability, allow, cx);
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
                | "reset" | "grant" | "revoke" | "open" | "call"),
            ),
            None,
        ) => {
            fail(format!("`hal {command}` needs an argument.\n\n{HELP}"))
        }
        (Some(other), _) => fail(format!("Unknown command `{other}`.\n\n{HELP}")),
    }
}

/// The view tree as of the last frame, indented by depth.
fn views(cx: &App) -> String {
    let Some(screen) = cx.try_global::<super::screen::Screen>() else {
        return "Nothing has been drawn yet.".into();
    };
    fn walk(views: &[super::screen::ViewRecord], parent: Option<u64>, depth: usize, focused: Option<u64>, out: &mut Vec<String>) {
        for v in views.iter().filter(|v| v.parent == parent) {
            let mark = if focused == Some(v.id) { "*" } else { " " };
            let shows = if v.reference.is_empty() { String::new() } else { format!("  {}", v.reference) };
            let props = if v.props.is_empty() || v.props == "{}" { String::new() } else { format!("  {}", v.props) };
            out.push(format!("{mark}{}{} {}/{}  [{}]{shows}{props}", "  ".repeat(depth), v.id, v.plugin, v.surface, v.slot));
            walk(views, Some(v.id), depth + 1, focused, out);
        }
    }
    let mut out = Vec::new();
    walk(&screen.views, None, 0, screen.focused, &mut out);
    if out.is_empty() {
        return "No views on screen.".into();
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
        t::PluginState::Failed => "failed",
        t::PluginState::Disabled => "off",
    }
}

fn status(id: Option<&str>, cx: &mut App) -> Reply {
    let statuses = cx.global::<PluginRegistry>().statuses(cx);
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
    let Some(id) = id else {
        let mut out = Vec::new();
        for p in &statuses {
            let mut line = format!("{}  {}  [{}]  {}", p.id, p.name, kind(p), state_name(p));
            if let Some(dir) = &p.source_dir {
                line.push_str(&format!("\n    source: {dir}"));
            }
            if let Some(err) = &p.error {
                line.push_str(&format!(
                    "\n    error: {}",
                    err.lines().next().unwrap_or_default()
                ));
            }
            if p.update.is_some() {
                line.push_str("\n    update pending: a newer built-in needs merging (Plugins panel → Merge with Claude)");
            }
            out.push(line);
        }
        return ok(out.join("\n"));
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
    let mut out = format!(
        "{}  {}\n  kind: {}\n  state: {}\n",
        p.id,
        p.name,
        kind(p),
        state_name(p)
    );
    if !p.description.is_empty() {
        out.push_str(&format!("  description: {}\n", p.description));
    }
    if let Some(dir) = &p.source_dir {
        out.push_str(&format!("  source: {dir}\n"));
    }
    if !surfaces.is_empty() {
        out.push_str(&format!("  provides: {}\n", surfaces.join(", ")));
    }
    let asks: Vec<String> = registry
        .entries
        .iter()
        .filter_map(|e| e.manifest.as_ref())
        .find(|m| m.id == id)
        .map(|m| m.capabilities.clone())
        .unwrap_or_default();
    if !asks.is_empty() {
        let described: Vec<String> = asks
            .iter()
            .map(|c| match crate::processes::is_allowed(id, c, cx) {
                _ if c == crate::processes::grants::THREADS
                    && crate::processes::grants::active_is_trusted_builtin(id, cx) =>
                {
                    format!("{c} (built-in: always allowed)")
                }
                Some(true) => format!("{c} (allowed)"),
                Some(false) => format!("{c} (declined; `hal grant {id} {c}`)"),
                None if crate::processes::grants::is_pending(id, c, cx) => {
                    format!("{c} (waiting for the user to answer)")
                }
                None => format!("{c} (not asked yet)"),
            })
            .collect();
        out.push_str(&format!("  capabilities: {}\n", described.join(", ")));
    }
    if let Some(update) = &p.update {
        out.push_str("  update pending: a newer built-in couldn't be merged automatically\n");
        if !update.conflicts.is_empty() {
            out.push_str(&format!(
                "    conflicts in: {}\n",
                update.conflicts.join(", ")
            ));
        }
        if let Some(err) = &update.build_error {
            out.push_str(&format!("    the clean merge doesn't build:\n{err}\n"));
        }
    }
    if let Some(err) = &p.error {
        out.push_str(&format!("  error:\n{err}\n"));
    }
    ok(out)
}

fn panels(cx: &mut App) -> Reply {
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<UiConfig>();
    let surfaces = registry.surfaces_with(config);
    let current = registry::current_layout(cx).unwrap_or_default();
    let mut out = String::from("Layouts:\n");
    for s in surfaces.iter().filter(|s| s.is_layout) {
        let mark = if s.id == current { "*" } else { " " };
        out.push_str(&format!(" {mark} {}  {}\n", s.id, s.title));
    }
    out.push_str("\nPanels:\n");
    for s in surfaces.iter().filter(|s| !s.is_layout) {
        out.push_str(&format!("   {}  {}\n", s.id, s.title));
    }
    out.push_str("\nSettings sections:\n");
    for s in registry.settings_sections_with(config) {
        out.push_str(&format!("   {}  {}\n", s.panel, s.title));
    }
    out.push_str("\nReferences (`hal open <kind>:<id>`):\n   panel:<plugin-id>/<panel>  any panel above\n");
    let mut viewers: Vec<(String, String)> = registry
        .loaded_ids(config)
        .iter()
        .filter_map(|id| registry.active(id, config)?.manifest.clone())
        .flat_map(|m| m.viewers.iter().map(|v| (v.kind.clone(), format!("{}/{}", m.id, v.panel))).collect::<Vec<_>>())
        .collect();
    viewers.sort();
    for (kind, panel) in viewers {
        out.push_str(&format!("   {kind}:…  shown by {panel}\n"));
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
async fn screenshot(path: &Path, cx: &mut AsyncApp) -> Reply {
    if cfg!(feature = "window-capture") {
        let Some(window) = cx.update(|cx| cx.windows().first().copied()) else {
            return fail("There's no Halicarnassus window to capture.");
        };
        return match crate::dev::capture(window, path, 0, cx) {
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
            "screencapture failed: {}. If macOS denied Screen Recording, allow Halicarnassus in System \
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
