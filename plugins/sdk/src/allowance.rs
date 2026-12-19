//! Usage allowances: how much of each provider's rate-limit windows is left,
//! when they refill, and the reset credits that can refill them early.
//!
//! Plugins that can read an allowance (`hal.claude`, `hal.codex`,
//! `hal.antigravity`, a proxy) are **emitters**; the Usage pane and the
//! session meter are **readers**. They share only this module's types and a
//! channel, [`CHANNEL`]: an emitter publishes one [`Source`] per account
//! it reads, under the source's [`Source::id`] as the key, and readers decode
//! whatever is published. Only app-wide plugins should emit: a project
//! plugin's values don't reach the app-wide views.
//!
//! ## Emitting
//!
//! - In `init`, publish every source you know (the cached reading, or a stub
//!   that is [`State::Idle`] or [`State::NeedsSetup`]), so readers list it
//!   before its first refresh.
//! - Answer the two methods readers call (hand them to [`Request::parse`]).
//!   Both are fire-and-forget: answer at once, do the work afterwards, and
//!   publish what happened. Share one refresh in flight between callers and
//!   drop results from older requests.
//! - Bump [`Source::revision`] whenever what a reset is confirmed against
//!   changes: the account, the offers or the attempt.
//!
//! ```ignore
//! fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
//!     match allowance::Request::parse(method, &args) {
//!         Some(Ok(allowance::Request::Refresh { source })) => self.refresh(source),
//!         Some(Ok(allowance::Request::Reset { source, offer, attempt, revision })) => {
//!             if caller.plugin.as_deref() != Some(allowance::RESET_CALLER) {
//!                 return Err("only the Usage pane can spend a reset".into());
//!             }
//!             if host::refuse_hal_input("spend a reset credit") {
//!                 return Err("a reset needs the user, not hal input".into());
//!             }
//!             self.reset(source, offer, attempt, revision)?
//!         }
//!         Some(Err(err)) => return Err(err),
//!         None => return Err(format!("unknown method {method}")),
//!     }
//!     Ok(String::new())
//! }
//! ```
//!
//! ## Resets
//!
//! A source can list [`Resets`]: [`Offer`]s that refill windows early, and
//! the latest [`Attempt`] at using one. They're versioned apart from the
//! reading ([`RESETS_VERSION`]), so a reader that doesn't understand a newer
//! reset protocol still draws the reading ([`Resets::understood`]).
//!
//! An [`OfferKind::Spend`] offer spends a provider credit, which can't be
//! undone; an [`OfferKind::Free`] one is a local action such as clearing a
//! proxy's cooldown. An [`OfferKind::External`] one opens the provider's own
//! screen, which confirms and spends: the emitter tracks no attempt for it.
//! For the others the emitter owns each attempt:
//! - Accept `allowance.reset` only from [`RESET_CALLER`], and call
//!   `host::refuse_hal_input` too: it returns true (refused) while `hal`
//!   drives the window or a plugin that isn't built in is asking.
//! - Before any I/O, save the attempt (its id, the account, the offer and
//!   the exact request) and wait until that's on disk. The attempt id is the
//!   provider's idempotency key.
//! - Refuse a new attempt while the latest is [`AttemptState::is_open`], and
//!   one whose `revision` isn't the source's current one. Sending again
//!   with the id of an [`AttemptState::Unknown`] attempt is "Check again":
//!   resend the identical request, with the same key, to the same account.
//! - Publish [`AttemptState::Pending`], then the outcome, then refresh. At
//!   start-up a saved `Pending` attempt becomes `Unknown`; a fresh reading
//!   that shows the credit spent or the window refilled settles it.
//!
//! ## Reading
//!
//! Decode each published value with [`Emitted::decode`]. Values that don't
//! decode are from an incompatible emitter: skip them. Never refresh or
//! republish in response to a change event (that's a loop); refresh when a
//! view opens or the user asks, by calling [`Request::Refresh`] on the
//! emitter with `call_plugin`.
//!
//! Offer to use a reset only when [`Resets::can_reset`] says so: it checks
//! the protocol is understood, no attempt is open and the offer is usable.
//!
//! [`tightest`] and [`Source::tightest`] pick the window that runs out
//! first, [`Bucket::window_passed`] says a reading is older than its reset,
//! and [`countdown`], [`age`] and [`percent`] write times and shares the
//! same way everywhere.
//!
//! [`emit`] has what every emitter does the same way: revisions, the
//! cached reading, and the attempt ledger.

pub mod emit;

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::{
    json::{Persist, Value},
    persist,
};

/// The channel emitters publish [`Source`]s under, keyed by source id.
/// A breaking change takes a new name; fields are only ever added to this one.
pub const CHANNEL: &str = "hal.allowance/v1";

/// `allowance.refresh [source]`: read the allowance again ([`Request::Refresh`]).
pub const REFRESH: &str = "allowance.refresh";

/// `allowance.reset <source> <offer> <attempt-id> <revision>`: use a reset
/// offer ([`Request::Reset`]). Arguments after these are ignored on
/// purpose, so a later version can add some.
pub const RESET: &str = "allowance.reset";

/// The only plugin whose `allowance.reset` calls emitters accept: the Usage
/// pane, which asks the user to confirm first.
pub const RESET_CALLER: &str = "hal.usage";

/// The reading's schema version, written in every [`Source`].
pub const READING_VERSION: u32 = 1;

/// The reset part's schema version, written in every [`Resets`].
pub const RESETS_VERSION: u32 = 1;

// ---- The reading -----------------------------------------------------------------

