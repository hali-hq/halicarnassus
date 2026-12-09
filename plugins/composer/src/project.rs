//! A new thread's project menu: which project (folder) it starts in, and a
//! menu to move it to another one, or to any folder through the system's
//! picker, before its first message (`move-thread-to-folder`), or to start
//! a chat with no project instead. ⌥O or a click on the greeting's project
//! name (`project-menu`) opens it; typing filters, ↑/↓ and Enter pick,
//! Escape closes.

use hal_sdk::ui::{self, FilterAction};

use super::*;

/// What a folder picked for thread `t` comes back as: `project:<t>`.
const PICKED: &str = "project:";

/// The menu's filter field for `thread`.
pub(crate) fn filter_id(thread: &str) -> String {
    format!("composer-project:{thread}")
}

/// One row of the menu.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Row<'a> {
    Project(&'a Project),
    /// No project: a chat in a folder the app makes for it.
    NoProject,
    /// Pick any folder with the system's picker.
    OpenFolder,
}

/// What [`Row::NoProject`] is called.
const NO_PROJECT: &str = "No project";
/// What typing finds [`Row::NoProject`] by.
const NO_PROJECT_KEYWORDS: &str = "No project projectless scratch chat";

/// The projects thread `thread`'s menu offers: this computer's, or for a
/// new thread on another computer, that computer's (by qualified id, the
/// draft's own listing it). That computer's "No project" group is among
/// them when it shares one (#576).
pub(crate) fn menu_projects(thread: &str) -> Vec<Project> {
    let Some(draft) = host::remote_draft(thread) else { return host::projects() };
    let share = host::remote_threads(&draft.server);
    (share.map(|s| s.projects).unwrap_or_default().into_iter())
        .map(|p| Project {
            threads: if p.id == draft.project { vec![thread.to_owned()] } else { Vec::new() },
            path: p.id,
            name: p.name,
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        })
        .collect()
}

/// A project's folder as the menu shows it: another computer's path there,
/// or this one's with the home folder as `~`.
fn shown_path(path: &str) -> String {
    match path.strip_prefix("remote:").and_then(|rest| rest.split_once(':')) {
        Some((_, there)) => there.to_owned(),
        None => tilde(path),
    }
}

/// What the menu lists: the projects matching `query` (best first; all of
/// them in the sidebar's order when nothing's typed), then "No project"
/// (when it matches too), then "Open folder…". Another computer's new
/// thread gets its projects only.
pub(crate) fn rows<'a>(projects: &'a [Project], query: &str, remote: bool) -> Vec<Row<'a>> {
    let query = query.trim();
    let mut out: Vec<Row> = if query.is_empty() {
        projects.iter().map(Row::Project).collect()
    } else {
        let mut scored: Vec<(i32, &Project)> = projects
            .iter()
            .filter_map(|p| {
                // Another computer's "No project" is found as this one's.
                let name = if hal_sdk::remote::is_no_project(&p.path) {
                    util::fuzzy_score(query, NO_PROJECT_KEYWORDS)
                } else {
                    util::fuzzy_score(query, &p.name)
                };
                // The name counts for more than the rest of the path.
                let score = name.map(|s| s + 1000).or_else(|| util::fuzzy_score(query, &p.path))?;
                Some((score, p))
            })
            .collect();
        // Stable: equal scores keep the sidebar's order.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, p)| Row::Project(p)).collect()
    };
    if remote {
        return out;
    }
    if query.is_empty() || util::fuzzy_score(query, NO_PROJECT_KEYWORDS).is_some() {
        out.push(Row::NoProject);
    }
    out.push(Row::OpenFolder);
    out
}

/// The project thread `id` is in.
pub(crate) fn current<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.threads.iter().any(|t| t == id))
}

/// Whether `row` is where a thread is now: its project (`here`), or "No
/// project" for a chat with none (`projectless`).
fn is_current(row: Row, here: Option<&Project>, projectless: bool) -> bool {
    match row {
        Row::Project(p) => here.is_some_and(|c| c.path == p.path),
        Row::NoProject => projectless,
        Row::OpenFolder => false,
    }
}

