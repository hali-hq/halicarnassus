//! The shortcut helper: hold modifier keys (⌘, ⌘⇧, ⌃⌘…) for a moment and a
//! small card at the bottom of the window lists what you can press with
//! them, from every command's keybindings as the user has them.
//!
//! The host does the watching (`host::set_modifier_hint`): it mounts the
//! `card` panel once the same modifiers have been held for [`DELAY_MS`],
//! with them in its props, and takes it away on release, on any key (which
//! runs as usual) or click, when the window loses focus, or while a modal or
//! ⌘P's ghost is up. This plugin only draws the card, and offers a setting
//! to turn it off (the card then draws nothing).

use hal_sdk::*;

const ID: &str = "hal.key-helper";
const CARD: &str = "card";
/// How long modifiers are held before the card shows: long enough that a
/// quick shortcut never flashes it.
const DELAY_MS: u32 = 500;
/// `host::kv_*`: set while the helper is turned off.
const OFF_KEY: &str = "off";
/// The most shortcuts one card lists.
const MAX_ENTRIES: usize = 48;

#[derive(Default)]
struct KeyHelper {
    on: bool,
}

/// One shortcut on the card.
#[derive(Debug, PartialEq)]
struct Entry {
    /// The key after the modifiers, as macOS shows it ("K", "↩", "[").
    key: String,
    /// More keystrokes follow (a chord such as ⌘K ⌘S).
    chord: bool,
    title: String,
    /// The plugin it's from, or "Halicarnassus".
    owner: String,
}

impl KeyHelper {
    fn set_on(&mut self, on: bool) {
        self.on = on;
        host::kv_set(OFF_KEY, (!on).then_some("1"));
    }

    /// Settings → Shortcut helper.
    fn settings(&self, hl: Option<&str>) -> El {
        let option = |label: &str, on: bool, value: &str| {
            div()
                .flex_1()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(10.)
                .py(8.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(action("enabled", value))
                .child(
                    icon("check")
                        .size(14.)
                        .text_color("accent")
                        .when(!on, |d| d.opacity(0.)),
                )
                .child(text(label.to_owned()).text_sm())
        };
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Shortcuts while holding modifiers", hl == Some("enabled")))
            .child(
                text(
                    "Hold ⌘, ⌥, ⌃ or ⇧ (or a few of them) for half a second and a card at the bottom of \
                     the window lists the shortcuts they start. Press one and it runs as usual; let go \
                     and the card goes away.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(option("Show", self.on, "on"))
                    .child(option("Don't show", !self.on, "off")),
            )
    }

    /// The card for the modifiers in `view`'s props; nothing if no shortcut
    /// starts with exactly those.
    fn card(view: &ViewInfo) -> El {
        let held = held_modifiers(&view.props);
        if held.is_empty() {
            return div();
        }
        let entries = entries(&held, &host::keybindings(), &host::commands());
        if entries.is_empty() {
            return div();
        }
        let columns = match view.width {
            w if w >= 600. => 3.,
            w if w >= 380. => 2.,
            _ => 1.,
        };
        let total = entries.len();
        let cells: Vec<El> = entries
            .into_iter()
            .take(MAX_ENTRIES)
            .map(|e| cell(e, columns))
            .collect();
        // "cmd-shift-" (no key): just the modifiers, "⇧⌘".
        let held_label = util::pretty_keys(&format!("{}-", held.join("-")));
        div()
            .w_full()
            .rounded(14.)
            .bg("surface-raised")
            .border_1()
            .border_color("border-strong")
            .shadow()
            .overflow_hidden()
            .flex_col()
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(14.)
                    .pt(10.)
                    .pb(6.)
                    .child(keycap(held_label, true))
                    .child(
                        text("Shortcuts you can press now")
                            .text_xs()
                            .text_color("text-faint"),
                    )
                    .when(total > MAX_ENTRIES, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .text_right()
                                .text_xs()
                                .text_color("text-faint")
                                .child(format!("{} more in ⌘K", total - MAX_ENTRIES)),
                        )
                    }),
            )
            .child(div().flex_row().flex_wrap().px(8.).pb(8.).children(cells))
    }
}

