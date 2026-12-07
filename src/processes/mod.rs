//! Host-owned processes. Plugins spawn them through the host API; they belong
//! to the plugin id (not the wasm instance), so they outlive hot reloads and
//! crashes. Output is kept in a per-process ring buffer addressed by absolute
//! byte offsets.
//!
//! How it fits together:
//!
//! - [`Registry`] (in `registry.rs`) owns the processes, keyed by (plugin id,
//!   process id). It doesn't need GPUI: reader threads append output to each
//!   process's buffer and "poke" a notifier. The app has one global registry.
//! - [`init`] installs a pump on the main thread. Pokes are coalesced (a
//!   process pokes at most once until the pump looks at it, and the pump
//!   waits a frame between rounds), then delivered as `process-output`,
//!   `process-title` and `process-exited` host events to the owning plugin
//!   only, and to native [`on_output`] listeners (the terminal element).
//! - Every host function checks the "process" capability: the plugin's
//!   manifest must ask for it and the user must have allowed it (asked once
//!   per plugin with an in-app card, saved in `ui.json`; see `grants.rs`).
//! - Nothing `hal` input sets off starts or writes to a process
//!   ([`refuse_driven`]), but agent providers' CLIs: typed into a terminal,
//!   or started from a setting it changed, it would run commands a thread's
//!   Bash rules may not allow.

pub mod grants;
mod registry;
pub(crate) mod ring;
pub mod size;
pub mod stdin;
pub mod term_core;
pub mod term_link;

use std::{
    collections::{HashMap, HashSet},
    os::fd::RawFd,
    rc::Rc,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Global};

pub use grants::{CAPABILITY, grant, is_allowed, request_approval};
pub use registry::{Key, ProcHandoff, Registry};

use crate::plugins::{
    interests::{self, Change},
    registry as plugins,
    runtime::{HostState, t},
};

/// Locks `mutex`, taking it over from a thread that panicked holding it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tests: waits up to 10 s for `cond`, failing with `what` past it.
#[cfg(test)]
pub fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Set or clear close-on-exec on a descriptor.
pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: F_GETFD takes only the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags >= 0 {
        let flags = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
        // SAFETY: F_SETFD takes the descriptor and an integer flag mask.
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags) };
    }
}

/// Whether `fd` has something to read (or hit EOF/error) within `timeout_ms`.
pub fn readable(fd: RawFd, timeout_ms: i32) -> std::io::Result<bool> {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    match unsafe { libc::poll(&mut pfd, 1, timeout_ms) } {
        -1 => Err(std::io::Error::last_os_error()),
        0 => Ok(false),
        _ => Ok(true),
    }
}

/// The app's registry. Its notifier forwards to the pump [`init`] starts.
pub fn global() -> &'static Registry {
    static GLOBAL: OnceLock<Registry> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        Registry::new(std::sync::Arc::new(|key: &Key| {
            if let Some(tx) = PUMP.lock().unwrap().as_ref() {
                let _ = tx.unbounded_send(key.clone());
            }
        }))
    })
}

static PUMP: Mutex<Option<mpsc::UnboundedSender<Key>>> = Mutex::new(None);

/// About one frame: the most often a process's events are delivered.
const FRAME: Duration = Duration::from_millis(16);

/// Start delivering process events on the main thread, and stop every
/// process when the app quits. Call once at startup.
pub fn init(cx: &mut App) {
    if !cx.has_global::<Listeners>() {
        cx.set_global(Listeners::default());
    }
    let (tx, mut rx) = mpsc::unbounded::<Key>();
    *PUMP.lock().unwrap() = Some(tx);
    cx.spawn(async move |cx| {
        let mut delivered: HashMap<Key, Delivered> = HashMap::new();
        while let Some(first) = rx.next().await {
            let mut dirty: HashSet<Key> = HashSet::from([first]);
            while let Ok(key) = rx.try_recv() {
                dirty.insert(key);
            }
            cx.update(|cx| deliver_local(dirty, &mut delivered, cx));
            cx.background_executor().timer(FRAME).await;
        }
    })
    .detach();
    sync_palette();
    // Processes an earlier build handed over (a restart in place).
    global().adopt(crate::handoff::take_processes());
    adopted(cx);
    cx.on_app_quit(|_| {
        global().kill_all_blocking(Duration::from_millis(500));
        async {}
    })
    .detach();
}

