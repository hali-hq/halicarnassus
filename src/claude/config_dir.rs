//! Which Claude Code config folder (`CLAUDE_CONFIG_DIR`) sessions run against,
//! and carrying a thread's session over when that changes.
//!
//! The provider saves its choice in its plugin storage. With nothing chosen, the CLI
//! inherits the app's environment: `$CLAUDE_CONFIG_DIR` if it was set when the
//! app started, else `~/.claude`.
//!
//! Claude Code keeps a session's transcript inside its config folder
//! (`projects/<encoded cwd>/<session id>.jsonl`), so `--resume` only works in
//! the folder the session was written to. Each thread records that folder;
//! when it resumes under a different one, [`prepare_resume`] copies the session
//! across first. The old folder keeps its copy.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use gpui::{App, Global};

use crate::plugins::{interests, runtime::wit::hal::plugin::host::Topic};

pub const ENV: &str = "CLAUDE_CONFIG_DIR";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// `~/.claude`: what the CLI uses when `CLAUDE_CONFIG_DIR` isn't set.
pub fn cli_default() -> PathBuf {
    home().join(".claude")
}

/// The folder used when none is chosen: the app's own `$CLAUDE_CONFIG_DIR`,
/// else `~/.claude`.
pub fn default_dir() -> PathBuf {
    std::env::var_os(ENV).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(cli_default)
}

/// Read the provider's persisted folder for transcript lookup, including when
/// the plugin is unloaded. Transitional installs still have it in settings.
fn active_dir() -> &'static std::sync::Mutex<Option<PathBuf>> {
    static DIR: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let kv = crate::plugins::config::load_kv(crate::agent::CLAUDE);
        let dir = match kv.get("config-dir") {
            Some(s) => (!s.is_empty()).then(|| PathBuf::from(s)),
            None => crate::settings::get(|s| s.claude_config_dir.clone()),
        };
        std::sync::Mutex::new(dir)
    })
}

pub fn chosen() -> Option<PathBuf> {
    active_dir().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

pub fn set_active(dir: Option<PathBuf>) {
    *active_dir().lock().unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

/// The folder new and resumed sessions use.
pub fn current() -> PathBuf {
    chosen().unwrap_or_else(default_dir)
}

/// Choose a folder (`None` or an empty string: the default). `~` is expanded.
/// The folder must exist: a new one has no login, and sessions can't log in.
pub fn validate(dir: Option<&str>) -> Result<Option<PathBuf>, String> {
    let dir = match dir.map(str::trim).filter(|d| !d.is_empty()) {
        None => None,
        Some(raw) => {
            let path = expand(raw);
            if !path.is_absolute() {
                return Err(format!("Use a full path, such as ~/.claude ({raw} isn't one)."));
            }
            if !path.is_dir() {
                return Err(format!(
                    "{} doesn't exist. Set it up first by running \
                     `CLAUDE_CONFIG_DIR={} claude` in a terminal and logging in.",
                    tidy(&path),
                    tidy(&path),
                ));
            }
            // The default is stored as "nothing chosen" so it keeps following
            // the environment.
            (path != default_dir()).then_some(path)
        }
    };
    Ok(dir)
}

fn expand(raw: &str) -> PathBuf {
    let path = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            home().join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(raw),
    };
    // Drop trailing slashes and `.` parts so equal folders compare equal.
    path.components().collect()
}

/// A path for display, with the home folder as `~`.
pub fn tidy(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if !home().as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

#[derive(Default)]
struct FolderChoices {
    found: Vec<String>,
    scanning: bool,
}

impl Global for FolderChoices {}

/// The last folder scan, available to Settings without touching the filesystem.
pub fn cached_found(cx: &App) -> &[String] {
    cx.try_global::<FolderChoices>().map_or(&[], |choices| choices.found.as_slice())
}

/// The inline picker opened in Claude Settings. Coalesce opens during a scan.
pub fn refresh_found(cx: &mut App) {
    refresh_found_in(home(), cx);
}

fn refresh_found_in(home: PathBuf, cx: &mut App) {
    let choices = cx.default_global::<FolderChoices>();
    if choices.scanning {
        return;
    }
    choices.scanning = true;
    let scan = cx.background_executor().spawn(async move {
        let mut dirs: Vec<_> = scan_home(&home).iter().map(|dir| tidy(dir)).collect();
        dirs.sort();
        dirs
    });
    cx.spawn(async move |cx| {
        let found = scan.await;
        cx.update(|cx| {
            let choices = cx.global_mut::<FolderChoices>();
            choices.scanning = false;
            if choices.found != found {
                choices.found = found;
                interests::bump(interests::Change::topic(Topic::Settings), cx);
            }
        });
    })
    .detach();
}

/// Candidate roots for finding a transcript when resuming a thread.
fn found() -> Vec<PathBuf> {
    let mut dirs = scan_home(&home());
    for extra in [default_dir(), current()] {
        if !dirs.contains(&extra) && extra.is_dir() {
            dirs.push(extra);
        }
    }
    dirs.sort();
    dirs
}

/// A home folder counts as a quick pick if Claude Code has used it.
fn scan_home(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".claude"))
        .map(|e| e.path())
        .filter(|p| looks_like_config(p))
        .collect()
}

fn looks_like_config(dir: &Path) -> bool {
    dir.is_dir()
        && ["projects", "settings.json", ".claude.json", "history.jsonl"]
            .iter()
            .any(|name| dir.join(name).exists())
}

/// Where a session's transcript is in a config folder, if it's there.
/// The transcript of `session_id` in the config folder `config`, if it's there.
pub fn find_session(config: &Path, session_id: &str) -> Option<PathBuf> {
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(config.join("projects"))
        .ok()?
        .flatten()
        .map(|project| project.path().join(&file))
        .find(|path| path.is_file())
}

/// The folder the session was last working in, from the end of its
/// transcript: every entry records the session's `cwd`, which follows a `cd`
/// or a move into a worktree. Reads only the last 128 KB; `None` if no whole
/// entry fits in that (or the file can't be read).
pub fn transcript_cwd(transcript: &Path) -> Option<PathBuf> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const TAIL: u64 = 128 * 1024;
    let mut file = std::fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut tail = Vec::new();
    #[expect(clippy::verbose_file_reads, reason = "reads from the seek on, not the whole file")]
    file.read_to_end(&mut tail).ok()?;
    // The first line may be cut off; it just won't parse.
    tail.split(|b| *b == b'\n').rev().find_map(|line| {
        let entry: serde_json::Value = serde_json::from_slice(line).ok()?;
        entry.get("cwd")?.as_str().map(PathBuf::from)
    })
}

