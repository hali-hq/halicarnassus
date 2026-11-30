//! The agent processes this app is running (`claude` sessions, and processes
//! plugins start, such as a provider plugin's agent CLI), listed on disk so
//! the next launch can end any that a previous run left behind.
//!
//! A session's process is the app's child, killed when its `ClaudeSession`
//! drops (a plugin's, by `crate::processes`). Quitting drops nothing, and a crash or `kill -9` runs no code at all.
//! Left alone, the process is reparented to launchd and carries on mid-turn
//! while the next launch `--resume`s the same session in a second process, both
//! editing the same files. So:
//!
//! - quitting ends every session ([`stop_all`], from `on_app_quit`);
//! - every live session is listed in `sessions.json` (pid, start time and the
//!   app's pid), and a fresh launch ends any whose app is gone
//!   ([`stop_leftovers`]) before a thread can resume.
//!
//! A restart in place is neither of these: the app `exec`s its new build in
//! the same process, which adopts the sessions (see `crate::handoff`). It
//! skips both, and the adopted sessions are listed again as they're adopted.

use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

/// A running session's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    pid: i32,
    /// When the process started (µs since the epoch), so a pid the system has
    /// since given to another process isn't mistaken for it.
    started_us: u64,
    /// The app process running it. Two apps can share a data folder (a dev
    /// build and the installed one), and each rewrites only its own entries.
    /// A restart in place keeps the app's pid.
    app: i32,
    /// It leads its own process group (a plugin's process): signal the group.
    #[serde(default)]
    group: bool,
}

/// What the system says about a pid now.
#[derive(Clone, Copy, Debug)]
struct ProcState {
    ppid: u32,
    started_us: u64,
    zombie: bool,
}

/// The sessions this run has started or adopted and not yet reaped.
static LIVE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// How long a leftover gets to exit after `SIGTERM` before `SIGKILL`.
const LEFTOVER_GRACE: Duration = Duration::from_secs(2);

fn file() -> PathBuf {
    crate::store::data_dir().join("sessions.json")
}

fn live() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn app_pid() -> i32 {
    // Pids fit in an i32 on every platform we run on.
    std::process::id() as i32
}

/// Sleep in short steps while `busy` holds, for at most `limit`.
fn wait_while(limit: Duration, mut busy: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && busy() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The list on disk (empty if missing or unreadable).
fn load() -> Vec<Entry> {
    match std::fs::read(file()) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            log!("[sessions] ignoring an unreadable sessions.json: {err}");
            Vec::new()
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            log!("[sessions] couldn't read sessions.json: {err}");
            Vec::new()
        }
    }
}

/// The list to write: other apps' entries from `on_disk`, then `mine`.
fn merge(mine: &[Entry], on_disk: impl IntoIterator<Item = Entry>, me: i32) -> Vec<Entry> {
    on_disk.into_iter().filter(|e| e.app != me).chain(mine.iter().copied()).collect()
}

/// Write this app's entries, keeping other apps' from `on_disk`. Called with
/// the lock held, so this app's writes land in order.
fn save(mine: &[Entry], on_disk: impl IntoIterator<Item = Entry>) {
    // Tests spawn processes (`crate::processes`) but aren't the app: keep
    // them out of the real data folder's list.
    if cfg!(test) {
        return;
    }
    let entries = merge(mine, on_disk, app_pid());
    let path = file();
    if entries.is_empty() && !path.exists() {
        // A first launch: nothing to list, and the data folder may not exist yet.
        return;
    }
    let result = serde_json::to_vec(&entries).map_err(anyhow::Error::from).and_then(|bytes| {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("couldn't create {}", dir.display()))?;
        }
        crate::store::write_atomic(&path, &bytes)
    });
    if let Err(err) = result {
        log!("[sessions] couldn't save the list of running sessions: {err:#}");
    }
}

/// List a session's process (just spawned, or adopted after a restart).
pub fn register(pid: i32) {
    list(pid, false);
}

/// List a process that leads its own process group (a plugin's process).
pub fn register_group(pid: i32) {
    list(pid, true);
}

fn list(pid: i32, group: bool) {
    let Some(state) = proc_state(pid) else {
        // Already gone: nothing to end later.
        return;
    };
    let mut live = live();
    live.retain(|e| e.pid != pid);
    live.push(Entry { pid, started_us: state.started_us, app: app_pid(), group });
    save(&live, load());
}

/// The process has been reaped: forget it. Call right after `waitpid`
/// returns, so the pid stops being signalled as soon as possible.
pub fn unregister(pid: i32) {
    let mut live = live();
    let before = live.len();
    live.retain(|e| e.pid != pid);
    if live.len() != before {
        save(&live, load());
    }
}

/// End every session (the app is quitting): `SIGTERM`, then `SIGKILL` for any
/// still running after `grace`. Blocks for at most `grace`.
pub fn stop_all(grace: Duration) {
    let entries: Vec<Entry> = live().clone();
    if entries.is_empty() {
        return;
    }
    let listed = |e: &Entry| entries.iter().any(|x| x.pid == e.pid);
    // Listed pids are our children, unlisted by their reader thread right
    // after it reaps them. A pid reaped a moment ago may still be listed, but
    // the system would have to give it to a new process within that moment
    // for a signal to go astray (the same window `ChildHandle::kill` has).
    for entry in &entries {
        signal(entry, libc::SIGTERM);
    }
    // Each session's reader thread reaps its process and unlists it.
    wait_while(grace, || live().iter().any(listed));
    // Not waited for: the app is about to exit, and the next launch drops
    // entries for processes that are gone.
    let live = live();
    for entry in live.iter().filter(|e| listed(e)) {
        log!("[sessions] process {} didn't stop in time; killing it", entry.pid);
        signal(entry, libc::SIGKILL);
    }
}

