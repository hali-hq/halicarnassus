//! A repository's history in a pane (`hal.git-history:<folder>`): its
//! commits as a graph on one side, and on the other the picked commit's
//! message, the files it changed and the diff of the file picked there.
//!
//! *Git history* (⌥⌘G, ⌘K, or a new pane's launcher `hal.git-history:new`)
//! opens it for the workspace you're in: the thread it shows, else the
//! project it's tagged with (see `hal_sdk::workspace`), and
//! `hal call git-history open [folder] [commit]` for Claude. git does the
//! work (see [`git`]), run as the user, so it needs the "process"
//! capability. Commits load a page at a time as you near the end of the
//! list; the graph's lanes are worked out as they arrive (see [`graph`]).
//! Everything has a key (`KEYS`, rebindable); `/` searches messages
//! (`author:` for authors), `a` shows every branch or just HEAD's history.
//! The list is read again when the host says the repository's state moved
//! (`git-changed`: a commit, checkout, rebase or branch moving, by a thread
//! or anyone); the host says that for folders it indexes, so a history has
//! it index its folder.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
};

use hal_sdk::{
    interests::{self, Interest, Topic},
    process::{self, Output, Spawn},
    util::short_age,
    *,
};

mod git;
mod graph;

use git::{Commit, Detail, DiffLine, FileChange, LineKind, Query, RefName};
use graph::{Lanes, Row};

const ID: &str = "hal.git-history";
/// The launcher's id (`hal.git-history:new`): a new pane's picker and ⌘K
/// list it; a pane asked to show it shows the history of the workspace you're in.
const LAUNCHER: &str = "new";
/// Its title, the command's too, so ⌘K lists them as one row.
const TITLE: &str = "Git history";
const HISTORY: &str = "history";
const SEARCH: &str = "search";
/// The commit's info, a scrolling box (for `scroll_to_child`).
const INFO: &str = "info";
/// Commits read first, then per page.
const FIRST_PAGE: usize = 400;
const PAGE: usize = 2000;
/// Commits read again at most when the list is refreshed (after a turn):
/// well under the host's 4 MB of a process's output, which a list scrolled
/// deep into a big history would overrun.
/// (A record is about 250 bytes.)
const MAX_REFRESH: usize = 12_000;

/// How many commits a refresh reads: what's loaded, and at least through
/// the picked one (so it stays in the list), within [`MAX_REFRESH`].
fn refresh_count(loaded: usize, picked: Option<usize>) -> usize {
    let through_pick = picked.map_or(0, |ix| ix + NEAR_END);
    loaded.max(through_pick).clamp(FIRST_PAGE, MAX_REFRESH)
}
/// The next page loads when the picked or drawn rows come this close to the end.
const NEAR_END: usize = 100;
const MAX_DIFF_LINES: usize = 20_000;
/// A row of the list, and a lane of its graph.
const ROW_H: f32 = 26.;
const LANE_W: f32 = 12.;
/// Lanes drawn at most; more are cut off.
const MAX_LANES: usize = 12;
/// Rows a page up/down moves.
const PAGE_ROWS: usize = 20;
/// The commit's details load once the pick rests this long (holding j).
const DETAIL_MS: u32 = 120;
/// Set while every branch is shown.
const ALL_KEY: &str = "all-branches";
/// Cached commits' details and diffs at most, before the rest are dropped.
const MAX_CACHED: usize = 200;
/// In the saved state, beside the picked commit per repository: the splits.
const SPLIT_KEY: &str = "split";
const DETAIL_SPLIT_KEY: &str = "detail-split";

/// Saved split sizes, if `value` is some.
fn split_sizes(value: &json::Value) -> Option<Vec<f32>> {
    let sizes: Vec<f32> =
        value.as_array()?.iter().filter_map(|v| Some(v.as_f64()? as f32)).collect();
    (sizes.len() >= 2 && sizes.iter().all(|s| s.is_finite() && *s > 0.)).then_some(sizes)
}

/// Keys taken while a history view has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 14] = [
    ("next", "History: Next commit", &["down", "j"]),
    ("prev", "History: Previous commit", &["up", "k"]),
    ("page-down", "History: Down a page of commits", &["pagedown"]),
    ("page-up", "History: Up a page of commits", &["pageup"]),
    ("first", "History: Newest commit", &["home"]),
    ("last", "History: Oldest commit read so far", &["end"]),
    ("next-file", "History: The commit's next file", &["]", "l"]),
    ("prev-file", "History: The commit's previous file", &["[", "h"]),
    ("parent", "History: Go to the commit's parent", &["p"]),
    ("search", "History: Search commit messages", &["/"]),
    ("all", "History: Every branch, or just HEAD's history", &["a"]),
    ("refresh", "History: Ask git again", &["r"]),
    ("copy", "History: Copy the commit's hash", &["y"]),
    ("mention", "History: Mention the commit in the composer", &["m"]),
];

enum Loaded<T> {
    Loading,
    Failed(String),
    Ready(T),
}

struct Diff {
    lines: Vec<DiffLine>,
    /// Names the diff's list and its rows.
    rev: u64,
    /// Lines were left out ([`MAX_DIFF_LINES`], or git's output was cut).
    cut: bool,
}

/// The list's row keys as last drawn, kept so a render doesn't format one
/// per loaded commit.
#[derive(Default)]
struct RowKeys {
    generation: u64,
    selected: Option<usize>,
    keys: Vec<String>,
}

/// A row of the commit list: `<generation>#<index>`, with `*` when picked
/// (so the old and the new pick draw again).
fn row_key(generation: u64, ix: usize, selected: bool) -> String {
    format!("{generation}#{ix}{}", if selected { "*" } else { "" })
}

/// One repository's history, shared by the views that show it.
#[derive(Default)]
struct Repo {
    query: Query,
    commits: Vec<Commit>,
    row_keys: RefCell<RowKeys>,
    rows: Vec<Row>,
    lanes: Lanes,
    index: HashMap<String, usize>,
    /// The widest row of the graph, in lanes.
    widest: usize,
    /// Bumped when the list is replaced: answers to older runs are
    /// dropped, and every row draws again.
    generation: u64,
    /// The log run going, if any.
    loading: Option<String>,
    /// Read from the start again (picked up by the timer).
    stale: bool,
    /// Asked the host to index its folder (`search_files`), so it says
    /// `git-changed` when the repository's state moves.
    indexed: bool,
    /// Wants the next page.
    more: bool,
    /// The pick was in the list before a refresh: page on until it is again
    /// (it may lie past what a refresh reads).
    refind: bool,
    /// git gave fewer commits than asked: there are no more.
    done: bool,
    /// What git said when the last run failed.
    error: Option<String>,
    /// A run has finished since the query last changed.
    read: bool,
    /// The branch HEAD is on ("HEAD" when detached), from the last full list.
    head: Option<String>,
    /// The picked commit; it may not be in the list (opened by hash).
    selected: Option<String>,
    /// A view has drawn it: until then it isn't dropped for not being shown.
    drawn: bool,
    details: HashMap<String, Loaded<Detail>>,
    /// The file picked per commit.
    files: HashMap<String, usize>,
    /// (commit, file) → its diff.
    diffs: HashMap<(String, usize), Loaded<Diff>>,
}

impl Repo {
    fn new(all: bool) -> Self {
        Repo { query: Query { all, search: String::new() }, stale: true, ..Repo::default() }
    }

    fn selected_ix(&self) -> Option<usize> {
        self.selected.as_ref().and_then(|h| self.index.get(h).copied())
    }

