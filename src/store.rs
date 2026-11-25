//! On-disk persistence for projects and threads.
//!
//! Layout (under `~/Library/Application Support/Halicarnassus`, or `$HAL_DATA_DIR`):
//!   index.json            projects, thread order, active thread, archived threads
//!   threads/<id>.json     one file per thread (metadata + transcript)
//!   attachments/<uuid>.*  images attached to messages

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use crate::{
    agent::{ContextUsage, PermissionMode},
    background::Tasks,
    import::ImportOrigin,
    thread::{CacheState, Item, Outgoing, PermissionRules, ResumePoint, ThreadParent},
    tokens::TokenLog,
};

pub fn data_dir() -> PathBuf {
    crate::locations::data_dir()
}

pub fn attachments_dir() -> PathBuf {
    data_dir().join("attachments")
}

fn threads_dir() -> PathBuf {
    data_dir().join("threads")
}

pub fn thread_path(id: &str) -> PathBuf {
    threads_dir().join(format!("{id}.json"))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Index {
    pub projects: Vec<ProjectEntry>,
    pub active_thread: Option<String>,
    /// Permission mode last picked by the user; new threads start in it.
    /// One this build doesn't know (a newer build's) reads as `None`.
    #[serde(default, deserialize_with = "lenient")]
    pub last_mode: Option<PermissionMode>,
    /// Archived threads, most recently archived first. Their files stay in
    /// `threads/`; they're only out of the projects' lists.
    #[serde(default)]
    pub archived: Vec<ArchivedEntry>,
    /// The projects' thread lists are in the user's order. Indexes from
    /// before they could be reordered aren't: the threads are sorted most
    /// recent first once, as the sidebar showed them.
    #[serde(default)]
    pub manual_order: bool,
}

/// An archived thread: enough to list and search it without loading its file.
#[derive(Clone, Serialize, Deserialize)]
pub struct ArchivedEntry {
    pub id: String,
    pub title: Option<String>,
    /// The project it goes back to when unarchived.
    pub project: PathBuf,
    /// The start of its first message, for search.
    #[serde(default)]
    pub preview: String,
    /// Unix seconds.
    pub updated_at: u64,
    pub archived_at: u64,
}

#[derive(Serialize, Deserialize)]
pub struct ProjectEntry {
    pub path: PathBuf,
    /// Thread ids, in the user's order (see [`Index::manual_order`]).
    pub threads: Vec<String>,
}

/// Everything needed to restore a thread.
#[derive(Serialize, Deserialize)]
pub struct ThreadSnapshot {
    pub id: String,
    pub title: Option<String>,
    pub cwd: PathBuf,
    /// The agent provider running it (`hal.codex`, …); `None`: Claude Code
    /// (`agent::CLAUDE`), as for every thread saved before providers.
    #[serde(default)]
    pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub mode: PermissionMode,
    pub session_id: Option<String>,
    pub total_cost: f64,
    pub created_at: u64,
    pub updated_at: u64,
    /// A Customize thread: the id of the plugin whose source it edits.
    #[serde(default)]
    pub plugin_source: Option<String>,
    /// Who started it (`start-thread-with`).
    #[serde(default)]
    pub parent: Option<ThreadParent>,
    /// Appended to every session's system prompt.
    #[serde(default)]
    pub instructions: Option<String>,
    /// The thread's own permission rules.
    #[serde(default)]
    pub rules: PermissionRules,
    /// Last known context-window usage, so the meter shows before resuming.
    #[serde(default)]
    pub context: Option<ContextUsage>,
    /// The Claude config folder the session was last run in (its transcript
    /// is there). `None` for threads saved before this was recorded.
    #[serde(default)]
    pub claude_config_dir: Option<PathBuf>,
    /// Where the session was last working, if it moved from `cwd`.
    #[serde(default)]
    pub work_dir: Option<PathBuf>,
    /// The folder the session last worked in before the thread was moved to
    /// `cwd`, until the session runs there (see `Thread::move_to_folder`).
    #[serde(default)]
    pub moved_from: Option<PathBuf>,
    /// Messages steered or queued and not yet in the transcript.
    #[serde(default)]
    pub outbox: Vec<Outgoing>,
    /// When the prompt cache was last refreshed, and its lifetime.
    #[serde(default)]
    pub cache: Option<CacheState>,
    /// A fork whose first message starts a new session from `session_id`'s.
    #[serde(default)]
    pub fork_pending: bool,
    /// With `fork_pending`: only `session_id`'s conversation up to this
    /// checkpoint.
    #[serde(default)]
    pub resume_at: Option<String>,
    /// The session's latest checkpoint: where a fork from now on starts.
    #[serde(default)]
    pub checkpoint: Option<ResumePoint>,
    /// Imported from another app: where from.
    #[serde(default)]
    pub imported: Option<ImportOrigin>,
    /// Git was making the worktree the thread moved into when this was
    /// saved: the folder it was in before (`cwd` is the worktree's).
    #[serde(default)]
    pub worktree_pending: Option<PathBuf>,
    /// The outbox id of the message that was waiting for the session's
    /// transcript to be brought over when this was saved (see
    /// `Thread::prepare_resume`).
    #[serde(default)]
    pub resume_pending: Option<u64>,
    /// The worktree Claude Code makes when the first session starts.
    #[serde(default)]
    pub worktree: Option<String>,
    /// Background commands, monitors and subagents its sessions ran.
    #[serde(default)]
    pub tasks: Tasks,
    /// A turn ended that the user hasn't looked at yet.
    #[serde(default)]
    pub finished_unseen: bool,
    /// Tokens per API request and per turn. Empty for threads saved before
    /// they were recorded.
    #[serde(default)]
    pub tokens: TokenLog,
    pub items: Vec<Item>,
}

/// Borrowing twin of [`ThreadSnapshot`] so saving doesn't clone the transcript.
#[derive(Serialize)]
pub struct ThreadSnapshotRef<'a> {
    pub id: &'a str,
    pub title: Option<&'a str>,
    pub cwd: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub mode: PermissionMode,
    pub session_id: Option<&'a str>,
    pub total_cost: f64,
    pub created_at: u64,
    pub updated_at: u64,
    pub plugin_source: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<&'a ThreadParent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "PermissionRules::is_empty")]
    pub rules: &'a PermissionRules,
    pub context: Option<&'a ContextUsage>,
    pub claude_config_dir: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<&'a Path>,
    pub outbox: &'a [Outgoing],
    pub cache: Option<CacheState>,
    pub fork_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<&'a ResumePoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported: Option<&'a ImportOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_pending: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_pending: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<&'a str>,
    #[serde(skip_serializing_if = "Tasks::is_empty")]
    pub tasks: &'a Tasks,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub finished_unseen: bool,
    #[serde(skip_serializing_if = "TokenLog::is_empty")]
    pub tokens: &'a TokenLog,
    pub items: &'a [Item],
}

