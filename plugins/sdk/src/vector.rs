//! Vector scenes: see [`vector`].

use crate::{
    Color, El, VectorCircle, VectorPaint, VectorPath, VectorRect, VectorScene, VectorSegment,
    VectorShape, host, image,
};

/// Set the scene `name` and return a node drawing it, stretched to fill the
/// node's box: give it a size (`w`/`h`, `size_full`, `grow`). The same as
/// `host::set_vector_scene(name, scene)` and `image("vector:<name>")`.
///
/// Scenes hold lines, curves with arrowheads, rects and dots, in theme
/// colors, drawn by the host to fill a node.
///
/// A scene has its own `width` x `height` coordinates (y down), stretched to
/// the node's box, x and y apart: a timeline's points can be (seconds,
/// dollars). Stroke widths, dashes, corner radii and circle radii are in px,
/// so lines stay thin and dots round however it's stretched. Later shapes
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
    /// An empty scene `width` x `height` units across.
    pub fn new(width: f32, height: f32) -> Self {
        VectorScene { width, height, shapes: Vec::new() }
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
