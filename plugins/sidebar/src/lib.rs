//! The project/thread sidebar.

use hal_sdk::*;

/// The title editor shown in place of a thread's title while renaming.
const RENAME: &str = "rename";
/// The archive's search field.
const SEARCH: &str = "archive-search";

#[derive(Default)]
struct Sidebar {
    /// Thread row under the pointer (shows its buttons).
    hovered: Option<String>,
    /// Projects the user folded away.
    collapsed: Vec<String>,
    /// The thread whose right-click menu is open.
    menu: Option<String>,
    /// The thread whose title is being edited.
    renaming: Option<Rename>,
    /// Showing archived threads instead of the projects.
    archive: Option<Archive>,
    /// Plugin names by id, for the threads a plugin started: refreshed by
    /// each `render`, fetched only when some thread was started by a plugin.
    plugin_names: Vec<(String, String)>,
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
        manifest("hal.sidebar", "Sidebar")
            .description("Projects and their threads")
            .panel("threads", "Threads")
            .command("new-thread", "New thread", Some("cmd-n"))
            .command("open-folder", "Open folder…", Some("cmd-o"))
            .command("archived", "Archived threads", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(collapsed) = util::restore(previous) {
            self.collapsed = collapsed;
        }
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.collapsed)
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        if let Some(archive) = &self.archive {
            return self.render_archive(archive);
        }
        let projects = host::projects();
        let threads = host::threads();
        let active = host::active_thread();
        // Threads showing in a pane (the active one is highlighted more strongly).
        let open: Vec<String> = host::views()
            .iter()
            .filter_map(|v| Some(Ref::parse(&v.reference)?.id_of(Ref::THREAD)?.to_owned()))
            .collect();
        // Showing in a tab that isn't on screen.
        let elsewhere: Vec<String> = host::offscreen()
            .iter()
            .filter_map(|r| Some(Ref::parse(r)?.id_of(Ref::THREAD)?.to_owned()))
            .collect();
        let now = host::now();
        self.plugin_names = if threads.iter().any(|t| matches!(t.parent, Some(ThreadParent::Plugin(_)))) {
            host::plugins().into_iter().map(|p| (p.id, p.name)).collect()
        } else {
            Vec::new()
        };

        let mut list = div().id("sidebar-scroll").flex_1().min_h_0().scroll_y().px(8.).pb(12.).flex_col().gap(10.);
        for project in &projects {
            let collapsed = self.collapsed.contains(&project.path);
            let mut rows: Vec<&ThreadSummary> = project
                .threads
                .iter()
                .filter_map(|id| threads.iter().find(|t| &t.id == id))
                .collect();
            rows.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
            let mut group = div().flex_col().gap(1.).child(
                div()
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
                    .on_click(action("toggle-project", &project.path))
                    .tooltip(project.path.clone())
                    .child(icon(if collapsed { "folder" } else { "folder-open" }).size(13.))
                    .child(div().flex_1().min_w_0().truncate().child(project.name.clone()))
                    .child(
                        icon_button("plus")
                            .size(18.)
                            .tooltip("New thread in this project")
                            .on_click(action("new-in", &project.path)),
                    ),
            );
            if !collapsed {
                for (thread, depth) in nest(&rows) {
                    let active = active.as_deref() == Some(&thread.id);
                    let location = host::thread_location(&thread.id);
                    group = group.child(self.thread_row(thread, depth, location.as_ref(), active, Shown::of(&thread.id, &open, &elsewhere), now));
                }
            }
            list = list.child(group);
        }

