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

pub use curtain::pill_shown as restart_pill_shown;

use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    os::{fd::RawFd, unix::process::CommandExt as _},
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
/// Upper bound on waiting for a CLI restart reply to flush before proceeding
/// anyway, so a stalled client can't block a restart forever.
const REPLY_FLUSH_TIMEOUT: Duration = Duration::from_millis(200);

/// Guards against two overlapping `restart` calls racing on the curtain and
/// handoff files.
static RESTARTING: AtomicBool = AtomicBool::new(false);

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
    // The frames test can restart in place itself: again after it, for ever.
    "HAL_FRAMES_TEST_AT",
    "HAL_STALL_AT",
];

#[derive(Default, Serialize, Deserialize)]
pub struct Handoff {
    version: u32,
    threads: Vec<ThreadHandoff>,
    processes: Vec<processes::ProcHandoff>,
    /// Plugins' `save_state`, by manifest id (the plugin serving it).
    plugin_states: HashMap<String, String>,
    /// And by plugin source, so a built-in and the user's copy of it each get
    /// their own. Older builds handed over only `plugin_states`.
    #[serde(default)]
    plugin_states_by_source: Option<HashMap<String, String>>,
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
    /// The thread on another computer the user was in (it isn't saved, so
    /// it lasts only across a restart in place). Older builds didn't hand
    /// it over.
    #[serde(default)]
    remote_active: Option<String>,
    /// This run's id ([`boot_id`]), kept across restarts in place. Older
    /// builds didn't hand it over.
    #[serde(default)]
    boot: Option<String>,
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
            // Nothing will take over what it handed over.
            close_inherited_on_exec();
            let ending: Vec<Ending> =
                listed_pids(&text).into_iter().filter_map(terminate).collect();
            // Reaped once the app runs (`discard_unclaimed`): a thread now
            // would race `main`'s changes to the environment.
            *ENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ending;
        }
    }
}

