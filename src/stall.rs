//! When the main thread stops answering, save a sample of what it's doing.
//!
//! The app has frozen twice after the Mac woke on an external monitor
//! (T-y0yc). Once macOS kept a hang report; the second time it didn't, the
//! app's own log was lost when the user quit it, and nothing said whether
//! the main thread was in our code or waiting on the GPU. So a thread of
//! its own pings the main thread every [`PING`]: a task there answers when
//! the main thread gets a turn. When no answer comes for [`STALL`], it runs
//! macOS's `sample` on this process for [`SAMPLE_SECS`] and saves the report
//! (function names on every thread's stack, nothing of what's in
//! conversations) beside `app.log` and `panic.log`, as `stall-<time>.txt`.
//! One per stall, at most one every [`EVERY`], keeping the newest [`KEEP`].
//!
//! The ping wakes the task through a channel rather than a timer: macOS
//! defers timers in an app it's napping (a window hidden behind others),
//! which would look like a stall when there's none. The clock is
//! [`Instant`], which doesn't run while the Mac sleeps.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures::StreamExt as _;
use gpui::App;

/// How often the main thread is pinged.
const PING: Duration = Duration::from_millis(500);
/// How long without an answer counts as a stall.
const STALL: Duration = Duration::from_secs(3);
/// How long `sample` watches.
const SAMPLE_SECS: &str = "5";
/// At most one report this often.
const EVERY: Duration = Duration::from_secs(10 * 60);
/// Reports kept; older ones are deleted.
const KEEP: usize = 5;
/// No report this soon after launch: loading plugins can hold the main
/// thread that long, and it's not what this is for.
const WARM_UP: Duration = Duration::from_secs(20);

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
/// When the main thread last answered, in milliseconds since [`START`].
static ANSWERED: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    u64::try_from(START.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Start watching the main thread.
pub fn start(cx: &mut App) {
    let (ping, mut pings) = futures::channel::mpsc::channel::<()>(1);
    ANSWERED.store(now_ms(), Ordering::Relaxed);
    cx.spawn(async move |_| {
        while pings.next().await.is_some() {
            ANSWERED.store(now_ms(), Ordering::Relaxed);
        }
    })
    .detach();
    let spawned =
        std::thread::Builder::new().name("stall-watchdog".into()).spawn(move || watch(ping));
    if let Err(err) = spawned {
        log!("[stall] couldn't start the watchdog: {err}");
    }
}

fn watch(mut ping: futures::channel::mpsc::Sender<()>) {
    // This stall has been reported; and when the last report was.
    let mut reported = false;
    let mut last_report: Option<Instant> = None;
    loop {
        std::thread::sleep(PING);
        // Full means the last ping is still waiting for the main thread:
        // that's fine, it'll answer both.
        if let Err(err) = ping.try_send(())
            && err.is_disconnected()
        {
            return;
        }
        let quiet =
            Duration::from_millis(now_ms().saturating_sub(ANSWERED.load(Ordering::Relaxed)));
        if quiet < STALL {
            reported = false;
            continue;
        }
        let due = last_report.is_none_or(|at| at.elapsed() >= EVERY);
        if reported || !due || START.elapsed() < WARM_UP {
            continue;
        }
        reported = true;
        last_report = Some(Instant::now());
        report(quiet);
    }
}

/// Where a new report called `<prefix>-<time>.<ext>` goes: beside `app.log`
/// (made if need be). `None`, logged, if the folder can't be made.
pub fn report_path(prefix: &str, ext: &str) -> Option<PathBuf> {
    let dir = crate::log::disk_path().parent().map(Path::to_path_buf)?;
    if let Err(err) = std::fs::create_dir_all(&dir) {
        log!("[{prefix}] couldn't make {} for a report: {err}", dir.display());
        return None;
    }
    // "2026-11-24 14:07:33.123" → "2026-11-24-140733": sorts by time.
    let stamp: String = crate::log::clock(crate::log::now_ms(), true)
        .chars()
        .take(19)
        .filter(|c| *c != ':')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    Some(dir.join(format!("{prefix}-{stamp}.{ext}")))
}

/// Sample this process into a new report, and drop the oldest ones.
fn report(quiet: Duration) {
    let Some(path) = report_path("stall", "txt") else {
        return;
    };
    log!(
        "[stall] the main thread hasn't answered for {} s: sampling it to {}",
        quiet.as_secs(),
        path.display()
    );
    let sampled = Command::new("/usr/bin/sample")
        .args([&std::process::id().to_string(), SAMPLE_SECS, "-mayDie", "-file"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match sampled {
        Ok(status) if status.success() => {}
        Ok(status) => log!("[stall] sample failed ({status})"),
        Err(err) => log!("[stall] couldn't run sample: {err}"),
    }
    prune(&path);
}

/// Keep the newest [`KEEP`] reports like `newest` (same folder, prefix and
/// extension).
pub fn prune(newest: &Path) {
    let (Some(dir), Some(name)) = (newest.parent(), newest.file_name().and_then(|n| n.to_str()))
    else {
        return;
    };
    let prefix = name.split('-').next().unwrap_or_default();
    let ext = newest.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('-'))
                    && n.ends_with(&format!(".{ext}"))
            })
        })
        .collect();
    // The names sort by time.
    reports.sort();
    let excess = reports.len().saturating_sub(KEEP);
    for old in &reports[..excess] {
        // It stays, and the next report tries again.
        if let Err(err) = std::fs::remove_file(old) {
            log!("[{prefix}] couldn't remove the old report {}: {err}", old.display());
        }
    }
}
