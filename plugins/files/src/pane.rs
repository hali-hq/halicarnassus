//! One pane showing Files: what it shows and its own tree, expanded folders,
//! selection, filter and scroll. Every pane showing the panel has one, keyed
//! by the slot it's mounted in ([`pane_key`]), so two Files panes don't
//! mirror each other: each can sit beside its own thread.
//!
//! A pane opens on the thread the workspace you're in shows ([`Shared::here`])
//! and stays on it, following it into a worktree, until you pick something
//! else in its header's menu: a project or worktree (pinned), the thread
//! you're in now, or following whichever thread you're in. In a workspace
//! tagged with a project that shows none of its threads, it opens pinned to
//! that project.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    process::{self, Output, Spawn},
    workspace::{self, Here},
    *,
};

use crate::git::{self, Mark, Worktree};
use crate::listing::{self, Listed};
use crate::{
    CHANGES, Dir, Job, LAYOUTS, MAX_FILES, MAX_MATCHES, PANEL, ROW_H, Row, empty_state, file_url,
    fingerprint, flatten, folder_gone, gone_state, list_dir, menu_box, menu_heading, menu_item,
    menu_separator,
};

/// Prefixes of a pane's filter field and list ids: the host keys inputs and
/// scroll requests by plugin and id, so each pane needs its own.
const FILTER_PREFIX: &str = "filter:";
const LIST_PREFIX: &str = "files:";
/// How long a thread's folder is trusted before asking the host again (s).
const CWD_SECS: u64 = 3;
/// How long the cached worktree list's main branch is trusted before asking
/// git again on a mark refresh (s). If the main checkout switches branches
/// elsewhere, linked worktrees keep using the cached main branch name until
/// the first mark refresh after this TTL expires (or Refresh / opening the
/// header menu).
const WORKTREES_TTL_SECS: u64 = 60;
/// A listing not back from the worker after this long is taken as lost.
const LISTING_LOST_SECS: u64 = 10;

/// What a pane keeps across reloads and restarts.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Saved {
    /// The thread whose folder it shows: the one you were in when it opened.
    pub thread: Option<String>,
    /// That thread's folder when last seen, for when the thread is gone.
    pub folder: Option<String>,
    /// Show this folder instead (a project or worktree from the menu).
    pub pinned: Option<String>,
    /// Follow the thread you're in rather than stay on `thread`.
    pub follow: bool,
    /// Expanded folders per folder shown (paths relative to it).
    pub expanded: BTreeMap<String, BTreeSet<String>>,
    /// The selected row (relative path) in the folder shown.
    pub selected: Option<String>,
    /// What's typed in the filter. The host puts the field's text back after
    /// a restart in place, so the filter carries on too; after quitting,
    /// both start empty (see [`Saved::lasting`]).
    pub filter: String,
    /// The file a plain click opened last (absolute): the next one replaces
    /// it in its pane.
    pub opened: Option<String>,
    /// When it was last drawn (Unix seconds), to forget panes long closed.
    pub seen: u64,
}
persist!(Saved { thread, folder, pinned, follow, expanded, selected, filter, opened, seen });

impl Saved {
    /// What's worth keeping after the app quits: what the pane shows and
    /// its expanded folders, not the selection, filter or file opened last.
    pub fn lasting(&self) -> Saved {
        Saved { selected: None, filter: String::new(), opened: None, ..self.clone() }
    }
}

/// What every pane uses: settings, capabilities, keys, git processes, and
/// the thread you were last in.
#[derive(Default)]
pub struct Shared {
    /// Setting: show entries git ignores.
    pub show_ignored: bool,
    /// Waiting for the user to allow reading files; retried on `plugins-changed`.
    pub waiting: bool,
    /// The user declined to let this plugin read files.
    pub declined: bool,
    /// Running git waits for the user to allow it, or they declined.
    pub git_blocked: bool,
    /// git running: process id → what it's asking, for which pane and folder.
    pub jobs: BTreeMap<String, (Job, String, String)>,
    pub job_seq: u64,
    /// The keys bound to `mention` (read on first render: not in `init`).
    pub mention_keys: Option<Vec<String>>,
    /// Declared view keys (`VIEW_KEYS`) for the tree.
    pub tree_keys: keys::ViewKeys,
    /// The thread you were last in: one you went to or picked yourself, not
    /// one an agent opened (see `by_user`). What [`Shared::here`] goes by
    /// when the layout doesn't say what the workspace is about.
    pub last_thread: Option<String>,
    /// Threads' folders, and when they were asked for.
    cwds: BTreeMap<String, (String, u64)>,
    /// Listings asked of the worker, numbered across panes (see `listing`).
    pub list_seq: u64,
    /// The listing worker failed: list here from now on.
    pub worker_failed: bool,
}

impl Shared {
    /// List folders in the worker (see `listing`): only once reading is
    /// allowed, since a worker can't ask for it, and while it works.
    pub fn use_worker(&self) -> bool {
        !self.worker_failed && host::capability("read-files") == CapabilityState::Allowed
    }

    /// What a new pane opens on, or one following shows: what the workspace
    /// you're in is about (`workspace::here`), never another workspace's
    /// thread. A layout without workspaces doesn't say: then the thread you
    /// were last in.
    pub fn here(&self) -> Here {
        match workspace::here() {
            Here::Unknown => self
                .last_thread
                .clone()
                .filter(|t| host::thread(t).is_some())
                .or_else(host::active_thread)
                .map_or(Here::Nothing, Here::Thread),
            here => here,
        }
    }

    /// The thread you're in ([`Shared::here`]), if it's one.
    pub fn thread_now(&self) -> Option<String> {
        self.here().thread().map(str::to_owned)
    }

    /// The folder a following pane shows: its thread's, else its project.
    fn folder_now(&mut self) -> Option<String> {
        match self.here() {
            Here::Thread(thread) => self.cwd_of(&thread),
            Here::Project(project) if !hal_sdk::is_remote(&project) => Some(project),
            Here::Project(_) => None,
            Here::Nothing | Here::Unknown => None,
        }
    }

    /// The folder to show for thread `id` ([`thread_folder`]); `None` once
    /// the thread is gone.
    fn cwd_of(&mut self, id: &str) -> Option<String> {
        // Another computer's thread: its folder isn't on this one.
        if hal_sdk::is_remote(id) {
            return None;
        }
        let now = host::now();
        match self.cwds.get(id) {
            Some((cwd, at)) if now.saturating_sub(*at) < CWD_SECS => Some(cwd.clone()),
            _ => {
                let cwd =
                    host::thread(id).map(|t| t.cwd).filter(|cwd| !cwd.is_empty()).map(|home| {
                        let location = host::thread_location(id);
                        let at = location
                            .as_ref()
                            .map(|l| (l.dir.as_str(), l.checkout.as_deref(), l.worktree));
                        thread_folder(&home, at)
                    });
                match &cwd {
                    Some(cwd) => self.cwds.insert(id.to_owned(), (cwd.clone(), now)),
                    None => self.cwds.remove(id),
                };
                cwd
            }
        }
    }

    /// The keys bound to `mention`, which the filter hands over.
    pub fn mention_keys(&mut self) -> &[String] {
        self.mention_keys.get_or_insert_with(|| host::keys_for("mention"))
    }
}

/// The folder Files shows for a thread whose own folder is `home` and that
/// is working `at` (`host::thread_location`: folder, checkout's top folder,
/// whether that's a linked worktree). In a worktree Claude moved into, the
/// worktree's top folder, which is where its changes are (the main checkout
/// shows no marks); `cd`'d somewhere inside its folder, its folder; anywhere
/// else, that checkout's top (or the folder, outside git).
fn thread_folder(home: &str, at: Option<(&str, Option<&str>, bool)>) -> String {
    let Some((dir, checkout, worktree)) = at else { return home.to_owned() };
    match checkout {
        Some(top) if worktree => top.to_owned(),
        _ if hal_sdk::path::is_within(dir, home) => home.to_owned(),
        Some(top) => top.to_owned(),
        None => dir.to_owned(),
    }
}

/// Whether two folder paths are the same or one is inside the other.
fn paths_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let a = hal_sdk::path::normalize(a);
    let b = hal_sdk::path::normalize(b);
    hal_sdk::path::is_within(&a, &b) || hal_sdk::path::is_within(&b, &a)
}

