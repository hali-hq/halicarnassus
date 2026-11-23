//! The tiling layout: panes split as deep as you like, in any direction.
//!
//! Each pane shows a reference: `thread:<id>` (a conversation), `panel:<id>`
//! (any plugin's panel), or anything else a plugin can show (`file:`,
//! `terminal:`…). Drag a pane's grip onto another pane's edge to move it
//! there, or onto its center to swap the two; drag a divider to resize; use the
//! pane's buttons and menu to split, close or change what it shows.
//! ⌘P adds a ghost pane that the arrow keys move about, like a tiling window
//! manager (see `move_ghost`); Enter puts it there and opens its picker.
//! ⇧⌘P (Pane: Move) lifts the focused pane into the same ghost to move it.
//! While choosing, the panes are drawn as Enter would leave them (see
//! `chosen`), but the real tree doesn't change until Enter.
//!
//! `open` requests land here: a pane that already shows the reference is
//! focused; otherwise it replaces what the last used pane shows (never a
//! fixed panel such as the sidebar), else it gets a new pane.
//!
//! Each pane remembers what it showed before, like a browser tab: ⌘[ and ⌘]
//! go back and forward through it.

use std::cell::OnceCell;

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::{TITLEBAR_H, TRAFFIC_LIGHTS_W};

const SIDEBAR: &str = "panel:hal.sidebar/threads";
/// The terminal plugin's tabbed panel, and the file tree, for the presets.
const TERMINAL: &str = "panel:hal.terminal/terminal";
const FILES: &str = "panel:hal.files/files";
const HEADER: &str = "hal.conversation/header";
/// Panels that only make sense as part of a conversation pane.
const CONVERSATION_PARTS: [&str; 4] =
    ["hal.conversation/header", "hal.conversation/transcript", "hal.conversation/thread", "hal.composer/composer"];
/// Below this width (px) a pane's header drops its split buttons (⌘D and ⇧⌘D
/// still split it).
const CRAMPED_BELOW: f32 = 240.;
/// Below this width (px) a pane's header keeps only its ✕.
const SLIVER_BELOW: f32 = 80.;
/// Header height of panes below the top row (the top row doubles as the title bar).
const PANE_HEADER_H: f32 = 34.;
/// A pane's tab strip, below the top row.
const TAB_STRIP_H: f32 = 32.;
const MAX_TAB_W: f32 = 180.;
const MIN_PANE: f32 = 160.;
/// The sidebar's share of the window when it comes back and we don't know better.
const SIDEBAR_SHARE: f32 = 0.2;
/// How far back a pane remembers what it showed.
const MAX_HISTORY: usize = 30;

/// A pane's tab that isn't the one shown: what it shows and its history.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tab {
    show: String,
    back: Vec<String>,
    forward: Vec<String>,
}

/// A pane: one or more tabs, one of them shown. The shown tab lives in
/// `show`, `back` and `forward`, so everything that asks what a pane shows
/// reads those; the others wait in `tabs`.
#[derive(Clone, Debug)]
pub struct Pane {
    pub id: u32,
    /// What it shows: a reference (`thread:<id>`, `panel:<plugin>/<panel>`, …).
    /// `thread:` with no id stands for the active thread until it's pinned.
    pub show: String,
    /// What it showed before, oldest first (⌘[).
    back: Vec<String>,
    /// What ⌘[ went back from, nearest last (⌘]).
    forward: Vec<String>,
    /// Its other tabs, in strip order (the shown one left out).
    tabs: Vec<Tab>,
    /// Where the shown tab sits in the strip.
    at: usize,
}

impl Pane {
    fn new(id: u32, show: impl Into<String>) -> Self {
        Pane { id, show: show.into(), back: Vec::new(), forward: Vec::new(), tabs: Vec::new(), at: 0 }
    }

    // ---- Tabs -----------------------------------------------------------------------

    pub fn tab_count(&self) -> usize {
        self.tabs.len() + 1
    }

    /// The shown tab's place in the strip.
    pub fn current_tab(&self) -> usize {
        self.at
    }

    /// What each tab shows, in strip order.
    pub fn tab_shows(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.tabs.iter().map(|t| t.show.as_str()).collect();
        out.insert(self.at, &self.show);
        out
    }

    /// The tab showing `reference`, if one does.
    fn tab_showing(&self, reference: &str) -> Option<usize> {
        self.tab_shows().iter().position(|s| *s == reference)
    }

    fn take_shown(&mut self) -> Tab {
        Tab {
            show: std::mem::take(&mut self.show),
            back: std::mem::take(&mut self.back),
            forward: std::mem::take(&mut self.forward),
        }
    }

    fn put_shown(&mut self, tab: Tab) {
        self.show = tab.show;
        self.back = tab.back;
        self.forward = tab.forward;
    }

    /// Show tab `ix`. Returns whether it changed.
    fn switch_tab(&mut self, ix: usize) -> bool {
        if ix == self.at || ix >= self.tab_count() {
            return false;
        }
        let shown = self.take_shown();
        self.tabs.insert(self.at, shown);
        let next = self.tabs.remove(ix);
        self.put_shown(next);
        self.at = ix;
        true
    }

    /// A new tab showing `reference`, right after the shown one, and show it.
    fn add_tab(&mut self, reference: &str) {
        let shown = self.take_shown();
        self.tabs.insert(self.at, shown);
        self.put_shown(Tab { show: reference.to_owned(), ..Tab::default() });
        self.at += 1;
    }

    /// Close tab `ix`, unless it's the last one. Closing the shown tab shows
    /// the one after it, else the one before. Returns whether it closed.
    fn close_tab(&mut self, ix: usize) -> bool {
        if self.tabs.is_empty() || ix >= self.tab_count() {
            return false;
        }
        if ix == self.at {
            let next = if ix < self.tabs.len() { ix } else { ix - 1 };
            let tab = self.tabs.remove(next);
            self.put_shown(tab);
            self.at = next;
        } else {
            self.tabs.remove(if ix < self.at { ix } else { ix - 1 });
            if ix < self.at {
                self.at -= 1;
            }
        }
        true
    }

    /// Move tab `from` to place `to` in the strip (drag and drop).
    fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let count = self.tab_count();
        if from >= count || to >= count || from == to {
            return false;
        }
        let shown = self.take_shown();
        let mut all = std::mem::take(&mut self.tabs);
        all.insert(self.at, shown);
        let tab = all.remove(from);
        all.insert(to, tab);
        let at = if self.at == from {
            to
        } else if from < self.at && to >= self.at {
            self.at - 1
        } else if from > self.at && to <= self.at {
            self.at + 1
        } else {
            self.at
        };
        let shown = all.remove(at);
        self.put_shown(shown);
        self.tabs = all;
        self.at = at;
        true
    }

    /// Drop the tabs that aren't shown and whose reference `keep` turns down.
    /// Returns whether any went.
    fn retain_hidden_tabs(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let before = self.tabs.len();
        let at = self.at;
        let mut ix = 0;
        let mut removed_before_at = 0;
        self.tabs.retain(|t| {
            let kept = keep(&t.show);
            if !kept && ix < at {
                removed_before_at += 1;
            }
            ix += 1;
            kept
        });
        self.at -= removed_before_at;
        self.tabs.len() != before
    }

    /// Show `reference` instead of what it shows, which ⌘[ can go back to.
    fn navigate(&mut self, reference: &str) {
        if self.show == reference {
            return;
        }
        let old = std::mem::replace(&mut self.show, reference.to_owned());
        // An empty pane, one standing for the active thread, or a launcher
        // (`<kind>:new`, which swaps itself for the new thing) isn't a place.
        if !old.is_empty() && old != "thread:" && !is_launcher(&old) {
            self.back.retain(|r| *r != old);
            self.back.push(old);
            if self.back.len() > MAX_HISTORY {
                self.back.remove(0);
            }
        }
        self.forward.clear();
    }

    /// Step back (or forward) to the nearest place `alive` accepts, dropping
    /// the ones it doesn't. Returns whether it moved.
    fn step(&mut self, forward: bool, alive: impl Fn(&str) -> bool) -> bool {
        let (from, to) = if forward { (&mut self.forward, &mut self.back) } else { (&mut self.back, &mut self.forward) };
        while let Some(next) = from.pop() {
            if next == self.show || !alive(&next) {
                continue;
            }
            to.push(std::mem::replace(&mut self.show, next));
            return true;
        }
        false
    }

    fn can_step(&self, forward: bool) -> bool {
        !if forward { &self.forward } else { &self.back }.is_empty()
    }

    /// A fixed panel (the sidebar, the file tree…): `open` never replaces it.
    fn is_fixed(&self) -> bool {
        self.show.starts_with("panel:")
    }
}

/// How [`Tiling::put`] shows something in the pane it targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Reveal a tab that shows it already, else show it in the pane.
    Auto,
    /// Show it in the pane even if a tab there shows it.
    Replace,
    /// In a new pane beside it.
    Beside,
    /// In a new tab of the pane.
    Tab,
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
    /// Where this tree's ids start: each workspace's tree has its own range
    /// (see `crate::workspaces`), so pane ids, and the slots, inputs and
    /// timers named after them, are unique across workspaces.
    base: u32,
    /// The workspace's project, if it's tagged with one: new threads its
    /// panes start go there. Set by the workspace; not saved here.
    pub project: Option<String>,
    /// The pane commands act on: the last one the user touched.
    focused: u32,
    /// Panes by when they were last focused, most recent first.
    recent: Vec<u32>,
    /// The pane whose menu is open.
    menu: Option<u32>,
    /// The pane whose close is waiting for a confirmation (something runs in it).
    confirm_close: Option<u32>,
    /// The pane whose picker is being typed in, and what's typed there.
    query: Option<(u32, String)>,
    /// The highlighted entry in that picker.
    picked: usize,
    /// A pane ⌘⇧N made, waiting for its new thread: the next thread to
    /// become active goes there.
    awaiting_thread: Option<u32>,
    /// A pane a preset put the terminal panel in, waiting for the terminal
    /// it asked for: the next `terminal:` opened goes there instead.
    awaiting_terminal: Option<u32>,
    /// Where ⌘P's ghost would go while the arrow keys move it about. The
    /// panes are drawn as Enter would leave them (see [`Tiling::chosen`]),
    /// but `root` doesn't change until Enter.
    ghost: Option<Spot>,
    /// What Enter shows in the ghost's pane: a reference (⌘K's ⌘Enter), or
    /// "" for an empty pane with its picker open (⌘P).
    ghost_shows: String,
    /// The pane Pane: Move lifted into the ghost: Enter moves it where the
    /// ghost is instead of adding a pane. Only means something with a ghost.
    moving: Option<u32>,
    /// The ghost's last step: the way it went, where from and where to.
    /// The opposite arrow, from there, goes straight back.
    stepped: Option<(Dir, Spot, Spot)>,
    /// The sidebar's width share when ⌘B hid it, to put it back the same.
    sidebar_share: Option<f32>,
    /// The last pane added, with the tree's shape just before and just after:
    /// closing it while the tree still looks like `after` (nothing resized,
    /// moved or added since) puts every split's sizes back as in `before`.
    added: Option<Added>,
    /// The boundary a resize key just moved, lit for a moment.
    flash: Option<Flash>,
    /// What the other workspaces' panes show: open already, so a picker
    /// leaves it out of Active and Recent, and picking it goes there. Set by
    /// the workspaces before each render and event; not saved.
    pub elsewhere: Vec<String>,
    /// Picked in a picker, but another workspace shows it: the workspaces
    /// go there ([`Tiling::take_jump`]).
    jump: Option<String>,
}

struct Added {
    pane: u32,
    before: Vec<Node>,
    after: Vec<Node>,
}

/// One tile of a tree's shape, in reading order: a pane, or a split and its
/// sizes. What it shows doesn't count.
#[derive(Clone, Debug, PartialEq)]
enum Node {
    Pane(u32),
    Split(u32, Vec<f32>),
}

/// A tree with only which panes sit where: each split's direction and its
/// children in order, without sizes or ids.
#[derive(Debug, PartialEq)]
enum Arrangement {
    Pane(u32),
    Split(Axis, Vec<Arrangement>),
}

impl Default for Tiling {
    fn default() -> Self {
        Tiling::with_base(0)
    }
}

impl Tiling {
    /// Sidebar · conversation, with ids from `base` up.
    pub fn with_base(base: u32) -> Self {
        Tiling {
            root: Tile::Split {
                id: base + 1,
                axis: Axis::Horizontal,
                sizes: vec![0.2, 0.8],
                children: vec![Tile::Pane(Pane::new(base + 2, SIDEBAR)), Tile::Pane(Pane::new(base + 3, "thread:"))],
            },
            next_id: base + 4,
            base,
            project: None,
            focused: base + 3,
            recent: vec![base + 3],
            menu: None,
            confirm_close: None,
            query: None,
            picked: 0,
            awaiting_thread: None,
            awaiting_terminal: None,
            ghost: None,
            ghost_shows: String::new(),
            moving: None,
            stepped: None,
            sidebar_share: None,
            added: None,
            flash: None,
            elsewhere: Vec::new(),
            jump: None,
        }
    }

    /// A new workspace's tree, with ids from `base` up: one empty pane
    /// (its picker asks what to show), beside the sidebar at `sidebar`'s
    /// width share if it's shown.
    pub fn for_workspace(base: u32, sidebar: Option<f32>) -> Self {
        let mut t = Tiling::with_base(base);
        let main = Pane::new(base + 1, "");
        t.root = Tile::Pane(main);
        t.next_id = base + 2;
        t.focused = base + 1;
        t.recent = vec![base + 1];
        t.match_sidebar(sidebar);
        t
    }

    /// The tree's id base (see [`Tiling::with_base`]).
    #[cfg(test)]
    pub fn base(&self) -> u32 {
        self.base
    }

    /// Every id in the tree, panes and splits.
    #[cfg(test)]
    pub fn ids(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        self.root.all_ids(&mut ids);
        ids
    }

