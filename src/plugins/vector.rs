//! Vector scenes (`set-vector-scene`): shapes a plugin hands over once and an
//! `image("vector:<name>")` node draws in its box, stretched to fill it or
//! fitted inside it like a picture (`vector-fit`).
//!
//! A scene lives in the plugin instance's [`HostState`](super::runtime::HostState),
//! so it goes with the instance: a reload starts without the old build's
//! scenes, an unload drops them. Setting one is synchronous, so a scene set
//! while rendering is drawn in that same frame. Each scene carries a version
//! (from one counter for the whole app, so a new instance's never repeat an
//! old one's), and each view remembers the version it last painted under each
//! name: a change redraws only the views that show that name with an older
//! version ([`scene_changed`]), and setting the scene a plugin already has
//! changes nothing.
//!
//! Geometry is worked out in px ([`pieces`]) through a [`Frame`]. A `stretch`
//! scene's units are stretched to the box, x and y apart, while stroke widths,
//! dashes, radii and text sizes stay in px, so a stretched chart keeps thin
//! lines and round dots. A `contain` scene scales evenly, sizes included.
//! Colors are resolved as each frame paints, so they follow the theme.
//!
//! Text is shaped as it paints, over the other shapes. Hotspots draw only
//! while hovered. With `pan-zoom` the pointer pans and zooms the scene; that
//! state is the view's ([`Painted`]), so moving about redraws that view
//! alone, and never asks the plugin to render.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{
    AnyElement, App, Bounds, ContentMask, CursorStyle, DispatchPhase, EntityId, FillOptions,
    FillRule, Font, Hitbox, HitboxBehavior, IntoElement, LineCap, LineJoin, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Path, PathBuilder, PathStyle, PinchEvent, Pixels,
    Point, ScrollEvent, SharedString, StrokeOptions, Styled, TextAlign, TextRun, TextSystem,
    Window, canvas, fill, font, point, px, size,
};

use super::runtime::t;
use crate::ui::{fonts, theme};

/// What an `image` node's string starts with to show a scene.
pub const PREFIX: &str = "vector:";

/// A scene as the plugin set it, with its version.
#[derive(Debug)]
pub struct Stored {
    pub version: u64,
    pub scene: t::VectorScene,
}

/// The version for a scene just set. 0 is "no scene".
pub fn next_version() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A plugin instance's scenes, by name.
#[derive(Debug, Default)]
pub struct Scenes(HashMap<String, Arc<Stored>>);

impl Scenes {
    /// Set `name` to `scene`. False when it was that already: nothing to draw.
    /// Numbers compare bit for bit, so a scene with a NaN in it is the same
    /// as itself (`==` on floats would call it new on every render).
    pub fn set(&mut self, name: &str, scene: t::VectorScene) -> bool {
        if self.0.get(name).is_some_and(|old| same::scene(&old.scene, &scene)) {
            return false;
        }
        self.0.insert(name.to_owned(), Arc::new(Stored { version: next_version(), scene }));
        true
    }

    /// Forget `name`. False when there was no such scene.
    pub fn clear(&mut self, name: &str) -> bool {
        self.0.remove(name).is_some()
    }

    pub fn get(&self, name: &str) -> Option<Arc<Stored>> {
        self.0.get(name).cloned()
    }
}

/// The scene `name` of the instance serving `plugin`, if it set one.
pub fn lookup(plugin: &str, name: &str, cx: &App) -> Option<Arc<Stored>> {
    let instance = super::registry::instance(plugin, cx)?;
    // Busy only while the plugin itself runs, which never draws.
    let instance = instance.try_borrow().ok()?;
    instance.vector_scene(name)
}

/// Comparing scenes bit for bit (see [`Scenes::set`]).
mod same {
    use super::t;

    fn f(a: f32, b: f32) -> bool {
        a.to_bits() == b.to_bits()
    }

    fn pt(a: (f32, f32), b: (f32, f32)) -> bool {
        f(a.0, b.0) && f(a.1, b.1)
    }

    fn color(a: &t::Color, b: &t::Color) -> bool {
        match (a, b) {
            (t::Color::Faded((ta, oa)), t::Color::Faded((tb, ob))) => ta == tb && f(*oa, *ob),
            _ => a == b,
        }
    }

    fn option<T>(a: &Option<T>, b: &Option<T>, eq: impl Fn(&T, &T) -> bool) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    fn paint(a: &t::VectorPaint, b: &t::VectorPaint) -> bool {
        option(&a.fill, &b.fill, color)
            && option(&a.stroke, &b.stroke, color)
            && f(a.stroke_width, b.stroke_width)
            && option(&a.dash, &b.dash, |a, b| pt(*a, *b))
    }

    fn segment(a: &t::VectorSegment, b: &t::VectorSegment) -> bool {
        match (a, b) {
            (t::VectorSegment::LineTo(a), t::VectorSegment::LineTo(b)) => pt(*a, *b),
            (t::VectorSegment::CubicTo((a1, a2, a3)), t::VectorSegment::CubicTo((b1, b2, b3))) => {
                pt(*a1, *b1) && pt(*a2, *b2) && pt(*a3, *b3)
            }
            _ => false,
        }
    }

    fn shape(a: &t::VectorShape, b: &t::VectorShape) -> bool {
        match (a, b) {
            (t::VectorShape::Path(a), t::VectorShape::Path(b)) => {
                pt(a.start, b.start)
                    && a.closed == b.closed
                    && a.arrow == b.arrow
                    && paint(&a.paint, &b.paint)
                    && a.segments.len() == b.segments.len()
                    && a.segments.iter().zip(&b.segments).all(|(a, b)| segment(a, b))
            }
            (t::VectorShape::Rect(a), t::VectorShape::Rect(b)) => {
                pt((a.x, a.y), (b.x, b.y))
                    && pt((a.w, a.h), (b.w, b.h))
                    && f(a.radius, b.radius)
                    && paint(&a.paint, &b.paint)
            }
            (t::VectorShape::Circle(a), t::VectorShape::Circle(b)) => {
                pt((a.x, a.y), (b.x, b.y)) && f(a.radius, b.radius) && paint(&a.paint, &b.paint)
            }
            (t::VectorShape::Text(a), t::VectorShape::Text(b)) => {
                pt((a.x, a.y), (b.x, b.y))
                    && f(a.size, b.size)
                    && a.content == b.content
                    && color(&a.color, &b.color)
                    && a.weight == b.weight
                    && a.mono == b.mono
                    && a.align == b.align
            }
            (t::VectorShape::Hotspot(a), t::VectorShape::Hotspot(b)) => {
                pt((a.x, a.y), (b.x, b.y))
                    && pt((a.w, a.h), (b.w, b.h))
                    && f(a.radius, b.radius)
                    && a.action == b.action
                    && a.tooltip == b.tooltip
            }
            _ => false,
        }
    }

    pub fn scene(a: &t::VectorScene, b: &t::VectorScene) -> bool {
        a.fit == b.fit
            && pt((a.width, a.height), (b.width, b.height))
            && a.shapes.len() == b.shapes.len()
            && a.shapes.iter().zip(&b.shapes).all(|(a, b)| shape(a, b))
    }
}

// ---- Redrawing what shows a scene --------------------------------------------------

/// What one view painted under one name: the version, what it built (kept
/// while neither the scene, the box nor the view of it changes), and where
/// the user has moved about it.
#[derive(Default)]
pub struct Painted {
    version: Cell<u64>,
    /// A node built it since the view's last render (see [`Painted::take_drawn`]).
    drawn: Cell<bool>,
    /// What was built last, for up to two boxes: two nodes in one view can
    /// show the same scene at different sizes.
    cache: RefCell<Vec<Built>>,
    /// Each text shape's lines' widths at the text's own size, as
    /// `measure-text` gives them, for the scene version and font generation
    /// they're from: they change with the scene or fonts, never with the box,
    /// zoom or pan.
    rooms: RefCell<Option<(u64, u64, Rooms)>>,
    /// Where the user panned and zoomed to (`pan-zoom`).
    view: Cell<View>,
    /// The box it was painted in last, and the frame fitted to it: what
    /// pointer events and `vector-zoom` work from.
    placed: Cell<Option<(Bounds<Pixels>, Frame)>>,
    /// The hotspot under the pointer, by its place among the scene's shapes.
    hover: Cell<Option<usize>>,
    /// The left button is down on it.
    press: Cell<Option<Press>>,
}

#[derive(Clone, Copy, Debug)]
struct Press {
    /// Where it went down and where it is now, in window px.
    start: Pt,
    last: Pt,
    /// It moved far enough to be a drag (panning), not a click.
    dragged: bool,
}

struct ShapedLabelLine {
    at: Point<Pixels>,
    line_h: Pixels,
    shaped: gpui::ShapedLine,
}

struct Built {
    version: u64,
    bounds: Bounds<Pixels>,
    view: View,
    scale_factor_bits: u32,
    theme_gen: u64,
    fonts_gen: u64,
    paths: Rc<[(Path, t::Color)]>,
    labels: Rc<[ShapedLabelLine]>,
}

impl Painted {
    /// The version of the scene last painted (0 for none).
    pub fn version(&self) -> u64 {
        self.version.get()
    }

    /// A node showing it is being built.
    pub fn mark_drawn(&self) {
        self.drawn.set(true);
    }