/// What the pump last told everyone about a process.
#[derive(Default)]
struct Delivered {
    serial: u64,
    end: u64,
    title: String,
    exited: bool,
    gone: bool,
}

/// [`deliver`] as host events: this computer's own, as nothing remote
/// enqueues them (`plugins::provenance`).
fn deliver_local(dirty: HashSet<Key>, delivered: &mut HashMap<Key, Delivered>, cx: &mut App) {
    crate::plugins::provenance::local(|| deliver(dirty, delivered, cx));
}

fn deliver(dirty: HashSet<Key>, delivered: &mut HashMap<Key, Delivered>, cx: &mut App) {
    let listeners: Vec<Rc<Listener>> =
        cx.try_global::<Listeners>().map(|l| l.0.clone()).unwrap_or_default();
    // The plugins told something: only their views may draw something else.
    let mut told = HashSet::new();
    for key in dirty {
        // Read the state with no locks held while plugins run.
        let Some(now) = global().take_status(&key) else {
            // Forgotten: its group going is all there's left to hear.
            delivered.remove(&key);
            if !global().running(&key.0, &key.1) {
                tell_gone(&key, cx);
            }
            continue;
        };
        let last = delivered.entry(key.clone()).or_default();
        if last.serial != now.serial {
            *last = Delivered { serial: now.serial, ..Default::default() };
        }
        let (plugin, id) = (&key.0, &key.1);
        let mut events = Vec::new();
        let grew = now.end > last.end;
        let exited_now = now.exit.is_some() && !last.exited;
        let gone_now = now.gone && !last.gone;
        if grew {
            events.push(t::HostEvent::ProcessOutput((id.clone(), now.end)));
        }
        if now.title != last.title {
            events.push(t::HostEvent::ProcessTitle((id.clone(), now.title.clone())));
        }
        if let Some(code) = now.exit
            && exited_now
        {
            events.push(t::HostEvent::ProcessExited((id.clone(), code)));
        }
        last.end = now.end;
        last.title = now.title;
        last.exited = now.exit.is_some();
        last.gone = now.gone;
        if grew || exited_now {
            for listener in &listeners {
                listener(plugin, id, now.end, cx);
            }
        }
        if gone_now {
            tell_gone(&key, cx);
        }
        if let Some(write) = global().take_clipboard(&key) {
            deliver_clipboard(&key, write, cx);
        }
        for event in events {
            // Only the owner hears about its processes. A crashed or unloaded
            // plugin misses them; it re-reads with `processes()` after `init`.
            let _ = plugins::deliver(plugin, &event, cx);
            told.insert(plugin.clone());
        }
    }
    for plugin in told {
        interests::bump(Change::plugin(plugin), cx);
    }
}

/// A program's clipboard write (OSC 52), to whoever was active on its
/// terminal when it wrote it, if they still are; otherwise dropped, never
/// sent elsewhere.
pub(crate) fn deliver_clipboard(key: &Key, write: term_link::ClipboardWrite, cx: &mut App) {
    let Some(term) = global().term(&key.0, &key.1) else { return };
    if term.owner() != (write.owner, write.generation) {
        return;
    }
    match write.owner {
        Some(size::Side::Local) => {
            crate::dev_terminals::write_clipboard(write.text, cx);
        }
        // A paired computer's handle: its connection delivers, up to the
        // protocol's size (a bigger one is dropped whole, never cut).
        Some(size::Side::Handle(handle))
            if write.text.len() <= hal_remote_proto::term::MAX_CLIPBOARD =>
        {
            crate::remote::terminals::clipboard(handle, write.text, cx);
        }
        // Too big for the wire, or no one active yet (a parked shell on a
        // headless host): dropped.
        Some(size::Side::Handle(_)) | None => {}
    }
}

