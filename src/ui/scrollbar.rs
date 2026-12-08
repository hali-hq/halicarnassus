//! Overlay scrollbars, as macOS draws them: a thin thumb over the edge of a
//! scrolling box or list, shown while it scrolls or while the pointer is at
//! that edge, then hidden after a pause. It takes no layout space.
//!
//! The thumb drags, a press on the track pages toward it, and the bar widens
//! under the pointer. [`scroll_box`] and [`list`] wrap the scrolling
//! element: it lays out as before, and the bar paints over its edge after it.
//!
//! Nothing animates: the frame that sees the box scroll shows the thumb, and
//! one timer per showing asks the view for the frame that hides it.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Along, AnyElement, App, Axis, Bounds, DispatchPhase, Div, Element, ElementId, EntityId,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId, ListOffset,
    ListState, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollEvent, ScrollHandle, Stateful, StatefulInteractiveElement, Style, Window, fill,
    point, px, size,
};

use crate::plugins::list_marks::{self, Bin, Marks};
use crate::ui::{fonts, theme};

/// How long the thumb stays after the box last scrolled (or the pointer left).
const LINGER: Duration = Duration::from_millis(1000);
/// The strip along the edge that answers the pointer.
const HIT: f32 = 14.;
/// The gap between the track and the box's edge, so a pane's border drawn
/// over that edge doesn't eat into the track's outer side.
const EDGE: f32 = 2.;
/// The track drawn under the pointer, and the thumb's thickness at rest and
/// under the pointer, `INSET` from the edge (centred in the track).
const TRACK: f32 = 11.;
const THIN: f32 = 5.;
const WIDE: f32 = 7.;
const INSET: f32 = 2.;
/// The gap at each end of the track, so the thumb clears dividers and
/// rounded corners.
const END_INSET: f32 = 6.;
/// The thumb's shortest length.
const MIN_THUMB: f32 = 24.;
/// No bar across a box thinner than this (a tab strip that scrolls
/// sideways): it would cover what's in it. The wheel still scrolls it.
const MIN_CROSS: f32 = 48.;
/// Marks: one per this many px of track, how near the pointer must come
/// to point at one, and how far a press on one may move and still be a
/// click (past it, a press on the thumb drags).
const MARK_BIN: f32 = 8.;
const MARK_REACH: f32 = 8.;
const MARK_SLOP: f32 = 4.;
/// The hover card's widest, and its gap from the track.
const CARD_W: f32 = 262.;
const CARD_GAP: f32 = 10.;

/// What scrolls: a box (`track_scroll`), measured in pixels, or a list,
/// measured in rows. A list counts a row it hasn't drawn as no height, so
/// on a long list its pixels put the thumb far from where the view is;
/// its rows don't.
#[derive(Clone)]
pub enum Source {
    Box(ScrollHandle),
    List(ListState),
}

/// How much of an axis shows, how far it scrolls and where it is, in the
/// source's units (pixels or rows).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Extent {
    view: f32,
    max: f32,
    at: f32,
}

impl Source {
    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Source::Box(h) => h.bounds(),
            Source::List(s) => s.viewport_bounds(),
        }
    }

    /// The axis's extent, if it scrolls.
    fn extent(&self, axis: Axis) -> Option<Extent> {
        let extent = match self {
            Source::Box(h) => {
                let (bounds, offset, max) = (h.bounds(), h.offset(), h.max_offset());
                Extent {
                    view: f32::from(bounds.size.along(axis)),
                    max: f32::from(max.along(axis)),
                    at: f32::from(-offset.along(axis)),
                }
            }
            Source::List(_) if axis == Axis::Horizontal => return None,
            Source::List(s) => list_extent(s)?,
        };
        (extent.max > 0.01).then_some(extent)
    }

    /// Scroll `axis` to `at`. A list can only get to the top of a row it
    /// hasn't drawn: then what's left is returned, for the next frame.
    fn scroll_to(&self, axis: Axis, at: f32) -> Option<f32> {
        match self {
            Source::Box(h) => {
                let mut offset = h.offset();
                match axis {
                    Axis::Vertical => offset.y = px(-at),
                    Axis::Horizontal => offset.x = px(-at),
                }
                h.set_offset(offset);
                None
            }
            Source::List(s) => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a row number: floored and not negative, and clamped to the rows"
                )]
                let item_ix = (at.max(0.).floor() as usize).min(s.item_count().saturating_sub(1));
                // A row has no bounds until the list is at it and has drawn
                // it: go to its top first, then into it.
                s.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
                let into = at.fract();
                match s.bounds_for_item(item_ix) {
                    Some(b) => {
                        let offset_in_item = b.size.height * into;
                        s.scroll_to(ListOffset { item_ix, offset_in_item });
                        None
                    }
                    None => (into > 0.).then_some(at),
                }
            }
        }
    }
}

