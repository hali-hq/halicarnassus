//! The chart's frame: scales shared by the layers, stacking, the plot's
//! size, and its axes, gridlines, legend and title around it. The marks
//! themselves are drawn by [`super::marks`].

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    Color, TextMeasure, VectorPath, VectorRect, VectorScene, VectorShape, VectorText, Weight,
};

use super::data::Datum;
use super::encode::{self, Encoded};
use super::format;
use super::marks;
use super::scale::{self, Band, Continuous, Kind};
use super::spec::{Ch, Chart, Def, Layer, MarkKind, Orient, Size, Sort, Stack, Ty};
use crate::diagram::{look, token};

/// Records drawn across all layers, at most.
pub const MAX_RECORDS: usize = 20_000;
/// Categories on one axis or in one legend, at most.
const MAX_CATEGORIES: usize = 500;

pub const SURFACE: &str = "code-bg";
pub const TICK_SIZE: f32 = look::SMALL_SIZE;
const TITLE_SIZE: f32 = 14.;
const SUBTITLE_SIZE: f32 = 12.;
const PAD: f32 = 10.;
const GRID: &str = "border";
const BASELINE: &str = "border-strong";
const LABEL: &str = "text-muted";

/// The theme's categorical colors, in the order that keeps neighbours
/// apart for colour-blind readers in Dark and Light (checked with the
/// dataviz skill's validator). A 9th category isn't given a 10th color:
/// the rest share a faint "other".
pub const SERIES: [&str; 8] = [
    "series-1", "series-4", "series-7", "series-3", "series-5", "series-8", "series-2", "series-6",
];
const OTHER: &str = "text-faint";

#[derive(Clone, Copy, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// Where one axis's values go.
#[derive(Clone, Debug)]
pub enum Pos {
    /// Nothing on this axis: marks sit in the middle.
    None,
    Band(Band),
    Cont(Continuous),
}

impl Pos {
    /// A value's place: a band's middle, or along the scale.
    pub fn map(&self, d: &Datum) -> Option<f32> {
        match self {
            Pos::None => None,
            Pos::Band(b) => b.center(d),
            Pos::Cont(c) => d.num().map(|n| c.map(n)).filter(|p| p.is_finite()),
        }
    }

    pub fn band(&self) -> Option<&Band> {
        match self {
            Pos::Band(b) => Some(b),
            _ => None,
        }
    }
}

/// Colors for values.
#[derive(Clone, Debug)]
pub enum ColorScale {
    None,
    Categorical { domain: Vec<Datum>, colors: Vec<Color> },
    Sequential { lo: f64, hi: f64, ends: Option<(u32, u32)> },
}

impl ColorScale {
    pub fn of(&self, d: &Datum) -> Option<Color> {
        match self {
            ColorScale::None => None,
            ColorScale::Categorical { domain, colors } => {
                let ix = domain.iter().position(|v| v == d)?;
                Some(colors.get(ix).cloned().unwrap_or_else(|| token(OTHER)))
            }
            ColorScale::Sequential { lo, hi, ends } => {
                let n = d.num()?;
                let t = if hi > lo { ((n - lo) / (hi - lo)).clamp(0., 1.) as f32 } else { 1. };
                // Spans past f64's range (±1e308) make NaN: the ramp's middle.
                let t = if t.is_finite() { t } else { 0.5 };
                Some(sequential(t, *ends))
            }
        }
    }
}

/// One hue from light to dark: the theme's first series color, fading
/// out towards low values; or between two colors the spec gives.
pub fn sequential(t: f32, ends: Option<(u32, u32)>) -> Color {
    match ends {
        Some((a, b)) => {
            let ch = |c: u32, shift: u32| ((c >> shift) & 0xff) as f32;
            let mix = |shift| {
                let v = ch(a, shift) + (ch(b, shift) - ch(a, shift)) * t;
                (v.round().clamp(0., 255.) as u32) << shift
            };
            Color::Rgba(mix(24) | mix(16) | mix(8) | mix(0))
        }
        None => Color::Faded((SERIES[0].into(), 0.12 + 0.88 * t)),
    }
}

/// `color` at `opacity`.
pub fn with_opacity(color: Color, opacity: f32) -> Color {
    let opacity = opacity.clamp(0., 1.);
    match color {
        Color::Token(t) => Color::Faded((t, opacity)),
        Color::Faded((t, a)) => Color::Faded((t, a * opacity)),
        Color::Rgba(c) => {
            let a = ((c & 0xff) as f32 * opacity).round() as u32;
            Color::Rgba((c & 0xffff_ff00) | a.min(255))
        }
    }
}

/// A stacked mark's extent along its measure, and whether it's the
/// stack's outer end (rounded, no gap after it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seg {
    pub lo: f64,
    pub hi: f64,
    pub outer: bool,
}

/// A layer ready to draw.
pub struct Prepared<'a> {
    pub layer: &'a Layer,
    pub enc: Encoded,
    pub orient: Orient,
    pub stack: Option<Vec<Option<Seg>>>,
    pub normalized: bool,
}

impl Prepared<'_> {
    /// The channel its marks grow along: y for upright bars.
    pub fn measure(&self) -> Ch {
        if self.orient == Orient::Vertical { Ch::Y } else { Ch::X }
    }

    /// The channel its marks stand on: x for upright bars.
    pub fn dim(&self) -> Ch {
        if self.orient == Orient::Vertical { Ch::X } else { Ch::Y }
    }
}

/// Everything the marks need to place themselves.
pub struct Frame {
    pub plot: Rect,
    pub x: Pos,
    pub y: Pos,
    pub x_offset: Vec<Datum>,
    pub y_offset: Vec<Datum>,
    pub color: ColorScale,
    /// Value to area (px²), for points.
    pub size: Option<(f64, f64)>,
}

/// Shapes in drawing order, and hotspots (drawn on top by the host).
#[derive(Default)]
pub struct Out {
    pub shapes: Vec<VectorShape>,
    pub hotspots: usize,
}

impl Out {
    /// Add a shape, unless a coordinate is NaN or infinite (values past
    /// f64's range can make them): the host would drop it anyway.
    pub fn push(&mut self, shape: impl Into<VectorShape>) {
        let shape = shape.into();
        if finite(&shape) {
            self.shapes.push(shape);
        }
    }

    /// A tooltip-only hotspot, while there's room for more.
    pub fn hotspot(&mut self, r: Rect, radius: f32, tip: String) {
        if !tip.is_empty() {
            self.link(r, radius, tip, String::new());
        }
    }

    /// A hotspot that opens `action` (a web address), or only shows its
    /// tooltip when that's empty.
    pub fn link(&mut self, r: Rect, radius: f32, tip: String, action: String) {
        const MAX_HOTSPOTS: usize = 3000;
        let placed = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite());
        if self.hotspots >= MAX_HOTSPOTS || !placed || !(r.w > 0. && r.h > 0.) {
            return;
        }
        self.hotspots += 1;
        let spot =
            hal_sdk::VectorHotspot::new(r.x, r.y, r.w, r.h, action).radius(radius).tooltip(tip);
        self.shapes.push(spot.into());
    }
}

/// Whether every coordinate and size of `shape` is a number the host can
/// place (values past f64's range make NaN and infinities).
pub fn finite(shape: &VectorShape) -> bool {
    use hal_sdk::VectorSegment;
    let ok = |p: (f32, f32)| p.0.is_finite() && p.1.is_finite();
    match shape {
        VectorShape::Rect(r) => [r.x, r.y, r.w, r.h, r.radius].iter().all(|v| v.is_finite()),
        VectorShape::Circle(c) => [c.x, c.y, c.radius].iter().all(|v| v.is_finite()),
        VectorShape::Text(t) => ok((t.x, t.y)) && t.size.is_finite(),
        VectorShape::Hotspot(h) => [h.x, h.y, h.w, h.h].iter().all(|v| v.is_finite()),
        VectorShape::Path(p) => {
            ok(p.start)
                && p.segments.iter().all(|s| match s {
                    VectorSegment::LineTo(a) => ok(*a),
                    VectorSegment::CubicTo((a, b, c)) => ok(*a) && ok(*b) && ok(*c),
                })
        }
    }
}

