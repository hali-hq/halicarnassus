//! Formatting and state helpers shared by plugins.

use crate::json::{Persist, Value};

/// Serialize state for [`crate::Plugin::save_state`] (see [`crate::persist!`]).
pub fn save<T: Persist>(state: &T) -> Option<String> {
    Some(state.to_json().to_string())
}

/// Restore state saved with [`save`] (in [`crate::Plugin::init`]).
pub fn restore<T: Persist>(previous: Option<String>) -> Option<T> {
    T::from_json(&Value::parse(&previous?)?)
}

/// Keys as macOS shows them: "cmd-shift-f" → "⌘⇧F", a chord "cmd-k cmd-s"
/// → "⌘K ⌘S".
pub fn pretty_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            // "cmd--" is cmd and the minus key.
            let (mods, key) = match stroke.strip_suffix("--") {
                Some(mods) => (mods, "-"),
                None => stroke.rsplit_once('-').unwrap_or(("", stroke)),
            };
            // In the order macOS shows them: ⌃⌥⇧⌘.
            let mods: Vec<&str> = mods.split('-').filter(|m| !m.is_empty()).collect();
            let mut out: String = [("fn", "fn "), ("ctrl", "⌃"), ("alt", "⌥"), ("shift", "⇧"), ("cmd", "⌘")]
                .iter()
                .filter(|(name, _)| mods.contains(name))
                .map(|(_, symbol)| *symbol)
                .collect();
            out.push_str(&match key {
                "escape" => "Esc".to_owned(),
                "enter" => "↩".to_owned(),
                "backspace" => "⌫".to_owned(),
                "delete" => "⌦".to_owned(),
                "tab" => "⇥".to_owned(),
                "space" => "Space".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                other if other.chars().count() == 1 => other.to_uppercase(),
                other => {
                    let mut c = other.chars();
                    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
                }
            });
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// "3s", "4m", "2h", "5d" — for sidebars.
pub fn short_age(secs: u64) -> String {
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// "4.2s" or "3m 07s".
pub fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{:.1}s", ms as f64 / 1000.)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// "980", "21.1k", "1.5M".
pub fn format_tokens(n: u64) -> String {
    fn trim(value: f64, suffix: &str) -> String {
        let s = format!("{value:.1}");
        let s = s.strip_suffix(".0").unwrap_or(&s);
        format!("{s}{suffix}")
    }
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => trim(n as f64 / 1000., "k"),
        _ => trim(n as f64 / 1_000_000., "M"),
    }
}

/// "$0.0123" below a dollar, "$1.23" above.
pub fn format_cost(usd: f64) -> String {
    if usd < 1. { format!("${usd:.4}") } else { format!("${usd:.2}") }
}

/// Keep the first `max` lines, noting how many were cut.
pub fn truncate_lines(text: &str, max: usize) -> String {
    let total = text.lines().count();
    if total <= max {
        return text.to_owned();
    }
    let mut out = text.lines().take(max).collect::<Vec<_>>().join("\n");
    out.push_str(&format!("\n… {} more lines", total - max));
    out
}

/// Fuzzy match score (higher is better), `None` if `query` isn't a subsequence.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = candidate.to_lowercase().chars().collect();
    let mut score = 0;
    let mut ci = 0;
    let mut prev: Option<usize> = None;
    for qc in query.to_lowercase().chars() {
        let found = (ci..cand.len()).find(|&i| cand[i] == qc)?;
        score += 1;
        if prev.is_some_and(|p| p + 1 == found) {
            score += 5;
        }
        if found == 0 || matches!(cand[found - 1], ' ' | '/' | '-' | '_' | '.') {
            score += 4;
        }
        prev = Some(found);
        ci = found + 1;
    }
    Some(score * 100 - cand.len() as i32)
}