/// A list's extent in rows: the row at the top (and how far into it), and
/// how many rows show, from the ones it has drawn.
fn list_extent(s: &ListState) -> Option<Extent> {
    let bottom = s.viewport_bounds().bottom();
    let top = s.logical_scroll_top();
    let row_frac = |b: Bounds<Pixels>| {
        let h = f32::from(b.size.height);
        if h > 0. { Some(f32::from(bottom - b.top()).min(h) / h) } else { None }
    };
    let first = s.bounds_for_item(top.item_ix)?;
    let into = f32::from(top.offset_in_item) / f32::from(first.size.height).max(1.);
    // Only the part of the top row below the view's top shows.
    let mut view = row_frac(first).unwrap_or(1.) - into;
    let mut ix = top.item_ix + 1;
    while let Some(b) = s.bounds_for_item(ix).filter(|b| b.top() < bottom) {
        view += row_frac(b).unwrap_or(0.);
        ix += 1;
    }
    let at = top.item_ix as f32 + into;
    Some(Extent { view, max: (s.item_count() as f32 - view).max(at), at })
}

/// A scrolling element with its scrollbar, on the axes it scrolls.
pub struct Scrollbar {
    /// The element, until it's laid out; a box without a handle of its own
    /// gets one then (`State::own`).
    child: Option<Child>,
    source: Option<Source>,
    /// Where its state is kept: the box's own id, or one for the list.
    key: ElementId,
    vertical: bool,
    horizontal: bool,
    /// Landmarks on a list's track (`set-list-marks`).
    marks: Option<Marks>,
}

enum Child {
    Ready(AnyElement),
    Untracked(Stateful<Div>),
}

/// A box that scrolls on the axes given, with the `handle` it tracks. With
/// none, it's given one that lasts as long as the box does.
pub fn scroll_box(
    el: Stateful<Div>,
    handle: Option<ScrollHandle>,
    vertical: bool,
    horizontal: bool,
) -> Scrollbar {
    let key = Element::id(&el).unwrap_or_else(|| "scroll-box".into());
    let (child, source) = match handle {
        Some(handle) => (Child::Ready(el.into_any_element()), Some(Source::Box(handle))),
        None => (Child::Untracked(el), None),
    };
    Scrollbar { child: Some(child), source, key, vertical, horizontal, marks: None }
}

/// A list, scrolling down.
pub fn list(el: impl IntoElement, state: ListState) -> Scrollbar {
    Scrollbar {
        child: Some(Child::Ready(el.into_any_element())),
        source: Some(Source::List(state)),
        key: "list-scrollbar".into(),
        vertical: true,
        horizontal: false,
        marks: None,
    }
}

/// A list with landmarks on its track: drawn faintly while the bar is
/// hidden, pointed at for a card, clicked to go to their row.
pub fn marked_list(el: impl IntoElement, state: ListState, marks: Marks) -> Scrollbar {
    Scrollbar { marks: Some(marks), ..list(el, state) }
}

