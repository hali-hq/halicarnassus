//! Notices when the window has stopped drawing, and gets it drawing again.
//!
//! Three times the app has seemed frozen after the Mac woke on an external
//! monitor (T-y0yc). The third time (2026-11-24, 22:44) its main thread was
//! fine: it handled keys, and quit the moment it was asked. What had stopped
//! was the window drawing. GPUI draws when the window's display link fires,
//! and a link belongs to a display. Around a wake displays come and go (the
//! system log said "invalid display identifier" on our main thread), and a
//! link started then, or stopped then and never started again, leaves the
//! window showing its last frame while everything behind it works.
//!
//! So after a wake, a change of displays, or the window becoming visible, a
//! probe asks for a frame every [`EVERY`] for [`WATCH`]. When one hasn't come
//! in [`WAIT`] and AppKit says the window is visible, drawing has stopped:
//! - GPUI's account of the app (`App::debug_state`: the displays, the
//!   window's screen and scale, its frame source and whether it's attached;
//!   window titles left out) goes to `frames-<time>.json` beside `app.log`;
//! - the view is marked as needing display, as GPUI does itself to force a
//!   frame. AppKit then has it draw at once, and GPUI starts a new display
//!   link for the screen the window is on now;
//! - whether frames came back goes in the log and the file.
//!
//! Probes run only for a while after those events: nothing polls while the
//! displays stay as they are.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, App, AsyncApp, Global, Window};
use objc2_app_kit::NSWindowOcclusionState;

/// How often a probe asks for a frame.
const EVERY: Duration = Duration::from_secs(2);
/// How long a frame may take to come before drawing counts as stopped.
const WAIT: Duration = Duration::from_secs(2);
/// How long after a wake or display change the probes go on.
const WATCH: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Watching {
    /// Probe until then; `None` when no probe is running.
    until: Option<Instant>,
    /// What started this watch, for the log.
    why: &'static str,
    /// `HAL_FRAMES_TEST`: count the next probe as missed.
    pretend_missed: bool,
}

impl Global for Watching {}

/// Watch `window` after wakes, display changes and the window becoming
/// visible.
pub fn start(window: AnyWindowHandle, cx: &mut App) {
    cx.on_system_wake(move |cx| watch(window, "the Mac woke", cx)).detach();
    cx.observe_displays(move |_, cx| watch(window, "the displays changed", cx)).detach();
    let observed = window.update(cx, |_, w, _| {
        w.observe_window_visibility(move |visibility, _, cx| {
            if visibility.is_visible() {
                watch(window, "the window became visible", cx);
            }
        })
        .detach();
    });
    if let Err(err) = observed {
        log!("[frames] couldn't watch the window: {err}");
    }
}

/// `HAL_FRAMES_TEST`: watch now, and count the first probe as missed, to
/// try the report and the restart.
pub fn test(window: AnyWindowHandle, cx: &mut App) {
    cx.default_global::<Watching>().pretend_missed = true;
    watch(window, "a test (HAL_FRAMES_TEST)", cx);
}

fn watch(window: AnyWindowHandle, why: &'static str, cx: &mut App) {
    let watching = cx.default_global::<Watching>();
    let running = watching.until.is_some();
    watching.until = Some(Instant::now() + WATCH);
    watching.why = why;
    if running {
        return;
    }
    cx.spawn(async move |cx| {
        probe_until_done(window, cx).await;
        cx.update(|cx| cx.global_mut::<Watching>().until = None);
    })
    .detach();
}

