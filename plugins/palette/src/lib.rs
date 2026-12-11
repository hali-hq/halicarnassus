//! The ⌘K command palette: every plugin's commands, threads, and layouts in
//! one fuzzy list, with tabs that narrow it to one kind of thing
//! (`hal_sdk::scopes`; Tab and Shift+Tab). Files are searched in their tab
//! (Open file… opens it there); All lists only those you were in lately.
//! Plugins contribute entries just by declaring commands.
//!
//! Where you are comes first, then the threads being worked on (running,
//! waiting for you, or started lately), then what you used last: the
//! threads, open files, terminals and panels you've been in and the commands
//! and layouts you ran from here. "Last" is the host's list (`host::recent`),
//! which the tiling layout's pane picker uses too, so both agree.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    remote::{
        self, Computers,
        devices::{self, ComputerOffer, Device, NewThread},
    },
    scopes::{self, Tab},
    workspace, *,
};

const INPUT: &str = "palette";
/// The box of rows (it scrolls).
const ROWS: &str = "palette-rows";
/// Rows shown at most.
const MAX_ROWS: usize = 60;
/// How tall the palette grows with its rows, unless the user made its
/// window taller.
const MAX_H: f32 = 480.;
/// Candidates requested from `host::search_files` while searching in the
/// Files tab.
const FILE_SEARCH_LIMIT: u32 = 120;

const OPEN_COMMAND: &str = "hal.palette/open";
const OPEN_FILE_COMMAND: &str = "hal.palette/open-file";

/// Why an entry leads the list with nothing typed, in the order listed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Recent {
    /// Where you are.
    Here,
    /// A thread being worked on (`util::live_threads`), by its place there.
    Live(usize),
    /// Where you went, by its `util::recency`.
    Visited(usize),
}

/// Where the palette kept its own recent list before the host had one
/// (`host::kv_*`): moved to the host's once, then cleared.
const OLD_RECENT_KEY: &str = "recent";

/// The sidebar's New thread, which ⌘Enter turns into a new thread in a
/// pane you place.
const NEW_THREAD_COMMAND: &str = "hal.sidebar/new-thread";

/// The launcher for a new thread: the tiling layout's ghost carries it and
/// starts the thread in the pane it places.
const NEW_THREAD: &str = "thread:new";

/// Cached host entries while the palette modal is open, so arrow-key navigation
/// and typing reuse the loaded entries without re-fetching from the host.
struct EntryCache {
    all: Vec<Entry>,
    live: Vec<String>,
    tabs: Vec<Tab>,
    recent: Vec<String>,
}

#[derive(Default)]
struct Palette {
    query: String,
    selected: usize,
    /// Whether the palette modal is currently open.
    open: bool,
    /// Whether `sync_interests` has subscribed, and whether `Topic::Files` was
    /// included (`None` before the first `sync_interests`).
    subscribed_files: Option<bool>,
    /// The tab shown (`scopes::ALL` and so on).
    scope: String,
    /// The tabs drawn last, which Tab and Shift+Tab step through.
    tabs: Vec<Tab>,
    /// How this tab was typed to (`f:`), for Backspace to go back.
    typed: scopes::TypedTab,
    /// Where you were when the palette opened (what had focus, else the
    /// workspace's thread): listed first, with its status.
    current: Option<String>,
    /// The project the workspace on screen is tagged with when it's a
    /// paired computer's (snapshotted in `open_on`, checked again on every
    /// render and before a row runs): ⌘K then lists what the pane picker
    /// lists there, that computer's panels in place of this device's, marks
    /// what's on this device, and its Files tab opens that computer's
    /// Files.
    tag: Option<String>,
    /// The workspace's project as `open_on` saw it (any computer's): when
    /// the workspace on screen changes behind the modal, the rows are
    /// listed again before one runs.
    workspace_project: Option<String>,
    /// The device the workspace is about (snapshotted with `tag`): a paired
    /// computer's, else This Mac. The device chips open on it.
    home: Device,
    /// The device chip picked since ⌘K opened, if one was: else `home`.
    device: Option<Device>,
    /// The current workspace's local folder snapshotted in `open_with`, which
    /// the Files tab searches, so `render` doesn't re-query workspace
    /// context or need `Topic::Views`.
    cwd: Option<String>,
    /// What each row drawn last does, and whether it's in "Recent": keys
    /// and clicks act on what's on screen without building the list again.
    shown: Vec<Target>,
    shown_recent: Vec<bool>,
    /// Cached rendered row looks for `shown`, reused across selection-only
    /// re-renders (Up/Down arrow keys).
    shown_looks: Option<Vec<(Look, bool)>>,
    /// Cached host entries while open, invalidated on host events and cleared
    /// on close.
    entry_cache: Option<EntryCache>,
    /// Cached paired computers while open, shared between `every_entry` and
    /// `render` (invalidated on `SERVERS_CHANNEL` and cleared on close).
    computers: Option<Computers>,
    /// The query, scope, device, or backing cache changed since `shown` was filled.
    stale: bool,
    /// Set by the palette's own UI navigation/typing handlers so the next
    /// `render()` reuses `entry_cache`; renders from topic-only host bumps
    /// arrive with this false and rebuild fresh.
    reuse_entries: bool,
}

#[derive(Clone)]
enum Target {
    Command(String),
    /// Open file…: shows the Files tab instead of closing ⌘K.
    Files,
    Thread(String),
    /// Something from the catalog: a panel, a terminal, a file…
    Open(String),
    /// A launcher (`<kind>:new`, "New terminal"): what a new pane can start.
    /// With its plugin's command of the same title, Enter runs that command
    /// (its keys show) and ⌘Enter places the launcher in a pane.
    Launch {
        command: Option<String>,
        reference: String,
    },
    Layout(String),
    /// A Settings section or subsection (`<plugin>/<panel>`).
    Settings(String),
    /// Start a new thread in a remote project (qualified project id).
    /// Never recorded in `host::visit` so remote folder paths stay off disk.
    NewRemoteThread(String),
}

impl Target {
    /// Identifies an entry in the host's recent list (`host::visit`).
    /// Threads and catalog entries use their reference, so places visited
    /// outside the palette match too.
    fn key(&self) -> String {
        match self {
            Target::Command(id) | Target::Launch { command: Some(id), .. } => {
                format!("command:{id}")
            }
            Target::Files => format!("command:{OPEN_FILE_COMMAND}"),
            Target::Thread(id) => Ref::thread(id).as_string(),
            Target::Open(reference) | Target::Launch { command: None, reference } => {
                reference.clone()
            }
            Target::Layout(id) => format!("layout:{id}"),
            Target::Settings(panel) => format!("settings:{panel}"),
            Target::NewRemoteThread(project) => format!("new-remote:{project}"),
        }
    }

    /// What ⌘Enter places in a new pane, if it opens in one: a thread or
    /// catalog entry, or for New thread, a new thread (the `thread:new`
    /// launcher, which the tiling layout's ghost starts once placed).
    fn pane_reference(&self) -> Option<String> {
        match self {
            Target::Thread(_) | Target::Open(_) => Some(self.key()),
            Target::Launch { reference, .. } => Some(reference.clone()),
            Target::Command(id) if id == NEW_THREAD_COMMAND => Some(NEW_THREAD.to_owned()),
            Target::Command(_)
            | Target::Files
            | Target::Layout(_)
            | Target::Settings(_)
            | Target::NewRemoteThread(_) => None,
        }
    }

    /// Whether it opens in a pane (so ⌘Enter can choose which).
    fn opens_in_pane(&self) -> bool {
        match self {
            Target::Thread(_) | Target::Open(_) | Target::Launch { .. } => true,
            Target::Command(id) => id == NEW_THREAD_COMMAND,
            Target::Files
            | Target::Layout(_)
            | Target::Settings(_)
            | Target::NewRemoteThread(_) => false,
        }
    }

    /// The tab it's in besides All. A catalog entry's goes by the plugin
    /// that listed it too, which [`Entry::listed_by`] sets.
    fn scope(&self) -> &str {
        match self {
            Target::Command(id) if id == NEW_THREAD_COMMAND => scopes::THREADS,
            Target::Command(_) | Target::Files | Target::Layout(_) => scopes::COMMANDS,
            Target::Thread(_) | Target::NewRemoteThread(_) => scopes::THREADS,
            Target::Open(reference) | Target::Launch { reference, .. } => {
                scopes::scope_of(reference, "")
            }
            Target::Settings(_) => scopes::SETTINGS,
        }
    }

    /// Whether this entry targets a `file:` reference.
    fn is_file(&self) -> bool {
        matches!(self, Target::Open(reference) if reference.starts_with("file:"))
    }

    /// Whether `key` is this entry's [`Target::key`], without building it.
    fn is(&self, key: &str) -> bool {
        match self {
            Target::Command(id) => key.strip_prefix("command:") == Some(id.as_str()),
            Target::Files => key.strip_prefix("command:") == Some(OPEN_FILE_COMMAND),
            Target::Thread(id) => key.strip_prefix("thread:") == Some(id.as_str()),
            Target::Open(reference) | Target::Launch { command: None, reference } => {
                key == reference
            }
            Target::Launch { command: Some(id), .. } => {
                key.strip_prefix("command:") == Some(id.as_str())
            }
            Target::Layout(id) => key.strip_prefix("layout:") == Some(id.as_str()),
            Target::Settings(panel) => key.strip_prefix("settings:") == Some(panel.as_str()),
            Target::NewRemoteThread(project) => {
                key.strip_prefix("new-remote:") == Some(project.as_str())
            }
        }
    }
}

/// Which computer a row's mark says it's on, in a workspace tagged with a
/// paired computer's project (none for that computer's own rows).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Mark {
    ThisDevice,
    /// Another paired computer's (its server's id).
    Computer(String),
}

/// What a row shows.
#[derive(Clone)]
struct Look {
    title: String,
    mark: Option<Mark>,
    detail: String,
    keys: Option<String>,
    icon: Cow<'static, str>,
    status: Option<EntryStatus>,
    /// A command that's on now (`host::set_command_state`): ticked.
    on: bool,
    /// Shows another tab instead of closing ⌘K.
    submenu: bool,
}

#[derive(Clone)]
struct Entry {
    look: Look,
    target: Target,
    /// The tab it's in besides All (`hal_sdk::scopes`).
    scope: String,
    recent: bool,
    /// More words it's found by (its `keywords`), not shown.
    keywords: String,
    /// Settings item keywords matched only as whole words or word prefixes
    /// (never as fuzzy subsequences across unrelated words).
    exact_keywords: Vec<String>,
}

