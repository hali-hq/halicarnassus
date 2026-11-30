//! What every allowance emitter does the same way: publishing its sources
//! with a [`Source::revision`] that counts up, keeping the last reading to
//! publish again at start-up, and owning reset attempts ([`Ledger`]).
//!
//! An emitter keeps one [`Emitter`]. Build each reading from the one
//! published before ([`Emitter::current`]), so refreshing and errors keep
//! the last bars, and hand it to [`Emitter::publish`]. A reset goes:
//!
//! 1. `call` gets `allowance.reset`: [`authorize_reset`], then
//!    [`Emitter::begin`] saves the attempt as [`AttemptState::Pending`]
//!    and asks the host to put it on disk. Nothing is sent yet.
//! 2. Once it's synced to disk (`host::kv_commit`), the host sends the
//!    action [`Emitter::saved`] recognises; it hands back the attempt to
//!    send, with the exact request saved for it. If the save failed, it
//!    records the attempt as not carried out and hands back nothing.
//!    Workers can't commit: an emitter does this from its plugin.
//! 3. Send it, then [`Emitter::settle`] with the outcome, then refresh.
//!
//! Something the emitter does after a spend (a proxy clearing its
//! cooldown) is a follow-up ([`Emitter::follow_up`]): recorded apart from
//! the spend, so retrying it never sends the spend again.
//!
//! At start-up ([`Emitter::load`]) a `Pending` attempt becomes
//! [`AttemptState::Unknown`]: it may have been sent. Sending again with its
//! id ("Check again") resends the request saved for it, to the same
//! account, and a full reading taken after it that shows the credit spent
//! or the window refilled settles it ([`Ledger::observe`]).
//!
//! An [`OfferKind::External`](super::OfferKind::External) offer has no
//! attempt: the emitter opens the provider's screen and the ledger refuses
//! it.

use std::collections::{BTreeMap, BTreeSet};

use super::{Attempt, AttemptState, Offer, OfferKind, RESET_CALLER, Source, State};
use crate::{
    json::{Persist, Value},
    persist, persist_enum,
};

/// Storage key of the sources last published, to publish again at start-up.
const SOURCES_KEY: &str = "allowance.sources";
/// Storage key of the [`Ledger`].
const LEDGER_KEY: &str = "allowance.attempts";
/// What the "it's on disk" event for an attempt starts with.
const SAVED: &str = "allowance-saved:";

/// Only [`RESET_CALLER`] may spend a reset, and only for the user: refuse
/// any other caller (a thread's `hal call`, another plugin), and calls that
/// `hal` input set off (`host::refuse_hal_input`).
pub fn authorize_reset(caller: &crate::Caller) -> Result<(), String> {
    if caller.thread.is_some() || caller.plugin.as_deref() != Some(RESET_CALLER) {
        return Err(format!("Only {RESET_CALLER} can spend a reset, once the user confirms it."));
    }
    if crate::host::refuse_hal_input("spend a reset credit") {
        return Err("A reset needs the user, not input from `hal`.".to_owned());
    }
    Ok(())
}

// ---- The ledger ------------------------------------------------------------------

/// One reset attempt as the emitter keeps it: enough to send it again
/// exactly as before.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// The [`Source::id`].
    pub source: String,
    /// The [`Offer::id`].
    pub offer: String,
    /// Its id, which is the provider's idempotency key.
    pub id: String,
    /// Who it was for, as the emitter tells accounts apart (an account id,
    /// an email, a config folder). Checked before sending it again.
    pub account: Option<String>,
    /// The exact request, as the emitter sends it.
    pub request: String,
    /// How it went.
    pub state: AttemptState,
    /// When it last changed, in Unix seconds.
    pub at: u64,
    /// More about how it went.
    pub message: Option<String>,
    /// The offer's uses left when it started, to see in a later reading
    /// that one was spent.
    pub left_before: Option<u64>,
    /// What was left of each window ([`Bucket::id`](super::Bucket::id))
    /// when it started, to see in a later reading that one refilled.
    pub remaining_before: BTreeMap<String, f64>,
    /// A local step after the spend went through (a proxy clearing its
    /// cooldown), kept apart from it: its outcome never changes `state`.
    pub follow_up: FollowUp,
    /// More about the follow-up.
    pub follow_up_message: Option<String>,
}
persist!(Record {
    source,
    offer,
    id,
    account,
    request,
    state,
    at,
    message,
    left_before,
    remaining_before,
    follow_up,
    follow_up_message
});

/// Where a spend's follow-up stands ([`Record::follow_up`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FollowUp {
    /// None is due.
    #[default]
    NotDue,
    /// Under way.
    Pending,
    /// Done.
    Done,
    /// It failed, or the app stopped before it finished: it may be tried
    /// again, on its own.
    Failed,
}
persist_enum!(FollowUp { NotDue, Pending, Done, Failed });

impl Record {
    /// As readers see it.
    pub fn attempt(&self) -> Attempt {
        Attempt {
            offer: self.offer.clone(),
            id: self.id.clone(),
            state: self.state,
            at: self.at,
            message: self.message.clone(),
        }
    }
}