/// The key of the pane view `id` is mounted in: the plugin that mounted it
/// and the slot, which the tiling layout names after the pane
/// (`hal.layouts/pane-3`), so it outlives the view across restarts. `None`
/// until the view has been drawn once (`views` is as of the last frame).
pub fn pane_key(views: &[ViewEntry], id: u64) -> Option<String> {
    let view = views.iter().find(|v| v.id == id)?;
    let parent = view
        .parent
        .and_then(|p| views.iter().find(|v| v.id == p))
        .map_or("", |v| v.plugin.as_str());
    Some(format!("{parent}/{}", view.slot))
}

/// The thread view `id` belongs to: it or the nearest view holding it shows
/// `thread:<id>` (a conversation, or the composer inside one).
pub fn thread_of_view(views: &[ViewEntry], id: u64) -> Option<String> {
    let mut view = views.iter().find(|v| v.id == id)?;
    loop {
        if let Some(thread) = view.reference.strip_prefix("thread:").filter(|t| !t.is_empty()) {
            return Some(thread.to_owned());
        }
        let parent = view.parent?;
        view = views.iter().find(|v| v.id == parent)?;
    }
}

/// The pane a filter field or list id belongs to.
pub fn pane_of_id(id: &str) -> Option<&str> {
    id.strip_prefix(FILTER_PREFIX).or_else(|| id.strip_prefix(LIST_PREFIX))
}

#[allow(clippy::struct_excessive_bools, reason = "independent pane UI and dirty flags")]
#[derive(Default)]
pub struct Pane {
    pub key: String,
    pub saved: Saved,
    /// `saved` changed: write it at the end of the event or render.
    pub changed: bool,
    /// The view showing it lately, to give the keyboard to.
    pub view: Option<u64>,
    /// The folder shown, absolute.
    root: Option<String>,
    /// Relative paths from the index, sorted.
    files: Vec<String>,
    fingerprint: u64,
    tree: Dir,
    /// The tree came from `read_folder` (else from the index).
    listed: bool,
    /// List the tree again at the next fetch even if the index didn't change.
    pub relist: bool,
    /// Keys of the rows on screen (see `render_item`).
    rows: Vec<String>,
    pub rows_dirty: bool,
    /// Fetch the file list again at the next render (the host said files
    /// changed, or something else might have).
    pub stale: bool,
    /// Fetches since the root changed (the first ones may come back empty
    /// while the host indexes).
    fetches: u32,
    /// The host said the folder is indexed (`files-changed`): an empty list
    /// means an empty folder.
    pub indexed: bool,
    matches: Vec<String>,
    /// The row whose context menu is open.
    menu: Option<String>,
    projects_menu: bool,
    /// Focus the filter once the pane has drawn it.
    pub focus_filter: bool,
    /// The shown folder's repository's worktrees, for the menu.
    worktrees: Vec<Worktree>,
    /// The folder `worktrees` was fetched for, and when (Unix seconds).
    worktrees_root: Option<String>,
    worktrees_at: u64,
    /// What the shown folder's branch changed: relative path → mark, folders
    /// holding changes included. Empty on the main checkout's branch.
    marks: BTreeMap<String, Mark>,
    /// Ask git for the marks again at the next render.
    pub marks_stale: bool,
    /// The worktree list is out of date: ask for it at the next render.
    pub worktrees_stale: bool,
    /// The folder shown doesn't exist anymore.
    gone: bool,
    /// The last listing asked of the worker (see `listing`): older answers
    /// are dropped.
    list_seq: u64,
    /// A listing is with the worker (since when): one at a time per pane.
    listing_since: Option<u64>,
    /// Asked to list again while one was out: list once it's back.
    list_again: bool,
    /// The worker couldn't list the folder (macOS keeps it private, say):
    /// polls while the host indexes don't ask again, only a change does.
    list_failed: bool,
}

impl Pane {
    /// A pane seen for the first time, on `thread`; or, from before panes
    /// had their own state, carrying on with `legacy`.
    /// A new pane, on what the workspace is about (`here`): its thread, or
    /// pinned to its project.
    pub fn new(key: String, here: &Here, legacy: Option<Saved>) -> Pane {
        // Another computer's thread or project isn't a folder here: the
        // pane follows the workspace instead, and hands over to that
        // computer's Files where it can (`hal_sdk::remote::hand_over`).
        let thread = here.thread().filter(|t| !hal_sdk::is_remote(t)).map(str::to_owned);
        let mut saved = Saved { thread, ..legacy.unwrap_or_default() };
        if let Here::Project(project) = here
            && saved.pinned.is_none()
            && !hal_sdk::is_remote(project)
        {
            saved.pinned = Some(project.clone());
        }
        Pane::restored(key, saved)
    }

    /// A pane whose state was saved before.
    pub fn restored(key: String, saved: Saved) -> Pane {
        Pane {
            key,
            saved,
            worktrees_stale: true,
            marks_stale: true,
            rows_dirty: true,
            ..Pane::default()
        }
    }

    pub fn filter_id(&self) -> String {
        format!("{FILTER_PREFIX}{}", self.key)
    }

    pub fn list_id(&self) -> String {
        format!("{LIST_PREFIX}{}", self.key)
    }

    pub fn has_root(&self) -> bool {
        self.root.is_some()
    }

    /// Whether it shows `folder` (as the host names it in `files-changed`:
    /// the folder passed to `search_files`).
    pub fn shows(&self, folder: &str) -> bool {
        self.root.as_deref() == Some(folder)
    }

    /// Whether this pane's shown folder overlaps `location` (its working
    /// folder or its git checkout).
    pub fn overlaps_location(&self, location: &host::WorkLocation) -> bool {
        let Some(root) = self.root.as_deref() else { return false };
        paths_overlap(root, &location.dir)
            || location.checkout.as_deref().is_some_and(|top| paths_overlap(root, top))
    }

    #[cfg(test)]
    pub(crate) fn set_root(&mut self, root: Option<String>) {
        self.root = root;
    }

    /// Still waiting for the host to index the folder: ask again soon.
    pub fn indexing(&self) -> bool {
        self.files.is_empty() && !self.indexed && self.fetches < 40
    }

    pub fn save_view(&mut self) {
        self.rows_dirty = true;
        self.changed = true;
    }

    // ---- What it shows ---------------------------------------------------------

    /// The folder this pane should show now: the pinned one, else its
    /// thread's (or the thread you're in, following). A thread that's gone
    /// leaves the folder it last had.
    fn wanted_root(&mut self, sh: &mut Shared) -> Option<String> {
        if let Some(pinned) = &self.saved.pinned {
            // Pinned by a build that took another computer's project for a folder.
            return (!hal_sdk::is_remote(pinned)).then(|| pinned.clone());
        }
        if self.saved.follow {
            return sh.folder_now();
        }
        // Opened while the workspace was about nothing: it takes the first
        // thread you go to there, or the project it gets.
        if self.saved.thread.is_none() && self.saved.folder.is_none() {
            match sh.here() {
                Here::Thread(thread) if !hal_sdk::is_remote(&thread) => {
                    self.saved.thread = Some(thread)
                }
                Here::Project(project) if !hal_sdk::is_remote(&project) => {
                    self.saved.pinned = Some(project)
                }
                Here::Thread(_) | Here::Project(_) | Here::Nothing | Here::Unknown => {}
            }
            self.changed |= self.saved.thread.is_some() || self.saved.pinned.is_some();
            if let Some(pinned) = &self.saved.pinned {
                return Some(pinned.clone());
            }
        }
        // Not the folder it showed before: that's this computer's.
        if self.saved.thread.as_deref().is_some_and(hal_sdk::is_remote) {
            return None;
        }
        let cwd = self.saved.thread.clone().and_then(|t| sh.cwd_of(&t));
        match cwd {
            Some(cwd) => {
                if self.saved.folder.as_ref() != Some(&cwd) {
                    self.saved.folder = Some(cwd.clone());
                    self.changed = true;
                }
                Some(cwd)
            }
            None => self.saved.folder.clone(),
        }
    }

    /// Show the thread you're in (and stay on it).
    pub fn show_thread(&mut self, thread: Option<String>) {
        self.look_again();
        self.saved.pinned = None;
        self.saved.follow = false;
        if thread.is_some() {
            self.saved.thread = thread;
        }
        self.save_view();
    }

