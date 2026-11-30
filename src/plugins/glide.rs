//! Nodes gliding to where a drag moves them (`glide-nodes`): as a pane is
//! dragged over the others, they make room by gliding there, not jumping.
//!
//! Each such node is wrapped in a [`Glide`], which remembers where it was
//! laid out and drawn in the last frame. When a render lays it out
//! somewhere else while its plugin's drag is under way (or has just
//! ended), it's drawn offset back to where it was, the offset easing to
//! nothing over [`motion::GLIDE`]. A move in mid-glide starts from where
//! it's drawn, so it never jumps.
//!
//! Only its place glides: a new size applies at once, so what's inside is
//! laid out once at its new size, and no plugin renders again on the way
//! (a plugin hears about its view's size, not its place). It does cost a
//! frame per display refresh while it glides, in which the moving panes
//! are drawn again rather than reused (a cached view drawn somewhere else
//! is drawn again); nothing when it's done.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Global, GlobalElementId, InspectorElementId,
    IsZero as _, LayoutId, Pixels, Point, SharedString, Window, point,
};

use crate::ui::motion;

/// Where a gliding node was, by node id: kept by the view that draws them.
pub type Tracks = Rc<RefCell<HashMap<String, Track>>>;

#[derive(Clone, Copy, Debug)]
pub struct Track {
    /// Where layout put it in the last frame.
    laid_out: Point<Pixels>,
    /// Where it was drawn then: there, plus the glide's offset.
    drawn: Point<Pixels>,
    /// Gliding: the offset it started from, and when.
    from: Option<(Point<Pixels>, Instant)>,
    /// Drawn since the view last rendered (see [`prune`]).
    seen: bool,
}

impl Track {
    fn new(at: Point<Pixels>) -> Self {
        Track { laid_out: at, drawn: at, from: None, seen: true }
    }

    /// Laid out at `at` now, `now`: the offset to draw it at, starting a
    /// glide if it moved and `glide` says it may.
    fn place(&mut self, at: Point<Pixels>, glide: bool, now: Instant) -> Point<Pixels> {
        self.seen = true;
        if at != self.laid_out {
            self.from = glide.then(|| (self.drawn - at, now));
            self.laid_out = at;
        }
        let offset = match self.from {
            Some((from, start)) => {
                let t = now.saturating_duration_since(start).as_secs_f32()
                    / motion::GLIDE.as_secs_f32();
                if t >= 1. {
                    self.from = None;
                    Point::default()
                } else {
                    let left = 1. - motion::ease_out(t);
                    point(from.x * left, from.y * left)
                }
            }
            None => Point::default(),
        };
        self.drawn = at + offset;
        offset
    }
}

/// When the last drag a plugin followed ended, so the render that lands
/// it still glides.
#[derive(Default)]
struct DragEnded(Option<(SharedString, Instant)>);

impl Global for DragEnded {}

/// How long after a followed drag ends its plugin's nodes still glide: the
/// render that puts the pane where it was dropped (or, a drag given up,
/// back where it was) comes a frame or two later.
const AFTER_DRAG: Duration = Duration::from_millis(400);

/// `plugin`'s followed drag ended.
pub fn drag_ended(plugin: SharedString, cx: &mut App) {
    cx.set_global(DragEnded(Some((plugin, Instant::now()))));
}

/// Whether `plugin`'s nodes glide now: pane motion is on, and a drag it
/// follows is under way or just ended.
pub fn may_glide(plugin: &str, dragging: bool, cx: &App) -> bool {
    motion::panes(cx)
        && (dragging
            || cx
                .try_global::<DragEnded>()
                .and_then(|e| e.0.as_ref())
                .is_some_and(|(ended, at)| ended.as_ref() == plugin && at.elapsed() < AFTER_DRAG))
}

/// Forget the nodes not drawn since the last render, unless they may glide
/// (a pane lifted out of the layout by a drag comes back from where it
/// was). Called as the view renders again.
pub fn prune(tracks: &Tracks, keep_all: bool) {
    tracks.borrow_mut().retain(|_, track| std::mem::take(&mut track.seen) || keep_all);
}

/// A node that glides to its new place (see the module docs).
pub struct Glide {
    child: AnyElement,
    id: String,
    tracks: Tracks,
    glide: bool,
}

impl Glide {
    /// `glide`: a move starts a glide (else it jumps, and only where it is
    /// is noted).
    pub fn new(child: AnyElement, id: String, tracks: Tracks, glide: bool) -> Self {
        Glide { child, id, tracks, glide }
    }
}

impl Element for Glide {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let offset = {
            let mut tracks = self.tracks.borrow_mut();
            let track = tracks
                .entry(std::mem::take(&mut self.id))
                .or_insert_with(|| Track::new(bounds.origin));
            track.place(bounds.origin, self.glide, Instant::now())
        };
        if !offset.is_zero() {
            // The next frame draws it further along; the last one, at rest,
            // asks for none.
            #[expect(
                clippy::disallowed_methods,
                reason = "only while the glide moves: at rest (offset zero) it asks for no frame"
            )]
            window.request_animation_frame();
        }
        window.with_element_offset(offset, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn a_move_glides_from_where_it_was_and_arrives() {
        let start = Instant::now();
        let at = |x: f32| point(px(x), px(0.));
        let mut track = Track::new(at(0.));
        assert!(track.place(at(0.), true, start).is_zero(), "nothing moved");
        // Moved 100 px right: drawn where it was, then closer each frame.
        assert_eq!(track.place(at(100.), true, start), at(-100.));
        let mid = track.place(at(100.), true, start + motion::GLIDE / 2);
        assert!(mid.x > px(-100.) && mid.x < px(0.), "{mid:?}");
        assert!(track.place(at(100.), true, start + motion::GLIDE).is_zero(), "arrived");
        assert!(track.from.is_none());
    }

    #[test]
    fn a_move_in_mid_glide_starts_from_where_it_is_drawn() {
        let start = Instant::now();
        let at = |x: f32| point(px(x), px(0.));
        let mut track = Track::new(at(0.));
        track.place(at(100.), true, start);
        let half = start + motion::GLIDE / 2;
        let drawn = at(100.) + track.place(at(100.), true, half);
        // Sent back where it came from: no jump, it turns around from there.
        let offset = track.place(at(0.), true, half);
        assert_eq!(at(0.) + offset, drawn);
    }

    #[test]
    fn a_move_without_motion_jumps() {
        let start = Instant::now();
        let mut track = Track::new(point(px(0.), px(0.)));
        assert!(track.place(point(px(50.), px(20.)), false, start).is_zero());
        assert_eq!(track.drawn, point(px(50.), px(20.)));
    }
}