    /// Whether a node showed it since this was last asked, and start over.
    /// A view asks as it renders, and forgets the names nothing showed: its
    /// list rows are built after its render returns, so "since the last
    /// render" covers those of the frame before.
    pub fn take_drawn(&self) -> bool {
        self.drawn.replace(false)
    }

    /// Do `op` (`vector-zoom`), as the pointer would. False when it changed
    /// nothing, or the scene hasn't been painted yet.
    pub fn apply(&self, op: t::VectorZoomOp) -> bool {
        let Some((bounds, fitted)) = self.placed.get() else {
            return false;
        };
        let ((x, y), (w, h)) = box_of(bounds);
        let centre = (x + w / 2., y + h / 2.);
        let view = self.view.get();
        let next = match op {
            t::VectorZoomOp::ZoomIn => view.zoom_at(ZOOM_STEP, centre, fitted.origin),
            t::VectorZoomOp::ZoomOut => view.zoom_at(1. / ZOOM_STEP, centre, fitted.origin),
            t::VectorZoomOp::Fit => View::default(),
            // The arrow says which way you look: the scene moves the other way.
            t::VectorZoomOp::PanLeft => view.pan_by((w * PAN_STEP, 0.)),
            t::VectorZoomOp::PanRight => view.pan_by((-w * PAN_STEP, 0.)),
            t::VectorZoomOp::PanUp => view.pan_by((0., h * PAN_STEP)),
            t::VectorZoomOp::PanDown => view.pan_by((0., -h * PAN_STEP)),
        };
        self.move_to(next)
    }

    /// Show the scene moved to `view`. False when it was there already.
    /// What's under the pointer is unknown until it moves again: a hotspot
    /// that slid away from it isn't highlighted any more.
    fn move_to(&self, view: View) -> bool {
        if self.view.replace(view) == view {
            return false;
        }
        self.hover.set(None);
        true
    }
}

/// The names of scenes a view shows, and what it painted under each.
pub type Shown = HashMap<String, Rc<Painted>>;

/// `plugin` set or cleared its scene `name`: redraw its views that show it
/// and painted another version. A view that rendered the new one already
/// (the plugin set it while rendering) is left alone.
pub fn scene_changed(plugin: &str, name: &str, cx: &mut App) {
    // And on the phones that show it.
    crate::remote::views::scene_changed(plugin, name, cx);
    let version = lookup(plugin, name, cx).map_or(0, |s| s.version);
    for view in super::screen::drawn_views(cx) {
        let stale = {
            let view = view.read(cx);
            view.plugin == plugin && view.painted_vector(name).is_some_and(|v| v != version)
        };
        if stale {
            view.update(cx, |_, cx| cx.notify());
        }
    }
}

/// `vector-zoom`: move about `plugin`'s scene `name` in each of its views
/// that shows it.
pub fn zoom(plugin: &str, name: &str, op: t::VectorZoomOp, cx: &mut App) {
    for view in super::screen::drawn_views(cx) {
        let moved = {
            let view = view.read(cx);
            view.plugin == plugin && view.vector_painted(name).is_some_and(|p| p.apply(op))
        };
        if moved {
            view.update(cx, |_, cx| cx.notify());
        }
    }
}

/// Runs a hotspot's action.
pub type ActionHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// What a node showing a scene does besides drawing it.
pub struct Behavior {
    /// `pan-zoom`: the pointer moves about it.
    pub pan_zoom: bool,
    /// The view it's in, redrawn when the pointer changes what it shows.
    pub view: EntityId,
    /// A click on a hotspot whose action isn't a link the app opens.
    pub on_action: ActionHandler,
}

/// How far the pointer moves before a press is a drag, in px.
const DRAG_SLOP: f32 = 3.;
const MIN_ZOOM: f32 = 0.2;
const MAX_ZOOM: f32 = 8.;
/// One press of a zoom key.
const ZOOM_STEP: f32 = 1.25;
/// One press of a pan key, as a share of the box.
const PAN_STEP: f32 = 0.15;

/// What the canvas works out before painting.
struct Prepared {
    stored: Arc<Stored>,
    frame: Frame,
    paths: Rc<[(Path, t::Color)]>,
    labels: Rc<[ShapedLabelLine]>,
    hitbox: Option<Hitbox>,
}

/// The element drawing `scene` (none: nothing) in its box, as its `fit`
/// says: with its text, and its hotspots and `pan-zoom` answering the
/// pointer.
pub fn element(scene: Option<Arc<Stored>>, painted: Rc<Painted>, behavior: Behavior) -> AnyElement {
    let interactive = behavior.pan_zoom
        || scene.as_ref().is_some_and(|s| {
            s.scene.shapes.iter().any(|shape| matches!(shape, t::VectorShape::Hotspot(_)))
        });
    let behavior = Rc::new(behavior);
    let prepare = {
        let painted = painted.clone();
        move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
            let Some(stored) = scene else {
                painted.version.set(0);
                painted.placed.set(None);
                return None;
            };
            painted.version.set(stored.version);
            let (origin, size) = box_of(bounds);
            let fitted = Frame::fit(&stored.scene, origin, size)?;
            painted.placed.set(Some((bounds, fitted)));
            let view = painted.view.get();
            let frame = fitted.viewed(view);
            let scale_factor_bits = window.scale_factor().to_bits();
            let theme_gen = theme::generation();
            let fonts_gen = fonts::generation();
            let mut cache = painted.cache.borrow_mut();
            cache.retain(|built| built.version == stored.version);
            let (paths, labels) = match cache.iter().find(|b| {
                b.bounds == bounds
                    && b.view == view
                    && b.scale_factor_bits == scale_factor_bits
                    && b.theme_gen == theme_gen
                    && b.fonts_gen == fonts_gen
            }) {
                Some(built) => (built.paths.clone(), built.labels.clone()),
                None => {
                    let paths: Rc<[_]> = pieces_in(&stored.scene, &frame)
                        .into_iter()
                        .filter_map(|piece| Some((piece.to_path()?, piece.color)))
                        .collect();
                    let rooms = {
                        let mut rooms = painted.rooms.borrow_mut();
                        match &*rooms {
                            Some((version, fg, rooms))
                                if *version == stored.version && *fg == fonts_gen =>
                            {
                                rooms.clone()
                            }
                            _ => {
                                let made = text_rooms(&stored.scene, cx);
                                *rooms = Some((stored.version, fonts_gen, made.clone()));
                                made
                            }
                        }
                    };
                    let labels =
                        shape_labels(&labels_in(&stored.scene, &frame, &rooms), bounds, window);
                    if cache.len() >= 2 {
                        cache.remove(0);
                    }
                    cache.push(Built {
                        version: stored.version,
                        bounds,
                        view,
                        scale_factor_bits,
                        theme_gen,
                        fonts_gen,
                        paths: paths.clone(),
                        labels: labels.clone(),
                    });
                    (paths, labels)
                }
            };
            let hitbox = interactive.then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal));
            Some(Prepared { stored, frame, paths, labels, hitbox })
        }
    };
    let paint = move |bounds: Bounds<Pixels>,
                      prepared: Option<Prepared>,
                      window: &mut Window,
                      cx: &mut App| {
        let Some(p) = prepared else { return };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for (path, color) in p.paths.iter() {
                window.paint_path(path.clone(), super::view::resolve_color(color));
            }
            for label in p.labels.iter() {
                // Only fails when a glyph can't be rasterized; the rest still draws.
                label.shaped.paint(label.at, label.line_h, TextAlign::Left, None, window, cx).ok();
            }
            let Some(hitbox) = p.hitbox else { return };
            let hovered = painted.hover.get().and_then(|ix| spot(&p.stored.scene, &p.frame, ix));
            if let Some(spot) = hovered.as_ref().filter(|s| s.clickable) {
                paint_highlight(spot, window);
                window.set_cursor_style(CursorStyle::PointingHand, &hitbox);
            } else {
                if let Some(spot) = hovered.as_ref().filter(|s| !s.tooltip.is_empty()) {
                    paint_hover_tint(spot, window);
                }
                if painted.press.get().is_some_and(|press| press.dragged) {
                    window.set_cursor_style(CursorStyle::ClosedHand, &hitbox);
                }
            }
            if let Some(spot) = hovered.filter(|s| !s.tooltip.is_empty()) {
                paint_tooltip(&spot, bounds, window, cx);
            }
            listen(&p.stored, &painted, &behavior, hitbox, window);
        });
    };
    canvas(prepare, paint).size_full().into_any_element()
}

