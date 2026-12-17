//! The tiling layout: panes split as deep as you like, in any direction.
//!
//! Each pane shows a reference: `thread:<id>` (a conversation), `panel:<id>`
//! (any plugin's panel), or anything else a plugin can show (`file:`,
//! `terminal:`…). Drag a pane by its name onto another pane's edge to move it
//! there, or onto its header or center to make it a tab; drag a divider to resize; use the
//! pane's buttons and menu to split, close or change what it shows.
//! ⌘P adds a ghost pane that the arrow keys move about, like a tiling window
//! manager (see `move_ghost`); Enter puts it there and opens its picker.
//! ⇧⌘P (Pane: Move) lifts the focused pane into the same ghost to move it.
//! Pane: Move to another workspace… carries it to another workspace's tree
//! in the ghost (see `crate::workspaces`).
//! While choosing, the panes are drawn as Enter would leave them (see
//! `chosen`), but the real tree doesn't change until Enter.
//!
//! `open` requests land here: a pane that already shows the reference is
//! focused; otherwise it replaces what the last used pane shows (never a
//! fixed panel such as the sidebar), else it gets a new pane.
//!
//! Each pane remembers what it showed before, like a browser tab: ⌘[ and ⌘]
//! go back and forward through it.
//!
//! Here: the types (panes, tabs, the tree) and what's in the tree. By concern:
//! `tree` (inserting, taking, measuring), `focus` (which pane acts, the arrow
//! keys), `focus_mode` (⇧⌘F: one pane alone), `open` (showing references, new threads, closing), `tabs`, `sizes`
//! (Equalize, Flip split, the sidebar), `resize` (moving dividers with the keys), `presets`, `ghost` (⌘P), `picker`, `events`
//! (clicks, drags, the pane menu), `undo` (⌘Z reopens what was closed),
//! `render`, `persist`. `tests/` follows suit.

use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap},
};

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::{TITLEBAR_H, title_row_left, title_row_right};

mod drag;
mod events;
mod focus;
mod focus_mode;
pub(crate) use focus_mode::{CONVERSATION_WIDTH, read_conversation_width};
mod ghost;
mod hand_over;
mod minimised;
pub(crate) use minimised::status_rank;
mod open;
mod persist;
mod picker;
mod presets;
mod render;
mod resize;
mod sizes;
mod tabs;
#[cfg(test)]
mod tests;
mod tree;
mod undo;
mod unsaved;

pub use self::ghost::{GHOST_INPUT, Landed};
pub(crate) use self::open::project_holding;
use self::{
    drag::*,
    focus::*,
    ghost::*,
    minimised::*,
    picker::*,
    render::*,
    resize::*,
    tabs::*,
    tree::*,
    undo::{Closed, History},
};
pub use self::{
    drag::{DRAG_DRAWN, DRAG_PREFIXES, DRAG_WATCH, GLIDE_PREFIX, REF_DRAWN, REF_HOVER},
    focus::Dir,
    minimised::{MINIMISE_ICON, MINIMISE_ICON_SVG, MinimisedPane},
    open::after_replace_in_pane,
    picker::{clear_file_search, is_launcher},
    presets::Preset,
    render::{CatalogIndex, Statuses, title_of},
    resize::focus_resize_field,
    unsaved::refresh as refresh_unsaved,
};

const SIDEBAR: &str = "panel:hal.sidebar/threads";
/// The sidebar's New thread and Open folder, mounted in its pane's header.
const SIDEBAR_HEADER: &str = "hal.sidebar/header";
/// The sidebar header's left padding: what its 44 px height leaves above
/// the sidebar's 28 px search field, so the field is inset evenly.
const SIDEBAR_INSET: f32 = (TITLEBAR_H - 28.) / 2.;

