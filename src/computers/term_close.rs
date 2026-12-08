//! Closing a paired computer's terminal from this device (stage 2 of
//! `docs/design/desktop-remote-terminals.md`): when the user closes the
//! last pane showing B's terminal, B is asked to end its shell, and does
//! unless something there still shows it.
//!
//! - **A close** ([`closed`]) is recorded when the layout says the user
//!   closed a terminal of a computer that takes closes, and its shell
//!   hasn't exited. It settles for [`SETTLE`]; then, and before every
//!   send, the layout must say it no longer has the terminal anywhere
//!   (`layout_close::query`), or the close is dropped and the shell keeps
//!   running there.
//! - **Sending.** `TerminalClose` goes once the computer is connected, and
//!   again every [`RETRY`] while no answer comes, for up to [`GIVE_UP`]
//!   from the close.
//! - **The answer** is final: a toast when the shell keeps running or
//!   whether it closed isn't known.
//!
//! Nothing here is saved: a restart forgets every close under way, and B's
//! terminal list says what became of it.

use std::{collections::BTreeSet, ops::Add, time::Duration};

use gpui::{App, Global};
use hal_remote_proto::{Feature, ReplyResult, Response, term::CloseOutcome};

use super::panels;
use crate::plugins::{
    layout_close::{self, Membership, TermId},
    notifications, registry,
    runtime::t,
};

/// How long a close settles before it's sent: the local terminals' reap
/// wait.
pub const SETTLE: Duration = Duration::from_millis(1500);
/// How often a close with no answer goes again.
pub const RETRY: Duration = Duration::from_secs(2);
/// How long a close is tried for, from when the user closed.
pub const GIVE_UP: Duration = Duration::from_secs(10 * 60);

/// A moment on a clock that keeps counting while the computer sleeps:
/// `Instant` on macOS stops then, and a close mustn't go an hour after the
/// lid closed because ten awake minutes haven't passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time(Duration);

impl Time {
    /// Now, counting sleep: Windows' `Instant` does.
    #[cfg(windows)]
    pub fn now() -> Time {
        static START: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        Time(START.elapsed())
    }

    /// Now, counting sleep.
    #[cfg(unix)]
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
            // Never seen: a clock that can't be read stands still.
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

/// One close under way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub id: TermId,
    /// When the user closed.
    pub at: Time,
    /// When it was last asked to go; none: not yet.
    pub sent_at: Option<Time>,
    /// Its connection said it went at least once.
    pub went: bool,
}

/// The closes under way, oldest first.
#[derive(Debug, Default)]
pub struct Closes {
    intents: Vec<Intent>,
    /// When the earliest armed tick fires ([`arm`]).
    armed: Option<Time>,
}

impl Global for Closes {}

/// A toast's words, by what happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    StillOpenElsewhere,
    Unreachable,
    Unconfirmed,
}

impl Said {
    /// The sentence, naming computer `name`.
    pub fn words(self, name: &str) -> String {
        match self {
            Said::StillOpenElsewhere => format!("Still running on {name}: it's open elsewhere."),
            Said::Unreachable => {
                format!("Couldn't reach {name} to close its terminal: it keeps running there.")
            }
            Said::Unconfirmed => format!("Couldn't confirm whether the terminal on {name} closed."),
        }
    }
}

/// What an answer to a close leads to: `None`, it closed; else a toast.
pub fn outcome_of(result: &ReplyResult) -> Option<Said> {
    match result {
        ReplyResult::Ok(Response::TerminalClosed { outcome: CloseOutcome::Closed }) => None,
        ReplyResult::Ok(Response::TerminalClosed { outcome: CloseOutcome::Kept }) => {
            Some(Said::StillOpenElsewhere)
        }
        _ => Some(Said::Unconfirmed),
    }
}

impl Closes {
    /// Record a close of `id` at `now`; one under way already stays.
    pub fn record(&mut self, id: TermId, now: Time) {
        if !self.intents.iter().any(|i| i.id == id) {
            self.intents.push(Intent { id, at: now, sent_at: None, went: false });
        }
    }

    /// The closes settled by `now` that may go again (never sent, or sent
    /// at least [`RETRY`] ago), at most [`layout_close::MAX_ASKED`]: the
    /// layout is asked about them before they go.
    pub fn due(&self, now: Time) -> Vec<TermId> {
        self.intents
            .iter()
            .filter(|i| now.duration_since(i.at) >= SETTLE)
            .filter(|i| i.sent_at.is_none_or(|at| now.duration_since(at) >= RETRY))
            .take(layout_close::MAX_ASKED)
            .map(|i| i.id.clone())
            .collect()
    }

    /// The closes past [`GIVE_UP`] at `now`: gone, with what to say (never
    /// sent: unreachable; sent: unconfirmed).
    pub fn expire(&mut self, now: Time) -> Vec<(TermId, Said)> {
        let mut ended = Vec::new();
        self.intents.retain(|i| {
            if now.duration_since(i.at) < GIVE_UP {
                return true;
            }
            let said = if i.went { Said::Unconfirmed } else { Said::Unreachable };
            ended.push((i.id.clone(), said));
            false
        });
        ended
    }

    /// The close of `id` is off: the layout has it again (or couldn't say).
    pub fn drop_close(&mut self, id: &TermId) {
        self.intents.retain(|i| i.id != *id);
    }

    /// The close of `id` went on its connection.
    pub fn went(&mut self, id: &TermId) {
        if let Some(intent) = self.intents.iter_mut().find(|i| i.id == *id) {
            intent.went = true;
        }
    }

    /// The close of `id` was asked to go at `now`.
    pub fn sent(&mut self, id: &TermId, now: Time) {
        if let Some(intent) = self.intents.iter_mut().find(|i| i.id == *id) {
            intent.sent_at = Some(now);
        }
    }

