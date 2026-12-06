//! The picture that covers the window while the app restarts in place.
//!
//! The `exec` takes the app's window with it, and the new build opens another.
//! Just before, the old build draws the window one last time, saves the picture
//! and starts `hal-curtain` (`src/bin/hal-curtain.rs`), which shows it in a
//! window of its own at the same place. The new build opens its window under
//! it, and once that window has drawn its first real frame, it closes the
//! helper's stdin and the picture fades away. The picture carries a
//! "Restarting…" pill at the bottom of the window: the window draws it only
//! in the frame the picture is taken from, so it goes when the picture does.
//! If anything gets in the way (no helper next to the binary, a full-screen
//! or hidden window), the restart shows the "Restarting…" screen instead, as
//! before.
//!
//! The helper is the app's child, and stays so across the `exec` (same
//! process), so the new build reaps it. If the new build dies first, the
//! helper's stdin closes and it goes too; if it never says it's drawing, the
//! helper gives up by itself after a few seconds.

use std::{
    cell::Cell,
    io::{BufRead as _, BufReader, Read, Write as _},
    os::fd::{AsRawFd as _, RawFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{App, AsyncApp};
use serde::{Deserialize, Serialize};

use crate::processes::set_cloexec;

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
/// Per-attempt sequence number for unique curtain image filenames.
static PICTURE_SEQ: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The picture is being drawn: the window shows the "Restarting…" pill,
    /// which it draws only into the picture.
    static PILL: Cell<bool> = const { Cell::new(false) };
}

/// Whether the window draws the "Restarting…" pill: only in the frame the
/// picture is taken from.
pub fn pill_shown() -> bool {
    PILL.get()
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
    let mut image = draw_with_pill(window, cx)?;
    // Web pages go in under what's drawn over them, the pill included.
    crate::dev::paste_pages(window, &mut image, cx).await;
    let path = picture_path();
    let (width, height) = image.dimensions();
    let target = path.clone();
    cx.background_executor()
        .spawn(async move {
            cleanup_stale_pictures(&target);
            if let Err(err) = std::fs::write(&target, image.as_raw()) {
                drop(std::fs::remove_file(&target));
                return Err(err);
            }
            Ok(())
        })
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
    let unlink = path.clone();
    cx.background_executor()
        .spawn(async move {
            drop(std::fs::remove_file(&unlink));
        })
        .await;
    result
}

/// Draw the window with the "Restarting…" pill on it.
fn draw_with_pill(
    window: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<image::RgbaImage, String> {
    PILL.set(true);
    let image = crate::dev::render_window(window, cx);
    PILL.set(false);
    // The pill is only for the picture: the window's next frame goes without
    // it (it shows if the restart doesn't happen). A window that's gone has
    // nothing to redraw.
    let _ = window.update(cx, |_, window, _| window.refresh());
    image
}

/// Wait for the helper to say its window is on screen; its window number.
async fn shown(child: &mut Child, cx: &mut AsyncApp) -> Result<isize, String> {
    let out = child.stdout.take().ok_or("the helper has no stdout")?;
    let reader = cx.background_executor().spawn(async move { read_shown(out) });
    let timer = cx.background_executor().timer(SHOW_TIMEOUT);
    wait_shown(reader, timer).await
}

async fn wait_shown(
    reader: impl std::future::Future<Output = Result<isize, String>>,
    timeout: impl std::future::Future<Output = ()>,
) -> Result<isize, String> {
    let reader = std::pin::pin!(reader);
    let timeout = std::pin::pin!(timeout);
    match futures::future::select(reader, timeout).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), _)) => {
            Err("the helper didn't show its window in time".into())
        }
    }
}

/// Read the helper's `"shown <window_number>\n"` status line (blocking; runs
/// off the main thread).
fn read_shown(reader: impl Read) -> Result<isize, String> {
    let mut line = String::new();
    let bytes = BufReader::new(reader)
        .read_line(&mut line)
        .map_err(|err| format!("failed to read helper stdout: {err}"))?;
    if bytes == 0 {
        return Err("the helper quit before showing its window".into());
    }
    if !line.ends_with('\n') {
        return Err(format!(
            "the helper quit before finishing its status line ({:?})",
            line.trim()
        ));
    }
    line.trim()
        .strip_prefix("shown ")
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| format!("unexpected helper response: {:?}", line.trim()))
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
    let pid = std::process::id();
    let seq = PICTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    crate::store::data_dir().join(format!("restart-curtain-{pid}-{seq}.rgba"))
}

/// Remove any leftover curtain image files from prior attempts or crashes,
/// leaving `keep` untouched. Runs off the main thread.
fn cleanup_stale_pictures(keep: &Path) {
    let Some(dir) = keep.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("restart-curtain") && name.ends_with(".rgba") {
            drop(std::fs::remove_file(&path));
        }
    }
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

    #[test]
    fn read_shown_parses_valid_line() {
        let (read, mut write) = std::io::pipe().unwrap();
        write.write_all(b"shown 42\n").unwrap();
        drop(write);
        assert_eq!(read_shown(read).unwrap(), 42);
    }

    #[test]
    fn read_shown_rejects_partial_eof_and_malformed_lines() {
        for input in [b"".as_slice(), b"shown 42", b"shown ", b"shown abc\n", b"oops\n"] {
            let (read, mut write) = std::io::pipe().unwrap();
            write.write_all(input).unwrap();
            drop(write);
            assert!(read_shown(read).is_err(), "expected Err for {input:?}");
        }
    }

    #[test]
    fn wait_shown_times_out_and_closing_writer_unblocks_reader() {
        let (read, mut write) = std::io::pipe().unwrap();
        // Partial line without newline: blocks `read_line` until EOF.
        write.write_all(b"shown ").unwrap();
        let (res_tx, res_rx) = futures::channel::oneshot::channel();
        let handle = std::thread::spawn(move || {
            let result = read_shown(read);
            drop(res_tx.send(result));
        });
        let (t_tx, t_rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            t_tx.send(()).ok();
        });
        let err = futures::executor::block_on(wait_shown(
            async move { res_rx.await.unwrap_or_else(|_| Err("canceled".into())) },
            async move {
                t_rx.await.ok();
            },
        ))
        .unwrap_err();
        assert!(err.contains("in time"), "unexpected error: {err}");
        // Closing the write end (as `child.kill()` does) unblocks the reader.
        drop(write);
        handle.join().expect("reader thread exited cleanly");
    }

    #[test]
    fn cleanup_stale_pictures_removes_old_files_only() {
        let dir = std::env::temp_dir().join(format!("hal-curtain-test-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("restart-curtain.rgba");
        let stale = dir.join("restart-curtain-1-0.rgba");
        let keep = dir.join("restart-curtain-2-1.rgba");
        let other = dir.join("other.txt");
        for p in [&legacy, &stale, &keep, &other] {
            std::fs::write(p, b"x").unwrap();
        }
        cleanup_stale_pictures(&keep);
        assert!(!legacy.exists());
        assert!(!stale.exists());
        assert!(keep.exists());
        assert!(other.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
