//! Keybindings: the defaults (plugin manifests' commands and keys, and the
//! app's own) with the user's choices from `ui.json` on top, and capturing
//! keystrokes for Settings to record a shortcut.
//!
//! Ids are "<plugin-id>/<name>" for a command or a key a plugin declared,
//! and "hal/<name>" for the app's own. Keys are written the way GPUI writes
//! them (`Keystroke::unparse`), so what's recorded, saved, bound and compared
//! all match; a chord is keystrokes separated by spaces.

use std::time::{Duration, Instant};

use gpui::{App, Global, Keystroke};

use super::{config::UiConfig, registry::PluginRegistry, runtime::t};

/// The app's own keys: (id, title, default).
pub const HOST_KEYS: [(&str, &str, &str); 7] = [
    ("hal/quit", "Quit", "cmd-q"),
    ("hal/reload-plugins", "Reload all plugins", "cmd-alt-r"),
    ("hal/restart", "Restart in place", "cmd-alt-shift-r"),
    ("hal/hide", concat!("Hide ", env!("HAL_APP_NAME")), "cmd-h"),
    ("hal/hide-others", "Hide other apps", "cmd-alt-h"),
    ("hal/minimize", "Minimize the window", "cmd-m"),
    ("hal/fullscreen", "Enter or leave full screen", "ctrl-cmd-f"),
];

/// A capture with no keystroke for this long has been forgotten (say its
/// plugin crashed): it ends rather than leave the app without a keyboard.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest shortcut text, and the most keystrokes in a chord, accepted.
const MAX_KEYS_LEN: usize = 80;
const MAX_STROKES: usize = 4;

/// The key context of the window's root element. Global plugin commands are
/// bound in it rather than in no context, which GPUI ranks as deep as the
/// focused element: so a command a plugin scoped to its views (bound in its
/// views' context, deeper than the root) wins over a global one with the
/// same keys while one of those views has the keyboard.
pub const ROOT_CONTEXT: &str = "Halicarnassus";

/// The key context entry naming a plugin's views: `plugin == <this>`. GPUI
/// context names allow only letters, digits, `_` and `-`, so the id's other
/// characters (its dots) become `_`.
pub fn plugin_context(plugin: &str) -> String {
    plugin.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// Write keys the host's way ("shift-cmd-K" → "cmd-shift-k"); `None` if any
/// keystroke doesn't parse. Chords keep their spaces.
pub fn normalize(keys: &str) -> Option<String> {
    // GPUI parses only `&'static str`, so each new string is interned for
    // good: refuse anything that can't be a shortcut before that.
    if keys.len() > MAX_KEYS_LEN || keys.split_whitespace().count() > MAX_STROKES {
        return None;
    }
    let strokes: Option<Vec<String>> = keys
        .split_whitespace()
        .map(|k| {
            Keystroke::parse(super::registry::intern(k))
                .ok()
                .map(|k| k.unparse(gpui::OperatingSystem::Mac))
        })
        .collect();
    strokes.filter(|s| !s.is_empty()).map(|s| s.join(" "))
}

/// The shifted form GPUI emits when Shift is held with a non-letter key
/// ("cmd-shift-1" → "cmd-!", "cmd-shift-[" → "cmd-{").
///
/// GPUI's macOS event handler keeps `shift: true` only for ASCII letters and
/// folds Shift into the shifted character for digits and punctuation, so a
/// `KeyBinding` written as "cmd-shift-1" never matches a physical ⇧⌘1 keypress
/// without a companion binding for "cmd-!". Returns `None` when no stroke in
/// the chord translates.
pub fn shifted_chord(keys: &str) -> Option<String> {
    let mut changed = false;
    let mut out = Vec::new();
    for stroke in keys.split_whitespace() {
        let mut ks = Keystroke::parse_with_os(stroke, gpui::OperatingSystem::Mac).ok()?;
        if ks.modifiers.shift
            && let Some(shifted) = shifted_non_letter(&ks.key)
        {
            ks.modifiers.shift = false;
            ks.key = shifted.to_owned();
            changed = true;
        }
        out.push(ks.unparse(gpui::OperatingSystem::Mac));
    }
    changed.then(|| out.join(" "))
}

/// The US-layout shifted character for a non-letter key.
fn shifted_non_letter(key: &str) -> Option<&'static str> {
    Some(match key {
        "1" => "!",
        "2" => "@",
        "3" => "#",
        "4" => "$",
        "5" => "%",
        "6" => "^",
        "7" => "&",
        "8" => "*",
        "9" => "(",
        "0" => ")",
        "-" => "_",
        "=" => "+",
        "[" => "{",
        "]" => "}",
        "\\" => "|",
        ";" => ":",
        "'" => "\"",
        "," => "<",
        "." => ">",
        "/" => "?",
        "`" => "~",
        _ => return None,
    })
}

