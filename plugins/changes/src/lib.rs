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
//! per folder, its files by name under it. Keys and the diff view's
//! previous/next follow the order shown. The choice is saved for every thread.
//!
//! The Changes pane ([`pane`], `hal.changes.pane:…`) shows the same out of
//! the conversation: a checkout's changes, the list on one side and the
//! picked file's diff on the other. It's about a checkout rather than a
//! thread: on a branch of its own, everything since it left the main
//! checkout's branch; on that branch, everything not committed yet.
//!
//! Scans and diffs are kept per *subject*: a thread (its id) for the drawer
//! and the diff view, a checkout (its top folder, absolute) for the pane.

use std::collections::{BTreeSet, HashMap, HashSet};

use hal_sdk::{
    json,
    process::{self, Output, Spawn},
    *,
};

mod git;
mod pane;

use git::{DiffLine, LineKind, Mode, Scan};
use pane::{PaneView, Source};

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
/// A checkout on screen in a pane is asked again once its scan is this old
/// (seconds): changes made outside any thread show up too.
const STALE_SECS: u64 = 10;
/// Lines of one diff shown at most.
const MAX_DIFF_LINES: usize = 20_000;
/// Where the group-by-folder choice is kept (set when on).
const GROUPED_KEY: &str = "group-by-folder";

/// Keys taken while one of the views has the keyboard: (name, title, defaults).
/// The last four only do something in the pane.
const KEYS: [(&str, &str, &[&str]); 12] = [
    ("next", "Changes: Next file", &["down", "j"]),
    ("prev", "Changes: Previous file", &["up", "k"]),
    ("open", "Changes: Show the file's diff", &["enter"]),
    ("next-file", "Changes: Diff of the next file", &["]"]),
    ("prev-file", "Changes: Diff of the previous file", &["["]),
    ("open-file", "Changes: Open the file", &["o"]),
    ("refresh", "Changes: Ask git again", &["r"]),
    ("group", "Changes: Group by folder", &["g"]),
    ("follow", "Changes pane: Follow the workspace you're in", &["f"]),
    ("this-thread", "Changes pane: Show the thread you're in", &["t"]),
    ("next-worktree", "Changes pane: Show the next worktree", &["w"]),
    ("prev-worktree", "Changes pane: Show the previous worktree", &["shift-w"]),
];

enum Scanned {
    NoGit,
    Failed(String),
    Ready(Scan),
}

/// A thread's changes, or a checkout's (its key starts with `/`, see
/// [`is_checkout`]).
#[derive(Default)]
struct Subject {
    scan: Option<Scanned>,
    /// A scan is running.
    running: bool,
    /// Something changed since the running (or last) scan started.
    dirty: bool,
    /// When the last scan started (Unix seconds).
    scanned_at: u64,
    /// Files a thread's edit tools wrote (absolute), and the items already read.
    edited: BTreeSet<String>,
    read: HashSet<u64>,
    /// The file picked (in the section, or the pane), whose diff is shown.
    selected: Option<String>,
}

/// Whether a view is (or stands in for) the Changes pane. The drawer's
/// section put in a pane on its own (the pane picker lists it as "Changed
/// files") has no thread to show: it becomes the pane, which its launcher
/// logic turns into a real `hal.changes.pane:…` reference.
fn acts_as_pane(view: &ViewInfo) -> bool {
    view.surface == PANE
        || (view.surface == SECTION && prop(view, "thread").is_none_or(|t| t.is_empty()))
}