/// The chart drawn, and what kind it is (for its header).
pub fn draw(chart: &Chart, m: &mut dyn super::Measure) -> Result<(VectorScene, String), String> {
    let mut layers: Vec<Prepared> = Vec::with_capacity(chart.layers.len());
    let mut total = 0;
    for layer in &chart.layers {
        let enc = encode::encode(layer);
        total += enc.recs.len();
        if total > MAX_RECORDS {
            return Err(format!(
                "The chart makes more than {MAX_RECORDS} marks, too many to draw."
            ));
        }
        layers.push(Prepared {
            layer,
            enc,
            orient: Orient::Vertical,
            stack: None,
            normalized: false,
        });
    }
    let polar = layers
        .iter()
        .any(|p| p.layer.mark.kind == MarkKind::Arc || p.layer.enc.data(Ch::Theta).is_some());
    let kind = kind_of(&layers, polar);
    let header = Header::new(chart, m);
    let scene = if polar {
        draw_polar(&mut layers, header, chart, m)?
    } else {
        draw_xy(&mut layers, header, chart, m)?
    };
    Ok((scene, kind))
}

fn kind_of(layers: &[Prepared], polar: bool) -> String {
    if polar {
        let donut = layers.iter().any(|p| p.layer.mark.inner_radius.is_some_and(|r| r > 0.));
        return if donut { "donut chart" } else { "pie chart" }.into();
    }
    let main = layers
        .iter()
        .find(|p| !matches!(p.layer.mark.kind, MarkKind::Rule | MarkKind::Text))
        .or_else(|| layers.first());
    let Some(p) = main else { return "chart".into() };
    // Stacked: colored by something other than what the bars stand on.
    let field = |ch| p.layer.enc.data(ch).and_then(|d| d.field.as_deref());
    let colored = field(Ch::Color).is_some()
        && field(Ch::Color)
            != field(if orient_of(p.layer) == Orient::Vertical { Ch::X } else { Ch::Y });
    match p.layer.mark.kind {
        MarkKind::Bar
            if p.layer.enc.data(Ch::XOffset).is_some()
                || p.layer.enc.data(Ch::YOffset).is_some() =>
        {
            "grouped bar chart"
        }
        MarkKind::Bar if p.layer.enc.get(Ch::X).is_some_and(|d| d.bin.is_some()) => "histogram",
        MarkKind::Bar if colored => "stacked bar chart",
        MarkKind::Bar => "bar chart",
        MarkKind::Line => "line chart",
        MarkKind::Area => "area chart",
        MarkKind::Point | MarkKind::Circle | MarkKind::Square => "scatter plot",
        MarkKind::Rect => "heatmap",
        MarkKind::Tick => "strip plot",
        _ => "chart",
    }
    .into()
}

// ---- The title -------------------------------------------------------------------------

struct Header {
    title: Option<(String, f32, f32)>,
    subtitle: Option<(String, f32, f32)>,
}

impl Header {
    fn new(chart: &Chart, m: &mut dyn super::Measure) -> Header {
        let clip = |s: &str| -> String { s.chars().take(300).collect() };
        let title = chart.title.as_deref().map(clip).filter(|t| !t.trim().is_empty());
        let subtitle = chart.subtitle.as_deref().map(clip).filter(|t| !t.trim().is_empty());
        let mut texts = Vec::new();
        if let Some(t) = &title {
            texts.push(TextMeasure::new(t.clone(), TITLE_SIZE).weight(Weight::Semibold));
        }
        if let Some(t) = &subtitle {
            texts.push(TextMeasure::new(t.clone(), SUBTITLE_SIZE));
        }
        let sizes = if texts.is_empty() { Vec::new() } else { m.measure(&texts) };
        let mut sizes = sizes.into_iter();
        let title = title.map(|t| {
            let (w, h) = sizes.next().unwrap_or((0., 0.));
            (t, w, h)
        });
        let subtitle = subtitle.map(|t| {
            let (w, h) = sizes.next().unwrap_or((0., 0.));
            (t, w, h)
        });
        Header { title, subtitle }
    }

    fn width(&self) -> f32 {
        let w = |t: &Option<(String, f32, f32)>| t.as_ref().map_or(0., |t| t.1);
        w(&self.title).max(w(&self.subtitle))
    }

    fn height(&self) -> f32 {
        let h = |t: &Option<(String, f32, f32)>| t.as_ref().map_or(0., |t| t.2);
        let both = h(&self.title) + h(&self.subtitle);
        if both > 0. { both + 2. } else { 0. }
    }

    fn draw(&self, out: &mut Out, x: f32, y: f32) {
        let mut y = y;
        if let Some((t, _, h)) = &self.title {
            out.push(
                VectorText::new(x, y + h / 2., t.clone(), TITLE_SIZE)
                    .weight(Weight::Semibold)
                    .color(token(look::TEXT)),
            );
            y += h + 2.;
        }
        if let Some((t, _, h)) = &self.subtitle {
            out.push(VectorText::new(x, y + h / 2., t.clone(), SUBTITLE_SIZE).color(token(LABEL)));
        }
    }
}

// ---- Domains ---------------------------------------------------------------------------

/// The first def any layer gives `ch`, preferring ones that read data.
fn first_def<'a>(layers: &'a [Prepared], ch: Ch) -> Option<&'a Def> {
    layers
        .iter()
        .find_map(|p| p.layer.enc.data(ch))
        .or_else(|| layers.iter().find_map(|p| p.layer.enc.get(ch).filter(|d| d.datum.is_some())))
}

fn is_discrete(def: &Def) -> bool {
    def.ty.discrete() && def.bin.is_none()
}

/// The values `ch` takes across layers, in the order they first appear.
fn values_of(layers: &[Prepared], ch: Ch) -> Vec<Datum> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in layers {
        if p.layer.enc.get(ch).is_none() {
            continue;
        }
        for r in &p.enc.recs {
            let v = r.get(ch);
            if !v.is_null() && seen.insert(v.clone()) {
                out.push(v.clone());
                if out.len() >= MAX_CATEGORIES {
                    return out;
                }
            }
        }
    }
    out
}

/// Month and weekday names in calendar order (Vega-Lite would sort them
/// alphabetically, which no one means).
fn calendar_rank(d: &Datum) -> Option<usize> {
    const MONTHS: [&str; 12] =
        ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let Datum::Str(s) = d else { return None };
    let lower = s.trim().to_ascii_lowercase();
    let prefix = lower.get(..3)?;
    let month = MONTHS.iter().position(|m| *m == prefix).filter(|_| {
        "january february march april may june july august september october november december"
            .contains(&lower)
    });
    month.or_else(|| {
        DAYS.iter()
            .position(|d| *d == prefix)
            .filter(|_| "monday tuesday wednesday thursday friday saturday sunday".contains(&lower))
            .map(|i| 100 + i)
    })
}

