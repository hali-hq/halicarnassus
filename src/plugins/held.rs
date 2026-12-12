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

/// A window waiting on a click: the plugin, what opens it, and the thread
/// it's for.
struct Window {
    plugin_id: String,
    opens: Opens,
    thread: String,
}

/// What opens a held window.
enum Opens {
    Effect(Effect),
    /// `hal call <plugin> <method> <args…>` as the thread made it, run on
    /// the click with no thread, so its window opens there and then.
    Call {
        method: String,
        args: Vec<String>,
        cwd: String,
    },
}

/// The windows waiting on a click, by notification key; and the plugins
/// that held one since `hal call` last asked ([`just_held`]).
#[derive(Default)]
struct Held {
    windows: HashMap<String, Window>,
    fresh: HashSet<String>,
    /// The last held call's number: each one's key has its own.
    calls: u64,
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
    let about = about(&effect);
    cx.default_global::<Held>().fresh.insert(plugin_id.to_owned());
    notify(key, plugin_id, thread, Opens::Effect(effect), about.as_deref(), cx);
}

/// Keep thread `thread`'s call `hal call <plugin_id> <method> <args…>`
/// (run in folder `cwd`), which opens a window, and tell the user with a
/// notification of its own whose click makes the call. `about` is what
/// it shows (see [`one_line`]). Each call is held on its own, whether the
/// thread is on screen or not.
pub fn hold_call(
    plugin_id: &str,
    thread: &str,
    method: &str,
    args: Vec<String>,
    cwd: String,
    about: Option<&str>,
    cx: &mut App,
) {
    // Only those whose notification is still up: the rest went unseen.
    let live: HashSet<String> = cx
        .try_global::<notifications::Notifications>()
        .map(|n| n.items().iter().map(|n| n.key.clone()).collect())
        .unwrap_or_default();
    let held = cx.default_global::<Held>();
    held.windows.retain(|key, _| live.contains(key));
    held.calls += 1;
    let key = format!("{KEY_PREFIX}{plugin_id}#{}", held.calls);
    let opens = Opens::Call { method: method.to_owned(), args, cwd };
    notify(key, plugin_id, thread, opens, about, cx);
}

/// Hold `opens` under notification `key` and send that notification.
fn notify(
    key: String,
    plugin_id: &str,
    thread: &str,
    opens: Opens,
    about: Option<&str>,
    cx: &mut App,
) {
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
    let window = Window { plugin_id: plugin_id.to_owned(), opens, thread: thread.to_owned() };
    cx.default_global::<Held>().windows.insert(key.clone(), window);
    let spec = t::NotificationSpec {
        key,
        kind: "hal.held-window".into(),
        level: t::NotificationLevel::Info,
        title: format!("{title} wants to show something"),
        body: Some(body(&plugin, about)),
        // None, so it's never quiet: it shows even over its own thread.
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
    Some(one_line(props.get("about")?.as_str()?)).filter(|a| !a.is_empty())
}

/// `about` on one line, cut to [`ABOUT_MAX`] characters.
pub fn one_line(about: &str) -> String {
    let about = about.split_whitespace().collect::<Vec<_>>().join(" ");
    match about.char_indices().nth(ABOUT_MAX) {
        // After the last word kept: "that should…", not "that should …".
        Some((cut, _)) => format!("{}…", about.get(..cut).unwrap_or(&about).trim_end()),
        None => about,
    }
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
    if !key.starts_with(KEY_PREFIX) {
        return false;
    }
    let Some(Window { plugin_id, opens, thread }) = cx.default_global::<Held>().windows.remove(key)
    else {
        return false;
    };
    let known = app_state::get(cx).read(cx).thread(&thread, cx).is_some();
    if at_once(action == Some(SHOW_HERE), known, on_screen(&thread, cx)) {
        open(&plugin_id, opens, cx);
        return true;
    }
    // As a click on the thread in the sidebar: to its workspace and pane.
    let reference = format!("thread:{thread}");
    super::registry::open(reference, t::Placement::Auto, notifications::HAL, cx);
    // The layout gives the thread's pane the keyboard once it's drawn, on
    // timers (the last at 250 ms): the window opens after, so it has the
    // keyboard, and gives it back to the thread when it closes.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        cx.update(|cx| open(&plugin_id, opens, cx));
    })
    .detach();
    true
}

/// Open plugin `plugin_id`'s held window: apply its effect, or make its
/// call. A call that fails (the plugin gone) says why in a notification.
fn open(plugin_id: &str, opens: Opens, cx: &mut App) {
    match opens {
        Opens::Effect(effect) => super::registry::apply_effects(plugin_id, vec![effect], cx),
        Opens::Call { method, args, cwd } => {
            #[cfg(test)]
            {
                tests::REPLAYED.with_borrow_mut(|r| r.push((plugin_id.to_owned(), args.clone())));
            }
            let caller = t::Caller { plugin: None, thread: None, cwd };
            if let Err(why) = super::registry::call_method(plugin_id, &method, &args, &caller, cx) {
                let spec = t::NotificationSpec {
                    key: String::new(),
                    kind: "hal.held-window.failed".into(),
                    level: t::NotificationLevel::Error,
                    title: "Couldn't show it".into(),
                    body: Some(why),
                    open: None,
                    actions: Vec::new(),
                    sticky: false,
                };
                notifications::notify(
                    notifications::next_id(),
                    notifications::HAL,
                    "hal",
                    spec,
                    cx,
                );
            }
        }
    }
}

