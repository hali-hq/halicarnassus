//! Codex's usage allowance, from `codex app-server`'s `account/rateLimits/read`:
//! one or more limit buckets (usually `"codex"`), each with a primary (5-hour)
//! and secondary (weekly) window, percent used and reset time (Unix seconds),
//! and the account's rate-limit reset credits. [`Quota::source`] is how it's
//! published as an allowance (`hal_sdk::allowance`); `account/rateLimits/updated`
//! from a running session updates it in place ([`Quota::merge`]).

use hal_sdk::{
    allowance::{self, AttemptState, Balance, Offer, OfferKind, Resets, Source, State},
    json::Value,
};

use crate::rpc::str_field;

/// One rate-limit window: what's left of it and when it refills.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Stable within the reading: `<limit id>.primary` or `.secondary`.
    pub id: String,
    /// How long the window is, in minutes, when reported.
    pub window_mins: Option<u64>,
    /// Its label in Settings ("5-hour", "Weekly", …).
    pub label: String,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// When it refills (Unix seconds), when the window is in use.
    pub reset: Option<u64>,
}

/// One limit bucket (e.g. "Codex", or a model-specific bucket).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    /// Codex's limit id (`codex`, `codex_spark`).
    pub id: String,
    pub name: String,
    pub buckets: Vec<Bucket>,
    /// Extra credit note when relevant ("Unlimited credits", "Credits: $…").
    pub credits: Option<String>,
    /// The credits balance as Codex writes it, when it has one.
    pub balance: Option<String>,
    /// Credits are unlimited.
    pub unlimited: bool,
}

/// The whole rate-limits report.
#[derive(Clone, Debug, PartialEq)]
pub struct Quota {
    /// Subscription plan ("Plus", "Pro", …), when reported.
    pub plan: Option<String>,
    pub groups: Vec<Group>,
    /// The account the backend read it for, when it says.
    pub account_id: Option<String>,
    /// The rate-limit reset credits; `None` when Codex didn't report them.
    pub reset_credits: Option<ResetCredits>,
}

/// `rateLimitResetCredits`: how many there are, and the details Codex gave.
#[derive(Clone, Debug, PartialEq)]
pub struct ResetCredits {
    /// `availableCount`.
    pub available: u64,
    /// `credits`: `None` when only the count is known; empty when details
    /// were fetched and none are available. May be shorter than
    /// `available` (the backend caps the list).
    pub credits: Option<Vec<ResetCredit>>,
}

/// One reset credit (`RateLimitResetCredit`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResetCredit {
    /// Opaque backend id: what `account/rateLimitResetCredit/consume` takes.
    pub id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// `available`, `redeeming`, `redeemed` or `unknown`.
    pub status: String,
    /// `codexRateLimits` or `unknown`.
    pub reset_type: String,
    pub granted_at: Option<u64>,
    pub expires_at: Option<u64>,
}

/// The offer id for "the next available credit" (`creditId` left out).
pub const NEXT_CREDIT: &str = "next";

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
    let reset_credits = result.get("rateLimitResetCredits").and_then(parse_reset_credits);
    let account_id = str_field(result, "accountId").filter(|id| !id.is_empty());
    Some(Quota { plan, groups, account_id, reset_credits })
}

