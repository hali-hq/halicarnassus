//! Marks, drawn into the frame: thin bars rounded at their data end,
//! 2 px lines, ringed dots, washes under areas, pie slices, rules, ticks
//! and text, each with a tooltip.

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, TAU};

use hal_sdk::{Color, VectorCircle, VectorPath, VectorRect, VectorText, Weight};

use super::data::Datum;
use super::encode::{self, Rec};
use super::layout::{
    Frame, Out, PointShape, Pos, Prepared, Rect, SURFACE, Seg, StrokeDash, TICK_SIZE, seg_of,
    with_opacity,
};
use super::spec::{Baseline, Ch, Interp, MarkKind, Orient};
use crate::diagram::token;

/// Bars are at most this thick (unless the spec sets their width): the
/// rest of the band is air.
pub const BAR_MAX: f32 = 24.;
/// The round of a bar's data end.
const BAR_RADIUS: f32 = 4.;
/// The space between touching fills (stacked segments, grouped bars).
const GAP: f32 = 2.;
const LINE_WIDTH: f32 = 2.;
/// A dot's radius when nothing sizes it (an 8 px dot).
const DOT: f32 = 4.;

pub fn draw(p: &Prepared, f: &Frame, out: &mut Out) {
    match p.layer.mark.kind {
        MarkKind::Bar => bars(p, f, out),
        MarkKind::Line => lines(p, f, out, false),
        MarkKind::Area => lines(p, f, out, true),
        MarkKind::Point | MarkKind::Circle | MarkKind::Square => dots(p, f, out),
        MarkKind::Tick => ticks(p, f, out),
        MarkKind::Rule => rules(p, f, out),
        MarkKind::Text => texts(p, f, out),
        MarkKind::Rect => rects(p, f, out),
        MarkKind::Arc => arcs(p, f, out),
    }
}

/// A mark's color: its encoded color, a constant, the mark's own, or the
/// theme's first series; at the mark's and channel's opacity.
fn color(p: &Prepared, f: &Frame, rec: &Rec) -> Color {
    let mark = &p.layer.mark;
    let def = p.layer.enc.get(Ch::Color);
    let conditional = def
        .and_then(|d| d.condition.as_ref())
        .filter(|_| rec.cond(Ch::Color))
        .and_then(|(_, v)| v.as_str())
        .and_then(super::spec::color_of);
    let encoded = match def {
        _ if conditional.is_some() => conditional,
        Some(d) if d.is_data() => f.color.of(rec.get(Ch::Color)),
        Some(d) => d.value.as_ref().and_then(|v| v.as_str()).and_then(super::spec::color_of),
        None => None,
    };
    let fallback = || match mark.kind {
        MarkKind::Rule => token("text-muted"),
        MarkKind::Text => token("text"),
        _ => token(super::layout::SERIES[0]),
    };
    let base = encoded.or_else(|| mark.color.clone()).unwrap_or_else(fallback);
    let opacity = opacity_of(p, f, rec);
    if opacity < 1. { with_opacity(base, opacity) } else { base }
}

/// A mark's effective opacity: `mark.opacity` × encoded/conditional/constant `opacity`.
fn opacity_of(p: &Prepared, f: &Frame, rec: &Rec) -> f32 {
    let def = p.layer.enc.get(Ch::Opacity);
    let ch_opacity = if let Some(v) = def
        .and_then(|d| d.condition.as_ref())
        .filter(|_| rec.cond(Ch::Opacity))
        .and_then(|(_, v)| v.as_f64())
    {
        v as f32
    } else if def.is_some_and(|d| d.is_data()) {
        f.opacity.of(rec.get(Ch::Opacity)).unwrap_or(1.)
    } else {
        constant(p, Ch::Opacity).unwrap_or(1.)
    };
    (p.layer.mark.opacity.unwrap_or(1.) * ch_opacity).clamp(0., 1.)
}

/// A mark's stroke dash pattern: conditional, encoded, constant, or mark-level.
fn dash_of(p: &Prepared, f: &Frame, rec: &Rec) -> Option<(f32, f32)> {
    let def = p.layer.enc.get(Ch::StrokeDash);
    if let Some((_, v)) =
        def.and_then(|d| d.condition.as_ref()).filter(|_| rec.cond(Ch::StrokeDash))
    {
        return super::spec::dash_of(Some(v));
    }
    if def.is_some_and(|d| d.is_data()) {
        return match f.dash.of(rec.get(Ch::StrokeDash)) {
            Some(StrokeDash::Solid) => None,
            Some(StrokeDash::Dashed(d, g)) => Some((d, g)),
            None => p.layer.mark.dash,
        };
    }
    if let Some(v) = def.and_then(|d| d.value.as_ref()) {
        return super::spec::dash_of(Some(v));
    }
    p.layer.mark.dash
}

/// A mark's stroke width: conditional, encoded, constant, mark-level, or `default`.
fn stroke_width_of(p: &Prepared, f: &Frame, rec: &Rec, default: f32) -> f32 {
    let def = p.layer.enc.get(Ch::StrokeWidth);
    let w = if let Some(v) = def
        .and_then(|d| d.condition.as_ref())
        .filter(|_| rec.cond(Ch::StrokeWidth))
        .and_then(|(_, v)| v.as_f64())
    {
        v as f32
    } else if def.is_some_and(|d| d.is_data()) {
        f.stroke_width.of(rec.get(Ch::StrokeWidth)).unwrap_or(default)
    } else {
        constant(p, Ch::StrokeWidth).or(p.layer.mark.stroke_width).unwrap_or(default)
    };
    w.clamp(0., 20.)
}

