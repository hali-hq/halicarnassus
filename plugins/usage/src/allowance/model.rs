//! Pure data model, grouping, urgency ranking, session meter, and refresh
//! planning for `hal.allowance/v1` readers.

use std::collections::{BTreeMap, HashMap};

use hal_sdk::{
    allowance::{self, AttemptState, Balance, Bucket, Emitted, OfferKind, Source, State},
    channels, host,
};

use super::{SESSION_STALE_SECS, STALE_REFRESH_SECS, SourceKey};
use crate::overview;

/// Sources grouped under one provider (`claude`, `codex`, `antigravity`, …).
#[derive(Clone, Debug)]
pub(crate) struct ProviderGroup {
    pub provider: String,
    pub title: String,
    pub icon: &'static str,
    pub live: Vec<Emitted>,
    pub not_applicable: Vec<Emitted>,
}

/// Compact top-strip entry answering "can I keep working?" for one provider.
#[derive(Clone, Debug)]
pub(crate) struct SummaryPill {
    pub provider: String,
    pub title: String,
    pub icon: &'static str,
    pub target: SourceKey,
    pub account: Option<String>,
    pub headline: String,
    pub refill: Option<String>,
    pub remaining: Option<f64>,
    pub color: &'static str,
    pub urgent: bool,
    pub has_unknown_attempt: bool,
    pub has_usable_reset: bool,
    pub urgency: (u8, u64, u64, u8, String),
}

/// Compact one-line summary for the conversation drawer's Session section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionMeter {
    pub provider_title: String,
    pub account: Option<String>,
    pub window_label: Option<String>,
    pub headline: String,
    pub refill: Option<String>,
    pub remaining: Option<u8>,
    pub color: &'static str,
    pub stale: bool,
    pub tooltip: String,
}

// ---- Reading & grouping ----------------------------------------------------

/// Read all valid app-wide allowance sources from `hal.allowance/v1`.
pub(crate) fn read_published() -> Vec<Emitted> {
    channels::published(allowance::CHANNEL, None)
        .into_iter()
        .filter_map(|v| Emitted::decode(&v.plugin, &v.key, &v.value))
        .collect()
}

/// Normalize a provider identifier (e.g. `"hal.claude"` or `"Claude"` → `"claude"`).
pub(crate) fn normalize_provider(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix("hal.").unwrap_or(trimmed).to_ascii_lowercase()
}

/// Canonical display rank for known providers (`Claude`, `Codex`, `Antigravity`, others).
fn provider_rank(provider: &str) -> u8 {
    match provider {
        "claude" => 0,
        "codex" => 1,
        "antigravity" => 2,
        _ => 3,
    }
}

/// Built-in icon name for a normalized provider id.
pub(crate) fn provider_icon(provider: &str) -> &'static str {
    match provider {
        "claude" => "claude",
        "codex" => "codex",
        "antigravity" => "antigravity",
        _ => "cpu",
    }
}

/// Human-friendly display title for a normalized provider id, reusing
/// `overview::provider_label`.
pub(crate) fn provider_title(provider: &str, names: &HashMap<String, String>) -> String {
    if let Some(name) = names.get(provider)
        && !name.is_empty()
    {
        return name.clone();
    }
    let qualified = format!("hal.{provider}");
    let label = overview::provider_label(&qualified, names);
    if label == provider { capitalize(provider) } else { label }
}

