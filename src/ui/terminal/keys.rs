//! GPUI keystrokes to the bytes an xterm-compatible terminal sends. Modeled on
//! Zed's `keys.rs`, in `crates/terminal/src/mappings` (itself read off
//! Alacritty).
//!
//! Only keys that need translating are handled here: special keys, ctrl
//! combinations and option-as-meta. Plain typing returns `None` and arrives
//! as text through the input handler (so IME and dead keys work).

use std::borrow::Cow;

use alacritty_terminal::term::TermMode;
use gpui::{Keystroke, Modifiers};
use hal_remote_proto::term as wire;

/// Modifiers as a paired computer's terminal input carries them.
pub fn to_wire(m: Modifiers) -> wire::Modifiers {
    wire::Modifiers {
        control: m.control,
        alt: m.alt,
        shift: m.shift,
        platform: m.platform,
        function: m.function,
    }
}

/// A paired computer's modifiers as a keystroke's.
pub fn from_wire(m: wire::Modifiers) -> Modifiers {
    Modifiers {
        control: m.control,
        alt: m.alt,
        shift: m.shift,
        platform: m.platform,
        function: m.function,
    }
}

/// A terminal's clipboard keys.
#[derive(Debug, PartialEq, Eq)]
pub enum Clip {
    /// Copy the selection. `always`: even with none, the key is the
    /// terminal's (else it goes on: ⌘C to the app, Ctrl+C as ^C).
    Copy {
        always: bool,
    },
    Paste,
}

/// Whether `keystroke` is a clipboard key in a terminal. On the Mac ⌘C and
/// ⌘V. Elsewhere as in Windows Terminal: Ctrl+C copies a selection (and
/// without one is ^C), Ctrl+V pastes, and so do Ctrl+Shift+C and V.
pub fn clipboard(keystroke: &Keystroke) -> Option<Clip> {
    let m = &keystroke.modifiers;
    let key = keystroke.key.to_ascii_lowercase();
    if m.alt || m.function {
        return None;
    }
    if cfg!(target_os = "macos") {
        if !m.platform || m.control || m.shift {
            return None;
        }
        return match key.as_str() {
            "c" => Some(Clip::Copy { always: false }),
            "v" => Some(Clip::Paste),
            _ => None,
        };
    }
    if !m.control || m.platform {
        return None;
    }
    match key.as_str() {
        "c" => Some(Clip::Copy { always: m.shift }),
        "v" => Some(Clip::Paste),
        _ => None,
    }
}

/// The bytes for `keystroke`, or `None` if it isn't a terminal key (plain
/// text, ⌘ shortcuts, unbound ctrl combinations like the app's ctrl-`).
pub fn to_esc(
    keystroke: &Keystroke,
    mode: TermMode,
    option_as_meta: bool,
) -> Option<Cow<'static, str>> {
    let m = &keystroke.modifiers;
    if m.platform {
        return mac_editing(keystroke).map(Cow::Borrowed);
    }
    let (shift, alt, ctrl) = (m.shift, m.alt, m.control);
    let plain = !shift && !alt && !ctrl;
    // ⌥← and ⌥→ move by word, as Terminal.app and iTerm send them: the
    // readline and zsh bindings for meta-b and meta-f.
    if alt && !shift && !ctrl {
        match keystroke.key.as_str() {
            "left" => return Some(Cow::Borrowed("\x1bb")),
            "right" => return Some(Cow::Borrowed("\x1bf")),
            _ => {}
        }
    }
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let key = keystroke.key.as_str();

    // Keys with fixed sequences.
    let fixed: Option<&'static str> = match (key, shift, alt, ctrl) {
        ("enter", false, false, _) => Some("\r"),
        ("enter", true, false, false) => Some("\n"),
        ("enter", _, true, _) => Some("\x1b\r"),
        ("tab", false, false, false) => Some("\t"),
        ("tab", true, false, false) => Some("\x1b[Z"),
        ("escape", _, false, _) => Some("\x1b"),
        ("escape", _, true, _) => Some("\x1b\x1b"),
        ("backspace", _, false, false) => Some("\x7f"),
        ("backspace", _, false, true) => Some("\x08"),
        ("backspace", _, true, _) => Some("\x1b\x7f"),
        ("space", false, false, true) => Some("\x00"),
        _ => None,
    };
    if let Some(s) = fixed {
        return Some(Cow::Borrowed(s));
    }

    // Cursor and editing keys, plain or with an xterm modifier parameter.
    let csi_letter = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(letter) = csi_letter {
        return Some(Cow::Owned(if plain {
            if app_cursor { format!("\x1bO{letter}") } else { format!("\x1b[{letter}") }
        } else {
            format!("\x1b[1;{}{letter}", modifier_code(keystroke))
        }));
    }
    let ss3 = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(letter) = ss3 {
        return Some(Cow::Owned(if plain {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[1;{}{letter}", modifier_code(keystroke))
        }));
    }
    let tilde = match key {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        "f13" => Some(25),
        "f14" => Some(26),
        "f15" => Some(28),
        "f16" => Some(29),
        "f17" => Some(31),
        "f18" => Some(32),
        "f19" => Some(33),
        "f20" => Some(34),
        _ => None,
    };
    if let Some(n) = tilde {
        return Some(Cow::Owned(if plain {
            format!("\x1b[{n}~")
        } else {
            format!("\x1b[{n};{}~", modifier_code(keystroke))
        }));
    }

    // The rest are single characters.
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if !c.is_ascii() {
        return None;
    }

    if ctrl {
        let code = match c.to_ascii_lowercase() {
            l @ 'a'..='z' => Some(l as u8 - b'a' + 1),
            '@' | '2' => Some(0),
            '[' | '3' => Some(0x1b),
            '\\' | '4' => Some(0x1c),
            ']' | '5' => Some(0x1d),
            '^' | '6' => Some(0x1e),
            '_' | '-' | '7' => Some(0x1f),
            '?' | '8' => Some(0x7f),
            _ => None,
        }?;
        let code = code as char;
        return Some(Cow::Owned(if alt && option_as_meta {
            format!("\x1b{code}")
        } else {
            code.to_string()
        }));
    }

    if alt && option_as_meta {
        let c = if shift { shifted(c) } else { c };
        return Some(Cow::Owned(format!("\x1b{c}")));
    }
    None
}

