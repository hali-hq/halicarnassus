//! `PluginView`: a mounted panel or layout. Calls the plugin's `render`,
//! turns the returned nodes into GPUI elements, and routes events back.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, HashSet, hash_map},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use super::paths::PluginPath as _;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, BorrowAppContext as _, Bounds, ClickEvent,
    ClipboardItem, Context, CursorStyle, DefiniteLength, DispatchPhase, Div, DragMoveEvent, Edges,
    ElementId, Entity, ExternalPaths, FocusHandle, Focusable, FollowMode, FontWeight, Global, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListOffset, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    Render, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage,
    WeakEntity, Window, anchored, canvas, deferred, div, img, list, point, prelude::FluentBuilder,
    px, relative,
};

use super::{
    by_node::ByNode,
    dividers, glide, halo, inputs, interests,
    list_fill::Fill,
    list_marks,
    registry::{self, RenderEpoch},
    runtime::{HostState, t},
    screen::{self, ViewRecord},
    scrolls::{self, ScrollAt, ScrollHandoff},
    slider, storm,
};
use crate::computers::panels;
use crate::ui::{
    Tooltip, fonts,
    icons::{self, Icon},
    markdown, scrollbar,
    selection::{SelCtx, Selection, SelectionState, SharedSelection},
    spinner, text_input, theme,
};

/// `scroll-to-child` requests waiting for their box to draw.
#[derive(Default)]
struct ScrollRequests(ByNode<Vec<ScrollRequest>>);

impl Global for ScrollRequests {}

/// A `scroll-to-child` request: the child (or row) to show, and the view
/// that asked as it rendered, if one did (none: whichever view has the box).
/// `bottom`: a list row goes at the bottom of the view
/// (`scroll-child-to-bottom`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollRequest {
    child: u32,
    view: Option<u64>,
    bottom: bool,
}

impl ScrollRequests {
    /// Keep `request`, in place of the one the same view (or no view)
    /// made for the box before: two panes asking in one pass both scroll.
    fn add(&mut self, plugin: &str, id: String, request: ScrollRequest) {
        match self.0.get_mut(plugin, &id) {
            Some(waiting) => {
                waiting.retain(|r| r.view != request.view);
                waiting.push(request);
            }
            None => self.0.insert(plugin, id, vec![request]),
        }
    }

    /// The child view `view` is to scroll its box `id` to: its own
    /// request, or one no view made.
    fn take(&mut self, plugin: &str, id: &str, view: u64) -> Option<u32> {
        self.take_request(plugin, id, view).map(|r| r.child)
    }

    /// [`Self::take`], with where the row goes.
    fn take_request(&mut self, plugin: &str, id: &str, view: u64) -> Option<ScrollRequest> {
        let waiting = self.0.get_mut(plugin, id)?;
        let ix = waiting.iter().position(|r| r.view.is_none_or(|v| v == view))?;
        let request = waiting.remove(ix);
        if waiting.is_empty() {
            self.0.take(plugin, id);
        }
        Some(request)
    }
}

/// `scroll-to-child`: scroll the plugin's box or list `id` to show child (or
/// row) `child` when it next draws: in `view` if it's given (the view whose
/// render asked), else in whichever of the plugin's views has it. `bottom`:
/// a list's row goes at the bottom of the view (`scroll-child-to-bottom`).
pub fn scroll_to_child(
    plugin: &str,
    id: String,
    child: u32,
    view: Option<u64>,
    bottom: bool,
    cx: &mut App,
) {
    cx.default_global::<ScrollRequests>().add(plugin, id, ScrollRequest { child, view, bottom });
    notify_views_of(plugin, cx);
}

/// The window became active: views with `report-seen` lists measure them
/// again, so their plugins hear what shows now (`list-seen`).
pub fn window_activated(cx: &mut App) {
    for view in screen::drawn_views(cx) {
        if view.read(cx).lists.values().any(|list| list.seen.is_some()) {
            view.update(cx, |_, cx| cx.notify());
        }
    }
}

/// Whether the window is active, as the host's value on this channel: key
/// `active`, `1` or `0`. A channel, not a `host-event` case, so plugins
/// built against an older WIT still load. A transcript starts a new visit
/// for what arrives while the user is in another app.
pub const WINDOW_CHANNEL: &str = "hal.window/v1";

/// The window became active or went to the background: say so on
/// [`WINDOW_CHANNEL`].
pub fn window_active(active: bool, cx: &mut App) {
    super::channels::host_publish(WINDOW_CHANNEL, "active", if active { "1" } else { "0" }, cx);
}

/// Where a `report-seen` list was when last measured, after layout: the
/// lowest row with some of it in the viewport, the scroll position and
/// whether the window was active.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SeenProbe {
    row: usize,
    top: ListOffset,
    active: bool,
}

/// What a `report-seen` list told its plugin (`list-seen`), and what
/// happened since.
#[derive(Default)]
struct Seen {
    /// The key last reported; none before the first report, or since the
    /// window was inactive (the next report goes even if it's the same).
    sent: Option<String>,
    /// That key went again because the user scrolled without changing it
    /// (a list too short to move): once per key.
    sent_scrolled: bool,
    /// The last probe, to tell a measure that changed nothing. None after
    /// the list's keys changed: the same probe can be another row then.
    probe: Rc<std::cell::Cell<Option<SeenProbe>>>,
    /// The scroll position at the last probe.
    top: Option<ListOffset>,
    /// The user scrolled since the last report.
    scrolled: bool,
    /// The wheel turned over the list (its scroll handler).
    wheeled: Rc<std::cell::Cell<bool>>,
    /// A `scroll-to-child` request moved it since the last probe: that
    /// isn't the user's scrolling.
    requested: bool,
}

/// Wrap `element`, the row a list was asked to put at its bottom
/// (`scroll-child-to-bottom`), so that as it's laid out it asks the list to
/// end at its bottom, with the rows before it filling the view. The list
/// measures the rows above to do it, which a plain scroll can't, as it
/// doesn't know their heights yet. Once. The list clips its rows to what it
/// shows as it lays them out, which gives its height.
fn at_bottom(element: AnyElement, pending: Rc<std::cell::Cell<Option<usize>>>) -> AnyElement {
    let ask = move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
        if pending.take().is_none() {
            return;
        }
        let view = window.content_mask().bounds.size.height;
        window.request_autoscroll(Bounds::from_corners(
            point(bounds.left(), bounds.bottom() - view),
            point(bounds.right(), bounds.bottom()),
        ));
    };
    div()
        .relative()
        .w_full()
        .child(element)
        .child(canvas(ask, |_, (), _, _| {}).absolute().top_0().left_0().size_full())
        .into_any_element()
}

impl Seen {
    /// A `scroll-to-child` request is moving the list: that isn't the
    /// user's scrolling, and what they scrolled before is behind them. The
    /// next probe reports even if the list doesn't move, which clears this.
    fn requested(&mut self) {
        // A request starts a visit over: its first probe reports even an
        // unchanged row, so the plugin hears where the new visit opened.
        self.sent = None;
        self.sent_scrolled = false;
        self.requested = true;
        self.scrolled = false;
        self.wheeled.set(false);
        self.probe.set(None);
    }

    /// The list, whose rows are `keys`, measured `probe`: what to tell the
    /// plugin, if anything (the lowest row's key, and whether the user
    /// scrolled since the last report). Only while the window is active or
    /// the wheel turns over the list (the user reads what they scroll, even
    /// in a window behind another app), and only when the key changes or
    /// the window became active again.
    fn measured(
        &mut self,
        keys: &[String],
        probe: SeenProbe,
        following: bool,
    ) -> Option<(String, bool)> {
        let moved = self.top.is_some_and(|top| top != probe.top);
        let wheeled = self.wheeled.take();
        if wheeled || (moved && !following && !self.requested) {
            self.scrolled = true;
        }
        self.top = Some(probe.top);
        self.requested = false;
        if !probe.active && !wheeled {
            // Nothing read behind another app unless the user scrolls it;
            // when it's back, say again.
            self.sent = None;
            return None;
        }
        let key = keys.get(probe.row)?;
        if self.sent.as_ref() == Some(key) {
            // The user scrolled and the lowest row stayed (the list can't
            // move, or barely moved): say so once.
            if !self.scrolled || self.sent_scrolled {
                return None;
            }
            self.sent_scrolled = true;
        } else {
            self.sent_scrolled = false;
        }
        self.sent = Some(key.clone());
        Some((key.clone(), std::mem::take(&mut self.scrolled)))
    }
}

/// The lowest row of `state` with some of its height inside the viewport
/// as last laid out (rows measured off screen don't count).
fn lowest_seen(state: &ListState) -> Option<usize> {
    let viewport = state.viewport_bounds();
    let mut row = state.logical_scroll_top().item_ix;
    let mut seen = None;
    while let Some(b) = state.bounds_for_item(row) {
        if b.top() >= viewport.bottom() {
            break;
        }
        if b.bottom() > viewport.top() || b.size.height == px(0.) {
            seen = Some(row);
        }
        row += 1;
    }
    seen
}

/// Draw the plugin's views on screen again, and only those: a scroll request
/// is read while they build. `refresh_windows` would rebuild the whole window
/// past every view cache, and the composer asks for one on every send.
fn notify_views_of(plugin: &str, cx: &mut App) {
    for view in screen::drawn_views(cx) {
        if view.read(cx).plugin == plugin {
            view.update(cx, |_, cx| cx.notify());
        }
    }
}

/// `scroll-to-node` requests waiting for their node to draw.
#[derive(Default)]
struct NodeReveals(ByNode<()>);

impl Global for NodeReveals {}

/// `scroll-to-node`: scroll whatever holds the plugin's node `id` (a list
/// row, a scrolling box) to show it, when it next draws.
pub fn scroll_to_node(plugin: &str, id: String, cx: &mut App) {
    cx.default_global::<NodeReveals>().0.set(plugin, id, Some(()));
    notify_views_of(plugin, cx);
}

/// What scrolls the nodes being built: the list whose row they're in, or
/// the scrolling box around them.
#[derive(Clone)]
enum Scroller {
    List(ListState),
    Box(ScrollHandle),
}

impl Scroller {
    /// Scroll the least it takes to show `node` (window coordinates, as
    /// laid out in the last frame): its top, if it's taller than the box.
    fn reveal(&self, node: Bounds<Pixels>) {
        let viewport = match self {
            Scroller::List(state) => state.viewport_bounds(),
            Scroller::Box(handle) => handle.bounds(),
        };
        let Some(delta) = reveal_delta(node, viewport) else { return };
        match self {
            Scroller::List(state) => state.scroll_by(delta),
            Scroller::Box(handle) => {
                // Offsets are negative: further down is more negative.
                let offset = handle.offset();
                let y = (offset.y - delta).clamp(-handle.max_offset().y, px(0.));
                handle.set_offset(point(offset.x, y));
            }
        }
    }
}

/// How far to scroll down (up, if negative) so `node` shows in `viewport`,
/// moving the least: none if it shows already. A node taller than the
/// viewport shows from its top.
fn reveal_delta(node: Bounds<Pixels>, viewport: Bounds<Pixels>) -> Option<Pixels> {
    if node.top() < viewport.top() || node.size.height > viewport.size.height {
        Some(node.top() - viewport.top())
    } else if node.bottom() > viewport.bottom() {
        Some(node.bottom() - viewport.bottom())
    } else {
        None
    }
}

/// Whether a list knows the heights of its rows from the top of the view
/// down to `row`. GPUI's `scroll_to_reveal_item` counts a row it never
/// measured as no height, so for a row past some (far below what was drawn,
/// say a list's last row) it stops short. Ask before `sync_list`: a row whose
/// key changed in place is measured again but keeps its height as a hint,
/// which `bounds_for_item` doesn't see. Stops at the first unmeasured row.
fn heights_known(state: &ListState, row: usize) -> bool {
    let top = state.logical_scroll_top().item_ix;
    row <= top || (top..=row).all(|i| state.bounds_for_item(i).is_some())
}

/// Scroll a list the least it takes to show `row`, or, when it doesn't know
/// the heights down to it ([`heights_known`]), put the row at the top.
///
/// A list following its tail stops following first: `scroll_to_reveal_item`
/// (unlike `scroll_to`) leaves that on, and the next layout snapped the list
/// back to its end. Following picks up again if the row is at the bottom.
fn reveal_row(state: &ListState, row: usize, heights_known: bool) {
    state.pause_following_tail();
    if heights_known {
        state.scroll_to_reveal_item(row);
    } else {
        state.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
    }
}

/// `webview-show` requests: the page shown over a node.
#[derive(Default)]
struct Webviews(ByNode<u32>);

impl Global for Webviews {}

/// `webview-show`: show (or stop showing) a plugin's page over its node `id`.
pub fn set_webview(plugin: &str, id: String, handle: Option<u32>, cx: &mut App) {
    let shown = &mut cx.default_global::<Webviews>().0;
    if shown.get(plugin, &id).copied() == handle {
        return;
    }
    shown.set(plugin, id, handle);
    // Not in the plugin's nodes: its views draw it again even though those
    // didn't change.
    notify_views_of(plugin, cx);
}

/// `backdrop-blur` requests: the glass behind a node.
#[derive(Default)]
struct Backdrops(ByNode<t::BackdropSpec>);

impl Global for Backdrops {}

/// `backdrop-blur`: frost (or stop frosting) what's behind the plugin's node
/// `id`. Its views put the glass there when they draw the node.
pub fn set_backdrop(plugin: &str, id: String, spec: Option<t::BackdropSpec>, cx: &mut App) {
    cx.default_global::<Backdrops>().0.set(plugin, id, spec);
    // Not in the plugin's nodes: its views draw again even though those
    // didn't change, so the glass goes on (or comes off).
    notify_views_of(plugin, cx);
}

thread_local! {
    /// Where each glass's cutout was laid out this frame (glass key → bounds).
    static CUTOUTS: RefCell<HashMap<String, Bounds<Pixels>>> = RefCell::new(HashMap::new());
}

/// Rows of different lists get disjoint selection keys.
const LIST_KEY_STRIDE: usize = 1_000_000;

/// Off-screen rows kept in a local list's cache on each side of what was drawn
/// (sized to cover GPUI's 800 px overdraw window of compact tool rows).
const LOCAL_ROW_SLACK: usize = 64;

struct ListEntry {
    state: ListState,
    keys: Vec<String>,
    cache: HashMap<String, Rc<Tree>>,
    base: usize,
    /// The last render drew it: the others are dropped (a conversation's
    /// list is per thread, so a pane would otherwise keep every thread it
    /// ever showed).
    drawn: bool,
    /// First and last row rendered in the latest pass (for local cache and
    /// selection text eviction).
    drawn_rows: Option<(usize, usize)>,
    /// Where it was before a restart in place: the top row's key and how far
    /// into it, put back once that row is in the list.
    restore: Option<scrolls::Pending<(String, Pixels)>>,
    /// The `fonts::generation` its rows were measured in: a new font sizes
    /// every row anew.
    fonts_at: u64,
    /// `report-seen`: what it told its plugin.
    seen: Option<Seen>,
    /// A row asked to go at the bottom (`scroll-child-to-bottom`), until
    /// it's laid out ([`at_bottom`]).
    bottom: Rc<std::cell::Cell<Option<usize>>>,
    /// Rows that fill it (`set-list-fill`), as last drawn.
    fill: Option<Rc<Fill>>,
}

impl ListEntry {
    fn note_drawn_row(&mut self, row: usize) {
        self.drawn_rows = Some(match self.drawn_rows {
            Some((first, last)) => (first.min(row), last.max(row)),
            None => (row, row),
        });
    }

    /// Evict cached rows and selection text outside `first..=last` ± `slack`.
    fn evict_offscreen(
        &mut self,
        first: usize,
        last: usize,
        slack: usize,
        sel: &mut SelectionState,
    ) {
        let keep_start = first.saturating_sub(slack);
        let keep_end = last.saturating_add(1).saturating_add(slack).min(self.keys.len());
        if self.cache.len() > keep_end.saturating_sub(keep_start) {
            let keep: std::collections::HashSet<&str> =
                self.keys[keep_start..keep_end].iter().map(String::as_str).collect();
            self.cache.retain(|k, _| keep.contains(k.as_str()));
        }
        sel.prune_outside(self.base, LIST_KEY_STRIDE, keep_start..keep_end);
    }

    /// Reconcile `keys`, `state`, `cache`, and `sel` with the latest item keys.
    /// Returns where rows were spliced in or out, if any.
    /// `grows_up`: the list follows its tail (see [`list_changes`]).
    fn sync_keys(
        &mut self,
        new: &[String],
        grows_up: bool,
        sel: &mut SelectionState,
    ) -> Option<usize> {
        if self.keys == new {
            return None;
        }
        // The lowest row in view can have another key now at the same row
        // number and scroll position (items that went into a folded row
        // change only its key and the end row's): measure again.
        if let Some(seen) = &self.seen {
            seen.probe.set(None);
        }
        let old_len = self.keys.len();
        let changes = list_changes(&self.keys, new, grows_up);
        let complete_replace = old_len > 0
            && changes.splice.as_ref().is_some_and(|(r, _)| r.start == 0 && r.end == old_len);
        // Rows changed in place keep their place and the scroll position.
        // Splicing them would reset the scroll anchor to the start of the
        // range whenever the row at the top is inside it: the view jumped
        // up to a tool row that changed far above.
        for row in changes.remeasure {
            self.state.remeasure_items(row..row + 1);
        }
        let spliced_from = changes.splice.map(|(range, count)| {
            let start = range.start;
            self.state.splice(range, count);
            start
        });
        let keep: std::collections::HashSet<&String> = new.iter().collect();
        self.cache.retain(|k, _| keep.contains(k));
        self.keys = new.to_vec();
        if complete_replace {
            sel.prune_list(self.base, LIST_KEY_STRIDE);
        } else if new.len() < old_len {
            sel.prune_outside(self.base, LIST_KEY_STRIDE, 0..new.len());
            sel.prune_tables_from(self.base, LIST_KEY_STRIDE, new.len());
        }
        spliced_from
    }
}

/// Drop lists that were not drawn in the latest render, pruning their
/// selection text and table state at the same time.
fn forget_undrawn_lists(lists: &mut HashMap<String, ListEntry>, sel: &mut SelectionState) {
    lists.retain(|_, list| {
        if !list.drawn {
            sel.prune_list(list.base, LIST_KEY_STRIDE);
        }
        list.drawn
    });
}

/// A scrolling box with an id, whose handle `scroll-to-child` moves.
/// A slider's keyboard focus and where its track was laid out.
struct SliderState {
    focus: FocusHandle,
    track: slider::TrackBounds,
}

/// A slider being dragged: its prefix, its number of stops, and the stop
/// last sent for it.
struct SliderDrag {
    prefix: String,
    stops: u32,
    sent: u32,
}

/// A fenced block a plugin draws (`PluginView::fence`), worked out once:
/// the slot that shows it. Kept by its source's address, with the source
/// itself, so that address isn't reused for other text while it's here.
struct FenceMemo {
    source: SharedString,
    lang: String,
    panel: String,
    key: u64,
    spec: Rc<t::SlotSpec>,
    /// A frame drew it since the view's last render.
    used: bool,
}

struct ScrollBox {
    handle: ScrollHandle,
    /// The last render drew it (`scrolls` keeps boxes that are gone too).
    drawn: bool,
    /// Where it was before a restart in place, put back once its content is
    /// tall (or wide) enough to scroll that far.
    restore: Option<scrolls::Pending<Point<Pixels>>>,
}

/// Nodes a plugin rendered (children first, root last), with what drawing
/// them takes that's the same every frame made once, here: the strings of
/// their ids and text, and the markdown, parsed.
pub struct Tree {
    pub nodes: Vec<t::Node>,
    /// By node index.
    prepared: Vec<Prepared>,
    /// The ids its halos go around: those nodes note where they're laid out.
    halo_targets: std::collections::HashSet<String>,
}

struct Prepared {
    id: Option<SharedString>,
    content: Content,
}

enum Content {
    Nothing,
    Text(SharedString),
    Markdown(markdown::Document),
}

impl Tree {
    /// `Ok(None)` for no nodes; an error for nodes that aren't a tree (see
    /// `check_tree`).
    #[cfg(test)]
    fn new(nodes: Vec<t::Node>) -> Result<Option<Self>, String> {
        Self::for_reference(nodes, "")
    }

    fn for_reference(nodes: Vec<t::Node>, reference: &str) -> Result<Option<Self>, String> {
        if nodes.is_empty() {
            return Ok(None);
        }
        check_tree(&nodes)?;
        let prepared = nodes
            .iter()
            .map(|node| Prepared {
                id: node.id.clone().map(SharedString::from),
                content: match &node.kind {
                    t::NodeKind::Text(spec) => Content::Text(spec.content.clone().into()),
                    t::NodeKind::Markdown(source) => {
                        let routed = handler_of(node, t::EventKind::Link).is_some();
                        Content::Markdown(markdown::Document::for_file(
                            source,
                            routed,
                            reference.strip_prefix("file:"),
                        ))
                    }
                    t::NodeKind::WebMarkdown(source) => {
                        let routed = handler_of(node, t::EventKind::Link).is_some();
                        Content::Markdown(markdown::Document::for_web(source, routed))
                    }
                    _ => Content::Nothing,
                },
            })
            .collect();
        let halo_targets = nodes
            .iter()
            .flat_map(|node| &node.style)
            .filter_map(|s| match s {
                t::Style::Halo(halo) => Some(halo.target.clone()),
                _ => None,
            })
            .collect();
        Ok(Some(Tree { nodes, prepared, halo_targets }))
    }

    fn root(&self) -> usize {
        self.nodes.len() - 1
    }
}

/// How deep a plugin's tree may go: drawing it recurses once per level.
const MAX_TREE_DEPTH: usize = 512;

/// Whether `nodes` (not empty) form a tree from the root, the last: every
/// child index in range, no node reached twice and no deeper than
/// `MAX_TREE_DEPTH`. Plugins send their trees flat, and drawing indexes and
/// recurses without checking, so a bad index would panic the app and a
/// cycle would run it out of stack.
pub(crate) fn check_tree(nodes: &[t::Node]) -> Result<(), String> {
    let mut seen = vec![false; nodes.len()];
    let mut stack = vec![(nodes.len() - 1, 1)];
    while let Some((ix, depth)) = stack.pop() {
        if std::mem::replace(&mut seen[ix], true) {
            return Err(format!(
                "node {ix} is in the tree twice (a cycle, or a child with two parents)"
            ));
        }
        if depth > MAX_TREE_DEPTH {
            return Err(format!("the tree is more than {MAX_TREE_DEPTH} nodes deep"));
        }
        for &child in &nodes[ix].children {
            let child = child as usize;
            if child >= nodes.len() {
                return Err(format!(
                    "node {ix} has child {child}, but there are only {} nodes",
                    nodes.len()
                ));
            }
            stack.push((child, depth + 1));
        }
    }
    Ok(())
}

/// Node `ix` of a tree, for event handlers to keep: cloning it counts a
/// reference rather than copying the node's actions.
#[derive(Clone)]
struct NodeAt {
    tree: Rc<Tree>,
    ix: usize,
}

impl NodeAt {
    fn node(&self) -> &t::Node {
        &self.tree.nodes[self.ix]
    }

    /// The action of the node's `handler`-th handler.
    fn action(&self, handler: usize) -> &str {
        &self.node().on[handler].action
    }
}

/// Where the node's first handler for `event` is in its `on`.
/// Whether pressing or dragging `node` does something (a button, a row),
/// so the text in it isn't for selecting.
fn is_pressable(node: &t::Node) -> bool {
    use t::EventKind as E;
    node.on.iter().any(|h| {
        matches!(
            h.event,
            E::Click | E::RightClick | E::CmdClick | E::MiddleClick | E::Drag | E::DragReference
        )
    })
}

/// The padding of a box (a tool's output, a diff line) whose only child is
/// selectable text, for the text to take as its own: a drag that starts in
/// that margin then selects from the nearest character instead of missing.
/// `None` when it has none, or isn't such a box: inside something pressed,
/// scrolling (its padding is where its content scrolls), with hover styles,
/// or around text with styles or handlers of its own.
fn moved_padding(tree: &Tree, node: &t::Node, pressable: bool) -> Option<Edges<DefiniteLength>> {
    let [child] = node.children.as_slice() else { return None };
    // Only bare text: one with box styles of its own (a fill, a width) would
    // have the padding moved inside them, and a clickable or haloed one
    // isn't drawn as selectable text to take it.
    let child = &tree.nodes[*child as usize];
    let is_text = matches!(child.kind, t::NodeKind::Text(_))
        && child.style.is_empty()
        && child.hover.is_empty()
        && child.on.is_empty();
    let scrolls = node
        .style
        .iter()
        .any(|s| matches!(s, t::Style::ScrollY | t::Style::ScrollX | t::Style::ScrollXOnly));
    // Hover styles could pad the box again.
    let plain = matches!(node.kind, t::NodeKind::Container) && node.hover.is_empty();
    if !plain || !is_text || pressable || scrolls {
        return None;
    }
    let mut pad = Edges::<f32>::default();
    for style in &node.style {
        match *style {
            t::Style::P(v) => pad = Edges::all(v),
            t::Style::Px(v) => (pad.left, pad.right) = (v, v),
            t::Style::Py(v) => (pad.top, pad.bottom) = (v, v),
            t::Style::Pt(v) => pad.top = v,
            t::Style::Pr(v) => pad.right = v,
            t::Style::Pb(v) => pad.bottom = v,
            t::Style::Pl(v) => pad.left = v,
            _ => {}
        }
    }
    let none = pad.top == 0. && pad.right == 0. && pad.bottom == 0. && pad.left == 0.;
    (!none).then(|| pad.map(|&v| px(v).into()))
}

fn handler_of(node: &t::Node, event: t::EventKind) -> Option<usize> {
    node.on.iter().position(|h| h.event == event)
}

/// What of its node a box built by `base` is for.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// All of it.
    Whole,
    /// The box around an interactive icon: everything but its styles, which
    /// the icon draws.
    IconBox,
    /// An overlay's floating box: everything but `click-outside`, which the
    /// backdrop behind it takes.
    Floating,
}

/// The modifiers held for the click whose action is being delivered, empty
/// otherwise (`host::click-modifiers`).
#[derive(Default)]
pub struct ClickModifiers(pub Vec<String>);

impl Global for ClickModifiers {}

fn modifier_names(m: gpui::Modifiers) -> Vec<String> {
    let m = super::keys::as_written(m);
    [(m.platform, "cmd"), (m.alt, "alt"), (m.control, "ctrl"), (m.shift, "shift")]
        .into_iter()
        .filter(|(held, _)| *held)
        .map(|(_, name)| name.to_owned())
        .collect()
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of one view (fit, passive, frozen, history, gliding, sized), not one state"
)]
pub struct PluginView {
    pub plugin: String,
    pub surface: String,
    /// What the slot that mounted it asked to show (empty for top-level views).
    pub reference: String,
    /// The panels it's nested in (plugin, surface), from the top-level view
    /// down: a slot may not mount one of them again, nor nest too deep.
    around: Nesting,
    /// How many panels deep it is, itself included: 1 for a pane's panel or
    /// a window, 0 for the layout (see [`MAX_SLOT_DEPTH`]).
    levels: usize,
    /// The slots refused for nesting (id, the panel it asked for, why): logged
    /// once, and not worked out again on every frame.
    refused: Vec<(String, String, String)>,
    /// As tall as its content rather than filling its box (a compact window).
    pub fit_height: bool,
    /// Never takes the keyboard or becomes the focused view, even when
    /// pressed (the modifier hint, which goes away on any press).
    pub passive: bool,
    /// Draws what it last drew, without asking its plugin again: a window
    /// fading out as it closes, whose plugin may have moved on (a palette
    /// that cleared its query).
    pub frozen: bool,
    /// A mounted conversation waits for its shared background transcript read.
    history_ready: bool,
    /// It shows a thread on another computer (its reference or its `thread`
    /// prop is `remote:…`), or it's a panel another computer draws: links
    /// in its markdown never open this computer's files or threads, and
    /// file links open on that computer.
    remote_links: Option<Rc<crate::computers::links::Origin>>,
    /// Where its gliding nodes were (`glide-nodes`), the id prefixes that
    /// glide, and whether they may glide now: as of this render.
    glides: glide::Tracks,
    glide_prefixes: Vec<String>,
    gliding: bool,
    /// Where its halos' targets were laid out (`halo`).
    halos: halo::Places,
    /// Drawn in a box whose size the layout sets (the window, a pane): the
    /// views its own slots mount in boxes it sizes can be cached.
    pub sized: bool,
    view_id: u64,
    /// What it is and where it's mounted, as `screen` lists it: made once,
    /// handed over on every frame.
    record: ViewRecord,
    tree: Option<Rc<Tree>>,
    /// (render epoch, plugin generation, size) of `tree`.
    rendered: Option<(u64, u64, (f32, f32))>,
    /// The root's size at the last layout, in whole px (`view-info.width`/`height`).
    size: (f32, f32),
    error: Option<String>,
    lists: HashMap<String, ListEntry>,
    /// The marks on its lists' scrollbars, by list id (`set-list-marks`).
    list_marks: HashMap<String, list_marks::Marks>,
    /// The rows its last render had fill its lists (`set-list-fill`): list
    /// id → the first of them.
    list_fills: HashMap<String, usize>,
    /// The next list's selection-key base, in `LIST_KEY_STRIDE`s: counted,
    /// so a list made after one was dropped never shares another's.
    next_list_base: usize,
    list_generation: u64,
    /// A deferred pass to evict off-screen local list rows is scheduled.
    local_rows_flush: bool,
    /// The panels this view's slots mounted, by slot id. A slot keeps a
    /// view for each thing it showed lately (see `prune_slots`).
    slots: HashMap<String, Vec<Slot>>,
    /// The views of the slots the last frame showed, in document order.
    mounted_slots: Vec<Entity<PluginView>>,
    /// What the layout kept shown off screen as of the last frame (sorted,
    /// see `prune_slots`).
    offscreen_before: Vec<String>,
    /// Fenced blocks drawn by plugins this frame, by a hash of their props:
    /// how many of each, so a block shown twice gets a slot each.
    fences_seen: HashMap<u64, usize>,
    /// Those blocks' slots, worked out once, by the address of their source.
    fence_memo: HashMap<usize, FenceMemo>,
    /// Sizes of a split while its divider is being dragged (split id → sizes).
    /// Sent to the plugin on release.
    split_drag: HashMap<String, Vec<f32>>,
    /// The splits this render drew: id, side by side or not, and sizes.
    drawn_splits: Vec<(String, bool, Vec<f32>)>,
    /// Where the splits (and the root) were at the last layout, to put a
    /// handle where their dividers meet.
    split_bounds: Rc<RefCell<SplitBounds>>,
    /// Dividers drawn lit: those of the junction under the pointer, and
    /// those being dragged (GPUI drops hover styles during a drag). Each is
    /// (split id, divider index).
    hovered_dividers: Vec<(String, usize)>,
    dragged_dividers: Vec<(String, usize)>,
    /// The plugin's scrolling boxes that have ids, by id.
    scrolls: HashMap<String, ScrollBox>,
    /// The plugin's sliders (`sliders`), by action prefix.
    sliders: HashMap<String, SliderState>,
    /// The slider being dragged.
    slider_drag: Option<SliderDrag>,
    /// The slider with the keyboard (its prefix), as of this render.
    focused_slider: Option<String>,
    /// Group names of nodes with hover styles, by node index: made once,
    /// not on every frame.
    hover_groups: HashMap<usize, SharedString>,
    /// Keys of the `backdrop-blur` glass this view drew in its last render
    /// (glass it no longer draws is taken away).
    backdrops: std::collections::HashSet<String>,
    selection: SharedSelection,
    focus_handle: FocusHandle,
    /// While building: what scrolls the node being built (`scroll-to-node`).
    scroller: Option<Scroller>,
    /// The focusable widgets (inputs, terminals, file views, sliders) its
    /// last render drew, in tree order, for `screen`. Kept while the view is
    /// reused from the frame before without rendering.
    focusables: Vec<FocusHandle>,
    /// Panes the host draws in its slots itself (a paired computer's
    /// terminal create), each as a child view with its own focus handle, so
    /// the layout finds and focuses it as it does its other panes. Kept as
    /// `focusables` are.
    host_panes: Vec<(ViewRecord, FocusHandle)>,
    /// The popups (overlays with `click-outside`) its last render drew.
    popups: Vec<screen::Popup>,
    /// The frame (`screen::frame`) it last rendered in. A view drawn in a
    /// frame without rendering in it was reused from the frame before.
    rendered_in: u64,
    /// The vector scenes it has shown, by name, and what it painted of each.
    vectors: super::vector::Shown,
    /// Another computer draws it (`computers::panels`): its tree, events,
    /// rows, scenes, terminals and files are that computer's, never a local
    /// plugin's. Its `plugin` is then the mount's scope key, which no plugin
    /// id matches, so what's looked up by plugin finds nothing here.
    remote: Option<RemoteView>,
}