    fn detail(&self, hash: &str) -> Option<&Detail> {
        match self.details.get(hash) {
            Some(Loaded::Ready(d)) => Some(d),
            _ => None,
        }
    }

    /// The picked file of the picked commit, if its details are in.
    fn picked_file(&self) -> Option<(String, usize)> {
        let hash = self.selected.clone()?;
        let detail = self.detail(&hash)?;
        if detail.files.is_empty() {
            return None;
        }
        let ix = self.files.get(&hash).copied().unwrap_or(0).min(detail.files.len() - 1);
        Some((hash, ix))
    }

    /// The list's row keys: what changed since the last call is redone.
    fn row_keys(&self) -> Vec<String> {
        let selected = self.selected_ix();
        let generation = self.generation;
        let mut cache = self.row_keys.borrow_mut();
        if cache.generation != generation || cache.keys.len() > self.commits.len() {
            *cache = RowKeys { generation, selected: None, keys: Vec::new() };
        }
        if cache.selected != selected {
            for ix in [cache.selected, selected].into_iter().flatten() {
                if let Some(key) = cache.keys.get_mut(ix) {
                    *key = row_key(generation, ix, Some(ix) == selected);
                }
            }
            cache.selected = selected;
        }
        for ix in cache.keys.len()..self.commits.len() {
            cache.keys.push(row_key(generation, ix, Some(ix) == selected));
        }
        cache.keys.clone()
    }

    /// Start over: the list is read again from the first commit.
    fn restart(&mut self) {
        self.stale = true;
        self.more = false;
    }

    /// Take git's answer: a page of commits from `skip`.
    fn take(&mut self, skip: usize, asked: usize, commits: Vec<Commit>) {
        if skip == 0 {
            self.commits.clear();
            self.rows.clear();
            self.index.clear();
            self.lanes = Lanes::default();
            self.widest = 0;
            self.generation += 1;
        }
        self.done = commits.len() < asked;
        for commit in commits {
            let row = self.lanes.next(&commit.hash, &commit.parents);
            self.widest = self.widest.max(row.width());
            self.index.insert(commit.hash.clone(), self.commits.len());
            self.commits.push(commit);
            self.rows.push(row);
        }
        // A search keeps to its results; otherwise a commit opened by hash
        // stays picked even when it isn't in the list.
        let lost = self.selected.as_ref().is_some_and(|h| !self.index.contains_key(h));
        if self.selected.is_none() || (lost && self.query.searching() && skip == 0) {
            self.selected = self.commits.first().map(|c| c.hash.clone());
        }
        // Read again, the pick isn't in the list yet: the next page.
        self.refind &= lost && !self.done;
        if self.refind {
            self.more = true;
        }
        if skip == 0 && !self.query.searching() {
            self.head = self.find_head();
        }
        self.error = None;
        self.read = true;
    }

    /// Drop cached details and diffs once there are many.
    fn trim(&mut self) {
        let keep = self.selected.clone().unwrap_or_default();
        if self.details.len() > MAX_CACHED {
            self.details.retain(|h, _| *h == keep);
        }
        if self.diffs.len() > MAX_CACHED {
            self.diffs.retain(|(h, _), _| *h == keep);
        }
    }

    /// The branch HEAD is on, or "HEAD" when it's detached.
    fn find_head(&self) -> Option<String> {
        self.commits.iter().take(PAGE).flat_map(|c| &c.refs).find_map(|r| match r {
            RefName::Branch(name, true) => Some(name.clone()),
            RefName::Head => Some("HEAD".into()),
            _ => None,
        })
    }
}

/// What a process of ours is for.
enum Job {
    Log { dir: String, generation: u64, skip: usize, asked: usize },
    Detail { dir: String, hash: String },
    Diff { dir: String, hash: String, file: usize },
}

#[derive(Default)]
struct History {
    repos: HashMap<String, Repo>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A diff's rev → (repo, commit, file).
    revs: HashMap<u64, (String, String, usize)>,
    /// The work timer is pending.
    timer: bool,
    /// Spawning waits for the user to allow running programs.
    waiting: bool,
    /// Every branch, not just HEAD's history (for every repository).
    all: bool,
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The view that last handled an event: (view id, repository).
    view: Option<(u64, String)>,
    /// Give the next history view drawn the keyboard (just opened).
    focus_next: bool,
    /// Shares of the list and the commit, and of the commit's info and diff.
    split: Vec<f32>,
    detail_split: Vec<f32>,
    /// What the catalog lists now (`None` before the first publish).
    published: Option<Vec<String>>,
    /// Views asked to show the launcher: the repository each became ("" if
    /// there was no thread to take one from).
    launched: HashMap<u64, String>,
}