/// The index. A missing one is empty; one that won't parse is moved aside
/// (see [`load_json`]): every save rewrites it, so it wouldn't last long.
pub fn load_index() -> Index {
    let path = data_dir().join("index.json");
    FIRST_RUN.get_or_init(|| !path.exists());
    load_json(&path, SetAside::Move).unwrap_or_default()
}

/// Whether there was no saved state (no `index.json`) when the app first
/// loaded it: its first run on this data folder. A restart in place finds
/// the one the run before saved, so it's about the data, not the process.
static FIRST_RUN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// See [`FIRST_RUN`]. False before the index is loaded.
pub fn first_run() -> bool {
    FIRST_RUN.get().copied().unwrap_or(false)
}

/// A thread's saved state. `Ok(None)`: it has no file. `Err`: the file is
/// there but couldn't be read or parsed (logged). It's left in place: it may
/// be a newer build's, which reads it fine.
pub fn load_thread(id: &str) -> Result<Option<ThreadSnapshot>, String> {
    let bytes = match std::fs::read(thread_path(id)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            log!("[store] couldn't read thread {id}: {err}");
            return Err(err.to_string());
        }
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|err| {
        log!("[store] couldn't parse thread {id}: {err}");
        err.to_string()
    })
}

/// How [`load_json`] keeps a file that won't load from the save that would
/// replace it with the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetAside {
    /// Rename it: for a file that's saved over soon anyway.
    Move,
    /// Copy it, leaving it where a build that can read it (a newer one)
    /// still finds it, until a change is saved over it. No new copy if one
    /// with the same bytes is kept already, so each launch doesn't add one.
    Copy,
}

