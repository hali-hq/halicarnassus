//! Reconciled per-turn token and cost accounting shared between the native host
//! (`turn_usage` SQL analytics) and the `hal.usage` plugin.
//!
//! Each turn is reconciled once:
//! - Requests and provider turn summaries match by stable `turn_id` when
//!   recorded, falling back to transcript item order (main requests) and
//!   timestamp order (subagent / itemless requests) for historical threads.
//! - When provider turn summaries (`TurnUsage` per-model totals, which include
//!   subagents and compactions) exist, they are authoritative so overlapping
//!   request-level reports are never counted twice.
//! - When no provider turn summary exists (for example Codex, or older CLIs),
//!   turn totals are derived from the reconciled request-level records.
//! - Token coverage and USD coverage are tracked independently so analytics can
//!   separate provider-reported figures, genuine reported zeros, derived
//!   fallbacks, incomplete/interrupted turns, missing prices, unreported
//!   providers, and unknown historical turns.

use std::collections::{HashMap, HashSet};

/// Token counts, as providers report them: `input` is the uncached part of the
/// prompt, disjoint from `read`, `w5m`, and `w1h`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Tokens {
    /// Uncached input tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Prompt-cache read tokens.
    pub read: u64,
    /// Prompt-cache write tokens with a 5-minute TTL.
    pub w5m: u64,
    /// Prompt-cache write tokens with a 1-hour TTL.
    pub w1h: u64,
}

impl Tokens {
    /// Total tokens written to the prompt cache (`w5m + w1h`).
    pub fn written(&self) -> u64 {
        self.w5m.saturating_add(self.w1h)
    }

    /// Total prompt tokens sent: uncached input, cache reads, and cache writes.
    pub fn context(&self) -> u64 {
        self.input.saturating_add(self.read).saturating_add(self.written())
    }

    /// Total tokens across input, output, cache reads, and cache writes.
    pub fn total(&self) -> u64 {
        self.context().saturating_add(self.output)
    }

    /// Weighted cost in input-token units using Claude's standard ratios
    /// (`1x` input, `0.1x` cache read, `1.25x` 5m write, `2x` 1h write, `5x` output).
    pub fn weight(&self) -> f64 {
        self.input as f64
            + 0.1 * self.read as f64
            + 1.25 * self.w5m as f64
            + 2. * self.w1h as f64
            + 5. * self.output as f64
    }

    /// Net prompt-cache savings in input-token units against sending the full
    /// prompt uncached (negative when writing cost more than reading saved).
    pub fn saved_weight(&self) -> f64 {
        0.9 * self.read as f64 - 0.25 * self.w5m as f64 - 1.0 * self.w1h as f64
    }

    /// Cost breakdown at input-token price `p`: `(read, written, input, output)`.
    pub fn parts_cost(&self, p: f64) -> [f64; 4] {
        [
            p * 0.1 * self.read as f64,
            p * (1.25 * self.w5m as f64 + 2. * self.w1h as f64),
            p * self.input as f64,
            p * 5. * self.output as f64,
        ]
    }

    /// Token count breakdown: `(read, written, input, output)`.
    pub fn parts(&self) -> [f64; 4] {
        [self.read as f64, self.written() as f64, self.input as f64, self.output as f64]
    }

    /// Add `other`'s counts into `self`.
    pub fn add(&mut self, other: &Tokens) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.read = self.read.saturating_add(other.read);
        self.w5m = self.w5m.saturating_add(other.w5m);
        self.w1h = self.w1h.saturating_add(other.w1h);
    }

    /// Field-wise saturating subtraction (`self - other`).
    pub fn minus(&self, other: &Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(other.input),
            output: self.output.saturating_sub(other.output),
            read: self.read.saturating_sub(other.read),
            w5m: self.w5m.saturating_sub(other.w5m),
            w1h: self.w1h.saturating_sub(other.w1h),
        }
    }

    /// Whether every token counter is zero.
    pub fn is_empty(&self) -> bool {
        *self == Tokens::default()
    }

    /// Whether any cache read or cache write tokens were recorded.
    pub fn uses_cache(&self) -> bool {
        self.read > 0 || self.written() > 0
    }

    /// Share of the prompt satisfied from the cache (`read / context`).
    pub fn hit_rate(&self) -> Option<f64> {
        let prompt = self.context();
        (prompt > 0).then(|| self.read as f64 / prompt as f64)
    }
}

/// Lifecycle outcome of a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TurnStatus {
    /// Turn is still running (no `TurnEnd` yet).
    Running,
    /// Turn completed normally.
    #[default]
    Completed,
    /// Turn was interrupted, cancelled, or abandoned before completion.
    Interrupted,
    /// Turn ended with a non-interruption error.
    Error,
}

impl TurnStatus {
    /// Canonical lowercase name used in SQL and storage.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Error => "error",
        }
    }

    /// Parse a canonical status string, defaulting to `Completed` for unknown values.
    pub fn parse(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "interrupted" => Self::Interrupted,
            "error" => Self::Error,
            _ => Self::Completed,
        }
    }

    /// Whether the turn did not reach a normal end (running or interrupted).
    pub fn is_incomplete(self) -> bool {
        matches!(self, Self::Running | Self::Interrupted)
    }

    /// Infer status from a `TurnEnd`'s `is_error` and `subtype` fields.
    pub fn from_turn_end(is_error: bool, subtype: &str) -> Self {
        if matches!(subtype, "error_during_execution" | "interrupted" | "cancelled") {
            Self::Interrupted
        } else if is_error {
            Self::Error
        } else {
            Self::Completed
        }
    }
}

/// Measurement coverage classification, tracked independently for tokens and USD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Coverage {
    /// Directly reported by the provider at turn granularity.
    ProviderReported,
    /// Explicitly reported as zero by the provider.
    ReportedZero,
    /// Derived from request-level fallback (tokens) or cumulative session deltas (USD).
    Derived,
    /// Turn is still running, interrupted, or abandoned before completion.
    Incomplete,
    /// Tokens were measured, but USD pricing was missing for at least one model.
    MissingPrice,
    /// Instrumented turn completed without the provider reporting any usage.
    Unreported,
    /// Historical turn from before usage instrumentation was recorded.
    #[default]
    UnknownHistorical,
}

impl Coverage {
    /// Canonical lowercase name used in SQL `turn_usage`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider_reported",
            Self::ReportedZero => "reported_zero",
            Self::Derived => "derived",
            Self::Incomplete => "incomplete",
            Self::MissingPrice => "missing_price",
            Self::Unreported => "unreported",
            Self::UnknownHistorical => "unknown_historical",
        }
    }

    /// Whether this turn counts as measured in coverage ratios
    /// (`measured turns / eligible turns`).
    pub fn is_measured(self) -> bool {
        matches!(self, Self::ProviderReported | Self::ReportedZero | Self::Derived)
    }
}

/// One recorded API request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestInput {
    /// Stable turn ID, when recorded.
    pub turn_id: Option<String>,
    /// First transcript item produced by the request (`None` for subagents or itemless providers).
    pub item: Option<u64>,
    /// Unix milliseconds when the request response started arriving.
    pub at_ms: u64,
    /// Concrete model reported for the request.
    pub model: String,
    /// Parent Agent/Task tool call ID when a subagent made the request.
    pub subagent: Option<String>,
    /// Token counts for the request.
    pub tokens: Tokens,
}

