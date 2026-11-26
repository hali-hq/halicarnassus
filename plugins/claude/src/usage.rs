//! Claude Code's usage allowance, from `claude -p /usage --output-format json
//! --no-session-persistence`. The CLI runs its local `/usage` command without
//! starting a turn (`num_turns: 0`) and returns the formatted summary in
//! `result`, e.g.:
//!
//! ```text
//! Current session: 0% used · resets Nov 26 at 12:29am (America/Edmonton)
//! Current week (all models): 21% used · resets Dec 2 at 7:59am (America/Edmonton)
//! ```

use hal_sdk::json::Value;

/// One limit window parsed from Claude Code's `/usage` output.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Its label ("Current session", "Current week (all models)", …).
    pub label: String,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// Reset info when present ("Resets Nov 26 at 12:29am (America/Edmonton)").
    pub reset: Option<String>,
}

/// The parsed `/usage` report.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// Introductory note (e.g. subscription notice or API-key message).
    pub note: Option<String>,
    pub buckets: Vec<Bucket>,
    /// Extra usage spend line when present without a percentage.
    pub extra: Option<String>,
    /// `/usage` fell back to `/cost` ("Estimated cost: …"), meaning this config
    /// folder uses an API key or custom endpoint rather than a Claude.ai login.
    pub non_subscription: bool,
}

/// Parse `claude -p /usage --output-format json`'s stdout. Returns `Err` when
/// `claude` returned an error payload; `None` when no JSON result was found.
pub fn parse(output: &str) -> Option<Result<Report, String>> {
    let payload = output
        .lines()
        .filter_map(|l| Value::parse(l.trim()))
        .find(|v| v.get("type").and_then(Value::as_str) == Some("result"))?;
    let text = payload.get("result").and_then(Value::as_str).unwrap_or_default().trim();
    if payload.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = if text.is_empty() {
            "Claude Code couldn't read your usage allowance.".to_owned()
        } else {
            text.to_owned()
        };
        return Some(Err(msg));
    }
    Some(Ok(parse_text(text)))
}

/// Parse the plain-text body of `/usage`.
pub fn parse_text(text: &str) -> Report {
    let mut note = None;
    let mut buckets = Vec::new();
    let mut extra = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Stop before the local-session optimization tips ("What's contributing
        // to your usage?"): Settings shows only the allowance limits.
        if line.starts_with("What's contributing") {
            break;
        }
        if let Some(bucket) = parse_bucket(line) {
            buckets.push(bucket);
            continue;
        }
        if line.starts_with("Extra usage:") {
            extra = Some(line.to_owned());
            continue;
        }
        if note.is_none() && buckets.is_empty() {
            note = Some(line.to_owned());
        }
    }
    let non_subscription =
        buckets.is_empty() && note.as_deref().is_some_and(|n| n.starts_with("Estimated cost:"));
    if non_subscription {
        note = None;
    }
    Report { note, buckets, extra, non_subscription }
}