/// A discrete channel's categories, in the order its `sort` says.
fn discrete_domain(layers: &[Prepared], ch: Ch, def: &Def) -> Vec<Datum> {
    if let Some(domain) = &def.scale.domain {
        let mut out: Vec<Datum> = Vec::new();
        for d in domain.iter().take(MAX_CATEGORIES) {
            let d = encode::convert(def, d);
            if !out.contains(&d) {
                out.push(d);
            }
        }
        return out;
    }
    let mut values = values_of(layers, ch);
    match &def.sort {
        Sort::Data => {}
        Sort::Default | Sort::Ascending => {
            if def.sort == Sort::Default && values.iter().all(|v| calendar_rank(v).is_some()) {
                values.sort_by_key(calendar_rank);
            } else {
                values.sort();
            }
        }
        Sort::Descending => {
            values.sort();
            values.reverse();
        }
        Sort::List(order) => {
            let order: Vec<Datum> = order.iter().map(|d| encode::convert(def, d)).collect();
            values.sort_by_key(|v| order.iter().position(|o| o == v).unwrap_or(usize::MAX));
        }
        Sort::ByChannel { ch: by, op, desc } => {
            let mut groups: BTreeMap<&Datum, Vec<Datum>> = BTreeMap::new();
            for p in layers {
                if p.layer.enc.get(ch).is_none() {
                    continue;
                }
                for r in &p.enc.recs {
                    groups.entry(r.get(ch)).or_default().push(r.get(*by).clone());
                }
            }
            let key = |v: &Datum| groups.get(v).map_or(f64::NAN, |vals| op.apply(vals));
            sort_by_key(&mut values, key, *desc);
        }
        Sort::ByField { field, op, desc } => {
            let mut groups: BTreeMap<Datum, Vec<Datum>> = BTreeMap::new();
            for p in layers {
                let Some(own) = p.layer.enc.get(ch).and_then(|d| d.field.as_ref()) else {
                    continue;
                };
                for row in &p.layer.rows {
                    let cat = encode::convert(def, super::data::get(row, own));
                    groups.entry(cat).or_default().push(super::data::get(row, field).clone());
                }
            }
            let key = |v: &Datum| groups.get(v).map_or(f64::NAN, |vals| op.apply(vals));
            sort_by_key(&mut values, key, *desc);
        }
    }
    values
}

fn sort_by_key(values: &mut [Datum], key: impl Fn(&Datum) -> f64, desc: bool) {
    let mut keyed: Vec<(f64, Datum)> = values.iter().map(|v| (key(v), v.clone())).collect();
    keyed.sort_by(|a, b| {
        let by_key = match (a.0.is_nan(), b.0.is_nan()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ if desc => b.0.total_cmp(&a.0),
            _ => a.0.total_cmp(&b.0),
        };
        by_key.then_with(|| a.1.cmp(&b.1))
    });
    for (slot, (_, v)) in values.iter_mut().zip(keyed) {
        *slot = v;
    }
}

/// How a layer's marks stand: upright (measured along y) or lying.
fn orient_of(layer: &Layer) -> Orient {
    if let Some(o) = layer.mark.orient {
        return o;
    }
    let cont = |ch| {
        layer.enc.get(ch).is_some_and(|d| (d.is_data() || d.datum.is_some()) && !is_discrete(d))
    };
    let (xc, yc) = (cont(Ch::X), cont(Ch::Y));
    match (xc, yc) {
        (true, false) => Orient::Horizontal,
        (true, true) => {
            let x = layer.enc.get(Ch::X);
            let y = layer.enc.get(Ch::Y);
            let ranged_x = layer.enc.get(Ch::X2).is_some() && layer.enc.get(Ch::Y2).is_none();
            let time_y = y.is_some_and(|d| d.ty == Ty::Temporal)
                && x.is_some_and(|d| d.ty == Ty::Quantitative);
            let binned_y = y.is_some_and(|d| d.bin.is_some()) && x.is_some_and(|d| d.bin.is_none());
            if ranged_x || time_y || binned_y { Orient::Horizontal } else { Orient::Vertical }
        }
        _ => Orient::Vertical,
    }
}

/// Stack a layer's marks along its measure, if it stacks.
fn stack_layer(p: &mut Prepared, colors: &[Datum]) {
    let mark = p.layer.mark.kind;
    let measure = p.measure();
    let Some(def) = p.layer.enc.data(measure) else { return };
    let mode = def.stack.unwrap_or_else(|| if mark.stacks() { Stack::Zero } else { Stack::Off });
    let other = if measure == Ch::X { Ch::X2 } else { Ch::Y2 };
    if mode == Stack::Off
        || def.ty != Ty::Quantitative
        || def.bin.is_some()
        || matches!(def.scale.kind, Some(Kind::Log))
        || p.layer.enc.get(other).is_some()
    {
        return;
    }
    let dim = p.dim();
    let offset = if dim == Ch::X { Ch::XOffset } else { Ch::YOffset };
    let mut groups: BTreeMap<(Datum, Datum), Vec<usize>> = BTreeMap::new();
    for (i, r) in p.enc.recs.iter().enumerate() {
        if r.num(measure).is_none() {
            continue;
        }
        let offset_key = if mark == MarkKind::Area { Datum::Null } else { r.get(offset).clone() };
        groups.entry((r.get(dim).clone(), offset_key)).or_default().push(i);
    }
    let recs = &p.enc.recs;
    let order = |i: usize| {
        let r = &recs[i];
        let color = colors.iter().position(|c| c == r.get(Ch::Color)).unwrap_or(usize::MAX);
        (color, r.get(Ch::Order).clone(), r.get(Ch::Detail).clone(), i)
    };
    let mut segs = vec![None; recs.len()];
    for members in groups.values_mut() {
        members.sort_by_key(|i| order(*i));
        let (mut pos, mut neg) = (0., 0.);
        let mut placed = Vec::with_capacity(members.len());
        for &i in members.iter() {
            let v = recs[i].num(measure).unwrap_or(0.);
            let (lo, hi) = if v >= 0. {
                pos += v;
                (pos - v, pos)
            } else {
                neg += v;
                (neg, neg - v)
            };
            placed.push((i, lo, hi, v >= 0.));
        }
        let total = pos - neg;
        let shift = match mode {
            Stack::Center => -(pos + neg) / 2.,
            _ => 0.,
        };
        let top = placed.iter().rev().find(|s| s.3).map(|s| s.0);
        let bottom = placed.iter().rev().find(|s| !s.3).map(|s| s.0);
        for (i, lo, hi, _) in placed {
            let (lo, hi) = if mode == Stack::Normalize && total > 0. {
                (lo / total, hi / total)
            } else {
                (lo + shift, hi + shift)
            };
            segs[i] = Some(Seg { lo, hi, outer: Some(i) == top || Some(i) == bottom });
        }
    }
    p.normalized = mode == Stack::Normalize;
    p.stack = Some(segs);
}

/// A continuous channel's domain across layers.
fn continuous_domain(
    layers: &[Prepared],
    ch: Ch,
    def: &Def,
    kind: Kind,
    count: usize,
) -> (f64, f64) {
    let end = if ch == Ch::X { Ch::X2 } else { Ch::Y2 };
    if let Some(domain) = &def.scale.domain {
        let num = |d: &Datum| if kind == Kind::Time { d.time() } else { d.num() };
        if let (Some(lo), Some(hi)) = (domain.first().and_then(num), domain.last().and_then(num))
            && lo.is_finite()
            && hi.is_finite()
        {
            let (lo, hi) = (lo.min(hi), lo.max(hi).max(lo.min(hi) + f64::EPSILON));
            return log_safe(kind, lo, hi);
        }
    }
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut add = |v: f64| {
        if v.is_finite() && (kind != Kind::Log || v > 0.) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    };
    for p in layers {
        let Some(own) = p.layer.enc.get(ch) else { continue };
        if is_discrete(own) {
            continue;
        }
        match &p.stack {
            Some(segs) if p.measure() == ch => {
                for s in segs.iter().flatten() {
                    add(s.lo);
                    add(s.hi);
                }
            }
            _ => {
                for r in &p.enc.recs {
                    r.num(ch).map(&mut add);
                    r.num(end).map(&mut add);
                }
            }
        }
    }
    if !lo.is_finite() {
        return if kind == Kind::Log { (1., 10.) } else { (0., 1.) };
    }
    let zero = def.scale.zero.unwrap_or_else(|| {
        def.ty == Ty::Quantitative
            && def.bin.is_none()
            && matches!(kind, Kind::Linear | Kind::Pow(_))
    });
    if zero {
        lo = lo.min(0.);
        hi = hi.max(0.);
    }
    if lo == hi {
        let pad = if kind == Kind::Time {
            86_400_000.
        } else if lo == 0. {
            1.
        } else {
            lo.abs() * 0.1
        };
        lo -= pad;
        hi += pad;
        if zero && lo < 0. && hi > 0. && hi + lo > 0. {
            lo = 0.;
        }
    }
    (lo, hi) = log_safe(kind, lo, hi);
    let nice = def.scale.nice.unwrap_or(kind != Kind::Time);
    match kind {
        Kind::Log if nice => scale::nice_log(lo, hi),
        Kind::Linear | Kind::Pow(_) if nice => scale::nice_domain(lo, hi, count),
        _ => (lo, hi),
    }
}