/// A box's origin and size, in px.
fn box_of(bounds: Bounds<Pixels>) -> (Pt, Pt) {
    (
        (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
        (f32::from(bounds.size.width), f32::from(bounds.size.height)),
    )
}

fn pt_of(p: Point<Pixels>) -> Pt {
    (f32::from(p.x), f32::from(p.y))
}

/// Where the scene is now, for the pointer's position.
fn frame_of(painted: &Painted) -> Option<Frame> {
    painted.placed.get().map(|(_, fitted)| fitted.viewed(painted.view.get()))
}

/// The pointer's work on a scene: hovering hotspots, clicking them, and with
/// `pan-zoom`, dragging, scrolling and pinching. Each change redraws the
/// view, not the plugin: the scene is the same.
fn listen(
    stored: &Arc<Stored>,
    painted: &Rc<Painted>,
    behavior: &Rc<Behavior>,
    hitbox: Hitbox,
    window: &mut Window,
) {
    let view = behavior.view;
    let pan_zoom = behavior.pan_zoom;
    {
        let (stored, painted, hitbox) = (stored.clone(), painted.clone(), hitbox.clone());
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let at = pt_of(e.position);
            let mut changed = false;
            if let Some(mut press) = painted.press.get() {
                if e.pressed_button == Some(MouseButton::Left) {
                    let moved = (at.0 - press.start.0).hypot(at.1 - press.start.1);
                    if pan_zoom && (press.dragged || moved > DRAG_SLOP) {
                        let to =
                            painted.view.get().pan_by((at.0 - press.last.0, at.1 - press.last.1));
                        painted.move_to(to);
                        press.dragged = true;
                        changed = true;
                    }
                    press.last = at;
                    painted.press.set(Some(press));
                } else {
                    // Released somewhere we didn't hear about.
                    painted.press.set(None);
                }
            }
            let dragging = painted.press.get().is_some_and(|p| p.dragged);
            let hover = match frame_of(&painted) {
                Some(frame) if !dragging && hitbox.is_hovered(window) => {
                    spot_at(&stored.scene, &frame, at)
                }
                _ => None,
            };
            if painted.hover.replace(hover) != hover {
                changed = true;
            }
            if changed {
                cx.notify(view);
            }
        });
    }
    {
        let (painted, hitbox) = (painted.clone(), hitbox.clone());
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || e.button != MouseButton::Left
                || !hitbox.is_hovered(window)
            {
                return;
            }
            let at = pt_of(e.position);
            if pan_zoom && e.click_count == 2 {
                painted.press.set(None);
                cx.stop_propagation();
                if painted.move_to(View::default()) {
                    cx.notify(view);
                }
                return;
            }
            painted.press.set(Some(Press { start: at, last: at, dragged: false }));
            // Hotspots and panning are ours: not a selection, nor a parent's click.
            if pan_zoom || painted.hover.get().is_some() {
                cx.stop_propagation();
            }
        });
    }
    {
        let (stored, painted, behavior, hitbox) =
            (stored.clone(), painted.clone(), behavior.clone(), hitbox.clone());
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
                return;
            }
            let Some(press) = painted.press.take() else { return };
            if press.dragged {
                cx.notify(view);
                return;
            }
            if !hitbox.is_hovered(window) {
                return;
            }
            let Some(frame) = frame_of(&painted) else { return };
            let Some(ix) = spot_at(&stored.scene, &frame, pt_of(e.position)) else { return };
            if let Some(t::VectorShape::Hotspot(spot)) = stored.scene.shapes.get(ix) {
                cx.stop_propagation();
                follow(&spot.action, &behavior, window, cx);
            }
        });
    }
    if !pan_zoom {
        return;
    }
    {
        let (painted, hitbox) = (painted.clone(), hitbox.clone());
        window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                return;
            }
            let Some((_, fitted)) = painted.placed.get() else { return };
            let delta = pt_of(e.delta.pixel_delta(px(16.)));
            let now = painted.view.get();
            let next = if super::keys::secondary(e.modifiers) {
                // ⌘-scroll zooms: away from you, in.
                now.zoom_at((delta.1 / 200.).exp(), pt_of(e.position), fitted.origin)
            } else {
                now.pan_by(delta)
            };
            cx.stop_propagation();
            if painted.move_to(next) {
                cx.notify(view);
            }
        });
    }
    {
        let painted = painted.clone();
        window.on_mouse_event(move |e: &PinchEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                return;
            }
            let Some((_, fitted)) = painted.placed.get() else { return };
            let now = painted.view.get();
            let next = now.zoom_at(1. + e.delta, pt_of(e.position), fitted.origin);
            cx.stop_propagation();
            if painted.move_to(next) {
                cx.notify(view);
            }
        });
    }
}

/// A hotspot was clicked: open its app reference or web address, or hand
/// its action to the plugin.
fn follow(action: &str, behavior: &Behavior, window: &mut Window, cx: &mut App) {
    if action.is_empty() {
        return;
    }
    if crate::ui::markdown::opens_itself(action) {
        crate::ui::markdown::follow_link(action, None, window, cx);
    } else {
        (behavior.on_action)(action, window, cx);
    }
}

// ---- Moving about -------------------------------------------------------------------

/// Where the user moved a `pan-zoom` scene: `zoom` times its fitted size,
/// shifted `pan` px from where it fits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f32,
    pub pan: Pt,
}

impl Default for View {
    fn default() -> Self {
        View { zoom: 1., pan: (0., 0.) }
    }
}

impl View {
    /// Zoomed by `factor` about `at` (window px), which stays where it is.
    /// `origin` is where the fitted scene's (0, 0) is.
    pub fn zoom_at(self, factor: f32, at: Pt, origin: Pt) -> View {
        if !factor.is_finite() || factor <= 0. || !(at.0.is_finite() && at.1.is_finite()) {
            return self;
        }
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let k = zoom / self.zoom;
        let rel = (at.0 - origin.0, at.1 - origin.1);
        View { zoom, pan: (rel.0 - (rel.0 - self.pan.0) * k, rel.1 - (rel.1 - self.pan.1) * k) }
    }

    /// Moved by `delta` px.
    pub fn pan_by(self, delta: Pt) -> View {
        if !(delta.0.is_finite() && delta.1.is_finite()) {
            return self;
        }
        View { pan: (self.pan.0 + delta.0, self.pan.1 + delta.1), ..self }
    }
}

/// How scene units land on the screen: where (0, 0) goes, px per unit
/// along x and y, and px per unit of size (strokes, radii, text): 1 in a
/// `stretch` scene, whose sizes are px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub origin: Pt,
    pub sx: f32,
    pub sy: f32,
    pub unit: f32,
    /// A `contain` scene: its sizes scale with zoom too.
    contain: bool,
}

impl Frame {
    /// The scene fitted to a box at `origin` of `size` px, as its `fit`
    /// says. None for a scene or box with no area.
    pub fn fit(scene: &t::VectorScene, origin: Pt, size: Pt) -> Option<Frame> {
        let ok = |v: f32| v.is_finite() && v > 0.;
        if !ok(scene.width) || !ok(scene.height) || !ok(size.0) || !ok(size.1) {
            return None;
        }
        let (sx, sy) = (size.0 / scene.width, size.1 / scene.height);
        Some(match scene.fit {
            t::VectorFit::Stretch => Frame { origin, sx, sy, unit: 1., contain: false },
            t::VectorFit::Contain => {
                let s = sx.min(sy);
                let origin = (
                    origin.0 + (size.0 - scene.width * s) / 2.,
                    origin.1 + (size.1 - scene.height * s) / 2.,
                );
                Frame { origin, sx: s, sy: s, unit: s, contain: true }
            }
        })
    }

    /// Moved about as `view` says.
    fn viewed(self, view: View) -> Frame {
        Frame {
            origin: (self.origin.0 + view.pan.0, self.origin.1 + view.pan.1),
            sx: self.sx * view.zoom,
            sy: self.sy * view.zoom,
            unit: if self.contain { self.unit * view.zoom } else { self.unit },
            contain: self.contain,
        }
    }

    fn map(&self, (x, y): Pt) -> Pt {
        (self.origin.0 + x * self.sx, self.origin.1 + y * self.sy)
    }
}

// ---- Text and hotspots --------------------------------------------------------------

/// A text shape placed in px.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    /// Where its lines start, centre or end (`align`); the middle of the block.
    pub at: Pt,
    /// Font size, px.
    pub size: f32,
    pub lines: Vec<SharedString>,
    /// Each line's room, px: as wide as `measure-text` said it would be,
    /// scaled with the scene. A line that shapes wider is drawn smaller to
    /// fit, so text stays inside the box its plugin measured it for.
    pub room: Vec<f32>,
    pub color: t::Color,
    pub weight: t::Weight,
    pub mono: bool,
    pub align: t::VectorAlign,
}

/// Lines are this many times the font size apart (as `measure-text` says).
pub const LINE_HEIGHT: f32 = 1.25;

/// The largest text drawn, in px: zoomed further, it stops growing.
const MAX_TEXT: f32 = 256.;

/// A text size in px rounded to one of twelve steps an octave (about 6%
/// apart), so zooming shapes and rasterizes glyphs at a few dozen sizes, not
/// a new one each frame. None for one too small to read or not a number.
fn text_px(size: f32) -> Option<f32> {
    if !(size >= 2. && size.is_finite()) {
        return None;
    }
    Some(2f32.powf((size.min(MAX_TEXT).log2() * 12.).round() / 12.))
}

/// Each text shape's lines' widths at its own size, one entry per text shape.
type Rooms = Rc<[Vec<f32>]>;

/// Each text shape's lines' widths at the text's own size, as
/// `measure-text` gives them: one entry per text shape, in order.
fn text_rooms(scene: &t::VectorScene, cx: &App) -> Rooms {
    let system = cx.text_system();
    scene
        .shapes
        .iter()
        .filter_map(|shape| match shape {
            t::VectorShape::Text(text) => {
                let font = label_font(text.weight, text.mono);
                Some(
                    text.content.lines().map(|l| line_width(system, &font, text.size, l)).collect(),
                )
            }
            _ => None,
        })
        .collect()
}