/// One account's allowance, as one emitter reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// The reading's schema version ([`READING_VERSION`] when you build one).
    pub schema_version: u32,
    /// Your id for it, stable across restarts; also its key in [`CHANNEL`].
    pub id: String,
    /// Bumped whenever what a reset is confirmed against changes: the
    /// account, the offers or the attempt (not the windows' shares, which a
    /// running session moves all the time). A reset confirmed against an
    /// older revision is refused. Count up from 0 (don't use a
    /// time in milliseconds): JSON numbers stay exact only below 2^53.
    pub revision: u64,
    /// Whose allowance: `claude`, `codex`, `antigravity`, …
    pub provider: String,
    /// The account: an email or a label. `None` while unknown.
    pub account: Option<String>,
    /// The account's id as its provider lists it on `hal.accounts/v1`
    /// (`sdk::accounts`), so a reader can tell which of the provider's
    /// accounts this is. `None`: the provider lists no accounts (its only
    /// one), or the emitter predates this field.
    pub account_id: Option<String>,
    /// How it's reached: `direct` (the provider's own login), `cliproxyapi`, …
    pub origin: String,
    /// The subscription plan ("Pro", "Max 20x"), when known.
    pub plan: Option<String>,
    /// A proxy routes requests through this account now.
    pub active_route: bool,
    /// When the reading was taken, in Unix seconds; `None`: never.
    pub fetched_at: Option<u64>,
    /// Where reading it stands. Refreshing and errors keep the last reading.
    pub state: State,
    /// Lines worth showing with it ("Using your subscription").
    pub notes: Vec<String>,
    /// Short labels beside the account ("Extra usage on").
    pub badges: Vec<Badge>,
    /// Its rate-limit windows, in groups that share them.
    pub groups: Vec<Group>,
    /// Money or credits beside the windows. A source with balances and no
    /// groups is a credit-only reading.
    pub balances: Vec<Balance>,
    /// What can refill its windows early. `None`: nothing (or nothing this
    /// reader could decode).
    pub resets: Option<Resets>,
    /// Requests can't use this account right now (a proxy's cooldown, a
    /// sign-in that expired), whatever its windows say. `None`: nothing is
    /// known to stop it.
    pub unavailable: Option<Unavailable>,
}

impl Default for Source {
    fn default() -> Self {
        Source {
            schema_version: READING_VERSION,
            id: String::new(),
            revision: 0,
            provider: String::new(),
            account: None,
            account_id: None,
            origin: String::new(),
            plan: None,
            active_route: false,
            fetched_at: None,
            state: State::Idle,
            notes: Vec::new(),
            badges: Vec::new(),
            groups: Vec::new(),
            balances: Vec::new(),
            resets: None,
            unavailable: None,
        }
    }
}

impl Source {
    /// A source that hasn't been read yet.
    pub fn new(
        id: impl Into<String>,
        provider: impl Into<String>,
        origin: impl Into<String>,
    ) -> Self {
        Source {
            id: id.into(),
            provider: provider.into(),
            origin: origin.into(),
            ..Source::default()
        }
    }

    /// Its JSON, as published under [`CHANNEL`].
    pub fn encode(&self) -> String {
        self.to_json().to_string()
    }

    /// Read a published value. `None` if it isn't a source.
    pub fn decode(json: &str) -> Option<Source> {
        Source::from_json(&Value::parse(json)?)
    }

    /// Every bucket, with its group.
    pub fn buckets(&self) -> impl Iterator<Item = (&Group, &Bucket)> {
        self.groups.iter().flat_map(|g| g.buckets.iter().map(move |b| (g, b)))
    }

    /// The bucket with the least left; of equals, the one that refills first.
    pub fn tightest(&self) -> Option<&Bucket> {
        self.buckets().map(|(_, b)| b).min_by(|a, b| tighter(a, b))
    }

    /// A reading with balances but no windows.
    pub fn is_credit_only(&self) -> bool {
        self.groups.iter().all(|g| g.buckets.is_empty()) && !self.balances.is_empty()
    }
}

/// Of two buckets, the one that runs out first.
fn tighter(a: &Bucket, b: &Bucket) -> Ordering {
    a.remaining
        .total_cmp(&b.remaining)
        .then_with(|| a.resets_at.unwrap_or(u64::MAX).cmp(&b.resets_at.unwrap_or(u64::MAX)))
}

/// The bucket that runs out first among `provider`'s sources, with its
/// source. Filter `sources` first to look at fewer (only the active route,
/// say).
pub fn tightest<'a>(
    sources: impl IntoIterator<Item = &'a Source>,
    provider: &str,
) -> Option<(&'a Source, &'a Bucket)> {
    sources
        .into_iter()
        .filter(|s| s.provider == provider)
        .filter_map(|s| Some((s, s.tightest()?)))
        .min_by(|(_, a), (_, b)| tighter(a, b))
}

/// Where reading a source stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    /// Not read yet, and not being read.
    #[default]
    Idle,
    /// Being read; the last reading stays until the new one comes.
    Refreshing,
    /// Read.
    Ok,
    /// The last read failed (why); the reading before it stays.
    Error(String),
    /// There's no allowance to read here (why: "Using a custom endpoint").
    NotApplicable(String),
    /// It can be read once the user sets something up (what: "Log in to
    /// Codex").
    NeedsSetup(String),
}

impl State {
    fn kind(&self) -> (&'static str, Option<&str>) {
        match self {
            State::Idle => ("idle", None),
            State::Refreshing => ("refreshing", None),
            State::Ok => ("ok", None),
            State::Error(m) => ("error", Some(m)),
            State::NotApplicable(m) => ("not-applicable", Some(m)),
            State::NeedsSetup(m) => ("needs-setup", Some(m)),
        }
    }
}

impl Persist for State {
    fn to_json(&self) -> Value {
        let (kind, message) = self.kind();
        let mut map = BTreeMap::from([("kind".to_owned(), Value::String(kind.to_owned()))]);
        if let Some(m) = message {
            map.insert("message".into(), Value::String(m.to_owned()));
        }
        Value::Object(map)
    }

    /// A kind from a newer emitter reads as an error, so it shows.
    fn from_json(value: &Value) -> Option<Self> {
        let kind = value.get("kind")?.as_str()?;
        let message = value.get("message").and_then(Value::as_str).unwrap_or_default().to_owned();
        Some(match kind {
            "idle" => State::Idle,
            "refreshing" => State::Refreshing,
            "ok" => State::Ok,
            "error" => State::Error(message),
            "not-applicable" => State::NotApplicable(message),
            "needs-setup" => State::NeedsSetup(message),
            other if message.is_empty() => State::Error(format!("Unknown state “{other}”")),
            _ => State::Error(message),
        })
    }
}

/// A short label beside an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Badge {
    /// What it says ("Extra usage on").
    pub label: String,
    /// More about it, for a tooltip.
    pub detail: Option<String>,
}
persist!(Badge { label, detail });

/// Why an account can't take requests now, and until when.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unavailable {
    /// What stops it, one line each ("At its subscription limit", "Needs
    /// signing in again: the refresh token expired").
    pub reasons: Vec<String>,
    /// When it's expected back, in Unix seconds. `None`: not known, or it
    /// won't come back by itself ([`Unavailable::needs_user`]).
    pub until: Option<u64>,
    /// Someone has to act before it's usable again (sign it in, turn it on);
    /// waiting won't do it.
    pub needs_user: bool,
}
persist!(Unavailable { reasons, until, needs_user });

