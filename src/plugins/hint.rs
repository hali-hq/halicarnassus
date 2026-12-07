//! The modifier hint (`set-modifier-hint`): a plugin's panel shown at the
//! bottom of the window while the user holds modifier keys and nothing else,
//! e.g. to list the shortcuts they start. Plugins can also watch the hold
//! without a panel (`watch-modifiers`), to draw something of their own
//! while it lasts: they're told on the same terms, after their own delay.
//!
//! The host only watches: it never takes a keystroke or a click. Modifier
//! changes come from the root view (`Root`), keystrokes from the app's
//! keystroke interceptor (they go on to do what they always do), and the
//! panel is drawn by `Root` while [`ModifierHint::shown`] says so.

use std::time::Duration;

use gpui::{App, Global, Modifiers, Window};

use super::{registry, runtime::t};
use crate::processes::grants::PendingApprovals;

/// Who shows a hint, and what it shows.
#[derive(Default)]
pub struct ModifierHint {
    owner: Option<Owner>,
    /// The modifiers held now, as last reported.
    held: Modifiers,
    /// Bumped whenever the hold changes or ends, so a timer started for an
    /// earlier one does nothing.
    generation: u64,
    /// A key or a click came during this hold: no hint until every modifier
    /// is released.
    spent: bool,
    /// Showing: the qualified panel and its props.
    shown: Option<(String, String)>,
    /// Plugins told about the hold (`watch-modifiers`), one each.
    watchers: Vec<Watcher>,
}

/// A plugin watching the hold.
struct Watcher {
    plugin: String,
    /// What its `timer` event carries.
    token: String,
    delay: Duration,
    /// What it was last told is held (none: nothing).
    told: Modifiers,
}

struct Owner {
    plugin: String,
    /// Unqualified, as the plugin named it.
    panel: String,
    delay: Duration,
}

impl Global for ModifierHint {}

impl ModifierHint {
    /// The panel to draw ("<plugin-id>/<panel>") and its props, if any.
    pub fn shown(&self) -> Option<&(String, String)> {
        self.shown.as_ref()
    }

    /// Whether `panel` is a plugin's hint panel, which isn't offered to panes.
    pub fn is_hint_panel(&self, panel: &str) -> bool {
        self.owner.as_ref().is_some_and(|o| qualified(o) == panel)
    }

    /// Whether anything shows the hold now: the panel, or a watcher told of it.
    fn up(&self) -> bool {
        self.shown.is_some() || self.watchers.iter().any(|w| w.told.modified())
    }
}

/// The longest delay a plugin can ask for.
const MAX_DELAY: Duration = Duration::from_secs(10);

/// Show `panel` of `plugin` while modifiers are held (`None`: stop showing
/// `plugin`'s). The latest plugin to ask wins.
pub fn set(plugin: &str, panel: Option<String>, delay_ms: u32, cx: &mut App) {
    let hint = cx.default_global::<ModifierHint>();
    match panel {
        Some(panel) => {
            let delay = Duration::from_millis(u64::from(delay_ms)).min(MAX_DELAY);
            hint.owner = Some(Owner { plugin: plugin.to_owned(), panel, delay });
            hint.shown = None;
        }
        None => forget(plugin, cx),
    }
}

/// Tell `plugin` about the hold with `token` after `delay_ms` (`None`: stop
/// telling it). Replaces what it asked for before.
pub fn watch(plugin: &str, token: Option<String>, delay_ms: u32, cx: &mut App) {
    let hint = cx.default_global::<ModifierHint>();
    hint.watchers.retain(|w| w.plugin != plugin);
    if let Some(token) = token {
        hint.watchers.push(Watcher {
            plugin: plugin.to_owned(),
            token,
            delay: Duration::from_millis(u64::from(delay_ms)).min(MAX_DELAY),
            told: Modifiers::default(),
        });
    }
}

/// What `plugin` was last told is held (`held-modifiers`).
pub fn held_for(plugin: &str, cx: &App) -> Vec<String> {
    let told = cx
        .try_global::<ModifierHint>()
        .and_then(|h| h.watchers.iter().find(|w| w.plugin == plugin))
        .map_or_else(Modifiers::default, |w| w.told);
    names(told).into_iter().map(str::to_owned).collect()
}