impl Plugin for History {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Git history")
            .description("A repository's commits as a graph, with each commit's message, files and diffs")
            .panel(HISTORY, "Git history")
            .viewer(ID, HISTORY)
            .command("open", TITLE, Some("alt-cmd-g"))
            .capability("process")
            .skill(
                "git-history",
                "Use to show the user a repository's git history, or one commit (its message, files and diffs), in the app.",
                SKILL,
            );
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        self.all = host::kv_get(ALL_KEY).is_some();
        self.split = vec![0.45, 0.55];
        self.detail_split = vec![0.4, 0.6];
        // The commit picked per repository, and the splits, kept over a reload.
        if let Some(json::Value::Object(picked)) = previous.as_deref().and_then(json::Value::parse)
        {
            for (dir, hash) in picked {
                if let Some(sizes) = split_sizes(&hash) {
                    match dir.as_str() {
                        SPLIT_KEY => self.split = sizes,
                        DETAIL_SPLIT_KEY => self.detail_split = sizes,
                        _ => {}
                    }
                } else if let Some(hash) = hash.as_str() {
                    let mut repo = Repo::new(self.all);
                    repo.selected = Some(hash.to_owned());
                    self.repos.insert(dir, repo);
                }
            }
        }
        // Runs from before the reload: their answers would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        // The launcher, listed before any history is open.
        self.publish();
        self.declare();
    }

    fn save_state(&self) -> Option<String> {
        // Repositories by their (absolute) paths, so the splits' names can't
        // be taken for one; older builds skip what isn't a string.
        let mut state: BTreeMap<String, json::Value> = self
            .repos
            .iter()
            .filter_map(|(dir, r)| Some((dir.clone(), json::Value::String(r.selected.clone()?))))
            .collect();
        for (key, sizes) in [(SPLIT_KEY, &self.split), (DETAIL_SPLIT_KEY, &self.detail_split)] {
            let sizes = sizes.iter().map(|&s| json::Value::Number(f64::from(s))).collect();
            state.insert(key.to_owned(), json::Value::Array(sizes));
        }
        Some(json::Value::Object(state).to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if is_launcher(view) && !self.launched.contains_key(&view.id) {
            self.launch(view.id);
        }
        let Some(dir) = self.repo_of(view) else {
            return message(
                "No thread to show the history of.",
                Some(
                    "Git history shows the repository of the thread this workspace shows, or of its project: \
                     open a thread here or tag the workspace with a project, then open it again (⌥⌘G).",
                ),
            );
        };
        self.sync_keys();
        if self.focus_next {
            self.focus_next = false;
            host::focus_view_itself(view.id);
        }
        if !self.repos.contains_key(&dir) {
            self.repos.insert(dir.clone(), Repo::new(self.all));
            self.publish();
        }
        if let Some(repo) = self.repos.get_mut(&dir) {
            repo.drawn = true;
            let index = !std::mem::replace(&mut repo.indexed, true);
            if repo.stale && repo.loading.is_none() {
                self.kick(0);
            }
            // The list isn't wanted, only `git-changed` for the folder.
            if index {
                host::search_files(&dir, "", 1);
                self.declare();
            }
        }
        self.history(view, &dir)
    }

    fn render_item(&mut self, view: &ViewInfo, list: &str, key: &str) -> El {
        if let Some(dir) = list.strip_prefix("log:") {
            return self.commit_row(view, dir, key);
        }
        let Some((rev, ix)) = key.split_once('#') else { return div() };
        let (Ok(rev), Ok(ix)) = (rev.parse::<u64>(), ix.parse::<usize>()) else { return div() };
        let Some((dir, hash, file)) = self.revs.get(&rev) else { return div() };
        let diff = self.repos.get(dir).and_then(|r| r.diffs.get(&(hash.clone(), *file)));
        match diff {
            Some(Loaded::Ready(diff)) => diff.lines.get(ix).map_or_else(div, diff_row),
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view
            && let Some(dir) = self.repo_of(view)
        {
            self.view = Some((view.id, dir));
        }
        match event {
            UiEvent::Timer(_) => {
                self.timer = false;
                self.run_pending();
            }
            UiEvent::Command(command) if command == "open" => match active_repo() {
                Some(dir) => self.open(&dir, None),
                None => notify_info(
                    "No thread to show the history of",
                    "Git history shows the repository of the thread this workspace shows, or of its project.",
                ),
            },
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&key),
            // In the search box: ↩ searches and hands the keyboard back,
            // Esc hands it back (and clears an empty search), ↑↓ pick commits.
            UiEvent::InputKey((input, key)) if input.id == SEARCH => {
                let Some((_, dir)) = self.view.clone() else { return };
                match key.as_str() {
                    "enter" => {
                        self.search(&dir, input.text.trim());
                        self.focus_view();
                    }
                    "escape" => {
                        if input.text.is_empty() {
                            self.search(&dir, "");
                        }
                        self.focus_view();
                    }
                    "down" => self.step(&dir, 1),
                    "up" => self.step(&dir, -1),
                    _ => {}
                }
            }
            UiEvent::SplitResized((id, sizes)) => match id.as_str() {
                "split" => self.split = sizes,
                "detail-split" => self.detail_split = sizes,
                _ => {}
            },
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, code)) => self.finished(&id, code),
            // A commit, checkout, rebase or branch moving, by a thread or
            // anyone: read it again, now if it's on screen, else once it's
            // drawn.
            HostEvent::GitChanged(dir) => {
                if let Some(repo) = self.repos.get_mut(&dir) {
                    repo.restart();
                    if shown(&Ref::new(ID, dir).as_string()) {
                        self.kick(0);
                    }
                }
            }
            // The user answered whether we may run programs.
            HostEvent::PluginsChanged if self.waiting => {
                self.waiting = false;
                for repo in self.repos.values_mut() {
                    repo.restart();
                }
                self.kick(0);
            }
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            HostEvent::ViewsChanged => self.forget_closed(),
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        match method {
            "open" => {
                let dir = args
                    .first()
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| caller.cwd.clone());
                let dir = if dir.starts_with('/') {
                    dir
                } else {
                    format!("{}/{dir}", caller.cwd.trim_end_matches('/'))
                };
                let commit = args.get(1).cloned();
                if commit.as_ref().is_some_and(|c| c.is_empty() || c.starts_with('-')) {
                    return Err(
                        "The commit should be a hash (full or short) or a branch or tag name."
                            .into(),
                    );
                }
                self.open(&dir, commit.clone());
                Ok(match commit {
                    Some(c) => format!("Showing commit {c} in the history of {dir}."),
                    None => format!("Showing the history of {dir}."),
                })
            }
            _ => Err(format!(
                "Git history has no method \"{method}\"; it has open [folder] [commit]."
            )),
        }
    }
}

const SKILL: &str = "\
`hal call git-history open [folder] [commit]` opens the git history of `folder` (default: \
the thread's folder; relative paths are from it) in a pane of the app: the commit graph, \
and the picked commit's message, files and diffs. With `commit` (a hash, full or short), \
that commit is picked and shown. Use it when the user asks to see the history or a commit; \
it doesn't print anything back for you to read (use git for that).";

/// Whether a view was asked to show the launcher.
fn is_launcher(view: &ViewInfo) -> bool {
    Ref::of(view).is_some_and(|r| r.id_of(ID) == Some(LAUNCHER))
}

/// The repository of the workspace you're in: its thread's checkout's top
/// folder, else its project's folder. Never another workspace's thread.
fn active_repo() -> Option<String> {
    workspace::here().or_active_thread().folder()
}

fn notify_info(title: &str, body: &str) {
    let spec = NotificationSpec {
        key: format!("{ID}:info"),
        kind: "info".into(),
        title: title.into(),
        body: Some(body.into()),
        ..Default::default()
    };
    // Only fails when too many come at once; this one isn't needed then.
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't notify “{title}”: {err}"));
    }
}

// ---- Running git ------------------------------------------------------------------

