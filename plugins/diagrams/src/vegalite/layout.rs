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
use super::spec::{
    Ch, Chart, ConcatDir, Def, Layer, MarkKind, Metric, Orient, Size, Sort, Stack, Ty,
};
use crate::diagram::{faded, look, token};

/// Records drawn across all layers, at most.
pub const MAX_RECORDS: usize = 20_000;
/// Categories on one axis or in one legend, at most.
const MAX_CATEGORIES: usize = 500;

pub const SURFACE: &str = look::CARD_BG;
pub const TICK_SIZE: f32 = look::SMALL_SIZE;
const TITLE_SIZE: f32 = 16.;
const SUBTITLE_SIZE: f32 = 12.5;
const PANEL_TITLE_SIZE: f32 = 13.;
const PAD: f32 = 8.;
const LABEL: &str = "text-muted";
const AXIS_TITLE: &str = "text-muted";

fn grid_color() -> Color {
    faded("text", 0.065)
}

fn baseline_color() -> Color {
    faded("text", 0.14)
}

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

/// Marker shapes for `point` / `line` with `shape` encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointShape {
    Circle,
    Diamond,
    Square,
    TriangleUp,
    TriangleDown,
    Cross,
}

impl PointShape {
    pub fn parse(name: &str) -> Option<PointShape> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "circle" => PointShape::Circle,
            "diamond" => PointShape::Diamond,
            "square" => PointShape::Square,
            "triangle" | "triangle-up" => PointShape::TriangleUp,
            "triangle-down" => PointShape::TriangleDown,
            "cross" => PointShape::Cross,
            _ => return None,
        })
    }
}

/// Whether a line stroke is solid or dashed `(dash, gap)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StrokeDash {
    Solid,
    Dashed(f32, f32),
}

impl StrokeDash {
    pub fn pattern(self) -> Option<(f32, f32)> {
        match self {
            StrokeDash::Solid => None,
            StrokeDash::Dashed(d, g) => Some((d, g)),
        }
    }
}

/// Stroke dash patterns for categorical `strokeDash` encodings.
#[derive(Clone, Debug, Default)]
pub enum DashScale {
    #[default]
    None,
    Categorical {
        domain: Vec<Datum>,
        dashes: Vec<StrokeDash>,
    },
}

impl DashScale {
    pub fn of(&self, d: &Datum) -> Option<StrokeDash> {
        match self {
            DashScale::None => None,
            DashScale::Categorical { domain, dashes } => {
                let ix = domain.iter().position(|v| v == d)?;
                dashes.get(ix).copied()
            }
        }
    }
}

/// Stroke widths for categorical or continuous `strokeWidth` encodings.
#[derive(Clone, Debug, Default)]
pub enum WidthScale {
    #[default]
    None,
    Categorical {
        domain: Vec<Datum>,
        widths: Vec<f32>,
    },
    Continuous {
        lo: f64,
        hi: f64,
        range: (f32, f32),
    },
}

impl WidthScale {
    pub fn of(&self, d: &Datum) -> Option<f32> {
        match self {
            WidthScale::None => None,
            WidthScale::Categorical { domain, widths } => {
                let ix = domain.iter().position(|v| v == d)?;
                widths.get(ix).copied()
            }
            WidthScale::Continuous { lo, hi, range } => {
                let n = d.num()?;
                let t = if hi > lo { ((n - lo) / (hi - lo)).clamp(0., 1.) as f32 } else { 1. };
                let t = if t.is_finite() { t } else { 0.5 };
                Some(range.0 + (range.1 - range.0) * t)
            }
        }
    }
}

/// Opacities for categorical or continuous `opacity` encodings.
#[derive(Clone, Debug, Default)]
pub enum OpacityScale {
    #[default]
    None,
    Categorical {
        domain: Vec<Datum>,
        opacities: Vec<f32>,
    },
    Continuous {
        lo: f64,
        hi: f64,
        range: (f32, f32),
    },
}

impl OpacityScale {
    pub fn of(&self, d: &Datum) -> Option<f32> {
        match self {
            OpacityScale::None => None,
            OpacityScale::Categorical { domain, opacities } => {
                let ix = domain.iter().position(|v| v == d)?;
                opacities.get(ix).copied()
            }
            OpacityScale::Continuous { lo, hi, range } => {
                let n = d.num()?;
                let t = if hi > lo { ((n - lo) / (hi - lo)).clamp(0., 1.) as f32 } else { 1. };
                let t = if t.is_finite() { t } else { 0.5 };
                Some((range.0 + (range.1 - range.0) * t).clamp(0., 1.))
            }
        }
    }
}

/// Point shapes for categorical `shape` encodings.
#[derive(Clone, Debug, Default)]
pub enum ShapeScale {
    #[default]
    None,
    Categorical {
        domain: Vec<Datum>,
        shapes: Vec<PointShape>,
    },
}

