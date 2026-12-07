//! Environment-driven hooks for scripted testing of the app.
//!
//! - `HAL_MODEL="haiku"`, `HAL_EFFORT="high"`, `HAL_MODE="full"` (auto|ask|edits|plan|full)
//!   settings for the active thread at startup
//! - `HAL_LAYOUT="hal.layouts/tiling"`  switch layout at startup
//! - `HAL_AUTOSEND="prompt"`           send a prompt to the active thread
//! - `HAL_SCREENSHOTS="3:/tmp/a.png,12:/tmp/b.png"` save the window at those
//!   second marks (needs the default `window-capture` feature)
//! - `HAL_RUN="4:hal.palette/open,6:hal.layouts/toggle-sidebar"` run plugin
//!   commands at those second marks
//! - `HAL_INPUT="3:hal.composer:composer:hello"` set a plugin input's text
//!   (plugin:input-id:text; the input id may itself contain colons, the text
//!   is everything after the last one)
//! - `HAL_CUSTOMIZE="2:hal.sidebar"`  press Customize on a plugin
//! - `HAL_CREATE="3:Clock|A panel showing the time"`  create a plugin with Claude
//! - `HAL_INSTALL_TOOLCHAIN_AT="3"`  press Install toolchain (with `HAL_NO_SYSTEM_RUST=1`
//!   to ignore your own Rust)
//! - `HAL_APPROVE_AT="8"`, `HAL_INTERRUPT_AT="6"`, `HAL_EXPAND_TOOLS_AT="10"`
//! - `HAL_RESTART_AT="12"`           restart in place (like `hal restart`). One-shot
//!   hooks aren't run again after it; `HAL_SCREENSHOTS`, `HAL_EXIT_AFTER`,
//!   `HAL_APPROVE_AT`, `HAL_INTERRUPT_AT` and `HAL_EXPAND_TOOLS_AT` start over,
//!   counted from the restart (see `ONE_SHOT_HOOKS` in `handoff.rs`)
//! - `HAL_EXIT_AFTER="20"`             quit after N seconds
//! - `HAL_FRAMES_TEST_AT="25"`         act as if the window had stopped drawing then: the
//!   frame watchdog (`frames`) makes a new display link and saves its report.
//!   `HAL_FRAMES_TEST_MISSES="2"` counts that many probes as missed (default 1:
//!   the new link then works); with 2 the app restarts in place. macOS only
//! - `HAL_STALL_AT="25"`               block the main thread for 10 seconds then, as a
//!   frozen app would: the stall watchdog (`stall`) saves a sample of it
//! - `HAL_BACKGROUND=1`                open the window behind every other window, without
//!   taking the keyboard or coming forward: the way to run a test instance.
//!   `hal screenshot` still draws it, and `hal ui`/`click`/`keys`/`mouse` drive
//!   it, but a covered window gets no frames of its own (add `HAL_PUMP_FRAMES=1`
//!   for what moves)
//! - `HAL_FLOAT=1`                     open the window in the screen's bottom right corner,
//!   floating above other apps' windows without taking the keyboard: a test
//!   instance keeps drawing (a covered window draws nothing) while the user
//!   goes on typing elsewhere, for measuring frames. It sits over the user's
//!   work, so only with their say-so
//! - `HAL_PUMP_FRAMES=1`               before a screenshot (`hal screenshot`), play out what's
//!   moving (motion, anything that asked for the next frame) as the display would, a
//!   frame every 8 ms, and log how long each draw took: for measuring a window that
//!   gets no frames (the screen locked, the window covered). A second at most. Also
//!   after each of the frames `hal` draws to let a command settle
//! - `HAL_NO_VIEW_CACHE=1`             draw every plugin view on every frame, as before
//!   views were cached (see `plugins::view::fill`): a view that draws stale only
//!   with caching is missing an invalidation
//! - `HAL_NO_INTERESTS=1`              ignore what plugins declare they care about
//!   (`host::subscribe`, see `plugins::interests`): every plugin renders on every change
//!   and hears every host event, as before declarations. A view that draws stale only
//!   without it is missing an interest; and it's the "before" for measuring them
//! - `HAL_NO_VIEW_INTERESTS=1`         ignore only what views declare for themselves
//!   (`host::subscribe-view`): each view goes by its plugin's declaration, as before
//!   per-view interests. The same use, one level down
//! - `HAL_TRACE_EPOCH=1`               log each render epoch with the line that bumped it,
//!   the plugin events and host events delivered, and the effects that asked for a
//!   re-render: where work comes from while the app should be idle
//! - `HAL_SLOW_CALLS=8`               log every call into a plugin that took longer than
//!   that many milliseconds, not only those over 50 ms at most every 10 seconds
//!   (`plugins::storm::slow`): for measuring plugin work on the main thread
//! - `HAL_UPDATE_FEED=http://127.0.0.1:8000`  turn the updater on in any build and ask
//!   `<feed>/releases/latest` (GitHub's JSON, no token) 3 seconds after start, so
//!   checking and installing an update can be tried against a local server (`updater`)
//! - `HAL_PRICING_BASE_URL=http://127.0.0.1:8000/api.json` / `HAL_PRICING_OVERLAY_URL=...`
//!   override the remote `models.dev` / curated `pricing.json` endpoints; `HAL_PRICING_REFRESH=0`
//!   disables background pricing fetches (`pricing`)
//! - `HAL_DATA_DIR=/tmp/x`             keep data somewhere other than the real store
//! - `HAL_SUPPORT_DIR=/tmp/x`          look for both copies' data folders (and the data
//!   folder choice) in /tmp/x instead of ~/Library/Application Support, to try the
//!   data folder switch (`data_folder`) without touching the real ones
//! - `HAL_DOWNLOADS_DIR=/tmp/x/dl`      save web pages' downloads there, not in ~/Downloads
//! - `HAL_KEYS="6:ls -la{enter},9:{ctrl-c}"` type into whatever has focus:
//!   characters as typed, `{keystroke}` in GPUI notation for special keys
//!   (no commas, they separate steps)
//! - `HAL_CRASH="8:hal.terminal"`    make a plugin behave as if it had trapped
//! - `HAL_RELOAD="10:hal.terminal"`  reload a plugin (the error box's Reload button)
//! - `HAL_ASSUME_FOCUSED=1`           count the window as focused for the modifier hint
//!   (`set-modifier-hint`), so a test instance in the background shows it; hold
//!   modifiers with `hal modifiers cmd-shift`
//! - `HAL_CLIPBOARD_FILE=/tmp/x/clip` the clipboard of terminals (copy, paste, a program's
//!   OSC 52 write) and of a paired computer's copy effect is this file, never the
//!   pasteboard: tests never touch the user's clipboard
//! - `HAL_TERMINAL_INPUT="3:{\"text\":\"ls\\r\"}"` user input into the focused remote
//!   terminal (else the newest), through its own entry points: `text`, `key` (+ `mods`),
//!   `paste`, `mouse` (`row`, `col`, `kind`, `button`), `mark` then `commit` (IME), `focus`
//!   (a focus change). Steps are separated by newlines (JSON has commas). Launch time only
//! - `HAL_TERMINAL_DUMP="20:/tmp/x/dump.json"` write every terminal's screen as JSON then:
//!   on a host, its PTYs' cores; on a computer showing another's, the panes' models
//!   (text, cursor, modes, palette, history numbers)
//! - `HAL_TERMINAL_PROBE="500"` measure input latency on the focused remote terminal (whose
//!   program echoes nothing itself: `stty -echo; cat`): that many uniquely tagged strings,
//!   each waiting for its echo (2 s at most); p50, p95 and max go to the log
//! - `HAL_DROP_REPLY="terminal_create:1"` (a host) close the connection instead of sending
//!   the nth reply to that kind of request: a lost reply, for retries
//! - `HAL_ADD_ACCOUNT="5:hal.claude|Personal|/tmp/x/personal"` add an account to a provider
//!   then, on that existing folder, as Settings' Add account does (`agent::accounts::add_account`)
//! - `HAL_DEV_ACCOUNTS=1`             (exactly `1`) let `hal thread move-account <id> <account>` move a thread
//!   to another account of its provider, as if the user had picked it in its model menu and
//!   confirmed (`thread::account_move`); its own account cancels a move under way
//! - `HAL_GRANT_ALL=1`                 allow every capability a plugin asks for ("process", "read-files", "threads"…)
//! - `HAL_DEV_COMPUTERS=1`            let `hal computers` pair, confirm, rename and forget computers
//!   (Settings → Remote's actions), so two test instances pair without the UI:
//!   `hal computers add <file>` reads the pairing link from a file, so it's never in a command
//!   or its output; `hal computers` then shows the digits to compare (`src/computers/`).
//!   A release build then takes loopback links too, as a debug build does, so two release
//!   test instances pair with each other for measuring
//! - `HAL_SECRETS_FILE=1`             keep paired computers' keys in `<data>/remote/computer-keys.json`
//!   (0600), as off the Mac, instead of the login Keychain: a test instance's debug build would
//!   otherwise leave items there that a rebuild must ask the user to unlock
//!   without the approval card, and lets built-ins drive threads for `hal` input too, so
//!   tests can send messages through the composer (see src/processes/grants.rs)
//! - `HAL_REMOTE_TCP=47490`            remote access (`remote`) listens on 127.0.0.1 at that
//!   port instead of its Unix socket, and leaves Tailscale alone (no `tailscale serve`, no
//!   user check): for testing the mobile apps' API with a local client. Still off until
//!   turned on (Settings → Remote, or `"remote_enabled": true` in settings.json).
//!   `HAL_REMOTE_LINK_HOST=10.0.2.2` puts that host in the pairing link instead of
//!   127.0.0.1 (the Android emulator reaches the Mac's loopback as 10.0.2.2). The link
//!   offers the test listener as `lan=` as well as `ts=` (an emulator isn't on a
//!   tailnet), and "Pair a phone" logs the whole link as `[remote] test pairing link:
//!   HAL-PAIR-3 …` (stderr and `hal log`), so a test pairs without the clipboard or the
//!   QR code
//! - `HAL_REMOTE_NO_TAILSCALE=1`       remote access has no Tailscale path at all (it never
//!   runs `tailscale`): for trying the local-network path alone
//! - `HAL_REMOTE_LAN_LOOPBACK=1`       the local-network listener (`remote_lan`) binds 127.0.0.1
//!   instead of every interface, and the link's `lan=` says so: a test instance tries the
//!   path, Bonjour included, without the firewall asking about incoming connections

