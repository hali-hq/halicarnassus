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

#[cfg(windows)]
mod conpty;
pub mod grants;
mod registry;
pub(crate) mod ring;
pub mod size;
pub mod stdin;
pub mod sys;
pub mod term_core;
pub mod term_link;
mod wake;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Global};

pub use grants::{CAPABILITY, grant, is_allowed, request_approval};
pub use registry::{Key, ProcHandoff, Registry};
use sys::RawFd;

use crate::plugins::{
    interests::{self, Change},
    registry as plugins,
    runtime::{HostState, t},
};

/// Locks `mutex`, taking it over from a thread that panicked holding it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tests: waits up to 60 s for `cond`, failing with `what` past it. A
/// generous deadline: on a loaded machine a terminal's program can take half
/// a minute to start (seen on Windows CI with four test processes at once).
#[cfg(test)]
pub fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Set or clear close-on-exec on a descriptor.
#[cfg(unix)]
pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: F_GETFD takes only the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags >= 0 {
        let flags = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
        // SAFETY: F_SETFD takes the descriptor and an integer flag mask.
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags) };
    }
}

/// Windows starts no processes (#502): nothing is handed over.
#[cfg(windows)]
pub fn set_cloexec(_fd: RawFd, _on: bool) {}

/// Whether `fd` has something to read (or hit EOF/error) within `timeout_ms`.
#[cfg(unix)]
pub fn readable(fd: RawFd, timeout_ms: i32) -> std::io::Result<bool> {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    match unsafe { libc::poll(&mut pfd, 1, timeout_ms) } {
        -1 => Err(std::io::Error::last_os_error()),
        0 => Ok(false),
        _ => Ok(true),
    }
}

#[cfg(windows)]
pub fn readable(_fd: RawFd, _timeout_ms: i32) -> std::io::Result<bool> {
    Err(sys::unsupported())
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
            cx.update(|cx| deliver(dirty, &mut delivered, cx));
            cx.background_executor().timer(FRAME).await;
        }
    })
    .detach();
    sync_palette();
    // Processes an earlier build handed over (a restart in place).
    global().adopt(crate::handoff::take_processes());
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
}

fn deliver(dirty: HashSet<Key>, delivered: &mut HashMap<Key, Delivered>, cx: &mut App) {
    let listeners: Vec<Rc<Listener>> =
        cx.try_global::<Listeners>().map(|l| l.0.clone()).unwrap_or_default();
    // The plugins told something: only their views may draw something else.
    let mut told = HashSet::new();
    for key in dirty {
        // Read the state with no locks held while plugins run.
        let Some(now) = global().take_status(&key) else {
            delivered.remove(&key);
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
        if grew || exited_now {
            for listener in &listeners {
                listener(plugin, id, now.end, cx);
            }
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

/// Whether the calling plugin is an agent provider, which `hal` input still
/// lets start and write to its agent's CLI: that keeps the thread's rules,
/// and what `hal` may send a thread is checked before it gets there
/// (`{escape}` in the composer interrupts a turn by writing to it).
fn is_agent_provider(host: &HostState) -> bool {
    host.capabilities.iter().any(|c| c == crate::agent::plugins::CAPABILITY)
}

/// Why a plugin's process write was [refused](refuse_driven).
const WRITE_REFUSAL: &str = "Input from `hal` can't make plugins write to their processes: \
     a shell would run it as a command, whatever the thread's Bash rules say. Only the user's \
     own input can";

/// Why a plugin's spawn was [refused](refuse_driven).
const SPAWN_REFUSAL: &str = "Input from `hal` can't make plugins start programs: they would \
     run whatever the thread's Bash rules say. Only the user's own input can";

/// Why a terminal didn't take what `hal` typed, pasted or clicked into it.
const TERMINAL_REFUSAL: &str = "Input from `hal` doesn't reach terminals: the shell would run \
     it as a command, whatever the thread's Bash rules say. Only the user can type into a \
     terminal";

/// Why a plugin's work was refused (`why`, one of the `*_REFUSAL`s),
/// ending with where the user does it.
fn refusal(why: &str) -> String {
    format!("{why}{}", crate::plugins::drive::in_the_window())
}

/// Refuse a write to a process while `hal` input is handled
/// ([`grants::driven_by_hal`]): `hal keys` typing `git push{enter}` into a
/// terminal would get around the thread's Bash rules. The error is also
/// noted for the `hal` command ([`crate::plugins::drive::refused`]), which
/// fails with it, as a keystroke handler can't return it.
fn refuse_driven(plugin: &str, why: &str) -> Result<(), String> {
    if grants::driven_by_hal() {
        return Err(crate::plugins::drive::refused(plugin, refusal(why)));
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
    // No gate: stopping your own processes is always allowed.
    global().kill(&host.plugin_id, id, signal);
}

pub fn forget(host: &mut HostState, id: &str) {
    global().forget(&host.plugin_id, id);
}

/// `end-process`: end any process under the app (the task manager's "End
/// process"). A process a plugin started is ended through its owner's entry,
/// which signals its whole group, as `process-kill` would.
pub fn end(host: &mut HostState, pid: u32, force: bool) -> Result<(), String> {
    grants::gate(host, CAPABILITY, "end processes", true)?;
    if !crate::usage::is_descendant(pid) {
        return Err(format!("Process {pid} isn't one of the app's."));
    }
    let signal = if force { sys::SIGKILL } else { sys::SIGTERM };
    if let Some(owned) =
        global().list_all().into_iter().find(|p| u32::try_from(p.pid).ok() == Some(pid))
    {
        global().kill(&owned.plugin, &owned.info.id, Some(signal));
        return Ok(());
    }
    let pid = i32::try_from(pid).map_err(|err| format!("No process {pid}: {err}"))?;
    // The pid was one of the app's descendants a moment ago; it could only
    // belong to someone else if the process exited and its pid was reused in
    // the moment since. That's unlikely: an exited process keeps its pid
    // while its parent hasn't reaped it (Unix) or holds a handle to it
    // (Windows, where the parent usually does).
    sys::kill(pid, signal, false).map_err(|err| format!("Couldn't end process {pid}: {err}"))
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
