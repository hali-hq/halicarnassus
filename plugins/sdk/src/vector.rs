//! Vector scenes: see [`vector`].

use crate::{
    Color, El, TextMeasure, VectorAlign, VectorCircle, VectorFit, VectorHotspot, VectorPaint,
    VectorPath, VectorRect, VectorScene, VectorSegment, VectorShape, VectorText, Weight, host,
    image,
};

const EXPAND_VECTOR_ACTION_PREFIX: &str = "app:expand-vector:";

/// Click action that asks a phone or tablet app to open this view's vector
/// scene `name` (the same name passed to [`vector`] or
/// [`host::set_vector_scene`], without `"vector:"`) in its full-screen viewer,
/// without sending an action back to the Mac.
pub fn expand_vector_action(name: &str) -> String {
    format!("{EXPAND_VECTOR_ACTION_PREFIX}{name}")
}

/// Set the scene `name` and return a node drawing it, stretched to fill the
/// node's box: give it a size (`w`/`h`, `size_full`, `grow`). The same as
/// `host::set_vector_scene(name, scene)` and `image("vector:<name>")`.
///
/// Scenes hold lines, curves with arrowheads, rects, dots, text and
/// clickable hotspots, in theme colors, drawn by the host to fill a node.
///
/// A scene has its own `width` x `height` coordinates (y down), stretched to
/// the node's box, x and y apart: a timeline's points can be (seconds,
/// dollars). Stroke widths, dashes, corner radii, circle radii and text
/// sizes are in px, so lines stay thin and dots round however it's
/// stretched. A [`VectorScene::contain`] scene scales evenly instead, like a
/// picture (a diagram): everything in it is in scene units. Later shapes
/// draw over earlier ones.
///
/// ```ignore
/// let scene = VectorScene::new(60., 1.)
///     .shape(VectorRect::new(0., 0., 60., 1.).radius(4.).fill("surface"))
///     .shape(VectorPath::polyline([(0., 1.), (20., 0.6), (60., 0.2)]).stroke("accent", 1.5))
///     .shape(VectorPath::new((0., 0.5)).line_to((60., 0.5)).stroke("text-faint", 1.).dashed(4., 3.))
///     .shape(VectorCircle::new(20., 0.6, 3.).fill("accent"));
/// div().w_full().h(80.).child(vector("cost", &scene))
/// ```
///
/// It sets the scene and returns the node that draws it, so calling it
/// from `render` is fine: setting the scene the plugin has already costs no
/// redraw. Scenes are the plugin's own and last until
/// [`host::clear_vector_scene`] or the plugin unloads. A name is one scene
/// across all your views, so give each thing its own (`spark-{id}` for a
/// list row's chart) and clear the ones you stop showing, or they pile up.
pub fn vector(name: &str, scene: &VectorScene) -> El {
    host::set_vector_scene(name, scene);
    image(format!("vector:{name}"))
}

impl VectorScene {
    /// An empty scene `width` x `height` units across, stretched to its box.
    pub fn new(width: f32, height: f32) -> Self {
        VectorScene { width, height, shapes: Vec::new(), fit: VectorFit::Stretch }
    }

    /// Scale it evenly to fit its box, centred, like a picture: strokes,
    /// radii and text sizes are then scene units too, and scale with it.
    /// Give the node `aspect_ratio(width / height)` so the box has its shape.
    pub fn contain(mut self) -> Self {
        self.fit = VectorFit::Contain;
        self
    }

    /// Add a shape on top of the others.
    pub fn shape(mut self, shape: impl Into<VectorShape>) -> Self {
        self.shapes.push(shape.into());
        self
    }

    /// Add shapes on top, in order.
    pub fn shapes<S: Into<VectorShape>>(mut self, shapes: impl IntoIterator<Item = S>) -> Self {
        self.shapes.extend(shapes.into_iter().map(Into::into));
        self
    }
}

impl Default for VectorPaint {
    /// Neither filled nor stroked.
    fn default() -> Self {
        VectorPaint { fill: None, stroke: None, stroke_width: 0., dash: None }
    }
}

impl VectorPaint {
    /// A `width` px line in `color`.
    pub fn stroke(color: impl Into<Color>, width: f32) -> Self {
        VectorPaint { stroke: Some(color.into()), stroke_width: width, ..Self::default() }
    }

    /// Filled with `color`, no line.
    pub fn fill(color: impl Into<Color>) -> Self {
        VectorPaint { fill: Some(color.into()), ..Self::default() }
    }

    /// Fill it as well (closed paths, rects and circles).
    pub fn and_fill(mut self, color: impl Into<Color>) -> Self {
        self.fill = Some(color.into());
        self
    }

    /// Stroke it as well.
    pub fn and_stroke(mut self, color: impl Into<Color>, width: f32) -> Self {
        self.stroke = Some(color.into());
        self.stroke_width = width;
        self
    }

    /// Dashes `dash` px long, `gap` px apart.
    pub fn dashed(mut self, dash: f32, gap: f32) -> Self {
        self.dash = Some((dash, gap));
        self
    }
}

/// Paint methods shared by the shapes: each sets the shape's [`VectorPaint`].
macro_rules! paint_methods {
    ($ty:ty) => {
        impl $ty {
            /// Paint it with `paint`.
            pub fn paint(mut self, paint: VectorPaint) -> Self {
                self.paint = paint;
                self
            }

            /// Stroke it: a `width` px line in `color`.
            pub fn stroke(mut self, color: impl Into<Color>, width: f32) -> Self {
                self.paint = self.paint.and_stroke(color, width);
                self
            }

            /// Fill it with `color`.
            pub fn fill(mut self, color: impl Into<Color>) -> Self {
                self.paint = self.paint.and_fill(color);
                self
            }

            /// Dash its stroke: `dash` px on, `gap` px off.
            pub fn dashed(mut self, dash: f32, gap: f32) -> Self {
                self.paint = self.paint.dashed(dash, gap);
                self
            }
        }
    };
}

