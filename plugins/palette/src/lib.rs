//! The ⌘K command palette: every plugin's commands, threads, and layouts in
//! one fuzzy list. Plugins contribute entries just by declaring commands.
//!
//! Where you are comes first, then the threads being worked on (running,
//! waiting for you, or started lately), then what you used last: the
//! threads, files, terminals and panels you've been in and the commands and
//! layouts you ran from here. "Last" is the host's list (`host::recent`),
//! which the tiling layout's pane picker uses too, so both agree.

use std::borrow::Cow;

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

/// How many of the project's files a search lists.
const SHOWN_FILES: u32 = 12;

const INPUT: &str = "palette";
/// The box of rows (it scrolls).
const ROWS: &str = "palette-rows";
/// Rows shown at most.
const MAX_ROWS: usize = 60;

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
    /// Where you were when the palette opened (what had focus, else the
    /// active thread): listed first, with its status.
    current: Option<String>,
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
    Thread(String),
    /// Something from the catalog: a panel, a terminal, an open file…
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
}

impl Target {
    /// Identifies an entry in the host's recent list (`host::visit`).
    /// Threads and catalog entries use their reference, so places visited
    /// outside the palette match too.
    fn key(&self) -> String {
        match self {
            Target::Command(id) => format!("command:{id}"),
            Target::Thread(id) => Ref::thread(id).as_string(),
            Target::Open(reference) | Target::Launch { command: None, reference } => {
                reference.clone()
            }
            Target::Launch { command: Some(id), .. } => format!("command:{id}"),
            Target::Layout(id) => format!("layout:{id}"),
            Target::Settings(panel) => format!("settings:{panel}"),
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
            Target::Command(_) | Target::Layout(_) | Target::Settings(_) => None,
        }
    }

    /// Whether it opens in a pane (so ⌘Enter can choose which).
    fn opens_in_pane(&self) -> bool {
        match self {
            Target::Thread(_) | Target::Open(_) | Target::Launch { .. } => true,
            Target::Command(id) => id == NEW_THREAD_COMMAND,
            Target::Layout(_) | Target::Settings(_) => false,
        }
    }