/// Read a JSON file. `None` if it's missing, can't be read or won't parse
/// (the last two logged). One that can't be read or won't parse is set
/// aside first (see [`set_aside`]), so saving the defaults the caller falls
/// back to doesn't lose what was in it.
pub fn load_json<T: DeserializeOwned>(path: &Path, how: SetAside) -> Option<T> {
    let (err, bytes) = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => return Some(value),
            Err(err) => (format!("couldn't parse {}: {err}", path.display()), Some(bytes)),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => (format!("couldn't read {}: {err}", path.display()), None),
    };
    let verb = match how {
        SetAside::Move => "moved",
        SetAside::Copy => "copied",
    };
    match set_aside(path, how, bytes.as_deref()) {
        Ok(Some(kept)) => log!("[store] {err}; {verb} it to {} and started afresh", kept.display()),
        Ok(None) => log!("[store] {err}; started afresh (a copy of it is kept already)"),
        Err(aside_err) => log!("[store] {err}; couldn't set it aside either: {aside_err}"),
    }
    None
}

/// Keep `path` as `<name>.corrupt-<unix time>` beside it (with `-2`, `-3`, …
/// if that's taken). Returns where, or `None` if it's [`SetAside::Copy`] and
/// a copy of `bytes` (what's in it, if it could be read) is kept already.
pub fn set_aside(
    path: &Path,
    how: SetAside,
    bytes: Option<&[u8]>,
) -> std::io::Result<Option<PathBuf>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if how == SetAside::Copy
        && let Some(bytes) = bytes
        && kept_already(path, &name, bytes)
    {
        return Ok(None);
    }
    let stem = format!("{name}.corrupt-{}", now_unix());
    let mut kept = path.with_file_name(&stem);
    let mut n = 1;
    while kept.exists() {
        n += 1;
        kept = path.with_file_name(format!("{stem}-{n}"));
    }
    match how {
        SetAside::Move => std::fs::rename(path, &kept)?,
        SetAside::Copy => _ = std::fs::copy(path, &kept)?,
    }
    Ok(Some(kept))
}

/// Whether a `<name>.corrupt-…` beside `path` holds `bytes`.
fn kept_already(path: &Path, name: &str, bytes: &[u8]) -> bool {
    let prefix = format!("{name}.corrupt-");
    let Some(Ok(entries)) = path.parent().map(std::fs::read_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_string_lossy().starts_with(&prefix)
            && std::fs::read(entry.path()).is_ok_and(|kept| kept == bytes)
    })
}

/// For `#[serde(default, deserialize_with = "…")]` on an `Option` field: a
/// value this build can't read (an enum case a newer build added) becomes
/// `None` instead of failing the whole file.
pub fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

pub fn encode_index(index: &Index) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(index)?)
}

pub fn encode_thread(snapshot: &ThreadSnapshotRef) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(snapshot)?)
}

/// Pending writes, produced on the main thread and flushed off it.
pub struct SaveBatch {
    /// When it was collected, relative to other batches: a later batch's
    /// copy of a file is the newer one (see [`SaveBatch::write`]).
    seq: u64,
    pub index: Option<Vec<u8>>,
    pub threads: Vec<ThreadWrite>,
    pub deleted: Vec<String>,
}

/// A thread's file, to write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadWrite {
    pub id: String,
    pub bytes: Vec<u8>,
    /// Its place in the order of writes (see [`SaveBatch::seq`]): `None`,
    /// the batch it's in. One a failed save handed back keeps the place of
    /// the batch it failed in, so a later try never lands over a newer copy
    /// written since.
    pub seq: Option<u64>,
}

impl ThreadWrite {
    /// A copy collected now.
    pub fn new(id: String, bytes: Vec<u8>) -> Self {
        ThreadWrite { id, bytes, seq: None }
    }

    /// Whether a write later than this one's place has written or deleted
    /// its file, which is then newer than these bytes. One without a place
    /// yet (collected since the last batch) is the newest there is.
    pub fn superseded(&self) -> bool {
        self.superseded_in(&data_dir())
    }

    fn superseded_in(&self, dir: &Path) -> bool {
        let Some(seq) = self.seq else {
            return false;
        };
        let path = dir.join("threads").join(format!("{}.json", self.id));
        let written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
        written.get(&path).is_some_and(|&newer| newer > seq)
    }
}

/// What a [`SaveBatch`] couldn't write, to save again.
#[derive(Debug)]
pub struct SaveError {
    /// Threads whose files weren't written (each with its place in the
    /// order of writes set).
    pub threads: Vec<ThreadWrite>,
    /// The index wasn't written.
    pub index: bool,
    /// The first error.
    pub error: anyhow::Error,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files = self.threads.len() + usize::from(self.index);
        write!(f, "{files} file(s) not saved, first: {:#}", self.error)
    }
}

