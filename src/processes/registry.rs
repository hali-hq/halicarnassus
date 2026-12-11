//! The processes themselves: spawning (piped or on a PTY), reader/writer/
//! waiter threads, signals. Nothing here needs GPUI or runs plugin code, so
//! it's tested on its own.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    Chunk,
    ring::{Ring, TitleScanner},
    size::{Pref, Side},
    stdin::{Stdin, USER_LANE},
    sys::{self, AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    term_core::{Size, TermCore},
    term_link::{ClipboardWrite, ReaderTerm, Subscription, TermShared, Waker},
    wake::Wake,
};
use crate::{plugins::runtime::t, ui::terminal::colors::Palette};

/// (plugin id, process id).
pub type Key = (String, String);

/// Called from any thread when a process has news (output, title, exit).
pub type Notifier = Arc<dyn Fn(&Key) + Send + Sync>;

/// Output kept per process.
pub const BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// How long a process gets to exit after SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// How long an exit waits for the last output to be read.
const DRAIN_WAIT: Duration = Duration::from_millis(300);

#[cfg(target_os = "macos")]
const TIOCSCTTY: libc::c_ulong = 0x2000_7461;
#[cfg(target_os = "macos")]
const TIOCSWINSZ: libc::c_ulong = 0x8008_7467;
#[cfg(target_os = "macos")]
const TIOCGWINSZ: libc::c_ulong = 0x4008_7468;
#[cfg(all(unix, not(target_os = "macos")))]
use libc::{TIOCGWINSZ, TIOCSCTTY, TIOCSWINSZ};

pub struct Registry {
    procs: Mutex<HashMap<Key, Arc<Proc>>>,
    notify: Notifier,
    serial: AtomicU64,
    /// The theme's terminal colours, which new terminal cores answer
    /// colour queries with (set from the main thread).
    palette: Mutex<Option<Palette>>,
}

struct Proc {
    command: Vec<String>,
    cwd: String,
    started_at: u64,
    pid: i32,
    /// On a PTY (a pseudoconsole on Windows).
    pty: bool,
    /// Its pseudoconsole's size (rows, cols) as last set, which outlives the
    /// pseudoconsole (Unix asks the PTY).
    #[cfg(windows)]
    size: Mutex<(u16, u16)>,
    /// The PTY master (for resizing and finding the foreground job), if any.
    /// Windows keeps its pseudoconsole with the process (`sys::resize_console`).
    master: Option<OwnedFd>,
    /// Our own copy of the reader thread's descriptor, handed to the next build. A copy, so
    /// it stays open (and its number ours) after the reader ends and closes its own.
    out_fd: OwnedFd,
    /// The writer thread's descriptor, for a handoff. Open while `input` is `Some`: the
    /// writer keeps it until its channel closes. Not a copy: that would keep the child's
    /// stdin open after we close it.
    in_fd: RawFd,
    shared: Arc<Shared>,
}

impl Drop for Proc {
    /// Forgotten, killed with its plugin or dropped at quit: the writer
    /// thread waits on stdin's lanes, so close them, or it (with stdin, the
    /// output ring and the wake pipes it keeps alive) lives on for good.
    /// What's queued is dropped: nobody wants it written any more.
    fn drop(&mut self) {
        let input = super::lock(&self.shared.input).take();
        if let Some(input) = input {
            input.drain_user(Duration::ZERO);
            input.close();
        }
    }
}

/// What the reader/waiter threads share with the registry.
struct Shared {
    key: Key,
    serial: u64,
    out: Mutex<Output>,
    /// A poke is outstanding (the pump hasn't looked yet): don't send another.
    poked: AtomicBool,
    /// The process has been waited for: its pid may be reused, never signal it.
    reaped: AtomicBool,
    /// Its exit code once reaped (`None` inside if killed by a signal).
    reaped_code: Mutex<Option<Option<i32>>>,
    /// Its group was signalled: what's left of it should go soon, so the
    /// waiter wakes immediately and checks often (quitting waits for it).
    signalled: (Mutex<bool>, Condvar),
    #[cfg(test)]
    group_wait_wakeups: AtomicU64,
    /// A handoff asked the reader to stop between reads; it's stopped.
    pause: AtomicBool,
    parked: AtomicBool,
    /// Written to wake the reader out of a wait on its output: a terminal's
    /// inbox, a handoff's pause. It polls this beside the output.
    wake: Arc<Wake>,
    /// The reader has ended (end of output): as good as parked, for good.
    reader_done: AtomicBool,
    /// A write to stdin failed (the child closed it, or exited): later ones would too.
    stdin_broken: AtomicBool,
    /// Feeds the writer thread; `None` once stdin is closed.
    input: Mutex<Option<Arc<Stdin>>>,
    /// A PTY's terminal core, as the rest of the app sees it.
    term: Option<Arc<TermShared>>,
    notify: Notifier,
}

/// A process as handed to the next build of the app across an `exec` (see
/// `crate::handoff`). Its output buffer is saved to `ring_file`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ProcHandoff {
    pub plugin: String,
    pub id: String,
    pub serial: u64,
    pub pid: i32,
    pub command: Vec<String>,
    pub cwd: String,
    pub started_at: u64,
    pub master_fd: Option<RawFd>,
    pub out_fd: RawFd,
    /// `None`: stdin was closed. Earlier builds always wrote one.
    pub in_fd: Option<RawFd>,
    pub ring_start: u64,
    pub ring_file: PathBuf,
    pub title: String,
    pub exit: Option<Option<i32>>,
    /// Reaped already, with this code.
    pub reaped: Option<Option<i32>>,
    /// A PTY's terminal modes, which its output buffer may no longer show
    /// (the ring wrapped). Earlier builds wrote none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term: Option<TermHandoff>,
}

/// What a PTY's terminal core hands the next build, which rebuilds it from
/// the output buffer and then applies these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TermHandoff {
    /// [`hal_remote_proto::term::mode`] bits: the input modes and whether
    /// the alternate screen is active.
    pub modes: u64,
    /// The core wasn't sure which buffer the program is in (an earlier
    /// restart lost the switch): nor is the next.
    #[serde(default)]
    pub uncertain: bool,
}

/// How long a restart in place waits for queued user input to be written.
const INPUT_DRAIN: Duration = Duration::from_millis(300);

impl ProcHandoff {
    /// The descriptors it hands over.
    pub fn fds(&self) -> impl Iterator<Item = RawFd> {
        [Some(self.out_fd), self.in_fd, self.master_fd].into_iter().flatten()
    }
}

struct Output {
    ring: Ring,
    titles: TitleScanner,
    title: String,
    /// Set once exited and drained: Some(code), code None if killed by a signal.
    exit: Option<Option<i32>>,
}

impl Shared {
    fn poke(&self) {
        if !self.poked.swap(true, Ordering::AcqRel) {
            (self.notify)(&self.key);
        }
    }
}

/// A process's state for the event pump. Taking it re-arms notifications.
pub struct Status {
    /// Distinguishes a respawn under the same id.
    pub serial: u64,
    pub end: u64,
    pub title: String,
    pub exit: Option<Option<i32>>,
}

/// One row of `hal processes`.
pub struct Listed {
    pub plugin: String,
    pub pid: i32,
    pub info: t::ProcessInfo,
}

impl Registry {
    pub fn new(notify: Notifier) -> Self {
        Registry {
            procs: Mutex::default(),
            notify,
            serial: AtomicU64::new(1),
            palette: Mutex::new(None),
        }
    }

    /// The theme's terminal colours changed: tell every terminal core.
    pub fn set_palette(&self, palette: &Palette) {
        let mut current = super::lock(&self.palette);
        if current.as_ref() == Some(palette) {
            return;
        }
        *current = Some(*palette);
        drop(current);
        for proc in super::lock(&self.procs).values() {
            if let Some(term) = &proc.shared.term {
                term.ask(|inbox| inbox.palette = Some(*palette));
            }
        }
    }

    fn palette(&self) -> Palette {
        super::lock(&self.palette).unwrap_or_else(Palette::current)
    }

    fn get(&self, plugin: &str, id: &str) -> Option<Arc<Proc>> {
        self.procs.lock().unwrap().get(&(plugin.to_owned(), id.to_owned())).cloned()
    }

    pub fn spawn(&self, plugin: &str, id: &str, opts: t::SpawnOptions) -> Result<(), String> {
        if id.is_empty() {
            return Err("A process needs an id.".into());
        }
        let key: Key = (plugin.to_owned(), id.to_owned());
        // Hold the lock throughout so two spawns can't both take the id.
        let mut procs = self.procs.lock().unwrap();
        if procs.contains_key(&key) {
            return Err(format!(
                "There's already a process “{id}” (call process-forget once it has exited)."
            ));
        }
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let proc = start(key.clone(), serial, &opts, &self.palette(), self.notify.clone())?;
        procs.insert(key, Arc::new(proc));
        Ok(())
    }

    pub fn list(&self, plugin: &str) -> Vec<t::ProcessInfo> {
        let mut out: Vec<(String, Arc<Proc>)> = self
            .procs
            .lock()
            .unwrap()
            .iter()
            .filter(|((p, _), _)| p == plugin)
            .map(|((_, id), proc)| (id.clone(), proc.clone()))
            .collect();
        out.sort_by(|a, b| (a.1.started_at, &a.0).cmp(&(b.1.started_at, &b.0)));
        out.into_iter().map(|(id, proc)| proc.info(id)).collect()
    }

    /// Every process, for `hal processes`.
    pub fn list_all(&self) -> Vec<Listed> {
        let mut out: Vec<Listed> = self
            .procs
            .lock()
            .unwrap()
            .iter()
            .map(|((plugin, id), proc)| Listed {
                plugin: plugin.clone(),
                pid: proc.pid,
                info: proc.info(id.clone()),
            })
            .collect();
        out.sort_by(|a, b| {
            (&a.plugin, a.info.started_at, &a.info.id).cmp(&(
                &b.plugin,
                b.info.started_at,
                &b.info.id,
            ))
        });
        out
    }

    pub fn info(&self, plugin: &str, id: &str) -> Option<t::ProcessInfo> {
        self.get(plugin, id).map(|p| p.info(id.to_owned()))
    }

    pub fn pid(&self, plugin: &str, id: &str) -> Option<i32> {
        self.get(plugin, id).map(|p| p.pid)
    }

    pub fn is_pty(&self, plugin: &str, id: &str) -> Option<bool> {
        self.get(plugin, id).map(|p| p.pty)
    }

    pub fn read(&self, plugin: &str, id: &str, offset: u64, max_bytes: usize) -> Option<Chunk> {
        let proc = self.get(plugin, id)?;
        let (data, start, end) = proc.shared.out.lock().unwrap().ring.read(offset, max_bytes);
        Some(Chunk { data, start, end })
    }