/// Windows that are counted together (one provider's limit, or a group of
/// models that share theirs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    /// Stable within its source ("codex", "gemini-models").
    pub id: String,
    /// What to call it ("Codex", "Gemini Models").
    pub label: String,
    /// One line under the label ("Gemini 4 Neon, Gemini 3.8 Flash").
    pub subtitle: Option<String>,
    /// How its limits work, in the provider's words.
    pub description: Option<String>,
    /// Its windows.
    pub buckets: Vec<Bucket>,
}
persist!(Group { id, label, subtitle, description, buckets });

/// One rate-limit window: what's left of it and when it refills.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bucket {
    /// Stable within its source ("five_hour", "codex.primary"). Reset offers
    /// name the buckets they clear by this.
    pub id: String,
    /// What to call it ("5-hour", "Current week (all models)").
    pub label: String,
    /// The kind of window when it has one (`session`, `5h`, `daily`,
    /// `weekly`), for readers that match windows across providers.
    pub window: Option<String>,
    /// How long the window is, in seconds, when known.
    pub window_secs: Option<u64>,
    /// What's left, 0 to 1.
    pub remaining: f64,
    /// When it refills, in Unix seconds, when known.
    pub resets_at: Option<u64>,
    /// When it refills, as the provider wrote it ("Resets Dec 2 at 7:59am
    /// (America/Edmonton)"), when there's no time to count down to.
    pub resets_label: Option<String>,
    /// More about it ("$4.20 of $50.00 extra spend").
    pub detail: Option<String>,
    /// The models it limits, as the provider names them: an id
    /// (`gpt-5.3-codex-spark`), a family (`opus`) or a name (`Gemini 4
    /// Neon`). Empty: every model of its source. See [`Bucket::limits`].
    pub models: Vec<String>,
}

impl Bucket {
    /// Whether this window limits `model` (an id, bare or
    /// `<provider>:<id>`): it lists no models, or one whose words
    /// (split at `-`, `.`, `_` and spaces, any case) are all among the
    /// model id's. So `opus` limits `claude-opus-5-5`, and `Gemini 4 Neon`
    /// limits `gemini-4-neon` but not `gemini-4-carbon`.
    pub fn limits(&self, model: &str) -> bool {
        let bare = model.rsplit_once(':').map_or(model, |(_, id)| id);
        let words = |s: &str| -> Vec<String> {
            s.split(['-', '.', '_', ' ', '/'])
                .filter(|w| !w.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        };
        let have = words(bare);
        self.models.is_empty()
            || self.models.iter().any(|m| {
                let want = words(m);
                !want.is_empty() && want.iter().all(|w| have.contains(w))
            })
    }

    /// The reading (taken at `fetched_at`) is older than this window's reset:
    /// it has refilled since, by how much isn't known. Show "Window passed:
    /// refresh", not "Refilled".
    pub fn window_passed(&self, fetched_at: Option<u64>, now: u64) -> bool {
        match (self.resets_at, fetched_at) {
            (Some(reset), Some(fetched)) => now >= reset && reset > fetched,
            _ => false,
        }
    }
}

impl Persist for Bucket {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        let mut put = |k: &str, v: Value| map.insert(k.to_owned(), v);
        put("id", self.id.to_json());
        put("label", self.label.to_json());
        put("window", self.window.to_json());
        put("window_secs", self.window_secs.to_json());
        put("remaining", self.remaining.to_json());
        put("resets_at", self.resets_at.to_json());
        put("resets_label", self.resets_label.to_json());
        put("detail", self.detail.to_json());
        if !self.models.is_empty() {
            put("models", self.models.to_json());
        }
        Value::Object(map)
    }

    /// `None` without a share left: a bucket is nothing without one.
    fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
        let remaining = share(value.get("remaining"))?;
        Some(Bucket {
            id: s("id").unwrap_or_default(),
            label: s("label").unwrap_or_default(),
            window: s("window"),
            window_secs: count(value.get("window_secs")),
            remaining,
            resets_at: count(value.get("resets_at")),
            resets_label: s("resets_label"),
            detail: s("detail"),
            models: list(value, "models"),
        })
    }
}

/// A whole number that isn't negative; anything else (missing, `null`, a
/// fraction, a string) is unknown.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "checked whole, non-negative and below 2^64 first"
)]
fn count(value: Option<&Value>) -> Option<u64> {
    value?
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0. && n.fract() == 0. && *n < u64::MAX as f64)
        .map(|n| n as u64)
}

/// Money or credits that come with an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Balance {
    /// Stable within its source ("extra_usage", "credits").
    pub id: String,
    /// What to call it ("Extra usage", "Credits").
    pub label: String,
    /// What's left, as the provider writes it ("$12.50", "1,200 credits").
    pub amount: Option<String>,
    /// What's been used, as the provider writes it ("$4.20").
    pub used: Option<String>,
    /// The cap, as the provider writes it ("$50.00").
    pub limit: Option<String>,
    /// What's left as a share, 0 to 1, when there's a cap.
    pub remaining: Option<f64>,
    /// There's no cap.
    pub unlimited: bool,
    /// When it refills, in Unix seconds, when it does.
    pub resets_at: Option<u64>,
    /// More about it.
    pub detail: Option<String>,
}

impl Persist for Balance {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        let mut put = |k: &str, v: Value| map.insert(k.to_owned(), v);
        put("id", self.id.to_json());
        put("label", self.label.to_json());
        put("amount", self.amount.to_json());
        put("used", self.used.to_json());
        put("limit", self.limit.to_json());
        put("remaining", self.remaining.to_json());
        put("unlimited", self.unlimited.to_json());
        put("resets_at", self.resets_at.to_json());
        put("detail", self.detail.to_json());
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Balance {
            id: s("id").unwrap_or_default(),
            label: s("label").unwrap_or_default(),
            amount: s("amount"),
            used: s("used"),
            limit: s("limit"),
            remaining: share(value.get("remaining")),
            unlimited: value.get("unlimited").and_then(Value::as_bool).unwrap_or(false),
            resets_at: count(value.get("resets_at")),
            detail: s("detail"),
        })
    }
}

/// A share, clamped to 0–1; anything but a finite number is unknown.
fn share(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|r| r.is_finite()).map(|r| r.clamp(0., 1.))
}

// ---- Resets ----------------------------------------------------------------------

