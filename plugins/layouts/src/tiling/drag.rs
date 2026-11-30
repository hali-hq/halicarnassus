//! Dragging a pane by its header, or a tab out of its strip, as you'd drag a
//! window: a small window card follows the pointer (`drag-cards`), and as it
//! goes over the panes they make room, showing the layout a drop would leave
//! with what's dragged in its new place under glass.
//!
//! The host follows the drag (`watch-drags`) and says which pane, and which
//! edge of it, the pointer is over. Those are invisible drop zones laid out
//! like the panes as they'd be without what's dragged: they don't move while
//! the panes under them make room, so the preview can't flicker between two
//! layouts as the pane it shows slides under the pointer.
//!
//! - **A pane** lifts out of the layout (its neighbours take its space), and
//!   either splits beside another pane or joins its header/centre as a tab (or
//!   tabs, if it already had several). Over all the zones, where it was, is its
//!   home zone: there nothing has moved yet, and a drop leaves it where it is.
//!   A drag starts there, so grabbing a header moves nothing until the pointer
//!   goes somewhere else.
//! - **A tab** splits out into a pane of its own beside the pane it's over
//!   (its own pane too), or joins the pane whose centre it's over as a tab.
//!   Over its own pane's centre, or a tab strip, nothing moves: a strip
//!   shows where in it the tab would go, its own or another pane's. Its own
//!   strip is its home zone, so it doesn't count as the top of its pane.

use super::*;

/// What the host sends when a followed drag starts, changes target or ends.
pub const DRAG_WATCH: &str = "tile-drag";

/// The `drag` actions it follows: a pane's header, a tab.
pub const DRAG_PREFIXES: [&str; 2] = ["pane:", "tab:"];

/// What the host sends when a reference dragged in from elsewhere comes
/// over a tab strip or header, moves or goes (`watch-reference-drops`).
pub const REF_HOVER: &str = "tile-ref-hover";

/// The drop targets that show what a dragged reference would become: a
/// tab (a strip or header), or a pane (the rest of one, where the panes
/// make room for it).
pub const REF_DRAWN: [&str; 2] = ["tab-strip", "tile-drop"];

/// How far under a pane's header a thread dragged in still becomes a tab
/// (px): the top of the pane's body splits it, and a split's new pane puts
/// its header right where this one was, so aiming for the header a little
/// short shouldn't split.
const HEADER_SLACK: f32 = 24.;

/// What a pane's node id starts with: as a pane is dragged, the others glide
/// to make room (`host::glide_nodes`). Then the workspace's id and the
/// pane's, as pane ids are only a workspace's own.
pub const GLIDE_PREFIX: &str = "tile-pane-";

/// The zone over where a dragged pane was, or a dragged tab's strip (see
/// the module docs).
const HOME_DROP: &str = "tile-drop-home";

/// The drop targets that show where a drag lands themselves, by drawing
/// the panes as it would leave them: the host draws no highlight over them.
/// Others (a workspace's "+") keep theirs.
pub const DRAG_DRAWN: [&str; 3] = ["tile-drop", "tab-strip", HOME_DROP];

/// What's dragged, and where it would land if dropped now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MouseDrag {
    pub(super) source: Source,
    pub(super) over: Over,
}

/// What's dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Source {
    /// A pane, by its header.
    Pane(u32),
    /// Tab `ix` of a pane, by itself.
    Tab(u32, usize),
    /// Something dragged in from elsewhere (a thread from the sidebar):
    /// `Tiling::ref_hover` says what.
    Reference,
}

/// A reference dragged in from elsewhere, over one of our panes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RefHover {
    pub(super) reference: String,
    pub(super) over: RefOver,
}

/// Where on a pane a reference dragged in is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RefOver {
    /// Its tab strip, header or centre: it would become a tab.
    Strip(u32),
    /// One of its edges: a pane of its own beside it.
    Pane(u32, DropEdge),
}

