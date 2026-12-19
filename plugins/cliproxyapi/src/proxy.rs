//! What the proxy and Anthropic answer, read into plain values: the
//! account list (`GET /v8/management/credentials`), the api-call envelope
//! (`POST /v8/management/requests/api-call`), and through it Anthropic's
//! usage (`/api/oauth/usage?cedar_ember=1&skip_spend=1`, the windows and the
//! `cedar_ember` reset grants), profile (`/api/oauth/profile`, the
//! organization and plan) and reset claim (`reset_rate_limits`).
//!
//! No I/O here: `lib.rs` sends the requests and hands the answers over.
//! Ported from the user plugin `user.cliproxy`; the grant rules follow the
//! proxy's own panel (`claudeResetGrants.ts`, in `src/services/api` of the
//! `cliproxyapi-panel` repository).

use hal_sdk::allowance::{AttemptState, Balance, Bucket, Unavailable};
use hal_sdk::json::Value;

/// Anthropic's API, which the proxy calls as the account.
pub const ANTHROPIC: &str = "https://api.anthropic.com";
/// Usage windows and reset grants, in one call.
pub const USAGE_PATH: &str = "/api/oauth/usage?cedar_ember=1&skip_spend=1";
/// The account's organization and plan.
pub const PROFILE_PATH: &str = "/api/oauth/profile";
/// The reset program the grants belong to.
pub const PROGRAM: &str = "cedar_ember";

/// Windows a grant can clear; others upstream may add are dropped.
const RESET_WINDOWS: [&str; 3] = ["five_hour", "seven_day", "seven_day_overage_included"];

/// What the claim endpoint can answer.
const CLAIM_RESULTS: [&str; 6] =
    ["reset", "already_used", "not_limited", "cooldown", "ineligible", "unavailable"];

// ---- The account list ---------------------------------------------------------------

/// Requests in one of the proxy's recent-activity buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub time: String,
    pub ok: u64,
    pub failed: u64,
}

/// One window's use from the rate-limit headers the proxy saw last.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signal {
    /// Used, 0 to 1.
    pub used: f64,
    pub resets_at: Option<u64>,
}

/// One account in the proxy (`/credentials`'s `files[]`).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags the proxy reports side by side, not one state"
)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cred {
    pub auth_index: String,
    /// Its file name, for a tooltip.
    pub name: String,
    pub provider: String,
    /// Email, else label, note or name.
    pub label: String,
    pub email: Option<String>,
    pub disabled: bool,
    pub status: String,
    /// `status_message`, an API error body reduced to its message.
    pub status_message: String,
    pub cooldowns: usize,
    /// The proxy took it out of rotation at its subscription limit.
    pub quota_blocked: bool,
    /// When the proxy will try it again.
    pub retry_at: Option<u64>,
    /// The proxy says it can't route to it now (`unavailable`).
    pub unavailable: bool,
    /// It needs signing in again on the proxy (`requires_sign_in`).
    pub sign_in: bool,
    /// The code of the proxy's last token refresh error (`refresh_token_expired`).
    pub refresh_error: Option<String>,
    /// Why it's cooling down: each cooldown's `reason`, once.
    pub cooldown_reasons: Vec<String>,
    /// The 5-hour and 7-day windows from its last response's headers.
    pub five_hour: Option<Signal>,
    pub seven_day: Option<Signal>,
    pub ok: u64,
    pub failed: u64,
    /// The last 20 activity buckets.
    pub recent: Vec<Activity>,
}

impl Cred {
    /// The proxy isn't routing to it now (a cooldown, or blocked at its
    /// limit): what "Clear cooldown" is for.
    pub fn cooling(&self, now: u64) -> bool {
        !self.disabled
            && (self.quota_blocked
                || self.cooldowns > 0
                || self.retry_at.is_some_and(|t| t > now)
                || self.status.contains("cool"))
    }
}

/// The accounts in a `/credentials` answer. `None` if it isn't one.
pub fn credentials(body: &Value) -> Option<Vec<Cred>> {
    let files = body.get("files")?.as_array()?;
    let mut creds: Vec<Cred> =
        files.iter().map(cred).filter(|c| !c.auth_index.is_empty()).collect();
    creds.sort_by(|a, b| (&a.provider, &a.label).cmp(&(&b.provider, &b.label)));
    Some(creds)
}

