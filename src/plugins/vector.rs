//! Vector scenes (`set-vector-scene`): shapes a plugin hands over once and an
//! `image("vector:<name>")` node draws, stretched to fill its box.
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
//! Geometry is worked out in px ([`pieces`]): scene units are stretched to the
//! box, x and y apart, while stroke widths, dashes, corner and circle radii
//! stay in px, so a stretched chart keeps thin lines and round dots. Colors
//! are resolved as each frame paints, so they follow the theme.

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
    App, Bounds, FillOptions, FillRule, IntoElement, LineCap, LineJoin, Path, PathBuilder,
    PathStyle, Pixels, StrokeOptions, Styled, canvas, point, px,
};

use super::runtime::t;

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
            _ => false,
        }
    }

    pub fn scene(a: &t::VectorScene, b: &t::VectorScene) -> bool {
        pt((a.width, a.height), (b.width, b.height))
            && a.shapes.len() == b.shapes.len()
            && a.shapes.iter().zip(&b.shapes).all(|(a, b)| shape(a, b))
    }
}

// ---- Redrawing what shows a scene --------------------------------------------------

/// What one view painted under one name: the version, and the paths it made
/// (kept while neither the scene nor the box changes).
#[derive(Default)]
pub struct Painted {
    version: Cell<u64>,
    /// A node built it since the view's last render (see [`Painted::take_drawn`]).
    drawn: Cell<bool>,
    /// The paths built last, for up to two boxes: two nodes in one view can
    /// show the same scene at different sizes.
    cache: RefCell<Vec<Built>>,
}

struct Built {
    version: u64,
    bounds: Bounds<Pixels>,
    paths: Rc<[(Path, t::Color)]>,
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
}

/// The names of scenes a view shows, and what it painted under each.
pub type Shown = HashMap<String, Rc<Painted>>;

/// `plugin` set or cleared its scene `name`: redraw its views that show it
/// and painted another version. A view that rendered the new one already
/// (the plugin set it while rendering) is left alone.
pub fn scene_changed(plugin: &str, name: &str, cx: &mut App) {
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

/// The element drawing `scene` (none: nothing) to fill its box.
pub fn element(scene: Option<Arc<Stored>>, painted: Rc<Painted>) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let Some(stored) = scene else {
                painted.version.set(0);
                return None;
            };
            painted.version.set(stored.version);
            let mut cache = painted.cache.borrow_mut();
            cache.retain(|built| built.version == stored.version);
            if let Some(built) = cache.iter().find(|built| built.bounds == bounds) {
                return Some(built.paths.clone());
            }
            let paths = build(&stored.scene, bounds);
            if cache.len() >= 2 {
                cache.remove(0);
            }
            cache.push(Built { version: stored.version, bounds, paths: paths.clone() });
            Some(paths)
        },
        |_, paths, window, _| {
            for (path, color) in paths.iter().flat_map(|p| p.iter()) {
                window.paint_path(path.clone(), super::view::resolve_color(color));
            }
        },
    )
    .size_full()
}

/// The scene's GPUI paths for a box, in paint order.
fn build(scene: &t::VectorScene, bounds: Bounds<Pixels>) -> Rc<[(Path, t::Color)]> {
    let origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    pieces(scene, origin, size)
        .into_iter()
        .filter_map(|piece| Some((piece.to_path()?, piece.color)))
        .collect()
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

/// The scene's pieces for a box at `origin` of `size` px, in paint order.
/// Nothing for a scene with no area, and no shape with a coordinate that
/// isn't a number.
pub fn pieces(scene: &t::VectorScene, origin: Pt, size: Pt) -> Vec<Piece> {
    let ok = |v: f32| v.is_finite() && v > 0.;
    if !ok(scene.width) || !ok(scene.height) {
        return Vec::new();
    }
    let (sx, sy) = (size.0 / scene.width, size.1 / scene.height);
    let map = |(x, y): Pt| (origin.0 + x * sx, origin.1 + y * sy);
    let mut out = Vec::new();
    for shape in &scene.shapes {
        let start = out.len();
        match shape {
            t::VectorShape::Path(path) => push_path(path, map, &mut out),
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
                let r = rect.radius.max(0.).min((x1 - x0).min(y1 - y0) / 2.);
                push_closed(rounded_rect(x0, y0, x1, y1, r), &rect.paint, &mut out);
            }
            t::VectorShape::Circle(circle) => {
                if circle.radius > 0. {
                    push_closed(
                        ellipse(map((circle.x, circle.y)), circle.radius),
                        &circle.paint,
                        &mut out,
                    );
                }
            }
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

/// The stroke, if it draws one: a color and a width over 0.
fn stroke_of(paint: &t::VectorPaint) -> Option<(&t::Color, f32)> {
    let color = paint.stroke.as_ref()?;
    (paint.stroke_width > 0. && paint.stroke_width.is_finite())
        .then_some((color, paint.stroke_width))
}

/// A dash pattern GPUI can draw: both lengths over 0.
fn dash_of(paint: &t::VectorPaint) -> Option<(f32, f32)> {
    paint.dash.filter(|&(on, off)| on > 0. && off > 0. && on.is_finite() && off.is_finite())
}

/// A closed outline: its fill, then its stroke.
fn push_closed(cmds: Vec<Cmd>, paint: &t::VectorPaint, out: &mut Vec<Piece>) {
    if let Some(color) = &paint.fill {
        out.push(Piece { ink: Ink::Fill, color: color.clone(), cmds: cmds.clone() });
    }
    if let Some((color, width)) = stroke_of(paint) {
        let ink = Ink::Stroke { width, dash: dash_of(paint), round: false };
        out.push(Piece { ink, color: color.clone(), cmds });
    }
}

fn push_path(path: &t::VectorPath, map: impl Fn(Pt) -> Pt, out: &mut Vec<Piece>) {
    let mut cmds = vec![Cmd::Move(map(path.start))];
    cmds.extend(path.segments.iter().map(|seg| match *seg {
        t::VectorSegment::LineTo(p) => Cmd::Line(map(p)),
        t::VectorSegment::CubicTo((c1, c2, p)) => Cmd::Cubic(map(c1), map(c2), map(p)),
    }));
    if path.closed {
        cmds.push(Cmd::Close);
        return push_closed(cmds, &path.paint, out);
    }
    let Some((color, width)) = stroke_of(&path.paint) else {
        return;
    };
    let head = if path.arrow { arrowhead(&mut cmds, width) } else { None };
    let dash = dash_of(&path.paint);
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
        t::VectorScene { width: 100., height: 10., shapes }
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
            let s = t::VectorScene { width, height, shapes: shapes.clone() };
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
        assert_eq!(dash_of(&p), None);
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
}
