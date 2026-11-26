//! Halos (`style::halo`): a directional architectural rim around another node,
//! the tiling layout's focus indicator on the active pane.
//!
//! The target node ([`Place`]) notes where it's laid out as the frame is
//! prepainted, and the halo ([`Halo`]) paints a hollow rounded gradient border
//! directly on that perimeter when its turn to paint comes (after the whole
//! window is prepainted). That keeps it locked to a split's divider mid-drag,
//! stays completely inside the island's bounds (no gutter bleed or clipping),
//! and leaves the interior transparent so see-through themes work cleanly.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, Pixels, Style, Window, point, px, quad, transparent_black,
};

use crate::ui::theme;

/// Where the targets of a view's halos were laid out, by node id, and in
/// which of the view's renders (so a target that's gone draws no halo).
pub type Places = Rc<RefCell<HashMap<String, (Bounds<Pixels>, u64)>>>;

/// A node a halo goes around: notes where it's laid out.
pub struct Place {
    child: AnyElement,
    id: String,
    places: Places,
    render: u64,
}

impl Place {
    pub fn new(child: AnyElement, id: String, places: Places, render: u64) -> Self {
        Place { child, id, places, render }
    }
}

impl Element for Place {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.places.borrow_mut().insert(std::mem::take(&mut self.id), (bounds, self.render));
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// The focus rim: a hollow rounded border brightest at top-center, tapering to
/// the accent at the top corners and fading smoothly down the sides into the
/// pane's quiet base border.
pub struct Halo {
    target: String,
    color: Hsla,
    radius: f32,
    places: Places,
    render: u64,
}

impl Halo {
    pub fn new(spec: &super::runtime::t::Halo, color: Hsla, places: Places, render: u64) -> Self {
        Halo {
            target: spec.target.clone(),
            color,
            radius: if spec.radius.is_finite() { spec.radius.max(0.) } else { 0. },
            places,
            render,
        }
    }
}

/// Width of the focused rim in logical px.
const RIM_WIDTH: f32 = 1.5;
/// Horizontal segments across the top rim (center specular peak to corners).
const TOP_BANDS: u32 = 24;
/// Vertical segments down the left and right edges (top corners to quiet border).
const SIDE_BANDS: u32 = 24;
/// Fraction of pane height at which the side rim finishes fading to zero.
const SIDE_FADE_END: f32 = 0.88;

/// Top-center peak and top-corner colors for `base` on a dark or light theme.
/// On dark surfaces, light lifts toward warm ivory/champagne; on light
/// surfaces, contrast deepens the accent slightly so the peak stands out
/// against cream/white instead of washing out.
fn rim_endpoints(base: Hsla, light_theme: bool) -> (Hsla, Hsla) {
    let strength = base.a.clamp(0., 1.);
    if light_theme {
        let peak = Hsla {
            l: (base.l - 0.08).max(0.18),
            s: (base.s + 0.08).min(1.),
            a: 0.90 * strength,
            ..base
        };
        let corner = Hsla { l: base.l, s: base.s, a: 0.56 * strength, ..base };
        (peak, corner)
    } else {
        let peak = Hsla {
            l: (base.l + 0.16).min(0.94),
            s: (base.s * 0.85).min(1.),
            a: 0.92 * strength,
            ..base
        };
        let corner = Hsla { l: (base.l + 0.05).min(0.90), a: 0.56 * strength, ..base };
        (peak, corner)
    }
}

/// Smooth bell weight peaking at 1.0 at `u = 0.5` and dropping to 0.0 at the edges.
fn top_bell(u: f32) -> f32 {
    (1. - ((u - 0.5) * 2.).powi(2)).max(0.).powf(1.3)
}

/// Vertical fade curve down the left and right sides (`t` in `0..=1`).
fn side_falloff(t: f32) -> f32 {
    (1. - t.clamp(0., 1.)).powf(2.1)
}

fn lerp_rgba(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0., 1.);
    let ra: gpui::Rgba = a.into();
    let rb: gpui::Rgba = b.into();
    gpui::Rgba {
        r: ra.r + (rb.r - ra.r) * t,
        g: ra.g + (rb.g - ra.g) * t,
        b: ra.b + (rb.b - ra.b) * t,
        a: ra.a + (rb.a - ra.a) * t,
    }
    .into()
}

