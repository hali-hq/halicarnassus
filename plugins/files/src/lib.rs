//! Files: a project's folder tree, in as many panes as you like.
//!
//! Each pane showing Files has its own state ([`pane`]): which thread or
//! folder it shows, expanded folders, selection, filter and scroll. A pane
//! opens on the thread you were last in and stays on it, so two Files panes
//! can sit beside two threads; its header's menu pins a project or worktree
//! instead, or makes it follow whichever thread you're in. Commands that
//! don't come from a pane (⌘⇧E, Collapse all…) act on the Files pane with the
//! keyboard, else the one used last.
//!
//! The tree is listed with `host::read_folder` (the root and each expanded
//! folder), which needs the "read-files" capability: the user is asked the
//! first time. Entries git ignores are hidden unless Settings → Files says to
//! show them (then they're dimmed). Until reading is allowed, the tree is
//! built from the host's project file index instead (`host::search_files`
//! with an empty query: files that aren't ignored, up to 30,000), which also
//! serves the filter.
//!
//! Nothing polls. The host keeps a project's index up to date from file
//! events and says `files-changed` with the folder when files in it change
//! or its repository's state moves (a commit, a checkout, staging); panes on
//! that folder then fetch the list again and ask git for their marks. Only
//! while the host is still indexing a folder does a pane ask again every
//! [`INDEXING_TICK_MS`], until the files come or the host says it's done.
//!
//! Clicking a file opens it in the viewer (`hal.viewer`, which shows every
//! `file:` reference): in a preview tab in the Files pane that follows the
//! clicks. ⌘-click places a new pane, ⌘⇧-click opens a separate tab.
//!
//! Each pane's state is written to session state as it changes, so it
//! survives reloads, crashes and restarts.
//!
//! The header's menu also lists the repository's worktrees (`git worktree
//! list`), to look into one without switching threads (also from the
//! keyboard: Files: Next / Previous worktree). A folder that's removed (a
//! worktree merged and cleaned up) says so rather than quietly showing
//! something else.
//!
//! On a branch other than the main checkout's, files the branch added are
//! green and ones it changed amber, and folders holding them get a dot: the
//! same changes the Changes panel lists (see [`git`]). Show diff (`d`, the
//! pencil on the row, or its menu) opens that file's diff in the Changes
//! panel's diff view. git runs as the user,
//! so this needs the "process" capability; without it there are no marks
//! and no worktrees in the menu.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use hal_sdk::util::file_url;
use hal_sdk::{
    interests::{self, Interest, Topic},
    process::{self, Output},
    *,
};

mod git;
mod listing;
mod pane;

use git::Mark;
use pane::{Pane, Saved, Shared, pane_key, pane_of_id, panel_shown, thread_of_view};

const ID: &str = "hal.files";
/// The panel, as a reference.
const PANEL: &str = "panel:hal.files/files";
/// Every pane's [`Saved`], and the thread you were last in: all of it in
/// session state (reloads, crashes, restarts in place), and each pane's
/// lasting state ([`Saved::lasting`]) in the plugin's storage on disk too,
/// for after quitting.
const STATE_KEY: &str = "panes";
/// Session state from before panes had their own: one [`Saved`].
const LEGACY_KEY: &str = "view";
/// The layout, which can show a file in the pane showing another.
const LAYOUTS: &str = "hal.layouts";
/// The most files the host indexes per project.
const MAX_FILES: u32 = 30_000;
const MAX_MATCHES: u32 = 300;
/// While the host is still indexing the folder shown, ask again this often.
const INDEXING_TICK_MS: u32 = 250;
/// A pane drawn before the host listed its view: draw again this soon.
const RETRY_MS: u32 = 50;
/// Forget a pane not drawn for this long (seconds): it was closed.
const FORGET_SECS: u64 = 30 * 24 * 3600;
/// Note that a pane was drawn at most this often (seconds), to save rarely.
const SEEN_SECS: u64 = 3600;
/// A thread you went to within this long (ms) of clicking or pressing a key
/// that moves about was your doing (see `host::user_input_age`).
const BY_USER_MS: u64 = 1_000;
/// Setting (`host::kv_*`): show entries git ignores.
const SHOW_IGNORED_KEY: &str = "show-ignored";
const ROW_H: f32 = 24.;

