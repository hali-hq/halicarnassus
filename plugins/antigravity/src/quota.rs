//! Antigravity's usage allowance, as `agy -p /usage --output-format json`
//! reports it (`agy` 1.5.17): model groups (Gemini; Claude and GPT), each
//! with a weekly and a 5-hour bucket, the share left and when it refills.
//! The answer's `command.data` holds them; `reset_time` is UTC, and the
//! epoch for a bucket that hasn't been used.

use hal_sdk::{
    allowance::{self, Source, State},
    json::Value,
};

use crate::acp::str_field;

/// One limit of a group: what's left of it and when it fills up again.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Antigravity's id for it (`gemini-5h`), when it gives one.
    pub id: Option<String>,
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
        id: str_field(value, "id").filter(|id| !id.is_empty()),
        name: str_field(value, "name").unwrap_or_default(),
        window: str_field(value, "window").unwrap_or_default(),
        remaining: value.get("remaining_fraction")?.as_f64()?.clamp(0., 1.),
        reset: str_field(value, "reset_time").as_deref().and_then(parse_time).filter(|t| *t > 0),
    })
}

impl Quota {
    /// This report, read at `fetched_at`, as an allowance source: `base`
    /// (the one published before) with its groups replaced.
    pub fn source(&self, mut base: Source, fetched_at: u64) -> Source {
        base.fetched_at = Some(fetched_at);
        base.state = State::Ok;
        base.notes = (!self.about.is_empty()).then(|| self.about.clone()).into_iter().collect();
        base.groups = self
            .groups
            .iter()
            .map(|g| {
                let group = slug(&g.name);
                allowance::Group {
                    buckets: g
                        .buckets
                        .iter()
                        .map(|b| allowance::Bucket {
                            id: b.id.clone().unwrap_or_else(|| format!("{group}.{}", b.window)),
                            label: b.label(),
                            window: (!b.window.is_empty()).then(|| b.window.clone()),
                            window_secs: match b.window.as_str() {
                                "weekly" => Some(7 * 86_400),
                                "5h" => Some(5 * 3600),
                                _ => None,
                            },
                            remaining: b.remaining,
                            resets_at: b.reset,
                            ..allowance::Bucket::default()
                        })
                        .collect(),
                    id: group,
                    label: g.name.clone(),
                    subtitle: (!g.models.is_empty()).then(|| g.models.clone()),
                    description: None,
                }
            })
            .collect();
        base
    }
}

/// A stable id from a group's name: "Gemini Models" → `gemini-models`.
fn slug(name: &str) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    words.join("-")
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

/// `2026-12-02T22:55:29Z` (or with fractional seconds / offset) as Unix seconds.
pub fn parse_time(s: &str) -> Option<u64> {
    crate::acp::parse_iso_secs(s)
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
        assert_eq!(parse_time("2026-11-26T03:55:29+02:00"), Some(1_795_665_329 - 7200));
        assert_eq!(parse_time("2026-11-26T03:55:29+99:00"), None);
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

    #[test]
    fn a_report_becomes_an_allowance_source() {
        let source =
            parse(OUTPUT).unwrap().source(Source::new("antigravity", "antigravity", "direct"), 7);
        assert_eq!((source.state.clone(), source.fetched_at), (State::Ok, Some(7)));
        assert!(source.notes[0].starts_with("Within each group"));
        assert_eq!(source.resets, None, "readings only");
        let gemini = &source.groups[0];
        assert_eq!((gemini.id.as_str(), gemini.label.as_str()), ("gemini-models", "Gemini Models"));
        assert_eq!(gemini.subtitle.as_deref(), Some("Gemini 4 Neon, Gemini 3.8 Flash"));
        let five = source.tightest().unwrap();
        assert_eq!((five.id.as_str(), five.window.as_deref()), ("gemini-5h", Some("5h")));
        assert_eq!(five.window_secs, Some(18_000));
        assert_eq!(five.resets_at, parse_time("2026-11-26T03:55:29Z"));
        assert_eq!(source.groups[1].id, "claude-and-gpt-models");
        assert_eq!(source.groups[1].buckets[0].resets_at, None);
    }
}