/// The size to draw a line at when, shaped at `size`, it's `shaped` px wide
/// but has only `room`: none when it fits. Wider than measured happens (the
/// font runs wider at small sizes, the size rounded up a step); the smaller
/// size is rounded *down* onto `text_px`'s steps, so zooming still meets
/// only a few dozen sizes.
fn fit_size(size: f32, room: f32, shaped: f32) -> Option<f32> {
    if !(shaped > room + 0.5 && room > 0. && size.is_finite()) {
        return None;
    }
    let want = size * room / shaped;
    (want.is_finite() && want > 0.).then(|| 2f32.powf((want.log2() * 12.).floor() / 12.))
}

/// The scene's text, in px, in order. Leaves out what's too small to read
/// (zoomed far out) and what isn't a number. `rooms` has each text shape's
/// line widths at its own size (`text_rooms`).
pub fn labels_in(scene: &t::VectorScene, frame: &Frame, rooms: &[Vec<f32>]) -> Vec<Label> {
    let mut out = Vec::new();
    let texts = scene.shapes.iter().filter_map(|shape| match shape {
        t::VectorShape::Text(text) => Some(text),
        _ => None,
    });
    for (nth, text) in texts.enumerate() {
        let at = frame.map((text.x, text.y));
        let Some(size) = text_px(text.size * frame.unit) else { continue };
        if !(at.0.is_finite() && at.1.is_finite()) {
            continue;
        }
        if text.content.trim().is_empty() {
            continue;
        }
        let room = rooms
            .get(nth)
            .map_or_else(Vec::new, |widths| widths.iter().map(|w| w * frame.unit).collect());
        out.push(Label {
            at,
            size,
            room,
            lines: text.content.lines().map(|l| SharedString::from(l.to_owned())).collect(),
            color: text.color.clone(),
            weight: text.weight,
            mono: text.mono,
            align: text.align,
        });
    }
    out
}

fn label_font(weight: t::Weight, mono: bool) -> Font {
    let mut f = font(if mono { fonts::mono() } else { fonts::ui() });
    f.weight = super::view::font_weight(weight);
    f
}

fn shape_labels(
    labels: &[Label],
    bounds: Bounds<Pixels>,
    window: &mut Window,
) -> Rc<[ShapedLabelLine]> {
    let mut out = Vec::new();
    let top_bound = f32::from(bounds.origin.y);
    let bottom_bound = f32::from(bounds.bottom());
    for label in labels {
        let line_h = label.size * LINE_HEIGHT;
        let height = line_h * label.lines.len() as f32;
        let top = label.at.1 - height / 2.;
        // Off the box altogether (zoomed in): nothing to shape.
        if top > bottom_bound || top + height < top_bound {
            continue;
        }
        let color = super::view::resolve_color(&label.color);
        let font = label_font(label.weight, label.mono);
        for (i, line) in label.lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let run = TextRun {
                len: line.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut shaped = window.text_system().shape_line(
                line.clone(),
                px(label.size),
                std::slice::from_ref(&run),
                None,
            );
            let room = label.room.get(i).copied().unwrap_or(f32::INFINITY);
            if let Some(size) = fit_size(label.size, room, f32::from(shaped.width)) {
                shaped = window.text_system().shape_line(line.clone(), px(size), &[run], None);
            }
            let width = f32::from(shaped.width);
            let x = match label.align {
                t::VectorAlign::Start => label.at.0,
                t::VectorAlign::Center => label.at.0 - width / 2.,
                t::VectorAlign::End => label.at.0 - width,
            };
            let y = top + line_h * i as f32;
            out.push(ShapedLabelLine { at: point(px(x), px(y)), line_h: px(line_h), shaped });
        }
    }
    out.into()
}

/// `measure-text`: each text's (width, height) in px at actual size, laid
/// out as `paint_label` lays it out. Widths add up each character's
/// advance, so they can run a touch wider than the shaped line (kerning).
/// Emoji and East Asian characters, which the UI font lacks and drawing
/// takes from another font, count as wide as they'll be drawn.
pub fn measure(texts: &[t::TextMeasure], cx: &App) -> Vec<(f32, f32)> {
    let system = cx.text_system();
    texts
        .iter()
        .map(|text| {
            let font = label_font(text.weight, text.mono);
            let lines: Vec<&str> = text.content.lines().collect();
            let width = lines
                .iter()
                .map(|line| line_width(system, &font, text.size, line))
                .fold(0., f32::max);
            let size = if text.size.is_finite() && text.size > 0. { text.size } else { 0. };
            (width, size * LINE_HEIGHT * lines.len().max(1) as f32)
        })
        .collect()
}

/// How wide one line of text is at `size` in `font`, as `measure-text` says.
fn line_width(system: &TextSystem, font: &Font, size: f32, line: &str) -> f32 {
    let size = if size.is_finite() && size > 0. { size } else { 0. };
    let id = system.resolve_font(font);
    line.chars()
        .map(|ch| {
            let own = system.advance(id, px(size), ch).ok().map(|a| f32::from(a.width));
            match (wide(ch), own) {
                (Some(em), own) => own.unwrap_or(0.).max(em * size),
                (None, Some(own)) => own,
                // A character the font can't measure: about an average one.
                (None, None) => size * 0.6,
            }
        })
        .sum()
}

/// How many ems wide a character drawn from a fallback font is, for the
/// emoji and East Asian ranges; None for the rest.
fn wide(ch: char) -> Option<f32> {
    match u32::from(ch) {
        // Emoji and pictographs, symbols and dingbats.
        0x1F300..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF => Some(1.2),
        // Hangul Jamo, CJK and kana, Hangul syllables, compatibility forms,
        // fullwidth forms, and the supplementary ideographs.
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x3FFFD => Some(1.),
        _ => None,
    }
}

/// A hotspot placed in px.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub min: Pt,
    pub max: Pt,
    pub radius: f32,
    pub tooltip: String,
    /// It does something when clicked (its action isn't empty): highlighted
    /// with the accent color and given a pointing hand while hovered. Otherwise
    /// its tooltip shows with a subtle hover tint on the mark.
    pub clickable: bool,
}

/// Bounding box of shape `ix` if it's a hotspot, placed in px (no tooltip clone).
fn spot_bounds(scene: &t::VectorScene, frame: &Frame, ix: usize) -> Option<(Pt, Pt)> {
    let t::VectorShape::Hotspot(h) = scene.shapes.get(ix)? else { return None };
    let (a, b) = (frame.map((h.x, h.y)), frame.map((h.x + h.w, h.y + h.h)));
    [a.0, a.1, b.0, b.1]
        .iter()
        .all(|v| v.is_finite())
        .then(|| ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1))))
}

/// Shape `ix`, if it's a hotspot, placed.
fn spot(scene: &t::VectorScene, frame: &Frame, ix: usize) -> Option<Spot> {
    let (min, max) = spot_bounds(scene, frame, ix)?;
    let t::VectorShape::Hotspot(h) = scene.shapes.get(ix)? else { return None };
    Some(Spot {
        min,
        max,
        radius: (h.radius * frame.unit).max(0.),
        tooltip: h.tooltip.clone(),
        clickable: !h.action.is_empty(),
    })
}

/// The topmost hotspot at `p` (px), by its place among the shapes.
pub fn spot_at(scene: &t::VectorScene, frame: &Frame, p: Pt) -> Option<usize> {
    (0..scene.shapes.len()).rev().find(|&ix| {
        spot_bounds(scene, frame, ix)
            .is_some_and(|(min, max)| p.0 >= min.0 && p.0 <= max.0 && p.1 >= min.1 && p.1 <= max.1)
    })
}

fn paint_spot_frame(
    spot: &Spot,
    fill: t::Color,
    stroke: t::Color,
    stroke_width: f32,
    window: &mut Window,
) {
    let r = spot.radius.min((spot.max.0 - spot.min.0).min(spot.max.1 - spot.min.1) / 2.);
    let outline = rounded_rect(spot.min.0, spot.min.1, spot.max.0, spot.max.1, r);
    let fill_piece = Piece { ink: Ink::Fill, color: fill, cmds: outline.clone() };
    let stroke_piece = Piece {
        ink: Ink::Stroke { width: stroke_width, dash: None, round: false },
        color: stroke,
        cmds: outline,
    };
    for piece in [fill_piece, stroke_piece] {
        if let Some(path) = piece.to_path() {
            window.paint_path(path, super::view::resolve_color(&piece.color));
        }
    }
}

fn paint_highlight(spot: &Spot, window: &mut Window) {
    paint_spot_frame(
        spot,
        t::Color::Faded(("accent".into(), 0.10)),
        t::Color::Token("accent".into()),
        1.5,
        window,
    );
}

fn paint_hover_tint(spot: &Spot, window: &mut Window) {
    paint_spot_frame(
        spot,
        t::Color::Faded(("text".into(), 0.08)),
        t::Color::Faded(("text".into(), 0.22)),
        1.,
        window,
    );
}