use std::time::Duration;

use gpui::{App, AsyncApp, WindowHandle};

use crate::{
    agent::PermissionMode,
    app_state,
    plugins::{self, root::Root},
};

/// `HAL_REMOTE_LINK_HOST`: with `HAL_REMOTE_TCP`, the host the pairing link
/// names, for a client that reaches this Mac by another name (`10.0.2.2`
/// from the Android emulator).
pub fn remote_link_host() -> Option<String> {
    let host = std::env::var("HAL_REMOTE_LINK_HOST").ok()?;
    let host = host.trim();
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        .then(|| host.to_ascii_lowercase())
        .filter(|h| !h.is_empty())
}

/// `HAL_REMOTE_NO_TAILSCALE`: remote access offers the local network only.
pub fn remote_no_tailscale() -> bool {
    std::env::var_os("HAL_REMOTE_NO_TAILSCALE").is_some_and(|v| v == "1")
}

/// `HAL_REMOTE_LAN_LOOPBACK`: the local-network listener binds loopback.
pub fn remote_lan_loopback() -> bool {
    std::env::var_os("HAL_REMOTE_LAN_LOOPBACK").is_some_and(|v| v == "1")
}

/// `HAL_REMOTE_TCP`: remote access listens on this local port, for tests.
pub fn remote_tcp_port() -> Option<u16> {
    std::env::var("HAL_REMOTE_TCP").ok()?.trim().parse().ok()
}

