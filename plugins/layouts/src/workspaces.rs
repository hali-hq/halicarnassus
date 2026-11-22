//! Workspaces: the window's tabs. Each holds its own tiling tree; switching
//! tabs swaps the whole layout, like tmux windows. The sidebar is shared:
//! every tree has it (or not) at the same width, and it's mounted in one slot
//! whichever tree is drawn (see `tiling::slot_of`).
//!
//! Workspaces are free-form: you make and name them. One can be tagged with a
//! project, which names its tab and is where new threads its panes start go.
//! The tab bar sits in the title bar and only shows with two or more.
//!
//! The host only sees the workspace on screen. What the others show is sent
//! with `host::set_offscreen`, so the host keeps it alive (empty threads over
//! a restart, the views of their panes) and the sidebar can mark it.

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::{TITLEBAR_H, TRAFFIC_LIGHTS_W, tiling::Tiling};

/// Ids each workspace's tree has to itself: workspace `n`'s are
/// `n * SPAN + 1 .. (n + 1) * SPAN`. The first workspace keeps the ids its
/// tree had before there were workspaces.
pub const SPAN: u32 = 1 << 20;
/// The input in the tab menu that names the workspace.
const NAME_INPUT: &str = "ws-name";
const MAX_TAB_W: f32 = 200.;

pub struct Workspace {
    pub id: u32,
    /// What the user called it; else its tab says its project or what its
    /// focused pane shows.
    pub name: Option<String>,
    /// A project folder: names the tab and is where new threads go.
    pub project: Option<String>,
    pub tiling: Tiling,
}

impl Workspace {
    fn new(id: u32, tiling: Tiling) -> Self {
        let mut ws = Workspace {
            id,
            name: None,
            project: None,
            tiling,
        };
        ws.tiling.rebase(id * SPAN, SPAN);
        ws
    }
}

pub struct Workspaces {
    pub list: Vec<Workspace>,
    /// Index into `list` of the one on screen.
    pub active: usize,
    /// The workspace whose tab menu is open, and the highlighted row in it
    /// (none: the name field).
    menu: Option<(u32, Option<usize>)>,
    /// What was last sent with `set_offscreen`.
    sent_offscreen: Option<Vec<String>>,
}

impl Default for Workspaces {
    fn default() -> Self {
        Workspaces::from_tiling(Tiling::default())
    }
}

/// A row of the tab menu, below its name field.
enum MenuRow {
    Project(Option<String>, String),
    Close,
}

impl Workspaces {
    /// One workspace holding `tiling` (a tree saved before workspaces).
    pub fn from_tiling(tiling: Tiling) -> Self {
        Workspaces {
            list: vec![Workspace::new(0, tiling)],
            active: 0,
            menu: None,
            sent_offscreen: None,
        }
    }

    pub fn tiling(&self) -> &Tiling {
        &self.list[self.active].tiling
    }

    pub fn tiling_mut(&mut self) -> &mut Tiling {
        &mut self.list[self.active].tiling
    }

    pub fn all_mut(&mut self) -> impl Iterator<Item = &mut Tiling> {
        self.list.iter_mut().map(|w| &mut w.tiling)
    }

    /// The tab bar shows (and the trees lose the title bar) with two or more.
    pub fn has_tabs(&self) -> bool {
        self.list.len() > 1
    }

    /// Another workspace whose panes show `reference`.
    pub fn elsewhere(&self, reference: &str) -> Option<usize> {
        (0..self.list.len()).find(|&ix| ix != self.active && self.list[ix].tiling.shows(reference))
    }

    /// Go to workspace `ix`: the sidebar comes along as it is, and the
    /// keyboard goes to its focused pane. Returns whether it changed.
    pub fn switch(&mut self, ix: usize) -> bool {
        if !self.go(ix) {
            return false;
        }
        self.tiling_mut().refocus_soon();
        true
    }