/// A hotspot's tooltip: over it (or under when there's no room above),
/// centred on the mark and kept inside the box. Lines of `key: value` draw
/// as a two-column table (muted key left, medium value right).
fn paint_tooltip(spot: &Spot, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    const SIZE: f32 = 11.5;
    const PAD: (f32, f32) = (10., 7.);
    const ROW_GAP: f32 = 2.;
    const KV_GAP: f32 = 14.;
    /// A tooltip shows at most this many lines (`\n` breaks them)…
    const MAX_LINES: usize = 12;
    let line_h = SIZE * LINE_HEIGHT;
    let step = line_h + ROW_GAP;
    // …and no more than fit in the box (the scene's clip would cut them off);
    // an ellipsis says some were left out.
    let fits =
        ((f32::from(bounds.size.height) - PAD.1 * 2. + ROW_GAP) / step).floor().max(1.) as usize;
    let room = fits.min(MAX_LINES);
    let mut lines: Vec<&str> = spot.tooltip.lines().collect();
    if lines.len() > room {
        lines.truncate(room - 1);
        lines.push("…");
    }
    let regular_font = font(fonts::ui());
    let mut value_font = font(fonts::ui());
    value_font.weight = gpui::FontWeight::MEDIUM;
    struct Row {
        left: gpui::ShapedLine,
        right: Option<gpui::ShapedLine>,
    }
    let structured = lines.len() > 1
        && lines.iter().any(|l| l.split_once(": ").is_some_and(|(k, _)| !k.is_empty()));
    let shape_text = |text: &str, font: &Font, color: gpui::Hsla, window: &mut Window| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window.text_system().shape_line(text.to_owned().into(), px(SIZE), &[run], None)
    };
    let rows: Vec<Row> = lines
        .into_iter()
        .map(|line| {
            if structured
                && let Some((k, v)) = line.split_once(": ")
                && !k.is_empty()
            {
                Row {
                    left: shape_text(k, &regular_font, theme::text_muted(), window),
                    right: Some(shape_text(v, &value_font, theme::text(), window)),
                }
            } else {
                Row { left: shape_text(line, &regular_font, theme::text(), window), right: None }
            }
        })
        .collect();
    let mut max_k: f32 = 0.;
    let mut max_v: f32 = 0.;
    let mut max_plain: f32 = 0.;
    for r in &rows {
        if let Some(v) = &r.right {
            max_k = max_k.max(f32::from(r.left.width));
            max_v = max_v.max(f32::from(v.width));
        } else {
            max_plain = max_plain.max(f32::from(r.left.width));
        }
    }
    let content_w = max_plain.max(if max_k > 0. { max_k + KV_GAP + max_v } else { 0. });
    let content_h = if rows.is_empty() {
        0.
    } else {
        line_h * rows.len() as f32 + ROW_GAP * (rows.len() - 1) as f32
    };
    let (w, h) = (content_w + PAD.0 * 2., content_h + PAD.1 * 2.);
    let ((bx, by), (bw, bh)) = box_of(bounds);
    let above = spot.min.1 - 8. - h;
    let below = spot.max.1 + 8.;
    let y = if above >= by {
        above
    } else if below + h <= by + bh {
        below
    } else {
        above.max(by)
    };
    let cx_spot = (spot.min.0 + spot.max.0) / 2.;
    let x = (cx_spot - w / 2.).clamp(bx + 2., (bx + bw - w - 2.).max(bx + 2.));
    let rect = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(
        fill(rect, theme::surface_raised())
            .corner_radii(px(8.))
            .border_widths(px(1.))
            .border_color(theme::border_strong()),
    );
    for (i, row) in rows.iter().enumerate() {
        let ry = y + PAD.1 + step * i as f32;
        // As for labels: only a glyph that can't be rasterized fails.
        let _ = row.left.paint(
            point(px(x + PAD.0), px(ry)),
            px(line_h),
            TextAlign::Left,
            None,
            window,
            cx,
        );
        if let Some(v) = &row.right {
            let vx = x + w - PAD.0 - f32::from(v.width);
            let _ = v.paint(point(px(vx), px(ry)), px(line_h), TextAlign::Left, None, window, cx);
        }
    }
}

// ---- Geometry, in px ----------------------------------------------------------------

type Pt = (f32, f32);

/// A path command, in px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Move(Pt),
    Line(Pt),
    /// Two control points, then the end point.
    Cubic(Pt, Pt, Pt),
    Close,
}

/// How a piece is painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ink {
    Fill,
    Stroke {
        width: f32,
        dash: Option<(f32, f32)>,
        /// Round caps and joins (open paths), else butt caps and miters.
        round: bool,
    },
}

/// One fill or stroke to paint.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub ink: Ink,
    pub color: t::Color,
    pub cmds: Vec<Cmd>,
}

impl Piece {
    fn to_path(&self) -> Option<Path> {
        let mut builder = match self.ink {
            Ink::Fill => PathBuilder::fill()
                .with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero })),
            Ink::Stroke { width, dash, round } => {
                let (line_cap, line_join) = if round {
                    (LineCap::Round, LineJoin::Round)
                } else {
                    (LineCap::Butt, LineJoin::Miter)
                };
                let builder =
                    PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
                        line_width: width,
                        line_cap,
                        line_join,
                        ..Default::default()
                    }));
                match dash {
                    Some((on, off)) => builder.dash_array(&[px(on), px(off)]),
                    None => builder,
                }
            }
        };
        let at = |(x, y): Pt| point(px(x), px(y));
        for cmd in &self.cmds {
            match *cmd {
                Cmd::Move(p) => builder.move_to(at(p)),
                Cmd::Line(p) => builder.line_to(at(p)),
                Cmd::Cubic(c1, c2, p) => builder.cubic_bezier_to(at(p), at(c1), at(c2)),
                Cmd::Close => builder.close(),
            }
        }
        builder.build().ok()
    }
}

/// How far a cubic's control points sit along the tangent to draw a quarter
/// circle.
const KAPPA: f32 = 0.552_284_8;

/// The scene's pieces for a box at `origin` of `size` px, fitted as its
/// `fit` says, in paint order (text and hotspots are drawn apart). Nothing
/// for a scene with no area, and no shape with a coordinate that isn't a
/// number.
#[cfg(test)]
pub fn pieces(scene: &t::VectorScene, origin: Pt, size: Pt) -> Vec<Piece> {
    Frame::fit(scene, origin, size).map_or_else(Vec::new, |frame| pieces_in(scene, &frame))
}

/// The scene's pieces placed by `frame`.
pub fn pieces_in(scene: &t::VectorScene, frame: &Frame) -> Vec<Piece> {
    let map = |p: Pt| frame.map(p);
    let unit = frame.unit;
    let mut out = Vec::new();
    for shape in &scene.shapes {
        let start = out.len();
        match shape {
            t::VectorShape::Path(path) => push_path(path, map, unit, &mut out),
            t::VectorShape::Rect(rect) => {
                let (x0, y0) = map((rect.x, rect.y));
                let (x1, y1) = map((rect.x + rect.w, rect.y + rect.h));
                // Before the radius: `clamp` panics on a NaN bound.
                if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
                    continue;
                }
                let (x0, x1) = (x0.min(x1), x0.max(x1));
                let (y0, y1) = (y0.min(y1), y0.max(y1));
                // A NaN radius is 0 (`max` drops a NaN).
                let r = (rect.radius * unit).max(0.).min((x1 - x0).min(y1 - y0) / 2.);
                push_closed(rounded_rect(x0, y0, x1, y1, r), &rect.paint, unit, &mut out);
            }
            t::VectorShape::Circle(circle) => {
                let r = circle.radius * unit;
                if r > 0. {
                    let outline = ellipse(map((circle.x, circle.y)), r);
                    push_closed(outline, &circle.paint, unit, &mut out);
                }
            }
            // Drawn apart: text over the shapes, hotspots only when hovered.
            t::VectorShape::Text(_) | t::VectorShape::Hotspot(_) => {}
        }
        // A NaN would make the whole path fail to build; an infinity, worse.
        if out[start..].iter().any(|p| !p.cmds.iter().all(finite)) {
            out.truncate(start);
        }
    }
    out
}

fn finite(cmd: &Cmd) -> bool {
    let f = |(x, y): Pt| x.is_finite() && y.is_finite();
    match *cmd {
        Cmd::Move(p) | Cmd::Line(p) => f(p),
        Cmd::Cubic(a, b, c) => f(a) && f(b) && f(c),
        Cmd::Close => true,
    }
}

/// The stroke, if it draws one: a color and a width over 0, in px (`unit`
/// px to each unit of size).
fn stroke_of(paint: &t::VectorPaint, unit: f32) -> Option<(&t::Color, f32)> {
    let color = paint.stroke.as_ref()?;
    let width = paint.stroke_width * unit;
    (width > 0. && width.is_finite()).then_some((color, width))
}

/// A dash pattern GPUI can draw, in px: both lengths over 0.
fn dash_of(paint: &t::VectorPaint, unit: f32) -> Option<(f32, f32)> {
    paint
        .dash
        .map(|(on, off)| (on * unit, off * unit))
        .filter(|&(on, off)| on > 0. && off > 0. && on.is_finite() && off.is_finite())
}

/// A closed outline: its fill, then its stroke.
fn push_closed(cmds: Vec<Cmd>, paint: &t::VectorPaint, unit: f32, out: &mut Vec<Piece>) {
    if let Some(color) = &paint.fill {
        out.push(Piece { ink: Ink::Fill, color: color.clone(), cmds: cmds.clone() });
    }
    if let Some((color, width)) = stroke_of(paint, unit) {
        let ink = Ink::Stroke { width, dash: dash_of(paint, unit), round: false };
        out.push(Piece { ink, color: color.clone(), cmds });
    }
}