    /// Queue bytes for the process's input (its user lane). Never blocks:
    /// a writer thread does the actual writing. Never refused for size:
    /// only a paired computer's input ([`Self::write_remote`]) is bounded by
    /// [`USER_LANE`].
    pub fn write(&self, plugin: &str, id: &str, data: &[u8]) -> Result<(), String> {
        let proc = self.get(plugin, id).ok_or_else(|| format!("There's no process “{id}”."))?;
        if proc.shared.out.lock().unwrap().exit.is_some() {
            return Err(format!("The process “{id}” has exited."));
        }
        let closed = || format!("The input of “{id}” is closed.");
        if proc.shared.stdin_broken.load(Ordering::Acquire) {
            return Err(closed());
        }
        let input = super::lock(&proc.shared.input).clone().ok_or_else(closed)?;
        input.user(data).map_err(|err| match err {
            super::stdin::BUSY => err.to_owned(),
            _ => closed(),
        })
    }

    /// Queue remote input (a paired computer's) for the process: refused
    /// while a restart in place drains its input, otherwise as [`Self::write`].
    pub fn write_remote(
        &self,
        plugin: &str,
        id: &str,
        handle: u64,
        data: &[u8],
    ) -> Result<(), String> {
        let proc = self.get(plugin, id).ok_or_else(|| format!("There's no process “{id}”."))?;
        if super::lock(&proc.shared.out).exit.is_some()
            || proc.shared.stdin_broken.load(Ordering::Acquire)
        {
            return Err(format!("The process “{id}” has exited."));
        }
        let input = super::lock(&proc.shared.input).clone();
        let input = input.ok_or_else(|| format!("The input of “{id}” is closed."))?;
        if input.frozen() {
            return Err(super::stdin::BUSY.to_owned());
        }
        input.user_from(Some(handle), data).map_err(str::to_owned)
    }

    /// Take back what paired computer handle `handle` queued for the
    /// process and the writer hasn't taken yet.
    pub fn purge_remote(&self, plugin: &str, id: &str, handle: u64) {
        let Some(proc) = self.get(plugin, id) else { return };
        let input = super::lock(&proc.shared.input).clone();
        if let Some(input) = input {
            input.purge(handle);
        }
    }

    /// Queue an answer to the program's query on its reply lane, which the
    /// writer drains before user input. False: dropped (closed, or full).
    #[cfg(all(test, unix))]
    pub fn reply(&self, plugin: &str, id: &str, data: &[u8]) -> bool {
        let Some(proc) = self.get(plugin, id) else { return false };
        reply(&proc.shared, data)
    }

    /// Follow a PTY's screen: the reader publishes while someone does, and
    /// calls `waker` (on its thread) after each screen. `None` for a
    /// process that isn't on a PTY (or isn't there).
    pub fn subscribe(&self, plugin: &str, id: &str, waker: Waker) -> Option<Subscription> {
        let proc = self.get(plugin, id)?;
        Some(Subscription::new(proc.shared.term.clone()?, waker))
    }

    /// The PTY's input-relevant modes ([`hal_remote_proto::term::mode`]
    /// bits), as of the last output its core parsed.
    #[cfg(all(test, unix))]
    pub fn modes(&self, plugin: &str, id: &str) -> Option<u64> {
        Some(self.get(plugin, id)?.shared.term.as_ref()?.modes())
    }

    /// `side`'s preferred size for a PTY (see [`super::size`]); applied if
    /// it's the owner's.
    pub fn size_prefer(&self, plugin: &str, id: &str, side: Side, pref: Pref) {
        self.arbitrate(plugin, id, |a| a.prefer(side, pref));
    }

    /// [`Self::size_prefer`], and the size applied after it (rows, cols):
    /// one lookup, for a window that states its preference every frame.
    pub fn size_prefer_applied(
        &self,
        plugin: &str,
        id: &str,
        side: Side,
        pref: Pref,
    ) -> Option<(u16, u16)> {
        self.arbitrate(plugin, id, |a| {
            a.prefer(side, pref);
            a.applied().map(|a| (a.size.rows, a.size.cols))
        })
        .flatten()
    }

    /// `side` is active on a PTY: its preference wins from now on. Applied
    /// (the PTY resized) before this returns, so its input that follows
    /// is written at its size.
    pub fn size_claim(&self, plugin: &str, id: &str, side: Side) {
        self.arbitrate(plugin, id, |a| a.claim(side));
    }

    /// `side` stopped showing a PTY.
    pub fn size_release(&self, plugin: &str, id: &str, side: Side) {
        self.arbitrate(plugin, id, |a| a.release(side));
    }

    /// The size a PTY's arbiter applied last.
    pub fn size_applied(&self, plugin: &str, id: &str) -> Option<(u16, u16)> {
        let size = self.get(plugin, id)?.shared.term.as_ref()?.applied_size()?;
        Some((size.rows, size.cols))
    }

    fn arbitrate<R>(
        &self,
        plugin: &str,
        id: &str,
        f: impl FnOnce(&mut super::size::SizeArbiter) -> R,
    ) -> Option<R> {
        let proc = self.get(plugin, id)?;
        let term = proc.shared.term.as_ref()?;
        let (result, apply) = term.arbitrate(f);
        if let Some(apply) = apply {
            proc.set_size(apply.size.rows, apply.size.cols);
        }
        Some(result)
    }

    /// A PTY's terminal core, as the rest of the app sees it.
    pub fn term(&self, plugin: &str, id: &str) -> Option<Arc<TermShared>> {
        self.get(plugin, id)?.shared.term.clone()
    }

    /// A clipboard write the PTY's program made, if one is waiting.
    pub fn take_clipboard(&self, key: &Key) -> Option<ClipboardWrite> {
        super::lock(&self.procs).get(key)?.shared.term.as_ref()?.take_clipboard()
    }

    /// The process's serial: a new one under the same id has another.
    pub fn serial(&self, plugin: &str, id: &str) -> Option<u64> {
        Some(self.get(plugin, id)?.shared.serial)
    }

    /// Piped: close stdin (EOF). PTY: send ^D, the terminal's EOF.
    pub fn close_stdin(&self, plugin: &str, id: &str) {
        let Some(proc) = self.get(plugin, id) else { return };
        let input = super::lock(&proc.shared.input).clone();
        if proc.pty {
            if let Some(lanes) = input {
                // Busy: the ^D is dropped, as a key would be.
                lanes.user(&[0x04]).ok();
            }
        } else {
            let taken = super::lock(&proc.shared.input).take();
            if let Some(input) = taken {
                input.close();
            }
        }
    }

    /// The PTY's size as last set (rows, cols), if it's on a PTY.
    pub fn pty_size(&self, plugin: &str, id: &str) -> Option<(u16, u16)> {
        self.get(plugin, id)?.size()
    }

    /// A plugin's own resize (`process-resize`). A terminal's size is its
    /// arbiter's: this is this computer's preference, like its window's.
    pub fn resize(&self, plugin: &str, id: &str, rows: u16, cols: u16) {
        let Some(proc) = self.get(plugin, id) else { return };
        if let Some(term) = &proc.shared.term {
            let cell_px = term.applied_cell_px().unwrap_or((0, 0));
            let pref = super::size::Pref { size: Size { rows, cols }, cell_px, seq: 0 };
            drop(proc);
            self.size_prefer(plugin, id, Side::Local, pref);
            return;
        }
        proc.set_size(rows, cols);
    }

    /// Send `signal`, or by default SIGTERM (and SIGHUP on a PTY, which
    /// interactive shells heed) followed by SIGKILL after a grace period.
    pub fn kill(&self, plugin: &str, id: &str, signal: Option<i32>) {
        let Some(proc) = self.get(plugin, id) else { return };
        match signal {
            Some(signal) => proc.signal(signal),
            None => proc.terminate(),
        }
    }

    /// Drop a process and its output, freeing the id. A process that's still
    /// running is killed first.
    pub fn forget(&self, plugin: &str, id: &str) {
        let proc = self.procs.lock().unwrap().remove(&(plugin.to_owned(), id.to_owned()));
        if let Some(proc) = proc {
            proc.signal(sys::SIGKILL);
        }
    }

    /// Stop and drop every process of `plugin` (gracefully, in the background).
    pub fn kill_plugin(&self, plugin: &str) {
        let mut procs = self.procs.lock().unwrap();
        let keys: Vec<Key> = procs.keys().filter(|(p, _)| p == plugin).cloned().collect();
        for key in keys {
            if let Some(proc) = procs.remove(&key) {
                proc.terminate();
            }
        }
    }

    /// Stop everything, waiting up to `grace` before SIGKILL (app quit).
    pub fn kill_all_blocking(&self, grace: Duration) {
        let procs: Vec<Arc<Proc>> = self.procs.lock().unwrap().drain().map(|(_, p)| p).collect();
        for proc in &procs {
            proc.signal_terminate();
        }
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline
            && procs.iter().any(|p| !p.shared.reaped.load(Ordering::Acquire))
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        for proc in &procs {
            proc.signal(sys::SIGKILL);
        }
    }

    // ---- Restarting in place (see `crate::handoff`) -----------------------------

    pub fn pause_readers(&self, pause: bool) {
        for proc in self.procs.lock().unwrap().values() {
            // Pausing again leaves a parked reader parked.
            if pause && !proc.shared.pause.load(Ordering::Acquire) {
                proc.shared.parked.store(false, Ordering::Release);
            }
            // A restart that didn't happen takes input again.
            if !pause && let Some(input) = super::lock(&proc.shared.input).as_ref() {
                input.thaw();
            }
            proc.shared.pause.store(pause, Ordering::Release);
            proc.shared.wake.wake();
        }
    }

    pub fn readers_parked(&self) -> bool {
        self.procs.lock().unwrap().values().all(|p| {
            p.shared.parked.load(Ordering::Acquire) || p.shared.reader_done.load(Ordering::Acquire)
        })
    }