/// One shortcut: its key in a keycap, then what it does.
fn cell(entry: Entry, columns: f32) -> El {
    let key = if entry.chord {
        format!("{} …", entry.key)
    } else {
        entry.key
    };
    div()
        .w_frac(1. / columns)
        .min_w(0.)
        .flex_row()
        .items_center()
        .gap(8.)
        .px(6.)
        .py(4.)
        .tooltip(&entry.owner)
        .child(
            div()
                .flex_none()
                .w(34.)
                .flex_row()
                .justify_end()
                .child(keycap(key, false)),
        )
        .child(
            div()
                .flex_1()
                .min_w(0.)
                .truncate()
                .text_sm()
                .text_color("text")
                .child(entry.title),
        )
}

fn keycap(label: String, strong: bool) -> El {
    div()
        .flex_none()
        .min_w(22.)
        .text_center()
        .px(6.)
        .py(1.)
        .rounded(4.)
        .bg("surface")
        .border_1()
        .border_color(if strong { "border-strong" } else { "border" })
        .text_xs()
        .text_color(if strong { "text" } else { "text-muted" })
        .child(label)
}

/// The modifiers the host says are held: `{"modifiers": ["cmd", "shift"]}`.
fn held_modifiers(props: &str) -> Vec<String> {
    json::Value::parse(props)
        .and_then(|v| v.get("modifiers")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| m.as_str().map(canonical_modifier))
        .collect()
}

/// A modifier's name as the host writes keystrokes.
fn canonical_modifier(name: &str) -> String {
    match name {
        "control" => "ctrl",
        "option" => "alt",
        "command" | "platform" => "cmd",
        "function" => "fn",
        other => other,
    }
    .to_owned()
}

/// A keystroke ("cmd-shift-k", "cmd--") split into its modifiers (sorted)
/// and its key.
fn split_keystroke(stroke: &str) -> (Vec<String>, &str) {
    let (mods, key) = match stroke.strip_suffix("--") {
        Some(mods) => (mods, "-"),
        None if stroke == "-" => ("", "-"),
        None => stroke.rsplit_once('-').unwrap_or(("", stroke)),
    };
    let mut mods: Vec<String> = mods
        .split('-')
        .filter(|m| !m.is_empty())
        .map(canonical_modifier)
        .collect();
    mods.sort();
    (mods, key)
}

/// The shortcuts whose first keystroke is exactly `held` and a key, from
/// the app's own keys and the commands in scope (a plugin's own keys, like
/// the composer's Enter, only work where it has focus, so they're left
/// out). Sorted the way a keyboard reads: letters, digits, then the rest.
fn entries(held: &[String], bindings: &[Keybinding], commands: &[CommandRef]) -> Vec<Entry> {
    let mut held: Vec<String> = held.iter().map(|m| canonical_modifier(m)).collect();
    held.sort();
    let mut out: Vec<Entry> = Vec::new();
    for binding in bindings {
        let usable = !binding.single
            && (binding.id.starts_with("hal/") || commands.iter().any(|c| c.id == binding.id));
        if !usable {
            continue;
        }
        for keys in &binding.keys {
            let mut strokes = keys.split_whitespace();
            let Some(first) = strokes.next() else {
                continue;
            };
            let (mods, key) = split_keystroke(first);
            if mods != held || key.is_empty() {
                continue;
            }
            let entry = Entry {
                key: util::pretty_keys(key),
                chord: strokes.next().is_some(),
                title: binding.title.clone(),
                owner: binding.owner.clone(),
            };
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out.sort_by(|a, b| {
        key_rank(&a.key)
            .cmp(&key_rank(&b.key))
            .then_with(|| a.title.cmp(&b.title))
    });
    out
}

/// Where a key goes on the card: letters, then digits, then punctuation,
/// then named keys (↩, Esc, arrows…), each in order.
fn key_rank(key: &str) -> (u8, String) {
    let mut chars = key.chars();
    let group = match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => 0,
        (Some(c), None) if c.is_ascii_digit() => 1,
        (Some(c), None) if c.is_ascii_punctuation() => 2,
        _ => 3,
    };
    (group, key.to_owned())
}

impl Plugin for KeyHelper {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Shortcut helper")
            .description("Hold modifier keys to see the shortcuts they start")
            .panel(CARD, "Shortcut helper")
            .settings("settings", "Shortcut helper", "command")
            .setting(
                "enabled",
                "Show shortcuts while holding modifiers",
                "keys keyboard modifiers hint cheat sheet help",
            )
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.on = host::kv_get(OFF_KEY).is_none();
        // Even when it's off: the host keeps a hint panel out of pane
        // pickers and ⌘K, and the card draws nothing then.
        host::set_modifier_hint(Some(CARD), DELAY_MS);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "settings" => self.settings(highlighted_setting(view).as_deref()),
            _ if self.on => Self::card(view),
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Action(a) = event
            && let Some(value) = a.strip_prefix("enabled:")
        {
            self.set_on(value == "on");
        }
    }
}

