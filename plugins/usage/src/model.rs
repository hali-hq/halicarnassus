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

/// Gaps between events longer than this (ms) are squeezed on the axis.
pub const SQUEEZE_MS: u64 = 5 * 60 * 1000;
/// The cache's lifetimes (ms).
pub const TTL_5M: u64 = 5 * 60 * 1000;
pub const TTL_1H: u64 = 60 * 60 * 1000;
/// A main request whose context is below this share of the one before it
/// counts as a compaction when nothing else says so.
const COMPACTION_DROP: f64 = 0.6;

/// Token counts, as the provider reports them: `input` is the uncached part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub read: u64,
    pub w5m: u64,
    pub w1h: u64,
}

impl Tokens {
    pub fn written(&self) -> u64 {
        self.w5m + self.w1h
    }

    /// The prompt as sent: uncached, read and written.
    pub fn context(&self) -> u64 {
        self.input + self.read + self.written()
    }

    /// What it costs, in input-token units.
    pub fn weight(&self) -> f64 {
        self.input as f64
            + 0.1 * self.read as f64
            + 1.25 * self.w5m as f64
            + 2. * self.w1h as f64
            + 5. * self.output as f64
    }

    /// What the cache saved against sending it all uncached, in input-token
    /// units (negative when writing cost more than reading saved).
    pub fn saved_weight(&self) -> f64 {
        0.9 * self.read as f64 - 0.25 * self.w5m as f64 - 1.0 * self.w1h as f64
    }

    /// The cost of its parts at `p` a token: (read, written, input, output).
    pub fn parts_cost(&self, p: f64) -> [f64; 4] {
        [
            p * 0.1 * self.read as f64,
            p * (1.25 * self.w5m as f64 + 2. * self.w1h as f64),
            p * self.input as f64,
            p * 5. * self.output as f64,
        ]
    }

    /// Its parts' counts: (read, written, input, output).
    pub fn parts(&self) -> [f64; 4] {
        [self.read as f64, self.written() as f64, self.input as f64, self.output as f64]
    }

    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.read += other.read;
        self.w5m += other.w5m;
        self.w1h += other.w1h;
    }

    pub fn minus(&self, other: &Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(other.input),
            output: self.output.saturating_sub(other.output),
            read: self.read.saturating_sub(other.read),
            w5m: self.w5m.saturating_sub(other.w5m),
            w1h: self.w1h.saturating_sub(other.w1h),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Tokens::default()
    }

    pub fn uses_cache(&self) -> bool {
        self.read > 0 || self.written() > 0
    }

    /// The share of the prompt read from the cache.
    pub fn hit_rate(&self) -> Option<f64> {
        let prompt = self.context();
        (prompt > 0).then(|| self.read as f64 / prompt as f64)
    }
}

// ---- What goes in -----------------------------------------------------------------

/// One API request, as recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestIn {
    pub item: Option<u64>,
    pub at_ms: u64,
    pub model: String,
    pub subagent: Option<String>,
    pub tokens: Tokens,
}

/// One model's share of a turn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelIn {
    pub model: String,
    pub tokens: Tokens,
    pub cost: Option<f64>,
}

/// A turn's end: its item, when (none for turns from before times were
/// recorded), the cost the `turn-end` item says, and the usage recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnIn {
    pub item: u64,
    pub at_ms: Option<u64>,
    pub cost: Option<f64>,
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
    pub requests: Vec<RequestIn>,
    pub turns: Vec<TurnIn>,
    pub users: Vec<UserIn>,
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
    /// The first main request after the cache expired.
    pub after_expiry: bool,
}

impl Request {
    pub fn cost(&self) -> Option<f64> {
        self.p.map(|p| p * self.tokens.weight())
    }

    pub fn saved(&self) -> Option<f64> {
        self.p.map(|p| p * self.tokens.saved_weight())
    }

    /// What writing the cache cost, for a request that rewrote it.
    pub fn write_cost(&self) -> Option<f64> {
        let p = self.p?;
        Some(p * (1.25 * self.tokens.w5m as f64 + 2. * self.tokens.w1h as f64))
    }

