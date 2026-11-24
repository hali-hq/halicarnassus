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
//! A checkout on screen is scanned when it's first drawn, a moment after a
//! thread working in it changes something, and when it's drawn and its
//! scan is older than [`STALE_SECS`](crate::STALE_SECS).

use hal_sdk::{
    workspace::{self, Here},
    *,
};

use crate::{
    Changes, LAYOUTS, PANE_KIND, PANE_TITLE, SETTLE_MS, STALE_SECS, STALE_TIMER, Scanned,
    file_name, key_label, message, no_changes_hint, tick, what_it_is,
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
    #[default]
    Launcher,
    /// `follow`: what the workspace you're in is about, as it changes.
    Follow,
    /// `thread:<id>`: the checkout the thread works in.
    Thread(String),
    /// `/<folder>`: this checkout.
    Folder(String),
}

impl Source {
    pub fn parse(id: &str) -> Source {
        if id == FOLLOW {
            return Source::Follow;
        }
        if let Some(thread) = id.strip_prefix(THREAD).filter(|t| !t.is_empty()) {
            return Source::Thread(thread.to_owned());
        }
        if id.starts_with('/') {
            return Source::Folder(id.to_owned());
        }
        Source::Launcher
    }

    pub fn id(&self) -> String {
        match self {
            Source::Launcher => LAUNCHER.to_owned(),
            Source::Follow => FOLLOW.to_owned(),
            Source::Thread(thread) => format!("{THREAD}{thread}"),
            Source::Folder(folder) => folder.clone(),
        }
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
                workspace::here().or_active_thread().folder().ok_or(NOTHING_HERE)
            }
            Source::Thread(thread) => crate::checkout_of(thread).ok_or("The thread is gone."),
            Source::Folder(folder) => Ok(folder.clone()),
        }
    }
}

/// A pane on screen.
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
    menu: bool,
}

/// The scrolling box of a pane's file list, for `scroll_to_child`.
pub fn rows_id(view: u64) -> String {
    format!("pane-rows:{view}")
}