impl RefHover {
    /// What the host says is dragged over which of our targets
    /// (`hovered_reference`), if it's one of the panes'.
    pub(super) fn from_host(hover: ReferenceHover) -> Option<Self> {
        let pane = |prefix: &str| hover.over.strip_prefix(prefix)?.parse().ok();
        // A pane's centre takes it as a tab, as its header does: only its
        // edges split it.
        let over = match (pane("tab-strip:"), hover.edge) {
            (Some(id), _) => RefOver::Strip(id),
            (None, DropEdge::Center) => RefOver::Strip(pane("tile-drop:")?),
            (None, edge) => RefOver::Pane(pane("tile-drop:")?, edge),
        };
        Some(RefHover { reference: hover.reference, over })
    }
}

/// Where what's dragged would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Over {
    /// Where it is: nothing moves.
    Home,
    /// Beside a pane (or on its header/centre: joins it as tab(s)).
    Pane(u32, DropEdge),
    /// Nowhere: over none of the zones (a workspace's tab, say). A pane is
    /// lifted out until it's over one again.
    Nothing,
}

/// The tree a drag shows: the panes as a drop would leave them, and the pane
/// under glass (none while a pane is over nothing: then it's only lifted out).
pub(super) struct Dragged {
    pub(super) tree: Tile,
    pub(super) glass: Option<u32>,
}

/// The split a drop on `edge` makes: its axis, and whether the dropped pane
/// goes first. None for the centre.
pub(super) fn split_of(edge: DropEdge) -> Option<(Axis, bool)> {
    match edge {
        DropEdge::Center => None,
        DropEdge::Left => Some((Axis::Horizontal, true)),
        DropEdge::Right => Some((Axis::Horizontal, false)),
        DropEdge::Top => Some((Axis::Vertical, true)),
        DropEdge::Bottom => Some((Axis::Vertical, false)),
    }
}

/// `reference` dropped on pane `target`'s `edge`, in `tree`: a pane of its
/// own beside it. Returns that pane, or none for the centre (a tab, see
/// [`Tiling::put_dropped`]) or a pane that's gone.
pub(super) fn put_reference(
    tree: &mut Tile,
    next_id: &mut u32,
    reference: &str,
    target: u32,
    edge: DropEdge,
) -> Option<u32> {
    let (axis, before) = split_of(edge)?;
    tree.pane(target)?;
    let new = Pane::new(*next_id, reference);
    *next_id += 1;
    let id = new.id;
    tree.insert(target, new, axis, before, next_id).then_some(id)
}

/// Merge pane `source` into pane `target` as tab(s), removing `source` from
/// `tree` (its neighbours fill its space). All of `source`'s tabs move over in
/// strip order, with its shown tab brought to the front. Returns whether
/// anything moved (false for the sidebar, the same pane, or a missing pane).
pub(super) fn merge_pane_into(tree: &mut Tile, source: u32, target: u32) -> bool {
    if source == target {
        return false;
    }
    let valid = tree.pane(source).is_some_and(|p| !p.holds_sidebar())
        && tree.pane(target).is_some_and(|p| !p.holds_sidebar());
    if !valid {
        return false;
    }
    let Some(moved) = tree.take(source) else {
        return false;
    };
    let Some(to) = tree.pane_mut(target) else {
        return false;
    };
    let (tabs, shown_ix) = moved.into_tabs();
    let base = to.tab_count();
    for (offset, tab) in tabs.into_iter().enumerate() {
        to.insert_tab(base + offset, tab, offset == shown_ix);
    }
    true
}

/// Tab `ix` of pane `from` dropped on pane `target`'s `edge`, in `tree`: a
/// pane of its own beside it, or (the centre) the target's shown tab.
/// Returns the pane it's in now, or none if nothing moved (its own pane's
/// centre, its pane's last tab, a pane that's gone).
pub(super) fn move_tab_out(
    tree: &mut Tile,
    next_id: &mut u32,
    (from, ix): (u32, usize),
    target: u32,
    edge: DropEdge,
) -> Option<u32> {
    let split = split_of(edge);
    // The sidebar shows nothing else, so it takes no tab.
    if tree.pane(target).is_none_or(|p| split.is_none() && (target == from || p.show == SIDEBAR)) {
        return None;
    }
    let pane = tree.pane_mut(from).filter(|p| p.tab_count() > 1)?;
    let tab = pane.tab_at(ix)?;
    pane.close_tab(ix);
    match split {
        Some((axis, before)) => {
            let mut new = Pane::new(*next_id, "");
            *next_id += 1;
            new.put_shown(tab);
            let id = new.id;
            tree.insert(target, new, axis, before, next_id).then_some(id)
        }
        None => {
            let to = tree.pane_mut(target)?;
            to.insert_tab(to.tab_count(), tab, true);
            Some(target)
        }
    }
}