/// A point/marker's shape: conditional, encoded, constant, or mark-level default.
fn shape_of(p: &Prepared, f: &Frame, rec: &Rec) -> PointShape {
    let def = p.layer.enc.get(Ch::Shape);
    if let Some(s) = def
        .and_then(|d| d.condition.as_ref())
        .filter(|_| rec.cond(Ch::Shape))
        .and_then(|(_, v)| v.as_str())
        .and_then(PointShape::parse)
    {
        return s;
    }
    if def.is_some_and(|d| d.is_data())
        && let Some(s) = f.shape.of(rec.get(Ch::Shape))
    {
        return s;
    }
    if let Some(s) = def.and_then(|d| d.value.as_ref()?.as_str()).and_then(PointShape::parse) {
        return s;
    }
    if p.layer.mark.kind == MarkKind::Square { PointShape::Square } else { PointShape::Circle }
}

/// Draw a marker (circle, diamond, square, triangle, cross) centred at `(x, y)`.
pub fn draw_marker(
    shape: PointShape,
    (x, y): (f32, f32),
    r: f32,
    c: Color,
    filled: bool,
    ring_width: f32,
    out: &mut Out,
) {
    let paint = |path: VectorPath| {
        if filled {
            if ring_width > 0. {
                path.fill(c.clone()).stroke(token(SURFACE), ring_width)
            } else {
                path.fill(c.clone())
            }
        } else {
            path.stroke(c.clone(), 1.5)
        }
    };
    match shape {
        PointShape::Circle => {
            let dot = VectorCircle::new(x, y, r);
            out.push(if filled {
                if ring_width > 0. {
                    dot.fill(c).stroke(token(SURFACE), ring_width)
                } else {
                    dot.fill(c)
                }
            } else {
                dot.stroke(c, 1.5)
            });
        }
        PointShape::Square => {
            let rect = VectorRect::new(x - r, y - r, 2. * r, 2. * r).radius(1.2);
            out.push(if filled {
                if ring_width > 0. {
                    rect.fill(c).stroke(token(SURFACE), ring_width)
                } else {
                    rect.fill(c)
                }
            } else {
                rect.stroke(c, 1.5)
            });
        }
        PointShape::Diamond => {
            let d = r * 1.18;
            let path =
                VectorPath::polyline([(x, y - d), (x + d, y), (x, y + d), (x - d, y)]).close();
            out.push(paint(path));
        }
        PointShape::TriangleUp => {
            let h = r * 1.15;
            let w = r * 1.15;
            let path =
                VectorPath::polyline([(x, y - h), (x + w, y + h * 0.8), (x - w, y + h * 0.8)])
                    .close();
            out.push(paint(path));
        }
        PointShape::TriangleDown => {
            let h = r * 1.15;
            let w = r * 1.15;
            let path =
                VectorPath::polyline([(x - w, y - h * 0.8), (x + w, y - h * 0.8), (x, y + h)])
                    .close();
            out.push(paint(path));
        }
        PointShape::Cross => {
            let s = r * 0.95;
            out.push(
                VectorPath::new((x - s, y - s)).line_to((x + s, y + s)).stroke(c.clone(), 1.75),
            );
            out.push(VectorPath::new((x + s, y - s)).line_to((x - s, y + s)).stroke(c, 1.75));
        }
    }
}

/// A channel's constant number (`{"value": 0.5}`).
fn constant(p: &Prepared, ch: Ch) -> Option<f32> {
    let def = p.layer.enc.get(ch)?;
    if def.is_data() {
        return None;
    }
    def.value.as_ref().and_then(|v| v.as_f64()).filter(|n| n.is_finite()).map(|n| n as f32)
}

fn tip(p: &Prepared, rec: &Rec) -> String {
    encode::tooltip(&p.enc, rec)
}

/// A hotspot with the record's tooltip, linking where `href` says (web
/// addresses only).
fn hotspot(p: &Prepared, rec: &Rec, r: Rect, radius: f32, out: &mut Out) {
    let link = match rec.get(Ch::Href) {
        Datum::Str(url) if url.starts_with("https://") || url.starts_with("http://") => url.clone(),
        _ => String::new(),
    };
    let tip = tip(p, rec);
    if link.is_empty() {
        out.hotspot(r, radius, tip);
    } else {
        out.link(r, radius, tip, link);
    }
}

/// Where a record sits along x or y: its value's place, a constant in px
/// (`value`), or the plot's middle when nothing places it.
fn place(p: &Prepared, f: &Frame, rec: &Rec, ch: Ch) -> Option<f32> {
    let (pos, start, len) = match ch {
        Ch::X => (&f.x, f.plot.x, f.plot.w),
        _ => (&f.y, f.plot.y, f.plot.h),
    };
    let Some(def) = p.layer.enc.get(ch) else { return Some(start + len / 2.) };
    if !def.is_data() && def.datum.is_none() {
        return Some(match def.value.as_ref() {
            Some(v) if v.as_str() == Some("width") || v.as_str() == Some("height") => start + len,
            Some(v) => start + v.as_f64().map_or(len / 2., |n| (n as f32).clamp(0., len)),
            None => start + len / 2.,
        });
    }
    let at = pos.map(rec.get(ch))?;
    Some(at + offset(p, f, rec, ch))
}