    /// Describe every process for the next build, saving output buffers in
    /// `dir`, and keep their descriptors open across `exec`. Readers must be
    /// paused and parked.
    pub fn handoff(&self, dir: &std::path::Path) -> std::io::Result<Vec<ProcHandoff>> {
        let procs = self.procs.lock().unwrap();
        // No more input is taken; what's queued gets a moment to be
        // written, then is dropped: never written twice, by both builds.
        let deadline = Instant::now() + INPUT_DRAIN;
        for ((plugin, id), proc) in procs.iter() {
            let input = super::lock(&proc.shared.input).clone();
            if let Some(input) = input {
                input.freeze();
                let dropped = input.drain_user(deadline.saturating_duration_since(Instant::now()));
                if dropped > 0 {
                    log!("[processes] {plugin}/{id}: dropped {dropped} bytes of input at restart");
                }
            }
        }
        let mut out = Vec::new();
        for (n, ((plugin, id), proc)) in procs.iter().enumerate() {
            let ring_file = dir.join(format!("process-{n}.bin"));
            let o = proc.shared.out.lock().unwrap();
            let (data, start, _) = o.ring.read(0, BUFFER_BYTES);
            std::fs::write(&ring_file, &data)?;
            // Stdin goes along only while it's open: once `input` is `None` the writer may
            // have closed it, and its number may be someone else's.
            let in_fd = super::lock(&proc.shared.input).is_some().then_some(proc.in_fd);
            out.push(ProcHandoff {
                plugin: plugin.clone(),
                id: id.clone(),
                serial: proc.shared.serial,
                pid: proc.pid,
                command: proc.command.clone(),
                cwd: proc.cwd.clone(),
                started_at: proc.started_at,
                master_fd: proc.master.as_ref().map(|m| m.as_raw_fd()),
                out_fd: proc.out_fd.as_raw_fd(),
                in_fd,
                ring_start: start,
                ring_file,
                title: o.title.clone(),
                exit: o.exit,
                reaped: *proc.shared.reaped_code.lock().unwrap(),
                term: proc.shared.term.as_ref().map(|term| {
                    let modes = term.modes();
                    TermHandoff { modes, uncertain: term.uncertain() }
                }),
            });
        }
        // Only once nothing can fail: an error above leaves every descriptor
        // close-on-exec, as if this hadn't been called.
        for fd in out.iter().flat_map(ProcHandoff::fds) {
            crate::processes::set_cloexec(fd, false);
        }
        Ok(out)
    }

    /// Take over processes an earlier build handed over.
    pub fn adopt(&self, handed: Vec<ProcHandoff>) {
        // Ring files are read, and processes poked, with the registry unlocked.
        for h in handed {
            let serial = h.serial;
            self.serial.fetch_max(serial + 1, Ordering::Relaxed);
            let data = std::fs::read(&h.ring_file).unwrap_or_default();
            let _ = std::fs::remove_file(&h.ring_file);
            let key: Key = (h.plugin.clone(), h.id.clone());
            match adopt_one(key.clone(), h, data, &self.palette(), self.notify.clone()) {
                Ok(proc) => {
                    let proc = Arc::new(proc);
                    super::lock(&self.procs).insert(key, proc.clone());
                    proc.shared.poke();
                }
                Err(err) => log!("[processes] couldn't take over {}/{}: {err}", key.0, key.1),
            }
        }
    }

    /// The process's state for the event pump; re-arms its notifications.
    pub fn take_status(&self, key: &Key) -> Option<Status> {
        let proc = self.procs.lock().unwrap().get(key).cloned()?;
        // Clear first: output arriving after this read pokes again.
        proc.shared.poked.store(false, Ordering::Release);
        let out = proc.shared.out.lock().unwrap();
        Some(Status {
            serial: proc.shared.serial,
            end: out.ring.end(),
            title: out.title.clone(),
            exit: out.exit,
        })
    }
}

impl Proc {
    fn info(&self, id: String) -> t::ProcessInfo {
        let out = self.shared.out.lock().unwrap();
        t::ProcessInfo {
            id,
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            pty: self.pty,
            running: out.exit.is_none(),
            exit_code: out.exit.flatten(),
            output_len: out.ring.end(),
            started_at: self.started_at,
        }
    }

    /// Signal the process group (and a PTY's foreground job, which job
    /// control puts in a group of its own), including background jobs left
    /// after the process itself exited: it isn't reaped while they're
    /// around. Never after it was reaped, since its pid may belong to
    /// someone else by then.
    fn signal(&self, signal: i32) {
        // Held while signalling: the waiter reaps under it.
        let reaped = self.shared.reaped_code.lock().unwrap();
        if reaped.is_some() {
            return;
        }
        #[cfg(unix)]
        if let Some(master) = &self.master {
            // SAFETY: plain syscall on a descriptor we own.
            let fg = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
            if fg > 0 && fg != self.pid {
                let _ = sys::kill(fg, signal, true);
            }
        }
        let _ = sys::kill(self.pid, signal, true);
        if matches!(signal, sys::SIGHUP | sys::SIGINT | sys::SIGTERM | sys::SIGKILL) {
            let (lock, cvar) = &self.shared.signalled;
            *super::lock(lock) = true;
            cvar.notify_one();
        }
    }

    /// Resize its PTY, if it's on one.
    fn set_size(&self, rows: u16, cols: u16) {
        #[cfg(unix)]
        if let Some(master) = &self.master {
            set_winsize(master.as_raw_fd(), rows, cols);
        }
        #[cfg(windows)]
        if self.pty {
            *super::lock(&self.size) = (rows, cols);
            sys::resize_console(self.pid, rows, cols);
        }
    }

    /// Its PTY's size as last set (rows, cols), if it's on one.
    fn size(&self) -> Option<(u16, u16)> {
        #[cfg(unix)]
        return winsize_of(self.master.as_ref()?.as_raw_fd());
        #[cfg(windows)]
        return self.pty.then(|| *super::lock(&self.size));
    }

    fn signal_terminate(&self) {
        if self.pty {
            self.signal(sys::SIGHUP);
        }
        self.signal(sys::SIGTERM);
    }

    /// SIGTERM now, SIGKILL if it's still around after the grace period.
    fn terminate(self: &Arc<Self>) {
        if self.shared.reaped.load(Ordering::Acquire) {
            return;
        }
        self.signal_terminate();
        let proc = self.clone();
        let _ = std::thread::Builder::new().name("process-kill".into()).spawn(move || {
            let deadline = std::time::Instant::now() + KILL_GRACE;
            while std::time::Instant::now() < deadline {
                if proc.shared.reaped.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            proc.signal(sys::SIGKILL);
        });
    }
}

// ---- Starting ------------------------------------------------------------------------

fn start(
    key: Key,
    serial: u64,
    opts: &t::SpawnOptions,
    palette: &Palette,
    notify: Notifier,
) -> Result<Proc, String> {
    let command = if opts.command.is_empty() { default_shell() } else { opts.command.clone() };
    let cwd = if opts.cwd.is_empty() {
        crate::locations::home().unwrap_or_else(|| PathBuf::from("/"))
    } else {
        PathBuf::from(&opts.cwd)
    };
    if !cwd.is_dir() {
        return Err(format!("The folder {} doesn't exist.", cwd.display()));
    }

    // The app's own environment already carries the login shell's PATH (see
    // `inherit_login_shell_path`, run at startup).
    #[cfg(unix)]
    let mut cmd = Command::new(&command[0]);
    #[cfg(unix)]
    cmd.args(&command[1..]);
    #[cfg(windows)]
    let mut cmd = Command::new(sys::program(&command[0]));
    // ConPTY quotes a terminal's arguments itself, from `cmd`'s.
    #[cfg(windows)]
    if opts.pty.is_some() {
        cmd.args(&command[1..]);
    } else {
        sys::add_args(&mut cmd, &command[0], &command[1..]);
    }
    cmd.current_dir(&cwd);
    if opts.pty.is_some() {
        cmd.env("TERM", "xterm-256color").env("COLORTERM", "truecolor");
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            // Launched from Finder there's no locale; shells then mangle UTF-8.
            cmd.env("LANG", "en_US.UTF-8");
        }
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }

    let describe = |err: std::io::Error| format!("Couldn't start {}: {err}", command[0]);
    let wake = Arc::new(Wake::new().map_err(describe)?);
    let term = opts.pty.map(|_| Arc::new(TermShared::with_wake(wake.clone())));
    let core =
        opts.pty.map(|(rows, cols)| NewCore::new(TermCore::new(Size { rows, cols }, palette)));
    let shared = Arc::new(Shared {
        key,
        serial,
        out: Mutex::new(Output {
            ring: Ring::new(BUFFER_BYTES),
            titles: TitleScanner::default(),
            title: String::new(),
            exit: None,
        }),
        poked: AtomicBool::new(false),
        reaped: AtomicBool::new(false),
        reaped_code: Mutex::new(None),
        signalled: (Mutex::new(false), Condvar::new()),
        #[cfg(test)]
        group_wait_wakeups: AtomicU64::new(0),
        pause: AtomicBool::new(false),
        parked: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        wake,
        stdin_broken: AtomicBool::new(false),
        input: Mutex::new(None),
        term,
        notify,
    });

    // Tracked by pid from here on (so a later build can take it over).
    let (pid, output, input, master) = spawn(cmd, opts.pty).map_err(describe)?;
    let started_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let program = command[0].clone();
    let describe = |err: std::io::Error| format!("Couldn't start {program}: {err}");
    run(
        Proc {
            command,
            cwd: cwd.display().to_string(),
            started_at,
            pid,
            out_fd: output.try_clone().map_err(describe)?.into(),
            in_fd: input.as_raw_fd(),
            pty: opts.pty.is_some(),
            #[cfg(windows)]
            size: Mutex::new(opts.pty.unwrap_or((24, 80))),
            master,
            shared,
        },
        output,
        Some(input),
        None,
        core,
    )
    .map_err(describe)
}

/// A terminal's shell when the plugin names none: the user's login shell.
#[cfg(unix)]
fn default_shell() -> Vec<String> {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        // A Linux server may have no zsh (and a service no SHELL).
        .unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" }.into());
    vec![shell, "-l".into()]
}

/// On Windows, PowerShell.
#[cfg(windows)]
fn default_shell() -> Vec<String> {
    vec![sys::default_shell()]
}

