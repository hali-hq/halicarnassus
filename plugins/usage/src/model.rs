//! A thread's usage, worked out: requests grouped into turns, their dollars
//! and what the cache saved, the cache's warm and cold spells, and a time
//! axis with long idle gaps squeezed out. Pure: no host calls, so it's
//! tested here.
//!
//! **Dollars without a price table.** Claude prices cache reads at 0.1x
//! input, 5-minute writes 1.25x, 1-hour writes 2x and output 5x. Each turn
//! says, per model, its tokens and what they cost, so a model's price per
//! input token in that turn is p = cost / (in + 0.1·read + 1.25·w5m +
//! 2·w1h + 5·out). A request costs p times its own weighted tokens, and
//! the cache saved p·(0.9·read − 0.25·w5m − 1.0·w1h) against sending it all
//! uncached: negative on a request that rewrote an expired cache.
//!
//! The turn's per-model figures include its subagents. The main agent's
//! share is the sum of its own requests; the subagents' is the rest.

pub use hal_sdk::usage::{
    Coverage, ModelInput as ModelIn, ModelPriceEntry, ModelRate, ReconciledSplit as Split, Tokens,
    TurnMetaInput, TurnStatus, add_opt,
};

/// Gaps between events longer than this (ms) are squeezed on the axis.
pub const SQUEEZE_MS: u64 = 5 * 60 * 1000;
/// The cache's lifetimes (ms).
pub const TTL_5M: u64 = 5 * 60 * 1000;
pub const TTL_1H: u64 = 60 * 60 * 1000;
/// A main request whose context is below this share of the one before it
/// counts as a compaction when nothing else says so.
const COMPACTION_DROP: f64 = 0.6;

// ---- What goes in -----------------------------------------------------------------

/// One API request, as recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestIn {
    pub turn_id: Option<String>,
    pub item: Option<u64>,
    pub at_ms: u64,
    pub model: String,
    pub subagent: Option<String>,
    pub tokens: Tokens,
}

/// A turn's end: its item, when (none for turns from before times were
/// recorded), the cost the `turn-end` item says, and the usage recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnIn {
    pub turn_id: Option<String>,
    pub item: u64,
    pub at_ms: Option<u64>,
    pub cost: Option<f64>,
    pub output_tokens: Option<u64>,
    pub is_error: bool,
    pub subtype: String,
    /// Whether the provider emitted a `TurnUsage` summary (even if `models` is empty).
    pub has_summary: bool,
    pub models: Vec<ModelIn>,
}

/// A user message: a marker on the axis and where a turn starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserIn {
    pub item: u64,
    pub at_ms: u64,
    pub text: String,
    /// A `/compact`: the context's size before and after, if known.
    pub compact: Option<(Option<u64>, Option<u64>)>,
}

/// Everything the model is built from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Input {
    pub thread_id: String,
    pub default_provider: String,
    pub thread_running: bool,
    pub requests: Vec<RequestIn>,
    pub turns: Vec<TurnIn>,
    pub turn_meta: Vec<TurnMetaInput>,
    pub users: Vec<UserIn>,
    pub prices: Vec<ModelPriceEntry>,
}

// ---- What comes out ---------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub item: Option<u64>,
    pub at_ms: u64,
    pub model: String,
    pub subagent: Option<String>,
    pub tokens: Tokens,
    /// Its price per input token (see the module docs); none without a cost.
    pub p: Option<f64>,
    /// Explicit per-million-token catalog/snapshot rate, when used.
    pub rate: Option<ModelRate>,
    /// The first main request after the cache expired.
    pub after_expiry: bool,
}

impl Request {
    pub fn cost(&self) -> Option<f64> {
        if let Some(rate) = self.rate {
            Some(rate.cost(&self.tokens))
        } else {
            self.p.map(|p| p * self.tokens.weight())
        }
    }

    pub fn saved(&self) -> Option<f64> {
        if let Some(rate) = self.rate {
            Some(rate.saved(&self.tokens))
        } else {
            self.p.map(|p| p * self.tokens.saved_weight())
        }
    }

    /// What writing the cache cost, for a request that rewrote it.
    pub fn write_cost(&self) -> Option<f64> {
        if let Some(rate) = self.rate {
            Some(rate.write_cost(&self.tokens))
        } else {
            let p = self.p?;
            Some(p * (1.25 * self.tokens.w5m as f64 + 2. * self.tokens.w1h as f64))
        }
    }

    pub fn parts_cost(&self) -> Option<[f64; 4]> {
        if let Some(rate) = self.rate {
            Some(rate.parts_cost(&self.tokens))
        } else {
            self.p.map(|p| self.tokens.parts_cost(p))
        }
    }