/// One model's share inside a provider-reported turn summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelInput {
    /// Concrete model name.
    pub model: String,
    /// Token counts attributed to this model in the turn.
    pub tokens: Tokens,
    /// Provider-reported USD cost for this model, if known.
    pub cost: Option<f64>,
}

/// Provider-reported per-turn summary (`AgentEvent::TurnUsage`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnSummaryInput {
    /// Stable turn ID, when recorded.
    pub turn_id: Option<String>,
    /// `TurnEnd` item ID this summary was attached to.
    pub item: u64,
    /// Unix milliseconds when the turn ended.
    pub at_ms: u64,
    /// Per-model token and cost breakdown (may be empty for reported zero).
    pub models: Vec<ModelInput>,
}

/// A `TurnEnd` transcript item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnEndInput {
    /// Stable turn ID on the `TurnEnd` item, when recorded.
    pub turn_id: Option<String>,
    /// Transcript item ID.
    pub item: u64,
    /// Unix milliseconds (`item.at * 1000`), if recorded.
    pub at_ms: Option<u64>,
    /// Cost recorded on the `TurnEnd` item, if any.
    pub cost: Option<f64>,
    /// Output tokens reported on `TurnResult`, if any.
    pub output_tokens: Option<u64>,
    /// Whether `TurnResult.is_error` was set.
    pub is_error: bool,
    /// `TurnResult.subtype` (e.g. `"success"`, `"error_during_execution"`).
    pub subtype: String,
}

/// Recorded per-turn metadata captured at turn start/progress/end going forward.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnMetaInput {
    /// Stable turn ID.
    pub id: String,
    /// Transcript ID of the user message that initiated the turn, if any.
    pub user_item: Option<u64>,
    /// Transcript ID of the `TurnEnd` item, if the turn ended with one.
    pub end_item: Option<u64>,
    /// Provider plugin ID running the turn (e.g. `"hal.claude"`).
    pub provider: Option<String>,
    /// Requested model selection at turn start.
    pub requested_model: Option<String>,
    /// Concrete model reported by the provider for the turn.
    pub resolved_model: Option<String>,
    /// Effort level selected at turn start.
    pub effort: Option<String>,
    /// Unix milliseconds when the user/caller submitted the prompt.
    pub submitted_at_ms: Option<u64>,
    /// Unix milliseconds when the prompt was dispatched to the provider session.
    pub dispatched_at_ms: Option<u64>,
    /// Unix milliseconds when the first visible assistant output arrived.
    pub first_response_at_ms: Option<u64>,
    /// Unix milliseconds when the turn ended.
    pub ended_at_ms: Option<u64>,
    /// Turn status.
    pub status: TurnStatus,
    /// Whether the provider emitted `TurnUsage` for this turn (even if empty).
    pub turn_usage_reported: bool,
}

/// A non-handback `User` transcript item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserInput {
    /// Stable turn ID on the item, when recorded.
    pub turn_id: Option<String>,
    /// Transcript item ID.
    pub item: u64,
    /// Unix milliseconds (`item.at * 1000`), if recorded.
    pub at_ms: Option<u64>,
}

/// A `Tool` transcript item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCallInput {
    /// Stable turn ID on the item, when recorded.
    pub turn_id: Option<String>,
    /// Transcript item ID.
    pub item: u64,
}

/// Everything needed to reconcile one thread's turns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconcileInput {
    /// Thread ID (used to synthesize deterministic IDs for historical turns).
    pub thread_id: String,
    /// Fallback provider ID for turns without per-turn provider metadata.
    pub default_provider: String,
    /// Whether the thread currently has a live running turn.
    pub thread_running: bool,
    /// Recorded API requests.
    pub requests: Vec<RequestInput>,
    /// Recorded provider turn summaries.
    pub summaries: Vec<TurnSummaryInput>,
    /// Transcript `TurnEnd` items.
    pub turn_ends: Vec<TurnEndInput>,
    /// Recorded per-turn metadata entries (going forward).
    pub turn_meta: Vec<TurnMetaInput>,
    /// Transcript non-handback `User` items.
    pub users: Vec<UserInput>,
    /// Transcript `Tool` items.
    pub tool_calls: Vec<ToolCallInput>,
}

/// Reconciled per-request usage with derived input-token price `p`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconciledRequest {
    /// First transcript item of the reply, if any.
    pub item: Option<u64>,
    /// Unix milliseconds when the reply started arriving.
    pub at_ms: u64,
    /// Model reported for the request.
    pub model: String,
    /// Subagent parent tool use ID, if any.
    pub subagent: Option<String>,
    /// Token counts for this request.
    pub tokens: Tokens,
    /// Implied USD price per input token, when known.
    pub p: Option<f64>,
}

impl ReconciledRequest {
    /// Estimated USD cost of this request from `p` and weighted tokens.
    pub fn cost(&self) -> Option<f64> {
        self.p.map(|p| p * self.tokens.weight())
    }

    /// Estimated USD saved by the prompt cache for this request.
    pub fn saved(&self) -> Option<f64> {
        self.p.map(|p| p * self.tokens.saved_weight())
    }

    /// Estimated USD spent writing the cache on this request.
    pub fn write_cost(&self) -> Option<f64> {
        let p = self.p?;
        Some(p * (1.25 * self.tokens.w5m as f64 + 2. * self.tokens.w1h as f64))
    }

    /// Whether this request was made by the main agent (not a subagent).
    pub fn is_main(&self) -> bool {
        self.subagent.is_none()
    }
}

/// Main-agent or subagent portion of a turn or thread.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReconciledSplit {
    /// Reconciled token counts.
    pub tokens: Tokens,
    /// Reconciled USD cost, if known.
    pub cost: Option<f64>,
    /// Reconciled USD saved by prompt caching, if known.
    pub saved: Option<f64>,
}

impl ReconciledSplit {
    /// Add another split into `self`.
    pub fn add(&mut self, other: &ReconciledSplit) {
        self.tokens.add(&other.tokens);
        self.cost = add_opt(self.cost, other.cost);
        self.saved = add_opt(self.saved, other.saved);
    }
}

/// Sum two optional floats, returning `None` only when both are `None`.
pub fn add_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.) + b.unwrap_or(0.)),
    }
}

/// One reconciled turn, shared identically between SQL `turn_usage` and `hal.usage`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconciledTurn {
    /// Zero-based turn index within the thread.
    pub turn_index: usize,
    /// Stable turn ID (UUID going forward, deterministic `legacy:...` for historical turns).
    pub turn_id: String,
    /// Initiating `User` item ID, if known.
    pub user_item: Option<u64>,
    /// Closing `TurnEnd` item ID, if the turn reached one.
    pub end_item: Option<u64>,
    /// Provider plugin ID for this turn.
    pub provider: String,
    /// Requested model at turn start, if captured.
    pub requested_model: Option<String>,
    /// Concrete resolved model for this turn, if observed.
    pub resolved_model: Option<String>,
    /// Distinct model names observed in this turn (from summary, else requests).
    pub models: Vec<String>,
    /// Selected effort level at turn start, if captured.
    pub effort: Option<String>,
    /// Turn lifecycle outcome.
    pub status: TurnStatus,
    /// Unix ms when the prompt was submitted, if observed.
    pub submitted_at_ms: Option<u64>,
    /// Unix ms when the prompt was dispatched to the provider, if observed.
    pub dispatched_at_ms: Option<u64>,
    /// Unix ms when the first visible assistant output arrived, if observed.
    pub first_response_at_ms: Option<u64>,
    /// Start timestamp in unix ms for timeline plotting, if any turn time is known.
    pub start_ms: Option<u64>,
    /// End timestamp in unix ms, if known.
    pub ended_at_ms: Option<u64>,
    /// Unix seconds for daily bucketing (latest observable turn timestamp; `None` if timeless).
    pub activity_at: Option<u64>,
    /// Token measurement coverage.
    pub token_coverage: Coverage,
    /// USD measurement coverage.
    pub usd_coverage: Coverage,
    /// Whether token columns represent an actual observation (measured or partial incomplete)
    /// rather than unknown/unreported (`NULL` in SQL).
    pub has_observed_tokens: bool,
    /// Main-agent share of tokens, cost, and cache savings.
    pub main: ReconciledSplit,
    /// Subagent share of tokens, cost, and cache savings.
    pub sub: ReconciledSplit,
    /// Reconciled requests belonging to this turn, oldest first.
    pub requests: Vec<ReconciledRequest>,
    /// Raw cost recorded on the `TurnEnd` item, if any.
    pub reported_cost: Option<f64>,
    /// Number of `Tool` items created during this turn.
    pub tool_call_count: u64,
    /// Whether any token usage (requests, turn summary, or reported zero) was recorded.
    pub recorded: bool,
}