/// Signal a listed process, or its whole group if it leads one.
fn signal(entry: &Entry, signal: i32) {
    if entry.group {
        // SAFETY: plain syscall, no memory involved.
        unsafe { libc::killpg(entry.pid, signal) };
    } else {
        // SAFETY: plain syscall, no memory involved.
        unsafe { libc::kill(entry.pid, signal) };
    }
}

/// End the sessions a previous run of the app left running (it crashed or was
/// killed), so no thread resumes a session another process still holds. Call
/// once at a fresh launch, before any session starts; never after a restart in
/// place, whose sessions are still the app's own.
pub fn stop_leftovers() {
    let listed = load();
    let running = |e: &&Entry| is_leftover(e, proc_state(e.pid));
    let leftovers: Vec<Entry> = listed.iter().filter(running).copied().collect();
    // `is_leftover` checked each is the process we listed (same start time) and
    // that its app is gone (launchd adopted it), just before signalling.
    for entry in &leftovers {
        log!("[sessions] ending process {} left running by an earlier launch", entry.pid);
        signal(entry, libc::SIGTERM);
    }
    // Not our children, so there's no waiting on them: watch for them to go.
    wait_while(LEFTOVER_GRACE, || leftovers.iter().any(|e| running(&e)));
    for entry in leftovers.iter().filter(running) {
        log!("[sessions] process {} ignored SIGTERM; killing it", entry.pid);
        signal(entry, libc::SIGKILL);
    }
    // Give launchd a moment to reap them, so the list below drops them.
    wait_while(Duration::from_millis(500), || leftovers.iter().any(|e| running(&e)));
    // Keep what another running app on this data folder still runs.
    let live = live();
    save(&live, listed.into_iter().filter(|e| is_running(e, proc_state(e.pid))));
}

/// Whether a listed process is still running, is the one we listed, and was
/// left behind: reparented to launchd (pid 1) because its app is gone. A
/// process whose parent is still alive belongs to an app that's still running
/// (another instance on the same data folder); leave it alone.
fn is_leftover(entry: &Entry, now: Option<ProcState>) -> bool {
    is_running(entry, now) && now.is_some_and(|s| s.ppid == 1)
}

/// Whether a listed process is still running and is the one we listed.
fn is_running(entry: &Entry, now: Option<ProcState>) -> bool {
    now.is_some_and(|s| !s.zombie && s.started_us == entry.started_us)
}

/// The system's view of `pid`, or `None` if there's no such process.
#[cfg(target_os = "macos")]
fn proc_state(pid: i32) -> Option<ProcState> {
    if pid <= 1 {
        return None;
    }
    // SAFETY: `proc_bsdinfo` is plain integers and byte arrays; all zeroes is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes, as
    // PROC_PIDTBSDINFO expects.
    let written =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (written == size).then(|| ProcState {
        ppid: info.pbi_ppid,
        started_us: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        zombie: info.pbi_status == libc::SZOMB,
    })
}

/// Without `proc_pidinfo` every listed process looks gone, so leftovers
/// aren't found; quitting still ends sessions.
#[cfg(not(target_os = "macos"))]
fn proc_state(_pid: i32) -> Option<ProcState> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: Entry = Entry { pid: 4242, started_us: 1_000, app: 99, group: false };

    fn state(ppid: u32, started_us: u64) -> Option<ProcState> {
        Some(ProcState { ppid, started_us, zombie: false })
    }

    #[test]
    fn leftover_only_when_orphaned_and_the_same_process() {
        assert!(is_leftover(&ENTRY, state(1, 1_000)));
        // Gone.
        assert!(!is_leftover(&ENTRY, None));
        // The pid now belongs to another process.
        assert!(!is_leftover(&ENTRY, state(1, 2_000)));
        // Its app is still running.
        assert!(!is_leftover(&ENTRY, state(777, 1_000)));
        assert!(is_running(&ENTRY, state(777, 1_000)));
        // Exited, not yet reaped.
        assert!(!is_leftover(&ENTRY, Some(ProcState { ppid: 1, started_us: 1_000, zombie: true })));
    }

    #[test]
    fn merge_keeps_other_apps_and_replaces_ours() {
        let ours_old = Entry { pid: 10, started_us: 1, app: 1, group: false };
        let theirs = Entry { pid: 20, started_us: 2, app: 2, group: false };
        let ours_new = Entry { pid: 30, started_us: 3, app: 1, group: false };
        assert_eq!(merge(&[ours_new], [ours_old, theirs], 1), vec![theirs, ours_new]);
        assert_eq!(merge(&[], [ours_old, theirs], 1), vec![theirs]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_this_process() {
        let me = proc_state(app_pid()).expect("own process");
        assert!(me.started_us > 0);
        assert!(!me.zombie);
        // SAFETY: plain syscall.
        assert_eq!(i64::from(me.ppid), i64::from(unsafe { libc::getppid() }));
        assert!(proc_state(0).is_none());
        assert!(proc_state(1).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_is_not_a_leftover() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pid = i32::try_from(child.id()).expect("pid fits");
        let started_us = proc_state(pid).expect("child").started_us;
        let entry = Entry { pid, started_us, app: app_pid(), group: false };
        // Our child, not launchd's: an app (this test) still holds it.
        assert!(!is_leftover(&entry, proc_state(pid)));
        child.kill().ok();
        child.wait().ok();
        assert!(!is_leftover(&entry, proc_state(pid)));
    }
}