    pub fn is_main(&self) -> bool {
        self.subagent.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turn {
    /// Its `turn-end` item; none for the turn still running.
    pub item: Option<u64>,
    /// The user message that started it.
    pub user: Option<u64>,
    pub start_ms: u64,
    pub end_ms: u64,
    /// Main and subagent requests, oldest first.
    pub requests: Vec<Request>,
    pub main: Split,
    pub sub: Split,
    /// The models it used, as the turn reports them.
    pub models: Vec<String>,
    /// Recorded usage (requests or per-model figures), not just a cost.
    pub recorded: bool,
    /// What its `turn-end` item says it cost.
    pub reported: Option<f64>,
    /// Token coverage classification from the shared reconciler.
    pub token_coverage: Coverage,
    /// USD coverage classification from the shared reconciler.
    pub usd_coverage: Coverage,
    /// Exact `(read, written, input, output)` USD breakdown for main bar when estimated.
    pub main_parts_cost: Option<[f64; 4]>,
    /// Whether any part of this turn's USD came from catalog/snapshot estimates.
    pub estimated_usd: bool,
}

impl Turn {
    pub fn cost(&self) -> Option<f64> {
        add_opt(self.main.cost, self.sub.cost)
    }

    pub fn is_estimated_usd(&self) -> bool {
        self.estimated_usd
    }

    pub fn main_requests(&self) -> impl Iterator<Item = (usize, &Request)> {
        self.requests.iter().enumerate().filter(|(_, r)| r.is_main())
    }

    /// Its first main request came after the cache expired: what writing it
    /// again cost.
    pub fn rewrite(&self) -> Option<f64> {
        self.requests.iter().find(|r| r.after_expiry).and_then(Request::write_cost)
    }
}

/// A squeezed idle gap.
#[derive(Clone, Debug, PartialEq)]
pub struct Gap {
    pub from_ms: u64,
    pub to_ms: u64,
    /// The cache went cold during it.
    pub expired: bool,
}

impl Gap {
    pub fn label(&self) -> String {
        let idle = format!("idle {}", duration(self.to_ms - self.from_ms));
        if self.expired { format!("{idle} · cache expired") } else { idle }
    }
}

/// "45m", "2h", "2h 10m", "3d".
pub fn duration(ms: u64) -> String {
    let mins = ms / 60_000;
    match mins {
        0 => format!("{}s", ms / 1000),
        1..60 => format!("{mins}m"),
        60..1440 if mins.is_multiple_of(60) => format!("{}h", mins / 60),
        60..1440 => format!("{}h {}m", mins / 60, mins % 60),
        _ => format!("{}d", mins / 1440),
    }
}

/// A span of time the main agent's cache was warm or cold.
#[derive(Clone, Debug, PartialEq)]
pub struct Spell {
    pub from_ms: u64,
    pub to_ms: u64,
    pub warm: bool,
}

/// A marker above the bars.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkerKind {
    User(String),
    Compaction { before: Option<u64>, after: Option<u64> },
    ModelSwitch { from: String, to: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub at_ms: u64,
    /// The item to go to.
    pub item: Option<u64>,
    pub kind: MarkerKind,
}

/// The whole thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub turns: Vec<Turn>,
    pub main: Split,
    pub sub: Split,
    /// Turns that ended before the app recorded usage, with their costs.
    pub unrecorded: usize,
    /// Of those, the ones with no time at all (off the axis).
    pub timeless: usize,
    /// Any request read or wrote cache (Codex and local models don't).
    pub has_cache: bool,
    pub gaps: Vec<Gap>,
    pub spells: Vec<Spell>,
    pub markers: Vec<Marker>,
}

impl Usage {
    pub fn cost(&self) -> Option<f64> {
        add_opt(self.main.cost, self.sub.cost)
    }