/// A log scale's domain without zero or below, which it can't place:
/// asked for (`zero`) or given, it starts three decades below the top.
fn log_safe(kind: Kind, lo: f64, hi: f64) -> (f64, f64) {
    if kind != Kind::Log || lo > 0. {
        return (lo, hi);
    }
    let lo = if hi > 0. { hi / 1000. } else { 1. };
    (lo, hi.max(lo * 10.))
}

/// Categorical colors for a domain: the spec's `range` when it gives one,
/// else the theme's series in order (a 9th and later fold to "other").
fn categorical(def: &Def, domain: Vec<Datum>) -> ColorScale {
    let given: Vec<Color> = def
        .scale
        .range
        .as_ref()
        .map(|r| r.iter().filter_map(|v| v.as_str()).filter_map(super::spec::color_of).collect())
        .unwrap_or_default();
    let colors = if given.is_empty() {
        domain
            .iter()
            .enumerate()
            .map(|(i, _)| SERIES.get(i).map_or_else(|| token(OTHER), |s| token(s)))
            .collect()
    } else {
        (0..domain.len()).map(|i| given[i % given.len()].clone()).collect()
    };
    ColorScale::Categorical { domain, colors }
}

fn color_scale<'a>(layers: &'a [Prepared]) -> (ColorScale, Option<&'a Def>) {
    let Some(def) = first_def(layers, Ch::Color).filter(|d| d.is_data()) else {
        return (ColorScale::None, None);
    };
    if is_discrete(def) {
        let domain = discrete_domain(layers, Ch::Color, def);
        return (categorical(def, domain), Some(def));
    }
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in layers {
        for r in &p.enc.recs {
            if let Some(n) = r.num(Ch::Color) {
                lo = lo.min(n);
                hi = hi.max(n);
            }
        }
    }
    if let Some([a, b]) = def.scale.domain.as_deref() {
        lo = a.num().or_else(|| a.time()).unwrap_or(lo);
        hi = b.num().or_else(|| b.time()).unwrap_or(hi);
    }
    if !lo.is_finite() {
        (lo, hi) = (0., 1.);
    }
    let ends = def.scale.range.as_ref().and_then(|r| {
        let rgba = |v: Option<&hal_sdk::json::Value>| match v
            .and_then(|v| v.as_str())
            .and_then(super::spec::color_of)
        {
            Some(Color::Rgba(c)) => Some(c),
            _ => None,
        };
        Some((rgba(r.first())?, rgba(r.last())?))
    });
    (ColorScale::Sequential { lo, hi, ends }, Some(def))
}

// ---- Labels ----------------------------------------------------------------------------

/// `text` cut to about `max` px wide (it measures `width`), with an
/// ellipsis.
pub fn clip(text: &str, width: f32, max: f32) -> String {
    if width <= max || text.is_empty() {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let per = width / chars.len() as f32;
    let keep = ((max / per.max(0.1)).floor() as usize).saturating_sub(1).max(1);
    let mut out: String = chars.iter().take(keep).collect();
    out = out.trim_end().to_owned();
    out.push('…');
    out
}

/// `text` wrapped to lines about `max` px wide (it measures `width` on
/// one line), at most `lines` of them, the last clipped.
fn wrap(text: &str, width: f32, max: f32, lines: usize) -> String {
    if width <= max {
        return text.to_owned();
    }
    let count = text.chars().count().max(1);
    let per = width / count as f32;
    let budget = ((max / per.max(0.1)).floor() as usize).max(1);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let fits = line.chars().count() + 1 + word.chars().count() <= budget;
        if line.is_empty() || fits {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        } else {
            out.push(std::mem::take(&mut line));
            line.push_str(word);
        }
    }
    out.push(line);
    let over = out.len() > lines;
    out.truncate(lines);
    let n = out.len();
    for (i, l) in out.iter_mut().enumerate() {
        let len = l.chars().count();
        if len > budget || (over && i + 1 == n) {
            let keep = if len < budget { len } else { budget.saturating_sub(1).max(1) };
            let mut cut: String = l.chars().take(keep).collect();
            cut.truncate(cut.trim_end().len());
            cut.push('…');
            *l = cut;
        }
    }
    out.join("\n")
}

/// An axis's labels: (value's place, text).
struct Labels {
    items: Vec<(f32, String)>,
    /// Widest label, px.
    width: f32,
    /// Lines in the tallest label.
    lines: usize,
}

impl Labels {
    fn none() -> Labels {
        Labels { items: Vec::new(), width: 0., lines: 0 }
    }
}

/// Ticks for a continuous axis: values and their text.
fn ticks(scale: &Continuous, def: &Def, count: usize, normalized: bool) -> Vec<(f64, String)> {
    let format = def.axis.format.as_deref().or(def.format.as_deref());
    if let Some(values) = &def.axis.values {
        return values
            .iter()
            .filter_map(|v| {
                let n = if scale.kind == Kind::Time { v.time() } else { v.num() }?;
                Some((n, encode::text_of(def, &Datum::Num(n))))
            })
            .collect();
    }
    if scale.kind == Kind::Time {
        let (lo, hi) = (scale.domain.0.min(scale.domain.1), scale.domain.0.max(scale.domain.1));
        let (values, step) = scale::time_ticks(lo, hi, count);
        let labels = match (format, def.unit) {
            (Some(f), _) => values.iter().map(|t| format::time(f, *t)).collect(),
            (None, Some(unit)) if !unit.has(super::data::TimeUnit::YEAR) => {
                values.iter().map(|t| format::time(&unit.format(), *t)).collect()
            }
            _ => scale::time_tick_labels(&values, step),
        };
        return values.into_iter().zip(labels).collect();
    }
    let (values, step) = scale.ticks(count);
    let reach = scale.domain.0.abs().max(scale.domain.1.abs());
    values
        .into_iter()
        .map(|v| {
            let text = match format {
                Some(f) => {
                    format::number(f, v).unwrap_or_else(|| format::tick_number(v, step, reach))
                }
                None if normalized => format::number(".0%", v).unwrap_or_default(),
                None if scale.kind == Kind::Log && v >= 1000. && reach >= 10_000. => {
                    format::compact(v, None)
                }
                None if scale.kind == Kind::Log => format::plain_number(v),
                None => format::tick_number(v, step, reach),
            };
            (v, text)
        })
        .collect()
}

/// Measure `texts` at the tick size in one call.
fn measure_all(m: &mut dyn super::Measure, texts: &[String], size: f32) -> Vec<f32> {
    if texts.is_empty() {
        return Vec::new();
    }
    let list: Vec<TextMeasure> = texts.iter().map(|t| TextMeasure::new(t.clone(), size)).collect();
    let mut widths: Vec<f32> = m.measure(&list).into_iter().map(|(w, _)| w).collect();
    widths.resize(texts.len(), 0.);
    widths
}

// ---- Cartesian charts ------------------------------------------------------------------

/// Default plot sizes: about a message's width.
const PLOT_W: f32 = 560.;
const PLOT_H: f32 = 260.;
/// The widest the plot grows to fit its categories.
const MAX_PLOT: f32 = 2400.;