/// The theme's terminal colours changed (or may have): pass them to the
/// terminal cores, which answer colour queries with them.
pub fn sync_palette() {
    global().set_palette(&crate::ui::terminal::colors::Palette::current());
}

/// This computer's window shows `plugin`'s terminal `id` at `rows` ×
/// `cols` cells of `cell_px` pixels: its preference (see [`size`]).
/// Returns the size applied after it (rows, cols), if it's a PTY.
pub fn prefer_local(
    plugin: &str,
    id: &str,
    rows: u16,
    cols: u16,
    cell_px: (u16, u16),
) -> Option<(u16, u16)> {
    let pref = size::Pref { size: term_core::Size { rows, cols }, cell_px, seq: 0 };
    global().size_prefer_applied(plugin, id, size::Side::Local, pref)
}

/// This computer's window is active on `plugin`'s terminal `id` (focus, a
/// key): its size wins, and it gets the program's clipboard writes.
pub fn claim_local(plugin: &str, id: &str) {
    global().size_claim(plugin, id, size::Side::Local);
}

/// What a remote view is told when it asks to end a process here.
pub const REMOTE_END: &str = "Processes on this computer can only be ended from it.";

/// Whether `plugin` has a process still running.
pub fn has_running(plugin: &str) -> bool {
    global().list(plugin).iter().any(|p| p.running)
}

/// Stop every process `plugin` owns (it was disabled, reset or removed).
pub fn kill_plugin(plugin: &str) {
    global().kill_plugin(plugin);
}

// ---- Host API (called from src/plugins/host_api.rs) ---------------------------

/// Whether this plugin may use processes. Asks the user the first time.
fn gate(host: &mut HostState, ask: bool) -> Result<(), String> {
    grants::gate(host, CAPABILITY, "run processes", ask)
}

pub fn spawn(host: &mut HostState, id: String, opts: t::SpawnOptions) -> Result<(), String> {
    // Before the gate, so `hal` input doesn't put the approval card up for
    // a program it may not start anyway.
    if !is_agent_provider(host) {
        refuse_driven(&host.plugin_id, SPAWN_REFUSAL)?;
    }
    gate(host, true)?;
    global().spawn(&host.plugin_id, &id, opts)
}

pub fn list(host: &mut HostState) -> Vec<t::ProcessInfo> {
    if gate(host, false).is_err() {
        return Vec::new();
    }
    global().list(&host.plugin_id)
}

pub fn info(host: &mut HostState, id: &str) -> Option<t::ProcessInfo> {
    gate(host, false).ok()?;
    global().info(&host.plugin_id, id)
}

pub fn pid(host: &mut HostState, id: &str) -> Option<u32> {
    gate(host, false).ok()?;
    global().pid(&host.plugin_id, id).and_then(|pid| u32::try_from(pid).ok())
}

pub fn read(
    host: &mut HostState,
    id: &str,
    offset: u64,
    max_bytes: u32,
) -> Option<t::ProcessReadResult> {
    gate(host, false).ok()?;
    let chunk = global().read(&host.plugin_id, id, offset, max_bytes as usize)?;
    Some(t::ProcessReadResult { data: chunk.data, start: chunk.start, end: chunk.end })
}

pub fn write(host: &mut HostState, id: &str, data: Vec<u8>) -> Result<(), String> {
    gate(host, false)?;
    if !is_agent_provider(host) {
        refuse_driven(&host.plugin_id, WRITE_REFUSAL)?;
    }
    global().write(&host.plugin_id, id, &data)
}

/// Whether the calling plugin is an agent provider. Its CLI keeps the
/// thread's rules, and the host checks what `hal` may send a thread before
/// delivering the provider lifecycle call.
fn is_agent_provider(host: &HostState) -> bool {
    host.capabilities.iter().any(|c| c == crate::agent::plugins::CAPABILITY)
}

/// Why a plugin's process write was [refused](refuse_driven).
const WRITE_REFUSAL: &str = "Input from `hal` can't make plugins write to their processes: \
     a shell would run it as a command, whatever the thread's Bash rules say. Only the user's \
     own input can, in the window.";