    pub fn saved(&self) -> Option<f64> {
        add_opt(self.main.saved, self.sub.saved)
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Nothing recorded at all: only `turn-end` costs, if that.
    pub fn none_recorded(&self) -> bool {
        !self.turns.iter().any(|t| t.recorded)
    }

    /// Whether any turn with a USD cost uses catalog/snapshot estimates.
    pub fn has_estimated_usd(&self) -> bool {
        self.turns.iter().any(|t| t.cost().is_some() && t.is_estimated_usd())
    }
}

// ---- Working it out ---------------------------------------------------------------

fn to_reconcile_input(input: &Input) -> hal_sdk::usage::ReconcileInput {
    use hal_sdk::usage::{ReconcileInput, RequestInput, TurnEndInput, TurnSummaryInput, UserInput};

    let requests = input
        .requests
        .iter()
        .map(|r| RequestInput {
            turn_id: r.turn_id.clone(),
            item: r.item,
            at_ms: r.at_ms,
            model: r.model.clone(),
            subagent: r.subagent.clone(),
            tokens: r.tokens,
        })
        .collect();
    let mut summaries = Vec::new();
    let mut turn_ends = Vec::with_capacity(input.turns.len());
    for t in &input.turns {
        if t.has_summary || !t.models.is_empty() {
            summaries.push(TurnSummaryInput {
                turn_id: t.turn_id.clone(),
                item: t.item,
                at_ms: t.at_ms.unwrap_or(0),
                models: t.models.clone(),
            });
        }
        turn_ends.push(TurnEndInput {
            turn_id: t.turn_id.clone(),
            item: t.item,
            at_ms: t.at_ms,
            cost: t.cost,
            output_tokens: t.output_tokens,
            is_error: t.is_error,
            subtype: t.subtype.clone(),
        });
    }
    let users = input
        .users
        .iter()
        .map(|u| UserInput { turn_id: None, item: u.item, at_ms: Some(u.at_ms) })
        .collect();
    ReconcileInput {
        thread_id: input.thread_id.clone(),
        default_provider: input.default_provider.clone(),
        thread_running: input.thread_running,
        requests,
        summaries,
        turn_ends,
        turn_meta: input.turn_meta.clone(),
        users,
        tool_calls: Vec::new(),
        prices: input.prices.clone(),
    }
}

/// Build the model using the shared [`hal_sdk::usage::reconcile`] engine so
/// the Usage panel and SQL `turn_usage` aggregates agree identically.
pub fn build(input: &Input) -> Usage {
    let reconciled = hal_sdk::usage::reconcile(&to_reconcile_input(input));

    let mut usage = Usage { main: reconciled.main, sub: reconciled.sub, ..Usage::default() };
    for rt in reconciled.turns {
        let Some(end_ms) = rt.ended_at_ms else {
            // Timeless turn: counted in `usage.main` / `usage.sub`, not on the axis.
            if rt.end_item.is_some() {
                usage.timeless += 1;
                if !rt.recorded {
                    usage.unrecorded += 1;
                }
            }
            continue;
        };
        // A trailing unended user prompt with no requests or cost has no bar yet.
        if rt.end_item.is_none() && rt.requests.is_empty() && rt.cost().is_none() {
            continue;
        }
        let start_ms = rt.start_ms.unwrap_or(end_ms);
        if !rt.recorded {
            usage.unrecorded += 1;
        }
        let requests = rt
            .requests
            .into_iter()
            .map(|r| Request {
                item: r.item,
                at_ms: r.at_ms,
                model: r.model,
                subagent: r.subagent,
                tokens: r.tokens,
                p: r.p,
                rate: r.rate,
                after_expiry: false,
            })
            .collect();
        usage.turns.push(Turn {
            item: rt.end_item,
            user: rt.user_item,
            start_ms,
            end_ms,
            requests,
            main: rt.main,
            sub: rt.sub,
            models: rt.models,
            recorded: rt.recorded,
            reported: rt.reported_cost,
            token_coverage: rt.token_coverage,
            usd_coverage: rt.usd_coverage,
            main_parts_cost: rt.main_parts_cost,
            estimated_usd: rt.estimated_usd,
        });
    }

    usage.has_cache = usage.turns.iter().any(|t| {
        t.requests.iter().any(|r| r.tokens.uses_cache())
            || t.main.tokens.uses_cache()
            || t.sub.tokens.uses_cache()
    });
    if usage.has_cache {
        usage.spells = mark_expiries(&mut usage.turns);
    }
    let mut by_time: Vec<&UserIn> = input.users.iter().collect();
    by_time.sort_by_key(|u| u.at_ms);
    usage.gaps = gaps(&usage, &by_time);
    usage.markers = markers(&usage.turns, &by_time);
    usage
}

/// The cache's lifetime after a request: an hour if the last write was a
/// 1-hour one.
fn ttl(last_write_1h: bool) -> u64 {
    if last_write_1h { TTL_1H } else { TTL_5M }
}

/// Flag the first main request after each expiry, and return the warm and
/// cold spells between main requests.
fn mark_expiries(turns: &mut [Turn]) -> Vec<Spell> {
    let mut spells: Vec<Spell> = Vec::new();
    let mut push = |from_ms: u64, to_ms: u64, warm: bool| {
        if to_ms <= from_ms {
            return;
        }
        match spells.last_mut() {
            Some(last) if last.warm == warm && last.to_ms >= from_ms => last.to_ms = to_ms,
            _ => spells.push(Spell { from_ms, to_ms, warm }),
        }
    };
    let mut last: Option<u64> = None;
    let mut long = false;
    for turn in turns.iter_mut() {
        for req in turn.requests.iter_mut().filter(|r| r.is_main()) {
            if let Some(prev) = last {
                let life = ttl(long);
                if req.at_ms.saturating_sub(prev) > life {
                    push(prev, prev + life, true);
                    push(prev + life, req.at_ms, false);
                    req.after_expiry = req.tokens.written() > 0;
                } else {
                    push(prev, req.at_ms, true);
                }
            }
            if req.tokens.written() > 0 {
                long = req.tokens.w1h > 0;
            }
            if req.tokens.uses_cache() {
                last = Some(req.at_ms);
            }
        }
    }
    if let Some(prev) = last {
        push(prev, prev + ttl(long), true);
    }
    spells
}

/// Long stretches with nothing happening, within the turns' span (a user
/// message whose turn never ended can come before the first turn).
fn gaps(usage: &Usage, users: &[&UserIn]) -> Vec<Gap> {
    let start = usage.turns.iter().map(|t| t.start_ms).min().unwrap_or(0);
    let end = usage.turns.iter().map(|t| t.end_ms).max().unwrap_or(0);
    let mut times: Vec<u64> = usage
        .turns
        .iter()
        .flat_map(|t| [t.start_ms, t.end_ms].into_iter().chain(t.requests.iter().map(|r| r.at_ms)))
        .chain(users.iter().map(|u| u.at_ms))
        .filter(|t| (start..=end).contains(t))
        .collect();
    times.sort_unstable();
    times.dedup();
    times
        .windows(2)
        .filter(|w| {
            w[1] - w[0] > SQUEEZE_MS
                // A turn with no per-request logs (e.g. Antigravity turn-summary usage)
                // is actively running across `start_ms..=end_ms`, not idle.
                && !usage
                    .turns
                    .iter()
                    .any(|t| t.requests.is_empty() && t.start_ms <= w[0] && w[1] <= t.end_ms)
        })
        .map(|w| Gap {
            from_ms: w[0],
            to_ms: w[1],
            expired: usage.spells.iter().any(|s| !s.warm && s.from_ms < w[1] && s.to_ms > w[0]),
        })
        .collect()
}

fn markers(turns: &[Turn], users: &[&UserIn]) -> Vec<Marker> {
    let mut out: Vec<Marker> = Vec::new();
    for u in users {
        // A message's time holds whole seconds only: keep it after the turns
        // that ended before it, in the same second.
        let at_ms = turns
            .iter()
            .filter(|t| t.item.is_some_and(|end| end < u.item))
            .map(|t| t.end_ms)
            .fold(u.at_ms, u64::max);
        match u.compact {
            Some((before, after)) => out.push(Marker {
                at_ms,
                item: Some(u.item),
                kind: MarkerKind::Compaction { before, after },
            }),
            None => out.push(Marker {
                at_ms,
                item: Some(u.item),
                kind: MarkerKind::User(u.text.clone()),
            }),
        }
    }
    let compacted: Vec<u64> =
        users.iter().filter(|u| u.compact.is_some()).map(|u| u.at_ms).collect();
    let mut model: Option<&str> = None;
    let mut context: Option<(u64, u64)> = None;
    for req in turns.iter().flat_map(|t| t.requests.iter()).filter(|r| r.is_main()) {
        if let Some(from) = model.filter(|m| *m != req.model) {
            out.push(Marker {
                at_ms: req.at_ms,
                item: req.item,
                kind: MarkerKind::ModelSwitch { from: from.to_owned(), to: req.model.clone() },
            });
        }
        model = Some(&req.model);
        let size = req.tokens.context();
        // A drop no `/compact` explains: Claude Code compacted on its own.
        if let Some((at, before)) = context
            && (size as f64) < before as f64 * COMPACTION_DROP
            // A `/compact`'s time is whole seconds.
            && !compacted.iter().any(|c| c + 999 >= at && *c <= req.at_ms)
        {
            out.push(Marker {
                at_ms: req.at_ms,
                item: req.item,
                kind: MarkerKind::Compaction { before: Some(before), after: Some(size) },
            });
        }
        context = Some((req.at_ms, size));
    }
    out.sort_by_key(|m| m.at_ms);
    out
}

// ---- The axis ---------------------------------------------------------------------

/// The most of a fitted chart's width its idle gaps may take.
const GAPS_SHARE: f64 = 0.4;

/// How the axis is drawn: pixels per active second, and each squeezed
/// gap's width (narrower than usual when fitting a thread with many).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub pps: f64,
    pub gap: f64,
}

/// Real time, with each idle gap squeezed to `gap_px` pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    pub start_ms: u64,
    pub end_ms: u64,
    /// Squeezed gaps, by time.
    pub gaps: Vec<(u64, u64)>,
    pub gap_px: f64,
    /// Time skipped by the gaps before each one (ms), so a time's place is
    /// a binary search away: a long thread has hundreds of gaps and
    /// thousands of points to place on every chart drawn.
    skipped_before: Vec<u64>,
}

