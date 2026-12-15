//! Restarting in place: replace the app's code (a new build) without stopping
//! what it's running.
//!
//! Conversations are agent processes their provider plugins run, and plugin
//! terminals are processes on PTYs. Quitting would end those processes.
//! Instead the app `exec`s its new binary in the same process: the
//! pid stays the same, so the processes remain its children, and their
//! descriptors stay open across the `exec` (close-on-exec cleared). What only
//! lived in memory goes through a handoff file:
//!
//! - each thread's provider session and mid-turn state (streaming items, a
//!   running turn's timer);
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
//! On macOS, the restarted window opens hidden (`show: false`), pre-builds its
//! first live scene once plugins are ready (or after a short safety timeout),
//! and reveals once presented at its saved Z-order without stealing focus.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    path::PathBuf,
    rc::Rc,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{App, Bounds, DisplayId, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

use crate::{
    app_state, plugins,
    processes::{
        self,
        sys::{self, OwnedFd, RawFd},
    },
    thread::ThreadHandoff,
};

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
/// Upper bound on keeping a restarted window hidden while waiting for plugins
/// to become ready (e.g. if a stale built-in is compiling).
const REVEAL_TIMEOUT: Duration = Duration::from_millis(1500);
/// Fallback bound for calling `miniaturize(None)` if an ordered-back window is
/// occluded and AppKit withholds its next display-link tick.
#[cfg(target_os = "macos")]
const MINIMIZE_FALLBACK: Duration = Duration::from_millis(100);

/// Guards against two overlapping `restart` calls racing on the handoff files.
static RESTARTING: AtomicBool = AtomicBool::new(false);

/// Startup test hooks that would repeat something already done (send a
/// message, press keys, restart…); a restart drops them. Timed hooks that only
/// observe or answer (`HAL_SCREENSHOTS`, `HAL_EXIT_AFTER`, `HAL_APPROVE_AT`…)
/// start over, counted from the restart. See `crate::dev`.
pub(crate) const ONE_SHOT_HOOKS: &[&str] = &[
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
    /// Legacy `hal-curtain` helper from an older build, dismissed on reveal so
    /// upgrading doesn't leave the curtain up for its timeout.
    #[serde(default, skip_serializing)]
    curtain: Option<LegacyCurtain>,
    /// The thread on another computer the user was in (it isn't saved, so
    /// it lasts only across a restart in place). Older builds didn't hand
    /// it over.
    #[serde(default)]
    remote_active: Option<String>,
    /// This run's id ([`boot_id`]), kept across restarts in place. Older
    /// builds didn't hand it over.
    #[serde(default)]
    boot: Option<String>,
    /// Files' unsaved text. Older builds didn't hand it over.
    #[serde(default)]
    drafts: Vec<crate::textfiles::drafts::DraftHandoff>,
}

/// Transition compatibility for an upgrade restart from an older build that
/// still spawned `hal-curtain`: closing `fd` lets it exit, and we reap `pid`
/// in the background so it doesn't linger as a zombie.
#[derive(Clone, Copy, Debug, Deserialize)]
#[cfg_attr(windows, expect(dead_code, reason = "no curtain was ever handed over on Windows"))]
struct LegacyCurtain {
    pid: i32,
    fd: RawFd,
}

struct AdoptedLegacyCurtain {
    pid: i32,
    fd: OwnedFd,
}

#[cfg(not(test))]
static LEGACY_CURTAIN: Mutex<Option<AdoptedLegacyCurtain>> = Mutex::new(None);

/// The adopted curtain.
#[cfg(not(test))]
fn legacy_curtain<R>(f: impl FnOnce(&mut Option<AdoptedLegacyCurtain>) -> R) -> R {
    f(&mut LEGACY_CURTAIN.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Tests keep one curtain per thread: every test that draws a root window
/// dismisses it (`drew_window`), and would close another test's.
#[cfg(test)]
fn legacy_curtain<R>(f: impl FnOnce(&mut Option<AdoptedLegacyCurtain>) -> R) -> R {
    thread_local! {
        static LEGACY_CURTAIN: std::cell::RefCell<Option<AdoptedLegacyCurtain>> =
            const { std::cell::RefCell::new(None) };
    }
    LEGACY_CURTAIN.with_borrow_mut(f)
}

#[cfg(windows)]
fn adopt_legacy_curtain(_curtain: Option<LegacyCurtain>) {}

#[cfg(unix)]
fn adopt_legacy_curtain(curtain: Option<LegacyCurtain>) {
    use std::os::fd::FromRawFd as _;
    let Some(curtain) = curtain else {
        return;
    };
    // SAFETY: `F_GETFD` is a read-only syscall that checks whether `curtain.fd`
    // refers to an open file descriptor without taking ownership.
    if curtain.fd <= 2 || unsafe { libc::fcntl(curtain.fd, libc::F_GETFD) } < 0 {
        return;
    }
    crate::processes::set_cloexec(curtain.fd, true);
    // SAFETY: the previous build cleared `FD_CLOEXEC` on this pipe write end so
    // it survived `exec`, we just verified it is open, and `take_from_env` hands
    // it to `LEGACY_CURTAIN` once so nothing else owns or closes it.
    let fd = unsafe { OwnedFd::from_raw_fd(curtain.fd) };
    legacy_curtain(|slot| *slot = Some(AdoptedLegacyCurtain { pid: curtain.pid, fd }));
}

/// Dismiss a `hal-curtain` helper handed over by an older build, if any.
pub fn dismiss_legacy_curtain() {
    let Some(curtain) = legacy_curtain(Option::take) else {
        return;
    };
    drop(curtain.fd);
    if curtain.pid > 1 {
        let pid = curtain.pid;
        if let Err(err) =
            std::thread::Builder::new().name("legacy-curtain-wait".into()).spawn(move || {
                // Our child from before the `exec`.
                sys::wait(pid);
            })
        {
            log!("[handoff] couldn't wait for legacy curtain: {err}");
        }
    }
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
    /// The window was minimized to the Dock.
    #[serde(default)]
    minimized: bool,
    /// The app was hidden (⌘H).
    #[serde(default)]
    hidden: bool,
    /// The normal-layer window immediately above ours when restarting in the
    /// background, so the new window can open right below it.
    #[serde(default)]
    above_window: Option<u32>,
    /// Background Z-order lookup succeeded and found no normal-layer window
    /// above ours (e.g. desktop or a menu-bar app was active).
    #[serde(default)]
    topmost: bool,
}

fn yes() -> bool {
    true
}

/// Set when this process arrived from a restart in place; cleared once plugins
/// are ready and the first live frame draws.
static ARRIVING: AtomicBool = AtomicBool::new(false);

/// The window has drawn a real frame (not the restart screen): dismiss any
/// legacy curtain from an older build.
pub fn drew_window() {
    dismiss_legacy_curtain();
}

/// Whether to show the restart screen. `ready`: plugins have loaded. Once the
/// new build is ready the screen goes (and the gap is logged).
pub fn restart_screen(ready: bool) -> bool {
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
            adopt_legacy_curtain(handoff.curtain.take());
            let ending = end_native_sessions(&mut handoff);
            ENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(ending);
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

/// A native Claude Code session (`claude -p` on pipes), as older builds
/// handed it over (`ThreadHandoff`'s `session`). Only read, to end it.
#[derive(Debug, Deserialize)]
pub struct LegacySession {
    pid: i32,
    fds: LegacyFds,
}

#[derive(Debug, Deserialize)]
struct LegacyFds {
    stdin: RawFd,
    stdout: RawFd,
    stderr: RawFd,
}

/// End the native Claude Code sessions an older build handed over: this build
/// runs Claude only through its plugin. Their threads leave the handoff, so
/// they load as after a quit: a running turn shows as interrupted, and the
/// next message resumes the session through the plugin. Plugin sessions in
/// the same handoff stay. The processes are reaped in [`discard_unclaimed`].
fn end_native_sessions(handoff: &mut Handoff) -> Vec<Ending> {
    let mut ending = Vec::new();
    handoff.threads.retain_mut(|thread| {
        let Some(session) = thread.native.take() else { return true };
        log!("[handoff] thread {} ran Claude Code natively; ending its process", thread.id);
        // Not closed: should one not have been open at the `exec`, its number
        // may be something else's now. Kept from processes started later.
        for fd in [session.fds.stdin, session.fds.stdout, session.fds.stderr] {
            crate::processes::set_cloexec(fd, true);
        }
        ending.extend(terminate(session.pid));
        false
    });
    ending
}

/// The thread ids a handoff file's text keeps once native sessions are ended.
#[cfg(test)]
pub(crate) fn threads_after_native_pass(text: &str) -> Vec<String> {
    let mut handoff: Handoff = serde_json::from_str(text).unwrap_or_default();
    let ending = end_native_sessions(&mut handoff);
    assert!(ending.is_empty(), "no native session to end");
    handoff.threads.into_iter().map(|t| t.id).collect()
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
    fn signal(self, signal: i32) {
        let _ = sys::kill(self.pid, signal, self.group);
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
    #[cfg(unix)]
    // SAFETY: plain syscall, no pointers.
    let group = unsafe { libc::getpgid(pid) } == pid;
    #[cfg(windows)]
    let group = false;
    let ending = Ending { pid, group };
    ending.signal(sys::SIGTERM);
    Some(ending)
}

/// Reap `pid` if it has exited, without blocking: `Some(true)` if it had
/// (it's reaped now), `Some(false)` if it's a child of ours still running,
/// `None` if it isn't a child of ours (any more).
fn try_reap(pid: i32) -> Option<bool> {
    let reaped = sys::try_wait(pid);
    if reaped == Some(true) {
        crate::live::unregister(pid);
    }
    reaped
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
            e.signal(sys::SIGKILL);
        }
        for Ending { pid, .. } in left {
            sys::wait(pid);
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

/// The binary this process started from, noted at launch (`main` reads it
/// first). Restarting runs whatever is at that path now. On Linux
/// `current_exe` reads `/proc/self/exe`, which follows the file when an
/// update moves the install aside, so it's asked before anything is moved.
static LAUNCHED_FROM: LazyLock<Result<PathBuf, String>> = LazyLock::new(|| {
    std::env::current_exe().map_err(|err| format!("Can't find the app's binary: {err}"))
});

pub fn launched_from() -> Result<PathBuf, String> {
    LAUNCHED_FROM.clone()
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

/// End the handed-over processes nothing took over: native Claude Code
/// sessions, everything a handoff we couldn't read listed, and log the
/// threads whose transcript didn't load. Call once threads have loaded.
pub fn discard_unclaimed() {
    let ending =
        std::mem::take(&mut *ENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    for thread in take(|h| std::mem::take(&mut h.threads)).unwrap_or_default() {
        // A plugin's session ends when the plugin is told it's done; nothing
        // here holds it.
        log!("[handoff] no transcript for thread {}; dropping its session", thread.id);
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
    if let Some((states, store, inputs, scrolls, focus, drafts)) = take(|h| {
        (
            plugins::manager::HandedOverStates {
                by_source: h.plugin_states_by_source.take(),
                by_id: std::mem::take(&mut h.plugin_states),
            },
            std::mem::take(&mut h.session_store),
            std::mem::take(&mut h.inputs),
            std::mem::take(&mut h.scrolls),
            h.focus.take(),
            std::mem::take(&mut h.drafts),
        )
    }) {
        crate::textfiles::drafts::import(drafts);
        plugins::manager::set_handed_over_state(states);
        plugins::session_store::import(store);
        plugins::inputs::import(inputs);
        plugins::scrolls::import(scrolls);
        if let Some(focus) = focus {
            plugins::screen::import_focus(focus);
        }
    }
}

/// How a restarted macOS window should be ordered when it reveals.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestorePlacement {
    Hidden { minimized: bool },
    Minimized { active: bool },
    Front,
    Below(u32),
    Topmost,
    Back,
}

/// Where the window was, to open it there again.
#[derive(Clone, Copy)]
pub struct RestoredWindow {
    pub bounds: WindowBounds,
    pub display: Option<DisplayId>,
    /// Bring the app to the front (it was frontmost before).
    pub active: bool,
    #[cfg(target_os = "macos")]
    placement: RestorePlacement,
}

pub fn window() -> Option<RestoredWindow> {
    let w = take(|h| h.window).flatten()?;
    let bounds = Bounds::new(point(px(w.x), px(w.y)), size(px(w.w), px(w.h)));
    let background = crate::dev::background();
    let active = if background { false } else { w.active };
    #[cfg(target_os = "macos")]
    let placement = if background {
        RestorePlacement::Back
    } else if w.hidden {
        RestorePlacement::Hidden { minimized: w.minimized }
    } else if w.minimized {
        RestorePlacement::Minimized { active }
    } else if active {
        RestorePlacement::Front
    } else if let Some(above_id) = w.above_window {
        RestorePlacement::Below(above_id)
    } else if w.topmost {
        RestorePlacement::Topmost
    } else {
        RestorePlacement::Back
    };
    Some(RestoredWindow {
        bounds: match w.kind {
            WindowKind::Windowed => WindowBounds::Windowed(bounds),
            WindowKind::Maximized => WindowBounds::Maximized(bounds),
            WindowKind::Fullscreen => WindowBounds::Fullscreen(bounds),
        },
        display: w.display.map(DisplayId::from),
        active,
        #[cfg(target_os = "macos")]
        placement,
    })
}

/// Keep a restarted window hidden until plugins are ready (or
/// [`REVEAL_TIMEOUT`] elapses), then pre-build its first live scene and
/// reveal once presented at its saved Z-order.
pub fn arm_reveal(window: gpui::AnyWindowHandle, restored: RestoredWindow, cx: &mut App) {
    if cx.global::<plugins::registry::PluginRegistry>().ready {
        cx.defer(move |cx| reveal_window(window, restored, cx));
        return;
    }

    let revealed = Rc::new(Cell::new(false));
    let subscription: Rc<RefCell<Option<gpui::Subscription>>> = Rc::new(RefCell::new(None));

    let obs_revealed = Rc::clone(&revealed);
    let obs_sub = Rc::clone(&subscription);
    let sub = cx.observe_global::<plugins::registry::PluginRegistry>(move |cx| {
        if cx.global::<plugins::registry::PluginRegistry>().ready && !obs_revealed.replace(true) {
            let obs_sub = Rc::clone(&obs_sub);
            cx.defer(move |cx| {
                obs_sub.borrow_mut().take();
                reveal_window(window, restored, cx);
            });
        }
    });
    *subscription.borrow_mut() = Some(sub);

    let timeout_revealed = Rc::clone(&revealed);
    let timeout_sub = Rc::clone(&subscription);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(REVEAL_TIMEOUT).await;
        cx.update(|cx| {
            if !timeout_revealed.replace(true) {
                timeout_sub.borrow_mut().take();
                reveal_window(window, restored, cx);
            }
        });
    })
    .detach();
}

fn reveal_window(window: gpui::AnyWindowHandle, restored: RestoredWindow, cx: &mut App) {
    plugins::root::catch_up(window, cx);
    if window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).is_err() {
        dismiss_legacy_curtain();
        return;
    }
    order_restored_window(window, restored, cx);
    dismiss_legacy_curtain();
    mark("window shown");
}

#[cfg(target_os = "macos")]
fn schedule_miniaturize(window: gpui::AnyWindowHandle, cx: &mut App) {
    let done = Rc::new(Cell::new(false));
    let frame_done = Rc::clone(&done);
    drop(window.update(cx, |_, window, _| {
        window.on_next_frame(move |window, _| {
            if !frame_done.replace(true)
                && let Some(ns_window) =
                    crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
            {
                ns_window.miniaturize(None);
            }
        });
    }));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(MINIMIZE_FALLBACK).await;
        cx.update(|cx| {
            if !done.replace(true) {
                drop(window.update(cx, |_, window, _| {
                    if let Some(ns_window) =
                        crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
                    {
                        ns_window.miniaturize(None);
                    }
                }));
            }
        });
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn order_restored_window(window: gpui::AnyWindowHandle, restored: RestoredWindow, cx: &mut App) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSWindowOrderingMode};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let ns_window = window
        .update(cx, |_, window, _| {
            crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
        })
        .ok()
        .flatten();
    let Some(ns_window) = ns_window else {
        return;
    };
    match restored.placement {
        RestorePlacement::Hidden { minimized } => {
            // Order back at alpha 0 before hiding so the window never flashes
            // and `orderBack` doesn't unhide the app afterward.
            ns_window.setAlphaValue(0.0);
            ns_window.orderBack(None);
            if minimized {
                ns_window.miniaturize(None);
            }
            NSApplication::sharedApplication(mtm).hide(None);
            ns_window.setAlphaValue(1.0);
        }
        RestorePlacement::Minimized { active } => {
            ns_window.orderBack(None);
            if active {
                cx.activate(true);
            }
            schedule_miniaturize(window, cx);
        }
        RestorePlacement::Front => {
            ns_window.makeKeyAndOrderFront(None);
            cx.activate(true);
        }
        RestorePlacement::Below(above_id) => {
            if window_is_on_screen(above_id)
                && let Ok(above_id) = isize::try_from(above_id)
            {
                ns_window.orderWindow_relativeTo(NSWindowOrderingMode::Below, above_id);
            } else {
                ns_window.orderBack(None);
            }
        }
        RestorePlacement::Topmost => {
            ns_window.orderFrontRegardless();
        }
        RestorePlacement::Back => {
            ns_window.orderBack(None);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn order_restored_window(_window: gpui::AnyWindowHandle, restored: RestoredWindow, cx: &mut App) {
    if restored.active {
        cx.activate(true);
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowAbove {
    /// Another app's normal-layer window sits immediately above ours.
    Below(u32),
    /// Lookup succeeded and no normal-layer window from another app sits above ours.
    Topmost,
}

/// Classify our Z-order from `CGWindowListCopyWindowInfo` entries
/// `(window_id, layer, owner_pid)` in front-to-back order.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn pick_window_above(entries: &[(u32, i64, i32)], own_pid: i32) -> WindowAbove {
    match entries
        .iter()
        .rev()
        .find(|&&(_, layer, owner_pid)| layer == 0 && owner_pid != own_pid)
        .map(|&(id, _, _)| id)
    {
        Some(id) => WindowAbove::Below(id),
        None => WindowAbove::Topmost,
    }
}

#[cfg(target_os = "macos")]
fn cf_dict_i64(
    dict: &objc2_core_foundation::CFDictionary<
        objc2_core_foundation::CFString,
        objc2_core_foundation::CFType,
    >,
    key: &objc2_core_foundation::CFString,
) -> Option<i64> {
    use objc2_core_foundation::CFNumber;

    dict.get(key)?.downcast::<CFNumber>().ok()?.as_i64()
}

#[cfg(target_os = "macos")]
fn window_above(our_window_id: u32) -> Option<WindowAbove> {
    use objc2_core_foundation::{CFDictionary, CFString, CFType};
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowLayer, kCGWindowNumber,
        kCGWindowOwnerPID,
    };

    let options =
        CGWindowListOption::OptionOnScreenAboveWindow | CGWindowListOption::ExcludeDesktopElements;
    let list = CGWindowListCopyWindowInfo(options, our_window_id)?;
    // SAFETY: `CGWindowListCopyWindowInfo` is documented by Apple to return a
    // `CFArray` of `CFDictionary<CFString, CFType>` window-info entries.
    let list = unsafe { list.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    let mut entries = Vec::with_capacity(list.len());
    // SAFETY: CoreGraphics window-info key constants are immutable static
    // `CFString`s valid for the lifetime of the process.
    let (key_number, key_layer, key_owner_pid) =
        unsafe { (kCGWindowNumber, kCGWindowLayer, kCGWindowOwnerPID) };
    for dict in list {
        let Some(id) = cf_dict_i64(&dict, key_number).and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };
        let Some(layer) = cf_dict_i64(&dict, key_layer) else {
            continue;
        };
        let Some(owner_pid) = cf_dict_i64(&dict, key_owner_pid).and_then(|n| i32::try_from(n).ok())
        else {
            continue;
        };
        entries.push((id, layer, owner_pid));
    }
    let own_pid = i32::try_from(std::process::id()).unwrap_or(0);
    Some(pick_window_above(&entries, own_pid))
}

#[cfg(target_os = "macos")]
fn window_is_on_screen(window_id: u32) -> bool {
    use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};

    let options =
        CGWindowListOption::OptionIncludingWindow | CGWindowListOption::OptionOnScreenOnly;
    CGWindowListCopyWindowInfo(options, window_id).is_some_and(|list| list.count() > 0)
}

fn capture_window(window: &gpui::Window, cx: &App) -> SavedWindow {
    let display = window.display(cx).map(|d| u64::from(d.id()));
    let (kind, b) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (WindowKind::Windowed, b),
        WindowBounds::Maximized(b) => (WindowKind::Maximized, b),
        WindowBounds::Fullscreen(b) => (WindowKind::Fullscreen, b),
    };
    #[cfg(target_os = "macos")]
    let (active, minimized, hidden, above_window, topmost) = {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;

        let app = MainThreadMarker::new().map(NSApplication::sharedApplication);
        let active = app.as_ref().map_or_else(|| window.is_window_active(), |a| a.isActive());
        let hidden = app.as_ref().is_some_and(|a| a.isHidden());
        let ns_window = crate::ui::backdrop::container(window).and_then(|(_, view)| view.window());
        let minimized = ns_window.as_ref().is_some_and(|w| w.isMiniaturized());
        let fullscreen = matches!(kind, WindowKind::Fullscreen);
        let (above_window, topmost) = if !active && !minimized && !hidden && !fullscreen {
            match ns_window
                .as_ref()
                .and_then(|w| u32::try_from(w.windowNumber()).ok())
                .filter(|&id| id > 0)
                .and_then(window_above)
            {
                Some(WindowAbove::Below(id)) => (Some(id), false),
                Some(WindowAbove::Topmost) => (None, true),
                None => (None, false),
            }
        } else {
            (None, false)
        };
        (active, minimized, hidden, above_window, topmost)
    };
    #[cfg(not(target_os = "macos"))]
    let (active, minimized, hidden, above_window, topmost) =
        (window.is_window_active(), false, false, None, false);

    SavedWindow {
        kind,
        x: f32::from(b.origin.x),
        y: f32::from(b.origin.y),
        w: f32::from(b.size.width),
        h: f32::from(b.size.height),
        display,
        active,
        minimized,
        hidden,
        above_window,
        topmost,
    }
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
///
/// On Windows it quits and starts the app again instead (`relaunch`), which
/// ends turns and terminals: it refuses while there are any.
pub fn restart(cx: &mut App) -> Result<(), String> {
    restart_inner(None, false, cx)
}

/// Like [`restart`], but waits for `reply_flushed` (bounded by
/// [`REPLY_FLUSH_TIMEOUT`]) before settling and `exec`ing, so a CLI reply
/// reaches its socket without an unconditional sleep. `force`: on Windows,
/// restart even though that ends running turns and open terminals.
pub fn restart_after(
    reply_flushed: futures::channel::oneshot::Receiver<()>,
    force: bool,
    cx: &mut App,
) -> Result<(), String> {
    restart_inner(Some(reply_flushed), force, cx)
}

#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        blocking_io_on_foreground,
        reason = "one check that the new binary exists, on a restart the user asked for"
    )
)]
fn restart_inner(
    reply_flushed: Option<futures::channel::oneshot::Receiver<()>>,
    force: bool,
    cx: &mut App,
) -> Result<(), String> {
    // No `exec` on Windows: quit and start again (which waits long enough
    // for a reply). Written so the code below still compiles there.
    #[cfg(windows)]
    let elsewhere = Some(crate::relaunch::restart(force, cx));
    #[cfg(not(windows))]
    let elsewhere: Option<Result<(), String>> = {
        let _ = force;
        None
    };
    if let Some(result) = elsewhere {
        return result;
    }
    let exe = launched_from()?;
    if !exe.is_file() {
        return Err(format!("There's no binary at {} (is a build still running?).", exe.display()));
    }
    let guard = reserve_restart(&RESTARTING)?;
    cx.spawn(async move |cx| {
        let _guard = guard;
        if let Some(ready) = reply_flushed {
            wait_for_reply(ready, cx.background_executor().timer(REPLY_FLUSH_TIMEOUT)).await;
        }
        // Settle all readers and pending commands; the final `settled()` check
        // and `hand_over_and_exec` run in the same main-thread `cx.update`, so
        // nothing can start in between.
        let deadline = Instant::now() + QUIET_TIMEOUT;
        let err = loop {
            let attempt = cx.update(|cx| {
                if !settled(cx) {
                    return None;
                }
                let focus = cx
                    .windows()
                    .first()
                    .and_then(|w| {
                        w.update(cx, |_, window, cx| plugins::screen::export_focus(window, cx)).ok()
                    })
                    .flatten();
                let Err(err) = hand_over_and_exec(&exe, focus, cx);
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
        cx.update(resume_all);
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
/// parked, every event read handled, and no command still on its way to a
/// provider plugin (only this build would deliver it).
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
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        blocking_io_on_foreground,
        reason = "restart in place: the handoff is written and the new build exec'd from the main thread, which stops here"
    )
)]
fn hand_over_and_exec(
    exe: &std::path::Path,
    focus: Option<plugins::screen::FocusHandoff>,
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
    let processes = processes::global()
        .handoff(&dir)
        .map_err(|err| format!("Couldn't save process output: {err}"))?;
    inheritable.0.extend(processes.iter().flat_map(processes::ProcHandoff::fds));
    let states = plugins::manager::collect_states(cx);
    // Exec skips the quit hooks: write storage that's queued, or that a failed
    // save (or `save-state` just now) left unsaved, as quitting would.
    plugins::registry::save_all_kv(cx);
    crate::remote::flush_on_exit(cx);
    let window = cx
        .windows()
        .first()
        .and_then(|w| w.update(cx, |_, window, cx| capture_window(window, cx)).ok());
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
        curtain: None,
        remote_active: app_state::get(cx).read(cx).remote_active().map(str::to_owned),
        boot: Some(boot_id().to_owned()),
        drafts: crate::textfiles::drafts::export(cx),
    };
    let path = dir.join("handoff.json");
    let json = serde_json::to_vec(&handoff).map_err(|err| err.to_string())?;
    std::fs::write(&path, json).map_err(|err| format!("Can't write {}: {err}", path.display()))?;

    log!(
        "[handoff] restarting in place: {} conversation(s), {} process(es), {} input(s) with text, {} unsaved file(s)",
        handoff.threads.len(),
        handoff.processes.len(),
        handoff.inputs.len(),
        handoff.drafts.len()
    );
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1)).env(ENV, &path);
    for hook in ONE_SHOT_HOOKS {
        command.env_remove(hook);
    }
    #[cfg(unix)]
    let err = std::os::unix::process::CommandExt::exec(&mut command);
    #[cfg(windows)]
    let err = sys::unsupported();

    // Still here: the exec failed. `inheritable` takes the descriptors back.
    let _ = std::fs::remove_dir_all(&dir);
    Err(format!("Couldn't start {}: {err}", exe.display()))
}

#[cfg(all(test, unix))]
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

    /// A thread entry as a handoff holds it, plus `extra`.
    fn thread_entry(id: &str, extra: &serde_json::Value) -> serde_json::Value {
        let mut entry = serde_json::json!({"id": id, "running_for_ms": null,
            "process_cost": 0.0, "stderr_tail": [], "current_message": "", "block_items": [],
            "streamed": [], "partial_inputs": [], "resolved_model": null,
            "mode_before_plan": null});
        for (key, value) in extra.as_object().into_iter().flatten() {
            entry[key] = value.clone();
        }
        entry
    }

    fn native(pid: u32, fds: [RawFd; 3]) -> serde_json::Value {
        serde_json::json!({"session": {"pid": pid, "partial": "", "next_request": 4,
            "fds": {"stdin": fds[0], "stdout": fds[1], "stderr": fds[2]}}})
    }

    fn handoff_text(threads: &[serde_json::Value]) -> String {
        serde_json::json!({"version": VERSION, "threads": threads, "processes": [],
            "plugin_states": {}, "session_store": {}, "window": null})
        .to_string()
    }

    /// Wait for `pid`, a child asked to end, to exit.
    fn reaped(pid: i32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if try_reap(pid) == Some(true) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    #[expect(clippy::zombie_processes, reason = "`reaped` waits for it")]
    fn a_native_session_is_ended_and_its_thread_loads_as_after_a_quit() {
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (read, write) = std::io::pipe().unwrap();
        let (err_read, _err_write) = std::io::pipe().unwrap();
        let fds = [write.as_raw_fd(), read.as_raw_fd(), err_read.as_raw_fd()];
        for fd in fds {
            crate::processes::set_cloexec(fd, false);
        }
        let text = handoff_text(&[thread_entry("t1", &native(child.id(), fds))]);
        let mut handoff: Handoff = serde_json::from_str(&text).unwrap();
        assert_eq!(handoff.threads.len(), 1, "the entry reads as a thread without a session");

        let ending = end_native_sessions(&mut handoff);
        let pid = i32::try_from(child.id()).unwrap();
        assert_eq!(ending.iter().map(|e| e.pid).collect::<Vec<_>>(), [pid]);
        assert!(handoff.threads.is_empty(), "nothing for the thread to adopt");
        assert!(fds.iter().all(|&fd| cloexec(fd)), "later children don't inherit its pipes");
        assert!(reaped(pid), "the native process ended");
    }

    #[test]
    #[expect(clippy::zombie_processes, reason = "`reaped` waits for it")]
    fn plugin_sessions_beside_a_native_one_stay_adoptable() {
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (read, write) = std::io::pipe().unwrap();
        let fds = [write.as_raw_fd(), read.as_raw_fd(), read.as_raw_fd()];
        let plugin = serde_json::json!({"plugin": {"plugin": "hal.codex", "id": "s2",
            "thread": "t2", "cwd": "/repo", "held": [], "pid": 0, "echoes": false}});
        let text = handoff_text(&[
            thread_entry("t1", &native(child.id(), fds)),
            thread_entry("t2", &plugin),
            thread_entry("t3", &serde_json::json!({})),
        ]);
        let mut handoff: Handoff = serde_json::from_str(&text).unwrap();

        let ending = end_native_sessions(&mut handoff);
        let pid = i32::try_from(child.id()).unwrap();
        assert_eq!(ending.len(), 1);
        let left: Vec<&str> = handoff.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(left, ["t2", "t3"]);
        assert_eq!(handoff.threads[0].plugin.as_ref().map(|p| p.id.as_str()), Some("s2"));
        assert!(reaped(pid));
    }

    #[test]
    fn a_native_session_mid_turn_leaves_the_handoff_even_if_already_gone() {
        // Its process already exited (and isn't ours any more): nothing to
        // signal, but the thread still mustn't wait for it.
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let mut turn = native(gone.id(), [-1, -1, -1]);
        turn["running_for_ms"] = 4000.into();
        turn["written"] = serde_json::json!([3]);
        turn["written_text"] = serde_json::json!(["fix the build"]);
        turn["current_message"] = "msg_1".into();
        let text = handoff_text(&[thread_entry("t1", &turn)]);
        let mut handoff: Handoff = serde_json::from_str(&text).unwrap();
        assert_eq!(handoff.threads[0].running_for_ms, Some(4000));

        let ending = end_native_sessions(&mut handoff);
        assert!(ending.is_empty(), "a reaped pid isn't signalled");
        assert!(handoff.threads.is_empty(), "restored as interrupted, not adopted");
    }

    #[test]
    fn drafts_are_handed_over_and_older_handoffs_have_none() {
        let old = handoff_text(&[]);
        let handoff: Handoff = serde_json::from_str(&old).unwrap();
        assert!(handoff.drafts.is_empty());
        let mut value: serde_json::Value = serde_json::from_str(&old).unwrap();
        value["drafts"] = serde_json::json!([{
            "plugin": "hal.viewer", "path": "/Users/me/notes.txt", "text": "hi\n",
            "sel": {"anchor": {"line": 0, "byte": 1}, "head": {"line": 0, "byte": 2}},
            "disk": {"dev": 1, "ino": 2, "len": 3, "mtime": [4, 5]},
        }]);
        let handoff: Handoff = serde_json::from_value(value).unwrap();
        assert_eq!(handoff.drafts.len(), 1);
        assert_eq!((handoff.drafts[0].text.as_str(), handoff.drafts[0].sel.head.byte), ("hi\n", 2));
        let again: Handoff =
            serde_json::from_slice(&serde_json::to_vec(&handoff).unwrap()).unwrap();
        assert_eq!(again.drafts, handoff.drafts);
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
        // A fallback far longer than any wait for the signal, even on a
        // loaded machine.
        futures::executor::block_on(wait_for_reply(rx, sleep_future(Duration::from_secs(30))));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "should not wait for fallback timeout (took {:?})",
            started.elapsed()
        );
    }

    #[test]
    fn wait_for_reply_proceeds_on_sender_drop() {
        let (tx, rx) = futures::channel::oneshot::channel();
        drop(tx);
        let started = Instant::now();
        // A fallback far longer than any wait for the signal, even on a
        // loaded machine.
        futures::executor::block_on(wait_for_reply(rx, sleep_future(Duration::from_secs(30))));
        assert!(
            started.elapsed() < Duration::from_secs(10),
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
        // Without the timeout it would wait for good.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "should finish promptly after short timeout (took {:?})",
            started.elapsed()
        );
    }

    #[test]
    fn pick_window_above_distinguishes_topmost_from_below() {
        let own = 1000;
        // Empty list: lookup succeeded with nothing above us -> Topmost.
        assert_eq!(pick_window_above(&[], own), WindowAbove::Topmost);
        // Only own-PID windows -> Topmost.
        assert_eq!(pick_window_above(&[(10, 0, own), (11, 0, own)], own), WindowAbove::Topmost);
        // Only non-zero layers (floating, menu bar, desktop) -> Topmost.
        assert_eq!(
            pick_window_above(&[(10, 25, 200), (11, 3, 201), (12, -1, 202)], own),
            WindowAbove::Topmost
        );
        // Front-to-back order: multiple normal-layer windows picks the *last*
        // matching one (the window immediately above ours) -> Below(20).
        let entries = [
            (10, 0, 200), // frontmost app
            (20, 0, 201), // immediately above us
            (30, 3, 202), // floating overlay (skipped)
            (40, 0, own), // our own secondary window (skipped)
        ];
        assert_eq!(pick_window_above(&entries, own), WindowAbove::Below(20));
    }

    #[test]
    fn older_handoff_with_curtain_and_minimal_window_deserializes() {
        let old = r#"{
            "version": 1,
            "threads": [],
            "processes": [],
            "plugin_states": {},
            "session_store": {},
            "window": {"kind": "Windowed", "x": 10.0, "y": 20.0, "w": 800.0, "h": 600.0},
            "curtain": {"pid": 4321, "fd": 9, "window": 77}
        }"#;
        let handoff: Handoff = serde_json::from_str(old).unwrap();
        let w = handoff.window.expect("window present");
        assert!(w.active, "active defaults to true");
        assert!(!w.minimized);
        assert!(!w.hidden);
        assert_eq!(w.above_window, None);
        assert!(!w.topmost);
        let curtain = handoff.curtain.expect("legacy curtain present");
        assert_eq!((curtain.pid, curtain.fd), (4321, 9));
        // `curtain` is skip_serializing so new handoffs never emit it.
        let serialized = serde_json::to_string(&handoff).unwrap();
        assert!(!serialized.contains("\"curtain\""));
    }

    #[test]
    fn legacy_curtain_adopt_sets_cloexec_and_dismiss_closes_fd() {
        use std::os::fd::IntoRawFd as _;

        /// The file `fd` is open on, if it's open.
        fn identity(fd: libc::c_int) -> Option<(libc::dev_t, libc::ino_t)> {
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `fstat` only writes the buffer, which is large enough.
            if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
                return None;
            }
            // SAFETY: `fstat` succeeded, so it filled the buffer.
            let stat = unsafe { stat.assume_init() };
            Some((stat.st_dev, stat.st_ino))
        }

        let (read, write) = std::io::pipe().unwrap();
        let fd = write.into_raw_fd();
        let pipe = identity(fd);
        assert!(pipe.is_some());
        crate::processes::set_cloexec(fd, false);
        assert!(!cloexec(fd));

        adopt_legacy_curtain(Some(LegacyCurtain { pid: 0, fd }));
        assert!(cloexec(fd), "adopt_legacy_curtain must set FD_CLOEXEC");

        dismiss_legacy_curtain();
        // Closed: the number is free, or already another file's. (Not an
        // end of file on `read`: a child another test forked while the
        // write end could be inherited holds a copy.)
        assert_ne!(identity(fd), pipe, "dismiss_legacy_curtain must close the fd");
        drop(read);
        // Adopting an invalid fd or stdio fd is ignored safely (never re-adopt
        // a just-closed fd number that another parallel test might reuse).
        adopt_legacy_curtain(Some(LegacyCurtain { pid: 0, fd: libc::c_int::MAX }));
        adopt_legacy_curtain(Some(LegacyCurtain { pid: 0, fd: 2 }));
        // Calling dismiss again is a safe no-op.
        dismiss_legacy_curtain();
    }

    #[gpui::test]
    fn arm_reveal_draws_root_without_double_leasing(cx: &mut gpui::TestAppContext) {
        use gpui::BorrowAppContext as _;

        cx.update(|cx| {
            cx.default_global::<plugins::config::UiConfig>();
            cx.set_global(plugins::registry::RenderEpoch(0));
            cx.set_global(plugins::registry::PluginRegistry::default());
            cx.set_global(plugins::inputs::Inputs::default());
        });
        let window = cx.add_window(plugins::root::Root::new);
        let restored = RestoredWindow {
            bounds: WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(800.), px(600.)),
            )),
            display: None,
            active: false,
            #[cfg(target_os = "macos")]
            placement: RestorePlacement::Back,
        };
        cx.update(|cx| {
            arm_reveal(window.into(), restored, cx);
            cx.update_global::<plugins::registry::PluginRegistry, _>(|registry, _| {
                registry.ready = true;
            });
        });
        cx.run_until_parked();
    }
}
