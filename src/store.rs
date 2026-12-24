//! On-disk persistence for projects and threads.
//!
//! Conversation state lives in conversations.sqlite. Legacy JSON files are
//! imported together on first open and kept as a recovery copy.
pub mod database;
pub mod query;
pub mod usage;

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
    thread::{
        CacheState, InFlight, Item, Outgoing, PastSession, PermissionRules, ResumePoint,
        ThreadParent,
    },
    tokens::{TokenLog, TurnRecord},
};

pub fn data_dir() -> PathBuf {
    crate::locations::data_dir()
}

pub fn attachments_dir() -> PathBuf {
    data_dir().join("attachments")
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
    /// The [`ArchivedEntry::archive_gen`] the next archiving gets, so
    /// generations aren't reused across restarts even once the entries
    /// that had them are gone. 0 in an index saved before generations.
    #[serde(default)]
    pub next_archive_gen: u64,
    /// The conversations with no project (the "No project" group), each in
    /// a scratch folder the app made (see `crate::scratch`).
    #[serde(default, skip_serializing_if = "ProjectlessEntry::is_empty")]
    pub projectless: ProjectlessEntry,
    /// Which scratch folder each live thread holds (thread id → scratch
    /// id), so one whose file can't be read still holds its folder.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scratch_holders: BTreeMap<String, String>,
    /// Scratch folders whose last thread is deleted, to remove (tried again
    /// at launch until they're gone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scratch_reclaim: Vec<String>,
    /// Scratch folders of untouched threads that weren't kept: removed at
    /// the next launch if they're empty and nothing holds them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scratch_unused: Vec<String>,
}

/// The "No project" group in the index.
#[derive(Default, Serialize, Deserialize)]
pub struct ProjectlessEntry {
    /// Thread ids, in the user's order.
    #[serde(default)]
    pub threads: Vec<String>,
    /// The threads pinned to the top of its list, in their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
}

impl ProjectlessEntry {
    fn is_empty(&self) -> bool {
        self.threads.is_empty() && self.pinned.is_empty()
    }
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
    /// Who started it, so archived subthreads stay linked to their parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ThreadParent>,
    /// Unix seconds.
    pub updated_at: u64,
    pub archived_at: u64,
    /// Which archiving of the thread this is: a fresh one each time it's
    /// archived, never reused (see [`Index::next_archive_gen`]), so a paired
    /// device acting on an old list can't restore or delete a later copy.
    /// 0 in an index saved before generations; given one at load.
    #[serde(default)]
    pub archive_gen: u64,
    /// The scratch folder it holds (see `crate::scratch`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<String>,
    /// It goes back to the "No project" group, not to `project` (empty).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projectless: bool,
}

#[derive(Serialize, Deserialize)]
pub struct ProjectEntry {
    pub path: PathBuf,
    /// Thread ids, in the user's order (see [`Index::manual_order`]).
    pub threads: Vec<String>,
    /// The icon the user picked: a copy in the app's storage (see
    /// [`crate::project_icon`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
    /// The threads the user pinned to the top of its list, in their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
}

