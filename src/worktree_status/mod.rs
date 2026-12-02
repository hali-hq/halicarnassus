//! Whether each thread's linked worktree is merged into its repository's
//! default branch, for the branch icons in the sidebar and the thread's
//! header (and the phones').
//!
//! Probing ([`probe`]) runs `gix` off the main thread, read-only. What it
//! finds is kept in two tiers, so the common changes cost little:
//!
//! - **Dirty/head**, per worktree ([`probe::HeadState`]): whether files
//!   differ, and the branch's tip. Only a change to the worktree's own files,
//!   index or `HEAD`, a turn ending, or the thread moving, walks the files
//!   again.
//! - **Integration**, by repository, default-branch tip and branch tip:
//!   whether a clean branch's work is in the default branch. When the default
//!   branch moves, clean worktrees work this out again; dirty ones don't need
//!   to, and none walks its files.
//!
//! Each worktree a live (not archived) thread works in is watched
//! ([`crate::watcher`], as a project: ignored files such as a build's output
//! wake nothing). A ref changing anywhere in the repository only makes each
//! worktree re-read three refs and its index's time ([`Need::Refs`]); the
//! rest happens only if the default branch's tip, the branch's or the index
//! moved. Probes wait for a burst to settle, run two at a time (the active
//! thread's first), and a worktree being probed keeps at most one rerun.
//!
//! A status changing is cheap for the rest of the app: no save, no catalog
//! change, the thread's order and time untouched. Plugins showing the
//! thread draw again ([`crate::plugins::threads_restated`]) and connected
//! phones get its summary again ([`crate::remote::threads_restated`]).

pub mod probe;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use gix::ObjectId;
use gpui::{App, AppContext as _, Global};

use crate::{
    app_state::{self, StateChanges},
    thread::Thread,
    watcher::{self, Scope, WatchId},
};
use probe::{Base, HeadState, Provenance};

/// How long changes have to settle before a probe starts (on top of the
/// watcher's own wait for a burst to end).
const SETTLE: Duration = Duration::from_millis(250);
/// Probes running at once.
const MAX_RUNNING: usize = 2;
/// Integration results kept, across every repository.
const MAX_INTEGRATIONS: usize = 1024;

/// How a linked worktree's branch stands against the default branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorktreeStatus {
    /// Clean, and no commits since the branch was made.
    Fresh,
    /// Uncommitted changes, or commits the default branch doesn't have.
    Unmerged,
    /// Clean, had commits, and they're all in the default branch.
    Merged,
}

impl WorktreeStatus {
    /// As plugins see it.
    pub fn to_wit(self) -> crate::plugins::runtime::t::WorktreeStatus {
        use crate::plugins::runtime::t::WorktreeStatus as W;
        match self {
            Self::Fresh => W::Fresh,
            Self::Unmerged => W::Unmerged,
            Self::Merged => W::Merged,
        }
    }

    /// On the wire to phones and other computers.
    pub fn to_proto(self) -> hal_remote_proto::WorktreeStatus {
        use hal_remote_proto::WorktreeStatus as P;
        match self {
            Self::Fresh => P::Fresh,
            Self::Unmerged => P::Unmerged,
            Self::Merged => P::Merged,
        }
    }

    /// From the wire: a state this build doesn't know is unknown.
    pub fn from_proto(status: hal_remote_proto::WorktreeStatus) -> Option<Self> {
        use hal_remote_proto::WorktreeStatus as P;
        match status {
            P::Fresh => Some(Self::Fresh),
            P::Unmerged => Some(Self::Unmerged),
            P::Merged => Some(Self::Merged),
            P::Unknown => None,
        }
    }
}

/// What a probe has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// A ref moved somewhere in the repository: re-read the branch's tip,
    /// the default branch's and the index's time, and only go further if
    /// one of them changed.
    Refs,
    /// Files may have changed: walk them again.
    Files,
}

/// The integration tier, shared with probes: by repository (its common
/// folder), default-branch tip and branch tip. Only what the commits say
/// ([`probe::Integration`]): whether an ancestral branch is fresh or merged
/// depends on the branch, so that's read each time.
type Integrations = Arc<Mutex<HashMap<(PathBuf, ObjectId, ObjectId), Option<probe::Integration>>>>;