/// A dot's or line's shift within its band by `xOffset`/`yOffset`.
fn offset(p: &Prepared, f: &Frame, rec: &Rec, ch: Ch) -> f32 {
    let (off, domain, pos) = match ch {
        Ch::X => (Ch::XOffset, &f.x_offset, &f.x),
        _ => (Ch::YOffset, &f.y_offset, &f.y),
    };
    let (Some(band), true) = (pos.band(), p.layer.enc.data(off).is_some()) else { return 0. };
    let Some(ix) = domain.iter().position(|d| d == rec.get(off)) else { return 0. };
    let n = domain.len().max(1) as f32;
    let step = band.bandwidth / n;
    (ix as f32 + 0.5) * step - band.bandwidth / 2.
}

// ---- Bars ------------------------------------------------------------------------------

/// A bar from `m0` (its base) to `m1` (its data end) along the measure,
/// `d0`–`d1` across, the data end's corners rounded by `r`.
fn bar_path(d0: f32, d1: f32, m0: f32, m1: f32, r: f32, vertical: bool) -> VectorPath {
    let (d0, d1) = (d0.min(d1), d0.max(d1));
    let s = if m1 >= m0 { 1. } else { -1. };
    let r = r.min((d1 - d0) / 2.).min((m1 - m0).abs()).max(0.);
    let k = 0.5523 * r;
    let pt = |d: f32, m: f32| if vertical { (d, m) } else { (m, d) };
    let mut path = VectorPath::new(pt(d0, m0)).line_to(pt(d0, m1 - s * r));
    if r > 0. {
        path = path
            .cubic_to(pt(d0, m1 - s * r + s * k), pt(d0 + r - k, m1), pt(d0 + r, m1))
            .line_to(pt(d1 - r, m1))
            .cubic_to(pt(d1 - r + k, m1), pt(d1, m1 - s * r + s * k), pt(d1, m1 - s * r));
    } else {
        path = path.line_to(pt(d1, m1));
    }
    path.line_to(pt(d1, m0)).close()
}

/// Bars on a continuous axis without spans: as wide as the closest two
/// allow, up to `BAR_MAX`.
fn auto_width(p: &Prepared, pos: &Pos, len: f32) -> f32 {
    let mut at: Vec<f32> = p.enc.recs.iter().filter_map(|r| pos.map(r.get(p.dim()))).collect();
    at.sort_by(f32::total_cmp);
    at.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    let closest = at.windows(2).map(|w| w[1] - w[0]).fold(len / at.len().max(1) as f32, f32::min);
    (closest * 0.7).clamp(1., BAR_MAX)
}

