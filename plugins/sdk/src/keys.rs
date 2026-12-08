//! View keys: declaring, claiming, matching and hinting keys a panel takes
//! while it has the keyboard (`host::set_view_keys`).
//!
//! Handles both local views and views mounted on a paired computer:
//! - [`declare`] registers the keys on a [`ManifestBuilder`].
//! - [`ViewKeys::sync`] claims this host's local keystrokes via
//!   `host::set_view_keys` once (and again after [`ViewKeys::invalidate`] on
//!   `HostEvent::KeybindingsChanged`).
//! - [`ViewKeys::resolve`] matches by the declared key name when a paired
//!   computer sent it (`input.text`), else by this host's local keystroke.
//! - [`first`], [`label`] and [`pretty`] read the viewer's chords from
//!   `host::hint_keys_for`, so key hints show the paired computer's own
//!   bindings (or defaults) while rendering a remote view, and this host's
//!   bindings locally.
//! - [`hint_bar`] and [`hint_text`] draw a bottom key-hint bar that shows text
//!   only while focused and keeps the exact same height while unfocused so
//!   content never jumps when focus moves.

use crate::{El, InputState, ManifestBuilder, Styled, div, host, util};

/// One declared view key: `(name, title, defaults)`.
pub type KeyDef = (&'static str, &'static str, &'static [&'static str]);

/// Declare every key in `defs` on `builder`.
pub fn declare(defs: &[KeyDef], mut builder: ManifestBuilder) -> ManifestBuilder {
    for (name, title, defaults) in defs {
        builder = builder.key(name, title, defaults);
    }
    builder
}

/// The first bound chord for `name` on the viewing computer
/// (`host::hint_keys_for`), if any.
pub fn first(name: &str) -> Option<String> {
    host::hint_keys_for(name).into_iter().next()
}

/// The first bound chord for `name` in macOS ⌘-style (`"m"` → `"M"`,
/// `"cmd-shift-f"` → `"⌘⇧F"`, `"up"` → `"↑"`, `"enter"` → `"↩"`).
/// Use [`label`] for compact inline hints that keep plain lowercase letters
/// (`"m"`, `"/"`) as written.
pub fn pretty(name: &str) -> String {
    first(name).map(|k| util::pretty_keys(&k)).unwrap_or_default()
}

/// The first bound chord for `name` formatted compactly for inline hint bars:
/// arrows/symbols (`↑`, `↓`, `←`, `→`, `↩`, `⇞`, `⇟`), single lowercase
/// letters as written (`"m"`, `"/"`), and modifier chords via
/// [`util::pretty_keys`] (`"shift-s"` → `"⇧S"`, `"alt-enter"` → `"⌥↩"`).
/// Use [`pretty`] for uppercase macOS ⌘-style formatting (`"M"`).
pub fn label(name: &str) -> String {
    first(name).as_deref().map(format_hint_key).unwrap_or_default()
}

/// Format one keystroke compactly for an inline hint bar: symbols for
/// navigation keys, single plain characters as written (`"m"`, `"/"`), and
/// [`util::pretty_keys`] for chords with modifiers or named keys.
pub fn format_hint_key(key: &str) -> String {
    match key {
        "up" => "↑".into(),
        "down" => "↓".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "enter" if util::mac_keys() => "↩".into(),
        "pageup" if util::mac_keys() => "⇞".into(),
        "pagedown" if util::mac_keys() => "⇟".into(),
        other if other.chars().count() == 1 => other.to_owned(),
        other => util::pretty_keys(other),
    }
}

/// Format `sep`-separated `(key, label)` hint items while `focused`, omitting
/// any item whose `key` is empty (unbound). Returns `"\u{00a0}"` while
/// unfocused (or when every key is unbound) so the line keeps its exact height
/// and content never shifts when focus moves.
pub fn hint_text<I, K, L>(focused: bool, sep: &str, items: impl FnOnce() -> I) -> String
where
    I: IntoIterator<Item = (K, L)>,
    K: AsRef<str>,
    L: AsRef<str>,
{
    if !focused {
        return "\u{00a0}".to_owned();
    }
    let mut out = String::new();
    for (key, label) in items() {
        let key = key.as_ref();
        if key.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(sep);
        }
        out.push_str(key);
        let label = label.as_ref();
        if !label.is_empty() {
            out.push(' ');
            out.push_str(label);
        }
    }
    if out.is_empty() { "\u{00a0}".to_owned() } else { out }
}

/// A bottom key-hint bar that shows `items()` (joined by `"  ·  "`, omitting
/// any item whose key is empty) only while `focused` is true and keeps the
/// exact same height while unfocused so content above it never jumps when
/// focus moves.
pub fn hint_bar<I, K, L>(focused: bool, items: impl FnOnce() -> I) -> El
where
    I: IntoIterator<Item = (K, L)>,
    K: AsRef<str>,
    L: AsRef<str>,
{
    div()
        .flex_none()
        .px(12.)
        .py(4.)
        .border_t(1.)
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .truncate()
        .child(hint_text(focused, "  ·  ", items))
}