/// `HAL_FLOAT`: the window floats in a corner without taking the keyboard.
pub fn float() -> bool {
    std::env::var_os("HAL_FLOAT").is_some_and(|v| v == "1")
}

/// `HAL_BACKGROUND`: the window opens behind everything, out of the way.
pub fn background() -> bool {
    std::env::var_os("HAL_BACKGROUND").is_some_and(|v| v == "1")
}

/// `HAL_BACKGROUND`: send the window behind every other window, without
/// activating the app.
fn background_window(window: WindowHandle<Root>, cx: &mut App) {
    #[cfg(target_os = "macos")]
    if let Err(err) = window.update(cx, |_, window, _| {
        if let Some(ns_window) =
            crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
        {
            ns_window.orderBack(None);
        }
    }) {
        log!("[dev] HAL_BACKGROUND: couldn't send the window back: {err}");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, cx);
}

/// `HAL_FLOAT`: raise the window above other apps' windows (AppKit's
/// floating level) without activating the app.
fn float_window(window: WindowHandle<Root>, cx: &mut App) {
    #[cfg(target_os = "macos")]
    if let Err(err) = window.update(cx, |_, window, _| {
        if let Some(ns_window) =
            crate::ui::backdrop::container(window).and_then(|(_, view)| view.window())
        {
            // AppKit's NSFloatingWindowLevel.
            ns_window.setLevel(3);
            ns_window.orderFrontRegardless();
        }
    }) {
        log!("[dev] HAL_FLOAT: couldn't raise the window: {err}");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, cx);
}