/// All view keys claimed while the tree has focus (including `mention`).
/// Rebindable in Settings › Keybindings.
pub(crate) const VIEW_KEYS: [keys::KeyDef; 8] = [
    ("next", "Files: Select the next row", &["down", "j"]),
    ("prev", "Files: Select the previous row", &["up", "k"]),
    ("open", "Files: Open the file, or fold the folder", &["enter", "o"]),
    ("unfold", "Files: Unfold the folder", &["right", "l"]),
    ("fold", "Files: Fold the folder (from inside it: go to it)", &["left", "h"]),
    ("filter", "Files: Filter the files", &["/"]),
    ("diff", "Files: Show the changed file's diff", &["d"]),
    ("mention", "Mention the selected file in the composer", &["alt-enter"]),
];
/// The plugin with the diff view (`show-diff <thread> <file>`).
const CHANGES: &str = "hal.changes";
/// Pane keys of views another device mounted (`host::phone_views`: a paired
/// computer's pane, or a phone's), by view id: they aren't in this window's
/// slots. Never saved: the view's id is gone after a restart, and the
/// device mounts it again as a new one.
pub(crate) const REMOTE_PANE: &str = "remote/";
const INDENT: f32 = 14.;

/// What survives reloads and restarts.
#[derive(Default)]
struct State {
    panes: BTreeMap<String, Saved>,
    last_thread: Option<String>,
}
persist!(State { panes, last_thread });

impl State {
    fn lasting(&self) -> State {
        State {
            panes: self.panes.iter().map(|(key, saved)| (key.clone(), saved.lasting())).collect(),
            last_thread: None,
        }
    }
}

