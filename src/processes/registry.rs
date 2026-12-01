//! The processes themselves: spawning (piped or on a PTY), reader/writer/
//! waiter threads, signals. Nothing here needs GPUI or runs plugin code, so
//! it's tested on its own.

use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
        unix::process::CommandExt as _,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    Chunk,
    ring::{Ring, TitleScanner},
};
use crate::plugins::runtime::t;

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
#[cfg(not(target_os = "macos"))]
use libc::{TIOCGWINSZ, TIOCSCTTY, TIOCSWINSZ};

pub struct Registry {
    procs: Mutex<HashMap<Key, Arc<Proc>>>,
    notify: Notifier,
    serial: AtomicU64,
}

struct Proc {
    command: Vec<String>,
    cwd: String,
    started_at: u64,
    pid: i32,
    /// The PTY master (for resizing and finding the foreground job), if any.
    master: Option<OwnedFd>,
    /// Our own copy of the reader thread's descriptor, handed to the next build. A copy, so
    /// it stays open (and its number ours) after the reader ends and closes its own.
    out_fd: OwnedFd,
    /// The writer thread's descriptor, for a handoff. Open while `input` is `Some`: the
    /// writer keeps it until its channel closes. Not a copy: that would keep the child's
    /// stdin open after we close it.
    in_fd: RawFd,
    /// Feeds the writer thread; `None` once stdin is closed.
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    shared: Arc<Shared>,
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
    /// waiter checks often (quitting waits for it).
    signalled: AtomicBool,
    /// A handoff asked the reader to stop between reads; it's stopped.
    pause: AtomicBool,
    parked: AtomicBool,
    /// The reader has ended (end of output): as good as parked, for good.
    reader_done: AtomicBool,
    /// A write to stdin failed (the child closed it, or exited): later ones would too.
    stdin_broken: AtomicBool,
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
}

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
        Registry { procs: Mutex::default(), notify, serial: AtomicU64::new(1) }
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
        let proc = start(key.clone(), serial, opts, self.notify.clone())?;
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
        self.get(plugin, id).map(|p| p.master.is_some())
    }

    pub fn read(&self, plugin: &str, id: &str, offset: u64, max_bytes: usize) -> Option<Chunk> {
        let proc = self.get(plugin, id)?;
        let (data, start, end) = proc.shared.out.lock().unwrap().ring.read(offset, max_bytes);
        Some(Chunk { data, start, end })
    }

    /// Queue bytes for the process's input. Never blocks: a writer thread
    /// does the actual writing.
    pub fn write(&self, plugin: &str, id: &str, data: &[u8]) -> Result<(), String> {
        let proc = self.get(plugin, id).ok_or_else(|| format!("There's no process “{id}”."))?;
        if proc.shared.out.lock().unwrap().exit.is_some() {
            return Err(format!("The process “{id}” has exited."));
        }
        let closed = || format!("The input of “{id}” is closed.");
        if proc.shared.stdin_broken.load(Ordering::Acquire) {
            return Err(closed());
        }
        let input = proc.input.lock().unwrap();
        let sender = input.as_ref().ok_or_else(closed)?;
        sender.send(data.to_vec()).map_err(|_| closed())
    }

    /// Piped: close stdin (EOF). PTY: send ^D, the terminal's EOF.
    pub fn close_stdin(&self, plugin: &str, id: &str) {
        let Some(proc) = self.get(plugin, id) else { return };
        let mut input = proc.input.lock().unwrap();
        if proc.master.is_some() {
            if let Some(sender) = input.as_ref() {
                let _ = sender.send(vec![0x04]);
            }
        } else {
            input.take();
        }
    }

    /// The PTY's size as last set (rows, cols), if it's on a PTY.
    pub fn pty_size(&self, plugin: &str, id: &str) -> Option<(u16, u16)> {
        let proc = self.get(plugin, id)?;
        let master = proc.master.as_ref()?;
        let mut size = winsize(0, 0);
        // SAFETY: TIOCGWINSZ writes a winsize into a valid pointer.
        let rc = unsafe { libc::ioctl(master.as_raw_fd(), TIOCGWINSZ as _, &mut size) };
        (rc == 0 && size.ws_row > 0 && size.ws_col > 0).then_some((size.ws_row, size.ws_col))
    }

    pub fn resize(&self, plugin: &str, id: &str, rows: u16, cols: u16) {
        let Some(proc) = self.get(plugin, id) else { return };
        if let Some(master) = &proc.master {
            set_winsize(master.as_raw_fd(), rows, cols);
        }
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
            proc.signal(libc::SIGKILL);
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
            proc.signal(libc::SIGKILL);
        }
    }

    // ---- Restarting in place (see `crate::handoff`) -----------------------------

    pub fn pause_readers(&self, pause: bool) {
        for proc in self.procs.lock().unwrap().values() {
            // Pausing again leaves a parked reader parked.
            if pause && !proc.shared.pause.load(Ordering::Acquire) {
                proc.shared.parked.store(false, Ordering::Release);
            }
            proc.shared.pause.store(pause, Ordering::Release);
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
        let mut out = Vec::new();
        for (n, ((plugin, id), proc)) in procs.iter().enumerate() {
            let ring_file = dir.join(format!("process-{n}.bin"));
            let o = proc.shared.out.lock().unwrap();
            let (data, start, _) = o.ring.read(0, BUFFER_BYTES);
            std::fs::write(&ring_file, &data)?;
            // Stdin goes along only while it's open: once `input` is `None` the writer may
            // have closed it, and its number may be someone else's.
            let in_fd = proc.input.lock().unwrap().is_some().then_some(proc.in_fd);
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
        let mut procs = self.procs.lock().unwrap();
        for h in handed {
            let serial = h.serial;
            self.serial.fetch_max(serial + 1, Ordering::Relaxed);
            let data = std::fs::read(&h.ring_file).unwrap_or_default();
            let _ = std::fs::remove_file(&h.ring_file);
            let key: Key = (h.plugin.clone(), h.id.clone());
            match adopt_one(key.clone(), h, data, self.notify.clone()) {
                Ok(proc) => {
                    proc.shared.poke();
                    procs.insert(key, Arc::new(proc));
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
            pty: self.master.is_some(),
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
        if let Some(master) = &self.master {
            // SAFETY: plain syscalls on a descriptor we own.
            let fg = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
            if fg > 0 && fg != self.pid {
                unsafe { libc::killpg(fg, signal) };
            }
        }
        unsafe { libc::killpg(self.pid, signal) };
        if matches!(signal, libc::SIGHUP | libc::SIGINT | libc::SIGTERM | libc::SIGKILL) {
            self.shared.signalled.store(true, Ordering::Release);
        }
    }

    fn signal_terminate(&self) {
        if self.master.is_some() {
            self.signal(libc::SIGHUP);
        }
        self.signal(libc::SIGTERM);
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
            proc.signal(libc::SIGKILL);
        });
    }
}

// ---- Starting ------------------------------------------------------------------------

fn start(key: Key, serial: u64, opts: t::SpawnOptions, notify: Notifier) -> Result<Proc, String> {
    let command = if opts.command.is_empty() {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            // A Linux server may have no zsh (and a service no SHELL).
            .unwrap_or_else(|| {
                if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" }.into()
            });
        vec![shell, "-l".into()]
    } else {
        opts.command.clone()
    };
    let cwd = if opts.cwd.is_empty() {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
    } else {
        PathBuf::from(&opts.cwd)
    };
    if !cwd.is_dir() {
        return Err(format!("The folder {} doesn't exist.", cwd.display()));
    }

    // The app's own environment already carries the login shell's PATH (see
    // `inherit_login_shell_path`, run at startup).
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]).current_dir(&cwd);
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
        signalled: AtomicBool::new(false),
        pause: AtomicBool::new(false),
        parked: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        stdin_broken: AtomicBool::new(false),
        notify,
    });

    let describe = |err: std::io::Error| format!("Couldn't start {}: {err}", command[0]);
    let (child, output, input, master): (
        std::process::Child,
        std::fs::File,
        std::fs::File,
        Option<OwnedFd>,
    ) = match opts.pty {
        Some((rows, cols)) => {
            let (master, slave) = open_pty(rows, cols).map_err(describe)?;
            cmd.stdin(Stdio::from(slave.try_clone().map_err(describe)?))
                .stdout(Stdio::from(slave.try_clone().map_err(describe)?))
                .stderr(Stdio::from(slave));
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    // A session of its own, with the PTY (now stdin) as
                    // its controlling terminal; its pgid is its pid.
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(0, TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn().map_err(describe)?;
            // Drop our copies of the slave so reads see EOF at the end.
            drop(cmd);
            let reader = std::fs::File::from(master.try_clone().map_err(describe)?);
            let writer = std::fs::File::from(master.try_clone().map_err(describe)?);
            (child, reader, writer, Some(master))
        }
        None => {
            // stdout and stderr share one pipe: one stream, in order.
            let (reader, writer) = std::io::pipe().map_err(describe)?;
            cmd.stdin(Stdio::piped())
                .stdout(writer.try_clone().map_err(describe)?)
                .stderr(writer)
                .process_group(0);
            let mut child = cmd.spawn().map_err(describe)?;
            drop(cmd);
            let stdin = child.stdin.take().ok_or_else(|| "no stdin".to_owned())?;
            (
                child,
                std::fs::File::from(OwnedFd::from(reader)),
                std::fs::File::from(OwnedFd::from(stdin)),
                None,
            )
        }
    };
    let pid = child.id() as i32;
    // Tracked by pid from here on (so a later build can take it over).
    drop(child);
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
            master,
            input: Mutex::new(None),
            shared,
        },
        output,
        Some(input),
        None,
    )
    .map_err(describe)
}