/// "New terminal" (the terminal plugin starts a shell in a pane showing it),
/// and the file tree, for the presets.
const TERMINAL: &str = "terminal:new";
/// The terminal plugin's tabbed panel, gone since terminals became panes:
/// a saved pane showing it starts a terminal instead ([`TERMINAL`]).
const OLD_TERMINAL_PANEL: &str = "panel:hal.terminal/terminal";
/// The panels of this repository's old Tasks plugin, gone since its tracker
/// moved to GitHub Issues: a saved pane showing one shows the issues instead
/// ([`ISSUES`]).
const OLD_TASKS_PANELS: &str = "panel:halicarnassus.tasks/";
/// The GitHub PR plugin's Issues pane.
const ISSUES: &str = "panel:hal.github-pr/issues";

const FILES: &str = "panel:hal.files/files";

const HEADER: &str = "hal.conversation/header";
/// An empty pane's picker, mounted as its own view so pressing anywhere inside
/// it focuses the pane on mouse-down just like every other mounted pane.
pub(crate) const PICKER_PANEL: &str = "picker";
pub(crate) const PICKER: &str = "hal.layouts/picker";
/// Viewer kind that keeps [`PICKER`] out of `host::catalog()`.
pub(crate) const PICKER_KIND: &str = "hal.layouts.picker";

/// Panels that only make sense as part of a conversation pane.
const CONVERSATION_PARTS: [&str; 4] = [
    "hal.conversation/header",
    "hal.conversation/transcript",
    "hal.conversation/thread",
    "hal.composer/composer",
];

/// Below this width (px) a pane's header drops its split buttons (⌘D and ⇧⌘D
/// still split it).
const CRAMPED_BELOW: f32 = 240.;

/// Below this width (px) a pane's header keeps only its ✕.
const SLIVER_BELOW: f32 = 80.;

/// Header height of panes without a tab strip above them.
/// As tall as the title bar, so the title sits as far below the pane's top
/// edge as it is in from its left (the header's 16px left padding).
const PANE_HEADER_H: f32 = TITLEBAR_H;

/// Header height when a tab strip sits directly above it.
const SUB_HEADER_H: f32 = 32.;

/// The room (px) a conversation's header always keeps beside its title,
/// however long that is: enough for its status and the drawer's button.
/// The title truncates first.
const CONVERSATION_CONTROLS_MIN_W: f32 = 64.;

/// More room (px) it keeps in a pane that isn't cramped: enough for quiet
/// mode's button.
const QUIET_BUTTON_W: f32 = 34.;

/// A pane's tab strip: always as tall as the title bar so tabs sit at the
/// same vertical inset as single-tab headers and adjacent panes' titles.
const TAB_STRIP_H: f32 = TITLEBAR_H;

/// Left/right padding of a pane's tab strip: matches the vertical inset
/// around its 24 px tab pills (`(44 - 24) / 2 = 10 px`).
const TAB_STRIP_INSET: f32 = (TAB_STRIP_H - 24.) / 2.;

const MAX_TAB_W: f32 = 180.;
const LOCAL_TAB_MIN_W: f32 = 96.;

/// Panes are islands: rounded, with a gap between them and round the layout.
/// The focused one's frame is lit.
const ISLAND_GAP: f32 = 8.;
const ISLAND_RADIUS: f32 = 10.;

const MIN_PANE: f32 = 160.;

/// The sidebar's share of the window when it comes back and we don't know better.
const SIDEBAR_SHARE: f32 = 0.2;

/// How far back a pane remembers what it showed.
const MAX_HISTORY: usize = 30;

/// How many panes ⌃-digit reaches: ⌃1…⌃9, then ⌃0 for the tenth.
pub const PANE_NUMBERS: usize = 10;

/// How many tabs ⌘-digit reaches: ⌘1…⌘9, then ⌘0 for the tenth.
pub const TAB_NUMBERS: usize = 10;

/// A pane's tab that isn't the one shown: what it shows and its history.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tab {
    show: String,
    back: Vec<String>,
    forward: Vec<String>,
    /// The name the user gave it (its right-click menu, Pane: Rename tab).
    name: Option<TabName>,
}

/// A name the user gave a tab, for what it showed then: the strip shows it
/// instead of that thing's title while the tab shows it (again, after ⌘[),
/// and the title otherwise, so a tab never wears a name meant for
/// something it no longer shows.
#[derive(Clone, Debug, PartialEq)]
struct TabName {
    text: String,
    /// The reference it names.
    of: String,
}