/// Whether what just happened followed the user's own input closely: an
/// agent opening a thread doesn't.
fn by_user() -> bool {
    host::user_input_age().is_some_and(|ms| ms <= BY_USER_MS)
}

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
    sh: Shared,
    /// Every pane known: on screen, off screen (another workspace, a tab
    /// behind another), or saved before a restart.
    panes: BTreeMap<String, Pane>,
    /// Views drawn → the pane each is ([`pane_key`]). A view stays in the
    /// slot it was mounted in, so this never goes stale; kept views (a tab
    /// behind another) draw at once when they come back.
    keys: BTreeMap<u64, String>,
    /// The pane used last: commands act on it when no Files pane has the
    /// keyboard.
    last_pane: Option<String>,
    /// The one panel's state from before panes had their own: the first pane
    /// drawn carries on with it.
    legacy: Option<Saved>,
    /// What's on disk under `STATE_KEY`, to write only when it changes.
    on_disk: Option<String>,
    /// Focus the filter of the next pane drawn (⌘⇧E opened one).
    focus_filter: bool,
    /// Token of the pending indexing timer, if one is armed.
    timer: Option<String>,
    timer_seq: u64,
    /// A retry timer is armed (see `RETRY_MS`).
    retry: bool,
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
            .setting(
                "show-ignored",
                "Ignored files",
                "gitignore hidden build target node_modules show",
            )
            .command("toggle", "Toggle files", Some("cmd-shift-e"))
            .command("collapse-all", "Files: Collapse all folders", None)
            .command("mention", "Files: Mention the selected file in the composer", None)
            .command("next-worktree", "Files: Show the next worktree", None)
            .command("previous-worktree", "Files: Show the previous worktree", None)
            .command("this-thread", "Files: Show the thread you're in", None)
            .command("follow", "Files: Follow the thread you're in", None);
        keys::declare(&VIEW_KEYS, built).capability("read-files").capability("process").build()
    }

    fn init(&mut self, previous: Option<String>) {
        // A reload carries the state over, a restart in place reads it back,
        // and after quitting what lasts comes from disk. From a build before
        // panes had their own state, the one panel's carries on.
        self.on_disk = host::kv_get(STATE_KEY);
        let state = util::restore::<State>(previous.clone())
            .filter(|s| !s.panes.is_empty() || s.last_thread.is_some())
            .or_else(|| session::load::<State>(STATE_KEY))
            .or_else(|| util::restore::<State>(self.on_disk.clone()));
        if let Some(state) = state {
            self.load(state);
        }
        // Another device's panes, carried over a hot swap: only those still
        // mounted (after a restart in place none are, and ids start over).
        let mounted: BTreeSet<String> =
            host::phone_views().iter().map(|v| format!("{REMOTE_PANE}{}", v.id)).collect();
        self.panes.retain(|key, _| !key.starts_with(REMOTE_PANE) || mounted.contains(key));
        if self.panes.is_empty() {
            self.legacy = session::load::<Saved>(LEGACY_KEY).or_else(|| util::restore(previous));
        }
        self.sh.show_ignored = host::kv_get(SHOW_IGNORED_KEY).is_some();
        // Tell this instance's timers apart from any a previous build left armed.
        self.timer_seq = host::now() * 1000;
        // git a previous build started: its answer would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        interests::subscribe(&[
            // A turn ending in any thread may have changed a folder shown
            // (`TurnFinished`); the thread you pick (`ActiveThreadChanged`);
            // the threads, projects and folders a pane goes by.
            Interest::all(Topic::Threads),
            // Which view is which pane, the one with the keyboard, and the
            // one you went to (`FocusChanged`).
            Interest::all(Topic::Views),
            // The user answering the "read files" or "run programs" question
            // (`PluginsChanged`), and `capability` read while drawing.
            Interest::all(Topic::Plugins),
            // Rebound keys (`KeybindingsChanged`): the keys taken and the hints.
            Interest::all(Topic::Keybindings),
            // The project's files changed (`FilesChanged`), and the filter's
            // matches (`search_files`).
            Interest::all(Topic::Files),
        ]);
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.state())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == "settings" {
            return self.settings(highlighted_setting(view).as_deref());
        }
        self.sync_keys();
        let Some(key) = self.key_of(view.id) else {
            // Not listed yet: drawn for the first time. Its pane is known next frame.
            self.retry_soon();
            return div().size_full();
        };
        let Files { sh, panes, legacy, focus_filter, .. } = self;
        // The one panel's state from before panes had their own goes to a
        // pane of this Mac's, not to another device's view.
        let legacy = if key.starts_with(REMOTE_PANE) { None } else { legacy.take() };
        let pane = panes.entry(key.clone()).or_insert_with(|| Pane::new(key, &sh.here(), legacy));
        pane.view = Some(view.id);
        let now = host::now();
        if now.saturating_sub(pane.saved.seen) >= SEEN_SECS {
            pane.saved.seen = now;
            pane.changed = true;
        }
        pane.sync(sh);
        if pane.rows_dirty {
            pane.rebuild_rows();
        }
        if std::mem::take(&mut pane.focus_filter) | std::mem::take(focus_filter) {
            host::focus_input(&pane.filter_id());
        }
        // In a workspace tagged with another computer's project, that
        // computer's Files takes this pane's place.
        let handing = pane
            .follows_remote(sh)
            .then(|| hal_sdk::remote::hand_over(view, &view.reference))
            .flatten();
        let el = pane.tree_column(sh, host::focused_view() == Some(view.id), handing.as_deref());
        if pane.has_root() && pane.indexing() {
            self.arm_timer();
        }
        self.flush();
        el
    }

    fn render_item(&mut self, _view: &ViewInfo, list: &str, key: &str) -> El {
        pane_of_id(list).and_then(|p| self.panes.get(p)).map_or_else(div, |pane| pane.row(key))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.flush();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // A turn just finished: look again soon in panes showing its folder.
            HostEvent::TurnFinished(thread) => {
                if let Some(location) = host::thread_location(&thread) {
                    self.invalidate_for_location(&location);
                }
            }
            // Files changed in a folder a pane shows, or its repository's
            // state moved: the list and the marks may be out of date.
            HostEvent::FilesChanged(root) => {
                for pane in self.panes.values_mut().filter(|p| p.shows(&root)) {
                    pane.stale = true;
                    pane.indexed = true;
                    pane.marks_stale = true;
                }
            }
            // Maybe the user answered the "read files" or "run programs"
            // question: try again.
            HostEvent::PluginsChanged => {
                self.sh.waiting = false;
                self.sh.git_blocked = false;
                for pane in self.panes.values_mut() {
                    pane.stale = true;
                    pane.relist = true;
                    pane.marks_stale = true;
                    pane.worktrees_stale = true;
                }
            }
            HostEvent::ProcessExited((id, _)) => {
                let Some((job, key, root)) = self.sh.jobs.remove(&id) else { return };
                match self.panes.get_mut(&key) {
                    Some(pane) => pane.git_finished(&id, job, &root),
                    None => {
                        let _ = Output::new(&id).read_string();
                        process::forget(&id);
                    }
                }
            }
            HostEvent::KeybindingsChanged => {
                self.sh.mention_keys = None;
                self.sh.tree_keys.invalidate();
            }
            HostEvent::WorkerMessage((name, message)) if name == listing::WORKER => {
                if let Some(answer) = listing::Answer::parse(&message)
                    && let Some(pane) = self.panes.get_mut(&answer.pane)
                {
                    pane.listed(&mut self.sh, answer);
                }
            }
            // List here from now on, starting now. What was queued for the
            // worker goes with it.
            HostEvent::WorkerError((name, error))
                if name == listing::WORKER && !self.sh.worker_failed =>
            {
                host::log(&format!("[files] listing in the worker failed: {error}"));
                worker::stop(listing::WORKER);
                self.sh.worker_failed = true;
                for pane in self.panes.values_mut() {
                    pane.stale = true;
                    pane.relist = true;
                }
            }
            // You went to a thread: clicked in it, or moved there with the
            // keyboard. A thread an agent focused doesn't count.
            HostEvent::FocusChanged(Some(id)) => {
                let views = host::views();
                if let Some(thread) = thread_of_view(&views, id).filter(|_| by_user()) {
                    self.note_thread(thread);
                }
                if views.iter().any(|v| v.id == id && v.plugin == ID) {
                    self.last_pane = pane_key(&views, id);
                }
            }
            // You picked a thread (the sidebar, ⌘K, a pane's picker); one an
            // agent opened doesn't count.
            HostEvent::ActiveThreadChanged(Some(thread)) if by_user() => self.note_thread(thread),
            HostEvent::PhoneViewsChanged => self.forget_remote_panes(),
            _ => {}
        }
    }
}