/// Whether a subject is a checkout (a pane's), not a thread.
fn is_checkout(subject: &str) -> bool {
    subject.starts_with('/')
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
struct Changes {
    subjects: HashMap<String, Subject>,
    /// (subject, path) → its diff.
    diffs: HashMap<(String, String), DiffState>,
    /// A ready diff's rows are keyed by its revision: rev → (subject, path).
    revs: HashMap<u64, (String, String)>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A settle timer is pending.
    timer: bool,
    /// Spawning waits for the user to allow running programs.
    waiting: bool,
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The view that last handled an event: (view id, surface, subject).
    view: Option<(u64, String, String)>,
    /// What the catalog lists now, (reference, title, detail) each; `None`
    /// before the first publish.
    published: Option<Vec<(String, String, Option<String>)>>,
    /// The list is grouped by folder.
    grouped: bool,
    /// The panes on screen, by view id.
    panes: HashMap<u64, PaneView>,
    /// Shares of the pane's list and diff.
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
        // The files picked per thread: what the diff views show.
        if let Some(picked) = previous.as_deref().and_then(json::Value::parse).and_then(|v| match v
        {
            json::Value::Object(map) => Some(map),
            _ => None,
        }) {
            for (thread, path) in picked {
                if let Some(path) = path.as_str() {
                    self.subjects.entry(thread).or_default().selected = Some(path.to_owned());
                }
            }
        }
        self.grouped = host::kv_get(GROUPED_KEY).is_some();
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
        let picked: Vec<(&str, &str)> = self
            .subjects
            .iter()
            .filter_map(|(t, s)| Some((t.as_str(), s.selected.as_deref()?)))
            .collect();
        Some(props(&picked))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if acts_as_pane(view) {
            return self.pane(view);
        }
        let thread = match view.surface.as_str() {
            DIFF => Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)),
            _ => prop(view, "thread"),
        };
        let Some(thread) = thread.filter(|t| !t.is_empty()) else {
            return div();
        };
        self.track(&thread);
        match view.surface.as_str() {
            SUMMARY => self.summary(&thread),
            DIFF => self.diff_view(view, &thread),
            _ => self.section(view, &thread),
        }
    }

    fn render_item(&mut self, _view: &ViewInfo, _list: &str, key: &str) -> El {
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
                let folder = self.panes.get(&view.id).and_then(|p| p.folder.clone());
                self.view = Some((view.id, PANE.to_owned(), folder.unwrap_or_default()));
            } else {
                let subject = match view.surface.as_str() {
                    DIFF => Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)),
                    _ => prop(view, "thread"),
                };
                if let Some(subject) = subject {
                    self.view = Some((view.id, view.surface.clone(), subject));
                }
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
                self.key(view.map(|v| v.id), &key);
            }
            UiEvent::SplitResized((_, sizes)) => self.split = sizes,
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, _)) => self.finished(&id),
            HostEvent::ThreadItemsChanged((thread, _)) | HostEvent::TurnFinished(thread) => {
                let mut changed = false;
                if let Some(state) = self.subjects.get_mut(&thread) {
                    state.dirty = true;
                    changed = true;
                }
                // A pane showing the checkout it works in.
                if self.subjects.keys().any(|s| is_checkout(s))
                    && let Some(top) = checkout_of(&thread)
                    && let Some(state) = self.subjects.get_mut(&top)
                {
                    state.dirty = true;
                    changed = true;
                }
                if changed {
                    self.settle();
                }
            }
            HostEvent::ViewsChanged => {
                let views = host::views();
                self.panes.retain(|id, _| views.iter().any(|v| v.id == *id));
                self.forget_checkouts();
                self.publish();
            }
            // The user answered whether we may run programs.
            HostEvent::PluginsChanged if self.waiting => {
                self.waiting = false;
                for state in self.subjects.values_mut() {
                    state.dirty = true;
                }
                self.settle();
            }
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            _ => {}
        }
    }
}

// ---- Running git ------------------------------------------------------------------

