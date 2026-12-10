//! One file watcher for the whole app, on the OS's file events (FSEvents on
//! macOS, through `notify`): the project index ([`crate::project`]),
//! plugins' `watch` ([`crate::plugins::fs`]) and the plugin folders
//! ([`crate::plugins::manager`]) hear about changes from it rather than
//! polling.
//!
//! The work happens on a thread of its own: it adds and removes the native
//! watches, collects events, waits for a burst (a checkout, a build writing
//! thousands of files) to settle ([`QUIET`], or at most [`MAX_WAIT`] while
//! events keep coming), then works out what each watch cares about. So the
//! main thread hears once per burst, and only about what matters to someone:
//!
//! - **A path** ([`Scope::Path`]): anything at it or under it, or a folder
//!   above it being moved or removed. It needn't exist yet.
//! - **A project** ([`Scope::Project`]): what isn't ignored (`.gitignore`,
//!   `.ignore`, `.git/info/exclude`, git's global excludes, as the index's
//!   walker reads them), and inside its repository's git folder only what
//!   moves the repository's state: `HEAD`, `index`, refs, and worktrees
//!   coming or going. A build writing to `target/` wakes nothing but this
//!   thread.
//!
//! Handlers run on the main thread, with the [`Change`] or, if the watch
//! couldn't start, why not.

use std::{
    collections::{HashMap, hash_map::Entry},
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc as async_mpsc};
use gpui::{App, Global};
use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};
use notify::{EventKind, RecursiveMode, Watcher as _, event::ModifyKind};

/// A burst is over once nothing came for this long.
const QUIET: Duration = Duration::from_millis(150);
/// Hand over what came so far at least this often while events keep coming.
const MAX_WAIT: Duration = Duration::from_secs(1);
/// How long FSEvents gathers events before handing them over (the first after
/// a quiet spell comes at once).
const LATENCY: Duration = Duration::from_millis(50);
/// A project forgets the ignore decisions it cached past this many folders
/// (a project at `~` sees changes all over).
const MAX_CACHED_DIRS: usize = 20_000;

pub type WatchId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A file or folder, and everything under it.
    Path,
    /// A project folder: what isn't ignored, and its repository's state.
    Project,
}

/// What changed, for one watch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Paths created, removed, renamed or written (absolute and canonical:
    /// symlinks resolved, `/tmp` as `/private/tmp`). The watched path itself,
    /// or a folder above it, when it was moved or removed. For a project:
    /// not its git folder (that's [`Change::git`]).
    pub paths: Vec<PathBuf>,
    /// Some of `paths` were created, removed or renamed, not only written.
    pub names: bool,
    /// The project's repository state moved: a commit, a checkout, staging,
    /// a branch moving, a worktree added or removed.
    pub git: bool,
    /// Events were dropped, or a project's ignore rules changed: what's
    /// watched may have changed anywhere.
    pub rescan: bool,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.git && !self.rescan
    }

    /// Fold a later change into this one.
    pub fn merge(&mut self, later: Change) {
        // Sorted, not searched: two bursts can hold thousands of paths each.
        self.paths.extend(later.paths);
        self.paths.sort_unstable();
        self.paths.dedup();
        self.names |= later.names;
        self.git |= later.git;
        self.rescan |= later.rescan;
    }
}

/// Called on the main thread with each change, or once with an error if the
/// watch couldn't start (the path, or a project's folder, isn't there); the
/// watch is gone then.
pub type Handler = Rc<dyn Fn(Result<Change, String>, &mut App)>;

#[derive(Default)]
struct Handlers(HashMap<WatchId, Handler>);

impl Global for Handlers {}

enum Msg {
    Watch(WatchId, PathBuf, Scope),
    Unwatch(WatchId),
    Event(notify::Result<notify::Event>),
}

/// What the thread hands the main thread.
enum Out {
    Changed(WatchId, Change),
    Failed(WatchId, String),
}

static TO_WORKER: OnceLock<mpsc::Sender<Msg>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Start the watcher's thread, and the main-thread loop that runs handlers.
pub fn init(cx: &mut App) {
    if TO_WORKER.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let (out_tx, mut out_rx) = async_mpsc::unbounded();
    let worker = Worker::new(tx.clone(), out_tx);
    let spawned =
        std::thread::Builder::new().name("file-watcher".into()).spawn(move || worker.run(&rx));
    if let Err(err) = spawned {
        log!("[watcher] can't start its thread: {err}");
        return;
    }
    let _ = TO_WORKER.set(tx);
    cx.spawn(async move |cx| {
        while let Some(batch) = out_rx.next().await {
            cx.update(|cx| deliver(batch, cx));
        }
    })
    .detach();
}

