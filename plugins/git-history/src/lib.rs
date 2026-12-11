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
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
};

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::Panes,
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
const SEARCH_PREFIX: &str = "search:";
/// The commit's info, a scrolling box (for `scroll_to_child`).
const INFO_PREFIX: &str = "info:";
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

/// Shared cached git data for one repository (commit details and diffs are
/// immutable per commit hash and shared across panes).
#[derive(Default)]
struct RepoCache {
    /// Asked the host to index its folder (`search_files`), so it says
    /// `git-changed` when the repository's state moves.
    indexed: bool,
    /// A view has drawn it: until then it isn't dropped for not being shown.
    drawn: bool,
    details: HashMap<String, Loaded<Detail>>,
    /// (commit, file) → its diff.
    diffs: HashMap<(String, usize), Loaded<Diff>>,
}

impl RepoCache {
    fn detail(&self, hash: &str) -> Option<&Detail> {
        match self.details.get(hash) {
            Some(Loaded::Ready(d)) => Some(d),
            _ => None,
        }
    }

    /// Drop cached details and diffs once there are many, keeping any commit
    /// selected in a pane.
    fn trim(&mut self, keep: &HashSet<String>) {
        if self.details.len() > MAX_CACHED {
            self.details.retain(|h, _| keep.contains(h));
        }
        if self.diffs.len() > MAX_CACHED {
            self.diffs.retain(|(h, _), _| keep.contains(h));
        }
    }
}

/// One pane's view of a repository's history (keyed by slot via [`Panes`]):
/// its own search, branch toggle, commit list, selected commit, picked file
/// per commit and split ratios, so two panes (even on the same repository)
/// never move together and workspace switches don't reset them.
#[derive(Default)]
struct PaneState {
    dir: String,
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
    /// The file picked per commit.
    files: HashMap<String, usize>,
    /// Shares of the list and the commit, and of the commit's info and diff.
    split: Vec<f32>,
    detail_split: Vec<f32>,
    /// The search input id we last synced `query.search` into, so a restored
    /// pane puts its query back into its search box once.
    search_synced: Option<String>,
}

impl PaneState {
    fn new(dir: String, all: bool, split: Vec<f32>, detail_split: Vec<f32>) -> Self {
        PaneState {
            dir,
            query: Query { all, search: String::new() },
            stale: true,
            split,
            detail_split,
            ..PaneState::default()
        }
    }

    fn selected_ix(&self) -> Option<usize> {
        self.selected.as_ref().and_then(|h| self.index.get(h).copied())
    }

