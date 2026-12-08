//! The Changes pane: a checkout's changes out of the conversation, the
//! files on one side and the picked file's diff on the other.
//!
//! What a pane shows is in its reference (`hal.changes.pane:<id>`, see
//! [`Source`]), so the layout keeps it across restarts: a thread (the
//! checkout it works in, following it into a worktree), whatever the
//! workspace you're in is about, or a checkout pinned from its header's
//! menu. Picking another rewrites the reference (`hal.layouts`'
//! `show-instead`). *Changes* (⌥⌘D, ⌘K, or a new pane's launcher
//! `hal.changes.pane:new`) opens one on the thread you're in, or on the
//! workspace's project.
//!
//! A checkout on screen is scanned when it's first drawn, and a moment
//! after a thread working in it changes something or the host says files
//! in it changed (`files-changed`: edits made anywhere, a commit, a
//! checkout, staging). The host says that for folders it indexes, so a
//! pane has it index its checkout.

use std::collections::HashSet;

use hal_sdk::{
    workspace::{self, Here},
    *,
};

use crate::{
    Changes, LAYOUTS, PANE_KIND, PANE_TITLE, Scanned, file_name, message, no_changes_hint, tick,
    what_it_is,
};

/// The launcher's id: a new pane's picker and ⌘K list it.
const LAUNCHER: &str = "new";
const FOLLOW: &str = "follow";
const THREAD: &str = "thread:";
/// Below this width (px) the diff goes under the list rather than beside it.
const WIDE: f32 = 640.;
/// Below this width (px) the header keeps only the branch and the buttons.
const NARROW: f32 = 480.;

/// What a pane shows, as its reference's id says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// `new`: the launcher, which becomes one of the others once drawn.
    Launcher,
    /// `follow` or an unrecognized id: what the workspace is about as it changes.
    #[default]
    Follow,
    /// `thread:<id>`: the checkout the thread works in.
    Thread(String),
    /// `/<folder>`: this checkout.
    Folder(String),
}

impl Source {
    pub fn parse(id: &str) -> Source {
        if id == LAUNCHER {
            return Source::Launcher;
        }
        if let Some(thread) = id.strip_prefix(THREAD).filter(|t| !t.is_empty()) {
            return Source::Thread(thread.to_owned());
        }
        if hal_sdk::path::is_absolute(id) {
            return Source::Folder(id.to_owned());
        }
        Source::Follow
    }

    pub fn id(&self) -> String {
        match self {
            Source::Launcher => LAUNCHER.to_owned(),
            Source::Follow => FOLLOW.to_owned(),
            Source::Thread(thread) => format!("{THREAD}{thread}"),
            Source::Folder(folder) => folder.clone(),
        }
    }

    /// Another computer's thread or folder.
    fn is_remote(&self) -> bool {
        matches!(self, Source::Thread(id) | Source::Folder(id) if hal_sdk::is_remote(id))
    }

    /// What a launcher in a workspace about `self` turns into: this
    /// device's thread or folder. Another computer's isn't one: the
    /// launcher stays, following the workspace, whether it's tagged with
    /// that computer's project (it hands over) or only shows its thread
    /// (it says so, and follows the next thread you go to).
    fn launches(self) -> Option<Self> {
        (!self.is_remote()).then_some(self)
    }

    pub fn reference(&self) -> String {
        Ref::new(PANE_KIND, self.id()).as_string()
    }

    fn of(view: &ViewInfo) -> Source {
        Ref::of(view).and_then(|r| r.id_of(PANE_KIND).map(Source::parse)).unwrap_or_default()
    }

    /// What the workspace you're in is about: its thread, else its project.
    pub fn here() -> Option<Source> {
        match workspace::here().or_active_thread() {
            Here::Thread(thread) => Some(Source::Thread(thread)),
            Here::Project(project) => Some(Source::Folder(project)),
            Here::Nothing | Here::Unknown => None,
        }
    }

