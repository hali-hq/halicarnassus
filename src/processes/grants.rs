//! Capability approval: a plugin's manifest asks for "process", the user
//! allows or declines it once per plugin id, and the answer is saved in
//! `ui.json` (`UiConfig::capabilities`).
//!
//! The question is a native dialog, shown the first time the plugin tries to
//! spawn. `hal grant <id>` / `hal revoke <id>` change the answer later, and
//! `HAL_GRANT_ALL=1` allows everything (scripted tests).

use std::{cell::RefCell, collections::VecDeque, time::Duration};

use gpui::{App, PromptButton, PromptLevel};

use crate::plugins::{
    config::{self, UiConfig},
    registry::{self as plugins, PluginRegistry},
    runtime::t,
};

/// The capability processes need.
pub const CAPABILITY: &str = "process";

fn grant_all() -> bool {
    std::env::var("HAL_GRANT_ALL").is_ok_and(|v| v == "1")
}

/// The user's answer for `plugin` and `capability`: None if not asked yet.
pub fn is_allowed(plugin: &str, capability: &str, cx: &App) -> Option<bool> {
    if grant_all() {
        return Some(true);
    }
    cx.try_global::<UiConfig>()?
        .capabilities
        .get(plugin)?
        .get(capability)
        .copied()
}

/// Record the user's answer. Declining stops the plugin's processes. Every
/// plugin hears `plugins-changed`, so one waiting for approval can retry.
pub fn grant(plugin: &str, capability: &str, allow: bool, cx: &mut App) {
    config::update(cx, |c| {
        c.capabilities
            .entry(plugin.to_owned())
            .or_default()
            .insert(capability.to_owned(), allow);
    });
    if !allow && capability == CAPABILITY {
        super::kill_plugin(plugin);
    }
    PENDING.with(|p| p.borrow_mut().retain(|(id, cap)| !(id == plugin && cap == capability)));
    plugins::broadcast(t::HostEvent::PluginsChanged, cx);
}

thread_local! {
    /// Questions waiting to be asked (or being asked: the front one).
    static PENDING: RefCell<VecDeque<(String, String)>> = RefCell::default();
    static ASKING: RefCell<bool> = const { RefCell::new(false) };
}

/// Ask the user (once) whether `plugin` may have `capability`. Questions are
/// asked one at a time, as a dialog on the app's window.
pub fn request_approval(plugin: &str, capability: &str, cx: &mut App) {
    if is_allowed(plugin, capability, cx).is_some() {
        return;
    }
    let queued = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        let item = (plugin.to_owned(), capability.to_owned());
        if p.contains(&item) {
            return false;
        }
        p.push_back(item);
        true
    });
    if queued {
        ask_next(cx);
    }
}

fn ask_next(cx: &mut App) {
    if ASKING.with(|a| *a.borrow()) {
        return;
    }
    let Some((plugin, capability)) = PENDING.with(|p| p.borrow().front().cloned()) else { return };
    if is_allowed(&plugin, &capability, cx).is_some() {
        PENDING.with(|p| p.borrow_mut().pop_front());
        return ask_next(cx);
    }
    let name = cx
        .global::<PluginRegistry>()
        .entries
        .iter()
        .filter_map(|e| e.manifest.as_ref())
        .find(|m| m.id == plugin)
        .map_or_else(|| plugin.clone(), |m| m.name.clone());
    let message = format!("Allow “{name}” to run programs?");
    let detail = format!(
        "The plugin {plugin} wants to start processes and terminals on your Mac, as you. They can \
         read and change your files like anything you run in a terminal.\n\nOnly allow plugins you \
         trust. You can change this later with `hal grant` or `hal revoke`."
    );
    let window = cx.windows().into_iter().next();
    let receiver = window.and_then(|w| {
        w.update(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&detail),
                &[PromptButton::ok("Allow"), PromptButton::cancel("Don't Allow")],
                cx,
            )
        })
        .ok()
    });
    let Some(receiver) = receiver else {
        // No window yet (still starting up): try again shortly.
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            cx.update(ask_next);
        })
        .detach();
        return;
    };
    ASKING.with(|a| *a.borrow_mut() = true);
    cx.spawn(async move |cx| {
        let answer = receiver.await;
        cx.update(|cx| {
            ASKING.with(|a| *a.borrow_mut() = false);
            let decided = is_allowed(&plugin, &capability, cx).is_some();
            match answer {
                // Answered meanwhile (`hal grant`/`revoke`): that wins.
                _ if decided => {
                    PENDING.with(|p| p.borrow_mut().retain(|(id, cap)| !(id == &plugin && cap == &capability)));
                }
                Ok(ix) => grant(&plugin, &capability, ix == 0, cx),
                // Dismissed without an answer: ask again next time it tries.
                Err(_) => {
                    PENDING.with(|p| p.borrow_mut().retain(|(id, cap)| !(id == &plugin && cap == &capability)));
                }
            }
            ask_next(cx);
        });
    })
    .detach();
}