    /// What it shows is being changed: close the menu, and check the
    /// folder afresh even if it's the same one (it may say it was removed).
    fn look_again(&mut self) {
        self.projects_menu = false;
        self.gone = false;
        self.relist = true;
        self.stale = true;
    }

    /// Follow whichever thread you're in.
    pub fn follow(&mut self) {
        self.look_again();
        self.saved.pinned = None;
        self.saved.follow = true;
        self.save_view();
    }

    pub fn pin(&mut self, folder: &str) {
        self.look_again();
        self.saved.pinned = Some(folder.to_owned());
        self.save_view();
    }

    // ---- Data ---------------------------------------------------------------

    /// Follow what the pane shows, and fetch the file list when it's stale.
    pub fn sync(&mut self, sh: &mut Shared) {
        let root = self.wanted_root(sh);
        if root != self.root {
            let first = self.root.is_none() && self.files.is_empty();
            self.root = root;
            self.list_failed = false;
            self.files.clear();
            self.fingerprint = 0;
            self.tree = Dir::default();
            self.listed = false;
            self.matches.clear();
            self.fetches = 0;
            self.indexed = false;
            self.menu = None;
            self.marks.clear();
            self.marks_stale = true;
            self.worktrees_root = None;
            self.worktrees_at = 0;
            self.worktrees_stale = true;
            self.gone = false;
            // A selection restored after a reload belongs to this root.
            if !first {
                self.saved.selected = None;
                self.save_view();
            }
            self.rows_dirty = true;
        }
        if self.root.is_none() || self.gone {
            return;
        }
        // An empty list usually means the host is still indexing: ask until
        // it says it's done.
        if self.stale || self.indexing() {
            self.fetch(sh);
        }
        if self.gone {
            return;
        }
        if self.marks_stale
            && self.worktrees_root.as_deref() == self.root.as_deref()
            && host::now().saturating_sub(self.worktrees_at) >= WORKTREES_TTL_SECS
        {
            self.worktrees_stale = true;
        }
        if self.worktrees_stale {
            self.run_git(sh, Job::Worktrees);
        }
        if self.marks_stale {
            self.run_git(sh, Job::Marks);
        }
    }

    /// Ask git something about the folder shown; [`Pane::git_finished`]
    /// reads the answer. One question of each kind at a time per pane.
    fn run_git(&mut self, sh: &mut Shared, job: Job) {
        let Some(root) = self.root.clone() else { return };
        if sh.git_blocked || sh.jobs.values().any(|(j, pane, _)| *j == job && *pane == self.key) {
            return;
        }
        // Wait for our own worktree query to finish so Marks can reuse its
        // main branch (or skip on the main checkout) instead of running a
        // parallel fallback `git worktree list`.
        if job == Job::Marks
            && sh.jobs.values().any(|(j, pane, _)| *j == Job::Worktrees && *pane == self.key)
        {
            return;
        }
        match job {
            Job::Worktrees => self.worktrees_stale = false,
            Job::Marks => self.marks_stale = false,
        }
        let spawn = match job {
            Job::Worktrees => Spawn::new(git::WORKTREES),
            Job::Marks => {
                let fresh =
                    self.worktrees_root.as_deref() == Some(root.as_str()) && !self.worktrees_stale;
                match marks_plan(&root, fresh, &self.worktrees) {
                    MarksPlan::SkipMain => {
                        if !self.marks.is_empty() {
                            self.marks.clear();
                            self.rows_dirty = true;
                        }
                        return;
                    }
                    MarksPlan::WithMain(main) => {
                        Spawn::new(["/bin/sh", "-c", git::CHANGES, "sh", main])
                    }
                    MarksPlan::Fallback => Spawn::sh(git::CHANGES),
                }
            }
        };
        sh.job_seq += 1;
        let id = format!("git-{}", sh.job_seq);
        match spawn.cwd(&root).start(&id) {
            Ok(()) => {
                sh.jobs.insert(id, (job, self.key.clone(), root));
            }
            // Waiting for the user (asked again on `plugins-changed`), or
            // declined; anything else (git missing) is tried again at the
            // next `files-changed`, turn or Refresh, not on every render.
            Err(_) => {
                sh.git_blocked = !matches!(host::capability("process"), CapabilityState::Allowed);
            }
        }
    }

    /// git process `id` answered `job` about `root`.
    pub fn git_finished(&mut self, id: &str, job: Job, root: &str) {
        let out = Output::new(id).read_string();
        process::forget(id);
        // An answer about a folder no longer shown.
        if self.root.as_deref() != Some(root) {
            match job {
                Job::Marks => self.marks_stale = true,
                Job::Worktrees => self.worktrees_stale = true,
            }
            return;
        }
        match job {
            Job::Worktrees => {
                let prev_main = self.worktrees.first().and_then(|w| w.branch.clone());
                let had_root = self.worktrees_root.as_deref() == Some(root);
                self.worktrees = git::parse_worktrees(&out);
                self.worktrees_root = Some(root.to_owned());
                self.worktrees_at = host::now();
                let new_main = self.worktrees.first().and_then(|w| w.branch.as_deref());
                if had_root && new_main != prev_main.as_deref() {
                    self.marks_stale = true;
                }
            }
            Job::Marks => {
                let marks = git::parse_changes(&out);
                if marks != self.marks {
                    self.marks = marks;
                    self.rows_dirty = true;
                }
            }
        }
    }