/// Everything needed to restore a thread.
#[derive(Serialize, Deserialize)]
#[expect(clippy::struct_excessive_bools, reason = "independent saved flags, not one state")]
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
    /// The thread it works for (`Thread::reports_to`).
    #[serde(default)]
    pub reports_to: Option<String>,
    /// The computers that may message it back (`Thread::reply_from`).
    #[serde(default)]
    pub reply_from: Vec<String>,
    /// Appended to every session's system prompt.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Extra environment for its processes (`Thread::env`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The thread's own permission rules.
    #[serde(default)]
    pub rules: PermissionRules,
    /// Last known context-window usage, so the meter shows before resuming.
    #[serde(default)]
    pub context: Option<ContextUsage>,
    /// How many times the conversation was compacted. 0 for threads saved
    /// before this was counted.
    #[serde(default)]
    pub compactions: u32,
    /// The Claude config folder the session was last run in (its transcript
    /// is there). `None` for threads saved before this was recorded.
    #[serde(default)]
    pub claude_config_dir: Option<PathBuf>,
    /// The provider's own state for the session (`Thread::session_state`).
    /// `None` for threads saved before it was kept: a Claude thread's
    /// `claude_config_dir` stands in for it then.
    #[serde(default)]
    pub session_state: Option<serde_json::Value>,
    /// The account it runs on, for its provider (`agent::accounts`);
    /// `None`: the default.
    #[serde(default)]
    pub account: Option<String>,
    /// Where the session was last working, if it moved from `cwd`.
    #[serde(default)]
    pub work_dir: Option<PathBuf>,
    /// The folder the session last worked in before the thread was moved to
    /// `cwd`, until the session runs there (see `Thread::move_to_folder`).
    #[serde(default)]
    pub moved_from: Option<PathBuf>,
    /// The folder the thread's session began in, once it has moved away
    /// from it, which its agent is told whenever its session starts (see
    /// `Thread::move_to_folder`).
    #[serde(default)]
    pub began_in: Option<PathBuf>,
    /// Messages steered or queued and not yet in the transcript.
    #[serde(default)]
    pub outbox: Vec<Outgoing>,
    /// Messages written to start a turn and not acknowledged yet (see
    /// `Thread::in_flight`).
    #[serde(default)]
    pub in_flight: Vec<InFlight>,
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
    /// The outbox id of the message that was waiting for the folder's
    /// skills to be looked for when this was saved (see
    /// `Thread::prepare_skills`).
    #[serde(default)]
    pub skills_pending: Option<u64>,
    /// The scratch folder the thread holds (see `crate::scratch`).
    #[serde(default)]
    pub scratch: Option<String>,
    /// The outbox id of the message that was waiting for the thread's
    /// scratch folder to be made when this was saved (see
    /// `Thread::prepare_scratch`).
    #[serde(default)]
    pub scratch_pending: Option<u64>,
    /// A pending Claude-managed worktree from an earlier version.
    #[serde(default)]
    pub worktree: Option<String>,
    /// Background commands, monitors and subagents its sessions ran.
    #[serde(default)]
    pub tasks: Tasks,
    /// A turn ended that the user hasn't looked at yet.
    #[serde(default)]
    pub finished_unseen: bool,
    /// Its last turn ended on a question: the agent's message's item id
    /// (`Thread::asked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<u64>,
    /// What its last turn asked or said, in a line (`Thread::turn_line`).
    /// None from an older app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_line: Option<String>,
    /// Running in the background: finished/error alerts and unseen badges muted.
    #[serde(default)]
    pub background: bool,
    /// Brought back from the archive (`Thread::restored`).
    #[serde(default)]
    pub restored: bool,
    /// Tokens per API request and per turn. Empty for threads saved before
    /// they were recorded.
    #[serde(default)]
    pub tokens: TokenLog,
    /// Per-turn attribution and timing metadata. Empty for threads saved
    /// before turns were recorded.
    #[serde(default)]
    pub turns: Vec<TurnRecord>,
    /// Highest transcript item id copied from the parent thread when forked;
    /// items at or below this id belong to the original thread's usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_item: Option<u64>,
    /// Sessions it ran before being handed over to another provider.
    #[serde(default)]
    pub past_sessions: Vec<PastSession>,
    /// Handed over, and the new provider hasn't had the recap yet.
    #[serde(default)]
    pub handover_pending: bool,
    /// The read cursor (`Thread::unread_from`); `None` for threads saved
    /// before it, which load with everything read.
    #[serde(default)]
    pub unread_from: Option<u64>,
    pub items: Vec<Item>,
}

/// Borrowing twin of [`ThreadSnapshot`] so saving doesn't clone the transcript.
#[derive(Serialize)]
#[expect(clippy::struct_excessive_bools, reason = "independent saved flags, not one state")]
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
    pub reports_to: Option<&'a str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    pub reply_from: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "PermissionRules::is_empty")]
    pub rules: &'a PermissionRules,
    pub context: Option<&'a ContextUsage>,
    pub compactions: u32,
    /// Still written, from the session state, so an older build that reads
    /// only this finds the folder.
    pub claude_config_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_state: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub began_in: Option<&'a Path>,
    pub outbox: &'a [Outgoing],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub in_flight: &'a [InFlight],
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
    pub skills_pending: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scratch: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scratch_pending: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<&'a str>,
    #[serde(skip_serializing_if = "Tasks::is_empty")]
    pub tasks: &'a Tasks,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub finished_unseen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_line: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub restored: bool,
    #[serde(skip_serializing_if = "TokenLog::is_empty")]
    pub tokens: &'a TokenLog,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub turns: &'a [TurnRecord],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from_item: Option<u64>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub past_sessions: &'a [PastSession],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub handover_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread_from: Option<u64>,
    pub items: &'a [Item],
}

static FIRST_RUN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Whether this data folder was new at launch, so the welcome shows. Never
/// under `HAL_SKIP_ONBOARDING`.
pub fn first_run() -> bool {
    FIRST_RUN.get().copied().unwrap_or(false) && !crate::dev::skip_onboarding()
}

pub fn load_thread(id: &str) -> Result<Option<ThreadSnapshot>, String> {
    database::load(id).map_err(|error| {
        log!("[store] couldn't read thread {id}: {error:#}");
        format!("{error:#}")
    })
}

/// How [`load_json`] keeps a file that won't load from the save that would
/// replace it with the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetAside {
    #[cfg(test)]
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
        #[cfg(test)]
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
        #[cfg(test)]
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
    pub encoding_error: Option<anyhow::Error>,
    pub index: Option<Vec<u8>>,
    pub threads: Vec<ThreadWrite>,
    pub deleted: Vec<String>,
}

