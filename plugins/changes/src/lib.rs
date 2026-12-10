//! What a thread changed: a section of the conversation's drawer (`extend`
//! at [`DRAWER`]) listing the files, with a summary in the header ("5 files
//! +120 −30"), and a diff view (`hal.changes:<thread>`) for the file picked
//! there.
//!
//! git does the work (see [`git`] for what counts as the thread's changes),
//! run as the user, so the plugin needs the "process" capability. A scan
//! runs when a thread is first shown, and again a moment after its
//! transcript changes (a tool ran) or a turn ends; `r` runs one now.
//!
//! Other plugins can show a file's diff: `show-diff <thread> <file>` picks it
//! and shows the thread's diff view (Files' Show diff does).
//!
//! The list can be grouped by folder (`g`, or the tick under it): a heading
//! per folder, its files by name under it. Grouped, it can show a tree instead
//! (`shift-g`, or the "Tree" tick beside): folders in folders, as a file
//! explorer shows them (see [`rows`]). A click, or `←`/`→`, folds and unfolds
//! a folder, and the arrows walk its rows. Keys and the diff view's
//! previous/next follow the order shown, unfolding the file's folders. The
//! choices are saved for every thread; what's folded lasts as long as the
//! plugin runs.
//!
//! The Changes pane ([`pane`], `hal.changes.pane:…`) shows the same out of
//! the conversation: a checkout's changes, the list on one side and the
//! picked file's diff on the other. It's about a checkout rather than a
//! thread: on a branch of its own, everything since it left the main
//! checkout's branch; on that branch, everything not committed yet.
//!
//! Scans and diffs are kept per *subject*: a thread (its id) for the drawer
//! and the diff view, a checkout (its top folder, absolute) for the pane.

use std::collections::{BTreeSet, HashMap, HashSet, hash_map::Entry};

use hal_sdk::{
    interests::{self, Interest, Topic},
    json,
    panes::Panes,
    process::{self, Output, Spawn},
    *,
};

mod git;
mod pane;
mod rows;

use git::{DiffLine, LineKind, Mode, Scan};
use pane::{PaneView, Source};
use rows::{Layout, Row};

const ID: &str = "hal.changes";
/// Where the conversation mounts its drawer's sections.
const DRAWER: &str = "hal.conversation/drawer";
const SECTION: &str = "section";
const SUMMARY: &str = "summary";
const DIFF: &str = "diff";
/// The pane, and the kind of reference it shows (see [`Source`]).
const PANE: &str = "pane";
const PANE_KIND: &str = "hal.changes.pane";
/// The pane's title, and its command's, so ⌘K lists them as one row.
const PANE_TITLE: &str = "Changes";
/// The layout, which can show one reference instead of another in a pane.
const LAYOUTS: &str = "hal.layouts";
/// The section's scrolling box, for `scroll_to_child`.
const ROWS: &str = "rows";
/// Tools whose `file_path` (or `notebook_path`) the thread edited.
const EDITORS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
/// How long after a change a scan waits, so a burst of edits costs one.
const SETTLE_MS: u32 = 1200;
/// Lines of one diff shown at most.
const MAX_DIFF_LINES: usize = 20_000;
/// Off-screen thread subjects kept at most (mounted threads are always kept).
const MAX_OFFSCREEN_SUBJECTS: usize = 16;
/// Parsed diffs kept in memory at most.
const MAX_DIFFS: usize = 16;
/// Where the group-by-folder choice is kept (set when on).
const GROUPED_KEY: &str = "group-by-folder";
/// Where the tree choice is kept (set when on); grouped only.
const TREE_KEY: &str = "tree-view";
/// How far the tree's rows step in per folder (a chevron and its gap).
const INDENT: f32 = 16.;

/// Keys taken while one of the views has the keyboard: (name, title, defaults).
/// Folding only does something in the tree; the last four only in the pane.
const KEYS: [(&str, &str, &[&str]); 15] = [
    ("next", "Changes: Next file", &["down", "j"]),
    ("prev", "Changes: Previous file", &["up", "k"]),
    ("open", "Changes: Show the file's diff", &["enter"]),
    ("next-file", "Changes: Diff of the next file", &["]"]),
    ("prev-file", "Changes: Diff of the previous file", &["["]),
    ("open-file", "Changes: Open the file", &["o"]),
    ("refresh", "Changes: Ask git again", &["r"]),
    ("group", "Changes: Group by folder", &["g"]),
    ("tree", "Changes: Show folders as a tree", &["shift-g"]),
    ("fold", "Changes: Fold the folder, or go to the one it's in", &["left", "h"]),
    ("unfold", "Changes: Unfold the folder, or go into it", &["right", "l"]),
    ("follow", "Changes pane: Follow the workspace you're in", &["f"]),
    ("this-thread", "Changes pane: Show the thread you're in", &["t"]),
    ("next-worktree", "Changes pane: Show the next worktree", &["w"]),
    ("prev-worktree", "Changes pane: Show the previous worktree", &["shift-w"]),
];

#[derive(PartialEq)]
enum Scanned {
    NoGit,
    Failed(String),
    Ready(Scan),
}

/// Inspection state for one tool item in `Subject::seen_tools`.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct SeenTool {
    /// Last seen `ItemKey::rev`.
    rev: u64,
    /// Whether the tool's own `output` was already seen as `Some(_)`.
    completed: bool,
    /// Number of finished (`Done | Failed`) subagent tool steps already seen.
    finished_substeps: usize,
}

/// Completion progress observed on a single tool item.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct ToolProgress {
    /// The tool itself has finished (`tool.output.is_some()`).
    completed: bool,
    /// Number of subagent tool steps in `SubStatus::Done | SubStatus::Failed`.
    finished_substeps: usize,
}

fn tool_progress(item: Option<Item>) -> ToolProgress {
    match item {
        Some(Item::Tool(tool)) => {
            let finished_substeps = tool
                .subagent
                .iter()
                .filter(|step| {
                    matches!(
                        step,
                        SubStep::Tool(sub)
                            if matches!(sub.status, SubStatus::Done | SubStatus::Failed)
                    )
                })
                .count();
            ToolProgress { completed: tool.output.is_some(), finished_substeps }
        }
        _ => ToolProgress::default(),
    }
}

/// A thread's changes, or a checkout's (its key starts with `/`, see
/// [`is_checkout`]).
#[derive(Default)]
struct Subject {
    scan: Option<Scanned>,
    /// Counts the scans set: what a pane's cached rows go by.
    scans: u64,
    /// A scan is running.
    running: bool,
    /// Something changed since the running (or last) scan started.
    dirty: bool,
    /// Monotonic touch counter for evicting old off-screen thread subjects.
    last_seen: u64,
    /// Files a thread's edit tools wrote (absolute), and the items already read.
    edited: BTreeSet<String>,
    read: HashSet<u64>,
    /// Tool items already inspected: item id → last seen revision and completion state.
    seen_tools: HashMap<u64, SeenTool>,
    /// The tree's folders folded (paths from the top).
    collapsed: HashSet<String>,
    /// The tree folder the highlight is on, rather than the picked file.
    cursor: Option<String>,
}

impl Subject {
    /// Update `seen_tools` from `keys`, returning `true` if any tool item newly
    /// completed or gained a newly finished (`Done | Failed`) subagent step.
    fn record_tool_keys(
        &mut self,
        keys: &[ItemKey],
        mut inspect: impl FnMut(u64) -> ToolProgress,
    ) -> bool {
        let mut completed = false;
        for key in keys {
            match self.seen_tools.entry(key.id) {
                Entry::Occupied(mut slot) => {
                    if slot.get().rev == key.rev {
                        continue;
                    }
                    let progress = inspect(key.id);
                    let prev = *slot.get();
                    let newly_completed = progress.completed && !prev.completed;
                    let new_substep = progress.finished_substeps > prev.finished_substeps;
                    *slot.get_mut() = SeenTool {
                        rev: key.rev,
                        completed: prev.completed || progress.completed,
                        finished_substeps: prev.finished_substeps.max(progress.finished_substeps),
                    };
                    if newly_completed || new_substep {
                        completed = true;
                    }
                }
                Entry::Vacant(slot) => {
                    let progress = inspect(key.id);
                    slot.insert(SeenTool {
                        rev: key.rev,
                        completed: progress.completed,
                        finished_substeps: progress.finished_substeps,
                    });
                    if progress.completed || progress.finished_substeps > 0 {
                        completed = true;
                    }
                }
            }
        }
        completed
    }

    /// Snapshot current tool revisions without resetting already-observed
    /// completion or finished sub-step progress.
    fn seed_tool_keys(&mut self, keys: &[ItemKey]) {
        for key in keys {
            self.seen_tools.entry(key.id).or_default().rev = key.rev;
        }
    }
}

/// Whether a view is (or stands in for) the Changes pane. The drawer's
/// section put in a pane on its own (the pane picker lists it as "Changed
/// files") has no thread to show: it becomes the pane, which its launcher
/// logic turns into a real `hal.changes.pane:…` reference.
fn acts_as_pane(view: &ViewInfo) -> bool {
    view.surface == PANE
        || (view.surface == SECTION && prop(view, "thread").is_none_or(|t| t.is_empty()))
}

/// The thread a drawer section, summary or diff view shows.
fn thread_of(view: &ViewInfo) -> Option<String> {
    match view.surface.as_str() {
        DIFF => Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)),
        _ => prop(view, "thread"),
    }
}

/// The local thread referenced by a `hal.changes:<thread>` pane reference.
fn thread_of_reference(reference: &str) -> Option<String> {
    Ref::parse(reference)
        .and_then(|r| r.id_of(ID).map(str::to_owned))
        .filter(|t| !t.is_empty() && !hal_sdk::is_remote(t))
}

/// The local thread a mounted `ViewEntry` shows (section, summary or diff).
fn thread_of_entry(view: &ViewEntry) -> Option<String> {
    if view.plugin != ID {
        return None;
    }
    let thread = match view.surface.as_str() {
        DIFF => return thread_of_reference(&view.reference),
        SECTION | SUMMARY => json::Value::parse(&view.props)
            .and_then(|val| val.get("thread")?.as_str().map(str::to_owned)),
        _ => None,
    };
    thread.filter(|t| !t.is_empty() && !hal_sdk::is_remote(t))
}

/// Whether a subject is a checkout (a pane's), not a thread.
fn is_checkout(subject: &str) -> bool {
    hal_sdk::path::is_absolute(subject)
}

enum DiffState {
    Loading,
    Failed(String),
    Ready { lines: Vec<DiffLine>, rev: u64, cut: bool },
}

/// What a process of ours is for.
enum Job {
    Scan(String),
    Diff(String, String),
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "pre-existing independent plugin flags (timer, waiting, grouped, tree, focus_next)"
)]
struct Changes {
    /// Each pane's file list (by its list id, [`pane::rows_id`]): the rows
    /// as it last drew them, for `render_item`, their keys, and what they
    /// were built from ([`Changes::rows_fingerprint`]): a render with
    /// nothing new (a thread elsewhere streaming) reuses them.
    pane_rows: HashMap<String, (u64, Vec<String>, Vec<El>)>,
    subjects: HashMap<String, Subject>,
    /// Picked file per thread subject (kept across off-screen subject eviction
    /// so Diff pane titles and selections survive past `MAX_OFFSCREEN_SUBJECTS`
    /// and across `hal restart`; cleaned up on `ThreadDeleted`).
    selected_files: HashMap<String, String>,
    /// Local threads currently mounted in a `SECTION`, `SUMMARY` or `DIFF` view.
    mounted_threads: HashSet<String>,
    /// (subject, path) → its diff.
    diffs: HashMap<(String, String), DiffState>,
    /// Touch sequence per cached diff, for evicting the oldest unselected ones.
    diff_seen: HashMap<(String, String), u64>,
    /// A ready diff's rows are keyed by its revision: rev → (subject, path).
    revs: HashMap<u64, (String, String)>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A settle timer is pending.
    timer: bool,
    /// Checkouts in panes the host indexes for us (`search_files`), so it
    /// says `files-changed` for them.
    indexed: HashSet<String>,
    /// Spawning waits for the user to allow running programs.
    waiting: bool,
    keys: keys::ViewKeys,
    /// The view that last handled an event: (view id, surface, subject).
    view: Option<(u64, String, String)>,
    /// What the catalog lists now, (reference, title, detail) each; `None`
    /// before the first publish.
    published: Option<Vec<(String, String, Option<String>)>>,
    /// Default group-by-folder setting (for drawer sections and new panes).
    grouped: bool,
    /// Default tree setting (for drawer sections and new panes); grouped only.
    tree: bool,
    /// Changes panes, keyed by layout slot.
    panes: Panes<PaneView>,
    /// Default shares of a pane's list and diff.
    split: Vec<f32>,
    /// Give the next pane drawn the keyboard (just opened, or switched).
    focus_next: bool,
}