impl Tiling {
    /// The host says where the drag it follows is now (`host::current_drag`),
    /// or that it ended. Returns whether what's drawn changes.
    pub(super) fn follow_drag(&mut self, state: Option<DragState>) -> bool {
        // A drag with ⌘P's ghost up: the mouse wins, as it does over a divider.
        if state.is_some() && self.drag.is_none() {
            self.drop_ghost();
        }
        let next = state.and_then(|state| self.mouse_drag(&state));
        std::mem::replace(&mut self.drag, next) != next
    }

    /// A reference dragged in from elsewhere came over one of our panes,
    /// moved, or went (`hover`, from `host::hovered_reference`).
    pub(super) fn follow_reference(&mut self, hover: Option<RefHover>) {
        if hover.is_some() && self.ref_hover.is_none() {
            self.drop_ghost();
        }
        self.ref_hover = hover;
    }

    /// The drag the panes show: a pane or tab of ours, or a reference
    /// dragged in over the body of a pane.
    pub(super) fn shown_drag(&self) -> Option<MouseDrag> {
        self.drag.or_else(|| match self.ref_hover.as_ref()?.over {
            RefOver::Pane(target, edge) => {
                Some(MouseDrag { source: Source::Reference, over: Over::Pane(target, edge) })
            }
            RefOver::Strip(_) => None,
        })
    }

    /// `state` as a drag in this tree, if it's one that can move anything:
    /// a pane that isn't the sidebar (it moves by keys) or the only one; a
    /// tab of a pane that has several.
    pub(super) fn mouse_drag(&self, state: &DragState) -> Option<MouseDrag> {
        let source = if let Some(pane) = state.payload.strip_prefix("pane:") {
            let pane = pane.parse().ok()?;
            if self.root.pane(pane).is_none_or(|p| p.show == SIDEBAR) {
                return None;
            }
            self.lifted(pane)?;
            Source::Pane(pane)
        } else {
            let (pane, ix) = pane_and_tab(&state.payload, "tab:")?;
            self.root.pane(pane).filter(|p| ix < p.tab_count() && p.tab_count() > 1)?;
            Source::Tab(pane, ix)
        };
        let target = state.over.as_ref().and_then(|(action, edge)| {
            if let Some(target) = action.strip_prefix("tile-drop:") {
                Some((target.parse().ok()?, *edge))
            } else {
                let target: u32 = action.strip_prefix("tab-strip:")?.parse().ok()?;
                Some((target, DropEdge::Center))
            }
        });
        let home = state.over.as_ref().is_some_and(|(action, _)| action == HOME_DROP);
        let over = match (source, target) {
            _ if home => Over::Home,
            (Source::Pane(pane), Some((target, _))) if target == pane => Over::Nothing,
            (Source::Tab(pane, _), Some((target, DropEdge::Center))) if target == pane => {
                Over::Home
            }
            (_, Some((target, edge))) => Over::Pane(target, edge),
            // A tab over a strip, or nothing: where it is.
            (Source::Tab(..) | Source::Reference, None) => Over::Home,
            // A pane over another target of ours (a workspace's tab): out
            // of this layout.
            (Source::Pane(_), None) if state.over.is_some() => Over::Nothing,
            // Over no target at all (just picked up, or a gap between
            // zones): a drop there leaves it where it is.
            (Source::Pane(_), None) => Over::Home,
        };
        Some(MouseDrag { source, over })
    }

    /// The tree without `pane`, as its neighbours fill its space. None if
    /// it's the only pane.
    pub(super) fn lifted(&self, pane: u32) -> Option<Tile> {
        let mut tree = self.root.clone();
        tree.take(pane)?;
        Some(tree)
    }

