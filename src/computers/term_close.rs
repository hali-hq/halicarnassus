//! Closing a paired computer's terminal from this device (stage 2 of
//! `docs/design/desktop-remote-terminals.md`, "On A"): when the user closes
//! the last pane showing B's terminal, B is asked to end its shell, and
//! does unless something there still needs it.
//!
//! - **Holds.** B gives this device a hold (a generation) with each attach
//!   of the terminal's own pane; only the reply to the newest attach of a
//!   terminal counts ([`hold`]). A close spends it.
//! - **An intent** ([`closed`]) is recorded when the trusted layout reports
//!   the user's close (`plugins::layout_close`) of a terminal this device
//!   holds and whose shell hasn't exited. It settles for [`SETTLE`]: the
//!   same layout instance must still be shown, and the layout must say it
//!   no longer has the terminal anywhere (`registry::query_layout`), then
//!   and after every completed layout call meanwhile. Anything else drops
//!   it, and the shell parks.
//! - **Sending.** `TerminalClose` goes on the connection the pane's
//!   unmounts went on; with no answer it goes again every [`RETRY`], for up
//!   to [`GIVE_UP`] from the close. Once the terminal reappears, the
//!   pairing or the layout instance changes, only `TerminalCloseStatus` is
//!   asked: it never decides.
//! - **The answer** is final, and shown as a toast when the shell keeps
//!   running or the outcome isn't known ([`Closes::answered`]).
//!
//! Nothing here is saved: a restart forgets every close under way, and B's
//! terminal list says what became of it.

use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    ops::Add,
    time::Duration,
};

use gpui::{App, Global};
use hal_remote_proto::{
    Feature, ReplyResult, Request, Response,
    term::{CloseOutcome, RetainedWhy, errors},
};

use super::panels;
use crate::plugins::{
    layout_close::{self, Membership, TermId},
    notifications, registry,
    runtime::t,
};

/// How long a close settles before it's sent: the local terminals' reap
/// wait.
pub const SETTLE: Duration = Duration::from_millis(1500);
/// How often a close with no answer goes again, or its status is asked.
pub const RETRY: Duration = Duration::from_secs(2);
/// How long a close is tried for, from when the user closed.
pub const GIVE_UP: Duration = Duration::from_secs(10 * 60);
/// The most closes under way for one computer, recovering ones included.
pub const MAX_PER_COMPUTER: usize = 64;

/// A moment on a clock that keeps counting while the computer sleeps:
/// `Time` on macOS stops then, and a close mustn't go an hour after the
/// lid closed because ten awake minutes haven't passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time(Duration);

impl Time {
    /// Now, counting sleep.
    pub fn now() -> Time {
        #[cfg(target_os = "macos")]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        #[cfg(not(target_os = "macos"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid, writable timespec for the call, and
        // the clock id is one this platform defines.
        let ok = unsafe { libc::clock_gettime(CLOCK, &mut ts) } == 0;
        if !ok {
            // Never seen: a clock that can't be read stands still, so
            // nothing is sent late (the Time-timed ticks still run).
            return Time(Duration::ZERO);
        }
        let secs = u64::try_from(ts.tv_sec).unwrap_or_default();
        let nanos = u32::try_from(ts.tv_nsec).unwrap_or_default();
        Time(Duration::new(secs, nanos))
    }

    /// How long since `earlier`; zero if it's later.
    pub fn duration_since(self, earlier: Time) -> Duration {
        self.0.saturating_sub(earlier.0)
    }
}

impl Add<Duration> for Time {
    type Output = Time;

    fn add(self, d: Duration) -> Time {
        Time(self.0 + d)
    }
}

/// Where a close is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Waiting out [`SETTLE`].
    Settling,
    /// Settled, not sent yet (the computer is unreachable, or an earlier
    /// close of the same hold is being recovered).
    Unsent,
    /// Sent; no answer yet.
    Sent,
    /// Invalidated after it was sent: only its status is asked.
    Recovering,
}

impl Stage {
    /// Still deciding: invalidated by a reappearance.
    fn deciding(self) -> bool {
        matches!(self, Stage::Settling | Stage::Unsent | Stage::Sent)
    }
}