fn push_path(path: &t::VectorPath, map: impl Fn(Pt) -> Pt, unit: f32, out: &mut Vec<Piece>) {
    let mut cmds = vec![Cmd::Move(map(path.start))];
    cmds.extend(path.segments.iter().map(|seg| match *seg {
        t::VectorSegment::LineTo(p) => Cmd::Line(map(p)),
        t::VectorSegment::CubicTo((c1, c2, p)) => Cmd::Cubic(map(c1), map(c2), map(p)),
    }));
    if path.closed {
        cmds.push(Cmd::Close);
        return push_closed(cmds, &path.paint, unit, out);
    }
    let Some((color, width)) = stroke_of(&path.paint, unit) else {
        return;
    };
    let head = if path.arrow { arrowhead(&mut cmds, width) } else { None };
    let dash = dash_of(&path.paint, unit);
    // Dashes get butt ends, so they're as long as asked.
    let ink = Ink::Stroke { width, dash, round: dash.is_none() };
    out.push(Piece { ink, color: color.clone(), cmds });
    if let Some(head) = head {
        out.push(Piece { ink: Ink::Fill, color: color.clone(), cmds: head });
    }
}

/// How long an arrowhead is, and how wide either side of the line, for a
/// stroke of `width` px.
pub fn arrow_size(width: f32) -> (f32, f32) {
    (4.5 * width + 3., 2. * width + 1.5)
}

/// The arrowhead (a filled triangle) at the end of `cmds`, pointing along
/// the last segment. The line is pulled back into the head so its end
/// doesn't show past the tip. None when the path doesn't go anywhere.
fn arrowhead(cmds: &mut [Cmd], width: f32) -> Option<Vec<Cmd>> {
    let len = |(x, y): Pt| (x * x + y * y).sqrt();
    let sub = |a: Pt, b: Pt| (a.0 - b.0, a.1 - b.1);
    let n = cmds.len();
    if n < 2 {
        return None;
    }
    let prev = match cmds[n - 2] {
        Cmd::Move(p) | Cmd::Line(p) | Cmd::Cubic(_, _, p) => p,
        Cmd::Close => return None,
    };
    let (tip, from) = match cmds[n - 1] {
        Cmd::Line(p) => (p, vec![prev]),
        // The tangent at the end: towards the end from the last control
        // point that isn't on it.
        Cmd::Cubic(c1, c2, p) => (p, vec![c2, c1, prev]),
        Cmd::Move(_) | Cmd::Close => return None,
    };
    let back = from.into_iter().map(|q| sub(tip, q)).find(|d| len(*d) > 1e-3)?;
    let dir = (back.0 / len(back), back.1 / len(back));
    let (length, half) = arrow_size(width);
    let base = (tip.0 - dir.0 * length, tip.1 - dir.1 * length);
    let normal = (-dir.1 * half, dir.0 * half);
    // Into the head far enough that the line, round end and all, is inside it.
    let pull = (dir.0 * length * 0.6, dir.1 * length * 0.6);
    let pulled = |p: Pt| (p.0 - pull.0, p.1 - pull.1);
    cmds[n - 1] = match cmds[n - 1] {
        Cmd::Cubic(c1, c2, p) => Cmd::Cubic(c1, pulled(c2), pulled(p)),
        _ => Cmd::Line(pulled(tip)),
    };
    Some(vec![
        Cmd::Move(tip),
        Cmd::Line((base.0 + normal.0, base.1 + normal.1)),
        Cmd::Line((base.0 - normal.0, base.1 - normal.1)),
        Cmd::Close,
    ])
}

fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Vec<Cmd> {
    if r <= 0. {
        return vec![
            Cmd::Move((x0, y0)),
            Cmd::Line((x1, y0)),
            Cmd::Line((x1, y1)),
            Cmd::Line((x0, y1)),
            Cmd::Close,
        ];
    }
    let k = r * (1. - KAPPA);
    vec![
        Cmd::Move((x0 + r, y0)),
        Cmd::Line((x1 - r, y0)),
        Cmd::Cubic((x1 - k, y0), (x1, y0 + k), (x1, y0 + r)),
        Cmd::Line((x1, y1 - r)),
        Cmd::Cubic((x1, y1 - k), (x1 - k, y1), (x1 - r, y1)),
        Cmd::Line((x0 + r, y1)),
        Cmd::Cubic((x0 + k, y1), (x0, y1 - k), (x0, y1 - r)),
        Cmd::Line((x0, y0 + r)),
        Cmd::Cubic((x0, y0 + k), (x0 + k, y0), (x0 + r, y0)),
        Cmd::Close,
    ]
}

