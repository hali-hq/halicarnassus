//! The project/thread sidebar.

mod asks;
mod glance;
mod now;
mod remote;
mod scope;

use std::collections::HashMap;

use hal_sdk::util::file_url;
use hal_sdk::{
    host::RemoteThread,
    interests::{self, Interest, Topic},
    *,
};

/// The title editor shown in place of a thread's title while renaming.
const RENAME: &str = "rename";
/// The timer that draws the threads' ages again.
const AGES_TIMER: &str = "ages";
/// The archive's search field.
const SEARCH: &str = "archive-search";
/// The field in the header (`header` panel) that filters the list.
const FILTER: &str = "filter";
/// `host::kv_*`: how many top-level threads a project shows before "Show
/// more" (a number; "0": all of them). Unset: [`DEFAULT_LIMIT`].
const LIMIT_KEY: &str = "threads-per-project";
const DEFAULT_LIMIT: usize = 10;
/// The limits Settings offers, besides no limit.
const LIMITS: [usize; 4] = [5, 10, 20, 50];
/// `session`: the projects showing all their threads (paths).
const EXPANDED_KEY: &str = "expanded";
/// `host::kv_*`: the threads whose subthreads the user unfolded, one id a
/// line. Kept across restarts. Every other thread's subthreads are folded,
/// but for the ones that work, wait or finished unseen.
const UNFOLDED_KEY: &str = "unfolded-threads";
/// What [`UNFOLDED_KEY`] replaced: the threads folded away. Cleared at start.
const OLD_FOLDED_KEY: &str = "folded-threads";
/// `host::kv_*`: collapsed remote servers and projects, one opaque key per
/// line (`s:<server id>`, `p:<server id>:<hash>`). Never stores remote paths.
const REMOTE_COLLAPSED_KEY: &str = "remote-collapsed";
/// The questions the user dismissed from "Asked you" ([`asks::Asks::saved`]).
const DISMISSED_KEY: &str = "dismissed-asks";
/// What an unreleased build saved: which threads asked. The host says now.
const OLD_ASKED_KEY: &str = "asked-threads";
/// `host::kv_*`: "1" while the background workers show in Now and At a
/// glance. Unset: they're hidden, but for the ones that wait on the user.
const WORKERS_KEY: &str = "show-workers";
/// The thread list's scrolling box, for `scroll_to_child`.
const LIST: &str = "sidebar-scroll";
/// The "Now" tab's scrolling box.
const LIST_NOW: &str = "sidebar-scroll-now";
/// Where plugins add sections of their own above the projects (`extend`),
/// each its panel, mounted as tall as its content. A plugin with a section
/// lists the threads it started there, so they leave the project lists
/// (the mini-agent's days, say).
const SECTIONS: &str = "hal.sidebar/sections";
/// `pick_files` token for a project's icon: this, then the project's path.
const ICON_PICK: &str = "icon:";
/// The "No project" group's key where a project's path would go (folded,
/// "Show more", drop targets). Never an absolute path, so never a project's,
/// and never passed to the host as a folder.
const NO_PROJECT: &str = "no-project";
/// What the "No project" group is called.
const NO_PROJECT_NAME: &str = "No project";
/// The vector scene drawing the "No project" group's dashed folder.
const NO_PROJECT_ICON: &str = "no-project-folder";

/// Keys the thread list takes while it has the keyboard itself (Sidebar:
/// Focus the thread list, or a click in it): (name, title, defaults).
/// Rebindable in Settings › Keybindings.
const KEYS: [(&str, &str, &[&str]); 13] = [
    ("next", "Sidebar: Next row", &["down", "j"]),
    ("prev", "Sidebar: Previous row", &["up", "k"]),
    ("open", "Sidebar: Open the thread, or fold the project", &["enter", "o"]),
    ("open-choosing", "Sidebar: Open the thread in a new pane you place", &["cmd-enter"]),
    (
        "fold",
        "Sidebar: Fold the project or the thread's subthreads (else: go to its project)",
        &["left", "h"],
    ),
    ("unfold", "Sidebar: Unfold the project or the thread's subthreads", &["right", "l"]),
    ("new-in", "Sidebar: New thread in the project", &["n"]),
    ("rename", "Sidebar: Rename the thread", &["r"]),
    ("fork", "Sidebar: Fork the thread", &["f"]),
    ("move", "Sidebar: Move the thread to another project", &["m"]),
    ("archive", "Sidebar: Archive the thread or project", &["backspace", "delete"]),
    ("leave", "Sidebar: Back to the active thread", &["escape"]),
    ("workers", "Sidebar: Show or hide background workers in Now", &["cmd-shift-b"]),
];

/// A row of the thread list the keyboard can be on.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Entry {
    /// A project's header (its path).
    Project(String),
    /// The "No project" group's header.
    NoProject,
    Thread(String),
    /// "Show N more" / "Show fewer" under a project (its path).
    More(String),
    /// A paired computer's section header (its server id).
    RemoteServer(String),
    /// A remote project's header (its qualified id).
    RemoteProject(String),
    /// A remote thread row (its qualified id).
    RemoteThread(String),
    /// A paired computer's app-wide panel row (its qualified reference).
    RemotePanel(String),
}

impl Entry {
    fn thread_entry(id: String) -> Self {
        if hal_sdk::is_remote(&id) { Entry::RemoteThread(id) } else { Entry::Thread(id) }
    }

    fn is_remote(&self) -> bool {
        matches!(
            self,
            Entry::RemoteServer(_)
                | Entry::RemoteProject(_)
                | Entry::RemoteThread(_)
                | Entry::RemotePanel(_)
        )
    }

    fn node_id(&self) -> String {
        match self {
            Entry::Project(p) => format!("project-{p}"),
            Entry::NoProject => "no-project".to_owned(),
            Entry::Thread(id) | Entry::RemoteThread(id) => format!("thread-{id}"),
            Entry::More(p) => format!("more-{p}"),
            Entry::RemoteServer(s) => format!("remote-server-{s}"),
            Entry::RemoteProject(p) => format!("remote-project-{p}"),
            Entry::RemotePanel(r) => format!("remote-panel-{r}"),
        }
    }
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view flags of the sidebar, not one state"
)]
struct Sidebar {
    scope: scope::Scope,
    /// The timer set to draw the threads' ages ("5m") again, by token.
    ages_timer: Option<String>,
    /// Thread row under the pointer (shows its buttons).
    hovered: Option<String>,
    /// Projects the user folded away.
    collapsed: Vec<String>,
    /// Collapsed remote server/project opaque keys ([`REMOTE_COLLAPSED_KEY`]).
    remote_collapsed: Vec<String>,
    /// What the header's search field holds: the list shows only the
    /// threads it matches (empty: all of them).
    filter: String,
    /// How many top-level threads a project shows before "Show more"
    /// (`None`: all).
    limit: Option<usize>,
    /// Projects showing all their threads past the limit ("Show more").
    expanded: Vec<String>,
    /// Threads whose subthreads the user unfolded ([`UNFOLDED_KEY`]).
    unfolded: Vec<String>,
    /// The thread whose right-click menu is open.
    menu: Option<String>,
    /// The project whose right-click menu is open.
    project_menu: Option<ProjectMenu>,
    /// The remote project (qualified id) whose right-click menu is open.
    remote_project_menu: Option<String>,
    /// That menu's "Archive project" was chosen: it asks first.
    remote_project_confirm: bool,
    /// The paired computer (its id) whose header's right-click menu is open.
    server_menu: Option<String>,
    /// The paired computer (its id) whose "Open folder…" path field shows,
    /// and what it holds.
    opening_folder: Option<(String, String)>,
    /// The remote app panel (qualified reference) whose right-click menu is open.
    remote_panel_menu: Option<String>,
    /// Choosing a project to move a thread to.
    moving: Option<Moving>,
    /// The thread whose title is being edited.
    renaming: Option<Rename>,
    /// Showing archived threads instead of the projects.
    archive: Option<Archive>,
    /// Plugin names by id, for the threads a plugin started: refreshed by
    /// each `render`, fetched only when some thread was started by a plugin.
    plugin_names: Option<Vec<(String, String)>>,
    /// The row the keyboard is on, shown while the list has the keyboard.
    cursor: Option<Entry>,
    /// The list's rows as last drawn, each with its project's index (the
    /// scrolling box's child that holds it).
    entries: Vec<(Entry, usize)>,
    /// The threads listed with subthreads, and whether those are folded
    /// away, for the fold keys.
    thread_folds: Vec<(String, bool)>,
    /// Paired server ids currently needing attention in Settings → Remote
    /// (unpaired or not recognised), so Enter on their header opens Settings.
    remote_needs_settings: Vec<String>,
    /// What `KEYS` are bound to (read on first render, again once rebound).
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The list last drew the "Now" tab.
    now_shown: bool,
    /// Threads that ended their turn on a question.
    asks: asks::Asks,
    /// The question each listed thread ended on, as the host said at the
    /// last render (`thread-asked`).
    questions: HashMap<String, u64>,
    /// "At a glance" (⌘J), while it's open.
    glance: glance::Glance,
    /// Now and At a glance list the background workers ([`WORKERS_KEY`]).
    show_workers: bool,
    /// Whether `Topic::Catalog` is currently in our declared interests (only
    /// while at least one paired computer is listed, so local catalog changes
    /// don't redraw the sidebar when no computer is paired).
    subscribed_catalog: bool,
}

/// A project header's right-click menu.
struct ProjectMenu {
    path: String,
    /// "Archive project" was chosen: it asks before archiving the
    /// project's threads.
    confirm: bool,
}

/// The "Move to project" chooser, open on a thread's row.
struct Moving {
    thread: String,
    /// The choice the keyboard is on ([`move_choices`]).
    cursor: usize,
}

#[derive(Default)]
struct Archive {
    query: String,
    /// The archived thread whose delete button was clicked once: it asks
    /// before deleting for good.
    confirm_delete: Option<String>,
}

struct Rename {
    thread: String,
    /// What the editor holds now.
    text: String,
    /// The editor has had focus, so losing it means the user clicked away.
    focused: bool,
}

impl Plugin for Sidebar {
    fn manifest(&self) -> Manifest {
        let mac = hal_sdk::util::mac_keys();
        let built = manifest("hal.sidebar", "Sidebar")
            .description("Projects and their threads")
            .panel("threads", "Threads")
            // New thread and Open folder, for the layout's header.
            .panel("header", "Sidebar header")
            // Parts of this Mac's window: another computer has its own.
            .not_on_computers("threads")
            .not_on_computers("header")
            .embedded("header")
            .command(scope::FOLLOW, "Sidebar: Follow workspace project", None)
            .command("new-thread", "New thread", None)
            .command("new-projectless-thread", "New chat without a project", Some("cmd-alt-n"))
            .command_keywords(
                "new-projectless-thread",
                &["no project", "projectless", "scratch", "chat", "conversation", "new", "thread"],
            )
            .command("open-folder", "Open folder…", Some("cmd-o"))
            .command("archived", "Archived threads", None)
            .command(
                "thread-up",
                "Thread: Pin, or move up among the pinned",
                // Off the Mac, Ctrl-Alt-arrows (`cmd-alt`) focus panes.
                Some(if mac { "ctrl-alt-up" } else { "alt-shift-up" }),
            )
            .command(
                "thread-down",
                "Thread: Move down among the pinned, or unpin",
                Some(if mac { "ctrl-alt-down" } else { "alt-shift-down" }),
            )
            .command("project-up", "Project: Move up in the list", Some("ctrl-alt-shift-up"))
            .command("project-down", "Project: Move down in the list", Some("ctrl-alt-shift-down"))
            .command("show-more", "Project: Show all its threads, or fewer again", None)
            .command("focus", "Sidebar: Focus the thread list", None)
            .window(glance::PANEL, "At a glance", WindowSize::Compact)
            .not_on_computers(glance::PANEL)
            .command(glance::PANEL, "At a glance", Some("cmd-j"))
            .command_keywords(
                glance::PANEL,
                &["glance", "overview", "active", "threads", "needs you", "working", "status"],
            )
            .command("show-workers", "Show background workers", None)
            .command("hide-workers", "Hide background workers", None)
            .command_keywords("show-workers", &["workers", "subthreads", "background", "now"])
            .command_keywords("hide-workers", &["workers", "subthreads", "background", "now"])
            .command("move-thread", "Thread: Move to another project…", None)
            // Moving a thread changes where its sessions run.
            .capability("threads");
        KEYS.iter()
            .fold(built, |m, (name, title, defaults)| m.key(name, title, defaults))
            .settings("settings", "Sidebar", "sidebar")
            .setting(
                "thread-limit",
                "Threads shown per project",
                "sidebar threads limit show more fewer collapse project list long",
            )
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        // Reordering: a line shows where a project or thread would go.
        host::list_drops(&[
            ("drop-on-project".into(), Axis::Vertical),
            ("drop-on-thread".into(), Axis::Vertical),
        ]);
        if let Some(collapsed) = util::restore(previous) {
            self.collapsed = collapsed;
        }
        self.limit = parse_limit(host::kv_get(LIMIT_KEY).as_deref());
        // Folds were saved the other way round before "unfolded-threads".
        if host::kv_get(OLD_FOLDED_KEY).is_some() {
            host::kv_set(OLD_FOLDED_KEY, None);
        }
        self.unfolded = host::kv_get(UNFOLDED_KEY)
            .map(|f| f.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        self.remote_collapsed = host::kv_get(REMOTE_COLLAPSED_KEY)
            .map(|f| f.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        self.scope.load();
        self.asks = asks::Asks::load(host::kv_get(DISMISSED_KEY).as_deref());
        self.asks.publish();
        self.show_workers = workers_shown(host::kv_get(WORKERS_KEY).as_deref());
        if host::kv_get(OLD_ASKED_KEY).is_some() {
            host::kv_set(OLD_ASKED_KEY, None);
        }
        self.expanded = session::load(EXPANDED_KEY).unwrap_or_default();
        // Every thread's title, status, background tasks and place, the
        // projects, the active thread and the archive (`threads`); which
        // threads show in a pane or another tab, and whether the list has
        // focus (`views`); the sections other plugins add and their names
        // (`plugins`); the key hints (`keybindings`). `catalog` is added only
        // while at least one paired computer exists.
        self.subscribe(!host::remote_servers().is_empty());
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.collapsed)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == "settings" {
            return self.settings(highlighted_setting(view).as_deref());
        }
        if view.surface == glance::PANEL {
            return self.render_glance(view);
        }
        if view.surface == "header" {
            let project = self.scope.project();
            // Which workspace is on screen and what it's tagged with (views,
            // the layout's ids, the layout itself); a paired computer's
            // project's name and its computer's.
            let mut interests = vec![
                Interest::all(Topic::Views),
                Interest::all(Topic::Plugins),
                Interest::channels([hal_sdk::workspace::IDS_CHANNEL]),
            ];
            if project.as_deref().is_some_and(hal_sdk::is_remote) {
                interests.push(Interest::all(Topic::Threads));
                interests.push(Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]));
            }
            interests::subscribe_view(view.id, &interests);
            let line = prop(view, "line").and_then(|h| h.parse().ok()).unwrap_or(34.);
            let names = project.as_deref().map(scope::project_names);
            let placeholder = names.as_ref().map_or_else(
                || "Search all projects".to_owned(),
                |(short, _)| format!("Search {short}"),
            );
            return header_bar(
                line,
                !self.filter.is_empty(),
                placeholder,
                self.scope.button(view.id, names.as_ref().map(|(_, full)| full.as_str())),
            );
        }
        // Ages count in minutes, in the list and the archive alike: draw
        // them again once a minute, since nothing else needs to while the
        // threads are quiet.
        if self.ages_timer.is_none() {
            let token = timer_token(AGES_TIMER);
            host::set_timer(60_000, &token);
            self.ages_timer = Some(token);
        }
        if let Some(archive) = &self.archive {
            return self.render_archive(archive);
        }
        let project_scope = self.scope.project();
        // The other projects, in a scoped list (for "Now"'s last row).
        let (projects, other_projects): (Vec<Project>, Vec<Project>) = host::projects()
            .into_iter()
            .partition(|p| project_scope.as_ref().is_none_or(|path| p.path == *path));
        let project_prefs = host::all_project_settings();
        // A plugin section can span projects. In a scoped list, its threads
        // appear under their owning project along with the other rows.
        let sections =
            if project_scope.is_some() { Vec::new() } else { host::extensions(SECTIONS) };
        let threads = host::threads();
        // A workspace following a paired computer's project shows only that
        // project, from that computer's share.
        let remote_scope = remote::Scope::of(project_scope.as_deref());
        let servers = if project_scope.is_none() || remote_scope.is_some() {
            let mut servers = host::remote_servers();
            servers.retain(|s| remote_scope.is_none_or(|scope| scope.server == s.id));
            servers
        } else {
            Vec::new()
        };
        let shares: Vec<Option<host::RemoteShare>> =
            servers.iter().map(|s| host::remote_threads(&s.id)).collect();
        // A section's plugin lists its own threads ("Now" lists them too).
        let (threads, section_threads): (Vec<ThreadSummary>, Vec<ThreadSummary>) =
            threads.into_iter().partition(|t| !owned_by_section(t, &sections));
        let thread_index: HashMap<&str, &ThreadSummary> =
            threads.iter().map(|t| (t.id.as_str(), t)).collect();
        // The header's search: each word in the thread's title or its
        // project's name. Sections (other plugins' lists) can't be
        // searched, so they step aside while it's on.
        let words: Vec<String> = self.filter.split_whitespace().map(str::to_lowercase).collect();
        let searching = !words.is_empty();
        let now_tab = !searching && !self.scope.all_threads();
        // The conversations with no project come first, as a group of their
        // own: not a folder, so it has no place among the projects' order.
        // A list narrowed to one project leaves it out.
        let projectless = project_scope.is_none().then(host::projectless);
        // What visible threads are doing, here and on the paired computers, in
        // one read: the host rolls subthreads up across computers.
        // On "Now", every thread can qualify; on "All", skip collapsed groups
        // and section threads so we only query threads that can render.
        let listed: Vec<String> = if now_tab {
            threads
                .iter()
                .chain(&section_threads)
                .map(|t| t.id.clone())
                .chain(
                    shares
                        .iter()
                        .flatten()
                        .flat_map(|s| s.threads.iter().map(|t| t.summary.id.clone())),
                )
                .collect()
        } else {
            all_tab_listed_ids(
                projectless.as_ref(),
                &projects,
                &thread_index,
                &self.collapsed,
                &servers,
                &shares,
                &self.remote_collapsed,
                searching,
            )
        };
        let activity = hal_sdk::thread_activity(listed.iter().map(String::as_str));
        let asked = host::thread_asked(&listed);
        self.questions =
            listed.into_iter().zip(asked).filter_map(|(id, q)| Some((id, q?))).collect();
        let now = host::now();
        let active = host::active_thread();
        let views = host::views();
        let offscreen = host::offscreen();
        let focused_view = host::focused_view();
        // While a remote panel is the focused view, only its sidebar row is
        // highlighted as active (never a thread row alongside it).
        let focused_remote_panel = focused_remote_panel_ref(&views, focused_view);
        let highlighted_thread =
            if focused_remote_panel.is_some() { None } else { active.as_deref() };
        // Threads showing in a pane (the active one is highlighted more strongly).
        let open: Vec<String> = views
            .iter()
            .filter_map(|v| Some(Ref::parse(&v.reference)?.id_of(Ref::THREAD)?.to_owned()))
            .collect();
        // Showing in a tab that isn't on screen.
        let elsewhere: Vec<String> = offscreen
            .iter()
            .filter_map(|r| Some(Ref::parse(r)?.id_of(Ref::THREAD)?.to_owned()))
            .collect();
        if self.plugin_names.is_none()
            && threads.iter().any(|t| matches!(t.parent, Some(ThreadParent::Plugin(_))))
        {
            self.plugin_names = Some(host::plugins().into_iter().map(|p| (p.id, p.name)).collect());
        }

        self.sync_keys();
        // The keyboard's row, drawn while the list has the keyboard.
        let cursor = (focused_view == Some(view.id)).then(|| self.cursor.clone()).flatten();
        let on = |entry: &Entry| cursor.as_ref() == Some(entry);
        let mut entries = Vec::new();
        let mut thread_folds = Vec::new();