impl Plugin for Changes {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Changes")
            .description(
                "What a thread or branch changed, with diffs: in the conversation's drawer, \
                 or in a pane of its own",
            )
            .panel(SECTION, "Changed files")
            .panel(SUMMARY, "Changed files: summary")
            // Drawn in the conversation's drawer, for its thread; the pane
            // is `PANE`.
            .embedded(SECTION)
            .panel(DIFF, "Diff")
            .viewer(ID, DIFF)
            .panel(PANE, PANE_TITLE)
            .viewer(PANE_KIND, PANE)
            .command("open-pane", PANE_TITLE, Some("alt-cmd-d"))
            .capability("process");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        self.restore_state(previous.as_deref());
        self.grouped = host::kv_get(GROUPED_KEY).is_some();
        self.tree = host::kv_get(TREE_KEY).is_some();
        host::extend(&[Extension {
            point: DRAWER.into(),
            panel: SECTION.into(),
            title: "Changes".into(),
            icon: "pencil".into(),
            summary: SUMMARY.into(),
            order: 10,
        }]);
        // Scans that were running when the plugin reloaded: their answers
        // would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        self.split = vec![0.35, 0.65];
        // The pane's launcher, listed before any pane is open.
        self.publish();
        self.declare(None);
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match (method, args.as_slice()) {
            ("show-diff", [thread, path]) => self.show_diff(thread, path),
            ("show-diff", _) => Err("Usage: show-diff <thread> <file (absolute)>".into()),
            _ => Err(format!("This plugin has no method \"{method}\".")),
        }
    }

    fn save_state(&self) -> Option<String> {
        let mut subjects = std::collections::BTreeMap::new();
        for (t, path) in &self.selected_files {
            subjects.insert(t.clone(), json::Value::String(path.clone()));
        }
        let mut panes = std::collections::BTreeMap::new();
        for (slot, p) in self.panes.iter_slots() {
            let mut fields = std::collections::BTreeMap::new();
            if let Some(folder) = &p.folder {
                fields.insert("folder".into(), json::Value::String(folder.clone()));
            }
            if let Some(selected) = &p.selected {
                fields.insert("selected".into(), json::Value::String(selected.clone()));
            }
            if p.grouped {
                fields.insert("grouped".into(), json::Value::Bool(true));
            }
            if p.tree {
                fields.insert("tree".into(), json::Value::Bool(true));
            }
            if p.split.len() >= 2 {
                fields.insert(
                    "split".into(),
                    json::Value::Array(
                        p.split.iter().map(|&f| json::Value::Number(f64::from(f))).collect(),
                    ),
                );
            }
            if !p.collapsed.is_empty() {
                let mut dirs: Vec<&str> = p.collapsed.iter().map(String::as_str).collect();
                dirs.sort_unstable();
                fields.insert(
                    "collapsed".into(),
                    json::Value::Array(
                        dirs.into_iter().map(|d| json::Value::String(d.to_owned())).collect(),
                    ),
                );
            }
            if !fields.is_empty() {
                panes.insert(slot.to_owned(), json::Value::Object(fields));
            }
        }
        let mut root = std::collections::BTreeMap::new();
        root.insert("subjects".into(), json::Value::Object(subjects));
        root.insert("panes".into(), json::Value::Object(panes));
        Some(json::Value::Object(root).to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.declare(Some(view));
        self.render_view(view)
    }

    fn render_item(&mut self, _view: &ViewInfo, list: &str, key: &str) -> El {
        // A pane's file list: the row as its pane last drew it.
        if let Some((_, _, rows)) = self.pane_rows.get(list) {
            let ix = key.split_once('|').and_then(|(ix, _)| ix.parse::<usize>().ok());
            return ix.and_then(|ix| rows.get(ix)).cloned().unwrap_or_else(div);
        }
        let Some((rev, ix)) = key.split_once('#') else { return div() };
        let (Ok(rev), Ok(ix)) = (rev.parse::<u64>(), ix.parse::<usize>()) else { return div() };
        let Some(id) = self.revs.get(&rev) else { return div() };
        match self.diffs.get(id) {
            Some(DiffState::Ready { lines, .. }) => lines.get(ix).map_or_else(div, diff_row),
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view {
            if acts_as_pane(view) {
                self.panes.learn(view.id);
                let folder = self.panes.get(view.id).and_then(|p| p.folder.clone());
                self.view = Some((view.id, PANE.to_owned(), folder.unwrap_or_default()));
            } else if let Some(subject) = thread_of(view) {
                self.view = Some((view.id, view.surface.clone(), subject));
            }
        }
        match event {
            UiEvent::Timer(_) => {
                self.timer = false;
                self.run_pending();
            }
            UiEvent::Command(command) if command == "open-pane" => self.open_pane(),
            UiEvent::Action(action) => self.action(view.map(|v| v.id), &action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                self.key(view.map(|v| v.id), &input, &key);
            }
            UiEvent::SplitResized((id, sizes)) => {
                self.split.clone_from(&sizes);
                if let Some(key) = id.strip_prefix("split:")
                    && let Some(pane) = self.panes.by_key_mut(key)
                {
                    pane.split = sizes;
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, _)) => self.finished(&id),
            HostEvent::ThreadDeleted(thread) => {
                if self.delete_thread(&thread) {
                    self.publish();
                    self.declare(None);
                }
            }
            HostEvent::ThreadItemsChanged((thread, _)) => {
                if !self.mounted_threads.contains(&thread) {
                    return;
                }
                let keys = host::thread_items_of(&thread, &[ItemKind::Tool], &[]);
                if self.on_thread_items_changed(&thread, keys.as_deref(), |id| {
                    tool_progress(host::thread_item(&thread, id))
                }) {
                    self.settle();
                }
            }
            HostEvent::TurnFinished(thread) => {
                if self.mark_thread_dirty(&thread) {
                    self.settle();
                }
            }
            // Files in a checkout a pane shows changed (outside any thread
            // too), or its repository's state moved: scan it again.
            HostEvent::FilesChanged(folder) => {
                if let Some(state) = self.subjects.get_mut(&folder)
                    && is_checkout(&folder)
                {
                    state.dirty = true;
                    self.settle();
                }
            }
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => {
                let views = hal_sdk::panes::all_views();
                let is_pane = |v: &ViewEntry| {
                    v.plugin == ID
                        && (v.surface == PANE
                            || (v.surface == SECTION
                                && json::Value::parse(&v.props)
                                    .and_then(|val| val.get("thread")?.as_str().map(str::to_owned))
                                    .filter(|t| !t.is_empty())
                                    .is_none()))
                };
                self.panes.sync_views_matching(&views, is_pane);
                let on_screen: HashSet<&str> = views
                    .iter()
                    .filter(|v| is_pane(v) && !v.slot.is_empty())
                    .map(|v| v.slot.as_str())
                    .collect();
                for (slot, pane) in self.panes.iter_slots_mut() {
                    if !on_screen.contains(slot) {
                        pane.menu = false;
                    }
                }
                let live: HashSet<String> =
                    self.panes.live_keys().iter().map(|k| pane::rows_id(k)).collect();
                self.pane_rows.retain(|list, _| live.contains(list));
                let offscreen = host::offscreen();
                let need_settle = self.sync_mounted_threads(&views, &offscreen);
                if need_settle && !self.waiting {
                    self.settle_in(0);
                }
                self.forget_checkouts();
                self.publish();
                // The last pane closed, or mounted threads changed.
                self.declare(None);
            }
            // The user answered whether we may run programs.
            HostEvent::PluginsChanged if self.waiting => {
                self.waiting = false;
                for (subject, state) in &mut self.subjects {
                    if is_checkout(subject) || self.mounted_threads.contains(subject) {
                        state.dirty = true;
                    }
                }
                self.settle();
            }
            HostEvent::KeybindingsChanged => {
                self.keys.invalidate();
                host::request_render();
            }
            _ => {}
        }
    }
}

impl Changes {
    /// Restore drawer selected files per thread and per-slot Changes pane
    /// state, accepting both the structured format and the legacy flat
    /// `{ "<thread>": "<path>" }` object.
    fn restore_state(&mut self, previous: Option<&str>) {
        if let Some(json::Value::Object(map)) = previous.and_then(json::Value::parse) {
            if map.get("subjects").and_then(json::Value::as_object).is_some()
                || map.get("panes").and_then(json::Value::as_object).is_some()
            {
                if let Some(subjects) = map.get("subjects").and_then(json::Value::as_object) {
                    for (thread, path) in subjects {
                        if let Some(path) = path.as_str() {
                            self.selected_files.insert(thread.clone(), path.to_owned());
                        }
                    }
                }
                if let Some(panes) = map.get("panes").and_then(json::Value::as_object) {
                    for (slot, val) in panes {
                        let Some(obj) = val.as_object() else { continue };
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "JSON split ratio (0..1) fits in f32"
                        )]
                        let split: Vec<f32> = obj
                            .get("split")
                            .and_then(json::Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(json::Value::as_f64)
                                    .map(|f| f as f32)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let collapsed: HashSet<String> = obj
                            .get("collapsed")
                            .and_then(json::Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(json::Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let mut pane = PaneView::default();
                        pane.folder =
                            obj.get("folder").and_then(json::Value::as_str).map(str::to_owned);
                        pane.selected =
                            obj.get("selected").and_then(json::Value::as_str).map(str::to_owned);
                        pane.grouped =
                            obj.get("grouped").and_then(json::Value::as_bool).unwrap_or(false);
                        pane.tree = obj.get("tree").and_then(json::Value::as_bool).unwrap_or(false);
                        pane.split = split;
                        pane.collapsed = collapsed;
                        self.panes.insert_slot(slot.clone(), pane);
                    }
                }
            } else {
                for (thread, path) in map {
                    if let Some(path) = path.as_str() {
                        self.selected_files.insert(thread, path.to_owned());
                    }
                }
            }
        }
    }

    fn render_view(&mut self, view: &ViewInfo) -> El {
        if acts_as_pane(view) {
            return self.pane(view);
        }
        let Some(thread) = thread_of(view).filter(|t| !t.is_empty()) else {
            return div();
        };
        // A drawer's views show one thread: they render for it alone, not
        // while another thread streams. `SUMMARY` reads only `self.subjects`
        // and redraws because the host bumps `Change::plugin(hal.changes)`
        // after delivering `ProcessExited`.
        let view_interests = Self::view_interests(view.surface.as_str(), &thread);
        interests::subscribe_view(view.id, &view_interests);
        self.track(&thread);
        match view.surface.as_str() {
            SUMMARY => self.summary(&thread),
            DIFF => self.diff_view(view, &thread),
            _ => self.section(view, &thread),
        }
    }

    fn view_interests(surface: &str, thread: &str) -> Vec<Interest> {
        if surface == SUMMARY {
            return Vec::new();
        }
        vec![
            Interest::all(Topic::Views),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Plugins),
            Interest::threads(Topic::Threads, [thread]),
            Interest::threads(Topic::ThreadItems, [thread]),
        ]
    }

    /// Say what we care about (`subscribe`); cheap when it's the same as
    /// last time. `view`: the one about to be drawn, which may be new.
    fn declare(&self, view: Option<&ViewInfo>) {
        let wanted = self.wanted_interests(view);
        interests::subscribe(&wanted);
    }

    fn wanted_interests(&self, view: Option<&ViewInfo>) -> Vec<Interest> {
        let mut wanted = vec![
            // Panes opened and closed (`ViewsChanged`), and the workspace a pane follows.
            Interest::all(Topic::Views),
            // Rebound keys (`KeybindingsChanged`): the hints and the keys taken.
            Interest::all(Topic::Keybindings),
            // The user letting us run git (`PluginsChanged`, while `waiting`).
            Interest::all(Topic::Plugins),
        ];
        // Files changing in the checkouts panes show (`FilesChanged`).
        if !self.indexed.is_empty() {
            wanted.push(Interest::all(Topic::Files));
        }
        // Only mounted threads subscribe to `Topic::ThreadItems`. `Topic::Threads`
        // covers `TurnFinished` and `ThreadDeleted` for tracked threads (or every
        // thread while a Changes pane is open).
        let mut mounted: Vec<String> = self.mounted_threads.iter().cloned().collect();
        if let Some(t) =
            view.and_then(thread_of).filter(|t| !t.is_empty() && !hal_sdk::is_remote(t))
            && !self.mounted_threads.contains(&t)
        {
            mounted.push(t);
        }
        let pane = view.is_some_and(acts_as_pane);
        if pane || self.panes.has_live_views() || self.subjects.keys().any(|s| is_checkout(s)) {
            wanted.push(Interest::all(Topic::Threads));
        } else {
            let mut threads: Vec<String> =
                self.subjects.keys().filter(|s| !is_checkout(s)).cloned().collect();
            for t in &mounted {
                if !self.subjects.contains_key(t) {
                    threads.push(t.clone());
                }
            }
            if !threads.is_empty() {
                wanted.push(Interest::threads(Topic::Threads, threads));
            }
        }
        if !mounted.is_empty() {
            wanted.push(Interest::threads(Topic::ThreadItems, mounted));
        }
        wanted
    }
}

// ---- Running git ------------------------------------------------------------------

impl Changes {
    /// Follow this thread or checkout: scan it soon if it hasn't been.
    fn track(&mut self, subject: &str) {
        if self.track_subject(subject) && !self.waiting {
            self.settle_in(0);
        }
    }

    /// Record `subject` as active/mounted; returns `true` if a scan should be
    /// scheduled now.
    fn track_subject(&mut self, subject: &str) -> bool {
        // Another computer's thread has no checkout here: nothing to scan.
        // (Its scan would drop it, and the next render track it again.)
        if hal_sdk::is_remote(subject) {
            return false;
        }
        let newly_mounted =
            !is_checkout(subject) && self.mounted_threads.insert(subject.to_owned());
        self.next += 1;
        let seq = self.next;
        let state = self.subjects.entry(subject.to_owned()).or_default();
        state.last_seen = seq;
        if (state.scan.is_none() || newly_mounted) && !state.dirty {
            state.dirty = true;
            return !state.running;
        }
        false
    }

    /// Mark a mounted thread (and any tracked pane checkout it works in) dirty;
    /// returns `true` when a settle timer should be scheduled.
    fn mark_thread_dirty(&mut self, thread: &str) -> bool {
        let mut changed = false;
        if self.mounted_threads.contains(thread)
            && let Some(state) = self.subjects.get_mut(thread)
        {
            state.dirty = true;
            changed = true;
        }
        // A pane showing the checkout it works in.
        if self.subjects.keys().any(|s| is_checkout(s))
            && let Some(top) = checkout_of(thread)
            && let Some(state) = self.subjects.get_mut(&top)
        {
            state.dirty = true;
            changed = true;
        }
        changed
    }

    /// Gate `ThreadItemsChanged` for `thread` on newly completed tool items or
    /// newly finished subagent steps; returns `true` when a settle timer should
    /// be scheduled.
    fn on_thread_items_changed(
        &mut self,
        thread: &str,
        keys: Option<&[ItemKey]>,
        inspect: impl FnMut(u64) -> ToolProgress,
    ) -> bool {
        if !self.mounted_threads.contains(thread) {
            return false;
        }
        let Some(keys) = keys else {
            return false;
        };
        let Some(state) = self.subjects.get_mut(thread) else {
            return false;
        };
        if !state.record_tool_keys(keys, inspect) {
            return false;
        }
        self.mark_thread_dirty(thread)
    }

    /// Snapshot `thread`'s current tool revisions so pre-existing tools do not
    /// trigger a redundant scan on the next prose delta.
    fn seed_tools(&mut self, thread: &str) {
        let Some(keys) = host::thread_items_of(thread, &[ItemKind::Tool], &[]) else {
            return;
        };
        if let Some(state) = self.subjects.get_mut(thread) {
            state.seed_tool_keys(&keys);
        }
    }

    /// Update `mounted_threads` from `views`, lazily mark re-mounted threads
    /// dirty, drop off-screen thread diffs, and evict excess off-screen subjects
    /// (respecting `offscreen_refs` from `host::offscreen()` and preserving
    /// `selected_files`).
    fn sync_mounted_threads(&mut self, views: &[ViewEntry], offscreen_refs: &[String]) -> bool {
        let next: HashSet<String> = views.iter().filter_map(thread_of_entry).collect();
        let kept_offscreen: HashSet<String> =
            offscreen_refs.iter().filter_map(|r| thread_of_reference(r)).collect();
        let mut need_settle = false;
        for thread in &next {
            if !self.mounted_threads.contains(thread) {
                self.next += 1;
                let seq = self.next;
                if let Some(state) = self.subjects.get_mut(thread) {
                    state.last_seen = seq;
                    if state.scan.is_some() && !state.dirty {
                        state.dirty = true;
                        if !state.running {
                            need_settle = true;
                        }
                    }
                }
            }
        }
        self.mounted_threads = next;
        // Drop cached diffs for threads that are no longer mounted.
        let drop_diffs: Vec<(String, String)> = self
            .diffs
            .keys()
            .filter(|(s, _)| !is_checkout(s) && !self.mounted_threads.contains(s))
            .cloned()
            .collect();
        for key in drop_diffs {
            self.remove_diff(&key);
        }
        // Evict oldest off-screen thread subjects past the cap (keeping
        // off-screen `hal.changes:<thread>` references and `selected_files`).
        let mut offscreen: Vec<(u64, String)> = self
            .subjects
            .iter()
            .filter(|(s, _)| {
                !is_checkout(s)
                    && !self.mounted_threads.contains(*s)
                    && !kept_offscreen.contains(*s)
            })
            .map(|(s, st)| (st.last_seen, s.clone()))
            .collect();
        if offscreen.len() > MAX_OFFSCREEN_SUBJECTS {
            offscreen.sort_unstable_by_key(|(seen, _)| *seen);
            let excess = offscreen.len() - MAX_OFFSCREEN_SUBJECTS;
            for (_, subject) in offscreen.into_iter().take(excess) {
                self.remove_subject(&subject);
            }
        }
        need_settle
    }

    /// Clean up all state for a deleted thread, including its persisted
    /// `selected_files` entry. Returns `true` if anything was removed.
    fn delete_thread(&mut self, thread: &str) -> bool {
        let had_subject = self.subjects.contains_key(thread);
        let had_mounted = self.mounted_threads.contains(thread);
        let had_selected = self.selected_files.remove(thread).is_some();
        if had_subject || had_mounted {
            self.remove_subject(thread);
        }
        had_subject || had_mounted || had_selected
    }

    /// Remove `subject` from `subjects`, `mounted_threads`, `diffs`, and `revs`.
    fn remove_subject(&mut self, subject: &str) {
        self.subjects.remove(subject);
        self.mounted_threads.remove(subject);
        let drop_keys: Vec<(String, String)> =
            self.diffs.keys().filter(|(s, _)| s == subject).cloned().collect();
        for key in drop_keys {
            self.remove_diff(&key);
        }
        self.revs.retain(|_, (s, _)| s != subject);
    }

    /// Whether `(subject, path)` is the currently selected file in a mounted
    /// thread or any live Changes pane (local or mounted by another device).
    fn is_active_diff(&self, subject: &str, path: &str) -> bool {
        if is_checkout(subject) {
            let paths = self.paths(subject);
            let files = self.files(subject);
            return self.panes.values().any(|p| {
                if p.folder.as_deref() != Some(subject) {
                    return false;
                }
                if let Some(sel) = p.selected.as_deref()
                    && files.iter().any(|f| f.path == sel)
                {
                    return sel == path;
                }
                let layout = match (p.grouped, p.tree) {
                    (false, _) => Layout::Flat,
                    (true, false) => Layout::Grouped,
                    (true, true) => Layout::Tree,
                };
                rows::order(&paths, layout)
                    .first()
                    .and_then(|&ix| files.get(ix))
                    .is_some_and(|f| f.path == path)
            });
        }
        if !self.mounted_threads.contains(subject) {
            return false;
        }
        self.selected(subject, None)
            .and_then(|ix| self.files(subject).get(ix))
            .is_some_and(|f| f.path == path)
    }

    /// Remove `key` from `diffs`, `diff_seen`, and its `revs` entry if ready.
    fn remove_diff(&mut self, key: &(String, String)) {
        self.diff_seen.remove(key);
        if let Some(DiffState::Ready { rev, .. }) = self.diffs.remove(key) {
            self.revs.remove(&rev);
        }
    }

    /// Insert or replace `key` in `diffs`, removing any replaced `rev` and
    /// pruning excess cached diffs.
    fn set_diff(&mut self, key: (String, String), state: DiffState) {
        self.next += 1;
        self.diff_seen.insert(key.clone(), self.next);
        if let Some(DiffState::Ready { rev: old, .. }) = self.diffs.insert(key, state) {
            self.revs.remove(&old);
        }
        self.prune_diffs();
    }

    /// Evict the oldest unselected cached diffs until `diffs.len() <= MAX_DIFFS`.
    fn prune_diffs(&mut self) {
        while self.diffs.len() > MAX_DIFFS {
            let victim = self
                .diffs
                .keys()
                .filter(|(s, p)| !self.is_active_diff(s, p))
                .min_by_key(|k| self.diff_seen.get(*k).copied().unwrap_or(0))
                .cloned()
                .or_else(|| {
                    self.diffs
                        .keys()
                        .min_by_key(|k| self.diff_seen.get(*k).copied().unwrap_or(0))
                        .cloned()
                });
            let Some(victim) = victim else { break };
            self.remove_diff(&victim);
        }
    }

    /// Store a parsed diff under a fresh revision and register it in `revs`.
    fn finish_diff(&mut self, thread: String, path: String, lines: Vec<DiffLine>, cut: bool) {
        self.next += 1;
        let rev = self.next;
        let key = (thread, path);
        self.revs.insert(rev, key.clone());
        self.set_diff(key, DiffState::Ready { lines, rev, cut });
    }

    fn settle(&mut self) {
        self.settle_in(SETTLE_MS);
    }

    fn settle_in(&mut self, ms: u32) {
        if !self.timer {
            self.timer = true;
            host::set_timer(ms, "settle");
        }
    }

    /// Scan the threads and checkouts that changed, and load the diffs asked for.
    fn run_pending(&mut self) {
        let due: Vec<String> = self
            .subjects
            .iter()
            .filter(|(_, s)| s.dirty && !s.running)
            .map(|(t, _)| t.clone())
            .collect();
        for subject in due {
            self.scan(&subject);
        }
        let diffs: Vec<(String, String)> = self
            .diffs
            .iter()
            .filter(|(_, d)| matches!(d, DiffState::Loading))
            .map(|(k, _)| k.clone())
            .filter(|k| {
                !self.jobs.values().any(|j| matches!(j, Job::Diff(t, p) if (t, p) == (&k.0, &k.1)))
            })
            .collect();
        for (thread, path) in diffs {
            self.load_diff(&thread, &path);
        }
        self.publish();
    }

    fn spawn(&mut self, args: Vec<String>, cwd: &str, job: Job) -> Result<(), String> {
        self.next += 1;
        let id = format!("git-{}", self.next);
        match Spawn::new(args).cwd(cwd).start(&id) {
            Ok(()) => {
                self.jobs.insert(id, job);
                Ok(())
            }
            Err(err) => {
                if matches!(
                    host::capability("process"),
                    CapabilityState::Waiting | CapabilityState::Unasked
                ) {
                    self.waiting = true;
                }
                Err(err)
            }
        }
    }

    /// Ask git about a thread (the files it edited, in the folder it works
    /// in) or a checkout (everything in it).
    fn scan(&mut self, subject: &str) {
        let mut args =
            vec!["sh".to_owned(), "-c".to_owned(), git::SCAN.to_owned(), "sh".to_owned()];
        let cwd = if is_checkout(subject) {
            args.push("--all".to_owned());
            subject.to_owned()
        } else {
            self.read_edits(subject);
            self.seed_tools(subject);
            let Some(location) = host::thread_location(subject) else {
                self.delete_thread(subject);
                return;
            };
            location.dir
        };
        let Some(state) = self.subjects.get_mut(subject) else { return };
        state.dirty = false;
        args.extend(state.edited.iter().cloned());
        match self.spawn(args, &cwd, Job::Scan(subject.to_owned())) {
            Ok(()) => {
                if let Some(state) = self.subjects.get_mut(subject) {
                    state.running = true;
                }
            }
            Err(err) => {
                if let Some(state) = self.subjects.get_mut(subject) {
                    // Waiting for the user: tried again once they answer.
                    if !self.waiting {
                        state.scan = Some(Scanned::Failed(err));
                        state.scans += 1;
                    }
                }
            }
        }
    }

    /// Note the files the thread's edit tools wrote, from the items not read yet.
    fn read_edits(&mut self, thread: &str) {
        let Some(state) = self.subjects.get_mut(thread) else { return };
        // None yet while its history loads: `thread-items-changed` follows.
        let Some(keys) = host::thread_items_of(thread, &[], &EDITORS.map(str::to_owned)) else {
            return;
        };
        for key in keys {
            if !state.read.insert(key.id) {
                continue;
            }
            let Some(Item::Tool(tool)) = host::thread_item(thread, key.id) else { continue };
            // Until it has run, its input may still be streaming in: read it again later.
            if tool.output.is_none() {
                state.read.remove(&key.id);
                continue;
            }
            if !EDITORS.contains(&tool.name.as_str()) {
                continue;
            }
            let input = json::Value::parse(&tool.input);
            let path = input
                .as_ref()
                .and_then(|i| i.get("file_path").or_else(|| i.get("notebook_path")))
                .and_then(json::Value::as_str);
            // On Windows the agent may write `C:\…`: kept with `/`, as git's are.
            if let Some(path) = path.filter(|p| hal_sdk::path::is_absolute(p)) {
                state.edited.insert(hal_sdk::path::normalize(path).into_owned());
            }
        }
    }

    fn load_diff(&mut self, thread: &str, path: &str) {
        let Some(Scanned::Ready(scan)) = self.subjects.get(thread).and_then(|s| s.scan.as_ref())
        else {
            return;
        };
        let new = scan.files.iter().any(|f| f.path == path && f.untracked());
        let args = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            git::DIFF.to_owned(),
            "sh".to_owned(),
            scan.base.clone(),
            path.to_owned(),
            if new { "new" } else { "" }.to_owned(),
            git::DIFF_BYTES.to_string(),
        ];
        let top = scan.top.clone();
        let key = (thread.to_owned(), path.to_owned());
        if let Err(err) = self.spawn(args, &top, Job::Diff(key.0.clone(), key.1.clone()))
            && !self.waiting
        {
            self.set_diff(key, DiffState::Failed(err));
        }
    }

    /// Apply a completed `Job::Scan` output to `subject`.
    /// Returns `(changed, need_delayed_settle, need_immediate_settle)`.
    fn apply_scan_result(&mut self, subject: &str, out: &str) -> (bool, bool, bool) {
        let next = match git::parse_scan(out) {
            Ok(Some(scan)) => Scanned::Ready(scan),
            Ok(None) => Scanned::NoGit,
            Err(err) => Scanned::Failed(err),
        };
        let Some(state) = self.subjects.get_mut(subject) else {
            return (false, false, false);
        };
        state.running = false;
        let again = state.dirty;
        if state.scan.as_ref() == Some(&next) {
            return (false, again, false);
        }
        let prev = state.scan.replace(next);
        state.scans += 1;

        let mut need_immediate = false;
        match state.scan.as_ref() {
            Some(Scanned::Ready(scan)) => {
                let before_files: HashSet<&git::FileChange> = match &prev {
                    Some(Scanned::Ready(b)) => b.files.iter().collect(),
                    _ => HashSet::new(),
                };
                let current_paths: HashSet<&str> =
                    scan.files.iter().map(|f| f.path.as_str()).collect();
                let stale: Vec<String> = scan
                    .files
                    .iter()
                    .filter(|f| !before_files.contains(f))
                    .map(|f| f.path.clone())
                    .collect();
                let removed: Vec<(String, String)> = self
                    .diffs
                    .keys()
                    .filter(|(s, p)| s == subject && !current_paths.contains(p.as_str()))
                    .cloned()
                    .collect();
                for key in removed {
                    self.remove_diff(&key);
                }
                for path in stale {
                    let key = (subject.to_owned(), path);
                    if self.diffs.contains_key(&key) {
                        if self.is_active_diff(&key.0, &key.1) {
                            self.set_diff(key, DiffState::Loading);
                            need_immediate = true;
                        } else {
                            self.remove_diff(&key);
                        }
                    }
                }
            }
            _ => {
                let drop_keys: Vec<(String, String)> =
                    self.diffs.keys().filter(|(s, _)| s == subject).cloned().collect();
                for key in drop_keys {
                    self.remove_diff(&key);
                }
            }
        }
        (true, again, need_immediate)
    }

    /// One of our processes exited: read what it said.
    fn finished(&mut self, id: &str) {
        let Some(job) = self.jobs.remove(id) else { return };
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        match job {
            Job::Scan(thread) => {
                let (changed, again, immediate) = self.apply_scan_result(&thread, &out);
                if again {
                    self.settle();
                }
                if immediate {
                    self.settle_in(0);
                }
                if changed {
                    // A pane's title names its branch.
                    if is_checkout(&thread) {
                        self.publish();
                    }
                    host::request_render();
                }
            }
            // Its subject may have been forgotten meanwhile.
            Job::Diff(thread, _) if !self.subjects.contains_key(&thread) => {}
            Job::Diff(thread, path) => {
                let mut lines = git::parse_diff(&out);
                // Past `DIFF_BYTES` git was cut off; past the host's 4 MB its start is gone.
                // Count the bytes read, not `out`: it leaves out a character `head` split.
                let cut = lines.len() > MAX_DIFF_LINES
                    || output.offset >= git::DIFF_BYTES as u64
                    || output.missed > 0;
                lines.truncate(MAX_DIFF_LINES);
                self.finish_diff(thread, path, lines, cut);
                host::request_render();
            }
        }
    }

    /// Drop the checkouts no pane shows any more (on screen or in a tab
    /// behind another), with their diffs: stepping through worktrees
    /// shouldn't leave each one scanned again whenever a thread there works.
    fn forget_checkouts(&mut self) {
        let shown: HashSet<String> =
            pane::shown_sources().iter().filter_map(|s| s.folder().ok()).collect();
        let drop_checkouts: Vec<String> = self
            .subjects
            .keys()
            .filter(|subject| is_checkout(subject) && !shown.contains(*subject))
            .cloned()
            .collect();
        for subject in drop_checkouts {
            self.remove_subject(&subject);
        }
        self.indexed.retain(|folder| shown.contains(folder));
    }

    /// Ask for a file's diff (loaded on the next timer, if it isn't).
    fn want_diff(&mut self, thread: &str, path: &str) {
        let key = (thread.to_owned(), path.to_owned());
        if let Entry::Vacant(_) = self.diffs.entry(key.clone()) {
            self.set_diff(key, DiffState::Loading);
            self.settle_in(0);
        } else {
            self.next += 1;
            self.diff_seen.insert(key, self.next);
        }
    }

    /// List the pane's launcher in the catalog, and name the open diff
    /// views and panes (their panes' titles).
    fn publish(&mut self) {
        let mut diffs: Vec<(&String, &String)> =
            self.selected_files.iter().filter(|(subject, _)| !is_checkout(subject)).collect();
        diffs.sort();
        let mut shown: Vec<(String, String, Option<String>)> = vec![(
            Source::Launcher.reference(),
            PANE_TITLE.to_owned(),
            Some("The branch of the workspace you're in".to_owned()),
        )];
        shown.extend(diffs.into_iter().map(|(thread, path)| {
            (
                Ref::new(ID, thread.clone()).as_string(),
                format!("Diff · {}", file_name(path)),
                host::thread(thread).and_then(|t| t.title),
            )
        }));
        shown.extend(pane::shown_sources().iter().map(|source| {
            let (title, detail) = self.pane_title(source);
            (source.reference(), title, detail)
        }));
        if self.published.as_ref() == Some(&shown) {
            return;
        }
        let launcher = Source::Launcher.reference();
        let entries: Vec<CatalogEntry> = shown
            .iter()
            .map(|(reference, title, detail)| CatalogEntry {
                reference: reference.clone(),
                title: title.clone(),
                icon: Some(
                    if reference.starts_with(PANE_KIND) { "git-branch" } else { "pencil" }.into(),
                ),
                detail: detail.clone(),
                resolves_in_place: *reference == launcher,
                ..Default::default()
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(shown);
    }
}

/// The top folder of the checkout a thread works in now (a worktree it
/// went into, say).
fn checkout_of(thread: &str) -> Option<String> {
    let location = host::thread_location(thread)?;
    Some(location.checkout.unwrap_or(location.dir))
}

// ---- Picking and keys --------------------------------------------------------------

impl Changes {
    fn files(&self, thread: &str) -> &[git::FileChange] {
        match self.subjects.get(thread).and_then(|s| s.scan.as_ref()) {
            Some(Scanned::Ready(scan)) => &scan.files,
            _ => &[],
        }
    }

    /// How the list is laid out now (for a Changes pane, or for drawer sections).
    /// What pane `pane`'s rows of `subject` are built from: the scan, the
    /// layout, the folded folders, the highlight and the pick.
    fn rows_fingerprint(&self, subject: &str, pane: u64) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (subject, self.subjects.get(subject).map(|s| s.scans), self.layout(Some(pane)))
            .hash(&mut hash);
        if let Some(p) = self.panes.get(pane) {
            let mut folded: Vec<&String> = p.collapsed.iter().collect();
            folded.sort();
            (folded, &p.cursor, &p.selected).hash(&mut hash);
        }
        hash.finish()
    }

    fn layout(&self, pane: Option<u64>) -> Layout {
        let (grouped, tree) = match pane.and_then(|v| self.panes.get(v)) {
            Some(p) => (p.grouped, p.tree),
            None => (self.grouped, self.tree),
        };
        match (grouped, tree) {
            (false, _) => Layout::Flat,
            (true, false) => Layout::Grouped,
            (true, true) => Layout::Tree,
        }
    }

    fn paths(&self, subject: &str) -> Vec<&str> {
        self.files(subject).iter().map(|f| f.path.as_str()).collect()
    }

    /// The list's rows, as shown (folded folders without what's in them).
    fn rows(&self, subject: &str, pane: Option<u64>) -> Vec<Row> {
        let none = HashSet::new();
        let collapsed = match pane.and_then(|v| self.panes.get(v)) {
            Some(p) => &p.collapsed,
            None => self.subjects.get(subject).map_or(&none, |s| &s.collapsed),
        };
        rows::rows(&self.paths(subject), self.layout(pane), collapsed)
    }

    /// The files' indices in the order the list shows them (folded or not).
    fn order(&self, subject: &str, pane: Option<u64>) -> Vec<usize> {
        rows::order(&self.paths(subject), self.layout(pane))
    }

    /// The picked file, if it's still among the changes, else the first shown.
    fn selected(&self, subject: &str, pane: Option<u64>) -> Option<usize> {
        let files = self.files(subject);
        let picked = match pane.and_then(|v| self.panes.get(v)) {
            Some(p) => p.selected.as_ref(),
            None => self.selected_files.get(subject),
        };
        picked
            .and_then(|p| files.iter().position(|f| &f.path == p))
            .or_else(|| self.order(subject, pane).first().copied())
    }

    /// The row of `rows` the highlight is on: the tree folder it was moved
    /// to, else the picked file's, else (folded away) the folder it's in.
    fn at(&self, subject: &str, pane: Option<u64>, rows: &[Row]) -> Option<usize> {
        let cursor = match pane.and_then(|v| self.panes.get(v)) {
            Some(p) => p.cursor.as_deref(),
            None => self.subjects.get(subject).and_then(|s| s.cursor.as_deref()),
        };
        if let Some(folder) = cursor.filter(|_| self.layout(pane) == Layout::Tree)
            && let Some(at) = rows.iter().position(|r| r.folder() == Some(folder))
        {
            return Some(at);
        }
        let ix = self.selected(subject, pane)?;
        rows.iter().position(|r| matches!(r, Row::File { ix: i, .. } if *i == ix)).or_else(|| {
            let path = &self.files(subject)[ix].path;
            rows.iter().rposition(|r| r.folder().is_some_and(|f| rows::holds(f, path)))
        })
    }

    /// The file `step` places from the picked one in the list's order.
    fn neighbour(&self, subject: &str, pane: Option<u64>, step: isize) -> Option<usize> {
        let here = self.selected(subject, pane)?;
        let order = self.order(subject, pane);
        let at = order.iter().position(|&ix| ix == here)?;
        let next = at.checked_add_signed(step).filter(|at| *at < order.len())?;
        Some(order[next])
    }

    /// Scroll the list of the view in use to `row` of its files (the
    /// section's has a summary line above them; each pane has a list of its own).
    fn reveal(&self, row: usize) {
        let row = u32::try_from(row).unwrap_or(u32::MAX);
        match &self.view {
            Some((view, surface, _)) if surface == PANE => {
                host::scroll_to_child(&pane::rows_id(&self.panes.key(*view)), row);
            }
            _ => host::scroll_to_child(ROWS, row.saturating_add(1)),
        }
    }

    /// Scroll the view in use to its highlighted row.
    fn reveal_highlight(&self) {
        if let Some((view, surface, subject)) = &self.view {
            let pane = (surface == PANE).then_some(*view);
            if let Some(row) = self.at(subject, pane, &self.rows(subject, pane)) {
                self.reveal(row);
            }
        }
    }

    fn set_grouped(&mut self, pane: Option<u64>, on: bool) {
        if let Some(view) = pane
            && let Some(p) = self.panes.get_mut(view)
        {
            p.grouped = on;
        }
        self.grouped = on;
        host::kv_set(GROUPED_KEY, on.then_some("on"));
        self.reveal_highlight();
        host::request_render();
    }

    /// Show the tree (grouping too, if it's off), or headings again.
    fn set_tree(&mut self, pane: Option<u64>, on: bool) {
        if let Some(view) = pane
            && let Some(p) = self.panes.get_mut(view)
        {
            p.tree = on;
            if on {
                p.grouped = true;
            }
        }
        self.tree = on;
        host::kv_set(TREE_KEY, on.then_some("on"));
        if on && !self.grouped {
            self.grouped = true;
            host::kv_set(GROUPED_KEY, Some("on"));
        }
        self.reveal_highlight();
        host::request_render();
    }

    /// Fold or unfold (`open`; `None` toggles) a tree folder of `subject`,
    /// and put the highlight on it.
    fn fold(&mut self, subject: &str, pane: Option<u64>, folder: &str, open: Option<bool>) {
        if let Some(view) = pane {
            let Some(p) = self.panes.get_mut(view) else { return };
            let was_collapsed = p.collapsed.remove(folder);
            if !open.unwrap_or(was_collapsed) {
                p.collapsed.insert(folder.to_owned());
            }
            p.cursor = Some(folder.to_owned());
        } else {
            let Some(state) = self.subjects.get_mut(subject) else { return };
            let was_collapsed = state.collapsed.remove(folder);
            if !open.unwrap_or(was_collapsed) {
                state.collapsed.insert(folder.to_owned());
            }
            state.cursor = Some(folder.to_owned());
        }
        self.reveal_highlight();
        host::request_render();
    }

    /// Enter on a tree folder folds or unfolds it; `false` when the
    /// highlight isn't on one.
    fn toggle_highlighted(&mut self, subject: &str, pane: Option<u64>) -> bool {
        let rows = self.rows(subject, pane);
        let Some(folder) = self.at(subject, pane, &rows).and_then(|at| rows[at].folder()) else {
            return false;
        };
        self.fold(subject, pane, folder, None);
        true
    }

    /// Move the highlight `step` rows (headings don't count; tree folders
    /// do). A file it lands on is picked, its diff loaded if `load`.
    fn walk(&mut self, subject: &str, pane: Option<u64>, step: isize, load: bool) {
        let rows = self.rows(subject, pane);
        let mut next = match self.at(subject, pane, &rows) {
            Some(at) => at.checked_add_signed(step),
            None => Some(0),
        };
        while let Some(n) = next
            && let Some(Row::Heading { .. }) = rows.get(n)
        {
            next = n.checked_add_signed(step.signum());
        }
        let Some(n) = next.filter(|n| *n < rows.len()) else { return };
        self.highlight(subject, pane, &rows[n], load);
        self.reveal(n);
    }

    /// Put the highlight on `row`: pick a file (loading its diff if `load`),
    /// or move to a tree folder.
    fn highlight(&mut self, subject: &str, pane: Option<u64>, row: &Row, load: bool) {
        match row {
            Row::File { ix, .. } if load => {
                self.select(subject, pane, *ix);
                self.publish();
            }
            Row::File { ix, .. } => {
                let path = self.files(subject)[*ix].path.clone();
                if let Some(view) = pane {
                    if let Some(p) = self.panes.get_mut(view) {
                        p.selected = Some(path);
                        p.cursor = None;
                    }
                } else if let Some(state) = self.subjects.get_mut(subject) {
                    self.selected_files.insert(subject.to_owned(), path);
                    state.cursor = None;
                }
            }
            Row::Folder(folder) => {
                if let Some(view) = pane {
                    if let Some(p) = self.panes.get_mut(view) {
                        p.cursor = Some(folder.path.clone());
                    }
                } else if let Some(state) = self.subjects.get_mut(subject) {
                    state.cursor = Some(folder.path.clone());
                }
            }
            Row::Heading { .. } => {}
        }
    }

    /// `←` (`open` false) and `→` in the tree: fold the folder, or go to the
    /// one it's in; unfold it, or go to what's first in it.
    fn fold_key(&mut self, subject: &str, pane: Option<u64>, open: bool, load: bool) {
        if self.layout(pane) != Layout::Tree {
            return;
        }
        let rows = self.rows(subject, pane);
        let Some(at) = self.at(subject, pane, &rows) else { return };
        match (&rows[at], open) {
            (Row::Folder(folder), _) if folder.open != open => {
                self.fold(subject, pane, &folder.path, Some(open));
            }
            (Row::Folder(_), true) => self.walk(subject, pane, 1, load),
            (row, false) => {
                let depth = row.depth();
                let parent =
                    rows[..at].iter().rposition(|r| r.folder().is_some() && r.depth() + 1 == depth);
                if let Some(parent) = parent {
                    self.highlight(subject, pane, &rows[parent], load);
                    self.reveal(parent);
                }
            }
            _ => {}
        }
    }

    /// Pick a file, and load its diff now if it isn't (a click or a key,
    /// not `render`), unfolding the tree's folders it's in.
    fn select(&mut self, subject: &str, pane: Option<u64>, ix: usize) {
        let Some(path) = self.files(subject).get(ix).map(|f| f.path.clone()) else { return };
        if let Some(view) = pane {
            if let Some(p) = self.panes.get_mut(view) {
                p.selected = Some(path.clone());
                p.cursor = None;
                p.collapsed.retain(|folder| !rows::holds(folder, &path));
            }
        } else if let Some(state) = self.subjects.get_mut(subject) {
            self.selected_files.insert(subject.to_owned(), path.clone());
            state.cursor = None;
            state.collapsed.retain(|folder| !rows::holds(folder, &path));
        }
        let key = (subject.to_owned(), path.clone());
        let loading =
            self.jobs.values().any(|j| matches!(j, Job::Diff(t, p) if (t, p) == (&key.0, &key.1)));
        if loading {
            return;
        }
        if matches!(self.diffs.get(&key), Some(DiffState::Ready { .. })) {
            self.next += 1;
            self.diff_seen.insert(key, self.next);
        } else {
            self.set_diff(key, DiffState::Loading);
            self.load_diff(subject, &path);
        }
    }

    /// Show the picked file's diff: in the thread's diff view, opened beside
    /// if it isn't on screen.
    fn open(&mut self, thread: &str) {
        let Some(ix) = self.selected(thread, None) else { return };
        self.select(thread, None, ix);
        self.show_view(thread);
    }

    /// Show the picked file's diff from the conversation drawer: as a tab in
    /// the thread's own pane.
    fn open_from_drawer(&mut self, view: Option<u64>, thread: &str) {
        let Some(ix) = self.selected(thread, None) else { return };
        self.select(thread, None, ix);
        let reference = Ref::new(ID, thread.to_owned()).as_string();
        workspace::open_in_thread_tab(view, thread, &reference);
        self.publish();
    }

    fn show_view(&mut self, thread: &str) {
        let reference = Ref::new(ID, thread.to_owned()).as_string();
        if !shown(&reference) {
            host::open(&reference, Placement::Beside);
        }
        self.publish();
    }

    /// `show-diff <thread> <file>`: pick `path` (absolute) among the thread's
    /// changes and show its diff. Before the first scan is in, the pick waits
    /// for it: the diff view shows the picked file once it's listed.
    fn show_diff(&mut self, thread: &str, path: &str) -> Result<String, String> {
        let location =
            host::thread_location(thread).ok_or_else(|| format!("No thread {thread}."))?;
        let top = location.checkout.unwrap_or(location.dir);
        let rel = relative_to(&top, path)
            .ok_or_else(|| format!("{path} isn't in the thread's checkout ({top})."))?;
        self.track(thread);
        self.declare(None);
        let scanned = matches!(
            self.subjects.get(thread).and_then(|s| s.scan.as_ref()),
            Some(Scanned::Ready(_))
        );
        match self.files(thread).iter().position(|f| f.path == rel) {
            Some(ix) => self.select(thread, None, ix),
            None if scanned => return Err(format!("{rel} has no changes in this thread.")),
            None => {
                if self.subjects.contains_key(thread) {
                    self.selected_files.insert(thread.to_owned(), rel.to_owned());
                }
            }
        }
        self.show_view(thread);
        Ok(format!("Showing the diff of {rel}."))
    }

    /// A click (or a key, as one) in view `view`.
    fn action(&mut self, view: Option<u64>, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        let is_pane = view.is_some()
            && self.view.as_ref().is_some_and(|(v, s, _)| Some(*v) == view && s == PANE);
        let pane = is_pane.then_some(view).flatten();
        if let Some(view) = pane
            && self.pane_action(view, name, arg)
        {
            return;
        }
        match name {
            "focus" => {
                if let Ok(view) = arg.parse() {
                    host::focus_view_itself(view);
                }
            }
            "refresh" => {
                if let Some(state) = self.subjects.get_mut(arg) {
                    state.dirty = true;
                    let keys: Vec<(String, String)> =
                        self.diffs.keys().filter(|(s, _)| s == arg).cloned().collect();
                    for key in keys {
                        if self.is_active_diff(&key.0, &key.1) {
                            self.set_diff(key, DiffState::Loading);
                        } else {
                            self.remove_diff(&key);
                        }
                    }
                    self.settle_in(0);
                }
            }
            // "file:<thread>|<index>"
            "file" => {
                if let Some((thread, ix)) = arg.rsplit_once('|')
                    && let Ok(ix) = ix.parse()
                {
                    self.select(thread, None, ix);
                    self.open_from_drawer(view, thread);
                }
            }
            // "step:<subject>|<±1>": the diff's previous/next file.
            "step" => {
                if let Some((subject, step)) = arg.rsplit_once('|')
                    && let Ok(step) = step.parse::<isize>()
                {
                    self.step(subject, pane, step);
                }
            }
            "open-file" => {
                host::open(&Ref::file(arg.to_owned()).as_string(), Placement::Beside);
            }
            "open-pane" => {
                workspace::open_in_thread_tab(
                    view,
                    arg,
                    &Source::Thread(arg.to_owned()).reference(),
                );
            }
            "group" => {
                let on = match pane.and_then(|v| self.panes.get(v)) {
                    Some(p) => !p.grouped,
                    None => !self.grouped,
                };
                self.set_grouped(pane, on);
            }
            "tree" => {
                let on = match pane.and_then(|v| self.panes.get(v)) {
                    Some(p) => !p.tree,
                    None => !self.tree,
                };
                self.set_tree(pane, on);
            }
            // "fold:<subject>\n<folder>": a click on a tree folder.
            "fold" => {
                if let Some((subject, folder)) = arg.split_once('\n') {
                    self.fold(subject, pane, folder, None);
                }
            }
            _ => {}
        }
    }

    /// The diff of the file `step` places from the picked one (folders
    /// it's in unfold).
    fn step(&mut self, subject: &str, pane: Option<u64>, step: isize) {
        if let Some(next) = self.neighbour(subject, pane, step) {
            self.select(subject, pane, next);
            self.reveal_highlight();
            self.publish();
        }
    }

    /// Open the picked file (not one that was deleted).
    fn open_file(&self, subject: &str, pane: Option<u64>) {
        if let Some(path) = self.picked_file_path(subject, pane) {
            host::open(&Ref::file(path).as_string(), Placement::Beside);
        }
    }

    /// Open the picked file as a tab in the thread's pane (from the drawer).
    fn open_file_in_tab(&self, view: Option<u64>, thread: &str) {
        if let Some(path) = self.picked_file_path(thread, None) {
            workspace::open_in_thread_tab(view, thread, &Ref::file(path).as_string());
        }
    }

    fn picked_file_path(&self, subject: &str, pane: Option<u64>) -> Option<String> {
        let Scanned::Ready(scan) = self.subjects.get(subject).and_then(|s| s.scan.as_ref())? else {
            return None;
        };
        let file = self.selected(subject, pane).map(|ix| &scan.files[ix])?;
        (file.status != 'D').then(|| format!("{}/{}", scan.top, file.path))
    }

    /// "←→ fold", for the hint lines while the list is a tree.
    fn fold_hint(&self, pane: Option<u64>) -> Option<(String, &'static str)> {
        (self.layout(pane) == Layout::Tree)
            .then(|| (format!("{}{}", keys::label("fold"), keys::label("unfold")), "fold"))
    }

    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }

    /// A key pressed in view `view` while it had the keyboard itself.
    fn key(&mut self, view: Option<u64>, input: &InputState, key: &str) {
        let Some(name) = self.keys.resolve(&KEYS, input, key) else {
            return;
        };
        let Some((_, surface, subject)) = self.view.clone() else { return };
        if surface == PANE {
            if let Some(view) = view {
                self.pane_key(view, name, &subject);
            }
            return;
        }
        match (name, surface.as_str()) {
            ("refresh", _) => self.action(None, &format!("refresh:{subject}")),
            ("next-file", _) | ("next", DIFF) => self.step(&subject, None, 1),
            ("prev-file", _) | ("prev", DIFF) => self.step(&subject, None, -1),
            ("next", _) => self.walk(&subject, None, 1, false),
            ("prev", _) => self.walk(&subject, None, -1, false),
            ("open", SECTION) => {
                if !self.toggle_highlighted(&subject, None) {
                    self.open_from_drawer(view, &subject);
                }
            }
            ("open", _) => self.open(&subject),
            ("open-file", SECTION) => self.open_file_in_tab(view, &subject),
            ("open-file", _) => self.open_file(&subject, None),
            ("group", _) => self.set_grouped(None, !self.grouped),
            ("tree", _) => self.set_tree(None, !self.tree),
            ("fold", SECTION) => self.fold_key(&subject, None, false, false),
            ("unfold", SECTION) => self.fold_key(&subject, None, true, false),
            _ => {}
        }
    }
}

