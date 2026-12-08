//! Formatting and state helpers shared by plugins.

use std::fmt::Write as _;

use crate::json::{Persist, Value};

/// Serialize state for [`crate::Plugin::save_state`] (see [`crate::persist!`]).
pub fn save<T: Persist>(state: &T) -> Option<String> {
    Some(state.to_json().to_string())
}

/// Restore state saved with [`save`] (in [`crate::Plugin::init`]).
pub fn restore<T: Persist>(previous: Option<String>) -> Option<T> {
    T::from_json(&Value::parse(&previous?)?)
}

/// The OS the app runs on (`host::host_os`): "macos", "windows", "linux"….
/// Natively (plugins' unit tests) there's no host: the Mac.
pub fn host_os() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        static OS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        OS.get_or_init(crate::host::host_os).as_str()
    }
    #[cfg(not(target_arch = "wasm32"))]
    "macos"
}

/// Whether the app runs on macOS: the traffic lights at the window's top
/// left, Finder and the Dock.
pub fn on_mac() -> bool {
    host_os() == "macos"
}

/// Whether keys are shown the Mac's way ("⌘⇧F") rather than the PC's
/// ("Ctrl+Shift+F"): whether the app runs on macOS.
pub fn mac_keys() -> bool {
    on_mac()
}

/// The system's file manager, for "Show in …": Finder, Explorer, else
/// "the file manager".
pub fn file_manager() -> &'static str {
    file_manager_on(host_os())
}

fn file_manager_on(os: &str) -> &'static str {
    match os {
        "macos" => "Finder",
        "windows" => "Explorer",
        _ => "the file manager",
    }
}

/// Whether the window is in full screen (`host::window_fullscreen`), where
/// it has no controls to leave room for. Natively (plugins' unit tests) it
/// isn't. Views that read it should take an interest in `Topic::Views`: the
/// host sends `HostEvent::ViewsChanged` when it changes.
pub fn fullscreen() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        crate::host::window_fullscreen()
    }
    #[cfg(not(target_arch = "wasm32"))]
    false
}

/// Room for the window's own controls in a row along its top, (left,
/// right) px: the traffic lights' on the Mac; elsewhere the app's three
/// 46 px buttons at the right, and a strip beside them to drag the window by.
/// None in full screen.
pub fn window_controls_room() -> (f32, f32) {
    window_controls_room_on(on_mac(), fullscreen())
}

fn window_controls_room_on(mac: bool, fullscreen: bool) -> (f32, f32) {
    match (fullscreen, mac) {
        (true, _) => (0., 0.),
        (false, true) => (88., 0.),
        (false, false) => (0., 3. * 46. + 48.),
    }
}

/// Keys as this computer shows them: "cmd-shift-f" → "⌘⇧F" on the Mac and
/// "Ctrl+Shift+F" elsewhere, a chord "cmd-k cmd-s" → "⌘K ⌘S".
pub fn pretty_keys(keys: &str) -> String {
    pretty_keys_for(keys, mac_keys())
}