/// What `id` is bound to: the user's choice, else `defaults`.
pub fn effective(id: &str, defaults: &[String], config: &UiConfig) -> Vec<String> {
    match config.keybindings.get(id) {
        Some(keys) => keys.clone(),
        None => defaults.iter().filter_map(|k| normalize(k)).collect(),
    }
}

/// Everything bindable: the app's own keys, then each plugin's commands and
/// declared keys, in load order.
pub fn all(cx: &App) -> Vec<t::Keybinding> {
    let config = cx.global::<UiConfig>();
    let mut out: Vec<t::Keybinding> = HOST_KEYS
        .iter()
        .map(|(id, title, default)| {
            let defaults = vec![normalize(default).unwrap_or_else(|| (*default).to_owned())];
            t::Keybinding {
                id: (*id).to_owned(),
                title: (*title).to_owned(),
                owner: "Halicarnassus".into(),
                single: false,
                keys: effective(id, &defaults, config),
                defaults,
            }
        })
        .collect();
    let registry = cx.global::<PluginRegistry>();
    for manifest in registry.manifests(config) {
        for c in &manifest.commands {
            let id = format!("{}/{}", manifest.id, c.name);
            let defaults: Vec<String> = c.keys.iter().filter_map(|k| normalize(k)).collect();
            out.push(t::Keybinding {
                keys: effective(&id, &defaults, config),
                id,
                title: c.title.clone(),
                owner: manifest.name.clone(),
                single: false,
                defaults,
            });
        }
        for k in &manifest.keys {
            let id = format!("{}/{}", manifest.id, k.name);
            let defaults: Vec<String> = k.defaults.iter().filter_map(|k| normalize(k)).collect();
            out.push(t::Keybinding {
                keys: effective(&id, &defaults, config),
                id,
                title: k.title.clone(),
                owner: manifest.name.clone(),
                single: true,
                defaults,
            });
        }
    }
    out
}

/// Bind `id` to `keys` (`None`: back to its defaults), save, and apply.
pub fn set(id: &str, keys: Option<Vec<String>>, cx: &mut App) -> Result<(), String> {
    let binding = all(cx)
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| format!("Nothing is called “{id}”."))?;
    let keys = match keys {
        None => None,
        Some(keys) => {
            let mut out = Vec::new();
            for k in &keys {
                let k =
                    normalize(k).ok_or_else(|| format!("“{k}” isn't a key the app can read."))?;
                if binding.single && k.contains(' ') {
                    return Err(format!("{} takes single keystrokes, not chords.", binding.title));
                }
                if !out.contains(&k) {
                    out.push(k);
                }
            }
            // The defaults again: store nothing, so later default changes apply.
            (out != binding.defaults).then_some(out)
        }
    };
    super::config::update(cx, |c| match keys {
        Some(keys) => {
            c.keybindings.insert(id.to_owned(), keys);
        }
        None => {
            c.keybindings.remove(id);
        }
    });
    super::registry::rebind_keys(cx);
    super::registry::broadcast(t::HostEvent::KeybindingsChanged, cx);
    crate::computers::panels::keybindings_changed(cx);
    cx.refresh_windows();
    Ok(())
}

/// What a plugin's declared key or command `name` is bound to now.
pub fn keys_for(plugin: &str, name: &str, cx: &App) -> Vec<String> {
    let config = cx.global::<UiConfig>();
    let Some(defaults) = declared_defaults(plugin, name, config, cx) else {
        return Vec::new();
    };
    effective(&format!("{plugin}/{name}"), &defaults, config)
}

