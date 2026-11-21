//! The tiling layout: panes split as deep as you like, in any direction.
//!
//! Each pane shows a conversation (header, transcript and composer, following
//! the active thread or pinned to one) or any plugin's panel. Drag a pane's
//! grip onto another pane's edge to move it there, or onto its center to swap
//! the two; drag a divider to resize; use the pane's buttons and menu to split,
//! close or change what it shows.

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::{TITLEBAR_H, TRAFFIC_LIGHTS_W};

const SIDEBAR: &str = "hal.sidebar/threads";
const HEADER: &str = "hal.conversation/header";
const TRANSCRIPT: &str = "hal.conversation/transcript";
const COMPOSER: &str = "hal.composer/composer";
/// Header height of panes below the top row (the top row doubles as the title bar).
const PANE_HEADER_H: f32 = 34.;
const MIN_PANE: f32 = 160.;
/// The region plugins put their panel in to be shown beside the conversation.
const ASIDE: &str = "aside";

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// A thread's header, transcript and composer; `None` follows the active thread.
    Conversation(Option<String>),
    /// Any plugin's panel ("<plugin-id>/<panel>").
    Panel(String),
}

#[derive(Clone, Debug)]
pub struct Pane {
    pub id: u32,
    pub content: Content,
}

#[derive(Clone, Debug)]
pub enum Tile {
    Pane(Pane),
    Split {
        id: u32,
        axis: Axis,
        sizes: Vec<f32>,
        children: Vec<Tile>,
    },
}

pub struct Tiling {
    pub root: Tile,
    next_id: u32,
    /// The pane commands act on: the last one the user touched.
    focused: u32,
    /// The pane whose menu is open.
    menu: Option<u32>,
    /// The pane whose header is under the pointer (its buttons show).
    hovered: Option<u32>,
    /// The side panel (`aside` region) last docked as a pane. Plugins such as
    /// the terminal show themselves by putting their panel in that region.
    aside: Option<String>,
}

impl Default for Tiling {
    fn default() -> Self {
        // Sidebar · conversation, like the classic layout.
        Tiling {
            root: Tile::Split {
                id: 1,
                axis: Axis::Horizontal,
                sizes: vec![0.2, 0.8],
                children: vec![
                    Tile::Pane(Pane { id: 2, content: Content::Panel(SIDEBAR.into()) }),
                    Tile::Pane(Pane { id: 3, content: Content::Conversation(None) }),
                ],
            },
            next_id: 4,
            focused: 3,
            menu: None,
            hovered: None,
            aside: None,
        }
    }
}

// ---- Tree operations ---------------------------------------------------------------

impl Tile {
    fn pane(&self, id: u32) -> Option<&Pane> {
        match self {
            Tile::Pane(p) => (p.id == id).then_some(p),
            Tile::Split { children, .. } => children.iter().find_map(|c| c.pane(id)),
        }
    }

    fn pane_mut(&mut self, id: u32) -> Option<&mut Pane> {
        match self {
            Tile::Pane(p) => (p.id == id).then_some(p),
            Tile::Split { children, .. } => children.iter_mut().find_map(|c| c.pane_mut(id)),
        }
    }

    fn pane_ids(&self, out: &mut Vec<u32>) {
        match self {
            Tile::Pane(p) => out.push(p.id),
            Tile::Split { children, .. } => children.iter().for_each(|c| c.pane_ids(out)),
        }
    }

    fn max_id(&self) -> u32 {
        match self {
            Tile::Pane(p) => p.id,
            Tile::Split { id, children, .. } => {
                children.iter().map(Tile::max_id).fold(*id, u32::max)
            }
        }
    }

    fn set_sizes(&mut self, split: u32, new: &[f32]) -> bool {
        match self {
            Tile::Pane(_) => false,
            Tile::Split { id, sizes, children, .. } => {
                if *id == split {
                    if new.len() == children.len() {
                        *sizes = normalized(new);
                    }
                    return true;
                }
                children.iter_mut().any(|c| c.set_sizes(split, new))
            }
        }
    }