/// What can refill a source's windows early, and the latest attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct Resets {
    /// This part's schema version ([`RESETS_VERSION`] when you build one).
    pub schema_version: u32,
    /// The offers. An offer the provider lists but that can't be used now
    /// stays here with [`Offer::usable_now`] false, so it shows as muted.
    pub offers: Vec<Offer>,
    /// The latest attempt at using one, until a later reading settles it.
    pub attempt: Option<Attempt>,
}

impl Default for Resets {
    fn default() -> Self {
        Resets { schema_version: RESETS_VERSION, offers: Vec::new(), attempt: None }
    }
}

impl Resets {
    /// This reader knows the protocol these offers use. Show a newer one's
    /// offers and attempt as information only: don't offer to use them.
    pub fn understood(&self) -> bool {
        self.schema_version <= RESETS_VERSION
    }

    /// A new attempt may start: this reader understands the protocol, and
    /// the latest attempt isn't pending or unknown.
    pub fn can_start(&self) -> bool {
        self.understood() && !self.attempt.as_ref().is_some_and(|a| a.state.is_open())
    }

    /// The user may be offered `offer`: a new attempt may start
    /// ([`Resets::can_start`]) and the offer is usable now. An
    /// [`OfferKind::External`] offer starts no attempt, but an open one on
    /// the source still holds it back, as for the others.
    pub fn can_reset(&self, offer: &Offer) -> bool {
        self.can_start() && offer.usable_now
    }
}

impl Persist for Resets {
    fn to_json(&self) -> Value {
        Value::Object(BTreeMap::from([
            ("schema_version".to_owned(), self.schema_version.to_json()),
            ("offers".to_owned(), self.offers.to_json()),
            ("attempt".to_owned(), self.attempt.to_json()),
        ]))
    }

    /// `None` without a schema version. Offers that don't decode are
    /// dropped. A missing or `null` attempt is none; one that's there but
    /// doesn't decode reads as an [`AttemptState::Unknown`] attempt with no
    /// id, so no new attempt starts until a fresh reading replaces it.
    fn from_json(value: &Value) -> Option<Self> {
        let schema_version = u32::try_from(count(value.get("schema_version"))?).ok()?;
        let attempt = match value.get("attempt") {
            None | Some(Value::Null) => None,
            Some(attempt) => Some(Attempt::from_json(attempt).unwrap_or_default()),
        };
        Some(Resets { schema_version, offers: list(value, "offers"), attempt })
    }
}

/// One way to refill windows early.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    /// Your id for it: what [`Request::Reset`] gets. A provider's credit or
    /// grant id, or your own for "the next available credit".
    pub id: String,
    /// What to call it ("Reset credit", "Clear cooldown").
    pub label: String,
    /// Whether using it spends something.
    pub kind: OfferKind,
    /// The [`Bucket::id`]s it clears. `None`: not known ("Resets the
    /// eligible windows").
    pub clears: Option<Vec<String>>,
    /// How many uses are left; `None`: unknown (not 0).
    pub left: Option<u64>,
    /// How many uses it came with; `None`: unknown.
    pub total: Option<u64>,
    /// When it expires, in Unix seconds; `None`: it doesn't, or unknown.
    pub expires_at: Option<u64>,
    /// It can be used now.
    pub usable_now: bool,
    /// Why it can't be used now ("Only at a limit", "Paused").
    pub why_not: Option<String>,
    /// More about it, in the provider's words.
    pub detail: Option<String>,
}

impl Persist for Offer {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        let mut put = |k: &str, v: Value| map.insert(k.to_owned(), v);
        put("id", self.id.to_json());
        put("label", self.label.to_json());
        put("kind", self.kind.to_json());
        put("clears", self.clears.to_json());
        put("left", self.left.to_json());
        put("total", self.total.to_json());
        put("expires_at", self.expires_at.to_json());
        put("usable_now", self.usable_now.to_json());
        put("why_not", self.why_not.to_json());
        put("detail", self.detail.to_json());
        Value::Object(map)
    }

    /// `None` without an id. Counts that aren't whole and non-negative read
    /// as unknown; a missing `usable_now` reads as false.
    fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Offer {
            id: s("id").filter(|id| !id.is_empty())?,
            label: s("label").unwrap_or_default(),
            kind: value.get("kind").and_then(OfferKind::from_json).unwrap_or_default(),
            clears: value.get("clears").and_then(Persist::from_json),
            left: count(value.get("left")),
            total: count(value.get("total")),
            expires_at: count(value.get("expires_at")),
            usable_now: value.get("usable_now").and_then(Value::as_bool).unwrap_or(false),
            why_not: s("why_not"),
            detail: s("detail"),
        })
    }
}

/// Whether using an offer spends something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OfferKind {
    /// Spends a provider credit, which can't be undone ("Reset"). Also how a
    /// kind from a newer emitter reads, so it's confirmed as one.
    #[default]
    Spend,
    /// A free local action, such as clearing a proxy's cooldown ("Clear
    /// cooldown").
    Free,
    /// Opens the provider's own screen (Claude Code's `/limit-reset` in a
    /// terminal), where the provider confirms and spends. No attempt is
    /// tracked: [`Request::Reset`] only opens it. A reader that predates
    /// this kind reads it as [`OfferKind::Spend`], the careful side.
    External,
}

impl Persist for OfferKind {
    fn to_json(&self) -> Value {
        Value::String(
            match self {
                OfferKind::Spend => "spend",
                OfferKind::Free => "free",
                OfferKind::External => "external",
            }
            .into(),
        )
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "free" => OfferKind::Free,
            "external" => OfferKind::External,
            _ => OfferKind::Spend,
        })
    }
}

/// An attempt at using an offer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attempt {
    /// The [`Offer::id`] it used.
    pub offer: String,
    /// Its id, which is also the provider's idempotency key.
    pub id: String,
    /// How it went.
    pub state: AttemptState,
    /// When it last changed, in Unix seconds.
    pub at: u64,
    /// More about how it went, in the provider's words.
    pub message: Option<String>,
}

impl Persist for Attempt {
    fn to_json(&self) -> Value {
        Value::Object(BTreeMap::from([
            ("offer".to_owned(), self.offer.to_json()),
            ("id".to_owned(), self.id.to_json()),
            ("state".to_owned(), self.state.to_json()),
            ("at".to_owned(), self.at.to_json()),
            ("message".to_owned(), self.message.to_json()),
        ]))
    }