impl Axis {
    pub fn new(usage: &Usage, gap_px: f64) -> Axis {
        let start_ms = usage.turns.iter().map(|t| t.start_ms).min().unwrap_or(0);
        let end_ms = usage.turns.iter().map(|t| t.end_ms).max().unwrap_or(start_ms);
        let gaps: Vec<(u64, u64)> = usage.gaps.iter().map(|g| (g.from_ms, g.to_ms)).collect();
        let skipped_before = gaps
            .iter()
            .scan(0, |sum, (from, to)| {
                let before = *sum;
                *sum += to - from;
                Some(before)
            })
            .collect();
        Axis { start_ms, end_ms, gaps, gap_px, skipped_before }
    }

    /// Seconds of real time shown (gaps left out).
    pub fn active_secs(&self) -> f64 {
        self.secs_at(self.end_ms).0
    }

    /// (active seconds before `ms`, gaps before it, fractional inside one).
    fn secs_at(&self, ms: u64) -> (f64, f64) {
        let ms = ms.clamp(self.start_ms, self.end_ms.max(self.start_ms));
        // The gaps over by `ms`, then the one it may be inside.
        let done = self.gaps.partition_point(|&(_, to)| to <= ms);
        let mut skipped = self.skipped_before.get(done).copied().unwrap_or_else(|| {
            self.skipped_before.last().copied().unwrap_or(0)
                + self.gaps.last().map_or(0, |(from, to)| to - from)
        });
        let mut gaps = done as f64;
        if let Some(&(from, to)) = self.gaps.get(done)
            && ms > from
        {
            skipped += ms - from;
            gaps += (ms - from) as f64 / (to - from) as f64;
        }
        (ms.saturating_sub(self.start_ms).saturating_sub(skipped) as f64 / 1000., gaps)
    }

    /// The x of a time at a scale.
    pub fn x(&self, ms: u64, scale: Scale) -> f64 {
        let (secs, gaps) = self.secs_at(ms);
        secs * scale.pps + gaps * scale.gap
    }

    /// How wide the whole axis is at a scale.
    #[cfg(test)]
    pub fn width(&self, scale: Scale) -> f64 {
        self.x(self.end_ms, scale)
    }

    /// `pps` pixels per active second, each gap its usual width.
    #[cfg(test)]
    pub fn at(&self, pps: f64) -> Scale {
        Scale { pps, gap: self.gap_px }
    }

    /// The scale that fits the axis in `width` px. Gaps keep their width
    /// while they take at most [`GAPS_SHARE`] of it, and shrink to it after.
    pub fn fit(&self, width: f64) -> Scale {
        let n = self.gaps.len() as f64;
        let gap = if n > 0. { self.gap_px.min(width * GAPS_SHARE / n) } else { self.gap_px };
        let room = (width - n * gap).max(0.);
        Scale { pps: room / self.active_secs().max(1.), gap }
    }