/// What a bar remembers between frames.
#[derive(Default)]
struct State {
    /// The handle of a box that came without one.
    own: ScrollHandle,
    /// Where it was last drawn (down, across), to see it scroll.
    last: Option<(f32, f32)>,
    /// When it last scrolled (or the pointer left it).
    shown_at: Option<Instant>,
    /// A wheel turned over it since the last frame: an offset change then
    /// is the user's scroll, not a restore, a clamp or a re-measure.
    wheeled: bool,
    /// The axis under the pointer.
    hovered: Option<Axis>,
    /// Where a list is going, into a row it's to draw first.
    pending: Option<f32>,
    /// The axis being dragged, and where in the thumb it was taken.
    drag: Option<(Axis, f32)>,
    /// A timer is on its way to hide the thumb.
    timer: bool,
    /// The marks binned for the track as last laid out: (marks, rows,
    /// track length, bins).
    bins: Option<(Marks, usize, f32, Rc<[Bin]>)>,
    /// The bin under the pointer, and where the pointer is along the
    /// vertical track, to find its bin again when the marks change under it.
    mark: Option<usize>,
    pointer: Option<f32>,
    /// A press on a mark, not yet a click or a drag: where along the
    /// track, the mark's row, and where in the thumb it was taken if on it.
    press: Option<(f32, usize, Option<f32>)>,
}

impl State {
    fn visible(&self, now: Instant) -> bool {
        self.hovered.is_some()
            || self.drag.is_some()
            || self.shown_at.is_some_and(|at| now < at + LINGER)
    }
}

/// One axis's track, as this frame lays it out.
#[derive(Clone, Copy)]
struct Track {
    axis: Axis,
    /// The edge strip that answers the pointer.
    strip: Bounds<Pixels>,
    extent: Extent,
}

impl Track {
    fn len(&self) -> f32 {
        f32::from(self.strip.size.along(self.axis))
    }

    /// The thumb's start and length along the strip.
    fn thumb(&self) -> (f32, f32) {
        thumb(self.extent.view, self.extent.max, self.extent.at, self.len())
    }

    /// The position along the strip of `p`.
    fn along(&self, p: Point<Pixels>) -> f32 {
        f32::from(p.along(self.axis) - self.strip.origin.along(self.axis))
    }
}

/// The thumb's start and length on a `track` px long, for a view `view` px
/// long scrolled `at` of `max`.
fn thumb(view: f32, max: f32, at: f32, track: f32) -> (f32, f32) {
    let len = (track * view / (view + max).max(1.)).clamp(MIN_THUMB.min(track), track);
    let fraction = if max > 0. { (at / max).clamp(0., 1.) } else { 0. };
    ((track - len) * fraction, len)
}

/// The scroll position that puts the thumb's start at `start`.
fn scroll_for(start: f32, len: f32, track: f32, max: f32) -> f32 {
    (start / (track - len).max(1.)).clamp(0., 1.) * max
}

/// Where a press on the track (not the thumb) at `pos` scrolls: a page
/// toward it.
fn page_toward(pos: f32, thumb_start: f32, view: f32, at: f32, max: f32) -> f32 {
    let to = if pos < thumb_start { at - view } else { at + view };
    to.clamp(0., max)
}

pub struct Laid {
    child: AnyElement,
    source: Source,
    state: Rc<RefCell<State>>,
}

pub struct Prepainted {
    tracks: Vec<Track>,
    /// The vertical track's marks: their bins, and the card for the one
    /// under the pointer.
    marks: Option<(Marks, Rc<[Bin]>)>,
    card: Option<AnyElement>,
    hitbox: Option<Hitbox>,
    visible: bool,
    /// What scrolls, as this frame lays it out.
    bounds: Bounds<Pixels>,
}