/// [`pretty_keys`], the Mac's way (`mac`) or the PC's.
fn pretty_keys_for(keys: &str, mac: bool) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            // "cmd--" is cmd and the minus key.
            let (mods, key) = match stroke.strip_suffix("--") {
                Some(mods) => (mods, "-"),
                // The minus key alone.
                None if stroke == "-" => ("", "-"),
                None => stroke.rsplit_once('-').unwrap_or(("", stroke)),
            };
            let mods: Vec<&str> = mods.split('-').filter(|m| !m.is_empty()).collect();
            let key = match key {
                "escape" => "Esc".to_owned(),
                "enter" if mac => "↩".to_owned(),
                "backspace" if mac => "⌫".to_owned(),
                "delete" if mac => "⌦".to_owned(),
                "tab" if mac => "⇥".to_owned(),
                "delete" => "Del".to_owned(),
                "pageup" if !mac => "PgUp".to_owned(),
                "pagedown" if !mac => "PgDn".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                other if other.chars().count() == 1 => other.to_uppercase(),
                other => {
                    let mut c = other.chars();
                    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
                }
            };
            if mac {
                // In the order macOS shows them: ⌃⌥⇧⌘.
                [("fn", "fn "), ("ctrl", "⌃"), ("alt", "⌥"), ("shift", "⇧"), ("cmd", "⌘")]
                    .iter()
                    .filter(|(name, _)| mods.contains(name))
                    .map(|(_, symbol)| *symbol)
                    .collect::<String>()
                    + &key
            } else {
                // Off the Mac, `cmd` is Ctrl.
                let ctrl = mods.contains(&"ctrl") || mods.contains(&"cmd");
                [(ctrl, "Ctrl"), (mods.contains(&"alt"), "Alt"), (mods.contains(&"shift"), "Shift")]
                    .iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, word)| *word)
                    // A modifier-only stroke ("cmd-") is just its modifiers.
                    .chain(Some(key.as_str()).filter(|k| !k.is_empty()))
                    .collect::<Vec<_>>()
                    .join("+")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The icon for commands and shortcuts: `command` (⌘) on the Mac, where
/// it's the key; a neutral `slash` elsewhere.
pub fn command_icon() -> &'static str {
    if mac_keys() { "command" } else { "slash" }
}

/// A modifier as this computer shows it alone: "⌘" or "Ctrl" for "cmd",
/// "⌥" or "Alt", "⇧" or "Shift", "⌃" or "Ctrl".
pub fn pretty_modifier(name: &str) -> &'static str {
    let mac = mac_keys();
    match name {
        "cmd" | "ctrl" if !mac => "Ctrl",
        "cmd" => "⌘",
        "ctrl" => "⌃",
        "alt" if mac => "⌥",
        "alt" => "Alt",
        "shift" if mac => "⇧",
        "shift" => "Shift",
        _ => "",
    }
}

/// A modified click or scroll as this computer shows it: ("cmd-shift",
/// "click") → "⌘⇧-click" on the Mac (in the order given), "Ctrl+Shift+click"
/// elsewhere.
pub fn with_modifiers(mods: &str, what: &str) -> String {
    let names = mods.split('-').map(pretty_modifier);
    if mac_keys() {
        names.collect::<String>() + "-" + what
    } else {
        let mut out: String = names.flat_map(|m| [m, "+"]).collect();
        out.push_str(what);
        out
    }
}

/// `mac` on the Mac, else `keys` as [`pretty_keys`] writes them: for hints
/// the Mac writes its own way ("⌘⏎" where `pretty_keys` writes "⌘↩").
pub fn mac_or(mac: &str, keys: &str) -> String {
    if mac_keys() { mac.to_owned() } else { pretty_keys(keys) }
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
    write!(out, "\n… {} more lines", total - max).ok();
    out
}

/// How far back [`recency`] looks in the host's recent list.
pub const RECENT_DEPTH: usize = 30;

/// Recent entries a list shows first with nothing typed, as ⌘K and the tiling
/// layout's pane picker do (where you are comes on top of these).
pub const SHOWN_RECENT: usize = 8;

/// How recently the user was at `key`, for ordering lists the way ⌘K does:
/// 0 when it's `current` (where they are now), else 1 + its place in
/// `recent` (from `host::recent`, most recent first), looking only at the
/// first [`RECENT_DEPTH`] keys. `None` if they haven't been there lately.
pub fn recency(key: &str, current: Option<&str>, recent: &[String]) -> Option<usize> {
    recency_by(current == Some(key), recent, |k| k == key)
}

/// [`recency`] for an entry that recognizes its key itself (`is`), so a
/// list needn't build a key string per entry. `is_current`: it's where the
/// user is now.
pub fn recency_by(is_current: bool, recent: &[String], is: impl Fn(&str) -> bool) -> Option<usize> {
    if is_current {
        return Some(0);
    }
    recent.iter().take(RECENT_DEPTH).position(|k| is(k)).map(|ix| ix + 1)
}