impl Files {
    fn load(&mut self, state: State) {
        let now = host::now();
        self.sh.last_thread = state.last_thread;
        self.panes = state
            .panes
            .into_iter()
            .filter(|(_, saved)| now.saturating_sub(saved.seen) < FORGET_SECS)
            .map(|(key, saved)| (key.clone(), Pane::restored(key, saved)))
            .collect();
    }

    /// Every pane's state, for a hot swap (`save_state`): view ids last
    /// through it, so another device's panes carry on too.
    fn state(&self) -> State {
        State {
            panes: self.panes.iter().map(|(key, pane)| (key.clone(), pane.saved.clone())).collect(),
            last_thread: self.sh.last_thread.clone(),
        }
    }

    /// What's written to session state and disk: this Mac's panes only.
    /// Another device's view is mounted again as a new one after a restart.
    fn saved_state(&self) -> State {
        let mut state = self.state();
        state.panes.retain(|key, _| !key.starts_with(REMOTE_PANE));
        state
    }

    /// Write the state if a pane's changed.
    fn flush(&mut self) {
        let mut changed = false;
        for pane in self.panes.values_mut() {
            changed |= std::mem::take(&mut pane.changed);
        }
        if changed {
            self.save();
        }
    }

    fn invalidate_for_location(&mut self, location: &host::WorkLocation) {
        for pane in self.panes.values_mut().filter(|p| p.overlaps_location(location)) {
            pane.stale = true;
            pane.relist = true;
            pane.marks_stale = true;
        }
    }

