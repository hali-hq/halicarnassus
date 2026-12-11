//! Halicarnassus — a native desktop harness for coding agents, built on GPUI.
//!
//! The native side is the engine (agent sessions, threads,
//! persistence) and a few UI primitives. Everything in the window — layouts,
//! sidebar, conversation, composer — is a WebAssembly plugin (see `plugins`).

// No console window behind the app on Windows (debug builds keep one for
// their output); its log is in `hal log`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod log;
mod agent;
mod app_state;
mod asks;
mod attachments;
mod background;
mod claude;
mod computers;
mod data_folder;
mod dev;
mod dev_terminals;
mod folder_gone;
// Watches AppKit's display link; other platforms have no such stall.
#[cfg(target_os = "macos")]
mod frames;
mod git;
mod handoff;
mod highlight;
mod http;
mod import;
mod instance;
mod live;
mod locations;
mod plugins;
mod pricing;
mod processes;
mod project;
mod project_icon;
// Restarting by quitting and starting again, where there's no `exec`.
#[cfg(windows)]
mod relaunch;
mod remote;
mod scratch;
mod secrets;
mod settings;
mod skill_front;
mod skills;
mod stall;
mod status_line;
mod store;
mod textfiles;
mod thread;
mod tokens;
#[allow(dead_code, reason = "shared with plugins/usage, which uses the chart helpers")]
#[path = "../plugins/sdk/src/usage.rs"]
mod turn_usage;
mod ui;
// Putting an update in place once the app has quit, where it can't itself.
#[cfg(windows)]
mod update_swap;
// Installs from Setup.exe, and their updates (Velopack).
#[cfg(windows)]
mod update_velopack;
mod updater;
mod usage;
mod watcher;
mod worktree_status;

use std::path::PathBuf;

use anyhow::Context as _;
use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use ui::icons::Assets;

/// When launched from Finder/Dock we inherit launchd's bare PATH, which means
/// providers and their tools may be missing. Borrow the login shell's PATH.
fn inherit_login_shell_path() {
    use std::process::{Command, Stdio};

    // From a terminal the environment is already right; Windows apps get
    // the user's PATH as it is.
    if cfg!(windows) || std::env::var_os("TERM").is_some() {
        return;
    }
    // A systemd service may have no SHELL, and a Linux server no zsh.
    let fallback = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" };
    let shell = std::env::var("SHELL").unwrap_or_else(|_| fallback.into());
    if let Ok(output) = Command::new(shell)
        .args(["-l", "-c", "printf %s \"$PATH\""])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
        && let Ok(path) = String::from_utf8(output.stdout)
        && !path.trim().is_empty()
    {
        // SAFETY: called once at startup before any other threads exist.
        unsafe { std::env::set_var("PATH", path.trim()) };
    }
}