        div()
            .size_full()
            .flex_col()
            .child(
                div()
                    .p(8.)
                    .flex_row()
                    .gap(6.)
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
                            .on_click("new-thread")
                            .child(icon("plus").size(14.).text_color("text-muted"))
                            .child(div().min_w_0().truncate().child("New thread"))
                            .child(div().flex_1())
                            .child(text("⌘N").flex_none().text_xs().text_color("text-faint")),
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
                            .tooltip("Open folder (⌘O)")
                            .on_click("open-folder")
                            .child(icon("folder-open").size(14.)),
                    ),
            )
            .child(list)
            .child(
                div()
                    .flex_none()
                    .border_t(1.)
                    .border_color("border")
                    .p(8.)
                    .flex_row()
                    .gap(4.)
                    .child(footer_button("sliders", "Settings", "settings"))
                    .child(footer_button("archive", "Archived", "archived"))
                    .child(div().flex_1())
                    .child(footer_button("command", "Commands  ⌘K", "palette")),
            )
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::Timer(t) if t == "focus-rename" => {
                if let Some(rename) = &self.renaming {
                    host::set_input_text(RENAME, &rename.text);
                    host::focus_input(RENAME);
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
            "new-thread" => host::new_thread(None),
            "open-folder" => host::open_folder(),
            "new-in" => host::new_thread(Some(arg)),
            // Where it's shown already (another workspace too), else here;
            // ⌥-click: here, even if another workspace shows it.
            "select" => {
                self.menu = None;
                let here = host::click_modifiers().iter().any(|m| m == "alt");
                host::open(&Ref::thread(arg).as_string(), if here { Placement::Replace } else { Placement::Auto });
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
            "row-menu" => self.menu = if self.menu.as_deref() == Some(arg) { None } else { Some(arg.to_owned()) },
            "close-menu" => self.menu = None,
            "archive" => {
                self.menu = None;
                host::archive_thread(arg);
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
                host::open(&Ref::thread(arg).as_string(), Placement::Auto);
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
            "rename-done" => {
                if let Some(rename) = self.renaming.take_if(|r| r.thread == arg) {
                    host::rename_thread(&rename.thread, &rename.text);
                }
            }
            "rename" => {
                self.menu = None;
                let title = host::threads().into_iter().find(|t| t.id == arg).and_then(|t| t.title);
                self.renaming = Some(Rename {
                    thread: arg.to_owned(),
                    text: title.unwrap_or_default(),
                    focused: false,
                });
                // Once the editor has rendered.
                host::set_timer(30, "focus-rename");
            }
            "toggle-project" => {
                if let Some(ix) = self.collapsed.iter().position(|p| p == arg) {
                    self.collapsed.remove(ix);
                } else {
                    self.collapsed.push(arg.to_owned());
                }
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
            "settings" => open_settings(None),
            "palette" => host::run_command("hal.palette/open"),
            _ => {}
        }
    }
}

/// Whether a pane shows a thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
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
}

impl Sidebar {
    /// `active`: the thread you're in; `shown`: whether a pane shows it.
    /// `depth`: how many parents up (nested rows indent). `worktree`: its
    /// folder, when that isn't the project's (a git worktree of it).
    fn thread_row(
        &self,
        thread: &ThreadSummary,
        depth: usize,
        location: Option<&WorkLocation>,
        active: bool,
        shown: Shown,
        now: u64,
    ) -> El {
        let open = shown == Shown::Here;
        let hovered = self.hovered.as_deref() == Some(&thread.id);
        let indent = INDENT * depth.min(MAX_DEPTH) as f32;
        let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
        let running = thread.status == ThreadStatus::Running;
        // Idle, but with work still going in the background (commands,
        // monitors, agents): not "nothing happening".
        let background = if running {
            0
        } else {
            host::thread_tasks(&thread.id).iter().filter(|t| t.background && t.status == "running").count()
        };
        let renaming = self.renaming.as_ref().is_some_and(|r| r.thread == thread.id);
        // The plugin that started it, if one did: named quietly after the title.
        let started_by = match &thread.parent {
            Some(ThreadParent::Plugin(id)) => Some(plugin_name(&self.plugin_names, id)),
            _ => None,
        };
        div()
            .id(format!("thread-{}", thread.id))
            .relative()
            .flex_row()
            .items_center()
            .gap(8.)
            .pl(28. + indent)
            .pr(6.)
            .py(5.)
            .rounded(6.)
            .text_sm()
            .when(active, |d| d.bg("surface-raised").text_color("text"))
            .when(!active && open, |d| d.text_color("text"))
            .when(!active && !open, |d| d.text_color("text-muted"))
            .when(open, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(15. + indent)
                        .top(12.)
                        .size(5.)
                        .rounded_full()
                        .bg(if active { "accent" } else { "text-faint" })
                        .tooltip("Open in a pane"),
                )
            })
            // A ring: a click goes to that workspace, ⌥-click opens it here.
            .when(shown == Shown::Elsewhere, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(14. + indent)
                        .top(11.)
                        .size(7.)
                        .rounded_full()
                        .border_1()
                        .border_color("text-faint")
                        .tooltip("Open in another tab or workspace (⌥-click opens it here)"),
                )
            })
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_click(action("select", &thread.id))
            .on_cmd_click(action("open-choosing", &thread.id))
            .on_right_click(action("row-menu", &thread.id))
            .on_hover(action("hover", &thread.id))
            // Drag onto a pane: its center shows the thread there, an edge splits.
            .when(!renaming, |d| d.draggable_reference(Ref::thread(thread.id.clone())))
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
                    .when_some(location, |d, loc| d.tooltip(format!("In {}", loc.dir)))
                    .child(title)
            })
            // In a linked worktree: its branch, quietly after the title.
            .when_some(
                location.filter(|l| l.worktree && !renaming).and_then(|l| l.branch.clone().or_else(|| l.commit.clone())),
                |d, branch| {
                    d.child(
                        div()
                            .flex_none()
                            .max_w(90.)
                            .flex_row()
                            .items_center()
                            .gap(3.)
                            .text_xs()
                            .text_color("text-faint")
                            .child(icon("git-branch").size(10.))
                            .child(div().min_w_0().truncate().child(branch)),
                    )
                },
            )
            .when_some(started_by.filter(|_| !renaming), |d, name| {
                d.child(
                    div()
                        .flex_none()
                        .max_w(80.)
                        .truncate()
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(format!("Started by the {name} plugin"))
                        .child(name.to_owned()),
                )
            })
            .child(if renaming {
                div()
            } else if thread.needs_input {
                div().size(7.).rounded_full().bg("warning").tooltip("Waiting for you")
            } else if running {
                spinner()
            } else if background > 0 && !hovered {
                div()
                    .flex_row()
                    .items_center()
                    .gap(2.)
                    .text_xs()
                    .text_color("accent")
                    .tooltip(if background == 1 {
                        "1 task running in the background".to_owned()
                    } else {
                        format!("{background} tasks running in the background")
                    })
                    .child(icon("terminal").size(12.))
                    .when(background > 1, |d| d.child(background.to_string()))
            } else if hovered {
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
            } else {
                text(util::short_age(now.saturating_sub(thread.updated_at)))
                    .text_xs()
                    .text_color("text-faint")
            })
            .when(self.menu.as_deref() == Some(thread.id.as_str()), |d| d.child(row_menu(thread)))
    }
}