/// Stop showing `plugin`'s hint and telling it about the hold, if it does
/// either (it reloaded, or said so).
pub fn forget(plugin: &str, cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    let owns = hint.owner.as_ref().is_some_and(|o| o.plugin == plugin);
    if owns || hint.watchers.iter().any(|w| w.plugin == plugin) {
        let hint = cx.global_mut::<ModifierHint>();
        if owns {
            hint.owner = None;
            hint.shown = None;
        }
        hint.watchers.retain(|w| w.plugin != plugin);
    }
}

/// The modifiers changed (from the root view's listener).
pub fn modifiers_changed(modifiers: Modifiers, window: &mut Window, cx: &mut App) {
    let hint = cx.default_global::<ModifierHint>();
    if hint.held == modifiers {
        return;
    }
    hint.held = modifiers;
    hint.generation += 1;
    if !modifiers.modified() {
        hint.spent = false;
        hide(cx);
        return;
    }
    if hint.spent {
        return;
    }
    // What's already up shows the new set at once; the rest after their
    // delays, one timer per delay.
    let mut delays: Vec<Duration> = hint
        .owner
        .as_ref()
        .map(|o| if hint.shown.is_some() { Duration::ZERO } else { o.delay })
        .into_iter()
        .chain(hint.watchers.iter().map(
            |w| {
                if w.told.modified() { Duration::ZERO } else { w.delay }
            },
        ))
        .collect();
    delays.sort();
    delays.dedup();
    let generation = hint.generation;
    for delay in delays {
        if delay.is_zero() {
            show(delay, window, cx);
            continue;
        }
        let handle = window.window_handle();
        let provenance = super::provenance::capture();
        cx.spawn(async move |cx| {
            provenance
                .within(async move {
                    cx.background_executor().timer(delay).await;
                    handle
                        .update(cx, |_, window, cx| {
                            if cx
                                .try_global::<ModifierHint>()
                                .is_some_and(|h| h.generation == generation)
                            {
                                show(delay, window, cx);
                            }
                        })
                        .ok();
                })
                .await
        })
        .detach();
    }
}

/// A key was pressed or the mouse was (with `modifiers` held): the hint
/// goes, and stays away until they're all released. What was pressed does
/// what it always does.
pub fn interrupted(modifiers: Modifiers, cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    // A key typed with no modifier held (most typing) changes nothing.
    if !modifiers.modified() && !hint.up() {
        return;
    }
    let hint = cx.global_mut::<ModifierHint>();
    hint.generation += 1;
    hint.spent = modifiers.modified();
    // What the press says is held is the truth, even if no modifier change
    // told us (held through ⌘-Tab into the window, or a synthetic key):
    // otherwise their release would look like no change, `spent` would
    // stay set, and the next hold would show nothing.
    hint.held = modifiers;
    hide(cx);
}

/// The window lost focus: whatever is held is no longer ours to hint at.
pub fn deactivated(cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    if hint.held.modified() || hint.up() {
        let hint = cx.global_mut::<ModifierHint>();
        hint.held = Modifiers::default();
        hint.generation += 1;
        hint.spent = false;
        hide(cx);
    }
}

/// Drop the hint if something now in the way showed up since (a modal
/// opened from a timer, the plugin went away). Called from `Root::render`.
pub fn check(window: &Window, cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    if hint.up() && !free(window, cx) {
        hide(cx);
    } else if hint.shown.is_some() && !hint.owner.as_ref().is_some_and(|o| owner_live(o, cx)) {
        cx.global_mut::<ModifierHint>().shown = None;
    }
}

/// Whether the hint's plugin is loaded and has its panel.
fn owner_live(owner: &Owner, cx: &App) -> bool {
    registry::instance(&owner.plugin, cx).is_some() && registry::has_surface(&qualified(owner), cx)
}

