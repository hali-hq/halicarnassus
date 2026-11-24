//! Covers the app's window with a picture of itself while the app restarts in
//! place (see `src/handoff/curtain.rs`).
//!
//! Restarting in place `exec`s the new build in the same process, which takes
//! every window that process owns with it: the window vanishes and a new one
//! opens. This separate process shows the last frame meanwhile, so nothing on
//! screen changes. It's its own small binary, outside the app's `Contents/MacOS`
//! (`Contents/Helpers` in the bundle), so macOS doesn't count it as a second
//! copy of the app; it has no Dock icon and never takes focus.
//!
//! `hal-curtain <x> <y> <width> <height> <level> <window-number>`: the window's
//! frame in screen points (AppKit's, origin at the bottom left). `level` is
//! `float` (the app was in front: stay above the new window as it opens) or
//! `normal` (it wasn't: sit just above the old window, `window-number`, so other
//! apps' windows stay on top).
//!
//! It starts while the app draws the picture, then reads one line on stdin:
//! `<file> <pixel-width> <pixel-height>`, the picture as raw RGBA. It prints
//! `shown <window-number>` once the picture is on screen (the new build opens
//! its window under that one), then fades out and exits when its
//! stdin closes (the new build is drawing), or after a while in case nobody
//! closes it.

