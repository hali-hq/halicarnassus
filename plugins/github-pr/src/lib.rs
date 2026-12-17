//! A GitHub pull request in a pane (`hal.github-pr:<owner>/<repo>#<n>`): a
//! header with its title, author, branches, size and checks, then three
//! tabs. Summary has its reviewers, labels and description; Timeline its
//! commits, comments and reviews, newest first; Code its changed files,
//! and the diff of the file picked there.
//!
//! *GitHub pull request* (⌥⌘P, ⌘K, or a new pane's launcher
//! `hal.github-pr:new`) opens the pull request of the branch checked out in
//! the workspace you're in, and shows the list of pull requests while `gh`
//! looks, or if there's none ([`list`]: yours, those waiting on your
//! review, a repository's; a box there opens one by URL, `owner/repo#123`,
//! number or branch). `/` in a pull request shows the list. Claude opens one
//! with `hal call github-pr open <which>`. Links to pull requests on
//! github.com open here too (`manifest.links`).
//!
//! GitHub's `gh` CLI does the talking, run as the user, so the plugin needs
//! the "process" capability (see [`gh`] for what it asks). A pull request
//! is read when it's shown. While an open one is on screen, `gh event
//! listen` follows it, and it's read again a moment after GitHub says it
//! changed: a review, a push, a state change, a conflict, a check suite
//! finishing ([`gh::EVENTS`]), or the stream (re)attaching, which may have
//! missed some. GitHub sends no event for comments, labels or reviewers
//! asked for, so a pull request is also read when its pane gets the keyboard
//! (if it's [`FOCUS_STALE_SECS`] old), and `r` reads it now. Where `gh` can't
//! listen (an older `gh`, events not enabled for the account, GitHub
//! Enterprise), it's read every minute instead, every 15 s while checks
//! run. Listeners stop once no pane or tab shows the pull request (or when it
//! merges/closes); watched open pull requests keep listening across hidden
//! tabs and workspaces so submitted reviews notify via `host::notify`, while
//! non-review events wait until the pane returns on screen. Changed files are
//! read when the Code tab is first shown, and again when the head commit
//! moves; a file's patch when it's picked.

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::{self, Panes},
    process::{self, Output, Spawn},
    util::ago,
    *,
};

mod drawer;
mod gh;
mod issues;
mod list;
mod phone;
mod threads;
mod view;

use list::{Ask, FolderState, LaunchState, List, ProbeRetry, RepoProbe, ScopeMode};

use gh::{DiffLine, FileChange, Key, MergeMethod, Pr, ReviewKind};

const ID: &str = "hal.github-pr";
const PANE: &str = "pr";
/// The launcher's id (`hal.github-pr:new`): a new pane's picker and ⌘K
/// list it; a pane asked to show it shows the workspace's branch's pull
/// request, or asks which to show.
const LAUNCHER: &str = "new";
/// The command that opens the Issues pane.
const ISSUES_COMMAND: &str = "issues";
/// The list of pull requests (`hal.github-pr:list`), with a pane title of
/// its own. `/` in a pull request shows it; Esc there goes back.
const LIST: &str = "list";
/// The command's title and the launcher's, so ⌘K lists them as one row.
const TITLE: &str = "GitHub pull request";
/// What the pane and its command are found by in ⌘K and a new pane's picker.
const KEYWORDS: [&str; 5] = ["github", "pr", "pull request", "review", "gh"];
/// GitHub pull request links, which open here instead of in the browser.
const LINKS: &str = "https://github.com/*/*/pull/*";
/// How often a pull request on screen is read again where `gh` can't listen
/// for its events, and while checks run.
const REFRESH_SECS: u64 = 60;
const REFRESH_RUNNING_SECS: u64 = 15;
/// How long after an event the pull request is read, so a burst of them
/// (check suites finishing together) costs one read.
const SETTLE_MS: u32 = 1500;
/// A pane getting the keyboard reads its pull request if it was read longer
/// ago than this: GitHub sends no event for comments.
const FOCUS_STALE_SECS: u64 = 30;
/// A listener that exits sooner than this after starting, however it exits,
/// isn't started again: it would loop.
const LISTEN_MIN_SECS: u64 = 10;
/// A pull request shown again is read again in the background if its copy
/// is older than this (it's shown meanwhile: stale while revalidating).
const REVALIDATE_SECS: u64 = 5;
/// Pull requests kept in memory once no pane shows them, and on disk (`kv`,
/// under `cache:` keys in the sibling cache file).
const MEMORY_PRS: usize = 40;
const STORED_PRS: usize = 20;
/// `kv` (`cache:` sibling file): prefix for stored pull requests.
const PR_PREFIX: &str = "cache:pr:";
/// `kv` (`cache:` sibling file): the newest stored pull requests' names, a line each.
const PR_INDEX: &str = "cache:pr-index";
const LEGACY_PR_PREFIX: &str = "pr:";
const LEGACY_PR_INDEX: &str = "pr-index";
/// Settings panel name.
const SETTINGS: &str = "settings";
/// `kv`: global toggle for submitted-review notifications ("off" disables; default on).
const NOTIFY_REVIEWS_KEY: &str = "notify-reviews";
/// `kv`: per-PR watch/mute overrides (`owner/repo#n\ton|off`, newest first).
const WATCH_OVERRIDES_KEY: &str = "notify-pr-overrides";
/// Maximum per-PR notification overrides kept in `kv`.
const MAX_WATCH_OVERRIDES: usize = 100;
/// `kv`: thread↔PR links the user explicitly unlinked (`thread_id\tpr_name`).
const DISMISSED_LINKS_KEY: &str = "unlinked-threads";
/// Maximum dismissed links kept in `kv`.
const MAX_DISMISSED_LINKS: usize = 200;
/// A read of the pull request that hasn't answered in this long is given up.
const GIVE_UP_SECS: u64 = 60;
/// Lines of one file's diff shown at most.
const MAX_DIFF_LINES: usize = 20_000;

/// Keys taken while a pull request view has the keyboard: (name, title,
/// defaults). The arrows are left to scroll the view.
const KEYS: [(&str, &str, &[&str]); 24] = [
    ("summary", "Pull request: Summary tab (in the list: Mine)", &["1"]),
    ("timeline", "Pull request: Timeline tab (in the list: Review requested)", &["2"]),
    ("code", "Pull request: Code tab (in the list: Open)", &["3"]),
    ("next-file", "Pull request: Next changed file (in the list: next one)", &["j", "]"]),
    ("prev-file", "Pull request: Previous changed file (in the list: previous one)", &["k", "["]),
    ("show-file", "Pull request: Show the file's diff (in the list: open it)", &["enter", "l"]),
    ("scope", "Pull requests: Pick the repository the list shows", &["s"]),
    ("back", "Pull request: Back to the changed files", &["h", "backspace"]),
    ("checks", "Pull request: Show or hide the checks", &["c"]),
    ("description", "Pull request: Fold or unfold the description", &["d"]),
    ("review", "Pull request: Review (approve, request changes, comment)", &["a"]),
    ("comment", "Pull request: Write a comment", &["shift-c"]),
    ("merge", "Pull request: Merge (asks to confirm)", &["m"]),
    ("resolve-conflicts", "Pull request: Resolve conflicts in a thread", &["x"]),
    ("review-thread", "Pull requests: Open linked thread or review in a new thread", &["t"]),
    ("refresh", "Pull request: Refresh", &["r"]),
    ("next-tab", "Pull request: Next tab (in the list: Mine, Review requested, Open)", &["tab"]),
    ("prev-tab", "Pull request: Previous tab", &["shift-tab"]),
    ("web", "Pull request: Open it on GitHub", &["o"]),
    ("copy-checkout", "Pull request: Copy its `gh pr checkout` command", &["y"]),
    ("other", "Pull request: The list of pull requests (in the list: search)", &["/"]),
    // Claimed only while a list has the keyboard (or Esc dismisses a form): elsewhere they scroll.
    ("list-down", "Pull requests: Next in the list", &["down"]),
    ("list-up", "Pull requests: Previous in the list", &["up"]),
    ("list-back", "Pull requests: Back to the pull request (or cancel review/merge)", &["escape"]),
];

/// Keys a pull request view leaves alone (they scroll it, or close things).
const LIST_ONLY_KEYS: [&str; 3] = ["list-down", "list-up", "list-back"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Summary,
    Timeline,
    Code,
}

impl Tab {
    const ALL: [(Tab, &'static str); 3] =
        [(Tab::Summary, "Summary"), (Tab::Timeline, "Timeline"), (Tab::Code, "Code")];

    fn name(self) -> &'static str {
        match self {
            Tab::Summary => "summary",
            Tab::Timeline => "timeline",
            Tab::Code => "code",
        }
    }

    fn parse(s: &str) -> Option<Tab> {
        Tab::ALL.iter().map(|(t, _)| *t).find(|t| t.name() == s)
    }

    /// The tab `by` along from this one, round the end.
    fn step(self, by: isize) -> Tab {
        let at = Tab::ALL.iter().position(|(t, _)| *t == self).unwrap_or(0);
        Tab::ALL[at.saturating_add_signed(by + 3) % 3].0
    }
}

enum Loaded<T> {
    Loading,
    Failed(String),
    Ready(T),
}

struct Patch {
    lines: Vec<DiffLine>,
    /// Names the diff's list and its rows.
    rev: u64,
    /// Lines were left out ([`MAX_DIFF_LINES`]).
    cut: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MutationKind {
    Comment,
    Review(ReviewKind),
    Merge(MergeMethod),
}

struct PendingMutation {
    id: String,
    kind: MutationKind,
    started: u64,
    slot: String,
    view: u64,
}

/// One pull request, as shown.
#[derive(Default)]
struct PrState {
    /// What GitHub said last (kept while it's read again).
    pr: Option<Pr>,
    /// The last read failed.
    error: Option<String>,
    /// The read under way: its process, and when it started (Unix seconds).
    reading: Option<(String, u64)>,
    /// A write under way (comment, review, merge): at most one per PR.
    mutating: Option<PendingMutation>,
    /// The last comment, review, merge or conflict-resolution error.
    action_error: Option<String>,
    /// The user asked for the read under way (`r`): the header shows it.
    asked: bool,
    /// When it was last read (Unix seconds; 0: never).
    fetched: u64,
    files: Option<Loaded<Vec<FileChange>>>,
    /// By path, for the head commit read last.
    patches: HashMap<String, Loaded<Patch>>,
    /// Bumped when the files are read again, so the file list's rows are
    /// drawn again.
    files_rev: u64,
    /// Bumped when the files and patches read are dropped (new commits, or
    /// `r`): answers to reads started before are for an older head.
    generation: u64,
    /// Bumped when the pull request read differs, so the timeline's rows
    /// are drawn again.
    timeline_rev: u64,
    /// `gh event listen` following it while on screen or watched in a tab.
    listener: Option<Listener>,
    /// `gh` couldn't listen for its events: it's read on a timer instead.
    no_events: bool,
    /// An event said it changed: read it once the burst settles.
    stale: bool,
    /// A `review.submitted` event arrived and hasn't been fetched yet.
    review_event_pending: bool,
    /// A `state.changed` event arrived (so hidden tabs notice merges/closes).
    state_event_pending: bool,
    /// A pane shows it, on screen or behind a tab (the catalog lists it).
    in_panes: bool,
    /// It was drawn since it last left the screen (cleared then, so being
    /// shown again reads it again).
    on_screen: bool,
    /// When it was last drawn (Unix seconds): the oldest go first.
    last_shown: u64,
}

/// Inline action panel open in a pull request pane (mutually exclusive).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Overlay {
    Review,
    /// Snapshots `head_oid` when the user opens confirmation, so a push
    /// arriving while they confirm can never be merged silently.
    Merge {
        head_oid: String,
    },
    Resolve,
    ReviewThread,
}

/// How one pane shows the pull request it shows: its own, so two panes
/// (in two workspaces, say) don't move together. Kept by the pane's slot
/// (`pane-3`), which outlives its view while its workspace is off screen.
#[derive(Default)]
struct PrUi {
    /// The pull request it's about; another one starts afresh.
    name: String,
    tab: Tab,
    /// The description is folded.
    body_folded: bool,
    /// Timeline comments and reviews expanded in this pane (collapsed by default).
    expanded_comments: HashSet<String>,
    checks_open: bool,
    /// The picked file, and whether its diff is shown (in a narrow pane,
    /// instead of the list).
    file: usize,
    showing_diff: bool,
    /// Inline review, merge confirmation or conflict-resolution card open now.
    overlay: Option<Overlay>,
    review_kind: ReviewKind,
    review_draft: String,
    /// The Timeline's comment box draft.
    comment_draft: String,
    merge_method: Option<MergeMethod>,
    /// Bumped when a comment or review is posted: the phone's boxes are
    /// named by it, so a new name clears them there.
    input_gen: u32,
}

impl PrUi {
    fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }
}

/// Per-pane UI state (keyed by layout slot via [`Panes`]): both how the pane
/// shows a pull request and its list state (kept while showing a PR so `/`
/// comes back to the same tab and highlight).
#[derive(Default)]
struct PaneState {
    pr: Option<PrUi>,
    ask: Option<Ask>,
    /// A phone view's own state ([`phone`]).
    phone: Option<phone::PhoneUi>,
}

/// A `gh event listen` process following a pull request.
struct Listener {
    id: String,
    lines: process::Lines,
    /// When it started (Unix seconds).
    started: u64,
    /// It has said it's listening (and says so again when it reconnects).
    attached: bool,
}

impl PrState {
    /// Drop the files and patches read: they're out of date.
    fn forget_files(&mut self) {
        self.files = None;
        self.patches.clear();
        self.generation += 1;
    }
}

/// Targeted pane metadata captured when a launcher starts `gh pr view`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LaunchTarget {
    /// Layout slot of the originating pane (survives workspace switches).
    pub slot: String,
    /// Expected reference in that pane (`hal.github-pr:new`).
    pub shown: String,
    /// Pane's [`Ask::launch_gen`] when the lookup started; mismatches mean a
    /// manual user action superseded the lookup.
    pub generation: u64,
}

enum Job {
    /// Reading a pull request; `bool` is true when triggered by a live
    /// `review.submitted` event so newly submitted reviews notify the user.
    Pr(String, bool),
    /// The files of a pull request, for its files' generation.
    Files(String, u64),
    /// A file's patch: the pull request, its files' generation, the path.
    Patch(String, u64, String),
    /// Find a pull request's URL. With a target: the branch's, the launcher
    /// looking there, which may well have none. Without: Claude asked, so open
    /// it where the layout likes.
    Resolve(Option<LaunchTarget>),
    AgentOpen,
    /// A list's search.
    List(String),
    /// Which repository a checkout is (its folder path).
    Repo(String),
    /// A write action on a pull request (comment, review, merge).
    Mutate(String),
    /// Look up the pull request of a thread's checked-out branch: `(thread, dir, branch)`.
    ThreadBranch(String, String, String),
}

