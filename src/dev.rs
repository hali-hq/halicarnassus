//! Environment-driven hooks for scripted testing of the app.
//!
//! - `HAL_MODEL="haiku"`, `HAL_EFFORT="high"`, `HAL_MODE="full"` (auto|ask|edits|plan|full)
//!   settings for the active thread at startup
//! - `HAL_LAYOUT="hal.layouts/focus"`  switch layout at startup
//! - `HAL_AUTOSEND="prompt"`           send a prompt to the active thread
//! - `HAL_SCREENSHOTS="3:/tmp/a.png,12:/tmp/b.png"` save the window at those
//!   second marks (needs `--features dev-screenshot`)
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
//! - `HAL_EXIT_AFTER="20"`             quit after N seconds
//! - `HAL_DATA_DIR=/tmp/x`             keep data somewhere other than the real store
//! - `HAL_GRANT_ALL=1`                 allow every capability a plugin asks for ("process")
//!   without the approval dialog (see src/processes/grants.rs)

use std::time::Duration;

use gpui::{App, AsyncApp, WindowHandle};

use crate::{
    app_state,
    claude::PermissionMode,
    plugins::{self, root::Root},
};

fn env_secs(key: &str) -> Option<f32> {
    std::env::var(key).ok()?.parse().ok()
}

fn with_active(cx: &mut App, f: impl FnOnce(&mut crate::thread::Thread, &mut gpui::Context<crate::thread::Thread>)) {
    let state = app_state::get(cx);
    if let Some(thread) = state.read(cx).active.clone() {
        thread.update(cx, f);
    }
}

pub fn install(window: WindowHandle<Root>, cx: &mut App) {
    if let Ok(model) = std::env::var("HAL_MODEL") {
        with_active(cx, |t, cx| t.set_model(Some(model), cx));
    }
    if let Ok(effort) = std::env::var("HAL_EFFORT") {
        with_active(cx, |t, cx| t.set_effort(Some(effort), cx));
    }
    if let Ok(mode) = std::env::var("HAL_MODE") {
        let mode = match mode.as_str() {
            "auto" => PermissionMode::Auto,
            "edits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "full" => PermissionMode::FullAccess,
            _ => PermissionMode::Ask,
        };
        with_active(cx, |t, cx| t.set_mode(mode, cx));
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
    timed("HAL_CUSTOMIZE", &|id| Some(Step::Customize(id)));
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
    if let Some(secs) = env_secs("HAL_INTERRUPT_AT") {
        timeline.push((secs, Step::Interrupt));
    }
    if let Some(secs) = env_secs("HAL_EXIT_AFTER") {
        timeline.push((secs, Step::Exit));
    }
    if timeline.is_empty() {
        return;
    }
    timeline.sort_by(|a, b| a.0.total_cmp(&b.0));

    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut elapsed = 0.;
        for (at, step) in timeline {
            if at > elapsed {
                cx.background_executor()
                    .timer(Duration::from_secs_f32(at - elapsed))
                    .await;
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
    Customize(String),
    InstallToolchain,
    Create(String, String),
    Approve,
    ExpandTools,
    Interrupt,
    Exit,
}

fn run_step(step: Step, window: WindowHandle<Root>, cx: &mut AsyncApp) {
    match step {
        Step::Screenshot(path) => screenshot(window, &path, cx),
        Step::Command(id) => cx.update(|cx| plugins::registry::run_command(&id, cx)),
        Step::Input(plugin, input, text) => {
            cx.update(|cx| plugins::inputs::set_text(&plugin, &input, &text, cx))
        }
        Step::InstallToolchain => cx.update(plugins::toolchain::install),
        Step::Customize(id) => cx.update(|cx| plugins::manager::customize(&id, cx)),
        Step::Create(name, idea) => cx.update(|cx| plugins::manager::create(&name, &idea, cx)),
        Step::Approve => cx.update(|cx| {
            let state = app_state::get(cx);
            let threads: Vec<_> = state.read(cx).all_threads().cloned().collect();
            for thread in threads {
                thread.update(cx, |t, cx| t.dev_approve_all(cx));
            }
        }),
        Step::ExpandTools => cx.update(|cx| with_active(cx, |t, cx| t.dev_expand_tools(cx))),
        Step::Interrupt => cx.update(|cx| with_active(cx, |t, cx| t.interrupt(cx))),
        Step::Exit => cx.update(|cx| cx.quit()),
    }
}

#[cfg(feature = "dev-screenshot")]
fn screenshot(window: WindowHandle<Root>, path: &str, cx: &mut AsyncApp) {
    // Draw a fresh frame first: macOS doesn't redraw hidden windows, and the
    // capture uses the last drawn frame.
    let any: gpui::AnyWindowHandle = window.into();
    let result = any.update(cx, |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.render_to_image()
    });
    match result {
        Ok(Ok(image)) => match image.save(path) {
            Ok(()) => eprintln!("[dev] saved screenshot {path}"),
            Err(err) => eprintln!("[dev] couldn't save {path}: {err}"),
        },
        Ok(Err(err)) => eprintln!("[dev] render_to_image failed: {err:#}"),
        Err(err) => eprintln!("[dev] window gone: {err:#}"),
    }
}

#[cfg(not(feature = "dev-screenshot"))]
fn screenshot(_: WindowHandle<Root>, path: &str, _: &mut AsyncApp) {
    eprintln!("[dev] skipping screenshot {path}: build with --features dev-screenshot");
}
