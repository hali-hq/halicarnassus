//! Frosted glass inside the window (`backdrop-blur`).
//!
//! GPUI draws the whole window into one Metal layer, so it can't blur part of
//! its own picture. macOS can: an `NSVisualEffectView` blending "within
//! window" blurs whatever the window shows beneath it. GPUI's drawing view
//! sits in a plain container view (its window's content view); these views go
//! in that container, above it, over the node's bounds.
//!
//! Everything under a frosted view is blurred, the node's own contents
//! included, so a node can keep one child sharp (its "cutout"): the glass is
//! then four strips around it. A rim view on top draws the 1px edge. None of
//! them take clicks; those go through to GPUI's view.

use std::{cell::RefCell, collections::HashMap};

use gpui::{Bounds, Hsla, Pixels, Window};
use objc2::{MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, rc::Retained};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSResponder, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowOrderingMode,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize};
use objc2_quartz_core::CACornerMask;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

define_class!(
    /// Frosted glass that lets clicks through.
    #[unsafe(super(NSVisualEffectView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalBackdropView"]
    struct GlassView;

    impl GlassView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

define_class!(
    /// The glass's rim: a border only, letting clicks through.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalBackdropRim"]
    struct RimView;

    impl RimView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

/// What a pane of glass looks like and where it is, in window points (top-left
/// origin, as GPUI has them).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Glass {
    pub bounds: Bounds<Pixels>,
    pub cutout: Option<Bounds<Pixels>>,
    pub radius: f32,
    pub rim: Option<Hsla>,
    /// Dark glass (for dark themes) rather than light.
    pub dark: bool,
}

struct Shown {
    glass: Glass,
    strips: Vec<Retained<GlassView>>,
    rim: Option<Retained<RimView>>,
}

thread_local! {
    static SHOWN: RefCell<HashMap<String, Shown>> = RefCell::new(HashMap::new());
}

/// Show (or move) the glass called `key` in `window`.
pub fn show(window: &Window, key: &str, glass: Glass) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if SHOWN.with_borrow(|shown| shown.get(key).is_some_and(|s| s.glass == glass)) {
        return;
    }
    hide(key);
    let Some((container, gpui_view)) = container(window) else { return };
    let height = container.bounds().size.height;
    let flipped = container.isFlipped();
    // GPUI's top-left points → the container's coordinates.
    let frame = |x: f32, y: f32, w: f32, h: f32| {
        let y = if flipped { y as f64 } else { height - (y + h) as f64 };
        NSRect::new(NSPoint::new(x as f64, y), NSSize::new(w.max(0.) as f64, h.max(0.) as f64))
    };
    let appearance = NSAppearance::appearanceNamed(
        // SAFETY: AppKit's appearance name constants, always initialized.
        unsafe { if glass.dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } },
    );
    let mut strips = Vec::new();
    for (x, y, w, h, corners) in pieces(&glass) {
        if w <= 0.5 || h <= 0.5 {
            continue;
        }
        // SAFETY: `initWithFrame:` is NSView's designated initializer, called once on a
        // fresh allocation, on the main thread (`mtm`).
        let view: Retained<GlassView> = unsafe { msg_send![GlassView::alloc(mtm), initWithFrame: frame(x, y, w, h)] };
        view.setBlendingMode(NSVisualEffectBlendingMode::WithinWindow);
        view.setMaterial(if glass.dark { NSVisualEffectMaterial::HUDWindow } else { NSVisualEffectMaterial::Popover });
        view.setState(NSVisualEffectState::Active);
        view.setAppearance(appearance.as_deref());
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(glass.radius as f64);
            layer.setMaskedCorners(corners);
            layer.setMasksToBounds(true);
        }
        container.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Above, Some(&gpui_view));
        strips.push(view);
    }
    let rim = glass.rim.map(|color| {
        let b = glass.bounds;
        let (x, y, w, h) = (b.origin.x.as_f32(), b.origin.y.as_f32(), b.size.width.as_f32(), b.size.height.as_f32());
        // SAFETY: as above.
        let view: Retained<RimView> = unsafe { msg_send![RimView::alloc(mtm), initWithFrame: frame(x, y, w, h)] };
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            let rgba = gpui::Rgba::from(color);
            let ns = NSColor::colorWithSRGBRed_green_blue_alpha(rgba.r as f64, rgba.g as f64, rgba.b as f64, rgba.a as f64);
            layer.setCornerRadius(glass.radius as f64);
            layer.setBorderWidth(1.);
            layer.setBorderColor(Some(&ns.CGColor()));
        }
        container.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Above, None);
        view
    });
    SHOWN.with_borrow_mut(|shown| {
        shown.insert(key.to_owned(), Shown { glass, strips, rim });
    });
}