#[derive(Default)]
struct Prs {
    /// By `owner/repo#n`.
    prs: HashMap<String, PrState>,
    jobs: HashMap<String, Job>,
    /// Agent PR lookups waiting for the next poll, with completion time in seconds.
    resolved: HashMap<String, (u64, Result<Key, String>)>,
    next: u64,
    /// A diff's rev → (pull request, path).
    revs: HashMap<u64, (String, String)>,
    /// Views showing a list now (the launcher, or `hal.github-pr:list`).
    list_views: HashSet<u64>,
    /// Per-pane pull request and list state, keyed by layout slot.
    panes: Panes<PaneState>,
    /// Running programs waits for the user to allow it.
    waiting: bool,
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The view that last handled an event, and the pull request it shows.
    view: Option<(u64, Option<String>)>,
    /// Give the keyboard to the view of this pull request when it's next drawn.
    focus_next: Option<String>,
    /// The view keys claimed now: (a list has the keyboard, it has a pull
    /// request to go back to).
    list_keys: Option<(bool, bool)>,
    /// The pending render tick: (token, when it fires in Unix seconds).
    ticking: Option<(String, u64)>,
    /// The pending settle timer's token, after an event.
    settling: Option<String>,
    /// What the catalog lists now.
    published: Option<Vec<(String, String)>>,
    /// Views showing a pull request by its link that were asked once to
    /// show it by its name instead.
    redirected: HashSet<u64>,
    /// Pane views a paired computer mounted (`host::phone_views`, drawn in
    /// the desktop layout). They have no slot in this Mac's window, and
    /// `hal.layouts` can't swap what they show: they open what they'd swap
    /// to instead, which reaches that computer's window.
    elsewhere: HashSet<u64>,
    /// Lists, by their search.
    lists: HashMap<String, List>,
    /// Repositories offered in the scope picker (remembered in `kv`).
    scopes: Vec<String>,
    /// Per-folder repository discovery state (`gh repo view`), shared across
    /// desktop lists, phone lists, and background project scans.
    repo_probes: HashMap<String, RepoProbe>,
    /// Tracked pull-request links per thread (transcript + branch PR).
    thread_links: HashMap<String, drawer::ThreadLinks>,
    /// Threads currently shown in conversation drawer / summary views (drives
    /// narrowed `Topic::ThreadItems` subscription).
    drawer_threads: HashSet<String>,
    /// Recent threads an open PR list scans for links (`run_thread_scans`):
    /// their items are heard too, so one whose history was still loading is
    /// scanned again once it's in.
    list_threads: HashSet<String>,
    /// Cached `owner/repo#n` → `(thread_id, title)` for O(1) lookup in `render`.
    pr_to_thread: HashMap<String, (String, String)>,
    /// `(thread_id, owner/repo#n)` pairs the user explicitly unlinked (newest
    /// first, PR name lowercased, persisted in `kv`).
    dismissed_links: Vec<(String, String)>,
    /// Global setting: notify when a review is submitted on one of your open
    /// PRs while it's open in a pane or tab (default `true`, stored in `kv`).
    notify_reviews: bool,
    /// Per-PR notification overrides (`(pr_name_lowercase, watch)`, newest first).
    watch_overrides: Vec<(String, bool)>,
    /// Debounce timer token for background thread link scanning.
    thread_settling: Option<String>,
    /// Whether an open list view has triggered its initial thread scan.
    list_scanned: bool,
    /// Phone views drawn, and the thread a thread panel shows.
    phone_mounts: HashMap<u64, Option<String>>,
    /// Phone views showing the list now (`list_views` is the Mac's).
    phone_lists: HashSet<u64>,
    /// The pending timer that reconciles what's shown after a thread
    /// panel's pull request changed while it drew.
    phone_syncing: Option<String>,
    /// GitHub issues: the `issue-*` methods and the Issues views ([`issues`]).
    issues: issues::Issues,
}

/// The pull requests `references` show (by name or by link).
fn shown_names<'a>(references: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    references
        .into_iter()
        .filter_map(|r| Ref::parse(r)?.id_of(ID).and_then(Key::parse).map(|k| k.to_string()))
        .collect()
}