    /// Show the next (or previous) worktree of the folder's repository,
    /// pinned, from the one shown (or from the start).
    pub fn step_worktree(&mut self, forward: bool) {
        let count = self.worktrees.len();
        if count == 0 {
            return;
        }
        let current =
            self.root.as_deref().and_then(|r| self.worktrees.iter().position(|w| w.path == r));
        let next = match (current, forward) {
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        let path = self.worktrees[next].path.clone();
        self.pin(&path);
    }

    fn fetch(&mut self, sh: &mut Shared) {
        let Some(root) = self.root.clone() else { return };
        let asked = std::mem::replace(&mut self.stale, false);
        self.fetches = self.fetches.saturating_add(1);
        // The index keeps listing a folder for a while after it's removed (a
        // worktree cleaned up after merging), so look for it, unless the
        // pane follows the thread you're in. The worker's listing says so
        // off the main thread, when something changed (not on every poll
        // while the host indexes: each answer draws the pane, which would
        // poll again); else read it here.
        if !(self.saved.follow && self.saved.pinned.is_none()) && self.listed {
            if sh.use_worker() {
                self.relist |= asked;
            } else if host::read_folder(&root).is_err() && folder_gone(&root) {
                self.gone = true;
                return;
            }
        }
        let files = host::search_files(&root, "", MAX_FILES);
        let fingerprint = fingerprint(&files);
        // Listing reads the disk (on the main thread without a worker), so
        // the timer re-lists only when the index saw files come or go (and
        // on the first fetch). Expanding a folder, Refresh and a finished
        // turn list right away.
        let changed = fingerprint != self.fingerprint || files.len() != self.files.len();
        if changed {
            self.fingerprint = fingerprint;
            if !self.listed {
                self.tree = Dir::build(&files);
            }
            self.files = files;
            self.rows_dirty = true;
        }
        if changed || asked || self.relist {
            self.list_failed = false;
        }
        if changed || (!self.listed && !self.list_failed) || self.relist {
            self.relist = false;
            self.list_tree(sh);
        }
        if !self.saved.filter.is_empty() {
            self.refresh_matches();
        }
    }

    /// List the tree with `read_folder`: the root and every expanded folder.
    /// While reading isn't allowed (asked, or declined) the index's tree stays.
    pub fn list_tree(&mut self, sh: &mut Shared) {
        let Some(root) = self.root.clone() else { return };
        if sh.waiting || sh.declined {
            return;
        }
        let empty = BTreeSet::new();
        let expanded = self.saved.expanded.get(&root).unwrap_or(&empty);
        // Off the main thread when we may read files: the answer comes back
        // as a `worker-message` (see `listing`). One at a time: what's asked
        // meanwhile is listed once it's back (unless it's lost: its worker
        // was stopped, say).
        if sh.use_worker() {
            let now = host::now();
            if self.listing_since.is_some_and(|at| now.saturating_sub(at) < LISTING_LOST_SECS) {
                self.list_again = true;
                return;
            }
            sh.list_seq += 1;
            self.list_seq = sh.list_seq;
            let request =
                listing::request(&self.key, self.list_seq, &root, expanded, sh.show_ignored);
            if worker::post(listing::WORKER, &request).is_ok() {
                self.listing_since = Some(now);
                return;
            }
        }
        match list_dir(&root, "", expanded, sh.show_ignored) {
            Ok(tree) => self.take_tree(tree),
            Err(_) => {
                match host::capability("read-files") {
                    CapabilityState::Waiting | CapabilityState::Unasked => sh.waiting = true,
                    CapabilityState::Declined => sh.declined = true,
                    CapabilityState::Allowed => self.gone = folder_gone(&root),
                    CapabilityState::Unavailable => {}
                }
                self.lose_tree();
            }
        }
    }

    /// The worker's listing is back: show it, if it's the latest one asked
    /// for the folder shown.
    pub fn listed(&mut self, sh: &mut Shared, answer: listing::Answer) {
        if answer.seq != self.list_seq {
            return;
        }
        self.listing_since = None;
        if std::mem::take(&mut self.list_again) || self.root.as_deref() != Some(&answer.root) {
            // Out of date already: the expanded folders or the root changed.
            self.list_tree(sh);
            return;
        }
        match answer.listed {
            Listed::Tree(tree) => {
                self.list_failed = false;
                self.take_tree(tree);
            }
            Listed::Failed => {
                self.gone = false;
                self.list_failed = true;
                self.lose_tree();
            }
            Listed::Gone => {
                self.gone = true;
                self.lose_tree();
            }
        }
    }

    fn take_tree(&mut self, tree: Dir) {
        if !self.listed || tree != self.tree {
            self.tree = tree;
            self.listed = true;
            self.rows_dirty = true;
        }
    }

    /// The folder couldn't be listed: back to the index's tree.
    fn lose_tree(&mut self) {
        if self.listed {
            self.listed = false;
            self.tree = Dir::build(&self.files);
            self.rows_dirty = true;
        }
    }

    /// Refresh: look at the disk and ask git again.
    pub fn refresh(&mut self, sh: &mut Shared) {
        self.gone = false;
        self.relist = true;
        self.marks_stale = true;
        self.worktrees_stale = true;
        self.fetch(sh);
    }

    pub fn set_filter(&mut self, text: &str) {
        let text = text.trim().to_owned();
        if text == self.saved.filter {
            return;
        }
        self.saved.filter = text;
        self.changed = true;
        self.menu = None;
        self.refresh_matches();
        // Keep the selection on a match, so up/down and enter have something to work from.
        if !self.saved.filter.is_empty()
            && self.saved.selected.as_ref().is_none_or(|s| !self.matches.contains(s))
        {
            self.saved.selected = self.matches.first().cloned();
            self.save_view();
        }
    }

    fn refresh_matches(&mut self) {
        self.matches = match (&self.root, self.saved.filter.is_empty()) {
            (Some(root), false) => host::search_files(root, &self.saved.filter, MAX_MATCHES),
            _ => Vec::new(),
        };
        self.rows_dirty = true;
    }

    fn expanded_mut(&mut self) -> Option<&mut BTreeSet<String>> {
        let root = self.root.clone()?;
        self.save_view();
        Some(self.saved.expanded.entry(root).or_default())
    }

    pub fn toggle_dir(&mut self, sh: &mut Shared, path: &str) {
        self.menu = None;
        if let Some(expanded) = self.expanded_mut()
            && !expanded.remove(path)
        {
            expanded.insert(path.to_owned());
        }
        // A folder just opened needs listing.
        self.list_tree(sh);
        self.select(Some(path.to_owned()));
    }

    pub fn collapse_all(&mut self) {
        if let Some(expanded) = self.expanded_mut() {
            expanded.clear();
        }
    }

    /// Show `rel`'s diff in the Changes panel's diff view, among the
    /// changes of the thread whose folder this is.
    pub fn show_diff(&self, sh: &Shared, rel: &str) {
        if let (Some(thread), Some(path)) = (self.diff_thread(sh), self.absolute(rel)) {
            host::call_plugin(CHANGES, "show-diff", &[thread, path]);
        }
    }

    /// The thread whose changes the marks are: the pane's own, the one
    /// you're in when it follows, or for a pinned folder, a thread working
    /// in it (the one you're in first).
    fn diff_thread(&self, sh: &Shared) -> Option<String> {
        if self.saved.pinned.is_none() {
            return if self.saved.follow { sh.thread_now() } else { self.saved.thread.clone() };
        }
        let root = self.root.as_deref()?;
        let works_here = |id: &String| {
            host::thread_location(id)
                .is_some_and(|l| l.checkout.as_deref().unwrap_or(&l.dir) == root)
        };
        sh.thread_now()
            .into_iter()
            .chain(host::threads().into_iter().map(|t| t.id))
            .find(works_here)
    }

    /// Another device's view of this Mac's files (a paired computer's
    /// pane): what acts on this Mac's own window, Finder or composer
    /// (opening a file with its app, choosing a folder, mentioning) means
    /// nothing there, so it isn't offered.
    pub fn remote(&self) -> bool {
        self.key.starts_with(crate::REMOTE_PANE)
    }

    /// Put an `@mention` of `rel` in the active thread's composer (it makes
    /// the path relative to that thread's folder).
    pub fn mention(&self, rel: &str) {
        if self.remote() {
            return;
        }
        if let Some(path) = self.absolute(rel) {
            host::call_plugin("hal.composer", "mention", &[path]);
        }
    }

    /// Mention the selected file.
    pub fn mention_selected(&self) {
        if let Some(path) = &self.saved.selected {
            self.mention(path);
        }
    }

    pub fn absolute(&self, rel: &str) -> Option<String> {
        let root = self.root.as_deref()?.trim_end_matches('/');
        Some(if rel.is_empty() { root.to_owned() } else { format!("{root}/{rel}") })
    }

    // ---- Opening files ---------------------------------------------------------

    /// The tiling pane slot (`pane-<id>`) this Files pane lives in, if it's
    /// hosted by `hal.layouts`.
    fn tiling_pane(&self) -> Option<&str> {
        let slot = self.key.strip_prefix(&format!("{LAYOUTS}/"))?;
        let pane = slot.split('/').next().unwrap_or(slot);
        pane.starts_with("pane-").then_some(pane)
    }

    /// Open `reference` in a separate tab of this Files pane (in the tiling
    /// layout), else via `host::open_in_tab`.
    fn open_in_pane_tab(&self, reference: &str) {
        let tiling = host::views().iter().any(|v| v.slot == "layout" && v.plugin == LAYOUTS);
        if tiling && let Some(pane) = self.tiling_pane() {
            host::call_plugin(
                LAYOUTS,
                "open-at",
                &[
                    reference.to_owned(),
                    "--tab".into(),
                    "--pane".into(),
                    pane.to_owned(),
                    "--focus".into(),
                ],
            );
        } else {
            host::open_in_tab(reference);
        }
    }

    /// Show `rel` in the viewer. A plain click (or Enter) shows it in a
    /// preview tab of this Files pane, reusing the tab showing the file this
    /// pane opened last so one tab follows the clicks. ⌘-click places a new
    /// pane; ⌘⇧-click opens a separate tab in this pane.
    pub fn open_file(&mut self, rel: &str) {
        let Some(path) = self.absolute(rel) else { return };
        let reference = Ref::file(path.clone()).as_string();
        let modifiers = host::click_modifiers();
        let held = |key: &str| modifiers.iter().any(|m| m == key);
        if held("cmd") && held("shift") {
            self.open_in_pane_tab(&reference);
            return;
        }
        if held("cmd") {
            host::open_choosing(&reference);
            return;
        }
        let previous = self.saved.opened.replace(path).map(|p| Ref::file(p).as_string());
        self.save_view();
        let views = host::views();
        let tiling = views.iter().any(|v| v.slot == "layout" && v.plugin == LAYOUTS);
        if tiling && let Some(pane) = self.tiling_pane() {
            let mut args = vec![pane.to_owned(), reference];
            if let Some(previous) = previous {
                args.push(previous);
            }
            host::call_plugin(LAYOUTS, "preview-in-tab", &args);
        } else if views.iter().any(|v| v.reference == reference) {
            host::open(&reference, Placement::Auto);
        } else {
            host::open_in_tab(&reference);
        }
    }

    /// Enter in the filter: open the selected file, or fold the folder.
    pub fn open_selected(&mut self, sh: &mut Shared) {
        let Some(path) = self.saved.selected.clone() else { return };
        if self.files.binary_search(&path).is_ok() {
            self.open_file(&path);
            self.reveal(&path);
        } else {
            self.toggle_dir(sh, &path);
        }
    }

    // ---- Selection ------------------------------------------------------------

    pub fn select(&mut self, path: Option<String>) {
        self.saved.selected = path;
        self.save_view();
    }

    pub fn open_menu(&mut self, path: &str) {
        self.menu = Some(path.to_owned());
        self.select(Some(path.to_owned()));
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
        self.rows_dirty = true;
    }

    pub fn toggle_projects_menu(&mut self) {
        self.projects_menu = !self.projects_menu;
        // Worktrees come and go: list them afresh each time it opens.
        self.worktrees_stale |= self.projects_menu;
    }

    pub fn close_projects_menu(&mut self) {
        self.projects_menu = false;
    }

    /// Up/down through the rows on screen.
    pub fn move_selection(&mut self, delta: isize) {
        let paths: Vec<&str> = if self.saved.filter.is_empty() {
            self.rows.iter().filter_map(|k| Row::parse(k)).map(|r| r.path).collect()
        } else {
            self.matches.iter().map(String::as_str).collect()
        };
        if paths.is_empty() {
            return;
        }
        let current =
            self.saved.selected.as_deref().and_then(|s| paths.iter().position(|p| *p == s));
        let next = match current {
            Some(ix) => ix.saturating_add_signed(delta).min(paths.len() - 1),
            None if delta > 0 => 0,
            None => paths.len() - 1,
        };
        let next = paths[next].to_owned();
        self.select(Some(next));
        self.scroll_to_selected();
    }

    /// Bring the selected row into view.
    fn scroll_to_selected(&mut self) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let Some(selected) = self.saved.selected.as_deref() else { return };
        if let Some(ix) =
            self.rows.iter().position(|k| Row::parse(k).is_some_and(|r| r.path == selected))
        {
            host::scroll_to_child(&self.list_id(), u32::try_from(ix).unwrap_or(u32::MAX));
        }
    }