/// Whether [`Ledger::begin`] started an attempt or picked one up again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begun {
    /// A new attempt.
    New,
    /// "Check again": the unknown attempt with this id, to be sent again
    /// exactly as before.
    Again,
}

impl Begun {
    /// How an attempt ends that wasn't carried out (it couldn't be sent, or
    /// the provider refused it unread): a new one failed, nothing was spent;
    /// one sent again stays unknown, since the first send may have spent it.
    pub fn failed(self) -> AttemptState {
        match self {
            Begun::New => AttemptState::Failed,
            Begun::Again => AttemptState::Unknown,
        }
    }

    /// `state` as this attempt may record it: [`AttemptState::Failed`] for
    /// a resend is [`Begun::failed`]'s unknown.
    pub fn outcome(self, state: AttemptState) -> AttemptState {
        if state == AttemptState::Failed { self.failed() } else { state }
    }
}

/// The latest reset attempt of each source, saved in the plugin's storage
/// so that it outlives a restart. Pure: [`Emitter`] does the saving.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    records: BTreeMap<String, Record>,
    /// What was saved, when it can't be read: kept as it is (never saved
    /// over), and no attempt starts while it's there.
    unreadable: Option<String>,
}

impl Ledger {
    /// The saved ledger, as start-up finds it: an attempt that was still
    /// pending may have been sent, so it's unknown now. A ledger (or any
    /// attempt in it) that can't be read is kept aside, not dropped.
    pub fn restore(json: Option<&str>) -> Ledger {
        let Some(json) = json else { return Ledger::default() };
        let records = Value::parse(json).and_then(|v| {
            v.as_object()?
                .iter()
                .map(|(k, v)| Some((k.clone(), Record::from_json(v).filter(|r| !r.id.is_empty())?)))
                .collect::<Option<BTreeMap<_, _>>>()
        });
        let Some(mut records) = records else {
            return Ledger { records: BTreeMap::new(), unreadable: Some(json.to_owned()) };
        };
        for record in records.values_mut() {
            if record.state == AttemptState::Pending {
                record.state = AttemptState::Unknown;
                record.message =
                    Some("The app stopped before the answer came: check again.".to_owned());
            }
            if record.follow_up == FollowUp::Pending {
                record.follow_up = FollowUp::Failed;
                record.follow_up_message =
                    Some("The app stopped before it finished: try it again.".to_owned());
            }
        }
        Ledger { records, unreadable: None }
    }

    /// Its JSON, to save; `None` while what was saved can't be read, so it
    /// isn't saved over.
    pub fn encode(&self) -> Option<String> {
        self.unreadable.is_none().then(|| self.records.to_json().to_string())
    }

    /// What was saved couldn't be read.
    pub fn is_unreadable(&self) -> bool {
        self.unreadable.is_some()
    }

    /// The latest attempt for `source`.
    pub fn record(&self, source: &str) -> Option<&Record> {
        self.records.get(source)
    }

    /// Start an attempt on `source` (as the emitter publishes it now) with
    /// `offer`, as the user confirmed it at `revision`, for `account`, or
    /// pick up the unknown one with this `id` again. `request` builds the
    /// exact request for a new attempt. The attempt is `Pending` after
    /// this: save the ledger and wait until it's on disk before sending.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the request")]
    pub fn begin(
        &mut self,
        source: &Source,
        offer: &str,
        id: &str,
        revision: u64,
        account: Option<&str>,
        request: impl FnOnce(&Offer) -> String,
        now: u64,
    ) -> Result<Begun, String> {
        if self.unreadable.is_some() {
            return Err("The saved reset attempts can't be read, so whether one is under way \
                        isn't known."
                .to_owned());
        }
        if revision != source.revision {
            return Err("The allowance changed since you confirmed: look at it again.".to_owned());
        }
        if let Some(last) = self.records.get_mut(&source.id) {
            match last.state {
                AttemptState::Pending => {
                    return Err("A reset is already under way.".to_owned());
                }
                AttemptState::Unknown if last.id == id && last.offer == offer => {
                    if last.account.as_deref() != account {
                        return Err("This is another account now. Sign in to the one the reset \
                                    was for, or refresh to see whether it went through."
                            .to_owned());
                    }
                    last.state = AttemptState::Pending;
                    last.at = now;
                    last.message = None;
                    return Ok(Begun::Again);
                }
                AttemptState::Unknown => {
                    return Err("It isn't known whether the last reset went through: check \
                                again, or refresh."
                        .to_owned());
                }
                _ if last.id == id => {
                    return Err("That reset has finished: start a new one.".to_owned());
                }
                _ => {}
            }
        }
        let resets = source.resets.as_ref().ok_or("This allowance has nothing to reset with.")?;
        let found = resets.offers.iter().find(|o| o.id == offer).ok_or("There's no such offer.")?;
        if found.kind == OfferKind::External {
            return Err("That offer opens the provider's own screen: there's no attempt to \
                        track."
                .to_owned());
        }
        if !found.usable_now {
            return Err(found.why_not.clone().unwrap_or_else(|| "It can't be used now.".into()));
        }
        let record = Record {
            source: source.id.clone(),
            offer: offer.to_owned(),
            id: id.to_owned(),
            account: account.map(str::to_owned),
            request: request(found),
            state: AttemptState::Pending,
            at: now,
            message: None,
            left_before: found.left,
            remaining_before: source.buckets().map(|(_, b)| (b.id.clone(), b.remaining)).collect(),
            follow_up: FollowUp::NotDue,
            follow_up_message: None,
        };
        self.records.insert(source.id.clone(), record);
        Ok(Begun::New)
    }