    /// `None` without an id. A missing or unknown state reads as
    /// [`AttemptState::Unknown`]; a time that isn't a whole, non-negative
    /// number as 0.
    fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Attempt {
            offer: s("offer").unwrap_or_default(),
            id: s("id").filter(|id| !id.is_empty())?,
            state: value.get("state").and_then(AttemptState::from_json).unwrap_or_default(),
            at: count(value.get("at")).unwrap_or(0),
            message: s("message"),
        })
    }
}

/// How an attempt went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AttemptState {
    /// Sent, no answer yet.
    Pending,
    /// The windows were reset. Also a retry the provider says already
    /// succeeded with this key (Codex's `alreadyRedeemed`).
    Reset,
    /// No window needed resetting; nothing was spent.
    NothingToReset,
    /// No credit was left.
    NoCredit,
    /// The offer had already been used up.
    AlreadyUsed,
    /// Too soon after the last reset.
    Cooldown,
    /// The account can't use it.
    Ineligible,
    /// Refused before anything could be spent (signed out, rate limited):
    /// a new attempt may start.
    Failed,
    /// It may or may not have gone through. Offer "Check again", with the
    /// same id, never a fresh attempt. Also how a state from a newer
    /// emitter reads.
    #[default]
    Unknown,
}

/// Every state, for decoding by [`AttemptState::as_str`].
const ATTEMPT_STATES: [AttemptState; 9] = [
    AttemptState::Pending,
    AttemptState::Reset,
    AttemptState::NothingToReset,
    AttemptState::NoCredit,
    AttemptState::AlreadyUsed,
    AttemptState::Cooldown,
    AttemptState::Ineligible,
    AttemptState::Failed,
    AttemptState::Unknown,
];

impl AttemptState {
    /// Not settled: no new attempt may start on the source.
    pub fn is_open(self) -> bool {
        matches!(self, AttemptState::Pending | AttemptState::Unknown)
    }

    /// Its name in JSON (`nothing-to-reset`).
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptState::Pending => "pending",
            AttemptState::Reset => "reset",
            AttemptState::NothingToReset => "nothing-to-reset",
            AttemptState::NoCredit => "no-credit",
            AttemptState::AlreadyUsed => "already-used",
            AttemptState::Cooldown => "cooldown",
            AttemptState::Ineligible => "ineligible",
            AttemptState::Failed => "failed",
            AttemptState::Unknown => "unknown",
        }
    }
}

impl Persist for AttemptState {
    fn to_json(&self) -> Value {
        Value::String(self.as_str().to_owned())
    }

    fn from_json(value: &Value) -> Option<Self> {
        let name = value.as_str()?;
        Some(ATTEMPT_STATES.into_iter().find(|s| s.as_str() == name).unwrap_or_default())
    }
}

// ---- Source JSON -----------------------------------------------------------------

impl Persist for Source {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        let mut put = |k: &str, v: Value| map.insert(k.to_owned(), v);
        put("schema_version", self.schema_version.to_json());
        put("id", self.id.to_json());
        put("revision", self.revision.to_json());
        put("provider", self.provider.to_json());
        put("account", self.account.to_json());
        put("account_id", self.account_id.to_json());
        put("origin", self.origin.to_json());
        put("plan", self.plan.to_json());
        put("active_route", self.active_route.to_json());
        put("fetched_at", self.fetched_at.to_json());
        put("state", self.state.to_json());
        put("notes", self.notes.to_json());
        put("badges", self.badges.to_json());
        put("groups", self.groups.to_json());
        put("balances", self.balances.to_json());
        put("resets", self.resets.to_json());
        put("unavailable", self.unavailable.to_json());
        Value::Object(map)
    }

    /// `None` without a schema version, id or provider. Unknown fields are
    /// ignored, and a reset part that doesn't decode reads as none.
    fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Source {
            schema_version: u32::try_from(count(value.get("schema_version"))?).ok()?,
            id: s("id").filter(|id| !id.is_empty())?,
            revision: count(value.get("revision")).unwrap_or(0),
            provider: s("provider").filter(|p| !p.is_empty())?,
            account: s("account"),
            account_id: s("account_id").filter(|id| !id.is_empty()),
            origin: s("origin").unwrap_or_default(),
            plan: s("plan"),
            active_route: value.get("active_route").and_then(Value::as_bool).unwrap_or(false),
            fetched_at: count(value.get("fetched_at")),
            state: value.get("state").and_then(State::from_json).unwrap_or_default(),
            notes: list(value, "notes"),
            badges: list(value, "badges"),
            groups: list(value, "groups"),
            balances: list(value, "balances"),
            resets: value.get("resets").and_then(Resets::from_json),
            unavailable: value.get("unavailable").and_then(Unavailable::from_json),
        })
    }
}

/// A list field; missing or not a list reads as empty, and items that don't
/// decode are dropped.
fn list<T: Persist>(value: &Value, key: &str) -> Vec<T> {
    value.get(key).and_then(Persist::from_json).unwrap_or_default()
}

/// A source as a reader finds it: with the plugin that published it, which
/// is the one to call for [`Request::Refresh`] and [`Request::Reset`].
#[derive(Clone, Debug, PartialEq)]
pub struct Emitted {
    /// The publishing plugin's id (the host stamps it).
    pub plugin: String,
    /// The key it was published under (its [`Source::id`]).
    pub key: String,
    /// The source.
    pub source: Source,
}

impl Emitted {
    /// Read one value published under [`CHANNEL`]. `None` if it isn't a
    /// source, or was published under a key that isn't its id: skip it.
    pub fn decode(plugin: &str, key: &str, json: &str) -> Option<Emitted> {
        let source = Source::decode(json).filter(|s| s.id == key)?;
        Some(Emitted { plugin: plugin.to_owned(), key: key.to_owned(), source })
    }
}

// ---- The methods -----------------------------------------------------------------

/// A reader's request to an emitter, through its `call`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// `allowance.refresh [source]`: read again, this source or all of yours.
    Refresh {
        /// The [`Source::id`]; `None`: every source you emit.
        source: Option<String>,
    },
    /// `allowance.reset <source> <offer> <attempt-id> <revision>`: use an
    /// offer, as the user confirmed it.
    Reset {
        /// The [`Source::id`].
        source: String,
        /// The [`Offer::id`].
        offer: String,
        /// The attempt's id and idempotency key. A new one for a new
        /// attempt; the unknown attempt's for "Check again".
        attempt: String,
        /// The [`Source::revision`] the user saw when confirming.
        revision: u64,
    },
}