fn draw_xy(
    layers: &mut [Prepared],
    header: Header,
    chart: &Chart,
    m: &mut dyn super::Measure,
) -> Result<VectorScene, String> {
    for p in layers.iter_mut() {
        p.orient = orient_of(p.layer);
        if p.layer.mark.kind == MarkKind::Area
            && p.orient == Orient::Horizontal
            && p.layer.enc.get(Ch::Y).is_some()
        {
            return Err("sideways areas (`area` along x)".into());
        }
    }
    let (color, color_def) = color_scale(layers);
    let color_def = color_def.cloned();
    let color_domain: Vec<Datum> = match &color {
        ColorScale::Categorical { domain, .. } => domain.clone(),
        _ => Vec::new(),
    };
    for p in layers.iter_mut() {
        stack_layer(p, &color_domain);
    }
    let layers: &[Prepared] = layers;
    let x_def = first_def(layers, Ch::X).cloned();
    let y_def = first_def(layers, Ch::Y).cloned();
    let offsets =
        |ch| first_def(layers, ch).map(|d| discrete_domain(layers, ch, d)).unwrap_or_default();
    let (x_offset, y_offset) = (offsets(Ch::XOffset), offsets(Ch::YOffset));
    let x_domain =
        x_def.as_ref().filter(|d| is_discrete(d)).map(|d| discrete_domain(layers, Ch::X, d));
    let y_domain =
        y_def.as_ref().filter(|d| is_discrete(d)).map(|d| discrete_domain(layers, Ch::Y, d));
    let normalized = layers.iter().any(|p| p.normalized);
    let has_bars = layers.iter().any(|p| matches!(p.layer.mark.kind, MarkKind::Bar));
    let heat = layers.iter().all(|p| matches!(p.layer.mark.kind, MarkKind::Rect | MarkKind::Text));

    // Plot size: the spec's, or room for each category.
    let bar_step = |offsets: usize| {
        if heat {
            30.
        } else if offsets > 1 {
            offsets as f32 * (marks::BAR_MAX + 2.) + 14.
        } else if has_bars {
            40.
        } else {
            28.
        }
    };
    let plot_w = match (chart.width, &x_domain) {
        (Size::Px(w), _) => w,
        (Size::Step(s), Some(d)) => (s * d.len().max(1) as f32).min(MAX_PLOT),
        (_, Some(d)) => (d.len() as f32 * bar_step(x_offset.len())).clamp(PLOT_W, MAX_PLOT),
        _ => PLOT_W,
    };
    let plot_h = match (chart.height, &y_domain) {
        (Size::Px(h), _) => h,
        (Size::Step(s), Some(d)) => (s * d.len().max(1) as f32).min(MAX_PLOT),
        (_, Some(d)) => (d.len() as f32 * bar_step(y_offset.len()).min(34.)).clamp(60., MAX_PLOT),
        _ if y_def.is_none() => 60.,
        _ => PLOT_H,
    };

    // Scales, with the plot at the origin for now.
    let kind_of = |def: &Def| match def.scale.kind {
        Some(k) => k,
        None if def.ty == Ty::Temporal || def.unit.is_some() => Kind::Time,
        None => Kind::Linear,
    };
    let padding = if heat { (0.06, 0.03) } else { (0.2, 0.1) };
    let x_count = ((plot_w / 90.).round() as usize).clamp(2, 12);
    let y_count = ((plot_h / 50.).round() as usize).clamp(2, 10);
    // Bars on a continuous axis without spans: room for half a bar at the ends.
    let inset = |ch: Ch, len: f32| {
        let bare = layers.iter().any(|p| {
            p.layer.mark.kind == MarkKind::Bar
                && p.dim() == ch
                && p.layer.enc.get(if ch == Ch::X { Ch::X2 } else { Ch::Y2 }).is_none()
                && p.layer.enc.get(ch).is_some_and(|d| d.bin.is_none() && d.unit.is_none())
        });
        if !bare {
            return 0.;
        }
        let n = values_of(layers, ch).len().max(1) as f32;
        marks::BAR_MAX.min(len / n * 0.7) / 2. + 4.
    };
    let make =
        |def: &Option<Def>, domain: &Option<Vec<Datum>>, ch: Ch, len: f32, count: usize| -> Pos {
            let Some(def) = def else { return Pos::None };
            let flip = def.scale.reverse;
            if let Some(domain) = domain {
                let mut b = Band::new(domain.clone(), (0., len), padding.0, padding.1);
                if flip {
                    b.domain.reverse();
                }
                return Pos::Band(b);
            }
            let kind = kind_of(def);
            let domain = continuous_domain(layers, ch, def, kind, count);
            let pad = inset(ch, len);
            let range = if ch == Ch::X { (pad, len - pad) } else { (len - pad, pad) };
            let range = if flip { (range.1, range.0) } else { range };
            Pos::Cont(Continuous { kind, domain, range })
        };
    let mut x = make(&x_def, &x_domain, Ch::X, plot_w, x_count);
    let mut y = make(&y_def, &y_domain, Ch::Y, plot_h, y_count);

    // Axes: y labels on the left, x labels below.
    let show = |def: &Option<Def>| {
        def.as_ref().is_some_and(|d| !d.axis.off && d.is_data() || d.datum.is_some() && !d.axis.off)
    };
    let x_axis = show(&x_def) && x_def.as_ref().is_some_and(|d| d.is_data());
    let y_axis = show(&y_def) && y_def.as_ref().is_some_and(|d| d.is_data());
    let y_labels = if y_axis && y_def.as_ref().is_some_and(|d| d.axis.labels) {
        axis_labels(&y, y_def.as_ref(), y_count, plot_h, false, normalized, m)
    } else {
        Labels::none()
    };
    let x_labels = if x_axis && x_def.as_ref().is_some_and(|d| d.axis.labels) {
        axis_labels(&x, x_def.as_ref(), x_count, plot_w, true, normalized, m)
    } else {
        Labels::none()
    };
    let title_of = |def: &Option<Def>, axis: bool| -> Option<String> {
        let def = def.as_ref().filter(|_| axis)?;
        let t = def.axis_title()?;
        let t: String = t.chars().take(200).collect();
        (!t.trim().is_empty()).then_some(t)
    };
    let x_title = title_of(&x_def, x_axis);
    let y_title = title_of(&y_def, y_axis);
    let titles = [x_title.clone().unwrap_or_default(), y_title.clone().unwrap_or_default()];
    let title_w = measure_all(m, &titles, TICK_SIZE);
    let line_h = TICK_SIZE * 1.25;

    let left = PAD + if y_labels.items.is_empty() { 0. } else { y_labels.width + 8. };
    let last_x = x_labels.items.last().map_or(0., |(pos, text)| {
        let w =
            measure_all(m, std::slice::from_ref(text), TICK_SIZE).first().copied().unwrap_or(0.);
        (pos + w / 2. - plot_w).max(0.)
    });
    let first_x = x_labels.items.first().map_or(0., |(pos, text)| {
        let w =
            measure_all(m, std::slice::from_ref(text), TICK_SIZE).first().copied().unwrap_or(0.);
        (w / 2. - pos - (left - PAD)).max(0.)
    });
    let left = left + first_x;
    let mut total_w = left + plot_w + PAD.max(last_x + 4.);
    total_w = total_w.max(header.width() + 2. * PAD).max(title_w[1] + left.min(PAD) + PAD);

    // The legend, wrapped to the chart's width.
    let legend = color_def
        .as_ref()
        .filter(|d| !d.legend.off)
        .map(|def| Legend::new(def, &color, swatch_of(layers), total_w - 2. * PAD, m))
        .filter(|l| !l.items.is_empty() || l.ramp != Ramp::None);

    let mut top = PAD;
    let header_h = header.height();
    let header_y = top;
    if header_h > 0. {
        top += header_h + 10.;
    }
    let legend_y = top;
    if let Some(l) = &legend {
        top += l.height + 10.;
    }
    let y_title_y = top;
    if y_title.is_some() {
        top += line_h + 6.;
    }
    top += if y_labels.items.is_empty() { 2. } else { line_h / 2. };
    let plot = Rect { x: left, y: top, w: plot_w, h: plot_h };
    let below = if x_labels.items.is_empty() { 0. } else { 6. + x_labels.lines as f32 * line_h }
        + if x_title.is_some() { 8. + line_h } else { 0. };
    let total_h = plot.bottom() + below + PAD;

    // Move the scales onto the plot.
    shift(&mut x, plot.x);
    shift(&mut y, plot.y);
    let shift_labels = |l: &mut Labels, by: f32| {
        for item in &mut l.items {
            item.0 += by;
        }
    };
    let (mut x_labels, mut y_labels) = (x_labels, y_labels);
    shift_labels(&mut x_labels, plot.x);
    shift_labels(&mut y_labels, plot.y);

    let size = first_def(layers, Ch::Size).filter(|d| d.is_data() && !is_discrete(d)).map(|_| {
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for p in layers {
            for r in &p.enc.recs {
                if let Some(n) = r.num(Ch::Size) {
                    lo = lo.min(n);
                    hi = hi.max(n);
                }
            }
        }
        if lo.is_finite() { (lo.min(0.), hi) } else { (0., 1.) }
    });
    let frame = Frame { plot, x, y, x_offset, y_offset, color, size };

    let mut out = Out::default();
    // Gridlines and baselines, behind the marks.
    let x_grid = x_def.as_ref().is_some_and(|d| {
        d.axis.grid.unwrap_or_else(|| d.ty == Ty::Quantitative && d.bin.is_none()) && x_axis
    });
    let y_grid =
        y_def.as_ref().is_some_and(|d| d.axis.grid.unwrap_or_else(|| !is_discrete(d)) && y_axis);
    if let Pos::Cont(_) = frame.y
        && y_grid
    {
        for (pos, _) in &y_labels.items {
            if (pos - plot.bottom()).abs() > 0.5 {
                out.push(
                    VectorPath::new((plot.x, *pos))
                        .line_to((plot.right(), *pos))
                        .stroke(token(GRID), 1.),
                );
            }
        }
    }
    if let Pos::Cont(_) = frame.x
        && x_grid
    {
        for (pos, _) in &x_labels.items {
            out.push(
                VectorPath::new((*pos, plot.y))
                    .line_to((*pos, plot.bottom()))
                    .stroke(token(GRID), 1.),
            );
        }
    }
    baselines(&frame, &mut out, x_axis, y_axis);

    for p in layers {
        marks::draw(p, &frame, &mut out);
    }

    // Axis labels and titles.
    let label = |x: f32, y: f32, text: &str| {
        VectorText::new(x, y, text.to_owned(), TICK_SIZE).color(token(LABEL))
    };
    for (pos, text) in &y_labels.items {
        out.push(label(plot.x - 8., *pos, text).end());
    }
    let x_label_y = plot.bottom() + 6. + x_labels.lines as f32 * line_h / 2.;
    for (pos, text) in &x_labels.items {
        out.push(label(*pos, x_label_y, text).center());
    }
    if let Some(t) = &y_title {
        let x = if y_labels.items.is_empty() { plot.x } else { PAD };
        out.push(label(x, y_title_y + line_h / 2., t).weight(Weight::Medium));
    }
    if let Some(t) = &x_title {
        let y = plot.bottom() + below - line_h / 2.;
        out.push(label(plot.x + plot.w / 2., y, t).weight(Weight::Medium).center());
    }
    if let Some(l) = &legend {
        l.draw(&mut out, PAD, legend_y);
    }
    header.draw(&mut out, PAD, header_y);
    Ok(VectorScene::new(total_w.ceil(), total_h.ceil()).contain().shapes(out.shapes))
}