        // Each tab keeps its own scroll offset.
        let mut list = div()
            .id(if now_tab { LIST_NOW } else { LIST })
            .flex_1()
            .min_h_0()
            .scroll_y()
            .px(8.)
            .pb(12.)
            .flex_col()
            .gap(10.);
        // The active thread, and any that's working, waiting for you or
        // finished unseen, stay in sight past the limit and the folds.
        let keep = |t: &ThreadSummary| in_sight(t, active.as_deref(), activity.get(&t.id));
        let folded = |id: &str| is_folded(&self.unfolded, searching, id);
        let sections = if searching || now_tab { Vec::new() } else { sections };
        for section in &sections {
            list = list.child(
                mount(
                    Ref::panel(section.panel.clone()).as_string(),
                    format!("section:{}", section.panel),
                    "{}",
                )
                .h_auto()
                .flex_none(),
            );
        }
        // The list's child each project's group is (sections come first).
        let mut group_ix = sections.len();
        // "Now" lists its own rows, after these.
        let groups = projectless
            .iter()
            .map(Group::NoProject)
            .chain(projects.iter().map(Group::Project))
            .filter(|_| !now_tab);
        for project in groups {
            let key = project.key();
            // Pinned ones first (drag them, or ⌃⌥↑/↓), then by activity.
            let mut rows = group_rows_indexed(project.threads(), &thread_index);
            if searching {
                let name = project.name().to_lowercase();
                rows.retain(|t| {
                    let title = t.title.as_deref().unwrap_or("New thread").to_lowercase();
                    words.iter().all(|w| title.contains(w.as_str()) || name.contains(w.as_str()))
                });
                if rows.is_empty() {
                    continue;
                }
            } else if !match project {
                // Only while it has some.
                Group::NoProject(_) => !rows.is_empty(),
                // `threads` already filtered out section-owned threads, so
                // `rows` is non-empty iff this project has a non-section thread.
                Group::Project(p) => p.threads.is_empty() || !rows.is_empty(),
            } {
                continue;
            }
            // A search shows every match: nothing folded, no limit.
            let collapsed = !searching && self.collapsed.iter().any(|p| p == key);
            let header = match project {
                Group::NoProject(_) => Entry::NoProject,
                Group::Project(p) => Entry::Project(p.path.clone()),
            };
            let header_on = on(&header);
            let header_id = header.node_id();
            entries.push((header, group_ix));
            let mut group = match project {
                Group::NoProject(_) => div().flex_col().gap(1.).child(no_project_header(
                    header_id,
                    header_on,
                    NoProjectActions::local(),
                )),
                // A project dropped on the group goes before or after it.
                Group::Project(project) => div()
                    .flex_col()
                    .gap(1.)
                    .drop_target(action("drop-on-project", &project.path))
                    .child(
                        div()
                            .id(header_id)
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .px(8.)
                            .py(4.)
                            .rounded(6.)
                            .text_xs()
                            .medium()
                            .text_color("text-faint")
                            .hover(|s| s.text_color("text-muted"))
                            .when(header_on, |d| d.bg("selection").text_color("text"))
                            .on_click(action("toggle-project", &project.path))
                            .on_right_click(action("project-menu", &project.path))
                            .tooltip(project.path.clone())
                            // Drag onto another project to reorder; a thread dropped
                            // here is pinned first in its project.
                            .draggable(action("project", &project.path))
                            .reference_drop_target(action("thread-to-top", &project.path))
                            .child({
                                let custom_init =
                                    project_initials_of(&project_prefs, &project.path);
                                project_icon_with_initials(
                                    &project.name,
                                    custom_init,
                                    project_icon_image(project, custom_init),
                                    16.,
                                )
                            })
                            .child(div().flex_1().min_w_0().truncate().child(project.name.clone()))
                            .child(
                                icon_button("plus")
                                    .size(18.)
                                    .tooltip("New thread in this project")
                                    .on_click(action("new-in", &project.path)),
                            )
                            .when_some(
                                self.project_menu.as_ref().filter(|m| m.path == project.path),
                                |d, m| d.child(project_menu(project, m.confirm, &threads)),
                            ),
                    ),
            };
            if !collapsed {
                let expanded = self.expanded.iter().any(|p| p == key);
                let limit = if expanded || searching { None } else { self.limit };
                let (nested, pinned) = nest(&rows, project.pinned());
                let (nested, pinned) = fold(nested, pinned, folded, keep);
                // "Show fewer" only where the limit would hide some; avoid cloning
                // `nested` when not expanded past the limit.
                let (shown, hidden, fewer) = if expanded {
                    let fewer = limit_rows(nested.clone(), pinned, self.limit, keep).1 > 0;
                    (nested, 0, fewer)
                } else {
                    let (shown, hidden) = limit_rows(nested, pinned, limit, keep);
                    (shown, hidden, false)
                };
                if pinned > 0 {
                    group = group.child(section_label(key, true));
                }
                for (ix, row) in shown.into_iter().enumerate() {
                    let thread = row.thread;
                    if ix == pinned && pinned > 0 {
                        group = group.child(section_label(key, false));
                    }
                    let active = highlighted_thread == Some(thread.id.as_str());
                    let location = host::thread_location(&thread.id);
                    let entry = Entry::Thread(thread.id.clone());
                    let shown = Shown::of(&thread.id, &open, &elsewhere);
                    let place = Place {
                        row,
                        pinned: project.pinned().contains(&thread.id),
                        projectless: matches!(project, Group::NoProject(_)),
                        activity: activity.get(&thread.id),
                    };
                    if row.subthreads > 0 {
                        thread_folds.push((thread.id.clone(), place.folded()));
                    }
                    group = group.child(self.thread_row(
                        thread,
                        place,
                        location.as_ref(),
                        active,
                        shown,
                        on(&entry),
                        now,
                    ));
                    entries.push((entry, group_ix));
                }
                if hidden > 0 || fewer {
                    let entry = Entry::More(key.to_owned());
                    let entry_id = entry.node_id();
                    group = group.child(more_row(entry_id, key, hidden, on(&entry)));
                    entries.push((entry, group_ix));
                }
            }
            list = list.child(group);
            group_ix += 1;
        }
        // Paired computers, each in its own section below the local projects.
        // Nothing appears when no computer is paired (or when narrowed to a
        // single local workspace project).
        let mut remote_needs_settings = Vec::new();
        {
            if !now_tab && !servers.is_empty() {
                let computers = host::remote_computers();
                let mut has_above = group_ix > 0;
                // Look-alikes told apart by the end of their ids.
                let names = hal_sdk::remote::display_names(&servers);
                for ((server, name), share) in servers.iter().zip(&names).zip(&shares) {
                    let computer = computers.iter().find(|c| !c.pairing && c.id == server.id);
                    let status = remote::server_status(server, computer);
                    let by_id: HashMap<&str, &RemoteThread> = share
                        .as_ref()
                        .map(|s| s.threads.iter().map(|t| (t.summary.id.as_str(), t)).collect())
                        .unwrap_or_default();
                    let mut matched_projects: Vec<_> = share
                        .as_ref()
                        .map(|s| {
                            s.projects
                                .iter()
                                .filter(|p| remote_scope.is_none_or(|scope| scope.project == p.id))
                                .filter_map(|p| {
                                    let rows = remote::project_threads(name, p, &by_id, &words);
                                    // "No project" only while it has some, as
                                    // this computer's.
                                    let no_project = hal_sdk::remote::is_no_project(&p.path);
                                    if (searching || no_project) && rows.is_empty() {
                                        None
                                    } else {
                                        Some((p, rows))
                                    }
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    // "No project" first, as this computer's (the computer
                    // sends it last).
                    matched_projects.sort_by_key(|(p, _)| !hal_sdk::remote::is_no_project(&p.path));
                    let srv_collapse_key = remote::server_collapse_key(&server.id);
                    let srv_collapsed =
                        !searching && self.remote_collapsed.contains(&srv_collapse_key);
                    // Read the computer's app-wide panels at most once per
                    // render, only while its section is open and usable.
                    // A scoped list leaves the computer's app-wide panels out.
                    let app_panels =
                        if !srv_collapsed && !status.needs_settings && remote_scope.is_none() {
                            host::computer_panels(&remote::computer_place(&server.id), "")
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                    let matched_panels = remote::filter_app_panels(name, &app_panels, &words);
                    if searching && matched_projects.is_empty() && matched_panels.is_empty() {
                        continue;
                    }
                    if status.needs_settings {
                        remote_needs_settings.push(server.id.clone());
                    }
                    let server_entry = Entry::RemoteServer(server.id.clone());
                    let server_on = on(&server_entry);
                    let server_node_id = server_entry.node_id();
                    entries.push((server_entry, group_ix));
                    let opens_folders = remote::header_opens_folders(&server.id, &status);
                    let mut section = div().flex_col().gap(6.).child(
                        remote::server_header(
                            server_node_id,
                            server,
                            name,
                            &status,
                            srv_collapsed,
                            server_on,
                            has_above,
                        )
                        .when(
                            opens_folders && self.server_menu.as_deref() == Some(&server.id),
                            |d| d.child(remote::server_menu(&server.id)),
                        ),
                    );
                    if opens_folders
                        && self.opening_folder.as_ref().is_some_and(|(s, _)| *s == server.id)
                    {
                        section = section.child(remote::open_folder_form(&server.id, name));
                    }
                    if status.needs_settings && !searching {
                        section = section.child(remote::settings_callout(&server.id, &status));
                    }
                    if !srv_collapsed {
                        if !matched_projects.is_empty() || !matched_panels.is_empty() {
                            let mut body =
                                div().flex_col().gap(8.).when(status.greyed, |d| d.opacity(0.55));
                            for (project, rows) in matched_projects {
                                let proj_key =
                                    remote::project_collapse_key(&server.id, &project.id);
                                let proj_collapsed =
                                    !searching && self.remote_collapsed.contains(&proj_key);
                                let proj_entry = Entry::RemoteProject(project.id.clone());
                                let proj_on = on(&proj_entry);
                                let proj_node_id = proj_entry.node_id();
                                entries.push((proj_entry, group_ix));
                                let no_project = hal_sdk::remote::is_no_project(&project.path);
                                let header = if no_project {
                                    no_project_header(
                                        proj_node_id,
                                        proj_on,
                                        NoProjectActions::remote(
                                            &project.id,
                                            &proj_key,
                                            !status.needs_settings,
                                        ),
                                    )
                                } else {
                                    div()
                                        .id(proj_node_id)
                                        .flex_row()
                                        .items_center()
                                        .gap(6.)
                                        .px(8.)
                                        .py(4.)
                                        .rounded(6.)
                                        .text_xs()
                                        .medium()
                                        .text_color("text-faint")
                                        .hover(|s| s.text_color("text-muted"))
                                        .when(proj_on, |d| d.bg("selection").text_color("text"))
                                        .on_click(action("toggle-remote-collapse", &proj_key))
                                        .when(!status.needs_settings, |d| {
                                            d.on_right_click(action(
                                                "remote-project-menu",
                                                &project.id,
                                            ))
                                        })
                                        .reference_drop_target(action("thread-to-top", &project.id))
                                        .tooltip(project.path.clone())
                                        .child(project_icon_with_initials(
                                            &project.name,
                                            None,
                                            None,
                                            16.,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(project.name.clone()),
                                        )
                                        .when(!status.needs_settings, |d| {
                                            d.child(
                                                icon_button("plus")
                                                    .size(18.)
                                                    .tooltip(format!(
                                                        "New thread in {} on {}",
                                                        project.name, name
                                                    ))
                                                    .on_click(action("new-in", &project.id)),
                                            )
                                        })
                                        .when(
                                            self.remote_project_menu.as_deref()
                                                == Some(project.id.as_str()),
                                            |d| {
                                                d.child(remote::project_menu(
                                                    project,
                                                    name,
                                                    opens_folders,
                                                    self.remote_project_confirm,
                                                ))
                                            },
                                        )
                                };
                                let mut group = div().flex_col().gap(1.).child(header);
                                if !proj_collapsed {
                                    let pinned_ids = host::remote_pinned(&project.id);
                                    let summaries: Vec<&ThreadSummary> =
                                        rows.iter().map(|rt| &rt.summary).collect();
                                    let expanded = self.expanded.contains(&proj_key);
                                    let limit =
                                        if expanded || searching { None } else { self.limit };
                                    let (nested, pinned) = nest(&summaries, &pinned_ids);
                                    let (nested, pinned) = fold(nested, pinned, folded, keep);
                                    let (shown_rows, hidden, fewer) = if expanded {
                                        let fewer =
                                            limit_rows(nested.clone(), pinned, self.limit, keep).1
                                                > 0;
                                        (nested, 0, fewer)
                                    } else {
                                        let (shown_rows, hidden) =
                                            limit_rows(nested, pinned, limit, keep);
                                        (shown_rows, hidden, false)
                                    };
                                    if pinned > 0 {
                                        group = group.child(section_label(&project.id, true));
                                    }
                                    for (ix, row) in shown_rows.into_iter().enumerate() {
                                        let thread = row.thread;
                                        if ix == pinned && pinned > 0 {
                                            group = group.child(section_label(&project.id, false));
                                        }
                                        let Some(&rt) = by_id.get(thread.id.as_str()) else {
                                            continue;
                                        };
                                        let is_active =
                                            highlighted_thread == Some(thread.id.as_str());
                                        let shown = Shown::of(&thread.id, &open, &elsewhere);
                                        let entry = Entry::RemoteThread(thread.id.clone());
                                        let row_id = entry.node_id();
                                        let place = Place {
                                            row,
                                            pinned: pinned_ids.contains(&thread.id),
                                            projectless: no_project,
                                            activity: activity.get(&thread.id),
                                        };
                                        if row.subthreads > 0 {
                                            thread_folds.push((thread.id.clone(), place.folded()));
                                        }
                                        group = group.child(self.remote_thread_row(
                                            row_id,
                                            rt,
                                            place,
                                            name,
                                            is_active,
                                            shown,
                                            on(&entry),
                                            now,
                                        ));
                                        entries.push((entry, group_ix));
                                    }
                                    if hidden > 0 || fewer {
                                        let entry = Entry::More(proj_key.clone());
                                        let entry_id = entry.node_id();
                                        group = group.child(more_row(
                                            entry_id,
                                            &proj_key,
                                            hidden,
                                            on(&entry),
                                        ));
                                        entries.push((entry, group_ix));
                                    }
                                }
                                body = body.child(group);
                            }
                            if !matched_panels.is_empty() {
                                let mut panels_group =
                                    div().flex_col().gap(1.).child(remote::panels_heading());
                                for panel in matched_panels {
                                    let entry = Entry::RemotePanel(panel.panel.clone());
                                    let row_id = entry.node_id();
                                    let shown = Shown::of_ref(&panel.panel, &views, &offscreen);
                                    let is_active =
                                        focused_remote_panel == Some(panel.panel.as_str());
                                    panels_group = panels_group.child(remote::panel_row(
                                        row_id,
                                        panel,
                                        name,
                                        is_active,
                                        shown,
                                        on(&entry),
                                        self.remote_panel_menu.as_deref()
                                            == Some(panel.panel.as_str()),
                                    ));
                                    entries.push((entry, group_ix));
                                }
                                body = body.child(panels_group);
                            }
                            section = section.child(body);
                        } else if !searching && !status.empty_note.is_empty() {
                            section = section.child(
                                div()
                                    .px(8.)
                                    .py(2.)
                                    .text_xs()
                                    .text_color("text-faint")
                                    .child(status.empty_note),
                            );
                        }
                    }
                    list = list.child(section);
                    group_ix += 1;
                    has_above = true;
                }
            }
        }
        let mut others_row = None;
        if now_tab {
            let remote_rows: HashMap<&str, &RemoteThread> = shares
                .iter()
                .flatten()
                .flat_map(|s| s.threads.iter().map(|rt| (rt.summary.id.as_str(), rt)))
                .collect();
            let decorate = |t: &ThreadSummary, key: &str| {
                let id = t.id.as_str();
                // Its pin and group matter only to its hover info and menu.
                let looked_at =
                    [&self.hovered, &self.menu].iter().any(|s| s.as_deref() == Some(key));
                let in_group = |pinned: &[String], threads: &[String]| {
                    threads.iter().any(|x| x == id) && pinned.iter().any(|x| x == id)
                };
                let place = Place {
                    row: Row::new(t, 0, t.updated_at),
                    pinned: looked_at
                        && (projectless.iter().any(|g| in_group(&g.pinned, &g.threads))
                            || projects.iter().any(|p| in_group(&p.pinned, &p.threads))),
                    projectless: looked_at
                        && projectless.iter().any(|g| g.threads.iter().any(|x| x == id)),
                    activity: activity.get(id),
                };
                self.now_decor(t, place, remote_rows.get(id).copied(), key)
            };
            let (rows, now_entries, others) = now::now_list(
                list,
                &now::Now {
                    candidates: now_candidates(
                        projectless.as_ref(),
                        &projects,
                        threads.iter().chain(&section_threads),
                        &shares,
                        remote_scope.as_ref(),
                    )
                    .into_iter()
                    .map(|c| {
                        let id = c.thread.id.as_str();
                        // Counted here (only for an idle one); a paired
                        // computer's thread says by its status.
                        let count = || count_background_tasks(&host::thread_tasks(id));
                        let counts: Option<&dyn Fn() -> (usize, usize)> =
                            (!hal_sdk::is_remote(id)).then_some(&count);
                        now::Candidate {
                            asked: activity.get(id).is_some_and(host::ThreadState::asked),
                            tasks: now::Tasks::of(activity.get(id), counts),
                            ..c
                        }
                    })
                    .collect(),
                    titles: threads
                        .iter()
                        .chain(&section_threads)
                        .chain(
                            shares
                                .iter()
                                .flatten()
                                .flat_map(|s| s.threads.iter().map(|t| &t.summary)),
                        )
                        .filter_map(|t| Some((t.id.as_str(), t.title.as_deref()?)))
                        .collect(),
                    activity: &activity,
                    all_projects: project_scope.is_none(),
                    others: now::elsewhere(
                        other_projects.iter().map(|p| (p.name.as_str(), p.threads.as_slice())),
                        &threads.iter().map(|t| (t.id.as_str(), t)).collect(),
                        &activity,
                    ),
                    highlighted: highlighted_thread,
                    cursor: cursor.as_ref(),
                    now,
                    show_workers: self.show_workers,
                    decorate: &decorate,
                },
            );
            list = rows;
            entries = now_entries;
            others_row = others;
        } else if entries.is_empty() && (searching || project_scope.is_some()) {
            // "Now" says so itself.
            list =
                list.child(div().px(8.).py(6.).text_sm().text_color("text-faint").child(
                    if searching { "No threads match" } else { "No threads in this project" },
                ));
        }
        // A chooser whose row disappeared must no longer take the list's keys.
        self.project_menu.take_if(|menu| {
            !entries.iter().any(|(e, _)| matches!(e, Entry::Project(p) if *p == menu.path))
        });
        self.remote_project_menu.take_if(|path| {
            !entries.iter().any(|(e, _)| matches!(e, Entry::RemoteProject(p) if p == path))
        });
        self.remote_panel_menu.take_if(|reference| {
            !entries.iter().any(|(e, _)| matches!(e, Entry::RemotePanel(r) if r == reference))
        });
        self.moving.take_if(|moving| {
            !entries.iter().any(|(e, _)| {
                matches!(e, Entry::Thread(t) | Entry::RemoteThread(t) if *t == moving.thread)
            })
        });
        self.menu.take_if(|key| {
            // A waiting worker's copy on "Now" opens its own.
            let id = key.strip_prefix(now::NESTED).unwrap_or(key);
            !entries
                .iter()
                .any(|(e, _)| matches!(e, Entry::Thread(t) | Entry::RemoteThread(t) if t == id))
        });
        self.entries = entries;
        self.now_shown = now_tab;
        self.thread_folds = thread_folds;
        self.remote_needs_settings = remote_needs_settings;

        div()
            .size_full()
            .flex_col()
            // In the tiling layout these sit in the pane's header instead
            // (the `header` panel).
            .when(prop(view, "header").is_none(), |d| {
                let names = project_scope.as_deref().map(scope::project_names);
                d.child(new_buttons(
                    self.scope.button(view.id, names.as_ref().map(|(_, full)| full.as_str())),
                ))
            })
            .when(!searching, |d| d.child(now::tab_switch(!now_tab)))
            .child(list)
            .children(others_row)
            .when(cursor.is_some(), |d| d.child(self.key_hints()))
            .child(
                div()
                    .flex_none()
                    .border_t(1.)
                    .border_color("border")
                    .p(8.)
                    .flex_row()
                    .gap(4.)
                    .child(footer_button("sliders", "Settings", "settings"))
                    .child(footer_button("archive", "Archived", "archived")),
            )
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // Read them again on the next render.
            HostEvent::KeybindingsChanged => self.keys = None,
            // Another workspace on screen, one closed, or another layout
            // (switching layouts remounts the views; it sends nothing else).
            HostEvent::ChannelChanged(ch) if ch == hal_sdk::workspace::IDS_CHANNEL => {
                self.scope.refresh();
            }
            HostEvent::ViewsChanged => self.scope.refresh(),
            HostEvent::PluginsChanged => {
                self.plugin_names = None;
                self.scope.refresh();
            }
            HostEvent::ChannelChanged(ch) if ch == hal_sdk::remote::SERVERS_CHANNEL => {
                let servers = host::remote_servers();
                let has_servers = !servers.is_empty();
                if has_servers != self.subscribed_catalog {
                    self.subscribe(has_servers);
                }
                if remote::prune_collapse_keys(&mut self.remote_collapsed, &servers) {
                    self.save_remote_collapsed();
                }
                if remote::prune_folded_keys(&mut self.unfolded, &servers) {
                    self.save_unfolded();
                }
            }
            _ => {}
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let Some(event) = self.glance_event(event) else { return };
        let action = match event {
            // The thread list's own keys (it has the keyboard, not an input).
            UiEvent::InputKey((state, key)) if state.id.is_empty() => {
                if let Some(v) = view.filter(|v| v.surface != "settings")
                    && let Some(name) = self.keys.as_ref().and_then(|bindings| {
                        bindings.iter().find(|(_, keys)| keys.contains(&key)).map(|(name, _)| *name)
                    })
                    && !self.scope.menu_key(v.id, name)
                    && self.archive.is_none()
                {
                    self.key(name);
                }
                return;
            }
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::Dropped(drop) => {
                if let (Some(dragged), Some(target)) = (
                    drop.payload.strip_prefix("project:"),
                    drop.action.strip_prefix("drop-on-project:"),
                ) {
                    drop_project(dragged, target, drop.edge);
                }
                return;
            }
            UiEvent::ReferenceDropped(drop) => {
                if let Some(dragged) =
                    Ref::parse(&drop.payload).as_ref().and_then(|r| r.id_of(Ref::THREAD))
                {
                    if hal_sdk::is_remote(dragged) {
                        if let Some(target) = drop.action.strip_prefix("drop-on-thread:") {
                            drop_remote_thread(dragged, target, drop.edge);
                        } else if let Some(project) = drop.action.strip_prefix("pin-last:") {
                            if in_remote_project(project, dragged) {
                                host::pin_thread(dragged, None);
                            }
                        } else if let Some(project) = drop.action.strip_prefix("unpin-on:") {
                            if in_remote_project(project, dragged) {
                                host::unpin_thread(dragged);
                            }
                        } else if let Some(project) = drop.action.strip_prefix("thread-to-top:")
                            && in_remote_project(project, dragged)
                        {
                            host::pin_thread(dragged, Some(0));
                        }
                    } else if let Some(target) = drop.action.strip_prefix("drop-on-thread:") {
                        drop_thread(dragged, target, drop.edge);
                    } else if let Some(project) = drop.action.strip_prefix("pin-last:") {
                        if in_project(project, dragged) {
                            host::pin_thread(dragged, None);
                        }
                    } else if let Some(project) = drop.action.strip_prefix("unpin-on:") {
                        if in_project(project, dragged) {
                            host::unpin_thread(dragged);
                        }
                    } else if let Some(project) = drop.action.strip_prefix("thread-to-top:") {
                        // From another project: it moves to this one's folder.
                        // From this one: pinned, first. "No project" has no
                        // folder to move to.
                        if in_project(project, dragged) {
                            host::pin_thread(dragged, Some(0));
                        } else if project != NO_PROJECT {
                            move_thread(dragged, project);
                        }
                    }
                }
                return;
            }
            UiEvent::Timer(t) if t == "focus-open-folder" => {
                if let Some((_, text)) = &self.opening_folder {
                    host::set_input_text(remote::OPEN_FOLDER, text);
                    host::focus_input(remote::OPEN_FOLDER);
                }
                return;
            }
            UiEvent::InputChanged(state) if state.id == remote::OPEN_FOLDER => {
                if let Some((_, text)) = &mut self.opening_folder {
                    *text = state.text;
                }
                return;
            }
            UiEvent::InputSubmit(state) if state.id == remote::OPEN_FOLDER => {
                if let Some((_, text)) = &mut self.opening_folder {
                    *text = state.text;
                }
                self.open_remote_folder();
                return;
            }
            UiEvent::InputKey((state, key))
                if state.id == remote::OPEN_FOLDER && key == "escape" =>
            {
                self.opening_folder = None;
                return;
            }
            UiEvent::Timer(t) if t == "focus-rename" => {
                if let Some(rename) = &self.renaming {
                    host::set_input_text(RENAME, &rename.text);
                    host::focus_input(RENAME);
                }
                return;
            }
            UiEvent::FilesPicked((token, paths)) => {
                if let (Some(id), Some(folder)) = (token.strip_prefix("move:"), paths.first()) {
                    move_thread(id, folder);
                }
                if let (Some(project), Some(image)) = (token.strip_prefix(ICON_PICK), paths.first())
                {
                    host::set_project_icon(project, Some(image));
                }
                return;
            }
            UiEvent::Timer(t) if t.starts_with(AGES_TIMER) => {
                // Rendering after this sets the next one. One a build
                // before this one set is left to lapse.
                if self.ages_timer.as_ref() == Some(&t) {
                    self.ages_timer = None;
                }
                return;
            }
            UiEvent::Timer(t) if t == "leave" => {
                leave();
                return;
            }
            UiEvent::Timer(t) if t.starts_with("focus-panel:") => {
                if let Some(reference) = t.strip_prefix("focus-panel:") {
                    focus_panel(reference);
                }
                return;
            }
            UiEvent::Timer(t) if t == "focus-search" => {
                host::focus_input(SEARCH);
                return;
            }
            UiEvent::InputChanged(state) if state.id == SEARCH => {
                if let Some(archive) = &mut self.archive {
                    archive.query = state.text;
                    archive.confirm_delete = None;
                }
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == SEARCH && key == "escape" => {
                self.archive = None;
                return;
            }
            UiEvent::InputChanged(state) if state.id == FILTER => {
                self.filter = state.text;
                self.cursor = None;
                return;
            }
            // Esc clears it, then (when empty) goes back to the thread.
            UiEvent::InputKey((state, key)) if state.id == FILTER && key == "escape" => {
                if state.text.is_empty() {
                    leave();
                } else {
                    self.clear_filter();
                }
                return;
            }
            // ↓ goes down into the list, on its first thread.
            UiEvent::InputKey((state, key)) if state.id == FILTER && key == "down" => {
                self.focus_first();
                return;
            }
            // Enter opens the first thread it matches (else the first remote panel).
            UiEvent::InputSubmit(state) if state.id == FILTER => {
                let first_thread = self.entries.iter().find_map(|(e, _)| match e {
                    Entry::Thread(id) | Entry::RemoteThread(id) => Some(id.clone()),
                    _ => None,
                });
                if let Some(id) = first_thread {
                    host::open_navigate(&Ref::thread(&id).as_string());
                    host::set_timer(30, "leave");
                } else if let Some(reference) = self.entries.iter().find_map(|(e, _)| match e {
                    Entry::RemotePanel(r) => Some(r.clone()),
                    _ => None,
                }) {
                    host::open(&reference, Placement::Auto);
                    host::set_timer(30, &format!("focus-panel:{reference}"));
                }
                return;
            }
            UiEvent::InputChanged(state) if state.id == RENAME => {
                if let Some(rename) = &mut self.renaming {
                    rename.text = state.text;
                }
                return;
            }
            UiEvent::InputSubmit(state) if state.id == RENAME => {
                if let Some(rename) = self.renaming.take() {
                    host::rename_thread(&rename.thread, &state.text);
                }
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == RENAME && key == "escape" => {
                self.renaming = None;
                return;
            }
            UiEvent::InputFocus((id, focused)) if id == RENAME => {
                // Clicking away keeps the edit, as in Finder.
                if focused {
                    if let Some(rename) = &mut self.renaming {
                        rename.focused = true;
                    }
                } else if self.renaming.as_ref().is_some_and(|r| r.focused)
                    && let Some(rename) = self.renaming.take()
                {
                    host::rename_thread(&rename.thread, &rename.text);
                }
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "scope-menu" => {
                if let Some(v) = view {
                    self.sync_keys();
                    self.scope.toggle_menu(v.id);
                }
            }
            "close-scope" => self.scope.close_menu(),
            "scope-all" => self.scope.choose(false),
            glance::PANEL => self.toggle_glance(),
            "glance-open" => self.glance_act(glance::Act::Open(arg.to_owned(), false)),
            "toggle-workers" => self.set_show_workers(!self.show_workers),
            "show-workers" => self.set_show_workers(true),
            "hide-workers" => self.set_show_workers(false),
            "glance-open-choosing" => self.glance_act(glance::Act::Open(arg.to_owned(), true)),
            "scope-follow" => self.scope.choose(true),
            scope::FOLLOW => self.scope.toggle(),
            "sidebar-new-thread" if host::current_layout() == "hal.layouts/tiling" => {
                host::run_command("hal.layouts/new-thread-pane");
            }
            "sidebar-new-thread" | "new-thread" => start_new_thread(),
            "new-projectless-thread" => host::new_projectless_thread(false),
            "open-folder" => host::open_folder(),
            "new-in" if host::current_layout() == "hal.layouts/tiling" => {
                self.remote_project_menu = None;
                host::call_plugin("hal.layouts", "new-thread-pane", &[arg.to_owned()]);
            }
            "new-in" => {
                self.remote_project_menu = None;
                host::new_thread(Some(arg));
            }
            // Follow layout routing, replacing the pane when staying here;
            // ⌥-click: here, even if another workspace shows it.
            "select" => {
                self.menu = None;
                let here = host::click_modifiers().iter().any(|m| m == "alt");
                let reference = Ref::thread(arg).as_string();
                if here {
                    host::open(&reference, Placement::Replace);
                } else {
                    host::open_navigate(&reference);
                }
            }
            "open-here" => {
                self.menu = None;
                host::open(&Ref::thread(arg).as_string(), Placement::Replace);
            }
            // ⌘-click, or the menu: a new pane you place (⌘P's ghost);
            // ⌘⇧-click: a new tab in the pane last used.
            "open-choosing" => {
                self.menu = None;
                let reference = Ref::thread(arg).as_string();
                if host::click_modifiers().iter().any(|m| m == "shift") {
                    host::open_in_tab(&reference);
                } else {
                    host::open_choosing(&reference);
                }
            }
            "open-in-tab" => {
                self.menu = None;
                host::open_in_tab(&Ref::thread(arg).as_string());
            }
            "open-remote-panel" => {
                self.remote_panel_menu = None;
                let here = host::click_modifiers().iter().any(|m| m == "alt");
                host::open(arg, if here { Placement::Replace } else { Placement::Auto });
                host::set_timer(30, &format!("focus-panel:{arg}"));
            }
            "open-remote-panel-here" => {
                self.remote_panel_menu = None;
                host::open(arg, Placement::Replace);
                host::set_timer(30, &format!("focus-panel:{arg}"));
            }
            "open-remote-panel-choosing" => {
                self.remote_panel_menu = None;
                if host::click_modifiers().iter().any(|m| m == "shift") {
                    host::open_in_tab(arg);
                    host::set_timer(30, &format!("focus-panel:{arg}"));
                } else {
                    host::open_choosing(arg);
                }
            }
            "open-remote-panel-in-tab" => {
                self.remote_panel_menu = None;
                host::open_in_tab(arg);
                host::set_timer(30, &format!("focus-panel:{arg}"));
            }
            "row-menu" => {
                self.moving = None;
                self.remote_panel_menu = None;
                self.menu =
                    if self.menu.as_deref() == Some(arg) { None } else { Some(arg.to_owned()) };
            }
            // From the row's menu or its key: choose where to.
            "move-menu" => {
                self.menu = None;
                if !hal_sdk::is_remote(arg) || hal_sdk::remote::supports(arg, "move") {
                    self.moving = Some(Moving { thread: arg.to_owned(), cursor: 0 });
                }
            }
            // The command: the workspace's thread (or active thread in a
            // non-workspace layout), chosen in the list if it's showing, else
            // in a folder picker.
            "move-thread" => {
                let Some(id) = workspace_thread().filter(|id| !hal_sdk::is_remote(id)) else {
                    return;
                };
                // Its row shows the chooser: unfold its project.
                if let Some(project) =
                    host::projects().into_iter().find(|p| p.threads.contains(&id))
                {
                    self.collapsed.retain(|p| *p != project.path);
                } else if host::projectless().threads.contains(&id) {
                    self.collapsed.retain(|p| p != NO_PROJECT);
                }
                if self.focus() {
                    let row = Entry::Thread(id.clone());
                    if self.entries.iter().any(|(e, _)| *e == row) {
                        self.cursor = Some(row);
                        self.scroll_to_cursor();
                    }
                    self.moving = Some(Moving { thread: id, cursor: 0 });
                } else {
                    host::pick_folder(&format!("move:{id}"), "Move Here");
                }
            }
            "move-to" => {
                if let Some(moving) = self.moving.take() {
                    match move_choices(&moving.thread).get(position_of(arg)) {
                        Some(MoveChoice::Project { path, .. }) => move_thread(&moving.thread, path),
                        Some(MoveChoice::Other) => {
                            host::pick_folder(&format!("move:{}", moving.thread), "Move Here")
                        }
                        None => {}
                    }
                }
            }
            "close-move" => self.moving = None,
            // A chat with no project: its folder, which the app made.
            "reveal-folder" => {
                self.menu = None;
                if let Some(location) = host::thread_location(arg) {
                    host::open_url(&file_url(&location.dir));
                }
            }
            "close-menu" => self.menu = None,
            "project-menu" => {
                self.menu = None;
                self.moving = None;
                self.remote_project_menu = None;
                self.remote_panel_menu = None;
                let open = self.project_menu.take().is_some_and(|m| m.path == arg);
                if !open {
                    self.project_menu = Some(ProjectMenu { path: arg.to_owned(), confirm: false });
                }
            }
            "close-project-menu" => self.project_menu = None,
            "remote-project-menu" => {
                self.menu = None;
                self.moving = None;
                self.project_menu = None;
                self.remote_panel_menu = None;
                self.server_menu = None;
                self.remote_project_confirm = false;
                let same = self.remote_project_menu.as_deref() == Some(arg);
                self.remote_project_menu = (!same).then(|| arg.to_owned());
            }
            "close-remote-project-menu" => self.remote_project_menu = None,
            "remote-remove-project" => self.remote_project_confirm = true,
            "remote-remove-project-confirmed" => {
                self.remote_project_menu = None;
                host::remove_project(arg);
            }
            "remote-server-menu" => {
                self.menu = None;
                self.moving = None;
                self.project_menu = None;
                self.remote_project_menu = None;
                self.remote_panel_menu = None;
                let same = self.server_menu.as_deref() == Some(arg);
                self.server_menu = (!same).then(|| arg.to_owned());
            }
            "close-remote-server-menu" => self.server_menu = None,
            "remote-open-folder" => {
                self.server_menu = None;
                self.opening_folder = Some((arg.to_owned(), remote::OPEN_FOLDER_START.to_owned()));
                // Once the field has rendered.
                host::set_timer(30, "focus-open-folder");
            }
            "remote-open-folder-cancel" => self.opening_folder = None,
            "remote-open-folder-submit" => self.open_remote_folder(),
            "remote-panel-menu" => {
                self.menu = None;
                self.moving = None;
                self.project_menu = None;
                self.remote_project_menu = None;
                let same = self.remote_panel_menu.as_deref() == Some(arg);
                self.remote_panel_menu = (!same).then(|| arg.to_owned());
            }
            "close-remote-panel-menu" => self.remote_panel_menu = None,
            "project-settings" => {
                self.project_menu = None;
                open_project_settings(arg);
            }
            "set-project-icon" => {
                self.project_menu = None;
                // Not images-only: that filter leaves out SVG. The host
                // takes only image types.
                host::pick_files(&format!("{ICON_PICK}{arg}"), false);
            }
            "reset-project-icon" => {
                self.project_menu = None;
                host::set_project_icon(arg, None);
            }
            "clear-filter" => self.clear_filter(),
            // From the menu or the key: an empty project goes at once, one
            // with threads asks first (they're archived).
            "remove-project" => {
                let empty = host::projects()
                    .into_iter()
                    .find(|p| p.path == arg)
                    .is_none_or(|p| p.threads.is_empty());
                if empty {
                    self.project_menu = None;
                    host::remove_project(arg);
                } else {
                    self.menu = None;
                    self.moving = None;
                    self.project_menu = Some(ProjectMenu { path: arg.to_owned(), confirm: true });
                }
            }
            "remove-project-confirmed" => {
                self.project_menu = None;
                host::remove_project(arg);
            }
            // Its subthreads (and theirs) go with it.
            "archive" => {
                self.menu = None;
                // A paired computer's thread goes alone: that computer
                // keeps its subthreads.
                if !hal_sdk::is_remote(arg) {
                    for id in descendants(arg, &host::threads()) {
                        host::archive_thread(&id);
                    }
                }
                host::archive_thread(arg);
            }
            "tab-now" | "tab-all" => {
                self.cursor = None;
                // The rows under the pointer and with a menu are gone.
                self.hovered = None;
                self.menu = None;
                self.scope.set_all_threads(name == "tab-all");
            }
            "archived" => {
                if self.archive.take().is_none() {
                    self.archive = Some(Archive::default());
                    self.menu = None;
                    self.renaming = None;
                    // Once the field has rendered.
                    host::set_timer(30, "focus-search");
                }
            }
            "close-archive" => self.archive = None,
            // Restore and show it, back in the thread list.
            "restore-open" => {
                self.archive = None;
                host::unarchive_thread(arg);
                host::open_navigate(&Ref::thread(arg).as_string());
            }
            // Restore it, staying in the archive.
            "restore" => host::unarchive_thread(arg),
            "delete" => {
                if let Some(archive) = &mut self.archive {
                    archive.confirm_delete = Some(arg.to_owned());
                }
            }
            "delete-confirmed" => {
                if let Some(archive) = &mut self.archive {
                    archive.confirm_delete = None;
                }
                host::delete_thread(arg);
            }
            "delete-cancel" => {
                if let Some(archive) = &mut self.archive {
                    archive.confirm_delete = None;
                }
            }
            "fork" => {
                self.menu = None;
                host::fork_thread(arg);
            }
            "dismiss-ask" | "mark-asked" => {
                self.menu = None;
                let question = self.questions.get(arg).copied();
                if self.asks.set_dismissed(arg, question, name == "dismiss-ask") {
                    self.save_asks();
                }
            }
            "pin" => {
                self.menu = None;
                host::pin_thread(arg, None);
            }
            "unpin" => {
                self.menu = None;
                host::unpin_thread(arg);
            }
            "background" => {
                self.menu = None;
                host::set_thread_background(arg, true);
            }
            "foreground" => {
                self.menu = None;
                host::set_thread_background(arg, false);
            }
            "fold-thread" | "unfold-thread" => {
                self.menu = None;
                self.set_folded(arg, name == "fold-thread");
            }
            "rename-done" => {
                if let Some(rename) = self.renaming.take_if(|r| r.thread == arg) {
                    host::rename_thread(&rename.thread, &rename.text);
                }
            }
            "rename" => {
                self.menu = None;
                let title = if hal_sdk::is_remote(arg) {
                    if !hal_sdk::remote::supports(arg, "rename") {
                        return;
                    }
                    host::remote_thread_info(arg).and_then(|t| t.summary.title)
                } else {
                    host::threads().into_iter().find(|t| t.id == arg).and_then(|t| t.title)
                };
                self.renaming = Some(Rename {
                    thread: arg.to_owned(),
                    text: title.unwrap_or_default(),
                    focused: false,
                });
                // Once the editor has rendered.
                host::set_timer(30, "focus-rename");
            }
            "show-more" if !arg.is_empty() => self.toggle_more(arg),
            // The command: the workspace's local project (else the active
            // thread's in a non-workspace layout).
            "show-more" => {
                if let Some(project) = workspace_local_project()
                    .filter(|path| host::projects().iter().any(|p| p.path == *path))
                {
                    self.toggle_more(&project);
                }
            }
            "limit" => {
                self.limit = parse_limit(Some(arg));
                host::kv_set(LIMIT_KEY, Some(&self.limit.unwrap_or(0).to_string()));
            }
            "toggle-project" => {
                if let Some(ix) = self.collapsed.iter().position(|p| p == arg) {
                    self.collapsed.remove(ix);
                } else {
                    self.collapsed.push(arg.to_owned());
                }
            }
            "toggle-remote-collapse" => {
                if let Some(ix) = self.remote_collapsed.iter().position(|p| p == arg) {
                    self.remote_collapsed.remove(ix);
                } else if !arg.is_empty() {
                    self.remote_collapsed.push(arg.to_owned());
                }
                self.save_remote_collapsed();
            }
            "hover" => {
                // "hover:<id>:in" / "hover:<id>:out"
                if let Some((id, edge)) = arg.rsplit_once(':') {
                    if edge == "in" {
                        self.hovered = Some(id.to_owned());
                    } else if self.hovered.as_deref() == Some(id) {
                        self.hovered = None;
                    }
                }
            }
            "thread-up" | "thread-down" => {
                if let Some(id) = workspace_thread().filter(|id| {
                    host::thread_support(id, "organize") != host::OperationSupport::Unavailable
                }) {
                    step_thread(&id, name == "thread-down");
                }
            }
            "project-up" | "project-down" if self.scope.project().is_none() => {
                if let Some(project) = workspace_local_project() {
                    step_project(&project, name == "project-down");
                }
            }
            "settings" => open_settings(None),
            "open-computers" => open_settings(Some(hal_sdk::remote::REMOTE_SETTINGS)),
            "focus" => {
                self.focus();
            }
            _ => {}
        }
    }
}

impl Sidebar {
    /// Declare the topics the sidebar listens to. `Topic::Catalog` is only
    /// included while at least one paired computer exists, so local catalog
    /// churn (busy terminals, browser titles, recent visits) doesn't redraw
    /// the thread list when no computer is paired.
    fn subscribe(&mut self, with_catalog: bool) {
        self.subscribed_catalog = with_catalog;
        let mut list = vec![
            Interest::all(Topic::Threads),
            Interest::all(Topic::Views),
            Interest::all(Topic::Plugins),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Settings),
            // Paired computers, and which workspace is on screen (the scope
            // is per workspace).
            Interest::channels([hal_sdk::remote::SERVERS_CHANNEL, hal_sdk::workspace::IDS_CHANNEL]),
        ];
        if with_catalog {
            list.push(Interest::all(Topic::Catalog));
        }
        interests::subscribe(&list);
    }

    /// What one of `KEYS` is bound to now.
    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// Read the keys (on the first render, and after they were rebound) and
    /// claim them for the thread list.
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

    /// Give the thread list the keyboard, on the active thread's row.
    /// Give the thread list the keyboard, on the active thread. Whether the
    /// list is showing to take it.
    /// Empty the search field, showing every thread again.
    fn clear_filter(&mut self) {
        self.filter.clear();
        self.cursor = None;
        host::set_input_text(FILTER, "");
    }

    /// Give the list the keyboard, on its first thread or remote app panel
    /// (from the search field).
    fn focus_first(&mut self) {
        let list = Ref::panel("hal.sidebar/threads").as_string();
        let Some(view) = host::views().into_iter().find(|v| v.reference == list) else {
            return;
        };
        self.cursor = first_focus_entry(&self.entries).cloned();
        self.scroll_to_cursor();
        host::focus_view_itself(view.id);
    }

    fn focus(&mut self) -> bool {
        let list = Ref::panel("hal.sidebar/threads").as_string();
        let Some(view) = host::views().into_iter().find(|v| v.reference == list) else {
            return false;
        };
        self.archive = None;
        self.cursor = workspace_thread()
            .map(Entry::thread_entry)
            .filter(|active| self.entries.iter().any(|(row, _)| row == active))
            .or_else(|| self.entries.first().map(|(row, _)| row.clone()));
        self.scroll_to_cursor();
        host::focus_view_itself(view.id);
        true
    }

    /// Keep the cursor's row in view (`scroll_to_node` works for rows inside a
    /// long project or remote server section too).
    fn scroll_to_cursor(&self) {
        if let Some(entry) = &self.cursor {
            host::scroll_to_node(&entry.node_id());
        }
    }

    /// A key the thread list took (`set_view_keys`).
    fn key(&mut self, name: &str) {
        if name == "workers" {
            // Only Now lists them: in All threads nothing would change.
            if self.now_shown {
                self.set_show_workers(!self.show_workers);
            }
            return;
        }
        if name == "leave" {
            // View keys come before Esc closing a popup: close ours first.
            if self.menu.take().is_none()
                && self.moving.take().is_none()
                && self.project_menu.take().is_none()
                && self.remote_project_menu.take().is_none()
                && self.remote_panel_menu.take().is_none()
                && self.server_menu.take().is_none()
            {
                leave();
            }
            return;
        }
        // A project's menu asking to remove it: the open key confirms.
        if let Some(menu) = self.project_menu.as_ref().filter(|m| m.confirm) {
            if name == "open" {
                let act = action("remove-project-confirmed", &menu.path);
                self.handle(None, UiEvent::Action(act));
            }
            return;
        }
        // The move chooser has the keyboard while it's open.
        if let Some(moving) = &mut self.moving {
            let count = move_choices(&moving.thread).len();
            match name {
                "next" => moving.cursor = (moving.cursor + 1).min(count.saturating_sub(1)),
                "prev" => moving.cursor = moving.cursor.saturating_sub(1),
                "open" => {
                    let at = moving.cursor;
                    self.handle(None, UiEvent::Action(action("move-to", at)));
                }
                _ => {}
            }
            return;
        }
        let rows: Vec<&Entry> = self.entries.iter().map(|(e, _)| e).collect();
        let at = self.cursor.as_ref().and_then(|c| rows.iter().position(|e| *e == c));
        // No cursor yet (or its row is gone): start on the workspace's thread.
        let Some(at) = at else {
            let active = workspace_thread().map(Entry::thread_entry);
            self.cursor =
                active.filter(|a| rows.contains(&a)).or_else(|| rows.first().map(|e| (*e).clone()));
            return self.scroll_to_cursor();
        };
        let entry = rows[at].clone();
        // The local group it's in: a project's path, or `NO_PROJECT`.
        let project = (!entry.is_remote())
            .then(|| {
                rows[..=at].iter().rev().find_map(|e| match e {
                    Entry::Project(path) => Some(path.clone()),
                    Entry::NoProject => Some(NO_PROJECT.to_owned()),
                    _ => None,
                })
            })
            .flatten();
        let remote_project = matches!(entry, Entry::RemoteProject(_) | Entry::RemoteThread(_))
            .then(|| {
                rows[..=at].iter().rev().find_map(|e| match e {
                    Entry::RemoteProject(id) => Some(id.clone()),
                    _ => None,
                })
            })
            .flatten();
        let folded = |path: &str| self.collapsed.iter().any(|p| p == path);
        let remote_folded = |key: &str| self.remote_collapsed.iter().any(|p| p == key);
        let remote_proj_key = |id: &str| {
            hal_sdk::remote::server_id(id).map(|srv| remote::project_collapse_key(srv, id))
        };
        let remote_can_new = |proj_id: &str| {
            hal_sdk::remote::server_id(proj_id)
                .is_some_and(|srv| !self.remote_needs_settings.iter().any(|s| s == srv))
        };
        let act = match (name, &entry) {
            ("next", _) => return self.move_cursor(rows.get(at + 1).map(|e| (*e).clone())),
            ("prev", _) => return self.move_cursor(at.checked_sub(1).map(|ix| rows[ix].clone())),
            ("open", Entry::Thread(id) | Entry::RemoteThread(id)) => {
                // Then into it, once its pane shows it.
                host::set_timer(30, "leave");
                action("select", id)
            }
            ("open", Entry::RemoteServer(id))
                if self.remote_needs_settings.iter().any(|s| s == id) =>
            {
                "open-computers".to_owned()
            }
            ("open", Entry::RemoteServer(id)) => {
                action("toggle-remote-collapse", remote::server_collapse_key(id))
            }
            ("open", Entry::RemoteProject(id)) => match remote_proj_key(id) {
                Some(key) => action("toggle-remote-collapse", key),
                None => return,
            },
            ("open", Entry::RemotePanel(reference)) => action("open-remote-panel", reference),
            ("open", Entry::Project(path)) => action("toggle-project", path),
            ("open", Entry::NoProject) => action("toggle-project", NO_PROJECT),
            ("open", Entry::More(path)) => action("show-more", path),
            ("open-choosing", Entry::Thread(id) | Entry::RemoteThread(id)) => {
                action("open-choosing", id)
            }
            ("open-choosing", Entry::RemotePanel(reference)) => {
                action("open-remote-panel-choosing", reference)
            }
            ("fold", Entry::Project(path)) if !folded(path) => action("toggle-project", path),
            ("fold", Entry::NoProject) if !folded(NO_PROJECT) => {
                action("toggle-project", NO_PROJECT)
            }
            ("fold", Entry::Thread(id) | Entry::RemoteThread(id))
                if self.thread_fold(id) == Some(false) =>
            {
                action("fold-thread", id)
            }
            ("fold", Entry::RemoteThread(_)) => {
                let parent = rows[..at].iter().rev().find_map(|e| match e {
                    Entry::RemoteProject(_) | Entry::RemoteServer(_) => Some((*e).clone()),
                    _ => None,
                });
                return self.move_cursor(parent);
            }
            ("fold", Entry::RemoteProject(id)) => match remote_proj_key(id) {
                Some(key) if !remote_folded(&key) => action("toggle-remote-collapse", key),
                _ => {
                    let parent = rows[..at].iter().rev().find_map(|e| match e {
                        Entry::RemoteServer(_) => Some((*e).clone()),
                        _ => None,
                    });
                    return self.move_cursor(parent);
                }
            },
            ("fold", Entry::RemoteServer(id)) => {
                let key = remote::server_collapse_key(id);
                if !remote_folded(&key) {
                    action("toggle-remote-collapse", key)
                } else {
                    return;
                }
            }
            ("fold", Entry::RemotePanel(_)) => {
                let parent = rows[..at].iter().rev().find_map(|e| match e {
                    Entry::RemoteServer(_) => Some((*e).clone()),
                    _ => None,
                });
                return self.move_cursor(parent);
            }
            ("fold", _) => {
                let header = project
                    .map(|p| if p == NO_PROJECT { Entry::NoProject } else { Entry::Project(p) });
                return self.move_cursor(header);
            }
            ("unfold", Entry::Project(path)) if folded(path) => action("toggle-project", path),
            ("unfold", Entry::NoProject) if folded(NO_PROJECT) => {
                action("toggle-project", NO_PROJECT)
            }
            ("unfold", Entry::RemoteServer(id)) => {
                let key = remote::server_collapse_key(id);
                if remote_folded(&key) {
                    action("toggle-remote-collapse", key)
                } else {
                    return;
                }
            }
            ("unfold", Entry::RemoteProject(id)) => match remote_proj_key(id) {
                Some(key) if remote_folded(&key) => action("toggle-remote-collapse", key),
                _ => return,
            },
            ("unfold", Entry::Thread(id) | Entry::RemoteThread(id))
                if self.thread_fold(id) == Some(true) =>
            {
                action("unfold-thread", id)
            }
            ("new-in", _) => match project {
                Some(path) if path == NO_PROJECT => "new-projectless-thread".to_owned(),
                Some(path) => action("new-in", &path),
                None => match remote_project.filter(|p| remote_can_new(p)) {
                    Some(id) => action("new-in", &id),
                    None => return,
                },
            },
            ("rename", Entry::Thread(id)) => action("rename", id),
            ("fork", Entry::Thread(id)) => action("fork", id),
            ("move", Entry::Thread(id)) => action("move-menu", id),
            ("archive", Entry::Project(path)) => action("remove-project", path),
            ("archive", Entry::Thread(id)) => {
                // Stay on the list: the row after it, else the one before.
                let next =
                    rows.get(at + 1).or_else(|| at.checked_sub(1).and_then(|ix| rows.get(ix)));
                self.cursor = next.map(|e| (*e).clone());
                action("archive", id)
            }
            _ => return,
        };
        self.handle(None, UiEvent::Action(act));
    }

    /// The list's keys, as bound now, in a faint line (while it has the
    /// keyboard).
    fn key_hints(&self) -> El {
        let key = |name: &str| {
            self.keys_of(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default()
        };
        let hints: Vec<String> = match &self.cursor {
            Some(Entry::RemoteServer(id)) if self.remote_needs_settings.iter().any(|s| s == id) => {
                vec![
                    format!("{}{} move", key("prev"), key("next")),
                    format!("{} Settings → Remote", key("open")),
                ]
            }
            Some(Entry::RemoteServer(_)) => vec![
                format!("{}{} move", key("prev"), key("next")),
                format!("{}{} fold", key("fold"), key("unfold")),
            ],
            Some(Entry::RemoteProject(_)) => vec![
                format!("{}{} move", key("prev"), key("next")),
                format!("{}{} fold", key("fold"), key("unfold")),
                format!("{} new", key("new-in")),
            ],
            Some(Entry::RemoteThread(_)) => vec![
                format!("{}{} move", key("prev"), key("next")),
                format!("{} open", key("open")),
                format!("{} new", key("new-in")),
            ],
            Some(Entry::RemotePanel(_)) => vec![
                format!("{}{} move", key("prev"), key("next")),
                format!("{} open", key("open")),
            ],
            _ => thread_hint_keys(self.now_shown, self.show_workers)
                .into_iter()
                .map(|(keys, what)| {
                    format!("{} {what}", keys.iter().map(|k| key(k)).collect::<String>())
                })
                .collect(),
        };
        div()
            .flex_none()
            .px(12.)
            .py(4.)
            .text_xs()
            .text_color("text-faint")
            .truncate()
            .child(hints.join(" · "))
    }

    fn move_cursor(&mut self, to: Option<Entry>) {
        if to.is_some() {
            self.cursor = to;
            self.scroll_to_cursor();
        }
    }
}

/// The keys a local thread's hint line names, with what they do. "Now" has
/// no folds and no projects to start a thread in.
fn thread_hint_keys(now: bool, workers: bool) -> Vec<(&'static [&'static str], &'static str)> {
    let mut hints: Vec<(&'static [&'static str], &'static str)> =
        vec![(&["prev", "next"], "move"), (&["open"], "open")];
    if now {
        hints.push((&["workers"], if workers { "hide workers" } else { "show workers" }));
    }
    if !now {
        hints.push((&["fold", "unfold"], "fold"));
    }
    hints.extend([
        (&["rename"][..], "rename"),
        (&["move"][..], "move to project"),
        (&["archive"][..], "archive"),
    ]);
    if !now {
        hints.push((&["new-in"], "new"));
    }
    hints
}

/// What [`WORKERS_KEY`] holds for `show`: nothing for the default (hidden).
fn saved_workers(show: bool) -> Option<&'static str> {
    show.then_some("1")
}

/// Whether [`WORKERS_KEY`]'s `saved` value shows the workers.
fn workers_shown(saved: Option<&str>) -> bool {
    saved == Some("1")
}

/// Hand the keyboard back to the workspace's thread pane (if shown on screen).
fn leave() {
    let Some(active) = workspace_thread() else { return };
    let thread = Ref::thread(active).as_string();
    if let Some(view) = host::views().into_iter().find(|v| v.reference == thread) {
        host::focus_view(view.id);
    }
}

/// Hand the keyboard to the pane showing `reference` (if shown on screen).
fn focus_panel(reference: &str) {
    if let Some(view) = host::views().into_iter().find(|v| v.reference == reference) {
        host::focus_view(view.id);
    }
}

/// The reference of the focused view if it is a context-free remote app panel
/// (`remote:<server>:panel:<plugin>/<panel>`, with no `#ctx=`), so only that
/// sidebar row is highlighted active. Context-carrying panels (e.g. a remote
/// thread's Files or Changes pane) have no sidebar row and leave the active
/// thread highlighted.
fn focused_remote_panel_ref(views: &[ViewEntry], focused: Option<u64>) -> Option<&str> {
    let fid = focused?;
    views
        .iter()
        .find(|v| {
            v.id == fid
                && !v.reference.contains("#ctx=")
                && hal_sdk::remote::computer_reference(&v.reference)
                    .is_some_and(|(_, inner)| inner.starts_with("panel:"))
        })
        .map(|v| v.reference.as_str())
}

/// First entry that ↓ from the sidebar search field lands on: the first
/// matching thread or remote app panel, falling back to the first entry.
fn first_focus_entry(entries: &[(Entry, usize)]) -> Option<&Entry> {
    entries
        .iter()
        .map(|(e, _)| e)
        .find(|e| matches!(e, Entry::Thread(_) | Entry::RemoteThread(_) | Entry::RemotePanel(_)))
        .or_else(|| entries.first().map(|(e, _)| e))
}

/// Where an interactive sidebar "New thread" command should start its thread.
#[derive(Clone, Debug, PartialEq, Eq)]
enum NewThreadTarget {
    /// Start a new thread in this project (local folder path or qualified
    /// `remote:` project id).
    Project(String),
    /// Non-workspace layout with no active thread project: let the host pick
    /// its default.
    HostDefault,
    /// No project to go by: a chat with no project, rather than reaching
    /// for another workspace's active thread. An untagged workspace showing
    /// a local thread with no project (one in the "No project" group), or an
    /// empty one with zero or several projects.
    Projectless,
    /// Untagged workspace showing an offline remote thread whose owning
    /// project isn't cached yet: notify the user rather than opening a local
    /// folder.
    None,
}

fn start_new_thread() {
    match resolve_new_thread_target(
        workspace::here(),
        host::active_thread,
        |t| workspace::Here::Thread(t.to_owned()).project(),
        || sole_project_in(&host::projects(), &hal_sdk::remote::usable_remote_projects()),
    ) {
        NewThreadTarget::Project(project) => host::new_thread(Some(&project)),
        NewThreadTarget::HostDefault => host::new_thread(None),
        NewThreadTarget::Projectless => host::new_projectless_thread(false),
        NewThreadTarget::None => notify_remote_project_unknown(),
    }
}

fn notify_remote_project_unknown() {
    let spec = NotificationSpec {
        key: "new-thread:remote-project-unknown".into(),
        kind: "info".into(),
        title: "Can't start a thread here".into(),
        body: Some("That computer hasn't shared its projects yet.".into()),
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't notify about remote project: {err}"));
    }
}

/// Pure core of [`start_new_thread`], parameterized for unit tests.
fn resolve_new_thread_target(
    here: workspace::Here,
    active_thread: impl FnOnce() -> Option<String>,
    project_of: impl Fn(&str) -> Option<String>,
    sole_project: impl FnOnce() -> Option<String>,
) -> NewThreadTarget {
    match here {
        workspace::Here::Project(project) => NewThreadTarget::Project(project),
        workspace::Here::Thread(thread) => {
            if let Some(project) = project_of(&thread) {
                return NewThreadTarget::Project(project);
            }
            if hal_sdk::is_remote(&thread) {
                return NewThreadTarget::None;
            }
            // A chat with no project: the next one has none either.
            NewThreadTarget::Projectless
        }
        workspace::Here::Nothing => {
            sole_project().map_or(NewThreadTarget::Projectless, NewThreadTarget::Project)
        }
        workspace::Here::Unknown => active_thread()
            .and_then(|t| project_of(&t))
            .map_or(NewThreadTarget::HostDefault, NewThreadTarget::Project),
    }
}

/// If there is exactly one usable project across local projects and paired
/// computers, return its path or qualified `remote:` id.
fn sole_project_in(projects: &[Project], remote_projects: &[String]) -> Option<String> {
    let mut iter =
        projects.iter().map(|p| p.path.as_str()).chain(remote_projects.iter().map(String::as_str));
    let only = iter.next()?;
    iter.next().is_none().then(|| only.to_owned())
}

/// Whether `thread` is still alive: remote threads stay alive unless confirmed
/// removed/forgotten; local threads must still be known to [`host::thread`].
fn thread_alive(thread: &str) -> bool {
    if hal_sdk::is_remote(thread) {
        !matches!(
            host::thread_presence(thread),
            host::Existence::Removed | host::Existence::Forgotten
        )
    } else {
        host::thread(thread).is_some()
    }
}

/// An alive thread currently shown on screen in `views`, preferring `active`
/// if it is among the mounted views (never returning an offscreen thread).
fn onscreen_thread(
    views: &[ViewEntry],
    active: Option<&str>,
    is_alive: impl Fn(&str) -> bool,
) -> Option<String> {
    let thread_of = |v: &ViewEntry| {
        Ref::parse(&v.reference)
            .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
            .filter(|t| !t.is_empty() && is_alive(t))
    };
    if let Some(active) = active
        && is_alive(active)
        && views
            .iter()
            .any(|v| Ref::parse(&v.reference).is_some_and(|r| r.id_of(Ref::THREAD) == Some(active)))
    {
        return Some(active.to_owned());
    }
    views.iter().find_map(thread_of)
}

/// The alive thread visible in the current workspace, even if it belongs to a
/// different project than the workspace's tag.
fn shown_workspace_thread() -> Option<String> {
    host::current_workspace()
        .and_then(|c| c.thread)
        .filter(|t| thread_alive(t))
        .or_else(|| onscreen_thread(&host::views(), host::active_thread().as_deref(), thread_alive))
}

/// The thread a workspace-aware sidebar command acts on.
fn workspace_thread() -> Option<String> {
    command_thread_of(workspace::here(), shown_workspace_thread, host::active_thread)
}

fn command_thread_of(
    here: workspace::Here,
    shown: impl FnOnce() -> Option<String>,
    active_thread: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match here {
        workspace::Here::Thread(thread) => Some(thread),
        workspace::Here::Project(_) => shown(),
        workspace::Here::Nothing => None,
        workspace::Here::Unknown => active_thread(),
    }
}

/// The local project path a workspace-aware sidebar command acts on
/// (`show-more`, `project-up`, `project-down`), including a project-tagged
/// workspace showing no thread.
fn workspace_local_project() -> Option<String> {
    command_local_project_of(workspace::here(), host::active_thread, |t| {
        workspace::Here::Thread(t.to_owned()).local_project()
    })
}

fn command_local_project_of(
    here: workspace::Here,
    active_thread: impl FnOnce() -> Option<String>,
    local_project_of: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    match here {
        workspace::Here::Project(project) => (!hal_sdk::is_remote(&project)).then_some(project),
        workspace::Here::Thread(thread) => {
            (!hal_sdk::is_remote(&thread)).then(|| local_project_of(&thread)).flatten()
        }
        workspace::Here::Nothing => None,
        workspace::Here::Unknown => {
            active_thread().filter(|t| !hal_sdk::is_remote(t)).and_then(|t| local_project_of(&t))
        }
    }
}

/// Whether a pane shows a thread or remote panel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    /// A pane on screen.
    Here,
    /// Only a tab that isn't on screen: behind another, or in another
    /// workspace (`host::offscreen`).
    Elsewhere,
    No,
}

impl Shown {
    fn of(thread: &str, open: &[String], elsewhere: &[String]) -> Self {
        let has = |list: &[String]| list.iter().any(|t| t == thread);
        if has(open) {
            Shown::Here
        } else if has(elsewhere) {
            Shown::Elsewhere
        } else {
            Shown::No
        }
    }

    fn of_ref(reference: &str, views: &[ViewEntry], offscreen: &[String]) -> Self {
        if views.iter().any(|v| v.reference == reference) {
            Shown::Here
        } else if offscreen.iter().any(|r| r == reference) {
            Shown::Elsewhere
        } else {
            Shown::No
        }
    }
}

impl Sidebar {
    /// Fold thread `id`'s subthreads away, or bring them back: unfolding
    /// it unfolds the threads it's under too, since their folds hide its
    /// subthreads as well. Saved, for threads that are still around.
    fn set_folded(&mut self, id: &str, fold: bool) {
        let threads = host::threads();
        if fold {
            self.unfolded.retain(|f| f != id);
        } else {
            let mut at = Some(id);
            // A cycle can't come from the host, but don't loop on one.
            for _ in 0..=threads.len() {
                let Some(id) = at else { break };
                if !self.unfolded.iter().any(|f| f == id) {
                    self.unfolded.push(id.to_owned());
                }
                at = threads.iter().find(|t| t.id == id).and_then(|t| match &t.parent {
                    Some(ThreadParent::Thread(parent)) => Some(parent.as_str()),
                    _ => None,
                });
            }
        }
        let live_servers = host::remote_servers();
        self.unfolded.retain(|f| {
            if let Some(server) = hal_sdk::remote::server_id(f) {
                live_servers.iter().any(|s| s.id == server)
            } else {
                threads.iter().any(|t| &t.id == f)
            }
        });
        self.save_unfolded();
    }

    fn save_unfolded(&self) {
        let saved = (!self.unfolded.is_empty()).then(|| self.unfolded.join("\n"));
        host::kv_set(UNFOLDED_KEY, saved.as_deref());
    }

    /// Whether thread `id`'s subthreads are folded away, if it's listed
    /// with some.
    fn thread_fold(&self, id: &str) -> Option<bool> {
        self.thread_folds.iter().find(|(t, _)| t == id).map(|(_, folded)| *folded)
    }

    /// Open the folder typed under a computer's header there, as a project.
    /// The project shows in its section once that computer lists it; a
    /// toast says why if it can't. Nothing typed yet (or only `~`): the
    /// field stays.
    fn open_remote_folder(&mut self) {
        let Some((server, text)) =
            self.opening_folder.take_if(|(_, t)| !matches!(t.trim(), "" | "~" | "~/"))
        else {
            return;
        };
        host::add_project(&remote::folder(&server, text.trim()));
    }

    /// Show all of a project's threads, or back to the limit.
    fn toggle_more(&mut self, project: &str) {
        if let Some(ix) = self.expanded.iter().position(|p| p == project) {
            self.expanded.remove(ix);
        } else {
            self.expanded.push(project.to_owned());
        }
        session::save(EXPANDED_KEY, &self.expanded);
    }

    /// Settings → Sidebar.
    fn settings(&self, hl: Option<&str>) -> El {
        let option = |label: String, on: bool, value: String| {
            div()
                .flex_1()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(10.)
                .py(8.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(action("limit", value))
                .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
                .child(text(label).text_sm())
        };
        let limits =
            LIMITS.iter().map(|&n| option(n.to_string(), self.limit == Some(n), n.to_string()));
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Threads shown per project", hl == Some("thread-limit")))
            .child(
                text(
                    "A project with more threads than this shows the first ones and a \"Show more\" \
                     row for the rest. Subthreads count with the thread that started them. The \
                     thread you're in, and any that's working or waiting for you, always show.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .children(limits)
                    .child(option("All".into(), self.limit.is_none(), "0".into())),
            )
    }

    /// `active`: the thread you're in; `shown`: whether a pane shows it.
    /// `place`: where it sits in the list. `location`: where it works (its
    /// branch shows when that's a git worktree).
    /// `cursor`: the keyboard is on it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a row's own facts, each worked out once per render by the caller"
    )]
    fn thread_row(
        &self,
        thread: &ThreadSummary,
        place: Place,
        location: Option<&WorkLocation>,
        active: bool,
        shown: Shown,
        cursor: bool,
        now: u64,
    ) -> El {
        let open = shown == Shown::Here;
        let hovered = self.hovered.as_deref() == Some(&thread.id);
        let indent = INDENT * place.row.depth.min(MAX_DEPTH) as f32;
        let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
        let running = place.running();
        let needs_you = place.need().is_some();
        // Amber and green on the row mean only "needs you" and "finished".
        let idle = !needs_you && !running && !place.unseen();
        // Idle, with work still going in the background (subagents, commands,
        // monitors): shown as quiet orthogonal chips, never hiding turn state.
        let (bg_agents, bg_commands) =
            if running { (0, 0) } else { count_background_tasks(&host::thread_tasks(&thread.id)) };
        let renaming = self.renaming.as_ref().is_some_and(|r| r.thread == thread.id);
        // The plugin that started it, if one did: named quietly after the title.
        let started_by = match &thread.parent {
            Some(ThreadParent::Plugin(id)) => {
                Some(plugin_name(self.plugin_names.as_deref().unwrap_or(&[]), id))
            }
            _ => None,
        };
        div()
            .id(Entry::Thread(thread.id.clone()).node_id())
            .relative()
            .flex_row()
            .items_center()
            .gap(8.)
            .pl(28. + indent)
            .pr(6.)
            .py(5.)
            .rounded(6.)
            .text_sm()
            .when(needs_you && !active, |d| d.bg("warning-soft"))
            .when(needs_you, |d| d.child(now::needs_you_bar()))
            .when(active, |d| d.bg("surface-raised").text_color("text"))
            .when(!active && open, |d| d.text_color("text"))
            .when(!active && !open, |d| d.text_color("text-muted"))
            // Fold its subthreads away, or bring them back.
            .when(place.row.subthreads > 0 && !renaming, |d| {
                d.child(
                    // Centered on the row, whatever its text's height.
                    div()
                        .absolute()
                        .left(indent)
                        .top(0.)
                        .bottom(0.)
                        .flex_row()
                        .items_center()
                        .child(
                            icon_button(if place.folded() {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(14.)
                            .tooltip(if place.folded() {
                                "Expand subthreads"
                            } else {
                                "Collapse subthreads"
                            })
                            .on_click(place.fold_action(&thread.id)),
                        ),
                )
            })
            .when(open, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(15. + indent)
                        .top(0.)
                        .bottom(0.)
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .size(5.)
                                .rounded_full()
                                .bg(if active { "accent" } else { "text-faint" })
                                .tooltip("Open in a pane"),
                        ),
                )
            })
            // A ring: a click goes to that workspace, ⌥-click opens it here.
            .when(shown == Shown::Elsewhere, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(14. + indent)
                        .top(0.)
                        .bottom(0.)
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .size(7.)
                                .rounded_full()
                                .border_1()
                                .border_color("text-faint")
                                .tooltip(format!(
                                    "Open in another tab or workspace ({} opens it here)",
                                    hal_sdk::util::with_modifiers("alt", "click")
                                )),
                        ),
                )
            })
            // Only the background: a text color would override the marks'.
            .hover(|s| s.bg("surface-hover"))
            .when(cursor, |d| d.bg("selection").text_color("text"))
            .on_click(action("select", &thread.id))
            .on_cmd_click(action("open-choosing", &thread.id))
            .on_right_click(action("row-menu", &thread.id))
            .on_hover(action("hover", &thread.id))
            // Drag onto a pane: its center shows the thread there, an edge splits.
            // Onto another thread in its project: it moves there. The
            // title labels the drag.
            .when(!renaming, |d| {
                d.draggable_reference(Ref::thread(thread.id.clone())).tooltip(title.clone())
            })
            .reference_drop_target(action("drop-on-thread", &thread.id))
            .when(thread.plugin_source.is_some(), |d| {
                d.child(icon("puzzle").size(12.).text_color("accent"))
            })
            .child(if renaming {
                div()
                    .flex_1()
                    .min_w_0()
                    .on_click_outside(action("rename-done", &thread.id))
                    .child(text_input(RENAME, "Thread title").max_lines(1).intercept(&["escape"]))
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    // A chat with no project keeps its title: its folder
                    // is the app's, nothing to show.
                    .when_some(location.filter(|_| !place.projectless), |d, loc| {
                        d.tooltip(format!("In {}", loc.dir))
                    })
                    .child(title)
            })
            // In a linked worktree: its branch, quietly after the title, its
            // icon saying whether it's merged.
            .when_some(
                location.filter(|l| l.worktree && !renaming && !place.projectless).and_then(|l| {
                    let branch = l.branch.clone().or_else(|| l.commit.clone())?;
                    Some((branch, l.worktree_status))
                }),
                |d, (branch, status)| d.child(branch_chip(branch, status, idle)),
            )
            .when_some(started_by.filter(|_| !renaming), |d, name| d.child(started_by_label(name)))
            .when(thread.background && !renaming && hovered, |d| d.child(background_bell()))
            // Folded: how many subthreads it hides.
            .when(place.row.hidden > 0 && !renaming, |d| {
                let hidden = place.row.hidden;
                d.child(
                    div()
                        .flex_none()
                        .px(5.)
                        .rounded_full()
                        .bg("surface-raised")
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(if hidden == 1 {
                            "1 subthread hidden".to_owned()
                        } else {
                            format!("{hidden} subthreads hidden")
                        })
                        .child(hidden.to_string()),
                )
            })
            // Idle with background work: quiet orthogonal chips before the
            // primary turn-state mark (or relative age).
            .when(!renaming && !hovered && bg_agents > 0, |d| {
                d.child(background_agent_chip(bg_agents))
            })
            .when(!renaming && !hovered && bg_commands > 0, |d| {
                d.child(background_command_chip(bg_commands))
            })
            .child(if renaming {
                div()
            } else if let Some(need) = place.need() {
                thread_need_mark(need)
            } else if running {
                thread_working_mark()
            } else if !hovered && place.activity.is_some_and(host::ThreadState::asked) {
                asks::asked_mark()
            } else if !hovered && let Some(mark) = idle_mark(place.unseen(), place.subthreads()) {
                mark
            } else if hovered {
                hover_buttons(thread)
            } else {
                // Its subthreads' activity counts, as for its place.
                text(util::short_age(now.saturating_sub(place.row.latest)))
                    .text_xs()
                    .text_color("text-faint")
            })
            .when(self.menu.as_deref() == Some(thread.id.as_str()), |d| {
                d.child(row_menu(thread, place, self.ask_item(&thread.id)))
            })
            .when_some(self.moving.as_ref().filter(|m| m.thread == thread.id), |d, m| {
                d.child(move_menu(m))
            })
    }

    /// A "Now" row's [`now::Decor`]: what its tree row would show on hover,
    /// and its menus. `remote`: its paired computer's record, for a thread
    /// there. `key`: what its hover and menu go by ([`now::Now::decorate`]).
    /// Reads its location and tasks only while hovered.
    fn now_decor(
        &self,
        thread: &ThreadSummary,
        place: Place,
        remote: Option<&RemoteThread>,
        key: &str,
    ) -> now::Decor {
        let id = thread.id.as_str();
        // A waiting worker's copy (its key isn't its id) leaves the editors
        // to its own row.
        let own = key == id;
        let hovered = self.hovered.as_deref() == Some(key);
        let renaming = own && self.renaming.as_ref().is_some_and(|r| r.thread == id);
        let mut info = Vec::new();
        if hovered && !renaming {
            let idle = place.need().is_none() && !place.running() && !place.unseen();
            let branch = match remote {
                Some(rt) => rt.branch.clone().map(|b| (b, rt.worktree_status)),
                None => host::thread_location(id)
                    .filter(|l| l.worktree && !place.projectless)
                    .and_then(|l| Some((l.branch.or(l.commit)?, l.worktree_status))),
            };
            info.extend(branch.map(|(b, status)| branch_chip(b, status, idle)));
            if let Some(ThreadParent::Plugin(p)) = &thread.parent {
                info.push(started_by_label(plugin_name(
                    self.plugin_names.as_deref().unwrap_or(&[]),
                    p,
                )));
            }
            // Its background tasks' chips are on the row itself ([`now::Tasks`]).
            info.extend(thread.background.then(background_bell));
        }
        let menu = (self.menu.as_deref() == Some(key)).then(|| match remote {
            Some(rt) => remote::row_menu(
                thread,
                false,
                host::remote_pinned(&rt.project).iter().any(|p| p == id),
                0,
                false,
                remote::MenuCaps::for_thread(id),
                self.ask_item(id),
            ),
            None => row_menu(thread, place, self.ask_item(id)),
        });
        let moving = self.moving.as_ref().filter(|m| own && m.thread == id).map(move_menu);
        now::Decor {
            hovered,
            renaming,
            info,
            buttons: match remote {
                None => {
                    Some(hover_buttons(thread).children(self.asked(id).then(|| dismiss_button(id))))
                }
                Some(_) => self.asked(id).then(|| dismiss_button(id)),
            },
            overlay: menu.or(moving),
        }
    }

    /// It ended on a question the user hasn't dismissed.
    fn asked(&self, id: &str) -> bool {
        self.asks.asked(id, self.questions.get(id).copied())
    }

    /// A row menu's "Dismiss question" or "Mark as asked", for a thread
    /// that ended on a question.
    fn ask_item(&self, id: &str) -> Option<El> {
        let ask = self.asks.menu(id, self.questions.get(id).copied())?;
        let (label, act) =
            if ask { ("Dismiss question", "dismiss-ask") } else { ("Mark as asked", "mark-asked") };
        Some(ui::menu_item(label).on_click(action(act, id)).into())
    }

    /// Saves the dismissals, dropping those of threads that are gone for
    /// good (never one whose computer is only offline or syncing).
    fn save_asks(&mut self) {
        let gone = |id: &str| {
            matches!(
                host::thread_presence(id),
                host::Existence::Removed | host::Existence::Forgotten
            )
        };
        host::kv_set(DISMISSED_KEY, self.asks.saved(&gone).as_deref());
        self.asks.publish();
        self.glance.invalidate();
    }

    /// Show the background workers in Now and At a glance, or hide them,
    /// and remember it.
    fn set_show_workers(&mut self, show: bool) {
        self.show_workers = show;
        host::kv_set(WORKERS_KEY, saved_workers(show));
        self.glance.invalidate();
    }

    fn save_remote_collapsed(&self) {
        let saved = (!self.remote_collapsed.is_empty()).then(|| self.remote_collapsed.join("\n"));
        host::kv_set(REMOTE_COLLAPSED_KEY, saved.as_deref());
    }

    /// A remote thread row: matches local rows' look, with server unseen dots,
    /// this computer's own pins, subthread folding, and context menu driven by
    /// `thread-support`.
    #[expect(
        clippy::too_many_arguments,
        reason = "a row's own facts, each worked out once per render by the caller"
    )]
    fn remote_thread_row(
        &self,
        node_id: String,
        rt: &RemoteThread,
        place: Place<'_>,
        server_name: &str,
        active: bool,
        shown: Shown,
        cursor: bool,
        now: u64,
    ) -> El {
        let thread = &rt.summary;
        let open = shown == Shown::Here;
        let renaming = self.renaming.as_ref().is_some_and(|r| r.thread == thread.id);
        let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
        let indent = INDENT * place.row.depth.min(MAX_DEPTH) as f32;
        let hovered = self.hovered.as_deref() == Some(&thread.id);
        let needs_you = place.need().is_some();
        let idle = !needs_you && !place.running() && !place.unseen();
        let tip = if rt.path.is_empty() {
            format!("On {server_name}")
        } else {
            format!("On {server_name} · {}", rt.path)
        };
        div()
            .id(node_id)
            .relative()
            .flex_row()
            .items_center()
            .gap(8.)
            .pl(28. + indent)
            .pr(6.)
            .py(5.)
            .rounded(6.)
            .text_sm()
            .when(needs_you && !active, |d| d.bg("warning-soft"))
            .when(needs_you, |d| d.child(now::needs_you_bar()))
            .when(active, |d| d.bg("surface-raised").text_color("text"))
            .when(!active && open, |d| d.text_color("text"))
            .when(!active && !open, |d| d.text_color("text-muted"))
            .when(open, |d| {
                d.child(
                    div().absolute().left(15.).top(0.).bottom(0.).flex_row().items_center().child(
                        div()
                            .size(5.)
                            .rounded_full()
                            .bg(if active { "accent" } else { "text-faint" })
                            .tooltip("Open in a pane"),
                    ),
                )
            })
            .when(shown == Shown::Elsewhere, |d| {
                d.child(
                    div().absolute().left(14.).top(0.).bottom(0.).flex_row().items_center().child(
                        div()
                            .size(7.)
                            .rounded_full()
                            .border_1()
                            .border_color("text-faint")
                            .tooltip(format!(
                                "Open in another tab or workspace ({} opens it here)",
                                hal_sdk::util::with_modifiers("alt", "click")
                            )),
                    ),
                )
            })
            .when(place.row.subthreads > 0, |d| {
                let folded = place.folded();
                let glyph = if folded { "chevron-right" } else { "chevron-down" };
                let label = if folded { "Expand subthreads" } else { "Collapse subthreads" };
                d.child(
                    div()
                        .absolute()
                        .left(12. + indent)
                        .top(0.)
                        .bottom(0.)
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .id(format!("fold-{}", thread.id))
                                .size(14.)
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(4.)
                                .text_color("text-faint")
                                .hover(|s| s.bg("surface-hover").text_color("text"))
                                .tooltip(label)
                                .on_click(place.fold_action(&thread.id))
                                .child(icon(glyph).size(10.)),
                        ),
                )
            })
            // Only the background: a text color would override the marks'.
            .hover(|s| s.bg("surface-hover"))
            .when(cursor, |d| d.bg("selection").text_color("text"))
            .on_click(action("select", &thread.id))
            .on_cmd_click(action("open-choosing", &thread.id))
            .on_right_click(action("row-menu", &thread.id))
            .on_hover(action("hover", &thread.id))
            // Renaming: the editor takes the row, and a drag selects text.
            .when(!renaming, |d| {
                d.draggable_reference(Ref::thread(thread.id.clone())).tooltip(title.clone())
            })
            .reference_drop_target(action("drop-on-thread", &thread.id))
            .child(if renaming {
                div()
                    .flex_1()
                    .min_w_0()
                    .on_click_outside(action("rename-done", &thread.id))
                    .child(text_input(RENAME, "Thread title").max_lines(1).intercept(&["escape"]))
            } else {
                div().flex_1().min_w_0().truncate().tooltip(tip).child(title)
            })
            .when(place.row.hidden > 0 && !renaming, |d| {
                let hidden = place.row.hidden;
                d.child(
                    div()
                        .flex_none()
                        .px(4.)
                        .py(1.)
                        .rounded(4.)
                        .bg("surface-raised")
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(if hidden == 1 {
                            "1 subthread hidden".to_owned()
                        } else {
                            format!("{hidden} subthreads hidden")
                        })
                        .child(hidden.to_string()),
                )
            })
            .when_some(rt.branch.clone().filter(|_| !renaming), |d, branch| {
                d.child(branch_chip(branch, rt.worktree_status, idle))
            })
            .when(thread.background && !renaming && hovered, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .tooltip("Background thread")
                        .child(icon("bell-off").size(11.).text_color("text-faint")),
                )
            })
            .child(if renaming {
                div()
            } else if let Some(need) = place.need() {
                thread_need_mark(need)
            } else if place.running() {
                thread_working_mark()
            } else if place.activity.is_some_and(host::ThreadState::asked) {
                asks::asked_mark()
            } else if let Some(mark) = idle_mark(place.unseen(), place.subthreads()) {
                mark
            } else {
                text(util::short_age(now.saturating_sub(place.row.latest)))
                    .text_xs()
                    .text_color("text-faint")
            })
            .when(self.menu.as_deref() == Some(thread.id.as_str()), |d| {
                let caps = remote::MenuCaps::for_thread(&thread.id);
                d.child(remote::row_menu(
                    thread,
                    shown == Shown::Elsewhere,
                    place.pinned,
                    place.row.subthreads,
                    place.folded(),
                    caps,
                    self.ask_item(&thread.id),
                ))
            })
            .when_some(self.moving.as_ref().filter(|m| m.thread == thread.id), |d, m| {
                d.child(move_menu(m))
            })
    }
}

