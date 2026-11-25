//! Per-project context for the composer: a file index for `@` mentions and
//! the CLI's slash commands for `/` completion, and which of them are skills.
//!
//! A project's file index is built once, when someone first asks
//! ([`ensure`]), then kept up to date from file events ([`crate::watcher`]):
//! what changed is applied to the list off the main thread, and plugins
//! hear `files-changed` with the project's folder, for that and for its
//! repository's state moving (a commit, a checkout, staging). The home
//! folder and `/` aren't watched (something in them changes all the time),
//! nor is a folder whose watch failed: their index is walked again when
//! asked for once it's [`REINDEX_AFTER`] old, as before file events. A
//! folder with more than [`MAX_FILES`] files is watched, but its index holds
//! only part of it, so files coming or going there mean walking it again.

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
    /// The folder with symlinks resolved, as file events name it (`/tmp` is
    /// `/private/tmp`). Found by the first walk.
    canonical: Option<PathBuf>,
    /// The walk stopped at [`MAX_FILES`]: the index is only part of the folder.
    capped: bool,
    /// When the whole folder was last walked.
    walked_at: Option<Instant>,
    /// A walk is put off (see `changed`) and a timer will start it.
    deferred: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Watch {
    #[default]
    Off,
    On,
    /// Not watched: the home folder or `/` (changes all over, most of them
    /// past what the index holds), or the watch failed. The index is walked
    /// again when asked for and stale, as before file events.
    Polled,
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
                    .is_none_or(|at| info.watch == Watch::Polled && at.elapsed() > REINDEX_AFTER),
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
        // Watch before the walk: what changes while it runs is applied after it.
        let start_watch = info.watch == Watch::Off && !too_broad(path);
        if info.watch == Watch::Off {
            info.watch = if start_watch { Watch::On } else { Watch::Polled };
        }
        if start_watch {
            let root = path.to_owned();
            let handler: watcher::Handler = Rc::new(move |change, cx| changed(&root, change, cx));
            if let Err(err) = watcher::watch(path, Scope::Project, handler, cx) {
                watch_failed(path, &err, cx);
            }
        }
        let root = path.to_owned();
        let task = cx.background_spawn(async move {
            let files = index_files(&root);
            let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
            (
                root,
                Outcome {
                    files: Some(files),
                    canonical: Some(canonical),
                    walked: true,
                    relevant: false,
                    git: false,
                },
            )
        });
        cx.spawn(async move |cx| {
            let (root, outcome) = task.await;
            cx.update(|cx| indexed(&root, outcome, cx));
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
                // Plugins list the commands and skills (no topic).
                crate::plugins::registry::bump_epoch(cx);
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
        Err(err) => return watch_failed(root, &err, cx),
    };
    let Some(info) = cx.default_global::<Projects>().0.get_mut(root) else { return };
    if info.indexing {
        info.pending.get_or_insert_default().merge(change);
        return;
    }
    // A capped index walks again for files coming or going: at most once
    // per `REINDEX_AFTER`, since in a folder that size something is always
    // being made. What comes meanwhile waits for the next walk.
    let wait = info.walked_at.and_then(|at| REINDEX_AFTER.checked_sub(at.elapsed()));
    if info.capped
        && change.names
        && let Some(wait) = wait
    {
        info.pending.get_or_insert_default().merge(change);
        if !std::mem::replace(&mut info.deferred, true) {
            let root = root.to_owned();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(wait).await;
                cx.update(|cx| {
                    let Some(info) = cx.default_global::<Projects>().0.get_mut(&root) else {
                        return;
                    };
                    info.deferred = false;
                    // While indexing, `indexed` takes it.
                    if !info.indexing
                        && let Some(change) = info.pending.take()
                    {
                        changed(&root, Ok(change), cx);
                    }
                });
            })
            .detach();
        }
        return;
    }
    update(root, change, cx);
}

/// The home folder and `/` aren't watched: something changes in them all
/// the time, mostly in what the index can't hold (`~/Library`).
fn too_broad(path: &Path) -> bool {
    path.parent().is_none() || std::env::var_os("HOME").is_some_and(|home| path == home)
}

fn watch_failed(root: &Path, err: &str, cx: &mut App) {
    log!("[project] can't watch {}; re-indexing it when asked: {err}", root.display());
    if let Some(info) = cx.default_global::<Projects>().0.get_mut(root) {
        info.watch = Watch::Polled;
    }
}

/// What a walk or an update found.
struct Outcome {
    /// The new list; `None` when no file came or went.
    files: Option<Vec<String>>,
    /// From the first walk: the folder with symlinks resolved.
    canonical: Option<PathBuf>,
    /// The whole folder was walked (not only the changes applied).
    walked: bool,
    /// Something plugins see changed besides the list: a listed file was
    /// written, the repository's state moved, or events were lost.
    relevant: bool,
    /// The repository's state moved, or events were lost so it may have.
    git: bool,
}

/// Apply `change` to the index off the main thread.
fn update(root: &Path, change: Change, cx: &mut App) {
    let Some(info) = cx.default_global::<Projects>().0.get_mut(root) else { return };
    info.indexing = true;
    let files = info.files.clone();
    let capped = info.capped;
    let canonical = info.canonical.clone().unwrap_or_else(|| root.to_owned());
    let task = cx.background_spawn(async move { apply(&canonical, &files, capped, &change) });
    let root = root.to_owned();
    cx.spawn(async move |cx| {
        let outcome = task.await;
        cx.update(|cx| indexed(&root, outcome, cx));
    })
    .detach();
}