/// How long an idle thread counts as live (see [`live_threads`]) after it was
/// started or last updated: long enough to come back to a worker's result.
pub const LIVE_FOR_SECS: u64 = 30 * 60;

/// Live threads a list shows first with nothing typed (see [`live_threads`]).
pub const SHOWN_LIVE: usize = 6;

/// Threads being worked on, as `thread:<id>` references, most recently
/// updated first: working now, waiting for the user, or started or updated
/// in the last [`LIVE_FOR_SECS`] (`now` in Unix seconds, `host::now`). Lists
/// put them first, so a thread just started (a worker, a subthread) shows
/// before the user has been to it.
pub fn live_threads(threads: &[crate::ThreadSummary], now: u64) -> Vec<String> {
    live_threads_in(threads, now)
}

/// [`live_threads`] among `threads` from anywhere (this device's and a
/// paired computer's, say), without copying them into one list.
pub fn live_threads_in<'a>(
    threads: impl IntoIterator<Item = &'a crate::ThreadSummary>,
    now: u64,
) -> Vec<String> {
    let mut live: Vec<&crate::ThreadSummary> = threads
        .into_iter()
        .filter(|t| {
            t.status == crate::ThreadStatus::Running
                || t.needs_input
                || now.saturating_sub(t.updated_at) < LIVE_FOR_SECS
        })
        .collect();
    live.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    live.into_iter().map(|t| crate::Ref::thread(t.id.as_str()).as_string()).collect()
}

/// How long ago `then` was at `now` (both Unix seconds, `host::now`):
/// "just now", "40 s ago", "3 min ago", "2 h ago", "1 day ago", "5 days ago".
pub fn ago(then: u64, now: u64) -> String {
    match now.saturating_sub(then) {
        0..5 => "just now".into(),
        s @ 5..60 => format!("{s} s ago"),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86400 => "1 day ago".into(),
        s => format!("{} days ago", s / 86400),
    }
}

/// What to add to a [`fuzzy_score`] for an entry of this [`recency`], so
/// recently used entries win close matches: about one well-placed character
/// for the latest, fading to nothing at [`RECENT_DEPTH`].
pub fn recency_bonus(rank: Option<usize>) -> i32 {
    rank.map_or(0, |r| i32::try_from(RECENT_DEPTH.saturating_sub(r) * 20).unwrap_or(0))
}

/// Fuzzy match score (higher is better), `None` if `query` doesn't match.
///
/// A query matches when its letters appear in order (a subsequence), with
/// more for letters next to each other and at the starts of words. It also
/// matches, and ranks above, as the first letters of words in a row ("pr"
/// for "Pull request", "gh" for "Git history"), and above that again as a
/// whole word of the candidate ("pr" in "… github pr", a keyword). A query of 4 letters or more
/// that matches none of these ways can still match with one letter left out
/// or two neighbours swapped (a typo: "pulk" for "Pull", "hsitory"), if the
/// rest lands on words (at their starts, or letter after letter, never
/// picked from the middle of one). Those rank below every clean match.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = candidate.to_lowercase().chars().collect();
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let len = i32::try_from(cand.len()).unwrap_or(i32::MAX);
    let word = word_score(&query, &cand);
    let initials = initials_score(&query, &cand);
    let subsequence = subsequence_score(query.iter().copied(), &cand, false);
    if let Some(best) = word.max(initials).max(subsequence) {
        return Some(best * 100 - len);
    }
    if query.iter().filter(|c| !c.is_whitespace()).count() < TYPO_MIN {
        return None;
    }
    let n = query.len();
    let query = &query;
    let left_out = (0..n).filter_map(|skip| {
        let rest = query.iter().enumerate().filter(move |(i, _)| *i != skip).map(|(_, c)| *c);
        subsequence_score(rest, &cand, true)
    });
    let swapped = (0..n.saturating_sub(1)).filter_map(|j| {
        let order = (0..n).map(move |k| match k {
            _ if k == j => query[j + 1],
            _ if k == j + 1 => query[j],
            _ => query[k],
        });
        subsequence_score(order, &cand, true)
    });
    let typo = left_out.chain(swapped).max()?;
    Some(typo * 100 - len - TYPO_TIER)
}