    /// Move the tree's ids to start from `base` (a tree saved before it
    /// had a range of its own, or one whose range another tree took).
    /// Renumbers only when some id is out of range.
    pub fn rebase(&mut self, base: u32, span: u32) {
        self.base = base;
        let mut ids = Vec::new();
        self.root.all_ids(&mut ids);
        if ids.iter().all(|id| *id > base && *id < base + span) {
            self.next_id = self.next_id.clamp(self.root.max_id() + 1, base + span);
            return;
        }
        let map: Vec<(u32, u32)> = ids.iter().enumerate().map(|(ix, old)| (*old, base + 1 + ix as u32)).collect();
        let new = |old: u32| map.iter().find(|(o, _)| *o == old).map_or(old, |(_, n)| *n);
        self.root.renumber(&new);
        self.focused = new(self.focused);
        for id in &mut self.recent {
            *id = new(*id);
        }
        self.next_id = base + 1 + ids.len() as u32;
        self.added = None;
        self.flash = None;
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

    /// Every id in the tree, panes and splits.
    fn all_ids(&self, out: &mut Vec<u32>) {
        match self {
            Tile::Pane(p) => out.push(p.id),
            Tile::Split { id, children, .. } => {
                out.push(*id);
                children.iter().for_each(|c| c.all_ids(out));
            }
        }
    }

    fn renumber(&mut self, new: &impl Fn(u32) -> u32) {
        match self {
            Tile::Pane(p) => p.id = new(p.id),
            Tile::Split { id, children, .. } => {
                *id = new(*id);
                children.iter_mut().for_each(|c| c.renumber(new));
            }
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

    fn shape(&self, out: &mut Vec<Node>) {
        match self {
            Tile::Pane(p) => out.push(Node::Pane(p.id)),
            Tile::Split { id, sizes, children, .. } => {
                out.push(Node::Split(*id, sizes.clone()));
                children.iter().for_each(|c| c.shape(out));
            }
        }
    }

    /// How the panes are arranged, sizes and split ids aside: see
    /// [`Arrangement`].
    fn arrangement(&self) -> Arrangement {
        match self {
            Tile::Pane(p) => Arrangement::Pane(p.id),
            Tile::Split { axis, children, .. } => {
                Arrangement::Split(*axis, children.iter().map(Tile::arrangement).collect())
            }
        }
    }

    /// The share of this tile's width and height that `pane` takes.
    fn extent(&self, pane: u32) -> Option<(f32, f32)> {
        match self {
            Tile::Pane(p) => (p.id == pane).then_some((1., 1.)),
            Tile::Split { axis, sizes, children, .. } => children.iter().zip(sizes).find_map(|(child, share)| {
                let (w, h) = child.extent(pane)?;
                Some(match axis {
                    Axis::Horizontal => (w * share, h),
                    Axis::Vertical => (w, h * share),
                })
            }),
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


    /// The splits along `axis` that hold `pane`, outermost first: each
    /// split's id, the index of the child holding the pane, how many
    /// children it has, and its length along `axis` as a share of the
    /// window's. `span` is this tile's length.
    fn splits_along(&self, pane: u32, axis: Axis, span: f32, out: &mut Vec<Along>) -> bool {
        match self {
            Tile::Pane(p) => p.id == pane,
            Tile::Split { id, axis: a, sizes, children } => {
                let along = *a == axis;
                children.iter().zip(sizes).enumerate().any(|(ix, (child, share))| {
                    let at = out.len();
                    if along {
                        out.push(Along { split: *id, ix, len: children.len(), span });
                    }
                    let found = child.splits_along(pane, axis, if along { span * share } else { span }, out);
                    if !found {
                        out.truncate(at);
                    }
                    found
                })
            }
        }
    }

    fn sizes_mut(&mut self, split: u32) -> Option<&mut Vec<f32>> {
        match self {
            Tile::Pane(_) => None,
            Tile::Split { id, sizes, .. } if *id == split => Some(sizes),
            Tile::Split { children, .. } => children.iter_mut().find_map(|c| c.sizes_mut(split)),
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

    /// Where each pane sits, as (id, [x0, y0, x1, y1]) in a unit square.
    fn rects(&self) -> Vec<(u32, [f32; 4])> {
        let mut out = Vec::new();
        self.rects_in([0., 0., 1., 1.], &mut out);
        out
    }

    fn rects_in(&self, r: [f32; 4], out: &mut Vec<(u32, [f32; 4])>) {
        match self {
            Tile::Pane(p) => out.push((p.id, r)),
            Tile::Split { axis, sizes, children, .. } => {
                let mut at = 0.;
                for (child, share) in children.iter().zip(sizes) {
                    let part = match axis {
                        Axis::Horizontal => {
                            let w = r[2] - r[0];
                            [r[0] + at * w, r[1], r[0] + (at + share) * w, r[3]]
                        }
                        Axis::Vertical => {
                            let h = r[3] - r[1];
                            [r[0], r[1] + at * h, r[2], r[1] + (at + share) * h]
                        }
                    };
                    child.rects_in(part, out);
                    at += share;
                }
            }
        }
    }

    /// Put `pane` beside `target`, along `axis`, before or after it.
    fn insert(&mut self, target: u32, pane: Pane, axis: Axis, before: bool, next_id: &mut u32) -> bool {
        match self {
            Tile::Pane(p) if p.id == target => {
                let old = std::mem::replace(self, Tile::Pane(Pane::new(0, "")));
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

impl Tile {
    /// How many panes the tile has in a row along `axis`, where it has most:
    /// side by side for `Horizontal`, stacked for `Vertical`.
    fn across(&self, along: Axis) -> usize {
        match self {
            Tile::Pane(_) => 1,
            Tile::Split { axis, children, .. } if *axis == along => children.iter().map(|c| c.across(along)).sum(),
            Tile::Split { children, .. } => children.iter().map(|c| c.across(along)).max().unwrap_or(1),
        }
    }

    /// See [`Tiling::equalize`]: each child of a split gets room in
    /// proportion to how many panes it has in a row along the split, but
    /// the sidebar keeps its share. Returns whether a size changed.
    fn equalize(&mut self) -> bool {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return false;
        };
        let fixed = |c: &Tile| matches!(c, Tile::Pane(p) if p.show == SIDEBAR);
        let kept: f32 = children.iter().zip(sizes.iter()).filter(|(c, _)| fixed(c)).map(|(_, s)| s).sum();
        let weight: usize = children.iter().filter(|c| !fixed(c)).map(|c| c.across(*axis)).sum();
        let mut changed = false;
        if weight > 0 {
            let room = (1. - kept).max(0.);
            for (child, share) in children.iter().zip(sizes.iter_mut()) {
                if !fixed(child) {
                    let new = room * child.across(*axis) as f32 / weight as f32;
                    changed |= (new - *share).abs() > 1e-4;
                    *share = new;
                }
            }
        }
        children.iter_mut().fold(changed, |changed, c| c.equalize() | changed)
    }

    /// See [`Tiling::flip_split`]: turn the split that holds `pane` the
    /// other way. In a split with the sidebar, the panes other than the
    /// sidebar are grouped in a split of the other direction instead, so the
    /// sidebar stays put. Returns whether anything turned.
    fn flip_around(&mut self, pane: u32, next_id: &mut u32) -> bool {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return false;
        };
        if !children.iter().any(|c| matches!(c, Tile::Pane(p) if p.id == pane)) {
            return children.iter_mut().any(|c| c.flip_around(pane, next_id));
        }
        let other = match axis {
            Axis::Horizontal => Axis::Vertical,
            Axis::Vertical => Axis::Horizontal,
        };
        let Some(sidebar) = children.iter().position(|c| matches!(c, Tile::Pane(p) if p.show == SIDEBAR)) else {
            *axis = other;
            return true;
        };
        if children.len() < 3 {
            // The sidebar and the pane: nothing to turn.
            return false;
        }
        let bar = children.remove(sidebar);
        let bar_share = sizes.remove(sidebar);
        let id = *next_id;
        *next_id += 1;
        let group = Tile::Split { id, axis: other, sizes: normalized(sizes), children: std::mem::take(children) };
        let (s, c) = if sidebar == 0 { (vec![bar_share, 1. - bar_share], vec![bar, group]) } else { (vec![1. - bar_share, bar_share], vec![group, bar]) };
        *sizes = s;
        *children = c;
        true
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

/// A split along an axis that holds a pane (see [`Tile::splits_along`]).
struct Along {
    split: u32,
    /// The child holding the pane.
    ix: usize,
    len: usize,
    /// The split's length along the axis, as a share of the window's.
    span: f32,
}

/// The boundary a resize key moved, flashed for a moment: between children
/// `boundary` and `boundary + 1` of split `split`. `generation` matches the
/// timer that ends it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Flash {
    split: u32,
    boundary: usize,
    generation: u32,
}

/// How long the moved boundary stays lit.
const FLASH_MS: u32 = 450;

/// How much of the window a resize key moves a boundary by.
pub const RESIZE_STEP: f32 = 0.04;
/// The smallest share of the window a resize key leaves a tile.
const MIN_SHARE: f32 = 0.06;

/// Where ⌘P's ghost would go: beside a pane, or along one of the window's
/// edges (taking `share` of its width or height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    Beside { target: u32, axis: Axis, before: bool },
    Edge { axis: Axis, before: bool, share: f32 },
}

/// The tree as Enter would leave it, with the ghost where it is: see
/// [`Tiling::chosen`].
struct Chosen {
    tree: Tile,
    next_id: u32,
    /// The new pane, or the one being moved.
    pane: u32,
    /// Whether it differs from `root` (a move beside itself doesn't).
    changed: bool,
}

impl Spot {
    /// Put `pane` there in `root`. Returns whether it went in.
    fn apply(self, root: &mut Tile, pane: Pane, next_id: &mut u32) -> bool {
        match self {
            Spot::Beside { target, axis, before } => root.insert(target, pane, axis, before, next_id),
            Spot::Edge { axis, before, share } => {
                dock(root, pane, axis, before, share, next_id);
                true
            }
        }
    }
}

/// A starting arrangement of the panes (Layout: … in ⌘K and the pane menu):
/// see [`Tiling::arrange`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    One,
    SideBySide,
    TerminalBelow,
    FilesBeside,
}

impl Preset {
    /// Each preset with its command name and its title in the pane menu
    /// (⌘K's is "Layout: " and the title).
    pub const ALL: [(Preset, &'static str, &'static str); 4] = [
        (Preset::One, "preset-one", "One conversation"),
        (Preset::SideBySide, "preset-side-by-side", "Two conversations side by side"),
        (Preset::TerminalBelow, "preset-terminal-below", "Conversation with a terminal below"),
        (Preset::FilesBeside, "preset-files-beside", "Conversation with Files beside"),
    ];

    pub fn from_command(name: &str) -> Option<Preset> {
        Self::ALL.iter().find(|(_, n, _)| *n == name).map(|(p, ..)| *p)
    }
}

/// A direction the arrow keys move a pane in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    /// `left`, `right`, `up` or `down`, as keys and command names end.
    pub(crate) fn from_key(key: &str) -> Option<Dir> {
        Some(match key {
            "left" => Dir::Left,
            "right" => Dir::Right,
            "up" => Dir::Up,
            "down" => Dir::Down,
            _ => return None,
        })
    }

    /// The split axis it moves along, and whether it moves towards the start.
    fn axis(self) -> (Axis, bool) {
        match self {
            Dir::Left => (Axis::Horizontal, true),
            Dir::Right => (Axis::Horizontal, false),
            Dir::Up => (Axis::Vertical, true),
            Dir::Down => (Axis::Vertical, false),
        }
    }

    fn opposite(self) -> Dir {
        match self {
            Dir::Left => Dir::Right,
            Dir::Right => Dir::Left,
            Dir::Up => Dir::Down,
            Dir::Down => Dir::Up,
        }
    }
}

/// Add a pane along one of the window's edges: the left or right one
/// (`Horizontal`), or the top or bottom one (`Vertical`), taking `share`
/// of the window's width or height.
fn dock(root: &mut Tile, pane: Pane, along: Axis, left: bool, share: f32, next_id: &mut u32) {
    match root {
        Tile::Split { axis, sizes, children, .. } if *axis == along => {
            for s in sizes.iter_mut() {
                *s *= 1. - share;
            }
            if left {
                sizes.insert(0, share);
                children.insert(0, Tile::Pane(pane));
            } else {
                sizes.push(share);
                children.push(Tile::Pane(pane));
            }
        }
        root => {
            let old = std::mem::replace(root, Tile::Pane(Pane::new(0, "")));
            let id = *next_id;
            *next_id += 1;
            let (sizes, children) = if left {
                (vec![share, 1. - share], vec![Tile::Pane(pane), old])
            } else {
                (vec![1. - share, share], vec![old, Tile::Pane(pane)])
            };
            *root = Tile::Split { id, axis: along, sizes, children };
        }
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
    fn shape(&self) -> Vec<Node> {
        let mut out = Vec::new();
        self.root.shape(&mut out);
        out
    }

    /// Add `pane` to the tree with `put`, remembering the sizes from before
    /// so closing it straight away puts them back. Returns whether it went in.
    fn add(&mut self, pane: Pane, put: impl FnOnce(&mut Tile, Pane, &mut u32) -> bool) -> bool {
        let id = pane.id;
        let before = self.shape();
        if !put(&mut self.root, pane, &mut self.next_id) {
            return false;
        }
        self.added = Some(Added { pane: id, before, after: self.shape() });
        true
    }

    /// Put `pane` beside pane `beside` along `axis` (before or after it),
    /// remembering the sizes for an undo: see [`Tiling::add`].
    fn add_beside(&mut self, beside: u32, pane: Pane, axis: Axis, before: bool) -> bool {
        self.add(pane, |root, pane, next_id| root.insert(beside, pane, axis, before, next_id))
    }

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

    fn pane_ids(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids
    }

    /// Make `pane` the one commands and `open` act on.
    fn focus(&mut self, pane: u32) {
        self.focused = pane;
        self.recent.retain(|&id| id != pane);
        self.recent.insert(0, pane);
        self.recent.truncate(32);
    }

    /// The user went to `pane` (clicked its header): it becomes the focused,
    /// most recent pane, and a ghost being placed is given up on. Returns
    /// whether that changed anything.
    fn focus_pane(&mut self, pane: u32) -> bool {
        if self.root.pane(pane).is_none() {
            return false;
        }
        let gave_up = self.drop_ghost();
        let changed = gave_up || self.focused != pane || self.recent.first() != Some(&pane);
        self.focus(pane);
        changed
    }

    /// Pane `pane`'s picker field took the keyboard: it becomes the focused,
    /// most recent pane. Unlike [`Tiling::focus_pane`], a ghost being placed
    /// stays (a field focused late, on a timer, isn't the user going
    /// somewhere). Returns whether that changed anything.
    fn focus_picker(&mut self, pane: u32) -> bool {
        if self.root.pane(pane).is_none() || (self.focused == pane && self.recent.first() == Some(&pane)) {
            return false;
        }
        self.focus(pane);
        true
    }

    /// Where `open` puts something: the pane used last that isn't a fixed
    /// panel, else the first such pane.
    fn target_pane(&self) -> Option<u32> {
        let usable = |id: &u32| self.root.pane(*id).is_some_and(|p| !p.is_fixed());
        self.recent.iter().copied().find(usable).or_else(|| self.pane_ids().into_iter().find(usable))
    }

    /// The pane showing `reference`, the one used most recently if several do.
    fn showing(&self, reference: &str) -> Option<u32> {
        let ids = self.pane_ids();
        let shows = |id: &u32| self.root.pane(*id).is_some_and(|p| p.show == reference);
        self.recent.iter().copied().find(|id| ids.contains(id) && shows(id)).or_else(|| ids.into_iter().find(shows))
    }

    /// Show `reference` (an `open` request). Returns whether the tree changed.
    /// An opened thread becomes the active one.
    pub fn open(&mut self, reference: &str, placement: Placement) -> bool {
        let changed = self.place(reference, placement);
        select_thread_of(reference);
        changed
    }

    fn place(&mut self, reference: &str, placement: Placement) -> bool {
        // The terminal a preset asked for: into the pane it made for it.
        if reference.starts_with("terminal:")
            && let Some(id) = self.awaiting_terminal.take()
            && let Some(pane) = self.root.pane_mut(id).filter(|p| p.show == TERMINAL)
        {
            pane.show = reference.to_owned();
            return true;
        }
        // Fixed panels (the sidebar, Files…) never take a content pane's place:
        // shown already, they're focused; the sidebar docks back on the left;
        // anything else gets a pane of its own beside. Picking one from a
        // pane's menu or dropping it on a pane still puts it right there.
        if reference.starts_with("panel:") && placement != Placement::Beside {
            if let Some(id) = self.showing(reference) {
                let changed = self.focused != id;
                self.focus(id);
                return changed;
            }
            if self.reveal_hidden_tab(reference).is_some() {
                return true;
            }
            if reference == SIDEBAR {
                self.dock_sidebar();
                return true;
            }
            return self.place(reference, Placement::Beside);
        }
        if placement == Placement::Auto
            && let Some(id) = self.showing(reference)
        {
            let changed = self.focused != id;
            self.focus(id);
            return changed;
        }
        // A tab behind another in its pane: brought to the front.
        if placement == Placement::Auto && self.reveal_hidden_tab(reference).is_some() {
            return true;
        }
        match (placement, self.target_pane()) {
            (Placement::Auto | Placement::Replace, Some(id)) => {
                if let Some(pane) = self.root.pane_mut(id) {
                    pane.navigate(reference);
                }
                self.focus(id);
            }
            // Beside the pane used last, or beside the focused one (the
            // sidebar, say) when every pane is a fixed panel.
            (_, target) => {
                let beside = target.unwrap_or_else(|| self.focused());
                let pane = Pane::new(self.next_id, reference);
                self.next_id += 1;
                let id = pane.id;
                if self.add_beside(beside, pane, self.longer_side(beside), false) {
                    self.focus(id);
                }
            }
        }
        true
    }

    /// Which way to split a pane so both halves stay usable: across its
    /// longer side, taking the window as a typical 16:10.
    fn longer_side(&self, pane: u32) -> Axis {
        const WINDOW_ASPECT: f32 = 1.6;
        match self.root.extent(pane) {
            Some((w, h)) if w * WINDOW_ASPECT < h => Axis::Vertical,
            _ => Axis::Horizontal,
        }
    }

    /// The view mounted in pane `pane`'s slot, if it shows one (an empty
    /// pane shows our picker instead).
    fn pane_view(&self, pane: u32) -> Option<u64> {
        let slot = slot_of(self.root.pane(pane)?);
        let views = host::views();
        let layout = views.iter().find(|v| v.slot == "layout" && v.plugin == crate::ID)?.id;
        views.iter().find(|v| v.parent == Some(layout) && v.slot == slot).map(|v| v.id)
    }

    /// Give the keyboard to what pane `pane` shows, or to its picker field
    /// if it's empty.
    fn give_keyboard(&self, pane: u32) {
        match self.pane_view(pane) {
            Some(view) => host::focus_view(view),
            None => focus_soon(pane),
        }
    }

    /// The user focused view `view` (`host::focused_view`): focus the pane
    /// it's in, if it's one of ours. Returns whether that changed anything.
    pub fn focus_view(&mut self, view: u64) -> bool {
        let views = host::views();
        let mut at = views.iter().find(|v| v.id == view);
        while let Some(v) = at {
            let parent = v.parent.and_then(|p| views.iter().find(|w| w.id == p));
            if let Some(layout) = parent
                && layout.slot == "layout"
                && layout.plugin == crate::ID
            {
                let pane = match v.slot.as_str() {
                    SIDEBAR_SLOT => self.showing(SIDEBAR),
                    slot => slot.strip_prefix("pane-").and_then(|s| s.split('/').next()).and_then(|s| s.parse().ok()),
                };
                let Some(id) = pane.filter(|id| self.root.pane(*id).is_some()) else {
                    return false;
                };
                // Going to a pane gives up on placing a ghost.
                let gave_up = self.drop_ghost();
                let changed = gave_up || self.focused != id || self.recent.first() != Some(&id);
                self.focus(id);
                // A click in a conversation's header lands outside its
                // `thread:` view, so the host can't tell; say it here.
                if let Some(thread) = self.root.pane(id).and_then(|p| p.show.strip_prefix("thread:"))
                    && !thread.is_empty()
                    && host::active_thread().as_deref() != Some(thread)
                {
                    host::select_thread(thread);
                }
                return changed;
            }
            at = parent;
        }
        false
    }

    /// Point conversation panes that have no thread at one: those that stood
    /// for the active thread (`thread:` without an id, from before panes held
    /// references) and those whose thread is gone (deleted, or empty and never
    /// saved). They get the active thread unless another pane shows it, else
    /// the most recent thread no pane shows. Returns whether any changed.
    pub fn fix_threads(&mut self) -> bool {
        let mut threads = host::threads();
        if threads.is_empty() {
            return false;
        }
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let exists = |id: &str| threads.iter().any(|t| t.id == id);
        let active = host::active_thread().filter(|id| exists(id));
        let mut changed = false;
        // Tabs behind others whose thread is gone just close.
        for id in self.pane_ids() {
            if let Some(p) = self.root.pane_mut(id) {
                changed |= p.retain_hidden_tabs(|show| show.strip_prefix("thread:").is_none_or(|t| t.is_empty() || exists(t)));
            }
        }
        for id in self.pane_ids() {
            let Some(thread) = self.root.pane(id).and_then(|p| p.show.strip_prefix("thread:")) else { continue };
            if exists(thread) {
                continue;
            }
            let shown: Vec<String> = self.pane_ids().iter().filter_map(|id| Some(self.root.pane(*id)?.show.clone())).collect();
            let free = |t: &String| !shown.contains(&format!("thread:{t}"));
            let pick = active
                .clone()
                .filter(free)
                .or_else(|| threads.iter().map(|t| t.id.clone()).find(free))
                .or_else(|| active.clone());
            if let (Some(pick), Some(pane)) = (pick, self.root.pane_mut(id)) {
                pane.show = format!("thread:{pick}");
                changed = true;
            }
        }
        changed
    }

    /// ⌘⇧N: a new thread in a new pane beside the one used last (in that
    /// pane's project), focused, with the composer ready. The thread arrives
    /// as the active one (see `thread_activated`).
    pub fn new_thread_pane(&mut self) {
        let beside = self.command_pane();
        let cwd = self
            .root
            .pane(beside)
            .and_then(|p| p.show.strip_prefix("thread:"))
            .filter(|t| !t.is_empty())
            .and_then(host::thread)
            .map(|t| t.cwd)
            .or_else(|| self.project.clone());
        let pane = Pane::new(self.next_id, "");
        self.next_id += 1;
        let id = pane.id;
        if self.add_beside(beside, pane, self.longer_side(beside), false) {
            self.focus(id);
            self.awaiting_thread = Some(id);
            host::new_pane_thread(cwd.as_deref());
        }
    }

    /// A thread became active: it fills the pane ⌘⇧N made for it, else the
    /// focused panel (see `fill_focused_panel`), else it's revealed or opened
    /// like any `open`. Returns whether the tree changed.
    pub fn thread_activated(&mut self, thread: &str) -> bool {
        let reference = Ref::thread(thread).as_string();
        if let Some(pane) = self.awaiting_thread.take()
            && let Some(p) = self.root.pane_mut(pane)
        {
            p.navigate(&reference);
            self.focus(pane);
            return true;
        }
        if self.fill_focused_panel(&reference) {
            return true;
        }
        self.open(&reference, Placement::Auto)
    }

    /// ⌘N and the like go where you are: a new thread (`reference`, shown
    /// nowhere yet) replaces a focused panel such as Tasks, which ⌘[ brings
    /// back. `open` never replaces a panel, which suits things opened from
    /// elsewhere, not this. Returns whether it did; a focused conversation
    /// pane or sidebar leaves it to `open`, as before.
    fn fill_focused_panel(&mut self, reference: &str) -> bool {
        let here = self.focused();
        if self.root.pane(here).is_none_or(|p| !p.is_fixed() || p.show == SIDEBAR)
            || self.showing(reference).is_some()
            || self.hidden_tab_showing(reference).is_some()
        {
            return false;
        }
        let Some(p) = self.root.pane_mut(here) else { return false };
        p.navigate(reference);
        self.focus(here);
        true
    }

    /// The focused pane and the panel it shows, unless that's the sidebar:
    /// going to it counts as a visit (`host::visit`), which the host can't
    /// tell from clicking in the sidebar.
    pub fn focused_panel(&self) -> Option<(u32, &str)> {
        let pane = self.root.pane(self.focused())?;
        (pane.show.starts_with("panel:") && pane.show != SIDEBAR).then_some((pane.id, pane.show.as_str()))
    }

    /// The pane ⌘D, ⇧⌘D and ⌘W act on, and the one the accent marks: the
    /// focused pane (a terminal or Files panel included), unless that's the
    /// sidebar, so a click there doesn't make it the target; then the pane
    /// used last, else the first, else the sidebar itself.
    fn command_pane(&self) -> u32 {
        let focused = self.focused();
        let usable = |id: &u32| self.root.pane(*id).is_some_and(|p| p.show != SIDEBAR);
        if usable(&focused) {
            return focused;
        }
        let ids = self.pane_ids();
        self.recent
            .iter()
            .copied()
            .find(|id| ids.contains(id) && usable(id))
            .or_else(|| ids.iter().copied().find(usable))
            .unwrap_or(focused)
    }

    pub fn split_focused(&mut self, axis: Axis) {
        self.split(self.command_pane(), axis);
    }

    /// ⌃⌘ + arrow: move one of the focused pane's boundaries in the
    /// arrow's direction by `step` of the window. The boundary on the
    /// arrow's side if there's one (the pane grows that way), else the
    /// opposite one (the window's edge is on the arrow's side, so the pane
    /// shrinks). Either is the one in the innermost split along that axis
    /// with a neighbour there: the boundary drawn next to the pane. Neither
    /// tile beside it goes below `MIN_SHARE` of the window. Lights up the
    /// boundary it moved (see [`Tiling::flash_timer`]); returns whether a
    /// size changed.
    pub fn move_boundary(&mut self, dir: Dir, step: f32) -> bool {
        let (axis, backward) = dir.axis();
        let pane = self.focused();
        let mut splits = Vec::new();
        self.root.splits_along(pane, axis, 1., &mut splits);
        let on_side = |a: &Along, backward: bool| if backward { a.ix > 0 } else { a.ix + 1 < a.len };
        // The boundary's index: between children `b` and `b + 1`.
        let (along, b) = match splits.iter().rev().find(|a| on_side(a, backward)) {
            Some(a) => (a, if backward { a.ix - 1 } else { a.ix }),
            None => match splits.iter().rev().find(|a| on_side(a, !backward)) {
                Some(a) => (a, if backward { a.ix } else { a.ix - 1 }),
                None => return false,
            },
        };
        let (split, span) = (along.split, along.span);
        let Some(sizes) = self.root.sizes_mut(split).filter(|_| span > 0.) else {
            return false;
        };
        let (by, min) = (if backward { -step } else { step } / span, MIN_SHARE / span);
        let pair = sizes[b] + sizes[b + 1];
        // Never past the minimum, nor further past it if it's there already.
        let before = (sizes[b] + by).clamp(min.min(sizes[b]), (pair - min).max(sizes[b]));
        if (before - sizes[b]).abs() < 1e-6 {
            return false;
        }
        sizes[b] = before;
        sizes[b + 1] = pair - before;
        let generation = self.flash.map_or(0, |f| f.generation.wrapping_add(1));
        self.flash = Some(Flash { split, boundary: b, generation });
        true
    }

    /// The timer that puts out the lit boundary, to start after
    /// [`Tiling::move_boundary`] moved one: how long, and its token.
    pub fn flash_timer(&self) -> Option<(u32, String)> {
        self.flash.map(|f| (FLASH_MS, format!("tile-flash:{}", f.generation)))
    }

    /// ⌥⌘ + arrow: focus the pane next to the focused one (or, from the
    /// sidebar, the one commands act on), and give it the keyboard
    /// (`host::focus_view`: its composer, terminal, file…; an empty pane's
    /// picker field is ours). Every pane but the sidebar is a stop, panels
    /// such as the terminal included. Returns whether that changed anything.
    pub fn focus_dir(&mut self, dir: Dir) -> bool {
        self.drop_ghost();
        let stop = |id: u32| self.root.pane(id).is_some_and(|p| p.show != SIDEBAR);
        let from = self.command_pane();
        let rects: Vec<_> = self.root.rects().into_iter().filter(|(id, _)| *id == from || stop(*id)).collect();
        let Some(to) = neighbor(&rects, from, dir, &self.recent) else {
            return false;
        };
        self.focus(to);
        self.give_keyboard(to);
        true
    }

    /// ⌘[ / ⌘]: show what the pane showed before (or what it went back
    /// from). Acts on the focused pane if it has somewhere to go, else on the
    /// pane commands act on. Places that are gone (a deleted thread, a closed
    /// terminal) are skipped. Returns whether anything changed.
    pub fn go(&mut self, forward: bool) -> bool {
        let focused = self.focused();
        let pane = if self.root.pane(focused).is_some_and(|p| p.can_step(forward)) { focused } else { self.command_pane() };
        let catalog = host::catalog();
        let alive = |reference: &str| match Ref::parse(reference) {
            Some(r) if r.kind == Ref::THREAD => host::thread(&r.id).is_some(),
            // Files and web pages can always be shown again.
            Some(r) if r.kind == Ref::PANEL || r.kind == Ref::FILE || matches!(r.kind.as_str(), "http" | "https") => true,
            Some(_) => catalog.iter().any(|i| i.entry.reference == reference),
            None => false,
        };
        let Some(p) = self.root.pane_mut(pane) else { return false };
        if !p.step(forward, alive) {
            return false;
        }
        let show = p.show.clone();
        self.menu = None;
        self.query = None;
        self.focus(pane);
        select_thread_of(&show);
        // Give the keyboard to what it shows now, once it's mounted.
        focus_view_soon(pane);
        true
    }

    /// ⌘W. Returns whether the tree changed.
    pub fn close_focused(&mut self) -> bool {
        self.request_close(self.command_pane())
    }

    /// Close a pane, unless something runs in what it shows (a turn, a
    /// process): then ask first, and close when asked again. The last pane
    /// stays. Returns whether the tree changed.
    fn request_close(&mut self, pane: u32) -> bool {
        self.menu = None;
        // A pane with tabs loses its shown tab; the last one closes the pane.
        let tabs = self.root.pane(pane).is_some_and(|p| p.tab_count() > 1);
        if !tabs && self.pane_count() <= 1 {
            return false;
        }
        let busy = self.root.pane(pane).is_some_and(|p| {
            host::catalog().iter().any(|i| i.entry.reference == p.show && i.entry.busy)
        });
        if busy && self.confirm_close != Some(pane) {
            self.confirm_close = Some(pane);
            return false;
        }
        self.confirm_close = None;
        if tabs {
            let at = self.root.pane(pane).map_or(0, Pane::current_tab);
            return self.close_tab(pane, at);
        }
        self.close(pane);
        true
    }

    // ---- Pane tabs ------------------------------------------------------------------

    /// A tab that isn't shown but shows `reference`: its pane and place.
    fn hidden_tab_showing(&self, reference: &str) -> Option<(u32, usize)> {
        self.pane_ids().into_iter().find_map(|id| {
            let p = self.root.pane(id)?;
            let ix = p.tab_showing(reference)?;
            (ix != p.current_tab()).then_some((id, ix))
        })
    }

    /// Bring a tab that shows `reference` to the front of its pane, and focus
    /// that pane. Returns the pane.
    fn reveal_hidden_tab(&mut self, reference: &str) -> Option<u32> {
        let (id, ix) = self.hidden_tab_showing(reference)?;
        self.root.pane_mut(id)?.switch_tab(ix);
        self.focus(id);
        Some(id)
    }

    /// Show tab `ix` of `pane` and give it the keyboard (its picker if it
    /// shows nothing yet). Returns whether anything changed.
    pub fn show_tab(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        let switched = p.switch_tab(ix);
        let show = p.show.clone();
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
        let focused = self.focus_pane(pane);
        self.after_tab_change(pane, &show);
        switched || focused
    }

    /// Pane `pane` shows another tab now (`show`): it becomes the active
    /// thread if it's one, and gets the keyboard.
    fn after_tab_change(&mut self, pane: u32, show: &str) {
        if show.is_empty() {
            self.start_picking(pane);
            return;
        }
        select_thread_of(show);
        focus_view_soon(pane);
    }

    /// Close tab `ix` of `pane` (the pane itself if it's the last). What it
    /// showed goes on running. Returns whether anything closed.
    pub fn close_tab(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        if p.tab_count() < 2 {
            return ix == 0 && self.request_close(pane);
        }
        let shown = ix == p.current_tab();
        p.close_tab(ix);
        let show = p.show.clone();
        if shown {
            self.focus(pane);
            self.after_tab_change(pane, &show);
        }
        true
    }

    /// ⌘T: a new tab in the pane the commands act on, asking what to show.
    pub fn new_tab(&mut self) {
        let pane = self.command_pane();
        self.new_tab_in(pane);
    }

    fn new_tab_in(&mut self, pane: u32) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.add_tab("");
        self.menu = None;
        self.focus(pane);
        self.start_picking(pane);
        true
    }

    /// ⌃Tab / ⌃⇧Tab: the next (or previous) tab of the pane the commands
    /// act on, wrapping around.
    pub fn cycle_tab(&mut self, forward: bool) -> bool {
        let pane = self.command_pane();
        let Some(p) = self.root.pane(pane) else { return false };
        let n = p.tab_count();
        if n < 2 {
            return false;
        }
        let ix = if forward { (p.current_tab() + 1) % n } else { (p.current_tab() + n - 1) % n };
        self.show_tab(pane, ix)
    }

    /// `open-in-tab` (the sidebar's ⌘⇧-click, `hal open --tab`): show
    /// `reference` in a new tab of the pane `open` would use. If a tab there
    /// shows it already, that one comes to the front. Returns whether the
    /// tree changed.
    pub fn open_in_tab(&mut self, reference: &str) -> bool {
        let Some(pane) = self.target_pane() else { return self.open(reference, Placement::Beside) };
        let Some(p) = self.root.pane_mut(pane) else { return false };
        match p.tab_showing(reference) {
            Some(ix) => {
                p.switch_tab(ix);
            }
            None if p.show.is_empty() => p.navigate(reference),
            None => p.add_tab(reference),
        }
        self.focus(pane);
        self.after_tab_change(pane, reference);
        true
    }

    /// `hal open --workspace/--pane`: show `reference` in pane `pane`, else
    /// where `open` (or, for [`How::Tab`], `open-in-tab`) would. Quietly:
    /// the focus, the pane `open` uses next and the active thread stay as
    /// they were, so it can land in a workspace that isn't on screen, or
    /// beside the user's work in this one. Returns the pane it's in.
    pub fn put(&mut self, reference: &str, how: How, pane: Option<u32>) -> Result<u32, String> {
        let (focused, recent) = (self.focused, self.recent.clone());
        let landed = self.put_focusing(reference, how, pane);
        self.focused = focused;
        self.recent = recent;
        landed
    }

    /// [`Tiling::put`], leaving the pane it lands in focused.
    fn put_focusing(&mut self, reference: &str, how: How, pane: Option<u32>) -> Result<u32, String> {
        let gone = || format!("“{reference}” didn't land in a pane.");
        let Some(target) = pane else {
            let placement = match how {
                How::Tab => match self.target_pane() {
                    Some(id) => return self.put_in_tab(id, reference),
                    None => Placement::Beside,
                },
                How::Auto => Placement::Auto,
                How::Replace => Placement::Replace,
                How::Beside => Placement::Beside,
            };
            self.place(reference, placement);
            // `place` focused the pane it used, so it's the most recent of
            // those that show it.
            return self.showing(reference).ok_or_else(gone);
        };
        let Some(p) = self.root.pane(target) else {
            return Err(format!("There's no pane-{target} here."));
        };
        if p.show == SIDEBAR && how != How::Beside {
            return Err(format!("pane-{target} is the sidebar, which shows nothing else: use --beside."));
        }
        match how {
            How::Beside => {
                let pane = Pane::new(self.next_id, reference);
                self.next_id += 1;
                let id = pane.id;
                if !self.add_beside(target, pane, self.longer_side(target), false) {
                    return Err(gone());
                }
                Ok(id)
            }
            How::Tab => self.put_in_tab(target, reference),
            How::Auto | How::Replace => {
                let Some(p) = self.root.pane_mut(target) else { return Err(gone()) };
                match p.tab_showing(reference) {
                    Some(ix) if how == How::Auto => {
                        p.switch_tab(ix);
                    }
                    _ => p.navigate(reference),
                }
                Ok(target)
            }
        }
    }

    /// `reference` in a new tab of `pane` (the tab that shows it already
    /// comes to the front; an empty pane just shows it).
    fn put_in_tab(&mut self, pane: u32, reference: &str) -> Result<u32, String> {
        let Some(p) = self.root.pane_mut(pane) else { return Err(format!("There's no pane-{pane} here.")) };
        match p.tab_showing(reference) {
            Some(ix) => {
                p.switch_tab(ix);
            }
            None if p.show.is_empty() => p.navigate(reference),
            None => p.add_tab(reference),
        }
        Ok(pane)
    }

    /// Make `pane` the focused one and give it the keyboard, as if the user
    /// went there; what it shows becomes the active thread if it's one
    /// (`hal open --focus`).
    pub fn focus_on(&mut self, pane: u32) {
        let Some(show) = self.root.pane(pane).map(|p| p.show.clone()) else { return };
        self.focus(pane);
        self.after_tab_change(pane, &show);
    }

    /// Whether pane `pane` is in this tree.
    pub fn has_pane(&self, pane: u32) -> bool {
        self.root.pane(pane).is_some()
    }

    /// Every pane, in reading order.
    pub fn panes(&self) -> Vec<&Pane> {
        self.pane_ids().into_iter().filter_map(|id| self.root.pane(id)).collect()
    }

    /// The pane `open` would use: see [`Tiling::target_pane`].
    pub fn open_target(&self) -> Option<u32> {
        self.target_pane()
    }

    /// `show-instead` (the Files panel's click): show `new` in the pane
    /// that shows `old`, so one pane follows what's picked, like a preview;
    /// ⌘[ goes back to `old`. If `new` is shown already it's revealed, and
    /// if nothing shows `old` it opens beside. Returns whether the tree
    /// changed.
    pub fn show_instead(&mut self, old: &str, new: &str) -> bool {
        if self.showing(new).is_some() || self.hidden_tab_showing(new).is_some() {
            return self.open(new, Placement::Auto);
        }
        let Some(id) = self.showing(old) else { return self.open(new, Placement::Beside) };
        let Some(pane) = self.root.pane_mut(id) else { return false };
        pane.navigate(new);
        self.focus(id);
        true
    }

    /// A reference dropped on `pane`'s tab strip: a new tab showing it, at
    /// strip place `ix` (the end if none).
    fn drop_tab(&mut self, pane: u32, reference: &str, ix: Option<usize>) -> bool {
        if Ref::parse(reference).is_none() {
            return false;
        }
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.add_tab(reference);
        let to = ix.unwrap_or(usize::MAX).min(p.tab_count() - 1);
        p.move_tab(p.current_tab(), to);
        self.focus(pane);
        self.after_tab_change(pane, reference);
        true
    }

    /// Put back the sizes `before` had, if the tree has its shape again.
    fn restore_sizes(&mut self, before: &[Node]) {
        let now = self.shape();
        let same = now.len() == before.len()
            && now.iter().zip(before).all(|(a, b)| match (a, b) {
                (Node::Pane(a), Node::Pane(b)) => a == b,
                (Node::Split(a, x), Node::Split(b, y)) => a == b && x.len() == y.len(),
                _ => false,
            });
        if same {
            for node in before {
                if let Node::Split(id, sizes) = node {
                    self.root.set_sizes(*id, sizes);
                }
            }
        }
    }

    pub fn reset(&mut self) {
        let project = self.project.take();
        *self = Tiling::with_base(self.base);
        self.project = project;
    }

    /// Layout: <preset>: arrange the panes as `preset` says, with the
    /// threads and the active thread from the host (see [`Tiling::arrange`]),
    /// and give the conversation the keyboard.
    pub fn apply_preset(&mut self, preset: Preset) {
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let threads: Vec<String> = threads.into_iter().map(|t| t.id).collect();
        self.arrange(preset, host::active_thread().as_deref(), &threads);
        if self.awaiting_terminal.is_some() {
            host::run_command("hal.terminal/new-terminal");
        }
        focus_view_soon(self.focused);
    }

    /// Replace the panes with `preset`'s arrangement. The sidebar stays as
    /// it is (shown at its width, or hidden). The conversation is the one
    /// the pane commands act on shows, else one another pane shows, else
    /// `active`, else the newest of `threads` (newest first); a second
    /// conversation is the next of those, else an empty pane with its
    /// picker. Panes that already show what the preset wants are kept, with
    /// their history; the rest close (what they showed goes on running).
    fn arrange(&mut self, preset: Preset, active: Option<&str>, threads: &[String]) {
        self.drop_ghost();
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
        self.awaiting_thread = None;
        self.awaiting_terminal = None;
        self.added = None;
        self.flash = None;

        let old = std::mem::replace(&mut self.root, Tile::Pane(Pane::new(0, "")));
        let mut order = Vec::new();
        old.pane_ids(&mut order);
        // Panes in the order they were last used, then reading order.
        let ids: Vec<u32> = self.recent.iter().copied().filter(|id| order.contains(id)).chain(order.iter().copied()).collect();
        let first = self.command_pane_in(&old);
        let shown_threads = std::iter::once(first).chain(ids.iter().copied()).filter_map(|id| {
            old.pane(id)?.show.strip_prefix("thread:").filter(|t| !t.is_empty()).map(str::to_owned)
        });
        let mut conversations: Vec<String> = Vec::new();
        for t in shown_threads.chain(active.map(str::to_owned)).chain(threads.iter().cloned()) {
            if !conversations.contains(&t) {
                conversations.push(t);
            }
        }

        let mut taken: Vec<u32> = Vec::new();
        let mut pane_for = |reference: &str, next_id: &mut u32| -> Pane {
            let existing = ids.iter().find(|id| !taken.contains(id) && old.pane(**id).is_some_and(|p| p.show == reference));
            match existing.and_then(|id| old.pane(*id)) {
                Some(p) => {
                    taken.push(p.id);
                    p.clone()
                }
                None => {
                    let pane = Pane::new(*next_id, reference);
                    *next_id += 1;
                    pane
                }
            }
        };
        let thread_ref = |ix: usize| conversations.get(ix).map(|t| Ref::thread(t).as_string());
        let main = pane_for(&thread_ref(0).unwrap_or_else(|| "thread:".into()), &mut self.next_id);
        let main_id = main.id;
        let pair = |axis: Axis, sizes: Vec<f32>, a: Pane, b: Pane, next_id: &mut u32| {
            let id = *next_id;
            *next_id += 1;
            Tile::Split { id, axis, sizes, children: vec![Tile::Pane(a), Tile::Pane(b)] }
        };
        let content = match preset {
            Preset::One => Tile::Pane(main),
            Preset::SideBySide => {
                let second = match thread_ref(1) {
                    Some(r) => pane_for(&r, &mut self.next_id),
                    None => pane_for("", &mut self.next_id),
                };
                pair(Axis::Horizontal, vec![0.5, 0.5], main, second, &mut self.next_id)
            }
            Preset::TerminalBelow => {
                // A terminal (or the tabbed panel) some pane shows already,
                // else a new one, which arrives in this pane (see
                // `awaiting_terminal`); the tabbed panel holds the place till then.
                let shown = ids
                    .iter()
                    .filter_map(|id| old.pane(*id))
                    .find(|p| p.show.starts_with("terminal:") || p.show == TERMINAL);
                let terminal = pane_for(shown.map_or(TERMINAL, |p| p.show.as_str()), &mut self.next_id);
                if shown.is_none() {
                    self.awaiting_terminal = Some(terminal.id);
                }
                pair(Axis::Vertical, vec![0.7, 0.3], main, terminal, &mut self.next_id)
            }
            Preset::FilesBeside => {
                let files = pane_for(FILES, &mut self.next_id);
                pair(Axis::Horizontal, vec![0.72, 0.28], main, files, &mut self.next_id)
            }
        };
        let sidebar = ids.iter().find_map(|id| old.pane(*id).filter(|p| p.show == SIDEBAR));
        self.root = match sidebar {
            Some(sidebar) => {
                let share = old.extent(sidebar.id).map_or(SIDEBAR_SHARE, |(w, _)| w);
                let id = self.next_id;
                self.next_id += 1;
                let mut root = Tile::Split {
                    id,
                    axis: Axis::Horizontal,
                    sizes: vec![share, 1. - share],
                    children: vec![Tile::Pane(sidebar.clone()), content],
                };
                root.simplify();
                root
            }
            None => content,
        };
        self.recent.clear();
        self.focus(main_id);
    }

    /// [`Tiling::command_pane`] as it was in the tree `root`.
    fn command_pane_in(&self, root: &Tile) -> u32 {
        let usable = |id: &u32| root.pane(*id).is_some_and(|p| p.show != SIDEBAR);
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        Some(self.focused)
            .filter(|id| ids.contains(id))
            .into_iter()
            .chain(self.recent.iter().copied())
            .chain(ids.iter().copied())
            .find(|id| ids.contains(id) && usable(id))
            .unwrap_or(ids[0])
    }

    /// Layout: Equalize pane sizes: in every split, panes side by side (or
    /// stacked) get the same room, counting nested panes: a column holding
    /// two side by side gets twice the width of one holding one. The
    /// sidebar keeps its width. Returns whether a size changed.
    pub fn equalize(&mut self) -> bool {
        self.flash = None;
        self.added = None;
        self.root.equalize()
    }

    /// Pane: Flip split: the panes beside the focused one (in its split)
    /// go stacked if they were side by side, and side by side if they were
    /// stacked. The sidebar stays docked on the left. Returns whether the
    /// tree changed.
    pub fn flip_split(&mut self) -> bool {
        let pane = self.command_pane();
        if !self.root.flip_around(pane, &mut self.next_id) {
            return false;
        }
        self.root.simplify();
        self.flash = None;
        self.added = None;
        true
    }

    /// A new, empty pane beside `target`: it shows the picker until you choose
    /// (or `open` something, which lands there since it was used last).
    fn split(&mut self, target: u32, axis: Axis) {
        let pane = Pane::new(self.next_id, "");
        self.next_id += 1;
        let new_id = pane.id;
        if self.add_beside(target, pane, axis, false) {
            self.focus(new_id);
            self.start_picking(new_id);
        }
    }

    /// ⌘P: a ghost right of the pane used last, for the arrow keys to move
    /// about. Nothing changes until Enter puts a pane there (and opens its
    /// picker); Escape forgets it.
    pub fn new_pane(&mut self) {
        self.new_pane_showing("");
    }

    /// ⌘P's ghost, for `reference` (⌘Enter in ⌘K): Enter puts a pane
    /// showing it where the ghost is. "" is ⌘P's empty pane.
    pub fn new_pane_showing(&mut self, reference: &str) {
        if self.moving.take().is_some() {
            self.ghost = None;
        }
        self.ghost_shows = reference.to_owned();
        if self.ghost.is_none() {
            let target = self.command_pane();
            self.ghost = Some(Spot::Beside { target, axis: Axis::Horizontal, before: false });
            self.menu = None;
            self.stepped = None;
        }
        Self::show_ghost(if reference.is_empty() { "New pane" } else { "Open in a new pane" });
    }

    /// Pane: Move: lift the pane commands act on (never the sidebar, which
    /// stays docked) into ⌘P's ghost, starting over its right half. The
    /// arrow keys move the ghost about; Enter moves the pane there, with what
    /// it shows and its history; Escape leaves everything as it was.
    pub fn move_pane(&mut self) {
        if self.lift() {
            Self::show_ghost("Move pane");
        }
    }

    /// Pane: Move's state: the pane commands act on, in the ghost. Returns
    /// whether there was one to move (not the sidebar, not the only pane).
    fn lift(&mut self) -> bool {
        let pane = self.command_pane();
        if self.pane_count() <= 1 || self.root.pane(pane).is_none_or(|p| p.show == SIDEBAR) {
            return false;
        }
        self.ghost = Some(Spot::Beside { target: pane, axis: Axis::Horizontal, before: false });
        self.ghost_shows.clear();
        self.moving = Some(pane);
        self.stepped = None;
        self.menu = None;
        self.focus(pane);
        true
    }

    /// Frost the ghost's glass, titled `title`, and give it the keyboard.
    fn show_ghost(title: &str) {
        // Frosted: the app behind it blurs, with what the keys do on top.
        host::backdrop_blur(
            GHOST_GLASS,
            Some(&BackdropSpec {
                radius: GHOST_RADIUS,
                rim: Some(faded("accent", 0.7)),
                cutout: None,
                // Drawn by the host above the blur, so it stays sharp.
                title: Some(title.into()),
                hints: [("← ↑ → ↓", "move it"), ("Enter", "put it here"), ("Esc", "cancel")]
                    .map(|(keys, what)| (keys.to_owned(), what.to_owned()))
                    .to_vec(),
            }),
        );
        host::set_input_text(GHOST_INPUT, "");
        host::set_timer(30, "tile-focus-ghost");
        host::set_timer(250, "tile-focus-ghost:again");
    }

    /// What Enter would do with the ghost where it is, worked out afresh
    /// from the untouched `root` each time, so going round in circles can't
    /// drift: the tree with the new pane in the ghost's spot (or the moving
    /// pane moved there). It's what's drawn while choosing, and what Enter
    /// commits. `None` without a ghost, or when its spot is gone.
    fn chosen(&self) -> Option<Chosen> {
        self.chosen_at(self.ghost?)
    }

    /// [`Tiling::chosen`], with the ghost at `spot`.
    fn chosen_at(&self, spot: Spot) -> Option<Chosen> {
        let mut tree = self.root.clone();
        let mut next_id = self.next_id;
        if let Some(pane) = self.moving {
            // Beside itself is where it is already: nothing moves.
            let moved = !matches!(spot, Spot::Beside { target, .. } if target == pane || self.root.pane(target).is_none())
                && tree.take(pane).is_some_and(|p| spot.apply(&mut tree, p, &mut next_id));
            if !moved {
                (tree, next_id) = (self.root.clone(), self.next_id);
            }
            return Some(Chosen { tree, next_id, pane, changed: moved });
        }
        let pane = next_id;
        next_id += 1;
        spot.apply(&mut tree, Pane::new(pane, &self.ghost_shows), &mut next_id)
            .then_some(Chosen { tree, next_id, pane, changed: true })
    }

    /// Give up on the ghost and everything that goes with it (the pane it
    /// moves, its last step, what it shows). Returns whether there was one.
    fn drop_ghost(&mut self) -> bool {
        self.moving = None;
        self.stepped = None;
        self.ghost_shows.clear();
        self.ghost.take().is_some()
    }

    /// Whether `spot` is the moving pane's own place, where Enter changes
    /// nothing: beside itself.
    fn is_home(&self, spot: Spot) -> bool {
        matches!(spot, Spot::Beside { target, .. } if self.moving == Some(target))
    }

    /// Whether moving the pane to `spot` would leave the panes arranged as
    /// they are (the same splits, the same way, in the same order, only
    /// sized differently), like the half of a neighbour right next to it.
    /// The arrows skip those: the pane's own place stands for them.
    fn leaves_it_as_it_was(&self, spot: Spot) -> bool {
        self.moving.is_some()
            && !self.is_home(spot)
            && self.chosen_at(spot).is_some_and(|c| c.tree.arrangement() == self.root.arrangement())
    }

    /// Where `spot` would put a pane, as [x0, y0, x1, y1] in a unit square,
    /// given where the panes are (`rects`): half of the pane it's beside, or
    /// a strip along the window's edge.
    fn spot_rect(rects: &[(u32, [f32; 4])], spot: Spot) -> Option<[f32; 4]> {
        Some(match spot {
            Spot::Beside { target, axis, before } => {
                let r = rects.iter().find(|(id, _)| *id == target)?.1;
                match (axis, before) {
                    (Axis::Horizontal, true) => [r[0], r[1], (r[0] + r[2]) / 2., r[3]],
                    (Axis::Horizontal, false) => [(r[0] + r[2]) / 2., r[1], r[2], r[3]],
                    (Axis::Vertical, true) => [r[0], r[1], r[2], (r[1] + r[3]) / 2.],
                    (Axis::Vertical, false) => [r[0], (r[1] + r[3]) / 2., r[2], r[3]],
                }
            }
            Spot::Edge { axis, before, share } => match (axis, before) {
                (Axis::Horizontal, true) => [0., 0., share, 1.],
                (Axis::Horizontal, false) => [1. - share, 0., 1., 1.],
                (Axis::Vertical, true) => [0., 0., 1., share],
                (Axis::Vertical, false) => [0., 1. - share, 1., 1.],
            },
        })
    }

    /// Move the ghost one step in `dir`. It can go to either half of any
    /// pane (where splitting it would put the new one) or out along the
    /// window's edges; it goes to the nearest of those in `dir`, preferring
    /// ones in line with it. ← → go to left and right halves, ↑ ↓ to top and
    /// bottom ones: so from right of a pane, ↓ goes to its bottom half, and
    /// ↓ again out to span the bottom. At an edge with nothing further, it
    /// spans that edge. The real panes never change on the way. Returns whether
    /// it moved.
    fn move_ghost(&mut self, dir: Dir) -> bool {
        let Some(spot) = self.ghost else { return false };
        // Straight back the way it came: geometry alone can't promise
        // that (out from an edge, say), and it's how to get back to where
        // a moving pane started.
        let next = match self.stepped {
            Some((went, from, to)) if went == dir.opposite() && to == spot => Some(from),
            _ => self.next_spot(spot, dir),
        };
        let Some(next) = next else { return false };
        self.ghost = Some(next);
        self.stepped = Some((dir, spot, next));
        true
    }

    /// Where the ghost goes from `spot` by geometry: see
    /// [`Tiling::move_ghost`].
    fn next_spot(&self, spot: Spot, dir: Dir) -> Option<Spot> {
        const EPS: f32 = 1e-3;
        let rects = self.root.rects();
        let (axis, before) = dir.axis();
        // Either half of a moving pane is its own place; going from there,
        // start from the half facing the way it goes.
        let home = self.is_home(spot);
        let from = match spot {
            Spot::Beside { target, .. } if home => Spot::Beside { target, axis, before },
            _ => spot,
        };
        let r = Self::spot_rect(&rects, from)?;
        // Along an edge already: nowhere further to go that way.
        if let Spot::Edge { axis: a, before: b, .. } = spot
            && (a, b) == (axis, before)
        {
            return None;
        }
        let centre = |r: [f32; 4]| ((r[0] + r[2]) / 2., (r[1] + r[3]) / 2.);
        let (mut cx, mut cy) = centre(r);
        // Coming back in from an edge, start from the edge itself, so the
        // halves next to it count as ahead.
        if let Spot::Edge { axis: a, before: b, .. } = spot
            && a == axis
            && b != before
        {
            match dir {
                Dir::Left => cx = 1.,
                Dir::Right => cx = 0.,
                Dir::Up => cy = 1.,
                Dir::Down => cy = 0.,
            }
        }
        let mut best: Option<(f32, Spot)> = None;
        for &(id, _) in &rects {
            for side in [true, false] {
                let candidate = Spot::Beside { target: id, axis, before: side };
                // A moving pane's halves are both where it is: no step
                // from one to the other. Nor to a spot that would put it
                // back as it was by another way: its own place stands for those.
                if (home && self.is_home(candidate)) || self.leaves_it_as_it_was(candidate) {
                    continue;
                }
                let Some(c) = Self::spot_rect(&rects, candidate) else { continue };
                let (x, y) = centre(c);
                let (ahead, aside) = match dir {
                    Dir::Left => (cx - x, (y - cy).abs()),
                    Dir::Right => (x - cx, (y - cy).abs()),
                    Dir::Up => (cy - y, (x - cx).abs()),
                    Dir::Down => (y - cy, (x - cx).abs()),
                };
                let score = ahead + 2. * aside;
                // Ties go to the first (topmost or leftmost) pane.
                if candidate != spot && ahead > EPS && best.is_none_or(|(b, _)| score < b - EPS) {
                    best = Some((score, candidate));
                }
            }
        }
        let next = match best {
            Some((_, next)) => next,
            None => {
                // Nothing further: out to span the window's edge, if it
                // touches it and doesn't span it already.
                let touches = match dir {
                    Dir::Left => r[0] < EPS,
                    Dir::Right => r[2] > 1. - EPS,
                    Dir::Up => r[1] < EPS,
                    Dir::Down => r[3] > 1. - EPS,
                };
                let extent = match axis {
                    Axis::Horizontal => r[2] - r[0],
                    Axis::Vertical => r[3] - r[1],
                };
                let edge = Spot::Edge { axis, before, share: extent.clamp(0.2, 0.5) };
                let same = Self::spot_rect(&rects, edge)
                    .is_some_and(|e| e.iter().zip(r).all(|(a, b)| (a - b).abs() < EPS));
                if !touches || same || edge == spot || self.leaves_it_as_it_was(edge) {
                    return None;
                }
                edge
            }
        };
        Some(next)
    }

    /// Enter: a new pane where the ghost is, showing what the ghost was for
    /// (empty for ⌘P). Returns the pane, if there was a ghost.
    /// For a move, the pane keeps its id, what it shows and its history: its
    /// old place closes as if it had been closed; beside itself, nothing
    /// moves (and this returns `None`). Exactly what was drawn while
    /// choosing ([`Tiling::chosen`]).
    fn place_ghost(&mut self) -> Option<u32> {
        let chosen = self.chosen();
        let moving = self.moving;
        self.drop_ghost();
        let Chosen { tree, next_id, pane, changed } = chosen?;
        if !changed {
            return None;
        }
        let before = self.shape();
        (self.root, self.next_id) = (tree, next_id);
        if moving.is_none() {
            // A new pane: closing it straight away puts the sizes back.
            self.added = Some(Added { pane, before, after: self.shape() });
        }
        self.focus(pane);
        Some(pane)
    }

    /// The ghost's keys: arrows move it, Enter puts it there, Escape forgets
    /// it. Returns whether the tree changed.
    fn ghost_key(&mut self, key: &str) -> bool {
        if let Some(dir) = Dir::from_key(key) {
            self.move_ghost(dir);
            return false;
        }
        match key {
            "enter" => {
                let shows = self.ghost_shows.clone();
                if self.moving.is_some() {
                    // Moved or not, the keyboard goes back to the pane.
                    let pane = self.moving;
                    let moved = self.place_ghost().is_some();
                    match pane {
                        Some(pane) if self.root.pane(pane).is_some_and(|p| p.show.is_empty()) => focus_soon(pane),
                        Some(pane) => focus_view_soon(pane),
                        None => {}
                    }
                    return moved;
                }
                match self.place_ghost() {
                    Some(id) if shows.is_empty() => self.start_picking(id),
                    Some(id) => {
                        // Shown like any `open`: a thread becomes the active one.
                        select_thread_of(&shows);
                        focus_view_soon(id);
                    }
                    None => return false,
                }
                true
            }
            "escape" => {
                if let Some(pane) = self.moving {
                    self.give_keyboard(pane);
                }
                self.drop_ghost();
                false
            }
            _ => false,
        }
    }

    fn close(&mut self, pane: u32) {
        let order = self.pane_ids();
        let undo = self.added.take().filter(|a| a.pane == pane && a.after == self.shape());
        if self.root.take(pane).is_some() {
            // A ghost moving this pane, or placed beside it, has nothing left
            // to stand on: give it up rather than leave it unseen but set.
            if self.moving == Some(pane) || matches!(self.ghost, Some(Spot::Beside { target, .. }) if target == pane) {
                self.drop_ghost();
            }
            if let Some(undo) = undo {
                self.restore_sizes(&undo.before);
            }
            self.recent.retain(|&id| id != pane);
            if self.focused == pane {
                // Focus the pane used before it, else the one before it in reading order.
                let ix = order.iter().position(|&id| id == pane).unwrap_or(0);
                let before = if ix > 0 { order[ix - 1] } else { order.get(1).copied().unwrap_or(0) };
                self.focused = self.recent.first().copied().unwrap_or(before);
            }
        }
    }

    fn drop_pane(&mut self, source: u32, target: u32, edge: DropEdge) {
        if source == target || self.root.pane(source).is_none() || self.root.pane(target).is_none() {
            return;
        }
        let (axis, before) = match edge {
            DropEdge::Center => {
                // Swap what the two panes show.
                let (Some(a), Some(b)) =
                    (self.root.pane(source).map(|p| p.show.clone()), self.root.pane(target).map(|p| p.show.clone()))
                else {
                    return;
                };
                for (id, show) in [(source, b), (target, a)] {
                    if let Some(pane) = self.root.pane_mut(id) {
                        pane.show = show;
                    }
                }
                self.focus(target);
                return;
            }
            DropEdge::Left => (Axis::Horizontal, true),
            DropEdge::Right => (Axis::Horizontal, false),
            DropEdge::Top => (Axis::Vertical, true),
            DropEdge::Bottom => (Axis::Vertical, false),
        };
        if let Some(pane) = self.root.take(source) {
            self.root.insert(target, pane, axis, before, &mut self.next_id);
            self.focus(source);
        }
    }

    /// Stop showing `reference` (a `close` request): close the panes that
    /// show it, but never the last one. Returns whether any closed.
    pub fn close_reference(&mut self, reference: &str) -> bool {
        let mut closed = false;
        for id in self.pane_ids() {
            closed |= self.close_tabs_showing(id, reference);
            if self.root.pane(id).is_some_and(|p| p.show == reference) && self.pane_count() > 1 {
                self.close(id);
                closed = true;
            }
        }
        closed
    }

    /// Close pane `pane`'s tabs that show `reference`, as long as one tab
    /// is left (closing the pane is the caller's call). Returns whether any
    /// closed.
    ///
    /// Quietly: the pane may be in a workspace that isn't on screen, so the
    /// tab that comes to the front doesn't become the active thread or take
    /// the keyboard.
    fn close_tabs_showing(&mut self, pane: u32, reference: &str) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        let mut closed = p.retain_hidden_tabs(|show| show != reference);
        if p.show == reference && p.tab_count() > 1 {
            let at = p.current_tab();
            closed |= p.close_tab(at);
        }
        closed
    }

    /// Thread `thread` was archived or deleted: close the panes showing it,
    /// as long as a pane other than the sidebar is left (the last one stays,
    /// and `fix_threads` points it at another thread). Returns whether any
    /// closed.
    pub fn close_thread(&mut self, thread: &str) -> bool {
        let reference = Ref::thread(thread).as_string();
        let mut closed = false;
        for id in self.pane_ids() {
            closed |= self.close_tabs_showing(id, &reference);
            let others = self
                .pane_ids()
                .into_iter()
                .filter(|&o| o != id && self.root.pane(o).is_some_and(|p| p.show != SIDEBAR))
                .count();
            if others > 0 && self.root.pane(id).is_some_and(|p| p.show == reference) {
                self.close(id);
                closed = true;
            }
        }
        closed
    }

    /// The thread the pane commands act on shows, if it shows one.
    pub fn command_thread(&self) -> Option<String> {
        let show = &self.root.pane(self.command_pane())?.show;
        show.strip_prefix("thread:").filter(|t| !t.is_empty()).map(str::to_owned)
    }

    /// Whether a pane shows thread `thread`.
    pub fn shows_thread(&self, thread: &str) -> bool {
        self.showing(&Ref::thread(thread).as_string()).is_some()
    }

    /// ⌘B: hide the sidebar pane, or bring it back on the left at the width
    /// it had.
    pub fn toggle_sidebar(&mut self) {
        if let Some(id) = self.showing(SIDEBAR) {
            if self.pane_count() > 1 {
                self.sidebar_share = self.root.extent(id).map(|(w, _)| w);
                self.close(id);
            }
            return;
        }
        self.dock_sidebar();
    }

    /// The sidebar's width share, if it's shown as the leftmost column.
    pub fn sidebar_width(&self) -> Option<f32> {
        let id = self.showing(SIDEBAR)?;
        self.root.extent(id).map(|(w, _)| w)
    }

    /// Make the sidebar look like another workspace's (the sidebar is
    /// shared): hidden if `share` is none, else shown at that width share.
    pub fn match_sidebar(&mut self, share: Option<f32>) {
        match (self.showing(SIDEBAR), share) {
            (Some(id), None) => {
                if self.pane_count() > 1 {
                    self.sidebar_share = self.root.extent(id).map(|(w, _)| w);
                    self.close(id);
                }
            }
            (None, Some(share)) => {
                self.sidebar_share = Some(share);
                self.dock_sidebar();
            }
            (Some(id), Some(share)) => {
                // Docked on the left of the root: take its width.
                if let Tile::Split { axis: Axis::Horizontal, sizes, children, .. } = &mut self.root
                    && matches!(children.first(), Some(Tile::Pane(p)) if p.id == id)
                    && (sizes[0] - share).abs() > 1e-3
                    && share > 0.05
                    && share < 0.6
                {
                    let rest: f32 = sizes[1..].iter().sum();
                    let scale = if rest > 0. { (1. - share) / rest } else { 0. };
                    for size in &mut sizes[1..] {
                        *size *= scale;
                    }
                    sizes[0] = share;
                }
            }
            (None, None) => {}
        }
        self.added = None;
    }

    /// What every pane's tabs show (empty ones and the sidebar left out).
    pub fn references(&self) -> Vec<String> {
        self.collect_references(false)
    }

    /// What the tabs behind others show: not on screen, though their
    /// workspace is.
    pub fn hidden_references(&self) -> Vec<String> {
        self.collect_references(true)
    }

    fn collect_references(&self, hidden_only: bool) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            for (ix, show) in p.tab_shows().into_iter().enumerate() {
                if (hidden_only && ix == p.current_tab())
                    || show.is_empty()
                    || show == "thread:"
                    || show == SIDEBAR
                    || out.iter().any(|r| r == show)
                {
                    continue;
                }
                out.push(show.to_owned());
            }
        }
        out
    }

    /// Whether a pane's tab shows `reference` (shown or behind another).
    pub fn shows(&self, reference: &str) -> bool {
        self.showing(reference).is_some() || self.hidden_tab_showing(reference).is_some()
    }

    /// Focus the pane showing `reference` (bringing its tab to the front)
    /// and give it the keyboard, once it's drawn (its workspace was just
    /// switched to). Returns whether a pane shows it.
    pub fn reveal(&mut self, reference: &str) -> bool {
        let Some(id) = self.bring_forward(reference) else { return false };
        focus_view_soon(id);
        true
    }

    /// Focus the pane showing `reference`, bringing its tab to the front.
    /// Returns the pane, if one shows it.
    fn bring_forward(&mut self, reference: &str) -> Option<u32> {
        let id = self.showing(reference).or_else(|| self.reveal_hidden_tab(reference))?;
        self.focus(id);
        Some(id)
    }

    /// What the pane commands act on shows: a workspace tab's title when it
    /// has no name.
    pub fn command_reference(&self) -> &str {
        self.root.pane(self.command_pane()).map_or("", |p| p.show.as_str())
    }

    /// Give the keyboard back to the focused pane once it's drawn (its
    /// workspace was just switched to): what it shows, or its picker.
    pub fn refocus_soon(&mut self) {
        let pane = self.command_pane();
        self.focus(pane);
        match self.root.pane(pane) {
            Some(p) if p.show.is_empty() => self.start_picking(pane),
            Some(_) => focus_view_soon(pane),
            None => {}
        }
    }

    /// Its workspace is being left: give up on a ghost being placed, and
    /// close menus and pickers.
    pub fn settle(&mut self) {
        self.drop_ghost();
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
    }

    /// The workspace was tagged with a project: if the pane commands act on
    /// shows nothing yet, start a thread there.
    pub fn new_thread_if_empty(&mut self) {
        let pane = self.command_pane();
        if self.root.pane(pane).is_some_and(|p| p.show.is_empty()) {
            self.new_thread_in(pane);
        }
    }

    /// A pane is waiting for the next thread to become active (⌘⇧N, a
    /// picker's New thread).
    pub fn awaits_thread(&self) -> bool {
        self.awaiting_thread.is_some()
    }

    /// Put the sidebar back on the left, at the width it had.
    fn dock_sidebar(&mut self) {
        let pane = Pane::new(self.next_id, SIDEBAR);
        self.next_id += 1;
        let share = self.sidebar_share.filter(|s| *s > 0.05 && *s < 0.6).unwrap_or(SIDEBAR_SHARE);
        self.add(pane, |root, pane, next_id| {
            dock(root, pane, Axis::Horizontal, true, share, next_id);
            true
        });
    }

    /// Handle a tiling event. Returns whether the tree changed (and so needs saving).
    pub fn handle(&mut self, event: &UiEvent) -> bool {
        match event {
            UiEvent::SplitResized((id, sizes)) => {
                // Dragged in the preview, whose splits aren't `root`'s:
                // give up on the ghost and keep the panes as they were.
                if self.drop_ghost() {
                    return false;
                }
                let id = id.strip_prefix("tile-").and_then(|s| s.parse().ok());
                id.is_some_and(|id| self.root.set_sizes(id, sizes))
            }
            // A tab dragged along its strip.
            UiEvent::Dropped(drop) if drop.payload.starts_with("tab:") => {
                let (Some((from_pane, from)), Some((to_pane, to))) =
                    (pane_and_tab(&drop.payload, "tab:"), pane_and_tab(&drop.action, "tab-drop:"))
                else {
                    return false;
                };
                if from_pane != to_pane {
                    return false;
                }
                let to = drop_place(from, to, drop.edge);
                self.root.pane_mut(to_pane).is_some_and(|p| p.move_tab(from, to))
            }
            // Something dropped on a tab strip: a new tab showing it there.
            UiEvent::ReferenceDropped(drop) if drop.action.starts_with("tab-") => {
                if let Some((pane, ix)) = pane_and_tab(&drop.action, "tab-drop:") {
                    let after = matches!(drop.edge, DropEdge::Right | DropEdge::Bottom);
                    self.drop_tab(pane, &drop.payload, Some(ix + usize::from(after)))
                } else if let Some(pane) = drop.action.strip_prefix("tab-strip:").and_then(|s| s.parse().ok()) {
                    self.drop_tab(pane, &drop.payload, None)
                } else {
                    false
                }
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
            UiEvent::ReferenceDropped(drop) => {
                let target = drop.action.strip_prefix("tile-drop:").and_then(|s| s.parse::<u32>().ok());
                let changed = target.is_some_and(|target| self.drop_reference(&drop.payload, target, drop.edge));
                if changed
                    && let Some(thread) = drop.payload.strip_prefix("thread:")
                    && host::active_thread().as_deref() != Some(thread)
                {
                    host::select_thread(thread);
                }
                changed
            }
            UiEvent::Action(action) => self.action(action),
            UiEvent::InputChanged(state) => {
                if state.id == GHOST_INPUT {
                    // A ghost only moves: what's typed goes nowhere.
                    if !state.text.is_empty() {
                        host::set_input_text(GHOST_INPUT, "");
                    }
                } else if let Some(id) = picker_input(&state.id) {
                    self.query = Some((id, state.text.clone()));
                    self.picked = 0;
                    host::scroll_to_child(&picker_list_id(id), 0);
                }
                false
            }
            // A pane's picker field took the keyboard (a click, or the
            // field focused after a split): that pane is the one `open`
            // fills now. The host can't tell, as the field is in our own
            // view, and something may have focused another pane since the
            // split (closing ⌘K hands the keyboard back to where it was).
            UiEvent::InputFocus((id, true)) => picker_input(id).is_some_and(|pane| self.focus_picker(pane)),
            UiEvent::InputKey((state, key)) if state.id == GHOST_INPUT => self.ghost_key(key),
            UiEvent::InputKey((state, key)) => match picker_input(&state.id) {
                Some(id) => self.picker_key(id, key),
                None => false,
            },
            UiEvent::Timer(token) => {
                if let Some(generation) = token.strip_prefix("tile-flash:").and_then(|g| g.parse::<u32>().ok()) {
                    if self.flash.is_some_and(|f| f.generation == generation) {
                        self.flash = None;
                    }
                } else if token.starts_with("tile-focus-ghost") && self.ghost.is_some() {
                    host::focus_input(GHOST_INPUT);
                } else if let Some(id) = token.strip_prefix("tile-focus-view:").and_then(|s| s.split(':').next()?.parse::<u32>().ok()) {
                    if let Some(view) = self.pane_view(id) {
                        host::focus_view(view);
                    }
                } else if let Some(id) = token.strip_prefix("tile-focus:").and_then(|s| s.split(':').next()?.parse::<u32>().ok()) {
                    host::focus_input(&filter_id(id));
                }
                false
            }
            _ => false,
        }
    }

    // ---- The picker ---------------------------------------------------------------------

    /// Open pane `pane`'s picker with an empty query and its field focused
    /// (once it's drawn).
    fn start_picking(&mut self, pane: u32) {
        self.query = Some((pane, String::new()));
        self.picked = 0;
        host::set_input_text(&filter_id(pane), "");
        focus_soon(pane);
    }

    fn query_for(&self, pane: u32) -> &str {
        match &self.query {
            Some((id, q)) if *id == pane => q,
            _ => "",
        }
    }

    /// Show `reference` in `pane` (picked from its menu or picker).
    fn show_in(&mut self, pane: u32, reference: &str) -> bool {
        self.menu = None;
        self.query = None;
        match self.jump_from(pane, reference) {
            Jump::No => {}
            Jump::Here(id) => {
                focus_view_soon(id);
                select_thread_of(reference);
                return true;
            }
            Jump::Elsewhere { closed } => return closed,
        }
        self.focus(pane);
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.navigate(reference);
        select_thread_of(reference);
        true
    }

    /// `reference` was picked in `pane`'s picker: if another pane or tab
    /// shows it already, here or in another workspace, go there rather than
    /// show it twice. `pane`'s tab closes if it was opened only to pick (it
    /// shows nothing), and so does the pane if that was its only tab.
    fn jump_from(&mut self, pane: u32, reference: &str) -> Jump {
        let here = self.root.pane(pane).is_some_and(|p| p.show == reference);
        let elsewhere = self.elsewhere.iter().any(|r| r == reference);
        if here || !(self.shows(reference) || elsewhere) {
            return Jump::No;
        }
        let closed = self.close_if_empty(pane);
        match self.bring_forward(reference) {
            Some(id) => Jump::Here(id),
            None => {
                // The workspaces take it from here.
                self.jump = Some(reference.to_owned());
                Jump::Elsewhere { closed }
            }
        }
    }

    /// Close `pane`'s shown tab if it shows nothing (it was opened to pick
    /// something), or the pane if that's its only tab and another pane is
    /// left. Returns whether anything closed.
    fn close_if_empty(&mut self, pane: u32) -> bool {
        let pane_count = self.pane_count();
        let Some(p) = self.root.pane_mut(pane).filter(|p| p.show.is_empty()) else { return false };
        if p.tab_count() > 1 {
            let at = p.current_tab();
            return p.close_tab(at);
        }
        if pane_count < 2 {
            return false;
        }
        self.close(pane);
        true
    }

    /// What a picker picked that another workspace shows, for the
    /// workspaces to go to (see [`Tiling::elsewhere`]).
    pub fn take_jump(&mut self) -> Option<String> {
        self.jump.take()
    }

    /// What this tree's panes and tabs show, and the other workspaces'
    /// (`elsewhere`): a picker leaves these out of Active and Recent.
    fn open_references(&self) -> Vec<String> {
        let mut out = self.elsewhere.clone();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            for show in p.tab_shows() {
                if !show.is_empty() && show != "thread:" && !out.iter().any(|r| r == show) {
                    out.push(show.to_owned());
                }
            }
        }
        out
    }

    /// A new thread in `pane` (its picker's "New thread"), in the
    /// workspace's project, else the active thread's. It arrives as the
    /// active thread (`thread_activated`).
    fn new_thread_in(&mut self, pane: u32) -> bool {
        self.menu = None;
        self.query = None;
        self.focus(pane);
        let cwd = self.project.clone().or_else(|| host::active_thread().as_deref().and_then(host::thread).map(|t| t.cwd));
        self.awaiting_thread = Some(pane);
        host::new_pane_thread(cwd.as_deref());
        false
    }

    /// ↑/↓ move the highlight, Enter shows it, Escape gives up.
    fn picker_key(&mut self, pane: u32, key: &str) -> bool {
        let catalog = with_files(host::catalog(), self.query_for(pane));
        let (recent, active, live, open) = (host::recent(), active_ref(), live_now(), self.open_references());
        let ranking = Ranking { recent: &recent, active: active.as_deref(), live: &live, open: &open };
        let rows = picker_items(&catalog, self.query_for(pane), &ranking);
        match key {
            "up" | "down" => {
                self.picked = match key {
                    "up" => self.picked.saturating_sub(1),
                    _ => (self.picked + 1).min(rows.len().saturating_sub(1)),
                };
                let searching = !self.query_for(pane).trim().is_empty();
                host::scroll_to_child(&picker_list_id(pane), picker_row(&rows, self.picked, searching));
            }
            "enter" => match rows.get(self.picked).map(|r| r.pick) {
                Some(Pick::NewThread) => return self.new_thread_in(pane),
                Some(Pick::Item(item)) => {
                    let reference = item.entry.reference.clone();
                    return self.show_in(pane, &reference);
                }
                None => {}
            },
            "escape" => {
                let closed_menu = self.menu.take() == Some(pane);
                self.query = None;
                // The title menu's field had the keyboard: give it back to
                // what the pane shows.
                if closed_menu {
                    self.give_keyboard(pane);
                }
            }
            _ => {}
        }
        false
    }

    /// Something dragged in from a plugin (a thread from the sidebar, a
    /// terminal tab, a file): on a pane's center it replaces what the pane
    /// shows, on an edge it gets a new pane there.
    fn drop_reference(&mut self, reference: &str, target: u32, edge: DropEdge) -> bool {
        if Ref::parse(reference).is_none() || self.root.pane(target).is_none() {
            return false;
        }
        let (axis, before) = match edge {
            DropEdge::Center => {
                if let Some(pane) = self.root.pane_mut(target) {
                    pane.navigate(reference);
                }
                self.focus(target);
                return true;
            }
            DropEdge::Left => (Axis::Horizontal, true),
            DropEdge::Right => (Axis::Horizontal, false),
            DropEdge::Top => (Axis::Vertical, true),
            DropEdge::Bottom => (Axis::Vertical, false),
        };
        let pane = Pane::new(self.next_id, reference);
        self.next_id += 1;
        let id = pane.id;
        if self.add_beside(target, pane, axis, before) {
            self.focus(id);
        }
        true
    }

    fn action(&mut self, action: &str) -> bool {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        let (pane, rest) = arg.split_once(':').unwrap_or((arg, ""));
        let pane: Option<u32> = pane.parse().ok();
        match (name, pane) {
            ("tile-close-menu", _) => {
                if let Some(menu) = self.menu.take()
                    && self.query.as_ref().is_some_and(|(id, _)| *id == menu)
                {
                    self.query = None;
                }
                false
            }
            ("tile-menu", Some(id)) => {
                self.menu = if self.menu == Some(id) { None } else { Some(id) };
                self.focus(id);
                if self.menu.is_some() {
                    self.start_picking(id);
                } else {
                    // Closed again: the keyboard goes back to the pane.
                    self.query = None;
                    self.give_keyboard(id);
                }
                false
            }
            // A click on a pane's header, off its buttons, grip and title.
            ("tile-focus-pane", Some(id)) => {
                let changed = self.focus_pane(id);
                self.give_keyboard(id);
                changed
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
            ("tile-close", Some(id)) => self.request_close(id),
            ("tile-close-cancel", _) => {
                self.confirm_close = None;
                false
            }
            ("tile-show", Some(id)) if !rest.is_empty() => self.show_in(id, rest),
            ("tile-new-thread", Some(id)) => self.new_thread_in(id),
            ("tab-go", Some(id)) => rest.parse().is_ok_and(|ix| self.show_tab(id, ix)),
            ("tab-close", Some(id)) => rest.parse().is_ok_and(|ix| self.close_tab(id, ix)),
            ("tab-new", Some(id)) => self.new_tab_in(id),
            ("tile-preset", Some(id)) => match Preset::from_command(rest) {
                Some(preset) => {
                    // Its conversation is the one in this pane.
                    self.focus(id);
                    self.apply_preset(preset);
                    true
                }
                None => false,
            },
            ("tile-equalize", _) => {
                self.menu = None;
                self.equalize()
            }
            _ => false,
        }
    }
}

// ---- Rendering ---------------------------------------------------------------------------

struct Ctx {
    /// Everything a pane can show (threads first, most recent first).
    catalog: Vec<CatalogItem>,
    /// Where the user went lately (`host::recent`) and the active thread
    /// (`thread:<id>`), which pickers list first. Fetched when a picker is
    /// drawn, not on every render.
    recent: OnceCell<Vec<String>>,
    active: OnceCell<Option<String>>,
    /// Threads being worked on (`util::live_threads`), also fetched when a
    /// picker is drawn.
    live: OnceCell<Vec<String>>,
    /// What the panes show, in every workspace (see
    /// [`Tiling::open_references`]).
    open: Vec<String>,
    panes: usize,
    focused: u32,
    /// The pane under the ghost's glass while choosing where it goes: the
    /// new one (drawn as the ghost alone) or the one being moved.
    ghost: Option<u32>,
    /// Each pane's width in px, as the window is now (none before the
    /// layout knows its own width).
    widths: Vec<(u32, f32)>,
}

impl Ctx {
    /// Whether pane `id` is too narrow for its split buttons: then its header
    /// keeps only the grip, the title (as much as fits) and ✕.
    fn cramped(&self, id: u32) -> bool {
        self.widths.iter().any(|(p, w)| *p == id && *w < CRAMPED_BELOW)
    }

    /// Whether pane `id` is so narrow that only ✕ fits in its header (the
    /// grip goes too; the pane still moves by keys and ⌘-drag from the
    /// sidebar).
    fn sliver(&self, id: u32) -> bool {
        self.widths.iter().any(|(p, w)| *p == id && *w < SLIVER_BELOW)
    }

    fn recent(&self) -> &[String] {
        self.recent.get_or_init(host::recent)
    }

    fn active(&self) -> Option<&str> {
        self.active.get_or_init(active_ref).as_deref()
    }

    /// What a picker ranks by.
    fn ranking(&self) -> Ranking<'_> {
        Ranking { recent: self.recent(), active: self.active(), live: self.live.get_or_init(live_now), open: &self.open }
    }

    fn title(&self, reference: &str) -> String {
        title_of(&self.catalog, reference)
    }
}

/// What a pane showing `reference` is called: its catalog title, else
/// something readable from the reference (never a bare id like "term-2").
pub fn title_of(catalog: &[CatalogItem], reference: &str) -> String {
    if reference.is_empty() {
        return "New pane".into();
    }
    if let Some(item) = catalog.iter().find(|i| i.entry.reference == reference) {
        return item.entry.title.clone();
    }
    let Some(r) = Ref::parse(reference) else { return reference.to_owned() };
    let last = || r.id.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&r.id).to_owned();
    match r.kind.as_str() {
        Ref::FILE | Ref::PANEL => last(),
        Ref::TERMINAL => "Terminal".into(),
        Ref::THREAD => "Conversation".into(),
        // A plugin's own kind ("me.todo"): its last part.
        kind => kind.rsplit('.').next().unwrap_or(kind).to_owned(),
    }
}

impl Tiling {
    /// The layout, `width` px wide (0 until it's known). `titlebar`: its
    /// top row doubles as the window's title bar (nothing is drawn above it).
    pub fn render(&self, width: f32, titlebar: bool) -> El {
        // The accent marks where ⌘D and ⌘W go.
        let mut cx = Ctx {
            catalog: host::catalog(),
            recent: OnceCell::new(),
            active: OnceCell::new(),
            live: OnceCell::new(),
            open: self.open_references(),
            panes: self.pane_count(),
            focused: self.command_pane(),
            ghost: None,
            widths: Vec::new(),
        };
        // Choosing where a pane goes: the panes as Enter would leave them,
        // with the ghost's glass on that pane.
        let chosen = self.chosen();
        let tree = match &chosen {
            Some(chosen) => {
                cx.ghost = Some(chosen.pane);
                &chosen.tree
            }
            None => &self.root,
        };
        if width > 0. {
            cx.widths = tree.rects().into_iter().map(|(id, [x0, _, x1, _])| (id, (x1 - x0) * width)).collect();
        }
        div().size_full().relative().child(self.tile(tree, titlebar, true, &cx))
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
                    let el = self.tile(child, top, left, cx);
                    // The boundary a resize key just moved: an accent line
                    // along the start of the tile after it.
                    match self.flash {
                        Some(f) if f.split == *id && f.boundary + 1 == ix => {
                            let line = match axis {
                                Axis::Horizontal => div().w(2.).h_full(),
                                Axis::Vertical => div().h(2.).w_full(),
                            };
                            div()
                                .size_full()
                                .relative()
                                .child(el)
                                .child(line.absolute().top(0.).left(0.).bg("accent"))
                        }
                        _ => el,
                    }
                })),
        }
    }

    fn pane(&self, pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let ghost = cx.ghost == Some(id);
        if ghost && self.moving.is_none() {
            // The new pane: only the ghost until Enter.
            return Self::ghost().size_full();
        }
        let sidebarish = pane.show == SIDEBAR;
        div()
            .size_full()
            .flex_col()
            .relative()
            .when(sidebarish, |d| d.bg("sidebar-bg"))
            .drop_target(action("tile-drop", id))
            .reference_drop_target(action("tile-drop", id))
            // With tabs, their strip is the top row (the title bar's, in the
            // top row of panes) and the header sits under it.
            .when(pane.tab_count() > 1, |d| d.child(Self::tab_strip(pane, top, left, cx)))
            .child(self.header(pane, top && pane.tab_count() < 2, left, cx))
            .child(if pane.show.is_empty() {
                self.empty_pane(pane, cx)
            } else {
                div().flex_1().min_h_0().child(mount(pane.show.as_str(), slot_of(pane), "{}"))
            })
            // The pane being moved, in its new place under the glass.
            .when(ghost, |d| d.child(div().absolute().inset(0.).child(Self::ghost().size_full())))
    }

    /// A pane's tabs: click one to show it, drag to reorder, drop something
    /// on the strip for a new tab. Tabs behind others say what's going on
    /// in them.
    fn tab_strip(pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let height = if top { TITLEBAR_H } else { TAB_STRIP_H };
        let mut strip = div()
            .h(height)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .pl(if top && left { TRAFFIC_LIGHTS_W } else { 6. })
            .pr(6.)
            .bg("sidebar-bg")
            .border_b(1.)
            .border_color("border")
            .overflow_hidden()
            .when(top, |d| d.window_drag())
            .reference_drop_target(action("tab-strip", id));
        for (ix, show) in pane.tab_shows().into_iter().enumerate() {
            let current = ix == pane.current_tab();
            let title = cx.title(show);
            let status = if current {
                None
            } else {
                cx.catalog.iter().find(|i| i.entry.reference == show).and_then(|i| i.entry.status.clone())
            };
            strip = strip.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .h(24.)
                    .pl(10.)
                    .pr(3.)
                    .min_w(48.)
                    .max_w(MAX_TAB_W)
                    .shrink(1.)
                    .rounded(6.)
                    .text_sm()
                    // Every tab has the border, so the current one's doesn't
                    // make it wider; only the current one shows it.
                    .border_1()
                    .when(current, |d| d.bg("surface-raised").border_color("border").text_color("text"))
                    .when(!current, |d| {
                        d.border_color(faded("border", 0.))
                            .text_color("text-muted")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                    })
                    .tooltip(title.clone())
                    .on_click(format!("tab-go:{id}:{ix}"))
                    .draggable(format!("tab:{id}:{ix}"))
                    .drop_target(format!("tab-drop:{id}:{ix}"))
                    .reference_drop_target(format!("tab-drop:{id}:{ix}"))
                    .when_some(status.filter(|s| s.kind != StatusKind::Info), |d, status| {
                        d.child(div().text_color(status_color(status.kind)).child(status_mark(&status)))
                    })
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(
                        div()
                            .flex_none()
                            .size(16.)
                            .rounded(4.)
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .text_color("text-faint")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                            .tooltip("Close tab")
                            .on_click(format!("tab-close:{id}:{ix}"))
                            .child(icon("x").size(10.)),
                    ),
            );
        }
        strip.child(
            div()
                .flex_none()
                .size(22.)
                .rounded(5.)
                .flex_row()
                .items_center()
                .justify_center()
                .text_color("text-faint")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .tooltip("New tab  ⌘T")
                .on_click(action("tab-new", id))
                .child(icon("plus").size(12.)),
        )
    }

    /// A pane that shows nothing yet: the picker, in place, as tall as the
    /// pane.
    fn empty_pane(&self, pane: &Pane, cx: &Ctx) -> El {
        div()
            .flex_1()
            .min_h_0()
            .flex_col()
            .items_center()
            .pt(28.)
            .pb(12.)
            .px(16.)
            .child(
                div()
                    .w_full()
                    .max_w(680.)
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .gap(8.)
                    .child(text("What should this pane show?").text_sm().medium().text_color("text-muted"))
                    .child(self.picker(pane, cx, true)),
            )
    }

    /// ⌘P's ghost: a pane of frosted glass where the new pane would go. The
    /// host blurs the app behind it and draws the key legend on top (see
    /// `new_pane`); this draws the tint, which shows through the frost as a
    /// hue, and a field nobody sees that takes the keys.
    fn ghost() -> El {
        // Inset a little, so it floats over the panes rather than replacing them.
        div().p(6.).child(
            div()
                .id(GHOST_GLASS)
                .relative()
                .size_full()
                .rounded(GHOST_RADIUS)
                .bg(faded("accent", 0.16))
                .child(
                    div().size(0.).overflow_hidden().opacity(0.).child(
                        text_input(GHOST_INPUT, "")
                            .max_lines(1)
                            .intercept(&["up", "down", "left", "right", "enter", "escape"]),
                    ),
                ),
        )
    }

    /// The searchable list of everything a pane can show: a filter field,
    /// "New thread", then what you were in lately (the active thread first),
    /// panels, what plugins list and the other conversations, or the best
    /// matches for what's typed. `fill`: it's the empty pane's, as tall as
    /// the pane (else it's in a menu).
    fn picker(&self, pane: &Pane, cx: &Ctx, fill: bool) -> El {
        let id = pane.id;
        let query = self.query_for(id);
        let catalog = with_files(cx.catalog.clone(), query);
        let rows = picker_items(&catalog, query, &cx.ranking());
        let searching = !query.trim().is_empty();
        let mut list = div()
            .id(picker_list_id(id))
            .flex_col()
            .scroll_y()
            .when(fill, |d| d.flex_1().min_h_0())
            .when(!fill, |d| d.max_h(360.));
        let mut section = None;
        for (ix, row) in rows.iter().enumerate() {
            if !searching && section != Some(row.section) {
                section = Some(row.section);
                if let Some(heading) = row.section.heading() {
                    list = list.child(
                        div().px(10.).pt(8.).pb(2.).text_xs().medium().text_color("text-faint").child(heading),
                    );
                }
            }
            let picked = self.query.as_ref().is_some_and(|(q, _)| *q == id) && ix == self.picked;
            let (icon_name, title, detail, status, current, click) = match row.pick {
                Pick::NewThread => {
                    ("plus", "New thread".to_owned(), String::new(), None, false, action("tile-new-thread", id))
                }
                Pick::Item(item) => (
                    item.entry.icon.as_deref().unwrap_or("layout"),
                    item.entry.title.clone(),
                    item.entry.detail.clone().unwrap_or_default(),
                    item.entry.status.as_ref(),
                    pane.show == item.entry.reference,
                    format!("tile-show:{id}:{}", item.entry.reference),
                ),
            };
            list = list.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .when(picked, |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .on_click(click)
                    .child(icon(icon_name).size(13.).flex_none().text_color(if current { "accent" } else { "text-faint" }))
                    .child(div().min_w_0().truncate().text_color("text").child(title))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color("text-faint").child(detail))
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(5.)
                                .text_xs()
                                .text_color(status_color(status.kind))
                                .child(status_mark(status))
                                .when(fill, |d| d.child(status.label.clone())),
                        )
                    }),
            );
        }
        if rows.is_empty() {
            list = list.child(div().px(10.).py(6.).text_sm().text_color("text-faint").child("Nothing matches"));
        }
        div()
            .flex_col()
            .gap(4.)
            .when(fill, |d| d.flex_1().min_h_0())
            .child(
                div()
                    .px(8.)
                    .py(5.)
                    .rounded(6.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .text_sm()
                    .child(
                        text_input(filter_id(id), "Search conversations, panels, terminals, files…")
                            .max_lines(1)
                            .intercept(&["up", "down", "enter", "escape"]),
                    ),
            )
            .child(list)
    }

    fn header(&self, pane: &Pane, top: bool, left: bool, cx: &Ctx) -> El {
        let id = pane.id;
        let height = if top { TITLEBAR_H } else { PANE_HEADER_H };
        let focused = cx.panes > 1 && cx.focused == id;
        let thread = pane.show.strip_prefix("thread:");
        let title = match thread {
            // A conversation's header: title, status, model…
            // In a narrow pane it may add a second line under this one (`line`
            // is this one's height): the row grows to fit.
            Some(thread) => div().flex_1().min_w_0().min_h(height).flex_row().items_center().overflow_hidden().child(mount(
                Ref::panel(HEADER),
                format!("pane-{id}/header"),
                if thread.is_empty() {
                    "{}".to_owned()
                } else {
                    props(&[("thread", thread), ("line", &height.to_string())])
                },
            )),
            // The sidebar says what it is; a title would only repeat "Threads".
            None if pane.show == SIDEBAR => div().flex_1(),
            // Click the title to change what the pane shows.
            None => div()
                .flex_1()
                .min_w_0()
                .h(height)
                .relative()
                .flex_row()
                .items_center()
                .child(
                    div()
                        .min_w_0()
                        .text_sm()
                        .medium()
                        .text_color("text-muted")
                        .truncate()
                        .cursor(CursorStyle::Pointer)
                        .hover(|s| s.text_color("text"))
                        .tooltip("Change what this pane shows")
                        .on_click(action("tile-menu", id))
                        .child(cx.title(&pane.show)),
                )
                .when(self.menu == Some(id), |d| d.child(self.menu(pane, cx))),
        };
        // Everything sits on the first line, `height` tall (beside the
        // traffic lights in the top row); a conversation's header may add a
        // second line under it.
        let first_line = |el: El| div().h(height).flex_none().flex_row().items_center().child(el);
        let sliver = cx.sliver(id);
        let row = div()
            .min_h(height)
            .flex_none()
            .flex_row()
            .items_start()
            .gap(2.)
            .pl(if top && left { TRAFFIC_LIGHTS_W } else if sliver { 2. } else { 6. })
            .pr(if sliver { 2. } else { 8. })
            .border_b(1.)
            .border_color(if focused { "accent" } else { "border" })
            .when(top, |d| d.window_drag())
            .when(!sliver, |d| d.child(first_line(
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
            )))
            .child(title)
            // Always shown: appearing on hover squeezed the header, so
            // everything in it (the session details button…) jumped about.
            .child(first_line(self.tools(pane, cx)));
        // A click anywhere else on the header focuses the pane (a
        // conversation's header is a view in the pane, so the host already
        // says so: `focus_view`). The buttons, grip and title stop the press
        // before it gets here. It's on a node around the row, not the row: the
        // host stops a clicked node's press, which would keep the row's
        // window drag from starting; this way the drag sees it first.
        match thread {
            Some(_) => row,
            None => div().flex_none().on_click(action("tile-focus-pane", id)).child(row),
        }
    }

    fn tools(&self, pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        // Fixed panels (the sidebar…) are often narrow and rarely split: their
        // split buttons are in the menu their title opens, so the header fits.
        let splits = !pane.is_fixed() && !cx.cramped(id);
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(2.)
            .when(splits, |d| {
                d.child(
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
            })
            .when(cx.panes > 1, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(icon_button("x").tooltip("Close pane (⌘W)").on_click(action("tile-close", id)))
                        .when(self.confirm_close == Some(id), |d| d.child(Self::confirm_card(pane, cx))),
                )
            })
    }

    /// "Close this pane?" when something runs in it.
    fn confirm_card(pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        // ⌘W closes a pane's shown tab while it has several.
        let tab = pane.tab_count() > 1;
        overlay(OverlayAnchor::BelowRight)
            .on_click_outside("tile-close-cancel")
            .id(format!("tile-confirm-{id}"))
            .mt(4.)
            .w(280.)
            .p(12.)
            .rounded(10.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .flex_col()
            .gap(10.)
            .child(text(if tab { "Close this tab?" } else { "Close this pane?" }).text_sm().medium().text_color("text"))
            .child(text(confirm_text(&pane.show, &cx.title(&pane.show), tab)).text_xs().text_color("text-muted"))
            .child(
                div()
                    .flex_row()
                    .justify_end()
                    .gap(6.)
                    .child(ghost_button("Cancel").on_click("tile-close-cancel"))
                    .child(primary_button(if tab { "Close tab  ⌘W" } else { "Close pane  ⌘W" }).on_click(action("tile-close", id))),
            )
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
        // Under the title that opens it.
        let mut menu = overlay(OverlayAnchor::BelowLeft)
            .on_click_outside("tile-close-menu")
            .id(format!("tile-menu-{id}"))
            .mt(4.)
            .w(360.)
            .p(4.)
            .rounded(10.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .flex_col();
        // An empty pane already shows the picker (one field per pane).
        if !pane.show.is_empty() {
            menu = menu.child(self.picker(pane, cx, false)).child(div().h(1.).my(4.).bg("border"));
        }
        menu = menu
            .child(item("Split right".into(), false, action("tile-split-right", id)))
            .child(item("Split down".into(), false, action("tile-split-down", id)));
        if cx.panes > 1 {
            menu = menu
                .child(div().h(1.).my(4.).bg("border"))
                .child(item("Close pane".into(), false, action("tile-close", id)));
        }
        // The presets and Equalize, as in ⌘K.
        menu = menu.child(div().h(1.).my(4.).bg("border")).child(
            div().px(10.).pt(4.).pb(2.).text_xs().text_color("text-muted").child("Layout"),
        );
        for (_, name, title) in Preset::ALL {
            menu = menu.child(item(title.into(), false, format!("tile-preset:{id}:{name}")));
        }
        if cx.panes > 1 {
            menu = menu.child(item("Equalize pane sizes".into(), false, action("tile-equalize", id)));
        }
        menu
    }
}

/// Give the keyboard to what pane `pane` shows, once it's mounted.
fn focus_view_soon(pane: u32) {
    host::set_timer(30, &format!("tile-focus-view:{pane}"));
    host::set_timer(250, &format!("tile-focus-view:{pane}:again"));
}

/// Focus pane `pane`'s field once it's drawn. A second try later covers a
/// slow render (the field doesn't exist until then).
fn focus_soon(pane: u32) {
    host::set_timer(30, &format!("tile-focus:{pane}"));
    host::set_timer(250, &format!("tile-focus:{pane}:again"));
}


/// The field that takes the keys while ⌘P's ghost is about.
const GHOST_INPUT: &str = "tile-ghost";
/// The ghost's glass: the host blurs what's behind it.
const GHOST_GLASS: &str = "tile-ghost-glass";
const GHOST_RADIUS: f32 = 14.;

/// The slot a pane mounts what it shows in. The sidebar's is the same in
/// every workspace, so switching keeps its one view (scroll position and
/// all); only one workspace is drawn at a time.
fn slot_of(pane: &Pane) -> String {
    if pane.show == SIDEBAR { SIDEBAR_SLOT.to_owned() } else { format!("pane-{}", pane.id) }
}

const SIDEBAR_SLOT: &str = "sidebar";

/// The pane in `rects` next to `from` in direction `dir`: of those wholly on
/// that side and lined up with it, the nearest, then the most overlapping.
/// A tie goes to the pane we just came from (`recent`, most recent first:
/// right then left comes back), else the top one (the left one going up or
/// down), not to whichever was used last some time ago: from the middle of
/// `A C D / B C D`, ⌥⌘← lands on A unless we came from B.
fn neighbor(rects: &[(u32, [f32; 4])], from: u32, dir: Dir, recent: &[u32]) -> Option<u32> {
    const EPS: f32 = 1e-3;
    let r = rects.iter().find(|(id, _)| *id == from)?.1;
    let came_from = match recent {
        [now, before, ..] if *now == from => Some(*before),
        [before, ..] if *before != from => Some(*before),
        _ => None,
    };
    rects
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|&(id, c)| {
            let (gap, overlap, start) = match dir {
                Dir::Left => (r[0] - c[2], c[3].min(r[3]) - c[1].max(r[1]), c[1]),
                Dir::Right => (c[0] - r[2], c[3].min(r[3]) - c[1].max(r[1]), c[1]),
                Dir::Up => (r[1] - c[3], c[2].min(r[2]) - c[0].max(r[0]), c[0]),
                Dir::Down => (c[1] - r[3], c[2].min(r[2]) - c[0].max(r[0]), c[0]),
            };
            (gap > -EPS && overlap > EPS).then_some((id, gap, overlap, start))
        })
        .min_by(|a, b| {
            let close = |x: f32, y: f32| (x - y).abs() <= EPS;
            let gap = if close(a.1, b.1) { std::cmp::Ordering::Equal } else { a.1.total_cmp(&b.1) };
            let overlap = if close(a.2, b.2) { std::cmp::Ordering::Equal } else { b.2.total_cmp(&a.2) };
            let back = (Some(b.0) == came_from).cmp(&(Some(a.0) == came_from));
            gap.then(overlap).then(back).then(a.3.total_cmp(&b.3))
        })
        .map(|(id, ..)| id)
}