/// What [`prepare_resume`] found.
#[derive(Debug, PartialEq)]
pub enum Resume {
    /// The session is in the target folder already.
    Ready,
    /// The session was copied from this folder.
    CopiedFrom(PathBuf),
    /// The folder the session was recorded in doesn't have it. Nothing was
    /// copied, and no other folder was used instead: a copy anywhere else may
    /// be older than the session's last run.
    SourceMissing(PathBuf),
    /// No folder has it (a thread saved before folders were recorded).
    Missing,
    /// The folder the session was recorded in is another account's: it's
    /// never read or copied from (it belongs to another login).
    OtherAccount(PathBuf),
    /// The folder the session was recorded in is no account's, and
    /// accounts were used ([`Sources::strict`]): nothing was read or copied.
    NoAccount(PathBuf),
}

/// Where a session may come from ([`prepare_resume`]).
#[derive(Debug, Default)]
pub struct Sources<'a> {
    /// The folders of accounts other than the thread's: never a source.
    pub others: &'a [PathBuf],
    /// Accounts were used: a recorded folder must be the thread's
    /// account's own (`target`), links resolved.
    pub strict: bool,
}

/// Make `session_id` resumable from `target`. `recorded` is the folder the
/// thread last ran in (`None` for threads saved before folders were tracked).
///
/// With a recorded folder, only that folder is a source: it has the newest
/// transcript, so it wins over a copy already in `target` (left there by an
/// earlier switch), and a missing session there is [`Resume::SourceMissing`]
/// rather than a stale copy from `target` or another folder. Only threads
/// with no recorded folder look in `target` and then the other known folders.
/// Neither ever reads `sources.others` (the folders of accounts other than the
/// thread's: a session there belongs to another login), links resolved; with
/// [`Sources::strict`], a recorded folder that isn't `target` isn't read
/// either. Reads the filesystem: never on the main thread.
pub fn prepare_resume(
    session_id: &str,
    recorded: Option<&Path>,
    target: &Path,
    sources: &Sources<'_>,
) -> Result<Resume> {
    let others = sources.others;
    if let Some(recorded) = recorded {
        let real = real(recorded);
        if others.iter().any(|o| self::real(o) == real) {
            return Ok(Resume::OtherAccount(recorded.to_owned()));
        }
        let in_target = real == self::real(target);
        if sources.strict && !in_target {
            return Ok(Resume::NoAccount(recorded.to_owned()));
        }
        let Some(transcript) = find_session(recorded, session_id) else {
            return Ok(Resume::SourceMissing(recorded.to_owned()));
        };
        if in_target {
            return Ok(Resume::Ready);
        }
        copy_session(recorded, &transcript, session_id, target)?;
        return Ok(Resume::CopiedFrom(recorded.to_owned()));
    }
    if find_session(target, session_id).is_some() {
        return Ok(Resume::Ready);
    }
    let mut candidates = vec![default_dir(), cli_default()];
    candidates.extend(found());
    candidates.dedup();
    resume_from(session_id, target, &candidates, others)
}

/// [`prepare_resume`] for a thread with no recorded folder, its session not
/// in `target`: copy it from the first of `candidates` that has it, never
/// from `target` itself or one of `others` (symlinks resolved).
fn resume_from(
    session_id: &str,
    target: &Path,
    candidates: &[PathBuf],
    others: &[PathBuf],
) -> Result<Resume> {
    let others: Vec<PathBuf> = others.iter().map(|p| real(p)).collect();
    let target_real = real(target);
    for source in candidates.iter().filter(|c| {
        let c = real(c);
        c != target_real && !others.contains(&c)
    }) {
        if let Some(transcript) = find_session(source, session_id) {
            copy_session(source, &transcript, session_id, target)?;
            return Ok(Resume::CopiedFrom(source.clone()));
        }
    }
    Ok(Resume::Missing)
}

/// `path` with links resolved, or as it is when it can't be.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Copy the transcript, its sibling folder (subagent transcripts, large tool
/// results) and its file history (for rewinding) from `source` to `target`,
/// replacing what's there.
fn copy_session(source: &Path, transcript: &Path, session_id: &str, target: &Path) -> Result<()> {
    let project = transcript
        .parent()
        .and_then(Path::file_name)
        .context("transcript has no project folder")?;
    let target_project = target.join("projects").join(project);
    std::fs::create_dir_all(&target_project)
        .with_context(|| format!("creating {}", target_project.display()))?;

    // Write the transcript last and atomically: it's what marks the session
    // as present, so a half-finished copy is retried next time.
    let extras = [
        (transcript.with_file_name(session_id), target_project.join(session_id)),
        (
            source.join("file-history").join(session_id),
            target.join("file-history").join(session_id),
        ),
    ];
    for (from, to) in extras {
        if from.is_dir() {
            copy_dir(&from, &to).with_context(|| format!("copying {}", from.display()))?;
        }
    }
    let to = target_project.join(format!("{session_id}.jsonl"));
    let tmp = to.with_extension("jsonl.hal-tmp");
    std::fs::copy(transcript, &tmp).with_context(|| format!("copying {}", transcript.display()))?;
    std::fs::rename(&tmp, &to).with_context(|| format!("moving {} into place", to.display()))?;
    Ok(())
}

/// What [`copy_for_move`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum MoveCopy {
    /// The session's newer files are in place in the destination, and what
    /// they replaced is kept until the caller decides
    /// ([`Published::keep`] or [`Published::undo`]).
    Published(Published),
    /// The destination has everything the source has, as new or newer:
    /// nothing was written.
    AlreadyThere,
}

/// A copy in place in the destination, with what it replaced set aside:
/// the move's owner keeps it or undoes it, once, off the main thread.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a publication is kept or undone"]
pub struct Published {
    stage: PathBuf,
    /// (destination, where what it had went), in the order they were put
    /// in place.
    done: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Published {
    /// The move took it: what it replaced (older copies) goes.
    pub fn keep(self) {
        remove_stage(&self.stage);
    }

    /// The move didn't take it (it was cancelled, or its thread went):
    /// put back what the destination had. If that fails, what it had stays
    /// in the staging folder, and the error says where.
    pub fn undo(self) -> anyhow::Result<()> {
        match undo(&self.stage, &self.done, MoveCopyError::Checked(MoveCheck::Stale)) {
            Publish::Undone(_) => {
                remove_stage(&self.stage);
                Ok(())
            }
            Publish::Kept(err) => Err(anyhow::anyhow!("{err:?}")),
        }
    }
}

/// Why [`copy_for_move`] copied nothing into place.
#[derive(Debug)]
pub enum MoveCopyError {
    /// The recorded folder doesn't have the session.
    SourceMissing(PathBuf),
    /// The recorded folder is another account's: never read.
    OtherAccount(PathBuf),
    /// A file of the destination's copy of the session (this one) has what
    /// the source's doesn't: it's never written over.
    Diverged(PathBuf),
    /// What [`MoveCheck`] said when it stopped the copy.
    Checked(MoveCheck),
    /// Reading, copying or publishing failed (a disk error). Whatever the
    /// destination had is back in place, unless the message says where
    /// it's kept.
    Failed(anyhow::Error),
}

/// Whether a copy may still publish, asked before each step of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveCheck {
    /// It may.
    Current,
    /// The move it was for is over (another pick, a cancel, a newer copy).
    Stale,
    /// The destination account can't take it now, for this reason (it's
    /// held, gone, or its folder changed).
    Held(String),
    /// The destination's provider isn't ready (just restarted).
    NotReady,
}

