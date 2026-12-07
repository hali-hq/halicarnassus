//! `hal quota` (`hal call hal.usage quota`): every account's allowance, as
//! text for people or JSON for agents choosing a provider before starting
//! work. It reads what emitters published on `hal.allowance/v1`, the same
//! readings the Allowance tab draws, and never guesses: a source that can't
//! be read says so, with its last reading (and how old it is) when it has one.

use std::collections::HashMap;
use std::fmt::Write as _;

use hal_sdk::{
    allowance::{self, Bucket, Emitted, Offer, OfferKind, Resets, Source, State},
    json::{Persist, Value},
};

use super::{
    model::{OfferCopy, group_by_provider, live_tightest, normalize_provider, offer_default_name},
    resets::count_label,
};

/// A window this far down (or lower) makes an account `low`.
const LOW: f64 = 0.10;

/// `quota`'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Options {
    /// JSON instead of text.
    pub json: bool,
    /// Ask emitters to read stale sources again first (fire-and-forget: the
    /// report shows what's published now, `refreshing` while that runs).
    pub refresh: bool,
}

pub(crate) const USAGE: &str = "Usage: quota [--json] [--refresh]";

impl Options {
    pub(crate) fn parse(args: &[String]) -> Result<Options, String> {
        let mut options = Options::default();
        for arg in args {
            match arg.as_str() {
                "--json" => options.json = true,
                "--refresh" => options.refresh = true,
                other => return Err(format!("Unknown argument “{other}”. {USAGE}")),
            }
        }
        Ok(options)
    }
}

/// Where an account stands, for choosing where work goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// Usable, every window above [`LOW`].
    Available,
    /// Usable, but a window is at or below [`LOW`].
    Low,
    /// A window is used up.
    Exhausted,
    /// The emitter says requests can't use it now (a cooldown, a sign-in).
    Unavailable,
    /// No reading to go by: never read, or reading it failed.
    Unknown,
    /// Something needs setting up before it can be read.
    NeedsSetup,
}

impl Status {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Status::Available => "available",
            Status::Low => "low",
            Status::Exhausted => "exhausted",
            Status::Unavailable => "unavailable",
            Status::Unknown => "unknown",
            Status::NeedsSetup => "needs-setup",
        }
    }

    /// Requests can go to it now, as far as its reading says.
    fn usable(self) -> bool {
        matches!(self, Status::Available | Status::Low)
    }
}

/// One account's status at `now`, from its reading. Never a guess: a read
/// that failed, or windows that all reset since the reading, are `Unknown`
/// (the report still shows the last reading and its age).
pub(crate) fn status(source: &Source, now: u64) -> Status {
    match &source.state {
        State::NeedsSetup(_) => return Status::NeedsSetup,
        // Readers list these apart; as a status, nothing to go by.
        State::NotApplicable(_) => return Status::Unknown,
        _ => {}
    }
    if let Some(u) = &source.unavailable
        && (u.needs_user || u.until.is_none_or(|t| t > now))
    {
        return Status::Unavailable;
    }
    if matches!(source.state, State::Error(_)) {
        return Status::Unknown;
    }
    let Some(tightest) = live_tightest(source, now) else {
        return Status::Unknown;
    };
    if tightest.remaining <= 0. {
        Status::Exhausted
    } else if tightest.remaining <= LOW {
        Status::Low
    } else {
        Status::Available
    }
}

/// The whole report, for `now` (Unix seconds).
pub(crate) fn report(emitted: &[Emitted], names: &HashMap<String, String>, now: u64) -> Value {
    let groups = group_by_provider(emitted, names);
    let mut providers: Vec<Value> = groups
        .iter()
        .map(|group| {
            let accounts: Vec<Value> = group.live.iter().map(|e| account(e, now)).collect();
            let (usable, known) = verdict(&group.live, now);
            let not_applicable: Vec<Value> = group
                .not_applicable
                .iter()
                .map(|e| {
                    obj([
                        ("plugin", e.plugin.to_json()),
                        ("source", e.source.id.to_json()),
                        ("account", e.source.account.to_json()),
                        ("origin", e.source.origin.to_json()),
                        (
                            "why",
                            state_parts(&e.source.state).1.map(text_value).unwrap_or(Value::Null),
                        ),
                    ])
                })
                .collect();
            obj([
                ("provider", group.provider.to_json()),
                ("name", group.title.to_json()),
                // `null`: no account could be read, so it isn't known.
                ("available", if known { (usable > 0).to_json() } else { Value::Null }),
                ("usable_accounts", usable.to_json()),
                ("accounts", Value::Array(accounts)),
                ("not_applicable", Value::Array(not_applicable)),
            ])
        })
        .collect();
    // Providers that publish no allowance at all.
    for (provider, name) in silent(names, &groups) {
        providers.push(obj([
            ("provider", provider.to_json()),
            ("name", text_value(name)),
            ("available", Value::Null),
            ("usable_accounts", 0usize.to_json()),
            ("accounts", Value::Array(Vec::new())),
            ("not_applicable", Value::Array(Vec::new())),
            ("note", text_value("Publishes no quota")),
        ]));
    }
    let refreshing = emitted.iter().any(|e| e.source.state == State::Refreshing);
    obj([
        ("now", now.to_json()),
        ("refreshing", refreshing.to_json()),
        ("providers", Value::Array(providers)),
    ])
}