    /// The pending attempt `id` on `source` came to `state`. False if
    /// that isn't the pending attempt there (a late answer).
    pub fn settle(
        &mut self,
        source: &str,
        id: &str,
        state: AttemptState,
        message: Option<String>,
        now: u64,
    ) -> bool {
        match self.records.get_mut(source) {
            Some(r) if r.id == id && r.state == AttemptState::Pending => {
                r.state = state;
                r.message = message;
                r.at = now;
                true
            }
            _ => false,
        }
    }

    /// The follow-up of attempt `id` on `source` came to `state`. Only a
    /// settled attempt has one, and it never changes how the attempt went.
    /// False if that isn't the latest attempt there, or it isn't settled.
    pub fn follow_up(
        &mut self,
        source: &str,
        id: &str,
        state: FollowUp,
        message: Option<String>,
    ) -> bool {
        match self.records.get_mut(source) {
            Some(r) if r.id == id && !r.state.is_open() => {
                r.follow_up = state;
                r.follow_up_message = message;
                true
            }
            _ => false,
        }
    }

    /// Settle an unknown attempt from a full reading of its source, for
    /// `account`, whose credits were read starting at `read_at` (after the
    /// attempt, or it says nothing about it): the offer has fewer uses left
    /// (or is gone) means it was spent; a window that wasn't full and is
    /// now means it refilled. True if that settled it.
    pub fn observe(
        &mut self,
        reading: &Source,
        account: Option<&str>,
        read_at: u64,
        now: u64,
    ) -> bool {
        let Some(r) = self.records.get_mut(&reading.id) else { return false };
        let fresh = reading.state == State::Ok && read_at > r.at;
        if r.state != AttemptState::Unknown || !fresh || r.account.as_deref() != account {
            return false;
        }
        let offer = reading.resets.as_ref().and_then(|x| x.offers.iter().find(|o| o.id == r.offer));
        let left_after = offer.and_then(|o| o.left);
        // A credit of its own (not "the next one") that's gone was spent.
        let spent = match (r.left_before, left_after) {
            (Some(before), Some(after)) => after < before,
            _ => offer.is_none() && r.left_before == Some(1),
        };
        let refilled = reading.buckets().any(|(_, b)| {
            r.remaining_before
                .get(&b.id)
                .is_some_and(|before| *before < FULL && b.remaining >= FULL)
        });
        let (state, message) = if spent {
            (AttemptState::Reset, "A later reading shows the credit spent.")
        } else if refilled && r.left_before.is_some() && left_after == r.left_before {
            (AttemptState::NothingToReset, "The window refilled by itself; no credit was spent.")
        } else if refilled {
            (AttemptState::Reset, "A later reading shows the windows refilled.")
        } else {
            return false;
        };
        r.state = state;
        r.message = Some(message.to_owned());
        r.at = now;
        true
    }
}

/// A window this full counts as refilled.
const FULL: f64 = 0.999;

/// Set `new`'s revision from the one published before. `false`: nothing
/// changed, so there's nothing to publish. It counts up only when what a
/// reset is confirmed against changed (the account, the offers, the
/// attempt), so a confirm isn't refused because a window's share moved.
pub fn revise(before: Option<&Source>, new: &mut Source) -> bool {
    let Some(before) = before else {
        new.revision = 0;
        return true;
    };
    new.revision = before.revision;
    if before == new {
        return false;
    }
    if before.account != new.account || before.resets != new.resets {
        new.revision += 1;
    }
    true
}

// ---- Attempts in flight -------------------------------------------------------------

/// The [`Ledger`] and the attempts waiting to be on disk before they're
/// sent. Pure: [`Emitter`] saves it and arms the events.
#[derive(Clone, Debug, Default)]
pub struct Attempts {
    ledger: Ledger,
    /// The "it's on disk" token of each attempt waiting for it: its
    /// source, and whether it's new.
    saving: BTreeMap<String, (String, Begun)>,
}

impl Attempts {
    /// With the ledger saved before.
    pub fn new(ledger: Ledger) -> Attempts {
        Attempts { ledger, saving: BTreeMap::new() }
    }

    /// The ledger.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// [`Ledger::begin`], and the token of the event that says it's on
    /// disk. The token names the attempt and when it began, so a late one
    /// for another attempt (or from an earlier instance) releases nothing.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the request")]
    pub fn begin(
        &mut self,
        source: &Source,
        offer: &str,
        id: &str,
        revision: u64,
        account: Option<&str>,
        request: impl FnOnce(&Offer) -> String,
        now: u64,
    ) -> Result<(Begun, String), String> {
        let begun = self.ledger.begin(source, offer, id, revision, account, request, now)?;
        let token = format!("{SAVED}{}:{id}:{now}", source.id);
        self.saving.insert(token.clone(), (source.id.clone(), begun));
        Ok((begun, token))
    }