impl Request {
    /// Read a `call`: `None` if it isn't an `allowance.*` method, an error if
    /// its arguments don't make sense.
    pub fn parse(method: &str, args: &[String]) -> Option<Result<Request, String>> {
        Some(match method {
            REFRESH => {
                Ok(Request::Refresh { source: args.first().filter(|s| !s.is_empty()).cloned() })
            }
            RESET => match args {
                [source, offer, attempt, revision, ..]
                    if !source.is_empty() && !offer.is_empty() && !attempt.is_empty() =>
                {
                    revision
                        .parse()
                        .map(|revision| Request::Reset {
                            source: source.clone(),
                            offer: offer.clone(),
                            attempt: attempt.clone(),
                            revision,
                        })
                        .map_err(|err| format!("{RESET}: revision “{revision}”: {err}"))
                }
                _ => Err(format!("{RESET}: expects <source> <offer> <attempt-id> <revision>")),
            },
            _ => return None,
        })
    }

    /// The method and arguments to call an emitter with.
    pub fn to_call(&self) -> (&'static str, Vec<String>) {
        match self {
            Request::Refresh { source } => (REFRESH, source.iter().cloned().collect()),
            Request::Reset { source, offer, attempt, revision } => {
                (RESET, vec![source.clone(), offer.clone(), attempt.clone(), revision.to_string()])
            }
        }
    }
}

// ---- Writing it ------------------------------------------------------------------

/// A share left, as a percentage: "18%", "<1%"; never "100%" or "0%" unless
/// it is, and "–" for a share that isn't a number.
pub fn percent(remaining: f64) -> String {
    if remaining.is_nan() {
        return "–".to_owned();
    }
    let percent = remaining.clamp(0., 1.) * 100.;
    match percent {
        p if p > 0. && p < 1. => "<1%".to_owned(),
        p if p > 99. && p < 100. => "99%".to_owned(),
        p => format!("{p:.0}%"),
    }
}

/// Time until `resets_at`, in minutes at the finest: "1 min" (rounded up),
/// "2 h 14 min", "6 d 20 h". `None` once it's reached.
pub fn countdown(resets_at: u64, now: u64) -> Option<String> {
    let secs = resets_at.checked_sub(now).filter(|s| *s > 0)?;
    Some(minutes(secs.div_ceil(60)))
}

/// How long ago `fetched_at` was: "just now", "5 min ago", "2 h 14 min ago".
pub fn age(fetched_at: u64, now: u64) -> String {
    match now.saturating_sub(fetched_at) / 60 {
        0 => "just now".to_owned(),
        m => format!("{} ago", minutes(m)),
    }
}