/// Parse `"<Label>: <N>% used[ · <reset>]"`.
fn parse_bucket(line: &str) -> Option<Bucket> {
    let (label, rest) = line.split_once(':')?;
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let rest = rest.trim();
    let (pct_part, after) = rest.split_once("% used")?;
    let used: f64 = pct_part.trim().parse().ok()?;
    let remaining = ((100. - used) / 100.).clamp(0., 1.);
    let reset = after
        .trim()
        .trim_start_matches(['·', '-', '—', ','])
        .trim()
        .strip_prefix("")
        .filter(|s| !s.is_empty())
        .map(capitalize);
    Some(Bucket { label: label.to_owned(), remaining, reset })
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Why a check gave no JSON result: the last line `claude` printed.
pub fn failure(output: &str, code: Option<i32>) -> String {
    let said = output.lines().map(str::trim).rfind(|l| !l.is_empty());
    match (said, code) {
        (Some(said), _) => format!("Couldn't read the usage allowance: {said}"),
        (None, Some(code)) => {
            format!("Couldn't read the usage allowance (claude exited with {code}).")
        }
        (None, None) => "Couldn't read the usage allowance.".to_owned(),
    }
}

/// What's left, as Settings writes it: "79% left", "<1% left".
pub fn left(remaining: f64) -> String {
    let percent = remaining * 100.;
    if percent > 0. && percent < 1. { "<1% left".to_owned() } else { format!("{percent:.0}% left") }
}

/// The bar's color: calm while plenty is left, then a warning, then danger.
pub fn level_color(remaining: f64) -> &'static str {
    if remaining < 0.1 {
        "danger"
    } else if remaining < 0.25 {
        "warning"
    } else {
        "success"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"is_error":false,"type":"result","subtype":"success","local_command":"usage","result":"You are currently using your subscription to power your Claude Code usage\n\nCurrent session: 0% used · resets Nov 26 at 12:29am (America/Edmonton)\nCurrent week (all models): 21% used · resets Dec 2 at 7:59am (America/Edmonton)\n\nWhat's contributing to your usage?\n  54%  Start fresh when you switch tasks"}"#;

    #[test]
    fn parses_subscription_usage_and_ignores_tips() {
        let report = parse(SAMPLE).unwrap().unwrap();
        assert_eq!(
            report.note.as_deref(),
            Some("You are currently using your subscription to power your Claude Code usage")
        );
        assert_eq!(report.buckets.len(), 2);
        assert_eq!(report.buckets[0].label, "Current session");
        assert_eq!(left(report.buckets[0].remaining), "100% left");
        assert_eq!(
            report.buckets[0].reset.as_deref(),
            Some("Resets Nov 26 at 12:29am (America/Edmonton)")
        );
        assert_eq!(report.buckets[1].label, "Current week (all models)");
        assert_eq!(left(report.buckets[1].remaining), "79% left");
        assert_eq!(
            report.buckets[1].reset.as_deref(),
            Some("Resets Dec 2 at 7:59am (America/Edmonton)")
        );
        assert_eq!(report.extra, None);
    }

    #[test]
    fn parses_extra_usage_and_api_key_note() {
        let with_extra = parse_text(
            "Current session: 85% used · resets 3pm\nCurrent week (Sonnet only): 95% used\nExtra usage: $4.20 / $50.00 spent",
        );
        assert_eq!(with_extra.buckets.len(), 2);
        assert_eq!(level_color(with_extra.buckets[0].remaining), "warning");
        assert_eq!(level_color(with_extra.buckets[1].remaining), "danger");
        assert_eq!(with_extra.buckets[1].reset, None);
        assert_eq!(with_extra.extra.as_deref(), Some("Extra usage: $4.20 / $50.00 spent"));

        let api_key = parse_text("Usage limits are only available for Claude.ai subscribers.");
        assert!(api_key.buckets.is_empty());
        assert!(!api_key.non_subscription);
        assert_eq!(
            api_key.note.as_deref(),
            Some("Usage limits are only available for Claude.ai subscribers.")
        );

        let cost_fallback = parse_text(
            "Estimated cost:        $0.0000\nTotal duration (API):  0s\nUsage:                 0 input",
        );
        assert!(cost_fallback.buckets.is_empty());
        assert!(cost_fallback.non_subscription);
        assert_eq!(cost_fallback.note, None);
    }

    #[test]
    fn reports_error_payload_and_exit_failures() {
        let err = parse(r#"{"type":"result","is_error":true,"result":"Not logged in"}"#)
            .unwrap()
            .unwrap_err();
        assert_eq!(err, "Not logged in");
        assert!(parse("plain text").is_none());
        assert_eq!(
            failure("warning\nclaude: command not found\n", Some(127)),
            "Couldn't read the usage allowance: claude: command not found"
        );
    }
}