fn cred(v: &Value) -> Cred {
    let recent = v
        .get("recent_requests")
        .and_then(Value::as_array)
        .map(|buckets| {
            let start = buckets.len().saturating_sub(20);
            buckets[start..]
                .iter()
                .map(|b| Activity {
                    time: text_of(b, "time"),
                    ok: whole(b.get("success")).unwrap_or(0),
                    failed: whole(b.get("failed")).unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    let signals = v.get("quota").and_then(|q| q.get("signals"));
    let email = Some(text_of(v, "email")).filter(|e| !e.is_empty());
    Cred {
        auth_index: first_of(v, &["auth_index", "authIndex"]),
        name: text_of(v, "name"),
        provider: first_of(v, &["provider", "type"]).to_lowercase(),
        label: first_of(v, &["email", "label", "note", "name"]),
        email,
        disabled: v.get("disabled").and_then(Value::as_bool).unwrap_or(false),
        status: text_of(v, "status").to_lowercase(),
        status_message: readable_message(&text_of(v, "status_message")),
        cooldowns: v.get("cooldowns").and_then(Value::as_array).map_or(0, Vec::len),
        quota_blocked: v.get("quota_blocked").and_then(Value::as_bool).unwrap_or(false),
        retry_at: retry_at(v),
        unavailable: v.get("unavailable").and_then(Value::as_bool).unwrap_or(false),
        sign_in: v.get("requires_sign_in").and_then(Value::as_bool).unwrap_or(false),
        refresh_error: v.get("refresh_error").map(|e| text_of(e, "code")).filter(|c| !c.is_empty()),
        cooldown_reasons: cooldown_reasons(v),
        five_hour: signals.and_then(|s| signal(s, "5h")),
        seven_day: signals.and_then(|s| signal(s, "7d")),
        ok: whole(v.get("success")).unwrap_or(0),
        failed: whole(v.get("failed")).unwrap_or(0),
        recent,
    }
}

/// A field as trimmed text (numbers written out); empty when missing.
fn text_of(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => {
            whole(Some(&Value::Number(*n))).map_or_else(|| n.to_string(), |n| n.to_string())
        }
        _ => String::new(),
    }
}

fn first_of(v: &Value, keys: &[&str]) -> String {
    keys.iter().map(|k| text_of(v, k)).find(|s| !s.is_empty()).unwrap_or_default()
}

/// A whole, non-negative number; anything else is unknown.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "checked whole, non-negative and below 2^53 first"
)]
pub fn whole(v: Option<&Value>) -> Option<u64> {
    v?.as_f64()
        .filter(|n| n.is_finite() && *n >= 0. && n.fract() == 0. && *n < 9e15)
        .map(|n| n as u64)
}

/// A status message that's an API error body → just its message.
fn readable_message(msg: &str) -> String {
    Value::parse(msg)
        .and_then(|v| {
            let e = v.get("error").unwrap_or(&v);
            e.get("message").and_then(Value::as_str).or_else(|| e.as_str()).map(str::to_owned)
        })
        .unwrap_or_else(|| msg.to_owned())
}

/// Each cooldown's `reason`, once, in the order the proxy lists them.
fn cooldown_reasons(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for reason in v
        .get("cooldowns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| text_of(c, "reason"))
        .filter(|r| !r.is_empty())
    {
        if !out.contains(&reason) {
            out.push(reason);
        }
    }
    out
}

impl Cred {
    /// Why the proxy can't send requests with it now, and until when.
    /// `None` when nothing stops it, or it's turned off (which readers see as
    /// not applicable).
    pub fn unavailability(&self, now: u64) -> Option<Unavailable> {
        if self.disabled {
            return None;
        }
        let mut reasons = Vec::new();
        let blocked = self.cooling(now) || self.unavailable;
        if blocked && !self.status_message.is_empty() {
            reasons.push(self.status_message.clone());
        }
        if self.sign_in {
            reasons.push(match &self.refresh_error {
                Some(code) => format!("Needs signing in again on the proxy ({code})"),
                None => "Needs signing in again on the proxy".to_owned(),
            });
        }
        if blocked && reasons.is_empty() {
            reasons.push(match self.cooldown_reasons.as_slice() {
                [] if self.unavailable => "The proxy marks it unavailable".to_owned(),
                [] => "Cooling down".to_owned(),
                why => format!("Cooling down ({})", why.join(", ")),
            });
        }
        if reasons.is_empty() {
            return None;
        }
        // Signing in needs the user: no time it comes back by itself.
        let until = self.retry_at.filter(|t| *t > now && !self.sign_in);
        Some(Unavailable { reasons, until, needs_user: self.sign_in })
    }
}

/// When the proxy uses a cooling-down account again: `next_retry_after`,
/// else the latest cooldown's `retry_at`.
fn retry_at(v: &Value) -> Option<u64> {
    let next = v.get("next_retry_after").and_then(Value::as_str).and_then(parse_iso);
    next.or_else(|| {
        v.get("cooldowns")?
            .as_array()?
            .iter()
            .filter_map(|c| c.get("retry_at")?.as_str().and_then(parse_iso))
            .max()
    })
}

/// `Anthropic-Ratelimit-Unified-<window>-Utilization` (a fraction) and
/// `-Reset` (Unix seconds), as strings or numbers.
fn signal(signals: &Value, window: &str) -> Option<Signal> {
    let num = |name: &str| -> Option<f64> {
        match signals.get(&format!("Anthropic-Ratelimit-Unified-{window}-{name}"))? {
            Value::String(s) => s.trim().parse().ok(),
            Value::Number(n) => Some(*n),
            _ => None,
        }
    };
    let used = num("Utilization").filter(|u| u.is_finite())?.clamp(0., 1.);
    let resets_at = num("Reset").and_then(|t| whole(Some(&Value::Number(t.trunc()))));
    Some(Signal { used, resets_at })
}

// ---- The api-call envelope ------------------------------------------------------------

/// How a request through `/requests/api-call` went.
#[derive(Clone, Debug, PartialEq)]
pub enum Relay {
    /// Upstream answered: its status and body (JSON, or the text as a string).
    Upstream(u16, Value),
    /// The proxy answered with an error of its own (status, message).
    Proxy(u16, String),
    /// No answer from the proxy (refused, timed out, not JSON).
    Failed(String),
}

/// Read `/requests/api-call`'s answer: `status` and `body` from the proxy,
/// or the transport's `error`.
pub fn relay(status: Option<u16>, body: &str, error: Option<&str>) -> Relay {
    if let Some(err) = error {
        return Relay::Failed(err.to_owned());
    }
    let Some(status) = status else { return Relay::Failed("No answer".into()) };
    if status != 200 {
        return Relay::Proxy(status, hal_sdk::http::status_error(status, body));
    }
    let Some(envelope) = Value::parse(body) else {
        return Relay::Failed("The proxy's answer wasn't JSON".into());
    };
    let Some(upstream) = whole(envelope.get("status_code")).and_then(|s| u16::try_from(s).ok())
    else {
        return Relay::Failed("The proxy's answer had no upstream status".into());
    };
    let body = match envelope.get("body") {
        Some(Value::String(s)) => Value::parse(s).unwrap_or_else(|| Value::String(s.clone())),
        Some(other) => other.clone(),
        None => Value::Null,
    };
    Relay::Upstream(upstream, body)
}

/// An upstream error, for people: "Anthropic said 429: …".
pub fn upstream_error(status: u16, body: &Value) -> String {
    let message = body
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(Value::as_str)
        .or_else(|| body.as_str())
        .map(|m| m.chars().take(200).collect::<String>());
    match message {
        Some(m) if !m.trim().is_empty() => format!("Anthropic said {status}: {}", m.trim()),
        _ => format!("Anthropic said {status}"),
    }
}

// ---- Usage ------------------------------------------------------------------------

/// What `/api/oauth/usage` says about one account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub buckets: Vec<Bucket>,
    pub balances: Vec<Balance>,
    /// The `cedar_ember` block; `None` when missing or malformed.
    pub grants: Option<Grants>,
}

/// The windows, extra usage and grants in a usage answer. `Err` when it
/// has no windows at all.
pub fn usage(body: &Value) -> Result<Usage, String> {
    let mut buckets = limit_buckets(body);
    if buckets.is_empty() {
        buckets = legacy_buckets(body);
    }
    if buckets.is_empty() {
        return Err("No usage windows in Anthropic's answer".into());
    }
    Ok(Usage {
        buckets,
        balances: extra_usage(body).into_iter().collect(),
        grants: body.get(PROGRAM).and_then(grants),
    })
}

const FIVE_HOURS: u64 = 5 * 3600;
const WEEK: u64 = 7 * 86_400;

/// A window from its share used (0–100) and reset.
fn bucket(id: String, label: String, used: f64, resets_at: Option<u64>) -> Bucket {
    let five = id == "five_hour";
    Bucket {
        window: Some(if five { "5h" } else { "weekly" }.to_owned()),
        window_secs: Some(if five { FIVE_HOURS } else { WEEK }),
        remaining: (1. - used.clamp(0., 100.) / 100.).clamp(0., 1.),
        resets_at,
        detail: None,
        resets_label: None,
        models: Vec::new(),
        id,
        label,
    }
}

fn reset_of(v: &Value) -> Option<u64> {
    match v.get("resets_at") {
        Some(Value::String(s)) => parse_iso(s),
        Some(n @ Value::Number(_)) => whole(Some(n)),
        _ => None,
    }
}

/// The `limits` list: `session`, `weekly_all`, and `weekly_scoped` ones per
/// model. Ids match the legacy keys (`five_hour`, `seven_day`,
/// `seven_day_<model>`), which is what grants' `clears` name.
fn limit_buckets(body: &Value) -> Vec<Bucket> {
    let Some(limits) = body.get("limits").and_then(Value::as_array) else { return Vec::new() };
    let mut out: Vec<(u8, Bucket)> = limits
        .iter()
        .filter_map(|l| {
            let used = l.get("percent")?.as_f64().filter(|p| p.is_finite())?;
            let kind = l.get("kind").and_then(Value::as_str).unwrap_or("");
            let model = l.get("scope").and_then(|s| s.get("model"));
            let name = model
                .and_then(|m| m.get("display_name").or_else(|| m.get("id")))
                .and_then(Value::as_str);
            let (order, id, label) = match (kind, name) {
                ("session", _) => (0, "five_hour".to_owned(), "5-hour".to_owned()),
                ("weekly_all", _) => (1, "seven_day".to_owned(), "Weekly".to_owned()),
                (_, Some(model)) => {
                    (2, format!("seven_day_{}", slug(model)), format!("Weekly · {model}"))
                }
                (other, None) if !other.is_empty() => (9, slug(other), other.replace('_', " ")),
                _ => return None,
            };
            Some((order, bucket(id, label, used, reset_of(l))))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    out.into_iter().map(|(_, b)| b).collect()
}

/// Older answers: `five_hour`, `seven_day`, `seven_day_<model>` objects.
fn legacy_buckets(body: &Value) -> Vec<Bucket> {
    let Some(fields) = body.as_object() else { return Vec::new() };
    let mut out: Vec<(u8, Bucket)> = fields
        .iter()
        // Dollar-denominated windows carry a limit_dollars.
        .filter(|(key, w)| {
            (key.as_str() == "five_hour" || key.starts_with("seven_day"))
                && w.get("limit_dollars").and_then(Value::as_f64).is_none()
        })
        .filter_map(|(key, w)| {
            let used = w.get("utilization")?.as_f64().filter(|p| p.is_finite())?;
            let (order, label) = legacy_label(key);
            Some((order, bucket(key.clone(), label, used, reset_of(w))))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    out.into_iter().map(|(_, b)| b).collect()
}

fn legacy_label(key: &str) -> (u8, String) {
    match key {
        "five_hour" => (0, "5-hour".into()),
        "seven_day" => (1, "Weekly".into()),
        "seven_day_opus" => (2, "Weekly · Opus".into()),
        "seven_day_sonnet" => (3, "Weekly · Sonnet".into()),
        "seven_day_oauth_apps" => (5, "Weekly · OAuth apps".into()),
        "seven_day_cowork" => (6, "Weekly · Cowork".into()),
        other => (9, other.replace('_', " ")),
    }
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect()
}

/// Extra usage (paid overage), when it's on and has a limit.
fn extra_usage(body: &Value) -> Option<Balance> {
    let spend = body.get("spend")?;
    if !spend.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let money = |m: &Value| -> Option<(f64, String)> {
        let minor = m.get("amount_minor")?.as_f64()?;
        let exponent = m.get("exponent").and_then(Value::as_f64).unwrap_or(2.);
        let currency = m.get("currency").and_then(Value::as_str).unwrap_or("").to_owned();
        Some((minor / 10f64.powf(exponent), currency))
    };
    let (used, currency) = money(spend.get("used")?)?;
    let (limit, _) = money(spend.get("limit")?)?;
    let used_share = spend
        .get("percent")
        .and_then(Value::as_f64)
        .map(|p| p / 100.)
        .unwrap_or(if limit > 0. { used / limit } else { 0. });
    let amount = |n: f64| format!("{n:.2} {currency}").trim().to_owned();
    Some(Balance {
        id: "extra_usage".into(),
        label: "Extra usage".into(),
        amount: Some(amount((limit - used).max(0.))),
        used: Some(amount(used)),
        limit: Some(amount(limit)),
        remaining: Some((1. - used_share).clamp(0., 1.)),
        ..Balance::default()
    })
}

// ---- Reset grants -----------------------------------------------------------------

/// A banked rate-limit reset Anthropic granted an account.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "upstream's flags, read as they come")]
pub struct Grant {
    pub id: String,
    pub label: String,
    pub left: u64,
    pub total: u64,
    pub starts_at: Option<u64>,
    pub ends_at: Option<u64>,
    /// The windows it clears (bucket ids).
    pub clears: Vec<String>,
    /// `weekly`, `session` or `full`.
    pub kind: String,
    /// A model reset that gives its share back to the weekly limit.
    pub gives_back_weekly: bool,
    pub paused: bool,
    pub usable_now: bool,
    pub requires_limit: bool,
    /// Use of each window it clears, to skip refilling an unused one.
    pub percent_used: Vec<f64>,
}

/// The `cedar_ember` block.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grants {
    pub eligible: bool,
    pub ineligible_reason: Option<String>,
    pub at_limit: bool,
    pub grants: Vec<Grant>,
    pub cooldown_until: Option<u64>,
}

/// Read the block. A malformed grant, a duplicate id or a bad time drops the
/// whole block, so a half-read one is never offered for spending.
pub fn grants(block: &Value) -> Option<Grants> {
    let eligible = block.get("eligible")?.as_bool()?;
    let time = |v: &Value, key: &str| -> Option<Option<u64>> {
        match v.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => parse_iso(s).map(Some),
            _ => None,
        }
    };
    // Missing flags default to the refusing side.
    let flag = |v: &Value, key: &str, default: bool| -> Option<bool> {
        match v.get(key) {
            None | Some(Value::Null) => Some(default),
            Some(b) => b.as_bool(),
        }
    };
    let mut grants: Vec<Grant> = Vec::new();
    let list = match block.get("grants") {
        None | Some(Value::Null) => &[][..],
        Some(list) => list.as_array()?.as_slice(),
    };
    for g in list {
        let id = g.get("id")?.as_str()?;
        if !valid_grant_id(id) || grants.iter().any(|x| x.id == id) {
            return None;
        }
        let (left, total) = (whole(g.get("resets_left"))?, whole(g.get("resets_total"))?);
        if left > total {
            return None;
        }
        let clears = match g.get("clears") {
            None | Some(Value::Null) => Vec::new(),
            Some(list) => {
                let list = list.as_array()?;
                RESET_WINDOWS
                    .iter()
                    .filter(|w| list.iter().any(|x| x.as_str() == Some(**w)))
                    .map(|w| (*w).to_owned())
                    .collect()
            }
        };
        let percent_used = match g.get("percent_used") {
            Some(Value::Object(map)) => map.values().filter_map(Value::as_f64).collect(),
            _ => Vec::new(),
        };
        grants.push(Grant {
            id: id.to_owned(),
            label: g.get("label").and_then(Value::as_str).map(safe_label).unwrap_or_default(),
            left,
            total,
            starts_at: time(g, "starts_at")?,
            ends_at: time(g, "ends_at")?,
            clears,
            kind: g.get("type").and_then(Value::as_str).unwrap_or("").to_owned(),
            gives_back_weekly: flag(g, "gives_back_weekly", false)?,
            paused: flag(g, "paused", false)?,
            usable_now: flag(g, "usable_now", false)?,
            requires_limit: flag(g, "use_requires_limit", true)?,
            percent_used,
        });
    }
    let reason = match block.get("ineligible_reason") {
        None | Some(Value::Null) => None,
        Some(r) => Some(r.as_str()?.replace('_', " ")),
    };
    Some(Grants {
        eligible,
        ineligible_reason: reason,
        at_limit: flag(block, "at_limit", false)?,
        grants,
        cooldown_until: time(block, "cooldown_until")?,
    })
}

/// A grant id as the claim endpoint takes it.
pub fn valid_grant_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A request id (the attempt id) as the claim endpoint takes it.
pub fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Upstream display text: control characters out, at most 120 characters.
fn safe_label(s: &str) -> String {
    let words: Vec<&str> =
        s.split(|c: char| c.is_control() || c.is_whitespace()).filter(|w| !w.is_empty()).collect();
    words.join(" ").chars().take(120).collect()
}

/// Why this grant can't be spent now, or `None` when it can.
pub fn blocker(status: &Grants, g: &Grant, now: u64) -> Option<String> {
    Some(if !status.eligible {
        match &status.ineligible_reason {
            Some(r) => format!("The account isn't eligible ({r})"),
            None => "The account isn't eligible".into(),
        }
    } else if g.left == 0 {
        "None left".into()
    } else if g.paused {
        "Paused".into()
    } else if !g.usable_now {
        "Not usable right now".into()
    } else if g.starts_at.is_some_and(|t| t > now) {
        "Not started yet".into()
    } else if g.ends_at.is_some_and(|t| t <= now) {
        "Expired".into()
    } else if g.requires_limit && !status.at_limit {
        "Only at a limit".into()
    } else if let Some(t) = status.cooldown_until.filter(|t| *t > now) {
        format!("Resets cool down until {}", local_time(t))
    } else if g.gives_back_weekly
        && !g.percent_used.is_empty()
        && g.percent_used.iter().all(|p| *p == 0.)
    {
        "No usage to reset".into()
    } else {
        return None;
    })
}

/// What to call a grant.
pub fn grant_kind(g: &Grant) -> &'static str {
    match g.kind.as_str() {
        _ if g.gives_back_weekly => "Model reset",
        "weekly" => "Weekly reset",
        "session" => "5-hour reset",
        "full" => "Full reset",
        _ => "Reset",
    }
}

// ---- Profile ------------------------------------------------------------------------

/// What `/api/oauth/profile` says: the organization (lower case) and plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub org: Option<String>,
    pub plan: Option<String>,
}

pub fn profile(body: &Value) -> Profile {
    let org = body.get("organization");
    let uuid = org
        .and_then(|o| o.get("uuid"))
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .filter(|u| is_uuid(u));
    Profile { org: uuid, plan: plan(body) }
}

/// The plan, as the proxy's panel reads it: Team, Max 20x, Max 5x, Max,
/// Pro or Free.
fn plan(body: &Value) -> Option<String> {
    let org = body.get("organization");
    let org_text =
        |k: &str| org.and_then(|o| o.get(k)).and_then(Value::as_str).map(str::to_lowercase);
    if org_text("organization_type").as_deref() == Some("claude_team")
        && org_text("subscription_status").as_deref() == Some("active")
    {
        return Some("Team".into());
    }
    let tier = org_text("rate_limit_tier").unwrap_or_default();
    if tier.ends_with("claude_max_20x") {
        return Some("Max 20x".into());
    }
    if tier.ends_with("claude_max_5x") {
        return Some("Max 5x".into());
    }
    let flag = |k: &str| body.get("account").and_then(|a| a.get(k)).and_then(Value::as_bool);
    match (flag("has_claude_max"), flag("has_claude_pro")) {
        (Some(true), _) => Some("Max".into()),
        (_, Some(true)) => Some("Pro".into()),
        (Some(false), Some(false)) => Some("Free".into()),
        _ => None,
    }
}

pub fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

// ---- The claim ------------------------------------------------------------------------

/// How a claim (`reset_rate_limits`) went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub state: AttemptState,
    pub message: String,
}

