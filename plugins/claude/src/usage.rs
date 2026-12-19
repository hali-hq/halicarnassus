//! Claude Code's usage allowance. First from the SDK's `get_usage` control
//! request (`skip_behaviors: true`), which answers with structured
//! `rate_limits` ([`parse_get_usage`]). It's marked experimental, so when a
//! CLI refuses it this falls back to `claude -p /usage --output-format json
//! --no-session-persistence`: the CLI runs its local `/usage` command without
//! starting a turn (`num_turns: 0`) and returns the formatted summary in
//! `result`, e.g.:
//!
//! ```text
//! Current session: 0% used · resets Nov 26 at 12:29am (America/Edmonton)
//! Current week (all models): 21% used · resets Dec 2 at 7:59am (America/Edmonton)
//! ```
//!
//! [`Report::source`] is how it's published as an allowance
//! (`hal_sdk::allowance`).

use hal_sdk::{
    allowance::{self, Badge, Balance, Offer, OfferKind, Resets, Source, State},
    json::Value,
};

/// One limit window parsed from Claude Code's `/usage` output.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Stable within the reading (`five_hour`, `seven_day`, `model:Fable`);
    /// for `/usage` text, made from the label.
    pub id: String,
    /// The kind of window (`5h`, `weekly`), when known.
    pub window: Option<&'static str>,
    /// When it refills (Unix seconds), from `get_usage`.
    pub resets_at: Option<u64>,
    /// Its label ("Current session", "Current week (all models)", …).
    pub label: String,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// Reset info when present ("Resets Nov 26 at 12:29am (America/Edmonton)").
    pub reset: Option<String>,
}

/// The parsed `/usage` report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// The plan ("Max", "Pro"), from `get_usage`.
    pub plan: Option<String>,
    /// Extra usage (overage) spend, from `get_usage`.
    pub extra_usage: Option<ExtraUsage>,
    /// Introductory note (e.g. subscription notice or API-key message).
    pub note: Option<String>,
    pub buckets: Vec<Bucket>,
    /// Extra usage spend line when present without a percentage.
    pub extra: Option<String>,
    /// `/usage` fell back to `/cost` ("Estimated cost: …"), or `get_usage`
    /// says plan limits don't apply: this config folder uses an API key or
    /// custom endpoint rather than a Claude.ai login.
    pub non_subscription: bool,
}

/// `get_usage`'s `extra_usage`. Amounts are in minor units of `currency`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExtraUsage {
    pub enabled: bool,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    /// Percent of the limit used, 0–100.
    pub utilization: Option<f64>,
    /// ISO 4217 (`USD`); `None` reads as USD.
    pub currency: Option<String>,
}

impl ExtraUsage {
    /// An amount in minor units as money: "$4.20", "4.20 EUR".
    fn money(&self, minor: f64) -> String {
        let major = minor / 100.;
        match self.currency.as_deref().map(str::to_ascii_uppercase).as_deref() {
            None | Some("USD") => format!("${major:.2}"),
            Some(code) => format!("{major:.2} {code}"),
        }
    }

    /// As Settings writes it: "Extra usage: $4.20 / $50.00 spent".
    fn line(&self) -> Option<String> {
        let used = self.money(self.used?);
        Some(match self.limit {
            Some(limit) => format!("Extra usage: {used} / {} spent", self.money(limit)),
            None => format!("Extra usage: {used} spent"),
        })
    }
}

/// The windows `get_usage` names, with their ids, labels and kinds.
const WINDOWS: [(&str, &str, Option<&str>, Option<u64>); 5] = [
    ("five_hour", "Current session", Some("5h"), Some(5 * 3600)),
    ("seven_day", "Current week (all models)", Some("weekly"), Some(7 * 86_400)),
    ("seven_day_opus", "Current week (Opus)", Some("weekly"), Some(7 * 86_400)),
    ("seven_day_sonnet", "Current week (Sonnet)", Some("weekly"), Some(7 * 86_400)),
    ("seven_day_oauth_apps", "Current week (OAuth apps)", Some("weekly"), Some(7 * 86_400)),
];