impl Entry {
    fn new(
        target: Target,
        title: String,
        detail: String,
        icon: impl Into<Cow<'static, str>>,
    ) -> Self {
        let scope = target.scope().to_owned();
        Entry {
            look: Look {
                title,
                mark: None,
                detail,
                keys: None,
                icon: icon.into(),
                status: None,
                on: false,
                submenu: false,
            },
            target,
            scope,
            recent: false,
            keywords: String::new(),
            exact_keywords: Vec::new(),
        }
    }

    /// Listed in the catalog by `plugin`: in its tab, unless it's a thread,
    /// file, terminal or panel ([`scopes::scope_of`]).
    fn listed_by(mut self, plugin: &str) -> Self {
        if let Target::Open(reference) | Target::Launch { reference, .. } = &self.target {
            scopes::scope_of(reference, plugin).clone_into(&mut self.scope);
        }
        self
    }
}

impl Palette {
    /// The place behind the focused view: the thread, file or terminal its
    /// pane shows. Parts of a conversation (its composer, header) count as
    /// their thread. Panels don't count: clicking in the sidebar isn't a
    /// visit (they're recent once opened from here).
    fn focused_place() -> Option<String> {
        let views = host::views();
        let mut id = host::focused_view();
        while let Some(view) = id.and_then(|id| views.iter().find(|v| v.id == id)) {
            if view.plugin == "hal.palette" {
                return None;
            }
            if let Some(r) = Ref::parse(&view.reference) {
                if r.kind == Ref::PANEL
                    && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer")
                {
                    // The thread it belongs to, if it says.
                    if let Some(thread) = json::Value::parse(&view.props).and_then(|p| {
                        p.get("thread").and_then(json::Value::as_str).map(str::to_owned)
                    }) {
                        return Some(Ref::thread(thread).as_string());
                    }
                } else if r.kind == Ref::PANEL {
                    return None;
                } else {
                    return Some(view.reference.clone());
                }
            }
            id = view.parent;
        }
        None
    }

    /// Invalidate cached entries and ranked rows (e.g. when threads, catalog,
    /// plugins, or keybindings change while open).
    fn invalidate_entries(&mut self) {
        self.entry_cache = None;
        self.shown_looks = None;
        self.stale = true;
    }

    /// Invalidate only the ranked rows (e.g. query or scope changed).
    fn invalidate_shown(&mut self) {
        self.shown_looks = None;
        self.stale = true;
    }

    /// Clear all open-session caches (on close, server list change, or a
    /// topic-only host bump).
    fn clear_caches(&mut self) {
        self.entry_cache = None;
        self.computers = None;
        self.shown_looks = None;
        self.stale = true;
    }

    /// Before rendering, keep `entry_cache` only when this render was triggered
    /// by the palette's own UI navigation or typing; any topic-only host bump
    /// arrives with `reuse_entries == false` and rebuilds fresh.
    fn prepare_render(&mut self) {
        if !std::mem::take(&mut self.reuse_entries) {
            self.clear_caches();
        }
    }

    /// Close the modal, drop open-session caches, and unsubscribe from
    /// `Topic::Files`.
    fn close(&mut self) {
        self.open = false;
        self.clear_caches();
        self.sync_interests();
        host::close_modal();
    }

    /// Subscribe to the topics ⌘K reads. `Topic::Files` is only included while
    /// the palette is open on the Files tab, so file-system activity never
    /// wakes the palette while closed or on other tabs.
    fn sync_interests(&mut self) {
        let want_files = self.open && self.scope == scopes::FILES;
        if self.subscribed_files == Some(want_files) {
            return;
        }
        self.subscribed_files = Some(want_files);
        interests::subscribe(&palette_interests(want_files));
    }

    /// Ensure `self.computers` is populated, reading from the host at most once
    /// per open session (until invalidated by `SERVERS_CHANNEL`).
    fn ensure_computers(&mut self) -> &Computers {
        self.computers.get_or_insert_with(Computers::read)
    }

    /// What the tab shown lists, best first, and the tabs there are.
    /// Uses `load_entries` only when `self.scope != scopes::FILES` and the
    /// open-session `entry_cache` is empty.
    fn entries_with(
        &mut self,
        cwd: Option<&str>,
        load_entries: impl FnOnce(&Self) -> EntryCache,
        load_files: impl FnOnce(
            &Self,
            Option<&str>,
            Option<&[String]>,
        ) -> (Vec<Entry>, Option<Vec<Tab>>),
    ) -> (Vec<Entry>, Vec<Tab>) {
        if self.scope == scopes::FILES {
            let cached_recent = self.entry_cache.as_ref().map(|c| c.recent.as_slice());
            let (entries, derived_tabs) = load_files(self, cwd, cached_recent);
            let tabs = if !self.tabs.is_empty() {
                self.tabs.clone()
            } else if let Some(cache) = &self.entry_cache {
                cache.tabs.clone()
            } else {
                derived_tabs.unwrap_or_else(|| scopes::tabs(std::iter::empty()))
            };
            return (entries, tabs);
        }
        if self.entry_cache.is_none() {
            let loaded = load_entries(self);
            self.entry_cache = Some(loaded);
        }
        let Some(cache) = self.entry_cache.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let tabs = cache.tabs.clone();
        let all: Vec<Entry> = match self.scope.as_str() {
            scopes::ALL => cache.all.clone(),
            scope => cache.all.iter().filter(|e| e.scope == scope).cloned().collect(),
        };
        let entries = self.rank(all, &cache.recent, &cache.live);
        (entries, tabs)
    }

    /// Everything ⌘K lists, in no order, and the threads being worked on
    /// (`util::live_threads`). Of the files, only those you were in lately
    /// (`recent`, the host's list): the Files tab searches the project's.
    fn every_entry(
        &self,
        recent: &[String],
        servers: &[host::RemoteServer],
    ) -> (Vec<Entry>, Vec<String>) {
        let current = self.current.as_deref();
        let mut all = command_entries();
        let surfaces = host::surfaces();
        let current_layout = host::current_layout();
        for surface in surfaces.iter().filter(|s| s.is_layout) {
            let title = format!("Layout: {}", surface.title);
            // A layout plugin may already offer a command for it.
            if all.iter().any(|e| e.look.title == title) {
                continue;
            }
            let detail = if surface.id == current_layout {
                "current".into()
            } else {
                surface.description.clone()
            };
            all.push(Entry::new(Target::Layout(surface.id.clone()), title, detail, "layout"));
        }
        // Threads come from `threads` (sorted across projects); their
        // statuses from the catalog, where only a few have one.
        let (thread_items, others): (Vec<CatalogItem>, Vec<CatalogItem>) =
            host::catalog().into_iter().partition(|i| i.entry.reference.starts_with("thread:"));
        let mut statuses: HashMap<String, EntryStatus> = thread_items
            .into_iter()
            .filter_map(|i| {
                let id = i.entry.reference.strip_prefix("thread:")?.to_owned();
                Some((id, i.entry.status?))
            })
            .collect();
        // Only the device chip's threads and panels (commands, layouts and
        // settings are listed on every chip).
        let device = self.device_now(servers);
        let mut threads = host::threads();
        threads.retain(|t| device.holds(&t.id));
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let live = util::live_threads(&threads, host::now());
        // Chats with no project work in a folder the app made: no name.
        let projectless: HashSet<String> = host::projectless().threads.into_iter().collect();
        for thread in threads {
            let project = thread_detail(&thread, &projectless);
            let status = statuses.remove(&thread.id);
            let title = thread.title.unwrap_or_else(|| "New thread".into());
            let mut entry = Entry::new(Target::Thread(thread.id), title, project, "message");
            entry.look.status = status;
            all.push(entry);
        }
        // Remote threads from paired computers: findable by title, project,
        // or computer name, and openable in a pane (or placed with ⌘Enter).
        if servers.iter().any(|s| device.lists(&s.id)) {
            let computers = host::remote_computers();
            let shares: Vec<(String, host::RemoteShare)> = servers
                .iter()
                .filter(|s| device.lists(&s.id))
                .filter_map(|s| Some((s.id.clone(), host::remote_threads(&s.id)?)))
                .collect();
            // What each is doing, as the host works it out for every list.
            let activity = hal_sdk::thread_activity(
                shares.iter().flat_map(|(_, s)| s.threads.iter().map(|t| t.summary.id.as_str())),
            );
            all.extend(remote_thread_entries(servers, &computers, &shares, &activity));
            all.extend(remote_project_entries(servers, &computers, &shares));
        }
        // Everything else a pane can show, on the device chip: as the pane
        // picker lists it.
        let offers = (servers.iter().filter(|s| device.lists(&s.id)))
            .map(|s| computer_offer(&s.id, self.tag.as_deref()))
            .collect();
        let others = devices::device_catalog(others, &device, offers);
        add_catalog_entries(&mut all, others, current, recent);
        // Panels that open as windows. One with a "<Title>…" command
        // already has its row.
        let has_settings = surfaces.iter().any(|s| s.id == SETTINGS);
        for surface in surfaces {
            if surface.window.is_none()
                || surface.id.starts_with("hal.palette/")
                || all.iter().any(|e| {
                    matches!(e.target, Target::Command(_))
                        && e.look.title.strip_suffix('…') == Some(surface.title.as_str())
                })
            {
                continue;
            }
            let detail =
                if surface.description.is_empty() { "Window".into() } else { surface.description };
            all.push(Entry::new(
                Target::Open(Ref::panel(surface.id).as_string()),
                surface.title,
                detail,
                "layout",
            ));
        }
        // Which computer each pane and thread is on (commands, layouts and
        // settings are this device's in every workspace), windows included.
        if let Some(own) = self.tag.as_deref().and_then(remote::server_id) {
            let on = format!("on {}", remote::display_name(own).unwrap_or_else(|| own.to_owned()));
            for entry in &mut all {
                entry.look.mark = mark_of(&entry.target, own);
                // The workspace's computer's launcher reads apart from this
                // device's command of the same name ("Changes").
                if entry.look.detail.is_empty()
                    && matches!(&entry.target, Target::Launch { reference, .. }
                        if remote::pane_server(reference) == Some(own))
                {
                    entry.look.detail.clone_from(&on);
                }
            }
        }
        // Every Settings section and subsection, so any pane can be reached
        // straight from ⌘K (`Settings › Providers › Antigravity`).
        if has_settings {
            let sections = host::settings_sections();
            let joined = sections
                .iter()
                .flat_map(|g| host::extensions(&g.panel).into_iter().map(|x| (g.panel.clone(), x)))
                .collect();
            all.extend(settings_entries(sections, joined));
        }
        (all, live)
    }