/// Why a plugin's spawn was [refused](refuse_driven).
const SPAWN_REFUSAL: &str = "Input from `hal` can't make plugins start programs: they would \
     run whatever the thread's Bash rules say. Only the user's own input can, in the window.";

/// Why a terminal didn't take what `hal` typed, pasted or clicked into it.
const TERMINAL_REFUSAL: &str = "Input from `hal` doesn't reach terminals: the shell would run \
     it as a command, whatever the thread's Bash rules say. Only the user can type into a \
     terminal, in the window.";

/// Refuse a write to a process while `hal` input is handled
/// ([`grants::driven_by_hal`]): `hal keys` typing `git push{enter}` into a
/// terminal would get around the thread's Bash rules. The error is also
/// noted for the `hal` command ([`crate::plugins::drive::refused`]), which
/// fails with it, as a keystroke handler can't return it.
fn refuse_driven(plugin: &str, why: &str) -> Result<(), String> {
    if grants::driven_by_hal() {
        return Err(crate::plugins::drive::refused(plugin, why.to_owned()));
    }
    Ok(())
}

pub fn close_stdin(host: &mut HostState, id: &str) {
    if gate(host, false).is_ok() {
        global().close_stdin(&host.plugin_id, id);
    }
}

pub fn resize(host: &mut HostState, id: &str, rows: u16, cols: u16) {
    if gate(host, false).is_ok() {
        global().resize(&host.plugin_id, id, rows, cols);
    }
}

pub fn kill(host: &mut HostState, id: &str, signal: Option<i32>) {
    // No gate: stopping your own processes is always allowed, except a
    // shell, for a remote view.
    if shell_kept_remotely(host, id) {
        return;
    }
    global().kill(&host.plugin_id, id, signal);
}

pub fn forget(host: &mut HostState, id: &str) {
    // Forgetting a running process kills it.
    if shell_kept_remotely(host, id) {
        return;
    }
    global().forget(&host.plugin_id, id);
}

/// Whether ending the terminal plugin's process `id` now is for a remote
/// view (a paired computer's or a phone's input or render, or what either
/// set off, timers included, or from where nobody knows:
/// `plugins::provenance`): a
/// shell here never ends that way, only by this computer's own close or a
/// close the terminal plugin decided (`docs/design/desktop-remote-terminals.md`,
/// "Security"). Other plugins may stop their own processes from their
/// panels, as those offer it. No path of the built-in terminal's reaches
/// this: its lifecycle actions are refused for remote views, and its reaper
/// rounds run as this computer's (`remote::closing::reaper_timer`). A
/// customized terminal plugin's could, and its shell then keeps running,
/// unlisted: the careful side.
fn shell_kept_remotely(host: &HostState, id: &str) -> bool {
    let kept = host.plugin_id == crate::remote::closing::TERMINAL_PLUGIN
        && crate::plugins::provenance::restricted()
        && global().list(&host.plugin_id).iter().any(|p| p.id == id && p.running)
        && crate::plugins::provenance::refused(&host.plugin_id, "ending a shell");
    if kept {
        log!("[processes] a remote view can't end the terminal {id}: kept running");
    }
    kept
}