/// What a view another computer draws keeps (see `PluginView::remote`).
struct RemoteView {
    server: String,
    mount: u64,
    /// The tree version drawn, and the connection it came on.
    version: u64,
    generation: u64,
    /// Its tree came on a connection granted desktop payload events.
    events: bool,
    /// Split shares sent to its computer, drawn until a newer tree arrives.
    splits: HashMap<String, (Vec<f32>, u64)>,
    /// Slider stops sent to its computer, drawn until a newer tree arrives.
    slides: HashMap<String, (u32, u64)>,
    /// Where its drags come from, shared by every drag it starts.
    source: Option<Rc<panels::DragSource>>,
    drag_owner: SharedString,
    /// The plugin on that computer that draws it.
    plugin: String,
    /// Why it isn't shown (it went, or waits to be offered again).
    gone: Option<String>,
    /// The rows its lists drew, to tell its computer which are on screen.
    rows_drawn: panels::RowsDrawn,
    /// A frame's rows are being asked for.
    rows_flush: bool,
    /// The rows its lists' caches were built from, by list and key: one the
    /// computer sent again (its plugin rebuilt) is built afresh.
    row_sources: HashMap<String, HashMap<String, Arc<[t::Node]>>>,
    /// The size it was last mounted or resized at.
    size: (f32, f32),
}

/// A panel a slot mounted. Its view's record says what the slot asked for
/// (panel, reference, props): a slot asking for something else gets another.
struct Slot<V = Entity<PluginView>> {
    view: V,
    /// When it was last shown: on screen, or kept off screen by the layout.
    seen: Instant,
}

/// How long a slot's view stays once nothing shows it.
const KEEP_UNSHOWN: Duration = Duration::from_secs(60);

/// Note which of `slots`' views were shown until `now` (`shown`), and drop
/// those not shown for [`KEEP_UNSHOWN`]. A slot named `<slot>/<part>` (a
/// pane's `pane-3/header`) goes with slot `<slot>`: while that one is
/// shown, so is the part's view shown last.
fn prune_slots_shown<V>(
    slots: &mut HashMap<String, Vec<Slot<V>>>,
    shown: impl Fn(&V) -> bool,
    now: Instant,
) {
    let mut shown_ids: HashSet<String> = HashSet::new();
    for (id, slots) in slots.iter_mut() {
        for slot in slots.iter_mut().filter(|slot| shown(&slot.view)) {
            slot.seen = now;
            shown_ids.insert(id.clone());
        }
    }
    for (id, slots) in slots.iter_mut() {
        if id.split_once('/').is_some_and(|(outer, _)| shown_ids.contains(outer))
            && let Some(last) = slots.iter_mut().max_by_key(|slot| slot.seen)
        {
            last.seen = now;
        }
    }
    slots.retain(|_, slots| {
        slots.retain(|slot| now.duration_since(slot.seen) < KEEP_UNSHOWN);
        !slots.is_empty()
    });
}

/// What a node gets from the nodes around it: the text color (icons don't
/// inherit it on their own), and whether its box gets its size from them.
#[derive(Clone, Default)]
struct Inherited {
    color: Option<Hsla>,
    hover: Option<(SharedString, Hsla)>,
    /// Inside something pressed or dragged (a button, a row): its text
    /// isn't selectable, so a press there is the control's, not a selection's.
    pressable: bool,
    /// The box the node is in, as far as its size goes (see [`sized_in`]).
    around: Around,
    /// Padding the box around this text moved into it (see
    /// [`moved_padding`]): for its parent's only child, not passed further.
    text_pad: Option<Edges<DefiniteLength>>,
}

/// The box a node is laid out in, as far as whether the node's own size is
/// set by the layout (rather than by what it holds) goes.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Around {
    /// Its width and height are set by the layout, not by its content.
    sized: bool,
    /// How it lays out its children.
    flow: Flow,
    /// It stretches its children across its flow (`items-stretch`, the
    /// default), so their cross size is its own.
    stretch: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
enum Flow {
    /// Not a flex box: children stack, as wide as it is.
    #[default]
    Block,
    Row,
    Column,
}

impl Around {
    /// A box whose size the layout sets, laying out its children by `styles`.
    fn of(sized: bool, styles: &[t::Style]) -> Self {
        use t::{Align as A, Style as S};
        let flow = styles.iter().rev().find_map(|s| match s {
            S::FlexRow => Some(Flow::Row),
            S::FlexCol => Some(Flow::Column),
            _ => None,
        });
        let items = styles.iter().rev().find_map(|s| match s {
            S::Items(a) => Some(*a),
            _ => None,
        });
        Around {
            sized,
            flow: flow.unwrap_or_default(),
            stretch: matches!(items, None | Some(A::Stretch)),
        }
    }
}

/// Where a view is mounted, and for what.
pub struct Mount {
    pub props: String,
    pub reference: String,
    pub parent: Option<u64>,
    pub slot: String,
    /// The panels it's nested in, from the top (see `PluginView::around`).
    around: Nesting,
    /// See `PluginView::levels`.
    levels: usize,
}

impl Mount {
    /// A top-level view: the layout, or the modal.
    pub fn top(slot: &str, props: String) -> Self {
        // The layout holds panes, as the phone's screen does: the panel in a
        // pane is the phone's top. A window or the toasts are a panel.
        let levels = usize::from(slot != "layout");
        let (reference, around) = (String::new(), Nesting::default());
        Mount { props, reference, parent: None, slot: slot.into(), around, levels }
    }
}

/// The panels (plugin, surface) a view is nested in, from the top-level
/// view down. Made once when it's mounted, shared with nothing per frame.
type Nesting = Rc<[(SharedString, SharedString)]>;

// How many panels deep a slot may nest below a pane's panel or a window:
// the phone's own limit, whose top is a pane's panel.
use hal_remote_proto::MAX_SLOT_DEPTH;

/// How many refused slots a view remembers (`PluginView::refused`).
const MAX_REFUSED: usize = 32;

/// Why a view of `own` (plugin, surface), `levels` panels deep and nested
/// in `around` (from the top-level view down), may not mount `plugin`'s
/// `surface` (`panel`) in a slot: it's one of them (it would mount itself
/// without end), or it would nest deeper than [`MAX_SLOT_DEPTH`]. The phone
/// refuses the same (`remote::views`).
fn nesting_refused(
    around: &[(SharedString, SharedString)],
    own: (&str, &str),
    levels: usize,
    plugin: &str,
    surface: &str,
    panel: &str,
) -> Option<String> {
    let mut chain = around.iter().map(|(p, s)| (p.as_ref(), s.as_ref())).chain([own]);
    if chain.any(|(p, s)| p == plugin && s == surface) {
        Some(format!("“{panel}” can't show inside itself."))
    } else if levels > MAX_SLOT_DEPTH {
        // The panel it mounts would be `levels` below the top one.
        Some(format!("Panels nest {MAX_SLOT_DEPTH} deep at most."))
    } else {
        None
    }
}

/// Whether a view mounted with `reference` and `props` shows a thread on
/// another computer.
pub(crate) fn shows_remote_thread(reference: &str, props: &str) -> bool {
    remote_thread_of(reference, props).is_some()
}

/// The thread on another computer (qualified) a view mounted with
/// `reference` and `props` shows, if it shows one.
fn remote_thread_of(reference: &str, props: &str) -> Option<String> {
    use crate::computers::ids::is_remote;
    if let Some(id) = reference.strip_prefix("thread:").filter(|id| is_remote(id)) {
        return Some(id.to_owned());
    }
    // Cheap first: most props never mention one.
    if !props.contains(crate::computers::ids::PREFIX) {
        return None;
    }
    let props = serde_json::from_str::<serde_json::Value>(props).ok()?;
    props.get("thread")?.as_str().filter(|id| is_remote(id)).map(str::to_owned)
}

impl PluginView {
    pub fn new(plugin: String, surface: String, mount: Mount, cx: &mut Context<Self>) -> Self {
        let view_id = {
            let registry = cx.default_global::<registry::PluginRegistry>();
            registry.next_view_id += 1;
            registry.next_view_id
        };
        // It may declare for itself (`subscribe-view`); that goes with it.
        // A remote view's plugin isn't one here.
        if !crate::computers::ids::is_remote(&plugin) {
            interests::view_mounted(view_id, &plugin, cx);
        }
        cx.on_release(move |_, cx| interests::forget_view(view_id, cx)).detach();
        let record = ViewRecord {
            id: view_id,
            plugin: plugin.clone().into(),
            surface: surface.clone().into(),
            reference: mount.reference.clone().into(),
            props: mount.props.into(),
            parent: mount.parent,
            slot: mount.slot.into(),
        };
        // A malformed id still isn't this computer's: its links go nowhere.
        let remote_links = remote_thread_of(&record.reference, &record.props).map(|thread| {
            Rc::new(crate::computers::links::Origin::thread(&thread).unwrap_or_default())
        });
        // A thread still on disk draws once its last items are in; the rest
        // loads beside it (or, if the tail can't be read, it waits for that).
        let history = mount
            .reference
            .strip_prefix("thread:")
            .and_then(|id| crate::app_state::get(cx).read(cx).thread(id, cx))
            .and_then(|thread| {
                thread.update(cx, |t, cx| {
                    let full = t.load_history(cx)?;
                    Some((t.load_tail(cx), full))
                })
            });
        // Ready at once when nothing loads or the tail is in already.
        let history_ready = history.as_ref().is_none_or(|(tail, _)| tail.is_none());
        if let Some((tail, full)) = history {
            cx.spawn(async move |view, cx| {
                if let Some(tail) = tail
                    && tail.await.is_ok()
                {
                    let shown = view.update(cx, |view, cx| {
                        view.history_ready = true;
                        cx.notify();
                    });
                    // The view is gone: nothing waits for the rest.
                    if shown.is_err() {
                        return;
                    }
                }
                // Still waited for: a full load that fails shows its error,
                // rather than the tail passing for the whole thread.
                let result = full.await;
                let _ = view.update(cx, |view, cx| {
                    view.history_ready = result.is_ok();
                    view.error = result.err();
                    cx.notify();
                });
            })
            .detach();
        }
        PluginView {
            record,
            plugin,
            surface,
            reference: mount.reference,
            around: mount.around,
            levels: mount.levels,
            refused: Vec::new(),
            fit_height: false,
            passive: false,
            frozen: false,
            history_ready,
            remote_links,
            glides: glide::Tracks::default(),
            glide_prefixes: Vec::new(),
            gliding: false,
            halos: halo::Places::default(),
            sized: false,
            view_id,
            tree: None,
            rendered: None,
            size: (0., 0.),
            error: None,
            lists: HashMap::new(),
            list_marks: HashMap::new(),
            list_fills: HashMap::new(),
            next_list_base: 1,
            list_generation: 0,
            local_rows_flush: false,
            slots: HashMap::new(),
            mounted_slots: Vec::new(),
            offscreen_before: Vec::new(),
            fences_seen: HashMap::new(),
            fence_memo: HashMap::new(),
            split_drag: HashMap::new(),
            drawn_splits: Vec::new(),
            split_bounds: Rc::default(),
            hovered_dividers: Vec::new(),
            dragged_dividers: Vec::new(),
            scrolls: HashMap::new(),
            sliders: HashMap::new(),
            slider_drag: None,
            focused_slider: None,
            hover_groups: HashMap::new(),
            backdrops: Default::default(),
            scroller: None,
            selection: Rc::new(RefCell::new(SelectionState::owned_by(cx.entity_id()))),
            focus_handle: cx.focus_handle(),
            focusables: Vec::new(),
            host_panes: Vec::new(),
            popups: Vec::new(),
            rendered_in: 0,
            vectors: HashMap::new(),
            remote: None,
        }
    }

    /// A view of `remote`, which that computer draws, in a slot of the view
    /// `parent` (its mount, when that view is the same computer's).
    pub(crate) fn new_remote(
        remote: &panels::RemoteRef,
        parent: Option<(u64, String)>,
        mount: Mount,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner = cx.entity().downgrade();
        let handle = panels::mount(remote, parent, (0., 0.), owner, cx);
        let (plugin, surface) = remote.panel().map_or_else(
            || (String::new(), remote.reference.clone()),
            |(p, s)| (p.to_owned(), s.to_owned()),
        );
        let source = panels::drag_source(handle, cx).map(Rc::new);
        let drag_owner = remote_drag_owner(&remote.server, &plugin);
        let key = panels::scope_key(&remote.server, handle);
        let mut view = Self::new(key, surface, mount, cx);
        // Links in what it draws never open this computer's files or
        // threads: its file links open there.
        view.remote_links = Some(Rc::new(crate::computers::links::Origin {
            server: remote.server.clone(),
            context: remote.context.clone(),
        }));
        view.remote = Some(RemoteView {
            server: remote.server.clone(),
            mount: handle,
            version: 0,
            generation: 0,
            events: false,
            splits: HashMap::new(),
            slides: HashMap::new(),
            source,
            drag_owner,
            plugin,
            gone: None,
            rows_drawn: panels::RowsDrawn::default(),
            rows_flush: false,
            row_sources: HashMap::new(),
            size: (0., 0.),
        });
        cx.on_release(move |_, cx| panels::unmount(handle, cx)).detach();
        view
    }

    /// Whether another computer draws it.
    #[cfg(test)]
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// A remote view that may not act now: its computer is offline, or the
    /// view went. Drawn greyed, and nothing it does is sent.
    fn remote_inert(&self, cx: &App) -> bool {
        self.remote.as_ref().is_some_and(|r| r.gone.is_some() || !panels::usable(&r.server, cx))
    }

    /// Who its drags belong to: its local plugin, or its computer's plugin.
    fn drag_owner(&self) -> SharedString {
        self.remote.as_ref().map_or(&self.record.plugin, |r| &r.drag_owner).clone()
    }

    /// The computer drawing this view (none for this Mac).
    fn computer(&self) -> Option<&str> {
        self.remote.as_ref().map(|r| r.server.as_str())
    }

    /// Unique per mounted view (`view-info.id`).
    pub fn id(&self) -> u64 {
        self.view_id
    }

    fn info(&self) -> t::ViewInfo {
        self.drawn().info()
    }

    /// The view as of now: its record and size.
    pub(super) fn drawn(&self) -> screen::DrawnView {
        screen::DrawnView { record: self.record.clone(), size: self.size }
    }

    /// The focusable widgets its last render drew, in tree order.
    pub(super) fn drawn_focusables(&self) -> &[FocusHandle] {
        &self.focusables
    }

    /// The panes the host drew in its slots at its last render
    /// ([`PluginView::host_panes`]).
    pub(super) fn drawn_host_panes(&self) -> &[(ViewRecord, FocusHandle)] {
        &self.host_panes
    }

    /// The popups its last render drew, in drawing order.
    pub(super) fn drawn_popups(&self) -> &[screen::Popup] {
        &self.popups
    }

    /// The version of its vector scene `name` it last painted, if it shows one
    /// by that name (see `vector::scene_changed`).
    pub(super) fn painted_vector(&self, name: &str) -> Option<u64> {
        self.vectors.get(name).map(|p| p.version())
    }

    /// What it painted under the scene name `name`, if it shows it.
    pub(super) fn vector_painted(&self, name: &str) -> Option<&super::vector::Painted> {
        self.vectors.get(name).map(|p| &**p)
    }

    /// Layout measured the root at `size`: render again if it changed.
    fn set_size(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        if self.size != size {
            self.size = size;
            cx.notify();
        }
        if let Some(remote) = &mut self.remote
            && remote.size != size
        {
            remote.size = size;
            panels::resize(remote.mount, size, cx);
        }
    }

    /// Re-render through the plugin if anything changed since last time.
    /// Whether what the view draws changed: its nodes, its error, or the
    /// plugin's build.
    fn refresh(&mut self, cx: &mut Context<Self>) -> bool {
        if self.frozen || !self.history_ready {
            return false;
        }
        if self.remote.is_some() {
            return self.refresh_remote(cx);
        }
        let (view, size) = (self.view_id, self.size);
        let record = &self.record;
        let info = || screen::DrawnView { record: record.clone(), size }.info();
        let (nodes, rebuilt, marks, fills) =
            match render_view(&self.plugin, view, size, info, &mut self.rendered, cx) {
                Rendered::Skipped => return false,
                Rendered::Nodes { nodes, rebuilt, marks, fills } => (nodes, rebuilt, marks, fills),
            };
        if rebuilt {
            // A new build of the plugin: rows may render differently now.
            self.list_generation += 1;
            for entry in self.lists.values_mut() {
                entry.cache.clear();
                // Not a splice: that would throw away the scroll position.
                entry.state.remeasure();
            }
            // Its marks went with the build it came from.
            self.list_marks.clear();
        }
        let filled = self.list_fills != fills;
        self.list_fills = fills;
        let marked = self.set_list_marks(marks) || filled;
        let nodes = match nodes {
            Ok(nodes) => nodes,
            Err(err) => {
                let same = self.error.as_ref() == Some(&err);
                self.error = Some(err);
                return rebuilt || marked || !same;
            }
        };
        // The same nodes draw the same: keep the tree (and what it parsed).
        let same = self.error.is_none()
            && self.tree.as_ref().map_or(nodes.is_empty(), |tree| tree.nodes == nodes);
        if same {
            return rebuilt || marked;
        }
        match Tree::for_reference(nodes, &self.reference) {
            Ok(Some(tree)) => {
                self.tree = Some(Rc::new(tree));
                self.error = None;
            }
            Ok(None) => {
                self.tree = None;
                self.error = None;
            }
            Err(why) => {
                self.error = Some(format!("render returned nodes that aren't a tree: {why}"))
            }
        }
        true
    }

    /// Put the marks a render gave on its lists (`set-list-marks`; empty:
    /// none, but the list still gets the bar that shows them). Whether any
    /// changed.
    fn set_list_marks(&mut self, marks: Vec<(String, Vec<t::ListMark>)>) -> bool {
        let mut changed = false;
        for (id, marks) in marks {
            let marks = list_marks::from_wit(marks);
            // Kept when empty too: the list keeps its bar, with a plain thumb.
            changed |= self.list_marks.insert(id, marks.clone()).as_ref() != Some(&marks);
        }
        changed
    }

    /// A remote view's latest tree from its computer, if it's new: checked
    /// as a plugin's is.
    fn refresh_remote(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(remote) = &mut self.remote else { return false };
        let Some(shown) = panels::shown(remote.mount, remote.version, cx) else { return false };
        if shown.version == remote.version {
            return false;
        }
        remote.version = shown.version;
        remote.events = shown.events;
        remote.splits.clear();
        remote.slides.clear();
        if remote.plugin != shown.plugin {
            remote.plugin = shown.plugin;
            remote.drag_owner = remote_drag_owner(&remote.server, &remote.plugin);
        }
        remote.gone = shown.gone;
        if remote.generation != shown.generation {
            // A new connection: rows drawn for the old one go.
            remote.generation = shown.generation;
            for entry in self.lists.values_mut() {
                entry.cache.clear();
                entry.state.remeasure();
            }
        }
        let nodes = shown.nodes.unwrap_or_default();
        match Tree::for_reference(nodes, &self.reference) {
            Ok(tree) => {
                self.tree = tree.map(Rc::new);
                self.error = None;
            }
            Err(why) => {
                self.tree = None;
                self.error =
                    Some(format!("The other computer sent a view that isn't a tree: {why}"));
            }
        }
        true
    }

    fn fire(&mut self, event: t::UiEvent, cx: &mut Context<Self>) {
        if self.remote_inert(cx) {
            return;
        }
        if let Some(remote) = &mut self.remote {
            // Inputs go by their own path. Split sizes cross with DesktopEvents.
            match event {
                t::UiEvent::Action(action) => {
                    panels::action(remote.mount, remote.generation, action, cx);
                }
                t::UiEvent::SplitResized((id, sizes))
                    if panels::split(
                        remote.mount,
                        remote.generation,
                        id.clone(),
                        sizes.clone(),
                        cx,
                    ) =>
                {
                    remote.splits.insert(id, (sizes, remote.version));
                }
                _ => {}
            }
            return;
        }
        let info = self.info();
        registry::dispatch(&self.plugin, Some(&info), event, cx);
    }

    /// Fire a popup's `click-outside` actions (Esc closing it).
    pub(super) fn fire_actions(&mut self, actions: Vec<String>, cx: &mut Context<Self>) {
        for action in actions {
            self.fire(t::UiEvent::Action(action), cx);
        }
    }

    /// A click's action, with the modifiers it was made with readable
    /// meanwhile (`host::click-modifiers`).
    fn fire_click(&mut self, action: String, event: &ClickEvent, cx: &mut Context<Self>) {
        cx.set_global(ClickModifiers(modifier_names(event.modifiers())));
        self.fire(t::UiEvent::Action(action), cx);
        cx.set_global(ClickModifiers::default());
    }

    // ---- Driving from `hal` (see `super::drive`) -----------------------------------

    /// The node trees this view has rendered: its own, then each list row it has
    /// rendered so far (rows scrolled out of view included), in list order.
    pub fn rendered_trees(&self) -> Vec<Rc<Tree>> {
        let mut trees: Vec<Rc<Tree>> = self.tree.iter().cloned().collect();
        let mut lists: Vec<&ListEntry> = self.lists.values().collect();
        lists.sort_by_key(|l| l.base);
        for list in lists {
            trees.extend(list.keys.iter().filter_map(|k| list.cache.get(k).cloned()));
        }
        trees
    }

    /// Drop the views of slots that haven't been shown for a while (a pane
    /// now shows something else, a panel was closed). Not at once: a pane
    /// switched away and back keeps its view, scroll position and all.
    /// Views showing what the layout keeps off screen (another workspace's
    /// panes) stay until they're back.
    ///
    /// Run before this frame mounts its slots: what the last frame showed,
    /// on screen or off, was shown until now (nothing drew in between). The
    /// off-screen list read now would miss a workspace just switched to:
    /// it's on screen, but not mounted yet.
    fn prune_slots(&mut self, cx: &App) {
        let offscreen = std::mem::take(&mut self.offscreen_before);
        let mounted = &self.mounted_slots;
        prune_slots_shown(
            &mut self.slots,
            |view| {
                mounted.contains(view) || offscreen.binary_search(&view.read(cx).reference).is_ok()
            },
            Instant::now(),
        );
        // Only views with slots (the layout) keep any for off screen.
        if !self.slots.is_empty() {
            self.offscreen_before = screen::offscreen(cx);
        }
    }

    /// Panels this view's slots showed in the last frame, in document order.
    pub fn child_views(&self) -> Vec<Entity<PluginView>> {
        self.mounted_slots.clone()
    }

    /// Its lists and boxes scrolled away from where they start, for a
    /// restart in place. A list following its end isn't one: it starts there.
    pub fn scroll_handoffs(&self) -> Vec<ScrollHandoff> {
        let handoff = |id: &String, at| ScrollHandoff {
            plugin: self.plugin.clone(),
            surface: self.surface.clone(),
            reference: self.reference.clone(),
            id: id.clone(),
            at,
        };
        let lists = self
            .lists
            .iter()
            .filter(|(_, entry)| entry.drawn && !entry.state.is_following_tail())
            .filter_map(|(id, entry)| {
                let top = entry.state.logical_scroll_top();
                let row = entry.keys.get(top.item_ix)?;
                let at_start = top.item_ix == 0 && top.offset_in_item == px(0.);
                (!at_start).then(|| {
                    handoff(
                        id,
                        ScrollAt::List { row: row.clone(), offset: f32::from(top.offset_in_item) },
                    )
                })
            });
        let boxes =
            self.scrolls.iter().filter(|(_, scroll)| scroll.drawn).filter_map(|(id, scroll)| {
                let offset = scroll.handle.offset();
                (offset != Point::default()).then(|| {
                    handoff(id, ScrollAt::Box { x: f32::from(offset.x), y: f32::from(offset.y) })
                })
            });
        lists.chain(boxes).collect()
    }

    /// Deliver an action as if the user had clicked the element carrying it.
    pub fn fire_action(&mut self, action: String, cx: &mut Context<Self>) {
        self.fire(t::UiEvent::Action(action), cx);
    }

    // ---- Building elements -------------------------------------------------------