impl std::error::Error for SaveError {}

/// Hands out [`SaveBatch::seq`].
static NEXT_BATCH: AtomicU64 = AtomicU64::new(1);

/// Each file a batch wrote (or deleted) → that batch's `seq`. Locked while a
/// batch writes, so batches write one at a time.
static WRITTEN: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

impl SaveBatch {
    /// An empty batch, ordered after every batch started before it. Start
    /// it on the main thread, as the state it holds is collected.
    pub fn start() -> Self {
        SaveBatch {
            seq: NEXT_BATCH.fetch_add(1, Ordering::Relaxed),
            index: None,
            threads: Vec::new(),
            deleted: Vec::new(),
        }
    }

    /// Its place in the order of writes.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_none() && self.threads.is_empty() && self.deleted.is_empty()
    }

    /// Write it into the data dir. Batches write one at a time, and a file a
    /// later batch has already written is left alone, so a debounced save
    /// finishing late can't put an older copy back. A failed file doesn't
    /// stop the others; the error says which to save again.
    pub fn write(self) -> Result<(), SaveError> {
        self.write_to(&data_dir())
    }

    fn write_to(self, dir: &Path) -> Result<(), SaveError> {
        // Held throughout: batches write one at a time.
        let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = self.seq;
        // Whether no later copy than `seq`'s has written `path` yet. A file
        // is marked only once written, so if a write fails, an older batch
        // still pending may write its copy (better than none).
        let ours = |written: &BTreeMap<PathBuf, u64>, path: &Path, seq: u64| {
            written.get(path).is_none_or(|&newer| newer <= seq)
        };
        let mut errors = Vec::new();
        let mut failed_threads = Vec::new();
        let mut failed_index = false;
        let threads_dir = dir.join("threads");
        if let Err(err) = std::fs::create_dir_all(&threads_dir) {
            errors.push(
                anyhow::Error::from(err)
                    .context(format!("couldn't make {}", threads_dir.display())),
            );
        }
        for write in self.threads {
            let path = threads_dir.join(format!("{}.json", write.id));
            let seq = write.seq.unwrap_or(seq);
            if !ours(&written, &path, seq) {
                continue;
            }
            match write_atomic(&path, &write.bytes) {
                Ok(()) => _ = written.insert(path, seq),
                Err(err) => {
                    errors.push(err);
                    failed_threads.push(ThreadWrite { seq: Some(seq), ..write });
                }
            }
        }
        for id in self.deleted {
            let path = threads_dir.join(format!("{id}.json"));
            if !ours(&written, &path, seq) {
                continue;
            }
            match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    log!("[store] couldn't delete {}: {err}", path.display());
                }
                _ => _ = written.insert(path, seq),
            }
        }
        if let Some(index) = self.index {
            let path = dir.join("index.json");
            if ours(&written, &path, seq) {
                match write_atomic(&path, &index) {
                    Ok(()) => _ = written.insert(path, seq),
                    Err(err) => {
                        errors.push(err);
                        failed_index = true;
                    }
                }
            }
        }
        drop(written);
        match errors.into_iter().next() {
            None => Ok(()),
            Some(error) => Err(SaveError { threads: failed_threads, index: failed_index, error }),
        }
    }
}

/// Pacing for a save that keeps failing (a full disk, a folder made
/// read-only): when to try again, waiting twice as long after each failure
/// in a row up to a cap, and which failures are worth a log line.
#[derive(Debug)]
pub struct Retry {
    first: Duration,
    max: Duration,
    /// Failures in a row.
    failures: u32,
    /// When the last one was.
    last: Option<Instant>,
    /// Not before then.
    next: Option<Instant>,
    /// The last failure's error, to log only a new one.
    error: Option<String>,
}

impl Retry {
    /// Wait `first` after the first failure, doubling up to `max`.
    pub const fn new(first: Duration, max: Duration) -> Self {
        Retry { first, max, failures: 0, last: None, next: None, error: None }
    }