    /// Remove a pane (never the last one), letting its neighbours take the room.
    fn take(&mut self, pane: u32) -> Option<Pane> {
        let Tile::Split { sizes, children, .. } = self else {
            return None;
        };
        let taken = match children.iter().position(|c| matches!(c, Tile::Pane(p) if p.id == pane)) {
            Some(ix) => {
                sizes.remove(ix);
                *sizes = normalized(sizes);
                match children.remove(ix) {
                    Tile::Pane(p) => Some(p),
                    Tile::Split { .. } => unreachable!(),
                }
            }
            None => children.iter_mut().find_map(|c| c.take(pane)),
        };
        if taken.is_some() {
            self.simplify();
        }
        taken
    }

    /// Collapse single-child splits and merge splits along the same axis.
    fn simplify(&mut self) {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return;
        };
        children.iter_mut().for_each(Tile::simplify);
        let mut flat_sizes = Vec::new();
        let mut flat = Vec::new();
        for (child, share) in std::mem::take(children).into_iter().zip(sizes.iter()) {
            match child {
                Tile::Split { axis: a, sizes: inner, children: grand, .. } if a == *axis => {
                    flat_sizes.extend(inner.iter().map(|s| s * share));
                    flat.extend(grand);
                }
                other => {
                    flat_sizes.push(*share);
                    flat.push(other);
                }
            }
        }
        *sizes = normalized(&flat_sizes);
        *children = flat;
        if children.len() == 1 {
            *self = children.pop().unwrap();
        }
    }

    /// Put `pane` beside `target`, along `axis`, before or after it.
    fn insert(&mut self, target: u32, pane: Pane, axis: Axis, before: bool, next_id: &mut u32) -> bool {
        match self {
            Tile::Pane(p) if p.id == target => {
                let old = std::mem::replace(self, Tile::Pane(Pane { id: 0, content: Content::Conversation(None) }));
                *self = beside(old, pane, axis, before, next_id);
                true
            }
            Tile::Pane(_) => false,
            Tile::Split { axis: a, sizes, children, .. } => {
                let Some(ix) = children.iter().position(|c| matches!(c, Tile::Pane(p) if p.id == target)) else {
                    return children.iter_mut().any(|c| c.insert(target, pane.clone(), axis, before, next_id));
                };
                if *a == axis {
                    // Same direction: become a sibling, halving the target.
                    let half = sizes[ix] / 2.;
                    sizes[ix] = half;
                    let at = if before { ix } else { ix + 1 };
                    sizes.insert(at, half);
                    children.insert(at, Tile::Pane(pane));
                } else {
                    let old = children.remove(ix);
                    children.insert(ix, beside(old, pane, axis, before, next_id));
                }
                true
            }
        }
    }
}

fn beside(old: Tile, pane: Pane, axis: Axis, before: bool, next_id: &mut u32) -> Tile {
    let id = *next_id;
    *next_id += 1;
    let new = Tile::Pane(pane);
    Tile::Split {
        id,
        axis,
        sizes: vec![0.5, 0.5],
        children: if before { vec![new, old] } else { vec![old, new] },
    }
}

fn normalized(sizes: &[f32]) -> Vec<f32> {
    let clean: Vec<f32> = sizes.iter().map(|s| if s.is_finite() && *s > 0. { *s } else { 0.01 }).collect();
    let total: f32 = clean.iter().sum();
    if total <= 0. {
        return clean;
    }
    clean.iter().map(|s| s / total).collect()
}

// ---- Commands -------------------------------------------------------------------------

impl Tiling {
    fn pane_count(&self) -> usize {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids.len()
    }

    /// The focused pane, or the first one if it's gone.
    fn focused(&self) -> u32 {
        if self.root.pane(self.focused).is_some() {
            return self.focused;
        }
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids[0]
    }

    pub fn split_focused(&mut self, axis: Axis) {
        self.split(self.focused(), axis);
    }

    pub fn close_focused(&mut self) {
        self.close(self.focused());
    }