    /// The time at `x` (the inverse of [`Axis::x`]).
    pub fn ms_at(&self, x: f64, scale: Scale) -> u64 {
        let (mut lo, mut hi) = (self.start_ms, self.end_ms.max(self.start_ms));
        while hi - lo > 500 {
            let mid = lo + (hi - lo) / 2;
            if self.x(mid, scale) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

// ---- Bars -------------------------------------------------------------------------

/// A bar: a turn, or one of an expanded turn's main requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BarId {
    pub turn: usize,
    pub request: Option<usize>,
}

/// What a bar stands for: (tokens, cost, saved), main agent only.
pub fn bar_tokens(usage: &Usage, id: BarId) -> Option<(Tokens, Option<f64>, Option<f64>)> {
    let turn = usage.turns.get(id.turn)?;
    match id.request {
        Some(ri) => {
            let r = turn.requests.get(ri)?;
            Some((r.tokens, r.cost(), r.saved()))
        }
        None => Some((turn.main.tokens, turn.main.cost, turn.main.saved)),
    }
}

/// Exact `(read, written, input, output)` USD breakdown for a bar priced by [`ModelRate`].
pub fn bar_parts_cost(usage: &Usage, id: BarId) -> Option<[f64; 4]> {
    let turn = usage.turns.get(id.turn)?;
    match id.request {
        Some(ri) => turn.requests.get(ri)?.parts_cost(),
        None => turn.main_parts_cost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn tokens(input: u64, read: u64, w5m: u64, w1h: u64, output: u64) -> Tokens {
        Tokens { input, output, read, w5m, w1h }
    }

    fn req(at_ms: u64, t: Tokens) -> RequestIn {
        RequestIn {
            turn_id: None,
            item: Some(at_ms * 10),
            at_ms,
            model: "opus".into(),
            subagent: None,
            tokens: t,
        }
    }

    /// A turn-end's item, after the requests made up to `at_ms` (whose
    /// items are `at_ms * 10`).
    fn end_item(at_ms: u64) -> u64 {
        at_ms * 10 + 5
    }

    fn turn(at_ms: u64, cost: Option<f64>, models: Vec<ModelIn>) -> TurnIn {
        TurnIn {
            item: end_item(at_ms),
            at_ms: Some(at_ms),
            cost,
            has_summary: !models.is_empty(),
            models,
            ..TurnIn::default()
        }
    }

    fn model(name: &str, tokens: Tokens, cost: Option<f64>) -> ModelIn {
        ModelIn { model: name.into(), tokens, cost }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn savings_follow_the_price_ratios() {
        // Haiku: $1/M input. A turn reading 1M and writing 100k (5m).
        let t = tokens(10_000, 1_000_000, 100_000, 0, 2_000);
        let cost = (10_000. + 100_000. + 125_000. + 10_000.) / 1e6;
        let input = Input {
            requests: vec![req(1000, t)],
            turns: vec![TurnIn {
                item: end_item(2000),
                at_ms: Some(2000),
                cost: Some(cost),
                models: vec![ModelIn { model: "opus".into(), tokens: t, cost: Some(cost) }],
                ..TurnIn::default()
            }],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        let turn = &usage.turns[0];
        assert!(close(turn.requests[0].p.unwrap(), 1e-6));
        // 0.9·1M − 0.25·100k = 875k input tokens = $0.875.
        assert!(close(turn.main.saved.unwrap(), 0.875));
        assert!(close(turn.main.cost.unwrap(), cost));
        assert_eq!(turn.sub.cost, None);
        assert!(close(usage.main.tokens.hit_rate().unwrap(), 1_000_000. / 1_110_000.));
    }

    #[test]
    fn a_rewrite_saves_less_than_nothing() {
        let t = tokens(0, 0, 0, 1_000, 0);
        assert!(close(t.saved_weight(), -1000.));
    }

    #[test]
    fn subagents_get_the_turns_remainder() {
        let main = tokens(100, 0, 0, 0, 100); // weight 600
        let mut sub_req = req(1500, tokens(200, 0, 0, 0, 0));
        sub_req.subagent = Some("toolu_1".into());
        let total = tokens(300, 0, 0, 0, 100); // weight 800
        let input = Input {
            requests: vec![req(1000, main), sub_req],
            turns: vec![TurnIn {
                item: end_item(2000),
                at_ms: Some(2000),
                cost: None,
                models: vec![ModelIn { model: "opus".into(), tokens: total, cost: Some(0.8) }],
                ..TurnIn::default()
            }],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        let turn = &usage.turns[0];
        assert!(close(turn.main.cost.unwrap(), 0.6));
        assert!(close(turn.sub.cost.unwrap(), 0.2));
        assert_eq!(turn.sub.tokens.input, 200);
        assert!(close(usage.cost().unwrap(), 0.8));
    }

    #[test]
    fn what_no_request_accounts_for_is_the_main_agents() {
        let main = tokens(100, 0, 0, 0, 100); // weight 600
        let compact = tokens(1000, 0, 0, 0, 0);
        let mut both = main;
        both.add(&compact);
        let input = Input {
            requests: vec![req(1000, main)],
            turns: vec![
                // A request plus a compaction no request was recorded for,
                // and a turn-end that says more than the models (a resumed
                // session's, counting earlier turns again): the models win.
                TurnIn {
                    item: end_item(2000),
                    at_ms: Some(2000),
                    cost: Some(2.0),
                    models: vec![ModelIn { model: "opus".into(), tokens: both, cost: Some(1.6) }],
                    ..TurnIn::default()
                },
                // A `/compact`: no requests at all.
                TurnIn {
                    item: end_item(3000),
                    at_ms: Some(3000),
                    cost: Some(0.5),
                    models: vec![ModelIn {
                        model: "opus".into(),
                        tokens: compact,
                        cost: Some(0.5),
                    }],
                    ..TurnIn::default()
                },
            ],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        assert!(close(usage.turns[0].main.cost.unwrap(), 1.6));
        assert_eq!(usage.turns[0].sub.cost, None);
        assert_eq!(usage.turns[0].main.tokens, both);
        assert!(close(usage.turns[1].main.cost.unwrap(), 0.5));
        assert_eq!(usage.sub.cost, None);
        assert!(close(usage.cost().unwrap(), 2.1));
    }

    #[test]
    fn a_turn_with_figures_but_no_requests_is_the_main_agents() {
        let t = tokens(1000, 0, 0, 0, 100);
        let usage = build(&Input {
            requests: vec![],
            turns: vec![turn(1000, None, vec![model("opus", t, Some(0.8))])],
            users: vec![],
            ..Input::default()
        });
        assert!(close(usage.turns[0].main.cost.unwrap(), 0.8));
        assert_eq!(usage.turns[0].sub.cost, None);
        assert_eq!(usage.turns[0].main.tokens, t);
        assert_eq!(usage.sub.cost, None);
    }

    #[test]
    fn a_message_before_the_first_turn_doesnt_break_the_axis() {
        let t = tokens(10, 0, 0, 0, 10);
        // A message whose turn never ended; tried again 20 minutes later.
        let usage = build(&Input {
            requests: vec![req(20 * MIN + 1000, t)],
            turns: vec![turn(20 * MIN + 2000, Some(0.1), vec![])],
            users: vec![
                UserIn { item: 1, at_ms: 0, text: "first".into(), compact: None },
                UserIn { item: 2, at_ms: 20 * MIN, text: "again".into(), compact: None },
            ],
            ..Input::default()
        });
        assert_eq!(usage.turns[0].user, Some(2));
        assert!(usage.gaps.is_empty());
        let axis = Axis::new(&usage, 40.);
        assert!(close(axis.x(0, axis.at(1.)), 0.));
        assert!(close(axis.width(axis.at(1.)), 2.));
    }

    #[test]
    fn whole_second_turn_ends_keep_their_last_reply() {
        let t = tokens(10, 0, 0, 0, 10);
        // The reply lands at 10.7 s, its turn-end says 10 s; the next turn's
        // message, queued, is in that same second.
        let usage = build(&Input {
            requests: vec![
                RequestIn {
                    turn_id: None,
                    item: Some(20),
                    at_ms: 10_700,
                    model: "opus".into(),
                    subagent: None,
                    tokens: t,
                },
                RequestIn {
                    turn_id: None,
                    item: Some(30),
                    at_ms: 15_000,
                    model: "opus".into(),
                    subagent: None,
                    tokens: t,
                },
            ],
            turns: vec![
                TurnIn { item: 25, at_ms: Some(10_000), cost: Some(0.1), ..TurnIn::default() },
                TurnIn { item: 35, at_ms: Some(16_000), cost: Some(0.1), ..TurnIn::default() },
            ],
            users: vec![
                UserIn { item: 10, at_ms: 9_000, text: "one".into(), compact: None },
                UserIn { item: 26, at_ms: 10_000, text: "two".into(), compact: None },
            ],
            ..Input::default()
        });
        assert_eq!(usage.turns.len(), 2);
        assert_eq!(usage.turns[0].requests[0].item, Some(20));
        assert_eq!(usage.turns[0].end_ms, 10_700);
        assert_eq!(usage.turns[1].requests[0].item, Some(30));
        assert_eq!(usage.turns[0].user, Some(10));
        assert_eq!(usage.turns[1].user, Some(26));
    }

    #[test]
    fn requests_after_the_last_turn_end_are_the_running_turn() {
        let t = tokens(10, 0, 0, 0, 10);
        let usage = build(&Input {
            requests: vec![req(100, t), req(300, t), req(400, t)],
            turns: vec![turn(200, Some(0.1), vec![])],
            users: vec![UserIn { item: 2501, at_ms: 250, text: "go on".into(), compact: None }],
            ..Input::default()
        });
        assert_eq!(usage.turns.len(), 2);
        let running = &usage.turns[1];
        assert_eq!(running.item, None);
        assert_eq!(running.requests.len(), 2);
        assert_eq!(running.user, Some(2501));
        assert_eq!((running.start_ms, running.end_ms), (250, 400));
        assert_eq!(running.cost(), None);
    }

    #[test]
    fn a_model_without_a_cost_has_no_price() {
        let a = tokens(100, 0, 0, 0, 0);
        let mut local = req(200, a);
        local.model = "local".into();
        let usage = build(&Input {
            requests: vec![req(100, a), local],
            turns: vec![turn(
                300,
                None,
                vec![model("opus", a, Some(0.5)), model("local", a, None)],
            )],
            users: vec![],
            ..Input::default()
        });
        let turn = &usage.turns[0];
        assert!(close(turn.requests[0].cost().unwrap(), 0.5));
        assert_eq!(turn.requests[1].cost(), None);
        assert!(close(turn.main.cost.unwrap(), 0.5));
    }

    #[test]
    fn main_requests_heavier_than_the_totals_cost_no_more_than_the_turn() {
        let big = tokens(1000, 0, 0, 0, 0);
        let small = tokens(100, 0, 0, 0, 0);
        let usage = build(&Input {
            requests: vec![req(100, big)],
            turns: vec![turn(200, None, vec![model("opus", small, Some(0.1))])],
            users: vec![],
            ..Input::default()
        });
        let turn = &usage.turns[0];
        assert!(close(turn.cost().unwrap(), 0.1));
        assert_eq!(turn.sub.cost, None);
    }

    #[test]
    fn requests_group_into_the_turn_that_ended_after_them() {
        let t = tokens(1, 0, 0, 0, 1);
        let input = Input {
            requests: vec![req(100, t), req(200, t), req(300, t), req(500, t), req(900, t)],
            turns: vec![
                TurnIn {
                    item: end_item(300),
                    at_ms: Some(300),
                    cost: Some(0.3),
                    ..TurnIn::default()
                },
                TurnIn {
                    item: end_item(600),
                    at_ms: Some(600),
                    cost: Some(0.1),
                    ..TurnIn::default()
                },
                // Before times were recorded.
                TurnIn { item: 0, at_ms: None, cost: Some(1.0), ..TurnIn::default() },
            ],
            users: vec![UserIn { item: 4001, at_ms: 400, text: "hi".into(), compact: None }],
            ..Input::default()
        };
        let usage = build(&input);
        assert_eq!(usage.turns.len(), 3);
        assert_eq!(usage.turns[0].requests.len(), 3);
        assert_eq!(usage.turns[1].requests.len(), 1);
        assert_eq!(usage.turns[1].user, Some(4001));
        assert_eq!(usage.turns[1].start_ms, 400);
        // The one after the last end is the running turn.
        assert_eq!(usage.turns[2].item, None);
        assert_eq!(usage.turns[2].requests.len(), 1);
        assert_eq!(usage.timeless, 1);
        // turn-end cost split across requests by weight; the old turn counts too.
        assert!(close(usage.turns[0].requests[0].cost().unwrap(), 0.1));
        assert!(close(usage.cost().unwrap(), 1.4));
    }

    #[test]
    fn idle_gaps_are_squeezed_and_say_whether_the_cache_expired() {
        let w = tokens(10, 0, 1000, 0, 10);
        let r = tokens(10, 1000, 0, 0, 10);
        let h = 60 * MIN;
        let input = Input {
            requests: vec![req(0, w), req(MIN, r), req(3 * MIN, r), req(2 * h + 3 * MIN, w)],
            turns: vec![
                TurnIn {
                    item: end_item(3 * MIN),
                    at_ms: Some(3 * MIN),
                    cost: Some(0.1),
                    ..TurnIn::default()
                },
                TurnIn {
                    item: end_item(2 * h + 4 * MIN),
                    at_ms: Some(2 * h + 4 * MIN),
                    cost: Some(0.1),
                    ..TurnIn::default()
                },
            ],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        assert_eq!(usage.gaps.len(), 1);
        assert_eq!(usage.gaps[0].label(), "idle 2h · cache expired");
        assert!(usage.turns[1].requests[0].after_expiry);
        assert!(usage.turns[1].rewrite().is_some());
        let axis = Axis::new(&usage, 40.);
        // 3 min before the gap, 1 min after: 4 active minutes, one gap.
        assert!(close(axis.active_secs(), 240.));
        assert!(close(axis.x(2 * h + 4 * MIN, axis.at(1.)), 240. + 40.));
        assert!(close(axis.x(3 * MIN, axis.at(1.)), 180.));
        // Halfway through the gap is halfway across its squeezed width.
        assert!(close(axis.x(3 * MIN + (2 * h) / 2, axis.at(1.)), 200.));
        assert!(axis.ms_at(100., axis.at(1.)).abs_diff(100_000) <= 500);
        let fit = axis.fit(520.);
        assert!(close(axis.width(fit), 520.));
        assert!(close(fit.gap, 40.));
    }

    #[test]
    fn times_place_across_several_gaps() {
        let axis = Axis {
            start_ms: 0,
            end_ms: 100_000,
            gaps: vec![(10_000, 30_000), (40_000, 90_000)],
            gap_px: 10.,
            skipped_before: vec![0, 20_000],
        };
        // Before, inside, between and after the gaps.
        assert!(close(axis.x(5_000, axis.at(1.)), 5.));
        assert!(close(axis.x(20_000, axis.at(1.)), 10. + 5.));
        assert!(close(axis.x(35_000, axis.at(1.)), 15. + 10.));
        assert!(close(axis.x(65_000, axis.at(1.)), 20. + 15.));
        assert!(close(axis.x(100_000, axis.at(1.)), 30. + 20.));
        assert!(close(axis.active_secs(), 30.));
        // Too narrow for two 10 px gaps at their share: they shrink to fit.
        let fit = axis.fit(40.);
        assert!(close(fit.gap, 8.));
        assert!(close(axis.width(fit), 40.));
    }

    #[test]
    fn a_short_gap_keeps_the_cache_warm() {
        let w = tokens(10, 0, 1000, 0, 10);
        let r = tokens(10, 1000, 0, 0, 10);
        let input = Input {
            requests: vec![req(0, w), req(4 * MIN, r)],
            turns: vec![TurnIn {
                item: end_item(4 * MIN),
                at_ms: Some(4 * MIN),
                cost: Some(0.1),
                ..TurnIn::default()
            }],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        assert!(usage.gaps.is_empty());
        assert!(usage.spells.iter().all(|s| s.warm));
        assert!(!usage.turns[0].requests[1].after_expiry);
    }

    #[test]
    fn a_1h_write_keeps_the_cache_for_an_hour() {
        let w = tokens(10, 0, 0, 1000, 10);
        let r = tokens(10, 1000, 0, 0, 10);
        let input = Input {
            requests: vec![req(0, w), req(30 * MIN, r)],
            turns: vec![TurnIn {
                item: end_item(30 * MIN),
                at_ms: Some(30 * MIN),
                cost: Some(0.1),
                ..TurnIn::default()
            }],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        assert_eq!(usage.gaps.len(), 1);
        assert!(!usage.gaps[0].expired);
        assert_eq!(usage.gaps[0].label(), "idle 30m");
    }

    #[test]
    fn requestless_long_turn_does_not_create_idle_gap() {
        let t = tokens(50_000, 1_000_000, 0, 0, 10_000);
        // Antigravity emits TurnUsage summaries with no per-request logs.
        // Turn 1 runs for 39 minutes (0..39m), then 20m idle, then Turn 2 runs for 10m (59m..69m).
        let input = Input {
            default_provider: "hal.antigravity".into(),
            requests: vec![],
            turns: vec![
                turn(39 * MIN, Some(9.63), vec![model("gemini-4-neon", t, Some(9.63))]),
                turn(69 * MIN, Some(1.20), vec![model("gemini-4-neon", t, Some(1.20))]),
            ],
            users: vec![
                UserIn { item: 1, at_ms: 0, text: "first".into(), compact: None },
                UserIn {
                    item: end_item(39 * MIN) + 1,
                    at_ms: 59 * MIN,
                    text: "second".into(),
                    compact: None,
                },
            ],
            ..Input::default()
        };
        let usage = build(&input);
        assert_eq!(usage.turns.len(), 2);
        // Only the real 20-minute break between Turn 1 and Turn 2 is an idle gap.
        assert_eq!(usage.gaps.len(), 1);
        assert_eq!(usage.gaps[0].from_ms, 39 * MIN);
        assert_eq!(usage.gaps[0].to_ms, 59 * MIN);
        assert_eq!(usage.gaps[0].label(), "idle 20m");
    }

    #[test]
    fn markers_note_model_switches_and_compactions() {
        let big = tokens(10, 100_000, 0, 0, 10);
        let small = tokens(10, 10_000, 1000, 0, 10);
        let mut other = req(300, small);
        other.model = "haiku".into();
        let input = Input {
            requests: vec![req(100, big), req(200, big), other],
            turns: vec![TurnIn {
                item: end_item(400),
                at_ms: Some(400),
                cost: Some(0.3),
                ..TurnIn::default()
            }],
            users: vec![UserIn { item: 501, at_ms: 50, text: "go".into(), compact: None }],
            ..Input::default()
        };
        let usage = build(&input);
        let kinds: Vec<&MarkerKind> = usage.markers.iter().map(|m| &m.kind).collect();
        assert!(matches!(kinds[0], MarkerKind::User(t) if t == "go"));
        assert!(
            kinds.iter().any(|k| matches!(k, MarkerKind::ModelSwitch { to, .. } if to == "haiku"))
        );
        assert!(kinds.iter().any(|k| matches!(k, MarkerKind::Compaction { .. })));
    }

    /// A `/compact` sent after a turn ended in the same second sorts after
    /// that turn, though its time holds whole seconds only.
    #[test]
    fn a_compaction_in_the_same_second_as_a_turn_comes_after_it() {
        let t = tokens(10, 1000, 0, 0, 10);
        let input = Input {
            requests: vec![req(12_300, t), req(14_000, t)],
            turns: vec![
                TurnIn { item: end_item(12_800), at_ms: Some(12_800), ..TurnIn::default() },
                TurnIn { item: end_item(15_000), at_ms: Some(15_000), ..TurnIn::default() },
            ],
            users: vec![
                UserIn { item: 1, at_ms: 12_000, text: "go".into(), compact: None },
                UserIn {
                    item: end_item(12_800) + 1,
                    at_ms: 12_000,
                    text: "/compact".into(),
                    compact: Some((Some(1000), Some(100))),
                },
                UserIn {
                    item: end_item(12_800) + 2,
                    at_ms: 13_000,
                    text: "next".into(),
                    compact: None,
                },
            ],
            ..Input::default()
        };
        let usage = build(&input);
        let compact = usage
            .markers
            .iter()
            .find(|m| matches!(m.kind, MarkerKind::Compaction { .. }))
            .expect("a compaction marker");
        assert!(compact.at_ms >= usage.turns[0].end_ms, "{compact:?} vs {:?}", usage.turns[0]);
        assert!(compact.at_ms <= usage.turns[1].start_ms);
        // The user message that started the first turn keeps its time.
        assert_eq!(usage.markers[0].kind, MarkerKind::User("go".into()));
        assert_eq!(usage.markers[0].at_ms, 12_000);
        assert!(usage.markers.is_sorted_by_key(|m| m.at_ms));
    }

    #[test]
    fn providers_without_cache_have_no_cache_parts() {
        let t = tokens(1000, 0, 0, 0, 100);
        let input = Input {
            requests: vec![req(100, t)],
            turns: vec![TurnIn {
                item: end_item(200),
                at_ms: Some(200),
                cost: None,
                ..TurnIn::default()
            }],
            users: vec![],
            ..Input::default()
        };
        let usage = build(&input);
        assert!(!usage.has_cache);
        assert!(usage.spells.is_empty());
        assert_eq!(usage.cost(), None);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration(45 * MIN), "45m");
        assert_eq!(duration(120 * MIN), "2h");
        assert_eq!(duration(130 * MIN), "2h 10m");
        assert_eq!(duration(3 * 1440 * MIN), "3d");
    }

    #[test]
    fn panel_model_agrees_with_shared_reconciler_on_turn_ids_coverage_and_zero_turns() {
        let main = tokens(100, 1000, 200, 0, 50);
        let sub_req = RequestIn {
            turn_id: Some("t1".into()),
            item: None,
            at_ms: 9_000, // arrives after turn 2, still belongs to t1 via turn_id!
            model: "opus".into(),
            subagent: Some("toolu_bg".into()),
            tokens: tokens(200, 500, 0, 100, 10),
        };
        let input = Input {
            thread_id: "thr".into(),
            default_provider: "hal.claude".into(),
            thread_running: false,
            requests: vec![
                RequestIn {
                    turn_id: Some("t1".into()),
                    item: Some(2),
                    at_ms: 1_000,
                    model: "opus".into(),
                    subagent: None,
                    tokens: main,
                },
                sub_req,
            ],
            turns: vec![
                TurnIn {
                    turn_id: Some("t1".into()),
                    item: 4,
                    at_ms: Some(2_000),
                    cost: Some(0.75),
                    output_tokens: Some(350),
                    is_error: false,
                    subtype: "success".into(),
                    has_summary: true,
                    models: vec![model("opus", tokens(300, 1500, 200, 100, 350), Some(0.75))],
                },
                TurnIn {
                    turn_id: Some("t2".into()),
                    item: 6,
                    at_ms: Some(5_000),
                    cost: Some(0.0),
                    output_tokens: Some(0),
                    is_error: false,
                    subtype: "success".into(),
                    has_summary: true,
                    models: vec![],
                },
            ],
            turn_meta: vec![
                TurnMetaInput {
                    id: "t1".into(),
                    user_item: Some(1),
                    end_item: Some(4),
                    provider: Some("hal.claude".into()),
                    status: TurnStatus::Completed,
                    turn_usage_reported: true,
                    ..Default::default()
                },
                TurnMetaInput {
                    id: "t2".into(),
                    user_item: Some(5),
                    end_item: Some(6),
                    provider: Some("hal.claude".into()),
                    status: TurnStatus::Completed,
                    turn_usage_reported: true,
                    ..Default::default()
                },
            ],
            users: vec![
                UserIn { item: 1, at_ms: 900, text: "first".into(), compact: None },
                UserIn { item: 5, at_ms: 4_900, text: "/status".into(), compact: None },
            ],
            prices: Vec::new(),
        };
        let usage = build(&input);
        assert_eq!(usage.turns.len(), 2);
        assert_eq!(usage.unrecorded, 0);
        assert_eq!(usage.turns[0].end_ms, 2_000, "late subagent must not overlap turn 2");
        assert_eq!(usage.turns[0].token_coverage, Coverage::ProviderReported);
        assert_eq!(usage.turns[0].usd_coverage, Coverage::ProviderReported);
        assert_eq!(usage.turns[0].requests.len(), 2);
        assert_eq!(usage.turns[0].sub.tokens, tokens(200, 500, 0, 100, 300));
        assert_eq!(usage.turns[1].token_coverage, Coverage::ReportedZero);
        assert_eq!(usage.turns[1].usd_coverage, Coverage::ReportedZero);
        assert!(close(usage.cost().unwrap(), 0.75));
        assert!(!usage.has_estimated_usd());
    }

    #[test]
    fn estimated_codex_turns_populate_cost_savings_and_exact_bar_parts() {
        let rate = ModelRate {
            input_per_m: 1.75,
            output_per_m: 14.0,
            cache_read_per_m: Some(0.175),
            cache_write_5m_per_m: Some(1.75),
            cache_write_1h_per_m: None,
        };
        let input = Input {
            thread_id: "codex-1".into(),
            default_provider: "hal.codex".into(),
            requests: vec![RequestIn {
                turn_id: Some("tx1".into()),
                item: None,
                at_ms: 10_000,
                model: "gpt-5.3-codex".into(),
                subagent: None,
                tokens: tokens(1_000_000, 2_000_000, 0, 0, 500_000),
            }],
            turns: vec![TurnIn {
                turn_id: Some("tx1".into()),
                item: 2,
                at_ms: Some(12_000),
                cost: None,
                output_tokens: None,
                is_error: false,
                subtype: "success".into(),
                has_summary: false,
                models: Vec::new(),
            }],
            prices: vec![ModelPriceEntry {
                turn_id: None,
                model: "gpt-5.3-codex".into(),
                effective_from: None,
                rate,
            }],
            ..Default::default()
        };
        let usage = build(&input);
        assert!(usage.has_estimated_usd());
        assert_eq!(usage.turns[0].usd_coverage, Coverage::Estimated);
        // 1M*1.75 + 2M*0.175 + 0.5M*14.0 = 1.75 + 0.35 + 7.0 = 9.10 USD
        assert!(close(usage.cost().unwrap(), 9.10));
        // Saved: 2M*(1.75 - 0.175) = 3.15 USD
        assert!(close(usage.saved().unwrap(), 3.15));
        let parts = bar_parts_cost(&usage, BarId { turn: 0, request: None }).unwrap();
        assert!(close(parts[0], 0.35));
        assert!(close(parts[2], 1.75));
        assert!(close(parts[3], 7.00));
    }
}