/// One close under way.
#[derive(Clone, Debug)]
pub struct Intent {
    /// 128 random bits, in hex: the same on every resend.
    pub close: String,
    pub id: TermId,
    /// The pairing with its computer when the user closed
    /// ([`Closes::pairings`]).
    pub pairing: u64,
    /// B's run then.
    pub boot: String,
    /// The hold it spends.
    pub generation: u64,
    /// The layout instance it was closed in.
    pub serial: u64,
    pub at: Time,
    pub stage: Stage,
    /// When it (or its status query) last went.
    pub sent_at: Option<Time>,
}

/// What a terminal's newest attach gave this device: the authority a close
/// spends, bound to the pairing and B's run it came in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub generation: u64,
    pub pairing: u64,
    pub boot: String,
}

impl Intent {
    /// Whether `hold` is the authority this close spends.
    fn spends(&self, hold: &Hold) -> bool {
        self.generation == hold.generation && self.pairing == hold.pairing && self.boot == hold.boot
    }

    /// Whether `other` spends the same authority.
    fn same_hold(&self, other: &Intent) -> bool {
        self.id == other.id
            && self.generation == other.generation
            && self.pairing == other.pairing
            && self.boot == other.boot
    }
}

/// What this device knows of closing its paired computers' terminals.
#[derive(Debug, Default)]
pub struct Closes {
    /// The hold each terminal's newest attach gave, by (server, process).
    holds: HashMap<(String, String), Hold>,
    /// Counts each computer's pairings: a close made under one is never
    /// decided under another.
    pairings: HashMap<String, u64>,
    /// Each computer's run, as last said.
    boots: HashMap<String, String>,
    intents: Vec<Intent>,
    /// When the earliest armed tick fires ([`Closes::next_tick`]).
    armed: Option<Time>,
}

impl Global for Closes {}

thread_local! {
    /// [`check`] is running: what it sets off doesn't run it again.
    static CHECKING: Cell<bool> = const { Cell::new(false) };
}

/// A toast's words, by what happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    StillOpenElsewhere,
    StillHeld,
    StillUnsure,
    CouldntClose,
    Unconfirmed,
    Unreachable,
    TooMany,
}

impl Said {
    /// The sentence, naming computer `name`.
    pub fn words(self, name: &str) -> String {
        match self {
            Said::StillOpenElsewhere => format!("Still running on {name}: it's open elsewhere."),
            Said::StillHeld => format!("Still running on {name}: another device hasn't closed it."),
            Said::StillUnsure => {
                format!("Still running on {name}: it couldn't be closed just now.")
            }
            Said::CouldntClose => {
                format!("Couldn't close the terminal on {name}: it keeps running there.")
            }
            Said::Unconfirmed => format!("Couldn't confirm whether the terminal on {name} closed."),
            Said::Unreachable => {
                format!("Couldn't reach {name} to close its terminal: it keeps running there.")
            }
            Said::TooMany => format!(
                "Couldn't close the terminal on {name}: too many closes are waiting. It keeps \
                 running there."
            ),
        }
    }
}

/// What the answer to a close leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It ended (or ended with B's earlier run): the layout forgets it.
    Closed,
    /// A toast; the shell keeps running.
    Say(Said),
    /// "Couldn't close…", unless the layout shows the terminal again.
    UnlessShown,
    /// No decision yet (a status query refused for its rate): the close
    /// stays, and its status is asked again.
    Again,
}

/// What `result`, the answer to a close (`status`: to a status query),
/// leads to, and whether it spends the hold.
pub fn outcome_of(result: &ReplyResult, status: bool) -> (Outcome, bool) {
    match result {
        ReplyResult::Ok(Response::TerminalClosed { outcome, why }) => {
            let outcome = match outcome {
                CloseOutcome::Closed => Outcome::Closed,
                CloseOutcome::Retained => Outcome::Say(match why {
                    Some(RetainedWhy::Shown) => Said::StillOpenElsewhere,
                    Some(RetainedWhy::Held) => Said::StillHeld,
                    _ => Said::StillUnsure,
                }),
                CloseOutcome::NotOffered | CloseOutcome::Stale => Outcome::UnlessShown,
                CloseOutcome::Unknown => Outcome::Say(Said::Unconfirmed),
            };
            (outcome, true)
        }
        ReplyResult::Ok(_) => (Outcome::Say(Said::Unconfirmed), false),
        ReplyResult::Error(reason) => match reason.as_str() {
            // B's run isn't the one closed in: the shell ended with it. A
            // status query names no run, so it can't be told that: what
            // it says is unconfirmed.
            errors::RESTARTED if !status => (Outcome::Closed, true),
            // A status query only asks: refused for its rate, it's asked
            // again later.
            errors::RATE if status => (Outcome::Again, false),
            errors::STALE | errors::RATE => (Outcome::UnlessShown, false),
            _ => (Outcome::Say(Said::Unconfirmed), false),
        },
    }
}