/// The hover button that dismisses an asked thread's question.
fn dismiss_button(id: &str) -> El {
    icon_button("x").size(18.).tooltip("Dismiss question").on_click(action("dismiss-ask", id))
}

/// A thread row's buttons on hover, in place of its age.
fn hover_buttons(thread: &ThreadSummary) -> El {
    div()
        .flex_row()
        .gap(2.)
        .when(thread.title.is_some(), |d| {
            d.child(
                icon_button("fork")
                    .size(18.)
                    .tooltip("Fork: a new thread from this conversation so far")
                    .on_click(action("fork", &thread.id)),
            )
        })
        .when(thread.title.is_some(), |d| {
            d.child(
                icon_button("pencil")
                    .size(18.)
                    .tooltip("Rename")
                    .on_click(action("rename", &thread.id)),
            )
        })
        .child(
            icon_button("archive")
                .size(18.)
                .tooltip("Archive (find it again under Archived)")
                .on_click(action("archive", &thread.id)),
        )
}

/// The plugin that started a thread, quietly after its title.
fn started_by_label(name: &str) -> El {
    div()
        .flex_none()
        .max_w(80.)
        .truncate()
        .text_xs()
        .text_color("text-faint")
        .tooltip(format!("Started by the {name} plugin"))
        .child(name.to_owned())
}