/// Most files and folders [`copy_for_move`] takes from one session's
/// subtrees, and how deep it goes: a session's own folders hold subagent
/// transcripts, large tool results and file history, far fewer.
const MOVE_MAX_ENTRIES: usize = 100_000;
const MOVE_MAX_DEPTH: usize = 16;

/// Copy session `session_id` for an account move
/// (docs/design/provider-accounts.md §3 "The copy"): from the folder it
/// was recorded in (`from`) only, never scanning others, into `target`.
///
/// - `from` must not be one of `others` (other accounts' folders, links
///   resolved): it's never read then. If it's `target` itself, there's
///   nothing to copy.
/// - No link is followed, at any depth: each folder on the way to the
///   files read or written, in either account, must be a real one.
/// - One rule for every file, the transcript
///   `projects/<project>/<id>.jsonl` and each regular file under
///   `projects/<project>/<id>/` and `file-history/<id>/` alike: the
///   destination's is replaced only when it's an older copy of the
///   source's (a prefix of it); one that's as new or newer stays; one with
///   what the source's doesn't have refuses the whole copy. Files only the
///   destination has stay; files only the source has are added.
/// - Files are staged in `target` first (`stage_tag` makes the folder this
///   copy's alone), each checked against its source's size. Then, under
///   the (session, destination) lock, each step of the publication asks
///   `check` first, and moves what it replaces aside; a step that fails
///   or is stopped puts everything back. The transcript goes in last.
/// - What's replaced stays aside until the caller keeps or undoes the
///   publication ([`Published`]): that's the move's decision, not this.
///
/// No process writes the session meanwhile, in either folder: the caller
/// makes sure of that. Reads and writes the filesystem: never on the main
/// thread.
pub fn copy_for_move(
    session_id: &str,
    from: &Path,
    target: &Path,
    others: &[PathBuf],
    stage_tag: &str,
    check: &dyn Fn() -> MoveCheck,
) -> Result<MoveCopy, MoveCopyError> {
    let failed = MoveCopyError::Failed;
    match check() {
        MoveCheck::Current => {}
        stop => return Err(MoveCopyError::Checked(stop)),
    }
    if !valid_session_id(session_id) {
        return Err(failed(anyhow::anyhow!("“{session_id}” isn't a Claude Code session id")));
    }
    let from_real = real(from);
    let target_real = real(target);
    if from_real == target_real {
        return match find_transcript(&from_real, session_id).map_err(failed)? {
            Some(_) => Ok(MoveCopy::AlreadyThere),
            None => Err(MoveCopyError::SourceMissing(from.to_owned())),
        };
    }
    if others.iter().any(|o| real(o) == from_real) {
        return Err(MoveCopyError::OtherAccount(from.to_owned()));
    }
    let Some(transcript) = find_transcript(&from_real, session_id).map_err(failed)? else {
        return Err(MoveCopyError::SourceMissing(from.to_owned()));
    };
    let project = transcript
        .parent()
        .and_then(Path::file_name)
        .map(ToOwned::to_owned)
        .ok_or_else(|| failed(anyhow::anyhow!("transcript has no project")))?;
    // The source's extras, in real folders only.
    let source_session = real_dir(&transcript.with_file_name(session_id)).map_err(failed)?;
    let source_history = match real_dir(&from_real.join("file-history")).map_err(failed)? {
        Some(root) => real_dir(&root.join(session_id)).map_err(failed)?,
        None => None,
    };
    let dest_project =
        real_dirs(&target_real, &[Path::new("projects"), Path::new(&project)]).map_err(failed)?;
    let dest_transcript = dest_project.join(format!("{session_id}.jsonl"));
    let take_transcript = match relation(&transcript, &dest_transcript).map_err(failed)? {
        Relation::Absent | Relation::Older => true,
        Relation::Same | Relation::Newer => false,
        Relation::Diverged => return Err(MoveCopyError::Diverged(dest_transcript)),
    };
    // The destination's history root, if it has one: a real folder.
    let dest_history_root = real_dir(&target_real.join("file-history")).map_err(failed)?;
    let dest_session = dest_project.join(session_id);
    let dest_history = target_real.join("file-history").join(session_id);
    // Inside the destination, so publishing is a rename on one disk.
    let stage = dest_project.join(format!(".hal-move-{session_id}-{stage_tag}"));
    std::fs::create_dir(&stage)
        .with_context(|| format!("creating {}", stage.display()))
        .map_err(failed)?;
    let mut parts = vec![];
    let mut entries = 0;
    let staging = || -> Result<(), MoveCopyError> {
        let subtrees = [
            (source_session, &dest_session, "session"),
            (source_history, &dest_history, "history"),
        ];
        for (source, dest, name) in subtrees {
            let Some(source) = source else { continue };
            let staged = stage.join(name);
            // The destination's own, with the source's newer files over it.
            let existing = match name {
                "history" if dest_history_root.is_none() => None,
                _ => real_dir(dest).map_err(failed)?,
            };
            if let Some(existing) = existing {
                copy_tree(&existing, &staged, 0, &mut entries).map_err(failed)?;
            }
            if overlay(&source, &staged, 0, &mut entries)? {
                parts.push((staged, dest.clone()));
            }
        }
        if take_transcript {
            let staged = stage.join("transcript.jsonl");
            copy_checked(&transcript, &staged).map_err(failed)?;
            parts.push((staged, dest_transcript.clone()));
        }
        Ok(())
    };
    let result = match staging() {
        Ok(()) if parts.is_empty() => match check() {
            MoveCheck::Current => Ok(MoveCopy::AlreadyThere),
            stop => Err(Publish::Undone(MoveCopyError::Checked(stop))),
        },
        Ok(()) => {
            publish_move(session_id, &target_real, &stage, &parts, check).map(MoveCopy::Published)
        }
        Err(err) => Err(Publish::Undone(err)),
    };
    match result {
        // What it replaced stays in the staging folder until it's decided.
        Ok(MoveCopy::Published(published)) => Ok(MoveCopy::Published(published)),
        Ok(MoveCopy::AlreadyThere) => {
            remove_stage(&stage);
            Ok(MoveCopy::AlreadyThere)
        }
        Err(Publish::Undone(err)) => {
            remove_stage(&stage);
            Err(err)
        }
        // What the destination had is in the staging folder: it stays.
        Err(Publish::Kept(err)) => Err(err),
    }
}