impl Closes {
    /// The pairing `server` is in now.
    fn pairing(&self, server: &str) -> u64 {
        self.pairings.get(server).copied().unwrap_or_default()
    }

    /// The reply to the newest attach of `process` on `server`: its hold,
    /// in B's run `boot`; none (or no known run) forgets the cached one.
    /// A close not sent yet whose hold went or changed goes too: it never
    /// spends what this device no longer holds.
    pub fn hold(&mut self, server: &str, process: &str, hold: Option<u64>, boot: Option<&str>) {
        let key = (server.to_owned(), process.to_owned());
        let pairing = self.pairing(server);
        let new = hold.zip(boot).map(|(generation, boot)| Hold {
            generation,
            pairing,
            boot: boot.to_owned(),
        });
        // A sent one may have reached the computer: it asks its status.
        self.intents.retain_mut(|i| {
            if i.id.server != server
                || i.id.process != process
                || new.as_ref().is_some_and(|h| i.spends(h))
            {
                return true;
            }
            if i.stage == Stage::Sent {
                i.stage = Stage::Recovering;
                i.sent_at = None;
            }
            i.stage == Stage::Recovering
        });
        match new {
            Some(hold) => self.holds.insert(key, hold),
            None => self.holds.remove(&key),
        };
    }

    /// Record a close of `id` under layout instance `serial`, if this
    /// device may ask for one: it holds the terminal, its computer may
    /// close terminals, and B's run is known. Returns whether it recorded
    /// one (or joined one), or what to tell the user.
    pub fn record(
        &mut self,
        id: TermId,
        serial: u64,
        access: &panels::TermAccess,
        exited: bool,
        now: Time,
    ) -> Result<bool, Said> {
        let key = (id.server.clone(), id.process.clone());
        let Some(hold) = self.holds.get(&key).cloned() else { return Ok(false) };
        if exited || !access.close {
            return Ok(false);
        }
        // Only under the pairing and in B's run the hold came in, both
        // known now: anything else is no proof the hold still means this
        // shell.
        if hold.pairing != self.pairing(&id.server) || access.boot.as_ref() != Some(&hold.boot) {
            return Ok(false);
        }
        // A second close of the same hold joins the first.
        if self.intents.iter().any(|i| i.id == id && i.spends(&hold) && i.stage.deciding()) {
            return Ok(true);
        }
        if self.intents.iter().filter(|i| i.id.server == id.server).count() >= MAX_PER_COMPUTER {
            return Err(Said::TooMany);
        }
        self.intents.push(Intent {
            close: uuid::Uuid::new_v4().simple().to_string(),
            id,
            pairing: hold.pairing,
            boot: hold.boot,
            generation: hold.generation,
            serial,
            at: now,
            stage: Stage::Settling,
            sent_at: None,
        });
        Ok(true)
    }

    /// The intents waiting on the layout's answer, oldest first, at most
    /// `room`: the ones still deciding.
    pub fn asking(&self, room: usize) -> Vec<TermId> {
        let mut out: Vec<TermId> = Vec::new();
        for intent in self.intents.iter().filter(|i| i.stage.deciding()) {
            if out.len() == room {
                break;
            }
            if !out.contains(&intent.id) {
                out.push(intent.id.clone());
            }
        }
        out
    }