fn bars(p: &Prepared, f: &Frame, out: &mut Out) {
    let vertical = p.orient == Orient::Vertical;
    let (dim, measure) = (p.dim(), p.measure());
    let (dpos, mpos) = if vertical { (&f.x, &f.y) } else { (&f.y, &f.x) };
    let (d_end, m_end) = if vertical { (Ch::X2, Ch::Y2) } else { (Ch::Y2, Ch::X2) };
    let (offsets, off_ch) =
        if vertical { (&f.x_offset, Ch::XOffset) } else { (&f.y_offset, Ch::YOffset) };
    let grouped = p.layer.enc.data(off_ch).is_some() && !offsets.is_empty();
    let (plot_d0, plot_len) = if vertical { (f.plot.x, f.plot.w) } else { (f.plot.y, f.plot.h) };
    let (plot_m0, plot_m1) =
        if vertical { (f.plot.bottom(), f.plot.y) } else { (f.plot.x, f.plot.right()) };
    let mark = &p.layer.mark;
    let explicit = mark.width.or(mark.size);
    let bar_max = f.bar_max;
    let binned = p.layer.enc.get(dim).is_some_and(|d| d.bin.is_some());
    let auto = matches!(dpos, Pos::Cont(_)).then(|| auto_width(p, dpos, plot_len));
    for (i, rec) in p.enc.recs.iter().enumerate() {
        // Across: the band (or its slot in a group), a span, or a point.
        let across = match dpos {
            Pos::Band(band) => {
                let Some(start) = band.map(rec.get(dim)) else { continue };
                let bw = band.bandwidth;
                if grouped {
                    let Some(ix) = offsets.iter().position(|d| d == rec.get(off_ch)) else {
                        continue;
                    };
                    let n = offsets.len() as f32;
                    let w = explicit
                        .unwrap_or_else(|| ((bw - (n - 1.) * GAP) / n).min(bar_max))
                        .max(0.5);
                    let group = n * w + (n - 1.) * GAP;
                    let d0 = start + (bw - group) / 2. + ix as f32 * (w + GAP);
                    (d0, d0 + w)
                } else {
                    let w = mark
                        .width_band
                        .map(|b| b * bw)
                        .or(explicit)
                        .unwrap_or_else(|| bw.min(bar_max))
                        .max(0.5);
                    (start + (bw - w) / 2., start + (bw + w) / 2.)
                }
            }
            Pos::Cont(_) => {
                let Some(a) = dpos.map(rec.get(dim)) else { continue };
                match dpos.map(rec.get(d_end)) {
                    Some(b) if binned => (a.min(b) + GAP / 2., a.max(b) - GAP / 2.),
                    Some(b) if p.layer.enc.get(d_end).is_some() => (a.min(b), a.max(b)),
                    Some(b) => {
                        // A time unit's span: a thin bar in its middle.
                        let w =
                            explicit.unwrap_or_else(|| ((a - b).abs() - GAP).clamp(1., bar_max));
                        let mid = (a + b) / 2.;
                        (mid - w / 2., mid + w / 2.)
                    }
                    None => {
                        let w = explicit.or(auto).unwrap_or(bar_max);
                        (a - w / 2., a + w / 2.)
                    }
                }
            }
            Pos::None => {
                let w = explicit.unwrap_or(bar_max);
                let mid = plot_d0 + plot_len / 2.;
                (mid - w / 2., mid + w / 2.)
            }
        };
        // Along: from the base (or the stack below) to the value.
        let ranged = p.layer.enc.get(m_end).is_some();
        let seg = seg_of(p, i);
        let (base, end, outer) = match (seg, mpos) {
            (Some(Seg { lo, hi, outer }), Pos::Cont(_)) => {
                let positive = rec.num(measure).is_none_or(|v| v >= 0.);
                let (b, e) = if positive { (lo, hi) } else { (hi, lo) };
                (mpos.map(&Datum::Num(b)), mpos.map(&Datum::Num(e)), outer)
            }
            (_, Pos::Cont(scale)) => {
                let e = mpos.map(rec.get(measure));
                let b = if ranged {
                    mpos.map(rec.get(m_end))
                } else {
                    let (lo, hi) =
                        (scale.domain.0.min(scale.domain.1), scale.domain.0.max(scale.domain.1));
                    let zero = if lo <= 0. && hi >= 0. {
                        0.
                    } else if lo > 0. {
                        lo
                    } else {
                        hi
                    };
                    Some(scale.map(zero))
                };
                (b, e, true)
            }
            (_, Pos::Band(band)) => {
                // Bars along categories (a Gantt-style row): fill the band.
                let Some(start) = band.map(rec.get(measure)) else { continue };
                (Some(start), Some(start + band.bandwidth), true)
            }
            (_, Pos::None) => (Some(plot_m0), Some(plot_m1), true),
        };
        let (Some(mut m0), Some(mut m1)) = (base, end) else { continue };
        if ranged && m0 > m1 {
            std::mem::swap(&mut m0, &mut m1);
        }
        if !outer {
            // A gap before the next segment.
            let s = if m1 >= m0 { 1. } else { -1. };
            let len = (m1 - m0).abs();
            m1 -= s * GAP.min(len * 0.5);
        }
        if (m1 - m0).abs() < 0.01 || across.1 - across.0 < 0.01 {
            continue;
        }
        let fill = color(p, f, rec);
        let thick = (across.1 - across.0).abs();
        let radius = if outer { BAR_RADIUS.min(thick * 0.35) } else { 0. };
        if ranged {
            let (x, y, w, h) = if vertical {
                (across.0, m0.min(m1), across.1 - across.0, (m1 - m0).abs())
            } else {
                (m0.min(m1), across.0, (m1 - m0).abs(), across.1 - across.0)
            };
            let r = BAR_RADIUS.min(w / 2.).min(h / 2.);
            out.push(VectorRect::new(x, y, w, h).radius(r).fill(fill));
        } else {
            out.push(bar_path(across.0, across.1, m0, m1, radius, vertical).fill(fill));
        }
        let (d0, d1) = (across.0 - 2., across.1 + 2.);
        let (d0, d1) =
            if d1 - d0 < 14. { ((d0 + d1) / 2. - 7., (d0 + d1) / 2. + 7.) } else { (d0, d1) };
        let (lo, hi) = (m0.min(m1) - 2., m0.max(m1) + 2.);
        let r = if vertical {
            Rect { x: d0, y: lo, w: d1 - d0, h: hi - lo }
        } else {
            Rect { x: lo, y: d0, w: hi - lo, h: d1 - d0 }
        };
        hotspot(p, rec, r, BAR_RADIUS, out);
    }
}

// ---- Lines and areas -------------------------------------------------------------------

/// The records in series (by color, detail, dash, width and shape), each in
/// order along its dimension.
fn series(p: &Prepared, f: &Frame) -> Vec<Vec<usize>> {
    let dim = p.dim();
    type Key = (Datum, Datum, Datum, Datum, Datum);
    let mut groups: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
    for (i, r) in p.enc.recs.iter().enumerate() {
        let key = (
            r.get(Ch::Color).clone(),
            r.get(Ch::Detail).clone(),
            r.get(Ch::StrokeDash).clone(),
            r.get(Ch::StrokeWidth).clone(),
            r.get(Ch::Shape).clone(),
        );
        groups.entry(key).or_default().push(i);
    }
    let pos = if dim == Ch::X { &f.x } else { &f.y };
    let ordered = p.layer.enc.data(Ch::Order).is_some();
    let key = |i: usize| -> f64 {
        let r = &p.enc.recs[i];
        if ordered {
            return r.num(Ch::Order).unwrap_or(f64::MAX);
        }
        match pos {
            Pos::Band(b) => b.index(r.get(dim)).map_or(f64::MAX, |i| i as f64),
            _ => r.num(dim).unwrap_or(f64::MAX),
        }
    };
    let mut out: Vec<Vec<usize>> = groups.into_values().collect();
    for s in &mut out {
        s.sort_by(|a, b| key(*a).total_cmp(&key(*b)).then(a.cmp(b)));
    }
    // Drawn in the legend's order, so the first series is under the rest.
    if let super::layout::ColorScale::Categorical { domain, .. } = &f.color {
        out.sort_by_key(|s| {
            s.first()
                .and_then(|i| domain.iter().position(|d| d == p.enc.recs[*i].get(Ch::Color)))
                .unwrap_or(usize::MAX)
        });
    }
    out
}