    /// The checkout it shows now (its top folder), or why there's none.
    pub fn folder(&self) -> Result<String, &'static str> {
        const NOTHING_HERE: &str = "The workspace you're in has no thread or project to go by. \
            Go to a thread, or pick a worktree in the menu above.";
        match self {
            Source::Follow | Source::Launcher => {
                let here = workspace::here().or_active_thread();
                if here.remote() {
                    return Err(hal_sdk::remote::NOT_HERE);
                }
                here.folder().ok_or(NOTHING_HERE)
            }
            // Another computer's thread or folder: its checkout isn't here.
            Source::Thread(id) | Source::Folder(id) if hal_sdk::is_remote(id) => {
                Err(hal_sdk::remote::NOT_HERE)
            }
            Source::Thread(thread) => crate::checkout_of(thread).ok_or("The thread is gone."),
            Source::Folder(folder) => Ok(folder.clone()),
        }
    }
}

/// A Changes pane's own state (keyed by layout slot via `Panes`), so two
/// panes never move together and workspace switches don't reset them.
#[derive(Default)]
pub struct PaneView {
    /// What it was drawn for last (its reference).
    reference: String,
    /// What it shows: its reference's, or for the launcher, what it became.
    source: Source,
    /// The launcher became this (once per view).
    launched: Option<Source>,
    /// The checkout it shows, once known.
    pub folder: Option<String>,
    /// The header's menu is open.
    pub menu: bool,
    /// The file picked in this pane, whose diff is shown.
    pub selected: Option<String>,
    /// The tree's folders folded in this pane (paths from the top).
    pub collapsed: HashSet<String>,
    /// The tree folder the highlight is on in this pane.
    pub cursor: Option<String>,
    /// This pane groups files by folder.
    pub grouped: bool,
    /// Grouped, this pane shows a tree.
    pub tree: bool,
    /// Shares of this pane's list and diff.
    pub split: Vec<f32>,
}

/// The scrolling box of a pane's file list, for `scroll_to_child`.
pub fn rows_id(pane_key: &str) -> String {
    format!("pane-rows:{pane_key}")
}

/// What the panes on screen, in tabs behind others and mounted by another
/// device show.
pub fn shown_sources() -> Vec<Source> {
    let prefix = format!("{PANE_KIND}:");
    let mut sources: Vec<Source> = hal_sdk::panes::all_views()
        .into_iter()
        .map(|v| v.reference)
        .chain(host::offscreen())
        .filter_map(|r| r.strip_prefix(&prefix).map(Source::parse))
        .filter(|s| *s != Source::Launcher)
        .collect();
    sources.sort_by_key(Source::id);
    sources.dedup();
    sources
}