/// A background thread's muted bell, on hover.
fn background_bell() -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .tooltip("Background thread (finished alerts and unseen badges muted)")
        .child(icon("bell-off").size(11.).text_color("text-faint"))
}

/// The mark for an idle thread's row: its subthreads' mark (see
/// [`SubthreadRollup::mark`]) and the check for a finished turn the user
/// hasn't seen, side by side, either one alone, or none (its age shows).
fn idle_mark(unseen: bool, subthreads: SubthreadRollup) -> Option<El> {
    match (subthreads.mark(), unseen) {
        (Some(mark), true) => Some(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(2.)
                .child(mark)
                .child(thread_done_mark()),
        ),
        (None, true) => Some(thread_done_mark()),
        (mark, false) => mark,
    }
}

/// A worktree's branch after a thread's title: the name quiet, the icon
/// colored by how the branch stands against the default branch, but faint
/// on an `idle` row, where amber and green would read as its state.
fn branch_chip(branch: String, status: Option<WorktreeStatus>, idle: bool) -> El {
    let mark = hal_sdk::worktree::branch_mark(status);
    let color = if idle { "text-faint" } else { mark.color };
    div()
        .flex_none()
        .max_w(90.)
        .flex_row()
        .items_center()
        .gap(3.)
        .text_xs()
        .text_color("text-faint")
        .tooltip(format!("{branch}: {}", mark.tooltip))
        .child(icon(mark.icon).size(10.).flex_none().text_color(color))
        .child(div().min_w_0().truncate().child(branch))
}