    /// The picked file of the picked commit, if its details are in.
    fn picked_file(&self, repo: &RepoCache) -> Option<(String, usize)> {
        let hash = self.selected.clone()?;
        let detail = repo.detail(&hash)?;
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
    Log { slot: String, dir: String, generation: u64, skip: usize, asked: usize },
    Detail { dir: String, hash: String },
    Diff { dir: String, hash: String, file: usize },
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum FocusState {
    #[default]
    Unknown,
    Known(Option<u64>),
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent plugin flags (all-branches, waiting, declined, focus_next)"
)]
struct History {
    /// Shared per-repository commit detail/diff caches.
    repos: HashMap<String, RepoCache>,
    /// Per-pane UI state, keyed by layout slot.
    panes: Panes<PaneState>,
    /// Commit requested by `open(dir, Some(commit))` for a repo not yet drawn.
    pending_commit: HashMap<String, String>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A diff's rev → (repo, commit, file).
    revs: HashMap<u64, (String, String, usize)>,
    /// The work timer is pending.
    timer: bool,
    /// Spawning waits for the user to allow running programs.
    waiting: bool,
    /// Default "all branches" setting for new panes (persisted in `kv`).
    all: bool,
    keys: keys::ViewKeys,
    /// The view that last handled an event: (view id, repository).
    view: Option<(u64, String)>,
    /// Give the next history view drawn the keyboard (just opened).
    focus_next: bool,
    /// Default shares for new panes (updated when any pane resizes).
    split: Vec<f32>,
    detail_split: Vec<f32>,
    /// What the catalog lists now (`None` before the first publish).
    published: Option<Vec<String>>,
    /// Views asked to show the launcher that resolved to a local repository.
    /// Unresolved (empty or remote) launchers aren't recorded so later renders
    /// retry once the workspace gets a local thread or project.
    launched: HashMap<u64, String>,
    /// Launcher views that previously rendered unresolved (empty or remote),
    /// so a later retry knows not to steal focus if another pane is focused.
    waiting_launchers: HashSet<u64>,
    /// Last known focused view (`HostEvent::FocusChanged`), so pinned repo
    /// views don't need to call `host::focused_view()` or subscribe to
    /// `Topic::Views` in `render()`.
    focused_view: FocusState,
    /// Pinned repo views whose per-view subscription has been narrowed.
    narrowed_views: HashSet<u64>,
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
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        self.all = host::kv_get(ALL_KEY).is_some();
        self.split = vec![0.45, 0.55];
        self.detail_split = vec![0.4, 0.6];
        // Per-pane state and default splits, kept over a reload.
        if let Some(json::Value::Object(saved)) = previous.as_deref().and_then(json::Value::parse) {
            if let Some(sizes) = saved.get(SPLIT_KEY).and_then(split_sizes) {
                self.split = sizes;
            }
            if let Some(sizes) = saved.get(DETAIL_SPLIT_KEY).and_then(split_sizes) {
                self.detail_split = sizes;
            }
            if let Some(panes) = saved.get("panes").and_then(json::Value::as_object) {
                for (slot, value) in panes {
                    let Some(dir) = value.get("dir").and_then(json::Value::as_str) else {
                        continue;
                    };
                    let all = value.get("all").and_then(json::Value::as_bool).unwrap_or(self.all);
                    let split = value
                        .get(SPLIT_KEY)
                        .and_then(split_sizes)
                        .unwrap_or_else(|| self.split.clone());
                    let detail_split = value
                        .get(DETAIL_SPLIT_KEY)
                        .and_then(split_sizes)
                        .unwrap_or_else(|| self.detail_split.clone());
                    let mut pane = PaneState::new(dir.to_owned(), all, split, detail_split);
                    pane.selected =
                        value.get("selected").and_then(json::Value::as_str).map(str::to_owned);
                    if let Some(search) = value.get("search").and_then(json::Value::as_str) {
                        search.clone_into(&mut pane.query.search);
                    }
                    self.panes.insert_slot(slot.clone(), pane);
                }
            } else {
                // Older saves: repo path → selected commit.
                for (dir, hash) in &saved {
                    if dir.starts_with('/')
                        && let Some(hash) = hash.as_str()
                    {
                        self.pending_commit.insert(dir.clone(), hash.to_owned());
                    }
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
        let mut panes: BTreeMap<String, json::Value> = BTreeMap::new();
        for (slot, pane) in self.panes.iter_slots() {
            if pane.dir.is_empty() {
                continue;
            }
            let mut entry: BTreeMap<String, json::Value> = BTreeMap::new();
            entry.insert("dir".to_owned(), json::Value::String(pane.dir.clone()));
            entry.insert("all".to_owned(), json::Value::Bool(pane.query.all));
            if !pane.query.search.is_empty() {
                entry.insert("search".to_owned(), json::Value::String(pane.query.search.clone()));
            }
            if let Some(selected) = &pane.selected {
                entry.insert("selected".to_owned(), json::Value::String(selected.clone()));
            }
            for (key, sizes) in [(SPLIT_KEY, &pane.split), (DETAIL_SPLIT_KEY, &pane.detail_split)] {
                let sizes = sizes.iter().map(|&s| json::Value::Number(f64::from(s))).collect();
                entry.insert(key.to_owned(), json::Value::Array(sizes));
            }
            panes.insert(slot.to_owned(), json::Value::Object(entry));
        }
        let mut state: BTreeMap<String, json::Value> = BTreeMap::new();
        state.insert("panes".to_owned(), json::Value::Object(panes));
        for (key, sizes) in [(SPLIT_KEY, &self.split), (DETAIL_SPLIT_KEY, &self.detail_split)] {
            let sizes = sizes.iter().map(|&s| json::Value::Number(f64::from(s))).collect();
            state.insert(key.to_owned(), json::Value::Array(sizes));
        }
        Some(json::Value::Object(state).to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let learned = self.panes.learn(view.id).is_some();
        let launcher = is_launcher(view);
        let dir = if launcher {
            // Ensure launcher views declare `Topic::Threads` before reading
            // `active_repo()` even when plugin-wide `declare()` dropped it.
            interests::subscribe_view(view.id, &launcher_view_interests());
            let had_waiting = !self.waiting_launchers.is_empty();
            let outcome = try_resolve_launcher(&mut self.launched, view.id, active_repo);
            match outcome {
                LaunchOutcome::AlreadyLaunched(dir) => dir,
                LaunchOutcome::Resolved(dir) => {
                    let was_waiting = self.waiting_launchers.remove(&view.id);
                    if had_waiting && self.waiting_launchers.is_empty() {
                        self.declare();
                    }
                    // Another device's view stays a launcher showing it:
                    // this Mac's window isn't where it is.
                    if !hal_sdk::remote::mounted_elsewhere(view) {
                        self.swap_launcher(view.id, &dir, was_waiting);
                    }
                    dir
                }
                LaunchOutcome::Remote(detail) => {
                    self.waiting_launchers.insert(view.id);
                    if !had_waiting {
                        self.declare();
                    }
                    // In a workspace tagged with another computer's
                    // project, that computer's Git history takes its place.
                    return match hal_sdk::remote::hand_over(view, &view.reference) {
                        Some(handing) => message(&handing, None),
                        None => remote_message(detail),
                    };
                }
                LaunchOutcome::Empty => {
                    self.waiting_launchers.insert(view.id);
                    if !had_waiting {
                        self.declare();
                    }
                    return empty_workspace_message();
                }
            }
        } else {
            match self.repo_of(view) {
                Some(dir) if hal_sdk::is_remote(&dir) => {
                    return remote_message(REMOTE_PROJECT_NOT_HERE);
                }
                Some(dir) => dir,
                None => return empty_workspace_message(),
            }
        };
        self.sync_keys();
        if self.focus_next {
            self.focus_next = false;
            host::focus_view_itself(view.id);
        }
        if !self.repos.contains_key(&dir) {
            self.repos.insert(dir.clone(), RepoCache::default());
            self.publish();
        }
        if let Some(repo) = self.repos.get_mut(&dir) {
            repo.drawn = true;
            let index = !std::mem::replace(&mut repo.indexed, true);
            // Declare `Topic::Files` before `search_files` so the debug
            // interest check sees the updated subscription on the first render.
            if index {
                self.declare();
                host::search_files(&dir, "", 1);
            }
        }
        let key = self.panes.key(view.id);
        let default_all = self.all;
        let default_split = self.split.clone();
        let default_detail = self.detail_split.clone();
        let pending = if self.panes.slot(view.id).is_some() {
            self.pending_commit.remove(&dir)
        } else {
            self.pending_commit.get(&dir).cloned()
        };
        let needs_kick = {
            let pane = self.panes.get_or_insert_with(view.id, || {
                PaneState::new(
                    dir.clone(),
                    default_all,
                    default_split.clone(),
                    default_detail.clone(),
                )
            });
            if pane.dir != dir {
                let split = if pane.split.len() >= 2 { pane.split.clone() } else { default_split };
                let detail_split = if pane.detail_split.len() >= 2 {
                    pane.detail_split.clone()
                } else {
                    default_detail
                };
                *pane = PaneState::new(dir.clone(), default_all, split, detail_split);
            }
            if let Some(commit) = pending {
                pane.selected = Some(commit);
            }
            let input_id = search_input(&key);
            if pane.search_synced.as_deref() != Some(input_id.as_str()) {
                host::set_input_text(&input_id, &pane.query.search);
                pane.search_synced = Some(input_id);
            }
            pane.stale && pane.loading.is_none()
        };
        if needs_kick {
            self.kick(0);
        }
        // Snapshot focus before narrowing this pinned repo view's interests,
        // so `history()` doesn't read `host::focused_view()` under a narrowed
        // subscription.
        if self.focused_view == FocusState::Unknown {
            self.focused_view = FocusState::Known(host::focused_view());
        }
        let el = self.history(view, &key, &dir);
        if !launcher && learned && self.narrowed_views.insert(view.id) {
            interests::subscribe_view(view.id, &pinned_view_interests());
        }
        el
    }

    fn render_item(&mut self, view: &ViewInfo, list: &str, key: &str) -> El {
        if let Some(pane_key) = list.strip_prefix("log:") {
            return self.commit_row(view, pane_key, key);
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
        if let Some(view) = view {
            self.panes.learn(view.id);
            if let Some(dir) = self.repo_of(view) {
                self.view = Some((view.id, dir));
            }
        }
        match event {
            UiEvent::Timer(_) => {
                self.timer = false;
                self.run_pending();
            }
            UiEvent::Command(command) if command == "open" => match active_repo() {
                RepoContext::Local(dir) => self.open(&dir, None),
                // A workspace tagged with a paired computer's project: the
                // launcher, which hands its pane over to that computer's.
                RepoContext::Remote(_) if workspace::tagged_computer().is_some() => {
                    host::open(&Ref::new(ID, LAUNCHER).as_string(), Placement::Auto);
                }
                RepoContext::Remote(detail) => {
                    notify_info("Git history isn't available here", detail);
                }
                RepoContext::Empty => notify_info(
                    "No thread to show the history of",
                    "Git history shows the repository of the thread this workspace shows, or of its project.",
                ),
            },
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&input, &key),
            // In the search box: ↩ searches and hands the keyboard back,
            // Esc hands it back (and clears an empty search), ↑↓ pick commits.
            UiEvent::InputKey((input, key)) if input.id.starts_with(SEARCH_PREFIX) => {
                let Some(raw_key) = input.id.strip_prefix(SEARCH_PREFIX) else {
                    return;
                };
                let pane_key = self.panes.resolve_key(raw_key);
                match key.as_str() {
                    "enter" => {
                        self.search(&pane_key, input.text.trim());
                        self.focus_pane(&pane_key);
                    }
                    "escape" => {
                        if input.text.is_empty() {
                            self.search(&pane_key, "");
                        }
                        self.focus_pane(&pane_key);
                    }
                    "down" => self.step(&pane_key, 1),
                    "up" => self.step(&pane_key, -1),
                    _ => {}
                }
            }
            UiEvent::InputSubmit(input) if input.id.starts_with(SEARCH_PREFIX) => {
                let Some(raw_key) = input.id.strip_prefix(SEARCH_PREFIX) else {
                    return;
                };
                let pane_key = self.panes.resolve_key(raw_key);
                self.search(&pane_key, input.text.trim());
                self.focus_pane(&pane_key);
            }
            UiEvent::SplitResized((id, sizes)) => {
                if let Some(pane_key) = id.strip_prefix("split:") {
                    self.split.clone_from(&sizes);
                    if let Some(pane) = self.panes.by_key_mut(pane_key) {
                        pane.split = sizes;
                    }
                } else if let Some(pane_key) = id.strip_prefix("detail-split:") {
                    self.detail_split.clone_from(&sizes);
                    if let Some(pane) = self.panes.by_key_mut(pane_key) {
                        pane.detail_split = sizes;
                    }
                }
            }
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
                let mut any = false;
                for pane in self.panes.values_mut().filter(|p| p.dir == dir) {
                    pane.restart();
                    any = true;
                }
                let reference = Ref::new(ID, dir).as_string();
                if any && hal_sdk::panes::all_views().iter().any(|v| v.reference == reference) {
                    self.kick(0);
                }
            }
            // The user answered whether we may run programs.
            HostEvent::PluginsChanged if self.waiting => {
                self.waiting = false;
                for pane in self.panes.values_mut() {
                    pane.restart();
                }
                self.kick(0);
            }
            HostEvent::KeybindingsChanged => {
                self.keys.invalidate();
                host::request_render();
            }
            HostEvent::FocusChanged(id) => {
                let prev = std::mem::replace(&mut self.focused_view, FocusState::Known(id));
                let prev_id = match prev {
                    FocusState::Known(v) => v,
                    FocusState::Unknown => None,
                };
                let affects_us =
                    |f: Option<u64>| f.is_some_and(|v| self.narrowed_views.contains(&v));
                if prev != FocusState::Known(id) && (affects_us(prev_id) || affects_us(id)) {
                    host::request_render();
                }
            }
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => self.forget_closed(),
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
                let dir = hal_sdk::path::join(&caller.cwd, &dir);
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

/// Shown when the workspace is tagged with a remote project (no remote thread
/// in focus, so "This thread" would be inaccurate).
const REMOTE_PROJECT_NOT_HERE: &str =
    "This project is on another computer: its files aren't on this one.";

/// What repository the workspace on screen points at.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RepoContext {
    /// A local checkout folder (a thread's checkout or a tagged project's folder).
    Local(String),
    /// A remote thread or remote project: its files aren't on this computer
    /// (carries the matching detail message).
    Remote(&'static str),
    /// An untagged workspace showing no thread (or a thread with no local folder).
    Empty,
}

/// Result of resolving a launcher view (`hal.git-history:new`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum LaunchOutcome {
    /// Already resolved on an earlier render; keep showing that path.
    AlreadyLaunched(String),
    /// Newly resolved to a local repository; caller swaps the launcher pane.
    Resolved(String),
    /// Workspace is remote (not recorded in `launched`, so later renders retry).
    Remote(&'static str),
    /// Workspace is empty (not recorded in `launched`, so later renders retry).
    Empty,
}

/// How [`History::swap_launcher`] replaces `hal.git-history:new` and hands
/// over keyboard focus.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SwapPlan {
    ReplaceInPane { slot: String, focus_arg: bool, focus_next: bool },
    ShowInstead { focus_next: bool },
}

fn plan_launcher_swap(
    slot: Option<&str>,
    focused_view: Option<u64>,
    view: u64,
    was_waiting: bool,
) -> SwapPlan {
    // On initial first-render resolution, `focused_view()` may still point at
    // the pane picker that opened this launcher, so hand focus to the new
    // history view; on a later background retry, only when this launcher itself
    // is focused so we never steal focus from another pane.
    let focus_next = !was_waiting || focused_view == Some(view);
    match slot.filter(|s| !s.is_empty()) {
        Some(slot) => SwapPlan::ReplaceInPane {
            slot: slot.to_owned(),
            // `hal.layouts`' `replace_in_pane_tree` only focuses if this pane
            // is the active tab of the focused pane in the active workspace.
            focus_arg: true,
            focus_next,
        },
        None => SwapPlan::ShowInstead { focus_next },
    }
}

fn repo_context_for(
    here: &workspace::Here,
    folder: impl FnOnce(&workspace::Here) -> Option<String>,
) -> RepoContext {
    if here.remote() {
        let detail = match here {
            workspace::Here::Project(_) => REMOTE_PROJECT_NOT_HERE,
            _ => hal_sdk::remote::NOT_HERE,
        };
        return RepoContext::Remote(detail);
    }
    match folder(here).filter(|d| !d.is_empty()) {
        Some(dir) => RepoContext::Local(dir),
        None => RepoContext::Empty,
    }
}

fn try_resolve_launcher(
    launched: &mut HashMap<u64, String>,
    view: u64,
    ctx: impl FnOnce() -> RepoContext,
) -> LaunchOutcome {
    let slot = launched.entry(view);
    if let Entry::Occupied(dir) = &slot
        && !dir.get().is_empty()
    {
        return LaunchOutcome::AlreadyLaunched(dir.get().clone());
    }
    match ctx() {
        RepoContext::Local(dir) => {
            slot.insert_entry(dir.clone());
            LaunchOutcome::Resolved(dir)
        }
        RepoContext::Remote(detail) => LaunchOutcome::Remote(detail),
        RepoContext::Empty => LaunchOutcome::Empty,
    }
}

/// The repository of the workspace you're in: its thread's checkout's top
/// folder, else its project's folder. Never another workspace's thread.
fn active_repo() -> RepoContext {
    let here = workspace::here().or_active_thread();
    repo_context_for(&here, workspace::Here::folder)
}

fn remote_message(detail: &str) -> El {
    message("Git history isn't available here.", Some(detail))
}

fn empty_workspace_message() -> El {
    message(
        "No thread to show the history of.",
        Some(&format!(
            "Git history shows the repository of the thread this workspace shows, or of its project: \
             open a thread here or tag the workspace with a project, then open it again ({}).",
            hal_sdk::util::pretty_keys("cmd-alt-g")
        )),
    )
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

    /// Swap a resolved launcher pane (`hal.git-history:new`) to the concrete
    /// repository reference, using targeted `replace-in-pane` when the pane's
    /// slot is already known.
    fn swap_launcher(&mut self, view: u64, dir: &str, was_waiting: bool) {
        let launcher = Ref::new(ID, LAUNCHER).as_string();
        let history = Ref::new(ID, dir.to_owned()).as_string();
        let focused = if was_waiting { host::focused_view() } else { None };
        match plan_launcher_swap(self.panes.slot(view), focused, view, was_waiting) {
            SwapPlan::ReplaceInPane { slot, focus_arg, focus_next } => {
                let mut args = vec![slot, launcher, history];
                if focus_arg {
                    args.push("focus".to_owned());
                }
                if focus_next {
                    self.focus_next = true;
                }
                host::call_plugin("hal.layouts", "replace-in-pane", &args);
            }
            SwapPlan::ShowInstead { focus_next } => {
                host::call_plugin("hal.layouts", "show-instead", &[launcher, history]);
                if focus_next {
                    self.focus_next = true;
                }
            }
        }
    }

    fn kick(&mut self, ms: u32) {
        if !self.timer {
            self.timer = true;
            host::set_timer(ms, "work");
        }
    }

    /// Show a repository's history, and pick a commit in it.
    fn open(&mut self, dir: &str, commit: Option<String>) {
        self.repos.entry(dir.to_owned()).or_default();
        if let Some(commit) = commit {
            // Update any live pane showing this repo; otherwise remember for
            // the pane that opens.
            let mut applied = false;
            for key in self.panes.live_keys() {
                if let Some(pane) = self.panes.by_key_mut(&key)
                    && pane.dir == dir
                {
                    let found = pane
                        .commits
                        .iter()
                        .find(|c| c.hash.starts_with(&commit))
                        .map(|c| c.hash.clone());
                    pane.selected = Some(found.unwrap_or_else(|| commit.clone()));
                    if let Some(ix) = pane.selected_ix() {
                        host::scroll_to_child(&log_list(&key), ix as u32);
                    }
                    applied = true;
                }
            }
            if !applied {
                self.pending_commit.insert(dir.to_owned(), commit);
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
        let keys = self.panes.live_keys();
        for key in keys {
            self.run_log(&key);
            self.run_detail(&key);
        }
    }

    fn run_log(&mut self, pane_key: &str) {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return };
        let dir = pane.dir.clone();
        if dir.is_empty() {
            return;
        }
        let (skip, asked) = if pane.stale {
            // Again from the start: kill a page still coming.
            if let Some(id) = pane.loading.take() {
                process::kill(&id);
                process::forget(&id);
                self.jobs.remove(&id);
            }
            pane.stale = false;
            pane.more = false;
            pane.generation += 1;
            let picked = pane.selected_ix();
            pane.refind = picked.is_some() && !pane.query.searching();
            (0, refresh_count(pane.commits.len(), picked))
        } else if pane.more && !pane.done && pane.loading.is_none() {
            pane.more = false;
            (pane.commits.len(), PAGE)
        } else {
            return;
        };
        let args = git::log_args(&pane.query, skip, asked);
        let generation = pane.generation;
        let job = Job::Log { slot: pane_key.to_owned(), dir: dir.clone(), generation, skip, asked };
        match self.spawn(args, &dir, job) {
            Ok(id) => {
                if let Some(pane) = self.panes.by_key_mut(pane_key) {
                    pane.loading = Some(id);
                }
            }
            Err(err) => {
                if let Some(pane) = self.panes.by_key_mut(pane_key) {
                    if self.waiting {
                        pane.stale = true;
                    } else {
                        pane.error = Some(err);
                        pane.read = true;
                    }
                }
            }
        }
        host::request_render();
    }

    fn run_detail(&mut self, pane_key: &str) {
        let Some(pane) = self.panes.by_key(pane_key) else { return };
        let dir = pane.dir.clone();
        let Some(hash) = pane.selected.clone() else { return };
        let keep: HashSet<String> = self
            .panes
            .values()
            .filter(|p| p.dir == dir)
            .filter_map(|p| p.selected.clone())
            .collect();
        let Some(repo) = self.repos.get_mut(&dir) else { return };
        if !repo.details.contains_key(&hash) {
            repo.trim(&keep);
            repo.details.insert(hash.clone(), Loaded::Loading);
            let args = vec![
                "sh".to_owned(),
                "-c".to_owned(),
                git::DETAIL.to_owned(),
                "sh".to_owned(),
                hash.clone(),
            ];
            let job = Job::Detail { dir: dir.clone(), hash: hash.clone() };
            if let Err(err) = self.spawn(args, &dir, job)
                && let Some(repo) = self.repos.get_mut(&dir)
            {
                if self.waiting {
                    repo.details.remove(&hash);
                } else {
                    repo.details.insert(hash, Loaded::Failed(err));
                }
            }
            return;
        }
        let Some(pane) = self.panes.by_key(pane_key) else { return };
        let Some(repo) = self.repos.get(&dir) else { return };
        let Some((hash, file)) = pane.picked_file(repo) else { return };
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
        if let Some(repo) = self.repos.get_mut(&dir) {
            repo.diffs.insert(key.clone(), Loaded::Loading);
        }
        let job = Job::Diff { dir: dir.clone(), hash, file };
        if let Err(err) = self.spawn(args, &dir, job)
            && let Some(repo) = self.repos.get_mut(&dir)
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
            Job::Log { slot, dir, generation, skip, asked } => {
                // Prefer the pane that owns this exact in-flight process id
                // (handles interim `"view-<id>"` jobs whose pane migrated to a
                // real slot and went off screen before `git` exited).
                let resolved_slot = self.panes.resolve_key(&slot);
                let owner_slot = if self
                    .panes
                    .by_key(&resolved_slot)
                    .is_some_and(|p| p.loading.as_deref() == Some(id))
                {
                    Some(resolved_slot)
                } else {
                    self.panes
                        .iter_slots()
                        .find_map(|(s, p)| (p.loading.as_deref() == Some(id)).then(|| s.to_owned()))
                };
                let Some(owner_slot) = owner_slot else { return };
                let Some(pane) = self.panes.by_key_mut(&owner_slot) else { return };
                if pane.loading.as_deref() != Some(id) {
                    return;
                }
                pane.loading = None;
                if pane.dir != dir || pane.generation != generation {
                    return;
                }
                if ok {
                    pane.take(skip, asked, git::parse_log(&out));
                    if let Some(ix) = pane.selected_ix() {
                        host::scroll_to_child(&log_list(&owner_slot), ix as u32);
                    }
                } else {
                    pane.error = Some(failure(&out));
                    pane.read = true;
                    pane.done = true;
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
                        repo.details.insert(full.clone(), Loaded::Ready(detail));
                        for key in self.panes.live_keys() {
                            if let Some(pane) = self.panes.by_key_mut(&key)
                                && pane.dir == dir
                                && pane.selected.as_ref() == Some(&hash)
                            {
                                pane.selected = Some(full.clone());
                                if let Some(&ix) = pane.index.get(&full) {
                                    host::scroll_to_child(&log_list(&key), ix as u32);
                                }
                            }
                        }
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
                // Count the bytes read, not `out`: it leaves out a character `head` split.
                let cut = lines.len() > MAX_DIFF_LINES || output.offset >= git::DIFF_BYTES as u64;
                lines.truncate(MAX_DIFF_LINES);
                // The script's status is `head`'s: git's failure shows only in what it said.
                let ok = ok && !(lines.is_empty() && out.contains("fatal:"));
                self.next += 1;
                let rev = self.next;
                let key = (hash, file);
                let state = if ok {
                    Loaded::Ready(Diff { lines, rev, cut })
                } else {
                    Loaded::Failed(git::failure(&out))
                };
                self.revs.insert(rev, (dir, key.0.clone(), key.1));
                if let Some(Loaded::Ready(old)) = repo.diffs.insert(key, state) {
                    self.revs.remove(&old.rev);
                }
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
        let views = hal_sdk::panes::all_views();
        self.panes.sync_views(&views, ID);
        let had_waiting = !self.waiting_launchers.is_empty();
        self.launched.retain(|id, _| views.iter().any(|v| v.id == *id));
        self.waiting_launchers.retain(|id| views.iter().any(|v| v.id == *id));
        self.narrowed_views.retain(|id| views.iter().any(|v| v.id == *id));
        let offscreen = host::offscreen();
        let before = self.repos.len();
        // Views another device mounted count too (`all_views`), and so do
        // launchers that resolved to a repository without being swapped.
        let launched = &self.launched;
        self.repos.retain(|dir, repo| {
            let reference = Ref::new(ID, dir.clone()).as_string();
            !repo.drawn
                || views.iter().any(|v| v.reference == reference)
                || offscreen.contains(&reference)
                || launched.values().any(|d| d == dir)
        });
        let waiting_changed = had_waiting != !self.waiting_launchers.is_empty();
        if self.repos.len() != before {
            self.publish();
            self.declare();
        } else if waiting_changed {
            self.declare();
        }
    }

    /// Say what we care about (`subscribe`); cheap when it's the same as
    /// last time.
    fn declare(&self) {
        let wanted = plugin_interests(
            !self.waiting_launchers.is_empty(),
            self.repos.values().any(|r| r.indexed),
        );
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
            resolves_in_place: true,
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
    fn focus_pane(&self, pane_key: &str) {
        if let Some(view) = self.panes.view_for_key(pane_key) {
            host::focus_view_itself(view);
        } else if let Some((view, _)) = &self.view {
            host::focus_view_itself(*view);
        }
    }

    fn current_pane_key(&self) -> Option<String> {
        self.view.as_ref().map(|(v, _)| self.panes.key(*v))
    }

    /// Pick the `ix`-th commit of the list.
    fn select(&mut self, pane_key: &str, ix: usize) {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return };
        let Some(commit) = pane.commits.get(ix) else { return };
        pane.selected = Some(commit.hash.clone());
        if ix + NEAR_END >= pane.commits.len() && !pane.done {
            pane.more = true;
        }
        host::scroll_to_child(&log_list(pane_key), ix as u32);
        self.kick(DETAIL_MS);
    }

    fn step(&mut self, pane_key: &str, step: isize) {
        let Some(pane) = self.panes.by_key(pane_key) else { return };
        let len = pane.commits.len();
        if len == 0 {
            return;
        }
        // Nothing picked in the list yet: any step picks the first commit.
        let next = match pane.selected_ix() {
            Some(here) => here.saturating_add_signed(step).min(len - 1),
            None => 0,
        };
        self.select(pane_key, next);
    }

    /// Pick the commit with this hash, if the list has it (a parent).
    fn go_to(&mut self, pane_key: &str, hash: &str) {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return };
        match pane.index.get(hash).copied() {
            Some(ix) => self.select(pane_key, ix),
            None => {
                pane.selected = Some(hash.to_owned());
                self.kick(0);
            }
        }
    }

    /// Pick the commit's `ix`-th file and show its diff.
    fn pick_file(&mut self, pane_key: &str, ix: usize) {
        let Some((dir, hash)) =
            self.panes.by_key(pane_key).and_then(|p| Some((p.dir.clone(), p.selected.clone()?)))
        else {
            return;
        };
        let Some(count) = self.repos.get(&dir).and_then(|r| r.detail(&hash)).map(|d| d.files.len())
        else {
            return;
        };
        if ix >= count {
            return;
        }
        if let Some(pane) = self.panes.by_key_mut(pane_key) {
            pane.files.insert(hash, ix);
        }
        // The info box's children: the commit, the files' heading, then a row per file.
        host::scroll_to_child(&info_box(pane_key), (ix + 2) as u32);
        self.kick(0);
    }

    fn step_file(&mut self, pane_key: &str, step: isize) {
        let Some(pane) = self.panes.by_key(pane_key) else { return };
        let Some(repo) = self.repos.get(&pane.dir) else { return };
        let Some((_, file)) = pane.picked_file(repo) else { return };
        if let Some(ix) = file.checked_add_signed(step) {
            self.pick_file(pane_key, ix);
        }
    }

    fn search(&mut self, pane_key: &str, text: &str) {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return };
        if pane.query.search == text {
            return;
        }
        text.clone_into(&mut pane.query.search);
        pane.restart();
        // Cleared by the ✕ or Esc; typed text is already there.
        if text.is_empty() {
            host::set_input_text(&search_input(pane_key), "");
        }
        self.kick(0);
    }

    fn toggle_all(&mut self, pane_key: &str) {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return };
        let all = !pane.query.all;
        pane.query.all = all;
        pane.restart();
        // Remember as the default for new panes.
        self.all = all;
        host::kv_set(ALL_KEY, all.then_some("on"));
        self.kick(0);
    }

    fn picked_commit(&self, pane_key: &str) -> Option<(String, String)> {
        let pane = self.panes.by_key(pane_key)?;
        let hash = pane.selected.clone()?;
        let subject = match pane.index.get(&hash) {
            Some(&ix) => pane.commits[ix].subject.clone(),
            None => self
                .repos
                .get(&pane.dir)
                .and_then(|r| r.detail(&hash))
                .map(|d| d.subject.clone())
                .unwrap_or_default(),
        };
        Some((hash, subject))
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        // The file's whole path, which may have a `|` of its own.
        if name == "open-file" {
            host::open(&Ref::file(arg.to_owned()).as_string(), Placement::Beside);
            return;
        }
        if name == "focus" {
            if let Ok(view) = arg.parse() {
                host::focus_view_itself(view);
            }
            return;
        }
        if name == "copy" {
            copy_hash(arg);
            return;
        }
        let Some(pane_key) = self.current_pane_key() else { return };
        match name {
            "select" => {
                if let Ok(ix) = arg.parse() {
                    self.select(&pane_key, ix);
                    self.focus_pane(&pane_key);
                }
            }
            "go" => self.go_to(&pane_key, arg),
            "file" => {
                if let Ok(ix) = arg.parse() {
                    self.pick_file(&pane_key, ix);
                }
            }
            "step-file" => {
                if let Ok(step) = arg.parse() {
                    self.step_file(&pane_key, step);
                }
            }
            "more" => {
                if let Some(pane) = self.panes.by_key_mut(&pane_key) {
                    pane.more = true;
                    self.kick(0);
                }
            }
            "refresh" => {
                let dir = self.panes.by_key_mut(&pane_key).map(|p| {
                    p.restart();
                    p.dir.clone()
                });
                if let Some(dir) = dir
                    && let Some(repo) = self.repos.get_mut(&dir)
                {
                    // Errors may have been passing (a lock); details don't change.
                    repo.details.retain(|_, d| !matches!(d, Loaded::Failed(_)));
                    repo.diffs.retain(|_, d| !matches!(d, Loaded::Failed(_)));
                }
                self.kick(0);
            }
            "all" => self.toggle_all(&pane_key),
            "clear-search" => self.search(&pane_key, ""),
            _ => {}
        }
    }

    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }

    fn key(&mut self, input: &InputState, key: &str) {
        let Some(name) = self.keys.resolve(&KEYS, input, key) else {
            return;
        };
        let Some(pane_key) = self.current_pane_key() else { return };
        let page = PAGE_ROWS as isize;
        match name {
            "next" => self.step(&pane_key, 1),
            "prev" => self.step(&pane_key, -1),
            "page-down" => self.step(&pane_key, page),
            "page-up" => self.step(&pane_key, -page),
            "first" => self.select(&pane_key, 0),
            "last" => {
                let len = self.panes.by_key(&pane_key).map_or(0, |p| p.commits.len());
                if len > 0 {
                    self.select(&pane_key, len - 1);
                }
            }
            "next-file" => self.step_file(&pane_key, 1),
            "prev-file" => self.step_file(&pane_key, -1),
            "parent" => {
                let parent = self.panes.by_key(&pane_key).and_then(|p| {
                    let hash = p.selected.as_ref()?;
                    match p.index.get(hash) {
                        Some(&ix) => p.commits[ix].parents.first().cloned(),
                        None => self.repos.get(&p.dir)?.detail(hash)?.parents.first().cloned(),
                    }
                });
                if let Some(parent) = parent {
                    self.go_to(&pane_key, &parent);
                }
            }
            "search" => host::focus_input(&search_input(&pane_key)),
            "all" => self.toggle_all(&pane_key),
            "refresh" => self.action("refresh"),
            "copy" => {
                if let Some((hash, _)) = self.picked_commit(&pane_key) {
                    copy_hash(&hash);
                }
            }
            "mention" => {
                if let Some((hash, subject)) = self.picked_commit(&pane_key) {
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

/// Per-pane element ids (inputs, scroll containers, lists and splits).
fn log_list(pane_key: &str) -> String {
    format!("log:{pane_key}")
}

fn search_input(pane_key: &str) -> String {
    format!("{SEARCH_PREFIX}{pane_key}")
}

fn info_box(pane_key: &str) -> String {
    format!("{INFO_PREFIX}{pane_key}")
}

fn split_id(pane_key: &str) -> String {
    format!("split:{pane_key}")
}

fn detail_split_id(pane_key: &str) -> String {
    format!("detail-split:{pane_key}")
}

fn diff_list(pane_key: &str, rev: u64) -> String {
    format!("diff:{pane_key}:{rev}")
}

// ---- Views ---------------------------------------------------------------------------

impl History {
    fn history(&mut self, view: &ViewInfo, pane_key: &str, dir: &str) -> El {
        let Some(pane) = self.panes.by_key(pane_key) else { return div() };
        let Some(repo) = self.repos.get(dir) else { return div() };
        let wide = view.width == 0. || view.width >= 760.;
        let toolbar = self.toolbar(pane_key, dir, pane);
        let log = self.log_pane(pane_key, dir, pane);
        let detail = self.detail_pane(pane_key, dir, pane, repo);
        let body = if wide {
            split(split_id(pane_key), Axis::Horizontal, pane.split.clone()).child(log).child(detail)
        } else {
            split(split_id(pane_key), Axis::Vertical, pane.split.clone()).child(log).child(detail)
        };
        let focused = self.focused_view == FocusState::Known(Some(view.id));
        let hint_bar = keys::hint_bar(focused, || {
            [
                (format!("{}{}", keys::label("prev"), keys::label("next")), "commits"),
                (format!("{}{}", keys::label("prev-file"), keys::label("next-file")), "files"),
                (keys::label("parent"), "parent"),
                (keys::label("search"), "search"),
                (keys::label("copy"), "copy hash"),
                (keys::label("mention"), "mention"),
            ]
        });
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(body))
            .child(hint_bar)
    }

    fn toolbar(&self, pane_key: &str, dir: &str, pane: &PaneState) -> El {
        let searching = pane.query.searching();
        let found = if searching && pane.read && pane.loading.is_none() {
            let n = pane.commits.len();
            let more = if pane.done { "" } else { "+" };
            Some(format!("{n}{more} found"))
        } else {
            None
        };
        let all_tip =
            format!("Every branch and tag, not just HEAD's history ({})", keys::label("all"));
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
            .when_some(pane.head.clone(), |d, head| {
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
                            text_input(
                                search_input(pane_key),
                                format!("Search messages ({})", keys::label("search")),
                            )
                            .max_lines(1)
                            .intercept(&["escape", "enter", "up", "down"]),
                        ),
                    )
                    .when(searching, |d| {
                        d.child(
                            icon_button("x").tooltip("Clear the search").on_click("clear-search"),
                        )
                    }),
            )
            .when_some(found, |d, found| d.child(text(found).text_xs().text_color("text-muted").nowrap()))
            .child(div().flex_1())
            .when(pane.loading.is_some(), |d| d.child(spinner()))
            .child(tick("All branches", pane.query.all).tooltip(all_tip).on_click("all"))
            .child(icon_button("refresh").tooltip("Ask git again (r)").on_click("refresh"))
    }

    fn log_pane(&self, pane_key: &str, dir: &str, pane: &PaneState) -> El {
        let body = if self.waiting {
            message(
                "Waiting for you to let Git history run git.",
                Some("The app asked; it only reads the repository."),
            )
        } else if !pane.read {
            div()
                .p(16.)
                .flex_row()
                .gap(8.)
                .items_center()
                .child(spinner())
                .child(text("Reading the history…").text_sm().text_color("text-muted"))
        } else if let (Some(err), true) = (&pane.error, pane.commits.is_empty()) {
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
        } else if pane.commits.is_empty() {
            match pane.query.searching() {
                true => message(
                    "No commits match.",
                    Some(
                        "The search looks through commit messages; start with author: for authors.",
                    ),
                ),
                false => message("No commits yet.", None),
            }
        } else {
            let mut keys = pane.row_keys();
            if !pane.done {
                keys.push(format!("more#{}#{}", pane.generation, pane.loading.is_some()));
            }
            list(log_list(pane_key), keys, false)
        };
        div().size_full().flex_col().child(div().flex_1().min_h_0().child(body))
    }

    /// A row of the commit list: `<generation>#<index>[*]`, or the
    /// "more" row at the end.
    fn commit_row(&mut self, view: &ViewInfo, pane_key: &str, key: &str) -> El {
        let Some(pane) = self.panes.by_key_mut(pane_key) else { return div() };
        if let Some(rest) = key.strip_prefix("more#") {
            let loading = rest.ends_with("true");
            if !loading && !pane.done {
                pane.more = true;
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
                .on_click("more");
        }
        let selected = key.ends_with('*');
        let Some(ix) =
            key.trim_end_matches('*').split_once('#').and_then(|(_, ix)| ix.parse::<usize>().ok())
        else {
            return div();
        };
        // Drawing near the end: read the next page.
        if ix + NEAR_END >= pane.commits.len() && !pane.done && pane.loading.is_none() && !pane.more
        {
            pane.more = true;
            self.kick(0);
        }
        let Some(pane) = self.panes.by_key(pane_key) else { return div() };
        let (Some(commit), Some(row)) = (pane.commits.get(ix), pane.rows.get(ix)) else {
            return div();
        };
        let width = view.width * pane.split.first().copied().unwrap_or(0.5);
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
            .pr(SCROLLBAR_GUTTER)
            .when(selected, |d| d.bg("selection"))
            .when(!selected, |d| d.hover(|s| s.bg("surface-hover")))
            .on_click(action("select", ix))
            .when(!pane.query.searching(), |d| d.child(graph_cell(row, pane.widest, merge)))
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

    fn detail_pane(&self, pane_key: &str, dir: &str, pane: &PaneState, repo: &RepoCache) -> El {
        let Some(hash) = pane.selected.as_deref() else {
            return div();
        };
        let detail = match repo.details.get(hash) {
            Some(Loaded::Ready(detail)) => detail,
            Some(Loaded::Failed(err)) => {
                return message(&format!("git couldn't show {}.", git::short(hash)), Some(err));
            }
            _ => return div().p(16.).child(spinner()),
        };
        let picked = pane.picked_file(repo).map(|(_, ix)| ix);
        let mut info = vec![commit_info(detail)];
        info.push(files_heading(detail));
        info.extend(
            detail.files.iter().enumerate().map(|(ix, f)| file_row(ix, f, Some(ix) == picked)),
        );
        let info =
            div().id(info_box(pane_key)).size_full().scroll_y().flex_col().pb(8.).children(info);
        let diff = match picked {
            Some(ix) => {
                diff_pane(pane_key, dir, repo.diffs.get(&(hash.to_owned(), ix)), detail, ix)
            }
            None => message(
                "No files changed.",
                Some("An empty commit, or a merge that took its first parent as it was."),
            ),
        };
        split(detail_split_id(pane_key), Axis::Vertical, pane.detail_split.clone())
            .child(info)
            .child(diff)
    }
}

/// The commit's `ix`-th file, and its diff (`None` until it's asked for).
fn diff_pane(
    pane_key: &str,
    dir: &str,
    diff: Option<&Loaded<Diff>>,
    detail: &Detail,
    ix: usize,
) -> El {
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
                        .child(folder.to_owned()),
                ),
        )
        .child(counts(file).flex_none())
        .child(
            text(format!("{} of {}", ix + 1, detail.files.len()))
                .flex_none()
                .text_xs()
                .text_color("text-faint"),
        )
        .child(arrow_button("↑", "Previous file ([)").on_click(action("step-file", -1)))
        .child(arrow_button("↓", "Next file (])").on_click(action("step-file", 1)))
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
                    diff_list(pane_key, diff.rev),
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
fn commit_info(d: &Detail) -> El {
    let hash =
        div().flex_row().items_center().gap(6.).text_xs().mono().text_color("text-faint").child(
            div()
                .text_color("text-muted")
                .hover(|s| s.text_color("text"))
                .tooltip("Copy the hash (y)")
                .on_click(action("copy", &d.hash))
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
                    .on_click(action("go", p))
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

fn file_row(ix: usize, file: &FileChange, selected: bool) -> El {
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
        .on_click(action("file", ix))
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
        .child(counts(file).flex_none())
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

export_plugin!(History);

/// Plugin-wide interests: `Topic::Threads` is only included while at least one
/// unresolved launcher is waiting for a local workspace thread/project.
fn plugin_interests(has_waiting_launchers: bool, has_indexed_repos: bool) -> Vec<Interest> {
    let mut wanted = vec![
        // Histories closed (`ViewsChanged`), focus tracking (`FocusChanged`).
        Interest::all(Topic::Views),
        // The user letting us run git (`PluginsChanged`, while `waiting`).
        Interest::all(Topic::Plugins),
        // Rebound keys (`KeybindingsChanged`).
        Interest::all(Topic::Keybindings),
    ];
    if has_waiting_launchers {
        // An unresolved launcher waits for the workspace's thread/project.
        wanted.push(Interest::all(Topic::Threads));
    }
    if has_indexed_repos {
        // The repositories shown moving (`GitChanged`).
        wanted.push(Interest::all(Topic::Files));
    }
    wanted
}

/// Per-view render interests for a pinned repository view once bound.
fn pinned_view_interests() -> [Interest; 2] {
    [Interest::all(Topic::Plugins), Interest::all(Topic::Keybindings)]
}

/// Per-view render interests for a launcher view (reads `active_repo()` and
/// triggers the initial `search_files` index).
fn launcher_view_interests() -> [Interest; 5] {
    [
        Interest::all(Topic::Threads),
        Interest::all(Topic::Views),
        Interest::all(Topic::Plugins),
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Files),
    ]
}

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

    fn fresh(pane: &PaneState) -> Vec<String> {
        let selected = pane.selected_ix();
        (0..pane.commits.len())
            .map(|ix| row_key(pane.generation, ix, Some(ix) == selected))
            .collect()
    }

    #[test]
    fn row_keys_follow_the_list_and_the_pick() {
        let mut pane = PaneState::new("/r".into(), false, vec![0.45, 0.55], vec![0.4, 0.6]);
        pane.take(0, 2, vec![commit("a"), commit("b")]);
        assert_eq!(pane.row_keys(), fresh(&pane));
        assert!(pane.row_keys()[0].ends_with('*'));
        pane.selected = Some("b".into());
        assert_eq!(pane.row_keys(), fresh(&pane));
        pane.take(2, 2, vec![commit("c")]);
        assert_eq!(pane.row_keys(), fresh(&pane));
        // Read again from the start: a new generation, fewer commits.
        pane.take(0, 2, vec![commit("c")]);
        assert_eq!(pane.row_keys(), fresh(&pane));
        assert_eq!(pane.row_keys().len(), 1);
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
        let mut pane = PaneState::new("/r".into(), false, vec![0.45, 0.55], vec![0.4, 0.6]);
        pane.take(0, 2, vec![commit("a"), commit("b")]);
        pane.selected = Some("z".into());
        pane.refind = true;
        // Read again: two commits, more to come, the pick not among them.
        pane.take(0, 2, vec![commit("a"), commit("b")]);
        assert!(pane.refind && pane.more);
        pane.more = false;
        pane.take(2, 2, vec![commit("y"), commit("z")]);
        assert!(!pane.refind && !pane.more);
        assert_eq!(pane.selected_ix(), Some(3));
    }

    #[test]
    fn splits_load_only_when_they_make_sense() {
        let parse = |s: &str| split_sizes(&json::Value::parse(s).unwrap());
        assert_eq!(parse("[0.3, 0.7]"), Some(vec![0.3, 0.7]));
        assert_eq!(parse("[1]"), None);
        assert_eq!(parse("[0.5, -1]"), None);
        assert_eq!(parse("\"abc123\""), None);
    }

    #[test]
    fn repo_context_distinguishes_local_remote_and_empty() {
        let local_thread = workspace::Here::Thread("t1".into());
        assert_eq!(
            repo_context_for(&local_thread, |_| Some("/repo/.hal/worktrees/wt".into())),
            RepoContext::Local("/repo/.hal/worktrees/wt".into())
        );

        let local_project = workspace::Here::Project("/repo".into());
        assert_eq!(
            repo_context_for(&local_project, |_| Some("/repo".into())),
            RepoContext::Local("/repo".into())
        );

        let remote_thread = workspace::Here::Thread("remote:srv1:r1".into());
        assert_eq!(
            repo_context_for(&remote_thread, |_| unreachable!("remote never queries folder")),
            RepoContext::Remote(hal_sdk::remote::NOT_HERE)
        );

        let remote_project = workspace::Here::Project("remote:srv1:/srv/app".into());
        assert_eq!(
            repo_context_for(&remote_project, |_| unreachable!("remote never queries folder")),
            RepoContext::Remote(REMOTE_PROJECT_NOT_HERE)
        );

        assert_eq!(repo_context_for(&workspace::Here::Nothing, |_| None), RepoContext::Empty);
        assert_eq!(repo_context_for(&local_project, |_| Some(String::new())), RepoContext::Empty);
    }

    #[test]
    fn unresolved_launcher_retries_until_workspace_resolves_locally() {
        let mut launched = HashMap::new();

        // First render in an empty workspace: returns Empty and does NOT stick in `launched`.
        assert_eq!(
            try_resolve_launcher(&mut launched, 7, || RepoContext::Empty),
            LaunchOutcome::Empty
        );
        assert!(!launched.contains_key(&7));

        // Second render in a remote workspace: returns Remote and still does NOT stick.
        assert_eq!(
            try_resolve_launcher(&mut launched, 7, || {
                RepoContext::Remote(hal_sdk::remote::NOT_HERE)
            }),
            LaunchOutcome::Remote(hal_sdk::remote::NOT_HERE)
        );
        assert!(!launched.contains_key(&7));

        // Third render after tagging the workspace with a local project: resolves & records.
        assert_eq!(
            try_resolve_launcher(&mut launched, 7, || RepoContext::Local("/repo".into())),
            LaunchOutcome::Resolved("/repo".into())
        );
        assert_eq!(launched.get(&7).map(String::as_str), Some("/repo"));

        // Fourth render: already launched, doesn't re-invoke ctx or re-swap.
        assert_eq!(
            try_resolve_launcher(&mut launched, 7, || unreachable!("already launched")),
            LaunchOutcome::AlreadyLaunched("/repo".into())
        );
    }

    #[test]
    fn swap_launcher_focus_decision_handles_first_render_and_background_retry() {
        // Initial first-render resolution with known slot: `focused_view()` may
        // still point at the pane picker (999), so pass `"focus"` AND set
        // `focus_next` so the newly opened history pane gets keyboard focus.
        assert_eq!(
            plan_launcher_swap(Some("pane-3"), Some(999), 10, false),
            SwapPlan::ReplaceInPane { slot: "pane-3".into(), focus_arg: true, focus_next: true }
        );

        // Initial first-render resolution before slot is known: `show-instead` + focus.
        assert_eq!(
            plan_launcher_swap(None, Some(999), 10, false),
            SwapPlan::ShowInstead { focus_next: true }
        );

        // Later background retry while another pane (20) is focused: still pass
        // `"focus"` to `replace-in-pane` (layouts only focuses if this pane is
        // focused), and keep `focus_next` false so we don't steal focus.
        assert_eq!(
            plan_launcher_swap(Some("pane-3"), Some(20), 10, true),
            SwapPlan::ReplaceInPane { slot: "pane-3".into(), focus_arg: true, focus_next: false }
        );

        // Later retry while this launcher view itself is focused: take focus.
        assert_eq!(
            plan_launcher_swap(Some("pane-3"), Some(10), 10, true),
            SwapPlan::ReplaceInPane { slot: "pane-3".into(), focus_arg: true, focus_next: true }
        );
    }

    #[test]
    fn plugin_interests_drop_threads_when_not_waiting() {
        let idle_plugin: Vec<Topic> =
            plugin_interests(false, false).into_iter().map(|i| i.topic).collect();
        assert!(!idle_plugin.contains(&Topic::Threads));
        assert!(!idle_plugin.contains(&Topic::Files));

        let waiting_plugin: Vec<Topic> =
            plugin_interests(true, true).into_iter().map(|i| i.topic).collect();
        assert!(waiting_plugin.contains(&Topic::Threads));
        assert!(waiting_plugin.contains(&Topic::Files));
    }
}