/// `<prefix><pane>:<tab>` (a tab's drag payload or drop action).
fn pane_and_tab(s: &str, prefix: &str) -> Option<(u32, usize)> {
    let (pane, tab) = s.strip_prefix(prefix)?.split_once(':')?;
    Some((pane.parse().ok()?, tab.parse().ok()?))
}

/// Where a tab dragged from place `from` lands when dropped on the tab at
/// `onto`: before it on its left half, after it on its right half (the
/// places counted with the dragged tab still in the strip).
fn drop_place(from: usize, onto: usize, edge: DropEdge) -> usize {
    let after = match edge {
        DropEdge::Right | DropEdge::Bottom => true,
        DropEdge::Left | DropEdge::Top => false,
        DropEdge::Center => from < onto,
    };
    let slot = onto + usize::from(after);
    if slot > from { slot - 1 } else { slot }
}

fn filter_id(pane: u32) -> String {
    format!("tile-filter-{pane}")
}

/// The id of pane `pane`'s picker list (the box that scrolls).
fn picker_list_id(pane: u32) -> String {
    format!("tile-picker-{pane}")
}

/// Where row `ix` of `rows` sits among the picker list's children: when
/// not searching, each section with a heading starts with it. The first row
/// of a section gives its heading's place, so the heading scrolls into view
/// too.
fn picker_row(rows: &[PickRow], ix: usize, searching: bool) -> u32 {
    if searching || rows.is_empty() {
        return ix as u32;
    }
    let ix = ix.min(rows.len() - 1);
    let mut headings = 0;
    let mut section = None;
    let mut heads_section = false;
    for row in &rows[..=ix] {
        heads_section = section != Some(row.section) && row.section.heading().is_some();
        if section != Some(row.section) {
            section = Some(row.section);
            headings += usize::from(heads_section);
        }
    }
    u32::try_from(ix + headings - usize::from(heads_section)).unwrap_or(u32::MAX)
}