    /// Build node `ix`, the `pos`-th child of its parent (0 for a view's
    /// root, its index for a list's row).
    #[expect(
        clippy::too_many_arguments,
        reason = "the build context is threaded through the recursion"
    )]
    fn build(
        &mut self,
        tree: &Rc<Tree>,
        ix: usize,
        pos: usize,
        sel: &mut SelCtx,
        inherited: &Inherited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &tree.nodes[ix];
        let mut inherited = inherited.clone();
        if let Some(color) = node.style.iter().rev().find_map(|s| match s {
            t::Style::TextColor(c) => Some(resolve_color(c)),
            _ => None,
        }) {
            inherited.color = Some(color);
        }
        let text_pad = inherited.text_pad.take();
        inherited.pressable |= is_pressable(node);
        // A slot fills the box it's in: whether that box's size is set by
        // the layout decides whether the view in it can be cached.
        let slot_sized = inherited.around.sized && !matches!(node.kind, t::NodeKind::Overlay(_));
        let sized = sized_in(inherited.around, &node.style);
        inherited.around = Around::of(sized, &node.style);

        if let Some(spec) = node.style.iter().find_map(|s| match s {
            t::Style::Halo(halo) => Some(halo),
            _ => None,
        }) {
            let color = resolve_color(&spec.color);
            return halo::Halo::new(spec, color, self.halos.clone(), self.rendered_in)
                .into_any_element();
        }
        match &node.kind {
            t::NodeKind::Icon(name) => return self.build_icon(tree, ix, pos, name, &inherited, cx),
            t::NodeKind::Overlay(anchor) => {
                return self.build_overlay(tree, ix, pos, *anchor, sel, &inherited, window, cx);
            }
            _ => {}
        }

        let mut el = self.base(tree, ix, Part::Whole, pos, &mut inherited, cx);
        inherited.text_pad = moved_padding(tree, node, inherited.pressable);
        if inherited.text_pad.is_some() {
            el = el.p_0();
        }
        if let Some(id) = &node.id {
            el = self.webview(el, id, window, cx);
        }
        // A scrolling box scrolls what's built inside it.
        let own = node
            .id
            .as_ref()
            .and_then(|id| self.scrolls.get(id))
            .map(|s| Scroller::Box(s.handle.clone()));
        let outer = match own {
            Some(own) if node.style.iter().any(|s| matches!(s, t::Style::ScrollY)) => {
                Some(self.scroller.replace(own))
            }
            _ => None,
        };
        match &node.kind {
            // A slider draws its own insides (`handlers`).
            t::NodeKind::Container if self.slider_of(node, cx).is_some() => {}
            t::NodeKind::Container => {
                for (pos, &child) in node.children.iter().enumerate() {
                    el = el.child(self.build(
                        tree,
                        child as usize,
                        pos,
                        sel,
                        &inherited,
                        window,
                        cx,
                    ));
                }
            }
            t::NodeKind::Text(spec) => {
                let text = match &tree.prepared[ix].content {
                    Content::Text(text) => text.clone(),
                    _ => spec.content.clone().into(),
                };
                // All text selects, but in a control (`sel_text` asks for it there too).
                let selectable = spec.selectable || !inherited.pressable;
                el = match (selectable, text_pad) {
                    (true, Some(pad)) => el.child(sel.text(text).padded(pad)),
                    (true, None) => el.child(sel.text(text)),
                    (false, _) => el.child(text),
                };
            }
            t::NodeKind::Markdown(source) | t::NodeKind::WebMarkdown(source) => {
                let web = matches!(node.kind, t::NodeKind::WebMarkdown(_));
                let on_link = handler_of(node, t::EventKind::Link).map(|h| {
                    let at = NodeAt { tree: tree.clone(), ix };
                    let view = cx.entity().downgrade();
                    let on_link: markdown::LinkHandler = Rc::new(move |url, window, cx| {
                        let action = format!("{}{url}", at.action(h));
                        let modifiers = modifier_names(window.modifiers());
                        // The view may be gone by the time the click lands.
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |this, cx| {
                                cx.set_global(ClickModifiers(modifiers));
                                this.fire(t::UiEvent::Action(action), cx);
                                cx.set_global(ClickModifiers::default());
                            });
                        }
                    });
                    on_link
                });
                let parsed;
                let doc = match &tree.prepared[ix].content {
                    Content::Markdown(doc) => doc,
                    _ => {
                        parsed = if web {
                            markdown::Document::for_web(source, on_link.is_some())
                        } else {
                            markdown::Document::parse(source, on_link.is_some())
                        };
                        &parsed
                    }
                };
                // GPUI scopes ids by their parents: this one needn't say whose it is.
                let image_source = tree.prepared[ix].id.clone().filter(|id| {
                    self.plugin == "hal.conversation" && id.starts_with("transcript-images:")
                });
                let document_scroll = match &self.scroller {
                    Some(Scroller::Box(handle)) if self.reference.starts_with("file:") => {
                        Some(handle.clone())
                    }
                    _ => None,
                };
                let remote = self.remote_links.clone();
                let mut fences = |lang: &str, source: &SharedString| self.fence(lang, source, cx);
                let md = markdown::render(
                    "md",
                    doc,
                    sel,
                    markdown::Navigation { on_link, image_source, scroll: document_scroll, remote },
                    Some(&mut fences),
                    window,
                );
                el = el.child(md);
            }
            t::NodeKind::Image(path) => {
                if let Some(name) = path.strip_prefix(super::vector::PREFIX) {
                    // A vector scene fills the node's box, whatever its shape
                    // (the plugin gives it a size).
                    let painted = match self.vectors.get(name) {
                        Some(painted) => painted.clone(),
                        None => {
                            let painted = Rc::<super::vector::Painted>::default();
                            self.vectors.insert(name.to_owned(), painted.clone());
                            painted
                        }
                    };
                    painted.mark_drawn();
                    let scene = match &self.remote {
                        Some(r) => panels::scene(&r.server, &r.plugin, name, cx),
                        None => super::vector::lookup(&self.plugin, name, cx),
                    };
                    let weak = cx.entity().downgrade();
                    let behavior = super::vector::Behavior {
                        pan_zoom: node.style.iter().any(|s| matches!(s, t::Style::PanZoom)),
                        view: cx.entity_id(),
                        // A hotspot's own action comes back as the plugin's
                        // `ui-event::action`, as a `link` handler's does.
                        on_action: Rc::new(move |action, window, cx| {
                            let modifiers = modifier_names(window.modifiers());
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |this, cx| {
                                    cx.set_global(ClickModifiers(modifiers));
                                    this.fire(t::UiEvent::Action(action.to_owned()), cx);
                                    cx.set_global(ClickModifiers::default());
                                });
                            }
                        }),
                    };
                    let vector = super::vector::element(scene, painted, behavior);
                    el = el.relative().child(div().absolute().inset_0().child(vector));
                } else {
                    let fit = if node.style.iter().any(|s| matches!(s, t::Style::ObjectCover)) {
                        gpui::ObjectFit::Cover
                    } else {
                        gpui::ObjectFit::Contain
                    };
                    // In a box with a height, the image covers the box exactly
                    // (absolutely positioned, so its size resolves against the
                    // box's). As a normal child its 100% height doesn't resolve
                    // in block layout, so the picture's own aspect ratio sets it:
                    // a square picture in a wide box came out square and was
                    // cropped rather than fitted.
                    let remote = path
                        .strip_prefix("thumbnail:")
                        .or_else(|| path.strip_prefix("scoped-image:"))
                        .unwrap_or(path);
                    let image = if crate::computers::images::is_handle(remote) {
                        // Another computer's picture: from memory, never a file.
                        let image = crate::computers::images::element(remote, cx);
                        // A thumbnail, once it's here, is drawn on a tile's surface,
                        // as a local one is: what a card shows under it until then
                        // (the file's name) doesn't show through a transparent one.
                        let here = path.starts_with("thumbnail:")
                            && crate::computers::images::held(remote, cx).is_some();
                        if here {
                            image.bg(resolve_color(&t::Color::Token("code-bg".into())))
                        } else {
                            image
                        }
                    } else if let Some(file) = path.strip_prefix("thumbnail:") {
                        crate::ui::thumbnail::thumbnail(file)
                    } else if let Some(file) = path.strip_prefix("scoped-image:") {
                        crate::ui::thumbnail::scoped_image(file)
                    } else {
                        img(std::path::PathBuf::from(path))
                    }
                    .object_fit(fit);
                    el = if node.style.iter().any(|s| matches!(s, t::Style::H(_))) {
                        el.relative().child(image.absolute().top_0().left_0().size_full())
                    } else {
                        el.child(image.size_full())
                    };
                }
            }
            t::NodeKind::Spinner => {
                el = el.child(spinner());
            }
            t::NodeKind::TextInput(spec) => {
                let input = inputs::get_or_create(&self.plugin, spec, self.drawn(), cx);
                self.focusables.push(input.focus_handle(cx));
                // The input grows to `max_lines` and scrolls itself past
                // that, following the caret.
                el = el.child(
                    div()
                        .w_full()
                        // A press in the input is the input's: without this an
                        // ancestor's `click` fires on release too, and one that
                        // focuses the view (`focus-view-itself`) takes the
                        // keyboard straight back from the input.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(input),
                );
            }
            t::NodeKind::List(spec) => {
                // `scroll-to-child` on a list: bring that row into view
                // (in this view, if it was this view that asked).
                let request = cx.default_global::<ScrollRequests>().take_request(
                    &self.plugin,
                    &spec.id,
                    self.view_id,
                );
                let bottom = request.is_some_and(|r| r.bottom);
                let request = request.map(|r| {
                    let row = r.child as usize;
                    (row, self.lists.get(&spec.id).is_some_and(|e| heights_known(&e.state, row)))
                });
                let (state, spliced_from) = self.sync_list(spec);
                if request.is_some()
                    && let Some(seen) = self.lists.get_mut(&spec.id).and_then(|e| e.seen.as_mut())
                {
                    seen.requested();
                }
                match request {
                    // Past the last row: the end, following it again if the
                    // list follows its tail (a message just sent).
                    Some((row, _)) if row >= spec.items.len() => {
                        if spec.follow_tail {
                            state.set_follow_mode(FollowMode::Tail);
                        } else {
                            state.scroll_to_end();
                        }
                    }
                    // Rows spliced in have no heights yet. A list that reports
                    // what's read puts the row at its top, where reading
                    // starts. One asked to put it at the bottom does, as the
                    // row is laid out (`at_bottom`).
                    Some((row, known)) => {
                        reveal_row(
                            &state,
                            row,
                            known
                                && !bottom
                                && !spec.report_seen
                                && spliced_from.is_none_or(|from| from > row),
                        );
                        if let Some(entry) = self.lists.get(&spec.id) {
                            entry.bottom.set(bottom.then_some(row));
                        }
                    }
                    None => {}
                }
                let first = self.list_fills.get(&spec.id).copied();
                if let Some(entry) = self.lists.get_mut(&spec.id) {
                    entry.fill = first.and_then(|first| {
                        Fill::new(first, spec.items.len(), &state, entry.fill.as_deref())
                    });
                }
                let list_id = spec.id.clone();
                let rows = list(
                    state.clone(),
                    cx.processor(move |this, row: usize, window, cx| {
                        this.render_row(&list_id, row, window, cx)
                    }),
                )
                .size_full();
                // A list whose plugin marks it (the transcript) gets them on
                // its bar, which it keeps with no marks at all.
                // Others that follow their tail (logs) go without.
                let probe = self.seen_probe(&spec.id, &state, cx);
                el = match self.list_marks.get(&spec.id) {
                    Some(marks) => el.child(scrollbar::marked_list(rows, state, marks.clone())),
                    None if spec.follow_tail => el.child(rows),
                    None => el.child(scrollbar::list(rows, state)),
                };
                // After the list, so it measures what the list laid out.
                el = el.children(probe);
            }
            t::NodeKind::Slot(spec) => {
                // `h-auto` on a slot: as tall as what it shows (a panel in a
                // scrolling column), not filling the box it's in.
                let fit = node.style.iter().any(|s| matches!(s, t::Style::H(t::Length::Auto)));
                el = el.child(self.build_slot(spec, fit, slot_sized || sized, cx));
            }
            t::NodeKind::FileView(spec) if self.remote.is_some() => {
                el = el.child(self.remote_text(None, Some(spec.file), window, cx));
            }
            t::NodeKind::Terminal(spec) if self.remote.is_some() => {
                // Interactive where the computer offers it, else its screen
                // as text, as before.
                let interactive = self.remote.as_ref().is_some_and(|r| {
                    crate::computers::panels::terminal_access(&r.server, cx).input
                });
                if interactive {
                    el = el.child(self.remote_terminal(spec, window, cx));
                } else {
                    el = el.child(self.remote_text(Some(&spec.process), None, window, cx));
                }
            }
            t::NodeKind::FileView(spec) => {
                el = el.child(crate::ui::file_view::element(&self.plugin, spec, cx));
                if let Some(handle) =
                    crate::ui::file_view::focus_handle(&self.plugin, spec.file, cx)
                {
                    self.focusables.push(handle);
                }
            }
            t::NodeKind::Terminal(spec) => {
                el = el.child(crate::ui::terminal::element(&self.plugin, spec, window, cx));
                if let Some(handle) =
                    crate::ui::terminal::focus_handle(&self.plugin, &spec.process, cx)
                {
                    self.focusables.push(handle);
                }
            }
            t::NodeKind::Split(spec) => {
                el = self.build_split(el, tree, node, spec, sel, &inherited, window, cx);
            }
            t::NodeKind::Icon(_) | t::NodeKind::Overlay(_) => unreachable!(),
        }
        if let Some(outer) = outer {
            self.scroller = outer;
        }
        let el = self.drop_highlight(el, node, cx);
        let has = |f: fn(&t::Style) -> bool| node.style.iter().any(f);
        let (y, x) = (
            has(|s| matches!(s, t::Style::ScrollY)),
            has(|s| matches!(s, t::Style::ScrollX | t::Style::ScrollXOnly)),
        );
        let el = if y || x {
            let handle =
                node.id.as_ref().and_then(|id| self.scrolls.get(id)).map(|s| s.handle.clone());
            scrollbar::scroll_box(el, handle, y, x).into_any_element()
        } else {
            el.into_any_element()
        };
        let el =
            match node.id.as_ref().filter(|id| {
                self.glide_prefixes.iter().any(|prefix| id.starts_with(prefix.as_str()))
            }) {
                Some(id) => glide::Glide::new(el, id.clone(), self.glides.clone(), self.gliding)
                    .into_any_element(),
                None => el,
            };
        // A halo goes around it: note where it's laid out.
        match node.id.as_ref().filter(|id| tree.halo_targets.contains(*id)) {
            Some(id) => halo::Place::new(el, id.clone(), self.halos.clone(), self.rendered_in)
                .into_any_element(),
            None => el,
        }
    }

    /// A box with the node's styles, hover styles and event handlers (those
    /// of `part` of it). `ix` is the node's index in its tree, `pos` its
    /// place among its parent's children.
    ///
    /// Handlers keep a `NodeAt` and read their action when they fire, so
    /// drawing a frame doesn't copy any.
    fn base(
        &mut self,
        tree: &Rc<Tree>,
        ix: usize,
        part: Part,
        pos: usize,
        inherited: &mut Inherited,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let node = &tree.nodes[ix];
        let at = || NodeAt { tree: tree.clone(), ix };
        let styles: &[t::Style] = if part == Part::IconBox { &[] } else { &node.style };
        let id = match &tree.prepared[ix].id {
            Some(id) => ElementId::Name(id.clone()),
            // Its place among its siblings, not its index in the list: GPUI scopes
            // ids by their parents already, and the list index of every
            // ancestor (the root is last) shifts whenever a node comes or goes
            // anywhere in the view. A shifted id is a new element to GPUI, which
            // drops its pending press: the click is lost and drags never start.
            None => ElementId::Integer(pos as u64),
        };
        let mut el = div().id(id);
        // Slots, lists, terminals and splits fill the box they're put in (overridable by
        // styles): none of them has a natural size of its own.
        if matches!(
            node.kind,
            t::NodeKind::Slot(_)
                | t::NodeKind::List(_)
                | t::NodeKind::Terminal(_)
                | t::NodeKind::FileView(_)
                | t::NodeKind::Split(_)
        ) {
            el = el.size_full().flex().flex_col();
        }
        // Drop targets anchor their edge highlight.
        if handler_of(node, t::EventKind::Drop).is_some() {
            el = el.relative();
        }
        let mut el = apply_styles(el, styles);
        let scrolls = styles
            .iter()
            .any(|s| matches!(s, t::Style::ScrollY | t::Style::ScrollX | t::Style::ScrollXOnly));
        if scrolls && let Some(id) = &node.id {
            let scroll = match self.scrolls.get_mut(id) {
                Some(scroll) => scroll,
                None => {
                    let restore =
                        scrolls::take_box(&self.plugin, &self.surface, &self.reference, id);
                    self.scrolls.entry(id.clone()).or_insert_with(|| ScrollBox {
                        handle: ScrollHandle::default(),
                        drawn: false,
                        restore,
                    })
                }
            };
            scroll.drawn = true;
            el = el.track_scroll(&scroll.handle);
            if let Some(pending) = &scroll.restore {
                // Layout clamps the offset to the content: wait (a frame at a
                // time) until there's enough of it, or until giving up.
                let (to, max) = (pending.at, scroll.handle.max_offset());
                if (-to.y <= max.y && -to.x <= max.x) || pending.expired() {
                    scroll.handle.set_offset(to);
                    scroll.restore = None;
                } else {
                    cx.notify();
                }
            }
            if let Some(child) =
                cx.default_global::<ScrollRequests>().take(&self.plugin, id, self.view_id)
            {
                scroll.handle.scroll_to_item(child as usize);
            }
        }
        if let Some(id) = &node.id {
            el = self.backdrop(el, id, cx);
            el = self.reveal(el, node, id, cx);
        }
        for style in styles {
            match style {
                t::Style::ScrollY => el = el.overflow_y_scroll(),
                t::Style::ScrollX => el = el.overflow_x_scroll(),
                // Without the restriction GPUI turns a vertical wheel over it
                // into a sideways scroll, so scrolling the page past it would
                // slide it (as code blocks found).
                t::Style::ScrollXOnly => el = el.overflow_x_scroll().restrict_scroll_to_axis(),
                t::Style::WindowDrag => el = super::root::window_drag(el),
                _ => {}
            }
        }
        if !node.hover.is_empty() {
            if let Some(color) = node.hover.iter().rev().find_map(|s| match s {
                t::Style::TextColor(c) => Some(resolve_color(c)),
                _ => None,
            }) {
                let group = self.hover_group(ix);
                el = el.group(group.clone());
                inherited.hover = Some((group, color));
            }
            el = el.hover(|s| apply_styles(s, &node.hover));
        }
        if node.tooltip.is_some() {
            let at = at();
            el = el.tooltip(move |_, cx| {
                let text: SharedString = at.node().tooltip.clone().unwrap_or_default().into();
                cx.new(|_| Tooltip(text)).into()
            });
        }
        if let Some(slider) = self.slider_of(node, cx) {
            el = self.slider(el, slider, cx);
        }
        self.handlers(el, tree, ix, part, cx)
    }

    /// The node's event handlers (those of `part` of it) and drop targets on
    /// its box.
    fn handlers(
        &self,
        mut el: Stateful<Div>,
        tree: &Rc<Tree>,
        ix: usize,
        part: Part,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let node = &tree.nodes[ix];
        let at = || NodeAt { tree: tree.clone(), ix };
        let mut dragging = false;
        let slider = self.slider_of(node, cx).is_some();
        for (h, handler) in node.on.iter().enumerate() {
            if part == Part::Floating && handler.event == t::EventKind::ClickOutside {
                continue;
            }
            el = match handler.event {
                // A slider's press moves it (see `base`); its ⌘-click goes unused.
                t::EventKind::Click if slider => el,
                t::EventKind::Click => {
                    // With ⌘ held, the node's `cmd-click` action instead.
                    let with_cmd = handler_of(node, t::EventKind::CmdClick);
                    let at = at();
                    el
                        // Keep the press from starting a window drag or a text selection.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            let h = match with_cmd {
                                Some(cmd) if super::keys::secondary(event.modifiers()) => cmd,
                                _ => h,
                            };
                            this.fire_click(at.action(h).to_owned(), event, cx)
                        }))
                }
                // A node with only a ⌘-click: plain clicks do nothing.
                t::EventKind::CmdClick if handler_of(node, t::EventKind::Click).is_none() => {
                    let at = at();
                    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(
                        cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if super::keys::secondary(event.modifiers()) {
                                this.fire_click(at.action(h).to_owned(), event, cx)
                            }
                        }),
                    )
                }
                t::EventKind::RightClick => {
                    let at = at();
                    el.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.fire(t::UiEvent::Action(at.action(h).to_owned()), cx)
                        }),
                    )
                }
                // Pressed and released on the node, as browsers close a tab
                // (`aux-click`: GPUI's click for the other buttons).
                t::EventKind::MiddleClick => {
                    let at = at();
                    el.on_aux_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.is_middle_click() {
                            cx.stop_propagation();
                            this.fire(t::UiEvent::Action(at.action(h).to_owned()), cx)
                        }
                    }))
                }
                t::EventKind::ClickOutside => {
                    let at = at();
                    el.on_mouse_down_out(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.fire(t::UiEvent::Action(at.action(h).to_owned()), cx)
                    }))
                }
                t::EventKind::DropFiles => {
                    let at = at();
                    el.drag_over::<ExternalPaths>(|s, _, _, _| s.bg(theme::accent_soft())).on_drop(
                        cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                            let paths = paths.paths().iter().map(|p| p.plugin_path()).collect();
                            this.fire(
                                t::UiEvent::FilesDropped((at.action(h).to_owned(), paths)),
                                cx,
                            )
                        }),
                    )
                }
                t::EventKind::Hover => {
                    let at = at();
                    el.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if let Some(remote) = &this.remote {
                            if remote.events && !this.remote_inert(cx) {
                                panels::hover(
                                    remote.mount,
                                    remote.generation,
                                    at.action(h).to_owned(),
                                    *hovered,
                                    cx,
                                );
                            }
                        } else {
                            let edge = if *hovered { "in" } else { "out" };
                            this.fire(t::UiEvent::Action(format!("{}:{edge}", at.action(h))), cx);
                        }
                    }))
                }
                t::EventKind::Drag | t::EventKind::DragReference => {
                    if dragging {
                        continue; // one drag source per node
                    }
                    dragging = true;
                    let drag = NodeDrag {
                        plugin: self.drag_owner(),
                        from: self.remote.as_ref().and_then(|r| r.source.clone()),
                        node: at(),
                        handler: h,
                        alive: Rc::new(()),
                    };
                    let view = cx.weak_entity();
                    el
                        // Keep the press from starting a window drag or a text selection.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(is_dragged(&drag.plugin, &handler.action, drag.mount(), cx), |el| {
                            el.opacity(0.4)
                        })
                        .on_drag(drag, move |drag, grab, _, cx| {
                            let alive = Rc::downgrade(&drag.alive);
                            cx.set_global(DraggedNode(Some(ActiveNodeDrag {
                                plugin: drag.plugin.clone(),
                                payload: drag.payload().to_owned(),
                                mount: drag.mount(),
                                alive: alive.clone(),
                            })));
                            cx.set_global(DropState::default());
                            // Dim it where it was (`is_dragged`).
                            cx.refresh_windows();
                            let registry = cx.try_global::<registry::PluginRegistry>();
                            let card =
                                registry.and_then(|r| r.drag_card(&drag.plugin, drag.payload()));
                            let watch = registry
                                .and_then(|r| r.drag_watch(&drag.plugin, drag.payload()))
                                .cloned();
                            let look = match card {
                                Some(card) => Ghost::Card(card),
                                None => Ghost::Label(drag.label()),
                            };
                            let ghost = cx.new(|_| DragGhost(Some((look, grab))));
                            if drag.reference() {
                                HoveredReference::end_with(&ghost, alive.clone(), cx);
                            }
                            if let Some(watch) = watch {
                                FollowedDrag::start(
                                    FollowedDrag {
                                        plugin: drag.plugin.clone(),
                                        view: view.clone(),
                                        watch,
                                        payload: drag.payload().to_owned(),
                                        over: None,
                                        alive,
                                    },
                                    &ghost,
                                    cx,
                                );
                            }
                            ghost
                        })
                }
                // Drops: handled together below, as one node can take both kinds.
                // A ⌘-click next to a click: part of the click's handler above.
                // `link` is the markdown's (see `NodeKind::Markdown` above).
                t::EventKind::Drop
                | t::EventKind::DropReference
                | t::EventKind::CmdClick
                | t::EventKind::Link => el,
            };
        }
        // Each drop handler, with the axis of the list the node is an item of.
        let drop_handler = |event| {
            let h = handler_of(node, event)?;
            let action = &node.on[h].action;
            let axis = if let Some(remote) = &self.remote {
                panels::list_axis(remote.mount, action, cx)
            } else {
                cx.try_global::<registry::PluginRegistry>()
                    .and_then(|r| r.list_axis(&self.plugin, action))
            };
            Some((h, axis))
        };
        let (own, reference) =
            (drop_handler(t::EventKind::Drop), drop_handler(t::EventKind::DropReference));
        if own.is_some() || reference.is_some() {
            let targets = DropTargets {
                plugin: self.drag_owner(),
                computer: self.computer().map(str::to_owned),
                mount: self.remote.as_ref().map(|r| r.mount),
                node: at(),
                own,
                reference,
            };
            el = Self::drop_target(el, targets, cx);
        }
        el
    }

    /// The slider `node` is (`sliders`), if it's one: by its click action.
    fn slider_of(&self, node: &t::Node, cx: &App) -> Option<registry::Slider> {
        let h = handler_of(node, t::EventKind::Click)?;
        let action = &node.on[h].action;
        if let Some(remote) = &self.remote {
            let mut slider = panels::slider(remote.mount, action, cx)?;
            if let Some(&(stop, version)) = remote.slides.get(&slider.prefix)
                && version == remote.version
            {
                slider.stop = stop;
            }
            return Some(slider);
        }
        cx.try_global::<registry::PluginRegistry>()?.slider(&self.plugin, action)
    }

    /// Make `el` the slider: draw its track and thumb, and move it by
    /// pointer (press, drag) and keys (once pressed, it has the keyboard).
    fn slider(
        &mut self,
        el: Stateful<Div>,
        slider: registry::Slider,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = self
            .sliders
            .entry(slider.prefix.clone())
            .or_insert_with(|| SliderState { focus: cx.focus_handle(), track: Rc::default() });
        let (focus, track) = (state.focus.clone(), state.track.clone());
        self.focusables.push(focus.clone());
        let focused = self.focused_slider.as_deref() == Some(slider.prefix.as_str());
        let dragging = self.slider_drag.as_ref().is_some_and(|drag| drag.prefix == slider.prefix);
        let registry::Slider { prefix, stops, stop } = slider;
        let mut el = el
            .relative()
            .cursor_pointer()
            .track_focus(&focus)
            .child(slider::track(stop, stops, focused, track.clone()))
            .on_mouse_down(MouseButton::Left, {
                let prefix = prefix.clone();
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // Keep the press from starting a window drag or a text selection.
                    cx.stop_propagation();
                    window.focus(&focus, cx);
                    let at =
                        track.get().map_or(stop, |b| slider::stop_at(event.position.x, b, stops));
                    this.slider_drag = Some(SliderDrag { prefix: prefix.clone(), stops, sent: at });
                    this.slide(&prefix, stop, at, cx);
                })
            })
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if keystroke.modifiers.modified() {
                    return;
                }
                if let Some(to) = slider::key_stop(&keystroke.key, stop, stops) {
                    cx.stop_propagation();
                    this.slide(&prefix, stop, to, cx);
                }
            }));
        // While dragging: follow the pointer anywhere in the window, and stop
        // on release (or once the button is found up).
        if dragging {
            let view = cx.entity().downgrade();
            el = el.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let moved = view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let _ = moved.update(cx, |this, cx| this.slider_moved(event, cx));
                        });
                        let released = view;
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = released.update(cx, |this, cx| {
                                    this.slider_drag = None;
                                    cx.notify();
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            );
        }
        el
    }

    /// The pointer moved while a slider is dragged: send the stop under it,
    /// if it's a new one.
    fn slider_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.slider_drag = None;
            cx.notify();
            return;
        }
        let Some(drag) = &self.slider_drag else { return };
        let Some(bounds) = self.sliders.get(&drag.prefix).and_then(|s| s.track.get()) else {
            return;
        };
        let (prefix, from) = (drag.prefix.clone(), drag.sent);
        let at = slider::stop_at(event.position.x, bounds, drag.stops);
        if let Some(drag) = &mut self.slider_drag {
            drag.sent = at;
        }
        self.slide(&prefix, from, at, cx);
    }

    /// Move the slider with `prefix` from stop `from` to `to`: tell the
    /// plugin, which renders it there.
    fn slide(&mut self, prefix: &str, from: u32, to: u32, cx: &mut Context<Self>) {
        if from != to && !self.remote_inert(cx) {
            if let Some(remote) = &mut self.remote {
                if remote.events {
                    panels::slide(remote.mount, remote.generation, prefix.to_owned(), to, cx);
                    remote.slides.insert(prefix.to_owned(), (to, remote.version));
                }
            } else {
                self.fire(t::UiEvent::Action(format!("{prefix}:{to}")), cx);
            }
        }
        cx.notify();
    }

    /// The group name for node `ix`'s hover styles: icons inside it light up
    /// with it.
    fn hover_group(&mut self, ix: usize) -> SharedString {
        let view = self.view_id;
        self.hover_groups.entry(ix).or_insert_with(|| format!("hover-{view}-{ix}").into()).clone()
    }

    /// Accept drags: the plugin's own on its `drop` action, references from
    /// any plugin on its `drop-reference` action.
    fn drop_target(
        el: Stateful<Div>,
        targets: DropTargets,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Every target under the pointer hears the drag, nested ones too (a
        // sidebar row inside the layout's pane): `DropState` picks the one
        // that shows the drop and gets it. GPUI hands the drop to the
        // innermost target, which passes it on.
        // GPUI dispatches by payload type. A node may also accept Finder files.
        el.on_drag_move(cx.listener(move |this, event: &DragMoveEvent<NodeDrag>, _, cx| {
            let drag = event.drag(cx);
            let (accepts, reference) =
                targets.action_for(drag).map_or((None, None), |(action, axis, payload)| {
                    (Some((action, axis)), drag.reference().then(|| payload.into_owned()))
                });
            let view = cx.weak_entity();
            let mover = Mover { view_id: this.view_id, view, plugin: &targets.plugin };
            let check = cx.update_default_global::<DropState, _>(|state, _| {
                state.track(mover, accepts, reference, event.bounds, event.event.position)
            });
            if check {
                cx.defer(DropState::settle);
            }
        }))
        .on_drop(cx.listener(|this, drag: &NodeDrag, _, cx| this.drop_node(drag, cx)))
    }

    /// `drag` was dropped: the target the drag picked (see `DropState`) gets it.
    fn drop_node(&mut self, drag: &NodeDrag, cx: &mut Context<Self>) {
        cx.set_global(DraggedNode(None));
        let Some(owner) = cx.update_default_global::<DropState, _>(|state, _| state.take()) else {
            return;
        };
        let arrival = DropArrival {
            payload: drag.payload().to_owned(),
            reference: drag.reference(),
            from: drag.from.clone(),
        };
        if owner.view_id == self.view_id {
            self.receive_drop(owner.action, owner.edge, arrival, cx);
        } else if let Some(view) = owner.view.upgrade() {
            view.update(cx, |view, cx| view.receive_drop(owner.action, owner.edge, arrival, cx));
        }
    }

    fn receive_drop(
        &mut self,
        action: String,
        edge: t::DropEdge,
        drag: DropArrival,
        cx: &mut Context<Self>,
    ) {
        if self.remote_inert(cx) {
            return;
        }
        if let Some(remote) = &self.remote {
            if remote.events
                && let Some(from) = drag.from.filter(|from| from.server == remote.server)
            {
                panels::drop(
                    remote.mount,
                    remote.generation,
                    from.mount,
                    action,
                    drag.payload,
                    edge,
                    drag.reference,
                    cx,
                );
            }
            return;
        }
        let Some(payload) =
            drag_payload_for(drag.from.as_deref(), drag.reference, &drag.payload, None)
        else {
            return;
        };
        let action = if drag.reference
            && let Some(action) = action.strip_prefix(MENTION_TARGET)
        {
            action.to_owned()
        } else {
            action
        };
        let info = t::DropInfo { action, payload: payload.into_owned(), edge };
        let event = if drag.reference {
            t::UiEvent::ReferenceDropped(info)
        } else {
            t::UiEvent::Dropped(info)
        };
        self.fire(event, cx);
    }

    /// Frosted glass behind node `id` if the plugin asked for it there
    /// (`backdrop-blur`), and the bounds of a glass's cutout if `id` is one.
    /// Both come from a canvas filling the node: GPUI lays everything out
    /// before it paints, so when the glass's canvas paints, its cutout's bounds
    /// are this frame's.
    #[cfg(target_os = "macos")]
    fn backdrop(&mut self, el: Stateful<Div>, id: &str, cx: &mut Context<Self>) -> Stateful<Div> {
        use crate::ui::backdrop::{self, Card, Glass};
        let glass_key = |id: &str| format!("{}/{}/{id}", self.plugin, self.view_id);
        let backdrops = &cx.default_global::<Backdrops>().0;
        if let Some(spec) = backdrops.get(&self.plugin, id).cloned() {
            let key = glass_key(id);
            self.backdrops.insert(key.clone());
            let cutout = spec.cutout.as_deref().map(glass_key);
            let rim = spec.rim.as_ref().map(resolve_color);
            let dark = theme::app_bg().l < 0.5;
            let card = (spec.title.is_some() || !spec.hints.is_empty()).then(|| Card {
                title: spec.title.clone(),
                hints: spec.hints.clone(),
                text: theme::text(),
                muted: theme::text_muted(),
                background: theme::surface_raised(),
                border: theme::border_strong(),
            });
            let fill = canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let cutout = cutout
                        .and_then(|c| CUTOUTS.with_borrow(|cutouts| cutouts.get(&c).copied()));
                    backdrop::show(
                        window,
                        &key,
                        Glass { bounds, cutout, radius: spec.radius, rim, dark, card },
                    );
                },
            );
            return el.relative().child(fill.absolute().top_0().left_0().size_full());
        }
        let is_cutout =
            backdrops.of(&self.plugin).any(|(_, spec)| spec.cutout.as_deref() == Some(id));
        if is_cutout {
            // Keyed by the glass's key with the cutout's id in place of the glass's.
            let key = glass_key(id);
            let fill = canvas(
                move |bounds, _, _| {
                    CUTOUTS.with_borrow_mut(|cutouts| cutouts.insert(key, bounds));
                },
                |_, (), _, _| {},
            );
            return el.relative().child(fill.absolute().top_0().left_0().size_full());
        }
        el
    }

    #[cfg(not(target_os = "macos"))]
    fn backdrop(&mut self, el: Stateful<Div>, _id: &str, _cx: &mut Context<Self>) -> Stateful<Div> {
        el
    }

    /// A node `scroll-to-node` asked to show: once it's laid out, whatever
    /// scrolls it moves to show it (after the frame, as the list's own
    /// layout is going on now).
    fn reveal(
        &self,
        el: Stateful<Div>,
        node: &t::Node,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(scroller) = self.scroller.clone() else { return el };
        if cx.default_global::<NodeReveals>().0.take(&self.plugin, id).is_none() {
            return el;
        }
        let view = cx.weak_entity();
        let measure = canvas(
            move |bounds, _, cx| {
                let view = view.clone();
                cx.defer(move |cx| {
                    scroller.reveal(bounds);
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |_, cx| cx.notify());
                    }
                });
            },
            |_, (), _, _| {},
        );
        // The measure fills the node; an absolute node is its own anchor already.
        let el = if node.style.iter().any(|s| matches!(s, t::Style::Absolute)) {
            el
        } else {
            el.relative()
        };
        el.child(measure.absolute().top_0().left_0().size_full())
    }

    /// The page the plugin showed over node `id` (`webview-show`), filling
    /// it. Its focus handle is one of this view's widgets.
    #[cfg(target_os = "macos")]
    fn webview(
        &mut self,
        el: Stateful<Div>,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(&handle) = cx.default_global::<Webviews>().0.get(&self.plugin, id) else {
            return el;
        };
        let Some((page, focus)) = crate::ui::webview::element(handle, self.view_id, window, cx)
        else {
            return el;
        };
        self.focusables.push(focus);
        let el = el.relative().child(div().absolute().top_0().left_0().size_full().child(page));
        // GPUI finds no drop target under a page, which takes the mouse there.
        // While something's dragged (the window draws afresh as a drag starts
        // and ends), this takes the drop for the target the drag picked.
        if !cx.has_active_drag() {
            return el;
        }
        el.child(
            div()
                .id("webview-drop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_drop(cx.listener(|this, drag: &NodeDrag, _, cx| this.drop_node(drag, cx))),
        )
    }

    #[cfg(not(target_os = "macos"))]
    fn webview(
        &mut self,
        el: Stateful<Div>,
        _id: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        el
    }

    /// Take away the glass this view drew before but not in this render.
    fn sweep_backdrops(&mut self, before: std::collections::HashSet<String>) {
        #[cfg(target_os = "macos")]
        for key in before.difference(&self.backdrops) {
            crate::ui::backdrop::hide(key);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = before;
    }

    fn build_icon(
        &mut self,
        tree: &Rc<Tree>,
        ix: usize,
        pos: usize,
        name: &str,
        inherited: &Inherited,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &tree.nodes[ix];
        let icon = if let Some(app_icon) = icons::AppIcon::from_icon_name(name) {
            // Resized for the size it's drawn at (16 by default, as `size_4`).
            let points = node
                .style
                .iter()
                .filter_map(|s| match s {
                    t::Style::W(t::Length::Px(px)) | t::Style::H(t::Length::Px(px)) => Some(*px),
                    _ => None,
                })
                .fold(16_f32, f32::max);
            apply_styles(
                img(icons::app_icon_at(app_icon, points)).flex_none().size_4(),
                &node.style,
            )
            .into_any_element()
        } else {
            let mut svg = Icon::named(name, cx).size_4();
            if let Some(color) = inherited.color {
                svg = svg.text_color(color);
            }
            if let Some((group, color)) = inherited.hover.clone() {
                svg = svg.group_hover(group, move |s| s.text_color(color));
            }
            apply_styles(svg, &node.style).into_any_element()
        };
        if node.on.is_empty() && node.tooltip.is_none() && node.hover.is_empty() {
            return icon;
        }
        // Interactive icon: give it a box for the handlers.
        let mut inherited = inherited.clone();
        self.base(tree, ix, Part::IconBox, pos, &mut inherited, cx).child(icon).into_any_element()
    }

    #[expect(clippy::too_many_arguments, reason = "the layout pass threads its state through")]
    fn build_overlay(
        &mut self,
        tree: &Rc<Tree>,
        ix: usize,
        pos: usize,
        anchor: t::OverlayAnchor,
        sel: &mut SelCtx,
        inherited: &Inherited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &tree.nodes[ix];
        // The floating box gets the node's styles; `click-outside` handlers
        // become a backdrop so the click doesn't also hit what's below.
        let outside = handler_of(node, t::EventKind::ClickOutside).is_some();
        if outside {
            // Recorded before its children, so a popup opened from this one
            // comes after it: Esc closes the topmost first.
            let actions = node
                .on
                .iter()
                .filter(|h| h.event == t::EventKind::ClickOutside)
                .map(|h| h.action.clone())
                .collect();
            self.popups.push(screen::Popup {
                view: self.view_id,
                owner: cx.entity().downgrade(),
                actions,
            });
        }
        let mut inner_inherited = inherited.clone();
        let mut content = self
            .base(tree, ix, Part::Floating, pos, &mut inner_inherited, cx)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (pos, &child) in node.children.iter().enumerate() {
            content = content.child(self.build(
                tree,
                child as usize,
                pos,
                sel,
                &inner_inherited,
                window,
                cx,
            ));
        }
        let corner = match anchor {
            t::OverlayAnchor::BelowLeft => Anchor::TopLeft,
            t::OverlayAnchor::BelowRight => Anchor::TopRight,
            t::OverlayAnchor::AboveLeft => Anchor::BottomLeft,
            t::OverlayAnchor::AboveRight => Anchor::BottomRight,
        };
        let mut anchor_box = div().absolute().size_0();
        anchor_box = match anchor {
            t::OverlayAnchor::BelowLeft => anchor_box.top_full().left_0(),
            t::OverlayAnchor::BelowRight => anchor_box.top_full().right_0(),
            t::OverlayAnchor::AboveLeft => anchor_box.bottom_full().left_0(),
            t::OverlayAnchor::AboveRight => anchor_box.bottom_full().right_0(),
        };
        let backdrop = outside.then(|| {
            let viewport = window.viewport_size();
            let at = NodeAt { tree: tree.clone(), ix };
            deferred(
                anchored()
                    .position_mode(gpui::AnchoredPositionMode::Window)
                    .position(point(px(0.), px(0.)))
                    .child(
                        div()
                            .id(ElementId::NamedInteger(
                                SharedString::new_static("backdrop"),
                                ix as u64,
                            ))
                            .w(viewport.width)
                            .h(viewport.height)
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    for h in at
                                        .node()
                                        .on
                                        .iter()
                                        .filter(|h| h.event == t::EventKind::ClickOutside)
                                    {
                                        this.fire(t::UiEvent::Action(h.action.clone()), cx);
                                    }
                                }),
                            ),
                    ),
            )
            .priority(super::root::MODAL_PRIORITY)
        });
        let floating = content;
        anchor_box
            .children(backdrop)
            .child(
                deferred(
                    anchored().anchor(corner).snap_to_window_with_margin(px(8.)).child(floating),
                )
                // After the backdrop, which shares it: ties draw in order.
                .priority(super::root::MODAL_PRIORITY),
            )
            .into_any_element()
    }

    /// A closed fenced block in `lang`, drawn by the plugin that claims the
    /// language (`fence-info`): its panel, mounted in a slot as tall as it
    /// draws itself. None (so it shows as code) when nobody running claims
    /// it, or when it's this view's own plugin (whose own source shown as
    /// code would mount itself again).
    fn fence(
        &mut self,
        lang: &str,
        source: &SharedString,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // This Mac's plugins never draw what another computer sent.
        if self.remote.is_some() {
            return None;
        }
        let registry = cx.try_global::<registry::PluginRegistry>()?;
        let panel = registry.fence_for(lang, cx.global::<super::config::UiConfig>())?;
        if registry::split_qualified(&panel).is_some_and(|(plugin, _)| plugin == self.plugin) {
            return None;
        }
        // Worked out once per block, not on every frame: the props hold the
        // whole source.
        let at = source.as_ptr() as usize;
        let memo = match self.fence_memo.entry(at) {
            hash_map::Entry::Occupied(e)
                if e.get().lang == lang && e.get().panel == panel && e.get().source == *source =>
            {
                e.into_mut()
            }
            entry => {
                let props = serde_json::json!({ "lang": lang, "source": &**source }).to_string();
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    props.hash(&mut hasher);
                    hasher.finish()
                };
                let spec = t::SlotSpec {
                    show: format!("panel:{panel}"),
                    id: format!("fence:{key:016x}:0"),
                    props,
                };
                let memo = FenceMemo {
                    source: source.clone(),
                    lang: lang.to_owned(),
                    panel,
                    key,
                    spec: Rc::new(spec),
                    used: false,
                };
                entry.insert_entry(memo).into_mut()
            }
        };
        memo.used = true;
        let (key, mut spec) = (memo.key, memo.spec.clone());
        // The same block twice in the view gets a slot each.
        let seen = self.fences_seen.entry(key).or_default();
        if *seen > 0 {
            Rc::make_mut(&mut spec).id = format!("fence:{key:016x}:{seen}");
        }
        *seen += 1;
        Some(self.build_slot(&spec, true, false, cx))
    }

    /// `sized`: the slot's box gets its size from the layout, so the view
    /// in it can be cached (GPUI lays a cached view out from its style
    /// alone, not from what it draws).
    fn build_slot(
        &mut self,
        spec: &t::SlotSpec,
        fit: bool,
        sized: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reference = &spec.show;
        if reference.is_empty() {
            return div().into_any_element();
        }
        // Another computer's panel, or a slot of a view it draws: resolved
        // there, before (and never by) a local plugin.
        if let Some(element) = self.build_remote_slot(spec, fit, sized, cx) {
            return element;
        }
        let panel = match registry::resolve_reference(reference, cx) {
            Ok(panel) => panel,
            Err(why) => return unavailable(&why),
        };
        // Windows open over everything (e.g. a pane saved before its panel
        // became one).
        if registry::window_of(&panel, cx).is_some() {
            return unavailable(&format!("“{panel}” opens as a window, not in a pane."));
        }
        let Some((plugin, surface)) = registry::split_qualified(&panel) else {
            return unavailable(&format!("No panel “{panel}”."));
        };
        // Compared with what each view was mounted for, not by a key: building
        // one would allocate for every pane on every frame.
        let shows = |view: &Entity<PluginView>| {
            let r = &view.read(cx).record;
            r.plugin == plugin
                && r.surface == surface
                && r.reference == *reference
                && r.props == spec.props
        };
        let found =
            self.slots.get(&spec.id).and_then(|slots| slots.iter().find(|s| shows(&s.view)));
        let view = match found {
            Some(slot) => slot.view.clone(),
            None => {
                // Checked only when mounting: the views it keeps passed.
                let known = self.refused.iter().find(|(id, p, _)| *id == spec.id && *p == panel);
                if let Some((.., why)) = known {
                    return unavailable(why);
                }
                let own = (&*self.record.plugin, &*self.record.surface);
                let levels = self.levels;
                if let Some(why) =
                    nesting_refused(&self.around, own, levels, plugin, surface, &panel)
                {
                    // Bounded, should a plugin keep asking for new things: past
                    // that, refused again on every frame, but not logged.
                    if self.refused.len() < MAX_REFUSED {
                        let (plugin, slot) = (&self.plugin, &spec.id);
                        plugin_log!(plugin, "[plugin {plugin}] slot {slot:?}: {why}");
                        self.refused.push((spec.id.clone(), panel.clone(), why.clone()));
                    }
                    return unavailable(&why);
                }
                let own = (self.record.plugin.clone(), self.record.surface.clone());
                let around = self.around.iter().cloned().chain([own]);
                let (plugin, surface) = (plugin.to_owned(), surface.to_owned());
                let mount = Mount {
                    props: spec.props.clone(),
                    reference: reference.clone(),
                    parent: Some(self.view_id),
                    slot: spec.id.clone(),
                    around: around.collect(),
                    levels: levels + 1,
                };
                let view = cx.new(|cx| PluginView::new(plugin, surface, mount, cx));
                let slot = Slot { view: view.clone(), seen: Instant::now() };
                self.slots.entry(spec.id.clone()).or_default().push(slot);
                view
            }
        };
        if view.read(cx).fit_height != fit || view.read(cx).sized != sized {
            view.update(cx, |view, _| {
                view.fit_height = fit;
                view.sized = sized;
            });
        }
        self.mounted_slots.push(view.clone());
        if fit {
            div().w_full().child(view).into_any_element()
        } else if sized {
            div().size_full().child(fill(&view)).into_any_element()
        } else {
            div().size_full().child(view).into_any_element()
        }
    }

    // ---- Another computer's views ----------------------------------------------------

    /// The view a slot shows when another computer draws it: a remote
    /// reference anywhere, or any slot of a view that computer draws (its
    /// panels mount there, as that view's children). `None`: a local slot.
    fn build_remote_slot(
        &mut self,
        spec: &t::SlotSpec,
        fit: bool,
        sized: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (remote, parent) = match &self.remote {
            Some(own) => {
                // Its computer's reference, mounted in this view's slot.
                let child = panels::RemoteRef::new(
                    &own.server,
                    &spec.show,
                    panels::RemoteProps { props: spec.props.clone(), ..Default::default() },
                );
                (child, Some((own.mount, spec.id.clone())))
            }
            None => (panels::parse(&spec.show)?, None),
        };
        // A new terminal on that computer is never mounted there: this
        // pane asks for one, then shows it, in the layout's pane `spec.id`
        // only when the root layout drew it. A panel's own slot ids are its
        // own (one may read `pane-3` too): a create started there is placed
        // nowhere, so it can't land in, or become the shell of, a workspace.
        if parent.is_none() && remote.reference == "terminal:new" {
            let slot = layout_pane_slot(&self.record, &spec.id);
            // The layout drawing it: a create starts only while it's shown.
            let layout = slot.map(|_| format!("{}/{}", self.record.plugin, self.record.surface));
            let (pane, focus, id) =
                crate::computers::terminals::create_pane(&remote, slot, layout.as_deref(), cx);
            let record = ViewRecord {
                id,
                plugin: crate::computers::ids::qualify(&remote.server, "hal.terminal").into(),
                surface: SharedString::default(),
                // None: the layout finds it by its slot, and its create id
                // would be a place no one goes back to (Recent).
                reference: SharedString::default(),
                props: spec.props.clone().into(),
                parent: Some(self.view_id),
                slot: spec.id.clone().into(),
            };
            self.host_panes.push((record, focus));
            return Some(pane);
        }
        let qualified = remote.qualified();
        let shows = |view: &Entity<PluginView>| {
            let r = &view.read(cx).record;
            *r.reference == *qualified && r.props == spec.props
        };
        let found =
            self.slots.get(&spec.id).and_then(|slots| slots.iter().find(|s| shows(&s.view)));
        let view = match found {
            Some(slot) => slot.view.clone(),
            None => {
                if self.levels > MAX_SLOT_DEPTH {
                    return Some(unavailable(&format!(
                        "Panels nest {MAX_SLOT_DEPTH} deep at most."
                    )));
                }
                let mount = Mount {
                    props: spec.props.clone(),
                    reference: qualified,
                    parent: Some(self.view_id),
                    slot: spec.id.clone(),
                    around: self.around.clone(),
                    levels: self.levels + 1,
                };
                let view = cx.new(|cx| PluginView::new_remote(&remote, parent, mount, cx));
                let slot = Slot { view: view.clone(), seen: Instant::now() };
                self.slots.entry(spec.id.clone()).or_default().push(slot);
                view
            }
        };
        if view.read(cx).fit_height != fit || view.read(cx).sized != sized {
            view.update(cx, |view, _| {
                view.fit_height = fit;
                view.sized = sized;
            });
        }
        self.mounted_slots.push(view.clone());
        Some(if fit {
            div().w_full().child(view).into_any_element()
        } else if sized {
            div().size_full().child(fill(&view)).into_any_element()
        } else {
            div().size_full().child(view).into_any_element()
        })
    }

    /// Row `row` (key `key`) of a remote view's list `list`, if its
    /// computer sent it. Rows on screen that it hasn't are asked for once
    /// the frame is laid out.
    fn remote_row(&mut self, list: &str, key: String, cx: &mut Context<Self>) -> Option<Rc<Tree>> {
        let remote = self.remote.as_mut()?;
        let nodes = panels::row(remote.mount, list, &key, cx)?;
        let tree = Rc::new(Tree::for_reference(nodes.to_vec(), &self.reference).ok()??);
        remote.row_sources.entry(list.to_owned()).or_default().insert(key.clone(), nodes);
        if let Some(entry) = self.lists.get_mut(list) {
            entry.cache.insert(key, tree.clone());
        }
        Some(tree)
    }

    /// Whether a remote view's cached row `key` of `list` is still the one
    /// its computer holds (always, for a local view).
    fn remote_row_fresh(&self, list: &str, key: &str, cx: &App) -> bool {
        let Some(remote) = &self.remote else { return true };
        let held = panels::row(remote.mount, list, key, cx);
        let built = remote.row_sources.get(list).and_then(|rows| rows.get(key));
        matches!((held, built), (Some(a), Some(b)) if Arc::ptr_eq(&a, b))
    }

    /// Row `row` of `list` was drawn (`missing`: its computer hasn't sent
    /// it): noted, and once the frame is laid out, the computer hears.
    fn note_remote_row(
        &mut self,
        list: &str,
        row: usize,
        missing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = self.remote.as_mut() else { return };
        remote.rows_drawn.note(list, row, missing);
        if !remote.rows_flush {
            remote.rows_flush = true;
            cx.defer_in(window, |this, _, cx| this.flush_rows(cx));
        }
    }

    /// Tell the computer which rows its lists show now, when that changed
    /// or a row is missing.
    fn flush_rows(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.remote.as_mut() else { return };
        remote.rows_flush = false;
        let mount = remote.mount;
        let lists = &self.lists;
        remote.rows_drawn.forget(|list| lists.contains_key(list));
        for (list, first, last) in remote.rows_drawn.take() {
            let Some(entry) = self.lists.get_mut(&list) else { continue };
            let keys: Vec<String> =
                entry.keys.iter().skip(first).take(last + 1 - first).cloned().collect();
            // What it doesn't show any more is dropped here too: rows held
            // stay bounded by what's on screen.
            let keep: std::collections::HashSet<&String> = keys.iter().collect();
            // As many as the computer holds for it, so a row drawn from
            // here still takes clicks there.
            let most = keys.len() + panels::row_slack(keys.len());
            if entry.cache.len() > most {
                entry.cache.retain(|k, _| keep.contains(k));
                if let Some(sources) = remote.row_sources.get_mut(&list) {
                    sources.retain(|k, _| keep.contains(k));
                }
            }
            let keep_start = first.saturating_sub(LOCAL_ROW_SLACK);
            let keep_end =
                last.saturating_add(1).saturating_add(LOCAL_ROW_SLACK).min(entry.keys.len());
            self.selection.borrow_mut().prune_outside(
                entry.base,
                LIST_KEY_STRIDE,
                keep_start..keep_end,
            );
            let start = u32::try_from(first).unwrap_or(u32::MAX);
            panels::rows_shown(mount, list, keys, start, cx);
        }
    }

    fn note_local_row(
        &mut self,
        list: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.lists.get_mut(list) {
            entry.note_drawn_row(row);
        }
        if !self.local_rows_flush {
            self.local_rows_flush = true;
            cx.defer_in(window, |this, _, _| this.flush_local_rows());
        }
    }

    /// Evict off-screen rows from local list caches and selection text after
    /// this frame's rows are drawn.
    fn flush_local_rows(&mut self) {
        self.local_rows_flush = false;
        let mut sel = self.selection.borrow_mut();
        for entry in self.lists.values_mut() {
            let Some((first, last)) = entry.drawn_rows.take() else { continue };
            entry.evict_offscreen(first, last, LOCAL_ROW_SLACK, &mut sel);
        }
    }

    /// A remote view's terminal (`process`), interactive: its computer's
    /// screen, and this pane's input going back to it.
    /// A remote view's interactive terminal, at the font size its spec
    /// asks (Terminal's setting), as a local one.
    fn remote_terminal(
        &mut self,
        spec: &t::TerminalSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(remote) = self.remote.as_ref() else { return div().into_any_element() };
        let (server, mount) = (remote.server.clone(), remote.mount);
        let pane = crate::computers::terminals::pane(&server, mount, &spec.process, cx);
        // The computer doesn't send its font size: this one's Terminal
        // setting, as its own terminals use.
        // Terminal busy (its store can't be read this frame): as it was.
        let setting = match spec.font_size {
            Some(size) => FontSetting::Set(size),
            None => terminal_font_size(cx),
        };
        let font_size = match setting {
            FontSetting::Set(size) if size >= 4. => size,
            FontSetting::Set(_) | FontSetting::Unset => crate::ui::terminal::DEFAULT_FONT_SIZE,
            FontSetting::Unknown => pane.read(cx).font_size,
        };
        pane.update(cx, |pane, cx| {
            if pane.font_size != font_size {
                pane.font_size = font_size;
                cx.notify();
            }
        });
        let focus = pane.read(cx).focus_handle(cx);
        // The terminal the user just opened takes the keyboard, as a new
        // local one does.
        if crate::ui::terminal::remote::take_focus_request(&server, &spec.process, window, cx) {
            window.focus(&focus, cx);
        }
        self.focusables.push(focus);
        div().size_full().child(pane).into_any_element()
    }

    /// A remote view's terminal (`process`) or file (`file`), read only:
    /// its lines as its computer last sent them, never this Mac's.
    fn remote_text(
        &mut self,
        process: Option<&str>,
        file: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(mount) = self.remote.as_ref().map(|r| r.mount) else {
            return div().into_any_element();
        };
        // Offline or gone, it shows what it has and asks for nothing.
        let ask = !self.remote_inert(cx);
        let metrics = file.map(|_| crate::ui::file_view::Metrics::new(None, window));
        let (text, nav) = match (process, file.zip(metrics)) {
            (Some(process), _) => (panels::terminal(mount, process, ask, cx), None),
            (None, Some((file, m))) => match panels::file(mount, file, ask, px(m.line_h), cx) {
                Some((text, nav)) => (Some(text), Some(nav)),
                None => (None, None),
            },
            _ => (None, None),
        };
        let Some(text) = text else { return div().into_any_element() };
        let more = file.and_then(|_| part_shown(text.start, text.lines.len(), text.total));
        // Paging stopped after a page failed: said after where it stops.
        let stopped = nav.as_ref().is_some_and(panels::FileNav::paging_stopped);
        let more = match (more, stopped) {
            (Some(more), true) => Some(format!("{more} Couldn't load more lines.")),
            (None, true) => Some("Couldn't load more lines.".to_owned()),
            (more, false) => more,
        };
        if let Some(error) = text.error {
            return unavailable(&error);
        }
        // A file as this Mac's viewer draws one (`ui::file_view`, measured
        // the same): on the code background, with a gutter of line numbers
        // as wide for every part, the lines in the colours of the language
        // its computer highlights it as, and its cursor's line marked edge
        // to edge. A terminal's screen, plain.
        let start = text.start;
        let end = start.saturating_add(text.lines.len() as u64);
        let gutter = metrics.map(|m| m.gutter_w(text.total.max(end)));
        let cursor = nav.as_ref().and_then(|n| n.cursor);
        // A file draws only the rows near its view (the part held can be
        // 1,500 lines), with space for the rest above and below; a
        // terminal's screen, all of it.
        let scroll = nav.as_ref().and_then(|n| n.scroll.as_ref());
        let near = match metrics.zip(scroll) {
            // As tall as it was last drawn, or as the window, whichever is
            // more: a pane that grows at once (a split closed) has its rows.
            Some((m, scroll)) => {
                let last = f32::from(scroll.bounds().size.height);
                let height = last.max(f32::from(window.viewport_size().height));
                rows_near(f32::from(-scroll.offset().y), m.line_h, height, text.lines.len())
            }
            None => 0..text.lines.len(),
        };
        let space = |rows: usize| {
            #[expect(clippy::cast_precision_loss, reason = "rows held: at most 1,500")]
            let h = metrics.map_or(0., |m| m.line_h * rows as f32);
            (rows > 0).then(|| div().flex_none().h(px(h)))
        };
        let (above, below) = (space(near.start), space(text.lines.len() - near.end));
        // Shared strings: drawing again copies no line.
        let lines: Vec<AnyElement> = (text.lines.iter().enumerate())
            .skip(near.start)
            .take(near.len())
            .map(|(ix, line)| {
                let number = start.saturating_add(ix as u64);
                let on_cursor = cursor == Some(number);
                let spans = text.colours.as_ref().and_then(|c| c.get(ix));
                let content = match spans.filter(|s| !s.is_empty()) {
                    Some(spans) => gpui::StyledText::new(line.clone())
                        .with_highlights(spans.iter().map(|(range, kind)| {
                            (range.clone(), gpui::HighlightStyle::color(kind.color()))
                        }))
                        .into_any_element(),
                    None => line.clone().into_any_element(),
                };
                let row = div().flex().flex_row().whitespace_nowrap();
                let Some((m, gutter_w)) = metrics.zip(gutter) else {
                    return row.child(content).into_any_element();
                };
                // At least as wide as the view, and as its line: the mark
                // covers what overflows.
                row.flex_none()
                    .min_w_full()
                    .h(px(m.line_h))
                    .when(on_cursor, |d| d.bg(theme::surface_hover()))
                    .child(
                        div()
                            .flex_none()
                            .w(px(gutter_w))
                            .pr(px(m.char_w * 1.5))
                            .flex()
                            .justify_end()
                            .text_color(if on_cursor {
                                theme::text_muted()
                            } else {
                                theme::text_faint()
                            })
                            .child(number.saturating_add(1).to_string()),
                    )
                    .child(div().flex_none().pl(px(m.char_w)).pr(px(m.char_w)).child(content))
                    .into_any_element()
            })
            .collect();
        let text = div()
            .id("remote-text")
            .size_full()
            .overflow_scroll()
            .font_family(fonts::mono())
            .map(|d| match metrics {
                // Rows from the top edge to the bottom one, each from the
                // left edge (the scroll handle's items are its rows).
                Some(m) => d
                    .flex()
                    .flex_col()
                    .items_start()
                    .bg(theme::code_bg())
                    .text_color(theme::text())
                    .text_size(px(m.font_size))
                    .line_height(px(m.line_h)),
                None => d.p_2().text_size(fonts::scaled_mono(fonts::DEFAULT_MONO_SIZE)),
            })
            .children(above)
            .children(lines)
            .children(below)
            .when_some(more, |d, more| {
                d.child(div().px_3().py_2().text_color(theme::text_muted()).child(more))
            });
        match nav.and_then(|nav| nav.scroll) {
            // A file scrolls within the box its node has, as this Mac's
            // viewer does: laid out over it, so its lines don't make that
            // box as tall as they are (and the line gone to can be
            // scrolled to).
            Some(scroll) => div()
                .relative()
                .size_full()
                .min_h_0()
                .child(scrollbar::scroll_box(
                    text.absolute().inset_0().track_scroll(&scroll),
                    Some(scroll),
                    true,
                    true,
                ))
                .into_any_element(),
            None => scrollbar::scroll_box(text, None, true, true).into_any_element(),
        }
    }

    // ---- Splits & drops ------------------------------------------------------------

    /// Children along an axis with draggable dividers. Dividers take no space:
    /// each child after the first draws a 1px edge, and the grab handles float
    /// above the children at the boundaries, so shares map exactly to pixels.
    #[expect(clippy::too_many_arguments, reason = "the layout pass threads its state through")]
    fn build_split(
        &mut self,
        el: Stateful<Div>,
        tree: &Rc<Tree>,
        node: &t::Node,
        spec: &t::SplitSpec,
        sel: &mut SelCtx,
        inherited: &Inherited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let count = node.children.len();
        let horizontal = matches!(spec.axis, t::Axis::Horizontal);
        let declared = self
            .remote
            .as_ref()
            .and_then(|r| {
                r.splits
                    .get(&spec.id)
                    .filter(|(sizes, version)| *version == r.version && sizes.len() == count)
            })
            .map(|(sizes, _)| sizes.clone())
            .unwrap_or_else(|| normalize_sizes(&spec.sizes, count));
        let sizes = self
            .split_drag
            .get(&spec.id)
            .filter(|s| s.len() == count)
            .cloned()
            .unwrap_or_else(|| declared.clone());

        let mut el = el.flex();
        el = if horizontal { el.flex_row() } else { el.flex_col() };

        let (view_id, split_id, min_size) = (self.view_id, spec.id.clone(), spec.min_size.max(0.));
        el =
            el.on_drag_move(cx.listener(move |this, event: &DragMoveEvent<DividerDrag>, _, cx| {
                let drag = event.drag(cx);
                if drag.view != view_id {
                    return;
                }
                let moved: Vec<usize> = drag
                    .dividers
                    .iter()
                    .filter(|(split, _)| *split == split_id)
                    .map(|&(_, ix)| ix)
                    .collect();
                if moved.is_empty() {
                    return;
                }
                if this.dragged_dividers != drag.dividers {
                    this.dragged_dividers.clone_from(&drag.dividers);
                    cx.notify();
                }
                let (origin, length, at) = if horizontal {
                    (event.bounds.origin.x, event.bounds.size.width, event.event.position.x)
                } else {
                    (event.bounds.origin.y, event.bounds.size.height, event.event.position.y)
                };
                let length = f32::from(length);
                if length <= 0. {
                    return;
                }
                let mut sizes = this
                    .split_drag
                    .get(&split_id)
                    .filter(|s| s.len() == declared.len())
                    .cloned()
                    .unwrap_or_else(|| declared.clone());
                let at = f32::from(at - origin) / length;
                let mut changed = false;
                for ix in moved {
                    changed |= dividers::drag(&mut sizes, ix, at, min_size / length);
                }
                if changed {
                    this.split_drag.insert(split_id.clone(), sizes);
                    cx.notify();
                }
            }));

        for (ix, &child) in node.children.iter().enumerate() {
            let mut cell = div().relative().flex().flex_col().overflow_hidden();
            {
                let style = cell.style();
                style.flex_grow = Some(sizes[ix].max(0.0001));
                style.flex_shrink = Some(1.);
                style.flex_basis = Some(relative(0.).into());
            }
            cell =
                if horizontal { cell.h_full().min_w(px(0.)) } else { cell.w_full().min_h(px(0.)) };
            if ix > 0 {
                cell = if horizontal { cell.border_l_1() } else { cell.border_t_1() }
                    .border_color(theme::divider());
            }
            // A cell's size is its share of the split, whatever it holds.
            let cell_box = Around { sized: true, flow: Flow::Column, stretch: true };
            let in_cell = Inherited { around: cell_box, ..inherited.clone() };
            el = el.child(cell.child(self.build(
                tree,
                child as usize,
                ix,
                sel,
                &in_cell,
                window,
                cx,
            )));
        }

        let dragging = self.split_drag.contains_key(&spec.id);
        let gapped = gapped();
        let mut edge = 0.;
        for (ix, size) in sizes.iter().enumerate().take(count.saturating_sub(1)) {
            edge += size;
            let drag = DividerDrag { view: self.view_id, dividers: vec![(spec.id.clone(), ix)] };
            let lit = self.divider_lit(&spec.id, ix);
            let named = format!("{}:{ix}", spec.id);
            let handle =
                div()
                    .id(ElementId::NamedInteger(SharedString::new_static("divider"), ix as u64))
                    .absolute()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // GPUI sends no click once the pointer has moved far
                    // enough to start the drag: a drag never clicks.
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.divider_clicked(&named, cx)
                    }))
                    .on_drag(drag, |_, _, _, cx| cx.new(|_| DragGhost(None)));
            let handle = if horizontal {
                handle
                    .top_0()
                    .bottom_0()
                    .left(relative(edge))
                    .ml(px(-DIVIDER_HANDLE / 2.))
                    .w(px(DIVIDER_HANDLE))
                    .cursor_col_resize()
            } else {
                handle
                    .left_0()
                    .right_0()
                    .top(relative(edge))
                    .mt(px(-DIVIDER_HANDLE / 2.))
                    .h(px(DIVIDER_HANDLE))
                    .cursor_row_resize()
            };
            let handle = if gapped {
                // No line to light: a short rounded grip in the middle of the
                // gap lights up instead (the whole divider still drags).
                let pill = div()
                    .absolute()
                    .rounded_full()
                    .when(lit, |s| s.bg(divider_highlight()))
                    .group_hover(DIVIDER_GROUP, |s| s.bg(divider_highlight()));
                let pill = if horizontal {
                    pill.top(relative(0.5))
                        .mt(px(-PILL_LENGTH / 2.))
                        .h(px(PILL_LENGTH))
                        .left(px((DIVIDER_HANDLE - PILL_THICKNESS) / 2.))
                        .w(px(PILL_THICKNESS))
                } else {
                    pill.left(relative(0.5))
                        .ml(px(-PILL_LENGTH / 2.))
                        .w(px(PILL_LENGTH))
                        .top(px((DIVIDER_HANDLE - PILL_THICKNESS) / 2.))
                        .h(px(PILL_THICKNESS))
                };
                handle.group(DIVIDER_GROUP).child(pill)
            } else {
                handle.when(lit, |s| s.bg(divider_highlight())).hover(|s| s.bg(divider_highlight()))
            };
            el = el.child(handle);
        }

        // Where it's laid out, for the handles where dividers meet (see
        // `junction_handles`). Moved: draw again, so they follow.
        let (bounds, view, split_id) =
            (self.split_bounds.clone(), cx.entity().downgrade(), spec.id.clone());
        el = el.child(
            canvas(
                move |b, _, cx| {
                    if bounds.borrow_mut().splits.insert(split_id, b) != Some(b) {
                        cx.defer(move |cx| {
                            let _ = view.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );
        self.drawn_splits.push((spec.id.clone(), horizontal, sizes));

        // Commit the dragged sizes when the mouse is released, wherever it is.
        if dragging {
            let view = cx.entity().downgrade();
            let split_id = spec.id.clone();
            el = el.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ =
                                    view.update(cx, |this, cx| this.commit_split(&split_id, cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            );
        }
        el
    }

    fn commit_split(&mut self, id: &str, cx: &mut Context<Self>) {
        self.dragged_dividers.clear();
        if let Some(sizes) = self.split_drag.remove(id) {
            self.fire(t::UiEvent::SplitResized((id.to_owned(), sizes)), cx);
            cx.notify();
        }
    }

    /// A handle wherever dividers of this view's splits meet (the corner of
    /// three panes, the middle of four): dragging it moves all of them, each
    /// its own way. Placed from the last layout's bounds and this render's
    /// sizes; a split that moved draws the view again.
    fn junction_handles(&self, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        if self.drawn_splits.len() < 2 {
            return Vec::new();
        }
        let gapped = gapped();
        let bounds = self.split_bounds.borrow();
        let lines: Vec<dividers::Divider> = self
            .drawn_splits
            .iter()
            .filter_map(|(id, horizontal, sizes)| {
                let b = bounds.splits.get(id)?;
                let rect = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                Some(dividers::of_split(id, *horizontal, sizes, rect))
            })
            .flatten()
            .collect();
        let origin = bounds.root.map(f32::from);
        dividers::junctions(&lines, JUNCTION_SLACK)
            .into_iter()
            .map(|j| {
                let key: Vec<String> =
                    j.dividers.iter().map(|(split, ix)| format!("{split}:{ix}")).collect();
                let lit = j.dividers.iter().all(|(split, ix)| self.divider_lit(split, *ix));
                let dividers = j.dividers.clone();
                let named = key.join(";");
                let drag = DividerDrag { view: self.view_id, dividers: j.dividers };
                div()
                    .id(SharedString::from(format!("split-junction-{}", key.join("|"))))
                    .absolute()
                    .left(px(j.x - origin.x - JUNCTION / 2.))
                    .top(px(j.y - origin.y - JUNCTION / 2.))
                    .size(px(JUNCTION))
                    .cursor(CursorStyle::Crosshair)
                    // Without islands the lit lines already cross here.
                    .when(lit && gapped, |s| s.children(junction_bars(j.arms)))
                    // Light every divider it moves, not just the handle.
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_dividers.clone_from(&dividers);
                        } else if this.hovered_dividers == dividers {
                            this.hovered_dividers.clear();
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.divider_clicked(&named, cx)
                    }))
                    .on_drag(drag, |_, _, _, cx| cx.new(|_| DragGhost(None)))
            })
            .collect()
    }

    /// A divider was clicked, not dragged: `dividers` names it as
    /// `<split>:<n>`, or each of those meeting there, joined by `;`. Sends
    /// the plugin's `divider-clicks` action, if it asked for one.
    fn divider_clicked(&mut self, dividers: &str, cx: &mut Context<Self>) {
        let action = cx
            .try_global::<registry::PluginRegistry>()
            .and_then(|r| r.divider_click(&self.plugin))
            .map(|action| format!("{action}:{dividers}"));
        if let Some(action) = action {
            self.fire(t::UiEvent::Action(action), cx);
        }
    }

    /// Whether the plugin is showing a drag as it goes (`watch-drags`, or a
    /// reference over a target it draws, `watch-reference-drops`): its
    /// nodes glide meanwhile.
    fn drag_shown(&self, cx: &App) -> bool {
        following(&self.plugin, cx).is_some()
            || cx
                .try_global::<HoveredReferences>()
                .and_then(|h| h.0.as_ref())
                .is_some_and(|h| h.plugin == self.plugin)
    }

    /// Whether a split's divider is drawn lit (see `hovered_dividers`).
    fn divider_lit(&self, split: &str, ix: usize) -> bool {
        let is = |(s, i): &(String, usize)| s == split && *i == ix;
        self.hovered_dividers.iter().any(is) || self.dragged_dividers.iter().any(is)
    }

    /// Style the winning drop target, or add its list insertion line.
    fn drop_highlight(&self, el: Stateful<Div>, node: &t::Node, cx: &App) -> Stateful<Div> {
        let Some(DropOwner { view_id, action, edge, list, reference, .. }) =
            cx.try_global::<DropState>().and_then(|state| state.owner.as_ref())
        else {
            return el;
        };
        if dragged_node(cx).is_none()
            || *view_id != self.view_id
            || !node.on.iter().any(|h| {
                matches!(h.event, t::EventKind::Drop | t::EventKind::DropReference)
                    && h.action == *action
            })
        {
            return el;
        }
        if list.is_some() {
            // Over the dragged item itself: it would stay where it is.
            let drag_owner = self.drag_owner();
            let mount = self.remote.as_ref().map(|r| r.mount);
            let dragged = node.on.iter().any(|h| {
                matches!(h.event, t::EventKind::Drag | t::EventKind::DragReference)
                    && is_dragged(&drag_owner, &h.action, mount, cx)
            });
            if dragged {
                return el;
            }
            // A line along the item's edge, where it would go. Inside the
            // item: the first one's top (or left) is often a scroll box's edge,
            // which would clip a line outside it.
            let line = div().absolute().rounded_full().bg(theme::accent());
            let thick = px(2.);
            return el.child(match edge {
                t::DropEdge::Top => line.left_0().right_0().top_0().h(thick),
                t::DropEdge::Bottom | t::DropEdge::Center => {
                    line.left_0().right_0().bottom_0().h(thick)
                }
                t::DropEdge::Left => line.top_0().bottom_0().left_0().w(thick),
                t::DropEdge::Right => line.top_0().bottom_0().right_0().w(thick),
            });
        }
        // A drag the plugin follows, over a target where it shows where the
        // drag lands itself (`watch-drags`), or a reference over a target
        // where it shows what it becomes (`watch-reference-drops`).
        let drag_owner = self.drag_owner();
        if following(&drag_owner, cx).is_some_and(|d| d.watch.draws(action)) {
            return el;
        }
        let registry = cx.try_global::<registry::PluginRegistry>();
        if reference.is_some()
            && registry.is_some_and(|r| r.reference_watch(&drag_owner, action).is_some())
        {
            return el;
        }
        el.drag_over::<NodeDrag>(|s, _, _, _| s.bg(theme::accent_soft()))
    }

    // ---- Lists -------------------------------------------------------------------

    /// Bring a list's rows in line with the latest keys, re-measuring only rows
    /// whose keys changed. Also says where rows were spliced in or out, if they
    /// were (those have no heights until they're drawn).
    fn sync_list(&mut self, spec: &t::ListSpec) -> (ListState, Option<usize>) {
        let entry = match self.lists.get_mut(&spec.id) {
            Some(entry) => entry,
            None => {
                let state = ListState::new(0, ListAlignment::Top, px(800.));
                if spec.follow_tail {
                    state.set_follow_mode(FollowMode::Tail);
                }
                let base = self.next_list_base * LIST_KEY_STRIDE;
                self.next_list_base += 1;
                let restore =
                    scrolls::take_list(&self.plugin, &self.surface, &self.reference, &spec.id);
                let seen = spec.report_seen.then(|| {
                    let seen = Seen::default();
                    let (wheeled, probe) = (seen.wheeled.clone(), seen.probe.clone());
                    // Measured again even if the list can't move (all its
                    // rows fit): the user scrolling still counts.
                    state.set_scroll_handler(move |_, _, _| {
                        wheeled.set(true);
                        probe.set(None);
                    });
                    seen
                });
                let entry = ListEntry {
                    state,
                    keys: Vec::new(),
                    cache: HashMap::new(),
                    base,
                    drawn: false,
                    drawn_rows: None,
                    restore,
                    fonts_at: fonts::generation(),
                    seen,
                    bottom: Rc::default(),
                    fill: None,
                };
                self.lists.entry(spec.id.clone()).or_insert(entry)
            }
        };
        entry.drawn = true;
        if entry.fonts_at != fonts::generation() {
            entry.fonts_at = fonts::generation();
            entry.state.remeasure();
        }
        let spliced_from =
            entry.sync_keys(&spec.items, spec.follow_tail, &mut self.selection.borrow_mut());
        if let Some(pending) = &entry.restore {
            let (row, offset) = &pending.at;
            if let Some(item_ix) = entry.keys.iter().position(|key| key == row) {
                entry.state.scroll_to(ListOffset { item_ix, offset_in_item: *offset });
                entry.restore = None;
            } else if pending.expired() {
                entry.restore = None;
            }
        }
        (entry.state.clone(), spliced_from)
    }

    /// For a `report-seen` list: an element that, once the list is laid
    /// out, measures what it shows ([`SeenProbe`]), and when that changed,
    /// has [`PluginView::seen_changed`] tell the plugin. Nothing while the
    /// list stays put and its keys stay the same.
    fn seen_probe(
        &self,
        list: &str,
        state: &ListState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let last = self.lists.get(list)?.seen.as_ref()?.probe.clone();
        let (state, list, view) = (state.clone(), list.to_owned(), cx.entity().downgrade());
        let measure = move |_: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
            let Some(row) = lowest_seen(&state) else { return };
            let active = window.is_window_active() || crate::dev::assume_focused();
            let probe = SeenProbe { row, top: state.logical_scroll_top(), active };
            if last.replace(Some(probe)) == Some(probe) {
                return;
            }
            let following = state.is_following_tail();
            cx.defer(move |cx| {
                view.update(cx, |this, cx| this.seen_changed(&list, probe, following, cx)).ok();
            });
        };
        Some(canvas(measure, |_, (), _, _| {}).absolute().size_0().into_any_element())
    }

    /// A `report-seen` list shows something else now: tell its plugin the
    /// lowest row in view, if that changed (`list-seen`). The user scrolled
    /// if the wheel turned over it, or it moved while not following its
    /// tail and not asked to by `scroll-to-child`.
    fn seen_changed(&mut self, list: &str, probe: SeenProbe, following: bool, cx: &mut App) {
        let Some(entry) = self.lists.get_mut(list) else { return };
        let Some(seen) = entry.seen.as_mut() else { return };
        let Some((key, scrolled)) = seen.measured(&entry.keys, probe, following) else { return };
        let event = t::HostEvent::ListSeen(t::ListSeenEvent {
            view: self.view_id,
            list: list.to_owned(),
            key,
            scrolled,
        });
        if let Err(err) = registry::deliver(&self.plugin, &event, cx) {
            log!("[plugin {}] list-seen: {err}", self.plugin);
        }
    }

    fn render_row(
        &mut self,
        list_id: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.lists.get(list_id) else {
            return div().into_any_element();
        };
        let Some(key) = entry.keys.get(row) else {
            return div().into_any_element();
        };
        let base = entry.base;
        let (key, cached) = (key.clone(), entry.cache.get(key).cloned());
        let cached = cached.filter(|_| self.remote_row_fresh(list_id, &key, cx));
        // Every row a remote list draws tells its computer what's on
        // screen, the cached ones too. Local lists track drawn rows to evict
        // off-screen cache entries and selection text.
        if self.remote.is_some() {
            let missing = cached.is_none();
            self.note_remote_row(list_id, row, missing, window, cx);
        } else {
            self.note_local_row(list_id, row, window, cx);
        }
        let tree = match cached {
            Some(tree) => tree,
            None if self.remote.is_some() => match self.remote_row(list_id, key, cx) {
                Some(tree) => tree,
                None => return div().h(px(24.)).into_any_element(),
            },
            None => {
                let info = self.info();
                let list = list_id.to_owned();
                let check = interests::render_check(&self.plugin, self.view_id, cx);
                let _called_for = storm::CalledFor::new("render-item");
                let result = registry::call(&self.plugin, cx, |p, s| {
                    with_read_check(s, check, info.id, |s| {
                        p.call_render_item(s, &info, &list, &key)
                    })
                });
                match result {
                    Ok(nodes) => {
                        let tree = match Tree::for_reference(nodes, &self.reference) {
                            Ok(Some(tree)) => Rc::new(tree),
                            Ok(None) => return div().into_any_element(),
                            Err(why) => {
                                let err =
                                    format!("render-item returned nodes that aren't a tree: {why}");
                                return error_box(&err, None, cx);
                            }
                        };
                        if let Some(entry) = self.lists.get_mut(list_id) {
                            entry.cache.insert(key, tree.clone());
                        }
                        tree
                    }
                    Err(err) => return error_box(&err, None, cx),
                }
            }
        };
        let mut sel = SelCtx::new(self.selection.clone(), base + row + 1);
        let list = self.lists.get(list_id).map(|entry| Scroller::List(entry.state.clone()));
        let outer = std::mem::replace(&mut self.scroller, list);
        // The row's root is the list's `row`-th child. GPUI's list doesn't
        // scope its rows' ids, so with 0 for every row their elements would
        // all have the same ids, and share one state: hovering one row would
        // light them all, and only the last row's pointer would count.
        let element =
            self.build(&tree, tree.root(), row, &mut sel, &Inherited::default(), window, cx);
        self.scroller = outer;
        let Some(entry) = self.lists.get(list_id) else { return element };
        let element = match &entry.fill {
            Some(fill) => {
                let view = cx.entity().downgrade();
                fill.row(row, element, move |cx| {
                    view.update(cx, |_, cx| cx.notify()).ok();
                })
            }
            None => element,
        };
        if entry.bottom.get() == Some(row) {
            return at_bottom(element, entry.bottom.clone());
        }
        element
    }

    // ---- Selection & keys ------------------------------------------------------------

    fn selection_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = self.selection.borrow_mut();
        let Some(at) = state.hit(event.position) else {
            let had = state.clear_selection();
            drop(state);
            if had {
                cx.notify();
            }
            return;
        };
        let selection = match event.click_count {
            2 => state.word_at(at),
            n if n >= 3 => state.block_at(at),
            _ if event.modifiers.shift
                && let Some(mut s) = state.selection =>
            {
                s.head = at;
                s
            }
            _ => Selection { anchor: at, head: at },
        };
        state.set_selection(Some(selection));
        state.dragging = true;
        drop(state);
        // Take focus so ⌘C reaches us (typing hands focus back to the input).
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn selection_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = self.selection.borrow_mut();
        if !state.dragging || event.pressed_button != Some(MouseButton::Left) {
            state.dragging = false;
            return;
        }
        if let Some(at) = state.nearest(event.position)
            && let Some(selection) = state.selection.as_mut()
            && selection.head != at
        {
            selection.head = at;
            drop(state);
            cx.notify();
        }
    }

    fn selection_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selection.borrow_mut().dragging = false;
    }

    /// The keys of a command its plugin scoped to its views
    /// (`scope-commands`), pressed with the keyboard in this view or inside
    /// it: the command hears this view. The host's focused view can be
    /// another: a click on a button there doesn't move the keyboard (#704).
    fn run_scoped_command(
        &mut self,
        action: &super::RunPluginCommand,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ours = registry::split_qualified(&action.id).filter(|(plugin, name)| {
            *plugin == self.plugin && registry::is_scoped(plugin, name, cx)
        });
        let Some((plugin, name)) = ours else {
            cx.propagate();
            return;
        };
        let (plugin, event, info) =
            (plugin.to_owned(), t::UiEvent::Command(name.to_owned()), self.info());
        // Not while this view is being updated: the plugin's effects can reach it.
        cx.defer(move |cx| registry::dispatch(&plugin, Some(&info), event, cx));
    }

    fn copy_selection(&mut self, _: &text_input::Copy, _: &mut Window, cx: &mut Context<Self>) {
        // A page with the keyboard copies its own selection.
        #[cfg(target_os = "macos")]
        if crate::ui::webview::page_has_keyboard() {
            cx.propagate();
            return;
        }
        if let Some(text) = self.selection.borrow().selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// While the view has the keyboard itself (after a click outside an
    /// input, or `focus-view-itself`), arrow and page keys scroll it, and
    /// typing goes to the input the user last typed in, if it's still drawn.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        if self.scroll_by_key(&super::keys::written(keystroke)) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if keystroke.modifiers.platform
            || keystroke.modifiers.control
            || keystroke.modifiers.function
        {
            return;
        }
        let Some(text) = keystroke.key_char.clone() else {
            return;
        };
        if !inputs::last_is_drawn(cx) {
            return;
        }
        if let Some(input) = inputs::focus_last(cx) {
            input.update(cx, |input, cx| input.insert(&text, window, cx));
            cx.stop_propagation();
        }
    }

    /// Scroll the view's tallest scrolling box that can scroll for `key`
    /// (arrows, page up/down, home/end or ⌘↑/⌘↓). Whether it did.
    fn scroll_by_key(&self, key: &str) -> bool {
        const LINE: f32 = 40.;
        let Some(handle) = self
            .scrolls
            .values()
            .filter(|s| s.drawn)
            .map(|s| &s.handle)
            .filter(|h| h.max_offset().y > px(0.))
            .max_by(|a, b| {
                f32::from(a.bounds().size.height).total_cmp(&f32::from(b.bounds().size.height))
            })
        else {
            return false;
        };
        let offset = handle.offset();
        // Offsets run from 0 (top) down to -max (bottom).
        let (y, max) = (f32::from(offset.y), f32::from(handle.max_offset().y));
        let page = (f32::from(handle.bounds().size.height) - LINE).max(LINE);
        let y = match key {
            "up" => y + LINE,
            "down" => y - LINE,
            "pageup" => y + page,
            "pagedown" => y - page,
            "home" | "cmd-up" => 0.,
            "end" | "cmd-down" => -max,
            _ => return false,
        };
        handle.set_offset(point(offset.x, px(y.clamp(-max, 0.))));
        true
    }
}