/// `end-process`: end any process under the app (the task manager's "End
/// process"). A process a plugin started is ended through its owner's entry,
/// which signals its whole group, as `process-kill` would.
pub fn end(host: &mut HostState, pid: u32, force: bool) -> Result<(), String> {
    // Nothing a paired computer's or a phone's view set off ends a
    // process here, even delivered as this computer's own (a render's
    // timer): the task manager's on another computer can't end a shell
    // this one runs (`docs/design/desktop-remote-terminals.md`).
    if crate::plugins::provenance::refused(&host.plugin_id, "ending a process") {
        return Err(REMOTE_END.into());
    }
    grants::gate(host, CAPABILITY, "end processes", true)?;
    if !crate::usage::is_descendant(pid) {
        return Err(format!("Process {pid} isn't one of the app's."));
    }
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    if let Some(owned) =
        global().list_all().into_iter().find(|p| u32::try_from(p.pid).ok() == Some(pid))
    {
        global().kill(&owned.plugin, &owned.info.id, Some(signal));
        return Ok(());
    }
    let pid = i32::try_from(pid).map_err(|err| format!("No process {pid}: {err}"))?;
    // SAFETY: plain syscall. The pid was one of the app's descendants a moment
    // ago; it could only belong to someone else if the process exited, was
    // reaped and its pid was reused in between, which the kernel makes
    // unlikely by handing out pids in turn.
    if unsafe { libc::kill(pid, signal) } != 0 {
        return Err(format!("Couldn't end process {pid}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// The (plugin, process id) of every running process plugins started, by pid.
pub fn owners() -> HashMap<u32, (String, String)> {
    global()
        .list_all()
        .into_iter()
        .filter(|p| p.info.running)
        .filter_map(|p| Some((u32::try_from(p.pid).ok()?, (p.plugin, p.info.id))))
        .collect()
}

// ---- Native seam (used by the terminal element, src/ui/terminal.rs) -----------

/// A chunk of buffered output.
pub struct Chunk {
    pub data: Vec<u8>,
    /// Absolute offset of `data[0]` (may be past the requested offset if older
    /// output was dropped from the ring buffer).
    pub start: u64,
    /// Absolute offset just past the data.
    pub end: u64,
}

/// Whether `plugin` owns a process `id`, and whether it runs on a PTY.
pub fn is_pty(plugin: &str, id: &str, _cx: &App) -> Option<bool> {
    global().is_pty(plugin, id)
}

pub fn read_native(
    plugin: &str,
    id: &str,
    offset: u64,
    max_bytes: usize,
    _cx: &App,
) -> Option<Chunk> {
    global().read(plugin, id, offset, max_bytes)
}

/// Input for a process from the terminal element: keys, pastes, mouse
/// reports. Refused while `hal` input is handled ([`refuse_driven`]).
pub fn write_native(plugin: &str, id: &str, data: &[u8], _cx: &App) -> Result<(), String> {
    refuse_driven(plugin, TERMINAL_REFUSAL)?;
    global().write(plugin, id, data)
}

/// Input for a paired computer's terminal from this window: refused while
/// `hal` input is handled, as [`write_native`] refuses it for a local one.
pub fn refuse_driven_terminal(what: &str) -> Result<(), String> {
    refuse_driven(what, TERMINAL_REFUSAL)
}

/// The terminal element's answers to queries in a process's own output
/// (cursor position, device attributes): not input, so never refused.
pub fn answer_native(plugin: &str, id: &str, data: &[u8], _cx: &App) -> Result<(), String> {
    global().write(plugin, id, data)
}

/// A PTY's current size (rows, cols).
pub fn pty_size(plugin: &str, id: &str, _cx: &App) -> Option<(u16, u16)> {
    global().pty_size(plugin, id)
}

type Listener = dyn Fn(&str, &str, u64, &mut App);

#[derive(Default)]
struct Listeners(Vec<Rc<Listener>>);

impl Global for Listeners {}

/// Called on the main thread whenever a process has new output, with
/// (plugin, id, new end offset). Also fired (with the final offset) on exit.
pub fn on_output(cx: &mut App, listener: impl Fn(&str, &str, u64, &mut App) + 'static) {
    if !cx.has_global::<Listeners>() {
        cx.set_global(Listeners::default());
    }
    cx.global_mut::<Listeners>().0.push(Rc::new(listener));
}

/// Who looks again once the last build's processes are adopted.
type Recheck = Box<dyn FnOnce(&mut App)>;

#[derive(Default)]
struct Adopted {
    waiting: Vec<Recheck>,
    done: bool,
}

impl Global for Adopted {}

/// Call `recheck` on the main thread once what the last build handed over
/// is adopted (see [`Registry::running`], which counts every process as
/// running till then); not at all if that's done already.
pub fn after_adoption(cx: &mut App, recheck: impl FnOnce(&mut App) + 'static) {
    let adopted = cx.default_global::<Adopted>();
    if !adopted.done {
        adopted.waiting.push(Box::new(recheck));
    }
}

/// What the last build handed over is adopted: what waited on a process
/// since startup looks again (one that wasn't handed over is gone, and
/// nothing else would say so).
pub(crate) fn adopted(cx: &mut App) {
    let adopted = cx.default_global::<Adopted>();
    adopted.done = true;
    for recheck in std::mem::take(&mut adopted.waiting) {
        recheck(cx);
    }
}

type GoneListener = dyn Fn(&str, &str, &mut App);

#[derive(Default)]
struct GoneListeners(Vec<Rc<GoneListener>>);

impl Global for GoneListeners {}

/// Called on the main thread with (plugin, id) once a process and every
/// other process of its group are gone (see [`Registry::running`]), listed
/// or forgotten; maybe more than once.
pub fn on_gone(cx: &mut App, listener: impl Fn(&str, &str, &mut App) + 'static) {
    cx.default_global::<GoneListeners>().0.push(Rc::new(listener));
}

fn tell_gone(key: &Key, cx: &mut App) {
    let listeners: Vec<Rc<GoneListener>> =
        cx.try_global::<GoneListeners>().map(|l| l.0.clone()).unwrap_or_default();
    for listener in listeners {
        listener(&key.0, &key.1, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::provenance::{self, Provenance};

    /// Host events are Local by construction: a process's output and exit
    /// reach their listeners as this computer's own, whoever started it.
    #[test]
    fn process_events_are_this_computers_own() {
        let app = gpui::TestAppContext::single();
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = seen.clone();
        app.update(|cx| {
            on_output(cx, move |plugin, _, _, _| {
                if plugin == "t-provenance" {
                    heard.borrow_mut().push(provenance::current());
                }
            });
        });
        let opts = t::SpawnOptions {
            command: vec!["echo".into(), "hi".into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: None,
        };
        global().spawn("t-provenance", "echo", opts).unwrap();
        let key: Key = ("t-provenance".into(), "echo".into());
        eventually("it exits", || global().list("t-provenance").iter().all(|p| !p.running));
        let mut delivered = HashMap::new();
        app.update(|cx| deliver_local(HashSet::from([key]), &mut delivered, cx));
        assert!(!seen.borrow().is_empty(), "heard");
        assert!(seen.borrow().iter().all(|p| *p == Provenance::Local), "{:?}", seen.borrow());
        global().forget("t-provenance", "echo");
    }

    /// A process whose leader exits before what it started is heard of as
    /// gone only once its group is, listed or forgotten.
    #[test]
    fn a_group_is_heard_of_once_gone() {
        let app = gpui::TestAppContext::single();
        let gone = Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = gone.clone();
        app.update(|cx| {
            on_gone(cx, move |plugin, id, _| {
                if plugin == "t-gone" {
                    heard.borrow_mut().push(id.to_owned());
                }
            });
        });
        let opts = |script: &str| t::SpawnOptions {
            command: vec!["sh".into(), "-c".into(), script.into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: None,
        };
        let child = "sleep 1 >/dev/null 2>&1 & exit 0";
        global().spawn("t-gone", "listed", opts(child)).unwrap();
        global().spawn("t-gone", "forgotten", opts(child)).unwrap();
        let keys = || {
            HashSet::from([
                ("t-gone".to_owned(), "listed".to_owned()),
                ("t-gone".to_owned(), "forgotten".to_owned()),
            ])
        };
        let mut delivered = HashMap::new();
        eventually("the leaders exit", || global().list("t-gone").iter().all(|p| !p.running));
        app.update(|cx| deliver_local(keys(), &mut delivered, cx));
        assert!(gone.borrow().is_empty(), "their children live on");
        // Not killed: forgetting signals, so leave the forgotten one be
        // until its group has gone on its own.
        eventually("the groups go", || !global().running("t-gone", "listed"));
        eventually("both", || !global().running("t-gone", "forgotten"));
        global().forget("t-gone", "forgotten");
        app.update(|cx| deliver_local(keys(), &mut delivered, cx));
        let mut heard = gone.borrow().clone();
        heard.sort();
        assert_eq!(heard, ["forgotten", "listed"]);
        global().forget("t-gone", "listed");
    }
}
