//! Antigravity's usage allowance, as `agy -p /usage --output-format json`
//! reports it (`agy` 1.5.17): model groups (Gemini; Claude and GPT), each
//! with a weekly and a 5-hour bucket, the share left and when it refills.
//! The answer's `command.data` holds them; `reset_time` is UTC, and the
//! epoch for a bucket that hasn't been used.

use hal_sdk::json::Value;

use crate::acp::str_field;

/// One limit of a group: what's left of it and when it fills up again.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Its name as Antigravity gives it ("Weekly Limit Remaining").
    pub name: String,
    /// `weekly` or `5h`.
    pub window: String,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// When it refills (Unix seconds); `None` while it's untouched.
    pub reset: Option<u64>,
}

impl Bucket {
    /// Its label in Settings: the window, else Antigravity's name.
    pub fn label(&self) -> String {
        match self.window.as_str() {
            "weekly" => "Weekly".to_owned(),
            "5h" => "5-hour".to_owned(),
            _ => self.name.trim_end_matches(" Remaining").to_owned(),
        }
    }
}

/// Models that share their limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    /// The models in it, as Antigravity lists them.
    pub models: String,
    pub buckets: Vec<Bucket>,
}

/// The whole report.
#[derive(Clone, Debug, PartialEq)]
pub struct Quota {
    /// How the limits work, in Antigravity's words.
    pub about: String,
    pub groups: Vec<Group>,
}

/// The report in `agy`'s output (one JSON object on a line, possibly among
/// log lines); `None` if there's none.
pub fn parse(output: &str) -> Option<Quota> {
    output.lines().filter_map(|l| Value::parse(l.trim())).find_map(|v| from_value(&v))
}

fn from_value(value: &Value) -> Option<Quota> {
    let command = value.get("command")?;
    if str_field(command, "name").as_deref() != Some("usage") {
        return None;
    }
    let data = command.get("data")?;
    let groups = data
        .get("groups")?
        .as_array()?
        .iter()
        .map(|g| Group {
            name: str_field(g, "name").unwrap_or_default(),
            models: str_field(g, "description")
                .map(|d| d.trim_start_matches("Models within this group:").trim().to_owned())
                .unwrap_or_default(),
            buckets: g
                .get("buckets")
                .and_then(Value::as_array)
                .map(|b| b.iter().filter_map(bucket).collect())
                .unwrap_or_default(),
        })
        .collect();
    Some(Quota { about: str_field(data, "description").unwrap_or_default(), groups })
}

fn bucket(value: &Value) -> Option<Bucket> {
    Some(Bucket {
        name: str_field(value, "name").unwrap_or_default(),
        window: str_field(value, "window").unwrap_or_default(),
        remaining: value.get("remaining_fraction")?.as_f64()?.clamp(0., 1.),
        reset: str_field(value, "reset_time").as_deref().and_then(parse_time).filter(|t| *t > 0),
    })
}

/// Why a check gave no report: the error in `agy`'s JSON, else the last line
/// it printed.
pub fn failure(output: &str, code: Option<i32>) -> String {
    let json_err = output.lines().filter_map(|l| Value::parse(l.trim())).find_map(|v| {
        v.get("error")
            .and_then(|e| str_field(e, "message").or_else(|| e.as_str().map(str::to_owned)))
            .or_else(|| {
                (str_field(&v, "status").as_deref() != Some("SUCCESS"))
                    .then(|| str_field(&v, "response").filter(|r| !r.trim().is_empty()))
                    .flatten()
            })
    });
    let said = json_err
        .or_else(|| output.lines().map(str::trim).rfind(|l| !l.is_empty()).map(str::to_owned));
    match (said, code) {
        (Some(said), _) if said.contains("Authentication required") => crate::LOG_IN.to_owned(),
        (Some(said), _) => format!("Couldn't read the usage allowance: {said}"),
        (None, Some(code)) => {
            format!("Couldn't read the usage allowance (agy exited with {code}).")
        }
        (None, None) => "Couldn't read the usage allowance.".to_owned(),
    }
}

