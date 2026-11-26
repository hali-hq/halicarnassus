//! Codex's usage allowance, from `codex app-server`'s `account/rateLimits/read`:
//! one or more limit buckets (usually `"codex"`), each with a primary (5-hour)
//! and secondary (weekly) window, percent used and reset time (Unix seconds).

use hal_sdk::json::Value;

use crate::rpc::str_field;

/// One rate-limit window: what's left of it and when it refills.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Its label in Settings ("5-hour", "Weekly", …).
    pub label: String,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// When it refills (Unix seconds), when the window is in use.
    pub reset: Option<u64>,
}

/// One limit bucket (e.g. "Codex", or a model-specific bucket).
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub buckets: Vec<Bucket>,
    /// Extra credit note when relevant ("Unlimited credits", "Credits: $…").
    pub credits: Option<String>,
}

/// The whole rate-limits report.
#[derive(Clone, Debug, PartialEq)]
pub struct Quota {
    /// Subscription plan ("Plus", "Pro", …), when reported.
    pub plan: Option<String>,
    pub groups: Vec<Group>,
    /// Free rate-limit reset credits available, if any.
    pub reset_credits: u64,
}

/// Parse `account/rateLimits/read`'s `result`.
pub fn parse(result: &Value) -> Option<Quota> {
    let mut entries: Vec<(&str, &Value)> = Vec::new();
    if let Some(map) = result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        // Put the default "codex" bucket first, then any extra buckets in order.
        if let Some(main) = map.get("codex") {
            entries.push(("codex", main));
        }
        for (id, value) in map {
            if id != "codex" {
                entries.push((id.as_str(), value));
            }
        }
    }
    if entries.is_empty()
        && let Some(single) = result.get("rateLimits")
    {
        entries.push(("codex", single));
    }
    if entries.is_empty() {
        return None;
    }
    let mut plan = None;
    let mut groups = Vec::new();
    for (key, value) in entries {
        if plan.is_none() {
            plan = str_field(value, "planType").and_then(|p| format_plan(&p));
        }
        let Some(group) = parse_group(key, value) else {
            continue;
        };
        groups.push(group);
    }
    if groups.is_empty() {
        return None;
    }
    let reset_credits = result
        .get("rateLimitResetCredits")
        .and_then(|c| u64_field(c, "availableCount"))
        .unwrap_or(0);
    Some(Quota { plan, groups, reset_credits })
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "guarded by finite non-negative check on JSON numbers"
)]
fn u64_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.).map(|n| n as u64)
}