/// Encoded thread payload for [`ThreadWrite`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadPayload {
    /// Pre-serialized metadata JSON (`"items":[]`) and per-item `(item_id, json)`
    /// payloads, avoiding a `bytes -> Value -> String` round-trip in `database::put`.
    Split {
        metadata: String,
        items: Vec<(i64, String)>,
        /// True when any item in `items` is User, Tool, or TurnEnd.
        has_turn_items: bool,
    },
    /// Whole thread snapshot JSON bytes (legacy import, archived copies, and tests).
    Raw(Vec<u8>),
}

/// A thread's file, to write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadWrite {
    pub id: String,
    pub payload: ThreadPayload,
    /// None updates only an existing metadata row, leaving all items intact.
    pub from: Option<usize>,
    /// Its place in the order of writes (see [`SaveBatch::seq`]): `None`,
    /// the batch it's in. One a failed save handed back keeps the place of
    /// the batch it failed in, so a later try never lands over a newer copy
    /// written since.
    pub seq: Option<u64>,
}

impl ThreadWrite {
    /// A copy collected now from whole-snapshot JSON bytes.
    pub fn new(id: String, bytes: Vec<u8>) -> Self {
        ThreadWrite { id, payload: ThreadPayload::Raw(bytes), from: Some(0), seq: None }
    }

    /// A copy collected from pre-serialized metadata and item payloads.
    pub fn split(
        id: String,
        metadata: String,
        items: Vec<(i64, String)>,
        has_turn_items: bool,
        from: Option<usize>,
    ) -> Self {
        ThreadWrite {
            id,
            payload: ThreadPayload::Split { metadata, items, has_turn_items },
            from,
            seq: None,
        }
    }

    /// Whole-snapshot JSON bytes when constructed via [`Self::new`].
    pub fn raw_bytes(&self) -> Option<&[u8]> {
        match &self.payload {
            ThreadPayload::Raw(bytes) => Some(bytes),
            ThreadPayload::Split { .. } => None,
        }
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
    pub deleted: Vec<String>,
    /// The first error.
    pub error: anyhow::Error,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let records = self.threads.len() + self.deleted.len() + usize::from(self.index);
        write!(f, "{records} pending changes: {:#}", self.error)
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
            encoding_error: None,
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
        self.encoding_error.is_none()
            && self.index.is_none()
            && self.threads.is_empty()
            && self.deleted.is_empty()
    }

    /// Write it into the data dir. Batches write one at a time, and a file a
    /// later batch has already written is left alone, so a debounced save
    /// finishing late cannot put an older copy back. A failed transaction
    /// returns every affected change to the caller for retry.
    pub fn write(self) -> Result<(), SaveError> {
        self.write_to(database::database(), &data_dir())
    }

    fn write_to(mut self, db: Result<&turso::Database>, dir: &Path) -> Result<(), SaveError> {
        let seq = self.seq;
        let result = (|| -> Result<()> {
            if let Some(error) = self.encoding_error.take() {
                return Err(error);
            }
            let mut writer = database::write_lock();
            let db = db?;
            let key = |id: &str| dir.join("threads").join(format!("{id}.json"));
            let index_key = dir.join("index.json");
            let latest = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
            let current =
                |path: &Path, revision: u64| latest.get(path).is_none_or(|&n| n <= revision);
            let writes: Vec<_> = self
                .threads
                .iter()
                .filter(|w| current(&key(&w.id), w.seq.unwrap_or(seq)))
                .collect();
            let deletes: Vec<_> = self
                .deleted
                .iter()
                .map(String::as_str)
                .filter(|id| current(&key(id), seq))
                .collect();
            let index = self.index.as_deref().filter(|_| current(&index_key, seq));
            drop(latest);
            futures::executor::block_on(database::commit_locked(
                &mut writer,
                db,
                &writes,
                &deletes,
                index,
            ))?;
            let mut latest = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
            for w in writes {
                latest.insert(key(&w.id), w.seq.unwrap_or(seq));
            }
            for id in deletes {
                latest.insert(key(id), seq);
            }
            if index.is_some() {
                latest.insert(index_key, seq);
            }
            Ok(())
        })();
        result.map_err(|error| SaveError {
            threads: self
                .threads
                .into_iter()
                .map(|mut w| {
                    w.seq.get_or_insert(seq);
                    w
                })
                .collect(),
            deleted: self.deleted,
            index: self.index.is_some(),
            error,
        })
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

/// [`write_atomic`], and on disk when it returns: the new file is synced
/// before it's renamed over the old one, and its folder after (on macOS,
/// std's `sync_all` is `F_FULLFSYNC`), so a power loss leaves the old file
/// or the new one, never neither. Slow when the disk is: never on the main
/// thread.
pub fn write_durable(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.d{n}.tmp", std::process::id()));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        // Best effort: a leftover temp file is harmless.
        std::fs::remove_file(&tmp).ok();
    }
    written.with_context(|| format!("couldn't write {}", path.display()))?;
    // Windows can't open a folder to sync it, and NTFS journals the rename.
    if cfg!(windows) {
        return Ok(());
    }
    let folder =
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::File::open(folder)
        .and_then(|dir| dir.sync_all())
        .with_context(|| format!("couldn't sync {}", folder.display()))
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
}