impl Element for Scrollbar {
    type RequestLayoutState = Option<Laid>;
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Option<Laid>) {
        let state = window.with_global_id(self.key.clone(), |id, window| {
            window.with_element_state(id, |state, _| {
                let state: Rc<RefCell<State>> = state.unwrap_or_default();
                (state.clone(), state)
            })
        });
        let (mut child, source) = match (self.child.take(), self.source.take()) {
            (Some(Child::Ready(child)), Some(source)) => (child, source),
            (Some(Child::Untracked(el)), _) => {
                let own = state.borrow().own.clone();
                (el.track_scroll(&own).into_any_element(), Source::Box(own))
            }
            // Laid out once per frame: nothing left to lay out.
            _ => return (window.request_layout(Style::default(), [], cx), None),
        };
        let layout = child.request_layout(window, cx);
        (layout, Some(Laid { child, source, state }))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        laid: &mut Option<Laid>,
        window: &mut Window,
        cx: &mut App,
    ) -> Prepainted {
        let none = Prepainted {
            tracks: Vec::new(),
            marks: None,
            card: None,
            hitbox: None,
            visible: false,
            bounds: Bounds::default(),
        };
        let Some(Laid { child, source, state }) = laid else { return none };
        child.prepaint(window, cx);
        // The list has laid out the row it was going into: into it, next
        // frame. Once, whatever comes of it, so it can't loop.
        let pending = state.borrow_mut().pending.take();
        if let Some(at) = pending {
            source.scroll_to(Axis::Vertical, at);
            // A notify during the draw is dropped (the draw clears the
            // window's dirty flag after it), so ask for the frame after it.
            let view = window.current_view();
            cx.defer(move |cx| cx.notify(view));
        }
        let bounds = source.bounds();
        let y = self.vertical.then(|| source.extent(Axis::Vertical)).flatten();
        let x = self.horizontal.then(|| source.extent(Axis::Horizontal)).flatten();
        let y = y.filter(|_| bounds.size.width >= px(MIN_CROSS));
        let x = x.filter(|_| bounds.size.height >= px(MIN_CROSS));
        let corner = if x.is_some() && y.is_some() { px(HIT) } else { px(0.) };
        let end = px(END_INSET);
        let mut tracks = Vec::new();
        if let Some(e) = y {
            let strip = Bounds::new(
                point(bounds.right() - px(HIT), bounds.top() + end),
                size(px(HIT), (bounds.size.height - corner - end * 2.).max(px(0.))),
            );
            tracks.push(Track { axis: Axis::Vertical, strip, extent: e });
        }
        if let Some(e) = x {
            let strip = Bounds::new(
                point(bounds.left() + end, bounds.bottom() - px(HIT)),
                size((bounds.size.width - corner - end * 2.).max(px(0.)), px(HIT)),
            );
            tracks.push(Track { axis: Axis::Horizontal, strip, extent: e });
        }
        let at = (y.map_or(0., |e| e.at), x.map_or(0., |e| e.at));
        let now = Instant::now();
        let visible = {
            let mut s = state.borrow_mut();
            let wheeled = std::mem::take(&mut s.wheeled);
            if wheeled && s.last.is_some_and(|last| last != at) {
                s.shown_at = Some(now);
            }
            s.last = Some(at);
            if tracks.is_empty() {
                s.hovered = None;
            }
            s.visible(now) && !tracks.is_empty()
        };
        if visible {
            hide_later(state, window.current_view(), now, cx);
        }
        // Shown, it takes the presses (and hover) at its edge from what's
        // beneath; hidden, it only watches for the pointer, to show.
        let hitbox = (!tracks.is_empty()).then(|| {
            let behavior = if visible {
                HitboxBehavior::BlockMouseExceptScroll
            } else {
                HitboxBehavior::Normal
            };
            let area = tracks.iter().map(|t| t.strip).reduce(|a, b| a.union(&b));
            window.insert_hitbox(area.unwrap_or_default(), behavior)
        });
        let marks =
            self.marks.as_ref().zip(tracks.first()).filter(|(_, t)| t.axis == Axis::Vertical);
        let marks = marks.map(|(marks, t)| (marks.clone(), bin_marks(state, marks, source, t)));
        let card = marks.as_ref().filter(|_| visible).and_then(|(marks, bins)| {
            let s = state.borrow();
            let bin = bins.get(s.mark?).filter(|_| s.press.is_none() && s.drag.is_none())?;
            let strip = tracks.first()?.strip;
            // As wide as the text size makes it, within the list.
            let scale = f32::from(fonts::scaled(1.));
            let max_w = (CARD_W * scale).min(f32::from(bounds.size.width) - 48.).max(80.);
            let mut card = list_marks::card(bin, marks, max_w);
            let available = size(px(max_w).into(), gpui::AvailableSpace::MinContent);
            let card_size = card.layout_as_root(available, window, cx);
            let y = (strip.top() + px(bin.y) - card_size.height / 2.)
                .clamp(bounds.top(), (bounds.bottom() - card_size.height).max(bounds.top()));
            let x = strip.right() - px(EDGE + TRACK + CARD_GAP) - card_size.width;
            card.prepaint_at(point(x, y), window, cx);
            Some(card)
        });
        Prepainted { tracks, marks, card, hitbox, visible, bounds }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        laid: &mut Option<Laid>,
        pre: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(Laid { child, source, state }) = laid else { return };
        child.paint(window, cx);
        let (laid_state, laid_source) = (state.clone(), source.clone());
        let Some(hitbox) = pre.hitbox.clone() else { return };
        let view = window.current_view();
        if pre.visible {
            let s = state.borrow();
            for track in &pre.tracks {
                let dragged = s.drag.is_some_and(|d| d.0 == track.axis);
                let wide = s.hovered == Some(track.axis) || dragged;
                // With no marks, the plain bar.
                let marked = pre.marks.as_ref().is_some_and(|(_, bins)| !bins.is_empty())
                    && track.axis == Axis::Vertical;
                paint_track(track, wide, dragged, marked, window);
            }
        }
        // Marks show at rest too, faintly; over the thumb, so it doesn't
        // hide the ones in view.
        if let (Some((marks, bins)), Some(track)) = (&pre.marks, pre.tracks.first()) {
            let hovered = state.borrow().mark;
            list_marks::paint(bins, marks, track.strip, EDGE, TRACK, pre.visible, hovered, window);
        }
        if let Some(card) = &mut pre.card {
            card.paint(window, cx);
        }
        let tracks = pre.tracks.clone();
        let (state, source) = (state.clone(), source.clone());
        let hit = hitbox.clone();
        let marks = pre.marks.clone();
        let marks_down = marks.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut s = state.borrow_mut();
            // A press on a mark that moves: a drag if it took the thumb,
            // else nothing; no click either way.
            if let Some((at, _, grab)) = s.press
                && let Some(t) = tracks.iter().find(|t| t.axis == Axis::Vertical)
            {
                if (t.along(e.position) - at).abs() < MARK_SLOP {
                    return;
                }
                s.press = None;
                s.mark = None;
                s.drag = grab.map(|grab| (Axis::Vertical, grab));
                cx.notify(view);
            }
            if let Some((axis, grab)) = s.drag {
                if let Some(t) = tracks.iter().find(|t| t.axis == axis) {
                    let (_, len) = t.thumb();
                    s.pending = source.scroll_to(
                        axis,
                        scroll_for(t.along(e.position) - grab, len, t.len(), t.extent.max),
                    );
                    cx.notify(view);
                }
                return;
            }
            let over = hit
                .is_hovered(window)
                .then(|| tracks.iter().find(|t| t.strip.contains(&e.position)).map(|t| t.axis))
                .flatten();
            let mark = over
                .filter(|a| *a == Axis::Vertical)
                .and_then(|_| mark_at(&marks, &tracks, e.position));
            s.pointer = over
                .filter(|a| *a == Axis::Vertical)
                .and_then(|_| tracks.iter().find(|t| t.axis == Axis::Vertical))
                .map(|t| t.along(e.position));
            if over != s.hovered || mark != s.mark {
                if over.is_none() {
                    s.shown_at = Some(Instant::now());
                }
                s.hovered = over;
                s.mark = mark;
                cx.notify(view);
            }
        });
        let (state, area) = (laid_state.clone(), pre.bounds);
        window.on_mouse_event(move |e: &ScrollEvent, phase, _, _| {
            if phase == DispatchPhase::Capture && area.contains(&e.position) {
                state.borrow_mut().wheeled = true;
            }
        });
        let state = laid_state.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, _, _, cx| {
            let mut s = state.borrow_mut();
            // Off the window: no mark under the pointer, nor a place to find
            // one again from.
            s.pointer = None;
            let had_mark = s.mark.take().is_some();
            if s.hovered.take().is_some() || had_mark {
                s.shown_at = Some(Instant::now());
                cx.notify(view);
            }
        });
        let tracks = pre.tracks.clone();
        let (state, source, visible) = (laid_state.clone(), laid_source, pre.visible);
        let up_source = source.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !visible {
                return;
            }
            if !hitbox.is_hovered(window) {
                return;
            }
            let Some(t) = tracks.iter().find(|t| t.strip.contains(&e.position)) else { return };
            let (start, len) = t.thumb();
            let pos = t.along(e.position);
            let on_thumb = (start..=start + len).contains(&pos);
            // On a mark: a click or a drag, once it's let go or moves.
            if let Some((list, bins)) = &marks_down
                && let Some(bin) = mark_at(&marks_down, &tracks, e.position)
            {
                let row = list[bins[bin].mark].row;
                state.borrow_mut().press = Some((pos, row, on_thumb.then_some(pos - start)));
            } else if on_thumb {
                state.borrow_mut().drag = Some((t.axis, pos - start));
            } else {
                state.borrow_mut().pending = source.scroll_to(
                    t.axis,
                    page_toward(pos, start, t.extent.view, t.extent.at, t.extent.max),
                );
            }
            cx.stop_propagation();
            cx.notify(view);
        });
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut s = laid_state.borrow_mut();
            if let Some((_, row, _)) = s.press.take() {
                // A click on a mark: go to its row, and stop following
                // the tail there.
                if let Source::List(list) = &up_source {
                    list.pause_following_tail();
                }
                #[expect(clippy::cast_precision_loss, reason = "a row number")]
                let at = row as f32;
                s.pending = up_source.scroll_to(Axis::Vertical, at);
                s.shown_at = Some(Instant::now());
                cx.notify(view);
            }
            if s.drag.take().is_some() {
                s.shown_at = Some(Instant::now());
                cx.notify(view);
            }
        });
    }
}