/// The pane a picker field belongs to.
fn picker_input(input: &str) -> Option<u32> {
    input.strip_prefix("tile-filter-")?.parse().ok()
}

/// Where a pick went instead of the pane it was picked in
/// ([`Tiling::jump_from`]).
#[derive(Debug, PartialEq)]
enum Jump {
    /// Nowhere: nothing else shows it (or that pane does already).
    No,
    /// To this pane, which shows it.
    Here(u32),
    /// To another workspace, which shows it (`Tiling::take_jump`); `closed`:
    /// the empty pane or tab it was picked in closed.
    Elsewhere { closed: bool },
}

/// What a picker row does.
#[derive(Clone, Copy)]
enum Pick<'a> {
    /// Start a new thread in the pane.
    NewThread,
    /// Show this in the pane.
    Item(&'a CatalogItem),
}

/// Where a row is listed when nothing's typed, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    /// "New thread" and the plugins' launchers ("New web page"), above
    /// everything (no heading).
    Actions,
    /// Threads being worked on (`util::live_threads`) that no pane shows.
    Live,
    /// Where the user went lately, that no pane shows.
    Recent,
    Panels,
    /// What plugins list: terminals, open files…
    Open,
    Conversations,
}

impl Section {
    fn heading(self) -> Option<&'static str> {
        match self {
            Section::Actions => None,
            Section::Live => Some("Active"),
            Section::Recent => Some("Recent"),
            Section::Panels => Some("Panels"),
            Section::Open => Some("Open"),
            Section::Conversations => Some("Conversations"),
        }
    }
}