    /// How long until the last failure was `first` ago (zero if it was, or
    /// there's none): when a hint that things went right elsewhere is worth
    /// trying sooner than [`Retry::delay`] on.
    pub fn until_settled(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |last| (last + self.first).saturating_duration_since(now))
    }

    /// Whether it's time to try (always, unless the last try failed).
    pub fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    /// How long until it's [`Retry::due`] (zero if it is).
    pub fn until_due(&self, now: Instant) -> Duration {
        self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(now))
    }

    /// How long to wait after the failures so far.
    pub fn delay(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(20);
        self.first.saturating_mul(1 << doublings).min(self.max)
    }

    /// Failures in a row so far.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Note a failure (`error`: what went wrong, without what differs from
    /// file to file). Whether it's news worth logging: the first failure,
    /// or a different error from the last one.
    pub fn failed(&mut self, error: &str, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.last = Some(now);
        self.next = Some(now + self.delay());
        let news = self.error.as_deref() != Some(error);
        if news {
            self.error = Some(error.to_owned());
        }
        news
    }

    /// Note a success. Whether it had been failing.
    pub fn succeeded(&mut self) -> bool {
        self.last = None;
        self.next = None;
        self.error = None;
        std::mem::take(&mut self.failures) > 0
    }
}

/// Write a file whole or not at all: it's written beside `path` under a name
/// of its own, then renamed over it, so a crash mid-write leaves the old one
/// and two writers can't mix their bytes.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("couldn't write {}", path.display()))
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Now, in unix milliseconds.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    type Map = BTreeMap<String, u32>;

    #[test]
    fn a_file_that_wont_parse_is_moved_aside() {
        let dir = temp_dir();
        let path = dir.join("index.json");
        assert_eq!(load_json::<Map>(&path, SetAside::Move), None);
        std::fs::write(&path, r#"{"a": 1}"#).unwrap();
        assert_eq!(load_json(&path, SetAside::Move), Some(Map::from([("a".to_owned(), 1)])));
        std::fs::write(&path, "{\"a\": ").unwrap();
        assert_eq!(load_json::<Map>(&path, SetAside::Move), None);
        let names = files(&dir);
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("index.json.corrupt-"), "{names:?}");
        // Twice in a second doesn't overwrite the first one kept.
        std::fs::write(&path, "nope").unwrap();
        assert_eq!(load_json::<Map>(&path, SetAside::Move), None);
        assert_eq!(files(&dir).len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_wont_parse_is_copied_aside_once() {
        let dir = temp_dir();
        let path = dir.join("ui.json");
        std::fs::write(&path, "{\"a\": ").unwrap();
        assert_eq!(load_json::<Map>(&path, SetAside::Copy), None);
        // Left in place, for a build that can read it.
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\": ");
        let names = files(&dir);
        assert_eq!(names.len(), 2);
        assert!(names[1].starts_with("ui.json.corrupt-"), "{names:?}");
        // The next launch doesn't copy it again; something else would be.
        assert_eq!(load_json::<Map>(&path, SetAside::Copy), None);
        assert_eq!(files(&dir).len(), 2);
        std::fs::write(&path, "nope").unwrap();
        assert_eq!(load_json::<Map>(&path, SetAside::Copy), None);
        assert_eq!(files(&dir).len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retries_back_off_and_log_only_news() {
        let first = Duration::from_secs(5);
        let mut retry = Retry::new(first, Duration::from_secs(60));
        let now = Instant::now();
        assert!(retry.due(now));
        assert_eq!(retry.until_settled(now), Duration::ZERO);
        assert!(retry.failed("disk full", now));
        assert!(!retry.due(now + Duration::from_secs(4)));
        assert_eq!(retry.until_settled(now + Duration::from_secs(4)), Duration::from_secs(1));
        assert!(retry.due(now + first));
        assert_eq!(retry.until_settled(now + Duration::from_secs(9)), Duration::ZERO);
        assert!(!retry.failed("disk full", now));
        assert_eq!(retry.delay(), Duration::from_secs(10));
        assert!(retry.failed("permission denied", now));
        assert_eq!(retry.delay(), Duration::from_secs(20));
        for _ in 0..100 {
            retry.failed("permission denied", now);
        }
        assert_eq!(retry.delay(), Duration::from_secs(60));
        assert_eq!(retry.failures(), 103);
        assert!(retry.succeeded());
        assert!(!retry.succeeded());
        assert!(retry.due(now));
        assert_eq!(retry.delay(), first);
        // After a success the same error is news again.
        assert!(retry.failed("permission denied", now));
    }

    #[test]
    fn an_unknown_mode_doesnt_fail_the_index() {
        let index: Index = serde_json::from_str(
            r#"{"projects":[{"path":"/p","threads":["t"]}],"active_thread":null,"last_mode":"Yolo"}"#,
        )
        .unwrap();
        assert_eq!(index.last_mode, None);
        assert_eq!(index.projects[0].threads, ["t"]);
        let index: Index =
            serde_json::from_str(r#"{"projects":[],"active_thread":null,"last_mode":"Ask"}"#)
                .unwrap();
        assert_eq!(index.last_mode, Some(PermissionMode::Ask));
        let index: Index = serde_json::from_str(r#"{"projects":[],"active_thread":null}"#).unwrap();
        assert_eq!(index.last_mode, None);
    }

    #[test]
    fn a_late_batch_doesnt_overwrite_a_newer_one() {
        let dir = temp_dir();
        let older = SaveBatch::start();
        let newer = SaveBatch::start();
        let fill = |mut batch: SaveBatch, text: &str| {
            batch.threads.push(ThreadWrite::new("a".into(), text.as_bytes().to_vec()));
            batch.index = Some(text.as_bytes().to_vec());
            batch
        };
        fill(newer, "new").write_to(&dir).unwrap();
        let mut older = fill(older, "old");
        older.threads.push(ThreadWrite::new("b".into(), b"only in the old one".to_vec()));
        older.write_to(&dir).unwrap();
        let read = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap();
        assert_eq!(read("threads/a.json"), "new");
        assert_eq!(read("index.json"), "new");
        assert_eq!(read("threads/b.json"), "only in the old one");
        // A later delete wins too, and no temp files are left.
        let mut delete = SaveBatch::start();
        delete.deleted.push("a".into());
        delete.write_to(&dir).unwrap();
        assert_eq!(files(&dir.join("threads")), ["b.json"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_writes_are_reported_and_dont_stop_the_others() {
        let dir = temp_dir();
        // A folder where the file goes: renaming over it fails.
        std::fs::create_dir_all(dir.join("threads/bad.json/x")).unwrap();
        let mut batch = SaveBatch::start();
        let seq = batch.seq;
        batch.threads.push(ThreadWrite::new("bad".into(), b"1".to_vec()));
        batch.threads.push(ThreadWrite::new("good".into(), b"2".to_vec()));
        batch.index = Some(b"{}".to_vec());
        let err = batch.write_to(&dir).unwrap_err();
        // Handed back with the place it had.
        let bad = ThreadWrite { id: "bad".into(), bytes: b"1".to_vec(), seq: Some(seq) };
        assert_eq!(err.threads, [bad]);
        assert!(!err.index);
        assert_eq!(std::fs::read(dir.join("threads/good.json")).unwrap(), b"2");
        assert_eq!(std::fs::read(dir.join("index.json")).unwrap(), b"{}");
        assert_eq!(files(&dir.join("threads")), ["bad.json", "good.json"]);
        // The failed file is still an older batch's to write.
        let written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(written.get(&dir.join("threads/bad.json")), None);
        drop(written);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copy_is_superseded_once_a_later_write_lands() {
        let dir = temp_dir();
        let failed = Some(SaveBatch::start().seq);
        let old = ThreadWrite { id: "a".into(), bytes: b"old".to_vec(), seq: failed };
        assert!(!old.superseded_in(&dir));
        let mut newer = SaveBatch::start();
        let newer_seq = Some(newer.seq);
        newer.threads.push(ThreadWrite::new("a".into(), b"new".to_vec()));
        newer.write_to(&dir).unwrap();
        assert!(old.superseded_in(&dir));
        // Not by its own write, nor one without a place yet.
        assert!(!ThreadWrite { seq: newer_seq, ..old.clone() }.superseded_in(&dir));
        assert!(!ThreadWrite { seq: None, ..old }.superseded_in(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_write_tried_again_doesnt_land_over_a_newer_copy() {
        let dir = temp_dir();
        // A batch couldn't write "old"; a newer one wrote "new" since.
        let failed = Some(SaveBatch::start().seq);
        let mut newer = SaveBatch::start();
        newer.threads.push(ThreadWrite::new("a".into(), b"new".to_vec()));
        newer.write_to(&dir).unwrap();
        let mut retry = SaveBatch::start();
        retry.threads.push(ThreadWrite { id: "a".into(), bytes: b"old".to_vec(), seq: failed });
        // Nothing newer of this one: it's written.
        retry.threads.push(ThreadWrite { id: "b".into(), bytes: b"old".to_vec(), seq: failed });
        retry.write_to(&dir).unwrap();
        assert_eq!(std::fs::read(dir.join("threads/a.json")).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("threads/b.json")).unwrap(), b"old");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