/// The name of plugin `id` in `names`, else its id without the author's
/// prefix (`halicarnassus.tasks` → `tasks`), as for one that's gone.
fn plugin_name<'a>(names: &'a [(String, String)], id: &'a str) -> &'a str {
    names
        .iter()
        .find(|(p, _)| p == id)
        .map_or_else(|| id.rsplit('.').next().unwrap_or(id), |(_, name)| name.as_str())
}

/// The limit saved under [`LIMIT_KEY`]: `None` for no limit.
fn parse_limit(saved: Option<&str>) -> Option<usize> {
    match saved.map(str::parse::<usize>) {
        Some(Ok(0)) => None,
        Some(Ok(n)) => Some(n),
        None | Some(Err(_)) => Some(DEFAULT_LIMIT),
    }
}

/// The rows of a project to show: the `pinned` first ones (see [`nest`]),
/// then the first `limit` top-level threads, each with its subthreads, and
/// any later family with a thread to `keep` in sight. Also how many rows
/// are left out.
fn limit_rows<'a>(
    rows: Vec<Row<'a>>,
    pinned: usize,
    limit: Option<usize>,
    keep: impl Fn(&ThreadSummary) -> bool,
) -> (Vec<Row<'a>>, usize) {
    let Some(limit) = limit else {
        return (rows, 0);
    };
    let mut rows = rows.into_iter();
    // Pinned threads always show, and don't count.
    let mut shown: Vec<Row<'a>> = rows.by_ref().take(pinned).collect();
    // Families: a top-level row and the nested rows after it.
    let mut families: Vec<Vec<Row<'a>>> = Vec::new();
    for row in rows {
        match families.last_mut() {
            Some(family) if row.depth > 0 => family.push(row),
            _ => families.push(vec![row]),
        }
    }
    let mut hidden = 0;
    for (ix, family) in families.into_iter().enumerate() {
        if ix < limit || family.iter().any(|r| keep(r.thread)) {
            shown.extend(family);
        } else {
            hidden += family.len();
        }
    }
    (shown, hidden)
}

/// Below a project's threads: "Show N more", or "Show fewer" once they're
/// all out. `cursor`: the keyboard is on it.
fn more_row(node_id: String, project: &str, hidden: usize, cursor: bool) -> El {
    let label = if hidden > 0 { format!("Show {hidden} more") } else { "Show fewer".to_owned() };
    div()
        .id(node_id)
        .flex_row()
        .items_center()
        .gap(8.)
        .pl(28.)
        .pr(6.)
        .py(4.)
        .rounded(6.)
        .text_xs()
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text-muted"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(action("show-more", project))
        .child(label)
}

/// The threads "Now" may list, each with its project's name: `threads` in
/// `projectless` and `projects`, and the paired computers' (in `shares`),
/// only the one project's when the list follows one of theirs.
fn now_candidates<'a>(
    projectless: Option<&'a ProjectlessGroup>,
    projects: &'a [Project],
    threads: impl Iterator<Item = &'a ThreadSummary>,
    shares: &'a [Option<host::RemoteShare>],
    remote_scope: Option<&remote::Scope<'_>>,
) -> Vec<now::Candidate<'a>> {
    let mut project_of: HashMap<&str, &str> = HashMap::new();
    for id in projectless.iter().flat_map(|g| &g.threads) {
        project_of.insert(id, NO_PROJECT_NAME);
    }
    for p in projects {
        for id in &p.threads {
            project_of.insert(id, &p.name);
        }
    }
    let local = threads.filter_map(|t| {
        Some(now::Candidate {
            thread: t,
            project: project_of.get(t.id.as_str())?,
            asked: false,
            tasks: now::Tasks::None,
        })
    });
    let remote = shares.iter().flatten().flat_map(|share| {
        share.threads.iter().filter_map(|rt| {
            let p = share.projects.iter().find(|p| {
                p.id == rt.project && remote_scope.is_none_or(|scope| scope.project == p.id)
            })?;
            let name =
                if hal_sdk::remote::is_no_project(&p.path) { NO_PROJECT_NAME } else { &p.name };
            Some(now::Candidate {
                thread: &rt.summary,
                project: name,
                asked: false,
                tasks: now::Tasks::None,
            })
        })
    });
    local.chain(remote).collect()
}

/// Whether `thread`, doing `state`, stays in sight past the limit and the
/// folds: the `active` one, and any that works, waits for the user or
/// finished a turn they haven't seen.
fn in_sight(
    thread: &ThreadSummary,
    active: Option<&str>,
    state: Option<&host::ThreadState>,
) -> bool {
    active == Some(thread.id.as_str())
        || thread.needs_input
        || thread.status == ThreadStatus::Running
        || state.is_some_and(|s| s.idle_unseen)
}

/// Whether thread `id`'s subthreads are folded: all are, but the ones the
/// user `unfolded`; a search shows every match, folded or not.
fn is_folded(unfolded: &[String], searching: bool, id: &str) -> bool {
    !searching && !unfolded.iter().any(|u| u == id)
}

/// The threads under `id` in `threads`: its subthreads, theirs, and so on.
fn descendants(id: &str, threads: &[ThreadSummary]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    let mut parents = vec![id.to_owned()];
    while at < parents.len() {
        let parent = parents[at].clone();
        at += 1;
        for t in threads {
            if matches!(&t.parent, Some(ThreadParent::Thread(p)) if *p == parent)
                && t.id != id
                && !out.contains(&t.id)
            {
                out.push(t.id.clone());
                parents.push(t.id.clone());
            }
        }
    }
    out
}

/// Whether a thread shows in a plugin's section ([`SECTIONS`]) rather than
/// under its project: one the section's plugin started on its own behalf.
fn owned_by_section(thread: &ThreadSummary, sections: &[ExtensionRef]) -> bool {
    matches!(&thread.parent, Some(ThreadParent::Plugin(plugin))
        if sections.iter().any(|s| &s.plugin == plugin))
}

/// Whether the list shows a project: not when every thread it has shows in
/// a section instead. Uses a pre-built thread index for O(|project.threads|).
fn project_shown_indexed(
    project: &Project,
    index: &HashMap<&str, &ThreadSummary>,
    sections: &[ExtensionRef],
) -> bool {
    project.threads.is_empty()
        || project
            .threads
            .iter()
            .any(|id| index.get(id.as_str()).is_some_and(|t| !owned_by_section(t, sections)))
}

#[cfg(test)]
fn project_shown(project: &Project, threads: &[ThreadSummary], sections: &[ExtensionRef]) -> bool {
    let index: HashMap<&str, &ThreadSummary> = threads.iter().map(|t| (t.id.as_str(), t)).collect();
    project_shown_indexed(project, &index, sections)
}

/// A group of threads in the list: a project, or the conversations with no
/// project ([`NO_PROJECT`]).
#[derive(Clone, Copy)]
enum Group<'a> {
    NoProject(&'a ProjectlessGroup),
    Project(&'a Project),
}

impl<'a> Group<'a> {
    /// Its key in the folded and "Show more" lists, and in drop actions: a
    /// project's path, or [`NO_PROJECT`].
    fn key(&self) -> &'a str {
        match self {
            Group::NoProject(_) => NO_PROJECT,
            Group::Project(p) => &p.path,
        }
    }

    fn name(&self) -> &'a str {
        match self {
            Group::NoProject(_) => NO_PROJECT_NAME,
            Group::Project(p) => &p.name,
        }
    }

    fn threads(&self) -> &'a [String] {
        match self {
            Group::NoProject(g) => &g.threads,
            Group::Project(p) => &p.threads,
        }
    }

    fn pinned(&self) -> &'a [String] {
        match self {
            Group::NoProject(g) => &g.pinned,
            Group::Project(p) => &p.pinned,
        }
    }
}

/// Collect thread IDs that need `thread_activity` / `thread_asked` on the All
/// tab (skipping collapsed local projects, collapsed remote servers, and
/// collapsed remote projects unless `searching` is true).
#[expect(
    clippy::too_many_arguments,
    reason = "pure helper taking the All-tab render inputs directly for unit testing"
)]
fn all_tab_listed_ids(
    projectless: Option<&ProjectlessGroup>,
    projects: &[Project],
    thread_index: &HashMap<&str, &ThreadSummary>,
    collapsed: &[String],
    servers: &[host::RemoteServer],
    shares: &[Option<host::RemoteShare>],
    remote_collapsed: &[String],
    searching: bool,
) -> Vec<String> {
    let mut ids = Vec::new();
    for project in
        projectless.iter().copied().map(Group::NoProject).chain(projects.iter().map(Group::Project))
    {
        let key = project.key();
        if !searching && collapsed.iter().any(|p| p == key) {
            continue;
        }
        for t in group_rows_indexed(project.threads(), thread_index) {
            ids.push(t.id.clone());
        }
    }
    for (server, share) in servers.iter().zip(shares) {
        if !searching && remote_collapsed.contains(&remote::server_collapse_key(&server.id)) {
            continue;
        }
        let Some(share) = share.as_ref() else {
            continue;
        };
        for t in &share.threads {
            if !searching
                && remote_collapsed.contains(&remote::project_collapse_key(&server.id, &t.project))
            {
                continue;
            }
            ids.push(t.summary.id.clone());
        }
    }
    ids
}

/// A group's threads (`ids`), looked up in a pre-built thread index in O(|ids|).
fn group_rows_indexed<'a>(
    ids: &[String],
    index: &HashMap<&str, &'a ThreadSummary>,
) -> Vec<&'a ThreadSummary> {
    ids.iter().filter_map(|id| index.get(id.as_str()).copied()).collect()
}

/// Whether thread `id` is in the group `key` ([`Group::key`]).
fn in_project(key: &str, id: &str) -> bool {
    if key == NO_PROJECT {
        return host::projectless().threads.iter().any(|t| t == id);
    }
    host::projects().iter().any(|p| p.path == key && p.threads.iter().any(|t| t == id))
}