/// `HAL_ASSUME_FOCUSED`: the window counts as focused for the modifier hint.
pub fn assume_focused() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_ASSUME_FOCUSED").is_some_and(|v| v == "1"))
}

fn env_secs(key: &str) -> Option<f32> {
    std::env::var(key).ok()?.parse().ok()
}

fn with_active(
    cx: &mut App,
    f: impl FnOnce(&mut crate::thread::Thread, &mut gpui::Context<crate::thread::Thread>),
) {
    let state = app_state::get(cx);
    if let Some(thread) = state.read(cx).active.clone() {
        thread.update(cx, f);
    }
}

/// Act on the `HAL_*` test hooks. `window`: none when headless, where the
/// hooks that need one say so in the log instead. When `defer_reveal` is true,
/// `handoff::arm_reveal` owns ordering the restarted window in (including
/// `orderBack` under `HAL_BACKGROUND`).
pub fn install(window: Option<WindowHandle<Root>>, defer_reveal: bool, cx: &mut App) {
    match window {
        Some(window) if float() => float_window(window, cx),
        Some(window) if background() && !defer_reveal => background_window(window, cx),
        _ => {}
    }
    if let Ok(model) = std::env::var("HAL_MODEL") {
        with_active(cx, |t, cx| {
            if let Err(err) = t.set_model(Some(model), crate::thread::Handover::Unconfirmed, cx) {
                log!("[dev] HAL_MODEL: {err}");
            }
        });
    }
    if let Ok(effort) = std::env::var("HAL_EFFORT") {
        with_active(cx, |t, cx| {
            if let Err(err) = t.set_effort(Some(effort), cx) {
                log!("[dev] HAL_EFFORT: {err}");
            }
        });
    }
    if let Ok(mode) = std::env::var("HAL_MODE") {
        let mode = match mode.as_str() {
            "auto" => PermissionMode::Auto,
            "edits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "full" => PermissionMode::FullAccess,
            _ => PermissionMode::Ask,
        };
        with_active(cx, |t, cx| {
            if let Err(err) = t.set_mode(mode, cx) {
                log!("[dev] HAL_MODE: {err}");
            }
        });
    }
    if let Ok(layout) = std::env::var("HAL_LAYOUT") {
        plugins::config::update(cx, |c| c.layout = Some(layout));
    }
    if let Ok(prompt) = std::env::var("HAL_AUTOSEND") {
        with_active(cx, |t, cx| t.send(prompt, Vec::new(), cx));
    }

    let mut timeline: Vec<(f32, Step)> = Vec::new();
    let mut timed = |key: &str, make: &dyn Fn(String) -> Option<Step>| {
        if let Ok(spec) = std::env::var(key) {
            for part in spec.split(',') {
                if let Some((secs, rest)) = part.split_once(':')
                    && let Ok(secs) = secs.trim().parse()
                    && let Some(step) = make(rest.trim().to_owned())
                {
                    timeline.push((secs, step));
                }
            }
        }
    };
    timed("HAL_SCREENSHOTS", &|path| Some(Step::Screenshot(path)));
    timed("HAL_RUN", &|command| Some(Step::Command(command)));
    timed("HAL_KEYS", &|keys| Some(Step::Keys(keys)));
    timed("HAL_CRASH", &|id| Some(Step::Crash(id)));
    timed("HAL_RELOAD", &|id| Some(Step::Reload(id)));
    timed("HAL_CUSTOMIZE", &|id| Some(Step::Customize(id)));
    timed("HAL_ADD_ACCOUNT", &|spec| {
        let mut parts = spec.splitn(3, '|');
        let (provider, name, dir) = (parts.next()?, parts.next()?, parts.next()?);
        Some(Step::AddAccount(provider.to_owned(), name.to_owned(), dir.to_owned()))
    });
    timed("HAL_CREATE", &|spec| {
        let (name, idea) = spec.split_once('|')?;
        Some(Step::Create(name.to_owned(), idea.to_owned()))
    });
    timed("HAL_INPUT", &|spec| {
        let (plugin, rest) = spec.split_once(':')?;
        let (input, text) = rest.rsplit_once(':')?;
        Some(Step::Input(plugin.to_owned(), input.to_owned(), text.to_owned()))
    });
    // Approvals can repeat: HAL_APPROVE_AT="9,15,21".
    for secs in std::env::var("HAL_APPROVE_AT").unwrap_or_default().split(',') {
        if let Ok(secs) = secs.trim().parse() {
            timeline.push((secs, Step::Approve));
        }
    }
    if let Some(secs) = env_secs("HAL_INSTALL_TOOLCHAIN_AT") {
        timeline.push((secs, Step::InstallToolchain));
    }
    if let Some(secs) = env_secs("HAL_EXPAND_TOOLS_AT") {
        timeline.push((secs, Step::ExpandTools));
    }
    if let Some(secs) = env_secs("HAL_RESTART_AT") {
        timeline.push((secs, Step::Restart));
    }
    if let Some(secs) = env_secs("HAL_INTERRUPT_AT") {
        timeline.push((secs, Step::Interrupt));
    }
    if let Some(secs) = env_secs("HAL_EXIT_AFTER") {
        timeline.push((secs, Step::Exit));
    }
    if let Some(secs) = env_secs("HAL_STALL_AT") {
        timeline.push((secs, Step::Stall));
    }
    if let Some(secs) = env_secs("HAL_FRAMES_TEST_AT") {
        timeline.push((secs, Step::FramesTest));
    }
    crate::dev_terminals::install(window.map(Into::into), cx);
    if timeline.is_empty() {
        return;
    }
    timeline.sort_by(|a, b| a.0.total_cmp(&b.0));

    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut elapsed = 0.;
        for (at, step) in timeline {
            if at > elapsed {
                cx.background_executor().timer(Duration::from_secs_f32(at - elapsed)).await;
                elapsed = at;
            }
            run_step(step, window, cx);
        }
    })
    .detach();
}

