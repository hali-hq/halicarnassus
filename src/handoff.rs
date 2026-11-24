//! Restarting in place: replace the app's code (a new build) without stopping
//! what it's running.
//!
//! Conversations are `claude` processes talking to the app over pipes, and
//! plugin terminals are processes on PTYs. Quitting would close those pipes and
//! end them. Instead the app `exec`s its new binary in the same process: the
//! pid stays the same, so the processes remain its children, and their
//! descriptors stay open across the `exec` (close-on-exec cleared). What only
//! lived in memory goes through a handoff file:
//!
//! - each thread's process (pid, descriptors, output read past the last full
//!   line) and mid-turn state (streaming items, a running turn's timer);
//! - each plugin process (descriptors, output buffer, title, exit);
//! - plugins' `save_state` and session store, and the text in their inputs
//!   (a draft in the composer…);
//! - which view had focus, and which widget in it the keyboard;
//! - the window's position.
//!
//! Before writing it, every output reader is paused between reads and every
//! event already read is handled, so nothing is lost or seen twice.
//! Transcripts go through the normal save. The new build reads the file at
//! startup ([`take_from_env`]) and each part adopts its share.
//!
//! While the build changes, a picture of the window covers it (see [`curtain`]).

mod curtain;

use std::{
    collections::{BTreeMap, HashMap},
    os::unix::process::CommandExt as _,
    path::PathBuf,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{App, Bounds, DisplayId, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

use crate::{app_state, plugins, processes, thread::ThreadHandoff};

/// Names the handoff file for the new build.
const ENV: &str = "HAL_HANDOFF";
/// Bump when the format changes incompatibly. A build that can't read a
/// handoff kills the processes it lists rather than leaking them.
const VERSION: u32 = 1;
/// The longest we wait for readers to pause and events to drain.
const QUIET_TIMEOUT: Duration = Duration::from_secs(3);

/// Startup test hooks that would repeat something already done (send a
/// message, press keys, restart…); a restart drops them. Timed hooks that only
/// observe or answer (`HAL_SCREENSHOTS`, `HAL_EXIT_AFTER`, `HAL_APPROVE_AT`…)
/// start over, counted from the restart. See `crate::dev`.
const ONE_SHOT_HOOKS: &[&str] = &[
    "HAL_MODEL",
    "HAL_EFFORT",
    "HAL_MODE",
    "HAL_LAYOUT",
    "HAL_AUTOSEND",
    "HAL_RUN",
    "HAL_INPUT",
    "HAL_KEYS",
    "HAL_CRASH",
    "HAL_RELOAD",
    "HAL_CUSTOMIZE",
    "HAL_CREATE",
    "HAL_INSTALL_TOOLCHAIN_AT",
    "HAL_RESTART_AT",
];

#[derive(Default, Serialize, Deserialize)]
pub struct Handoff {
    version: u32,
    threads: Vec<ThreadHandoff>,
    processes: Vec<processes::ProcHandoff>,
    plugin_states: HashMap<String, String>,
    session_store: HashMap<String, BTreeMap<String, String>>,
    /// Older builds didn't hand these over.
    #[serde(default)]
    inputs: Vec<plugins::inputs::InputHandoff>,
    /// Older builds didn't hand this over.
    #[serde(default)]
    focus: Option<plugins::screen::FocusHandoff>,
    window: Option<SavedWindow>,
    /// When the old build called `exec` (unix ms), to log how long the window was gone.
    #[serde(default)]
    exec_at_ms: u64,
    /// The app's and plugins' logs. Older builds didn't hand them over.
    #[serde(default)]
    log: crate::log::LogHandoff,
    /// Lists and boxes scrolled away from where they start. Older builds
    /// didn't hand them over.
    #[serde(default)]
    scrolls: Vec<plugins::scrolls::ScrollHandoff>,
    /// The picture covering the window, to take away once the new one draws.
    /// Older builds didn't put one up.
    #[serde(default)]
    curtain: Option<curtain::CurtainHandoff>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct SavedWindow {
    /// "windowed", "maximized" or "fullscreen".
    kind: WindowKind,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// The display it was on (bounds are relative to it).
    #[serde(default)]
    display: Option<u64>,
    /// The app was frontmost; otherwise the new window shouldn't steal focus.
    #[serde(default = "yes")]
    active: bool,
}

fn yes() -> bool {
    true
}

/// The window shows a "Restarting…" screen (see `crate::plugins::root`)
/// just before the switch, and the new build shows the same screen until its
/// plugins are ready, so a restart reads as one screen rather than a window
/// closing and another opening.
static LEAVING: AtomicBool = AtomicBool::new(false);
static ARRIVING: AtomicBool = AtomicBool::new(false);

/// The new window has opened. Without focus (the app wasn't in front), it
/// goes under the picture covering the restart, where the old window was.
pub fn window_opened(window: &gpui::Window, focused: bool) {
    if !focused {
        curtain::opened_behind(window);
    }
}

/// The window has drawn a real frame (not the restart screen): take away the
/// picture covering it, if the previous build put one up.
pub fn drew_window(cx: &mut App) {
    curtain::lift(cx);
}

/// Whether to show the restart screen. `ready`: plugins have loaded. Once the
/// new build is ready the screen goes (and the gap is logged).
pub fn restart_screen(ready: bool) -> bool {
    if LEAVING.load(Ordering::Relaxed) {
        return true;
    }
    if !ARRIVING.load(Ordering::Relaxed) {
        return false;
    }
    if !ready {
        return true;
    }
    ARRIVING.store(false, Ordering::Relaxed);
    let exec_at = take(|h| h.exec_at_ms).unwrap_or(0);
    if exec_at > 0 {
        log!("[handoff] back after {} ms", now_ms().saturating_sub(exec_at));
    }
    false
}

/// Log a step of coming back from a restart (ms since the old build's `exec`).
pub fn mark(step: &str) {
    // Only after a restart: otherwise nothing was received.
    let exec_at = RECEIVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map_or(0, |h| h.exec_at_ms);
    if exec_at > 0 {
        log!("[handoff] {step} at +{} ms", now_ms().saturating_sub(exec_at));
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum WindowKind {
    Windowed,
    Maximized,
    Fullscreen,
}

/// What the previous build handed over, taken piece by piece at startup.
static RECEIVED: LazyLock<Mutex<Option<Handoff>>> = LazyLock::new(Default::default);

fn dir() -> PathBuf {
    crate::store::data_dir().join("handoff")
}

// ---- Receiving -----------------------------------------------------------------------

/// Read the handoff the previous build left, if this process was started by a
/// restart in place. Call first thing in `main`, before any other thread
/// exists (it unsets an environment variable).
pub fn take_from_env() {
    let Some(path) = std::env::var_os(ENV) else { return };
    // SAFETY: called at the very start of main, before any other threads.
    unsafe { std::env::remove_var(ENV) };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    match serde_json::from_str::<Handoff>(&text) {
        Ok(mut handoff) if handoff.version == VERSION => {
            // First, so what this build logs goes after what the last one did.
            crate::log::import(std::mem::take(&mut handoff.log));
            ARRIVING.store(true, Ordering::Relaxed);
            curtain::adopt(handoff.curtain.take());
            log!(
                "[handoff] restarted in place: {} conversation(s), {} process(es)",
                handoff.threads.len(),
                handoff.processes.len()
            );
            *RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handoff);
        }
        _ => {
            log!("[handoff] couldn't read {}; ending the processes it lists", path.display());
            kill_listed(&text);
        }
    }
}

/// End every process a handoff we can't use mentions (any `"pid"` field), so
/// they don't linger with nobody reading their output.
fn kill_listed(text: &str) {
    fn walk(value: &serde_json::Value, pids: &mut Vec<i32>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    match (key.as_str(), value.as_i64()) {
                        ("pid", Some(pid)) if pid > 1 => pids.push(pid as i32),
                        _ => walk(value, pids),
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, pids)),
            _ => {}
        }
    }
    let mut pids = Vec::new();
    if let Ok(value) = serde_json::from_str(text) {
        walk(&value, &mut pids);
    }
    for pid in pids {
        // SAFETY: plain syscall; these are our own children.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

/// Whether this run is a restart in place.
pub fn restarted() -> bool {
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
}

fn take<T>(f: impl FnOnce(&mut Handoff) -> T) -> Option<T> {
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut().map(f)
}

/// The handed-over process of thread `id`, if any.
pub fn take_thread(id: &str) -> Option<ThreadHandoff> {
    take(|h| {
        let ix = h.threads.iter().position(|t| t.id == id)?;
        Some(h.threads.remove(ix))
    })
    .flatten()
}

/// Threads whose transcript didn't load: end their processes.
pub fn discard_unclaimed_threads() {
    let Some(threads) = take(|h| std::mem::take(&mut h.threads)) else { return };
    for thread in threads {
        log!("[handoff] no transcript for thread {}; ending its process", thread.id);
        // A plugin's session ends when the plugin is told it's done; nothing
        // here holds it.
        if let Some(session) = &thread.session {
            // SAFETY: plain syscall; it's our own child.
            unsafe { libc::kill(session.pid, libc::SIGTERM) };
        }
    }
}

pub fn take_processes() -> Vec<processes::ProcHandoff> {
    take(|h| std::mem::take(&mut h.processes)).unwrap_or_default()
}

/// Plugins' `save_state` and session store; call before plugins load.
pub fn restore_plugin_state() {
    if let Some((states, store, inputs, scrolls, focus)) = take(|h| {
        (
            std::mem::take(&mut h.plugin_states),
            std::mem::take(&mut h.session_store),
            std::mem::take(&mut h.inputs),
            std::mem::take(&mut h.scrolls),
            h.focus.take(),
        )
    }) {
        plugins::manager::set_handed_over_state(states);
        plugins::session_store::import(store);
        plugins::inputs::import(inputs);
        plugins::scrolls::import(scrolls);
        if let Some(focus) = focus {
            plugins::screen::import_focus(focus);
        }
    }
}

/// Where the window was, to open it there again.
pub struct RestoredWindow {
    pub bounds: WindowBounds,
    pub display: Option<DisplayId>,
    /// Bring the app to the front (it was frontmost before).
    pub active: bool,
}

pub fn window() -> Option<RestoredWindow> {
    let w = take(|h| h.window).flatten()?;
    let bounds = Bounds::new(point(px(w.x), px(w.y)), size(px(w.w), px(w.h)));
    Some(RestoredWindow {
        bounds: match w.kind {
            WindowKind::Windowed => WindowBounds::Windowed(bounds),
            WindowKind::Maximized => WindowBounds::Maximized(bounds),
            WindowKind::Fullscreen => WindowBounds::Fullscreen(bounds),
        },
        display: w.display.map(DisplayId::from),
        active: w.active,
    })
}

// ---- Restarting ----------------------------------------------------------------------

/// Restart in place on whatever binary is at the app's path now (e.g. a new
/// build). Returns once the restart is under way; `Err` if it can't start.
/// If it fails later, the app carries on as before.
pub fn restart(cx: &mut App) -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|err| format!("Can't find the app's binary: {err}"))?;
    if !exe.is_file() {
        return Err(format!("There's no binary at {} (is a build still running?).", exe.display()));
    }
    cx.spawn(async move |cx| {
        // Let a `hal restart` reply go out first.
        cx.background_executor().timer(Duration::from_millis(100)).await;
        cx.update(pause_all);
        let deadline = Instant::now() + QUIET_TIMEOUT;
        loop {
            if cx.update(all_quiet) {
                break;
            }
            if Instant::now() > deadline {
                log!("[handoff] output didn't settle in time; not restarting");
                cx.update(resume_all);
                return;
            }
            cx.background_executor().timer(Duration::from_millis(10)).await;
        }
        // Note where focus is before the restart screen takes it away.
        let focus = cx.update(|cx| {
            cx.windows()
                .first()
                .and_then(|w| {
                    w.update(cx, |_, window, cx| plugins::screen::export_focus(window, cx)).ok()
                })
                .flatten()
        });
        // Cover the window with a picture of itself, so nothing on screen
        // changes while the code is replaced. Failing that, put up the restart
        // screen and let it paint first.
        let raised = curtain::raise(cx).await;
        if raised.is_none() {
            cx.update(|cx| {
                LEAVING.store(true, Ordering::Relaxed);
                cx.refresh_windows();
            });
            cx.background_executor().timer(Duration::from_millis(60)).await;
        }
        cx.update(|cx| {
            let handed = raised.as_ref().and_then(curtain::Raised::hand_over);
            if let Err(err) = hand_over_and_exec(&exe, focus, handed, cx) {
                log!("[handoff] restart failed: {err}");
                if let Some(raised) = raised {
                    raised.lower();
                }
                LEAVING.store(false, Ordering::Relaxed);
                cx.refresh_windows();
                resume_all(cx);
            }
        });
    })
    .detach();
    Ok(())
}

fn threads(cx: &App) -> Vec<gpui::Entity<crate::thread::Thread>> {
    app_state::get(cx).read(cx).all_threads().cloned().collect()
}

fn pause_all(cx: &mut App) {
    for thread in threads(cx) {
        thread.read(cx).pause_for_handoff();
    }
    processes::global().pause_readers(true);
}

fn resume_all(cx: &mut App) {
    for thread in threads(cx) {
        thread.read(cx).resume_after_handoff();
    }
    processes::global().pause_readers(false);
}

fn all_quiet(cx: &mut App) -> bool {
    threads(cx).iter().all(|t| t.read(cx).is_quiet()) && processes::global().readers_parked()
}

/// Write the handoff and `exec` the new binary. Only returns on failure; then
/// nothing has been given up (descriptors are made close-on-exec again).
fn hand_over_and_exec(
    exe: &std::path::Path,
    focus: Option<plugins::screen::FocusHandoff>,
    curtain: Option<curtain::CurtainHandoff>,
    cx: &mut App,
) -> Result<(), String> {
    let dir = dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("Can't create {}: {err}", dir.display()))?;

    // Empty threads shown or active survive the restart (with their drafts).
    // Off screen too: another workspace's panes.
    let mut keep: Vec<String> = plugins::screen::shown_threads(cx);
    keep.extend(app_state::get(cx).read(cx).active_id(cx));
    app_state::get(cx)
        .update(cx, |state, cx| state.save_now(&keep, cx))
        .map_err(|err| format!("Couldn't save conversations: {err:#}"))?;
    plugins::recent::flush(cx);
    let threads: Vec<ThreadHandoff> =
        threads(cx).iter().filter_map(|t| t.read(cx).handoff()).collect();
    let processes = processes::global()
        .handoff(&dir)
        .map_err(|err| format!("Couldn't save process output: {err}"))?;
    let window = cx.windows().first().and_then(|w| {
        w.update(cx, |_, window, cx| {
            let display = window.display(cx).map(|d| u64::from(d.id()));
            let active = window.is_window_active();
            let (kind, b) = match window.window_bounds() {
                WindowBounds::Windowed(b) => (WindowKind::Windowed, b),
                WindowBounds::Maximized(b) => (WindowKind::Maximized, b),
                WindowBounds::Fullscreen(b) => (WindowKind::Fullscreen, b),
            };
            SavedWindow {
                kind,
                x: f32::from(b.origin.x),
                y: f32::from(b.origin.y),
                w: f32::from(b.size.width),
                h: f32::from(b.size.height),
                display,
                active,
            }
        })
        .ok()
    });
    let handoff = Handoff {
        version: VERSION,
        threads,
        processes,
        plugin_states: plugins::manager::collect_states(cx),
        session_store: plugins::session_store::export(),
        inputs: plugins::inputs::export(cx),
        focus,
        window,
        exec_at_ms: now_ms(),
        log: crate::log::export(),
        scrolls: plugins::scrolls::export(cx),
        curtain,
    };
    let path = dir.join("handoff.json");
    let json = serde_json::to_vec(&handoff).map_err(|err| err.to_string())?;
    std::fs::write(&path, json).map_err(|err| format!("Can't write {}: {err}", path.display()))?;

    log!(
        "[handoff] restarting in place: {} conversation(s), {} process(es), {} input(s) with text",
        handoff.threads.len(),
        handoff.processes.len(),
        handoff.inputs.len()
    );
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1)).env(ENV, &path);
    for hook in ONE_SHOT_HOOKS {
        command.env_remove(hook);
    }
    let err = command.exec();

    // Still here: the exec failed. Take the descriptors back.
    let _ = std::fs::remove_dir_all(&dir);
    for thread in handoff.threads.iter().filter_map(|t| t.session.as_ref()) {
        let fds = thread.fds;
        for fd in [fds.stdin, fds.stdout, fds.stderr] {
            crate::claude::session::set_cloexec(fd, true);
        }
    }
    for proc in &handoff.processes {
        for fd in [Some(proc.out_fd), Some(proc.in_fd), proc.master_fd].into_iter().flatten() {
            crate::claude::session::set_cloexec(fd, true);
        }
    }
    Err(format!("Couldn't start {}: {err}", exe.display()))
}