/// Group emitted sources by provider in canonical provider order, with
/// `active_route` accounts first and `NotApplicable` sources separated out.
pub(crate) fn group_by_provider(
    emitted: &[Emitted],
    names: &HashMap<String, String>,
) -> Vec<ProviderGroup> {
    let mut by_provider: BTreeMap<String, Vec<Emitted>> = BTreeMap::new();
    for item in emitted {
        let key = normalize_provider(&item.source.provider);
        by_provider.entry(key).or_default().push(item.clone());
    }
    let mut groups: Vec<ProviderGroup> = by_provider
        .into_iter()
        .map(|(provider, items)| {
            let mut live = Vec::new();
            let mut not_applicable = Vec::new();
            for item in items {
                if matches!(item.source.state, State::NotApplicable(_)) {
                    not_applicable.push(item);
                } else {
                    live.push(item);
                }
            }
            // Active-route accounts first; keep `channels::published`'s
            // deterministic `(plugin, key)` order within each partition.
            live.sort_by_key(|e| !e.source.active_route);
            ProviderGroup {
                title: provider_title(&provider, names),
                icon: provider_icon(&provider),
                provider,
                live,
                not_applicable,
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        provider_rank(&a.provider)
            .cmp(&provider_rank(&b.provider))
            .then_with(|| a.provider.cmp(&b.provider))
    });
    groups
}

/// Single-pass `(any_refreshing, latest_fetched_at)` across a slice of sources.
pub(crate) fn sources_status<'a>(
    sources: impl IntoIterator<Item = &'a Emitted>,
) -> (bool, Option<u64>) {
    let mut refreshing = false;
    let mut latest: Option<u64> = None;
    for e in sources {
        if e.source.state == State::Refreshing {
            refreshing = true;
        }
        if let Some(at) = e.source.fetched_at {
            latest = Some(latest.map_or(at, |cur| cur.max(at)));
        }
    }
    (refreshing, latest)
}

/// Single-pass `(any_refreshing, latest_fetched_at)` across provider groups.
pub(crate) fn groups_status(groups: &[ProviderGroup]) -> (bool, Option<u64>) {
    sources_status(groups.iter().flat_map(|g| g.live.iter().chain(&g.not_applicable)))
}

/// The tightest bucket on `source` whose window has NOT already passed since
/// `fetched_at`. Passed buckets are stale readings and never drive urgency.
pub(crate) fn live_tightest(source: &Source, now: u64) -> Option<&Bucket> {
    source.buckets().map(|(_, b)| b).filter(|b| !b.window_passed(source.fetched_at, now)).min_by(
        |a, b| {
            a.remaining
                .total_cmp(&b.remaining)
                .then_with(|| a.resets_at.unwrap_or(u64::MAX).cmp(&b.resets_at.unwrap_or(u64::MAX)))
        },
    )
}

/// Pick the representative live source for a provider. Prefers sources with
/// live (non-passed) buckets so a stale 2% reading whose window already
/// refilled never overrides a live account or looks urgent.
fn representative_source(live: &[Emitted], now: u64) -> Option<(&Emitted, Option<&Bucket>)> {
    if live.is_empty() {
        return None;
    }
    let active_live: Vec<&Emitted> = live
        .iter()
        .filter(|e| e.source.active_route && live_tightest(&e.source, now).is_some())
        .collect();
    if !active_live.is_empty() {
        return pick_tightest(&active_live, |s| live_tightest(s, now));
    }
    let any_live: Vec<&Emitted> =
        live.iter().filter(|e| live_tightest(&e.source, now).is_some()).collect();
    if !any_live.is_empty() {
        return pick_tightest(&any_live, |s| live_tightest(s, now));
    }
    let active_passed: Vec<&Emitted> =
        live.iter().filter(|e| e.source.active_route && e.source.tightest().is_some()).collect();
    if !active_passed.is_empty() {
        return pick_tightest(&active_passed, Source::tightest);
    }
    let any_passed: Vec<&Emitted> = live.iter().filter(|e| e.source.tightest().is_some()).collect();
    if !any_passed.is_empty() {
        return pick_tightest(&any_passed, Source::tightest);
    }
    Some((&live[0], None))
}