fn paint_clipped_border(
    window: &mut Window,
    at: Bounds<Pixels>,
    radius: f32,
    color: Hsla,
    clip: Bounds<Pixels>,
) {
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        window.paint_quad(quad(
            at,
            px(radius),
            transparent_black(),
            px(RIM_WIDTH),
            color,
            BorderStyle::Solid,
        ));
    });
}

fn paint_rim(window: &mut Window, at: Bounds<Pixels>, radius: f32, base: Hsla) {
    let w = f32::from(at.size.width);
    let h = f32::from(at.size.height);
    if w <= 1. || h <= 1. {
        return;
    }
    let left = f32::from(at.left());
    let top = f32::from(at.top());
    let light_theme = theme::app_bg().l > 0.5;
    let (peak, corner) = rim_endpoints(base, light_theme);

    // Top edge and top rounded corners: horizontal bell peaking at center.
    let top_h = (radius + 2.).min(h);
    let top_bottom = (top + top_h).round();
    for i in 0..TOP_BANDS {
        let x0 = (left + w * (i as f32) / (TOP_BANDS as f32)).round();
        let x1 = (left + w * ((i + 1) as f32) / (TOP_BANDS as f32)).round();
        if x1 <= x0 {
            continue;
        }
        let u = (i as f32 + 0.5) / (TOP_BANDS as f32);
        let color = lerp_rgba(corner, peak, top_bell(u));
        let clip = Bounds::from_corners(point(px(x0), px(top)), point(px(x1), px(top_bottom)));
        paint_clipped_border(window, at, radius, color, clip);
    }

    // Left and right sides: fade from corner brightness down into the quiet base border.
    let fade_end = (h * SIDE_FADE_END).max(top_h + 1.);
    for j in 0..SIDE_BANDS {
        let y0 = (top + top_h + (fade_end - top_h) * (j as f32) / (SIDE_BANDS as f32)).round();
        let y1 =
            (top + top_h + (fade_end - top_h) * ((j + 1) as f32) / (SIDE_BANDS as f32)).round();
        if y1 <= y0 {
            continue;
        }
        let t = (j as f32 + 0.5) / (SIDE_BANDS as f32);
        let alpha = corner.a * side_falloff(t);
        if alpha < 0.005 {
            continue;
        }
        let color = Hsla { a: alpha, ..corner };
        let clip = Bounds::from_corners(point(px(left), px(y0)), point(px(left + w), px(y1)));
        paint_clipped_border(window, at, radius, color, clip);
    }
}

impl Element for Halo {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // No room: out of the flow, and no size.
        let style = Style { position: gpui::Position::Absolute, ..Style::default() };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        // Prepainted earlier in this frame, or nothing to go around.
        let Some(at) = self
            .places
            .borrow()
            .get(&self.target)
            .filter(|(_, render)| *render == self.render)
            .map(|(at, _)| *at)
        else {
            return;
        };
        paint_rim(window, at, self.radius, self.color);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Hsla, rgb};

    use super::{rim_endpoints, side_falloff, top_bell};

    #[test]
    fn top_bell_peaks_at_center_and_vanishes_at_edges() {
        assert!((top_bell(0.5) - 1.).abs() < 1e-6);
        assert!(top_bell(0.) < 1e-6);
        assert!(top_bell(1.) < 1e-6);
        assert!(top_bell(0.25) < top_bell(0.5));
    }

    #[test]
    fn side_falloff_starts_full_and_reaches_zero() {
        assert!((side_falloff(0.) - 1.).abs() < 1e-6);
        assert!(side_falloff(0.5) < 0.3);
        assert!(side_falloff(1.) < 1e-6);
    }

    #[test]
    fn rim_endpoints_lift_on_dark_and_deepen_on_light() {
        let dark_accent = rgb(0xd8bc8c).into();
        let (peak, corner) = rim_endpoints(dark_accent, false);
        assert!(peak.l > corner.l);
        assert!(peak.a > corner.a);

        let light_accent = rgb(0x8b6b3d).into();
        let (peak, corner) = rim_endpoints(light_accent, true);
        assert!(peak.l < corner.l);
        assert!(peak.a > corner.a);

        // Alpha scales both endpoints proportionally for quieter nested rims.
        let half = Hsla { a: 0.5, ..dark_accent };
        let (half_peak, half_corner) = rim_endpoints(half, false);
        let (full_peak, full_corner) = rim_endpoints(dark_accent, false);
        assert!((half_peak.a - full_peak.a * 0.5).abs() < 1e-6);
        assert!((half_corner.a - full_corner.a * 0.5).abs() < 1e-6);
    }
}