/// `rateLimitResetCredits`; `None` without a count (unknown, never 0).
fn parse_reset_credits(value: &Value) -> Option<ResetCredits> {
    let available = u64_field(value, "availableCount")?;
    let credits = value.get("credits").and_then(Value::as_array).map(|list| {
        list.iter()
            .filter_map(|c| {
                Some(ResetCredit {
                    id: str_field(c, "id").filter(|id| !id.is_empty())?,
                    title: str_field(c, "title").filter(|t| !t.is_empty()),
                    description: str_field(c, "description").filter(|d| !d.is_empty()),
                    status: str_field(c, "status").unwrap_or_else(|| "unknown".into()),
                    reset_type: str_field(c, "resetType").unwrap_or_else(|| "unknown".into()),
                    granted_at: u64_field(c, "grantedAt"),
                    expires_at: u64_field(c, "expiresAt"),
                })
            })
            .collect()
    });
    Some(ResetCredits { available, credits })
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
    let id = str_field(value, "limitId").filter(|s| !s.is_empty()).unwrap_or_else(|| key.into());
    let mut buckets = Vec::new();
    for (slot, fallback) in [("primary", "Primary"), ("secondary", "Secondary")] {
        if let Some(mut bucket) = value.get(slot).and_then(|w| parse_window(w, fallback)) {
            bucket.id = format!("{id}.{slot}");
            buckets.push(bucket);
        }
    }
    if buckets.is_empty() {
        return None;
    }
    let name = str_field(value, "limitName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format_limit_id(&id));
    let mut group = Group { id, name, buckets, ..Group::default() };
    if let Some(credits) = value.get("credits") {
        group.set_credits(credits);
    }
    Some(group)
}

impl Group {
    /// Read a `CreditsSnapshot` into the group.
    fn set_credits(&mut self, snapshot: &Value) {
        self.credits = parse_credits(snapshot);
        self.unlimited = snapshot.get("unlimited").and_then(Value::as_bool) == Some(true);
        self.balance = (snapshot.get("hasCredits").and_then(Value::as_bool) == Some(true))
            .then(|| str_field(snapshot, "balance"))
            .flatten()
            .filter(|b| !b.is_empty());
    }
}

fn parse_window(window: &Value, fallback: &str) -> Option<Bucket> {
    let used = window.get("usedPercent")?.as_f64()?;
    let remaining = ((100. - used) / 100.).clamp(0., 1.);
    let window_mins = u64_field(window, "windowDurationMins").filter(|m| *m > 0);
    let label = window_mins.map_or_else(|| fallback.to_owned(), window_label);
    let reset =
        (remaining < 1.).then(|| u64_field(window, "resetsAt").filter(|t| *t > 0)).flatten();
    Some(Bucket { id: String::new(), window_mins, label, remaining, reset })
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

impl Quota {
    /// Merge `account/rateLimits/updated`'s sparse snapshot into this
    /// reading: windows, names, plan and credits it carries replace ours;
    /// what it leaves out (or sends as `null`) stays.
    pub fn merge(&mut self, snapshot: &Value) {
        let id = str_field(snapshot, "limitId").filter(|s| !s.is_empty());
        let id = id.as_deref().unwrap_or("codex");
        if let Some(plan) = str_field(snapshot, "planType").and_then(|p| format_plan(&p)) {
            self.plan = Some(plan);
        }
        let Some(group) = self.groups.iter_mut().find(|g| g.id == id) else {
            if let Some(group) = parse_group(id, snapshot) {
                self.groups.push(group);
            }
            return;
        };
        for (slot, fallback) in [("primary", "Primary"), ("secondary", "Secondary")] {
            let Some(mut bucket) = snapshot.get(slot).and_then(|w| parse_window(w, fallback))
            else {
                continue;
            };
            bucket.id = format!("{id}.{slot}");
            match group.buckets.iter_mut().find(|b| b.id == bucket.id) {
                Some(old) => *old = bucket,
                None => group.buckets.push(bucket),
            }
        }
        if let Some(name) = str_field(snapshot, "limitName").filter(|s| !s.is_empty()) {
            group.name = name;
        }
        if let Some(credits @ Value::Object(_)) = snapshot.get("credits") {
            group.set_credits(credits);
        }
    }

    /// This reading, taken at `fetched_at`, as an allowance source:
    /// `base` (the one published before) with its windows, credits and
    /// reset offers replaced.
    pub fn source(&self, mut base: Source, fetched_at: u64) -> Source {
        base.plan.clone_from(&self.plan);
        base.fetched_at = Some(fetched_at);
        base.state = State::Ok;
        base.groups = self
            .groups
            .iter()
            .map(|g| allowance::Group {
                id: g.id.clone(),
                label: g.name.clone(),
                buckets: g
                    .buckets
                    .iter()
                    .map(|b| allowance::Bucket {
                        id: b.id.clone(),
                        label: b.label.clone(),
                        window: b.window_mins.and_then(window_kind).map(str::to_owned),
                        window_secs: b.window_mins.map(|m| m * 60),
                        remaining: b.remaining,
                        resets_at: b.reset,
                        ..allowance::Bucket::default()
                    })
                    .collect(),
                ..allowance::Group::default()
            })
            .collect();
        let several = self.groups.len() > 1;
        base.balances = self
            .groups
            .iter()
            .filter(|g| g.unlimited || g.balance.is_some())
            .map(|g| Balance {
                id: format!("{}.credits", g.id),
                label: if several { format!("{} credits", g.name) } else { "Credits".into() },
                amount: g.balance.clone(),
                unlimited: g.unlimited,
                ..Balance::default()
            })
            .collect();
        let attempt = base.resets.take().and_then(|r| r.attempt);
        base.resets = self.reset_credits.as_ref().map(|credits| Resets {
            offers: credits.offers(fetched_at),
            attempt,
            ..Resets::default()
        });
        base
    }
}

impl ResetCredits {
    /// One offer per credit Codex listed; "the next available credit" when
    /// it listed none (only the count is known, or there's none).
    fn offers(&self, now: u64) -> Vec<Offer> {
        let listed = self.credits.as_deref().unwrap_or_default();
        if listed.is_empty() {
            return vec![Offer {
                id: NEXT_CREDIT.to_owned(),
                label: "Reset credit".to_owned(),
                kind: OfferKind::Spend,
                left: Some(self.available),
                usable_now: self.available > 0,
                why_not: (self.available == 0).then(|| "No reset credits left".to_owned()),
                ..Offer::default()
            }];
        }
        listed
            .iter()
            .map(|c| {
                let expired = c.expires_at.is_some_and(|t| t <= now);
                let why_not = match c.status.as_str() {
                    _ if expired => Some("Expired"),
                    "available" => None,
                    "redeeming" => Some("Being redeemed"),
                    "redeemed" => Some("Already used"),
                    _ => Some("Not available now"),
                };
                Offer {
                    id: c.id.clone(),
                    label: c.title.clone().unwrap_or_else(|| "Reset credit".to_owned()),
                    kind: OfferKind::Spend,
                    // Listed but redeemed (or going): none of it is left.
                    left: Some(u64::from(why_not.is_none())),
                    total: Some(1),
                    expires_at: c.expires_at,
                    usable_now: why_not.is_none(),
                    why_not: why_not.map(str::to_owned),
                    detail: c.description.clone(),
                    ..Offer::default()
                }
            })
            .collect()
    }
}

/// The window kind readers match across providers.
fn window_kind(mins: u64) -> Option<&'static str> {
    match mins {
        300 => Some("5h"),
        1440 => Some("daily"),
        10_080 => Some("weekly"),
        _ => None,
    }
}

/// `account/rateLimitResetCredit/consume`'s params for `offer`, under the
/// idempotency key `key`: the credit's id, or none for "the next one".
pub fn consume_params(offer: &str, key: &str) -> Value {
    let mut map = std::collections::BTreeMap::new();
    if offer != NEXT_CREDIT {
        map.insert("creditId".to_owned(), Value::String(offer.to_owned()));
    }
    map.insert("idempotencyKey".to_owned(), Value::String(key.to_owned()));
    Value::Object(map)
}

/// How a consume went, from Codex's answer (a JSON-RPC response). An error
/// that says the request was never carried out (no such method, bad
/// params) failed; any other may have spent the credit, so it's unknown.
pub fn outcome(message: &Value) -> (AttemptState, Option<String>) {
    if let Some(result) = message.get("result") {
        return match result.get("outcome").and_then(Value::as_str) {
            Some("reset") => (AttemptState::Reset, None),
            Some("nothingToReset") => (AttemptState::NothingToReset, None),
            Some("noCredit") => (AttemptState::NoCredit, None),
            Some("alreadyRedeemed") => {
                (AttemptState::Reset, Some("Already redeemed with this attempt.".to_owned()))
            }
            other => (
                AttemptState::Unknown,
                Some(format!("Codex answered “{}”.", other.unwrap_or("nothing"))),
            ),
        };
    }
    let error = message.get("error");
    let text = error
        .and_then(|e| str_field(e, "message"))
        .unwrap_or_else(|| "Codex didn't say.".to_owned());
    let code = error.and_then(|e| e.get("code")).and_then(Value::as_f64);
    // -32600 invalid request, -32601 no such method, -32602 invalid params.
    if code.is_some_and(|c| (-32602.0..=-32600.0).contains(&c)) {
        return (AttemptState::Failed, Some(text));
    }
    (AttemptState::Unknown, Some(text))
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
        assert_eq!(
            q.reset_credits.as_ref().map(|c| (c.available, c.credits.is_none())),
            Some((3, true))
        );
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

    #[test]
    fn a_reading_becomes_an_allowance_source_with_its_credits() {
        let result = parse_json(
            r#"{
                "accountId": "acct-1",
                "rateLimits": {
                    "limitId": "codex",
                    "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 5000},
                    "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 9000},
                    "credits": {"hasCredits": true, "unlimited": false, "balance": "$3"},
                    "planType": "pro"
                },
                "rateLimitResetCredits": {
                    "availableCount": 3,
                    "credits": [
                        {"id": "c1", "title": "Outage credit", "description": "Sorry",
                         "status": "available", "resetType": "codexRateLimits",
                         "grantedAt": 100, "expiresAt": 9999},
                        {"id": "c2", "status": "redeeming", "resetType": "unknown", "grantedAt": 100},
                        {"id": "c3", "status": "available", "resetType": "codexRateLimits",
                         "grantedAt": 100, "expiresAt": 1500}
                    ]
                }
            }"#,
        );
        let q = parse(&result).unwrap();
        assert_eq!(q.account_id.as_deref(), Some("acct-1"));
        let s = q.source(Source::new("codex", "codex", "direct"), 2000);
        assert_eq!(
            (s.state.clone(), s.fetched_at, s.plan.as_deref()),
            (State::Ok, Some(2000), Some("Pro"))
        );
        let buckets: Vec<_> = s.buckets().map(|(g, b)| (g.id.as_str(), b)).collect();
        assert_eq!(buckets.len(), 2);
        let (group, five) = buckets[0];
        assert_eq!(
            (group, five.id.as_str(), five.window.as_deref()),
            ("codex", "codex.primary", Some("5h"))
        );
        assert_eq!(
            (five.window_secs, five.remaining, five.resets_at),
            (Some(18_000), 0., Some(5000))
        );
        assert_eq!(buckets[1].1.window.as_deref(), Some("weekly"));
        assert_eq!(s.balances[0].amount.as_deref(), Some("$3"));
        let offers = &s.resets.as_ref().unwrap().offers;
        assert_eq!(offers.len(), 3);
        assert_eq!((offers[0].id.as_str(), offers[0].label.as_str()), ("c1", "Outage credit"));
        assert!(offers[0].usable_now);
        assert_eq!(
            (offers[0].expires_at, offers[0].detail.as_deref()),
            (Some(9999), Some("Sorry"))
        );
        assert_eq!(offers[0].clears, None, "Codex doesn't say which windows");
        assert_eq!(offers[1].why_not.as_deref(), Some("Being redeemed"));
        assert_eq!(offers[2].why_not.as_deref(), Some("Expired"));
    }

    #[test]
    fn unknown_reset_counts_stay_unknown() {
        let with = |credits: &str| {
            let text = format!(r#"{{"rateLimits": {{"primary": {{"usedPercent": 5}}}}{credits}}}"#);
            parse(&parse_json(&text)).unwrap().source(Source::new("codex", "codex", "direct"), 1)
        };
        // Not reported: no reset part at all, not "0 credits".
        assert_eq!(with("").resets, None);
        // Only the count: one "next credit" offer with that count.
        let count_only =
            with(r#", "rateLimitResetCredits": {"availableCount": 2, "credits": null}"#);
        let offer = &count_only.resets.unwrap().offers[0];
        assert_eq!((offer.id.as_str(), offer.left, offer.usable_now), (NEXT_CREDIT, Some(2), true));
        // Details fetched, none available.
        let none = with(r#", "rateLimitResetCredits": {"availableCount": 0, "credits": []}"#);
        let offer = &none.resets.unwrap().offers[0];
        assert_eq!((offer.left, offer.usable_now), (Some(0), false));
    }

    #[test]
    fn a_sessions_update_merges_into_the_reading() {
        let mut q = parse(&parse_json(
            r#"{"rateLimits": {"limitId": "codex",
                "primary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": 5000},
                "secondary": {"usedPercent": 20, "windowDurationMins": 10080, "resetsAt": 9000},
                "planType": "plus"},
                "rateLimitResetCredits": {"availableCount": 1}}"#,
        ))
        .unwrap();
        q.merge(&parse_json(
            r#"{"limitId": "codex", "primary": {"usedPercent": 60, "windowDurationMins": 300, "resetsAt": 5100},
                "secondary": null, "planType": null}"#,
        ));
        let g = &q.groups[0];
        assert_eq!(left(g.buckets[0].remaining), "40% left");
        assert_eq!(g.buckets[0].reset, Some(5100));
        assert_eq!(left(g.buckets[1].remaining), "80% left", "null leaves it");
        assert_eq!(q.plan.as_deref(), Some("Plus"), "null leaves it");
        assert_eq!(q.reset_credits.as_ref().map(|c| c.available), Some(1));
        // Another limit's update adds its group.
        q.merge(&parse_json(r#"{"limitId": "codex_spark", "primary": {"usedPercent": 5}}"#));
        assert_eq!(q.groups[1].id, "codex_spark");
    }

    #[test]
    fn consume_params_and_every_outcome() {
        assert_eq!(consume_params(NEXT_CREDIT, "k1").to_string(), r#"{"idempotencyKey":"k1"}"#);
        assert_eq!(
            consume_params("c1", "k1").to_string(),
            r#"{"creditId":"c1","idempotencyKey":"k1"}"#
        );
        let answer = |outcome: &str| {
            outcome_of(&format!(r#"{{"id":2,"result":{{"outcome":"{outcome}"}}}}"#))
        };
        assert_eq!(answer("reset"), (AttemptState::Reset, None));
        assert_eq!(answer("nothingToReset"), (AttemptState::NothingToReset, None));
        assert_eq!(answer("noCredit"), (AttemptState::NoCredit, None));
        let (state, why) = answer("alreadyRedeemed");
        assert_eq!(state, AttemptState::Reset, "this key already succeeded");
        assert!(why.is_some());
        assert_eq!(answer("somethingNew").0, AttemptState::Unknown);
        // Never carried out: failed, a new attempt may start.
        let error = |code: i32| {
            outcome_of(&format!(r#"{{"id":2,"error":{{"code":{code},"message":"nope"}}}}"#))
        };
        assert_eq!(error(-32601), (AttemptState::Failed, Some("nope".into())));
        assert_eq!(error(-32602).0, AttemptState::Failed);
        // Any other error may have spent it.
        assert_eq!(error(-32000).0, AttemptState::Unknown);
        assert_eq!(outcome_of(r#"{"id":2}"#).0, AttemptState::Unknown);
    }

    fn outcome_of(text: &str) -> (AttemptState, Option<String>) {
        outcome(&parse_json(text))
    }

    #[test]
    fn a_listed_credit_that_turns_redeemed_reads_as_spent() {
        use hal_sdk::allowance::emit::Ledger;
        let reading = |status: &str, at: u64| {
            let text = format!(
                r#"{{"rateLimits": {{"primary": {{"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 5000}}}},
                    "rateLimitResetCredits": {{"availableCount": 1, "credits": [
                        {{"id": "c1", "status": "{status}", "resetType": "codexRateLimits", "grantedAt": 1}}]}}}}"#
            );
            let mut source = parse(&parse_json(&text))
                .unwrap()
                .source(Source::new("codex", "codex", "direct"), at);
            source.revision = 0;
            source
        };
        let before = reading("available", 10);
        assert_eq!(before.resets.as_ref().unwrap().offers[0].left, Some(1));
        let mut ledger = Ledger::default();
        ledger.begin(&before, "c1", "k1", 0, Some("acct"), |o| o.id.clone(), 20).unwrap();
        let mut ledger = Ledger::restore(ledger.encode().as_deref());
        for status in ["redeeming", "redeemed"] {
            assert_eq!(reading(status, 30).resets.unwrap().offers[0].left, Some(0), "{status}");
        }
        assert!(ledger.observe(&reading("redeemed", 30), Some("acct"), 30, 40));
        assert_eq!(ledger.record("codex").unwrap().state, AttemptState::Reset);
    }
}