fn pick_tightest<'a>(
    items: &[&'a Emitted],
    select: impl Fn(&'a Source) -> Option<&'a Bucket>,
) -> Option<(&'a Emitted, Option<&'a Bucket>)> {
    items
        .iter()
        .filter_map(|e| Some((*e, select(&e.source)?)))
        .min_by(|(_, a), (_, b)| {
            a.remaining
                .total_cmp(&b.remaining)
                .then_with(|| a.resets_at.unwrap_or(u64::MAX).cmp(&b.resets_at.unwrap_or(u64::MAX)))
        })
        .map(|(e, b)| (e, Some(b)))
}

/// Build summary strip pills, sorted most urgent first.
pub(crate) fn build_summary_pills(groups: &[ProviderGroup], now: u64) -> Vec<SummaryPill> {
    let mut pills: Vec<SummaryPill> =
        groups.iter().filter_map(|g| build_provider_pill(g, now)).collect();
    pills.sort_by(|a, b| a.urgency.cmp(&b.urgency));
    pills
}

fn build_provider_pill(group: &ProviderGroup, now: u64) -> Option<SummaryPill> {
    let (rep, tightest) = representative_source(&group.live, now)?;
    let has_unknown_attempt = group.live.iter().any(|e| {
        e.source
            .resets
            .as_ref()
            .and_then(|r| r.attempt.as_ref())
            .is_some_and(|a| a.state == AttemptState::Unknown)
    });
    // Only advertise "Reset ready" when a live (non-passed) reading has an
    // actionable Spend credit: passed windows may already have refilled.
    let has_usable_reset = group.live.iter().any(|e| {
        live_tightest(&e.source, now).is_some()
            && e.source.resets.as_ref().is_some_and(|r| {
                r.offers.iter().any(|o| {
                    let is_spend = match o.kind {
                        OfferKind::Spend => true,
                        OfferKind::Free | OfferKind::External => false,
                    };
                    is_spend && r.can_reset(o)
                })
            })
    });

    let show_account = group.live.len() > 1 || rep.source.active_route;
    let account = if show_account { rep.source.account.clone() } else { None };
    let (headline, refill, color, tier, rem_key, reset_key) =
        pill_metrics(rep, tightest, has_unknown_attempt, now);
    let remaining = tightest
        .filter(|b| !b.window_passed(rep.source.fetched_at, now))
        .map(|b| b.remaining.clamp(0., 1.));

    Some(SummaryPill {
        provider: group.provider.clone(),
        title: group.title.clone(),
        icon: group.icon,
        target: source_key(rep),
        account,
        headline,
        refill,
        remaining,
        color,
        urgent: tier <= 2,
        has_unknown_attempt,
        has_usable_reset,
        urgency: (tier, rem_key, reset_key, provider_rank(&group.provider), group.provider.clone()),
    })
}

fn pill_metrics(
    rep: &Emitted,
    tightest: Option<&Bucket>,
    has_unknown_attempt: bool,
    now: u64,
) -> (String, Option<String>, &'static str, u8, u64, u64) {
    if let Some(bucket) = tightest {
        if bucket.window_passed(rep.source.fetched_at, now) {
            return (
                "Window passed".to_owned(),
                Some("Refresh".to_owned()),
                "text-muted",
                if has_unknown_attempt { 0 } else { 5 },
                u64::MAX,
                u64::MAX,
            );
        }
        let refill = bucket
            .resets_at
            .and_then(|at| allowance::countdown(at, now))
            .or_else(|| bucket.resets_label.clone());
        let color = level_color(bucket.remaining);
        let tier = if has_unknown_attempt {
            0
        } else if bucket.remaining < 0.10 {
            1
        } else if bucket.remaining < 0.25 {
            2
        } else {
            4
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped 0..=10000"
        )]
        let rem_key = (bucket.remaining.clamp(0., 1.) * 10_000.).round() as u64;
        return (
            allowance::percent(bucket.remaining),
            refill,
            color,
            tier,
            rem_key,
            bucket.resets_at.unwrap_or(u64::MAX),
        );
    }
    if rep.source.is_credit_only() {
        let headline = balance_short_value(&rep.source.balances[0]);
        return (
            headline,
            None,
            "text-muted",
            if has_unknown_attempt { 0 } else { 5 },
            u64::MAX,
            u64::MAX,
        );
    }
    let (headline, color, base_tier) = match &rep.source.state {
        State::Error(_) => ("Error", "danger", 3),
        State::NeedsSetup(_) => ("Needs setup", "warning", 3),
        State::Refreshing => ("Refreshing…", "text-muted", 5),
        State::Idle | State::Ok | State::NotApplicable(_) => ("Not checked", "text-faint", 5),
    };
    let tier = if has_unknown_attempt { 0 } else { base_tier };
    (headline.to_owned(), None, color, tier, u64::MAX, u64::MAX)
}