impl History {
    /// The repository a view shows: its reference's id, or for the
    /// launcher, the repository it became.
    fn repo_of(&self, view: &ViewInfo) -> Option<String> {
        if is_launcher(view) {
            return self.launched.get(&view.id).filter(|d| !d.is_empty()).cloned();
        }
        Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)).filter(|d| !d.is_empty())
    }

    /// View `view` shows the launcher: have its pane show the history of
    /// the workspace you're in instead (once per view).
    fn launch(&mut self, view: u64) {
        let dir = active_repo().unwrap_or_default();
        if !dir.is_empty() {
            let launcher = Ref::new(ID, LAUNCHER).as_string();
            let history = Ref::new(ID, dir.clone()).as_string();
            host::call_plugin("hal.layouts", "show-instead", &[launcher, history]);
            self.focus_next = true;
        }
        self.launched.insert(view, dir);
    }

    fn kick(&mut self, ms: u32) {
        if !self.timer {
            self.timer = true;
            host::set_timer(ms, "work");
        }
    }

    /// Show a repository's history, and pick a commit in it.
    fn open(&mut self, dir: &str, commit: Option<String>) {
        let all = self.all;
        let repo = self.repos.entry(dir.to_owned()).or_insert_with(|| Repo::new(all));
        if let Some(commit) = commit {
            // A short hash is made full once it's found in the list.
            let found =
                repo.commits.iter().find(|c| c.hash.starts_with(&commit)).map(|c| c.hash.clone());
            repo.selected = Some(found.unwrap_or(commit));
            if let Some(ix) = repo.selected_ix() {
                host::scroll_to_child(&log_list(dir), ix as u32);
            }
            self.kick(0);
        }
        self.focus_next = true;
        host::open(&Ref::new(ID, dir.to_owned()).as_string(), Placement::Auto);
        self.publish();
        host::request_render();
    }

    /// Read what's due: lists to read, pages to add, the picked commit's
    /// details and its picked file's diff.
    fn run_pending(&mut self) {
        let dirs: Vec<String> = self.repos.keys().cloned().collect();
        for dir in dirs {
            self.run_log(&dir);
            self.run_detail(&dir);
        }
    }

    fn run_log(&mut self, dir: &str) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        let (skip, asked) = if repo.stale {
            // Again from the start: kill a page still coming.
            if let Some(id) = repo.loading.take() {
                process::kill(&id);
                process::forget(&id);
                self.jobs.remove(&id);
            }
            repo.stale = false;
            repo.more = false;
            repo.generation += 1;
            let picked = repo.selected_ix();
            repo.refind = picked.is_some() && !repo.query.searching();
            (0, refresh_count(repo.commits.len(), picked))
        } else if repo.more && !repo.done && repo.loading.is_none() {
            repo.more = false;
            (repo.commits.len(), PAGE)
        } else {
            return;
        };
        let args = git::log_args(&repo.query, skip, asked);
        let generation = repo.generation;
        let job = Job::Log { dir: dir.to_owned(), generation, skip, asked };
        match self.spawn(args, dir, job) {
            Ok(id) => {
                if let Some(repo) = self.repos.get_mut(dir) {
                    repo.loading = Some(id);
                }
            }
            Err(err) => {
                if let Some(repo) = self.repos.get_mut(dir) {
                    if self.waiting {
                        repo.stale = true;
                    } else {
                        repo.error = Some(err);
                        repo.read = true;
                    }
                }
            }
        }
        host::request_render();
    }

    fn run_detail(&mut self, dir: &str) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        let Some(hash) = repo.selected.clone() else { return };
        if !repo.details.contains_key(&hash) {
            repo.trim();
            repo.details.insert(hash.clone(), Loaded::Loading);
            let args = vec![
                "sh".to_owned(),
                "-c".to_owned(),
                git::DETAIL.to_owned(),
                "sh".to_owned(),
                hash.clone(),
            ];
            let job = Job::Detail { dir: dir.to_owned(), hash: hash.clone() };
            if let Err(err) = self.spawn(args, dir, job)
                && let Some(repo) = self.repos.get_mut(dir)
            {
                if self.waiting {
                    repo.details.remove(&hash);
                } else {
                    repo.details.insert(hash, Loaded::Failed(err));
                }
            }
            return;
        }
        let Some((hash, file)) = repo.picked_file() else { return };
        let key = (hash.clone(), file);
        if repo.diffs.contains_key(&key) {
            return;
        }
        let Some(detail) = repo.detail(&hash) else { return };
        let change = &detail.files[file];
        let args = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            git::DIFF.to_owned(),
            "sh".to_owned(),
            detail.base.clone(),
            hash.clone(),
            change.path.clone(),
            change.from.clone().unwrap_or_default(),
            git::DIFF_BYTES.to_string(),
        ];
        repo.diffs.insert(key.clone(), Loaded::Loading);
        let job = Job::Diff { dir: dir.to_owned(), hash, file };
        if let Err(err) = self.spawn(args, dir, job)
            && let Some(repo) = self.repos.get_mut(dir)
        {
            if self.waiting {
                repo.diffs.remove(&key);
            } else {
                repo.diffs.insert(key, Loaded::Failed(err));
            }
        }
    }

    fn spawn(&mut self, args: Vec<String>, cwd: &str, job: Job) -> Result<String, String> {
        self.next += 1;
        let id = format!("git-{}", self.next);
        match Spawn::new(args).cwd(cwd).start(&id) {
            Ok(()) => {
                self.jobs.insert(id.clone(), job);
                Ok(id)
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

    /// One of our processes exited: read what it said.
    fn finished(&mut self, id: &str, code: Option<i32>) {
        let Some(job) = self.jobs.remove(id) else { return };
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        // The host keeps a process's last 4 MB: past that, the start (and the
        // first record) is gone, so what's left can't be read.
        let cut = output.missed > 0;
        let ok = code == Some(0) && !cut;
        let failure = |out: &str| {
            if cut { "git said more than the app can read.".to_owned() } else { git::failure(out) }
        };
        match job {
            Job::Log { dir, generation, skip, asked } => {
                let Some(repo) = self.repos.get_mut(&dir) else { return };
                if repo.loading.as_deref() == Some(id) {
                    repo.loading = None;
                }
                if repo.generation != generation {
                    return;
                }
                if ok {
                    repo.take(skip, asked, git::parse_log(&out));
                    if let Some(ix) = repo.selected_ix() {
                        host::scroll_to_child(&log_list(&dir), ix as u32);
                    }
                } else {
                    repo.error = Some(failure(&out));
                    repo.read = true;
                    repo.done = true;
                }
                self.kick(0);
            }
            Job::Detail { dir, hash } => {
                let Some(repo) = self.repos.get_mut(&dir) else { return };
                let detail = if ok { git::parse_detail(&out) } else { None };
                let state = match detail {
                    Some(detail) if detail.hash != hash => {
                        // Opened by a short hash or a name: from now on it's known by its full hash.
                        let full = detail.hash.clone();
                        repo.details.remove(&hash);
                        if repo.selected.as_ref() == Some(&hash) {
                            repo.selected = Some(full.clone());
                            if let Some(&ix) = repo.index.get(&full) {
                                host::scroll_to_child(&log_list(&dir), ix as u32);
                            }
                        }
                        repo.details.insert(full, Loaded::Ready(detail));
                        self.kick(0);
                        host::request_render();
                        return;
                    }
                    Some(detail) => Loaded::Ready(detail),
                    None if ok => Loaded::Failed("git's answer made no sense.".into()),
                    None => Loaded::Failed(failure(&out)),
                };
                repo.details.insert(hash, state);
                self.kick(0);
            }
            Job::Diff { dir, hash, file } => {
                let Some(repo) = self.repos.get_mut(&dir) else { return };
                let mut lines = git::parse_diff(&out);
                let cut = lines.len() > MAX_DIFF_LINES || out.len() >= git::DIFF_BYTES;
                lines.truncate(MAX_DIFF_LINES);
                // The script's status is `head`'s: git's failure shows only in what it said.
                let ok = ok && !(lines.is_empty() && out.contains("fatal:"));
                self.next += 1;
                let rev = self.next;
                let key = (hash, file);
                if let Some(Loaded::Ready(old)) = repo.diffs.get(&key) {
                    self.revs.remove(&old.rev);
                }
                let state = if ok {
                    Loaded::Ready(Diff { lines, rev, cut })
                } else {
                    Loaded::Failed(git::failure(&out))
                };
                self.revs.insert(rev, (dir, key.0.clone(), key.1));
                repo.diffs.insert(key, state);
            }
        }
        // Diffs dropped from the cache leave their revs behind.
        if self.revs.len() > MAX_CACHED * 2 {
            let live: HashSet<u64> = self
                .repos
                .values()
                .flat_map(|r| r.diffs.values())
                .filter_map(|d| match d {
                    Loaded::Ready(d) => Some(d.rev),
                    _ => None,
                })
                .collect();
            self.revs.retain(|rev, _| live.contains(rev));
        }
        host::request_render();
    }

    /// Stop following repositories no pane shows any more.
    fn forget_closed(&mut self) {
        let views = host::views();
        self.launched.retain(|id, _| views.iter().any(|v| v.id == *id));
        let offscreen = host::offscreen();
        let before = self.repos.len();
        self.repos.retain(|dir, repo| {
            let reference = Ref::new(ID, dir.clone()).as_string();
            !repo.drawn || shown(&reference) || offscreen.contains(&reference)
        });
        if self.repos.len() != before {
            self.publish();
            self.declare();
        }
    }

    /// Say what we care about (`subscribe`); cheap when it's the same as
    /// last time.
    fn declare(&self) {
        let mut wanted = vec![
            // A launcher shows the repository of the thread you're in.
            Interest::all(Topic::Threads),
            // Histories closed (`ViewsChanged`), and the workspace you're in.
            Interest::all(Topic::Views),
            // The user letting us run git (`PluginsChanged`, while `waiting`).
            Interest::all(Topic::Plugins),
            // Rebound keys (`KeybindingsChanged`).
            Interest::all(Topic::Keybindings),
        ];
        // The repositories shown moving (`GitChanged`).
        if self.repos.values().any(|r| r.indexed) {
            wanted.push(Interest::all(Topic::Files));
        }
        interests::subscribe(&wanted);
    }

    /// Name the open histories in the catalog (their panes' titles).
    fn publish(&mut self) {
        let mut dirs: Vec<String> = self.repos.keys().cloned().collect();
        dirs.sort();
        if self.published.as_ref() == Some(&dirs) {
            return;
        }
        let launcher = CatalogEntry {
            reference: Ref::new(ID, LAUNCHER).as_string(),
            title: TITLE.into(),
            icon: Some("git-branch".into()),
            detail: Some("The repository of the workspace you're in".into()),
            ..Default::default()
        };
        let entries: Vec<CatalogEntry> = std::iter::once(launcher)
            .chain(dirs.iter().map(|dir| CatalogEntry {
                reference: Ref::new(ID, dir.clone()).as_string(),
                title: format!("History · {}", file_name(dir)),
                icon: Some("git-branch".into()),
                detail: Some(dir.clone()),
                ..Default::default()
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(dirs);
    }
}

// ---- Picking and keys --------------------------------------------------------------

impl History {
    fn focus_view(&self) {
        if let Some((view, _)) = &self.view {
            host::focus_view_itself(*view);
        }
    }

    /// Pick the `ix`-th commit of the list.
    fn select(&mut self, dir: &str, ix: usize) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        let Some(commit) = repo.commits.get(ix) else { return };
        repo.selected = Some(commit.hash.clone());
        if ix + NEAR_END >= repo.commits.len() && !repo.done {
            repo.more = true;
        }
        host::scroll_to_child(&log_list(dir), ix as u32);
        self.kick(DETAIL_MS);
    }

    fn step(&mut self, dir: &str, step: isize) {
        let Some(repo) = self.repos.get(dir) else { return };
        let len = repo.commits.len();
        if len == 0 {
            return;
        }
        // Nothing picked in the list yet: any step picks the first commit.
        let next = match repo.selected_ix() {
            Some(here) => here.saturating_add_signed(step).min(len - 1),
            None => 0,
        };
        self.select(dir, next);
    }

    /// Pick the commit with this hash, if the list has it (a parent).
    fn go_to(&mut self, dir: &str, hash: &str) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        match repo.index.get(hash).copied() {
            Some(ix) => self.select(dir, ix),
            None => {
                repo.selected = Some(hash.to_owned());
                self.kick(0);
            }
        }
    }

    /// Pick the commit's `ix`-th file and show its diff.
    fn pick_file(&mut self, dir: &str, ix: usize) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        let Some(hash) = repo.selected.clone() else { return };
        let Some(count) = repo.detail(&hash).map(|d| d.files.len()) else { return };
        if ix >= count {
            return;
        }
        repo.files.insert(hash, ix);
        // The info box's children: the commit, the files' heading, then a row per file.
        host::scroll_to_child(INFO, (ix + 2) as u32);
        self.kick(0);
    }

    fn step_file(&mut self, dir: &str, step: isize) {
        let Some((_, file)) = self.repos.get(dir).and_then(Repo::picked_file) else { return };
        if let Some(ix) = file.checked_add_signed(step) {
            self.pick_file(dir, ix);
        }
    }

    fn search(&mut self, dir: &str, text: &str) {
        let Some(repo) = self.repos.get_mut(dir) else { return };
        if repo.query.search == text {
            return;
        }
        repo.query.search = text.to_owned();
        repo.restart();
        // Cleared by the ✕ or Esc; typed text is already there.
        if text.is_empty() {
            host::set_input_text(SEARCH, "");
        }
        self.kick(0);
    }

    fn set_all(&mut self, all: bool) {
        self.all = all;
        host::kv_set(ALL_KEY, all.then_some("on"));
        for repo in self.repos.values_mut() {
            repo.query.all = all;
            repo.restart();
        }
        self.kick(0);
    }

    fn picked_commit(&self, dir: &str) -> Option<(String, String)> {
        let repo = self.repos.get(dir)?;
        let hash = repo.selected.clone()?;
        let subject = match repo.index.get(&hash) {
            Some(&ix) => repo.commits[ix].subject.clone(),
            None => repo.detail(&hash).map(|d| d.subject.clone()).unwrap_or_default(),
        };
        Some((hash, subject))
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        // Most carry "<repo>|<what>".
        let (dir, what) = arg.rsplit_once('|').unwrap_or((arg, ""));
        // The file's whole path, which may have a `|` of its own.
        if name == "open-file" {
            host::open(&Ref::file(arg.to_owned()).as_string(), Placement::Beside);
            return;
        }
        match name {
            "focus" => {
                if let Ok(view) = arg.parse() {
                    host::focus_view_itself(view);
                }
            }
            "select" => {
                if let Ok(ix) = what.parse() {
                    self.select(dir, ix);
                }
            }
            "go" => self.go_to(dir, what),
            "file" => {
                if let Ok(ix) = what.parse() {
                    self.pick_file(dir, ix);
                }
            }
            "step-file" => {
                if let Ok(step) = what.parse() {
                    self.step_file(dir, step);
                }
            }
            "more" => {
                if let Some(repo) = self.repos.get_mut(dir) {
                    repo.more = true;
                    self.kick(0);
                }
            }
            "refresh" => {
                if let Some(repo) = self.repos.get_mut(dir) {
                    repo.restart();
                    // Errors may have been passing (a lock); details don't change.
                    repo.details.retain(|_, d| !matches!(d, Loaded::Failed(_)));
                    repo.diffs.retain(|_, d| !matches!(d, Loaded::Failed(_)));
                    self.kick(0);
                }
            }
            "all" => self.set_all(!self.all),
            "clear-search" => self.search(dir, ""),
            "copy" => copy_hash(what),
            _ => {}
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
        let Some((_, dir)) = self.view.clone() else { return };
        let page = PAGE_ROWS as isize;
        match *name {
            "next" => self.step(&dir, 1),
            "prev" => self.step(&dir, -1),
            "page-down" => self.step(&dir, page),
            "page-up" => self.step(&dir, -page),
            "first" => self.select(&dir, 0),
            "last" => {
                let len = self.repos.get(&dir).map_or(0, |r| r.commits.len());
                if len > 0 {
                    self.select(&dir, len - 1);
                }
            }
            "next-file" => self.step_file(&dir, 1),
            "prev-file" => self.step_file(&dir, -1),
            "parent" => {
                let parent = self.repos.get(&dir).and_then(|r| {
                    let hash = r.selected.as_ref()?;
                    match r.index.get(hash) {
                        Some(&ix) => r.commits[ix].parents.first().cloned(),
                        None => r.detail(hash)?.parents.first().cloned(),
                    }
                });
                if let Some(parent) = parent {
                    self.go_to(&dir, &parent);
                }
            }
            "search" => host::focus_input(SEARCH),
            "all" => self.set_all(!self.all),
            "refresh" => self.action(&action("refresh", format!("{dir}|"))),
            "copy" => {
                if let Some((hash, _)) = self.picked_commit(&dir) {
                    copy_hash(&hash);
                }
            }
            "mention" => {
                if let Some((hash, subject)) = self.picked_commit(&dir) {
                    let text = format!("commit {} (“{subject}”)", git::short(&hash));
                    host::call_plugin("hal.composer", "insert", &[text]);
                }
            }
            _ => {}
        }
        host::request_render();
    }
}

fn copy_hash(hash: &str) {
    if hash.is_empty() {
        return;
    }
    host::copy_to_clipboard(hash);
    notify_info(
        &format!("Copied {}", git::short(hash)),
        "The commit's full hash is on the clipboard.",
    );
}

/// The commit list of a repository (one per repository, for `scroll_to_child`).
fn log_list(dir: &str) -> String {
    format!("log:{dir}")
}

// ---- Views ---------------------------------------------------------------------------

impl History {
    fn history(&mut self, view: &ViewInfo, dir: &str) -> El {
        let Some(repo) = self.repos.get(dir) else { return div() };
        let wide = view.width == 0. || view.width >= 760.;
        let toolbar = self.toolbar(dir, repo);
        let log = self.log_pane(dir, repo);
        let detail = self.detail_pane(dir, repo);
        let body = if wide {
            split("split", Axis::Horizontal, self.split.clone()).child(log).child(detail)
        } else {
            split("split", Axis::Vertical, self.split.clone()).child(log).child(detail)
        };
        let hints = [
            format!(
                "{}{} commits",
                key_label(self.keys_of("prev")),
                key_label(self.keys_of("next"))
            ),
            format!(
                "{}{} files",
                key_label(self.keys_of("prev-file")),
                key_label(self.keys_of("next-file"))
            ),
            format!("{} parent", key_label(self.keys_of("parent"))),
            format!("{} search", key_label(self.keys_of("search"))),
            format!("{} copy hash", key_label(self.keys_of("copy"))),
            format!("{} mention", key_label(self.keys_of("mention"))),
        ];
        // A click gives the view the keyboard, but not one on the toolbar:
        // a click into the search box would bubble up to it and take the
        // keyboard straight back from the box, so typing ran the keys.
        let focus = action("focus", view.id);
        div()
            .size_full()
            .flex_col()
            .child(toolbar)
            .child(div().flex_1().min_h_0().on_click(focus.clone()).child(body))
            .child(
                div()
                    .on_click(focus)
                    .flex_none()
                    .px(12.)
                    .py(4.)
                    .border_t(1.)
                    .border_color("border")
                    .text_xs()
                    .text_color("text-faint")
                    .truncate()
                    .child(hints.join("  ·  ")),
            )
    }

    fn toolbar(&self, dir: &str, repo: &Repo) -> El {
        let searching = repo.query.searching();
        let found = if searching && repo.read && repo.loading.is_none() {
            let n = repo.commits.len();
            let more = if repo.done { "" } else { "+" };
            Some(format!("{n}{more} found"))
        } else {
            None
        };
        let all_tip = format!(
            "Every branch and tag, not just HEAD's history ({})",
            key_label(self.keys_of("all"))
        );
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .py(6.)
            .border_b(1.)
            .border_color("border")
            .child(icon("git-branch").size(14.).text_color("text-faint"))
            .child(div().flex_none().max_w(200.).truncate().text_sm().medium().text_color("text").child(file_name(dir).to_owned()))
            // Squeezed first when the pane is narrow.
            .when_some(repo.head.clone(), |d, head| {
                d.child(div().shrink(1.).min_w(0.).max_w(220.).truncate().text_xs().text_color("text-muted").tooltip(head.clone()).child(head))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(140.)
                    .max_w(360.)
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(8.)
                    .py(3.)
                    .rounded(6.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .tooltip("Commits whose message has this, ignoring case; start with author: for authors")
                    .child(icon("search").size(12.).text_color("text-faint"))
                    .child(
                        div().flex_1().min_w_0().text_sm().child(
                            text_input(SEARCH, format!("Search messages ({})", key_label(self.keys_of("search"))))
                                .max_lines(1)
                                .intercept(&["escape", "enter", "up", "down"]),
                        ),
                    )
                    .when(searching, |d| {
                        d.child(
                            icon_button("x").tooltip("Clear the search").on_click(action("clear-search", format!("{dir}|"))),
                        )
                    }),
            )
            .when_some(found, |d, found| d.child(text(found).text_xs().text_color("text-muted").nowrap()))
            .child(div().flex_1())
            .when(repo.loading.is_some(), |d| d.child(spinner()))
            .child(tick("All branches", self.all).tooltip(all_tip).on_click(action("all", "")))
            .child(icon_button("refresh").tooltip("Ask git again (r)").on_click(action("refresh", format!("{dir}|"))))
    }

    fn log_pane(&self, dir: &str, repo: &Repo) -> El {
        let body = if self.waiting {
            message(
                "Waiting for you to let Git history run git.",
                Some("The app asked; it only reads the repository."),
            )
        } else if !repo.read {
            div()
                .p(16.)
                .flex_row()
                .gap(8.)
                .items_center()
                .child(spinner())
                .child(text("Reading the history…").text_sm().text_color("text-muted"))
        } else if let (Some(err), true) = (&repo.error, repo.commits.is_empty()) {
            if err.contains("not a git repository") {
                message(
                    "Not in a git checkout.",
                    Some(&format!("{dir} isn't in a git repository.")),
                )
            } else if err.contains("does not have any commits") {
                message("No commits yet.", None)
            } else {
                message("git didn't answer.", Some(err))
            }
        } else if repo.commits.is_empty() {
            match repo.query.searching() {
                true => message(
                    "No commits match.",
                    Some(
                        "The search looks through commit messages; start with author: for authors.",
                    ),
                ),
                false => message("No commits yet.", None),
            }
        } else {
            let mut keys = repo.row_keys();
            if !repo.done {
                keys.push(format!("more#{}#{}", repo.generation, repo.loading.is_some()));
            }
            list(log_list(dir), keys, false)
        };
        div().size_full().flex_col().child(div().flex_1().min_h_0().child(body))
    }

    /// A row of the commit list: `<generation>#<index>[*]`, or the
    /// "more" row at the end.
    fn commit_row(&mut self, view: &ViewInfo, dir: &str, key: &str) -> El {
        let Some(repo) = self.repos.get_mut(dir) else { return div() };
        if let Some(rest) = key.strip_prefix("more#") {
            let loading = rest.ends_with("true");
            if !loading && !repo.done {
                repo.more = true;
                self.kick(0);
            }
            return div()
                .h(ROW_H)
                .px(12.)
                .flex_row()
                .items_center()
                .gap(8.)
                .text_xs()
                .text_color("text-faint")
                .when(loading, |d| d.child(spinner()))
                .child(if loading { "Reading more commits…" } else { "More commits" })
                .on_click(action("more", format!("{dir}|")));
        }
        let selected = key.ends_with('*');
        let Some(ix) =
            key.trim_end_matches('*').split_once('#').and_then(|(_, ix)| ix.parse::<usize>().ok())
        else {
            return div();
        };
        // Drawing near the end: read the next page.
        if ix + NEAR_END >= repo.commits.len() && !repo.done && repo.loading.is_none() && !repo.more
        {
            repo.more = true;
            self.kick(0);
        }
        let Some(repo) = self.repos.get(dir) else { return div() };
        let (Some(commit), Some(row)) = (repo.commits.get(ix), repo.rows.get(ix)) else {
            return div();
        };
        let width = view.width * self.split.first().copied().unwrap_or(0.5);
        let roomy = view.width == 0. || width >= 560.;
        let age = host::now().saturating_sub(commit.time);
        let when = if age < 7 * 86_400 { short_age(age) } else { commit.date.clone() };
        let merge = commit.parents.len() > 1;
        div()
            .h(ROW_H)
            .w_full()
            .flex_row()
            .items_center()
            .gap(8.)
            .pl(6.)
            .pr(10.)
            .when(selected, |d| d.bg("selection"))
            .when(!selected, |d| d.hover(|s| s.bg("surface-hover")))
            .on_click(action("select", format!("{dir}|{ix}")))
            .when(!repo.query.searching(), |d| d.child(graph_cell(row, repo.widest, merge)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .children(
                        commit
                            .refs
                            .iter()
                            .take(3)
                            .map(|r| ref_chip(r).shrink(1.).min_w(24.).max_w(140.)),
                    )
                    .when(commit.refs.len() > 3, |d| {
                        d.child(
                            text(format!("+{}", commit.refs.len() - 3))
                                .text_xs()
                                .text_color("text-faint"),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(120.)
                            .truncate()
                            .text_sm()
                            .text_color(if merge { "text-muted" } else { "text" })
                            .child(commit.subject.clone()),
                    ),
            )
            .when(roomy, |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(110.)
                        .truncate()
                        .text_xs()
                        .text_color("text-muted")
                        .child(commit.author.clone()),
                )
            })
            .child(
                div()
                    .flex_none()
                    .w(64.)
                    .flex_row()
                    .justify_end()
                    .text_xs()
                    .text_color("text-faint")
                    .child(when),
            )
            .when(roomy, |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(52.)
                        .text_xs()
                        .mono()
                        .text_color("text-faint")
                        .child(commit.short().to_owned()),
                )
            })
    }

    fn detail_pane(&self, dir: &str, repo: &Repo) -> El {
        let Some(hash) = repo.selected.as_deref() else {
            return div();
        };
        let detail = match repo.details.get(hash) {
            Some(Loaded::Ready(detail)) => detail,
            Some(Loaded::Failed(err)) => {
                return message(&format!("git couldn't show {}.", git::short(hash)), Some(err));
            }
            _ => return div().p(16.).child(spinner()),
        };
        let picked = repo.picked_file().map(|(_, ix)| ix);
        let mut info = vec![commit_info(dir, detail)];
        info.push(files_heading(detail));
        info.extend(
            detail.files.iter().enumerate().map(|(ix, f)| file_row(dir, ix, f, Some(ix) == picked)),
        );
        let info = div().id(INFO).size_full().scroll_y().flex_col().pb(8.).children(info);
        let diff = match picked {
            Some(ix) => diff_pane(dir, repo.diffs.get(&(hash.to_owned(), ix)), detail, ix),
            None => message(
                "No files changed.",
                Some("An empty commit, or a merge that took its first parent as it was."),
            ),
        };
        split("detail-split", Axis::Vertical, self.detail_split.clone()).child(info).child(diff)
    }
}

/// The commit's `ix`-th file, and its diff (`None` until it's asked for).
fn diff_pane(dir: &str, diff: Option<&Loaded<Diff>>, detail: &Detail, ix: usize) -> El {
    let file = &detail.files[ix];
    let (folder, name) = split_path(&file.path);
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
                        .child(folder.to_owned()),
                ),
        )
        .child(counts(file))
        .child(
            text(format!("{} of {}", ix + 1, detail.files.len()))
                .text_xs()
                .text_color("text-faint"),
        )
        .child(
            arrow_button("↑", "Previous file ([)")
                .on_click(action("step-file", format!("{dir}|-1"))),
        )
        .child(arrow_button("↓", "Next file (])").on_click(action("step-file", format!("{dir}|1"))))
        .when(file.status != 'D', |d| {
            d.child(
                icon_button("file")
                    .tooltip("Open the file as it is now")
                    .on_click(action("open-file", format!("{dir}/{}", file.path))),
            )
        });
    let body = match diff {
        Some(Loaded::Ready(diff)) if !diff.lines.is_empty() => {
            let keys: Vec<String> =
                (0..diff.lines.len()).map(|i| format!("{}#{i}", diff.rev)).collect();
            div()
                .size_full()
                .flex_col()
                .child(div().flex_1().min_h_0().child(list(
                    format!("diff:{}", diff.rev),
                    keys,
                    false,
                )))
                .when(diff.cut, |d| {
                    d.child(message("The diff is too long to show all of it.", None))
                })
        }
        Some(Loaded::Ready(_)) => {
            message("No differences in the text.", Some("Only the file's mode or name changed."))
        }
        Some(Loaded::Failed(err)) => message("git didn't answer.", Some(err)),
        _ => div().p(16.).child(spinner()),
    };
    div().size_full().flex_col().child(header).child(div().flex_1().min_h_0().child(body))
}

/// The commit's subject, names, author, hashes and message.
fn commit_info(dir: &str, d: &Detail) -> El {
    let hash =
        div().flex_row().items_center().gap(6.).text_xs().mono().text_color("text-faint").child(
            div()
                .text_color("text-muted")
                .hover(|s| s.text_color("text"))
                .tooltip("Copy the hash (y)")
                .on_click(action("copy", format!("{dir}|{}", d.hash)))
                .child(d.hash.clone()),
        );
    let parents = (!d.parents.is_empty()).then(|| {
        let label = if d.parents.len() == 1 { "parent" } else { "parents" };
        div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(6.)
            .text_xs()
            .text_color("text-faint")
            .child(label)
            .children(d.parents.iter().map(|p| {
                div()
                    .mono()
                    .text_color("accent")
                    .hover(|s| s.underline())
                    .tooltip("Go to it (p for the first)")
                    .on_click(action("go", format!("{dir}|{p}")))
                    .child(git::short(p).to_owned())
            }))
    });
    let committed = (d.committer != d.author || d.commit_date != d.date)
        .then(|| format!("committed by {} on {}", d.committer, d.commit_date));
    div()
        .px(14.)
        .pt(12.)
        .pb(10.)
        .flex_col()
        .gap(6.)
        .border_b(1.)
        .border_color("border")
        .child(sel_text(d.subject.clone()).text_base().semibold().text_color("text"))
        .when(!d.refs.is_empty(), |el| {
            el.child(div().flex_row().flex_wrap().gap(4.).children(d.refs.iter().map(ref_chip)))
        })
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_baseline()
                .gap(6.)
                .text_xs()
                .child(text(d.author.clone()).text_sm().text_color("text"))
                .child(text(format!("<{}>", d.email)).text_color("text-faint"))
                .child(text(d.date.clone()).text_color("text-muted")),
        )
        .when_some(committed, |el, c| el.child(text(c).text_xs().text_color("text-faint")))
        .child(hash)
        .when_some(parents, El::child)
        .when(!d.body.is_empty(), |el| {
            el.child(
                sel_text(d.body.clone()).pt(4.).text_sm().line_height(1.5).text_color("text-muted"),
            )
        })
}

fn files_heading(d: &Detail) -> El {
    let n = d.files.len();
    let against = match d.parents.len() {
        0 => "the first commit",
        1 => "",
        _ => "against the first parent",
    };
    div()
        .px(14.)
        .pt(10.)
        .pb(4.)
        .flex_row()
        .items_center()
        .gap(8.)
        .text_xs()
        .child(text(format!("{n} file{}", if n == 1 { "" } else { "s" })).text_color("text-muted"))
        .child(text(format!("+{}", d.added())).text_color("success"))
        .child(text(format!("−{}", d.removed())).text_color("danger"))
        .child(text(against).text_color("text-faint"))
}

fn file_row(dir: &str, ix: usize, file: &FileChange, selected: bool) -> El {
    let (folder, name) = split_path(&file.path);
    let tip = match &file.from {
        Some(from) => format!("{from} → {}", file.path),
        None => file.path.clone(),
    };
    div()
        .mx(6.)
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(3.)
        .rounded(6.)
        .when(selected, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .tooltip(tip)
        .on_click(action("file", format!("{dir}|{ix}")))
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
                .child(div().min_w_0().truncate().text_xs().text_color("text-faint").child(
                    match &file.from {
                        Some(from) => format!("{folder}  ← {from}"),
                        None => folder.to_owned(),
                    },
                )),
        )
        .child(counts(file))
}

/// The graph's part of a row: a line per lane, the commit's dot, and the
/// joins across the middle. Lanes past [`MAX_LANES`] are cut off.
fn graph_cell(row: &Row, widest: usize, merge: bool) -> El {
    let lanes = widest.clamp(1, MAX_LANES);
    let mid = ROW_H / 2.;
    let x = |lane: usize| lane as f32 * LANE_W + LANE_W / 2.;
    let mut cell = div().relative().flex_none().overflow_hidden().w(lanes as f32 * LANE_W).h(ROW_H);
    for &other in &row.joins {
        if other.min(row.lane) >= MAX_LANES {
            continue;
        }
        let (from, to) = (other.min(row.lane), other.max(row.lane));
        cell = cell.child(
            div()
                .absolute()
                .left(x(from))
                .top(mid - 1.)
                .w(x(to) - x(from))
                .h(2.)
                .bg(lane_color(other)),
        );
    }
    for (lane, &(up, down)) in row.cells.iter().enumerate().take(MAX_LANES) {
        if up {
            cell = cell.child(
                div().absolute().left(x(lane) - 1.).top(0.).w(2.).h(mid).bg(lane_color(lane)),
            );
        }
        if down {
            cell = cell.child(
                div().absolute().left(x(lane) - 1.).top(mid).w(2.).h(mid).bg(lane_color(lane)),
            );
        }
    }
    if row.lane < MAX_LANES {
        let dot = div().absolute().left(x(row.lane) - 4.).top(mid - 4.).size(8.).rounded_full();
        cell = cell.child(match merge {
            true => dot.bg("app-bg").border(2.).border_color(lane_color(row.lane)),
            false => dot.bg(lane_color(row.lane)),
        });
    }
    cell
}

fn lane_color(lane: usize) -> String {
    format!("series-{}", lane % 8 + 1)
}

fn ref_chip(r: &RefName) -> El {
    let (label, fg, bg, tip) = match r {
        RefName::Branch(name, true) => {
            (name.clone(), "accent", faded("accent", 0.2), "The branch HEAD is on")
        }
        RefName::Branch(name, false) => (name.clone(), "accent", faded("accent", 0.1), "A branch"),
        RefName::Remote(name) => {
            (name.clone(), "text-muted", faded("text-muted", 0.12), "A remote's branch")
        }
        RefName::Tag(name) => (name.clone(), "warning", faded("warning", 0.15), "A tag"),
        RefName::Head => ("HEAD".into(), "accent", faded("accent", 0.2), "HEAD, detached"),
    };
    let head = matches!(r, RefName::Branch(_, true) | RefName::Head);
    div()
        .flex_none()
        .max_w(180.)
        .truncate()
        .px(5.)
        .rounded(4.)
        .text_xs()
        .when(head, El::semibold)
        .text_color(fg)
        .bg(bg)
        .tooltip(tip)
        .child(label)
}

fn status_mark(status: char) -> El {
    let (label, color, tip) = match status {
        'A' => ("A", "success", "Added"),
        'D' => ("D", "danger", "Deleted"),
        'R' => ("R", "info", "Renamed"),
        'C' => ("C", "info", "Copied"),
        'T' => ("T", "warning", "Changed type"),
        _ => ("M", "accent", "Modified"),
    };
    div().flex_none().w(12.).text_xs().semibold().mono().text_color(color).tooltip(tip).child(label)
}

fn counts(file: &FileChange) -> El {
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
        .text_xs()
        .text_color("text-muted")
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
    split_path(path.trim_end_matches('/')).1
}

/// How keys look in the hint line: "↑↓", "↩".
fn key_label(keys: &[String]) -> String {
    match keys.first().map(String::as_str) {
        Some("down") => "↓".into(),
        Some("up") => "↑".into(),
        Some("enter") => "↩".into(),
        Some("pagedown") => "⇟".into(),
        Some("pageup") => "⇞".into(),
        Some(other) => other.to_owned(),
        None => String::new(),
    }
}

export_plugin!(History);

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str) -> Commit {
        Commit {
            hash: hash.into(),
            parents: Vec::new(),
            author: String::new(),
            email: String::new(),
            time: 0,
            date: String::new(),
            refs: Vec::new(),
            subject: String::new(),
        }
    }

    fn fresh(repo: &Repo) -> Vec<String> {
        let selected = repo.selected_ix();
        (0..repo.commits.len())
            .map(|ix| row_key(repo.generation, ix, Some(ix) == selected))
            .collect()
    }

    #[test]
    fn row_keys_follow_the_list_and_the_pick() {
        let mut repo = Repo::new(false);
        repo.take(0, 2, vec![commit("a"), commit("b")]);
        assert_eq!(repo.row_keys(), fresh(&repo));
        assert!(repo.row_keys()[0].ends_with('*'));
        repo.selected = Some("b".into());
        assert_eq!(repo.row_keys(), fresh(&repo));
        repo.take(2, 2, vec![commit("c")]);
        assert_eq!(repo.row_keys(), fresh(&repo));
        // Read again from the start: a new generation, fewer commits.
        repo.take(0, 2, vec![commit("c")]);
        assert_eq!(repo.row_keys(), fresh(&repo));
        assert_eq!(repo.row_keys().len(), 1);
    }

    #[test]
    fn a_refresh_reads_through_the_pick() {
        assert_eq!(refresh_count(50, None), FIRST_PAGE);
        assert_eq!(refresh_count(3000, Some(10)), 3000);
        assert_eq!(refresh_count(2000, Some(5000)), 5000 + NEAR_END);
        assert_eq!(refresh_count(50_000, Some(40_000)), MAX_REFRESH);
    }

    #[test]
    fn a_pick_lost_by_a_refresh_is_paged_back_to() {
        let mut repo = Repo::new(false);
        repo.take(0, 2, vec![commit("a"), commit("b")]);
        repo.selected = Some("z".into());
        repo.refind = true;
        // Read again: two commits, more to come, the pick not among them.
        repo.take(0, 2, vec![commit("a"), commit("b")]);
        assert!(repo.refind && repo.more);
        repo.more = false;
        repo.take(2, 2, vec![commit("y"), commit("z")]);
        assert!(!repo.refind && !repo.more);
        assert_eq!(repo.selected_ix(), Some(3));
    }

    #[test]
    fn splits_load_only_when_they_make_sense() {
        let parse = |s: &str| split_sizes(&json::Value::parse(s).unwrap());
        assert_eq!(parse("[0.3, 0.7]"), Some(vec![0.3, 0.7]));
        assert_eq!(parse("[1]"), None);
        assert_eq!(parse("[0.5, -1]"), None);
        assert_eq!(parse("\"abc123\""), None);
    }
}
