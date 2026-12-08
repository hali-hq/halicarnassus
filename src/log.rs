//! The app's log, kept in memory so `hal log` and the Plugins panel can show
//! it: a GUI app's stderr goes nowhere when it's opened from Finder.
//!
//! Two kinds of line. The host's own ([`log!`], [`plugin_log!`]), which
//! still go to stderr as well; and what a plugin prints (its stdout and
//! stderr, and `host::log`), which only goes here. The *app log* keeps the
//! host's lines; each *plugin's log* keeps what it printed and the host's
//! lines about it. Both are rings, so the oldest lines go first, and a
//! line's `seq` only grows, so a reader can ask for what came after the last
//! one it saw.
//!
//! The rings are carried across a restart in place ([`export`], [`import`])
//! and are gone when the app quits. Writing to disk is off unless asked for
//! ([`set_disk`]): the user approves it, and it turns itself off after the
//! minutes they approved, so nothing writes a log file for long by accident.

use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use serde::{Deserialize, Serialize};

/// Put GPUI's warnings and errors (from the `log` crate, `gpui*` targets
/// only) in the app log: some failures, like a dialog that couldn't open, are
/// only reported there.
/// Not with `hot-reload`, whose `env_logger` takes the `log` crate instead.
pub fn forward_gpui() {
    #[cfg(not(feature = "hot-reload"))]
    if ::log::set_logger(&ForwardGpui).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Warn);
    }
}

#[cfg(not(feature = "hot-reload"))]
struct ForwardGpui;

#[cfg(not(feature = "hot-reload"))]
impl ::log::Log for ForwardGpui {
    fn enabled(&self, metadata: &::log::Metadata) -> bool {
        metadata.level() <= ::log::Level::Warn && metadata.target().starts_with("gpui")
    }

    fn log(&self, record: &::log::Record) {
        if self.enabled(record.metadata()) {
            host(None, format!("[{}] {}: {}", record.target(), record.level(), record.args()));
        }
    }

    fn flush(&self) {}
}

/// How many of the host's lines the app log keeps.
const APP_LINES: usize = 2000;
/// How many lines each plugin's log keeps.
const PLUGIN_LINES: usize = 1000;
/// Longer lines a plugin prints are cut to this many bytes.
const MAX_LINE: usize = 4096;
/// The same for the host's own lines, which can be a build's compiler
/// errors (`manager::summarize_errors` keeps up to 80 lines of them).
const MAX_HOST_LINE: usize = 16 * 1024;
/// The longest disk logging may be turned on for at once.
pub const MAX_DISK_MINUTES: u32 = 8 * 60;
/// How long disk logging runs when nobody says.
pub const DEFAULT_DISK_MINUTES: u32 = 30;
/// A log file this big is moved aside (to `app.log.1`, replacing the one
/// before) and a new one started: at most about twice this on disk.
const DISK_FILE_MAX: u64 = 20 * 1024 * 1024;

/// One line of a log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// Grows by one per line across all logs, never reused (not even across
    /// a restart in place).
    pub seq: u64,
    /// When, in Unix milliseconds.
    pub at_ms: u64,
    /// The plugin it's about, or that printed it; `None`: the app's own.
    pub plugin: Option<String>,
    /// The host said it (rather than the plugin printing it).
    pub host: bool,
    pub text: String,
}

/// Record a line of the app log, and print it to stderr.
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::host(None, format!($($arg)*))
    };
}

/// [`log!`], about a plugin (its id, or its crate's name if it hasn't loaded
/// yet): the line goes in that plugin's log too.
macro_rules! plugin_log {
    ($plugin:expr, $($arg:tt)*) => {
        $crate::log::host(Some(::std::convert::AsRef::<str>::as_ref(&$plugin)), format!($($arg)*))
    };
}