fn shift(pos: &mut Pos, by: f32) {
    match pos {
        Pos::None => {}
        Pos::Band(b) => b.start += by,
        Pos::Cont(c) => {
            c.range.0 += by;
            c.range.1 += by;
        }
    }
}

/// The axis lines marks grow from: the bottom of the plot (or zero, when
/// it's inside), and zero on a lying bar chart.
fn baselines(frame: &Frame, out: &mut Out, x_axis: bool, y_axis: bool) {
    let plot = frame.plot;
    let line = |out: &mut Out, a: (f32, f32), b: (f32, f32)| {
        out.push(VectorPath::new(a).line_to(b).stroke(token(BASELINE), 1.));
    };
    match (&frame.x, &frame.y) {
        (_, Pos::Cont(y)) if x_axis || y_axis => {
            let zero = y.map(0.);
            let inside = zero.is_finite() && zero > plot.y + 0.5 && zero < plot.bottom() - 0.5;
            line(out, (plot.x, plot.bottom()), (plot.right(), plot.bottom()));
            if inside {
                line(out, (plot.x, zero), (plot.right(), zero));
            }
        }
        (Pos::Cont(x), Pos::Band(_) | Pos::None) if x_axis => {
            let zero = x.map(0.);
            let at = if zero.is_finite() && zero >= plot.x - 0.5 && zero <= plot.right() + 0.5 {
                zero
            } else {
                plot.x
            };
            line(out, (at, plot.y), (at, plot.bottom()));
        }
        (Pos::Band(_), Pos::None) if x_axis => {
            line(out, (plot.x, plot.bottom()), (plot.right(), plot.bottom()))
        }
        _ => {}
    }
}

/// An axis's tick labels, positioned in plot coordinates (0 at the
/// plot's start), fitted so they don't run into each other.
fn axis_labels(
    pos: &Pos,
    def: Option<&Def>,
    count: usize,
    len: f32,
    across: bool,
    normalized: bool,
    m: &mut dyn super::Measure,
) -> Labels {
    let Some(def) = def else { return Labels::none() };
    match pos {
        Pos::None => Labels::none(),
        Pos::Band(band) => {
            let texts: Vec<String> = band
                .domain
                .iter()
                .map(|d| {
                    encode::text_of(def, d).chars().take(120).collect::<String>().replace('\n', " ")
                })
                .collect();
            let widths = measure_all(m, &texts, TICK_SIZE);
            let mut items = Vec::with_capacity(texts.len());
            let mut widest: f32 = 0.;
            let mut lines = 1;
            if across {
                let room = (band.step - 6.).max(8.);
                // Too narrow for even a short label: every k-th one.
                let shortest = widths.iter().copied().fold(f32::INFINITY, f32::min).min(36.);
                let every = if room < shortest {
                    (shortest / band.step).ceil().max(1.) as usize
                } else {
                    1
                };
                let room = if every > 1 { band.step * every as f32 - 6. } else { room };
                for (i, ((d, text), w)) in band.domain.iter().zip(&texts).zip(&widths).enumerate() {
                    if i % every != 0 {
                        continue;
                    }
                    let fitted = wrap(text, *w, room, 2);
                    lines = lines.max(fitted.lines().count());
                    widest = widest.max(w.min(room));
                    if let Some(at) = band.center(d) {
                        items.push((at, fitted));
                    }
                }
            } else {
                const MAX_Y_LABEL: f32 = 180.;
                for ((d, text), w) in band.domain.iter().zip(&texts).zip(&widths) {
                    widest = widest.max(w.min(MAX_Y_LABEL));
                    if let Some(at) = band.center(d) {
                        items.push((at, clip(text, *w, MAX_Y_LABEL)));
                    }
                }
            }
            Labels { items, width: widest, lines }
        }
        Pos::Cont(scale) => {
            let count = def.axis.tick_count.unwrap_or(count);
            let mut count = count;
            // Fewer ticks until the labels fit side by side.
            for _ in 0..6 {
                let list = ticks(scale, def, count, normalized);
                let texts: Vec<String> = list.iter().map(|(_, t)| t.clone()).collect();
                let widths = measure_all(m, &texts, TICK_SIZE);
                let widest = widths.iter().copied().fold(0., f32::max);
                let room = len / list.len().max(1) as f32;
                let fits =
                    if across { widest + 12. <= room } else { TICK_SIZE * 1.25 + 4. <= room };
                if fits || count <= 2 || def.axis.values.is_some() {
                    let items = list
                        .iter()
                        .zip(texts)
                        .map(|((v, _), t)| (scale.map(*v), t))
                        .filter(|(p, _)| p.is_finite())
                        .collect();
                    return Labels { items, width: widest, lines: 1 };
                }
                count = (count * 2 / 3).max(2);
            }
            Labels::none()
        }
    }
}

// ---- Legends ---------------------------------------------------------------------------

/// How a legend shows a color: the mark's shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Swatch {
    Square,
    Line,
    Dot,
}

fn swatch_of(layers: &[Prepared]) -> Swatch {
    let colored =
        layers.iter().find(|p| p.layer.enc.data(Ch::Color).is_some()).or_else(|| layers.first());
    match colored.map(|p| p.layer.mark.kind) {
        Some(MarkKind::Line | MarkKind::Rule) => Swatch::Line,
        Some(MarkKind::Point | MarkKind::Circle) => Swatch::Dot,
        _ => Swatch::Square,
    }
}

