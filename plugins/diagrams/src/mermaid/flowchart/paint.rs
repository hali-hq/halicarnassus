//! Drawing a placed flowchart into a scene: groups under edges under
//! nodes, links on top.

use hal_sdk::{
    Color, VectorCircle, VectorHotspot, VectorPath, VectorRect, VectorScene, VectorShape,
    VectorText, Weight,
};

use super::layout::{NodeLabel, Placed, Rect, Route, SUBTITLE_GAP, Seg};
use super::{Graph, Line, Node, Shape, Tip};
use crate::diagram::{cylinder_shapes, faded, look, rounded_polygon, token};

/// Cohesive per-subgraph tint palette for default nodes inside subgraphs
/// (violet, teal, cobalt, terracotta, sage, rose).
const GROUP_TINTS: [&str; 6] =
    ["series-3", "series-7", "series-1", "series-4", "series-5", "series-6"];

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
    // Assign each top-level subgraph a stable tint index so every node inside
    // a subsystem shares one cohesive color without needing manual hex styles.
    let root_group = |mut gi: usize| {
        for _ in 0..g.groups.len() {
            match g.groups[gi].parent {
                Some(parent) => gi = parent,
                None => break,
            }
        }
        gi
    };
    let mut top_groups: Vec<usize> = Vec::new();
    for gi in 0..g.groups.len() {
        let r = root_group(gi);
        if !top_groups.contains(&r) {
            top_groups.push(r);
        }
    }

    for gi in by_depth {
        let Some(b) = p.groups[gi] else { continue };
        let group = &g.groups[gi];
        let r = b.rect;
        let d = depth(gi);
        let default_alpha = (0.015 + d as f32 * 0.018).min(0.06);
        let fill = group.style.fill.clone().unwrap_or_else(|| faded("text", default_alpha));
        let stroke = group.style.stroke.clone().unwrap_or_else(|| faded("text", 0.16));
        let mut rect = VectorRect::new(r.x, r.y, r.w, r.h)
            .radius(look::RADIUS + 2.)
            .fill(fill)
            .stroke(stroke, group.style.stroke_width.unwrap_or(look::STROKE));
        // Dashed container borders cleanly distinguish subgraphs from solid nodes.
        if group.style.dashed || group.style.stroke.is_none() {
            rect = rect.dashed(4., 4.);
        }
        scene = scene.shape(rect).shape(
            VectorText::new(b.title.0, b.title.1, group.title.clone(), look::SMALL_SIZE)
                .color(group.style.color.clone().unwrap_or_else(|| token(look::TEXT_MUTED)))
                .weight(Weight::Medium),
        );
    }
    // Edges under the nodes, so they stop at their outlines.
    for (e, route) in g.edges.iter().zip(&p.edges) {
        let Some(route) = route else { continue };
        if e.line == Line::Invisible || route.segs.is_empty() {
            continue;
        }
        let color = e.style.stroke.clone().unwrap_or_else(|| faded(look::EDGE, 0.72));
        let width = e.style.stroke_width.unwrap_or(if e.line == Line::Thick {
            2.4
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
            path = path.dashed(4., 3.5);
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
        scene = scene
            .shape(
                VectorRect::new(b.x, b.y, b.w, b.h)
                    .radius(6.)
                    .fill(look::LABEL_BG)
                    .stroke(faded("text", 0.10), 0.75),
            )
            .shape(
                VectorText::new(b.cx(), b.cy(), label.clone(), look::SMALL_SIZE)
                    .color(color)
                    .center(),
            );
    }
    for ((node, b), label) in g.nodes.iter().zip(&p.nodes).zip(&p.node_labels) {
        let group_tint = node
            .group
            .and_then(|gi| top_groups.iter().position(|&r| r == root_group(gi)))
            .map(|ix| GROUP_TINTS[ix % GROUP_TINTS.len()]);
        for shape in node_shapes(node, *b, label, group_tint) {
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

/// Pick readable light or dark ink when an author sets an explicit opaque
/// `fill` without a matching `color`, so dark fills stay legible in Light mode
/// and bright fills stay legible in Dark mode.
fn contrast_text(fill: &Option<Color>) -> Option<(Color, Color)> {
    let Color::Rgba(rgba) = fill.as_ref()? else { return None };
    let a = (rgba & 0xff) as f32 / 255.;
    if a < 0.65 {
        return None;
    }
    let ch = |shift: u32| {
        let v = ((rgba >> shift) & 0xff) as f32 / 255.;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let lum = 0.2126 * ch(24) + 0.7152 * ch(16) + 0.0722 * ch(8);
    if lum < 0.19 {
        Some((Color::Rgba(0xf5f5_f5ff), Color::Rgba(0xf5f5_f5b8)))
    } else {
        Some((Color::Rgba(0x1a1a_1aff), Color::Rgba(0x1a1a_1ab8)))
    }
}

/// Semantic tint for distinct flowchart node roles (and cohesive per-subgraph
/// tints for regular boxes inside a subgraph) when the author left colors to
/// the theme. Returns `(fill, stroke, needs_opaque_backing)`.
fn default_node_colors(shape: Shape, group_tint: Option<&str>) -> (Color, Color, bool) {
    let tinted = |tok: &str| (faded(tok, 0.20), faded(tok, 0.55), true);
    match shape {
        Shape::Stadium | Shape::Circle | Shape::DoubleCircle => {
            (faded("accent", 0.16), faded("accent", 0.52), true)
        }
        Shape::Rhombus => tinted("series-4"),
        Shape::Cylinder => tinted("series-1"),
        Shape::Subroutine | Shape::Hexagon => tinted("series-7"),
        _ => match group_tint {
            Some(tok) => tinted(tok),
            None => (token(look::NODE_FILL), token(look::NODE_STROKE), false),
        },
    }
}

/// A node's outline and label.
fn node_shapes(
    node: &Node,
    b: Rect,
    label: &NodeLabel,
    group_tint: Option<&str>,
) -> Vec<VectorShape> {
    let (def_fill, def_stroke, needs_backing) = default_node_colors(node.shape, group_tint);
    let has_custom_fill = node.style.fill.is_some();
    let fill = node.style.fill.clone().unwrap_or(def_fill);
    let stroke = node.style.stroke.clone().unwrap_or(def_stroke);
    let backing = !has_custom_fill && needs_backing;
    let width = node.style.stroke_width.unwrap_or(look::STROKE);
    let paint = |p: VectorPath| -> Vec<VectorShape> {
        let mut v = Vec::with_capacity(2);
        if backing {
            v.push(p.clone().close().fill(look::NODE_FILL).into());
        }
        let p = p.close().fill(fill.clone()).stroke(stroke.clone(), width);
        v.push(if node.style.dashed { p.dashed(5., 4.).into() } else { p.into() });
        v
    };
    let poly = |pts: &[(f32, f32)], r: f32| paint(rounded_polygon(pts, r));
    let rect = |radius: f32| -> Vec<VectorShape> {
        let mut v = Vec::with_capacity(2);
        if backing {
            v.push(VectorRect::new(b.x, b.y, b.w, b.h).radius(radius).fill(look::NODE_FILL).into());
        }
        let r = VectorRect::new(b.x, b.y, b.w, b.h)
            .radius(radius)
            .fill(fill.clone())
            .stroke(stroke.clone(), width);
        v.push(if node.style.dashed { r.dashed(5., 4.).into() } else { r.into() });
        v
    };
    let line = |from: (f32, f32), to: (f32, f32)| -> VectorShape {
        VectorPath::new(from).line_to(to).stroke(stroke.clone(), width).into()
    };
    let circle = |r: f32| -> Vec<VectorShape> {
        let mut v = Vec::with_capacity(2);
        if backing {
            v.push(VectorCircle::new(b.cx(), b.cy(), r).fill(look::NODE_FILL).into());
        }
        let c =
            VectorCircle::new(b.cx(), b.cy(), r).fill(fill.clone()).stroke(stroke.clone(), width);
        v.push(if node.style.dashed { c.dashed(5., 4.).into() } else { c.into() });
        v
    };
    let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
    let k = 12.;
    let mut out: Vec<VectorShape> = match node.shape {
        Shape::Rect => rect(look::RADIUS),
        Shape::Round => rect(14.),
        Shape::Stadium => rect(b.h / 2.),
        Shape::Subroutine => {
            let mut v = rect(6.);
            v.push(line((x0 + 8., y0 + 1.), (x0 + 8., y1 - 1.)));
            v.push(line((x1 - 8., y0 + 1.), (x1 - 8., y1 - 1.)));
            v
        }
        Shape::Cylinder => {
            let mut v = Vec::with_capacity(4);
            if backing {
                v.extend(cylinder_shapes(
                    (x0, y0, x1, y1),
                    token(look::NODE_FILL),
                    token(look::NODE_FILL),
                    0.,
                    false,
                ));
            }
            v.extend(cylinder_shapes(
                (x0, y0, x1, y1),
                fill.clone(),
                stroke.clone(),
                width,
                node.style.dashed,
            ));
            v
        }
        Shape::Circle => circle(b.w / 2.),
        Shape::DoubleCircle => {
            let mut v = circle(b.w / 2.);
            v.push(VectorCircle::new(b.cx(), b.cy(), b.w / 2. - 4.).stroke(stroke, width).into());
            v
        }
        Shape::Rhombus => poly(&[(b.cx(), y0), (x1, b.cy()), (b.cx(), y1), (x0, b.cy())], 7.),
        Shape::Hexagon => poly(
            &[(x0 + k, y0), (x1 - k, y0), (x1, b.cy()), (x1 - k, y1), (x0 + k, y1), (x0, b.cy())],
            5.,
        ),
        Shape::Parallelogram => poly(&[(x0 + k, y0), (x1, y0), (x1 - k, y1), (x0, y1)], 5.),
        Shape::ParallelogramAlt => poly(&[(x0, y0), (x1 - k, y0), (x1, y1), (x0 + k, y1)], 5.),
        Shape::Trapezoid => poly(&[(x0 + k, y0), (x1 - k, y0), (x1, y1), (x0, y1)], 5.),
        Shape::TrapezoidAlt => poly(&[(x0, y0), (x1, y0), (x1 - k, y1), (x0 + k, y1)], 5.),
        Shape::Flag => poly(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0 + k, b.cy())], 4.),
        Shape::Document => {
            let wave = 6.;
            paint(VectorPath::new((x0, y0)).line_to((x1, y0)).line_to((x1, y1 - wave)).cubic_to(
                (x1 - b.w * 0.25, y1 - wave * 2.5),
                (x0 + b.w * 0.4, y1 + wave * 1.2),
                (x0, y1 - wave),
            ))
        }
    };
    let (color, sub_color) = match &node.style.color {
        Some(Color::Rgba(c)) => {
            let a = (((c & 0xff) as f32) * 0.72).round() as u32;
            (Color::Rgba(*c), Color::Rgba((c & 0xffff_ff00) | a.min(255)))
        }
        Some(other) => (other.clone(), other.clone()),
        None => contrast_text(&node.style.fill)
            .unwrap_or_else(|| (token(look::TEXT), faded(look::TEXT, 0.72))),
    };
    let y = match node.shape {
        Shape::Cylinder => b.cy() + 3.,
        Shape::Document => b.cy() - 3.,
        _ => b.cy(),
    };
    if let Some(sub) = &label.subtitle {
        let total_h = label.title_h + SUBTITLE_GAP + label.sub_h;
        let top = y - total_h / 2.;
        out.push(
            VectorText::new(b.cx(), top + label.title_h / 2., label.title.clone(), look::TEXT_SIZE)
                .weight(Weight::Semibold)
                .color(color)
                .center()
                .into(),
        );
        out.push(
            VectorText::new(
                b.cx(),
                top + label.title_h + SUBTITLE_GAP + label.sub_h / 2.,
                sub.clone(),
                look::SMALL_SIZE,
            )
            .color(sub_color)
            .center()
            .into(),
        );
    } else {
        out.push(
            VectorText::new(b.cx(), y, label.title.clone(), look::TEXT_SIZE)
                .weight(Weight::Semibold)
                .color(color)
                .center()
                .into(),
        );
    }
    out
}