// ---- Views ---------------------------------------------------------------------------

impl Changes {
    /// For the conversation's header: how many files, and lines in and out.
    fn summary(&self, thread: &str) -> El {
        let Some(Scanned::Ready(scan)) = self.subjects.get(thread).and_then(|s| s.scan.as_ref())
        else {
            return div();
        };
        if scan.files.is_empty() {
            return div();
        }
        let n = scan.files.len();
        div().h_full().flex_row().items_center().child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .py(2.)
                .rounded_full()
                .bg("surface-hover")
                .text_xs()
                .text_color("text-muted")
                .nowrap()
                .tooltip(what_it_is(scan))
                .child(format!("{n} file{}", if n == 1 { "" } else { "s" }))
                .child(text(format!("+{}", scan.added())).text_color("success"))
                .child(text(format!("−{}", scan.removed())).text_color("danger")),
        )
    }

    /// The changed files' rows in the order shown, under folder headings
    /// or in a tree when grouped; a click on file `ix` does `click(ix)`.
    fn file_rows(
        &self,
        subject: &str,
        pane: Option<u64>,
        scan: &Scan,
        click: impl Fn(usize) -> String,
    ) -> Vec<El> {
        self.keyed_file_rows(subject, pane, scan, click).into_iter().map(|(_, row)| row).collect()
    }

    /// [`Self::file_rows`], each with a key that changes whenever what the
    /// row draws does (its place, what it shows, whether it's highlighted):
    /// a virtual list's rows are kept by key.
    fn keyed_file_rows(
        &self,
        subject: &str,
        pane: Option<u64>,
        scan: &Scan,
        click: impl Fn(usize) -> String,
    ) -> Vec<(String, El)> {
        use std::hash::{Hash as _, Hasher as _};
        let layout = self.layout(pane);
        let rows = self.rows(subject, pane);
        let at = self.at(subject, pane, &rows);
        let rows = rows.into_iter().enumerate().map(|(i, row)| {
            let on = Some(i) == at;
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (subject, &scan.top, layout, &row, on).hash(&mut hash);
            if let Row::File { ix, .. } = &row {
                (&scan.files[*ix], click(*ix)).hash(&mut hash);
            }
            let key = format!("{i}|{:x}", hash.finish());
            let el = match row {
                Row::Heading { dir, files } => {
                    folder_row(if dir.is_empty() { file_name(&scan.top) } else { &dir }, files)
                }
                Row::Folder(folder) => {
                    let click = action("fold", format!("{subject}\n{}", folder.path));
                    tree_folder_row(click, &folder, on)
                }
                Row::File { ix, depth } => {
                    let indent = match layout {
                        Layout::Flat => None,
                        Layout::Grouped => Some(12.),
                        Layout::Tree => Some(indent(depth + 1)),
                    };
                    file_row(click(ix), &scan.files[ix], on, indent)
                }
            };
            (key, el)
        });
        rows.collect()
    }

    fn section(&mut self, view: &ViewInfo, thread: &str) -> El {
        self.sync_keys();
        let state = self.subjects.get(thread);
        let running = state.is_some_and(|s| s.running);
        // The scrolling box's rows, each its own child for `scroll_to_child`.
        let rows: Vec<El> = match state.and_then(|s| s.scan.as_ref()) {
            _ if self.waiting => vec![message(
                "Waiting for you to let Changes run git.",
                Some("The app asked; it reads the diff and changes nothing."),
            )],
            None => vec![
                div()
                    .p(16.)
                    .flex_row()
                    .gap(8.)
                    .items_center()
                    .child(spinner())
                    .child(text("Asking git…").text_sm().text_color("text-muted")),
            ],
            Some(Scanned::NoGit) => vec![message(
                "Not in a git checkout.",
                Some("Changes follows what git sees in the thread's folder."),
            )],
            Some(Scanned::Failed(err)) => vec![message("git didn't answer.", Some(err))],
            Some(Scanned::Ready(scan)) if scan.files.is_empty() => {
                vec![message("No changes yet.", Some(no_changes_hint(scan.mode)))]
            }
            Some(Scanned::Ready(scan)) => {
                let mut rows = vec![
                    div()
                        .px(14.)
                        .pt(10.)
                        .pb(4.)
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .text_xs()
                        .child(text(format!("{} files", scan.files.len())).text_color("text-muted"))
                        .child(text(format!("+{}", scan.added())).text_color("success"))
                        .child(text(format!("−{}", scan.removed())).text_color("danger"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color("text-faint")
                                .child(what_it_is(scan)),
                        ),
                ];
                rows.extend(
                    self.file_rows(thread, None, scan, |ix| {
                        action("file", format!("{thread}|{ix}"))
                    }),
                );
                rows
            }
        };
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(div().id(ROWS).flex_1().min_h_0().scroll_y().flex_col().pb(6.).children(rows))
            .child(self.section_footer(view.id, thread, running))
    }

    /// The section's keys, a spinner while git runs, and its ticks and buttons.
    fn section_footer(&self, view: u64, thread: &str, running: bool) -> El {
        let focused = host::focused_view() == Some(view);
        let hints = keys::hint_text(focused, "  ·  ", || {
            let mut hints: Vec<(String, &'static str)> = self.fold_hint(None).into_iter().collect();
            hints.extend([
                (format!("{}{}", keys::label("prev"), keys::label("next")), "select"),
                (keys::label("open"), "diff"),
                (keys::label("refresh"), "refresh"),
            ]);
            hints
        });
        let group_tip = format!("Group by folder ({})", keys::label("group"));
        let tree_tip = format!("Show folders as a tree ({})", keys::label("tree"));
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .py(4.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .child(div().flex_1().min_w_0().truncate().child(hints))
            .when(running, |d| d.child(spinner()))
            .child(tick("Folders", self.grouped).tooltip(group_tip).on_click(action("group", "")))
            .when(self.grouped, |d| {
                d.child(tick("Tree", self.tree).tooltip(tree_tip).on_click(action("tree", "")))
            })
            .child(
                icon_button("refresh").tooltip("Ask git again").on_click(action("refresh", thread)),
            )
            .child(
                icon_button("panel-right")
                    .tooltip("Show the branch's changes in a pane")
                    .on_click(action("open-pane", thread)),
            )
    }

    fn diff_view(&mut self, view: &ViewInfo, thread: &str) -> El {
        self.sync_keys();
        let Some(diff) = self.diff_panel(thread, None, format!("diff:{thread}")) else {
            return message(
                "Nothing to show.",
                Some("Pick a file in the conversation's drawer, under Changes."),
            );
        };
        diff.on_click(action("focus", view.id))
    }

    /// The picked file's diff, with a header naming it: in the diff view, or
    /// beside a pane's list. `list_id` names the diff's list (one per view).
    /// `None` when there's no file to show.
    fn diff_panel(&mut self, subject: &str, pane: Option<u64>, list_id: String) -> Option<El> {
        let ix = self.selected(subject, pane)?;
        let files = self.files(subject);
        let file = files[ix].clone();
        let count = files.len();
        let at = self.order(subject, pane).iter().position(|&i| i == ix).unwrap_or(ix);
        let top = match self.subjects.get(subject).and_then(|s| s.scan.as_ref()) {
            Some(Scanned::Ready(scan)) => scan.top.clone(),
            _ => String::new(),
        };
        self.want_diff(subject, &file.path);
        let (dir, name) = split_path(&file.path);
        let header = div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .py(6.)
            .border_b(1.)
            .border_color("border")
            .child(status_mark(file.status))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_row()
                    .items_baseline()
                    .gap(6.)
                    // The name gives way before the counts and buttons beside it.
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .medium()
                            .text_color("text")
                            .child(name.to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            // The folder goes before the name does.
                            .shrink(100.)
                            .truncate()
                            .text_xs()
                            .text_color("text-faint")
                            .child(dir.to_owned()),
                    ),
            )
            .child(counts(&file).flex_none())
            .child(
                text(format!("{} of {count}", at + 1))
                    .flex_none()
                    .text_xs()
                    .text_color("text-faint"),
            )
            .child(
                arrow_button("↑", "Previous file ([)")
                    .on_click(action("step", format!("{subject}|-1"))),
            )
            .child(
                arrow_button("↓", "Next file (])").on_click(action("step", format!("{subject}|1"))),
            )
            .when(file.status != 'D' && !top.is_empty(), |d| {
                d.child(
                    icon_button("file")
                        .tooltip("Open the file")
                        .on_click(action("open-file", format!("{top}/{}", file.path))),
                )
            });
        let body = match self.diffs.get(&(subject.to_owned(), file.path.clone())) {
            Some(DiffState::Ready { lines, rev, cut }) if !lines.is_empty() => {
                let keys: Vec<String> = (0..lines.len()).map(|i| format!("{rev}#{i}")).collect();
                div()
                    .size_full()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(list(list_id, keys, false)))
                    .when(*cut, |d| {
                        d.child(message("The diff is too big: only its start is shown.", None))
                    })
            }
            Some(DiffState::Ready { cut: true, .. }) => {
                message("The diff is too big to show.", None)
            }
            Some(DiffState::Ready { .. }) => {
                message("No differences.", Some("The file is as it was."))
            }
            Some(DiffState::Failed(err)) => message("git didn't answer.", Some(err)),
            _ => div().p(16.).child(spinner()),
        };
        Some(div().size_full().flex_col().child(header).child(div().flex_1().min_h_0().child(body)))
    }
}

