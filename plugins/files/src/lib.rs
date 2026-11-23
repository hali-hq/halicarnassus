//! Files: the project of the thread you're in, as a folder tree.
//!
//! The tree is listed with `host::read_folder` (the root and each expanded
//! folder), which needs the "read-files" capability: the user is asked the
//! first time. Entries git ignores are hidden unless Settings → Files says to
//! show them (then they're dimmed). Until reading is allowed, the tree is
//! built from the host's project file index instead (`host::search_files`
//! with an empty query: files that aren't ignored, up to 30,000), which also
//! serves the filter.
//!
//! The host re-indexes a project when someone asks and the index is older
//! than 15 s. While the panel is on screen it asks every few seconds: a timer
//! re-renders it, and `render` fetches when the last fetch is stale. Once the
//! panel is off screen nothing renders, so nothing re-arms the timer and the
//! polling stops by itself.
//!
//! Clicking a file opens it in the viewer (`hal.viewer`, which shows every
//! `file:` reference): in one pane beside the tree that follows the clicks,
//! like a preview. ⌘-click places a new pane, ⌘⇧-click opens a new tab.
//!
//! Expanded folders, the selection, a pinned project and the file last
//! opened are written to session state as they change, so they survive
//! reloads and crashes.
//!
//! The header's menu also lists the repository's worktrees (`git worktree
//! list`), to look into one without switching threads: picking it pins its
//! folder, live on disk, until you pick another or follow the thread again
//! (also from the keyboard: Files: Next / Previous worktree). A pinned folder
//! that's removed (a worktree merged and cleaned up) says so rather than
//! quietly following the thread.
//!
//! On a branch other than the main checkout's, files the branch added are
//! green and ones it changed amber, and folders holding them get a dot: the
//! same changes the Changes panel lists (see [`git`]). git runs as the user,
//! so this needs the "process" capability; without it there are no marks
//! and no worktrees in the menu.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    process::{self, Output, Spawn},
    *,
};

mod git;

use git::{Mark, Worktree};

const ID: &str = "hal.files";
/// The panel, as a reference.
const PANEL: &str = "panel:hal.files/files";
const STATE_KEY: &str = "view";
const FILTER: &str = "filter";
const LIST: &str = "files";
/// The layout, which can show a file in the pane showing another.
const LAYOUTS: &str = "hal.layouts";
/// The most files the host indexes per project.
const MAX_FILES: u32 = 30_000;
const MAX_MATCHES: u32 = 300;
/// Fetch the file list again once it's this old (seconds).
const REFRESH_SECS: u64 = 3;
const TICK_MS: u32 = 2_000;
/// While the project is still being indexed.
const FAST_TICK_MS: u32 = 250;
/// Ask git what the branch changed again once the marks are this old (seconds).
const MARKS_SECS: u64 = 5;
/// Setting (`host::kv_*`): show entries git ignores.
const SHOW_IGNORED_KEY: &str = "show-ignored";
const ROW_H: f32 = 24.;

/// Keys the tree takes while it has the keyboard itself (a click in it, or
/// Esc in an empty filter): (name, title, defaults). Rebindable in
/// Settings › Keybindings; `mention` is declared on its own.
const TREE_KEYS: [(&str, &str, &[&str]); 6] = [
    ("next", "Files: Select the next row", &["down", "j"]),
    ("prev", "Files: Select the previous row", &["up", "k"]),
    ("open", "Files: Open the file, or fold the folder", &["enter", "o"]),
    ("unfold", "Files: Unfold the folder", &["right", "l"]),
    ("fold", "Files: Fold the folder (from inside it: go to it)", &["left", "h"]),
    ("filter", "Files: Filter the files", &["/"]),
];
const INDENT: f32 = 14.;

/// What survives reloads and crashes.
#[derive(Default)]
struct View {
    /// Show this folder instead of following the active thread.
    pinned: Option<String>,
    /// Expanded folders per project root (paths relative to the root).
    expanded: BTreeMap<String, BTreeSet<String>>,
    /// The selected row (relative path) in the current project.
    selected: Option<String>,
    /// The file a plain click opened last (absolute): the next one replaces
    /// it in its pane.
    opened: Option<String>,
}
persist!(View { pinned, expanded, selected, opened });

/// A folder, listed or built from the index: subfolders and file names,
/// each sorted case-insensitively. Unexpanded listed folders are empty.
#[derive(Default, PartialEq)]
struct Dir {
    dirs: Vec<(String, Dir)>,
    files: Vec<String>,
    /// Names (of either) that git ignores, shown dimmed.
    ignored: BTreeSet<String>,
}