fn parse_group(key: &str, value: &Value) -> Option<Group> {
    let mut buckets = Vec::new();
    if let Some(primary) = value.get("primary").and_then(|w| parse_window(w, "Primary")) {
        buckets.push(primary);
    }
    if let Some(secondary) = value.get("secondary").and_then(|w| parse_window(w, "Secondary")) {
        buckets.push(secondary);
    }
    if buckets.is_empty() {
        return None;
    }
    let name = str_field(value, "limitName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format_limit_id(str_field(value, "limitId").as_deref().unwrap_or(key)));
    let credits = value.get("credits").and_then(parse_credits);
    Some(Group { name, buckets, credits })
}

fn parse_window(window: &Value, fallback: &str) -> Option<Bucket> {
    let used = window.get("usedPercent")?.as_f64()?;
    let remaining = ((100. - used) / 100.).clamp(0., 1.);
    let label = u64_field(window, "windowDurationMins")
        .filter(|m| *m > 0)
        .map_or_else(|| fallback.to_owned(), window_label);
    let reset =
        (remaining < 1.).then(|| u64_field(window, "resetsAt").filter(|t| *t > 0)).flatten();
    Some(Bucket { label, remaining, reset })
}

fn parse_credits(credits: &Value) -> Option<String> {
    if credits.get("unlimited").and_then(Value::as_bool) == Some(true) {
        return Some("Unlimited credits".to_owned());
    }
    if credits.get("hasCredits").and_then(Value::as_bool) == Some(true)
        && let Some(balance) = str_field(credits, "balance").filter(|b| !b.is_empty() && b != "0")
    {
        return Some(format!("Credits balance: {balance}"));
    }
    None
}

fn window_label(mins: u64) -> String {
    match mins {
        300 => "5-hour".to_owned(),
        1440 => "Daily".to_owned(),
        10_080 => "Weekly".to_owned(),
        m if m.is_multiple_of(1440) => format!("{}-day", m / 1440),
        m if m.is_multiple_of(60) => format!("{}-hour", m / 60),
        m => format!("{m}-minute"),
    }
}

fn format_plan(plan: &str) -> Option<String> {
    let trimmed = plan.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let first = chars.next()?.to_uppercase().to_string();
    Some(format!("{first}{}", chars.as_str()))
}

fn format_limit_id(id: &str) -> String {
    if id.eq_ignore_ascii_case("codex") {
        return "Codex".to_owned();
    }
    id.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// When a bucket refills, from `now`: "Refills in 6 d 20 h", "Refills in 2 h",
/// "Refills in 1 h 58 min".
pub fn refills(reset: u64, now: u64) -> String {
    match reset.saturating_sub(now) {
        0 => "Refilled".to_owned(),
        s @ 1..60 => format!("Refills in {s} s"),
        s @ 60..3600 => format!("Refills in {} min", s / 60),
        s @ 3600..86_400 => match (s / 3600, s % 3600 / 60) {
            (h, 0) => format!("Refills in {h} h"),
            (h, m) => format!("Refills in {h} h {m} min"),
        },
        s => match (s / 86_400, s % 86_400 / 3600) {
            (d, 0) => format!("Refills in {d} d"),
            (d, h) => format!("Refills in {d} d {h} h"),
        },
    }
}

/// What's left, as Settings writes it: "98% left", "<1% left".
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

    fn parse_json(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn parses_codex_rate_limits() {
        let result = parse_json(
            r#"{
                "rateLimits": {
                    "limitId": "codex",
                    "limitName": null,
                    "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1795666355},
                    "secondary": {"usedPercent": 2, "windowDurationMins": 10080, "resetsAt": 1796157442},
                    "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
                    "planType": "plus"
                },
                "rateLimitsByLimitId": {
                    "codex_spark": {
                        "limitId": "codex_spark",
                        "limitName": "GPT-5.3-Codex-Spark",
                        "primary": {"usedPercent": 80, "windowDurationMins": 300, "resetsAt": 1795666355},
                        "secondary": null,
                        "planType": "plus"
                    },
                    "codex": {
                        "limitId": "codex",
                        "limitName": null,
                        "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1795666355},
                        "secondary": {"usedPercent": 2, "windowDurationMins": 10080, "resetsAt": 1796157442},
                        "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
                        "planType": "plus"
                    }
                },
                "rateLimitResetCredits": {"availableCount": 3}
            }"#,
        );
        let q = parse(&result).unwrap();
        assert_eq!(q.plan.as_deref(), Some("Plus"));
        assert_eq!(q.reset_credits, 3);
        assert_eq!(q.groups.len(), 2);
        // Default "codex" comes first.
        assert_eq!(q.groups[0].name, "Codex");
        assert_eq!(q.groups[0].buckets.len(), 2);
        assert_eq!(q.groups[0].buckets[0].label, "5-hour");
        assert_eq!(left(q.groups[0].buckets[0].remaining), "100% left");
        assert_eq!(q.groups[0].buckets[0].reset, None);
        assert_eq!(q.groups[0].buckets[1].label, "Weekly");
        assert_eq!(left(q.groups[0].buckets[1].remaining), "98% left");
        assert_eq!(q.groups[0].buckets[1].reset, Some(1_796_157_442));
        assert_eq!(q.groups[0].credits, None);
        // Extra model bucket follows.
        assert_eq!(q.groups[1].name, "GPT-5.3-Codex-Spark");
        assert_eq!(q.groups[1].buckets.len(), 1);
        assert_eq!(left(q.groups[1].buckets[0].remaining), "20% left");
        assert_eq!(level_color(q.groups[1].buckets[0].remaining), "warning");
    }

    #[test]
    fn falls_back_to_single_rate_limits_and_credits() {
        let result = parse_json(
            r#"{
                "rateLimits": {
                    "limitId": "codex",
                    "primary": {"usedPercent": 95, "windowDurationMins": 1440, "resetsAt": 2000},
                    "credits": {"hasCredits": true, "unlimited": false, "balance": "$12.50"},
                    "planType": "pro"
                }
            }"#,
        );
        let q = parse(&result).unwrap();
        assert_eq!(q.plan.as_deref(), Some("Pro"));
        assert_eq!(q.groups[0].buckets[0].label, "Daily");
        assert_eq!(level_color(q.groups[0].buckets[0].remaining), "danger");
        assert_eq!(q.groups[0].credits.as_deref(), Some("Credits balance: $12.50"));
        assert_eq!(refills(2000, 1000), "Refills in 16 min");
        assert_eq!(refills(1000, 2000), "Refilled");
    }
}