impl Changes {
    pub(crate) fn pane(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        self.panes.learn(view.id);
        let reference = view.reference.clone();
        let default_grouped = self.grouped;
        let default_tree = self.tree;
        let default_split = self.split.clone();
        let (source, folder, menu, grouped, tree) = {
            let pane = self.panes.get_or_insert_with(view.id, || PaneView {
                grouped: default_grouped,
                tree: default_tree,
                split: default_split.clone(),
                ..PaneView::default()
            });
            if pane.split.len() < 2 {
                pane.split = default_split;
            }
            if pane.reference != reference {
                pane.reference.clone_from(&reference);
                pane.launched = None;
                pane.menu = false;
            }
            let mut source = Source::of(view);
            let mut focus = false;
            if source == Source::Launcher {
                match &pane.launched {
                    Some(launched) => source = launched.clone(),
                    // Have the pane show what the workspace is about instead.
                    // Not for another computer's thread or project: the
                    // launcher stays, and hands its pane over to that
                    // computer's Changes (below).
                    None => {
                        if let Some(here) = Source::here().and_then(Source::launches) {
                            // Another device's view stays a launcher showing
                            // it, and doesn't take the keyboard: this
                            // device's window isn't where it is.
                            let here_too = !hal_sdk::remote::mounted_elsewhere(view);
                            if here_too {
                                host::call_plugin(
                                    LAYOUTS,
                                    "show-instead",
                                    &[reference.clone(), here.reference()],
                                );
                            }
                            pane.launched = Some(here.clone());
                            focus = here_too;
                            source = here;
                        }
                    }
                }
            }
            let folder = source.folder();
            let next_folder = folder.as_ref().ok().cloned();
            if pane.folder != next_folder {
                pane.selected = None;
                pane.collapsed.clear();
                pane.cursor = None;
                pane.folder = next_folder;
            }
            pane.source = source.clone();
            let result = (source, folder, pane.menu, pane.grouped, pane.tree);
            if focus {
                self.focus_next = true;
            }
            result
        };
        if self.focus_next {
            self.focus_next = false;
            host::focus_view_itself(view.id);
        }
        // Following a workspace tagged with another computer's project:
        // that computer's Changes takes this pane's place.
        let handing = match (&source, &folder) {
            (Source::Follow | Source::Launcher, Err(why)) if *why == hal_sdk::remote::NOT_HERE => {
                hal_sdk::remote::hand_over(view, &reference)
            }
            _ => None,
        };
        let body = match &folder {
            Err(_) if let Some(handing) = &handing => message(handing, None),
            Err(why) => message("Nothing to show.", Some(*why)),
            Ok(folder) => {
                self.track(folder);
                self.index(folder);
                self.pane_body(view, folder)
            }
        };
        let narrow = view.width > 0. && view.width < NARROW;
        let header = self.pane_header(&source, folder.as_deref().ok(), menu, grouped, tree, narrow);
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .child(self.pane_hints(view.id, host::focused_view() == Some(view.id)))
    }

    /// Have the host index `folder`, once, so it says `files-changed` when
    /// files in it change: the pane then scans it again, whoever changed
    /// them. The list itself isn't wanted.
    fn index(&mut self, folder: &str) {
        if self.indexed.insert(folder.to_owned()) {
            host::search_files(folder, "", 1);
            self.declare(None);
        }
    }

    fn pane_body(&mut self, view: &ViewInfo, folder: &str) -> El {
        let rows = match self.subjects.get(folder).and_then(|s| s.scan.as_ref()) {
            _ if self.waiting => Err(message(
                "Waiting for you to let Changes run git.",
                Some("The app asked; it reads the diff and changes nothing."),
            )),
            None => Err(div()
                .p(16.)
                .flex_row()
                .gap(8.)
                .items_center()
                .child(spinner())
                .child(text("Asking git…").text_sm().text_color("text-muted"))),
            Some(Scanned::NoGit) => Err(message("Not a git checkout.", Some(folder))),
            Some(Scanned::Failed(err)) => Err(message("git didn't answer.", Some(err))),
            Some(Scanned::Ready(scan)) if scan.files.is_empty() => {
                Err(message("No changes.", Some(no_changes_hint(scan.mode))))
            }
            Some(Scanned::Ready(_)) => Ok(()),
        };
        if let Err(shown) = rows {
            self.pane_rows.remove(&rows_id(&self.panes.key(view.id)));
            return shown;
        }
        let key = self.panes.key(view.id);
        let list_id = rows_id(&key);
        // A virtual list: only the rows on screen are drawn (and sent, to a
        // paired computer), however many files changed. Built again only
        // when what they show changed.
        let fingerprint = self.rows_fingerprint(folder, view.id);
        let keys = match self.pane_rows.get(&list_id) {
            Some((built, keys, _)) if *built == fingerprint => keys.clone(),
            _ => {
                let Some(Some(Scanned::Ready(scan))) = self.subjects.get(folder).map(|s| &s.scan)
                else {
                    return div();
                };
                let rows = self.keyed_file_rows(folder, Some(view.id), scan, |ix| {
                    action("pick", format!("{folder}|{ix}"))
                });
                let (keys, rows): (Vec<String>, Vec<El>) = rows.into_iter().unzip();
                self.pane_rows.insert(list_id.clone(), (fingerprint, keys.clone(), rows));
                keys
            }
        };
        let list = div()
            .size_full()
            .flex_col()
            .py(6.)
            .child(div().flex_1().min_h_0().child(list(list_id, keys, false)));
        let diff =
            self.diff_panel(folder, Some(view.id), format!("pane-diff:{key}")).unwrap_or_else(div);
        let wide = view.width == 0. || view.width >= WIDE;
        let axis = if wide { Axis::Horizontal } else { Axis::Vertical };
        let sizes = self
            .panes
            .get(view.id)
            .map(|p| p.split.clone())
            .filter(|s| s.len() >= 2)
            .unwrap_or_else(|| self.split.clone());
        split(format!("split:{key}"), axis, sizes).child(list).child(diff)
    }