/// The answer to `get_usage` (its control response's `response`). `None`
/// if it isn't one.
pub fn parse_get_usage(response: &Value) -> Option<Report> {
    let available = response.get("rate_limits_available")?.as_bool()?;
    let plan = response
        .get("subscription_type")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(capitalize);
    let limits = response.get("rate_limits").filter(|l| !l.is_null());
    let Some(limits) = limits.filter(|_| available) else {
        return Some(Report { plan, non_subscription: true, ..Report::default() });
    };
    let window = |value: &Value| -> Option<(f64, Option<u64>)> {
        let used = value.get("utilization")?.as_f64()?;
        let resets_at =
            value.get("resets_at").and_then(Value::as_str).and_then(hal_sdk::util::parse_iso_secs);
        Some((((100. - used) / 100.).clamp(0., 1.), resets_at))
    };
    let mut buckets: Vec<Bucket> = WINDOWS
        .iter()
        .filter_map(|(id, label, kind, _)| {
            let (remaining, resets_at) = window(limits.get(id)?)?;
            Some(Bucket {
                id: (*id).to_owned(),
                window: *kind,
                resets_at,
                label: (*label).to_owned(),
                remaining,
                reset: None,
            })
        })
        .collect();
    for scoped in limits.get("model_scoped").and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = scoped.get("display_name").and_then(Value::as_str) else { continue };
        let Some((remaining, resets_at)) = window(scoped) else { continue };
        buckets.push(Bucket {
            id: format!("model:{name}"),
            window: Some("weekly"),
            resets_at,
            label: format!("Current week ({name})"),
            remaining,
            reset: None,
        });
    }
    let number = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
    let extra_usage = limits.get("extra_usage").filter(|e| !e.is_null()).map(|e| ExtraUsage {
        enabled: e.get("is_enabled").and_then(Value::as_bool) == Some(true),
        used: number(e, "used_credits"),
        limit: number(e, "monthly_limit"),
        utilization: number(e, "utilization"),
        currency: e.get("currency").and_then(Value::as_str).map(str::to_owned),
    });
    let extra = extra_usage.as_ref().filter(|e| e.enabled).and_then(ExtraUsage::line);
    Some(Report { plan, extra_usage, note: None, buckets, extra, non_subscription: false })
}

/// The window length of a bucket `get_usage` names.
fn window_secs(id: &str) -> Option<u64> {
    match WINDOWS.iter().find(|w| w.0 == id) {
        Some(w) => w.3,
        None if id.starts_with("model:") => Some(7 * 86_400),
        None => None,
    }
}

/// The models a bucket limits, as `allowance::Bucket::models` wants them,
/// from its id or else its label: a family for the per-family weeks
/// ("Current week (Sonnet only)"), a model for a per-model window, every
/// model for the session and "(all models)". A scope it can't name
/// ("(OAuth apps)") is kept as written, which limits no model.
fn bucket_models(id: &str, label: &str) -> Vec<String> {
    match id {
        "seven_day_opus" => return vec!["opus".to_owned()],
        "seven_day_sonnet" => return vec!["sonnet".to_owned()],
        _ => {}
    }
    if let Some(model) = id.strip_prefix("model:") {
        return vec![model.to_owned()];
    }
    match label.split_once('(').and_then(|(_, rest)| rest.split_once(')')) {
        Some((scope, _)) if !scope.trim().to_ascii_lowercase().starts_with("all") => {
            vec![scope.trim().trim_end_matches(" only").to_owned()]
        }
        _ => Vec::new(),
    }
}

/// Name the models of every window of `source`, also of a reading cached
/// before buckets named them.
pub fn scope(source: &mut Source) {
    for group in &mut source.groups {
        for b in &mut group.buckets {
            b.models = bucket_models(&b.id, &b.label);
        }
    }
}

/// A usage error that means the account is signed out: it needs the user,
/// not another try.
pub fn signed_out(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("not logged in") || error.contains("/login")
}

/// The offer: Claude Code's own `/limit-reset` screen, in a terminal.
pub const LIMIT_RESET: &str = "limit-reset";