    /// `all` in the order listed: with nothing typed, where you are, the
    /// threads being worked on (`live`) and where you went lately
    /// (`recent`), then the rest; else the best matches.
    fn rank(&self, all: Vec<Entry>, recent: &[String], live: &[String]) -> Vec<Entry> {
        let current = self.current.as_deref();
        // How recently each entry was used: where you are is 0, then the
        // host's list in order (as the tiling layout's pane picker ranks).
        let visited = |e: &Entry| {
            util::recency_by(current.is_some_and(|c| e.target.is(c)), recent, |k| e.target.is(k))
        };
        let live_at = |e: &Entry| live.iter().position(|k| e.target.is(k));
        let query = self.query.trim();
        if query.is_empty() {
            // Where you are, then the live threads, then where you went.
            let mut ranked: Vec<(Recent, Entry)> = Vec::new();
            let mut rest = Vec::with_capacity(all.len());
            for e in all {
                let rank = match (visited(&e), live_at(&e)) {
                    (Some(0), _) => Recent::Here,
                    (_, Some(ix)) if ix < util::SHOWN_LIVE => Recent::Live(ix),
                    (Some(r), _) => Recent::Visited(r),
                    (None, _) => {
                        if !e.target.is_file() {
                            rest.push(e);
                        }
                        continue;
                    }
                };
                ranked.push((rank, e));
            }
            ranked.sort_by_key(|(r, _)| *r);
            let mut visits = 0;
            let mut out = Vec::with_capacity(ranked.len() + rest.len());
            for (rank, mut e) in ranked {
                if let Recent::Visited(_) = rank {
                    visits += 1;
                }
                if visits <= util::SHOWN_RECENT {
                    e.recent = true;
                    out.push(e);
                } else if !e.target.is_file() {
                    rest.push(e);
                }
            }
            out.extend(rest);
            return out;
        }
        // A live thread counts as visited at its place among them.
        let rank = |e: &Entry| visited(e).into_iter().chain(live_at(e).map(|ix| ix + 1)).min();
        let mut haystack = String::new();
        let mut scored: Vec<(i32, Entry)> = all
            .into_iter()
            .filter_map(|e| {
                let score = entry_match_score(query, &e, &mut haystack)?;
                Some((score + util::recency_bonus(rank(&e)), e))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, e)| e).collect()
    }

    /// The Files tab's list: `scopes::rank_files` over the files of `cwd`
    /// (the workspace's folder) and the open ones. When `need_tabs` is true
    /// (opened directly on Files), also derives the tab strip from the fetched
    /// catalog without calling `every_entry()`.
    fn file_entries(
        &self,
        cwd: Option<&str>,
        recent: &[String],
        need_tabs: bool,
    ) -> (Vec<Entry>, Option<Vec<Tab>>) {
        // A paired computer's files aren't searched from here: one row
        // opens its Files.
        if let Some(tag) = &self.tag {
            let tabs = need_tabs.then(|| {
                let catalog = host::catalog();
                tabs_from_catalog(&catalog)
            });
            return (remote_files(tag).ok().into_iter().collect(), tabs);
        }
        let query = self.query.trim();
        let catalog = host::catalog();
        let tabs = need_tabs.then(|| tabs_from_catalog(&catalog));
        let open_files: Vec<String> = catalog
            .into_iter()
            .filter_map(|item| {
                let r = Ref::parse(&item.entry.reference)?;
                (r.kind == Ref::FILE).then_some(r.id)
            })
            .collect();
        let empty_limit = u32::try_from(MAX_ROWS).unwrap_or(u32::MAX);
        let project_files = match cwd {
            Some(cwd) if query.is_empty() => host::search_files(cwd, "", empty_limit),
            Some(cwd) => host::search_files(cwd, query, FILE_SEARCH_LIMIT),
            None => Vec::new(),
        };
        let current = self.current.as_deref();
        let files = scopes::rank_files(query, cwd, current, recent, &open_files, &project_files);
        (files.into_iter().map(|f| file_entry(&f.path, f.recent, cwd)).collect(), tabs)
    }

    /// Open ⌘K on the tab of `scope`.
    fn open_on(&mut self, scope: &str) {
        // Where you are: what has focus, or the current workspace's thread when
        // focus is in a panel such as the sidebar (falling back to the active
        // thread only when the layout has no workspaces). Also snapshot the
        // workspace's local folder and tag while opening; a command can still
        // switch the workspace behind the modal, which `workspace_moved`
        // catches on the next render or activation.
        self.clear_caches();
        self.tabs.clear();
        self.snapshot_workspace();
        self.device = None;
        scope.clone_into(&mut self.scope);
        self.open = true;
        self.typed.forget();
        self.query.clear();
        self.selected = 0;
        self.stale = true;
        self.sync_interests();
        host::open_modal("hal.palette/palette", "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the modal has rendered.
        host::set_timer(30, "focus");
    }

    /// Where ⌘K was opened: what had focus, the workspace's folder and
    /// whether it's about a paired computer's project.
    fn snapshot_workspace(&mut self) {
        let here = workspace::here().or_active_thread();
        self.current = resolve_current(Self::focused_place(), &here);
        self.cwd = resolve_active_cwd(&here, workspace::Here::folder);
        self.workspace_project = host::current_workspace().and_then(|w| w.project);
        self.tag = workspace::tagged_project();
        let place = match &here {
            workspace::Here::Thread(id) | workspace::Here::Project(id) => Some(id.as_str()),
            workspace::Here::Nothing | workspace::Here::Unknown => None,
        };
        let servers = host::remote_servers();
        self.home = Device::of_place(place, |id| servers.iter().any(|s| s.id == id));
    }

    /// The device chip shown: the one picked, else the workspace's; All
    /// while no computer is paired (there are no chips).
    fn device_now(&self, servers: &[host::RemoteServer]) -> Device {
        let selected = self.device.as_ref().unwrap_or(&self.home);
        devices::effective(&devices::devices(servers), selected)
    }

    /// Where New thread goes on the chip picked, when it isn't the
    /// workspace's device or All ([`devices::new_thread_on`]).
    fn chip_new_thread(&self) -> Option<NewThread> {
        let device = self.device.as_ref()?;
        let project = self.workspace_project.as_deref();
        devices::new_thread_on(device, || self.home.clone(), project, devices::computer_project)
    }

    /// Show chip `device`, keeping what's typed and the tab.
    fn show_device(&mut self, device: Device) {
        self.device = Some(device);
        self.selected = 0;
        self.invalidate_entries();
        host::scroll_to_child(ROWS, 0);
        host::focus_input(INPUT);
    }

    /// Whether the workspace on screen changed since the rows were listed
    /// (a command switched it behind the modal, or its computer was
    /// forgotten). If so, it's snapshotted again and the rows go stale, so
    /// nothing listed for the other workspace runs.
    fn workspace_moved(&mut self) -> bool {
        let project = host::current_workspace().and_then(|w| w.project);
        if project == self.workspace_project && workspace::tagged_project() == self.tag {
            return false;
        }
        self.snapshot_workspace();
        self.selected = 0;
        self.clear_caches();
        true
    }

    /// Show the tab of `scope`, keeping what's typed.
    fn show_scope(&mut self, scope: &str) {
        if self.scope == scope {
            return;
        }
        scope.clone_into(&mut self.scope);
        self.selected = 0;
        self.reuse_entries = true;
        self.invalidate_shown();
        self.sync_interests();
        host::scroll_to_child(ROWS, 0);
        host::focus_input(INPUT);
    }

    /// Populate `shown` and `shown_looks` when stale, reusing the cached looks
    /// across selection-only re-renders (Up/Down arrow keys).
    fn fill(&mut self, cwd: Option<&str>) {
        if !self.stale && self.shown_looks.is_some() {
            return;
        }
        self.ensure_computers();
        let servers: Vec<host::RemoteServer> =
            self.computers.as_ref().map_or_else(Vec::new, |c| c.servers().to_vec());
        let need_tabs = self.tabs.is_empty() && self.entry_cache.is_none();
        self.fill_with(
            cwd,
            |this| {
                let recent = host::recent();
                let (all, live) = this.every_entry(&recent, &servers);
                let tabs = scopes::tabs(all.iter().map(|e| e.scope.as_str()));
                EntryCache { all, live, tabs, recent }
            },
            |this, cwd, cached_recent| {
                let owned;
                let recent = match cached_recent {
                    Some(r) => r,
                    None => {
                        owned = host::recent();
                        &owned
                    }
                };
                this.file_entries(cwd, recent, need_tabs)
            },
        );
    }

    /// Pure core of [`Palette::fill`] so tests can verify cache hits and
    /// invalidation without a host.
    fn fill_with(
        &mut self,
        cwd: Option<&str>,
        load_entries: impl FnOnce(&Self) -> EntryCache,
        load_files: impl FnOnce(
            &Self,
            Option<&str>,
            Option<&[String]>,
        ) -> (Vec<Entry>, Option<Vec<Tab>>),
    ) {
        if !self.stale && self.shown_looks.is_some() {
            return;
        }
        let (entries, tabs) = self.entries_with(cwd, load_entries, load_files);
        self.tabs = tabs;
        self.shown.clear();
        self.shown_recent.clear();
        self.stale = false;
        let looks: Vec<(Look, bool)> = entries
            .into_iter()
            .take(MAX_ROWS)
            .map(|Entry { look, target, recent, .. }| {
                self.shown.push(target);
                self.shown_recent.push(recent);
                (look, recent)
            })
            .collect();
        self.shown_looks = Some(looks);
    }

    /// Run row `ix`: as drawn last, or for what's typed now if that's newer.
    /// `choose` (⌘Enter, ⌘-click) opens a thread or catalog entry, or New
    /// thread's new thread, in a new pane the user places with ⌘P's ghost;
    /// other commands and layouts run as usual.
    fn run(&mut self, ix: usize, choose: bool) {
        // The rows drawn were another workspace's: show this one's instead
        // of running what was picked there.
        if self.workspace_moved() {
            host::request_render();
            return;
        }
        if self.stale {
            let cwd = self.cwd.clone();
            self.fill(cwd.as_deref());
        }
        let Some(target) = self.shown.get(ix).cloned() else { return };
        let key = target.key();
        if !matches!(target, Target::NewRemoteThread(_)) {
            host::visit(&key);
        }
        match target {
            // What was typed found Open file…, not a file: start afresh.
            Target::Files => {
                self.query.clear();
                host::set_input_text(INPUT, "");
                self.typed.forget();
                self.show_scope(scopes::FILES);
            }
            target => {
                self.close();
                // The same rule as the ⌘↵ hint's.
                if let Some(reference) = choose.then(|| target.pane_reference()).flatten() {
                    host::open_choosing(&reference);
                    return;
                }
                // New thread on a chip other than the workspace's device
                // (or All) starts there, as the pane picker's does.
                if matches!(&target, Target::Command(id) if id == NEW_THREAD_COMMAND)
                    && let Some(new) = self.chip_new_thread()
                {
                    return start_new_thread(new);
                }
                match &target {
                    Target::Command(id) | Target::Launch { command: Some(id), .. } => {
                        host::run_command(id);
                    }
                    Target::Thread(_) | Target::Open(_) => host::open(&key, Placement::Auto),
                    Target::Launch { command: None, reference } => {
                        host::open(reference, Placement::Auto);
                    }
                    Target::Layout(id) => host::set_layout(id),
                    Target::Settings(panel) => open_settings(Some(panel)),
                    Target::NewRemoteThread(project) => {
                        if host::current_layout() == "hal.layouts/tiling" {
                            host::call_plugin(
                                "hal.layouts",
                                "new-thread-pane",
                                std::slice::from_ref(project),
                            );
                        } else {
                            host::new_thread(Some(project));
                        }
                    }
                    Target::Files => unreachable!(),
                }
            }
        }
    }
}

/// What a thread's row says under its title: its folder's name, or "No
/// project" for a chat with none (its folder is one the app made).
fn thread_detail(thread: &ThreadSummary, projectless: &HashSet<String>) -> String {
    if projectless.contains(&thread.id) {
        return NO_PROJECT.to_owned();
    }
    thread.cwd.rsplit('/').next().unwrap_or_default().to_owned()
}

/// Derive palette tabs from the catalog alone (used when opened directly on the
/// Files tab so `every_entry()` does not have to run just to build the tab strip).
fn tabs_from_catalog(catalog: &[CatalogItem]) -> Vec<Tab> {
    let mut found: Vec<&str> = vec![scopes::COMMANDS, scopes::SETTINGS];
    for item in catalog {
        found.push(scopes::scope_of(&item.entry.reference, &item.plugin));
    }
    scopes::tabs(found)
}

/// Topics ⌘K subscribes to: `Topic::Files` only while open on the Files tab.
fn palette_interests(want_files: bool) -> Vec<Interest> {
    let mut wanted = vec![
        Interest::all(Topic::Threads),
        Interest::all(Topic::Catalog),
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Plugins),
        // Paired computers' lists and states (`remote_computers` reads `Settings`).
        Interest::all(Topic::Settings),
        Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]),
    ];
    if want_files {
        // Files matching what's typed in the Files tab (`search_files`).
        wanted.push(Interest::all(Topic::Files));
    }
    wanted
}