    /// Go to workspace `ix` and focus the pane there showing `reference`
    /// (the sidebar's click on a thread another workspace shows).
    pub fn reveal_in(&mut self, ix: usize, reference: &str) -> bool {
        if !self.go(ix) {
            return false;
        }
        let tiling = self.tiling_mut();
        tiling.open(reference, Placement::Auto);
        tiling.reveal(reference);
        true
    }

    /// Make workspace `ix` the one on screen, bringing the sidebar along.
    fn go(&mut self, ix: usize) -> bool {
        if ix == self.active || ix >= self.list.len() {
            return false;
        }
        let sidebar = self.tiling().sidebar_width();
        self.tiling_mut().settle();
        self.menu = None;
        self.active = ix;
        self.tiling_mut().match_sidebar(sidebar);
        true
    }

    /// The next (or previous) workspace, wrapping around.
    pub fn step(&mut self, forward: bool) -> bool {
        let n = self.list.len();
        self.switch(if forward {
            (self.active + 1) % n
        } else {
            (self.active + n - 1) % n
        })
    }

    /// ⌘⇧T: a new workspace after this one, with one empty pane asking what
    /// to show.
    pub fn add(&mut self) {
        // The lowest id no workspace has, so ids (and the id ranges of their
        // trees) stay small however many come and go.
        let id = (0..).find(|id| self.index_of(*id).is_none()).unwrap_or(0);
        let tiling = Tiling::for_workspace(id * SPAN, None);
        self.list
            .insert(self.active + 1, Workspace::new(id, tiling));
        self.switch(self.active + 1);
    }

    /// Close workspace `ix` (never the last one). What its panes showed goes
    /// on running, as when a pane closes.
    pub fn close(&mut self, ix: usize) -> bool {
        let was_active = ix == self.active;
        if !self.remove(ix) {
            return false;
        }
        if was_active {
            self.tiling_mut().refocus_soon();
        }
        true
    }

    /// [`Workspaces::close`] without handing over the keyboard.
    fn remove(&mut self, ix: usize) -> bool {
        if self.list.len() < 2 || ix >= self.list.len() {
            return false;
        }
        self.menu = None;
        if ix == self.active {
            // To the one on its left, as browsers do (the right one if it's first).
            self.go(if ix == 0 { 1 } else { ix - 1 });
        }
        self.list.remove(ix);
        if self.active > ix {
            self.active -= 1;
        }
        true
    }

    /// Drag and drop: put workspace `from` (an id) where `to` is, before or
    /// after it.
    fn reorder(&mut self, from: u32, to: u32, after: bool) -> bool {
        let (Some(a), Some(_)) = (self.index_of(from), self.index_of(to)) else {
            return false;
        };
        if from == to {
            return false;
        }
        let active = self.list[self.active].id;
        let ws = self.list.remove(a);
        let b = self.index_of(to).unwrap_or(0);
        self.list.insert(if after { b + 1 } else { b }, ws);
        self.active = self.index_of(active).unwrap_or(0);
        true
    }

    fn index_of(&self, id: u32) -> Option<usize> {
        self.list.iter().position(|w| w.id == id)
    }

    /// Tag workspace `ix` with a project (or none). A workspace that shows
    /// nothing yet gets a new thread there.
    fn set_project(&mut self, ix: usize, project: Option<String>) {
        let active = ix == self.active;
        let Some(ws) = self.list.get_mut(ix) else {
            return;
        };
        let tagged = project.is_some();
        ws.tiling.project.clone_from(&project);
        ws.project = project;
        if tagged && active {
            ws.tiling.new_thread_if_empty();
        }
    }

    /// Tell the host what's shown but not on screen, if that changed: the
    /// other workspaces' tabs, and tabs behind others in this one.
    pub fn publish_offscreen(&mut self) {
        let mut refs: Vec<String> = Vec::new();
        for (ix, ws) in self.list.iter().enumerate() {
            if ix == self.active {
                refs.extend(ws.tiling.hidden_references());
            } else {
                refs.extend(ws.tiling.references());
            }
        }
        refs.sort_unstable();
        refs.dedup();
        if self.sent_offscreen.as_ref() != Some(&refs) {
            host::set_offscreen(&refs);
            self.sent_offscreen = Some(refs);
        }
    }