/// Segments through `pts` (after the first, which the path starts at), as
/// `interp` says. Points go along x (`swap` for lines along y).
fn curve(mut path: VectorPath, pts: &[(f32, f32)], interp: Interp, swap: bool) -> VectorPath {
    let sw = |p: (f32, f32)| if swap { (p.1, p.0) } else { p };
    let pts: Vec<(f32, f32)> = pts.iter().copied().map(sw).collect();
    let n = pts.len();
    if n < 2 {
        return path;
    }
    match interp {
        Interp::Linear => {
            for p in &pts[1..] {
                path = path.line_to(sw(*p));
            }
        }
        Interp::Step | Interp::StepAfter | Interp::StepBefore => {
            for w in pts.windows(2) {
                let ((x0, y0), (x1, y1)) = (w[0], w[1]);
                let mid = match interp {
                    Interp::Step => (x0 + x1) / 2.,
                    Interp::StepAfter => x1,
                    _ => x0,
                };
                path = path.line_to(sw((mid, y0))).line_to(sw((mid, y1))).line_to(sw((x1, y1)));
            }
        }
        Interp::Monotone => {
            // An area's base runs backwards: the same curve, walked back.
            let decreasing = pts.windows(2).all(|w| w[1].0 < w[0].0);
            let increasing = pts.windows(2).all(|w| w[1].0 > w[0].0);
            if !increasing && !decreasing {
                return curve(
                    path,
                    &pts.iter().copied().map(sw).collect::<Vec<_>>(),
                    Interp::Linear,
                    swap,
                );
            }
            let mut ascending = pts;
            if decreasing {
                ascending.reverse();
            }
            let tangents = monotone_tangents(&ascending);
            // Each segment's (control 1, control 2, end), left to right.
            let segments: Vec<_> = (0..n - 1)
                .map(|i| {
                    let ((x0, y0), (x1, y1)) = (ascending[i], ascending[i + 1]);
                    let h = (x1 - x0) / 3.;
                    let c1 = (x0 + h, y0 + tangents[i] * h);
                    let c2 = (x1 - h, y1 - tangents[i + 1] * h);
                    (c1, c2, (x0, y0), (x1, y1))
                })
                .collect();
            if decreasing {
                for (c1, c2, start, _) in segments.into_iter().rev() {
                    path = path.cubic_to(sw(c2), sw(c1), sw(start));
                }
            } else {
                for (c1, c2, _, end) in segments {
                    path = path.cubic_to(sw(c1), sw(c2), sw(end));
                }
            }
        }
    }
    path
}

/// Slopes at each point for a curve that doesn't overshoot (d3's
/// `monotoneX`).
fn monotone_tangents(pts: &[(f32, f32)]) -> Vec<f32> {
    let n = pts.len();
    let secant = |i: usize| (pts[i + 1].1 - pts[i].1) / (pts[i + 1].0 - pts[i].0);
    let mut t = vec![0.; n];
    for i in 1..n - 1 {
        let (h0, h1) = (pts[i].0 - pts[i - 1].0, pts[i + 1].0 - pts[i].0);
        let (s0, s1) = (secant(i - 1), secant(i));
        let p = (s0 * h1 + s1 * h0) / (h0 + h1);
        t[i] = (s0.signum() + s1.signum()) * s0.abs().min(s1.abs()).min(0.5 * p.abs());
        if !t[i].is_finite() {
            t[i] = 0.;
        }
    }
    let end = |s: f32, inner: f32| {
        let v = (3. * s - inner) / 2.;
        if v.is_finite() { v } else { 0. }
    };
    t[0] = end(secant(0), t[1]);
    t[n - 1] = end(secant(n - 2), t[n - 2]);
    if n == 2 {
        t[0] = secant(0);
        t[1] = secant(0);
    }
    t
}

fn lines(p: &Prepared, f: &Frame, out: &mut Out, area: bool) {
    let mark = &p.layer.mark;
    let swap = p.orient == Orient::Horizontal && !area;
    let mut markers: Vec<(f32, f32, Color, PointShape)> = Vec::new();
    let total_pts = p.enc.recs.len();
    // On very dense multi-line charts (thousands of points), stride hotspots so
    // every series remains hoverable within the global hotspot budget.
    let stride = if total_pts > 1200 { (total_pts / 900).max(1) } else { 1 };
    for s in series(p, f) {
        // (x, y, base) for each record with a place.
        let mut pts: Vec<(usize, (f32, f32), f32)> = Vec::with_capacity(s.len());
        for &i in &s {
            let rec = &p.enc.recs[i];
            let (Some(x), Some(y)) = (place(p, f, rec, Ch::X), place(p, f, rec, Ch::Y)) else {
                continue;
            };
            let (top, base) = match (seg_of(p, i), &f.y) {
                (Some(seg), Pos::Cont(scale)) if area => (scale.map(seg.hi), scale.map(seg.lo)),
                (_, Pos::Cont(scale)) if area => {
                    let (lo, hi) =
                        (scale.domain.0.min(scale.domain.1), scale.domain.0.max(scale.domain.1));
                    let zero = if lo <= 0. && hi >= 0. { 0. } else { lo };
                    (y, scale.map(zero))
                }
                _ => (y, f.plot.bottom()),
            };
            if !top.is_finite() || !base.is_finite() {
                continue;
            }
            pts.push((i, (x, top), base));
        }
        let Some(&(first, start, _)) = pts.first() else { continue };
        let first_rec = &p.enc.recs[first];
        let line_color = color(p, f, first_rec);
        let line_dash = dash_of(p, f, first_rec);
        let line_shape = shape_of(p, f, first_rec);
        let top: Vec<(f32, f32)> = pts.iter().map(|(_, xy, _)| *xy).collect();
        if area && pts.len() > 1 {
            let stacked = p.stack.is_some();
            let wash = mark.opacity.map_or(if stacked { 0.45 } else { 0.14 }, |o| o * 0.6);
            let base: Vec<(f32, f32)> = pts.iter().rev().map(|(_, (x, _), b)| (*x, *b)).collect();
            let mut path = curve(VectorPath::new(start), &top, mark.interpolate, false);
            path = path.line_to(base[0]);
            path = curve(path, &base, mark.interpolate, false).close();
            let fill = match color(p, f, first_rec) {
                c if mark.opacity.is_some() => c,
                c => with_opacity(c, wash),
            };
            out.push(path.fill(fill));
        }
        if top.len() > 1 {
            let default_w = if area { 1.5 } else { LINE_WIDTH };
            let width = stroke_width_of(p, f, first_rec, default_w);
            if width > 0. {
                let mut path = curve(VectorPath::new(start), &top, mark.interpolate, swap)
                    .stroke(line_color.clone(), width);
                if let Some((dash, gap)) = line_dash {
                    path = path.dashed(dash, gap);
                }
                out.push(path);
            }
        }
        let dots = mark.point || top.len() == 1;
        let last_ix = pts.len().saturating_sub(1);
        for (idx, (i, (x, y), _)) in pts.iter().enumerate() {
            if dots {
                markers.push((*x, *y, line_color.clone(), line_shape));
            }
            if stride == 1 || idx % stride == 0 || idx == last_ix {
                let rec = &p.enc.recs[*i];
                hotspot(p, rec, Rect { x: x - 9., y: y - 9., w: 18., h: 18. }, 9., out);
            }
        }
    }
    for (x, y, c, shape) in markers {
        draw_marker(shape, (x, y), DOT, c, true, 1.5, out);
    }
}