impl Focusable for PluginView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for PluginView {
    /// A view going away takes its glass with it.
    fn drop(&mut self) {
        let shown = std::mem::take(&mut self.backdrops);
        self.sweep_backdrops(shown);
    }
}

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        self.rendered_in = screen::frame(cx);
        if trace_views() {
            eprintln!("[view] {}/{} drawn frame={}", self.plugin, self.surface, self.rendered_in);
        }
        // List rows, built while laying out, add theirs after this.
        self.focusables.clear();
        self.host_panes.clear();
        // Forget the scenes no node showed since the last render (rows
        // included): their changes needn't redraw this view.
        self.vectors.retain(|_, painted| painted.take_drawn());
        self.popups.clear();
        self.focused_slider = self
            .sliders
            .iter()
            .find(|(_, s)| s.focus.is_focused(window))
            .map(|(prefix, _)| prefix.clone());
        self.prune_slots(cx);
        self.mounted_slots.clear();
        self.fences_seen.clear();
        // Forget the blocks nothing drew since the last render (rows included).
        self.fence_memo.retain(|_, memo| std::mem::take(&mut memo.used));
        screen::mark_dirty(cx);
        for scroll in self.scrolls.values_mut() {
            scroll.drawn = false;
        }
        for list in self.lists.values_mut() {
            list.drawn = false;
        }
        self.drawn_splits.clear();
        self.glide_prefixes = cx
            .try_global::<registry::PluginRegistry>()
            .map(|r| r.glide_nodes(&self.plugin).to_vec())
            .unwrap_or_default();
        self.gliding = !self.glide_prefixes.is_empty()
            && glide::may_glide(&self.plugin, self.drag_shown(cx), cx);
        glide::prune(&self.glides, self.gliding);
        // This render's halo targets note themselves again as it's prepainted.
        self.halos.borrow_mut().clear();
        self.selection.borrow_mut().begin_frame();
        let backdrops_before = std::mem::take(&mut self.backdrops);
        let gone = self.remote.as_ref().and_then(|r| r.gone.clone());
        // A remote view inline in a row (a header's summary) or in a small
        // box draws nothing in its place, and no banner: there's no room.
        let roomy = self.sized && !self.fit_height && self.size.1 >= ROOMY_H;
        let content = match (&self.error, self.tree.clone()) {
            _ if self.remote.is_some() && !roomy && self.tree.is_none() => div().into_any_element(),
            _ if gone.is_some() && self.tree.is_none() => {
                let server = self.remote.as_ref().map(|r| r.server.clone()).unwrap_or_default();
                let name = panels::server_name(&server, cx);
                remote_empty(
                    &format!("Not available on {name}"),
                    gone.as_deref().unwrap_or_default(),
                )
            }
            (Some(err), _) if self.remote.is_some() => {
                remote_empty("The other computer couldn't show this", err)
            }
            (Some(err), _) => error_box(err, Some(self.plugin.clone()), cx),
            (None, Some(tree)) => {
                let mut sel = SelCtx::new(self.selection.clone(), 0);
                // The view's own box fills what it's drawn in, a column.
                let around = Around {
                    sized: self.sized && !self.fit_height,
                    flow: Flow::Column,
                    stretch: true,
                };
                let inherited = Inherited { around, ..Inherited::default() };
                self.build(&tree, tree.root(), 0, &mut sel, &inherited, window, cx)
            }
            (None, None) => match &self.remote {
                Some(r) => match panels::unavailable_state(&r.server, cx) {
                    Some((heading, body)) => remote_empty(&heading, &body),
                    None => div().into_any_element(),
                },
                None => div().into_any_element(),
            },
        };
        // Offline (or gone): the last tree, greyed, taking no input, with a
        // banner that says why.
        let content = if self.remote_inert(cx) && self.tree.is_some() {
            let why = self.remote.as_ref().and_then(|r| {
                let state = panels::unavailable_state(&r.server, cx).map(|(heading, _)| heading);
                r.gone.clone().or(state)
            });
            div()
                .relative()
                .size_full()
                .child(div().size_full().opacity(0.5).child(content))
                .child(div().id("remote-inert").absolute().inset_0().occlude())
                .when_some(why.filter(|_| roomy), |d, why| {
                    d.child(
                        div()
                            .absolute()
                            .top_2()
                            .left_0()
                            .right_0()
                            .px_2()
                            .flex()
                            .justify_center()
                            .child(offline_banner(&why)),
                    )
                })
                .into_any_element()
        } else {
            content
        };
        self.sweep_backdrops(backdrops_before);
        // Forget lists no longer drawn, rows, selection text, and scroll position with them.
        forget_undrawn_lists(&mut self.lists, &mut self.selection.borrow_mut());
        self.list_marks.retain(|id, _| self.lists.contains_key(id));
        // Forget splits no longer drawn (pane ids only grow).
        self.split_bounds
            .borrow_mut()
            .splits
            .retain(|id, _| self.drawn_splits.iter().any(|(drawn, ..)| drawn == id));
        let junctions = self.junction_handles(cx);
        let view_id = self.view_id;
        // Measures the root after layout; a new size renders again (next frame).
        // With splits, so does a new place (their junction handles are
        // placed from it).
        let view = cx.entity().downgrade();
        let split_bounds = (!self.drawn_splits.is_empty()).then(|| self.split_bounds.clone());
        let measure = canvas(
            move |bounds, _, cx| {
                let size =
                    (f32::from(bounds.size.width).round(), f32::from(bounds.size.height).round());
                let moved = split_bounds.is_some_and(|b| {
                    std::mem::replace(&mut b.borrow_mut().root, bounds.origin) != bounds.origin
                });
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_size(size, cx);
                        if moved {
                            cx.notify();
                        }
                    });
                });
            },
            |_, _, _, _| (),
        )
        .absolute()
        .size_full();
        // "PluginView", and which plugin: commands it scoped to its views
        // are bound in that (see `registry::rebind_keys`).
        let mut context = gpui::KeyContext::default();
        context.add("PluginView");
        context.set("plugin", super::keys::plugin_context(&self.plugin));
        div()
            .key_context(context)
            // A passive view (the modifier hint) never takes the keyboard: a
            // press on it goes on to what's under it. Tracking its focus
            // handle would focus it on any click (GPUI does that for every
            // tracked handle), and selecting text in it would too.
            .when(!self.passive, |d| {
                d.track_focus(&self.focus_handle)
                    // Capture phase: outer views first, so the innermost one ends up
                    // focused, even when an element inside stops the press from bubbling.
                    .capture_any_mouse_down(move |_, _, cx| screen::press(view_id, cx))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::selection_mouse_down))
            })
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::run_scoped_command))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::selection_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::selection_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::selection_mouse_up))
            .relative()
            .w_full()
            .when(!self.fit_height, |d| d.h_full())
            .flex()
            .flex_col()
            .child(measure)
            .child(content)
            .children(junctions)
    }
}

