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
//! Clicking a file opens it in a viewer beside the tree: a host `file-view`
//! node, which reads and draws only the lines on screen, so files of any
//! size open instantly and scroll smoothly. Opening needs the "read-files"
//! capability; the user is asked the first time.
//!
//! Expanded folders, the selection, a pinned project and the open file are
//! written to session state as they change, so they survive reloads and
//! crashes. File handles belong to the plugin id, so they survive too.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::*;

const ID: &str = "hal.files";
/// The panel, as a reference.
const PANEL: &str = "panel:hal.files/files";
const STATE_KEY: &str = "view";
/// Session-state key for the files shown in their own panes.
const PANES_KEY: &str = "panes";
const FILTER: &str = "filter";
const LIST: &str = "files";
const GOTO: &str = "goto";
const SPLIT: &str = "files-split";
/// The most files the host indexes per project.
const MAX_FILES: u32 = 30_000;
const MAX_MATCHES: u32 = 300;
/// Fetch the file list again once it's this old (seconds).
const REFRESH_SECS: u64 = 3;
const TICK_MS: u32 = 2_000;
/// While an open file or the project is still being indexed.
const FAST_TICK_MS: u32 = 250;
/// Setting (`host::kv_*`): show entries git ignores.
const SHOW_IGNORED_KEY: &str = "show-ignored";
const ROW_H: f32 = 24.;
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
    /// The file shown in the viewer (relative path) and its handle.
    open: Option<String>,
    handle: Option<u32>,
    /// Tree and viewer shares.
    split: Vec<f32>,
}
persist!(View { pinned, expanded, selected, open, handle, split });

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
    /// The open file, as of this render.
    info: Option<FileInfo>,
    /// Opening the file failed (not a permission problem).
    open_error: Option<String>,
    /// Waiting for the user to allow reading files; retried on `plugins-changed`.
    waiting: bool,
    /// The user declined to let this plugin read files.
    declined: bool,
    /// Focus the filter once the panel has drawn it (it may not exist yet
    /// when the toggle command runs).
    focus_filter: bool,
    /// Files shown in their own panes (`file:` references): absolute path →
    /// handle. Closed once no pane shows them.
    panes: BTreeMap<String, u32>,
    /// Opening a pane's file failed, by path.
    pane_errors: BTreeMap<String, String>,
    /// What we last put in the catalog.
    published: Vec<String>,
    /// The keys bound to `mention` (read on first render: not in `init`).
    mention_keys: Option<Vec<String>>,
}

impl Plugin for Files {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Files")
            .description("The project's files as a folder tree, with a viewer for files of any size")
            .panel("files", "Files")
            .panel("file", "File")
            .settings("settings", "Files", "folder")
            .setting("show-ignored", "Ignored files", "gitignore hidden build target node_modules show")
            .viewer(Ref::FILE, "file")
            .command("toggle", "Toggle files", Some("cmd-shift-e"))
            .command("collapse-all", "Files: Collapse all folders", None)
            .command("go-to-line", "Files: Go to line…", Some("ctrl-g"))
            .command("close-file", "Files: Close the open file", None)
            .command("mention", "Files: Mention the selected file in the composer", None)
            .key("mention", "Mention the selected file in the composer", &["alt-enter"])
            .capability("read-files")
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(view) = session::load::<View>(STATE_KEY).or_else(|| util::restore(previous)) {
            self.view = view;
        }
        self.panes = session::load(PANES_KEY).unwrap_or_default();
        self.show_ignored = host::kv_get(SHOW_IGNORED_KEY).is_some();
        // Tell this instance's timers apart from any a previous build left armed.
        self.timer_seq = host::now() * 1000;
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.view)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "file" => return self.file_pane(view),
            "settings" => return self.settings(highlighted_setting(view).as_deref()),
            _ => {}
        }
        self.sync();
        self.sync_file();
        self.arm_timer();
        self.mention_keys();
        if self.rows_dirty {
            self.rebuild_rows();
        }
        if std::mem::take(&mut self.focus_filter) {
            host::focus_input(FILTER);
        }
        let tree = self.tree_column();
        if self.view.open.is_none() {
            return tree;
        }
        let sizes = if self.view.split.len() == 2 { self.view.split.clone() } else { vec![0.32, 0.68] };
        split(SPLIT, Axis::Horizontal, sizes)
            .min_size(140.)
            .child(tree)
            .child(self.viewer())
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
                .child(div().flex_none().max_w(220.).truncate().child(name.to_owned()))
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
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()));
        }
        el.when(row.menu, |d| d.child(self.context_menu(row.path, row.dir)))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // Claude just finished changing things: look again soon.
            HostEvent::TurnFinished(_) => {
                self.fetched_at = 0;
                self.relist = true;
            }
            // Maybe the user answered the "read files" question: try again.
            HostEvent::PluginsChanged => {
                self.waiting = false;
                self.fetched_at = 0;
                self.relist = true;
            }
            HostEvent::ViewsChanged => self.close_unshown(),
            HostEvent::KeybindingsChanged => self.mention_keys = None,
            _ => {}
        }
        self.publish();
    }
}