/// All navigable source keys in display order (for `j`/`k`/`↑`/`↓`).
pub(crate) fn navigable_keys(groups: &[ProviderGroup]) -> Vec<SourceKey> {
    let mut keys = Vec::new();
    for g in groups {
        for e in &g.live {
            keys.push(source_key(e));
        }
        for e in &g.not_applicable {
            keys.push(source_key(e));
        }
    }
    keys
}

/// Build the one-line session meter for a thread's provider, or `None` when
/// no emitter (or only `not-applicable`) exists for that provider.
pub(crate) fn session_meter_info(
    emitted: &[Emitted],
    thread_provider: &str,
    now: u64,
    names: &HashMap<String, String>,
) -> Option<SessionMeter> {
    let provider = normalize_provider(thread_provider);
    let mut live: Vec<Emitted> = emitted
        .iter()
        .filter(|e| {
            normalize_provider(&e.source.provider) == provider
                && !matches!(e.source.state, State::NotApplicable(_))
        })
        .cloned()
        .collect();
    if live.is_empty() {
        return None;
    }
    live.sort_by_key(|e| !e.source.active_route);
    let title = provider_title(&provider, names);
    let (rep, tightest) = representative_source(&live, now)?;
    let show_account = live.len() > 1 || rep.source.active_route;
    let account = if show_account { rep.source.account.clone() } else { None };
    let fetched_stale =
        rep.source.fetched_at.is_some_and(|at| now.saturating_sub(at) >= SESSION_STALE_SECS);
    let age_text = rep.source.fetched_at.map(|at| format!("Updated {}", allowance::age(at, now)));

    if let Some(bucket) = tightest {
        return Some(session_bucket_meter(
            &rep.source,
            bucket,
            title,
            account,
            fetched_stale,
            age_text,
            now,
        ));
    }

    if rep.source.is_credit_only() {
        let bal = &rep.source.balances[0];
        let mut tip_parts = vec![title.clone(), bal.label.clone()];
        if let Some(age) = age_text {
            tip_parts.push(age);
        }
        tip_parts.push("Click to open Allowance".to_owned());
        return Some(SessionMeter {
            provider_title: title,
            account,
            window_label: Some(bal.label.clone()),
            headline: balance_short_value(bal),
            refill: None,
            remaining: None,
            color: "text-muted",
            stale: fetched_stale,
            tooltip: tip_parts.join(" · "),
        });
    }

    let (headline, color, stale) = match &rep.source.state {
        State::Error(_) => ("Error".to_owned(), "danger", true),
        State::NeedsSetup(_) => ("Needs setup".to_owned(), "warning", true),
        State::Refreshing => ("Checking…".to_owned(), "text-muted", false),
        State::Idle | State::Ok | State::NotApplicable(_) => {
            ("Check allowance".to_owned(), "text-faint", true)
        }
    };
    Some(SessionMeter {
        provider_title: title.clone(),
        account,
        window_label: None,
        headline,
        refill: None,
        remaining: None,
        color,
        stale,
        tooltip: format!("{title} allowance · Click to open Allowance"),
    })
}