#[derive(Default)]
struct Log {
    /// The newest line's `seq`; 0 before the first line.
    last_seq: u64,
    app: VecDeque<Line>,
    plugins: HashMap<String, VecDeque<Line>>,
    /// A crate's name → its plugin's id, once it has loaded: lines about the
    /// crate (its build) go in the plugin's log.
    aliases: HashMap<String, String>,
    disk: Option<Disk>,
}

struct Disk {
    until_ms: u64,
    /// [`disk_path`] when it was turned on.
    path: PathBuf,
    /// Opened by the first line written after disk logging is turned on.
    file: Option<File>,
    /// The file's size.
    written: u64,
}

static LOG: LazyLock<Mutex<Log>> = LazyLock::new(Mutex::default);

fn lock() -> MutexGuard<'static, Log> {
    LOG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What [`log!`] and [`plugin_log!`] call: print `text` to stderr and keep
/// it in the app log, and in `plugin`'s log if it's about one.
pub fn host(plugin: Option<&str>, text: String) {
    eprintln!("{text}");
    lock().push(plugin, true, text, now_ms());
}

/// What plugin `id` printed, line by line.
pub fn printed(id: &str, lines: impl IntoIterator<Item = String>) {
    let now = now_ms();
    let mut log = lock();
    for text in lines {
        log.push(Some(id), false, text, now);
    }
}

/// The plugin built from crate `key` loaded as `id`: what was said about
/// the crate before (its first build) moves to the plugin's log, and so does
/// what's said about it from now on.
pub fn alias(key: &str, id: &str) {
    lock().alias(key, id);
}

/// The last `limit` lines of the app log (`None`) or a plugin's log, after
/// line `after` (0: from the start), oldest first.
pub fn lines(plugin: Option<&str>, after: u64, limit: usize) -> Vec<Line> {
    lock().lines(plugin, after, limit)
}

/// [`lines`] for a reader that follows the log, and where to ask from next:
/// the last line returned, or the newest line of all if none was (taken
/// together, so no line slips between). A cursor past the newest line was
/// handed out before the app relaunched (`seq` started over): it reads from
/// the start.
pub fn follow(plugin: Option<&str>, after: u64, limit: usize) -> (Vec<Line>, u64) {
    lock().follow(plugin, after, limit)
}

/// Until when the log is being written to disk (Unix ms), if it is.
pub fn disk_until() -> Option<u64> {
    let mut log = lock();
    log.expire(now_ms());
    log.disk.as_ref().map(|d| d.until_ms)
}

/// Write every log (the app's and each plugin's) to [`disk_path`] for the
/// next `minutes` (at most [`MAX_DISK_MINUTES`]), or stop now (0). Only for
/// what the user asked for or approved. Returns until when (Unix ms).
pub fn set_disk(minutes: u32) -> Option<u64> {
    let now = now_ms();
    let mut log = lock();
    if minutes == 0 {
        if log.disk.take().is_some() {
            log.say("[log] stopped writing the log to disk".into(), now);
        }
        return None;
    }
    let until_ms = now + u64::from(minutes.min(MAX_DISK_MINUTES)) * 60_000;
    let was_on = log.disk.is_some();
    match &mut log.disk {
        Some(disk) => disk.until_ms = until_ms,
        None => {
            log.disk = Some(Disk { until_ms, path: disk_path(), file: None, written: 0 });
        }
    }
    let text = format!(
        "[log] {} the log to {} until {}",
        if was_on { "still writing" } else { "writing" },
        disk_path().display(),
        hh_mm(until_ms)
    );
    log.say(text, now);
    Some(until_ms)
}

/// `~/Library/Logs/<app name>` under `home` on macOS, `$XDG_STATE_HOME/<app
/// name>` (`~/.local/state/<app name>`) elsewhere: the panic log, and the log
/// when it's written to disk. Halicarnassus and Halicarnassium keep their own.
pub fn logs_dir(home: &Path) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Logs")
    } else {
        crate::locations::xdg_dir("XDG_STATE_HOME", home, ".local/state")
    };
    base.join(crate::locations::APP_NAME)
}