impl ReconciledTurn {
    /// Combined main + subagent token counts.
    pub fn total_tokens(&self) -> Tokens {
        let mut total = self.main.tokens;
        total.add(&self.sub.tokens);
        total
    }

    /// Combined main + subagent USD cost, if known.
    pub fn cost(&self) -> Option<f64> {
        add_opt(self.main.cost, self.sub.cost)
    }

    /// Combined main + subagent cache savings in USD, if known.
    pub fn saved(&self) -> Option<f64> {
        add_opt(self.main.saved, self.sub.saved)
    }

    /// Count of main-agent requests in this turn.
    pub fn main_request_count(&self) -> usize {
        self.requests.iter().filter(|r| r.is_main()).count()
    }

    /// Count of subagent requests in this turn.
    pub fn sub_request_count(&self) -> usize {
        self.requests.len() - self.main_request_count()
    }
}

/// Complete reconciled usage for one thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconciledThread {
    /// All reconciled turns (including unrecorded, timeless, and incomplete turns).
    pub turns: Vec<ReconciledTurn>,
    /// Summed main-agent split across all turns.
    pub main: ReconciledSplit,
    /// Summed subagent split across all turns.
    pub sub: ReconciledSplit,
}

impl ReconciledThread {
    /// Combined thread USD cost across all turns, if any turn has a known cost.
    pub fn cost(&self) -> Option<f64> {
        add_opt(self.main.cost, self.sub.cost)
    }

    /// Combined thread cache savings in USD, if known.
    pub fn saved(&self) -> Option<f64> {
        add_opt(self.main.saved, self.sub.saved)
    }
}

struct TurnSlot<'a> {
    order_item: u64,
    order_seq: usize,
    turn_id: Option<String>,
    meta: Option<&'a TurnMetaInput>,
    end: Option<&'a TurnEndInput>,
    summary: Option<&'a TurnSummaryInput>,
    user: Option<&'a UserInput>,
    requests: Vec<&'a RequestInput>,
    tool_call_count: u64,
}

impl TurnSlot<'_> {
    fn end_item(&self) -> Option<u64> {
        self.end
            .map(|e| e.item)
            .or_else(|| self.summary.map(|s| s.item))
            .or_else(|| self.meta.and_then(|m| m.end_item))
    }

    fn end_ms_hint(&self) -> Option<u64> {
        self.summary
            .map(|s| s.at_ms)
            .or_else(|| self.meta.and_then(|m| m.ended_at_ms))
            .or_else(|| self.end.and_then(|e| e.at_ms))
    }

    /// Cutoff for historical by-time request assignment: exact millisecond
    /// timestamps need no slack; whole-second `TurnEnd.at` gets `+999 ms`.
    fn sub_req_cutoff_ms(&self) -> Option<u64> {
        self.summary
            .map(|s| s.at_ms)
            .or_else(|| self.meta.and_then(|m| m.ended_at_ms))
            .or_else(|| self.end.and_then(|e| e.at_ms).map(|ms| ms.saturating_add(999)))
    }

    fn accepts_trailing(&self) -> bool {
        self.end_item().is_none()
            && self.meta.is_none_or(|m| m.status == TurnStatus::Running && m.ended_at_ms.is_none())
    }
}

/// Reconcile a thread's turns, requests, provider turn summaries, and coverage.
///
/// Never panics on malformed or partial persisted data, and always emits unique
/// `turn_id` values within the returned thread.
pub fn reconcile(input: &ReconcileInput) -> ReconciledThread {
    let default_provider =
        if input.default_provider.is_empty() { "hal.claude" } else { &input.default_provider };
    let mut slots = build_slots(input);
    assign_records(input, &mut slots);

    let mut thread = ReconciledThread::default();
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(slots.len());
    for (turn_index, mut slot) in slots.into_iter().enumerate() {
        slot.requests.sort_by_key(|r| r.at_ms);
        let mut turn = reconcile_slot(
            turn_index,
            &slot,
            &input.thread_id,
            default_provider,
            input.thread_running,
        );
        turn.turn_id = unique_turn_id(turn.turn_id, turn_index, &mut seen_ids);
        thread.main.add(&turn.main);
        thread.sub.add(&turn.sub);
        thread.turns.push(turn);
    }
    thread
}

fn unique_turn_id(base: String, turn_index: usize, seen: &mut HashSet<String>) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let mut candidate = format!("{base}#{turn_index}");
    let mut suffix = 1usize;
    while !seen.insert(candidate.clone()) {
        candidate = format!("{base}#{turn_index}-{suffix}");
        suffix += 1;
    }
    candidate
}

impl<'a> TurnSlot<'a> {
    fn new(
        order_item: u64,
        order_seq: usize,
        turn_id: Option<String>,
        meta: Option<&'a TurnMetaInput>,
        end: Option<&'a TurnEndInput>,
        summary: Option<&'a TurnSummaryInput>,
    ) -> Self {
        Self {
            order_item,
            order_seq,
            turn_id,
            meta,
            end,
            summary,
            user: None,
            requests: Vec::new(),
            tool_call_count: 0,
        }
    }
}