/// A circle of radius `r` px around `c`, as four quarter-circle cubics.
fn ellipse((cx, cy): Pt, r: f32) -> Vec<Cmd> {
    let k = r * KAPPA;
    vec![
        Cmd::Move((cx + r, cy)),
        Cmd::Cubic((cx + r, cy + k), (cx + k, cy + r), (cx, cy + r)),
        Cmd::Cubic((cx - k, cy + r), (cx - r, cy + k), (cx - r, cy)),
        Cmd::Cubic((cx - r, cy - k), (cx - k, cy - r), (cx, cy - r)),
        Cmd::Cubic((cx + k, cy - r), (cx + r, cy - k), (cx + r, cy)),
        Cmd::Close,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint(stroke: Option<&str>, fill: Option<&str>, width: f32) -> t::VectorPaint {
        t::VectorPaint {
            fill: fill.map(|c| t::Color::Token(c.into())),
            stroke: stroke.map(|c| t::Color::Token(c.into())),
            stroke_width: width,
            dash: None,
        }
    }

    fn scene(shapes: Vec<t::VectorShape>) -> t::VectorScene {
        t::VectorScene { width: 100., height: 10., shapes, fit: t::VectorFit::Stretch }
    }

    fn line(points: &[Pt], paint: t::VectorPaint) -> t::VectorPath {
        t::VectorPath {
            start: points[0],
            segments: points[1..].iter().map(|&p| t::VectorSegment::LineTo(p)).collect(),
            closed: false,
            arrow: false,
            paint,
        }
    }

    fn near(a: Pt, b: Pt) -> bool {
        (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
    }

    #[test]
    fn stretches_x_and_y_apart_from_the_origin() {
        let s = scene(vec![t::VectorShape::Path(line(
            &[(0., 0.), (50., 5.), (100., 10.)],
            paint(Some("accent"), None, 1.5),
        ))]);
        let pieces = pieces(&s, (10., 20.), (200., 100.));
        assert_eq!(pieces.len(), 1);
        assert_eq!(
            pieces[0].cmds,
            vec![Cmd::Move((10., 20.)), Cmd::Line((110., 70.)), Cmd::Line((210., 120.))]
        );
        // The width stays in px, and an open solid line gets round ends.
        assert_eq!(pieces[0].ink, Ink::Stroke { width: 1.5, dash: None, round: true });
        assert_eq!(pieces[0].color, t::Color::Token("accent".into()));
    }

    #[test]
    fn a_scene_without_area_draws_nothing() {
        let shapes =
            vec![t::VectorShape::Path(line(&[(0., 0.), (1., 1.)], paint(Some("text"), None, 1.)))];
        for (width, height) in [(0., 10.), (10., -1.), (f32::NAN, 10.), (10., f32::INFINITY)] {
            let s = t::VectorScene {
                width,
                height,
                shapes: shapes.clone(),
                fit: t::VectorFit::Stretch,
            };
            assert!(pieces(&s, (0., 0.), (100., 100.)).is_empty());
        }
    }

    #[test]
    fn shapes_that_are_not_numbers_are_left_out() {
        let s = scene(vec![
            t::VectorShape::Path(line(&[(0., 0.), (f32::NAN, 1.)], paint(Some("text"), None, 1.))),
            t::VectorShape::Path(line(&[(0., 0.), (1., 1.)], paint(Some("accent"), None, 1.))),
        ]);
        let pieces = pieces(&s, (0., 0.), (100., 10.));
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].color, t::Color::Token("accent".into()));
    }

    #[test]
    fn circles_keep_their_px_radius_when_stretched() {
        let s = scene(vec![t::VectorShape::Circle(t::VectorCircle {
            x: 50.,
            y: 5.,
            radius: 3.,
            paint: paint(None, Some("series-1"), 0.),
        })]);
        let pieces = pieces(&s, (0., 0.), (400., 20.));
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].ink, Ink::Fill);
        let points: Vec<Pt> = pieces[0]
            .cmds
            .iter()
            .filter_map(|c| match *c {
                Cmd::Move(p) | Cmd::Cubic(_, _, p) => Some(p),
                _ => None,
            })
            .collect();
        // Right, bottom, left, top: 3 px from (200, 10).
        for (got, want) in points.iter().zip([(203., 10.), (200., 13.), (197., 10.), (200., 7.)]) {
            assert!(near(*got, want), "{got:?} != {want:?}");
        }
        assert_eq!(pieces[0].cmds.last(), Some(&Cmd::Close));
    }

    #[test]
    fn rects_scale_but_their_corners_stay_in_px() {
        let rect = |radius| {
            scene(vec![t::VectorShape::Rect(t::VectorRect {
                x: 10.,
                y: 0.,
                w: 20.,
                h: 10.,
                radius,
                paint: paint(Some("border"), Some("surface"), 1.),
            })])
        };
        // Fill then stroke, both closed; a sharp rect is four lines.
        let sharp = pieces(&rect(0.), (0., 0.), (200., 40.));
        assert_eq!(sharp.len(), 2);
        assert_eq!(sharp[0].ink, Ink::Fill);
        assert_eq!(sharp[1].ink, Ink::Stroke { width: 1., dash: None, round: false });
        assert_eq!(
            sharp[0].cmds[..3],
            [Cmd::Move((20., 0.)), Cmd::Line((60., 0.)), Cmd::Line((60., 40.))]
        );
        // A 4px corner: the top edge starts 4px in, whatever the scale.
        let round = pieces(&rect(4.), (0., 0.), (200., 40.));
        assert_eq!(round[0].cmds[0], Cmd::Move((24., 0.)));
        assert_eq!(round[0].cmds[1], Cmd::Line((56., 0.)));
        // A radius past half the short side is held to it.
        let pill = pieces(&rect(100.), (0., 0.), (200., 40.));
        assert_eq!(pill[0].cmds[0], Cmd::Move((40., 0.)));
    }

    #[test]
    fn dashes_are_px_and_get_butt_ends() {
        let mut p = paint(Some("text-muted"), None, 1.);
        p.dash = Some((4., 2.));
        let s = scene(vec![t::VectorShape::Path(line(&[(0., 5.), (100., 5.)], p.clone()))]);
        let pieces = pieces(&s, (0., 0.), (1000., 10.));
        assert_eq!(pieces[0].ink, Ink::Stroke { width: 1., dash: Some((4., 2.)), round: false });
        // A dash GPUI can't draw strokes solid.
        p.dash = Some((0., 2.));
        assert_eq!(dash_of(&p, 1.), None);
    }

    #[test]
    fn closed_paths_fill_and_stroke_and_open_ones_only_stroke() {
        let tri = |closed| {
            let paint = paint(Some("text"), Some("accent-soft"), 1.);
            let mut path = line(&[(0., 0.), (100., 0.), (50., 10.)], paint);
            path.closed = closed;
            path.arrow = true;
            scene(vec![t::VectorShape::Path(path)])
        };
        let closed = pieces(&tri(true), (0., 0.), (100., 10.));
        assert_eq!(closed.len(), 2);
        assert_eq!(closed[0].ink, Ink::Fill);
        assert_eq!(closed[0].cmds.last(), Some(&Cmd::Close));
        // Closed: no arrowhead, and the last point is where it was.
        assert_eq!(closed[1].cmds[2], Cmd::Line((50., 10.)));
        let open = pieces(&tri(false), (0., 0.), (100., 10.));
        // The stroke, then its arrowhead: no fill.
        assert_eq!(open.len(), 2);
        assert!(matches!(open[0].ink, Ink::Stroke { .. }));
        assert_eq!(open[1].ink, Ink::Fill);
        assert_eq!(open[1].color, t::Color::Token("text".into()));
    }

    #[test]
    fn arrowheads_point_along_the_last_segment_in_px() {
        let mut path = line(&[(0., 5.), (100., 5.)], paint(Some("accent"), None, 2.));
        path.arrow = true;
        // Stretched 3x across and 10x down: still pointing right.
        let pieces = pieces(&scene(vec![t::VectorShape::Path(path)]), (0., 0.), (300., 100.));
        let (length, half) = arrow_size(2.);
        let head = &pieces[1].cmds;
        assert_eq!(head[0], Cmd::Move((300., 50.)));
        let Cmd::Line(a) = head[1] else { panic!("{head:?}") };
        let Cmd::Line(b) = head[2] else { panic!("{head:?}") };
        assert!(near(a, (300. - length, 50. + half)), "{a:?}");
        assert!(near(b, (300. - length, 50. - half)), "{b:?}");
        // The line stops inside the head, not at the tip.
        let Cmd::Line(end) = pieces[0].cmds[1] else { panic!("{:?}", pieces[0]) };
        assert!(near(end, (300. - length * 0.6, 50.)), "{end:?}");
    }

    #[test]
    fn a_curve_arrow_follows_its_end_tangent() {
        // Ends going straight down, whatever the start.
        let path = t::VectorPath {
            start: (0., 0.),
            segments: vec![t::VectorSegment::CubicTo(((100., 0.), (50., 0.), (50., 10.)))],
            closed: false,
            arrow: true,
            paint: paint(Some("accent"), None, 1.),
        };
        let pieces = pieces(&scene(vec![t::VectorShape::Path(path)]), (0., 0.), (100., 100.));
        let (length, half) = arrow_size(1.);
        let Cmd::Line(a) = pieces[1].cmds[1] else { panic!("{:?}", pieces[1]) };
        assert!(near(a, (50. - half, 100. - length)), "{a:?}");
        // The end and its last control point move back up together.
        let Cmd::Cubic(c1, c2, end) = pieces[0].cmds[1] else { panic!("{:?}", pieces[0]) };
        assert_eq!(c1, (100., 0.));
        assert!(near(c2, (50., -length * 0.6)), "{c2:?}");
        assert!(near(end, (50., 100. - length * 0.6)), "{end:?}");
    }

    #[test]
    fn an_arrow_on_a_path_that_goes_nowhere_is_left_out() {
        let mut path = line(&[(5., 5.), (5., 5.)], paint(Some("accent"), None, 1.));
        path.arrow = true;
        let pieces = pieces(&scene(vec![t::VectorShape::Path(path)]), (0., 0.), (100., 10.));
        assert_eq!(pieces.len(), 1);
    }

    #[test]
    fn no_stroke_without_a_width_or_color() {
        let s = scene(vec![
            t::VectorShape::Path(line(&[(0., 0.), (1., 1.)], paint(Some("text"), None, 0.))),
            t::VectorShape::Path(line(&[(0., 0.), (1., 1.)], paint(None, Some("text"), 1.))),
        ]);
        assert!(pieces(&s, (0., 0.), (100., 10.)).is_empty());
    }

    #[test]
    fn setting_the_same_scene_again_is_no_change() {
        let mut scenes = Scenes::default();
        let s = scene(vec![t::VectorShape::Path(line(
            &[(0., 0.), (1., 1.)],
            paint(Some("text"), None, 1.),
        ))]);
        assert!(scenes.set("chart", s.clone()));
        let first = scenes.get("chart").map(|s| s.version);
        assert!(!scenes.set("chart", s.clone()));
        assert_eq!(scenes.get("chart").map(|s| s.version), first);
        let mut other = s;
        other.width = 50.;
        assert!(scenes.set("chart", other));
        assert!(scenes.get("chart").map(|s| s.version) > first);
        assert!(scenes.clear("chart"));
        assert!(!scenes.clear("chart"));
        assert!(scenes.get("chart").is_none());
    }

    #[test]
    fn a_rect_that_is_not_a_number_is_left_out_without_panicking() {
        let rect = |x: f32, y: f32, radius: f32| {
            t::VectorShape::Rect(t::VectorRect {
                x,
                y,
                w: 10.,
                h: 10.,
                radius,
                paint: paint(Some("border"), Some("surface"), 1.),
            })
        };
        // 0/0 from empty data, and same-signed infinities (inf - inf is NaN).
        for (x, y) in [(f32::NAN, f32::NAN), (f32::INFINITY, f32::INFINITY), (f32::NAN, 0.)] {
            assert!(pieces(&scene(vec![rect(x, y, 4.)]), (0., 0.), (100., 10.)).is_empty());
        }
        // A NaN radius draws a sharp rect.
        let sharp = pieces(&scene(vec![rect(0., 0., f32::NAN)]), (0., 0.), (100., 10.));
        assert_eq!(sharp[0].cmds.len(), 5);
    }

    #[test]
    fn a_scene_with_a_nan_is_the_same_as_itself() {
        let mut scenes = Scenes::default();
        let s = scene(vec![t::VectorShape::Path(line(
            &[(0., f32::NAN), (1., 1.)],
            paint(Some("text"), None, 1.),
        ))]);
        assert!(scenes.set("chart", s.clone()));
        assert!(!scenes.set("chart", s.clone()));
        // A faded color's opacity counts too.
        let mut faded = s;
        if let t::VectorShape::Path(p) = &mut faded.shapes[0] {
            p.paint.stroke = Some(t::Color::Faded(("text".into(), 0.5)));
        }
        assert!(scenes.set("chart", faded.clone()));
        assert!(!scenes.set("chart", faded));
    }

    #[test]
    fn pieces_build_into_gpui_paths() {
        let mut dashed = paint(Some("text"), None, 1.);
        dashed.dash = Some((3., 3.));
        let mut arrow = line(&[(0., 0.), (50., 5.)], paint(Some("text"), None, 1.5));
        arrow.arrow = true;
        let s = scene(vec![
            t::VectorShape::Path(arrow),
            t::VectorShape::Path(line(&[(0., 5.), (100., 5.)], dashed)),
            t::VectorShape::Rect(t::VectorRect {
                x: 0.,
                y: 0.,
                w: 10.,
                h: 10.,
                radius: 2.,
                paint: paint(Some("border"), Some("surface"), 1.),
            }),
            t::VectorShape::Circle(t::VectorCircle {
                x: 5.,
                y: 5.,
                radius: 2.,
                paint: paint(None, Some("accent"), 0.),
            }),
        ]);
        let pieces = pieces(&s, (0., 0.), (200., 50.));
        assert_eq!(pieces.len(), 6);
        assert!(pieces.iter().all(|p| p.to_path().is_some()));
    }

    fn contain(width: f32, height: f32, shapes: Vec<t::VectorShape>) -> t::VectorScene {
        t::VectorScene { width, height, shapes, fit: t::VectorFit::Contain }
    }

    #[test]
    fn a_contained_scene_scales_evenly_and_is_centred() {
        let s = contain(100., 50., Vec::new());
        // A box twice as wide as the scene's shape: fitted to its height.
        let f = Frame::fit(&s, (10., 20.), (400., 100.)).unwrap();
        assert_eq!((f.sx, f.sy, f.unit), (2., 2., 2.));
        assert_eq!(f.origin, (10. + (400. - 200.) / 2., 20.));
        // Strokes and radii scale with it.
        let rect = t::VectorShape::Rect(t::VectorRect {
            x: 0.,
            y: 0.,
            w: 100.,
            h: 50.,
            radius: 4.,
            paint: paint(Some("border"), None, 1.5),
        });
        let pieces = pieces(&contain(100., 50., vec![rect]), (0., 0.), (200., 100.));
        assert_eq!(pieces[0].ink, Ink::Stroke { width: 3., dash: None, round: false });
        assert_eq!(pieces[0].cmds[0], Cmd::Move((8., 0.)));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_still() {
        let s = contain(100., 100., Vec::new());
        let fitted = Frame::fit(&s, (0., 0.), (100., 100.)).unwrap();
        let at = (30., 70.);
        let before = View::default();
        let after = before.zoom_at(2., at, fitted.origin);
        assert_eq!(after.zoom, 2.);
        // The scene point under the pointer maps to the same px either way.
        let q = (30., 70.);
        let p = fitted.viewed(after).map(q);
        assert!(near(p, at), "{p:?}");
        // Sizes scale with zoom in a contained scene, but not a stretched one.
        assert_eq!(fitted.viewed(after).unit, 2.);
        let stretched = Frame::fit(&scene(Vec::new()), (0., 0.), (100., 10.)).unwrap();
        assert_eq!(stretched.viewed(after).unit, 1.);
        // Held between the limits, and a factor that isn't one is ignored.
        assert_eq!(before.zoom_at(100., at, (0., 0.)).zoom, MAX_ZOOM);
        assert_eq!(before.zoom_at(f32::NAN, at, (0., 0.)), before);
        assert_eq!(before.pan_by((f32::INFINITY, 0.)), before);
    }

    #[test]
    fn keys_move_about_a_painted_scene() {
        let painted = Painted::default();
        // Not painted yet: nothing to move.
        assert!(!painted.apply(t::VectorZoomOp::ZoomIn));
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)));
        let s = contain(200., 100., Vec::new());
        painted.placed.set(Some((bounds, Frame::fit(&s, (0., 0.), (200., 100.)).unwrap())));
        assert!(painted.apply(t::VectorZoomOp::ZoomIn));
        assert_eq!(painted.view.get().zoom, ZOOM_STEP);
        assert!(painted.apply(t::VectorZoomOp::PanLeft));
        assert!(painted.apply(t::VectorZoomOp::Fit));
        assert_eq!(painted.view.get(), View::default());
        assert!(!painted.apply(t::VectorZoomOp::Fit));
    }

    #[test]
    fn hotspots_are_hit_topmost_first_and_draw_no_pieces() {
        let spot = |x: f32, action: &str| {
            t::VectorShape::Hotspot(t::VectorHotspot {
                x,
                y: 0.,
                w: 50.,
                h: 50.,
                radius: 4.,
                action: action.into(),
                tooltip: String::new(),
            })
        };
        let s = contain(100., 50., vec![spot(0., "a"), spot(25., "b")]);
        let f = Frame::fit(&s, (0., 0.), (200., 100.)).unwrap();
        // (60, 50) px is (30, 25) in the scene: in both, and "b" is on top.
        assert_eq!(spot_at(&s, &f, (60., 50.)), Some(1));
        assert_eq!(spot_at(&s, &f, (20., 50.)), Some(0));
        assert_eq!(spot_at(&s, &f, (190., 50.)), None);
        assert!(pieces(&s, (0., 0.), (200., 100.)).is_empty());
    }

    #[test]
    fn labels_scale_with_a_contained_scene_and_skip_what_is_unreadable() {
        let text = |size: f32, content: &str| {
            t::VectorShape::Text(t::VectorText {
                x: 50.,
                y: 10.,
                content: content.into(),
                size,
                color: t::Color::Token("text".into()),
                weight: t::Weight::Normal,
                mono: false,
                align: t::VectorAlign::Center,
            })
        };
        let s = contain(100., 20., vec![text(12., "a\nb"), text(12., "  "), text(1., "tiny")]);
        // Each character 6 units wide, whatever its size.
        // The text shapes' lines, each 6 units a character, whatever its size.
        let rooms = [vec![6., 6.], vec![12.], vec![24.]];
        let labels = labels_in(&s, &Frame::fit(&s, (0., 0.), (50., 10.)).unwrap(), &rooms);
        // Half size: 6 px, at the scene's (50, 10) halved.
        assert_eq!(labels.len(), 1);
        assert!((labels[0].size - 6.).abs() < 6. * 0.03, "{}", labels[0].size);
        assert_eq!(labels[0].at, (25., 5.));
        assert_eq!(labels[0].lines, vec![SharedString::from("a"), SharedString::from("b")]);
        // Room scales with the scene: one character, half size.
        assert_eq!(labels[0].room, vec![3., 3.]);
    }

    #[test]
    fn a_scene_is_new_when_its_fit_or_text_changes() {
        let mut scenes = Scenes::default();
        let text = t::VectorShape::Text(t::VectorText {
            x: 0.,
            y: 0.,
            content: "a".into(),
            size: 12.,
            color: t::Color::Token("text".into()),
            weight: t::Weight::Normal,
            mono: false,
            align: t::VectorAlign::Start,
        });
        let s = scene(vec![text]);
        assert!(scenes.set("d", s.clone()));
        assert!(!scenes.set("d", s.clone()));
        assert!(scenes.set("d", t::VectorScene { fit: t::VectorFit::Contain, ..s.clone() }));
        let mut other = s;
        if let t::VectorShape::Text(t) = &mut other.shapes[0] {
            t.content = "b".into();
        }
        assert!(scenes.set("d", other));
    }

    #[test]
    fn text_sizes_land_on_steps_and_stop_growing() {
        assert_eq!(text_px(1.), None);
        assert_eq!(text_px(f32::NAN), None);
        assert_eq!(text_px(16.), Some(16.));
        // Near sizes share a step; a far one doesn't.
        assert_eq!(text_px(12.8), text_px(12.9));
        assert_ne!(text_px(13.), text_px(14.));
        assert!(text_px(1e6).unwrap() <= MAX_TEXT * 1.001);
    }

    #[test]
    fn a_line_too_wide_shrinks_onto_a_lower_step() {
        // Fits (or nearly): left as it is.
        assert_eq!(fit_size(12., 100., 100.), None);
        assert_eq!(fit_size(12., 100., 100.4), None);
        // 8% too wide: below 12 / 1.08, on a step, and on the same step for
        // nearby sizes (zooming meets few sizes).
        let fitted = fit_size(12., 100., 108.).unwrap();
        assert!(fitted <= 12. / 1.08, "{fitted}");
        assert_eq!(text_px(fitted), Some(fitted));
        assert_eq!(fit_size(12., 100., 108.), fit_size(12., 100., 108.3));
        // Nonsense in: nothing.
        assert_eq!(fit_size(12., 0., 50.), None);
        assert_eq!(fit_size(f32::NAN, 10., 50.), None);
    }

    #[test]
    fn emoji_and_cjk_count_wide() {
        assert_eq!(wide('🚀'), Some(1.2));
        assert_eq!(wide('漢'), Some(1.));
        assert_eq!(wide('a'), None);
        assert_eq!(wide('é'), None);
    }

    #[test]
    fn spot_at_finds_topmost_hotspot() {
        let mut shapes = Vec::with_capacity(20);
        for i in 0..20 {
            shapes.push(t::VectorShape::Hotspot(t::VectorHotspot {
                x: (i % 5) as f32 * 100.,
                y: (i / 5) as f32 * 50.,
                w: 80.,
                h: 40.,
                radius: 4.,
                action: format!("act:{i}"),
                tooltip: format!("tip {i}"),
            }));
        }
        // Overlapping hotspot on top of index 0.
        shapes.push(t::VectorShape::Hotspot(t::VectorHotspot {
            x: 0.,
            y: 0.,
            w: 40.,
            h: 40.,
            radius: 0.,
            action: "top".into(),
            tooltip: "top".into(),
        }));
        let s = t::VectorScene { width: 500., height: 200., fit: t::VectorFit::Stretch, shapes };
        let frame = Frame::fit(&s, (0., 0.), (500., 200.)).unwrap();
        assert_eq!(spot_at(&s, &frame, (10., 10.)), Some(20));
        assert_eq!(spot_at(&s, &frame, (60., 10.)), Some(0));
        assert_eq!(spot_at(&s, &frame, (499., 199.)), None);
    }
}