/// Where the log is written when that's on: `app.log` next to `panic.log`
/// in ~/Library/Logs/<app name>, or in the data folder's `logs/` for an
/// instance with its own (`HAL_DATA_DIR`), so test runs keep to themselves.
pub fn disk_path() -> PathBuf {
    let dir = match (std::env::var_os("HAL_DATA_DIR"), crate::locations::home()) {
        (Some(data), _) => PathBuf::from(data).join("logs"),
        (None, Some(home)) => logs_dir(&home),
        (None, None) => crate::store::data_dir().join("logs"),
    };
    dir.join("app.log")
}

impl Log {
    /// A line of the app's own, to stderr too.
    fn say(&mut self, text: String, now: u64) {
        eprintln!("{text}");
        self.push(None, true, text, now);
    }

    fn alias(&mut self, key: &str, id: &str) {
        if key == id {
            return;
        }
        self.aliases.insert(key.to_owned(), id.to_owned());
        if let Some(lines) = self.plugins.remove(key) {
            let ring = self.plugins.entry(id.to_owned()).or_default();
            ring.extend(lines);
            ring.make_contiguous().sort_by_key(|l| l.seq);
            while ring.len() > PLUGIN_LINES {
                ring.pop_front();
            }
        }
    }

    fn lines(&self, plugin: Option<&str>, after: u64, limit: usize) -> Vec<Line> {
        let ring = match plugin {
            None => Some(&self.app),
            Some(id) => self.plugins.get(self.aliases.get(id).map_or(id, String::as_str)),
        };
        let Some(ring) = ring else { return Vec::new() };
        let newer = ring.len() - ring.partition_point(|l| l.seq <= after);
        ring.iter().skip(ring.len() - newer.min(limit)).cloned().collect()
    }

    /// See [`follow`].
    fn follow(&self, plugin: Option<&str>, after: u64, limit: usize) -> (Vec<Line>, u64) {
        let after = if after > self.last_seq { 0 } else { after };
        let lines = self.lines(plugin, after, limit);
        let cursor = lines.last().map_or(self.last_seq, |l| l.seq);
        (lines, cursor)
    }

    fn push(&mut self, plugin: Option<&str>, host: bool, mut text: String, at_ms: u64) {
        let max = if host { MAX_HOST_LINE } else { MAX_LINE };
        if text.len() > max {
            let mut end = max;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
        }
        self.expire(at_ms);
        self.last_seq += 1;
        let plugin = plugin.map(|p| self.aliases.get(p).cloned().unwrap_or_else(|| p.to_owned()));
        let line = Line { seq: self.last_seq, at_ms, plugin, host, text };
        let for_disk = self.disk.is_some().then(|| disk_text(&line));
        if let Some(id) = &line.plugin {
            let ring = self.plugins.entry(id.clone()).or_default();
            if ring.len() == PLUGIN_LINES {
                ring.pop_front();
            }
            ring.push_back(line.clone());
        }
        if host {
            if self.app.len() == APP_LINES {
                self.app.pop_front();
            }
            self.app.push_back(line);
        }
        // Once the line is in place: a failure is said in a line of its own,
        // which must come after this one.
        if let Some(text) = for_disk {
            self.write_to_disk(&text, at_ms);
        }
    }

    /// Turn disk logging off if its time is up, saying so.
    fn expire(&mut self, now: u64) {
        if self.disk.as_ref().is_some_and(|d| d.until_ms <= now) {
            self.disk = None;
            self.say("[log] stopped writing the log to disk: its time was up".into(), now);
        }
    }

    /// Write `text` to the log file, or stop writing to disk (saying why,
    /// in the logs and in the line `hal log --disk` looks for) if that fails.
    fn write_to_disk(&mut self, text: &str, now: u64) {
        let Some(disk) = &mut self.disk else { return };
        if let Err(err) = disk.write(text) {
            // Off first, so saying so doesn't try the disk again.
            self.disk = None;
            self.say(format!("{DISK_FAILED} {err}"), now);
        }
    }
}