/// "since the branch left main", or what's not committed yet.
fn what_it_is(scan: &Scan) -> String {
    match scan.mode {
        Mode::Branch => format!("since the branch left {}", scan.base_name),
        Mode::Edited => "this thread's edits, not committed yet".to_owned(),
        Mode::Working => "not committed yet".to_owned(),
    }
}

/// What shows up once there are changes.
fn no_changes_hint(mode: Mode) -> &'static str {
    match mode {
        Mode::Branch => "Files this branch changes show up here.",
        Mode::Edited => "Files this thread edits show up here, until they're committed.",
        Mode::Working => "Files changed and not committed yet show up here.",
    }
}

/// A folder's heading in the grouped list.
/// `path` from `top` (both absolute), if it's inside it.
fn relative_to<'a>(top: &str, path: &'a str) -> Option<&'a str> {
    hal_sdk::path::strip_dir(path, top).filter(|rel| !rel.is_empty())
}

fn folder_row(dir: &str, files: usize) -> El {
    div()
        .mx(6.)
        .mt(4.)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(3.)
        .text_xs()
        .text_color("text-muted")
        .tooltip(dir.to_owned())
        .child(icon("folder").size(12.).text_color("text-faint"))
        .child(div().flex_1().min_w_0().truncate().child(dir.to_owned()))
        .child(text(files.to_string()).text_color("text-faint"))
}