impl ShapeScale {
    pub fn of(&self, d: &Datum) -> Option<PointShape> {
        match self {
            ShapeScale::None => None,
            ShapeScale::Categorical { domain, shapes } => {
                let ix = domain.iter().position(|v| v == d)?;
                shapes.get(ix).copied()
            }
        }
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
    pub dash: DashScale,
    pub stroke_width: WidthScale,
    pub opacity: OpacityScale,
    pub shape: ShapeScale,
    /// Value to area (px²), for points.
    pub size: Option<(f64, f64)>,
    /// Maximum bar thickness for this chart (tighter on dense horizontal bars).
    pub bar_max: f32,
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

fn prepare_layers<'a>(chart: &'a Chart, budget: &mut usize) -> Result<Vec<Prepared<'a>>, String> {
    let mut layers: Vec<Prepared<'a>> = Vec::with_capacity(chart.layers.len());
    for layer in &chart.layers {
        let enc = encode::encode(layer);
        *budget += enc.recs.len();
        if *budget > MAX_RECORDS {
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
    Ok(layers)
}

/// The chart drawn, and what kind it is (for its header).
pub fn draw(
    chart: &Chart,
    target_width: Option<f32>,
    m: &mut dyn super::Measure,
) -> Result<(VectorScene, String), String> {
    let mut budget = 0;
    if let Some((dir, children)) = &chart.concat {
        let kind = if !chart.metrics.is_empty() {
            "dashboard".into()
        } else {
            match dir {
                ConcatDir::Vertical => "stacked charts".into(),
                ConcatDir::Horizontal => "charts".into(),
            }
        };
        let scene = draw_concat(*dir, children, chart, target_width, &mut budget, m)?;
        return Ok((scene, kind));
    }
    let mut layers = prepare_layers(chart, &mut budget)?;
    let polar = layers
        .iter()
        .any(|p| p.layer.mark.kind == MarkKind::Arc || p.layer.enc.data(Ch::Theta).is_some());
    let kind = kind_of(&layers, polar);
    let scene = if polar {
        draw_polar(&mut layers, chart, target_width, m)?
    } else {
        draw_xy(layers, chart, target_width, m)?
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

// ---- The title and KPI metrics strip ---------------------------------------------------

struct Header {
    title: Option<(String, f32, f32)>,
    subtitle: Option<(String, f32, f32)>,
    title_size: f32,
    title_weight: Weight,
}

impl Header {
    fn new(
        title: Option<&str>,
        subtitle: Option<&str>,
        max_w: f32,
        title_size: f32,
        title_weight: Weight,
        m: &mut dyn super::Measure,
    ) -> Header {
        let clip_str = |s: &str| -> String { s.chars().take(400).collect() };
        let mut title = title.map(clip_str).filter(|t| !t.trim().is_empty());
        let mut subtitle = subtitle.map(clip_str).filter(|t| !t.trim().is_empty());
        let max_w = max_w.max(200.);
        let mut texts = Vec::new();
        if let Some(t) = &title {
            texts.push(TextMeasure::new(t.clone(), title_size).weight(title_weight));
        }
        if let Some(t) = &subtitle {
            texts.push(TextMeasure::new(t.clone(), SUBTITLE_SIZE));
        }
        let sizes = if texts.is_empty() { Vec::new() } else { m.measure(&texts) };
        let mut sizes = sizes.into_iter();
        let mut t_size = title.as_ref().map(|_| sizes.next().unwrap_or((0., 0.)));
        let mut s_size = subtitle.as_ref().map(|_| sizes.next().unwrap_or((0., 0.)));

        // Wrap long titles/subtitles to `max_w` so prose subtitles never blow out chart width.
        let mut remeasure = Vec::new();
        let mut re_title = false;
        let mut re_sub = false;
        if let (Some(t), Some((w, _))) = (&mut title, t_size)
            && w > max_w
        {
            let wrapped = wrap(t, w, max_w, 3);
            if wrapped != *t {
                *t = wrapped;
                remeasure.push(TextMeasure::new(t.clone(), title_size).weight(title_weight));
                re_title = true;
            }
        }
        if let (Some(s), Some((w, _))) = (&mut subtitle, s_size)
            && w > max_w
        {
            let wrapped = wrap(s, w, max_w, 4);
            if wrapped != *s {
                *s = wrapped;
                remeasure.push(TextMeasure::new(s.clone(), SUBTITLE_SIZE));
                re_sub = true;
            }
        }
        if !remeasure.is_empty() {
            let mut next = m.measure(&remeasure).into_iter();
            if re_title {
                t_size = Some(next.next().unwrap_or((0., 0.)));
            }
            if re_sub {
                s_size = Some(next.next().unwrap_or((0., 0.)));
            }
        }
        let title = title.zip(t_size).map(|(t, (w, h))| (t, w, h));
        let subtitle = subtitle.zip(s_size).map(|(t, (w, h))| (t, w, h));
        Header { title, subtitle, title_size, title_weight }
    }

    fn main(chart: &Chart, max_w: f32, m: &mut dyn super::Measure) -> Header {
        Header::new(
            chart.title.as_deref(),
            chart.subtitle.as_deref(),
            max_w,
            TITLE_SIZE,
            Weight::Semibold,
            m,
        )
    }

    fn panel(chart: &Chart, max_w: f32, m: &mut dyn super::Measure) -> Header {
        Header::new(
            chart.title.as_deref(),
            chart.subtitle.as_deref(),
            max_w,
            PANEL_TITLE_SIZE,
            Weight::Medium,
            m,
        )
    }

    fn width(&self) -> f32 {
        let w = |t: &Option<(String, f32, f32)>| t.as_ref().map_or(0., |t| t.1);
        w(&self.title).max(w(&self.subtitle))
    }

    fn height(&self) -> f32 {
        match (&self.title, &self.subtitle) {
            (Some((_, _, th)), Some((_, _, sh))) => th + 4. + sh,
            (Some((_, _, th)), None) => *th,
            (None, Some((_, _, sh))) => *sh,
            (None, None) => 0.,
        }
    }

    fn draw(&self, out: &mut Out, x: f32, y: f32) {
        let mut y = y;
        if let Some((t, _, h)) = &self.title {
            out.push(
                VectorText::new(x, y + h / 2., t.clone(), self.title_size)
                    .weight(self.title_weight)
                    .color(token(look::TEXT)),
            );
            y += h + 4.;
        }
        if let Some((t, _, h)) = &self.subtitle {
            out.push(VectorText::new(x, y + h / 2., t.clone(), SUBTITLE_SIZE).color(token(LABEL)));
        }
    }
}

struct MetricCard {
    rect: Rect,
    label: String,
    value: String,
    detail: Option<String>,
}

/// Optional top-of-chart KPI summary cards.
struct MetricsStrip {
    cards: Vec<MetricCard>,
    height: f32,
}

impl MetricsStrip {
    const GAP: f32 = 10.;
    const PAD_X: f32 = 14.;
    const PAD_Y: f32 = 11.;
    const LABEL_SZ: f32 = 11.5;
    const VALUE_SZ: f32 = 21.;
    const DETAIL_SZ: f32 = 11.5;

    fn new(metrics: &[Metric], width: f32, m: &mut dyn super::Measure) -> Option<MetricsStrip> {
        if metrics.is_empty() {
            return None;
        }
        let max_cols = ((width + Self::GAP) / (132. + Self::GAP)).floor().clamp(1., 4.) as usize;
        let cols = metrics.len().min(max_cols).max(1);
        let any_detail = metrics.iter().any(|k| k.detail.is_some());
        let label_h = Self::LABEL_SZ * 1.25;
        let value_h = Self::VALUE_SZ * 1.2;
        let detail_h = if any_detail { Self::DETAIL_SZ * 1.25 } else { 0. };
        let card_h =
            Self::PAD_Y * 2. + label_h + 3. + value_h + if any_detail { 3. + detail_h } else { 0. };

        let cap = |s: &str| -> String { s.chars().take(200).collect() };
        let capped: Vec<(String, String, Option<String>)> = metrics
            .iter()
            .map(|k| (cap(&k.label), cap(&k.value), k.detail.as_deref().map(cap)))
            .collect();
        let mut to_measure = Vec::with_capacity(capped.len() * 3);
        for (label, value, detail) in &capped {
            to_measure.push(TextMeasure::new(label.clone(), Self::LABEL_SZ));
            to_measure
                .push(TextMeasure::new(value.clone(), Self::VALUE_SZ).weight(Weight::Semibold));
            to_measure.push(TextMeasure::new(detail.clone().unwrap_or_default(), Self::DETAIL_SZ));
        }
        let sizes = m.measure(&to_measure);
        let mut cards = Vec::with_capacity(capped.len());
        let rows = capped.len().div_ceil(cols);
        for (i, (label, value, detail)) in capped.iter().enumerate() {
            let row = i / cols;
            let col = i % cols;
            let row_count = if row + 1 == rows { capped.len() - row * cols } else { cols };
            let cw = ((width - Self::GAP * (row_count - 1) as f32) / row_count as f32).max(110.);
            let iw = (cw - Self::PAD_X * 2.).max(40.);
            let x = col as f32 * (cw + Self::GAP);
            let y = row as f32 * (card_h + Self::GAP);
            let lw = sizes.get(i * 3).map_or(0., |s| s.0);
            let vw = sizes.get(i * 3 + 1).map_or(0., |s| s.0);
            let dw = sizes.get(i * 3 + 2).map_or(0., |s| s.0);
            cards.push(MetricCard {
                rect: Rect { x, y, w: cw, h: card_h },
                label: clip(label, lw, iw),
                value: clip(value, vw, iw),
                detail: detail.as_deref().map(|d| clip(d, dw, iw)),
            });
        }
        let height = rows as f32 * card_h + (rows.saturating_sub(1)) as f32 * Self::GAP;
        Some(MetricsStrip { cards, height })
    }

    fn draw(&self, out: &mut Out, x0: f32, y0: f32) {
        let label_h = Self::LABEL_SZ * 1.25;
        let value_h = Self::VALUE_SZ * 1.2;
        let detail_h = Self::DETAIL_SZ * 1.25;
        for card in &self.cards {
            let r = card.rect;
            let x = x0 + r.x;
            let y = y0 + r.y;
            out.push(
                VectorRect::new(x, y, r.w, r.h)
                    .radius(10.)
                    .fill(faded("text", 0.03))
                    .stroke(token("border"), 1.),
            );
            let tx = x + Self::PAD_X;
            let ly = y + Self::PAD_Y + label_h / 2.;
            out.push(
                VectorText::new(tx, ly, card.label.clone(), Self::LABEL_SZ).color(token(LABEL)),
            );
            let vy = y + Self::PAD_Y + label_h + 3. + value_h / 2.;
            out.push(
                VectorText::new(tx, vy, card.value.clone(), Self::VALUE_SZ)
                    .weight(Weight::Semibold)
                    .color(token(look::TEXT)),
            );
            if let Some(d) = &card.detail {
                let dy = y + Self::PAD_Y + label_h + 3. + value_h + 3. + detail_h / 2.;
                out.push(
                    VectorText::new(tx, dy, d.clone(), Self::DETAIL_SZ).color(token(AXIS_TITLE)),
                );
            }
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

const DEFAULT_DASHES: [StrokeDash; 5] = [
    StrokeDash::Solid,
    StrokeDash::Dashed(5., 4.),
    StrokeDash::Dashed(2., 3.),
    StrokeDash::Dashed(9., 4.),
    StrokeDash::Dashed(6., 3.),
];
const DEFAULT_WIDTHS: [f32; 4] = [1.5, 2.25, 3., 1.];
const DEFAULT_OPACITIES: [f32; 4] = [1., 0.55, 0.35, 0.75];
const DEFAULT_SHAPES: [PointShape; 6] = [
    PointShape::Circle,
    PointShape::Diamond,
    PointShape::Square,
    PointShape::TriangleUp,
    PointShape::TriangleDown,
    PointShape::Cross,
];

fn dash_scale<'a>(layers: &'a [Prepared]) -> (DashScale, Option<&'a Def>) {
    let Some(def) = first_def(layers, Ch::StrokeDash).filter(|d| d.is_data()) else {
        return (DashScale::None, None);
    };
    let domain = discrete_domain(layers, Ch::StrokeDash, def);
    let given: Vec<StrokeDash> = def
        .scale
        .range
        .as_ref()
        .map(|r| {
            r.iter()
                .map(|v| match super::spec::dash_of(Some(v)) {
                    Some((d, g)) => StrokeDash::Dashed(d, g),
                    None => StrokeDash::Solid,
                })
                .collect()
        })
        .unwrap_or_default();
    let dashes = if given.is_empty() {
        (0..domain.len()).map(|i| DEFAULT_DASHES[i % DEFAULT_DASHES.len()]).collect()
    } else {
        (0..domain.len()).map(|i| given[i % given.len()]).collect()
    };
    (DashScale::Categorical { domain, dashes }, Some(def))
}

fn num_extent(layers: &[Prepared], ch: Ch, def: &Def) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in layers {
        for r in &p.enc.recs {
            if let Some(n) = r.num(ch) {
                lo = lo.min(n);
                hi = hi.max(n);
            }
        }
    }
    if let Some([a, b]) = def.scale.domain.as_deref() {
        lo = a.num().unwrap_or(lo);
        hi = b.num().unwrap_or(hi);
    }
    if !lo.is_finite() { (0., 1.) } else { (lo, hi) }
}

fn width_scale(layers: &[Prepared]) -> WidthScale {
    let Some(def) = first_def(layers, Ch::StrokeWidth).filter(|d| d.is_data()) else {
        return WidthScale::None;
    };
    let nums: Vec<f32> = def
        .scale
        .range
        .as_ref()
        .map(|r| {
            r.iter()
                .filter_map(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| (n as f32).clamp(0.25, 16.))
                .collect()
        })
        .unwrap_or_default();
    if is_discrete(def) {
        let domain = discrete_domain(layers, Ch::StrokeWidth, def);
        let widths = if nums.is_empty() {
            (0..domain.len()).map(|i| DEFAULT_WIDTHS[i % DEFAULT_WIDTHS.len()]).collect()
        } else {
            (0..domain.len()).map(|i| nums[i % nums.len()]).collect()
        };
        WidthScale::Categorical { domain, widths }
    } else {
        let (lo, hi) = num_extent(layers, Ch::StrokeWidth, def);
        let range = match (nums.first().copied(), nums.last().copied()) {
            (Some(a), Some(b)) if nums.len() >= 2 => (a, b),
            _ => (1., 3.5),
        };
        WidthScale::Continuous { lo, hi, range }
    }
}

fn opacity_scale(layers: &[Prepared]) -> OpacityScale {
    let Some(def) = first_def(layers, Ch::Opacity).filter(|d| d.is_data()) else {
        return OpacityScale::None;
    };
    let nums: Vec<f32> = def
        .scale
        .range
        .as_ref()
        .map(|r| {
            r.iter()
                .filter_map(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| (n as f32).clamp(0., 1.))
                .collect()
        })
        .unwrap_or_default();
    if is_discrete(def) {
        let domain = discrete_domain(layers, Ch::Opacity, def);
        let opacities = if nums.is_empty() {
            (0..domain.len()).map(|i| DEFAULT_OPACITIES[i % DEFAULT_OPACITIES.len()]).collect()
        } else {
            (0..domain.len()).map(|i| nums[i % nums.len()]).collect()
        };
        OpacityScale::Categorical { domain, opacities }
    } else {
        let (lo, hi) = num_extent(layers, Ch::Opacity, def);
        let range = match (nums.first().copied(), nums.last().copied()) {
            (Some(a), Some(b)) if nums.len() >= 2 => (a, b),
            _ => (0.25, 1.),
        };
        OpacityScale::Continuous { lo, hi, range }
    }
}

fn shape_scale<'a>(layers: &'a [Prepared]) -> (ShapeScale, Option<&'a Def>) {
    let Some(def) = first_def(layers, Ch::Shape).filter(|d| d.is_data()) else {
        return (ShapeScale::None, None);
    };
    let domain = discrete_domain(layers, Ch::Shape, def);
    let given: Vec<PointShape> = def
        .scale
        .range
        .as_ref()
        .map(|r| r.iter().filter_map(|v| v.as_str()).filter_map(PointShape::parse).collect())
        .unwrap_or_default();
    let shapes = if given.is_empty() {
        (0..domain.len()).map(|i| DEFAULT_SHAPES[i % DEFAULT_SHAPES.len()]).collect()
    } else {
        (0..domain.len()).map(|i| given[i % given.len()]).collect()
    };
    (ShapeScale::Categorical { domain, shapes }, Some(def))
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
const PLOT_W: f32 = 580.;
const PLOT_H: f32 = 260.;
/// The widest the plot grows to fit its categories.
const MAX_PLOT: f32 = 2400.;

struct XyPanel<'a> {
    layers: Vec<Prepared<'a>>,
    header: Header,
    color: ColorScale,
    color_def: Option<Def>,
    dash: DashScale,
    dash_def: Option<Def>,
    stroke_width: WidthScale,
    opacity: OpacityScale,
    shape: ShapeScale,
    shape_def: Option<Def>,
    x_def: Option<Def>,
    y_def: Option<Def>,
    x_offset: Vec<Datum>,
    y_offset: Vec<Datum>,
    x_domain: Option<Vec<Datum>>,
    y_domain: Option<Vec<Datum>>,
    normalized: bool,
    has_lines: bool,
    heat: bool,
    bar_max: f32,
    plot_w: f32,
    plot_h: f32,
    y: Pos,
    y_labels: Labels,
    x_axis: bool,
    y_axis: bool,
    x_title: Option<String>,
    y_title: Option<String>,
    left: f32,
    right_overhang: f32,
    legend: Option<Legend>,
}

impl<'a> XyPanel<'a> {
    fn prepare(
        mut layers: Vec<Prepared<'a>>,
        chart: &Chart,
        avail_w: Option<f32>,
        default_h: f32,
        is_subplot: bool,
        m: &mut dyn super::Measure,
    ) -> Result<XyPanel<'a>, String> {
        for p in layers.iter_mut() {
            p.orient = orient_of(p.layer);
            if p.layer.mark.kind == MarkKind::Area
                && p.orient == Orient::Horizontal
                && p.layer.enc.get(Ch::Y).is_some()
            {
                return Err("sideways areas (`area` along x)".into());
            }
        }
        let (color, color_def) = color_scale(&layers);
        let color_def = color_def.cloned();
        let (dash, dash_def) = dash_scale(&layers);
        let dash_def = dash_def.cloned();
        let stroke_width = width_scale(&layers);
        let opacity = opacity_scale(&layers);
        let (shape, shape_def) = shape_scale(&layers);
        let shape_def = shape_def.cloned();
        let color_domain: Vec<Datum> = match &color {
            ColorScale::Categorical { domain, .. } => domain.clone(),
            _ => Vec::new(),
        };
        for p in layers.iter_mut() {
            stack_layer(p, &color_domain);
        }

        let x_def = first_def(&layers, Ch::X).cloned();
        let y_def = first_def(&layers, Ch::Y).cloned();
        let offsets = |ch| {
            first_def(&layers, ch).map(|d| discrete_domain(&layers, ch, d)).unwrap_or_default()
        };
        let (x_offset, y_offset) = (offsets(Ch::XOffset), offsets(Ch::YOffset));
        let x_domain =
            x_def.as_ref().filter(|d| is_discrete(d)).map(|d| discrete_domain(&layers, Ch::X, d));
        let y_domain =
            y_def.as_ref().filter(|d| is_discrete(d)).map(|d| discrete_domain(&layers, Ch::Y, d));
        let normalized = layers.iter().any(|p| p.normalized);
        let has_bars = layers.iter().any(|p| matches!(p.layer.mark.kind, MarkKind::Bar));
        let has_lines =
            layers.iter().any(|p| matches!(p.layer.mark.kind, MarkKind::Line | MarkKind::Area));
        let heat =
            layers.iter().all(|p| matches!(p.layer.mark.kind, MarkKind::Rect | MarkKind::Text));

        // Compact horizontal bar density when there are many rows (like 20–30 release bars).
        let (y_step, bar_max) = if heat {
            (28., marks::BAR_MAX)
        } else if y_offset.len() > 1 {
            (y_offset.len() as f32 * (marks::BAR_MAX + 2.) + 14., marks::BAR_MAX)
        } else if has_bars && let Some(d) = &y_domain {
            if d.len() > 16 {
                (19., 12.)
            } else if d.len() > 8 {
                (24., 15.)
            } else {
                (30., 20.)
            }
        } else if has_bars {
            (32., marks::BAR_MAX)
        } else {
            (26., marks::BAR_MAX)
        };
        let plot_h = match (chart.height, &y_domain) {
            (Size::Px(h), _) => h,
            (Size::Step(s), Some(d)) => (s * d.len().max(1) as f32).min(MAX_PLOT),
            (_, Some(d)) => (d.len() as f32 * y_step).clamp(60., MAX_PLOT),
            _ if y_def.is_none() => 60.,
            _ => default_h,
        };

        // Build Y scale & labels first so we know the exact left margin before picking plot_w.
        let padding = if heat { (0.06, 0.03) } else { (0.22, 0.12) };
        let y_count = ((plot_h / 44.).round() as usize).clamp(2, 10);
        let y = build_pos(&layers, &y_def, &y_domain, Ch::Y, plot_h, y_count, padding);
        let show = |def: &Option<Def>| {
            def.as_ref()
                .is_some_and(|d| !d.axis.off && d.is_data() || d.datum.is_some() && !d.axis.off)
        };
        let x_axis = show(&x_def) && x_def.as_ref().is_some_and(|d| d.is_data());
        let y_axis = show(&y_def) && y_def.as_ref().is_some_and(|d| d.is_data());
        let y_labels = if y_axis && y_def.as_ref().is_some_and(|d| d.axis.labels) {
            axis_labels(&y, y_def.as_ref(), y_count, plot_h, false, normalized, m)
        } else {
            Labels::none()
        };

        let left_base = PAD + if y_labels.items.is_empty() { 0. } else { y_labels.width + 10. };
        let x_bar_step = if heat {
            30.
        } else if x_offset.len() > 1 {
            x_offset.len() as f32 * (marks::BAR_MAX + 2.) + 14.
        } else if has_bars {
            38.
        } else {
            28.
        };
        let default_plot_w =
            avail_w.map(|tw| (tw - left_base - PAD - 8.).clamp(200., MAX_PLOT)).unwrap_or(PLOT_W);
        let plot_w = match (chart.width, &x_domain) {
            (Size::Px(w), _) => w,
            (Size::Step(s), Some(d)) => (s * d.len().max(1) as f32).min(MAX_PLOT),
            (_, Some(d)) => (d.len() as f32 * x_bar_step).clamp(default_plot_w, MAX_PLOT),
            _ => default_plot_w,
        };

        // Measure X ticks at `plot_w` to find any overhang on left/right ends.
        let x_count = ((plot_w / 88.).round() as usize).clamp(2, 12);
        let x_probe = build_pos(&layers, &x_def, &x_domain, Ch::X, plot_w, x_count, padding);
        let x_labels = if x_axis && x_def.as_ref().is_some_and(|d| d.axis.labels) {
            axis_labels(&x_probe, x_def.as_ref(), x_count, plot_w, true, normalized, m)
        } else {
            Labels::none()
        };
        let last_x = x_labels.items.last().map_or(0., |(pos, text)| {
            let w = measure_all(m, std::slice::from_ref(text), TICK_SIZE)
                .first()
                .copied()
                .unwrap_or(0.);
            (pos + w / 2. - plot_w).max(0.)
        });
        let first_x = x_labels.items.first().map_or(0., |(pos, text)| {
            let w = measure_all(m, std::slice::from_ref(text), TICK_SIZE)
                .first()
                .copied()
                .unwrap_or(0.);
            (w / 2. - pos - (left_base - PAD)).max(0.)
        });
        let left = left_base + first_x;
        let right_overhang = PAD.max(last_x + 4.);
        let content_w = (left + plot_w + right_overhang - 2. * PAD).max(200.);
        let header = if is_subplot {
            Header::panel(chart, content_w, m)
        } else {
            Header::main(chart, content_w, m)
        };
        let legend = Legend::build(
            &layers,
            color_def.as_ref(),
            &color,
            dash_def.as_ref(),
            &dash,
            shape_def.as_ref(),
            &shape,
            content_w,
            m,
        );
        let title_of = |def: &Option<Def>, axis: bool| -> Option<String> {
            let def = def.as_ref().filter(|_| axis)?;
            let t = def.axis_title()?;
            let t: String = t.chars().take(200).collect();
            (!t.trim().is_empty()).then_some(t)
        };
        let x_title = title_of(&x_def, x_axis);
        let y_title = title_of(&y_def, y_axis);

        Ok(XyPanel {
            layers,
            header,
            color,
            color_def,
            dash,
            dash_def,
            stroke_width,
            opacity,
            shape,
            shape_def,
            x_def,
            y_def,
            x_offset,
            y_offset,
            x_domain,
            y_domain,
            normalized,
            has_lines,
            heat,
            bar_max,
            plot_w,
            plot_h,
            y,
            y_labels,
            x_axis,
            y_axis,
            x_title,
            y_title,
            left,
            right_overhang,
            legend,
        })
    }

    /// Paint this panel into `out` starting at `(origin_x, origin_y)`, placing
    /// the plot at `(origin_x + plot_left, ..)` with width `plot_w`. Returns
    /// the bottom y coordinate drawn.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal panel paint helper shared by single charts, vconcat, and hconcat"
    )]
    fn paint(
        &self,
        origin_x: f32,
        origin_y: f32,
        plot_left: f32,
        plot_w: f32,
        draw_header: bool,
        draw_legend: bool,
        out: &mut Out,
        m: &mut dyn super::Measure,
    ) -> f32 {
        let line_h = TICK_SIZE * 1.25;
        let mut y_cur = origin_y;
        if draw_header && self.header.height() > 0. {
            self.header.draw(out, origin_x, y_cur);
            y_cur += self.header.height() + 10.;
        }
        if draw_legend && let Some(l) = &self.legend {
            l.draw(out, origin_x, y_cur);
            y_cur += l.height + 10.;
        }
        let y_title_y = y_cur;
        if self.y_title.is_some() {
            y_cur += line_h + 6.;
        }
        y_cur += if self.y_labels.items.is_empty() { 2. } else { line_h / 2. };

        let plot = Rect { x: origin_x + plot_left, y: y_cur, w: plot_w, h: self.plot_h };
        let padding = if self.heat { (0.06, 0.03) } else { (0.22, 0.12) };
        let x_count = ((plot_w / 88.).round() as usize).clamp(2, 12);
        let mut x =
            build_pos(&self.layers, &self.x_def, &self.x_domain, Ch::X, plot_w, x_count, padding);
        let mut x_labels = if self.x_axis && self.x_def.as_ref().is_some_and(|d| d.axis.labels) {
            axis_labels(&x, self.x_def.as_ref(), x_count, plot_w, true, self.normalized, m)
        } else {
            Labels::none()
        };
        let mut y = self.y.clone();
        let mut y_labels = Labels {
            items: self.y_labels.items.clone(),
            width: self.y_labels.width,
            lines: self.y_labels.lines,
        };
        shift(&mut x, plot.x);
        shift(&mut y, plot.y);
        for item in &mut x_labels.items {
            item.0 += plot.x;
        }
        for item in &mut y_labels.items {
            item.0 += plot.y;
        }

        let size = first_def(&self.layers, Ch::Size)
            .filter(|d| d.is_data() && !is_discrete(d))
            .map(|_| {
                let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                for p in &self.layers {
                    for r in &p.enc.recs {
                        if let Some(n) = r.num(Ch::Size) {
                            lo = lo.min(n);
                            hi = hi.max(n);
                        }
                    }
                }
                if lo.is_finite() { (lo.min(0.), hi) } else { (0., 1.) }
            });
        let frame = Frame {
            plot,
            x,
            y,
            x_offset: self.x_offset.clone(),
            y_offset: self.y_offset.clone(),
            color: self.color.clone(),
            dash: self.dash.clone(),
            stroke_width: self.stroke_width.clone(),
            opacity: self.opacity.clone(),
            shape: self.shape.clone(),
            size,
            bar_max: self.bar_max,
        };

        // Subtle gridlines: horizontal for continuous Y; vertical for horizontal
        // bars and scatter plots (kept off on vertical line/area charts unless
        // `axis.grid: true` asks for them).
        let x_grid = self.x_def.as_ref().is_some_and(|d| {
            let default_on = d.ty == Ty::Quantitative
                && d.bin.is_none()
                && (self.y_domain.is_some() || !self.has_lines);
            d.axis.grid.unwrap_or(default_on) && self.x_axis
        });
        let y_grid = self
            .y_def
            .as_ref()
            .is_some_and(|d| d.axis.grid.unwrap_or_else(|| !is_discrete(d)) && self.y_axis);
        let grid = grid_color();
        if let Pos::Cont(_) = frame.y
            && y_grid
        {
            for (pos, _) in &y_labels.items {
                if (pos - plot.bottom()).abs() > 0.5 {
                    out.push(
                        VectorPath::new((plot.x, *pos))
                            .line_to((plot.right(), *pos))
                            .stroke(grid.clone(), 1.),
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
                        .stroke(grid.clone(), 1.),
                );
            }
        }
        baselines(&frame, out, self.x_axis, self.y_axis);

        for p in &self.layers {
            marks::draw(p, &frame, out);
        }

        // Axis labels and quiet titles.
        let label = |x: f32, y: f32, text: &str| {
            VectorText::new(x, y, text.to_owned(), TICK_SIZE).color(token(LABEL))
        };
        for (pos, text) in &y_labels.items {
            out.push(label(plot.x - 10., *pos, text).end());
        }
        let x_label_y = plot.bottom() + 7. + x_labels.lines as f32 * line_h / 2.;
        for (pos, text) in &x_labels.items {
            out.push(label(*pos, x_label_y, text).center());
        }
        let below =
            if x_labels.items.is_empty() { 0. } else { 7. + x_labels.lines as f32 * line_h }
                + if self.x_title.is_some() { 6. + line_h } else { 0. };
        if let Some(t) = &self.y_title {
            let x = if y_labels.items.is_empty() { plot.x } else { origin_x };
            out.push(
                VectorText::new(x, y_title_y + line_h / 2., t.clone(), TICK_SIZE)
                    .color(token(AXIS_TITLE)),
            );
        }
        if let Some(t) = &self.x_title {
            let y = plot.bottom() + below - line_h / 2.;
            // Right-aligned under the axis's right end, like editorial charts.
            out.push(
                VectorText::new(plot.right(), y, t.clone(), TICK_SIZE)
                    .color(token(AXIS_TITLE))
                    .end(),
            );
        }
        plot.bottom() + below
    }
}

fn build_pos(
    layers: &[Prepared],
    def: &Option<Def>,
    domain: &Option<Vec<Datum>>,
    ch: Ch,
    len: f32,
    count: usize,
    padding: (f32, f32),
) -> Pos {
    let Some(def) = def else { return Pos::None };
    let flip = def.scale.reverse;
    if let Some(domain) = domain {
        let mut b = Band::new(domain.clone(), (0., len), padding.0, padding.1);
        if flip {
            b.domain.reverse();
        }
        return Pos::Band(b);
    }
    let kind = match def.scale.kind {
        Some(k) => k,
        None if def.ty == Ty::Temporal || def.unit.is_some() => Kind::Time,
        None => Kind::Linear,
    };
    let domain = continuous_domain(layers, ch, def, kind, count);
    let bare = layers.iter().any(|p| {
        p.layer.mark.kind == MarkKind::Bar
            && p.dim() == ch
            && p.layer.enc.get(if ch == Ch::X { Ch::X2 } else { Ch::Y2 }).is_none()
            && p.layer.enc.get(ch).is_some_and(|d| d.bin.is_none() && d.unit.is_none())
    });
    let pad = if bare {
        let n = values_of(layers, ch).len().max(1) as f32;
        marks::BAR_MAX.min(len / n * 0.7) / 2. + 4.
    } else {
        0.
    };
    let range = if ch == Ch::X { (pad, len - pad) } else { (len - pad, pad) };
    let range = if flip { (range.1, range.0) } else { range };
    Pos::Cont(Continuous { kind, domain, range })
}

fn draw_xy<'a>(
    layers: Vec<Prepared<'a>>,
    chart: &Chart,
    target_width: Option<f32>,
    m: &mut dyn super::Measure,
) -> Result<VectorScene, String> {
    let panel = XyPanel::prepare(layers, chart, target_width, PLOT_H, false, m)?;
    let mut total_w = (panel.left + panel.plot_w + panel.right_overhang)
        .max(panel.header.width() + 2. * PAD)
        .max(panel.legend.as_ref().map_or(0., Legend::max_width) + 2. * PAD);
    if chart.width == Size::Auto {
        total_w = total_w.max(target_width.unwrap_or(0.));
    }
    if !chart.metrics.is_empty() {
        total_w = total_w.max(200. + 2. * PAD);
    }
    let inner_w = (total_w - 2. * PAD).max(200.);
    let metrics = MetricsStrip::new(&chart.metrics, inner_w, m);
    let mut out = Out::default();
    let mut y = PAD;
    if panel.header.height() > 0. {
        panel.header.draw(&mut out, PAD, y);
        y += panel.header.height() + 12.;
    }
    if let Some(strip) = &metrics {
        strip.draw(&mut out, PAD, y);
        y += strip.height + 14.;
    }
    let plot_left = panel.left - PAD;
    let plot_w = if chart.width == Size::Auto && panel.x_domain.is_none() {
        (total_w - panel.left - panel.right_overhang).max(panel.plot_w)
    } else {
        panel.plot_w
    };
    let bottom = panel.paint(PAD, y, plot_left, plot_w, false, true, &mut out, m);
    Ok(VectorScene::new(total_w.ceil(), (bottom + PAD).ceil()).contain().shapes(out.shapes))
}

fn draw_concat(
    dir: ConcatDir,
    children: &[Chart],
    chart: &Chart,
    target_width: Option<f32>,
    budget: &mut usize,
    m: &mut dyn super::Measure,
) -> Result<VectorScene, String> {
    let default_h = match (dir, children.len()) {
        (ConcatDir::Vertical, n) if n >= 3 => 145.,
        (ConcatDir::Vertical, 2) => 185.,
        _ => 210.,
    };
    let avail_w = match chart.width {
        Size::Px(w) => w,
        _ => target_width.unwrap_or(620.),
    };
    let per_w = match dir {
        ConcatDir::Vertical => Some(avail_w),
        ConcatDir::Horizontal => {
            let gap = 18. * (children.len().saturating_sub(1)) as f32;
            Some(((avail_w - 2. * PAD - gap) / children.len().max(1) as f32).max(180.))
        }
    };
    let mut panels = Vec::with_capacity(children.len());
    for child in children {
        let layers = prepare_layers(child, budget)?;
        let polar = layers
            .iter()
            .any(|p| p.layer.mark.kind == MarkKind::Arc || p.layer.enc.data(Ch::Theta).is_some());
        if polar {
            return Err("pie charts inside `vconcat`/`hconcat`".into());
        }
        panels.push(XyPanel::prepare(layers, child, per_w, default_h, true, m)?);
    }

    // Lift one shared legend to the top when every panel that has a legend
    // agrees on its items (like multi-metric dashboards comparing p50 vs p90).
    let legends: Vec<&Legend> = panels.iter().filter_map(|p| p.legend.as_ref()).collect();
    let shared_legend = if legends.len() >= 2 && legends.iter().all(|l| l.same_items(legends[0])) {
        panels.iter().find(|p| p.legend.is_some()).and_then(|p| {
            Legend::build(
                &p.layers,
                p.color_def.as_ref(),
                &p.color,
                p.dash_def.as_ref(),
                &p.dash,
                p.shape_def.as_ref(),
                &p.shape,
                (avail_w - 2. * PAD).max(200.),
                m,
            )
        })
    } else {
        None
    };

    let header = Header::main(chart, (avail_w - 2. * PAD).max(200.), m);
    match dir {
        ConcatDir::Vertical => {
            Ok(draw_vconcat(&panels, chart, &header, shared_legend.as_ref(), avail_w, m))
        }
        ConcatDir::Horizontal => {
            Ok(draw_hconcat(&panels, chart, &header, shared_legend.as_ref(), avail_w, m))
        }
    }
}

fn paint_concat_preamble(
    header: &Header,
    metrics: Option<&MetricsStrip>,
    shared_legend: Option<&Legend>,
    out: &mut Out,
) -> f32 {
    let mut y = PAD;
    if header.height() > 0. {
        header.draw(out, PAD, y);
        y += header.height() + 12.;
    }
    if let Some(strip) = metrics {
        strip.draw(out, PAD, y);
        y += strip.height + 14.;
    }
    if let Some(l) = shared_legend {
        l.draw(out, PAD, y);
        y += l.height + 12.;
    }
    y
}

fn draw_vconcat(
    panels: &[XyPanel<'_>],
    chart: &Chart,
    header: &Header,
    shared_legend: Option<&Legend>,
    avail_w: f32,
    m: &mut dyn super::Measure,
) -> VectorScene {
    // Align every subplot's y-axis edge and plot width.
    let shared_left = panels.iter().map(|p| p.left).fold(PAD, f32::max);
    let shared_right = panels.iter().map(|p| p.right_overhang).fold(PAD, f32::max);
    let max_natural_w = panels.iter().map(|p| p.plot_w).fold(200., f32::max);
    let total_w =
        (shared_left + max_natural_w + shared_right).max(avail_w).max(header.width() + 2. * PAD);
    let shared_plot_w = (total_w - shared_left - shared_right).max(200.);
    let metrics = MetricsStrip::new(&chart.metrics, (total_w - 2. * PAD).max(200.), m);
    let mut out = Out::default();
    let mut y = paint_concat_preamble(header, metrics.as_ref(), shared_legend, &mut out);
    let plot_left = shared_left - PAD;
    let draw_own_legend = shared_legend.is_none();
    for (i, panel) in panels.iter().enumerate() {
        if i > 0 {
            y += 18.;
        }
        y = panel.paint(PAD, y, plot_left, shared_plot_w, true, draw_own_legend, &mut out, m);
    }
    VectorScene::new(total_w.ceil(), (y + PAD).ceil()).contain().shapes(out.shapes)
}

fn draw_hconcat(
    panels: &[XyPanel<'_>],
    chart: &Chart,
    header: &Header,
    shared_legend: Option<&Legend>,
    avail_w: f32,
    m: &mut dyn super::Measure,
) -> VectorScene {
    const H_GAP: f32 = 18.;
    let col_widths: Vec<f32> = panels
        .iter()
        .map(|p| (p.left - PAD) + p.plot_w + (p.right_overhang - PAD).max(4.))
        .collect();
    let sum_w: f32 =
        col_widths.iter().sum::<f32>() + H_GAP * (panels.len().saturating_sub(1)) as f32;
    let total_w = (sum_w + 2. * PAD).max(header.width() + 2. * PAD).max(avail_w);
    let metrics = MetricsStrip::new(&chart.metrics, (total_w - 2. * PAD).max(200.), m);
    let mut out = Out::default();
    let y = paint_concat_preamble(header, metrics.as_ref(), shared_legend, &mut out);
    let extra = ((total_w - 2. * PAD - sum_w) / panels.len().max(1) as f32).max(0.);
    let draw_own_legend = shared_legend.is_none();
    let mut x = PAD;
    let mut max_bottom = y;
    for (i, panel) in panels.iter().enumerate() {
        let plot_left = panel.left - PAD;
        let plot_w = panel.plot_w + extra;
        let b = panel.paint(x, y, plot_left, plot_w, true, draw_own_legend, &mut out, m);
        max_bottom = max_bottom.max(b);
        x += col_widths[i] + extra + H_GAP;
    }
    VectorScene::new(total_w.ceil(), (max_bottom + PAD).ceil()).contain().shapes(out.shapes)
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
    let base = baseline_color();
    let line = |out: &mut Out, a: (f32, f32), b: (f32, f32)| {
        out.push(VectorPath::new(a).line_to(b).stroke(base.clone(), 1.));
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

/// How a legend shows one entry: a rounded square, a (possibly dashed) line, or a shape dot.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SwatchKind {
    Square,
    Line { dash: Option<(f32, f32)>, shape: Option<PointShape> },
    Dot(PointShape),
}

fn primary_swatch(layers: &[Prepared]) -> (bool, bool) {
    let colored = layers
        .iter()
        .find(|p| {
            p.layer.enc.data(Ch::Color).is_some() || p.layer.enc.data(Ch::StrokeDash).is_some()
        })
        .or_else(|| layers.first());
    match colored.map(|p| &p.layer.mark.kind) {
        Some(MarkKind::Line | MarkKind::Rule) => (true, false),
        Some(MarkKind::Point | MarkKind::Circle | MarkKind::Square) => (false, true),
        _ => (false, false),
    }
}

struct LegendItem {
    color: Color,
    label: String,
    width: f32,
    x: f32,
    row: usize,
    swatch: SwatchKind,
}

struct Legend {
    title: Option<(String, f32)>,
    items: Vec<LegendItem>,
    /// A quantitative color's ramp instead of items, and the labels at its
    /// ends with both labels' widths.
    ramp: Ramp,
    ends: (String, f32, String, f32),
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
const LINE_SWATCH: f32 = 18.;
const ROW: f32 = 20.;
const GRADIENT_W: f32 = 120.;

impl Legend {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal builder combining color, strokeDash, and shape legend channels"
    )]
    fn build(
        layers: &[Prepared],
        color_def: Option<&Def>,
        color: &ColorScale,
        dash_def: Option<&Def>,
        dash: &DashScale,
        shape_def: Option<&Def>,
        shape: &ShapeScale,
        width: f32,
        m: &mut dyn super::Measure,
    ) -> Option<Legend> {
        let (is_line, is_dot) = primary_swatch(layers);
        let color_on = color_def.is_some_and(|d| !d.legend.off);
        let dash_on = dash_def.is_some_and(|d| !d.legend.off);
        let shape_on = shape_def.is_some_and(|d| !d.legend.off);
        let same_field = |a: Option<&Def>, b: Option<&Def>| -> bool {
            match (a.and_then(|d| d.field.as_deref()), b.and_then(|d| d.field.as_deref())) {
                (Some(fa), Some(fb)) => fa == fb,
                _ => false,
            }
        };
        let dash_same = same_field(color_def, dash_def);
        let shape_same = same_field(color_def, shape_def);

        // Title: from color def if color drives the legend, else dash/shape.
        let title_def = if color_on {
            color_def
        } else if dash_on {
            dash_def
        } else if shape_on {
            shape_def
        } else {
            None
        };
        let title = title_def
            .and_then(|def| match &def.legend.title {
                super::spec::Title::Off => None,
                super::spec::Title::Text(t) => Some(t.clone()),
                super::spec::Title::Default => def.title(),
            })
            .map(|t| t.chars().take(80).collect::<String>())
            .filter(|t| !t.trim().is_empty());

        let mut entries: Vec<(Color, String, SwatchKind)> = Vec::new();
        let mut ramp = Ramp::None;
        let mut ends = (String::new(), String::new());

        if color_on && let Some(def) = color_def {
            match color {
                ColorScale::Categorical { domain, colors } => {
                    let mut cat: Vec<(Color, String, SwatchKind)> =
                        Vec::with_capacity(domain.len().min(SERIES.len() + 24));
                    let make_swatch = |d: &Datum| {
                        let d_pat =
                            if dash_same { dash.of(d).and_then(StrokeDash::pattern) } else { None };
                        let pt_shape = if shape_same { shape.of(d) } else { None };
                        if is_line {
                            SwatchKind::Line { dash: d_pat, shape: pt_shape }
                        } else if is_dot {
                            SwatchKind::Dot(pt_shape.unwrap_or(PointShape::Circle))
                        } else {
                            SwatchKind::Square
                        }
                    };
                    for (d, c) in domain.iter().zip(colors).take(SERIES.len()) {
                        cat.push((
                            c.clone(),
                            clip_chars(&encode::text_of(def, d), 60),
                            make_swatch(d),
                        ));
                    }
                    if domain.len() > SERIES.len() && def.scale.range.is_none() {
                        cat.push((
                            token(OTHER),
                            format!("{} more", domain.len() - SERIES.len()),
                            if is_line {
                                SwatchKind::Line { dash: None, shape: None }
                            } else if is_dot {
                                SwatchKind::Dot(PointShape::Circle)
                            } else {
                                SwatchKind::Square
                            },
                        ));
                    } else if domain.len() > SERIES.len() {
                        for (d, c) in domain.iter().zip(colors).skip(SERIES.len()).take(24) {
                            cat.push((
                                c.clone(),
                                clip_chars(&encode::text_of(def, d), 60),
                                make_swatch(d),
                            ));
                        }
                    }
                    if cat.len() >= 2 {
                        entries.extend(cat);
                    }
                }
                ColorScale::Sequential { lo, hi, ends: c_ends } => {
                    ends = (
                        encode::text_of(def, &Datum::Num(*lo)),
                        encode::text_of(def, &Datum::Num(*hi)),
                    );
                    ramp = Ramp::Colors(*c_ends);
                }
                ColorScale::None => {}
            }
        }

        // Append separate strokeDash entries when dash encodes a different field
        // from color (like region solid vs dashed alongside era colors).
        if dash_on
            && (!dash_same || entries.is_empty())
            && ramp == Ramp::None
            && let (Some(def), DashScale::Categorical { domain, dashes }) = (dash_def, dash)
            && domain.len() >= 2
        {
            for (d, pat) in domain.iter().zip(dashes).take(8) {
                entries.push((
                    token(LABEL),
                    clip_chars(&encode::text_of(def, d), 60),
                    SwatchKind::Line { dash: pat.pattern(), shape: None },
                ));
            }
        }

        // Append separate shape entries if shape encodes its own field.
        if shape_on
            && (!shape_same || entries.is_empty())
            && ramp == Ramp::None
            && let (Some(def), ShapeScale::Categorical { domain, shapes }) = (shape_def, shape)
            && domain.len() >= 2
        {
            for (d, sh) in domain.iter().zip(shapes).take(8) {
                entries.push((
                    token(LABEL),
                    clip_chars(&encode::text_of(def, d), 60),
                    SwatchKind::Dot(*sh),
                ));
            }
        }

        if entries.is_empty() && ramp == Ramp::None {
            return None;
        }

        let mut texts: Vec<String> = Vec::with_capacity(entries.len() + 3);
        texts.extend(title.iter().cloned());
        texts.extend(entries.iter().map(|(_, t, _)| t.clone()));
        texts.push(ends.0.clone());
        texts.push(ends.1.clone());
        let widths = measure_all(m, &texts, TICK_SIZE);
        let mut widths = widths.into_iter();
        let title = title.map(|t| {
            let w = widths.next().unwrap_or(0.);
            (t, w)
        });
        let mut x = title.as_ref().map_or(0., |(_, w)| w + 12.);
        let mut row = 0;
        let mut items = Vec::with_capacity(entries.len());
        for (c, text, swatch) in entries {
            let w = widths.next().unwrap_or(0.);
            let sw = match swatch {
                SwatchKind::Line { .. } => LINE_SWATCH,
                SwatchKind::Square | SwatchKind::Dot(_) => SWATCH,
            };
            let item = sw + 6. + w;
            if x > 0. && x + item > width {
                row += 1;
                x = 0.;
            }
            items.push(LegendItem { color: c, label: text, width: w, x, row, swatch });
            x += item + 16.;
        }
        let lo_w = widths.next().unwrap_or(0.);
        let hi_w = widths.next().unwrap_or(0.);
        Some(Legend {
            title,
            items,
            ramp,
            ends: (ends.0, lo_w, ends.1, hi_w),
            height: (row + 1) as f32 * ROW,
        })
    }

    fn same_items(&self, other: &Legend) -> bool {
        if self.ramp != Ramp::None || other.ramp != Ramp::None {
            return false;
        }
        self.items.len() == other.items.len()
            && self.items.iter().zip(&other.items).all(|(a, b)| {
                a.label == b.label && a.swatch == b.swatch && same_color(&a.color, &b.color)
            })
    }

    fn max_width(&self) -> f32 {
        let title_w = self.title.as_ref().map_or(0., |(_, w)| *w);
        if self.ramp != Ramp::None {
            let prefix = if title_w > 0. { title_w + 12. } else { 0. };
            return prefix + self.ends.1 + 8. + GRADIENT_W + 8. + self.ends.3;
        }
        self.items
            .iter()
            .map(|it| {
                let sw = match it.swatch {
                    SwatchKind::Line { .. } => LINE_SWATCH,
                    _ => SWATCH,
                };
                it.x + sw + 6. + it.width
            })
            .fold(title_w, f32::max)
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
        for item in &self.items {
            let x = x0 + item.x;
            let y = y0 + item.row as f32 * ROW + ROW / 2.;
            let sw = match item.swatch {
                SwatchKind::Line { dash, shape } => {
                    let mut line = VectorPath::new((x, y))
                        .line_to((x + LINE_SWATCH, y))
                        .stroke(item.color.clone(), 2.25);
                    if let Some((d, g)) = dash {
                        // Preserve each category's own dash pattern, scaling down
                        // only very long cycles so the swatch still shows a gap.
                        let cycle = d + g;
                        let scale =
                            if cycle > LINE_SWATCH - 2. { (LINE_SWATCH - 2.) / cycle } else { 1. };
                        line = line.dashed((d * scale).max(1.5), (g * scale).max(1.5));
                    }
                    out.push(line);
                    if let Some(sh) = shape {
                        marks::draw_marker(
                            sh,
                            (x + LINE_SWATCH / 2., y),
                            3.2,
                            item.color.clone(),
                            true,
                            0.,
                            out,
                        );
                    }
                    LINE_SWATCH
                }
                SwatchKind::Dot(sh) => {
                    marks::draw_marker(
                        sh,
                        (x + SWATCH / 2., y),
                        4.2,
                        item.color.clone(),
                        true,
                        0.,
                        out,
                    );
                    SWATCH
                }
                SwatchKind::Square => {
                    out.push(
                        VectorRect::new(x, y - SWATCH / 2., SWATCH, SWATCH)
                            .radius(2.5)
                            .fill(item.color.clone()),
                    );
                    SWATCH
                }
            };
            out.push(text(x + sw + 6., y, &item.label));
        }
    }
}

fn same_color(a: &Color, b: &Color) -> bool {
    match (a, b) {
        (Color::Token(x), Color::Token(y)) => x == y,
        (Color::Rgba(x), Color::Rgba(y)) => x == y,
        (Color::Faded((tx, ax)), Color::Faded((ty, ay))) => {
            tx == ty && ax.to_bits() == ay.to_bits()
        }
        _ => false,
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
    chart: &Chart,
    target_width: Option<f32>,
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
    let opacity = opacity_scale(layers);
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
    let max_w = target_width.unwrap_or_else(|| (side + 2. * PAD).max(380.));
    let header = Header::main(chart, max_w - 2. * PAD, m);
    let legend = Legend::build(
        layers,
        color_def.as_ref(),
        &color,
        None,
        &DashScale::None,
        None,
        &ShapeScale::None,
        max_w - 2. * PAD,
        m,
    );
    let legend_w = legend.as_ref().map_or(0., Legend::max_width);
    let mut total_w = (side + 2. * PAD).max(legend_w + 2. * PAD).max(header.width() + 2. * PAD);
    if !chart.metrics.is_empty() {
        total_w = total_w.max(200. + 2. * PAD);
    }
    let metrics = MetricsStrip::new(&chart.metrics, (total_w - 2. * PAD).max(200.), m);
    let mut top = PAD;
    let header_y = top;
    if header.height() > 0. {
        top += header.height() + 12.;
    }
    let metrics_y = top;
    if let Some(strip) = &metrics {
        top += strip.height + 14.;
    }
    let legend_y = top;
    if let Some(l) = &legend {
        top += l.height + 12.;
    }
    let plot = Rect { x: (total_w - side) / 2., y: top, w: side, h: side };
    let frame = Frame {
        plot,
        x: Pos::None,
        y: Pos::None,
        x_offset: Vec::new(),
        y_offset: Vec::new(),
        color,
        dash: DashScale::None,
        stroke_width: WidthScale::None,
        opacity,
        shape: ShapeScale::None,
        size: None,
        bar_max: marks::BAR_MAX,
    };
    let mut out = Out::default();
    for p in layers.iter() {
        marks::draw(p, &frame, &mut out);
    }
    if let Some(strip) = &metrics {
        strip.draw(&mut out, PAD, metrics_y);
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
