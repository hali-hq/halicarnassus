//! A new thread's project chip: which project (folder) it starts in, and a
//! menu to move it to another one, or to any folder through the system's
//! picker, before its first message (`move-thread-to-folder`). ⌥O, a click
//! on the chip or on the greeting's project name (`project-menu`) opens it;
//! typing filters, ↑/↓ and Enter pick, Escape closes.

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
    /// Pick any folder with the system's picker.
    OpenFolder,
}

/// What the menu lists: the projects matching `query` (best first; all of
/// them in the sidebar's order when nothing's typed), then "Open folder…".
pub(crate) fn rows<'a>(projects: &'a [Project], query: &str) -> Vec<Row<'a>> {
    let query = query.trim();
    let mut out: Vec<Row> = if query.is_empty() {
        projects.iter().map(Row::Project).collect()
    } else {
        let mut scored: Vec<(i32, &Project)> = projects
            .iter()
            .filter_map(|p| {
                let name = util::fuzzy_score(query, &p.name);
                // The name counts for more than the rest of the path.
                let score = name.map(|s| s + 1000).or_else(|| util::fuzzy_score(query, &p.path))?;
                Some((score, p))
            })
            .collect();
        // Stable: equal scores keep the sidebar's order.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, p)| Row::Project(p)).collect()
    };
    out.push(Row::OpenFolder);
    out
}