#[derive(Default)]
struct Files {
    view: View,
    /// The folder shown, absolute.
    root: Option<String>,
    /// The active thread and its folder, cached so `render` stays cheap.
    active: Option<(String, String)>,
    /// Relative paths from the index, sorted.
    files: Vec<String>,
    fingerprint: u64,
    tree: Dir,
    /// The tree came from `read_folder` (else from the index).
    listed: bool,
    /// List the tree again at the next fetch even if the index didn't change.
    relist: bool,
    /// Setting: show entries git ignores.
    show_ignored: bool,
    /// Keys of the rows on screen (see `render_item`).
    rows: Vec<String>,
    rows_dirty: bool,
    fetched_at: u64,
    /// Fetches since the root changed (the first ones may come back empty
    /// while the host indexes).
    fetches: u32,
    filter: String,
    matches: Vec<String>,
    /// The row whose context menu is open.
    menu: Option<String>,
    projects_menu: bool,
    /// Token of the pending refresh timer, if one is armed.
    timer: Option<String>,
    timer_seq: u64,
    /// Waiting for the user to allow reading files; retried on `plugins-changed`.
    waiting: bool,
    /// The user declined to let this plugin read files.
    declined: bool,
    /// Focus the filter once the panel has drawn it (it may not exist yet
    /// when the toggle command runs).
    focus_filter: bool,
    /// The keys bound to `mention` (read on first render: not in `init`).
    mention_keys: Option<Vec<String>>,
    /// What `TREE_KEYS` are bound to (read on first render, again once
    /// rebound).
    tree_keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The view that last handled an event, to give the keyboard to.
    view_id: Option<u64>,
    /// The shown folder's repository's worktrees, for the menu.
    worktrees: Vec<Worktree>,
    /// What the shown folder's branch changed: relative path → mark, folders
    /// holding changes included. Empty on the main checkout's branch.
    marks: BTreeMap<String, Mark>,
    /// git running: process id → what it's asking and the root it's for.
    jobs: BTreeMap<String, (Job, String)>,
    job_seq: u64,
    /// When the marks were last asked for (0: ask now).
    marked_at: u64,
    /// The worktree list is out of date: ask for it at the next render.
    worktrees_stale: bool,
    /// Running git waits for the user to allow it, or they declined.
    git_blocked: bool,
    /// The folder shown doesn't exist anymore.
    gone: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Worktrees,
    Marks,
}

impl Plugin for Files {
    fn manifest(&self) -> Manifest {
        let built = manifest(ID, "Files")
            .description("The project's files as a folder tree")
            .panel("files", "Files")
            .settings("settings", "Files", "folder")
            .setting("show-ignored", "Ignored files", "gitignore hidden build target node_modules show")
            .command("toggle", "Toggle files", Some("cmd-shift-e"))
            .command("collapse-all", "Files: Collapse all folders", None)
            .command("mention", "Files: Mention the selected file in the composer", None)
            .key("mention", "Mention the selected file in the composer", &["alt-enter"])
            .command("next-worktree", "Files: Show the next worktree", None)
            .command("previous-worktree", "Files: Show the previous worktree", None)
            .command("follow", "Files: Follow the active thread", None);
        TREE_KEYS
            .iter()
            .fold(built, |m, (name, title, defaults)| m.key(name, title, defaults))
            .capability("read-files")
            .capability("process")
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(view) = session::load::<View>(STATE_KEY).or_else(|| util::restore(previous)) {
            self.view = view;
        }
        self.show_ignored = host::kv_get(SHOW_IGNORED_KEY).is_some();
        // Tell this instance's timers apart from any a previous build left armed.
        self.timer_seq = host::now() * 1000;
        // git a previous build started: its answer would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        self.worktrees_stale = true;
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.view)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == "settings" {
            return self.settings(highlighted_setting(view).as_deref());
        }
        self.sync();
        self.arm_timer();
        self.sync_keys();
        if self.rows_dirty {
            self.rebuild_rows();
        }
        if std::mem::take(&mut self.focus_filter) {
            host::focus_input(FILTER);
        }
        self.tree_column(host::focused_view() == Some(view.id))
    }

    fn render_item(&mut self, _view: &ViewInfo, _list: &str, key: &str) -> El {
        let Some(row) = Row::parse(key) else {
            return div();
        };
        let name = row.path.rsplit('/').next().unwrap_or(row.path);
        let mut el = div()
            .id(format!("row:{}", row.path))
            .flex_row()
            .items_center()
            .gap(5.)
            .h(ROW_H)
            .pl(6. + row.depth as f32 * INDENT)
            .pr(6.)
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

        if row.flat {
            // A filter match: the file name, then its folder.
            let folder = row.path.rsplit_once('/').map_or("", |(dir, _)| dir);
            el = el
                .child(icon("file").size(13.).text_color("text-faint"))
                .child(mark_color(div().flex_none().max_w(220.).truncate(), row.mark).child(name.to_owned()))
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color("text-faint").child(folder.to_owned()));
        } else {
            el = el
                .child(if row.dir {
                    icon(if row.expanded { "chevron-down" } else { "chevron-right" })
                        .size(12.)
                        .text_color("text-faint")
                } else {
                    div().size(12.).flex_none()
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
                    mark_color(div().flex_1().min_w_0().truncate(), row.mark).child(name.to_owned())
                })
                .when_some(mark_token(row.mark).filter(|_| row.dir), |d, color| {
                    d.child(div().flex_none().size(6.).rounded(3.).bg(color))
                });
        }
        el.when(row.menu, |d| d.child(self.context_menu(row.path, row.dir)))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // Claude just finished changing things: look again soon.
            HostEvent::TurnFinished(_) => {
                self.fetched_at = 0;
                self.relist = true;
                self.marked_at = 0;
            }
            // Maybe the user answered the "read files" or "run programs"
            // question: try again.
            HostEvent::PluginsChanged => {
                self.waiting = false;
                self.fetched_at = 0;
                self.relist = true;
                self.git_blocked = false;
                self.marked_at = 0;
                self.worktrees_stale = true;
            }
            HostEvent::ProcessExited((id, _)) => self.git_finished(&id),
            HostEvent::KeybindingsChanged => {
                self.mention_keys = None;
                self.tree_keys = None;
            }
            _ => {}
        }
    }
}