/// Every process a handoff mentions (any `"pid"` field), for one we can't
/// use: they'd linger with nobody reading their output.
fn listed_pids(text: &str) -> Vec<i32> {
    fn walk(value: &serde_json::Value, pids: &mut Vec<i32>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    let pid = value.as_i64().and_then(|p| i32::try_from(p).ok());
                    match (key.as_str(), pid) {
                        ("pid", Some(pid)) if pid > 1 => pids.push(pid),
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
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Make every descriptor this process inherited close-on-exec, for a handoff
/// we can't use: nothing will take them over, and processes the app starts
/// later mustn't inherit them.
fn close_inherited_on_exec() {
    let Ok(dir) = std::fs::read_dir("/dev/fd") else { return };
    let fds: Vec<RawFd> = dir
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > 2)
        .collect();
    for fd in fds {
        crate::processes::set_cloexec(fd, true);
    }
}

/// Handed-over processes being ended, to reap once the app runs (see
/// [`discard_unclaimed`]).
static ENDING: Mutex<Vec<Ending>> = Mutex::new(Vec::new());

/// How long a handed-over process we're ending gets to exit before `SIGKILL`.
const END_GRACE: Duration = Duration::from_secs(3);

/// A handed-over child of ours we've asked to end (see [`terminate`]).
#[derive(Clone, Copy, Debug)]
struct Ending {
    pid: i32,
    /// It led its own process group when asked: signal the group. Noted
    /// then, while it ran: once it's a zombie, `getpgid` may fail.
    group: bool,
}

impl Ending {
    /// Send `signal` to it (its group if it leads one). Only while it hasn't
    /// been reaped, so the pid is still its.
    fn signal(self, signal: libc::c_int) {
        if self.group {
            // SAFETY: plain syscall; the group is our unreaped child's.
            unsafe { libc::killpg(self.pid, signal) };
        } else {
            // SAFETY: plain syscall; the pid is our unreaped child's.
            unsafe { libc::kill(self.pid, signal) };
        }
    }
}

/// Ask `pid`, a handed-over process nothing will take over, to end
/// (`SIGTERM`, to its process group if it leads one). Only if it's a child of
/// ours still running: one already reaped may have passed its number on.
/// Then it needs reaping ([`reap_in_background`]).
fn terminate(pid: i32) -> Option<Ending> {
    if pid <= 1 || try_reap(pid) != Some(false) {
        return None;
    }
    // SAFETY: plain syscall, no pointers.
    let group = unsafe { libc::getpgid(pid) } == pid;
    let ending = Ending { pid, group };
    ending.signal(libc::SIGTERM);
    Some(ending)
}

/// Reap `pid` if it has exited, without blocking: `Some(true)` if it had
/// (it's reaped now), `Some(false)` if it's a child of ours still running,
/// `None` if it isn't a child of ours (any more).
fn try_reap(pid: i32) -> Option<bool> {
    let mut status = 0;
    // SAFETY: plain syscall; `status` is a valid out-pointer.
    match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
        0 => Some(false),
        -1 => None,
        _ => {
            crate::live::unregister(pid);
            Some(true)
        }
    }
}

/// Wait for `ending`, children we asked to end, off the main thread, so they
/// don't linger as zombies: `SIGKILL` for any still running after
/// [`END_GRACE`].
fn reap_in_background(ending: Vec<Ending>) {
    let reaper = move || {
        let deadline = Instant::now() + END_GRACE;
        let mut left = ending;
        loop {
            left.retain(|e| try_reap(e.pid) == Some(false));
            if left.is_empty() {
                return;
            }
            if Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        for e in &left {
            log!("[handoff] process {} didn't end; killing it", e.pid);
            e.signal(libc::SIGKILL);
        }
        for Ending { pid, .. } in left {
            let mut status = 0;
            // SAFETY: plain syscall; `status` is a valid out-pointer.
            while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            crate::live::unregister(pid);
        }
    };
    if let Err(err) = std::thread::Builder::new().name("handoff-reaper".into()).spawn(reaper) {
        log!("[handoff] couldn't wait for ended processes: {err}");
    }
}

/// This run's id: random, the same across restarts in place (handed over),
/// new when the app starts cold. Paired computers name it when they open a
/// terminal, so a retry after a cold start never opens a second one.
pub fn boot_id() -> &'static str {
    use std::fmt::Write as _;
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| {
        take(|h| h.boot.take()).flatten().unwrap_or_else(|| {
            let mut bytes = [0u8; 8];
            if getrandom::fill(&mut bytes).is_err() {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                let now = u64::try_from(now).unwrap_or(u64::MAX);
                bytes = (now ^ u64::from(std::process::id())).to_le_bytes();
            }
            bytes.iter().fold(String::new(), |mut hex, b| {
                // Writing to a String can't fail.
                write!(hex, "{b:02x}").ok();
                hex
            })
        })
    })
}

/// Whether this run is a restart in place.
pub fn restarted() -> bool {
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
}

fn take<T>(f: impl FnOnce(&mut Handoff) -> T) -> Option<T> {
    RECEIVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut().map(f)
}

pub fn has_thread(id: &str) -> bool {
    take(|h| h.threads.iter().any(|t| t.id == id)).unwrap_or(false)
}

/// The handed-over process of thread `id`, if any.
pub fn take_thread(id: &str) -> Option<ThreadHandoff> {
    take(|h| {
        let ix = h.threads.iter().position(|t| t.id == id)?;
        Some(h.threads.remove(ix))
    })
    .flatten()
}