/// The threads and the pinned ones of the group thread `id` is in: its
/// project's, or the "No project" group's.
fn group_of(id: &str) -> Option<(Vec<String>, Vec<String>)> {
    if let Some(project) = host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == id))
    {
        return Some((project.threads, project.pinned));
    }
    let group = host::projectless();
    group.threads.iter().any(|t| t == id).then_some((group.threads, group.pinned))
}

/// Whether remote thread `id` belongs to remote project `project` (qualified).
fn in_remote_project(project: &str, id: &str) -> bool {
    host::remote_thread_info(id).is_some_and(|rt| rt.project == project)
}

/// Remote thread `dragged` was dropped on `target`'s row in the same remote
/// project: pin beside a pinned row, or unpin onto an unpinned row.
fn drop_remote_thread(dragged: &str, target: &str, edge: DropEdge) {
    if dragged == target || !hal_sdk::is_remote(target) {
        return;
    }
    let Some(dragged_info) = host::remote_thread_info(dragged) else { return };
    let Some(target_info) = host::remote_thread_info(target) else { return };
    if dragged_info.project != target_info.project || dragged_info.server != target_info.server {
        return;
    }
    let Some(share) = host::remote_threads(&dragged_info.server) else { return };
    let rows: Vec<&ThreadSummary> = share
        .threads
        .iter()
        .filter(|rt| rt.project == dragged_info.project)
        .map(|rt| &rt.summary)
        .collect();
    let pinned = host::remote_pinned(&dragged_info.project);
    match pin_landing(&rows, &pinned, dragged, target, edge) {
        Some(to) => host::pin_thread(dragged, Some(position(to))),
        None if pinned.iter().any(|p| p == dragged)
            && pinned_root(&rows, &pinned, target).is_none() =>
        {
            host::unpin_thread(dragged)
        }
        None => {}
    }
}

/// Thread `dragged` was dropped on `target`'s row. On a pinned thread (or
/// one under it) in its own project, `dragged` is pinned beside it; on one
/// that isn't, `dragged` is unpinned, and goes back to its place by activity.
fn drop_thread(dragged: &str, target: &str, edge: DropEdge) {
    let Some((ids, pinned)) = group_of(dragged) else {
        return;
    };
    if dragged == target || !ids.iter().any(|t| t == target) {
        return;
    }
    let threads = host::threads();
    let thread_index: HashMap<&str, &ThreadSummary> =
        threads.iter().map(|t| (t.id.as_str(), t)).collect();
    let rows = group_rows_indexed(&ids, &thread_index);
    match pin_landing(&rows, &pinned, dragged, target, edge) {
        Some(to) => host::pin_thread(dragged, Some(position(to))),
        None if pinned.iter().any(|p| p == dragged)
            && pinned_root(&rows, &pinned, target).is_none() =>
        {
            host::unpin_thread(dragged)
        }
        None => {}
    }
}

/// The pinned thread `id` is, or is nested under, among `rows` (a
/// project's threads), as [`nest`] shows them.
fn pinned_root<'a>(rows: &[&'a ThreadSummary], pinned: &[String], id: &str) -> Option<&'a str> {
    let mut at: &'a ThreadSummary = rows.iter().find(|t| t.id == id)?;
    // A cycle can't come from the host, but don't loop on one.
    for _ in 0..=rows.len() {
        if pinned.contains(&at.id) {
            return Some(at.id.as_str());
        }
        let Some(ThreadParent::Thread(parent)) = &at.parent else {
            return None;
        };
        at = rows.iter().find(|t| &t.id == parent)?;
    }
    None
}

/// Where among the `pinned` threads `dragged` goes when dropped on
/// `target`'s row: beside the pinned thread `target` is or is under. `None`
/// when `target` isn't in the pinned ones, or is `dragged` or under it.
fn pin_landing(
    rows: &[&ThreadSummary],
    pinned: &[String],
    dragged: &str,
    target: &str,
    edge: DropEdge,
) -> Option<usize> {
    let anchor = pinned_root(rows, pinned, target)?;
    // Onto its own subthreads: nowhere.
    if anchor == dragged {
        return None;
    }
    // Only the pinned threads `host::threads` still lists.
    let order: Vec<&str> =
        pinned.iter().map(String::as_str).filter(|p| rows.iter().any(|t| t.id == *p)).collect();
    let at = order.iter().position(|p| *p == anchor)?;
    let edge = if anchor == target { edge } else { DropEdge::Bottom };
    Some(match order.iter().position(|p| *p == dragged) {
        Some(from) => landing(from, at, edge),
        // From the unpinned ones: as if it came from below.
        None => landing(order.len(), at, edge),
    })
}

/// Project `dragged` was dropped on `target`'s header.
fn drop_project(dragged: &str, target: &str, edge: DropEdge) {
    let projects = host::projects();
    let from = projects.iter().position(|p| p.path == dragged);
    let at = projects.iter().position(|p| p.path == target);
    if let (Some(from), Some(at)) = (from, at)
        && from != at
    {
        host::move_project(dragged, position(landing(from, at, edge)));
    }
}

/// Project `project_path`, one place up or down.
fn step_project(project_path: &str, down: bool) {
    let projects = host::projects();
    let Some(from) = projects.iter().position(|p| p.path == project_path) else {
        return;
    };
    // To the next project the list shows: one hidden (its threads all in a
    // section) is stepped over.
    let threads = host::threads();
    let thread_index: HashMap<&str, &ThreadSummary> =
        threads.iter().map(|t| (t.id.as_str(), t)).collect();
    let sections = host::extensions(SECTIONS);
    let shown = |ix: &usize| project_shown_indexed(&projects[*ix], &thread_index, &sections);
    let to =
        if down { (from + 1..projects.len()).find(shown) } else { (0..from).rev().find(shown) };
    if let Some(to) = to {
        host::move_project(&projects[from].path, position(to));
    }
}

/// Thread `id` one place up or down among its project's pinned threads.
/// Up from the unpinned ones pins it last; down from the last pinned one
/// unpins it.
fn step_thread(id: &str, down: bool) {
    let pinned = if hal_sdk::is_remote(id) {
        let Some(rt) = host::remote_thread_info(id) else { return };
        host::remote_pinned(&rt.project)
    } else {
        let Some((_, pinned)) = group_of(id) else { return };
        pinned
    };
    match (pinned.iter().position(|p| p == id), down) {
        (None, false) => host::pin_thread(id, None),
        (Some(at), false) if at > 0 => host::pin_thread(id, Some(position(at - 1))),
        (Some(at), true) if at + 1 < pinned.len() => host::pin_thread(id, Some(position(at + 1))),
        (Some(_), true) => host::unpin_thread(id),
        (None, true) | (Some(_), false) => {}
    }
}

/// A list index for `move-project`/`pin-thread`. One past `u32` is past
/// the end anyway, which they take as last.
fn position(ix: usize) -> u32 {
    u32::try_from(ix).unwrap_or(u32::MAX)
}

/// Where in a list an item at `from` lands when dropped on the item at
/// `at`: before it on its top (or left) edge, after it on its bottom (or
/// right) one, and in its place on its center, as when reordering tabs.
/// The position is in the list with the item moved.
fn landing(from: usize, at: usize, edge: DropEdge) -> usize {
    let after = match edge {
        DropEdge::Top | DropEdge::Left => false,
        DropEdge::Bottom | DropEdge::Right => true,
        DropEdge::Center => from < at,
    };
    match (after, from < at) {
        (false, true) => at - 1,
        (true, false) => at + 1,
        _ => at,
    }
}

/// How far each level of nesting indents a thread row.
const INDENT: f32 = 14.;
/// Deeper threads indent no further.
const MAX_DEPTH: usize = 4;

/// A row of a project's list: a thread, how deep it's nested, and when it
/// or anything nested under it last had activity (Unix seconds).
#[derive(Clone, Copy)]
struct Row<'a> {
    thread: &'a ThreadSummary,
    depth: usize,
    latest: u64,
    /// How many threads are nested under it ([`fold`] counts them).
    subthreads: usize,
    /// How many of those its fold hides.
    hidden: usize,
}

impl<'a> Row<'a> {
    fn new(thread: &'a ThreadSummary, depth: usize, latest: u64) -> Self {
        Row { thread, depth, latest, subthreads: 0, hidden: 0 }
    }
}

/// `rows` (from [`nest`]) without what's nested under the threads
/// `folded` says are, but for threads to `keep` in sight, and the ones they're
/// under. Each row says how many threads are under it and how many of
/// them went (so a row a fold above it left in sight shows as folded
/// too). Also how many of the first `pinned` rows are left.
fn fold<'a>(
    mut rows: Vec<Row<'a>>,
    pinned: usize,
    folded: impl Fn(&str) -> bool,
    keep: impl Fn(&ThreadSummary) -> bool,
) -> (Vec<Row<'a>>, usize) {
    let n = rows.len();
    // Where each row's subtree ends: at the next row no deeper than it.
    let mut ends = vec![n; n];
    let mut open: Vec<usize> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        while let Some(&top) = open.last().filter(|&&top| rows[top].depth >= row.depth) {
            ends[top] = i;
            open.pop();
        }
        open.push(i);
    }
    // How many rows to keep come before each: a subtree has one when
    // the count grows across it.
    let mut kept = vec![0; n + 1];
    for (i, row) in rows.iter().enumerate() {
        kept[i + 1] = kept[i] + usize::from(keep(row.thread));
    }
    let mut show = vec![true; n];
    // The fold that hid each row: always one of the threads it's under.
    let mut by = vec![usize::MAX; n];
    for i in 0..n {
        if show[i] && folded(&rows[i].thread.id) {
            for k in i + 1..ends[i] {
                let shown = kept[ends[k]] > kept[k];
                if !shown && show[k] {
                    by[k] = i;
                }
                show[k] = shown;
            }
        }
    }
    // Each row says what's under it, and what of that its own fold or one
    // above it hides (`by[k] <= i`: `i` or a thread `i` is under, since
    // both are above `k`). A fold further down is that row's to show.
    for i in 0..n {
        rows[i].subthreads = ends[i] - i - 1;
        rows[i].hidden = (i + 1..ends[i]).filter(|&k| !show[k] && by[k] <= i).count();
    }
    let pinned = show[..pinned.min(n)].iter().filter(|s| **s).count();
    let rows = rows.into_iter().zip(show).filter_map(|(row, show)| show.then_some(row)).collect();
    (rows, pinned)
}

/// A project's list: `rows` with each thread started by another one right
/// under it, the `pinned` ones first (in that order), then the rest with
/// the most recent activity first. Subthreads sort the same way, and a
/// thread's activity counts theirs. A pinned subthread leaves its parent
/// for the pinned ones; one whose parent isn't in `rows` (another project,
/// archived) is at the top level. Also says how many rows the pinned
/// threads and their subthreads take up, at the start.
fn nest<'a>(rows: &[&'a ThreadSummary], pinned: &[String]) -> (Vec<Row<'a>>, usize) {
    use std::cmp::Reverse;
    use std::collections::{HashMap, HashSet};
    // Runs on every sidebar render: one pass to group, one to date, one to walk.
    let ids: HashSet<&str> = rows.iter().map(|t| t.id.as_str()).collect();
    let is_pinned = |t: &ThreadSummary| pinned.contains(&t.id);
    let mut children: HashMap<&str, Vec<&'a ThreadSummary>> = HashMap::new();
    let (mut pins, mut roots) = (Vec::new(), Vec::new());
    for thread in rows {
        match &thread.parent {
            _ if is_pinned(thread) => pins.push(*thread),
            Some(ThreadParent::Thread(id)) if id != &thread.id && ids.contains(id.as_str()) => {
                children.entry(id.as_str()).or_default().push(thread)
            }
            _ => roots.push(*thread),
        }
    }
    let mut latest = HashMap::with_capacity(rows.len());
    for thread in rows {
        subtree_latest(thread, &children, &mut latest);
    }
    let at = |t: &ThreadSummary| latest.get(t.id.as_str()).copied().unwrap_or(t.updated_at);
    for kids in children.values_mut() {
        kids.sort_by_key(|t| Reverse(at(t)));
    }
    pins.sort_by_key(|t| pinned.iter().position(|p| *p == t.id));
    roots.sort_by_key(|t| Reverse(at(t)));

    let mut out = Vec::with_capacity(rows.len());
    let mut seen: HashSet<&str> = HashSet::new();
    let mut walk = |top: &'a ThreadSummary, out: &mut Vec<Row<'a>>| {
        let mut stack = vec![(top, 0)];
        while let Some((thread, depth)) = stack.pop() {
            // A cycle can't come from the host, but don't loop on one.
            if !seen.insert(thread.id.as_str()) {
                continue;
            }
            out.push(Row::new(thread, depth, at(thread)));
            if let Some(kids) = children.get(thread.id.as_str()) {
                stack.extend(kids.iter().rev().map(|c| (*c, depth + 1)));
            }
        }
    };
    for thread in pins {
        walk(thread, &mut out);
    }
    let pinned_rows = out.len();
    for thread in roots {
        walk(thread, &mut out);
    }
    // Threads in a cycle have no root: show them anyway.
    for thread in rows {
        if seen.insert(thread.id.as_str()) {
            out.push(Row::new(thread, 0, at(thread)));
        }
    }
    (out, pinned_rows)
}

/// When `thread` or anything nested under it (in `children`) last had
/// activity, remembered in `latest` for each of them.
fn subtree_latest<'a>(
    thread: &'a ThreadSummary,
    children: &std::collections::HashMap<&str, Vec<&'a ThreadSummary>>,
    latest: &mut std::collections::HashMap<&'a str, u64>,
) -> u64 {
    match latest.entry(thread.id.as_str()) {
        std::collections::hash_map::Entry::Occupied(at) => return *at.get(),
        // In first, so a cycle stops here.
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(thread.updated_at);
        }
    }
    let at = children
        .get(thread.id.as_str())
        .into_iter()
        .flatten()
        .fold(thread.updated_at, |at, kid| at.max(subtree_latest(kid, children, latest)));
    latest.insert(thread.id.as_str(), at);
    at
}

/// Where a thread's row sits in its project's list.
#[derive(Clone, Copy)]
struct Place<'a> {
    /// Its depth, activity and subthreads.
    row: Row<'a>,
    /// It's one of the project's pinned threads (not just under one).
    pinned: bool,
    /// It's in the "No project" group: it works in a folder the app made
    /// for it, with no git or project of its own to show.
    projectless: bool,
    /// What it and its live subthreads (and theirs, on any computer) are
    /// doing, as the host says (`host::thread_activity`): none for a paired
    /// computer's thread until that computer is fresh.
    activity: Option<&'a host::ThreadState>,
}

impl Place<'_> {
    /// What it waits on the user for itself.
    fn need(&self) -> Option<InputNeed> {
        self.activity.and_then(host::ThreadState::need)
    }

    /// A turn runs.
    fn running(&self) -> bool {
        self.activity.is_some_and(|a| a.running)
    }

    /// It finished a turn the user hasn't seen, and neither runs nor waits.
    fn unseen(&self) -> bool {
        self.activity.is_some_and(|a| a.idle_unseen)
    }

    /// What its live subthreads are doing.
    fn subthreads(&self) -> SubthreadRollup {
        self.activity.map(host::ThreadState::rollup).unwrap_or_default()
    }
}

impl Place<'_> {
    /// Some of its subthreads are folded away.
    fn folded(&self) -> bool {
        self.row.hidden > 0
    }

    /// What its chevron, its menu item or the fold keys do.
    fn fold_action(&self, id: &str) -> String {
        action(if self.folded() { "unfold-thread" } else { "fold-thread" }, id)
    }
}

/// Above a project's pinned threads ("Pinned"; one dropped on it is pinned
/// last), or above the rest when some are pinned ("Recent"; a pinned one
/// dropped on it is unpinned).
fn section_label(project: &str, pinned: bool) -> El {
    let (label, drop) = if pinned { ("Pinned", "pin-last") } else { ("Recent", "unpin-on") };
    div()
        .flex_row()
        .items_center()
        .relative()
        .pl(28.)
        .pb(1.)
        .when(pinned, |d| d.pt(2.))
        .when(!pinned, |d| d.pt(6.))
        .text_xs()
        .text_color("text-faint")
        .reference_drop_target(action(drop, project))
        // In the gutter, so the label lines up with the titles.
        .when(pinned, |d| {
            d.child(
                div()
                    .absolute()
                    .left(13.)
                    .top(0.)
                    .bottom(0.)
                    .flex_row()
                    .items_center()
                    .pt(2.)
                    .child(icon("pin").size(10.)),
            )
        })
        .child(label)
}

/// Right-click on a thread: where to open it, and what else to do with it.
/// `ask`: its "Dismiss question" or "Mark as asked", if it asked.
fn row_menu(thread: &ThreadSummary, place: Place, ask: Option<El>) -> El {
    let item = |label: &str, hint: &str, act: String| ui::menu_item(label).hint(hint).on_click(act);
    let id = &thread.id;
    ui::menu_frame(OverlayAnchor::BelowLeft, "close-menu")
        .id(format!("thread-menu-{id}"))
        .mt(2.)
        .w(crate::menu_width())
        .child(item("Open", "", action("select", id)))
        // Shown in a tab that isn't on screen: a click goes there, this opens it here.
        .when(host::offscreen().contains(&Ref::thread(id).as_string()), |d| {
            d.child(item(
                "Open here",
                &hal_sdk::util::with_modifiers("alt", "click"),
                action("open-here", id),
            ))
        })
        .child(item(
            "Open in a new pane",
            &hal_sdk::util::with_modifiers("cmd", "click"),
            action("open-choosing", id),
        ))
        .child(item(
            "Open in a new tab",
            &hal_sdk::util::with_modifiers("cmd-shift", "click"),
            action("open-in-tab", id),
        ))
        .child(ui::menu_separator())
        .when(thread.title.is_some(), |d| d.child(item("Rename", "", action("rename", id))))
        .when(thread.title.is_some(), |d| d.child(item("Fork", "", action("fork", id))))
        .when(place.row.subthreads > 0, |d| {
            let label = if place.folded() { "Expand subthreads" } else { "Collapse subthreads" };
            d.child(item(label, "", place.fold_action(id)))
        })
        .child(if place.pinned {
            item("Unpin", "", action("unpin", id))
        } else {
            item("Pin", "", action("pin", id))
        })
        .child(if thread.background {
            item("Move to foreground", "", action("foreground", id))
        } else {
            item("Move to background", "", action("background", id))
        })
        .child(item("Move to project…", "", action("move-menu", id)))
        // Its folder is the app's, not one the user picked: this finds it.
        .when(place.projectless, |d| {
            d.child(item(
                &format!("Show folder in {}", hal_sdk::util::file_manager()),
                "",
                action("reveal-folder", id),
            ))
        })
        .children(ask)
        .child(item("Archive", "", action("archive", id)))
}

/// Right-click on a project's header: a new thread there, or archive the
/// project (its threads, and it leaves the list). `confirm`: archiving was
/// chosen, so it says what that does (running threads stop) and asks.
fn project_menu(project: &Project, confirm: bool, threads: &[ThreadSummary]) -> El {
    let path = &project.path;
    let menu = ui::menu_frame(OverlayAnchor::BelowLeft, "close-project-menu")
        .id(format!("project-menu-{path}"))
        .mt(2.)
        .w(240.);
    if !confirm {
        return menu
            .child(ui::menu_item("New thread").on_click(action("new-in", path)))
            .child(ui::menu_separator())
            .child(ui::menu_item("Project settings…").on_click(action("project-settings", path)))
            .child(ui::menu_item("Set icon…").on_click(action("set-project-icon", path)))
            .when(project.icon_picked, |d| {
                d.child(ui::menu_item("Reset icon").on_click(action("reset-project-icon", path)))
            })
            .child(ui::menu_separator())
            .child(ui::menu_item("Archive project").on_click(action("remove-project", path)));
    }
    let count = project.threads.len();
    let running = threads
        .iter()
        .filter(|t| t.status == ThreadStatus::Running && project.threads.contains(&t.id))
        .count();
    let note = format!(
        "Its {} be archived; restoring one brings the project back.{}",
        if count == 1 { "thread will".to_owned() } else { format!("{count} threads will") },
        if running > 0 { format!(" {running} running will stop.") } else { String::new() }
    );
    menu.child(
        div()
            .flex_col()
            .gap(6.)
            .px(10.)
            .py(6.)
            .child(div().text_sm().text_color("text").child(format!("Archive {}?", project.name)))
            .child(div().text_xs().text_color("text-muted").child(note))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .justify_end()
                    .child(small_button("Cancel", "text-muted", "close-project-menu".to_owned()))
                    .child(small_button(
                        "Archive",
                        "danger",
                        action("remove-project-confirmed", path),
                    )),
            ),
    )
}

/// What a "No project" group's header does: this computer's, or a paired
/// computer's (its qualified project id and collapse key, #576).
struct NoProjectActions {
    toggle: String,
    drop: String,
    /// Its "+": none while the computer needs Settings.
    new: Option<String>,
}

impl NoProjectActions {
    fn local() -> Self {
        Self {
            toggle: action("toggle-project", NO_PROJECT),
            drop: action("thread-to-top", NO_PROJECT),
            new: Some("new-projectless-thread".to_owned()),
        }
    }

    /// A paired computer's group: `project` its qualified id, `key` its
    /// collapse key; `usable`: the computer doesn't need Settings.
    fn remote(project: &str, key: &str, usable: bool) -> Self {
        Self {
            toggle: action("toggle-remote-collapse", key),
            drop: action("thread-to-top", project),
            new: usable.then(|| action("new-in", project)),
        }
    }
}

/// The "No project" group's header: no folder, so no git, settings, icon or
/// menu, and it can't be dragged among the projects. Its "+" starts a chat
/// with no project; a thread of its own dropped here is pinned first. A
/// paired computer's group looks the same; its section header names the
/// computer.
fn no_project_header(node_id: String, cursor: bool, actions: NoProjectActions) -> El {
    let NoProjectActions { toggle, drop, new } = actions;
    div()
        .id(node_id)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_xs()
        .medium()
        .text_color("text-faint")
        .hover(|s| s.text_color("text-muted"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(toggle)
        .tooltip("Chats with no project, each in a folder of its own")
        .reference_drop_target(drop)
        .child(
            div()
                .flex_none()
                .size(16.)
                .child(vector(NO_PROJECT_ICON, &dashed_folder()).size_full()),
        )
        .child(div().flex_1().min_w_0().truncate().child(NO_PROJECT_NAME))
        .when_some(new, |d, new| {
            d.child(
                icon_button("plus").size(18.).tooltip("New chat without a project").on_click(new),
            )
        })
}

/// A folder's outline in dashes, 16 px square: a folder that isn't there.
/// Where a project's icon tile goes.
fn dashed_folder() -> VectorScene {
    VectorScene::new(16., 16.).shape(
        VectorPath::polyline([
            (1.5, 13.5),
            (1.5, 2.5),
            (6., 2.5),
            (7.5, 4.),
            (14.5, 4.),
            (14.5, 13.5),
        ])
        .close()
        .stroke("text-muted", 1.2)
        .dashed(2., 1.5),
    )
}

/// Custom initials for `path` from `all_project_settings()`, if set.
fn project_initials_of<'a>(prefs: &'a [(String, ProjectSettings)], path: &str) -> Option<&'a str> {
    prefs.iter().find(|(p, _)| p == path).and_then(|(_, s)| s.initials.as_deref())
}