enum Step {
    Screenshot(String),
    Command(String),
    Input(String, String, String),
    Keys(String),
    Crash(String),
    Reload(String),
    Customize(String),
    AddAccount(String, String, String),
    InstallToolchain,
    Create(String, String),
    Approve,
    ExpandTools,
    Interrupt,
    Restart,
    Exit,
    Stall,
    FramesTest,
}

/// A hook that needs a window, in a headless run: say so instead.
fn no_window(hook: &str) {
    log!("[dev] {hook} needs a window, and this run is headless");
}

fn run_step(step: Step, window: Option<WindowHandle<Root>>, cx: &mut AsyncApp) {
    match step {
        Step::Screenshot(path) => match window {
            Some(window) => screenshot(window, &path, cx),
            None => no_window("HAL_SCREENSHOTS"),
        },
        Step::Command(id) => cx.update(|cx| plugins::registry::run_command(&id, cx)),
        Step::Input(plugin, input, text) => {
            cx.update(|cx| plugins::inputs::set_text(&plugin, &input, &text, cx))
        }
        Step::Keys(spec) => {
            let Some(window) = window else { return no_window("HAL_KEYS") };
            let any: gpui::AnyWindowHandle = window.into();
            let _ = any.update(cx, |_, window, cx| {
                for keystroke in parse_keys(&spec) {
                    window.dispatch_keystroke(keystroke, cx);
                }
            });
        }
        Step::Crash(id) => cx.update(|cx| {
            if let Some(instance) = plugins::registry::instance(&id, cx) {
                instance.borrow_mut().dev_poison();
                plugins::registry::bump_epoch(cx);
            }
        }),
        Step::Reload(id) => cx.update(|cx| plugins::manager::reload_by_id(&id, cx)),
        Step::InstallToolchain => cx.update(plugins::toolchain::install),
        Step::Customize(id) => cx.update(|cx| plugins::manager::customize(&id, cx)),
        Step::AddAccount(provider, name, dir) => {
            let added =
                cx.update(|cx| crate::agent::accounts::add_account(&provider, name, dir, cx));
            cx.spawn(async move |_| match added.await {
                Ok(id) => log!("[dev] HAL_ADD_ACCOUNT: added {id} to {provider}"),
                Err(err) => log!("[dev] HAL_ADD_ACCOUNT: {err}"),
            })
            .detach();
        }
        Step::Create(name, idea) => cx.update(|cx| plugins::manager::create(&name, &idea, cx)),
        Step::Approve => cx.update(|cx| {
            let state = app_state::get(cx);
            let threads: Vec<_> = state.read(cx).all_threads().cloned().collect();
            for thread in threads {
                thread.update(cx, |t, cx| t.dev_approve_all(cx));
            }
        }),
        Step::ExpandTools => cx.update(|cx| with_active(cx, |t, cx| t.dev_expand_tools(cx))),
        Step::Interrupt => cx.update(|cx| {
            with_active(cx, |t, cx| {
                if let Err(err) = t.interrupt(cx) {
                    log!("[dev] interrupt: {err}");
                }
            })
        }),
        Step::Restart => cx.update(|cx| {
            if let Err(err) = crate::handoff::restart(cx) {
                log!("[dev] restart: {err}");
            }
        }),
        Step::Exit => cx.update(|cx| cx.quit()),
        // On the main thread, on purpose: what the watchdog is for.
        Step::Stall => std::thread::sleep(Duration::from_secs(10)),
        #[cfg(target_os = "macos")]
        Step::FramesTest => {
            let Some(window) = window else { return no_window("HAL_FRAMES_TEST_AT") };
            let misses = std::env::var("HAL_FRAMES_TEST_MISSES")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            cx.update(|cx| crate::frames::test(window.into(), misses, cx));
        }
        // The watchdog is AppKit's: there's nothing to test elsewhere.
        #[cfg(not(target_os = "macos"))]
        Step::FramesTest => {
            log!("[dev] HAL_FRAMES_TEST_AT: the frame watchdog is unavailable on this device")
        }
    }
}