/// Settle a claim from what came back. `retry`: this was "Check again"
/// with an earlier attempt's key, so a refusal now doesn't prove the first
/// send wasn't spent: it stays unknown.
pub fn claim_outcome(relay: &Relay, retry: bool) -> Outcome {
    let outcome = |state, message: &str| Outcome { state, message: message.to_owned() };
    let unknown = |why: &str| Outcome {
        state: AttemptState::Unknown,
        message: format!("{why}. It may have gone through: check again (same request) or refresh."),
    };
    let (state, message) = match relay {
        // The proxy turns away a bad request before sending anything; a
        // server error (502 "request failed") may come after it sent.
        Relay::Proxy(status, why) if (400..500).contains(status) => {
            (AttemptState::Failed, format!("Not sent: {why}"))
        }
        Relay::Proxy(_, why) => return unknown(&format!("The proxy failed: {why}")),
        Relay::Failed(why) => return unknown(&format!("No answer from the proxy ({why})")),
        Relay::Upstream(429, _) => {
            (AttemptState::Failed, "Too many requests; nothing was spent".into())
        }
        Relay::Upstream(401 | 403, _) => (
            AttemptState::Failed,
            "Anthropic refused the account's token; nothing was spent".into(),
        ),
        Relay::Upstream(status @ 200..300, body) => {
            let result = body.get("result").and_then(Value::as_str);
            match result.filter(|r| CLAIM_RESULTS.contains(r)) {
                Some("reset") => return outcome(AttemptState::Reset, "Limits reset"),
                Some("already_used") => {
                    let message = if retry {
                        "Already used: likely by the first try of this attempt"
                    } else {
                        "This reset was already used"
                    };
                    return outcome(AttemptState::AlreadyUsed, message);
                }
                Some("not_limited") => {
                    (AttemptState::NothingToReset, "The account isn't at a limit".into())
                }
                Some("cooldown") => {
                    (AttemptState::Cooldown, "Resets are cooling down for this account".into())
                }
                Some("ineligible") => {
                    (AttemptState::Ineligible, "The account isn't eligible".into())
                }
                Some(_) => (AttemptState::Failed, "Resets are unavailable right now".into()),
                None => return unknown(&format!("Anthropic answered {status} without a result")),
            }
        }
        Relay::Upstream(status, body) => return unknown(&upstream_error(*status, body)),
    };
    if retry {
        return unknown(&format!("The check was refused ({message})"));
    }
    Outcome { state, message }
}