fn build_slots<'a>(input: &'a ReconcileInput) -> Vec<TurnSlot<'a>> {
    let mut summary_by_turn: HashMap<&str, usize> = HashMap::new();
    let mut summary_by_item: HashMap<u64, usize> = HashMap::new();
    for (ix, s) in input.summaries.iter().enumerate() {
        if let Some(id) = s.turn_id.as_deref().filter(|id| !id.is_empty()) {
            summary_by_turn.entry(id).or_insert(ix);
        }
        summary_by_item.entry(s.item).or_insert(ix);
    }
    let mut meta_by_id: HashMap<&str, usize> = HashMap::new();
    let mut meta_by_end: HashMap<u64, usize> = HashMap::new();
    for (ix, m) in input.turn_meta.iter().enumerate() {
        if !m.id.is_empty() {
            meta_by_id.entry(m.id.as_str()).or_insert(ix);
        }
        if let Some(end_item) = m.end_item {
            meta_by_end.entry(end_item).or_insert(ix);
        }
    }

    let mut used_summaries: HashSet<usize> = HashSet::new();
    let mut used_meta: HashSet<usize> = HashSet::new();
    let mut slots: Vec<TurnSlot<'a>> = Vec::new();
    let mut seq = 0usize;

    let mut ends: Vec<&TurnEndInput> = input.turn_ends.iter().collect();
    ends.sort_by_key(|e| e.item);
    for end in ends {
        let meta = end
            .turn_id
            .as_deref()
            .and_then(|id| meta_by_id.get(id).copied())
            .or_else(|| meta_by_end.get(&end.item).copied())
            .filter(|ix| used_meta.insert(*ix))
            .map(|ix| &input.turn_meta[ix]);
        let resolved_id = meta
            .map(|m| m.id.as_str())
            .filter(|id| !id.is_empty())
            .or(end.turn_id.as_deref().filter(|id| !id.is_empty()));
        let summary = resolved_id
            .and_then(|id| summary_by_turn.get(id).copied())
            .or_else(|| summary_by_item.get(&end.item).copied())
            .filter(|ix| used_summaries.insert(*ix))
            .map(|ix| &input.summaries[ix]);
        let turn_id = resolved_id
            .or_else(|| summary.and_then(|s| s.turn_id.as_deref()).filter(|id| !id.is_empty()))
            .map(str::to_owned);
        slots.push(TurnSlot::new(end.item, seq, turn_id, meta, Some(end), summary));
        seq += 1;
    }

    let mut orphan_summaries: Vec<(usize, &TurnSummaryInput)> =
        input.summaries.iter().enumerate().filter(|(ix, _)| !used_summaries.contains(ix)).collect();
    orphan_summaries.sort_by_key(|(_, s)| s.item);
    for (s_ix, summary) in orphan_summaries {
        used_summaries.insert(s_ix);
        let meta = summary
            .turn_id
            .as_deref()
            .and_then(|id| meta_by_id.get(id).copied())
            .or_else(|| meta_by_end.get(&summary.item).copied())
            .filter(|ix| used_meta.insert(*ix))
            .map(|ix| &input.turn_meta[ix]);
        let turn_id = meta
            .map(|m| m.id.as_str())
            .filter(|id| !id.is_empty())
            .or(summary.turn_id.as_deref().filter(|id| !id.is_empty()))
            .map(str::to_owned);
        slots.push(TurnSlot::new(summary.item, seq, turn_id, meta, None, Some(summary)));
        seq += 1;
    }

    for (m_ix, meta) in input.turn_meta.iter().enumerate() {
        if used_meta.contains(&m_ix) {
            continue;
        }
        let order_item = meta.end_item.or(meta.user_item).unwrap_or(u64::MAX);
        let turn_id = (!meta.id.is_empty()).then(|| meta.id.clone());
        slots.push(TurnSlot::new(order_item, seq, turn_id, Some(meta), None, None));
        seq += 1;
    }

    slots.sort_by_key(|s| (s.order_item, s.order_seq));
    slots
}

fn assign_records<'a>(input: &'a ReconcileInput, slots: &mut Vec<TurnSlot<'a>>) {
    let mut slot_by_turn_id: HashMap<String, usize> = HashMap::new();
    for (ix, slot) in slots.iter().enumerate() {
        if let Some(id) = &slot.turn_id {
            slot_by_turn_id.entry(id.clone()).or_insert(ix);
        }
    }
    let user_by_item: HashMap<u64, &UserInput> = input.users.iter().map(|u| (u.item, u)).collect();
    let mut used_users: HashSet<u64> = HashSet::new();
    for slot in slots.iter_mut() {
        if let Some(u_id) = slot.meta.and_then(|m| m.user_item)
            && let Some(&user) = user_by_item.get(&u_id)
        {
            slot.user = Some(user);
            used_users.insert(u_id);
        }
    }

    let mut unassigned_reqs = Vec::new();
    for req in &input.requests {
        if let Some(tid) = req.turn_id.as_deref()
            && let Some(&slot_ix) = slot_by_turn_id.get(tid)
        {
            slots[slot_ix].requests.push(req);
        } else {
            unassigned_reqs.push(req);
        }
    }

    let mut unassigned_users = Vec::new();
    for user in &input.users {
        if used_users.contains(&user.item) {
            continue;
        }
        if let Some(tid) = user.turn_id.as_deref()
            && let Some(&slot_ix) = slot_by_turn_id.get(tid)
        {
            if slots[slot_ix].user.is_none() {
                slots[slot_ix].user = Some(user);
            }
            used_users.insert(user.item);
        } else {
            unassigned_users.push(user);
        }
    }
    unassigned_users.sort_by_key(|u| u.item);

    let mut unassigned_tools = Vec::new();
    for tc in &input.tool_calls {
        if let Some(tid) = tc.turn_id.as_deref()
            && let Some(&slot_ix) = slot_by_turn_id.get(tid)
        {
            slots[slot_ix].tool_call_count += 1;
        } else {
            unassigned_tools.push(tc);
        }
    }
    unassigned_tools.sort_by_key(|tc| tc.item);

    assign_historical_fallback(slots, &unassigned_reqs, &unassigned_users, &unassigned_tools);
}