/// Start `cmd`, on a new PTY of `pty`'s size or with piped stdio (stdout and
/// stderr on one pipe): its pid, its output and input, and the PTY's master.
#[cfg(unix)]
#[expect(clippy::cast_possible_wrap, reason = "process ids fit in 31 bits")]
fn spawn(
    mut cmd: Command,
    pty: Option<(u16, u16)>,
) -> std::io::Result<(i32, std::fs::File, std::fs::File, Option<OwnedFd>)> {
    use std::{os::unix::process::CommandExt as _, process::Stdio};
    Ok(match pty {
        Some((rows, cols)) => {
            let (master, slave) = open_pty(rows, cols)?;
            cmd.stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave));
            // A session of its own, with the PTY (now stdin) as its
            // controlling terminal; its pgid is its pid.
            let take_terminal = || {
                // SAFETY: `setsid` takes no pointers and is async-signal-safe.
                if unsafe { libc::setsid() } == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                // SAFETY: `TIOCSCTTY` takes an integer argument, not a pointer;
                // `ioctl` is async-signal-safe.
                if unsafe { libc::ioctl(0, TIOCSCTTY as _, 0) } == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            };
            // SAFETY: the closure makes only async-signal-safe calls between
            // fork and exec, and doesn't allocate.
            unsafe { cmd.pre_exec(take_terminal) };
            let child = cmd.spawn()?;
            // Drop our copies of the slave so reads see EOF at the end.
            drop(cmd);
            let reader = std::fs::File::from(master.try_clone()?);
            let writer = std::fs::File::from(master.try_clone()?);
            (child.id() as i32, reader, writer, Some(master))
        }
        None => {
            // stdout and stderr share one pipe: one stream, in order.
            let (reader, writer) = std::io::pipe()?;
            cmd.stdin(Stdio::piped()).stdout(writer.try_clone()?).stderr(writer).process_group(0);
            let mut child = cmd.spawn()?;
            drop(cmd);
            let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
            (
                child.id() as i32,
                std::fs::File::from(OwnedFd::from(reader)),
                std::fs::File::from(OwnedFd::from(stdin)),
                None,
            )
        }
    })
}

/// On Windows a terminal runs on a pseudoconsole (see `conpty`). Either
/// way it's in a job of its own (see `sys::track`), so stopping it ends
/// everything it started.
#[cfg(windows)]
fn spawn(
    mut cmd: Command,
    pty: Option<(u16, u16)>,
) -> std::io::Result<(i32, std::fs::File, std::fs::File, Option<OwnedFd>)> {
    use std::{
        os::windows::io::AsHandle as _, os::windows::process::CommandExt as _, process::Stdio,
    };
    if let Some((rows, cols)) = pty {
        let (pid, output, input) = super::conpty::spawn(&cmd, rows, cols)?;
        return Ok((pid, output, input, None));
    }
    // stdout and stderr share one pipe: one stream, in order.
    let (reader, writer) = std::io::pipe()?;
    cmd.stdin(Stdio::piped())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .creation_flags(sys::CREATION_FLAGS);
    let mut child = cmd.spawn()?;
    drop(cmd);
    let process = child.as_handle().try_clone_to_owned()?;
    if let Err(err) = sys::track(process, child.id(), None, None) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
    #[expect(clippy::cast_possible_wrap, reason = "process ids fit in 31 bits")]
    let pid = child.id() as i32;
    Ok((
        pid,
        std::fs::File::from(OwnedFd::from(reader)),
        std::fs::File::from(OwnedFd::from(stdin)),
        None,
    ))
}

/// Take over a process an earlier build of the app handed over.
fn adopt_one(
    key: Key,
    h: ProcHandoff,
    data: Vec<u8>,
    palette: &Palette,
    notify: Notifier,
) -> std::io::Result<Proc> {
    // SAFETY: the handoff passed these descriptors to us, open, and nothing
    // else in this process uses them: the last build kept each one open while
    // it was listed (see `Proc::out_fd`, `Proc::in_fd`), so no two share a number.
    let (output, input, master) = unsafe {
        (
            std::fs::File::from_raw_fd(h.out_fd),
            h.in_fd.map(|fd| std::fs::File::from_raw_fd(fd)),
            h.master_fd.map(|fd| OwnedFd::from_raw_fd(fd)),
        )
    };
    for fd in h.fds() {
        crate::processes::set_cloexec(fd, true);
    }
    let mut ring = Ring::new(BUFFER_BYTES);
    ring.restore(h.ring_start, &data);
    let wake = Arc::new(Wake::new()?);
    let (term, core) = match &master {
        Some(master) => {
            let (rows, cols) = winsize_of(master.as_raw_fd()).unwrap_or((24, 80));
            // Rebuilt from what's buffered by its reader, not here: a full
            // ring takes tens of milliseconds to parse.
            let core = NewCore {
                core: TermCore::new(Size { rows, cols }, palette),
                replay: Some(Replay { data, term: h.term }),
            };
            (Some(Arc::new(TermShared::with_wake(wake.clone()))), Some(core))
        }
        None => (None, None),
    };
    let shared = Arc::new(Shared {
        key,
        serial: h.serial,
        out: Mutex::new(Output {
            ring,
            titles: TitleScanner::default(),
            title: h.title,
            exit: h.exit,
        }),
        poked: AtomicBool::new(false),
        reaped: AtomicBool::new(h.reaped.is_some()),
        reaped_code: Mutex::new(h.reaped),
        signalled: (Mutex::new(false), Condvar::new()),
        #[cfg(test)]
        group_wait_wakeups: AtomicU64::new(0),
        pause: AtomicBool::new(false),
        parked: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        wake,
        stdin_broken: AtomicBool::new(false),
        input: Mutex::new(None),
        term,
        notify,
    });
    run(
        Proc {
            command: h.command,
            cwd: h.cwd,
            started_at: h.started_at,
            pid: h.pid,
            out_fd: output.try_clone()?.into(),
            in_fd: h.in_fd.unwrap_or(-1),
            pty: master.is_some(),
            #[cfg(windows)]
            size: Mutex::new((24, 80)),
            master,
            shared,
        },
        output,
        input,
        h.reaped,
        core,
    )
}

/// Start the reader, writer and waiter threads for a process. `reaped`: it
/// was already waited for (by an earlier build), with this code.
/// `input`: stdin, `None` if it was closed already. `core`: a PTY's
/// terminal core, which the reader takes.
/// A PTY's terminal core for its reader, and what to rebuild it from first.
struct NewCore {
    core: TermCore,
    /// After a restart in place: the output buffer and the modes the last
    /// build's core had.
    replay: Option<Replay>,
}

struct Replay {
    data: Vec<u8>,
    term: Option<TermHandoff>,
}

impl NewCore {
    fn new(core: TermCore) -> Self {
        NewCore { core, replay: None }
    }

    /// Until the reader has rebuilt it: the last build's modes, and unsure
    /// of the screen (paste and the mouse wait).
    fn announce(&self, shared: &TermShared) {
        match &self.replay {
            Some(replay) => {
                shared.set_modes(replay.term.map_or(0, |t| t.modes));
                shared.set_uncertain(true);
            }
            None => {
                shared.set_modes(self.core.modes());
                shared.set_uncertain(self.core.uncertain());
            }
        }
    }

    /// On the reader's thread: replayed (with no effects: those queries
    /// were answered, that clipboard written, by the last build), the
    /// modes restored, and said.
    fn build(self, shared: &Arc<TermShared>) -> ReaderTerm {
        let mut core = self.core;
        if let Some(replay) = self.replay {
            core.feed(&replay.data, false);
            if let Some(term) = replay.term {
                let alt = term.modes & hal_remote_proto::term::mode::ALT_SCREEN != 0;
                core.restore_modes(term.modes, alt);
                if term.uncertain {
                    core.keep_uncertain();
                }
            }
        }
        shared.set_modes(core.modes());
        shared.set_uncertain(core.uncertain());
        ReaderTerm::new(core, shared.clone())
    }
}

fn run(
    proc: Proc,
    output: std::fs::File,
    input: Option<std::fs::File>,
    reaped: Option<Option<i32>>,
    core: Option<NewCore>,
) -> std::io::Result<Proc> {
    let is_pty = proc.pty;
    // The writer (and its reply lane) first: the core answers queries from
    // the first output on.
    if let Some(input) = input {
        let lanes = Arc::new(Stdin::new(is_pty.then_some(USER_LANE)));
        let writer = lanes.clone();
        let writer_shared = proc.shared.clone();
        std::thread::Builder::new().name("process-in".into()).spawn(move || {
            // Keeps `input` open until the lanes close, even after a failed write: a
            // handoff passes its number on while `Shared::input` is `Some` (see `Proc::in_fd`).
            writer.write_loop(input, &writer_shared.stdin_broken);
        })?;
        *super::lock(&proc.shared.input) = Some(lanes);
    }
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let reader_shared = proc.shared.clone();
    let reader_core = match (core, &proc.shared.term) {
        (Some(core), Some(shared)) => {
            core.announce(shared);
            Some((core, shared.clone()))
        }
        _ => None,
    };
    #[cfg(unix)]
    let (fd, output) = (output.as_raw_fd(), output);
    #[cfg(windows)]
    let (fd, output) = (-1, proc.shared.wake.pump(output)?);
    std::thread::Builder::new().name("process-out".into()).spawn(move || {
        let reader_term = reader_core.map(|(core, shared)| core.build(&shared));
        read_output(output, fd, is_pty, &reader_shared, &done_tx, reader_term);
    })?;

    let waiter_shared = proc.shared.clone();
    let pid = proc.pid;
    if reaped.is_none() {
        // Listed so a launch after a crash ends it (it leads its own group).
        crate::live::register_group(pid);
    }
    std::thread::Builder::new().name("process-wait".into()).spawn(move || {
        let (code, zombie) = match reaped {
            Some(code) => (code, false),
            // Not reaped yet: the leader stays a zombie, so its pid (the
            // group's id) can't be reused while the group is signalled.
            None => match wait_exit(pid) {
                Ended::Zombie(code) => (code, true),
                // Reaped already, by someone else: its pid may be anyone's
                // now, so it's never signalled again.
                Ended::Gone => {
                    *waiter_shared.reaped_code.lock().unwrap() = Some(None);
                    waiter_shared.reaped.store(true, Ordering::Release);
                    crate::live::unregister(pid);
                    (None, false)
                }
            },
        };
        // Nothing else will write to a pseudoconsole, which holds the output
        // open until it's closed: close it, so the reader sees the end.
        #[cfg(windows)]
        if zombie && !group_has_others(pid, &mut None) {
            sys::close_console(pid);
        }
        // Let the reader catch the last output first, unless something
        // (a background job) keeps the stream open.
        let _ = done_rx.recv_timeout(DRAIN_WAIT);
        let mut out = waiter_shared.out.lock().unwrap();
        if out.exit.is_none() {
            out.exit = Some(code);
            drop(out);
            waiter_shared.poke();
        }
        if zombie {
            // Background jobs it left keep the group: forgetting, killing
            // or quitting still ends them. Reap once they're gone: soon
            // after a signal to end them (quitting waits for it).
            let mut fast_until: Option<Instant> = None;
            let mut next_check = Instant::now();
            // The member found last time, checked first next time.
            let mut member = None;
            let (lock, cvar) = &waiter_shared.signalled;
            loop {
                #[cfg(test)]
                waiter_shared.group_wait_wakeups.fetch_add(1, Ordering::Relaxed);
                let now = Instant::now();
                {
                    let mut signalled = super::lock(lock);
                    if std::mem::replace(&mut *signalled, false) {
                        fast_until = Some(now + GROUP_FAST_FOR);
                    }
                }
                let fast = fast_until.is_some_and(|until| now < until);
                if fast || now >= next_check {
                    if !group_has_others(pid, &mut member) {
                        break;
                    }
                    next_check = now + GROUP_POLL;
                }
                let wait = if fast {
                    GROUP_TICK
                } else {
                    next_check.saturating_duration_since(Instant::now())
                };
                if !wait.is_zero() {
                    let signalled = super::lock(lock);
                    if !*signalled {
                        cvar.wait_timeout(signalled, wait).ok();
                    }
                }
            }
            // Under the lock `signal` holds: nothing signals the group's id
            // once it's free.
            let mut reaped = waiter_shared.reaped_code.lock().unwrap();
            reap(pid);
            *reaped = Some(code);
            waiter_shared.reaped.store(true, Ordering::Release);
            drop(reaped);
            crate::live::unregister(pid);
        }
    })?;
    Ok(proc)
}

