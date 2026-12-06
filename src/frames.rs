//! Notices when the window has stopped drawing, and gets it drawing again.
//!
//! Three times the app has seemed frozen after the Mac woke on an external
//! monitor (T-y0yc). The third time (2026-11-24, 22:44) its main thread was
//! fine: it handled keys, and quit the moment it was asked. What had stopped
//! was the window drawing. GPUI then drew when the window's
//! `CAMetalDisplayLink` called back, and the link only does when it can hand
//! over a drawable for the display the layer is on. Around a wake displays
//! come and go (the system log said "invalid display identifier" on our main
//! thread). The fourth time (2026-11-25, 09:04) this module's report showed
//! the link attached, unpaused and asked for a frame, yet silent, even one
//! made two minutes after the wake: not a link GPUI forgot to start.
//!
//! It was GPUI's bug, not ours: its frame pacing moved to
//! `CAMetalDisplayLink` on 2026-10-29 (zed-industries/zed#65472), and Zed's
//! own windows froze the same way after a wake (#67004). Upstream replaced it
//! with the view's `CADisplayLink` (#67486, 2026-11-27), which AppKit keeps
//! on the right display itself. Until a wake on the external display is seen
//! to pass without a `frames-*.json` report (T-gz74), this still restarts the
//! app in place as a backstop, which keeps every conversation and terminal
//! running.
//!
//! So after a wake, a change of displays, or the window becoming visible, a
//! probe asks for a frame every [`EVERY`] for [`WATCH`]. When one hasn't come
//! in [`WAIT`] and AppKit says the window is visible, drawing has stopped:
//! - GPUI's account of the app (`App::debug_state`: the displays, the
//!   window's screen and scale, its frame source and whether it's attached;
//!   window titles left out) is kept for the report;
//! - GPUI's view is marked as needing display: AppKit has it draw at once,
//!   and GPUI stops and restarts its display link. That frame doesn't count:
//!   the check waits [`SETTLE`] and asks for one the restarted link must
//!   deliver;
//! - if none comes, the report goes to `frames-<time>.json` beside
//!   `app.log`, and the app restarts in place. Not in its first
//!   [`GRACE`]: a fresh start that's frozen too would restart for ever.
//!
//! Probes run only for a while after those events: nothing polls while the
//! displays stay as they are.

use std::{
    cell::Cell,
    rc::Rc,
    sync::LazyLock,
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
/// How long after a new display link before checking for frames: the
/// frame AppKit draws there and then doesn't show the link works.
const SETTLE: Duration = Duration::from_millis(500);
/// No restart this soon after the app started (or restarted).
const GRACE: Duration = Duration::from_secs(3 * 60);

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

#[derive(Default)]
struct Watching {
    /// Probe until then; `None` when no probe is running.
    until: Option<Instant>,
    /// What started this watch, for the log.
    why: &'static str,
    /// `HAL_FRAMES_TEST_AT`: how many probes still to count as missed.
    pretend_misses: u32,
    /// `HAL_FRAMES_TEST_AT`: restart even within [`GRACE`].
    test: bool,
}

impl Global for Watching {}

/// Watch `window` after wakes, display changes and the window becoming
/// visible.
pub fn start(window: AnyWindowHandle, cx: &mut App) {
    LazyLock::force(&STARTED);
    cx.on_system_wake(move |cx| watch(window, "this device woke", cx)).detach();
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
/// missed: 1 for a new link that works, 2 for one that doesn't, and so a
/// restart in place (allowed in a test however soon after starting).
pub fn test(window: AnyWindowHandle, misses: u32, cx: &mut App) {
    let watching = cx.default_global::<Watching>();
    watching.pretend_misses = misses;
    watching.test = true;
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
    // A window a new link fixed may stop again; once the app is
    // restarting, or nothing more can be done, there's no point probing.
    loop {
        let until = cx.update(|cx| cx.global::<Watching>().until);
        if until.is_none_or(|until| Instant::now() >= until) {
            return;
        }
        match frame(window, cx).await {
            Frame::Missed => {
                if !recover(window, cx).await {
                    return;
                }
            }
            Frame::Came | Frame::Hidden => {}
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

/// Drawing stopped: try a new display link, and if that doesn't bring
/// frames back, save the report and restart in place. Whether the window
/// is drawing again (`false`: restarting, or nothing more to do).
async fn recover(window: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    let (why, before) = cx.update(|cx| (cx.global::<Watching>().why, state(cx)));
    log!("[frames] the window stopped drawing after {why}: making a new display link");
    let Ok(Some((_, view))) = window.update(cx, |_, w, _| crate::ui::backdrop::container(w)) else {
        log!("[frames] couldn't reach the window's view");
        return false;
    };
    // Outside any window update: AppKit calls back into GPUI.
    view.setNeedsDisplay(true);
    drop(view);
    cx.background_executor().timer(SETTLE).await;
    let relinked = frame(window, cx).await;
    let after = cx.update(state);
    let drawing = relinked == Frame::Came;
    let may_restart = cx.update(|cx| cx.global::<Watching>().test) || STARTED.elapsed() >= GRACE;
    let restart = !drawing && relinked != Frame::Closed && may_restart;
    let outcome = if drawing {
        "drawing again with a new display link"
    } else if restart {
        "still silent with a new display link: restarting in place"
    } else if relinked == Frame::Closed {
        "the window closed"
    } else {
        "still silent with a new display link, but the app only just started: not restarting"
    };
    log!("[frames] {outcome}");
    let report = serde_json::json!({
        "why": why,
        "outcome": outcome,
        "relinked": format!("{relinked:?}"),
        "before": before,
        "after": after,
    });
    save(report).await;
    if restart {
        match cx.update(crate::handoff::restart) {
            Ok(()) => return false,
            Err(err) => log!("[frames] couldn't restart: {err}"),
        }
    }
    drawing
}

/// Write `report` to a new `frames-<time>.json`, off the main thread (disks
/// can be slow just after a wake), and wait until it's written: a restart
/// may follow.
async fn save(report: serde_json::Value) {
    let (done, written) = futures::channel::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new().name("frames-report".into()).spawn(move || {
        if let Some(path) = crate::stall::report_path("frames", "json") {
            let text = serde_json::to_string_pretty(&report).unwrap_or_default();
            match std::fs::write(&path, text) {
                Ok(()) => {
                    log!("[frames] saved {}", path.display());
                    crate::stall::prune(&path);
                }
                Err(err) => log!("[frames] couldn't save {}: {err}", path.display()),
            }
        }
        // Nobody waiting any more is fine.
        done.send(()).ok();
    });
    match spawned {
        Ok(_) => {
            // A thread that died before sending: carry on all the same.
            written.await.ok();
        }
        Err(err) => log!("[frames] couldn't save the report: {err}"),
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