impl Plugin for Prs {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Pull requests")
            .requirement(RequirementProbe::Executable("gh".into()), "GitHub CLI", "Install the GitHub CLI (brew install gh or https://cli.github.com).")
            .requirement(RequirementProbe::GithubLogin, "GitHub sign-in", "Run gh auth login for github.com and complete the sign-in in your browser.")
            .description("A GitHub pull request in a pane: its summary, timeline, checks and changed files")
            .panel(PANE, TITLE)
            .panel(drawer::SECTION, "Pull requests")
            .panel(drawer::SUMMARY, "Pull requests: summary")
            .panel(phone::THREAD_PANEL, "Pull request")
            .phone_only_in(phone::THREAD_PANEL, PanelScope::Thread)
            .panel(phone::PROJECT_PANEL, "PRs")
            .phone_only(phone::PROJECT_PANEL)
            .panel_icon(phone::THREAD_PANEL, "git-branch")
            .panel_icon(phone::PROJECT_PANEL, "git-branch")
            .panel(issues::PANEL, "GitHub issues")
            .panel_icon(issues::PANEL, "circle-dashed")
            .panel(issues::PHONE_PANEL, "Issues")
            .phone_only(issues::PHONE_PANEL)
            .panel_icon(issues::PHONE_PANEL, "circle-dashed")
            // Drawn in the conversation's drawer, for its thread.
            .embedded(drawer::SECTION)
            .settings(SETTINGS, "Pull requests", "git-branch")
            .setting(
                "review-notifications",
                "Review notifications",
                "github pr pull request review notify notification bell alert",
            )
            .viewer(ID, PANE)
            .link(LINKS, ID)
            .link_on_phone(LINKS, phone::PROJECT_PANEL)
            .command("open", TITLE, Some("alt-cmd-p"))
            .command_keywords("open", &KEYWORDS)
            .command(ISSUES_COMMAND, "GitHub issues", None)
            .command_keywords(ISSUES_COMMAND, &["github", "issues", "issue", "tracker", "tasks", "bugs", "ready"])
            .capability("process")
            .capability("threads")
            // Issue writes read the caller's git config and private-terms list.
            .capability("read-files")
            .skill(issues::SKILL_NAME, issues::SKILL_DESCRIPTION, issues::SKILL)
            .skill(
                "github-pr",
                "Use to show the user a GitHub pull request (its summary, timeline, checks and changed files) in the app.",
                SKILL,
            );
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        purge_legacy_cache();
        self.load_scope();
        self.load_dismissed_links();
        self.load_notify_settings();
        self.issues.init();
        if let Some(raw) = previous.as_deref() {
            self.restore_panes_json(raw);
        }
        // Runs from before a reload: their answers would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        host::extend(&[Extension {
            point: drawer::POINT.into(),
            panel: drawer::SECTION.into(),
            title: "Pull requests".into(),
            icon: "git-branch".into(),
            summary: drawer::SUMMARY.into(),
            order: 20,
        }]);
        self.declare();
        // What the panes show, behind tabs too: the catalog names them.
        self.forget_closed();
    }

    fn save_state(&self) -> Option<String> {
        Some(self.save_panes_json())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == SETTINGS {
            interests::subscribe_view(view.id, &[]);
            return view::settings(self.notify_reviews, highlighted_setting(view).as_deref());
        }
        if view.surface == drawer::SECTION || view.surface == drawer::SUMMARY {
            return self.render_drawer_view(view);
        }
        if issues::pane::is_issues(view) {
            return self.render_issues(view);
        }
        if phone::is_phone(view) {
            return self.render_phone(view);
        }
        // PR and list panes don't read `Topic::ThreadItems`, so streaming
        // conversations shouldn't redraw them.
        interests::subscribe_view(
            view.id,
            &[
                Interest::all(Topic::Views),
                Interest::all(Topic::Threads),
                Interest::all(Topic::Plugins),
                Interest::all(Topic::Keybindings),
            ],
        );
        self.sync_keys();
        let Some(shows) = Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)) else {
            return view::message("Nothing to show.", None);
        };
        self.panes.learn(view.id);
        self.note_elsewhere(view);
        if shows == LAUNCHER || shows == LIST {
            self.list_views.insert(view.id);
            let slot_bound = self.bound(view.id);
            // Fresh desktop panes start in Auto mode with no scope (never
            // pre-seeded from global kv "scope") so repo discovery scopes them
            // to this workspace first.
            let ask = self.panes.get_or_default(view.id).ask.get_or_insert_with(Ask::default);
            // Capture workspace folder only once bound to a layout slot so an
            // off-screen pane returning to screen doesn't capture another
            // workspace's folder before its saved slot state replaces interim.
            let need_initial_probe = if slot_bound && ask.folder.is_unchecked() {
                ask.folder =
                    FolderState::from_option(workspace::here().or_active_thread().folder());
                true
            } else {
                false
            };
            // Just swapped in for a pull request by `/`: the keyboard (after
            // this frame: the pane it replaced is still going away in it,
            // and a focus asked for now is lost with it).
            if std::mem::take(&mut ask.focus_pending) {
                focus_soon(view.id);
            }
            if slot_bound
                && need_initial_probe
                && let Some(folder) = self.ask(view.id).and_then(|a| a.folder.to_option())
            {
                // Retry once if an earlier background scan left this folder Failed.
                self.probe_repo(&folder, ProbeRetry::Failed);
            }
            // Wait until the view's slot is learned before auto-launching so
            // returning to an off-screen workspace whose launcher already ran
            // doesn't re-run `gh pr view` or steal focus on Frame 1.
            if shows == LAUNCHER
                && slot_bound
                && self.ask(view.id).is_none_or(|a| a.launch == LaunchState::Idle)
            {
                self.launch(view);
            }
        } else {
            self.list_views.remove(&view.id);
        }
        self.sync_list_keys();
        if self.list_views.contains(&view.id) {
            // A launcher has nowhere to go back to.
            let back = (shows == LIST).then(|| self.ask(view.id)?.back.clone()).flatten();
            return self.render_list(view, back.as_deref());
        }
        let Some(key) = Key::parse(&shows) else {
            return view::message(
                "That isn't a pull request.",
                Some("Pull requests are shown as owner/repo#123."),
            );
        };
        let name = key.to_string();
        if shows != name && self.redirected.insert(view.id) {
            // A link (`hal.github-pr:https://github.com/…/pull/7/files`): ask
            // once to show it by its name, so every pane of it is the same
            // thing. If the layout can't (another pane shows it, another
            // layout), this view goes on showing it, by the same state.
            let link = Ref::new(ID, shows).as_string();
            let named = Ref::new(ID, name.clone()).as_string();
            host::call_plugin("hal.layouts", "show-instead", &[link, named]);
        }
        if self.focus_next.as_ref() == Some(&name) {
            self.focus_next = None;
            // After this frame, as for the list: the pane this one replaced
            // may still be going away in it.
            focus_soon(view.id);
        }
        if self.prepare_pr(view.id, &key, true) {
            self.publish();
        }
        let pane_key = self.panes.key(view.id);
        let needs_projects =
            self.panes.get(view.id).and_then(|p| p.pr.as_ref()).is_some_and(|u| {
                matches!(u.overlay, Some(Overlay::Resolve | Overlay::ReviewThread))
            });
        let projects =
            if needs_projects { self.candidate_projects(&key.slug()) } else { Vec::new() };
        let Some(st) = self.prs.get(&name) else { return div() };
        let Some(ui) = self.panes.get(view.id).and_then(|p| p.pr.as_ref()) else { return div() };
        let watching = st
            .pr
            .as_ref()
            .filter(|pr| pr.state.is_open())
            .map(|pr| self.should_notify_pr(&name, pr));
        let ctx = view::PrContext {
            keys: self.keys.as_deref().unwrap_or_default(),
            linked_thread: self.pr_to_thread.get(&name),
            projects,
            watching,
        };
        view::pr(view, &pane_key, &key, st, ui, &ctx)
    }

    fn render_item(&mut self, view: &ViewInfo, list: &str, key: &str) -> El {
        if let Some(row) = self.render_issue_row(list, key) {
            return row;
        }
        if let Some(rest) = list.strip_prefix(phone::DIFF_LIST) {
            // `<look>:<pane key>:<rev>`; rows are `<rev>#<ix>`.
            let look = phone::DiffLook::parse(rest.split(':').next().unwrap_or_default());
            let Some((rev, ix)) = key.split_once('#') else { return div() };
            let (Ok(rev), Ok(ix)) = (rev.parse::<u64>(), ix.parse::<usize>()) else {
                return div();
            };
            let Some((name, path)) = self.revs.get(&rev) else { return div() };
            return match self.prs.get(name).and_then(|st| st.patches.get(path)) {
                Some(Loaded::Ready(patch)) => {
                    patch.lines.get(ix).map_or_else(div, |l| phone::diff_row(l, look))
                }
                _ => div(),
            };
        }
        if let Some(rest) = list.strip_prefix("timeline:") {
            let name = rest.rsplit_once(':').map_or(rest, |(_, n)| n);
            let Some(pr) = self.prs.get(name).and_then(|st| st.pr.as_ref()) else {
                return div();
            };
            let row = key.rsplit('#').next().unwrap_or_default();
            if row == view::OLDER {
                return view::older(pr);
            }
            let Some((ix, expanded)) = view::parse_timeline_row_key(key) else {
                return div();
            };
            let empty = HashSet::new();
            let flipped = self
                .panes
                .get(view.id)
                .and_then(|p| p.pr.as_ref())
                .map_or(&empty, |ui| &ui.expanded_comments);
            return pr.timeline.get(ix).map_or_else(div, |e| view::event(pr, e, expanded, flipped));
        }
        if let Some(rest) = list.strip_prefix("files:") {
            let name = rest.rsplit_once(':').map_or(rest, |(_, n)| n);
            let Some(st) = self.prs.get(name) else { return div() };
            let Some(Loaded::Ready(files)) = &st.files else { return div() };
            let picked =
                self.panes.get(view.id).and_then(|p| p.pr.as_ref()).map_or(0, |ui| ui.file);
            let ix: usize = key.split(':').next().and_then(|i| i.parse().ok()).unwrap_or(0);
            return files.get(ix).map_or_else(div, |f| view::file_row(f, ix, ix == picked));
        }
        let Some((rev, ix)) = key.split_once('#') else { return div() };
        let (Ok(rev), Ok(ix)) = (rev.parse::<u64>(), ix.parse::<usize>()) else { return div() };
        let Some((name, path)) = self.revs.get(&rev) else { return div() };
        match self.prs.get(name).and_then(|st| st.patches.get(path)) {
            Some(Loaded::Ready(patch)) => patch.lines.get(ix).map_or_else(div, view::diff_row),
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let on_phone = view.is_some_and(phone::is_phone);
        if let Some(view) = view {
            let shows = if on_phone {
                self.bind_phone(view.id);
                self.phone_current(view.id)
            } else {
                self.panes.learn(view.id);
                Ref::of(view).and_then(|r| r.id_of(ID).and_then(Key::parse)).map(|k| k.to_string())
            };
            self.view = Some((view.id, shows));
        }
        if let (Some(view), true) = (view, on_phone) {
            match &event {
                UiEvent::Action(action) => {
                    let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
                    if self.phone_action(view.id, verb, arg) {
                        return;
                    }
                }
                UiEvent::InputChanged(input) => {
                    return self.phone_input(view.id, &input.id, &input.text, false);
                }
                UiEvent::InputSubmit(input) => {
                    return self.phone_input(view.id, &input.id, &input.text, true);
                }
                // The Mac's keys aren't the phone's (its timers are shared).
                UiEvent::InputKey(_) => return,
                _ => {}
            }
        }
        match event {
            UiEvent::Timer(token) if self.issues.timer(&token) => {}
            UiEvent::Timer(token) => {
                if self.ticking.as_ref().is_some_and(|(t, _)| *t == token) {
                    self.ticking = None;
                    self.expire_drawer_timeouts();
                    self.expire_repo_probes(host::now());
                    host::request_render();
                } else if self.settling.as_ref() == Some(&token) {
                    self.settling = None;
                    self.read_stale();
                } else if self.phone_syncing.as_ref() == Some(&token) {
                    self.phone_syncing = None;
                    self.forget_closed();
                } else if self.thread_settling.as_ref() == Some(&token) {
                    self.thread_settling = None;
                    self.run_thread_scans();
                } else if let Some(view) =
                    token.strip_prefix(FOCUS_TIMER).and_then(|v| v.parse().ok())
                {
                    host::focus_view_itself(view);
                } else if let Some(input_id) = token.strip_prefix(FOCUS_INPUT_TIMER) {
                    let resolved = if let Some(raw) = input_id.strip_prefix("pr-comment-") {
                        view::comment_input_id(&self.panes.resolve_key(raw))
                    } else if let Some(raw) = input_id.strip_prefix("pr-review-") {
                        view::review_input_id(&self.panes.resolve_key(raw))
                    } else if let Some(raw) = input_id.strip_prefix("which-") {
                        list::input_id(&self.panes.resolve_key(raw))
                    } else {
                        input_id.to_owned()
                    };
                    host::focus_input(&resolved);
                } else if let Some(rest) = token.strip_prefix(list::SEARCH_TIMER) {
                    self.search_settled(rest);
                }
            }
            UiEvent::Command(command) if command == ISSUES_COMMAND => {
                host::open(&issues::pane::reference(), Placement::Auto);
            }
            UiEvent::Command(command) if command == "open" => {
                // A launcher already on screen looks again.
                let launcher = Ref::new(ID, LAUNCHER).as_string();
                let views = host::views();
                for v in views.iter().filter(|v| v.reference == launcher) {
                    self.panes.learn_from(v.id, &views);
                    if let Some(ask) = self.panes.get_mut(v.id).and_then(|p| p.ask.as_mut()) {
                        ask.reset_launch();
                    }
                }
                host::open(&launcher, Placement::Auto);
            }
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputChanged(input) => {
                let Some(view) = view else { return };
                if self.is_list_input(view.id, &input.id) {
                    self.list_input_changed(view.id, &input.text);
                } else {
                    self.pr_input_changed(view.id, &input.id, &input.text);
                }
            }
            UiEvent::InputSubmit(input) => {
                if let Some(view) = view {
                    self.pr_input_submit(view.id, &input.id, &input.text, false);
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&key),
            UiEvent::InputKey((input, key)) => {
                let Some(view) = view else { return };
                if self.is_list_input(view.id, &input.id) {
                    self.list_input_key(view, &key, &input.text);
                } else {
                    self.pr_input_key(view.id, &input.id, &key, &input.text);
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        // A thread switch can change the workspace's repository, and a `gh`
        // run's end can bring its probe or its issue list.
        let mentions = matches!(
            event,
            HostEvent::ActiveThreadChanged(_)
                | HostEvent::ProcessExited(_)
                | HostEvent::PluginsChanged
        );
        self.on_host_event_inner(event);
        if mentions {
            self.sync_issue_mentions();
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        match method {
            "open" => {
                let which = args.first().map(|a| a.trim()).filter(|a| !a.is_empty());
                if which.is_some_and(|w| w.starts_with('-')) {
                    return Err(NOT_A_PR.into());
                }
                if let Some(key) = which.and_then(Key::parse) {
                    self.open(&key, false);
                    return Ok(format!("Showing {key}."));
                }
                if caller.thread.is_some() && caller.plugin.is_none() {
                    let id = self.spawn(gh::resolve_args(which), &caller.cwd, Job::AgentOpen)?;
                    return Ok(format!("hal-pending/1 open-result {id}"));
                }
                self.spawn(gh::resolve_args(which), &caller.cwd, Job::Resolve(None))?;
                Ok(match which {
                    Some(w) => format!(
                        "Looking up pull request {w} in {}; it opens once found.",
                        caller.cwd
                    ),
                    None => format!(
                        "Looking up the pull request of the branch in {}; it opens once found.",
                        caller.cwd
                    ),
                })
            }
            "help" => Ok(format!("{SKILL}\n\n{}", issues::SKILL)),
            "open-result" => {
                let id = args.first().ok_or("Expected a pull request lookup.")?;
                let Some(key) = self.take_open(id, host::now())? else {
                    return Ok(format!("hal-pending/1 open-result {id}"));
                };
                self.open(&key, false);
                Ok(format!("Showing {key}."))
            }
            "open-issue" => self.open_issue_call(&args),
            m if m.starts_with("issue-") => self.issues.call(m, args, caller),
            _ => Err(format!(
                "Pull requests have no method \"{method}\": there's open [which], help, and the \
                 issue-* methods (`hal call github-pr help`)."
            )),
        }
    }
}

impl Prs {
    fn on_host_event_inner(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessOutput((id, _)) if !issues::Issues::owns(&id) => self.heard(&id),
            HostEvent::ProcessExited((id, code)) if issues::Issues::owns(&id) => {
                self.issues.exited(&id, code);
            }
            HostEvent::ProcessExited((id, code)) if id.starts_with(LISTEN_PREFIX) => {
                self.stopped_listening(&id, code);
            }
            HostEvent::ProcessExited((id, code)) => self.finished(&id, code),
            HostEvent::FocusChanged(view) => {
                self.sync_list_keys();
                if let Some(view) = view {
                    self.focused(view);
                }
            }
            HostEvent::PluginsChanged if self.waiting => {
                // The user answered whether we may run programs: try again.
                self.waiting = false;
                for st in self.prs.values_mut() {
                    st.fetched = 0;
                    st.no_events = false;
                }
                self.repo_probes.retain(|_, state| !matches!(state, RepoProbe::Failed(_)));
                for ask in self.panes.values_mut().filter_map(|p| p.ask.as_mut()) {
                    ask.reset_launch();
                }
                for links in self.thread_links.values_mut() {
                    links.checked_branch = None;
                    links.dirty = true;
                }
                self.sync_listeners();
                if !self.thread_links.is_empty() || self.any_list() {
                    self.schedule_thread_scan(0);
                }
                host::request_render();
            }
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => {
                self.forget_closed();
                let (views, phone) = (host::views(), host::phone_views());
                self.issues.views.retain(|id, _| {
                    views.iter().any(|v| v.id == *id) || phone.iter().any(|v| v.id == *id)
                });
            }
            HostEvent::ThreadItemsChanged((thread, _)) | HostEvent::TurnFinished(thread) => {
                self.mark_thread_dirty(&thread);
            }
            HostEvent::ThreadCreated(id) => {
                if self.thread_links.contains_key(&id) && self.rebuild_pr_thread_map() {
                    host::request_render();
                }
                if self.any_list() {
                    self.schedule_thread_scan(drawer::THREAD_SETTLE_MS);
                }
            }
            HostEvent::ThreadDeleted(thread) => {
                if let Some(links) = self.thread_links.remove(&thread)
                    && let Some((id, _, _, _)) = links.resolving
                {
                    process::kill(&id);
                    process::forget(&id);
                    self.jobs.remove(&id);
                }
                let before = self.dismissed_links.len();
                self.dismissed_links.retain(|(t, _)| t != &thread);
                if self.dismissed_links.len() != before {
                    self.save_dismissed_links();
                }
                if self.drawer_threads.remove(&thread) {
                    self.declare();
                }
                if self.rebuild_pr_thread_map() {
                    host::request_render();
                }
            }
            _ => {}
        }
    }
}

/// The timer that gives a view just shown the keyboard: this, then its id.
const FOCUS_TIMER: &str = "focus:";
/// The timer that gives an input just mounted the keyboard: this, then its id.
const FOCUS_INPUT_TIMER: &str = "focus-input:";

/// Give view `view` the keyboard just after this frame (see [`FOCUS_TIMER`]).
fn focus_soon(view: u64) {
    host::set_timer(0, &format!("{FOCUS_TIMER}{view}"));
}

/// Give input `id` the keyboard just after this frame (see [`FOCUS_INPUT_TIMER`]).
fn focus_input_soon(id: &str) {
    host::set_timer(0, &format!("{FOCUS_INPUT_TIMER}{id}"));
}

/// What view `view` shows now (in this window or mounted by another device).
fn reference_of(view: u64) -> String {
    panes::all_views().into_iter().find(|v| v.id == view).map(|v| v.reference).unwrap_or_default()
}

/// A pull request as stored the last time GitHub's answer changed
/// (`kv`, `cache:pr:<name>`: when, a line break, the answer), or nothing.
fn stored_pr(name: &str) -> PrState {
    let mut st = PrState::default();
    let stored = host::kv_get(&format!("{PR_PREFIX}{name}"));
    if let Some((fetched, out)) = stored.as_deref().and_then(|s| s.split_once('\n'))
        && let Ok(pr) = gh::parse_pr(out)
    {
        st.pr = Some(pr);
        st.fetched = fetched.parse().unwrap_or(0);
        st.timeline_rev = 1;
    }
    st
}

/// Remove legacy unprefixed `pr:*`, `list:*`, `pr-index`, and `list-index`
/// cache entries from disk `kv` (shrinking old `hal.github-pr.json` files down
/// to settings and issue state) and from `session` (left by the temporary
/// session-store cache) on `init`.
fn purge_legacy_cache() {
    purge_legacy_cache_with(host::kv_get, host::kv_set, session::get, session::remove);
}

fn purge_legacy_cache_with(
    mut kv_get: impl FnMut(&str) -> Option<String>,
    mut kv_set: impl FnMut(&str, Option<&str>),
    mut sess_get: impl FnMut(&str) -> Option<String>,
    mut sess_remove: impl FnMut(&str),
) {
    for (prefix, index) in
        [(LEGACY_PR_PREFIX, LEGACY_PR_INDEX), (list::LEGACY_LIST_PREFIX, list::LEGACY_LIST_INDEX)]
    {
        purge_legacy_index_with(prefix, index, &mut kv_get, &mut kv_set);
        purge_legacy_index_with(prefix, index, &mut sess_get, |k, v| {
            if v.is_none() {
                sess_remove(k);
            }
        });
    }
}

fn purge_legacy_index_with(
    prefix: &str,
    index: &str,
    mut get: impl FnMut(&str) -> Option<String>,
    mut set: impl FnMut(&str, Option<&str>),
) {
    let Some(raw) = get(index) else {
        return;
    };
    for name in raw.lines().filter(|l| !l.is_empty()) {
        set(&format!("{prefix}{name}"), None);
    }
    set(index, None);
}

/// Store GitHub's answer `out` for `name` under `<prefix><name>` in disk `kv`
/// (`cache:` sibling file: when, a line break, the answer), and put it first in
/// the index kept under `index`, which holds `cap` of them: the ones that fall
/// off go. With no `out` (an unchanged poll), return early with 0 disk writes
/// rather than rewriting the cache file just to reorder an LRU index.
pub(crate) fn remember(prefix: &str, index: &str, cap: usize, name: &str, out: Option<&str>) {
    remember_with(
        prefix,
        index,
        cap,
        name,
        out,
        host::now,
        host::kv_get,
        |k, v| host::kv_set(k, Some(v)),
        |k| host::kv_set(k, None),
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "storage callbacks are injected so remember is unit-testable without wasm host stubs"
)]
fn remember_with(
    prefix: &str,
    index: &str,
    cap: usize,
    name: &str,
    out: Option<&str>,
    now: impl FnOnce() -> u64,
    mut get: impl FnMut(&str) -> Option<String>,
    mut set: impl FnMut(&str, &str),
    mut remove: impl FnMut(&str),
) {
    let Some(out) = out else {
        return;
    };
    let old = get(index);
    set(&format!("{prefix}{name}"), &format!("{}\n{out}", now()));
    let (names, gone) = bump(old.as_deref(), name, cap);
    for gone in gone {
        remove(&format!("{prefix}{gone}"));
    }
    set(index, &names);
}

/// An index (a name a line) with `name` moved to the front and cut to
/// `cap`, and the names cut off.
fn bump(index: Option<&str>, name: &str, cap: usize) -> (String, Vec<String>) {
    let mut names: Vec<&str> =
        index.into_iter().flat_map(str::lines).filter(|l| !l.is_empty() && *l != name).collect();
    names.insert(0, name);
    let gone = names.split_off(cap.min(names.len())).into_iter().map(str::to_owned).collect();
    (names.join("\n"), gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_open_waits_for_the_lookup_and_delivers_each_result_once() {
        let mut plugin = Prs::default();
        let key = "example-org/example-app#7";
        plugin.jobs.insert("job".into(), Job::AgentOpen);
        assert_eq!(plugin.take_open("job", 1), Ok(None));
        plugin.jobs.remove("job");
        plugin.finish_open("job", key, true, || "missing".into(), 2);
        assert_eq!(plugin.take_open("job", 3).unwrap().unwrap().to_string(), key);
        assert!(plugin.take_open("job", 4).unwrap_err().contains("expired"));
        plugin.finish_open("job", key, false, || "failed".into(), 5);
        assert_eq!(plugin.take_open("job", 6).unwrap_err(), "failed");
        plugin.finish_open("job", key, true, || "missing".into(), 7);
        assert!(plugin.take_open("job", 67).unwrap_err().contains("expired"));
    }

    #[test]
    fn indexes_keep_the_newest() {
        assert_eq!(bump(None, "a", 2), ("a".to_owned(), vec![]));
        assert_eq!(bump(Some("a\nb"), "b", 2), ("b\na".to_owned(), vec![]));
        assert_eq!(bump(Some("a\nb"), "c", 2), ("c\na".to_owned(), vec!["b".to_owned()]));
        // A cap lowered since: everything past it goes.
        assert_eq!(
            bump(Some("a\nb\nc"), "d", 2),
            ("d\na".to_owned(), vec!["b".to_owned(), "c".to_owned()])
        );
        assert_eq!(bump(Some("\na\n"), "a", 3), ("a".to_owned(), vec![]));
    }

    #[test]
    fn review_notification_rules_respect_author_state_global_and_override() {
        let mut pr = gh::Pr {
            viewer: "me".into(),
            viewer_can_merge: true,
            merge_methods: gh::MergeMethods::default(),
            title: "Fix".into(),
            url: "https://github.com/o/r/pull/1".into(),
            state: gh::State::Open,
            body: String::new(),
            author: "me".into(),
            base: "main".into(),
            head: "fix".into(),
            head_oid: "abc".into(),
            updated: 0,
            additions: 1,
            deletions: 0,
            changed_files: 1,
            mergeable: gh::Mergeable::Yes,
            reviewers: vec![],
            labels: vec![],
            checks: vec![],
            timeline: vec![],
            timeline_total: 0,
            threads: vec![],
            threads_total: 0,
        };
        // Own open PR follows the global setting unless overridden.
        assert!(should_notify(true, None, &pr));
        assert!(!should_notify(false, None, &pr));
        assert!(!should_notify(true, Some(false), &pr));
        assert!(should_notify(false, Some(true), &pr));

        // Someone else's PR is off by default, watchable via bell override.
        pr.author = "other".into();
        assert!(!should_notify(true, None, &pr));
        assert!(should_notify(true, Some(true), &pr));

        // Merged/closed PRs never notify, even with an override.
        pr.author = "me".into();
        pr.state = gh::State::Merged;
        assert!(!should_notify(true, None, &pr));
        assert!(!should_notify(true, Some(true), &pr));

        assert_eq!(clip_chars("hello", 10), "hello");
        assert_eq!(clip_chars("héllo world", 5), "héllo…");
    }

    #[test]
    fn remember_skips_unchanged_polls_and_caps_cache_entries() {
        use std::cell::{Cell, RefCell};

        let kv_map: RefCell<std::collections::BTreeMap<String, String>> = Default::default();
        let writes = Cell::new(0usize);
        let run = |prefix: &str, index: &str, cap: usize, name: &str, out: Option<&str>, t: u64| {
            remember_with(
                prefix,
                index,
                cap,
                name,
                out,
                || t,
                |k| kv_map.borrow().get(k).cloned(),
                |k, v| {
                    writes.set(writes.get() + 1);
                    kv_map.borrow_mut().insert(k.to_owned(), v.to_owned());
                },
                |k| {
                    writes.set(writes.get() + 1);
                    kv_map.borrow_mut().remove(k);
                },
            );
        };

        // Unchanged poll on uncached PR writes nothing.
        run(PR_PREFIX, PR_INDEX, STORED_PRS, "example-org/example-app#1", None, 100);
        assert_eq!(writes.get(), 0);
        assert!(kv_map.borrow().is_empty());

        // Caching 25 PRs and 15 lists bounds each to STORED_PRS / 12 under `cache:` keys.
        for i in 1u64..=25 {
            let name = format!("example-org/example-app#{i}");
            let body = format!("{{\"number\":{i}}}");
            run(PR_PREFIX, PR_INDEX, STORED_PRS, &name, Some(&body), i);
        }
        for i in 1u64..=15 {
            let q = format!("is:pr repo:example-org/example-app label:q{i}");
            run(list::LIST_PREFIX, list::LIST_INDEX, 12, &q, Some("[]"), i);
        }
        {
            let map = kv_map.borrow();
            assert_eq!(map.keys().filter(|k| k.starts_with(PR_PREFIX)).count(), STORED_PRS);
            assert_eq!(map.keys().filter(|k| k.starts_with(list::LIST_PREFIX)).count(), 12);
            assert!(!map.contains_key("cache:pr:example-org/example-app#1"));
            assert!(map.contains_key("cache:pr:example-org/example-app#25"));
            assert!(map.contains_key(PR_INDEX));
            assert!(map.contains_key(list::LIST_INDEX));
        }

        // Unchanged poll on both first and non-first cached PRs writes 0 times
        // (never rewrites the sibling `.cache.json` file just to reorder LRU).
        writes.set(0);
        run(PR_PREFIX, PR_INDEX, STORED_PRS, "example-org/example-app#25", None, 200);
        run(PR_PREFIX, PR_INDEX, STORED_PRS, "example-org/example-app#10", None, 201);
        assert_eq!(writes.get(), 0);
        assert_eq!(
            kv_map.borrow().get(PR_INDEX).and_then(|s| s.lines().next()),
            Some("example-org/example-app#25")
        );
    }

    #[test]
    fn legacy_cache_purge_cleans_kv_and_session_without_touching_state_or_cache_keys() {
        use std::cell::{Cell, RefCell};

        let kv: RefCell<std::collections::BTreeMap<String, String>> = RefCell::new(
            [
                (
                    LEGACY_PR_INDEX.to_owned(),
                    "example-org/example-app#1\nexample-org/example-app#2".to_owned(),
                ),
                ("pr:example-org/example-app#1".to_owned(), "1\n{\"big\":true}".to_owned()),
                ("pr:example-org/example-app#2".to_owned(), "2\n{\"big\":true}".to_owned()),
                (list::LEGACY_LIST_INDEX.to_owned(), "is:open".to_owned()),
                ("list:is:open".to_owned(), "3\n[]".to_owned()),
                // New `cache:` keys, issue state, and settings must survive.
                (PR_INDEX.to_owned(), "example-org/example-app#9".to_owned()),
                ("cache:pr:example-org/example-app#9".to_owned(), "9\n{}".to_owned()),
                (list::LIST_INDEX.to_owned(), "is:open".to_owned()),
                ("cache:list:is:open".to_owned(), "9\n[]".to_owned()),
                ("issue-ops".to_owned(), "{\"ops\":[]}".to_owned()),
                ("issue-claims".to_owned(), "{}".to_owned()),
                ("scopes".to_owned(), "example-org/example-app".to_owned()),
            ]
            .into_iter()
            .collect(),
        );
        let session_store: RefCell<std::collections::BTreeMap<String, String>> = RefCell::new(
            [
                (LEGACY_PR_INDEX.to_owned(), "example-org/example-app#3".to_owned()),
                ("pr:example-org/example-app#3".to_owned(), "4\n{\"temp\":true}".to_owned()),
                (list::LEGACY_LIST_INDEX.to_owned(), "is:open".to_owned()),
                ("list:is:open".to_owned(), "5\n[]".to_owned()),
                ("other-session-key".to_owned(), "keep".to_owned()),
            ]
            .into_iter()
            .collect(),
        );

        let run_purge = || {
            let deletions = Cell::new(0usize);
            purge_legacy_cache_with(
                |k| kv.borrow().get(k).cloned(),
                |k, v| {
                    assert!(v.is_none(), "purge only deletes");
                    deletions.set(deletions.get() + 1);
                    kv.borrow_mut().remove(k);
                },
                |k| session_store.borrow().get(k).cloned(),
                |k| {
                    deletions.set(deletions.get() + 1);
                    session_store.borrow_mut().remove(k);
                },
            );
            deletions.get()
        };

        assert_eq!(run_purge(), 9);
        {
            let map = kv.borrow();
            assert!(!map.contains_key(LEGACY_PR_INDEX));
            assert!(!map.contains_key(list::LEGACY_LIST_INDEX));
            assert!(!map.keys().any(|k| k.starts_with("pr:") || k.starts_with("list:")));
            // New `cache:` keys, issue ops, claims, and settings stay intact.
            assert_eq!(map.get(PR_INDEX).map(String::as_str), Some("example-org/example-app#9"));
            assert!(map.contains_key("cache:pr:example-org/example-app#9"));
            assert_eq!(map.get(list::LIST_INDEX).map(String::as_str), Some("is:open"));
            assert!(map.contains_key("cache:list:is:open"));
            assert_eq!(map.get("issue-ops").map(String::as_str), Some("{\"ops\":[]}"));
            assert_eq!(map.get("issue-claims").map(String::as_str), Some("{}"));
            assert_eq!(map.get("scopes").map(String::as_str), Some("example-org/example-app"));
        }
        {
            let smap = session_store.borrow();
            assert!(!smap.contains_key(LEGACY_PR_INDEX));
            assert!(!smap.contains_key(list::LEGACY_LIST_INDEX));
            assert!(!smap.keys().any(|k| k.starts_with("pr:") || k.starts_with("list:")));
            assert_eq!(smap.get("other-session-key").map(String::as_str), Some("keep"));
        }

        // Second init sees no legacy index and performs 0 deletions.
        assert_eq!(run_purge(), 0);
    }
}

/// Listener processes' ids start with this (other `gh` runs are `gh-…`).
const LISTEN_PREFIX: &str = "listen-";

const NOT_A_PR: &str =
    "That isn't a pull request: give a URL, owner/repo#123, or a number or branch.";

const SKILL: &str = "\
`hal call github-pr open [which]` shows a GitHub pull request in a pane of the app: its \
title, branches, checks, reviewers, description, timeline and changed files. `which` is a \
URL, `owner/repo#123`, or a number or branch of the repository in the thread's folder; \
without it, the pull request of the branch checked out there. Use it when the user asks to \
see a pull request; it prints nothing about the pull request back (use `gh` for that).";

// ---- Running gh ---------------------------------------------------------------------

impl Prs {
    fn spawn(&mut self, args: Vec<String>, cwd: &str, job: Job) -> Result<String, String> {
        self.next += 1;
        let id = format!("gh-{}", self.next);
        let mut spawn = Spawn::new(gh::quiet(args));
        if !cwd.is_empty() {
            spawn = spawn.cwd(cwd);
        }
        match spawn.start(&id) {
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
                    return Err("Waiting for you to let Pull requests run gh.".into());
                }
                if matches!(host::capability("process"), CapabilityState::Declined) {
                    return Err(format!(
                        "Pull requests may not run programs, so they can't ask gh. \
                         Allow it in Settings › Plugins (or `hal grant {ID}`)."
                    ));
                }
                if gh::setup_failure(&err) {
                    host::recheck_requirements();
                }
                Err(gh::failure(&err))
            }
        }
    }

    /// Expire a hung PR fetch past [`GIVE_UP_SECS`], returning whether one timed out.
    pub(crate) fn expire_pr_read(&mut self, name: &str, now: u64) -> bool {
        let Some(st) = self.prs.get_mut(name) else { return false };
        let Some((id, started)) = st.reading.clone() else { return false };
        if now < started + GIVE_UP_SECS {
            return false;
        }
        process::kill(&id);
        process::forget(&id);
        self.jobs.remove(&id);
        st.reading = None;
        st.asked = false;
        st.fetched = now;
        st.error = Some("GitHub didn't answer within a minute.".into());
        true
    }

    /// Read the pull request if it's shown and due: never read, or read
    /// longer ago than its refresh time. Then ask for a render when it's
    /// next due, so a view still on screen reads it again. A read that
    /// hasn't answered in [`GIVE_UP_SECS`] is given up. While the user is
    /// asked whether we may run `gh`, nothing is armed: their answer
    /// (`PluginsChanged`) renders again.
    fn refresh_if_due(&mut self, key: &Key) {
        let name = key.to_string();
        let now = host::now();
        let Some(st) = self.prs.get_mut(&name) else { return };
        if let Some(deadline) = st.mutating.as_ref().map(|m| m.started + GIVE_UP_SECS) {
            if now < deadline {
                self.tick_at(deadline);
            } else if let Some(m) = st.mutating.take() {
                process::kill(&m.id);
                process::forget(&m.id);
                self.jobs.remove(&m.id);
                st.action_error = Some("GitHub didn't answer within a minute.".into());
            }
        }
        if !self.expire_pr_read(&name, now)
            && let Some(started) =
                self.prs.get(&name).and_then(|st| st.reading.as_ref().map(|(_, s)| *s))
        {
            self.tick_at(started + GIVE_UP_SECS);
            return;
        }
        let Some(st) = self.prs.get_mut(&name) else { return };
        if self.waiting {
            return;
        }
        if !st.no_events && st.pr.as_ref().is_none_or(|pr| pr.state.is_open()) {
            // GitHub says when it changes: no timer. Wait for the first read to
            // confirm the PR is open before starting a listener (`finished`
            // calls `sync_listeners`), so closed PRs never spawn one and
            // `sync_listeners` never kills an uncached listener on frame 1.
            if st.pr.is_some() && st.listener.is_none() {
                self.listen(key);
            }
            if self.prs.get(&name).is_some_and(|st| st.fetched == 0) {
                self.fetch(key);
                self.tick_at(now + GIVE_UP_SECS);
            }
            return;
        }
        let running = st.pr.as_ref().is_some_and(|pr| pr.check_counts().0 > 0);
        let every = if running { REFRESH_RUNNING_SECS } else { REFRESH_SECS };
        let due = st.fetched + every;
        if st.fetched == 0 || now >= due {
            self.fetch(key);
            if !self.waiting {
                self.tick_at(now + GIVE_UP_SECS);
            }
        } else {
            self.tick_at(due);
        }
    }

    /// Follow a pull request's events with `gh event listen`.
    fn listen(&mut self, key: &Key) {
        let name = key.to_string();
        self.next += 1;
        let id = format!("{LISTEN_PREFIX}{}", self.next);
        // Not through `gh::quiet`: its status lines (stderr, merged into the
        // output) say when it's attached.
        match Spawn::new(gh::listen_args(key)).start(&id) {
            Ok(()) => {
                if let Some(st) = self.prs.get_mut(&name) {
                    let lines = process::Lines::from_offset(&id, 0);
                    st.listener =
                        Some(Listener { id, lines, started: host::now(), attached: false });
                }
            }
            Err(_)
                if matches!(
                    host::capability("process"),
                    CapabilityState::Waiting | CapabilityState::Unasked
                ) =>
            {
                // The user's answer (`PluginsChanged`) renders, which listens.
                self.waiting = true;
            }
            Err(err) => {
                host::log(&format!("can't follow {name}'s events, reading it on a timer: {err}"));
                if let Some(st) = self.prs.get_mut(&name) {
                    st.no_events = true;
                }
            }
        }
    }

    /// A listener said something: an event, or that it's (re)attached.
    fn heard(&mut self, id: &str) {
        let mut any = false;
        for st in self.prs.values_mut() {
            let Some(listener) = st.listener.as_mut().filter(|l| l.id == id) else { continue };
            for line in listener.lines.read() {
                if let Some(ev) = line.strip_prefix(gh::EVENT_LINE) {
                    let ev = ev.trim();
                    st.stale = true;
                    if ev == gh::REVIEW_SUBMITTED_EVENT {
                        st.review_event_pending = true;
                    } else if ev == gh::STATE_CHANGED_EVENT {
                        st.state_event_pending = true;
                    }
                } else if line.starts_with(gh::LISTENING) {
                    // Events from before aren't sent. On the first attach, a
                    // read that ended after the listener started covers them;
                    // on a reconnect, some may have been lost.
                    let covered = !listener.attached && st.fetched >= listener.started;
                    listener.attached = true;
                    st.stale |= st.on_screen && !covered && st.reading.is_none();
                }
            }
            any |= (st.on_screen && st.stale)
                || (st.in_panes && (st.review_event_pending || st.state_event_pending));
        }
        if any {
            self.settle();
        }
    }

    /// Read what events said changed, once they settle.
    fn settle(&mut self) {
        if self.settling.is_none() {
            let token = timer_token("settle");
            host::set_timer(SETTLE_MS, &token);
            self.settling = Some(token);
        }
    }

    /// The settle timer: read the pull requests events said changed (those
    /// being read already are read again when that ends). Off-screen tabs
    /// only fetch on `review.submitted` or `state.changed` events.
    fn read_stale(&mut self) {
        let shown = shown_names(panes::all_views().iter().map(|v| v.reference.as_str()));
        let due: Vec<String> = self
            .prs
            .iter()
            .filter(|(name, st)| {
                st.stale
                    && st.reading.is_none()
                    && (shown.contains(*name)
                        || (st.in_panes && (st.review_event_pending || st.state_event_pending)))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if due.is_empty() {
            return;
        }
        for name in due {
            let Some(key) = Key::parse(&name) else { continue };
            let check_reviews = if let Some(st) = self.prs.get_mut(&name) {
                st.stale = false;
                st.state_event_pending = false;
                std::mem::take(&mut st.review_event_pending)
            } else {
                false
            };
            self.fetch_pr(&key, check_reviews);
        }
        self.tick_at(host::now() + GIVE_UP_SECS);
    }

    /// A listener stopped. Killed (hidden, or a reload): nothing to do. Failed
    /// (an older `gh` without `event`, events not enabled for the account,
    /// GitHub Enterprise) or gone at once: read that pull request on a timer.
    fn stopped_listening(&mut self, id: &str, code: Option<i32>) {
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        let now = host::now();
        let mut restart = false;
        for (name, st) in &mut self.prs {
            if st.listener.as_ref().is_none_or(|l| l.id != id) {
                continue;
            }
            let Some(listener) = st.listener.take() else { continue };
            // Our own kills never get here (the listener is taken first), so
            // a signal is someone else's: `gh` crashing, say. Either way, one
            // that ends soon after starting would only start again.
            if code != Some(0) || now < listener.started + LISTEN_MIN_SECS {
                host::log(&format!(
                    "stopped following {name}'s events, reading it on a timer: {}",
                    gh::failure(&out)
                ));
                st.no_events = true;
            } else {
                restart = true;
            }
            host::request_render();
        }
        if restart {
            self.sync_listeners();
        }
    }

    /// A pane got the keyboard: read its pull request if it's a while since
    /// (comments send no event).
    fn focused(&mut self, view: u64) {
        if self.list_views.contains(&view) {
            self.list_focused(view);
            return;
        }
        let Some(shown) = panes::all_views().into_iter().find(|v| v.id == view) else { return };
        let Some(key) = Ref::parse(&shown.reference).and_then(|r| r.id_of(ID).and_then(Key::parse))
        else {
            return;
        };
        let now = host::now();
        let due = self.prs.get(&key.to_string()).is_some_and(|st| {
            st.reading.is_none() && st.fetched > 0 && now >= st.fetched + FOCUS_STALE_SECS
        });
        if due {
            self.fetch(&key);
            self.tick_at(now + GIVE_UP_SECS);
        }
    }

    /// Render again at `at` (Unix seconds), unless a tick at least as soon
    /// is set. Timers outlive a reload: one an earlier instance armed has
    /// another token and is dropped.
    fn tick_at(&mut self, at: u64) {
        if self.ticking.as_ref().is_some_and(|(_, set)| *set <= at) {
            return;
        }
        let token = timer_token("tick");
        let ms = at.saturating_sub(host::now()).saturating_mul(1000);
        host::set_timer(u32::try_from(ms).unwrap_or(u32::MAX), &token);
        self.ticking = Some((token, at));
    }

    fn fetch(&mut self, key: &Key) {
        self.fetch_pr(key, false);
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "while waiting for the process grant the pane says so; a pull request closed meanwhile has nowhere to show the error"
        )
    )]
    fn fetch_pr(&mut self, key: &Key, mut check_reviews: bool) {
        let name = key.to_string();
        if let Some(st) = self.prs.get_mut(&name) {
            // Absorb any pending review/stale flags into this fetch so a
            // concurrent refresh during SETTLE_MS doesn't swallow a review
            // notification or trigger a redundant follow-up read.
            check_reviews |= std::mem::take(&mut st.review_event_pending);
            st.stale = false;
            st.state_event_pending = false;
        }
        let result = self.spawn(gh::pr_args(key), "", Job::Pr(name.clone(), check_reviews));
        let Some(st) = self.prs.get_mut(&name) else { return };
        match result {
            Ok(id) => st.reading = Some((id, host::now())),
            Err(_) if self.waiting => {}
            Err(err) => {
                st.error = Some(err);
                st.fetched = host::now();
            }
        }
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "a pull request closed meanwhile has nowhere to show the error"
        )
    )]
    fn fetch_files(&mut self, key: &Key) {
        let name = key.to_string();
        let generation = self.prs.get(&name).map_or(0, |st| st.generation);
        let result = self.spawn(gh::files_args(key), "", Job::Files(name.clone(), generation));
        let Some(st) = self.prs.get_mut(&name) else { return };
        st.files = Some(match result {
            Ok(_) => Loaded::Loading,
            Err(err) => Loaded::Failed(err),
        });
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "a pull request closed meanwhile has nowhere to show the error"
        )
    )]
    fn fetch_patch(&mut self, key: &Key, path: &str) {
        let name = key.to_string();
        if self.prs.get(&name).is_none_or(|st| st.patches.contains_key(path)) {
            return;
        }
        let generation = self.prs.get(&name).map_or(0, |st| st.generation);
        let job = Job::Patch(name.clone(), generation, path.to_owned());
        let result = self.spawn(gh::patch_args(key, path), "", job);
        let Some(st) = self.prs.get_mut(&name) else { return };
        let state = match result {
            Ok(_) => Loaded::Loading,
            Err(err) => Loaded::Failed(err),
        };
        st.patches.insert(path.to_owned(), state);
    }

    /// The file view `view`'s pane picked in pull request `name`.
    fn picked_path(&self, view: u64, name: &str) -> Option<String> {
        let st = self.prs.get(name)?;
        let Some(Loaded::Ready(files)) = &st.files else { return None };
        let file =
            self.panes.get(view).and_then(|p| p.pr.as_ref()).filter(|ui| ui.name == name)?.file;
        files.get(file).map(|f| f.path.clone())
    }

    fn finish_open(
        &mut self,
        id: &str,
        out: &str,
        ok: bool,
        fail: impl FnOnce() -> String,
        now: u64,
    ) {
        let result = out.lines().rev().find_map(Key::parse).filter(|_| ok).ok_or_else(fail);
        self.resolved.retain(|_, (at, _)| now.saturating_sub(*at) < 60);
        self.resolved.insert(id.to_owned(), (now, result));
    }

    fn take_open(&mut self, id: &str, now: u64) -> Result<Option<Key>, String> {
        if matches!(self.jobs.get(id), Some(Job::AgentOpen)) {
            return Ok(None);
        }
        let (_, result) = self
            .resolved
            .remove(id)
            .filter(|(at, _)| now.saturating_sub(*at) < 60)
            .ok_or("The pull request lookup expired.")?;
        result.map(Some)
    }

    /// One of our processes exited: read what it said.
    fn finished(&mut self, id: &str, code: Option<i32>) {
        let Some(job) = self.jobs.remove(id) else { return };
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        let cut = output.missed > 0;
        let ok = code == Some(0) && !cut;
        if !ok && gh::setup_failure(&out) {
            host::recheck_requirements();
        }
        let fail = |out: &str| {
            if cut { "gh said more than the app can read.".to_owned() } else { gh::failure(out) }
        };
        match job {
            Job::Pr(name, check_reviews) => {
                let notify_enabled = self.notify_reviews;
                let watch_override = self.watch_override(&name);
                let Some(st) = self.prs.get_mut(&name) else { return };
                if st.reading.as_ref().is_none_or(|(reading, _)| reading != id) {
                    return;
                }
                st.reading = None;
                st.fetched = host::now();
                // A refresh that changed nothing draws nothing (but the
                // header's spinner, if the user asked for it).
                let mut changed = std::mem::take(&mut st.asked);
                let mut review_notice: Option<(Pr, gh::Event)> = None;
                match gh::parse_pr(&out) {
                    Ok(pr) => {
                        // Also check `st.review_event_pending` in case a review
                        // event arrived while a non-review fetch was already in
                        // flight and this response already includes the review.
                        // Check `old.state.is_open()` too so auto-merge right
                        // after approval doesn't drop the approval notification.
                        if (check_reviews || st.review_event_pending)
                            && let Some(old) = st.pr.as_ref()
                            && (should_notify(notify_enabled, watch_override, &pr)
                                || should_notify(notify_enabled, watch_override, old))
                            && let Some(newest) = gh::new_reviews(old, &pr).into_iter().next()
                        {
                            review_notice = Some((pr.clone(), newest.clone()));
                            st.review_event_pending = false;
                        }
                        if st.pr.as_ref().is_some_and(|old| old.head_oid != pr.head_oid) {
                            // New commits: the files and patches read are out of date.
                            st.forget_files();
                            for ui in self
                                .panes
                                .values_mut()
                                .filter_map(|p| p.pr.as_mut())
                                .filter(|ui| ui.name == name)
                            {
                                ui.showing_diff = false;
                            }
                        }
                        if st.pr.as_ref() != Some(&pr) || st.error.is_some() {
                            st.timeline_rev += 1;
                            st.pr = Some(pr);
                            st.error = None;
                            changed = true;
                            remember(PR_PREFIX, PR_INDEX, STORED_PRS, &name, Some(&out));
                        } else {
                            // The same answer: skip disk writes on unchanged polls.
                            remember(PR_PREFIX, PR_INDEX, STORED_PRS, &name, None);
                        }
                    }
                    Err(err) => {
                        st.error = Some(if cut { fail(&out) } else { err });
                        changed = true;
                    }
                }
                self.sync_listeners();
                let reread = self.prs.get(&name).is_some_and(|st| {
                    (st.on_screen && st.stale)
                        || (st.in_panes && (st.review_event_pending || st.state_event_pending))
                });
                if let Some((pr, review)) = review_notice
                    && let Some(key) = Key::parse(&name)
                {
                    notify_review(&key, &pr, &review);
                }
                self.publish();
                if changed {
                    self.probe_project_repos();
                    self.rebuild_pr_thread_map();
                }
                if reread {
                    // An event came while it was being read.
                    self.settle();
                }
                if !changed {
                    return;
                }
            }
            Job::Files(name, generation) => {
                let Some(st) = self.prs.get_mut(&name) else { return };
                if st.generation != generation {
                    return;
                }
                st.files_rev += 1;
                st.files = Some(if ok {
                    match gh::parse_files(&out) {
                        Ok(files) => {
                            let last = files.len().saturating_sub(1);
                            for ui in self
                                .panes
                                .values_mut()
                                .filter_map(|p| p.pr.as_mut())
                                .filter(|ui| ui.name == name)
                            {
                                ui.file = ui.file.min(last);
                            }
                            Loaded::Ready(files)
                        }
                        Err(err) => Loaded::Failed(err),
                    }
                } else {
                    Loaded::Failed(fail(&out))
                });
            }
            Job::Patch(name, generation, path) => {
                let Some(st) = self.prs.get_mut(&name) else { return };
                if st.generation != generation {
                    return;
                }
                let state = if !ok {
                    Loaded::Failed(fail(&out))
                } else if out.contains(gh::NO_PATCH) {
                    Loaded::Failed(
                        "GitHub doesn't show this file's diff: it's too big, or binary.".into(),
                    )
                } else {
                    let mut lines = gh::parse_patch(&out);
                    let cut = lines.len() > MAX_DIFF_LINES;
                    lines.truncate(MAX_DIFF_LINES);
                    self.next += 1;
                    self.revs.insert(self.next, (name.clone(), path.clone()));
                    Loaded::Ready(Patch { lines, rev: self.next, cut })
                };
                if let Some(Loaded::Ready(old)) = st.patches.insert(path, state) {
                    self.revs.remove(&old.rev);
                }
            }
            Job::List(query) => self.listed(id, &query, &out, ok),
            Job::Repo(folder) => self.repo_found(id, &folder, &out, ok),
            Job::Mutate(name) => self.mutated(id, &name, &out, ok, cut),
            Job::ThreadBranch(thread, dir, branch) => {
                self.thread_branch_resolved(id, &thread, &dir, &branch, &out, ok);
            }
            Job::AgentOpen => {
                // Only the poll still has the caller that requested the pane.
                self.finish_open(id, &out, ok, || fail(&out), host::now());
            }
            Job::Resolve(target) => {
                let key = out.lines().rev().find_map(Key::parse).filter(|_| ok);
                match (key, target) {
                    (key, Some(target)) => {
                        let err = fail(&out);
                        if let Some((slot, shown, new_ref, keep_focus)) = self
                            .finish_branch_resolve(target, key, &out, &err, |v| {
                                host::focused_view() == Some(v)
                            })
                        {
                            self.replace_in_pane(&slot, &shown, &new_ref, keep_focus);
                        }
                    }
                    // Claude asked (`call`): don't take the user's keyboard.
                    (Some(key), None) => self.open(&key, false),
                    (None, None) => notify_error("Couldn't find the pull request", &fail(&out)),
                }
            }
        }
        // Patches dropped with their pull requests leave their revs behind.
        let prs = &self.prs;
        self.revs.retain(|_, (name, path)| {
            prs.get(name).is_some_and(|st| st.patches.contains_key(path))
        });
        host::request_render();
    }

    /// Show a pull request where the layout likes; `focus`: with the keyboard.
    fn open(&mut self, key: &Key, focus: bool) {
        if focus {
            self.focus_next = Some(key.to_string());
        }
        host::open(&Ref::new(ID, key.to_string()).as_string(), Placement::Auto);
        host::request_render();
    }

    /// Show a pull request opened from a thread's drawer as a tab in that
    /// thread's pane.
    fn open_in_thread_tab(&mut self, view: Option<u64>, thread: &str, key: &Key) {
        let name = key.to_string();
        self.focus_next = Some(name.clone());
        let reference = Ref::new(ID, name).as_string();
        workspace::open_in_thread_tab(view, thread, &reference);
        host::request_render();
    }

    fn load_dismissed_links(&mut self) {
        self.dismissed_links.clear();
        let Some(raw) = host::kv_get(DISMISSED_LINKS_KEY) else { return };
        for line in raw.lines() {
            if let Some((thread, pr)) = line.split_once('\t')
                && !thread.is_empty()
                && !pr.is_empty()
            {
                let pair = (thread.to_owned(), pr.to_ascii_lowercase());
                if !self.dismissed_links.contains(&pair) {
                    self.dismissed_links.push(pair);
                }
            }
        }
        self.dismissed_links.truncate(MAX_DISMISSED_LINKS);
    }

    fn save_dismissed_links(&self) {
        if self.dismissed_links.is_empty() {
            host::kv_set(DISMISSED_LINKS_KEY, None);
        } else {
            let body: Vec<String> =
                self.dismissed_links.iter().map(|(t, p)| format!("{t}\t{p}")).collect();
            host::kv_set(DISMISSED_LINKS_KEY, Some(&body.join("\n")));
        }
    }

    fn dismiss_link(&mut self, thread_id: &str, pr_name: &str) {
        let pair = (thread_id.to_owned(), pr_name.to_ascii_lowercase());
        self.dismissed_links.retain(|existing| existing != &pair);
        self.dismissed_links.insert(0, pair);
        self.dismissed_links.truncate(MAX_DISMISSED_LINKS);
        self.save_dismissed_links();
        if let Some(links) = self.thread_links.get_mut(thread_id)
            && links.pinned_pr.as_ref().is_some_and(|k| k.to_string().eq_ignore_ascii_case(pr_name))
        {
            links.pinned_pr = None;
        }
        self.rebuild_pr_thread_map();
        host::request_render();
    }

    fn load_notify_settings(&mut self) {
        self.notify_reviews = host::kv_get(NOTIFY_REVIEWS_KEY).as_deref() != Some("off");
        self.watch_overrides.clear();
        let Some(raw) = host::kv_get(WATCH_OVERRIDES_KEY) else { return };
        for line in raw.lines() {
            if let Some((pr, val)) = line.split_once('\t')
                && !pr.is_empty()
                && matches!(val, "on" | "off")
            {
                let key = pr.to_ascii_lowercase();
                if !self.watch_overrides.iter().any(|(k, _)| k == &key) {
                    self.watch_overrides.push((key, val == "on"));
                }
            }
        }
        self.watch_overrides.truncate(MAX_WATCH_OVERRIDES);
    }

    fn save_watch_overrides(&self) {
        if self.watch_overrides.is_empty() {
            host::kv_set(WATCH_OVERRIDES_KEY, None);
        } else {
            let body: Vec<String> = self
                .watch_overrides
                .iter()
                .map(|(pr, on)| format!("{pr}\t{}", if *on { "on" } else { "off" }))
                .collect();
            host::kv_set(WATCH_OVERRIDES_KEY, Some(&body.join("\n")));
        }
    }

    fn set_notify_reviews(&mut self, on: bool) {
        self.notify_reviews = on;
        host::kv_set(NOTIFY_REVIEWS_KEY, if on { None } else { Some("off") });
        self.sync_listeners();
        host::request_render();
    }

    fn watch_override(&self, name: &str) -> Option<bool> {
        watch_override_in(&self.watch_overrides, name)
    }

    fn should_notify_pr(&self, name: &str, pr: &Pr) -> bool {
        should_notify(self.notify_reviews, self.watch_override(name), pr)
    }

    fn toggle_pr_notify(&mut self, name: &str) {
        let Some(pr) = self.prs.get(name).and_then(|st| st.pr.as_ref()) else { return };
        if !pr.state.is_open() {
            return;
        }
        let default = self.notify_reviews && pr.is_authored_by_viewer();
        let next = !self.should_notify_pr(name, pr);
        let key = name.to_ascii_lowercase();
        self.watch_overrides.retain(|(n, _)| n != &key);
        if next != default {
            self.watch_overrides.insert(0, (key, next));
            self.watch_overrides.truncate(MAX_WATCH_OVERRIDES);
        }
        self.save_watch_overrides();
        self.sync_listeners();
        host::request_render();
    }

    /// Keep `gh event listen` running for open PRs that are on screen OR open
    /// in a hidden tab/workspace with review notifications enabled; stop all
    /// others immediately.
    fn sync_listeners(&mut self) {
        let mut to_start: Vec<String> = Vec::new();
        for (name, st) in &mut self.prs {
            let keep = st.pr.as_ref().is_some_and(|pr| {
                pr.state.is_open()
                    && (st.on_screen
                        || (st.in_panes
                            && should_notify(
                                self.notify_reviews,
                                watch_override_in(&self.watch_overrides, name),
                                pr,
                            )))
            });
            if keep {
                if st.listener.is_none() && !st.no_events && !self.waiting {
                    to_start.push(name.clone());
                }
            } else {
                if !st.on_screen {
                    st.stale = false;
                }
                st.review_event_pending = false;
                st.state_event_pending = false;
                if let Some(listener) = st.listener.take() {
                    process::kill(&listener.id);
                    process::forget(&listener.id);
                }
            }
        }
        for name in to_start {
            if self.waiting {
                break;
            }
            if let Some(key) = Key::parse(&name) {
                self.listen(&key);
            }
        }
    }

    /// Serialize per-pane state for hot reload (desktop slots only).
    pub(crate) fn save_panes_json(&self) -> String {
        use json::Value;
        let mut panes: std::collections::BTreeMap<String, Value> = Default::default();
        // A phone's views are mounted again after a reload, afresh.
        let slots =
            self.panes.iter_slots().filter(|(slot, _)| !slot.starts_with(phone::SLOT_PREFIX));
        for (slot, state) in slots {
            let mut pane = std::collections::BTreeMap::new();
            if let Some(ui) = &state.pr {
                pane.insert("pr".to_owned(), Value::String(ui.name.clone()));
                pane.insert("tab".to_owned(), Value::String(ui.tab.name().to_owned()));
            }
            if let Some(ask) = &state.ask {
                pane.insert("list".to_owned(), Value::String(ask.tab.name().to_owned()));
                pane.insert(
                    "scope_mode".to_owned(),
                    Value::String(ask.scope_mode.name().to_owned()),
                );
                if let Some(scope) = &ask.scope {
                    pane.insert("scope".to_owned(), Value::String(scope.clone()));
                }
                if let Some(folder) = ask.folder.as_deref() {
                    pane.insert("folder".to_owned(), Value::String(folder.to_owned()));
                }
                if ask.launch == LaunchState::Done {
                    pane.insert("launched".to_owned(), Value::Bool(true));
                }
                // The box keeps its text over a reload: so does its search.
                if !ask.search.is_empty() {
                    pane.insert("search".to_owned(), Value::String(ask.search.clone()));
                }
            }
            if !pane.is_empty() {
                panes.insert(slot.to_owned(), Value::Object(pane));
            }
        }
        let mut state = std::collections::BTreeMap::new();
        state.insert("panes".to_owned(), Value::Object(panes));
        Value::Object(state).to_string()
    }

    /// Restore per-pane state serialized by [`Self::save_panes_json`]. Legacy
    /// saved lists without `"scope_mode"` restore as [`ScopeMode::Manual`] so
    /// existing panes keep their choice across upgrade.
    pub(crate) fn restore_panes_json(&mut self, raw: &str) {
        let panes = json::Value::parse(raw);
        let panes = panes.as_ref().and_then(|p| p.get("panes")).and_then(json::Value::as_object);
        for (slot, pane) in panes.into_iter().flatten() {
            let text = |k: &str| pane.get(k).and_then(json::Value::as_str).map(str::to_owned);
            let mut state = PaneState::default();
            if let Some(name) = text("pr") {
                let tab = text("tab").as_deref().and_then(Tab::parse).unwrap_or_default();
                state.pr = Some(PrUi { name, tab, ..PrUi::default() });
            }
            if let Some(tab) = text("list").as_deref().and_then(list::ListTab::parse) {
                let scope_mode = text("scope_mode")
                    .as_deref()
                    .and_then(ScopeMode::parse)
                    .unwrap_or(ScopeMode::Manual);
                let scope = text("scope").filter(|s| gh::is_repo(s));
                let folder = text("folder")
                    .filter(|f| !f.is_empty())
                    .map_or(FolderState::Unchecked, FolderState::Some);
                let launch = if pane.get("launched").and_then(json::Value::as_bool).unwrap_or(false)
                {
                    LaunchState::Done
                } else {
                    LaunchState::Idle
                };
                let search = text("search").unwrap_or_default();
                let typed = search.clone();
                state.ask = Some(Ask {
                    tab,
                    scope_mode,
                    scope,
                    folder,
                    launch,
                    search,
                    typed,
                    ..Ask::default()
                });
            }
            if state.pr.is_some() || state.ask.is_some() {
                self.panes.insert_slot(slot.clone(), state);
            }
        }
    }

    /// Show a pull request in view `view`'s pane, which shows `shown` now.
    fn show_instead(&mut self, view: u64, shown: &str, key: &Key, focus: bool) {
        if focus {
            self.focus_next = Some(key.to_string());
        }
        self.swap(view, shown, &Ref::new(ID, key.to_string()).as_string());
        host::request_render();
    }

    /// Show `new` in view `view`'s pane instead of `shown`. A view a
    /// paired computer mounted opens `new` there instead: this Mac's layout
    /// doesn't place it.
    pub(crate) fn swap(&self, view: u64, shown: &str, new: &str) {
        // An action, not a render: asking the host covers views that never
        // went through `note_elsewhere` (the issues pane).
        if self.elsewhere.contains(&view) || host::phone_views().iter().any(|v| v.id == view) {
            host::open(new, Placement::Auto);
        } else {
            host::call_plugin("hal.layouts", "show-instead", &[shown.to_owned(), new.to_owned()]);
        }
    }

    /// Remember whether `view` is a pane another computer mounted. Asks the
    /// host only while the view has no slot here (a local pane's first
    /// render), and keeps the answer.
    fn note_elsewhere(&mut self, view: &ViewInfo) {
        if self.panes.slot(view.id).is_none()
            && !self.elsewhere.contains(&view.id)
            && hal_sdk::remote::mounted_elsewhere(view)
        {
            self.elsewhere.insert(view.id);
        }
    }

    /// Whether `view` knows where it is: its slot in this window is
    /// learned, or another computer mounted it (it never gets a slot).
    pub(crate) fn bound(&self, view: u64) -> bool {
        self.panes.slot(view).is_some() || self.elsewhere.contains(&view)
    }

    /// Replace `shown` with `new_ref` inside the exact layout `slot` (even if
    /// offscreen or in a hidden tab), keeping focus only when `keep_focus` is
    /// true and that pane is currently focused in the active workspace.
    fn replace_in_pane(&mut self, slot: &str, shown: &str, new_ref: &str, keep_focus: bool) {
        if keep_focus {
            if let Some(name) = Ref::parse(new_ref).and_then(|r| r.id_of(ID).map(str::to_owned)) {
                self.focus_next = Some(name);
            }
            host::call_plugin(
                "hal.layouts",
                "replace-in-pane",
                &[slot.to_owned(), shown.to_owned(), new_ref.to_owned(), "focus".into()],
            );
        } else {
            host::call_plugin(
                "hal.layouts",
                "replace-in-pane",
                &[slot.to_owned(), shown.to_owned(), new_ref.to_owned()],
            );
        }
        host::request_render();
    }

    /// Pure state transition when a launcher's delayed `gh pr view` finishes.
    /// Returns `Some((slot, shown, new_ref, keep_focus))` if a targeted
    /// `replace-in-pane` call should be dispatched, or `None` if discarded or
    /// no PR was found. Non-git / no-remote failures leave `ask.note` empty so
    /// non-git workspaces don't display raw git stderr.
    pub(crate) fn finish_branch_resolve(
        &mut self,
        target: LaunchTarget,
        key: Option<Key>,
        raw_out: &str,
        failure_msg: &str,
        is_focused: impl FnOnce(u64) -> bool,
    ) -> Option<(String, String, String, bool)> {
        let ask = self.panes.by_slot_mut(&target.slot)?.ask.as_mut()?;
        if ask.launch != LaunchState::Looking || ask.launch_gen != target.generation {
            return None;
        }
        ask.launch = LaunchState::Done;
        let Some(key) = key else {
            if !gh::is_no_remote_error(raw_out) && !gh::is_no_remote_error(failure_msg) {
                ask.note = Some(failure_msg.to_owned());
            }
            return None;
        };
        ask.review_target = None;
        let live_view = self.panes.view_for_slot(&target.slot);
        if let Some(v) = live_view {
            self.list_views.remove(&v);
        }
        let keep_focus = live_view.is_some_and(is_focused);
        let new_ref = Ref::new(ID, key.to_string()).as_string();
        Some((target.slot, target.shown, new_ref, keep_focus))
    }

    /// A launcher view: look for the pull request of the branch checked out
    /// in the workspace you're in, else ask.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "an ask box closed meanwhile has nowhere to show the error"
        )
    )]
    fn launch(&mut self, view: &ViewInfo) {
        let Some(slot) = self.panes.slot(view.id).map(str::to_owned) else { return };
        let folder = self
            .ask(view.id)
            .and_then(|a| a.folder.to_option())
            .or_else(|| workspace::here().or_active_thread().folder());
        let generation = if let Some(ask) = self.ask_mut(view.id) {
            ask.launch_gen = ask.launch_gen.wrapping_add(1);
            ask.launch_gen
        } else {
            0
        };
        let mut result = None;
        if let Some(dir) = &folder {
            let shown = Ref::of(view).map(|r| r.as_string()).unwrap_or_default();
            let job = Job::Resolve(Some(LaunchTarget { slot, shown, generation }));
            result = Some(self.spawn(gh::resolve_args(None), dir, job));
        }
        if let Some(ask) = self.ask_mut(view.id) {
            ask.folder = FolderState::from_option(folder);
            ask.note = None;
            ask.launch = match result {
                Some(Ok(_)) => LaunchState::Looking,
                Some(Err(err)) => {
                    ask.error = Some(err);
                    LaunchState::Done
                }
                None => LaunchState::Done,
            };
        }
        // The pane, not the box: the list's keys work at once; `/` searches.
        focus_soon(view.id);
    }

    /// Esc in the list: back to the pull request `/` left there, if any.
    pub(crate) fn list_back(&mut self, view: u64) {
        let is_list = Ref::parse(&reference_of(view)).is_some_and(|r| r.id_of(ID) == Some(LIST));
        let back = self.ask(view).and_then(|a| a.back.as_deref()).and_then(Key::parse);
        let (true, Some(key)) = (is_list, back) else { return };
        self.leave_list(view);
        self.show_instead(view, &Ref::new(ID, LIST).as_string(), &key, true);
    }

    /// The list state of view `view`'s pane.
    pub(crate) fn ask(&self, view: u64) -> Option<&Ask> {
        self.panes.get(view)?.ask.as_ref()
    }

    pub(crate) fn ask_mut(&mut self, view: u64) -> Option<&mut Ask> {
        self.panes.get_mut(view)?.ask.as_mut()
    }

    /// View `view` goes from its list to a pull request: lookups under way
    /// for it no longer count. The pane's list (tab, highlight) stays.
    pub(crate) fn leave_list(&mut self, view: u64) {
        self.list_views.remove(&view);
        if let Some(ask) = self.ask_mut(view) {
            ask.cancel_branch_lookup();
            ask.review_target = None;
        }
    }

    /// Prepare the pane's [`Ask`] when `/` is pressed from pull request `name`:
    /// a pane with no list state yet scopes directly to `name`'s repo in
    /// [`ScopeMode::Auto`] (without clobbering global `kv`); a pane that
    /// already has list state (including a [`ScopeMode::Manual`] choice) keeps
    /// it.
    pub(crate) fn prepare_other_list(
        &mut self,
        view_id: u64,
        name: String,
        folder: impl FnOnce() -> Option<String>,
    ) {
        let slug = Key::parse(&name).map(|k| k.slug());
        let ask = self.panes.get_or_default(view_id).ask.get_or_insert_with(|| Ask {
            scope_mode: ScopeMode::Auto,
            scope: slug,
            folder: FolderState::from_option(folder()),
            ..Ask::default()
        });
        ask.cancel_branch_lookup();
        ask.back = Some(name);
        ask.focus_pending = true;
    }

    /// A list is shown, on the Mac or a phone: thread scans fill its
    /// linked-conversation labels.
    pub(crate) fn any_list(&self) -> bool {
        !self.list_views.is_empty() || !self.phone_lists.is_empty()
    }

    /// Pull request `key` is drawn in view `view`: keep its copy, read it
    /// when it's new or stale, follow it, and read the files and the picked
    /// file's patch the Code tab shows. `pane`: a pane on the Mac (it's
    /// named in the catalog). Returns whether it's newly in a pane.
    fn prepare_pr(&mut self, view: u64, key: &Key, pane: bool) -> bool {
        let name = key.to_string();
        if !self.prs.contains_key(&name) {
            self.prs.insert(name.clone(), stored_pr(&name));
        }
        let now = host::now();
        let (revalidate, newly_in_panes) = match self.prs.get_mut(&name) {
            Some(st) => {
                st.last_shown = now;
                let newly = !std::mem::replace(&mut st.on_screen, true);
                // Shown again: the copy now, GitHub's answer when it comes.
                // (An open one that has events re-reads anyway when its new
                // listener attaches; this starts sooner, and covers the rest.)
                let revalidate = newly
                    && st.reading.is_none()
                    && (st.stale || (st.fetched > 0 && now >= st.fetched + REVALIDATE_SECS));
                (revalidate, pane && !std::mem::replace(&mut st.in_panes, true))
            }
            None => (false, false),
        };
        if revalidate {
            self.fetch(key);
        }
        self.refresh_if_due(key);
        let ui = self.ui_mut(view, &name);
        let code = ui.tab == Tab::Code;
        // The phone shows a file's diff only once it's picked.
        let diff = code && (pane || ui.showing_diff);
        if code && self.prs.get(&name).is_some_and(|st| st.files.is_none() && st.pr.is_some()) {
            self.fetch_files(key);
        }
        if diff && let Some(path) = self.picked_path(view, &name) {
            self.fetch_patch(key, &path);
        }
        newly_in_panes
    }

    /// How view `view`'s pane shows pull request `name` (afresh for another).
    fn ui_mut(&mut self, view: u64, name: &str) -> &mut PrUi {
        let pane_key = self.panes.key(view);
        let reset = self
            .panes
            .get(view)
            .and_then(|p| p.pr.as_ref())
            .is_some_and(|ui| !ui.name.is_empty() && ui.name != name);
        if reset {
            host::set_input_text(&view::comment_input_id(&pane_key), "");
            host::set_input_text(&view::review_input_id(&pane_key), "");
        }
        let ui = self.panes.get_or_default(view).pr.get_or_insert_with(PrUi::default);
        if ui.name != name {
            *ui = PrUi { name: name.to_owned(), ..PrUi::default() };
        }
        ui
    }

    /// Reconcile open panes, hidden tabs, and listeners: stop following pull
    /// requests no pane/tab shows any more, keep `gh event listen` alive for
    /// watched open PRs behind tabs/workspaces, and evict excess closed PRs.
    fn forget_closed(&mut self) {
        let views = host::views();
        // This window's views and those another device mounted: a paired
        // computer's panes and drawer sections are drawn here too.
        let remote = host::phone_views();
        let all: Vec<ViewEntry> = views.iter().chain(&remote).cloned().collect();
        let live = |id: &u64| all.iter().any(|v| v.id == *id);
        self.panes.sync_views(&all, ID);
        self.forget_phone_views();
        self.list_views.retain(live);
        if !self.any_list() {
            self.list_scanned = false;
        }
        self.redirected.retain(live);
        self.elsewhere.retain(|id| remote.iter().any(|v| v.id == *id));
        let next_drawer: HashSet<String> = all
            .iter()
            .filter(|v| {
                v.plugin == ID && (v.surface == drawer::SECTION || v.surface == drawer::SUMMARY)
            })
            .filter_map(|v| {
                let thread = json::Value::parse(&v.props)?.get("thread")?.as_str()?.to_owned();
                (!thread.is_empty()).then_some(thread)
            })
            .chain(self.phone_threads().cloned())
            .collect();
        if next_drawer != self.drawer_threads {
            self.drawer_threads = next_drawer;
            self.declare();
        }
        let shown = shown_names(views.iter().map(|v| v.reference.as_str()));
        // On screen counts the phone's and a paired computer's; in a pane
        // (the catalog) only the Mac's.
        let mut on_phone = self.phone_shown();
        on_phone.extend(shown_names(remote.iter().map(|v| v.reference.as_str())));
        let offscreen = host::offscreen();
        let behind = shown_names(offscreen.iter().map(String::as_str));
        // Panes behind tabs aren't drawn, but the catalog names them (their
        // tabs' titles): their pull requests' stored copies.
        for name in shown.iter().chain(&behind).chain(&on_phone) {
            if !self.prs.contains_key(name) {
                self.prs.insert(name.clone(), stored_pr(name));
            }
        }
        let mut panes_changed = self.published.is_none();
        for (name, st) in &mut self.prs {
            if !shown.contains(name) && !on_phone.contains(name) {
                st.on_screen = false;
            }
            let in_panes = shown.contains(name) || behind.contains(name);
            if !in_panes && st.in_panes {
                // Closed: keep what shows it at once, not its diffs.
                st.forget_files();
            }
            panes_changed |= in_panes != std::mem::replace(&mut st.in_panes, in_panes);
        }
        self.sync_listeners();
        // Closed ones stay, for showing at once when opened again: the
        // MEMORY_PRS shown most lately. Never evict PRs shown in drawers or
        // with an in-flight read/mutation.
        if self.prs.len() > MEMORY_PRS {
            let drawer_prs = self.drawer_pr_names();
            let mut ages: Vec<(u64, String)> = self
                .prs
                .iter()
                .filter(|(name, st)| {
                    // Not while shown, on the Mac or a phone.
                    !st.in_panes
                        && !st.on_screen
                        && st.listener.is_none()
                        && st.reading.is_none()
                        && st.mutating.is_none()
                        && !drawer_prs.contains(*name)
                })
                .map(|(name, st)| (st.last_shown, name.clone()))
                .collect();
            ages.sort();
            let extra = self.prs.len() - MEMORY_PRS;
            for (_, name) in ages.into_iter().take(extra) {
                self.prs.remove(&name);
            }
        }
        if panes_changed {
            self.publish();
        }
        self.sync_list_keys();
    }

    /// Name the open pull requests in the catalog (their panes' titles).
    fn publish(&mut self) {
        let mut open: Vec<(String, String)> = self
            .prs
            .iter()
            .filter(|(_, st)| st.in_panes)
            .map(|(name, st)| {
                (name.clone(), st.pr.as_ref().map(|p| p.title.clone()).unwrap_or_default())
            })
            .collect();
        open.sort();
        if self.published.as_ref() == Some(&open) {
            return;
        }
        let launcher = CatalogEntry {
            reference: Ref::new(ID, LAUNCHER).as_string(),
            title: TITLE.into(),
            icon: Some("git-branch".into()),
            detail: Some("The PR of the branch you're on, or a list of yours".into()),
            keywords: KEYWORDS.map(str::to_owned).to_vec(),
            ..Default::default()
        };
        let list = CatalogEntry {
            reference: Ref::new(ID, LIST).as_string(),
            title: "Pull requests".into(),
            icon: Some("list".into()),
            detail: Some("Yours, those waiting on your review, a repository's".into()),
            keywords: KEYWORDS.map(str::to_owned).to_vec(),
            ..Default::default()
        };
        let entries: Vec<CatalogEntry> = [launcher, list]
            .into_iter()
            .chain(open.iter().map(|(name, title)| {
                CatalogEntry {
                    reference: Ref::new(ID, name.clone()).as_string(),
                    // `owner/repo#n` names the pane, so the view doesn't
                    // repeat it; it shows the title. ⌘K reads the title in
                    // the detail (and finds it by it).
                    title: name.clone(),
                    icon: Some("git-branch".into()),
                    detail: (!title.is_empty()).then(|| title.clone()),
                    keywords: KEYWORDS.map(str::to_owned).to_vec(),
                    ..Default::default()
                }
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(open);
    }
}

// ---- Clicks and keys -----------------------------------------------------------------

impl Prs {
    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let keys: Vec<_> =
                KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
            self.keys = Some(keys);
            self.list_keys = None;
        }
        self.sync_list_keys();
    }

    /// Claim the keys for whichever of our views has the keyboard: the
    /// list's (arrows, Esc) only while a list has it, so the arrows still
    /// scroll a pull request. Esc is also claimed while a PR review, merge or
    /// conflict-resolution card is open, so Esc cancels it.
    fn sync_list_keys(&mut self) {
        let Some(keys) = &self.keys else { return };
        let focused_view = host::focused_view();
        let focused_list = focused_view
            .filter(|v| self.list_views.contains(v) || self.issues.views.contains_key(v));
        let back = focused_list.is_some_and(|v| {
            if self.issues.views.contains_key(&v) {
                return self.issues_back(v);
            }
            let list = Ref::parse(&reference_of(v)).is_some_and(|r| r.id_of(ID) == Some(LIST));
            self.ask(v).is_some_and(|a| a.review_target.is_some() || (list && a.back.is_some()))
        }) || focused_view.is_some_and(|v| {
            !self.list_views.contains(&v)
                && self.panes.get(v).and_then(|p| p.pr.as_ref()).is_some_and(PrUi::has_overlay)
        });
        let now = (focused_list.is_some(), back);
        if self.list_keys == Some(now) {
            return;
        }
        let (list, back) = now;
        // Esc only where it goes back or cancels a card; elsewhere it's the app's.
        let claimed: Vec<String> = keys
            .iter()
            .filter(|(name, _)| match *name {
                "list-back" => back,
                name => list || !LIST_ONLY_KEYS.contains(&name),
            })
            .flat_map(|(_, k)| k.iter().cloned())
            .collect();
        host::set_view_keys(&claimed);
        self.list_keys = Some(now);
    }

    fn key(&mut self, key: &str) {
        let Some(keys) = &self.keys else { return };
        let Some((name, _)) = keys.iter().find(|(_, k)| k.iter().any(|k| k == key)) else {
            return;
        };
        if let Some((view, _)) = self.view
            && self.issues.views.contains_key(&view)
        {
            let name = *name;
            self.issues_key(view, name);
            return;
        }
        if let Some((view, _)) = self.view
            && self.list_views.contains(&view)
        {
            self.list_key(view, name);
            return;
        }
        let action = match *name {
            "summary" | "timeline" | "code" => format!("tab:{name}"),
            "next-tab" => "tab-step:1".into(),
            "prev-tab" => "tab-step:-1".into(),
            "next-file" => "step:1".into(),
            "prev-file" => "step:-1".into(),
            other => other.to_owned(),
        };
        self.action(&action);
    }

    /// The pull request of the view that last had an event.
    fn current(&self) -> Option<Key> {
        self.view.as_ref().and_then(|(_, name)| name.as_deref()).and_then(Key::parse)
    }

    fn action(&mut self, action: &str) {
        let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
        if let Some((view, _)) = self.view
            && self.issues_action(view, verb, arg)
        {
            return;
        }
        if verb == "open-url" {
            host::open_url(arg);
            return;
        }
        if verb == "open-thread" {
            if !arg.is_empty() {
                host::open(&Ref::thread(arg.to_owned()).as_string(), Placement::Auto);
            }
            return;
        }
        if verb == "drawer-open" {
            if let Some((thread, name)) = arg.split_once('|')
                && let Some(key) = Key::parse(name)
            {
                self.open_in_thread_tab(self.view.as_ref().map(|(v, _)| *v), thread, &key);
            } else if let Some(key) = Key::parse(arg) {
                self.open(&key, true);
            }
            return;
        }
        if verb == "settings-notify" {
            self.set_notify_reviews(arg != "off");
            return;
        }
        if verb == "unlink-thread" {
            if let Some((thread_id, pr_name)) = arg.split_once('|')
                && !thread_id.is_empty()
                && !pr_name.is_empty()
            {
                self.dismiss_link(thread_id, pr_name);
            }
            return;
        }
        if verb == "drawer-refresh" {
            if !arg.is_empty() {
                self.refresh_drawer_thread(arg);
            }
            return;
        }
        if verb == "review-thread" {
            if let Some((view_id, _)) = self.view {
                if self.list_views.contains(&view_id) {
                    if let Some(key) = Key::parse(arg) {
                        self.start_review_in_thread(view_id, &key, true);
                    }
                } else if let Some(key) = self.current() {
                    let name = key.to_string();
                    if let Some((tid, _)) = self.pr_to_thread.get(&name).cloned() {
                        host::open(&Ref::thread(tid).as_string(), Placement::Auto);
                    } else {
                        self.start_review_in_thread(view_id, &key, false);
                    }
                }
            }
            return;
        }
        if verb == "review-thread-start" {
            if let Some((view_id, _)) = self.view {
                if self.list_views.contains(&view_id) {
                    if let Some(target) = self.ask(view_id).and_then(|a| a.review_target.clone()) {
                        self.launch_review_thread(view_id, &target, arg, true);
                    }
                } else if let Some(key) = self.current() {
                    self.launch_review_thread(view_id, &key, arg, false);
                }
            }
            return;
        }
        if verb == "review-thread-cancel" {
            if let Some((view_id, _)) = self.view {
                if self.list_views.contains(&view_id) {
                    if let Some(ask) = self.ask_mut(view_id) {
                        ask.review_target = None;
                    }
                } else if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut())
                    && matches!(ui.overlay, Some(Overlay::ReviewThread))
                {
                    ui.overlay = None;
                }
                self.sync_list_keys();
                host::focus_view_itself(view_id);
                host::request_render();
            }
            return;
        }
        if verb == "other" {
            let Some((view_id, name)) = self.view.clone() else { return };
            if self.list_views.contains(&view_id) {
                // In the list already: search.
                host::focus_input(&list::input_id(&self.panes.key(view_id)));
                return;
            }
            // From a pull request: the pane's list in its place, Esc comes
            // back, and the list takes the keyboard.
            let Some(name) = name else { return };
            let list = Ref::new(ID, LIST).as_string();
            if self.elsewhere.contains(&view_id) {
                // Another computer's pane: that computer's layout places the
                // list (in this tab), with nothing to go back to.
                host::open(&list, Placement::Auto);
                return;
            }
            self.prepare_other_list(view_id, name, || {
                workspace::here().or_active_thread().folder()
            });
            host::call_plugin("hal.layouts", "show-instead", &[reference_of(view_id), list]);
            return;
        }
        if verb == "list-back" {
            if let Some((view_id, _)) = self.view {
                if self.list_views.contains(&view_id) {
                    self.list_back(view_id);
                } else {
                    self.cancel_pr_overlays(view_id);
                }
            }
            return;
        }
        if matches!(verb, "list-tab" | "list-pick" | "scope" | "scope-set" | "list-refresh") {
            // Only in a list (`s` is a key in a pull request's view too).
            if let Some((view_id, _)) = self.view
                && self.list_views.contains(&view_id)
            {
                self.list_action(view_id, verb, arg);
            }
            return;
        }
        let Some(key) = self.current() else { return };
        let Some((view_id, _)) = self.view else { return };
        let name = key.to_string();
        if verb == "refresh" {
            let Some(st) = self.prs.get_mut(&name) else { return };
            st.forget_files();
            if st.reading.is_none() {
                st.asked = true;
                self.fetch(&key);
            }
            host::request_render();
            return;
        }
        if verb == "toggle-notify" {
            self.toggle_pr_notify(&name);
            return;
        }
        if verb == "dismiss-error" {
            if let Some(st) = self.prs.get_mut(&name) {
                st.action_error = None;
            }
            host::request_render();
            return;
        }
        if verb == "open-linked-thread" {
            if let Some((thread_id, _)) = self.pr_to_thread.get(&name).cloned() {
                host::open(&Ref::thread(thread_id).as_string(), Placement::Auto);
            }
            return;
        }
        if verb == "review-in-thread" {
            self.start_review_in_thread(view_id, &key, false);
            return;
        }
        if matches!(
            verb,
            "review"
                | "review-cancel"
                | "review-submit"
                | "comment"
                | "comment-submit"
                | "merge"
                | "merge-method"
                | "merge-cancel"
                | "merge-confirm"
                | "resolve-conflicts"
                | "resolve-start"
                | "resolve-cancel"
        ) {
            self.pr_write_action(view_id, &key, verb, arg);
            return;
        }
        let files = match self.prs.get(&name).map(|st| &st.files) {
            Some(Some(Loaded::Ready(files))) => files.len(),
            _ => 0,
        };
        let ui = self.ui_mut(view_id, &name);
        match verb {
            "tab" => {
                if let Some(tab) = Tab::parse(arg) {
                    ui.tab = tab;
                }
            }
            "tab-step" => ui.tab = ui.tab.step(arg.parse().unwrap_or(1)),
            "checks" => ui.checks_open = !ui.checks_open,
            "description" => ui.body_folded = !ui.body_folded,
            "toggle-comment" if !arg.is_empty() => {
                if !ui.expanded_comments.remove(arg) {
                    ui.expanded_comments.insert(arg.to_owned());
                }
            }
            "web" => host::open_url(&key.url()),
            "copy-checkout" => {
                host::copy_to_clipboard(&format!(
                    "gh pr checkout {} --repo {}",
                    key.number,
                    key.slug()
                ));
            }
            "file" => {
                if let Ok(ix) = arg.parse() {
                    ui.tab = Tab::Code;
                    ui.file = ix;
                    ui.showing_diff = true;
                }
            }
            "step" => {
                let pane_key = self.panes.key(view_id);
                let ui = self.ui_mut(view_id, &name);
                if ui.tab != Tab::Code || files == 0 {
                    return;
                }
                let step: isize = arg.parse().unwrap_or(1);
                ui.file = ui.file.saturating_add_signed(step).min(files - 1);
                host::scroll_to_child(&view::files_list(&pane_key, &name), ui.file as u32);
            }
            "show-file" if ui.tab == Tab::Code => {
                ui.showing_diff = true;
            }
            "back" => ui.showing_diff = false,
            _ => return,
        }
        host::request_render();
    }
}