// ---- Redrawing only what changed ------------------------------------------------------

/// Whether a node with these styles, in the box `around`, gets its width and
/// height from the layout rather than from what it holds. GPUI lays a cached
/// view out from its box alone, so only a slot in such a box can be cached;
/// in a box sized by its content (the composer under a transcript, a pane's
/// header) it would collapse. Sized:
/// - a set width and height in px;
/// - in a sized box: filling it (`size-full`, or other fractions or px);
/// - in a sized flex box that stretches it across: growing along it (`flex-1`)
///   with its content not holding it open on that axis (`min-h-0` in a
///   column, `min-w-0` in a row), as layouts put panes.
fn sized_in(around: Around, styles: &[t::Style]) -> bool {
    use t::{Align as A, Length as L, Style as S};
    let last_w = styles.iter().rev().find_map(|s| match s {
        S::W(l) => Some(l),
        _ => None,
    });
    let last_h = styles.iter().rev().find_map(|s| match s {
        S::H(l) => Some(l),
        _ => None,
    });
    let px = |l: Option<&L>| matches!(l, Some(L::Px(_)));
    let set = |l: Option<&L>| matches!(l, Some(L::Px(_) | L::Fraction(_)));
    if px(last_w) && px(last_h) {
        return true;
    }
    if !around.sized {
        return false;
    }
    if set(last_w) && set(last_h) {
        return true;
    }
    let zero = |l: &L| matches!(l, L::Px(v) if *v == 0.);
    let grows = styles.iter().any(|s| matches!(s, S::Grow(n) if *n > 0.));
    let unheld = |row: bool| {
        styles.iter().any(|s| match s {
            S::MinW(l) if row => zero(l),
            S::MinH(l) if !row => zero(l),
            _ => false,
        })
    };
    let stretched =
        around.stretch && styles.iter().all(|s| !matches!(s, S::SelfAlign(a) if *a != A::Stretch));
    let along = match around.flow {
        Flow::Row => unheld(true),
        Flow::Column => unheld(false),
        Flow::Block => false,
    };
    grows && along && stretched
}