/// The vertical track's marks binned for `track`, again only when the
/// marks, the rows or the track's length changed.
fn bin_marks(
    state: &Rc<RefCell<State>>,
    marks: &Marks,
    source: &Source,
    track: &Track,
) -> Rc<[Bin]> {
    let rows = match source {
        Source::List(s) => s.item_count(),
        Source::Box(_) => 0,
    };
    let len = track.len();
    let mut s = state.borrow_mut();
    if let Some((m, r, l, bins)) = &s.bins
        && Rc::ptr_eq(m, marks)
        && *r == rows
        && *l == len
    {
        return bins.clone();
    }
    let bins: Rc<[Bin]> = list_marks::bins(marks, rows, len, MARK_BIN).into();
    s.bins = Some((marks.clone(), rows, len, bins.clone()));
    // The pointer stays on the mark it was on as replies arrive under it.
    s.mark = s.pointer.and_then(|y| list_marks::hit(&bins, marks, y, MARK_REACH, |_| true));
    bins
}

/// The bin of the vertical track's marks the pointer at `p` points at.
fn mark_at(
    marks: &Option<(Marks, Rc<[Bin]>)>,
    tracks: &[Track],
    p: Point<Pixels>,
) -> Option<usize> {
    let (marks, bins) = marks.as_ref()?;
    let t = tracks.iter().find(|t| t.axis == Axis::Vertical)?;
    list_marks::hit(bins, marks, t.along(p), MARK_REACH, |_| true)
}