/// `HAL_KEYS` syntax: plain characters, or `{cmd-k}`-style keystrokes.
pub fn parse_keys(spec: &str) -> Vec<gpui::Keystroke> {
    let mut out = Vec::new();
    let mut chars = spec.chars();
    while let Some(c) = chars.next() {
        if c == '{' {
            let name: String = chars.by_ref().take_while(|&c| c != '}').collect();
            let name: &'static str = name.leak(); // dev-only; parse wants 'static
            let parsed = gpui::Keystroke::parse(name).map_err(|e| e.to_string());
            match parsed {
                Ok(k) => out.push(k),
                Err(err) => log!("[dev] HAL_KEYS: bad keystroke {{{name}}}: {err}"),
            }
            continue;
        }
        let key = if c == ' ' { "space".to_owned() } else { c.to_lowercase().collect() };
        out.push(gpui::Keystroke {
            modifiers: gpui::Modifiers { shift: c.is_uppercase(), ..Default::default() },
            key,
            key_char: Some(c.to_string()),
        });
    }
    out
}

fn screenshot(window: WindowHandle<Root>, path: &str, cx: &mut AsyncApp) {
    match capture(window.into(), std::path::Path::new(path), 0, cx) {
        Ok(()) => log!("[dev] saved screenshot {path}"),
        Err(err) => log!("[dev] screenshot {path}: {err}"),
    }
}

/// Save what the app draws in `window` as a PNG, rendered by the app itself
/// (no Screen Recording permission; works when the window is covered). The
/// traffic lights are macOS's, so they're not in it. `max_width` (0: none)
/// scales it down to fit. Encodes on the calling thread: plugins' screenshots
/// use [`render_window`] and [`save_png`] to encode in the background.
pub fn capture(
    window: gpui::AnyWindowHandle,
    path: &std::path::Path,
    max_width: u32,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    save_png(render_window(window, cx)?, path, max_width)
}