impl Files {
    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view.filter(|v| v.surface != "settings") {
            self.view_id = Some(view.id);
        }
        let action = match event {
            // The tree's own keys (it has the keyboard, not the filter).
            UiEvent::InputKey((state, key)) if state.id.is_empty() => {
                if view.is_some_and(|v| v.surface != "settings") {
                    self.tree_key(&key);
                }
                return;
            }
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::Timer(token) => {
                if self.timer.as_deref() == Some(token.as_str()) {
                    // Handling it re-renders the panel, which fetches and re-arms.
                    self.timer = None;
                }
                return;
            }
            UiEvent::InputChanged(state) if state.id == FILTER => {
                self.set_filter(state.text);
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == FILTER => {
                if self.mention_keys().contains(&key) {
                    if let Some(path) = self.view.selected.clone() {
                        self.mention(&path);
                    }
                    return;
                }
                match key.as_str() {
                    // Esc clears the filter, then hands the keyboard to the tree.
                    "escape" if self.filter.is_empty() => {
                        if let Some(view) = self.view_id {
                            host::focus_view_itself(view);
                        }
                    }
                    "escape" => {
                        host::set_input_text(FILTER, "");
                        self.set_filter(String::new());
                    }
                    "up" => self.move_selection(-1),
                    "down" => self.move_selection(1),
                    "enter" => {
                        if let Some(path) = self.view.selected.clone() {
                            if self.files.binary_search(&path).is_ok() {
                                self.open_file(&path);
                                self.reveal(&path);
                            } else {
                                // A folder: fold or unfold it.
                                self.handle_event(None, UiEvent::Action(action("toggle-dir", &path)));
                            }
                        }
                    }
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "toggle" => {
                if shown(PANEL) {
                    host::close(PANEL);
                } else {
                    host::open(PANEL, Placement::Beside);
                    self.focus_filter = true;
                }
            }
            "toggle-dir" => {
                self.menu = None;
                if let Some(expanded) = self.expanded_mut()
                    && !expanded.remove(arg)
                {
                    expanded.insert(arg.to_owned());
                }
                // A folder just opened needs listing.
                self.list_tree();
                self.select(Some(arg.to_owned()));
            }
            "show-ignored" => {
                self.show_ignored = arg == "on";
                host::kv_set(SHOW_IGNORED_KEY, self.show_ignored.then_some("on"));
                self.list_tree();
            }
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
                let path = if arg.is_empty() { self.view.selected.clone() } else { Some(arg.to_owned()) };
                self.close_menu();
                if let Some(path) = path {
                    self.mention(&path);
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
                    host::open_in_tab(&Ref::file(path).as_string());
                }
            }
            "menu" => {
                self.menu = Some(arg.to_owned());
                self.select(Some(arg.to_owned()));
            }
            "close-menu" => {
                self.menu = None;
                self.rows_dirty = true;
            }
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
                if let Some(path) = self.absolute(arg) {
                    host::open_url(&file_url(&path));
                }
                self.close_menu();
            }
            "open-folder-of" => {
                let parent = arg.rsplit_once('/').map_or("", |(dir, _)| dir);
                if let Some(path) = self.absolute(parent) {
                    host::open_url(&file_url(&path));
                }
                self.close_menu();
            }
            "reveal" => {
                self.close_menu();
                self.reveal(arg);
            }
            "collapse-all" => {
                if let Some(expanded) = self.expanded_mut() {
                    expanded.clear();
                }
                self.save_view();
            }
            "refresh" => {
                self.gone = false;
                self.relist = true;
                self.marked_at = 0;
                self.worktrees_stale = true;
                self.fetch();
            }
            "projects-menu" => {
                self.projects_menu = !self.projects_menu;
                // Worktrees come and go: list them afresh each time it opens.
                self.worktrees_stale |= self.projects_menu;
            }
            "next-worktree" => self.step_worktree(true),
            "previous-worktree" => self.step_worktree(false),
            "close-projects-menu" => self.projects_menu = false,
            "follow" => {
                self.projects_menu = false;
                self.view.pinned = None;
                self.save_view();
            }
            "pin" => {
                self.projects_menu = false;
                self.view.pinned = Some(arg.to_owned());
                self.save_view();
            }
            "open-project" => host::open_folder(),
            _ => {}
        }
    }

    // ---- Data ---------------------------------------------------------------

    /// Follow the pinned folder or the active thread's, and fetch the file
    /// list when it's stale.
    fn sync(&mut self) {
        let root = self.view.pinned.clone().or_else(|| self.active_cwd());
        if root != self.root {
            let first = self.root.is_none() && self.files.is_empty();
            self.root = root;
            self.files.clear();
            self.fingerprint = 0;
            self.tree = Dir::default();
            self.listed = false;
            self.matches.clear();
            self.fetches = 0;
            self.menu = None;
            self.marks.clear();
            self.marked_at = 0;
            self.worktrees_stale = true;
            self.gone = false;
            // A selection restored after a reload belongs to this root.
            if !first {
                self.view.selected = None;
                self.save_view();
            }
            self.rows_dirty = true;
        }
        if self.root.is_none() || self.gone {
            return;
        }
        // An empty list usually means the host is still indexing: ask every tick.
        if self.files.is_empty() || host::now().saturating_sub(self.fetched_at) >= REFRESH_SECS {
            self.fetch();
        }
        if self.gone {
            return;
        }
        if std::mem::take(&mut self.worktrees_stale) {
            self.run_git(Job::Worktrees);
        }
        if host::now().saturating_sub(self.marked_at) >= MARKS_SECS {
            self.run_git(Job::Marks);
        }
    }

    /// Ask git something about the folder shown; [`Self::git_finished`]
    /// reads the answer. One question of each kind at a time.
    fn run_git(&mut self, job: Job) {
        let Some(root) = self.root.clone() else { return };
        if self.git_blocked || self.jobs.values().any(|(j, _)| *j == job) {
            return;
        }
        if job == Job::Marks {
            self.marked_at = host::now();
        }
        self.job_seq += 1;
        let id = format!("git-{}", self.job_seq);
        let spawn = match job {
            Job::Worktrees => Spawn::new(git::WORKTREES),
            Job::Marks => Spawn::sh(git::CHANGES),
        };
        match spawn.cwd(&root).start(&id) {
            Ok(()) => {
                self.jobs.insert(id, (job, root));
            }
            // Waiting for the user (asked again on `plugins-changed`), or
            // declined; anything else is tried again later.
            Err(_) => {
                self.git_blocked = !matches!(host::capability("process"), CapabilityState::Allowed);
            }
        }
    }