/// One worktree a thread works in.
struct Root {
    /// The branch the threads have it on.
    branch: String,
    /// The live threads in it.
    threads: BTreeSet<String>,
    watch: Option<WatchId>,
    /// What threads in it show.
    status: Option<WorktreeStatus>,
    /// The dirty/head tier, as of the last probe.
    head: Option<HeadState>,
    /// The default branch's tip as of the last probe.
    base: Option<ObjectId>,
    /// A probe is due (or due again once the running one ends).
    need: Option<Need>,
    /// A probe is running, started at this generation. Only that probe's
    /// end clears it, so a worktree never has two probes at once.
    busy: Option<u64>,
    /// Bumped when the threads move it to another branch: results of probes
    /// started before don't count.
    generation: u64,
}

/// Where a live thread works, as last seen.
#[derive(Default)]
struct Tracked {
    /// Its linked worktree's top folder and branch.
    key: Option<(PathBuf, String)>,
    running: bool,
}

#[derive(Default)]
struct Statuses {
    roots: HashMap<PathBuf, Root>,
    threads: HashMap<String, Tracked>,
    /// Branches Halicarnassus made for new worktrees, by worktree folder.
    created: HashMap<PathBuf, Provenance>,
    integrations: Integrations,
    running: usize,
    /// A timer will start the due probes.
    armed: bool,
    next_generation: u64,
}

impl Global for Statuses {}

/// The status the thread's worktree shows; `None` outside a linked
/// worktree, or until a probe knows.
pub fn of(thread: &Thread, cx: &App) -> Option<WorktreeStatus> {
    let (root, branch) = key(thread)?;
    let found = cx.try_global::<Statuses>()?.roots.get(&root)?;
    (found.branch == branch).then_some(found.status).flatten()
}

/// The linked worktree a thread works in, and its branch.
fn key(thread: &Thread) -> Option<(PathBuf, String)> {
    let checkout = thread.checkout.as_ref().filter(|c| c.is_linked())?;
    Some((checkout.root.clone(), checkout.branch.clone()?))
}

/// Halicarnassus made the worktree at `root`: its branch, if made for it
/// (`created_at`, the commit it started at), and now it's there to watch.
pub fn worktree_made(root: &Path, created_at: Option<ObjectId>, cx: &mut App) {
    let statuses = cx.default_global::<Statuses>();
    if let Some(created_at) = created_at {
        statuses.created.insert(root.to_owned(), Provenance { created_at });
    }
    if statuses.roots.get(root).is_some_and(|r| r.watch.is_none()) {
        start_watch(root, cx);
    }
    request(root, Need::Files, cx);
}

/// The app state changed: follow threads moving between worktrees, coming,
/// going (archived, deleted) and ending turns.
pub fn state_changed(changes: &StateChanges, cx: &mut App) {
    let state = app_state::get(cx);
    let mut seen = Vec::new();
    {
        let state = state.read(cx);
        let mut look = |thread: &gpui::Entity<Thread>| {
            let t = thread.read(cx);
            seen.push((t.id.clone(), key(t), t.is_running()));
        };
        if changes.list {
            state.all_threads().for_each(&mut look);
        } else {
            for id in changes.threads.keys() {
                if let Some(thread) = state.thread(id, cx) {
                    look(&thread);
                }
            }
        }
    }
    if changes.list {
        let live: std::collections::HashSet<&str> =
            seen.iter().map(|(id, ..)| id.as_str()).collect();
        let gone: Vec<String> = cx
            .try_global::<Statuses>()
            .map(|s| s.threads.keys().filter(|id| !live.contains(id.as_str())).cloned().collect())
            .unwrap_or_default();
        for id in gone {
            leave(&id, cx);
        }
    }
    for (id, key, running) in seen {
        track(id, key, running, cx);
    }
}

/// Thread `id` works at `key` now, running a turn or not.
fn track(id: String, key: Option<(PathBuf, String)>, running: bool, cx: &mut App) {
    // Not in a worktree, and never was: nothing to keep.
    if key.is_none() && cx.try_global::<Statuses>().is_none_or(|s| !s.threads.contains_key(&id)) {
        return;
    }
    let statuses = cx.default_global::<Statuses>();
    let tracked = statuses.threads.entry(id.clone()).or_default();
    let ended = std::mem::replace(&mut tracked.running, running) && !running;
    if tracked.key == key {
        if ended && let Some((root, _)) = key {
            if statuses.roots.get(&root).is_some_and(|r| r.watch.is_none()) {
                start_watch(&root, cx);
            }
            request(&root, Need::Files, cx);
        }
        return;
    }
    let before = std::mem::replace(&mut tracked.key, key.clone());
    if key.is_none() {
        statuses.threads.remove(&id);
    }
    if let Some((root, _)) = before {
        detach(&id, &root, cx);
    }
    if let Some((root, branch)) = key {
        attach(id, &root, branch, cx);
    }
}