/// Put the source's regular files under `from` over the staged copy of
/// the destination's (`to`), file by file: a file `to` lacks, or has an
/// older copy of (a prefix), is taken; one as new or newer stays; one
/// with what the source's doesn't have refuses. Whether anything was
/// taken. Not following links, bounded like [`copy_tree`].
fn overlay(
    from: &Path,
    to: &Path,
    depth: usize,
    entries: &mut usize,
) -> Result<bool, MoveCopyError> {
    let failed = MoveCopyError::Failed;
    if depth > MOVE_MAX_DEPTH {
        return Err(failed(anyhow::anyhow!("{} is nested too deeply", from.display())));
    }
    std::fs::create_dir_all(to)
        .with_context(|| format!("creating {}", to.display()))
        .map_err(failed)?;
    let listing = std::fs::read_dir(from)
        .with_context(|| format!("listing {}", from.display()))
        .map_err(failed)?;
    let mut taken = false;
    for entry in listing {
        let entry = entry.with_context(|| format!("listing {}", from.display())).map_err(failed)?;
        *entries += 1;
        if *entries > MOVE_MAX_ENTRIES {
            return Err(failed(anyhow::anyhow!("the session has too many files")));
        }
        let kind = entry
            .file_type()
            .with_context(|| format!("reading {}", entry.path().display()))
            .map_err(failed)?;
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            taken |= overlay(&entry.path(), &dest, depth + 1, entries)?;
        } else if kind.is_file() {
            match relation(&entry.path(), &dest).map_err(failed)? {
                Relation::Absent | Relation::Older => {
                    copy_checked(&entry.path(), &dest).map_err(failed)?;
                    taken = true;
                }
                Relation::Same | Relation::Newer => {}
                Relation::Diverged => return Err(MoveCopyError::Diverged(dest)),
            }
        }
        // Links and anything else stay behind.
    }
    Ok(taken)
}

/// Remove a copy's staging folder, saying so if it can't.
fn remove_stage(stage: &Path) {
    if let Err(err) = std::fs::remove_dir_all(stage) {
        log!("[config-dir] couldn't remove {}: {err}", stage.display());
    }
}

/// A Claude Code session id: what goes into a file name, and nothing that
/// leaves its folder.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `path`, if it's a real folder; `None` if there's nothing there. A link,
/// a file or an error reading it is an error.
fn real_dir(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(Some(path.to_owned())),
        Ok(meta) if meta.is_symlink() => {
            anyhow::bail!("{} is a link, which isn't followed", path.display())
        }
        Ok(_) => anyhow::bail!("{} isn't a folder", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// `root` joined with `parts`, each a real folder, made if missing.
fn real_dirs(root: &Path, parts: &[&Path]) -> anyhow::Result<PathBuf> {
    let mut path = root.to_owned();
    for part in parts {
        path.push(part);
        if real_dir(&path)?.is_none() {
            match std::fs::create_dir(&path) {
                Ok(()) => {}
                // Made meanwhile: it must be a real folder all the same.
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    real_dir(&path)?;
                }
                Err(err) => {
                    return Err(err).with_context(|| format!("creating {}", path.display()));
                }
            }
        }
    }
    Ok(path)
}

/// [`find_session`] for a move: the transcript must be a regular file in a
/// real project folder of a real `projects` folder (links aren't followed).
/// An error reading the folders is an error, not a missing session.
fn find_transcript(config: &Path, session_id: &str) -> anyhow::Result<Option<PathBuf>> {
    let file = format!("{session_id}.jsonl");
    let Some(projects) = real_dir(&config.join("projects"))? else { return Ok(None) };
    let listing =
        std::fs::read_dir(&projects).with_context(|| format!("listing {}", projects.display()))?;
    for entry in listing {
        let entry = entry.with_context(|| format!("listing {}", projects.display()))?;
        let kind =
            entry.file_type().with_context(|| format!("reading {}", entry.path().display()))?;
        if !kind.is_dir() {
            continue;
        }
        let path = entry.path().join(&file);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => return Ok(Some(path)),
            Ok(_) => anyhow::bail!("{} isn't a regular file", path.display()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }
    Ok(None)
}

/// How the destination's transcript stands to the source's.
#[derive(Debug, PartialEq, Eq)]
enum Relation {
    /// There's none.
    Absent,
    /// An older copy: the source's begins with it.
    Older,
    Same,
    /// Newer: it begins with the source's, and went on.
    Newer,
    /// Each has what the other doesn't.
    Diverged,
}

/// How transcript `dest` stands to `source` (append-only files: one
/// that's a prefix of the other is older).
fn relation(source: &Path, dest: &Path) -> anyhow::Result<Relation> {
    use std::io::BufRead as _;
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => anyhow::bail!("{} isn't a regular file", dest.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Relation::Absent),
        Err(err) => return Err(err).with_context(|| format!("reading {}", dest.display())),
    }
    let open = |path: &Path| {
        std::fs::File::open(path)
            .map(std::io::BufReader::new)
            .with_context(|| format!("reading {}", path.display()))
    };
    let (mut a, mut b) = (open(source)?, open(dest)?);
    loop {
        let read_a = a.fill_buf().with_context(|| format!("reading {}", source.display()))?;
        let read_b = b.fill_buf().with_context(|| format!("reading {}", dest.display()))?;
        let n = match (read_a.len(), read_b.len()) {
            (0, 0) => return Ok(Relation::Same),
            (0, _) => return Ok(Relation::Newer),
            (_, 0) => return Ok(Relation::Older),
            (x, y) => x.min(y),
        };
        if read_a[..n] != read_b[..n] {
            return Ok(Relation::Diverged);
        }
        a.consume(n);
        b.consume(n);
    }
}

/// Copy the regular files and folders under `from` into `to`, not
/// following links, at most [`MOVE_MAX_DEPTH`] deep and
/// [`MOVE_MAX_ENTRIES`] in all.
fn copy_tree(from: &Path, to: &Path, depth: usize, entries: &mut usize) -> anyhow::Result<()> {
    anyhow::ensure!(depth <= MOVE_MAX_DEPTH, "{} is nested too deeply", from.display());
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let listing = std::fs::read_dir(from).with_context(|| format!("listing {}", from.display()))?;
    for entry in listing {
        let entry = entry.with_context(|| format!("listing {}", from.display()))?;
        *entries += 1;
        anyhow::ensure!(*entries <= MOVE_MAX_ENTRIES, "the session has too many files");
        let kind =
            entry.file_type().with_context(|| format!("reading {}", entry.path().display()))?;
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest, depth + 1, entries)?;
        } else if kind.is_file() {
            copy_checked(&entry.path(), &dest)?;
        }
        // Links and anything else stay behind.
    }
    Ok(())
}

/// Copy one file, and check the copy is as long as the source was.
fn copy_checked(from: &Path, to: &Path) -> anyhow::Result<()> {
    let expected = std::fs::symlink_metadata(from)
        .with_context(|| format!("reading {}", from.display()))?
        .len();
    std::fs::copy(from, to).with_context(|| format!("copying to {}", to.display()))?;
    let copied = std::fs::metadata(to).with_context(|| format!("reading {}", to.display()))?.len();
    anyhow::ensure!(
        copied == expected,
        "{} came out {copied} bytes long, not {expected}",
        to.display()
    );
    Ok(())
}