impl Composer {
    /// Open (or, if it's open, close) `thread`'s project menu, the current
    /// project highlighted and the filter focused once it's drawn. Only
    /// before the first message.
    pub(crate) fn toggle_project_menu(&mut self, thread: &str) {
        if self.menu.as_ref().is_some_and(|(t, m)| t == thread && *m == Menu::Project) {
            self.close_project_menu(thread);
            return;
        }
        if !host::thread(thread).is_some_and(|info| can_change_project(&info)) {
            return;
        }
        let projects = menu_projects(thread);
        let here = current(&projects, thread);
        let projectless = is_projectless(thread);
        let remote = hal_sdk::is_remote(thread);
        let initial = rows(&projects, "", remote)
            .iter()
            .position(|r| is_current(*r, here, projectless))
            .unwrap_or(0);
        self.close_menus();
        self.project_menu.open(filter_id(thread), initial);
        self.menu = Some((thread.to_owned(), Menu::Project));
    }

    /// Close the menu; the keyboard goes back to the message.
    fn close_project_menu(&mut self, thread: &str) {
        self.close_menus();
        host::focus_input(&input_id(thread));
    }

    /// A key in the menu's filter: ↑/↓ move, Enter picks, Escape closes.
    pub(crate) fn project_key(&mut self, state: &InputState, thread: &str, key: &str) {
        let projects = menu_projects(thread);
        let rows = rows(&projects, self.project_menu.query(), hal_sdk::is_remote(thread));
        match self.project_menu.on_key(state, key, rows.len()) {
            FilterAction::Submit(ix) => {
                if let Some(row) = rows.get(ix).copied() {
                    self.pick_project(thread, row);
                }
            }
            FilterAction::Close => self.close_project_menu(thread),
            FilterAction::Moved(_)
            | FilterAction::SubmitEmpty
            | FilterAction::Extra
            | FilterAction::Ignored => {}
        }
    }

    /// A row was clicked: `project:<ix>:<thread>`, `ix` into [`rows`] as
    /// drawn.
    pub(crate) fn project_clicked(&mut self, arg: &str) {
        let Some((ix, thread)) = arg.split_once(':') else { return };
        let Ok(ix) = ix.parse::<usize>() else { return };
        let projects = menu_projects(thread);
        let remote = hal_sdk::is_remote(thread);
        if let Some(row) = rows(&projects, self.project_menu.query(), remote).get(ix).copied() {
            self.pick_project(thread, row);
        }
    }

    fn pick_project(&mut self, thread: &str, row: Row) {
        match row {
            Row::Project(p) => {
                // Already there: nothing to move.
                if current(&menu_projects(thread), thread).is_none_or(|c| c.path != p.path) {
                    move_to(thread, &p.path);
                }
            }
            // An untouched thread (all this menu is for) is disposable: a
            // new chat takes its place, and it's left as it is.
            Row::NoProject => {
                if !is_projectless(thread) {
                    host::new_projectless_thread(false);
                }
            }
            Row::OpenFolder => host::pick_folder(&format!("{PICKED}{thread}"), "Start Thread Here"),
        }
        self.close_project_menu(thread);
    }

    /// The menu itself, anchored above the composer card when open, `width`
    /// wide (the card's room, up to 360).
    pub(crate) fn project_menu(&self, thread: &str, width: f32) -> El {
        let projects = menu_projects(thread);
        let here = current(&projects, thread);
        let projectless = is_projectless(thread);
        let picked = self.project_menu.picked();
        let remote = hal_sdk::is_remote(thread);
        let items = rows(&projects, self.project_menu.query(), remote).into_iter().enumerate().map(
            |(ix, row)| {
                let (glyph, label, detail) = match row {
                    // Another computer's "No project" group, as this one's.
                    Row::Project(p) if hal_sdk::remote::is_no_project(&p.path) => {
                        ("message", NO_PROJECT.to_owned(), String::new())
                    }
                    Row::Project(p) => ("folder", p.name.clone(), shown_path(&p.path)),
                    Row::NoProject => ("message", NO_PROJECT.to_owned(), String::new()),
                    Row::OpenFolder => ("folder-open", "Open folder…".to_owned(), String::new()),
                };
                ui::menu_item(label)
                    .icon(glyph)
                    .detail(detail)
                    .selected(is_current(row, here, projectless))
                    .highlighted(ix == picked)
                    .on_click(format!("project:{ix}:{thread}"))
            },
        );

        self.project_menu
            .view_ref(OverlayAnchor::AboveLeft, "close-menu", "Find a project…")
            .width(width)
            .max_height(360.)
            .rows(items)
            .into_el()
    }
}