fn deliver(batch: Vec<Out>, cx: &mut App) {
    for out in batch {
        let (id, result) = match out {
            Out::Changed(id, change) => (id, Ok(change)),
            Out::Failed(id, err) => (id, Err(err)),
        };
        // Cloned out: a handler may watch or unwatch. A watch that failed
        // is over: its handler goes.
        let handler = match &result {
            Ok(_) => cx.try_global::<Handlers>().and_then(|h| h.0.get(&id)).cloned(),
            Err(_) => cx.default_global::<Handlers>().0.remove(&id),
        };
        if let Some(handler) = handler {
            handler(result, cx);
        }
    }
}

/// Watch `path`; `handler` hears about changes until [`unwatch`]. Returns at
/// once: the native watch starts on the watcher's thread, and if it can't,
/// `handler` hears why. Fails only if the watcher isn't running.
pub fn watch(path: &Path, scope: Scope, handler: Handler, cx: &mut App) -> Result<WatchId, String> {
    let tx = TO_WORKER.get().ok_or("the file watcher isn't running")?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    cx.default_global::<Handlers>().0.insert(id, handler);
    let _ = tx.send(Msg::Watch(id, path.to_owned(), scope));
    Ok(id)
}

pub fn unwatch(id: WatchId, cx: &mut App) {
    if let Some(handlers) = cx.try_global::<Handlers>()
        && handlers.0.contains_key(&id)
    {
        cx.global_mut::<Handlers>().0.remove(&id);
    }
    if let Some(tx) = TO_WORKER.get() {
        let _ = tx.send(Msg::Unwatch(id));
    }
}

/// Hands `notify`'s events to the worker's queue.
struct Forward(mpsc::Sender<Msg>);

impl notify::EventHandler for Forward {
    fn handle_event(&mut self, event: notify::Result<notify::Event>) {
        let _ = self.0.send(Msg::Event(event));
    }
}

// ---- The watcher's thread -------------------------------------------------------------

struct Worker {
    /// For `notify`'s handler, once the native watcher starts.
    to_self: mpsc::Sender<Msg>,
    out: async_mpsc::UnboundedSender<Vec<Out>>,
    native: Option<notify::RecommendedWatcher>,
    /// Native watches (canonical folders) and how many watches use each.
    roots: HashMap<PathBuf, usize>,
    subs: HashMap<WatchId, Sub>,
    /// The burst so far: path → whether it was created, removed or renamed
    /// (rather than only written).
    pending: HashMap<PathBuf, bool>,
    /// Folders FSEvents says to look through again (it dropped events).
    rescan: Vec<PathBuf>,
    rescan_all: bool,
    first: Option<Instant>,
    last: Instant,
}

impl Worker {
    fn new(to_self: mpsc::Sender<Msg>, out: async_mpsc::UnboundedSender<Vec<Out>>) -> Self {
        Worker {
            to_self,
            out,
            native: None,
            roots: HashMap::new(),
            subs: HashMap::new(),
            pending: HashMap::new(),
            rescan: Vec::new(),
            rescan_all: false,
            first: None,
            last: Instant::now(),
        }
    }

    fn run(mut self, rx: &mpsc::Receiver<Msg>) {
        loop {
            let msg = match self.first {
                None => match rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => return,
                },
                Some(first) => {
                    let due = (self.last + QUIET).min(first + MAX_WAIT);
                    match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(msg) => msg,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            self.flush();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            };
            match msg {
                Msg::Watch(id, path, scope) => self.add(id, &path, scope),
                Msg::Unwatch(id) => self.remove(id),
                Msg::Event(Ok(event)) => self.collect(event),
                Msg::Event(Err(err)) => {
                    log!("[watcher] {err}");
                    if matches!(err.kind, notify::ErrorKind::MaxFilesWatch) {
                        self.rescan_all = true;
                        self.touch();
                    }
                }
            }
            // A steady stream never goes quiet: hand over what came so far.
            if self.first.is_some_and(|first| first.elapsed() >= MAX_WAIT) {
                self.flush();
            }
        }
    }

    fn touch(&mut self) {
        self.last = Instant::now();
        self.first.get_or_insert(self.last);
    }