// ---- Dots, ticks, rects ----------------------------------------------------------------

/// A dot's radius: by its size, the mark's, or the default.
fn radius(p: &Prepared, f: &Frame, rec: &Rec) -> f32 {
    let area = |a: f32| (a.max(0.) / std::f32::consts::PI).sqrt();
    if let (Some((lo, hi)), Some(v)) = (f.size, rec.num(Ch::Size))
        && p.layer.enc.data(Ch::Size).is_some()
    {
        let t = if hi > lo { ((v - lo) / (hi - lo)).clamp(0., 1.) } else { 1. };
        return area(16. + 380. * t as f32).max(1.5);
    }
    if let Some(size) = constant(p, Ch::Size).or(p.layer.mark.size) {
        return area(size).clamp(1., 60.);
    }
    DOT
}

fn dots(p: &Prepared, f: &Frame, out: &mut Out) {
    let mark = &p.layer.mark;
    let many = p.enc.recs.len() > 150;
    let filled = mark.filled.unwrap_or(true);
    for rec in &p.enc.recs {
        let (Some(x), Some(y)) = (place(p, f, rec, Ch::X), place(p, f, rec, Ch::Y)) else {
            continue;
        };
        let r = radius(p, f, rec);
        let mut c = color(p, f, rec);
        if many && mark.opacity.is_none() && p.layer.enc.get(Ch::Opacity).is_none() {
            c = with_opacity(c, 0.8);
        }
        let shape = shape_of(p, f, rec);
        draw_marker(shape, (x, y), r, c, filled, 1.5, out);
        let h = (2. * r + 4.).max(16.);
        hotspot(p, rec, Rect { x: x - h / 2., y: y - h / 2., w: h, h }, h / 2., out);
    }
}

fn ticks(p: &Prepared, f: &Frame, out: &mut Out) {
    let vertical = p.orient == Orient::Vertical;
    let mark = &p.layer.mark;
    let dpos = if vertical { &f.x } else { &f.y };
    let len = mark
        .size
        .unwrap_or_else(|| dpos.band().map_or(14., |b| (b.bandwidth * 0.7).clamp(6., 20.)));
    let thick = mark.thickness.unwrap_or(1.5);
    for rec in &p.enc.recs {
        let (Some(x), Some(y)) = (place(p, f, rec, Ch::X), place(p, f, rec, Ch::Y)) else {
            continue;
        };
        let (a, b) = if vertical {
            ((x - len / 2., y), (x + len / 2., y))
        } else {
            ((x, y - len / 2.), (x, y + len / 2.))
        };
        out.push(VectorPath::new(a).line_to(b).stroke(color(p, f, rec), thick));
        let r = if vertical {
            Rect { x: x - len / 2. - 2., y: y - 6., w: len + 4., h: 12. }
        } else {
            Rect { x: x - 6., y: y - len / 2. - 2., w: 12., h: len + 4. }
        };
        hotspot(p, rec, r, 3., out);
    }
}

fn rects(p: &Prepared, f: &Frame, out: &mut Out) {
    for rec in &p.enc.recs {
        let span = |ch: Ch, end: Ch, pos: &Pos, start: f32, len: f32| -> Option<(f32, f32)> {
            if p.layer.enc.get(ch).is_none() {
                return Some((start, start + len));
            }
            match pos {
                Pos::Band(b) => b.map(rec.get(ch)).map(|a| (a, a + b.bandwidth)),
                _ => {
                    let a = pos.map(rec.get(ch))?;
                    let b = pos.map(rec.get(end))?;
                    Some((a.min(b), a.max(b)))
                }
            }
        };
        let Some((x0, x1)) = span(Ch::X, Ch::X2, &f.x, f.plot.x, f.plot.w) else { continue };
        let Some((y0, y1)) = span(Ch::Y, Ch::Y2, &f.y, f.plot.y, f.plot.h) else { continue };
        let r = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        if r.w <= 0. || r.h <= 0. {
            continue;
        }
        let radius = 2f32.min(r.w / 4.).min(r.h / 4.);
        out.push(VectorRect::new(r.x, r.y, r.w, r.h).radius(radius).fill(color(p, f, rec)));
        hotspot(p, rec, r, radius, out);
    }
}