#[derive(Clone, Copy)]
struct PickRow<'a> {
    pick: Pick<'a>,
    section: Section,
}

/// Conversations listed below the recent ones; typing finds the rest.
const SHOWN_CONVERSATIONS: usize = 30;

/// A launcher: a catalog entry `<kind>:new` ("New web page", "New
/// terminal"). The plugin that shows its kind swaps a pane asked to show it
/// for the new thing (`show-instead`), so it's never a place of its own.
pub fn is_launcher(reference: &str) -> bool {
    Ref::parse(reference).is_some_and(|r| r.id == "new")
}

/// How many of the project's files a search lists.
const SHOWN_FILES: u32 = 12;

thread_local! {
    /// The last file search: (folder, query) and what it found. The layout
    /// renders often (on every change anywhere), the query rarely changes.
    static FILE_SEARCH: std::cell::RefCell<Option<((String, String), Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// `catalog`, and while something is typed, the files of the active
/// thread's project that match it (not already in the catalog), so a pane
/// can open any file, not just the open ones.
fn with_files(mut catalog: Vec<CatalogItem>, query: &str) -> Vec<CatalogItem> {
    let query = query.trim();
    let Some(cwd) = (!query.is_empty()).then(host::active_thread).flatten().and_then(|t| host::thread(&t)).map(|t| t.cwd)
    else {
        return catalog;
    };
    let key = (cwd.clone(), query.to_owned());
    let found = FILE_SEARCH.with_borrow_mut(|last| match last {
        Some((k, found)) if *k == key => found.clone(),
        _ => {
            let found = host::search_files(&cwd, query, SHOWN_FILES);
            *last = Some((key, found.clone()));
            found
        }
    });
    for path in found {
        let abs = format!("{}/{path}", cwd.trim_end_matches('/'));
        let reference = Ref::file(abs).as_string();
        if catalog.iter().any(|i| i.entry.reference == reference) {
            continue;
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
        catalog.push(CatalogItem {
            plugin: "hal".into(),
            entry: CatalogEntry {
                reference,
                title: name.to_owned(),
                icon: Some("file".into()),
                detail: Some(dir.to_owned()),
                busy: false,
                status: None,
            },
        });
    }
    catalog
}

/// Make the thread `reference` names the active one, if it names one and it
/// isn't already: what showing it in a pane means.
fn select_thread_of(reference: &str) {
    if let Some(thread) = reference.strip_prefix("thread:").filter(|t| !t.is_empty())
        && host::active_thread().as_deref() != Some(thread)
    {
        host::select_thread(thread);
    }
}

fn active_ref() -> Option<String> {
    host::active_thread().map(|t| Ref::thread(t).as_string())
}

/// Threads being worked on now (`util::live_threads`).
fn live_now() -> Vec<String> {
    util::live_threads(&host::threads(), host::now())
}

/// What a picker ranks its catalog by.
struct Ranking<'a> {
    /// Where the user went lately (`host::recent`), most recent first.
    recent: &'a [String],
    /// The active thread's reference, which counts as the most recent.
    active: Option<&'a str>,
    /// Threads being worked on (`util::live_threads`), most recently updated
    /// first.
    live: &'a [String],
    /// What the layout shows already, in a pane or tab of any workspace:
    /// never suggested (picking it goes there).
    open: &'a [String],
}

impl Ranking<'_> {
    /// How recently the user was at `reference` ([`util::recency`]); a live
    /// thread counts as visited at its place in `live`, so search ranks it
    /// among the recent ones.
    fn rank(&self, reference: &str) -> Option<usize> {
        let visited = util::recency(reference, self.active, self.recent);
        let live = self.live.iter().position(|r| r == reference).map(|ix| ix + 1);
        visited.into_iter().chain(live).min()
    }

    fn is_open(&self, reference: &str) -> bool {
        self.open.iter().any(|r| r == reference)
    }
}

/// What a picker lists, the way ⌘K does. With nothing typed: "New thread",
/// then the threads being worked on (Active) and the places you were in
/// lately (Recent, the active thread first), neither of them already open
/// in a pane, then panels, what plugins list and the other conversations
/// (most recently updated first). Else the best matches, recently used ones
/// ahead of close calls. Parts of a conversation pane aren't listed.
fn picker_items<'a>(catalog: &'a [CatalogItem], query: &str, ranking: &Ranking) -> Vec<PickRow<'a>> {
    let usable = catalog.iter().filter(|i| {
        !CONVERSATION_PARTS.iter().any(|p| i.entry.reference.strip_prefix("panel:") == Some(*p))
    });
    let query = query.trim();
    if query.is_empty() {
        let mut out = vec![PickRow { pick: Pick::NewThread, section: Section::Actions }];
        out.extend(
            usable
                .clone()
                .filter(|i| is_launcher(&i.entry.reference))
                .map(|i| PickRow { pick: Pick::Item(i), section: Section::Actions }),
        );
        let usable = usable.filter(|i| !is_launcher(&i.entry.reference));
        let live: Vec<&CatalogItem> = ranking
            .live
            .iter()
            .filter(|r| !ranking.is_open(r))
            .filter_map(|r| usable.clone().find(|i| i.entry.reference == *r))
            .take(util::SHOWN_LIVE)
            .collect();
        let is_live = |i: &CatalogItem| live.iter().any(|l| l.entry.reference == i.entry.reference);
        // The same ranking as ⌘K's, the active thread first.
        let mut ranked: Vec<(usize, &CatalogItem)> = usable
            .clone()
            .filter(|i| !ranking.is_open(&i.entry.reference) && !is_live(i))
            .filter_map(|i| Some((util::recency(&i.entry.reference, ranking.active, ranking.recent)?, i)))
            .collect();
        ranked.sort_by_key(|(r, _)| *r);
        let shown = util::SHOWN_RECENT + usize::from(ranked.first().is_some_and(|(r, _)| *r == 0));
        ranked.truncate(shown);
        let is_recent = |i: &CatalogItem| ranked.iter().any(|(_, r)| r.entry.reference == i.entry.reference);
        out.extend(live.iter().map(|i| PickRow { pick: Pick::Item(i), section: Section::Live }));
        out.extend(ranked.iter().map(|(_, i)| PickRow { pick: Pick::Item(i), section: Section::Recent }));
        let rest: Vec<&CatalogItem> = usable.filter(|i| !is_live(i) && !is_recent(i)).collect();
        for (section, limit) in
            [(Section::Panels, usize::MAX), (Section::Open, usize::MAX), (Section::Conversations, SHOWN_CONVERSATIONS)]
        {
            out.extend(
                rest.iter()
                    .filter(|i| section_of(i) == section)
                    .take(limit)
                    .map(|i| PickRow { pick: Pick::Item(i), section }),
            );
        }
        return out;
    }
    let mut haystack = String::new();
    let mut scored: Vec<(i32, PickRow)> = usable
        .filter_map(|i| {
            haystack.clear();
            haystack.push_str(&i.entry.title);
            haystack.push(' ');
            haystack.push_str(i.entry.detail.as_deref().unwrap_or(""));
            let score = util::fuzzy_score(query, &haystack)?;
            let bonus = util::recency_bonus(ranking.rank(&i.entry.reference));
            Some((score + bonus, PickRow { pick: Pick::Item(i), section: section_of(i) }))
        })
        .collect();
    if let Some(score) = util::fuzzy_score(query, "New thread") {
        scored.push((score, PickRow { pick: Pick::NewThread, section: Section::Actions }));
    }
    // Stable: equal scores keep the catalog's order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().take(30).map(|(_, row)| row).collect()
}