    /// `server` answered the close of `process`: it's over. Whether it was
    /// one of ours.
    pub fn answered(&mut self, server: &str, process: &str) -> bool {
        let before = self.intents.len();
        self.intents.retain(|i| !(i.id.server == server && i.id.process == process));
        self.intents.len() != before
    }

    /// `server` was forgotten: its closes go.
    pub fn forget(&mut self, server: &str) {
        self.intents.retain(|i| i.id.server != server);
    }

    /// When a tick should next move the closes on: each settle's end, each
    /// retry, and each give-up.
    pub fn next_tick(&self, now: Time) -> Option<Time> {
        (self.intents.iter())
            .map(|i| match i.sent_at {
                None if now.duration_since(i.at) < SETTLE => i.at + SETTLE,
                None => i.at + GIVE_UP,
                Some(at) => at + RETRY,
            })
            .min()
    }

    #[cfg(test)]
    pub fn intents(&self) -> &[Intent] {
        &self.intents
    }
}

fn state(cx: &mut App) -> &mut Closes {
    cx.default_global::<Closes>()
}

/// Whether this device's last frame of `id` said its shell exited.
fn exited(id: &TermId, cx: &App) -> bool {
    crate::ui::terminal::remote::of_server(&id.server, cx)
        .iter()
        .any(|pane| pane.read(cx).process == id.process && pane.read(cx).model.exit.is_some())
}

/// The layout closed these paired computers' terminals: each whose
/// computer takes closes, and whose shell hasn't exited, is asked to end
/// once it settles.
pub fn closed(terminals: BTreeSet<TermId>, cx: &mut App) {
    let now = Time::now();
    let mut any = false;
    for id in terminals {
        if panels::terminal_access(&id.server, cx).close && !exited(&id, cx) {
            state(cx).record(id, now);
            any = true;
        }
    }
    if any {
        arm(cx);
    }
}

/// `server`'s connection changed (connected, what it grants): closes
/// waiting for it may go now.
pub fn access_changed(cx: &mut App) {
    if cx.try_global::<Closes>().is_some_and(|c| !c.intents.is_empty()) {
        check(cx);
    }
}

/// The close of `process` went to `server`.
pub fn went(server: &str, process: &str, cx: &mut App) {
    let id = TermId { server: server.to_owned(), process: process.to_owned() };
    state(cx).went(&id);
}

/// `server` was forgotten.
pub fn forgotten(server: &str, cx: &mut App) {
    state(cx).forget(server);
}

/// Move every close on: give up on what's too old, ask the layout about
/// what's due, send what it no longer has, and tick while anything waits.
pub fn check(cx: &mut App) {
    let now = Time::now();
    for (id, said) in state(cx).expire(now) {
        retire(&id, cx);
        toast(&id.server, said, cx);
    }
    let due: Vec<TermId> = state(cx)
        .due(now)
        .into_iter()
        .filter(|id| {
            panels::usable(&id.server, cx) && panels::terminal_access(&id.server, cx).close
        })
        .collect();
    if !due.is_empty() {
        let asked: Vec<(String, String)> =
            due.iter().map(|id| (id.server.clone(), id.process.clone())).collect();
        let answers = layout_close::query(&asked, cx);
        for (id, answer) in due.iter().zip(answers) {
            if answer == Membership::No {
                send(id, cx);
                state(cx).sent(id, now);
            } else {
                retire(id, cx);
                state(cx).drop_close(id);
            }
        }
    }
    arm(cx);
}

/// Send the close of `id` on its computer's connection.
fn send(id: &TermId, cx: &App) {
    let process = id.process.clone();
    panels::on_session(
        &id.server,
        move |s| {
            if !s.ready() || !s.granted(Feature::TerminalClose) {
                return;
            }
            if let Some((request, tag)) = s.ext_mut().terms.close(&process) {
                s.send_tagged(request, Some(tag));
                // Its news says it went.
                s.wake();
            }
        },
        cx,
    );
}

/// The close of `id` is over: its requests waiting on an answer are
/// forgotten on its connection.
fn retire(id: &TermId, cx: &App) {
    let process = id.process.clone();
    panels::on_session(
        &id.server,
        move |s| {
            for tag in s.ext_mut().terms.retire(|p| p == process) {
                s.forget_tagged(tag);
            }
        },
        cx,
    );
}

/// Tick when the closes next need moving on ([`Closes::next_tick`]). A
/// tick armed earlier than needed stays; one replaced by an earlier one
/// does nothing when it fires.
fn arm(cx: &mut App) {
    let now = Time::now();
    let Some(at) = cx.try_global::<Closes>().and_then(|c| c.next_tick(now)) else { return };
    let closes = state(cx);
    if closes.armed.is_some_and(|armed| armed <= at && armed > now) {
        return;
    }
    closes.armed = Some(at);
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

/// `server` answered the close of `process`.
pub fn answered(server: &str, process: &str, result: &ReplyResult, cx: &mut App) {
    if !state(cx).answered(server, process) {
        return;
    }
    // The other attempts' answers are no one's now.
    retire(&TermId { server: server.to_owned(), process: process.to_owned() }, cx);
    match outcome_of(result) {
        None => {
            let args = [server.to_owned(), process.to_owned()];
            if let Err(err) =
                registry::call_as_host(layout_close::LAYOUTS, "terminal-closed", &args, cx)
            {
                log!("[computers] the layout didn't take a closed terminal: {err}");
            }
        }
        Some(said) => toast(server, said, cx),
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
            Said::StillOpenElsewhere => t::NotificationLevel::Info,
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