    pub fn reset(&mut self) {
        *self = Tiling::default();
    }

    fn split(&mut self, target: u32, axis: Axis) {
        // A new pane shows the most recent thread not already on screen.
        let shown: Vec<Option<String>> = {
            let mut ids = Vec::new();
            self.root.pane_ids(&mut ids);
            ids.iter()
                .filter_map(|id| match &self.root.pane(*id)?.content {
                    Content::Conversation(t) => Some(t.clone().or_else(host::active_thread)),
                    Content::Panel(_) => None,
                })
                .collect()
        };
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let thread = threads.into_iter().map(|t| t.id).find(|id| !shown.contains(&Some(id.clone())));
        let pane = Pane { id: self.next_id, content: Content::Conversation(thread) };
        self.next_id += 1;
        let new_id = pane.id;
        if self.root.insert(target, pane, axis, false, &mut self.next_id) {
            self.focused = new_id;
        }
    }

    fn close(&mut self, pane: u32) {
        let mut order = Vec::new();
        self.root.pane_ids(&mut order);
        if self.root.take(pane).is_some() && self.focused == pane {
            // Focus the pane before it in reading order (or after, if it was first).
            let ix = order.iter().position(|&id| id == pane).unwrap_or(0);
            self.focused = if ix > 0 { order[ix - 1] } else { order.get(1).copied().unwrap_or(0) };
        }
    }

    fn drop_pane(&mut self, source: u32, target: u32, edge: DropEdge) {
        if source == target || self.root.pane(source).is_none() || self.root.pane(target).is_none() {
            return;
        }
        let (axis, before) = match edge {
            DropEdge::Center => {
                // Swap what the two panes show.
                let a = self.root.pane(source).unwrap().content.clone();
                let b = std::mem::replace(&mut self.root.pane_mut(target).unwrap().content, a);
                self.root.pane_mut(source).unwrap().content = b;
                self.focused = target;
                return;
            }
            DropEdge::Left => (Axis::Horizontal, true),
            DropEdge::Right => (Axis::Horizontal, false),
            DropEdge::Top => (Axis::Vertical, true),
            DropEdge::Bottom => (Axis::Vertical, false),
        };
        if let Some(pane) = self.root.take(source) {
            self.root.insert(target, pane, axis, before, &mut self.next_id);
            self.focused = source;
        }
    }

    /// Handle a tiling event. Returns whether the tree changed (and so needs saving).
    pub fn handle(&mut self, event: &UiEvent) -> bool {
        let changed = self.handle_inner(event);
        // Closing or replacing the docked side panel hands the region back, so
        // the plugin that asked for it (e.g. "Toggle terminal") can show it again.
        if self.aside.as_ref().is_some_and(|p| !self.shows(p)) {
            self.aside = None;
            host::set_region_panel(ASIDE, None);
        }
        changed
    }

    /// Follow the `aside` region: dock a newly requested panel as a pane on
    /// the right; take it away again when the region is cleared. Returns
    /// whether the tree changed.
    pub fn sync_aside(&mut self) -> bool {
        self.apply_aside(host::region_panel(ASIDE))
    }

    fn apply_aside(&mut self, wanted: Option<String>) -> bool {
        if wanted == self.aside {
            return false;
        }
        if let Some(old) = self.aside.take() {
            let mut ids = Vec::new();
            self.root.pane_ids(&mut ids);
            for id in ids {
                if self.root.pane(id).is_some_and(|p| p.content == Content::Panel(old.clone())) {
                    self.root.take(id);
                }
            }
        }
        if let Some(panel) = &wanted
            && !self.shows(panel)
        {
            let pane = Pane { id: self.next_id, content: Content::Panel(panel.clone()) };
            self.next_id += 1;
            self.focused = pane.id;
            self.dock_right(pane);
        }
        self.aside = wanted;
        true
    }

    fn shows(&self, panel: &str) -> bool {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids.iter()
            .any(|id| self.root.pane(*id).is_some_and(|p| p.content == Content::Panel(panel.to_owned())))
    }

