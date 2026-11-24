//! Per-project context for the composer: a file index for `@` mentions and
//! the CLI's slash commands for `/` completion, and which of them are skills.
//!
//! A project's file index is built once, when someone first asks
//! ([`ensure`]), then kept up to date from file events ([`crate::watcher`]):
//! what changed is applied to the list off the main thread, and plugins
//! hear `files-changed` with the project's folder, for that and for its
//! repository's state moving (a commit, a checkout, staging). Only if the
//! folder can't be watched does the index fall back to walking it again
//! once it's [`REINDEX_AFTER`] old.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, BorrowAppContext as _, Global};

use crate::{
    agent::CommandInfo,
    claude::session,
    plugins::{registry, runtime::t},
    thread::ModelCatalog,
    watcher::{self, Change, Scope},
};

const MAX_FILES: usize = 30_000;
/// Unwatched folders only: walk again once the index is this old.
const REINDEX_AFTER: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct ProjectInfo {
    /// Paths relative to the project root, `/`-separated, sorted.
    pub files: Arc<Vec<String>>,
    pub commands: Vec<CommandInfo>,
    /// The names of the commands that are skills.
    pub skills: Vec<String>,
    indexed_at: Option<Instant>,
    /// The index is being built or updated (off the main thread).
    indexing: bool,
    probed: bool,
    watch: Watch,
    /// Changes heard while `indexing`: applied once it's done.
    pending: Option<Change>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Watch {
    #[default]
    Off,
    On,
    /// The folder couldn't be watched: the index is walked again when stale.
    Failed,
}

#[derive(Default)]
pub struct Projects(pub HashMap<PathBuf, ProjectInfo>);

impl Global for Projects {}

pub fn info<'a>(path: &Path, cx: &'a App) -> Option<&'a ProjectInfo> {
    cx.try_global::<Projects>()?.0.get(path)
}