    /// One of our git processes exited: read what it said.
    fn git_finished(&mut self, id: &str) {
        let Some((job, root)) = self.jobs.remove(id) else { return };
        let out = Output::new(id).read_string();
        process::forget(id);
        // An answer about a folder no longer shown.
        if self.root.as_ref() != Some(&root) {
            if job == Job::Marks {
                self.marked_at = 0;
            }
            return;
        }
        match job {
            Job::Worktrees => self.worktrees = git::parse_worktrees(&out),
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
    fn step_worktree(&mut self, forward: bool) {
        if !shown(PANEL) {
            host::open(PANEL, Placement::Beside);
        }
        let count = self.worktrees.len();
        if count == 0 {
            return;
        }
        let current = self.root.as_deref().and_then(|r| self.worktrees.iter().position(|w| w.path == r));
        let next = match (current, forward) {
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        self.view.pinned = Some(self.worktrees[next].path.clone());
        self.save_view();
    }

    fn active_cwd(&mut self) -> Option<String> {
        let id = host::active_thread()?;
        if self.active.as_ref().is_none_or(|(cached, _)| *cached != id) {
            let cwd = host::thread(&id).map(|t| t.cwd).unwrap_or_default();
            self.active = Some((id, cwd));
        }
        self.active.as_ref().map(|(_, cwd)| cwd.clone()).filter(|cwd| !cwd.is_empty())
    }

    fn fetch(&mut self) {
        let Some(root) = self.root.clone() else { return };
        self.fetched_at = host::now();
        self.fetches = self.fetches.saturating_add(1);
        // The index keeps listing a pinned folder for a while after it's
        // removed (a worktree cleaned up after merging), so look for it.
        if self.view.pinned.is_some()
            && self.listed
            && host::read_folder(&root).is_err()
            && folder_gone(&root)
        {
            self.gone = true;
            return;
        }
        let files = host::search_files(&root, "", MAX_FILES);
        let fingerprint = fingerprint(&files);
        // Listing reads the disk on the main thread, so the timer re-lists
        // only when the index saw files come or go (and on the first fetch).
        // Expanding a folder, Refresh and a finished turn list right away.
        let changed = fingerprint != self.fingerprint || files.len() != self.files.len();
        if changed {
            self.fingerprint = fingerprint;
            if !self.listed {
                self.tree = Dir::build(&files);
            }
            self.files = files;
            self.rows_dirty = true;
        }
        if changed || !self.listed || self.relist {
            self.relist = false;
            self.list_tree();
        }
        if !self.filter.is_empty() {
            self.refresh_matches();
        }
    }

    /// List the tree with `read_folder`: the root and every expanded folder.
    /// While reading isn't allowed (asked, or declined) the index's tree stays.
    fn list_tree(&mut self) {
        let Some(root) = self.root.clone() else { return };
        if self.waiting || self.declined {
            return;
        }
        let empty = BTreeSet::new();
        let expanded = self.view.expanded.get(&root).unwrap_or(&empty);
        match list_dir(&root, "", expanded, self.show_ignored) {
            Ok(tree) => {
                if !self.listed || tree != self.tree {
                    self.tree = tree;
                    self.listed = true;
                    self.rows_dirty = true;
                }
            }
            Err(_) => {
                match host::capability("read-files") {
                    CapabilityState::Waiting | CapabilityState::Unasked => self.waiting = true,
                    CapabilityState::Declined => self.declined = true,
                    CapabilityState::Allowed => self.gone = folder_gone(&root),
                    CapabilityState::Unavailable => {}
                }
                if self.listed {
                    self.listed = false;
                    self.tree = Dir::build(&self.files);
                    self.rows_dirty = true;
                }
            }
        }
    }

    /// Settings → Files.
    fn settings(&self, hl: Option<&str>) -> El {
        let option = |label: &str, on: bool, value: &str| {
            div()
                .flex_1()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(10.)
                .py(8.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(action("show-ignored", value))
                .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
                .child(text(label.to_owned()).text_sm())
        };
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Ignored files", hl == Some("show-ignored")))
            .child(
                text(
                    "Files and folders git ignores (build output, dependencies, .env…). Shown \
                     dimmed when on. The filter only finds files git doesn't ignore.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(option("Hide", !self.show_ignored, "off"))
                    .child(option("Show", self.show_ignored, "on")),
            )
            .when(self.declined, |d| {
                d.child(
                    text("Files isn't allowed to read files, so the tree comes from the project index, without ignored files.")
                        .text_xs()
                        .text_color("warning"),
                )
            })
    }

    fn set_filter(&mut self, text: String) {
        let text = text.trim().to_owned();
        if text == self.filter {
            return;
        }
        self.filter = text;
        self.menu = None;
        self.refresh_matches();
        // Keep the selection on a match, so up/down and enter have something to work from.
        if !self.filter.is_empty()
            && self.view.selected.as_ref().is_none_or(|s| !self.matches.contains(s))
        {
            self.view.selected = self.matches.first().cloned();
            self.save_view();
        }
    }

    fn refresh_matches(&mut self) {
        self.matches = match (&self.root, self.filter.is_empty()) {
            (Some(root), false) => host::search_files(root, &self.filter, MAX_MATCHES),
            _ => Vec::new(),
        };
        self.rows_dirty = true;
    }

    fn expanded_mut(&mut self) -> Option<&mut BTreeSet<String>> {
        let root = self.root.clone()?;
        self.rows_dirty = true;
        Some(self.view.expanded.entry(root).or_default())
    }

    /// The keys bound to `mention`, which the filter hands over.
    fn mention_keys(&mut self) -> &[String] {
        self.mention_keys.get_or_insert_with(|| host::keys_for("mention"))
    }

    /// Put an `@mention` of `rel` in the active thread's composer (it makes
    /// the path relative to that thread's folder).
    fn mention(&self, rel: &str) {
        if let Some(path) = self.absolute(rel) {
            host::call_plugin("hal.composer", "mention", &[path]);
        }
    }

    fn absolute(&self, rel: &str) -> Option<String> {
        let root = self.root.as_deref()?.trim_end_matches('/');
        Some(if rel.is_empty() { root.to_owned() } else { format!("{root}/{rel}") })
    }

    // ---- Opening files ---------------------------------------------------------

    /// Show `rel` in the viewer. A plain click (or Enter) shows it in the pane
    /// showing the file a plain click opened last, so one pane follows the
    /// clicks like a preview, else in a new pane beside. ⌘-click places a
    /// new pane; ⌘⇧-click opens a new tab.
    fn open_file(&mut self, rel: &str) {
        let Some(path) = self.absolute(rel) else { return };
        let reference = Ref::file(path.clone()).as_string();
        let modifiers = host::click_modifiers();
        let held = |key: &str| modifiers.iter().any(|m| m == key);
        if held("cmd") && held("shift") {
            host::open_in_tab(&reference);
            return;
        }
        if held("cmd") {
            host::open_choosing(&reference);
            return;
        }
        let previous = self.view.opened.replace(path).map(|p| Ref::file(p).as_string());
        self.save_view();
        let views = host::views();
        let shows = |r: &str| views.iter().any(|v| v.reference == r);
        let tiling = views.iter().any(|v| v.slot == "layout" && v.plugin == LAYOUTS);
        match previous {
            Some(previous) if tiling && !shows(&reference) && shows(&previous) => {
                host::call_plugin(LAYOUTS, "show-instead", &[previous, reference]);
            }
            _ if shows(&reference) => host::open(&reference, Placement::Auto),
            _ => host::open(&reference, Placement::Beside),
        }
    }

    // ---- Selection ------------------------------------------------------------

    fn select(&mut self, path: Option<String>) {
        self.view.selected = path;
        self.save_view();
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.rows_dirty = true;
    }

    /// Up/down through the rows on screen.
    fn move_selection(&mut self, delta: i32) {
        let paths: Vec<&str> = if self.filter.is_empty() {
            self.rows.iter().filter_map(|k| Row::parse(k)).map(|r| r.path).collect()
        } else {
            self.matches.iter().map(String::as_str).collect()
        };
        if paths.is_empty() {
            return;
        }
        let current = self.view.selected.as_deref().and_then(|s| paths.iter().position(|p| *p == s));
        let next = match current {
            Some(ix) => (ix as i32 + delta).clamp(0, paths.len() as i32 - 1) as usize,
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
        let Some(selected) = self.view.selected.as_deref() else { return };
        if let Some(ix) = self.rows.iter().position(|k| Row::parse(k).is_some_and(|r| r.path == selected)) {
            host::scroll_to_child(LIST, u32::try_from(ix).unwrap_or(u32::MAX));
        }
    }

    /// Read the keys (on the first render, and after they were rebound) and
    /// claim them, and the mention keys, for the tree.
    fn sync_keys(&mut self) {
        if self.tree_keys.is_some() && self.mention_keys.is_some() {
            return;
        }
        let tree: Vec<_> = TREE_KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
        let mut claimed: Vec<String> = tree.iter().flat_map(|(_, k)| k.iter().cloned()).collect();
        claimed.extend(self.mention_keys().iter().cloned());
        host::set_view_keys(&claimed);
        self.tree_keys = Some(tree);
    }

    /// What one of `TREE_KEYS` is bound to now.
    fn tree_keys_of(&self, name: &str) -> &[String] {
        self.tree_keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// A key the tree took (`set_view_keys`).
    fn tree_key(&mut self, key: &str) {
        if self.mention_keys().iter().any(|k| k == key) {
            if let Some(path) = self.view.selected.clone() {
                self.mention(&path);
            }
            return;
        }
        let Some(name) =
            TREE_KEYS.iter().map(|(name, ..)| *name).find(|name| self.tree_keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let selected = self.view.selected.clone();
        // The selected row's (folder, unfolded), as drawn.
        let row = selected.as_deref().and_then(|s| {
            self.rows.iter().filter_map(|k| Row::parse(k)).find(|r| r.path == s).map(|r| (r.dir, r.expanded))
        });
        let (dir, unfolded) = row.unwrap_or_default();
        match (name, selected) {
            ("next", _) => self.move_selection(1),
            ("prev", _) => self.move_selection(-1),
            ("filter", _) => host::focus_input(FILTER),
            ("open", Some(path)) if dir => self.handle_event(None, UiEvent::Action(action("toggle-dir", &path))),
            ("open", Some(path)) if row.is_some() => self.open_file(&path),
            ("unfold", Some(path)) if dir && !unfolded => {
                self.handle_event(None, UiEvent::Action(action("toggle-dir", &path)));
            }
            ("fold", Some(path)) if dir && unfolded => {
                self.handle_event(None, UiEvent::Action(action("toggle-dir", &path)));
            }
            // From a file or a folded folder: up to the folder holding it.
            ("fold", Some(path)) if self.filter.is_empty() => {
                if let Some((parent, _)) = path.rsplit_once('/') {
                    self.select(Some(parent.to_owned()));
                    self.scroll_to_selected();
                }
            }
            _ => {}
        }
    }

    /// Show a path in the tree: clear the filter, expand its folders, select it.
    fn reveal(&mut self, path: &str) {
        host::set_input_text(FILTER, "");
        self.filter.clear();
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

    fn save_view(&mut self) {
        self.rows_dirty = true;
        session::save(STATE_KEY, &self.view);
    }

    // ---- Rows -----------------------------------------------------------------

    fn rebuild_rows(&mut self) {
        self.rows_dirty = false;
        self.rows.clear();
        let selected = self.view.selected.as_deref();
        let menu = self.menu.as_deref();
        if !self.filter.is_empty() {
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
        let expanded = self
            .root
            .as_ref()
            .and_then(|r| self.view.expanded.get(r))
            .unwrap_or(&empty);
        let mut rows = Vec::new();
        flatten(&self.tree, "", 0, expanded, &self.marks, selected, menu, &mut rows);
        self.rows = rows;
    }

    // ---- Pieces ---------------------------------------------------------------

    /// The filter box, the tree (or filter matches) and the selection footer;
    /// a line of the tree's keys while it has the keyboard (`focused`).
    fn tree_column(&self, focused: bool) -> El {
        let mut filter_keys = vec!["escape", "up", "down", "enter"];
        filter_keys.extend(self.mention_keys.iter().flatten().map(String::as_str));
        let body = match &self.root {
            None => empty_state("Open a thread to see its project's files.", true),
            Some(_) if self.gone => gone_state(self.view.pinned.is_some()),
            Some(_) if self.files.is_empty() && !self.listed => {
                let indexing = self.fetches < 40;
                empty_state(if indexing { "Indexing…" } else { "No files here." }, false)
            }
            Some(_) if !self.filter.is_empty() && self.matches.is_empty() => {
                empty_state("No matching files.", false)
            }
            Some(_) => div()
                .flex_1()
                .min_h_0()
                .px(4.)
                .child(list(LIST, self.rows.clone(), false)),
        };

        div()
            .size_full()
            .flex_col()
            .text_sm()
            .child(self.header())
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
                                text_input(FILTER, "Filter files").max_lines(1).intercept(&filter_keys),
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
            .when_some(self.view.selected.clone(), |d, sel| d.child(self.footer(&sel)))
            .when(focused, |d| d.child(self.key_hints()))
    }

    /// The tree's keys, as bound now, in a faint line.
    fn key_hints(&self) -> El {
        let key = |name: &str| self.tree_keys_of(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default();
        let mention = self.mention_keys.iter().flatten().next().map(|k| util::pretty_keys(k)).unwrap_or_default();
        let hints = [
            format!("{}{} move", key("prev"), key("next")),
            format!("{} open", key("open")),
            format!("{}{} fold", key("fold"), key("unfold")),
            format!("{mention} mention"),
            format!("{} filter", key("filter")),
        ];
        div()
            .flex_none()
            .px(10.)
            .pb(4.)
            .text_xs()
            .text_color("text-faint")
            .truncate()
            .child(hints.join(" · "))
    }

    fn header(&self) -> El {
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
            .child(icon("folder-open").size(14.).text_color("accent"))
            .child(div().min_w_0().truncate().child(name))
            .when(self.view.pinned.is_some(), |d| {
                d.child(text("pinned").text_xs().text_color("text-faint"))
            })
            .child(icon("chevron-down").size(12.).text_color("text-faint"));
        if self.projects_menu {
            title = title.child(self.projects_menu());
        }
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(6.)
            .child(div().flex_1().min_w_0().flex_row().child(title))
            .child(
                icon_button("rows")
                    .tooltip("Collapse all folders")
                    .on_click("collapse-all"),
            )
            .child(icon_button("refresh").tooltip("Refresh").on_click("refresh"))
    }

    fn projects_menu(&self) -> El {
        let mut menu = menu_box(OverlayAnchor::BelowLeft, "close-projects-menu", "projects-menu-box")
            .child(menu_item("Follow the active thread", self.view.pinned.is_none(), "follow".into()));
        let projects = host::projects();
        if !projects.is_empty() {
            menu = menu.child(menu_heading("Projects"));
        }
        for project in projects {
            let current = self.view.pinned.as_deref() == Some(project.path.as_str());
            menu = menu.child(
                menu_item(&project.name, current, action("pin", &project.path)).tooltip(project.path.clone()),
            );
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
            menu = menu.child(menu_item(worktree.name(), current, action("pin", &worktree.path)).tooltip(tip));
        }
        menu.child(menu_separator())
            .child(menu_item("Open folder…", false, "open-project".into()))
    }

    fn context_menu(&self, path: &str, dir: bool) -> El {
        let mut menu = menu_box(OverlayAnchor::BelowLeft, "close-menu", "row-menu")
            .child(menu_item("Copy relative path", false, action("copy-rel", path)))
            .child(menu_item("Copy full path", false, action("copy-abs", path)))
            .child(menu_item("Mention in composer", false, action("mention", path)));
        menu = menu.child(menu_separator()).child(menu_item(
            if dir { "Open in Finder" } else { "Open with default app" },
            false,
            action("open", path),
        ));
        if !dir {
            menu = menu.child(menu_item("Open containing folder", false, action("open-folder-of", path)));
            menu = menu.child(menu_item("Open in a new pane", false, action("open-in-pane", path)));
            menu = menu.child(menu_item("Open in a new tab", false, action("open-in-tab", path)));
        }
        if !self.filter.is_empty() {
            menu = menu.child(menu_item("Show in tree", false, action("reveal", path)));
        }
        menu
    }

    fn footer(&self, selected: &str) -> El {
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
            .child(
                icon_button("message")
                    .size(20.)
                    .tooltip("Mention in composer")
                    .on_click(action("mention", selected)),
            )
            .child(
                icon_button("copy")
                    .size(20.)
                    .tooltip("Copy relative path")
                    .on_click(action("copy-rel", selected)),
            )
    }

    fn arm_timer(&mut self) {
        if self.timer.is_some() || self.root.is_none() {
            return;
        }
        self.timer_seq += 1;
        let token = format!("refresh:{}", self.timer_seq);
        let indexing = self.files.is_empty() && self.fetches < 40;
        host::set_timer(if indexing { FAST_TICK_MS } else { TICK_MS }, &token);
        self.timer = Some(token);
    }
}

// ---- Tree -------------------------------------------------------------------------

impl Dir {
    /// From sorted `/`-separated relative paths.
    fn build(files: &[String]) -> Dir {
        let mut root = Dir::default();
        for path in files {
            root.insert(path);
        }
        root.sort();
        root
    }

    fn insert(&mut self, path: &str) {
        match path.split_once('/') {
            Some((head, rest)) => {
                // Input is sorted, so a folder's files arrive together: look from the end.
                let ix = match self.dirs.iter().rposition(|(name, _)| name == head) {
                    Some(ix) => ix,
                    None => {
                        self.dirs.push((head.to_owned(), Dir::default()));
                        self.dirs.len() - 1
                    }
                };
                self.dirs[ix].1.insert(rest);
            }
            None => self.files.push(path.to_owned()),
        }
    }

    fn sort(&mut self) {
        self.dirs.sort_by_cached_key(|(name, _)| name.to_lowercase());
        self.files.sort_by_cached_key(|name| name.to_lowercase());
        for (_, dir) in &mut self.dirs {
            dir.sort();
        }
    }
}

/// List `rel` under `root` with `read_folder`, and every expanded folder in
/// it. Ignored entries are left out unless `show_ignored`; `.git` always is.
fn list_dir(root: &str, rel: &str, expanded: &BTreeSet<String>, show_ignored: bool) -> Result<Dir, String> {
    let root_trimmed = root.trim_end_matches('/');
    let abs = if rel.is_empty() { root_trimmed.to_owned() } else { format!("{root_trimmed}/{rel}") };
    let mut dir = Dir::default();
    for entry in host::read_folder(&abs)? {
        if entry.name == ".git" || (entry.ignored && !show_ignored) {
            continue;
        }
        if entry.ignored {
            dir.ignored.insert(entry.name.clone());
        }
        let path = if rel.is_empty() { entry.name.clone() } else { format!("{rel}/{}", entry.name) };
        if entry.is_dir {
            // A folder that can't be read (permissions) just shows empty.
            let sub = if expanded.contains(&path) {
                list_dir(root, &path, expanded, show_ignored).unwrap_or_default()
            } else {
                Dir::default()
            };
            dir.dirs.push((entry.name, sub));
        } else {
            dir.files.push(entry.name);
        }
    }
    Ok(dir)
}

/// Whether `path` is missing from its parent folder (rather than unreadable).
fn folder_gone(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    let Some((parent, name)) = path.rsplit_once('/') else { return false };
    let parent = if parent.is_empty() { "/" } else { parent };
    host::read_folder(parent).is_ok_and(|entries| !entries.iter().any(|e| e.name == name))
}

/// Append the keys of `dir`'s visible rows: folders first, then files.
#[allow(clippy::too_many_arguments, reason = "recursive; the row state is passed down as is")]
fn flatten(
    dir: &Dir,
    prefix: &str,
    depth: u32,
    expanded: &BTreeSet<String>,
    marks: &BTreeMap<String, Mark>,
    selected: Option<&str>,
    menu: Option<&str>,
    out: &mut Vec<String>,
) {
    let join = |name: &str| if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
    for (name, sub) in &dir.dirs {
        let path = join(name);
        let open = expanded.contains(&path);
        out.push(
            Row {
                flat: false,
                dir: true,
                ignored: dir.ignored.contains(name),
                expanded: open,
                selected: selected == Some(path.as_str()),
                menu: menu == Some(path.as_str()),
                mark: marks.get(&path).copied().unwrap_or_default(),
                depth,
                path: &path,
            }
            .key(),
        );
        if open {
            flatten(sub, &path, depth + 1, expanded, marks, selected, menu, out);
        }
    }
    for name in &dir.files {
        let path = join(name);
        out.push(
            Row {
                flat: false,
                dir: false,
                ignored: dir.ignored.contains(name),
                expanded: false,
                selected: selected == Some(path.as_str()),
                menu: menu == Some(path.as_str()),
                mark: marks.get(&path).copied().unwrap_or_default(),
                depth,
                path: &path,
            }
            .key(),
        );
    }
}

/// One list row. Its key carries everything `render_item` needs, so a row is
/// re-rendered exactly when something it shows changes.
struct Row<'a> {
    /// A filter match (shown flat, with its folder) rather than a tree row.
    flat: bool,
    dir: bool,
    /// Git ignores it (shown dimmed).
    ignored: bool,
    expanded: bool,
    selected: bool,
    menu: bool,
    /// What the branch did to it (to something inside, for a folder).
    mark: Mark,
    depth: u32,
    path: &'a str,
}

impl<'a> Row<'a> {
    /// `<flags>|<depth>|<path>`; the path goes last since it may contain `|`.
    fn key(&self) -> String {
        let flag = |on: bool, c: char| if on { c } else { '.' };
        format!(
            "{}{}{}{}{}{}{}|{}|{}",
            flag(self.flat, 'm'),
            flag(self.dir, 'd'),
            flag(self.ignored, 'i'),
            flag(self.expanded, '+'),
            flag(self.selected, '*'),
            flag(self.menu, '!'),
            match self.mark {
                Mark::None => '.',
                Mark::Added => 'A',
                Mark::Modified => 'M',
            },
            self.depth,
            self.path
        )
    }

    fn parse(key: &'a str) -> Option<Row<'a>> {
        let mut parts = key.splitn(3, '|');
        let flags = parts.next()?.as_bytes();
        let depth = parts.next()?.parse().ok()?;
        let path = parts.next()?;
        if flags.len() != 7 {
            return None;
        }
        Some(Row {
            flat: flags[0] == b'm',
            dir: flags[1] == b'd',
            ignored: flags[2] == b'i',
            expanded: flags[3] == b'+',
            selected: flags[4] == b'*',
            menu: flags[5] == b'!',
            mark: match flags[6] {
                b'A' => Mark::Added,
                b'M' => Mark::Modified,
                _ => Mark::None,
            },
            depth,
            path,
        })
    }
}

/// FNV-1a over the paths: cheap enough to run on every fetch, and it lets us
/// skip rebuilding the tree when nothing changed.
fn fingerprint(files: &[String]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in files.iter().flat_map(|f| f.bytes().chain([0])) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// `file://` URL for an absolute path, percent-encoding what URLs don't allow.
fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

// ---- Small pieces ---------------------------------------------------------------

/// The theme color for a mark: green for new, amber for changed.
fn mark_token(mark: Mark) -> Option<&'static str> {
    match mark {
        Mark::None => None,
        Mark::Added => Some("success"),
        Mark::Modified => Some("warning"),
    }
}

/// Tint a file's name by what the branch did to it.
fn mark_color(el: El, mark: Mark) -> El {
    match mark_token(mark) {
        Some(color) => el.text_color(color),
        None => el,
    }
}

fn empty_state(message: &str, offer_folder: bool) -> El {
    div()
        .flex_1()
        .flex_col()
        .items_center()
        .gap(10.)
        .pt(32.)
        .px(16.)
        .text_color("text-faint")
        .child(text(message.to_owned()).text_center())
        .when(offer_folder, |d| d.child(button("Open folder…").on_click("open-project")))
}

/// The folder shown was removed (a worktree cleaned up after merging, say).
fn gone_state(pinned: bool) -> El {
    div()
        .flex_1()
        .flex_col()
        .items_center()
        .gap(10.)
        .pt(32.)
        .px(16.)
        .text_color("text-faint")
        .child(text("This folder was removed.").text_center())
        .when(pinned, |d| d.child(button("Follow the active thread").on_click("follow")))
}

fn menu_box(anchor: OverlayAnchor, close: &str, id: &str) -> El {
    overlay(anchor)
        .on_click_outside(close.to_owned())
        .id(id.to_owned())
        .mt(4.)
        .w(240.)
        .max_h(400.)
        .scroll_y()
        .p(4.)
        .rounded(8.)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .flex_col()
        .text_sm()
}

fn menu_item(label: &str, checked: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(5.)
        .rounded(5.)
        .text_color("text")
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
        .when(checked, |d| d.child(icon("check").size(12.).text_color("accent")))
}

fn menu_heading(label: &str) -> El {
    div()
        .px(8.)
        .pt(8.)
        .pb(3.)
        .text_xs()
        .medium()
        .text_color("text-faint")
        .child(label.to_owned())
}

fn menu_separator() -> El {
    div().h(1.).my(4.).bg("border")
}

export_plugin!(Files);

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
        v.sort();
        v
    }

    fn visible(tree: &Dir, expanded: &[&str]) -> Vec<String> {
        let expanded = expanded.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let marks = git::parse_changes("@@STATUS\nM\tsrc/a/x.rs\n");
        flatten(tree, "", 0, &expanded, &marks, Some("src/lib.rs"), None, &mut out);
        out
    }

    #[test]
    fn builds_folders_first_case_insensitively() {
        let tree = Dir::build(&paths(&["b.txt", "src/lib.rs", "README.md", "src/a/x.rs", "Docs/y.md", "a.txt"]));
        assert_eq!(
            visible(&tree, &[]),
            [".d.....|0|Docs", ".d....M|0|src", ".......|0|a.txt", ".......|0|b.txt", ".......|0|README.md"]
        );
        assert_eq!(
            visible(&tree, &["src", "src/a"]),
            [
                ".d.....|0|Docs",
                ".d.+..M|0|src",
                ".d.+..M|1|src/a",
                "......M|2|src/a/x.rs",
                "....*..|1|src/lib.rs",
                ".......|0|a.txt",
                ".......|0|b.txt",
                ".......|0|README.md",
            ]
        );
    }

    #[test]
    fn row_keys_round_trip() {
        let row = Row {
            flat: true,
            dir: false,
            ignored: true,
            expanded: false,
            selected: true,
            menu: true,
            mark: Mark::Added,
            depth: 3,
            path: "a|b/c",
        };
        let key = row.key();
        let back = Row::parse(&key).unwrap();
        assert!(back.flat && !back.dir && back.ignored && !back.expanded && back.selected && back.menu);
        assert_eq!((back.mark, back.depth, back.path), (Mark::Added, 3, "a|b/c"));
        assert!(Row::parse("junk").is_none());
    }

    #[test]
    fn encodes_file_urls() {
        assert_eq!(file_url("/Users/me/My Docs/ü.txt"), "file:///Users/me/My%20Docs/%C3%BC.txt");
    }

    #[test]
    fn fingerprint_sees_boundaries() {
        assert_ne!(fingerprint(&paths(&["ab", "c"])), fingerprint(&paths(&["a", "bc"])));
    }
}