    /// What the drag shows now, if there's one: see [`Dragged`]. Worked
    /// out from `root` each time, the way the drop would do it
    /// ([`Tiling::drop_pane`], [`move_tab_out`]).
    pub(super) fn dragged(&self) -> Option<Dragged> {
        let MouseDrag { source, over } = self.shown_drag()?;
        let home = Dragged { tree: self.root.clone(), glass: None };
        let (target, edge) = match over {
            Over::Home => {
                // A pane under glass where it is; a tab shows nothing more
                // (a strip shows where in it it would go).
                let glass = match source {
                    Source::Pane(pane) => Some(pane),
                    Source::Tab(..) | Source::Reference => None,
                };
                return Some(Dragged { glass, ..home });
            }
            Over::Nothing => {
                return match source {
                    Source::Pane(pane) => Some(Dragged { tree: self.lifted(pane)?, glass: None }),
                    Source::Tab(..) | Source::Reference => Some(home),
                };
            }
            Over::Pane(target, edge) => (target, edge),
        };
        let mut tree = self.root.clone();
        let mut next_id = self.next_id;
        let pane = match source {
            Source::Tab(from, ix) => {
                let landed = move_tab_out(&mut tree, &mut next_id, (from, ix), target, edge);
                return Some(match landed {
                    Some(pane) => Dragged { tree, glass: Some(pane) },
                    None => home,
                });
            }
            // As `drop_reference` would put it.
            Source::Reference => {
                let reference = &self.ref_hover.as_ref()?.reference;
                let pane = put_reference(&mut tree, &mut next_id, reference, target, edge)?;
                return Some(Dragged { tree, glass: Some(pane) });
            }
            Source::Pane(pane) => pane,
        };
        match split_of(edge) {
            // Merge into the target pane as tab(s): the glass marks where it goes.
            None => {
                if !merge_pane_into(&mut tree, pane, target) {
                    return Some(home);
                }
                Some(Dragged { tree, glass: Some(target) })
            }
            Some((axis, before)) => {
                let moved = tree.take(pane)?;
                if !tree.insert(target, moved, axis, before, &mut next_id) {
                    return Some(home);
                }
                Some(Dragged { tree, glass: Some(pane) })
            }
        }
    }

    /// Tab `ix` of pane `from` dropped on pane `target`'s `edge`: see
    /// [`move_tab_out`]. The pane it lands in takes the focus, as a dropped
    /// pane does. Returns whether anything moved.
    pub(super) fn drop_tab_out(
        &mut self,
        (from, ix): (u32, usize),
        target: u32,
        edge: DropEdge,
    ) -> bool {
        let Some(pane) = move_tab_out(&mut self.root, &mut self.next_id, (from, ix), target, edge)
        else {
            return false;
        };
        self.focus(pane);
        true
    }

    /// Tab `ix` of pane `from` dropped on another pane's tab strip, before
    /// or after (`after`) its tab `onto`: it moves there and shows. Returns
    /// whether anything moved.
    pub(super) fn drop_tab_into(
        &mut self,
        (from, ix): (u32, usize),
        to: u32,
        onto: usize,
        after: bool,
    ) -> bool {
        if from == to || self.root.pane(to).is_none() {
            return false;
        }
        let Some(tab) = self.root.pane_mut(from).filter(|p| p.tab_count() > 1).and_then(|p| {
            let tab = p.tab_at(ix)?;
            p.close_tab(ix);
            Some(tab)
        }) else {
            return false;
        };
        if let Some(p) = self.root.pane_mut(to) {
            p.insert_tab(onto + usize::from(after), tab, true);
        }
        self.focus(to);
        true
    }

    /// The reference dragged over `pane`'s strip or header, if dropping it
    /// there would add a tab (rather than bring one forward). The pane draws
    /// it as that tab.
    pub(super) fn incoming_tab(&self, pane: &Pane) -> Option<&str> {
        let RefHover { reference, over } = self.ref_hover.as_ref()?;
        (*over == RefOver::Strip(pane.id)
            && reference != SIDEBAR
            && !pane.holds_sidebar()
            && pane.tab_showing(reference).is_none())
        .then_some(reference.as_str())
    }