/// The project thread `id` is in.
pub(crate) fn current<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.threads.iter().any(|t| t == id))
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
        if !host::thread(thread).is_some_and(|info| is_fresh(&info)) {
            return;
        }
        let projects = host::projects();
        self.project_query.clear();
        self.project_picked = current(&projects, thread)
            .and_then(|c| {
                rows(&projects, "")
                    .iter()
                    .position(|r| matches!(r, Row::Project(p) if p.path == c.path))
            })
            .unwrap_or(0);
        self.menu = Some((thread.to_owned(), Menu::Project));
        // The field outlives the menu: clear what was typed last time.
        host::set_input_text(&filter_id(thread), "");
        host::set_timer(50, &format!("project-focus:{thread}"));
    }

    /// Close the menu; the keyboard goes back to the message.
    fn close_project_menu(&mut self, thread: &str) {
        self.menu = None;
        self.project_query.clear();
        host::focus_input(&input_id(thread));
    }

    /// A key in the menu's filter: ↑/↓ move, Enter picks, Escape closes.
    pub(crate) fn project_key(&mut self, thread: &str, key: &str) {
        let projects = host::projects();
        let rows = rows(&projects, &self.project_query);
        match key {
            "up" => self.project_picked = self.project_picked.saturating_sub(1),
            "down" => {
                self.project_picked = (self.project_picked + 1).min(rows.len().saturating_sub(1))
            }
            "enter" => {
                if let Some(row) = rows.get(self.project_picked).copied() {
                    self.pick_project(thread, row);
                }
            }
            "escape" => self.close_project_menu(thread),
            _ => {}
        }
    }

    /// The filter's text changed: the best match is highlighted. (Not
    /// when it's only cleared on opening: the current project stays lit.)
    pub(crate) fn project_filter(&mut self, text: String) {
        if text != self.project_query {
            self.project_query = text;
            self.project_picked = 0;
        }
    }

    /// A row was clicked: `project:<ix>:<thread>`, `ix` into [`rows`] as
    /// drawn.
    pub(crate) fn project_clicked(&mut self, arg: &str) {
        let Some((ix, thread)) = arg.split_once(':') else { return };
        let Ok(ix) = ix.parse::<usize>() else { return };
        let projects = host::projects();
        if let Some(row) = rows(&projects, &self.project_query).get(ix).copied() {
            self.pick_project(thread, row);
        }
    }

    fn pick_project(&mut self, thread: &str, row: Row) {
        match row {
            Row::Project(p) => {
                // Already there: nothing to move.
                if current(&host::projects(), thread).is_none_or(|c| c.path != p.path) {
                    move_to(thread, &p.path);
                }
            }
            Row::OpenFolder => host::pick_folder(&format!("{PICKED}{thread}"), "Start Thread Here"),
        }
        self.close_project_menu(thread);
    }

    /// The chip in a new thread's toolbar: the project's name (only its
    /// icon when `tight`), opening the menu above it.
    pub(crate) fn project_chip(&self, thread: &str, open: Option<Menu>, tight: bool) -> El {
        let projects = host::projects();
        let name = current(&projects, thread)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Project".to_owned());
        let key = self.keys.label(Switch::Project).map(|k| format!(" ({k})")).unwrap_or_default();
        let panel =
            if open == Some(Menu::Project) { self.project_menu(thread, &projects) } else { div() };
        menu_trigger(
            thread,
            Menu::Project,
            open,
            "folder",
            if tight { String::new() } else { name.clone() },
            None,
            "text-muted",
            panel,
        )
        .tooltip(format!("Start this thread in another project: {name}{key}"))
    }

    fn project_menu(&self, thread: &str, projects: &[Project]) -> El {
        let here = current(projects, thread).map(|p| p.path.as_str());
        let mut list = div().flex_col();
        for (ix, row) in rows(projects, &self.project_query).into_iter().enumerate() {
            let picked = ix == self.project_picked;
            let (glyph, label, detail, selected) = match row {
                Row::Project(p) => {
                    ("folder", p.name.clone(), tilde(&p.path), here == Some(p.path.as_str()))
                }
                Row::OpenFolder => ("folder-open", "Open folder…".to_owned(), String::new(), false),
            };
            list = list.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(8.)
                    .py(6.)
                    .rounded(8.)
                    .when(picked, |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .on_click(format!("project:{ix}:{thread}"))
                    .child(icon(glyph).size(14.).flex_none().text_color(if selected {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(text(label).text_sm().text_color("text").nowrap().flex_none())
                    .child(
                        text(detail)
                            .text_xs()
                            .text_color("text-faint")
                            .truncate()
                            .min_w_0()
                            .flex_1(),
                    )
                    .when(selected, |d| {
                        d.child(icon("check").size(14.).text_color("accent").flex_none())
                    }),
            );
        }
        menu_panel("project-menu")
            .child(
                div().px(8.).py(6.).text_sm().child(
                    text_input(filter_id(thread), "Find a project…")
                        .max_lines(1)
                        .intercept(&["up", "down", "enter", "escape"]),
                ),
            )
            .child(list)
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
fn move_to(thread: &str, folder: &str) {
    if let Err(err) = host::move_thread_to_folder(thread, folder) {
        host::log(&format!("couldn't move thread {thread} to {folder}: {err}"));
    }
}

/// `path` with the home folder as `~`.
fn tilde(path: &str) -> String {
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
        }
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Project(p) => p.name.clone(),
                Row::OpenFolder => "…".to_owned(),
            })
            .collect()
    }

    #[test]
    fn lists_every_project_then_open_folder() {
        let projects = [project("/a/alpha", "alpha", &["t1"]), project("/b/beta", "beta", &[])];
        assert_eq!(names(&rows(&projects, "")), ["alpha", "beta", "…"]);
        assert_eq!(names(&rows(&[], "")), ["…"]);
    }

    #[test]
    fn typing_finds_projects_by_name_before_path() {
        let projects = [
            project("/code/beta-tools", "tools", &[]),
            project("/code/beta", "beta", &[]),
            project("/code/gamma", "gamma", &[]),
        ];
        // "beta" names one project and is in the other's path: the name wins.
        assert_eq!(names(&rows(&projects, "beta")), ["beta", "tools", "…"]);
        // Nothing matches: only Open folder… is left.
        assert_eq!(names(&rows(&projects, "zzz")), ["…"]);
    }

    #[test]
    fn a_thread_is_in_the_project_listing_it() {
        let projects = [project("/a", "alpha", &["t1"]), project("/b", "beta", &["t2"])];
        assert_eq!(current(&projects, "t2").map(|p| p.name.as_str()), Some("beta"));
        assert!(current(&projects, "t3").is_none());
    }
}
