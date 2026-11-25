//! Drawing a placed flowchart into a scene: groups under edges under
//! nodes, links on top.

use hal_sdk::{
    Color, VectorCircle, VectorHotspot, VectorPath, VectorRect, VectorScene, VectorShape,
    VectorText, Weight,
};

use super::layout::{Placed, Rect, Route, Seg};
use super::{Graph, Line, Node, Shape, Tip};
use crate::diagram::{faded, look, token};

pub(super) fn scene(g: &Graph, p: &Placed) -> VectorScene {
    let mut scene = VectorScene::new(p.width, p.height).contain();
    // Groups, outermost first, under everything.
    let depth = |mut gi: usize| {
        let mut d = 0;
        while let Some(parent) = g.groups[gi].parent {
            d += 1;
            gi = parent;
            if d > g.groups.len() {
                break;
            }
        }
        d
    };
    let mut by_depth: Vec<usize> = (0..g.groups.len()).collect();
    by_depth.sort_by_key(|&gi| depth(gi));
    for gi in by_depth {
        let Some(b) = p.groups[gi] else { continue };
        let group = &g.groups[gi];
        let r = b.rect;
        let fill = group.style.fill.clone().unwrap_or_else(|| faded("text", 0.035));
        let stroke = group.style.stroke.clone().unwrap_or_else(|| token(look::GROUP_STROKE));
        let mut rect = VectorRect::new(r.x, r.y, r.w, r.h)
            .radius(look::RADIUS + 2.)
            .fill(fill)
            .stroke(stroke, group.style.stroke_width.unwrap_or(look::STROKE));
        if group.style.dashed {
            rect = rect.dashed(5., 4.);
        }
        scene = scene.shape(rect).shape(
            VectorText::new(b.title.0, b.title.1, group.title.clone(), look::SMALL_SIZE)
                .color(group.style.color.clone().unwrap_or_else(|| token(look::TEXT_MUTED)))
                .weight(Weight::Semibold),
        );
    }
    // Edges under the nodes, so they stop at their outlines.
    for (e, route) in g.edges.iter().zip(&p.edges) {
        let Some(route) = route else { continue };
        if e.line == Line::Invisible || route.segs.is_empty() {
            continue;
        }
        let color = e.style.stroke.clone().unwrap_or_else(|| token(look::EDGE));
        let width = e.style.stroke_width.unwrap_or(if e.line == Line::Thick {
            2.5
        } else {
            look::EDGE_WIDTH
        });
        let dashed = e.line == Line::Dotted || e.style.dashed;
        let mut path = VectorPath::new(route.start);
        for seg in &route.segs {
            path = match *seg {
                Seg::Line(to) => path.line_to(to),
                Seg::Cubic(a, b, to) => path.cubic_to(a, b, to),
            };
        }
        path = path.stroke(color.clone(), width);
        if dashed {
            path = path.dashed(4., 3.);
        }
        if e.head == Tip::Arrow {
            path = path.arrow();
        }
        scene = scene.shape(path);
        if let Some((tip, back)) = end_of(route) {
            scene = tip_marks(scene, e.head, tip, back, &color, width);
        }
        if let Some((tip, back)) = start_of(route) {
            scene = tip_marks(scene, e.tail, tip, back, &color, width);
        }
    }
    for ((e, route), label) in g.edges.iter().zip(&p.edges).zip(&p.edge_labels) {
        let Some(b) = route.as_ref().and_then(|r| r.label) else { continue };
        if e.line == Line::Invisible {
            continue;
        }
        let color = e.style.color.clone().unwrap_or_else(|| token(look::TEXT_MUTED));
        scene =
            scene.shape(VectorRect::new(b.x, b.y, b.w, b.h).radius(4.).fill(look::LABEL_BG)).shape(
                VectorText::new(b.cx(), b.cy(), label.clone(), look::SMALL_SIZE)
                    .color(color)
                    .center(),
            );
    }
    for ((node, b), label) in g.nodes.iter().zip(&p.nodes).zip(&p.node_labels) {
        for shape in node_shapes(node, *b, label) {
            scene = scene.shape(shape);
        }
    }
    // Hotspots last: on top.
    for (node, b) in g.nodes.iter().zip(&p.nodes) {
        if let Some((action, tooltip)) = &node.link {
            let tip = if tooltip.is_empty() && !action.starts_with("node:") {
                action.clone()
            } else {
                tooltip.clone()
            };
            scene = scene.shape(
                VectorHotspot::new(b.x, b.y, b.w, b.h, action.clone())
                    .radius(look::RADIUS)
                    .tooltip(tip),
            );
        }
    }
    scene
}