/// Thread `id` is gone (archived, deleted).
fn leave(id: &str, cx: &mut App) {
    let Some(tracked) = cx.default_global::<Statuses>().threads.remove(id) else { return };
    if let Some((root, _)) = tracked.key {
        detach(id, &root, cx);
    }
}

fn attach(id: String, root: &Path, branch: String, cx: &mut App) {
    let statuses = cx.default_global::<Statuses>();
    statuses.next_generation += 1;
    let generation = statuses.next_generation;
    match statuses.roots.get_mut(root) {
        Some(found) if found.branch == branch => {
            found.threads.insert(id);
        }
        Some(found) => {
            // Another branch now: what was known is about the old one.
            found.branch = branch;
            found.threads.insert(id);
            found.status = None;
            found.head = None;
            found.base = None;
            found.generation = generation;
            let others: Vec<String> = found.threads.iter().cloned().collect();
            request(root, Need::Files, cx);
            restated(&others, cx);
        }
        None => {
            statuses.roots.insert(
                root.to_owned(),
                Root {
                    branch,
                    threads: BTreeSet::from([id]),
                    watch: None,
                    status: None,
                    head: None,
                    base: None,
                    need: None,
                    busy: None,
                    generation,
                },
            );
            start_watch(root, cx);
            request(root, Need::Files, cx);
        }
    }
}

fn detach(id: &str, root: &Path, cx: &mut App) {
    let statuses = cx.default_global::<Statuses>();
    let Some(found) = statuses.roots.get_mut(root) else { return };
    found.threads.remove(id);
    if !found.threads.is_empty() {
        return;
    }
    let watch = found.watch;
    // A running probe finds no root and drops what it found.
    statuses.roots.remove(root);
    statuses.created.remove(root);
    if let Some(watch) = watch {
        watcher::unwatch(watch, cx);
    }
}

fn start_watch(root: &Path, cx: &mut App) {
    let path = root.to_owned();
    let handler: watcher::Handler = Rc::new(move |change, cx| {
        let need = match change {
            Ok(change) if change.rescan || !change.paths.is_empty() => Need::Files,
            Ok(change) if change.git => Need::Refs,
            Ok(_) => return,
            Err(err) => {
                // Gone (the folder was removed), or it couldn't start:
                // probe once more, which tells a removed worktree.
                log!("[worktree-status] can't watch {}: {err}", path.display());
                if let Some(found) = cx.default_global::<Statuses>().roots.get_mut(&path) {
                    found.watch = None;
                }
                Need::Files
            }
        };
        request(&path, need, cx);
    });
    match watcher::watch(root, Scope::Project, handler, cx) {
        Ok(id) => {
            if let Some(found) = cx.default_global::<Statuses>().roots.get_mut(root) {
                found.watch = Some(id);
            } else {
                watcher::unwatch(id, cx);
            }
        }
        Err(err) => log!("[worktree-status] can't watch {}: {err}", root.display()),
    }
}

/// Probe `root` soon, doing at least `need`.
fn request(root: &Path, need: Need, cx: &mut App) {
    let statuses = cx.default_global::<Statuses>();
    let Some(found) = statuses.roots.get_mut(root) else { return };
    found.need = found.need.max(Some(need));
    arm(cx);
}

/// Start the due probes once changes settle, unless a timer will already.
fn arm(cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<Statuses>().armed, true) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        cx.update(|cx| {
            cx.default_global::<Statuses>().armed = false;
            pump(cx);
        });
    })
    .detach();
}

/// Start due probes, up to [`MAX_RUNNING`] at once: the active thread's
/// worktree first.
fn pump(cx: &mut App) {
    let active = app_state::get(cx)
        .read(cx)
        .active_local()
        .and_then(|t| key(t.read(cx)))
        .map(|(root, _)| root);
    loop {
        let statuses = cx.default_global::<Statuses>();
        if statuses.running >= MAX_RUNNING {
            return;
        }
        let due = |r: &&Root| r.need.is_some() && r.busy.is_none();
        let next = active
            .as_ref()
            .filter(|a| statuses.roots.get(*a).as_ref().is_some_and(due))
            .cloned()
            .or_else(|| statuses.roots.iter().find(|(_, r)| due(r)).map(|(p, _)| p.clone()));
        let Some(root) = next else { return };
        let Some(found) = statuses.roots.get_mut(&root) else { return };
        let job = Job {
            root: root.clone(),
            branch: found.branch.clone(),
            need: found.need.take().unwrap_or(Need::Files),
            head: found.head.clone(),
            provenance: statuses.created.get(&root).copied(),
            integrations: statuses.integrations.clone(),
        };
        let generation = found.generation;
        found.busy = Some(generation);
        statuses.running += 1;
        let task = cx.background_spawn(async move { job.run() });
        cx.spawn(async move |cx| {
            let outcome = task.await;
            cx.update(|cx| finish(&root, generation, outcome, cx));
        })
        .detach();
    }
}

