//! The picture that covers the window while the app restarts in place.
//!
//! The `exec` takes the app's window with it, and the new build opens another.
//! Just before, the old build draws the window one last time, saves the picture
//! and starts `hal-curtain` (`src/bin/hal-curtain.rs`), which shows it in a
//! window of its own at the same place. The new build opens its window under
//! it, and once that window has drawn its first real frame, it closes the
//! helper's stdin and the picture fades away. The picture carries a
//! "Restarting…" pill in the middle of the window: the window draws it only in
//! the frame the picture is taken from, so it goes when the picture does. If
//! anything gets in the way (no
//! helper next to the binary, a full-screen or hidden window), the restart
//! shows the "Restarting…" screen instead, as before.
//!
//! The helper is the app's child, and stays so across the `exec` (same
//! process), so the new build reaps it. If the new build dies first, the
//! helper's stdin closes and it goes too; if it never says it's drawing, the
//! helper gives up by itself after a few seconds.

use std::{
    cell::Cell,
    io::{BufRead as _, BufReader, Write as _},
    os::fd::{AsRawFd as _, RawFd},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use gpui::{App, AsyncApp, Bounds, Pixels};
use serde::{Deserialize, Serialize};

use crate::claude::session::{readable, set_cloexec};

/// The longest the helper gets to put the picture on screen.
const SHOW_TIMEOUT: Duration = Duration::from_millis(1500);
/// From the new build's first real frame to taking the picture away: time
/// for that frame to reach the screen.
const LIFT_DELAY: Duration = Duration::from_millis(50);

/// The curtain as the next build gets it: the helper, and the write end of
/// its stdin (closing it takes the picture away).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct CurtainHandoff {
    pid: i32,
    fd: RawFd,
    /// The picture's window, for the new window to open under it.
    #[serde(default)]
    window: isize,
}

/// The curtain this build was handed, until it's lifted.
static UP: Mutex<Option<CurtainHandoff>> = Mutex::new(None);

/// The "Restarting…" pill, which the window draws only into the picture.
#[derive(Clone, Copy, Default)]
enum Pill {
    #[default]
    Off,
    /// The picture is being drawn: the window shows the pill.
    Wanted,
    /// ...and laid it out here, in window points.
    At(Bounds<Pixels>),
}

thread_local! {
    static PILL: Cell<Pill> = const { Cell::new(Pill::Off) };
}

/// Whether the window draws the "Restarting…" pill: only in the frame the
/// picture is taken from.
pub fn pill_shown() -> bool {
    !matches!(PILL.get(), Pill::Off)
}

/// Where the window laid out the pill this frame, in window points.
pub fn pill_laid_out(bounds: Bounds<Pixels>) {
    if pill_shown() {
        PILL.set(Pill::At(bounds));
    }
}

/// A curtain the old build has put up.
pub struct Raised {
    child: Child,
    window: isize,
}

impl Raised {
    /// Keep it up across the `exec`: its stdin stays open in the new build.
    pub fn hand_over(&self) -> Option<CurtainHandoff> {
        let fd = self.child.stdin.as_ref()?.as_raw_fd();
        set_cloexec(fd, false);
        let pid = i32::try_from(self.child.id()).ok()?;
        Some(CurtainHandoff { pid, fd, window: self.window })
    }

    /// The restart didn't happen: take the picture away.
    pub fn lower(mut self) {
        drop(self.child.stdin.take());
        reap(self.child);
    }
}

/// Put a picture of the window over it, for the restart. `None` (and why, in
/// the log) if it can't; then the caller shows the restart screen instead.
pub async fn raise(cx: &mut AsyncApp) -> Option<Raised> {
    let started = Instant::now();
    match try_raise(cx).await {
        Ok(raised) => {
            log!("[handoff] curtain up in {} ms", started.elapsed().as_millis());
            Some(raised)
        }
        Err(err) => {
            log!("[handoff] no curtain ({err}); showing the restart screen");
            None
        }
    }
}