/// What [`render_view`] did.
pub(crate) enum Rendered {
    /// Nothing the view cares about changed since its last render.
    Skipped,
    /// It rendered: its nodes (or why it failed), whether this is a new
    /// build of the plugin since the last render, and the marks it put on
    /// its lists' scrollbars (`set-list-marks`: list id, marks).
    Nodes {
        nodes: Result<Vec<t::Node>, String>,
        rebuilt: bool,
        marks: Vec<(String, Vec<t::ListMark>)>,
        /// `set-list-fill`: list id → the first row that fills it.
        fills: HashMap<String, usize>,
    },
}

/// Call view `view`'s `render` (`info` makes its `view-info`), unless
/// nothing it cares about changed since it last did (`rendered`: the epoch,
/// plugin generation and size of that render, updated here). The
/// window-free part of a render, shared by the views in the Mac's window and
/// those a phone mounted (`remote::views`).
pub(crate) fn render_view(
    plugin: &str,
    view: u64,
    size: (f32, f32),
    info: impl FnOnce() -> t::ViewInfo,
    rendered: &mut Option<(u64, u64, (f32, f32))>,
    cx: &mut App,
) -> Rendered {
    let epoch = cx.try_global::<RenderEpoch>().map_or(0, |e| e.0);
    let generation = registry::generation(plugin, cx);
    // Nothing it cares about changed since (see `interests`).
    if let Some((at, g, s)) = *rendered
        && g == generation
        && s == size
        && !interests::changed_since(plugin, view, at, cx)
    {
        return Rendered::Skipped;
    }
    let info = info();
    if trace_views() {
        eprintln!(
            "[view] {plugin}/{} render view={} epoch={epoch} gen={generation}",
            info.surface, info.id
        );
    }
    let rebuilt = rendered.is_some_and(|(_, g, _)| g != generation);
    *rendered = Some((epoch, generation, size));
    let check = interests::render_check(plugin, info.id, cx);
    let _called_for = storm::CalledFor::new("render");
    let rendered = registry::call(plugin, cx, |p, s| {
        // Only this render's: a row's render may have called it too.
        s.data_mut().list_marks.clear();
        s.data_mut().list_fills.clear();
        let nodes = with_read_check(s, check, info.id, |s| p.call_render(s, &info));
        let marks = std::mem::take(&mut s.data_mut().list_marks);
        let fills = std::mem::take(&mut s.data_mut().list_fills);
        nodes.map(|nodes| (nodes, marks, fills))
    });
    let (nodes, marks, fills) = match rendered {
        Ok((nodes, marks, fills)) => (Ok(nodes), marks, fills),
        Err(err) => (Err(err), Vec::new(), HashMap::new()),
    };
    Rendered::Nodes { nodes, rebuilt, marks, fills }
}

/// View `info`'s row `key` of its list `list` (`render-item`), as the
/// window's lists render them: checked against what the view goes by. For
/// the views a phone mounted (`remote::views`); the window's lists keep
/// their own cache.
pub(crate) fn render_item(
    plugin: &str,
    info: &t::ViewInfo,
    list: &str,
    key: &str,
    cx: &mut App,
) -> Result<Vec<t::Node>, String> {
    let check = interests::render_check(plugin, info.id, cx);
    let _called_for = storm::CalledFor::new("render-item");
    registry::call(plugin, cx, |p, s| {
        with_read_check(s, check, info.id, |s| p.call_render_item(s, info, list, key))
    })
}

/// `HAL_TRACE_VIEWS=1`: log each plugin render ("render") and each time GPUI
/// draws a view rather than reusing it ("drawn").
fn trace_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_TRACE_VIEWS").is_some())
}

/// Run `view`'s render with what it goes by at hand (its own declaration, or
/// its plugin's), so its reads can be checked against it (debug builds; see
/// `HostState::reads`).
fn with_read_check<R>(
    store: &mut wasmtime::Store<HostState>,
    check: Option<(std::sync::Arc<interests::Declared>, bool)>,
    view: u64,
    render: impl FnOnce(&mut wasmtime::Store<HostState>) -> R,
) -> R {
    let data = store.data_mut();
    // What it declared last, which the registry may not have yet. A view's
    // own only once the registry goes by it (or on its first render, before
    // the registry has anything), so the check follows what decides renders.
    let own = data.last_declared_views.get(&view).cloned();
    let (declared, own) = match (own, check) {
        (Some(own), None | Some((_, true))) | (None, Some((own, true))) => (Some(own), true),
        (_, Some((plugin, false))) => (Some(data.last_declared.clone().unwrap_or(plugin)), false),
        (None, None) => (None, false),
    };
    data.render_check = declared;
    data.render_view = Some(view);
    data.render_own = own;
    let result = render(store);
    let data = store.data_mut();
    data.render_check = None;
    data.render_view = None;
    data.render_own = false;
    result
}

/// `HAL_NO_VIEW_CACHE=1`: draw every view on every frame, as builds before
/// view caching did, to tell whether a view drawing stale is caching's fault.
fn no_view_cache() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("HAL_NO_VIEW_CACHE").is_some_and(|v| v == "1"))
}

/// A view that fills the box it's put in, reused from the frame before
/// (GPUI doesn't render, lay out or paint it again) unless it was notified
/// since: see [`redraw_changed`]. Anything a view draws from outside its
/// nodes must notify it when it changes, or call `cx.refresh_windows()`,
/// which redraws everything.
pub fn fill(view: &Entity<PluginView>) -> AnyElement {
    if no_view_cache() {
        return view.clone().into_any_element();
    }
    view.clone().cached(gpui::StyleRefinement::default().size_full()).into_any_element()
}

/// Plugins may draw something else now (the render epoch moved): render the
/// views drawn in the last frame again, and redraw those whose nodes
/// changed. Run just before a frame, so a burst of changes costs one render
/// per view, and a frame where nothing changed isn't drawn at all.
pub fn redraw_changed(cx: &mut App) {
    for view in screen::drawn_views(cx) {
        view.update(cx, |view, cx| {
            if view.refresh(cx) || no_view_cache() {
                cx.notify();
            }
        });
    }
}

// ---- Styles -------------------------------------------------------------------------

pub fn resolve_color(color: &t::Color) -> Hsla {
    match color {
        t::Color::Token(name) => theme::token(name).unwrap_or_else(theme::text),
        t::Color::Rgba(value) => gpui::rgba(*value).into(),
        t::Color::Faded((name, opacity)) => {
            theme::token(name).unwrap_or_else(theme::text).opacity(opacity.clamp(0., 1.))
        }
    }
}

fn length(l: t::Length) -> gpui::Length {
    match l {
        t::Length::Px(v) => px(v).into(),
        t::Length::Fraction(f) => relative(f).into(),
        t::Length::Auto => gpui::Length::Auto,
    }
}

pub(super) fn font_weight(w: t::Weight) -> FontWeight {
    match w {
        t::Weight::Light => FontWeight::LIGHT,
        t::Weight::Normal => FontWeight::NORMAL,
        t::Weight::Medium => FontWeight::MEDIUM,
        t::Weight::Semibold => FontWeight::SEMIBOLD,
        t::Weight::Bold => FontWeight::BOLD,
    }
}

fn apply_styles<E: Styled>(mut e: E, styles: &[t::Style]) -> E {
    use t::Style as S;
    // Code text (sized and set in mono on one node: diffs, hashes) follows
    // the code text size.
    let mono = styles.iter().any(|s| matches!(s, S::Mono));
    for style in styles {
        e = match style {
            S::FlexRow => e.flex().flex_row(),
            S::FlexCol => e.flex().flex_col(),
            S::FlexWrap => e.flex_wrap(),
            S::Grow(n) => {
                let st = e.style();
                st.flex_grow = Some(*n);
                st.flex_shrink = Some(1.);
                st.flex_basis = Some(relative(0.).into());
                e
            }
            S::Shrink(n) => {
                e.style().flex_shrink = Some(*n);
                e
            }
            S::Gap(v) => e.gap(px(*v)),
            S::Items(a) => match a {
                t::Align::Start => e.items_start(),
                t::Align::Center => e.items_center(),
                t::Align::End => e.items_end(),
                t::Align::Stretch => e.items_stretch(),
                t::Align::Baseline => e.items_baseline(),
            },
            S::Justify(j) => match j {
                t::Justify::Start => e.justify_start(),
                t::Justify::Center => e.justify_center(),
                t::Justify::End => e.justify_end(),
                t::Justify::Between => e.justify_between(),
                t::Justify::Around => e.justify_around(),
            },
            S::SelfAlign(a) => match a {
                t::Align::Start => e.self_start(),
                t::Align::Center => e.self_center(),
                t::Align::End => e.self_end(),
                t::Align::Stretch => e.self_stretch(),
                t::Align::Baseline => e.self_baseline(),
            },
            S::W(l) => e.w(length(*l)),
            S::H(l) => e.h(length(*l)),
            S::MinW(l) => e.min_w(length(*l)),
            S::MinH(l) => e.min_h(length(*l)),
            S::MaxW(l) => e.max_w(length(*l)),
            S::MaxH(l) => e.max_h(length(*l)),
            S::P(v) => e.p(px(*v)),
            S::Px(v) => e.px(px(*v)),
            S::Py(v) => e.py(px(*v)),
            S::Pt(v) => e.pt(px(*v)),
            S::Pr(v) => e.pr(px(*v)),
            S::Pb(v) => e.pb(px(*v)),
            S::Pl(v) => e.pl(px(*v)),
            S::M(v) => e.m(px(*v)),
            S::Mx(v) => e.mx(px(*v)),
            S::My(v) => e.my(px(*v)),
            S::Mt(v) => e.mt(px(*v)),
            S::Mr(v) => e.mr(px(*v)),
            S::Mb(v) => e.mb(px(*v)),
            S::Ml(v) => e.ml(px(*v)),
            S::Absolute => e.absolute(),
            S::Relative => e.relative(),
            S::Top(v) => e.top(px(*v)),
            S::Right(v) => e.right(px(*v)),
            S::Bottom(v) => e.bottom(px(*v)),
            S::Left(v) => e.left(px(*v)),
            S::Inset(v) => e.inset(px(*v)),
            S::OverflowHidden => e.overflow_hidden(),
            S::AspectRatio(r) if r.is_finite() && *r > 0. => e.aspect_ratio(*r),
            // Pan-zoom is the vector scene's (`NodeKind::Image`); a ratio
            // that isn't a positive number is left out.
            S::ScrollY
            | S::ScrollX
            | S::ScrollXOnly
            | S::WindowDrag
            | S::ObjectCover
            | S::PanZoom
            | S::Halo(_)
            | S::AspectRatio(_) => e,
            S::Bg(c) => e.bg(resolve_color(c)),
            // Plugin floats are untrusted: NaN survives `clamp`, so a
            // gradient with one draws nothing rather than reaching the shader.
            S::BgGradient(g) if ![g.angle, g.start_at, g.end_at].iter().all(|v| v.is_finite()) => e,
            S::BgGradient(g) => e.bg(gpui::linear_gradient(
                g.angle,
                gpui::linear_color_stop(resolve_color(&g.start), g.start_at.clamp(0., 1.)),
                gpui::linear_color_stop(resolve_color(&g.end), g.end_at.clamp(0., 1.)),
            )),
            S::Border(v) => {
                let w: gpui::AbsoluteLength = px(*v).into();
                let st = e.style();
                st.border_widths.top = Some(w);
                st.border_widths.right = Some(w);
                st.border_widths.bottom = Some(w);
                st.border_widths.left = Some(w);
                e
            }
            S::BorderT(v) => {
                e.style().border_widths.top = Some(px(*v).into());
                e
            }
            S::BorderR(v) => {
                e.style().border_widths.right = Some(px(*v).into());
                e
            }
            S::BorderB(v) => {
                e.style().border_widths.bottom = Some(px(*v).into());
                e
            }
            S::BorderL(v) => {
                e.style().border_widths.left = Some(px(*v).into());
                e
            }
            S::BorderColor(c) => e.border_color(resolve_color(c)),
            S::Rounded(v) => e.rounded(px(*v)),
            S::Shadow => e.shadow_lg(),
            S::Opacity(o) => e.opacity(*o),
            S::TextColor(c) => e.text_color(resolve_color(c)),
            S::TextSize(v) if mono => e.text_size(fonts::scaled_mono(*v)),
            S::TextSize(v) => e.text_size(fonts::scaled(*v)),
            S::FontWeight(w) => e.font_weight(font_weight(*w)),
            S::Mono => e.font_family(fonts::mono()),
            S::FontFamily(family) => e.font_family(SharedString::from(family.clone())),
            S::Italic => e.italic(),
            S::LineHeight(m) => e.line_height(relative(*m)),
            S::Truncate => e.truncate(),
            S::LineClamp(n) => {
                e.line_clamp(usize::try_from(*n).unwrap_or(usize::MAX)).text_ellipsis()
            }
            S::TextCenter => e.text_center(),
            S::TextRight => e.text_right(),
            S::Nowrap => e.whitespace_nowrap(),
            S::Underline => e.underline(),
            S::Strikethrough => e.line_through(),
            S::Cursor(c) => {
                e.style().mouse_cursor = Some(match c {
                    t::CursorStyle::Arrow => CursorStyle::Arrow,
                    t::CursorStyle::Pointer => CursorStyle::PointingHand,
                    t::CursorStyle::Text => CursorStyle::IBeam,
                    t::CursorStyle::ResizeCol => CursorStyle::ResizeColumn,
                    t::CursorStyle::ResizeRow => CursorStyle::ResizeRow,
                });
                e
            }
        };
    }
    e
}

// ---- Drag and drop ----------------------------------------------------------------------

/// Split dividers being dragged: one, or all of those meeting at a point.
#[derive(Clone)]
struct DividerDrag {
    view: u64,
    /// (split id, divider index): the divider after that child.
    dividers: Vec<(String, usize)>,
}

/// Where a view's splits were at the last layout, and the view's root, in
/// window pixels.
#[derive(Default)]
struct SplitBounds {
    root: Point<Pixels>,
    /// By split id: the splits drawn last render.
    splits: HashMap<String, Bounds<Pixels>>,
}

/// A divider (or junction) under the pointer or being dragged: a neutral
/// tint, so it doesn't read as the accent's "selected". Between islands it's
/// drawn on the window's background, so it's mixed with that up front: a
/// junction's bars and a divider's pill can overlap without the overlap
/// showing darker.
fn divider_highlight() -> Hsla {
    let tint = theme::text_muted().opacity(0.45);
    if gapped() { theme::app_bg().blend(tint) } else { tint }
}

/// Whether the lines between a split's panes are hidden (a transparent
/// `divider`, as the tiling layout's islands set): the panes have gaps
/// between them, and the dividers' handles are drawn as pills in the gaps.
fn gapped() -> bool {
    theme::divider().a <= 0.
}

/// The group a gapped divider's handle hovers its pill by.
const DIVIDER_GROUP: &str = "split-divider";
/// How long a gapped divider's grip is (panes are at least twice as long).
const PILL_LENGTH: f32 = 64.;
/// How thick a gapped divider's grip is.
const PILL_THICKNESS: f32 = 4.;
/// How wide a divider's handle is (what grabs it, and what lights when the
/// lines aren't hidden).
const DIVIDER_HANDLE: f32 = 7.;

/// Junction handles grab this square, centered where the dividers meet.
const JUNCTION: f32 = 21.;

/// What a lit junction handle draws between islands: a bar along each way a
/// divider runs on from it (a cross, or a T where one ends on another), as
/// thick as the dividers' pills, so it reads as part of them and stays in
/// the gaps rather than spilling over the panes.
fn junction_bars(arms: dividers::Arms) -> [Div; 2] {
    let thick = PILL_THICKNESS;
    let mid = JUNCTION / 2.;
    // From the handle's edge on each side that has an arm, else from just
    // past the middle (so a T's stem meets the bar it ends on).
    let span = |back: bool, on: bool| {
        let start = if back { 0. } else { mid - thick / 2. };
        let end = if on { JUNCTION } else { mid + thick / 2. };
        (start, end - start)
    };
    let bar = || div().absolute().bg(divider_highlight()).rounded_full();
    let (top, height) = span(arms.up, arms.down);
    let (left, width) = span(arms.left, arms.right);
    [
        bar().top(px(top)).h(px(height)).left(px(mid - thick / 2.)).w(px(thick)),
        bar().left(px(left)).w(px(width)).top(px(mid - thick / 2.)).h(px(thick)),
    ]
}
/// How far apart (px) dividers can be and still meet: a nested split sits
/// inside its cell's 1px border.
const JUNCTION_SLACK: f32 = 4.;

/// A `drag` node being dragged: only its plugin's `drop` targets accept it.
/// A `drag-reference` goes to any plugin's `drop-reference`.
struct NodeDrag {
    plugin: SharedString,
    from: Option<Rc<panels::DragSource>>,
    /// The node, and which of its handlers is the drag.
    node: NodeAt,
    handler: usize,
    /// Lives as long as the drag (see `DraggedNode`).
    alive: Rc<()>,
}

impl NodeDrag {
    fn mount(&self) -> Option<u64> {
        self.from.as_ref().map(|from| from.mount)
    }

    fn payload_for(&self, target: Option<&str>) -> Option<Cow<'_, str>> {
        drag_payload_for(self.from.as_deref(), self.reference(), self.payload(), target)
    }

    /// The drag's action.
    fn payload(&self) -> &str {
        self.node.action(self.handler)
    }

    /// A `drag-reference` rather than a `drag`.
    fn reference(&self) -> bool {
        self.node.node().on[self.handler].event == t::EventKind::DragReference
    }

    /// What follows the pointer: the node's tooltip, or what dropping it does.
    fn label(&self) -> SharedString {
        match &self.node.node().tooltip {
            Some(tooltip) => tooltip.clone().into(),
            None if self.reference()
                && let Some(tag) = self.payload().strip_prefix("mention:") =>
            {
                format!("@{tag}").into()
            }
            None if self.reference() => SharedString::new_static("Open"),
            None => SharedString::new_static("Move"),
        }
    }
}

fn remote_drag_owner(server: &str, plugin: &str) -> SharedString {
    crate::computers::ids::qualify(server, &format!("drag/{plugin}")).into()
}

struct DropArrival {
    payload: String,
    reference: bool,
    from: Option<Rc<panels::DragSource>>,
}

fn drag_payload_for<'a>(
    from: Option<&panels::DragSource>,
    reference: bool,
    payload: &'a str,
    target: Option<&str>,
) -> Option<Cow<'a, str>> {
    match (from, target) {
        (None, None) => Some(Cow::Borrowed(payload)),
        (Some(from), Some(target)) if from.server == target => Some(Cow::Borrowed(payload)),
        (Some(from), None) if reference => from.qualify(payload).map(Cow::Owned),
        _ => None,
    }
}

// Private marker added by the SDK's mention_drop_target. Ordinary plugin
// action names (including "mention:…") keep their existing behavior.
pub(crate) const MENTION_TARGET: &str = "\0mention:";

/// A node's drop handlers: for its plugin's own drags (`drop`), and for
/// references (`drop-reference`), each with the axis of the list it's an
/// item of, if it is one (`list-drops`).
struct DropTargets {
    plugin: SharedString,
    computer: Option<String>,
    mount: Option<u64>,
    node: NodeAt,
    own: Option<(usize, Option<t::Axis>)>,
    reference: Option<(usize, Option<t::Axis>)>,
}

impl DropTargets {
    /// The drop action `drag` would land on, if this target takes it. It
    /// doesn't when the drag started inside it (a pane dragged by its own
    /// header, a tab over itself): dropping there would leave it where it is,
    /// so it shouldn't look like it does something.
    fn action_for<'a, 'b>(
        &'a self,
        drag: &'b NodeDrag,
    ) -> Option<(&'a str, Option<t::Axis>, Cow<'b, str>)> {
        let payload = drag.payload_for(self.computer.as_deref())?;
        let (handler, axis) = if drag.reference() {
            let target = self.reference?;
            // Mention references go to opted-in editors. Pane targets accept
            // references they can open. The SDK marks editor targets.
            if payload.starts_with("mention:")
                != self.node.action(target.0).starts_with(MENTION_TARGET)
            {
                return None;
            }
            target
        } else if drag.plugin == self.plugin {
            self.own?
        } else {
            return None;
        };
        if drag.plugin == self.plugin
            && drag.mount() == self.mount
            && holds_drag(&self.node.tree, self.node.ix, drag)
        {
            return None;
        }
        Some((self.node.action(handler), axis, payload))
    }
}

/// Whether node `ix` of `tree`, or a node inside it, is where `drag` started.
/// It goes by the drag's kind and payload rather than by node, since the
/// plugin may have drawn a new tree since the drag began.
fn holds_drag(tree: &Tree, ix: usize, drag: &NodeDrag) -> bool {
    let source = &drag.node.node().on[drag.handler];
    let mut stack = vec![ix];
    while let Some(ix) = stack.pop() {
        let Some(node) = tree.nodes.get(ix) else { continue };
        if node.on.iter().any(|h| h.event == source.event && h.action == source.action) {
            return true;
        }
        stack.extend(node.children.iter().map(|&child| child as usize));
    }
    false
}

/// Which `drop` target a drag would land on. Every target under the
/// pointer hears each move, outer ones (a pane) as well as the ones inside
/// them (a row in the sidebar the pane shows), each in its own view: the
/// smallest that takes the drag wins, shows where it would go, and gets the
/// drop.
#[derive(Default)]
struct DropState {
    /// The pointer position `owner` was picked for.
    at: Option<Point<Pixels>>,
    owner: Option<DropOwner>,
    /// The owner the window shows: (view, action, edge).
    shown: Option<(u64, String, t::DropEdge)>,
    /// `settle` is on its way, for the move being handled.
    settling: bool,
}

impl Global for DropState {}

/// The target view a drag moved over or near, for [`DropState::track`].
struct Mover<'a> {
    view_id: u64,
    view: WeakEntity<PluginView>,
    plugin: &'a SharedString,
}

struct DropOwner {
    view_id: u64,
    view: WeakEntity<PluginView>,
    /// The plugin whose target it is.
    plugin: SharedString,
    /// What's dragged, if it's a reference (`drag-reference`).
    reference: Option<String>,
    action: String,
    edge: t::DropEdge,
    /// The axis of the list it's an item of (`list-drops`).
    list: Option<t::Axis>,
    area: f32,
}

impl DropState {
    /// A drag moved over (or near) a target of `view`: `accepts` is its
    /// action, and its list's axis, if it takes this drag; `reference`,
    /// what's dragged if it's a reference. Whether to `settle` once every
    /// target has heard the move.
    fn track(
        &mut self,
        Mover { view_id, view, plugin }: Mover,
        accepts: Option<(&str, Option<t::Axis>)>,
        reference: Option<String>,
        bounds: Bounds<Pixels>,
        at: Point<Pixels>,
    ) -> bool {
        if self.at != Some(at) {
            self.at = Some(at);
            self.owner = None;
        }
        if let Some((action, list)) = accepts
            && bounds.contains(&at)
        {
            let area = f32::from(bounds.size.width) * f32::from(bounds.size.height);
            if self.owner.as_ref().is_none_or(|o| area < o.area) {
                let edge = match list {
                    Some(axis) => list_edge(bounds, at, axis),
                    None => drop_edge(bounds, at),
                };
                self.owner = Some(DropOwner {
                    view_id,
                    view,
                    plugin: plugin.clone(),
                    reference,
                    action: action.to_owned(),
                    edge,
                    list,
                    area,
                });
            }
        }
        !std::mem::replace(&mut self.settling, true)
    }

    /// After a move: redraw if the owner changed, and tell the plugin
    /// following the drag (`watch-drags`) where it would land now.
    fn settle(cx: &mut App) {
        let (changed, over) = cx.update_default_global::<DropState, _>(|state, _| {
            state.settling = false;
            let now = state.owner.as_ref().map(|o| (o.view_id, o.action.clone(), o.edge));
            let changed = state.shown != now;
            let over = now.as_ref().map(|(_, action, edge)| (action.clone(), *edge));
            state.shown = now;
            (changed, over)
        });
        if changed {
            cx.refresh_windows();
            FollowedDrag::moved(over, cx);
            HoveredReference::moved(cx);
        }
    }

    /// The drop is happening: who gets it.
    fn take(&mut self) -> Option<DropOwner> {
        let owner = self.owner.take();
        *self = DropState::default();
        owner
    }
}

/// The node being dragged: (plugin, `drag` action, its drag's
/// `NodeDrag::alive`). GPUI keeps the drag's value to itself, so its start
/// records it here; once the drag ends, GPUI drops the value and `alive`
/// with it, so a drag of something else (a divider, files from Finder)
/// isn't taken for this one.
#[derive(Default)]
struct DraggedNode(Option<ActiveNodeDrag>);

struct ActiveNodeDrag {
    plugin: SharedString,
    payload: String,
    mount: Option<u64>,
    alive: std::rc::Weak<()>,
}

impl Global for DraggedNode {}

/// The node being dragged, while its drag is still active.
fn dragged_node(cx: &App) -> Option<&ActiveNodeDrag> {
    let drag = cx.try_global::<DraggedNode>()?.0.as_ref()?;
    (cx.has_active_drag() && drag.alive.strong_count() > 0).then_some(drag)
}

/// Esc: give up the node drag under way, if there's one. Nothing gets the
/// drop; GPUI lets go of the drag's ghost, so whoever followed it hears it
/// ended (`watch-drags`, `watch-reference-drops`). Returns whether it did.
pub(super) fn cancel_drag(window: &mut Window, cx: &mut App) -> bool {
    if dragged_node(cx).is_none() {
        return false;
    }
    cx.set_global(DraggedNode(None));
    cx.set_global(DropState::default());
    cx.stop_active_drag(window)
}

/// Whether `plugin`'s node with the drag action `payload` is being dragged.
fn is_dragged(plugin: &str, payload: &str, mount: Option<u64>, cx: &App) -> bool {
    dragged_node(cx).is_some_and(|drag| {
        drag.plugin.as_str() == plugin && drag.payload == payload && drag.mount == mount
    })
}

/// A drag its plugin follows (`watch-drags`), while it's under way.
struct FollowedDrag {
    plugin: SharedString,
    /// The view it started in, which hears about it.
    view: WeakEntity<PluginView>,
    /// What the view hears (`ui-event::action`), and the targets where it
    /// shows where the drag lands itself.
    watch: registry::DragWatch,
    payload: String,
    /// Where it would land now: a target's action, and the edge.
    over: Option<(String, t::DropEdge)>,
    /// The drag's `NodeDrag::alive`, which tells this drag from the next.
    alive: std::rc::Weak<()>,
}

#[derive(Default)]
struct FollowedDrags(Option<FollowedDrag>);

impl Global for FollowedDrags {}

