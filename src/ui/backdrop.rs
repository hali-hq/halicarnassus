//! Frosted glass inside the window (`backdrop-blur`).
//!
//! GPUI draws the whole window into one Metal layer, so it can't blur part of
//! its own picture. macOS can: an `NSVisualEffectView` blending "within
//! window" blurs whatever the window shows beneath it. GPUI's drawing view
//! sits in a plain container view (its window's content view); these views go
//! in that container, above it, over the node's bounds.
//!
//! Everything under a frosted view is blurred, the node's own contents
//! included, so text goes on a card the host draws natively on top. On macOS
//! 26 and later the glass is Liquid Glass (`NSGlassEffectView`), whose edge
//! catches the light like the system's own; before that it's an
//! `NSVisualEffectView` with a 1px rim. A node can also keep one child sharp
//! (its "cutout"), with frosted strips around it. None of these take clicks;
//! those go through to GPUI's view.
//!
//! The window's own see-through background (translucent themes) is blurred
//! here too, with a radius to match (`set_window_blur`).

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use gpui::{Bounds, Hsla, Pixels, Window};
use objc2::{
    MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, rc::Retained,
    runtime::AnyClass,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSColor, NSFont, NSFontWeightMedium, NSFontWeightRegular, NSGlassEffectView,
    NSGlassEffectViewStyle, NSLayoutAttribute, NSResponder, NSStackView, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode,
};
use objc2_foundation::{NSEdgeInsets, NSObject, NSPoint, NSRect, NSSize, NSString};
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
    /// A plain view that lets clicks through: holds Liquid Glass, the rim
    /// and the card.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalBackdropPass"]
    struct PassView;

    impl PassView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

/// What a pane of glass looks like and where it is, in window points (top-left
/// origin, as GPUI has them).
#[derive(Clone, PartialEq, Debug)]
pub struct Glass {
    pub bounds: Bounds<Pixels>,
    pub cutout: Option<Bounds<Pixels>>,
    pub radius: f32,
    pub rim: Option<Hsla>,
    /// Dark glass (for dark themes) rather than light.
    pub dark: bool,
    /// A card drawn natively in the middle, above the blur.
    pub card: Option<Card>,
}

/// A small native card on the glass: a title, then (keys, what they do) rows.
#[derive(Clone, PartialEq, Debug)]
pub struct Card {
    pub title: Option<String>,
    pub hints: Vec<(String, String)>,
    pub text: Hsla,
    pub muted: Hsla,
    pub background: Hsla,
    pub border: Hsla,
}

struct Shown {
    glass: Glass,
    blur: f32,
    /// The container's height it was placed for.
    height: f64,
    /// Everything put in the window for it, to take away together.
    views: Vec<Retained<NSView>>,
}

thread_local! {
    static SHOWN: RefCell<HashMap<String, Shown>> = RefCell::new(HashMap::new());
    /// How strongly glass blurs (`set-blur`), in points; 0 is no blur.
    static BLUR: Cell<f32> = const { Cell::new(DEFAULT_BLUR) };
}

/// The blur radius until a plugin sets one.
pub const DEFAULT_BLUR: f32 = 30.;

/// Below this blur, Liquid Glass uses its clearer style.
const CLEAR_BELOW: f32 = 24.;

/// `set-blur`: how strongly glass blurs. Glass already showing is redone
/// when it next draws.
pub fn set_blur(radius: f32) {
    BLUR.set(radius.clamp(0., 100.));
}

pub fn blur() -> f32 {
    BLUR.get()
}

/// Liquid Glass (`NSGlassEffectView`, macOS 26 and later), when the system has it.
fn liquid_glass() -> bool {
    AnyClass::get(c"NSGlassEffectView").is_some()
}