    /// Invalidate what's changed: a pairing or layout instance other than
    /// the one closed in, B's run moved on, or (`present`) the layout has
    /// the terminal again or couldn't say. Unsent closes go quietly (or
    /// count as closed, when B started again); sent ones only ask their
    /// status from now on. Returns the closes that ended, and how.
    pub fn invalidate(
        &mut self,
        layout: Option<u64>,
        present: impl Fn(&TermId) -> bool,
    ) -> Vec<(Intent, Outcome)> {
        let mut ended = Vec::new();
        let Closes { intents, pairings, boots, .. } = self;
        intents.retain_mut(|intent| {
            if !intent.stage.deciding() {
                return true;
            }
            let unsent = matches!(intent.stage, Stage::Settling | Stage::Unsent);
            let pairing = pairings.get(&intent.id.server).copied().unwrap_or_default();
            // B started again since: the shell ended with its run. A sent
            // close too, under the same pairing: what it asked is done,
            // and it's never retried to the new run.
            let moved_on = boots.get(&intent.id.server).is_some_and(|b| *b != intent.boot);
            if moved_on && (unsent || pairing == intent.pairing) {
                ended.push((intent.clone(), Outcome::Closed));
                return false;
            }
            if pairing == intent.pairing && layout == Some(intent.serial) && !present(&intent.id) {
                return true;
            }
            if unsent {
                return false;
            }
            intent.stage = Stage::Recovering;
            intent.sent_at = None;
            true
        });
        ended
    }

    /// Closes past [`GIVE_UP`]: gone, with what to tell the user.
    pub fn expire(&mut self, now: Time) -> Vec<(Intent, Outcome)> {
        let mut ended = Vec::new();
        self.intents.retain(|intent| {
            if now.duration_since(intent.at) < GIVE_UP {
                return true;
            }
            // Settling too: after a sleep past the deadline, the first
            // close never goes.
            let said = match intent.stage {
                Stage::Settling | Stage::Unsent => Said::Unreachable,
                Stage::Sent | Stage::Recovering => Said::Unconfirmed,
            };
            ended.push((intent.clone(), Outcome::Say(said)));
            false
        });
        ended
    }

    /// What to send now: settled closes go (unless an earlier close of the
    /// same hold is recovering), unanswered ones again after [`RETRY`],
    /// and recovering ones ask their status. `usable`: whether a computer
    /// is connected, granting closes. Marks what it returns as sent, with
    /// the deadline past which it mustn't go.
    pub fn due(
        &mut self,
        now: Time,
        usable: impl Fn(&str) -> bool,
    ) -> Vec<(String, Request, Time)> {
        let recovering: Vec<Intent> =
            self.intents.iter().filter(|i| i.stage == Stage::Recovering).cloned().collect();
        let mut out = Vec::new();
        for intent in &mut self.intents {
            // Past the deadline nothing goes, whatever woke this late.
            if now.duration_since(intent.at) >= GIVE_UP {
                continue;
            }
            if intent.stage == Stage::Settling && now.duration_since(intent.at) >= SETTLE {
                intent.stage = Stage::Unsent;
            }
            // A first send spends only the hold held now.
            let key = (intent.id.server.clone(), intent.id.process.clone());
            if intent.stage == Stage::Unsent
                && self.holds.get(&key).is_none_or(|h| !intent.spends(h))
            {
                continue;
            }
            let waited = intent.sent_at.is_none_or(|at| now.duration_since(at) >= RETRY);
            let request = match intent.stage {
                Stage::Unsent | Stage::Sent
                    if waited && !recovering.iter().any(|r| r.same_hold(intent)) =>
                {
                    Request::TerminalClose {
                        close: intent.close.clone(),
                        process: intent.id.process.clone(),
                        generation: intent.generation,
                        boot: intent.boot.clone(),
                    }
                }
                Stage::Recovering if waited => {
                    Request::TerminalCloseStatus { close: intent.close.clone() }
                }
                _ => continue,
            };
            if !usable(&intent.id.server) {
                continue;
            }
            if intent.stage == Stage::Unsent {
                intent.stage = Stage::Sent;
            }
            intent.sent_at = Some(now);
            out.push((intent.id.server.clone(), request, intent.at + GIVE_UP));
        }
        out
    }