impl TabName {
    /// The name, if it's for `show`.
    fn for_show<'a>(name: Option<&'a TabName>, show: &str) -> Option<&'a str> {
        name.filter(|n| n.of == show).map(|n| n.text.as_str())
    }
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
    /// The shown tab's name, if the user gave it one (see [`TabName`]).
    name: Option<TabName>,
    /// Its other tabs, in strip order (the shown one left out).
    tabs: Vec<Tab>,
    /// Where the shown tab sits in the strip.
    at: usize,
}

impl Pane {
    fn new(id: u32, show: impl Into<String>) -> Self {
        Pane {
            id,
            show: show.into(),
            back: Vec::new(),
            forward: Vec::new(),
            name: None,
            tabs: Vec::new(),
            at: 0,
        }
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len() + 1
    }

    /// The shown tab's place in the strip.
    pub fn current_tab(&self) -> usize {
        self.at
    }

    /// What its tabs' Back and Forward lead to (⌘[ and ⌘]).
    fn history_shows(&self) -> impl Iterator<Item = &str> {
        let own = self.back.iter().chain(&self.forward);
        let tabs = self.tabs.iter().flat_map(|t| t.back.iter().chain(&t.forward));
        own.chain(tabs).map(String::as_str)
    }

    /// What each tab shows, in strip order.
    pub fn tab_shows(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.tabs.iter().map(|t| t.show.as_str()).collect();
        out.insert(self.at, &self.show);
        out
    }

    /// Each tab's name for what it shows, if the user gave it one, in strip
    /// order.
    pub fn tab_names(&self) -> Vec<Option<&str>> {
        let mut out: Vec<Option<&str>> =
            self.tabs.iter().map(|t| TabName::for_show(t.name.as_ref(), &t.show)).collect();
        out.insert(self.at, self.shown_name());
        out
    }

    /// The shown tab's name for what it shows, if the user gave it one.
    pub fn shown_name(&self) -> Option<&str> {
        TabName::for_show(self.name.as_ref(), &self.show)
    }

    /// Name tab `ix`, for what it shows now (`name` trimmed; empty takes the
    /// name away, so it says what it shows again). Returns whether it
    /// changed.
    fn rename_tab(&mut self, ix: usize, name: &str) -> bool {
        let (slot, show) = if ix == self.at {
            (&mut self.name, &self.show)
        } else {
            match self.tabs.get_mut(if ix < self.at { ix } else { ix - 1 }) {
                Some(tab) => (&mut tab.name, &tab.show),
                None => return false,
            }
        };
        let name = name.trim();
        let name = (!name.is_empty()).then(|| TabName { text: name.to_owned(), of: show.clone() });
        if *slot == name {
            return false;
        }
        *slot = name;
        true
    }

    /// The tab showing `reference`, if one does.
    /// Whether the sidebar is in it, in front or in a tab: it takes no other
    /// tabs.
    pub(super) fn holds_sidebar(&self) -> bool {
        self.tab_showing(SIDEBAR).is_some()
    }

    pub(super) fn tab_showing(&self, reference: &str) -> Option<usize> {
        self.tab_shows().iter().position(|s| *s == reference)
    }

    fn take_shown(&mut self) -> Tab {
        Tab {
            show: std::mem::take(&mut self.show),
            back: std::mem::take(&mut self.back),
            forward: std::mem::take(&mut self.forward),
            name: self.name.take(),
        }
    }

    fn put_shown(&mut self, tab: Tab) {
        self.show = tab.show;
        self.back = tab.back;
        self.forward = tab.forward;
        self.name = tab.name;
    }