// ---- Review, comment, merge and conflict resolution ---------------------------------

impl Prs {
    fn is_comment_input(&self, view_id: u64, input_id: &str) -> bool {
        let pane_key = self.panes.key(view_id);
        input_id
            .strip_prefix("pr-comment-")
            .is_some_and(|raw| self.panes.resolve_key(raw) == pane_key)
    }

    fn is_review_input(&self, view_id: u64, input_id: &str) -> bool {
        let pane_key = self.panes.key(view_id);
        input_id
            .strip_prefix("pr-review-")
            .is_some_and(|raw| self.panes.resolve_key(raw) == pane_key)
    }

    /// Update saved drafts as the user types in a PR pane's inputs.
    fn pr_input_changed(&mut self, view_id: u64, input_id: &str, text: &str) {
        let Some(key) = self.current() else { return };
        let name = key.to_string();
        let was_empty;
        if self.is_comment_input(view_id, input_id) {
            let ui = self.ui_mut(view_id, &name);
            was_empty = ui.comment_draft.trim().is_empty();
            text.clone_into(&mut ui.comment_draft);
            if was_empty != text.trim().is_empty() {
                host::request_render();
            }
        } else if self.is_review_input(view_id, input_id) {
            let ui = self.ui_mut(view_id, &name);
            was_empty = ui.review_draft.trim().is_empty();
            text.clone_into(&mut ui.review_draft);
            if was_empty != text.trim().is_empty() {
                host::request_render();
            }
        }
    }