    /// The commit `token` was answered with `result` (`kv-commit-result`).
    pub fn saved(&mut self, token: &str, result: Option<Result<(), String>>) -> Saved {
        let Some((source, begun)) = self.saving.get(token).cloned() else {
            return Saved::NotOurs;
        };
        let record = self.ledger.record(&source).filter(|r| r.state == AttemptState::Pending);
        let Some(record) = record.cloned() else {
            // Settled meanwhile: nothing to send.
            self.saving.remove(token);
            return Saved::NotOurs;
        };
        match result {
            // Not answered (an earlier instance committed it): again.
            None => Saved::CommitAgain,
            Some(Ok(())) => {
                self.saving.remove(token);
                Saved::Send(record, begun)
            }
            Some(Err(why)) => {
                self.saving.remove(token);
                Saved::NotSaved(record, begun, why)
            }
        }
    }

    /// [`Ledger::settle`].
    pub fn settle(
        &mut self,
        source: &str,
        id: &str,
        state: AttemptState,
        message: Option<String>,
        now: u64,
    ) -> bool {
        self.ledger.settle(source, id, state, message, now)
    }

    /// [`Ledger::follow_up`].
    pub fn follow_up(
        &mut self,
        source: &str,
        id: &str,
        state: FollowUp,
        message: Option<String>,
    ) -> bool {
        self.ledger.follow_up(source, id, state, message)
    }

    /// [`Ledger::observe`].
    pub fn observe(
        &mut self,
        reading: &Source,
        account: Option<&str>,
        read_at: u64,
        now: u64,
    ) -> bool {
        self.ledger.observe(reading, account, read_at, now)
    }
}

/// What to do once a commit is answered ([`Attempts::saved`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Saved {
    /// Not an attempt waiting for its save (another action, a late one).
    NotOurs,
    /// On disk: send it.
    Send(Record, Begun),
    /// The commit isn't answered: commit again and wait.
    CommitAgain,
    /// It couldn't be saved (why): don't send it; it ends as
    /// [`Begun::failed`] says.
    NotSaved(Record, Begun, String),
}

// ---- The emitter ------------------------------------------------------------------

/// An emitter's sources and attempts, saved in its storage. See the module
/// docs for how to use it.
#[derive(Debug, Default)]
pub struct Emitter {
    /// What's published now, by source id.
    published: BTreeMap<String, Source>,
    /// Sources loaded from storage and not sent this run yet: the channel
    /// forgot them when the app or the plugin restarted, so the first
    /// [`Emitter::publish`] sends them even if nothing changed.
    unsent: BTreeSet<String>,
    attempts: Attempts,
}

impl Emitter {
    /// The sources and attempts saved before, without publishing anything
    /// (call [`Emitter::publish`] in `init` for each source you emit). A
    /// source saved while refreshing reads as idle.
    pub fn load() -> Emitter {
        let mut published: BTreeMap<String, Source> = crate::host::kv_get(SOURCES_KEY)
            .and_then(|json| Persist::from_json(&Value::parse(&json)?))
            .unwrap_or_default();
        for source in published.values_mut() {
            if source.state == State::Refreshing {
                source.state = if source.fetched_at.is_some() { State::Ok } else { State::Idle };
            }
        }
        let saved = crate::host::kv_get(LEDGER_KEY);
        let ledger = Ledger::restore(saved.as_deref());
        if ledger.is_unreadable() {
            crate::host::log("[allowance] the saved reset attempts can't be read; resets wait");
        }
        let unsent = published.keys().cloned().collect();
        let emitter = Emitter { published, unsent, attempts: Attempts::new(ledger) };
        if saved.is_some() {
            emitter.save_ledger();
        }
        emitter
    }

