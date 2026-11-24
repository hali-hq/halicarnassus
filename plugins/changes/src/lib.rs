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

use std::collections::{BTreeSet, HashMap, HashSet};

use hal_sdk::{
    json,
    process::{self, Output, Spawn},
    *,
};

mod git;

use git::{DiffLine, LineKind, Mode, Scan};

const ID: &str = "hal.changes";
/// Where the conversation mounts its drawer's sections.
const DRAWER: &str = "hal.conversation/drawer";
const SECTION: &str = "section";
const SUMMARY: &str = "summary";
const DIFF: &str = "diff";
/// The section's scrolling box, for `scroll_to_child`.
const ROWS: &str = "rows";
/// Tools whose `file_path` (or `notebook_path`) the thread edited.
const EDITORS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
/// How long after a change a scan waits, so a burst of edits costs one.
const SETTLE_MS: u32 = 1200;
/// Lines of one diff shown at most.
const MAX_DIFF_LINES: usize = 20_000;
/// Where the group-by-folder choice is kept (set when on).
const GROUPED_KEY: &str = "group-by-folder";

/// Keys taken while one of the views has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 7] = [
    ("next", "Changes: Next file", &["down", "j"]),
    ("prev", "Changes: Previous file", &["up", "k"]),
    ("open", "Changes: Show the file's diff", &["enter"]),
    ("next-file", "Changes: Diff of the next file", &["]"]),
    ("prev-file", "Changes: Diff of the previous file", &["["]),
    ("refresh", "Changes: Ask git again", &["r"]),
    ("group", "Changes: Group by folder", &["g"]),
];

enum Scanned {
    NoGit,
    Failed(String),
    Ready(Scan),
}

#[derive(Default)]
struct ThreadChanges {
    scan: Option<Scanned>,
    /// A scan is running.
    running: bool,
    /// Something changed since the running (or last) scan started.
    dirty: bool,
    /// Files its edit tools wrote (absolute), and the items already read.
    edited: BTreeSet<String>,
    read: HashSet<u64>,
    /// The file picked in the section, whose diff the diff view shows.
    selected: Option<String>,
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
    threads: HashMap<String, ThreadChanges>,
    /// (thread, path) → its diff.
    diffs: HashMap<(String, String), DiffState>,
    /// A ready diff's rows are keyed by its revision: rev → (thread, path).
    revs: HashMap<u64, (String, String)>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A settle timer is pending.
    timer: bool,
    /// Spawning waits for the user to allow running programs.
    waiting: bool,
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The view that last handled an event: (view id, surface, thread).
    view: Option<(u64, String, String)>,
    published: Vec<(String, String)>,
    /// The list is grouped by folder.
    grouped: bool,
}