    /// The answer to close `close` from `server`: the close is done, with
    /// what it leads to; a decided one spends its hold, and closes of the
    /// same hold waiting on it park. None if it isn't one of ours, or must
    /// be asked again.
    pub fn answered(
        &mut self,
        server: &str,
        close: &str,
        status: bool,
        result: &ReplyResult,
    ) -> Option<(Intent, Outcome)> {
        let ix = self.intents.iter().position(|i| i.close == close && i.id.server == server)?;
        let (outcome, spends) = outcome_of(result, status);
        if outcome == Outcome::Again {
            return None;
        }
        let intent = self.intents.remove(ix);
        if spends {
            let key = (intent.id.server.clone(), intent.id.process.clone());
            // Only the authority it was minted under: a later pairing's
            // or run's hold of the same number stays.
            if let std::collections::hash_map::Entry::Occupied(held) = self.holds.entry(key)
                && intent.spends(held.get())
            {
                held.remove();
            }
            self.intents.retain(|i| !i.same_hold(&intent));
        }
        Some((intent, outcome))
    }

    /// Close `close` of `server` was refused on its connection before it
    /// ever went (its hold went first): it's over, with nothing to say.
    pub fn refused_here(&mut self, server: &str, close: &str) {
        self.intents.retain(|i| !(i.close == close && i.id.server == server));
    }

    /// `server` was paired again, or forgotten (`gone`): its holds go, and
    /// its closes are never decided under the new pairing.
    pub fn repaired(&mut self, server: &str, gone: bool) {
        *self.pairings.entry(server.to_owned()).or_default() += 1;
        self.holds.retain(|(s, _), _| s != server);
        if gone {
            self.intents.retain(|i| i.id.server != server);
            self.boots.remove(server);
        }
    }

    /// B said which run it's in, or (none) it isn't known now.
    /// Holds from another run go: its shells ended with it.
    pub fn boot(&mut self, server: &str, boot: Option<&str>) {
        match boot {
            Some(boot) => {
                self.holds.retain(|(s, _), h| s != server || h.boot == boot);
                self.boots.insert(server.to_owned(), boot.to_owned())
            }
            None => self.boots.remove(server),
        };
    }

    #[cfg(test)]
    pub fn intents_for_test(&self) -> &[Intent] {
        &self.intents
    }

    /// Whether anything is under way that a tick moves on.
    fn waiting(&self) -> bool {
        !self.intents.is_empty()
    }

    /// When a tick should next move the closes on, if any wait: every
    /// [`RETRY`] while one is sent or recovering, or could go now
    /// (`usable`: its computer is connected, granting closes). A close
    /// that only waits for its computer is moved on when it comes back
    /// (`access_changed`): it needs a tick only at its give-up, or the end
    /// of its settle.
    pub fn next_tick(&self, now: Time, usable: impl Fn(&str) -> bool) -> Option<Time> {
        let mut next: Option<Time> = None;
        for intent in &self.intents {
            let at = match intent.stage {
                Stage::Sent | Stage::Recovering => now + RETRY,
                Stage::Unsent if usable(&intent.id.server) => now + RETRY,
                Stage::Settling => intent.at + SETTLE,
                Stage::Unsent => intent.at + GIVE_UP,
            };
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        next
    }

    /// `server` says (on a connection that got its welcome) it doesn't
    /// grant closes: it's an older build now. Nothing of its closes can
    /// go or be asked: unsent ones go quietly (their shells park), sent
    /// ones end unconfirmed.
    pub fn not_granted(&mut self, server: &str) -> Vec<(Intent, Outcome)> {
        let mut ended = Vec::new();
        self.intents.retain(|intent| {
            if intent.id.server != server {
                return true;
            }
            if matches!(intent.stage, Stage::Sent | Stage::Recovering) {
                ended.push((intent.clone(), Outcome::Say(Said::Unconfirmed)));
            }
            false
        });
        ended
    }
}

fn state(cx: &mut App) -> &mut Closes {
    cx.default_global::<Closes>()
}

/// Test hooks for the app-level tests (`plugins::layout_close`).
#[cfg(test)]
pub mod hooks {
    use super::*;