// ---- Rules and text --------------------------------------------------------------------

fn rules(p: &Prepared, f: &Frame, out: &mut Out) {
    let mark = &p.layer.mark;
    let enc = &p.layer.enc;
    let has = |ch| enc.get(ch).is_some();
    for rec in &p.enc.recs {
        let end = |ch: Ch, pos: &Pos| pos.map(rec.get(ch));
        let (a, b) = match (has(Ch::X), has(Ch::Y)) {
            (true, true) => {
                let (Some(x), Some(y)) = (place(p, f, rec, Ch::X), place(p, f, rec, Ch::Y)) else {
                    continue;
                };
                match (has(Ch::X2), has(Ch::Y2)) {
                    (false, false) => continue,
                    (x2, y2) => {
                        let x1 = if x2 { end(Ch::X2, &f.x).unwrap_or(x) } else { x };
                        let y1 = if y2 { end(Ch::Y2, &f.y).unwrap_or(y) } else { y };
                        ((x, y), (x1, y1))
                    }
                }
            }
            (true, false) => {
                let Some(x) = place(p, f, rec, Ch::X) else { continue };
                ((x, f.plot.y), (x, f.plot.bottom()))
            }
            (false, true) => {
                let Some(y) = place(p, f, rec, Ch::Y) else { continue };
                let x0 = if has(Ch::X2) { end(Ch::X2, &f.x).unwrap_or(f.plot.x) } else { f.plot.x };
                ((x0, y), (f.plot.right(), y))
            }
            (false, false) => continue,
        };
        let width = stroke_width_of(p, f, rec, mark.size.unwrap_or(1.)).clamp(0.25, 12.);
        let mut path = VectorPath::new(a).line_to(b).stroke(color(p, f, rec), width);
        if let Some((dash, gap)) = dash_of(p, f, rec) {
            path = path.dashed(dash, gap);
        }
        out.push(path);
        let r = Rect {
            x: a.0.min(b.0) - 4.,
            y: a.1.min(b.1) - 4.,
            w: (a.0 - b.0).abs() + 8.,
            h: (a.1 - b.1).abs() + 8.,
        };
        hotspot(p, rec, r, 4., out);
    }
}

fn texts(p: &Prepared, f: &Frame, out: &mut Out) {
    let mark = &p.layer.mark;
    let enc = &p.layer.enc;
    let size =
        constant(p, Ch::Size).or(mark.font_size).or(mark.size).unwrap_or(TICK_SIZE).clamp(4., 72.);
    let polar = enc.get(Ch::Theta).is_some();
    let colored = enc.get(Ch::Color).is_some_and(|d| !d.is_data());
    let ink = if colored || mark.color.is_some() { None } else { Some(token("text")) };
    for (i, rec) in p.enc.recs.iter().enumerate() {
        let content = match enc.get(Ch::Text) {
            Some(def) if def.is_data() || def.datum.is_some() => {
                encode::text_of(def, rec.get(Ch::Text))
            }
            Some(def) => def.value.as_ref().map(|v| Datum::from_json(v).text()).unwrap_or_default(),
            None => mark.text.clone().unwrap_or_default(),
        };
        let content: String = content.chars().take(200).collect();
        if content.trim().is_empty() {
            continue;
        }
        let at = if polar {
            let Some(seg) = seg_of(p, i) else { continue };
            let (cx, cy) = (f.plot.x + f.plot.w / 2., f.plot.y + f.plot.h / 2.);
            let outer = f.plot.w / 2.;
            let r = mark.radius.unwrap_or(outer * 0.75).min(outer * 1.4);
            let a = (seg.lo + seg.hi) as f32 / 2. * TAU;
            Some((cx + r * a.sin(), cy - r * a.cos()))
        } else {
            place(p, f, rec, Ch::X).zip(place(p, f, rec, Ch::Y))
        };
        let Some((x, y)) = at else { continue };
        let fill = ink.clone().unwrap_or_else(|| color(p, f, rec));
        let base_dy = match mark.baseline {
            Some(Baseline::Top) => size * 0.55,
            Some(Baseline::Bottom) => -size * 0.55,
            Some(Baseline::Middle) | None => 0.,
        };
        let mut t = VectorText::new(x + mark.dx, y + mark.dy + base_dy, content, size).color(fill);
        if mark.bold {
            t = t.weight(Weight::Semibold);
        }
        t = match mark.align {
            Some(super::spec::Align::Left) => t,
            Some(super::spec::Align::Right) => t.end(),
            _ => t.center(),
        };
        out.push(t);
    }
}

// ---- Arcs ------------------------------------------------------------------------------

/// A point on a circle around (`cx`, `cy`), `a` radians clockwise from
/// twelve o'clock.
fn polar(cx: f32, cy: f32, r: f32, a: f32) -> (f32, f32) {
    (cx + r * a.sin(), cy - r * a.cos())
}