    // ---- The tab menu -------------------------------------------------------------

    /// Open (or close) workspace `id`'s tab menu, with its name field focused.
    fn toggle_menu(&mut self, id: u32) {
        if self.menu.is_some_and(|(m, _)| m == id) {
            self.menu = None;
            self.tiling_mut().refocus_soon();
            return;
        }
        self.menu = Some((id, None));
        let name = self
            .index_of(id)
            .and_then(|ix| self.list[ix].name.clone())
            .unwrap_or_default();
        host::set_input_text(NAME_INPUT, &name);
        host::set_timer(30, "ws-focus-name");
    }

    fn menu_rows(&self) -> Vec<MenuRow> {
        let mut rows = vec![MenuRow::Project(None, "No project".into())];
        rows.extend(
            host::projects()
                .into_iter()
                .map(|p| MenuRow::Project(Some(p.path), p.name)),
        );
        if self.has_tabs() {
            rows.push(MenuRow::Close);
        }
        rows
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.tiling_mut().refocus_soon();
    }

    /// Save the name typed in the menu's field.
    fn rename(&mut self, id: u32, text: &str) {
        if let Some(ix) = self.index_of(id) {
            let name = text.trim();
            self.list[ix].name = (!name.is_empty()).then(|| name.to_owned());
        }
    }

    fn pick(&mut self, id: u32, row: usize) -> bool {
        let Some(ix) = self.index_of(id) else {
            return false;
        };
        match self.menu_rows().into_iter().nth(row) {
            Some(MenuRow::Project(project, _)) => {
                self.close_menu();
                self.set_project(ix, project);
                true
            }
            Some(MenuRow::Close) => self.close(ix),
            None => false,
        }
    }

    /// Open the active workspace's tab menu (a command, so it has a key).
    pub fn menu_for_active(&mut self) {
        let id = self.list[self.active].id;
        self.toggle_menu(id);
    }

    // ---- Events -----------------------------------------------------------------