    /// Disk KV payload to write for `state`, or `None` when disk is already up to date.
    fn disk_payload(&self, state: &State) -> Option<String> {
        if self.on_disk.is_none() && state.panes.is_empty() {
            return None;
        }
        let lasting = util::save(&state.lasting())?;
        (self.on_disk.as_deref() != Some(lasting.as_str())).then_some(lasting)
    }

    fn save(&mut self) {
        let state = self.saved_state();
        session::save(STATE_KEY, &state);
        if let Some(lasting) = self.disk_payload(&state) {
            host::kv_set(STATE_KEY, Some(&lasting));
            self.on_disk = Some(lasting);
        }
    }

    fn note_thread(&mut self, thread: String) {
        if self.sh.last_thread.as_ref() != Some(&thread) {
            self.sh.last_thread = Some(thread);
            self.save();
        }
    }

    /// The pane view `id` shows, once the host lists the view.
    fn key_of(&mut self, id: u64) -> Option<String> {
        let slot = match self.keys.entry(id) {
            Entry::Occupied(known) => return Some(known.get().clone()),
            Entry::Vacant(slot) => slot,
        };
        let key =
            pane_key(&host::views(), id).or_else(|| remote_pane_key(&host::phone_views(), id))?;
        Some(slot.insert(key).clone())
    }

    /// Forget the panes of remote views that were unmounted.
    fn forget_remote_panes(&mut self) {
        let mounted: BTreeSet<u64> = host::phone_views().iter().map(|v| v.id).collect();
        self.keys.retain(|id, key| !key.starts_with(REMOTE_PANE) || mounted.contains(id));
        let keys = &self.keys;
        self.panes
            .retain(|key, _| !key.starts_with(REMOTE_PANE) || keys.values().any(|k| k == key));
    }

    /// The pane commands act on: the Files pane with the keyboard, else the
    /// one used last, else any on screen. A pane closed (or in another
    /// workspace) isn't one: a command there would change nothing you see.
    fn command_pane(&self) -> Option<String> {
        let views = host::views();
        let shown: Vec<String> = views
            .iter()
            .filter(|v| v.plugin == ID && v.reference == PANEL)
            .filter_map(|v| pane_key(&views, v.id))
            .collect();
        let focused = host::focused_view().and_then(|id| pane_key(&views, id));
        focused
            .into_iter()
            .chain(self.last_pane.clone())
            .chain(shown.first().cloned())
            .find(|key| shown.contains(key) && self.panes.contains_key(key))
    }