/// Cubic segments along a circle from `a0` to `a1` (either way round).
fn arc_to(mut path: VectorPath, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> VectorPath {
    let parts = ((a1 - a0).abs() / FRAC_PI_2).ceil().max(1.) as usize;
    let step = (a1 - a0) / parts as f32;
    let k = 4. / 3. * (step / 4.).tan();
    for i in 0..parts {
        let (s, e) = (a0 + step * i as f32, a0 + step * (i + 1) as f32);
        let (p0, p3) = (polar(cx, cy, r, s), polar(cx, cy, r, e));
        let c1 = (p0.0 + k * r * s.cos(), p0.1 + k * r * s.sin());
        let c2 = (p3.0 - k * r * e.cos(), p3.1 - k * r * e.sin());
        path = path.cubic_to(c1, c2, p3);
    }
    path
}

fn arcs(p: &Prepared, f: &Frame, out: &mut Out) {
    let mark = &p.layer.mark;
    let (cx, cy) = (f.plot.x + f.plot.w / 2., f.plot.y + f.plot.h / 2.);
    let outer = mark.outer_radius.or(mark.radius).unwrap_or(f.plot.w / 2.).clamp(4., f.plot.w);
    let inner = mark.inner_radius.unwrap_or(0.).clamp(0., outer - 1.);
    let slices = p
        .enc
        .recs
        .iter()
        .enumerate()
        .filter(|(i, _)| seg_of(p, *i).is_some_and(|s| s.hi > s.lo))
        .count();
    for (i, rec) in p.enc.recs.iter().enumerate() {
        let Some(seg) = seg_of(p, i) else { continue };
        let (a0, a1) = (seg.lo as f32 * TAU, seg.hi as f32 * TAU);
        if a1 - a0 < 1e-4 {
            continue;
        }
        let fill = color(p, f, rec);
        if a1 - a0 > TAU - 1e-3 {
            // The whole circle: a disc, or a ring for a donut.
            if inner > 0. {
                let ring =
                    VectorCircle::new(cx, cy, (outer + inner) / 2.).stroke(fill, outer - inner);
                out.push(ring);
            } else {
                out.push(VectorCircle::new(cx, cy, outer).fill(fill));
            }
        } else {
            let mut path = arc_to(VectorPath::new(polar(cx, cy, outer, a0)), cx, cy, outer, a0, a1);
            path = if inner > 0. {
                arc_to(path.line_to(polar(cx, cy, inner, a1)), cx, cy, inner, a1, a0)
            } else {
                path.line_to((cx, cy))
            };
            let mut path = path.close().fill(fill);
            if slices > 1 {
                path = path.stroke(token(SURFACE), 2.);
            }
            out.push(path);
        }
        let mid = (a0 + a1) / 2.;
        let r = (outer + inner) / 2.;
        let arc_len = (a1 - a0) * r;
        let side = arc_len.min(outer - inner).clamp(12., 32.);
        let (hx, hy) = polar(cx, cy, r, mid);
        hotspot(
            p,
            rec,
            Rect { x: hx - side / 2., y: hy - side / 2., w: side, h: side },
            side / 2.,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use hal_sdk::VectorSegment;

    use super::*;

    #[test]
    fn monotone_curves_dont_overshoot() {
        let pts = [(0., 0.), (1., 10.), (2., 10.), (3., 0.)];
        let t = monotone_tangents(&pts);
        assert_eq!(t[1], 0.);
        assert_eq!(t[2], 0.);
        let two = monotone_tangents(&[(0., 0.), (2., 4.)]);
        assert_eq!(two, [2., 2.]);
        // Repeated x doesn't make NaNs.
        let flat = monotone_tangents(&[(0., 0.), (0., 4.), (1., 1.)]);
        assert!(flat.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn monotone_curves_run_either_way() {
        let pts = [(0., 0.), (10., 5.), (20., 2.)];
        let forward = curve(VectorPath::new(pts[0]), &pts, Interp::Monotone, false);
        let back: Vec<(f32, f32)> = pts.iter().rev().copied().collect();
        let backward = curve(VectorPath::new(back[0]), &back, Interp::Monotone, false);
        let cubics = |p: &VectorPath| {
            p.segments.iter().filter(|s| matches!(s, VectorSegment::CubicTo(_))).count()
        };
        assert_eq!((cubics(&forward), cubics(&backward)), (2, 2));
        // The backward curve's controls are the forward one's, swapped.
        let (VectorSegment::CubicTo((f1, f2, _)), VectorSegment::CubicTo((b1, b2, end))) =
            (&forward.segments[0], &backward.segments[1])
        else {
            panic!("not cubics")
        };
        assert_eq!((b1, b2, *end), (f2, f1, (0., 0.)));
    }

    #[test]
    fn bars_round_only_their_data_end() {
        let up = bar_path(0., 20., 100., 40., 4., true);
        assert_eq!(up.start, (0., 100.));
        assert!(up.closed);
        // Lying bars swap the axes.
        let side = bar_path(0., 20., 10., 90., 4., false);
        assert_eq!(side.start, (10., 0.));
        // A bar shorter than its radius isn't bent out of shape.
        let tiny = bar_path(0., 20., 100., 99., 4., true);
        assert!(tiny.segments.len() >= 3);
    }

    #[test]
    fn arcs_go_round_in_quarters() {
        let path = arc_to(VectorPath::new(polar(0., 0., 10., 0.)), 0., 0., 10., 0., TAU);
        assert_eq!(path.segments.len(), 4);
        let (x, y) = polar(0., 0., 10., FRAC_PI_2);
        assert!((x - 10.).abs() < 1e-4 && y.abs() < 1e-4);
    }
}