    /// A tab bar event. Returns `None` if it isn't one (the tiling's, then),
    /// else whether anything worth saving changed.
    pub fn handle(&mut self, event: &UiEvent) -> Option<bool> {
        match event {
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
                let id: Option<u32> = arg.split(':').next().and_then(|s| s.parse().ok());
                Some(match (name, id) {
                    ("ws-go", Some(id)) => match self.index_of(id) {
                        Some(ix) => self.switch(ix),
                        None => false,
                    },
                    ("ws-new", _) => {
                        self.add();
                        true
                    }
                    ("ws-menu", Some(id)) => {
                        self.toggle_menu(id);
                        false
                    }
                    ("ws-close-menu", _) => {
                        self.menu = None;
                        false
                    }
                    ("ws-close", Some(id)) => match self.index_of(id) {
                        Some(ix) => self.close(ix),
                        None => false,
                    },
                    ("ws-pick", Some(id)) => {
                        let row = arg.split(':').nth(1).and_then(|s| s.parse().ok());
                        row.is_some_and(|row| self.pick(id, row))
                    }
                    _ => return None,
                })
            }
            UiEvent::Dropped(drop) => {
                let from = drop
                    .payload
                    .strip_prefix("ws:")
                    .and_then(|s| s.parse().ok())?;
                let to = drop
                    .action
                    .strip_prefix("ws-drop:")
                    .and_then(|s| s.parse().ok())?;
                let after = matches!(drop.edge, DropEdge::Right | DropEdge::Bottom)
                    || (drop.edge == DropEdge::Center && self.index_of(from) < self.index_of(to));
                Some(self.reorder(from, to, after))
            }
            UiEvent::InputChanged(state) if state.id == NAME_INPUT => {
                if let Some((id, _)) = self.menu {
                    self.rename(id, &state.text);
                }
                Some(true)
            }
            UiEvent::InputKey((state, key)) if state.id == NAME_INPUT => {
                let Some((id, picked)) = self.menu else {
                    return Some(false);
                };
                let rows = self.menu_rows().len();
                Some(match key.as_str() {
                    "down" => {
                        self.menu = Some((
                            id,
                            Some(picked.map_or(0, |p| (p + 1).min(rows.saturating_sub(1)))),
                        ));
                        false
                    }
                    "up" => {
                        self.menu = Some((id, picked.and_then(|p| p.checked_sub(1))));
                        false
                    }
                    "enter" => match picked {
                        Some(row) => self.pick(id, row),
                        None => {
                            self.close_menu();
                            false
                        }
                    },
                    "escape" => {
                        self.close_menu();
                        false
                    }
                    _ => false,
                })
            }
            UiEvent::Timer(token) if token == "ws-focus-name" => {
                host::focus_input(NAME_INPUT);
                Some(false)
            }
            _ => None,
        }
    }

    // ---- Drawing ------------------------------------------------------------------

    /// What workspace `ix`'s tab says: its name, else its project's, else
    /// what its focused pane shows.
    fn title(&self, ix: usize, catalog: &[CatalogItem], projects: &[Project]) -> String {
        let ws = &self.list[ix];
        if let Some(name) = &ws.name {
            return name.clone();
        }
        if let Some(path) = &ws.project {
            return projects
                .iter()
                .find(|p| &p.path == path)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| {
                    path.rsplit('/')
                        .find(|s| !s.is_empty())
                        .unwrap_or(path)
                        .to_owned()
                });
        }
        crate::tiling::title_of(catalog, ws.tiling.command_reference())
    }

    /// The most pressing status among what workspace `ix`'s panes show:
    /// waiting for you, then failed, working, done.
    fn badge(&self, ix: usize, catalog: &[CatalogItem]) -> Option<EntryStatus> {
        let rank = |kind: StatusKind| match kind {
            StatusKind::Attention => 0,
            StatusKind::Failed => 1,
            StatusKind::Working => 2,
            StatusKind::Done => 3,
            StatusKind::Info => 4,
        };
        let refs = self.list[ix].tiling.references();
        catalog
            .iter()
            .filter(|item| refs.contains(&item.entry.reference))
            .filter_map(|item| item.entry.status.clone())
            .filter(|s| s.kind != StatusKind::Info)
            .min_by_key(|s| rank(s.kind))
    }

    /// The tab bar, in the title bar beside the traffic lights.
    pub fn render_bar(&self) -> El {
        let catalog = host::catalog();
        let projects = host::projects();
        let mut tabs = div()
            .flex_row()
            .items_center()
            .gap(2.)
            .min_w_0()
            .overflow_hidden();
        for ix in 0..self.list.len() {
            tabs = tabs.child(self.tab(ix, &catalog, &projects));
        }
        div()
            .h(TITLEBAR_H)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .pl(TRAFFIC_LIGHTS_W)
            .pr(8.)
            .bg("sidebar-bg")
            .border_b(1.)
            .border_color("border")
            .window_drag()
            .child(tabs)
            .child(
                div()
                    .flex_none()
                    .size(24.)
                    .rounded(6.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip("New workspace  ⌘⇧T")
                    .on_click("ws-new")
                    .child(icon("plus").size(14.)),
            )
    }

    /// Workspace `ix`'s tab: click to go there, right-click for its menu,
    /// drag to reorder.
    fn tab(&self, ix: usize, catalog: &[CatalogItem], projects: &[Project]) -> El {
        let ws = &self.list[ix];
        let active = ix == self.active;
        let title = self.title(ix, catalog, projects);
        // Background tabs say what's going on in them.
        let badge = if active {
            None
        } else {
            self.badge(ix, catalog)
        };
        let digit = (ix < 9).then(|| format!("⌘{}", ix + 1));
        div()
            .relative()
            .flex_row()
            .items_center()
            .gap(6.)
            .h(28.)
            .pl(10.)
            .pr(4.)
            .min_w(64.)
            .max_w(MAX_TAB_W)
            .rounded(7.)
            .text_sm()
            // Every tab has the border, so the active one's doesn't make it
            // wider and nudge the titles; only the active one shows it.
            .border_1()
            .when(active, |d| d.bg("surface-raised").border_color("border").text_color("text"))
            .when(!active, |d| {
                d.border_color(faded("border", 0.))
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
            })
            .tooltip(match &digit {
                Some(d) => format!("{title}  {d}"),
                None => title.clone(),
            })
            .on_click(action("ws-go", ws.id))
            .on_right_click(action("ws-menu", ws.id))
            .draggable(format!("ws:{}", ws.id))
            .drop_target(action("ws-drop", ws.id))
            .when_some(badge, |d, status| {
                d.child(
                    div()
                        .text_color(status_color(status.kind))
                        .child(status_mark(&status)),
                )
            })
            .when(ws.project.is_some() && ws.name.is_none(), |d| {
                d.child(icon("folder").size(12.).text_color("text-faint"))
            })
            .child(div().flex_1().min_w_0().truncate().child(title.clone()))
            .child(
                div()
                    .flex_none()
                    .size(18.)
                    .rounded(4.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip("Close workspace")
                    .on_click(action("ws-close", ws.id))
                    .child(icon("x").size(11.)),
            )
            .when(self.menu.is_some_and(|(m, _)| m == ws.id), |d| {
                d.child(self.menu(ws, &title))
            })
    }

    /// A tab's menu: its name, its project, closing it.
    fn menu(&self, ws: &Workspace, title: &str) -> El {
        let picked = self.menu.and_then(|(_, p)| p);
        let mut menu = overlay(OverlayAnchor::BelowLeft)
            .on_click_outside("ws-close-menu")
            .id("ws-menu")
            .mt(4.)
            .w(280.)
            .p(4.)
            .rounded(10.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .flex_col()
            .child(
                div()
                    .px(8.)
                    .py(6.)
                    .rounded(6.)
                    .border_1()
                    .border_color(if picked.is_none() { "accent" } else { "border" })
                    .child(
                        text_input(NAME_INPUT, title)
                            .max_lines(1)
                            .intercept(&["up", "down", "enter", "escape"]),
                    ),
            )
            .child(
                div()
                    .px(10.)
                    .pt(8.)
                    .pb(2.)
                    .text_xs()
                    .text_color("text-muted")
                    .child("Project"),
            );
        for (row, item) in self.menu_rows().into_iter().enumerate() {
            let (label, selected) = match &item {
                MenuRow::Project(path, name) => (name.clone(), ws.project == *path),
                MenuRow::Close => {
                    menu = menu.child(div().h(1.).my(4.).bg("border"));
                    ("Close workspace".to_owned(), false)
                }
            };
            menu = menu.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .when(picked == Some(row), |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .on_click(format!("ws-pick:{}:{row}", ws.id))
                    .child(div().w(14.).flex_none().when(selected, |d| {
                        d.child(icon("check").size(12.).text_color("accent"))
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            );
        }
        menu
    }
}

// ---- Saving ----------------------------------------------------------------------------

impl Persist for Workspaces {
    fn to_json(&self) -> Value {
        let list = self
            .list
            .iter()
            .map(|ws| {
                let mut map = std::collections::BTreeMap::new();
                map.insert("id".into(), ws.id.to_json());
                map.insert("name".into(), ws.name.to_json());
                map.insert("project".into(), ws.project.to_json());
                map.insert("tiling".into(), ws.tiling.to_json());
                Value::Object(map)
            })
            .collect();
        let mut map = std::collections::BTreeMap::new();
        map.insert("active".into(), self.active.to_json());
        map.insert("list".into(), Value::Array(list));
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let mut list: Vec<Workspace> = Vec::new();
        for item in value.get("list")?.as_array()? {
            let Some(tiling) = item.get("tiling").and_then(Tiling::from_json) else {
                continue;
            };
            let id = item.get("id").and_then(u32::from_json).unwrap_or(0);
            // Ids must be unique and keep their trees' ranges in u32 (a
            // hand-edited file): anything else gets the lowest free one.
            let taken = |id: u32| list.iter().any(|w| w.id == id);
            let id = if taken(id) || id >= u32::MAX / SPAN {
                (0..).find(|id| !taken(*id)).unwrap_or(0)
            } else {
                id
            };
            let mut ws = Workspace::new(id, tiling);
            ws.name = item
                .get("name")
                .and_then(Option::<String>::from_json)
                .flatten();
            ws.project = item
                .get("project")
                .and_then(Option::<String>::from_json)
                .flatten();
            ws.tiling.project = ws.project.clone();
            list.push(ws);
        }
        if list.is_empty() {
            return None;
        }
        let active = value
            .get("active")
            .and_then(usize::from_json)
            .unwrap_or(0)
            .min(list.len() - 1);
        Some(Workspaces {
            list,
            active,
            menu: None,
            sent_offscreen: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three() -> Workspaces {
        let mut w = Workspaces::default();
        w.list
            .push(Workspace::new(1, Tiling::for_workspace(SPAN, None)));
        w.list
            .push(Workspace::new(2, Tiling::for_workspace(2 * SPAN, None)));
        w
    }

    fn ids(w: &Workspaces) -> Vec<u32> {
        w.list.iter().map(|ws| ws.id).collect()
    }

    #[test]
    fn each_tree_has_its_own_ids() {
        let w = three();
        assert!(w.list[1].tiling.base() == SPAN && w.list[2].tiling.base() == 2 * SPAN);
        assert!(w.list[1].tiling.references().is_empty());
    }

    #[test]
    fn reordering_keeps_the_active_one() {
        let mut w = three();
        w.active = 0;
        assert!(w.reorder(0, 2, true));
        assert_eq!(ids(&w), [1, 2, 0]);
        assert_eq!(w.list[w.active].id, 0);
        assert!(w.reorder(0, 1, false));
        assert_eq!(ids(&w), [0, 1, 2]);
        assert!(!w.reorder(1, 1, false));
    }

    #[test]
    fn round_trips_through_json() {
        let mut w = three();
        w.list[1].name = Some("Docs".into());
        w.list[2].project = Some("/p".into());
        w.active = 2;
        let back = Workspaces::from_json(&w.to_json()).unwrap();
        assert_eq!(ids(&back), [0, 1, 2]);
        assert_eq!(back.active, 2);
        assert_eq!(back.list[1].name.as_deref(), Some("Docs"));
        assert_eq!(back.list[2].tiling.project.as_deref(), Some("/p"));
        assert_eq!(back.list[2].tiling.base(), 2 * SPAN);
    }

    #[test]
    fn a_tree_outside_its_range_is_renumbered() {
        // Workspace 1 handed a tree with ids from 0 (hand-edited, say).
        let ws = Workspace::new(1, Tiling::default());
        let ids = ws.tiling.ids();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| *id > SPAN && *id < 2 * SPAN), "{ids:?}");
        // The first workspace's tree keeps its ids.
        let first = Workspace::new(0, Tiling::default());
        assert_eq!(first.tiling.ids(), Tiling::default().ids());
    }

    #[test]
    fn the_sidebar_comes_along() {
        let mut w = three();
        let width = w.list[0].tiling.sidebar_width();
        assert!(width.is_some());
        assert_eq!(w.list[1].tiling.sidebar_width(), None);
        w.go(1);
        assert_eq!(w.tiling().sidebar_width(), width);
        // Hidden here, hidden there.
        w.tiling_mut().match_sidebar(None);
        w.go(2);
        assert_eq!(w.tiling().sidebar_width(), None);
        w.go(0);
        assert_eq!(w.tiling().sidebar_width(), None);
    }

    #[test]
    fn closing_goes_left_and_keeps_the_last() {
        let mut w = three();
        w.go(1);
        assert!(w.remove(1));
        assert_eq!(ids(&w), [0, 2]);
        assert_eq!(w.list[w.active].id, 0);
        // Closing one before the active one keeps it active.
        w.go(1);
        assert!(w.remove(0));
        assert_eq!(w.list[w.active].id, 2);
        assert!(!w.remove(0));
    }
}