    /// A close of `id`, held at generation 1 on a computer that grants
    /// closes, recorded under layout instance `serial`.
    pub fn record(id: TermId, serial: u64, cx: &mut App) {
        let access = panels::TermAccess {
            input: true,
            create: true,
            close: true,
            boot: Some("run-1".into()),
        };
        let closes = state(cx);
        closes.hold(&id.server, &id.process, Some(1), Some("run-1"));
        assert_eq!(closes.record(id, serial, &access, false, Time::now()), Ok(true));
    }

    /// How many closes are under way.
    pub fn intents(cx: &App) -> usize {
        cx.try_global::<Closes>().map_or(0, |c| c.intents.len())
    }
}

/// The reply to the newest attach of `process` on `server`, in B's run
/// `boot` as the connection knew it when the reply came (see
/// [`Closes::hold`]).
pub fn hold(server: &str, process: &str, hold: Option<u64>, boot: Option<&str>, cx: &mut App) {
    state(cx).hold(server, process, hold, boot);
}

/// Whether this device's last frame of `id` said its shell exited.
fn exited(id: &TermId, cx: &App) -> bool {
    crate::ui::terminal::remote::of_server(&id.server, cx)
        .iter()
        .any(|pane| pane.read(cx).process == id.process && pane.read(cx).model.exit.is_some())
}

/// The trusted layout closed these paired computers' terminals, under an
/// authorization issued to layout instance `serial`. Returns the ones a
/// close was recorded for: their panes' views go at once, so the
/// computer hears they're unmounted before the close.
pub fn closed(terminals: BTreeSet<TermId>, serial: u64, cx: &mut App) -> BTreeSet<TermId> {
    let now = Time::now();
    let mut recorded = BTreeSet::new();
    for id in terminals {
        let access = panels::terminal_access(&id.server, cx);
        let exited = exited(&id, cx);
        match state(cx).record(id.clone(), serial, &access, exited, now) {
            Ok(true) => {
                recorded.insert(id);
            }
            Ok(false) => {}
            Err(said) => toast(&id.server, said, cx),
        }
    }
    if !recorded.is_empty() {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SETTLE).await;
            cx.update(check);
        })
        .detach();
    }
    recorded
}

/// A call into the trusted layout completed: closes still deciding are
/// checked against it again.
pub fn layout_invoked(cx: &mut App) {
    let deciding =
        cx.try_global::<Closes>().is_some_and(|c| c.intents.iter().any(|i| i.stage.deciding()));
    if deciding || layout_close::local_waiting(cx) {
        check(cx);
    }
}

/// Whether any close is still deciding (waiting on the layout's answer).
pub fn deciding(cx: &App) -> bool {
    cx.try_global::<Closes>().is_some_and(|c| c.intents.iter().any(|i| i.stage.deciding()))
}

/// The layout's state can't be checked within the event's budget
/// (`layout_close::settle_owed`): every close still deciding goes as if
/// the layout had its terminal again. Unsent ones go quietly; sent ones
/// only ask their status from now on.
pub fn give_up_deciding(cx: &mut App) {
    if !deciding(cx) {
        return;
    }
    let layout = layout_close::trusted_layout(cx);
    let ended = state(cx).invalidate(layout, |_| true);
    for (intent, outcome) in ended {
        finish(&intent, outcome, cx);
    }
    arm(cx);
}

/// `server`'s connection changed what it grants, or its run: unsent
/// closes may go now.
pub fn access_changed(server: &str, cx: &mut App) {
    let access = panels::terminal_access(server, cx);
    state(cx).boot(server, access.boot.as_deref());
    // What's known of its grants is its last welcome's (`driver::
    // known_terminals`): without close there, it's an older build now.
    if !access.close {
        let ended = state(cx).not_granted(server);
        if !ended.is_empty() {
            retire_over(BTreeSet::from([server.to_owned()]), cx);
        }
        for (intent, outcome) in ended {
            finish(&intent, outcome, cx);
        }
    }
    if cx.try_global::<Closes>().is_some_and(Closes::waiting) {
        check(cx);
    }
}

/// `server` was paired again (`gone`: forgotten).
pub fn repaired(server: &str, gone: bool, cx: &mut App) {
    state(cx).repaired(server, gone);
    if cx.try_global::<Closes>().is_some_and(Closes::waiting) {
        check(cx);
    }
}

