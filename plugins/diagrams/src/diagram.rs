//! What every kind of block draws to, and what they share: measuring
//! labels, the look, and reading CSS colors.
//!
//! Each kind (`mermaid::flowchart`, `mermaid::sequence`, `vegalite`) is a
//! `draw(source, &mut dyn Measure) -> Drawn`: parse, lay out, then build a
//! `contain` [`VectorScene`] where one unit is a px at actual size. The
//! plugin shows it scaled to the message's width, and full size (zoomable)
//! when expanded.

use hal_sdk::{Color, TextMeasure, VectorPath, VectorScene, VectorShape, Weight};

/// A block drawn.
pub struct Diagram {
    /// What it is, for its header: "flowchart", "bar chart"…
    pub kind: String,
    /// `contain`, one unit a px at actual size.
    pub scene: VectorScene,
    /// True when the scene already draws its own title (so the inline card
    /// doesn't repeat a redundant caption above it).
    pub titled: bool,
    /// True for charts laid out to the pane's width (e.g. tall horizontal bars
    /// or stacked dashboards), which shouldn't be squished horizontally by the
    /// diagram height cap.
    pub is_chart: bool,
}

/// A block drawn, or why not (shown under its source, so keep it short:
/// "gantt charts aren't drawn yet", "line 3: expected `end`").
pub type Drawn = Result<Diagram, String>;

/// Measures text as the host draws it in a scene (`host::measure_text`):
/// (width, height) in px at actual size, one pair per text. Tests use
/// [`Estimate`], since the host isn't there.
pub trait Measure {
    fn measure(&mut self, texts: &[TextMeasure]) -> Vec<(f32, f32)>;

    /// One text at `size`, regular weight.
    fn one(&mut self, text: &str, size: f32) -> (f32, f32) {
        self.measure(&[TextMeasure::new(text, size)]).first().copied().unwrap_or((0., 0.))
    }
}

/// The host's measure.
pub struct Host;

impl Measure for Host {
    fn measure(&mut self, texts: &[TextMeasure]) -> Vec<(f32, f32)> {
        hal_sdk::host::measure_text(texts)
    }
}

/// About how wide text is without the host: for tests.
pub struct Estimate;

impl Measure for Estimate {
    fn measure(&mut self, texts: &[TextMeasure]) -> Vec<(f32, f32)> {
        texts
            .iter()
            .map(|t| {
                let bold =
                    if matches!(t.weight, Weight::Semibold | Weight::Bold) { 1.05 } else { 1. };
                let lines: Vec<&str> = t.content.lines().collect();
                let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
                (widest as f32 * t.size * 0.55 * bold, t.size * 1.25 * lines.len().max(1) as f32)
            })
            .collect()
    }
}

/// The look diagrams share: theme tokens, so they follow the theme, and
/// sizes in px at actual size.
pub mod look {
    /// Labels in boxes.
    pub const TEXT_SIZE: f32 = 13.;
    /// Labels on lines, titles of groups.
    pub const SMALL_SIZE: f32 = 11.5;

    pub const TEXT: &str = "text";
    pub const TEXT_MUTED: &str = "text-muted";
    pub const CARD_BG: &str = "surface";
    pub const NODE_FILL: &str = "surface-raised";
    pub const NODE_STROKE: &str = "border-strong";
    pub const EDGE: &str = "text-muted";
    /// Behind a label on a line or a translucent note, so lines don't run
    /// through it (uses `surface-raised` so it stays opaque in Glass too).
    pub const LABEL_BG: &str = NODE_FILL;
    pub const GROUP_STROKE: &str = "border";

    pub const STROKE: f32 = 1.;
    pub const EDGE_WIDTH: f32 = 1.4;
    pub const RADIUS: f32 = 8.;
    /// Space around the whole drawing.
    pub const MARGIN: f32 = 14.;
}

/// A soft tint of the theme's `token`.
pub fn faded(token: &str, opacity: f32) -> Color {
    Color::Faded((token.into(), opacity))
}

pub fn token(token: &str) -> Color {
    Color::Token(token.into())
}

/// A closed polygon through `pts` with corners softened by `radius` px.
pub fn rounded_polygon(pts: &[(f32, f32)], radius: f32) -> VectorPath {
    let n = pts.len();
    if n < 3 || radius <= 0. {
        return VectorPath::polyline(pts.iter().copied()).close();
    }
    let step = |from: (f32, f32), to: (f32, f32), dist: f32| -> (f32, f32) {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let len = dx.hypot(dy);
        if len < 1e-3 {
            return from;
        }
        let d = dist.min(len * 0.4);
        (from.0 + dx / len * d, from.1 + dy / len * d)
    };
    let mut corners = Vec::with_capacity(n);
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];
        corners.push((step(curr, prev, radius), curr, step(curr, next, radius)));
    }
    let mut path = VectorPath::new(corners[0].2);
    for i in 1..=n {
        let (a, c, b) = corners[i % n];
        // Cubic approximation of a quadratic corner at `c`.
        let c1 = (a.0 + (c.0 - a.0) * 0.67, a.1 + (c.1 - a.1) * 0.67);
        let c2 = (b.0 + (c.0 - b.0) * 0.67, b.1 + (c.1 - b.1) * 0.67);
        path = path.line_to(a).cubic_to(c1, c2, b);
    }
    path.close()
}

