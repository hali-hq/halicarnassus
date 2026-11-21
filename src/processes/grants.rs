//! Capability approval: a plugin's manifest asks for "process", the user
//! allows or declines it once per plugin id, and the answer is saved in
//! `ui.json` (`UiConfig::capabilities`).
//!
//! The question is an in-app card the window root draws (src/plugins/root.rs)
//! the first time the plugin tries to spawn: not a native sheet, which would
//! block quitting while open and can't be dismissed when the answer arrives
//! another way. `hal grant <id>` / `hal revoke <id>` answer it too, and
//! `HAL_GRANT_ALL=1` allows everything (scripted tests).

use gpui::{App, Global};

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

/// A question waiting for the user.
#[derive(Clone, PartialEq)]
pub struct Question {
    pub plugin: String,
    /// The plugin's display name.
    pub name: String,
    pub capability: String,
}

/// Questions waiting to be answered, oldest first. The root shows the first.
#[derive(Default)]
pub struct PendingApprovals(pub Vec<Question>);

impl Global for PendingApprovals {}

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

/// Whether the user is being asked about `plugin` right now.
pub fn is_pending(plugin: &str, capability: &str, cx: &App) -> bool {
    cx.try_global::<PendingApprovals>()
        .is_some_and(|p| p.0.iter().any(|q| q.plugin == plugin && q.capability == capability))
}

/// Record the user's answer (from the card or `hal`). Declining stops the
/// plugin's processes. Every plugin hears `plugins-changed`, so one waiting
/// for approval can retry.
pub fn grant(plugin: &str, capability: &str, allow: bool, cx: &mut App) {
    config::update(cx, |c| {
        c.capabilities
            .entry(plugin.to_owned())
            .or_default()
            .insert(capability.to_owned(), allow);
    });
    eprintln!("[processes] {plugin}: “{capability}” {}", if allow { "allowed" } else { "declined" });
    if !allow && capability == CAPABILITY {
        super::kill_plugin(plugin);
    }
    if is_pending(plugin, capability, cx) {
        cx.global_mut::<PendingApprovals>()
            .0
            .retain(|q| !(q.plugin == plugin && q.capability == capability));
    }
    plugins::broadcast(t::HostEvent::PluginsChanged, cx);
}

/// Ask the user (once) whether `plugin` may have `capability`.
pub fn request_approval(plugin: &str, capability: &str, cx: &mut App) {
    if is_allowed(plugin, capability, cx).is_some() || is_pending(plugin, capability, cx) {
        return;
    }
    let name = cx
        .try_global::<PluginRegistry>()
        .and_then(|r| {
            r.entries
                .iter()
                .filter_map(|e| e.manifest.as_ref())
                .find(|m| m.id == plugin)
                .map(|m| m.name.clone())
        })
        .unwrap_or_else(|| plugin.to_owned());
    eprintln!("[processes] asking the user whether {plugin} may use “{capability}”");
    cx.default_global::<PendingApprovals>().0.push(Question {
        plugin: plugin.to_owned(),
        name,
        capability: capability.to_owned(),
    });
    cx.refresh_windows();
}
