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
//! run. Nothing is read or followed while it's hidden: the listener stops
//! when no pane shows it, the timer only asks for a render, and only a
//! drawn view reads. Changed files are read when the Code tab is first
//! shown, and again when the head commit moves; a file's patch when it's
//! picked.

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    process::{self, Output, Spawn},
    util::ago,
    *,
};

mod gh;
mod list;
mod view;

use list::{Ask, List};

use gh::{DiffLine, FileChange, Key, Pr};

const ID: &str = "hal.github-pr";
const PANE: &str = "pr";
/// The launcher's id (`hal.github-pr:new`): a new pane's picker and ⌘K
/// list it; a pane asked to show it shows the workspace's branch's pull
/// request, or asks which to show.
const LAUNCHER: &str = "new";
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
/// Pull requests kept in memory once no pane shows them, and on disk (`kv`).
const MEMORY_PRS: usize = 40;
const STORED_PRS: usize = 20;
/// `kv`: the newest stored pull requests' names, a line each.
const PR_INDEX: &str = "pr-index";
/// A read of the pull request that hasn't answered in this long is given up.
const GIVE_UP_SECS: u64 = 60;
/// Lines of one file's diff shown at most.
const MAX_DIFF_LINES: usize = 20_000;

/// Keys taken while a pull request view has the keyboard: (name, title,
/// defaults). The arrows are left to scroll the view.
const KEYS: [(&str, &str, &[&str]); 19] = [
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
    ("refresh", "Pull request: Refresh", &["r"]),
    ("next-tab", "Pull request: Next tab (in the list: Mine, Review requested, Open)", &["tab"]),
    ("prev-tab", "Pull request: Previous tab", &["shift-tab"]),
    ("web", "Pull request: Open it on GitHub", &["o"]),
    ("copy-checkout", "Pull request: Copy its `gh pr checkout` command", &["y"]),
    ("other", "Pull request: The list of pull requests (in the list: search)", &["/"]),
    // Claimed only while a list has the keyboard: elsewhere they scroll.
    ("list-down", "Pull requests: Next in the list", &["down"]),
    ("list-up", "Pull requests: Previous in the list", &["up"]),
    ("list-back", "Pull requests: Back to the pull request the list came from", &["escape"]),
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

/// One pull request, as shown.
#[derive(Default)]
struct PrState {
    /// What GitHub said last (kept while it's read again).
    pr: Option<Pr>,
    /// The last read failed.
    error: Option<String>,
    /// The read under way: its process, and when it started (Unix seconds).
    reading: Option<(String, u64)>,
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
    /// `gh event listen` following it while it's on screen.
    listener: Option<Listener>,
    /// `gh` couldn't listen for its events: it's read on a timer instead.
    no_events: bool,
    /// An event said it changed: read it once the burst settles.
    stale: bool,
    /// A pane shows it, on screen or behind a tab (the catalog lists it).
    in_panes: bool,
    /// It was drawn since it last left the screen (cleared then, so being
    /// shown again reads it again).
    on_screen: bool,
    /// When it was last drawn (Unix seconds): the oldest go first.
    last_shown: u64,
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
    checks_open: bool,
    /// The picked file, and whether its diff is shown (in a narrow pane,
    /// instead of the list).
    file: usize,
    showing_diff: bool,
}

/// Panes' own state kept at most (lists' and pull requests' each); past
/// it, those of panes not on screen go.
const MAX_PANES: usize = 64;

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

enum Job {
    Pr(String),
    /// The files of a pull request, for its files' generation.
    Files(String, u64),
    /// A file's patch: the pull request, its files' generation, the path.
    Patch(String, u64, String),
    /// Find a pull request's URL; show it in this view (by its id and what
    /// it shows), or open it where the layout likes. `true`: the branch's
    /// (the launcher looking), which may well have none.
    Resolve(Option<(u64, String)>, bool),
    /// A list's search.
    List(String),
    /// Which repository a checkout is.
    Repo,
}

#[derive(Default)]
struct Prs {
    /// By `owner/repo#n`.
    prs: HashMap<String, PrState>,
    jobs: HashMap<String, Job>,
    next: u64,
    /// A diff's rev → (pull request, path).
    revs: HashMap<u64, (String, String)>,
    /// Panes' lists (by slot, see [`PrUi`]): kept while the pane shows a
    /// pull request, so `/` comes back to the same tab and highlight.
    asks: HashMap<String, Ask>,
    /// Views showing a list now (the launcher, or `hal.github-pr:list`).
    list_views: HashSet<u64>,
    /// Each view's slot, the key of its pane's state.
    view_slots: HashMap<u64, String>,
    /// Panes' ways of showing a pull request (by slot).
    pr_ui: HashMap<String, PrUi>,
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
    /// Lists, by their search.
    lists: HashMap<String, List>,
    /// The repository lists search (`None`: all of GitHub), and those the
    /// picker offers.
    scope: Option<String>,
    scopes: Vec<String>,
    /// Checkouts whose repository `gh` was asked for (it goes in `scopes`).
    repo_folders: HashSet<String>,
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
            .description("A GitHub pull request in a pane: its summary, timeline, checks and changed files")
            .panel(PANE, TITLE)
            .viewer(ID, PANE)
            .link(LINKS, ID)
            .command("open", TITLE, Some("alt-cmd-p"))
            .command_keywords("open", &KEYWORDS)
            .capability("process")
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
        self.load_scope();
        // Each pane's tabs and repository, kept over a reload.
        let panes = previous.as_deref().and_then(json::Value::parse);
        let panes = panes.as_ref().and_then(|p| p.get("panes")).and_then(json::Value::as_object);
        for (slot, pane) in panes.into_iter().flatten() {
            let text = |k: &str| pane.get(k).and_then(json::Value::as_str).map(str::to_owned);
            if let Some(name) = text("pr") {
                let tab = text("tab").as_deref().and_then(Tab::parse).unwrap_or_default();
                self.pr_ui.insert(slot.clone(), PrUi { name, tab, ..PrUi::default() });
            }
            let tab = text("list").as_deref().and_then(list::ListTab::parse);
            if let Some(tab) = tab {
                let scope = text("scope").filter(|s| gh::is_repo(s));
                self.asks.insert(slot.clone(), Ask { tab, scope, ..Ask::default() });
            }
        }
        // Runs from before a reload: their answers would come to nobody.
        for info in process::list() {
            process::kill(&info.id);
            process::forget(&info.id);
        }
        interests::subscribe(&[
            // The workspace's folder (`workspace::here`), and pull requests
            // closed (`ViewsChanged`).
            Interest::all(Topic::Threads),
            Interest::all(Topic::Views),
            // The user letting us run `gh` (`PluginsChanged`, while `waiting`).
            Interest::all(Topic::Plugins),
            Interest::all(Topic::Keybindings),
        ]);
        // What the panes show, behind tabs too: the catalog names them.
        self.forget_closed();
    }

    fn save_state(&self) -> Option<String> {
        use json::Value;
        let mut panes: std::collections::BTreeMap<String, Value> = Default::default();
        for (slot, ui) in &self.pr_ui {
            let mut pane = std::collections::BTreeMap::new();
            pane.insert("pr".to_owned(), Value::String(ui.name.clone()));
            pane.insert("tab".to_owned(), Value::String(ui.tab.name().to_owned()));
            panes.insert(slot.clone(), Value::Object(pane));
        }
        for (slot, ask) in &self.asks {
            let pane =
                panes.entry(slot.clone()).or_insert_with(|| Value::Object(Default::default()));
            let Value::Object(pane) = pane else { continue };
            pane.insert("list".to_owned(), Value::String(ask.tab.name().to_owned()));
            if let Some(scope) = &ask.scope {
                pane.insert("scope".to_owned(), Value::String(scope.clone()));
            }
        }
        let mut state = std::collections::BTreeMap::new();
        state.insert("panes".to_owned(), Value::Object(panes));
        Some(Value::Object(state).to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        let Some(shows) = Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned)) else {
            return view::message("Nothing to show.", None);
        };
        self.learn_slot(view.id);
        if shows == LAUNCHER || shows == LIST {
            self.list_views.insert(view.id);
            let slot = self.slot(view.id);
            let default_scope = self.scope.clone();
            let ask = self
                .asks
                .entry(slot)
                .or_insert_with(|| Ask { scope: default_scope, ..Ask::default() });
            if ask.folder.is_none() {
                ask.folder = workspace::here().or_active_thread().folder();
            }
            // Just swapped in for a pull request by `/`: the keyboard (after
            // this frame: the pane it replaced is still going away in it,
            // and a focus asked for now is lost with it).
            if std::mem::take(&mut ask.focus_pending) {
                focus_soon(view.id);
            }
            if shows == LAUNCHER && !ask.launched {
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
            let link = Ref::new(ID, shows.clone()).as_string();
            let named = Ref::new(ID, name.clone()).as_string();
            host::call_plugin("hal.layouts", "show-instead", &[link, named]);
        }
        if self.focus_next.as_ref() == Some(&name) {
            self.focus_next = None;
            // After this frame, as for the list: the pane this one replaced
            // may still be going away in it.
            focus_soon(view.id);
        }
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
                    && st.fetched > 0
                    && now >= st.fetched + REVALIDATE_SECS;
                (revalidate, !std::mem::replace(&mut st.in_panes, true))
            }
            None => (false, false),
        };
        if newly_in_panes {
            self.publish();
        }
        if revalidate {
            self.fetch(&key);
        }
        self.refresh_if_due(&key);
        let code = self.ui_mut(view.id, &name).tab == Tab::Code;
        if code && self.prs.get(&name).is_some_and(|st| st.files.is_none() && st.pr.is_some()) {
            self.fetch_files(&key);
        }
        if code && let Some(path) = self.picked_path(view.id, &name) {
            self.fetch_patch(&key, &path);
        }
        let Some(st) = self.prs.get(&name) else { return div() };
        let Some(ui) = self.pr_ui.get(&self.slot(view.id)) else { return div() };
        view::pr(view, &key, st, ui, self.keys.as_deref().unwrap_or_default())
    }

    fn render_item(&mut self, view: &ViewInfo, list: &str, key: &str) -> El {
        if let Some(name) = list.strip_prefix("timeline:") {
            let Some(pr) = self.prs.get(name).and_then(|st| st.pr.as_ref()) else {
                return div();
            };
            let row = key.rsplit('#').next().unwrap_or_default();
            if row == view::OLDER {
                return view::older(pr);
            }
            let ix: usize = row.parse().unwrap_or(usize::MAX);
            return pr.timeline.get(ix).map_or_else(div, |e| view::event(pr, e));
        }
        if let Some(name) = list.strip_prefix("files:") {
            let Some(st) = self.prs.get(name) else { return div() };
            let Some(Loaded::Ready(files)) = &st.files else { return div() };
            let picked = self.pr_ui.get(&self.slot(view.id)).map_or(0, |ui| ui.file);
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
        if let Some(view) = view {
            self.learn_slot(view.id);
            let shows =
                Ref::of(view).and_then(|r| r.id_of(ID).and_then(Key::parse)).map(|k| k.to_string());
            self.view = Some((view.id, shows));
        }
        match event {
            UiEvent::Timer(token) => {
                if self.ticking.as_ref().is_some_and(|(t, _)| *t == token) {
                    self.ticking = None;
                    host::request_render();
                } else if self.settling.as_ref() == Some(&token) {
                    self.settling = None;
                    self.read_stale();
                } else if let Some(view) =
                    token.strip_prefix(FOCUS_TIMER).and_then(|v| v.parse().ok())
                {
                    host::focus_view_itself(view);
                }
            }
            UiEvent::Command(command) if command == "open" => {
                // A launcher already on screen looks again.
                let launcher = Ref::new(ID, LAUNCHER).as_string();
                for v in host::views().into_iter().filter(|v| v.reference == launcher) {
                    if let Some(ask) = self.asks.get_mut(&v.slot) {
                        ask.launched = false;
                    }
                }
                host::open(&launcher, Placement::Auto);
            }
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&key),
            UiEvent::InputKey((input, key)) => {
                let Some(view) = view else { return };
                if input.id == list::input_id(view.id) {
                    self.list_input_key(view, &key, &input.text);
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessOutput((id, _)) => self.heard(&id),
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
                self.repo_folders.clear();
                for ask in self.asks.values_mut() {
                    ask.launched = false;
                    ask.looking = false;
                    ask.resolving = false;
                }
                host::request_render();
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
                let which = args.first().map(|a| a.trim()).filter(|a| !a.is_empty());
                if which.is_some_and(|w| w.starts_with('-')) {
                    return Err(NOT_A_PR.into());
                }
                if let Some(key) = which.and_then(Key::parse) {
                    self.open(&key, false);
                    return Ok(format!("Showing {key}."));
                }
                self.spawn(gh::resolve_args(which), &caller.cwd, Job::Resolve(None, false))?;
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
            _ => Err(format!("Pull requests have no method \"{method}\"; there's open [which].")),
        }
    }
}

/// The timer that gives a view just shown the keyboard: this, then its id.
const FOCUS_TIMER: &str = "focus:";

/// Give view `view` the keyboard just after this frame (see [`FOCUS_TIMER`]).
fn focus_soon(view: u64) {
    host::set_timer(0, &format!("{FOCUS_TIMER}{view}"));
}

/// What view `view` shows now.
fn reference_of(view: u64) -> String {
    host::views().into_iter().find(|v| v.id == view).map(|v| v.reference).unwrap_or_default()
}

/// A pull request as stored the last time GitHub's answer changed
/// (`kv`, `pr:<name>`: when, a line break, the answer), or nothing.
fn stored_pr(name: &str) -> PrState {
    let mut st = PrState::default();
    let stored = host::kv_get(&format!("pr:{name}"));
    if let Some((fetched, out)) = stored.as_deref().and_then(|s| s.split_once('\n'))
        && let Ok(pr) = gh::parse_pr(out)
    {
        st.pr = Some(pr);
        st.fetched = fetched.parse().unwrap_or(0);
        st.timeline_rev = 1;
    }
    st
}

/// Store GitHub's answer `out` for `name` under `<prefix><name>` in `kv`
/// (when, a line break, the answer), and put it first in the index kept
/// under `index`, which holds `cap` of them: the ones that fall off go.
/// With no `out` (the answer didn't change), only the index moves, and
/// only if it isn't first already: `kv` copies the plugin's whole storage
/// on every change.
pub(crate) fn remember(prefix: &str, index: &str, cap: usize, name: &str, out: Option<&str>) {
    let old = host::kv_get(index);
    if out.is_none() && old.as_deref().and_then(|i| i.lines().next()) == Some(name) {
        return;
    }
    if let Some(out) = out {
        host::kv_set(&format!("{prefix}{name}"), Some(&format!("{}\n{out}", host::now())));
    }
    let (names, gone) = bump(old.as_deref(), name, cap);
    for gone in gone {
        host::kv_set(&format!("{prefix}{gone}"), None);
    }
    host::kv_set(index, Some(&names));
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
                Err(gh::failure(&err))
            }
        }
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
        if let Some((id, started)) = st.reading.clone() {
            if now < started + GIVE_UP_SECS {
                self.tick_at(started + GIVE_UP_SECS);
                return;
            }
            process::kill(&id);
            process::forget(&id);
            self.jobs.remove(&id);
            st.reading = None;
            st.asked = false;
            st.fetched = now;
            st.error = Some("GitHub didn't answer within a minute.".into());
        }
        if self.waiting {
            return;
        }
        if !st.no_events && st.pr.as_ref().is_none_or(|pr| pr.state.is_open()) {
            // GitHub says when it changes: no timer.
            if st.listener.is_none() {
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
                if line.starts_with(gh::EVENT_LINE) {
                    st.stale = true;
                } else if line.starts_with(gh::LISTENING) {
                    // Events from before aren't sent. On the first attach, a
                    // read that ended after the listener started covers them;
                    // on a reconnect, some may have been lost.
                    let covered = !listener.attached && st.fetched >= listener.started;
                    listener.attached = true;
                    st.stale |= !covered && st.reading.is_none();
                }
            }
            any |= st.stale;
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
    /// being read already are read again when that ends).
    fn read_stale(&mut self) {
        let shown = shown_names(host::views().iter().map(|v| v.reference.as_str()));
        let due: Vec<String> = self
            .prs
            .iter()
            .filter(|(name, st)| st.stale && st.reading.is_none() && shown.contains(*name))
            .map(|(name, _)| name.clone())
            .collect();
        if due.is_empty() {
            return;
        }
        for name in due {
            let Some(key) = Key::parse(&name) else { continue };
            if let Some(st) = self.prs.get_mut(&name) {
                st.stale = false;
            }
            self.fetch(&key);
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
            }
            host::request_render();
        }
    }

    /// A pane got the keyboard: read its pull request if it's a while since
    /// (comments send no event).
    fn focused(&mut self, view: u64) {
        if self.list_views.contains(&view) {
            self.list_focused(view);
            return;
        }
        let Some(shown) = host::views().into_iter().find(|v| v.id == view) else { return };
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
        let name = key.to_string();
        let result = self.spawn(gh::pr_args(key), "", Job::Pr(name.clone()));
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
        let file = self.pr_ui.get(&self.slot(view)).filter(|ui| ui.name == name)?.file;
        files.get(file).map(|f| f.path.clone())
    }

    /// One of our processes exited: read what it said.
    fn finished(&mut self, id: &str, code: Option<i32>) {
        let Some(job) = self.jobs.remove(id) else { return };
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        let cut = output.missed > 0;
        let ok = code == Some(0) && !cut;
        let fail = |out: &str| {
            if cut { "gh said more than the app can read.".to_owned() } else { gh::failure(out) }
        };
        match job {
            Job::Pr(name) => {
                let Some(st) = self.prs.get_mut(&name) else { return };
                if st.reading.as_ref().is_none_or(|(reading, _)| reading != id) {
                    return;
                }
                st.reading = None;
                st.fetched = host::now();
                // A refresh that changed nothing draws nothing (but the
                // header's spinner, if the user asked for it).
                let mut changed = std::mem::take(&mut st.asked);
                let reread = st.stale;
                match gh::parse_pr(&out) {
                    Ok(pr) => {
                        // Merged or closed: nothing more to follow (a
                        // reopen shows when it's next drawn and read).
                        if !pr.state.is_open()
                            && let Some(listener) = st.listener.take()
                        {
                            process::kill(&listener.id);
                            process::forget(&listener.id);
                        }
                        if st.pr.as_ref().is_some_and(|old| old.head_oid != pr.head_oid) {
                            // New commits: the files and patches read are out of date.
                            st.forget_files();
                            for ui in self.pr_ui.values_mut().filter(|ui| ui.name == name) {
                                ui.showing_diff = false;
                            }
                        }
                        if st.pr.as_ref() != Some(&pr) || st.error.is_some() {
                            st.timeline_rev += 1;
                            st.pr = Some(pr);
                            st.error = None;
                            changed = true;
                            remember("pr:", PR_INDEX, STORED_PRS, &name, Some(&out));
                        } else {
                            // The same answer: only say it was wanted lately.
                            remember("pr:", PR_INDEX, STORED_PRS, &name, None);
                        }
                    }
                    Err(err) => {
                        st.error = Some(if cut { fail(&out) } else { err });
                        changed = true;
                    }
                }
                self.publish();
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
                            for ui in self.pr_ui.values_mut().filter(|ui| ui.name == name) {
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
            Job::Repo => self.repo_found(&out, ok),
            Job::Resolve(target, branch) => {
                let key = out.lines().rev().find_map(Key::parse).filter(|_| ok);
                match (key, target) {
                    // The branch's, after the user picked or typed another
                    // meanwhile (or left the list): theirs wins.
                    (Some(_), Some((view, _)))
                        if branch
                            && !(self.list_views.contains(&view)
                                && self.ask(view).is_some_and(|a| a.looking && !a.resolving)) => {}
                    (Some(key), Some((view, shown))) => {
                        self.leave_list(view);
                        // The keyboard only if it's still in that pane: the
                        // user may have gone on while gh looked.
                        let keep = host::focused_view() == Some(view);
                        self.show_instead(&shown, &key, keep);
                    }
                    // Claude asked (`call`): don't take the user's keyboard.
                    (Some(key), None) => self.open(&key, false),
                    // The branch has none: the list is what's wanted.
                    (None, Some((view, _))) if branch => {
                        if let Some(ask) = self.ask_mut(view) {
                            ask.looking = false;
                            ask.note = Some(fail(&out));
                        }
                    }
                    (None, Some((view, _))) => {
                        if let Some(ask) = self.ask_mut(view) {
                            ask.resolving = false;
                            ask.error = Some(fail(&out));
                            host::focus_input(&list::input_id(view));
                        }
                    }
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

    /// Show a pull request where the layout likes, with the keyboard.
    /// Show a pull request where the layout likes; `focus`: with the keyboard.
    fn open(&mut self, key: &Key, focus: bool) {
        if focus {
            self.focus_next = Some(key.to_string());
        }
        host::open(&Ref::new(ID, key.to_string()).as_string(), Placement::Auto);
        host::request_render();
    }

    /// Show a pull request in the pane that shows `shown` now.
    fn show_instead(&mut self, shown: &str, key: &Key, focus: bool) {
        if focus {
            self.focus_next = Some(key.to_string());
        }
        let new = Ref::new(ID, key.to_string()).as_string();
        host::call_plugin("hal.layouts", "show-instead", &[shown.to_owned(), new]);
        host::request_render();
    }

    /// A launcher view: look for the pull request of the branch checked out
    /// in the workspace you're in, else ask.
    fn launch(&mut self, view: &ViewInfo) {
        let folder = workspace::here().or_active_thread().folder();
        let mut result = None;
        if let Some(dir) = &folder {
            let shown = Ref::of(view).map(|r| r.as_string()).unwrap_or_default();
            let job = Job::Resolve(Some((view.id, shown)), true);
            result = Some(self.spawn(gh::resolve_args(None), dir, job));
        }
        if let Some(ask) = self.ask_mut(view.id) {
            ask.launched = true;
            ask.folder = folder;
            ask.note = None;
            match result {
                Some(Ok(_)) => ask.looking = true,
                Some(Err(err)) => ask.error = Some(err),
                None => {}
            }
        }
        // The pane, not the box: the list's keys work at once; `/` searches.
        focus_soon(view.id);
    }

    /// The user typed which pull request to show in `view`.
    fn ask_for(&mut self, view: &ViewInfo, which: &str) {
        if which.is_empty() {
            return;
        }
        // `gh` would read it as a flag.
        if which.starts_with('-') {
            if let Some(ask) = self.ask_mut(view.id) {
                ask.error = Some(NOT_A_PR.into());
            }
            return;
        }
        if let Some(ask) = self.ask_mut(view.id) {
            ask.looking = false;
        }
        let shown = Ref::of(view).map(|r| r.as_string()).unwrap_or_default();
        if let Some(key) = Key::parse(which) {
            self.leave_list(view.id);
            self.show_instead(&shown, &key, true);
            return;
        }
        let Some(ask) = self.ask(view.id) else { return };
        let Some(folder) = ask.folder.clone() else {
            if let Some(ask) = self.ask_mut(view.id) {
                ask.error = Some(
                    "There's no checkout here to look a number or branch up in: \
                     give a URL or owner/repo#123."
                        .into(),
                );
            }
            return;
        };
        let result = self.spawn(
            gh::resolve_args(Some(which)),
            &folder,
            Job::Resolve(Some((view.id, shown)), false),
        );
        if let Some(ask) = self.ask_mut(view.id) {
            match result {
                Ok(_) => {
                    ask.resolving = true;
                    ask.error = None;
                }
                Err(err) => ask.error = Some(err),
            }
        }
    }

    /// Esc in the list: back to the pull request `/` left there, if any.
    pub(crate) fn list_back(&mut self, view: u64) {
        let is_list = Ref::parse(&reference_of(view)).is_some_and(|r| r.id_of(ID) == Some(LIST));
        let back = self.ask(view).and_then(|a| a.back.as_deref()).and_then(Key::parse);
        let (true, Some(key)) = (is_list, back) else { return };
        self.leave_list(view);
        self.show_instead(&Ref::new(ID, LIST).as_string(), &key, true);
    }

    /// The slot of view `view`'s pane: the key of its own state.
    pub(crate) fn slot(&self, view: u64) -> String {
        self.view_slots.get(&view).cloned().unwrap_or_else(|| format!("view-{view}"))
    }

    /// Find view `view`'s pane slot, the key of the pane's own state. A
    /// view isn't in `host::views()` yet when it's first drawn: until it is,
    /// its state goes under `view-<id>`, and moves to the slot once known.
    fn learn_slot(&mut self, view: u64) {
        if self.view_slots.contains_key(&view) {
            return;
        }
        let Some(slot) = host::views().into_iter().find(|v| v.id == view).map(|v| v.slot) else {
            return;
        };
        let interim = format!("view-{view}");
        if let Some(ask) = self.asks.remove(&interim) {
            self.asks.entry(slot.clone()).or_insert(ask);
        }
        if let Some(ui) = self.pr_ui.remove(&interim) {
            self.pr_ui.entry(slot.clone()).or_insert(ui);
        }
        self.view_slots.insert(view, slot);
    }

    /// The list state of view `view`'s pane.
    pub(crate) fn ask(&self, view: u64) -> Option<&Ask> {
        self.asks.get(&self.slot(view))
    }

    pub(crate) fn ask_mut(&mut self, view: u64) -> Option<&mut Ask> {
        let slot = self.slot(view);
        self.asks.get_mut(&slot)
    }

    /// View `view` goes from its list to a pull request: lookups under way
    /// for it no longer count. The pane's list (tab, highlight) stays.
    pub(crate) fn leave_list(&mut self, view: u64) {
        self.list_views.remove(&view);
        if let Some(ask) = self.ask_mut(view) {
            ask.looking = false;
            ask.resolving = false;
        }
    }

    /// How view `view`'s pane shows pull request `name` (afresh for another).
    fn ui_mut(&mut self, view: u64, name: &str) -> &mut PrUi {
        let ui = self.pr_ui.entry(self.slot(view)).or_default();
        if ui.name != name {
            *ui = PrUi { name: name.to_owned(), ..PrUi::default() };
        }
        ui
    }

    /// Stop following pull requests no pane shows any more, and stop
    /// listening for the events of those not on screen (behind a tab, say):
    /// drawing one again starts it again.
    fn forget_closed(&mut self) {
        let views = host::views();
        for v in views.iter().filter(|v| v.plugin == ID) {
            self.learn_slot(v.id);
        }
        self.list_views.retain(|id| views.iter().any(|v| v.id == *id));
        self.view_slots.retain(|id, _| views.iter().any(|v| v.id == *id));
        self.redirected.retain(|id| views.iter().any(|v| v.id == *id));
        // Panes' own state outlives their views (off-screen workspaces keep
        // their panes); past MAX_PANES, those not on screen go.
        let on_screen: HashSet<&str> = views.iter().map(|v| v.slot.as_str()).collect();
        if self.asks.len() > MAX_PANES {
            self.asks.retain(|slot, _| on_screen.contains(slot.as_str()));
        }
        if self.pr_ui.len() > MAX_PANES {
            self.pr_ui.retain(|slot, _| on_screen.contains(slot.as_str()));
        }
        let shown = shown_names(views.iter().map(|v| v.reference.as_str()));
        let offscreen = host::offscreen();
        let behind = shown_names(offscreen.iter().map(String::as_str));
        // Panes behind tabs aren't drawn, but the catalog names them (their
        // tabs' titles): their pull requests' stored copies.
        for name in shown.iter().chain(&behind) {
            if !self.prs.contains_key(name) {
                self.prs.insert(name.clone(), stored_pr(name));
            }
        }
        let mut panes_changed = self.published.is_none();
        for (name, st) in &mut self.prs {
            if !shown.contains(name) {
                st.on_screen = false;
                // An event for it then waits for it to be shown again (and
                // read then anyway).
                st.stale = false;
                if let Some(listener) = st.listener.take() {
                    process::kill(&listener.id);
                    process::forget(&listener.id);
                }
            }
            let in_panes = shown.contains(name) || behind.contains(name);
            if !in_panes && st.in_panes {
                // Closed: keep what shows it at once, not its diffs.
                st.forget_files();
            }
            panes_changed |= in_panes != std::mem::replace(&mut st.in_panes, in_panes);
        }
        // Closed ones stay, for showing at once when opened again: the
        // MEMORY_PRS shown most lately.
        if self.prs.len() > MEMORY_PRS {
            let mut ages: Vec<(u64, String)> = self
                .prs
                .iter()
                .filter(|(_, st)| !st.in_panes)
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
                let number = name.rsplit_once('#').map_or(name.as_str(), |(_, n)| n);
                CatalogEntry {
                    reference: Ref::new(ID, name.clone()).as_string(),
                    title: if title.is_empty() {
                        name.clone()
                    } else {
                        format!("#{number} {title}")
                    },
                    icon: Some("git-branch".into()),
                    detail: Some(name.clone()),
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
    /// scroll a pull request. The host keeps one claim for all our views.
    fn sync_list_keys(&mut self) {
        let Some(keys) = &self.keys else { return };
        let focused = host::focused_view().filter(|v| self.list_views.contains(v));
        let back = focused.is_some_and(|v| {
            let list = Ref::parse(&reference_of(v)).is_some_and(|r| r.id_of(ID) == Some(LIST));
            list && self.ask(v).is_some_and(|a| a.back.is_some())
        });
        let now = (focused.is_some(), back);
        if self.list_keys == Some(now) {
            return;
        }
        let (list, back) = now;
        // Esc only where it goes back somewhere; elsewhere it's the app's.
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
        if verb == "open-url" {
            host::open_url(arg);
            return;
        }
        if verb == "other" {
            let Some((view_id, name)) = self.view.clone() else { return };
            if self.list_views.contains(&view_id) {
                // In the list already: search.
                host::focus_input(&list::input_id(view_id));
                return;
            }
            // From a pull request: the pane's list in its place, Esc comes
            // back, and the list takes the keyboard.
            let Some(name) = name else { return };
            let default_scope = self.scope.clone();
            let ask = self
                .asks
                .entry(self.slot(view_id))
                .or_insert_with(|| Ask { scope: default_scope, ..Ask::default() });
            ask.back = Some(name);
            ask.focus_pending = true;
            let list = Ref::new(ID, LIST).as_string();
            host::call_plugin("hal.layouts", "show-instead", &[reference_of(view_id), list]);
            return;
        }
        if verb == "list-back" {
            if let Some((view_id, _)) = self.view {
                self.list_back(view_id);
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
                if ui.tab != Tab::Code || files == 0 {
                    return;
                }
                let step: isize = arg.parse().unwrap_or(1);
                ui.file = ui.file.saturating_add_signed(step).min(files - 1);
                host::scroll_to_child(&view::files_list(&name), ui.file as u32);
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