    fn collect(&mut self, event: notify::Event) {
        if event.need_rescan() {
            if event.paths.is_empty() {
                self.rescan_all = true;
            } else {
                self.rescan.extend(event.paths);
            }
            self.touch();
            return;
        }
        let structural = match event.kind {
            EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Name(_)) => true,
            EventKind::Modify(ModifyKind::Metadata(_)) | EventKind::Access(_) => {
                // Permissions, times and xattrs say nothing about contents.
                return;
            }
            EventKind::Modify(_) | EventKind::Any | EventKind::Other => false,
        };
        if event.paths.is_empty() {
            return;
        }
        for path in event.paths {
            *self.pending.entry(path).or_default() |= structural;
        }
        self.touch();
    }

    fn flush(&mut self) {
        self.first = None;
        let pending = std::mem::take(&mut self.pending);
        let rescan = std::mem::take(&mut self.rescan);
        let rescan_all = std::mem::take(&mut self.rescan_all);
        let mut batch = Vec::new();
        for (id, sub) in &mut self.subs {
            let mut change = sub.filter(&pending);
            // A project against every folder it watches: a worktree's git
            // folder is outside it. (A path's root may be far above it.)
            let lost = |watched: &PathBuf| {
                rescan.iter().any(|p| p.starts_with(watched) || watched.starts_with(p))
            };
            change.rescan |= rescan_all
                || lost(&sub.path)
                || (sub.project.is_some() && sub.roots.iter().any(lost));
            if !change.is_empty() {
                batch.push(Out::Changed(*id, change));
            }
        }
        if !batch.is_empty() {
            let _ = self.out.unbounded_send(batch);
        }
    }

    fn add(&mut self, id: WatchId, path: &Path, scope: Scope) {
        let started = Sub::new(path, scope).and_then(|sub| {
            let mut added: Vec<PathBuf> = Vec::new();
            for root in &sub.roots {
                if let Err(err) = self.hold(root) {
                    for root in added {
                        self.release(&root);
                    }
                    return Err(format!("{}: {err}", root.display()));
                }
                added.push(root.clone());
            }
            Ok(sub)
        });
        match started {
            Ok(sub) => {
                self.subs.insert(id, sub);
            }
            Err(err) => {
                let _ = self.out.unbounded_send(vec![Out::Failed(id, err)]);
            }
        }
    }

    fn remove(&mut self, id: WatchId) {
        if let Some(sub) = self.subs.remove(&id) {
            for root in &sub.roots {
                self.release(root);
            }
        }
    }

    /// Watch `root` natively, unless a watch already does.
    fn hold(&mut self, root: &Path) -> Result<(), String> {
        if let Some(count) = self.roots.get_mut(root) {
            *count += 1;
            return Ok(());
        }
        if self.native.is_none() {
            let config = notify::Config::default().with_fsevent_latency(LATENCY);
            let watcher = notify::RecommendedWatcher::new(Forward(self.to_self.clone()), config)
                .map_err(|err| err.to_string())?;
            self.native = Some(watcher);
        }
        let native = self.native.as_mut().ok_or("no native watcher")?;
        native.watch(root, RecursiveMode::Recursive).map_err(|err| err.to_string())?;
        self.roots.insert(root.to_owned(), 1);
        Ok(())
    }

    fn release(&mut self, root: &Path) {
        let Entry::Occupied(mut entry) = self.roots.entry(root.to_owned()) else { return };
        *entry.get_mut() -= 1;
        if *entry.get() == 0 {
            entry.remove();
            if let Some(native) = &mut self.native {
                let _ = native.unwatch(root);
            }
        }
    }
}

/// One watch, as the thread sees it.
struct Sub {
    /// What's watched, canonical (as much of it as exists).
    path: PathBuf,
    /// The folders watched natively for it.
    roots: Vec<PathBuf>,
    project: Option<Project>,
}

impl Sub {
    fn new(path: &Path, scope: Scope) -> Result<Sub, String> {
        match scope {
            Scope::Path => {
                let (path, existing) = canonical_scope(path);
                // A file's folder, so replacing it (written beside, renamed
                // over) is seen too.
                let root = if existing.is_dir() {
                    existing
                } else {
                    existing.parent().map(Path::to_owned).unwrap_or(existing)
                };
                Ok(Sub { path, roots: vec![root], project: None })
            }
            Scope::Project => {
                let root = dunce::canonicalize(path)
                    .map_err(|err| format!("{}: {err}", path.display()))?;
                if !root.is_dir() {
                    return Err(format!("{}: not a folder", root.display()));
                }
                let project = Project::new(&root);
                let mut roots = vec![root.clone()];
                // A worktree's git folder is in the main checkout's.
                if let Some(common) = &project.common_dir
                    && !common.starts_with(&root)
                {
                    roots.push(common.clone());
                }
                Ok(Sub { path: root, roots, project: Some(project) })
            }
        }
    }