// ---- The subscription_only note ------------------------------------------------------

/// What to say before clearing an account's cooldown, from what the proxy
/// knew just before: clearing keeps the last rate-limit headers, and the
/// proxy's `subscription_only` guard refuses from those.
pub fn cooldown_warning(cred: &Cred, now: u64) -> Option<String> {
    let reset = [cred.five_hour, cred.seven_day]
        .into_iter()
        .flatten()
        .filter(|s| s.used >= 0.95 && s.resets_at.is_some_and(|t| t > now))
        .filter_map(|s| s.resets_at)
        .max();
    if cred.status_message.contains("subscription_only") {
        let until = reset.or(cred.retry_at).map(local_time);
        return Some(match until {
            Some(t) => format!(
                "The proxy refuses this account under subscription_only until {t}; clearing its \
                 cooldown doesn't change that."
            ),
            None => "The proxy refuses this account under subscription_only; clearing its \
                     cooldown doesn't change that."
                .into(),
        });
    }
    reset.map(|t| {
        format!(
            "The proxy may skip this account until {} if it's subscription_only.",
            local_time(t)
        )
    })
}

// ---- Times ------------------------------------------------------------------------

/// A moment as local "Wed 08:00".
pub fn local_time(t: u64) -> String {
    let local = i64::try_from(t).unwrap_or(i64::MAX).saturating_add(utc_offset());
    clock(local)
}