/// Which section an item goes in when it isn't recent.
fn section_of(item: &CatalogItem) -> Section {
    if is_launcher(&item.entry.reference) {
        return Section::Actions;
    }
    match Ref::parse(&item.entry.reference).map(|r| r.kind).as_deref() {
        Some(Ref::THREAD) => Section::Conversations,
        Some(Ref::PANEL) => Section::Panels,
        _ => Section::Open,
    }
}

/// Why closing a pane needs a second look, by what it shows.
fn confirm_text(reference: &str, title: &str, tab: bool) -> String {
    let what = match Ref::parse(reference).map(|r| r.kind) {
        Some(kind) if kind == Ref::THREAD => format!("Claude is still working in “{title}”."),
        Some(kind) if kind == Ref::TERMINAL => format!("A program is still running in the terminal “{title}”."),
        _ => format!("“{title}” is still running."),
    };
    let closing = if tab { "the tab" } else { "the pane" };
    format!("{what} Closing {closing} doesn't stop it, and ⌘K opens it again.")
}

// ---- Saving --------------------------------------------------------------------------------

impl Persist for Tile {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        match self {
            Tile::Pane(p) => {
                map.insert("pane".into(), p.id.to_json());
                map.insert("show".into(), p.show.to_json());
                if !p.back.is_empty() {
                    map.insert("back".into(), p.back.to_json());
                }
                if !p.forward.is_empty() {
                    map.insert("forward".into(), p.forward.to_json());
                }
                if !p.tabs.is_empty() {
                    let tabs = p.tabs.iter().map(|t| {
                        let mut tab = std::collections::BTreeMap::new();
                        tab.insert("show".into(), t.show.to_json());
                        if !t.back.is_empty() {
                            tab.insert("back".into(), t.back.to_json());
                        }
                        if !t.forward.is_empty() {
                            tab.insert("forward".into(), t.forward.to_json());
                        }
                        Value::Object(tab)
                    });
                    map.insert("tabs".into(), Value::Array(tabs.collect()));
                    map.insert("tab".into(), p.at.to_json());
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
            let show = match (
                value.get("show").and_then(String::from_json),
                value.get("panel").and_then(String::from_json),
                value.get("conversation"),
            ) {
                (Some(show), _, _) => show,
                // Saved before panes held references.
                (None, Some(panel), _) => format!("panel:{panel}"),
                (None, None, Some(thread)) => format!("thread:{}", Option::<String>::from_json(thread)?.unwrap_or_default()),
                (None, None, None) => return None,
            };
            let history = |v: &Value, key: &str| v.get(key).and_then(Vec::<String>::from_json).unwrap_or_default();
            // Its other tabs (saved since panes have tabs).
            let tabs: Vec<Tab> = value
                .get("tabs")
                .and_then(Value::as_array)
                .map(|tabs| {
                    tabs.iter()
                        .filter_map(|t| {
                            let show = t.get("show").and_then(String::from_json)?;
                            Some(Tab { show, back: history(t, "back"), forward: history(t, "forward") })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let at = value.get("tab").and_then(usize::from_json).unwrap_or(0).min(tabs.len());
            return Some(Tile::Pane(Pane { id, show, back: history(value, "back"), forward: history(value, "forward"), tabs, at }));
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
        map.insert("recent".into(), self.recent.to_json());
        map.insert("sidebar_share".into(), self.sidebar_share.to_json());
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
        let focused = value.get("focused").and_then(u32::from_json).unwrap_or(0);
        Some(Tiling {
            next_id: root.max_id() + 1,
            // The workspace sets it (`rebase`); trees from before workspaces start at 0.
            base: 0,
            project: None,
            focused,
            recent: value.get("recent").and_then(Vec::<u32>::from_json).unwrap_or_else(|| vec![focused]),
            root,
            menu: None,
            confirm_close: None,
            query: None,
            picked: 0,
            awaiting_thread: None,
            awaiting_terminal: None,
            ghost: None,
            ghost_shows: String::new(),
            moving: None,
            stepped: None,
            sidebar_share: value.get("sidebar_share").and_then(f32::from_json),
            added: None,
            flash: None,
            elsewhere: Vec::new(),
            jump: None,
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
        Pane::new(id, format!("thread:t{id}"))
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

    fn sizes(t: &Tiling) -> Vec<Vec<f32>> {
        t.shape()
            .into_iter()
            .filter_map(|n| match n {
                Node::Split(_, s) => Some(s),
                Node::Pane(_) => None,
            })
            .collect()
    }

    #[test]
    fn closing_a_new_pane_straight_away_puts_the_sizes_back() {
        let mut t = Tiling::default();
        t.root.set_sizes(1, &[0.25, 0.75]);
        let start = sizes(&t);
        // Same axis (a sibling), across (a nested split), and ⌘P's ghost.
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let new = t.next_id;
            t.next_id += 1;
            assert!(t.add_beside(3, conv(new), axis, false));
            assert_ne!(sizes(&t), start);
            t.close(new);
            assert_eq!(sizes(&t), start);
        }
        t.ghost = Some(Spot::Edge { axis: Axis::Horizontal, before: false, share: 0.3 });
        let new = t.place_ghost().unwrap();
        t.close(new);
        assert_eq!(sizes(&t), start);

        // Resized in between: the new sizes stand.
        t.add_beside(3, conv(20), Axis::Horizontal, false);
        let new = 20;
        t.root.set_sizes(1, &[0.2, 0.5, 0.3]);
        t.close(new);
        assert_ne!(sizes(&t), start);

        // Another pane added since: closing the first one doesn't restore.
        let mut t = Tiling::default();
        t.add_beside(3, conv(20), Axis::Horizontal, false);
        t.add_beside(3, conv(21), Axis::Horizontal, false);
        t.close(20);
        assert_ne!(sizes(&t), sizes(&Tiling::default()));
    }

    /// A pane's [left, top, width, height], unrounded.
    fn exact(t: &Tiling, id: u32) -> [f32; 4] {
        let [x0, y0, x1, y1] = t.root.rects().into_iter().find(|(p, _)| *p == id).unwrap().1;
        [x0, y0, x1 - x0, y1 - y0]
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    /// Sidebar 2 · 3 · 10 · 11, side by side, focused on `focus`.
    fn four_columns(focus: u32) -> Tiling {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
        t.focus(focus);
        t
    }

    #[test]
    fn resize_keys_move_a_boundary_the_arrows_way() {
        // The right-hand pane: ← moves its left edge left (wider), → moves
        // that same edge right (narrower): the window's edge is to its right.
        let mut t = four_columns(11);
        let [x, _, w, _] = exact(&t, 11);
        let w10 = exact(&t, 10)[2];
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        assert!(near(exact(&t, 11)[0], x - RESIZE_STEP) && near(exact(&t, 11)[2], w + RESIZE_STEP));
        assert!(near(exact(&t, 10)[2], w10 - RESIZE_STEP), "the neighbour gives the room");
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 11)[0], x) && near(exact(&t, 11)[2], w));
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 11)[2], w - RESIZE_STEP), "→ again: narrower");

        // The left-hand pane (the sidebar): → wider, ← narrower.
        let mut t = four_columns(2);
        let w = exact(&t, 2)[2];
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 2)[2], w + RESIZE_STEP));
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        assert!(near(exact(&t, 2)[2], w));
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        assert!(near(exact(&t, 2)[2], w - RESIZE_STEP));