fn main() {
    // First: it unsets an environment variable, which needs a single thread.
    handoff::take_from_env();
    // Started by a restart on Windows: once the old app has let go of the
    // profile. Also unsets a variable, so before any thread starts.
    #[cfg(windows)]
    if let Err(err) = relaunch::wait_for_previous() {
        log!("[restart] {err}");
        show_alert("Could not restart the app", &err);
        std::process::exit(1);
    }
    // The updater's swap helper, now the app it replaces has exited: it
    // swaps the install, starts it and exits, touching nothing else.
    #[cfg(windows)]
    if let Some(code) = update_swap::run_if_helper() {
        std::process::exit(code);
    }
    // Velopack's install and uninstall hooks exit here (`Setup.exe` and
    // Settings → Apps run the app with them). Also unsets variables, so
    // before any thread starts.
    #[cfg(windows)]
    update_velopack::run_hooks();
    // Latched now: what was handed over goes once the app has started.
    let _boot = handoff::boot_id();
    // Before an update can move the install aside (see `launched_from`).
    let _exe = handoff::launched_from();
    install_panic_log();
    // Before anything touches the data folder (stopping "leftover" sessions
    // would stop the other copy's).
    refuse_if_data_folder_in_use();
    let migrate_only = std::env::var_os("HAL_DATA_DIR").is_some()
        && std::env::args().nth(1).as_deref() == Some("--migrate-conversations");
    if !migrate_only && !handoff::restarted() {
        // Before database initialization or GPUI can start worker threads.
        inherit_login_shell_path();
    }
    let dir = store::data_dir();
    let _profile_lock = data_folder::lock_profile(&dir)
        .and_then(|lock| {
            let mut args = std::env::args_os().skip(1);
            if !handoff::restarted()
                && args.next().as_deref() == Some(std::ffi::OsStr::new(data_folder::RESET_ARG))
            {
                let token = args.next().context("Missing reset confirmation")?;
                let token = token.to_str().context("Invalid reset confirmation")?;
                data_folder::finish_reset(&dir, token)
            } else {
                Ok(lock)
            }
        })
        .unwrap_or_else(|err| {
            let message = format!("{err:#}");
            log!("[data-folder] {message}");
            show_alert("Could not open the app profile", &message);
            std::process::exit(1);
        });
    // Holding the data folder, so no other copy is running on it; before
    // anything starts. An update that failed to start goes back to the
    // previous app here, which this `exec`s (the lock is close-on-exec).
    if !migrate_only {
        updater::guard_boot();
    }
    pricing::init(&dir);
    let index = match store::database::initialize(&store::data_dir()) {
        Ok(index) => index,
        Err(error) => {
            let message = format!("{}: {error:#}", store::data_dir().display());
            log!("[store] {message}");
            if !migrate_only {
                show_alert("Could not open conversations", &message);
            }
            std::process::exit(1);
        }
    };
    if migrate_only {
        return;
    }
    // After a restart in place the environment is already right (and asking a
    // login shell can take a second, which the user would see as a blank gap).
    if !handoff::restarted() {
        // Sessions an earlier run left running (it crashed or was killed):
        // end them before any thread resumes one. After a restart in place
        // they're ours, handed over.
        live::stop_leftovers();
    }
    // After a restart in place, carry on where we were (not in a new thread).
    let explicit = if handoff::restarted() { None } else { explicit_project() };
    // Where the scratch root really is, for `scratch::place` from now on.
    scratch::learn_root();

    handoff::mark("main");
    let headless = headless();
    log::forward_gpui();
    // After a restart in place: where it was, on the same display, and only
    // in front if it was before.
    let restored = handoff::window();
    // macOS: AppKit would activate the restarted process (#536); an accessory
    // app it leaves alone, so start as one and turn regular once the window is open.
    let launch_inactive =
        cfg!(target_os = "macos") && !headless && restored.is_some_and(|w| !w.active);
    let app = if headless {
        gpui_platform::headless()
    } else if launch_inactive {
        gpui_platform::application().with_windowing(gpui::WindowingRequest::Headless)
    } else {
        gpui_platform::application()
    };
    app.with_assets(Assets).run(move |cx: &mut App| {
        handoff::mark("app running");
        stall::start(cx);
        if !headless {
            ui::icons::init_dock_icon(cx);
        }
        highlight::warm_up();
        ui::fonts::register(cx);
        watcher::init(cx);
        let state = cx.new(|cx| app_state::AppState::new(explicit, index, cx));
        handoff::mark("threads loaded");
        cx.set_global(app_state::AppStateHandle(state.clone()));
        let front = state.read(cx).active.as_ref().map(|t| t.read(cx).cwd.clone());
        if let Some(path) =
            front.or_else(|| state.read(cx).projects.first().map(|p| p.path.clone()))
        {
            project::ensure(&path, cx);
        }
        agent::plugins::init(cx);
        plugins::init(cx);
        if headless {
            handoff::dismiss_legacy_curtain();
            handoff::mark("plugins started");
            log!("[app] headless: no window; reach it with `hal` and remote clients");
            #[cfg(unix)]
            quit_on_signals(cx);
            dev::install(None, false, cx);
            pricing::start(cx);
            updater::start(cx);
            return;
        }
        #[cfg(target_os = "macos")]
        ui::webview::init(cx);
        handoff::mark("plugins started");
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let (bounds, display_id, focus) = match restored {
            Some(w) => (w.bounds, w.display, w.active),
            // A test window out of the way, that leaves the keyboard alone.
            None if dev::float() || dev::background() => {
                (WindowBounds::Windowed(corner_bounds(cx)), None, false)
            }
            None => (
                WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(840.)), cx)),
                None,
                true,
            ),
        };
        let defer_reveal = cfg!(target_os = "macos")
            && restored.is_some()
            && !matches!(bounds, WindowBounds::Fullscreen(_))
            && !dev::float();
        let hide_on_open = cfg!(target_os = "macos") && (dev::background() || dev::float());
        let focus = if defer_reveal || hide_on_open { false } else { focus };
        let show = !defer_reveal && !hide_on_open;
        // GPUI opens windows asynchronously: the rest of startup waits for it. Tasks
        // that plugins and the app state queued above run before the window exists.
        let open = cx.open_window(
            WindowOptions {
                window_bounds: Some(bounds),
                display_id,
                titlebar: Some(TitlebarOptions {
                    title: Some(locations::APP_NAME.into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(15.))),
                }),
                window_min_size: Some(size(px(720.), px(480.))),
                // Layouts draw their own title bars and move the window with the
                // `window-drag` style. Without this, AppKit turns any drag in the
                // top ~28px into a window move, so things in a title bar (pane
                // grips, split dividers) can't be dragged.
                app_owns_titlebar_drag: true,
                focus,
                show,
                ..Default::default()
            },
            |window, cx| cx.new(|cx| plugins::root::Root::new(window, cx)),
        );
        cx.spawn(async move |cx| {
            let window = match open.await {
                Ok(window) => window,
                // Quitting before the first pass, or no window to be had: nothing to show.
                Err(err) => {
                    log!("[app] the window didn't open: {err:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            cx.update(|cx| {
                handoff::mark("window open");
                if launch_inactive {
                    cx.set_activation_policy(gpui::ActivationPolicy::Regular);
                    // AppKit can make the Dock tile again with the bundle's icon.
                    set_dock_icon();
                }
                if defer_reveal && let Some(restored) = restored {
                    handoff::arm_reveal(window.into(), restored, cx);
                } else if focus {
                    cx.activate(true);
                }
                #[cfg(target_os = "macos")]
                frames::start(window.into(), cx);
                dev::install(Some(window), defer_reveal, cx);
                pricing::start(cx);
                updater::start(cx);
            })
        })
        .detach();
    });
}