    /// The tab of `pane` that already shows the reference dragged over it:
    /// dropping brings it forward.
    pub(super) fn landing_tab(&self, pane: &Pane) -> Option<usize> {
        let RefHover { reference, over } = self.ref_hover.as_ref()?;
        (*over == RefOver::Strip(pane.id)).then(|| pane.tab_showing(reference))?
    }

    /// The drop zones over the layout while something's dragged: one per
    /// pane of the tree as it is without it, laid out like those panes, and
    /// a dragged pane's home zone over them where it was.
    /// `titlebar`: the layout's top row is the window's title bar, so a
    /// strip there is as tall as it.
    pub(super) fn drag_zones(&self, source: Source, titlebar: bool) -> Option<El> {
        let (pane, lifted) = match source {
            Source::Pane(pane) => (pane, self.lifted(pane)?),
            Source::Tab(pane, _) => (pane, self.root.clone()),
            Source::Reference => return Some(self.reference_zones(&self.root, titlebar)),
        };
        let (_, home_rect @ [x0, y0, x1, y1]) =
            self.root.rects().into_iter().find(|(id, _)| *id == pane)?;
        // A pane's home is where it was; a tab's, its strip (the pane's
        // island gap and frame, then the strip).
        let home = |row: El| match source {
            Source::Pane(_) => row.h_frac(y1 - y0),
            Source::Tab(..) | Source::Reference => {
                let strip = if titlebar && y0 <= 0. { TITLEBAR_H } else { TAB_STRIP_H };
                row.h(ISLAND_GAP / 2. + 1. + strip)
            }
        };
        // Placed by fractions of the layout, as the panes are.
        let home = div().absolute().inset(0.).flex_col().child(div().flex_none().h_frac(y0)).child(
            home(div().flex_none().flex_row())
                .child(div().flex_none().w_frac(x0))
                .child(div().flex_none().w_frac(x1 - x0).h_full().drop_target(HOME_DROP)),
        );
        let headers = Self::header_zones(&lifted, home_rect, source, titlebar);
        Some(
            div()
                .size_full()
                .relative()
                .child(Self::drop_zones(&lifted))
                .children(headers)
                .child(home),
        )
    }

    /// Header/tab-strip zones over `lifted` so dragging a pane or tab onto
    /// another pane's header merges it as a tab rather than splitting above it.
    /// Excludes any part covered by a dragged pane's `home_rect` so a thin
    /// header strip can't out-compete the larger `HOME_DROP` zone by area.
    fn header_zones(
        lifted: &Tile,
        [hx0, hy0, hx1, hy1]: [f32; 4],
        source: Source,
        titlebar: bool,
    ) -> Vec<El> {
        let mut out = Vec::new();
        for (id, [px0, py0, px1, _]) in lifted.rects() {
            let Some(p) = lifted.pane(id) else { continue };
            if p.holds_sidebar() || matches!(source, Source::Tab(from, _) if from == id) {
                continue;
            }
            let top = titlebar && py0 <= 0.;
            let header = match (p.tab_count() > 1, top) {
                (true, _) => TAB_STRIP_H + SUB_HEADER_H,
                (false, true) => TITLEBAR_H,
                (false, false) => PANE_HEADER_H,
            };
            let strip_h = ISLAND_GAP / 2. + 1. + header + HEADER_SLACK;
            let mut spans = Vec::new();
            let overlaps_home =
                matches!(source, Source::Pane(_)) && py0 >= hy0 - 1e-4 && py0 < hy1 - 1e-4;
            if overlaps_home {
                if px0 < hx0 - 1e-4 {
                    spans.push((px0, px1.min(hx0)));
                }
                if px1 > hx1 + 1e-4 {
                    spans.push((px0.max(hx1), px1));
                }
            } else {
                spans.push((px0, px1));
            }
            for (sx0, sx1) in spans {
                if sx1 - sx0 <= 1e-4 {
                    continue;
                }
                out.push(
                    div()
                        .absolute()
                        .inset(0.)
                        .flex_col()
                        .child(div().flex_none().h_frac(py0))
                        .child(
                            div()
                                .flex_none()
                                .flex_row()
                                .h(strip_h)
                                .child(div().flex_none().w_frac(sx0))
                                .child(
                                    div()
                                        .flex_none()
                                        .w_frac(sx1 - sx0)
                                        .h_full()
                                        .drop_target(action("tab-strip", id)),
                                ),
                        ),
                );
            }
        }
        out
    }