/// A route's last point, and a point back along it to aim from.
fn end_of(route: &Route) -> Option<((f32, f32), (f32, f32))> {
    let last = route.segs.last()?;
    let tip = last.end();
    let before = match *last {
        Seg::Line(_) => route.segs.iter().rev().nth(1).map_or(route.start, Seg::end),
        Seg::Cubic(_, b, _) => b,
    };
    Some((tip, before))
}

/// A route's first point, and a point on along it.
fn start_of(route: &Route) -> Option<((f32, f32), (f32, f32))> {
    let after = match *route.segs.first()? {
        Seg::Line(p) => p,
        Seg::Cubic(a, _, _) => a,
    };
    Some((route.start, after))
}

/// What an end has, at `tip`, coming from `back`: an arrowhead (at the
/// start: the end gets the path's own), a dot or a cross.
fn tip_marks(
    scene: VectorScene,
    tip_kind: Tip,
    tip: (f32, f32),
    back: (f32, f32),
    color: &Color,
    width: f32,
) -> VectorScene {
    let (dx, dy) = (tip.0 - back.0, tip.1 - back.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-3 {
        return scene;
    }
    let (ux, uy) = (dx / len, dy / len);
    match tip_kind {
        Tip::None => scene,
        // At the end the path draws its own; this is for the start.
        Tip::Arrow => scene.shape(
            VectorPath::new((tip.0 - ux * 6., tip.1 - uy * 6.))
                .line_to(tip)
                .stroke(color.clone(), width)
                .arrow(),
        ),
        Tip::Circle => {
            let r = 3.5;
            scene.shape(
                VectorCircle::new(tip.0 - ux * r, tip.1 - uy * r, r)
                    .fill(look::LABEL_BG)
                    .stroke(color.clone(), width),
            )
        }
        Tip::Cross => {
            let (cx, cy) = (tip.0 - ux * 5., tip.1 - uy * 5.);
            let s = 3.5;
            let (ax, ay) = ((ux - uy) * s, (uy + ux) * s);
            let (bx, by) = ((ux + uy) * s, (uy - ux) * s);
            scene
                .shape(
                    VectorPath::new((cx - ax, cy - ay))
                        .line_to((cx + ax, cy + ay))
                        .stroke(color.clone(), width),
                )
                .shape(
                    VectorPath::new((cx - bx, cy - by))
                        .line_to((cx + bx, cy + by))
                        .stroke(color.clone(), width),
                )
        }
    }
}

/// A node's outline and label.
fn node_shapes(node: &Node, b: Rect, label: &str) -> Vec<VectorShape> {
    let fill = node.style.fill.clone().unwrap_or_else(|| token(look::NODE_FILL));
    let stroke = node.style.stroke.clone().unwrap_or_else(|| token(look::NODE_STROKE));
    let width = node.style.stroke_width.unwrap_or(look::STROKE);
    let paint = |p: VectorPath| {
        let p = p.close().fill(fill.clone()).stroke(stroke.clone(), width);
        if node.style.dashed { p.dashed(5., 4.) } else { p }
    };
    let rect = |radius: f32| {
        let r = VectorRect::new(b.x, b.y, b.w, b.h)
            .radius(radius)
            .fill(fill.clone())
            .stroke(stroke.clone(), width);
        if node.style.dashed { r.dashed(5., 4.) } else { r }
    };
    let line = |from: (f32, f32), to: (f32, f32)| -> VectorShape {
        VectorPath::new(from).line_to(to).stroke(stroke.clone(), width).into()
    };
    let circle = |r: f32| {
        let c =
            VectorCircle::new(b.cx(), b.cy(), r).fill(fill.clone()).stroke(stroke.clone(), width);
        if node.style.dashed { c.dashed(5., 4.) } else { c }
    };
    let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
    let k = 12.;
    let mut out: Vec<VectorShape> = match node.shape {
        Shape::Rect => vec![rect(4.).into()],
        Shape::Round => vec![rect(12.).into()],
        Shape::Stadium => vec![rect(b.h / 2.).into()],
        Shape::Subroutine => {
            vec![
                rect(3.).into(),
                line((x0 + 7., y0), (x0 + 7., y1)),
                line((x1 - 7., y0), (x1 - 7., y1)),
            ]
        }
        Shape::Cylinder => {
            let lip = 7.;
            vec![
                rect(6.).into(),
                VectorPath::new((x0, y0 + lip))
                    .cubic_to((x0, y0 + lip * 2.), (x1, y0 + lip * 2.), (x1, y0 + lip))
                    .stroke(stroke.clone(), width)
                    .into(),
            ]
        }
        Shape::Circle => vec![circle(b.w / 2.).into()],
        Shape::DoubleCircle => vec![circle(b.w / 2.).into(), circle(b.w / 2. - 4.).into()],
        Shape::Rhombus => vec![
            paint(VectorPath::polyline([(b.cx(), y0), (x1, b.cy()), (b.cx(), y1), (x0, b.cy())]))
                .into(),
        ],
        Shape::Hexagon => vec![
            paint(VectorPath::polyline([
                (x0 + k, y0),
                (x1 - k, y0),
                (x1, b.cy()),
                (x1 - k, y1),
                (x0 + k, y1),
                (x0, b.cy()),
            ]))
            .into(),
        ],
        Shape::Parallelogram => {
            vec![
                paint(VectorPath::polyline([(x0 + k, y0), (x1, y0), (x1 - k, y1), (x0, y1)]))
                    .into(),
            ]
        }
        Shape::ParallelogramAlt => {
            vec![
                paint(VectorPath::polyline([(x0, y0), (x1 - k, y0), (x1, y1), (x0 + k, y1)]))
                    .into(),
            ]
        }
        Shape::Trapezoid => {
            vec![
                paint(VectorPath::polyline([(x0 + k, y0), (x1 - k, y0), (x1, y1), (x0, y1)]))
                    .into(),
            ]
        }
        Shape::TrapezoidAlt => {
            vec![
                paint(VectorPath::polyline([(x0, y0), (x1, y0), (x1 - k, y1), (x0 + k, y1)]))
                    .into(),
            ]
        }
        Shape::Flag => vec![
            paint(VectorPath::polyline([(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0 + k, b.cy())]))
                .into(),
        ],
        Shape::Document => {
            let wave = 6.;
            vec![
                paint(
                    VectorPath::new((x0, y0)).line_to((x1, y0)).line_to((x1, y1 - wave)).cubic_to(
                        (x1 - b.w * 0.25, y1 - wave * 2.5),
                        (x0 + b.w * 0.4, y1 + wave * 1.2),
                        (x0, y1 - wave),
                    ),
                )
                .into(),
            ]
        }
    };
    let color = node.style.color.clone().unwrap_or_else(|| token(look::TEXT));
    let y = match node.shape {
        Shape::Cylinder => b.cy() + 4.,
        Shape::Document => b.cy() - 3.,
        _ => b.cy(),
    };
    out.push(
        VectorText::new(b.cx(), y, label.to_owned(), look::TEXT_SIZE).color(color).center().into(),
    );
    out
}