/// The name of plugin `id` in `names`, else its id without the author's
/// prefix (`halicarnassus.tasks` → `tasks`), as for one that's gone.
fn plugin_name<'a>(names: &'a [(String, String)], id: &'a str) -> &'a str {
    names
        .iter()
        .find(|(p, _)| p == id)
        .map_or_else(|| id.rsplit('.').next().unwrap_or(id), |(_, name)| name.as_str())
}

/// How far each level of nesting indents a thread row.
const INDENT: f32 = 14.;
/// Deeper threads indent no further.
const MAX_DEPTH: usize = 4;

/// `rows` (already in order) with each thread started by another one moved
/// right under it, in the same order, with its depth. A parent outside
/// `rows` (another project, archived) leaves the thread at the top level.
fn nest<'a>(rows: &[&'a ThreadSummary]) -> Vec<(&'a ThreadSummary, usize)> {
    use std::collections::{HashMap, HashSet};
    // Runs on every sidebar render: one pass to group, one to walk.
    let ids: HashSet<&str> = rows.iter().map(|t| t.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&'a ThreadSummary>> = HashMap::new();
    let mut roots = Vec::new();
    for thread in rows {
        match &thread.parent {
            Some(ThreadParent::Thread(id)) if id != &thread.id && ids.contains(id.as_str()) => {
                children.entry(id.as_str()).or_default().push(thread)
            }
            _ => roots.push(*thread),
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut seen: HashSet<&str> = HashSet::new();
    let mut stack: Vec<(&'a ThreadSummary, usize)> = roots.iter().rev().map(|t| (*t, 0)).collect();
    while let Some((thread, depth)) = stack.pop() {
        // A cycle can't come from the host, but don't loop on one.
        if !seen.insert(thread.id.as_str()) {
            continue;
        }
        out.push((thread, depth));
        if let Some(kids) = children.get(thread.id.as_str()) {
            stack.extend(kids.iter().rev().map(|c| (*c, depth + 1)));
        }
    }
    // Threads in a cycle have no root: show them anyway.
    for thread in rows {
        if seen.insert(thread.id.as_str()) {
            out.push((thread, 0));
        }
    }
    out
}

/// Right-click on a thread: where to open it, and what else to do with it.
fn row_menu(thread: &ThreadSummary) -> El {
    let item = |label: &str, hint: &str, act: String| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(10.)
            .py(5.)
            .rounded(6.)
            .text_sm()
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .on_click(act)
            .child(div().flex_1().child(label.to_owned()))
            .child(text(hint.to_owned()).text_xs().text_color("text-faint"))
    };
    let id = &thread.id;
    overlay(OverlayAnchor::BelowLeft)
        .on_click_outside("close-menu")
        .id(format!("thread-menu-{id}"))
        .mt(2.)
        .w(220.)
        .p(4.)
        .rounded(10.)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .flex_col()
        .child(item("Open", "", action("select", id)))
        // Shown in a tab that isn't on screen: a click goes there, this opens it here.
        .when(host::offscreen().contains(&Ref::thread(id).as_string()), |d| {
            d.child(item("Open here", "⌥-click", action("open-here", id)))
        })
        .child(item("Open in a new pane", "⌘-click", action("open-choosing", id)))
        .child(item("Open in a new tab", "⌘⇧-click", action("open-in-tab", id)))
        .child(div().h(1.).my(4.).bg("border"))
        .when(thread.title.is_some(), |d| d.child(item("Rename", "", action("rename", id))))
        .when(thread.title.is_some(), |d| d.child(item("Fork", "", action("fork", id))))
        .child(item("Archive", "", action("archive", id)))
}

impl Sidebar {
    /// Archived threads, searchable, each with restore and delete.
    fn render_archive(&self, archive: &Archive) -> El {
        let now = host::now();
        let words: Vec<String> = archive.query.split_whitespace().map(str::to_lowercase).collect();
        let all = host::archived_threads();
        let total = all.len();
        let matches: Vec<ArchivedThread> = all
            .into_iter()
            .filter(|a| {
                let haystack = format!(
                    "{} {} {}",
                    a.title.as_deref().unwrap_or_default(),
                    a.preview,
                    a.project_name
                )
                .to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .collect();

        let mut list = div().id("archive-scroll").flex_1().min_h_0().scroll_y().px(8.).pb(12.).flex_col().gap(1.);
        if matches.is_empty() {
            let message = if total == 0 {
                "Nothing archived yet. Archive a thread from its row or right-click menu; it stays here until you restore or delete it."
            } else {
                "No archived threads match."
            };
            list = list.child(div().px(8.).py(12.).text_sm().text_color("text-faint").child(message));
        }
        for thread in &matches {
            list = list.child(self.archived_row(thread, archive, now));
        }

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
                            .child(div().flex_1().min_w_0().truncate().text_sm().medium().child(format!("Archived ({total})")))
                            .child(icon_button("x").size(20.).tooltip("Back to threads (Esc)").on_click("close-archive")),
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(text_input(SEARCH, "Search archived threads").max_lines(1).intercept(&["escape"])),
                            ),
                    ),
            )
            .child(list)
    }

    fn archived_row(&self, thread: &ArchivedThread, archive: &Archive, now: u64) -> El {
        let hovered = self.hovered.as_deref() == Some(&thread.id);
        let confirming = archive.confirm_delete.as_deref() == Some(&thread.id);
        let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
        let meta = format!("{} · archived {}", thread.project_name, util::short_age(now.saturating_sub(thread.archived_at)));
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
            .tooltip(thread.project.clone())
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
                                .tooltip("Restore to its project")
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
            .child(div().truncate().text_xs().text_color("text-faint").child(meta));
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
                    .child(small_button("Cancel", "text-muted", action("delete-cancel", &thread.id)))
                    .child(small_button("Delete", "danger", action("delete-confirmed", &thread.id))),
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

fn footer_button(icon_name: &str, label: &str, act: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_xs()
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .on_click(act)
        .child(icon(icon_name).size(13.))
        .child(label)
}

export_plugin!(Sidebar);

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
            plugin_source: None,
            parent,
        }
    }

    #[test]
    fn children_follow_their_parent() {
        let child = |p: &str| Some(ThreadParent::Thread(p.into()));
        let all = [
            thread("w2", child("o")),
            thread("a", None),
            thread("o", None),
            thread("w1", child("o")),
            thread("sub", child("w1")),
            thread("elsewhere", child("gone")),
            thread("p", Some(ThreadParent::Plugin("tasks".into()))),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        let order: Vec<(&str, usize)> = nest(&rows).iter().map(|(t, d)| (t.id.as_str(), *d)).collect();
        assert_eq!(
            order,
            [("a", 0), ("o", 0), ("w2", 1), ("w1", 1), ("sub", 2), ("elsewhere", 0), ("p", 0)]
        );
    }

    #[test]
    fn plugin_names_fall_back_to_the_id() {
        let names = [("halicarnassus.tasks".to_owned(), "Tasks".to_owned())];
        assert_eq!(plugin_name(&names, "halicarnassus.tasks"), "Tasks");
        assert_eq!(plugin_name(&names, "someone.gone"), "gone");
        assert_eq!(plugin_name(&names, "bare"), "bare");
    }

    #[test]
    fn a_cycle_still_shows() {
        let all = [
            thread("x", Some(ThreadParent::Thread("y".into()))),
            thread("y", Some(ThreadParent::Thread("x".into()))),
        ];
        let rows: Vec<&ThreadSummary> = all.iter().collect();
        assert_eq!(nest(&rows).len(), 2);
    }
}