/// Where the "Move to project" chooser can move a thread to.
enum MoveChoice {
    /// Another project, to its folder (`detail`: where, as shown).
    Project {
        path: String,
        name: String,
        detail: String,
        icon: Option<String>,
        initials: Option<String>,
    },
    /// A folder picker.
    Other,
}

/// The projects thread `id` isn't in, in the list's order, then "Other
/// folder…". Another computer's thread: that computer's projects.
fn move_choices(id: &str) -> Vec<MoveChoice> {
    if hal_sdk::is_remote(id) {
        return remote::move_targets(id)
            .into_iter()
            .map(|(path, name, detail)| MoveChoice::Project {
                path,
                name,
                detail,
                icon: None,
                initials: None,
            })
            .collect();
    }
    let prefs = host::all_project_settings();
    host::projects()
        .into_iter()
        .filter(|p| !p.threads.iter().any(|t| t == id))
        .map(|p| {
            let initials = project_initials_of(&prefs, &p.path).map(str::to_owned);
            let icon = project_icon_image(&p, initials.as_deref()).map(str::to_owned);
            MoveChoice::Project {
                detail: p.path.clone(),
                path: p.path,
                name: p.name,
                icon,
                initials,
            }
        })
        .chain(std::iter::once(MoveChoice::Other))
        .collect()
}

/// `move-to:<n>`'s choice index.
fn position_of(arg: &str) -> usize {
    arg.parse().unwrap_or(usize::MAX)
}

/// Move thread `id` to work in `folder`, saying why not if it can't.
fn move_thread(id: &str, folder: &str) {
    if let Err(err) = host::move_thread_to_folder(id, folder) {
        // Only fails when this plugin sent too many lately: then it's moot.
        let _ = host::notify(&NotificationSpec {
            key: format!("move:{id}"),
            kind: "thread.move-failed".into(),
            level: NotificationLevel::Warning,
            title: "Couldn't move the thread".into(),
            body: Some(err),
            ..Default::default()
        });
    }
}

/// Where an archived thread goes back to, for its row's tooltip: its
/// project's folder, or "No project" for a chat with none (its `project` is
/// empty). Another computer's: the folder there (its chip names the
/// computer).
fn archived_place(project: &str) -> String {
    if project.is_empty() {
        return NO_PROJECT_NAME.to_owned();
    }
    if hal_sdk::remote::server_id(project).is_none() {
        return project.to_owned();
    }
    let rest = project.strip_prefix(hal_sdk::remote::PREFIX).unwrap_or(project);
    rest.split_once(':').map_or(rest, |(_, folder)| folder).to_owned()
}

/// A small mark naming the computer a thread is on: its icon and name, as
/// the conversation's footer shows it.
fn computer_chip(name: String) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .text_xs()
        .text_color("text-faint")
        .child(icon("cpu").size(11.).flex_none())
        .child(name)
}

/// Whether archived thread `a` belongs to `project_scope` (`None` matches every project).
fn archived_in_scope(a: &ArchivedThread, project_scope: Option<&str>) -> bool {
    project_scope.is_none_or(|scope| a.project == scope)
}

/// Whether archived thread `a` (on computer `computer`, if another's)
/// has every word of a search (lowercase): in its title, first message,
/// project or computer.
fn archived_matches(a: &ArchivedThread, computer: Option<&str>, words: &[String]) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        a.title.as_deref().unwrap_or_default(),
        a.preview,
        a.project_name,
        computer.unwrap_or_default()
    )
    .to_lowercase();
    words.iter().all(|w| haystack.contains(w.as_str()))
}

/// Text shown when the archive list has no rows: none in scope yet, or none
/// matched the search.
fn archived_empty_message(total: usize, scoped: bool) -> &'static str {
    if total > 0 {
        "No archived threads match."
    } else if scoped {
        "Nothing archived in this project yet."
    } else {
        "Nothing archived yet. Archive a thread from its row or right-click menu; it stays here until you restore or delete it."
    }
}

/// The chooser for moving a thread: the other projects, then a folder
/// picker. ↑/↓ and Enter work while the list has the keyboard.
fn move_menu(moving: &Moving) -> El {
    let choices = move_choices(&moving.thread);
    let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, "close-move")
        .id(format!("move-menu-{}", moving.thread))
        .mt(2.)
        .w(240.)
        .child(ui::menu_heading("Move to project"));
    if choices.is_empty() {
        menu = menu.child(
            div().px(8.).py(4.).text_sm().text_color("text-faint").child("No other projects"),
        );
    }
    for (ix, choice) in choices.iter().enumerate() {
        let (label, detail, badge) = match choice {
            MoveChoice::Project { name, detail, icon, initials, .. } => (
                name.clone(),
                Some(detail.clone()),
                project_icon_with_initials(name, initials.as_deref(), icon.as_deref(), 20.),
            ),
            MoveChoice::Other => (
                "Other folder…".to_owned(),
                None,
                div()
                    .size(20.)
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(icon("folder-open").size(14.).text_color("text-faint")),
            ),
        };
        let mut row = ui::menu_item(label).leading(badge).on_click(action("move-to", ix));
        if let Some(path) = detail {
            row = row.description(path);
        }
        menu = menu.child(row.into_el().when(ix == moving.cursor, |d| d.bg("selection")));
    }
    menu
}

impl Sidebar {
    /// Archived threads, searchable, each with restore and delete.
    fn render_archive(&self, archive: &Archive) -> El {
        let now = host::now();
        let words: Vec<String> = archive.query.split_whitespace().map(str::to_lowercase).collect();
        let project_scope = self.scope.project();
        let names = project_scope.as_deref().map(scope::project_names);
        let all_projects = project_scope.is_none();
        let all: Vec<ArchivedThread> = host::archived_threads()
            .into_iter()
            .filter(|a| archived_in_scope(a, project_scope.as_deref()))
            .collect();
        let total = all.len();
        // Read once: each of another computer's rows is named with it (when
        // showing every project).
        let servers = if all_projects { host::remote_servers() } else { Vec::new() };
        let computer = |a: &ArchivedThread| -> Option<String> {
            if !all_projects {
                return None;
            }
            let server = hal_sdk::remote::server_id(&a.id)?;
            let named = servers.iter().find(|s| s.id == server).map(|s| s.name.clone());
            Some(named.unwrap_or_else(|| "Another computer".to_owned()))
        };
        let matches: Vec<(ArchivedThread, Option<String>)> = all
            .into_iter()
            .map(|a| {
                let computer = computer(&a);
                (a, computer)
            })
            .filter(|(a, computer)| archived_matches(a, computer.as_deref(), &words))
            .collect();

        let mut list = div()
            .id("archive-scroll")
            .flex_1()
            .min_h_0()
            .scroll_y()
            .px(8.)
            .pb(12.)
            .flex_col()
            .gap(1.);
        if matches.is_empty() {
            let message = archived_empty_message(total, !all_projects);
            list =
                list.child(div().px(8.).py(12.).text_sm().text_color("text-faint").child(message));
        }
        for (thread, computer) in &matches {
            list =
                list.child(self.archived_row(thread, computer.clone(), all_projects, archive, now));
        }

        let (heading, heading_tip, placeholder) = match &names {
            Some((short, full)) => (
                format!("Archived ({total}) · {short}"),
                Some(full.as_str()),
                format!("Search archived in {short}"),
            ),
            None => (format!("Archived ({total})"), None, "Search archived threads".to_owned()),
        };

        div()
            .size_full()
            .flex_col()
            .child(
                div()
                    .px(8.)
                    .pb(8.)
                    .flex_col()
                    .gap(6.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .px(4.)
                            .child(icon("archive").size(14.).text_color("text-muted"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .medium()
                                    .when_some(heading_tip, |d, tip| d.tooltip(tip))
                                    .child(heading),
                            )
                            .child(
                                icon_button("x")
                                    .size(20.)
                                    .tooltip("Back to threads (Esc)")
                                    .on_click("close-archive"),
                            ),
                    )
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .px(8.)
                            .py(4.)
                            .rounded(8.)
                            .bg("surface")
                            .border_1()
                            .border_color("border")
                            .child(icon("search").size(13.).text_color("text-faint"))
                            .child(div().flex_1().min_w_0().child(
                                text_input(SEARCH, placeholder).max_lines(1).intercept(&["escape"]),
                            )),
                    ),
            )
            .child(list)
    }