    /// Consume the pane into all of its tabs in strip order, plus the index of
    /// the shown one.
    fn into_tabs(mut self) -> (Vec<Tab>, usize) {
        let shown = self.take_shown();
        let at = self.at;
        let mut all = self.tabs;
        all.insert(at, shown);
        (all, at)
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

    /// A new tab showing `reference`, at the end of the strip, and show it.
    fn add_last_tab(&mut self, reference: &str) {
        self.add_tab(reference);
        self.move_tab(self.at, self.tab_count() - 1);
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

    /// Show what `moved` says each tab's reference (shown or not) moved to.
    /// Returns whether any did.
    fn move_references(&mut self, moved: impl Fn(&str) -> Option<String>) -> bool {
        let mut changed = false;
        if let Some(to) = moved(&self.show) {
            self.show = to;
            changed = true;
        }
        for tab in &mut self.tabs {
            if let Some(to) = moved(&tab.show) {
                tab.show = to;
                changed = true;
            }
        }
        changed
    }

    /// Drop the tabs that aren't shown and whose reference `keep` turns down.
    /// Returns whether any went.
    fn retain_hidden_tabs(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        self.retain_hidden_tabs_by(|tab| keep(&tab.show))
    }

    /// [`Self::retain_hidden_tabs`], deciding by the whole tab.
    fn retain_hidden_tabs_by(&mut self, mut keep: impl FnMut(&Tab) -> bool) -> bool {
        let before = self.tabs.len();
        let at = self.at;
        let mut ix = 0;
        let mut removed_before_at = 0;
        self.tabs.retain(|t| {
            let kept = keep(t);
            if !kept && ix < at {
                removed_before_at += 1;
            }
            ix += 1;
            kept
        });
        self.at -= removed_before_at;
        self.tabs.len() != before
    }

    /// [`Self::retain_hidden_tabs`], adding every reference a tab it drops
    /// held (what it showed, and its Back and Forward) to `dropped`. Asks
    /// `keep` once per tab.
    fn drop_hidden_tabs(&mut self, keep: impl Fn(&str) -> bool, dropped: &mut Vec<String>) -> bool {
        self.retain_hidden_tabs_by(|tab| {
            let kept = keep(&tab.show);
            if !kept {
                dropped.push(tab.show.clone());
                dropped.extend(tab.back.iter().chain(&tab.forward).cloned());
            }
            kept
        })
    }

    /// Show `reference` instead of what it shows, which ⌘[ can go back to.
    fn navigate(&mut self, reference: &str) {
        navigate_history(&mut self.show, &mut self.back, &mut self.forward, reference);
    }

    /// Replace `old` with `new` in whichever tab of this pane currently shows
    /// `old` (active or hidden), without switching tabs. Returns `Some(true)`
    /// if the active tab was replaced, `Some(false)` if a hidden tab was
    /// replaced, or `None` if no tab shows `old` (or `old == new`).
    pub(super) fn replace_tab_reference(&mut self, old: &str, new: &str) -> Option<bool> {
        if old == new {
            return None;
        }
        if self.show == old {
            self.navigate(new);
            return Some(true);
        }
        for tab in &mut self.tabs {
            if tab.show == old {
                navigate_history(&mut tab.show, &mut tab.back, &mut tab.forward, new);
                return Some(false);
            }
        }
        None
    }

    /// Step back (or forward) to the nearest place `alive` accepts, dropping
    /// the ones it doesn't. Returns whether it moved.
    fn step(&mut self, forward: bool, alive: impl Fn(&str) -> bool) -> bool {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        while let Some(next) = from.pop() {
            if next == self.show || !alive(&next) {
                continue;
            }
            // Stepping back from ⌘N's picker leaves nothing ahead to come
            // back to: the empty pane isn't a place.
            let old = std::mem::replace(&mut self.show, next);
            if is_place(&old) {
                to.push(old);
            }
            return true;
        }
        false
    }

    fn can_step(&self, forward: bool) -> bool {
        !if forward { &self.forward } else { &self.back }.is_empty()
    }

    /// Hand `visit` what each tab shows and keeps in Back and Forward,
    /// until it answers `false`. Returns `false` if it was stopped.
    fn visit_references(&self, visit: &mut impl FnMut(&str) -> bool) -> bool {
        let own = std::iter::once(&self.show).chain(&self.back).chain(&self.forward);
        let tabs = self
            .tabs
            .iter()
            .flat_map(|t| std::iter::once(&t.show).chain(&t.back).chain(&t.forward));
        own.chain(tabs).all(|r| visit(r))
    }

    /// A fixed panel (the sidebar, the file tree…): `open` never replaces it.
    fn is_fixed(&self) -> bool {
        self.show.starts_with("panel:")
    }
}

/// Replace `show` with `reference`, recording the previous place in `back`
/// (bounded to [`MAX_HISTORY`]) and clearing `forward`.
fn navigate_history(
    show: &mut String,
    back: &mut Vec<String>,
    forward: &mut Vec<String>,
    reference: &str,
) {
    if *show == reference {
        return;
    }
    let old = std::mem::replace(show, reference.to_owned());
    if is_place(&old) {
        back.retain(|r| *r != old);
        back.push(old);
        if back.len() > MAX_HISTORY {
            let excess = back.len() - MAX_HISTORY;
            back.drain(..excess);
        }
    }
    forward.clear();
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
    Split { id: u32, axis: Axis, sizes: Vec<f32>, children: Vec<Tile> },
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
    /// The tab whose menu is open (its name field and Close tab).
    tab_menu: Option<TabMenu>,
    /// The pane whose tab-list (overflow) menu is open, and its filter menu state.
    tab_list: Option<(u32, ui::FilterMenu)>,
    /// The pane whose close is waiting for a confirmation (something runs in it).
    confirm_close: Option<u32>,
    /// The tab whose close asks about its file's unsaved changes. Not saved.
    unsaved: Option<unsaved::Unsaved>,
    /// The pane whose picker is being typed in, and what's typed there.
    query: Option<(u32, String)>,
    /// The tab that pane's picker shows (`hal_sdk::scopes`), while its
    /// picker is open (`query` names it too); All otherwise.
    pick_scope: Option<(u32, String)>,
    /// How that tab was typed to (`f:`), for Backspace to go back.
    pick_typed: scopes::TypedTab,
    /// The device chip that pane's picker shows, once one is picked while
    /// it's open; the workspace's device otherwise
    /// (`hal_sdk::remote::devices`).
    pick_device: Option<(u32, hal_sdk::remote::devices::Device)>,
    /// The highlighted entry in that picker.
    picked: usize,
    /// A pane ⌘⇧N made, waiting for its new thread: the next thread to
    /// become active goes there.
    awaiting_thread: Option<u32>,
    /// The pane a new chat with no project opens beside once it arrives
    /// (its folder is made first; if that fails, nothing's left behind).
    split_for_thread: Option<u32>,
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
    /// A pane from another workspace the ghost carries (Pane: Move to
    /// another workspace…): Enter puts it in this tree. Only means something
    /// with a ghost.
    incoming: Option<Incoming>,
    /// The ghost's last step: the way it went, where from and where to.
    /// The opposite arrow, from there, goes straight back.
    stepped: Option<(Dir, Spot, Spot)>,
    /// The sidebar's width share when ⌘B hid it, to put it back the same.
    sidebar_share: Option<f32>,
    /// Only the focused pane shows, centred (see `focus_mode`).
    focus_mode: bool,
    /// Tabs edited since they were shown (`unsaved`): the Files pane's
    /// next click doesn't take their place, even once saved.
    kept: BTreeSet<String>,
    /// Panes minimised into the workspace's bottom bar (see `minimised`).
    minimised: Vec<MinimisedPane>,
    /// The last pane added, with the tree's shape just before and just after:
    /// closing it while the tree still looks like `after` (nothing resized,
    /// moved or added since) puts every split's sizes back as in `before`.
    added: Option<Added>,
    /// Resize mode: the divider or junction the arrow keys move (see `resize`).
    resize: Option<Resize>,
    /// What the other workspaces' panes show: open already, so a picker
    /// leaves it out of Active and Recent. Set by the workspaces before each
    /// render and event; not saved.
    pub elsewhere: Vec<String>,
    /// What the user closed, for ⌘Z, and what ⌘Z reopened, for ⌘⇧Z
    /// (see `undo`). Not saved.
    history: History,
    /// A pane being dragged by its header, and where it would land (see
    /// `drag`). Not saved.
    drag: Option<MouseDrag>,
    /// A reference dragged in from elsewhere (a thread from the sidebar)
    /// over a pane: over its strip or header the pane shows the tab it would
    /// become; over the rest, the panes show where it would go (see
    /// `drag`). Not saved.
    ref_hover: Option<RefHover>,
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
#[derive(Clone, Debug, PartialEq)]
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
    /// The paired computer this workspace's tag names (its server's id), as
    /// the tag says, paired or not: none for no tag or a local one.
    pub(crate) fn tagged_server(&self) -> Option<String> {
        hal_sdk::remote::tagged_server(self.project.as_deref(), |_| true).map(str::to_owned)
    }

    /// Sidebar · conversation, with ids from `base` up.
    pub fn with_base(base: u32) -> Self {
        Tiling {
            root: Tile::Split {
                id: base + 1,
                axis: Axis::Horizontal,
                sizes: vec![0.2, 0.8],
                children: vec![
                    Tile::Pane(Pane::new(base + 2, SIDEBAR)),
                    Tile::Pane(Pane::new(base + 3, "thread:")),
                ],
            },
            next_id: base + 4,
            base,
            project: None,
            focused: base + 3,
            recent: vec![base + 3],
            menu: None,
            tab_menu: None,
            tab_list: None,
            confirm_close: None,
            unsaved: None,
            query: None,
            pick_scope: None,
            pick_typed: scopes::TypedTab::default(),
            pick_device: None,
            picked: 0,
            awaiting_thread: None,
            split_for_thread: None,
            ghost: None,
            ghost_shows: String::new(),
            moving: None,
            incoming: None,
            stepped: None,
            sidebar_share: None,
            focus_mode: false,
            kept: BTreeSet::new(),
            minimised: Vec::new(),
            added: None,
            resize: None,
            elsewhere: Vec::new(),
            history: History::default(),
            drag: None,
            ref_hover: None,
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
        for m in &self.minimised {
            ids.push(m.pane.id);
        }
        if ids.iter().all(|id| *id > base && *id < base + span) {
            let max_id =
                self.minimised.iter().map(|m| m.pane.id).fold(self.root.max_id(), u32::max);
            self.next_id = self.next_id.clamp(max_id + 1, base + span);
            return;
        }
        let map: Vec<(u32, u32)> =
            ids.iter().enumerate().map(|(ix, old)| (*old, base + 1 + ix as u32)).collect();
        let new = |old: u32| map.iter().find(|(o, _)| *o == old).map_or(old, |(_, n)| *n);
        self.root.renumber(&new);
        for m in &mut self.minimised {
            m.pane.id = new(m.pane.id);
            m.before = None;
            m.after = None;
            if let Some(anchor) = &mut m.anchor {
                anchor.neighbour = new(anchor.neighbour);
            }
        }
        self.focused = new(self.focused);
        for id in &mut self.recent {
            *id = new(*id);
        }
        self.next_id = base + 1 + ids.len() as u32;
        self.added = None;
        self.resize = None;
        self.history = History::default();
    }

    fn shape(&self) -> Vec<Node> {
        let mut out = Vec::new();
        self.root.shape(&mut out);
        out
    }

    fn pane_count(&self) -> usize {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids.len()
    }

    fn pane_ids(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids
    }

    /// Whether the sidebar is on screen: docked, and not hidden by focus mode.
    pub fn shows_sidebar(&self) -> bool {
        !self.focus_mode && self.showing(SIDEBAR).is_some()
    }

    /// Whether pane `pane` is in this tree (visible or minimised).
    pub fn has_pane(&self, pane: u32) -> bool {
        self.root.pane(pane).is_some() || self.minimised.iter().any(|m| m.pane.id == pane)
    }

    /// Every pane, in reading order.
    pub fn panes(&self) -> Vec<&Pane> {
        self.pane_ids().into_iter().filter_map(|id| self.root.pane(id)).collect()
    }

    /// Whether a pane shows thread `thread`.
    pub fn shows_thread(&self, thread: &str) -> bool {
        self.showing(&Ref::thread(thread).as_string()).is_some()
    }

    /// What every pane's tabs show (empty ones and the sidebar left out).
    pub fn references(&self) -> Vec<String> {
        self.collect_references(false)
    }

    /// What the tabs behind others show, and in focus mode the other panes:
    /// not on screen, though their workspace is.
    pub fn hidden_references(&self) -> Vec<String> {
        self.collect_references(true)
    }

    fn collect_references(&self, hidden_only: bool) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        // In focus mode the other panes are out of sight too.
        let alone = self.focus_mode_pane();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            let drawn = alone.is_none_or(|a| a == id);
            for (ix, show) in p.tab_shows().into_iter().enumerate() {
                if (hidden_only && drawn && ix == p.current_tab())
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
        for m in &self.minimised {
            for show in m.pane.tab_shows() {
                if show.is_empty()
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

    /// What its panes can go back or forward to (⌘[ ⌘]): kept for later,
    /// though no tab shows it now (see [`hal_sdk::panes::KEPT_CHANNEL`]).
    /// Not what ⌘Z can reopen: closing is how the user lets something go.
    pub fn kept_references(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            for show in p.history_shows() {
                if !show.is_empty() && !out.iter().any(|r| r == show) {
                    out.push(show.to_owned());
                }
            }
        }
        for m in &self.minimised {
            for show in m.pane.history_shows() {
                if !show.is_empty() && !out.iter().any(|r| r == show) {
                    out.push(show.to_owned());
                }
            }
        }
        out
    }

    /// Hand `visit` every reference its panes' tabs show and keep in Back
    /// and Forward, borrowed and unsorted, duplicates included, until it
    /// answers `false`. Returns `false` if it was stopped. Allocates
    /// nothing: `has-terminals` walks every workspace with it
    /// (`crate::membership`).
    pub fn visit_references(&self, visit: &mut impl FnMut(&str) -> bool) -> bool {
        self.root.visit_references(visit)
            && self.minimised.iter().all(|m| m.pane.visit_references(visit))
    }

    /// Every reference pane `pane` holds, in its tabs and their Back and
    /// Forward: what closing that pane lets go of.
    pub fn pane_references(&self, pane: u32) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = self.root.pane(pane) {
            p.visit_references(&mut |r| {
                out.push(r.to_owned());
                true
            });
        }
        out
    }

    /// For tests elsewhere in the crate: a row of panes, each given as its
    /// tabs, each tab as what it shows then its Back (oldest first).
    #[cfg(test)]
    pub fn of_panes(panes: &[&[&[&str]]]) -> Self {
        let mut t = Tiling::with_base(0);
        let mut children = Vec::new();
        for tabs in panes {
            let id = t.next_id;
            t.next_id += 1;
            let mut pane = Pane::new(id, "");
            for (ix, tab) in tabs.iter().enumerate() {
                if ix > 0 {
                    pane.add_tab("");
                }
                pane.show = tab[0].to_owned();
                pane.back = tab[1..].iter().map(|s| (*s).to_owned()).collect();
            }
            children.push(Tile::Pane(pane));
        }
        let sizes = vec![1. / children.len().max(1) as f32; children.len()];
        t.root = Tile::Split { id: t.next_id, axis: Axis::Horizontal, sizes, children };
        t.next_id += 1;
        t
    }

    /// Every reference in the tree, as [`Tiling::pane_references`] for each
    /// pane: what closing its workspace lets go of.
    pub fn all_references(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit_references(&mut |r| {
            out.push(r.to_owned());
            true
        });
        out
    }

    /// Whether a pane's tab shows `reference` (shown or behind another).
    pub fn shows(&self, reference: &str) -> bool {
        self.pane_of_tab(reference).is_some()
    }

    /// The pane showing this reference in front (not in a tab behind).
    pub fn pane_in_front(&self, reference: &str) -> Option<u32> {
        self.showing(reference)
    }

    /// The pane containing this reference, including a tab behind another or a
    /// minimised pane.
    pub fn pane_of_tab(&self, reference: &str) -> Option<u32> {
        self.showing(reference)
            .or_else(|| self.hidden_tab_showing(reference).map(|(id, _)| id))
            .or_else(|| self.minimised_tab_showing(reference).map(|(id, _)| id))
    }
}