    fn filter(&mut self, pending: &HashMap<PathBuf, bool>) -> Change {
        let mut change = Change::default();
        match &mut self.project {
            None => {
                for (path, &structural) in pending {
                    if path.starts_with(&self.path) || (structural && self.path.starts_with(path)) {
                        change.paths.push(path.clone());
                        change.names |= structural;
                    }
                }
            }
            Some(project) => {
                // Read the ignore files again when one changed: files may
                // have become ignored, or not, without any event of their
                // own, so the project looks at everything again.
                if pending.keys().any(|p| project.is_ignore_file(p)) {
                    project.forget_ignores();
                    change.rescan = true;
                } else if project.dirs.len() > MAX_CACHED_DIRS {
                    project.forget_ignores();
                }
                for (path, &structural) in pending {
                    match project.classify(path, structural) {
                        Kind::Skip => {}
                        Kind::Git => change.git = true,
                        Kind::Tree => {
                            change.paths.push(path.clone());
                            change.names |= structural;
                        }
                    }
                }
            }
        }
        change.paths.sort();
        change
    }
}

/// `path` with its existing part canonical, and that existing part.
fn canonical_scope(path: &Path) -> (PathBuf, PathBuf) {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(canonical) = dunce::canonicalize(existing) {
            let mut full = canonical.clone();
            full.extend(missing.iter().rev());
            return (full, canonical);
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return (path.to_owned(), PathBuf::from("/"));
        };
        missing.push(name);
        existing = parent;
    }
}

enum Kind {
    Skip,
    Git,
    Tree,
}

/// A project folder's repository and ignore rules.
struct Project {
    root: PathBuf,
    /// The repository's folder for this checkout (a worktree has its own).
    git_dir: Option<PathBuf>,
    /// The folder every worktree shares: refs, the main checkout's `HEAD`.
    common_dir: Option<PathBuf>,
    /// Where ignore files start to count: the repository's top, else the root.
    top: PathBuf,
    /// Each folder's ignore files, as read so far.
    rules: HashMap<PathBuf, Arc<DirRules>>,
    /// The repository's `info/exclude`.
    exclude: Option<Gitignore>,
    /// Git's global excludes (`core.excludesFile`).
    global: Option<Gitignore>,
    /// Folders known to be ignored (or not), themselves or by a parent.
    dirs: HashMap<PathBuf, bool>,
}

impl Project {
    fn new(root: &Path) -> Project {
        let found = root.ancestors().find_map(|dir| {
            let dot_git = dir.join(".git");
            let git_dir = if dot_git.is_dir() {
                dot_git
            } else {
                // A worktree: `.git` is a file saying `gitdir: <path>`.
                let text = std::fs::read_to_string(&dot_git).ok()?;
                let target = text.trim().strip_prefix("gitdir:")?.trim();
                dunce::canonicalize(dir.join(target)).ok()?
            };
            let common = std::fs::read_to_string(git_dir.join("commondir"))
                .ok()
                .and_then(|rel| dunce::canonicalize(git_dir.join(rel.trim())).ok())
                .unwrap_or_else(|| git_dir.clone());
            Some((dir.to_owned(), git_dir, common))
        });
        let (top, git_dir, common_dir) = match found {
            Some((top, git_dir, common)) => (top, Some(git_dir), Some(common)),
            None => (root.to_owned(), None, None),
        };
        let mut project = Project {
            root: root.to_owned(),
            git_dir,
            common_dir,
            top,
            rules: HashMap::new(),
            exclude: None,
            global: None,
            dirs: HashMap::new(),
        };
        project.forget_ignores();
        project
    }

    fn in_git(&self) -> bool {
        self.git_dir.is_some()
    }