/// Take over a process an earlier build of the app handed over.
fn adopt_one(key: Key, h: ProcHandoff, data: Vec<u8>, notify: Notifier) -> std::io::Result<Proc> {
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
        signalled: AtomicBool::new(false),
        pause: AtomicBool::new(false),
        parked: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
        stdin_broken: AtomicBool::new(false),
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
            master,
            input: Mutex::new(None),
            shared,
        },
        output,
        input,
        h.reaped,
    )
}

/// Start the reader, writer and waiter threads for a process. `reaped`: it
/// was already waited for (by an earlier build), with this code.
/// `input`: stdin, `None` if it was closed already.
fn run(
    mut proc: Proc,
    output: std::fs::File,
    input: Option<std::fs::File>,
    reaped: Option<Option<i32>>,
) -> std::io::Result<Proc> {
    let is_pty = proc.master.is_some();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let reader_shared = proc.shared.clone();
    std::thread::Builder::new()
        .name("process-out".into())
        .spawn(move || read_output(output, is_pty, &reader_shared, done_tx))?;

    if let Some(mut input) = input {
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let writer_shared = proc.shared.clone();
        std::thread::Builder::new().name("process-in".into()).spawn(move || {
            // Keeps `input` open until the channel closes, even after a failed write: a
            // handoff passes its number on while `Proc::input` is `Some` (see `Proc::in_fd`).
            for data in input_rx {
                if writer_shared.stdin_broken.load(Ordering::Acquire) {
                    continue;
                }
                if input.write_all(&data).and_then(|()| input.flush()).is_err() {
                    writer_shared.stdin_broken.store(true, Ordering::Release);
                }
            }
        })?;
        proc.input = Mutex::new(Some(input_tx));
    }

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
            let mut fast_until = None;
            let mut next_check = Instant::now();
            // The member found last time, checked first next time.
            let mut member = None;
            loop {
                let now = Instant::now();
                if waiter_shared.signalled.swap(false, Ordering::AcqRel) {
                    fast_until = Some(now + GROUP_FAST_FOR);
                }
                if fast_until.is_some_and(|until| now < until) || now >= next_check {
                    if !group_has_others(pid, &mut member) {
                        break;
                    }
                    next_check = now + GROUP_POLL;
                }
                std::thread::sleep(GROUP_TICK);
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
const GROUP_POLL: Duration = Duration::from_millis(250);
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

#[cfg(target_os = "macos")]
fn exit_status(info: &libc::siginfo_t) -> i32 {
    info.si_status
}

#[cfg(not(target_os = "macos"))]
fn exit_status(info: &libc::siginfo_t) -> i32 {
    // SAFETY: `waitid` filled it in for a child's exit (`CLD_EXITED`).
    unsafe { info.si_status() }
}

/// Reap a child that has exited (see `wait_exit`).
fn reap(pid: i32) {
    let mut status = 0;
    // SAFETY: plain syscall; `status` is a valid out-pointer.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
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

/// Elsewhere a group's members can't be listed: reap right away.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn group_has_others(_pgid: i32, _member: &mut Option<i32>) -> bool {
    false
}

fn read_output(mut output: std::fs::File, is_pty: bool, shared: &Shared, done: mpsc::Sender<()>) {
    let fd = output.as_raw_fd();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // A handoff stops the reader between reads (see `Registry::handoff`).
        if shared.pause.load(Ordering::Acquire) {
            shared.parked.store(true, Ordering::Release);
            while shared.pause.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            shared.parked.store(false, Ordering::Release);
        }
        match crate::processes::readable(fd, 50) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        if shared.pause.load(Ordering::Acquire) {
            continue;
        }
        match output.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let data = &buf[..n];
                let mut out = shared.out.lock().unwrap();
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
    shared.reader_done.store(true, Ordering::Release);
    let _ = done.send(());
}

/// A new PTY pair at the given size. Both ends are close-on-exec, so only
/// the child's stdio (dup'ed) holds the slave.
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
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((master, slave))
}

fn winsize(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 }
}