/// End the handed-over processes nothing took over: those of threads whose
/// transcript didn't load, and everything a handoff we couldn't read listed.
/// Call once threads have loaded.
pub fn discard_unclaimed() {
    let mut ending =
        std::mem::take(&mut *ENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    for thread in take(|h| std::mem::take(&mut h.threads)).unwrap_or_default() {
        log!("[handoff] no transcript for thread {}; ending its process", thread.id);
        // A plugin's session ends when the plugin is told it's done; nothing
        // here holds it.
        let Some(session) = &thread.session else { continue };
        // Not closed: should one not have been open at the `exec`, its number
        // may be something else's now. Kept from processes started later.
        for fd in session.fds.all() {
            crate::processes::set_cloexec(fd, true);
        }
        ending.extend(terminate(session.pid));
    }
    if !ending.is_empty() {
        reap_in_background(ending);
    }
}

/// The thread on another computer the user was in before the restart.
pub fn take_remote_active() -> Option<String> {
    take(|h| h.remote_active.take()).flatten()
}

pub fn take_processes() -> Vec<processes::ProcHandoff> {
    take(|h| std::mem::take(&mut h.processes)).unwrap_or_default()
}

/// Plugins' `save_state` and session store; call before plugins load.
pub fn restore_plugin_state() {
    if let Some((states, store, inputs, scrolls, focus)) = take(|h| {
        (
            plugins::manager::HandedOverStates {
                by_source: h.plugin_states_by_source.take(),
                by_id: std::mem::take(&mut h.plugin_states),
            },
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

/// RAII reservation of an in-flight restart. Dropping it releases the flag if
/// the restart aborts or fails before `exec`.
struct RestartGuard<'a>(&'a AtomicBool);

impl Drop for RestartGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn reserve_restart(flag: &AtomicBool) -> Result<RestartGuard<'_>, String> {
    if flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err("A restart is already in progress.".to_owned());
    }
    Ok(RestartGuard(flag))
}

async fn wait_for_reply(
    ready: futures::channel::oneshot::Receiver<()>,
    timeout: impl std::future::Future<Output = ()>,
) {
    let timeout = std::pin::pin!(timeout);
    let _ = futures::future::select(ready, timeout).await;
}

/// Restart in place on whatever binary is at the app's path now (e.g. a new
/// build). Returns once the restart is under way; `Err` if it can't start.
/// If it fails later, the app carries on as before.
pub fn restart(cx: &mut App) -> Result<(), String> {
    restart_inner(None, cx)
}

/// Like [`restart`], but waits for `reply_flushed` (bounded by
/// [`REPLY_FLUSH_TIMEOUT`]) before settling and `exec`ing, so a CLI reply
/// reaches its socket without an unconditional sleep.
pub fn restart_after(
    reply_flushed: futures::channel::oneshot::Receiver<()>,
    cx: &mut App,
) -> Result<(), String> {
    restart_inner(Some(reply_flushed), cx)
}

fn restart_inner(
    reply_flushed: Option<futures::channel::oneshot::Receiver<()>>,
    cx: &mut App,
) -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|err| format!("Can't find the app's binary: {err}"))?;
    if !exe.is_file() {
        return Err(format!("There's no binary at {} (is a build still running?).", exe.display()));
    }
    let guard = reserve_restart(&RESTARTING)?;
    cx.spawn(async move |cx| {
        let _guard = guard;
        if let Some(ready) = reply_flushed {
            wait_for_reply(ready, cx.background_executor().timer(REPLY_FLUSH_TIMEOUT)).await;
        }
        let deadline = Instant::now() + QUIET_TIMEOUT;
        loop {
            if cx.update(settled) {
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
        let mut focus = cx.update(|cx| {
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
        // The app stayed live while that went up: a conversation may have
        // started, or a command been queued for a plugin. Settle again; the
        // last check and the `exec` are one step on the main thread, so
        // nothing can start in between.
        let deadline = Instant::now() + QUIET_TIMEOUT;
        let err = loop {
            let attempt = cx.update(|cx| {
                if !settled(cx) {
                    return None;
                }
                let handed = raised.as_ref().and_then(curtain::Raised::hand_over);
                let Err(err) = hand_over_and_exec(&exe, focus.take(), handed, cx);
                Some(format!("restart failed: {err}"))
            });
            if let Some(err) = attempt {
                break err;
            }
            if Instant::now() > deadline {
                break "output didn't settle in time; not restarting".to_owned();
            }
            cx.background_executor().timer(Duration::from_millis(10)).await;
        };
        log!("[handoff] {err}");
        cx.update(|cx| {
            if let Some(raised) = raised {
                raised.lower();
            }
            LEAVING.store(false, Ordering::Relaxed);
            cx.refresh_windows();
            resume_all(cx);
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

/// Pause what isn't paused yet (a conversation or process started since the
/// last call) and say whether everything is ready to hand over: every reader
/// parked, every event read handled, every line for a Claude CLI written out
/// whole by its stdin thread (`ClaudeSession::is_quiet`), and no command still
/// on its way to a provider plugin (only this build would deliver it). Lines
/// are only queued on the main thread, so a check in the same update as the
/// `exec` leaves none behind.
fn settled(cx: &mut App) -> bool {
    pause_all(cx);
    threads(cx).iter().all(|t| t.read(cx).is_quiet())
        && processes::global().readers_parked()
        && !crate::agent::plugins::commands_pending()
}

/// Descriptors made inheritable for the new build. Dropping this makes them
/// close-on-exec again: the restart didn't happen (a successful `exec`
/// doesn't return), and later children mustn't inherit them.
#[derive(Default)]
struct Inheritable(Vec<RawFd>);

impl Drop for Inheritable {
    fn drop(&mut self) {
        for &fd in &self.0 {
            crate::processes::set_cloexec(fd, true);
        }
    }
}

/// Write the handoff and `exec` the new binary. Only returns on failure; then
/// nothing has been given up (descriptors are made close-on-exec again).
fn hand_over_and_exec(
    exe: &std::path::Path,
    focus: Option<plugins::screen::FocusHandoff>,
    curtain: Option<curtain::CurtainHandoff>,
    cx: &mut App,
) -> Result<Infallible, String> {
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
    // From here on, returning early takes the descriptors back.
    let mut inheritable = Inheritable::default();
    inheritable
        .0
        .extend(threads.iter().filter_map(|t| t.session.as_ref()).flat_map(|s| s.fds.all()));
    let processes = processes::global()
        .handoff(&dir)
        .map_err(|err| format!("Couldn't save process output: {err}"))?;
    inheritable.0.extend(processes.iter().flat_map(processes::ProcHandoff::fds));
    let states = plugins::manager::collect_states(cx);
    // Exec skips the quit hooks: write storage that's queued, or that a failed
    // save (or `save-state` just now) left unsaved, as quitting would.
    plugins::registry::save_all_kv(cx);
    crate::remote::flush_on_exit(cx);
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
        plugin_states: states.by_id,
        plugin_states_by_source: states.by_source,
        session_store: plugins::session_store::export(),
        inputs: plugins::inputs::export(cx),
        focus,
        window,
        exec_at_ms: now_ms(),
        log: crate::log::export(),
        scrolls: plugins::scrolls::export(cx),
        curtain,
        remote_active: app_state::get(cx).read(cx).remote_active().map(str::to_owned),
        boot: Some(boot_id().to_owned()),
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

    // Still here: the exec failed. `inheritable` takes the descriptors back.
    let _ = std::fs::remove_dir_all(&dir);
    Err(format!("Couldn't start {}: {err}", exe.display()))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd as _;

    use super::*;

    fn cloexec(fd: RawFd) -> bool {
        // SAFETY: plain fcntl on a descriptor the test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0, "fd {fd} isn't open");
        flags & libc::FD_CLOEXEC != 0
    }

    #[test]
    fn an_unreadable_handoff_lists_its_processes() {
        let text = r#"{"version": 99, "threads": [{"session": {"pid": 41, "fds": {}}},
            {"plugin": {"pid": 0}}], "processes": [{"pid": 42}, {"pid": 41}, {"pid": 1}],
            "other": {"pid": 99999999999}}"#;
        assert_eq!(listed_pids(text), vec![41, 42]);
        assert!(listed_pids("not json").is_empty());
    }

    #[test]
    fn older_handoffs_have_plugin_state_by_id_only() {
        let old = r#"{"version": 1, "threads": [], "processes": [],
            "plugin_states": {"hal.sidebar": "{}"}, "session_store": {}, "window": null}"#;
        let handoff: Handoff = serde_json::from_str(old).unwrap();
        assert!(handoff.plugin_states_by_source.is_none());
        assert_eq!(handoff.plugin_states.len(), 1);
    }

    #[test]
    fn a_failed_handoff_takes_descriptors_back() {
        let (read, write) = std::io::pipe().unwrap();
        let fds = [read.as_raw_fd(), write.as_raw_fd()];
        {
            let mut inheritable = Inheritable::default();
            for fd in fds {
                crate::processes::set_cloexec(fd, false);
                inheritable.0.push(fd);
            }
            assert!(fds.iter().all(|&fd| !cloexec(fd)));
        }
        assert!(fds.iter().all(|&fd| cloexec(fd)));
    }

    #[test]
    fn ending_a_process_reaps_it() {
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        drop(child);
        let ending = terminate(pid).expect("our running child");
        assert!(!ending.group, "it's in the test's process group");
        // Ends on SIGTERM; reaped without blocking.
        let deadline = Instant::now() + Duration::from_secs(10);
        while try_reap(pid) != Some(true) {
            assert!(Instant::now() < deadline, "not reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(try_reap(pid), None, "not ours any more");
        assert!(terminate(pid).is_none(), "a reaped pid isn't signalled again");
        // Our parent isn't our child.
        assert!(terminate(i32::try_from(std::os::unix::process::parent_id()).unwrap()).is_none());
    }

    #[test]
    fn the_reaper_kills_a_group_that_ignores_sigterm() {
        use std::{io::BufRead as _, os::unix::process::CommandExt as _};
        // A group leader and a member, both ignoring SIGTERM (as a plugin's
        // process and what it started).
        let mut child = std::process::Command::new("sh")
            .args(["-c", "trap '' TERM; sleep 30 & echo $!; exec sleep 30"])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let member: i32 = line.trim().parse().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        drop(child);
        std::thread::sleep(Duration::from_millis(100));
        let ending = terminate(pid).expect("our running child");
        assert!(ending.group);
        reap_in_background(vec![ending]);
        let deadline = Instant::now() + END_GRACE + Duration::from_secs(10);
        // Reaped by the reaper: no longer our child.
        while try_reap(pid).is_some() {
            assert!(Instant::now() < deadline, "not killed");
            std::thread::sleep(Duration::from_millis(50));
        }
        // The member got the group's SIGKILL too (and launchd reaps it).
        // SAFETY: signal 0 only checks the pid exists.
        while unsafe { libc::kill(member, 0) } == 0 {
            assert!(Instant::now() < deadline, "the group's member survived");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn overlapping_restart_is_rejected_until_released() {
        let flag = AtomicBool::new(false);
        let guard = reserve_restart(&flag).expect("first reservation succeeds");
        assert!(flag.load(Ordering::Acquire));
        assert!(reserve_restart(&flag).is_err(), "second overlapping reservation is rejected");
        drop(guard);
        assert!(!flag.load(Ordering::Acquire));
        let _again = reserve_restart(&flag).expect("reservation succeeds after release");
    }

    fn sleep_future(duration: Duration) -> impl std::future::Future<Output = ()> {
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(duration);
            tx.send(()).ok();
        });
        async move {
            rx.await.ok();
        }
    }

    #[test]
    fn wait_for_reply_proceeds_immediately_when_signaled() {
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            tx.send(()).ok();
        });
        let started = Instant::now();
        futures::executor::block_on(wait_for_reply(rx, sleep_future(Duration::from_millis(500))));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "should not wait for fallback timeout (took {:?})",
            started.elapsed()
        );
    }

    #[test]
    fn wait_for_reply_proceeds_on_sender_drop() {
        let (tx, rx) = futures::channel::oneshot::channel();
        drop(tx);
        let started = Instant::now();
        futures::executor::block_on(wait_for_reply(rx, sleep_future(Duration::from_millis(500))));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "should wake immediately on disconnect (took {:?})",
            started.elapsed()
        );
    }

    #[test]
    fn wait_for_reply_times_out_when_stalled() {
        let (_tx, rx) = futures::channel::oneshot::channel();
        let started = Instant::now();
        futures::executor::block_on(wait_for_reply(rx, sleep_future(Duration::from_millis(25))));
        assert!(started.elapsed() >= Duration::from_millis(20));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "should finish promptly after short timeout (took {:?})",
            started.elapsed()
        );
    }
}