/// `files-picked` for a folder asked for by "Open folder…": `thread`
/// (from the token) moves there. Returns whether the token was ours.
pub(crate) fn folder_picked(token: &str, paths: &[String]) -> bool {
    let Some(thread) = token.strip_prefix(PICKED) else { return false };
    if let Some(path) = paths.first() {
        move_to(thread, path);
    }
    host::focus_input(&input_id(thread));
    true
}

/// Move `thread` to `folder`, saying why not in the log (only an unstarted
/// thread gets the menu, so a refusal is unexpected).
pub(crate) fn move_to(thread: &str, folder: &str) {
    if let Err(err) = host::move_thread_to_folder(thread, folder) {
        host::log(&format!("couldn't move thread {thread} to {folder}: {err}"));
    }
}

/// Whether `thread` is a chat with no project.
pub(crate) fn is_projectless(thread: &str) -> bool {
    host::projectless().threads.iter().any(|t| t == thread)
}

/// `path` with the home folder as `~`.
pub(crate) fn tilde(path: &str) -> String {
    let home = host::home_dir();
    match path.strip_prefix(home.trim_end_matches('/')) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(path: &str, name: &str, threads: &[&str]) -> Project {
        Project {
            path: path.into(),
            name: name.into(),
            threads: threads.iter().map(|t| (*t).to_owned()).collect(),
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        }
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Project(p) => p.name.clone(),
                Row::NoProject => "none".to_owned(),
                Row::OpenFolder => "…".to_owned(),
            })
            .collect()
    }

    #[test]
    fn lists_every_project_then_open_folder() {
        let projects = [project("/a/alpha", "alpha", &["t1"]), project("/b/beta", "beta", &[])];
        assert_eq!(names(&rows(&projects, "", false)), ["alpha", "beta", "none", "…"]);
        assert_eq!(names(&rows(&[], "", false)), ["none", "…"]);
    }

    #[test]
    fn another_computers_new_thread_lists_only_its_projects() {
        let projects = [project(
            "remote:aaaaaaaaaaaaaaaa:/srv/app",
            "app",
            &["remote:aaaaaaaaaaaaaaaa:new-1"],
        )];
        assert_eq!(names(&rows(&projects, "", true)), ["app"]);
        assert!(rows(&projects, "zzz", true).is_empty());
        assert_eq!(shown_path("remote:aaaaaaaaaaaaaaaa:/srv/app"), "/srv/app");
        let here = current(&projects, "remote:aaaaaaaaaaaaaaaa:new-1");
        assert!(is_current(Row::Project(&projects[0]), here, false));
    }

    #[test]
    fn typing_finds_projects_by_name_before_path() {
        let projects = [
            project("/code/beta-tools", "tools", &[]),
            project("/code/beta", "beta", &[]),
            project("/code/gamma", "gamma", &[]),
        ];
        // "beta" names one project and is in the other's path: the name wins.
        assert_eq!(names(&rows(&projects, "beta", false)), ["beta", "tools", "…"]);
        // Nothing matches: only Open folder… is left.
        assert_eq!(names(&rows(&projects, "zzz", false)), ["…"]);
        // "No project" is found by what it's called.
        for query in ["no project", "projectless", "scratch"] {
            assert_eq!(names(&rows(&projects, query, false)), ["none", "…"]);
        }
    }

    #[test]
    fn a_chat_with_no_project_has_no_project_as_its_current_row() {
        let projects = [project("/a", "alpha", &["t1"])];
        let alpha = Row::Project(&projects[0]);
        // In a project: that one.
        let here = current(&projects, "t1");
        assert!(is_current(alpha, here, false));
        assert!(!is_current(Row::NoProject, here, false));
        // A chat with no project: "No project".
        let here = current(&projects, "chat");
        assert!(!is_current(alpha, here, true));
        assert!(is_current(Row::NoProject, here, true));
        assert!(!is_current(Row::OpenFolder, here, true));
    }

    #[test]
    fn a_thread_is_in_the_project_listing_it() {
        let projects = [project("/a", "alpha", &["t1"]), project("/b", "beta", &["t2"])];
        assert_eq!(current(&projects, "t2").map(|p| p.name.as_str()), Some("beta"));
        assert!(current(&projects, "t3").is_none());
    }
}
