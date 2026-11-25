//! Windows a thread asked for while the user was elsewhere.
//!
//! A plugin a thread calls (`hal call preview show …`) may open a window
//! over the whole app: a modal, a full-screen view. If the thread isn't on
//! screen, the user is in another workspace or tab, at other work, and a
//! window popping up there pulls them away. So the window is held, and a
//! notification says which thread wants to show something; clicking it
//! opens the window. One held window per plugin: a later one replaces it.

use std::collections::{HashMap, HashSet};

use gpui::{App, Global};

use super::{
    config::UiConfig,
    notifications,
    registry::PluginRegistry,
    runtime::{Effect, t},
};
use crate::app_state;

/// What a notification's key starts with when it holds a window: the rest
/// is the plugin's id.
const KEY_PREFIX: &str = "held-window:";

/// The windows waiting on a click, by notification key; and the plugins
/// that held one since `hal call` last asked ([`just_held`]).
#[derive(Default)]
struct Held {
    windows: HashMap<String, Effect>,
    fresh: HashSet<String>,
}

impl Global for Held {}

/// Whether `effect` opens a window over the app, which [`hold`] can keep.
pub fn is_window(effect: &Effect) -> bool {
    matches!(effect, Effect::OpenModal(..) | Effect::OpenFullscreen(..) | Effect::OpenBlocking(..))
}

/// Whether thread `thread` is on screen, so a window it asks for shows
/// where the user already is.
pub fn on_screen(thread: &str, cx: &App) -> bool {
    let reference = format!("thread:{thread}");
    cx.try_global::<super::screen::Screen>()
        .is_some_and(|s| s.views.iter().any(|v| v.reference == reference))
}

/// Keep `effect` (a window, see [`is_window`]) that plugin `plugin_id`
/// opened for thread `thread`, and tell the user, with a notification
/// whose click opens it.
pub fn hold(plugin_id: &str, thread: &str, effect: Effect, cx: &mut App) {
    let key = format!("{KEY_PREFIX}{plugin_id}");
    let plugin = cx
        .global::<PluginRegistry>()
        .manifests(cx.global::<UiConfig>())
        .into_iter()
        .find(|m| m.id == plugin_id)
        .map_or_else(|| plugin_id.to_owned(), |m| m.name.clone());
    let state = app_state::get(cx).read(cx);
    let title = state
        .thread(thread, cx)
        .and_then(|t| t.read(cx).title.as_ref().map(ToString::to_string))
        .unwrap_or_else(|| "A thread".to_owned());
    let held = cx.default_global::<Held>();
    held.windows.insert(key.clone(), effect);
    held.fresh.insert(plugin_id.to_owned());
    let spec = t::NotificationSpec {
        key,
        kind: "hal.held-window".into(),
        level: t::NotificationLevel::Info,
        title: format!("{title} wants to show something"),
        body: Some(format!("{plugin}: click to open it.")),
        open: None,
        actions: Vec::new(),
        sticky: true,
    };
    let id = notifications::next_id();
    notifications::notify(id, notifications::HAL, "hal", spec, cx);
}

/// The user clicked the app's notification `key`: if it holds a window,
/// open it. Returns whether it did hold one.
pub fn activated(key: &str, cx: &mut App) -> bool {
    let Some(plugin_id) = key.strip_prefix(KEY_PREFIX) else { return false };
    let Some(effect) = cx.default_global::<Held>().windows.remove(key) else { return false };
    let plugin_id = plugin_id.to_owned();
    super::registry::apply_effects(&plugin_id, vec![effect], cx);
    true
}

/// The notification holding a window went without a click: drop the window.
pub fn dismissed(key: &str, cx: &mut App) {
    if key.starts_with(KEY_PREFIX) {
        cx.default_global::<Held>().windows.remove(key);
    }
}

/// Whether plugin `plugin_id` held a window since this was last asked, so
/// `hal call` can tell the thread its window waits on the user.
pub fn just_held(plugin_id: &str, cx: &mut App) -> bool {
    cx.default_global::<Held>().fresh.remove(plugin_id)
}