    /// Whether `key` is this entry's [`Target::key`], without building it.
    fn is(&self, key: &str) -> bool {
        match self {
            Target::Command(id) => key.strip_prefix("command:") == Some(id.as_str()),
            Target::Thread(id) => key.strip_prefix("thread:") == Some(id.as_str()),
            Target::Open(reference) | Target::Launch { command: None, reference } => {
                key == reference
            }
            Target::Launch { command: Some(id), .. } => {
                key.strip_prefix("command:") == Some(id.as_str())
            }
            Target::Layout(id) => key.strip_prefix("layout:") == Some(id.as_str()),
            Target::Settings(panel) => key.strip_prefix("settings:") == Some(panel.as_str()),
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
}

struct Entry {
    look: Look,
    target: Target,
    recent: bool,
    /// More words it's found by (its `keywords`), not shown.
    keywords: String,
}

impl Entry {
    fn new(
        target: Target,
        title: String,
        detail: String,
        icon: impl Into<Cow<'static, str>>,
    ) -> Self {
        Entry {
            look: Look { title, detail, keys: None, icon: icon.into(), status: None, on: false },
            target,
            recent: false,
            keywords: String::new(),
        }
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

    fn entries(&self) -> Vec<Entry> {
        let mut all = Vec::new();
        for command in host::commands() {
            if command.id == "hal.palette/open" {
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
        let current = host::current_layout();
        for surface in surfaces.iter().filter(|s| s.is_layout) {
            let title = format!("Layout: {}", surface.title);
            // A layout plugin may already offer a command for it.
            if all.iter().any(|e| e.look.title == title) {
                continue;
            }
            let detail =
                if surface.id == current { "current".into() } else { surface.description.clone() };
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
        // Everything else a pane can show. Parts of a conversation pane
        // aren't worth opening on their own.
        for item in others {
            let Some(r) = Ref::parse(&item.entry.reference) else { continue };
            if r.kind == Ref::PANEL
                && (r.id.starts_with("hal.conversation/") || r.id == "hal.composer/composer")
            {
                continue;
            }
            let CatalogEntry { reference, title, icon, detail, status, keywords, .. } = item.entry;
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
        // While something is typed: the active thread's project files that
        // match it, so any file can be opened, not only the open ones.
        let query = self.query.trim();
        if !query.is_empty()
            && let Some(cwd) = host::active_thread().and_then(|t| host::thread(&t)).map(|t| t.cwd)
        {
            for path in host::search_files(&cwd, query, SHOWN_FILES) {
                let reference =
                    Ref::file(format!("{}/{path}", cwd.trim_end_matches('/'))).as_string();
                if all.iter().any(|e| e.target.is(&reference)) {
                    continue;
                }
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
                all.push(Entry::new(
                    Target::Open(reference),
                    format!("Open: {name}"),
                    dir.to_owned(),
                    "file",
                ));
            }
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
        let recent = host::recent();
        let current = self.current.as_deref();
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
                        rest.push(e);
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
                } else {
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
                haystack.clear();
                haystack.push_str(&e.look.title);
                haystack.push(' ');
                haystack.push_str(&e.look.detail);
                if !e.keywords.is_empty() {
                    haystack.push(' ');
                    haystack.push_str(&e.keywords);
                }
                let score = util::fuzzy_score(query, &haystack)?;
                Some((score + util::recency_bonus(rank(&e)), e))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, e)| e).collect()
    }

    fn open(&mut self) {
        // Where you are: what has focus, or the active thread when focus is
        // in a panel such as the sidebar.
        self.current = Self::focused_place()
            .or_else(|| host::active_thread().map(|t| Ref::thread(t).as_string()));
        self.query.clear();
        self.selected = 0;
        self.stale = true;
        host::open_modal("hal.palette/palette", "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the modal has rendered.
        host::set_timer(30, "focus");
    }

    /// The rows to show, at most [`MAX_ROWS`], each with whether it's in
    /// "Recent". Remembers what each one does in `shown`.
    fn fill(&mut self) -> Vec<(Look, bool)> {
        let entries = self.entries();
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
            self.fill();
        }
        let Some(target) = self.shown.get(ix) else { return };
        let key = target.key();
        host::visit(&key);
        host::close_modal();
        // The same rule as the ⌘↵ hint's.
        if let Some(reference) = choose.then(|| target.pane_reference()).flatten() {
            host::open_choosing(&reference);
            return;
        }
        match target {
            Target::Command(id) | Target::Launch { command: Some(id), .. } => host::run_command(id),
            Target::Thread(_) | Target::Open(_) => host::open(&key, Placement::Auto),
            Target::Launch { command: None, reference } => host::open(reference, Placement::Auto),
            Target::Layout(id) => host::set_layout(id),
            Target::Settings(panel) => open_settings(Some(panel)),
        }
    }
}

impl Plugin for Palette {
    fn manifest(&self) -> Manifest {
        manifest("hal.palette", "Command palette")
            .description("⌘K: run any plugin's commands, jump to threads, switch layouts")
            .window("palette", "Command palette", WindowSize::Compact)
            .command("open", "Command palette", Some("cmd-k"))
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
            // Files matching what's typed (`search_files`).
            Interest::all(Topic::Files),
            Interest::all(Topic::Plugins),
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
        let looks = self.fill();
        self.selected = self.selected.min(looks.len().saturating_sub(1));
        // Two section headings at most.
        let mut rows = Vec::with_capacity(looks.len() + 2);
        let mut in_recent = false;
        for (ix, (look, recent)) in looks.into_iter().enumerate() {
            if recent && ix == 0 {
                rows.push(section_label("Recent"));
                in_recent = true;
            } else if in_recent && !recent {
                rows.push(section_label("Everything else"));
                in_recent = false;
            }
            let opens = self.shown.get(ix).is_some_and(Target::opens_in_pane);
            rows.push(row(ix, look, ix == self.selected, opens));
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
                    .child(
                        div().flex_1().text_base().child(
                            text_input(INPUT, "Run a command, open a thread, switch layout…")
                                .intercept(&[
                                    "up",
                                    "down",
                                    "enter",
                                    "cmd-enter",
                                    "escape",
                                    "ctrl-n",
                                    "ctrl-p",
                                ])
                                .max_lines(1),
                        ),
                    ),
            )
            .child(div().id(ROWS).flex_1().min_h_0().scroll_y().p(6.).flex_col().children(rows))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open(),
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
                "escape" => host::close_modal(),
                "enter" => self.run(self.selected, false),
                "cmd-enter" => self.run(self.selected, true),
                _ => {}
            },
            UiEvent::InputSubmit(_) => self.run(self.selected, false),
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
        entry.keywords = section.plugin_name.clone();
    }
    entry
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
}