/// A clean database cylinder filling `(x0, y0)..(x1, y1)` with elliptical top
/// cap and curved bottom edge.
pub fn cylinder_shapes(
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    fill: Color,
    stroke: Color,
    width: f32,
    dashed: bool,
) -> Vec<VectorShape> {
    let h = (y1 - y0).max(16.);
    let ry = (h * 0.14).clamp(4.5, 7.5);
    let cy_top = y0 + ry;
    let cy_bot = y1 - ry;
    let k = ry * 1.333;
    let body = VectorPath::new((x0, cy_top))
        .cubic_to((x0, cy_top - k), (x1, cy_top - k), (x1, cy_top))
        .line_to((x1, cy_bot))
        .cubic_to((x1, cy_bot + k), (x0, cy_bot + k), (x0, cy_bot))
        .close()
        .fill(fill)
        .stroke(stroke.clone(), width);
    let rim = VectorPath::new((x0, cy_top))
        .cubic_to((x0, cy_top + k), (x1, cy_top + k), (x1, cy_top))
        .stroke(stroke, width);
    if dashed {
        vec![body.dashed(5., 4.).into(), rim.dashed(5., 4.).into()]
    } else {
        vec![body.into(), rim.into()]
    }
}

/// `text`, `width` px wide, broken at spaces to about `max`.
pub fn wrap(text: &str, width: f32, max: f32) -> String {
    let widest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0).max(1);
    let per_char = (width / widest as f32).max(0.1);
    let fit = ((max / per_char) as usize).max(8);
    let mut out = Vec::new();
    for line in text.lines() {
        let (mut current, mut len) = (String::new(), 0);
        for word in line.split(' ') {
            let n = word.chars().count();
            if len > 0 && len + 1 + n > fit {
                out.push(std::mem::take(&mut current));
                len = 0;
            }
            if len > 0 {
                current.push(' ');
                len += 1;
            }
            current.push_str(word);
            len += n;
        }
        out.push(current);
    }
    out.join("\n")
}

/// A CSS color as Mermaid styles write them: `#rgb`, `#rgba`, `#rrggbb`,
/// `#rrggbbaa`, `rgb(…)`, `rgba(…)` or a common name. None for anything
/// else (the default look stays).
pub fn css_color(text: &str) -> Option<Color> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        let digits: Vec<u32> = hex.chars().map(|c| c.to_digit(16)).collect::<Option<_>>()?;
        let rgba = match digits.as_slice() {
            [r, g, b] => [r * 17, g * 17, b * 17, 255],
            [r, g, b, a] => [r * 17, g * 17, b * 17, a * 17],
            [r1, r2, g1, g2, b1, b2] => [r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, 255],
            [r1, r2, g1, g2, b1, b2, a1, a2] => {
                [r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, a1 * 16 + a2]
            }
            _ => return None,
        };
        return Some(pack(rgba));
    }
    if let Some(args) = text
        .strip_prefix("rgba(")
        .or_else(|| text.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<f32> = args
            .split([',', ' ', '/'])
            .filter(|p| !p.is_empty())
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        let channel = |v: f32| v.clamp(0., 255.).round() as u32;
        let rgba = match parts.as_slice() {
            [r, g, b] => [channel(*r), channel(*g), channel(*b), 255],
            [r, g, b, a] => [channel(*r), channel(*g), channel(*b), channel(a * 255.)],
            _ => return None,
        };
        return Some(pack(rgba));
    }
    let named = match text.as_str() {
        "white" => 0xffffff,
        "black" => 0x000000,
        "red" => 0xff0000,
        "green" => 0x008000,
        "blue" => 0x0000ff,
        "yellow" => 0xffff00,
        "orange" => 0xffa500,
        "purple" => 0x800080,
        "pink" => 0xffc0cb,
        "gray" | "grey" => 0x808080,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "transparent" => return Some(Color::Rgba(0)),
        _ => return None,
    };
    Some(Color::Rgba(named << 8 | 0xff))
}

fn pack([r, g, b, a]: [u32; 4]) -> Color {
    Color::Rgba(r << 24 | g << 16 | b << 8 | a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_css_colors() {
        assert!(matches!(css_color("#f9f"), Some(Color::Rgba(0xff99ffff))));
        assert!(matches!(css_color("#336699"), Some(Color::Rgba(0x336699ff))));
        assert!(matches!(css_color(" #33669980 "), Some(Color::Rgba(0x33669980))));
        assert!(matches!(css_color("rgb(255, 0, 10)"), Some(Color::Rgba(0xff000aff))));
        assert!(matches!(css_color("rgba(0,0,0,0.5)"), Some(Color::Rgba(0x00000080))));
        assert!(matches!(css_color("White"), Some(Color::Rgba(0xffffffff))));
        assert!(css_color("#12").is_none());
        assert!(css_color("rgb(1,2)").is_none());
        assert!(css_color("chartreuse-ish").is_none());
    }
}