impl FollowedDrag {
    /// A followed drag began, drawn by `ghost`: tell its view, and again
    /// once it ends. GPUI lets go of the ghost when the drag ends, dropped
    /// or not, so its release is the end.
    fn start(drag: FollowedDrag, ghost: &Entity<DragGhost>, cx: &mut App) {
        let (view, action, alive, plugin) =
            (drag.view.clone(), drag.watch.action.clone(), drag.alive.clone(), drag.plugin.clone());
        cx.set_global(FollowedDrags(Some(drag)));
        cx.defer({
            let (view, action) = (view.clone(), action.clone());
            move |cx| Self::tell(&view, action, cx)
        });
        cx.observe_release(ghost, move |_, cx| {
            let this_one = cx
                .try_global::<FollowedDrags>()
                .and_then(|f| f.0.as_ref())
                .is_some_and(|d| d.alive.ptr_eq(&alive));
            if this_one {
                cx.set_global(FollowedDrags(None));
                glide::drag_ended(plugin.clone(), cx);
                Self::tell(&view, action, cx);
            }
        })
        .detach();
    }

    /// The target the followed drag would land on changed (`over`: its
    /// action and edge, none for none): tell its view.
    fn moved(over: Option<(String, t::DropEdge)>, cx: &mut App) {
        let tell = cx.update_default_global::<FollowedDrags, _>(|f, _| {
            let drag = f.0.as_mut().filter(|d| d.over != over)?;
            drag.over = over;
            Some((drag.view.clone(), drag.watch.action.clone()))
        });
        if let Some((view, action)) = tell {
            Self::tell(&view, action, cx);
        }
    }

    fn tell(view: &WeakEntity<PluginView>, action: String, cx: &mut App) {
        if let Some(view) = view.upgrade() {
            view.update(cx, |view, cx| view.fire(t::UiEvent::Action(action), cx));
        }
    }
}

/// The drag `plugin` follows (`watch-drags`), while it's under way.
pub(super) fn followed_drag(plugin: &str, cx: &App) -> Option<t::DragState> {
    let drag = following(plugin, cx)?;
    Some(t::DragState { payload: drag.payload.clone(), over: drag.over.clone() })
}

/// A reference dragged over a target whose plugin shows what it becomes
/// (`watch-reference-drops`), while it's there.
struct HoveredReference {
    plugin: SharedString,
    view_id: u64,
    view: WeakEntity<PluginView>,
    /// What the view hears (`ui-event::action`).
    action: String,
    hover: t::ReferenceHover,
}

#[derive(Default)]
struct HoveredReferences(Option<HoveredReference>);

impl Global for HoveredReferences {}

impl HoveredReference {
    /// The drop target under the drag changed: if that changes what's
    /// hovered, tell the view it left and the one it's over now.
    fn moved(cx: &mut App) {
        let now = cx.try_global::<DropState>().and_then(|s| s.owner.as_ref()).and_then(|o| {
            let reference = o.reference.as_ref()?;
            let registry = cx.try_global::<registry::PluginRegistry>()?;
            let watch = registry.reference_watch(&o.plugin, &o.action)?;
            Some(HoveredReference {
                plugin: o.plugin.clone(),
                view_id: o.view_id,
                view: o.view.clone(),
                action: watch.action.clone(),
                hover: t::ReferenceHover {
                    reference: reference.clone(),
                    over: o.action.clone(),
                    edge: o.edge,
                },
            })
        });
        Self::replace(now, cx);
    }

    /// The reference drag `alive` belongs to, drawn by `ghost`: once GPUI
    /// lets go of the ghost, the drag is over (dropped or not), so the view
    /// it was over hears that it left.
    fn end_with(ghost: &Entity<DragGhost>, alive: std::rc::Weak<()>, cx: &mut App) {
        cx.observe_release(ghost, move |_, cx| {
            // A later drag has its own; this one's only clears its own end.
            if alive.strong_count() == 0 || dragged_node(cx).is_none() {
                Self::replace(None, cx);
            }
        })
        .detach();
    }

    fn replace(now: Option<HoveredReference>, cx: &mut App) {
        let key = |h: &HoveredReference| (h.view_id, h.hover.over.clone(), h.hover.edge);
        let before = cx.try_global::<HoveredReferences>().and_then(|h| h.0.as_ref());
        if before.map(key) == now.as_ref().map(key) {
            return;
        }
        let left = before.map(|h| (h.view_id, h.view.clone(), h.action.clone()));
        // Gone from the plugin's targets: its nodes glide back, or to where
        // the drop put them.
        let ended = before
            .map(|h| h.plugin.clone())
            .filter(|p| now.as_ref().is_none_or(|n| n.plugin != *p));
        let entered = now.as_ref().map(|h| (h.view_id, h.view.clone(), h.action.clone()));
        cx.set_global(HoveredReferences(now));
        if let Some(plugin) = ended {
            glide::drag_ended(plugin, cx);
        }
        if let Some((id, view, action)) = left
            && entered.as_ref().is_none_or(|(now_id, ..)| *now_id != id)
        {
            FollowedDrag::tell(&view, action, cx);
        }
        if let Some((_, view, action)) = entered {
            FollowedDrag::tell(&view, action, cx);
        }
    }
}

/// The reference dragged over one of `plugin`'s targets that it shows
/// itself (`watch-reference-drops`), while it's there.
pub(super) fn hovered_reference(plugin: &str, cx: &App) -> Option<t::ReferenceHover> {
    let hovered = cx.try_global::<HoveredReferences>()?.0.as_ref()?;
    (hovered.plugin == plugin && dragged_node(cx).is_some()).then(|| hovered.hover.clone())
}

/// The drag `plugin` follows, while it's under way.
fn following<'a>(plugin: &str, cx: &'a App) -> Option<&'a FollowedDrag> {
    let drag = cx.try_global::<FollowedDrags>()?.0.as_ref()?;
    (drag.plugin == plugin && drag.alive.strong_count() > 0).then_some(drag)
}

/// How a drag looks under the pointer.
enum Ghost {
    /// A label: the node's tooltip, or what dropping it does.
    Label(SharedString),
    /// A small window (`drag-cards`).
    Card(t::DragCard),
}

/// What follows the pointer during a drag (nothing for dividers), and where
/// in the dragged node it was grabbed. GPUI draws it where the node would
/// be: a label is moved to just below and right of the pointer, leaving
/// where it would drop in sight; a card hangs from the pointer by its title
/// bar, as a window does.
struct DragGhost(Option<(Ghost, Point<Pixels>)>);

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.0 {
            None => div(),
            Some((Ghost::Label(label), grab)) => {
                div().pl(grab.x + px(14.)).pt(grab.y + px(18.)).child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme::surface_raised())
                        .border_1()
                        .border_color(theme::accent())
                        .shadow_lg()
                        .text_xs()
                        .text_color(theme::text())
                        .child(label.clone()),
                )
            }
            Some((Ghost::Card(card), grab)) => {
                let (w, h) = card_size(card.width, card.height);
                let icon = card.icon.as_deref().map(|name| Icon::named(name, cx));
                div().relative().child(
                    div()
                        .absolute()
                        .left(grab.x - px(CARD_GRAB.0))
                        .top(grab.y - px(CARD_GRAB.1))
                        .w(px(w))
                        .h(px(h))
                        .flex()
                        .flex_col()
                        .rounded(px(10.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme::border_strong())
                        .bg(theme::app_bg())
                        .shadow_lg()
                        .opacity(0.94)
                        .child(
                            div()
                                .h(px(CARD_TITLE_H))
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .px(px(10.))
                                .bg(theme::surface_raised())
                                .border_b_1()
                                .border_color(theme::border())
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .when_some(icon, |d, icon| {
                                    d.child(
                                        icon.size_3().flex_none().text_color(theme::text_muted()),
                                    )
                                })
                                .child(div().min_w_0().truncate().child(card.title.clone())),
                        )
                        .child(div().flex_1().bg(theme::accent().opacity(0.06))),
                )
            }
        }
    }
}

/// Where the pointer holds a drag card, from its top left: on its title bar.
const CARD_GRAB: (f32, f32) = (28., CARD_TITLE_H / 2.);
const CARD_TITLE_H: f32 = 26.;

/// A drag card's size for something `width` × `height` px: its shape, scaled
/// to fit a small box, never narrower than its title needs.
fn card_size(width: f32, height: f32) -> (f32, f32) {
    const MAX: (f32, f32) = (240., 160.);
    const MIN_W: f32 = 120.;
    if !(width > 0. && height > 0.) {
        return (MAX.0, MAX.1 * 0.75);
    }
    let fit = (MAX.0 / width).min(MAX.1 / height).min(1.);
    ((width * fit).max(MIN_W), (height * fit).max(CARD_TITLE_H * 2.))
}

/// Which half of a list item the pointer is over, along the list's axis.
fn list_edge(bounds: Bounds<Pixels>, at: Point<Pixels>, axis: t::Axis) -> t::DropEdge {
    match axis {
        t::Axis::Vertical if at.y < bounds.center().y => t::DropEdge::Top,
        t::Axis::Vertical => t::DropEdge::Bottom,
        t::Axis::Horizontal if at.x < bounds.center().x => t::DropEdge::Left,
        t::Axis::Horizontal => t::DropEdge::Right,
    }
}

/// Which part of `bounds` the pointer is over: an edge when within 30% of
/// it, else the center.
fn drop_edge(bounds: Bounds<Pixels>, at: Point<Pixels>) -> t::DropEdge {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if w <= 0. || h <= 0. {
        return t::DropEdge::Center;
    }
    let x = f32::from(at.x - bounds.origin.x) / w;
    let y = f32::from(at.y - bounds.origin.y) / h;
    let edges = [
        (x, t::DropEdge::Left),
        (1. - x, t::DropEdge::Right),
        (y, t::DropEdge::Top),
        (1. - y, t::DropEdge::Bottom),
    ];
    let (distance, edge) =
        edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((1., t::DropEdge::Center));
    if distance < 0.3 { edge } else { t::DropEdge::Center }
}

/// One positive share per child, summing to 1 (missing or bad = equal).
pub(crate) fn normalize_sizes(sizes: &[f32], count: usize) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let fallback = 1. / count as f32;
    let mut out: Vec<f32> = (0..count)
        .map(|i| sizes.get(i).copied().filter(|s| s.is_finite() && *s > 0.).unwrap_or(fallback))
        .collect();
    let total: f32 = out.iter().sum();
    for s in &mut out {
        *s /= total;
    }
    out
}

// ---- Small native pieces --------------------------------------------------------------

/// How tall a remote view's box must be for it to say why it has nothing
/// to draw, or that it's offline ([`remote_empty`], [`offline_banner`]).
const ROOMY_H: f32 = 80.;

/// What a remote view says in its place when it has nothing to draw: centred,
/// a computer icon, a heading naming the computer and a line on what to do.
fn remote_empty(heading: &str, body: &str) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .p_4()
        .child(Icon::Cpu.svg().size_5().text_color(theme::text_faint()))
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .text_center()
                .child(heading.to_owned()),
        )
        .child(
            div()
                .max_w(px(360.))
                .text_xs()
                .text_color(theme::text_muted())
                .text_center()
                .child(body.to_owned()),
        )
        .into_any_element()
}

/// The banner over a remote view's greyed last tree: why it's frozen (its
/// computer is offline), as a conversation's offline banner says it.
fn offline_banner(why: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .border_1()
        .border_color(theme::border())
        .min_w_0()
        .text_xs()
        .text_color(theme::text_muted())
        .child(Icon::Alert.svg().size_3().flex_none().text_color(theme::text_muted()))
        // A long one (a computer that doesn't recognise this Mac) wraps
        // inside a narrow pane rather than running past its sides.
        .child(div().min_w_0().child(why.to_owned()))
}

/// Terminal's font size setting, as far as can be told now.
enum FontSetting {
    Set(f32),
    /// The user left it as it comes.
    Unset,
    /// Terminal isn't running, or is busy (its store can't be read now).
    Unknown,
}

/// Terminal's font size setting here, from the running plugin's store (no
/// file read).
fn terminal_font_size(cx: &App) -> FontSetting {
    let Some(instance) = super::registry::instance("hal.terminal", cx) else {
        return FontSetting::Unknown;
    };
    let Ok(mut instance) = instance.try_borrow_mut() else { return FontSetting::Unknown };
    match instance.state().kv.get("font-size").and_then(|s| s.parse().ok()) {
        Some(size) => FontSetting::Set(size),
        None => FontSetting::Unset,
    }
}

/// The rows of `len`, each `row_h` tall, in a file view scrolled `above`
/// (its offset, how far down the rows its top is) and `height` tall, and a
/// few around them: the ones drawn. Where its top can be is clamped to
/// where its layout will put it, so a position past the end (a line gone to
/// near it) builds the rows that will show.
fn rows_near(above: f32, row_h: f32, height: f32, len: usize) -> std::ops::Range<usize> {
    /// Rows drawn past either edge of the view.
    const AROUND: f32 = 4.;
    if row_h <= 0. {
        return 0..len;
    }
    #[expect(clippy::cast_precision_loss, reason = "rows held: at most 1,500")]
    let bottom = (len as f32 * row_h - height).max(0.);
    let above = above.clamp(0., bottom);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "rows, ≥ 0")]
    let (first, last) = (
        ((above / row_h).floor() - AROUND).max(0.) as usize,
        ((above + height) / row_h).ceil() as usize + AROUND as usize,
    );
    first.min(len)..last.min(len)
}

/// What a remote file view says under the part of the file it shows, when
/// that isn't all of it.
fn part_shown(start: u64, len: usize, total: u64) -> Option<String> {
    if len == 0 {
        return None;
    }
    let end = start.saturating_add(len as u64);
    if start == 0 {
        (total > end).then(|| format!("Showing the first {len} of {total} lines."))
    } else {
        Some(format!("Showing lines {}–{end} of {}.", start.saturating_add(1), total.max(end)))
    }
}

fn unavailable(why: &str) -> AnyElement {
    div().p_3().text_xs().text_color(theme::text_faint()).child(why.to_owned()).into_any_element()
}

/// Shown in place of a plugin's view when it crashed.
pub fn error_box(err: &str, plugin: Option<String>, cx: &mut App) -> AnyElement {
    let _ = cx;
    div()
        .m_3()
        .p_3()
        .rounded_lg()
        .bg(theme::danger_soft())
        .border_1()
        .border_color(theme::danger().opacity(0.4))
        .flex()
        .flex_col()
        .gap_2()
        .text_sm()
        .text_color(theme::text())
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::danger()).child(
            match &plugin {
                Some(p) => format!("{p} stopped working"),
                None => "This row failed to render".into(),
            },
        ))
        .child(
            div()
                .font_family(fonts::mono())
                .text_xs()
                .text_color(theme::text_muted())
                .child(err.to_owned()),
        )
        .when_some(plugin, |d, plugin| {
            d.child(
                div()
                    .id("reload-crashed")
                    .self_start()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme::surface_raised())
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_xs()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::surface_hover()))
                    .child("Reload plugin")
                    .on_click(move |_, _, cx| super::manager::reload_by_id(&plugin, cx)),
            )
        })
        .into_any_element()
}

/// How a list's rows changed from `old` keys to `new`: the rows whose key
/// changed in place (to re-measure), and the rows inserted or removed (one
/// splice: the old range and how many rows replace it).
#[derive(Debug, PartialEq)]
struct ListChanges {
    remeasure: Vec<usize>,
    splice: Option<(std::ops::Range<usize>, usize)>,
}

/// Compare keys by common prefix and suffix, then pair the rows in between
/// by position: pairs whose key differs are re-measured, and the rows left
/// over (inserted or removed) are spliced in after them. In a list that
/// follows its tail (`grows_up`: a transcript, a log), a change at the
/// start pairs the rows next to the ones kept instead, and splices the rest
/// in above them: rows loaded above keep the view on the row that was at
/// the top, even when its key changed. Lists that share no row at either
/// end are new contents (a filter typed, another folder): all spliced,
/// which puts the scroll back at the top.
fn list_changes(old: &[String], new: &[String], grows_up: bool) -> ListChanges {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix =
        old.iter().rev().zip(new.iter().rev()).take(max_suffix).take_while(|(a, b)| a == b).count();
    if prefix == 0 && suffix == 0 {
        return ListChanges { remeasure: Vec::new(), splice: Some((0..old.len(), new.len())) };
    }
    let (old_mid, new_mid) = (old.len() - prefix - suffix, new.len() - prefix - suffix);
    let paired = old_mid.min(new_mid);
    if prefix == 0 && grows_up {
        // Changed at the start (earlier rows loaded above, the oldest
        // trimmed): pair the changed rows next to the ones kept and splice
        // the rest in above them, so the row at the top keeps its place
        // when its key changes (a tool group that grew). Remeasured rows
        // are counted before the splice.
        let (old_extra, new_extra) = (old_mid - paired, new_mid - paired);
        let remeasure =
            (old_extra..old_mid).filter(|&i| old[i] != new[i - old_extra + new_extra]).collect();
        let splice = (old_mid != new_mid).then_some((0..old_extra, new_extra));
        return ListChanges { remeasure, splice };
    }
    let remeasure = (prefix..prefix + paired).filter(|&i| old[i] != new[i]).collect();
    let splice =
        (old_mid != new_mid).then(|| (prefix + paired..prefix + old_mid, new_mid - paired));
    ListChanges { remeasure, splice }
}