/// Take the glass called `key` away, if it's there.
pub fn hide(key: &str) {
    if let Some(shown) = SHOWN.with_borrow_mut(|shown| shown.remove(key)) {
        for strip in &shown.strips {
            strip.removeFromSuperview();
        }
        if let Some(rim) = &shown.rim {
            rim.removeFromSuperview();
        }
    }
}

/// The view GPUI draws into, and the container it sits in.
fn container(window: &Window) -> Option<(Retained<NSView>, Retained<NSView>)> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
    // SAFETY: `ns_view` is GPUI's live NSView for this window (raw-window-handle's
    // contract), and we're on the main thread, where AppKit objects live.
    let gpui_view: &NSView = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    // SAFETY: GPUI keeps its view in the window's content view for the window's
    // life; AppKit marks `superview` unsafe only because it isn't retained by
    // the callee, and `Retained` takes our own reference.
    let container = unsafe { gpui_view.superview() }?;
    Some((container, gpui_view.retain()))
}

/// The pieces of glass, in GPUI's top-left points: the whole of it, or the
/// strips around the cutout (above, below, left, right), each with the
/// corners it rounds. Layers count y upwards, so "max Y" is the top.
fn pieces(glass: &Glass) -> Vec<(f32, f32, f32, f32, CACornerMask)> {
    let b = glass.bounds;
    let (x0, y0) = (b.origin.x.as_f32(), b.origin.y.as_f32());
    let (x1, y1) = (x0 + b.size.width.as_f32(), y0 + b.size.height.as_f32());
    let top = CACornerMask::LayerMinXMaxYCorner | CACornerMask::LayerMaxXMaxYCorner;
    let bottom = CACornerMask::LayerMinXMinYCorner | CACornerMask::LayerMaxXMinYCorner;
    let Some(c) = glass.cutout else {
        return vec![(x0, y0, x1 - x0, y1 - y0, top | bottom)];
    };
    let cx0 = c.origin.x.as_f32().clamp(x0, x1);
    let cy0 = c.origin.y.as_f32().clamp(y0, y1);
    let cx1 = (c.origin.x.as_f32() + c.size.width.as_f32()).clamp(cx0, x1);
    let cy1 = (c.origin.y.as_f32() + c.size.height.as_f32()).clamp(cy0, y1);
    vec![
        (x0, y0, x1 - x0, cy0 - y0, top),
        (x0, cy1, x1 - x0, y1 - cy1, bottom),
        (x0, cy0, cx0 - x0, cy1 - cy0, CACornerMask::empty()),
        (cx1, cy0, x1 - cx1, cy1 - cy0, CACornerMask::empty()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn strips_go_around_the_cutout() {
        let glass = Glass {
            bounds: Bounds { origin: point(px(0.), px(0.)), size: size(px(100.), px(100.)) },
            cutout: Some(Bounds { origin: point(px(30.), px(40.)), size: size(px(40.), px(20.)) }),
            radius: 10.,
            rim: None,
            dark: true,
        };
        let rects: Vec<_> = pieces(&glass).into_iter().map(|(x, y, w, h, _)| (x, y, w, h)).collect();
        assert_eq!(rects, vec![(0., 0., 100., 40.), (0., 60., 100., 40.), (0., 40., 30., 20.), (70., 40., 30., 20.)]);
        let area: f32 = rects.iter().map(|r| r.2 * r.3).sum();
        assert_eq!(area, 100. * 100. - 40. * 20.);
    }
}