/// How a chat with no project is shown, and found ("no project").
const NO_PROJECT: &str = "No project";

impl Plugin for Palette {
    fn manifest(&self) -> Manifest {
        let manifest = manifest("hal.palette", "Command palette")
            .description(&format!(
                "{}: run any plugin's commands, jump to threads, open files, switch layouts",
                hal_sdk::util::pretty_keys("cmd-k")
            ))
            .window("palette", "Command palette", WindowSize::Compact)
            .command("open", "Command palette", Some("cmd-k"))
            .command("open-file", "Open file…", None)
            .command_keywords("open-file", &["file", "files", "find", "search", "quick open"]);
        scopes::declare_tab_keys(manifest).build()
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                scopes::forget_tab_keys();
                self.invalidate_entries();
            }
            HostEvent::TurnStarted(_)
            | HostEvent::TurnFinished(_)
            | HostEvent::ThreadCreated(_)
            | HostEvent::ThreadDeleted(_)
            | HostEvent::ThreadStatusChanged(_)
            | HostEvent::ActiveThreadChanged(_)
            | HostEvent::CatalogChanged
            | HostEvent::PluginsChanged => self.invalidate_entries(),
            HostEvent::FilesChanged(_) if self.scope == scopes::FILES => {
                self.invalidate_shown();
            }
            HostEvent::ChannelChanged(ch) if ch == hal_sdk::remote::SERVERS_CHANNEL => {
                self.clear_caches();
            }
            _ => {}
        }
    }

    fn init(&mut self, _previous: Option<String>) {
        // What the list is made of: threads and the active one (`threads`),
        // their statuses, other panes and what was used last (`catalog`),
        // commands with their keys (`keybindings` and `plugins`), and the
        // layouts and window panels (`plugins`). `Topic::Files` is only added
        // while the palette is open on the Files tab (`sync_interests`).
        self.sync_interests();
        // The list the palette kept itself: hand it to the host, oldest first
        // so the latest ends up in front.
        if let Some(old) = util::restore::<Vec<String>>(host::kv_get(OLD_RECENT_KEY)) {
            for key in old.iter().rev() {
                host::visit(key);
            }
            host::kv_set(OLD_RECENT_KEY, None);
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.prepare_render();
        self.workspace_moved();
        let cwd = self.cwd.clone();
        self.fill(cwd.as_deref());
        // Reuse the cached `Computers` read during `fill` for the rows' marks
        // and the device chips.
        self.ensure_computers();
        let computers_ref = self.computers.as_ref();
        let chips = computers_ref.and_then(|computers| {
            devices::chips(computers, &self.device_now(computers.servers()), |d| {
                format!("device:{}", d.key())
            })
        });
        let row_computers = self.tag.as_ref().and(computers_ref);
        let looks = self.shown_looks.as_deref().unwrap_or(&[]);
        self.selected = self.selected.min(looks.len().saturating_sub(1));
        let files = self.scope == scopes::FILES;
        let label = (self.tabs.iter().find(|t| t.scope == self.scope))
            .map_or_else(|| scopes::label(&self.scope), |t| t.label.clone());
        let rest_label = if self.scope == scopes::ALL { "Everything else" } else { &label };
        // Two section headings at most.
        let mut rows = Vec::with_capacity(looks.len() + 2);
        let mut in_recent = false;
        for (ix, (look, recent)) in looks.iter().enumerate() {
            if *recent && ix == 0 {
                rows.push(section_label("Recent"));
                in_recent = true;
            } else if in_recent && !*recent {
                rows.push(section_label(rest_label));
                in_recent = false;
            }
            let opens = self.shown.get(ix).is_some_and(Target::opens_in_pane);
            rows.push(row(ix, look, ix == self.selected, opens, row_computers));
        }
        if rows.is_empty() {
            // Why a paired computer's Files can't be opened (it's offline).
            let remote_note =
                (self.tag.as_deref()).filter(|_| files).and_then(|tag| remote_files(tag).err());
            let empty = match (files, cwd.is_some(), self.query.trim().is_empty()) {
                _ if let Some(note) = &remote_note => note.as_str(),
                (true, false, _) => "No project here to search",
                (true, true, true) => "No files in this project",
                (true, true, false) => "No matching files",
                (false, ..) => "No matching results",
            };
            rows.push(div().px(12.).py(16.).text_sm().text_color("text-faint").child(empty));
        }
        let placeholder = match self.scope.as_str() {
            scopes::ALL => "Run a command, open a thread, switch layout…".into(),
            scopes::FILES if let Some(tag) = &self.tag => {
                let name = remote::server_id(tag).and_then(remote::display_name);
                format!("Files on {}", name.as_deref().unwrap_or("another computer"))
            }
            scopes::FILES => match cwd.as_deref().and_then(folder_name) {
                Some(name) => format!("Search files in {name}…"),
                None => "Search files…".into(),
            },
            scope => scopes::placeholder(scope, &label),
        };
        let mut intercept = vec!["up", "down", "enter", "cmd-enter", "escape", "ctrl-n", "ctrl-p"];
        let tab_keys = scopes::tab_keys();
        intercept.extend(tab_keys.iter().map(String::as_str));
        if self.typed.can_go_back() && self.query.is_empty() {
            intercept.push("backspace");
        }
        // ⌘[ and ⌘] step through the device chips while there are some.
        let device_keys = if chips.is_some() { scopes::device_keys() } else { Vec::new() };
        intercept.extend(device_keys.iter().map(String::as_str));
        // The host draws the card (a compact window); this caps its height,
        // unless the user made the window taller: then it fills it.
        let el = div().w_full().h_full().flex_col();
        let el = if view.height > MAX_H + 1. { el } else { el.max_h(MAX_H) };
        el.child(
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(16.)
                .py(12.)
                .child(icon("search").size(16.).text_color("text-faint"))
                .child(
                    div()
                        .flex_1()
                        .text_base()
                        .child(text_input(INPUT, &placeholder).intercept(&intercept).max_lines(1)),
                ),
        )
        .when_some(chips, |d, chips| d.child(div().px(12.).pb(6.).child(chips)))
        .child(div().px(10.).pb(8.).border_b(1.).border_color("border").child(scopes::strip(
            &self.tabs,
            &self.scope,
            |s| format!("scope:{s}"),
        )))
        .child(div().id(ROWS).flex_1().min_h_0().scroll_y().p(6.).flex_col().children(rows))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open_on(scopes::ALL),
            UiEvent::Command(c) if c == "open-file" => self.open_on(scopes::FILES),
            UiEvent::Timer(t) if t == "focus" => {
                self.reuse_entries = true;
                host::focus_input(INPUT);
            }
            UiEvent::InputChanged(state) => {
                // A tab's word and a colon (`f:`): that tab, the field empty.
                if let Some(scope) = self.typed.input(&state.text, || &self.tabs) {
                    self.show_scope(&scope);
                    self.query.clear();
                    host::set_input_text(INPUT, "");
                    return;
                }
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                    self.reuse_entries = true;
                    self.invalidate_shown();
                    host::scroll_to_child(ROWS, 0);
                }
            }
            UiEvent::InputKey((_, key)) if let Some(back) = scopes::device_step(&key) => {
                let servers = host::remote_servers();
                let device =
                    devices::step(&devices::devices(&servers), &self.device_now(&servers), back);
                self.show_device(device);
            }
            UiEvent::InputKey((_, key)) if scopes::tab_step(&key).is_some() => {
                let back = scopes::tab_step(&key).unwrap_or_default();
                let scope = scopes::step(&self.tabs, &self.scope, back);
                self.typed.forget();
                self.show_scope(&scope);
            }
            UiEvent::InputKey((_, key)) => match key.as_str() {
                "up" | "ctrl-p" | "down" | "ctrl-n" => {
                    self.selected = match key.as_str() {
                        "up" | "ctrl-p" => self.selected.saturating_sub(1),
                        _ => (self.selected + 1).min(self.shown.len().saturating_sub(1)),
                    };
                    self.reuse_entries = true;
                    host::scroll_to_child(ROWS, row_child(&self.shown_recent, self.selected));
                }
                "escape" => self.close(),
                // Out of a tab typed to: back to All, the word back (no colon).
                "backspace" if self.query.is_empty() => {
                    if let Some(word) = self.typed.back() {
                        self.show_scope(scopes::ALL);
                        host::set_input_text(INPUT, &word);
                        self.query = word;
                    }
                }
                "enter" => self.run(self.selected, false),
                "cmd-enter" => self.run(self.selected, true),
                _ => {}
            },
            UiEvent::InputSubmit(_) => self.run(self.selected, false),
            UiEvent::Action(a) if a.starts_with("device:") => {
                self.show_device(Device::from_key(a.strip_prefix("device:").unwrap_or_default()));
            }
            UiEvent::Action(a) if a.starts_with("scope:") => {
                let scope = a.strip_prefix("scope:").unwrap_or_default().to_owned();
                self.typed.forget();
                self.show_scope(&scope);
            }
            UiEvent::Action(a) => {
                let (name, ix) = a.split_once(':').unwrap_or((&a, ""));
                let Ok(ix) = ix.parse::<usize>() else { return };
                match name {
                    "run" => self.run(ix, false),
                    "run-choosing" => self.run(ix, true),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Every plugin's commands but ⌘K's own; Open file… shows the Files tab.
fn command_entries() -> Vec<Entry> {
    let mut all = Vec::new();
    for command in host::commands() {
        if command.id == OPEN_COMMAND {
            continue;
        }
        if command.id == OPEN_FILE_COMMAND {
            let mut entry =
                Entry::new(Target::Files, command.title, "Search project files".into(), "file");
            entry.look.keys = command.keys;
            entry.look.submenu = true;
            entry.keywords = command.keywords.join(" ");
            all.push(entry);
            continue;
        }
        let mut entry = Entry::new(
            Target::Command(command.id),
            command.title,
            command.plugin_name,
            hal_sdk::util::command_icon(),
        );
        entry.look.keys = command.keys;
        entry.look.on = command.on == Some(true);
        entry.keywords = command.keywords.join(" ");
        all.push(entry);
    }
    all
}

/// Add what the catalog lists (`others`, threads aside) to `all`. Parts of
/// a conversation pane aren't worth opening on their own, and files only
/// appear outside their tab when you were in them lately (`current`, where
/// you are, or `recent`). A launcher takes the row of its plugin's command
/// of the same title, if there's one.
fn add_catalog_entries(
    all: &mut Vec<Entry>,
    others: Vec<CatalogItem>,
    current: Option<&str>,
    recent: &[String],
) {
    for item in others {
        let Some(r) = Ref::parse(&item.entry.reference) else { continue };
        if r.kind == Ref::PANEL
            && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer")
        {
            continue;
        }
        let CatalogEntry { reference, title, icon, detail, status, keywords, .. } = item.entry;
        if r.kind == Ref::FILE
            && util::recency_by(current == Some(reference.as_str()), recent, |k| k == reference)
                .is_none()
        {
            continue;
        }
        let keywords = keywords.join(" ");
        let icon: Cow<'static, str> = icon.map_or(Cow::Borrowed("layout"), Cow::Owned);
        // A launcher (`<kind>:new`, "New web page"): listed as itself, or
        // as its plugin's command of the same title, which keeps its keys.
        // Another computer's (`remote:<server>:<kind>:new`) is itself: this
        // device's command would open this device's.
        if remote::is_launcher(&reference) && remote::is_remote(&reference) {
            let target = Target::Launch { command: None, reference };
            let mut entry =
                Entry::new(target, title, detail.unwrap_or_default(), icon).listed_by(&item.plugin);
            entry.keywords = keywords;
            all.push(entry);
            continue;
        }
        if r.id == "new" {
            let prefix = format!("{}/", item.plugin);
            let command = all.iter_mut().find(|e| {
                matches!(&e.target, Target::Command(id) if id.starts_with(&prefix))
                    && e.look.title == title
            });
            match command {
                Some(entry) => {
                    let Target::Command(id) = &entry.target else { continue };
                    scopes::scope_of(&reference, &item.plugin).clone_into(&mut entry.scope);
                    entry.target = Target::Launch { command: Some(id.clone()), reference };
                    entry.look.icon = icon;
                    if !keywords.is_empty() {
                        entry.keywords.push(' ');
                        entry.keywords.push_str(&keywords);
                    }
                }
                None => {
                    let target = Target::Launch { command: None, reference };
                    let mut entry = Entry::new(target, title, detail.unwrap_or_default(), icon)
                        .listed_by(&item.plugin);
                    entry.keywords = keywords;
                    all.push(entry);
                }
            }
            continue;
        }
        let mut entry = Entry::new(
            Target::Open(reference),
            format!("Open: {title}"),
            detail.unwrap_or_default(),
            icon,
        )
        .listed_by(&item.plugin);
        entry.look.status = status;
        entry.keywords = keywords;
        all.push(entry);
    }
}

/// Build ⌘K entries for remote threads shared by paired computers.
fn remote_thread_entries(
    servers: &[host::RemoteServer],
    computers: &[host::RemoteComputer],
    shares: &[(String, host::RemoteShare)],
    activity: &std::collections::HashMap<String, host::ThreadState>,
) -> Vec<Entry> {
    let mut out = Vec::new();
    let names = hal_sdk::remote::display_names(servers);
    for (server, name) in servers.iter().zip(&names) {
        let Some((_, share)) = shares.iter().find(|(id, _)| *id == server.id) else { continue };
        let unknown = computers.iter().any(|c| c.id == server.id && c.unknown);
        let state_suffix = (!(server.state == host::RemoteServerState::Connected && server.synced))
            .then(|| hal_sdk::remote::state_label(server, unknown));
        let mut threads: Vec<&host::RemoteThread> = share.threads.iter().collect();
        threads.sort_by_key(|rt| std::cmp::Reverse(rt.summary.updated_at));
        for rt in threads {
            let project = share
                .projects
                .iter()
                .find(|p| p.id == rt.project)
                .map(|p| p.name.as_str())
                .or_else(|| folder_name(&rt.path))
                .unwrap_or_default();
            let mut parts: Vec<&str> = vec![name.as_str()];
            if !project.is_empty() {
                parts.push(project);
            }
            if let Some(suffix) = state_suffix {
                parts.push(suffix);
            }
            let detail = parts.join(" · ");
            let title = rt.summary.title.clone().unwrap_or_else(|| "New thread".into());
            let mut entry = Entry::new(Target::Thread(rt.summary.id.clone()), title, detail, "cpu");
            // None until its computer is fresh (connected, its list sent).
            entry.look.status = activity.get(&rt.summary.id).and_then(|a| a.status.clone());
            entry.keywords = format!("{name} {project} remote");
            out.push(entry);
        }
    }
    out
}

/// Build ⌘K entries to start a new thread on each paired computer's projects.
fn remote_project_entries(
    servers: &[host::RemoteServer],
    computers: &[host::RemoteComputer],
    shares: &[(String, host::RemoteShare)],
) -> Vec<Entry> {
    let mut out = Vec::new();
    let names = hal_sdk::remote::display_names(servers);
    for (server, name) in servers.iter().zip(&names) {
        let unknown = computers.iter().any(|c| c.id == server.id && c.unknown);
        if server.state == host::RemoteServerState::Unpaired || unknown {
            continue;
        }
        let Some((_, share)) = shares.iter().find(|(id, _)| *id == server.id) else { continue };
        let state_suffix = (!(server.state == host::RemoteServerState::Connected && server.synced))
            .then(|| hal_sdk::remote::state_label(server, false));
        let detail = match state_suffix {
            Some(suffix) => format!("{name} · {suffix}"),
            None => name.clone(),
        };
        for project in &share.projects {
            // A computer's "No project" group, as this computer's command.
            let no_project = hal_sdk::remote::is_no_project(&project.path);
            let title = if no_project {
                "New chat without a project".to_owned()
            } else {
                format!("New thread in {}", project.name)
            };
            let mut entry = Entry::new(
                Target::NewRemoteThread(project.id.clone()),
                title,
                detail.clone(),
                "plus",
            );
            entry.keywords = if no_project {
                format!("new chat no project projectless scratch {name} remote")
            } else {
                format!("new thread {} {name} remote", project.name)
            };
            out.push(entry);
        }
    }
    out
}

/// Start New thread where a device chip says ([`Palette::chip_new_thread`]):
/// in a new pane in the tiling layout, as its picker and ⌘⇧N do.
fn start_new_thread(new: NewThread) {
    match new {
        NewThread::Project(project) if host::current_layout() == "hal.layouts/tiling" => {
            host::call_plugin("hal.layouts", "new-thread-pane", &[project]);
        }
        NewThread::Project(project) => host::new_thread(Some(&project)),
        NewThread::Projectless => host::new_projectless_thread(true),
        NewThread::Unshared => devices::notify_unshared(),
    }
}

/// What paired computer `server` offers ⌘K besides its threads (listed
/// apart): its panels and its plugins' entries for the workspace's project
/// there (`tag`), else for the computer itself (its app-wide panels).
fn computer_offer(server: &str, tag: Option<&str>) -> ComputerOffer {
    let place = devices::place_on(server, tag);
    ComputerOffer {
        server: server.to_owned(),
        threads: Vec::new(),
        panels: host::computer_panels(&place, ""),
        entries: host::computer_entries(&place).unwrap_or_default(),
    }
}

/// The mark of a row for `target` in a workspace tagged with paired
/// computer `own`'s project: none for that computer's own threads and panes
/// and for what isn't a pane (commands, layouts, settings), "this device"
/// for this device's, and another computer's mark for its.
fn mark_of(target: &Target, own: &str) -> Option<Mark> {
    let server = match target {
        Target::Thread(id) | Target::NewRemoteThread(id) => remote::server_id(id),
        Target::Open(reference) | Target::Launch { reference, .. } => {
            remote::pane_server(reference)
        }
        _ => return None,
    };
    match server {
        None => Some(Mark::ThisDevice),
        Some(server) if server == own => None,
        Some(server) => Some(Mark::Computer(server.to_owned())),
    }
}

/// The Files panel, which ⌘K's Files tab opens on a paired computer.
const FILES_PLUGIN: &str = "hal.files";
const FILES_PANEL: &str = "panel:hal.files/files";

/// The Files tab's one row in a workspace tagged with `tag`, a paired
/// computer's project: "Open Files on Ada's MacBook Pro", opening that
/// computer's Files there. Else why it can't (offline, older, or Files
/// isn't shared with this device).
fn remote_files(tag: &str) -> Result<Entry, String> {
    let server = remote::server_id(tag).ok_or_else(String::new)?;
    let name = remote::display_name(server).unwrap_or_else(|| server.to_owned());
    let panels = host::computer_panels(tag, "")?;
    let reference = remote::hand_over_destination(FILES_PLUGIN, FILES_PANEL, &panels, &[])
        .map(|e| e.reference)
        .ok_or_else(|| format!("{name} doesn't share Files with this device."))?;
    let path = tag.strip_prefix(&format!("{}{server}:", remote::PREFIX)).unwrap_or(tag);
    let project = host::remote_threads(server).map_or_else(
        || remote::project_name(path).to_owned(),
        |share| remote::project_label(&share.projects, path),
    );
    let mut entry =
        Entry::new(Target::Open(reference), format!("Open Files on {name}"), project, "folder");
    entry.keywords = format!("files {name}");
    Ok(entry)
}

/// Resolve `self.current` when opening ⌘K: keep `focused` (file, terminal,
/// conversation) first, falling back to the current workspace's thread.
fn resolve_current(focused: Option<String>, here: &workspace::Here) -> Option<String> {
    focused.or_else(|| here.thread().map(|t| Ref::thread(t).as_string()))
}

/// Resolve `self.cwd` when opening ⌘K: remote contexts have no local folder here.
fn resolve_active_cwd(
    here: &workspace::Here,
    folder: impl FnOnce(&workspace::Here) -> Option<String>,
) -> Option<String> {
    (!here.remote()).then(|| folder(here)).flatten()
}

fn folder_name(path: &str) -> Option<&str> {
    path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty())
}

/// A row for the file at `path`: its name, and its folder (inside `cwd`
/// when it's there).
fn file_entry(path: &str, recent: bool, cwd: Option<&str>) -> Entry {
    let reference = Ref::file(path).as_string();
    let display = cwd.and_then(|c| scopes::strip_cwd(path, c)).unwrap_or(path);
    let (dir, name) = display.rsplit_once('/').unwrap_or(("", display));
    let mut entry = Entry::new(Target::Open(reference), name.to_owned(), dir.to_owned(), "file");
    entry.recent = recent;
    entry
}

/// Settings sections as ⌘K entries: `Settings › <section>` for each top-level
/// section, followed by `Settings › <group> › <tab>` for the subsections that
/// joined it (the same one-level grouping `hal.settings` uses).
fn settings_entries(
    mut sections: Vec<SettingsSection>,
    joined: Vec<(String, ExtensionRef)>,
) -> Vec<Entry> {
    let mut subs: Vec<(String, ExtensionRef)> = Vec::new();
    for (group, x) in joined {
        let known = sections.iter().any(|s| s.panel == x.panel);
        if known && x.panel != group && !subs.iter().any(|(_, s)| s.panel == x.panel) {
            subs.push((group, x));
        }
    }
    let groups: Vec<String> = subs.iter().map(|(g, _)| g.clone()).collect();
    subs.retain(|(_, x)| !groups.contains(&x.panel));
    for (_, x) in &subs {
        if let Some(s) = sections.iter_mut().find(|s| s.panel == x.panel) {
            s.title.clone_from(&x.title);
            if !x.icon.is_empty() {
                s.icon.clone_from(&x.icon);
            }
        }
    }
    let is_sub = |panel: &str| subs.iter().any(|(_, x)| x.panel == panel);
    let mut out = Vec::with_capacity(sections.len());
    for s in sections.iter().filter(|s| !is_sub(&s.panel)) {
        out.push(settings_entry(s, None));
        for (_, x) in subs.iter().filter(|(g, _)| g == &s.panel) {
            if let Some(sub) = sections.iter().find(|sec| sec.panel == x.panel) {
                out.push(settings_entry(sub, Some(&s.title)));
            }
        }
    }
    out
}

fn settings_entry(section: &SettingsSection, group: Option<&str>) -> Entry {
    let title = match group {
        Some(g) => format!("Settings › {g} › {}", section.title),
        None => format!("Settings › {}", section.title),
    };
    let icon: Cow<'static, str> = if section.icon.is_empty() {
        Cow::Borrowed("sliders")
    } else {
        Cow::Owned(section.icon.clone())
    };
    let mut entry = Entry::new(Target::Settings(section.panel.clone()), title, String::new(), icon);
    if !section.plugin_name.is_empty()
        && !section.plugin_name.eq_ignore_ascii_case(&section.title)
        && !section.plugin_name.eq_ignore_ascii_case("Settings")
    {
        entry.keywords.clone_from(&section.plugin_name);
    }
    for item in &section.items {
        for word in item.keywords.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            let lower = word.to_lowercase();
            if !entry.exact_keywords.contains(&lower) {
                entry.exact_keywords.push(lower);
            }
        }
    }
    entry
}