/// Show (or move) the glass called `key` in `window`.
pub fn show(window: &Window, key: &str, glass: Glass) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let blur = blur();
    let Some((container, gpui_view)) = container(window) else { return };
    let height = container.bounds().size.height;
    let flipped = container.isFlipped();
    // AppKit's y counts from the bottom: the same glass moves when only the
    // window's height changes.
    let same = |s: &Shown| s.glass == glass && s.blur == blur && (flipped || s.height == height);
    if SHOWN.with_borrow(|shown| shown.get(key).is_some_and(same)) {
        return;
    }
    hide(key);
    // GPUI's top-left points → the container's coordinates.
    let frame = |x: f32, y: f32, w: f32, h: f32| {
        let y = if flipped { y as f64 } else { height - (y + h) as f64 };
        NSRect::new(NSPoint::new(x as f64, y), NSSize::new(w.max(0.) as f64, h.max(0.) as f64))
    };
    let b = glass.bounds;
    let whole = frame(
        b.origin.x.as_f32(),
        b.origin.y.as_f32(),
        b.size.width.as_f32(),
        b.size.height.as_f32(),
    );
    let mut views: Vec<Retained<NSView>> = Vec::new();
    if glass.cutout.is_none() && liquid_glass() {
        // Liquid Glass: one view, with the system's refracting, light-catching
        // edge, in a holder that lets clicks through; the card sits on it.
        // SAFETY: `initWithFrame:` is NSView's designated initializer, called once on a
        // fresh allocation, on the main thread (`mtm`).
        let holder: Retained<PassView> =
            unsafe { msg_send![PassView::alloc(mtm), initWithFrame: whole] };
        let inside = NSRect::new(NSPoint::new(0., 0.), whole.size);
        if blur > 0. {
            let liquid = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(mtm), inside);
            liquid.setCornerRadius(glass.radius as f64);
            liquid.setStyle(if blur < CLEAR_BELOW {
                NSGlassEffectViewStyle::Clear
            } else {
                NSGlassEffectViewStyle::Regular
            });
            if let Some(rim) = glass.rim {
                liquid.setTintColor(Some(&ns_color(Hsla { a: 0.22, ..rim })));
            }
            liquid.setAppearance(appearance(glass.dark).as_deref());
            holder.addSubview(&liquid);
        } else if let Some(rim) = glass.rim {
            rim_layer(&holder, rim, glass.radius);
        }
        if let Some(card) = &glass.card {
            place_card(&holder, &card_view(mtm, card, false));
        }
        container.addSubview_positioned_relativeTo(
            &holder,
            NSWindowOrderingMode::Above,
            Some(&gpui_view),
        );
        views.push(Retained::into_super(holder));
    } else {
        let mut strips = Vec::new();
        for (x, y, w, h, corners) in pieces(&glass) {
            if w <= 0.5 || h <= 0.5 || blur <= 0. {
                continue;
            }
            // SAFETY: as above.
            let view: Retained<GlassView> =
                unsafe { msg_send![GlassView::alloc(mtm), initWithFrame: frame(x, y, w, h)] };
            view.setBlendingMode(NSVisualEffectBlendingMode::WithinWindow);
            view.setMaterial(if glass.dark {
                NSVisualEffectMaterial::HUDWindow
            } else {
                NSVisualEffectMaterial::Popover
            });
            view.setState(NSVisualEffectState::Active);
            view.setAppearance(appearance(glass.dark).as_deref());
            view.setWantsLayer(true);
            if let Some(layer) = view.layer() {
                layer.setCornerRadius(glass.radius as f64);
                layer.setMaskedCorners(corners);
                layer.setMasksToBounds(true);
            }
            container.addSubview_positioned_relativeTo(
                &view,
                NSWindowOrderingMode::Above,
                Some(&gpui_view),
            );
            strips.push(view);
        }
        // SAFETY: as above.
        let top: Retained<PassView> =
            unsafe { msg_send![PassView::alloc(mtm), initWithFrame: whole] };
        if let Some(rim) = glass.rim {
            rim_layer(&top, rim, glass.radius);
        }
        if let Some(card) = &glass.card {
            place_card(&top, &card_view(mtm, card, true));
        }
        container.addSubview_positioned_relativeTo(&top, NSWindowOrderingMode::Above, None);
        views.extend(strips.into_iter().map(|v| Retained::into_super(Retained::into_super(v))));
        views.push(Retained::into_super(top));
    }
    SHOWN.with_borrow_mut(|shown| {
        shown.insert(key.to_owned(), Shown { glass, blur, height, views });
    });
}

fn appearance(dark: bool) -> Option<Retained<NSAppearance>> {
    // SAFETY: AppKit's appearance name constants, always initialized.
    NSAppearance::appearanceNamed(unsafe {
        if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua }
    })
}

/// A 1px rounded border on `view`.
fn rim_layer(view: &NSView, color: Hsla, radius: f32) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius as f64);
        layer.setBorderWidth(1.);
        layer.setBorderColor(Some(&ns_color(color).CGColor()));
    }
}

/// Put `card` in the middle of `on`.
fn place_card(on: &NSView, card: &NSStackView) {
    let size = card.fittingSize();
    let area = on.bounds().size;
    card.setFrame(NSRect::new(
        NSPoint::new(
            ((area.width - size.width) / 2.).round(),
            ((area.height - size.height) / 2.).round(),
        ),
        size,
    ));
    on.addSubview(card);
}

fn ns_color(color: Hsla) -> Retained<NSColor> {
    let c = gpui::Rgba::from(color);
    NSColor::colorWithSRGBRed_green_blue_alpha(c.r as f64, c.g as f64, c.b as f64, c.a as f64)
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    weight: f64,
    color: Hsla,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    label.setTextColor(Some(&ns_color(color)));
    label
}