impl Report {
    /// This report, read at `fetched_at`, as an allowance source: `base`
    /// (the one published before) with its windows, plan and extra usage
    /// replaced. Behind an API key or custom endpoint there's no
    /// allowance: not applicable.
    pub fn source(&self, mut base: Source, fetched_at: u64) -> Source {
        base.fetched_at = Some(fetched_at);
        base.plan.clone_from(&self.plan);
        if self.non_subscription {
            base.state = State::NotApplicable("Using an API key or a custom endpoint".to_owned());
            base.groups.clear();
            base.balances.clear();
            base.badges.clear();
            base.notes.clear();
            base.resets = None;
            return base;
        }
        base.state = State::Ok;
        base.notes = self.note.iter().cloned().collect();
        base.groups = vec![allowance::Group {
            id: "claude".to_owned(),
            label: "Claude".to_owned(),
            buckets: self
                .buckets
                .iter()
                .map(|b| allowance::Bucket {
                    id: b.id.clone(),
                    label: b.label.clone(),
                    window: b.window.map(str::to_owned),
                    window_secs: window_secs(&b.id),
                    remaining: b.remaining,
                    resets_at: b.resets_at,
                    resets_label: b.reset.clone(),
                    detail: None,
                    models: bucket_models(&b.id, &b.label),
                })
                .collect(),
            ..allowance::Group::default()
        }];
        let extra = self.extra_usage.as_ref();
        base.badges = extra
            .filter(|e| e.enabled)
            .map(|_| Badge { label: "Extra usage on".to_owned(), detail: None })
            .into_iter()
            .collect();
        base.balances = extra
            .filter(|e| e.enabled || e.used.is_some_and(|u| u > 0.))
            .map(|e| Balance {
                id: "extra_usage".to_owned(),
                label: "Extra usage".to_owned(),
                used: e.used.map(|u| e.money(u)),
                limit: e.limit.map(|l| e.money(l)),
                remaining: e.utilization.map(|u| ((100. - u) / 100.).clamp(0., 1.)),
                ..Balance::default()
            })
            .into_iter()
            .collect();
        // Text-only extra usage (from `/usage`), as a note.
        if self.extra_usage.is_none()
            && let Some(extra) = &self.extra
        {
            base.notes.push(extra.clone());
        }
        let attempt = base.resets.take().and_then(|r| r.attempt);
        base.resets = Some(Resets {
            offers: vec![Offer {
                id: LIMIT_RESET.to_owned(),
                label: "Reset in Claude Code".to_owned(),
                kind: OfferKind::External,
                usable_now: true,
                detail: Some(
                    "Opens Claude Code's /limit-reset in a terminal, which asks before it \
                     spends anything."
                        .to_owned(),
                ),
                ..Offer::default()
            }],
            attempt,
            ..Resets::default()
        });
        base
    }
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
    Report { note, buckets, extra, non_subscription, ..Report::default() }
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
    // The ids and kinds `get_usage` uses for the same windows.
    let known = WINDOWS.iter().find(|w| w.1 == label);
    let id = known.map_or_else(
        || {
            label
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
                .collect()
        },
        |w| w.0.to_owned(),
    );
    let window = known.and_then(|w| w.2);
    let reset = after
        .trim()
        .trim_start_matches(['·', '-', '—', ','])
        .trim()
        .strip_prefix("")
        .filter(|s| !s.is_empty())
        .map(capitalize);
    Some(Bucket { id, window, resets_at: None, label: label.to_owned(), remaining, reset })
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
        assert_eq!(allowance::percent(report.buckets[0].remaining), "100%");
        assert_eq!(
            report.buckets[0].reset.as_deref(),
            Some("Resets Nov 26 at 12:29am (America/Edmonton)")
        );
        assert_eq!(report.buckets[1].label, "Current week (all models)");
        assert_eq!(allowance::percent(report.buckets[1].remaining), "79%");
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
        assert_eq!(allowance::percent(with_extra.buckets[0].remaining), "15%");
        assert_eq!(allowance::percent(with_extra.buckets[1].remaining), "5%");
        assert_eq!(with_extra.buckets[1].reset, None);
        assert_eq!(with_extra.extra.as_deref(), Some("Extra usage: $4.20 / $50.00 spent"));
        // From the text alone: the Sonnet week limits only Sonnet, so 5% left
        // there doesn't stop Opus.
        let s = with_extra.source(Source::new("claude", "claude", "direct"), 1);
        let sonnet = &s.groups[0].buckets[1];
        assert!(sonnet.limits("hal.claude:claude-sonnet-5-5"));
        assert!(!sonnet.limits("hal.claude:claude-opus-5-5"));
        assert!(s.groups[0].buckets[0].limits("hal.claude:claude-opus-5-5"), "the session");
        assert!(bucket_models("x", "Current week (OAuth apps)") == ["OAuth apps"]);
        assert!(bucket_models("seven_day", "Current week (all models)").is_empty());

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
        assert!(signed_out(&err));
        assert!(!signed_out("Couldn't read the usage allowance: timed out"));
        assert!(parse("plain text").is_none());
        assert_eq!(
            failure("warning\nclaude: command not found\n", Some(127)),
            "Couldn't read the usage allowance: claude: command not found"
        );
    }

    /// `get_usage`'s answer on a Max plan, with extra usage on.
    const GET_USAGE: &str = r#"{"session":{"total_cost_usd":0},"subscription_type":"max",
        "rate_limits_available":true,
        "rate_limits":{
            "five_hour":{"utilization":82,"resets_at":"2026-11-30T15:00:00Z"},
            "seven_day":{"utilization":21.5,"resets_at":"2026-12-02T14:59:00Z"},
            "seven_day_opus":null,
            "seven_day_sonnet":{"utilization":null,"resets_at":null},
            "model_scoped":[{"display_name":"Fable","utilization":50,"resets_at":"2026-12-02T14:59:00Z"}],
            "extra_usage":{"is_enabled":true,"monthly_limit":5000,"used_credits":420,"utilization":8.4,"currency":"USD"}
        },"behaviors":null}"#;

    #[test]
    fn parses_get_usage_into_a_source() {
        let report = parse_get_usage(&Value::parse(GET_USAGE).unwrap()).unwrap();
        assert_eq!(report.plan.as_deref(), Some("Max"));
        let ids: Vec<_> = report.buckets.iter().map(|b| b.id.as_str()).collect();
        // A window with no utilization is unknown, so it isn't drawn as full.
        assert_eq!(ids, ["five_hour", "seven_day", "model:Fable"]);
        assert_eq!(allowance::percent(report.buckets[0].remaining), "18%");
        assert_eq!(report.buckets[0].resets_at, Some(1_796_050_800));
        assert_eq!(report.extra.as_deref(), Some("Extra usage: $4.20 / $50.00 spent"));

        let source = report.source(Source::new("claude", "claude", "direct"), 1000);
        assert_eq!((source.state.clone(), source.fetched_at), (State::Ok, Some(1000)));
        let five = source.tightest().unwrap();
        assert_eq!((five.id.as_str(), five.window.as_deref()), ("five_hour", Some("5h")));
        assert_eq!(five.window_secs, Some(18_000));
        // The session and week limit every model; a model's week only it.
        assert!(five.limits("hal.claude:claude-opus-5-5"));
        let fable = source.buckets().map(|(_, b)| b).find(|b| b.id == "model:Fable").unwrap();
        assert!(fable.limits("hal.claude:claude-fable-5-2"));
        assert!(!fable.limits("hal.claude:claude-opus-5-5"));
        assert_eq!(bucket_models("seven_day_opus", ""), ["opus"]);
        assert_eq!(source.badges[0].label, "Extra usage on");
        let extra = &source.balances[0];
        assert_eq!(
            (extra.used.as_deref(), extra.limit.as_deref()),
            (Some("$4.20"), Some("$50.00"))
        );
        let offer = &source.resets.as_ref().unwrap().offers[0];
        assert_eq!((offer.id.as_str(), offer.left, offer.usable_now), (LIMIT_RESET, None, true));
        assert_eq!(offer.kind, OfferKind::External, "Claude Code confirms and spends");
    }

    #[test]
    fn no_plan_limits_is_not_applicable() {
        let custom =
            r#"{"subscription_type":null,"rate_limits_available":false,"rate_limits":null}"#;
        let report = parse_get_usage(&Value::parse(custom).unwrap()).unwrap();
        assert!(report.non_subscription);
        let mut before = Source::new("claude", "claude", "direct");
        before.groups = vec![allowance::Group::default()];
        let source = report.source(before, 5);
        assert!(matches!(source.state, State::NotApplicable(_)));
        assert!(source.groups.is_empty() && source.resets.is_none());
        // The `/cost` fallback says the same.
        let cost = parse_text("Estimated cost: $0.0000");
        assert!(matches!(cost.source(Source::default(), 5).state, State::NotApplicable(_)));
        // Not an answer to `get_usage`.
        assert_eq!(parse_get_usage(&Value::parse("{}").unwrap()), None);
    }

    #[test]
    fn usage_text_keeps_get_usage_ids_and_reset_labels() {
        let report = parse(SAMPLE).unwrap().unwrap();
        let source = report.source(Source::default(), 9);
        let buckets: Vec<_> = source.buckets().map(|(_, b)| b).collect();
        assert_eq!(
            (buckets[0].id.as_str(), buckets[0].window.as_deref()),
            ("five_hour", Some("5h"))
        );
        assert_eq!(buckets[1].id, "seven_day");
        assert_eq!(buckets[1].resets_at, None);
        assert_eq!(
            buckets[1].resets_label.as_deref(),
            Some("Resets Dec 2 at 7:59am (America/Edmonton)")
        );
        assert_eq!(
            source.notes,
            ["You are currently using your subscription to power your Claude Code usage"]
        );
    }
}