/// Score an entry against `query`: fuzzy subsequence match on title/detail/keywords,
/// falling back to whole-word / word-prefix matching against `exact_keywords`
/// (plus the entry's own title/detail/keywords words) so long settings keyword
/// bags never produce spurious fuzzy-subsequence hits on unrelated queries.
fn entry_match_score(query: &str, entry: &Entry, haystack: &mut String) -> Option<i32> {
    haystack.clear();
    haystack.push_str(&entry.look.title);
    haystack.push(' ');
    haystack.push_str(&entry.look.detail);
    if !entry.keywords.is_empty() {
        haystack.push(' ');
        haystack.push_str(&entry.keywords);
    }
    let fuzzy = util::fuzzy_score(query, haystack);
    let exact = word_prefix_score(query, haystack, &entry.exact_keywords);
    fuzzy.into_iter().chain(exact).max()
}

fn word_prefix_score(query: &str, haystack: &str, exact_keywords: &[String]) -> Option<i32> {
    if exact_keywords.is_empty() {
        return None;
    }
    let query_lower = query.to_lowercase();
    let mut query_words =
        query_lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).peekable();
    query_words.peek()?;
    let haystack_lower = haystack.to_lowercase();
    let mut score = 0;
    for qw in query_words {
        let mut best = 0;
        for word in haystack_lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .chain(exact_keywords.iter().map(String::as_str))
        {
            if word == qw {
                best = best.max(20);
            } else if word.starts_with(qw) {
                best = best.max(12);
            }
        }
        if best == 0 {
            return None;
        }
        score += best;
    }
    Some(score)
}