/// How often the group of a process that exited is checked for what's left.
#[cfg(not(test))]
const GROUP_POLL: Duration = Duration::from_millis(250);
/// Slow in tests, so a test can tell a signal's fast reaping from this poll
/// even on a loaded machine.
#[cfg(test)]
const GROUP_POLL: Duration = Duration::from_secs(2);
/// How often it's checked for a while after it was signalled to end.
const GROUP_TICK: Duration = Duration::from_millis(10);
const GROUP_FAST_FOR: Duration = Duration::from_secs(3);

/// How a child ended, as `wait_exit` saw it.
#[derive(Debug, PartialEq)]
enum Ended {
    /// It exited (its code; `None` if killed by a signal) and is a zombie
    /// until reaped, holding its pid.
    Zombie(Option<i32>),
    /// It can't be waited for: not our child, or reaped already.
    Gone,
}

/// Wait for a child by pid to exit, without reaping it.
#[cfg(unix)]
fn wait_exit(pid: i32) -> Ended {
    let Ok(id) = libc::id_t::try_from(pid) else { return Ended::Gone };
    loop {
        // SAFETY: `siginfo_t` is a plain C struct, valid zeroed.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: plain syscall; `info` is a valid out-pointer.
        let rc = unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if rc == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if rc == -1 {
            return Ended::Gone;
        }
        return Ended::Zombie((info.si_code == libc::CLD_EXITED).then(|| exit_status(&info)));
    }
}

/// On Windows the process handle we keep holds the pid, as a zombie would.
/// A process its job was terminated with ([`sys::KILLED`]) has no code, as
/// one a signal ended.
#[cfg(windows)]
fn wait_exit(pid: i32) -> Ended {
    #[expect(clippy::cast_possible_wrap, reason = "NTSTATUS codes read as negative")]
    let killed = sys::KILLED as i32;
    sys::wait_exit(pid).map_or(Ended::Gone, |code| Ended::Zombie((code != killed).then_some(code)))
}

#[cfg(target_os = "macos")]
fn exit_status(info: &libc::siginfo_t) -> i32 {
    info.si_status
}

#[cfg(all(unix, not(target_os = "macos")))]
fn exit_status(info: &libc::siginfo_t) -> i32 {
    // SAFETY: `waitid` filled it in for a child's exit (`CLD_EXITED`).
    unsafe { info.si_status() }
}

/// Reap a child that has exited (see `wait_exit`).
fn reap(pid: i32) {
    sys::wait(pid);
}

/// Whether process group `pgid` has members other than its leader (pid
/// `pgid`, a zombie by now): background jobs it left.
#[cfg(target_os = "macos")]
fn group_has_others(pgid: i32, _member: &mut Option<i32>) -> bool {
    // `<sys/proc_info.h>`: list a process group's members.
    const PROC_PGRP_ONLY: u32 = 2;
    let mut pids = [0 as libc::pid_t; 32];
    let Ok(group) = u32::try_from(pgid) else { return false };
    let size = i32::try_from(std::mem::size_of_val(&pids)).unwrap_or(0);
    // SAFETY: the buffer is valid for writes of `size` bytes.
    let bytes =
        unsafe { libc::proc_listpids(PROC_PGRP_ONLY, group, pids.as_mut_ptr().cast(), size) };
    let count = usize::try_from(bytes).unwrap_or(0) / std::mem::size_of::<libc::pid_t>();
    pids[..count.min(pids.len())].iter().any(|&p| p != 0 && p != pgid)
}

/// Whether process group `pgid` has members other than its leader: on
/// Linux, a live process in `/proc` whose `stat` names that group. Polled
/// from the process's waiter thread while the group has jobs left, so the
/// member found last time (`member`) is checked first: one file read while
/// it lives, a scan of `/proc` only once it's gone. (A pid reused since
/// can't pass for a member: the group's id stays taken while its leader is
/// a zombie.)
#[cfg(target_os = "linux")]
fn group_has_others(pgid: i32, member: &mut Option<i32>) -> bool {
    let is_member = |pid: i32| {
        pid != pgid
            && std::fs::read(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat_member(&stat))
                // A zombie can't be signalled or hold anything: not a job.
                .is_some_and(|(state, group)| group == pgid && !matches!(state, b'Z' | b'X'))
    };
    if member.is_some_and(is_member) {
        return true;
    }
    let found = std::fs::read_dir("/proc").ok().and_then(|entries| {
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .find(|&pid| is_member(pid))
    });
    *member = found;
    found.is_some()
}

/// The state and process group in a `/proc/<pid>/stat` line: the first and
/// third fields after the command, which is in parentheses and may hold
/// spaces, `)` and bytes that aren't UTF-8.
#[cfg(target_os = "linux")]
fn stat_member(stat: &[u8]) -> Option<(u8, i32)> {
    let after_command = &stat[stat.iter().rposition(|&b| b == b')')? + 1..];
    let mut fields = std::str::from_utf8(after_command).ok()?.split_whitespace();
    let state = fields.next()?.bytes().next()?;
    // Past the parent's pid.
    let group = fields.nth(1)?.parse().ok()?;
    Some((state, group))
}

/// On Windows: whether its job has processes left.
#[cfg(windows)]
fn group_has_others(pid: i32, _member: &mut Option<i32>) -> bool {
    sys::job_has_others(pid)
}

/// Elsewhere a group's members can't be listed: reap right away.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn group_has_others(_pgid: i32, _member: &mut Option<i32>) -> bool {
    false
}

/// Queue a reply on the process's reply lane.
fn reply(shared: &Shared, data: &[u8]) -> bool {
    let input = super::lock(&shared.input).clone();
    input.is_some_and(|input| input.reply(data))
}

/// Read the output, `fd` (polled beside the wake on Unix), until it ends.
fn read_output(
    mut output: impl std::io::Read,
    fd: RawFd,
    is_pty: bool,
    shared: &Shared,
    done: &mpsc::Sender<()>,
    mut term: Option<ReaderTerm>,
) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut publish_in = None;
    // Answers are being dropped (logged once a run).
    let mut dropping = false;
    loop {
        // A handoff stops the reader between reads (see `Registry::handoff`).
        if shared.pause.load(Ordering::Acquire) {
            shared.parked.store(true, Ordering::Release);
            while shared.pause.load(Ordering::Acquire) {
                // Lifting the pause wakes it (`Registry::pause_readers`).
                shared.wake.wait();
                shared.wake.drain();
            }
            shared.parked.store(false, Ordering::Release);
            // What the main thread asked meanwhile had its wake drained:
            // wake once more, so it's applied (and published) below.
            shared.wake.wake();
        }
        // Quiet output is waited on for as long as it's quiet: whatever else
        // needs the reader wakes it.
        let timeout = term.as_ref().and_then(|t| t.timeout(publish_in));
        let (readable, woken) = match poll_two(fd, &shared.wake, timeout) {
            Ok(ready) => ready,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if woken {
            // Before the inbox, so a wake for anything asked after stays.
            shared.wake.drain();
            if let Some(term) = &mut term {
                term.apply_inbox();
            }
        }
        if readable && !shared.pause.load(Ordering::Acquire) {
            match output.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let data = &buf[..n];
                    if let Some(term) = &mut term {
                        let replies = term.feed(data);
                        if !replies.is_empty() {
                            let sent = reply(shared, &replies);
                            // Once per run of dropped answers, not per read.
                            if !sent && !dropping {
                                log!(
                                    "[processes] dropping a terminal's answers: its input is full"
                                );
                            }
                            dropping = !sent;
                        }
                    }
                    let mut out = super::lock(&shared.out);
                    out.ring.push(data);
                    if is_pty && let Some(title) = out.titles.feed(data) {
                        out.title = title;
                    }
                    drop(out);
                    shared.poke();
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                // A PTY reports EIO once every slave is closed.
                Err(_) => break,
            }
        }
        if let Some(term) = &mut term {
            let now = Instant::now();
            publish_in = term.maybe_publish(now);
            if term.flush_clipboard(now) {
                shared.poke();
            }
        }
    }
    if let Some(term) = &mut term {
        // The final screen, for whoever follows now or attaches later.
        term.publish_final();
        if term.flush_clipboard(Instant::now()) {
            shared.poke();
        }
    }
    shared.reader_done.store(true, Ordering::Release);
    let _ = done.send(());
}

/// Waits up to `timeout` (`None`: for as long as it takes) for `fd`
/// (output) or `wake` to be readable. Returns which are (EOF and errors
/// count as readable).
#[cfg(unix)]
fn poll_two(fd: RawFd, wake: &Wake, timeout: Option<Duration>) -> std::io::Result<(bool, bool)> {
    let mut fds = [
        libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.fd(), events: libc::POLLIN, revents: 0 },
    ];
    let ms = timeout.map_or(-1, |t| i32::try_from(t.as_millis()).unwrap_or(i32::MAX));
    // SAFETY: two valid pollfds.
    match unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) } {
        -1 => Err(std::io::Error::last_os_error()),
        0 => Ok((false, false)),
        _ => Ok((fds[0].revents != 0, fds[1].revents != 0)),
    }
}

/// On Windows the output comes through the wake (see `Wake::pump`).
#[cfg(windows)]
#[expect(clippy::unnecessary_wraps, reason = "as on Unix")]
fn poll_two(_fd: RawFd, wake: &Wake, timeout: Option<Duration>) -> std::io::Result<(bool, bool)> {
    Ok(wake.poll(timeout))
}