fn assign_historical_fallback<'a>(
    slots: &mut Vec<TurnSlot<'a>>,
    unassigned_reqs: &[&'a RequestInput],
    unassigned_users: &[&'a UserInput],
    unassigned_tools: &[&'a ToolCallInput],
) {
    let is_by_item = |r: &&RequestInput| r.subagent.is_none() && r.item.is_some();
    let mut main_reqs: Vec<&RequestInput> =
        unassigned_reqs.iter().copied().filter(is_by_item).collect();
    main_reqs.sort_by_key(|r| (r.item, r.at_ms));
    let mut sub_reqs: Vec<&RequestInput> =
        unassigned_reqs.iter().copied().filter(|r| !is_by_item(r)).collect();
    sub_reqs.sort_by_key(|r| r.at_ms);

    let (mut mi, mut si, mut ui, mut ti) = (0usize, 0usize, 0usize, 0usize);
    for slot in slots.iter_mut() {
        let Some(end_item) = slot.end_item() else {
            continue;
        };
        let from_main = mi;
        while mi < main_reqs.len() && main_reqs[mi].item.is_some_and(|i| i < end_item) {
            slot.requests.push(main_reqs[mi]);
            mi += 1;
        }
        if let Some(cutoff) = slot.sub_req_cutoff_ms() {
            while si < sub_reqs.len() && sub_reqs[si].at_ms <= cutoff {
                slot.requests.push(sub_reqs[si]);
                si += 1;
            }
        }
        while ti < unassigned_tools.len() && unassigned_tools[ti].item < end_item {
            slot.tool_call_count += 1;
            ti += 1;
        }
        let first_main_item = slot
            .requests
            .iter()
            .filter(|r| r.subagent.is_none())
            .filter_map(|r| r.item)
            .min()
            .or_else(|| main_reqs[from_main..mi].first().and_then(|r| r.item))
            .unwrap_or(end_item);
        let mut chosen_user = None;
        while ui < unassigned_users.len() && unassigned_users[ui].item < end_item {
            if unassigned_users[ui].item < first_main_item {
                chosen_user = Some(unassigned_users[ui]);
            }
            ui += 1;
        }
        if slot.user.is_none() {
            slot.user = chosen_user;
        }
    }

    let has_trailing_reqs = mi < main_reqs.len() || si < sub_reqs.len();
    let trailing_user = if ui < unassigned_users.len() {
        let until = main_reqs[mi..].first().and_then(|r| r.item).unwrap_or(u64::MAX);
        unassigned_users[ui..]
            .iter()
            .rev()
            .find(|u| u.item < until)
            .copied()
            .or_else(|| unassigned_users[ui..].last().copied())
    } else {
        None
    };
    if !has_trailing_reqs && trailing_user.is_none() {
        return;
    }
    if let Some(last) = slots.last_mut().filter(|s| s.accepts_trailing()) {
        last.requests.extend_from_slice(&main_reqs[mi..]);
        last.requests.extend_from_slice(&sub_reqs[si..]);
        last.tool_call_count += (unassigned_tools.len() - ti) as u64;
        if last.user.is_none() {
            last.user = trailing_user;
        }
    } else {
        let mut reqs = Vec::with_capacity((main_reqs.len() - mi) + (sub_reqs.len() - si));
        reqs.extend_from_slice(&main_reqs[mi..]);
        reqs.extend_from_slice(&sub_reqs[si..]);
        slots.push(TurnSlot {
            order_item: u64::MAX,
            order_seq: slots.len(),
            turn_id: None,
            meta: None,
            end: None,
            summary: None,
            user: trailing_user,
            requests: reqs,
            tool_call_count: (unassigned_tools.len() - ti) as u64,
        });
    }
}

fn sanitize_cost(cost: Option<f64>) -> Option<f64> {
    cost.filter(|c| c.is_finite() && *c >= 0.0)
}

fn resolve_status(slot: &TurnSlot<'_>, end_item: Option<u64>, thread_running: bool) -> TurnStatus {
    if let Some(meta) = slot.meta {
        if meta.status == TurnStatus::Running && end_item.is_some() {
            slot.end
                .map(|e| TurnStatus::from_turn_end(e.is_error, &e.subtype))
                .unwrap_or(TurnStatus::Completed)
        } else {
            meta.status
        }
    } else if let Some(end) = slot.end {
        TurnStatus::from_turn_end(end.is_error, &end.subtype)
    } else if slot.summary.is_some() {
        TurnStatus::Completed
    } else if thread_running {
        TurnStatus::Running
    } else {
        TurnStatus::Interrupted
    }
}

fn classify_coverage(
    slot: &TurnSlot<'_>,
    status: TurnStatus,
    model_cost: Option<f64>,
    requests: &[ReconciledRequest],
    total_tokens: Tokens,
) -> (Coverage, Coverage, bool) {
    let models: &[ModelInput] = slot.summary.map(|s| s.models.as_slice()).unwrap_or(&[]);
    let end_cost = sanitize_cost(slot.end.and_then(|e| e.cost));
    let is_incomplete = status.is_incomplete() || slot.end_item().is_none();
    let has_summary = slot.summary.is_some() || slot.meta.is_some_and(|m| m.turn_usage_reported);
    let has_meta = slot.meta.is_some();

    let (token_coverage, has_observed_tokens) = if is_incomplete {
        (Coverage::Incomplete, has_summary || !requests.is_empty())
    } else if has_summary {
        let cov = if !models.is_empty() && !total_tokens.is_empty() {
            Coverage::ProviderReported
        } else if !requests.is_empty() && !total_tokens.is_empty() {
            Coverage::Derived
        } else {
            Coverage::ReportedZero
        };
        (cov, true)
    } else if !requests.is_empty() {
        let cov = if total_tokens.is_empty() { Coverage::ReportedZero } else { Coverage::Derived };
        (cov, true)
    } else if status == TurnStatus::Completed
        && slot.end.and_then(|e| e.output_tokens) == Some(0)
        && end_cost == Some(0.0)
    {
        (Coverage::ReportedZero, true)
    } else if has_meta {
        (Coverage::Unreported, false)
    } else {
        (Coverage::UnknownHistorical, false)
    };

    let any_unpriced_model =
        models.iter().any(|m| sanitize_cost(m.cost).is_none() && !m.tokens.is_empty());
    let all_models_priced =
        !models.is_empty() && models.iter().all(|m| sanitize_cost(m.cost).is_some());

    let usd_coverage = if is_incomplete {
        Coverage::Incomplete
    } else if all_models_priced {
        if model_cost.unwrap_or(0.0) == 0.0 {
            Coverage::ReportedZero
        } else {
            Coverage::ProviderReported
        }
    } else if any_unpriced_model {
        if model_cost.is_some() {
            Coverage::MissingPrice
        } else if let Some(c) = end_cost {
            if c == 0.0 { Coverage::ReportedZero } else { Coverage::Derived }
        } else {
            Coverage::MissingPrice
        }
    } else if let Some(c) = end_cost {
        if c == 0.0 { Coverage::ReportedZero } else { Coverage::Derived }
    } else if has_observed_tokens {
        Coverage::MissingPrice
    } else if has_meta {
        Coverage::Unreported
    } else {
        Coverage::UnknownHistorical
    };

    (token_coverage, usd_coverage, has_observed_tokens)
}

fn compute_timestamps(
    slot: &TurnSlot<'_>,
    requests: &[ReconciledRequest],
) -> (Option<u64>, Option<u64>, Option<u64>) {
    let submitted_at_ms = slot.meta.and_then(|m| m.submitted_at_ms);
    let dispatched_at_ms = slot.meta.and_then(|m| m.dispatched_at_ms);
    let first_response_at_ms = slot.meta.and_then(|m| m.first_response_at_ms);
    let first_req_ms = requests.first().map(|r| r.at_ms);
    let last_req_ms = requests.iter().map(|r| r.at_ms).max();
    let last_main_req_ms = requests.iter().filter(|r| r.is_main()).map(|r| r.at_ms).max();
    let user_ms = slot.user.and_then(|u| u.at_ms);

    // Clamp a completed turn's end only against main requests (preserving
    // whole-second TurnEnd rounding without letting late background subagents
    // stretch the parent turn past subsequent turns).
    let ended_at_ms = match slot.end_ms_hint() {
        Some(e) => Some(e.max(last_main_req_ms.unwrap_or(0))),
        None => last_req_ms,
    };
    let start_ms = ended_at_ms.map(|end_ms| {
        let user_or_dispatch = user_ms.or(dispatched_at_ms).or(submitted_at_ms);
        match (user_or_dispatch, first_req_ms) {
            (Some(u), Some(f)) => u.min(f),
            (Some(u), None) => u,
            (None, Some(f)) => f,
            (None, None) => end_ms.saturating_sub(1000),
        }
        .min(end_ms)
    });
    let ended_at_ms = match (start_ms, ended_at_ms) {
        (Some(s), Some(e)) => Some(e.max(s)),
        (_, e) => e,
    };
    let activity_at = ended_at_ms
        .or(last_main_req_ms)
        .or(last_req_ms)
        .or(first_response_at_ms)
        .or(dispatched_at_ms)
        .or(submitted_at_ms)
        .or(user_ms)
        .map(|ms| ms / 1000);
    (start_ms, ended_at_ms, activity_at)
}

fn build_requests_and_split(
    slot: &TurnSlot<'_>,
    models: &[ModelInput],
    model_cost: Option<f64>,
    cost: Option<f64>,
) -> (Vec<ReconciledRequest>, ReconciledSplit, ReconciledSplit) {
    let req_weight: f64 = slot.requests.iter().map(|r| r.tokens.weight()).sum();
    let priced_weight: f64 =
        models.iter().filter(|m| sanitize_cost(m.cost).is_some()).map(|m| m.tokens.weight()).sum();
    let total_model_weight: f64 = models.iter().map(|m| m.tokens.weight()).sum();
    let avg_p = cost.and_then(|c| {
        let w = if models.is_empty() {
            req_weight
        } else if model_cost.is_some() {
            priced_weight
        } else {
            total_model_weight
        };
        (w > 0.).then(|| c / w)
    });
    let price = |model: &str| -> Option<f64> {
        match models.iter().find(|m| m.model == model) {
            Some(m) if model_cost.is_some() => {
                let w = m.tokens.weight();
                sanitize_cost(m.cost).filter(|_| w > 0.).map(|c| c / w)
            }
            _ => avg_p,
        }
    };

    let requests: Vec<ReconciledRequest> = slot
        .requests
        .iter()
        .map(|r| ReconciledRequest {
            item: r.item,
            at_ms: r.at_ms,
            model: r.model.clone(),
            subagent: r.subagent.clone(),
            tokens: r.tokens,
            p: price(&r.model),
        })
        .collect();

    let (main, sub) = split(&requests, models, cost, &price);
    let sub = ReconciledSplit {
        cost: sub.cost.filter(|c| *c > 1e-9 || !sub.tokens.is_empty()),
        saved: sub.saved.filter(|_| !sub.tokens.is_empty()),
        ..sub
    };
    (requests, main, sub)
}

fn reconcile_slot(
    turn_index: usize,
    slot: &TurnSlot<'_>,
    thread_id: &str,
    default_provider: &str,
    thread_running: bool,
) -> ReconciledTurn {
    let end_item = slot.end_item();
    let user_item = slot.user.map(|u| u.item).or_else(|| slot.meta.and_then(|m| m.user_item));
    let turn_id = slot.turn_id.clone().unwrap_or_else(|| match end_item {
        Some(item) => format!("legacy:{thread_id}:item:{item}"),
        None => match user_item {
            Some(u) => format!("legacy:{thread_id}:open:user:{u}"),
            None => format!("legacy:{thread_id}:open:{turn_index}"),
        },
    });
    let status = resolve_status(slot, end_item, thread_running);

    let models: &[ModelInput] = slot.summary.map(|s| s.models.as_slice()).unwrap_or(&[]);
    let model_cost = models.iter().filter_map(|m| sanitize_cost(m.cost)).reduce(|a, b| a + b);
    let end_cost = sanitize_cost(slot.end.and_then(|e| e.cost));
    let cost = model_cost.or(end_cost);

    let (requests, main, sub) = build_requests_and_split(slot, models, model_cost, cost);
    let mut total_tokens = main.tokens;
    total_tokens.add(&sub.tokens);

    let (token_coverage, usd_coverage, has_observed_tokens) =
        classify_coverage(slot, status, model_cost, &requests, total_tokens);
    let (start_ms, ended_at_ms, activity_at) = compute_timestamps(slot, &requests);

    let mut model_names: Vec<String> =
        models.iter().map(|m| m.model.clone()).filter(|m| !m.is_empty()).collect();
    if model_names.is_empty() {
        for r in &requests {
            if !r.model.is_empty() && !model_names.contains(&r.model) {
                model_names.push(r.model.clone());
            }
        }
    }

    let provider = slot
        .meta
        .and_then(|m| m.provider.as_deref())
        .filter(|p| !p.is_empty())
        .unwrap_or(default_provider)
        .to_owned();
    let requested_model =
        slot.meta.and_then(|m| m.requested_model.clone()).filter(|m| !m.is_empty());
    let resolved_model = slot
        .meta
        .and_then(|m| m.resolved_model.clone())
        .filter(|m| !m.is_empty())
        .or_else(|| {
            requests.iter().find(|r| r.is_main() && !r.model.is_empty()).map(|r| r.model.clone())
        })
        .or_else(|| model_names.first().cloned());
    let effort = slot.meta.and_then(|m| m.effort.clone()).filter(|e| !e.is_empty());
    let recorded =
        !requests.is_empty() || !models.is_empty() || token_coverage == Coverage::ReportedZero;

    ReconciledTurn {
        turn_index,
        turn_id,
        user_item,
        end_item,
        provider,
        requested_model,
        resolved_model,
        models: model_names,
        effort,
        status,
        submitted_at_ms: slot.meta.and_then(|m| m.submitted_at_ms),
        dispatched_at_ms: slot.meta.and_then(|m| m.dispatched_at_ms),
        first_response_at_ms: slot.meta.and_then(|m| m.first_response_at_ms),
        start_ms,
        ended_at_ms,
        activity_at,
        token_coverage,
        usd_coverage,
        has_observed_tokens,
        main,
        sub,
        requests,
        reported_cost: end_cost,
        tool_call_count: slot.tool_call_count,
        recorded,
    }
}

fn split(
    requests: &[ReconciledRequest],
    models: &[ModelInput],
    cost: Option<f64>,
    price: &dyn Fn(&str) -> Option<f64>,
) -> (ReconciledSplit, ReconciledSplit) {
    let model_tokens = models.iter().fold(Tokens::default(), |mut t, m| {
        t.add(&m.tokens);
        t
    });
    let mut main = ReconciledSplit::default();
    let mut sub_reqs = ReconciledSplit::default();
    for r in requests {
        let target = if r.is_main() { &mut main } else { &mut sub_reqs };
        target.tokens.add(&r.tokens);
        target.cost = add_opt(target.cost, r.cost());
        target.saved = add_opt(target.saved, r.saved());
    }
    let has_sub = requests.iter().any(|r| !r.is_main());
    let mut sub = if has_sub { sub_reqs } else { ReconciledSplit::default() };
    if !models.is_empty() {
        let saved_total: Option<f64> = models
            .iter()
            .map(|m| price(&m.model).map(|p| p * m.tokens.saved_weight()))
            .reduce(|a, b| match (a, b) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            })
            .flatten();
        // Per-model turn totals include subagents and unlogged work such as
        // compactions: attribute the remainder beyond main requests once.
        let rest = ReconciledSplit {
            tokens: model_tokens.minus(&main.tokens),
            cost: cost.map(|c| (c - main.cost.unwrap_or(0.)).max(0.)),
            saved: saved_total.map(|s| s - main.saved.unwrap_or(0.)),
        };
        if has_sub {
            sub = rest;
        } else {
            main.add(&rest);
        }
    } else if main.cost.is_none() && sub.cost.is_none() {
        // Only a turn-end cost (or zero-weight requests): no split known.
        main.cost = cost;
    }
    // Requests heavier than the models' totals: main's share cannot exceed the turn cost.
    if let (Some(total), Some(m)) = (cost, main.cost)
        && m > total
    {
        main.cost = Some(total);
        sub.cost = None;
    }
    (main, sub)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(input: u64, read: u64, w5m: u64, w1h: u64, output: u64) -> Tokens {
        Tokens { input, output, read, w5m, w1h }
    }

    #[test]
    fn reconciles_overlapping_provider_turn_totals_and_subagents_without_double_counting() {
        let main = tok(100, 1000, 200, 0, 50);
        let sub_reported = tok(200, 500, 0, 100, 10);
        // Provider turn total includes main + real subagent output (300 instead of 10).
        let total = tok(300, 1500, 200, 100, 350);
        let input = ReconcileInput {
            thread_id: "t1".into(),
            default_provider: "hal.claude".into(),
            requests: vec![
                RequestInput {
                    turn_id: Some("turn-1".into()),
                    item: Some(2),
                    at_ms: 1_000,
                    model: "claude-opus".into(),
                    subagent: None,
                    tokens: main,
                },
                RequestInput {
                    turn_id: Some("turn-1".into()),
                    item: None,
                    at_ms: 5_000, // late background subagent finishing after turn end!
                    model: "claude-opus".into(),
                    subagent: Some("toolu_1".into()),
                    tokens: sub_reported,
                },
            ],
            summaries: vec![TurnSummaryInput {
                turn_id: Some("turn-1".into()),
                item: 4,
                at_ms: 2_000,
                models: vec![ModelInput {
                    model: "claude-opus".into(),
                    tokens: total,
                    cost: Some(0.75),
                }],
            }],
            turn_ends: vec![TurnEndInput {
                turn_id: Some("turn-1".into()),
                item: 4,
                at_ms: Some(2_000),
                cost: Some(9.99), // stale inflated resumed cost should lose to models
                output_tokens: Some(350),
                is_error: false,
                subtype: "success".into(),
            }],
            turn_meta: vec![TurnMetaInput {
                id: "turn-1".into(),
                user_item: Some(1),
                end_item: Some(4),
                provider: Some("hal.claude".into()),
                requested_model: Some("hal.claude:opus".into()),
                resolved_model: Some("claude-opus".into()),
                effort: Some("high".into()),
                submitted_at_ms: Some(500),
                dispatched_at_ms: Some(700),
                first_response_at_ms: Some(1_100),
                ended_at_ms: Some(2_000),
                status: TurnStatus::Completed,
                turn_usage_reported: true,
            }],
            users: vec![UserInput { turn_id: Some("turn-1".into()), item: 1, at_ms: Some(700) }],
            tool_calls: vec![ToolCallInput { turn_id: Some("turn-1".into()), item: 3 }],
            thread_running: false,
        };
        let out = reconcile(&input);
        assert_eq!(out.turns.len(), 1);
        let t = &out.turns[0];
        assert_eq!(t.turn_id, "turn-1");
        assert_eq!(t.ended_at_ms, Some(2_000), "late subagent must not stretch ended_at_ms");
        assert_eq!(t.total_tokens(), total);
        assert_eq!(t.main.tokens, main);
        assert_eq!(t.sub.tokens, tok(200, 500, 0, 100, 300));
        assert!((t.cost().unwrap() - 0.75).abs() < 1e-9);
        assert_eq!(t.token_coverage, Coverage::ProviderReported);
        assert_eq!(t.usd_coverage, Coverage::ProviderReported);
        assert!(t.has_observed_tokens);
        assert_eq!(t.tool_call_count, 1);
        assert_eq!(t.main_request_count(), 1);
        assert_eq!(t.sub_request_count(), 1);
        assert_eq!(t.effort.as_deref(), Some("high"));
    }

    fn mixed_coverage_fixture() -> ReconcileInput {
        ReconcileInput {
            thread_id: "mix".into(),
            default_provider: "hal.claude".into(),
            thread_running: false,
            turn_ends: vec![
                TurnEndInput {
                    item: 10,
                    at_ms: Some(10_000),
                    cost: Some(0.12),
                    output_tokens: Some(40),
                    is_error: false,
                    subtype: "success".into(),
                    ..Default::default()
                },
                TurnEndInput {
                    turn_id: Some("t-zero".into()),
                    item: 20,
                    at_ms: Some(20_000),
                    cost: Some(0.0),
                    output_tokens: Some(0),
                    is_error: false,
                    subtype: "success".into(),
                },
                TurnEndInput {
                    turn_id: Some("t-codex".into()),
                    item: 30,
                    at_ms: Some(30_000),
                    cost: None,
                    output_tokens: None,
                    is_error: false,
                    subtype: "success".into(),
                },
                TurnEndInput {
                    turn_id: Some("t-int".into()),
                    item: 40,
                    at_ms: Some(40_000),
                    cost: Some(0.05),
                    output_tokens: Some(20),
                    is_error: true,
                    subtype: "error_during_execution".into(),
                },
                TurnEndInput {
                    item: 50,
                    at_ms: None,
                    cost: None,
                    output_tokens: None,
                    is_error: false,
                    subtype: "success".into(),
                    ..Default::default()
                },
            ],
            summaries: vec![TurnSummaryInput {
                turn_id: Some("t-zero".into()),
                item: 20,
                at_ms: 20_000,
                models: vec![],
            }],
            requests: vec![
                RequestInput {
                    turn_id: Some("t-codex".into()),
                    item: None,
                    at_ms: 25_000,
                    model: "gpt-6".into(),
                    subagent: None,
                    tokens: tok(200, 1000, 0, 0, 50),
                },
                RequestInput {
                    turn_id: Some("t-codex".into()),
                    item: None,
                    at_ms: 26_000,
                    model: "gpt-6".into(),
                    subagent: Some("codex-agent-1".into()),
                    tokens: tok(50, 500, 0, 0, 25),
                },
                RequestInput {
                    turn_id: Some("t-int".into()),
                    item: Some(35),
                    at_ms: 35_000,
                    model: "claude-opus".into(),
                    subagent: None,
                    tokens: tok(10, 100, 0, 0, 20),
                },
            ],
            turn_meta: vec![
                TurnMetaInput {
                    id: "t-zero".into(),
                    end_item: Some(20),
                    provider: Some("hal.claude".into()),
                    status: TurnStatus::Completed,
                    turn_usage_reported: true,
                    ..Default::default()
                },
                TurnMetaInput {
                    id: "t-codex".into(),
                    end_item: Some(30),
                    provider: Some("hal.codex".into()),
                    status: TurnStatus::Completed,
                    turn_usage_reported: false,
                    ..Default::default()
                },
                TurnMetaInput {
                    id: "t-int".into(),
                    end_item: Some(40),
                    provider: Some("hal.claude".into()),
                    status: TurnStatus::Interrupted,
                    turn_usage_reported: false,
                    ..Default::default()
                },
            ],
            users: vec![],
            tool_calls: vec![],
        }
    }

    #[test]
    fn distinguishes_codex_derived_missing_price_zero_historical_and_interrupted() {
        let out = reconcile(&mixed_coverage_fixture());
        assert_eq!(out.turns.len(), 5);

        assert_eq!(out.turns[0].token_coverage, Coverage::UnknownHistorical);
        assert!(!out.turns[0].has_observed_tokens);
        assert_eq!(out.turns[0].usd_coverage, Coverage::Derived);
        assert_eq!(out.turns[0].cost(), Some(0.12));

        assert_eq!(out.turns[1].token_coverage, Coverage::ReportedZero);
        assert!(out.turns[1].has_observed_tokens);
        assert_eq!(out.turns[1].total_tokens(), Tokens::default());
        assert_eq!(out.turns[1].usd_coverage, Coverage::ReportedZero);
        assert_eq!(out.turns[1].cost(), Some(0.0));

        assert_eq!(out.turns[2].provider, "hal.codex");
        assert_eq!(out.turns[2].token_coverage, Coverage::Derived);
        assert!(out.turns[2].has_observed_tokens);
        assert_eq!(out.turns[2].total_tokens(), tok(250, 1500, 0, 0, 75));
        assert_eq!(out.turns[2].usd_coverage, Coverage::MissingPrice);
        assert_eq!(out.turns[2].cost(), None);

        assert_eq!(out.turns[3].status, TurnStatus::Interrupted);
        assert_eq!(out.turns[3].token_coverage, Coverage::Incomplete);
        assert!(out.turns[3].has_observed_tokens);
        assert_eq!(out.turns[3].total_tokens(), tok(10, 100, 0, 0, 20));
        assert_eq!(out.turns[3].usd_coverage, Coverage::Incomplete);
        assert_eq!(out.turns[3].cost(), Some(0.05));

        assert_eq!(out.turns[4].activity_at, None);
        assert_eq!(out.turns[4].token_coverage, Coverage::UnknownHistorical);
        assert!(!out.turns[4].has_observed_tokens);
        assert_eq!(out.turns[4].usd_coverage, Coverage::UnknownHistorical);
        assert_eq!(out.turns[4].cost(), None);
    }

    #[test]
    fn mixed_priced_and_unpriced_models_mark_usd_missing_price_while_keeping_known_cost() {
        let a = tok(100, 0, 0, 0, 0);
        let input = ReconcileInput {
            thread_id: "t".into(),
            default_provider: "hal.claude".into(),
            summaries: vec![TurnSummaryInput {
                item: 2,
                at_ms: 2_000,
                models: vec![
                    ModelInput { model: "opus".into(), tokens: a, cost: Some(0.5) },
                    ModelInput { model: "local".into(), tokens: a, cost: None },
                ],
                ..Default::default()
            }],
            turn_ends: vec![TurnEndInput {
                item: 2,
                at_ms: Some(2_000),
                subtype: "success".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = reconcile(&input);
        assert_eq!(out.turns[0].token_coverage, Coverage::ProviderReported);
        assert_eq!(out.turns[0].usd_coverage, Coverage::MissingPrice);
        assert!(!out.turns[0].usd_coverage.is_measured());
        assert_eq!(out.turns[0].cost(), Some(0.5));
    }

    #[test]
    fn guarantees_unique_turn_ids_even_on_corrupted_duplicates() {
        let input = ReconcileInput {
            thread_id: "dup".into(),
            default_provider: "hal.claude".into(),
            turn_ends: vec![
                TurnEndInput { turn_id: Some("same".into()), item: 2, ..Default::default() },
                TurnEndInput { turn_id: Some("same".into()), item: 4, ..Default::default() },
            ],
            summaries: vec![
                TurnSummaryInput { item: 2, at_ms: 1000, ..Default::default() },
                TurnSummaryInput { item: 2, at_ms: 1500, ..Default::default() },
            ],
            ..Default::default()
        };
        let out = reconcile(&input);
        assert_eq!(out.turns.len(), 3);
        let ids: HashSet<&str> = out.turns.iter().map(|t| t.turn_id.as_str()).collect();
        assert_eq!(ids.len(), 3, "turn IDs must be unique: {ids:?}");
    }

    #[test]
    fn handles_cost_fallback_with_subagents_zero_weight_requests_and_non_finite_costs() {
        // 1. Unpriced models + end_cost + subagent splits proportionally across main & sub.
        let main = tok(100, 0, 0, 0, 0);
        let sub = tok(100, 0, 0, 0, 0);
        let total = tok(200, 0, 0, 0, 0);
        let input = ReconcileInput {
            thread_id: "edge".into(),
            default_provider: "hal.claude".into(),
            requests: vec![
                RequestInput {
                    turn_id: Some("t1".into()),
                    item: Some(1),
                    at_ms: 1000,
                    model: "opus".into(),
                    subagent: None,
                    tokens: main,
                },
                RequestInput {
                    turn_id: Some("t1".into()),
                    item: None,
                    at_ms: 1100,
                    model: "opus".into(),
                    subagent: Some("s1".into()),
                    tokens: sub,
                },
                // Zero-weight request on turn 2 with end_cost.
                RequestInput {
                    turn_id: Some("t2".into()),
                    item: Some(3),
                    at_ms: 2000,
                    model: "opus".into(),
                    subagent: None,
                    tokens: Tokens::default(),
                },
            ],
            summaries: vec![TurnSummaryInput {
                turn_id: Some("t1".into()),
                item: 2,
                at_ms: 1200,
                models: vec![ModelInput { model: "opus".into(), tokens: total, cost: None }],
            }],
            turn_ends: vec![
                TurnEndInput {
                    turn_id: Some("t1".into()),
                    item: 2,
                    at_ms: Some(1200),
                    cost: Some(0.50),
                    subtype: "success".into(),
                    ..Default::default()
                },
                TurnEndInput {
                    turn_id: Some("t2".into()),
                    item: 4,
                    at_ms: Some(2200),
                    cost: Some(0.10),
                    subtype: "success".into(),
                    ..Default::default()
                },
                TurnEndInput {
                    turn_id: Some("t3".into()),
                    item: 6,
                    at_ms: Some(3200),
                    cost: Some(f64::NAN),
                    subtype: "success".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let out = reconcile(&input);
        assert!((out.turns[0].main.cost.unwrap() - 0.25).abs() < 1e-9);
        assert!((out.turns[0].sub.cost.unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(out.turns[0].usd_coverage, Coverage::Derived);
        assert!((out.turns[1].cost().unwrap() - 0.10).abs() < 1e-9);
        assert_eq!(out.turns[1].usd_coverage, Coverage::Derived);
        assert_eq!(out.turns[2].cost(), None);
        assert_eq!(out.turns[2].usd_coverage, Coverage::UnknownHistorical);
    }

    #[test]
    fn exact_ms_cutoff_does_not_steal_next_turn_and_ended_interrupted_meta_does_not_absorb_trailing()
     {
        let input = ReconcileInput {
            thread_id: "hist".into(),
            default_provider: "hal.codex".into(),
            requests: vec![
                // Belongs to turn 1 (exact end 10_000).
                RequestInput {
                    item: None,
                    at_ms: 9_900,
                    model: "gpt-6".into(),
                    tokens: tok(10, 0, 0, 0, 5),
                    ..Default::default()
                },
                // Starts 300 ms after turn 1 ended — must go to turn 2, NOT stolen by +999 ms slack!
                RequestInput {
                    item: None,
                    at_ms: 10_300,
                    model: "gpt-6".into(),
                    tokens: tok(20, 0, 0, 0, 5),
                    ..Default::default()
                },
                // Trailing request after an already-ended interrupted TurnMeta.
                RequestInput {
                    item: None,
                    at_ms: 25_000,
                    model: "gpt-6".into(),
                    tokens: tok(30, 0, 0, 0, 5),
                    ..Default::default()
                },
            ],
            turn_ends: vec![
                TurnEndInput {
                    item: 2,
                    at_ms: Some(10_000),
                    subtype: "success".into(),
                    ..Default::default()
                },
                TurnEndInput {
                    item: 4,
                    at_ms: Some(15_000),
                    subtype: "success".into(),
                    ..Default::default()
                },
            ],
            turn_meta: vec![
                TurnMetaInput {
                    id: "t1".into(),
                    end_item: Some(2),
                    ended_at_ms: Some(10_000),
                    status: TurnStatus::Completed,
                    ..Default::default()
                },
                TurnMetaInput {
                    id: "t-crashed".into(),
                    user_item: Some(5),
                    end_item: None,
                    ended_at_ms: Some(20_000),
                    status: TurnStatus::Interrupted,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let out = reconcile(&input);
        assert_eq!(out.turns.len(), 4);
        assert_eq!(out.turns[0].total_tokens().input, 10);
        assert_eq!(out.turns[1].total_tokens().input, 20);
        assert_eq!(out.turns[2].turn_id, "t-crashed");
        assert_eq!(out.turns[2].requests.len(), 0);
        assert_eq!(out.turns[3].total_tokens().input, 30);
    }
}