/// Make sure the project has a file index (kept up to date from then on)
/// and a command list.
pub fn ensure(path: &Path, cx: &mut App) {
    // Decide from a read-only look first: mutating the global notifies its
    // observers (the chat views), so only touch it when there's work to start.
    let (needs_index, needs_probe) = match info(path, cx) {
        Some(info) => (
            !info.indexing
                && info
                    .indexed_at
                    .is_none_or(|at| info.watch == Watch::Failed && at.elapsed() > REINDEX_AFTER),
            !info.probed,
        ),
        None => (true, true),
    };
    if !needs_index && !needs_probe {
        return;
    }
    let info = cx.default_global::<Projects>().0.entry(path.to_owned()).or_default();
    if needs_probe {
        info.probed = true;
    }

    if needs_index {
        info.indexing = true;
        if info.watch == Watch::Off {
            // Before the walk: what changes while it runs is applied after it.
            info.watch = Watch::On;
            let root = path.to_owned();
            let handler: watcher::Handler = Rc::new(move |change, cx| changed(&root, change, cx));
            watcher::watch(path, Scope::Project, handler, cx);
        }
        let root = path.to_owned();
        let task = cx.background_spawn(async move {
            let files = index_files(&root);
            (root, files)
        });
        cx.spawn(async move |cx| {
            let (root, files) = task.await;
            cx.update(|cx| indexed(&root, Some(files), cx));
        })
        .detach();
    }

    if needs_probe {
        let root = path.to_owned();
        let task = cx.background_spawn(async move { session::probe(&root) });
        let root = path.to_owned();
        cx.spawn(async move |cx| {
            let Ok(init) = task.await else { return };
            cx.update(|cx| {
                cx.update_global::<Projects, _>(|projects, _| {
                    let info = projects.0.entry(root).or_default();
                    info.commands = init.commands;
                    // A live session's `system/init` may have said already,
                    // and knows its plugins' skills too.
                    if info.skills.is_empty() {
                        info.skills = init.skills;
                    }
                });
                // Fresher than the list saved by an earlier run.
                ModelCatalog::update(init.models, init.version, cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

/// The Claude config folder changed: models and slash commands (user skills
/// and commands live there) are read again on the next `ensure`. The models
/// shown meanwhile are the old folder's: close enough until then.
pub fn forget_probes(cx: &mut App) {
    if let Some(projects) = cx.try_global::<Projects>()
        && projects.0.values().any(|p| p.probed)
    {
        cx.update_global::<Projects, _>(|projects, _| {
            for info in projects.0.values_mut() {
                info.probed = false;
            }
        });
    }
}

/// Update the command list from a live session's `initialize` response.
pub fn set_commands(path: &Path, commands: Vec<CommandInfo>, cx: &mut App) {
    if commands.is_empty() {
        return;
    }
    let info = cx.default_global::<Projects>().0.entry(path.to_owned()).or_default();
    info.commands = commands;
    info.probed = true;
}

/// Update which commands are skills from a live session's `system/init`.
pub fn set_skills(path: &Path, skills: Vec<String>, cx: &mut App) {
    if skills.is_empty() || info(path, cx).is_some_and(|info| info.skills == skills) {
        return;
    }
    cx.default_global::<Projects>().0.entry(path.to_owned()).or_default().skills = skills;
}

/// The project's skills as commands, in the CLI's order. A skill the command
/// list doesn't have (yet) comes with only its name.
pub fn skill_commands(info: &ProjectInfo) -> Vec<CommandInfo> {
    info.skills
        .iter()
        .map(|name| {
            info.commands.iter().find(|c| &c.name == name).cloned().unwrap_or_else(|| CommandInfo {
                name: name.clone(),
                description: String::new(),
                argument_hint: String::new(),
            })
        })
        .collect()
}

/// The folder's watch said `change`: apply it to the index, or keep it for
/// when the walk or update running now is done.
fn changed(root: &Path, change: Result<Change, String>, cx: &mut App) {
    let change = match change {
        Ok(change) => change,
        Err(err) => {
            log!("[project] can't watch {}; re-indexing it when asked: {err}", root.display());
            if let Some(info) = cx.default_global::<Projects>().0.get_mut(root) {
                info.watch = Watch::Failed;
            }
            return;
        }
    };
    let Some(info) = cx.default_global::<Projects>().0.get_mut(root) else { return };
    if info.indexing {
        info.pending.get_or_insert_default().merge(change);
        return;
    }
    update(root, change, cx);
}

/// Apply `change` to the index off the main thread.
fn update(root: &Path, change: Change, cx: &mut App) {
    let Some(info) = cx.default_global::<Projects>().0.get_mut(root) else { return };
    info.indexing = true;
    let files = info.files.clone();
    let root = root.to_owned();
    let task = cx.background_spawn(async move {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        let files = apply(&canonical, &files, &change);
        (root, files)
    });
    cx.spawn(async move |cx| {
        let (root, files) = task.await;
        cx.update(|cx| indexed(&root, files, cx));
    })
    .detach();
}

/// A walk or an update finished: `files` is the new list, `None` when no
/// file came or went (only contents changed, or the repository's state).
/// Plugins hear about it unless a walk found what the index had, and
/// changes that came meanwhile are applied next.
fn indexed(root: &Path, files: Option<Vec<String>>, cx: &mut App) {
    let mut pending = None;
    let mut announce = true;
    cx.update_global::<Projects, _>(|projects, _| {
        let info = projects.0.entry(root.to_owned()).or_default();
        if let Some(files) = files {
            // A walk of an unwatched folder that found nothing new.
            announce = info.indexed_at.is_none() || *info.files != files;
            info.files = Arc::new(files);
        }
        info.indexed_at = Some(Instant::now());
        info.indexing = false;
        pending = info.pending.take();
    });
    if announce {
        let event = t::HostEvent::FilesChanged(root.to_string_lossy().into_owned());
        registry::broadcast(event, cx);
    }
    if let Some(change) = pending {
        update(root, change, cx);
    }
}

/// The index `files` of `root` (canonical) after `change`, or `None` if no
/// file came or went. New folders are walked; lost events, or the root or a
/// folder above it moving, mean walking everything again.
fn apply(root: &Path, files: &[String], change: &Change) -> Option<Vec<String>> {
    if change.rescan || change.paths.iter().any(|p| root.starts_with(p)) {
        let fresh = index_files(root);
        return (fresh != files).then_some(fresh);
    }
    // Whether the index has anything starting with `prefix` (it's sorted).
    let holds = |prefix: &str| {
        let ix = files.partition_point(|f| f.as_str() < prefix);
        files.get(ix).is_some_and(|f| f.starts_with(prefix))
    };
    let mut added = Vec::new();
    let mut gone: HashSet<&str> = HashSet::new();
    let mut gone_dirs = Vec::new();
    for path in &change.paths {
        let Ok(rel) = path.strip_prefix(root) else { continue };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let listed = files.binary_search(&rel);
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {
                if listed.is_err() {
                    added.push(rel);
                }
            }
            // A folder new to the index (created, or moved in): walk it. One
            // it holds files in reports new ones itself.
            Ok(meta) if meta.is_dir() => {
                if !holds(&format!("{rel}/")) {
                    added.extend(walk(root, path, MAX_FILES));
                }
            }
            // Gone, or no longer a plain file: it and anything under it.
            _ => {
                if let Ok(ix) = listed {
                    gone.insert(files[ix].as_str());
                }
                let prefix = format!("{rel}/");
                if holds(&prefix) {
                    gone_dirs.push(prefix);
                }
            }
        }
    }
    if added.is_empty() && gone.is_empty() && gone_dirs.is_empty() {
        return None;
    }
    let mut next: Vec<String> = files
        .iter()
        .filter(|f| !gone.contains(f.as_str()) && !gone_dirs.iter().any(|d| f.starts_with(d)))
        .cloned()
        .collect();
    next.extend(added);
    next.sort_unstable();
    next.dedup();
    next.truncate(MAX_FILES);
    Some(next)
}

fn index_files(root: &Path) -> Vec<String> {
    let mut files = walk(root, root, MAX_FILES);
    files.sort_unstable();
    files
}

/// The files under `dir` that aren't ignored, relative to `root`, up to `max`.
fn walk(root: &Path, dir: &Path, max: usize) -> Vec<String> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for entry in walker.flatten() {
        if files.len() >= max {
            break;
        }
        if entry.file_type().is_some_and(|t| t.is_file())
            && let Ok(rel) = entry.path().strip_prefix(root)
        {
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    files
}

/// Fuzzy-match `query` against `candidate`; higher is better, `None` = no match.
/// Rewards contiguous runs, matches at word/path boundaries and in the file name.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = candidate.to_lowercase().chars().collect();
    if lower.len() != cand.len() {
        return None;
    }
    let file_start = candidate.rfind('/').map_or(0, |i| candidate[..=i].chars().count());
    let mut score = 0;
    let mut ci = 0;
    let mut prev_match: Option<usize> = None;
    for qc in query.to_lowercase().chars() {
        let found = (ci..lower.len()).find(|&i| lower[i] == qc)?;
        let boundary = found == 0
            || matches!(cand[found - 1], '/' | '_' | '-' | '.' | ' ')
            || (cand[found].is_uppercase() && cand[found - 1].is_lowercase());
        score += 1;
        if prev_match == Some(found.wrapping_sub(1)) {
            score += 5;
        }
        if boundary {
            score += 4;
        }
        if found >= file_start {
            score += 2;
        }
        prev_match = Some(found);
        ci = found + 1;
    }
    // Prefer shorter paths when otherwise equal.
    Some(score * 100 - cand.len() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn change(paths: &[PathBuf]) -> Change {
        Change { paths: paths.to_vec(), ..Change::default() }
    }

    #[test]
    fn changes_update_the_index_without_walking_it() {
        let root = scratch("apply");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/old")).unwrap();
        std::fs::write(root.join(".gitignore"), "/out\n").unwrap();
        for file in ["src/main.rs", "src/old/a.rs", "src/old/b.rs", "README.md"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let files = index_files(&root);
        assert_eq!(
            files,
            [".gitignore", "README.md", "src/main.rs", "src/old/a.rs", "src/old/b.rs"]
        );

        // Written: nothing came or went.
        assert_eq!(apply(&root, &files, &change(&[root.join("src/main.rs")])), None);

        // A file added, a file removed, a folder moved, an ignored folder made.
        std::fs::write(root.join("src/new.rs"), "x").unwrap();
        std::fs::remove_file(root.join("README.md")).unwrap();
        std::fs::rename(root.join("src/old"), root.join("src/moved")).unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/bin"), "x").unwrap();
        let next = apply(
            &root,
            &files,
            &change(&[
                root.join("src/new.rs"),
                root.join("README.md"),
                root.join("src/old"),
                root.join("src/moved"),
            ]),
        )
        .unwrap();
        assert_eq!(
            next,
            [".gitignore", "src/main.rs", "src/moved/a.rs", "src/moved/b.rs", "src/new.rs"]
        );
        assert_eq!(next, index_files(&root), "the same as walking again");

        // The root going means walking it: nothing's left.
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(apply(&root, &next, &change(&[root.clone()])), Some(Vec::new()));
    }

    #[test]
    fn fuzzy_prefers_file_name_and_contiguity() {
        let a = fuzzy_score("calc", "src/calc.py").unwrap();
        let b = fuzzy_score("calc", "src/c/a/l/c.txt").unwrap();
        assert!(a > b);
        assert!(fuzzy_score("xyz", "src/calc.py").is_none());
        assert!(
            fuzzy_score("thread", "src/thread.rs").unwrap()
                > fuzzy_score("thread", "src/ui/text_input_head.rs").unwrap_or(i32::MIN)
        );
    }
}