    /// Everything published now (or saved from last time, before the first
    /// [`Emitter::publish`]), by id: to see which sources are gone.
    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        self.published.values()
    }

    /// What's published for `id` now, to build the next reading from.
    pub fn current(&self, id: &str) -> Option<&Source> {
        self.published.get(id)
    }

    /// The ledger, for the latest attempt of a source.
    pub fn ledger(&self) -> &Ledger {
        self.attempts.ledger()
    }

    /// Publish `source` under [`CHANNEL`](super::CHANNEL), with its latest
    /// attempt. Its revision is set here; nothing is published if nothing
    /// changed. `account` tells accounts apart as in [`Ledger::begin`].
    /// `read_at`: when the read that gave its offers began, if this is a
    /// full reading; then it may settle an unknown attempt
    /// ([`Ledger::observe`]). `None` for anything less (a partial update, a
    /// stub, a state change).
    pub fn publish(&mut self, mut source: Source, account: Option<&str>, read_at: Option<u64>) {
        if let Some(read_at) = read_at
            && self.attempts.observe(&source, account, read_at, crate::host::now())
        {
            self.save_ledger();
        }
        if let Some(record) = self.ledger().record(&source.id) {
            source.resets.get_or_insert_with(Default::default).attempt = Some(record.attempt());
        }
        let changed = revise(self.published.get(&source.id), &mut source);
        if !self.must_send(&source.id, changed) {
            return;
        }
        if let Err(err) = crate::channels::publish(super::CHANNEL, &source.id, &source.encode()) {
            crate::host::log(&format!("[allowance] publishing {}: {err}", source.id));
        }
        self.published.insert(source.id.clone(), source);
        self.save_sources();
    }

    /// Whether `id` goes to the channel: it `changed`, or it was loaded
    /// from storage and not sent this run.
    fn must_send(&mut self, id: &str, changed: bool) -> bool {
        self.unsent.remove(id) || changed
    }

    /// Stop publishing `id` (the provider was turned off). Its attempt stays.
    pub fn withdraw(&mut self, id: &str) {
        self.unsent.remove(id);
        if self.published.remove(id).is_some() {
            if let Err(err) = crate::channels::withdraw(super::CHANNEL, id) {
                crate::host::log(&format!("[allowance] withdrawing {id}: {err}"));
            }
            self.save_sources();
        }
    }

    /// Start (or pick up again) the attempt the user confirmed, as
    /// [`Ledger::begin`] does, and publish it as pending. Nothing may be
    /// sent until [`Emitter::saved`] hands it back.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the request")]
    pub fn begin(
        &mut self,
        source: &str,
        offer: &str,
        id: &str,
        revision: u64,
        account: Option<&str>,
        request: impl FnOnce(&Offer) -> String,
    ) -> Result<Begun, String> {
        let current = self.published.get(source).ok_or("There's no such allowance.")?.clone();
        let now = crate::host::now();
        let (begun, token) =
            self.attempts.begin(&current, offer, id, revision, account, request, now)?;
        self.save_then(&token);
        self.publish(current, account, None);
        Ok(begun)
    }

    /// Save the ledger, and have the host send `token` once it's on disk:
    /// the event [`Emitter::saved`] recognises.
    fn save_then(&self, token: &str) {
        self.save_ledger();
        crate::host::kv_commit(token);
    }

    /// If `event` says an attempt is on disk, the attempt to send now, and
    /// whether it's new. `None` for any other event, for an attempt that's
    /// no longer pending, while its commit is made again, and when the save
    /// failed: that attempt is settled here as [`Begun::failed`] says, with
    /// nothing sent. If it isn't carried out after all, settle it so too.
    pub fn saved(&mut self, event: &crate::UiEvent) -> Option<(Record, Begun)> {
        let crate::UiEvent::Action(token) = event else { return None };
        if !token.starts_with(SAVED) {
            return None;
        }
        match self.attempts.saved(token, crate::host::kv_commit_result(token)) {
            Saved::NotOurs => None,
            Saved::Send(record, begun) => Some((record, begun)),
            Saved::CommitAgain => {
                crate::host::kv_commit(token);
                None
            }
            Saved::NotSaved(record, begun, why) => {
                crate::host::log(&format!("[allowance] attempt {} not saved: {why}", record.id));
                self.settle(
                    &record.source,
                    &record.id,
                    begun.failed(),
                    Some(format!("It couldn't be saved, so it wasn't sent: {why}")),
                    record.account.as_deref(),
                );
                None
            }
        }
    }

    /// The pending attempt `id` on `source` came to `state`: save and
    /// publish it. Refresh the source afterwards.
    pub fn settle(
        &mut self,
        source: &str,
        id: &str,
        state: AttemptState,
        message: Option<String>,
        account: Option<&str>,
    ) {
        if !self.attempts.settle(source, id, state, message, crate::host::now()) {
            return;
        }
        self.save_ledger();
        if let Some(current) = self.published.get(source).cloned() {
            self.publish(current, account, None);
        }
    }

    /// The follow-up of the settled attempt `id` on `source` (a proxy
    /// clearing its cooldown after a spend) came to `state`: save and
    /// publish it. The spend itself stays as it was.
    pub fn follow_up(
        &mut self,
        source: &str,
        id: &str,
        state: FollowUp,
        message: Option<String>,
        account: Option<&str>,
    ) {
        if !self.attempts.follow_up(source, id, state, message) {
            return;
        }
        self.save_ledger();
        if let Some(current) = self.published.get(source).cloned() {
            self.publish(current, account, None);
        }
    }

    fn save_ledger(&self) {
        if let Some(json) = self.ledger().encode() {
            crate::host::kv_set(LEDGER_KEY, Some(&json));
        }
    }

    fn save_sources(&self) {
        crate::host::kv_set(SOURCES_KEY, Some(&self.published.to_json().to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allowance::{Bucket, Group, Resets};

    /// A Codex-like source with 3 reset credits and a spent 5-hour window.
    fn source(left: Option<u64>, remaining: f64, fetched_at: u64) -> Source {
        Source {
            id: "codex".into(),
            provider: "codex".into(),
            revision: 4,
            fetched_at: Some(fetched_at),
            state: State::Ok,
            groups: vec![Group {
                id: "codex".into(),
                buckets: vec![Bucket {
                    id: "codex.primary".into(),
                    remaining,
                    ..Bucket::default()
                }],
                ..Group::default()
            }],
            resets: Some(Resets {
                offers: vec![Offer {
                    id: "next".into(),
                    left,
                    usable_now: left != Some(0),
                    ..Offer::default()
                }],
                ..Resets::default()
            }),
            ..Source::default()
        }
    }

    fn begin(ledger: &mut Ledger, s: &Source, id: &str, account: &str) -> Result<Begun, String> {
        ledger.begin(s, "next", id, s.revision, Some(account), |o| format!("consume {}", o.id), 100)
    }

    #[test]
    fn an_attempt_goes_pending_then_to_its_outcome() {
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        assert_eq!(begin(&mut ledger, &s, "k1", "acct"), Ok(Begun::New));
        let r = ledger.record("codex").unwrap();
        assert_eq!((r.state, r.request.as_str()), (AttemptState::Pending, "consume next"));
        assert_eq!(r.left_before, Some(3));
        // One at a time, whatever the id.
        assert!(begin(&mut ledger, &s, "k2", "acct").is_err());
        assert!(begin(&mut ledger, &s, "k1", "acct").is_err());
        // A late answer for another attempt changes nothing.
        assert!(!ledger.settle("codex", "k0", AttemptState::Reset, None, 120));
        assert!(ledger.settle("codex", "k1", AttemptState::NoCredit, None, 120));
        assert_eq!(ledger.record("codex").unwrap().attempt().state, AttemptState::NoCredit);
        // Settled: a new attempt may start, but not under the old id.
        assert!(begin(&mut ledger, &s, "k1", "acct").is_err());
        assert_eq!(begin(&mut ledger, &s, "k2", "acct"), Ok(Begun::New));
    }

    #[test]
    fn a_confirm_against_an_older_reading_or_an_unusable_offer_is_refused() {
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        let stale = ledger.begin(&s, "next", "k1", 3, None, |_| String::new(), 100);
        assert!(stale.unwrap_err().contains("changed"));
        let none = source(Some(0), 0.0, 50);
        assert!(begin(&mut ledger, &none, "k1", "acct").is_err());
        let other = ledger.begin(&s, "other", "k1", 4, None, |_| String::new(), 100);
        assert!(other.is_err());
        assert_eq!(ledger, Ledger::default(), "nothing was started");
    }

    #[test]
    fn a_restart_makes_pending_unknown_and_check_again_reuses_the_request() {
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        begin(&mut ledger, &s, "k1", "acct").unwrap();
        let mut ledger = Ledger::restore(ledger.encode().as_deref());
        let r = ledger.record("codex").unwrap().clone();
        assert_eq!(r.state, AttemptState::Unknown);
        assert!(AttemptState::Unknown.is_open());
        // No new attempt while it's unknown, nor another account's retry.
        assert!(begin(&mut ledger, &s, "k2", "acct").is_err());
        assert!(begin(&mut ledger, &s, "k1", "someone-else").unwrap_err().contains("account"));
        // Check again: the same id, the same saved request.
        let again =
            ledger.begin(&s, "next", "k1", s.revision, Some("acct"), |_| unreachable!(), 200);
        assert_eq!(again, Ok(Begun::Again));
        let r2 = ledger.record("codex").unwrap();
        assert_eq!((r2.state, &r2.request, r2.at), (AttemptState::Pending, &r.request, 200));
        // The answer to it settles it.
        assert!(ledger.settle("codex", "k1", AttemptState::Reset, None, 210));
        // Settled attempts survive a restart as they are.
        let restored = Ledger::restore(ledger.encode().as_deref());
        assert_eq!(restored.record("codex").unwrap().state, AttemptState::Reset);
    }

    #[test]
    fn a_fresh_reading_settles_an_unknown_attempt() {
        let unknown = |left| {
            let mut ledger = Ledger::default();
            begin(&mut ledger, &source(left, 0.2, 50), "k1", "acct").unwrap();
            Ledger::restore(ledger.encode().as_deref())
        };
        let state = |l: &Ledger| l.record("codex").unwrap().state;

        // Older than the attempt, another account's, or showing no change: still unknown.
        let mut ledger = unknown(Some(3));
        assert!(!ledger.observe(&source(Some(2), 1.0, 90), Some("acct"), 90, 300));
        assert!(!ledger.observe(&source(Some(2), 1.0, 150), Some("other"), 150, 300));
        assert!(!ledger.observe(&source(Some(3), 0.2, 150), Some("acct"), 150, 300));
        let mut failed = source(Some(2), 1.0, 150);
        failed.state = State::Error("offline".into());
        assert!(!ledger.observe(&failed, Some("acct"), 150, 300));
        assert_eq!(state(&ledger), AttemptState::Unknown);

        // One credit fewer: it went through.
        assert!(ledger.observe(&source(Some(2), 1.0, 150), Some("acct"), 150, 300));
        assert_eq!(state(&ledger), AttemptState::Reset);

        // Refilled with the credits untouched: nothing was spent.
        let mut ledger = unknown(Some(3));
        assert!(ledger.observe(&source(Some(3), 1.0, 150), Some("acct"), 150, 300));
        assert_eq!(state(&ledger), AttemptState::NothingToReset);

        // Refilled, and nobody counts credits: the windows were reset.
        let mut ledger = unknown(None);
        assert!(ledger.observe(&source(None, 1.0, 150), Some("acct"), 150, 300));
        assert_eq!(state(&ledger), AttemptState::Reset);
    }

    #[test]
    fn revisions_count_up_only_when_something_changed() {
        let mut first = source(Some(3), 0.5, 50);
        assert!(revise(None, &mut first));
        assert_eq!(first.revision, 0);
        let mut same = source(Some(3), 0.5, 50);
        assert!(!revise(Some(&first), &mut same));
        assert_eq!(same.revision, 0);
        let mut changed = source(Some(2), 0.5, 50);
        assert!(revise(Some(&first), &mut changed));
        assert_eq!(changed.revision, 1);
        // A window's share or the time moving is published, but a confirm
        // made before it still holds.
        let mut moved = source(Some(2), 0.1, 80);
        assert!(revise(Some(&changed), &mut moved));
        assert_eq!(moved.revision, 1);
        let mut other = moved.clone();
        other.account = Some("someone".into());
        assert!(revise(Some(&moved), &mut other));
        assert_eq!(other.revision, 2);
    }

    #[test]
    fn a_reading_older_than_the_attempt_settles_nothing() {
        let mut ledger = Ledger::default();
        begin(&mut ledger, &source(Some(3), 0.2, 50), "k1", "acct").unwrap();
        let mut ledger = Ledger::restore(ledger.encode().as_deref());
        // A session's update moved the window, but the credit count it
        // carries was read before the attempt (at 90): not a reading of it.
        let partial = source(Some(3), 1.0, 300);
        assert!(!ledger.observe(&partial, Some("acct"), 90, 300));
        assert!(!ledger.observe(&partial, Some("acct"), 100, 300), "the same second");
        assert_eq!(ledger.record("codex").unwrap().state, AttemptState::Unknown);
        // Credits read after it, one fewer: spent.
        assert!(ledger.observe(&source(Some(2), 1.0, 300), Some("acct"), 101, 300));
        assert_eq!(ledger.record("codex").unwrap().state, AttemptState::Reset);
    }

    #[test]
    fn a_failed_resend_stays_unknown() {
        assert_eq!(Begun::New.outcome(AttemptState::Failed), AttemptState::Failed);
        assert_eq!(Begun::Again.outcome(AttemptState::Failed), AttemptState::Unknown);
        assert_eq!(Begun::Again.outcome(AttemptState::Reset), AttemptState::Reset);
        // Recorded so, a new attempt still can't start.
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        begin(&mut ledger, &s, "k1", "acct").unwrap();
        let mut ledger = Ledger::restore(ledger.encode().as_deref());
        assert_eq!(begin(&mut ledger, &s, "k1", "acct"), Ok(Begun::Again));
        let state = Begun::Again.outcome(AttemptState::Failed);
        assert!(ledger.settle("codex", "k1", state, Some("bad params".into()), 120));
        assert!(begin(&mut ledger, &s, "k2", "acct").is_err());
    }

    #[test]
    fn an_unreadable_ledger_is_kept_and_holds_resets_back() {
        let s = source(Some(3), 0.0, 50);
        for saved in ["not json", r#"{"codex": 5}"#, r#"{"codex": {"state": "pending"}}"#] {
            let mut ledger = Ledger::restore(Some(saved));
            assert!(ledger.is_unreadable(), "{saved}");
            assert_eq!(ledger.encode(), None, "not saved over");
            assert!(begin(&mut ledger, &s, "k1", "acct").unwrap_err().contains("can't be read"));
        }
        assert!(!Ledger::restore(Some("{}")).is_unreadable());
        assert!(!Ledger::restore(None).is_unreadable());
    }

    #[test]
    fn external_offers_have_no_attempt() {
        let mut s = source(Some(3), 0.0, 50);
        s.resets.as_mut().unwrap().offers[0].kind = OfferKind::External;
        let mut ledger = Ledger::default();
        assert!(begin(&mut ledger, &s, "k1", "acct").is_err());
        assert_eq!(ledger.record("codex"), None);
    }

    #[test]
    fn an_attempt_is_sent_only_when_its_own_save_is_done() {
        let s = source(Some(3), 0.0, 50);
        let mut attempts = Attempts::default();
        let request = |o: &Offer| format!("consume {}", o.id);
        let (begun, token) =
            attempts.begin(&s, "next", "k1", 4, Some("acct"), request, 100).unwrap();
        assert_eq!(begun, Begun::New);
        let ok = || Some(Ok(()));
        // Not before its own event: another token (an earlier instance's,
        // numbered as this one's would have been) releases nothing.
        assert_eq!(attempts.saved("allowance-saved:1", ok()), Saved::NotOurs);
        assert_eq!(attempts.saved("allowance-saved:codex:k1:99", ok()), Saved::NotOurs);
        // Not answered (a reload in between): commit again, still held.
        assert_eq!(attempts.saved(&token, None), Saved::CommitAgain);
        let Saved::Send(record, begun) = attempts.saved(&token, ok()) else { panic!() };
        assert_eq!(
            (record.id.as_str(), record.state, begun),
            ("k1", AttemptState::Pending, Begun::New)
        );
        assert_eq!(record.request, "consume next");
        // Once only.
        assert_eq!(attempts.saved(&token, ok()), Saved::NotOurs);
        assert!(attempts.settle("codex", "k1", AttemptState::NoCredit, None, 110));
        assert_eq!(attempts.ledger().record("codex").unwrap().state, AttemptState::NoCredit);
        // A second attempt has its own token; the first's is spent.
        let (_, second) = attempts.begin(&s, "next", "k2", 4, Some("acct"), request, 120).unwrap();
        assert_ne!(second, token);
        assert_eq!(attempts.saved(&token, ok()), Saved::NotOurs);
        // Settled before its save was done (refused on the way): not sent.
        assert!(attempts.settle("codex", "k2", AttemptState::Failed, None, 121));
        assert_eq!(attempts.saved(&second, ok()), Saved::NotOurs);
    }

    #[test]
    fn an_attempt_that_couldnt_be_saved_isnt_sent() {
        let s = source(Some(3), 0.0, 50);
        let mut attempts = Attempts::default();
        let (_, token) =
            attempts.begin(&s, "next", "k1", 4, Some("acct"), |o| o.id.clone(), 100).unwrap();
        let Saved::NotSaved(record, begun, why) =
            attempts.saved(&token, Some(Err("disk full".into())))
        else {
            panic!()
        };
        assert_eq!((record.id.as_str(), begun, why.as_str()), ("k1", Begun::New, "disk full"));
        // Recorded as not carried out: nothing spent, a new one may start.
        assert!(attempts.settle("codex", "k1", begun.failed(), None, 101));
        assert_eq!(attempts.ledger().record("codex").unwrap().state, AttemptState::Failed);
        assert_eq!(attempts.saved(&token, Some(Ok(()))), Saved::NotOurs, "and never sent later");
    }

    #[test]
    fn only_the_usage_pane_may_reset() {
        let caller = |plugin: Option<&str>, thread: Option<&str>| crate::Caller {
            plugin: plugin.map(str::to_owned),
            thread: thread.map(str::to_owned),
            cwd: String::new(),
        };
        // Refused before asking the host anything.
        for c in [
            caller(None, None),
            caller(Some("hal.codex"), None),
            caller(Some("me.usage"), None),
            caller(None, Some("thread-1")),
            caller(Some(RESET_CALLER), Some("thread-1")),
        ] {
            assert!(authorize_reset(&c).unwrap_err().contains(RESET_CALLER));
        }
    }

    #[test]
    fn a_follow_up_is_kept_apart_from_the_spend() {
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        begin(&mut ledger, &s, "k1", "acct").unwrap();
        // Not while the spend is pending, nor for another attempt.
        assert!(!ledger.follow_up("codex", "k1", FollowUp::Pending, None));
        assert!(ledger.settle("codex", "k1", AttemptState::Reset, None, 120));
        assert!(!ledger.follow_up("codex", "k0", FollowUp::Pending, None));
        assert!(ledger.follow_up("codex", "k1", FollowUp::Pending, None));
        assert!(ledger.follow_up("codex", "k1", FollowUp::Failed, Some("no".into())));
        let r = ledger.record("codex").unwrap();
        assert_eq!((r.state, r.follow_up), (AttemptState::Reset, FollowUp::Failed));
        // Trying it again never reopens the spend.
        assert!(ledger.follow_up("codex", "k1", FollowUp::Done, None));
        assert_eq!(ledger.record("codex").unwrap().state, AttemptState::Reset);
        assert!(begin(&mut ledger, &s, "k1", "acct").is_err(), "the spend's id stays used");
    }

    #[test]
    fn a_follow_up_cut_off_by_a_restart_can_be_tried_again() {
        let mut ledger = Ledger::default();
        let s = source(Some(3), 0.0, 50);
        begin(&mut ledger, &s, "k1", "acct").unwrap();
        ledger.settle("codex", "k1", AttemptState::Reset, None, 120);
        ledger.follow_up("codex", "k1", FollowUp::Pending, None);
        let restored = Ledger::restore(ledger.encode().as_deref());
        let r = restored.record("codex").unwrap();
        assert_eq!((r.state, r.follow_up), (AttemptState::Reset, FollowUp::Failed));
        assert!(r.follow_up_message.is_some());
        // A ledger saved before follow-ups existed reads as none due.
        let old = r#"{"codex": {"source": "codex", "offer": "next", "id": "k1", "state": "reset", "at": 5}}"#;
        let r = Ledger::restore(Some(old)).record("codex").cloned().unwrap();
        assert_eq!(r.follow_up, FollowUp::NotDue);
    }

    #[test]
    fn sources_loaded_from_storage_are_sent_once_even_unchanged() {
        let mut emitter = Emitter {
            published: BTreeMap::from([("codex".to_owned(), source(Some(3), 0.0, 50))]),
            unsent: BTreeSet::from(["codex".to_owned()]),
            attempts: Attempts::default(),
        };
        assert!(emitter.must_send("codex", false), "the channel forgot it");
        assert!(!emitter.must_send("codex", false), "sent once is enough");
        assert!(emitter.must_send("codex", true));
        assert!(emitter.must_send("new", true));
    }
}
