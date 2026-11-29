//! Background-loaded cache for cross-thread usage overviews (`host::usage-overview`).
//!
//! SQLite aggregation never runs on the main thread: a plugin call reads only
//! from this in-memory LRU cache and schedules an off-thread refresh on a miss
//! or when `store::database::turns_revision()` has moved past the cached copy.
//! Failed queries settle at the revision they ran against so they are not
//! retried on every redraw until committed turns advance. When saved turns
//! change, only plugins with a live view that read `usage-overview` are woken.

use std::collections::{HashMap, HashSet};

use gpui::{App, BorrowAppContext as _, Global};

use super::{
    interests::{self, Change},
    runtime::t,
    screen::Screen,
};
use crate::store::{
    database,
    usage::{self, Bucket, Overview, Query},
};

/// Distinct query slices kept warm in memory (e.g. Today / 7d / 30d / All plus
/// a few filtered views).
const MAX_ENTRIES: usize = 12;

#[derive(Default)]
struct Entry {
    data: Option<Overview>,
    /// Last query error and the `turns_revision` at which it occurred.
    error: Option<(u64, String)>,
    in_flight: bool,
    last_used: u64,
}

impl Entry {
    /// True once this entry has either succeeded or failed at `current_rev`,
    /// preventing unbounded retry loops on persistent errors.
    fn is_settled(&self, current_rev: u64) -> bool {
        self.data.as_ref().is_some_and(|d| d.revision == current_rev)
            || self.error.as_ref().is_some_and(|(rev, _)| *rev == current_rev)
    }
}

#[derive(Default)]
pub struct UsageOverviewCache {
    entries: HashMap<Query, Entry>,
    clock: u64,
    /// Views that read `usage-overview` during render: `view_id -> plugin_id`.
    /// `PluginView` allocates a fresh `view_id` for each `(plugin, surface,
    /// reference, props)`, so `view_id` alone identifies an overview view.
    watcher_views: HashMap<u64, String>,
    last_notified_rev: u64,
}

impl Global for UsageOverviewCache {}

impl UsageOverviewCache {
    fn peek_at(
        &self,
        query: &Query,
        view_id: Option<u64>,
        current_rev: u64,
    ) -> (t::UsageOverviewState, bool) {
        let unwatched = view_id.is_some_and(|id| !self.watcher_views.contains_key(&id));
        let Some(entry) = self.entries.get(query) else {
            return (t::UsageOverviewState { loading: true, data: None, error: None }, true);
        };
        let needs_refresh = !entry.is_settled(current_rev) && !entry.in_flight;
        let state = t::UsageOverviewState {
            loading: entry.in_flight || needs_refresh,
            data: entry.data.as_ref().map(to_wit_overview),
            error: entry.error.as_ref().map(|(_, msg)| msg.clone()),
        };
        (state, needs_refresh || unwatched)
    }

    fn begin_refresh(
        &mut self,
        plugin_id: &str,
        view_id: Option<u64>,
        query: &Query,
        current_rev: u64,
    ) -> bool {
        if let Some(id) = view_id {
            self.watcher_views.insert(id, plugin_id.to_owned());
        }
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        if !self.entries.contains_key(query)
            && self.entries.len() >= MAX_ENTRIES
            && let Some(evict) = self
                .entries
                .iter()
                .filter(|(_, e)| !e.in_flight)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&evict);
        }
        let entry = self.entries.entry(query.clone()).or_default();
        entry.last_used = tick;
        if entry.is_settled(current_rev) || entry.in_flight {
            false
        } else {
            entry.in_flight = true;
            true
        }
    }

    fn finish_refresh(&mut self, query: Query, req_rev: u64, result: anyhow::Result<Overview>) {
        let entry = self.entries.entry(query).or_default();
        entry.in_flight = false;
        match result {
            Ok(data) => {
                entry.data = Some(data);
                entry.error = None;
            }
            Err(err) => {
                log!("[usage] overview query failed: {err:#}");
                entry.error = Some((req_rev, err.to_string()));
            }
        }
    }

    fn collect_plugins_to_wake(&mut self, rev: u64, live_views: &HashSet<u64>) -> Vec<String> {
        if self.last_notified_rev == rev || self.watcher_views.is_empty() {
            return Vec::new();
        }
        self.last_notified_rev = rev;
        let mut plugins: Vec<String> = Vec::new();
        self.watcher_views.retain(|id, plugin| {
            let alive = live_views.contains(id);
            if alive && !plugins.iter().any(|p| p == plugin) {
                plugins.push(plugin.clone());
            }
            alive
        });
        plugins
    }
}

/// Convert a WIT `usage-query` into the store's `Query`.
pub fn from_wit_query(q: t::UsageQuery) -> Query {
    Query {
        from_at: q.from_at,
        to_at: q.to_at,
        bucket: match q.bucket {
            t::UsageBucket::Hour => Bucket::Hour,
            t::UsageBucket::Day => Bucket::Day,
        },
        utc_offset: q.utc_offset,
        project: q.project,
        provider: q.provider,
    }
}