struct Legend {
    title: Option<(String, f32)>,
    /// (color, label, label's width), and where each sits (x, row).
    items: Vec<(Color, String, f32, f32, usize)>,
    swatch: Swatch,
    /// A quantitative color's ramp instead of items, and the labels at its
    /// ends with the first one's width.
    ramp: Ramp,
    ends: (String, f32, String),
    height: f32,
}

/// Whether a legend is a ramp (a quantitative color) and its ends: the
/// spec's two colors, or the theme's (`None`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ramp {
    None,
    Colors(Option<(u32, u32)>),
}

const SWATCH: f32 = 10.;
const ROW: f32 = 18.;

impl Legend {
    fn new(
        def: &Def,
        color: &ColorScale,
        swatch: Swatch,
        width: f32,
        m: &mut dyn super::Measure,
    ) -> Legend {
        let title = match &def.legend.title {
            super::spec::Title::Off => None,
            super::spec::Title::Text(t) => Some(t.clone()),
            super::spec::Title::Default => def.title(),
        }
        .map(|t| t.chars().take(80).collect::<String>())
        .filter(|t| !t.trim().is_empty());
        let mut texts: Vec<String> = Vec::new();
        texts.extend(title.iter().cloned());
        let (entries, ramp, ends) =
            match color {
                ColorScale::Categorical { domain, colors } => {
                    let mut entries: Vec<(Color, String)> = domain
                        .iter()
                        .zip(colors)
                        .take(SERIES.len())
                        .map(|(d, c)| (c.clone(), clip_chars(&encode::text_of(def, d), 60)))
                        .collect();
                    if domain.len() > SERIES.len() && def.scale.range.is_none() {
                        entries
                            .push((token(OTHER), format!("{} more", domain.len() - SERIES.len())));
                    } else if domain.len() > SERIES.len() {
                        entries.extend(
                            domain.iter().zip(colors).skip(SERIES.len()).take(24).map(|(d, c)| {
                                (c.clone(), clip_chars(&encode::text_of(def, d), 60))
                            }),
                        );
                    }
                    // One series needs no legend: the title says what it is.
                    if entries.len() < 2 {
                        entries.clear();
                    }
                    (entries, Ramp::None, (String::new(), String::new()))
                }
                ColorScale::Sequential { lo, hi, ends } => {
                    let labels = (
                        encode::text_of(def, &Datum::Num(*lo)),
                        encode::text_of(def, &Datum::Num(*hi)),
                    );
                    (Vec::new(), Ramp::Colors(*ends), labels)
                }
                ColorScale::None => (Vec::new(), Ramp::None, (String::new(), String::new())),
            };
        texts.extend(entries.iter().map(|(_, t)| t.clone()));
        texts.push(ends.0.clone());
        let widths = measure_all(m, &texts, TICK_SIZE);
        let mut widths = widths.into_iter();
        let title = title.map(|t| {
            let w = widths.next().unwrap_or(0.);
            (t, w)
        });
        let mut x = title.as_ref().map_or(0., |(_, w)| w + 12.);
        let mut row = 0;
        let mut items = Vec::with_capacity(entries.len());
        for (c, text) in entries {
            let w = widths.next().unwrap_or(0.);
            let item = SWATCH + 6. + w;
            if x > 0. && x + item > width {
                row += 1;
                x = 0.;
            }
            items.push((c, text, w, x, row));
            x += item + 16.;
        }
        let lo_w = widths.next().unwrap_or(0.);
        Legend {
            title,
            items,
            swatch,
            ramp,
            ends: (ends.0, lo_w, ends.1),
            height: (row + 1) as f32 * ROW,
        }
    }

    fn draw(&self, out: &mut Out, x0: f32, y0: f32) {
        let text = |x: f32, y: f32, t: &str| {
            VectorText::new(x, y, t.to_owned(), TICK_SIZE).color(token(LABEL))
        };
        let mid = y0 + ROW / 2.;
        let mut x = x0;
        if let Some((t, w)) = &self.title {
            out.push(text(x, mid, t).weight(Weight::Medium));
            x += w + 12.;
        }
        if let Ramp::Colors(colors) = self.ramp {
            const STEPS: usize = 24;
            const GRADIENT_W: f32 = 120.;
            out.push(text(x, mid, &self.ends.0));
            let gx = x + self.ends.1 + 8.;
            let step = GRADIENT_W / STEPS as f32;
            for i in 0..STEPS {
                let t = i as f32 / (STEPS - 1) as f32;
                let rect = VectorRect::new(gx + i as f32 * step, mid - 4., step + 0.5, 8.);
                out.push(rect.fill(sequential(t, colors)));
            }
            out.push(text(gx + GRADIENT_W + 8., mid, &self.ends.2));
            return;
        }
        // Items' places already leave room for the title.
        for (c, label, _, ix, row) in &self.items {
            let x = x0 + ix;
            let y = y0 + *row as f32 * ROW + ROW / 2.;
            match self.swatch {
                Swatch::Line => out.push(
                    VectorPath::new((x, y)).line_to((x + SWATCH + 2., y)).stroke(c.clone(), 2.),
                ),
                Swatch::Dot => out.push(
                    hal_sdk::VectorCircle::new(x + SWATCH / 2., y, SWATCH / 2.).fill(c.clone()),
                ),
                Swatch::Square => {
                    out.push(
                        VectorRect::new(x, y - SWATCH / 2., SWATCH, SWATCH)
                            .radius(2.)
                            .fill(c.clone()),
                    );
                }
            }
            out.push(text(x + SWATCH + 6., y, label));
        }
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

// ---- Pies and donuts -------------------------------------------------------------------

fn draw_polar(
    layers: &mut [Prepared],
    header: Header,
    chart: &Chart,
    m: &mut dyn super::Measure,
) -> Result<VectorScene, String> {
    if layers.iter().any(|p| {
        p.layer.enc.get(Ch::X).is_some_and(Def::is_data)
            || p.layer.enc.get(Ch::Y).is_some_and(Def::is_data)
    }) {
        return Err("a pie layered over x/y marks".into());
    }
    let (color, color_def) = color_scale(layers);
    let color_def = color_def.cloned();
    let color_domain: Vec<Datum> = match &color {
        ColorScale::Categorical { domain, .. } => domain.clone(),
        _ => Vec::new(),
    };
    // Every slice in one stack, around the circle.
    for p in layers.iter_mut() {
        let recs = &p.enc.recs;
        let mut order: Vec<usize> =
            (0..recs.len()).filter(|i| recs[*i].num(Ch::Theta).is_some_and(|v| v > 0.)).collect();
        let key = |i: &usize| {
            let r = &recs[*i];
            let c = color_domain.iter().position(|c| c == r.get(Ch::Color)).unwrap_or(usize::MAX);
            (r.get(Ch::Order).clone(), c, *i)
        };
        let sorted = p.layer.enc.get(Ch::Theta).is_some_and(|d| d.sort != Sort::Default)
            || p.layer.enc.get(Ch::Order).is_some()
            || !color_domain.is_empty();
        if sorted {
            order.sort_by_key(key);
        }
        if let Some(Sort::Descending) = p.layer.enc.get(Ch::Theta).map(|d| &d.sort) {
            order.sort_by(|a, b| {
                recs[*b]
                    .num(Ch::Theta)
                    .unwrap_or(0.)
                    .total_cmp(&recs[*a].num(Ch::Theta).unwrap_or(0.))
            });
        }
        let total: f64 = order.iter().filter_map(|i| recs[*i].num(Ch::Theta)).sum();
        if !total.is_finite() {
            // Past f64's range: no slice has a size to draw.
            order.clear();
        }
        let mut segs = vec![None; recs.len()];
        let mut at = 0.;
        for i in order {
            let v = recs[i].num(Ch::Theta).unwrap_or(0.);
            let (lo, hi) = if total > 0. { (at / total, (at + v) / total) } else { (0., 0.) };
            at += v;
            segs[i] = Some(Seg { lo, hi, outer: true });
        }
        p.stack = Some(segs);
    }
    let side = match (chart.width, chart.height) {
        (Size::Px(w), Size::Px(h)) => w.min(h),
        (Size::Px(s), _) | (_, Size::Px(s)) => s,
        _ => 240.,
    };
    let legend = color_def
        .as_ref()
        .filter(|d| !d.legend.off)
        .map(|def| {
            Legend::new(def, &color, Swatch::Square, (side + 2. * PAD).max(360.) - 2. * PAD, m)
        })
        .filter(|l| !l.items.is_empty() || l.ramp != Ramp::None);
    let mut top = PAD;
    let header_y = top;
    if header.height() > 0. {
        top += header.height() + 10.;
    }
    let legend_y = top;
    if let Some(l) = &legend {
        top += l.height + 12.;
    }
    let legend_w = legend.as_ref().map_or(0., |l| {
        l.items.iter().map(|(_, _, w, x, _)| x + SWATCH + 6. + w).fold(0., f32::max)
    });
    let total_w = (side + 2. * PAD).max(legend_w + 2. * PAD).max(header.width() + 2. * PAD);
    let plot = Rect { x: (total_w - side) / 2., y: top, w: side, h: side };
    let frame = Frame {
        plot,
        x: Pos::None,
        y: Pos::None,
        x_offset: Vec::new(),
        y_offset: Vec::new(),
        color,
        size: None,
    };
    let mut out = Out::default();
    for p in layers.iter() {
        marks::draw(p, &frame, &mut out);
    }
    if let Some(l) = &legend {
        l.draw(&mut out, PAD, legend_y);
    }
    header.draw(&mut out, PAD, header_y);
    Ok(VectorScene::new(total_w.ceil(), (plot.bottom() + PAD).ceil()).contain().shapes(out.shapes))
}

/// The record's seg in its layer's stack.
pub fn seg_of(p: &Prepared, i: usize) -> Option<Seg> {
    p.stack.as_ref().and_then(|s| s.get(i).copied().flatten())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vegalite::data::Op;
    use crate::vegalite::spec;

    fn prepared(chart: &Chart) -> Vec<Prepared<'_>> {
        chart
            .layers
            .iter()
            .map(|layer| Prepared {
                layer,
                enc: encode::encode(layer),
                orient: orient_of(layer),
                stack: None,
                normalized: false,
            })
            .collect()
    }

    #[test]
    fn stacks_by_color_order_and_splits_negatives() {
        let chart = spec::parse(
            r#"{"data":{"values":[{"x":"a","c":"q","v":2},{"x":"a","c":"p","v":3},{"x":"a","c":"r","v":-1},{"x":"b","c":"p","v":4}]},
               "mark":"bar","encoding":{"x":{"field":"x","type":"nominal"},"y":{"field":"v","type":"quantitative"},"color":{"field":"c","type":"nominal"}}}"#,
        )
        .unwrap();
        let mut layers = prepared(&chart);
        let colors: Vec<Datum> = ["p", "q", "r"].map(|s| Datum::Str(s.into())).into();
        stack_layer(&mut layers[0], &colors);
        let segs: Vec<Seg> = (0..4).map(|i| seg_of(&layers[0], i).unwrap()).collect();
        assert_eq!(segs[1], Seg { lo: 0., hi: 3., outer: false });
        assert_eq!(segs[0], Seg { lo: 3., hi: 5., outer: true });
        assert_eq!(segs[2], Seg { lo: -1., hi: 0., outer: true });
        assert_eq!(segs[3], Seg { lo: 0., hi: 4., outer: true });
        let domain = continuous_domain(
            &layers,
            Ch::Y,
            layers[0].layer.enc.get(Ch::Y).unwrap(),
            Kind::Linear,
            5,
        );
        assert_eq!(domain, (-1., 5.));
    }