/// Where row `ix` sits among the rows box's children, given which rows are
/// recent: "Recent" heads the list when the first one is, and "Everything
/// else" comes after the last recent one. The first row of a section gives
/// its heading's place, so the heading scrolls into view too.
fn row_child(recent: &[bool], ix: usize) -> u32 {
    let first_recent = recent.first() == Some(&true);
    let ends = recent.iter().position(|r| !r).filter(|_| first_recent);
    let before = usize::from(first_recent) + usize::from(ends.is_some_and(|end| ix >= end));
    let starts_section = (first_recent && ix == 0) || ends == Some(ix);
    (ix + before - usize::from(starts_section)) as u32
}

/// Row `ix`. `opens` says it opens in a pane: selected, it shows the ⌘↵
/// hint for choosing which, and ⌘-click does that too.
fn row(ix: usize, entry: &Look, selected: bool, opens: bool, computers: Option<&Computers>) -> El {
    let mark = match (&entry.mark, computers) {
        (Some(Mark::ThisDevice), _) => Some(remote::this_device_mark()),
        (Some(Mark::Computer(server)), Some(computers)) => computers.mark(server),
        _ => None,
    };
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(12.)
        .py(7.)
        .rounded(8.)
        .text_sm()
        .when(selected, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("run", ix))
        .when(opens, |d| d.on_cmd_click(action("run-choosing", ix)))
        .child(icon(&entry.icon).size(14.).flex_none().text_color(if selected {
            "accent"
        } else {
            "text-faint"
        }))
        // A long title truncates before the hint and key cap are pushed
        // out, as in the pane picker; the mark stays beside it.
        .child(div().min_w_0().truncate().text_color("text").child(entry.title.clone()))
        .when_some(mark, |d, mark| d.child(div().flex_none().child(mark)))
        .when(entry.on, |d| d.child(icon("check").size(12.).flex_none().text_color("accent")))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color("text-faint")
                .child(entry.detail.clone()),
        )
        .when_some(entry.status.as_ref(), |d, status| {
            d.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .text_xs()
                    .text_color(status_color(status.kind))
                    .child(status_mark(status))
                    .child(status.label.clone()),
            )
        })
        .when(selected && opens, |d| {
            d.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color("text-faint")
                    .child(format!("{} choose pane", hal_sdk::util::mac_or("⌘↵", "cmd-enter"))),
            )
        })
        .when_some(entry.keys.as_deref(), |d, keys| {
            d.child(
                div()
                    .flex_none()
                    .px(6.)
                    .py(1.)
                    .rounded(4.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .text_xs()
                    .text_color("text-muted")
                    .child(util::pretty_keys(&keys)),
            )
        })
        .when(entry.submenu, |d| {
            d.child(icon("chevron-right").size(13.).flex_none().text_color("text-faint"))
        })
}

fn section_label(label: &str) -> El {
    div().px(12.).pt(6.).pb(2.).text_xs().medium().text_color("text-faint").child(label.to_owned())
}