    fn forget_ignores(&mut self) {
        self.rules.clear();
        self.dirs.clear();
        self.exclude = None;
        self.global = None;
        if let Some(common) = &self.common_dir {
            let mut builder = GitignoreBuilder::new(&self.top);
            if builder.add(common.join("info/exclude")).is_none() {
                self.exclude = builder.build().ok();
            }
            self.global = Some(GitignoreBuilder::new(&self.top).build_global().0);
        }
    }

    fn is_ignore_file(&mut self, path: &Path) -> bool {
        if self.common_dir.as_ref().is_some_and(|c| path == c.join("info/exclude")) {
            return true;
        }
        let name = path.file_name();
        if name != Some(OsStr::new(".gitignore")) && name != Some(OsStr::new(".ignore")) {
            return false;
        }
        let Ok(rel) = path.strip_prefix(&self.top) else {
            return false;
        };
        if rel.components().any(|c| c.as_os_str() == ".git") {
            return false;
        }
        !path.parent().is_some_and(|dir| self.dir_ignored(dir))
    }

    fn classify(&mut self, path: &Path, structural: bool) -> Kind {
        // The worktree's own git folder first: it's inside the common one.
        if let Some(git_dir) = &self.git_dir
            && Some(git_dir) != self.common_dir.as_ref()
            && let Ok(rel) = path.strip_prefix(git_dir)
        {
            return if git_state(rel, true, structural) { Kind::Git } else { Kind::Skip };
        }
        if let Some(common) = &self.common_dir
            && let Ok(rel) = path.strip_prefix(common)
        {
            let own = self.git_dir.as_ref() == Some(common);
            return if git_state(rel, own, structural) { Kind::Git } else { Kind::Skip };
        }
        if let Ok(rel) = path.strip_prefix(&self.root) {
            if rel.as_os_str().is_empty() {
                // The root itself: only its going (or coming back) matters.
                return if structural { Kind::Tree } else { Kind::Skip };
            }
            if rel.components().any(|c| c.as_os_str() == ".git") || self.ignored(path) {
                return Kind::Skip;
            }
            return Kind::Tree;
        }
        // A folder above the root moved or went.
        if structural && self.root.starts_with(path) { Kind::Tree } else { Kind::Skip }
    }

    /// Whether `path` (under the root) is ignored, itself or by a folder above it.
    fn ignored(&mut self, path: &Path) -> bool {
        if path.parent().is_some_and(|dir| self.dir_ignored(dir)) {
            return true;
        }
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        self.matches(path, is_dir)
    }

    fn dir_ignored(&mut self, dir: &Path) -> bool {
        if !dir.starts_with(&self.top) || dir == self.top {
            return false;
        }
        if let Some(&known) = self.dirs.get(dir) {
            return known;
        }
        // Under an ignored folder: not worth remembering (`target/` alone
        // makes thousands of folders).
        if dir.parent().is_some_and(|parent| self.dir_ignored(parent)) {
            return true;
        }
        let ignored = self.matches(dir, true);
        self.dirs.insert(dir.to_owned(), ignored);
        ignored
    }

    /// What the ignore files say about `path` itself, as the index's walker
    /// reads them: `.ignore` files beat `.gitignore` ones at any level, the
    /// nearest first, then `info/exclude` and the global excludes. Inside a
    /// nested repository, the outer `.gitignore`s and `info/exclude` don't
    /// count (`.ignore` files still do).
    fn matches(&mut self, path: &Path, is_dir: bool) -> bool {
        let mut rules = Vec::new();
        // How many of `rules` (nearest first) are inside the nested
        // repository, if `path` is in one.
        let mut nested = None;
        let top = self.top.clone();
        for dir in path.ancestors().skip(1).take_while(|dir| dir.starts_with(&top)) {
            let found = self.rules_in(dir);
            let repo = found.repo;
            rules.push(found);
            if repo && dir != top && nested.is_none() {
                nested = Some(rules.len());
            }
        }
        let decided = |matcher: &Gitignore| match matcher.matched(path, is_dir) {
            Match::None => None,
            Match::Ignore(_) => Some(true),
            Match::Whitelist(_) => Some(false),
        };
        let ignores = rules.iter().filter_map(|r| r.ignore.as_ref());
        let gitignores =
            rules[..nested.unwrap_or(rules.len())].iter().filter_map(|r| r.gitignore.as_ref());
        let exclude = self.exclude.as_ref().filter(|_| nested.is_none());
        ignores
            .chain(gitignores)
            .chain(exclude)
            .chain(self.global.as_ref())
            .find_map(decided)
            .unwrap_or(false)
    }

