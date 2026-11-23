//! Sliders (`host.sliders`): a plugin's node whose click action starts with
//! a registered prefix is drawn as a track with a thumb, at the stop its
//! action names. The view (`view.rs`) wires pointer and keys to it; this is
//! the drawing and the arithmetic.

use std::{cell::Cell, rc::Rc};

use gpui::{
    Bounds, Div, ParentElement as _, Pixels, Styled as _, canvas, div, prelude::FluentBuilder as _,
    px, relative,
};

use crate::ui::theme;

/// How far the track stays from the box's sides, so the thumb fits at
/// either end.
const INSET: f32 = 8.;
const THUMB: f32 = 16.;
const TRACK: f32 = 4.;
const TICK: f32 = 4.;
/// Stops are marked on the track up to this many (more would be a blur).
const MAX_TICKS: u32 = 24;

/// Where the track is, as last laid out (window pixels): pointer positions
/// are read against it.
pub type TrackBounds = Rc<Cell<Option<Bounds<Pixels>>>>;

/// The stop nearest `x` on a track at `bounds` with `stops` stops.
pub fn stop_at(x: Pixels, bounds: Bounds<Pixels>, stops: u32) -> u32 {
    let width = f32::from(bounds.size.width);
    let last = stops.saturating_sub(1);
    if width <= 0. || last == 0 {
        return 0;
    }
    let fraction = (f32::from(x - bounds.origin.x) / width).clamp(0., 1.);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "in 0..=last, so the cast neither truncates nor wraps"
    )]
    let stop = (fraction * last as f32).round() as u32;
    stop.min(last)
}

/// The stop a key moves to from `stop`: arrows step, Page Up/Down move a
/// tenth of the way (at least a step), Home and End go to the ends. `None`:
/// not a slider key.
pub fn key_stop(key: &str, stop: u32, stops: u32) -> Option<u32> {
    let last = stops.saturating_sub(1);
    let page = (stops / 10).max(1);
    let next = match key {
        "left" | "down" => stop.saturating_sub(1),
        "right" | "up" => stop + 1,
        "pagedown" => stop.saturating_sub(page),
        "pageup" => stop + page,
        "home" => 0,
        "end" => last,
        _ => return None,
    };
    Some(next.min(last))
}

/// The track, its filled part, the stops' ticks and the thumb, for a
/// slider at `stop` of `stops`, filling the slider's box. Records where the
/// track is laid out in `bounds`.
pub fn track(stop: u32, stops: u32, focused: bool, bounds: TrackBounds) -> Div {
    let last = stops.saturating_sub(1).max(1);
    #[allow(clippy::cast_precision_loss, reason = "a slider has few stops")]
    let at = |stop: u32| stop.min(last) as f32 / last as f32;
    let fraction = at(stop);
    let bar = |d: Div| {
        d.absolute()
            .top(relative(0.5))
            .mt(px(-TRACK / 2.))
            .h(px(TRACK))
            .rounded_full()
    };
    let ticks = (stops <= MAX_TICKS).then(|| {
        (stop + 1..stops).map(|s| {
            div()
                .absolute()
                .left(relative(at(s)))
                .ml(px(-TICK / 2.))
                .top(relative(0.5))
                .mt(px(-TICK / 2.))
                .size(px(TICK))
                .rounded_full()
                .bg(theme::text_faint())
        })
    });
    let thumb = div()
        .absolute()
        .left(relative(fraction))
        .ml(px(-THUMB / 2.))
        .top(relative(0.5))
        .mt(px(-THUMB / 2.))
        .size(px(THUMB))
        .rounded_full()
        .bg(theme::text())
        .border_2()
        .border_color(theme::accent())
        // Has the keyboard: a soft ring around it.
        .when(focused, |d| {
            d.shadow(vec![gpui::BoxShadow {
                color: theme::accent_soft(),
                offset: gpui::point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(4.),
                inset: false,
            }])
        });
    let measure = canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| ())
        .absolute()
        .top_0()
        .left_0()
        .size_full();
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(INSET))
        .right(px(INSET))
        .child(bar(div()).left_0().right_0().bg(theme::border_strong()))
        .child(
            bar(div())
                .left_0()
                .w(relative(fraction))
                .bg(theme::accent()),
        )
        .children(ticks.into_iter().flatten())
        .child(thumb)
        .child(measure)
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    fn track_at(x: f32, width: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(0.)),
            size: size(px(width), px(20.)),
        }
    }

    #[test]
    fn a_pointer_picks_the_nearest_stop() {
        let b = track_at(100., 200.);
        assert_eq!(stop_at(px(100.), b, 5), 0);
        assert_eq!(stop_at(px(124.), b, 5), 0);
        assert_eq!(stop_at(px(126.), b, 5), 1);
        assert_eq!(stop_at(px(300.), b, 5), 4);
        // Past either end: the end.
        assert_eq!(stop_at(px(0.), b, 5), 0);
        assert_eq!(stop_at(px(900.), b, 5), 4);
        // Nothing to pick from.
        assert_eq!(stop_at(px(150.), track_at(0., 0.), 5), 0);
        assert_eq!(stop_at(px(150.), b, 1), 0);
    }

    #[test]
    fn keys_step_page_and_jump_within_the_ends() {
        assert_eq!(key_stop("right", 3, 8), Some(4));
        assert_eq!(key_stop("up", 7, 8), Some(7));
        assert_eq!(key_stop("left", 0, 8), Some(0));
        assert_eq!(key_stop("down", 3, 8), Some(2));
        assert_eq!(key_stop("pageup", 3, 8), Some(4));
        assert_eq!(key_stop("pageup", 10, 100), Some(20));
        assert_eq!(key_stop("pagedown", 5, 100), Some(0));
        assert_eq!(key_stop("home", 5, 8), Some(0));
        assert_eq!(key_stop("end", 0, 8), Some(7));
        assert_eq!(key_stop("a", 0, 8), None);
    }
}