/// Whether a click opens the window where the user is, at once: they
/// asked for it here, the thread is gone, or they're at it already (going
/// there would only move the keyboard and wait).
fn at_once(show_here: bool, known: bool, on_screen: bool) -> bool {
    show_here || !known || on_screen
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
pub(super) mod tests {
    use super::*;

    thread_local! {
        /// The held calls made on a click, in order: (plugin, args).
        pub static REPLAYED: std::cell::RefCell<Vec<(String, Vec<String>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    /// The app's notifications: (id, key, body, open, sticky).
    fn shown(cx: &App) -> Vec<(u64, String, String, Option<String>, bool)> {
        cx.try_global::<notifications::Notifications>()
            .map(|n| {
                n.items()
                    .iter()
                    .map(|n| {
                        let body = n.body.clone().unwrap_or_default();
                        (n.id, n.key.clone(), body, n.open.clone(), n.sticky)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Each held call has a notification of its own, never quiet, and a
    /// click makes that call, whatever order they're clicked in.
    #[test]
    fn each_held_call_waits_on_its_own_notification() {
        let app = super::super::registry::tests::bare_app();
        REPLAYED.with_borrow_mut(Vec::clear);
        let (a, b) = (words("--title First a.png"), words("1 --caption Second b.png c.png"));
        app.update(|cx| {
            hold_call("hal.preview", "t1", "show", a.clone(), "/w".into(), Some("First"), cx);
            let second = Some("Second (2 files)");
            hold_call("hal.preview", "t1", "show-at", b.clone(), "/w".into(), second, cx);
        });
        let held = app.update(|cx| shown(cx));
        assert_eq!(held.len(), 2, "{held:?}");
        let [(first, first_key, first_body, ..), (second, second_key, second_body, ..)] =
            held.as_slice()
        else {
            unreachable!()
        };
        assert_ne!(first_key, second_key);
        assert!(first_body.starts_with("hal.preview: First."), "{first_body}");
        assert!(second_body.starts_with("hal.preview: Second (2 files)."), "{second_body}");
        assert!(held.iter().all(|(_, _, _, open, sticky)| open.is_none() && *sticky));
        // The later one first: its own words, then the earlier one's.
        let (first, second) = (*first, *second);
        app.update(|cx| notifications::activate(second, None, cx));
        app.run_until_parked();
        app.update(|cx| notifications::activate(first, Some(SHOW_HERE.into()), cx));
        app.run_until_parked();
        let replayed = REPLAYED.with_borrow(Clone::clone);
        let plugin = || "hal.preview".to_owned();
        assert_eq!(replayed, [(plugin(), b), (plugin(), a)]);
        // The preview isn't loaded here: the user is told why.
        let after = app.update(|cx| shown(cx));
        assert!(after.iter().all(|(_, key, ..)| key.is_empty()), "{after:?}");
        let kinds = app.update(|cx| {
            let n = cx.global::<notifications::Notifications>();
            n.items().iter().map(|n| n.kind.clone()).collect::<Vec<_>>()
        });
        assert_eq!(kinds, ["hal.held-window.failed"; 2]);
        assert!(app.update(|cx| cx.default_global::<Held>().windows.is_empty()));
    }

    /// A click opens it at once when the user is at its thread already,
    /// asked for it here, or the thread is gone; else it goes there first.
    #[test]
    fn a_click_goes_to_the_thread_only_when_it_must() {
        assert!(!at_once(false, true, false));
        assert!(at_once(false, true, true));
        assert!(at_once(true, true, false));
        assert!(at_once(false, false, false));
    }

    /// A dismissed call is dropped, and one whose notification went without
    /// a word goes on the next hold.
    #[test]
    fn calls_go_with_their_notifications() {
        let app = super::super::registry::tests::bare_app();
        app.update(|cx| {
            for file in ["a.png", "b.png"] {
                hold_call("hal.preview", "t1", "show", words(file), "/w".into(), None, cx);
            }
            let held = shown(cx);
            assert_eq!(held[0].2, "hal.preview: click to go to the thread and see it.");
            notifications::dismiss(held[0].0, cx);
            assert!(!activated(&held[0].1, None, cx));
            notifications::withdraw(notifications::HAL, &held[1].1, cx);
            hold_call("hal.preview", "t1", "show", words("c.png"), "/w".into(), None, cx);
            let keys: Vec<String> = cx.default_global::<Held>().windows.keys().cloned().collect();
            assert_eq!(keys, [shown(cx)[0].1.clone()]);
        });
    }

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