/// Manages a panel's declared view keys (`host::set_view_keys`) across local
/// views and views mounted on a paired computer.
#[derive(Default)]
pub struct ViewKeys {
    /// Whether `host::set_view_keys` has been called since startup or the
    /// last [`Self::invalidate`].
    synced: bool,
    /// Local bindings cached on local key presses (`input.text.is_empty()`),
    /// cleared on [`Self::invalidate`].
    local: Option<Vec<(&'static str, Vec<String>)>>,
}

impl ViewKeys {
    /// Clear cached local bindings and re-claim on the next [`Self::sync`].
    /// Call on `HostEvent::KeybindingsChanged`.
    pub fn invalidate(&mut self) {
        self.synced = false;
        self.local = None;
    }

    /// Claim this host's local view keys with `host::set_view_keys` once (and
    /// again after [`Self::invalidate`]). Safe to call at the start of
    /// `render`: does nothing once synced.
    pub fn sync(&mut self, defs: &[KeyDef]) {
        if self.synced {
            return;
        }
        let claimed: Vec<String> =
            defs.iter().flat_map(|(name, ..)| host::keys_for(name)).collect();
        host::set_view_keys(&claimed);
        self.synced = true;
    }

    /// Claim only the subset of `defs` where `keep(name)` is true, re-claiming
    /// unconditionally (for panels whose active keys depend on view state, e.g.
    /// an open menu or tab).
    pub fn sync_filtered(&mut self, defs: &[KeyDef], mut keep: impl FnMut(&str) -> bool) {
        let claimed: Vec<String> = defs
            .iter()
            .filter(|(name, ..)| keep(name))
            .flat_map(|(name, ..)| host::keys_for(name))
            .collect();
        host::set_view_keys(&claimed);
        self.synced = true;
    }

    /// Match a view-level `UiEvent::InputKey((input, key))` (where
    /// `input.id.is_empty()`) to the declared key name.
    ///
    /// When a paired computer pressed the key, `input.text` carries the
    /// declared key name picked by that computer's keymap, so it matches by
    /// name regardless of this host's bindings. Locally, `input.text` is
    /// empty and `key` is matched against this host's current bindings.
    pub fn resolve(
        &mut self,
        defs: &[KeyDef],
        input: &InputState,
        key: &str,
    ) -> Option<&'static str> {
        if !input.text.is_empty() {
            return defs.iter().map(|(n, ..)| *n).find(|n| *n == input.text);
        }
        let local = self.local.get_or_insert_with(|| {
            defs.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect()
        });
        local.iter().find(|(_, ks)| ks.iter().any(|k| k == key)).map(|(name, _)| *name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEYS: &[KeyDef] = &[
        ("prev", "Previous", &["up", "k"]),
        ("next", "Next", &["down", "j"]),
        ("mention", "Mention", &["m"]),
    ];

    #[test]
    fn resolves_remote_key_by_name_without_host_bindings() {
        let mut keys = ViewKeys::default();
        let remote = |name: &str| InputState { id: String::new(), text: name.into(), cursor: 0 };
        assert_eq!(keys.resolve(TEST_KEYS, &remote("mention"), ""), Some("mention"));
        assert_eq!(keys.resolve(TEST_KEYS, &remote("prev"), "x"), Some("prev"));
        assert_eq!(keys.resolve(TEST_KEYS, &remote("unknown"), "m"), None);
    }

    #[test]
    fn resolves_local_key_from_cached_bindings() {
        let mut keys = ViewKeys {
            synced: false,
            local: Some(vec![
                ("prev", vec!["up".into(), "k".into()]),
                ("next", vec!["down".into(), "j".into()]),
                ("mention", vec!["g".into()]),
            ]),
        };
        let local = InputState { id: String::new(), text: String::new(), cursor: 0 };
        assert_eq!(keys.resolve(TEST_KEYS, &local, "g"), Some("mention"));
        assert_eq!(keys.resolve(TEST_KEYS, &local, "m"), None);
        assert_eq!(keys.resolve(TEST_KEYS, &local, "k"), Some("prev"));
    }

    #[test]
    fn format_hint_key_keeps_plain_chars_and_prettifies_chords() {
        assert_eq!(format_hint_key("up"), "↑");
        assert_eq!(format_hint_key("down"), "↓");
        assert_eq!(format_hint_key("enter"), "↩");
        assert_eq!(format_hint_key("m"), "m");
        assert_eq!(format_hint_key("/"), "/");
        assert_eq!(format_hint_key("alt-enter"), "⌥↩");
        assert_eq!(format_hint_key("shift-s"), "⇧S");
    }

    #[test]
    fn hint_text_hides_unfocused_and_omits_unbound_keys() {
        assert_eq!(hint_text(true, "  ·  ", || [("m", "mention")]), "m mention");
        assert_eq!(hint_text(true, "  ·  ", Vec::<(&str, &str)>::new), "\u{00a0}");
        assert_eq!(
            hint_text(true, " · ", || [
                ("↑↓", "move"),
                ("↩", "open"),
                ("←→", "fold"),
                ("", "diff"),
                ("", "filter"),
            ]),
            "↑↓ move · ↩ open · ←→ fold"
        );
        assert_eq!(
            hint_text(true, " · ", || [("↑↓", "move"), ("/", "filter"), ("", "diff")]),
            "↑↓ move · / filter"
        );
        assert_eq!(hint_text(true, "  ·  ", || [("", "diff"), ("", "filter")]), "\u{00a0}");
        let mut called = false;
        assert_eq!(
            hint_text(false, "  ·  ", || {
                called = true;
                [("m", "mention")]
            }),
            "\u{00a0}"
        );
        assert!(!called, "unfocused hint closure is not evaluated");
    }
}