    /// `computer`: the name of the computer it's on, if it's another's.
    fn archived_row(
        &self,
        thread: &ArchivedThread,
        computer: Option<String>,
        all_projects: bool,
        archive: &Archive,
        now: u64,
    ) -> El {
        let hovered = self.hovered.as_deref() == Some(&thread.id);
        let confirming = archive.confirm_delete.as_deref() == Some(&thread.id);
        let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
        let age = util::short_age(now.saturating_sub(thread.archived_at));
        let meta = if all_projects {
            format!("{} · archived {age}", thread.project_name)
        } else {
            format!("archived {age}")
        };
        let mut row = div()
            .id(format!("archived-{}", thread.id))
            .flex_col()
            .gap(2.)
            .px(8.)
            .py(6.)
            .rounded(6.)
            .text_sm()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_hover(action("hover", &thread.id))
            .when(!confirming, |d| d.on_click(action("restore-open", &thread.id)))
            .tooltip(archived_place(&thread.project))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when(hovered && !confirming, |d| {
                        d.child(
                            icon_button("unarchive")
                                .size(18.)
                                .tooltip(if thread.project.is_empty() {
                                    "Restore"
                                } else {
                                    "Restore to its project"
                                })
                                .on_click(action("restore", &thread.id)),
                        )
                        .child(
                            icon_button("trash")
                                .size(18.)
                                .tooltip("Delete for good")
                                .on_click(action("delete", &thread.id)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .min_w_0()
                    .when_some(computer, |d, name| {
                        d.child(computer_chip(name))
                            .child(div().flex_none().text_xs().text_color("text-faint").child("·"))
                    })
                    .child(
                        div().min_w_0().truncate().text_xs().text_color("text-faint").child(meta),
                    ),
            );
        // Untitled threads are titled with their first message; don't repeat it.
        let preview: String = thread.preview.split_whitespace().collect::<Vec<_>>().join(" ");
        let stem = thread.title.as_deref().unwrap_or_default().trim_end_matches('…');
        if !preview.is_empty() && (stem.is_empty() || !preview.starts_with(stem)) {
            row = row.child(div().truncate().text_xs().text_color("text-faint").child(preview));
        }
        if confirming {
            row = row.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .pt(4.)
                    .child(div().flex_1().text_xs().text_color("text").child("Delete it for good?"))
                    .child(small_button(
                        "Cancel",
                        "text-muted",
                        action("delete-cancel", &thread.id),
                    ))
                    .child(small_button(
                        "Delete",
                        "danger",
                        action("delete-confirmed", &thread.id),
                    )),
            );
        }
        row
    }
}

fn small_button(label: &str, color: &str, act: String) -> El {
    div()
        .px(8.)
        .py(2.)
        .rounded(6.)
        .text_xs()
        .text_color(color)
        .border_1()
        .border_color("border")
        .hover(|s| s.bg("surface-raised"))
        .on_click(act)
        .child(label.to_owned())
}

/// New thread and Open folder, above the list when nothing else shows them.
fn new_buttons(scope: El) -> El {
    div()
        .p(8.)
        .flex_row()
        .gap(6.)
        .child(scope)
        .child(
            div()
                .flex_1()
                // Shrinks in a narrow pane (label first), so the
                // folder button keeps its room.
                .min_w_0()
                .overflow_hidden()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(6.)
                .rounded(8.)
                .text_sm()
                .text_color("text")
                .bg("surface")
                .border_1()
                .border_color("border")
                .hover(|s| s.bg("surface-hover"))
                .on_click("sidebar-new-thread")
                .child(icon("plus").size(14.).text_color("text-muted"))
                .child(div().min_w_0().truncate().child("New thread")),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .w(34.)
                .flex_none()
                .rounded(8.)
                .bg("surface")
                .border_1()
                .border_color("border")
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .tooltip(format!("Open folder ({})", hal_sdk::util::pretty_keys("cmd-o")))
                .on_click("open-folder")
                .child(icon("folder-open").size(14.)),
        )
}

/// The `header` panel, for the layout to put in the sidebar pane's header:
/// the search field that filters the list, then New thread and Open
/// project. The layout mounts the list with a `header` prop, so the list
/// leaves out its own buttons, and gives this panel the header's height as
/// `line`; the layout pads the header by as much as the field leaves above
/// and below it ([`FIELD_H`]), so it's inset evenly.
fn header_bar(line: f32, filtering: bool, placeholder: String, scope: El) -> El {
    let button = |name: &str, tip: &str, act: &str| {
        div()
            .flex_row()
            .items_center()
            .justify_center()
            .flex_none()
            .size(FIELD_H)
            .rounded(8.)
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .tooltip(tip)
            .on_click(act)
            .child(icon(name).size(16.))
    };
    let field = div()
        .flex_1()
        .min_w_0()
        .h(FIELD_H)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(scope)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(text_input(FILTER, placeholder).max_lines(1).intercept(&["escape", "down"])),
        )
        .when(filtering, |d| {
            d.child(icon_button("x").size(18.).tooltip("Clear (Esc)").on_click("clear-filter"))
        });
    div()
        .h(line)
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(4.)
        .child(field)
        .child(button("plus", "New thread", "sidebar-new-thread"))
        .child(button(
            "folder-open",
            &format!("Open project ({})", hal_sdk::util::pretty_keys("cmd-o")),
            "open-folder",
        ))
}

/// The header's search field and buttons are this tall. The layout's
/// sidebar header leaves as much space beside them as above.
const FIELD_H: f32 = 28.;

/// An icon in the footer, named by its tooltip.
fn footer_button(icon_name: &str, label: &str, act: &str) -> El {
    div()
        .p(6.)
        .rounded(6.)
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip(label)
        .on_click(act)
        .child(icon(icon_name).size(13.))
}

export_plugin!(Sidebar);

/// The width of a thread's menu: wider off the Mac, where its click hints
/// are words ("Ctrl+Shift+click").
pub(crate) fn menu_width() -> f32 {
    if hal_sdk::util::mac_keys() { 220. } else { 256. }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, parent: Option<ThreadParent>) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            title: None,
            cwd: "/p".into(),
            status: ThreadStatus::Idle,
            updated_at: 0,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent,
            background: false,
        }
    }

    fn tooltips(el: Option<El>) -> Vec<String> {
        (el.into_iter().flat_map(El::into_nodes)).filter_map(|n| n.tooltip).collect()
    }

    #[test]
    fn idle_rows_show_subthread_activity_beside_an_unseen_check() {
        let working = SubthreadRollup { working: 2, needs_input: None };
        let waiting = SubthreadRollup { working: 1, needs_input: Some(InputNeed::Permission) };
        // Idle and seen: the subthreads' mark takes the age's place.
        assert_eq!(tooltips(idle_mark(false, working)), ["2 subthreads working"]);
        assert_eq!(tooltips(idle_mark(false, waiting)), ["Subthread waiting for permission"]);
        // Unseen: both, the subthreads' mark first.
        assert_eq!(tooltips(idle_mark(true, working)), ["2 subthreads working", "Finished"]);
        assert_eq!(tooltips(idle_mark(true, SubthreadRollup::default())), ["Finished"]);
        // Nothing going on: the age shows.
        assert!(idle_mark(false, SubthreadRollup::default()).is_none());
    }

    #[test]
    fn remote_and_local_subthreads_roll_up_to_their_parent() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let running =
            |id, parent| ThreadSummary { status: ThreadStatus::Running, ..thread(id, parent) };
        let all = [
            thread("r:o", None),
            thread("r:m", child("r:o")),
            running("r:g", child("r:m")),
            running("r:o2", None),
        ];
        let rollups = rollup_subthreads(&all);
        assert_eq!(rollups["r:o"].working, 1);
        assert_eq!(rollups["r:m"].working, 1);
        assert!(!rollups.contains_key("r:o2"));
        // A folded parent keeps its busy subthread in sight, and still shows
        // the rollup on its own row.
        let refs: Vec<&ThreadSummary> = all.iter().collect();
        let (nested, pinned) = nest(&refs, &[]);
        let keep = |t: &ThreadSummary| t.status == ThreadStatus::Running;
        let (rows, _) = fold(nested, pinned, |id| id == "r:o", keep);
        assert!(rows.iter().any(|r| r.thread.id == "r:g"));
        assert_eq!(tooltips(rollups["r:o"].mark()), ["1 subthread working"]);
    }

    /// `thread`, last active at `at`.
    fn at(id: &str, at: u64, parent: Option<ThreadParent>) -> ThreadSummary {
        ThreadSummary { updated_at: at, ..thread(id, parent) }
    }

    fn order(rows: &[&ThreadSummary], pinned: &[&str]) -> (Vec<(String, usize, u64)>, usize) {
        let pinned: Vec<String> = pinned.iter().map(|p| (*p).to_owned()).collect();
        let (rows, pinned) = nest(rows, &pinned);
        (rows.iter().map(|r| (r.thread.id.clone(), r.depth, r.latest)).collect(), pinned)
    }

    #[test]
    fn children_follow_their_parent_by_activity() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            at("w2", 3, child("o")),
            at("a", 5, None),
            at("o", 1, None),
            at("w1", 2, child("o")),
            // The newest of all: lifts w1, and o with it.
            at("sub", 9, child("w1")),
            at("elsewhere", 4, child("gone")),
            at("p", 0, Some(ThreadParent::Plugin("tasks".into()))),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let row = |id: &str, depth, latest| (id.to_owned(), depth, latest);
        assert_eq!(
            order(&rows, &[]),
            (
                vec![
                    row("o", 0, 9),
                    row("w1", 1, 9),
                    row("sub", 2, 9),
                    row("w2", 1, 3),
                    row("a", 0, 5),
                    row("elsewhere", 0, 4),
                    row("p", 0, 0),
                ],
                0
            )
        );
    }

    #[test]
    fn pinned_threads_come_first_in_their_order() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            at("a", 5, None),
            at("b", 1, None),
            at("b1", 2, child("b")),
            at("o", 3, None),
            // Pinned: out from under o, with its own subthread.
            at("w", 9, child("o")),
            at("w1", 4, child("w")),
            at("gone", 8, None),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let (rows, pinned) = order(&rows, &["w", "missing", "b"]);
        let ids: Vec<(&str, usize)> = rows.iter().map(|(id, d, _)| (id.as_str(), *d)).collect();
        assert_eq!(
            ids,
            [("w", 0), ("w1", 1), ("b", 0), ("b1", 1), ("gone", 0), ("a", 0), ("o", 0)]
        );
        assert_eq!(pinned, 4);
        // o's activity is its own once w is pinned away.
        assert_eq!(rows[6].2, 3);
    }

    #[test]
    fn now_hints_name_rename_and_move_but_no_folds() {
        let what =
            |now| thread_hint_keys(now, false).into_iter().map(|(_, w)| w).collect::<Vec<_>>();
        assert_eq!(
            what(true),
            ["move", "open", "show workers", "rename", "move to project", "archive"]
        );
        assert!(thread_hint_keys(true, true).iter().any(|(_, w)| *w == "hide workers"));
        assert_eq!(
            what(false),
            ["move", "open", "fold", "rename", "move to project", "archive", "new"]
        );
    }

    #[test]
    fn the_workers_key_does_nothing_in_all_threads() {
        let mut sidebar = Sidebar { now_shown: false, ..Sidebar::default() };
        sidebar.key("workers");
        assert!(!sidebar.show_workers);
    }

    #[test]
    fn the_workers_setting_is_saved_and_hidden_by_default() {
        assert!(!workers_shown(None), "hidden until the user shows them");
        assert!(workers_shown(saved_workers(true)));
        assert!(!workers_shown(saved_workers(false)));
        assert_eq!(saved_workers(false), None);
    }

    #[test]
    fn plugin_names_fall_back_to_the_id() {
        let names = [("halicarnassus.tasks".to_owned(), "Tasks".to_owned())];
        assert_eq!(plugin_name(&names, "halicarnassus.tasks"), "Tasks");
        assert_eq!(plugin_name(&names, "someone.gone"), "gone");
        assert_eq!(plugin_name(&names, "bare"), "bare");
    }

    #[test]
    fn a_sections_plugin_owns_the_threads_it_started() {
        let section = ExtensionRef {
            plugin: "hal.mini-agent".into(),
            plugin_name: "Mini-agent".into(),
            panel: "hal.mini-agent/days".into(),
            title: "Mini-agent".into(),
            icon: "sparkle".into(),
            summary: String::new(),
            order: 0,
        };
        let sections = [section];
        let plugin = |id: &str| Some(ThreadParent::Plugin(id.into()));
        assert!(owned_by_section(&thread("a", plugin("hal.mini-agent")), &sections));
        // Another plugin's, a thread's child, the user's own: under their project.
        assert!(!owned_by_section(&thread("b", plugin("halicarnassus.tasks")), &sections));
        assert!(!owned_by_section(&thread("c", Some(ThreadParent::Thread("a".into()))), &sections));
        assert!(!owned_by_section(&thread("d", None), &sections));
        assert!(!owned_by_section(&thread("a", plugin("hal.mini-agent")), &[]));

        // A project goes when all its threads are a section's; an empty one stays.
        let project = |ids: &[&str]| Project {
            path: "/p".into(),
            name: "p".into(),
            threads: ids.iter().map(|id| (*id).to_owned()).collect(),
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        };
        let threads = [thread("a", plugin("hal.mini-agent")), thread("d", None)];
        assert!(!project_shown(&project(&["a"]), &threads, &sections));
        assert!(project_shown(&project(&["a", "d"]), &threads, &sections));
        assert!(project_shown(&project(&[]), &threads, &sections));
    }

    #[test]
    fn landing_before_after_and_in_place() {
        // Moving down: before the target is one short of its place.
        assert_eq!(landing(0, 2, DropEdge::Top), 1);
        assert_eq!(landing(0, 2, DropEdge::Bottom), 2);
        assert_eq!(landing(0, 2, DropEdge::Center), 2);
        // Moving up.
        assert_eq!(landing(3, 1, DropEdge::Top), 1);
        assert_eq!(landing(3, 1, DropEdge::Bottom), 2);
        assert_eq!(landing(3, 1, DropEdge::Center), 1);
    }

    #[test]
    fn drops_pin_beside_a_pinned_thread() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            thread("a", None),
            thread("b", None),
            thread("b1", child("b")),
            thread("c", None),
            thread("d", None),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let pinned: Vec<String> = ["a", "b", "gone"].map(String::from).to_vec();
        let to = |d: &str, t: &str, e: DropEdge| pin_landing(&rows, &pinned, d, t, e);
        // Among the pinned.
        assert_eq!(to("a", "b", DropEdge::Bottom), Some(1));
        assert_eq!(to("b", "a", DropEdge::Top), Some(0));
        // In from the rest.
        assert_eq!(to("c", "a", DropEdge::Top), Some(0));
        assert_eq!(to("c", "b", DropEdge::Bottom), Some(2));
        assert_eq!(to("c", "b", DropEdge::Center), Some(1));
        // Onto a pinned thread's subthread: after that thread.
        assert_eq!(to("c", "b1", DropEdge::Top), Some(2));
        // Onto an unpinned thread, itself or its own subthread: not pinned there.
        assert_eq!(to("a", "c", DropEdge::Top), None);
        assert_eq!(to("b", "b1", DropEdge::Top), None);
        assert_eq!(to("a", "a", DropEdge::Center), None);
    }

    #[test]
    fn the_limit_counts_top_level_threads() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            thread("a", None),
            thread("b", None),
            thread("b1", child("b")),
            thread("c", None),
            thread("d", None),
            thread("d1", child("d")),
            thread("e", None),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let ids = |(shown, hidden): (Vec<Row>, usize)| {
            let ids: Vec<&str> = shown.iter().map(|r| r.thread.id.as_str()).collect();
            (ids.join(" "), hidden)
        };
        let limit = |pinned: &[&str], limit, keep: &dyn Fn(&ThreadSummary) -> bool| {
            let pinned: Vec<String> = pinned.iter().map(|p| (*p).to_owned()).collect();
            let (rows, pinned) = nest(&rows, &pinned);
            ids(limit_rows(rows, pinned, limit, keep))
        };
        // Subthreads come with their parent.
        assert_eq!(limit(&[], Some(2), &|_| false), ("a b b1".into(), 4));
        // A later family with one to keep shows, whole.
        assert_eq!(limit(&[], Some(2), &|t| t.id == "d1"), ("a b b1 d d1".into(), 2));
        assert_eq!(limit(&[], None, &|_| false), ("a b b1 c d d1 e".into(), 0));
        assert_eq!(limit(&[], Some(9), &|_| false).1, 0);
        // Pinned ones always show, and don't count.
        assert_eq!(limit(&["e", "d"], Some(1), &|_| false), ("e d d1 a".into(), 3));
        assert_eq!(limit(&["e"], Some(0), &|_| false), ("e".into(), 6));
    }

    #[test]
    fn folded_threads_hide_their_subthreads_but_busy_ones() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            at("p", 9, None),
            at("a", 8, None),
            at("a1", 7, child("a")),
            at("a2", 6, child("a")),
            at("a21", 5, child("a2")),
            at("a22", 4, child("a2")),
            at("b", 3, None),
            at("b1", 2, child("b")),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let run = |folded: &[&str], keep: &dyn Fn(&ThreadSummary) -> bool| {
            let folded: Vec<String> = folded.iter().map(|f| (*f).to_owned()).collect();
            let (rows, pinned) = nest(&rows, &["p".to_owned(), "a".to_owned()]);
            let (rows, pinned) = fold(rows, pinned, |id| folded.iter().any(|f| f == id), keep);
            let rows: Vec<(String, usize, usize)> =
                rows.iter().map(|r| (r.thread.id.clone(), r.subthreads, r.hidden)).collect();
            (rows, pinned)
        };
        let row = |id: &str, subs, hidden| (id.to_owned(), subs, hidden);
        // Nothing folded: every row, each knowing how many are under it.
        assert_eq!(run(&[], &|_| false).0[1], row("a", 4, 0));
        // Folded: its whole subtree goes, counted.
        assert_eq!(
            run(&["a", "b"], &|_| false),
            (vec![row("p", 0, 0), row("a", 4, 4), row("b", 1, 1)], 2)
        );
        // Folded further down: that thread shows it, not the one above.
        let (rows_a2, _) = run(&["a2"], &|_| false);
        assert_eq!((&rows_a2[1], &rows_a2[3]), (&row("a", 4, 0), &row("a2", 2, 2)));
        // Folded inside a fold: the same.
        assert_eq!(run(&["a", "a2"], &|_| false).0[1], row("a", 4, 4));
        // One to keep stays in sight, with the thread it's under, which
        // counts what the fold above it hides under it.
        assert_eq!(
            run(&["a"], &|t| t.id == "a21").0,
            [
                row("p", 0, 0),
                row("a", 4, 2),
                row("a2", 2, 1),
                row("a21", 0, 0),
                row("b", 1, 0),
                row("b1", 0, 0)
            ]
        );
    }

    #[test]
    fn finished_unseen_threads_stay_past_the_limit_and_the_folds() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            at("a", 9, None),
            at("b", 8, None),
            at("c", 7, None),
            at("c1", 6, child("c")),
            at("c2", 5, child("c")),
            at("d", 4, None),
        ];
        let unseen = host::ThreadState {
            status: None,
            running: false,
            waiting: None,
            idle_unseen: true,
            subthreads_working: 0,
            subthreads_waiting: None,
        };
        let state = |id: &str| (id == "c2" || id == "d").then_some(&unseen);
        let keep = |t: &ThreadSummary| in_sight(t, Some("a"), state(&t.id));
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let (nested, pinned) = nest(&rows, &[]);
        // Nothing unfolded: c's seen idle subthread folds away, its
        // finished unseen one stays, with the count on c.
        let (nested, pinned) = fold(nested, pinned, |id| is_folded(&[], false, id), keep);
        let (shown, hidden) = limit_rows(nested, pinned, Some(1), keep);
        let ids: Vec<(&str, usize)> =
            shown.iter().map(|r| (r.thread.id.as_str(), r.hidden)).collect();
        assert_eq!(ids, [("a", 0), ("c", 1), ("c2", 0), ("d", 0)]);
        assert_eq!(hidden, 1);
        // Unfolded by the user: all of them; searching: nothing folded.
        assert!(!is_folded(&["c".to_owned()], false, "c"));
        assert!(!is_folded(&[], true, "c"));
    }

    #[test]
    fn now_lists_each_thread_with_its_project_and_follows_a_remote_scope() {
        const APP: &str = "remote:0123456789abcdef:/srv/app";
        const DOCS: &str = "remote:0123456789abcdef:/srv/docs";
        let project = |path: &str, name: &str, threads: &[&str]| Project {
            path: path.into(),
            name: name.into(),
            threads: threads.iter().map(|t| (*t).to_owned()).collect(),
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        };
        let projects = [project("/Users/me/orbit", "orbit", &["o1"])];
        let projectless = ProjectlessGroup { threads: vec!["chat".into()], pinned: Vec::new() };
        // "stray" is in no listed project (another scope's): left out.
        let local = [thread("o1", None), thread("chat", None), thread("stray", None)];
        let remote_thread = |id: &str, project: &str| RemoteThread {
            summary: thread(id, None),
            server: "0123456789abcdef".into(),
            project: project.into(),
            path: String::new(),
            branch: None,
            worktree_status: None,
            unseen: false,
        };
        let remote_project = |id: &str, name: &str| host::RemoteProject {
            id: id.into(),
            path: id.splitn(3, ':').nth(2).unwrap_or_default().into(),
            name: name.into(),
            threads: Vec::new(),
            git: None,
        };
        let shares = [Some(host::RemoteShare {
            synced: true,
            projects: vec![remote_project(APP, "app"), remote_project(DOCS, "docs")],
            threads: vec![remote_thread("r1", APP), remote_thread("r2", DOCS)],
        })];
        let listed = |scope: Option<&remote::Scope<'_>>| {
            now_candidates(Some(&projectless), &projects, local.iter(), &shares, scope)
                .iter()
                .map(|c| format!("{}@{}", c.thread.id, c.project))
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(None), ["o1@orbit", "chat@No project", "r1@app", "r2@docs"]);
        let scope = remote::Scope::of(Some(APP));
        assert_eq!(listed(scope.as_ref())[2..], ["r1@app"]);
    }

    #[test]
    fn archiving_a_coordinator_takes_its_subthreads_along() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            thread("coord", None),
            thread("build", child("coord")),
            thread("review", child("coord")),
            thread("fix", child("build")),
            thread("other", None),
            // Its parent was archived already: not this one's.
            thread("orphan", child("gone")),
        ];
        assert_eq!(descendants("coord", &all), ["build", "review", "fix"]);
        assert!(descendants("other", &all).is_empty());
        assert!(descendants("gone-too", &all).is_empty());
        // A cycle can't come from the host, but doesn't loop.
        let cycle = [thread("x", child("y")), thread("y", child("x"))];
        assert_eq!(descendants("x", &cycle), ["y"]);
    }

    #[test]
    fn limits_parse_with_a_default() {
        assert_eq!(parse_limit(None), Some(DEFAULT_LIMIT));
        assert_eq!(parse_limit(Some("0")), None);
        assert_eq!(parse_limit(Some("20")), Some(20));
        assert_eq!(parse_limit(Some("lots")), Some(DEFAULT_LIMIT));
    }

    #[test]
    fn searching_the_archive_finds_a_computers_threads_by_its_name() {
        let a = ArchivedThread {
            id: "remote:0123456789abcdef:t1".into(),
            title: Some("Release plan".into()),
            project: "remote:0123456789abcdef:/srv/app".into(),
            project_name: "app".into(),
            preview: String::new(),
            parent: None,
            updated_at: 1,
            archived_at: 1,
        };
        let words = |q: &str| q.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        assert!(archived_matches(&a, Some("Build box"), &words("build")));
        assert!(archived_matches(&a, Some("Build box"), &words("box release")));
        assert!(!archived_matches(&a, Some("Build box"), &words("studio")));
        // This computer's: no computer to match.
        assert!(!archived_matches(&a, None, &words("build")));
    }

    #[test]
    fn an_archived_chat_with_no_project_says_so() {
        assert_eq!(archived_place(""), "No project");
        assert_eq!(archived_place("/Users/me/app"), "/Users/me/app");
        // Another computer's: its folder there, not the qualified id.
        assert_eq!(archived_place("remote:0123456789abcdef:/srv/app"), "/srv/app");
    }

    #[test]
    fn archive_respects_workspace_project_scope() {
        let archived = |id: &str, project: &str| ArchivedThread {
            id: id.into(),
            title: Some(id.into()),
            project: project.into(),
            project_name: "app".into(),
            preview: String::new(),
            parent: None,
            updated_at: 1,
            archived_at: 1,
        };
        let local_a = archived("a1", "/Users/me/app");
        let local_b = archived("b1", "/Users/me/other");
        let projectless = archived("p1", "");
        let remote_a = archived("remote:srv1:r1", "remote:srv1:/Users/me/app");
        let remote_other_server = archived("remote:srv2:r2", "remote:srv2:/Users/me/app");
        let all = [&local_a, &local_b, &projectless, &remote_a, &remote_other_server];

        let ids_for = |scope: Option<&str>| -> Vec<&str> {
            all.iter().filter(|a| archived_in_scope(a, scope)).map(|a| a.id.as_str()).collect()
        };

        // Unscoped: every archived thread shows.
        assert_eq!(ids_for(None), ["a1", "b1", "p1", "remote:srv1:r1", "remote:srv2:r2"]);
        // Local workspace project: only that local project (not projectless or same path on a remote).
        assert_eq!(ids_for(Some("/Users/me/app")), ["a1"]);
        // Remote workspace project: only that project on that computer.
        assert_eq!(ids_for(Some("remote:srv1:/Users/me/app")), ["remote:srv1:r1"]);
        // A project with nothing archived: empty list, and the scoped empty message.
        assert!(ids_for(Some("/Users/me/empty")).is_empty());
        assert_eq!(archived_empty_message(0, true), "Nothing archived in this project yet.");
        assert_eq!(archived_empty_message(2, true), "No archived threads match.");
        assert!(archived_empty_message(0, false).starts_with("Nothing archived yet."));
        assert_eq!(archived_empty_message(2, false), "No archived threads match.");
    }

    #[test]
    fn scoped_archived_row_omits_redundant_project_name() {
        let sidebar = Sidebar::default();
        let archive = Archive::default();
        let thread = ArchivedThread {
            id: "a1".into(),
            title: Some("Old bug".into()),
            project: "/Users/me/app".into(),
            project_name: "example-app".into(),
            preview: String::new(),
            parent: None,
            updated_at: 100,
            archived_at: 100,
        };
        let unscoped = format!("{:?}", sidebar.archived_row(&thread, None, true, &archive, 400));
        assert!(unscoped.contains("example-app · archived 5m"), "{unscoped}");

        let scoped = format!("{:?}", sidebar.archived_row(&thread, None, false, &archive, 400));
        assert!(scoped.contains("archived 5m"), "{scoped}");
        assert!(!scoped.contains("example-app · archived"), "{scoped}");
    }

    #[test]
    fn a_cycle_still_shows() {
        let all = [
            thread("x", Some(ThreadParent::Thread("y".into()))),
            thread("y", Some(ThreadParent::Thread("x".into()))),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        assert_eq!(nest(&rows, &[]).0.len(), 2);
        assert_eq!(nest(&rows, &["x".to_owned()]).0.len(), 2);
    }

    #[test]
    fn sidebar_new_thread_respects_workspace_tag_remote_threads_and_empty_workspaces() {
        let project_of = |t: &str| match t {
            "a1" => Some("/repo-a".into()),
            "b1" => Some("/repo-b".into()),
            "remote:srv1:r1" => Some("remote:srv1:/srv/a".into()),
            // Unknown or offline remote threads have no cached project.
            _ => None,
        };

        // T-erhi: tagged workspace collapses foreign threads to Here::Project("/repo-a").
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Project("/repo-a".into()),
                || unreachable!(),
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::Project("/repo-a".into())
        );
        // Tagged remote workspace preserves its qualified remote project id.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Project("remote:srv1:/srv/a".into()),
                || unreachable!(),
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::Project("remote:srv1:/srv/a".into())
        );
        // Untagged workspace with local or remote thread uses its owning project.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Thread("b1".into()),
                || unreachable!(),
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::Project("/repo-b".into())
        );
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Thread("remote:srv1:r1".into()),
                || unreachable!(),
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::Project("remote:srv1:/srv/a".into())
        );
        // Offline remote thread whose project isn't cached never falls back to a local project.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Thread("remote:srv1:offline".into()),
                || Some("a1".into()),
                project_of,
                || Some("/repo-a".into()),
            ),
            NewThreadTarget::None
        );
        // A local thread with no project (the "No project" group): the new
        // one has none either, even with a sole project open.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Thread("scratch1".into()),
                || unreachable!(),
                project_of,
                || Some("/only".into()),
            ),
            NewThreadTarget::Projectless
        );
        // Untagged empty workspace (Here::Nothing) never reaches for another workspace's
        // active thread: uses sole open project if unambiguous, else a chat with no project.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Nothing,
                || Some("a1".into()),
                project_of,
                || Some("/only".into()),
            ),
            NewThreadTarget::Project("/only".into())
        );
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Nothing,
                || Some("a1".into()),
                project_of,
                || None,
            ),
            NewThreadTarget::Projectless
        );
        // Non-workspace layout (Here::Unknown) falls back to active thread's project,
        // else host default.
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Unknown,
                || Some("remote:srv1:r1".into()),
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::Project("remote:srv1:/srv/a".into())
        );
        assert_eq!(
            resolve_new_thread_target(
                workspace::Here::Unknown,
                || None,
                project_of,
                || unreachable!(),
            ),
            NewThreadTarget::HostDefault
        );
    }

    #[test]
    fn sidebar_workspace_commands_resolve_project_and_thread_without_cross_workspace_leaks() {
        let local_project_of = |t: &str| match t {
            "a1" => Some("/repo-a".into()),
            "b1" => Some("/repo-b".into()),
            _ => None,
        };

        // Tagged local workspace with no focused thread still targets its project
        // for show-more and project-up/down, while thread commands see no thread.
        assert_eq!(
            command_local_project_of(
                workspace::Here::Project("/repo-a".into()),
                || Some("b1".into()),
                local_project_of,
            ),
            Some("/repo-a".into())
        );
        assert_eq!(
            command_thread_of(
                workspace::Here::Project("/repo-a".into()),
                || None,
                || Some("b1".into()),
            ),
            None
        );

        // M1: Tagged workspace (/repo-a) showing a foreign thread (b1) still targets b1
        // for thread commands (move-thread, thread-up/down) while project commands stay on /repo-a.
        assert_eq!(
            command_thread_of(
                workspace::Here::Project("/repo-a".into()),
                || Some("b1".into()),
                || Some("other".into()),
            ),
            Some("b1".into())
        );
        let entry = |id: u64, reference: &str| ViewEntry {
            id,
            plugin: "hal.conversation".into(),
            surface: "thread".into(),
            reference: reference.into(),
            props: "{}".into(),
            parent: Some(1),
            slot: format!("pane-{id}"),
        };
        let on_screen = vec![entry(3, "thread:b1"), entry(4, "panel:hal.files/files")];
        assert_eq!(onscreen_thread(&on_screen, Some("other"), |_| true), Some("b1".into()));
        assert_eq!(
            onscreen_thread(&[entry(4, "panel:hal.files/files")], Some("other"), |_| true),
            None
        );

        // Tagged remote workspace has no local project.
        assert_eq!(
            command_local_project_of(
                workspace::Here::Project("remote:srv1:/srv/a".into()),
                || Some("b1".into()),
                local_project_of,
            ),
            None
        );

        // Untagged workspace with a local thread targets that thread and its project.
        assert_eq!(
            command_thread_of(workspace::Here::Thread("a1".into()), || None, || Some("b1".into()),),
            Some("a1".into())
        );
        assert_eq!(
            command_local_project_of(
                workspace::Here::Thread("a1".into()),
                || Some("b1".into()),
                local_project_of,
            ),
            Some("/repo-a".into())
        );

        // Untagged workspace with a remote thread targets that thread for thread-up/down,
        // and has no local project.
        assert_eq!(
            command_thread_of(
                workspace::Here::Thread("remote:srv1:r1".into()),
                || None,
                || Some("b1".into()),
            ),
            Some("remote:srv1:r1".into())
        );
        assert_eq!(
            command_local_project_of(
                workspace::Here::Thread("remote:srv1:r1".into()),
                || Some("b1".into()),
                local_project_of,
            ),
            None
        );

        // Untagged empty workspace (Here::Nothing) never reaches for another workspace's
        // active thread.
        assert_eq!(
            command_thread_of(workspace::Here::Nothing, || None, || Some("b1".into())),
            None
        );
        assert_eq!(
            command_local_project_of(
                workspace::Here::Nothing,
                || Some("b1".into()),
                local_project_of,
            ),
            None
        );

        // Non-workspace layout (Here::Unknown) falls back to active thread.
        assert_eq!(
            command_thread_of(workspace::Here::Unknown, || None, || Some("b1".into())),
            Some("b1".into())
        );
        assert_eq!(
            command_local_project_of(
                workspace::Here::Unknown,
                || Some("b1".into()),
                local_project_of,
            ),
            Some("/repo-b".into())
        );
    }

    #[test]
    fn focused_remote_panel_suppresses_thread_active_highlight() {
        let view = |id: u64, reference: &str| ViewEntry {
            id,
            plugin: "remote".into(),
            surface: "pane".into(),
            reference: reference.into(),
            props: "{}".into(),
            parent: Some(1),
            slot: format!("pane-{id}"),
        };
        let panel_ref = "remote:0123456789abcdef:panel:hal.task-manager/main";
        let ctx_panel_ref = "remote:0123456789abcdef:panel:hal.files/pane#ctx={\"project\":\"/srv/repo\",\"thread\":\"t1\"}";
        let views = vec![
            view(3, "thread:local-1"),
            view(4, panel_ref),
            view(5, "remote:0123456789abcdef:file:/srv/a.rs"),
            view(6, ctx_panel_ref),
        ];
        assert_eq!(focused_remote_panel_ref(&views, Some(4)), Some(panel_ref));
        assert_eq!(focused_remote_panel_ref(&views, Some(3)), None);
        assert_eq!(focused_remote_panel_ref(&views, Some(5)), None);
        assert_eq!(focused_remote_panel_ref(&views, Some(6)), None);
        assert_eq!(focused_remote_panel_ref(&views, None), None);
    }

    #[test]
    fn search_down_lands_on_first_matching_remote_panel() {
        let entries = vec![
            (Entry::RemoteServer("0123456789abcdef".into()), 0),
            (Entry::RemotePanel("remote:0123456789abcdef:panel:hal.schedules/pane".into()), 0),
        ];
        assert_eq!(
            first_focus_entry(&entries),
            Some(&Entry::RemotePanel("remote:0123456789abcdef:panel:hal.schedules/pane".into()))
        );
    }

    #[test]
    fn indexed_group_rows_and_project_shown_match_every_project() {
        let threads: Vec<ThreadSummary> =
            (0..500).map(|i| thread(&format!("thread-{i:04}"), None)).collect();
        let projects: Vec<Project> = (0..20)
            .map(|p| Project {
                path: format!("/p/{p}"),
                name: format!("p{p}"),
                threads: (0..25).map(|j| format!("thread-{:04}", p * 25 + j)).collect(),
                pinned: Vec::new(),
                icon: None,
                icon_picked: false,
            })
            .collect();
        let sections: Vec<ExtensionRef> = Vec::new();
        let index: HashMap<&str, &ThreadSummary> =
            threads.iter().map(|t| (t.id.as_str(), t)).collect();
        let mut total = 0usize;
        for p in &projects {
            assert!(project_shown_indexed(p, &index, &sections));
            let rows = group_rows_indexed(&p.threads, &index);
            assert_eq!(rows.len(), 25);
            total += rows.len();
        }
        assert_eq!(total, 500);
    }

    #[test]
    fn all_tab_listed_ids_skips_collapsed_groups_unless_searching() {
        let threads = [thread("t-open", None), thread("t-folded", None)];
        let index: HashMap<&str, &ThreadSummary> =
            threads.iter().map(|t| (t.id.as_str(), t)).collect();
        let projects = vec![
            Project {
                path: "/open".into(),
                name: "open".into(),
                threads: vec!["t-open".into()],
                pinned: Vec::new(),
                icon: None,
                icon_picked: false,
            },
            Project {
                path: "/folded".into(),
                name: "folded".into(),
                threads: vec!["t-folded".into()],
                pinned: Vec::new(),
                icon: None,
                icon_picked: false,
            },
        ];
        let server = |id: &str| host::RemoteServer {
            id: id.into(),
            name: id.into(),
            initials: None,
            state: host::RemoteServerState::Connected,
            synced: true,
        };
        let remote_thread = |id: &str, project: &str| RemoteThread {
            summary: thread(id, None),
            server: String::new(),
            project: project.into(),
            path: String::new(),
            branch: None,
            worktree_status: None,
            unseen: false,
        };
        let servers = vec![server("srv-open"), server("srv-folded")];
        let shares = vec![
            Some(host::RemoteShare {
                projects: Vec::new(),
                threads: vec![
                    remote_thread("r-visible", "remote:srv-open:/a"),
                    remote_thread("r-proj-folded", "remote:srv-open:/b"),
                ],
                synced: true,
            }),
            Some(host::RemoteShare {
                projects: Vec::new(),
                threads: vec![remote_thread("r-srv-folded", "remote:srv-folded:/c")],
                synced: true,
            }),
        ];
        let collapsed = vec!["/folded".to_owned()];
        let remote_collapsed = vec![
            remote::server_collapse_key("srv-folded"),
            remote::project_collapse_key("srv-open", "remote:srv-open:/b"),
        ];

        // Not searching: collapsed local project, collapsed server, and collapsed
        // remote project are all skipped.
        let listed = all_tab_listed_ids(
            None,
            &projects,
            &index,
            &collapsed,
            &servers,
            &shares,
            &remote_collapsed,
            false,
        );
        assert_eq!(listed, vec!["t-open", "r-visible"]);

        // Searching: every local and remote thread is included regardless of folds.
        let searched = all_tab_listed_ids(
            None,
            &projects,
            &index,
            &collapsed,
            &servers,
            &shares,
            &remote_collapsed,
            true,
        );
        assert_eq!(
            searched,
            vec!["t-open", "t-folded", "r-visible", "r-proj-folded", "r-srv-folded"]
        );
    }
}