/// Look up `query` in RAM. Returns `(state, needs_effect)` where `needs_effect`
/// is true if the entry is missing/stale (and not already in flight) or if
/// `view_id` isn't yet registered as watching this cache.
/// Never touches disk or mutates GPUI globals.
pub fn peek(query: &Query, view_id: Option<u64>, cx: &App) -> (t::UsageOverviewState, bool) {
    let current_rev = database::turns_revision();
    let Some(cache) = cx.try_global::<UsageOverviewCache>() else {
        return (t::UsageOverviewState { loading: true, data: None, error: None }, true);
    };
    cache.peek_at(query, view_id, current_rev)
}

/// Record that `view_id` of `plugin_id` depends on `usage-overview` and spawn
/// an off-thread refresh for `query` if it is missing or stale.
pub fn refresh(plugin_id: &str, view_id: Option<u64>, query: Query, cx: &mut App) {
    let current_rev = database::turns_revision();
    let should_spawn = cx.default_global::<UsageOverviewCache>().begin_refresh(
        plugin_id,
        view_id,
        &query,
        current_rev,
    );
    if !should_spawn {
        return;
    }

    let plugin = plugin_id.to_owned();
    let req = query.clone();
    cx.spawn(async move |cx| {
        let result = cx.background_executor().spawn(async move { usage::overview(&req) }).await;
        cx.update(|cx| {
            cx.default_global::<UsageOverviewCache>().finish_refresh(query, current_rev, result);
            interests::bump(Change::plugin(plugin), cx);
        });
    })
    .detach();
}

/// The ids of the views mounted now, on the Mac's screen and on phones: an
/// overview open on a phone needs waking as much as one on screen.
pub(crate) fn live_views(cx: &App) -> HashSet<u64> {
    let mut live: HashSet<u64> = cx
        .try_global::<Screen>()
        .map(|s| s.views.iter().map(|v| v.id).collect())
        .unwrap_or_default();
    live.extend(crate::remote::views::view_ids(cx));
    live
}

/// Wake any plugin that currently has an overview view on screen or on a
/// phone if saved turns have changed since the last notification.
pub fn notify_if_changed(cx: &mut App) {
    let rev = database::turns_revision();
    let Some(cache) = cx.try_global::<UsageOverviewCache>() else {
        return;
    };
    if cache.last_notified_rev == rev || cache.watcher_views.is_empty() {
        return;
    }
    let live = live_views(cx);

    let plugins = cx.update_global::<UsageOverviewCache, _>(|cache, _| {
        cache.collect_plugins_to_wake(rev, &live)
    });
    for plugin in plugins {
        interests::bump(Change::plugin(plugin), cx);
    }
}

fn to_wit_overview(o: &Overview) -> t::UsageOverviewData {
    t::UsageOverviewData {
        revision: o.revision,
        totals: t::UsageTotals {
            turns: o.totals.turns,
            threads: o.totals.threads,
            tokens_measured_turns: o.totals.tokens_measured_turns,
            usd_measured_turns: o.totals.usd_measured_turns,
            estimated_usd_turns: o.totals.estimated_usd_turns,
            input_tokens: o.totals.input_tokens,
            output_tokens: o.totals.output_tokens,
            cache_read_tokens: o.totals.cache_read_tokens,
            cache_written_5m_tokens: o.totals.cache_written_5m_tokens,
            cache_written_1h_tokens: o.totals.cache_written_1h_tokens,
            total_tokens: o.totals.total_tokens,
            cost_usd: o.totals.cost_usd,
            main_cost_usd: o.totals.main_cost_usd,
            sub_cost_usd: o.totals.sub_cost_usd,
            saved_usd: o.totals.saved_usd,
            request_count: o.totals.request_count,
            tool_call_count: o.totals.tool_call_count,
        },
        buckets: o
            .buckets
            .iter()
            .map(|b| t::UsageBucketRow {
                bucket_start: b.bucket_start,
                provider: b.provider.clone(),
                turns: b.turns,
                total_tokens: b.total_tokens,
                cost_usd: b.cost_usd,
                saved_usd: b.saved_usd,
            })
            .collect(),
        models: o
            .models
            .iter()
            .map(|m| t::UsageModelRow {
                provider: m.provider.clone(),
                model: m.model.clone(),
                turns: m.turns,
                input_tokens: m.input_tokens,
                output_tokens: m.output_tokens,
                cache_read_tokens: m.cache_read_tokens,
                cache_written_tokens: m.cache_written_tokens,
                total_tokens: m.total_tokens,
                cost_usd: m.cost_usd,
                saved_usd: m.saved_usd,
                estimated_usd: m.estimated_usd,
            })
            .collect(),
        projects: o
            .projects
            .iter()
            .map(|p| t::UsageProjectRow {
                project: p.project.clone(),
                threads: p.threads,
                turns: p.turns,
                total_tokens: p.total_tokens,
                cost_usd: p.cost_usd,
                saved_usd: p.saved_usd,
                estimated_usd: p.estimated_usd,
            })
            .collect(),
        threads_by_cost: o.threads_by_cost.iter().map(to_wit_thread).collect(),
        threads_by_tokens: o.threads_by_tokens.iter().map(to_wit_thread).collect(),
    }
}