impl Files {
    fn handle_event(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::Timer(token) => {
                if self.timer.as_deref() == Some(token.as_str()) {
                    // Handling it re-renders the panel, which fetches and re-arms.
                    self.timer = None;
                }
                return;
            }
            UiEvent::SplitResized((id, sizes)) if id == SPLIT => {
                self.view.split = sizes;
                self.save_view();
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == GOTO => {
                match key.as_str() {
                    "enter" => self.go_to(&state.text),
                    "escape" => host::set_input_text(GOTO, ""),
                    _ => {}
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
                            }
                            self.reveal(&path);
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
            "close-file" => self.close_file(),
            // From the menu or footer ("mention:<path>"), or the command.
            "mention" => {
                let path = if arg.is_empty() { self.view.selected.clone() } else { Some(arg.to_owned()) };
                self.close_menu();
                if let Some(path) = path {
                    self.mention(&path);
                }
            }
            "go-to-line" => {
                if self.view.handle.is_some() {
                    host::focus_input(GOTO);
                }
            }
            "retry-open" => {
                self.open_error = None;
                self.pane_errors.clear();
                self.declined = false;
            }
            "open-in-pane" => {
                self.close_menu();
                if let Some(path) = self.absolute(arg) {
                    host::open(&Ref::file(path).as_string(), Placement::Beside);
                }
            }
            "open-path" => host::open_url(&file_url(arg)),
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
                self.relist = true;
                self.fetch();
            }
            "open-current" => {
                if let Some(path) = self.view.open.clone().and_then(|rel| self.absolute(&rel)) {
                    host::open_url(&file_url(&path));
                }
            }
            "projects-menu" => self.projects_menu = !self.projects_menu,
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
            // A selection and file restored after a reload belong to this root.
            if !first {
                self.view.selected = None;
                self.close_file();
            }
            self.rows_dirty = true;
        }
        // An empty list usually means the host is still indexing: ask every tick.
        if self.root.is_some()
            && (self.files.is_empty() || host::now().saturating_sub(self.fetched_at) >= REFRESH_SECS)
        {
            self.fetch();
        }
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
            Err(err) => {
                if err.contains("Waiting for the user") {
                    self.waiting = true;
                } else if err.contains("declined") {
                    self.declined = true;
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

    // ---- The open file -----------------------------------------------------------

    fn open_file(&mut self, rel: &str) {
        if self.view.open.as_deref() == Some(rel) && self.view.handle.is_some() {
            return;
        }
        self.close_file();
        self.view.open = Some(rel.to_owned());
        self.save_view();
        self.sync_file();
    }

    fn close_file(&mut self) {
        if let Some(handle) = self.view.handle.take() {
            host::file_close(handle);
        }
        self.view.open = None;
        self.info = None;
        self.open_error = None;
        self.save_view();
    }

    /// Open the file the view wants if it isn't open (first time, or after
    /// a crash lost the handle), and refresh its info.
    fn sync_file(&mut self) {
        let Some(rel) = self.view.open.clone() else {
            self.info = None;
            return;
        };
        let Some(path) = self.absolute(&rel) else { return };
        if let Some(handle) = self.view.handle {
            match host::file(handle) {
                Some(info) if info.path == path => {
                    self.info = Some(info);
                    return;
                }
                Some(_) => host::file_close(handle),
                None => {}
            }
            self.view.handle = None;
        }
        self.info = None;
        if self.waiting || self.declined || self.open_error.is_some() {
            return;
        }
        match host::file_open(&path) {
            Ok(handle) => {
                self.view.handle = Some(handle);
                self.info = host::file(handle);
                self.save_view();
            }
            Err(err) if err.contains("Waiting for the user") => self.waiting = true,
            Err(err) if err.contains("declined") => self.declined = true,
            Err(err) => self.open_error = Some(err),
        }
    }

    /// "Go to line" (1-based, as shown).
    fn go_to(&mut self, text: &str) {
        let Some(handle) = self.view.handle else { return };
        if let Ok(line) = text.trim().replace([',', '_'], "").parse::<u64>() {
            host::file_view_scroll(handle, line.saturating_sub(1));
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
        flatten(&self.tree, "", 0, expanded, selected, menu, &mut rows);
        self.rows = rows;
    }

    // ---- Pieces ---------------------------------------------------------------

    /// The filter box, the tree (or filter matches) and the selection footer.
    fn tree_column(&self) -> El {
        let mut filter_keys = vec!["escape", "up", "down", "enter"];
        filter_keys.extend(self.mention_keys.iter().flatten().map(String::as_str));
        let body = match &self.root {
            None => empty_state("Open a thread to see its project's files.", true),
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
    }

    fn viewer(&self) -> El {
        let rel = self.view.open.clone().unwrap_or_default();
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_owned();
        let status = match &self.info {
            Some(info) if !info.done => {
                let pct = (info.indexed * 100).checked_div(info.size).unwrap_or(100);
                format!("{} · indexing {pct}% · {} lines so far", format_bytes(info.size), group(info.lines))
            }
            Some(info) => format!("{} · {} lines", format_bytes(info.size), group(info.lines)),
            None => String::new(),
        };
        let header = div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(8.)
            .py(6.)
            .border_b(1.)
            .border_color("border")
            .child(icon("file").size(13.).text_color("text-faint"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .child(div().truncate().medium().text_color("text").child(name).tooltip(rel.clone()))
                    .child(div().truncate().text_xs().text_color("text-faint").child(status)),
            )
            .when(self.info.as_ref().is_some_and(|i| !i.binary), |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(90.)
                        .px(6.)
                        .py(2.)
                        .rounded(5.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .text_xs()
                        .child(text_input(GOTO, "Go to line").max_lines(1).intercept(&["enter", "escape"])),
                )
            })
            .child(icon_button("x").tooltip("Close file").on_click("close-file"));

        let path = self.view.open.as_deref().and_then(|rel| self.absolute(rel)).unwrap_or_default();
        let body = self.file_body(&rel, &path, self.view.handle, self.info.as_ref(), self.open_error.as_deref());
        div().size_full().flex_col().text_sm().child(header).child(body)
    }

    /// What a viewer shows under its header: the file, or why it can't.
    /// `name` is how it's referred to in messages, `path` its absolute path.
    fn file_body(&self, name: &str, path: &str, handle: Option<u32>, info: Option<&FileInfo>, error: Option<&str>) -> El {
        match (info, error) {
            (_, Some(err)) => notice(err, Some(("Try again", "retry-open"))),
            (None, None) if self.declined => notice(
                "Files isn't allowed to read files. Allow it with `hal grant hal.files read-files`, then try again.",
                Some(("Try again", "retry-open")),
            ),
            (None, None) if self.waiting => notice("Waiting for you to allow reading files…", None),
            (None, None) => notice("Opening…", None),
            (Some(info), None) if info.binary => notice(
                &format!("{} looks like a binary file ({}), so it isn't shown.", name, format_bytes(info.size)),
                Some(("Open with default app", &action("open-path", path))),
            ),
            (Some(info), None) => {
                let view = div().flex_1().min_h_0().child(file_view(handle.unwrap_or_default()));
                match &info.error {
                    Some(err) => div()
                        .flex_1()
                        .min_h_0()
                        .flex_col()
                        .child(div().px(10.).py(4.).text_xs().text_color("warning").child(err.clone()))
                        .child(view),
                    None => view,
                }
            }
        }
    }

    // ---- Files in their own panes ----------------------------------------------

    /// A `file:` reference, in a pane of its own.
    fn file_pane(&mut self, view: &ViewInfo) -> El {
        let Some(path) = Ref::of(view).and_then(|r| r.id_of(Ref::FILE).map(str::to_owned)) else {
            return notice("No file to show.", None);
        };
        let handle = self.pane_handle(&path);
        let info = handle.and_then(host::file);
        let status = match &info {
            Some(info) if !info.done => format!("{} · indexing · {} lines so far", format_bytes(info.size), group(info.lines)),
            Some(info) => format!("{} · {} lines", format_bytes(info.size), group(info.lines)),
            None => String::new(),
        };
        let header = div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(10.)
            .py(4.)
            .border_b(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .child(div().flex_1().min_w_0().truncate().child(path.clone()).tooltip(path.clone()))
            .child(div().flex_none().child(status));
        let error = self.pane_errors.get(&path).cloned();
        div()
            .size_full()
            .flex_col()
            .text_sm()
            .child(header)
            .child(self.file_body(&path, &path, handle, info.as_ref(), error.as_deref()))
    }

    /// The handle a pane shows `path` with, opening it the first time.
    fn pane_handle(&mut self, path: &str) -> Option<u32> {
        if let Some(&handle) = self.panes.get(path) {
            if host::file(handle).is_some_and(|i| i.path == path) {
                return Some(handle);
            }
            // Lost (a crash) or reused: open it again.
            self.panes.remove(path);
        }
        if self.waiting || self.declined || self.pane_errors.contains_key(path) {
            return None;
        }
        match host::file_open(path) {
            Ok(handle) => {
                self.panes.insert(path.to_owned(), handle);
                session::save(PANES_KEY, &self.panes);
                Some(handle)
            }
            Err(err) if err.contains("Waiting for the user") => {
                self.waiting = true;
                None
            }
            Err(err) if err.contains("declined") => {
                self.declined = true;
                None
            }
            Err(err) => {
                self.pane_errors.insert(path.to_owned(), err);
                None
            }
        }
    }

    /// Close the files no pane shows any more (another workspace's panes
    /// count: their views come back when it does).
    fn close_unshown(&mut self) {
        let on_screen = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID && v.surface == "file")
            .map(|v| v.reference);
        let shown: Vec<String> = on_screen
            .chain(host::offscreen())
            .filter_map(|r| Some(Ref::parse(&r)?.id_of(Ref::FILE)?.to_owned()))
            .collect();
        let before = self.panes.len();
        self.panes.retain(|path, handle| {
            let keep = shown.contains(path);
            if !keep {
                host::file_close(*handle);
            }
            keep
        });
        self.pane_errors.retain(|path, _| shown.contains(path));
        if self.panes.len() != before {
            session::save(PANES_KEY, &self.panes);
        }
    }

    /// Put the open files in the catalog: the viewer's, and those in panes.
    /// Only when they changed (never from `render`: publishing re-renders).
    fn publish(&mut self) {
        let mut paths: Vec<String> = self.view.open.as_deref().and_then(|rel| self.absolute(rel)).into_iter().collect();
        for path in self.panes.keys() {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        if paths == self.published {
            return;
        }
        let entries: Vec<CatalogEntry> = paths
            .iter()
            .map(|path| {
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                CatalogEntry {
                    reference: Ref::file(path.clone()).as_string(),
                    title: name.to_owned(),
                    icon: Some("file".into()),
                    detail: Some(dir.to_owned()),
                    busy: false,
                    status: None,
                }
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = paths;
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
            menu = menu.child(menu_item("Open in a pane", false, action("open-in-pane", path)));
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
        let indexing = self.info.as_ref().is_some_and(|i| !i.done) || (self.files.is_empty() && self.fetches < 40);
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

/// Append the keys of `dir`'s visible rows: folders first, then files.
fn flatten(
    dir: &Dir,
    prefix: &str,
    depth: u32,
    expanded: &BTreeSet<String>,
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
                depth,
                path: &path,
            }
            .key(),
        );
        if open {
            flatten(sub, &path, depth + 1, expanded, selected, menu, out);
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
    depth: u32,
    path: &'a str,
}

impl<'a> Row<'a> {
    /// `<flags>|<depth>|<path>`; the path goes last since it may contain `|`.
    fn key(&self) -> String {
        let flag = |on: bool, c: char| if on { c } else { '.' };
        format!(
            "{}{}{}{}{}{}|{}|{}",
            flag(self.flat, 'm'),
            flag(self.dir, 'd'),
            flag(self.ignored, 'i'),
            flag(self.expanded, '+'),
            flag(self.selected, '*'),
            flag(self.menu, '!'),
            self.depth,
            self.path
        )
    }

    fn parse(key: &'a str) -> Option<Row<'a>> {
        let mut parts = key.splitn(3, '|');
        let flags = parts.next()?.as_bytes();
        let depth = parts.next()?.parse().ok()?;
        let path = parts.next()?;
        if flags.len() != 6 {
            return None;
        }
        Some(Row {
            flat: flags[0] == b'm',
            dir: flags[1] == b'd',
            ignored: flags[2] == b'i',
            expanded: flags[3] == b'+',
            selected: flags[4] == b'*',
            menu: flags[5] == b'!',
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

fn notice(message: &str, button_action: Option<(&str, &str)>) -> El {
    div()
        .flex_1()
        .flex_col()
        .items_center()
        .gap(10.)
        .pt(32.)
        .px(16.)
        .text_color("text-faint")
        .child(sel_text(message.to_owned()).text_center())
        .when_some(button_action, |d, (label, act)| d.child(button(label).on_click(act)))
}

/// "1.4 MB", in powers of 1000 like Finder.
fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1000. && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    if unit == 0 { format!("{n} bytes") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// "12,345,678".
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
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
        flatten(tree, "", 0, &expanded, Some("src/lib.rs"), None, &mut out);
        out
    }

    #[test]
    fn builds_folders_first_case_insensitively() {
        let tree = Dir::build(&paths(&["b.txt", "src/lib.rs", "README.md", "src/a/x.rs", "Docs/y.md", "a.txt"]));
        assert_eq!(
            visible(&tree, &[]),
            [".d....|0|Docs", ".d....|0|src", "......|0|a.txt", "......|0|b.txt", "......|0|README.md"]
        );
        assert_eq!(
            visible(&tree, &["src", "src/a"]),
            [
                ".d....|0|Docs",
                ".d.+..|0|src",
                ".d.+..|1|src/a",
                "......|2|src/a/x.rs",
                "....*.|1|src/lib.rs",
                "......|0|a.txt",
                "......|0|b.txt",
                "......|0|README.md",
            ]
        );
    }

    #[test]
    fn row_keys_round_trip() {
        let row = Row { flat: true, dir: false, ignored: true, expanded: false, selected: true, menu: true, depth: 3, path: "a|b/c" };
        let key = row.key();
        let back = Row::parse(&key).unwrap();
        assert!(back.flat && !back.dir && back.ignored && !back.expanded && back.selected && back.menu);
        assert_eq!((back.depth, back.path), (3, "a|b/c"));
        assert!(Row::parse("junk").is_none());
    }

    #[test]
    fn formats_sizes_and_counts() {
        assert_eq!(format_bytes(512), "512 bytes");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1_929_090_000), "1.9 GB");
        assert_eq!(group(12345678), "12,345,678");
        assert_eq!(group(999), "999");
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