export_plugin!(KeyHelper);

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(id: &str, title: &str, keys: &[&str], single: bool) -> Keybinding {
        Keybinding {
            id: id.into(),
            title: title.into(),
            owner: "Test".into(),
            single,
            defaults: Vec::new(),
            keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    fn command(id: &str) -> CommandRef {
        CommandRef {
            id: id.into(),
            title: String::new(),
            keys: None,
            plugin_name: String::new(),
            on: None,
        }
    }

    #[test]
    fn splits_keystrokes() {
        assert_eq!(
            split_keystroke("cmd-shift-k"),
            (vec!["cmd".into(), "shift".into()], "k")
        );
        assert_eq!(split_keystroke("cmd--"), (vec!["cmd".into()], "-"));
        assert_eq!(split_keystroke("escape"), (vec![], "escape"));
        assert_eq!(split_keystroke("-"), (vec![], "-"));
    }

    #[test]
    fn reads_the_held_modifiers() {
        assert_eq!(
            held_modifiers(r#"{"modifiers":["ctrl","cmd"]}"#),
            vec!["ctrl", "cmd"]
        );
        assert!(held_modifiers("{}").is_empty());
        assert!(held_modifiers("not json").is_empty());
    }

    #[test]
    fn lists_exactly_the_held_modifiers() {
        let bindings = [
            binding("p/new", "New thread", &["cmd-n"], false),
            binding("p/move", "Pane: Move", &["cmd-shift-p"], false),
            binding("p/split", "Split right", &["cmd-d", "cmd-k cmd-d"], false),
            binding("p/send", "Send", &["cmd-enter"], true),
            binding("p/gone", "Out of scope", &["cmd-g"], false),
            binding("hal/quit", "Quit", &["cmd-q"], false),
            binding("p/digit", "Go to 1", &["cmd-1"], false),
        ];
        let commands = [
            command("p/new"),
            command("p/move"),
            command("p/split"),
            command("p/digit"),
        ];
        let cmd = entries(&["cmd".into()], &bindings, &commands);
        let shown: Vec<(&str, bool, &str)> = cmd
            .iter()
            .map(|e| (e.key.as_str(), e.chord, e.title.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("D", false, "Split right"),
                ("K", true, "Split right"),
                ("N", false, "New thread"),
                ("Q", false, "Quit"),
                ("1", false, "Go to 1")
            ]
        );
        // Order of the held modifiers doesn't matter; extra ones don't match.
        let cmd_shift = entries(&["shift".into(), "cmd".into()], &bindings, &commands);
        assert_eq!(cmd_shift.len(), 1);
        assert_eq!(cmd_shift[0].title, "Pane: Move");
        assert!(entries(&["ctrl".into()], &bindings, &commands).is_empty());
    }
}