fn to_wit_thread(r: &usage::ThreadRow) -> t::UsageThreadRow {
    t::UsageThreadRow {
        thread_id: r.thread_id.clone(),
        title: r.title.clone(),
        project: r.project.clone(),
        provider: r.provider.clone(),
        archived: r.archived,
        turns: r.turns,
        total_tokens: r.total_tokens,
        cost_usd: r.cost_usd,
        saved_usd: r.saved_usd,
        estimated_usd: r.estimated_usd,
        last_activity: r.last_activity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(from_at: Option<u64>) -> Query {
        Query {
            from_at,
            to_at: None,
            bucket: Bucket::Day,
            utc_offset: 0,
            project: None,
            provider: None,
        }
    }

    fn empty_overview(revision: u64) -> Overview {
        Overview {
            revision,
            totals: usage::Totals::default(),
            buckets: Vec::new(),
            models: Vec::new(),
            projects: Vec::new(),
            threads_by_cost: Vec::new(),
            threads_by_tokens: Vec::new(),
        }
    }

    #[test]
    fn failed_query_settles_at_its_revision_and_retries_only_after_revision_moves() {
        let mut cache = UsageOverviewCache::default();
        let q = query(Some(u64::MAX));

        assert!(cache.begin_refresh("hal.usage", Some(10), &q, 1));
        // Duplicate while in flight does not spawn again.
        assert!(!cache.begin_refresh("hal.usage", Some(10), &q, 1));

        cache.finish_refresh(q.clone(), 1, Err(anyhow::anyhow!("timestamp out of range")));
        let (state, needs_effect) = cache.peek_at(&q, Some(10), 1);
        assert!(!state.loading);
        assert!(state.data.is_none());
        assert_eq!(state.error.as_deref(), Some("timestamp out of range"));
        assert!(!needs_effect, "must not re-trigger refresh at same revision");
        assert!(!cache.begin_refresh("hal.usage", Some(10), &q, 1));

        // Once turns_revision advances, it retries cleanly and clears error on Ok.
        let (state, needs_effect) = cache.peek_at(&q, Some(10), 2);
        assert!(state.loading);
        assert!(needs_effect);
        assert!(cache.begin_refresh("hal.usage", Some(10), &q, 2));
        cache.finish_refresh(q.clone(), 2, Ok(empty_overview(2)));
        let (state, needs_effect) = cache.peek_at(&q, Some(10), 2);
        assert!(!state.loading);
        assert!(state.data.is_some());
        assert!(state.error.is_none());
        assert!(!needs_effect);
    }

    #[test]
    fn lru_eviction_skips_in_flight_entries_and_watchers_prune_closed_views() {
        let mut cache = UsageOverviewCache::default();
        let in_flight_q = query(Some(0));
        assert!(cache.begin_refresh("hal.usage", Some(1), &in_flight_q, 1));

        // Fill remaining slots with settled entries.
        for i in 1..MAX_ENTRIES {
            let q = query(Some(i as u64));
            assert!(cache.begin_refresh("hal.usage", Some(2), &q, 1));
            cache.finish_refresh(q, 1, Ok(empty_overview(1)));
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);

        // One more distinct query evicts the oldest idle entry (Some(1)), not Some(0) which is in_flight.
        let extra = query(Some(999));
        assert!(cache.begin_refresh("hal.usage", Some(3), &extra, 1));
        assert!(cache.entries.contains_key(&in_flight_q));
        assert!(!cache.entries.contains_key(&query(Some(1))));
        assert!(cache.entries.contains_key(&extra));

        // Watchers: views 1, 2, 3 registered; only view 2 is still live.
        let live = HashSet::from([2u64]);
        let woken = cache.collect_plugins_to_wake(2, &live);
        assert_eq!(woken, vec!["hal.usage".to_owned()]);
        assert_eq!(cache.watcher_views.len(), 1);
        assert!(cache.watcher_views.contains_key(&2));
        // Calling again at same revision wakes nobody.
        assert!(cache.collect_plugins_to_wake(2, &live).is_empty());
    }

    #[test]
    fn a_watcher_only_a_phone_shows_is_kept_and_woken() {
        let mut cache = UsageOverviewCache::default();
        assert!(cache.begin_refresh("hal.usage", Some(900), &query(None), 1));
        // 900 is a phone's view: `live_views` has it, the Mac's screen doesn't.
        let woken = cache.collect_plugins_to_wake(2, &HashSet::from([900u64]));
        assert_eq!(woken, ["hal.usage"]);
        assert!(cache.watcher_views.contains_key(&900));
    }
}
