//! Halos (`style::halo`): a soft light around another node, the tiling
//! layout's glow around the focused pane.
//!
//! A plugin could draw one as nested rounded rings, but that was some 20
//! nodes it built, sent and had laid out on every frame, placed from its own
//! idea of where the pane was. That lagged behind a split's divider while
//! it was dragged, since the plugin hears the new sizes only on release.
//! Here the target node ([`Place`]) notes where it's laid out as the frame
//! is prepainted, and the halo ([`Halo`]) paints the rings there when its
//! turn to paint comes, which is after the whole window is prepainted. It
//! takes no room and draws in its own place in the order: a halo before the
//! panes goes under them.
//!
//! It can't be a GPUI box shadow: a shadow is a filled blur, and it would
//! tint the pane it surrounds wherever that pane is see-through.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, Pixels, Style, Window, px, quad, transparent_black,
};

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

/// The light: nested rounded 1px rings, each fainter than the last.
pub struct Halo {
    target: String,
    color: Hsla,
    reach: f32,
    radius: f32,
    /// Out from the target's top, right, bottom and left edges.
    clip: Option<[f32; 4]>,
    places: Places,
    render: u64,
}

/// The farthest a halo reaches, in px: one ring per px is painted, so a
/// plugin's reach mustn't run to thousands.
const MAX_REACH: f32 = 64.;

impl Halo {
    pub fn new(spec: &super::runtime::t::Halo, color: Hsla, places: Places, render: u64) -> Self {
        Halo {
            target: spec.target.clone(),
            color,
            // NaN goes to 0: no light.
            reach: if spec.reach.is_nan() { 0. } else { spec.reach.clamp(0., MAX_REACH) },
            radius: spec.radius,
            clip: spec.clip.map(|c| [c.top, c.right, c.bottom, c.left]),
            places,
            render,
        }
    }
}

/// How bright the ring `out` px from the edge is, of the color's own
/// opacity, for a halo reaching `reach` px: a Gaussian-like falloff, as the
/// `glow` icon's, nearly gone at the far end.
fn falloff(out: f32, reach: f32) -> f32 {
    let t = 2.2 * out / reach;
    (-t * t).exp()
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
        let paint = |window: &mut Window| {
            // Ring `out` covers the pixel from `out - 1` to `out` px out.
            // Clamped to 0..=MAX_REACH in `new`.
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to 0..=MAX_REACH"
            )]
            let steps = self.reach.ceil() as u32;
            for out in 1..=steps {
                let out = out as f32;
                let color = self.color.opacity(falloff(out - 1., self.reach));
                window.paint_quad(quad(
                    at.dilate(px(out)),
                    px(self.radius + out),
                    transparent_black(),
                    px(1.),
                    color,
                    BorderStyle::Solid,
                ));
            }
        };
        match self.clip {
            Some([top, right, bottom, left]) => {
                let bounds = Bounds::from_corners(
                    gpui::point(at.left() - px(left), at.top() - px(top)),
                    gpui::point(at.right() + px(right), at.bottom() + px(bottom)),
                );
                window.with_content_mask(Some(gpui::ContentMask { bounds }), paint);
            }
            None => paint(window),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::falloff;

    #[test]
    fn the_light_is_full_at_the_edge_and_nearly_gone_at_its_reach() {
        assert!((falloff(0., 16.) - 1.).abs() < 1e-6);
        assert!(falloff(8., 16.) < falloff(4., 16.));
        assert!(falloff(16., 16.) < 0.01);
    }
}