    /// Add a pane along the window's right edge, a bit under a third wide.
    fn dock_right(&mut self, pane: Pane) {
        const SHARE: f32 = 0.3;
        match &mut self.root {
            Tile::Split { axis: Axis::Horizontal, sizes, children, .. } => {
                for s in sizes.iter_mut() {
                    *s *= 1. - SHARE;
                }
                sizes.push(SHARE);
                children.push(Tile::Pane(pane));
            }
            root => {
                let old = std::mem::replace(root, Tile::Pane(Pane { id: 0, content: Content::Conversation(None) }));
                let id = self.next_id;
                self.next_id += 1;
                self.root = Tile::Split {
                    id,
                    axis: Axis::Horizontal,
                    sizes: vec![1. - SHARE, SHARE],
                    children: vec![old, Tile::Pane(pane)],
                };
            }
        }
    }

    fn handle_inner(&mut self, event: &UiEvent) -> bool {
        match event {
            UiEvent::SplitResized((id, sizes)) => {
                let id = id.strip_prefix("tile-").and_then(|s| s.parse().ok());
                id.is_some_and(|id| self.root.set_sizes(id, sizes))
            }
            UiEvent::Dropped(drop) => {
                let pane = |s: &str, prefix: &str| s.strip_prefix(prefix).and_then(|s| s.parse::<u32>().ok());
                match (pane(&drop.payload, "pane:"), pane(&drop.action, "tile-drop:")) {
                    (Some(source), Some(target)) => {
                        self.drop_pane(source, target, drop.edge);
                        true
                    }
                    _ => false,
                }
            }
            UiEvent::Action(action) => self.action(action),
            _ => false,
        }
    }