/// The thumb (and, under the pointer, a faint pill of a track) of `track`.
/// On a list with marks (`marked`) the thumb is lighter, so the marks under
/// it show; darker while `dragged`.
fn paint_track(track: &Track, wide: bool, dragged: bool, marked: bool, window: &mut Window) {
    let thick = if wide { WIDE } else { THIN };
    let (start, len) = track.thumb();
    let strip = track.strip;
    let (right, bottom) = (strip.right() - px(EDGE), strip.bottom() - px(EDGE));
    let (thumb, lane) = match track.axis {
        Axis::Vertical => (
            Bounds::new(
                point(right - px(INSET + thick), strip.top() + px(start)),
                size(px(thick), px(len)),
            ),
            Bounds::new(point(right - px(TRACK), strip.top()), size(px(TRACK), strip.size.height)),
        ),
        Axis::Horizontal => (
            Bounds::new(
                point(strip.left() + px(start), bottom - px(INSET + thick)),
                size(px(len), px(thick)),
            ),
            Bounds::new(point(strip.left(), bottom - px(TRACK)), size(strip.size.width, px(TRACK))),
        ),
    };
    if wide {
        window
            .paint_quad(fill(lane, theme::text_faint().opacity(0.08)).corner_radii(px(TRACK / 2.)));
    }
    let color = match (marked, dragged, wide) {
        (true, true, _) => theme::text_muted().opacity(0.5),
        (true, false, _) => theme::text_faint().opacity(0.35),
        (false, _, true) => theme::text_muted().opacity(0.65),
        (false, _, false) => theme::text_faint().opacity(0.6),
    };
    window.paint_quad(fill(thumb, color).corner_radii(px(thick / 2.)));
}