/// Queries this long or longer (not counting spaces) forgive one letter.
const TYPO_MIN: usize = 4;
/// Puts a forgiven typo below every clean match.
const TYPO_TIER: i32 = 1_000_000;

/// Whether a character ends a word, for matching at word starts.
fn is_break(c: char) -> bool {
    !c.is_alphanumeric()
}

/// `query`'s letters in order in `cand`, scored: 1 a letter, 5 more next to
/// the last, 4 more at a word's start. `strict`: each letter only next to
/// the last or at a word's start (no letters from the middle of a word).
fn subsequence_score(
    query: impl Iterator<Item = char>,
    cand: &[char],
    strict: bool,
) -> Option<i32> {
    let mut score = 0;
    let mut ci = 0;
    let mut prev: Option<usize> = None;
    for qc in query {
        let found = (ci..cand.len()).find(|&i| {
            cand[i] == qc
                && (!strict || prev.is_some_and(|p| p + 1 == i) || i == 0 || is_break(cand[i - 1]))
        })?;
        score += 1;
        if prev.is_some_and(|p| p + 1 == found) {
            score += 5;
        }
        if found == 0 || is_break(cand[found - 1]) {
            score += 4;
        }
        prev = Some(found);
        ci = found + 1;
    }
    Some(score)
}

/// `query` as a whole word (or words) of `cand`, scored above its initials.
fn word_score(query: &[char], cand: &[char]) -> Option<i32> {
    let query: Vec<char> = query.iter().copied().skip_while(|c| c.is_whitespace()).collect();
    let end = query.iter().rposition(|c| !c.is_whitespace())? + 1;
    let query = &query[..end];
    let found = (0..cand.len()).any(|i| {
        cand[i..].starts_with(query)
            && (i == 0 || is_break(cand[i - 1]))
            && cand.get(i + query.len()).is_none_or(|c| is_break(*c))
    });
    let n = i32::try_from(query.len()).unwrap_or(i32::MAX);
    found.then_some(n * 10 + 40)
}

/// `query` (2 letters or more, spaces ignored) as the first letters of words
/// in a row in `cand`, scored above any subsequence of the same length.
fn initials_score(query: &[char], cand: &[char]) -> Option<i32> {
    let query: Vec<char> = query.iter().copied().filter(|c| !c.is_whitespace()).collect();
    if query.len() < 2 {
        return None;
    }
    let starts: Vec<char> = cand
        .iter()
        .enumerate()
        .filter(|&(i, c)| !is_break(*c) && (i == 0 || is_break(cand[i - 1])))
        .map(|(_, c)| *c)
        .collect();
    let n = i32::try_from(query.len()).unwrap_or(i32::MAX);
    starts.windows(query.len()).any(|w| w == query.as_slice()).then_some(n * 10 + 10)
}

/// Unix seconds from an RFC 3339 timestamp (`2026-11-27T15:00:37Z`,
/// `2026-11-27T15:00:37.123Z`, or `2026-11-27T09:00:37-06:00`).
pub fn parse_iso_secs(text: &str) -> Option<u64> {
    let text = text.trim();
    let b = text.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let slice = text.get(from..to)?;
        if !slice.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        slice.parse::<i64>().ok()
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = text.get(19..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if frac_len == 0 {
            return None;
        }
        rest = after_dot.get(frac_len..)?;
    }
    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else {
        let (sign, tz) = if let Some(tz) = rest.strip_prefix('+') {
            (1, tz)
        } else {
            (-1, rest.strip_prefix('-')?)
        };
        let (tz_h, tz_m) = match tz.as_bytes() {
            [_, _, b':', _, _] if tz.len() == 5 => (tz.get(0..2)?, tz.get(3..5)?),
            [_, _, _, _] if tz.len() == 4 => (tz.get(0..2)?, tz.get(2..4)?),
            _ => return None,
        };
        if !tz_h.bytes().all(|c| c.is_ascii_digit()) || !tz_m.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let oh: i64 = tz_h.parse().ok()?;
        let om: i64 = tz_m.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    };
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let local_secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    u64::try_from(local_secs - offset_secs).ok()
}