    /// A key the tree took (`set_view_keys`).
    pub fn tree_key(&mut self, sh: &mut Shared, input: &InputState, key: &str) {
        let Some(name) = sh.tree_keys.resolve(&crate::VIEW_KEYS, input, key) else {
            return;
        };
        if name == "mention" {
            self.mention_selected();
            return;
        }
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let selected = self.saved.selected.clone();
        // The selected row's (folder, unfolded, mark), as drawn.
        let row = selected.as_deref().and_then(|s| {
            self.rows
                .iter()
                .filter_map(|k| Row::parse(k))
                .find(|r| r.path == s)
                .map(|r| (r.dir, r.expanded, r.mark))
        });
        let (dir, unfolded, mark) = row.unwrap_or_default();
        match (name, selected) {
            ("next", _) => self.move_selection(1),
            ("prev", _) => self.move_selection(-1),
            ("filter", _) => host::focus_input(&self.filter_id()),
            ("diff", Some(path)) if !dir && mark != Mark::None => self.show_diff(sh, &path),
            ("open", Some(path)) if dir => self.toggle_dir(sh, &path),
            ("open", Some(path)) if row.is_some() => self.open_file(&path),
            ("unfold", Some(path)) if dir && !unfolded => self.toggle_dir(sh, &path),
            ("fold", Some(path)) if dir && unfolded => self.toggle_dir(sh, &path),
            // From a file or a folded folder: up to the folder holding it.
            ("fold", Some(path)) if self.saved.filter.is_empty() => {
                if let Some((parent, _)) = path.rsplit_once('/') {
                    self.select(Some(parent.to_owned()));
                    self.scroll_to_selected();
                }
            }
            _ => {}
        }
    }

    /// Esc in the filter: clear it, or with nothing typed, hand the keyboard
    /// to the tree.
    pub fn escape_filter(&mut self) {
        if self.saved.filter.is_empty() {
            if let Some(view) = self.view {
                host::focus_view_itself(view);
            }
        } else {
            host::set_input_text(&self.filter_id(), "");
            self.set_filter("");
        }
    }