/// One copy at a time per (session, destination folder).
fn move_lock(session_id: &str, target: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    type Locks =
        std::collections::HashMap<(String, PathBuf), std::sync::Weak<std::sync::Mutex<()>>>;
    static LOCKS: std::sync::Mutex<Option<Locks>> = std::sync::Mutex::new(None);
    let mut guard = LOCKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let locks = guard.get_or_insert_with(Default::default);
    locks.retain(|_, lock| lock.strong_count() > 0);
    let slot = locks.entry((session_id.to_owned(), target.to_owned())).or_default();
    let lock = slot.upgrade().unwrap_or_else(|| {
        let lock = std::sync::Arc::new(std::sync::Mutex::new(()));
        *slot = std::sync::Arc::downgrade(&lock);
        lock
    });
    drop(guard);
    lock
}

/// How a publication that didn't finish left the destination.
enum Publish {
    /// As it was: the staging folder can go.
    Undone(MoveCopyError),
    /// Not quite: what it had is in the staging folder, which stays.
    Kept(MoveCopyError),
}

#[cfg(test)]
thread_local! {
    /// A publication step that fails, for tests.
    static FAIL_STEP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Make publication step `step` fail on this test thread (`None`: none).
#[cfg(test)]
pub fn fail_publish_step_for_test(step: Option<usize>) {
    FAIL_STEP.set(step);
}

/// Put the staged `parts` (staged, destination) in place, under the
/// (session, destination) lock: each step asks `check` first and moves
/// what it replaces aside into `stage`; if one fails or is stopped, the
/// steps before it are undone. The transcript, if it's a part, is the
/// last. What was replaced stays aside: see [`Published`].
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(dyn_fn_in_loop, reason = "three steps of file renames, at most")
)]
fn publish_move(
    session_id: &str,
    target_real: &Path,
    stage: &Path,
    parts: &[(PathBuf, PathBuf)],
    check: &dyn Fn() -> MoveCheck,
) -> Result<Published, Publish> {
    let lock = move_lock(session_id, target_real);
    let _held = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let undone = |err| Publish::Undone(MoveCopyError::Failed(err));
    // Again, now that no other copy of the session publishes here: if the
    // destination's transcript went on since it was looked at, nothing goes.
    let transcript = format!("{session_id}.jsonl");
    for (staged, dest) in parts {
        if dest.file_name().is_some_and(|n| *n == *transcript)
            && !matches!(
                relation(staged, dest).map_err(undone)?,
                Relation::Absent | Relation::Older
            )
        {
            return Err(Publish::Undone(MoveCopyError::Diverged(dest.clone())));
        }
    }
    let previous = stage.join("previous");
    std::fs::create_dir(&previous)
        .with_context(|| format!("creating {}", previous.display()))
        .map_err(undone)?;
    // (destination, where what it had went), for the steps taken.
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (step, (staged, dest)) in parts.iter().enumerate() {
        let taken = (|| -> Result<(), MoveCopyError> {
            match check() {
                MoveCheck::Current => {}
                stop => return Err(MoveCopyError::Checked(stop)),
            }
            #[cfg(test)]
            if FAIL_STEP.get() == Some(step) {
                return Err(MoveCopyError::Failed(anyhow::anyhow!("step {step} failed (test)")));
            }
            // The history root may not be there yet; nothing on the way
            // may be a link.
            if let Some(parent) = dest.parent()
                && real_dir(parent).map_err(MoveCopyError::Failed)?.is_none()
            {
                std::fs::create_dir(parent)
                    .with_context(|| format!("creating {}", parent.display()))
                    .map_err(MoveCopyError::Failed)?;
            }
            let aside = previous.join(step.to_string());
            let had = match std::fs::symlink_metadata(dest) {
                Ok(_) => true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => {
                    return Err(MoveCopyError::Failed(
                        anyhow::Error::new(err).context(format!("reading {}", dest.display())),
                    ));
                }
            };
            if had {
                std::fs::rename(dest, &aside)
                    .with_context(|| format!("moving {} aside", dest.display()))
                    .map_err(MoveCopyError::Failed)?;
            }
            done.push((dest.clone(), had.then_some(aside)));
            std::fs::rename(staged, dest)
                .with_context(|| format!("moving {} into place", dest.display()))
                .map_err(MoveCopyError::Failed)
        })();
        if let Err(err) = taken {
            return Err(undo(stage, &done, err));
        }
    }
    Ok(Published { stage: stage.to_owned(), done })
}

