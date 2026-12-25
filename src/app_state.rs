//! The app's data model, independent of any UI: projects, their threads, the
//! active thread, and persistence. Plugins read and change it through the
//! host API (see `plugins::host_api`).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, PathPromptOptions, SharedString,
    Subscription, Task,
};

use crate::{
    agent::PermissionMode,
    git,
    import::{self, ImportOrigin},
    plugins::{notifications, runtime::t},
    store::{self, ArchivedEntry, Index, ProjectEntry, Retry, SaveBatch, SaveError, ThreadWrite},
    thread::{
        ImportedThread, ItemKind, PermissionRules, ResumePoint, Thread, ThreadEvent, ThreadParent,
        ThreadStatus,
    },
};

/// How often idle sessions are looked for.
const IDLE_SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The most threads one sweep auto-archives (see `AppState::auto_archive`).
const AUTO_ARCHIVE_PER_SWEEP: usize = 3;
/// How long after a change it's saved (more changes in the meantime join it).
const SAVE_DEBOUNCE: Duration = Duration::from_millis(750);
/// How long after a failed save it's first tried again; it doubles after
/// each failure in a row, up to `SAVE_RETRY_MAX`.
const SAVE_RETRY: Duration = Duration::from_secs(5);
const SAVE_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// The notification saying saves fail, withdrawn once they work again.
const SAVE_FAILED_KEY: &str = "store.save-failed";

pub struct Project {
    pub path: PathBuf,
    pub name: SharedString,
    /// New threads go first; [`AppState::move_thread`] reorders them. The
    /// sidebar lists them by activity, after the `pinned` ones.
    pub threads: Vec<Entity<Thread>>,
    /// The ids of the threads pinned to the top of its list, in the user's
    /// order (see [`AppState::pin_thread`]). The rest list by activity.
    pub pinned: Vec<String>,
    /// Its threads whose files this build couldn't read (a newer build's,
    /// say). Not shown, but kept in the index, in their places.
    pub unreadable: Vec<Unreadable>,
    /// The icon the user picked: a copy in the app's storage, saved.
    pub picked_icon: Option<PathBuf>,
    /// A logo found in its folder ([`crate::project_icon::detect`]).
    pub found_icon: Option<PathBuf>,
    /// Whether its folder is in a git repository with a main checkout.
    /// `None` until the background probe runs.
    pub is_git: Option<bool>,
    /// Whether its folder was probed (icon and git checkout, once per launch).
    probed: bool,
}

/// What the group of conversations with no project is called.
pub const PROJECTLESS_NAME: &str = "No project";

/// Where a thread is listed: in a project (its index in
/// [`AppState::projects`]), or among the conversations with no project
/// ([`AppState::projectless`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Project(usize),
    Projectless,
}

impl Project {
    /// The "No project" group: a list, not a folder. Its `path` is empty
    /// and never stands for one.
    fn projectless(threads: Vec<Entity<Thread>>, unreadable: Vec<Unreadable>) -> Self {
        Project {
            name: PROJECTLESS_NAME.into(),
            path: PathBuf::new(),
            threads,
            pinned: Vec::new(),
            unreadable,
            picked_icon: None,
            found_icon: None,
            is_git: Some(false),
            probed: true,
        }
    }

    fn new(path: PathBuf, threads: Vec<Entity<Thread>>, unreadable: Vec<Unreadable>) -> Self {
        Project {
            name: display_project_name(&path),
            path,
            threads,
            pinned: Vec::new(),
            unreadable,
            picked_icon: None,
            found_icon: None,
            is_git: None,
            probed: false,
        }
    }

    /// The image to draw for it: the one picked, else the one found.
    pub fn icon(&self) -> Option<&Path> {
        self.picked_icon.as_deref().or(self.found_icon.as_deref())
    }
}

/// A thread whose file couldn't be read, kept in its project's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub id: String,
    /// The id after it in the list, to keep its place. `None`: it was last.
    pub before: Option<String>,
}

/// Put an archived thread's failed write back in `writes`, unless a newer
/// copy is there: one archived since (no `seq` yet) or one that failed in a
/// later batch.
fn requeue_archived(writes: &mut Vec<ThreadWrite>, failed: ThreadWrite) {
    match writes.iter_mut().find(|w| w.id == failed.id) {
        None => writes.push(failed),
        Some(queued) => {
            if queued.seq.is_some_and(|queued| failed.seq.is_some_and(|seq| seq > queued)) {
                *queued = failed;
            }
        }
    }
}

/// The newest of thread `id`'s copies `queued` or `in_flight` (see
/// [`AppState::archived_copy`]): the one latest in the order of writes, and
/// a queued one without a place yet is newer than any.
fn newest_copy<'a>(
    id: &str,
    queued: &'a [ThreadWrite],
    in_flight: &'a [(u64, ThreadWrite)],
) -> Option<&'a ThreadWrite> {
    queued
        .iter()
        .chain(in_flight.iter().map(|(_, write)| write))
        .filter(|w| w.id == id)
        .max_by_key(|w| w.seq.unwrap_or(u64::MAX))
}

/// The unreadable threads among a project's `kept` ones (id, whether it's
/// unreadable), in order, each before the next one kept.
fn unreadable_among(kept: &[(&str, bool)]) -> Vec<Unreadable> {
    kept.iter()
        .enumerate()
        .filter(|(_, (_, unreadable))| *unreadable)
        .map(|(ix, (id, _))| Unreadable {
            id: (*id).to_owned(),
            before: kept.get(ix + 1).map(|(next, _)| (*next).to_owned()),
        })
        .collect()
}

/// Put the `unreadable` threads back among a project's `ids`, each before
/// the thread it was before (if that's still there; otherwise last).
fn place_unreadable(ids: &mut Vec<String>, unreadable: &[Unreadable]) {
    // Where the ones placed last go: after the others, before the ones
    // placed last already (placing goes last first).
    let mut tail = ids.len();
    // Last first, so one before another unreadable one finds it in place.
    for thread in unreadable.iter().rev() {
        let found =
            thread.before.as_ref().and_then(|before| ids.iter().position(|id| id == before));
        match found {
            Some(at) => {
                ids.insert(at, thread.id.clone());
                if at < tail {
                    tail += 1;
                }
            }
            None => ids.insert(tail, thread.id.clone()),
        }
    }
}

/// Coarse notifications for plugins (`on-host-event`).
#[derive(Clone, Debug)]
pub enum AppEvent {
    ActiveThreadChanged(Option<String>),
    TurnStarted(String),
    TurnFinished(String),
    ThreadCreated(String),
    ThreadDeleted(String),
    /// A permission prompt or question appeared (`pending`) or settled.
    ThreadInput(InputChange),
    /// Running/idle, needs-input, unseen, or background state changed.
    StatusChanged {
        thread: String,
        status: ThreadStatus,
        needs_input: bool,
        /// True only on the transition into background mode (`false -> true`).
        entered_background: bool,
    },
    /// Items were added or changed: (thread, item count). Plugins get these
    /// coalesced (`plugins::init`).
    ItemsChanged(String, u64),
}

/// See [`AppEvent::ThreadInput`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputChange {
    pub thread: String,
    pub tool_id: String,
    pub item: u64,
    pub question: bool,
    pub pending: bool,
}

/// A permission prompt or question waiting on a thread: (tool id, item id,
/// is a question).
type Pending = (String, u64, bool);

impl EventEmitter<AppEvent> for AppState {}

/// How a thread is set up before its first message (`start_thread_with`).
/// A thread parent supplies omitted model and effort choices.
#[derive(Debug, Default)]
pub struct NewThread {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<PermissionMode>,
    pub title: Option<String>,
    pub instructions: Option<String>,
    /// Extra environment for its processes ([`Thread::env`]).
    pub env: BTreeMap<String, String>,
    pub rules: PermissionRules,
    pub parent: Option<ThreadParent>,
    /// The thread it works for ([`Thread::reports_to`]).
    pub reports_to: Option<String>,
    /// Start in background mode (mutes finished/error alerts and unseen badges).
    pub background: bool,
}

/// Per-thread item revisions, so plugin list rows can be cached by key.
#[derive(Default)]
struct Revs {
    revs: Vec<u64>,
    status: Option<ThreadStatus>,
    /// Prompts waiting, as last told to plugins.
    pending: Vec<Pending>,
    /// [`Thread::finished_unseen`], as last told to plugins.
    unseen: bool,
    /// [`Thread::background`], as last told to plugins.
    background: bool,
    /// [`Thread::has_unconfirmed`] or an open secret request, as last told
    /// to plugins: either waits on the user too.
    unconfirmed: bool,
}

#[expect(clippy::struct_excessive_bools, reason = "independent runtime flags on AppState")]
pub struct AppState {
    pub projects: Vec<Project>,
    /// Conversations with no project, each working in a folder the app made
    /// for it (`crate::scratch`): the sidebar's "No project" group. Not one
    /// of `projects`: it's no folder, so nothing that takes a project's
    /// folder (paired devices, terminals, settings) ever sees it.
    pub projectless: Project,
    /// Scratch folders whose last thread was deleted for good, to remove
    /// once that's saved ([`AppState::reclaim_scratch`]). Saved, so a
    /// removal cut short is tried again at the next launch.
    scratch_reclaim: Vec<String>,
    /// Those of `scratch_reclaim` a save has written, with the deletions
    /// that made them due: they may go now.
    reclaim_due: HashSet<String>,
    /// The `scratch_reclaim` each batch being written has, by its `seq`.
    reclaim_batches: Vec<(u64, Vec<String>)>,
    /// The scratch folders being removed now.
    reclaiming: HashSet<String>,
    /// A new conversation with no project is waiting for its folder: asking
    /// for another meanwhile gets that one, not a second.
    projectless_pending: bool,
    /// The scratch folders of threads whose files couldn't be read (thread
    /// id → scratch id), as the index recorded them: still theirs.
    unreadable_scratch: BTreeMap<String, String>,
    /// The last local thread the user was in: what new threads start from,
    /// and what's restored after a restart.
    pub active: Option<Entity<Thread>>,
    /// The thread on another computer the user is in now, if they're in one
    /// (`remote:<server>:<id>`): what [`AppState::active_id`] says then, so
    /// whatever follows the active thread (the composer, the layout) never
    /// points at the last local one instead. Memory only, never saved.
    remote_active: Option<String>,
    /// Archived threads, most recently archived first (see [`ArchivedEntry`]).
    pub archived: Vec<ArchivedEntry>,
    /// The [`ArchivedEntry::archive_gen`] the next archiving gets.
    next_archive_gen: u64,
    /// Goes up whenever `archived` or where it's listed changes ([`AppState::archive_rev`]).
    archive_rev: u64,
    /// Thread files to remove on the next save.
    deleted: Vec<String>,
    /// Threads archived since the last save, written out with it: they're no
    /// longer in a project, so the save wouldn't see them otherwise.
    archived_writes: Vec<ThreadWrite>,
    /// Copies of the `archived_writes` a batch is writing now, with the
    /// batch's `seq` (each copy's own place set), until it's done: until
    /// then they may be the only copy (see [`AppState::archived_copy`]).
    archiving: Vec<(u64, ThreadWrite)>,
    saving: bool,
    in_flight_writes: Vec<String>,
    in_flight_deletes: Vec<String>,
    save_again: bool,
    save_task: Option<Task<()>>,
    /// Live threads a save couldn't write, until `retry_task` puts them back
    /// in line (see [`AppState::save_failed`]). Archived ones go straight
    /// back to `archived_writes`.
    unsaved: Vec<String>,
    /// Puts `unsaved` back in line at `retry_at`.
    retry_task: Option<Task<()>>,
    retry_at: Option<Instant>,
    /// Paces those retries while saves keep failing.
    save_retry: Retry,
    /// Whether anything persisted in [`Index`] has changed since the last
    /// collected index save (or needs saving after startup repair/migration).
    index_dirty: bool,
    /// Live thread ids included in the last persisted [`Index`], so a thread
    /// transitioning out of (or into) `is_disposable_empty` automatically marks
    /// `index_dirty`.
    indexed_threads: HashSet<String>,
    /// Permission mode new threads start in: the last one the user picked
    /// (never Plan), defaulting to Auto.
    last_mode: PermissionMode,
    revs: HashMap<String, Revs>,
    next_rev: u64,
    /// What changed since observers last took it ([`AppState::take_changes`]).
    changes: StateChanges,
    _subscriptions: Vec<Subscription>,
    /// Threads auto-archive failed to archive, left alone this session (so it
    /// doesn't retry and log every minute).
    auto_archive_spared: HashSet<String>,
    /// Ends idle sessions and archives inactive background threads (see
    /// [`AppState::end_idle_sessions`], [`AppState::auto_archive`]).
    _idle_sweep: Task<()>,
}

/// What changed in the app state since its observers last looked
/// ([`AppState::take_changes`]).
#[derive(Debug, Default)]
pub struct StateChanges {
    /// Something other than one thread: the list, the active thread, an
    /// archive.
    pub list: bool,
    /// Threads that changed, and whether their items did.
    pub threads: BTreeMap<String, bool>,
}

/// The app state, reachable from anywhere (plugins' host calls in particular).
pub struct AppStateHandle(pub Entity<AppState>);

impl Global for AppStateHandle {}

pub fn get(cx: &App) -> Entity<AppState> {
    cx.global::<AppStateHandle>().0.clone()
}

/// Notify threads waiting on provider readiness after plugins or providers change.
pub fn providers_changed(cx: &mut App) {
    let Some(state) = cx.try_global::<AppStateHandle>().map(|h| h.0.clone()) else {
        return;
    };
    let waiting: Vec<Entity<Thread>> = state
        .read(cx)
        .all_threads()
        .filter(|t| t.read(cx).has_provider_pending())
        .cloned()
        .collect();
    for thread in waiting {
        thread.update(cx, |t, cx| t.check_provider_ready(cx));
    }
}

impl AppState {
    /// Restore saved projects/threads. `explicit_project` (from the command
    /// line) gets a fresh thread; otherwise we return to the last active thread,
    /// else a new one in the first project, else there's none.
    pub fn new(explicit_project: Option<PathBuf>, index: Index, cx: &mut Context<Self>) -> Self {
        // A thread on another computer the user was in before a restart in
        // place, unless a project was asked for.
        let remote = explicit_project.is_none().then(crate::handoff::take_remote_active).flatten();
        Self::new_with(explicit_project, index, remote, cx)
    }