async fn try_raise(cx: &mut AsyncApp) -> Result<Raised, String> {
    let helper = helper().ok_or("there's no hal-curtain next to the app")?;
    let window = cx.update(|cx| cx.windows().first().copied()).ok_or("there's no window")?;
    let place = window
        .update(cx, |_, window, _| placement(window))
        .map_err(|_| "the window is gone".to_owned())??;
    // Started first (off the main thread), so it gets going while the
    // picture is drawn.
    let mut command = Command::new(&helper);
    command
        .args([place.x, place.y, place.width, place.height].map(|n| n.to_string()))
        .arg(if place.in_front { "float" } else { "normal" })
        .arg(place.number.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = cx
        .background_executor()
        .spawn(async move { command.spawn() })
        .await
        .map_err(|err| format!("couldn't start {}: {err}", helper.display()))?;
    match show(&mut child, window, cx).await {
        Ok(number) => Ok(Raised { child, window: number }),
        Err(err) => {
            let _ = child.kill();
            reap(child);
            Err(err)
        }
    }
}

/// Draw the window, hand the picture to the helper and wait for it to be on
/// screen.
async fn show(
    child: &mut Child,
    window: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<isize, String> {
    let (mut image, pill) = draw_with_pill(window, cx)?;
    let scale = window
        .update(cx, |_, window, _| image.width() as f32 / window.viewport_size().width.as_f32())
        .unwrap_or(1.);
    // Web pages are native views, painted into the picture after: keep the
    // pill over them.
    let pill = pill.and_then(|bounds| PillPixels::cut(&image, bounds, scale));
    crate::dev::paste_pages(window, &mut image, cx).await;
    if let Some(pill) = pill {
        pill.put_back(&mut image);
    }
    let path = picture_path();
    let (width, height) = image.dimensions();
    let target = path.clone();
    cx.background_executor()
        .spawn(async move { std::fs::write(&target, image.as_raw()) })
        .await
        .map_err(|err| format!("can't write {}: {err}", path.display()))?;
    let result = match child.stdin.as_mut() {
        Some(stdin) => match writeln!(stdin, "{} {width} {height}", path.display())
            .and_then(|()| stdin.flush())
        {
            Ok(()) => shown(child, cx).await,
            Err(err) => Err(format!("the helper quit early: {err}")),
        },
        None => Err("the helper has no stdin".into()),
    };
    // Read by now (or never will be). It's big: don't leave it lying around.
    let _ = std::fs::remove_file(&path);
    result
}

/// Draw the window with the "Restarting…" pill in the middle; the picture,
/// and where the pill went.
fn draw_with_pill(
    window: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<(image::RgbaImage, Option<Bounds<Pixels>>), String> {
    PILL.set(Pill::Wanted);
    let image = crate::dev::render_window(window, cx);
    let bounds = match PILL.take() {
        Pill::At(bounds) => Some(bounds),
        Pill::Off | Pill::Wanted => None,
    };
    // The pill is only for the picture: the window's next frame goes without
    // it (it shows if the restart doesn't happen). A window that's gone has
    // nothing to redraw.
    let _ = window.update(cx, |_, window, _| window.refresh());
    Ok((image?, bounds))
}

/// The pill's pixels, cut out of the window's picture before the web pages
/// are painted in, to put back over them.
struct PillPixels {
    x: u32,
    y: u32,
    pixels: image::RgbaImage,
}

impl PillPixels {
    /// The pill at `bounds` (window points; `scale` pixels to a point) in
    /// `image`. `None` if it's empty or off the picture.
    fn cut(image: &image::RgbaImage, bounds: Bounds<Pixels>, scale: f32) -> Option<Self> {
        let to_px = |v: Pixels| (v.as_f32() * scale).round().max(0.) as u32;
        let (x, y) = (to_px(bounds.origin.x), to_px(bounds.origin.y));
        let width = to_px(bounds.size.width).min(image.width().saturating_sub(x));
        let height = to_px(bounds.size.height).min(image.height().saturating_sub(y));
        if width == 0 || height == 0 {
            return None;
        }
        let pixels = image::imageops::crop_imm(image, x, y, width, height).to_image();
        Some(Self { x, y, pixels })
    }

    /// Paint the pill back into `image`: its rounded shape, not the corners
    /// outside it.
    fn put_back(&self, image: &mut image::RgbaImage) {
        let (width, height) = (self.pixels.width() as f32, self.pixels.height() as f32);
        let radius = width.min(height) / 2.;
        for (px, py, pixel) in self.pixels.enumerate_pixels() {
            // The pixel's centre, against the nearest point of the rectangle
            // the rounded ends are drawn around.
            let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
            let dx = cx - cx.clamp(radius, width - radius);
            let dy = cy - cy.clamp(radius, height - radius);
            if dx * dx + dy * dy <= radius * radius {
                image.put_pixel(self.x + px, self.y + py, *pixel);
            }
        }
    }
}

/// Wait for the helper to say its window is on screen; its window number.
async fn shown(child: &mut Child, cx: &mut AsyncApp) -> Result<isize, String> {
    let out = child.stdout.take().ok_or("the helper has no stdout")?;
    let deadline = Instant::now() + SHOW_TIMEOUT;
    while !readable(out.as_raw_fd(), 0).map_err(|err| err.to_string())? {
        if Instant::now() > deadline {
            return Err("the helper didn't show its window in time".into());
        }
        cx.background_executor().timer(Duration::from_millis(5)).await;
    }
    let mut line = String::new();
    BufReader::new(out).read_line(&mut line).map_err(|err| err.to_string())?;
    line.trim()
        .strip_prefix("shown ")
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| "the helper quit before showing its window".into())
}

/// `hal-curtain`: next to the binary (a build in `target/`), or in the
/// bundle's `Contents/Helpers`.
fn helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join("hal-curtain"), dir.join("../Helpers/hal-curtain")]
        .into_iter()
        .find(|path| path.is_file())
}