/// The modifiers have been held for `waited`: show the hint and tell the
/// watchers whose delay that covers, or that were told already (they hear
/// of a change at once), if nothing's in the way.
fn show(waited: Duration, window: &Window, cx: &mut App) {
    if !free(window, cx) {
        return hide(cx);
    }
    let hint = cx.global::<ModifierHint>();
    let held = hint.held;
    if let Some(owner) = &hint.owner
        && (hint.shown.is_some() || owner.delay <= waited)
        && owner_live(owner, cx)
    {
        let shown = Some((qualified(owner), props(held)));
        // Only a change notifies the root (taking the global mutably does).
        if hint.shown != shown {
            cx.global_mut::<ModifierHint>().shown = shown;
        }
    }
    let hint = cx.global::<ModifierHint>();
    let due: Vec<usize> = (0..hint.watchers.len())
        .filter(|&i| {
            let w = &hint.watchers[i];
            (w.told.modified() || w.delay <= waited)
                && w.told != held
                && registry::instance(&w.plugin, cx).is_some()
        })
        .collect();
    tell(&due, held, cx);
}

/// Take the hint down, and tell the watchers that were told of the hold
/// that it ended.
fn hide(cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    let told: Vec<usize> =
        (0..hint.watchers.len()).filter(|&i| hint.watchers[i].told.modified()).collect();
    if hint.shown.is_some() {
        cx.global_mut::<ModifierHint>().shown = None;
    }
    tell(&told, Modifiers::default(), cx);
}

/// Tell the watchers at `indices` that `held` is held, with their timer
/// event. Deferred: this runs inside the event that changed it, and the
/// plugin may need the window.
fn tell(indices: &[usize], held: Modifiers, cx: &mut App) {
    if indices.is_empty() {
        return;
    }
    let hint = cx.global_mut::<ModifierHint>();
    let mut events = Vec::with_capacity(indices.len());
    for &i in indices {
        let w = &mut hint.watchers[i];
        w.told = held;
        events.push((w.plugin.clone(), w.token.clone()));
    }
    super::provenance::defer_local(cx, move |cx| {
        for (plugin, token) in events {
            registry::dispatch(&plugin, None, t::UiEvent::Timer(token), cx);
        }
    });
}

/// Whether the hold may show now: the window has focus, and nothing that
/// takes the keys is up (a modal, a shortcut being recorded, a glass with a
/// key legend such as ⌘P's ghost, a question asking the user to allow
/// something).
fn free(window: &Window, cx: &App) -> bool {
    (window.is_window_active() || crate::dev::assume_focused())
        && !super::root::modal_open(cx)
        && cx.try_global::<PendingApprovals>().is_none_or(|p| p.0.is_empty())
        && !super::keys::capturing(cx)
        && !legend_shown()
}

#[cfg(target_os = "macos")]
fn legend_shown() -> bool {
    crate::ui::backdrop::legend_shown()
}

#[cfg(not(target_os = "macos"))]
fn legend_shown() -> bool {
    false
}

fn qualified(owner: &Owner) -> String {
    format!("{}/{}", owner.plugin, owner.panel)
}

/// `{"modifiers": ["ctrl", "alt", "shift", "cmd", "fn"]}`, those held, in
/// that order.
fn props(held: Modifiers) -> String {
    serde_json::json!({ "modifiers": names(held) }).to_string()
}

/// The modifiers in `held`, of "ctrl", "alt", "shift", "cmd" and "fn", in
/// that order.
fn names(held: Modifiers) -> Vec<&'static str> {
    [
        (held.control, "ctrl"),
        (held.alt, "alt"),
        (held.shift, "shift"),
        (held.platform, "cmd"),
        (held.function, "fn"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect()
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;

    use super::props;

    #[test]
    fn props_list_the_held_modifiers_in_order() {
        let held = Modifiers { platform: true, shift: true, control: true, ..Modifiers::default() };
        assert_eq!(props(held), r#"{"modifiers":["ctrl","shift","cmd"]}"#);
        assert_eq!(props(Modifiers::default()), r#"{"modifiers":[]}"#);
    }
}
