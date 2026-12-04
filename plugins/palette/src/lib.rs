//! The ⌘K command palette: every plugin's commands, threads, and layouts in
//! one fuzzy list, with nested modes for focused searches (like Open file…).
//! Plugins contribute entries just by declaring commands.
//!
//! Where you are comes first, then the threads being worked on (running,
//! waiting for you, or started lately), then what you used last: the
//! threads, open files, terminals and panels you've been in and the commands
//! and layouts you ran from here. "Last" is the host's list (`host::recent`),
//! which the tiling layout's pane picker uses too, so both agree.

use std::borrow::Cow;

use hal_sdk::{
    interests::{self, Interest, Topic},
    workspace, *,
};

const INPUT: &str = "palette";
/// The box of rows (it scrolls).
const ROWS: &str = "palette-rows";
/// Rows shown at most.
const MAX_ROWS: usize = 60;
/// Candidates requested from `host::search_files` while searching in file mode.
const FILE_SEARCH_LIMIT: u32 = 120;

const OPEN_COMMAND: &str = "hal.palette/open";
const OPEN_FILE_COMMAND: &str = "hal.palette/open-file";

/// A nested sub-mode inside the ⌘K palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Search files in the active project, plus recent and open files.
    Files,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Files => "Open file",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Mode::Files => "file",
        }
    }

    fn command_id(self) -> &'static str {
        match self {
            Mode::Files => OPEN_FILE_COMMAND,
        }
    }

    fn placeholder(self, cwd: Option<&str>) -> String {
        match self {
            Mode::Files => match cwd.and_then(folder_name) {
                Some(name) => format!("Search files in {name}…"),
                None => "Search files…".into(),
            },
        }
    }

    fn rest_section_label(self) -> &'static str {
        match self {
            Mode::Files => "Files",
        }
    }
}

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

#[derive(Default)]
struct Palette {
    query: String,
    selected: usize,
    /// Stack of active sub-modes (empty = root palette).
    modes: Vec<Mode>,
    /// Opened directly into a sub-mode via its command shortcut, so Esc closes
    /// the palette rather than stepping back to root.
    direct: bool,
    /// Where you were when the palette opened (what had focus, else the
    /// workspace's thread): listed first, with its status.
    current: Option<String>,
    /// The current workspace's local folder snapshotted in `open_with`, used by
    /// `Mode::Files` (`Open file…`) so `render` doesn't re-query workspace
    /// context or need `Topic::Views`.
    cwd: Option<String>,
    /// What each row drawn last does, and whether it's in "Recent": keys
    /// and clicks act on what's on screen without building the list again.
    shown: Vec<Target>,
    shown_recent: Vec<bool>,
    /// The query changed since `shown` was filled (no render yet).
    stale: bool,
}

#[derive(Clone)]
enum Target {
    Command(String),
    /// Enter a nested palette mode in place instead of closing the modal.
    Mode(Mode),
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
            Target::Mode(mode) => format!("command:{}", mode.command_id()),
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
            | Target::Mode(_)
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
            Target::Mode(_)
            | Target::Layout(_)
            | Target::Settings(_)
            | Target::NewRemoteThread(_) => false,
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
            Target::Mode(mode) => key.strip_prefix("command:") == Some(mode.command_id()),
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

/// What a row shows.
struct Look {
    title: String,
    detail: String,
    keys: Option<String>,
    icon: Cow<'static, str>,
    status: Option<EntryStatus>,
    /// A command that's on now (`host::set_command_state`): ticked.
    on: bool,
    /// Enters a nested sub-mode instead of closing ⌘K.
    submenu: bool,
}

struct Entry {
    look: Look,
    target: Target,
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
        Entry {
            look: Look {
                title,
                detail,
                keys: None,
                icon: icon.into(),
                status: None,
                on: false,
                submenu: false,
            },
            target,
            recent: false,
            keywords: String::new(),
            exact_keywords: Vec::new(),
        }
    }
}

impl Palette {
    fn mode(&self) -> Option<Mode> {
        self.modes.last().copied()
    }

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