    fn pr_input_key(&mut self, view_id: u64, input_id: &str, key: &str, text: &str) {
        match key {
            "cmd-enter" | "ctrl-enter" => self.pr_input_submit(view_id, input_id, text, true),
            "escape" => {
                if self.is_review_input(view_id, input_id) {
                    if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut())
                        && matches!(ui.overlay, Some(Overlay::Review))
                    {
                        ui.overlay = None;
                    }
                    self.sync_list_keys();
                    host::request_render();
                }
                host::focus_view_itself(view_id);
            }
            _ => {}
        }
    }

    fn pr_input_submit(&mut self, view_id: u64, input_id: &str, text: &str, force: bool) {
        let Some(key) = self.current() else { return };
        let name = key.to_string();
        if self.is_comment_input(view_id, input_id) {
            text.clone_into(&mut self.ui_mut(view_id, &name).comment_draft);
            self.pr_write_action(view_id, &key, "comment-submit", "");
        } else if self.is_review_input(view_id, input_id) {
            text.clone_into(&mut self.ui_mut(view_id, &name).review_draft);
            // Bare Enter submits when a comment was written; ⌘↩ submits even
            // an empty approval so pressing `a` then Enter can't approve by accident.
            if force || !text.trim().is_empty() {
                self.pr_write_action(view_id, &key, "review-submit", "");
            }
        }
    }

    fn cancel_pr_overlays(&mut self, view_id: u64) {
        if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
            ui.overlay = None;
        }
        self.sync_list_keys();
        host::request_render();
    }

    fn pr_write_action(&mut self, view_id: u64, key: &Key, verb: &str, arg: &str) {
        match verb {
            "review" | "review-cancel" | "review-submit" => {
                self.review_action(view_id, key, verb, arg);
            }
            "comment" | "comment-submit" => self.comment_action(view_id, key, verb),
            "merge" | "merge-method" | "merge-cancel" | "merge-confirm" => {
                self.merge_action(view_id, key, verb, arg);
            }
            "resolve-conflicts" | "resolve-start" | "resolve-cancel" => {
                self.resolve_action(view_id, key, verb, arg);
            }
            _ => return,
        }
        self.sync_list_keys();
        host::request_render();
    }

    fn review_action(&mut self, view_id: u64, key: &Key, verb: &str, arg: &str) {
        let name = key.to_string();
        let busy = self.prs.get(&name).is_some_and(|s| s.mutating.is_some());
        match verb {
            "review" => {
                let can_review =
                    self.prs.get(&name).and_then(|s| s.pr.as_ref()).is_some_and(Pr::can_review);
                if !can_review || busy {
                    return;
                }
                let pane_key = self.panes.key(view_id);
                let kind = ReviewKind::parse(arg);
                let ui = self.ui_mut(view_id, &name);
                let was_open = matches!(ui.overlay, Some(Overlay::Review));
                match kind {
                    Some(k) if was_open && ui.review_kind == k => ui.overlay = None,
                    Some(k) => {
                        ui.overlay = Some(Overlay::Review);
                        ui.review_kind = k;
                    }
                    None => ui.overlay = (!was_open).then_some(Overlay::Review),
                }
                if matches!(ui.overlay, Some(Overlay::Review)) {
                    focus_input_soon(&view::review_input_id(&pane_key));
                } else {
                    host::focus_view_itself(view_id);
                }
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
            }
            "review-cancel" => {
                if busy {
                    return;
                }
                if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
                    ui.overlay = None;
                }
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
                host::focus_view_itself(view_id);
            }
            "review-submit" => {
                let can_review =
                    self.prs.get(&name).and_then(|s| s.pr.as_ref()).is_some_and(Pr::can_review);
                if !can_review || busy {
                    return;
                }
                let pane_key = self.panes.key(view_id);
                let (kind, body) = {
                    let ui = self.ui_mut(view_id, &name);
                    (ui.review_kind, ui.review_draft.clone())
                };
                if let Some(err) = kind.empty_body_error()
                    && body.trim().is_empty()
                {
                    if let Some(st) = self.prs.get_mut(&name) {
                        st.action_error = Some(err.into());
                    }
                    focus_input_soon(&view::review_input_id(&pane_key));
                    return;
                }
                if host::refuse_hal_input("submit a pull request review") {
                    return;
                }
                self.start_mutation(
                    view_id,
                    key,
                    MutationKind::Review(kind),
                    gh::review_args(key, kind, &body),
                );
            }
            _ => {}
        }
    }

    fn comment_action(&mut self, view_id: u64, key: &Key, verb: &str) {
        let name = key.to_string();
        let pane_key = self.panes.key(view_id);
        match verb {
            "comment" => {
                self.ui_mut(view_id, &name).tab = Tab::Timeline;
                focus_input_soon(&view::comment_input_id(&pane_key));
            }
            "comment-submit" => {
                if self.prs.get(&name).is_some_and(|s| s.mutating.is_some()) {
                    return;
                }
                let body = self.ui_mut(view_id, &name).comment_draft.clone();
                if body.trim().is_empty() {
                    return;
                }
                if host::refuse_hal_input("post a pull request comment") {
                    return;
                }
                self.start_mutation(
                    view_id,
                    key,
                    MutationKind::Comment,
                    gh::comment_args(key, &body),
                );
            }
            _ => {}
        }
    }

    fn merge_action(&mut self, view_id: u64, key: &Key, verb: &str, arg: &str) {
        let name = key.to_string();
        let busy = self.prs.get(&name).is_some_and(|s| s.mutating.is_some());
        match verb {
            "merge" => {
                let info = self
                    .prs
                    .get(&name)
                    .and_then(|s| s.pr.as_ref())
                    .filter(|pr| pr.can_merge())
                    .map(|pr| (pr.merge_methods, pr.head_oid.clone()));
                let Some((methods, head_oid)) = info else { return };
                if busy {
                    return;
                }
                let ui = self.ui_mut(view_id, &name);
                if matches!(ui.overlay, Some(Overlay::Merge { .. })) {
                    ui.overlay = None;
                } else {
                    ui.overlay = Some(Overlay::Merge { head_oid });
                    if ui.merge_method.is_none_or(|m| !methods.allows(m)) {
                        ui.merge_method = methods.first();
                    }
                }
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
            }
            "merge-method" => {
                if let Some(method) = MergeMethod::parse(arg)
                    && self
                        .prs
                        .get(&name)
                        .and_then(|s| s.pr.as_ref())
                        .is_some_and(|pr| pr.merge_methods.allows(method))
                {
                    self.ui_mut(view_id, &name).merge_method = Some(method);
                }
            }
            "merge-cancel" => {
                if busy {
                    return;
                }
                if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
                    ui.overlay = None;
                }
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
                host::focus_view_itself(view_id);
            }
            "merge-confirm" => {
                if busy {
                    return;
                }
                let info = self
                    .prs
                    .get(&name)
                    .and_then(|s| s.pr.as_ref())
                    .filter(|pr| pr.can_merge())
                    .map(|pr| (pr.merge_methods, pr.head_oid.clone()));
                let Some((methods, current_oid)) = info else { return };
                let (head_oid, method) = {
                    let Some(ui) = self.panes.get(view_id).and_then(|p| p.pr.as_ref()) else {
                        return;
                    };
                    let Some(Overlay::Merge { head_oid }) = &ui.overlay else { return };
                    if !head_oid.is_empty() && !current_oid.is_empty() && *head_oid != current_oid {
                        return;
                    }
                    let method =
                        ui.merge_method.filter(|m| methods.allows(*m)).or_else(|| methods.first());
                    let Some(method) = method else { return };
                    (head_oid.clone(), method)
                };
                if host::refuse_hal_input("merge a pull request") {
                    return;
                }
                self.start_mutation(
                    view_id,
                    key,
                    MutationKind::Merge(method),
                    gh::merge_args(key, method, &head_oid),
                );
            }
            _ => {}
        }
    }

    fn resolve_action(&mut self, view_id: u64, key: &Key, verb: &str, arg: &str) {
        let name = key.to_string();
        match verb {
            "resolve-conflicts" => {
                let info = self
                    .prs
                    .get(&name)
                    .and_then(|s| s.pr.as_ref())
                    .filter(|pr| pr.has_conflicts())
                    .map(|pr| (pr.base.clone(), pr.head.clone()));
                let Some((base, head)) = info else { return };
                if let Some(thread) = self.linked_thread_for(key, &head) {
                    if host::refuse_hal_input("send conflict resolution to a thread") {
                        return;
                    }
                    if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
                        ui.overlay = None;
                    }
                    let msg = format!(
                        "Merge the base branch (`{base}`) into `{head}` and resolve any conflicts."
                    );
                    host::send(&thread.id, &msg, &[]);
                    host::open(&Ref::thread(thread.id).as_string(), Placement::Auto);
                    return;
                }
                self.probe_project_repos();
                let ui = self.ui_mut(view_id, &name);
                ui.overlay =
                    (!matches!(ui.overlay, Some(Overlay::Resolve))).then_some(Overlay::Resolve);
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
            }
            "resolve-start" => {
                let info = self
                    .prs
                    .get(&name)
                    .and_then(|s| s.pr.as_ref())
                    .map(|pr| (pr.base.clone(), pr.head.clone()));
                let Some((base, head)) = info else { return };
                if arg.is_empty() || host::refuse_hal_input("start a thread to resolve conflicts") {
                    return;
                }
                let prompt = format!(
                    "Check out pull request {} (`gh pr checkout {} --repo {}`), merge `{}` into `{}`, and resolve any conflicts.",
                    key.url(),
                    key.number,
                    key.slug(),
                    base,
                    head,
                );
                match threads::start_worktree_thread(arg, key, Some("conflicts"), &prompt) {
                    Ok(thread_id) => {
                        if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
                            ui.overlay = None;
                        }
                        if let Some(st) = self.prs.get_mut(&name) {
                            st.action_error = None;
                        }
                        self.thread_links.entry(thread_id.clone()).or_default().pinned_pr =
                            Some(key.clone());
                        self.rebuild_pr_thread_map();
                        host::open(&Ref::thread(thread_id).as_string(), Placement::Auto);
                    }
                    Err(err) => {
                        if let Some(st) = self.prs.get_mut(&name) {
                            st.action_error = Some(err);
                        }
                    }
                }
            }
            "resolve-cancel" => {
                if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut()) {
                    ui.overlay = None;
                }
                if let Some(st) = self.prs.get_mut(&name) {
                    st.action_error = None;
                }
                host::focus_view_itself(view_id);
            }
            _ => {}
        }
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "a pull request closed meanwhile has nowhere to show the error"
        )
    )]
    fn start_mutation(&mut self, view_id: u64, key: &Key, kind: MutationKind, args: Vec<String>) {
        let name = key.to_string();
        let slot = self.panes.key(view_id);
        let now = host::now();
        let result = self.spawn(args, "", Job::Mutate(name.clone()));
        let Some(st) = self.prs.get_mut(&name) else { return };
        match result {
            Ok(id) => {
                st.action_error = None;
                st.mutating = Some(PendingMutation { id, kind, started: now, slot, view: view_id });
                self.tick_at(now + GIVE_UP_SECS);
            }
            Err(err) => st.action_error = Some(err),
        }
    }

    fn mutated(&mut self, id: &str, name: &str, out: &str, ok: bool, cut: bool) {
        let Some(st) = self.prs.get_mut(name) else { return };
        if st.mutating.as_ref().is_none_or(|m| m.id != id) {
            return;
        }
        let Some(m) = st.mutating.take() else { return };
        if !ok {
            st.action_error = Some(if cut {
                "gh said more than the app can read.".to_owned()
            } else {
                gh::failure(out)
            });
            return;
        }
        st.action_error = None;
        let slot = self.panes.resolve_key(&m.slot);
        if let Some(ui) = self.panes.by_key_mut(&slot).and_then(|p| p.pr.as_mut())
            && ui.name == name
        {
            match m.kind {
                MutationKind::Comment => {
                    host::set_input_text(&view::comment_input_id(&slot), "");
                    ui.comment_draft.clear();
                    ui.input_gen += 1;
                }
                MutationKind::Review(_) => {
                    host::set_input_text(&view::review_input_id(&slot), "");
                    ui.review_draft.clear();
                    ui.input_gen += 1;
                    if matches!(ui.overlay, Some(Overlay::Review)) {
                        ui.overlay = None;
                    }
                }
                MutationKind::Merge(_) => {
                    if matches!(ui.overlay, Some(Overlay::Merge { .. })) {
                        ui.overlay = None;
                    }
                }
            }
        }
        if matches!(m.kind, MutationKind::Merge(_)) {
            self.mark_lists_stale();
        }
        if let Some(key) = Key::parse(name) {
            let reading = self.prs.get(name).is_some_and(|st| st.reading.is_some());
            if reading {
                if let Some(st) = self.prs.get_mut(name) {
                    st.stale = true;
                }
            } else {
                self.fetch(&key);
                self.tick_at(host::now() + GIVE_UP_SECS);
            }
        }
        self.sync_list_keys();
        if host::focused_view() == Some(m.view) {
            host::focus_view_itself(m.view);
        }
    }

    /// Declare plugin-wide interests: `Topic::ThreadItems` only for the threads
    /// whose conversation drawer or summary is currently on screen.
    pub(crate) fn declare(&self) {
        let mut wanted = vec![
            Interest::all(Topic::Threads),
            Interest::all(Topic::Views),
            Interest::all(Topic::Plugins),
            Interest::all(Topic::Keybindings),
        ];
        if !self.drawer_threads.is_empty() || !self.list_threads.is_empty() {
            let threads = self.drawer_threads.iter().chain(&self.list_threads).cloned();
            wanted.push(Interest::threads(Topic::ThreadItems, threads));
        }
        interests::subscribe(&wanted);
    }

    /// Start "Review in new thread" for `key`: if a single local project matches
    /// its repository, start the worktree thread immediately; otherwise show the
    /// project picker (inline in the list or as an overlay in the PR pane).
    pub(crate) fn start_review_in_thread(&mut self, view_id: u64, key: &Key, in_list: bool) {
        if !in_list
            && !self
                .prs
                .get(&key.to_string())
                .and_then(|s| s.pr.as_ref())
                .is_some_and(|pr| pr.state.is_open())
        {
            return;
        }
        self.probe_project_repos();
        let projects = host::projects();
        if let Some(matched) = threads::matching_project(&projects, &self.repo_probes, &key.slug())
        {
            let path = matched.path.clone();
            self.launch_review_thread(view_id, key, &path, in_list);
            return;
        }
        if in_list {
            if let Some(ask) = self.ask_mut(view_id) {
                ask.review_target = Some(key.clone());
                ask.picking = false;
                ask.error = None;
            }
        } else {
            let name = key.to_string();
            let ui = self.ui_mut(view_id, &name);
            ui.overlay = (!matches!(ui.overlay, Some(Overlay::ReviewThread)))
                .then_some(Overlay::ReviewThread);
            if let Some(st) = self.prs.get_mut(&name) {
                st.action_error = None;
            }
        }
        self.sync_list_keys();
        host::request_render();
    }

    fn launch_review_thread(&mut self, view_id: u64, key: &Key, project_path: &str, in_list: bool) {
        if project_path.is_empty()
            || host::refuse_hal_input("start a thread to review a pull request")
        {
            return;
        }
        let prompt = format!(
            "Check out pull request {} by running `gh pr checkout {} --repo {}`, then review the changes.",
            key.url(),
            key.number,
            key.slug(),
        );
        match threads::start_worktree_thread(project_path, key, Some("review"), &prompt) {
            Ok(thread_id) => {
                if in_list {
                    if let Some(ask) = self.ask_mut(view_id) {
                        ask.review_target = None;
                        ask.error = None;
                    }
                } else {
                    if let Some(ui) = self.panes.get_mut(view_id).and_then(|p| p.pr.as_mut())
                        && matches!(ui.overlay, Some(Overlay::ReviewThread))
                    {
                        ui.overlay = None;
                    }
                    if let Some(st) = self.prs.get_mut(&key.to_string()) {
                        st.action_error = None;
                    }
                }
                let entry = self.thread_links.entry(thread_id.clone()).or_default();
                entry.pinned_pr = Some(key.clone());
                self.rebuild_pr_thread_map();
                self.sync_list_keys();
                host::open(&Ref::thread(thread_id).as_string(), Placement::Auto);
                host::request_render();
            }
            Err(err) => {
                if in_list {
                    if let Some(ask) = self.ask_mut(view_id) {
                        ask.error = Some(err);
                    }
                } else if let Some(st) = self.prs.get_mut(&key.to_string()) {
                    st.action_error = Some(err);
                }
                host::request_render();
            }
        }
    }

    /// Ask `gh repo view` for open projects/threads whose repository isn't known yet.
    pub(crate) fn probe_project_repos(&mut self) {
        if self.waiting {
            return;
        }
        let folders =
            threads::unprobed_folders(&host::projects(), &host::threads(), &self.repo_probes);
        for folder in folders {
            if self.waiting {
                break;
            }
            self.probe_repo(&folder, ProbeRetry::Never);
        }
    }

    /// The newest live thread linked to pull request `key`, guaranteed to agree
    /// with `pr_to_thread` (prefers strong links over same-repo user mentions
    /// and skips dismissed links). Called on demand from actions, never during
    /// `render`.
    fn linked_thread_for(&mut self, key: &Key, _head_branch: &str) -> Option<ThreadSummary> {
        self.probe_project_repos();
        let since = host::now().saturating_sub(drawer::LIST_SCAN_RECENT_SECS);
        for t in host::threads().into_iter().filter(|t| t.updated_at >= since) {
            let links = self.thread_links.entry(t.id.clone()).or_default();
            let mut scan = links.transcript.scan(&t.id, usize::MAX);
            if scan == threads::Scan::Loading {
                // A click reads once: `thread-item` loads and keeps the whole
                // history, so the next scan sees every item rather than miss
                // the thread's links.
                if let Some(first) = host::thread_items(&t.id).first() {
                    host::thread_item(&t.id, first.id);
                }
                scan = links.transcript.scan(&t.id, usize::MAX);
            }
            links.scanned = scan == threads::Scan::Done;
        }
        self.rebuild_pr_thread_map();
        let pr_name = key.to_string();
        let (thread_id, _) = self.pr_to_thread.get(&pr_name)?;
        host::threads().into_iter().find(|t| &t.id == thread_id)
    }

    /// Candidate local projects for starting a thread on `slug`: matching
    /// repository checkouts if any are known, else every open project.
    pub(crate) fn candidate_projects(&self, slug: &str) -> Vec<(String, String)> {
        let projects = host::projects();
        let matched = threads::matching_projects(&projects, &self.repo_probes, slug);
        if !matched.is_empty() {
            return matched.into_iter().map(|p| (p.path.clone(), p.name.clone())).collect();
        }
        projects.into_iter().map(|p| (p.path, p.name)).collect()
    }
}

