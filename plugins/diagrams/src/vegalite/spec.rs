//! The spec: what of Vega-Lite's JSON is read, into layers of a mark, its
//! encoding and its rows. Whatever changes what the chart means and isn't
//! read (facets, nested concatenation, some transforms and marks, data from a
//! URL) is an error naming it, so the block shows its source; styling
//! that isn't read (`config`, `params`, axis colors…) is left out and the
//! look stays ours.

use std::collections::BTreeMap;

use hal_sdk::{Color, json::Value};

use super::data::{self, Bin, Datum, Op, Row, TimeUnit};
use super::scale::Kind;
use crate::diagram::css_color;

/// Layers drawn together, at most.
const MAX_LAYERS: usize = 16;
/// Views read (layers with or without marks), at most.
const MAX_NODES: usize = 64;

/// The whole chart.
#[derive(Debug)]
pub struct Chart {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub width: Size,
    pub height: Size,
    pub metrics: Vec<Metric>,
    pub layers: Vec<Layer>,
    pub concat: Option<(ConcatDir, Vec<Chart>)>,
}

/// Direction of a multi-panel chart (`vconcat` / `hconcat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcatDir {
    Vertical,
    Horizontal,
}

/// A top-of-chart KPI summary card (optional `"metrics"` array).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metric {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Size {
    /// Ours to pick (fits the message).
    Auto,
    Px(f32),
    /// Each band `step` px.
    Step(f32),
}

/// One mark over its rows.
#[derive(Debug)]
pub struct Layer {
    pub mark: Mark,
    pub enc: Encoding,
    pub rows: Vec<Row>,
}

/// An encoding channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ch {
    X,
    Y,
    X2,
    Y2,
    Color,
    Theta,
    Size,
    Text,
    XOffset,
    YOffset,
    Detail,
    Order,
    Href,
    Opacity,
    StrokeDash,
    StrokeWidth,
    Shape,
}

impl Ch {
    pub const ALL: [Ch; 17] = [
        Ch::X,
        Ch::Y,
        Ch::X2,
        Ch::Y2,
        Ch::Color,
        Ch::Theta,
        Ch::Size,
        Ch::Text,
        Ch::XOffset,
        Ch::YOffset,
        Ch::Detail,
        Ch::Order,
        Ch::Href,
        Ch::Opacity,
        Ch::StrokeDash,
        Ch::StrokeWidth,
        Ch::Shape,
    ];

    pub fn ix(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Quantitative,
    Nominal,
    Ordinal,
    Temporal,
}

impl Ty {
    pub fn discrete(self) -> bool {
        matches!(self, Ty::Nominal | Ty::Ordinal)
    }
}

/// A title as specs give it: left to us, turned off (`null`), or set.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Title {
    #[default]
    Default,
    Off,
    Text(String),
}

#[derive(Clone, Debug, Default)]
pub struct Axis {
    pub off: bool,
    pub title: Title,
    pub format: Option<String>,
    pub labels: bool,
    pub grid: Option<bool>,
    pub tick_count: Option<usize>,
    pub values: Option<Vec<Datum>>,
}

#[derive(Clone, Debug, Default)]
pub struct Legend {
    pub off: bool,
    pub title: Title,
}