fn session_bucket_meter(
    source: &Source,
    bucket: &Bucket,
    title: String,
    account: Option<String>,
    fetched_stale: bool,
    age_text: Option<String>,
    now: u64,
) -> SessionMeter {
    let passed = bucket.window_passed(source.fetched_at, now);
    let stale = fetched_stale || passed || matches!(source.state, State::Error(_));
    let refill = if passed {
        Some("refresh".to_owned())
    } else {
        bucket
            .resets_at
            .and_then(|at| allowance::countdown(at, now))
            .or_else(|| bucket.resets_label.clone())
    };
    let window_label = bucket
        .window
        .clone()
        .filter(|w| !w.is_empty())
        .or_else(|| (!bucket.label.is_empty()).then(|| bucket.label.clone()));
    let pct = allowance::percent(bucket.remaining);
    let color = if passed { "text-muted" } else { level_color(bucket.remaining) };
    let headline = if passed { "Window passed".to_owned() } else { format!("{pct} left") };
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped 0..=100")]
    let rem_u8 = (bucket.remaining.clamp(0., 1.) * 100.).round() as u8;
    let mut tip_parts = vec![title.clone()];
    if let Some(acct) = &source.account {
        tip_parts.push(acct.clone());
    }
    if !bucket.label.is_empty() {
        let status = if passed {
            format!("{}: window passed", bucket.label)
        } else {
            format!("{}: {pct} left", bucket.label)
        };
        tip_parts.push(status);
    }
    if let Some(age) = age_text {
        tip_parts.push(age);
    }
    tip_parts.push("Click to open Allowance".to_owned());
    SessionMeter {
        provider_title: title,
        account,
        window_label,
        headline,
        refill,
        remaining: (!passed).then_some(rem_u8),
        color,
        stale,
        tooltip: tip_parts.join(" · "),
    }
}

/// Whether any source in `sources` shows a live relative timestamp that needs
/// the 60 s countdown/age timer.
pub(crate) fn needs_countdown_timer(sources: &[Emitted]) -> bool {
    sources.iter().any(|e| {
        let s = &e.source;
        s.fetched_at.is_some()
            || s.buckets().any(|(_, b)| b.resets_at.is_some())
            || s.balances.iter().any(|b| b.resets_at.is_some())
            || s.resets.as_ref().is_some_and(|r| {
                r.offers.iter().any(|o| o.expires_at.is_some())
                    || r.attempt.as_ref().is_some_and(|a| a.at > 0)
            })
    })
}

// ---- Refresh planning ------------------------------------------------------

/// Filter scope for allowance refresh and Settings card views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope<'a> {
    All,
    Provider(&'a str),
    Plugin(&'a str),
}

impl Scope<'_> {
    pub(crate) fn matches(self, item: &Emitted) -> bool {
        match self {
            Scope::All => true,
            Scope::Provider(p) => normalize_provider(&item.source.provider) == p,
            Scope::Plugin(p) => item.plugin == p,
        }
    }
}

/// Plan `allowance.refresh` calls for sources matching `scope` and `include`.
/// Batches a whole plugin when every source it emits matches; otherwise targets
/// matching source ids individually.
pub(crate) fn refresh_calls(
    emitted: &[Emitted],
    scope: Scope<'_>,
    include: impl Fn(&Emitted) -> bool,
) -> Vec<(String, Option<String>)> {
    let mut by_plugin: BTreeMap<&str, (usize, Vec<&str>)> = BTreeMap::new();
    for item in emitted {
        let entry = by_plugin.entry(item.plugin.as_str()).or_insert((0, Vec::new()));
        entry.0 += 1;
        if !scope.matches(item) {
            continue;
        }
        if include(item) {
            entry.1.push(item.source.id.as_str());
        }
    }
    let mut calls = Vec::new();
    for (plugin, (total, ids)) in by_plugin {
        if ids.is_empty() {
            continue;
        }
        if ids.len() == total {
            calls.push((plugin.to_owned(), None));
        } else {
            for id in ids {
                calls.push((plugin.to_owned(), Some(id.to_owned())));
            }
        }
    }
    calls
}

/// Plan `allowance.refresh` calls for stale sources (never fetched or >= 60 s
/// old, skipping sources already `Refreshing`).
pub(crate) fn stale_refresh_calls(
    emitted: &[Emitted],
    scope: Scope<'_>,
    now: u64,
) -> Vec<(String, Option<String>)> {
    refresh_calls(emitted, scope, |item| {
        item.source.state != State::Refreshing
            && item.source.fetched_at.is_none_or(|at| now.saturating_sub(at) >= STALE_REFRESH_SECS)
    })
}