export_plugin!(Palette);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_with_no_project_says_so_not_its_folder() {
        let thread = |id: &str, cwd: &str| ThreadSummary {
            id: id.into(),
            title: None,
            cwd: cwd.into(),
            status: ThreadStatus::Idle,
            updated_at: 0,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        };
        let projectless: HashSet<String> = ["chat".to_owned()].into_iter().collect();
        assert_eq!(
            thread_detail(&thread("chat", "/data/scratch/0f3c-uuid"), &projectless),
            "No project"
        );
        assert_eq!(thread_detail(&thread("t1", "/Users/me/app"), &projectless), "app");
    }

    fn section(panel: &str, title: &str, icon: &str, plugin_name: &str) -> SettingsSection {
        SettingsSection {
            panel: panel.into(),
            title: title.into(),
            icon: icon.into(),
            plugin_name: plugin_name.into(),
            items: Vec::new(),
        }
    }

    fn joined(group: &str, panel: &str, title: &str, icon: &str) -> (String, ExtensionRef) {
        (
            group.into(),
            ExtensionRef {
                plugin: String::new(),
                plugin_name: String::new(),
                panel: panel.into(),
                title: title.into(),
                icon: icon.into(),
                summary: String::new(),
                order: 0,
            },
        )
    }

    #[test]
    fn a_tagged_workspace_marks_this_device_and_third_computers_only() {
        let own = "b1";
        let mark = |target: Target| mark_of(&target, own);
        // That computer's own threads and panes: unmarked.
        assert_eq!(mark(Target::Thread("remote:b1:t1".into())), None);
        assert_eq!(mark(Target::Open("remote:b1:panel:hal.files/files#ctx={}".into())), None);
        // This device's: "this device".
        assert_eq!(mark(Target::Thread("t1".into())), Some(Mark::ThisDevice));
        assert_eq!(mark(Target::Open("terminal:term-1".into())), Some(Mark::ThisDevice));
        assert_eq!(
            mark(Target::Launch {
                command: Some("hal.browser/new".into()),
                reference: "web:new".into()
            }),
            Some(Mark::ThisDevice)
        );
        // Another computer's: its mark.
        assert_eq!(mark(Target::Thread("remote:c2:t9".into())), Some(Mark::Computer("c2".into())));
        // A new thread in its project, the workspace's computer's or another's.
        let new_in = |project: &str| mark(Target::NewRemoteThread(project.into()));
        assert_eq!(new_in("remote:c2:/w/site"), Some(Mark::Computer("c2".into())));
        assert_eq!(new_in("remote:b1:/w/app"), None);
        // Commands, layouts and settings are this device's everywhere: none.
        assert_eq!(mark(Target::Command("hal.sidebar/new-thread".into())), None);
        assert_eq!(mark(Target::Settings("hal.remote/settings".into())), None);
        assert_eq!(mark(Target::Files), None);
    }

    #[test]
    fn another_computers_launcher_is_never_this_devices_command() {
        let mut all = vec![Entry::new(
            Target::Command("hal.changes/open".into()),
            "Changes".into(),
            String::new(),
            "command",
        )];
        let theirs = CatalogItem {
            plugin: "hal.changes".into(),
            entry: CatalogEntry {
                reference: "remote:b1:hal.changes.pane:new#ctx={}".into(),
                title: "Changes".into(),
                ..Default::default()
            },
        };
        add_catalog_entries(&mut all, vec![theirs], None, &[]);
        assert!(matches!(&all[0].target, Target::Command(_)), "this device's command stays");
        assert!(matches!(
            &all[1].target,
            Target::Launch { command: None, reference } if reference.starts_with("remote:b1:")
        ));
    }

    #[test]
    fn row_children_count_the_headings() {
        // Recent: [heading, r0, r1], Everything else: [heading, e2, e3].
        let recent = [true, true, false, false];
        assert_eq!((0..4).map(|ix| row_child(&recent, ix)).collect::<Vec<_>>(), vec![0, 2, 3, 5]);
        // Nothing recent: no headings.
        assert_eq!(row_child(&[false, false], 1), 1);
    }

    #[test]
    fn settings_entries_group_subsections_under_their_group() {
        let sections = vec![
            section("hal.themes/themes", "Appearance", "palette", "Themes"),
            section("hal.settings/providers", "Providers", "bot", "Settings"),
            section("hal.settings/claude", "Claude", "sparkle", "Settings"),
            section("hal.antigravity/settings", "Old", "", "Antigravity"),
            section("hal.settings/keybindings", "Keybindings", "command", "Settings"),
        ];
        let entries = settings_entries(
            sections,
            vec![
                joined("hal.settings/providers", "hal.settings/claude", "Claude", "sparkle"),
                joined("hal.settings/providers", "hal.antigravity/settings", "Antigravity", "bot"),
                joined("hal.settings/providers", "hal.settings/providers", "Self", ""),
                joined("hal.settings/providers", "missing/panel", "Missing", ""),
            ],
        );
        let titles: Vec<&str> = entries.iter().map(|e| e.look.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Settings › Appearance",
                "Settings › Providers",
                "Settings › Providers › Claude",
                "Settings › Providers › Antigravity",
                "Settings › Keybindings",
            ]
        );
        // Subsections take their extension title and icon, and keep their panel target.
        assert_eq!(entries[3].look.icon, "bot");
        assert_eq!(entries[3].target.key(), "settings:hal.antigravity/settings");
        assert!(entries[3].target.is("settings:hal.antigravity/settings"));
        assert!(!entries[3].target.opens_in_pane());
        // Plugin names that differ from the section title become search keywords.
        assert_eq!(entries[0].keywords, "Themes");
        assert!(entries[1].keywords.is_empty());
        assert!(entries[3].keywords.is_empty());
    }

    #[test]
    fn settings_entries_keep_grouping_one_level_deep() {
        let sections = vec![
            section("a/p", "A", "", "A"),
            section("b/p", "B", "", "B"),
            section("c/p", "C", "", "C"),
        ];
        let entries = settings_entries(
            sections,
            vec![joined("a/p", "b/p", "B", ""), joined("b/p", "c/p", "C", "")],
        );
        let titles: Vec<&str> = entries.iter().map(|e| e.look.title.as_str()).collect();
        assert_eq!(titles, ["Settings › A", "Settings › B", "Settings › B › C"]);
        assert_eq!(entries[0].look.icon, "sliders");
    }

    #[test]
    fn settings_entries_index_item_keywords_for_palette_search() {
        let mut remote = section("hal.remote/settings", "Remote", "globe", "Remote");
        remote.items = vec![
            SettingsItem {
                id: "remote".into(),
                title: "Remote access".into(),
                keywords: "remote mobile phone computer pair device tailscale local network lan access"
                    .into(),
            },
            SettingsItem {
                id: "devices".into(),
                title: "Devices that connect here".into(),
                keywords: "remote mobile phone computer pair device qr devices revoke forget panels tailscale"
                    .into(),
            },
            SettingsItem {
                id: "computers".into(),
                title: "Computers this device connects to".into(),
                keywords: "remote computer computers server linux headless tailscale paired device mobile phone"
                    .into(),
            },
            SettingsItem {
                id: "add-computer".into(),
                title: "Add a computer".into(),
                keywords: "remote add computer pair link connect server device tailscale".into(),
            },
        ];
        let entries = settings_entries(vec![remote], Vec::new());
        assert_eq!(entries.len(), 1);
        assert!(entries[0].keywords.is_empty());
        let mut haystack = String::new();
        for query in [
            "remote",
            "mobile",
            "phone",
            "computer",
            "pair",
            "device",
            "Tailscale",
            "settings phone",
            "tail",
        ] {
            assert!(
                entry_match_score(query, &entries[0], &mut haystack).is_some(),
                "expected ⌘K query {query:?} to match Settings › Remote"
            );
        }
        for unrelated in ["theme", "font", "git", "model", "codex", "tasks", "usage", "term"] {
            assert!(
                entry_match_score(unrelated, &entries[0], &mut haystack).is_none(),
                "expected unrelated ⌘K query {unrelated:?} NOT to match Settings › Remote"
            );
        }
        // A typo-tier fuzzy hit on the title (negative score) must not shadow
        // an exact keyword hit (positive score): "zremote" has no 'z' in
        // "Settings › Remote" and only matches via the typo tier (dropping 'z').
        let mut with_typo_overlap = entries;
        let typo_only = util::fuzzy_score("zremote", "Settings › Remote ").unwrap();
        assert!(typo_only < 0, "expected typo-tier score, got {typo_only}");
        with_typo_overlap[0].exact_keywords.push("zremote".into());
        let combined = entry_match_score("zremote", &with_typo_overlap[0], &mut haystack).unwrap();
        assert!(combined > 0, "expected exact keyword hit to beat typo-tier hit, got {combined}");
    }

    #[test]
    fn open_file_shows_the_files_tab() {
        let target = Target::Files;
        assert_eq!(target.key(), "command:hal.palette/open-file");
        assert!(target.is("command:hal.palette/open-file"));
        assert!(!target.opens_in_pane());
        assert!(target.pane_reference().is_none());
        assert!(!target.is_file());
        // It lists itself under Commands, beside the rest.
        assert_eq!(target.scope(), scopes::COMMANDS);
    }

    #[test]
    fn entries_go_in_their_tabs() {
        let entry = |target| Entry::new(target, String::new(), String::new(), "x");
        assert_eq!(entry(Target::Thread("t1".into())).scope, scopes::THREADS);
        assert_eq!(entry(Target::Command(NEW_THREAD_COMMAND.into())).scope, scopes::THREADS);
        assert_eq!(entry(Target::Command("hal.git/pull".into())).scope, scopes::COMMANDS);
        assert_eq!(entry(Target::Layout("hal.layouts/tiling".into())).scope, scopes::COMMANDS);
        assert_eq!(entry(Target::Settings("hal.themes/themes".into())).scope, scopes::SETTINGS);
        assert_eq!(entry(Target::NewRemoteThread("remote:a:/p".into())).scope, scopes::THREADS);
        // Catalog entries by kind, else by the plugin that listed them.
        let open = |r: &str| entry(Target::Open(r.into()));
        assert_eq!(open("terminal:t1").listed_by("hal.terminal").scope, scopes::TERMINALS);
        assert_eq!(open("file:/a.rs").listed_by("hal.viewer").scope, scopes::FILES);
        assert_eq!(open("hal.browser:1").listed_by("hal.browser").scope, "hal.browser");
        let launch = entry(Target::Launch { command: None, reference: "hal.browser:new".into() });
        assert_eq!(launch.listed_by("hal.browser").scope, "hal.browser");
    }

    #[test]
    fn file_rows_show_name_and_folder_in_the_project() {
        let inside = file_entry("/repo/src/lib.rs", true, Some("/repo"));
        assert_eq!((inside.look.title.as_str(), inside.look.detail.as_str()), ("lib.rs", "src"));
        assert!(inside.recent);
        assert_eq!(inside.target.key(), "file:/repo/src/lib.rs");
        let outside = file_entry("/other/open.rs", false, Some("/repo"));
        assert_eq!(outside.look.detail, "/other");
    }

    /// What the host says a thread is doing, with `status`.
    fn state(kind: StatusKind, label: &str) -> host::ThreadState {
        host::ThreadState {
            status: Some(EntryStatus { kind, label: label.into() }),
            running: kind == StatusKind::Working,
            waiting: None,
            idle_unseen: false,
            subthreads_working: 0,
            subthreads_waiting: None,
        }
    }

    #[test]
    fn device_chips_open_on_the_workspaces_device_until_one_is_picked() {
        const MAC_BOOK: &str = "0123456789abcdef";
        let servers = vec![host::RemoteServer {
            id: MAC_BOOK.into(),
            name: "Ada's MacBook Pro".into(),
            state: host::RemoteServerState::Connected,
            initials: None,
            synced: true,
        }];
        let mut palette = Palette::default();
        // A workspace here: This Mac.
        assert_eq!(palette.device_now(&servers), Device::ThisMac);
        // One about the computer's project: that computer.
        palette.home = Device::Computer(MAC_BOOK.into());
        assert_eq!(palette.device_now(&servers), Device::Computer(MAC_BOOK.into()));
        // A chip picked wins, and ⌘] goes on from it.
        palette.device = Some(Device::All);
        assert_eq!(palette.device_now(&servers), Device::All);
        let chips = devices::devices(&servers);
        assert_eq!(devices::step(&chips, &palette.device_now(&servers), false), Device::ThisMac);
        // No computer paired: no chips, everything listed as before.
        palette.device = Some(Device::ThisMac);
        assert_eq!(palette.device_now(&[]), Device::All);
    }

    #[test]
    fn remote_threads_join_palette_with_server_and_status() {
        let servers = vec![
            host::RemoteServer {
                id: "0123456789abcdef".into(),
                name: "Linux box".into(),
                state: host::RemoteServerState::Connected,
                initials: None,
                synced: true,
            },
            host::RemoteServer {
                id: "fedcba9876543210".into(),
                name: "Office Mac".into(),
                state: host::RemoteServerState::Offline,
                initials: None,
                synced: false,
            },
        ];
        let shares = vec![
            (
                "0123456789abcdef".into(),
                host::RemoteShare {
                    synced: true,
                    projects: vec![host::RemoteProject {
                        id: "remote:0123456789abcdef:/srv/api".into(),
                        path: "/srv/api".into(),
                        name: "api".into(),
                        threads: vec!["remote:0123456789abcdef:t1".into()],
                        git: Some(true),
                    }],
                    threads: vec![host::RemoteThread {
                        summary: ThreadSummary {
                            id: "remote:0123456789abcdef:t1".into(),
                            title: Some("Deploy service".into()),
                            cwd: "remote:0123456789abcdef:/srv/api".into(),
                            status: ThreadStatus::Running,
                            updated_at: 200,
                            needs_input: false,
                            pending_question: false,
                            plugin_source: None,
                            parent: None,
                            background: false,
                        },
                        server: "0123456789abcdef".into(),
                        project: "remote:0123456789abcdef:/srv/api".into(),
                        path: "/srv/api".into(),
                        branch: None,
                        worktree_status: None,
                        unseen: false,
                    }],
                },
            ),
            (
                "fedcba9876543210".into(),
                host::RemoteShare {
                    synced: false,
                    projects: vec![host::RemoteProject {
                        id: "remote:fedcba9876543210:/work/ui".into(),
                        path: "/work/ui".into(),
                        name: "ui".into(),
                        threads: vec!["remote:fedcba9876543210:t2".into()],
                        git: None,
                    }],
                    threads: vec![host::RemoteThread {
                        summary: ThreadSummary {
                            id: "remote:fedcba9876543210:t2".into(),
                            title: Some("Polish sidebar".into()),
                            cwd: "remote:fedcba9876543210:/work/ui".into(),
                            status: ThreadStatus::Idle,
                            updated_at: 100,
                            needs_input: true,
                            pending_question: false,
                            plugin_source: None,
                            parent: None,
                            background: false,
                        },
                        server: "fedcba9876543210".into(),
                        project: "remote:fedcba9876543210:/work/ui".into(),
                        path: "/work/ui".into(),
                        branch: None,
                        worktree_status: None,
                        unseen: false,
                    }],
                },
            ),
        ];
        // The host knows the fresh computer's thread; the offline one's has
        // no status until it's back.
        let activity = std::collections::HashMap::from([(
            "remote:0123456789abcdef:t1".to_owned(),
            state(StatusKind::Working, "Working"),
        )]);
        let entries = remote_thread_entries(&servers, &[], &shares, &activity);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].look.title, "Deploy service");
        assert_eq!(entries[0].look.detail, "Linux box · api");
        assert_eq!(entries[0].look.icon, "cpu");
        assert_eq!(entries[0].look.status.as_ref().map(|s| s.kind), Some(StatusKind::Working));
        assert_eq!(entries[0].target.key(), "thread:remote:0123456789abcdef:t1");

        assert_eq!(entries[1].look.title, "Polish sidebar");
        assert_eq!(entries[1].look.detail, "Office Mac · ui · Offline");
        assert!(entries[1].look.status.is_none());

        let unknown_computer = host::RemoteComputer {
            id: "fedcba9876543210".into(),
            name: "Office Mac".into(),
            initials: None,
            state: host::RemoteComputerState::Offline,
            pairing: false,
            digits: None,
            confirmed: false,
            note: None,
            retrying: true,
            unknown: true,
            projects: 1,
            threads: 1,
            paired_at: None,
            last_connected: None,
        };
        let entries_unknown = remote_thread_entries(
            &servers,
            std::slice::from_ref(&unknown_computer),
            &shares,
            &activity,
        );
        assert_eq!(entries_unknown[1].look.detail, "Office Mac · ui · Not recognised");

        let new_entries = remote_project_entries(&servers, &[], &shares);
        assert_eq!(new_entries.len(), 2);
        assert_eq!(new_entries[0].look.title, "New thread in api");
        assert_eq!(new_entries[0].look.detail, "Linux box");
        assert_eq!(new_entries[1].look.title, "New thread in ui");
        assert_eq!(new_entries[1].look.detail, "Office Mac · Offline");

        // Unrecognised computers are excluded from "New thread in …".
        let filtered = remote_project_entries(&servers, &[unknown_computer], &shares);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].look.title, "New thread in api");
    }

    #[test]
    fn open_with_current_keeps_focused_place_and_falls_back_to_workspace_thread() {
        let local_thread = workspace::Here::Thread("t1".into());
        // Focused file, terminal, or conversation always wins over workspace thread.
        assert_eq!(
            resolve_current(Some("file:/repo/src/lib.rs".into()), &local_thread).as_deref(),
            Some("file:/repo/src/lib.rs")
        );
        assert_eq!(
            resolve_current(Some("terminal:term-1".into()), &local_thread).as_deref(),
            Some("terminal:term-1")
        );
        assert_eq!(
            resolve_current(Some("thread:t2".into()), &local_thread).as_deref(),
            Some("thread:t2")
        );

        // When focus is in a panel (None), falls back to the workspace's thread.
        assert_eq!(resolve_current(None, &local_thread).as_deref(), Some("thread:t1"));

        // Remote thread in workspace is preserved as the current place.
        let remote_thread = workspace::Here::Thread("remote:srv1:r1".into());
        assert_eq!(resolve_current(None, &remote_thread).as_deref(), Some("thread:remote:srv1:r1"));

        // Project-tagged or empty workspaces return None rather than leaking
        // another workspace's active thread.
        assert_eq!(resolve_current(None, &workspace::Here::Project("/repo".into())), None);
        assert_eq!(resolve_current(None, &workspace::Here::Nothing), None);
    }

    #[test]
    fn active_cwd_uses_workspace_folder_and_excludes_remote() {
        let wt_thread = workspace::Here::Thread("t-wt".into());
        assert_eq!(
            resolve_active_cwd(&wt_thread, |_| Some("/repo/.hal/worktrees/feat".into())).as_deref(),
            Some("/repo/.hal/worktrees/feat")
        );

        let local_project = workspace::Here::Project("/repo".into());
        assert_eq!(
            resolve_active_cwd(&local_project, |_| Some("/repo".into())).as_deref(),
            Some("/repo")
        );

        let remote_thread = workspace::Here::Thread("remote:srv1:r1".into());
        assert_eq!(
            resolve_active_cwd(&remote_thread, |_| unreachable!("remote has no local folder")),
            None
        );

        let remote_project = workspace::Here::Project("remote:srv1:/srv/app".into());
        assert_eq!(
            resolve_active_cwd(&remote_project, |_| unreachable!("remote has no local folder")),
            None
        );

        assert_eq!(resolve_active_cwd(&workspace::Here::Nothing, |_| None), None);
    }

    #[test]
    fn open_cache_skips_reloads_on_arrow_keys_and_invalidates_on_events_and_close() {
        let mut p = Palette {
            open: true,
            scope: scopes::ALL.to_owned(),
            stale: true,
            ..Palette::default()
        };
        let mut loads = 0usize;
        let sample_cache = || {
            let entries: Vec<Entry> = (0..10)
                .map(|i| {
                    Entry::new(
                        Target::Command(format!("cmd-{i}")),
                        format!("Command {i}"),
                        String::new(),
                        "terminal",
                    )
                })
                .collect();
            EntryCache {
                all: entries,
                live: Vec::new(),
                tabs: scopes::tabs([scopes::COMMANDS]),
                recent: Vec::new(),
            }
        };

        // Initial render loads once.
        p.prepare_render();
        p.fill_with(
            None,
            |_| {
                loads += 1;
                sample_cache()
            },
            |_, _, _| unreachable!(),
        );
        assert_eq!(loads, 1);
        assert_eq!(p.shown.len(), 10);

        // 100 Up/Down arrow presses set `reuse_entries` and re-render without reloading.
        for step in 0..100 {
            p.selected = step % p.shown.len();
            p.reuse_entries = true;
            p.prepare_render();
            p.fill_with(
                None,
                |_| {
                    loads += 1;
                    sample_cache()
                },
                |_, _, _| unreachable!(),
            );
        }
        assert_eq!(loads, 1);

        // A render with no preceding own UI event (e.g. a topic-only bump such as
        // an auto-title, status mark, or remote sync) invalidates and reloads.
        p.prepare_render();
        assert!(p.entry_cache.is_none());
        p.fill_with(
            None,
            |_| {
                loads += 1;
                sample_cache()
            },
            |_, _, _| unreachable!(),
        );
        assert_eq!(loads, 2);

        // Host events also invalidate the entry cache while open.
        for event in [
            HostEvent::CatalogChanged,
            HostEvent::PluginsChanged,
            HostEvent::ThreadCreated("t1".into()),
            HostEvent::KeybindingsChanged,
            HostEvent::ChannelChanged(hal_sdk::remote::SERVERS_CHANNEL.into()),
        ] {
            p.on_host_event(event);
            assert!(p.entry_cache.is_none());
            assert!(p.shown_looks.is_none());
            assert!(p.stale);
            p.reuse_entries = true;
            p.prepare_render();
            p.fill_with(
                None,
                |_| {
                    loads += 1;
                    sample_cache()
                },
                |_, _, _| unreachable!(),
            );
        }
        assert_eq!(loads, 7);

        // Clearing caches (as close does) drops entry_cache, computers, and shown_looks.
        p.clear_caches();
        assert!(p.entry_cache.is_none());
        assert!(p.computers.is_none());
        assert!(p.shown_looks.is_none());
    }

    #[test]
    fn files_tab_skips_every_entry_and_scopes_topic_files() {
        let mut p = Palette {
            open: true,
            scope: scopes::FILES.to_owned(),
            stale: true,
            ..Palette::default()
        };
        let mut file_loads = 0usize;
        p.fill_with(
            Some("/repo"),
            |_| panic!("every_entry must not run on Files tab"),
            |_, _, _| {
                file_loads += 1;
                (vec![file_entry("/repo/src/lib.rs", false, Some("/repo"))], None)
            },
        );
        assert_eq!(file_loads, 1);
        assert_eq!(p.shown.len(), 1);

        assert!(!palette_interests(false).into_iter().any(|i| i.topic == Topic::Files));
        assert!(palette_interests(true).into_iter().any(|i| i.topic == Topic::Files));
    }
}