    fn with_pane<R>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Pane, &mut Shared) -> R,
    ) -> Option<R> {
        let pane = self.panes.get_mut(key)?;
        Some(f(pane, &mut self.sh))
    }

    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let from = match view.filter(|v| v.surface != "settings") {
            Some(view) => self.key_of(view.id),
            None => None,
        };
        if from.is_some() {
            self.last_pane.clone_from(&from);
        }
        match event {
            // The tree's own keys (it has the keyboard, not the filter).
            UiEvent::InputKey((state, key)) if state.id.is_empty() => {
                if let Some(from) = from {
                    self.with_pane(&from, |pane, sh| pane.tree_key(sh, &state, &key));
                }
            }
            UiEvent::Action(a) | UiEvent::Command(a) => self.act(from, &a),
            UiEvent::Timer(token) => {
                if self.timer.as_ref().is_some_and(|t| *t == token) {
                    // Handling it re-renders the panes, which fetch and re-arm.
                    self.timer = None;
                } else if token.starts_with("retry:") {
                    self.retry = false;
                }
            }
            UiEvent::InputChanged(state) => {
                if let Some(key) = pane_of_id(&state.id).map(str::to_owned) {
                    self.with_pane(&key, |pane, _| pane.set_filter(&state.text));
                }
            }
            UiEvent::InputKey((state, key)) => {
                let Some(pane_key) = pane_of_id(&state.id).map(str::to_owned) else { return };
                self.with_pane(&pane_key, |pane, sh| {
                    if sh.mention_keys().contains(&key) {
                        pane.mention_selected();
                        return;
                    }
                    match key.as_str() {
                        "escape" => pane.escape_filter(),
                        "up" => pane.move_selection(-1),
                        "down" => pane.move_selection(1),
                        "enter" => pane.open_selected(sh),
                        _ => {}
                    }
                });
            }
            _ => {}
        }
    }

    /// An action from pane `from`'s view, or a command (`from` is none: the
    /// command pane's).
    fn act(&mut self, from: Option<String>, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "toggle" => {
                if panel_shown() {
                    host::close(PANEL);
                } else {
                    host::open(PANEL, Placement::Beside);
                    self.focus_filter = true;
                }
            }
            "show-ignored" => {
                self.sh.show_ignored = arg == "on";
                host::kv_set(SHOW_IGNORED_KEY, self.sh.show_ignored.then_some("on"));
                for pane in self.panes.values_mut() {
                    pane.relist = true;
                    pane.stale = true;
                }
            }
            // This Mac's folder chooser: not for another device's pane.
            "open-project" if !from.as_deref().is_some_and(|k| k.starts_with(REMOTE_PANE)) => {
                host::open_folder();
            }
            "open-project" => {}
            _ => {
                let Some(key) = from.or_else(|| self.command_pane()) else {
                    // No Files pane on screen: the worktree keys show one.
                    if matches!(name, "next-worktree" | "previous-worktree") {
                        host::open(PANEL, Placement::Beside);
                    }
                    return;
                };
                self.with_pane(&key, |pane, sh| pane.act(sh, name, arg));
            }
        }
    }

    /// Claim the tree's keys (and populate `mention_keys` for the filter box's
    /// intercept list) once, and again after keybindings change.
    fn sync_keys(&mut self) {
        self.sh.tree_keys.sync(&VIEW_KEYS);
        let _ = self.sh.mention_keys();
    }

    /// Render again soon: a pane is waiting for the host to index its folder.
    fn arm_timer(&mut self) {
        if self.timer.is_some() {
            return;
        }
        self.timer_seq += 1;
        let token = format!("refresh:{}", self.timer_seq);
        host::set_timer(INDEXING_TICK_MS, &token);
        self.timer = Some(token);
    }

    fn retry_soon(&mut self) {
        if !std::mem::replace(&mut self.retry, true) {
            self.timer_seq += 1;
            host::set_timer(RETRY_MS, &format!("retry:{}", self.timer_seq));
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
                    .child(option("Hide", !self.sh.show_ignored, "off"))
                    .child(option("Show", self.sh.show_ignored, "on")),
            )
            .when(self.sh.declined, |d| {
                d.child(
                    text("Files isn't allowed to read files, so the tree comes from the project index, without ignored files.")
                        .text_xs()
                        .text_color("warning"),
                )
            })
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
fn list_dir(
    root: &str,
    rel: &str,
    expanded: &BTreeSet<String>,
    show_ignored: bool,
) -> Result<Dir, String> {
    let root_trimmed = root.trim_end_matches('/');
    let abs =
        if rel.is_empty() { root_trimmed.to_owned() } else { format!("{root_trimmed}/{rel}") };
    let mut dir = Dir::default();
    for entry in host::read_folder(&abs)? {
        if entry.name == ".git" || (entry.ignored && !show_ignored) {
            continue;
        }
        if entry.ignored {
            dir.ignored.insert(entry.name.clone());
        }
        let path =
            if rel.is_empty() { entry.name.clone() } else { format!("{rel}/{}", entry.name) };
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
    let join =
        |name: &str| if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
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
    let mut state = ui::empty_state(message);
    if offer_folder {
        state = state.action(button("Open folder…").on_click("open-project"));
    }
    state.into_el()
}

/// The folder shown was removed (a worktree cleaned up after merging, say).
fn gone_state() -> El {
    ui::empty_state("This folder was removed.")
        .action(button("Show the thread you're in").on_click("this-thread"))
        .action(button("Follow the thread you're in").on_click("follow"))
        .into_el()
}

fn menu_box(anchor: OverlayAnchor, close: &str, id: &str) -> El {
    ui::menu_frame(anchor, close).id(id.to_owned()).w(240.).max_h(400.).scroll_y()
}

fn menu_item(label: &str, checked: bool, act: String) -> El {
    ui::menu_item(label).selected(checked).on_click(act).into_el()
}

fn menu_heading(label: &str) -> El {
    ui::menu_heading(label)
}

fn menu_separator() -> El {
    ui::menu_separator()
}

export_plugin!(Files, worker: listing::Lister);

/// The pane key of view `id` if another device mounted it (it's in
/// `host::phone_views`, not in this window's slots): one pane per view.
fn remote_pane_key(remote: &[ViewEntry], id: u64) -> Option<String> {
    remote.iter().any(|v| v.id == id).then(|| format!("{REMOTE_PANE}{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, slot: &str, parent: Option<u64>) -> ViewEntry {
        ViewEntry {
            id,
            plugin: ID.into(),
            surface: "files".into(),
            reference: PANEL.into(),
            props: String::new(),
            parent,
            slot: slot.into(),
        }
    }

    #[test]
    fn a_remote_view_is_its_own_pane_and_isnt_saved() {
        // Not in this window's slots, but another device mounted it.
        assert_eq!(pane_key(&[], 7), None);
        let remote = [entry(7, "phone", None)];
        assert_eq!(remote_pane_key(&remote, 7).as_deref(), Some("remote/7"));
        assert_eq!(remote_pane_key(&remote, 8), None);

        let mut files = Files::default();
        files.panes.insert("remote/7".into(), Pane::restored("remote/7".into(), Saved::default()));
        files.panes.insert(
            "hal.layouts/pane-1".into(),
            Pane::restored("hal.layouts/pane-1".into(), Saved::default()),
        );
        let saved: Vec<String> = files.saved_state().panes.into_keys().collect();
        assert_eq!(saved, ["hal.layouts/pane-1"]);
        // A hot swap carries both over.
        assert_eq!(files.state().panes.len(), 2);
    }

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
        let tree = Dir::build(&paths(&[
            "b.txt",
            "src/lib.rs",
            "README.md",
            "src/a/x.rs",
            "Docs/y.md",
            "a.txt",
        ]));
        assert_eq!(
            visible(&tree, &[]),
            [
                ".d.....|0|Docs",
                ".d....M|0|src",
                ".......|0|a.txt",
                ".......|0|b.txt",
                ".......|0|README.md"
            ]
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
        assert!(
            back.flat && !back.dir && back.ignored && !back.expanded && back.selected && back.menu
        );
        assert_eq!((back.mark, back.depth, back.path), (Mark::Added, 3, "a|b/c"));
        assert!(Row::parse("junk").is_none());
    }

    #[test]
    fn fingerprint_sees_boundaries() {
        assert_ne!(fingerprint(&paths(&["ab", "c"])), fingerprint(&paths(&["a", "bc"])));
    }

    #[test]
    fn thread_switches_stay_in_session_state_and_skip_disk_kv() {
        let mut files = Files::default();
        // Empty initial state with nothing on disk skips disk KV even after thread switches.
        files.sh.last_thread = Some("thread-init".into());
        assert_eq!(files.disk_payload(&files.saved_state()), None);

        let saved = Saved { pinned: Some("/tmp/repo-a".into()), ..Saved::default() };
        files.panes.insert(
            "hal.layouts/pane-1".into(),
            Pane::restored("hal.layouts/pane-1".into(), saved),
        );
        let initial = files.disk_payload(&files.saved_state());
        assert!(initial.is_some(), "opening the first pane writes disk KV");
        files.on_disk = initial;

        let mut kv_writes = 0usize;
        for i in 0..50 {
            files.sh.last_thread = Some(format!("thread-{i}"));
            if let Some(payload) = files.disk_payload(&files.saved_state()) {
                kv_writes += 1;
                files.on_disk = Some(payload);
            }
        }
        assert_eq!(kv_writes, 0, "thread switches must not rewrite disk KV");

        // Hot-reload (`save_state`) and session state (`saved_state`) keep `last_thread`.
        let hot = util::restore::<State>(files.save_state()).unwrap();
        assert_eq!(hot.last_thread.as_deref(), Some("thread-49"));
        assert_eq!(files.saved_state().last_thread.as_deref(), Some("thread-49"));

        // Expanding a folder, opening a pane, or closing a pane still changes disk KV.
        files
            .panes
            .get_mut("hal.layouts/pane-1")
            .unwrap()
            .saved
            .expanded
            .entry("/tmp/repo-a".into())
            .or_default()
            .insert("src".into());
        let after_expand = files.disk_payload(&files.saved_state());
        assert!(after_expand.is_some());
        files.on_disk = after_expand;

        files.panes.insert(
            "hal.layouts/pane-2".into(),
            Pane::restored("hal.layouts/pane-2".into(), Saved::default()),
        );
        let after_open = files.disk_payload(&files.saved_state());
        assert!(after_open.is_some());
        files.on_disk = after_open;

        files.panes.remove("hal.layouts/pane-2");
        assert!(files.disk_payload(&files.saved_state()).is_some());
    }

    #[test]
    fn turn_finished_invalidates_only_overlapping_panes() {
        let make_pane = |key: &str, root: &str| {
            let mut pane = Pane::restored(key.into(), Saved::default());
            pane.set_root(Some(root.into()));
            pane.stale = false;
            pane.relist = false;
            pane.marks_stale = false;
            pane
        };
        let reset = |files: &mut Files| {
            for pane in files.panes.values_mut() {
                pane.stale = false;
                pane.relist = false;
                pane.marks_stale = false;
            }
        };
        let invalidated = |files: &Files, key: &str| {
            let p = &files.panes[key];
            p.stale && p.relist && p.marks_stale
        };

        let loc = |dir: &str, checkout: Option<&str>, worktree: bool| host::WorkLocation {
            dir: dir.into(),
            checkout: checkout.map(str::to_owned),
            branch: None,
            commit: None,
            worktree,
            worktree_status: None,
        };

        let mut files = Files::default();
        files.panes.insert("a".into(), make_pane("a", "/repo-a"));
        files.panes.insert("a-sub".into(), make_pane("a-sub", "/repo-a/crates/app"));
        files.panes.insert("b".into(), make_pane("b", "/repo-b"));

        // TurnFinished in repo B leaves repo A panes untouched.
        files.invalidate_for_location(&loc("/repo-b", Some("/repo-b"), false));
        assert!(!invalidated(&files, "a"));
        assert!(!invalidated(&files, "a-sub"));
        assert!(invalidated(&files, "b"));

        // TurnFinished in a worktree inside repo A invalidates repo A's pane only.
        reset(&mut files);
        files.invalidate_for_location(&loc(
            "/repo-a/.hal/worktrees/feat/src",
            Some("/repo-a/.hal/worktrees/feat"),
            true,
        ));
        assert!(invalidated(&files, "a"));
        assert!(!invalidated(&files, "a-sub"));
        assert!(!invalidated(&files, "b"));

        // TurnFinished in a subfolder inside pane a-sub invalidates both a and a-sub.
        reset(&mut files);
        files.invalidate_for_location(&loc("/repo-a/crates/app/src", Some("/repo-a"), false));
        assert!(invalidated(&files, "a"));
        assert!(invalidated(&files, "a-sub"));
        assert!(!invalidated(&files, "b"));

        // Similar prefix folder does not match.
        reset(&mut files);
        files.invalidate_for_location(&loc("/repo-a-extra", Some("/repo-a-extra"), false));
        assert!(!invalidated(&files, "a"));
        assert!(!invalidated(&files, "a-sub"));
        assert!(!invalidated(&files, "b"));
    }
}