fn account(e: &Emitted, now: u64) -> Value {
    let s = &e.source;
    let (kind, message) = state_parts(&s.state);
    let windows: Vec<Value> =
        s.buckets().map(|(group, b)| window(&group.label, b, s.fetched_at, now)).collect();
    let unavailable = s.unavailable.as_ref().map_or(Value::Null, |u| {
        obj([
            ("reasons", u.reasons.to_json()),
            ("until", u.until.to_json()),
            ("until_in_secs", u.until.map(|t| t.saturating_sub(now)).to_json()),
            ("needs_user", u.needs_user.to_json()),
        ])
    });
    obj([
        ("plugin", e.plugin.to_json()),
        ("source", s.id.to_json()),
        ("account", s.account.to_json()),
        ("origin", s.origin.to_json()),
        ("plan", s.plan.to_json()),
        ("active_route", s.active_route.to_json()),
        ("status", text_value(status(s, now).name())),
        ("state", text_value(kind)),
        ("state_message", message.map(text_value).unwrap_or(Value::Null)),
        ("fetched_at", s.fetched_at.to_json()),
        ("age_secs", s.fetched_at.map(|t| now.saturating_sub(t)).to_json()),
        ("unavailable", unavailable),
        ("windows", Value::Array(windows)),
        (
            "balances",
            Value::Array(
                s.balances
                    .iter()
                    .map(|b| {
                        obj([
                            ("label", b.label.to_json()),
                            ("amount", b.amount.to_json()),
                            ("used", b.used.to_json()),
                            ("limit", b.limit.to_json()),
                            ("remaining_percent", b.remaining.map(pct).to_json()),
                            ("unlimited", b.unlimited.to_json()),
                            ("resets_at", b.resets_at.to_json()),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("badges", s.badges.iter().map(|b| b.label.clone()).collect::<Vec<_>>().to_json()),
        ("notes", s.notes.to_json()),
        ("resets", s.resets.as_ref().map_or(Value::Null, |r| resets_json(r, now))),
    ])
}

fn resets_json(r: &Resets, now: u64) -> Value {
    let offers: Vec<Value> = r.offers.iter().map(|o| offer_json(r, o, now)).collect();
    let attempt = r.attempt.as_ref().map_or(Value::Null, |a| {
        obj([
            ("offer", a.offer.to_json()),
            ("id", a.id.to_json()),
            ("state", text_value(a.state.as_str())),
            ("open", a.state.is_open().to_json()),
            ("at", a.at.to_json()),
            ("age_secs", (a.at > 0).then(|| now.saturating_sub(a.at)).to_json()),
            ("message", a.message.to_json()),
        ])
    });
    obj([
        ("understood", r.understood().to_json()),
        ("can_start", r.can_start().to_json()),
        ("offers", Value::Array(offers)),
        ("attempt", attempt),
    ])
}

fn offer_json(r: &Resets, o: &Offer, now: u64) -> Value {
    let expired = o.expires_at.is_some_and(|t| t <= now);
    obj([
        ("id", o.id.to_json()),
        ("label", o.label.to_json()),
        ("kind", o.kind.to_json()),
        ("clears", o.clears.to_json()),
        ("left", o.left.to_json()),
        ("total", o.total.to_json()),
        ("expires_at", o.expires_at.to_json()),
        ("expires_in_secs", o.expires_at.map(|t| t.saturating_sub(now)).to_json()),
        ("expired", expired.to_json()),
        ("usable_now", (r.can_reset(o) && !expired).to_json()),
        ("why_not", o.why_not.to_json()),
        ("detail", o.detail.to_json()),
    ])
}

fn window(group: &str, b: &Bucket, fetched_at: Option<u64>, now: u64) -> Value {
    obj([
        ("group", text_value(group)),
        ("id", b.id.to_json()),
        ("label", b.label.to_json()),
        ("window", b.window.to_json()),
        ("window_secs", b.window_secs.to_json()),
        ("remaining_percent", pct(b.remaining).to_json()),
        ("used_percent", pct(1. - b.remaining).to_json()),
        ("resets_at", b.resets_at.to_json()),
        ("resets_in_secs", b.resets_at.map(|t| t.saturating_sub(now)).to_json()),
        ("resets_label", b.resets_label.to_json()),
        // It reset after this reading: what's left now isn't known.
        ("window_passed", b.window_passed(fetched_at, now).to_json()),
        ("detail", b.detail.to_json()),
    ])
}

/// A share as a percentage, to one decimal.
fn pct(share: f64) -> f64 {
    (share.clamp(0., 1.) * 1000.).round() / 10.
}

fn text_value(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn obj<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn state_parts(state: &State) -> (&'static str, Option<&str>) {
    match state {
        State::Idle => ("idle", None),
        State::Refreshing => ("refreshing", None),
        State::Ok => ("ok", None),
        State::Error(m) => ("error", Some(m)),
        State::NotApplicable(m) => ("not-applicable", Some(m)),
        State::NeedsSetup(m) => ("needs-setup", Some(m)),
    }
}

/// How many of a provider's accounts are usable, and whether any could be
/// judged at all.
fn verdict(live: &[Emitted], now: u64) -> (usize, bool) {
    let usable = live.iter().filter(|e| status(&e.source, now).usable()).count();
    let known = live.iter().any(|e| status(&e.source, now) != Status::Unknown);
    (usable, known)
}

/// Providers that publish no allowance at all: `(provider, name)`, sorted.
fn silent<'a>(
    names: &'a HashMap<String, String>,
    groups: &[super::model::ProviderGroup],
) -> Vec<(String, &'a str)> {
    let mut out: Vec<(String, &str)> = names
        .iter()
        .map(|(id, name)| (normalize_provider(id), name.as_str()))
        .filter(|(provider, _)| !groups.iter().any(|g| &g.provider == provider))
        .collect();
    out.sort();
    out
}

// ---- Text ----------------------------------------------------------------------------

/// The report for people: the same facts as [`report`].
#[expect(clippy::let_underscore_must_use, reason = "writing to a String can't fail")]
pub(crate) fn text(emitted: &[Emitted], names: &HashMap<String, String>, now: u64) -> String {
    let groups = group_by_provider(emitted, names);
    let silent = silent(names, &groups);
    if groups.is_empty() && silent.is_empty() {
        return "No provider publishes a quota.".to_owned();
    }
    let mut out = String::new();
    for group in &groups {
        let (usable, known) = verdict(&group.live, now);
        let verdict = match (usable, known) {
            (0, true) => "no account usable now".to_owned(),
            (n, _) if n > 0 => {
                let total = group.live.len();
                format!("{n} of {total} account{} usable", if total == 1 { "" } else { "s" })
            }
            _ if group.live.is_empty() => "no account to read".to_owned(),
            _ => "can't tell: no account could be read".to_owned(),
        };
        let _ = writeln!(out, "{}: {verdict}", group.title);
        for e in &group.live {
            account_text(&mut out, &e.source, now);
        }
        for e in &group.not_applicable {
            let why = state_parts(&e.source.state).1.map(|w| format!(": {w}")).unwrap_or_default();
            let label = e.source.account.as_deref().unwrap_or(&e.plugin);
            let _ = writeln!(out, "  {label} ({}): not applicable{why}", e.source.origin);
        }
    }
    for (_, name) in &silent {
        let _ = writeln!(out, "{name}: publishes no quota");
    }
    if emitted.iter().any(|e| e.source.state == State::Refreshing) {
        out.push_str("(Some sources are still being read: run it again for newer readings.)\n");
    }
    out.trim_end().to_owned()
}

#[expect(clippy::let_underscore_must_use, reason = "writing to a String can't fail")]
fn account_text(out: &mut String, s: &Source, now: u64) {
    let label = s.account.as_deref().unwrap_or(&s.id);
    let mut how = vec![s.origin.as_str()];
    how.extend(s.plan.as_deref());
    if s.active_route {
        how.push("routed now");
    }
    let _ = writeln!(out, "  {label} ({}): {}", how.join(", "), status(s, now).name());
    let age = s.fetched_at.map(|t| allowance::age(t, now));
    match (&s.state, &age) {
        (State::Error(why), _) => {
            let last = age.as_ref().map_or_else(
                || " (no earlier reading)".to_owned(),
                |a| format!(" (showing the reading from {a})"),
            );
            let _ = writeln!(out, "    Couldn't read it: {why}{last}");
        }
        (State::NeedsSetup(what), _) => {
            let _ = writeln!(out, "    Can't be read until set up: {what}");
        }
        (State::Idle, None) => out.push_str("    Not read yet.\n"),
        (State::Refreshing, _) => out.push_str("    Being read now.\n"),
        _ => {}
    }
    if let Some(u) = &s.unavailable {
        let when = match (u.until, u.until.and_then(|t| allowance::countdown(t, now))) {
            _ if u.needs_user => " until someone acts".to_owned(),
            (_, Some(left)) => format!(" for {left}"),
            (Some(t), None) => format!(" (was expected back {})", allowance::age(t, now)),
            (None, None) => String::new(),
        };
        let _ = writeln!(out, "    Can't take requests{when}:");
        for reason in &u.reasons {
            let _ = writeln!(out, "      - {reason}");
        }
    }
    // With several groups, windows are named by their group too.
    let grouped = s.groups.iter().filter(|g| !g.buckets.is_empty()).count() > 1;
    let name = |g: &allowance::Group, b: &Bucket| {
        if grouped { format!("{} · {}", g.label, b.label) } else { b.label.clone() }
    };
    let width = s.buckets().map(|(g, b)| name(g, b).chars().count()).max().unwrap_or(0);
    for (g, b) in s.buckets() {
        let resets = match (b.resets_at.and_then(|t| allowance::countdown(t, now)), &b.resets_label)
        {
            _ if b.window_passed(s.fetched_at, now) => " · reset since this reading".to_owned(),
            (Some(left), _) => format!(" · resets in {left}"),
            (None, Some(label)) => format!(" · {label}"),
            (None, None) => String::new(),
        };
        let _ = writeln!(
            out,
            "    {:<width$}  {:>5.1}% left ({:.1}% used){resets}",
            name(g, b),
            pct(b.remaining),
            pct(1. - b.remaining),
        );
    }
    for b in &s.balances {
        let amount = if b.unlimited { "unlimited" } else { b.amount.as_deref().unwrap_or("–") };
        let _ = writeln!(out, "    {}: {amount}", b.label);
    }
    if let Some(r) = &s.resets {
        resets_text(out, s, r, now);
    }
    let reasons = s.unavailable.as_ref().map_or(&[][..], |u| &u.reasons[..]);
    for note in s.notes.iter().filter(|n| !reasons.contains(n)) {
        let _ = writeln!(out, "    Note: {note}");
    }
    if let (Some(age), State::Ok) = (&age, &s.state) {
        let _ = writeln!(out, "    Read {age}.");
    }
}

#[expect(clippy::let_underscore_must_use, reason = "writing to a String can't fail")]
fn resets_text(out: &mut String, s: &Source, r: &Resets, now: u64) {
    if r.offers.is_empty() && r.attempt.is_none() && r.understood() {
        return;
    }
    let _ = writeln!(out, "    Resets:");
    if !r.understood() {
        let _ = writeln!(out, "      - Newer reset protocol (v{}): read-only", r.schema_version);
    }
    for o in &r.offers {
        let label = if o.label.is_empty() {
            offer_default_name(o.kind, OfferCopy::Info)
        } else {
            o.label.as_str()
        };
        let mut parts = vec![label.to_owned()];
        if let Some(count) = count_label(o.left, o.total) {
            parts.push(count);
        }
        if let Some(ids) = &o.clears {
            let cleared: Vec<&str> = ids
                .iter()
                .filter_map(|id| {
                    s.buckets()
                        .find(|(_, b)| b.id == *id)
                        .map(|(_, b)| b.label.as_str())
                        .filter(|l| !l.is_empty())
                })
                .collect();
            if !cleared.is_empty() {
                parts.push(format!("clears {}", cleared.join(" + ")));
            }
        }
        let expired = o.expires_at.is_some_and(|t| t <= now);
        if let Some(exp) = o.expires_at {
            if expired {
                parts.push(format!("expired {}", allowance::age(exp, now)));
            } else if let Some(left) = allowance::countdown(exp, now) {
                parts.push(format!("expires in {left}"));
            }
        }
        if !r.can_reset(o) || expired {
            if let Some(why) = o.why_not.as_deref().filter(|w| !w.is_empty()) {
                parts.push(format!("not usable now: {why}"));
            } else if !expired {
                parts.push("not usable now".to_owned());
            }
        } else {
            match o.kind {
                OfferKind::Spend => {}
                OfferKind::Free => parts.push("free".to_owned()),
                OfferKind::External => parts.push("external".to_owned()),
            }
        }
        let _ = writeln!(out, "      - {}", parts.join(" · "));
    }
    if let Some(a) = &r.attempt {
        let age =
            if a.at > 0 { format!(" ({})", allowance::age(a.at, now)) } else { String::new() };
        let msg = a
            .message
            .as_deref()
            .filter(|m| !m.is_empty())
            .map(|m| format!(" — {m}"))
            .unwrap_or_default();
        let _ = writeln!(out, "      Last attempt: {}{age}{msg}", a.state.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::allowance::{Group, Unavailable};

    /// 2026-12-04 17:00 UTC.
    const NOW: u64 = 1_796_403_600;

    fn bucket(id: &str, label: &str, remaining: f64, resets_at: Option<u64>) -> Bucket {
        Bucket { id: id.into(), label: label.into(), remaining, resets_at, ..Bucket::default() }
    }

    fn source(id: &str, provider: &str, origin: &str, buckets: Vec<Bucket>) -> Source {
        Source {
            fetched_at: Some(NOW - 120),
            state: State::Ok,
            groups: vec![Group {
                id: provider.into(),
                label: provider.into(),
                buckets,
                ..Group::default()
            }],
            ..Source::new(id, provider, origin)
        }
    }

    fn emitted(plugin: &str, source: Source) -> Emitted {
        Emitted { plugin: plugin.into(), key: source.id.clone(), source }
    }

    /// Two proxy accounts (one signed out at its limit), a Codex account
    /// running low, Claude's own login not applicable, a failed read with
    /// no reading, and a provider that publishes nothing.
    fn fixture() -> (Vec<Emitted>, HashMap<String, String>) {
        let mut work = source(
            "cliproxyapi:work",
            "claude",
            "cliproxyapi",
            vec![
                bucket("five_hour", "5-hour", 0.06, Some(NOW + 7_800)),
                bucket("seven_day", "Weekly", 0.39, Some(NOW + 421_200)),
            ],
        );
        work.account = Some("work@example.com".into());
        work.plan = Some("Max 20x".into());
        work.unavailable = Some(Unavailable {
            reasons: vec![
                "Subscription usage for this account is at its limit".into(),
                "Needs signing in again on the proxy (refresh_token_expired)".into(),
            ],
            until: None,
            needs_user: true,
        });
        work.notes = vec!["Subscription usage for this account is at its limit".into()];
        let mut home = source(
            "cliproxyapi:home",
            "claude",
            "cliproxyapi",
            vec![bucket("seven_day", "Weekly", 0.98, Some(NOW + 568_800))],
        );
        home.account = Some("home@example.com".into());
        let direct = Source {
            state: State::NotApplicable("Using an API key or a custom endpoint".into()),
            ..Source::new("claude", "claude", "direct")
        };
        let mut codex = source(
            "codex",
            "codex",
            "direct",
            vec![
                bucket("codex.primary", "5-hour", 0.08, Some(NOW + 3_600)),
                bucket("codex.secondary", "Weekly", 0.70, Some(NOW + 300_000)),
            ],
        );
        codex.plan = Some("Pro".into());
        let failed = Source {
            state: State::Error("Couldn't reach the server".into()),
            ..Source::new("agy", "antigravity", "direct")
        };
        let emitted = vec![
            emitted("hal.cliproxyapi", work),
            emitted("hal.cliproxyapi", home),
            emitted("hal.claude", direct),
            emitted("hal.codex", codex),
            emitted("hal.antigravity", failed),
        ];
        let names = [
            ("hal.claude", "Claude Code"),
            ("hal.codex", "Codex"),
            ("hal.antigravity", "Antigravity"),
            ("hal.local", "Local models"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        (emitted, names)
    }

    #[test]
    fn options() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(Options::parse(&[]), Ok(Options::default()));
        assert_eq!(
            Options::parse(&args(&["--refresh", "--json"])),
            Ok(Options { json: true, refresh: true })
        );
        assert!(Options::parse(&args(&["--yaml"])).unwrap_err().contains(USAGE));
    }

    #[test]
    fn statuses() {
        let (emitted, _) = fixture();
        let of =
            |id: &str| status(&emitted.iter().find(|e| e.source.id == id).unwrap().source, NOW);
        assert_eq!(of("cliproxyapi:work"), Status::Unavailable, "unavailable beats windows");
        assert_eq!(of("cliproxyapi:home"), Status::Available);
        assert_eq!(of("codex"), Status::Low);
        assert_eq!(of("agy"), Status::Unknown, "a failed read with no reading isn't a guess");
        // A failed read keeps its last reading on show, but isn't judged by it.
        let mut failed = emitted[1].source.clone();
        failed.state = State::Error("timed out".into());
        assert_eq!(status(&failed, NOW), Status::Unknown);
        // A cooldown that has run out, with nobody needed: judged by its windows.
        let mut back = emitted[0].source.clone();
        back.unavailable = Some(Unavailable { until: Some(NOW - 60), ..Unavailable::default() });
        assert_eq!(status(&back, NOW), Status::Low);
        // An unavailable account with no known time is still unavailable.
        back.unavailable = Some(Unavailable::default());
        assert_eq!(status(&back, NOW), Status::Unavailable);
        let mut spent = emitted[1].source.clone();
        spent.groups[0].buckets[0].remaining = 0.;
        assert_eq!(status(&spent, NOW), Status::Exhausted);
        let setup = Source {
            state: State::NeedsSetup("Log in".into()),
            ..Source::new("s", "codex", "direct")
        };
        assert_eq!(status(&setup, NOW), Status::NeedsSetup);
    }

    #[test]
    fn json_report() {
        let (emitted, names) = fixture();
        let report = report(&emitted, &names, NOW);
        let report = Value::parse(&report.to_string()).unwrap();
        assert_eq!(report.get("refreshing"), Some(&Value::Bool(false)));
        let providers = report.get("providers").and_then(Value::as_array).unwrap();
        let names: Vec<&str> =
            providers.iter().filter_map(|p| p.get("provider")?.as_str()).collect();
        assert_eq!(names, ["claude", "codex", "antigravity", "local"]);

        let claude = &providers[0];
        assert_eq!(claude.get("available"), Some(&Value::Bool(true)));
        assert_eq!(claude.get("usable_accounts").and_then(Value::as_f64), Some(1.));
        let accounts = claude.get("accounts").and_then(Value::as_array).unwrap();
        assert_eq!(accounts.len(), 2, "the not-applicable login is listed apart");
        let work = &accounts[0];
        assert_eq!(work.get("status").and_then(Value::as_str), Some("unavailable"));
        let unavailable = work.get("unavailable").unwrap();
        assert_eq!(unavailable.get("until"), Some(&Value::Null));
        assert_eq!(unavailable.get("reasons").and_then(Value::as_array).map(Vec::len), Some(2));
        let five = &work.get("windows").and_then(Value::as_array).unwrap()[0];
        assert_eq!(five.get("remaining_percent").and_then(Value::as_f64), Some(6.));
        assert_eq!(five.get("used_percent").and_then(Value::as_f64), Some(94.));
        assert_eq!(five.get("resets_in_secs").and_then(Value::as_f64), Some(7_800.));
        assert_eq!(work.get("age_secs").and_then(Value::as_f64), Some(120.));
        let na = claude.get("not_applicable").and_then(Value::as_array).unwrap();
        assert_eq!(na[0].get("plugin").and_then(Value::as_str), Some("hal.claude"));

        let agy = &providers[2];
        assert_eq!(agy.get("available"), Some(&Value::Null), "unknown, not false");
        let acct = &agy.get("accounts").and_then(Value::as_array).unwrap()[0];
        assert_eq!(acct.get("state").and_then(Value::as_str), Some("error"));
        assert_eq!(
            acct.get("state_message").and_then(Value::as_str),
            Some("Couldn't reach the server")
        );
        let local = &providers[3];
        assert_eq!(local.get("note").and_then(Value::as_str), Some("Publishes no quota"));
    }

    #[test]
    fn json_says_when_every_account_is_out() {
        let (mut emitted, names) = fixture();
        emitted.retain(|e| e.source.id == "cliproxyapi:work");
        let report = report(&emitted, &names, NOW);
        let claude = &report.get("providers").and_then(Value::as_array).unwrap()[0];
        assert_eq!(claude.get("available"), Some(&Value::Bool(false)));
    }

    #[test]
    fn text_report() {
        let (emitted, names) = fixture();
        let text = text(&emitted, &names, NOW);
        let expected = "\
Claude Code: 1 of 2 accounts usable
  work@example.com (cliproxyapi, Max 20x): unavailable
    Can't take requests until someone acts:
      - Subscription usage for this account is at its limit
      - Needs signing in again on the proxy (refresh_token_expired)
    5-hour    6.0% left (94.0% used) · resets in 2 h 10 min
    Weekly   39.0% left (61.0% used) · resets in 4 d 21 h
    Read 2 min ago.
  home@example.com (cliproxyapi): available
    Weekly   98.0% left (2.0% used) · resets in 6 d 14 h
    Read 2 min ago.
  hal.claude (direct): not applicable: Using an API key or a custom endpoint
Codex: 1 of 1 account usable
  codex (direct, Pro): low
    5-hour    8.0% left (92.0% used) · resets in 1 h
    Weekly   70.0% left (30.0% used) · resets in 3 d 11 h
    Read 2 min ago.
Antigravity: can't tell: no account could be read
  agy (direct): unknown
    Couldn't read it: Couldn't reach the server (no earlier reading)
Local models: publishes no quota";
        assert_eq!(text, expected);
    }

    #[test]
    fn a_not_applicable_account_goes_by_its_name() {
        let (mut emitted, names) = fixture();
        let direct = emitted.iter_mut().find(|e| e.source.id == "claude").unwrap();
        direct.source.account = Some("Qwen".into());
        let text = text(&emitted, &names, NOW);
        assert!(text.contains("  Qwen (direct): not applicable: Using an API key"), "{text}");
        let report = report(&emitted, &names, NOW);
        let claude = &report.get("providers").and_then(Value::as_array).unwrap()[0];
        let na = &claude.get("not_applicable").and_then(Value::as_array).unwrap()[0];
        assert_eq!(na.get("account").and_then(Value::as_str), Some("Qwen"));
    }

    #[test]
    fn text_names_windows_by_group_when_there_are_several() {
        let (emitted, names) = fixture();
        let mut agy = emitted[3].source.clone();
        let mut flash = agy.groups[0].clone();
        flash.label = "Flash models".into();
        agy.groups[0].label = "Pro models".into();
        agy.groups.push(flash);
        let text = text(&[self::emitted("hal.antigravity", agy)], &names, NOW);
        assert!(text.contains("    Pro models · 5-hour      8.0% left"), "{text}");
        assert!(text.contains("    Flash models · Weekly   70.0% left"), "{text}");
    }

    #[test]
    fn text_marks_a_window_that_reset_since_the_reading() {
        let (emitted, names) = fixture();
        let text = text(&emitted[..1], &names, NOW + 8_000);
        assert!(
            text.contains("5-hour    6.0% left (94.0% used) · reset since this reading"),
            "{text}"
        );
        assert!(text.contains("Weekly   39.0% left (61.0% used) · resets in"), "{text}");
    }

    #[test]
    fn windows_that_reset_since_the_reading_dont_judge_the_account() {
        let (emitted, _) = fixture();
        // Codex read with its 5-hour window nearly gone; that window has reset since.
        let codex = &emitted[3].source;
        assert_eq!(status(codex, NOW), Status::Low);
        assert_eq!(status(codex, NOW + 4_000), Status::Available, "judged by the weekly window");
        // Every window passed: what's left isn't known.
        assert_eq!(status(codex, NOW + 400_000), Status::Unknown);
    }

    #[test]
    fn text_says_when_an_unavailable_account_should_be_back() {
        let (emitted, names) = fixture();
        let mut source = emitted[1].source.clone();
        source.unavailable = Some(Unavailable {
            reasons: vec!["Cooling down (quota)".into()],
            until: Some(NOW + 600),
            needs_user: false,
        });
        let one =
            |s: &Source, now| text(&[self::emitted("hal.cliproxyapi", s.clone())], &names, now);
        assert!(one(&source, NOW).contains("Can't take requests for 10 min:"));
        source.unavailable.as_mut().unwrap().until = None;
        let text = one(&source, NOW);
        assert!(text.contains("    Can't take requests:\n      - Cooling down (quota)"), "{text}");
    }

    #[test]
    fn json_and_text_include_resets() {
        use hal_sdk::allowance::{Attempt, AttemptState};

        let (emitted, names) = fixture();
        let mut acct = emitted[0].source.clone();
        acct.unavailable = None;
        acct.resets = Some(Resets {
            offers: vec![
                Offer {
                    id: "grant-1".into(),
                    label: "Full reset".into(),
                    kind: OfferKind::Spend,
                    clears: Some(vec!["five_hour".into(), "seven_day".into()]),
                    left: Some(1),
                    total: Some(1),
                    expires_at: Some(NOW + 90_000),
                    usable_now: true,
                    why_not: None,
                    detail: Some("Bonus reset".into()),
                },
                Offer {
                    id: "grant-expired".into(),
                    label: "Model reset".into(),
                    kind: OfferKind::Spend,
                    clears: Some(vec!["unknown_bucket".into()]),
                    left: Some(1),
                    total: Some(1),
                    expires_at: Some(NOW - 300),
                    usable_now: true,
                    why_not: None,
                    detail: None,
                },
                Offer {
                    id: "cooldown".into(),
                    label: "Clear cooldown".into(),
                    kind: OfferKind::Free,
                    usable_now: true,
                    ..Offer::default()
                },
                Offer {
                    id: "limit-reset".into(),
                    label: "Reset in Claude Code".into(),
                    kind: OfferKind::External,
                    usable_now: false,
                    why_not: Some("Only at a limit".into()),
                    ..Offer::default()
                },
            ],
            attempt: Some(Attempt {
                offer: "grant-0".into(),
                id: "att-1".into(),
                state: AttemptState::Failed,
                at: NOW - 180,
                message: Some("rate limited".into()),
            }),
            ..Resets::default()
        });

        let list = vec![self::emitted("hal.cliproxyapi", acct), emitted[1].clone()];
        let json = Value::parse(&report(&list, &names, NOW).to_string()).unwrap();
        let accounts = json.get("providers").and_then(Value::as_array).unwrap()[0]
            .get("accounts")
            .and_then(Value::as_array)
            .unwrap();

        // Account without resets publishes `null`.
        assert_eq!(accounts[1].get("resets"), Some(&Value::Null));

        let resets = accounts[0].get("resets").unwrap();
        assert_eq!(resets.get("understood"), Some(&Value::Bool(true)));
        assert_eq!(resets.get("can_start"), Some(&Value::Bool(true)));
        let offers = resets.get("offers").and_then(Value::as_array).unwrap();
        assert_eq!(offers.len(), 4);
        assert_eq!(offers[0].get("id").and_then(Value::as_str), Some("grant-1"));
        assert_eq!(offers[0].get("expires_in_secs").and_then(Value::as_f64), Some(90_000.));
        assert_eq!(offers[0].get("expired"), Some(&Value::Bool(false)));
        assert_eq!(offers[0].get("usable_now"), Some(&Value::Bool(true)));
        // Expired since reading: flagged expired and not usable_now.
        assert_eq!(offers[1].get("expires_in_secs").and_then(Value::as_f64), Some(0.));
        assert_eq!(offers[1].get("expired"), Some(&Value::Bool(true)));
        assert_eq!(offers[1].get("usable_now"), Some(&Value::Bool(false)));
        let attempt = resets.get("attempt").unwrap();
        assert_eq!(attempt.get("state").and_then(Value::as_str), Some("failed"));
        assert_eq!(attempt.get("open"), Some(&Value::Bool(false)));
        assert_eq!(attempt.get("age_secs").and_then(Value::as_f64), Some(180.));

        let out = text(&list, &names, NOW);
        assert!(
            out.contains(
                "    Resets:\n\
                 \x20     - Full reset · 1/1 left · clears 5-hour + Weekly · expires in 1 d 1 h\n\
                 \x20     - Model reset · 1/1 left · expired 5 min ago\n\
                 \x20     - Clear cooldown · free\n\
                 \x20     - Reset in Claude Code · not usable now: Only at a limit\n\
                 \x20     Last attempt: failed (3 min ago) — rate limited"
            ),
            "{out}"
        );
    }

    #[test]
    fn text_skips_empty_resets_and_marks_newer_protocol() {
        let (emitted, names) = fixture();
        let mut empty = emitted[1].source.clone();
        empty.resets = Some(Resets::default());
        let out = text(&[self::emitted("hal.cliproxyapi", empty)], &names, NOW);
        assert!(!out.contains("Resets:"), "{out}");

        let mut newer = emitted[1].source.clone();
        newer.resets = Some(Resets {
            schema_version: allowance::RESETS_VERSION + 1,
            offers: vec![Offer {
                id: "x".into(),
                label: String::new(),
                kind: OfferKind::External,
                usable_now: true,
                why_not: Some(String::new()),
                ..Offer::default()
            }],
            attempt: Some(hal_sdk::allowance::Attempt::default()),
        });
        let list = [self::emitted("hal.cliproxyapi", newer)];
        let out = text(&list, &names, NOW);
        assert!(out.contains("Newer reset protocol (v"), "{out}");
        assert!(out.contains("Provider reset · not usable now\n"), "{out}");
        assert!(out.contains("Last attempt: unknown\n"), "{out}");

        let json = Value::parse(&report(&list, &names, NOW).to_string()).unwrap();
        let resets = json.get("providers").and_then(Value::as_array).unwrap()[0]
            .get("accounts")
            .and_then(Value::as_array)
            .unwrap()[0]
            .get("resets")
            .unwrap();
        assert_eq!(resets.get("understood"), Some(&Value::Bool(false)));
        assert_eq!(resets.get("can_start"), Some(&Value::Bool(false)));
        let offer = &resets.get("offers").and_then(Value::as_array).unwrap()[0];
        assert_eq!(offer.get("usable_now"), Some(&Value::Bool(false)));
        let attempt = resets.get("attempt").unwrap();
        assert_eq!(attempt.get("age_secs"), Some(&Value::Null));
    }
}