paint_methods!(VectorPath);
paint_methods!(VectorRect);
paint_methods!(VectorCircle);

impl VectorPath {
    /// A path starting at `start`, unpainted: add segments, then `stroke`.
    pub fn new(start: (f32, f32)) -> Self {
        VectorPath {
            start,
            segments: Vec::new(),
            closed: false,
            arrow: false,
            paint: VectorPaint::default(),
        }
    }

    /// Straight lines through `points` (nothing to draw without two).
    pub fn polyline(points: impl IntoIterator<Item = (f32, f32)>) -> Self {
        let mut points = points.into_iter();
        let mut path = Self::new(points.next().unwrap_or_default());
        path.segments.extend(points.map(VectorSegment::LineTo));
        path
    }

    /// A straight line to `to`.
    pub fn line_to(mut self, to: (f32, f32)) -> Self {
        self.segments.push(VectorSegment::LineTo(to));
        self
    }

    /// A cubic Bézier to `to`, pulled towards control points `c1` then `c2`.
    pub fn cubic_to(mut self, c1: (f32, f32), c2: (f32, f32), to: (f32, f32)) -> Self {
        self.segments.push(VectorSegment::CubicTo((c1, c2, to)));
        self
    }

    /// Join the end back to the start; a fill fills the inside.
    pub fn close(mut self) -> Self {
        self.closed = true;
        self
    }

    /// An arrowhead at the end, along the last segment, in the stroke's
    /// color and sized from its width (open paths).
    pub fn arrow(mut self) -> Self {
        self.arrow = true;
        self
    }
}

impl VectorRect {
    /// A rect at (`x`, `y`), `w` x `h` scene units, unpainted.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        VectorRect { x, y, w, h, radius: 0., paint: VectorPaint::default() }
    }

    /// Round its corners by `radius` px.
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }
}

impl VectorCircle {
    /// A circle around (`x`, `y`) in scene units, `radius` px across,
    /// unpainted.
    pub fn new(x: f32, y: f32, radius: f32) -> Self {
        VectorCircle { x, y, radius, paint: VectorPaint::default() }
    }
}

impl From<VectorPath> for VectorShape {
    fn from(path: VectorPath) -> Self {
        VectorShape::Path(path)
    }
}

impl From<VectorRect> for VectorShape {
    fn from(rect: VectorRect) -> Self {
        VectorShape::Rect(rect)
    }
}

impl From<VectorCircle> for VectorShape {
    fn from(circle: VectorCircle) -> Self {
        VectorShape::Circle(circle)
    }
}

impl From<VectorText> for VectorShape {
    fn from(text: VectorText) -> Self {
        VectorShape::Text(text)
    }
}

impl From<VectorHotspot> for VectorShape {
    fn from(hotspot: VectorHotspot) -> Self {
        VectorShape::Hotspot(hotspot)
    }
}

impl VectorText {
    /// `content` starting at `x`, its lines centred on `y`, `size` high, in
    /// the theme's text color and regular weight.
    pub fn new(x: f32, y: f32, content: impl Into<String>, size: f32) -> Self {
        VectorText {
            x,
            y,
            content: content.into(),
            size,
            color: Color::Token("text".into()),
            weight: Weight::Normal,
            mono: false,
            align: VectorAlign::Start,
        }
    }

    /// Draw it in `color` (a theme token, usually).
    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.color = color.into();
        self
    }

    /// Draw it at `weight`.
    pub fn weight(mut self, weight: Weight) -> Self {
        self.weight = weight;
        self
    }

    /// In the app's monospace font.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// Centre the lines on `x`.
    pub fn center(mut self) -> Self {
        self.align = VectorAlign::Center;
        self
    }

    /// End the lines at `x`.
    pub fn end(mut self) -> Self {
        self.align = VectorAlign::End;
        self
    }

    /// What [`host::measure_text`] takes to measure it.
    pub fn measure(&self) -> TextMeasure {
        TextMeasure {
            content: self.content.clone(),
            size: self.size,
            weight: self.weight,
            mono: self.mono,
        }
    }
}

impl TextMeasure {
    /// `content` at `size`, regular weight.
    pub fn new(content: impl Into<String>, size: f32) -> Self {
        TextMeasure { content: content.into(), size, weight: Weight::Normal, mono: false }
    }

    /// Draw it at `weight`.
    pub fn weight(mut self, weight: Weight) -> Self {
        self.weight = weight;
        self
    }

    /// In the app's monospace font.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
}

impl VectorHotspot {
    /// A `w` x `h` place at (`x`, `y`) that does `action` when clicked (see
    /// the WIT's `vector-hotspot`): an app reference or web address opens,
    /// anything else comes back to you as `ui-event::action`.
    pub fn new(x: f32, y: f32, w: f32, h: f32, action: impl Into<String>) -> Self {
        VectorHotspot { x, y, w, h, radius: 0., action: action.into(), tooltip: String::new() }
    }

    /// Round the highlight's corners.
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// Shown while the pointer is over it.
    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = tooltip.into();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_vector_action_uses_reserved_app_wire_prefix() {
        assert_eq!(expand_vector_action("d-0123"), "app:expand-vector:d-0123");
    }
}
