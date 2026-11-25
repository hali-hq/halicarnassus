//! The app's own motion (Settings → Appearance → Motion, `set-motion`):
//!
//! - **Windows** (⌘K, the mini-agent, Settings…) fade and settle in as they
//!   open and fade out as they close (`plugins::root`).
//! - **Panes** glide to where a drag moves them, rather than jump
//!   (`glide-nodes`, `plugins::view`).
//!
//! Each is short and ends by itself: while nothing changes, nothing moves
//! and nothing is drawn. Neither moves while macOS's Reduce motion is on
//! (`App::reduce_motion`, which GPUI's own animations, the spinner's pulse
//! among them, heed too).

use std::{cell::Cell, time::Duration};

use gpui::App;

thread_local! {
    static WINDOWS: Cell<bool> = const { Cell::new(true) };
    static PANES: Cell<bool> = const { Cell::new(false) };
}

/// How long a window takes to come in, and to go.
pub const WINDOW_OPEN: Duration = Duration::from_millis(160);
pub const WINDOW_CLOSE: Duration = Duration::from_millis(110);
/// How far a window rises as it comes in, in px.
pub const WINDOW_RISE: f32 = 10.;
/// How long a pane takes to glide to its new place.
pub const GLIDE: Duration = Duration::from_millis(180);

/// `set-motion`: which motion is on. Until a plugin says, windows move and
/// panes don't.
pub fn set(windows: bool, panes: bool) {
    WINDOWS.set(windows);
    PANES.set(panes);
}

/// Whether windows move as they open and close.
pub fn windows(cx: &App) -> bool {
    WINDOWS.get() && !cx.reduce_motion()
}

/// Whether panes glide to where a drag moves them.
pub fn panes(cx: &App) -> bool {
    PANES.get() && !cx.reduce_motion()
}

/// Take macOS's Reduce motion (System Settings → Accessibility → Display)
/// as it is now. GPUI redraws everything if it changed, so the spinner's
/// pulse stops or starts. Asked at launch and whenever the window comes to
/// the front, which is where someone who just changed it comes back to.
pub fn follow_system(cx: &mut App) {
    cx.set_reduce_motion(system_reduces_motion());
}

#[cfg(target_os = "macos")]
fn system_reduces_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
fn system_reduces_motion() -> bool {
    false
}

/// Fast, then settling: how far along (0–1) something moving for a fraction
/// `t` (0–1) of its time is.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    1. - (1. - t).powi(3)
}

/// Slow, then quick: for what's leaving.
pub fn ease_in(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings_start_at_rest_and_arrive() {
        for ease in [ease_out, ease_in] {
            assert_eq!(ease(0.), 0.);
            assert_eq!(ease(1.), 1.);
            assert_eq!(ease(2.), 1., "past the end stays there");
            assert!(ease(0.5) > 0. && ease(0.5) < 1.);
        }
        assert!(ease_out(0.5) > 0.5, "out is ahead of linear");
        assert!(ease_in(0.5) < 0.5, "in is behind it");
    }
}