/// A probe of `root` ended.
fn finish(root: &Path, generation: u64, outcome: Outcome, cx: &mut App) {
    let statuses = cx.default_global::<Statuses>();
    statuses.running -= 1;
    let mut changed = None;
    let mut due = false;
    // A probe from before the worktree was dropped and taken up again isn't
    // the one `busy` stands for; one from before it moved to another branch
    // is, but says nothing about the branch now.
    if let Some(found) = statuses.roots.get_mut(root).filter(|r| r.busy == Some(generation)) {
        found.busy = None;
        if found.generation == generation {
            found.head = outcome.head;
            found.base = outcome.base;
            // A newer probe is due: it says what to show.
            if found.need.is_none() && found.status != outcome.status {
                found.status = outcome.status;
                changed = Some(found.threads.iter().cloned().collect::<Vec<_>>());
            }
        }
        due = found.need.is_some();
    }
    if due {
        arm(cx);
    }
    if let Some(threads) = changed {
        restated(&threads, cx);
    }
    pump(cx);
}

/// Tell plugins and phones that `threads` show another status.
fn restated(threads: &[String], cx: &mut App) {
    if threads.is_empty() {
        return;
    }
    crate::plugins::threads_restated(threads, cx);
    crate::remote::threads_restated(threads, cx);
}

/// One probe, as handed to a background thread.
struct Job {
    root: PathBuf,
    branch: String,
    need: Need,
    /// The dirty/head tier from the last probe.
    head: Option<HeadState>,
    provenance: Option<Provenance>,
    integrations: Integrations,
}

/// What a probe found.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    head: Option<HeadState>,
    base: Option<ObjectId>,
    status: Option<WorktreeStatus>,
    /// It walked the worktree's files.
    scanned: bool,
    /// It worked out the integration tier (rather than finding it kept).
    integrated: bool,
}

impl Job {
    fn run(&self) -> Outcome {
        let mut outcome = Outcome::default();
        let Some(repo) = probe::open(&self.root, &self.branch) else { return outcome };
        let base = probe::default_branch(&repo);
        let head = match (&self.head, self.need) {
            (Some(known), Need::Refs) => {
                let unmoved = probe::head_ref(&repo)
                    .is_some_and(|(branch, tip)| branch == known.branch && tip == known.head)
                    && probe::index_stamp(&repo) == known.index;
                if unmoved { Some(known.clone()) } else { self.scan(&repo, &mut outcome) }
            }
            _ => self.scan(&repo, &mut outcome),
        };
        let Some(head) = head else { return outcome };
        outcome.base = base.as_ref().map(|b| b.tip);
        outcome.status = self.classify(&repo, &head, base.as_ref(), &mut outcome);
        outcome.head = Some(head);
        outcome
    }

    fn scan(&self, repo: &gix::Repository, outcome: &mut Outcome) -> Option<HeadState> {
        outcome.scanned = true;
        probe::head_state(repo).filter(|h| h.branch == self.branch)
    }

    fn classify(
        &self,
        repo: &gix::Repository,
        head: &HeadState,
        base: Option<&Base>,
        outcome: &mut Outcome,
    ) -> Option<WorktreeStatus> {
        if head.dirty {
            return Some(WorktreeStatus::Unmerged);
        }
        let base = base?;
        // The default branch itself has nothing to be merged into.
        if base.name == head.branch {
            return None;
        }
        let tip = head.head?;
        let key = (head.common_dir.clone(), base.tip, tip);
        let kept = self.integrations.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied();
        let integration = kept.unwrap_or_else(|| {
            outcome.integrated = true;
            let found = probe::integration(repo, base.tip, tip);
            let mut kept = self.integrations.lock().unwrap_or_else(|e| e.into_inner());
            if kept.len() >= MAX_INTEGRATIONS {
                kept.clear();
            }
            kept.insert(key, found);
            found
        })?;
        match integration {
            probe::Integration::Ancestral => {
                probe::ancestral(repo, base.tip, tip, &head.branch, self.provenance)
            }
            probe::Integration::Diverged(status) => status,
        }
    }
}