/// How the line saying writing to disk failed starts ([`disk_failure`]).
const DISK_FAILED: &str = "[log] stopped writing the log to disk:";

/// Why writing the log to disk stopped, if it failed after line `after`
/// (e.g. the folder couldn't be made, or the disk is full).
pub fn disk_failure(after: u64) -> Option<String> {
    lock()
        .lines(None, after, APP_LINES)
        .into_iter()
        .rev()
        .find_map(|l| l.text.strip_prefix(DISK_FAILED).map(|why| why.trim().to_owned()))
}

/// The newest line's `seq` (0 before the first): where a reader that has
/// seen everything is.
pub fn last_seq() -> u64 {
    lock().last_seq
}

/// A line as it's written to the log file.
fn disk_text(line: &Line) -> String {
    match (&line.plugin, line.host) {
        (Some(id), false) => format!("{} [{id}] {}\n", clock(line.at_ms, true), line.text),
        _ => format!("{} {}\n", clock(line.at_ms, true), line.text),
    }
}

impl Disk {
    fn write(&mut self, text: &str) -> Result<(), String> {
        let path = &self.path;
        if self.file.is_some() && self.written + text.len() as u64 > DISK_FILE_MAX {
            self.file = None;
            // Losing the older file is the point. If it can't be moved, the
            // new lines go on the end of it, past the limit.
            let _ = std::fs::rename(path, path.with_extension("log.1"));
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                // Only the user can read it: it holds whatever plugins print.
                let file = std::fs::create_dir_all(path.parent().unwrap_or(path))
                    .and_then(|()| {
                        let mut options = std::fs::OpenOptions::new();
                        #[cfg(unix)]
                        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                        options.create(true).append(true).open(path)
                    })
                    .map_err(|err| format!("couldn't open {}: {err}", path.display()))?;
                self.written = file.metadata().map_or(0, |m| m.len());
                self.file.insert(file)
            }
        };
        file.write_all(text.as_bytes())
            .map_err(|err| format!("couldn't write {}: {err}", path.display()))?;
        self.written += text.len() as u64;
        Ok(())
    }
}

/// The logs, handed to the next build when the app restarts in place.
#[derive(Default, Serialize, Deserialize)]
pub struct LogHandoff {
    last_seq: u64,
    app: Vec<Line>,
    plugins: HashMap<String, Vec<Line>>,
    aliases: HashMap<String, String>,
    /// Until when disk logging was on (Unix ms).
    disk_until_ms: Option<u64>,
}

pub fn export() -> LogHandoff {
    let log = lock();
    LogHandoff {
        last_seq: log.last_seq,
        app: log.app.iter().cloned().collect(),
        plugins: log
            .plugins
            .iter()
            .map(|(id, ring)| (id.clone(), ring.iter().cloned().collect()))
            .collect(),
        aliases: log.aliases.clone(),
        disk_until_ms: log.disk.as_ref().map(|d| d.until_ms),
    }
}