/// What the panes on screen and in tabs behind others show.
pub fn shown_sources() -> Vec<Source> {
    let prefix = format!("{PANE_KIND}:");
    let mut sources: Vec<Source> = host::views()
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
        let reference = view.reference.clone();
        let pane = self.panes.entry(view.id).or_default();
        if pane.reference != reference {
            *pane = PaneView { reference: reference.clone(), ..PaneView::default() };
        }
        let mut source = Source::of(view);
        if source == Source::Launcher {
            match &pane.launched {
                Some(launched) => source = launched.clone(),
                // Have the pane show what the workspace is about instead.
                None => {
                    if let Some(here) = Source::here() {
                        host::call_plugin(LAYOUTS, "show-instead", &[reference, here.reference()]);
                        pane.launched = Some(here.clone());
                        self.focus_next = true;
                        source = here;
                    }
                }
            }
        }
        let folder = source.folder();
        pane.source = source.clone();
        pane.folder = folder.as_ref().ok().cloned();
        let menu = pane.menu;
        if self.focus_next {
            self.focus_next = false;
            host::focus_view_itself(view.id);
        }
        let body = match &folder {
            Err(why) => message("Nothing to show.", Some(*why)),
            Ok(folder) => {
                self.track(folder);
                self.refresh_if_stale(folder);
                self.pane_body(view, folder)
            }
        };
        let narrow = view.width > 0. && view.width < NARROW;
        let header = self.pane_header(&source, folder.as_deref().ok(), menu, narrow);
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .child(self.pane_hints())
    }

    /// Ask again about a checkout whose scan is old, now that it's drawn.
    /// Nothing else draws the pane while threads are quiet, so a timer
    /// draws it again once the scan goes stale.
    fn refresh_if_stale(&mut self, folder: &str) {
        let Some(state) = self.subjects.get_mut(folder) else { return };
        let age = host::now().saturating_sub(state.scanned_at);
        let ready = state.scan.is_some() && !state.running && !state.dirty;
        // When to draw again: when this scan goes stale, or (a scan is
        // coming) a full interval after it starts.
        let mut due_ms = u32::try_from(STALE_SECS * 1000).unwrap_or(u32::MAX) + SETTLE_MS;
        if ready && age >= STALE_SECS {
            state.dirty = true;
            self.settle();
        } else if ready {
            due_ms = u32::try_from((STALE_SECS - age) * 1000).unwrap_or(u32::MAX);
        }
        if self.stale_timer.is_none() && !self.waiting {
            let token = timer_token(STALE_TIMER);
            host::set_timer(due_ms, &token);
            self.stale_timer = Some(token);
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
            Some(Scanned::Ready(scan)) => {
                Ok(self.file_rows(folder, scan, |ix| action("pick", format!("{folder}|{ix}"))))
            }
        };
        let rows = match rows {
            Ok(rows) => rows,
            Err(shown) => return shown,
        };
        let list =
            div().id(rows_id(view.id)).size_full().scroll_y().flex_col().py(6.).children(rows);
        let diff = self.diff_panel(folder, format!("pane-diff:{}", view.id)).unwrap_or_else(div);
        let wide = view.width == 0. || view.width >= WIDE;
        let axis = if wide { Axis::Horizontal } else { Axis::Vertical };
        split(format!("split:{}", view.id), axis, self.split.clone()).child(list).child(diff)
    }

    /// The branch (its menu), the counts and the buttons. `narrow` leaves out
    /// what the changes are against, the counts and the tick's label, so the
    /// branch name keeps room.
    fn pane_header(&self, source: &Source, folder: Option<&str>, menu: bool, narrow: bool) -> El {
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
        let group_tip = format!("Group by folder ({})", key_label(self.keys_of("group")));
        let tree_tip = format!("Show folders as a tree ({})", key_label(self.keys_of("tree")));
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
                tick(if narrow { "" } else { "Folders" }, self.grouped)
                    .text_xs()
                    .text_color("text-faint")
                    .tooltip(group_tip)
                    .on_click(action("group", "")),
            )
            .when(self.grouped, |d| {
                d.child(
                    tick(if narrow { "" } else { "Tree" }, self.tree)
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(tree_tip)
                        .on_click(action("tree", "")),
                )
            })
            .when_some(folder, |d, folder| {
                d.child(
                    icon_button("refresh")
                        .tooltip(format!("Ask git again ({})", key_label(self.keys_of("refresh"))))
                        .on_click(action("refresh", folder)),
                )
            })
    }

    /// What a pane can show: the workspace you're in, the thread you're
    /// in, or one of the repository's worktrees.
    fn source_menu(&self, source: &Source, scan: Option<&crate::Scan>) -> El {
        let mut menu = overlay(OverlayAnchor::BelowLeft)
            .on_click_outside(action("close-menu", ""))
            .mt(4.)
            .w(280.)
            .max_h(400.)
            .scroll_y()
            .p(4.)
            .rounded(8.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .flex_col()
            .text_sm()
            .child(menu_item(
                "Follow the workspace you're in",
                &key_label(self.keys_of("follow")),
                *source == Source::Follow,
                action("source", FOLLOW),
            ));
        if let Some(thread) = workspace::here().or_active_thread().thread() {
            let to = Source::Thread(thread.to_owned());
            let tip = host::thread(thread).and_then(|t| t.title).unwrap_or_default();
            menu = menu.child(
                menu_item(
                    "The thread you're in",
                    &key_label(self.keys_of("this-thread")),
                    *source == to,
                    action("source", to.id()),
                )
                .when(!tip.is_empty(), |d| d.tooltip(tip)),
            );
        }
        let worktrees = scan.map_or(&[][..], |s| &s.worktrees[..]);
        if !worktrees.is_empty() {
            let keys = format!(
                "{} {}",
                key_label(self.keys_of("prev-worktree")),
                key_label(self.keys_of("next-worktree"))
            );
            menu = menu.child(
                div()
                    .flex_row()
                    .px(8.)
                    .pt(8.)
                    .pb(3.)
                    .text_xs()
                    .text_color("text-faint")
                    .child(div().flex_1().medium().child("Worktrees"))
                    .child(keys),
            );
        }
        for worktree in worktrees {
            let to = Source::Folder(worktree.path.clone());
            menu = menu.child(
                menu_item(
                    worktree.name(),
                    worktree.branch.as_deref().unwrap_or("detached"),
                    *source == to,
                    action("source", &worktree.path),
                )
                .tooltip(worktree.path.clone()),
            );
        }
        menu
    }

    fn pane_hints(&self) -> El {
        let key = |name: &str| key_label(self.keys_of(name));
        let mut hints = vec![format!("{}{} files", key("prev"), key("next"))];
        hints.extend(self.fold_hint());
        hints.extend([
            format!("{} open", key("open-file")),
            format!("{} worktree", key("next-worktree")),
            format!("{} follow", key("follow")),
            format!("{} refresh", key("refresh")),
        ]);
        div()
            .flex_none()
            .px(12.)
            .py(4.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .truncate()
            .child(hints.join("  ·  "))
    }

    /// The pane's own clicks; `false` for ones it shares with the other views.
    pub(crate) fn pane_action(&mut self, view: u64, name: &str, arg: &str) -> bool {
        match name {
            "menu" => {
                if let Some(pane) = self.panes.get_mut(&view) {
                    pane.menu = !pane.menu;
                }
            }
            "close-menu" => {
                if let Some(pane) = self.panes.get_mut(&view) {
                    pane.menu = false;
                }
            }
            "source" => self.switch(view, &Source::parse(arg)),
            // "pick:<folder>|<index>": show that file's diff.
            "pick" => {
                if let Some((folder, ix)) = arg.rsplit_once('|')
                    && let Ok(ix) = ix.parse()
                {
                    self.select(folder, ix);
                }
            }
            _ => return false,
        }
        true
    }

    /// One of `KEYS` in a pane showing `folder` (empty: none).
    pub(crate) fn pane_key(&mut self, view: u64, name: &str, folder: &str) {
        match name {
            "next" => self.walk(folder, 1, true),
            "prev" => self.walk(folder, -1, true),
            "next-file" => self.step(folder, 1),
            "prev-file" => self.step(folder, -1),
            "open" | "open-file" => {
                if !self.toggle_highlighted(folder) {
                    self.open_file(folder);
                }
            }
            "refresh" => self.action(None, &action("refresh", folder)),
            "group" => self.set_grouped(!self.grouped),
            "tree" => self.set_tree(!self.tree),
            "fold" => self.fold_key(folder, false, true),
            "unfold" => self.fold_key(folder, true, true),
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
        let Some(pane) = self.panes.get_mut(&view) else { return };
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

/// A menu row: its label, a faint hint on the right (a key, a branch), and
/// a tick when it's what's shown.
fn menu_item(label: &str, hint: &str, checked: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(5.)
        .rounded(5.)
        .text_color("text")
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(
            div()
                .w(12.)
                .flex_none()
                .when(checked, |d| d.child(icon("check").size(12.).text_color("accent"))),
        )
        .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
        .child(
            div()
                .flex_none()
                .max_w(120.)
                .truncate()
                .text_xs()
                .text_color("text-faint")
                .child(hint.to_owned()),
        )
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
        // Anything else is the launcher, which shows what the workspace is about.
        assert_eq!(Source::parse(""), Source::Launcher);
        assert_eq!(Source::parse("thread:"), Source::Launcher);
        assert_eq!(Source::parse("relative/path"), Source::Launcher);
    }
}
