//! Quitting takes the quit key twice in quick succession, so a stray ⌘Q
//! doesn't close every conversation and terminal. The first press arms it and
//! `Root` shows a notice saying to press it again; a second press while armed
//! quits. The menu's Quit quits at once (`QuitNow`).

use std::time::{Duration, Instant};

use gpui::{App, Global};

use super::{config::UiConfig, keys};

/// How long after the first press a second one quits.
const WINDOW: Duration = Duration::from_millis(1500);

/// The pending first press, if any.
#[derive(Default)]
pub struct QuitPrompt {
    /// Armed until then.
    until: Option<Instant>,
    /// Bumped on each arming, so an earlier timer doesn't disarm a later one.
    generation: u64,
}

impl Global for QuitPrompt {}

/// The quit key was pressed: quit if it was pressed just before, else arm.
pub fn pressed(cx: &mut App) {
    let now = Instant::now();
    let prompt = cx.default_global::<QuitPrompt>();
    if prompt.until.is_some_and(|until| now < until) {
        prompt.until = None;
        cx.quit();
        return;
    }
    prompt.until = Some(now + WINDOW);
    prompt.generation += 1;
    let generation = prompt.generation;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(WINDOW).await;
        cx.update(|cx| {
            let prompt = cx.default_global::<QuitPrompt>();
            if prompt.generation == generation {
                prompt.until = None;
            }
        });
    })
    .detach();
}

/// The notice to show while armed: "Press ⌘Q again to quit".
pub fn notice(cx: &App) -> Option<String> {
    cx.try_global::<QuitPrompt>()?.until?;
    let config = cx.try_global::<UiConfig>().cloned().unwrap_or_default();
    let default = keys::HOST_KEYS
        .iter()
        .find(|(id, ..)| *id == "hal/quit")
        .map(|(_, _, k)| (*k).to_owned());
    let key = keys::effective("hal/quit", default.as_slice(), &config)
        .first()
        .map_or_else(|| "the quit key".to_owned(), |k| symbols(k));
    Some(format!("Press {key} again to quit"))
}

/// "cmd-shift-q" → "⇧⌘Q", the way macOS menus write shortcuts. Chords keep
/// their spaces.
fn symbols(keys: &str) -> String {
    let stroke = |s: &str| {
        let mut parts: Vec<&str> = s.split('-').collect();
        // "cmd--" is cmd and the minus key.
        let key = if s.ends_with("--") {
            parts.truncate(parts.len().saturating_sub(2));
            "-".to_owned()
        } else {
            parts.pop().unwrap_or_default().to_uppercase()
        };
        let mut out = String::new();
        for (name, symbol) in [
            ("ctrl", "⌃"),
            ("alt", "⌥"),
            ("shift", "⇧"),
            ("cmd", "⌘"),
            ("fn", "fn "),
        ] {
            if parts.contains(&name) {
                out.push_str(symbol);
            }
        }
        out + &key
    };
    keys.split_whitespace()
        .map(stroke)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::symbols;

    #[test]
    fn writes_shortcuts_as_symbols() {
        assert_eq!(symbols("cmd-q"), "⌘Q");
        assert_eq!(symbols("cmd-shift-q"), "⇧⌘Q");
        assert_eq!(symbols("ctrl-alt-cmd-q"), "⌃⌥⌘Q");
        assert_eq!(symbols("cmd--"), "⌘-");
        assert_eq!(symbols("cmd-k q"), "⌘K Q");
    }
}