/// Take over the logs the previous build handed over. Call before anything
/// is logged in this one.
pub fn import(handoff: LogHandoff) {
    let mut log = lock();
    let ours = std::mem::take(&mut *log);
    *log = Log {
        last_seq: handoff.last_seq,
        app: handoff.app.into(),
        plugins: handoff.plugins.into_iter().map(|(id, lines)| (id, lines.into())).collect(),
        aliases: handoff.aliases,
        disk: handoff.disk_until_ms.map(|until_ms| Disk {
            until_ms,
            path: disk_path(),
            file: None,
            written: 0,
        }),
    };
    // Anything this build logged before (there shouldn't be any) comes after.
    for line in ours.app {
        log.push(line.plugin.as_deref(), true, line.text, line.at_ms);
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `at_ms` in local time, to the minute: "17:40".
pub fn hh_mm(at_ms: u64) -> String {
    clock(at_ms, false).chars().take(5).collect()
}

/// `at_ms` in local time: "17:03:01.123", or with the date first
/// ("2026-11-23 17:03:01.123").
pub fn clock(at_ms: u64, date: bool) -> String {
    let Some(t) = local_time(at_ms / 1000) else { return at_ms.to_string() };
    let time = format!("{:02}:{:02}:{:02}.{:03}", t.hour, t.minute, t.second, at_ms % 1000);
    if date { format!("{}-{:02}-{:02} {time}", t.year, t.month, t.day) } else { time }
}

/// A moment in local time.
pub struct LocalTime {
    pub year: i32,
    /// 1 to 12.
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
    /// Seconds east of UTC.
    pub utc_offset: i32,
}

/// `secs` (since the epoch) in local time.
#[cfg(unix)]
pub fn local_time(secs: u64) -> Option<LocalTime> {
    let secs = libc::time_t::try_from(secs).ok()?;
    // SAFETY: `tm` is a plain C struct of integers and a pointer, for which
    // all zeroes is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` only reads `secs` and writes into `tm`, both
    // live locals.
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return None;
    }
    Some(LocalTime {
        year: tm.tm_year + 1900,
        month: tm.tm_mon + 1,
        day: tm.tm_mday,
        hour: tm.tm_hour,
        minute: tm.tm_min,
        second: tm.tm_sec,
        utc_offset: i32::try_from(tm.tm_gmtoff).ok()?,
    })
}

/// `secs` (since the epoch) in local time.
#[cfg(windows)]
pub fn local_time(secs: u64) -> Option<LocalTime> {
    use chrono::{Datelike as _, Offset as _, TimeZone as _, Timelike as _};
    let t = chrono::Local.timestamp_opt(i64::try_from(secs).ok()?, 0).single()?;
    let int = |n: u32| i32::try_from(n).unwrap_or_default();
    Some(LocalTime {
        year: t.year(),
        month: int(t.month()),
        day: int(t.day()),
        hour: int(t.hour()),
        minute: int(t.minute()),
        second: int(t.second()),
        utc_offset: t.offset().fix().local_minus_utc(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: Vec<Line>) -> Vec<String> {
        lines.into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn host_lines_about_a_plugin_go_in_both_logs() {
        let mut log = Log::default();
        log.push(None, true, "app".into(), 1);
        log.push(Some("p"), true, "about p".into(), 2);
        log.push(Some("p"), false, "printed".into(), 3);
        assert_eq!(texts(log.lines(None, 0, 10)), ["app", "about p"]);
        let lines = log.lines(Some("p"), 0, 10);
        assert_eq!(lines[1].seq, 3);
        assert!(lines[0].host && !lines[1].host);
        assert_eq!(texts(lines), ["about p", "printed"]);
    }

    #[test]
    fn rings_drop_the_oldest() {
        let mut log = Log::default();
        for n in 0..PLUGIN_LINES + 5 {
            log.push(Some("p"), false, n.to_string(), 0);
        }
        let lines = log.lines(Some("p"), 0, usize::MAX);
        assert_eq!(lines.len(), PLUGIN_LINES);
        assert_eq!(lines[0].text, "5");
        assert!(log.lines(None, 0, 10).is_empty());
    }

    #[test]
    fn lines_after_a_seq_newest_last() {
        let mut log = Log::default();
        for n in 1..=5 {
            log.push(None, true, n.to_string(), 0);
        }
        assert_eq!(texts(log.lines(None, 0, 2)), ["4", "5"]);
        assert_eq!(texts(log.lines(None, 3, 10)), ["4", "5"]);
        assert!(log.lines(None, 5, 10).is_empty());
        assert!(log.lines(Some("nobody"), 0, 10).is_empty());
    }

    #[test]
    fn following_never_rereads_or_skips() {
        let mut log = Log::default();
        for n in 1..=3 {
            log.push(None, true, n.to_string(), 0);
        }
        // `-n 0`: nothing shown, but the cursor is at the newest line, so
        // the next ask doesn't dump the whole log.
        let (lines, cursor) = log.follow(None, 0, 0);
        assert!(lines.is_empty());
        assert_eq!(cursor, 3);
        log.push(None, true, "4".into(), 0);
        let (lines, cursor) = log.follow(None, cursor, usize::MAX);
        assert_eq!((texts(lines), cursor), (vec!["4".to_owned()], 4));
        // Lines about other plugins move the cursor on too.
        log.push(Some("q"), false, "q's".into(), 0);
        assert_eq!(log.follow(Some("p"), 4, usize::MAX), (Vec::new(), 5));
        // A cursor from before a relaunch (seq started over) reads from the start.
        assert_eq!(texts(log.follow(None, 900, usize::MAX).0), ["1", "2", "3", "4"]);
    }

    #[test]
    fn a_crates_lines_move_to_its_plugin_once_it_loads() {
        let mut log = Log::default();
        log.push(Some("p"), false, "earlier".into(), 0);
        log.push(Some("crate"), true, "built crate".into(), 0);
        log.alias("crate", "p");
        log.push(Some("crate"), true, "loaded".into(), 0);
        assert_eq!(texts(log.lines(Some("p"), 0, 10)), ["earlier", "built crate", "loaded"]);
        assert_eq!(log.lines(Some("crate"), 0, 10).len(), 3);
        assert!(!log.plugins.contains_key("crate"));
    }

    #[test]
    fn long_lines_are_cut_on_a_char_boundary() {
        let mut log = Log::default();
        log.push(Some("p"), false, "é".repeat(MAX_LINE), 0);
        let text = &log.plugins["p"][0].text;
        assert!(text.len() <= MAX_LINE + '…'.len_utf8());
        assert!(text.ends_with('…'));

        // The host's lines (a build's compiler errors) get more room.
        log.push(None, true, "x".repeat(MAX_LINE * 2), 0);
        assert_eq!(log.app[0].text.len(), MAX_LINE * 2);
        log.push(None, true, "x".repeat(MAX_HOST_LINE + 1), 0);
        assert!(log.app[1].text.ends_with('…'));
    }

    fn disk(until_ms: u64, path: PathBuf) -> Disk {
        Disk { until_ms, path, file: None, written: 0 }
    }

    #[test]
    fn a_failed_disk_write_turns_it_off_and_says_why() {
        let blocker = std::env::temp_dir().join(format!("hal-log-test-{}", std::process::id()));
        std::fs::write(&blocker, "").unwrap();
        // A folder can't be made inside a file.
        let mut log =
            Log { disk: Some(disk(u64::MAX, blocker.join("logs/app.log"))), ..Default::default() };
        log.push(None, true, "first".into(), 1);
        std::fs::remove_file(&blocker).unwrap();
        assert!(log.disk.is_none());
        assert_eq!(
            texts(log.lines(None, 0, 10))[0],
            "first",
            "the line itself is kept, before the failure"
        );
        let why = log.app.back().map(|l| l.text.clone()).unwrap_or_default();
        assert!(why.starts_with(DISK_FAILED) && why.contains("couldn't open"), "{why}");
    }

    #[test]
    fn expired_disk_logging_turns_itself_off() {
        let mut log =
            Log { disk: Some(disk(10, PathBuf::from("/nowhere/app.log"))), ..Default::default() };
        log.expire(5);
        assert!(log.disk.is_some());
        log.expire(10);
        assert!(log.disk.is_none());
        assert!(log.app.back().is_some_and(|l| l.text.contains("time was up")));
    }

    #[test]
    fn clock_formats_milliseconds() {
        assert!(clock(1_795_474_981_042, false).ends_with(".042"));
        assert_eq!(clock(1_795_474_981_042, true).len(), "2026-11-23 17:03:01.042".len());
    }
}