fn stack(
    mtm: MainThreadMarker,
    vertical: bool,
    spacing: f64,
    insets: NSEdgeInsets,
) -> Retained<NSStackView> {
    let stack = NSStackView::new(mtm);
    stack.setOrientation(if vertical {
        NSUserInterfaceLayoutOrientation::Vertical
    } else {
        NSUserInterfaceLayoutOrientation::Horizontal
    });
    stack.setAlignment(if vertical {
        NSLayoutAttribute::Leading
    } else {
        NSLayoutAttribute::CenterY
    });
    stack.setSpacing(spacing);
    stack.setEdgeInsets(insets);
    stack
}

/// A rounded box behind `view`: background, border and corner radius.
fn boxed(view: &NSView, background: Hsla, border: Hsla, radius: f64) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setBackgroundColor(Some(&ns_color(background).CGColor()));
        layer.setBorderColor(Some(&ns_color(border).CGColor()));
        layer.setBorderWidth(1.);
        layer.setCornerRadius(radius);
    }
}

/// The card: title, then a row per hint with the keys in a keycap.
/// `boxed`: on a card of its own (frosted glass); on Liquid Glass the text
/// sits right on the glass, as macOS lays it out.
fn card_view(mtm: MainThreadMarker, card: &Card, boxed_card: bool) -> Retained<NSStackView> {
    let insets = |v: f64, h: f64| NSEdgeInsets { top: v, left: h, bottom: v, right: h };
    // SAFETY: AppKit's font weight constants, always initialized.
    let (medium, regular) = unsafe { (NSFontWeightMedium, NSFontWeightRegular) };
    let view = stack(mtm, true, 9., insets(14., 18.));
    if let Some(title) = &card.title {
        view.addArrangedSubview(&label(mtm, title, 13., medium, card.text));
    }
    let key_bg = Hsla { a: 0.08, ..card.text };
    let key_border = Hsla { a: 0.2, ..card.text };
    for (keys, what) in &card.hints {
        let row = stack(mtm, false, 10., insets(0., 0.));
        let key = stack(mtm, false, 0., insets(2., 7.));
        key.addArrangedSubview(&label(mtm, keys, 11.5, medium, card.text));
        boxed(&key, key_bg, key_border, 6.);
        row.addArrangedSubview(&key);
        row.addArrangedSubview(&label(mtm, what, 11.5, regular, card.muted));
        view.addArrangedSubview(&row);
    }
    if boxed_card {
        boxed(&view, card.background, card.border, 12.);
    }
    view
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    // The window server's private calls for blurring what's behind a window,
    // as terminals with a blur setting use them (Alacritty, iTerm2).
    fn CGSMainConnectionID() -> i32;
    fn CGSSetWindowBackgroundBlurRadius(connection: i32, window: isize, radius: isize) -> i32;
}

/// Blur what's behind `window` (its see-through parts) by `radius` points;
/// 0 turns it off.
pub fn set_window_blur(window: &Window, radius: f32) {
    let Some((_, gpui_view)) = container(window) else { return };
    let Some(ns_window) = gpui_view.window() else { return };
    // SAFETY: both take plain integers; the connection is this process's own, and
    // the window number is a live window of ours.
    unsafe {
        CGSSetWindowBackgroundBlurRadius(
            CGSMainConnectionID(),
            ns_window.windowNumber(),
            radius.round() as isize,
        );
    }
}

/// Whether a glass with a card of keys is showing (⌘P's ghost): something
/// that takes the keys is up.
pub fn legend_shown() -> bool {
    SHOWN.with_borrow(|shown| shown.values().any(|s| s.glass.card.is_some()))
}

/// Take the glass called `key` away, if it's there.
pub fn hide(key: &str) {
    if let Some(shown) = SHOWN.with_borrow_mut(|shown| shown.remove(key)) {
        for view in &shown.views {
            view.removeFromSuperview();
        }
    }
}

/// The view GPUI draws into, and the container it sits in.
pub(crate) fn container(window: &Window) -> Option<(Retained<NSView>, Retained<NSView>)> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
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
            card: None,
        };
        let rects: Vec<_> =
            pieces(&glass).into_iter().map(|(x, y, w, h, _)| (x, y, w, h)).collect();
        assert_eq!(
            rects,
            vec![
                (0., 0., 100., 40.),
                (0., 60., 100., 40.),
                (0., 40., 30., 20.),
                (70., 40., 30., 20.)
            ]
        );
        let area: f32 = rects.iter().map(|r| r.2 * r.3).sum();
        assert_eq!(area, 100. * 100. - 40. * 20.);
    }
}