/// The line-editing ⌘ keys macOS text fields have, as the control keys a
/// shell's line editor knows: ⌘← and ⌘→ to the start and end of the line
/// (ctrl-a, ctrl-e), ⌘⌫ deletes back to its start (ctrl-u). Other ⌘
/// combinations are the app's.
fn mac_editing(keystroke: &Keystroke) -> Option<&'static str> {
    let m = &keystroke.modifiers;
    if m.control || m.alt || m.shift {
        return None;
    }
    match keystroke.key.as_str() {
        "left" => Some("\x01"),
        "right" => Some("\x05"),
        "backspace" => Some("\x15"),
        _ => None,
    }
}

/// The US-layout character a shifted key types (option-as-meta loses the
/// platform's own mapping, so do the common ones).
fn shifted(c: char) -> char {
    match c {
        'a'..='z' => c.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        other => other,
    }
}

/// xterm's modifier parameter: 1 + (shift | alt << 1 | ctrl << 2).
fn modifier_code(keystroke: &Keystroke) -> u32 {
    let m = &keystroke.modifiers;
    1 + (m.shift as u32) + ((m.alt as u32) << 1) + ((m.control as u32) << 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn esc(keys: &str, mode: TermMode) -> Option<String> {
        let ks = Keystroke::parse_with_os(keys, gpui::OperatingSystem::Mac)
            .unwrap_or_else(|_| panic!("bad keystroke {keys}"));
        to_esc(&ks, mode, true).map(|s| s.into_owned())
    }

    fn n(keys: &str) -> Option<String> {
        esc(keys, TermMode::NONE)
    }

    #[test]
    fn clipboard_keys_follow_the_platform() {
        fn clip(keys: &'static str) -> Option<Clip> {
            clipboard(&Keystroke::parse(keys).unwrap())
        }
        let copy = |always| Some(Clip::Copy { always });
        if cfg!(target_os = "macos") {
            assert_eq!(clip("cmd-c"), copy(false));
            assert_eq!(clip("cmd-v"), Some(Clip::Paste));
            assert_eq!(clip("ctrl-c"), None, "^C");
            assert_eq!(clip("cmd-shift-c"), None);
        } else {
            assert_eq!(clip("ctrl-c"), copy(false), "^C without a selection");
            assert_eq!(clip("ctrl-shift-c"), copy(true));
            assert_eq!(clip("ctrl-v"), Some(Clip::Paste));
            assert_eq!(clip("ctrl-shift-v"), Some(Clip::Paste));
            assert_eq!(clip("ctrl-a"), None);
            assert_eq!(clip("ctrl-alt-c"), None);
        }
    }

    #[test]
    fn plain_text_and_shortcuts_pass_through() {
        assert_eq!(n("a"), None);
        assert_eq!(n("shift-a"), None);
        assert_eq!(n("space"), None);
        assert_eq!(n("cmd-k"), None);
        assert_eq!(n("cmd-v"), None);
        assert_eq!(n("cmd-up"), None, "scrolls, in the view");
        // The app binds ctrl-` (toggle terminal) and ctrl-~ (new terminal):
        // leave them to the bindings.
        assert_eq!(n("ctrl-`"), None);
        assert_eq!(n("ctrl-shift-`"), None);
    }

    #[test]
    fn mac_line_editing_keys() {
        assert_eq!(n("cmd-left").as_deref(), Some("\x01"));
        assert_eq!(n("cmd-right").as_deref(), Some("\x05"));
        assert_eq!(n("cmd-backspace").as_deref(), Some("\x15"));
        assert_eq!(n("alt-left").as_deref(), Some("\x1bb"));
        assert_eq!(n("alt-right").as_deref(), Some("\x1bf"));
        // With more modifiers they stay what they were.
        assert_eq!(n("cmd-shift-left"), None);
        assert_eq!(n("alt-shift-left").as_deref(), Some("\x1b[1;4D"));
        assert_eq!(n("ctrl-alt-right").as_deref(), Some("\x1b[1;7C"));
    }

    #[test]
    fn special_keys() {
        assert_eq!(n("enter").as_deref(), Some("\r"));
        assert_eq!(n("shift-enter").as_deref(), Some("\n"));
        assert_eq!(n("alt-enter").as_deref(), Some("\x1b\r"));
        assert_eq!(n("tab").as_deref(), Some("\t"));
        assert_eq!(n("shift-tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(n("escape").as_deref(), Some("\x1b"));
        assert_eq!(n("backspace").as_deref(), Some("\x7f"));
        assert_eq!(n("ctrl-backspace").as_deref(), Some("\x08"));
        assert_eq!(n("alt-backspace").as_deref(), Some("\x1b\x7f"));
        assert_eq!(n("ctrl-space").as_deref(), Some("\x00"));
        assert_eq!(n("delete").as_deref(), Some("\x1b[3~"));
        assert_eq!(n("insert").as_deref(), Some("\x1b[2~"));
        assert_eq!(n("pageup").as_deref(), Some("\x1b[5~"));
        assert_eq!(n("pagedown").as_deref(), Some("\x1b[6~"));
        assert_eq!(n("shift-pageup").as_deref(), Some("\x1b[5;2~"));
    }

    #[test]
    fn cursor_keys_follow_app_cursor_mode() {
        for (key, letter) in
            [("up", 'A'), ("down", 'B'), ("right", 'C'), ("left", 'D'), ("home", 'H'), ("end", 'F')]
        {
            assert_eq!(n(key), Some(format!("\x1b[{letter}")));
            assert_eq!(esc(key, TermMode::APP_CURSOR), Some(format!("\x1bO{letter}")));
            assert_eq!(n(&format!("shift-{key}")), Some(format!("\x1b[1;2{letter}")));
            if !matches!(key, "left" | "right") {
                assert_eq!(n(&format!("alt-{key}")), Some(format!("\x1b[1;3{letter}")));
            }
            assert_eq!(n(&format!("ctrl-{key}")), Some(format!("\x1b[1;5{letter}")));
            // Modified keys ignore app cursor mode.
            assert_eq!(
                esc(&format!("ctrl-shift-{key}"), TermMode::APP_CURSOR),
                Some(format!("\x1b[1;6{letter}"))
            );
        }
    }

    #[test]
    fn function_keys() {
        assert_eq!(n("f1").as_deref(), Some("\x1bOP"));
        assert_eq!(n("f4").as_deref(), Some("\x1bOS"));
        assert_eq!(n("shift-f1").as_deref(), Some("\x1b[1;2P"));
        assert_eq!(n("f5").as_deref(), Some("\x1b[15~"));
        assert_eq!(n("f12").as_deref(), Some("\x1b[24~"));
        assert_eq!(n("ctrl-f12").as_deref(), Some("\x1b[24;5~"));
        assert_eq!(n("f20").as_deref(), Some("\x1b[34~"));
    }

    #[test]
    fn ctrl_codes() {
        for (i, c) in ('a'..='z').enumerate() {
            let code = ((i + 1) as u8 as char).to_string();
            assert_eq!(n(&format!("ctrl-{c}")), Some(code.clone()), "ctrl-{c}");
            assert_eq!(n(&format!("ctrl-shift-{c}")), Some(code.clone()), "ctrl-shift-{c}");
            assert_eq!(n(&format!("ctrl-alt-{c}")), Some(format!("\x1b{code}")), "ctrl-alt-{c}");
        }
        assert_eq!(n("ctrl-[").as_deref(), Some("\x1b"));
        assert_eq!(n("ctrl-\\").as_deref(), Some("\x1c"));
        assert_eq!(n("ctrl-]").as_deref(), Some("\x1d"));
        assert_eq!(n("ctrl-@").as_deref(), Some("\x00"));
        assert_eq!(n("ctrl-_").as_deref(), Some("\x1f"));
        assert_eq!(n("ctrl-?").as_deref(), Some("\x7f"));
    }

    #[test]
    fn option_is_meta() {
        for c in ('!'..='~').filter(|c| !c.is_ascii_uppercase()) {
            assert_eq!(n(&format!("alt-{c}")), Some(format!("\x1b{c}")), "alt-{c}");
        }
        assert_eq!(n("alt-shift-b").as_deref(), Some("\x1bB"));
        assert_eq!(n("alt-shift-1").as_deref(), Some("\x1b!"));
        // Without option-as-meta, option types the platform's character.
        let ks = Keystroke::parse_with_os("alt-b", gpui::OperatingSystem::Mac).unwrap();
        assert_eq!(to_esc(&ks, TermMode::NONE, false), None);
    }
}