/// Put back what publication steps `done` replaced, newest first, after
/// `err` stopped it.
fn undo(stage: &Path, done: &[(PathBuf, Option<PathBuf>)], err: MoveCopyError) -> Publish {
    let discarded = stage.join("discarded");
    let mut kept = false;
    for (step, (dest, aside)) in done.iter().enumerate().rev() {
        let put_back = || -> std::io::Result<()> {
            if std::fs::symlink_metadata(dest).is_ok() {
                std::fs::create_dir_all(&discarded)?;
                std::fs::rename(dest, discarded.join(step.to_string()))?;
            }
            if let Some(aside) = aside {
                std::fs::rename(aside, dest)?;
            }
            Ok(())
        };
        if let Err(undo_err) = put_back() {
            log!("[config-dir] couldn't put {} back: {undo_err}", dest.display());
            kept = true;
        }
    }
    if !kept {
        return Publish::Undone(err);
    }
    Publish::Kept(MoveCopyError::Failed(anyhow::anyhow!(
        "{}; what the destination had is kept in {}",
        match err {
            MoveCopyError::Failed(err) => format!("{err:#}"),
            other => format!("{other:?}"),
        },
        stage.join("previous").display()
    )))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn folder_choices_read_the_cache_and_refresh_only_when_changed(cx: &mut gpui::TestAppContext) {
        use crate::plugins::registry::RenderEpoch;

        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = home.join(".claude-work");
        write(&dir.join("settings.json"), "{}");
        cx.update(|cx| {
            assert!(cached_found(cx).is_empty(), "reading the choices does not scan");
            refresh_found_in(home.clone(), cx);
            assert!(cached_found(cx).is_empty(), "the scan is asynchronous");
        });
        cx.run_until_parked();
        let before = cx.update(|cx| {
            assert_eq!(cached_found(cx), &[tidy(&dir)]);
            let epoch = cx.global::<RenderEpoch>().0;
            assert!(epoch > 0);
            refresh_found_in(home.clone(), cx);
            epoch
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(cx.global::<RenderEpoch>().0, before));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn transcript_cwd_is_the_last_entrys() {
        let dir = std::env::temp_dir().join(format!("hal-cwd-{}", uuid::Uuid::new_v4()));
        let file = dir.join("s.jsonl");
        let big = "x".repeat(200 * 1024);
        write(
            &file,
            &format!(
                "{{\"cwd\":\"/a\"}}\n{{\"type\":\"user\",\"cwd\":\"/b\",\"text\":\"{big}\"}}\n\
                 {{\"type\":\"last-prompt\"}}\n{{\"cwd\":\"/c\",\"message\":{{\"cwd\":\"/nested\"}}}}\n"
            ),
        );
        assert_eq!(transcript_cwd(&file), Some(PathBuf::from("/c")));
        // The last entry with a cwd is past the end of the tail: none found.
        write(&file, &format!("{{\"cwd\":\"/a\",\"text\":\"{big}\"}}\n"));
        assert_eq!(transcript_cwd(&file), None);
        assert_eq!(transcript_cwd(&dir.join("missing.jsonl")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn copies_from_the_recorded_folder_over_a_stale_copy() {
        let root = std::env::temp_dir().join(format!("hal-config-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (root.join("old"), root.join("new"));
        let sid = "abc";
        write(&old.join("projects/-x/abc.jsonl"), "newest");
        write(&old.join("projects/-x/abc/subagents/a.jsonl"), "sub");
        write(&old.join("file-history/abc/f@v1"), "v1");
        write(&new.join("projects/-x/abc.jsonl"), "stale");

        let result = prepare_resume(sid, Some(&old), &new, &Sources::default()).unwrap();
        assert_eq!(result, Resume::CopiedFrom(old.clone()));
        let read = |p: &str| std::fs::read_to_string(new.join(p)).unwrap();
        assert_eq!(read("projects/-x/abc.jsonl"), "newest");
        assert_eq!(read("projects/-x/abc/subagents/a.jsonl"), "sub");
        assert_eq!(read("file-history/abc/f@v1"), "v1");
        // The source is left alone.
        assert!(old.join("projects/-x/abc.jsonl").is_file());

        // Already there and recorded there: nothing to do.
        assert_eq!(
            prepare_resume(sid, Some(&new), &new, &Sources::default()).unwrap(),
            Resume::Ready
        );
        assert_eq!(
            prepare_resume("nope", Some(&old), &new, &Sources::default()).unwrap(),
            Resume::SourceMissing(old.clone())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A unique scratch folder under the temp dir.
    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hal-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_stale_target_copy_isnt_used_when_the_recorded_folder_lacks_the_session() {
        let root = scratch("config-stale");
        let (recorded, target) = (root.join("recorded"), root.join("target"));
        std::fs::create_dir_all(&recorded).unwrap();
        write(&target.join("projects/-x/abc.jsonl"), "stale");
        assert_eq!(
            prepare_resume("abc", Some(&recorded), &target, &Sources::default()).unwrap(),
            Resume::SourceMissing(recorded.clone())
        );
        // Recorded in the target itself, and gone from it: missing too.
        assert_eq!(
            prepare_resume("abc", Some(&recorded), &recorded, &Sources::default()).unwrap(),
            Resume::SourceMissing(recorded.clone())
        );
        // Untouched.
        assert_eq!(std::fs::read_to_string(target.join("projects/-x/abc.jsonl")).unwrap(), "stale");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_error_is_an_error() {
        let root = scratch("config-error");
        let (recorded, target) = (root.join("recorded"), root.join("target"));
        write(&recorded.join("projects/-x/abc.jsonl"), "newest");
        // `projects` can't be made in the target: a file is in its place.
        write(&target.join("projects"), "not a folder");
        assert!(prepare_resume("abc", Some(&recorded), &target, &Sources::default()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A recorded folder that's another account's (links resolved) is
    /// never read; once accounts were used, nor is one that isn't the
    /// thread's account's own.
    #[cfg(unix)]
    #[test]
    fn a_recorded_session_never_comes_from_another_accounts_folder() {
        let root = scratch("config-recorded");
        let (main, work, alias) = (root.join("main"), root.join("work"), root.join("alias"));
        write(&work.join("projects/-x/abc.jsonl"), "work's");
        std::fs::create_dir_all(&main).unwrap();
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        let others = [work.clone()];
        let sources = Sources { others: &others, strict: false };
        for recorded in [&work, &alias] {
            assert_eq!(
                prepare_resume("abc", Some(recorded), &main, &sources).unwrap(),
                Resume::OtherAccount(recorded.clone())
            );
        }
        let strict = Sources { others: &[], strict: true };
        assert_eq!(
            prepare_resume("abc", Some(&work), &main, &strict).unwrap(),
            Resume::NoAccount(work.clone())
        );
        assert!(!main.join("projects").exists(), "nothing read or copied");
        // Its own folder, through a link: as before.
        assert_eq!(prepare_resume("abc", Some(&alias), &work, &strict).unwrap(), Resume::Ready);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A thread with no recorded folder is looked for in the known folders,
    /// never in another account's: its session there belongs to another
    /// login, and copying it in would move it without the user.
    #[test]
    fn an_unrecorded_session_never_comes_from_another_accounts_folder() {
        let root = scratch("config-accounts");
        let (main, work, other) = (root.join("main"), root.join("work"), root.join("other"));
        write(&work.join("projects/-x/abc.jsonl"), "work's");
        std::fs::create_dir_all(&main).unwrap();
        let candidates = [work.clone(), other];
        assert_eq!(
            resume_from("abc", &main, &candidates, std::slice::from_ref(&work)).unwrap(),
            Resume::Missing
        );
        assert!(!main.join("projects/-x/abc.jsonl").exists());
        // Not another account's: found and copied, as before accounts.
        assert_eq!(resume_from("abc", &main, &candidates, &[]).unwrap(), Resume::CopiedFrom(work));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A → B → A: the session ran in A, then in B; back in A it continues
    /// B's transcript, not the older copy A still has.
    #[test]
    fn a_to_b_to_a_continues_the_newest_transcript() {
        let root = scratch("config-aba");
        let (a, b) = (root.join("a"), root.join("b"));
        let transcript = "projects/-x/abc.jsonl";
        write(&a.join(transcript), "turn 1\n");
        std::fs::create_dir_all(&b).unwrap();

        assert_eq!(
            prepare_resume("abc", Some(&a), &b, &Sources::default()).unwrap(),
            Resume::CopiedFrom(a.clone())
        );
        // The session runs in B and grows there.
        write(&b.join(transcript), "turn 1\nturn 2 in b\n");

        assert_eq!(
            prepare_resume("abc", Some(&b), &a, &Sources::default()).unwrap(),
            Resume::CopiedFrom(b.clone())
        );
        assert_eq!(std::fs::read_to_string(a.join(transcript)).unwrap(), "turn 1\nturn 2 in b\n");

        // B lost it: A's older copy isn't resumed in its place.
        std::fs::remove_file(b.join(transcript)).unwrap();
        assert_eq!(
            prepare_resume("abc", Some(&b), &a, &Sources::default()).unwrap(),
            Resume::SourceMissing(b.clone())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn current() -> MoveCheck {
        MoveCheck::Current
    }

    /// The names of what's in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// A move's copy replaces an older destination copy with the source's,
    /// keeps the destination's extras with the source's over them, leaves
    /// no staging behind, and takes nothing through links.
    #[cfg(unix)]
    #[test]
    fn a_move_copies_over_an_older_destination() {
        let root = scratch("move-copy");
        let (a, b, outside) = (root.join("a"), root.join("b"), root.join("outside"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&a.join("projects/-x/abc/subagents/s.jsonl"), "sub");
        write(&a.join("file-history/abc/f@v2"), "v2");
        write(&outside.join("secret"), "not the session's");
        std::os::unix::fs::symlink(&outside, a.join("projects/-x/abc/linked")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), a.join("projects/-x/abc/l.txt"))
            .unwrap();
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/old.jsonl"), "old extra");
        // Someone's own folder that looks like a staging one: never touched.
        write(&b.join("projects/-x/.hal-move-abc-backup/kept"), "mine");
        write(&b.join("file-history/abc/f@v1"), "v1");
        let MoveCopy::Published(published) =
            copy_for_move("abc", &a, &b, &[], "1", &current).unwrap()
        else {
            panic!("nothing published");
        };
        published.keep();
        let read = |p: &str| std::fs::read_to_string(b.join(p)).ok();
        assert_eq!(read("projects/-x/abc.jsonl").as_deref(), Some("t1\nt2\n"));
        assert_eq!(read("projects/-x/abc/subagents/s.jsonl").as_deref(), Some("sub"));
        assert_eq!(read("projects/-x/abc/old.jsonl").as_deref(), Some("old extra"), "kept");
        assert_eq!(read("file-history/abc/f@v1").as_deref(), Some("v1"));
        assert_eq!(read("file-history/abc/f@v2").as_deref(), Some("v2"));
        assert!(!b.join("projects/-x/abc/linked").exists(), "links aren't followed");
        assert!(!b.join("projects/-x/abc/l.txt").exists());
        assert_eq!(
            names(&b.join("projects/-x")),
            [".hal-move-abc-backup", "abc", "abc.jsonl"],
            "no staging left, and nothing else gone"
        );
        // The source is left alone.
        assert_eq!(std::fs::read_to_string(a.join("projects/-x/abc.jsonl")).unwrap(), "t1\nt2\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A destination that went on past the source is used as it is; one
    /// with turns the source doesn't have is never written over.
    #[test]
    fn a_newer_or_diverged_destination_is_never_written_over() {
        let root = scratch("move-newer");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\n");
        write(&a.join("projects/-x/abc/s.jsonl"), "new");
        write(&b.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&b.join("projects/-x/abc/s.jsonl"), "newer");
        let there = copy_for_move("abc", &a, &b, &[], "1", &current).unwrap();
        assert_eq!(there, MoveCopy::AlreadyThere);
        let read = |p: &str| std::fs::read_to_string(b.join(p)).unwrap();
        assert_eq!(read("projects/-x/abc.jsonl"), "t1\nt2\n");
        assert_eq!(read("projects/-x/abc/s.jsonl"), "newer");
        write(&b.join("projects/-x/abc.jsonl"), "t1\nother\n");
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        let diverged = copy_for_move("abc", &a, &b, &[], "2", &current);
        assert!(matches!(diverged, Err(MoveCopyError::Diverged(_))), "{diverged:?}");
        assert_eq!(read("projects/-x/abc.jsonl"), "t1\nother\n");
        assert_eq!(read("projects/-x/abc/s.jsonl"), "newer");
        assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A move's copy reads only the recorded folder: missing there is
    /// missing (a copy elsewhere isn't used), another account's is never
    /// read, a link standing in for the transcript isn't one, and its own
    /// destination is already there.
    #[cfg(unix)]
    #[test]
    fn a_move_copies_only_from_the_recorded_folder() {
        let root = scratch("move-source");
        let (a, b, work) = (root.join("a"), root.join("b"), root.join("work"));
        std::fs::create_dir_all(&a).unwrap();
        write(&b.join("projects/-x/abc.jsonl"), "older copy");
        write(&work.join("projects/-x/abc.jsonl"), "work's");
        let missing = copy_for_move("abc", &a, &b, &[], "1", &current);
        assert!(matches!(missing, Err(MoveCopyError::SourceMissing(ref d)) if *d == a));
        let others = [work.clone()];
        let other = copy_for_move("abc", &work, &b, &others, "1", &current);
        assert!(matches!(other, Err(MoveCopyError::OtherAccount(_))));
        assert_eq!(std::fs::read_to_string(b.join("projects/-x/abc.jsonl")).unwrap(), "older copy");
        write(&root.join("elsewhere.jsonl"), "x");
        std::fs::create_dir_all(a.join("projects/-x")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere.jsonl"), a.join("projects/-x/abc.jsonl"))
            .unwrap();
        let linked = copy_for_move("abc", &a, &b, &[], "1", &current);
        assert!(matches!(linked, Err(MoveCopyError::Failed(_))), "{linked:?}");
        assert_eq!(std::fs::read_to_string(b.join("projects/-x/abc.jsonl")).unwrap(), "older copy");
        assert_eq!(
            copy_for_move("abc", &b, &b, &[], "1", &current).unwrap(),
            MoveCopy::AlreadyThere
        );
        let bad = copy_for_move("../abc", &b, &a, &[], "1", &current);
        assert!(matches!(bad, Err(MoveCopyError::Failed(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link anywhere on the way, in the source or the destination, stops
    /// the copy before it writes or removes anything, and what's behind the
    /// link is left as it was.
    #[cfg(unix)]
    #[test]
    fn links_on_the_way_stop_the_copy() {
        use std::os::unix::fs::symlink;
        let root = scratch("move-links");
        let (a, outside) = (root.join("a"), root.join("outside"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\n");
        write(&outside.join("abc/secret"), "not the session's");
        write(&outside.join("-x/abc.jsonl"), "outside's");
        let outside_names = || (names(&outside), names(&outside.join("abc")));
        let before = outside_names();
        let refused = |b: &Path| {
            let result = copy_for_move("abc", &a, b, &[], "1", &current);
            assert!(matches!(result, Err(MoveCopyError::Failed(_))), "{result:?}");
            assert_eq!(outside_names(), before);
            assert_eq!(std::fs::read_to_string(outside.join("-x/abc.jsonl")).unwrap(), "outside's");
        };
        // The source's history root is a link.
        symlink(&outside, a.join("file-history")).unwrap();
        refused(&root.join("b1"));
        std::fs::remove_file(a.join("file-history")).unwrap();
        // The source's session folder is a link.
        symlink(outside.join("abc"), a.join("projects/-x/abc")).unwrap();
        refused(&root.join("b2"));
        std::fs::remove_file(a.join("projects/-x/abc")).unwrap();
        // The destination's `projects`, its project, its history root.
        let b = root.join("b3");
        std::fs::create_dir_all(&b).unwrap();
        symlink(&outside, b.join("projects")).unwrap();
        refused(&b);
        let b = root.join("b4");
        std::fs::create_dir_all(b.join("projects")).unwrap();
        symlink(outside.join("-x"), b.join("projects/-x")).unwrap();
        refused(&b);
        write(&a.join("file-history/abc/f@v1"), "v1");
        let b = root.join("b5");
        std::fs::create_dir_all(&b).unwrap();
        symlink(&outside, b.join("file-history")).unwrap();
        refused(&b);
        assert!(!outside.join("f@v1").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A move that's stopped (no longer current, or its destination held)
    /// publishes nothing; a source whose session folder can't be walked is
    /// an error, not a session without extras.
    #[test]
    fn a_stopped_or_unreadable_move_copy_publishes_nothing() {
        let root = scratch("move-fence");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/kept"), "b's");
        for stop in [MoveCheck::Stale, MoveCheck::Held("held".into()), MoveCheck::NotReady] {
            let result = copy_for_move("abc", &a, &b, &[], "2", &|| stop.clone());
            assert!(matches!(&result, Err(MoveCopyError::Checked(s)) if *s == stop), "{result:?}");
            assert_eq!(std::fs::read_to_string(b.join("projects/-x/abc.jsonl")).unwrap(), "t1\n");
        }
        let c = root.join("c");
        write(&c.join("projects"), "not a folder");
        let failed = copy_for_move("abc", &a, &c, &[], "3", &current);
        assert!(matches!(failed, Err(MoveCopyError::Failed(_))));
        // The source's session "folder" is a file.
        write(&a.join("projects/-x/abc"), "not a folder");
        let failed = copy_for_move("abc", &a, &b, &[], "4", &current);
        assert!(matches!(failed, Err(MoveCopyError::Failed(_))), "{failed:?}");
        assert_eq!(std::fs::read_to_string(b.join("projects/-x/abc/kept")).unwrap(), "b's");
        assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A publication that fails after its first replacement puts back what
    /// the destination had, at every step.
    #[test]
    fn a_failed_publication_puts_the_destination_back() {
        let root = scratch("move-undo");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&a.join("projects/-x/abc/s"), "s1\ns2\n");
        write(&a.join("file-history/abc/f@v2"), "v2");
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/s"), "s1\n");
        write(&b.join("file-history/abc/f@v1"), "v1");
        for step in 1..=2 {
            fail_publish_step_for_test(Some(step));
            let result = copy_for_move("abc", &a, &b, &[], &format!("u{step}"), &current);
            fail_publish_step_for_test(None);
            assert!(matches!(result, Err(MoveCopyError::Failed(_))), "{result:?}");
            let read = |p: &str| std::fs::read_to_string(b.join(p)).ok();
            assert_eq!(read("projects/-x/abc.jsonl").as_deref(), Some("t1\n"));
            assert_eq!(read("projects/-x/abc/s").as_deref(), Some("s1\n"));
            assert_eq!(names(&b.join("file-history/abc")), ["f@v1"]);
            assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every file follows the transcript's rule: a destination subagent
    /// transcript that went further than the source's stays even when the
    /// main transcript is older, one that went another way refuses the
    /// copy, as does a history entry of the same name with other contents.
    #[test]
    fn each_file_is_kept_if_its_newer_and_refused_if_it_diverged() {
        let root = scratch("move-files");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&a.join("projects/-x/abc/subagents/s.jsonl"), "x\n");
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/subagents/s.jsonl"), "x\ny\n");
        let read = |p: &str| std::fs::read_to_string(b.join(p)).unwrap();
        let MoveCopy::Published(published) =
            copy_for_move("abc", &a, &b, &[], "1", &current).unwrap()
        else {
            panic!("the transcript is newer");
        };
        published.keep();
        assert_eq!(read("projects/-x/abc.jsonl"), "t1\nt2\n");
        assert_eq!(read("projects/-x/abc/subagents/s.jsonl"), "x\ny\n", "the newer child stays");
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\nt3\n");
        write(&b.join("projects/-x/abc/subagents/s.jsonl"), "z\n");
        let diverged = copy_for_move("abc", &a, &b, &[], "2", &current);
        assert!(matches!(diverged, Err(MoveCopyError::Diverged(ref f)) if f.ends_with("s.jsonl")));
        assert_eq!(read("projects/-x/abc.jsonl"), "t1\nt2\n", "nothing went in");
        write(&b.join("projects/-x/abc/subagents/s.jsonl"), "x\n");
        write(&a.join("file-history/abc/f@v1"), "one");
        write(&b.join("file-history/abc/f@v1"), "two");
        let diverged = copy_for_move("abc", &a, &b, &[], "3", &current);
        assert!(matches!(diverged, Err(MoveCopyError::Diverged(ref f)) if f.ends_with("f@v1")));
        assert_eq!(read("file-history/abc/f@v1"), "two");
        assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Equal transcripts don't hide missing extras: what only the source
    /// has goes in, and what only the destination has stays.
    #[test]
    fn equal_transcripts_still_bring_missing_extras() {
        let root = scratch("move-extras");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\n");
        write(&a.join("projects/-x/abc/subagents/s.jsonl"), "sub\n");
        write(&a.join("file-history/abc/f@v1"), "v1");
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/b-only"), "b's");
        let MoveCopy::Published(published) =
            copy_for_move("abc", &a, &b, &[], "1", &current).unwrap()
        else {
            panic!("the extras are missing");
        };
        published.keep();
        let read = |p: &str| std::fs::read_to_string(b.join(p)).unwrap();
        assert_eq!(read("projects/-x/abc/subagents/s.jsonl"), "sub\n");
        assert_eq!(read("file-history/abc/f@v1"), "v1");
        assert_eq!(read("projects/-x/abc/b-only"), "b's");
        // Now everything's there: nothing to do.
        let again = copy_for_move("abc", &a, &b, &[], "2", &current).unwrap();
        assert_eq!(again, MoveCopy::AlreadyThere);
        assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A publication the move doesn't take is undone exactly: what the
    /// destination had is back, and what it lacked is gone again.
    #[test]
    fn an_undone_publication_leaves_the_destination_as_it_was() {
        let root = scratch("move-undone");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects/-x/abc.jsonl"), "t1\nt2\n");
        write(&a.join("projects/-x/abc/s"), "s1\ns2\n");
        write(&a.join("file-history/abc/f@v2"), "v2");
        write(&b.join("projects/-x/abc.jsonl"), "t1\n");
        write(&b.join("projects/-x/abc/s"), "s1\n");
        let MoveCopy::Published(published) =
            copy_for_move("abc", &a, &b, &[], "1", &current).unwrap()
        else {
            panic!("nothing published");
        };
        assert_eq!(std::fs::read_to_string(b.join("projects/-x/abc.jsonl")).unwrap(), "t1\nt2\n");
        published.undo().unwrap();
        let read = |p: &str| std::fs::read_to_string(b.join(p)).ok();
        assert_eq!(read("projects/-x/abc.jsonl").as_deref(), Some("t1\n"));
        assert_eq!(read("projects/-x/abc/s").as_deref(), Some("s1\n"));
        assert!(!b.join("file-history/abc").exists());
        assert_eq!(names(&b.join("projects/-x")), ["abc", "abc.jsonl"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn expands_home() {
        assert_eq!(expand("~/.claude-hub/"), home().join(".claude-hub"));
        assert_eq!(expand("/tmp/./x/"), PathBuf::from("/tmp/x"));
        assert_eq!(expand("~other"), PathBuf::from("~other"));
    }
}
