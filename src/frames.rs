//! Notices when the window has stopped drawing, and gets it drawing again.
//!
//! Three times the app has seemed frozen after the Mac woke on an external
//! monitor (T-y0yc). The third time (2026-11-24, 22:44) its main thread was
//! fine: it handled keys, and quit the moment it was asked. What had stopped
//! was the window drawing. GPUI draws when the window's `CAMetalDisplayLink`
//! calls back, and the link only does when it can hand over a drawable for
//! the display the layer is on. Around a wake displays come and go (the
//! system log said "invalid display identifier" on our main thread). The
//! fourth time (2026-11-25, 09:04) this module's report showed the link
//! attached, unpaused and asked for a frame, yet silent, even one made two
//! minutes after the wake: not a link GPUI forgot to start.
//!
//! So after a wake, a change of displays, or the window becoming visible, a
//! probe asks for a frame every [`EVERY`] for [`WATCH`]. When one hasn't come
//! in [`WAIT`] and AppKit says the window is visible, drawing has stopped:
//! - GPUI's account of the app (`App::debug_state`: the displays, the
//!   window's screen and scale, its frame source and whether it's attached;
//!   window titles left out) is kept for the report;
//! - each [`Remedy`] is tried in turn, gentlest first, until frames come
//!   again: a new display link, new drawables (a point wider and back), the
//!   window hidden and shown. A remedy's own frame doesn't count: the check
//!   waits [`SETTLE`] and asks for one the link must deliver;
//! - what each did, and GPUI's account after it, go in `frames-<time>.json`
//!   beside `app.log`, and the log says which one worked.
//!
//! Probes run only for a while after those events: nothing polls while the
//! displays stay as they are.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, App, AsyncApp, Global, Window};
use objc2_app_kit::{NSView, NSWindowOcclusionState};

/// How often a probe asks for a frame.
const EVERY: Duration = Duration::from_secs(2);
/// How long a frame may take to come before drawing counts as stopped.
const WAIT: Duration = Duration::from_secs(2);
/// How long after a wake or display change the probes go on.
const WATCH: Duration = Duration::from_secs(60);
/// The most restarts in one watch.
const RESTARTS: u32 = 3;

#[derive(Default)]
struct Watching {
    /// Probe until then; `None` when no probe is running.
    until: Option<Instant>,
    /// What started this watch, for the log.
    why: &'static str,
    /// `HAL_FRAMES_TEST_AT`: how many probes still to count as missed.
    pretend_misses: u32,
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

/// `HAL_FRAMES_TEST_AT`: watch now, and count the next `misses` probes as
/// missed, to try the report and that many remedies (the first probe, then
/// one per remedy).
pub fn test(window: AnyWindowHandle, misses: u32, cx: &mut App) {
    cx.default_global::<Watching>().pretend_misses = misses;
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
    // A window that drew again may stop again; one nothing fixed stays
    // reported. At most [`RESTARTS`] a watch.
    let mut restarts = 0;
    let mut gave_up = false;
    loop {
        let until = cx.update(|cx| cx.global::<Watching>().until);
        if until.is_none_or(|until| Instant::now() >= until) {
            return;
        }
        match frame(window, cx).await {
            Frame::Missed if !gave_up && restarts < RESTARTS => {
                restarts += 1;
                gave_up = !restart(window, cx).await;
            }
            // Drawing, can't be seen, or already reported.
            Frame::Came | Frame::Hidden | Frame::Missed => {}
            Frame::Closed => return,
        }
        cx.background_executor().timer(EVERY).await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    let pretend = cx.update(|cx| cx.global::<Watching>().pretend_misses > 0);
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
    if pretend {
        cx.update(|cx| cx.global_mut::<Watching>().pretend_misses -= 1);
    }
    match window.update(cx, |_, w, _| visible(w) || pretend) {
        Err(_) => Frame::Closed,
        Ok(false) => Frame::Hidden,
        Ok(true) if came.get() && !pretend => Frame::Came,
        Ok(true) => Frame::Missed,
    }
}

/// A way to get a silent window drawing again, gentlest first.
#[derive(Clone, Copy, Debug)]
enum Remedy {
    /// Mark GPUI's view as needing display: AppKit has it draw at once and
    /// GPUI replaces its display link with a new one.
    Relink,
    /// Make the window a point wider and back: the layer's drawables are
    /// made anew at the new size, should the old ones be stuck.
    Resize,
    /// Take the window off screen and put it back: AppKit tells GPUI it's
    /// hidden and visible again, which stops and starts its link.
    Reorder,
}

impl Remedy {
    const ALL: [Self; 3] = [Self::Relink, Self::Resize, Self::Reorder];

    fn name(self) -> &'static str {
        match self {
            Self::Relink => "a new display link",
            Self::Resize => "resizing by a point",
            Self::Reorder => "hiding and showing the window",
        }
    }

    /// Apply it to GPUI's view. AppKit calls back into GPUI while it does,
    /// so this runs outside any window update.
    fn apply(self, view: &NSView) {
        match self {
            Self::Relink => view.setNeedsDisplay(true),
            Self::Resize => {
                if let Some(window) = view.window() {
                    let frame = window.frame();
                    let mut wider = frame;
                    wider.size.width += 1.;
                    window.setFrame_display(wider, true);
                    window.setFrame_display(frame, true);
                }
            }
            Self::Reorder => {
                if let Some(window) = view.window() {
                    let key = window.isKeyWindow();
                    window.orderOut(None);
                    if key {
                        window.makeKeyAndOrderFront(None);
                    } else {
                        window.orderFront(None);
                    }
                }
            }
        }
    }
}

/// How long after a remedy before checking for frames: the frame AppKit
/// draws there and then doesn't show the link works.
const SETTLE: Duration = Duration::from_millis(500);

/// Drawing stopped: save GPUI's account of it, then try each [`Remedy`]
/// until frames come again, noting what each did. Whether one worked.
async fn restart(window: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    let (why, before) = cx.update(|cx| (cx.global::<Watching>().why, state(cx)));
    log!("[frames] the window stopped drawing after {why}: trying to restart it");
    let mut tried = Vec::new();
    let mut fixed_by = None;
    for remedy in Remedy::ALL {
        let Ok(Some(view)) = window.update(cx, |_, w, _| crate::ui::backdrop::container(w)) else {
            log!("[frames] couldn't reach the window's view");
            break;
        };
        remedy.apply(&view.1);
        drop(view);
        cx.background_executor().timer(SETTLE).await;
        let result = frame(window, cx).await;
        let drawing = result == Frame::Came;
        tried.push(serde_json::json!({
            "remedy": format!("{remedy:?}"),
            "result": format!("{result:?}"),
            "state": cx.update(state),
        }));
        if drawing {
            fixed_by = Some(remedy);
            break;
        }
        if result == Frame::Closed {
            break;
        }
    }
    match fixed_by {
        Some(remedy) => log!("[frames] drawing again after {}", remedy.name()),
        None => log!("[frames] nothing got the window drawing again"),
    }
    let report = serde_json::json!({
        "why": why,
        "fixed_by": fixed_by.map(|r| format!("{r:?}")),
        "before": before,
        "tried": tried,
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
    fixed_by.is_some()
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