/// Plan manual refresh calls for all sources matching `scope`.
pub(crate) fn manual_refresh_calls(
    emitted: &[Emitted],
    scope: Scope<'_>,
) -> Vec<(String, Option<String>)> {
    refresh_calls(emitted, scope, |_| true)
}

pub(crate) fn dispatch_refresh_calls(calls: Vec<(String, Option<String>)>) {
    for (plugin, source) in calls {
        let (method, args) = allowance::Request::Refresh { source }.to_call();
        host::call_plugin(&plugin, method, &args);
    }
}

/// Refresh a single `(plugin, source_id)` source.
pub(crate) fn refresh_source(plugin: &str, source_id: &str) {
    let (method, args) =
        allowance::Request::Refresh { source: Some(source_id.to_owned()) }.to_call();
    host::call_plugin(plugin, method, &args);
}

// ---- Formatting & encoding helpers -----------------------------------------

pub(crate) fn level_color(remaining: f64) -> &'static str {
    if remaining < 0.10 {
        "danger"
    } else if remaining < 0.25 {
        "warning"
    } else {
        "success"
    }
}

pub(crate) fn origin_label(origin: &str) -> String {
    match origin.trim() {
        "" => String::new(),
        "direct" => "Direct".to_owned(),
        "cliproxyapi" => "CLIProxyAPI".to_owned(),
        other => capitalize(other),
    }
}

pub(crate) fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Refill caption for a bucket, with `true` when the window has passed since fetch.
pub(crate) fn bucket_refill_text(
    bucket: &Bucket,
    fetched_at: Option<u64>,
    now: u64,
) -> Option<(String, bool)> {
    if bucket.window_passed(fetched_at, now) {
        return Some(("Window passed: refresh".to_owned(), true));
    }
    if let Some(at) = bucket.resets_at
        && let Some(cd) = allowance::countdown(at, now)
    {
        return Some((format!("Refills in {cd}"), false));
    }
    bucket.resets_label.clone().filter(|l| !l.is_empty()).map(|l| (l, false))
}

/// Check whether a balance's refill window has passed since `fetched_at`,
/// delegating to [`Bucket::window_passed`].
pub(crate) fn balance_window_passed(bal: &Balance, fetched_at: Option<u64>, now: u64) -> bool {
    Bucket { resets_at: bal.resets_at, ..Bucket::default() }.window_passed(fetched_at, now)
}

/// Refill caption for a balance, with `true` when the window has passed since fetch.
pub(crate) fn balance_refill_text(
    bal: &Balance,
    fetched_at: Option<u64>,
    now: u64,
) -> Option<(String, bool)> {
    if balance_window_passed(bal, fetched_at, now) {
        return Some(("Window passed: refresh".to_owned(), true));
    }
    bal.resets_at
        .and_then(|at| allowance::countdown(at, now))
        .map(|cd| (format!("Refills in {cd}"), false))
}

/// Whether default offer copy is for a desktop action button or a read-only / muted row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfferCopy {
    Action,
    Info,
}

/// Fallback label for an offer when `offer.label` is empty.
pub(crate) fn offer_default_name(kind: OfferKind, copy: OfferCopy) -> &'static str {
    match (kind, copy) {
        (OfferKind::Free, _) => "Clear cooldown",
        (OfferKind::External, OfferCopy::Action) => "Open provider reset",
        (OfferKind::External, OfferCopy::Info) => "Provider reset",
        (OfferKind::Spend, OfferCopy::Action) => "Reset",
        (OfferKind::Spend, OfferCopy::Info) => "Reset credit",
    }
}

/// Exhaustive rendering classification for a reset attempt's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttemptDisplay {
    Pending,
    Unknown,
    Settled(&'static str, &'static str, &'static str),
}