fn picture_path() -> PathBuf {
    crate::store::data_dir().join("restart-curtain.rgba")
}

/// Where the window is, in AppKit's screen points.
struct Placement {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    /// The app is in front: keep the picture above the new window as it opens.
    in_front: bool,
    /// The window's number, to sit just above it otherwise.
    number: isize,
}

#[cfg(target_os = "macos")]
fn placement(window: &gpui::Window) -> Result<Placement, String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    // A full-screen window has a space of its own, which the new window
    // re-enters with an animation the picture can't cover.
    if window.is_fullscreen() {
        return Err("the window is full screen".into());
    }
    let (_, view) = crate::ui::backdrop::container(window).ok_or("there's no native window")?;
    let ns_window = view.window().ok_or("there's no native window")?;
    if !ns_window.isVisible() || ns_window.isMiniaturized() {
        return Err("the window isn't on screen".into());
    }
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let frame = ns_window.frame();
    Ok(Placement {
        x: frame.origin.x,
        y: frame.origin.y,
        width: frame.size.width,
        height: frame.size.height,
        in_front: NSApplication::sharedApplication(mtm).isActive(),
        number: ns_window.windowNumber(),
    })
}

#[cfg(not(target_os = "macos"))]
fn placement(_: &gpui::Window) -> Result<Placement, String> {
    Err("only on macOS".into())
}

// ---- The new build -------------------------------------------------------------------

/// Take over the curtain the previous build put up (from the handoff).
pub fn adopt(curtain: Option<CurtainHandoff>) {
    if let Some(curtain) = curtain {
        set_cloexec(curtain.fd, true);
        *UP.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(curtain);
    }
}