impl Plugin for Changes {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Changes")
            .description("What a thread changed, with diffs, in the conversation's drawer")
            .panel(SECTION, "Changed files")
            .panel(SUMMARY, "Changed files: summary")
            .panel(DIFF, "Diff")
            .viewer(ID, DIFF)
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
                    self.threads.entry(thread).or_default().selected = Some(path.to_owned());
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
            .threads
            .iter()
            .filter_map(|(t, s)| Some((t.as_str(), s.selected.as_deref()?)))
            .collect();
        Some(props(&picked))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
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
            let thread = match view.surface.as_str() {
                DIFF => Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)),
                _ => prop(view, "thread"),
            };
            if let Some(thread) = thread {
                self.view = Some((view.id, view.surface.clone(), thread));
            }
        }
        match event {
            UiEvent::Timer(_) => {
                self.timer = false;
                self.run_pending();
            }
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&key),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, _)) => self.finished(&id),
            HostEvent::ThreadItemsChanged((thread, _)) | HostEvent::TurnFinished(thread) => {
                if let Some(state) = self.threads.get_mut(&thread) {
                    state.dirty = true;
                    self.settle();
                }
            }
            // The user answered whether we may run programs.
            HostEvent::PluginsChanged if self.waiting => {
                self.waiting = false;
                for state in self.threads.values_mut() {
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
    /// Follow this thread: scan it soon if it hasn't been.
    fn track(&mut self, thread: &str) {
        let state = self.threads.entry(thread.to_owned()).or_default();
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

    /// Scan the threads that changed, and load the diffs asked for.
    fn run_pending(&mut self) {
        let due: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, s)| s.dirty && !s.running)
            .map(|(t, _)| t.clone())
            .collect();
        for thread in due {
            self.scan(&thread);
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

    fn scan(&mut self, thread: &str) {
        self.read_edits(thread);
        let Some(location) = host::thread_location(thread) else {
            self.threads.remove(thread);
            return;
        };
        let Some(state) = self.threads.get_mut(thread) else { return };
        state.dirty = false;
        let mut args =
            vec!["sh".to_owned(), "-c".to_owned(), git::SCAN.to_owned(), "sh".to_owned()];
        args.extend(state.edited.iter().cloned());
        match self.spawn(args, &location.dir, Job::Scan(thread.to_owned())) {
            Ok(()) => {
                if let Some(state) = self.threads.get_mut(thread) {
                    state.running = true;
                }
            }
            Err(err) => {
                if let Some(state) = self.threads.get_mut(thread) {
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
        let Some(state) = self.threads.get_mut(thread) else { return };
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
        let Some(Scanned::Ready(scan)) = self.threads.get(thread).and_then(|s| s.scan.as_ref())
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
                let Some(state) = self.threads.get_mut(&thread) else { return };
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
                host::request_render();
            }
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

    /// Ask for a file's diff (loaded on the next timer, if it isn't).
    fn want_diff(&mut self, thread: &str, path: &str) {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.diffs.entry((thread.to_owned(), path.to_owned()))
        {
            entry.insert(DiffState::Loading);
            self.settle_in(0);
        }
    }

    /// Name the open diff views in the catalog (their panes' titles).
    fn publish(&mut self) {
        let mut shown: Vec<(String, String)> = self
            .threads
            .iter()
            .filter_map(|(t, s)| Some((t.clone(), s.selected.clone()?)))
            .collect();
        shown.sort();
        if shown == self.published {
            return;
        }
        let entries: Vec<CatalogEntry> = shown
            .iter()
            .map(|(thread, path)| CatalogEntry {
                reference: Ref::new(ID, thread.clone()).as_string(),
                title: format!("Diff · {}", file_name(path)),
                icon: Some("pencil".into()),
                detail: host::thread(thread).and_then(|t| t.title),
                busy: false,
                status: None,
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = shown;
    }
}

// ---- Picking and keys --------------------------------------------------------------

impl Changes {
    fn files(&self, thread: &str) -> &[git::FileChange] {
        match self.threads.get(thread).and_then(|s| s.scan.as_ref()) {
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
        let picked = self.threads.get(thread).and_then(|s| s.selected.as_ref());
        picked
            .and_then(|p| files.iter().position(|f| &f.path == p))
            .or_else(|| self.order(thread).first().copied())
    }

    /// The file `step` places from the picked one in the list's order, and
    /// the row that shows it in the section (folder headings count).
    fn neighbour(&self, thread: &str, step: isize) -> Option<(usize, u32)> {
        let here = self.selected(thread)?;
        let order = self.order(thread);
        let at = order.iter().position(|&ix| ix == here)?;
        let next = at.checked_add_signed(step).filter(|at| *at < order.len())?;
        Some((order[next], self.row_of(thread, &order, next)))
    }

    /// The section's row showing the `at`-th file shown: after the summary
    /// line and, when grouped, the headings of its folder and those above.
    fn row_of(&self, thread: &str, order: &[usize], at: usize) -> u32 {
        let files = self.files(thread);
        let headings = if self.grouped {
            let dir = |i: usize| split_path(&files[order[i]].path).0;
            1 + (1..=at).filter(|&i| dir(i) != dir(i - 1)).count()
        } else {
            0
        };
        u32::try_from(1 + headings + at).unwrap_or(u32::MAX)
    }

    fn set_grouped(&mut self, on: bool) {
        self.grouped = on;
        host::kv_set(GROUPED_KEY, on.then_some("on"));
        if let Some((_, _, thread)) = &self.view
            && let Some((_, row)) = self.neighbour(thread, 0)
        {
            host::scroll_to_child(ROWS, row);
        }
        host::request_render();
    }

    /// Pick a file, and load its diff now if it isn't (a click or a key,
    /// not `render`).
    fn select(&mut self, thread: &str, ix: usize) {
        let Some(path) = self.files(thread).get(ix).map(|f| f.path.clone()) else { return };
        if let Some(state) = self.threads.get_mut(thread) {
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
            self.threads.get(thread).and_then(|s| s.scan.as_ref()),
            Some(Scanned::Ready(_))
        );
        match self.files(thread).iter().position(|f| f.path == rel) {
            Some(ix) => self.select(thread, ix),
            None if scanned => return Err(format!("{rel} has no changes in this thread.")),
            None => {
                if let Some(state) = self.threads.get_mut(thread) {
                    state.selected = Some(rel.to_owned());
                }
            }
        }
        self.show_view(thread);
        Ok(format!("Showing the diff of {rel}."))
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "focus" => {
                if let Ok(view) = arg.parse() {
                    host::focus_view_itself(view);
                }
            }
            "refresh" => {
                if let Some(state) = self.threads.get_mut(arg) {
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
                if let Some((thread, ix)) = arg.split_once('|')
                    && let Ok(ix) = ix.parse()
                {
                    self.select(thread, ix);
                    self.open(thread);
                }
            }
            // "step:<thread>|<±1>": the diff view's previous/next file.
            "step" => {
                if let Some((thread, step)) = arg.split_once('|')
                    && let Ok(step) = step.parse::<isize>()
                {
                    self.step(thread, step);
                }
            }
            "open-file" => {
                host::open(&Ref::file(arg.to_owned()).as_string(), Placement::Beside);
            }
            "group" => self.set_grouped(!self.grouped),
            _ => {}
        }
    }

    fn step(&mut self, thread: &str, step: isize) {
        if let Some((next, row)) = self.neighbour(thread, step) {
            self.select(thread, next);
            host::scroll_to_child(ROWS, row);
            self.publish();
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

    fn key(&mut self, key: &str) {
        let Some((name, ..)) =
            KEYS.iter().find(|(name, ..)| self.keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        let Some((_, surface, thread)) = self.view.clone() else { return };
        match (*name, surface.as_str()) {
            ("refresh", _) => self.action(&format!("refresh:{thread}")),
            ("next-file", _) | ("next", DIFF) => self.step(&thread, 1),
            ("prev-file", _) | ("prev", DIFF) => self.step(&thread, -1),
            ("next", _) => self.move_selection(&thread, 1),
            ("prev", _) => self.move_selection(&thread, -1),
            ("open", _) => self.open(&thread),
            ("group", _) => self.set_grouped(!self.grouped),
            _ => {}
        }
    }

    /// The section's highlight, without loading a diff.
    fn move_selection(&mut self, thread: &str, step: isize) {
        let Some((next, row)) = self.neighbour(thread, step) else { return };
        let path = self.files(thread)[next].path.clone();
        if let Some(state) = self.threads.get_mut(thread) {
            state.selected = Some(path);
        }
        host::scroll_to_child(ROWS, row);
    }
}

// ---- Views ---------------------------------------------------------------------------

impl Changes {
    /// For the conversation's header: how many files, and lines in and out.
    fn summary(&self, thread: &str) -> El {
        let Some(Scanned::Ready(scan)) = self.threads.get(thread).and_then(|s| s.scan.as_ref())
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

    fn section(&mut self, view: &ViewInfo, thread: &str) -> El {
        self.sync_keys();
        let state = self.threads.get(thread);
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
            Some(Scanned::Ready(scan)) if scan.files.is_empty() => vec![message(
                "No changes yet.",
                Some(match scan.mode {
                    Mode::Branch => "Files this branch changes show up here.",
                    Mode::Edited => {
                        "Files this thread edits show up here, until they're committed."
                    }
                }),
            )],
            Some(Scanned::Ready(scan)) => {
                let selected = self.selected(thread);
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
                let mut per_folder: HashMap<&str, usize> = HashMap::new();
                if self.grouped {
                    for f in &scan.files {
                        *per_folder.entry(split_path(&f.path).0).or_default() += 1;
                    }
                }
                let mut folder = None;
                for ix in self.order(thread) {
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
                    rows.push(file_row(thread, ix, file, Some(ix) == selected, self.grouped));
                }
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
                    ),
            )
    }

    fn diff_view(&mut self, view: &ViewInfo, thread: &str) -> El {
        self.sync_keys();
        let files = self.files(thread);
        let Some(ix) = self.selected(thread) else {
            return message(
                "Nothing to show.",
                Some("Pick a file in the conversation's drawer, under Changes."),
            );
        };
        let file = files[ix].clone();
        let count = files.len();
        let at = self.order(thread).iter().position(|&i| i == ix).unwrap_or(ix);
        let top = match self.threads.get(thread).and_then(|s| s.scan.as_ref()) {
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
                    .child(div().flex_1().min_h_0().child(list(
                        format!("diff:{thread}"),
                        keys,
                        false,
                    )))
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
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

/// "on <branch> since it left main" or "edits not committed yet".
fn what_it_is(scan: &Scan) -> String {
    match scan.mode {
        Mode::Branch => format!("since the branch left {}", scan.base_name),
        Mode::Edited => "this thread's edits, not committed yet".to_owned(),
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

/// A file's row; `grouped` leaves its folder to the heading above.
fn file_row(thread: &str, ix: usize, file: &git::FileChange, selected: bool, grouped: bool) -> El {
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
        .on_click(action("file", format!("{thread}|{ix}")))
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