/// The Mac's offset from UTC, in seconds (UTC in unit tests: no host there).
fn utc_offset() -> i64 {
    if cfg!(test) { 0 } else { i64::from(hal_sdk::host::utc_offset()) }
}

fn clock(local: i64) -> String {
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"]
        [usize::try_from(days.rem_euclid(7)).unwrap_or(0)];
    format!("{weekday} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// "2026-11-22T14:00:00.123+00:00" (or "…Z") → Unix seconds; `None` for
/// anything else or a time before 1970.
pub fn parse_iso(s: &str) -> Option<u64> {
    let s = s.trim();
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let rest = s.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.as_bytes().first() {
        None | Some(b'Z' | b'z') => 0,
        Some(&sign) => {
            let oh: i64 = rest.get(1..3)?.parse().ok()?;
            let om: i64 = rest.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0);
            let total = oh * 3600 + om * 60;
            if sign == b'-' { -total } else { total }
        }
    };
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + sec - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(s: &str) -> Value {
        Value::parse(s).unwrap()
    }

    #[test]
    fn iso_dates() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-11-22T12:00:00.123456+00:00"), Some(1_795_348_800));
        assert_eq!(parse_iso("2026-11-22T14:00:00+02:00"), Some(1_795_348_800));
        assert_eq!(parse_iso("2026-11-22T06:00:00-06:00"), Some(1_795_348_800));
        assert_eq!(parse_iso("yesterday"), None);
        assert_eq!(parse_iso("1960-01-01T00:00:00Z"), None);
        assert_eq!(clock(0), "Thu 00:00");
    }

    /// Two accounts as the proxy (8.1.4) lists them, trimmed.
    const CREDENTIALS: &str = r#"{"files": [
        {"auth_index": "87ade3d8f9dd8ae8", "provider": "claude", "email": "b@example.com",
         "name": "claude-b.json", "disabled": false, "status": "error", "quota_blocked": true,
         "status_message": "{\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Subscription usage for this account is at its limit until 2026-12-02T08:00:00-06:00; extra usage is disabled by subscription_only.\"}}",
         "next_retry_after": "2026-12-02T08:00:00.005121-06:00", "cooldowns": [],
         "success": 120, "failed": 3, "recent_requests": [{"time": "10:00", "success": 4, "failed": 1}],
         "quota": {"signals": {"Anthropic-Ratelimit-Unified-5h-Reset": "1795933200",
            "Anthropic-Ratelimit-Unified-5h-Utilization": "0.79",
            "Anthropic-Ratelimit-Unified-7d-Reset": "1796220000",
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95"}}},
        {"auth_index": "1d437a9d320c98eb", "type": "claude", "email": "a@example.com",
         "disabled": false, "status": "active", "status_message": "", "quota": {"signals": {}}},
        {"provider": "codex", "email": "no-index@example.com"}
    ]}"#;

    #[test]
    fn reads_the_account_list() {
        let creds = credentials(&json(CREDENTIALS)).unwrap();
        assert_eq!(creds.len(), 2, "an account without an auth index is skipped");
        let (a, b) = (&creds[0], &creds[1]);
        assert_eq!((a.label.as_str(), a.provider.as_str()), ("a@example.com", "claude"));
        assert!(!a.cooling(0));
        assert_eq!(b.email.as_deref(), Some("b@example.com"));
        assert!(b.status_message.starts_with("Subscription usage"));
        assert_eq!(b.retry_at, parse_iso("2026-12-02T14:00:00Z"));
        assert_eq!(b.five_hour, Some(Signal { used: 0.79, resets_at: Some(1_795_933_200) }));
        assert_eq!(b.seven_day.map(|s| s.used), Some(0.95));
        assert_eq!((b.ok, b.failed, b.recent.len()), (120, 3, 1));
        assert!(b.cooling(0));
        assert_eq!(credentials(&json("[]")), None);
    }

    /// An account at its limit whose sign-in also expired, as the proxy
    /// (8.1.4) lists it, trimmed; and one that's fine.
    const SIGNED_OUT: &str = r#"{"files": [
        {"auth_index": "c0ffee0000000001", "provider": "claude", "email": "work@example.com",
         "priority": 10, "status": "error", "unavailable": true, "requires_sign_in": true,
         "quota_blocked": false,
         "status_message": "{\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Subscription usage for this account is at its limit until 2026-12-04T13:10:00-06:00; extra usage is disabled by subscription_only.\"}}",
         "next_retry_after": "2026-12-04T13:10:00.002837-06:00",
         "recovery_stage": "sign_in_required",
         "refresh_error": {"code": "refresh_token_expired", "http_status": 400,
                           "message": "token refresh failed"},
         "cooldowns": [
            {"reason": "credential_quota", "remaining_seconds": 7403,
             "retry_at": "2026-12-04T19:10:00.002837Z", "scope": "credential"},
            {"reason": "quota", "http_status": 429, "remaining_seconds": 7403,
             "retry_at": "2026-12-04T19:10:00.002837Z", "scope": "model"},
            {"reason": "credential_quota", "remaining_seconds": 7403,
             "retry_at": "2026-12-04T19:10:00.002837Z", "scope": "model"}]},
        {"auth_index": "c0ffee0000000002", "provider": "claude", "email": "home@example.com",
         "priority": 0, "status": "active", "unavailable": false, "requires_sign_in": false,
         "cooldowns": [], "refresh_error": null}
    ]}"#;

    #[test]
    fn reads_why_an_account_is_unavailable() {
        let creds = credentials(&json(SIGNED_OUT)).unwrap();
        let (home, work) = (&creds[0], &creds[1]);
        assert_eq!(home.label, "home@example.com");
        assert_eq!(home.unavailability(0), None);
        assert!(work.unavailable);
        assert!(work.sign_in);
        assert_eq!(work.refresh_error.as_deref(), Some("refresh_token_expired"));
        assert_eq!(work.cooldown_reasons, ["credential_quota", "quota"]);
        let now = parse_iso("2026-12-04T17:00:00Z").unwrap();
        let why = work.unavailability(now).unwrap();
        assert_eq!(why.reasons.len(), 2, "{why:?}");
        assert!(why.reasons[0].starts_with("Subscription usage for this account is at its limit"));
        assert_eq!(why.reasons[1], "Needs signing in again on the proxy (refresh_token_expired)");
        assert_eq!((why.until, why.needs_user), (None, true), "signing in needs the user");

        // Signed in again but still cooling: back at the retry time.
        let mut cooling = work.clone();
        cooling.sign_in = false;
        cooling.status_message.clear();
        let why = cooling.unavailability(now).unwrap();
        assert_eq!(why.reasons, ["Cooling down (credential_quota, quota)"]);
        assert_eq!(why.until, parse_iso("2026-12-04T19:10:00Z"));
        assert!(!why.needs_user);
        // Past the retry time with nothing else: available.
        cooling.unavailable = false;
        cooling.cooldowns = 0;
        cooling.status.clear();
        assert_eq!(cooling.unavailability(parse_iso("2026-12-05T00:00:00Z").unwrap()), None);
        // Turned off: not applicable, not unavailable.
        let mut off = work.clone();
        off.disabled = true;
        assert_eq!(off.unavailability(now), None);
    }

    #[test]
    fn cooldown_warnings() {
        let creds = credentials(&json(CREDENTIALS)).unwrap();
        let now = 1_795_900_000;
        let firm = cooldown_warning(&creds[1], now).unwrap();
        assert!(firm.contains("refuses this account under subscription_only"), "{firm}");
        // No guard named, but the 7-day window is at 95% until later.
        let mut quiet = creds[1].clone();
        quiet.status_message = "rate limited".into();
        assert!(cooldown_warning(&quiet, now).unwrap().contains("may skip this account"));
        // Once that reset has passed, nothing to say.
        assert_eq!(cooldown_warning(&quiet, 1_796_300_000), None);
        assert_eq!(cooldown_warning(&creds[0], now), None);
    }

    #[test]
    fn envelopes() {
        let ok =
            relay(Some(200), r#"{"status_code": 200, "header": {}, "body": "{\"a\": 1}"}"#, None);
        assert_eq!(ok, Relay::Upstream(200, json(r#"{"a": 1}"#)));
        let text = relay(Some(200), r#"{"status_code": 502, "body": "Bad gateway"}"#, None);
        assert_eq!(text, Relay::Upstream(502, Value::String("Bad gateway".into())));
        assert!(matches!(relay(Some(401), r#"{"error": "bad key"}"#, None), Relay::Proxy(401, _)));
        assert!(matches!(relay(None, "", Some("timed out")), Relay::Failed(_)));
        assert!(matches!(relay(Some(200), "nope", None), Relay::Failed(_)));
        assert!(matches!(relay(Some(200), r#"{"body": "{}"}"#, None), Relay::Failed(_)));
    }

    /// Anthropic's usage answer for an account at 95% of its week (2026-11-30).
    const USAGE: &str = r#"{
        "five_hour": {"utilization": 0.0, "resets_at": null, "limit_dollars": null},
        "seven_day": {"utilization": 95.0, "resets_at": "2026-12-02T14:00:00.187752+00:00"},
        "seven_day_opus": null, "iguana_necktie": null,
        "cedar_ember": {"eligible": true, "ineligible_reason": null, "at_limit": false,
          "grants": [{"id": "full-reset-2611", "label": "One full limit reset\n(November 2026)",
            "resets_total": 1, "resets_left": 1, "starts_at": "2026-11-10T21:30:00+00:00",
            "ends_at": "2026-12-10T22:00:00+00:00",
            "clears": ["five_hour", "seven_day", "seven_day_overage_included", "future_window"],
            "paused": false, "usable_now": true, "use_requires_limit": false,
            "percent_used": {"five_hour": 0, "seven_day": 95}, "type": "full",
            "gives_back_weekly": false}],
          "cooldown_until": null},
        "limits": [
          {"kind": "session", "percent": 0, "resets_at": null},
          {"kind": "weekly_all", "percent": 95, "resets_at": "2026-12-02T14:00:00.187752+00:00"},
          {"kind": "weekly_scoped", "percent": 40, "resets_at": null,
           "scope": {"model": {"id": "fable", "display_name": "Fable"}}}
        ],
        "spend": {"enabled": true, "used": {"amount_minor": 2500, "currency": "USD"},
                  "limit": {"amount_minor": 10000, "currency": "USD"}}
    }"#;

    #[test]
    fn reads_usage_windows_grants_and_extra_usage() {
        let usage = usage(&json(USAGE)).unwrap();
        let ids: Vec<&str> = usage.buckets.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "seven_day", "seven_day_fable"]);
        let week = &usage.buckets[1];
        assert!((week.remaining - 0.05).abs() < 1e-9);
        assert_eq!(week.resets_at, parse_iso("2026-12-02T14:00:00Z"));
        assert_eq!((week.window.as_deref(), week.window_secs), (Some("weekly"), Some(WEEK)));
        assert_eq!(usage.buckets[2].label, "Weekly · Fable");
        let extra = &usage.balances[0];
        assert_eq!(extra.used.as_deref(), Some("25.00 USD"));
        assert_eq!(extra.remaining, Some(0.75));
        let grants = usage.grants.unwrap();
        let g = &grants.grants[0];
        assert_eq!(g.label, "One full limit reset (November 2026)");
        assert_eq!(g.clears, ["five_hour", "seven_day", "seven_day_overage_included"]);
        assert_eq!(grant_kind(g), "Full reset");
        let now = parse_iso("2026-11-30T12:00:00Z").unwrap();
        assert_eq!(blocker(&grants, g, now), None);
        assert_eq!(
            blocker(&grants, g, parse_iso("2026-12-11T00:00:00Z").unwrap()).as_deref(),
            Some("Expired")
        );
    }

    #[test]
    fn legacy_usage_and_no_windows() {
        let legacy = json(
            r#"{"five_hour": {"utilization": 50, "resets_at": "2026-11-30T15:00:00Z"},
                "seven_day_sonnet": {"utilization": 10}, "seven_day_cash": {"utilization": 1, "limit_dollars": 5}}"#,
        );
        let ids: Vec<String> = usage(&legacy).unwrap().buckets.into_iter().map(|b| b.id).collect();
        assert_eq!(ids, ["five_hour", "seven_day_sonnet"]);
        assert!(usage(&json(r#"{"cedar_ember": null}"#)).is_err());
    }

    #[test]
    fn malformed_grant_blocks_are_dropped() {
        let block = |grant: &str| {
            json(&format!(r#"{{"eligible": true, "at_limit": false, "grants": [{grant}]}}"#))
        };
        // Missing usability flags refuse.
        let g = grants(&block(r#"{"id": "x", "resets_total": 1, "resets_left": 1}"#)).unwrap();
        assert_eq!(blocker(&g, &g.grants[0], 0).as_deref(), Some("Not usable right now"));
        for bad in [
            r#"{"id": "Bad Id", "resets_total": 1, "resets_left": 1}"#,
            r#"{"id": "x", "resets_total": 1, "resets_left": 2}"#,
            r#"{"id": "x", "resets_total": 1, "resets_left": 1, "ends_at": "soon"}"#,
            r#"{"id": "x", "resets_total": 1, "resets_left": 1, "paused": "no"}"#,
        ] {
            assert_eq!(grants(&block(bad)), None, "{bad}");
        }
        assert_eq!(grants(&json(r#"{"grants": []}"#)), None, "no eligible flag");
    }

    #[test]
    fn profiles() {
        let team = json(
            r#"{"organization": {"uuid": "086BCA5F-52EF-42F1-8EFF-F5931B43B2C9",
                "organization_type": "claude_team", "subscription_status": "active"}}"#,
        );
        let p = profile(&team);
        assert_eq!(p.org.as_deref(), Some("086bca5f-52ef-42f1-8eff-f5931b43b2c9"));
        assert_eq!(p.plan.as_deref(), Some("Team"));
        let max = json(
            r#"{"organization": {"uuid": "../x", "rate_limit_tier": "default_claude_max_20x"}}"#,
        );
        assert_eq!(profile(&max), Profile { org: None, plan: Some("Max 20x".into()) });
        let pro = json(r#"{"account": {"has_claude_max": false, "has_claude_pro": true}}"#);
        assert_eq!(profile(&pro).plan.as_deref(), Some("Pro"));
        assert_eq!(profile(&json("{}")).plan, None);
    }

    #[test]
    fn claim_outcomes() {
        let up = |status, body: &str| Relay::Upstream(status, json(body));
        let state = |relay: &Relay, retry| claim_outcome(relay, retry).state;
        assert_eq!(state(&up(200, r#"{"result": "reset"}"#), false), AttemptState::Reset);
        assert_eq!(state(&up(200, r#"{"result": "reset"}"#), true), AttemptState::Reset);
        assert_eq!(
            state(&up(200, r#"{"result": "already_used"}"#), false),
            AttemptState::AlreadyUsed
        );
        assert_eq!(
            state(&up(200, r#"{"result": "not_limited"}"#), false),
            AttemptState::NothingToReset
        );
        assert_eq!(state(&up(200, r#"{"result": "cooldown"}"#), false), AttemptState::Cooldown);
        assert_eq!(state(&up(200, r#"{"result": "ineligible"}"#), false), AttemptState::Ineligible);
        assert_eq!(state(&up(200, r#"{"result": "unavailable"}"#), false), AttemptState::Failed);
        // Refusals that prove nothing was spent.
        assert_eq!(state(&up(429, "{}"), false), AttemptState::Failed);
        assert_eq!(state(&up(401, "{}"), false), AttemptState::Failed);
        assert_eq!(state(&up(403, "{}"), false), AttemptState::Failed);
        assert_eq!(state(&Relay::Proxy(400, "invalid body".into()), false), AttemptState::Failed);
        // Anything else may have gone through.
        for unknown in [
            up(200, r#"{"result": "maybe"}"#),
            up(200, "{}"),
            up(500, "{}"),
            Relay::Proxy(502, "request failed".into()),
            Relay::Failed("timed out".into()),
        ] {
            assert_eq!(state(&unknown, false), AttemptState::Unknown, "{unknown:?}");
        }
        // Checking again: a refusal doesn't prove the first send wasn't spent.
        assert_eq!(state(&up(429, "{}"), true), AttemptState::Unknown);
        assert_eq!(state(&up(200, r#"{"result": "not_limited"}"#), true), AttemptState::Unknown);
    }

    #[test]
    fn ids() {
        assert!(is_uuid("086bca5f-52ef-42f1-8eff-f5931b43b2c9"));
        assert!(!is_uuid("086bca5f-52ef-42f1-8eff-f5931b43b2c"));
        assert!(!is_uuid("../../x"));
        assert!(valid_grant_id("full-reset-2611"));
        assert!(!valid_grant_id("Full"));
        assert!(valid_request_id("a1B2_c-3"));
        assert!(!valid_request_id("a b"));
        assert!(!valid_request_id(&"x".repeat(65)));
    }
}