    /// Show a path in the tree: clear the filter, expand its folders, select it.
    pub fn reveal(&mut self, path: &str) {
        host::set_input_text(&self.filter_id(), "");
        self.saved.filter.clear();
        self.matches.clear();
        if let Some(expanded) = self.expanded_mut() {
            let mut prefix = String::new();
            let mut parts = path.split('/').peekable();
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    break;
                }
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                expanded.insert(prefix.clone());
            }
        }
        self.select(Some(path.to_owned()));
    }

    // ---- Rows -----------------------------------------------------------------

    pub fn rebuild_rows(&mut self) {
        self.rows_dirty = false;
        self.rows.clear();
        let selected = self.saved.selected.as_deref();
        let menu = self.menu.as_deref();
        if !self.saved.filter.is_empty() {
            for path in &self.matches {
                let row = Row {
                    flat: true,
                    dir: false,
                    ignored: false,
                    expanded: false,
                    selected: selected == Some(path.as_str()),
                    menu: menu == Some(path.as_str()),
                    mark: self.marks.get(path).copied().unwrap_or_default(),
                    depth: 0,
                    path,
                };
                self.rows.push(row.key());
            }
            return;
        }
        let empty = BTreeSet::new();
        let expanded =
            self.root.as_ref().and_then(|r| self.saved.expanded.get(r)).unwrap_or(&empty);
        let mut rows = Vec::new();
        flatten(&self.tree, "", 0, expanded, &self.marks, selected, menu, &mut rows);
        self.rows = rows;
    }

    // ---- Pieces ---------------------------------------------------------------

    /// One row of the list: see [`Row`].
    pub fn row(&self, key: &str) -> El {
        let Some(row) = Row::parse(key) else {
            return div();
        };
        let name = row.path.rsplit('/').next().unwrap_or(row.path);
        // Indent outside the highlight so nested rows don't carry a wide blank
        // bar on the left; files also skip the 12px chevron + 5px gap slot so
        // their icons stay aligned with sibling folders.
        let indent = if row.flat {
            0.
        } else {
            row.depth as f32 * crate::INDENT + if row.dir { 0. } else { 17. }
        };
        let mut el = div()
            .id(format!("row:{}", row.path))
            .flex_row()
            .items_center()
            .min_w_0()
            .gap(5.)
            .h(ROW_H)
            .px(6.)
            .rounded(5.)
            .when(row.selected, |d| d.bg("surface-raised").text_color("text"))
            .when(!row.selected, |d| d.text_color("text-muted"))
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_click(action(if row.dir { "toggle-dir" } else { "open-file" }, row.path))
            .on_right_click(action("menu", row.path))
            .when(row.ignored, |d| d.opacity(0.55))
            .tooltip(row.path.to_owned());
        // Drag a file onto a pane to open it there.
        if !row.dir
            && let Some(path) = self.absolute(row.path)
        {
            el = el.draggable_reference(Ref::file(path));
        }

        // A changed file: its diff is a click away.
        let diff = (!row.dir && row.mark != Mark::None).then(|| {
            icon_button("pencil")
                .size(20.)
                .tooltip("Show diff")
                .on_click(action("show-diff", row.path))
        });
        if row.flat {
            // A filter match: the file name, then its folder.
            let folder = row.path.rsplit_once('/').map_or("", |(dir, _)| dir);
            el = el
                .child(icon("file").size(13.).text_color("text-faint"))
                .child(
                    crate::mark_color(div().flex_none().max_w(220.).truncate(), row.mark)
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color("text-faint")
                        .child(folder.to_owned()),
                );
        } else {
            el = el
                .when(row.dir, |d| {
                    d.child(
                        icon(if row.expanded { "chevron-down" } else { "chevron-right" })
                            .size(12.)
                            .text_color("text-faint"),
                    )
                })
                .child(
                    icon(match (row.dir, row.expanded) {
                        (true, true) => "folder-open",
                        (true, false) => "folder",
                        _ => "file",
                    })
                    .size(13.)
                    .text_color(if row.dir { "accent" } else { "text-faint" }),
                )
                .child(if row.dir {
                    div().flex_1().min_w_0().truncate().child(name.to_owned())
                } else {
                    crate::mark_color(div().flex_1().min_w_0().truncate(), row.mark)
                        .child(name.to_owned())
                })
                .when_some(crate::mark_token(row.mark).filter(|_| row.dir), |d, color| {
                    d.child(div().flex_none().size(6.).rounded(3.).bg(color))
                });
        }
        let pill = el
            .when_some(diff, |d, diff| d.child(diff))
            .when(row.menu, |d| d.child(self.context_menu(row.path, row.dir, row.mark)));
        div().w_full().flex_row().items_center().pl(indent).child(pill)
    }

    /// It shows nothing because it follows a workspace about another
    /// computer's thread or project (not a thread named for it): what its
    /// pane hands over to that computer's Files
    /// (`hal_sdk::remote::hand_over`).
    pub fn follows_remote(&self, sh: &Shared) -> bool {
        self.follows_remote_at(&sh.here())
    }

    /// [`Pane::follows_remote`] where the workspace is about `here`.
    fn follows_remote_at(&self, here: &Here) -> bool {
        self.root.is_none()
            && (self.saved.follow || self.saved.thread.is_none())
            && self.saved.pinned.as_deref().is_none_or(hal_sdk::is_remote)
            && here.remote()
    }

    /// It would show a thread or project on another computer.
    fn shows_remote(&self, sh: &Shared) -> bool {
        match (&self.saved.thread, self.saved.follow) {
            (Some(thread), false) => hal_sdk::is_remote(thread),
            _ => sh.here().remote(),
        }
    }

    /// The filter box, the tree (or filter matches) and the selection footer;
    /// a line of the tree's keys while it has the keyboard (`focused`).
    /// `handing`: why it's waiting while its pane is handed over to another
    /// computer's Files, which it says instead of that it can't show them.
    pub fn tree_column(&self, sh: &Shared, focused: bool, handing: Option<&str>) -> El {
        let filter_keys = filter_intercept_keys(sh);
        let body = match &self.root {
            None if self.shows_remote(sh) => {
                empty_state(handing.unwrap_or(hal_sdk::remote::NOT_HERE), handing.is_none())
            }
            None => empty_state("Open a thread to see its project's files.", true),
            Some(_) if self.gone => gone_state(),
            Some(_) if self.files.is_empty() && !self.listed => {
                empty_state(if self.indexing() { "Indexing…" } else { "No files here." }, false)
            }
            Some(_) if !self.saved.filter.is_empty() && self.matches.is_empty() => {
                empty_state("No matching files.", false)
            }
            Some(_) => div().flex_1().min_h_0().px(4.).child(list(
                self.list_id(),
                self.rows.clone(),
                false,
            )),
        };

        div()
            .size_full()
            .flex_col()
            .text_sm()
            .child(self.header(sh))
            .child(
                div().px(8.).pb(6.).child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(8.)
                        .py(4.)
                        .rounded(6.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .child(icon("search").size(12.).text_color("text-faint"))
                        .child(
                            div().flex_1().min_w_0().child(
                                text_input(self.filter_id(), "Filter files")
                                    .max_lines(1)
                                    .intercept(&filter_keys),
                            ),
                        ),
                ),
            )
            .child(body)
            .when(self.files.len() >= MAX_FILES as usize, |d| {
                d.child(
                    div()
                        .px(12.)
                        .py(4.)
                        .text_xs()
                        .text_color("warning")
                        .child("Showing the first 30,000 files"),
                )
            })
            .when_some(self.saved.selected.clone(), |d, sel| d.child(footer(&sel, self.remote())))
            .child(key_hints(focused, self.remote()))
    }

    /// What the header says it shows besides the folder: "pinned",
    /// "following", or the title of the thread it stays on.
    fn shows_what(&self) -> Option<String> {
        if self.saved.pinned.is_some() {
            return Some("pinned".into());
        }
        if self.saved.follow {
            return Some("following".into());
        }
        let thread = host::thread(self.saved.thread.as_deref()?)?;
        Some(thread.title.unwrap_or_else(|| "New thread".into()))
    }

    fn header(&self, sh: &Shared) -> El {
        let name = self
            .root
            .as_deref()
            .map(|r| r.trim_end_matches('/').rsplit('/').next().unwrap_or(r).to_owned())
            .unwrap_or_else(|| "Files".into());
        let mut title = div()
            .flex_row()
            .items_center()
            .gap(6.)
            .min_w_0()
            .px(6.)
            .py(3.)
            .rounded(6.)
            .medium()
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .on_click("projects-menu")
            .when_some(self.root.clone(), |d, root| d.tooltip(root))
            .child(icon("folder-open").size(14.).text_color("accent").flex_none())
            // The name gives way before the buttons beside the title do: in a
            // narrow pane, or with large text, it truncates.
            .child(div().min_w_0().max_w(180.).truncate().child(name))
            .when_some(self.shows_what(), |d, what| {
                d.child(div().min_w_0().truncate().text_xs().text_color("text-faint").child(what))
            })
            .child(icon("chevron-down").size(12.).text_color("text-faint").flex_none());
        if self.projects_menu {
            title = title.child(self.projects_menu(sh));
        }
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(6.)
            .child(div().flex_1().min_w_0().flex_row().child(title))
            .child(icon_button("rows").tooltip("Collapse all folders").on_click("collapse-all"))
            .child(icon_button("refresh").tooltip("Refresh").on_click("refresh"))
    }

    fn projects_menu(&self, sh: &Shared) -> El {
        let free = self.saved.pinned.is_none();
        let on_yours = free
            && !self.saved.follow
            && self.saved.thread.is_some()
            && self.saved.thread == sh.thread_now();
        let mut menu =
            menu_box(OverlayAnchor::BelowLeft, "close-projects-menu", "projects-menu-box")
                .child(menu_item("The thread you're in", on_yours, "this-thread".into()))
                .child(menu_item(
                    "Follow the thread you're in",
                    free && self.saved.follow,
                    "follow".into(),
                ));
        let projects = host::projects();
        if !projects.is_empty() {
            menu = menu.child(menu_heading("Projects"));
        }
        for project in projects {
            let current = self.saved.pinned.as_deref() == Some(project.path.as_str());
            menu = menu.child(
                ui::menu_item(&project.name)
                    .icon("folder")
                    .selected(current)
                    .tooltip(project.path.clone())
                    .on_click(action("pin", &project.path)),
            );
            // Its extra folders (Settings → Projects), pinned the same way.
            for folder in host::project_folders(&project.path) {
                let current = self.saved.pinned.as_deref() == Some(folder.as_str());
                let name = folder.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&folder);
                menu = menu.child(
                    ui::menu_item(name)
                        .icon("folder")
                        .selected(current)
                        .tooltip(folder.clone())
                        .on_click(action("pin", &folder)),
                );
            }
        }
        if !self.worktrees.is_empty() {
            menu = menu.child(menu_heading("Worktrees"));
        }
        for worktree in &self.worktrees {
            let current = self.root.as_deref() == Some(worktree.path.as_str());
            let tip = match &worktree.branch {
                Some(branch) => format!("{branch}\n{}", worktree.path),
                None => format!("detached\n{}", worktree.path),
            };
            menu = menu.child(
                ui::menu_item(worktree.name())
                    .icon("git-branch")
                    .selected(current)
                    .tooltip(tip)
                    .on_click(action("pin", &worktree.path)),
            );
        }
        if self.remote() {
            return menu;
        }
        menu.child(menu_separator())
            .child(ui::menu_item("Open folder…").icon("folder-open").on_click("open-project"))
    }

    fn context_menu(&self, path: &str, dir: bool, mark: Mark) -> El {
        let here = !self.remote();
        let item = |label: &str, act: String| ui::menu_item(label).on_click(act);
        let mut menu = menu_box(OverlayAnchor::BelowLeft, "close-menu", "row-menu")
            .child(item("Copy relative path", action("copy-rel", path)))
            .child(item("Copy full path", action("copy-abs", path)))
            .when(here, |m| m.child(item("Mention in composer", action("mention", path))));
        menu = menu.child(menu_separator());
        if here {
            let open_in = format!("Open in {}", hal_sdk::util::file_manager());
            menu = menu.child(item(
                if dir { &open_in } else { "Open with default app" },
                action("open", path),
            ));
        }
        if !dir && mark != Mark::None {
            menu = menu.child(item("Show diff", action("show-diff", path)));
        }
        if !dir && here {
            menu = menu.child(item("Open containing folder", action("open-folder-of", path)));
        }
        if !dir {
            menu = menu.child(item("Open in a new pane", action("open-in-pane", path)));
            menu = menu.child(item("Open in a new tab", action("open-in-tab", path)));
        }
        if !self.saved.filter.is_empty() {
            menu = menu.child(item("Show in tree", action("reveal", path)));
        }
        menu
    }

    /// Handle one of the row, menu and header actions (`<name>:<arg>`).
    /// Returns false if it isn't one.
    pub fn act(&mut self, sh: &mut Shared, name: &str, arg: &str) -> bool {
        match name {
            "toggle-dir" => self.toggle_dir(sh, arg),
            "select" => {
                self.menu = None;
                self.select(Some(arg.to_owned()));
            }
            "open-file" => {
                self.menu = None;
                self.select(Some(arg.to_owned()));
                self.open_file(arg);
            }
            // From the menu or footer ("mention:<path>"), or the command.
            "mention" => {
                self.close_menu();
                if arg.is_empty() {
                    self.mention_selected();
                } else {
                    self.mention(arg);
                }
            }
            "open-in-pane" => {
                self.close_menu();
                if let Some(path) = self.absolute(arg) {
                    host::open(&Ref::file(path).as_string(), Placement::Beside);
                }
            }
            "open-in-tab" => {
                self.close_menu();
                if let Some(path) = self.absolute(arg) {
                    self.open_in_pane_tab(&Ref::file(path).as_string());
                }
            }
            "show-diff" => {
                self.close_menu();
                self.show_diff(sh, arg);
            }
            "menu" => self.open_menu(arg),
            "close-menu" => self.close_menu(),
            "copy-rel" => {
                host::copy_to_clipboard(arg);
                self.close_menu();
            }
            "copy-abs" => {
                if let Some(path) = self.absolute(arg) {
                    host::copy_to_clipboard(&path);
                }
                self.close_menu();
            }
            "open" => {
                if let Some(path) = self.absolute(arg).filter(|_| !self.remote()) {
                    host::open_url(&file_url(&path));
                }
                self.close_menu();
            }
            "open-folder-of" => {
                let parent = arg.rsplit_once('/').map_or("", |(dir, _)| dir);
                if let Some(path) = self.absolute(parent).filter(|_| !self.remote()) {
                    host::open_url(&file_url(&path));
                }
                self.close_menu();
            }
            "reveal" => {
                self.close_menu();
                self.reveal(arg);
            }
            "collapse-all" => self.collapse_all(),
            "refresh" => self.refresh(sh),
            "projects-menu" => self.toggle_projects_menu(),
            "close-projects-menu" => self.close_projects_menu(),
            "next-worktree" => self.step_worktree(true),
            "previous-worktree" => self.step_worktree(false),
            "this-thread" => self.show_thread(sh.thread_now()),
            "follow" => self.follow(),
            "pin" => self.pin(arg),
            _ => return false,
        }
        true
    }
}