    #[test]
    fn normalized_and_unstacked() {
        let chart = spec::parse(
            r#"{"data":{"values":[{"x":"a","c":"p","v":1},{"x":"a","c":"q","v":3}]},
               "mark":"bar","encoding":{"x":{"field":"x"},"y":{"field":"v","type":"quantitative","stack":"normalize"},"color":{"field":"c"}}}"#,
        )
        .unwrap();
        let mut layers = prepared(&chart);
        stack_layer(&mut layers[0], &[]);
        assert_eq!(seg_of(&layers[0], 1).map(|s| (s.lo, s.hi)), Some((0.25, 1.)));
        let chart = spec::parse(
            r#"{"data":{"values":[{"x":"a","v":1},{"x":"a","v":3}]},
               "mark":"line","encoding":{"x":{"field":"x"},"y":{"field":"v","type":"quantitative"}}}"#,
        )
        .unwrap();
        let mut layers = prepared(&chart);
        stack_layer(&mut layers[0], &[]);
        assert!(layers[0].stack.is_none());
    }

    #[test]
    fn domains_sort_as_asked() {
        let chart = spec::parse(
            r#"{"data":{"values":[{"m":"Mar","v":1},{"m":"Jan","v":5},{"m":"Feb","v":3}]},
               "mark":"bar","encoding":{"x":{"field":"m","type":"nominal"},"y":{"field":"v","type":"quantitative"}}}"#,
        )
        .unwrap();
        let layers = prepared(&chart);
        let def = layers[0].layer.enc.get(Ch::X).unwrap().clone();
        let text = |d: Vec<Datum>| d.iter().map(Datum::text).collect::<Vec<_>>();
        assert_eq!(text(discrete_domain(&layers, Ch::X, &def)), ["Jan", "Feb", "Mar"]);
        let by_y =
            Def { sort: Sort::ByChannel { ch: Ch::Y, op: Op::Sum, desc: true }, ..def.clone() };
        assert_eq!(text(discrete_domain(&layers, Ch::X, &by_y)), ["Jan", "Feb", "Mar"]);
        let asc =
            Def { sort: Sort::ByChannel { ch: Ch::Y, op: Op::Sum, desc: false }, ..def.clone() };
        assert_eq!(text(discrete_domain(&layers, Ch::X, &asc)), ["Mar", "Feb", "Jan"]);
        let list = Def { sort: Sort::List(vec![Datum::Str("Feb".into())]), ..def.clone() };
        assert_eq!(text(discrete_domain(&layers, Ch::X, &list))[0], "Feb");
        let data = Def { sort: Sort::Data, ..def };
        assert_eq!(text(discrete_domain(&layers, Ch::X, &data)), ["Mar", "Jan", "Feb"]);
    }

    #[test]
    fn labels_wrap_and_clip() {
        assert_eq!(clip("hello world", 110., 60.), "hello…");
        assert_eq!(clip("short", 50., 60.), "short");
        assert_eq!(wrap("Northern Europe", 150., 90., 2), "Northern\nEurope");
        assert_eq!(wrap("one two three four five six", 270., 90., 2), "one two\nthree…");
        assert_eq!(clip("ünïcödé", 70., 35.), "ün…");
        assert_eq!(clip("", 0., 10.), "");
    }

    #[test]
    fn colors_fold_past_eight() {
        let def = spec::parse(r#"{"data":{"values":[]},"mark":"bar","encoding":{"color":{"field":"c","type":"nominal"}}}"#)
            .unwrap()
            .layers[0]
            .enc
            .get(Ch::Color)
            .unwrap()
            .clone();
        let domain: Vec<Datum> = (0..10).map(|i| Datum::Num(f64::from(i))).collect();
        let scale = categorical(&def, domain);
        assert!(matches!(scale.of(&Datum::Num(0.)), Some(Color::Token(t)) if t == "series-1"));
        assert!(matches!(scale.of(&Datum::Num(1.)), Some(Color::Token(t)) if t == "series-4"));
        assert!(matches!(scale.of(&Datum::Num(9.)), Some(Color::Token(t)) if t == OTHER));
        assert!(matches!(with_opacity(Color::Rgba(0xff0000ff), 0.5), Color::Rgba(0xff000080)));
    }
}