    /// The zones while a reference dragged in shows where it would go: one
    /// per pane of `tile` as they are, each taking it as the pane would
    /// (its header, where it becomes a tab; the rest, where it splits the
    /// pane or replaces what it shows). The panes' own targets are off
    /// meanwhile, as they move. `top`: the tile is in the layout's top row,
    /// and that's the window's title bar.
    pub(super) fn reference_zones(&self, tile: &Tile, top: bool) -> El {
        match tile {
            Tile::Pane(pane) => {
                let id = pane.id;
                let strip = TAB_STRIP_H;
                let header = match (pane.tab_count() > 1, top) {
                    (true, _) => strip + SUB_HEADER_H,
                    (false, true) => TITLEBAR_H,
                    (false, false) => PANE_HEADER_H,
                };
                // Inset as the pane is, then its frame.
                div().size_full().p(ISLAND_GAP / 2.).child(
                    div()
                        .size_full()
                        .relative()
                        .reference_drop_target(action("tile-drop", id))
                        .child(
                            div()
                                .absolute()
                                .top(0.)
                                .left(0.)
                                .w_full()
                                .h(header + 1. + HEADER_SLACK)
                                .reference_drop_target(action("tab-strip", id)),
                        ),
                )
            }
            Tile::Split { id, axis, sizes, children } => {
                split(format!("tile-ref-zones-{id}"), *axis, sizes.clone())
                    .min_size(MIN_PANE)
                    .children(children.iter().enumerate().map(|(ix, child)| {
                        let top = top && (*axis == Axis::Horizontal || ix == 0);
                        self.reference_zones(child, top)
                    }))
            }
        }
    }

    /// One zone per pane of `tile`, laid out like the panes.
    pub(super) fn drop_zones(tile: &Tile) -> El {
        match tile {
            Tile::Pane(pane) => div().size_full().drop_target(action("tile-drop", pane.id)),
            Tile::Split { id, axis, sizes, children } => {
                split(format!("tile-zones-{id}"), *axis, sizes.clone())
                    .min_size(MIN_PANE)
                    .children(children.iter().map(Self::drop_zones))
            }
        }
    }

    /// Subtle top-down highlight over a dragged pane's preview slot.
    pub(super) fn drag_glass() -> El {
        div().absolute().inset(0.).rounded(ISLAND_RADIUS).bg_gradient(
            180.,
            faded("accent", 0.14),
            faded("accent", 0.02),
        )
    }

    /// How dragging each pane, and each tab, looks under the pointer: a
    /// small window with its icon and name, the pane's shape. `catalog`:
    /// what the panes show (`host::catalog`); `width` × `height`: the
    /// layout's size in px.
    pub(super) fn drag_cards(
        &self,
        catalog: &[CatalogItem],
        width: f32,
        height: f32,
    ) -> Vec<DragCard> {
        if width <= 0. || height <= 0. {
            return Vec::new();
        }
        let card = |payload, show: &str, name: Option<&str>, w, h| {
            let item = catalog.iter().find(|i| i.entry.reference == show);
            let title = match (name, item) {
                (Some(name), _) => name.to_owned(),
                (None, Some(item)) => item.entry.title.clone(),
                (None, None) => title_of(&[], show),
            };
            let icon = item.and_then(|i| i.entry.icon.clone());
            DragCard { payload, icon, title, width: w, height: h }
        };
        let mut cards = Vec::new();
        for (id, [x0, y0, x1, y1]) in self.root.rects() {
            let Some(pane) = self.root.pane(id).filter(|p| p.show != SIDEBAR) else { continue };
            let (w, h) = ((x1 - x0) * width, (y1 - y0) * height);
            cards.push(card(action("pane", id), &pane.show, pane.shown_name(), w, h));
            if pane.tab_count() > 1 {
                for (ix, (show, name)) in
                    pane.tab_shows().into_iter().zip(pane.tab_names()).enumerate()
                {
                    cards.push(card(format!("tab:{id}:{ix}"), show, name, w, h));
                }
            }
        }
        cards
    }
}