/// Whether the plain Files panel is open somewhere.
pub fn panel_shown() -> bool {
    shown(PANEL)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MarksPlan<'a> {
    /// Known to be inside the main checkout: marks are always empty.
    SkipMain,
    /// Pass the cached main checkout branch as `$1` to [`git::CHANGES`].
    WithMain(&'a str),
    /// Main branch isn't cached (or is being refreshed): let [`git::CHANGES`] ask git.
    Fallback,
}

/// Which entry of `worktrees` owns `root`: the longest matching path prefix
/// so a linked worktree nested inside the main checkout (`.hal/worktrees/…`)
/// resolves to itself rather than to the main checkout.
fn owning_worktree(root: &str, worktrees: &[Worktree]) -> Option<usize> {
    let root = root.trim_end_matches('/');
    worktrees
        .iter()
        .enumerate()
        .filter_map(|(ix, wt)| {
            let path = wt.path.trim_end_matches('/');
            hal_sdk::path::is_within(root, path).then_some((ix, path.len()))
        })
        .max_by_key(|&(_, len)| len)
        .map(|(ix, _)| ix)
}

/// How [`Pane::run_git`] should compute marks for `root` given `worktrees`.
fn marks_plan<'a>(root: &str, worktrees_fresh: bool, worktrees: &'a [Worktree]) -> MarksPlan<'a> {
    if !worktrees_fresh {
        return MarksPlan::Fallback;
    }
    match owning_worktree(root, worktrees) {
        Some(0) => MarksPlan::SkipMain,
        Some(_) => match worktrees.first().and_then(|w| w.branch.as_deref()) {
            Some(main) if !main.is_empty() => MarksPlan::WithMain(main),
            _ => MarksPlan::Fallback,
        },
        None => MarksPlan::Fallback,
    }
}

/// Keys the filter input intercepts so navigation and mention work while filtering.
fn filter_intercept_keys(sh: &Shared) -> Vec<&str> {
    let mut keys = vec!["escape", "up", "down", "enter"];
    keys.extend(sh.mention_keys.iter().flatten().map(String::as_str));
    keys
}

/// The tree's keys, as bound now, in a faint line (keeps its height when unfocused).
fn key_hints(focused: bool, remote: bool) -> El {
    div().flex_none().px(10.).pb(4.).text_xs().text_color("text-faint").truncate().child(
        keys::hint_text(focused, " · ", || {
            let key = keys::pretty;
            let mention = keys::pretty("mention");
            let hints = [
                Some((format!("{}{}", key("prev"), key("next")), "move")),
                Some((key("open"), "open")),
                Some((format!("{}{}", key("fold"), key("unfold")), "fold")),
                (!remote).then_some((mention, "mention")),
                Some((key("diff"), "diff")),
                Some((key("filter"), "filter")),
            ];
            hints.into_iter().flatten()
        }),
    )
}

fn footer(selected: &str, remote: bool) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .border_t(1.)
        .border_color("border")
        .px(10.)
        .py(5.)
        .text_xs()
        .text_color("text-faint")
        .child(div().flex_1().min_w_0().truncate().mono().child(sel_text(selected.to_owned())))
        .when(!remote, |d| {
            d.child(
                icon_button("message")
                    .size(20.)
                    .tooltip("Mention in composer")
                    .on_click(action("mention", selected)),
            )
        })
        .child(
            icon_button("copy")
                .size(20.)
                .tooltip("Copy relative path")
                .on_click(action("copy-rel", selected)),
        )
}

#[cfg(test)]
mod tests {
    use hal_sdk::json::Persist;

    use super::*;

    fn view(id: u64, plugin: &str, reference: &str, parent: Option<u64>, slot: &str) -> ViewEntry {
        ViewEntry {
            id,
            plugin: plugin.into(),
            surface: String::new(),
            reference: reference.into(),
            props: "{}".into(),
            parent,
            slot: slot.into(),
        }
    }

    fn screen() -> Vec<ViewEntry> {
        vec![
            view(1, "hal.layouts", "", None, "layout"),
            view(2, "hal.conversation", "thread:a", Some(1), "pane-3"),
            view(3, "hal.composer", "panel:hal.composer/composer", Some(2), "composer"),
            view(4, "hal.files", "panel:hal.files/files", Some(1), "pane-7"),
            view(5, "hal.sidebar", "panel:hal.sidebar/sidebar", Some(1), "sidebar"),
        ]
    }