#[derive(Clone, Debug, Default)]
pub struct ScaleDef {
    pub kind: Option<Kind>,
    pub domain: Option<Vec<Datum>>,
    pub range: Option<Vec<Value>>,
    pub zero: Option<bool>,
    pub nice: Option<bool>,
    pub reverse: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Sort {
    /// Ascending, as Vega-Lite does for categories.
    #[default]
    Default,
    /// `null`: in the data's order.
    Data,
    Ascending,
    Descending,
    List(Vec<Datum>),
    /// By another channel's values (`-y`): summed, or `op`.
    ByChannel {
        ch: Ch,
        op: Op,
        desc: bool,
    },
    ByField {
        field: String,
        op: Op,
        desc: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stack {
    Zero,
    Normalize,
    Center,
    Off,
}

/// One channel's definition.
#[derive(Clone, Debug)]
pub struct Def {
    pub field: Option<String>,
    pub ty: Ty,
    pub aggregate: Option<Op>,
    pub unit: Option<TimeUnit>,
    pub bin: Option<Bin>,
    pub title: Title,
    pub format: Option<String>,
    pub axis: Axis,
    pub legend: Legend,
    pub scale: ScaleDef,
    pub sort: Sort,
    pub stack: Option<Stack>,
    /// A constant (`value`): a color, a size, px for x/y.
    pub value: Option<Value>,
    /// A constant in data units (`datum`).
    pub datum: Option<Datum>,
    /// No `type` given: it's guessed from the data.
    pub inferred: bool,
    /// A `condition` with a `test`: the constant used where it holds.
    pub condition: Option<(data::Predicate, Value)>,
}

impl Def {
    /// Whether it reads the data (a field, or a count).
    pub fn is_data(&self) -> bool {
        self.field.is_some() || self.aggregate == Some(Op::Count)
    }

    /// The title Vega-Lite gives it: "Sum of sales", "date (month)".
    pub fn default_title(&self) -> String {
        let field = self.field.as_deref().unwrap_or("").replace("\\.", ".");
        let base = match (self.aggregate, self.field.is_some()) {
            (Some(Op::Count), false) => "Count of Records".to_owned(),
            (Some(op), _) => format!("{} {field}", op.title()),
            (None, _) => field,
        };
        if self.bin.is_some() {
            return format!("{base} (binned)");
        }
        match self.unit {
            Some(unit) => format!("{base} ({})", unit_name(unit)),
            None => base,
        }
    }

    /// The field's title (for tooltips and legends): its own, or the
    /// default; None when it's `null`.
    pub fn title(&self) -> Option<String> {
        match &self.title {
            Title::Text(t) => Some(t.clone()),
            Title::Off => None,
            Title::Default => Some(self.default_title()),
        }
    }

    /// The axis's title: the axis's own (`axis.title: null` hides it),
    /// else the field's.
    pub fn axis_title(&self) -> Option<String> {
        match &self.axis.title {
            Title::Text(t) => Some(t.clone()),
            Title::Off => None,
            Title::Default => self.title(),
        }
    }
}

fn unit_name(unit: TimeUnit) -> String {
    let parts = [
        (TimeUnit::YEAR, "year"),
        (TimeUnit::QUARTER, "quarter"),
        (TimeUnit::MONTH, "month"),
        (TimeUnit::WEEK, "week"),
        (TimeUnit::DATE, "date"),
        (TimeUnit::DAY, "day"),
        (TimeUnit::HOURS, "hours"),
        (TimeUnit::MINUTES, "minutes"),
        (TimeUnit::SECONDS, "seconds"),
    ];
    parts
        .iter()
        .filter(|(bit, _)| unit.has(*bit))
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join("-")
}

/// The `tooltip` channel.
#[derive(Clone, Debug, Default)]
pub enum Tooltip {
    /// The encoded fields (ours: Vega-Lite shows none).
    #[default]
    Default,
    Off,
    Defs(Vec<Def>),
}

#[derive(Clone, Debug, Default)]
pub struct Encoding {
    pub defs: BTreeMap<Ch, Def>,
    /// More `detail` fields after the first, folded into one key.
    pub more_detail: Vec<Def>,
    pub tooltip: Tooltip,
}

impl Encoding {
    pub fn get(&self, ch: Ch) -> Option<&Def> {
        self.defs.get(&ch)
    }

    /// The channel's field definition, if it reads the data.
    pub fn data(&self, ch: Ch) -> Option<&Def> {
        self.defs.get(&ch).filter(|d| d.is_data())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Bar,
    Line,
    Area,
    Point,
    Circle,
    Square,
    Arc,
    Rule,
    Text,
    Tick,
    Rect,
}

impl MarkKind {
    fn parse(name: &str) -> Result<MarkKind, String> {
        Ok(match name {
            "bar" => MarkKind::Bar,
            "line" | "trail" => MarkKind::Line,
            "area" => MarkKind::Area,
            "point" => MarkKind::Point,
            "circle" => MarkKind::Circle,
            "square" => MarkKind::Square,
            "arc" => MarkKind::Arc,
            "rule" => MarkKind::Rule,
            "text" => MarkKind::Text,
            "tick" => MarkKind::Tick,
            "rect" => MarkKind::Rect,
            "boxplot" | "errorbar" | "errorband" => return Err(format!("`{name}` marks")),
            "geoshape" => return Err("maps (`geoshape`)".into()),
            "image" => return Err("`image` marks".into()),
            other => return Err(format!("the mark `{other}`")),
        })
    }

    /// Marks that stack by default.
    pub fn stacks(self) -> bool {
        matches!(self, MarkKind::Bar | MarkKind::Area | MarkKind::Arc)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    Linear,
    Monotone,
    Step,
    StepBefore,
    StepAfter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Baseline {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orient {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub kind: MarkKind,
    pub color: Option<Color>,
    pub opacity: Option<f32>,
    /// Points on a line or area.
    pub point: bool,
    pub interpolate: Interp,
    pub inner_radius: Option<f32>,
    pub outer_radius: Option<f32>,
    pub dash: Option<(f32, f32)>,
    pub stroke_width: Option<f32>,
    /// A point's area, a bar's or tick's thickness, a text's size.
    pub size: Option<f32>,
    pub filled: Option<bool>,
    pub tooltip: Option<bool>,
    pub thickness: Option<f32>,
    pub dx: f32,
    pub dy: f32,
    pub font_size: Option<f32>,
    pub bold: bool,
    pub align: Option<Align>,
    pub baseline: Option<Baseline>,
    pub text: Option<String>,
    /// Where text sits from a pie's centre.
    pub radius: Option<f32>,
    /// A bar's width: px, or a fraction of its band.
    pub width: Option<f32>,
    pub width_band: Option<f32>,
    pub orient: Option<Orient>,
}

impl Mark {
    fn new(kind: MarkKind) -> Mark {
        Mark {
            kind,
            color: None,
            opacity: None,
            point: false,
            interpolate: Interp::Linear,
            inner_radius: None,
            outer_radius: None,
            dash: None,
            stroke_width: None,
            size: None,
            filled: None,
            tooltip: None,
            thickness: None,
            dx: 0.,
            dy: 0.,
            font_size: None,
            bold: false,
            align: None,
            baseline: None,
            text: None,
            radius: None,
            width: None,
            width_band: None,
            orient: None,
        }
    }

    fn parse(v: &Value) -> Result<Mark, String> {
        if let Some(name) = v.as_str() {
            return MarkKind::parse(name).map(Mark::new);
        }
        let name = v.get("type").and_then(Value::as_str).ok_or("A mark has no `type`.")?;
        let mut m = Mark::new(MarkKind::parse(name)?);
        let num =
            |k: &str| v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n as f32);
        let color = |k: &str| v.get(k).and_then(Value::as_str).and_then(color_of);
        m.color = color("color").or_else(|| color("fill")).or_else(|| color("stroke"));
        m.opacity = num("opacity").or_else(|| num("fillOpacity")).map(|o| o.clamp(0., 1.));
        m.point = match v.get("point") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Object(_)) => true,
            _ => false,
        };
        m.interpolate = match v.get("interpolate").and_then(Value::as_str) {
            Some("monotone" | "basis" | "cardinal" | "catmull-rom" | "natural" | "bundle") => {
                Interp::Monotone
            }
            Some("step") => Interp::Step,
            Some("step-before") => Interp::StepBefore,
            Some("step-after") => Interp::StepAfter,
            _ => Interp::Linear,
        };
        m.inner_radius = num("innerRadius").map(|r| r.max(0.));
        m.outer_radius = num("outerRadius").or_else(|| num("radius2")).map(|r| r.max(0.));
        m.radius = num("radius").map(|r| r.max(0.));
        m.dash = dash_of(v.get("strokeDash"));
        m.stroke_width = num("strokeWidth").map(|w| w.clamp(0., 20.));
        m.size = num("size").map(|s| s.clamp(0., 10_000.));
        m.filled = v.get("filled").and_then(Value::as_bool);
        m.tooltip = match v.get("tooltip") {
            Some(Value::Bool(b)) => Some(*b),
            Some(Value::Null) => Some(false),
            Some(_) => Some(true),
            None => None,
        };
        m.thickness = num("thickness").map(|t| t.clamp(0.5, 50.));
        m.dx = num("dx").unwrap_or(0.).clamp(-500., 500.);
        m.dy = num("dy").unwrap_or(0.).clamp(-500., 500.);
        m.font_size = num("fontSize").map(|s| s.clamp(4., 72.));
        m.bold = match v.get("fontWeight") {
            Some(Value::String(w)) => w == "bold" || w == "bolder",
            Some(Value::Number(n)) => *n >= 600.,
            _ => false,
        };
        m.align = match v.get("align").and_then(Value::as_str) {
            Some("left") => Some(Align::Left),
            Some("center") => Some(Align::Center),
            Some("right") => Some(Align::Right),
            _ => None,
        };
        m.baseline = match v.get("baseline").and_then(Value::as_str) {
            Some("top" | "line-top") => Some(Baseline::Top),
            Some("middle") => Some(Baseline::Middle),
            Some("bottom" | "alphabetic" | "line-bottom") => Some(Baseline::Bottom),
            _ => None,
        };
        m.text = v.get("text").map(|t| match t {
            Value::Array(lines) => {
                lines.iter().map(|l| Datum::from_json(l).text()).collect::<Vec<_>>().join("\n")
            }
            other => Datum::from_json(other).text(),
        });
        match v.get("width") {
            Some(Value::Number(n)) if n.is_finite() => m.width = Some((*n as f32).clamp(0.5, 500.)),
            Some(Value::Object(o)) => {
                m.width_band =
                    o.get("band").and_then(Value::as_f64).map(|b| (b as f32).clamp(0.01, 1.));
            }
            _ => {}
        }
        m.orient = match v.get("orient").and_then(Value::as_str) {
            Some("horizontal") => Some(Orient::Horizontal),
            Some("vertical") => Some(Orient::Vertical),
            _ => None,
        };
        Ok(m)
    }
}

/// A color a spec names: CSS, or one of the names Vega's examples use.
pub fn color_of(text: &str) -> Option<Color> {
    css_color(text).or_else(|| {
        let named = match text.trim().to_ascii_lowercase().as_str() {
            "steelblue" => 0x4682b4,
            "tomato" => 0xff6347,
            "firebrick" => 0xb22222,
            "crimson" => 0xdc143c,
            "darkred" => 0x8b0000,
            "maroon" => 0x800000,
            "salmon" => 0xfa8072,
            "coral" => 0xff7f50,
            "darkorange" => 0xff8c00,
            "gold" => 0xffd700,
            "goldenrod" => 0xdaa520,
            "olive" => 0x808000,
            "lime" => 0x00ff00,
            "seagreen" => 0x2e8b57,
            "forestgreen" => 0x228b22,
            "darkgreen" => 0x006400,
            "lightgreen" => 0x90ee90,
            "teal" => 0x008080,
            "cyan" | "aqua" => 0x00ffff,
            "turquoise" => 0x40e0d0,
            "skyblue" => 0x87ceeb,
            "lightblue" => 0xadd8e6,
            "royalblue" => 0x4169e1,
            "dodgerblue" => 0x1e90ff,
            "navy" => 0x000080,
            "darkblue" => 0x00008b,
            "indigo" => 0x4b0082,
            "violet" => 0xee82ee,
            "magenta" | "fuchsia" => 0xff00ff,
            "hotpink" => 0xff69b4,
            "brown" => 0xa52a2a,
            "chocolate" => 0xd2691e,
            "tan" => 0xd2b48c,
            "silver" => 0xc0c0c0,
            "slategray" | "slategrey" => 0x708090,
            "dimgray" | "dimgrey" => 0x696969,
            _ => return None,
        };
        Some(Color::Rgba(named << 8 | 0xff))
    })
}

pub fn dash_of(v: Option<&Value>) -> Option<(f32, f32)> {
    let list = v?.as_array()?;
    let n = |i: usize| list.get(i).and_then(Value::as_f64).map(|n| (n as f32).clamp(0., 100.));
    let dash = n(0)?;
    let gap = n(1).unwrap_or(dash);
    (dash > 0. && gap > 0.).then_some((dash, gap))
}

// ---- Parsing ---------------------------------------------------------------------------

/// At most this many child charts in `vconcat` / `hconcat`.
const MAX_CONCAT: usize = 8;

/// The chart a spec describes, or what of it isn't drawn.
pub fn parse(source: &str) -> Result<Chart, String> {
    let spec = Value::parse(source).ok_or("The spec isn't valid JSON.")?;
    if spec.as_object().is_none() {
        return Err("The spec isn't a JSON object.".into());
    }
    let datasets = spec.get("datasets").and_then(Value::as_object);
    parse_chart(&spec, datasets, &[], 0)
}

fn parse_title(spec: &Value) -> (Option<String>, Option<String>) {
    match spec.get("title") {
        Some(Value::String(t)) => (Some(t.clone()), None),
        Some(Value::Array(lines)) => {
            (Some(lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")), None)
        }
        Some(t @ Value::Object(_)) => (
            t.get("text").map(|v| match v {
                Value::Array(lines) => {
                    lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")
                }
                other => Datum::from_json(other).text(),
            }),
            t.get("subtitle").map(|v| match v {
                Value::Array(lines) => {
                    lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")
                }
                other => Datum::from_json(other).text(),
            }),
        ),
        _ => (None, None),
    }
}

fn parse_size(spec: &Value, key: &str) -> Size {
    match spec.get(key) {
        Some(Value::Number(n)) if n.is_finite() => Size::Px((*n as f32).clamp(20., 4000.)),
        Some(Value::Object(o)) => o
            .get("step")
            .and_then(Value::as_f64)
            .map_or(Size::Auto, |s| Size::Step((s as f32).clamp(2., 200.))),
        _ => Size::Auto,
    }
}

fn parse_metrics(spec: &Value) -> Vec<Metric> {
    let Some(list) = spec.get("metrics").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .take(8)
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.trim().to_owned();
            let value = match item.get("value")? {
                Value::String(s) => s.trim().to_owned(),
                other => Datum::from_json(other).text(),
            };
            if label.is_empty() && value.is_empty() {
                return None;
            }
            let detail = item
                .get("detail")
                .or_else(|| item.get("subtitle"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            Some(Metric { label, value, detail })
        })
        .collect()
}

fn parse_chart(
    spec: &Value,
    datasets: Option<&BTreeMap<String, Value>>,
    parent_rows: &[Row],
    concat_depth: usize,
) -> Result<Chart, String> {
    for (key, what) in [
        ("facet", "small multiples (`facet`)"),
        ("repeat", "`repeat`"),
        ("concat", "`concat`"),
        ("projection", "maps (`projection`)"),
    ] {
        if spec.get(key).is_some() {
            return Err(what.into());
        }
    }
    let (title, subtitle) = parse_title(spec);
    let width = parse_size(spec, "width");
    let height = parse_size(spec, "height");
    let metrics = if concat_depth == 0 { parse_metrics(spec) } else { Vec::new() };

    if spec.get("vconcat").is_some() && spec.get("hconcat").is_some() {
        return Err("both `vconcat` and `hconcat` in one view".into());
    }
    let concat_spec = spec
        .get("vconcat")
        .map(|v| (ConcatDir::Vertical, v))
        .or_else(|| spec.get("hconcat").map(|v| (ConcatDir::Horizontal, v)));
    if let Some((dir, list_val)) = concat_spec {
        if concat_depth > 0 {
            return Err("nested `vconcat`/`hconcat`".into());
        }
        let list = list_val.as_array().ok_or("`vconcat`/`hconcat` isn't a list.")?;
        if list.is_empty() {
            return Err("There's no chart to draw.".into());
        }
        if list.len() > MAX_CONCAT {
            return Err(format!("The chart has more than {MAX_CONCAT} panels."));
        }
        // Inherit top-level data & transforms into each panel.
        let mut dummy = Vec::new();
        let ctx = Ctx { datasets, layers: &mut dummy, nodes: 0 };
        let own;
        let base_rows = match spec.get("data") {
            Some(data) => {
                own = ctx.data(data)?;
                &own[..]
            }
            None => parent_rows,
        };
        let transformed;
        let base_rows = match spec.get("transform").and_then(Value::as_array) {
            Some(t) => {
                transformed = data::transform(base_rows.to_vec(), t)?;
                &transformed[..]
            }
            None => base_rows,
        };
        let mut children = Vec::with_capacity(list.len());
        for child in list {
            children.push(parse_chart(child, datasets, base_rows, concat_depth + 1)?);
        }
        return Ok(Chart {
            title,
            subtitle,
            width,
            height,
            metrics,
            layers: Vec::new(),
            concat: Some((dir, children)),
        });
    }

    let mut layers = Vec::new();
    let mut ctx = Ctx { datasets, layers: &mut layers, nodes: 0 };
    ctx.unit(spec, parent_rows, &Encoding::default(), 0)?;
    if layers.is_empty() {
        return Err("There's no mark to draw.".into());
    }
    Ok(Chart { title, subtitle, width, height, metrics, layers, concat: None })
}

struct Ctx<'a> {
    datasets: Option<&'a BTreeMap<String, Value>>,
    layers: &'a mut Vec<Layer>,
    /// Views and layers read so far, marks or not: each copies its rows.
    nodes: usize,
}

impl Ctx<'_> {
    /// A unit or layer spec, with what it inherits.
    fn unit(
        &mut self,
        v: &Value,
        rows: &[Row],
        enc: &Encoding,
        depth: usize,
    ) -> Result<(), String> {
        if depth > 4 {
            return Err("Layers are nested too deep.".into());
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(format!("The spec has more than {MAX_NODES} views and layers."));
        }
        if let Some(resolve) = v.get("resolve").and_then(|r| r.get("scale")) {
            for ch in ["x", "y"] {
                if resolve.get(ch).and_then(Value::as_str) == Some("independent") {
                    return Err(format!("independent {ch} scales (two axes)"));
                }
            }
        }
        let own;
        let rows = match v.get("data") {
            Some(data) => {
                own = self.data(data)?;
                &own[..]
            }
            None => rows,
        };
        let transformed;
        let rows = match v.get("transform").and_then(Value::as_array) {
            Some(list) => {
                transformed = data::transform(rows.to_vec(), list)?;
                &transformed[..]
            }
            None => rows,
        };
        let enc = match v.get("encoding") {
            Some(e) => merge(enc, &parse_encoding(e)?),
            None => enc.clone(),
        };
        if let Some(layer) = v.get("layer") {
            let list = layer.as_array().ok_or("`layer` isn't a list.")?;
            for child in list {
                self.unit(child, rows, &enc, depth + 1)?;
            }
            return Ok(());
        }
        let mark = Mark::parse(v.get("mark").ok_or("A view has no `mark` or `layer`.")?)?;
        if self.layers.len() >= MAX_LAYERS {
            return Err(format!("The chart has more than {MAX_LAYERS} layers."));
        }
        let mut enc = enc;
        infer_types(&mut enc, rows);
        self.layers.push(Layer { mark, enc, rows: rows.to_vec() });
        Ok(())
    }

    fn data(&self, data: &Value) -> Result<Vec<Row>, String> {
        if let Some(values) = data.get("values") {
            return match values {
                Value::Array(list) => data::rows_of(list),
                Value::String(_) => Err("inline data as text (`values` with a `format`)".into()),
                _ => Err("`data.values` isn't a list.".into()),
            };
        }
        if let Some(name) = data.get("name").and_then(Value::as_str) {
            let values = self
                .datasets
                .and_then(|d| d.get(name))
                .and_then(Value::as_array)
                .ok_or_else(|| format!("The dataset `{name}` isn't inline in `datasets`."))?;
            return data::rows_of(values);
        }
        if data.get("url").is_some() {
            return Err("Data from a URL isn't drawn: only inline `data.values` is.".into());
        }
        if data.get("sequence").is_some() {
            return Err("generated data (`sequence`)".into());
        }
        Err("The data isn't inline `values`.".into())
    }
}

/// A child's encoding over its parent's: channel by channel.
fn merge(parent: &Encoding, child: &Encoding) -> Encoding {
    let mut out = parent.clone();
    for (ch, def) in &child.defs {
        out.defs.insert(*ch, def.clone());
    }
    if child.defs.contains_key(&Ch::Detail) {
        out.more_detail.clone_from(&child.more_detail);
    }
    if !matches!(child.tooltip, Tooltip::Default) {
        out.tooltip = child.tooltip.clone();
    }
    out
}

fn parse_encoding(v: &Value) -> Result<Encoding, String> {
    let obj = v.as_object().ok_or("`encoding` isn't an object.")?;
    let mut enc = Encoding::default();
    for (key, def) in obj {
        let ch = match key.as_str() {
            "x" => Ch::X,
            "y" => Ch::Y,
            "x2" => Ch::X2,
            "y2" => Ch::Y2,
            "color" | "fill" | "stroke" => Ch::Color,
            "theta" => Ch::Theta,
            "size" => Ch::Size,
            "text" => Ch::Text,
            "xOffset" => Ch::XOffset,
            "yOffset" => Ch::YOffset,
            "detail" => Ch::Detail,
            "order" => Ch::Order,
            "href" => Ch::Href,
            "opacity" | "fillOpacity" | "strokeOpacity" => Ch::Opacity,
            "strokeDash" => Ch::StrokeDash,
            "strokeWidth" => Ch::StrokeWidth,
            "shape" => Ch::Shape,
            "tooltip" => {
                enc.tooltip = match def {
                    Value::Null | Value::Bool(false) => Tooltip::Off,
                    Value::Array(list) => Tooltip::Defs(
                        list.iter().take(20).map(parse_def).collect::<Result<_, _>>()?,
                    ),
                    Value::Object(_) if def.get("field").is_some() => {
                        Tooltip::Defs(vec![parse_def(def)?])
                    }
                    _ => Tooltip::Default,
                };
                continue;
            }
            "row" | "column" | "facet" => return Err(format!("small multiples (`{key}`)")),
            "radius" | "radius2" | "theta2" => return Err(format!("the `{key}` channel")),
            "latitude" | "longitude" | "latitude2" | "longitude2" => {
                return Err("maps (`latitude`/`longitude`)".into());
            }
            "url" => return Err("`image` marks".into()),
            "key" | "description" | "angle" => continue,
            other => return Err(format!("the `{other}` channel")),
        };
        if ch == Ch::Detail
            && let Value::Array(list) = def
        {
            let mut defs = list.iter().take(8).map(parse_def);
            if let Some(first) = defs.next() {
                enc.defs.insert(ch, first?);
            }
            enc.more_detail = defs.collect::<Result<_, _>>()?;
            continue;
        }
        if ch == Ch::Order && def.is_null() {
            continue;
        }
        enc.defs.insert(ch, parse_def(def)?);
    }
    Ok(enc)
}

fn title_of(v: Option<&Value>) -> Title {
    match v {
        None => Title::Default,
        Some(Value::Null) | Some(Value::Bool(false)) => Title::Off,
        Some(Value::Array(lines)) => Title::Text(
            lines.iter().map(|l| Datum::from_json(l).text()).collect::<Vec<_>>().join(" "),
        ),
        Some(other) => Title::Text(Datum::from_json(other).text()),
    }
}

fn parse_def(v: &Value) -> Result<Def, String> {
    // A `condition` (on a selection) is left out: its `value` stands.
    let mut def = Def {
        field: None,
        ty: Ty::Nominal,
        aggregate: None,
        unit: None,
        bin: None,
        title: Title::Default,
        format: None,
        axis: Axis { labels: true, ..Axis::default() },
        legend: Legend::default(),
        scale: ScaleDef::default(),
        sort: Sort::Default,
        stack: None,
        value: None,
        datum: None,
        inferred: false,
        condition: None,
    };
    let Some(obj) = v.as_object() else {
        return Err("An encoding isn't an object.".into());
    };
    let mut typed = false;
    def.field = match obj.get("field") {
        Some(Value::String(f)) => Some(f.clone()),
        Some(Value::Object(f)) => {
            f.get("repeat").map_or(Ok(None), |_| Err("`repeat`".to_owned()))?
        }
        _ => None,
    };
    if let Some(agg) = obj.get("aggregate") {
        let name = agg.as_str().ok_or("`argmax`/`argmin` aggregates")?;
        def.aggregate = Some(Op::parse(name)?);
    }
    if let Some(unit) = obj.get("timeUnit") {
        let name = unit.as_str().or_else(|| unit.get("unit").and_then(Value::as_str)).unwrap_or("");
        def.unit = Some(TimeUnit::parse(name).ok_or_else(|| format!("the time unit `{name}`"))?);
    }
    match obj.get("bin") {
        Some(Value::Bool(true)) => def.bin = Some(Bin::default()),
        Some(Value::Object(b)) => {
            if b.contains_key("binned") {
                return Err("pre-binned data (`bin.binned`)".into());
            }
            def.bin = Some(Bin {
                maxbins: b.get("maxbins").and_then(Value::as_f64).unwrap_or(10.),
                step: b.get("step").and_then(Value::as_f64),
            });
        }
        Some(Value::String(s)) if s == "binned" => {
            return Err("pre-binned data (`bin: \"binned\"`)".into());
        }
        _ => {}
    }
    if let Some(ty) = obj.get("type").and_then(Value::as_str) {
        typed = true;
        def.ty = match ty {
            "quantitative" | "Q" | "q" => Ty::Quantitative,
            "nominal" | "N" | "n" => Ty::Nominal,
            "ordinal" | "O" | "o" => Ty::Ordinal,
            "temporal" | "T" | "t" => Ty::Temporal,
            other => return Err(format!("`{other}` fields")),
        };
    }
    if !typed {
        // Inferred from the data later; these settle it now.
        if def.aggregate.is_some() || def.bin.is_some() {
            def.ty = Ty::Quantitative;
            typed = true;
        } else if def.unit.is_some() {
            def.ty = Ty::Temporal;
            typed = true;
        }
    }
    def.title = title_of(obj.get("title"));
    def.format = obj.get("format").and_then(Value::as_str).map(str::to_owned);
    match obj.get("axis") {
        Some(Value::Null) | Some(Value::Bool(false)) => def.axis.off = true,
        Some(Value::Object(a)) => {
            def.axis.title = title_of(a.get("title"));
            def.axis.format = a.get("format").and_then(Value::as_str).map(str::to_owned);
            def.axis.labels = a.get("labels").and_then(Value::as_bool).unwrap_or(true);
            def.axis.grid = a.get("grid").and_then(Value::as_bool);
            def.axis.tick_count =
                a.get("tickCount").and_then(Value::as_f64).map(|n| n.clamp(1., 50.) as usize);
            def.axis.values = a
                .get("values")
                .and_then(Value::as_array)
                .map(|l| l.iter().take(100).map(Datum::from_json).collect());
        }
        _ => {}
    }
    match obj.get("legend") {
        Some(Value::Null) | Some(Value::Bool(false)) => def.legend.off = true,
        Some(Value::Object(l)) => def.legend.title = title_of(l.get("title")),
        _ => {}
    }
    if let Some(Value::Object(s)) = obj.get("scale") {
        def.scale.kind = match s.get("type").and_then(Value::as_str) {
            None | Some("linear" | "band" | "point" | "ordinal") => None,
            Some("log" | "symlog") => Some(Kind::Log),
            Some("sqrt") => Some(Kind::Pow(0.5)),
            Some("pow") => Some(Kind::Pow(
                s.get("exponent").and_then(Value::as_f64).unwrap_or(1.).clamp(0.01, 10.),
            )),
            Some("time" | "utc") => Some(Kind::Time),
            Some(other) => return Err(format!("`{other}` scales")),
        };
        def.scale.domain = s
            .get("domain")
            .and_then(Value::as_array)
            .map(|l| l.iter().take(1000).map(Datum::from_json).collect());
        def.scale.range =
            s.get("range").and_then(Value::as_array).map(|l| l.iter().take(64).cloned().collect());
        def.scale.zero = s.get("zero").and_then(Value::as_bool);
        def.scale.nice = s.get("nice").and_then(Value::as_bool);
        def.scale.reverse = s.get("reverse").and_then(Value::as_bool).unwrap_or(false);
    }
    def.sort = match obj.get("sort") {
        None => Sort::Default,
        Some(Value::Null) => Sort::Data,
        Some(Value::String(s)) => match s.as_str() {
            "ascending" => Sort::Ascending,
            "descending" => Sort::Descending,
            other => {
                let (desc, name) = match other.strip_prefix('-') {
                    Some(rest) => (true, rest),
                    None => (false, other),
                };
                let ch = channel_named(name).ok_or_else(|| format!("sorting by `{other}`"))?;
                Sort::ByChannel { ch, op: Op::Sum, desc }
            }
        },
        Some(Value::Array(list)) => {
            Sort::List(list.iter().take(1000).map(Datum::from_json).collect())
        }
        Some(Value::Object(o)) => {
            let desc = o.get("order").and_then(Value::as_str) == Some("descending");
            let op =
                o.get("op").and_then(Value::as_str).map(Op::parse).transpose()?.unwrap_or(Op::Sum);
            if let Some(name) = o.get("encoding").and_then(Value::as_str) {
                let ch = channel_named(name).ok_or_else(|| format!("sorting by `{name}`"))?;
                Sort::ByChannel { ch, op, desc }
            } else if let Some(field) = o.get("field").and_then(Value::as_str) {
                Sort::ByField { field: field.to_owned(), op, desc }
            } else if desc {
                Sort::Descending
            } else {
                Sort::Ascending
            }
        }
        Some(_) => Sort::Default,
    };
    def.stack = match obj.get("stack") {
        None => None,
        Some(Value::Null) | Some(Value::Bool(false)) => Some(Stack::Off),
        Some(Value::Bool(true)) => Some(Stack::Zero),
        Some(Value::String(s)) => Some(match s.as_str() {
            "zero" => Stack::Zero,
            "normalize" => Stack::Normalize,
            "center" => Stack::Center,
            _ => Stack::Zero,
        }),
        Some(_) => None,
    };
    def.value = obj.get("value").cloned();
    // Conditions on selections (`param`) never hold in a still chart.
    let condition = match obj.get("condition") {
        Some(Value::Array(list)) => list.iter().find(|c| c.get("test").is_some()),
        Some(c) => Some(c).filter(|c| c.get("test").is_some()),
        None => None,
    };
    if let Some(c) = condition
        && let (Some(test), Some(value)) = (c.get("test"), c.get("value"))
    {
        def.condition = Some((data::Predicate::parse(test)?, value.clone()));
    }
    def.datum = obj.get("datum").map(|d| match d {
        Value::Object(_) => date_object(d),
        other => Datum::from_json(other),
    });
    if def.datum.is_some() && !typed {
        def.ty = match def.datum {
            Some(Datum::Num(_)) => Ty::Quantitative,
            _ => Ty::Nominal,
        };
        typed = true;
    }
    if !typed && def.field.is_some() {
        // Settled from the data (see `infer_types`).
        def.inferred = true;
    }
    Ok(def)
}

fn date_object(v: &Value) -> Datum {
    let n = |k: &str, d: i64| v.get(k).and_then(Value::as_f64).map_or(d, |n| n as i64);
    Datum::Num(data::civil_ms(
        n("year", 2012),
        n("month", 1),
        n("date", 1),
        n("hours", 0),
        n("minutes", 0),
        n("seconds", 0),
        0.,
    ))
}

fn channel_named(name: &str) -> Option<Ch> {
    Some(match name {
        "x" => Ch::X,
        "y" => Ch::Y,
        "color" | "fill" | "stroke" => Ch::Color,
        "theta" => Ch::Theta,
        "size" => Ch::Size,
        "text" => Ch::Text,
        "opacity" => Ch::Opacity,
        _ => return None,
    })
}

/// Untyped fields read as Vega-Lite would guess: numbers are quantitative,
/// dates temporal, anything else nominal.
fn infer_types(enc: &mut Encoding, rows: &[Row]) {
    let guess = |field: &str| {
        let values: Vec<&Datum> =
            rows.iter().map(|r| data::get(r, field)).filter(|d| !d.is_null()).take(200).collect();
        if values.is_empty() {
            return Ty::Nominal;
        }
        if values.iter().all(|d| matches!(d, Datum::Num(_))) {
            Ty::Quantitative
        } else if values.iter().all(|d| matches!(d, Datum::Str(s) if data::parse_time(s).is_some() && s.contains(['-', '/', ' '])))
        {
            Ty::Temporal
        } else {
            Ty::Nominal
        }
    };
    let defs = enc.defs.values_mut().chain(enc.more_detail.iter_mut());
    let tips = match &mut enc.tooltip {
        Tooltip::Defs(list) => list.iter_mut().collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    for def in defs.chain(tips) {
        if def.inferred
            && let Some(field) = &def.field
        {
            def.ty = guess(field);
            def.inferred = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(src: &str) -> String {
        parse(src).err().unwrap_or_else(|| panic!("parsed: {src}"))
    }

    #[test]
    fn reads_a_unit_spec() {
        let c = parse(
            r##"{"title":"Sales","width":400,"data":{"values":[{"a":"x","b":3},{"a":"y","b":5}]},
               "mark":{"type":"bar","color":"#336699","cornerRadiusEnd":4},
               "encoding":{"x":{"field":"a","type":"nominal","sort":"-y"},
                           "y":{"field":"b","aggregate":"sum","axis":{"title":"Total","format":",d"}}}}"##,
        )
        .unwrap();
        assert_eq!(c.title.as_deref(), Some("Sales"));
        assert_eq!(c.width, Size::Px(400.));
        assert_eq!(c.layers.len(), 1);
        let l = &c.layers[0];
        assert_eq!(l.mark.kind, MarkKind::Bar);
        assert!(matches!(l.mark.color, Some(Color::Rgba(0x336699ff))));
        assert_eq!(l.rows.len(), 2);
        let y = l.enc.get(Ch::Y).unwrap();
        assert_eq!((y.ty, y.aggregate), (Ty::Quantitative, Some(Op::Sum)));
        assert_eq!(y.axis_title().as_deref(), Some("Total"));
        assert_eq!(
            l.enc.get(Ch::X).unwrap().sort,
            Sort::ByChannel { ch: Ch::Y, op: Op::Sum, desc: true }
        );
    }

    #[test]
    fn layers_inherit_data_and_encoding() {
        let c = parse(
            r#"{"data":{"values":[{"d":"2024-01-01","v":1},{"d":"2024-02-01","v":3}]},
               "encoding":{"x":{"field":"d","type":"temporal"}},
               "layer":[{"mark":"line","encoding":{"y":{"field":"v","type":"quantitative"}}},
                        {"mark":{"type":"rule","strokeDash":[4,4]},"encoding":{"y":{"datum":2}},"x":null}]}"#,
        )
        .unwrap();
        assert_eq!(c.layers.len(), 2);
        assert!(c.layers[1].enc.get(Ch::X).is_some());
        assert_eq!(c.layers[1].enc.get(Ch::Y).unwrap().datum, Some(Datum::Num(2.)));
        assert_eq!(c.layers[1].mark.dash, Some((4., 4.)));
    }

    #[test]
    fn untyped_fields_are_guessed() {
        let c = parse(
            r#"{"data":{"values":[{"d":"2024-01-05","v":1,"c":"a"}]},"mark":"point",
               "encoding":{"x":{"field":"d"},"y":{"field":"v"},"color":{"field":"c"}}}"#,
        )
        .unwrap();
        let ty = |ch| c.layers[0].enc.get(ch).unwrap().ty;
        assert_eq!(
            (ty(Ch::X), ty(Ch::Y), ty(Ch::Color)),
            (Ty::Temporal, Ty::Quantitative, Ty::Nominal)
        );
    }

    #[test]
    fn whats_not_drawn_is_named() {
        assert!(err("{").contains("JSON"));
        assert!(err("[1]").contains("object"));
        assert!(err(r#"{"facet":{"field":"a"},"spec":{}}"#).contains("facet"));
        assert!(err(r#"{"hconcat":[]}"#).contains("no chart"));
        assert!(err(r#"{"data":{"url":"data/cars.json"},"mark":"point"}"#).contains("URL"));
        assert!(err(r#"{"data":{"values":[]},"mark":"boxplot"}"#).contains("boxplot"));
        assert!(
            err(r#"{"data":{"values":[]},"mark":"point","encoding":{"row":{"field":"a"}}}"#)
                .contains("row")
        );
        assert!(
            err(r#"{"data":{"values":[]},"mark":"bar","encoding":{"y":{"field":"a","aggregate":"argmax"}}}"#)
                .contains("argmax")
        );
        assert!(err(r#"{"data":{"values":[]},"mark":"bar","encoding":{"y":{"field":"a","aggregate":{"argmax":"b"}}}}"#)
            .contains("argmax"));
        assert!(
            err(r#"{"data":{"values":[]},"layer":[{"mark":"line"}],"resolve":{"scale":{"y":"independent"}}}"#)
                .contains("independent")
        );
        assert!(err(r#"{"data":{"values":[]}}"#).contains("mark"));
        assert!(err(r#"{"data":{"values":[]},"mark":"point","encoding":{"x":{"field":"a","scale":{"type":"quantize"}}}}"#)
            .contains("quantize"));
    }

    #[test]
    fn named_datasets_and_styling_left_out() {
        let c = parse(
            r#"{"datasets":{"d1":[{"a":1}]},"data":{"name":"d1"},"mark":"point",
               "config":{"axis":{"labelColor":"red"}},"params":[{"name":"p","select":"interval"}],
               "encoding":{"x":{"field":"a","type":"quantitative"},"shape":{"field":"a"}}}"#,
        )
        .unwrap();
        assert_eq!(c.layers[0].rows.len(), 1);
        assert!(color_of("steelblue").is_some());
        assert!(color_of("not-a-color").is_none());
    }
}