    fn action(&mut self, action: &str) -> bool {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        let (pane, rest) = arg.split_once(':').unwrap_or((arg, ""));
        let pane: Option<u32> = pane.parse().ok();
        match (name, pane) {
            ("tile-hover", Some(id)) => {
                if rest == "in" {
                    self.hovered = Some(id);
                } else if self.hovered == Some(id) {
                    self.hovered = None;
                }
                false
            }
            ("tile-close-menu", _) => {
                self.menu = None;
                false
            }
            ("tile-menu", Some(id)) => {
                self.menu = if self.menu == Some(id) { None } else { Some(id) };
                self.focused = id;
                false
            }
            ("tile-split-right", Some(id)) => {
                self.menu = None;
                self.split(id, Axis::Horizontal);
                true
            }
            ("tile-split-down", Some(id)) => {
                self.menu = None;
                self.split(id, Axis::Vertical);
                true
            }
            ("tile-close", Some(id)) => {
                self.menu = None;
                self.close(id);
                true
            }
            ("tile-show", Some(id)) => {
                self.menu = None;
                self.focused = id;
                let content = match rest.split_at_checked(1) {
                    Some(("a", _)) => Content::Conversation(None),
                    Some(("t", thread)) => Content::Conversation(Some(thread.to_owned())),
                    Some(("p", panel)) => Content::Panel(panel.to_owned()),
                    _ => return false,
                };
                match self.root.pane_mut(id) {
                    Some(pane) => {
                        pane.content = content;
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }
}

// ---- Rendering ---------------------------------------------------------------------------

struct Ctx {
    threads: Vec<ThreadSummary>,
    panels: Vec<SurfaceRef>,
    panes: usize,
    focused: u32,
}

impl Tiling {
    pub fn render(&self) -> El {
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let panels = host::surfaces()
            .into_iter()
            .filter(|s| !s.is_layout && ![HEADER, TRANSCRIPT, COMPOSER].contains(&s.id.as_str()))
            .collect();
        let cx = Ctx { threads, panels, panes: self.pane_count(), focused: self.focused() };
        div().size_full().child(self.tile(&self.root, true, true, &cx))
    }

    /// `top`/`left`: the tile touches the window's top edge / left edge.
    fn tile(&self, tile: &Tile, top: bool, left: bool, cx: &Ctx) -> El {
        match tile {
            Tile::Pane(pane) => self.pane(pane, top, left, cx),
            Tile::Split { id, axis, sizes, children } => split(format!("tile-{id}"), *axis, sizes.clone())
                .min_size(MIN_PANE)
                .children(children.iter().enumerate().map(|(ix, child)| {
                    let (top, left) = match axis {
                        Axis::Horizontal => (top, left && ix == 0),
                        Axis::Vertical => (top && ix == 0, left),
                    };
                    self.tile(child, top, left, cx)
                })),
        }
    }

    fn pane(&self, pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let thread = match &pane.content {
            Content::Conversation(Some(t)) => props(&[("thread", t)]),
            _ => "{}".to_owned(),
        };
        let body = match &pane.content {
            Content::Conversation(_) => div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .child(div().flex_1().min_h_0().child(slot(
                    &format!("tile-{id}/transcript"),
                    Some(TRANSCRIPT),
                    thread.clone(),
                )))
                .child(div().flex_none().child(slot(&format!("tile-{id}/composer"), Some(COMPOSER), thread.clone()))),
            Content::Panel(panel) => div()
                .flex_1()
                .min_h_0()
                .child(slot(&format!("tile-{id}"), Some(panel), "{}")),
        };
        let sidebarish = matches!(&pane.content, Content::Panel(p) if p == SIDEBAR);
        div()
            .size_full()
            .flex_col()
            .when(sidebarish, |d| d.bg("sidebar-bg"))
            .drop_target(action("tile-drop", id))
            .child(self.header(pane, &thread, top, left, cx))
            .child(body)
    }

    fn header(&self, pane: &Pane, thread_props: &str, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let focused = cx.panes > 1 && cx.focused == id;
        // Buttons only while hovered (or the menu is open), so narrow panes keep their title.
        let tools = self.hovered == Some(id) || self.menu == Some(id);
        let title = match &pane.content {
            Content::Conversation(_) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(slot(&format!("tile-{id}/header"), Some(HEADER), thread_props.to_owned())),
            Content::Panel(panel) => div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .medium()
                .text_color("text-muted")
                .truncate()
                .child(panel_title(panel, cx)),
        };
        div()
            .h(if top { TITLEBAR_H } else { PANE_HEADER_H })
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .pl(if top && left { TRAFFIC_LIGHTS_W } else { 6. })
            .pr(8.)
            .border_b(1.)
            .border_color("border")
            .when(top, |d| d.window_drag())
            .on_hover(action("tile-hover", id))
            .child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .w(16.)
                    .h(24.)
                    .rounded(4.)
                    .cursor(CursorStyle::Pointer)
                    .text_color(if focused { "accent" } else { "text-faint" })
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip("Drag to move this pane")
                    .draggable(action("pane", id))
                    .child(icon("grip").size(14.)),
            )
            .child(title)
            .when(tools, |d| d.child(self.tools(pane, cx)))
    }

    fn tools(&self, pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .child(
                icon_button("columns")
                    .flex_none()
                    .tooltip("Split right (⌘D)")
                    .on_click(action("tile-split-right", id)),
            )
            .child(
                icon_button("rows")
                    .flex_none()
                    .tooltip("Split down (⇧⌘D)")
                    .on_click(action("tile-split-down", id)),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        icon_button("chevron-down")
                            .tooltip("Change pane")
                            .on_click(action("tile-menu", id)),
                    )
                    .when(self.menu == Some(id), |d| d.child(self.menu(pane, cx))),
            )
            .when(cx.panes > 1, |d| {
                d.child(
                    icon_button("x")
                        .flex_none()
                        .tooltip("Close pane")
                        .on_click(action("tile-close", id)),
                )
            })
    }

    fn menu(&self, pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        let item = |label: String, selected: bool, act: String| {
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(5.)
                .rounded(6.)
                .text_sm()
                .hover(|s| s.bg("surface-hover"))
                .on_click(act)
                .child(div().w(14.).flex_none().when(selected, |d| d.child(icon("check").size(12.).text_color("accent"))))
                .child(div().flex_1().min_w_0().truncate().child(label))
        };
        let heading = |label: &str| {
            div()
                .px(10.)
                .pt(8.)
                .pb(2.)
                .text_xs()
                .medium()
                .text_color("text-faint")
                .child(label.to_owned())
        };
        let show = |code: String| format!("tile-show:{id}:{code}");
        let mut menu = overlay(OverlayAnchor::BelowRight)
            .on_click_outside("tile-close-menu")
            .id(format!("tile-menu-{id}"))
            .mt(4.)
            .w(300.)
            .max_h(440.)
            .scroll_y()
            .p(4.)
            .rounded(10.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .flex_col()
            .child(item("Split right".into(), false, action("tile-split-right", id)))
            .child(item("Split down".into(), false, action("tile-split-down", id)))
            .child(heading("Conversation"))
            .child(item(
                "Active thread".into(),
                pane.content == Content::Conversation(None),
                show("a".into()),
            ));
        for t in cx.threads.iter().take(15) {
            menu = menu.child(item(
                t.title.clone().unwrap_or_else(|| "New thread".into()),
                pane.content == Content::Conversation(Some(t.id.clone())),
                show(format!("t{}", t.id)),
            ));
        }
        menu = menu.child(heading("Panels"));
        for p in &cx.panels {
            menu = menu.child(item(
                p.title.clone(),
                pane.content == Content::Panel(p.id.clone()),
                show(format!("p{}", p.id)),
            ));
        }
        if cx.panes > 1 {
            menu = menu
                .child(div().h(1.).my(4.).bg("border"))
                .child(item("Close pane".into(), false, action("tile-close", id)));
        }
        menu
    }
}

fn panel_title(panel: &str, cx: &Ctx) -> String {
    cx.panels
        .iter()
        .find(|p| p.id == panel)
        .map(|p| p.title.clone())
        .unwrap_or_else(|| panel.to_owned())
}

// ---- Saving --------------------------------------------------------------------------------

impl Persist for Tile {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        match self {
            Tile::Pane(p) => {
                map.insert("pane".into(), p.id.to_json());
                match &p.content {
                    Content::Conversation(thread) => {
                        map.insert("conversation".into(), thread.to_json());
                    }
                    Content::Panel(panel) => {
                        map.insert("panel".into(), panel.to_json());
                    }
                }
            }
            Tile::Split { id, axis, sizes, children } => {
                map.insert("split".into(), id.to_json());
                let axis = if *axis == Axis::Horizontal { "horizontal" } else { "vertical" };
                map.insert("axis".into(), Value::String(axis.into()));
                map.insert("sizes".into(), sizes.to_json());
                map.insert("children".into(), children.to_json());
            }
        }
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        if let Some(id) = value.get("pane").and_then(u32::from_json) {
            let content = match (value.get("panel").and_then(String::from_json), value.get("conversation")) {
                (Some(panel), _) => Content::Panel(panel),
                (None, Some(thread)) => Content::Conversation(Option::<String>::from_json(thread)?),
                (None, None) => return None,
            };
            return Some(Tile::Pane(Pane { id, content }));
        }
        let id = value.get("split").and_then(u32::from_json)?;
        let axis = match value.get("axis")?.as_str()? {
            "horizontal" => Axis::Horizontal,
            "vertical" => Axis::Vertical,
            _ => return None,
        };
        let children = value
            .get("children")?
            .as_array()?
            .iter()
            .map(Tile::from_json)
            .collect::<Option<Vec<_>>>()?;
        if children.is_empty() {
            return None;
        }
        let sizes = value.get("sizes").and_then(Vec::<f32>::from_json).unwrap_or_default();
        let sizes = if sizes.len() == children.len() { normalized(&sizes) } else { vec![1. / children.len() as f32; children.len()] };
        let mut tile = Tile::Split { id, axis, sizes, children };
        tile.simplify();
        Some(tile)
    }
}

impl Persist for Tiling {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        map.insert("root".into(), self.root.to_json());
        map.insert("focused".into(), self.focused.to_json());
        map.insert("aside".into(), self.aside.to_json());
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let root = Tile::from_json(value.get("root")?)?;
        // Ids must be unique; a hand-edited or corrupt tree falls back to the default.
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() != count {
            return None;
        }
        Some(Tiling {
            next_id: root.max_id() + 1,
            focused: value.get("focused").and_then(u32::from_json).unwrap_or(0),
            root,
            menu: None,
            hovered: None,
            aside: value.get("aside").and_then(String::from_json),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(t: &Tiling) -> Vec<u32> {
        let mut out = Vec::new();
        t.root.pane_ids(&mut out);
        out
    }

    fn conv(id: u32) -> Pane {
        Pane { id, content: Content::Conversation(None) }
    }

    #[test]
    fn split_same_axis_adds_a_sibling() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        assert!(t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next));
        let Tile::Split { sizes, children, .. } = &t.root else { panic!() };
        assert_eq!(children.len(), 3);
        assert!((sizes[1] - 0.4).abs() < 1e-5 && (sizes[2] - 0.4).abs() < 1e-5);
        assert_eq!(ids(&t), vec![2, 3, 10]);
    }

    #[test]
    fn split_other_axis_nests() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        assert!(t.root.insert(3, conv(10), Axis::Vertical, true, &mut next));
        let Tile::Split { children, .. } = &t.root else { panic!() };
        assert!(matches!(&children[1], Tile::Split { axis: Axis::Vertical, children, .. } if children.len() == 2));
        assert_eq!(ids(&t), vec![2, 10, 3]);
    }

    #[test]
    fn take_collapses_and_flattens() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        // Removing 10 leaves a one-child vertical split, which collapses back
        // into the horizontal root.
        assert!(t.root.take(10).is_some());
        let Tile::Split { children, sizes, .. } = &t.root else { panic!() };
        assert_eq!(children.len(), 2);
        assert!(children.iter().all(|c| matches!(c, Tile::Pane(_))));
        assert!((sizes.iter().sum::<f32>() - 1.).abs() < 1e-5);
        // The last pane can't be removed.
        assert!(t.root.take(2).is_some());
        assert!(matches!(t.root, Tile::Pane(Pane { id: 3, .. })));
        assert!(t.root.take(3).is_none());
    }