/// The new window has opened without focus (the app wasn't in front): put it
/// under the picture, which sits where the old window was among other apps'
/// windows. (In front, the picture floats above it anyway.)
pub fn opened_behind(window: &gpui::Window) {
    let Some(curtain) = *UP.lock().unwrap_or_else(std::sync::PoisonError::into_inner) else {
        return;
    };
    #[cfg(target_os = "macos")]
    if let Some(ns_window) =
        crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
    {
        ns_window
            .orderWindow_relativeTo(objc2_app_kit::NSWindowOrderingMode::Below, curtain.window);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, curtain);
}

/// The window has drawn a real frame: take the picture away (once).
pub fn lift(cx: &mut App) {
    let Some(curtain) = UP.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(LIFT_DELAY).await;
        // SAFETY: the handoff gave us this descriptor, and nothing else in
        // this process uses it.
        unsafe { libc::close(curtain.fd) };
        super::mark("curtain lifted");
        let pid = curtain.pid;
        let _ = std::thread::Builder::new().name("curtain-wait".into()).spawn(move || {
            let mut status = 0;
            // SAFETY: plain syscall; the helper is this process's child (it
            // was started before the `exec`).
            while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
        });
    })
    .detach();
}

/// Wait for a helper we started, off the main thread.
fn reap(mut child: Child) {
    let _ = std::thread::Builder::new().name("curtain-wait".into()).spawn(move || {
        let _ = child.wait();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handoff_without_the_window_number_still_reads() {
        let curtain: CurtainHandoff = serde_json::from_str(r#"{"pid":12,"fd":7}"#).unwrap();
        assert_eq!((curtain.pid, curtain.fd, curtain.window), (12, 7, 0));
    }

    const PILL: image::Rgba<u8> = image::Rgba([1, 2, 3, 255]);
    const PAGE: image::Rgba<u8> = image::Rgba([9, 9, 9, 255]);

    #[test]
    fn the_pill_goes_back_over_a_page_painted_in_after() {
        let mut image = image::RgbaImage::from_pixel(40, 20, PILL);
        // 10×4 points at (5, 3), 2 pixels a point: 20×8 pixels at (10, 6).
        let bounds = Bounds::new(
            gpui::point(gpui::px(5.), gpui::px(3.)),
            gpui::size(gpui::px(10.), gpui::px(4.)),
        );
        let pill = PillPixels::cut(&image, bounds, 2.).unwrap();
        assert_eq!((pill.x, pill.y, pill.pixels.dimensions()), (10, 6, (20, 8)));
        image.pixels_mut().for_each(|p| *p = PAGE);
        pill.put_back(&mut image);
        // The middle and the ends' middles are the pill again...
        assert_eq!(*image.get_pixel(20, 10), PILL);
        assert_eq!(*image.get_pixel(10, 10), PILL);
        assert_eq!(*image.get_pixel(29, 9), PILL);
        // ...the corners outside its rounded ends, and everything around it,
        // stay the page.
        assert_eq!(*image.get_pixel(10, 6), PAGE);
        assert_eq!(*image.get_pixel(29, 13), PAGE);
        assert_eq!(*image.get_pixel(9, 10), PAGE);
        assert_eq!(*image.get_pixel(30, 10), PAGE);
    }

    #[test]
    fn a_pill_off_the_picture_is_cut_to_it_or_skipped() {
        let image = image::RgbaImage::from_pixel(10, 10, PILL);
        let at = |x: f32, w: f32| {
            Bounds::new(
                gpui::point(gpui::px(x), gpui::px(0.)),
                gpui::size(gpui::px(w), gpui::px(4.)),
            )
        };
        let pill = PillPixels::cut(&image, at(6., 10.), 1.).unwrap();
        assert_eq!(pill.pixels.dimensions(), (4, 4));
        assert!(PillPixels::cut(&image, at(12., 4.), 1.).is_none());
        assert!(PillPixels::cut(&image, at(0., 0.), 1.).is_none());
    }
}
