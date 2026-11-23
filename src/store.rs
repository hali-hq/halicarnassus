//! On-disk persistence for projects and threads.
//!
//! Layout (under `~/Library/Application Support/Halicarnassus`, or `$HAL_DATA_DIR`):
//!   index.json            projects, thread order, active thread, archived threads
//!   threads/<id>.json     one file per thread (metadata + transcript)
//!   attachments/<uuid>.*  images attached to messages

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    background::Tasks,
    agent::{ContextUsage, PermissionMode},
    import::ImportOrigin,
    thread::{CacheState, Item, Outgoing, PermissionRules, ThreadParent},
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
    #[serde(default)]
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
    /// Imported from another app: where from.
    #[serde(default)]
    pub imported: Option<ImportOrigin>,
    /// Git was making the worktree the thread moved into when this was
    /// saved: the folder it was in before (`cwd` is the worktree's).
    #[serde(default)]
    pub worktree_pending: Option<PathBuf>,
    /// The worktree Claude Code makes when the first session starts.
    #[serde(default)]
    pub worktree: Option<String>,
    /// Background commands, monitors and subagents its sessions ran.
    #[serde(default)]
    pub tasks: Tasks,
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
    pub imported: Option<&'a ImportOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_pending: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<&'a str>,
    #[serde(skip_serializing_if = "Tasks::is_empty")]
    pub tasks: &'a Tasks,
    pub items: &'a [Item],
}

pub fn load_index() -> Index {
    std::fs::read(data_dir().join("index.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn load_thread(id: &str) -> Option<ThreadSnapshot> {
    let bytes = std::fs::read(thread_path(id)).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(snapshot) => Some(snapshot),
        Err(err) => {
            eprintln!("[store] couldn't parse thread {id}: {err}");
            None
        }
    }
}

pub fn encode_index(index: &Index) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(index)?)
}

pub fn encode_thread(snapshot: &ThreadSnapshotRef) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(snapshot)?)
}

/// Pending writes, produced on the main thread and flushed off it.
#[derive(Default)]
pub struct SaveBatch {
    pub index: Option<Vec<u8>>,
    pub threads: Vec<(String, Vec<u8>)>,
    pub deleted: Vec<String>,
}

impl SaveBatch {
    pub fn is_empty(&self) -> bool {
        self.index.is_none() && self.threads.is_empty() && self.deleted.is_empty()
    }

    pub fn write(self) -> Result<()> {
        std::fs::create_dir_all(threads_dir())?;
        for (id, bytes) in self.threads {
            write_atomic(&thread_path(&id), &bytes)?;
        }
        for id in self.deleted {
            let _ = std::fs::remove_file(thread_path(&id));
        }
        if let Some(index) = self.index {
            write_atomic(&data_dir().join("index.json"), &index)?;
        }
        Ok(())
    }
}

/// Write a file whole or not at all: a crash mid-write leaves the old one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}