#[cfg(target_os = "macos")]
fn main() {
    if let Err(err) = macos::run() {
        eprintln!("[hal-curtain] {err}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("hal-curtain only runs on macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        io::{BufRead as _, Write as _},
        time::{Duration, Instant},
    };

    use objc2::{AllocAnyThread as _, MainThreadMarker, MainThreadOnly as _, rc::Retained};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBitmapFormat,
        NSBitmapImageRep, NSColor, NSColorSpace, NSDeviceRGBColorSpace, NSEventMask, NSImage,
        NSImageScaling, NSImageView, NSWindow, NSWindowButton, NSWindowCollectionBehavior,
        NSWindowOrderingMode, NSWindowStyleMask, NSWindowTitleVisibility,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize};

    /// Gone by itself after this long, if the new build never says it's drawing.
    const GIVE_UP: Duration = Duration::from_secs(10);
    /// How long the fade takes.
    const FADE: Duration = Duration::from_millis(140);
    /// `NSFloatingWindowLevel`.
    const FLOATING_LEVEL: isize = 3;

    struct Args {
        frame: NSRect,
        float: bool,
        above: isize,
    }

    fn args() -> Result<Args, String> {
        let usage = || {
            "usage: hal-curtain <x> <y> <width> <height> <float|normal> <window-number>".to_owned()
        };
        let args: Vec<String> = std::env::args().skip(1).collect();
        let [x, y, w, h, level, above] = args.as_slice() else {
            return Err(usage());
        };
        let num = |s: &String| s.parse::<f64>().map_err(|_| usage());
        Ok(Args {
            frame: NSRect::new(
                NSPoint::new(num(x)?, num(y)?),
                NSSize::new(num(w)?, num(h)?),
            ),
            float: level == "float",
            above: above.parse().map_err(|_| usage())?,
        })
    }

    pub fn run() -> Result<(), String> {
        let args = args()?;
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        // No Dock icon, no menu bar, never the active app.
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        app.finishLaunching();
        let window = make_window(&args, mtm);

        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|err| err.to_string())?;
        let image = picture(&line)?;
        let view = NSImageView::imageViewWithImage(&image, mtm);
        view.setImageScaling(NSImageScaling::ScaleAxesIndependently);
        window.setContentView(Some(&view));
        window.display();
        if args.float {
            window.setLevel(FLOATING_LEVEL);
            window.orderFrontRegardless();
        } else {
            window.orderWindow_relativeTo(NSWindowOrderingMode::Above, args.above);
        }
        pump(&app, Duration::from_millis(16));
        let mut out = std::io::stdout();
        let _ = writeln!(out, "shown {}", window.windowNumber()).and_then(|()| out.flush());

        let deadline = Instant::now() + GIVE_UP;
        while Instant::now() < deadline && !stdin_closed() {
            pump(&app, Duration::from_millis(16));
        }
        let start = Instant::now();
        while start.elapsed() < FADE {
            let t = start.elapsed().as_secs_f64() / FADE.as_secs_f64();
            window.setAlphaValue(1. - t);
            pump(&app, Duration::from_millis(8));
        }
        window.orderOut(None);
        pump(&app, Duration::from_millis(8));
        Ok(())
    }

    /// The window, ready but not on screen yet.
    fn make_window(args: &Args, mtm: MainThreadMarker) -> Retained<NSWindow> {
        // A titled window with its content under a see-through title bar, like
        // the app's: macOS gives it the same rounded corners and shadow.
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView;
        // SAFETY: a plain initializer. The window isn't released on close (set
        // below, and we never close it) and lives until the process exits.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                args.frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we hold `window` for the life of the process.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setFrame_display(args.frame, false);
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        for button in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = window.standardWindowButton(button) {
                button.setHidden(true);
            }
        }
        // See-through themes: the picture's own transparency shows through.
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setIgnoresMouseEvents(true);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::Transient | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window
    }

    /// The picture named by `line` (`<file> <width> <height>`, raw RGBA), in
    /// Display P3 as GPUI draws.
    fn picture(line: &str) -> Result<Retained<NSImage>, String> {
        let bad = || format!("expected `<file> <width> <height>`, got {line:?}");
        let mut parts = line.trim().rsplitn(3, ' ');
        let height: usize = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        let width: usize = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        let path = parts.next().ok_or_else(bad)?;
        let pixels = std::fs::read(path).map_err(|err| format!("can't read {path}: {err}"))?;
        let row = width.checked_mul(4).ok_or_else(bad)?;
        if width == 0 || height == 0 || row.checked_mul(height) != Some(pixels.len()) {
            return Err(format!("{path} isn't {width}×{height} RGBA"));
        }
        let (w, h) = (
            isize::try_from(width).map_err(|_| bad())?,
            isize::try_from(height).map_err(|_| bad())?,
        );
        // SAFETY: null planes make the rep allocate its own buffer, of
        // `row * height` bytes for these sizes; the color space name is a
        // valid constant.
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                w,
                h,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                NSBitmapFormat::AlphaNonpremultiplied,
                w * 4,
                32,
            )
        }
        .ok_or("couldn't make a bitmap")?;
        let data = rep.bitmapData();
        if data.is_null() {
            return Err("the bitmap has no buffer".into());
        }
        // SAFETY: the rep's buffer is `row * height` bytes (checked layout
        // above: 4 samples of 8 bits, no padding), and `pixels` is that long.
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), data, pixels.len()) };
        let rep = rep
            .bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::displayP3ColorSpace())
            .ok_or("couldn't tag the bitmap as Display P3")?;
        let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(0., 0.));
        image.addRepresentation(&rep);
        image.setSize(rep.size());
        Ok(image)
    }

    /// Handle window-server events for up to `wait`.
    fn pump(app: &NSApplication, wait: Duration) {
        let until = NSDate::dateWithTimeIntervalSinceNow(wait.as_secs_f64());
        // SAFETY: the default run loop mode is a valid mode for this call.
        let mode = unsafe { NSDefaultRunLoopMode };
        while let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            mode,
            true,
        ) {
            app.sendEvent(&event);
        }
    }

    /// Whether stdin has hit end of file (or failed): the app let go of us.
    fn stdin_closed() -> bool {
        let mut pfd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd; a zero timeout doesn't block.
        let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
        if ready <= 0 {
            return ready < 0;
        }
        let mut buf = [0u8; 64];
        // SAFETY: reads into a buffer we own, at most its length.
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        n <= 0
    }
}