impl Changes {
    /// Follow this thread or checkout: scan it soon if it hasn't been.
    fn track(&mut self, subject: &str) {
        let state = self.subjects.entry(subject.to_owned()).or_default();
        if state.scan.is_none() && !state.running && !state.dirty {
            state.dirty = true;
            self.settle_in(0);
        }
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
            let Some(location) = host::thread_location(subject) else {
                self.subjects.remove(subject);
                return;
            };
            location.dir
        };
        let Some(state) = self.subjects.get_mut(subject) else { return };
        state.dirty = false;
        state.scanned_at = host::now();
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
                    }
                }
            }
        }
    }

    /// Note the files the thread's edit tools wrote, from the items not read yet.
    fn read_edits(&mut self, thread: &str) {
        let Some(state) = self.subjects.get_mut(thread) else { return };
        for key in host::thread_items(thread) {
            if state.read.contains(&key.id) {
                continue;
            }
            let Some(Item::Tool(tool)) = host::thread_item(thread, key.id) else {
                state.read.insert(key.id);
                continue;
            };
            // Until it has run, its input may still be streaming in.
            if tool.output.is_none() {
                continue;
            }
            state.read.insert(key.id);
            if !EDITORS.contains(&tool.name.as_str()) {
                continue;
            }
            let input = json::Value::parse(&tool.input);
            let path = input
                .as_ref()
                .and_then(|i| i.get("file_path").or_else(|| i.get("notebook_path")))
                .and_then(json::Value::as_str);
            if let Some(path) = path.filter(|p| p.starts_with('/')) {
                state.edited.insert(path.to_owned());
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
        ];
        let top = scan.top.clone();
        let key = (thread.to_owned(), path.to_owned());
        if let Err(err) = self.spawn(args, &top, Job::Diff(key.0.clone(), key.1.clone()))
            && !self.waiting
        {
            self.diffs.insert(key, DiffState::Failed(err));
        }
    }

    /// One of our processes exited: read what it said.
    fn finished(&mut self, id: &str) {
        let Some(job) = self.jobs.remove(id) else { return };
        let out = Output::new(id).read_string();
        process::forget(id);
        match job {
            Job::Scan(thread) => {
                let Some(state) = self.subjects.get_mut(&thread) else { return };
                state.running = false;
                let before = match &state.scan {
                    Some(Scanned::Ready(scan)) => Some(scan.clone()),
                    _ => None,
                };
                state.scan = Some(match git::parse_scan(&out) {
                    Ok(Some(scan)) => Scanned::Ready(scan),
                    Ok(None) => Scanned::NoGit,
                    Err(err) => Scanned::Failed(err),
                });
                let again = state.dirty;
                // Diffs of files whose numbers moved are stale: load them again.
                let stale: Vec<String> = match &state.scan {
                    Some(Scanned::Ready(scan)) => scan
                        .files
                        .iter()
                        .filter(|f| before.as_ref().is_none_or(|b| !b.files.contains(f)))
                        .map(|f| f.path.clone())
                        .collect(),
                    _ => Vec::new(),
                };
                if again {
                    self.settle();
                }
                for path in stale {
                    if let Some(diff) = self.diffs.get_mut(&(thread.clone(), path)) {
                        *diff = DiffState::Loading;
                        self.settle_in(0);
                    }
                }
                // A pane's title names its branch.
                if is_checkout(&thread) {
                    self.publish();
                }
                host::request_render();
            }
            // Its subject may have been forgotten meanwhile.
            Job::Diff(thread, _) if !self.subjects.contains_key(&thread) => {}
            Job::Diff(thread, path) => {
                let mut lines = git::parse_diff(&out);
                let cut = lines.len() > MAX_DIFF_LINES;
                lines.truncate(MAX_DIFF_LINES);
                self.next += 1;
                let rev = self.next;
                let key = (thread, path);
                if let Some(DiffState::Ready { rev: old, .. }) = self.diffs.get(&key) {
                    self.revs.remove(old);
                }
                self.revs.insert(rev, key.clone());
                self.diffs.insert(key, DiffState::Ready { lines, rev, cut });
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
        self.subjects.retain(|subject, _| !is_checkout(subject) || shown.contains(subject));
        let subjects = &self.subjects;
        self.diffs.retain(|(subject, _), _| subjects.contains_key(subject));
        self.revs.retain(|_, (subject, _)| subjects.contains_key(subject));
    }

    /// Ask for a file's diff (loaded on the next timer, if it isn't).
    fn want_diff(&mut self, thread: &str, path: &str) {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.diffs.entry((thread.to_owned(), path.to_owned()))
        {
            entry.insert(DiffState::Loading);
            self.settle_in(0);
        }
    }

    /// List the pane's launcher in the catalog, and name the open diff
    /// views and panes (their panes' titles).
    fn publish(&mut self) {
        let mut diffs: Vec<(&String, &String)> = self
            .subjects
            .iter()
            .filter(|(subject, _)| !is_checkout(subject))
            .filter_map(|(thread, s)| Some((thread, s.selected.as_ref()?)))
            .collect();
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
        let entries: Vec<CatalogEntry> = shown
            .iter()
            .map(|(reference, title, detail)| CatalogEntry {
                reference: reference.clone(),
                title: title.clone(),
                icon: Some(
                    if reference.starts_with(PANE_KIND) { "git-branch" } else { "pencil" }.into(),
                ),
                detail: detail.clone(),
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

    /// The files' indices in the order the list shows them.
    fn order(&self, thread: &str) -> Vec<usize> {
        let files = self.files(thread);
        let mut order: Vec<usize> = (0..files.len()).collect();
        if self.grouped {
            order.sort_by_key(|&ix| split_path(&files[ix].path));
        }
        order
    }

    /// The picked file, if it's still among the changes, else the first shown.
    fn selected(&self, thread: &str) -> Option<usize> {
        let files = self.files(thread);
        let picked = self.subjects.get(thread).and_then(|s| s.selected.as_ref());
        picked
            .and_then(|p| files.iter().position(|f| &f.path == p))
            .or_else(|| self.order(thread).first().copied())
    }

    /// The file `step` places from the picked one in the list's order, and
    /// the row that shows it in the list (folder headings count).
    fn neighbour(&self, thread: &str, step: isize) -> Option<(usize, u32)> {
        let here = self.selected(thread)?;
        let order = self.order(thread);
        let at = order.iter().position(|&ix| ix == here)?;
        let next = at.checked_add_signed(step).filter(|at| *at < order.len())?;
        Some((order[next], self.row_of(thread, &order, next)))
    }

    /// The list's row showing the `at`-th file shown: after, when grouped,
    /// the headings of its folder and those above.
    fn row_of(&self, thread: &str, order: &[usize], at: usize) -> u32 {
        let files = self.files(thread);
        let headings = if self.grouped {
            let dir = |i: usize| split_path(&files[order[i]].path).0;
            1 + (1..=at).filter(|&i| dir(i) != dir(i - 1)).count()
        } else {
            0
        };
        u32::try_from(headings + at).unwrap_or(u32::MAX)
    }

    /// Scroll the list of the view in use to `row` of its files (the
    /// section's has a summary line above them; each pane has a list of its own).
    fn reveal(&self, row: u32) {
        match &self.view {
            Some((view, surface, _)) if surface == PANE => {
                host::scroll_to_child(&pane::rows_id(*view), row);
            }
            _ => host::scroll_to_child(ROWS, row.saturating_add(1)),
        }
    }

    fn set_grouped(&mut self, on: bool) {
        self.grouped = on;
        host::kv_set(GROUPED_KEY, on.then_some("on"));
        if let Some((_, _, thread)) = &self.view
            && let Some((_, row)) = self.neighbour(thread, 0)
        {
            self.reveal(row);
        }
        host::request_render();
    }

    /// Pick a file, and load its diff now if it isn't (a click or a key,
    /// not `render`).
    fn select(&mut self, thread: &str, ix: usize) {
        let Some(path) = self.files(thread).get(ix).map(|f| f.path.clone()) else { return };
        if let Some(state) = self.subjects.get_mut(thread) {
            state.selected = Some(path.clone());
        }
        let key = (thread.to_owned(), path.clone());
        let loading =
            self.jobs.values().any(|j| matches!(j, Job::Diff(t, p) if (t, p) == (&key.0, &key.1)));
        if !loading && !matches!(self.diffs.get(&key), Some(DiffState::Ready { .. })) {
            self.diffs.insert(key, DiffState::Loading);
            self.load_diff(thread, &path);
        }
    }

    /// Show the picked file's diff: in the thread's diff view, opened beside
    /// if it isn't on screen.
    fn open(&mut self, thread: &str) {
        let Some(ix) = self.selected(thread) else { return };
        self.select(thread, ix);
        self.show_view(thread);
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
        let scanned = matches!(
            self.subjects.get(thread).and_then(|s| s.scan.as_ref()),
            Some(Scanned::Ready(_))
        );
        match self.files(thread).iter().position(|f| f.path == rel) {
            Some(ix) => self.select(thread, ix),
            None if scanned => return Err(format!("{rel} has no changes in this thread.")),
            None => {
                if let Some(state) = self.subjects.get_mut(thread) {
                    state.selected = Some(rel.to_owned());
                }
            }
        }
        self.show_view(thread);
        Ok(format!("Showing the diff of {rel}."))
    }

    /// A click (or a key, as one) in view `view`.
    fn action(&mut self, view: Option<u64>, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if let Some(view) = view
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
                    for (key, diff) in &mut self.diffs {
                        if key.0 == arg {
                            *diff = DiffState::Loading;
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
                    self.select(thread, ix);
                    self.open(thread);
                }
            }
            // "step:<subject>|<±1>": the diff's previous/next file.
            "step" => {
                if let Some((subject, step)) = arg.rsplit_once('|')
                    && let Ok(step) = step.parse::<isize>()
                {
                    self.step(subject, step);
                }
            }
            "open-file" => {
                host::open(&Ref::file(arg.to_owned()).as_string(), Placement::Beside);
            }
            "open-pane" => {
                host::open(&Source::Thread(arg.to_owned()).reference(), Placement::Beside);
            }
            "group" => self.set_grouped(!self.grouped),
            _ => {}
        }
    }

    fn step(&mut self, subject: &str, step: isize) {
        if let Some((next, row)) = self.neighbour(subject, step) {
            self.select(subject, next);
            self.reveal(row);
            self.publish();
        }
    }

    /// Open the picked file (not one that was deleted).
    fn open_file(&self, subject: &str) {
        let Some(Scanned::Ready(scan)) = self.subjects.get(subject).and_then(|s| s.scan.as_ref())
        else {
            return;
        };
        if let Some(file) = self.selected(subject).map(|ix| &scan.files[ix])
            && file.status != 'D'
        {
            let path = format!("{}/{}", scan.top, file.path);
            host::open(&Ref::file(path).as_string(), Placement::Beside);
        }
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let keys: Vec<_> =
                KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
            host::set_view_keys(
                &keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect::<Vec<_>>(),
            );
            self.keys = Some(keys);
        }
    }

    /// A key pressed in view `view` while it had the keyboard itself.
    fn key(&mut self, view: Option<u64>, key: &str) {
        let Some((name, ..)) =
            KEYS.iter().find(|(name, ..)| self.keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        let Some((_, surface, subject)) = self.view.clone() else { return };
        if surface == PANE {
            if let Some(view) = view {
                self.pane_key(view, name, &subject);
            }
            return;
        }
        match (*name, surface.as_str()) {
            ("refresh", _) => self.action(None, &format!("refresh:{subject}")),
            ("next-file", _) | ("next", DIFF) => self.step(&subject, 1),
            ("prev-file", _) | ("prev", DIFF) => self.step(&subject, -1),
            ("next", _) => self.move_selection(&subject, 1),
            ("prev", _) => self.move_selection(&subject, -1),
            ("open", _) => self.open(&subject),
            ("open-file", _) => self.open_file(&subject),
            ("group", _) => self.set_grouped(!self.grouped),
            _ => {}
        }
    }

    /// The section's highlight, without loading a diff.
    fn move_selection(&mut self, thread: &str, step: isize) {
        let Some((next, row)) = self.neighbour(thread, step) else { return };
        let path = self.files(thread)[next].path.clone();
        if let Some(state) = self.subjects.get_mut(thread) {
            state.selected = Some(path);
        }
        self.reveal(row);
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
    /// when grouped; a click on file `ix` does `click(ix)`.
    fn file_rows(&self, subject: &str, scan: &Scan, click: impl Fn(usize) -> String) -> Vec<El> {
        let selected = self.selected(subject);
        let mut per_folder: HashMap<&str, usize> = HashMap::new();
        if self.grouped {
            for f in &scan.files {
                *per_folder.entry(split_path(&f.path).0).or_default() += 1;
            }
        }
        let mut rows = Vec::new();
        let mut folder = None;
        for ix in self.order(subject) {
            let file = &scan.files[ix];
            if self.grouped {
                let dir = split_path(&file.path).0;
                if folder != Some(dir) {
                    folder = Some(dir);
                    let n = per_folder.get(dir).copied().unwrap_or_default();
                    rows.push(folder_row(
                        if dir.is_empty() { file_name(&scan.top) } else { dir },
                        n,
                    ));
                }
            }
            rows.push(file_row(click(ix), file, Some(ix) == selected, self.grouped));
        }
        rows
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
                    self.file_rows(thread, scan, |ix| action("file", format!("{thread}|{ix}"))),
                );
                rows
            }
        };
        let hints = [
            format!(
                "{}{} select",
                key_label(self.keys_of("prev")),
                key_label(self.keys_of("next"))
            ),
            format!("{} diff", key_label(self.keys_of("open"))),
            format!("{} refresh", key_label(self.keys_of("refresh"))),
        ];
        let group_tip = format!("Group by folder ({})", key_label(self.keys_of("group")));
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(div().id(ROWS).flex_1().min_h_0().scroll_y().flex_col().pb(6.).children(rows))
            .child(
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
                    .child(div().flex_1().min_w_0().truncate().child(hints.join("  ·  ")))
                    .when(running, |d| d.child(spinner()))
                    .child(
                        tick("Folders", self.grouped)
                            .tooltip(group_tip)
                            .on_click(action("group", "")),
                    )
                    .child(
                        icon_button("refresh")
                            .tooltip("Ask git again")
                            .on_click(action("refresh", thread)),
                    )
                    .child(
                        icon_button("panel-right")
                            .tooltip("Show the branch's changes in a pane")
                            .on_click(action("open-pane", thread)),
                    ),
            )
    }

    fn diff_view(&mut self, view: &ViewInfo, thread: &str) -> El {
        self.sync_keys();
        let Some(diff) = self.diff_panel(thread, format!("diff:{thread}")) else {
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
    fn diff_panel(&mut self, thread: &str, list_id: String) -> Option<El> {
        let ix = self.selected(thread)?;
        let files = self.files(thread);
        let file = files[ix].clone();
        let count = files.len();
        let at = self.order(thread).iter().position(|&i| i == ix).unwrap_or(ix);
        let top = match self.subjects.get(thread).and_then(|s| s.scan.as_ref()) {
            Some(Scanned::Ready(scan)) => scan.top.clone(),
            _ => String::new(),
        };
        self.want_diff(thread, &file.path);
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
                    .child(text(name.to_owned()).text_sm().medium().text_color("text"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color("text-faint")
                            .child(dir.to_owned()),
                    ),
            )
            .child(counts(&file))
            .child(text(format!("{} of {count}", at + 1)).text_xs().text_color("text-faint"))
            .child(
                arrow_button("↑", "Previous file ([)")
                    .on_click(action("step", format!("{thread}|-1"))),
            )
            .child(
                arrow_button("↓", "Next file (])").on_click(action("step", format!("{thread}|1"))),
            )
            .when(file.status != 'D' && !top.is_empty(), |d| {
                d.child(
                    icon_button("file")
                        .tooltip("Open the file")
                        .on_click(action("open-file", format!("{top}/{}", file.path))),
                )
            });
        let body = match self.diffs.get(&(thread.to_owned(), file.path.clone())) {
            Some(DiffState::Ready { lines, rev, cut }) if !lines.is_empty() => {
                let keys: Vec<String> = (0..lines.len()).map(|i| format!("{rev}#{i}")).collect();
                div()
                    .size_full()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(list(list_id, keys, false)))
                    .when(*cut, |d| {
                        d.child(message(
                            &format!("Only the first {MAX_DIFF_LINES} lines are shown."),
                            None,
                        ))
                    })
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
    path.strip_prefix(top.trim_end_matches('/'))?.strip_prefix('/').filter(|rel| !rel.is_empty())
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

/// A file's row, which does `click`; `grouped` leaves its folder to the
/// heading above.
fn file_row(click: String, file: &git::FileChange, selected: bool, grouped: bool) -> El {
    let (dir, name) = split_path(&file.path);
    let dir = if grouped { "" } else { dir };
    div()
        .mx(6.)
        .when(grouped, |d| d.ml(18.))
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
        .child(counts(file))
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

/// How keys look in the hint line: "↑↓", "↩".
fn key_label(keys: &[String]) -> String {
    match keys.first().map(String::as_str) {
        Some("down") => "↓".into(),
        Some("up") => "↑".into(),
        Some("enter") => "↩".into(),
        Some(other) => other.to_owned(),
        None => String::new(),
    }
}

export_plugin!(Changes);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_taken_from_the_checkouts_top() {
        assert_eq!(relative_to("/r/wt", "/r/wt/src/a.rs"), Some("src/a.rs"));
        assert_eq!(relative_to("/r/wt/", "/r/wt/a.rs"), Some("a.rs"));
        // Not inside it: another checkout, a sibling with the same prefix, the top itself.
        assert_eq!(relative_to("/r/wt", "/r/other/a.rs"), None);
        assert_eq!(relative_to("/r/wt", "/r/wt2/a.rs"), None);
        assert_eq!(relative_to("/r/wt", "/r/wt"), None);
    }
}
