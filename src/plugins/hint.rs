//! The modifier hint (`set-modifier-hint`): a plugin's panel shown at the
//! bottom of the window while the user holds modifier keys and nothing else,
//! e.g. to list the shortcuts they start.
//!
//! The host only watches: it never takes a keystroke or a click. Modifier
//! changes come from the root view (`Root`), keystrokes from the app's
//! keystroke interceptor (they go on to do what they always do), and the
//! panel is drawn by `Root` while [`ModifierHint::shown`] says so.

use std::time::Duration;

use gpui::{App, Global, Modifiers, Window};

use super::registry;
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
            hint.owner = Some(Owner {
                plugin: plugin.to_owned(),
                panel,
                delay,
            });
            hint.shown = None;
        }
        None => forget(plugin, cx),
    }
}

/// Stop showing `plugin`'s hint, if it has one (it reloaded, or said so).
pub fn forget(plugin: &str, cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    if hint.owner.as_ref().is_some_and(|o| o.plugin == plugin) {
        let hint = cx.global_mut::<ModifierHint>();
        hint.owner = None;
        hint.shown = None;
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
    let Some(delay) = hint.owner.as_ref().map(|o| o.delay) else {
        return;
    };
    if hint.shown.is_some() {
        // Already up: show the new set at once.
        show(window, cx);
        return;
    }
    let generation = hint.generation;
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        handle
            .update(cx, |_, window, cx| {
                if cx
                    .try_global::<ModifierHint>()
                    .is_some_and(|h| h.generation == generation)
                {
                    show(window, cx);
                }
            })
            .ok();
    })
    .detach();
}

/// A key was pressed or the mouse was (with `modifiers` held): the hint
/// goes, and stays away until they're all released. What was pressed does
/// what it always does.
pub fn interrupted(modifiers: Modifiers, cx: &mut App) {
    let Some(hint) = cx.try_global::<ModifierHint>() else {
        return;
    };
    // A key typed with no modifier held (most typing) changes nothing.
    if !modifiers.modified() && hint.shown.is_none() {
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
    if hint.held.modified() || hint.shown.is_some() {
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
    if cx
        .try_global::<ModifierHint>()
        .is_some_and(|h| h.shown.is_some())
        && !allowed(window, cx)
    {
        hide(cx);
    }
}

/// Show the hint for what's held now, if nothing's in the way.
fn show(window: &Window, cx: &mut App) {
    if !allowed(window, cx) {
        return hide(cx);
    }
    let hint = cx.global::<ModifierHint>();
    let Some(owner) = &hint.owner else { return };
    let shown = Some((qualified(owner), props(hint.held)));
    // Only a change notifies the root (taking the global mutably does).
    if hint.shown != shown {
        cx.global_mut::<ModifierHint>().shown = shown;
    }
}

fn hide(cx: &mut App) {
    if cx
        .try_global::<ModifierHint>()
        .is_some_and(|h| h.shown.is_some())
    {
        cx.global_mut::<ModifierHint>().shown = None;
    }
}

/// Whether a hint may show now: its plugin is loaded and has the panel,
/// the window has focus, and nothing that takes the keys is up (a modal, a
/// shortcut being recorded, a glass with a key legend such as ⌘P's ghost,
/// a question asking the user to allow something).
fn allowed(window: &Window, cx: &App) -> bool {
    let Some(owner) = cx
        .try_global::<ModifierHint>()
        .and_then(|h| h.owner.as_ref())
    else {
        return false;
    };
    registry::instance(&owner.plugin, cx).is_some()
        && registry::has_surface(&qualified(owner), cx)
        && (window.is_window_active() || crate::dev::assume_focused())
        && !super::root::modal_open(cx)
        && cx
            .try_global::<PendingApprovals>()
            .is_none_or(|p| p.0.is_empty())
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
    let names: Vec<&str> = [
        (held.control, "ctrl"),
        (held.alt, "alt"),
        (held.shift, "shift"),
        (held.platform, "cmd"),
        (held.function, "fn"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    serde_json::json!({ "modifiers": names }).to_string()
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;

    use super::props;

    #[test]
    fn props_list_the_held_modifiers_in_order() {
        let held = Modifiers {
            platform: true,
            shift: true,
            control: true,
            ..Modifiers::default()
        };
        assert_eq!(props(held), r#"{"modifiers":["ctrl","shift","cmd"]}"#);
        assert_eq!(props(Modifiers::default()), r#"{"modifiers":[]}"#);
    }
}