/// The default window size in the main display's bottom right corner
/// (`HAL_FLOAT`).
fn corner_bounds(cx: &App) -> Bounds<gpui::Pixels> {
    let window = size(px(1280.), px(840.));
    match cx.primary_display() {
        Some(display) => {
            let screen = display.bounds();
            Bounds::new(screen.bottom_right() - gpui::point(window.width, window.height), window)
        }
        None => Bounds::centered(None, window, cx),
    }
}

/// `--headless`: run without a window, as a server for remote clients
/// (T-m53m). Threads, plugins, the `hal` socket and remote access run as
/// usual; nothing draws, and nothing asks the user anything on screen.
pub(crate) const HEADLESS_ARG: &str = "--headless";

/// Whether this run is [`HEADLESS_ARG`]. Restarting in place keeps it: the
/// new build gets the same arguments.
pub(crate) fn headless() -> bool {
    std::env::args_os().skip(1).any(|arg| arg == HEADLESS_ARG)
}

/// Headless, SIGTERM (`systemctl stop`) and SIGINT (Ctrl-C) quit the way
/// ⌘Q does, so what's saved on the way out is (threads, plugin state,
/// paired devices: `on_app_quit`). A second one while quitting stops it at
/// once. With a window, macOS's own quitting covers this.
#[cfg(unix)]
fn quit_on_signals(cx: &mut App) {
    use futures::StreamExt as _;
    use signal_hook::consts::{SIGINT, SIGTERM};

    let mut signals = match signal_hook::iterator::Signals::new([SIGTERM, SIGINT]) {
        Ok(signals) => signals,
        Err(err) => {
            log!("[app] can't listen for SIGTERM: stopping it won't save first: {err}");
            return;
        }
    };
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<i32>();
    let spawned = std::thread::Builder::new().name("hal-signals".into()).spawn(move || {
        let mut quitting = false;
        for signal in signals.forever() {
            if quitting {
                log!("[app] signal {signal} again while quitting: stopping now");
                std::process::exit(1);
            }
            quitting = true;
            if tx.unbounded_send(signal).is_err() {
                std::process::exit(1);
            }
        }
    });
    if let Err(err) = spawned {
        log!("[app] can't listen for SIGTERM: stopping it won't save first: {err}");
        return;
    }
    cx.spawn(async move |cx| {
        if let Some(signal) = rx.next().await {
            log!("[app] signal {signal}: quitting");
            cx.update(|cx| {
                // The quit handlers first: GPUI runs them from AppKit's
                // terminate callback, which a headless Mac app never gets.
                // Run here, they're gone when Linux's event loop ends.
                cx.shutdown();
                cx.quit();
            });
        }
    })
    .detach();
}