/// Move every close on: invalidate, ask the layout, send what's due,
/// give up on what's too old, and keep ticking while anything waits.
pub fn check(cx: &mut App) {
    if CHECKING.replace(true) {
        return;
    }
    let ended = run_check(cx);
    CHECKING.set(false);
    for (intent, outcome) in ended {
        finish(&intent, outcome, cx);
    }
    arm(cx);
}

fn run_check(cx: &mut App) -> Vec<(Intent, Outcome)> {
    let now = Time::now();
    let had: Vec<(String, String)> = cx
        .try_global::<Closes>()
        .map(|c| c.intents.iter().map(|i| (i.id.server.clone(), i.close.clone())).collect())
        .unwrap_or_default();
    let layout = layout_close::trusted_layout(cx);
    // One query for this event, on the budget it shares with this
    // device's own closes, which go first.
    let local = layout_close::local_asking(cx);
    let room = layout_close::MAX_ASKED.saturating_sub(local.len());
    let asked = cx.try_global::<Closes>().map(|c| c.asking(room)).unwrap_or_default();
    let mut answers: HashMap<TermId, Membership> = HashMap::new();
    if !asked.is_empty() || !local.is_empty() {
        let pairs: Vec<(&str, &str)> = local
            .iter()
            .map(|p| ("", p.as_str()))
            .chain(asked.iter().map(|id| (id.server.as_str(), id.process.as_str())))
            .collect();
        let replies = crate::remote::membership::query(&pairs, cx);
        let (mine, theirs) = replies.split_at(local.len().min(replies.len()));
        layout_close::local_answered(&local, mine, cx);
        answers.extend(asked.iter().cloned().zip(theirs.iter().copied()));
    }
    // Not asked, or anything but "no": it's there again.
    let present = |id: &TermId| answers.get(id) != Some(&Membership::No);
    let closes = state(cx);
    let mut ended = closes.invalidate(layout, present);
    ended.extend(closes.expire(now));
    let servers: BTreeSet<String> = closes.intents.iter().map(|i| i.id.server.clone()).collect();
    let usable_now: HashMap<String, bool> = servers
        .into_iter()
        .map(|s| {
            let ok = panels::usable(&s, cx) && panels::terminal_access(&s, cx).close;
            (s, ok)
        })
        .collect();
    let due = state(cx).due(now, |s| usable_now.get(s).copied().unwrap_or(false));
    for (server, request, deadline) in due {
        send(&server, request, deadline, cx);
    }
    // Only the computers whose closes ended have tags to forget.
    let over: BTreeSet<String> = cx
        .try_global::<Closes>()
        .map(|c| {
            (had.into_iter())
                .filter(|(_, close)| !c.intents.iter().any(|i| i.close == *close))
                .map(|(server, _)| server)
                .collect()
        })
        .unwrap_or_default();
    if !over.is_empty() {
        retire_over(over, cx);
    }
    ended
}

/// The requests of `servers`' closes that are over (expired, invalidated,
/// given up) are forgotten on their connections: what waits on a computer
/// that never answers stays bounded by the closes under way.
fn retire_over(servers: BTreeSet<String>, cx: &App) {
    let Some(closes) = cx.try_global::<Closes>() else { return };
    for server in servers {
        let live: Vec<String> = (closes.intents.iter())
            .filter(|i| i.id.server == server)
            .map(|i| i.close.clone())
            .collect();
        panels::on_session(
            &server,
            move |s| {
                for tag in s.ext_mut().terms.retire(|c| !live.iter().any(|l| l == c)) {
                    s.forget_tagged(tag);
                }
            },
            cx,
        );
    }
}

/// Send `request` (a close or a status query) on `server`'s connection. A
/// close goes only before `deadline`, on a connection whose computer has
/// said it's in the run the close names: a connection that's just been
/// welcomed hasn't said yet.
fn send(server: &str, request: Request, deadline: Time, cx: &App) {
    let close = match &request {
        Request::TerminalClose { close, .. } | Request::TerminalCloseStatus { close } => {
            close.clone()
        }
        _ => return,
    };
    panels::on_session(
        server,
        move |s| {
            if !s.ready() || !s.granted(Feature::TerminalClose) {
                return;
            }
            if let Request::TerminalClose { boot, .. } = &request
                && (s.ext().boot.as_ref() != Some(boot) || Time::now() >= deadline)
            {
                return;
            }
            if let Some((request, tag, retired)) = s.ext_mut().terms.close(&close, request) {
                for tag in retired {
                    s.forget_tagged(tag);
                }
                s.send_tagged(request, Some(tag));
            } else if s.ext().terms.has_news() {
                // Refused here: its answer is news.
                s.wake();
            }
        },
        cx,
    );
}