    #[test]
    fn drop_moves_and_swaps() {
        let mut t = Tiling::default();
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut t.next_id.clone());
        // Move the sidebar (2) below pane 10.
        t.drop_pane(2, 10, DropEdge::Bottom);
        assert_eq!(ids(&t), vec![3, 10, 2]);
        // Swap 3 and 2's contents.
        t.drop_pane(3, 2, DropEdge::Center);
        assert_eq!(t.root.pane(3).unwrap().content, Content::Panel(SIDEBAR.into()));
    }

    #[test]
    fn aside_docks_and_undocks() {
        let mut t = Tiling::default();
        assert!(t.apply_aside(Some("hal.terminal/terminal".into())));
        assert_eq!(t.pane_count(), 3);
        assert!(t.shows("hal.terminal/terminal"));
        let Tile::Split { sizes, children, .. } = &t.root else { panic!() };
        assert_eq!(children.len(), 3);
        assert!((sizes[2] - 0.3).abs() < 1e-5 && (sizes.iter().sum::<f32>() - 1.).abs() < 1e-5);
        // Same request again: nothing to do.
        assert!(!t.apply_aside(Some("hal.terminal/terminal".into())));
        // Region cleared: the pane goes.
        assert!(t.apply_aside(None));
        assert_eq!(t.pane_count(), 2);
        assert!(!t.shows("hal.terminal/terminal"));
    }

    #[test]
    fn round_trips_through_json() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        t.root.pane_mut(10).unwrap().content = Content::Conversation(Some("abc".into()));
        let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
        assert_eq!(ids(&back), ids(&t));
        assert_eq!(back.root.pane(10).unwrap().content, Content::Conversation(Some("abc".into())));
        assert!(back.next_id > 10);
    }
}