/// Slot `slot` of the view `record` as a layout pane (`pane-3`): only when
/// that view is the root layout (top level, in the window's `layout`
/// slot), whose slots are the layout's panes. Any other view's slot ids are
/// its own.
fn layout_pane_slot<'a>(record: &ViewRecord, slot: &'a str) -> Option<&'a str> {
    (record.parent.is_none() && record.slot == "layout").then_some(slot)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_remote_file_says_which_part_it_shows() {
        use super::part_shown;
        assert_eq!(part_shown(0, 40, 40), None, "all of it");
        assert_eq!(
            part_shown(0, 500, 9000).as_deref(),
            Some("Showing the first 500 of 9000 lines.")
        );
        assert_eq!(part_shown(750, 500, 9000).as_deref(), Some("Showing lines 751–1250 of 9000."));
        assert_eq!(
            part_shown(8750, 250, 9000).as_deref(),
            Some("Showing lines 8751–9000 of 9000.")
        );
        // Numbers a computer sent at the edge of a u64 don't overflow.
        assert!(part_shown(u64::MAX, 3, 0).is_some());
        assert_eq!(part_shown(5_750, 0, 5_750), None, "no lines: nothing to say");
        // A part grown or slid by scrolling.
        assert_eq!(
            part_shown(0, 1_000, 2_000).as_deref(),
            Some("Showing the first 1000 of 2000 lines.")
        );
        assert_eq!(
            part_shown(500, 1_500, 9000).as_deref(),
            Some("Showing lines 501–2000 of 9000.")
        );
    }

    #[test]
    fn the_rows_near_a_file_views_place_are_drawn() {
        // 2,000 rows 20 px tall, a view 40 rows (800 px) tall.
        let (h, view) = (20., 800.);
        assert_eq!(rows_near(0., h, view, 2_000), 0..44);
        assert_eq!(rows_near(10_000., h, view, 2_000), 496..544);
        // Asked past the end (the last line gone to, or a match there, puts
        // its top too low): the rows the layout will show, the last 40.
        assert_eq!(rows_near(1_999. * h, h, view, 2_000), 1_956..2_000);
        assert_eq!(rows_near(-50., h, view, 2_000), 0..44, "above the top");
        // Fewer rows than fit: all of them.
        assert_eq!(rows_near(300., h, view, 10), 0..10);
        // A view grown at once: as tall as the window, its rows are there.
        assert_eq!(rows_near(0., h, 2_000., 2_000), 0..104);
        assert_eq!(rows_near(0., 0., view, 7), 0..7, "no row height yet");
    }

    /// A create pane names a layout pane only from the root layout's own
    /// slots: a nested panel's slot ids are its own, whatever they read.
    #[test]
    fn only_the_root_layouts_slots_are_layout_panes() {
        let record = |parent: Option<u64>, slot: &str| ViewRecord {
            id: 9,
            plugin: "hal.layouts".into(),
            surface: "tiling".into(),
            reference: "".into(),
            props: "".into(),
            parent,
            slot: slot.into(),
        };
        assert_eq!(layout_pane_slot(&record(None, "layout"), "pane-3"), Some("pane-3"));
        assert_eq!(layout_pane_slot(&record(Some(1), "pane-4"), "pane-3"), None, "nested");
        assert_eq!(layout_pane_slot(&record(None, "modal"), "pane-3"), None, "a window");
    }

    use super::*;

    fn probe(row: usize, top: usize, active: bool) -> SeenProbe {
        SeenProbe { row, top: ListOffset { item_ix: top, offset_in_item: px(0.) }, active }
    }

    #[test]
    fn a_seen_list_reports_only_new_keys_and_only_while_active_or_scrolled() {
        let keys: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let mut seen = Seen::default();
        // First draw: reported, not scrolled.
        assert_eq!(seen.measured(&keys, probe(1, 0, true), false), Some(("b".into(), false)));
        // Same key, even with the list moved by new rows at its tail: nothing.
        assert_eq!(seen.measured(&keys, probe(1, 0, true), true), None);
        // Behind another app: nothing, however it moves.
        assert_eq!(seen.measured(&keys, probe(2, 1, false), false), None);
        // Unless the user turns the wheel over it there: said, as scrolled.
        seen.wheeled.set(true);
        assert_eq!(seen.measured(&keys, probe(0, 0, false), false), Some(("a".into(), true)));
        assert_eq!(seen.measured(&keys, probe(0, 0, false), false), None);
        // Active again: the same key goes again, and the move counts.
        assert_eq!(seen.measured(&keys, probe(2, 1, true), false), Some(("c".into(), true)));
        // A row past the keys (they changed since): nothing.
        assert_eq!(seen.measured(&keys, probe(7, 1, true), false), None);
    }

    #[test]
    fn scrolling_is_kept_until_reported_and_requests_are_not_scrolling() {
        let keys: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let mut seen = Seen::default();
        assert_eq!(seen.measured(&keys, probe(2, 0, true), false), Some(("c".into(), false)));
        // The wheel turned and the lowest row stayed (the list can't move):
        // said once, not again for the same row.
        seen.wheeled.set(true);
        assert_eq!(seen.measured(&keys, probe(2, 0, true), false), Some(("c".into(), true)));
        seen.wheeled.set(true);
        assert_eq!(seen.measured(&keys, probe(2, 0, true), false), None);
        // That scroll is kept for the next new row.
        assert_eq!(seen.measured(&keys, probe(3, 1, true), false), Some(("d".into(), true)));
        // Scrolled again, then a request moves the list: the request wins,
        // and the next probe reports even where nothing moved.
        seen.wheeled.set(true);
        seen.requested();
        assert_eq!(seen.probe.get(), None);
        assert_eq!(seen.measured(&keys, probe(1, 0, true), false), Some(("b".into(), false)));
        // A revisit asks for the same row on a list that can't move: the
        // row is said again unscrolled, then a wheel turn says it scrolled.
        seen.requested();
        assert_eq!(seen.measured(&keys, probe(1, 0, true), false), Some(("b".into(), false)));
        seen.wheeled.set(true);
        assert_eq!(seen.measured(&keys, probe(1, 0, true), false), Some(("b".into(), true)));
    }

    #[test]
    fn a_seen_list_measures_again_when_its_keys_change_in_place() {
        // The end row's key names the last item. Items that go into a folded
        // row above it change both keys, and no row number.
        let keys = ["a", "line:1", "end@1"].map(String::from).to_vec();
        let mut entry = test_list_entry(LIST_KEY_STRIDE, keys.clone());
        let mut sel = SelectionState::default();
        let at = probe(2, 0, true);
        let mut seen = Seen::default();
        assert_eq!(seen.measured(&keys, at, true), Some(("end@1".into(), false)));
        seen.probe.set(Some(at));
        entry.seen = Some(seen);
        // Drawn again with the same rows: nothing to measure.
        entry.sync_keys(&keys, true, &mut sel);
        assert_eq!(entry.seen.as_ref().unwrap().probe.get(), Some(at));
        // The same rows with other keys: the probe, though it's the same,
        // reports the end row's new key.
        let keys = ["a", "line:2", "end@2"].map(String::from).to_vec();
        entry.sync_keys(&keys, true, &mut sel);
        let seen = entry.seen.as_mut().unwrap();
        assert_eq!(seen.probe.get(), None);
        assert_eq!(seen.measured(&keys, at, true), Some(("end@2".into(), false)));
        seen.probe.set(Some(at));
        // A change that leaves the lowest row's key alone reports nothing.
        let keys = ["a2", "line:2", "end@2"].map(String::from).to_vec();
        entry.sync_keys(&keys, true, &mut sel);
        let seen = entry.seen.as_mut().unwrap();
        assert_eq!((seen.probe.get(), seen.measured(&keys, at, true)), (None, None));
    }

    #[test]
    fn scroll_requests_go_to_the_view_that_asked() {
        let mut requests = ScrollRequests::default();
        let ask = |child, view| ScrollRequest { child, view, bottom: false };
        // Two panes ask in one pass: each gets its own.
        requests.add("p", "list".into(), ask(3, Some(1)));
        requests.add("p", "list".into(), ask(5, Some(2)));
        assert_eq!(requests.take("p", "list", 3), None, "not another view's");
        assert_eq!(requests.take("p", "list", 2), Some(5));
        assert_eq!(requests.take("p", "list", 1), Some(3));
        assert_eq!(requests.take("p", "list", 1), None);
        // A view asking again replaces its own; a request no view made goes
        // to whichever view draws the list first.
        requests.add("p", "list".into(), ask(3, Some(1)));
        requests.add("p", "list".into(), ask(4, Some(1)));
        requests.add("p", "list".into(), ask(9, None));
        assert_eq!(requests.take("p", "list", 7), Some(9));
        assert_eq!(requests.take("p", "list", 1), Some(4));
        assert_eq!(requests.take("p", "list", 1), None);
    }

    #[test]
    fn views_of_remote_threads_are_told_apart() {
        let remote = "remote:0123456789abcdef:t1";
        assert!(shows_remote_thread(&format!("thread:{remote}"), "{}"));
        assert!(shows_remote_thread("", &format!(r#"{{"thread":"{remote}"}}"#)));
        assert!(!shows_remote_thread("thread:5d2c-uuid", r#"{"thread":"5d2c-uuid"}"#));
        assert!(!shows_remote_thread("file:/tmp/remote:x", r#"{"note":"remote:x"}"#));
    }

    #[test]
    fn revealing_a_row_stops_following_the_tail() {
        // Following, the next layout put the list back at its end.
        for known in [true, false] {
            let state = ListState::new(20, ListAlignment::Top, px(800.));
            state.set_follow_mode(gpui::FollowMode::Tail);
            reveal_row(&state, 5, known);
            assert!(!state.is_following_tail());
            assert_eq!(state.logical_scroll_top().item_ix, 5);
        }
    }

    mod nesting {
        use super::super::{MAX_SLOT_DEPTH, SharedString, nesting_refused};

        fn chain(panels: &[&str]) -> Vec<(SharedString, SharedString)> {
            (panels.iter())
                .map(|p| p.split_once('/').unwrap())
                .map(|(p, s)| (p.to_owned().into(), s.to_owned().into()))
                .collect()
        }

        /// What `own`, nested in `around`, gets mounting `panel`.
        fn mount(around: &[&str], own: &str, panel: &str) -> Option<String> {
            let (plugin, surface) = panel.split_once('/').unwrap();
            // Every panel counts but the layout.
            let levels =
                (around.iter().chain([&own])).filter(|p| !p.starts_with("hal.layouts/")).count();
            let own = own.split_once('/').unwrap();
            nesting_refused(&chain(around), own, levels, plugin, surface, panel)
        }

        #[test]
        fn a_panel_mounting_itself_is_refused() {
            let why = mount(&["hal.layouts/tiling"], "t.a/main", "t.a/main");
            assert_eq!(why.as_deref(), Some("“t.a/main” can't show inside itself."));
        }

        #[test]
        fn a_panel_above_it_is_refused() {
            // A → B → A, and the layout mounting itself further down.
            let around = ["hal.layouts/tiling", "t.a/main"];
            assert!(mount(&around, "t.b/main", "t.a/main").is_some());
            assert!(mount(&around, "t.b/main", "hal.layouts/tiling").is_some());
            // Another surface of the same plugin is another panel.
            assert_eq!(mount(&around, "t.b/main", "t.a/other"), None);
        }

        #[test]
        fn nesting_past_the_phones_depth_is_refused() {
            // A pane's panel is the phone's top: MAX_SLOT_DEPTH more below it.
            let mut around = vec!["hal.layouts/tiling".to_owned()];
            for depth in 0..MAX_SLOT_DEPTH {
                around.push(format!("t.p{depth}/main"));
            }
            let (own, above) = around.split_last().unwrap();
            let above: Vec<&str> = above.iter().map(String::as_str).collect();
            assert_eq!(mount(&above, own, "t.last/main"), None);
            let above: Vec<&str> = around.iter().map(String::as_str).collect();
            let why = mount(&above, "t.deeper/main", "t.last/main");
            assert_eq!(why, Some(format!("Panels nest {MAX_SLOT_DEPTH} deep at most.")));
        }

        #[test]
        fn a_window_nests_as_deep_as_a_pane() {
            // A window's panel is the top, as a pane's is: no layout above it.
            let chain: Vec<String> = (0..=MAX_SLOT_DEPTH).map(|d| format!("t.w{d}/main")).collect();
            let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
            let (own, above) = chain[..MAX_SLOT_DEPTH].split_last().unwrap();
            assert_eq!(mount(above, own, "t.last/main"), None);
            let (own, above) = chain.split_last().unwrap();
            assert!(mount(above, own, "t.last/main").is_some());
        }

        #[test]
        fn ordinary_nesting_mounts() {
            // The conversation header's drawer sections, the composer.
            let layout = ["hal.layouts/tiling"];
            assert_eq!(mount(&layout, "hal.conversation/header", "hal.agents/summary"), None);
            assert_eq!(mount(&layout, "hal.conversation/thread", "hal.composer/composer"), None);
            assert_eq!(mount(&[], "hal.layouts/tiling", "hal.conversation/thread"), None);
        }
    }

    mod sizing {
        use super::super::{Around, Flow, sized_in, t};
        use t::{Align as A, Length as L, Style as S};

        const COLUMN: Around = Around { sized: true, flow: Flow::Column, stretch: true };
        const ROW: Around = Around { sized: true, flow: Flow::Row, stretch: true };

        #[test]
        fn a_pane_growing_in_a_column_is_sized() {
            // The tiling layout's pane content: `flex-1 min-h-0` in the pane's column.
            let pane = [S::Grow(1.), S::MinH(L::Px(0.))];
            assert!(sized_in(COLUMN, &pane));
            assert!(sized_in(ROW, &[S::Grow(1.), S::MinW(L::Px(0.))]));
        }

        #[test]
        fn growing_without_its_axis_unheld_is_not() {
            // `min-w-0` in a column leaves the height to the content.
            assert!(!sized_in(COLUMN, &[S::Grow(1.), S::MinW(L::Px(0.))]));
            assert!(!sized_in(COLUMN, &[S::Grow(1.)]));
        }

        #[test]
        fn a_box_that_doesnt_stretch_leaves_the_cross_size_to_the_content() {
            // A pane header: a row that grows, in a row with `items-start`.
            let start = Around { stretch: false, ..ROW };
            assert!(!sized_in(start, &[S::Grow(1.), S::MinW(L::Px(0.))]));
            let header = [S::Grow(1.), S::MinW(L::Px(0.)), S::SelfAlign(A::Center)];
            assert!(!sized_in(ROW, &header));
        }

        #[test]
        fn nothing_in_a_box_sized_by_its_content_is_sized_but_px() {
            let loose = Around { sized: false, ..COLUMN };
            assert!(!sized_in(loose, &[S::Grow(1.), S::MinH(L::Px(0.))]));
            assert!(!sized_in(loose, &[S::W(L::Fraction(1.)), S::H(L::Fraction(1.))]));
            assert!(sized_in(loose, &[S::W(L::Px(300.)), S::H(L::Px(200.))]));
        }

        #[test]
        fn filling_a_sized_box_is_sized() {
            assert!(sized_in(COLUMN, &[S::W(L::Fraction(1.)), S::H(L::Fraction(1.))]));
            // The last width counts: `h-auto` after `size-full` fits the content.
            let fit = [S::W(L::Fraction(1.)), S::H(L::Fraction(1.)), S::H(L::Auto)];
            assert!(!sized_in(COLUMN, &fit));
        }

        #[test]
        fn a_block_box_sizes_no_grower() {
            let block = Around { flow: Flow::Block, ..COLUMN };
            assert!(!sized_in(block, &[S::Grow(1.), S::MinH(L::Px(0.))]));
        }
    }

    fn keys(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), gpui::size(px(w), px(h)))
    }

    #[test]
    fn revealing_a_node_scrolls_the_least_it_takes() {
        let viewport = rect(0., 100., 400., 500.);
        // Already in view: no scrolling.
        assert_eq!(reveal_delta(rect(0., 200., 400., 50.), viewport), None);
        // Above: up until its top is at the top.
        assert_eq!(reveal_delta(rect(0., 40., 400., 50.), viewport), Some(px(-60.)));
        // Below: down until its bottom is at the bottom.
        assert_eq!(reveal_delta(rect(0., 580., 400., 50.), viewport), Some(px(30.)));
        // Taller than the viewport: its top, from either side.
        assert_eq!(reveal_delta(rect(0., 300., 400., 900.), viewport), Some(px(200.)));
        assert_eq!(reveal_delta(rect(0., -50., 400., 900.), viewport), Some(px(-150.)));
    }

    #[test]
    fn the_smallest_target_under_the_pointer_takes_the_drop() {
        let plugin = SharedString::from("p");
        let mover = |view_id| Mover { view_id, view: WeakEntity::new_invalid(), plugin: &plugin };
        let pane = rect(0., 0., 400., 800.);
        let row = rect(0., 100., 400., 30.);
        let at = point(px(50.), px(105.));
        let row_first = [(2, "row", row), (1, "pane", pane)];
        for order in [row_first, [row_first[1], row_first[0]]] {
            let mut state = DropState::default();
            for (view, action, bounds) in order {
                let accepts = Some((action, Some(t::Axis::Vertical)));
                state.track(mover(view), accepts, None, bounds, at);
            }
            let owner = state.owner.as_ref().expect("an owner");
            assert_eq!(
                (owner.view_id, owner.action.as_str(), owner.edge),
                (2, "row", t::DropEdge::Top)
            );
        }
        // A target that doesn't take the drag (a row that takes only
        // references, under a project drag) leaves it to the one around it.
        let mut state = DropState::default();
        state.track(mover(1), Some(("group", None)), None, pane, at);
        state.track(mover(2), None, None, row, at);
        assert_eq!(state.owner.as_ref().map(|o| o.view_id), Some(1));
        // A reference keeps what it is, for the plugin that shows it.
        let mut dragging = DropState::default();
        dragging.track(mover(1), Some(("group", None)), Some("thread:a".into()), pane, at);
        let owner = dragging.owner.as_ref().expect("an owner");
        assert_eq!((owner.plugin.as_ref(), owner.reference.as_deref()), ("p", Some("thread:a")));
        // The pointer moved off every target: no owner.
        state.track(mover(1), Some(("group", None)), None, pane, point(px(900.), px(5.)));
        assert!(state.owner.is_none());
    }

    #[test]
    fn list_items_split_in_halves_along_their_axis() {
        let row = rect(0., 100., 400., 30.);
        assert_eq!(list_edge(row, point(px(390.), px(114.)), t::Axis::Vertical), t::DropEdge::Top);
        assert_eq!(list_edge(row, point(px(5.), px(116.)), t::Axis::Vertical), t::DropEdge::Bottom);
        assert_eq!(
            list_edge(row, point(px(150.), px(101.)), t::Axis::Horizontal),
            t::DropEdge::Left
        );
        assert_eq!(
            list_edge(row, point(px(250.), px(129.)), t::Axis::Horizontal),
            t::DropEdge::Right
        );
    }

    fn node(kind: t::NodeKind, id: Option<&str>, on: Vec<t::Handler>) -> t::Node {
        t::Node {
            kind,
            id: id.map(str::to_owned),
            style: Vec::new(),
            hover: Vec::new(),
            children: Vec::new(),
            on,
            tooltip: None,
        }
    }

    #[test]
    fn a_tree_prepares_ids_text_and_markdown_once() {
        assert!(matches!(Tree::new(Vec::new()), Ok(None)));
        let text = t::NodeKind::Text(t::TextSpec { content: "Hello".into(), selectable: false });
        let link = t::Handler { event: t::EventKind::Link, action: "open:".into() };
        let tree = Tree::new(vec![
            node(text, Some("greeting"), Vec::new()),
            node(t::NodeKind::Markdown("**hi**".into()), None, vec![link]),
            node(t::NodeKind::Container, None, Vec::new()),
        ])
        .ok()
        .flatten()
        .expect("a tree");
        assert_eq!(tree.root(), 2);
        assert_eq!(tree.prepared[0].id.as_ref().map(|id| id.as_ref()), Some("greeting"));
        assert!(matches!(&tree.prepared[0].content, Content::Text(t) if t.as_ref() == "Hello"));
        assert!(matches!(tree.prepared[1].content, Content::Markdown(_)));
        assert!(
            tree.prepared[2].id.is_none() && matches!(tree.prepared[2].content, Content::Nothing)
        );
    }

    /// A box around one piece of text (a tool's output) gives the text its
    /// padding, so a drag from its margin selects; nothing else does.
    #[test]
    fn a_padded_box_around_text_gives_the_text_its_padding() {
        use gpui::{Edges, px};
        let text = || {
            let spec = t::TextSpec { content: "out".into(), selectable: true };
            node(t::NodeKind::Text(spec), None, Vec::new())
        };
        let boxed = |style: Vec<t::Style>, children: Vec<u32>| t::Node {
            style,
            children,
            ..node(t::NodeKind::Container, None, Vec::new())
        };
        let moved = |nodes: Vec<t::Node>, pressable: bool| {
            let tree = Tree::new(nodes).ok().flatten().expect("a tree");
            moved_padding(&tree, &tree.nodes[tree.root()], pressable)
        };
        let s = t::Style::Px(12.);
        let block = vec![t::Style::P(4.), s.clone(), t::Style::Pb(9.)];
        let want = Edges { top: px(4.), right: px(12.), bottom: px(9.), left: px(12.) };
        assert_eq!(
            moved(vec![text(), boxed(block, vec![0])], false),
            Some(want.map(|&v| v.into()))
        );
        assert_eq!(moved(vec![text(), boxed(vec![s.clone()], vec![0])], true), None, "a button");
        assert_eq!(moved(vec![text(), boxed(vec![], vec![0])], false), None, "no padding");
        let scrolls = vec![s.clone(), t::Style::ScrollY];
        assert_eq!(moved(vec![text(), boxed(scrolls, vec![0])], false), None, "it scrolls");
        let two = boxed(vec![s.clone()], vec![0, 1]);
        assert_eq!(moved(vec![text(), text(), two], false), None, "two children");
        let tag = t::Node { style: vec![t::Style::Bg(t::Color::Token("accent".into()))], ..text() };
        assert_eq!(moved(vec![tag, boxed(vec![s.clone()], vec![0])], false), None, "a fill");
        let click = t::Handler { event: t::EventKind::Click, action: "open".into() };
        let link = t::Node { on: vec![click], ..text() };
        assert_eq!(moved(vec![link, boxed(vec![s.clone()], vec![0])], false), None, "clickable");
        let hover = t::Node { hover: vec![t::Style::P(2.)], ..boxed(vec![s.clone()], vec![0]) };
        assert_eq!(moved(vec![text(), hover], false), None, "hover styles");
        let inner = boxed(vec![], vec![0]);
        assert_eq!(moved(vec![text(), inner, boxed(vec![s], vec![1])], false), None, "not text");
    }

    #[test]
    fn nodes_that_arent_a_tree_are_refused() {
        let parent = |children: Vec<u32>| t::Node {
            children,
            ..node(t::NodeKind::Container, None, Vec::new())
        };
        let leaf = || node(t::NodeKind::Container, None, Vec::new());
        assert!(Tree::new(vec![leaf(), leaf(), parent(vec![0, 1])]).is_ok());
        // A child listed after its parent is fine, as long as the root is last.
        assert!(Tree::new(vec![parent(vec![1]), leaf(), parent(vec![0])]).is_ok());
        let refused = |nodes| Tree::new(nodes).err().unwrap_or_default();
        assert!(refused(vec![leaf(), parent(vec![0, 7])]).contains("child 7"));
        assert!(refused(vec![parent(vec![1]), parent(vec![0])]).contains("twice"), "a cycle");
        assert!(refused(vec![leaf(), parent(vec![0, 0])]).contains("twice"), "a shared child");
        let chain: Vec<t::Node> = (0..MAX_TREE_DEPTH as u32 + 1)
            .map(|ix| if ix == 0 { leaf() } else { parent(vec![ix - 1]) })
            .collect();
        assert!(refused(chain).contains("deep"));
    }

    #[test]
    fn a_drag_card_is_its_panes_shape_scaled_down() {
        // A wide pane: as wide as the card gets, its shape kept.
        assert_eq!(card_size(1200., 600.), (240., 120.));
        // A tall one: as tall as it gets, but never too narrow for a title.
        assert_eq!(card_size(400., 1000.), (120., 160.));
        // Small already: as it is. Unknown: a default shape.
        assert_eq!(card_size(200., 100.), (200., 100.));
        assert_eq!(card_size(0., 0.), (240., 120.));
        assert_eq!(card_size(f32::NAN, 10.), (240., 120.));
    }

    #[test]
    fn a_drop_target_refuses_a_drag_that_started_inside_it() {
        let on = |event, action: &str| vec![t::Handler { event, action: action.into() }];
        let with =
            |children: Vec<u32>, on| t::Node { children, ..node(t::NodeKind::Container, None, on) };
        // Two panes, each a drop target holding a header whose name drags it.
        let tree = Rc::new(
            Tree::new(vec![
                node(t::NodeKind::Container, None, on(t::EventKind::Drag, "pane:1")),
                with(vec![0], on(t::EventKind::Drop, "tile-drop:1")),
                node(t::NodeKind::Container, None, on(t::EventKind::Drag, "pane:2")),
                with(vec![2], on(t::EventKind::Drop, "tile-drop:2")),
                with(vec![1, 3], Vec::new()),
            ])
            .ok()
            .flatten()
            .expect("a tree"),
        );
        let at = |ix| NodeAt { tree: tree.clone(), ix };
        let target = |ix| DropTargets {
            computer: None,
            mount: None,
            plugin: "layouts".into(),
            node: at(ix),
            own: Some((0, None)),
            reference: None,
        };
        let drag = |plugin: &str, ix| NodeDrag {
            from: None,
            plugin: plugin.to_owned().into(),
            node: at(ix),
            handler: 0,
            alive: Rc::new(()),
        };
        // Pane 1 dragged over itself: nothing to show; over pane 2: it moves there.
        assert!(target(1).action_for(&drag("layouts", 0)).is_none());
        assert_eq!(
            target(3).action_for(&drag("layouts", 0)).map(|(a, _, _)| a),
            Some("tile-drop:2")
        );
        // A drag that started on the target node itself (a tab over itself).
        assert!(target(0).action_for(&drag("layouts", 0)).is_none());
    }

    #[test]
    fn remote_drags_stay_on_their_computer() {
        use t::EventKind as E;
        const B: &str = "0123456789abcdef";
        const C: &str = "abcdef0123456789";
        let root = node(
            t::NodeKind::Container,
            None,
            vec![
                t::Handler { event: E::Drop, action: "own-drop".into() },
                t::Handler { event: E::DropReference, action: "reference-drop".into() },
            ],
        );
        let tree = Rc::new(
            Tree::new(vec![
                node(
                    t::NodeKind::Container,
                    None,
                    vec![t::Handler { event: E::Drag, action: "row".into() }],
                ),
                node(
                    t::NodeKind::Container,
                    None,
                    vec![t::Handler { event: E::DragReference, action: "file:/site/a.rs".into() }],
                ),
                t::Node { children: vec![0, 1], ..root },
            ])
            .unwrap()
            .unwrap(),
        );
        let source = Rc::new(panels::DragSource::test_source(B, 1));
        let drag = |ix, from: Option<Rc<panels::DragSource>>| NodeDrag {
            plugin: from
                .as_ref()
                .map_or_else(|| "p".into(), |from| remote_drag_owner(&from.server, "p")),
            node: NodeAt { tree: tree.clone(), ix },
            handler: 0,
            alive: Rc::new(()),
            from,
        };
        let target = |computer: Option<&str>, mount| DropTargets {
            plugin: computer.map_or_else(|| "p".into(), |server| remote_drag_owner(server, "p")),
            computer: computer.map(str::to_owned),
            mount,
            node: NodeAt { tree: tree.clone(), ix: 2 },
            own: Some((0, Some(t::Axis::Vertical))),
            reference: Some((1, None)),
        };

        let own = drag(0, Some(source.clone()));
        assert!(target(Some(B), Some(1)).action_for(&own).is_none(), "source's own subtree");
        assert!(
            target(Some(B), Some(2)).action_for(&own).is_some(),
            "same row key in another mount"
        );
        assert!(target(None, None).action_for(&own).is_none());
        assert!(target(Some(C), Some(3)).action_for(&own).is_none());

        let reference = drag(1, Some(source));
        let local = target(None, None);
        assert!(matches!(local.action_for(&reference), Some(("reference-drop", None, payload))
            if payload == "remote:0123456789abcdef:file:/site/a.rs"));
        assert!(matches!(target(Some(B), Some(2)).action_for(&reference), Some((_, _, payload))
            if payload == "file:/site/a.rs"));
        assert!(target(Some(C), Some(3)).action_for(&reference).is_none());
        assert!(target(Some(B), Some(2)).action_for(&drag(1, None)).is_none());
    }

    #[test]
    fn a_split_on_an_older_computer_keeps_no_optimistic_sizes() {
        use crate::computers::{Remotes, ServerInfo, ServerState};

        let app = registry::tests::bare_app();
        app.update(|cx| {
            let server = "0123456789abcdef";
            let mut remotes = Remotes::default();
            remotes.mirror.set_servers(vec![ServerInfo {
                id: server.into(),
                name: "Demo host".into(),
                initials: None,
                state: ServerState::Connected,
                device_id: None,
            }]);
            cx.set_global(remotes);
            let reference = panels::RemoteRef::new(server, "panel:p/a", Default::default());
            let view = cx.new(|cx| {
                PluginView::new_remote(&reference, None, Mount::top("pane", String::new()), cx)
            });
            let mount = view.read(cx).remote.as_ref().unwrap().mount;
            for (events, generation) in [(false, 1), (true, 2)] {
                panels::apply(
                    server,
                    panels::Drained {
                        access: Some(panels::Access::Granted),
                        trees: vec![panels::Tree {
                            view: mount,
                            generation,
                            events,
                            plugin: "p".into(),
                            nodes: vec![],
                            inputs: HashMap::new(),
                            resets: Vec::new(),
                        }],
                        ..Default::default()
                    },
                    cx,
                );
                view.update(cx, |view, cx| {
                    assert!(view.refresh_remote(cx));
                    assert!(!view.remote_inert(cx));
                    view.fire(t::UiEvent::SplitResized(("split".into(), vec![0.25, 0.75])), cx);
                    assert_eq!(view.remote.as_ref().unwrap().splits.contains_key("split"), events);
                });
            }
        });
    }

    #[test]
    fn mention_drags_only_land_on_mention_targets() {
        use t::EventKind as E;
        let node_with = |event, action: &str| {
            node(t::NodeKind::Container, None, vec![t::Handler { event, action: action.into() }])
        };
        let tree = Rc::new(
            Tree::new(vec![
                node_with(E::DragReference, "mention:bookmark:abc"),
                node_with(E::DropReference, "\0mention:insert"),
                node_with(E::DropReference, "open"),
                node_with(E::DragReference, "file:/readme"),
                t::Node {
                    children: vec![0, 1, 2, 3],
                    ..node(t::NodeKind::Container, None, vec![])
                },
            ])
            .unwrap()
            .unwrap(),
        );
        let at = |ix| NodeAt { tree: tree.clone(), ix };
        let drag = |ix| NodeDrag {
            from: None,
            plugin: "bookmarks".into(),
            node: at(ix),
            handler: 0,
            alive: Rc::new(()),
        };
        let composer = DropTargets {
            computer: None,
            mount: None,
            plugin: "composer".into(),
            node: at(1),
            own: None,
            reference: Some((0, None)),
        };
        let pane = DropTargets {
            computer: None,
            mount: None,
            plugin: "layouts".into(),
            node: at(2),
            own: None,
            reference: Some((0, None)),
        };
        assert_eq!(composer.action_for(&drag(0)).map(|(a, _, _)| a), Some("\0mention:insert"));
        assert!(pane.action_for(&drag(0)).is_none());
        assert!(composer.action_for(&drag(3)).is_none());
        assert_eq!(pane.action_for(&drag(3)).map(|(a, _, _)| a), Some("open"));
    }

    fn changes(old: &str, new: &str) -> (Vec<usize>, Option<(std::ops::Range<usize>, usize)>) {
        let c = list_changes(&keys(old), &keys(new), false);
        (c.remeasure, c.splice)
    }

    /// [`changes`] for a list that follows its tail.
    fn changes_up(old: &str, new: &str) -> (Vec<usize>, Option<(std::ops::Range<usize>, usize)>) {
        let c = list_changes(&keys(old), &keys(new), true);
        (c.remeasure, c.splice)
    }

    #[test]
    fn a_list_sharing_no_row_at_either_end_is_replaced() {
        // Typing in a filter: the scroll goes back to the top.
        assert_eq!(changes("a b c d", "m1 m2"), (vec![], Some((0..4, 2))));
        assert_eq!(changes("", "a b"), (vec![], Some((0..0, 2))));
    }

    #[test]
    fn rows_changed_in_place_are_remeasured_not_spliced() {
        // A tool row far up stops spinning and a message arrives: the rows in
        // between are left alone, so the scroll anchor among them stays put.
        assert_eq!(
            changes("a t~r b c last end", "a t~i b c last msg end"),
            (vec![1], Some((5..5, 1)))
        );
        // Changes in place only: nothing spliced.
        assert_eq!(changes("a b c", "a B C"), (vec![1, 2], None));
        // Rows removed from the middle.
        assert_eq!(changes("a b c d", "a d"), (vec![], Some((1..3, 0))));
        // Rows added at the end.
        assert_eq!(changes("a end", "a b c end"), (vec![], Some((1..1, 2))));
        // Nothing changed.
        assert_eq!(changes("a b", "a b"), (vec![], None));
    }

    #[test]
    fn in_a_list_that_grows_up_rows_changed_at_the_start_go_in_above_the_first_kept() {
        // Earlier rows loaded above a tool group they extend: the group's
        // row is remeasured where it is, the new rows go in above it, so a
        // view at the top stays on it.
        assert_eq!(changes_up("g1 a b end", "n1 n2 g1+ a b end"), (vec![0], Some((0..0, 2))));
        // Plain earlier rows.
        assert_eq!(changes_up("a b end", "n1 n2 a b end"), (vec![], Some((0..0, 2))));
        // The oldest rows trimmed, the first one kept changed.
        assert_eq!(changes_up("a b c d", "c+ d"), (vec![2], Some((0..2, 0))));
        // As many rows, changed in place.
        assert_eq!(changes_up("x y a", "X Y a"), (vec![0, 1], None));
    }

    #[test]
    fn in_other_lists_rows_changed_at_the_start_go_in_after_the_changed_one() {
        // A folder at the top of a tree expanded: its children go in below it.
        assert_eq!(changes("a b c", "a+ a1 a2 b c"), (vec![0], Some((1..1, 2))));
    }

    /// Slots by id, each with its views' names and when each was shown.
    fn slots_of(
        slots: &[(&str, &[(&'static str, Instant)])],
    ) -> HashMap<String, Vec<Slot<&'static str>>> {
        (slots.iter())
            .map(|(id, views)| {
                let views = views.iter().map(|&(view, seen)| Slot { view, seen }).collect();
                ((*id).to_owned(), views)
            })
            .collect()
    }

    fn names(slots: &HashMap<String, Vec<Slot<&'static str>>>) -> Vec<&'static str> {
        let mut names: Vec<_> = slots.values().flatten().map(|slot| slot.view).collect();
        names.sort_unstable();
        names
    }

    /// A view shown until now stays however long ago it was last noted
    /// (a workspace hidden while the window drew nothing); one nothing
    /// shows goes after [`KEEP_UNSHOWN`], not before.
    #[test]
    fn slots_shown_until_now_stay_and_the_others_go_in_time() {
        let t0 = Instant::now();
        let later = t0 + KEEP_UNSHOWN + Duration::from_secs(3600);
        let mut slots =
            slots_of(&[("pane-1", &[("thread a", t0)]), ("pane-2", &[("thread b", t0)])]);
        prune_slots_shown(&mut slots, |v| *v == "thread a", later);
        assert_eq!(names(&slots), ["thread a"], "thread b wasn't shown for an hour");

        let mut slots = slots_of(&[("pane-2", &[("thread b", t0)])]);
        prune_slots_shown(&mut slots, |_| false, t0 + KEEP_UNSHOWN - Duration::from_secs(1));
        assert_eq!(names(&slots), ["thread b"], "not gone before its time");
    }

    /// A pane's header goes with its pane: kept while the pane is (off
    /// screen too), dropped with it. Only the header shown last stays.
    #[test]
    fn a_panes_header_stays_with_its_pane() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(5);
        let later = t0 + KEEP_UNSHOWN + Duration::from_secs(10);
        let mut slots = slots_of(&[
            ("pane-1", &[("thread a", t0)]),
            ("pane-1/header", &[("header a (old)", t0), ("header a", t1)]),
            ("pane-2", &[("thread b", t0)]),
            ("pane-2/header", &[("header b", t1)]),
        ]);
        prune_slots_shown(&mut slots, |v| *v == "thread a", later);
        assert_eq!(names(&slots), ["header a", "thread a"]);
        // Still there a minute later, as long as its pane is.
        prune_slots_shown(&mut slots, |v| *v == "thread a", later + KEEP_UNSHOWN * 2);
        assert_eq!(names(&slots), ["header a", "thread a"]);
    }

    fn test_list_entry(base: usize, keys: Vec<String>) -> ListEntry {
        ListEntry {
            state: ListState::new(keys.len(), ListAlignment::Top, px(800.)),
            keys,
            cache: HashMap::new(),
            base,
            drawn: true,
            drawn_rows: None,
            restore: None,
            fonts_at: 0,
            seen: None,
            bottom: Rc::default(),
            fill: None,
        }
    }

    fn markdown_tree(text: String) -> Rc<Tree> {
        let node = t::Node {
            id: None,
            kind: t::NodeKind::Markdown(text),
            style: Vec::new(),
            hover: Vec::new(),
            children: Vec::new(),
            on: Vec::new(),
            tooltip: None,
        };
        Rc::new(Tree::new(vec![node]).unwrap().unwrap())
    }

    #[test]
    fn local_list_evicts_offscreen_rows_and_bounds_retention() {
        const TOTAL_ROWS: usize = 200;
        const VISIBLE: usize = 10;
        const ROW_BYTES: usize = 4 * 1024;
        let keys: Vec<String> = (0..TOTAL_ROWS).map(|i| format!("row-{i}")).collect();
        let mut entry = test_list_entry(LIST_KEY_STRIDE, keys);
        let mut sel = SelectionState::default();

        for start in (0..TOTAL_ROWS).step_by(VISIBLE) {
            let end = (start + VISIBLE).min(TOTAL_ROWS);
            for row in start..end {
                let key = entry.keys[row].clone();
                let payload = "x".repeat(ROW_BYTES);
                entry.cache.entry(key).or_insert_with(|| markdown_tree(payload.clone()));
                sel.texts.insert((entry.base + row + 1, 0), SharedString::from(payload));
                entry.note_drawn_row(row);
            }
            let (first, last) = entry.drawn_rows.take().unwrap();
            entry.evict_offscreen(first, last, LOCAL_ROW_SLACK, &mut sel);
        }

        let max_kept = VISIBLE + LOCAL_ROW_SLACK;
        assert!(entry.cache.len() <= max_kept, "cache len {}", entry.cache.len());
        assert!(sel.texts.len() <= max_kept, "texts len {}", sel.texts.len());
        let retained_bytes: usize = sel.texts.values().map(|s| s.len()).sum();
        assert!(retained_bytes <= max_kept * ROW_BYTES);
        assert!(retained_bytes < TOTAL_ROWS * ROW_BYTES / 2);
    }

    #[test]
    fn switching_threads_bounds_cache_and_selection_retention() {
        const THREADS: usize = 10;
        const REPLY_BYTES: usize = 512 * 1024;

        // Path A: per-thread lists dropped when the pane moves to another thread.
        let mut lists: HashMap<String, ListEntry> = HashMap::new();
        let mut sel = SelectionState::default();
        for t in 0..THREADS {
            for list in lists.values_mut() {
                list.drawn = false;
            }
            let id = format!("transcript-{t}");
            let base = (t + 1) * LIST_KEY_STRIDE;
            let mut entry = test_list_entry(base, vec![format!("msg-{t}")]);
            let payload = "m".repeat(REPLY_BYTES);
            entry.cache.insert(format!("msg-{t}"), markdown_tree(payload.clone()));
            sel.texts.insert((base + 1, 0), SharedString::from(payload));
            lists.insert(id, entry);
            forget_undrawn_lists(&mut lists, &mut sel);
        }
        assert_eq!(lists.len(), 1);
        assert_eq!(sel.texts.len(), 1);
        let retained_a: usize = sel.texts.values().map(|s| s.len()).sum();
        assert_eq!(retained_a, REPLY_BYTES);

        // Path B: one list whose keys completely switch via `sync_keys`.
        let mut entry = test_list_entry(LIST_KEY_STRIDE, Vec::new());
        let mut sel_b = SelectionState::default();
        for t in 0..THREADS {
            let key = format!("thread-{t}-msg-0");
            entry.sync_keys(std::slice::from_ref(&key), false, &mut sel_b);
            let payload = "r".repeat(REPLY_BYTES);
            entry.cache.insert(key, markdown_tree(payload.clone()));
            sel_b.texts.insert((entry.base + 1, 0), SharedString::from(payload));
        }
        assert_eq!(entry.cache.len(), 1);
        assert_eq!(sel_b.texts.len(), 1);
        let retained_b: usize = sel_b.texts.values().map(|s| s.len()).sum();
        assert_eq!(retained_b, REPLY_BYTES);
    }

    #[test]
    fn sync_keys_shrink_prunes_removed_tail_rows_and_tables() {
        let keys: Vec<String> = (0..5).map(|i| format!("row-{i}")).collect();
        let mut entry = test_list_entry(LIST_KEY_STRIDE, keys);
        let mut sel = SelectionState::default();
        for row in 0..5 {
            entry.cache.insert(format!("row-{row}"), markdown_tree(format!("body-{row}")));
            sel.texts.insert((entry.base + row + 1, 0), SharedString::from(format!("body-{row}")));
            sel.tables.insert(
                (entry.base + row + 1, 0),
                (row as u64, crate::ui::markdown::TableSort { column: 0, descending: false }),
            );
        }
        sel.copy_open = Some(((entry.base + 5, 0), 4));

        // Shrink from 5 rows to 2 rows while keeping the prefix.
        let kept = vec!["row-0".to_owned(), "row-1".to_owned()];
        entry.sync_keys(&kept, false, &mut sel);

        assert_eq!(entry.cache.len(), 2);
        assert_eq!(sel.texts.len(), 2);
        assert_eq!(sel.tables.len(), 2);
        assert!(sel.tables.contains_key(&(entry.base + 1, 0)));
        assert!(sel.tables.contains_key(&(entry.base + 2, 0)));
        assert!(!sel.tables.contains_key(&(entry.base + 3, 0)));
        assert_eq!(sel.copy_open, None);
    }
}