    /// [`AppState::new`], with the remote thread the user was in before a
    /// restart in place (`remote`): still the one they're in.
    fn new_with(
        explicit_project: Option<PathBuf>,
        mut index: Index,
        remote: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = AppState {
            projects: Vec::new(),
            projectless: Project::projectless(Vec::new(), Vec::new()),
            scratch_reclaim: Vec::new(),
            reclaim_due: HashSet::new(),
            reclaim_batches: Vec::new(),
            reclaiming: HashSet::new(),
            projectless_pending: false,
            unreadable_scratch: BTreeMap::new(),
            active: None,
            remote_active: None,
            archived: Vec::new(),
            next_archive_gen: 1,
            archive_rev: 0,
            deleted: Vec::new(),
            archived_writes: Vec::new(),
            archiving: Vec::new(),
            saving: false,
            in_flight_writes: Vec::new(),
            in_flight_deletes: Vec::new(),
            save_again: false,
            save_task: None,
            unsaved: Vec::new(),
            retry_task: None,
            retry_at: None,
            save_retry: Retry::new(SAVE_RETRY, SAVE_RETRY_MAX),
            index_dirty: false,
            indexed_threads: HashSet::new(),
            last_mode: PermissionMode::Auto,
            revs: HashMap::new(),
            next_rev: 1,
            changes: StateChanges::default(),
            _subscriptions: Vec::new(),
            auto_archive_spared: HashSet::new(),
            _idle_sweep: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(IDLE_SWEEP_EVERY).await;
                    let swept = this.update(cx, |this, cx| {
                        this.end_idle_sessions(cx);
                        this.auto_archive(cx);
                    });
                    if swept.is_err() {
                        break;
                    }
                }
            }),
        };
        let quit = cx.on_app_quit(|this, cx| {
            // Flush synchronously; the app is about to exit.
            if let Err(err) = this.collect_save(true, &[], cx).write() {
                log!("[store] save on quit failed: {err}");
            }
            // Nothing drops the threads on the way out, so end their `claude`
            // processes here, or they'd carry on without the app.
            crate::live::stop_all(std::time::Duration::from_millis(500));
            async {}
        });
        this._subscriptions.push(quit);

        if let Some(mode) = index.last_mode.filter(|m| *m != PermissionMode::Plan) {
            this.last_mode = mode;
        }
        this.restore(&index, cx);
        this.probe_projects(cx);
        this.archived = std::mem::take(&mut index.archived);
        this.restore_scratch(&index, cx);
        let (next, numbered) = number_archived(&mut this.archived, index.next_archive_gen);
        this.next_archive_gen = next;
        if numbered {
            // Kept, so they keep these generations after a restart.
            this.index_dirty = true;
            this.schedule_save(cx);
        }
        crate::handoff::discard_unclaimed();

        let restored = index.active_thread.as_deref().and_then(|id| this.thread(id, cx));
        match (explicit_project, restored) {
            (Some(path), _) => this.add_project_now(path, cx),
            // The last local thread stays the local one under a remote one.
            (None, Some(thread)) => this.activate(thread, cx),
            // In a remote thread: no new local one to go to instead.
            (None, None) if remote.is_some() => {}
            (None, None) => this.open_somewhere(cx),
        }
        // Still the one they're in (its computer reconnects soon). After
        // activating, which leaves a remote thread.
        if let Some(id) = remote {
            this.remote_active = Some(id);
        }
        this
    }

    /// At launch, with no thread to go back to: a new thread in the first
    /// project, else a chat with no project (one already there reused),
    /// never the home folder. Once, here, never from a view.
    fn open_somewhere(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.projects.first().map(|p| p.path.clone()) {
            self.add_project_now(path, cx);
        } else if let Some(first) = self.projectless.threads.first().cloned() {
            self.activate(first, cx);
        } else {
            self.new_projectless_thread(&[], cx);
        }
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            blocking_io_on_foreground,
            reason = "startup: checks once which saved project folders still exist"
        )
    )]
    fn restore(&mut self, index: &Index, cx: &mut Context<Self>) {
        // Projects made for a worktree folder that's gone since (by mistake:
        // a worktree belongs to its repository's project), to fold into that.
        let mut folded = Vec::new();
        // Projects in the scratch root (an index edited, or from before the
        // check): never projects, so their threads have no project.
        let mut stray = Vec::new();
        let mut kept_entries: Vec<(&ProjectEntry, Option<PathBuf>)> = Vec::new();
        for entry in &index.projects {
            if crate::scratch::is_inside(&entry.path) {
                log!("[store] {} isn't a project: its threads have none", entry.path.display());
                stray.push(entry);
                self.index_dirty = true;
                continue;
            }
            let fold_into = if entry.path.is_dir() {
                None
            } else {
                match gone_worktree_main(&entry.path) {
                    Some(main) => {
                        self.index_dirty = true;
                        Some(main)
                    }
                    None => {
                        self.index_dirty = true;
                        continue;
                    }
                }
            };
            kept_entries.push((entry, fold_into));
        }
        // Batch all live thread headers in one SQLite query on one connection
        // and cache `git::checkout` by directory across threads sharing a folder.
        let all_ids: Vec<&str> = kept_entries
            .iter()
            .flat_map(|(entry, _)| entry.threads.iter().map(String::as_str))
            .chain(index.projectless.threads.iter().map(String::as_str))
            .chain(stray.iter().flat_map(|p| p.threads.iter().map(String::as_str)))
            .collect();
        let mut headers = store::database::load_headers(&all_ids);
        let mut checkouts: HashMap<PathBuf, Option<crate::git::Checkout>> = HashMap::new();
        let mut lookup_checkout = |dir: &Path| -> Option<crate::git::Checkout> {
            if let Some(cached) = checkouts.get(dir) {
                return cached.clone();
            }
            let found = crate::git::checkout(dir);
            checkouts.insert(dir.to_path_buf(), found.clone());
            found
        };
        for (entry, fold_into) in kept_entries {
            let mut threads = Vec::new();
            // The ids kept (no file: dropped), and whether each is unreadable.
            let mut kept: Vec<(&str, bool)> = Vec::new();
            for id in &entry.threads {
                let thread = match Self::restore_batched_thread(
                    id,
                    &mut headers,
                    &mut lookup_checkout,
                    cx,
                ) {
                    Ok(Some(thread)) => thread,
                    Ok(None) => {
                        self.index_dirty = true;
                        continue;
                    }
                    Err(err) => {
                        log!("[store] couldn't restore thread {id}: {err:#}");
                        kept.push((id, true));
                        continue;
                    }
                };
                kept.push((id, false));
                self.indexed_threads.insert(id.clone());
                self.register_thread(&thread, cx);
                threads.push(thread);
            }
            let unreadable = unreadable_among(&kept);
            match fold_into {
                Some(main) => folded.push((main, threads, unreadable, entry.pinned.clone())),
                None => self.projects.push(Project {
                    picked_icon: entry.icon.clone(),
                    pinned: entry.pinned.clone(),
                    ..Project::new(entry.path.clone(), threads, unreadable)
                }),
            }
        }
        for (main, threads, unreadable, pinned) in folded {
            match self.projects.iter_mut().find(|p| same_path(&p.path, &main)) {
                Some(project) => {
                    project.threads.extend(threads);
                    project.unreadable.extend(unreadable);
                    project.pinned.extend(pinned);
                }
                None => self
                    .projects
                    .push(Project { pinned, ..Project::new(main, threads, unreadable) }),
            }
        }
        // The group comes back even if the scratch root is gone: its
        // folders are made again from their ids (`restore_scratch`).
        let mut threads = Vec::new();
        let mut kept: Vec<(&str, bool)> = Vec::new();
        let ids = index.projectless.threads.iter().chain(stray.iter().flat_map(|p| &p.threads));
        for id in ids {
            let thread =
                match Self::restore_batched_thread(id, &mut headers, &mut lookup_checkout, cx) {
                    Ok(Some(thread)) => thread,
                    Ok(None) => {
                        self.index_dirty = true;
                        continue;
                    }
                    Err(err) => {
                        log!("[store] couldn't restore thread {id}: {err:#}");
                        kept.push((id, true));
                        continue;
                    }
                };
            kept.push((id, false));
            self.indexed_threads.insert(id.clone());
            thread.update(cx, |t, _| {
                // One with no scratch id (it shouldn't happen) gets one of
                // its own rather than working wherever it was recorded.
                if t.scratch.is_none() {
                    t.scratch = Some(crate::scratch::new_id());
                }
                t.rebase_scratch();
            });
            self.register_thread(&thread, cx);
            threads.push(thread);
        }
        self.projectless = Project {
            pinned: index
                .projectless
                .pinned
                .iter()
                .chain(stray.iter().flat_map(|p| &p.pinned))
                .cloned()
                .collect(),
            ..Project::projectless(threads, unreadable_among(&kept))
        };
        if !index.manual_order {
            for project in &mut self.projects {
                project.threads.sort_by_key(|t| std::cmp::Reverse(t.read(cx).updated_at));
            }
            self.index_dirty = true;
        }
    }

    /// After a restore: what the index says about scratch folders. Those of
    /// threads that couldn't be read stay theirs; removals cut short are
    /// tried again; folders of untouched threads that weren't kept go if
    /// they're empty; and the folders of the "No project" threads are made
    /// again where they're gone (off the main thread). Nothing here is
    /// inferred from what's in the scratch root.
    fn restore_scratch(&mut self, index: &Index, cx: &mut Context<Self>) {
        let unreadable: HashSet<&str> = self
            .projects
            .iter()
            .chain(std::iter::once(&self.projectless))
            .flat_map(|p| p.unreadable.iter().map(|u| u.id.as_str()))
            .collect();
        self.unreadable_scratch = index
            .scratch_holders
            .iter()
            .filter(|(thread, scratch)| {
                unreadable.contains(thread.as_str()) && crate::scratch::valid_id(scratch)
            })
            .map(|(thread, scratch)| (thread.clone(), scratch.clone()))
            .collect();
        self.scratch_reclaim = index
            .scratch_reclaim
            .iter()
            .filter(|id| crate::scratch::valid_id(id))
            .cloned()
            .collect();
        // Saved, with the deletions that made them due.
        self.reclaim_due = self.scratch_reclaim.iter().cloned().collect();
        let unused: Vec<String> = index
            .scratch_unused
            .iter()
            .filter(|id| crate::scratch::valid_id(id) && !self.holds_scratch(id, cx))
            .cloned()
            .collect();
        if !unused.is_empty() {
            cx.background_spawn(async move {
                for id in unused {
                    if let Err(err) = crate::scratch::remove(&id, crate::scratch::Removal::IfEmpty)
                    {
                        log!("[scratch] couldn't remove the unused folder {id}: {err}");
                    }
                }
            })
            .detach();
        }
        let threads: Vec<Entity<Thread>> = self.projectless.threads.clone();
        Self::make_scratch_folders(threads, cx);
        self.reclaim_scratch(cx);
    }

    /// Make the scratch folders `threads` work in, off the main thread,
    /// and mark them ready where that worked. One that couldn't be made is
    /// tried again when a message is sent (`Thread::prepare_scratch`).
    fn make_scratch_folders(threads: Vec<Entity<Thread>>, cx: &mut Context<Self>) {
        let wanted: Vec<(Entity<Thread>, (String, PathBuf))> = threads
            .into_iter()
            .filter_map(|t| {
                let r = t.read(cx);
                let id = r.scratch.clone().filter(|_| r.scratch_folder().is_some())?;
                let cwd = r.cwd.clone();
                Some((t, (id, cwd)))
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let asked: Vec<(String, PathBuf)> = wanted.iter().map(|(_, at)| at.clone()).collect();
        cx.spawn(async move |_, cx| {
            let made = cx
                .background_spawn(async move {
                    asked
                        .iter()
                        .map(|(id, cwd)| {
                            crate::scratch::ensure_cwd(id, cwd)
                                .map_err(|err| {
                                    log!("[scratch] couldn't make the folder {id}: {err}")
                                })
                                .ok()
                        })
                        .collect::<Vec<Option<PathBuf>>>()
                })
                .await;
            cx.update(|cx| {
                for ((thread, (_, asked)), made) in wanted.into_iter().zip(made) {
                    if let Some(cwd) = made {
                        thread.update(cx, |t, _| {
                            // Moved meanwhile: it works where it went.
                            if t.cwd == asked {
                                t.scratch_found(cwd);
                            }
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn restore_thread(id: &str, cx: &mut Context<Self>) -> anyhow::Result<Option<Entity<Thread>>> {
        let reader = store::database::ThreadReader::new(id)?;
        let Some(mut thread) = Thread::restore(reader, crate::handoff::has_thread(id))? else {
            return Ok(None);
        };
        // Claim a process only after its transcript has loaded. Otherwise
        // discard_unclaimed still needs to clean it up.
        Ok(Some(cx.new(|cx| {
            if let Some(handoff) = crate::handoff::take_thread(id) {
                thread.adopt(handoff, cx);
            }
            thread
        })))
    }

    fn restore_batched_thread(
        id: &str,
        headers: &mut anyhow::Result<
            HashMap<String, anyhow::Result<(store::ThreadSnapshot, usize)>>,
        >,
        lookup_checkout: &mut impl FnMut(&Path) -> Option<crate::git::Checkout>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Option<Entity<Thread>>> {
        let Ok(map) = headers else {
            return Self::restore_thread(id, cx);
        };
        let Some(entry) = map.remove(id) else {
            return Ok(None);
        };
        let header = entry?;
        Self::restore_thread_with_header(id, header, lookup_checkout, cx).map(Some)
    }

    fn restore_thread_with_header(
        id: &str,
        header: (store::ThreadSnapshot, usize),
        lookup_checkout: &mut impl FnMut(&Path) -> Option<crate::git::Checkout>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<Thread>> {
        let reader = store::database::ThreadReader::new(id)?;
        let mut thread = Thread::restore_with_header(
            reader,
            header,
            crate::handoff::has_thread(id),
            lookup_checkout,
        )?;
        Ok(cx.new(|cx| {
            if let Some(handoff) = crate::handoff::take_thread(id) {
                thread.adopt(handoff, cx);
            }
            thread
        }))
    }

    // ---- Queries -------------------------------------------------------------

    pub fn all_threads(&self) -> impl Iterator<Item = &Entity<Thread>> {
        self.groups().flat_map(|p| p.threads.iter())
    }

    /// The projects, then the "No project" group.
    pub fn groups(&self) -> impl Iterator<Item = &Project> {
        self.projects.iter().chain(std::iter::once(&self.projectless))
    }

    /// [`Self::groups`], each with which group it is.
    fn groups_by_kind(&self) -> impl Iterator<Item = (Group, &Project)> {
        let projects = self.projects.iter().enumerate().map(|(ix, p)| (Group::Project(ix), p));
        projects.chain(std::iter::once((Group::Projectless, &self.projectless)))
    }

    fn groups_mut(&mut self) -> impl Iterator<Item = &mut Project> {
        self.projects.iter_mut().chain(std::iter::once(&mut self.projectless))
    }

    fn group(&self, group: Group) -> &Project {
        match group {
            Group::Project(ix) => &self.projects[ix],
            Group::Projectless => &self.projectless,
        }
    }

    fn group_mut(&mut self, group: Group) -> &mut Project {
        match group {
            Group::Project(ix) => &mut self.projects[ix],
            Group::Projectless => &mut self.projectless,
        }
    }

    /// Where a live thread is listed.
    fn group_of(&self, thread: &Entity<Thread>) -> Option<Group> {
        if self.projectless.threads.contains(thread) {
            return Some(Group::Projectless);
        }
        self.projects.iter().position(|p| p.threads.contains(thread)).map(Group::Project)
    }

    pub fn thread(&self, id: &str, cx: &App) -> Option<Entity<Thread>> {
        self.all_threads().find(|t| t.read(cx).id == id).cloned()
    }

    /// The thread the user is in: a remote one ([`AppState::select_remote`]),
    /// else the last local one.
    pub fn active_id(&self, cx: &App) -> Option<String> {
        self.remote_active.clone().or_else(|| self.active_local_id(cx))
    }

    /// The last local thread the user was in, even while they're in a
    /// remote one.
    pub fn active_local_id(&self, cx: &App) -> Option<String> {
        self.active.as_ref().map(|t| t.read(cx).id.clone())
    }

    /// The local thread the user is in now: none while they're in a remote
    /// one.
    pub fn active_local(&self) -> Option<&Entity<Thread>> {
        self.active.as_ref().filter(|_| self.remote_active.is_none())
    }

    /// The remote thread the user is in, if they're in one.
    pub fn remote_active(&self) -> Option<&str> {
        self.remote_active.as_deref()
    }

    /// Put `thread` in the project of its folder, as a restore would, without
    /// saving anything.
    #[cfg(test)]
    pub fn insert_for_test(&mut self, thread: Entity<Thread>, cx: &App) {
        let path = thread.read(cx).cwd.clone();
        match self.projects.iter_mut().find(|p| p.path == path) {
            Some(project) => project.threads.push(thread),
            None => self.projects.push(Project::new(path, vec![thread], Vec::new())),
        }
    }

    /// Revision of each item in a thread (bumped whenever an item changes).
    pub fn item_revs(&self, thread_id: &str) -> &[u64] {
        self.revs.get(thread_id).map_or(&[], |r| &r.revs)
    }

    // ---- Changes ---------------------------------------------------------------

    /// Wire a thread in: track item revisions and turn transitions, save soon
    /// after anything happens.
    fn register_thread(&mut self, thread: &Entity<Thread>, cx: &mut Context<Self>) {
        self._subscriptions.push(cx.subscribe(thread, |this, thread, event: &ThreadEvent, cx| {
            // Plan is a one-off step, not a default to start threads in.
            if let ThreadEvent::ModeChosen(mode) = event
                && *mode != PermissionMode::Plan
                && this.last_mode != *mode
            {
                this.last_mode = *mode;
                this.index_dirty = true;
            }
            this.changes.threads.entry(thread.read(cx).id.clone()).or_default();
            this.schedule_save(cx);
            cx.notify();
        }));
        self._subscriptions.push(cx.observe(thread, |this, thread, cx| {
            let items = this.sync_revs(&thread, cx);
            let id = thread.read(cx).id.clone();
            *this.changes.threads.entry(id).or_default() |= items;
            this.schedule_save(cx);
            cx.notify();
        }));
        self.sync_revs(thread, cx);
    }

    /// Whether the thread's items changed.
    fn sync_revs(&mut self, thread: &Entity<Thread>, cx: &mut Context<Self>) -> bool {
        let tracked = |id: &str| self.revs.get(id).is_some_and(|r| r.status.is_some());
        let (id, dirty, len, status, pending, unseen, background, tokens, unconfirmed) = thread
            .update(cx, |t, _| {
                let dirty = t.take_dirty();
                let tokens = t.take_tokens_changed();
                // Only a change can add or settle a prompt, but a thread seen for
                // the first time may already be waiting (handed over by a
                // restart in place mid-prompt).
                let pending = (dirty.is_some() || !tracked(&t.id)).then(|| pending_prompts(t));
                let unseen = t.finished_unseen();
                (
                    t.id.clone(),
                    dirty,
                    t.item_count(),
                    t.status.clone(),
                    pending,
                    unseen,
                    t.background(),
                    tokens,
                    t.has_unconfirmed() || t.secret_requests > 0,
                )
            });
        let entry = self.revs.entry(id.clone()).or_default();
        let first_sync = entry.status.is_none();
        // Everything from the first touched item on gets a fresh revision.
        let from = dirty.unwrap_or(entry.revs.len()).min(entry.revs.len());
        let items_changed = from < len || entry.revs.len() != len;
        if items_changed {
            let rev = self.next_rev;
            self.next_rev += 1;
            entry.revs.truncate(from.min(len));
            entry.revs.resize(len, rev);
        }
        // Token usage comes with the items (`token-usage`), but no item
        // changed: plugins hear of it, the transcript redraws nothing.
        let items_changed = items_changed || tokens;

        let mut events = Vec::new();
        // A message that may have been delivered, or a secret asked for, waits
        // on the user too.
        let had_input = !entry.pending.is_empty() || entry.unconfirmed;
        entry.unconfirmed = unconfirmed;
        if let Some(pending) = pending
            && pending != entry.pending
        {
            if !first_sync {
                let change = |(tool_id, item, question): &Pending, pending: bool| {
                    AppEvent::ThreadInput(InputChange {
                        thread: id.clone(),
                        tool_id: tool_id.clone(),
                        item: *item,
                        question: *question,
                        pending,
                    })
                };
                events.extend(
                    entry.pending.iter().filter(|p| !pending.contains(p)).map(|p| change(p, false)),
                );
                events.extend(
                    pending.iter().filter(|p| !entry.pending.contains(p)).map(|p| change(p, true)),
                );
            }
            entry.pending = pending;
        }
        let needs_input = !entry.pending.is_empty() || unconfirmed;

        let previous = entry.status.replace(status.clone());
        let had_unseen = std::mem::replace(&mut entry.unseen, unseen);
        let had_background = std::mem::replace(&mut entry.background, background);
        match (&previous, &status) {
            (Some(ThreadStatus::Idle), ThreadStatus::Running) => {
                events.push(AppEvent::TurnStarted(id.clone()));
                // Working again: what it finished before is behind it.
                // (Its own notify comes back here and tells plugins.)
                if unseen {
                    thread.update(cx, |t, cx| t.set_finished_unseen(false, cx));
                }
            }
            (Some(ThreadStatus::Running), ThreadStatus::Idle) => {
                events.push(AppEvent::TurnFinished(id.clone()))
            }
            _ => {}
        }
        if !first_sync
            && (previous.as_ref() != Some(&status)
                || had_input != needs_input
                || had_unseen != unseen
                || had_background != background)
        {
            events.push(AppEvent::StatusChanged {
                thread: id.clone(),
                status,
                needs_input,
                entered_background: !had_background && background,
            });
        }
        if items_changed && !first_sync {
            events.push(AppEvent::ItemsChanged(id, len as u64));
        }
        for event in events {
            cx.emit(event);
        }
        items_changed
    }

    /// Something other than one thread changed (the list, the active
    /// thread, an archive): tell observers.
    fn list_changed(&mut self, cx: &mut Context<Self>) {
        self.changes.list = true;
        self.probe_projects(cx);
        cx.notify();
    }

    /// Probe newly added projects off the main thread for a folder logo and
    /// whether they sit in a git repository with a main checkout; the list
    /// changes if either turns up new information.
    fn probe_projects(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .projects
            .iter_mut()
            .filter(|p| !p.probed)
            .map(|p| {
                p.probed = true;
                p.path.clone()
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let probed: Vec<(PathBuf, Option<PathBuf>, bool)> = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|p| {
                            let icon = crate::project_icon::detect(&p);
                            let is_git = crate::git::checkout(&p).and_then(|c| c.main).is_some();
                            (p, icon, is_git)
                        })
                        .collect()
                })
                .await;
            this.update(cx, |this, cx| {
                let mut changed = false;
                for (path, icon, is_git) in probed {
                    if let Some(project) = this.projects.iter_mut().find(|p| p.path == path) {
                        if let Some(icon) = icon
                            && project.found_icon.as_ref() != Some(&icon)
                        {
                            project.found_icon = Some(icon);
                            changed = true;
                        }
                        if project.is_git != Some(is_git) {
                            project.is_git = Some(is_git);
                            changed = true;
                        }
                    }
                }
                if changed {
                    this.list_changed(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Give the project at `path` the image at `source` as its icon (copied
    /// into the app's storage off the main thread), or none: back to a logo
    /// found in its folder, else initials. The copy it had is deleted.
    pub fn set_project_icon(
        &mut self,
        path: &Path,
        source: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if !self.projects.iter().any(|p| p.path == path) {
            return;
        }
        let path = path.to_owned();
        cx.spawn(async move |this, cx| {
            let stored = match source {
                None => None,
                Some(source) => {
                    match cx
                        .background_spawn(async move { crate::project_icon::store(&source) })
                        .await
                    {
                        Ok(stored) => Some(stored),
                        Err(err) => {
                            log!("[project-icon] {err:#}");
                            return;
                        }
                    }
                }
            };
            this.update(cx, |this, cx| {
                let Some(project) = this.projects.iter_mut().find(|p| p.path == path) else {
                    // Gone while copying: the copy goes too.
                    if let Some(stored) = stored {
                        cx.background_spawn(async move { crate::project_icon::remove(&stored) })
                            .detach();
                    }
                    return;
                };
                let old = std::mem::replace(&mut project.picked_icon, stored);
                if let Some(old) = old {
                    cx.background_spawn(async move { crate::project_icon::remove(&old) }).detach();
                }
                this.index_dirty = true;
                this.schedule_save(cx);
                this.list_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Refresh the cached display name for `path` after project settings changed.
    /// Only notifies observers when the display name actually changed, and says
    /// whether it did.
    pub fn sync_project_name(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        for project in &mut self.projects {
            if crate::settings::same_project_path(&project.path, path) {
                let next = display_project_name(&project.path);
                if project.name != next {
                    project.name = next;
                    changed = true;
                }
            }
        }
        if changed {
            self.list_changed(cx);
        }
        changed
    }

    /// What changed since the last call, for observers that redraw only
    /// what changed. A notify that recorded nothing counts as the list.
    pub fn take_changes(&mut self) -> StateChanges {
        let mut changes = std::mem::take(&mut self.changes);
        if changes.threads.is_empty() {
            changes.list = true;
        }
        changes
    }

    pub fn activate(&mut self, thread: Entity<Thread>, cx: &mut Context<Self>) {
        let left_remote = self.remote_active.take().is_some();
        if self.active.as_ref() == Some(&thread) && !left_remote {
            return;
        }
        let id = thread.read(cx).id.clone();
        thread.update(cx, |t, cx| t.load_history(cx));
        self.active = Some(thread);
        self.index_dirty = true;
        cx.emit(AppEvent::ActiveThreadChanged(Some(id)));
        self.schedule_save(cx);
        self.list_changed(cx);
    }

    /// The user went to a thread on another computer (`remote:<server>:<id>`,
    /// checked by the caller): it's the active one until they go to a local
    /// one. The last local thread stays [`AppState::active`]. Not saved.
    pub fn select_remote(&mut self, id: String, cx: &mut Context<Self>) {
        if self.remote_active.as_deref() == Some(id.as_str()) {
            return;
        }
        self.remote_active = Some(id.clone());
        cx.emit(AppEvent::ActiveThreadChanged(Some(id)));
        // The list as a whole (the active thread), with nothing to probe.
        cx.notify();
    }

    /// The remote thread the user was in can't be shown any more (its
    /// computer was forgotten): back to the last local thread, or none.
    pub fn leave_remote(&mut self, cx: &mut Context<Self>) {
        if self.remote_active.take().is_none() {
            return;
        }
        cx.emit(AppEvent::ActiveThreadChanged(self.active_local_id(cx)));
        cx.notify();
    }

    pub fn select_thread(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(thread) = self.thread(id, cx) {
            self.activate(thread, cx);
        }
    }

    /// The user looked at thread `id` (clicked in it, went to it): clear its
    /// finished-unseen mark ([`Thread::finished_unseen`]). Only for what the
    /// user did: focus the app moves itself (restoring it after a restart,
    /// an input taking the keyboard) isn't looking.
    pub fn mark_seen(&self, id: &str, cx: &mut Context<Self>) {
        // A remote thread's unseen mark is its computer's: tell it (after
        // this update, which reads this state).
        if crate::computers::ids::is_remote(id) {
            let id = id.to_owned();
            cx.defer(move |cx| crate::computers::actions::mark_seen(&id, cx));
            return;
        }
        if let Some(thread) = self.thread(id, cx) {
            thread.update(cx, |t, cx| t.set_finished_unseen(false, cx));
        }
    }

    /// A turn of thread `id` ended while the user wasn't in it: mark it
    /// finished but unseen until they go to it ([`Thread::finished_unseen`]).
    /// Background threads are skipped so their turns stay quiet.
    pub fn mark_unseen(&self, id: &str, cx: &mut Context<Self>) {
        if let Some(thread) = self.thread(id, cx) {
            let t = thread.read(cx);
            if !t.is_running() && !t.background() {
                thread.update(cx, |t, cx| t.set_finished_unseen(true, cx));
            }
        }
    }

    /// A new thread in `cwd`'s project (or the active thread's, in its
    /// folder rather than the worktree the active thread may be in), reusing
    /// an untouched one rather than piling up empty threads. The folder is
    /// looked up off the main thread ([`AppState::add_project`]).
    /// With no project, or from a conversation with no project, it starts
    /// a conversation with no project ([`AppState::new_projectless_thread`]).
    pub fn new_thread(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        match cwd.or_else(|| self.default_folder()) {
            Some(path) => drop(self.add_project(path, Vec::new(), cx)),
            None => self.new_projectless_thread(&[], cx),
        }
    }

    /// A new thread in `path` (or where to go instead if it's gone: see
    /// [`live_folder`]), in its project, added if need be, reusing an
    /// untouched one that isn't in `skip`. The folder and its project are
    /// looked up off the main thread; the thread starts when they answer,
    /// and the receiver hears then (dropping it changes nothing). A folder
    /// the app made for a conversation is no project: a new conversation
    /// with no project starts instead.
    pub fn add_project(
        &mut self,
        path: PathBuf,
        skip: Vec<String>,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<()> {
        let (done, added) = futures::channel::oneshot::channel();
        if crate::scratch::is_inside(&path) {
            self.new_projectless_thread(&skip, cx);
            done.send(()).ok();
            return added;
        }
        let projects = self.project_paths();
        let placed = {
            let projects = projects.clone();
            cx.background_spawn(async move { place(path, &projects) })
        };
        // Where the user was: if they've gone elsewhere by the time the
        // lookup answers, the project is added but the window stays put.
        let was = (self.active.clone(), self.remote_active.clone());
        cx.spawn(async move |this, cx| {
            let Placed { folder, project } = placed.await;
            this.update(cx, |this, cx| {
                // Removed while it was looked up: not brought back.
                let removed =
                    projects.contains(&project) && !this.projects.iter().any(|p| p.path == project);
                if removed {
                    return;
                }
                let moved_on = (&this.active, &this.remote_active) != (&was.0, &was.1);
                match this.project_at(project) {
                    Some(ix) if !moved_on => drop(this.new_thread_in(ix, Some(folder), &skip, cx)),
                    None if !moved_on => this.new_projectless_thread(&skip, cx),
                    Some(_) => {
                        this.schedule_save(cx);
                        this.list_changed(cx);
                    }
                    None => {}
                }
            })
            .ok();
            done.send(()).ok();
        })
        .detach();
        added
    }

    /// [`AppState::add_project`], looked up on the main thread: only at
    /// launch, before the window shows, and in tests.
    pub fn add_project_now(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if crate::scratch::is_inside(&path) {
            self.new_projectless_thread(&[], cx);
            return;
        }
        let path = self.live_folder(path);
        match self.ensure_project(path.clone()) {
            Some(ix) => {
                self.new_thread_in(ix, Some(path), &[], cx);
            }
            None => self.new_projectless_thread(&[], cx),
        }
    }

    /// A new conversation with no project, in a folder of its own, made
    /// before the thread shows (off the main thread), or an untouched one
    /// there that isn't in `skip` (ids of threads a view shows), reused.
    /// If the folder can't be made there's no thread, and the user is told.
    pub fn new_projectless_thread(&mut self, skip: &[String], cx: &mut Context<Self>) {
        if let Some(existing) = self
            .projectless
            .threads
            .iter()
            .find(|t| {
                let t = t.read(cx);
                is_disposable_empty(t) && t.scratch_folder().is_some() && !skip.contains(&t.id)
            })
            .cloned()
        {
            self.reuse(existing, cx);
            return;
        }
        if std::mem::replace(&mut self.projectless_pending, true) {
            return;
        }
        let scratch = crate::scratch::new_id();
        let made = {
            let scratch = scratch.clone();
            cx.background_spawn(async move { crate::scratch::ensure(&scratch) })
        };
        // Where the user was: if they've gone elsewhere by the time the
        // folder is there (picked a project in onboarding, say), the chat
        // isn't wanted any more.
        let was = (self.active.clone(), self.remote_active.clone());
        cx.spawn(async move |this, cx| {
            let made = made.await;
            this.update(cx, |this, cx| match made {
                Ok(_) if (&this.active, &this.remote_active) != (&was.0, &was.1) => {
                    this.projectless_pending = false;
                    cx.background_spawn(async move {
                        let how = crate::scratch::Removal::IfEmpty;
                        if let Err(err) = crate::scratch::remove(&scratch, how) {
                            log!("[scratch] couldn't remove the unused folder {scratch}: {err}");
                        }
                    })
                    .detach();
                }
                Ok(folder) => {
                    this.projectless_pending = false;
                    this.add_projectless(scratch, folder, cx);
                }
                Err(err) => {
                    this.projectless_pending = false;
                    log!("[scratch] couldn't make a folder for a new conversation: {err}");
                    notify_error(
                        "scratch.make-failed",
                        "Couldn't start a conversation",
                        format!("The app couldn't make its folder: {err}."),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// A new parentless thread in the "No project" group, in scratch folder
    /// `scratch` (at `folder`, made already), shown.
    fn add_projectless(
        &mut self,
        scratch: String,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let resolved = self.resolve_parentless(None, None, None, None, cx);
        let thread = cx.new(|_| {
            let mut t = Thread::with_provider(
                folder,
                resolved.model,
                resolved.effort,
                resolved.mode,
                resolved.provider,
            );
            t.scratch = Some(scratch);
            t.scratch_ready = true;
            t
        });
        self.register_thread(&thread, cx);
        self.projectless.threads.insert(0, thread.clone());
        self.index_dirty = true;
        cx.emit(AppEvent::ThreadCreated(thread.read(cx).id.clone()));
        self.activate(thread.clone(), cx);
        thread
    }

    /// Go to untouched thread `existing` for a "new" one.
    fn reuse(&mut self, existing: Entity<Thread>, cx: &mut Context<Self>) {
        if self.active.as_ref() == Some(&existing) && self.remote_active.is_none() {
            // Already showing it: still tell plugins a "new" thread is up
            // (the composer focuses its input).
            cx.emit(AppEvent::ActiveThreadChanged(Some(existing.read(cx).id.clone())));
        }
        self.activate(existing, cx);
    }

    /// Like `new_thread`, for a pane of its own: an untouched thread is only
    /// reused if it isn't one of `on_screen` (ids of threads a view shows).
    pub fn new_pane_thread(
        &mut self,
        cwd: Option<PathBuf>,
        on_screen: &[String],
        cx: &mut Context<Self>,
    ) {
        match cwd.or_else(|| self.default_folder()) {
            Some(path) => drop(self.add_project(path, on_screen.to_vec(), cx)),
            None => self.new_projectless_thread(on_screen, cx),
        }
    }

    /// Where a new thread goes when nothing says: the active thread's
    /// project, else the first one. `None`: no project (the active thread
    /// has none, or there are none).
    fn default_folder(&self) -> Option<PathBuf> {
        match self.active.as_ref() {
            Some(active) if self.projectless.threads.contains(active) => None,
            active => active
                .and_then(|t| self.project_of(t))
                .or_else(|| self.projects.first().map(|p| p.path.clone())),
        }
    }

    /// [`live_folder`], falling back to the first project.
    fn live_folder(&self, path: PathBuf) -> PathBuf {
        live_folder(path, self.projects.first().map(|p| p.path.as_path()))
    }

    /// Index of the project at `path` (through symlinks: `/tmp` is
    /// `/private/tmp`), adding it (at the top) if needed. A folder in a git
    /// worktree belongs to the project of its repository's main checkout
    /// (its threads keep the worktree as their cwd), which is added if it
    /// isn't known yet.
    ///
    /// `None` for a path in the scratch root: that's never a project (the
    /// one check every way into the project list goes through). Callers
    /// send such a thread to the "No project" group instead. The check is
    /// by spelling (case, `/private`, `..`), so paths from outside the
    /// host are resolved off the main thread before they get here
    /// (`scratch::resolve`): symlinks are seen there.
    fn ensure_project(&mut self, path: PathBuf) -> Option<usize> {
        if crate::scratch::is_inside(&path) {
            return None;
        }
        match find_project(path, self.projects.iter().map(|p| p.path.as_path())) {
            Ok(ix) => Some(ix),
            // A linked worktree's main checkout, checked too.
            Err(path) => self.project_at(path),
        }
    }

    /// Index of the project whose folder is exactly `path` (as
    /// [`project_folder_for`] answers), adding it at the top if there's
    /// none: a second add of the same folder finds the first. `None` for a
    /// path in the scratch root. Doesn't read the disk.
    fn project_at(&mut self, path: PathBuf) -> Option<usize> {
        if crate::scratch::is_inside(&path) {
            return None;
        }
        let found = self.projects.iter().position(|p| p.path == path);
        if found.is_none() {
            self.projects.insert(0, Project::new(path, Vec::new(), Vec::new()));
            self.index_dirty = true;
        }
        Some(found.unwrap_or(0))
    }

    /// Every project's folder, in sidebar order (for [`project_folder_for`]).
    pub fn project_paths(&self) -> Vec<PathBuf> {
        self.projects.iter().map(|p| p.path.clone()).collect()
    }

    /// A new thread in a project, in `cwd` (the project's folder unless
    /// given: it may be a worktree of it), reusing an untouched one there
    /// that isn't in `skip`.
    fn new_thread_in(
        &mut self,
        project_ix: usize,
        cwd: Option<PathBuf>,
        skip: &[String],
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let path = cwd.unwrap_or_else(|| self.projects[project_ix].path.clone());
        if let Some(existing) = self.projects[project_ix]
            .threads
            .iter()
            .find(|t| {
                let t = t.read(cx);
                // Not one a plugin set up for its own use or a background thread.
                is_disposable_empty(t) && t.cwd == path && !skip.contains(&t.id)
            })
            .cloned()
        {
            self.reuse(existing.clone(), cx);
            return existing;
        }
        let resolved =
            self.resolve_parentless(Some(&self.projects[project_ix].path), None, None, None, cx);
        let thread = cx.new(|_| {
            Thread::with_provider(
                path,
                resolved.model,
                resolved.effort,
                resolved.mode,
                resolved.provider,
            )
        });
        self.register_thread(&thread, cx);
        self.projects[project_ix].threads.insert(0, thread.clone());
        self.index_dirty = true;
        cx.emit(AppEvent::ThreadCreated(thread.read(cx).id.clone()));
        self.activate(thread.clone(), cx);
        thread
    }

    fn default_mode(&self) -> PermissionMode {
        crate::settings::get(|s| s.new_thread_mode.unwrap_or(self.last_mode))
    }

    /// Resolve provider, model, effort and permission mode for a new parentless
    /// thread in `project_path`, honoring explicit launch options, project
    /// defaults, unavailable-provider fallback, and global Settings defaults.
    /// With no project (`None`), only the global defaults apply.
    fn resolve_parentless(
        &self,
        project_path: Option<&Path>,
        explicit_model: Option<String>,
        explicit_effort: Option<String>,
        explicit_mode: Option<PermissionMode>,
        cx: &App,
    ) -> ResolvedDefaults {
        let project = project_path.map(crate::settings::project_settings).unwrap_or_default();
        let (active_model, active_effort) = self
            .last_used(cx)
            .map(|t| {
                let t = t.read(cx);
                (t.model.clone(), t.effort.clone())
            })
            .unwrap_or_default();
        let (global_model, global_effort, global_mode) = crate::settings::get(|s| {
            (
                s.new_thread_model.clone(),
                s.new_thread_effort.clone(),
                s.new_thread_mode.unwrap_or(self.last_mode),
            )
        });
        resolve_parentless_thread(
            ParentlessInputs {
                project: &project,
                global_model,
                global_effort,
                global_mode,
                active_model,
                active_effort,
                explicit_model,
                explicit_effort,
                explicit_mode,
            },
            |id| crate::agent::plugins::available(id, cx),
            |id| crate::agent::plugins::first_model_for(id, cx),
            || crate::agent::plugins::first_model_on(cx),
            |model| crate::thread::effort_levels(Some(model)),
        )
    }

    /// The model a new parentless thread in the project at `project` (as
    /// [`project_folder_for`] finds it) would get with no model given
    /// (`hal models` marks it). Adds no project.
    pub fn new_thread_model(&self, project: &Path, cx: &App) -> Option<String> {
        self.new_thread_defaults(Some(project), cx).0
    }

    /// The model and effort a new parentless thread in the project at
    /// `project` (none: no project) would get with neither given: what a
    /// paired device's picker shows before the user picks.
    pub fn new_thread_defaults(
        &self,
        project: Option<&Path>,
        cx: &App,
    ) -> (Option<String>, Option<String>) {
        let project = project.filter(|p| !crate::scratch::is_inside(p));
        let resolved = self.resolve_parentless(project, None, None, None, cx);
        (resolved.model, resolved.effort)
    }

    /// The thread whose model and effort a new one takes when no default is
    /// set: the one on screen, else (no window, as on a headless server) the
    /// last one the user worked in: a top-level, foreground thread.
    fn last_used(&self, cx: &App) -> Option<&Entity<Thread>> {
        self.active.as_ref().or_else(|| {
            (self.projects.iter().chain([&self.projectless]))
                .flat_map(|p| &p.threads)
                .filter(|t| {
                    let t = t.read(cx);
                    t.parent.is_none() && !t.background()
                })
                .max_by_key(|t| t.read(cx).updated_at)
        })
    }

    /// A new thread in `cwd`'s project (added if needed), created in the
    /// background: the window stays where it is, and an untouched thread is
    /// never reused (the user may be about to type into it). `id` is chosen
    /// up front when given (a plugin's `start-thread` returns it before the
    /// thread exists). Set up with `setup` before anything is sent.
    ///
    /// In the folder the app made for a conversation with no project, it
    /// joins that conversation's group and shares its folder (a subthread
    /// working beside it); anywhere else in the scratch root (the root
    /// itself, say) it's a new conversation with no project instead.
    ///
    /// `placed` is where it goes, found off the main thread with [`place`].
    pub fn start_thread_placed(
        &mut self,
        placed: Placed,
        id: Option<String>,
        setup: NewThread,
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let Placed { folder: cwd, project } = placed;
        match crate::scratch::place(&cwd) {
            crate::scratch::Place::Outside => {}
            crate::scratch::Place::Folder(scratch) if self.holds_scratch(&scratch, cx) => {
                let thread = self.start_thread_at(Group::Projectless, cwd, id, setup, cx);
                thread.update(cx, |t, _| t.scratch = Some(scratch));
                Self::make_scratch_folders(vec![thread.clone()], cx);
                return thread;
            }
            _ => return self.start_projectless_with(id, setup, cx),
        }
        match self.project_at(project) {
            Some(ix) => self.start_thread_at(Group::Project(ix), cwd, id, setup, cx),
            None => self.start_projectless_with(id, setup, cx),
        }
    }

    /// [`AppState::start_thread_placed`] in `cwd`, placed on the main thread.
    #[cfg(test)]
    pub fn start_thread_with(
        &mut self,
        cwd: PathBuf,
        id: Option<String>,
        setup: NewThread,
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let placed = place(cwd, &self.project_paths());
        self.start_thread_placed(placed, id, setup, cx)
    }

    /// [`AppState::start_thread_with`] for a new conversation with no
    /// project, in a scratch folder of its own. The thread is there at
    /// once; its folder is made off the main thread, and messages sent to
    /// it wait for that (`Thread::prepare_scratch`).
    pub fn start_projectless_with(
        &mut self,
        id: Option<String>,
        setup: NewThread,
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let (scratch, folder) = crate::scratch::new_folder();
        let thread = self.start_thread_at(Group::Projectless, folder, id, setup, cx);
        thread.update(cx, |t, _| t.scratch = Some(scratch));
        Self::make_scratch_folders(vec![thread.clone()], cx);
        thread
    }

    /// Start a thread in the new git worktree `worktree` (see
    /// [`Thread::move_to_new_worktree`]), checked off the main thread with
    /// [`git::new_worktree`], in the main checkout's project. The thread is
    /// there at once; messages sent to it wait until git has made the
    /// worktree.
    pub fn start_in_worktree(
        &mut self,
        worktree: git::NewWorktree,
        id: Option<String>,
        setup: NewThread,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        let main = worktree.main.clone();
        let ix = self
            .ensure_project(main.clone())
            .ok_or_else(|| format!("{} isn't a project.", main.display()))?;
        let thread = self.start_thread_at(Group::Project(ix), main, id, setup, cx);
        thread.update(cx, |t, cx| t.move_to_new_worktree(worktree, cx))?;
        Ok(thread)
    }

    /// [`AppState::start_thread_with`] in `group`.
    fn start_thread_at(
        &mut self,
        group: Group,
        cwd: PathBuf,
        id: Option<String>,
        setup: NewThread,
        cx: &mut Context<Self>,
    ) -> Entity<Thread> {
        let mut rules = setup.rules;
        let mut inherited_background = false;
        let mut new = if let Some(ThreadParent::Thread(parent)) = &setup.parent
            && let Some(parent) = self.thread(parent, cx)
        {
            let parent = parent.read(cx);
            inherit(&mut rules.deny, &parent.rules.deny);
            inherit(&mut rules.ask, &parent.rules.ask);
            inherited_background = parent.background();
            // A provider can be pinned with its default model (no model id).
            // An explicit model chooses its own provider.
            let provider = if setup.model.is_none() { parent.provider.clone() } else { None };
            let model = setup.model.or_else(|| parent.effective_model(cx));
            let effort = setup.effort.or_else(|| parent.effort.clone());
            let mode = setup.mode.unwrap_or_else(|| self.default_mode());
            Thread::with_provider(cwd, model, effort, mode, provider)
        } else {
            let project = match group {
                Group::Project(ix) => Some(self.projects[ix].path.as_path()),
                Group::Projectless => None,
            };
            let resolved =
                self.resolve_parentless(project, setup.model, setup.effort, setup.mode, cx);
            Thread::with_provider(
                cwd,
                resolved.model,
                resolved.effort,
                resolved.mode,
                resolved.provider,
            )
        };
        if let Some(id) = id {
            new.id = id;
        }
        new.title =
            setup.title.filter(|t| !t.trim().is_empty()).map(|t| t.trim().to_owned().into());
        new.instructions = setup.instructions.filter(|i| !i.trim().is_empty());
        new.env = setup.env;
        new.rules = rules;
        new.parent = setup.parent;
        new.reports_to = setup.reports_to;
        new.init_background(setup.background || inherited_background);
        // Written out even while it's untouched: a thread a plugin or another
        // thread set up is kept when empty (see `collect_save`), and an
        // index entry with no file is dropped on the next launch.
        new.mark_persist_dirty();
        let thread = cx.new(|_| new);
        self.register_thread(&thread, cx);
        self.group_mut(group).threads.insert(0, thread.clone());
        self.index_dirty = true;
        cx.emit(AppEvent::ThreadCreated(thread.read(cx).id.clone()));
        self.schedule_save(cx);
        self.list_changed(cx);
        thread
    }

    /// A new thread from `id`'s conversation so far: a copy of its transcript,
    /// whose first message starts a new Claude session from the original's
    /// (`--fork-session`). It goes right below the original, nested under it.
    pub fn fork_thread(
        &mut self,
        id: &str,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        let parent = self.thread(id, cx).ok_or_else(|| format!("No thread {id}."))?;
        let (bytes, title) = {
            let p = parent.read(cx);
            if p.is_running() {
                return Err("It's still working; fork it once the turn ends.".into());
            }
            // Just handed over: the fork's first message carries the recap.
            if p.session_id.is_none() && !p.handover_pending() {
                return Err("This thread needs a conversation before it can be forked.".into());
            }
            let bytes = store::encode_thread(&p.snapshot()?).map_err(|err| format!("{err:#}"))?;
            (bytes, p.title.as_ref().map_or_else(|| "New thread".to_owned(), ToString::to_string))
        };
        let mut snapshot: store::ThreadSnapshot =
            serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
        as_fork(&mut snapshot, &title, store::now_unix());
        self.add_fork(&parent, snapshot, activate, cx)
    }

    /// A new thread from `id`'s conversation up to its item `item`: through
    /// a turn's end or a reply, or up to just before a message (see
    /// `Item::fork_from`).
    /// It may be running: what's forked has happened already. The fork gets
    /// the id `fork_id` (a new one if `None`), and goes right below the
    /// original, nested under it.
    pub fn fork_thread_at(
        &mut self,
        id: &str,
        item: u64,
        fork_id: Option<String>,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        let parent = self.thread(id, cx).ok_or_else(|| format!("No thread {id}."))?;
        let (bytes, title) = {
            let p = parent.read(cx);
            // Only what it needs: the encoding copies every item.
            let items = p.history()?;
            p.item_index(item)
                .and_then(|ix| items[ix].fork_from.as_ref())
                .ok_or_else(|| "There's no forking from there.".to_owned())?;
            let bytes = store::encode_thread(&p.snapshot()?).map_err(|err| format!("{err:#}"))?;
            (bytes, p.title.as_ref().map_or_else(|| "New thread".to_owned(), ToString::to_string))
        };
        let mut snapshot: store::ThreadSnapshot =
            serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
        as_fork(&mut snapshot, &title, store::now_unix());
        cut_at(&mut snapshot, item)?;
        if let Some(fork_id) = fork_id {
            snapshot.id = fork_id;
        }
        self.add_fork(&parent, snapshot, activate, cx)
    }

    /// Put a fork of `parent` right below it.
    fn add_fork(
        &mut self,
        parent: &Entity<Thread>,
        snapshot: store::ThreadSnapshot,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        let project = self
            .groups_mut()
            .find(|p| p.threads.contains(parent))
            .ok_or("The thread isn't in any project.")?;
        let fork = cx.new(|_| {
            let mut thread = Thread::from_snapshot(snapshot);
            // A fork is a new thread id not yet in SQLite; mark it dirty so the
            // next debounced save writes its row alongside the project index.
            thread.mark_persist_dirty();
            thread
        });
        let at = project.threads.iter().position(|t| t == parent).map_or(0, |i| i + 1);
        project.threads.insert(at, fork.clone());
        self.index_dirty = true;
        self.register_thread(&fork, cx);
        cx.emit(AppEvent::ThreadCreated(fork.read(cx).id.clone()));
        if activate {
            self.activate(fork.clone(), cx);
        }
        self.schedule_save(cx);
        self.list_changed(cx);
        Ok(fork)
    }

    /// A thread from a conversation an importer delivered (see
    /// `crate::import`), in `folder`'s project, which [`import_folder`]
    /// found for it. It's old work, so it goes where its last activity puts
    /// it among the project's threads rather than on top. Returns its id.
    pub fn import_thread(
        &mut self,
        origin: ImportOrigin,
        mut conversation: import::Conversation,
        folder: ImportFolder,
        cx: &mut Context<Self>,
    ) -> String {
        let ImportFolder { cwd, project, note } = folder;
        let session_state = conversation.take_session_state();
        // Never a project in the scratch root: a conversation with no
        // project, in a new folder of its own (none of the app's folders
        // is an imported conversation's to keep).
        let project = cwd.zip(project).and_then(|(cwd, p)| Some((self.project_at(p)?, cwd)));
        let (group, cwd, scratch) = match project {
            Some((ix, cwd)) => (Group::Project(ix), cwd, None),
            None => {
                let (scratch, folder) = crate::scratch::new_folder();
                (Group::Projectless, folder, Some(scratch))
            }
        };
        let mode = self.default_mode();
        let now = store::now_unix();
        let created_at = conversation.created.filter(|t| *t > 0).unwrap_or(now);
        let updated_at = conversation.updated.filter(|t| *t > 0).unwrap_or(created_at);
        let mut items = import::items(conversation.items, &cwd);
        items.extend(note.map(|text| ItemKind::Notice { text, error: false, divider: false }));
        let thread = cx.new(|_| {
            Thread::imported(ImportedThread {
                title: conversation.title.filter(|t| !t.trim().is_empty()),
                model: conversation.model.filter(|m| !m.trim().is_empty()),
                effort: conversation.effort.filter(|e| !e.trim().is_empty()),
                mode,
                provider: conversation.provider.filter(|p| !p.is_empty()),
                session: conversation.session.filter(|s| !s.is_empty()),
                session_state,
                created_at,
                updated_at,
                origin,
                items,
                cwd,
            })
        });
        if scratch.is_some() {
            thread.update(cx, |t, _| t.scratch = scratch);
            Self::make_scratch_folders(vec![thread.clone()], cx);
        }
        self.register_thread(&thread, cx);
        let threads = &mut self.group_mut(group).threads;
        let at = threads
            .iter()
            .position(|t| t.read(cx).updated_at <= updated_at)
            .unwrap_or(threads.len());
        threads.insert(at, thread.clone());
        self.index_dirty = true;
        let id = thread.read(cx).id.clone();
        cx.emit(AppEvent::ThreadCreated(id.clone()));
        self.schedule_save(cx);
        self.list_changed(cx);
        id
    }

    /// Delete a thread for good, live or archived: its file goes too.
    pub fn delete_thread(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.archived.iter().position(|a| a.id == id) {
            self.remove_archived(ix, cx);
            return;
        }
        let scratch = self.thread(id, cx).and_then(|t| t.read(cx).scratch.clone());
        if self.detach_thread(id, cx).is_some() {
            self.deleted.push(id.to_owned());
            self.archived_parents_changed(&[id.to_owned()]);
            self.release_scratch(scratch, crate::scratch::Removal::Whole, cx);
            self.schedule_save(cx);
            self.list_changed(cx);
        }
    }

    /// Put a thread away: it leaves its project's list (stopping its turn, if
    /// one is running) but its file stays, so it can be found in the archive
    /// and brought back with [`Self::unarchive_thread`]. Plugins see it go as
    /// `thread-deleted`. An untouched thread has nothing to keep, so it's
    /// just dropped. Returns the archive entry's
    /// [`ArchivedEntry::archive_gen`], or `None` for a thread dropped.
    pub fn archive_thread(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Option<u64>, String> {
        let thread = self.thread(id, cx).ok_or_else(|| format!("No thread {id}."))?;
        let projectless = self.group_of(&thread) == Some(Group::Projectless);
        let (entry, dropped) = {
            let t = thread.read(cx);
            if is_disposable_empty(t) {
                (None, t.scratch.clone())
            } else {
                let snapshot = t.snapshot()?;
                let bytes = store::encode_thread(&snapshot).map_err(|err| format!("{err:#}"))?;
                let mut entry = archived_entry(t, snapshot.items, self.project_of(&thread));
                if projectless {
                    entry.project = PathBuf::new();
                    entry.projectless = true;
                }
                (Some((bytes, entry)), None)
            }
        };
        self.detach_thread(id, cx);
        // Never started: its folder goes if nothing was put there.
        self.release_scratch(dropped, crate::scratch::Removal::IfEmpty, cx);
        let generation = entry.map(|(bytes, mut entry)| {
            // Newer than any copy a failed save left to try again.
            self.unsaved.retain(|w| w != id);
            self.archived_writes.retain(|w| w.id != id);
            self.archived_writes.push(ThreadWrite::new(id.to_owned(), bytes));
            entry.archive_gen = self.next_archive_gen;
            self.next_archive_gen += 1;
            self.archived.insert(0, entry);
            self.archive_rev += 1;
            self.index_dirty = true;
            self.next_archive_gen - 1
        });
        self.schedule_save(cx);
        self.list_changed(cx);
        Ok(generation)
    }

    /// The live threads `ids` went, or went to another project: those they
    /// started that are archived have another place in the lists.
    fn archived_parents_changed(&mut self, ids: &[String]) {
        let parent = |a: &ArchivedEntry| matches!(&a.parent, Some(ThreadParent::Thread(p)) if ids.contains(p));
        if self.archived.iter().any(parent) {
            self.archive_rev += 1;
        }
    }

    /// Goes up whenever the archive changes: a thread archived, restored or
    /// deleted from it, or one that started some of it deleted or moved to
    /// another project.
    pub fn archive_rev(&self) -> u64 {
        self.archive_rev
    }

    /// Whether thread `id` is a conversation with no project, live or
    /// archived.
    pub fn is_projectless(&self, id: &str, cx: &App) -> bool {
        self.projectless.threads.iter().any(|t| t.read(cx).id == id)
            || self.archived.iter().any(|a| a.id == id && a.projectless)
    }

    /// Archived thread `id`'s entry, if `generation` is its archiving now.
    pub fn archived_entry(&self, id: &str, generation: u64) -> Option<&ArchivedEntry> {
        self.archived.iter().find(|a| a.id == id && a.archive_gen == generation)
    }

    /// The newest copy of archived thread `id` that may not be in the
    /// database yet ([`Self::archived_copy`]), to read it from: `None`
    /// when the database has it.
    pub fn archived_bytes(&self, id: &str) -> Option<Vec<u8>> {
        self.archived_copy(id).and_then(|write| write.raw_bytes().map(<[u8]>::to_vec))
    }

    /// Delete archived thread `id` for good, only if `generation` is its
    /// archiving now: never a live thread, nor a later archiving of it.
    pub fn delete_archived(
        &mut self,
        id: &str,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ix = self
            .archived
            .iter()
            .position(|a| a.id == id && a.archive_gen == generation)
            .ok_or_else(|| ARCHIVE_MOVED.to_owned())?;
        if self.thread(id, cx).is_some() {
            return Err(ARCHIVE_MOVED.to_owned());
        }
        self.remove_archived(ix, cx);
        Ok(())
    }

    /// Take archived entry `ix` out, and its file with the next save.
    fn remove_archived(&mut self, ix: usize, cx: &mut Context<Self>) {
        let entry = self.archived.remove(ix);
        self.archived_writes.retain(|w| w.id != entry.id);
        self.deleted.push(entry.id);
        self.release_scratch(entry.scratch, crate::scratch::Removal::Whole, cx);
        self.archive_rev += 1;
        self.index_dirty = true;
        self.schedule_save(cx);
        self.list_changed(cx);
    }

    /// Bring an archived thread back into its project, and show it.
    pub fn unarchive_thread(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        self.unarchive_thread_showing(id, true, cx)
    }

    /// Bring an archived thread back into its project, showing it if
    /// `activate` (not for a paired phone's tap: see [`Self::restore_archived`]).
    pub fn unarchive_thread_showing(
        &mut self,
        id: &str,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        if !self.archived.iter().any(|a| a.id == id) {
            return Err(format!("No archived thread {id}."));
        }
        let snapshot = read_archived(id, self.archived_bytes(id))?;
        self.restore_archived(id, snapshot, activate, cx)
    }

    /// Bring archived thread `id` back into its project from `snapshot`
    /// (its copy, read with [`read_archived`]), showing it if `activate`.
    /// Without, the window stays on the thread it shows: a paired device
    /// restored it.
    pub fn restore_archived(
        &mut self,
        id: &str,
        snapshot: store::ThreadSnapshot,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Thread>, String> {
        let ix = self
            .archived
            .iter()
            .position(|a| a.id == id)
            .ok_or_else(|| format!("No archived thread {id}."))?;
        // Live again: saved from what it holds from now on.
        self.archived_writes.retain(|w| w.id != id);
        let entry = self.archived.remove(ix);
        self.archive_rev += 1;
        // Its question was asked before it was archived.
        let snapshot = store::ThreadSnapshot { asked: None, ..snapshot };
        let thread = cx.new(|_| Thread::from_snapshot(snapshot));
        self.register_thread(&thread, cx);
        let project = (!entry.projectless).then(|| self.project_at(entry.project.clone()));
        let group = if let Some(Some(ix)) = project {
            Group::Project(ix)
        } else {
            thread.update(cx, |t, _| {
                // Back in its folder in this data dir, made again if need be:
                // the one its entry recorded, which held that folder while it
                // was archived (so it can't be being removed now).
                t.scratch = entry
                    .scratch
                    .or_else(|| t.scratch.take())
                    .or_else(|| Some(crate::scratch::new_id()));
                t.rebase_scratch();
            });
            Self::make_scratch_folders(vec![thread.clone()], cx);
            Group::Projectless
        };
        self.group_mut(group).threads.insert(0, thread.clone());
        self.index_dirty = true;
        // The index lists it again, but its file has to be there for that:
        // rewrite it in case it was archived before the last save.
        // That also keeps auto-archive from putting it away again.
        thread.update(cx, |t, _| t.mark_restored());
        cx.emit(AppEvent::ThreadCreated(id.to_owned()));
        if activate {
            self.activate(thread.clone(), cx);
        }
        self.schedule_save(cx);
        self.list_changed(cx);
        Ok(thread)
    }

    /// Move the project at `path` to position `to` (past the end: last).
    pub fn move_project(&mut self, path: &Path, to: usize, cx: &mut Context<Self>) {
        let Some(from) = self.projects.iter().position(|p| p.path == path) else {
            return;
        };
        if move_to(&mut self.projects, from, to) {
            self.index_dirty = true;
            self.schedule_save(cx);
            self.list_changed(cx);
        }
    }

    /// Take the project at `path` out of the list, archiving its threads
    /// ([`Self::archive_thread`]: running turns stop, untouched threads are
    /// dropped). Restoring one of them brings the project back. If it held
    /// the active thread, the first thread of the next project left becomes
    /// active (none if no project is left). Errors, leaving the project in
    /// the list with the threads not archived yet, if one can't be archived.
    /// Threads whose files couldn't be read leave the list with it (their
    /// files stay).
    pub fn remove_project(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), String> {
        let pix = self
            .projects
            .iter()
            .position(|p| p.path == path)
            .ok_or_else(|| format!("No project {}.", path.display()))?;
        let threads = self.projects[pix].threads.clone();
        // Cleared first so archiving its last thread doesn't start a new one there.
        let was_active = self.active.as_ref().is_some_and(|a| threads.contains(a));
        if was_active {
            self.active = None;
            self.index_dirty = true;
        }
        let ids: Vec<String> = threads.iter().map(|t| t.read(cx).id.clone()).collect();
        let archived = ids.iter().try_for_each(|id| self.archive_thread(id, cx).map(drop));
        // Still at `pix`: archiving only takes threads out of projects.
        if archived.is_ok() {
            // Restoring one of its threads brings the project back, without
            // the icon: nothing remembers the copy, so it goes.
            if let Some(icon) = self.projects.remove(pix).picked_icon {
                cx.background_spawn(async move { crate::project_icon::remove(&icon) }).detach();
            }
            self.index_dirty = true;
            self.schedule_save(cx);
            self.list_changed(cx);
        }
        if was_active {
            let next = self.groups().find_map(|p| p.threads.first().cloned());
            if self.remote_active.is_some() {
                // The user is in a remote thread: it stays the active one.
                self.active = next;
                self.index_dirty = true;
                self.schedule_save(cx);
                return archived;
            }
            match next {
                Some(next) => self.activate(next, cx),
                // The last project gone: a chat with no project, as at a
                // fresh start.
                None if self.projects.is_empty() => self.new_projectless_thread(&[], cx),
                None => {
                    cx.emit(AppEvent::ActiveThreadChanged(None));
                    self.schedule_save(cx);
                    self.list_changed(cx);
                }
            }
        }
        archived
    }

    /// Move a thread to position `to` in its project's list (past the end:
    /// last). Threads stay in their project here: it's their folder (see
    /// [`AppState::move_thread_to_folder`]).
    pub fn move_thread(&mut self, id: &str, to: usize, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(id, cx) else {
            return;
        };
        let Some(project) = self.groups_mut().find(|p| p.threads.contains(&thread)) else {
            return;
        };
        let Some(from) = project.threads.iter().position(|t| t == &thread) else {
            return;
        };
        if move_to(&mut project.threads, from, to) {
            self.index_dirty = true;
            self.schedule_save(cx);
            self.list_changed(cx);
        }
    }

    /// Pin thread `id` at place `to` among its project's pinned threads
    /// (past the end, or `None`: last), or move it there if it's pinned.
    pub fn pin_thread(&mut self, id: &str, to: Option<usize>, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(id, cx) else {
            return;
        };
        let Some(project) = self.groups_mut().find(|p| p.threads.contains(&thread)) else {
            return;
        };
        // Pins of threads no longer here go. Those of threads this build
        // can't read stay, as they do in the index, but plugins don't see
        // them, so `to` counts only the others.
        let live: Vec<String> = project.threads.iter().map(|t| t.read(cx).id.clone()).collect();
        project
            .pinned
            .retain(|p| live.contains(p) || project.unreadable.iter().any(|u| &u.id == p));
        let before = project.pinned.clone();
        project.pinned.retain(|p| p != id);
        let at = project
            .pinned
            .iter()
            .enumerate()
            .filter(|(_, p)| live.contains(p))
            .nth(to.unwrap_or(usize::MAX))
            .map_or(project.pinned.len(), |(ix, _)| ix);
        project.pinned.insert(at, id.to_owned());
        if project.pinned != before {
            self.index_dirty = true;
            self.schedule_save(cx);
            self.list_changed(cx);
        }
    }

    /// Take thread `id` out of its project's pinned threads.
    pub fn unpin_thread(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        for project in self.groups_mut() {
            let len = project.pinned.len();
            project.pinned.retain(|p| p != id);
            changed |= project.pinned.len() != len;
        }
        if changed {
            self.index_dirty = true;
            self.schedule_save(cx);
            self.list_changed(cx);
        }
    }

    /// Move thread `id` to work in `folder` (a full path, tidied with
    /// [`move_folder`]), which puts it in that folder's project (added if
    /// need be), at the top. A folder in the same project (a worktree of it)
    /// leaves it where it is in the list. The subthreads it started that
    /// work where it did go with it. See [`Thread::move_to_folder`]. Errors,
    /// moving nothing, if any of them can't move now. A thread whose
    /// worktree is gone "moved" to that same folder makes it again instead
    /// ([`Thread::recreate_folder`]).
    pub fn move_thread_to_folder(
        &mut self,
        id: &str,
        folder: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // Every check first, so either all of them move or none does.
        let (movers, folder) = self.check_move(id, folder, cx)?;
        // Its own folder, gone: made again (see `check_move`).
        if let [thread] = movers.as_slice()
            && recreates(thread.read(cx), &folder)
        {
            thread.update(cx, |t, cx| t.recreate_folder(cx));
            return Ok(());
        }
        for thread in &movers {
            thread.update(cx, |t, _| t.prepare_history())?;
        }
        for thread in &movers {
            thread.update(cx, |t, cx| t.move_to_folder(folder.clone(), cx));
        }
        // None from the "No project" group: no project's defaults.
        let from_path = movers
            .first()
            .and_then(|first| self.projects.iter().find(|p| p.threads.contains(first)))
            .map(|p| p.path.clone());
        let to = self
            .ensure_project(folder.clone())
            .ok_or_else(|| format!("{} can't be a project.", folder.display()))?;
        let moved_project = from_path.as_ref() != Some(&self.projects[to].path);
        if moved_project {
            // Switching an untouched parentless thread to another project (e.g.
            // via ⌥O in the composer) applies the target project's configured
            // defaults without inheriting from the old project. When moving from
            // a customized project to an unset project, restore any explicit
            // global Settings → Composer defaults (leaving the current pick alone
            // when global is set to "Same as the current thread").
            let target_path = self.projects[to].path.clone();
            let target_settings = crate::settings::project_settings(&target_path);
            let from_had_defaults = from_path
                .as_deref()
                .is_some_and(|p| crate::settings::project_settings(p).has_thread_defaults());
            if (target_settings.has_thread_defaults() || from_had_defaults)
                && let Some(first) = movers.first()
                && first.read(cx).is_untouched()
            {
                let (global_model, global_effort, global_mode) = crate::settings::get(|s| {
                    (
                        s.new_thread_model.clone(),
                        s.new_thread_effort.clone(),
                        s.new_thread_mode.unwrap_or(self.last_mode),
                    )
                });
                let current_model = first.read(cx).model.clone();
                let current_effort = first.read(cx).effort.clone();
                let (update_model, update_effort, active_model, active_effort, explicit_model) =
                    if target_settings.has_thread_defaults() {
                        let update_model =
                            target_settings.provider.is_some() || target_settings.model.is_some();
                        let update_effort = update_model || target_settings.effort.is_some();
                        (
                            update_model,
                            update_effort,
                            None,
                            None,
                            if update_model { None } else { current_model },
                        )
                    } else {
                        let update_model = global_model.is_some();
                        let update_effort = update_model || global_effort.is_some();
                        (update_model, update_effort, current_model, current_effort, None)
                    };
                if update_model || update_effort {
                    let resolved = resolve_parentless_thread(
                        ParentlessInputs {
                            project: &target_settings,
                            global_model,
                            global_effort,
                            global_mode,
                            active_model,
                            active_effort,
                            explicit_model,
                            explicit_effort: None,
                            explicit_mode: None,
                        },
                        |id| crate::agent::plugins::available(id, cx),
                        |id| crate::agent::plugins::first_model_for(id, cx),
                        || crate::agent::plugins::first_model_on(cx),
                        |model| crate::thread::effort_levels(Some(model)),
                    );
                    first.update(cx, |t, cx| {
                        t.apply_project_defaults(
                            resolved.provider,
                            resolved.model,
                            resolved.effort,
                            update_model,
                            update_effort,
                            cx,
                        );
                    });
                }
            }
            let ids: Vec<String> = movers.iter().map(|t| t.read(cx).id.clone()).collect();
            for project in self.groups_mut() {
                project.threads.retain(|t| !movers.contains(t));
                // A pin stays with the project it was made in.
                project.pinned.retain(|p| !ids.contains(p));
            }
            self.projects[to].threads.splice(0..0, movers);
            self.archived_parents_changed(&ids);
            self.index_dirty = true;
        }
        self.schedule_save(cx);
        self.list_changed(cx);
        Ok(())
    }

    /// What [`AppState::move_thread_to_folder`] would move (the thread, then
    /// its subthreads in its folder, in list order), and the folder, or why
    /// it can't. `folder` is tidied with [`move_folder`] already. Changes
    /// nothing.
    pub fn check_move(
        &self,
        id: &str,
        folder: &Path,
        cx: &App,
    ) -> Result<(Vec<Entity<Thread>>, PathBuf), String> {
        // Callers tidy it first, off the main thread where they can.
        debug_assert!(
            folder.is_absolute()
                && !folder.components().any(|c| c == std::path::Component::ParentDir),
            "{} isn't tidied with `move_folder`",
            folder.display()
        );
        let folder = folder.to_path_buf();
        let thread = self.thread(id, cx).ok_or_else(|| format!("No thread {id}."))?;
        let project = self
            .groups()
            .find(|p| p.threads.contains(&thread))
            .ok_or("The thread isn't in any project.")?;
        let here = &thread.read(cx).cwd;
        // Moving a thread whose worktree is gone to that same folder makes
        // the worktree again (the notice saying it's gone offers that).
        if recreates(thread.read(cx), &folder) {
            return Ok((vec![thread.clone()], folder));
        }
        // `/tmp/x` is `/private/tmp/x`.
        if same_path(here, &folder) {
            return Err(format!("It's in {} already.", here.display()));
        }
        // Where `ensure_project` would refuse it, checked before anything
        // moves (`move_folder` resolved it): the folder, or the main
        // checkout it'd add as its project (a worktree of a repository in a
        // chat's folder).
        let refused = crate::scratch::is_inside(&folder)
            || find_project(folder.clone(), self.projects.iter().map(|p| p.path.as_path()))
                .is_err_and(|added| crate::scratch::is_inside(&added));
        if refused {
            return Err(format!(
                "{} is where the app keeps conversations with no project: it can't be a project.",
                folder.display()
            ));
        }
        let listed: Vec<(&str, Option<&str>, &Path)> = project
            .threads
            .iter()
            .map(|t| {
                let t = t.read(cx);
                let parent = match &t.parent {
                    Some(ThreadParent::Thread(parent)) => Some(parent.as_str()),
                    _ => None,
                };
                (t.id.as_str(), parent, t.cwd.as_path())
            })
            .collect();
        // In list order, as they were.
        let movers: Vec<Entity<Thread>> = moving_together(&thread.read(cx).id, &listed)
            .into_iter()
            .map(|ix| project.threads[ix].clone())
            .collect();
        for t in &movers {
            let t = t.read(cx);
            t.can_move_to(&folder).map_err(|err| match t.id == id {
                true => err,
                false => format!(
                    "Its subthread \"{}\" can't move: {err}",
                    t.title.as_deref().unwrap_or("untitled")
                ),
            })?;
        }
        Ok((movers, folder))
    }

    /// The project path a live thread belongs to.
    pub fn project_of(&self, thread: &Entity<Thread>) -> Option<PathBuf> {
        self.projects.iter().find(|p| p.threads.contains(thread)).map(|p| p.path.clone())
    }

    /// Take a live thread out of its group and stop it, moving the active
    /// thread on if it was this one. Returns its group.
    fn detach_thread(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Group> {
        let thread = self.thread(id, cx)?;
        let pix = self.group_of(&thread)?;
        self.group_mut(pix).threads.retain(|t| t != &thread);
        self.group_mut(pix).pinned.retain(|p| p != id);
        self.index_dirty = true;
        thread.update(cx, |t, cx| t.interrupt(cx)).ok();
        self.revs.remove(id);
        cx.emit(AppEvent::ThreadDeleted(id.to_owned()));
        // Its secret requests go with it (archived or deleted).
        let gone = id.to_owned();
        cx.defer(move |cx| crate::secrets::forget_thread(&gone, cx));
        if self.active.as_ref() == Some(&thread) {
            self.active = None;
            if self.remote_active.is_some() {
                // The user is in a remote thread: it stays the active one,
                // and no new local thread is made for them.
                self.active = self.group(pix).threads.first().cloned();
                self.schedule_save(cx);
                return Some(pix);
            }
            match (self.group(pix).threads.first().cloned(), pix) {
                (Some(next), _) => self.activate(next, cx),
                (None, Group::Project(ix)) => {
                    self.new_thread_in(ix, None, &[], cx);
                }
                // A new one with no project, once its folder is made.
                (None, Group::Projectless) => self.new_projectless_thread(&[], cx),
            }
        }
        Some(pix)
    }

    // ---- Scratch folders ----------------------------------------------------

    /// Whether any thread still holds scratch folder `scratch`: a live one,
    /// an archived one, or one whose file couldn't be read.
    fn holds_scratch(&self, scratch: &str, cx: &App) -> bool {
        self.all_threads().any(|t| t.read(cx).scratch.as_deref() == Some(scratch))
            || self.archived.iter().any(|a| a.scratch.as_deref() == Some(scratch))
            || self.unreadable_scratch.values().any(|s| s == scratch)
    }

    /// A thread holding scratch folder `scratch` is gone for good: if it
    /// was the last, the folder goes, `how` says how much of it. A whole
    /// one waits for the save that deletes the thread (and is kept in the
    /// index until it's gone, so a launch after a crash tries again); an
    /// empty one never held anything, so it goes now.
    fn release_scratch(
        &mut self,
        scratch: Option<String>,
        how: crate::scratch::Removal,
        cx: &mut Context<Self>,
    ) {
        let Some(scratch) = scratch.filter(|s| crate::scratch::valid_id(s)) else { return };
        if self.holds_scratch(&scratch, cx) {
            return;
        }
        match how {
            crate::scratch::Removal::Whole => {
                if !self.scratch_reclaim.contains(&scratch) {
                    self.scratch_reclaim.push(scratch);
                    self.index_dirty = true;
                }
                self.schedule_save(cx);
            }
            crate::scratch::Removal::IfEmpty => {
                cx.background_spawn(async move {
                    if let Err(err) = crate::scratch::remove(&scratch, how) {
                        log!("[scratch] couldn't remove the unused folder {scratch}: {err}");
                    }
                })
                .detach();
            }
        }
    }

    /// Remove the scratch folders whose last thread's deletion is saved
    /// (`reclaim_due`), off the main thread, unless a thread holds one
    /// again. One that can't be removed stays listed, for the next launch.
    fn reclaim_scratch(&mut self, cx: &mut Context<Self>) {
        let due: Vec<String> = self
            .scratch_reclaim
            .iter()
            .filter(|id| self.reclaim_due.contains(*id) && !self.reclaiming.contains(*id))
            .cloned()
            .collect();
        let mut changed = false;
        let mut go = Vec::new();
        for id in due {
            if self.holds_scratch(&id, cx) {
                // Held again (it shouldn't be): it stays.
                self.scratch_reclaim.retain(|r| r != &id);
                self.reclaim_due.remove(&id);
                changed = true;
            } else {
                self.reclaiming.insert(id.clone());
                go.push(id);
            }
        }
        if changed {
            self.index_dirty = true;
            self.schedule_save(cx);
        }
        if go.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let removed = cx
                .background_spawn(async move {
                    go.into_iter()
                        .map(|id| {
                            let result =
                                crate::scratch::remove(&id, crate::scratch::Removal::Whole);
                            (id, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let mut removed_any = false;
                for (id, result) in removed {
                    this.reclaiming.remove(&id);
                    this.reclaim_due.remove(&id);
                    match result {
                        Ok(_) => {
                            let before = this.scratch_reclaim.len();
                            this.scratch_reclaim.retain(|r| r != &id);
                            removed_any |= this.scratch_reclaim.len() != before;
                            crate::project::forget_under(&crate::scratch::root().join(&id), cx);
                        }
                        // Listed still: the next launch tries again.
                        Err(err) => log!("[scratch] couldn't remove the folder {id}: {err}"),
                    }
                }
                if removed_any {
                    this.index_dirty = true;
                }
                this.schedule_save(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Ask for a folder and start a thread there.
    pub fn open_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::new_static("Open Project")),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                this.update(cx, |this, cx| drop(this.add_project(path, Vec::new(), cx))).ok();
            }
        })
        .detach();
    }

    /// Open (or return to) the thread that works on a plugin's source.
    /// Its project is looked up off the main thread first.
    pub fn open_plugin_thread(
        &mut self,
        plugin_id: &str,
        dir: PathBuf,
        title: String,
        first_message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let projects = self.project_paths();
        let placed = cx.background_spawn(async move { place(dir, &projects) });
        let plugin_id = plugin_id.to_owned();
        cx.spawn(async move |this, cx| {
            let placed = placed.await;
            this.update(cx, |this, cx| {
                this.open_plugin_thread_placed(&plugin_id, placed, title, first_message, cx);
            })
            .ok();
        })
        .detach();
    }

    fn open_plugin_thread_placed(
        &mut self,
        plugin_id: &str,
        placed: Placed,
        title: String,
        first_message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Placed { folder: dir, project } = placed;
        let Some(pix) = self.project_at(project) else {
            log!("[plugins] {plugin_id}: {} can't be a project", dir.display());
            return;
        };
        let existing = self.projects[pix]
            .threads
            .iter()
            .filter(|t| t.read(cx).plugin_source.as_deref() == Some(plugin_id))
            .max_by_key(|t| t.read(cx).updated_at)
            .cloned();
        let thread = match existing {
            Some(thread) => {
                self.activate(thread.clone(), cx);
                thread
            }
            None => {
                let thread = self.new_thread_in(pix, Some(dir), &[], cx);
                thread.update(cx, |t, cx| {
                    t.set_plugin_source(Some(plugin_id.to_owned()), cx);
                    if t.title.is_none() {
                        t.title = Some(title.into());
                    }
                });
                thread
            }
        };
        if let Some(message) = first_message {
            thread.update(cx, |t, cx| t.send(message, Vec::new(), cx));
        }
        self.schedule_save(cx);
        self.list_changed(cx);
    }

    // ---- Idle sessions ---------------------------------------------------------

    /// End the processes of threads idle longer than the setting allows (see
    /// `Thread::end_if_idle`), so a few days of threads don't leave dozens
    /// of agent processes running.
    fn end_idle_sessions(&mut self, cx: &mut Context<Self>) {
        let minutes = crate::settings::get(|s| s.idle_session_minutes);
        if minutes == 0 {
            return;
        }
        let timeout = u64::from(minutes) * 60;
        let now = store::now_unix();
        let mut ended = false;
        for thread in self.all_threads() {
            ended |= thread.update(cx, |thread, _| thread.end_if_idle(timeout, now));
        }
        if ended {
            self.schedule_save(cx);
        }
    }

    // ---- Auto-archive ----------------------------------------------------------

    /// Archive the background threads nothing has happened in for longer than
    /// their project allows (`settings::auto_archive_after`), as the user
    /// would (see [`Self::archive_thread`]). The user's own conversations stay
    /// until they archive them. It also leaves alone a thread that's pinned,
    /// the active one, open in any pane or tab (`screen::shown_threads`),
    /// ever brought back from the archive, or not idle
    /// (`Thread::may_auto_archive`): one with a turn running, a message queued,
    /// a question or permission card waiting, or something scheduled.
    ///
    /// Archiving a thread not opened this session reads and re-encodes its
    /// file on the main thread, so each sweep takes the
    /// [`AUTO_ARCHIVE_PER_SWEEP`] oldest; the rest wait for later sweeps.
    /// Both visible panes and tabs or workspaces kept off screen stay; the
    /// sweep waits until plugins finish starting so the layout has published
    /// its off-screen tabs first.
    fn auto_archive(&mut self, cx: &mut Context<Self>) {
        let wanted = crate::settings::get(|s| {
            s.auto_archive || s.projects.values().any(|p| p.auto_archive_hours.is_some())
        });
        if !wanted {
            return;
        }
        self.auto_archive_with(
            store::now_unix(),
            |group, path| match group {
                // No project settings: the global one.
                Group::Projectless => crate::settings::global_auto_archive_after(),
                Group::Project(_) => crate::settings::auto_archive_after(path),
            },
            cx,
        );
    }

    fn auto_archive_with(
        &mut self,
        now: u64,
        after_for: impl Fn(Group, &Path) -> Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if crate::plugins::registry::plugins_starting(cx) {
            return;
        }
        let shown: HashSet<String> =
            crate::plugins::screen::shown_threads(cx).into_iter().collect();
        let mut due = Vec::new();
        for (group, project) in self.groups_by_kind() {
            let Some(after) = after_for(group, &project.path) else {
                continue;
            };
            for thread in &project.threads {
                if self.active.as_ref() == Some(thread) {
                    continue;
                }
                let t = thread.read(cx);
                if t.may_auto_archive(after, now)
                    && !project.pinned.contains(&t.id)
                    && !self.auto_archive_spared.contains(&t.id)
                    && !shown.contains(&t.id)
                {
                    due.push((t.updated_at, t.id.clone()));
                }
            }
        }
        due.sort_unstable();
        for (updated_at, id) in due.into_iter().take(AUTO_ARCHIVE_PER_SWEEP) {
            let hours = now.saturating_sub(updated_at) / 3600;
            log!("[thread {id}] archiving it, inactive for {hours} h");
            if let Err(err) = self.archive_thread(&id, cx) {
                log!("[thread {id}] couldn't archive it, leaving it this session: {err}");
                self.auto_archive_spared.insert(id);
            }
        }
    }

    // ---- Persistence ---------------------------------------------------------

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            self.save_again = true;
            return;
        }
        if self.save_task.is_some() {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                // This drops (cancels) the task we're in once this returns,
                // so the write gets a task of its own.
                this.save_task = None;
                let batch = this.collect_save(false, &[], cx);
                if batch.is_empty() {
                    return;
                }
                this.saving = true;
                this.in_flight_writes = batch.threads.iter().map(|w| w.id.clone()).collect();
                this.in_flight_deletes.clone_from(&batch.deleted);
                let seq = batch.seq();
                cx.spawn(async move |this, cx| {
                    let written = cx.background_spawn(async move { batch.write() }).await;
                    this.update(cx, |this, cx| {
                        this.saving = false;
                        this.in_flight_writes.clear();
                        this.in_flight_deletes.clear();
                        this.batch_done(seq, written, cx);
                        if std::mem::take(&mut this.save_again) {
                            this.schedule_save(cx);
                        }
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        }));
    }

    /// Batch `seq` is written (or not): its archived copies are on disk now,
    /// or back in `archived_writes`.
    fn batch_done(&mut self, seq: u64, written: Result<(), SaveError>, cx: &mut Context<Self>) {
        self.archiving.retain(|(batch, _)| *batch != seq);
        let reclaim = self
            .reclaim_batches
            .iter()
            .position(|(batch, _)| *batch == seq)
            .map(|ix| self.reclaim_batches.remove(ix).1);
        match written {
            Ok(()) => {
                // Written with the deletions that made them due.
                self.reclaim_due.extend(reclaim.into_iter().flatten());
                self.saved(cx);
                self.reclaim_scratch(cx);
            }
            Err(err) => self.save_failed(err, cx),
        }
    }

    /// The newest copy of archived thread `id` that may not be on disk:
    /// queued (`archived_writes`) or being written (`archiving`). `None` if
    /// there's none, or the file is newer (a later write superseded it).
    fn archived_copy(&self, id: &str) -> Option<&ThreadWrite> {
        newest_copy(id, &self.archived_writes, &self.archiving).filter(|w| !w.superseded())
    }

    /// A save went through. If saves had been failing: with nothing waiting
    /// to be tried again, they work again; otherwise try those now.
    fn saved(&mut self, cx: &mut Context<Self>) {
        crate::plugins::usage_cache::notify_if_changed(cx);
        if !self.unsaved.is_empty() || self.retry_task.is_some() {
            // Others went through, so whatever stopped those may be gone
            // (space freed): try them soon rather than at the end of a long
            // wait, but no sooner than a short one after the last failure.
            let wait = self.save_retry.until_settled(Instant::now());
            self.schedule_retry(wait, cx);
            return;
        }
        if self.save_retry.succeeded() {
            log!("[store] saving works again");
            notifications::withdraw(notifications::HAL, SAVE_FAILED_KEY, cx);
        }
    }

    /// Keep what a save couldn't write and try it again later, waiting
    /// longer after each failure in a row (`save_retry`). A thread's dirty
    /// flag was cleared when its bytes were collected, so without this its
    /// changes would wait for its next change. The first failure is shown
    /// to the user; after that only a new error is logged.
    fn save_failed(&mut self, failed: SaveError, cx: &mut Context<Self>) {
        let first = self.save_retry.failures() == 0;
        let cause = failed.error.root_cause().to_string();
        if self.save_retry.failed(&cause, Instant::now()) {
            let wait = self.save_retry.delay().as_secs();
            log!("[store] save failed, trying again in {wait} s: {failed}");
        }
        if first {
            let spec = t::NotificationSpec {
                key: SAVE_FAILED_KEY.to_owned(),
                kind: "store.save-failed".to_owned(),
                level: t::NotificationLevel::Error,
                title: "Couldn't save threads".to_owned(),
                body: Some(format!("{cause}. Trying again; changes are kept until then.")),
                open: None,
                actions: Vec::new(),
                sticky: true,
            };
            notifications::notify(
                notifications::next_id(),
                notifications::HAL,
                "Halicarnassus",
                spec,
                cx,
            );
        }
        for id in failed.deleted {
            if self.thread(&id, cx).is_none() && !self.archived.iter().any(|a| a.id == id) {
                self.deleted.push(id);
            } else if let Some(t) = self.thread(&id, cx) {
                t.update(cx, |t, _| t.persisted_empty = true);
            }
        }
        self.keep_unsaved(failed.threads, cx);
        if failed.index {
            self.index_dirty = true;
        }
        let wait = self.save_retry.delay();
        self.schedule_retry(wait, cx);
    }

    /// Hold on to the threads a save couldn't write. A live one waits in
    /// `unsaved` and is encoded again when retried (it may have changed by
    /// then). An archived one's bytes are all there is of it: they go
    /// straight back to `archived_writes`, where unarchiving and every save
    /// (`save_now` too) find them; the next save tries them again, in their
    /// old place in the order of writes (`ThreadWrite::seq`), so not over a
    /// newer copy written meanwhile.
    fn keep_unsaved(&mut self, failed: Vec<ThreadWrite>, cx: &mut App) {
        for write in failed {
            if let Some(thread) = self.thread(&write.id, cx) {
                thread.update(cx, |t, _| t.mark_persist_dirty());
                if !self.unsaved.contains(&write.id) {
                    self.unsaved.push(write.id);
                }
            } else if self.archived.iter().any(|a| a.id == write.id) && !write.superseded() {
                requeue_archived(&mut self.archived_writes, write);
            }
            // Otherwise it's been deleted since, or a later write (of a
            // newer copy) replaced it.
        }
    }

    /// Retry what's unsaved in `wait`, unless a retry comes sooner already.
    fn schedule_retry(&mut self, wait: Duration, cx: &mut Context<Self>) {
        let at = Instant::now() + wait;
        if self.retry_task.is_some() && self.retry_at.is_some_and(|due| due <= at) {
            return;
        }
        self.retry_at = Some(at);
        self.retry_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                this.retry_task = None;
                this.retry_at = None;
                this.retry_unsaved(cx);
            })
            .ok();
        }));
    }

    /// Put the live threads that failed to save back in line for the next
    /// save, and schedule it (it also writes what's in `archived_writes`).
    fn retry_unsaved(&mut self, cx: &mut Context<Self>) {
        for id in std::mem::take(&mut self.unsaved) {
            // Gone (deleted, archived with its bytes) since: nothing to do.
            if let Some(thread) = self.thread(&id, cx) {
                thread.update(cx, |t, _| t.mark_persist_dirty());
            }
        }
        self.schedule_save(cx);
    }

    /// Save everything now, synchronously, before a restart in place. Empty
    /// threads in `keep` (on screen, or active) are saved too, so the new
    /// build has them, under the same ids, for the drafts it hands back. It
    /// waits for a write already under way (the startup pricing backfill).
    pub fn save_now(&mut self, keep: &[String], cx: &mut Context<Self>) -> anyhow::Result<()> {
        let batch = self.collect_save(true, keep, cx);
        let seq = batch.seq();
        let written = batch.write();
        let result = written.as_ref().map_err(|err| anyhow::anyhow!("{err}")).copied();
        self.batch_done(seq, written, cx);
        result
    }

    /// Serialize the index and every changed thread (all threads if `all`).
    /// Empty threads are left out, except plugin threads and those in `keep`.
    fn collect_save(&mut self, all: bool, keep: &[String], cx: &mut App) -> SaveBatch {
        let mut batch = SaveBatch::start();
        let seq = batch.seq();
        batch.deleted = std::mem::take(&mut self.deleted);
        if all {
            batch.deleted.extend(
                self.in_flight_deletes
                    .iter()
                    .filter(|id| {
                        !keep.contains(id)
                            && self.thread(id, cx).is_none()
                            && !self.archived.iter().any(|a| &a.id == *id)
                    })
                    .cloned(),
            );
        }
        // Archived threads' bytes stay reachable while this batch writes
        // them (unarchiving, a failed write: see `archived_copy`)...
        let archived = std::mem::take(&mut self.archived_writes);
        if all {
            // ...and a final save (restart, quit) writes those of batches
            // still writing, which the exit may cut short: in their places,
            // so not over a newer copy.
            let fresh = |id: &str| archived.iter().any(|w| w.id == id);
            let in_flight = self.archiving.iter().map(|(_, w)| w);
            batch.threads.extend(
                in_flight
                    .filter(|w| !fresh(&w.id) && self.archived.iter().any(|a| a.id == w.id))
                    .cloned(),
            );
        }
        self.archiving.extend(
            archived
                .iter()
                .map(|w| (seq, ThreadWrite { seq: Some(w.seq.unwrap_or(seq)), ..w.clone() })),
        );
        batch.threads.extend(archived);
        struct GroupIndex {
            group: Group,
            ids: Vec<String>,
            pinned: Vec<String>,
            icon: Option<PathBuf>,
            path: PathBuf,
        }
        let mut need_index = all || self.index_dirty;
        let mut scratch_unused = Vec::new();
        let mut group_ids: Vec<GroupIndex> = Vec::new();
        let mut scratch_holders: BTreeMap<String, String> = BTreeMap::new();
        for (group, project) in self.groups_by_kind() {
            let mut ids = Vec::new();
            let mut orphans = Vec::new();
            for thread in &project.threads {
                let mut orphan = None;
                thread.update(cx, |thread, _| {
                    // Untouched threads aren't worth keeping, except plugin
                    // threads (they're how you get back to a plugin's source)
                    // and threads a plugin started and set up.
                    if is_disposable_empty(thread) && !keep.contains(&thread.id) {
                        // Saved over a restart (see `save_now`): drop the file now.
                        orphan =
                            std::mem::take(&mut thread.persisted_empty).then(|| thread.id.clone());
                        if orphan.is_some() || self.indexed_threads.contains(&thread.id) {
                            need_index = true;
                        }
                        // Its folder goes at the next launch, if it's still
                        // empty and nothing else holds it then.
                        if let Some(scratch) = &thread.scratch {
                            scratch_unused.push(scratch.clone());
                        }
                        return;
                    }
                    if !self.indexed_threads.contains(&thread.id) {
                        need_index = true;
                    }
                    ids.push(thread.id.clone());
                    if let Some(scratch) = &thread.scratch {
                        scratch_holders.insert(thread.id.clone(), scratch.clone());
                    }
                    if thread.take_persist_dirty() || all {
                        match thread.encode_changes(
                            all && (self.in_flight_writes.contains(&thread.id)
                                || self.unsaved.contains(&thread.id)),
                        ) {
                            Ok(write) => batch.threads.push(write),
                            Err(err) => {
                                thread.mark_persist_dirty();
                                batch.encoding_error =
                                    Some(err.context(format!("encoding thread {}", thread.id)));
                            }
                        }
                    }
                });
                orphans.extend(orphan);
            }
            batch.deleted.extend(orphans);
            place_unreadable(&mut ids, &project.unreadable);
            // Only pins of threads saved here (a safety net: leaving a
            // project already takes a thread's pin away).
            let pinned = project.pinned.iter().filter(|id| ids.contains(id)).cloned().collect();
            group_ids.push(GroupIndex {
                group,
                ids,
                pinned,
                icon: project.picked_icon.clone(),
                path: project.path.clone(),
            });
        }
        if need_index {
            let mut next_indexed = HashSet::new();
            let mut index = Index::default();
            for GroupIndex { group, ids, pinned, icon, path } in group_ids {
                for id in &ids {
                    next_indexed.insert(id.clone());
                }
                if group == Group::Projectless {
                    index.projectless = store::ProjectlessEntry { threads: ids, pinned };
                    continue;
                }
                index.projects.push(ProjectEntry { path, threads: ids, icon, pinned });
            }
            index.scratch_unused = scratch_unused;
            index.scratch_holders = scratch_holders;
            index.scratch_holders.extend(self.unreadable_scratch.clone());
            index.scratch_reclaim.clone_from(&self.scratch_reclaim);
            self.reclaim_batches.push((seq, self.scratch_reclaim.clone()));
            index.active_thread = self.active.as_ref().map(|t| t.read(cx).id.clone());
            index.manual_order = true;
            index.last_mode = Some(self.last_mode);
            index.archived.clone_from(&self.archived);
            index.next_archive_gen = self.next_archive_gen;
            match store::encode_index(&index) {
                Ok(encoded) => {
                    batch.index = Some(encoded);
                    self.index_dirty = false;
                    self.indexed_threads = next_indexed;
                }
                Err(err) => {
                    self.index_dirty = true;
                    batch.encoding_error = Some(err.context("encoding the project index"));
                }
            }
        }
        batch
    }
}

/// Which of a project's `threads` (id, parent thread, cwd) move with `id`:
/// it and the subthreads it started (theirs too) that work in its folder.
/// Indexes into `threads`, in their order.
fn moving_together(id: &str, threads: &[(&str, Option<&str>, &Path)]) -> Vec<usize> {
    let Some(cwd) = threads.iter().find(|t| t.0 == id).map(|t| t.2) else {
        return Vec::new();
    };
    let mut ids = vec![id];
    let mut grew = true;
    while grew {
        grew = false;
        for (child, parent, dir) in threads {
            if parent.is_some_and(|p| ids.contains(&p)) && *dir == cwd && !ids.contains(child) {
                ids.push(child);
                grew = true;
            }
        }
    }
    (0..threads.len()).filter(|&ix| ids.contains(&threads[ix].0)).collect()
}

/// Move `items[from]` to `to` (clamped to the last place). Whether it moved.
fn move_to<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    let to = to.min(items.len().saturating_sub(1));
    if from == to || from >= items.len() {
        return false;
    }
    let item = items.remove(from);
    items.insert(to, item);
    true
}

fn archived_entry(
    t: &Thread,
    items: &[crate::thread::Item],
    project: Option<PathBuf>,
) -> ArchivedEntry {
    let preview = items
        .iter()
        .find_map(|item| match &item.kind {
            crate::thread::ItemKind::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default();
    ArchivedEntry {
        // Given by `AppState::archive_thread`.
        archive_gen: 0,
        id: t.id.clone(),
        title: t.title.as_ref().map(ToString::to_string),
        project: project.unwrap_or_else(|| t.cwd.clone()),
        preview: preview.chars().take(PREVIEW_CHARS).collect(),
        parent: t.parent.clone(),
        updated_at: t.updated_at,
        archived_at: store::now_unix(),
        scratch: t.scratch.clone(),
        // Set by `AppState::archive_thread`.
        projectless: false,
    }
}

/// Show the user an error toast.
fn notify_error(key: &str, title: &str, body: String, cx: &mut App) {
    let spec = t::NotificationSpec {
        key: key.to_owned(),
        kind: key.to_owned(),
        level: t::NotificationLevel::Error,
        title: title.to_owned(),
        body: Some(body),
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    notifications::notify(notifications::next_id(), notifications::HAL, "Halicarnassus", spec, cx);
}

/// How much of an archived thread's first message is kept for search.
const PREVIEW_CHARS: usize = 400;

/// What a request about an archived thread hears when that archiving of
/// it isn't there any more.
pub const ARCHIVE_MOVED: &str =
    "That archived thread was restored or deleted since. Refresh the list and try again.";

/// Give the archived entries an index saved before generations had
/// (`archive_gen` 0) one each, after every generation in use and
/// `saved_next`. Returns the next generation to give, and whether any
/// entry got one (the index needs saving).
fn number_archived(archived: &mut [ArchivedEntry], saved_next: u64) -> (u64, bool) {
    let mut next = archived
        .iter()
        .map(|a| a.archive_gen.saturating_add(1))
        .chain([saved_next, 1])
        .max()
        .unwrap_or(1);
    let mut numbered = false;
    for entry in archived.iter_mut().filter(|a| a.archive_gen == 0) {
        entry.archive_gen = next;
        next += 1;
        numbered = true;
    }
    (next, numbered)
}

/// Archived thread `id`'s saved state: from `bytes` (its copy not yet in
/// the database, [`AppState::archived_bytes`]) if there are any, else
/// from the database. Reads and decodes: off the main thread where it can.
pub fn read_archived(id: &str, bytes: Option<Vec<u8>>) -> Result<store::ThreadSnapshot, String> {
    match bytes {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|err| err.to_string()),
        None => match store::load_thread(id) {
            Ok(Some(snapshot)) => Ok(snapshot),
            Ok(None) => Err(format!("Thread {id} has no file.")),
            Err(err) => Err(format!("Couldn't read thread {id}'s file: {err}")),
        },
    }
}

pub fn project_name(path: &std::path::Path) -> SharedString {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
        .into()
}

/// A project's display name: its custom name from Settings → Projects, else its
/// folder basename ([`project_name`]).
pub fn display_project_name(path: &std::path::Path) -> SharedString {
    crate::settings::project_display_name(path)
        .map(Into::into)
        .unwrap_or_else(|| project_name(path))
}

/// Resolve `cwd` to its owning project root using only in-memory `AppState`
/// projects (zero filesystem walks). Matches exact project paths and longest
/// root prefixes (covering `.hal/worktrees/...`, `.claude/worktrees/...`, and
/// subdirectories), falling back to cached canonical paths, then `cwd`.
pub(crate) fn project_root_in_memory(cwd: &Path, cx: &App) -> PathBuf {
    let Some(handle) = cx.try_global::<AppStateHandle>() else {
        return cwd.to_path_buf();
    };
    let state = handle.0.read(cx);
    project_root_from_paths(cwd, state.projects.iter().map(|p| p.path.as_path()))
}

fn project_root_from_paths<'a>(
    cwd: &Path,
    projects: impl Iterator<Item = &'a Path> + Clone,
) -> PathBuf {
    let mut best: Option<&'a Path> = None;
    for p in projects.clone() {
        if p == cwd {
            return p.to_path_buf();
        }
        if cwd.starts_with(p) && best.is_none_or(|b| p.as_os_str().len() > b.as_os_str().len()) {
            best = Some(p);
        }
    }
    if let Some(found) = best {
        return found.to_path_buf();
    }
    let canonical_cwd = crate::settings::canonical_project_path(cwd);
    for p in projects {
        let canonical_p = crate::settings::canonical_project_path(p);
        if canonical_cwd == canonical_p {
            return p.to_path_buf();
        }
        if canonical_cwd.starts_with(&canonical_p)
            && best.is_none_or(|b| p.as_os_str().len() > b.as_os_str().len())
        {
            best = Some(p);
        }
    }
    best.map(Path::to_path_buf).unwrap_or_else(|| cwd.to_path_buf())
}

/// Resolved starting settings for a new parentless thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedDefaults {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: PermissionMode,
}

pub(crate) struct ParentlessInputs<'a> {
    pub project: &'a crate::settings::ProjectSettings,
    pub global_model: Option<String>,
    pub global_effort: Option<String>,
    pub global_mode: PermissionMode,
    pub active_model: Option<String>,
    pub active_effort: Option<String>,
    pub explicit_model: Option<String>,
    pub explicit_effort: Option<String>,
    pub explicit_mode: Option<PermissionMode>,
}

/// Pure resolver for parentless new-thread defaults:
/// 1. Explicit launch options always win for their respective fields.
/// 2. If the target project sets a provider and/or model:
///    - When available: use the project's model (or provider's default model).
///    - When unavailable: fall back to global default (if available), then the
///      first available enabled provider. Never inherit from the focused thread.
/// 3. If the target project sets neither provider nor model:
///    - Follow global Settings → Composer (global default, else focused thread
///      when available, else first available provider).
/// 4. Effort picks explicit > project > global (> focused thread only when the
///    project has no provider/model override and did not fall back across
///    providers), skipping levels the resolved model's catalog rejects.
pub(crate) fn resolve_parentless_thread(
    inputs: ParentlessInputs<'_>,
    is_available: impl Fn(&str) -> bool,
    first_for: impl Fn(&str) -> Option<String>,
    first_any: impl Fn() -> Option<String>,
    effort_levels_of: impl Fn(&str) -> Option<Vec<String>>,
) -> ResolvedDefaults {
    use crate::agent::plugins::{provider_of, qualify_model};

    let mode = inputs.explicit_mode.unwrap_or(inputs.global_mode);
    let effort_ok = |model: Option<&str>, effort: &str| -> bool {
        let Some(model) = model else { return true };
        match effort_levels_of(model) {
            Some(levels) => levels.iter().any(|l| l == effort),
            None => true,
        }
    };

    let proj_model = inputs.project.model.clone().map(qualify_model);
    let proj_provider =
        proj_model.as_deref().and_then(provider_of).or_else(|| inputs.project.provider.clone());
    let proj_sets_provider_or_model = proj_provider.is_some();

    let (provider, model, carry_active_effort) = if let Some(explicit) = inputs.explicit_model {
        let qualified = qualify_model(explicit);
        let provider = provider_of(&qualified);
        (provider, Some(qualified), !proj_sets_provider_or_model)
    } else if let Some(ref p) = proj_provider {
        if is_available(p) {
            let model = proj_model.or_else(|| first_for(p));
            (Some(p.clone()), model, false)
        } else {
            let fallback_global = inputs
                .global_model
                .clone()
                .map(qualify_model)
                .filter(|m| provider_of(m).is_some_and(|id| is_available(&id)));
            let model = fallback_global.or_else(&first_any);
            let provider = model.as_deref().and_then(provider_of);
            (provider, model, false)
        }
    } else {
        let candidate =
            inputs.global_model.clone().or_else(|| inputs.active_model.clone()).map(qualify_model);
        if candidate.as_deref().and_then(provider_of).is_some_and(|id| is_available(&id)) {
            let provider = candidate.as_deref().and_then(provider_of);
            (provider, candidate, true)
        } else {
            match first_any() {
                Some(other) => {
                    let provider = provider_of(&other);
                    (provider, Some(other), false)
                }
                None => (None, None, true),
            }
        }
    };

    let effort = if let Some(explicit) = inputs.explicit_effort {
        Some(explicit)
    } else {
        let mut candidates: Vec<&str> = Vec::new();
        if let Some(e) = inputs.project.effort.as_deref() {
            candidates.push(e);
        }
        if let Some(e) = inputs.global_effort.as_deref() {
            candidates.push(e);
        }
        if carry_active_effort && let Some(e) = inputs.active_effort.as_deref() {
            candidates.push(e);
        }
        candidates.into_iter().find(|e| effort_ok(model.as_deref(), e)).map(str::to_owned)
    };

    ResolvedDefaults { provider, model, effort, mode }
}

/// Add the parent's rules a child doesn't already have, after its own.
pub fn inherit(child: &mut Vec<String>, parent: &[String]) {
    for rule in parent {
        if !child.contains(rule) {
            child.push(rule.clone());
        }
    }
}

/// The permission prompts and questions waiting on `thread`, oldest first
/// (only recent items can be waiting, as in `has_pending_permission`).
fn pending_prompts(thread: &Thread) -> Vec<Pending> {
    let mut pending: Vec<_> = thread
        .pending_prompts()
        .map(|(item, tool)| (tool.id.clone(), item, tool.name == "AskUserQuestion"))
        .collect();
    pending.reverse();
    pending
}

/// `path`, if it's a folder. If it's gone (a worktree removed after merging,
/// say), its repository's main checkout, found by walking up; outside git,
/// `fallback`, else the nearest folder that's left. A thread can't start in a
/// folder that isn't there, and a project shouldn't be named after one.
pub(crate) fn live_folder(path: PathBuf, fallback: Option<&Path>) -> PathBuf {
    if path.is_dir() {
        return path;
    }
    git::checkout(&path)
        .and_then(|c| c.main)
        .filter(|main| main.is_dir())
        .or_else(|| fallback.map(Path::to_path_buf))
        .or_else(|| path.ancestors().find(|a| a.is_dir()).map(Path::to_path_buf))
        .unwrap_or(path)
}

/// `folder`, a full path, tidied for [`AppState::move_thread_to_folder`]:
/// `/a/./b/` is `/a/b`. A `..` needs the file system, so a path with one
/// is resolved off the main thread where the caller can wait.
pub fn move_folder(folder: &Path) -> Result<PathBuf, String> {
    if !folder.is_absolute() {
        return Err(format!("Use a full path ({} isn't one).", folder.display()));
    }
    let tidied = if folder.components().any(|c| c == std::path::Component::ParentDir) {
        dunce::canonicalize(folder).map_err(|err| format!("{}: {err}", folder.display()))?
    } else {
        folder.components().collect()
    };
    // A way into the scratch root (a symlink, say) is where it leads, which
    // `AppState::check_move` refuses.
    match crate::scratch::resolve_place(&tidied) {
        (_, crate::scratch::Place::Outside) => Ok(tidied),
        (real, _) => Ok(real),
    }
}

/// Where an imported conversation carries on (see [`import_folder`]).
#[derive(Debug, PartialEq, Eq)]
pub struct ImportFolder {
    /// The folder, or none: the conversation carries on with no project,
    /// in a new folder of its own.
    pub cwd: Option<PathBuf>,
    /// The folder of `cwd`'s project ([`project_folder_for`]).
    pub project: Option<PathBuf>,
    /// Why it isn't the one the conversation ran in, when it isn't.
    pub note: Option<String>,
}

/// [`carry_on_folder`] among `projects` (the first is the fallback), with
/// the project it goes to. Reads the disk: not on the main thread.
pub fn import_folder(
    cwd: &Path,
    project: Option<&Path>,
    projects: &[PathBuf],
) -> Result<ImportFolder, String> {
    let mut found = carry_on_folder(cwd, project, projects.first().map(PathBuf::as_path))?;
    found.project = found.cwd.clone().map(|cwd| project_folder_for(cwd, projects));
    Ok(found)
}

/// The folder a conversation that ran in `cwd` carries on in once imported:
/// `cwd` if it's still there, else its `project`'s folder, else
/// [`live_folder`]'s (with `fallback`, the first project). Errors if none is
/// there. No project yet ([`import_folder`] adds it). Reads the disk: not on
/// the main thread.
fn carry_on_folder(
    cwd: &Path,
    project: Option<&Path>,
    fallback: Option<&Path>,
) -> Result<ImportFolder, String> {
    // A folder the app made for one of its own conversations is never an
    // imported one's: it's not this conversation's to keep.
    if cwd.is_dir() && may_be_project(cwd) {
        return Ok(ImportFolder { cwd: Some(cwd.to_path_buf()), project: None, note: None });
    }
    let instead = project
        .filter(|p| p.is_dir())
        .map_or_else(|| live_folder(cwd.to_path_buf(), fallback), Path::to_path_buf);
    if !may_be_project(&instead) {
        // Only the app's own folders are left: no project, and a folder of
        // its own (`AppState::import_thread`).
        let note = format!(
            "This conversation ran in {}, which isn't there for it, so it carries on with no project.",
            cwd.display()
        );
        return Ok(ImportFolder { cwd: None, project: None, note: Some(note) });
    }
    if !instead.is_dir() {
        return Err(format!("{} is gone, and there's no folder to carry on in.", cwd.display()));
    }
    let note = format!(
        "This conversation ran in {}, which is gone, so it carries on in {}.",
        cwd.display(),
        instead.display()
    );
    Ok(ImportFolder { cwd: Some(instead), project: None, note: Some(note) })
}

/// Whether `path` may be a project's folder: not the scratch root or in it,
/// by its spelling or once resolved on disk. Reads the disk: not on the
/// main thread.
fn may_be_project(path: &Path) -> bool {
    !crate::scratch::is_inside(path)
        && crate::scratch::resolve_place(path).1 == crate::scratch::Place::Outside
}

/// The main checkout of the repository a gone folder was a worktree of:
/// `path` was in a current or legacy worktree folder, and `main` is still a main
/// checkout.
fn gone_worktree_main(path: &Path) -> Option<PathBuf> {
    let main = path
        .ancestors()
        .find(|a| a.ends_with(".hal/worktrees") || a.ends_with(".claude/worktrees"))?
        .parent()?
        .parent()?;
    git::checkout(main).filter(|c| c.root == main && !c.is_linked()).map(|_| main.to_path_buf())
}

/// Which of `projects` a new thread in `path` belongs to, as
/// [`AppState::ensure_project`] decides: `Ok` with its index, or `Err` with
/// the folder of the project to add (a linked worktree's main checkout, else
/// `path`). Reads the disk (git, `canonicalize`).
fn find_project<'a>(
    path: PathBuf,
    projects: impl Iterator<Item = &'a Path> + Clone,
) -> Result<usize, PathBuf> {
    // A project's own folder: no need to read the disk.
    if let Some(ix) = projects.clone().position(|p| p == path) {
        return Ok(ix);
    }
    let candidates = worktree_project_candidates(&path);
    projects
        .clone()
        .position(|p| same_path(p, &path))
        .or_else(|| {
            candidates
                .iter()
                .find_map(|candidate| projects.clone().position(|p| same_path(p, candidate)))
        })
        // A worktree of a repository not open yet: its main checkout.
        .ok_or_else(|| candidates.last().cloned().unwrap_or(path))
}

/// Where a new thread asked for in a folder goes, found by [`place`].
#[derive(Debug, Clone)]
pub struct Placed {
    /// The folder it runs in.
    folder: PathBuf,
    /// Its project's folder, known or to be added.
    project: PathBuf,
}

impl Placed {
    /// Its project's folder, known or to be added.
    pub fn project(&self) -> &Path {
        &self.project
    }
}

/// Where a new thread asked for in `path` goes, among `projects`
/// ([`AppState::project_paths`]): the folder it runs in ([`live_folder`],
/// falling back to the first project) and its project's folder
/// ([`project_folder_for`]). A path in the scratch root stays as it is.
/// Reads the disk: not on the main thread.
pub fn place(path: PathBuf, projects: &[PathBuf]) -> Placed {
    if crate::scratch::is_inside(&path) {
        return Placed { folder: path.clone(), project: path };
    }
    let folder = live_folder(path, projects.first().map(PathBuf::as_path));
    let project = project_folder_for(folder.clone(), projects);
    Placed { folder, project }
}

/// The project a new thread is filed under, for its role (`hal call
/// orchestrator resolve --project`): in a new worktree of the repository
/// whose main checkout is `worktree_main`, that checkout's project (as
/// [`AppState::start_in_worktree`] files it); else `placed`'s. `None` in
/// the scratch root. Reads the disk: not on the main thread.
pub fn role_project(
    placed: Option<&Placed>,
    worktree_main: Option<PathBuf>,
    projects: &[PathBuf],
) -> Option<PathBuf> {
    let project = match worktree_main {
        Some(main) => project_folder_for(main, projects),
        None => placed?.project.clone(),
    };
    (!crate::scratch::is_inside(&project)).then_some(project)
}

/// The folder of the project a new thread in `path` goes to, among
/// `projects` ([`AppState::project_paths`]), known or about to be added.
/// Reads the disk: not on the main thread.
pub fn project_folder_for(path: PathBuf, projects: &[PathBuf]) -> PathBuf {
    match find_project(path, projects.iter().map(PathBuf::as_path)) {
        Ok(ix) => projects[ix].clone(),
        Err(path) => path,
    }
}

/// Where the project for `path` would be if `path` is in a linked git
/// worktree: the same folder in the main checkout, then the main checkout
/// itself. Empty if it isn't in a linked worktree.
fn worktree_project_candidates(path: &Path) -> Vec<PathBuf> {
    let Some(checkout) = crate::git::checkout(path).filter(crate::git::Checkout::is_linked) else {
        return Vec::new();
    };
    let Some(main) = checkout.main else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Ok(rel) = path.strip_prefix(&checkout.root)
        && !rel.as_os_str().is_empty()
    {
        candidates.push(main.join(rel));
    }
    candidates.push(main);
    candidates
}

/// An untouched empty foreground thread with no parent or plugin source: safe
/// to reuse on ⌘N, drop without an archive entry, and skip when saving.
fn is_disposable_empty(thread: &Thread) -> bool {
    thread.item_count() == 0
        && thread.plugin_source.is_none()
        && thread.parent.is_none()
        && !thread.background()
}

/// Make a thread's saved state a fork of it: a thread of its own, from now
/// on, whose cost and token use start at nothing (they're the original's).
fn as_fork(snapshot: &mut store::ThreadSnapshot, title: &str, now: u64) {
    snapshot.title = Some(format!("{title} (fork)"));
    snapshot.created_at = now;
    snapshot.updated_at = now;
    snapshot.total_cost = 0.;
    snapshot.tokens = crate::tokens::TokenLog::default();
    snapshot.turns.clear();
    snapshot.forked_from_item = snapshot.items.last().map(|i| i.id);
    // What it inherits is read: it starts at the end.
    snapshot.unread_from = None;
    for item in &mut snapshot.items {
        item.turn_id = None;
    }
    snapshot.outbox.clear();
    snapshot.in_flight.clear();
    snapshot.fork_pending = true;
    // The original stands for the import; a fork is a thread of its own.
    snapshot.imported = None;
    snapshot.finished_unseen = false;
    snapshot.asked = None;
    snapshot.background = false;
    snapshot.restored = false;
    // A fork is the user's own, not delegated work, and wrote to no other
    // computer.
    snapshot.reports_to = None;
    snapshot.reply_from.clear();
    // Shown under the thread it came from.
    snapshot.parent = Some(ThreadParent::Thread(std::mem::take(&mut snapshot.id)));
    snapshot.id = uuid::Uuid::new_v4().to_string();
}

/// Cut a fork's saved state ([`as_fork`]) down to what a fork from item
/// `item` keeps (see `Item::fork_from`): through a turn's end or a reply, or
/// everything before a message. Whatever was under way after it (a running turn, its
/// prompt cache) stays with the original.
fn cut_at(snapshot: &mut store::ThreadSnapshot, item: u64) -> Result<(), String> {
    let ix = snapshot.items.iter().position(|i| i.id == item).ok_or("No such item.")?;
    let point = snapshot.items[ix].fork_from.clone().ok_or("There's no forking from there.")?;
    let keep = match &snapshot.items[ix].kind {
        ItemKind::TurnEnd { .. } | ItemKind::Assistant { .. } => ix + 1,
        ItemKind::User { .. } => ix,
        _ => return Err("There's no forking from there.".into()),
    };
    snapshot.items.truncate(keep);
    snapshot.forked_from_item = snapshot.items.last().map(|i| i.id);
    match point {
        ResumePoint::Start => {
            snapshot.session_id = None;
            snapshot.session_state = None;
            snapshot.fork_pending = false;
            snapshot.resume_at = None;
            snapshot.checkpoint = None;
            // Before the first message to a provider handed the thread: what
            // came before goes to it as a recap.
            snapshot.handover_pending =
                snapshot.items.iter().any(|i| matches!(i.kind, ItemKind::User { .. }));
        }
        ResumePoint::At { ref session, ref at } => {
            snapshot.session_id = Some(session.clone());
            snapshot.resume_at = Some(at.clone());
            snapshot.checkpoint = Some(point.clone());
            // From before a handover: the provider that ran that session
            // runs the fork.
            if let Some(ix) = snapshot.past_sessions.iter().position(|p| p.session == *session) {
                let past = snapshot.past_sessions.drain(ix..).next();
                if let Some(past) = past {
                    snapshot.provider = Some(past.provider);
                    snapshot.model = past.model;
                    snapshot.effort = past.effort;
                    snapshot.session_state = past.state;
                    if past.account.is_some() {
                        snapshot.account = past.account;
                    }
                }
                snapshot.handover_pending = false;
            }
        }
    }
    snapshot.context = None;
    snapshot.cache = None;
    snapshot.finished_unseen = false;
    snapshot.asked = None;
    snapshot.background = false;
    snapshot.resume_pending = None;
    snapshot.skills_pending = None;
    // The session state stands for itself now: an older build's folder
    // (the original's current session's) mustn't seed it on load.
    snapshot.claude_config_dir = None;
    Ok(())
}

/// Whether moving `thread` to `folder` makes its gone worktree again
/// rather than moving it: `folder` is its own, gone, and can be made again.
fn recreates(thread: &Thread, folder: &Path) -> bool {
    thread.cwd == folder && thread.can_recreate_folder()
}

/// Whether two folders are the same, through symlinks (`/tmp` and
/// `/private/tmp`) when they exist.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || match (dunce::canonicalize(a), dunce::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no thread on screen (a headless server), a new thread takes the
    /// model of the last top-level, foreground thread the user worked in;
    /// the one on screen wins when there is one.
    #[test]
    fn a_new_thread_without_a_window_takes_the_last_used_ones_model() {
        let app = crate::plugins::registry::tests::bare_app();
        app.update(|cx| {
            let thread = |id: &str, model: &str, updated_at: u64, cx: &mut App| {
                cx.new(|_| {
                    let mut t =
                        Thread::new("/repo".into(), Some(model.into()), None, PermissionMode::Auto);
                    t.id = id.into();
                    t.updated_at = updated_at;
                    t
                })
            };
            let older = thread("older", "hal.claude:sonnet", 10, cx);
            let used = thread("used", "hal.claude:opus", 20, cx);
            let worker = thread("worker", "hal.codex:gpt", 30, cx);
            worker.update(cx, |t, _| t.init_background(true));
            let child = thread("child", "hal.codex:gpt", 40, cx);
            child.update(cx, |t, _| t.parent = Some(ThreadParent::Thread("used".into())));
            let state = get(cx);
            state.update(cx, |s, cx| {
                for t in [&older, &used, &worker, &child] {
                    s.insert_for_test(t.clone(), cx);
                }
            });
            let last = |cx: &App| state.read(cx).last_used(cx).map(|t| t.read(cx).id.clone());
            assert_eq!(last(cx).as_deref(), Some("used"));
            state.update(cx, |s, cx| s.activate(older.clone(), cx));
            assert_eq!(last(cx).as_deref(), Some("older"));
        });
    }

    #[test]
    fn a_fork_starts_without_the_originals_cost_and_tokens() {
        use crate::thread::Item;
        let mut original = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        original.total_cost = 1.5;
        original.tokens.turn(Vec::new(), 3, 10, None);
        original.turns.push(crate::tokens::TurnRecord {
            id: "turn-1".into(),
            user_item: Some(1),
            end_item: Some(3),
            provider: Some("hal.claude".into()),
            ..Default::default()
        });
        let bytes = store::encode_thread(&original.snapshot().unwrap()).unwrap();
        let mut fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
        fork.items.push(Item {
            id: 3,
            kind: ItemKind::TurnEnd { result: Default::default(), turn_cost: Some(1.5) },
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: Some("turn-1".into()),
        });
        as_fork(&mut fork, "T", 20);
        assert_ne!(fork.id, original.id);
        assert_eq!((fork.title.as_deref(), fork.total_cost), (Some("T (fork)"), 0.));
        assert!(fork.tokens.is_empty());
        assert!(fork.turns.is_empty());
        assert_eq!(fork.forked_from_item, Some(3));
        assert!(fork.items.iter().all(|i| i.turn_id.is_none()));
        assert!(fork.fork_pending);
        assert_eq!(fork.parent, Some(ThreadParent::Thread(original.id)));
        // What it inherits is read, whatever the original had read.
        assert_eq!(fork.unread_from, None);
        assert_eq!(Thread::from_snapshot(fork).unread_from(), 4);
    }

    #[test]
    fn a_fork_from_an_item_keeps_the_conversation_up_to_it() {
        use crate::thread::Item;
        let at = |at: &str| Some(ResumePoint::At { session: "s1".into(), at: at.into() });
        let user = |text: &str| ItemKind::User {
            text: text.into(),
            attachments: Vec::new(),
            sender: None,
            meta: Default::default(),
        };
        let end = || ItemKind::TurnEnd { result: Default::default(), turn_cost: None };
        let mut original = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        original.session_id = Some("s2".into());
        let items = [
            (user("one"), Some(ResumePoint::Start)),
            (end(), at("a1")),
            (user("two"), at("a1")),
            (ItemKind::Notice { text: "n".into(), error: false, divider: false }, None),
            (ItemKind::Assistant { text: "r".into(), streaming: false }, at("r2")),
            (end(), at("a2")),
        ];
        let bytes = store::encode_thread(&original.snapshot().unwrap()).unwrap();
        let mut original: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
        for (id, (kind, fork_from)) in (0..).zip(items) {
            original.items.push(Item {
                id,
                kind,
                at: None,
                fork_from,
                message: None,
                git: None,
                turn_id: None,
            });
        }
        let fork = |item: u64| {
            let bytes = serde_json::to_vec(&original).unwrap();
            let mut fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            as_fork(&mut fork, "T", 20);
            cut_at(&mut fork, item).map(|()| fork)
        };
        // Cut on its own, it drops the question its original ended on.
        let mut cut: store::ThreadSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        cut.asked = Some(1);
        cut_at(&mut cut, 1).unwrap();
        assert_eq!(cut.asked, None);
        // Through the first turn, from the session the point is in.
        let through = fork(1).unwrap();
        assert_eq!(through.items.len(), 2);
        assert_eq!(through.forked_from_item, Some(1));
        assert_eq!(through.session_id.as_deref(), Some("s1"));
        assert_eq!((through.fork_pending, through.resume_at.as_deref()), (true, Some("a1")));
        assert_eq!(through.checkpoint, at("a1"));
        // Before the second message: the same place, without it.
        let before = fork(2).unwrap();
        assert_eq!((before.items.len(), before.resume_at.as_deref()), (2, Some("a1")));
        assert_eq!(before.forked_from_item, Some(1));
        // Before the first: a new conversation.
        let fresh = fork(0).unwrap();
        assert!(fresh.items.is_empty());
        assert_eq!(fresh.forked_from_item, None);
        assert_eq!((fresh.session_id, fresh.fork_pending, fresh.checkpoint), (None, false, None));
        // Through a reply, in the middle of its turn.
        let reply = fork(4).unwrap();
        assert_eq!((reply.items.len(), reply.resume_at.as_deref()), (5, Some("r2")));
        assert_eq!(reply.forked_from_item, Some(4));
        // Not from just anywhere.
        assert!(fork(3).is_err());
        assert!(fork(9).is_err());
        // It loads as a fork, which starts its session there.
        let loaded = Thread::from_snapshot(through);
        assert_eq!(loaded.resume_at.as_deref(), Some("a1"));
    }

    #[test]
    fn a_fork_from_before_a_handover_runs_on_the_provider_that_made_it() {
        use crate::thread::{Item, PastSession};
        let at = |session: &str, at: &str| {
            Some(ResumePoint::At { session: session.into(), at: at.into() })
        };
        let end = || ItemKind::TurnEnd { result: Default::default(), turn_cost: None };
        let mut original = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        original.provider = Some("hal.codex".into());
        original.model = Some("hal.codex:gpt-5.5".into());
        original.session_id = Some("c1".into());
        original.effort = Some("ultra".into());
        original.account = Some("work".into());
        let claude_state = serde_json::json!({"config_dir": "/hal-a"});
        original.past_sessions = vec![PastSession {
            provider: "hal.claude".into(),
            model: Some("hal.claude:opus".into()),
            effort: Some("high".into()),
            session: "s1".into(),
            state: Some(claude_state.clone()),
            account: Some("main".into()),
        }];
        let bytes = store::encode_thread(&original.snapshot().unwrap()).unwrap();
        let mut original: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
        original.session_state = Some(serde_json::json!({"rollout": "/r"}));
        for (id, fork_from) in (0..).zip([at("s1", "a1"), at("c1", "b1"), Some(ResumePoint::Start)])
        {
            original.items.push(Item {
                id,
                kind: end(),
                at: None,
                fork_from,
                message: None,
                git: None,
                turn_id: None,
            });
        }
        let fork = |item: u64| {
            let bytes = serde_json::to_vec(&original).unwrap();
            let mut fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            as_fork(&mut fork, "T", 20);
            cut_at(&mut fork, item).map(|()| fork).unwrap()
        };
        // Claude's part goes back to Claude, with no handover in its past.
        let before = fork(0);
        assert_eq!(before.provider.as_deref(), Some("hal.claude"));
        assert_eq!(before.model.as_deref(), Some("hal.claude:opus"));
        assert_eq!(before.effort.as_deref(), Some("high"));
        assert_eq!(before.session_id.as_deref(), Some("s1"));
        assert!(before.past_sessions.is_empty());
        // With that session's state and account.
        assert_eq!(before.session_state, Some(claude_state));
        assert_eq!(before.account.as_deref(), Some("main"));
        // Codex's stays on Codex, with its own state.
        let after = fork(1);
        assert_eq!(after.provider.as_deref(), Some("hal.codex"));
        assert_eq!(after.session_id.as_deref(), Some("c1"));
        assert_eq!(after.past_sessions.len(), 1);
        assert_eq!(after.session_state, Some(serde_json::json!({"rollout": "/r"})));
        assert_eq!(after.account.as_deref(), Some("work"));
        // From the start: a new session, without a state.
        let fresh = fork(2);
        assert_eq!((fresh.session_id, fresh.session_state), (None, None));
        // A fork of the whole thread keeps the session and its state.
        let mut whole: store::ThreadSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        as_fork(&mut whole, "T", 20);
        assert_eq!(whole.session_state, Some(serde_json::json!({"rollout": "/r"})));
        // Loaded, the fork into Claude's part reads that session's folder.
        let folder = Thread::from_snapshot(fork(0)).snapshot().unwrap().claude_config_dir;
        assert_eq!(folder, Some(PathBuf::from("/hal-a")));
        // Handed over by an older build: the past session has no state, and
        // the snapshot names another session's folder, which mustn't stand
        // in for it.
        original.past_sessions[0].state = None;
        original.claude_config_dir = Some("/hal-current".into());
        let mut old: store::ThreadSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        as_fork(&mut old, "T", 20);
        cut_at(&mut old, 0).unwrap();
        let bytes = store::encode_thread(&Thread::from_snapshot(old).snapshot().unwrap()).unwrap();
        let saved: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((saved.claude_config_dir, saved.session_state), (None, None));
    }

    #[test]
    fn a_fork_from_the_first_message_after_a_handover_gets_the_recap() {
        use crate::thread::Item;
        let user = |text: &str| ItemKind::User {
            text: text.into(),
            attachments: Vec::new(),
            sender: None,
            meta: Default::default(),
        };
        let original = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let bytes = store::encode_thread(&original.snapshot().unwrap()).unwrap();
        let mut original: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
        let points = [
            Some(ResumePoint::Start),
            Some(ResumePoint::At { session: "s1".into(), at: "a1".into() }),
            // The first message to the new provider: no session yet.
            Some(ResumePoint::Start),
        ];
        for (id, fork_from) in (0..).zip(points) {
            original.items.push(Item {
                id,
                kind: user("m"),
                at: None,
                fork_from,
                message: None,
                git: None,
                turn_id: None,
            });
        }
        let fork = |item: u64| {
            let bytes = serde_json::to_vec(&original).unwrap();
            let mut fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            as_fork(&mut fork, "T", 20);
            cut_at(&mut fork, item).map(|()| fork).unwrap()
        };
        let after = fork(2);
        assert_eq!((after.items.len(), after.session_id), (2, None));
        assert!(after.handover_pending);
        // From the very start there's nothing to recap.
        assert!(!fork(0).handover_pending);
    }

    #[test]
    fn unreadable_threads_go_before_the_next_thread_kept() {
        // b and d had no file: dropped, so not what the others go before.
        let kept = [("a", false), ("u1", true), ("c", false), ("u2", true), ("u3", true)];
        let before = |id: &str, before: Option<&str>| Unreadable {
            id: id.into(),
            before: before.map(Into::into),
        };
        assert_eq!(
            unreadable_among(&kept),
            [before("u1", Some("c")), before("u2", Some("u3")), before("u3", None)]
        );
    }

    #[test]
    fn archived_entries_from_before_generations_get_fresh_ones() {
        let entry = |id: &str, archive_gen: u64| ArchivedEntry {
            id: id.into(),
            title: None,
            project: PathBuf::from("/p"),
            preview: String::new(),
            parent: None,
            updated_at: 1,
            archived_at: 2,
            archive_gen,

            scratch: None,
            projectless: false,
        };
        // Numbered after every generation in use and the saved counter,
        // which may be past them all (their entries deleted since).
        let mut archived = vec![entry("a", 0), entry("b", 4), entry("c", 0)];
        assert_eq!(number_archived(&mut archived, 9), (11, true));
        let gens: Vec<u64> = archived.iter().map(|a| a.archive_gen).collect();
        assert_eq!(gens, [9, 4, 10]);
        // Numbered already: kept, and nothing to save.
        assert_eq!(number_archived(&mut archived, 11), (11, false));
        let mut archived = vec![entry("a", 0)];
        assert_eq!(number_archived(&mut archived, 0), (2, true));
        assert_eq!(archived[0].archive_gen, 1);
        assert_eq!(number_archived(&mut [], 0), (1, false));
    }

    #[test]
    fn a_restore_from_another_device_leaves_the_window_alone() {
        let app = gpui::TestAppContext::single();
        let dir = std::env::temp_dir().join(format!("hal-restore-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = app.update(|cx| cx.new(|cx| AppState::new(None, Index::default(), cx)));
        app.update(|cx| {
            let start = |cx: &mut App| {
                let thread = state.update(cx, |s, cx| {
                    s.start_thread_with(dir.clone(), None, NewThread::default(), cx)
                });
                thread.update(cx, |t, _| {
                    t.push_for_test(ItemKind::Notice {
                        text: "hi".into(),
                        error: false,
                        divider: false,
                    });
                });
                thread.read(cx).id.clone()
            };
            let shown = start(cx);
            let away = start(cx);
            state.update(cx, |s, cx| s.select_thread(&shown, cx));
            let rev = state.read(cx).archive_rev();
            let generation = state.update(cx, |s, cx| s.archive_thread(&away, cx)).unwrap();
            let generation = generation.unwrap();
            assert_eq!(state.read(cx).archive_rev(), rev + 1);
            // Its project goes too; restoring brings it back.
            state.update(cx, |s, cx| s.remove_project(&dir, cx)).unwrap();
            assert!(state.read(cx).projects.is_empty());
            assert!(state.read(cx).archived_entry(&away, generation).is_some());
            let bytes = state.read(cx).archived_bytes(&away);
            assert!(bytes.is_some(), "not saved yet: read from memory");
            let mut snapshot = read_archived(&away, bytes).unwrap();
            snapshot.asked = Some(2);
            let active = state.read(cx).active.clone();
            state.update(cx, |s, cx| s.restore_archived(&away, snapshot, false, cx)).unwrap();
            let s = state.read(cx);
            assert_eq!(s.active, active, "not shown");
            assert!(s.thread(&away, cx).is_some());
            // Its question was asked before it was archived.
            assert_eq!(s.thread(&away, cx).unwrap().read(cx).asked(), None);
            assert_eq!(s.projects.len(), 1);
            // Kept through a restart, so auto-archive never puts it away again.
            let saved = s.thread(&away, cx).unwrap().read(cx).snapshot().unwrap();
            let bytes = store::encode_thread(&saved).unwrap();
            let due = |restored: Option<bool>| {
                let mut saved: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
                saved.background = true;
                saved.updated_at = 0;
                saved.restored = restored.unwrap_or(saved.restored);
                Thread::from_snapshot(saved).may_auto_archive(1, u64::MAX)
            };
            assert!(!due(None));
            assert!(due(Some(false)), "only the mark holds it back");
            assert!(s.archived_entry(&away, generation).is_none());
            // Deleting an archived thread names its generation.
            let generation =
                state.update(cx, |s, cx| s.archive_thread(&away, cx)).unwrap().unwrap();
            let wrong = state.update(cx, |s, cx| s.delete_archived(&away, generation + 1, cx));
            assert_eq!(wrong, Err(ARCHIVE_MOVED.to_owned()));
            state.update(cx, |s, cx| s.delete_archived(&away, generation, cx)).unwrap();
            // (The project's other thread was archived with it, and stays.)
            assert!(state.read(cx).archived.iter().all(|a| a.id != away));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unarchiving_takes_the_newest_copy_queued_or_in_flight() {
        let write = |id: &str, bytes: &str, seq: Option<u64>| ThreadWrite {
            id: id.into(),
            payload: store::ThreadPayload::Raw(bytes.into()),
            from: Some(0),
            seq,
        };
        // A failed v1 (batch 5) back in the queue; v2 being written (batch 6).
        let queued = [write("a", "v1", Some(5)), write("b", "b", None)];
        let in_flight = [(6, write("a", "v2", Some(6))), (6, write("c", "c", Some(6)))];
        assert_eq!(newest_copy("a", &queued, &in_flight).unwrap().raw_bytes().unwrap(), b"v2");
        assert_eq!(newest_copy("c", &queued, &in_flight).unwrap().raw_bytes().unwrap(), b"c");
        assert_eq!(newest_copy("x", &queued, &in_flight), None);
        // Archived again since: newer than anything with a place.
        let queued = [write("a", "v3", None)];
        assert_eq!(newest_copy("a", &queued, &in_flight).unwrap().raw_bytes().unwrap(), b"v3");
    }

    #[test]
    fn a_failed_archived_write_goes_back_unless_a_newer_one_is_queued() {
        let write = |bytes: &str, seq: Option<u64>| ThreadWrite {
            id: "a".into(),
            payload: store::ThreadPayload::Raw(bytes.into()),
            from: Some(0),
            seq,
        };
        let mut writes = Vec::new();
        requeue_archived(&mut writes, write("v1", Some(3)));
        assert_eq!(writes, [write("v1", Some(3))]);
        // An older failure doesn't replace it; a later one does.
        requeue_archived(&mut writes, write("v0", Some(2)));
        assert_eq!(writes, [write("v1", Some(3))]);
        requeue_archived(&mut writes, write("v2", Some(5)));
        assert_eq!(writes, [write("v2", Some(5))]);
        // Archived again since: that copy is the newest.
        let mut writes = vec![write("fresh", None)];
        requeue_archived(&mut writes, write("v2", Some(5)));
        assert_eq!(writes, [write("fresh", None)]);
    }

    #[test]
    fn unreadable_threads_keep_their_places() {
        let placed = |ids: &[&str], unreadable: &[(&str, Option<&str>)]| {
            let mut ids: Vec<String> = ids.iter().map(|&id| id.to_owned()).collect();
            let unreadable: Vec<Unreadable> = unreadable
                .iter()
                .map(|&(id, before)| Unreadable { id: id.into(), before: before.map(Into::into) })
                .collect();
            place_unreadable(&mut ids, &unreadable);
            ids
        };
        // Index: u1 a u2 u3 b u4.
        let unreadable = [("u1", Some("a")), ("u2", Some("u3")), ("u3", Some("b")), ("u4", None)];
        assert_eq!(placed(&["a", "b"], &unreadable), ["u1", "a", "u2", "u3", "b", "u4"]);
        // A new thread first, the others moved around.
        assert_eq!(placed(&["n", "b", "a"], &unreadable), ["n", "u2", "u3", "b", "u1", "a", "u4"]);
        // The ones they were before are gone: last, in their order.
        assert_eq!(placed(&["c"], &unreadable), ["c", "u1", "u2", "u3", "u4"]);
        assert_eq!(placed(&[], &[("u1", Some("x")), ("u2", Some("y"))]), ["u1", "u2"]);
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn moving_clamps_to_the_end() {
        let mut items = vec!['a', 'b', 'c', 'd'];
        assert!(move_to(&mut items, 0, 2));
        assert_eq!(items, ['b', 'c', 'a', 'd']);
        assert!(move_to(&mut items, 3, 0));
        assert_eq!(items, ['d', 'b', 'c', 'a']);
        assert!(move_to(&mut items, 1, 99));
        assert_eq!(items, ['d', 'c', 'a', 'b']);
        assert!(!move_to(&mut items, 3, 99));
        assert!(!move_to(&mut items, 9, 0));
        assert_eq!(items, ['d', 'c', 'a', 'b']);
    }

    #[test]
    fn subthreads_in_its_folder_move_with_it() {
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let threads = [
            ("kid", Some("top"), a),
            ("top", None, a),
            ("elsewhere", Some("top"), b),
            ("grandkid", Some("kid"), a),
            ("other", None, a),
            ("under-elsewhere", Some("elsewhere"), a),
        ];
        assert_eq!(moving_together("top", &threads), [0, 1, 3]);
        assert_eq!(moving_together("kid", &threads), [0, 3]);
        assert_eq!(moving_together("other", &threads), [4]);
        assert!(moving_together("gone", &threads).is_empty());
    }

    #[test]
    fn children_keep_their_parents_rules() {
        let mut deny = vec!["Bash(rm:*)".to_owned()];
        inherit(&mut deny, &["Bash(git push:*)".to_owned(), "Bash(rm:*)".to_owned()]);
        assert_eq!(deny, ["Bash(rm:*)", "Bash(git push:*)"]);
    }

    #[test]
    fn worktree_belongs_to_its_main_checkout() {
        let tmp = std::env::temp_dir().join(format!("hal-wt-{}", uuid::Uuid::new_v4()));
        let main = tmp.join("repo");
        std::fs::create_dir_all(main.join("sub")).unwrap();
        git(&main, &["init", "-q"]);
        git(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        let wt = main.join(".hal/worktrees/w");
        git(&main, &["worktree", "add", "-q", "-b", "w", wt.to_str().unwrap()]);
        let main_c = dunce::canonicalize(&main).unwrap();

        assert_eq!(worktree_project_candidates(&wt), vec![main_c.clone()]);
        assert_eq!(
            worktree_project_candidates(&wt.join("sub")),
            vec![main_c.join("sub"), main_c.clone()]
        );
        // The main checkout and folders outside git aren't worktrees.
        assert!(worktree_project_candidates(&main).is_empty());
        assert!(worktree_project_candidates(&main.join("sub")).is_empty());
        assert!(same_path(&main, &main_c));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The project a role comes from is the one the thread is filed under:
    /// with /repo and /repo/sub both open, a named worktree started from
    /// /repo/sub goes to /repo, a thread in /repo/sub to /repo/sub, a new
    /// folder to the project it makes, the scratch root to none.
    #[test]
    fn a_role_comes_from_the_project_the_thread_is_filed_under() {
        let tmp = std::env::temp_dir().join(format!("hal-role-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("repo/sub")).unwrap();
        std::fs::create_dir_all(tmp.join("other")).unwrap();
        git(&tmp.join("repo"), &["init", "-q"]);
        let tmp = dunce::canonicalize(&tmp).unwrap();
        let (main, sub, other) = (tmp.join("repo"), tmp.join("repo/sub"), tmp.join("other"));
        let projects = [main.clone(), sub.clone()];
        let placed = place(sub.clone(), &projects);
        assert_eq!(role_project(Some(&placed), None, &projects), Some(sub.clone()));
        let worktree_main = crate::git::checkout(&sub).and_then(|c| c.main);
        assert_eq!(worktree_main.as_deref(), Some(main.as_path()));
        assert_eq!(role_project(Some(&placed), worktree_main, &projects), Some(main));
        let placed = place(other.clone(), &projects);
        assert_eq!(role_project(Some(&placed), None, &projects), Some(other));
        let scratch = place(crate::scratch::root().join(crate::scratch::new_id()), &projects);
        assert_eq!(role_project(Some(&scratch), None, &projects), None);
        drop(std::fs::remove_dir_all(&tmp));
    }

    #[test]
    fn a_gone_worktree_leads_back_to_its_repository() {
        let tmp = std::env::temp_dir().join(format!("hal-gone-{}", uuid::Uuid::new_v4()));
        let main = tmp.join("repo");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q"]);
        let gone = main.join(".claude/worktrees/merged");
        let elsewhere = tmp.join("other");

        // Its repository, not a project named after the dead folder.
        assert_eq!(live_folder(gone.clone(), Some(&elsewhere)), main);
        assert_eq!(live_folder(gone.join("sub"), None), main);
        assert_eq!(gone_worktree_main(&gone), Some(main.clone()));
        assert_eq!(gone_worktree_main(&gone.join("sub")), Some(main.clone()));
        // Folders that are there stay; gone ones outside git take the fallback.
        assert_eq!(live_folder(main.clone(), Some(&elsewhere)), main);
        let outside = std::env::temp_dir().join(format!("hal-none-{}/x", uuid::Uuid::new_v4()));
        assert_eq!(live_folder(outside.clone(), Some(&elsewhere)), elsewhere);
        assert_eq!(live_folder(outside.clone(), None), std::env::temp_dir());
        assert_eq!(gone_worktree_main(&outside), None);
        assert_eq!(gone_worktree_main(&main.join(".hal/worktrees/merged/sub")), Some(main.clone()));
        assert_eq!(gone_worktree_main(&main.join("gone")), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_import_from_a_gone_folder_carries_on_elsewhere() {
        let tmp = std::env::temp_dir().join(format!("hal-import-{}", uuid::Uuid::new_v4()));
        let here = tmp.join("here");
        let project = tmp.join("project");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let gone = tmp.join("gone");

        // Still there: no note.
        assert_eq!(
            carry_on_folder(&here, Some(&project), None),
            Ok(ImportFolder { cwd: Some(here.clone()), project: None, note: None })
        );
        // Gone: its project, then the fallback, saying so.
        let moved = carry_on_folder(&gone, Some(&project), Some(&here)).unwrap();
        assert_eq!(moved.cwd, Some(project));
        assert!(moved.note.is_some_and(|n| n.contains(&*gone.to_string_lossy())));
        assert_eq!(carry_on_folder(&gone, Some(&gone), Some(&here)).unwrap().cwd, Some(here));
        // Nothing left to carry on in.
        assert_eq!(
            carry_on_folder(&gone, None, Some(&tmp.join("also-gone"))),
            Err(format!("{} is gone, and there's no folder to carry on in.", gone.display()))
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[cfg_attr(windows, ignore = "assumes POSIX paths, symlinks or the Mac's modifiers (#531)")]
    fn a_move_folder_is_tidied() {
        assert_eq!(
            move_folder(Path::new("rel/dir")),
            Err("Use a full path (rel/dir isn't one).".to_owned())
        );
        assert_eq!(move_folder(Path::new("/a/./b/")), Ok(PathBuf::from("/a/b")));
        // `..` is resolved on the disk, so the folder before it must be there.
        let tmp = dunce::canonicalize(std::env::temp_dir()).unwrap();
        let dir = tmp.join(format!("hal-move-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(move_folder(&dir.join("sub/..")), Ok(dir.clone()));
        assert!(move_folder(&dir.join("gone/..")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_resolve(
        inputs: ParentlessInputs<'_>,
        available_providers: &[&str],
    ) -> ResolvedDefaults {
        let is_available = |id: &str| available_providers.contains(&id);
        let first_for = |id: &str| {
            if !is_available(id) {
                return None;
            }
            match id {
                "hal.claude" => Some("hal.claude:claude-opus-5-5".to_owned()),
                "hal.codex" => Some("hal.codex:gpt-5.4".to_owned()),
                "hal.antigravity" => Some("hal.antigravity:gemini-pro".to_owned()),
                "hal.local" => Some("hal.local:qwen3".to_owned()),
                _ => None,
            }
        };
        let first_any = || available_providers.first().and_then(|id| first_for(id));
        let effort_levels_of = |model: &str| -> Option<Vec<String>> {
            match model {
                "hal.claude:claude-opus-5-5" => {
                    Some(["low", "medium", "high", "max"].map(str::to_owned).to_vec())
                }
                "hal.claude:claude-sonnet-4-6" => {
                    Some(["low", "medium", "high"].map(str::to_owned).to_vec())
                }
                "hal.claude:claude-haiku-5-5" => Some(Vec::new()),
                "hal.codex:gpt-5.4" => {
                    Some(["low", "medium", "high", "xhigh"].map(str::to_owned).to_vec())
                }
                "hal.antigravity:gemini-pro" => Some(["low", "high"].map(str::to_owned).to_vec()),
                "hal.local:qwen3" => Some(["thinking", "quick"].map(str::to_owned).to_vec()),
                _ => None,
            }
        };
        resolve_parentless_thread(inputs, is_available, first_for, first_any, effort_levels_of)
    }

    fn inputs(project: &crate::settings::ProjectSettings) -> ParentlessInputs<'_> {
        ParentlessInputs {
            project,
            global_model: None,
            global_effort: None,
            global_mode: PermissionMode::Auto,
            active_model: None,
            active_effort: None,
            explicit_model: None,
            explicit_effort: None,
            explicit_mode: None,
        }
    }

    #[test]
    fn project_defaults_override_focused_thread_from_another_project() {
        let proj_b = crate::settings::ProjectSettings {
            provider: Some("hal.codex".into()),
            model: Some("hal.codex:gpt-5.4".into()),
            effort: Some("xhigh".into()),
            ..Default::default()
        };
        // Project A's Claude/medium thread is focused; Project B gets Codex/gpt-5.4/xhigh.
        let r = test_resolve(
            ParentlessInputs {
                global_model: Some("hal.claude:claude-sonnet-4-6".into()),
                global_effort: Some("low".into()),
                active_model: Some("hal.claude:claude-opus-5-5".into()),
                active_effort: Some("medium".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.codex"));
        assert_eq!(r.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(r.effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn project_provider_only_uses_providers_default_model_without_leaking_focused_effort() {
        let proj_b = crate::settings::ProjectSettings {
            provider: Some("hal.codex".into()),
            ..Default::default()
        };
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.claude:claude-opus-5-5".into()),
                active_effort: Some("max".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.codex"));
        assert_eq!(r.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(r.effort, None, "must not inherit focused thread's effort");
    }

    #[test]
    fn explicit_launch_options_win_per_field_over_project_defaults() {
        let proj_b = crate::settings::ProjectSettings {
            provider: Some("hal.codex".into()),
            model: Some("hal.codex:gpt-5.4".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        // Explicit model overrides model/provider; omitted effort keeps project effort.
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.antigravity:gemini-pro".into()),
                active_effort: Some("low".into()),
                explicit_model: Some("hal.claude:claude-sonnet-4-6".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.codex", "hal.antigravity"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.claude"));
        assert_eq!(r.model.as_deref(), Some("hal.claude:claude-sonnet-4-6"));
        assert_eq!(r.effort.as_deref(), Some("high"));

        // Explicit effort overrides effort; omitted model keeps project model/provider.
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.claude:claude-opus-5-5".into()),
                active_effort: Some("low".into()),
                explicit_effort: Some("medium".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.codex"));
        assert_eq!(r.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(r.effort.as_deref(), Some("medium"));

        // Explicit model with no effort support drops incompatible project effort.
        let r = test_resolve(
            ParentlessInputs {
                explicit_model: Some("hal.claude:claude-haiku-5-5".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.model.as_deref(), Some("hal.claude:claude-haiku-5-5"));
        assert_eq!(r.effort, None);
    }

    #[test]
    fn unavailable_project_provider_falls_back_to_global_then_first_available_never_focused() {
        let proj_b = crate::settings::ProjectSettings {
            provider: Some("hal.codex".into()),
            model: Some("hal.codex:gpt-5.4".into()),
            effort: Some("xhigh".into()),
            ..Default::default()
        };
        // Codex unavailable; global is Claude Sonnet / medium; focused is Antigravity / low.
        // Must fall back to global Sonnet (NOT focused Antigravity), and xhigh (unsupported by
        // Sonnet) falls back to global medium!
        let r = test_resolve(
            ParentlessInputs {
                global_model: Some("hal.claude:claude-sonnet-4-6".into()),
                global_effort: Some("medium".into()),
                active_model: Some("hal.antigravity:gemini-pro".into()),
                active_effort: Some("low".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.antigravity"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.claude"));
        assert_eq!(r.model.as_deref(), Some("hal.claude:claude-sonnet-4-6"));
        assert_eq!(r.effort.as_deref(), Some("medium"));

        // Global unset; Codex unavailable; Antigravity focused; Claude is first available.
        // Must fall back to first available (Claude Opus), NOT focused Antigravity, and drop
        // unsupported xhigh effort cleanly.
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.antigravity:gemini-pro".into()),
                active_effort: Some("low".into()),
                ..inputs(&proj_b)
            },
            &["hal.claude", "hal.antigravity"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.claude"));
        assert_eq!(r.model.as_deref(), Some("hal.claude:claude-opus-5-5"));
        assert_eq!(r.effort, None);

        // If project effort IS supported by the fallback model, keep it.
        let proj_high = crate::settings::ProjectSettings {
            provider: Some("hal.codex".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.antigravity:gemini-pro".into()),
                active_effort: Some("low".into()),
                ..inputs(&proj_high)
            },
            &["hal.claude", "hal.antigravity"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.claude"));
        assert_eq!(r.effort.as_deref(), Some("high"));
    }

    #[test]
    fn unset_project_follows_global_and_current_thread_carry_over() {
        let unset = crate::settings::ProjectSettings::default();
        // Global unset -> carries over focused thread's model and effort.
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.codex:gpt-5.4".into()),
                active_effort: Some("high".into()),
                ..inputs(&unset)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.provider.as_deref(), Some("hal.codex"));
        assert_eq!(r.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(r.effort.as_deref(), Some("high"));

        // Project sets ONLY effort -> inherits global/focused model + project effort.
        let effort_only =
            crate::settings::ProjectSettings { effort: Some("low".into()), ..Default::default() };
        let r = test_resolve(
            ParentlessInputs {
                active_model: Some("hal.codex:gpt-5.4".into()),
                active_effort: Some("high".into()),
                ..inputs(&effort_only)
            },
            &["hal.claude", "hal.codex"],
        );
        assert_eq!(r.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(r.effort.as_deref(), Some("low"));
    }

    /// The remote thread the user was in before a restart in place stays
    /// the active one: with a local project open and no local thread saved
    /// as active, no new local thread takes its place, now or once what
    /// opening the project defers has run.
    #[test]
    fn a_restart_in_place_keeps_a_remote_active_thread_over_a_local_project() {
        let app = gpui::TestAppContext::single();
        let project =
            std::env::temp_dir().join(format!("hal-remote-active-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&project).unwrap();
        let index = Index {
            projects: vec![store::ProjectEntry {
                path: project.clone(),
                threads: Vec::new(),
                icon: None,
                pinned: Vec::new(),
            }],
            ..Index::default()
        };
        let remote = "remote:0123456789abcdef:t-1".to_owned();
        let state =
            app.update(|cx| cx.new(|cx| AppState::new_with(None, index, Some(remote.clone()), cx)));
        app.run_until_parked();
        app.update(|cx| {
            let state = state.read(cx);
            assert_eq!(state.active_id(cx).as_deref(), Some(remote.as_str()));
            assert!(state.active.is_none(), "no new local thread opened for it");
        });
        std::fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn child_inherits_parent_over_project_defaults_and_untouched_move_applies_defaults() {
        let app = gpui::TestAppContext::single();
        let tmp = std::env::temp_dir().join(format!("hal-multi-{}", uuid::Uuid::new_v4()));
        let proj_a = tmp.join("alpha");
        let proj_b = tmp.join("beta");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, Index::default(), cx));
            // Create parent in proj_a with explicit Codex/high.
            let parent = state.update(cx, |s, cx| {
                s.start_thread_with(
                    proj_a.clone(),
                    None,
                    NewThread {
                        model: Some("hal.codex:gpt-5.4".into()),
                        effort: Some("high".into()),
                        ..Default::default()
                    },
                    cx,
                )
            });
            let parent_id = parent.read(cx).id.clone();

            // Child with parent created in proj_b inherits parent's Codex/high.
            let child = state.update(cx, |s, cx| {
                s.start_thread_with(
                    proj_b.clone(),
                    None,
                    NewThread {
                        parent: Some(ThreadParent::Thread(parent_id.clone())),
                        ..Default::default()
                    },
                    cx,
                )
            });
            assert_eq!(child.read(cx).provider.as_deref(), Some("hal.codex"));
            assert_eq!(child.read(cx).model.as_deref(), Some("hal.codex:gpt-5.4"));
            assert_eq!(child.read(cx).effort.as_deref(), Some("high"));

            // Child with explicit effort override keeps parent's model/provider and overrides effort.
            let child_override = state.update(cx, |s, cx| {
                s.start_thread_with(
                    proj_b.clone(),
                    None,
                    NewThread {
                        effort: Some("low".into()),
                        parent: Some(ThreadParent::Thread(parent_id)),
                        ..Default::default()
                    },
                    cx,
                )
            });
            assert_eq!(child_override.read(cx).model.as_deref(), Some("hal.codex:gpt-5.4"));
            assert_eq!(child_override.read(cx).effort.as_deref(), Some("low"));

            // Untouched thread applies defaults; started thread ignores apply_project_defaults.
            let fresh = cx.new(|_| {
                Thread::new(
                    proj_a.clone(),
                    Some("hal.claude:claude-opus-5-5".into()),
                    Some("medium".into()),
                    PermissionMode::Auto,
                )
            });
            assert!(fresh.read(cx).is_untouched());
            fresh.update(cx, |t, cx| {
                t.apply_project_defaults(
                    Some("hal.codex".into()),
                    Some("hal.codex:gpt-5.4".into()),
                    Some("high".into()),
                    true,
                    true,
                    cx,
                );
            });
            assert_eq!(fresh.read(cx).provider.as_deref(), Some("hal.codex"));
            assert_eq!(fresh.read(cx).model.as_deref(), Some("hal.codex:gpt-5.4"));
            assert_eq!(fresh.read(cx).effort.as_deref(), Some("high"));

            // Started thread is NOT untouched, so apply_project_defaults is a no-op.
            fresh.update(cx, |t, _| {
                t.session_id = Some("sess-1".into());
            });
            assert!(!fresh.read(cx).is_untouched());
            fresh.update(cx, |t, cx| {
                t.apply_project_defaults(
                    Some("hal.claude".into()),
                    Some("hal.claude:claude-sonnet-4-6".into()),
                    Some("low".into()),
                    true,
                    true,
                    cx,
                );
            });
            assert_eq!(fresh.read(cx).model.as_deref(), Some("hal.codex:gpt-5.4"));
            assert_eq!(fresh.read(cx).effort.as_deref(), Some("high"));
        });

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn project_root_in_memory_resolves_exact_worktree_nested_and_symlink_without_git() {
        let tmp = std::env::temp_dir().join(format!("hal-inmem-{}", uuid::Uuid::new_v4()));
        let outer = tmp.join("workspace");
        let inner = outer.join("service");
        let worktree = inner.join(".hal/worktrees/feat-1");
        #[cfg(unix)]
        let link = tmp.join("service-link");
        std::fs::create_dir_all(&worktree).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&inner, &link).unwrap();

        let projects = [outer.as_path(), inner.as_path()];
        assert_eq!(project_root_from_paths(&inner, projects.iter().copied()), inner);
        assert_eq!(project_root_from_paths(&worktree, projects.iter().copied()), inner);
        assert_eq!(project_root_from_paths(&outer.join("other"), projects.iter().copied()), outer);
        #[cfg(unix)]
        assert_eq!(
            project_root_from_paths(&link.join(".hal/worktrees/feat-1"), projects.iter().copied()),
            inner
        );
        let outside = tmp.join("unrelated");
        assert_eq!(project_root_from_paths(&outside, projects.iter().copied()), outside);

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn background_mode_inherits_to_subthreads_skips_unseen_and_clears_on_fork() {
        let tmp = std::env::temp_dir().join(format!("hal-bg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, Index::default(), cx));
            let parent = state.update(cx, |s, cx| {
                s.start_thread_with(
                    tmp.clone(),
                    None,
                    NewThread { background: true, ..Default::default() },
                    cx,
                )
            });
            assert!(parent.read(cx).background());
            let parent_id = parent.read(cx).id.clone();

            // An empty parentless background thread is neither reused by ⌘N
            // (`new_thread_in`) nor dropped on save (`collect_save`).
            let project_ix = 0;
            let reused = state.update(cx, |s, cx| s.new_thread_in(project_ix, None, &[], cx));
            assert_ne!(reused.read(cx).id, parent_id);
            assert!(!reused.read(cx).background());
            let batch = state.update(cx, |s, cx| s.collect_save(false, &[], cx));
            assert!(
                batch.threads.iter().any(|w| w.id == parent_id),
                "empty parentless background thread must be kept on save"
            );

            // Child inherits background mode from a background parent.
            let child = state.update(cx, |s, cx| {
                s.start_thread_with(
                    tmp.clone(),
                    None,
                    NewThread {
                        parent: Some(ThreadParent::Thread(parent_id.clone())),
                        reports_to: Some(parent_id.clone()),
                        ..Default::default()
                    },
                    cx,
                )
            });
            assert!(child.read(cx).background());
            // A background worker is told who it works for; a parentless
            // background thread (a script's) and a foreground one aren't.
            let note = child.read(cx).worker_prompt().unwrap();
            assert!(note.contains(&format!("hal thread send {parent_id}")), "{note}");
            assert_eq!(parent.read(cx).worker_prompt(), None);
            // Saved and loaded, it still works for its parent.
            let bytes = store::encode_thread(&child.read(cx).snapshot().unwrap()).unwrap();
            let child_fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(child_fork.reports_to.as_deref(), Some(parent_id.as_str()));
            // It may hear back from the computers it wrote to, after a
            // restart too; its fork wrote to none.
            child.update(cx, |t, cx| t.allow_replies_from("0123456789abcdef", cx));
            let bytes = store::encode_thread(&child.read(cx).snapshot().unwrap()).unwrap();
            let mut child_fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(child_fork.reply_from, ["0123456789abcdef"]);
            // Its fork is the user's own thread.
            as_fork(&mut child_fork, "Child", 123);
            assert_eq!(child_fork.reports_to, None);
            assert!(child_fork.reply_from.is_empty());

            // `mark_unseen` skips background threads and marks foreground ones.
            let child_id = child.read(cx).id.clone();
            state.update(cx, |s, cx| s.mark_unseen(&child_id, cx));
            assert!(!child.read(cx).finished_unseen());

            child.update(cx, |t, cx| t.set_background(false, cx));
            state.update(cx, |s, cx| s.mark_unseen(&child_id, cx));
            assert!(child.read(cx).finished_unseen());
            // In the foreground its next session talks to the user again.
            assert_eq!(child.read(cx).worker_prompt(), None);

            // Forking a background thread produces a foreground fork.
            let bytes = store::encode_thread(&parent.read(cx).snapshot().unwrap()).unwrap();
            let mut fork: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            assert!(fork.background);
            fork.asked = Some(5);
            fork.restored = true;
            as_fork(&mut fork, "Worker", 123);
            assert!(!fork.background);
            assert!(!fork.restored);
            assert!(!fork.finished_unseen);
            // The question was the original's to ask.
            assert_eq!(fork.asked, None);

            // Archiving an empty background thread keeps an archive entry so it can be restored.
            let empty_bg = state.update(cx, |s, cx| {
                s.start_thread_with(
                    tmp.clone(),
                    None,
                    NewThread {
                        title: Some("Standby worker".into()),
                        instructions: Some("Stay quiet".into()),
                        background: true,
                        ..Default::default()
                    },
                    cx,
                )
            });
            let empty_bg_id = empty_bg.read(cx).id.clone();
            state.update(cx, |s, cx| s.archive_thread(&empty_bg_id, cx)).unwrap();
            assert!(
                state.read(cx).archived.iter().any(|a| a.id == empty_bg_id),
                "empty background thread must create an archive entry"
            );
            let restored = state.update(cx, |s, cx| s.unarchive_thread(&empty_bg_id, cx)).unwrap();
            assert_eq!(restored.read(cx).id, empty_bg_id);
            assert_eq!(restored.read(cx).title.as_deref(), Some("Standby worker"));
            assert_eq!(restored.read(cx).instructions.as_deref(), Some("Stay quiet"));
            assert!(restored.read(cx).background());
        });

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn thread_env_is_kept_and_forks_take_it() {
        let tmp = std::env::temp_dir().join(format!("hal-thread-env-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let env = BTreeMap::from([("EXAMPLE_FLAG".to_owned(), "1".to_owned())]);

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, Index::default(), cx));
            let parent = state.update(cx, |s, cx| {
                s.start_thread_with(
                    tmp.clone(),
                    None,
                    NewThread { env: env.clone(), ..Default::default() },
                    cx,
                )
            });
            assert_eq!(parent.read(cx).env, env);
            parent.update(cx, |t, _| t.session_id = Some("sess-parent".into()));

            // Saved and restored with the thread.
            let bytes = store::encode_thread(&parent.read(cx).snapshot().unwrap()).unwrap();
            let snapshot: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(snapshot.env, env);
            assert_eq!(Thread::from_snapshot(snapshot).env, env);

            // A fork resumes the same conversation, so it keeps the flags.
            let parent_id = parent.read(cx).id.clone();
            let fork = state.update(cx, |s, cx| s.fork_thread(&parent_id, false, cx)).unwrap();
            assert_eq!(fork.read(cx).env, env);

            // Cleared, it's saved without one.
            parent.update(cx, |t, cx| t.set_env(BTreeMap::new(), cx)).unwrap();
            let bytes = store::encode_thread(&parent.read(cx).snapshot().unwrap()).unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(json.get("env").is_none());
        });

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn forked_thread_is_persisted_on_ordinary_debounced_save() {
        let tmp = std::env::temp_dir().join(format!("hal-fork-dirty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, Index::default(), cx));
            let parent = state.update(cx, |s, cx| {
                s.start_thread_with(tmp.clone(), None, NewThread::default(), cx)
            });
            parent.update(cx, |t, _| {
                t.session_id = Some("sess-parent".into());
            });
            let parent_id = parent.read(cx).id.clone();

            // Fork without activating so the fork is non-active and not in `keep`.
            let fork = state.update(cx, |s, cx| s.fork_thread(&parent_id, false, cx)).unwrap();
            let fork_id = fork.read(cx).id.clone();
            assert_ne!(state.read(cx).active_local_id(cx).as_deref(), Some(fork_id.as_str()));

            // Ordinary debounced save (`all = false`, `keep = &[]`) must include
            // the fork in BOTH `batch.threads` and the encoded `index`.
            let batch = state.update(cx, |s, cx| s.collect_save(false, &[], cx));
            assert!(
                batch.threads.iter().any(|w| w.id == fork_id),
                "forked thread must be written in batch.threads on ordinary debounced save"
            );
            let index: Index = serde_json::from_slice(
                batch.index.as_deref().expect("encoded index must be present"),
            )
            .unwrap();
            assert!(
                index.projects.iter().any(|p| p.threads.contains(&fork_id)),
                "forked thread must be listed in encoded index"
            );
        });

        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

#[cfg(test)]
mod scratch_tests {
    use super::*;
    use crate::scratch;

    /// A state with nothing restored.
    fn fresh(app: &gpui::TestAppContext) -> Entity<AppState> {
        app.update(|cx| cx.new(|cx| AppState::new_with(None, Index::default(), None, cx)))
    }

    /// Pretend the next save went through: what it wrote is on disk.
    fn saved(state: &Entity<AppState>, app: &gpui::TestAppContext) -> Index {
        let index = app.update(|cx| {
            state.update(cx, |s, cx| {
                let batch = s.collect_save(false, &[], cx);
                s.batch_done(batch.seq(), Ok(()), cx);
                serde_json::from_slice::<Index>(&batch.index.unwrap()).unwrap()
            })
        });
        app.run_until_parked();
        index
    }

    /// A new conversation with no project, its folder made.
    fn chat(state: &Entity<AppState>, app: &gpui::TestAppContext) -> Entity<Thread> {
        let before = app.update(|cx| state.read(cx).projectless.threads.len());
        app.update(|cx| state.update(cx, |s, cx| s.new_projectless_thread(&[], cx)));
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.projectless.threads.len(), before + 1);
            s.projectless.threads[0].clone()
        })
    }

    /// Give `thread` a conversation, so it's kept, archived and forkable.
    fn touch(thread: &Entity<Thread>, app: &gpui::TestAppContext) {
        app.update(|cx| {
            thread.update(cx, |t, _| {
                t.push_for_test(ItemKind::Notice {
                    text: "hi".into(),
                    error: false,
                    divider: false,
                });
                t.session_id = Some("sess".into());
            });
        });
    }

    #[test]
    fn a_projectless_chat_works_in_its_own_folder_never_the_root() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        let thread = chat(&state, &app);
        let folder = app.update(|cx| {
            let t = thread.read(cx);
            let id = t.scratch.clone().expect("a scratch id");
            let folder = scratch::folder(&id).unwrap();
            assert_eq!(t.cwd, folder);
            assert!(t.scratch_ready && t.may_start_here());
            assert_eq!(state.read(cx).active.as_ref(), Some(&thread));
            // No project, and the root is no project's folder.
            assert!(state.read(cx).project_paths().is_empty());
            assert_eq!(scratch::place(&t.cwd), scratch::Place::Folder(id));
            folder
        });
        assert!(folder.is_dir(), "made before the thread shows");
        // ⌘N again reuses the untouched one rather than making a folder.
        app.update(|cx| state.update(cx, |s, cx| s.new_thread(None, cx)));
        app.run_until_parked();
        app.update(|cx| assert_eq!(state.read(cx).projectless.threads.len(), 1));

        // Asked for the root (or anything else in it): a chat of its own.
        let other = app.update(|cx| {
            state.update(cx, |s, cx| {
                s.start_thread_with(scratch::root(), None, NewThread::default(), cx)
            })
        });
        app.run_until_parked();
        app.update(|cx| {
            let (o, t) = (other.read(cx), thread.read(cx));
            assert_ne!(o.scratch, t.scratch);
            assert_ne!(o.cwd, scratch::root());
            assert!(o.scratch_folder().is_some() && o.may_start_here());
            assert!(state.read(cx).projectless.threads.contains(&other));
            assert!(state.read(cx).project_paths().is_empty(), "never a project");
        });

        // A subthread in a chat's folder shares it.
        let (parent_id, folder) =
            app.update(|cx| (thread.read(cx).id.clone(), thread.read(cx).cwd.clone()));
        let child = app.update(|cx| {
            state.update(cx, |s, cx| {
                let setup = NewThread {
                    parent: Some(ThreadParent::Thread(parent_id)),
                    ..Default::default()
                };
                s.start_thread_with(folder.clone(), None, setup, cx)
            })
        });
        app.update(|cx| {
            assert_eq!(child.read(cx).scratch, thread.read(cx).scratch);
            assert!(state.read(cx).projectless.threads.contains(&child));
            assert!(state.read(cx).project_paths().is_empty());
        });
    }

    /// A thread whose worktree is gone "moves" to that same folder to make
    /// it again; once that's settled, the same move is refused again.
    #[test]
    fn moving_to_its_own_gone_worktree_makes_it_again() {
        use crate::folder_gone::{Options, testing};
        let (_dir, main) = testing::repo();
        let gone = testing::removed_worktree(&main, "fix");
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        // The launch chat is up first: a new thread asked for while it's
        // made would find the user gone elsewhere.
        app.run_until_parked();
        app.update(|cx| state.update(cx, |s, cx| s.new_thread(Some(main.clone()), cx)));
        app.run_until_parked();
        let thread = app.update(|cx| state.read(cx).projects[0].threads[0].clone());
        let id = app.update(|cx| {
            thread.update(cx, |t, cx| {
                t.cwd.clone_from(&gone);
                let options = Options {
                    recreate: Some((main.clone(), "fix".into())),
                    elsewhere: Some(main.clone()),
                };
                t.offer_folder_choices_for_test(options, cx);
                t.id.clone()
            })
        });
        app.update(|cx| {
            let (movers, folder) = state.read(cx).check_move(&id, &gone, cx).unwrap();
            assert_eq!(movers, std::slice::from_ref(&thread));
            assert_eq!(folder, gone);
            state.update(cx, |s, cx| s.move_thread_to_folder(&id, &gone, cx)).unwrap();
            let t = thread.read(cx);
            assert!(!t.can_recreate_folder() && t.has_pending_dispatch(), "git is making it");
            assert_eq!(t.cwd, gone);
            assert!(state.read(cx).check_move(&id, &gone, cx).is_err());
        });
        app.run_until_parked();
        assert!(gone.is_dir());
        app.update(|cx| assert!(state.read(cx).check_move(&id, &gone, cx).is_err()));
    }

    #[test]
    fn a_session_never_starts_in_the_root_or_an_unmade_folder() {
        let id = scratch::new_id();
        let mut t = Thread::new(scratch::root(), None, None, PermissionMode::Auto);
        assert!(!t.may_start_here(), "the root");
        t.cwd = scratch::folder(&id).unwrap();
        assert!(!t.may_start_here(), "a folder it doesn't hold");
        t.scratch = Some(id);
        assert!(!t.may_start_here(), "not made yet");
        t.scratch_ready = true;
        assert!(t.may_start_here());
        assert!(t.can_move_to(&scratch::root()).is_err(), "never moved into the root");
    }

    /// Create → a file → fork → archive the fork → move the parent → delete
    /// the parent → restart → delete the fork: the folder and its file stay
    /// until the last thread holding it is deleted and saved.
    #[test]
    fn the_folder_goes_only_with_its_last_holder() {
        let app = gpui::TestAppContext::single();
        let project = std::env::temp_dir().join(format!("hal-scratch-move-{}", scratch::new_id()));
        std::fs::create_dir_all(&project).unwrap();
        let state = fresh(&app);
        let parent = chat(&state, &app);
        touch(&parent, &app);
        let (pid, sid, folder) = app.update(|cx| {
            let p = parent.read(cx);
            (p.id.clone(), p.scratch.clone().unwrap(), p.cwd.clone())
        });
        std::fs::write(folder.join("notes.md"), "kept").unwrap();

        let fork = app.update(|cx| state.update(cx, |s, cx| s.fork_thread(&pid, false, cx)));
        let fork = fork.unwrap();
        let fid = app.update(|cx| fork.read(cx).id.clone());
        app.update(|cx| {
            assert_eq!(fork.read(cx).scratch.as_deref(), Some(sid.as_str()));
            assert!(state.read(cx).projectless.threads.contains(&fork));
        });
        app.update(|cx| state.update(cx, |s, cx| s.archive_thread(&fid, cx))).unwrap();
        app.update(|cx| {
            let entry = state.read(cx).archived.iter().find(|a| a.id == fid).cloned().unwrap();
            assert!(entry.projectless && entry.project.as_os_str().is_empty());
            assert_eq!(entry.scratch.as_deref(), Some(sid.as_str()));
        });

        let to = move_folder(&project).unwrap();
        app.update(|cx| state.update(cx, |s, cx| s.move_thread_to_folder(&pid, &to, cx))).unwrap();
        app.update(|cx| {
            let s = state.read(cx);
            assert!(!s.projectless.threads.contains(&parent));
            assert_eq!(parent.read(cx).scratch.as_deref(), Some(sid.as_str()), "kept on a move");
            assert_eq!(parent.read(cx).scratch_folder(), None);
        });

        app.update(|cx| state.update(cx, |s, cx| s.delete_thread(&pid, cx)));
        let index = saved(&state, &app);
        assert!(index.scratch_reclaim.is_empty(), "the archived fork holds it");
        assert_eq!(std::fs::read_to_string(folder.join("notes.md")).unwrap(), "kept");

        // Restarted (on what was saved): the fork is still archived.
        let state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        app.run_until_parked();
        assert!(folder.join("notes.md").exists());
        app.update(|cx| state.update(cx, |s, cx| s.delete_thread(&fid, cx)));
        // Not before the deletion is saved...
        app.run_until_parked();
        assert!(folder.exists());
        let index = saved(&state, &app);
        // ...and then it goes, and the index forgets it.
        assert!(!folder.exists());
        assert_eq!(index.scratch_reclaim, std::slice::from_ref(&sid));
        let index = saved(&state, &app);
        assert!(index.scratch_reclaim.is_empty());
        std::fs::remove_dir_all(&project).ok();
    }

    /// A removal cut short (the app quit before it ran) runs at the next
    /// launch, unless a thread holds the folder again.
    #[test]
    fn a_removal_cut_short_runs_at_the_next_launch() {
        let app = gpui::TestAppContext::single();
        let id = scratch::new_id();
        let folder = scratch::ensure(&id).unwrap();
        std::fs::write(folder.join("x"), "x").unwrap();
        let index = Index { scratch_reclaim: vec![id], ..Index::default() };
        let _state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        app.run_until_parked();
        assert!(!folder.exists());
    }

    /// A thread whose file can't be read still holds its folder, and the
    /// group comes back with it in its place.
    #[test]
    fn an_unreadable_thread_still_holds_its_folder() {
        let app = gpui::TestAppContext::single();
        let (sid, unreadable) = (scratch::new_id(), format!("unreadable-{}", scratch::new_id()));
        let folder = scratch::ensure(&sid).unwrap();
        let index = Index {
            projectless: store::ProjectlessEntry {
                threads: vec![unreadable.clone()],
                pinned: Vec::new(),
            },
            scratch_holders: BTreeMap::from([(unreadable.clone(), sid.clone())]),
            // As if its last other holder were deleted.
            scratch_reclaim: vec![sid.clone()],
            ..Index::default()
        };
        let state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        app.run_until_parked();
        assert!(folder.is_dir(), "an unreadable file isn't proof it's gone");
        let index = saved(&state, &app);
        assert_eq!(index.projectless.threads, std::slice::from_ref(&unreadable));
        assert_eq!(index.scratch_holders.get(&unreadable), Some(&sid));
        assert!(index.scratch_reclaim.is_empty());
        scratch::remove(&sid, scratch::Removal::Whole).unwrap();
    }

    /// A database copied into another data dir removes only this data
    /// dir's folders, never the ones its paths were recorded under.
    #[test]
    fn a_copied_database_never_removes_the_originals_folders() {
        let app = gpui::TestAppContext::single();
        let sid = scratch::new_id();
        let original = std::env::temp_dir()
            .join(format!("hal-original-{}", scratch::new_id()))
            .join("scratch")
            .join(&sid);
        std::fs::create_dir_all(&original).unwrap();
        std::fs::write(original.join("precious"), "x").unwrap();
        let tid = scratch::new_id();
        let entry = ArchivedEntry {
            id: tid.clone(),
            title: None,
            project: PathBuf::new(),
            preview: String::new(),
            parent: None,
            updated_at: 1,
            archived_at: 1,
            archive_gen: 1,
            scratch: Some(sid.clone()),
            projectless: true,
        };
        let index = Index { archived: vec![entry], next_archive_gen: 2, ..Index::default() };
        let state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        // Brought back: it works in this data dir's folder for its id.
        let snapshot = store::ThreadSnapshot {
            cwd: original.clone(),
            scratch: Some(sid.clone()),
            ..serde_json::from_value(serde_json::json!({
                "id": tid, "title": null, "cwd": "/", "model": null, "mode": "Auto",
                "session_id": null, "total_cost": 0.0, "created_at": 1, "updated_at": 1,
                "items": []
            }))
            .unwrap()
        };
        let thread = app
            .update(|cx| state.update(cx, |s, cx| s.restore_archived(&tid, snapshot, false, cx)))
            .unwrap();
        app.run_until_parked();
        let here = scratch::folder(&sid).unwrap();
        app.update(|cx| {
            assert_eq!(thread.read(cx).cwd, here);
            assert!(thread.read(cx).may_start_here());
            assert!(state.read(cx).projectless.threads.contains(&thread));
        });
        assert!(here.is_dir(), "made again here");
        app.update(|cx| state.update(cx, |s, cx| s.delete_thread(&tid, cx)));
        saved(&state, &app);
        assert!(!here.exists());
        assert!(original.join("precious").exists(), "the original's folder is untouched");
        std::fs::remove_dir_all(original.parent().unwrap().parent().unwrap()).ok();
    }

    /// An untouched chat that's dropped takes its folder with it if nothing
    /// was put there, and one that wasn't saved is left for the next launch.
    #[test]
    fn an_untouched_chats_empty_folder_goes() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        let thread = chat(&state, &app);
        let (tid, sid, folder) = app.update(|cx| {
            let t = thread.read(cx);
            (t.id.clone(), t.scratch.clone().unwrap(), t.cwd.clone())
        });
        let index = saved(&state, &app);
        assert!(index.projectless.threads.is_empty(), "untouched: not kept");
        assert_eq!(index.scratch_unused, std::slice::from_ref(&sid));
        app.update(|cx| state.update(cx, |s, cx| s.archive_thread(&tid, cx))).unwrap();
        app.run_until_parked();
        assert!(!folder.exists());

        // At a launch, an unused one that's empty goes; one with files stays.
        let (empty, full) = (scratch::new_id(), scratch::new_id());
        let empty_dir = scratch::ensure(&empty).unwrap();
        let full_dir = scratch::ensure(&full).unwrap();
        std::fs::write(full_dir.join("f"), "x").unwrap();
        let index = Index { scratch_unused: vec![empty, full.clone()], ..Index::default() };
        let _state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        app.run_until_parked();
        assert!(!empty_dir.exists());
        assert!(full_dir.join("f").exists());
        scratch::remove(&full, scratch::Removal::Whole).unwrap();
    }

    /// The scratch root, its last name in capitals: the same folder to APFS.
    fn shouted_root() -> PathBuf {
        let root = scratch::root();
        root.with_file_name(root.file_name().unwrap().to_string_lossy().to_uppercase())
    }

    /// The scratch root spelled through `/private` (or without it): the
    /// temp dir tests use is under `/var`.
    fn private_root() -> PathBuf {
        let root = scratch::root();
        match root.strip_prefix("/private") {
            Ok(rest) => Path::new("/").join(rest),
            Err(_) => Path::new("/private").join(root.strip_prefix("/").unwrap()),
        }
    }

    #[test]
    #[cfg_attr(windows, ignore = "assumes POSIX paths, symlinks or the Mac's modifiers (#531)")]
    fn the_root_is_never_a_project_however_its_spelled() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        std::fs::create_dir_all(scratch::root()).unwrap();
        let spellings = [
            scratch::root(),
            shouted_root(),
            private_root(),
            scratch::root().join("x/.."),
            scratch::root().join(scratch::new_id()).join(".."),
        ];
        for path in spellings {
            app.update(|cx| {
                state.update(cx, |s, cx| drop(s.add_project(path.clone(), Vec::new(), cx)))
            });
            app.run_until_parked();
            app.update(|cx| {
                let s = state.read(cx);
                assert!(s.project_paths().is_empty(), "{} became a project", path.display());
                let t = s.projectless.threads[0].read(cx);
                assert!(matches!(scratch::place(&t.cwd), scratch::Place::Folder(_)));
            });
        }
        // Nor is a chat's folder, nor somewhere a move leads into the root.
        app.update(|cx| {
            state.update(cx, |s, cx| drop(s.add_project(std::env::temp_dir(), Vec::new(), cx)));
        });
        app.run_until_parked();
        let thread = app.update(|cx| state.read(cx).projects[0].threads[0].clone());
        let id = app.update(|cx| thread.read(cx).id.clone());
        let into = move_folder(&shouted_root()).unwrap();
        app.update(|cx| {
            let s = state.read(cx);
            assert!(s.check_move(&id, &into, cx).is_err());
            assert!(s.check_move(&id, &private_root(), cx).is_err());
        });
    }

    #[test]
    fn a_path_in_a_chats_folder_is_that_chat_by_any_spelling() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        let thread = chat(&state, &app);
        let (id, folder) = app.update(|cx| {
            let t = thread.read(cx);
            (t.scratch.clone().unwrap(), t.cwd.clone())
        });
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        let shouted = shouted_root().join(id.to_uppercase()).join("sub");
        assert_eq!(scratch::place(&shouted), scratch::Place::Folder(id.clone()));
        assert_eq!(scratch::resolve_place(&shouted).1, scratch::Place::Folder(id.clone()));
        let joined = app.update(|cx| {
            state.update(cx, |s, cx| {
                s.start_thread_with(scratch::resolve(&shouted), None, NewThread::default(), cx)
            })
        });
        app.run_until_parked();
        app.update(|cx| {
            assert_eq!(joined.read(cx).scratch.as_deref(), Some(id.as_str()));
            assert!(state.read(cx).projectless.threads.contains(&joined));
            assert!(state.read(cx).project_paths().is_empty());
        });
    }

    #[test]
    fn nothing_moves_to_a_worktree_of_a_repository_in_a_chats_folder() {
        let git = crate::git::tests::git;
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        let chat = chat(&state, &app);
        let repo = app.update(|cx| chat.read(cx).cwd.join("repo"));
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let elsewhere = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hal-wt-{}", scratch::new_id()));
        git(&repo, &["worktree", "add", "-q", elsewhere.to_str().unwrap()]);
        let project = elsewhere.with_file_name(format!("hal-project-{}", scratch::new_id()));
        std::fs::create_dir(&project).unwrap();
        app.update(|cx| {
            state.update(cx, |s, cx| drop(s.add_project(project.clone(), Vec::new(), cx)));
        });
        app.run_until_parked();
        let thread = app.update(|cx| state.read(cx).projects[0].threads[0].clone());
        let id = app.update(|cx| thread.read(cx).id.clone());
        let to = move_folder(&elsewhere).unwrap();
        let moved =
            app.update(|cx| state.update(cx, |s, cx| s.move_thread_to_folder(&id, &to, cx)));
        assert!(moved.is_err(), "its main checkout is in a chat's folder");
        app.update(|cx| {
            assert_eq!(thread.read(cx).cwd, project);
            assert_eq!(state.read(cx).project_paths(), std::slice::from_ref(&project));
        });
        drop(std::fs::remove_dir_all(&elsewhere));
        drop(std::fs::remove_dir_all(&project));
    }

    #[test]
    fn an_import_from_a_chats_folder_gets_a_folder_of_its_own() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        let thread = chat(&state, &app);
        let theirs = app.update(|cx| thread.read(cx).cwd.clone());
        // The folder found for it is never the chat's, nor a project.
        let folder = import_folder(&theirs, Some(&theirs), &[]).unwrap();
        assert!(folder.cwd.is_none() && folder.note.is_some());
        let conversation: import::Conversation =
            serde_json::from_value(serde_json::json!({ "cwd": theirs, "items": [] })).unwrap();
        let origin = ImportOrigin { plugin: "hal.import".into(), id: "x".into(), session: None };
        let id = app.update(|cx| {
            state.update(cx, |s, cx| s.import_thread(origin, conversation, folder, cx))
        });
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert!(s.project_paths().is_empty());
            let imported = s.thread(&id, cx).unwrap();
            assert!(s.projectless.threads.contains(&imported));
            let t = imported.read(cx);
            assert_ne!(t.cwd, theirs);
            assert!(t.scratch.is_some() && t.may_start_here());
        });
    }

    #[test]
    fn an_index_with_the_root_as_a_project_has_no_such_project() {
        let app = gpui::TestAppContext::single();
        std::fs::create_dir_all(scratch::root()).unwrap();
        let index = Index {
            projects: vec![store::ProjectEntry {
                path: shouted_root(),
                ..serde_json::from_value(serde_json::json!({ "path": "/", "threads": [] })).unwrap()
            }],
            ..Index::default()
        };
        let state = app.update(|cx| cx.new(|cx| AppState::new_with(None, index, None, cx)));
        app.run_until_parked();
        app.update(|cx| assert!(state.read(cx).project_paths().is_empty()));
    }

    #[test]
    fn a_fresh_profile_opens_in_a_chat_with_no_project() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert!(s.project_paths().is_empty());
            assert_eq!(s.projectless.threads.len(), 1);
            let active = s.active.clone().expect("a chat to write in");
            assert_eq!(s.projectless.threads[0], active);
            assert!(active.read(cx).may_start_here());
        });
    }

    #[test]
    fn a_chat_whose_folder_lands_after_the_user_moved_on_isnt_added() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let first = app.update(|cx| state.read(cx).projectless.threads[0].clone());
        app.update(|cx| {
            first.update(cx, |t, _| {
                t.push_for_test(ItemKind::Notice {
                    text: "hi".into(),
                    error: false,
                    divider: false,
                })
            })
        });
        // Asked for, then into a thread on another computer before the
        // folder is there: the user stays where they went.
        app.update(|cx| {
            state.update(cx, |s, cx| {
                s.new_projectless_thread(&[], cx);
                s.remote_active = Some("remote:computer:thread".into());
            })
        });
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.projectless.threads, std::slice::from_ref(&first));
            assert_eq!(s.remote_active.as_deref(), Some("remote:computer:thread"));
        });
    }

    #[test]
    fn removing_the_last_project_opens_a_chat_with_no_project() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let project = dunce::canonicalize(std::env::temp_dir()).unwrap();
        app.update(|cx| {
            state.update(cx, |s, cx| drop(s.add_project(project.clone(), Vec::new(), cx)))
        });
        app.run_until_parked();
        let chat = app.update(|cx| state.read(cx).projectless.threads[0].clone());
        app.update(|cx| {
            assert_ne!(state.read(cx).active.as_ref(), Some(&chat), "in the project now");
            state.update(cx, |s, cx| s.remove_project(&project, cx)).unwrap();
        });
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert!(s.project_paths().is_empty());
            // The untouched chat there already, not another.
            assert_eq!(s.projectless.threads, std::slice::from_ref(&chat));
            assert_eq!(s.active.as_ref(), Some(&chat));
        });
    }

    /// Opening a folder looks it up off the main thread: the project is
    /// there once that answers, and two opens of it at once make one
    /// project with one thread.
    #[test]
    fn adding_a_project_answers_after_the_lookup() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let folder = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hal-add-{}", scratch::new_id()));
        std::fs::create_dir(&folder).unwrap();
        let (first, second) = app.update(|cx| {
            state.update(cx, |s, cx| {
                let first = s.add_project(folder.clone(), Vec::new(), cx);
                let second = s.add_project(folder.clone(), Vec::new(), cx);
                assert!(s.project_paths().is_empty(), "not before the lookup answers");
                (first, second)
            })
        });
        app.run_until_parked();
        assert_eq!(futures::executor::block_on(first), Ok(()));
        assert_eq!(futures::executor::block_on(second), Ok(()));
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.project_paths(), std::slice::from_ref(&folder));
            let threads = &s.projects[0].threads;
            assert_eq!(threads.len(), 1, "the second reuses the untouched first");
            assert_eq!(threads[0].read(cx).cwd, folder);
            assert_eq!(s.active.as_ref(), Some(&threads[0]));
        });
        drop(std::fs::remove_dir_all(&folder));
    }

    /// A project removed while its lookup runs isn't brought back, and a
    /// lookup that answers after the user went elsewhere adds the project
    /// but leaves the window where it is.
    #[test]
    fn a_late_lookup_neither_revives_a_project_nor_moves_the_window() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let base = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hal-late-{}", scratch::new_id()));
        let (one, two) = (base.join("one"), base.join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        app.update(|cx| state.update(cx, |s, cx| s.add_project_now(one.clone(), cx)));
        // Removed meanwhile.
        app.update(|cx| {
            state.update(cx, |s, cx| {
                drop(s.add_project(one.clone(), Vec::new(), cx));
                s.remove_project(&one, cx).unwrap();
            });
        });
        app.run_until_parked();
        app.update(|cx| assert!(state.read(cx).project_paths().is_empty(), "not brought back"));
        // Gone elsewhere meanwhile: a new chat is up when it answers.
        let chat = app.update(|cx| {
            state.update(cx, |s, cx| {
                drop(s.add_project(two.clone(), Vec::new(), cx));
                s.start_projectless_with(None, NewThread::default(), cx)
            })
        });
        app.update(|cx| state.update(cx, |s, cx| s.activate(chat.clone(), cx)));
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.project_paths(), std::slice::from_ref(&two));
            assert!(s.projects[0].threads.is_empty(), "no thread started there");
            assert_eq!(s.active.as_ref(), Some(&chat));
        });
        drop(std::fs::remove_dir_all(&base));
    }

    /// Two threads placed in the same new folder before either starts: one
    /// project holds both.
    #[test]
    fn two_threads_placed_in_one_new_folder_share_its_project() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let folder = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hal-placed-{}", scratch::new_id()));
        std::fs::create_dir(&folder).unwrap();
        let (a, b) = (place(folder.clone(), &[]), place(folder.clone(), &[]));
        app.update(|cx| {
            state.update(cx, |s, cx| {
                s.start_thread_placed(a, None, NewThread::default(), cx);
                s.start_thread_placed(b, None, NewThread::default(), cx);
                assert_eq!(s.project_paths(), std::slice::from_ref(&folder));
                assert_eq!(s.projects[0].threads.len(), 2);
            });
        });
        drop(std::fs::remove_dir_all(&folder));
    }

    /// A folder that's gone by the time the lookup runs: the thread starts
    /// in what's left (here the first project), and nothing breaks.
    #[test]
    fn adding_a_folder_that_vanished_goes_where_live_folder_says() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let base = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("hal-gone-{}", scratch::new_id()));
        let (kept, gone) = (base.join("kept"), base.join("gone"));
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::create_dir_all(&gone).unwrap();
        app.update(|cx| state.update(cx, |s, cx| s.add_project_now(kept.clone(), cx)));
        let added =
            app.update(|cx| state.update(cx, |s, cx| s.add_project(gone.clone(), Vec::new(), cx)));
        std::fs::remove_dir(&gone).unwrap();
        app.run_until_parked();
        assert_eq!(futures::executor::block_on(added), Ok(()));
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.project_paths(), std::slice::from_ref(&kept));
            let active = s.active.as_ref().unwrap().read(cx);
            assert_eq!(active.cwd, kept);
        });
        drop(std::fs::remove_dir_all(&base));
    }

    #[test]
    fn a_restart_goes_back_to_the_untouched_chat_rather_than_making_another() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let (chat, id) = app.update(|cx| {
            let chat = state.read(cx).active.clone().unwrap();
            let id = chat.read(cx).id.clone();
            (chat, id)
        });
        // Restarting in place keeps the threads on screen, untouched ones too.
        let index = app.update(|cx| {
            state.update(cx, |s, cx| {
                let batch = s.collect_save(true, std::slice::from_ref(&id), cx);
                serde_json::from_slice::<Index>(&batch.index.unwrap()).unwrap()
            })
        });
        assert_eq!(index.projectless.threads, std::slice::from_ref(&id));
        assert_eq!(index.active_thread.as_deref(), Some(id.as_str()));
        assert!(index.scratch_unused.is_empty(), "its folder stays");
        // With it back and nothing active, launching goes to it.
        app.update(|cx| {
            state.update(cx, |s, cx| {
                s.active = None;
                s.open_somewhere(cx);
            })
        });
        app.run_until_parked();
        app.update(|cx| {
            let s = state.read(cx);
            assert_eq!(s.projectless.threads, std::slice::from_ref(&chat));
            assert_eq!(s.active.as_ref(), Some(&chat));
        });
    }

    /// Indexes and archive entries saved before projectless chats load as
    /// they were.
    #[test]
    fn old_indexes_load_unchanged() {
        let old = r#"{"projects":[{"path":"/p","threads":["a"]}],"active_thread":"a",
            "archived":[{"id":"b","title":null,"project":"/p","updated_at":1,"archived_at":2}]}"#;
        let index: Index = serde_json::from_str(old).unwrap();
        assert!(index.projectless.threads.is_empty() && index.scratch_holders.is_empty());
        assert!(index.scratch_reclaim.is_empty() && index.scratch_unused.is_empty());
        assert!(index.archived[0].scratch.is_none() && !index.archived[0].projectless);
        // Saved again with nothing new, it has none of the new fields.
        let json = String::from_utf8(store::encode_index(&index).unwrap()).unwrap();
        for field in ["projectless", "scratch"] {
            assert!(!json.contains(field), "{json}");
        }
        let thread: store::ThreadSnapshot = serde_json::from_value(serde_json::json!({
            "id": "a", "title": null, "cwd": "/p", "model": null, "mode": "Auto",
            "session_id": null, "total_cost": 0.0, "created_at": 1, "updated_at": 1, "items": []
        }))
        .unwrap();
        assert!(thread.scratch.is_none() && thread.scratch_pending.is_none());
    }

    #[test]
    fn index_dirty_gates_streaming_deltas_and_tracks_mutations_and_retries() {
        let app = gpui::TestAppContext::single();
        let state = fresh(&app);
        app.run_until_parked();
        let dir = std::env::temp_dir().join(format!("hal-idx-gate-{}", scratch::new_id()));
        std::fs::create_dir_all(&dir).unwrap();

        let (t1, t2) = app.update(|cx| {
            state.update(cx, |s, cx| {
                s.add_project_now(dir.clone(), cx);
                // Seed 200 archived entries to exercise the non-trivial Index payload.
                for i in 0..200u64 {
                    s.archived.push(ArchivedEntry {
                        id: format!("arch-{i}"),
                        title: Some(format!("Archived thread {i}")),
                        project: dir.clone(),
                        preview: "preview".into(),
                        parent: None,
                        updated_at: 1000 + i,
                        archived_at: 2000 + i,
                        archive_gen: i + 1,
                        scratch: None,
                        projectless: false,
                    });
                }
                s.next_archive_gen = 201;
                s.index_dirty = true;
                let t1 = s.projects[0].threads[0].clone();
                t1.update(cx, |t, _| t.notice("first message", false));
                let t2 = s.start_thread_with(dir.clone(), None, NewThread::default(), cx);
                t2.update(cx, |t, _| t.notice("second thread", false));
                // Initial save writes Index and clears index_dirty.
                let init = s.collect_save(false, &[], cx);
                assert!(init.index.is_some());
                assert!(!s.index_dirty);
                (t1, t2)
            })
        });

        // 50 streaming-delta collect_save(false) calls produce 0 Index serializations.
        let mut index_saves = 0usize;
        app.update(|cx| {
            for i in 0..50 {
                t1.update(cx, |t, _| t.notice(format!("delta {i}"), false));
                let batch = state.update(cx, |s, cx| s.collect_save(false, &[], cx));
                if batch.index.is_some() {
                    index_saves += 1;
                }
                assert_eq!(batch.threads.len(), 1);
            }
        });
        assert_eq!(index_saves, 0);

        // Mutations to Index fields mark index_dirty = true and persist Index.
        app.update(|cx| {
            state.update(cx, |s, cx| {
                let id1 = t1.read(cx).id.clone();
                let id2 = t2.read(cx).id.clone();

                // Active thread change
                s.activate(t2.clone(), cx);
                assert!(s.collect_save(false, &[], cx).index.is_some());
                assert!(s.collect_save(false, &[], cx).index.is_none());

                // Pin & unpin
                s.pin_thread(&id1, None, cx);
                assert!(s.collect_save(false, &[], cx).index.is_some());
                s.unpin_thread(&id1, cx);
                assert!(s.collect_save(false, &[], cx).index.is_some());

                // Thread reorder
                s.move_thread(&id1, 0, cx);
                assert!(s.collect_save(false, &[], cx).index.is_some());

                // Failed save with index = true re-marks index_dirty for retry.
                // Seed a prior failure so `save_failed` doesn't dispatch a toast
                // to the uninitialized `PluginRegistry` in this unit test.
                s.save_retry.failed("prior", Instant::now());
                s.save_failed(
                    SaveError {
                        threads: Vec::new(),
                        index: true,
                        deleted: Vec::new(),
                        error: anyhow::anyhow!("disk full"),
                    },
                    cx,
                );
                assert!(s.index_dirty);
                assert!(s.collect_save(false, &[], cx).index.is_some());
                assert!(!s.index_dirty);

                // Empty-to-non-empty thread transition automatically marks index_dirty.
                let empty = s.new_thread_in(0, None, &[], cx);
                assert!(s.collect_save(false, &[], cx).index.is_some());
                empty.update(cx, |t, _| t.notice("now non-empty", false));
                drop(empty);
                assert!(s.collect_save(false, &[], cx).index.is_some());
                assert!(s.collect_save(false, &[], cx).index.is_none());

                // Archiving marks index_dirty.
                s.archive_thread(&id2, cx).unwrap();
                assert!(s.collect_save(false, &[], cx).index.is_some());
            });
        });
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn auto_archive_spares_visible_and_offscreen_tabs_and_waits_for_startup() {
        use crate::plugins::{
            config::UiConfig,
            registry::{PluginRegistry, tests::registry},
            screen::{Screen, ViewRecord, set_offscreen},
        };

        let app = gpui::TestAppContext::single();
        let dir = std::env::temp_dir().join(format!("hal-auto-archive-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = app.update(|cx| cx.new(|cx| AppState::new(None, Index::default(), cx)));
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            cx.set_global(registry(Vec::new()));
            cx.default_global::<Screen>().test_layout_plugin = Some("hal.layouts".into());

            let make_idle = |cx: &mut App| {
                let thread = state.update(cx, |s, cx| {
                    let setup = NewThread { background: true, ..Default::default() };
                    s.start_thread_with(dir.clone(), None, setup, cx)
                });
                thread.update(cx, |t, _| {
                    t.push_for_test(ItemKind::Notice {
                        text: "hi".into(),
                        error: false,
                        divider: false,
                    });
                    t.updated_at = 1_000;
                    t.id.clone()
                })
            };

            let active = make_idle(cx);
            let on_screen = make_idle(cx);
            let hidden_tab = make_idle(cx);
            let other_layout_tab = make_idle(cx);
            let unopened = make_idle(cx);
            let own = make_idle(cx);
            state
                .read(cx)
                .thread(&own, cx)
                .unwrap()
                .update(cx, |t, cx| t.set_background(false, cx));
            let restored = make_idle(cx);
            state.update(cx, |s, cx| {
                s.archive_thread(&restored, cx).unwrap();
                s.unarchive_thread(&restored, cx).unwrap();
            });

            state.update(cx, |s, cx| s.select_thread(&active, cx));
            cx.default_global::<Screen>().views.push(ViewRecord {
                id: 1,
                plugin: "hal.conversation".into(),
                surface: "conversation".into(),
                reference: format!("thread:{on_screen}").into(),
                props: "{}".into(),
                parent: None,
                slot: "pane-1".into(),
            });
            set_offscreen("hal.layouts", vec![format!("thread:{hidden_tab}")], cx);
            set_offscreen("other.layout", vec![format!("thread:{other_layout_tab}")], cx);

            let now = 10_000;
            let after = |_: Group, _: &Path| Some(3_600);

            // Plugins are still starting up (`ready == false`): sweep waits.
            state.update(cx, |s, cx| s.auto_archive_with(now, after, cx));
            assert!(state.read(cx).archived.is_empty());

            // Startup finished: unopened and non-current-layout threads archive;
            // active, visible, and off-screen tabs/workspaces stay.
            cx.global_mut::<PluginRegistry>().ready = true;
            state.update(cx, |s, cx| s.auto_archive_with(now, after, cx));
            let s = state.read(cx);
            assert!(s.thread(&active, cx).is_some(), "active stays");
            assert!(s.thread(&on_screen, cx).is_some(), "visible pane stays");
            assert!(s.thread(&hidden_tab, cx).is_some(), "hidden tab / off-screen workspace stays");
            assert!(s.thread(&other_layout_tab, cx).is_none(), "non-current layout entry archives");
            assert!(s.thread(&unopened, cx).is_none(), "unopened thread archives");
            assert!(s.thread(&own, cx).is_some(), "the user's own conversation stays");
            assert!(s.thread(&restored, cx).is_some(), "one brought back stays");

            // Once the hidden tab/workspace closes, the next sweep archives it.
            set_offscreen("hal.layouts", Vec::new(), cx);
            state.update(cx, |s, cx| s.auto_archive_with(now, after, cx));
            assert!(state.read(cx).thread(&hidden_tab, cx).is_none());
        });
        drop(std::fs::remove_dir_all(&dir));
    }
}