        // A middle pane grows either way, taking from the neighbour that side.
        let mut t = four_columns(10);
        let ([x, _, w, _], w3, w11) = (exact(&t, 10), exact(&t, 3)[2], exact(&t, 11)[2]);
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        assert!(near(exact(&t, 10)[0], x - RESIZE_STEP) && near(exact(&t, 3)[2], w3 - RESIZE_STEP));
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 10)[2], w + 2. * RESIZE_STEP) && near(exact(&t, 11)[2], w11 - RESIZE_STEP));
    }

    #[test]
    fn resize_keys_move_a_boundary_vertically() {
        // 3 over 10 over 11, beside the sidebar.
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
        // The bottom pane: ↑ taller, ↓ back, ↓ shorter.
        t.focus(11);
        let [_, y, _, h] = exact(&t, 11);
        assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(near(exact(&t, 11)[1], y - RESIZE_STEP) && near(exact(&t, 11)[3], h + RESIZE_STEP));
        assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
        assert!(near(exact(&t, 11)[3], h));
        assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
        assert!(near(exact(&t, 11)[3], h - RESIZE_STEP));
        // The top pane: ↓ taller, ↑ shorter.
        t.focus(3);
        let h = exact(&t, 3)[3];
        assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
        assert!(near(exact(&t, 3)[3], h + RESIZE_STEP));
        assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(near(exact(&t, 3)[3], h - RESIZE_STEP));
        // The middle one grows both ways.
        t.focus(10);
        let h = exact(&t, 10)[3];
        assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
        assert!(near(exact(&t, 10)[3], h + 2. * RESIZE_STEP));
    }

    #[test]
    fn resize_keys_take_the_boundary_next_to_the_pane_in_nested_splits() {
        // Sidebar 2 · [3 over (10 · 11)]: 10 is the lower-left pane, 11 the
        // lower-right one.
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
        // 10 + ←: its neighbour on the left is the sidebar, in the outer
        // split: that boundary moves, the inner one stays.
        t.focus(10);
        let (x10, w2, row) = (exact(&t, 10)[0], exact(&t, 2)[2], sizes(&t));
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        assert!(near(exact(&t, 2)[2], w2 - RESIZE_STEP) && near(exact(&t, 10)[0], x10 - RESIZE_STEP));
        assert_eq!(sizes(&t)[2..], row[2..], "the inner splits keep their shares");
        assert!(near(exact(&t, 3)[0], x10 - RESIZE_STEP), "the pane above moves with it");
        // 10 + →: the inner boundary, next to it.
        let x11 = exact(&t, 11)[0];
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 11)[0], x11 + RESIZE_STEP));
        assert!(near(exact(&t, 2)[2], w2 - RESIZE_STEP), "the outer boundary stays");
        // 11 + →: the window's edge: its left edge (the inner boundary) moves right.
        t.focus(11);
        let w = exact(&t, 11)[2];
        assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
        assert!(near(exact(&t, 11)[2], w - RESIZE_STEP));
        // 11 + ↓: the window's bottom edge: its top edge (between 3 and the
        // row) moves down, and 10 with it.
        let (h, h10) = (exact(&t, 11)[3], exact(&t, 10)[3]);
        assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
        assert!(near(exact(&t, 11)[3], h - RESIZE_STEP) && near(exact(&t, 10)[3], h10 - RESIZE_STEP));
        assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(near(exact(&t, 11)[3], h), "and back");
    }

    #[test]
    fn resize_keys_stop_at_the_minimum_and_the_window() {
        // Sidebar 2 · (3 over 10).
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        t.focus(3);
        for _ in 0..40 {
            t.move_boundary(Dir::Up, RESIZE_STEP);
        }
        assert!(near(exact(&t, 3)[3], MIN_SHARE));
        assert!(!t.move_boundary(Dir::Up, RESIZE_STEP), "nothing left to move");
        for _ in 0..40 {
            t.move_boundary(Dir::Down, RESIZE_STEP);
        }
        assert!(near(exact(&t, 10)[3], MIN_SHARE), "nor below the minimum for the neighbour");
        assert!(!t.move_boundary(Dir::Down, RESIZE_STEP));
        // A pane alone along an axis has no boundary there.
        let mut t = Tiling::default();
        t.focus(3);
        assert!(!t.move_boundary(Dir::Up, RESIZE_STEP));
        assert!(!t.move_boundary(Dir::Down, RESIZE_STEP));
    }

    #[test]
    fn resize_keys_light_the_boundary_they_moved() {
        let mut t = four_columns(11);
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        let flash = t.flash.expect("lit");
        assert_eq!((flash.split, flash.boundary), (1, 2));
        // An older timer doesn't put out a newer flash.
        assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
        t.handle(&UiEvent::Timer(format!("tile-flash:{}", flash.generation)));
        assert!(t.flash.is_some());
        t.handle(&UiEvent::Timer(format!("tile-flash:{}", flash.generation + 1)));
        assert!(t.flash.is_none());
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
    fn archived_threads_close_their_panes_but_not_the_last() {
        // Sidebar (2) · 3 · 10.
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        assert!(t.close_thread("t10"));
        assert_eq!(ids(&t), vec![2, 3]);
        // 3 is the only pane besides the sidebar: it stays.
        t.root.pane_mut(3).unwrap().show = "thread:t3".into();
        assert!(!t.close_thread("t3"));
        assert_eq!(ids(&t), vec![2, 3]);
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
        assert_eq!(t.root.pane(3).unwrap().show, SIDEBAR);
    }

    /// Pane `id`'s place as [x0, y0, x1, y1], rounded to hundredths.
    fn rect(t: &Tiling, id: u32) -> [f32; 4] {
        let (_, r) = t.root.rects().into_iter().find(|(p, _)| *p == id).unwrap();
        r.map(|v| (v * 100.).round() / 100.)
    }

    #[test]
    fn neighbors_by_direction() {
        // Sidebar (2) · 3 · [10 over 11].
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
        let rects = t.root.rects();
        assert_eq!(neighbor(&rects, 3, Dir::Right, &[]), Some(10));
        // Both 10 and 11 touch 3: the top one, unless we just came from 11.
        assert_eq!(neighbor(&rects, 3, Dir::Right, &[3, 11, 10]), Some(11));
        assert_eq!(neighbor(&rects, 3, Dir::Right, &[3, 2, 11, 10]), Some(10));
        assert_eq!(neighbor(&rects, 3, Dir::Right, &[11, 10]), Some(11));
        assert_eq!(neighbor(&rects, 11, Dir::Left, &[]), Some(3));
        assert_eq!(neighbor(&rects, 11, Dir::Up, &[]), Some(10));
        assert_eq!(neighbor(&rects, 10, Dir::Down, &[]), Some(11));
        assert_eq!(neighbor(&rects, 10, Dir::Up, &[]), None);
        assert_eq!(neighbor(&rects, 3, Dir::Left, &[]), Some(2));
        assert_eq!(neighbor(&rects, 10, Dir::Right, &[]), None);
    }

    #[test]
    fn ties_go_back_or_to_the_top() {
        // A C D
        // B C D   (A=1, B=2, C=3, D=4)
        let rects = [
            (1, [0.0, 0.0, 0.3, 0.5]),
            (2, [0.0, 0.5, 0.3, 1.0]),
            (3, [0.3, 0.0, 0.6, 1.0]),
            (4, [0.6, 0.0, 1.0, 1.0]),
        ];
        // D, ← C, ←: A, though B was used before.
        assert_eq!(neighbor(&rects, 4, Dir::Left, &[4, 2]), Some(3));
        assert_eq!(neighbor(&rects, 3, Dir::Left, &[3, 4, 2]), Some(1));
        // B, → C, ←: back to B.
        assert_eq!(neighbor(&rects, 3, Dir::Left, &[3, 2, 1]), Some(2));
    }

    #[test]
    fn narrow_panes_are_cramped() {
        let cx = Ctx {
            catalog: Vec::new(),
            recent: OnceCell::new(),
            active: OnceCell::new(),
            live: OnceCell::new(),
            open: Vec::new(),
            panes: 2,
            focused: 3,
            ghost: None,
            widths: vec![(2, 200.), (3, 900.)],
        };
        assert!(cx.cramped(2));
        assert!(!cx.cramped(3));
        assert!(!cx.sliver(2));
        // Unknown width (before the first layout): not cramped.
        assert!(!cx.cramped(7));
    }

    #[test]
    fn rects_follow_the_sizes() {
        let t = Tiling::default();
        assert_eq!(rect(&t, 2), [0., 0., 0.2, 1.]);
        assert_eq!(rect(&t, 3), [0.2, 0., 1., 1.]);
    }

    /// Where the ghost would be, as [x0, y0, x1, y1] rounded to hundredths.
    fn ghost_rect(t: &Tiling) -> [f32; 4] {
        let c = t.chosen().unwrap();
        let (_, r) = c.tree.rects().into_iter().find(|(p, _)| *p == c.pane).unwrap();
        r.map(|v| (v * 100.).round() / 100.)
    }

    /// Every pane's place, to check the ghost never moves them.
    fn layout(t: &Tiling) -> Vec<(u32, [f32; 4])> {
        t.root.rects()
    }

    /// Sidebar (2) · 3 · 10, with a ghost right of 10.
    fn two_panes_and_a_ghost() -> Tiling {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.ghost = Some(Spot::Beside { target: 10, axis: Axis::Horizontal, before: false });
        t
    }

    #[test]
    fn closing_the_pane_a_ghost_stands_on_gives_the_ghost_up() {
        // ⌘P's ghost beside pane 10, then pane 10 closes.
        let mut t = two_panes_and_a_ghost();
        t.close(10);
        assert_eq!((t.ghost, t.moving, t.stepped), (None, None, None));
        // Pane: Move lifts pane 10, then pane 10 closes.
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        t.focus(10);
        assert!(t.lift());
        assert!(t.move_ghost(Dir::Up));
        t.close(10);
        assert_eq!((t.ghost, t.moving, t.stepped), (None, None, None));
    }

    #[test]
    fn the_ghost_moves_without_touching_the_panes() {
        let mut t = two_panes_and_a_ghost();
        let panes = layout(&t);
        let start = ghost_rect(&t);
        for _ in 0..4 {
            assert!(t.move_ghost(Dir::Left));
            assert!(t.move_ghost(Dir::Right));
        }
        assert_eq!(ghost_rect(&t), start);
        // Circles through the edges: up out to the top, down under a pane,
        // right, and back round.
        for _ in 0..4 {
            for dir in [Dir::Up, Dir::Down, Dir::Right, Dir::Left, Dir::Down, Dir::Up, Dir::Right] {
                t.move_ghost(dir);
            }
        }
        assert_eq!(layout(&t), panes);
        assert_eq!(t.pane_count(), 3);
    }

    #[test]
    fn a_ghost_for_a_reference_places_a_pane_showing_it() {
        let mut t = two_panes_and_a_ghost();
        t.ghost_shows = "thread:t7".into();
        let id = t.place_ghost().unwrap();
        assert_eq!(t.root.pane(id).unwrap().show, "thread:t7");
        assert_eq!(t.focused, id);
        // The next ⌘P ghost is an empty pane again.
        assert!(t.ghost_shows.is_empty());
    }

    fn beside(target: u32, axis: Axis, before: bool) -> Option<Spot> {
        Some(Spot::Beside { target, axis, before })
    }

    #[test]
    fn down_from_beside_a_pane_goes_under_it_then_out_to_the_edge() {
        // Sidebar · 3 · 10, ghost right of 10.
        let mut t = two_panes_and_a_ghost();
        assert!(t.move_ghost(Dir::Down));
        assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
        assert_eq!(ghost_rect(&t), [0.6, 0.5, 1., 1.]);
        assert!(t.move_ghost(Dir::Down));
        assert_eq!(ghost_rect(&t), [0., 0.5, 1., 1.]);
        assert!(!t.move_ghost(Dir::Down));
        // Straight back up: where it came from.
        let edge = t.ghost;
        assert!(t.move_ghost(Dir::Up));
        assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
        // Back up from the edge, not straight after coming down: the
        // bottom half of the pane most in line.
        (t.ghost, t.stepped) = (edge, None);
        assert!(t.move_ghost(Dir::Up));
        assert_eq!(t.ghost, beside(3, Axis::Vertical, false));
        assert!(t.move_ghost(Dir::Up));
        assert_eq!(t.ghost, beside(3, Axis::Vertical, true));
        assert!(t.move_ghost(Dir::Up));
        assert_eq!(ghost_rect(&t), [0., 0., 1., 0.5]);
        assert!(!t.move_ghost(Dir::Up));
    }

    #[test]
    fn left_and_right_step_through_each_panes_halves() {
        let mut t = two_panes_and_a_ghost();
        for spot in [beside(10, Axis::Horizontal, true), beside(3, Axis::Horizontal, false), beside(3, Axis::Horizontal, true)] {
            assert!(t.move_ghost(Dir::Left));
            assert_eq!(t.ghost, spot);
        }
        assert!(t.move_ghost(Dir::Left));
        assert!(t.move_ghost(Dir::Left));
        assert_eq!(t.ghost, beside(2, Axis::Horizontal, true));
        // Out to span the left edge, and no further.
        assert!(t.move_ghost(Dir::Left));
        assert_eq!(ghost_rect(&t), [0., 0., 0.2, 1.]);
        assert!(!t.move_ghost(Dir::Left));
        // Right of the rightmost pane spans the right edge already.
        let mut t = two_panes_and_a_ghost();
        assert!(!t.move_ghost(Dir::Right));
    }

    #[test]
    fn the_ghost_goes_into_a_stack() {
        // Sidebar (2) · 3 · (11 over 12), with a ghost right of 3.
        let mut t = Tiling::default();
        let mut next = 13;
        t.root.insert(3, conv(11), Axis::Horizontal, false, &mut next);
        t.root.insert(11, conv(12), Axis::Vertical, false, &mut next);
        t.next_id = next;
        t.ghost = beside(3, Axis::Horizontal, false);
        // Right: 11 and 12 are as near, so the top one's left half.
        assert!(t.move_ghost(Dir::Right));
        assert_eq!(t.ghost, beside(11, Axis::Horizontal, true));
        assert!(t.move_ghost(Dir::Down));
        assert_eq!(t.ghost, beside(11, Axis::Vertical, false));
        assert!(t.move_ghost(Dir::Right));
        assert_eq!(t.ghost, beside(11, Axis::Horizontal, false));
        // Right again: out to span the right edge.
        assert!(t.move_ghost(Dir::Right));
        let r = ghost_rect(&t);
        assert_eq!((r[1], r[2], r[3]), (0., 1., 1.));
        assert!(!t.move_ghost(Dir::Right));
    }

    #[test]
    fn moving_a_pane_keeps_it_and_its_history() {
        // Sidebar (2) · 3 · 10, moving 3 (with some history) below 10.
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        t.root.pane_mut(3).unwrap().show = "thread:t3".into();
        t.root.pane_mut(3).unwrap().navigate("thread:t9");
        t.focus(3);
        let before = layout(&t);
        assert!(t.lift());
        assert_eq!((t.moving, t.ghost), (Some(3), beside(3, Axis::Horizontal, false)));
        // Left skips the sidebar's right half, which would leave 3 where it
        // is; right from there comes back, and right again goes past 10's
        // left half (the same again) to its right.
        assert!(t.move_ghost(Dir::Left));
        assert_eq!(t.ghost, beside(2, Axis::Horizontal, true));
        assert!(t.move_ghost(Dir::Right));
        assert_eq!(t.ghost, beside(3, Axis::Horizontal, false));
        assert!(t.move_ghost(Dir::Right));
        assert_eq!(t.ghost, beside(10, Axis::Horizontal, false));
        assert!(t.move_ghost(Dir::Down));
        assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
        assert_eq!(layout(&t), before);
        assert_eq!(t.place_ghost(), Some(3));
        assert_eq!((t.ghost, t.moving), (None, None));
        // 3's room went to its neighbours, as closing it would; 10 is split with 3 below it.
        assert_eq!(ids(&t), vec![2, 10, 3]);
        let rects = layout(&t);
        let r = |id| rects.iter().find(|(p, _)| *p == id).unwrap().1.map(|v| (v * 100.).round() / 100.);
        assert_eq!(r(2)[2], 0.33);
        assert_eq!(r(10), [0.33, 0., 1., 0.5]);
        assert_eq!(r(3), [0.33, 0.5, 1., 1.]);
        let p = t.root.pane(3).unwrap();
        assert_eq!((p.show.as_str(), p.back.as_slice()), ("thread:t9", ["thread:t3".to_owned()].as_slice()));
        assert_eq!(t.focused, 3);
    }

    #[test]
    fn moving_a_pane_to_an_edge_and_cancelling() {
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        t.focus(10);
        let before = layout(&t);
        assert!(t.lift());
        // Up and out along the top: 10 spans the window above the rest.
        assert!(t.move_ghost(Dir::Up));
        assert!(matches!(t.ghost, Some(Spot::Edge { axis: Axis::Vertical, before: true, .. })));
        // Escape: nothing moved.
        t.ghost = None;
        t.moving = None;
        assert_eq!(layout(&t), before);
        // Again, and Enter this time.
        assert!(t.lift());
        t.ghost = Some(Spot::Edge { axis: Axis::Vertical, before: true, share: 0.5 });
        assert_eq!(t.place_ghost(), Some(10));
        assert_eq!(ids(&t), vec![10, 2, 3]);
        assert_eq!(layout(&t).iter().find(|(p, _)| *p == 10).unwrap().1, [0., 0., 1., 0.5]);
        // Enter beside itself moves nothing.
        let before = layout(&t);
        assert!(t.lift());
        assert_eq!(t.place_ghost(), None);
        assert_eq!(layout(&t), before);
    }

    #[test]
    fn the_sidebar_and_a_lone_pane_dont_move() {
        // From the sidebar, Pane: Move takes the pane commands act on.
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        t.focus(10);
        t.focus(2);
        assert!(t.lift());
        assert_eq!(t.moving, Some(10));
        // A lone pane has nowhere to go.
        let mut t = Tiling::default();
        t.close(2);
        assert!(!t.lift());
        assert_eq!((t.ghost, t.moving), (None, None));
    }

    #[test]
    fn enter_places_the_ghost_and_escape_forgets_it() {
        let mut t = two_panes_and_a_ghost();
        let panes = layout(&t);
        t.move_ghost(Dir::Left);
        // Escape: as if it was never there.
        t.ghost = None;
        assert_eq!(layout(&t), panes);
        t.ghost = Some(Spot::Beside { target: 10, axis: Axis::Horizontal, before: true });
        let id = t.place_ghost().unwrap();
        assert_eq!(t.ghost, None);
        assert_eq!(ids(&t), vec![2, 3, id, 10]);
        assert!(t.root.pane(id).unwrap().show.is_empty());
        assert_eq!(t.focused, id);
    }

    /// Sidebar (2) · 3 · (10 over 11): the user's `AB / AC`.
    fn a_column_split_in_two() -> Tiling {
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        let mut next = t.next_id;
        t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
        t.next_id = next;
        t
    }

    /// The tree's shape and sizes, where each pane is, and what each shows.
    type Snapshot = (Vec<Node>, Vec<(u32, [f32; 4])>, Vec<String>);

    /// Everything Enter could change: see [`Snapshot`].
    fn snapshot(root: &Tile) -> Snapshot {
        let mut shape = Vec::new();
        root.shape(&mut shape);
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        let shows = ids.iter().map(|id| root.pane(*id).unwrap().show.clone()).collect();
        (shape, root.rects(), shows)
    }

    /// Escape, without the host: what `ghost_key` does to the state.
    fn escape(t: &mut Tiling) {
        t.ghost = None;
        t.moving = None;
    }

    /// A fixed walk of arrow keys, `n` long, from `seed`.
    fn walk(seed: u32, n: usize) -> Vec<Dir> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                [Dir::Left, Dir::Right, Dir::Up, Dir::Down][(x >> 16) as usize % 4]
            })
            .collect()
    }

    #[test]
    fn moving_shows_the_result_while_choosing() {
        // Move 11 right, out of the stack: the preview already has the four
        // side by side, all full height, and Enter gives exactly that.
        let mut t = a_column_split_in_two();
        t.focus(11);
        let original = snapshot(&t.root);
        assert!(t.lift());
        assert!(t.move_ghost(Dir::Right));
        let chosen = t.chosen().unwrap();
        assert_eq!(chosen.pane, 11);
        let preview = snapshot(&chosen.tree);
        assert!(preview.1.iter().all(|(_, r)| r[1] == 0. && r[3] == 1.), "{:?}", preview.1);
        assert_eq!(preview.1.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [2, 3, 10, 11]);
        // Nothing real changed yet.
        assert_eq!(snapshot(&t.root), original);
        assert_eq!(t.place_ghost(), Some(11));
        assert_eq!(snapshot(&t.root), preview);
    }

    #[test]
    fn escape_after_any_moves_leaves_the_panes_exactly() {
        for seed in 0..40 {
            let mut t = a_column_split_in_two();
            t.focus([3, 10, 11][seed as usize % 3]);
            let original = snapshot(&t.root);
            let next_id = t.next_id;
            if seed % 2 == 0 {
                assert!(t.lift());
            } else {
                t.ghost = Some(Spot::Beside { target: t.command_pane(), axis: Axis::Horizontal, before: false });
            }
            for dir in walk(seed, 30) {
                t.move_ghost(dir);
                assert!(t.chosen().is_some());
                assert_eq!(snapshot(&t.root), original, "seed {seed}");
            }
            escape(&mut t);
            assert!(t.chosen().is_none());
            assert_eq!(snapshot(&t.root), original, "seed {seed}");
            assert_eq!(t.next_id, next_id);
        }
    }

    #[test]
    fn enter_gives_exactly_the_preview() {
        for seed in 0..40 {
            for moving in [true, false] {
                let mut t = a_column_split_in_two();
                t.focus([3, 10, 11][seed as usize % 3]);
                if moving {
                    assert!(t.lift());
                } else {
                    t.ghost = Some(Spot::Beside { target: t.command_pane(), axis: Axis::Horizontal, before: false });
                }
                for dir in walk(seed + 100, seed as usize % 9) {
                    t.move_ghost(dir);
                }
                let chosen = t.chosen().unwrap();
                let (preview, pane, changed) = (snapshot(&chosen.tree), chosen.pane, chosen.changed);
                assert_eq!(t.place_ghost(), changed.then_some(pane), "seed {seed}");
                assert_eq!(snapshot(&t.root), preview, "seed {seed}, moving {moving}");
                assert_eq!(t.next_id, chosen.next_id);
                assert_eq!(t.focused, pane);
            }
        }
    }

    #[test]
    fn moving_there_and_back_doesnt_drift() {
        // Move 11 out to the right and back under 10, over and over: the
        // sizes come back each time.
        let mut t = a_column_split_in_two();
        let original = snapshot(&t.root).1;
        for _ in 0..20 {
            t.focus(11);
            assert!(t.lift());
            t.ghost = Some(Spot::Edge { axis: Axis::Horizontal, before: false, share: 0.3 });
            assert_eq!(t.place_ghost(), Some(11));
            assert!(t.lift());
            t.ghost = beside(10, Axis::Vertical, false);
            assert_eq!(t.place_ghost(), Some(11));
        }
        let now = snapshot(&t.root).1;
        for ((a, ra), (b, rb)) in original.iter().zip(&now) {
            assert_eq!(a, b);
            assert!(ra.iter().zip(rb).all(|(x, y)| (x - y).abs() < 1e-4), "{ra:?} {rb:?}");
        }
    }

    /// Sidebar (2) · 3 · 10 · 12: three panes side by side.
    fn three_side_by_side() -> Tiling {
        let mut t = two_panes_and_a_ghost();
        t.ghost = None;
        let mut next = t.next_id;
        t.root.insert(10, conv(12), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t
    }

    #[test]
    fn a_moving_pane_comes_back_where_it_started() {
        // The user's report: → then ← in the middle of three.
        let mut t = three_side_by_side();
        t.focus(10);
        let original = snapshot(&t.root);
        assert!(t.lift());
        assert!(t.move_ghost(Dir::Right));
        assert!(t.chosen().unwrap().changed);
        assert!(t.move_ghost(Dir::Left));
        let chosen = t.chosen().unwrap();
        assert!(!chosen.changed);
        assert_eq!(snapshot(&chosen.tree), original);
        // Enter there changes nothing.
        assert_eq!(t.place_ghost(), None);
        assert_eq!(snapshot(&t.root), original);
        assert_eq!((t.ghost, t.moving), (None, None));
    }

    #[test]
    fn every_arrow_and_its_opposite_come_back_to_the_start() {
        let opposite = Dir::opposite;
        // Each layout, its panes, and whether they're all side by side.
        let layouts: [(fn() -> Tiling, &[u32], bool); 3] = [
            (
                || {
                    let mut t = two_panes_and_a_ghost();
                    t.ghost = None;
                    t
                },
                &[3, 10],
                true,
            ),
            (a_column_split_in_two, &[3, 10, 11], false),
            (three_side_by_side, &[3, 10, 12], true),
        ];
        for (make, panes, flat) in layouts {
            for &pane in panes {
                for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                    let mut t = make();
                    t.focus(pane);
                    let original = snapshot(&t.root);
                    assert!(t.lift());
                    if !t.move_ghost(dir) {
                        continue;
                    }
                    let (away, away_spot) = (t.chosen().unwrap(), t.ghost);
                    // Every stop away from the start changes something.
                    assert!(
                        away.changed && !t.leaves_it_as_it_was(t.ghost.unwrap()),
                        "pane {pane} {dir:?}"
                    );
                    assert!(t.move_ghost(opposite(dir)), "pane {pane} {dir:?}");
                    let back = t.chosen().unwrap();
                    assert!(!back.changed, "pane {pane} {dir:?} then back: {:?}", t.ghost);
                    assert_eq!(snapshot(&back.tree), original);
                    // Side by side, geometry alone gets back too.
                    if flat && matches!(dir, Dir::Left | Dir::Right) {
                        t.ghost = away_spot;
                        t.stepped = None;
                        assert!(t.move_ghost(opposite(dir)));
                        assert!(t.is_home(t.ghost.unwrap()), "pane {pane} {dir:?} by geometry: {:?}", t.ghost);
                    }
                }
            }
        }
    }

    #[test]
    fn sidebar_hides_and_comes_back_at_its_width() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.root.set_sizes(1, &[0.3, 0.35, 0.35]);
        t.toggle_sidebar();
        assert_eq!(ids(&t), vec![3, 10]);
        t.toggle_sidebar();
        assert_eq!(ids(&t)[1..], [3, 10]);
        assert_eq!(t.root.pane(ids(&t)[0]).unwrap().show, SIDEBAR);
        let (w, _) = t.root.extent(ids(&t)[0]).unwrap();
        assert!((w - 0.3).abs() < 1e-5, "{w}");
    }

    #[test]
    fn close_reference_keeps_the_last_pane() {
        let mut t = Tiling::default();
        assert!(t.close_reference(SIDEBAR));
        assert_eq!(ids(&t), vec![3]);
        let only = t.root.pane(3).unwrap().show.clone();
        assert!(!t.close_reference(&only));
        assert_eq!(ids(&t), vec![3]);
    }

    #[test]
    fn panes_go_back_and_forward_through_what_they_showed() {
        let mut p = Pane::new(3, "");
        p.navigate("thread:a");
        p.navigate("file:/x");
        p.navigate("thread:b");
        assert!(p.step(false, |_| true));
        assert_eq!(p.show, "file:/x");
        // Gone places are skipped, and forgotten.
        assert!(!p.step(false, |r| r != "thread:a"));
        assert_eq!(p.show, "file:/x");
        assert!(p.step(true, |_| true));
        assert_eq!(p.show, "thread:b");
        assert!(!p.step(true, |_| true));
        // Going somewhere new drops what's ahead.
        p.step(false, |_| true);
        p.navigate("terminal:t1");
        assert!(!p.can_step(true));
        assert_eq!(p.back, vec!["file:/x".to_owned()]);
        // Showing the same thing again isn't a step.
        p.navigate("terminal:t1");
        assert_eq!(p.back.len(), 1);
    }

    /// A pane with tabs "a".."e" (from `shows`), showing `at`.
    fn tabbed(shows: &[&str], at: usize) -> Pane {
        let mut p = Pane::new(3, shows[0]);
        for show in &shows[1..] {
            p.add_tab(show);
        }
        assert!(p.switch_tab(at) || at == shows.len() - 1);
        p
    }

    #[test]
    fn tabs_open_switch_and_keep_their_history() {
        let mut p = Pane::new(3, "a");
        p.navigate("a2");
        p.add_tab("b");
        assert_eq!(p.tab_shows(), ["a2", "b"]);
        assert_eq!(p.current_tab(), 1);
        // A new tab goes right after the shown one.
        p.switch_tab(0);
        p.add_tab("c");
        assert_eq!(p.tab_shows(), ["a2", "c", "b"]);
        // Each tab keeps its own back/forward.
        p.switch_tab(0);
        assert_eq!(p.show, "a2");
        assert!(p.step(false, |_| true));
        assert_eq!(p.show, "a");
        p.switch_tab(2);
        assert!(!p.can_step(false));
        p.switch_tab(0);
        assert!(p.can_step(true));
    }

    #[test]
    fn closing_a_tab_shows_the_next_else_the_one_before() {
        let mut p = tabbed(&["a", "b", "c"], 1);
        assert!(p.close_tab(1));
        assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "c"], "c"));
        assert!(p.close_tab(1));
        assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a"], "a"));
        assert!(!p.close_tab(0), "the last tab stays");
        // Closing one before the shown one keeps showing it.
        let mut p = tabbed(&["a", "b", "c"], 2);
        assert!(p.close_tab(0));
        assert_eq!((p.tab_shows(), p.current_tab()), (vec!["b", "c"], 1));
    }

    #[test]
    fn moving_tabs_keeps_the_shown_one() {
        for from in 0..4 {
            for to in 0..4 {
                for at in 0..4 {
                    let mut p = tabbed(&["a", "b", "c", "d"], at);
                    let shown = p.show.clone();
                    p.move_tab(from, to);
                    let mut want = vec!["a", "b", "c", "d"];
                    let tab = want.remove(from);
                    want.insert(to, tab);
                    assert_eq!(p.tab_shows(), want, "{from}→{to} showing {at}");
                    assert_eq!(p.show, shown);
                    assert_eq!(p.tab_shows()[p.current_tab()], shown);
                }
            }
        }
    }

    #[test]
    fn dropping_a_tab_on_another_lands_beside_it() {
        // a b c d, dragging a: onto c's right half → b c a d.
        let mut p = tabbed(&["a", "b", "c", "d"], 0);
        p.move_tab(0, drop_place(0, 2, DropEdge::Right));
        assert_eq!(p.tab_shows(), ["b", "c", "a", "d"]);
        // d onto b's left half → a d b c.
        let mut p = tabbed(&["a", "b", "c", "d"], 0);
        p.move_tab(3, drop_place(3, 1, DropEdge::Left));
        assert_eq!(p.tab_shows(), ["a", "d", "b", "c"]);
    }

    #[test]
    fn hidden_tabs_can_go_without_touching_the_shown_one() {
        let mut p = tabbed(&["x", "a", "x", "b"], 3);
        assert!(p.retain_hidden_tabs(|s| s != "x"));
        assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "b"], "b"));
    }

    #[test]
    fn tabs_round_trip_through_json() {
        let mut t = Tiling::default();
        let mut p = tabbed(&["thread:a", "file:/b", "terminal:c"], 1);
        p.navigate("file:/b2");
        p.id = 3;
        *t.root.pane_mut(3).unwrap() = p;
        let back = Tiling::from_json(&t.to_json()).unwrap();
        let p = back.root.pane(3).unwrap();
        assert_eq!(p.tab_shows(), ["thread:a", "file:/b2", "terminal:c"]);
        assert_eq!(p.current_tab(), 1);
        assert!(p.can_step(false));
        // Background tabs count for `shows`, and only they are hidden.
        assert!(back.shows("terminal:c"));
        assert_eq!(back.hidden_references(), ["thread:a", "terminal:c"]);
    }

    #[test]
    fn closing_a_reference_closes_its_tabs_first() {
        let mut t = Tiling::default();
        *t.root.pane_mut(3).unwrap() = { let mut p = tabbed(&["thread:a", "terminal:c"], 0); p.id = 3; p };
        // Only the sidebar and this pane: its tab goes, the pane stays.
        assert!(t.close_reference("terminal:c"));
        assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:a"]);
        // The shown tab goes too, quietly (no host calls), and the next one shows.
        *t.root.pane_mut(3).unwrap() = { let mut p = tabbed(&["thread:a", "terminal:c", "file:/d"], 1); p.id = 3; p };
        assert!(t.close_reference("terminal:c"));
        let p = t.root.pane(3).unwrap();
        assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["thread:a", "file:/d"], "file:/d"));
        // A pane's last tab isn't closed by it (the pane is, when it isn't the last).
        assert!(!t.close_reference("thread:x"));
    }

    #[test]
    fn history_round_trips_through_json() {
        let mut p = Pane::new(3, "thread:a");
        p.navigate("thread:b");
        p.navigate("thread:c");
        p.step(false, |_| true);
        let back = Tile::from_json(&Value::parse(&Tile::Pane(p.clone()).to_json().to_string()).unwrap()).unwrap();
        let Tile::Pane(q) = back else { panic!() };
        assert_eq!((q.show, q.back, q.forward), (p.show, p.back, p.forward));
    }

    #[test]
    fn round_trips_through_json() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
        t.root.pane_mut(10).unwrap().show = "thread:abc".into();
        let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
        assert_eq!(ids(&back), ids(&t));
        assert_eq!(back.root.pane(10).unwrap().show, "thread:abc");
        assert!(back.next_id > 10);
    }

    #[test]
    fn reads_tiles_saved_before_references() {
        let old = r#"{"root":{"split":1,"axis":"horizontal","sizes":[0.2,0.8],"children":[
            {"pane":2,"panel":"hal.sidebar/threads"},{"pane":3,"conversation":null},{"pane":4,"conversation":"abc"}]},
            "focused":4}"#;
        let t = Tiling::from_json(&Value::parse(old).unwrap()).unwrap();
        let shows: Vec<String> = ids(&t).iter().map(|id| t.root.pane(*id).unwrap().show.clone()).collect();
        assert_eq!(shows, ["panel:hal.sidebar/threads", "thread:", "thread:abc"]);
        assert_eq!(t.recent, [4]);
    }

    #[test]
    fn open_reveals_replaces_or_splits() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.focus(10);
        t.focus(3);
        // Already shown: focus it, nothing moves.
        assert!(t.place("thread:t10", Placement::Auto));
        assert_eq!((t.focused, ids(&t).len()), (10, 3));
        // Not shown: replaces the pane used last.
        t.place("file:/a.rs", Placement::Auto);
        assert_eq!(t.root.pane(10).unwrap().show, "file:/a.rs");
        // Never the sidebar, even when it was used last.
        t.focus(2);
        t.place("thread:x", Placement::Replace);
        assert_eq!(t.root.pane(2).unwrap().show, SIDEBAR);
        assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
        // Beside: a new pane next to the one used last.
        t.place("thread:y", Placement::Beside);
        assert_eq!(ids(&t).len(), 4);
        assert_eq!(t.root.pane(t.focused).unwrap().show, "thread:y");
    }

    #[test]
    fn put_lands_where_told_and_leaves_the_focus() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.focus(10);
        let (focused, recent) = (t.focused, t.recent.clone());
        // Into a named pane: shown there instead.
        assert_eq!(t.put("thread:a", How::Auto, Some(3)), Ok(3));
        assert_eq!(t.root.pane(3).unwrap().show, "thread:a");
        // A new tab there.
        assert_eq!(t.put("file:/x.rs", How::Tab, Some(3)), Ok(3));
        assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:a", "file:/x.rs"]);
        // A tab that shows it comes to the front rather than another.
        assert_eq!(t.put("thread:a", How::Auto, Some(3)), Ok(3));
        let p = t.root.pane(3).unwrap();
        assert_eq!((p.show.as_str(), p.tab_count()), ("thread:a", 2));
        // Beside: a pane of its own, next to it.
        let id = t.put("thread:b", How::Beside, Some(3)).unwrap();
        assert!(id != 3 && t.root.pane(id).unwrap().show == "thread:b");
        // No pane named: the one `open` would use.
        assert_eq!(t.put("thread:c", How::Replace, None), Ok(10));
        assert_eq!(t.put("thread:c", How::Auto, None), Ok(10));
        // The sidebar shows nothing else; a pane that isn't here.
        assert!(t.put("thread:d", How::Tab, Some(2)).is_err());
        assert!(t.put("thread:d", How::Auto, Some(99)).is_err());
        // None of it moved the focus, or what `open` uses next.
        assert_eq!((t.focused, t.recent.clone()), (focused, recent));
    }

    #[test]
    fn show_instead_follows_one_pane() {
        let mut t = Tiling::default();
        t.focus(3);
        // Nothing shows the old file: beside.
        assert!(t.show_instead("file:/old.rs", "file:/a.rs"));
        let preview = t.focused;
        assert_eq!(ids(&t).len(), 3);
        // The pane showing the old one takes the new one, even after
        // another pane was used.
        t.focus(3);
        assert!(t.show_instead("file:/a.rs", "file:/b.rs"));
        assert_eq!((t.focused, ids(&t).len()), (preview, 3));
        assert_eq!(t.root.pane(preview).unwrap().show, "file:/b.rs");
        assert_eq!(t.root.pane(preview).unwrap().back, vec!["file:/a.rs".to_owned()]);
        // One shown already is just revealed.
        t.focus(3);
        assert!(t.show_instead("file:/zzz.rs", "file:/b.rs"));
        assert_eq!((t.focused, ids(&t).len()), (preview, 3));
    }

    #[test]
    fn beside_splits_across_the_longer_side() {
        let mut t = Tiling::default();
        // Pane 3 is 80% wide: split right.
        t.focus(3);
        t.place("thread:a", Placement::Beside);
        let a = t.focused;
        assert!(matches!(&t.root, Tile::Split { axis: Axis::Horizontal, children, .. } if children.len() == 3));
        // Now 40% wide and full height (0.64 vs 1 at 16:10): split down.
        t.place("thread:b", Placement::Beside);
        let (w, h) = t.root.extent(t.focused).unwrap();
        assert!((w - 0.4).abs() < 1e-5 && (h - 0.5).abs() < 1e-5, "{w} {h}");
        assert_eq!(t.root.extent(a).unwrap().1, 0.5);
    }

    #[test]
    fn pane_commands_skip_the_sidebar() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.focus(10);
        // A click in the sidebar focuses it, but ⌘D/⌘W keep acting on 10.
        t.focus(2);
        assert_eq!(t.command_pane(), 10);
        t.focus(3);
        assert_eq!(t.command_pane(), 3);
        // Other panels (a terminal, Files) are targets like any pane.
        t.root.pane_mut(10).unwrap().show = "panel:hal.terminal/terminal".into();
        t.focus(10);
        assert_eq!(t.command_pane(), 10);
        t.focus(2);
        assert_eq!(t.command_pane(), 10);
        // Only the sidebar left: the sidebar.
        let mut only = Tiling::default();
        only.root.take(3);
        only.focus(2);
        assert_eq!(only.command_pane(), 2);
    }

    #[test]
    fn clicking_a_header_focuses_its_pane() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
        t.next_id = next;
        t.focus(3);
        t.ghost = Some(Spot::Beside { target: 3, axis: Axis::Horizontal, before: false });
        assert!(t.focus_pane(10));
        assert_eq!((t.focused, t.recent.first(), t.ghost.is_none()), (10, Some(&10), true));
        // Again: nothing changes. A pane that's gone isn't focused.
        assert!(!t.focus_pane(10));
        assert!(!t.focus_pane(99));
        assert_eq!(t.focused, 10);
    }

    #[test]
    fn a_picker_taking_the_keyboard_makes_its_pane_the_target() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, ""), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        // Split, then focus went back to the old pane (⌘K closing).
        t.focus(10);
        t.focus(3);
        t.ghost = Some(Spot::Beside { target: 3, axis: Axis::Horizontal, before: false });
        assert!(t.handle(&UiEvent::InputFocus((filter_id(10), true))));
        assert_eq!((t.focused, t.recent.first(), t.ghost.is_some()), (10, Some(&10), true));
        // Again, losing it, or another plugin's field: nothing changes.
        assert!(!t.handle(&UiEvent::InputFocus((filter_id(10), true))));
        assert!(!t.handle(&UiEvent::InputFocus((filter_id(3), false))));
        assert!(!t.handle(&UiEvent::InputFocus(("composer:t3".into(), true))));
        assert!(!t.handle(&UiEvent::InputFocus((filter_id(99), true))));
        // A sidebar click opens the thread in the new pane.
        t.place("thread:x", Placement::Auto);
        assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
    }

    /// The header's own click (its root node, last in the wire format).
    fn header_click(t: &Tiling, pane: u32, top: bool) -> Option<String> {
        let cx = Ctx { catalog: Vec::new(), recent: OnceCell::new(), active: OnceCell::new(), live: OnceCell::new(), open: Vec::new(), panes: 3, focused: 3, ghost: None, widths: Vec::new() };
        let nodes = t.header(t.root.pane(pane).unwrap(), top, false, &cx).into_nodes();
        nodes.last().unwrap().on.iter().find(|h| h.event == EventKind::Click).map(|h| h.action.clone())
    }

    #[test]
    fn headers_of_panes_that_arent_conversations_take_clicks() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
        t.root.insert(3, Pane::new(11, ""), Axis::Vertical, false, &mut next);
        assert_eq!(header_click(&t, 10, false).as_deref(), Some("tile-focus-pane:10"));
        assert_eq!(header_click(&t, 11, false).as_deref(), Some("tile-focus-pane:11"));
        // Along the window's top too, where the row inside drags the window.
        assert_eq!(header_click(&t, 10, true).as_deref(), Some("tile-focus-pane:10"));
        // A conversation's header view tells the host itself.
        assert_eq!(header_click(&t, 3, false), None);
    }

    fn item(reference: &str, title: &str) -> CatalogItem {
        CatalogItem {
            plugin: "hal".into(),
            entry: CatalogEntry { reference: reference.into(), title: title.into(), icon: None, detail: None, busy: false, status: None },
        }
    }

    fn refs<'a>(rows: &[PickRow<'a>]) -> Vec<&'a str> {
        rows.iter()
            .map(|r| match r.pick {
                Pick::NewThread => "new",
                Pick::Item(i) => i.entry.reference.as_str(),
            })
            .collect()
    }

    /// Ranked only by where the user went: nothing live, nothing open.
    fn visited<'a>(recent: &'a [String], active: Option<&'a str>) -> Ranking<'a> {
        Ranking { recent, active, live: &[], open: &[] }
    }

    #[test]
    fn picker_lists_new_then_recent_then_panels_open_and_conversations() {
        let mut catalog: Vec<CatalogItem> = (0..40).map(|n| item(&format!("thread:t{n}"), &format!("Thread {n}"))).collect();
        catalog.push(item("panel:hal.composer/composer", "Composer"));
        catalog.push(item("panel:hal.files/files", "Files"));
        catalog.push(item("terminal:term-1", "zsh"));
        catalog.push(item("terminal:term-2", "zsh"));
        // Went to term-2, then t5, then Files; t3 is active.
        let recent: Vec<String> = ["panel:hal.files/files", "thread:t5", "terminal:term-2", "gone:x"].map(String::from).into();
        let rows = picker_items(&catalog, "", &visited(&recent, Some("thread:t3")));
        let all = refs(&rows);
        assert_eq!(&all[..5], ["new", "thread:t3", "panel:hal.files/files", "thread:t5", "terminal:term-2"]);
        assert_eq!(rows[1].section, Section::Recent);
        // Then what's left: the terminal, then 30 conversations (not the recent ones).
        assert_eq!(all[5], "terminal:term-1");
        assert_eq!(all[6], "thread:t0");
        assert_eq!(all.len(), 6 + SHOWN_CONVERSATIONS);
        assert!(!all[6..].contains(&"thread:t3") && !all[6..].contains(&"thread:t5"));
        // Searching looks through everything; recent wins a close call.
        assert_eq!(refs(&picker_items(&catalog, "thread 39", &visited(&recent, None)))[0], "thread:t39");
        assert_eq!(refs(&picker_items(&catalog, "zsh", &visited(&recent, None)))[..2], ["terminal:term-2", "terminal:term-1"]);
        assert_eq!(refs(&picker_items(&catalog, "new thr", &visited(&recent, None)))[0], "new");
        assert!(picker_items(&catalog, "composer", &visited(&recent, None)).is_empty());
    }

    #[test]
    fn picker_leaves_out_what_is_open_and_lists_live_threads_first() {
        let catalog: Vec<CatalogItem> = ["thread:a", "thread:b", "thread:c", "thread:d", "thread:e", "panel:hal.files/files"]
            .into_iter()
            .map(|r| item(r, r))
            .collect();
        // Went to Files, then a, then b; d and e are live (e started last);
        // a and e are shown in a pane already.
        let recent: Vec<String> = ["panel:hal.files/files", "thread:a", "thread:b"].map(String::from).into();
        let live: Vec<String> = ["thread:e", "thread:d"].map(String::from).into();
        let open: Vec<String> = ["thread:a", "thread:e"].map(String::from).into();
        let ranking = Ranking { recent: &recent, active: Some("thread:a"), live: &live, open: &open };
        let rows = picker_items(&catalog, "", &ranking);
        // What's open is still listed with its kind, to go to.
        assert_eq!(refs(&rows), ["new", "thread:d", "panel:hal.files/files", "thread:b", "thread:a", "thread:c", "thread:e"]);
        assert_eq!(rows.iter().map(|r| r.section).collect::<Vec<_>>()[..4], [
            Section::Actions,
            Section::Live,
            Section::Recent,
            Section::Recent,
        ]);
        assert!(rows[4..].iter().all(|r| r.section == Section::Conversations));
        // A live thread you were in lately is listed once, as live.
        let live: Vec<String> = vec!["thread:b".into()];
        let ranking = Ranking { recent: &recent, active: None, live: &live, open: &[] };
        let rows = picker_items(&catalog, "", &ranking);
        assert_eq!(refs(&rows)[..5], ["new", "thread:b", "panel:hal.files/files", "thread:a", "thread:c"]);
        assert_eq!(rows[1].section, Section::Live);
        // Searching ranks a live thread like a recent one, open or not.
        let live: Vec<String> = vec!["thread:e".into()];
        let ranking = Ranking { recent: &[], active: None, live: &live, open: &open };
        assert_eq!(refs(&picker_items(&catalog, "thread", &ranking))[0], "thread:e");
    }

    #[test]
    fn picking_what_another_pane_shows_goes_there() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.pane_mut(3).unwrap().show = "thread:a".into();
        t.root.insert(3, Pane::new(10, "terminal:x"), Axis::Horizontal, false, &mut next);
        t.root.insert(10, Pane::new(11, ""), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        // From the new, empty pane: it closes and the pane showing it is focused.
        assert_eq!(t.jump_from(11, "thread:a"), Jump::Here(3));
        assert!(t.root.pane(11).is_none());
        assert_eq!(t.command_pane(), 3);
        // From a pane that shows something: it stays as it was.
        assert_eq!(t.jump_from(10, "thread:a"), Jump::Here(3));
        assert_eq!(t.root.pane(10).unwrap().show, "terminal:x");
        // From a new tab: the tab closes, and the pane's other tab showing it
        // comes to the front.
        t.root.pane_mut(10).unwrap().add_tab("");
        assert_eq!(t.jump_from(10, "terminal:x"), Jump::Here(10));
        assert_eq!(t.root.pane(10).unwrap().tab_shows(), ["terminal:x"]);
        // Another workspace shows it: the workspaces go there.
        t.elsewhere = vec!["thread:z".into()];
        t.root.pane_mut(10).unwrap().add_tab("");
        assert_eq!(t.jump_from(10, "thread:z"), Jump::Elsewhere { closed: true });
        assert_eq!(t.take_jump().as_deref(), Some("thread:z"));
        assert_eq!(t.root.pane(10).unwrap().tab_shows(), ["terminal:x"]);
        // What the pane shows itself, or nothing else does: shown right there.
        assert_eq!(t.jump_from(10, "terminal:x"), Jump::No);
        assert_eq!(t.jump_from(10, "thread:new"), Jump::No);
        assert_eq!(t.take_jump(), None);
    }

    #[test]
    fn launchers_follow_new_thread_and_are_never_places() {
        let catalog = vec![
            item("thread:t1", "Thread 1"),
            item("terminal:term-1", "zsh"),
            item("terminal:new", "New terminal"),
            item("about:new", "New web page"),
        ];
        // Even if one was visited, it's listed as a launcher, not as recent.
        let recent: Vec<String> = ["about:new", "terminal:term-1"].map(String::from).into();
        let rows = picker_items(&catalog, "", &visited(&recent, None));
        assert_eq!(refs(&rows)[..4], ["new", "terminal:new", "about:new", "terminal:term-1"]);
        assert!(rows[..3].iter().all(|r| r.section == Section::Actions));
        assert_eq!(refs(&picker_items(&catalog, "web page", &visited(&recent, None)))[0], "about:new");
        // A pane that showed one has no history of it.
        let mut pane = Pane::new(1, "about:new");
        pane.navigate("about:blank#1");
        assert!(pane.back.is_empty());
        assert!(is_launcher("terminal:new") && !is_launcher("terminal:term-1") && !is_launcher("new"));
    }

    #[test]
    fn picker_rows_count_the_section_headings() {
        let catalog = vec![
            item("thread:a", "A"),
            item("thread:b", "B"),
            item("panel:hal.files/files", "Files"),
            item("terminal:t1", "zsh"),
        ];
        let recent = vec!["thread:b".to_owned()];
        let rows = picker_items(&catalog, "", &visited(&recent, None));
        assert_eq!(refs(&rows), ["new", "thread:b", "panel:hal.files/files", "terminal:t1", "thread:a"]);
        // New (no heading), Recent: [heading, B], Panels: [heading, Files],
        // Open: [heading, zsh], Conversations: [heading, A].
        assert_eq!((0..5).map(|ix| picker_row(&rows, ix, false)).collect::<Vec<_>>(), vec![0, 1, 3, 5, 7]);
        assert_eq!(picker_row(&rows, 3, true), 3);
    }

    #[test]
    fn picker_fields_name_their_pane() {
        assert_eq!(picker_input(&filter_id(7)), Some(7));
        assert_eq!(picker_input("composer:abc"), None);
    }

    #[test]
    fn a_new_thread_fills_the_pane_waiting_for_it() {
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, ""), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.awaiting_thread = Some(10);
        // Even a thread another pane shows goes in the waiting pane.
        t.root.pane_mut(3).unwrap().show = "thread:x".into();
        assert!(t.thread_activated("x"));
        assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
        assert_eq!((t.focused, t.awaiting_thread), (10, None));
    }

    #[test]
    fn a_new_thread_replaces_the_focused_panel() {
        let mut t = Tiling::default();
        let tasks = "panel:me.tasks/tasks";
        t.place(tasks, Placement::Auto);
        let panel = t.focused;
        assert_eq!(t.root.pane(panel).unwrap().show, tasks);
        // ⌘N with the Tasks pane focused: the thread replaces it there.
        assert!(t.fill_focused_panel("thread:x"));
        assert_eq!((t.focused, t.root.pane(panel).unwrap().show.as_str()), (panel, "thread:x"));
        assert_eq!(t.root.pane(3).unwrap().show, "thread:");
        assert!(t.root.pane_mut(panel).unwrap().step(false, |_| true));
        assert_eq!(t.root.pane(panel).unwrap().show, tasks);
        // A thread shown already: left to `open`, which focuses it.
        t.root.pane_mut(3).unwrap().show = "thread:y".into();
        assert!(!t.fill_focused_panel("thread:y"));
        // A conversation pane or the sidebar focused: left to `open`, which
        // never replaces the panel.
        t.focus(3);
        assert!(!t.fill_focused_panel("thread:z"));
        t.focus(panel);
        t.focus(2);
        assert!(!t.fill_focused_panel("thread:z"));
        assert_eq!(t.root.pane(panel).unwrap().show, tasks);
    }

    #[test]
    fn panels_never_replace_content() {
        let mut t = Tiling::default();
        t.focus(3);
        // A panel gets a pane of its own; the conversation stays.
        t.place("panel:hal.files/files", Placement::Auto);
        assert_eq!(ids(&t).len(), 3);
        assert_eq!(t.root.pane(3).unwrap().show, "thread:");
        // Asked for again: it's focused, nothing moves.
        let files = t.focused;
        t.focus(3);
        assert!(t.place("panel:hal.files/files", Placement::Replace));
        assert_eq!((t.focused, ids(&t).len()), (files, 3));
        // The sidebar, once hidden, docks back on the left.
        t.toggle_sidebar();
        assert!(t.showing(SIDEBAR).is_none());
        t.place(SIDEBAR, Placement::Auto);
        assert_eq!(t.root.pane(ids(&t)[0]).unwrap().show, SIDEBAR);
        assert_eq!(t.root.pane(3).unwrap().show, "thread:");
    }

    #[test]
    fn titles_never_show_bare_ids() {
        let cx = Ctx { catalog: Vec::new(), recent: OnceCell::new(), active: OnceCell::new(), live: OnceCell::new(), open: Vec::new(), panes: 1, focused: 0, ghost: None, widths: Vec::new() };
        assert_eq!(cx.title("terminal:term-2"), "Terminal");
        assert_eq!(cx.title("file:/a/b/c.rs"), "c.rs");
        assert_eq!(cx.title("panel:hal.files/files"), "files");
        assert_eq!(cx.title("me.todo:42"), "todo");
    }

    #[test]
    fn dropped_references_replace_or_split() {
        let mut t = Tiling::default();
        assert!(t.drop_reference("thread:x", 3, DropEdge::Center));
        assert_eq!(t.root.pane(3).unwrap().show, "thread:x");
        assert!(t.drop_reference("terminal:term-1", 3, DropEdge::Bottom));
        assert_eq!(ids(&t), vec![2, 3, t.focused]);
        assert_eq!(t.root.pane(t.focused).unwrap().show, "terminal:term-1");
        assert!(!t.drop_reference("not a reference", 3, DropEdge::Center));
        assert!(!t.drop_reference("thread:y", 99, DropEdge::Center));
    }

    #[test]
    fn open_with_only_fixed_panels_splits() {
        let mut t = Tiling::default();
        t.root.pane_mut(3).unwrap().show = "panel:hal.files/files".into();
        t.place("thread:x", Placement::Auto);
        assert_eq!(ids(&t).len(), 3);
        assert_eq!(t.root.pane(t.focused).unwrap().show, "thread:x");
    }

    fn shows(t: &Tiling) -> Vec<String> {
        ids(t).iter().map(|id| t.root.pane(*id).unwrap().show.clone()).collect()
    }

    fn arrangement_of(t: &Tiling) -> Arrangement {
        t.root.arrangement()
    }

    #[test]
    fn presets_arrange_the_conversation_and_keep_the_sidebar() {
        let threads = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        // Sidebar · thread:c · a terminal, focus on c.
        let mut t = Tiling::default();
        t.root.pane_mut(3).unwrap().show = "thread:c".into();
        t.root.pane_mut(3).unwrap().back.push("thread:old".into());
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, "terminal:7"), Axis::Vertical, false, &mut next);
        t.next_id = next;
        t.focus(3);

        t.arrange(Preset::One, Some("a"), &threads);
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:c"]);
        // The conversation's pane is kept, history and all, and focused.
        assert_eq!(t.focused, 3);
        assert_eq!(t.root.pane(3).unwrap().back, vec!["thread:old".to_owned()]);
        assert!(near(t.root.extent(2).unwrap().0, 0.2));

        t.arrange(Preset::SideBySide, Some("a"), &threads);
        // The second: the active thread, since no other pane shows one.
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", "thread:a"]);
        assert_eq!(arrangement_of(&t), Arrangement::Split(Axis::Horizontal, vec![
            Arrangement::Pane(2), Arrangement::Pane(3), Arrangement::Pane(ids(&t)[2]),
        ]));
        assert!(near(t.root.extent(3).unwrap().0, 0.4));

        t.arrange(Preset::TerminalBelow, Some("a"), &threads);
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", TERMINAL]);
        // The new terminal it asks for goes below, not in place of the conversation.
        t.place("terminal:9", Placement::Beside);
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", "terminal:9"]);
        assert_eq!(t.focused, 3);
        let Arrangement::Split(Axis::Horizontal, kids) = arrangement_of(&t) else { panic!() };
        assert!(matches!(&kids[1], Arrangement::Split(Axis::Vertical, _)));

        t.arrange(Preset::FilesBeside, None, &threads);
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", FILES]);
        assert_eq!(t.focused, 3);
    }

    #[test]
    fn presets_reuse_a_shown_terminal_and_work_without_the_sidebar() {
        let mut t = Tiling::default();
        t.toggle_sidebar();
        assert_eq!(ids(&t), vec![3]);
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, "terminal:7"), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.arrange(Preset::TerminalBelow, None, &[]);
        // No thread anywhere: the pane stands for the active one.
        assert_eq!(shows(&t), vec!["thread:", "terminal:7"]);
        assert_eq!(ids(&t), vec![3, 10]);
        // Nothing for a second conversation: an empty pane, picking.
        t.arrange(Preset::SideBySide, None, &[]);
        assert_eq!(shows(&t), vec!["thread:", ""]);
        // The tabbed panel, shown already, is kept as it is: no new terminal.
        let mut next = t.next_id;
        let last = ids(&t)[1];
        t.root.insert(last, Pane::new(next + 10, TERMINAL), Axis::Horizontal, false, &mut next);
        t.next_id = next + 11;
        t.arrange(Preset::TerminalBelow, None, &[]);
        assert_eq!(shows(&t), vec!["thread:", TERMINAL]);
        assert_eq!(t.awaiting_terminal, None);
    }

    #[test]
    fn presets_take_the_second_conversation_from_another_pane() {
        let mut t = Tiling::default();
        t.root.pane_mut(3).unwrap().show = "thread:x".into();
        let mut next = t.next_id;
        t.root.insert(3, Pane::new(10, "thread:y"), Axis::Vertical, false, &mut next);
        t.next_id = next;
        t.focus(10);
        t.arrange(Preset::SideBySide, Some("z"), &["z".into()]);
        assert_eq!(shows(&t), vec![SIDEBAR, "thread:y", "thread:x"]);
        assert_eq!(ids(&t), vec![2, 10, 3]);
    }

    #[test]
    fn equalize_counts_nested_panes_and_keeps_the_sidebar() {
        // Sidebar · a · (b over (c | d)).
        let mut t = Tiling::default();
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
        t.root.insert(11, conv(12), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.root.set_sizes(1, &[0.25, 0.6, 0.15]);
        assert!(t.equalize());
        let w = |id| t.root.extent(id).unwrap().0;
        let h = |id| t.root.extent(id).unwrap().1;
        assert!(near(w(2), 0.25));
        // a's column holds one pane across, the other two: a, c and d as wide.
        assert!(near(w(3), 0.25) && near(w(11), 0.25) && near(w(12), 0.25));
        assert!(near(w(10), 0.5));
        assert!(near(h(10), 0.5) && near(h(11), 0.5));
        // Already equal: nothing to do.
        assert!(!t.equalize());
    }

    #[test]
    fn flipping_turns_the_split_and_keeps_the_sidebar_docked() {
        let mut t = Tiling::default();
        // Sidebar and one pane: nothing to flip.
        assert!(!t.flip_split());
        let mut next = t.next_id;
        t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.focus(3);
        // Sidebar · a · b → sidebar · (a over b).
        assert!(t.flip_split());
        assert_eq!(
            arrangement_of(&t),
            Arrangement::Split(Axis::Horizontal, vec![
                Arrangement::Pane(2),
                Arrangement::Split(Axis::Vertical, vec![Arrangement::Pane(3), Arrangement::Pane(10)]),
            ])
        );
        assert!(near(t.root.extent(2).unwrap().0, 0.2));
        assert!(near(t.root.extent(3).unwrap().1, 0.5));
        // And back.
        assert!(t.flip_split());
        assert_eq!(
            arrangement_of(&t),
            Arrangement::Split(Axis::Horizontal, vec![Arrangement::Pane(2), Arrangement::Pane(3), Arrangement::Pane(10)])
        );
        assert!(near(t.root.extent(3).unwrap().0, 0.4) && near(t.root.extent(2).unwrap().0, 0.2));
    }

}