/// A `file://` URL for absolute `path`, for `open_url` (a folder opens in
/// Finder): every byte but unreserved characters and `/` percent-encoded.
/// A Windows path is `file:///C:/…`, with forward slashes.
pub fn file_url(path: &str) -> String {
    use std::fmt::Write;
    let share = path.starts_with(r"\\") || path.starts_with("//");
    let path = crate::path::normalize(path);
    let mut url = String::from("file:");
    let mut rest = path.as_ref();
    if share {
        // `\\nas\share\x`: the server is the URL's host (`file://nas/share/x`).
    } else if let Some((drive, after)) =
        path.split_at_checked(2).filter(|_| crate::path::is_windows(&path))
    {
        // The drive (`C:`) as it is: encoded, its colon would read as a port.
        url.push_str("///");
        url.push_str(drive);
        rest = after;
    } else {
        url.push_str("//");
    }
    for byte in rest.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_manager_and_title_row_room_follow_the_os() {
        assert_eq!(file_manager_on("macos"), "Finder");
        assert_eq!(file_manager_on("windows"), "Explorer");
        assert_eq!(file_manager_on("linux"), "the file manager");
        // Traffic lights at the left on the Mac; buttons and a drag strip at the right elsewhere.
        assert_eq!(window_controls_room_on(true, false), (88., 0.));
        assert_eq!(window_controls_room_on(false, false), (0., 186.));
        // In full screen the system hides them, and the app its own.
        assert_eq!(window_controls_room_on(true, true), (0., 0.));
        assert_eq!(window_controls_room_on(false, true), (0., 0.));
    }

    #[test]
    fn pretty_keys_for_the_mac_and_the_pc() {
        assert_eq!(pretty_keys_for("cmd-shift-p", true), "⇧⌘P");
        assert_eq!(pretty_keys_for("cmd-shift-p", false), "Ctrl+Shift+P");
        assert_eq!(pretty_keys_for("ctrl-alt-up", true), "⌃⌥↑");
        assert_eq!(pretty_keys_for("ctrl-alt-up", false), "Ctrl+Alt+↑");
        assert_eq!(pretty_keys_for("ctrl-cmd-f", false), "Ctrl+F");
        assert_eq!(pretty_keys_for("cmd-enter", true), "⌘↩");
        assert_eq!(pretty_keys_for("cmd-enter", false), "Ctrl+Enter");
        assert_eq!(pretty_keys_for("cmd--", false), "Ctrl+-");
        assert_eq!(pretty_keys_for("cmd-k cmd-s", true), "⌘K ⌘S");
        assert_eq!(pretty_keys_for("cmd-k cmd-s", false), "Ctrl+K Ctrl+S");
        assert_eq!(pretty_keys_for("escape", false), "Esc");
        assert_eq!(pretty_keys_for("tab", false), "Tab");
        assert_eq!(pretty_keys_for("cmd-", false), "Ctrl");
        assert_eq!(pretty_keys_for("cmd-shift-", false), "Ctrl+Shift");
        assert_eq!(pretty_keys_for("cmd-", true), "⌘");
        assert_eq!(pretty_keys_for("pageup", false), "PgUp");
        assert_eq!(pretty_keys_for("-", true), "-");
        assert_eq!(pretty_keys_for("-", false), "-");
    }

    #[test]
    fn file_urls_escape_what_a_path_can_hold() {
        assert_eq!(file_url("/Users/me/a b/%x"), "file:///Users/me/a%20b/%25x");
        assert_eq!(file_url("/tmp/a b/ü#1.mp4"), "file:///tmp/a%20b/%C3%BC%231.mp4");
        assert_eq!(file_url(r"C:\Users\me\a b.txt"), "file:///C:/Users/me/a%20b.txt");
        assert_eq!(file_url(r"\\nas\share\x"), "file://nas/share/x");
        assert_eq!(file_url("//nas/share/x"), "file://nas/share/x");
    }

    #[test]
    fn fuzzy_matches_letters_initials_and_one_typo() {
        let score = |q: &str, c: &str| fuzzy_score(q, c);
        // Letters in order.
        assert!(score("hist", "Git history").is_some());
        assert!(score("xyz", "Git history").is_none());
        // Initials beat a plain subsequence of the same letters.
        let pr = score("pr", "Pull request").unwrap();
        assert!(pr > score("pr", "Pane: Previous tab").unwrap());
        assert!(score("gh", "Git history").unwrap() > score("gh", "Toggle highlights").unwrap());
        assert!(score("p r", "Pull request").unwrap() >= pr);
        // A whole word (a keyword, say) beats initials elsewhere.
        assert!(
            score("pr", "GitHub pull request github pr").unwrap()
                > score("pr", "Pane: Rename tab").unwrap()
        );
        assert!(score("prr", "x pr").is_none());
        // One letter forgiven in longer queries, or two swapped, ranked
        // below every clean match, however scattered.
        let typo = score("pulk", "Pull request").unwrap();
        assert!(typo < score("pull", "Pull request").unwrap());
        assert!(typo < score("plrq", "Pull request").unwrap());
        assert!(score("hsitory", "Git history").is_some());
        assert!(score("pulkx", "Pull request").is_none());
        assert!(score("abz", "abc").is_none());
        // Not from letters scattered through the middles of words.
        assert!(score("abcz", "xaxbxcx").is_none());
    }

    #[test]
    fn ago_reads_like_speech() {
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(200, 100), "just now");
        assert_eq!(ago(100, 140), "40 s ago");
        assert_eq!(ago(0, 180), "3 min ago");
        assert_eq!(ago(0, 7200), "2 h ago");
        assert_eq!(ago(0, 90_000), "1 day ago");
        assert_eq!(ago(0, 5 * 86400), "5 days ago");
    }

    #[test]
    fn recency_puts_where_you_are_first_then_the_recent_list() {
        let recent: Vec<String> = ["b", "c"].map(String::from).into();
        assert_eq!(recency("a", Some("a"), &recent), Some(0));
        assert_eq!(recency("b", Some("a"), &recent), Some(1));
        assert_eq!(recency("c", None, &recent), Some(2));
        assert_eq!(recency("d", None, &recent), None);
        // Only the first RECENT_DEPTH keys count.
        let long: Vec<String> = (0..RECENT_DEPTH + 1).map(|n| n.to_string()).collect();
        assert_eq!(recency(&RECENT_DEPTH.to_string(), None, &long), None);
        assert!(recency_bonus(Some(0)) > recency_bonus(Some(1)));
        assert_eq!(recency_bonus(Some(RECENT_DEPTH)), 0);
        assert_eq!(recency_bonus(None), 0);
    }

    #[test]
    fn live_threads_are_busy_waiting_or_fresh_newest_first() {
        let now = 100_000;
        let thread = |id: &str, status, needs_input, age: u64| crate::ThreadSummary {
            id: id.into(),
            title: None,
            cwd: "/p".into(),
            status,
            updated_at: now - age,
            needs_input,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        };
        use crate::ThreadStatus::{Idle, Running};
        let threads = [
            thread("old", Idle, false, LIVE_FOR_SECS),
            thread("working", Running, false, 2 * LIVE_FOR_SECS),
            thread("new", Idle, false, 5),
            thread("asking", Idle, true, 3 * LIVE_FOR_SECS),
            thread("fresh", Idle, false, LIVE_FOR_SECS - 1),
        ];
        assert_eq!(
            live_threads(&threads, now),
            ["thread:new", "thread:fresh", "thread:working", "thread:asking"]
        );
    }
}