/// What a plugin's declared key or command `name` defaults to (normalized),
/// ignoring this Mac's `ui.json` rebindings. Used for a paired computer's
/// remote view when that computer hasn't overridden the key.
pub fn defaults_for(plugin: &str, name: &str, cx: &App) -> Vec<String> {
    let config = cx.global::<UiConfig>();
    let Some(defaults) = declared_defaults(plugin, name, config, cx) else {
        return Vec::new();
    };
    defaults.iter().filter_map(|k| normalize(k)).collect()
}

fn declared_defaults(plugin: &str, name: &str, config: &UiConfig, cx: &App) -> Option<Vec<String>> {
    let registry = cx.global::<PluginRegistry>();
    let manifest = registry.manifests(config).into_iter().find(|m| m.id == plugin)?;
    manifest.keys.iter().find(|k| k.name == name).map(|k| k.defaults.clone()).or_else(|| {
        manifest.commands.iter().find(|c| c.name == name).map(|c| c.keys.as_slice().to_vec())
    })
}

// ---- Capturing --------------------------------------------------------------------

/// The plugin capturing keystrokes, and when it last got one.
#[derive(Default)]
struct Capture(Option<(String, Instant)>);

impl Global for Capture {}

pub fn capture(plugin: &str, on: bool, cx: &mut App) {
    let current = cx.default_global::<Capture>();
    if on {
        current.0 = Some((plugin.to_owned(), Instant::now()));
    } else if current.0.as_ref().is_some_and(|(p, _)| p == plugin) {
        current.0 = None;
    }
}

/// Whether a plugin is recording a shortcut (every keystroke goes to it).
pub fn capturing(cx: &App) -> bool {
    cx.try_global::<Capture>().is_some_and(|c| c.0.is_some())
}

/// End any capture (the window it was for closed).
pub fn end_capture(cx: &mut App) {
    if let Some(capture) = cx.try_global::<Capture>()
        && capture.0.is_some()
    {
        cx.set_global(Capture(None));
    }
}

/// Hand a keystroke to the capturing plugin, if one is. Returns whether it
/// took it (the keystroke then does nothing else).
pub fn captured(keys: &str, cx: &mut App) -> bool {
    // This computer's own input, unless a queue set where it came from (`provenance`).
    let _provenance = super::provenance::enter_local_unless_set();
    let Some((plugin, since)) = cx.try_global::<Capture>().and_then(|c| c.0.clone()) else {
        return false;
    };
    let loaded = super::registry::instance(&plugin, cx).is_some();
    // `hal` can't record shortcuts: Settings saves one from a timer, later,
    // outside the input's marked update (see `drive`), with a built-in's
    // rights. A key bound that way would run whatever it's bound to as if
    // the user pressed it.
    if !loaded || since.elapsed() > CAPTURE_TIMEOUT || crate::processes::grants::builtins_withheld()
    {
        end_capture(cx);
        return false;
    }
    cx.set_global(Capture(Some((plugin.clone(), Instant::now()))));
    super::registry::dispatch(&plugin, None, t::UiEvent::KeyCaptured(keys.to_owned()), cx);
    true
}

#[cfg(test)]
mod tests {
    use super::{normalize, shifted_chord};

    #[test]
    fn normalizes_keys_and_chords() {
        assert_eq!(normalize("cmd-k").as_deref(), Some("cmd-k"));
        assert_eq!(normalize("shift-cmd-p"), normalize("cmd-shift-p"));
        assert_eq!(normalize("cmd-k  cmd-s").as_deref(), Some("cmd-k cmd-s"));
        assert_eq!(normalize(""), None);
        assert_eq!(normalize(&"a ".repeat(10)), None);
    }

    #[test]
    fn shifted_chord_translates_shifted_digits_and_punctuation() {
        assert_eq!(shifted_chord("cmd-shift-1").as_deref(), Some("cmd-!"));
        assert_eq!(shifted_chord("cmd-shift-0").as_deref(), Some("cmd-)"));
        assert_eq!(shifted_chord("cmd-shift-[").as_deref(), Some("cmd-{"));
        assert_eq!(shifted_chord("cmd-shift-]").as_deref(), Some("cmd-}"));
        assert_eq!(shifted_chord("cmd-k cmd-shift-2").as_deref(), Some("cmd-k cmd-@"));
        // Letters and unshifted digits stay as-is.
        assert_eq!(shifted_chord("cmd-shift-t"), None);
        assert_eq!(shifted_chord("cmd-1"), None);
        assert_eq!(shifted_chord("ctrl-shift-tab"), None);
    }
}