/// Tick when the closes next need moving on ([`Closes::next_tick`]): a
/// bounded retry. A tick armed earlier than needed stays; one replaced by
/// an earlier one does nothing when it fires.
fn arm(cx: &mut App) {
    let Some(closes) = cx.try_global::<Closes>() else { return };
    let now = Time::now();
    let servers: BTreeSet<&str> = closes.intents.iter().map(|i| i.id.server.as_str()).collect();
    let usable: BTreeSet<&str> = servers
        .into_iter()
        .filter(|s| panels::usable(s, cx) && panels::terminal_access(s, cx).close)
        .collect();
    let Some(at) = closes.next_tick(now, |s| usable.contains(s)) else { return };
    if closes.armed.is_some_and(|armed| armed <= at) {
        return;
    }
    state(cx).armed = Some(at);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(at.duration_since(now)).await;
        cx.update(|cx| {
            let closes = state(cx);
            if closes.armed != Some(at) {
                return;
            }
            closes.armed = None;
            check(cx);
        });
    })
    .detach();
}

/// Close `close` of `server` was refused on its connection before it ever
/// went: the shell parks, quietly.
pub fn refused_here(server: &str, close: &str, cx: &mut App) {
    state(cx).refused_here(server, close);
    retire_over(BTreeSet::from([server.to_owned()]), cx);
}

/// `server` answered close `close`.
pub fn answered(server: &str, close: &str, status: bool, result: &ReplyResult, cx: &mut App) {
    if let Some((intent, outcome)) = state(cx).answered(server, close, status, result) {
        // Its other attempts' tags, and those of closes of the same hold
        // that went with it, are forgotten.
        retire_over(BTreeSet::from([server.to_owned()]), cx);
        finish(&intent, outcome, cx);
    }
}

/// A close is done: say what became of it.
fn finish(intent: &Intent, outcome: Outcome, cx: &mut App) {
    let current = cx.try_global::<Closes>().map(|c| c.pairing(&intent.id.server));
    match outcome {
        Outcome::Closed => {
            if current == Some(intent.pairing) {
                let args = [intent.id.server.clone(), intent.id.process.clone()];
                if let Err(err) =
                    registry::call_as_host(layout_close::LAYOUTS, "terminal-closed", &args, cx)
                {
                    log!("[computers] the layout didn't take a closed terminal: {err}");
                }
            }
        }
        Outcome::Say(said) => toast(&intent.id.server, said, cx),
        Outcome::UnlessShown => {
            // One scan per finished close, for its toast alone: outside
            // `layout_close::MAX_SCANS`, which bounds the checks the
            // layout's own calls set off.
            let asked = [(intent.id.server.clone(), intent.id.process.clone())];
            if registry::query_layout(&asked, cx).first() != Some(&Membership::Yes) {
                toast(&intent.id.server, Said::CouldntClose, cx);
            }
        }
        Outcome::Again => {}
    }
}

/// Tell the user, naming `server`.
fn toast(server: &str, said: Said, cx: &mut App) {
    let name = panels::server_name(server, cx);
    let spec = t::NotificationSpec {
        // The same words about the same computer show once: closes that
        // end together (say, all given up on) don't stack.
        key: format!("terminal-close:{server}:{said:?}"),
        kind: "remote.terminal-close".into(),
        level: match said {
            Said::StillOpenElsewhere | Said::StillHeld => t::NotificationLevel::Info,
            _ => t::NotificationLevel::Warning,
        },
        title: said.words(&name),
        body: None,
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    let source = super::actions::SOURCE;
    cx.defer(move |cx| {
        notifications::notify(notifications::next_id(), source, &name, spec, cx);
    });
}

#[cfg(test)]
#[path = "term_close_tests.rs"]
mod tests;