/// Ask `view` for a frame once the thumb is due to hide: one timer at a
/// time, armed again if the thumb was shown anew meanwhile.
fn hide_later(state: &Rc<RefCell<State>>, view: EntityId, now: Instant, cx: &mut App) {
    let due = {
        let mut s = state.borrow_mut();
        if s.timer || s.hovered.is_some() || s.drag.is_some() {
            return;
        }
        let Some(at) = s.shown_at else { return };
        s.timer = true;
        (at + LINGER).saturating_duration_since(now)
    };
    let state = state.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(due).await;
        state.borrow_mut().timer = false;
        cx.update(|cx| cx.notify(view));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn the_thumb_is_as_long_as_the_share_shown_and_moves_with_the_scroll() {
        // 100 px shown of 400: a quarter of the 100 px track.
        assert_eq!(thumb(100., 300., 0., 100.), (0., 25.));
        assert_eq!(thumb(100., 300., 150., 100.), (37.5, 25.));
        assert_eq!(thumb(100., 300., 300., 100.), (75., 25.));
        // Very long content: no shorter than MIN_THUMB.
        assert_eq!(thumb(100., 100_000., 0., 100.).1, MIN_THUMB);
    }

    #[test]
    fn dragging_the_thumb_maps_back_to_the_scroll() {
        let (start, len) = thumb(100., 300., 150., 100.);
        assert_eq!(scroll_for(start, len, 100., 300.), 150.);
        assert_eq!(scroll_for(-10., len, 100., 300.), 0.);
        assert_eq!(scroll_for(500., len, 100., 300.), 300.);
    }

    #[test]
    fn a_press_on_the_track_pages_toward_it() {
        assert_eq!(page_toward(90., 20., 100., 50., 300.), 150.);
        assert_eq!(page_toward(5., 20., 100., 50., 300.), 0.);
        assert_eq!(page_toward(90., 20., 100., 250., 300.), 300.);
    }

    #[test]
    fn the_thumb_lingers_after_a_scroll_then_hides() {
        let now = Instant::now();
        let mut s = State { shown_at: Some(now), ..State::default() };
        assert!(s.visible(now + LINGER / 2));
        assert!(!s.visible(now + LINGER));
        s.hovered = Some(Axis::Vertical);
        assert!(s.visible(now + LINGER * 2), "under the pointer it stays");
    }

    /// 100 rows 20 px tall in a list 100 px tall and 200 wide, with its bar,
    /// noting the last row it drew.
    struct Rows(ListState, Rc<Cell<usize>>, Option<Marks>);

    impl gpui::Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            use gpui::{ParentElement as _, Styled as _};
            let last = self.1.clone();
            let rows = gpui::list(self.0.clone(), move |ix, _, _| {
                last.set(ix);
                gpui::div().h(px(20.)).into_any_element()
            });
            let bar = match &self.2 {
                Some(marks) => marked_list(rows.size_full(), self.0.clone(), marks.clone()),
                None => list(rows.size_full(), self.0.clone()),
            };
            gpui::div().h(px(100.)).w(px(200.)).child(bar)
        }
    }

    #[gpui::test]
    fn a_list_is_measured_in_rows_and_scrolls_into_them(cx: &mut gpui::TestAppContext) {
        let state = ListState::new(100, gpui::ListAlignment::Top, px(0.));
        let last = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| Rows(state.clone(), last.clone(), None));
        let draw =
            |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.draw(cx).clear(cx));
        let at = |state: &ListState| list_extent(state).map(|e| e.at);
        draw(cx);
        assert_eq!(list_extent(&state), Some(Extent { view: 5., max: 95., at: 0. }));

        // A row the list hasn't drawn has no height: scrolling gets to its
        // top, and into it once it's drawn.
        let source = Source::List(state.clone());
        assert_eq!(source.scroll_to(Axis::Vertical, 40.5), Some(40.5), "not drawn yet");
        draw(cx);
        assert_eq!(at(&state), Some(40.));
        assert_eq!(source.scroll_to(Axis::Vertical, 40.5), None);
        draw(cx);
        assert_eq!(at(&state), Some(40.5));
        source.scroll_to(Axis::Vertical, 0.);
        draw(cx);

        // Through the bar: the pointer at the edge shows it, then the thumb
        // (24 px of an 88 px track, from y 6) is dragged down 32 px, to half
        // way through the scroll (row 47.5), a row not drawn yet. The frames
        // run on their own from here: the one that goes into the row asks
        // for the next, which draws it there (rows 47 to 52, not to 51).
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_move(point(px(194.), px(40.)), None, none);
        draw(cx);
        cx.simulate_mouse_down(point(px(194.), px(18.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(194.), px(50.)), MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(at(&state), Some(47.5), "into the row, not at its top");
        assert_eq!(last.get(), 52, "and drawn there");
        cx.simulate_mouse_up(point(px(194.), px(50.)), MouseButton::Left, none);
    }

    /// Marks at rows 10 (under the thumb at the top) and 50 of 100: a still
    /// click on one goes to its row; a press on one under the thumb that
    /// moves drags the thumb instead.
    #[gpui::test]
    fn a_click_on_a_mark_goes_there_and_a_drag_from_one_drags(cx: &mut gpui::TestAppContext) {
        use crate::plugins::list_marks::Mark;
        let state = ListState::new(100, gpui::ListAlignment::Top, px(0.));
        let mark = |row| Mark {
            row,
            emphasis: crate::plugins::runtime::t::ListMarkEmphasis::Accent,
            title: "You".into(),
            detail: "".into(),
            at: None,
        };
        let marks: Marks = vec![mark(10), mark(50)].into();
        let (_, cx) = cx.add_window_view(|_, _| {
            Rows(state.clone(), Rc::new(Cell::new(0)), Some(marks.clone()))
        });
        let draw =
            |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.draw(cx).clear(cx));
        let at = |state: &ListState| list_extent(state).map(|e| e.at);
        let none = gpui::Modifiers::default();
        draw(cx);
        // The track runs from y 6 for 88 px: row 50's mark is at 6 + 44.4.
        let on_50 = point(px(194.), px(50.4));
        cx.simulate_mouse_move(on_50, None, none);
        draw(cx);
        cx.simulate_mouse_down(on_50, MouseButton::Left, none);
        cx.simulate_mouse_up(on_50, MouseButton::Left, none);
        cx.run_until_parked();
        draw(cx);
        assert_eq!(at(&state), Some(50.), "went to the mark's row");

        Source::List(state.clone()).scroll_to(Axis::Vertical, 0.);
        draw(cx);
        // Row 10's mark (y 18.4) is under the thumb (y 6 to 30).
        let on_10 = point(px(194.), px(18.4));
        cx.simulate_mouse_move(on_10, None, none);
        draw(cx);
        cx.simulate_mouse_down(on_10, MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(194.), px(50.4)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(194.), px(48.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(194.), px(48.)), MouseButton::Left, none);
        cx.run_until_parked();
        draw(cx);
        let top = at(&state).unwrap_or_default();
        assert!(top > 30., "dragged, not jumped to row 10: {top}");
    }
}