/// Whether review-submitted notifications are active for `pr` given the global
/// toggle and optional per-PR override.
fn watch_override_in(overrides: &[(String, bool)], name: &str) -> Option<bool> {
    overrides.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, on)| *on)
}

fn should_notify(global_on: bool, override_on: Option<bool>, pr: &Pr) -> bool {
    if !pr.state.is_open() {
        return false;
    }
    override_on.unwrap_or_else(|| global_on && pr.is_authored_by_viewer())
}

fn clip_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

fn notify_review(key: &Key, pr: &Pr, review: &gh::Event) {
    let gh::Event::Review { author, verdict, body, comments, .. } = review else { return };
    let who = if author.is_empty() { "Someone" } else { author.as_str() };
    let (verb, level) = match verdict {
        gh::Verdict::Approved => ("approved", NotificationLevel::Success),
        gh::Verdict::ChangesRequested => ("requested changes on", NotificationLevel::Warning),
        gh::Verdict::Dismissed => ("dismissed a review on", NotificationLevel::Info),
        gh::Verdict::Commented | gh::Verdict::Requested => ("reviewed", NotificationLevel::Info),
    };
    let title = format!("{who} {verb} #{}", key.number);
    let snippet = body.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| clip_chars(l, 120));
    let detail = match (snippet, comments.len()) {
        (Some(s), 0) => format!("{} — {s}", pr.title),
        (Some(s), n) => format!("{} — {s} ({n} inline)", pr.title),
        (None, 0) => pr.title.clone(),
        (None, 1) => format!("{} (1 inline comment)", pr.title),
        (None, n) => format!("{} ({n} inline comments)", pr.title),
    };
    let spec = NotificationSpec {
        key: format!("{ID}:review:{key}"),
        kind: "pr.review".into(),
        level,
        title: title.clone(),
        body: Some(detail),
        open: Some(Ref::new(ID, key.to_string()).as_string()),
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't notify “{title}”: {err}"));
    }
}

fn notify_error(title: &str, body: &str) {
    let spec = NotificationSpec {
        key: format!("{ID}:error"),
        kind: "error".into(),
        level: NotificationLevel::Error,
        title: title.into(),
        body: Some(body.into()),
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't notify “{title}”: {err}"));
    }
}

/// "3 min ago", for a time GitHub gave (0: unknown).
fn when(at: u64) -> String {
    if at == 0 { String::new() } else { ago(at, host::now()) }
}

/// Keys of `name` as the hint line shows them.
fn keys_of<'a>(keys: &'a [(&'static str, Vec<String>)], name: &str) -> &'a [String] {
    keys.iter().find(|(n, _)| *n == name).map_or(&[], |(_, k)| k.as_slice())
}

export_plugin!(Prs);