/// A walk or an update finished. Plugins hear about it if the list changed,
/// a listed file was written or the repository's state moved (and after the
/// first walk); then changes that came meanwhile are applied.
fn indexed(root: &Path, outcome: Outcome, cx: &mut App) {
    let mut pending = None;
    let mut announce = outcome.relevant;
    cx.update_global::<Projects, _>(|projects, _| {
        let info = projects.0.entry(root.to_owned()).or_default();
        if let Some(files) = outcome.files {
            announce |= info.indexed_at.is_none() || *info.files != files;
            info.capped = files.len() >= MAX_FILES;
            info.files = Arc::new(files);
        }
        if outcome.canonical.is_some() {
            info.canonical = outcome.canonical;
        }
        let now = Instant::now();
        info.indexed_at = Some(now);
        if outcome.walked {
            info.walked_at = Some(now);
        }
        info.indexing = false;
        pending = info.pending.take();
    });
    if announce {
        let root = root.to_string_lossy().into_owned();
        registry::broadcast(t::HostEvent::FilesChanged(root.clone()), cx);
        if outcome.git {
            registry::broadcast(t::HostEvent::GitChanged(root), cx);
        }
    }
    if let Some(change) = pending {
        changed(root, Ok(change), cx);
    }
}

/// The index `files` of `root` (canonical) after `change`. New folders are
/// walked; lost events, the ignore rules or the root moving mean walking
/// everything again. A `capped` index holds only part of the folder, so a
/// file coming or going there walks it again too (still capped, but the
/// same part), and a file it doesn't list being written changes nothing.
fn apply(root: &Path, files: &[String], capped: bool, change: &Change) -> Outcome {
    let rel_of = |path: &Path| {
        let rel = path.strip_prefix(root).ok()?;
        Some(rel.to_string_lossy().replace('\\', "/"))
    };
    let written =
        change.paths.iter().any(|p| rel_of(p).is_some_and(|rel| files.binary_search(&rel).is_ok()));
    // Lost events may have hidden writes (or `info/exclude` changed, which
    // git's marks read): tell plugins even if the list comes out the same.
    let git = change.git || change.rescan;
    let relevant = git || written;
    let outcome = |files, walked| Outcome { files, canonical: None, walked, relevant, git };
    if change.rescan || (capped && change.names) || change.paths.iter().any(|p| root.starts_with(p))
    {
        let fresh = index_files(root);
        return outcome((fresh != files).then_some(fresh), true);
    }
    if capped {
        return outcome(None, false);
    }
    outcome(apply_names(root, files, change), false)
}

/// [`apply`] for an index that holds the whole folder: the new list, or
/// `None` if no file came or went.
fn apply_names(root: &Path, files: &[String], change: &Change) -> Option<Vec<String>> {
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

        // Written: nothing came or went, but plugins hear about it.
        let written = apply(&root, &files, false, &change(&[root.join("src/main.rs")]));
        assert!(written.files.is_none() && written.relevant && !written.git);

        // The repository's state moved: plugins hear it's git.
        let committed = apply(&root, &files, false, &Change { git: true, ..Change::default() });
        assert!(committed.files.is_none() && committed.relevant && committed.git);

        // A file added, a file removed, a folder moved, an ignored folder made.
        std::fs::write(root.join("src/new.rs"), "x").unwrap();
        std::fs::remove_file(root.join("README.md")).unwrap();
        std::fs::rename(root.join("src/old"), root.join("src/moved")).unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/bin"), "x").unwrap();
        let moved = Change {
            names: true,
            ..change(&[
                root.join("src/new.rs"),
                root.join("README.md"),
                root.join("src/old"),
                root.join("src/moved"),
            ])
        };
        let next = apply(&root, &files, false, &moved).files.unwrap();
        assert_eq!(
            next,
            [".gitignore", "src/main.rs", "src/moved/a.rs", "src/moved/b.rs", "src/new.rs"]
        );
        assert_eq!(next, index_files(&root), "the same as walking again");

        // A file made and gone within one burst: nothing to tell.
        let fleeting = apply(&root, &next, false, &change(&[root.join("src/tmp.rs")]));
        assert!(fleeting.files.is_none() && !fleeting.relevant);

        // The root going means walking it: nothing's left.
        std::fs::remove_dir_all(&root).unwrap();
        let gone = apply(&root, &next, false, &change(std::slice::from_ref(&root)));
        assert_eq!(gone.files, Some(Vec::new()));
    }

    #[test]
    fn a_capped_index_walks_again_for_names_and_ignores_unlisted_writes() {
        let root = scratch("capped");
        std::fs::write(root.join("a.rs"), "x").unwrap();
        std::fs::write(root.join("b.rs"), "x").unwrap();
        // As if the walk had stopped after `a.rs`.
        let files = vec!["a.rs".to_owned()];
        let unlisted = apply(&root, &files, true, &change(&[root.join("b.rs")]));
        assert!(unlisted.files.is_none() && !unlisted.relevant, "a file it doesn't list");
        let listed = apply(&root, &files, true, &change(&[root.join("a.rs")]));
        assert!(listed.files.is_none() && listed.relevant, "a file it lists");
        std::fs::write(root.join("c.rs"), "x").unwrap();
        let named = Change { names: true, ..change(&[root.join("c.rs")]) };
        let walked = apply(&root, &files, true, &named);
        assert_eq!(walked.files.unwrap(), ["a.rs", "b.rs", "c.rs"], "walked again");
        let _ = std::fs::remove_dir_all(&root);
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