/// A folder's row in the tree, which does `click` (folds or unfolds it).
fn tree_folder_row(click: String, folder: &rows::Folder, highlighted: bool) -> El {
    let open = folder.open;
    div()
        .mx(6.)
        .ml(6. + indent(folder.depth))
        .flex_row()
        .items_center()
        .gap(4.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .text_color("text-muted")
        .when(highlighted, |d| d.bg("surface-hover").text_color("text"))
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip(folder.path.clone())
        .on_click(click)
        .child(
            icon(if open { "chevron-down" } else { "chevron-right" })
                .size(12.)
                .text_color("text-faint"),
        )
        .child(icon(if open { "folder-open" } else { "folder" }).size(13.).text_color("text-faint"))
        .child(div().flex_1().min_w_0().ml(2.).truncate().child(folder.label.clone()))
        .child(text(folder.files.to_string()).text_xs().text_color("text-faint"))
}

/// How far a tree row `depth` folders in steps in.
fn indent(depth: usize) -> f32 {
    INDENT * f32::from(u16::try_from(depth).unwrap_or(u16::MAX))
}

/// A file's row, which does `click`. `indent` (grouped) leaves its folder to
/// the heading or tree folder above, and steps it in that far.
fn file_row(click: String, file: &git::FileChange, selected: bool, indent: Option<f32>) -> El {
    let (dir, name) = split_path(&file.path);
    let dir = if indent.is_some() { "" } else { dir };
    div()
        .mx(6.)
        .when_some(indent, |d, indent| d.ml(6. + indent))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .when(selected, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .tooltip(file.path.clone())
        .on_click(click)
        .child(status_mark(file.status))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_baseline()
                .gap(6.)
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(if file.status == 'D' { "text-faint" } else { "text" })
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color("text-faint")
                        .child(dir.to_owned()),
                ),
        )
        .child(counts(file).flex_none())
}