/// A new PTY pair at the given size. Both ends are close-on-exec, so only
/// the child's stdio (dup'ed) holds the slave.
#[cfg(unix)]
fn open_pty(rows: u16, cols: u16) -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave): (libc::c_int, libc::c_int) = (-1, -1);
    let mut size = winsize(rows, cols);
    // SAFETY: valid out-pointers; the fds are owned right after.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openpty` succeeded, so `master` is an open descriptor that
    // nothing else owns.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    // SAFETY: as for `master`.
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    for fd in [&master, &slave] {
        // SAFETY: `F_SETFD` on a descriptor we own; it takes an integer flag.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((master, slave))
}

#[cfg(unix)]
fn winsize(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 }
}

/// A PTY's size (rows, cols), if it has one.
#[cfg(unix)]
fn winsize_of(fd: libc::c_int) -> Option<(u16, u16)> {
    let mut size = winsize(0, 0);
    // SAFETY: TIOCGWINSZ writes a winsize into a valid pointer.
    let rc = unsafe { libc::ioctl(fd, TIOCGWINSZ as _, &mut size) };
    (rc == 0 && size.ws_row > 0 && size.ws_col > 0).then_some((size.ws_row, size.ws_col))
}

#[cfg(unix)]
fn set_winsize(fd: libc::c_int, rows: u16, cols: u16) {
    let size = winsize(rows, cols);
    // SAFETY: TIOCSWINSZ reads a winsize; the kernel signals SIGWINCH.
    unsafe { libc::ioctl(fd, TIOCSWINSZ as _, &size) };
}