    fn entries(&self, cwd: Option<&str>) -> Vec<Entry> {
        match self.mode() {
            None => self.root_entries(),
            Some(Mode::Files) => self.file_entries(cwd),
        }
    }

    fn root_entries(&self) -> Vec<Entry> {
        let recent = host::recent();
        let current = self.current.as_deref();
        let mut all = Vec::new();
        for command in host::commands() {
            if command.id == OPEN_COMMAND {
                continue;
            }
            if command.id == OPEN_FILE_COMMAND {
                let mut entry = Entry::new(
                    Target::Mode(Mode::Files),
                    command.title,
                    "Search project files".into(),
                    Mode::Files.icon(),
                );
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
                "command",
            );
            entry.look.keys = command.keys;
            entry.look.on = command.on == Some(true);
            entry.keywords = command.keywords.join(" ");
            all.push(entry);
        }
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
        let mut statuses: Vec<(String, EntryStatus)> = thread_items
            .into_iter()
            .filter_map(|i| {
                let id = i.entry.reference.strip_prefix("thread:")?.to_owned();
                Some((id, i.entry.status?))
            })
            .collect();
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        // Threads being worked on, listed right after where you are.
        let live = util::live_threads(&threads, host::now());
        for thread in threads {
            let project = thread.cwd.rsplit('/').next().unwrap_or_default().to_owned();
            let status = statuses
                .iter()
                .position(|(id, _)| *id == thread.id)
                .map(|ix| statuses.swap_remove(ix).1);
            let title = thread.title.unwrap_or_else(|| "New thread".into());
            let mut entry = Entry::new(Target::Thread(thread.id), title, project, "message");
            entry.look.status = status;
            all.push(entry);
        }
        // Remote threads from paired computers: findable by title, project,
        // or computer name, and openable in a pane (or placed with ⌘Enter).
        let servers = host::remote_servers();
        if !servers.is_empty() {
            let computers = host::remote_computers();
            let shares: Vec<(String, host::RemoteShare)> = servers
                .iter()
                .filter_map(|s| Some((s.id.clone(), host::remote_threads(&s.id)?)))
                .collect();
            all.extend(remote_thread_entries(&servers, &computers, &shares));
            all.extend(remote_project_entries(&servers, &computers, &shares));
        }
        // Everything else a pane can show. Parts of a conversation pane
        // aren't worth opening on their own, and files only appear in root ⌘K
        // when they're recent (project-wide file search lives in Open file…).
        for item in others {
            let Some(r) = Ref::parse(&item.entry.reference) else { continue };
            if r.kind == Ref::PANEL
                && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer")
            {
                continue;
            }
            let CatalogEntry { reference, title, icon, detail, status, keywords, .. } = item.entry;
            if r.kind == Ref::FILE
                && util::recency_by(current == Some(reference.as_str()), &recent, |k| {
                    k == reference
                })
                .is_none()
            {
                continue;
            }
            let keywords = keywords.join(" ");
            let icon: Cow<'static, str> = icon.map_or(Cow::Borrowed("layout"), Cow::Owned);
            // A launcher (`<kind>:new`, "New web page"): listed as itself, or
            // as its plugin's command of the same title, which keeps its keys.
            if r.id == "new" {
                let prefix = format!("{}/", item.plugin);
                let command = all.iter_mut().find(|e| {
                    matches!(&e.target, Target::Command(id) if id.starts_with(&prefix))
                        && e.look.title == title
                });
                match command {
                    Some(entry) => {
                        let Target::Command(id) = &entry.target else { continue };
                        entry.target = Target::Launch { command: Some(id.clone()), reference };
                        entry.look.icon = icon;
                        if !keywords.is_empty() {
                            entry.keywords.push(' ');
                            entry.keywords.push_str(&keywords);
                        }
                    }
                    None => {
                        let target = Target::Launch { command: None, reference };
                        let mut entry = Entry::new(target, title, detail.unwrap_or_default(), icon);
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
            );
            entry.look.status = status;
            entry.keywords = keywords;
            all.push(entry);
        }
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
        // How recently each entry was used: where you are is 0, then the
        // host's list in order (as the tiling layout's pane picker ranks).
        let visited = |e: &Entry| {
            util::recency_by(current.is_some_and(|c| e.target.is(c)), &recent, |k| e.target.is(k))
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

    fn file_entries(&self, cwd: Option<&str>) -> Vec<Entry> {
        let query = self.query.trim();
        let recent = host::recent();
        let open_files: Vec<String> = host::catalog()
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
        build_file_entries(
            query,
            cwd,
            self.current.as_deref(),
            &recent,
            &open_files,
            &project_files,
        )
    }

    fn open_root(&mut self) {
        self.open_with(None, false);
    }

    fn open_in_mode(&mut self, mode: Mode) {
        self.open_with(Some(mode), true);
    }

    fn open_with(&mut self, mode: Option<Mode>, direct: bool) {
        // Where you are: what has focus, or the current workspace's thread when
        // focus is in a panel such as the sidebar (falling back to the active
        // thread only when the layout has no workspaces). Also snapshot the
        // workspace's local folder once while opening (the palette is modal so
        // the workspace cannot change while it stays open).
        let here = workspace::here().or_active_thread();
        self.current = resolve_current(Self::focused_place(), &here);
        self.cwd = resolve_active_cwd(&here, workspace::Here::folder);
        self.modes.clear();
        if let Some(m) = mode {
            self.modes.push(m);
        }
        self.direct = direct;
        self.query.clear();
        self.selected = 0;
        self.stale = true;
        host::open_modal("hal.palette/palette", "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the modal has rendered.
        host::set_timer(30, "focus");
    }

    fn enter_mode(&mut self, mode: Mode) {
        self.modes.push(mode);
        self.query.clear();
        self.selected = 0;
        self.stale = true;
        host::set_input_text(INPUT, "");
        host::scroll_to_child(ROWS, 0);
        host::focus_input(INPUT);
    }

    fn pop_mode(&mut self) {
        if self.modes.pop().is_none() {
            return;
        }
        self.direct = false;
        self.query.clear();
        self.selected = 0;
        self.stale = true;
        host::set_input_text(INPUT, "");
        host::scroll_to_child(ROWS, 0);
        host::focus_input(INPUT);
    }

    /// The rows to show, at most [`MAX_ROWS`], each with whether it's in
    /// "Recent". Remembers what each one does in `shown`.
    fn fill(&mut self, cwd: Option<&str>) -> Vec<(Look, bool)> {
        let entries = self.entries(cwd);
        self.shown.clear();
        self.shown_recent.clear();
        self.stale = false;
        entries
            .into_iter()
            .take(MAX_ROWS)
            .map(|Entry { look, target, recent, .. }| {
                self.shown.push(target);
                self.shown_recent.push(recent);
                (look, recent)
            })
            .collect()
    }

    /// Run row `ix`: as drawn last, or for what's typed now if that's newer.
    /// `choose` (⌘Enter, ⌘-click) opens a thread or catalog entry, or New
    /// thread's new thread, in a new pane the user places with ⌘P's ghost;
    /// other commands and layouts run as usual.
    fn run(&mut self, ix: usize, choose: bool) {
        if self.stale {
            let cwd = self.mode().and_then(|_| self.cwd.clone());
            self.fill(cwd.as_deref());
        }
        let Some(target) = self.shown.get(ix).cloned() else { return };
        let key = target.key();
        if !matches!(target, Target::NewRemoteThread(_)) {
            host::visit(&key);
        }
        match target {
            Target::Mode(mode) => self.enter_mode(mode),
            target => {
                host::close_modal();
                // The same rule as the ⌘↵ hint's.
                if let Some(reference) = choose.then(|| target.pane_reference()).flatten() {
                    host::open_choosing(&reference);
                    return;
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
                    Target::Mode(_) => unreachable!(),
                }
            }
        }
    }
}

impl Plugin for Palette {
    fn manifest(&self) -> Manifest {
        manifest("hal.palette", "Command palette")
            .description(
                "⌘K: run any plugin's commands, jump to threads, open files, switch layouts",
            )
            .window("palette", "Command palette", WindowSize::Compact)
            .command("open", "Command palette", Some("cmd-k"))
            .command("open-file", "Open file…", None)
            .command_keywords("open-file", &["file", "files", "find", "search", "quick open"])
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // What the list is made of: threads and the active one (`threads`),
        // their statuses, other panes and what was used last (`catalog`),
        // commands with their keys (`keybindings` and `plugins`), and the
        // layouts and window panels (`plugins`).
        interests::subscribe(&[
            Interest::all(Topic::Threads),
            Interest::all(Topic::Catalog),
            Interest::all(Topic::Keybindings),
            // Files matching what's typed in Open file… (`search_files`).
            Interest::all(Topic::Files),
            Interest::all(Topic::Plugins),
            // Paired computers' lists and states (`remote_computers` reads `Settings`).
            Interest::all(Topic::Settings),
            Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]),
        ]);
        // The list the palette kept itself: hand it to the host, oldest first
        // so the latest ends up in front.
        if let Some(old) = util::restore::<Vec<String>>(host::kv_get(OLD_RECENT_KEY)) {
            for key in old.iter().rev() {
                host::visit(key);
            }
            host::kv_set(OLD_RECENT_KEY, None);
        }
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        let mode = self.mode();
        let cwd = mode.and_then(|_| self.cwd.clone());
        let looks = self.fill(cwd.as_deref());
        self.selected = self.selected.min(looks.len().saturating_sub(1));
        let rest_label = mode.map_or("Everything else", Mode::rest_section_label);
        // Two section headings at most.
        let mut rows = Vec::with_capacity(looks.len() + 2);
        let mut in_recent = false;
        for (ix, (look, recent)) in looks.into_iter().enumerate() {
            if recent && ix == 0 {
                rows.push(section_label("Recent"));
                in_recent = true;
            } else if in_recent && !recent {
                rows.push(section_label(rest_label));
                in_recent = false;
            }
            let opens = self.shown.get(ix).is_some_and(Target::opens_in_pane);
            rows.push(row(ix, look, ix == self.selected, opens));
        }
        if rows.is_empty() {
            let empty = match (mode, self.query.trim().is_empty()) {
                (Some(Mode::Files), true) => "No files in this project",
                (Some(Mode::Files), false) => "No matching files",
                (None, _) => "No matching results",
            };
            rows.push(div().px(12.).py(16.).text_sm().text_color("text-faint").child(empty));
        }
        let placeholder = match mode {
            Some(m) => m.placeholder(cwd.as_deref()),
            None => "Run a command, open a thread, switch layout…".into(),
        };
        let mut intercept = vec!["up", "down", "enter", "cmd-enter", "escape", "ctrl-n", "ctrl-p"];
        if mode.is_some() && self.query.is_empty() {
            intercept.push("backspace");
        }
        // The host draws the card (a compact window); this caps its height.
        div()
            .w_full()
            .max_h(480.)
            .flex_col()
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .px(16.)
                    .py(12.)
                    .border_b(1.)
                    .border_color("border")
                    .child(icon("search").size(16.).text_color("text-faint"))
                    .when_some(mode, |d, m| {
                        d.child(
                            div()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(5.)
                                .px(8.)
                                .py(3.)
                                .rounded(6.)
                                .bg("accent-soft")
                                .text_xs()
                                .medium()
                                .text_color("accent")
                                .hover(|s| s.bg("surface-hover"))
                                .on_click("pop-mode")
                                .child(icon(m.icon()).size(12.).text_color("accent"))
                                .child(m.label())
                                .child(icon("x").size(11.).text_color("text-muted")),
                        )
                    })
                    .child(
                        div().flex_1().text_base().child(
                            text_input(INPUT, &placeholder).intercept(&intercept).max_lines(1),
                        ),
                    ),
            )
            .child(div().id(ROWS).flex_1().min_h_0().scroll_y().p(6.).flex_col().children(rows))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open_root(),
            UiEvent::Command(c) if c == "open-file" => self.open_in_mode(Mode::Files),
            UiEvent::Timer(t) if t == "focus" => host::focus_input(INPUT),
            UiEvent::InputChanged(state) => {
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                    self.stale = true;
                    host::scroll_to_child(ROWS, 0);
                }
            }
            UiEvent::InputKey((_, key)) => match key.as_str() {
                "up" | "ctrl-p" | "down" | "ctrl-n" => {
                    self.selected = match key.as_str() {
                        "up" | "ctrl-p" => self.selected.saturating_sub(1),
                        _ => (self.selected + 1).min(self.shown.len().saturating_sub(1)),
                    };
                    host::scroll_to_child(ROWS, row_child(&self.shown_recent, self.selected));
                }
                "escape" => {
                    if !self.direct && !self.modes.is_empty() {
                        self.pop_mode();
                    } else {
                        host::close_modal();
                    }
                }
                "backspace" if !self.modes.is_empty() && self.query.is_empty() => {
                    self.pop_mode();
                }
                "enter" => self.run(self.selected, false),
                "cmd-enter" => self.run(self.selected, true),
                _ => {}
            },
            UiEvent::InputSubmit(_) => self.run(self.selected, false),
            UiEvent::Action(a) if a == "pop-mode" => self.pop_mode(),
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

/// Build ⌘K entries for remote threads shared by paired computers.
fn remote_thread_entries(
    servers: &[host::RemoteServer],
    computers: &[host::RemoteComputer],
    shares: &[(String, host::RemoteShare)],
) -> Vec<Entry> {
    let mut out = Vec::new();
    for server in servers {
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
            let mut parts: Vec<&str> = vec![server.name.as_str()];
            if !project.is_empty() {
                parts.push(project);
            }
            if let Some(suffix) = state_suffix {
                parts.push(suffix);
            }
            let detail = parts.join(" · ");
            let title = rt.summary.title.clone().unwrap_or_else(|| "New thread".into());
            let mut entry = Entry::new(Target::Thread(rt.summary.id.clone()), title, detail, "cpu");
            entry.look.status = if rt.summary.needs_input {
                Some(EntryStatus {
                    kind: if rt.summary.pending_question {
                        StatusKind::Question
                    } else {
                        StatusKind::Attention
                    },
                    label: "Waiting for you".into(),
                })
            } else if rt.summary.status == ThreadStatus::Running {
                Some(EntryStatus { kind: StatusKind::Working, label: "Working".into() })
            } else {
                None
            };
            entry.keywords = format!("{} {} remote", server.name, project);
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
    for server in servers {
        let unknown = computers.iter().any(|c| c.id == server.id && c.unknown);
        if server.state == host::RemoteServerState::Unpaired || unknown {
            continue;
        }
        let Some((_, share)) = shares.iter().find(|(id, _)| *id == server.id) else { continue };
        let state_suffix = (!(server.state == host::RemoteServerState::Connected && server.synced))
            .then(|| hal_sdk::remote::state_label(server, false));
        let detail = match state_suffix {
            Some(suffix) => format!("{} · {suffix}", server.name),
            None => server.name.clone(),
        };
        for project in &share.projects {
            let mut entry = Entry::new(
                Target::NewRemoteThread(project.id.clone()),
                format!("New thread in {}", project.name),
                detail.clone(),
                "plus",
            );
            entry.keywords = format!("new thread {} {} remote", project.name, server.name);
            out.push(entry);
        }
    }
    out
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

fn strip_cwd<'a>(path: &'a str, cwd: &str) -> Option<&'a str> {
    let base = cwd.trim_end_matches('/');
    let rest = path.strip_prefix(base)?;
    rest.strip_prefix('/').filter(|s| !s.is_empty())
}

fn file_entry(path: &str, cwd: Option<&str>) -> Entry {
    let reference = Ref::file(path).as_string();
    let display = cwd.and_then(|c| strip_cwd(path, c)).unwrap_or(path);
    let (dir, name) = display.rsplit_once('/').unwrap_or(("", display));
    Entry::new(Target::Open(reference), name.to_owned(), dir.to_owned(), "file")
}

/// Rank a file candidate in Open file… mode: filename matches get a clean edge
/// over directory-only matches, shorter paths break ties, and recently visited
/// files float above otherwise equal matches (e.g. many `lib.rs` files).
fn file_search_score(
    query: &str,
    display_path: &str,
    name: &str,
    recency: Option<usize>,
) -> Option<i32> {
    let name_score = util::fuzzy_score(query, name);
    let path_score = util::fuzzy_score(query, display_path);
    let path_len = i32::try_from(display_path.len()).unwrap_or(i32::MAX);
    let base = match (name_score, path_score) {
        (Some(ns), Some(ps)) => ns.saturating_add(400).max(ps).saturating_sub(path_len),
        (Some(ns), None) => ns.saturating_add(400).saturating_sub(path_len),
        (None, Some(ps)) => ps,
        (None, None) => return None,
    };
    Some(base.saturating_add(util::recency_bonus(recency)))
}

/// Build the Open file… list from recent/open files and `project_files`
/// (relative paths from `host::search_files`).
fn build_file_entries(
    query: &str,
    cwd: Option<&str>,
    current: Option<&str>,
    recent: &[String],
    open_files: &[String],
    project_files: &[String],
) -> Vec<Entry> {
    // Recent files in this project plus any currently open files, most recent first.
    let mut recent_paths: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, path: &str| {
        if !path.is_empty() && !list.iter().any(|p| p == path) {
            list.push(path.to_owned());
        }
    };
    let relevant = |path: &str| {
        open_files.iter().any(|p| p == path) || cwd.is_some_and(|c| strip_cwd(path, c).is_some())
    };
    if let Some(path) = current.and_then(|c| c.strip_prefix("file:"))
        && relevant(path)
    {
        push_unique(&mut recent_paths, path);
    }
    for key in recent.iter().take(util::RECENT_DEPTH) {
        if let Some(path) = key.strip_prefix("file:")
            && relevant(path)
        {
            push_unique(&mut recent_paths, path);
        }
    }
    for path in open_files {
        push_unique(&mut recent_paths, path);
    }

    let project_abs = |rel: &str| -> Option<String> {
        let base = cwd?.trim_end_matches('/');
        Some(format!("{base}/{rel}"))
    };

    if query.is_empty() {
        // Every recent path, then the project files it doesn't already list.
        let most = recent_paths.len() + project_files.len();
        let mut out = Vec::with_capacity(most);
        let mut seen: Vec<String> = Vec::with_capacity(most);
        for (ix, path) in recent_paths.into_iter().enumerate() {
            let mut entry = file_entry(&path, cwd);
            entry.recent = ix < util::SHOWN_RECENT;
            seen.push(path);
            out.push(entry);
        }
        for rel in project_files {
            let Some(abs) = project_abs(rel) else { continue };
            if seen.iter().any(|p| p == &abs) {
                continue;
            }
            seen.push(abs.clone());
            out.push(file_entry(&abs, cwd));
        }
        return out;
    }

    let mut candidates: Vec<String> = Vec::new();
    for rel in project_files {
        if let Some(abs) = project_abs(rel) {
            push_unique(&mut candidates, &abs);
        }
    }
    for path in recent_paths {
        push_unique(&mut candidates, &path);
    }

    let mut scored: Vec<(i32, Entry)> = candidates
        .into_iter()
        .filter_map(|path| {
            let entry = file_entry(&path, cwd);
            let display = cwd.and_then(|c| strip_cwd(&path, c)).unwrap_or(&path);
            let rank = util::recency_by(current.is_some_and(|c| entry.target.is(c)), recent, |k| {
                entry.target.is(k)
            });
            let score = file_search_score(query, display, &entry.look.title, rank)?;
            Some((score, entry))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, e)| e).collect()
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
fn row(ix: usize, entry: Look, selected: bool, opens: bool) -> El {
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
        .child(icon(&entry.icon).size(14.).text_color(if selected {
            "accent"
        } else {
            "text-faint"
        }))
        .child(div().flex_none().text_color("text").child(entry.title))
        .when(entry.on, |d| d.child(icon("check").size(12.).flex_none().text_color("accent")))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color("text-faint")
                .child(entry.detail),
        )
        .when_some(entry.status, |d, status| {
            d.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .text_xs()
                    .text_color(status_color(status.kind))
                    .child(status_mark(&status))
                    .child(status.label),
            )
        })
        .when(selected && opens, |d| {
            d.child(div().flex_none().text_xs().text_color("text-faint").child("⌘↵ choose pane"))
        })
        .when_some(entry.keys, |d, keys| {
            d.child(
                div()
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
                title: "Computers this Mac connects to".into(),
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
    fn open_file_mode_target_behaves_as_submenu() {
        let target = Target::Mode(Mode::Files);
        assert_eq!(target.key(), "command:hal.palette/open-file");
        assert!(target.is("command:hal.palette/open-file"));
        assert!(!target.opens_in_pane());
        assert!(target.pane_reference().is_none());
        assert!(!target.is_file());
        assert_eq!(Mode::Files.placeholder(Some("/Users/pi/git/hal")), "Search files in hal…");
        assert_eq!(Mode::Files.placeholder(None), "Search files…");
    }

    #[test]
    fn file_mode_empty_query_lists_recent_and_open_before_project_files() {
        let cwd = "/repo";
        let recent = vec![
            "file:/repo/src/main.rs".into(),
            "thread:t1".into(),
            "file:/other/ignored.rs".into(),
            "file:/other/open.rs".into(),
        ];
        let open = vec!["/other/open.rs".into()];
        let project = vec!["README.md".into(), "src/main.rs".into(), "src/lib.rs".into()];

        let entries = build_file_entries(
            "",
            Some(cwd),
            Some("file:/repo/src/lib.rs"),
            &recent,
            &open,
            &project,
        );

        let rows: Vec<(&str, &str, bool)> = entries
            .iter()
            .map(|e| (e.look.title.as_str(), e.look.detail.as_str(), e.recent))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("lib.rs", "src", true),
                ("main.rs", "src", true),
                ("open.rs", "/other", true),
                ("README.md", "", false),
            ]
        );
        // Unrelated closed files from other projects stay out.
        assert!(!entries.iter().any(|e| e.look.title == "ignored.rs"));
    }

    #[test]
    fn file_mode_search_ranks_recent_and_path_queries() {
        let cwd = "/repo";
        let recent = vec!["file:/repo/plugins/palette/src/lib.rs".into()];
        let project = vec![
            "plugins/about/src/lib.rs".into(),
            "plugins/palette/src/lib.rs".into(),
            "lib_helpers/foo.rs".into(),
        ];

        // Among identical filenames, the recently visited file wins.
        let lib_results = build_file_entries("lib.rs", Some(cwd), None, &recent, &[], &project);
        assert_eq!(lib_results[0].target.key(), "file:/repo/plugins/palette/src/lib.rs");
        assert_eq!(lib_results[0].look.title, "lib.rs");
        assert_eq!(lib_results[0].look.detail, "plugins/palette/src");

        // Path-segment queries like "palette/lib" match against the relative path.
        let path_results =
            build_file_entries("palette/lib", Some(cwd), None, &recent, &[], &project);
        assert_eq!(path_results.len(), 1);
        assert_eq!(path_results[0].target.key(), "file:/repo/plugins/palette/src/lib.rs");

        // Filename matches beat directory-only matches.
        let name_results = build_file_entries("lib", Some(cwd), None, &[], &[], &project);
        assert_eq!(name_results.last().unwrap().target.key(), "file:/repo/lib_helpers/foo.rs");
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
        let entries = remote_thread_entries(&servers, &[], &shares);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].look.title, "Deploy service");
        assert_eq!(entries[0].look.detail, "Linux box · api");
        assert_eq!(entries[0].look.icon, "cpu");
        assert_eq!(entries[0].look.status.as_ref().map(|s| s.kind), Some(StatusKind::Working));
        assert_eq!(entries[0].target.key(), "thread:remote:0123456789abcdef:t1");

        assert_eq!(entries[1].look.title, "Polish sidebar");
        assert_eq!(entries[1].look.detail, "Office Mac · ui · Offline");
        assert_eq!(entries[1].look.status.as_ref().map(|s| s.kind), Some(StatusKind::Attention));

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
        let entries_unknown =
            remote_thread_entries(&servers, std::slice::from_ref(&unknown_computer), &shares);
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
}