fn status_mark(status: char) -> El {
    let (label, color, tip) = match status {
        'A' => ("A", "success", "Added"),
        'N' => ("N", "success", "New, not in git yet"),
        'D' => ("D", "danger", "Deleted"),
        'T' => ("T", "warning", "Changed type"),
        _ => ("M", "accent", "Modified"),
    };
    div().flex_none().w(12.).text_xs().semibold().mono().text_color(color).tooltip(tip).child(label)
}

fn counts(file: &git::FileChange) -> El {
    let row = div().flex_none().flex_row().gap(6.).text_xs().mono();
    match (file.added, file.removed) {
        (Some(a), Some(r)) => row
            .when(a > 0, |d| d.child(text(format!("+{a}")).text_color("success")))
            .when(r > 0, |d| d.child(text(format!("−{r}")).text_color("danger"))),
        _ => row.child(text("binary").text_color("text-faint")),
    }
}

fn diff_row(line: &DiffLine) -> El {
    let number = |n: Option<u32>| {
        div()
            .flex_none()
            .w(44.)
            .pr(8.)
            .flex_row()
            .justify_end()
            .text_color("text-faint")
            .child(n.map(|n| n.to_string()).unwrap_or_default())
    };
    let (bg, sign, color) = match line.kind {
        LineKind::Added => (Some("diff-add-bg"), "+", "text"),
        LineKind::Removed => (Some("diff-del-bg"), "−", "text"),
        LineKind::Context => (None, " ", "text-muted"),
        LineKind::Hunk => (Some("surface"), "", "text-faint"),
        LineKind::Note => (None, "", "text-faint"),
    };
    let row =
        div().w_full().flex_row().items_start().text_xs().mono().when_some(bg, |d, bg| d.bg(bg));
    match line.kind {
        LineKind::Hunk | LineKind::Note => row
            .py(2.)
            .child(div().px(12.).min_w_0().truncate().text_color(color).child(line.text.clone())),
        _ => {
            row.child(number(line.old))
                .child(number(line.new))
                .child(div().flex_none().w(14.).text_color("text-faint").child(sign))
                .child(
                    div().flex_1().min_w_0().pr(12.).text_color(color).child(
                        if line.text.is_empty() { " ".to_owned() } else { line.text.clone() },
                    ),
                )
        }
    }
}

