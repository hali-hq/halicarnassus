//! Windows a thread asked for while the user was elsewhere.
//!
//! A plugin a thread calls (`hal call preview show …`) may open a window
//! over the whole app: a modal, a full-screen view. If the thread isn't on
//! screen, the user is in another workspace or tab, at other work, and a
//! window popping up there pulls them away. So the window is held, and a
//! notification says which thread wants to show something. Clicking it
//! goes to the thread (its workspace, its pane) and opens the window over
//! it; its "Show here" button opens the window where the user is. One held
//! window per plugin: a later one replaces it.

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

/// The notification's button that opens the window where the user is,
/// rather than at the thread.
const SHOW_HERE: &str = "show-here";

/// A window waiting on a click: what opens it, and the thread it's for.
struct Window {
    effect: Effect,
    thread: String,
}

/// The windows waiting on a click, by notification key; and the plugins
/// that held one since `hal call` last asked ([`just_held`]).
#[derive(Default)]
struct Held {
    windows: HashMap<String, Window>,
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
    let effect_about = about(&effect);
    let held = cx.default_global::<Held>();
    held.windows.insert(key.clone(), Window { effect, thread: thread.to_owned() });
    held.fresh.insert(plugin_id.to_owned());
    let spec = t::NotificationSpec {
        key,
        kind: "hal.held-window".into(),
        level: t::NotificationLevel::Info,
        title: format!("{title} wants to show something"),
        body: Some(body(&plugin, effect_about.as_deref())),
        open: None,
        actions: vec![t::NotificationAction { id: SHOW_HERE.into(), label: "Show here".into() }],
        sticky: true,
    };
    let id = notifications::next_id();
    notifications::notify(id, notifications::HAL, "hal", spec, cx);
}

/// What the window says it shows: the optional string `about` in its
/// props (`{"about": "Tab bar fix (3 files)"}`), on one line.
fn about(effect: &Effect) -> Option<String> {
    let (Effect::OpenModal(_, props)
    | Effect::OpenFullscreen(_, props)
    | Effect::OpenBlocking(_, props)) = effect
    else {
        return None;
    };
    let props: serde_json::Value = serde_json::from_str(props).ok()?;
    let about = props.get("about")?.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
    if about.is_empty() {
        return None;
    }
    Some(match about.char_indices().nth(ABOUT_MAX) {
        // After the last word kept: "that should…", not "that should …".
        Some((cut, _)) => format!("{}…", about.get(..cut).unwrap_or(&about).trim_end()),
        None => about,
    })
}

/// Characters of a window's `about` the notification shows.
const ABOUT_MAX: usize = 160;

/// The notification's text: what the window shows, when it says.
fn body(plugin: &str, about: Option<&str>) -> String {
    match about {
        // No full stop after one it already ends with.
        Some(about) if about.ends_with(['…', '.', '!', '?']) => {
            format!("{plugin}: {about} Click to go to the thread and see it.")
        }
        Some(about) => format!("{plugin}: {about}. Click to go to the thread and see it."),
        None => format!("{plugin}: click to go to the thread and see it."),
    }
}

/// The user clicked the app's notification `key` (`action`: one of its
/// buttons): if it holds a window, open it, at its thread unless the
/// button was "Show here". Returns whether it did hold one.
pub fn activated(key: &str, action: Option<&str>, cx: &mut App) -> bool {
    let Some(plugin_id) = key.strip_prefix(KEY_PREFIX) else { return false };
    let Some(window) = cx.default_global::<Held>().windows.remove(key) else { return false };
    let plugin_id = plugin_id.to_owned();
    let known = app_state::get(cx).read(cx).thread(&window.thread, cx).is_some();
    if action == Some(SHOW_HERE) || !known {
        super::registry::apply_effects(&plugin_id, vec![window.effect], cx);
        return true;
    }
    // As a click on the thread in the sidebar: to its workspace and pane.
    let reference = format!("thread:{}", window.thread);
    super::registry::open(reference, t::Placement::Auto, notifications::HAL, cx);
    // The layout gives the thread's pane the keyboard once it's drawn, on
    // timers (the last at 250 ms): the window opens after, so it has the
    // keyboard, and gives it back to the thread when it closes.
    let provenance = super::provenance::capture();
    cx.spawn(async move |cx| {
        provenance
            .within(async move {
                cx.background_executor().timer(SETTLE).await;
                cx.update(|cx| super::registry::apply_effects(&plugin_id, vec![window.effect], cx));
            })
            .await
    })
    .detach();
    true
}

/// How long going to a thread takes to settle, keyboard included, before
/// its window opens over it.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(350);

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

#[cfg(test)]
mod tests {
    use super::*;

    fn fullscreen(props: &str) -> Effect {
        Effect::OpenFullscreen("hal.preview/preview".into(), props.into())
    }

    #[test]
    fn a_held_window_says_what_it_shows_when_it_can() {
        let said = |props: &str| body("Preview", about(&fullscreen(props)).as_deref());
        assert_eq!(
            said(r#"{"about": "Tab bar fix (3 files)"}"#),
            "Preview: Tab bar fix (3 files). Click to go to the thread and see it."
        );
        // One line, without a doubled full stop.
        assert_eq!(
            said(r#"{"about": " Dark\nmode. "}"#),
            "Preview: Dark mode. Click to go to the thread and see it."
        );
        // Without it (or blank, or not text, or not JSON): as before.
        let plain = "Preview: click to go to the thread and see it.";
        for props in ["{}", r#"{"about": "  "}"#, r#"{"about": 3}"#, "not json", ""] {
            assert_eq!(said(props), plain, "{props}");
        }
        let long = about(&fullscreen(&format!(r#"{{"about": "{}"}}"#, "x".repeat(500)))).unwrap();
        assert_eq!(long.chars().count(), ABOUT_MAX + 1);
        // Cut after a word, and no full stop after the "…" (or a "!").
        let words = format!(r#"{{"about": "{}"}}"#, "abc ".repeat(100));
        let cut = said(&words);
        assert!(cut.contains("abc… Click to go"), "{cut}");
        assert_eq!(
            said(r#"{"about": "Done!"}"#),
            "Preview: Done! Click to go to the thread and see it."
        );
        // Any window, not just a full-screen one.
        let modal = Effect::OpenModal("p/w".into(), r#"{"about": "A"}"#.into());
        assert_eq!(about(&modal).as_deref(), Some("A"));
    }
}