#[cfg(windows)]
fn winsize_of(_fd: RawFd) -> Option<(u16, u16)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn registry() -> (Registry, Arc<Mutex<Vec<Key>>>) {
        let pokes = Arc::new(Mutex::new(Vec::new()));
        let log = pokes.clone();
        let registry =
            Registry::new(Arc::new(move |key: &Key| log.lock().unwrap().push(key.clone())));
        (registry, pokes)
    }

    fn opts(command: &[&str], pty: Option<(u16, u16)>) -> t::SpawnOptions {
        t::SpawnOptions {
            command: command.iter().map(|s| s.to_string()).collect(),
            cwd: std::env::temp_dir().display().to_string(),
            env: vec![("HAL_TEST_VAR".into(), "from-env".into())],
            pty,
        }
    }

    /// Wait for the process to exit; returns its info.
    fn wait_exit(r: &Registry, plugin: &str, id: &str) -> t::ProcessInfo {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let info = r.info(plugin, id).expect("process exists");
            if !info.running {
                return info;
            }
            assert!(Instant::now() < deadline, "process {id} didn't exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// [`wait_exit`], then waits for the reader to have read the last
    /// output: an exit is reported at most `DRAIN_WAIT` after it happened,
    /// read or not, and under load the reader can take longer.
    fn wait_drained(r: &Registry, plugin: &str, id: &str) -> t::ProcessInfo {
        wait_exit(r, plugin, id);
        let shared = r.get(plugin, id).expect("process exists").shared.clone();
        eventually("the output's end", || shared.reader_done.load(Ordering::Acquire));
        r.info(plugin, id).expect("process exists")
    }

    /// A program that exits at once, everywhere (`true` isn't on Windows' PATH).
    const TRUE: &[&str] = &["sh", "-c", "true"];

    fn all_output(r: &Registry, plugin: &str, id: &str) -> String {
        let chunk = r.read(plugin, id, 0, usize::MAX).unwrap();
        String::from_utf8_lossy(&chunk.data).into_owned()
    }

    #[test]
    fn piped_echo_merges_stderr_and_reports_exit() {
        let (r, pokes) = registry();
        r.spawn(
            "p",
            "e",
            opts(&["sh", "-c", "echo out $HAL_TEST_VAR; echo err >&2; exit 3"], None),
        )
        .unwrap();
        let info = wait_drained(&r, "p", "e");
        assert_eq!(info.exit_code, Some(3));
        assert!(!info.pty);
        let out = all_output(&r, "p", "e");
        assert!(out.contains("out from-env\n"), "{out:?}");
        assert!(out.contains("err\n"), "{out:?}");
        assert_eq!(info.output_len, out.len() as u64);
        assert!(pokes.lock().unwrap().iter().any(|k| k == &("p".to_owned(), "e".to_owned())));
        // The pump reads it and re-arms.
        let status = r.take_status(&("p".into(), "e".into())).unwrap();
        assert_eq!(status.exit, Some(Some(3)));
        assert_eq!(status.end, out.len() as u64);
    }

    #[cfg(unix)]
    /// A process forgotten (a closed terminal tab) or killed with its
    /// plugin takes its writer thread, stdin and output with it: open and
    /// close many, and none is left behind.
    #[test]
    fn forgotten_processes_leave_no_writer_behind() {
        let (r, _) = registry();
        let mut lanes = Vec::new();
        // Enough to see each one freed, few enough to stay well under a
        // process's file limit while other tests run.
        for n in 0..40 {
            let id = format!("t{n}");
            r.spawn("p", &id, opts(&["sleep", "100"], Some((24, 80))))
                .unwrap_or_else(|e| panic!("terminal {n}: {e}"));
            let proc = r.get("p", &id).unwrap();
            let input = proc.shared.input.lock().unwrap().clone().unwrap();
            lanes.push((Arc::downgrade(&input), Arc::downgrade(&proc.shared)));
            drop((proc, input));
            // The last few go with their plugin.
            if n < 35 {
                r.forget("p", &id);
            }
        }
        r.kill_plugin("p");
        let deadline = Instant::now() + Duration::from_secs(20);
        while lanes.iter().any(|(input, shared)| input.strong_count() + shared.strong_count() > 0) {
            assert!(Instant::now() < deadline, "a process's writer or output outlived it");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    /// A restart in place: one registry hands a live process to another (in
    /// the app, the next build after `exec`), which keeps its pid, output and
    /// input.
    #[test]
    fn handoff_and_adopt_keep_the_process() {
        let (old, _) = registry();
        old.spawn("p", "cat", opts(&["cat"], None)).unwrap();
        old.write("p", "cat", b"before\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while all_output(&old, "p", "cat") != "before\n" {
            assert!(Instant::now() < deadline, "no output");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = old.list_all()[0].pid;

        old.pause_readers(true);
        while !old.readers_parked() {
            assert!(Instant::now() < deadline, "reader didn't pause");
            std::thread::sleep(Duration::from_millis(5));
        }
        let dir = std::env::temp_dir().join(format!("hal-handoff-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let handed = old.handoff(&dir).unwrap();
        // The old build is gone without closing anything (`exec` runs no destructors).
        #[expect(clippy::mem_forget, reason = "stands in for `exec`, which runs no destructors")]
        std::mem::forget(old);

        let (new, _) = registry();
        new.adopt(handed);
        assert_eq!(new.list_all()[0].pid, pid);
        assert_eq!(all_output(&new, "p", "cat"), "before\n");
        new.write("p", "cat", b"after\n").unwrap();
        new.close_stdin("p", "cat");
        // Its exit is seen. (Not its code: unlike after a real `exec`, the old
        // registry's waiter thread is still alive here and may reap it first.)
        wait_drained(&new, "p", "cat");
        assert_eq!(all_output(&new, "p", "cat"), "before\nafter\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    /// A process that has exited (a terminal tab after `exit`) doesn't hold a
    /// restart up, and what's handed over is still open.
    #[test]
    fn exited_processes_count_as_parked_and_hand_over_open_descriptors() {
        let (old, _) = registry();
        old.spawn("p", "done", opts(&["true"], None)).unwrap();
        old.spawn("p", "closed", opts(&["cat"], None)).unwrap();
        old.close_stdin("p", "closed");
        wait_exit(&old, "p", "done");
        wait_exit(&old, "p", "closed");

        old.pause_readers(true);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !old.readers_parked() {
            assert!(Instant::now() < deadline, "an ended reader holds the handoff up");
            std::thread::sleep(Duration::from_millis(5));
        }
        let dir = std::env::temp_dir().join(format!("hal-handoff-exited-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let handed = old.handoff(&dir).unwrap();
        // SAFETY: F_GETFD only reads a descriptor's flags.
        let is_open = |fd: RawFd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
        for h in &handed {
            assert!(is_open(h.out_fd), "{}: output descriptor closed", h.id);
            assert!(h.in_fd.is_none_or(is_open), "{}: input descriptor closed", h.id);
        }
        let closed = handed.iter().find(|h| h.id == "closed").unwrap();
        assert_eq!(closed.in_fd, None, "closed stdin isn't handed over");
        let done = handed.iter().find(|h| h.id == "done").unwrap();
        assert!(done.in_fd.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoffs_from_earlier_builds_still_read() {
        let json = r#"{"plugin":"p","id":"x","serial":1,"pid":5,"command":["sh"],"cwd":"/",
            "started_at":0,"master_fd":null,"out_fd":7,"in_fd":8,"ring_start":0,
            "ring_file":"/tmp/r","title":"","exit":null,"reaped":null}"#;
        let h: ProcHandoff = serde_json::from_str(json).unwrap();
        assert_eq!((h.out_fd, h.in_fd), (7, Some(8)));
        assert_eq!(h.term, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_follower_that_came_during_a_pause_gets_a_screen_on_a_quiet_terminal() {
        let (r, _) = registry();
        r.spawn("p", "t", opts(&["sh", "-c", "printf ready; sleep 30"], Some((10, 40)))).unwrap();
        eventually("the output", || all_output(&r, "p", "t").contains("ready"));
        r.pause_readers(true);
        eventually("the reader to park", || r.readers_parked());
        let follower = r.subscribe("p", "t", Arc::new(|| {})).unwrap();
        r.pause_readers(false);
        // The program prints nothing more: the reader publishes anyway.
        eventually("a screen", || follower.latest().is_some());
        r.kill("p", "t", Some(libc::SIGKILL));
    }

    #[cfg(unix)]
    #[test]
    fn a_terminals_modes_survive_a_handoff_round_trip() {
        use hal_remote_proto::term::mode;
        let (old, _) = registry();
        // The modes are set, then the ring is filled past them... in spirit:
        // the next build applies what the core had, not what replay shows.
        old.spawn(
            "p",
            "t",
            opts(&["sh", "-c", "printf '\\033[?1h\\033[?2004h'; sleep 30"], Some((10, 40))),
        )
        .unwrap();
        eventually("the modes", || {
            old.modes("p", "t").is_some_and(|m| m & mode::BRACKETED_PASTE != 0)
        });
        old.pause_readers(true);
        eventually("the reader to park", || old.readers_parked());
        let dir = std::env::temp_dir().join(format!("hal-handoff-modes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut handed = old.handoff(&dir).unwrap();
        let term = handed[0].term.unwrap();
        assert!(term.modes & mode::APP_CURSOR != 0);
        assert_eq!(term.modes & mode::ALT_SCREEN, 0);
        // Its JSON and back.
        let json = serde_json::to_string(&handed[0]).unwrap();
        let back: ProcHandoff = serde_json::from_str(&json).unwrap();
        assert_eq!(back.term, Some(term));
        // As if the ring had wrapped past the sequences: the next build
        // still has them.
        std::fs::write(&handed[0].ring_file, b"plain output").unwrap();
        handed[0].ring_start = 1000;
        // And the program was on the alternate screen, which the rebuilt
        // core can't know: unsure.
        handed[0].term.as_mut().unwrap().modes |= mode::ALT_SCREEN;
        #[expect(clippy::mem_forget, reason = "stands in for `exec`, which runs no destructors")]
        std::mem::forget(old);
        let (new, _) = registry();
        new.adopt(handed);
        let modes = new.modes("p", "t").unwrap();
        assert!(modes & mode::APP_CURSOR != 0 && modes & mode::BRACKETED_PASTE != 0);
        assert!(new.term("p", "t").unwrap().uncertain());
        // A second restart in place stays unsure: its core says "main",
        // but that was never known.
        new.pause_readers(true);
        eventually("the reader to park", || new.readers_parked());
        let again = new.handoff(&dir).unwrap();
        assert!(again[0].term.unwrap().uncertain);
        new.pause_readers(false);
        new.kill("p", "t", Some(libc::SIGKILL));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn waiting_tells_an_exit_a_signal_and_a_stranger_apart() {
        let wait = |mut command: Command, signal: Option<i32>| {
            // Reaped below by pid (`reap`), the way the waiter does it.
            #[expect(clippy::zombie_processes, reason = "reaped with `reap(pid)`")]
            let child = command.spawn().expect("it runs");
            let pid = i32::try_from(child.id()).expect("a pid");
            if let Some(signal) = signal {
                // SAFETY: our own child, not reaped yet.
                unsafe { libc::kill(pid, signal) };
            }
            let ended = super::wait_exit(pid);
            reap(pid);
            ended
        };
        let mut exits = Command::new("sh");
        exits.args(["-c", "exit 4"]);
        assert_eq!(wait(exits, None), Ended::Zombie(Some(4)));
        let mut sleeps = Command::new("sleep");
        sleeps.arg("30");
        assert_eq!(wait(sleeps, Some(libc::SIGKILL)), Ended::Zombie(None));
        // Not our child: never to be signalled as if it were.
        assert_eq!(super::wait_exit(1), Ended::Gone);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stat_member_reads_past_the_command() {
        let stat = b"1234 (my (odd) cmd) S 1 4321 4321 0 -1 4194560 0 0";
        assert_eq!(super::stat_member(stat), Some((b'S', 4321)));
        // A name cut inside a multibyte character, and a zombie.
        let stat = b"1234 (skript\xc4) Z 1 4321 4321 0";
        assert_eq!(super::stat_member(stat), Some((b'Z', 4321)));
        assert_eq!(super::stat_member(b"garbage"), None);
    }

    #[cfg(unix)]
    #[test]
    fn quitting_ends_background_jobs_without_waiting_long() {
        let (r, _) = registry();
        r.spawn("p", "bg", opts(&["sh", "-c", "sleep 30 & echo $!"], None)).unwrap();
        wait_exit(&r, "p", "bg");
        // The job holds the output open, so its end never comes: wait for
        // the line instead.
        eventually("the job's pid", || all_output(&r, "p", "bg").ends_with('\n'));
        let job: i32 = all_output(&r, "p", "bg").trim().parse().expect("the job's pid");
        let started = Instant::now();
        r.kill_all_blocking(Duration::from_secs(2));
        // Reaped soon after the job went, not at the next slow poll
        // (`GROUP_POLL`, 2 s in tests).
        assert!(started.elapsed() < GROUP_POLL / 2, "{:?}", started.elapsed());
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that it exists.
        while unsafe { libc::kill(job, 0) } == 0 {
            assert!(Instant::now() < deadline, "the job survived quitting");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn exited_process_with_background_job_waits_on_condvar_without_spinning() {
        let (r, _) = registry();
        r.spawn("p", "idle-bg", opts(&["sh", "-c", "sleep 30 & echo $!"], None)).unwrap();
        wait_exit(&r, "p", "idle-bg");
        eventually("the job's pid", || all_output(&r, "p", "idle-bg").ends_with('\n'));
        let job: i32 = all_output(&r, "p", "idle-bg").trim().parse().expect("the job's pid");
        let shared =
            r.procs.lock().unwrap().get(&("p".into(), "idle-bg".into())).unwrap().shared.clone();
        // Let the waiter settle into the condvar wait, then sleep 200 ms unsignalled:
        // a 10 ms spin loop would wake ~20 times; a condvar wait wakes 0 times.
        std::thread::sleep(Duration::from_millis(50));
        let before = shared.group_wait_wakeups.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        let after = shared.group_wait_wakeups.load(Ordering::Relaxed);
        assert!(
            after - before <= 1,
            "expected no 10ms spinning while unsignalled, got {} wakeups",
            after - before
        );
        // Signalling wakes the waiter immediately and reaps well before GROUP_POLL.
        let started = Instant::now();
        r.kill_all_blocking(Duration::from_secs(2));
        assert!(started.elapsed() < GROUP_POLL / 2, "{:?}", started.elapsed());
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that it exists.
        while unsafe { libc::kill(job, 0) } == 0 {
            assert!(Instant::now() < deadline, "the job survived quitting");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn forgetting_ends_background_jobs_it_left() {
        let (r, _) = registry();
        r.spawn("p", "bg", opts(&["sh", "-c", "sleep 30 & echo $!"], None)).unwrap();
        let info = wait_exit(&r, "p", "bg");
        assert_eq!(info.exit_code, Some(0));
        // The job holds the output open, so its end never comes: wait for
        // the line instead.
        eventually("the job's pid", || all_output(&r, "p", "bg").ends_with('\n'));
        let job: i32 = all_output(&r, "p", "bg").trim().parse().expect("the job's pid");
        // SAFETY: signal 0 only checks that it exists.
        let alive = || unsafe { libc::kill(job, 0) } == 0;
        assert!(alive(), "the job outlives the shell");
        r.forget("p", "bg");
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive() {
            assert!(Instant::now() < deadline, "the job survived being forgotten");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn piped_stdin_round_trip() {
        let (r, _) = registry();
        r.spawn("p", "cat", opts(&["sh", "-c", "cat"], None)).unwrap();
        r.write("p", "cat", b"hello\n").unwrap();
        r.close_stdin("p", "cat");
        let info = wait_drained(&r, "p", "cat");
        assert_eq!(info.exit_code, Some(0));
        assert_eq!(all_output(&r, "p", "cat"), "hello\n");
        assert!(r.write("p", "cat", b"more").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pty_printf_sets_title_and_sees_a_terminal() {
        let (r, _) = registry();
        r.spawn(
            "p",
            "t",
            opts(
                &[
                    "sh",
                    "-c",
                    "printf '\\033]0;my title\\007'; [ -t 1 ] && echo tty; echo $TERM; stty size",
                ],
                Some((30, 100)),
            ),
        )
        .unwrap();
        assert_eq!(r.is_pty("p", "t"), Some(true));
        let info = wait_drained(&r, "p", "t");
        assert_eq!(info.exit_code, Some(0));
        let out = all_output(&r, "p", "t");
        assert!(out.contains("tty"), "{out:?}");
        assert!(out.contains("xterm-256color"), "{out:?}");
        assert!(out.contains("30 100"), "{out:?}");
        let status = r.take_status(&("p".into(), "t".into())).unwrap();
        assert_eq!(status.title, "my title");
    }

    #[cfg(unix)]
    #[test]
    fn pty_resize_and_input() {
        let (r, _) = registry();
        r.spawn("p", "sh", opts(&["sh"], Some((24, 80)))).unwrap();
        r.resize("p", "sh", 40, 120);
        r.write("p", "sh", b"stty size; exit 7\n").unwrap();
        let info = wait_drained(&r, "p", "sh");
        assert_eq!(info.exit_code, Some(7));
        assert!(all_output(&r, "p", "sh").contains("40 120"));
    }

    use crate::processes::eventually;

    #[cfg(unix)]
    #[test]
    fn a_device_attributes_query_gets_exactly_one_answer_from_the_core() {
        let (r, _) = registry();
        // Reads the answer raw, then whatever else arrives in a second.
        let script = "stty raw -echo; printf '\\033[c'; \
             a=$(dd bs=1 count=5 2>/dev/null | od -An -c | tr -d ' \\n'); \
             IFS= read -r -t 1 rest; printf 'got:%s rest:[%s]\\n' \"$a\" \"$rest\"";
        r.spawn("p", "da", opts(&["bash", "-c", script], Some((24, 80)))).unwrap();
        wait_drained(&r, "p", "da");
        let out = all_output(&r, "p", "da");
        assert!(out.contains("got:033[?6c rest:[]"), "{out:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_user_lane_of_a_pty_refuses_past_its_bound_and_releases_once_written() {
        let (r, _) = registry();
        // Reads nothing for a while (raw, so the line discipline doesn't
        // swallow it either), then everything. A paired computer's input is
        // the bounded one.
        r.spawn(
            "p",
            "slow",
            opts(
                &["sh", "-c", "stty raw -echo; echo raw-now; sleep 1; cat > /dev/null"],
                Some((24, 80)),
            ),
        )
        .unwrap();
        // Not before `stty` ran: a canonical line discipline drops input past
        // its line limit instead of blocking.
        eventually("raw mode", || all_output(&r, "p", "slow").contains("raw-now"));
        let chunk = vec![b'x'; 64 * 1024];
        let mut busy = false;
        for _ in 0..(USER_LANE / chunk.len() + 2) {
            if let Err(err) = r.write_remote("p", "slow", 1, &chunk) {
                assert_eq!(err, super::super::stdin::BUSY);
                busy = true;
                break;
            }
        }
        assert!(busy, "refused at the bound");
        assert!(r.reply("p", "slow", b"\x1b[?6c"), "replies still go");
        // Once the program reads, the count goes down and writes go again.
        eventually("the lane to drain", || r.write_remote("p", "slow", 1, b"y").is_ok());
        r.kill("p", "slow", Some(libc::SIGKILL));
    }

    #[cfg(unix)]
    #[test]
    fn a_pty_publishes_only_while_followed_and_always_the_end_of_a_burst() {
        let (r, _) = registry();
        r.spawn("p", "sh", opts(&["sh"], Some((5, 40)))).unwrap();
        r.write("p", "sh", b"echo one\n").unwrap();
        let term = r.term("p", "sh").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(term.latest().is_none(), "nothing published without followers");
        let woken = Arc::new(AtomicU64::new(0));
        let count = woken.clone();
        let sub = r
            .subscribe(
                "p",
                "sh",
                Arc::new(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                }),
            )
            .unwrap();
        // A first screen comes without new output.
        eventually("a first screen", || sub.latest().is_some());
        // A burst: its last line is on the last screen published.
        r.write("p", "sh", b"for i in $(seq 1 3000); do echo line$i; done; echo done-burst\n")
            .unwrap();
        eventually("the burst's end", || {
            sub.latest().is_some_and(|s| s.lines.iter().any(|l| l.text.starts_with("done-burst")))
        });
        assert!(woken.load(Ordering::Relaxed) >= 2);
        // Paced: far fewer screens than lines.
        assert!(woken.load(Ordering::Relaxed) < 3000);
        drop(sub);
        eventually("the screen dropped", || {
            term.latest().is_none() || {
                r.write("p", "sh", b"\n").ok();
                false
            }
        });
        r.kill("p", "sh", Some(libc::SIGKILL));
    }

    #[cfg(unix)]
    /// A terminal that ended while nobody followed it still has its last
    /// screen for whoever attaches later.
    #[test]
    fn an_unfollowed_terminal_that_exits_keeps_its_last_screen() {
        let (r, _) = registry();
        r.spawn("p", "x", opts(&["sh", "-c", "echo bye-now; exit 3"], Some((5, 40)))).unwrap();
        let info = wait_exit(&r, "p", "x");
        assert_eq!(info.exit_code, Some(3));
        let term = r.term("p", "x").unwrap();
        eventually("the last screen", || {
            term.latest().is_some_and(|s| s.lines.iter().any(|l| l.text.starts_with("bye-now")))
        });
        let sub = r.subscribe("p", "x", Arc::new(|| {})).unwrap();
        assert!(sub.latest().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_claim_resizes_the_pty_before_the_claimers_input() {
        let (r, _) = registry();
        r.spawn("p", "sh", opts(&["sh"], Some((24, 80)))).unwrap();
        let pref = |rows, cols, seq| Pref { size: Size { rows, cols }, cell_px: (8, 16), seq };
        r.size_prefer("p", "sh", Side::Local, pref(24, 80, 0));
        r.size_prefer("p", "sh", Side::Handle(1), pref(40, 120, 1));
        assert_eq!(r.pty_size("p", "sh"), Some((24, 80)), "a preference alone changes nothing");
        r.size_claim("p", "sh", Side::Handle(1));
        assert_eq!(r.pty_size("p", "sh"), Some((40, 120)));
        assert_eq!(r.size_applied("p", "sh"), Some((40, 120)));
        r.write("p", "sh", b"stty size; exit 3\n").unwrap();
        wait_drained(&r, "p", "sh");
        assert!(all_output(&r, "p", "sh").contains("40 120"));
    }

    #[test]
    fn ids_are_unique_until_forgotten() {
        let (r, _) = registry();
        r.spawn("p", "x", opts(TRUE, None)).unwrap();
        assert!(r.spawn("p", "x", opts(TRUE, None)).is_err());
        // Other plugins have their own ids.
        r.spawn("q", "x", opts(TRUE, None)).unwrap();
        wait_exit(&r, "p", "x");
        assert!(r.spawn("p", "x", opts(TRUE, None)).is_err());
        r.forget("p", "x");
        assert!(r.info("p", "x").is_none());
        r.spawn("p", "x", opts(TRUE, None)).unwrap();
        assert_eq!(r.list("p").len(), 1);
        assert_eq!(r.list("q").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn kill_terminates_the_group() {
        let (r, _) = registry();
        // The shell's child would be orphaned if only the shell were killed.
        r.spawn("p", "s", opts(&["sh", "-c", "sleep 100 & echo $!; wait"], None)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let child_pid = loop {
            let out = all_output(&r, "p", "s");
            if let Ok(pid) = out.trim().parse::<i32>() {
                break pid;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        r.kill("p", "s", None);
        let info = wait_exit(&r, "p", "s");
        assert_eq!(info.exit_code, None, "killed by a signal");
        // The background sleep went with it.
        let deadline = Instant::now() + Duration::from_secs(3);
        // SAFETY: signal 0 sends nothing; it only checks that the pid exists.
        while unsafe { libc::kill(child_pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "orphan {child_pid} survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn kill_plugin_drops_its_processes() {
        let (r, _) = registry();
        r.spawn("p", "a", opts(&["sh", "-c", "sleep 100"], None)).unwrap();
        r.spawn("q", "b", opts(&["sh", "-c", "sleep 100"], None)).unwrap();
        r.kill_plugin("p");
        assert!(r.list("p").is_empty());
        assert_eq!(r.list("q").len(), 1);
        r.kill_all_blocking(Duration::from_millis(500));
        assert!(r.list_all().is_empty());
    }

    #[test]
    fn bad_spawns_fail_cleanly() {
        let (r, _) = registry();
        assert!(r.spawn("p", "n", opts(&["/no/such/program"], None)).is_err());
        let mut o = opts(&["true"], None);
        o.cwd = "/no/such/folder".into();
        assert!(r.spawn("p", "n", o).is_err());
        assert!(r.spawn("p", "", opts(&["true"], None)).is_err());
        assert!(r.list("p").is_empty());
    }

    #[cfg(unix)]
    fn cloexec(fd: RawFd) -> bool {
        // SAFETY: plain fcntl on a descriptor the test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0, "fd {fd} isn't open");
        flags & libc::FD_CLOEXEC != 0
    }

    #[cfg(unix)]
    #[test]
    fn pausing_again_keeps_readers_parked_and_failed_handoffs_keep_fds_private() {
        let (r, _) = registry();
        r.spawn("p", "cat", opts(&["cat"], None)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        r.pause_readers(true);
        while !r.readers_parked() {
            assert!(Instant::now() < deadline, "reader didn't pause");
            std::thread::sleep(Duration::from_millis(5));
        }
        // A restart pauses again right before it hands over.
        r.pause_readers(true);
        std::thread::sleep(Duration::from_millis(30));
        assert!(r.readers_parked(), "pausing twice unparked the reader");

        let dir = std::env::temp_dir().join(format!("hal-handoff-fds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fds: Vec<RawFd> = r.handoff(&dir).unwrap().iter().flat_map(ProcHandoff::fds).collect();
        assert_eq!(fds.len(), 2, "stdout and stdin");
        assert!(fds.iter().all(|&fd| !cloexec(fd)), "handed over: inheritable");
        // As `crate::handoff` does when the restart fails.
        for &fd in &fds {
            crate::processes::set_cloexec(fd, true);
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Can't save the output: nothing is made inheritable.
        assert!(r.handoff(&dir).is_err());
        assert!(fds.iter().all(|&fd| cloexec(fd)), "a failed handoff leaked descriptors");

        r.pause_readers(false);
        r.kill_plugin("p");
    }

    /// Where a test's background job leaves its mark if it outlives what
    /// should have ended it (a path Git's `sh` takes).
    #[cfg(windows)]
    fn mark(name: &str) -> (PathBuf, String) {
        let path = std::env::temp_dir().join(format!("hal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let script = format!("(sleep 3; echo alive > '{}') &", path.display()).replace('\\', "/");
        (path, script)
    }

    /// A stop ends the job: what the process started goes with it.
    #[cfg(windows)]
    #[test]
    fn stopping_ends_what_it_started() {
        let (r, _) = registry();
        let (path, job) = mark("stop");
        r.spawn("p", "s", opts(&["sh", "-c", &format!("{job} echo started; wait")], None)).unwrap();
        eventually("it starts", || all_output(&r, "p", "s").contains("started"));
        r.kill("p", "s", None);
        assert_eq!(wait_exit(&r, "p", "s").exit_code, None, "killed, so no code");
        std::thread::sleep(Duration::from_secs(4));
        assert!(!path.exists(), "the background job outlived the stop");
    }

    /// What an exited process left runs on until it's forgotten.
    #[cfg(windows)]
    #[test]
    fn forgetting_ends_what_an_exited_process_left() {
        let (r, _) = registry();
        let (path, job) = mark("forget");
        r.spawn("p", "s", opts(&["sh", "-c", &format!("{job} echo started")], None)).unwrap();
        assert_eq!(wait_exit(&r, "p", "s").exit_code, Some(0));
        let proc = r.get("p", "s").unwrap();
        assert!(!proc.shared.reaped.load(Ordering::Acquire), "its job is still running");
        drop(proc);
        r.forget("p", "s");
        std::thread::sleep(Duration::from_secs(4));
        assert!(!path.exists(), "the background job outlived being forgotten");
    }

    /// A terminal runs on a pseudoconsole: its output, its exit code.
    #[cfg(windows)]
    #[test]
    fn a_terminal_runs_on_a_pseudoconsole() {
        let (r, _) = registry();
        r.spawn("p", "t", opts(&["cmd.exe", "/c", "echo pty-ok"], Some((24, 80)))).unwrap();
        let info = wait_exit(&r, "p", "t");
        assert!(info.pty);
        assert_eq!(info.exit_code, Some(0));
        // Reported once its output has ended, not after a wait.
        assert!(all_output(&r, "p", "t").contains("pty-ok"));
        assert_eq!(r.pty_size("p", "t"), Some((24, 80)), "an exited terminal keeps its size");
    }

    /// PowerShell by default; a resize reaches it.
    #[cfg(windows)]
    #[test]
    fn a_terminal_runs_powershell_and_resizes() {
        let (r, _) = registry();
        r.spawn("p", "t", opts(&[], Some((24, 80)))).unwrap();
        r.resize("p", "t", 40, 123);
        assert_eq!(r.pty_size("p", "t"), Some((40, 123)));
        r.write("p", "t", b"$Host.UI.RawUI.WindowSize.Width\r").unwrap();
        eventually("the new width", || all_output(&r, "p", "t").contains("123"));
        r.forget("p", "t");
    }

    /// Closing a terminal ends its job.
    #[cfg(windows)]
    #[test]
    fn closing_a_terminal_ends_what_it_started() {
        let (r, _) = registry();
        let (path, job) = mark("close");
        r.spawn(
            "p",
            "t",
            opts(&["sh", "-c", &format!("{job} echo started; wait")], Some((24, 80))),
        )
        .unwrap();
        eventually("it starts", || all_output(&r, "p", "t").contains("started"));
        r.forget("p", "t");
        std::thread::sleep(Duration::from_secs(4));
        assert!(!path.exists(), "the background job outlived the terminal");
    }
}