/// A checkbox and its label, for a choice that's on or off.
fn tick(label: &str, on: bool) -> El {
    let mark = div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .size(12.)
        .rounded(3.)
        .border(1.)
        .border_color(if on { "accent" } else { "border-strong" })
        .when(on, |d| d.bg("accent").child(icon("check").size(10.).text_color("app-bg")));
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(5.)
        .px(4.)
        .py(2.)
        .rounded(4.)
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .child(mark)
        .child(label.to_owned())
}

/// An `icon_button` with a character for its icon (the set has no up arrow).
fn arrow_button(glyph: &str, tip: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .size(24.)
        .rounded(6.)
        .text_sm()
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip(tip.to_owned())
        .child(glyph.to_owned())
}

fn message(title: &str, detail: Option<&str>) -> El {
    div()
        .p(16.)
        .flex_col()
        .gap(6.)
        .child(text(title.to_owned()).text_sm().text_color("text-muted"))
        .when_some(detail, |d, detail| {
            d.child(text(detail.to_owned()).text_xs().text_color("text-faint"))
        })
}

/// ("src/plugins", "view.rs").
fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn file_name(path: &str) -> &str {
    split_path(path).1
}

export_plugin!(Changes);

#[cfg(test)]
mod tests {
    use super::*;

    /// A remote thread shown with a changes view (the composer's summary)
    /// is never tracked: there's no checkout here, and tracking it would
    /// scan, drop it and track it again on every frame.
    #[test]
    fn remote_threads_are_never_tracked() {
        let mut changes = super::Changes::default();
        changes.track("remote:0123456789abcdef:11111111-2222-3333-4444-555555555555");
        assert!(changes.subjects.is_empty());
        assert!(!changes.timer);
    }

    #[test]
    fn paths_are_taken_from_the_checkouts_top() {
        assert_eq!(relative_to("/r/wt", "/r/wt/src/a.rs"), Some("src/a.rs"));
        assert_eq!(relative_to("/r/wt/", "/r/wt/a.rs"), Some("a.rs"));
        // Not inside it: another checkout, a sibling with the same prefix, the top itself.
        assert_eq!(relative_to("/r/wt", "/r/other/a.rs"), None);
        assert_eq!(relative_to("/r/wt", "/r/wt2/a.rs"), None);
        assert_eq!(relative_to("/r/wt", "/r/wt"), None);
        // Windows: drive-rooted, either case, backslashes from the agent kept as `/`.
        let edited = hal_sdk::path::normalize(r"c:\r\wt\src\a.rs");
        assert_eq!(relative_to("C:/r/wt", &edited), Some("src/a.rs"));
        assert_eq!(relative_to("C:/r/wt", "C:/r/wt2/a.rs"), None);
        assert!(is_checkout("C:/r/wt") && is_checkout("/r/wt") && !is_checkout("t-1"));
    }

    fn sample_scan_output(files: &[(&str, char, u32, u32)]) -> String {
        use std::fmt::Write as _;
        let mut out = String::from("HEAD topic\nMODE branch\nBASE abc123 main\nTOP /repo\n");
        if !files.is_empty() {
            out.push_str("@@NUMSTAT\n");
            for (path, _, added, removed) in files {
                writeln!(out, "{added}\t{removed}\t{path}").unwrap();
            }
            out.push_str("@@STATUS\n");
            for (path, status, _, _) in files {
                writeln!(out, "{status}\t{path}").unwrap();
            }
        }
        out
    }