fn minutes(m: u64) -> String {
    match m {
        0..60 => format!("{m} min"),
        60..1440 => match (m / 60, m % 60) {
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        },
        _ => match (m / 1440, m % 1440 / 60) {
            (d, 0) => format!("{d} d"),
            (d, h) => format!("{d} d {h} h"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which models a window limits, by the provider's names for them.
    #[test]
    fn a_bucket_limits_the_models_it_names() {
        let all = Bucket { remaining: 0.5, ..Bucket::default() };
        assert!(all.limits("hal.codex:gpt-6.3-astra"), "no list: every model");
        let opus = Bucket { models: vec!["opus".into()], ..all.clone() };
        assert!(opus.limits("hal.claude:claude-opus-5-5"));
        assert!(opus.limits("opus"));
        assert!(!opus.limits("hal.claude:claude-sonnet-5-5"));
        let neon = Bucket { models: vec!["Gemini 4 Neon".into(), "GPT-OSS 120B".into()], ..all };
        assert!(neon.limits("hal.antigravity:gemini-4-neon"));
        assert!(neon.limits("gpt-oss-120b"));
        assert!(!neon.limits("hal.antigravity:gemini-4-carbon"));
        assert!(!neon.limits("hal.antigravity:gemini-pro-orchestrator-neon"));
    }

    /// A reading from an emitter that predates `models` and `account_id`
    /// reads as before: every model, no account id. A reader that doesn't
    /// know them ignores them (unknown fields are skipped).
    #[test]
    fn older_readings_have_no_models_or_account_id() {
        let old = r#"{"schema_version":1,"id":"claude:work","provider":"claude","groups":[
            {"id":"claude","label":"Claude","buckets":[{"id":"five_hour","remaining":0.4}]}]}"#;
        let s = Source::decode(old).unwrap();
        assert_eq!(s.account_id, None);
        assert!(s.groups[0].buckets[0].models.is_empty());
        // An empty list isn't written, so older readers see what they saw.
        assert!(!s.encode().contains("\"models\""));
    }

    /// A Codex account with a reset credit, as `hal.codex` would publish it.
    fn codex() -> Source {
        Source {
            revision: 7,
            account: Some("me@example.com".into()),
            account_id: Some("work".into()),
            plan: Some("Plus".into()),
            active_route: true,
            fetched_at: Some(1_000),
            state: State::Ok,
            notes: vec!["Using your subscription".into()],
            badges: vec![
                Badge { label: "Extra usage on".into(), detail: Some("$50 a month".into()) },
                Badge { label: "Team".into(), detail: None },
            ],
            groups: vec![Group {
                id: "codex".into(),
                label: "Codex".into(),
                subtitle: Some("GPT-5.5-Codex".into()),
                description: Some("Shared by every Codex model".into()),
                buckets: vec![
                    Bucket {
                        id: "codex.primary".into(),
                        label: "5-hour".into(),
                        window: Some("5h".into()),
                        window_secs: Some(18_000),
                        remaining: 0.2,
                        resets_at: Some(5_000),
                        resets_label: Some("Resets at 3pm".into()),
                        detail: Some("80% used".into()),
                        models: Vec::new(),
                    },
                    Bucket {
                        id: "codex.secondary".into(),
                        label: "Weekly".into(),
                        window: Some("weekly".into()),
                        window_secs: Some(604_800),
                        remaining: 0.98,
                        resets_at: Some(600_000),
                        resets_label: None,
                        detail: None,
                        models: vec!["GPT-5.5-Codex".into()],
                    },
                ],
            }],
            balances: vec![
                Balance {
                    id: "credits".into(),
                    label: "Credits".into(),
                    amount: Some("$12.50".into()),
                    used: Some("$4.20".into()),
                    limit: Some("$50.00".into()),
                    remaining: Some(0.25),
                    unlimited: false,
                    resets_at: Some(700_000),
                    detail: Some("Monthly".into()),
                },
                Balance {
                    id: "pool".into(),
                    label: "Pool".into(),
                    unlimited: true,
                    ..Balance::default()
                },
            ],
            resets: Some(Resets {
                offers: vec![
                    Offer {
                        id: "next".into(),
                        label: "Reset credit".into(),
                        kind: OfferKind::Spend,
                        clears: Some(vec!["codex.primary".into(), "codex.secondary".into()]),
                        left: Some(3),
                        total: Some(5),
                        expires_at: Some(2_000_000),
                        usable_now: true,
                        why_not: None,
                        detail: Some("Granted for the outage".into()),
                    },
                    Offer {
                        id: "cooldown".into(),
                        label: "Clear cooldown".into(),
                        kind: OfferKind::Free,
                        clears: None,
                        left: None,
                        total: None,
                        expires_at: None,
                        usable_now: false,
                        why_not: Some("No cooldown".into()),
                        detail: None,
                    },
                ],
                attempt: Some(Attempt {
                    offer: "next".into(),
                    id: "a1".into(),
                    state: AttemptState::NothingToReset,
                    at: 900,
                    message: Some("Nothing to reset".into()),
                }),
                ..Resets::default()
            }),
            unavailable: Some(Unavailable {
                reasons: vec!["Cooling down".into()],
                until: Some(4_000),
                needs_user: false,
            }),
            ..Source::new("codex:me", "codex", "direct")
        }
    }

    #[test]
    fn sources_round_trip() {
        let source = codex();
        assert_eq!(Source::decode(&source.encode()), Some(source));
        let states = [
            State::Idle,
            State::Refreshing,
            State::Error("boom".into()),
            State::NotApplicable("Using a custom endpoint".into()),
            State::NeedsSetup("Log in".into()),
        ];
        for state in states {
            let source = Source { state, ..Source::new("s", "claude", "direct") };
            assert_eq!(Source::decode(&source.encode()), Some(source));
        }
    }

    #[test]
    fn readings_without_unavailable_still_decode() {
        let mut old = codex();
        old.unavailable = None;
        let mut json = Value::parse(&old.encode()).unwrap();
        if let Value::Object(map) = &mut json {
            map.remove("unavailable");
        }
        assert_eq!(Source::decode(&json.to_string()), Some(old));
    }

    #[test]
    fn ignores_unknown_fields_and_bad_values() {
        let json = r#"{"schema_version": 1, "id": "s", "provider": "antigravity", "future": [1],
            "state": {"kind": "sleeping"},
            "groups": [{"id": "g", "label": "Gemini", "shiny": true, "buckets": [
                {"id": "w", "remaining": 1.7, "resets_at": -3, "new": {}},
                {"id": "no-share"}
            ]}]}"#;
        let source = Source::decode(json).unwrap();
        assert_eq!(source.state, State::Error("Unknown state “sleeping”".into()));
        let buckets = &source.groups[0].buckets;
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].remaining, 1.);
        assert_eq!(buckets[0].resets_at, None);
        // Not a source: no version, no id, not JSON.
        assert_eq!(Source::decode(r#"{"id": "s", "provider": "codex"}"#), None);
        assert_eq!(Source::decode(r#"{"schema_version": 1, "provider": "codex"}"#), None);
        assert_eq!(Source::decode("nope"), None);
    }

    #[test]
    fn a_newer_reset_version_keeps_the_reading() {
        let with_resets = |resets: Value| {
            let mut value = codex().to_json();
            if let Value::Object(map) = &mut value {
                map.insert("resets".into(), resets);
            }
            Source::from_json(&value).unwrap()
        };
        let resets = r#"{"schema_version": 2, "offers": [{"id": "x", "kind": "barter"}],
            "attempt": {"offer": "x", "id": "a", "state": "haggling", "at": 5}}"#;
        let source = with_resets(Value::parse(resets).unwrap());
        assert_eq!(source.groups, codex().groups);
        let resets = source.resets.unwrap();
        assert!(!resets.understood());
        // An unknown kind is confirmed as a spend; an unknown state blocks.
        assert_eq!(resets.offers[0].kind, OfferKind::Spend);
        assert_eq!(resets.attempt.unwrap().state, AttemptState::Unknown);

        // A reset part this reader can't decode at all is dropped.
        let source = with_resets(Value::String("v3".into()));
        assert_eq!(source.resets, None);
        assert_eq!(source.groups, codex().groups);
    }

    #[test]
    fn offer_kinds_round_trip_and_external_reads_as_spend_when_older() {
        for kind in [OfferKind::Spend, OfferKind::Free, OfferKind::External] {
            assert_eq!(OfferKind::from_json(&kind.to_json()), Some(kind));
        }
        assert_eq!(OfferKind::External.to_json(), Value::String("external".into()));
        let offer =
            Offer { id: "limit-reset".into(), kind: OfferKind::External, ..Offer::default() };
        assert_eq!(Offer::from_json(&offer.to_json()), Some(offer.clone()));
        // A reader that predates it: anything but "free" was a spend.
        let older = |v: &Value| if v.as_str() == Some("free") { "free" } else { "spend" };
        assert_eq!(older(&offer.kind.to_json()), "spend");
    }

    #[test]
    fn unknown_counts_stay_apart_from_zero() {
        let read = |left: &str| {
            let json =
                format!(r#"{{"schema_version": 1, "offers": [{{"id": "o", "left": {left}}}]}}"#);
            Resets::from_json(&Value::parse(&json).unwrap()).unwrap().offers[0].left
        };
        assert_eq!(read("0"), Some(0));
        assert_eq!(read("3"), Some(3));
        assert_eq!(read("null"), None);
        assert_eq!(read("-1"), None);
        assert_eq!(read("1.5"), None);
        let none = Offer { left: Some(0), ..Offer::default() };
        let unknown = Offer { left: None, ..Offer::default() };
        assert_ne!(none.to_json().get("left"), unknown.to_json().get("left"));
        // `clears`: unknown is not "nothing".
        let clears =
            |c: Option<Vec<String>>| Offer { id: "o".into(), clears: c, ..Offer::default() };
        for offer in [clears(None), clears(Some(vec![])), clears(Some(vec!["five_hour".into()]))] {
            assert_eq!(Offer::from_json(&offer.to_json()), Some(offer));
        }
    }

    #[test]
    fn attempts_open_and_settled() {
        for state in ATTEMPT_STATES {
            assert_eq!(AttemptState::from_json(&state.to_json()), Some(state));
        }
        let mut resets = codex().resets.unwrap();
        let (usable, unusable) = (&resets.offers[0].clone(), &resets.offers[1].clone());
        assert!(resets.can_start());
        assert!(resets.can_reset(usable));
        assert!(!resets.can_reset(unusable));
        for state in [AttemptState::Pending, AttemptState::Unknown] {
            resets.attempt.as_mut().unwrap().state = state;
            assert!(!resets.can_start());
            assert!(!resets.can_reset(usable));
        }
        resets.attempt = None;
        resets.schema_version = RESETS_VERSION + 1;
        assert!(!resets.can_start());
        assert!(!resets.can_reset(usable));
    }

    #[test]
    fn attempts_that_dont_decode_block() {
        let read = |attempt: &str| {
            let json = format!(r#"{{"schema_version": 1, "attempt": {attempt}}}"#);
            Resets::from_json(&Value::parse(&json).unwrap()).unwrap()
        };
        assert_eq!(read("null").attempt, None);
        assert!(read("null").can_start());
        for bad in [r#""a1""#, "5", "[]", "{}", r#"{"id": ""}"#] {
            let resets = read(bad);
            assert_eq!(resets.attempt, Some(Attempt::default()), "{bad}");
            assert!(!resets.can_start(), "{bad}");
        }
        let missing = Resets::from_json(&Value::parse(r#"{"schema_version": 1}"#).unwrap());
        assert_eq!(missing.unwrap().attempt, None);
        // A good attempt with odd fields: unknown state, bad time.
        let odd = read(r#"{"id": "a", "state": "haggling", "at": -5}"#).attempt.unwrap();
        assert_eq!((odd.state, odd.at), (AttemptState::Unknown, 0));
        let fraction = read(r#"{"id": "a", "state": "reset", "at": 1.5}"#).attempt.unwrap();
        assert_eq!((fraction.state, fraction.at), (AttemptState::Reset, 0));
    }

    #[test]
    fn offers_default_to_the_cautious_side() {
        let offer = Offer::from_json(&Value::parse(r#"{"id": "o"}"#).unwrap()).unwrap();
        assert_eq!(offer.kind, OfferKind::Spend);
        assert!(!offer.usable_now);
        assert_eq!((offer.left, offer.clears), (None, None));
    }

    #[test]
    fn requests() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(Request::parse(REFRESH, &[]), Some(Ok(Request::Refresh { source: None })));
        let reset = Request::Reset {
            source: "codex:me".into(),
            offer: "next".into(),
            attempt: "a2".into(),
            revision: 7,
        };
        let (method, call) = reset.to_call();
        assert_eq!(Request::parse(method, &call), Some(Ok(reset)));
        let refresh = Request::Refresh { source: Some("s".into()) };
        let (method, call) = refresh.to_call();
        assert_eq!(Request::parse(method, &call), Some(Ok(refresh)));
        assert!(matches!(Request::parse(RESET, &args(&["s", "o", "a"])), Some(Err(_))));
        assert!(matches!(Request::parse(RESET, &args(&["s", "o", "a", "x"])), Some(Err(_))));
        assert!(matches!(Request::parse(RESET, &args(&["s", "", "a", "1"])), Some(Err(_))));
        assert_eq!(Request::parse("import.list", &[]), None);
    }

    #[test]
    fn tightest_windows() {
        let codex = codex();
        assert_eq!(codex.tightest().map(|b| b.id.as_str()), Some("codex.primary"));
        let mut other = Source::new("codex:you", "codex", "cliproxyapi");
        other.groups = vec![Group {
            buckets: vec![Bucket {
                id: "w".into(),
                remaining: 0.2,
                resets_at: Some(4_000),
                ..Bucket::default()
            }],
            ..Group::default()
        }];
        let claude = Source { provider: "claude".into(), ..other.clone() };
        // Equal shares: the one that refills first.
        let sources = [codex.clone(), other, claude];
        let (source, bucket) = tightest(&sources, "codex").unwrap();
        assert_eq!((source.id.as_str(), bucket.id.as_str()), ("codex:you", "w"));
        assert!(tightest(&sources, "antigravity").is_none());
        assert!(!codex.is_credit_only());
        assert!(Source { groups: vec![], ..codex }.is_credit_only());
    }

    #[test]
    fn windows_pass() {
        let bucket = Bucket { resets_at: Some(100), ..Bucket::default() };
        assert!(!bucket.window_passed(Some(50), 99));
        assert!(bucket.window_passed(Some(50), 100));
        // Read after the reset: the reading already shows the new window.
        assert!(!bucket.window_passed(Some(100), 200));
        assert!(!bucket.window_passed(None, 200));
        assert!(!Bucket::default().window_passed(Some(50), 200));
    }

    #[test]
    fn writes_times_and_shares() {
        let now = 1_000_000;
        assert_eq!(countdown(now, now), None);
        assert_eq!(countdown(now - 5, now), None);
        assert_eq!(countdown(now + 1, now).as_deref(), Some("1 min"));
        assert_eq!(countdown(now + 2 * 3600 + 14 * 60, now).as_deref(), Some("2 h 14 min"));
        assert_eq!(countdown(now + 7200, now).as_deref(), Some("2 h"));
        assert_eq!(countdown(now + 6 * 86_400 + 20 * 3600, now).as_deref(), Some("6 d 20 h"));
        assert_eq!(countdown(now + 2 * 86_400, now).as_deref(), Some("2 d"));
        assert_eq!(age(now - 59, now), "just now");
        assert_eq!(age(now - 300, now), "5 min ago");
        assert_eq!(age(now + 10, now), "just now");
        assert_eq!(percent(0.18), "18%");
        assert_eq!(percent(0.004), "<1%");
        assert_eq!(percent(0.), "0%");
        assert_eq!(percent(1.), "100%");
        assert_eq!(percent(0.996), "99%");
        assert_eq!(percent(f64::NAN), "–");
        assert_eq!(percent(f64::INFINITY), "100%");
    }

    #[test]
    fn emitted_values() {
        let emitted = Emitted::decode("hal.codex", "codex:me", &codex().encode()).unwrap();
        assert_eq!(emitted.plugin, "hal.codex");
        assert_eq!(emitted.source, codex());
        assert!(Emitted::decode("hal.codex", "x", "{}").is_none());
        assert!(Emitted::decode("hal.codex", "other", &codex().encode()).is_none());
    }
}