fn set_winsize(fd: libc::c_int, rows: u16, cols: u16) {
    let size = winsize(rows, cols);
    // SAFETY: TIOCSWINSZ reads a winsize; the kernel signals SIGWINCH.
    unsafe { libc::ioctl(fd, TIOCSWINSZ as _, &size) };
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
        let info = wait_exit(&r, "p", "e");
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
        wait_exit(&new, "p", "cat");
        assert_eq!(all_output(&new, "p", "cat"), "before\nafter\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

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
    }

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

    #[test]
    fn quitting_ends_background_jobs_without_waiting_long() {
        let (r, _) = registry();
        r.spawn("p", "bg", opts(&["sh", "-c", "sleep 30 & echo $!"], None)).unwrap();
        wait_exit(&r, "p", "bg");
        let job: i32 = all_output(&r, "p", "bg").trim().parse().expect("the job's pid");
        let started = Instant::now();
        r.kill_all_blocking(Duration::from_secs(2));
        // Reaped soon after the job went, not a slow poll later.
        assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that it exists.
        while unsafe { libc::kill(job, 0) } == 0 {
            assert!(Instant::now() < deadline, "the job survived quitting");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn forgetting_ends_background_jobs_it_left() {
        let (r, _) = registry();
        r.spawn("p", "bg", opts(&["sh", "-c", "sleep 30 & echo $!"], None)).unwrap();
        let info = wait_exit(&r, "p", "bg");
        assert_eq!(info.exit_code, Some(0));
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
        r.spawn("p", "cat", opts(&["cat"], None)).unwrap();
        r.write("p", "cat", b"hello\n").unwrap();
        r.close_stdin("p", "cat");
        let info = wait_exit(&r, "p", "cat");
        assert_eq!(info.exit_code, Some(0));
        assert_eq!(all_output(&r, "p", "cat"), "hello\n");
        assert!(r.write("p", "cat", b"more").is_err());
    }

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
        let info = wait_exit(&r, "p", "t");
        assert_eq!(info.exit_code, Some(0));
        let out = all_output(&r, "p", "t");
        assert!(out.contains("tty"), "{out:?}");
        assert!(out.contains("xterm-256color"), "{out:?}");
        assert!(out.contains("30 100"), "{out:?}");
        let status = r.take_status(&("p".into(), "t".into())).unwrap();
        assert_eq!(status.title, "my title");
    }

    #[test]
    fn pty_resize_and_input() {
        let (r, _) = registry();
        r.spawn("p", "sh", opts(&["sh"], Some((24, 80)))).unwrap();
        r.resize("p", "sh", 40, 120);
        r.write("p", "sh", b"stty size; exit 7\n").unwrap();
        let info = wait_exit(&r, "p", "sh");
        assert_eq!(info.exit_code, Some(7));
        assert!(all_output(&r, "p", "sh").contains("40 120"));
    }

    #[test]
    fn ids_are_unique_until_forgotten() {
        let (r, _) = registry();
        r.spawn("p", "x", opts(&["true"], None)).unwrap();
        assert!(r.spawn("p", "x", opts(&["true"], None)).is_err());
        // Other plugins have their own ids.
        r.spawn("q", "x", opts(&["true"], None)).unwrap();
        wait_exit(&r, "p", "x");
        assert!(r.spawn("p", "x", opts(&["true"], None)).is_err());
        r.forget("p", "x");
        assert!(r.info("p", "x").is_none());
        r.spawn("p", "x", opts(&["true"], None)).unwrap();
        assert_eq!(r.list("p").len(), 1);
        assert_eq!(r.list("q").len(), 1);
    }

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
        while unsafe { libc::kill(child_pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "orphan {child_pid} survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn kill_plugin_drops_its_processes() {
        let (r, _) = registry();
        r.spawn("p", "a", opts(&["sleep", "100"], None)).unwrap();
        r.spawn("q", "b", opts(&["sleep", "100"], None)).unwrap();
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

    fn cloexec(fd: RawFd) -> bool {
        // SAFETY: plain fcntl on a descriptor the test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0, "fd {fd} isn't open");
        flags & libc::FD_CLOEXEC != 0
    }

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
}