    #[test]
    fn a_thread_shows_where_it_works() {
        let home = "/r";
        // Not moved, or moved into a subfolder: its own folder.
        assert_eq!(thread_folder(home, None), "/r");
        assert_eq!(thread_folder(home, Some(("/r", Some("/r"), false))), "/r");
        assert_eq!(thread_folder(home, Some(("/r/src", Some("/r"), false))), "/r");
        // Into a worktree, even one kept inside the main checkout: the worktree.
        let wt = "/r/.claude/worktrees/x";
        assert_eq!(thread_folder(home, Some((wt, Some(wt), true))), wt);
        assert_eq!(thread_folder(home, Some(("/r/.claude/worktrees/x/src", Some(wt), true))), wt);
        // Somewhere else: that checkout's top, or the folder outside git.
        assert_eq!(thread_folder(home, Some(("/other/a", Some("/other"), false))), "/other");
        assert_eq!(thread_folder(home, Some(("/tmp/x", None, false))), "/tmp/x");
        // `/rx` isn't inside `/r`.
        assert_eq!(thread_folder(home, Some(("/rx", None, false))), "/rx");
        // On Windows: drive-rooted, and the drive's case doesn't matter.
        let home = "C:/code/r";
        assert_eq!(thread_folder(home, Some(("c:/code/r/src", None, false))), home);
        assert_eq!(thread_folder(home, Some(("C:/code/rx", None, false))), "C:/code/rx");
    }

    #[test]
    fn panes_are_keyed_by_who_mounted_them_and_where() {
        let views = screen();
        assert_eq!(pane_key(&views, 4).as_deref(), Some("hal.layouts/pane-7"));
        // Not drawn yet: unknown until the next frame.
        assert_eq!(pane_key(&views, 9), None);
        assert_eq!(pane_of_id("filter:hal.layouts/pane-7"), Some("hal.layouts/pane-7"));
        assert_eq!(pane_of_id("files:hal.layouts/pane-7"), Some("hal.layouts/pane-7"));
        assert_eq!(pane_of_id("something"), None);
    }

    #[test]
    fn a_view_belongs_to_the_thread_holding_it() {
        let views = screen();
        assert_eq!(thread_of_view(&views, 2).as_deref(), Some("a"));
        // The composer inside the conversation.
        assert_eq!(thread_of_view(&views, 3).as_deref(), Some("a"));
        assert_eq!(thread_of_view(&views, 4), None);
        assert_eq!(thread_of_view(&views, 5), None);
        assert_eq!(thread_of_view(&views, 9), None);
    }

    #[test]
    fn the_first_pane_carries_on_with_the_old_panel_state() {
        // What the one panel saved before panes had their own.
        let legacy = json::Value::parse(
            r#"{"pinned":"/w","expanded":{"/w":["src"]},"selected":"src/a.rs"}"#,
        )
        .and_then(|v| Saved::from_json(&v));
        let pane = Pane::new("k".into(), &Here::Thread("t".into()), legacy);
        assert_eq!(pane.saved.thread.as_deref(), Some("t"));
        assert_eq!(pane.saved.pinned.as_deref(), Some("/w"));
        assert_eq!(pane.saved.selected.as_deref(), Some("src/a.rs"));
        assert!(pane.saved.expanded["/w"].contains("src"));
        assert!(!pane.saved.follow);
        // A new one starts on its thread with nothing else.
        let pane = Pane::new("k2".into(), &Here::Thread("u".into()), None);
        assert_eq!(pane.saved, Saved { thread: Some("u".into()), ..Saved::default() });
        assert_eq!((pane.filter_id(), pane.list_id()), ("filter:k2".into(), "files:k2".into()));
        // In a workspace about a project but none of its threads: pinned to it.
        let pane = Pane::new("k3".into(), &Here::Project("/p".into()), None);
        assert_eq!(pane.saved, Saved { pinned: Some("/p".into()), ..Saved::default() });
        let pane = Pane::new("k4".into(), &Here::Nothing, None);
        assert_eq!(pane.saved, Saved::default());
        // Another computer's project or thread isn't a folder here: nothing
        // pinned or kept, so the pane follows the workspace (and hands over).
        for here in [Here::Project("remote:b1:/w/app".into()), Here::Thread("remote:b1:t1".into())]
        {
            let pane = Pane::new("k5".into(), &here, None);
            assert_eq!(pane.saved, Saved::default(), "{here:?}");
        }
    }

    #[test]
    fn only_a_pane_following_another_computers_workspace_hands_over() {
        let on_b = Here::Project("remote:b1:/w/app".into());
        let following = Pane::new("k1".into(), &on_b, None);
        assert!(following.follows_remote_at(&on_b));
        assert!(following.follows_remote_at(&Here::Thread("remote:b1:t1".into())));
        // This device's workspace: it shows its folder.
        assert!(!following.follows_remote_at(&Here::Project("/w/app".into())));
        // Pinned to this device's folder, or bound to a thread by name:
        // what it shows stays, whatever the workspace is about.
        let pinned = Pane::new("k2".into(), &Here::Project("/w/app".into()), None);
        assert!(!pinned.follows_remote_at(&on_b));
        let bound = Pane::new("k3".into(), &Here::Thread("t1".into()), None);
        assert!(!bound.follows_remote_at(&on_b));
    }

    #[test]
    fn only_what_a_pane_shows_lasts_after_quitting() {
        let saved = Saved {
            thread: Some("t".into()),
            pinned: Some("/w".into()),
            expanded: BTreeMap::from([("/w".into(), BTreeSet::from(["src".into()]))]),
            selected: Some("a".into()),
            filter: "lib".into(),
            opened: Some("/w/a".into()),
            ..Saved::default()
        };
        let lasting = saved.lasting();
        assert_eq!((lasting.selected, lasting.filter, lasting.opened), (None, String::new(), None));
        assert_eq!(
            (lasting.thread, lasting.pinned, lasting.expanded),
            (saved.thread, saved.pinned, saved.expanded)
        );
    }

    #[test]
    fn filter_intercept_includes_populated_mention_keys() {
        let mut sh = Shared::default();
        assert_eq!(filter_intercept_keys(&sh), ["escape", "up", "down", "enter"]);
        sh.mention_keys = Some(vec!["alt-enter".into()]);
        assert_eq!(filter_intercept_keys(&sh), ["escape", "up", "down", "enter", "alt-enter"]);
    }

    #[test]
    fn saved_round_trips() {
        let saved = Saved {
            thread: Some("t".into()),
            folder: Some("/w".into()),
            pinned: None,
            follow: true,
            expanded: BTreeMap::from([("/w".into(), BTreeSet::from(["src".into()]))]),
            selected: Some("a".into()),
            filter: "lib".into(),
            opened: Some("/w/a".into()),
            seen: 42,
        };
        assert_eq!(Saved::from_json(&saved.to_json()), Some(saved));
    }

    #[test]
    fn marks_plan_reuses_cached_main_branch_safely() {
        let wt = |path: &str, branch: Option<&str>| Worktree {
            path: path.into(),
            branch: branch.map(str::to_owned),
        };
        let worktrees = vec![
            wt("/r", Some("main")),
            wt("/r/.hal/worktrees/a", Some("topic")),
            wt("/other/wt-b", None),
        ];
        // Stale or unknown worktrees always fall back to asking git.
        assert_eq!(marks_plan("/r/.hal/worktrees/a", false, &worktrees), MarksPlan::Fallback);
        assert_eq!(marks_plan("/r", false, &worktrees), MarksPlan::Fallback);
        // Main checkout (or a subfolder of it) never has marks.
        assert_eq!(marks_plan("/r", true, &worktrees), MarksPlan::SkipMain);
        assert_eq!(marks_plan("/r/src", true, &worktrees), MarksPlan::SkipMain);
        // Nested linked worktree resolves to itself, not to `/r`, and passes `main`.
        assert_eq!(
            marks_plan("/r/.hal/worktrees/a", true, &worktrees),
            MarksPlan::WithMain("main")
        );
        assert_eq!(
            marks_plan("/r/.hal/worktrees/a/src", true, &worktrees),
            MarksPlan::WithMain("main")
        );
        assert_eq!(marks_plan("/other/wt-b", true, &worktrees), MarksPlan::WithMain("main"));
        // Unmatched path (e.g. via symlink) or detached main falls back.
        assert_eq!(marks_plan("/symlink/wt", true, &worktrees), MarksPlan::Fallback);
        let detached_main = vec![wt("/r", None), wt("/r/.hal/worktrees/a", Some("topic"))];
        assert_eq!(marks_plan("/r/.hal/worktrees/a", true, &detached_main), MarksPlan::Fallback);
    }
}