/// [`capture`], with the web pages on screen painted in (GPUI's render of
/// the window leaves a clear hole where each one shows).
pub async fn capture_with_pages(
    window: gpui::AnyWindowHandle,
    path: &std::path::Path,
    max_width: u32,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    save_png(render_with_pages(window, cx).await?, path, max_width)
}

/// Draw a fresh frame of `window` with the web pages on screen painted in.
pub async fn render_with_pages(
    window: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<image::RgbaImage, String> {
    let mut image = render_window(window, cx)?;
    paste_pages(window, &mut image, cx).await;
    Ok(image)
}

/// Paint the web pages on screen into `image`, a render of `window`.
pub async fn paste_pages(
    window: gpui::AnyWindowHandle,
    image: &mut image::RgbaImage,
    cx: &mut AsyncApp,
) {
    #[cfg(target_os = "macos")]
    {
        let width =
            window.update(cx, |_, window, _| window.viewport_size().width.as_f32()).unwrap_or(0.);
        let pages = cx.update(|_| crate::ui::webview::capture_pages());
        for (bounds, visible, picture) in pages {
            if let Ok(Some(picture)) = picture.await {
                crate::ui::webview::paste_page(image, width, bounds, visible, &picture);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, image, cx);
}

/// Draw a fresh frame of `window` and return it. Main thread only.
#[cfg(feature = "window-capture")]
pub fn render_window(
    window: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<image::RgbaImage, String> {
    // Draw a frame first: macOS doesn't redraw hidden windows, and the
    // capture uses the last drawn frame. A frame like any other, not a
    // refresh: views that didn't change are reused, so the picture is what
    // the window shows, stale views included. Views whose plugins changed
    // what they draw catch up first: a covered window gets no frames, so the
    // check that runs before each one hasn't.
    cx.update(|cx| plugins::root::catch_up(window, cx));
    window
        .update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            pump_frames(window, cx);
            window.render_to_image()
        })
        .map_err(|_| "The window is gone.".to_owned())?
        .map_err(|err| format!("Couldn't render the window: {err:#}"))
}

/// `HAL_PUMP_FRAMES`: draw the frames that were asked for, as the display
/// would, logging each one's time (see the module docs).
#[cfg(feature = "window-capture")]
pub fn pump_frames(window: &mut gpui::Window, cx: &mut App) {
    if std::env::var_os("HAL_PUMP_FRAMES").is_none_or(|v| v != "1") {
        return;
    }
    let mut times = Vec::new();
    for _ in 0..125 {
        std::thread::sleep(Duration::from_millis(8));
        if window.simulate_next_frame(cx) == 0 {
            break;
        }
        let start = std::time::Instant::now();
        window.draw(cx).clear(cx);
        times.push(start.elapsed());
    }
    if times.is_empty() {
        return;
    }
    let ms = |d: &Duration| format!("{:.2}", d.as_secs_f64() * 1000.);
    eprintln!(
        "[pump] {} frames: {}",
        times.len(),
        times.iter().map(ms).collect::<Vec<_>>().join(" ")
    );
}

#[cfg(not(feature = "window-capture"))]
pub fn render_window(
    _: gpui::AnyWindowHandle,
    _: &mut AsyncApp,
) -> Result<image::RgbaImage, String> {
    Err("This build can't render its window (built without the window-capture feature).".into())
}

/// Scale `image` to at most `max_width` wide (0: as is), encode it as PNG and
/// write it atomically, so watchers never see half a file. Slow for a big
/// window: keep it off the main thread where you can.
pub fn save_png(
    image: image::RgbaImage,
    path: &std::path::Path,
    max_width: u32,
) -> Result<(), String> {
    let image = if max_width > 0 && image.width() > max_width {
        let height =
            (u64::from(image.height()) * u64::from(max_width) / u64::from(image.width())).max(1);
        image::imageops::resize(
            &image,
            max_width,
            u32::try_from(height).unwrap_or(u32::MAX),
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|err| format!("Couldn't encode the screenshot: {err}"))?;
    crate::plugins::fs::write_atomic(path, png.get_ref())
}