/// Classify a reset attempt state into Pending, Unknown, or Settled `(icon, color, fallback)`.
pub(crate) fn attempt_outcome(state: AttemptState) -> AttemptDisplay {
    match state {
        AttemptState::Pending => AttemptDisplay::Pending,
        AttemptState::Unknown => AttemptDisplay::Unknown,
        AttemptState::Reset => AttemptDisplay::Settled("circle-check", "success", "Windows reset"),
        AttemptState::NothingToReset => {
            AttemptDisplay::Settled("info", "text-muted", "Nothing to reset (no credit spent)")
        }
        AttemptState::NoCredit => {
            AttemptDisplay::Settled("alert", "warning", "No reset credit left")
        }
        AttemptState::AlreadyUsed => {
            AttemptDisplay::Settled("info", "text-muted", "Offer already used")
        }
        AttemptState::Cooldown => AttemptDisplay::Settled("info", "warning", "Reset on cooldown"),
        AttemptState::Ineligible => {
            AttemptDisplay::Settled("info", "text-muted", "Account not eligible")
        }
        AttemptState::Failed => {
            AttemptDisplay::Settled("alert", "danger", "Reset didn't go through (nothing spent)")
        }
    }
}

pub(crate) fn balance_short_value(bal: &Balance) -> String {
    if bal.unlimited {
        return "Unlimited".to_owned();
    }
    if let Some(amt) = &bal.amount {
        return amt.clone();
    }
    match (&bal.used, &bal.limit) {
        (Some(u), Some(l)) => format!("{u} / {l}"),
        (Some(u), None) => u.clone(),
        (None, Some(l)) => l.clone(),
        (None, None) => "—".to_owned(),
    }
}

/// Format a balance row's `(optional spent/cap context, right-aligned value, color)`.
/// When `remaining` is present alongside a spend/limit bar, show `"<N>% left"` on
/// the right (matching bucket bars) and `"<used> of <limit> spent"` beside it so
/// a nearly full bar unambiguously reads as plenty remaining.
pub(crate) fn balance_row_labels(bal: &Balance) -> (Option<String>, String, &'static str) {
    if bal.unlimited {
        return (None, "Unlimited".to_owned(), "text");
    }
    let spent = match (&bal.used, &bal.limit) {
        (Some(u), Some(l)) => Some(format!("{u} of {l} spent")),
        (Some(u), None) => Some(format!("{u} spent")),
        (None, Some(l)) => Some(format!("Cap {l}")),
        (None, None) => None,
    };
    if let Some(rem) = bal.remaining {
        let color = if rem < 0.25 { level_color(rem) } else { "text" };
        let right = match &bal.amount {
            Some(a) => format!("{a} left"),
            None => format!("{} left", allowance::percent(rem)),
        };
        return (spent, right, color);
    }
    match &bal.amount {
        Some(a) => (spent, format!("{a} left"), "text"),
        None => (None, spent.unwrap_or_else(|| "—".to_owned()), "text"),
    }
}

pub(crate) fn source_key(emitted: &Emitted) -> SourceKey {
    (emitted.plugin.clone(), emitted.source.id.clone())
}

pub(crate) fn source_node_id(pane_key: &str, plugin: &str, source_id: &str) -> String {
    format!("allow-{pane_key}-{plugin}-{source_id}")
}

pub(crate) fn confirm_node_id(pane_key: &str, plugin: &str, source_id: &str) -> String {
    format!("allow-confirm-{pane_key}-{plugin}-{source_id}")
}

/// Length-prefixed encoding so arbitrary ids (including colons) round-trip
/// safely inside action arguments.
pub(crate) fn encode_args(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        out.push_str(&part.len().to_string());
        out.push(':');
        out.push_str(part);
    }
    out
}

pub(crate) fn decode_args(mut raw: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    while !raw.is_empty() {
        let (len_str, rest) = raw.split_once(':')?;
        let len: usize = len_str.parse().ok()?;
        let (part, tail) = rest.split_at_checked(len)?;
        out.push(part.to_owned());
        raw = tail;
    }
    Some(out)
}

pub(crate) fn decode_args_2(raw: &str) -> Option<[String; 2]> {
    let parts = decode_args(raw)?;
    <[String; 2]>::try_from(parts).ok()
}

pub(crate) fn decode_args_3(raw: &str) -> Option<[String; 3]> {
    let parts = decode_args(raw)?;
    <[String; 3]>::try_from(parts).ok()
}