    pub fn is_main(&self) -> bool {
        self.subagent.is_none()
    }
}

/// Main agent and subagents, kept apart.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Split {
    pub tokens: Tokens,
    pub cost: Option<f64>,
    pub saved: Option<f64>,
}

impl Split {
    fn add(&mut self, other: &Split) {
        self.tokens.add(&other.tokens);
        self.cost = add_opt(self.cost, other.cost);
        self.saved = add_opt(self.saved, other.saved);
    }
}

fn add_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.) + b.unwrap_or(0.)),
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
}

impl Turn {
    pub fn cost(&self) -> Option<f64> {
        add_opt(self.main.cost, self.sub.cost)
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
}

// ---- Working it out ---------------------------------------------------------------

/// Build the model. Turns are grouped by item order, which the transcript
/// keeps exactly: a main request belongs to the first turn-end after its
/// item, a user message starts the turn it comes before. Times only place
/// things on the axis (users' and older turn-ends' are whole seconds).
/// Subagent requests have no item, so they go by time: the first turn that
/// ended at or after them (allowing a turn-end's second to round down).
/// Requests after the last turn-end make a running turn.
pub fn build(input: &Input) -> Usage {
    // By item: the main agent's requests with one. By time: subagents',
    // and any without an item.
    let by_item = |r: &&RequestIn| r.subagent.is_none() && r.item.is_some();
    let mut main: Vec<&RequestIn> = input.requests.iter().filter(by_item).collect();
    main.sort_by_key(|r| (r.item, r.at_ms));
    let mut subs: Vec<&RequestIn> = input.requests.iter().filter(|r| !by_item(r)).collect();
    subs.sort_by_key(|r| r.at_ms);
    let mut users: Vec<&UserIn> = input.users.iter().collect();
    users.sort_by_key(|u| u.item);
    let mut ends: Vec<&TurnIn> = input.turns.iter().collect();
    ends.sort_by_key(|t| t.item);

    let mut usage = Usage::default();
    let (mut mi, mut si, mut ui) = (0, 0, 0);
    for end in &ends {
        let from_main = mi;
        while mi < main.len() && main[mi].item.is_some_and(|i| i < end.item) {
            mi += 1;
        }
        let from_sub = si;
        if let Some(end_ms) = end.at_ms {
            while si < subs.len() && subs[si].at_ms <= end_ms.saturating_add(999) {
                si += 1;
            }
        }
        // The last user message before the turn's first request (else its end).
        let until = main[from_main..mi].first().and_then(|r| r.item).unwrap_or(end.item);
        let mut user = None;
        while ui < users.len() && users[ui].item < end.item {
            if users[ui].item < until {
                user = Some(users[ui]);
            }
            ui += 1;
        }
        let reqs = merge(&main[from_main..mi], &subs[from_sub..si]);
        let last = reqs.iter().map(|r| r.at_ms).max();
        let Some(end_ms) = end.at_ms.or(last) else {
            usage.timeless += 1;
            usage.unrecorded += 1;
            // Counted in the totals, but not on the axis.
            usage.main.cost = add_opt(usage.main.cost, end.cost);
            continue;
        };
        let end_ms = end_ms.max(last.unwrap_or(0));
        usage.turns.push(make_turn(Some(end), &reqs, end_ms, user));
    }
    if mi < main.len() || si < subs.len() {
        let reqs = merge(&main[mi..], &subs[si..]);
        let last = reqs.iter().map(|r| r.at_ms).max().unwrap_or(0);
        let until = main[mi..].first().and_then(|r| r.item).unwrap_or(u64::MAX);
        let user = users[ui..].iter().rev().find(|u| u.item < until).copied();
        usage.turns.push(make_turn(None, &reqs, last, user));
    }
    for turn in &usage.turns {
        if !turn.recorded {
            usage.unrecorded += 1;
        }
        usage.main.add(&turn.main);
        usage.sub.add(&turn.sub);
    }
    usage.has_cache = usage.turns.iter().any(|t| {
        t.requests.iter().any(|r| r.tokens.uses_cache())
            || t.main.tokens.uses_cache()
            || t.sub.tokens.uses_cache()
    });
    if usage.has_cache {
        usage.spells = mark_expiries(&mut usage.turns);
    }
    let mut by_time = users;
    by_time.sort_by_key(|u| u.at_ms);
    usage.gaps = gaps(&usage, &by_time);
    usage.markers = markers(&usage.turns, &by_time);
    usage
}

/// Main and subagent requests, by time.
fn merge<'a>(main: &[&'a RequestIn], subs: &[&'a RequestIn]) -> Vec<&'a RequestIn> {
    let mut all: Vec<&RequestIn> = main.iter().chain(subs).copied().collect();
    all.sort_by_key(|r| r.at_ms);
    all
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

fn make_turn(
    end: Option<&TurnIn>,
    reqs: &[&RequestIn],
    end_ms: u64,
    user: Option<&UserIn>,
) -> Turn {
    let models: Vec<ModelIn> = end.map(|e| e.models.clone()).unwrap_or_default();
    let model_cost: Option<f64> = models.iter().filter_map(|m| m.cost).reduce(|a, b| a + b);
    // The turn's cost: what its models say (everything billed is in them),
    // else what its `turn-end` says. Not the turn-end when there are
    // models: older ones that resumed a session counted the session's
    // earlier cost again.
    let cost = model_cost.or_else(|| end.and_then(|e| e.cost));
    // Price per token: per model where it has a cost, else the turn's average.
    let req_weight: f64 = reqs.iter().map(|r| r.tokens.weight()).sum();
    let priced_weight: f64 =
        models.iter().filter(|m| m.cost.is_some()).map(|m| m.tokens.weight()).sum();
    let avg_p = cost.and_then(|c| {
        let w = if models.is_empty() { req_weight } else { priced_weight };
        (w > 0.).then(|| c / w)
    });
    // A model's own price; one that says no cost (a local model) has none.
    // A request whose model the turn doesn't list gets the turn's average.
    let price = |model: &str| -> Option<f64> {
        match models.iter().find(|m| m.model == model) {
            Some(m) => {
                let w = m.tokens.weight();
                m.cost.filter(|_| w > 0.).map(|c| c / w)
            }
            None => avg_p,
        }
    };
    let requests: Vec<Request> = reqs
        .iter()
        .map(|r| Request {
            item: r.item,
            at_ms: r.at_ms,
            model: r.model.clone(),
            subagent: r.subagent.clone(),
            tokens: r.tokens,
            p: price(&r.model),
            after_expiry: false,
        })
        .collect();

    let recorded = !requests.is_empty() || !models.is_empty();
    let (main, sub) = split(&requests, &models, cost, &price);
    let sub = Split {
        cost: sub.cost.filter(|c| *c > 1e-9 || !sub.tokens.is_empty()),
        saved: sub.saved.filter(|_| !sub.tokens.is_empty()),
        ..sub
    };

    // Where it starts: its message, else its first request, else just
    // before it ended.
    let first = requests.first().map(|r| r.at_ms);
    let start_ms = match (user, first) {
        (Some(u), Some(f)) => u.at_ms.min(f),
        (Some(u), None) => u.at_ms,
        (None, Some(f)) => f,
        (None, None) => end_ms.saturating_sub(1000),
    }
    .min(end_ms);
    let mut names: Vec<String> = models.iter().map(|m| m.model.clone()).collect();
    if names.is_empty() {
        for r in &requests {
            if !names.contains(&r.model) {
                names.push(r.model.clone());
            }
        }
    }
    Turn {
        item: end.map(|e| e.item),
        user: user.map(|u| u.item),
        start_ms,
        end_ms: end_ms.max(start_ms),
        requests,
        main,
        sub,
        models: names,
        recorded,
        reported: end.and_then(|e| e.cost),
    }
}

/// A turn's cost and tokens, main agent and subagents apart: each
/// request priced, then what the per-model figures add beyond the main
/// requests given to the subagents (when the turn had any) or else the
/// main agent.
fn split(
    requests: &[Request],
    models: &[ModelIn],
    cost: Option<f64>,
    price: &dyn Fn(&str) -> Option<f64>,
) -> (Split, Split) {
    let model_tokens = models.iter().fold(Tokens::default(), |mut t, m| {
        t.add(&m.tokens);
        t
    });
    let mut main = Split::default();
    let mut sub_reqs = Split::default();
    for r in requests {
        let split = if r.is_main() { &mut main } else { &mut sub_reqs };
        split.tokens.add(&r.tokens);
        split.cost = add_opt(split.cost, r.cost());
        split.saved = add_opt(split.saved, r.saved());
    }
    let has_sub = requests.iter().any(|r| !r.is_main());
    let mut sub = if has_sub { sub_reqs } else { Split::default() };
    if !models.is_empty() {
        let saved_total: Option<f64> = models
            .iter()
            .map(|m| price(&m.model).map(|p| p * m.tokens.saved_weight()))
            .reduce(|a, b| match (a, b) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            })
            .flatten();
        // The models' figures include subagents and work no request was
        // recorded for (a compaction): what the main requests don't account for.
        let rest = Split {
            tokens: model_tokens.minus(&main.tokens),
            cost: cost.map(|c| (c - main.cost.unwrap_or(0.)).max(0.)),
            saved: saved_total.map(|s| s - main.saved.unwrap_or(0.)),
        };
        if has_sub {
            sub = rest;
        } else {
            main.add(&rest);
        }
    } else if requests.is_empty() {
        // Only a `turn-end` cost: all of it is the turn's, no split known.
        main.cost = cost;
    }
    // Requests heavier than the models' totals (the log and the bill
    // disagree): the main agent's share can't be more than the turn cost.
    if let (Some(total), Some(m)) = (cost, main.cost)
        && m > total
    {
        main.cost = Some(total);
        sub.cost = None;
    }
    (main, sub)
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
        .filter(|w| w[1] - w[0] > SQUEEZE_MS)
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
        match u.compact {
            Some((before, after)) => out.push(Marker {
                at_ms: u.at_ms,
                item: Some(u.item),
                kind: MarkerKind::Compaction { before, after },
            }),
            None => out.push(Marker {
                at_ms: u.at_ms,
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
    pub fn width(&self, scale: Scale) -> f64 {
        self.x(self.end_ms, scale)
    }

    /// `pps` pixels per active second, each gap its usual width.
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

#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub id: BarId,
    pub from_ms: u64,
    pub to_ms: u64,
}

/// The bars, oldest first: one per turn, or for each turn in `expanded`
/// one per main request (a turn with none keeps its bar).
pub fn bars(usage: &Usage, expanded: &dyn Fn(usize) -> bool) -> Vec<Bar> {
    let mut out = Vec::new();
    for (ti, turn) in usage.turns.iter().enumerate() {
        let mut main = turn.main_requests().peekable();
        if expanded(ti) && main.peek().is_some() {
            let mut from = turn.start_ms;
            for (ri, req) in main {
                out.push(Bar {
                    id: BarId { turn: ti, request: Some(ri) },
                    from_ms: from,
                    to_ms: req.at_ms,
                });
                from = req.at_ms;
            }
        } else {
            out.push(Bar {
                id: BarId { turn: ti, request: None },
                from_ms: turn.start_ms,
                to_ms: turn.end_ms,
            });
        }
    }
    out
}

/// What a bar stands for: (tokens, price per token if known), main agent only.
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

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn tokens(input: u64, read: u64, w5m: u64, w1h: u64, output: u64) -> Tokens {
        Tokens { input, output, read, w5m, w1h }
    }

    fn req(at_ms: u64, t: Tokens) -> RequestIn {
        RequestIn { item: Some(at_ms * 10), at_ms, model: "opus".into(), subagent: None, tokens: t }
    }

    /// A turn-end's item, after the requests made up to `at_ms` (whose
    /// items are `at_ms * 10`).
    fn end_item(at_ms: u64) -> u64 {
        at_ms * 10 + 5
    }

    fn turn(at_ms: u64, cost: Option<f64>, models: Vec<ModelIn>) -> TurnIn {
        TurnIn { item: end_item(at_ms), at_ms: Some(at_ms), cost, models }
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
            }],
            users: vec![],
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
            }],
            users: vec![],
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
                },
            ],
            users: vec![],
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
                    item: Some(20),
                    at_ms: 10_700,
                    model: "opus".into(),
                    subagent: None,
                    tokens: t,
                },
                RequestIn {
                    item: Some(30),
                    at_ms: 15_000,
                    model: "opus".into(),
                    subagent: None,
                    tokens: t,
                },
            ],
            turns: vec![
                TurnIn { item: 25, at_ms: Some(10_000), cost: Some(0.1), models: vec![] },
                TurnIn { item: 35, at_ms: Some(16_000), cost: Some(0.1), models: vec![] },
            ],
            users: vec![
                UserIn { item: 10, at_ms: 9_000, text: "one".into(), compact: None },
                UserIn { item: 26, at_ms: 10_000, text: "two".into(), compact: None },
            ],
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
                TurnIn { item: end_item(300), at_ms: Some(300), cost: Some(0.3), models: vec![] },
                TurnIn { item: end_item(600), at_ms: Some(600), cost: Some(0.1), models: vec![] },
                // Before times were recorded.
                TurnIn { item: 0, at_ms: None, cost: Some(1.0), models: vec![] },
            ],
            users: vec![UserIn { item: 4001, at_ms: 400, text: "hi".into(), compact: None }],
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
                    models: vec![],
                },
                TurnIn {
                    item: end_item(2 * h + 4 * MIN),
                    at_ms: Some(2 * h + 4 * MIN),
                    cost: Some(0.1),
                    models: vec![],
                },
            ],
            users: vec![],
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
                models: vec![],
            }],
            users: vec![],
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
                models: vec![],
            }],
            users: vec![],
        };
        let usage = build(&input);
        assert_eq!(usage.gaps.len(), 1);
        assert!(!usage.gaps[0].expired);
        assert_eq!(usage.gaps[0].label(), "idle 30m");
    }

    #[test]
    fn expanded_turns_have_a_bar_per_main_request() {
        let t = tokens(1, 0, 0, 0, 1);
        let mut sub = req(150, t);
        sub.subagent = Some("x".into());
        let input = Input {
            requests: vec![req(100, t), sub, req(200, t), req(400, t)],
            turns: vec![
                TurnIn { item: end_item(300), at_ms: Some(300), cost: Some(0.3), models: vec![] },
                TurnIn { item: end_item(500), at_ms: Some(500), cost: Some(0.1), models: vec![] },
            ],
            users: vec![],
        };
        let usage = build(&input);
        assert_eq!(bars(&usage, &|_| false).len(), 2);
        let open = bars(&usage, &|t| t == 0);
        assert_eq!(open.len(), 3);
        assert_eq!(open[0].id, BarId { turn: 0, request: Some(0) });
        // The subagent's request (index 1) has no bar of its own.
        assert_eq!(open[1].id, BarId { turn: 0, request: Some(2) });
        assert_eq!(open[2].id, BarId { turn: 1, request: None });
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
                models: vec![],
            }],
            users: vec![UserIn { item: 501, at_ms: 50, text: "go".into(), compact: None }],
        };
        let usage = build(&input);
        let kinds: Vec<&MarkerKind> = usage.markers.iter().map(|m| &m.kind).collect();
        assert!(matches!(kinds[0], MarkerKind::User(t) if t == "go"));
        assert!(
            kinds.iter().any(|k| matches!(k, MarkerKind::ModelSwitch { to, .. } if to == "haiku"))
        );
        assert!(kinds.iter().any(|k| matches!(k, MarkerKind::Compaction { .. })));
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
                models: vec![],
            }],
            users: vec![],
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
}