    fn view_entry(surface: &str, thread: &str) -> ViewEntry {
        let (reference, props) = if surface == DIFF {
            (Ref::new(ID, thread).as_string(), String::new())
        } else {
            (String::new(), format!(r#"{{"thread":"{thread}"}}"#))
        };
        ViewEntry {
            id: 1,
            plugin: ID.into(),
            surface: surface.into(),
            reference,
            props,
            slot: "slot-1".into(),
            parent: None,
        }
    }

    #[test]
    fn prose_streaming_triggers_zero_scans_while_completed_tool_and_turn_end_scan() {
        let mut changes = Changes::default();
        assert!(changes.track_subject("t-1"));
        let out = sample_scan_output(&[("src/a.rs", 'M', 2, 1)]);
        changes.apply_scan_result("t-1", &out);
        changes.subjects.get_mut("t-1").unwrap().dirty = false;

        // Seed an already-completed tool from earlier in the turn.
        let initial_keys = [ItemKey { id: 1, rev: 2 }];
        changes
            .subjects
            .get_mut("t-1")
            .unwrap()
            .seen_tools
            .insert(1, SeenTool { rev: 2, completed: true, finished_substeps: 0 });

        // Prose-only deltas keep the exact same tool keys → no scan, no item reads.
        let mut item_reads = 0usize;
        for _ in 0..50 {
            let settle = changes.on_thread_items_changed("t-1", Some(&initial_keys), |_| {
                item_reads += 1;
                ToolProgress { completed: true, finished_substeps: 0 }
            });
            assert!(!settle);
        }
        assert_eq!(item_reads, 0);
        assert!(!changes.subjects["t-1"].dirty);

        // An in-progress tool (output is None) does not trigger a scan yet.
        let streaming_tool = [ItemKey { id: 1, rev: 2 }, ItemKey { id: 2, rev: 1 }];
        assert!(!changes.on_thread_items_changed("t-1", Some(&streaming_tool), |_| {
            ToolProgress::default()
        }));
        assert!(!changes.subjects["t-1"].dirty);

        // Once that tool completes (rev bumps and output is Some), it triggers a scan.
        let completed_tool = [ItemKey { id: 1, rev: 2 }, ItemKey { id: 2, rev: 2 }];
        assert!(changes.on_thread_items_changed("t-1", Some(&completed_tool), |id| {
            ToolProgress { completed: id == 2, finished_substeps: 0 }
        }));
        assert!(changes.subjects["t-1"].dirty);

        // Repeating the same completed tool keys does not trigger again.
        changes.subjects.get_mut("t-1").unwrap().dirty = false;
        assert!(!changes.on_thread_items_changed("t-1", Some(&completed_tool), |_| {
            ToolProgress { completed: true, finished_substeps: 0 }
        }));
        assert!(!changes.subjects["t-1"].dirty);

        // Off-screen threads are ignored by both ThreadItemsChanged and TurnFinished.
        changes.subjects.insert("t-off".into(), Subject::default());
        assert!(!changes.on_thread_items_changed("t-off", Some(&completed_tool), |_| {
            ToolProgress { completed: true, finished_substeps: 0 }
        }));
        assert!(!changes.mark_thread_dirty("t-off"));
        assert!(!changes.subjects["t-off"].dirty);

        // TurnFinished marks a mounted thread dirty via mark_thread_dirty.
        assert!(changes.mark_thread_dirty("t-1"));
        assert!(changes.subjects["t-1"].dirty);
    }

    #[test]
    fn running_subagent_tool_triggers_scan_on_newly_finished_substep_only() {
        let mut changes = Changes::default();
        assert!(changes.track_subject("t-1"));
        let out = sample_scan_output(&[("src/a.rs", 'M', 1, 0)]);
        changes.apply_scan_result("t-1", &out);
        changes.subjects.get_mut("t-1").unwrap().dirty = false;

        let make_agent = |steps: Vec<SubStep>| {
            Item::Tool(ToolItem {
                id: "agent-1".into(),
                name: "Agent".into(),
                input: "{}".into(),
                summary: "subagent".into(),
                output: None,
                permission: PermissionState::None,
                permission_detail: None,
                can_always_allow: false,
                subagent: steps,
                answers: None,
                expanded: false,
            })
        };
        let sub_tool = |id: &str, status: SubStatus| {
            SubStep::Tool(SubTool {
                id: id.into(),
                name: "Edit".into(),
                summary: "src/a.rs".into(),
                status,
            })
        };

        // Running subagent with prose and a Running sub-step: 0 scans.
        let running_item = make_agent(vec![
            SubStep::Text("working...".into()),
            sub_tool("s1", SubStatus::Running),
        ]);
        assert!(!changes.on_thread_items_changed(
            "t-1",
            Some(&[ItemKey { id: 10, rev: 1 }]),
            |_| { tool_progress(Some(running_item.clone())) }
        ));
        assert!(!changes.subjects["t-1"].dirty);

        // Sub-step finishes (Done) while parent Agent output is still None: triggers a scan!
        let done_item =
            make_agent(vec![SubStep::Text("working...".into()), sub_tool("s1", SubStatus::Done)]);
        assert!(changes.on_thread_items_changed(
            "t-1",
            Some(&[ItemKey { id: 10, rev: 2 }]),
            |_| { tool_progress(Some(done_item.clone())) }
        ));
        assert!(changes.subjects["t-1"].dirty);

        // Starting the scan calls `seed_tool_keys`, which must preserve `finished_substeps`
        // so subsequent prose or Running sub-step rev bumps do not trigger redundant scans.
        changes.subjects.get_mut("t-1").unwrap().seed_tool_keys(&[ItemKey { id: 10, rev: 2 }]);

        // Repeated call with same rev or more prose/Running sub-steps: 0 scans.
        changes.subjects.get_mut("t-1").unwrap().dirty = false;
        assert!(!changes.on_thread_items_changed(
            "t-1",
            Some(&[ItemKey { id: 10, rev: 2 }]),
            |_| { tool_progress(Some(done_item.clone())) }
        ));
        let more_prose_item = make_agent(vec![
            SubStep::Text("working...".into()),
            sub_tool("s1", SubStatus::Done),
            SubStep::Text("next step...".into()),
            sub_tool("s2", SubStatus::Running),
        ]);
        assert!(!changes.on_thread_items_changed(
            "t-1",
            Some(&[ItemKey { id: 10, rev: 3 }]),
            |_| { tool_progress(Some(more_prose_item.clone())) }
        ));
        assert!(!changes.subjects["t-1"].dirty);

        // Second sub-step finishes (Failed): triggers another scan.
        let failed_item = make_agent(vec![
            SubStep::Text("working...".into()),
            sub_tool("s1", SubStatus::Done),
            sub_tool("s2", SubStatus::Failed),
        ]);
        assert!(changes.on_thread_items_changed(
            "t-1",
            Some(&[ItemKey { id: 10, rev: 4 }]),
            |_| { tool_progress(Some(failed_item.clone())) }
        ));
        assert!(changes.subjects["t-1"].dirty);
    }

    #[test]
    fn offscreen_threads_excluded_from_item_subscriptions_and_rescan_when_shown() {
        let mut changes = Changes::default();
        for i in 0..5 {
            let id = format!("t-{i}");
            assert!(changes.track_subject(&id));
            let out = sample_scan_output(&[("src/a.rs", 'M', 1, 0)]);
            changes.apply_scan_result(&id, &out);
            changes.subjects.get_mut(&id).unwrap().dirty = false;
            changes.finish_diff(id, "src/a.rs".into(), Vec::new(), false);
        }

        // Only t-0 stays mounted.
        let need_settle = changes.sync_mounted_threads(&[view_entry(SECTION, "t-0")], &[]);
        assert!(!need_settle);
        assert_eq!(changes.mounted_threads.len(), 1);
        assert!(changes.mounted_threads.contains("t-0"));
        // Non-mounted threads' cached diffs and revs were pruned immediately.
        assert_eq!(changes.diffs.len(), 1);
        assert_eq!(changes.revs.len(), 1);
        assert!(changes.diffs.contains_key(&("t-0".into(), "src/a.rs".into())));

        // Topic::ThreadItems is subscribed ONLY for mounted t-0.
        let interests = changes.wanted_interests(None);
        let item_interest = interests.iter().find(|i| i.topic == Topic::ThreadItems).unwrap();
        assert_eq!(item_interest.threads.as_deref(), Some(&["t-0".to_owned()][..]));

        // When t-2 is mounted again, it lazily marks itself dirty to re-scan.
        let need_settle = changes.sync_mounted_threads(&[view_entry(SUMMARY, "t-2")], &[]);
        assert!(need_settle);
        assert!(changes.subjects["t-2"].dirty);
    }

    #[test]
    fn offscreen_subjects_are_evicted_past_cap() {
        let mut changes = Changes::default();
        let total = MAX_OFFSCREEN_SUBJECTS + 8;
        for i in 0..total {
            changes.track_subject(&format!("t-{i}"));
        }
        // Keep only the last thread mounted; evict oldest off-screen subjects.
        let last = format!("t-{}", total - 1);
        changes.sync_mounted_threads(&[view_entry(SECTION, &last)], &[]);
        assert_eq!(changes.subjects.len(), MAX_OFFSCREEN_SUBJECTS + 1);
        assert!(changes.subjects.contains_key(&last));
        assert!(!changes.subjects.contains_key("t-0"));
    }

    #[test]
    fn selected_survives_eviction_offscreen_refs_and_reload_until_thread_deleted() {
        let mut changes = Changes::default();
        let total = MAX_OFFSCREEN_SUBJECTS + 8;
        for i in 0..total {
            let id = format!("t-{i}");
            changes.track_subject(&id);
            changes.selected_files.insert(id, format!("src/f{i}.rs"));
        }
        let last = format!("t-{}", total - 1);
        // `t-0` is referenced off-screen (e.g. a diff tab in another workspace),
        // while `t-1` is evicted from `subjects` past `MAX_OFFSCREEN_SUBJECTS`.
        let offscreen_refs = vec![Ref::new(ID, "t-0".to_owned()).as_string()];
        changes.sync_mounted_threads(&[view_entry(SECTION, &last)], &offscreen_refs);

        // `t-0` subject was protected by `offscreen_refs`; `t-1` subject was evicted.
        assert!(changes.subjects.contains_key("t-0"));
        assert!(!changes.subjects.contains_key("t-1"));
        // Both `t-0` and evicted `t-1` keep their `selected` picks.
        assert_eq!(changes.selected_files.get("t-0").map(String::as_str), Some("src/f0.rs"));
        assert_eq!(changes.selected_files.get("t-1").map(String::as_str), Some("src/f1.rs"));

        // Picks survive `save_state` -> `init` (`restore_state`) -> `ViewsChanged` (`sync_mounted_threads`).
        let saved = changes.save_state().expect("save_state preserves selected picks");
        let mut reloaded = Changes::default();
        reloaded.restore_state(Some(&saved));
        reloaded.sync_mounted_threads(&[], &[]);
        assert_eq!(reloaded.selected_files.get("t-0").map(String::as_str), Some("src/f0.rs"));
        assert_eq!(reloaded.selected_files.get("t-1").map(String::as_str), Some("src/f1.rs"));

        // `ThreadDeleted` removes the persisted pick even when its `Subject` was evicted.
        assert!(reloaded.delete_thread("t-1"));
        assert!(!reloaded.selected_files.contains_key("t-1"));
        assert_eq!(reloaded.selected_files.get("t-0").map(String::as_str), Some("src/f0.rs"));
    }

    #[test]
    fn thread_deleted_cleans_up_subjects_diffs_and_revs() {
        let mut changes = Changes::default();
        changes.track_subject("t-del");
        changes.finish_diff("t-del".into(), "src/a.rs".into(), Vec::new(), false);
        assert!(changes.subjects.contains_key("t-del"));
        assert!(changes.mounted_threads.contains("t-del"));
        assert_eq!(changes.diffs.len(), 1);
        assert_eq!(changes.revs.len(), 1);

        changes.remove_subject("t-del");
        assert!(!changes.subjects.contains_key("t-del"));
        assert!(!changes.mounted_threads.contains("t-del"));
        assert!(changes.diffs.is_empty());
        assert!(changes.diff_seen.is_empty());
        assert!(changes.revs.is_empty());
    }

    #[test]
    fn diff_reload_evicts_old_revs_drops_unselected_stale_and_detects_unchanged_scan() {
        let mut changes = Changes::default();
        changes.track_subject("t-1");
        let out1 = sample_scan_output(&[("src/a.rs", 'M', 1, 0), ("src/b.rs", 'M', 2, 0)]);
        let (changed, _, _) = changes.apply_scan_result("t-1", &out1);
        assert!(changed);
        changes.selected_files.insert("t-1".into(), "src/a.rs".into());
        changes.finish_diff("t-1".into(), "src/a.rs".into(), Vec::new(), false);
        changes.finish_diff("t-1".into(), "src/b.rs".into(), Vec::new(), false);
        assert_eq!(changes.diffs.len(), 2);
        assert_eq!(changes.revs.len(), 2);

        // Identical scan: unchanged → no scan bump, no diff reload.
        let (changed, _, immediate) = changes.apply_scan_result("t-1", &out1);
        assert!(!changed);
        assert!(!immediate);
        assert_eq!(changes.revs.len(), 2);

        // Both files change: selected `src/a.rs` transitions to Loading (old rev removed),
        // unselected `src/b.rs` is evicted instead of re-spawned.
        let out2 = sample_scan_output(&[("src/a.rs", 'M', 5, 0), ("src/b.rs", 'M', 9, 0)]);
        let (changed, _, immediate) = changes.apply_scan_result("t-1", &out2);
        assert!(changed);
        assert!(immediate);
        assert!(matches!(
            changes.diffs.get(&("t-1".into(), "src/a.rs".into())),
            Some(DiffState::Loading)
        ));
        assert!(!changes.diffs.contains_key(&("t-1".into(), "src/b.rs".into())));
        assert!(changes.revs.is_empty());

        // Remote/interim pane active diff is preserved as active on checkout rescan.
        changes.track_subject("/repo");
        changes.apply_scan_result("/repo", &out1);
        let pane = changes.panes.get_or_default(99);
        pane.folder = Some("/repo".into());
        pane.selected = Some("src/b.rs".into());
        assert!(changes.is_active_diff("/repo", "src/b.rs"));
        assert!(!changes.is_active_diff("/repo", "src/a.rs"));
    }

    #[test]
    fn diffs_and_revs_stay_bounded_across_many_files_and_reloads() {
        let mut changes = Changes::default();
        changes.track_subject("t-0");
        let files: Vec<(String, char, u32, u32)> =
            (0..50).map(|i| (format!("src/f{i}.rs"), 'M', 1, 0)).collect();
        let refs: Vec<(&str, char, u32, u32)> =
            files.iter().map(|(p, s, a, r)| (p.as_str(), *s, *a, *r)).collect();
        changes.apply_scan_result("t-0", &sample_scan_output(&refs));
        changes.selected_files.insert("t-0".into(), "src/f0.rs".into());

        for i in 0..50 {
            changes.finish_diff("t-0".into(), format!("src/f{i}.rs"), Vec::new(), false);
        }
        assert_eq!(changes.diffs.len(), MAX_DIFFS);
        assert_eq!(changes.revs.len(), MAX_DIFFS);

        for round in 1..=20u32 {
            let changed_refs: Vec<(&str, char, u32, u32)> =
                files.iter().map(|(p, s, _, r)| (p.as_str(), *s, round + 1, *r)).collect();
            changes.apply_scan_result("t-0", &sample_scan_output(&changed_refs));
            changes.finish_diff("t-0".into(), "src/f0.rs".into(), Vec::new(), false);
        }
        assert_eq!(changes.diffs.len(), 1);
        assert_eq!(changes.revs.len(), 1);
    }

    #[test]
    fn summary_view_subscriptions_are_narrow_and_summary_renders_after_scan() {
        assert!(Changes::view_interests(SUMMARY, "t-1").is_empty());
        assert!(!Changes::view_interests(SECTION, "t-1").is_empty());

        let mut changes = Changes::default();
        assert!(changes.track_subject("t-1"));
        let out = sample_scan_output(&[("src/a.rs", 'M', 3, 1)]);
        let (changed, _, _) = changes.apply_scan_result("t-1", &out);
        assert!(changed);
        // Summary renders a populated badge once the scan is Ready.
        let el = changes.summary("t-1");
        assert!(format!("{el:?}").contains("1 file"));
    }

    #[test]
    fn failure_and_nogit_scans_transition_cleanly_without_looping() {
        let mut changes = Changes::default();
        changes.track_subject("t-1");
        changes.subjects.get_mut("t-1").unwrap().dirty = false;
        changes.finish_diff("t-1".into(), "src/a.rs".into(), Vec::new(), false);

        // First NoGit transitions state, clears cached diffs/revs, and does not loop.
        let (changed, again, immediate) = changes.apply_scan_result("t-1", "NOGIT\n");
        assert!(changed);
        assert!(!again);
        assert!(!immediate);
        assert!(matches!(changes.subjects["t-1"].scan, Some(Scanned::NoGit)));
        assert!(changes.diffs.is_empty());
        assert!(changes.revs.is_empty());

        // Repeated NoGit does not trigger another render.
        let (changed, again, _) = changes.apply_scan_result("t-1", "NOGIT\n");
        assert!(!changed);
        assert!(!again);

        // Git error transitions to Failed and does not loop; repeated identical error is quiet.
        let (changed, again, _) = changes.apply_scan_result("t-1", "fatal: bad repo\n");
        assert!(changed);
        assert!(!again);
        assert!(matches!(changes.subjects["t-1"].scan, Some(Scanned::Failed(_))));
        let (changed, again, _) = changes.apply_scan_result("t-1", "fatal: bad repo\n");
        assert!(!changed);
        assert!(!again);
    }
}