    /// The ignore files in `dir`. `.gitignore` only counts in a repository,
    /// as for the index's walker.
    fn rules_in(&mut self, dir: &Path) -> Arc<DirRules> {
        if let Some(found) = self.rules.get(dir) {
            return found.clone();
        }
        let read = |name: &str| {
            let file = dir.join(name);
            if !file.is_file() {
                return None;
            }
            let mut builder = GitignoreBuilder::new(dir);
            if builder.add(&file).is_some() {
                return None;
            }
            builder.build().ok()
        };
        let found = Arc::new(DirRules {
            ignore: read(".ignore"),
            gitignore: if self.in_git() { read(".gitignore") } else { None },
            repo: dir.join(".git").exists(),
        });
        self.rules.insert(dir.to_owned(), found.clone());
        found
    }
}

/// One folder's ignore files.
struct DirRules {
    ignore: Option<Gitignore>,
    gitignore: Option<Gitignore>,
    /// It's a repository's top (it has a `.git`).
    repo: bool,
}

/// Whether a change at `rel` in a git folder moves the repository's state.
/// `own`: it's this checkout's folder (its `index` counts); otherwise the
/// shared one, whose `HEAD` is the main checkout's.
fn git_state(rel: &Path, own: bool, structural: bool) -> bool {
    if rel.extension() == Some(OsStr::new("lock")) {
        return false;
    }
    let parts: Vec<Component<'_>> = rel.components().collect();
    let first = parts.first().map(|c| c.as_os_str());
    match first.and_then(OsStr::to_str) {
        Some("HEAD" | "packed-refs") if parts.len() == 1 => true,
        Some("index") if parts.len() == 1 => own,
        Some("refs") => true,
        // A worktree added or removed.
        Some("worktrees") => parts.len() == 2 && structural,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dunce::canonicalize(&dir).unwrap()
    }

    fn pending(paths: &[(&Path, bool)]) -> HashMap<PathBuf, bool> {
        paths.iter().map(|(p, s)| (p.to_path_buf(), *s)).collect()
    }

    #[test]
    fn project_skips_ignored_paths_and_git_internals() {
        let root = scratch("project");
        std::fs::create_dir_all(root.join(".git/refs/heads")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects/ab")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("src/gen")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n*.log\n").unwrap();
        std::fs::write(root.join("src/.gitignore"), "gen/\n!keep.log\n").unwrap();
        let mut sub = Sub::new(&root, Scope::Project).unwrap();
        let change = sub.filter(&pending(&[
            (&root.join("target/debug/app"), true),
            (&root.join("build.log"), false),
            (&root.join("src/keep.log"), false),
            (&root.join("src/gen/out.rs"), true),
            (&root.join("src/main.rs"), false),
            (&root.join(".git/objects/ab/cdef"), true),
            (&root, false),
        ]));
        assert_eq!(change.paths, [root.join("src/keep.log"), root.join("src/main.rs")]);
        assert!(!change.git);
        let change = sub.filter(&pending(&[
            (&root.join(".git/index"), false),
            (&root.join(".git/index.lock"), true),
        ]));
        assert!(change.git && change.paths.is_empty());
        let change = sub.filter(&pending(&[(&root.join(".git/refs/heads/main"), false)]));
        assert!(change.git);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_changed_gitignore_is_read_again() {
        let root = scratch("reignore");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        let mut sub = Sub::new(&root, Scope::Project).unwrap();
        let file = root.join("out/a");
        assert_eq!(sub.filter(&pending(&[(&file, false)])).paths, std::slice::from_ref(&file));
        std::fs::write(root.join(".gitignore"), "out/\n").unwrap();
        let change = sub.filter(&pending(&[(&root.join(".gitignore"), true), (&file, false)]));
        assert_eq!(change.paths, [root.join(".gitignore")]);
        assert!(change.rescan, "what the index holds changed without events of its own");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ignore_files_beat_gitignores_and_rules_stop_at_a_nested_repository() {
        let root = scratch("precedence");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("vendor/lib/.git")).unwrap();
        // The root's `.ignore` keeps what the nearer `.gitignore` drops.
        std::fs::write(root.join(".ignore"), "!keep.log\n*.bak\n").unwrap();
        std::fs::write(root.join("sub/.gitignore"), "*.log\n").unwrap();
        // The outer repository's rules don't reach into the nested one.
        std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        let mut sub = Sub::new(&root, Scope::Project).unwrap();
        let change = sub.filter(&pending(&[
            (&root.join("sub/keep.log"), false),
            (&root.join("sub/drop.log"), false),
            (&root.join("x.tmp"), false),
            (&root.join("vendor/lib/y.tmp"), false),
            (&root.join("vendor/lib/z.bak"), false),
        ]));
        assert_eq!(change.paths, [root.join("sub/keep.log"), root.join("vendor/lib/y.tmp")]);
        // What the index's walker keeps, the same way.
        for file in
            ["sub/keep.log", "sub/drop.log", "x.tmp", "vendor/lib/y.tmp", "vendor/lib/z.bak"]
        {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let mut walked: Vec<PathBuf> = ignore::WalkBuilder::new(&root)
            .hidden(false)
            .filter_entry(|e| e.file_name() != ".git")
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| e.into_path())
            .filter(|p| p.file_name().is_some_and(|n| n != ".ignore" && n != ".gitignore"))
            .collect();
        walked.sort();
        assert_eq!(walked, change.paths);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_git_state_is_in_the_shared_folder() {
        let main = scratch("worktree-main");
        let wt = scratch("worktree-wt");
        std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(main.join(".git/refs/heads")).unwrap();
        std::fs::write(main.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        let mut sub = Sub::new(&wt, Scope::Project).unwrap();
        assert_eq!(sub.roots, [wt.clone(), main.join(".git")]);
        let git = |sub: &mut Sub, path: PathBuf| sub.filter(&pending(&[(&path, false)])).git;
        assert!(git(&mut sub, main.join(".git/worktrees/wt/index")), "its own index");
        assert!(git(&mut sub, main.join(".git/worktrees/wt/HEAD")), "its own HEAD");
        assert!(git(&mut sub, main.join(".git/refs/heads/main")), "a branch moved");
        assert!(git(&mut sub, main.join(".git/HEAD")), "the main checkout's branch");
        assert!(!git(&mut sub, main.join(".git/index")), "the main checkout's index");
        assert!(!git(&mut sub, main.join(".git/worktrees/other/index")), "another worktree");
        let _ = std::fs::remove_dir_all(&main);
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn a_path_watch_hears_its_path_and_folders_above_going() {
        let dir = scratch("path");
        let watched = dir.join("data/state.json");
        let mut sub = Sub::new(&watched, Scope::Path).unwrap();
        assert_eq!(sub.roots, std::slice::from_ref(&dir), "the nearest folder that exists");
        let change = sub.filter(&pending(&[
            (&dir.join("data/state.json"), true),
            (&dir.join("data/other.json"), true),
            (&dir, false),
        ]));
        assert_eq!(change.paths, std::slice::from_ref(&watched));
        assert_eq!(sub.filter(&pending(&[(&dir, true)])).paths, std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The thread's next batch, if one comes before `until`.
    fn next_batch(
        rx: &mut async_mpsc::UnboundedReceiver<Vec<Out>>,
        until: Instant,
    ) -> Option<Vec<Out>> {
        while Instant::now() < until {
            match rx.try_recv() {
                Ok(batch) => return Some(batch),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        None
    }

    /// The real thing: FSEvents through the thread, debounced into one change.
    #[test]
    fn events_arrive_once_per_burst() {
        let root = scratch("live");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
        let (tx, relay_rx) = mpsc::channel::<Msg>();
        let (relay_tx, rx) = mpsc::channel();
        // FSEvents hands a burst over in parts, the later ones `LATENCY` or
        // more after the first, and on a loaded machine the gap can pass
        // `QUIET`. While `held`, events wait here until the burst's last
        // write is in, then reach the thread together: the test checks the
        // thread's debouncing and filtering, not the OS's pace.
        let held = Arc::new(AtomicBool::new(false));
        let holding = held.clone();
        std::thread::spawn(move || {
            let mut waiting = Vec::new();
            for msg in relay_rx {
                if !holding.load(Ordering::Acquire) {
                    if relay_tx.send(msg).is_err() {
                        return;
                    }
                    continue;
                }
                let last = matches!(&msg, Msg::Event(Ok(event))
                    if event.paths.iter().any(|p| p.ends_with("b.rs")));
                waiting.push(msg);
                if last {
                    holding.store(false, Ordering::Release);
                    for msg in std::mem::take(&mut waiting) {
                        if relay_tx.send(msg).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let (out_tx, mut out_rx) = async_mpsc::unbounded();
        let worker = Worker::new(tx.clone(), out_tx);
        std::thread::spawn(move || worker.run(&rx));
        tx.send(Msg::Watch(1, root.clone(), Scope::Project)).unwrap();
        // FSEvents can hand over the setup above late, after the stream
        // starts, and it can start late on a busy machine. Write markers
        // until one comes through (events arrive in order, so the setup's
        // are in by then), then drop everything until things go quiet.
        let deadline = Instant::now() + Duration::from_secs(10);
        let has = |batch: &[Out], path: &Path| {
            batch.iter().any(|out| match out {
                Out::Changed(1, change) => change.paths.iter().any(|p| p == path),
                _ => false,
            })
        };
        for round in 0.. {
            assert!(Instant::now() < deadline, "the watch never started");
            // A new marker each round: once the newest is in, every older
            // one is too, so none can trail into the burst.
            let ready = root.join(format!("ready-{round}"));
            std::fs::write(&ready, "x").unwrap();
            if std::iter::from_fn(|| {
                next_batch(&mut out_rx, (Instant::now() + QUIET * 2).min(deadline))
            })
            .any(|batch| has(&batch, &ready))
            {
                break;
            }
        }
        let settled = Instant::now() + Duration::from_secs(5);
        while next_batch(&mut out_rx, Instant::now() + QUIET * 3).is_some() {
            assert!(Instant::now() < settled, "the setup never settled");
        }
        held.store(true, Ordering::Release);
        for n in 0..20 {
            std::fs::write(root.join(format!("target/{n}.o")), "x").unwrap();
        }
        std::fs::write(root.join("a.rs"), "x").unwrap();
        std::fs::write(root.join("b.rs"), "x").unwrap();
        // Wait for the burst, then a while longer for anything after it.
        let mut paths = Vec::new();
        let mut batches = 0;
        let mut until = Instant::now() + Duration::from_secs(5);
        while let Some(batch) = next_batch(&mut out_rx, until) {
            batches += 1;
            for out in batch {
                if let Out::Changed(1, change) = out {
                    paths.extend(change.paths);
                }
            }
            until = Instant::now() + QUIET * 3;
        }
        // Under the root as a project has it (`dunce`'s form): on Windows,
        // no `\\?\` prefix its index would fail to strip (#534).
        assert_eq!(paths, [root.join("a.rs"), root.join("b.rs")]);
        assert_eq!(batches, 1, "one burst, one change");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ignore_file_rescans_only_for_active_rules_in_this_project() {
        let proj_a = scratch("ignore-scope-a");
        let proj_b = scratch("ignore-scope-b");
        std::fs::create_dir_all(proj_a.join(".git/info")).unwrap();
        std::fs::create_dir_all(proj_a.join("src")).unwrap();
        std::fs::create_dir_all(proj_a.join("target/debug")).unwrap();
        std::fs::write(proj_a.join(".gitignore"), "/target\n").unwrap();
        std::fs::create_dir_all(proj_b.join(".git")).unwrap();

        let mut sub_a = Sub::new(&proj_a, Scope::Project).unwrap();
        let rescans = |sub: &mut Sub, path: PathBuf| sub.filter(&pending(&[(&path, false)])).rescan;

        assert!(rescans(&mut sub_a, proj_a.join(".gitignore")), "root .gitignore");
        assert!(rescans(&mut sub_a, proj_a.join("src/.gitignore")), "tracked subdir .gitignore");
        assert!(rescans(&mut sub_a, proj_a.join("src/.ignore")), "tracked subdir .ignore");
        assert!(rescans(&mut sub_a, proj_a.join(".git/info/exclude")), "repo info/exclude");

        assert!(
            !rescans(&mut sub_a, proj_b.join(".gitignore")),
            "unrelated project .gitignore must not rescan proj_a"
        );
        assert!(
            !rescans(&mut sub_a, proj_a.join("target/.gitignore")),
            "ignored dir .gitignore must not rescan proj_a"
        );
        assert!(
            !rescans(&mut sub_a, proj_a.join("target/debug/.gitignore")),
            "nested ignored dir .gitignore must not rescan proj_a"
        );
        assert!(
            !rescans(&mut sub_a, proj_a.join(".git/.gitignore")),
            ".git internal .gitignore must not rescan proj_a"
        );

        std::fs::remove_dir_all(&proj_a).unwrap();
        std::fs::remove_dir_all(&proj_b).unwrap();
    }
}