    /// The branch (its menu), the counts and the buttons. `narrow` leaves out
    /// what the changes are against, the counts and the tick's label, so the
    /// branch name keeps room.
    fn pane_header(
        &self,
        source: &Source,
        folder: Option<&str>,
        menu: bool,
        grouped: bool,
        tree: bool,
        narrow: bool,
    ) -> El {
        let state = folder.and_then(|f| self.subjects.get(f));
        let scan = match state.and_then(|s| s.scan.as_ref()) {
            Some(Scanned::Ready(scan)) => Some(scan),
            _ => None,
        };
        let name = scan
            .map(|s| s.branch.clone())
            .filter(|b| !b.is_empty() && b != "HEAD")
            .or_else(|| folder.map(|f| file_name(f).to_owned()))
            .unwrap_or_else(|| PANE_TITLE.to_owned());
        let mut title = div()
            .flex_row()
            .items_center()
            .gap(6.)
            .min_w_0()
            .px(6.)
            .py(3.)
            .rounded(6.)
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("menu", ""))
            .when_some(folder, |d, f| d.tooltip(f.to_owned()))
            .child(icon("git-branch").size(14.).text_color("accent"))
            .child(div().max_w(220.).min_w_0().truncate().medium().child(name))
            .when_some(scan.filter(|_| !narrow).map(what_it_is), |d, what| {
                d.child(div().min_w_0().truncate().text_xs().text_color("text-faint").child(what))
            })
            .when(*source == Source::Follow, |d| {
                d.child(text("following").text_xs().text_color("accent"))
            })
            .child(icon("chevron-down").size(12.).text_color("text-faint"));
        if menu {
            title = title.child(self.source_menu(source, scan));
        }
        let running = state.is_some_and(|s| s.running);
        let group_tip = format!("Group by folder ({})", keys::label("group"));
        let tree_tip = format!("Show folders as a tree ({})", keys::label("tree"));
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(6.)
            .py(6.)
            .border_b(1.)
            .border_color("border")
            .child(div().flex_1().min_w_0().flex_row().child(title))
            .when_some(scan.filter(|s| !narrow && !s.files.is_empty()), |d, scan| {
                let n = scan.files.len();
                d.child(
                    div()
                        .flex_none()
                        .flex_row()
                        .gap(6.)
                        .text_xs()
                        .child(
                            text(format!("{n} file{}", if n == 1 { "" } else { "s" }))
                                .text_color("text-muted"),
                        )
                        .child(text(format!("+{}", scan.added())).text_color("success"))
                        .child(text(format!("−{}", scan.removed())).text_color("danger")),
                )
            })
            .when(running, |d| d.child(spinner()))
            .child(
                tick(if narrow { "" } else { "Folders" }, grouped)
                    .text_xs()
                    .text_color("text-faint")
                    .tooltip(group_tip)
                    .on_click(action("group", "")),
            )
            .when(grouped, |d| {
                d.child(
                    tick(if narrow { "" } else { "Tree" }, tree)
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(tree_tip)
                        .on_click(action("tree", "")),
                )
            })
            .when_some(folder, |d, folder| {
                d.child(
                    icon_button("refresh")
                        .tooltip(format!("Ask git again ({})", keys::label("refresh")))
                        .on_click(action("refresh", folder)),
                )
            })
    }

    /// What a pane can show: the workspace you're in, the thread you're
    /// in, or one of the repository's worktrees.
    fn source_menu(&self, source: &Source, scan: Option<&crate::Scan>) -> El {
        let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, action("close-menu", ""))
            .w(280.)
            .max_h(400.)
            .scroll_y()
            .child(
                ui::menu_item("Follow the workspace you're in")
                    .hint(keys::label("follow"))
                    .selected(*source == Source::Follow)
                    .on_click(action("source", FOLLOW)),
            );
        if let Some(thread) = workspace::here().or_active_thread().thread() {
            let to = Source::Thread(thread.to_owned());
            let tip = host::thread(thread).and_then(|t| t.title).unwrap_or_default();
            menu = menu.child(
                ui::menu_item("The thread you're in")
                    .hint(keys::label("this-thread"))
                    .selected(*source == to)
                    .tooltip(tip)
                    .on_click(action("source", to.id())),
            );
        }
        let worktrees = scan.map_or(&[][..], |s| &s.worktrees[..]);
        if !worktrees.is_empty() {
            let keys = format!("{} {}", keys::label("prev-worktree"), keys::label("next-worktree"));
            menu = menu.child(ui::menu_heading_with_hint("Worktrees", keys));
        }
        for worktree in worktrees {
            let to = Source::Folder(worktree.path.clone());
            menu = menu.child(
                ui::menu_item(worktree.name())
                    .icon("git-branch")
                    .hint(worktree.branch.as_deref().unwrap_or("detached"))
                    .selected(*source == to)
                    .tooltip(worktree.path.clone())
                    .on_click(action("source", &worktree.path)),
            );
        }
        menu
    }

    fn pane_hints(&self, view: u64, focused: bool) -> El {
        keys::hint_bar(focused, || {
            let key = keys::label;
            let mut hints = vec![(format!("{}{}", key("prev"), key("next")), "files")];
            hints.extend(self.fold_hint(Some(view)));
            hints.extend([
                (key("open-file"), "open"),
                (key("next-worktree"), "worktree"),
                (key("follow"), "follow"),
                (key("refresh"), "refresh"),
            ]);
            hints
        })
    }

    /// The pane's own clicks; `false` for ones it shares with the other views.
    pub(crate) fn pane_action(&mut self, view: u64, name: &str, arg: &str) -> bool {
        match name {
            "menu" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.menu = !pane.menu;
                }
            }
            "close-menu" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.menu = false;
                }
            }
            "source" => self.switch(view, &Source::parse(arg)),
            // "pick:<folder>|<index>": show that file's diff.
            "pick" => {
                if let Some((folder, ix)) = arg.rsplit_once('|')
                    && let Ok(ix) = ix.parse()
                {
                    self.select(folder, Some(view), ix);
                }
            }
            _ => return false,
        }
        true
    }

    /// One of `KEYS` in a pane showing `folder` (empty: none).
    pub(crate) fn pane_key(&mut self, view: u64, name: &str, folder: &str) {
        match name {
            "next" => self.walk(folder, Some(view), 1, true),
            "prev" => self.walk(folder, Some(view), -1, true),
            "next-file" => self.step(folder, Some(view), 1),
            "prev-file" => self.step(folder, Some(view), -1),
            "open" | "open-file" => {
                if !self.toggle_highlighted(folder, Some(view)) {
                    self.open_file(folder, Some(view));
                }
            }
            "refresh" => self.action(None, &action("refresh", folder)),
            "group" => {
                let on = !self.panes.get(view).map_or(self.grouped, |p| p.grouped);
                self.set_grouped(Some(view), on);
            }
            "tree" => {
                let on = !self.panes.get(view).map_or(self.tree, |p| p.tree);
                self.set_tree(Some(view), on);
            }
            "fold" => self.fold_key(folder, Some(view), false, true),
            "unfold" => self.fold_key(folder, Some(view), true, true),
            "follow" => self.switch(view, &Source::Follow),
            "this-thread" => {
                if let Some(thread) = workspace::here().or_active_thread().thread() {
                    self.switch(view, &Source::Thread(thread.to_owned()));
                }
            }
            "next-worktree" => self.step_worktree(view, folder, true),
            "prev-worktree" => self.step_worktree(view, folder, false),
            _ => {}
        }
    }

    /// Have pane `view` show `to` instead.
    fn switch(&mut self, view: u64, to: &Source) {
        let Some(pane) = self.panes.get_mut(view) else { return };
        pane.menu = false;
        let to = to.reference();
        if pane.reference != to {
            host::call_plugin(LAYOUTS, "show-instead", &[pane.reference.clone(), to]);
            self.focus_next = true;
        }
    }

    /// Pin the pane to the repository's next (or previous) worktree.
    fn step_worktree(&mut self, view: u64, folder: &str, forward: bool) {
        let Some(Scanned::Ready(scan)) = self.subjects.get(folder).and_then(|s| s.scan.as_ref())
        else {
            return;
        };
        let list = &scan.worktrees;
        let n = list.len();
        if n == 0 {
            return;
        }
        let next = match list.iter().position(|w| w.path == scan.top || w.path == folder) {
            Some(at) if forward => (at + 1) % n,
            Some(at) => (at + n - 1) % n,
            None => 0,
        };
        let to = Source::Folder(list[next].path.clone());
        self.switch(view, &to);
    }

    /// *Changes*: a pane on the thread you're in (or the workspace's
    /// project), or the one showing it already.
    pub(crate) fn open_pane(&mut self) {
        let source = Source::here().unwrap_or(Source::Follow);
        self.focus_next = true;
        host::open(&source.reference(), Placement::Auto);
    }

    /// A pane's tab: "Changes · <branch>", and what it goes by.
    pub(crate) fn pane_title(&self, source: &Source) -> (String, Option<String>) {
        let folder = source.folder().ok();
        let branch = folder
            .as_deref()
            .and_then(|f| match self.subjects.get(f).and_then(|s| s.scan.as_ref()) {
                Some(Scanned::Ready(scan)) => Some(scan.branch.clone()),
                _ => None,
            })
            .filter(|b| !b.is_empty() && b != "HEAD");
        let name = branch.or_else(|| folder.as_deref().map(|f| file_name(f).to_owned()));
        let title = match name {
            Some(name) => format!("{PANE_TITLE} · {name}"),
            None => PANE_TITLE.to_owned(),
        };
        let detail = match source {
            Source::Follow => Some("Follows the workspace you're in".to_owned()),
            Source::Thread(thread) => host::thread(thread).and_then(|t| t.title),
            Source::Folder(folder) => Some(folder.clone()),
            Source::Launcher => None,
        };
        (title, detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_round_trip_through_their_ids() {
        for source in [
            Source::Launcher,
            Source::Follow,
            Source::Thread("abc-123".into()),
            Source::Folder("/r/wt/a".into()),
        ] {
            assert_eq!(Source::parse(&source.id()), source);
        }
        assert_eq!(Source::parse("new"), Source::Launcher);
        assert_eq!(Source::parse(""), Source::Follow);
        assert_eq!(Source::parse("thread:"), Source::Follow);
        assert_eq!(Source::parse("C:/code/app"), Source::Folder("C:/code/app".into()));
        assert_eq!(Source::parse("relative/path"), Source::Follow);
        assert_eq!(Source::default(), Source::Follow);
    }

    #[test]
    fn a_launcher_turns_into_this_devices_thread_or_folder_only() {
        for here in [Source::Thread("abc-123".into()), Source::Folder("/r/a".into())] {
            assert_eq!(here.clone().launches(), Some(here));
        }
        assert_eq!(Source::Thread("remote:b1:abc".into()).launches(), None);
        assert_eq!(Source::Folder("remote:b1:/w/app".into()).launches(), None);
    }
}