/// A project passed on the command line (`halicarnassus [--headless] [path]`).
fn explicit_project() -> Option<PathBuf> {
    let arg = std::env::args_os().skip(1).find(|arg| arg != HEADLESS_ARG)?;
    // Resolved as the scratch root is too, so the scratch root (or a
    // chat's folder) under any spelling is seen as one: never a project.
    let path = scratch::resolve(&dunce::canonicalize(arg).ok()?);
    path.is_dir().then_some(path)
}

/// Quit, saying why, when another copy already runs on this data folder (it
/// answers on the folder's socket): Halicarnassus and Halicarnassium can
/// each use the other's folder (Settings → About), but not at once. Two on
/// one folder would write the same threads and stop each other's sessions.
/// Not after a restart in place: the socket is ours then.
fn refuse_if_data_folder_in_use() {
    if handoff::restarted() {
        return;
    }
    let dir = store::data_dir();
    if !data_folder::in_use(&dir) {
        return;
    }
    let title = format!("{} is already open on its data folder", locations::APP_NAME);
    let text = format!(
        "Another copy of the app is using {}. Quit it first, or have this copy use its own \
         folder (Settings → About in the other copy).",
        dir.display()
    );
    log!("[data-folder] {title}: {text}");
    show_alert(&title, &text);
    std::process::exit(1);
}

/// Tell the user why the app can't start, in a dialog (its callers log it
/// too). Headless, the log is all there is.
#[cfg(target_os = "macos")]
fn show_alert(title: &str, text: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSApplication};
    use objc2_foundation::NSString;

    if headless() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    #[expect(deprecated, reason = "activate() needs macOS 14; we support 13")]
    app.activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.runModal();
}

/// A Windows message box in front, without an owner window (there may be
/// none yet). Headless, there's nobody to read it: nothing.
#[cfg(windows)]
pub(crate) fn show_alert(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    };
    if headless() {
        return;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated and outlive the call; a null
    // owner is allowed.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn show_alert(_title: &str, _text: &str) {}

/// The Dock's (and ⌘Tab's) icon while the app runs: the one picked in
/// Settings → Appearance (`AppIcon::current`). Again when that changes. A bare
/// binary has no bundle icon, so this is its only one.
/// (Finder and Spotlight show the bundle's, which `scripts/bundle.sh` sets.)
#[cfg(target_os = "macos")]
pub(crate) fn set_dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(ui::icons::AppIcon::current().png());
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: on the main thread (`mtm`), with an image that stays alive
        // for the call; AppKit retains it.
        unsafe { app.setApplicationIconImage(Some(&image)) };
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn set_dock_icon() {}

/// Record panics (with a backtrace) in ~/Library/Logs/<app name>/panic.log,
/// since a GUI app's stderr usually goes nowhere.
fn install_panic_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        if let Some(home) = locations::home() {
            let dir = log::logs_dir(&home);
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut file) =
                std::fs::OpenOptions::new().create(true).append(true).open(dir.join("panic.log"))
            {
                use std::io::Write as _;
                let thread = std::thread::current();
                let _ = writeln!(
                    file,
                    "=== panic at unix {} on thread {:?}\n{info}\n{backtrace}\n",
                    store::now_unix(),
                    thread.name().unwrap_or("?"),
                );
            }
        }
        default_hook(info);
    }));
}