async fn probe_until_done(window: AnyWindowHandle, cx: &mut AsyncApp) {
    // One report per watch: a window that won't draw again stays reported.
    let mut reported = false;
    loop {
        let until = cx.update(|cx| cx.global::<Watching>().until);
        if until.is_none_or(|until| Instant::now() >= until) {
            return;
        }
        match frame(window, cx).await {
            Frame::Missed if !reported => {
                reported = true;
                restart(window, cx).await;
            }
            // Drawing, can't be seen, or already reported.
            Frame::Came | Frame::Hidden | Frame::Missed => {}
            Frame::Closed => return,
        }
        cx.background_executor().timer(EVERY).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Came,
    Missed,
    /// AppKit says the window can't be seen: no frames are due.
    Hidden,
    Closed,
}

/// Ask for a frame and wait [`WAIT`] for it.
async fn frame(window: AnyWindowHandle, cx: &mut AsyncApp) -> Frame {
    let came = Rc::new(Cell::new(false));
    // A test counts the window as visible too: test instances often run
    // with the screen asleep.
    let pretend = cx.update(|cx| cx.global::<Watching>().pretend_missed);
    let asked = window.update(cx, |_, w, _| {
        if !visible(w) && !pretend {
            return false;
        }
        let came = came.clone();
        w.on_next_frame(move |_, _| came.set(true));
        true
    });
    match asked {
        Err(_) => return Frame::Closed,
        Ok(false) => return Frame::Hidden,
        Ok(true) => {}
    }
    cx.background_executor().timer(WAIT).await;
    cx.update(|cx| cx.global_mut::<Watching>().pretend_missed = false);
    match window.update(cx, |_, w, _| visible(w) || pretend) {
        Err(_) => Frame::Closed,
        Ok(false) => Frame::Hidden,
        Ok(true) if came.get() && !pretend => Frame::Came,
        Ok(true) => Frame::Missed,
    }
}

/// Drawing stopped: save GPUI's account of it, kick the view, and see
/// whether frames come back.
async fn restart(window: AnyWindowHandle, cx: &mut AsyncApp) {
    let (why, before) = cx.update(|cx| (cx.global::<Watching>().why, state(cx)));
    log!("[frames] the window stopped drawing after {why}: asking AppKit to draw it again");
    let kicked = window.update(cx, |_, w, _| kick(w)).unwrap_or(false);
    let after = frame(window, cx).await;
    let recovered = after == Frame::Came;
    match (kicked, recovered) {
        (_, true) => log!("[frames] it's drawing again"),
        (false, false) => log!("[frames] couldn't reach the window's view to restart it"),
        (true, false) => log!("[frames] still not drawing after the restart"),
    }
    let after_state = cx.update(state);
    let report = serde_json::json!({
        "why": why,
        "restart_asked": kicked,
        "drawing_again": recovered,
        "before": before,
        "after": after_state,
    });
    // Off the main thread: writing can be slow just after a wake.
    let written = std::thread::Builder::new().name("frames-report".into()).spawn(move || {
        let Some(path) = crate::stall::report_path("frames", "json") else {
            return;
        };
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        match std::fs::write(&path, text) {
            Ok(()) => {
                log!("[frames] saved {}", path.display());
                crate::stall::prune(&path);
            }
            Err(err) => log!("[frames] couldn't save {}: {err}", path.display()),
        }
    });
    if let Err(err) = written {
        log!("[frames] couldn't save the report: {err}");
    }
}

/// GPUI's account of the app, without window titles (a thread's name can
/// be one).
fn state(cx: &mut App) -> serde_json::Value {
    let mut state = cx.debug_state();
    if let Some(windows) = state.get_mut("windows").and_then(|w| w.as_array_mut()) {
        for window in windows {
            if let Some(window) = window.as_object_mut() {
                window.remove("title");
            }
        }
    }
    state
}

/// Whether AppKit says any of the window can be seen. GPUI keeps its own
/// copy of this, which a missed notification could leave wrong.
fn visible(window: &Window) -> bool {
    crate::ui::backdrop::container(window)
        .and_then(|(_, view)| view.window())
        .is_some_and(|w| w.occlusionState().contains(NSWindowOcclusionState::Visible))
}

/// Mark the view GPUI draws into as needing display. Whether there was one.
fn kick(window: &Window) -> bool {
    let Some((_, view)) = crate::ui::backdrop::container(window) else {
        return false;
    };
    view.setNeedsDisplay(true);
    true
}