/// `2026-12-02T22:55:29Z` (or with fractional seconds) as Unix seconds.
pub fn parse_time(s: &str) -> Option<u64> {
    if !s.ends_with('Z')
        || s.get(4..5) != Some("-")
        || s.get(7..8) != Some("-")
        || s.get(10..11) != Some("T")
        || s.get(13..14) != Some(":")
        || s.get(16..17) != Some(":")
    {
        return None;
    }
    let num = |range: std::ops::Range<usize>| s.get(range)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + sec).ok()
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

/// What's left, as Settings writes it: "75% left", "<1% left".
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

    const OUTPUT: &str = r#"I1125 19:52:06 server.go:2781] Starting language server
{"conversation_id":"","status":"SUCCESS","response":"…","command":{"name":"usage","data":{"description":"Within each group, models share a weekly limit and a 5-hour limit.","groups":[{"name":"Gemini Models","description":"Models within this group: Gemini 4 Neon, Gemini 3.8 Flash","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.7511142492294312,"reset_time":"2026-12-02T22:55:29Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.02445719949901104,"reset_time":"2026-11-26T03:55:29Z"}]},{"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, GPT-OSS 120B","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}
"#;

    #[test]
    fn reads_the_groups_and_their_buckets() {
        let quota = parse(OUTPUT).unwrap();
        assert!(quota.about.starts_with("Within each group"));
        assert_eq!(quota.groups.len(), 2);
        let gemini = &quota.groups[0];
        assert_eq!(gemini.name, "Gemini Models");
        assert_eq!(gemini.models, "Gemini 4 Neon, Gemini 3.8 Flash");
        assert_eq!(gemini.buckets[0].label(), "Weekly");
        assert_eq!(gemini.buckets[1].label(), "5-hour");
        assert_eq!(gemini.buckets[1].reset, parse_time("2026-11-26T03:55:29Z"));
        assert_eq!(left(gemini.buckets[0].remaining), "75% left");
        assert_eq!(left(gemini.buckets[1].remaining), "2% left");
        // An untouched bucket has no refill time.
        assert_eq!(quota.groups[1].buckets[0].reset, None);
        assert_eq!(left(quota.groups[1].buckets[0].remaining), "100% left");
        assert!(parse("not json\n{\"command\":{\"name\":\"help\"}}").is_none());
    }

    #[test]
    fn times_and_refills() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_time("2026-11-26T03:55:29.123Z"), Some(1_795_665_329));
        assert_eq!(parse_time("garbage"), None);
        assert_eq!(parse_time("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_time("2026-11-26T25:00:00Z"), None);
        assert_eq!(parse_time("2026-11-26T03:55:29+02:00"), None);
        let now = 1_000_000;
        assert_eq!(refills(now - 5, now), "Refilled");
        assert_eq!(refills(now + 30, now), "Refills in 30 s");
        assert_eq!(refills(now + 7200, now), "Refills in 2 h");
        assert_eq!(refills(now + 7080, now), "Refills in 1 h 58 min");
        assert_eq!(refills(now + 2 * 86_400, now), "Refills in 2 d");
        assert_eq!(refills(now + 6 * 86_400 + 20 * 3600 + 59, now), "Refills in 6 d 20 h");
        assert_eq!(left(0.004), "<1% left");
        assert_eq!(left(0.), "0% left");
        assert_eq!(level_color(0.05), "danger");
        assert_eq!(level_color(0.2), "warning");
        assert_eq!(level_color(0.9), "success");
    }

    #[test]
    fn failures_say_what_agy_said() {
        assert_eq!(failure("log\nAuthentication required\n\n", Some(1)), crate::LOG_IN);
        assert_eq!(
            failure(
                r#"{"status":"ERROR","error":{"message":"Quota service unavailable"}}"#,
                Some(1)
            ),
            "Couldn't read the usage allowance: Quota service unavailable"
        );
        assert_eq!(
            failure(r#"{"status":"ERROR","response":"Not signed in"}"#, Some(1)),
            "Couldn't read the usage allowance: Not signed in"
        );
        assert!(failure("", Some(2)).contains("exited with 2"));
    }
}
