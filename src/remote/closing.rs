//! Closing a terminal from a paired computer ([`proto::Feature::TerminalClose`];
//! `docs/design/desktop-remote-terminals.md`, "On B: one recorded
//! decision"), and this computer's own trusted close of a terminal a
//! computer showed.
//!
//! The terminal plugin keeps the records (pins, holds, decisions, pending
//! kills) in its session, through host-only methods; this side brings what
//! only the host knows: which device a connection is, whether it may still
//! mount the pane it attached through, which views show the terminal, and
//! what the trusted layout has ([`membership`](super::membership)).
//!
//! A close request goes through these steps, on the main thread, in order
//! with the connection's other requests:
//! 1. bounds, 2. the connection's grant, 3. a decision recorded already
//!    for that id, 4. this computer's run, 5. the device's current hold.
//!    Stopping at any of these changes nothing, and those are limited to
//!    [`STOPS_PER_MINUTE`] a device.
//! 6. From there it decides, in the record its hold reserved: 7. live
//!    access to the exact pane, 8. the layout, 9. the plugin's rules.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use gpui::{App, Global};
use hal_remote_proto::{
    self as proto,
    term::{self as wire, CloseOutcome, RetainedWhy, errors},
};

use super::{
    Remote, SHARED,
    membership::{self, Membership},
    views,
};
use crate::plugins::registry;

/// The plugin whose terminals these are, and its pane.
pub(crate) const TERMINAL_PLUGIN: &str = "hal.terminal";
pub(crate) const TERMINAL_PANE: &str = "single";

/// The terminal plugin's host-only methods.
const PIN: &str = "computer-pin";
const HOLD: &str = "computer-hold";
const CLOSE: &str = "computer-close";
const DEVICES: &str = "computer-devices";
const LOCAL_CLOSED: &str = "local-closed";
const RESUME_KILLS: &str = "resume-kills";

/// How many requests that change nothing (a close stopped before it
/// decides, a status query) a device may make in a minute.
const STOPS_PER_MINUTE: usize = 60;
/// How long this computer's own close waits before it's decided, as the
/// terminal plugin's reaper does.
const LOCAL_SETTLE: Duration = Duration::from_millis(1500);
/// The most of this computer's closes waiting at once; past it, the oldest
/// is cancelled (its shell parks).
const MAX_LOCAL: usize = 128;

#[derive(Default)]
struct Closing {
    /// Each device's requests that changed nothing, in the last minute.
    stops: HashMap<String, VecDeque<Instant>>,
    /// The terminal plugin's generation the paired devices were last told
    /// to ([`sync_devices`]).
    synced: Option<u64>,
    /// This computer's own closes settling, oldest first.
    local: Vec<LocalClose>,
    next_local: u64,
}

impl Global for Closing {}

/// This computer's user closed a computer's terminal: waiting out the
/// settle, cancelled for good if the layout has it again meanwhile.
#[derive(Clone, Debug)]
struct LocalClose {
    id: u64,
    process: String,
    /// The trusted layout instance whose authorization it came under.
    serial: u64,
    cancelled: bool,
}

/// A host-only method of the terminal plugin, as the host: every one the
/// remote pipeline calls (creates and closes alike) goes through here.
/// `quiet`: nothing it changes is drawn, so its views aren't rendered again.
pub(super) fn call_terminal(
    quiet: bool,
    method: &str,
    args: &[String],
    cx: &mut App,
) -> Result<String, String> {
    // The host's own pipeline, which checked what a device asked for
    // (`plugins::provenance`; `call_as_host` sets it too): Local only for
    // the built-in terminal, never raised for a customized one.
    let _local = terminal_builtin(cx).then(crate::plugins::provenance::enter_local);
    #[cfg(test)]
    if let Some(answer) = tests::fake_call(method, args) {
        return answer;
    }
    if quiet {
        registry::call_as_host_quiet(TERMINAL_PLUGIN, method, args, cx)
    } else {
        registry::call_as_host(TERMINAL_PLUGIN, method, args, cx)
    }
}

/// Whether the terminal plugin running is the built-in one, and its pane
/// is what `reference` resolves to (`None`: don't ask about a reference).
fn terminal_builtin_for(reference: Option<&str>, cx: &App) -> bool {
    #[cfg(test)]
    if let Some(builtin) = tests::fake_builtin() {
        return builtin;
    }
    let pane = format!("{TERMINAL_PLUGIN}/{TERMINAL_PANE}");
    registry::is_active_builtin(TERMINAL_PLUGIN, cx)
        && reference.is_none_or(|r| registry::resolve_reference(r, cx).is_ok_and(|p| p == pane))
}

fn terminal_builtin(cx: &App) -> bool {
    terminal_builtin_for(None, cx)
}

fn closing(cx: &mut App) -> &mut Closing {
    cx.default_global::<Closing>()
}

/// A [`proto::Request::TerminalClose`].
pub(crate) struct Asked {
    pub close: String,
    pub process: String,
    pub generation: u64,
    pub boot: String,
}

/// The device behind connection `conn`, from its authentication.
fn device_of(conn: u64, cx: &App) -> Option<String> {
    cx.try_global::<Remote>().and_then(|r| r.conns.get(&conn)).map(|c| c.device.clone())
}

/// Whether connection `conn` may close terminals now: granted at its
/// Welcome, and its device still paired.
fn may_close(conn: u64, cx: &App) -> bool {
    cx.try_global::<Remote>()
        .and_then(|r| r.conns.get(&conn))
        .is_some_and(|c| c.granted.close && c.granted.terminals && super::still_paired(&c.device))
}

/// `device`'s requests that changed nothing in the last minute, the older
/// ones dropped: at most [`STOPS_PER_MINUTE`], oldest first.
fn recent_stops<'a>(device: &str, now: Instant, cx: &'a mut App) -> &'a mut VecDeque<Instant> {
    let recent = closing(cx).stops.entry(device.to_owned()).or_default();
    while recent.front().is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60)) {
        recent.pop_front();
    }
    recent
}

/// Whether `device` is over its limit now: its next request that stops
/// before deciding is refused (`rate`) without being looked at.
fn limited(device: &str, cx: &mut App) -> bool {
    recent_stops(device, Instant::now(), cx).len() >= STOPS_PER_MINUTE
}

/// A request that stops before deciding: `answer`, unless `device` has made
/// too many such requests in the last minute (`rate`). Refused ones aren't
/// counted, so the window stays bounded.
fn stop<T>(device: &str, answer: Result<T, String>, cx: &mut App) -> Result<T, String> {
    let now = Instant::now();
    let recent = recent_stops(device, now, cx);
    if recent.len() >= STOPS_PER_MINUTE {
        return Err(errors::RATE.into());
    }
    recent.push_back(now);
    answer
}

/// The terminal plugin hears which devices are paired once each time it
/// loads (and after every unpairing, [`devices_changed`]): the pins and
/// holds of those that aren't go. Only from a loaded list: never all of
/// them because the list isn't known yet.
fn sync_devices(cx: &mut App) {
    let generation = terminal_generation(cx);
    if generation == 0 || closing(cx).synced == Some(generation) {
        return;
    }
    let Some(ids) =
        SHARED.devices.peek().as_ref().map(|d| d.list().map(|d| d.id.clone()).collect::<Vec<_>>())
    else {
        return;
    };
    if call_terminal(true, DEVICES, &ids, cx).is_ok() {
        closing(cx).synced = Some(generation);
    }
}

/// The terminal plugin's instance `plugin` loaded (a reload, a restart in
/// place): the host resumes the kills decided and journalled before it, as
/// this computer's own, once the load is done. Never whatever call reaches
/// the new instance first (a remote view's render could be that, and
/// couldn't end a shell). A newer load meanwhile resumes its own.
pub fn terminal_loaded(plugin: &str, cx: &mut App) {
    if plugin != TERMINAL_PLUGIN {
        return;
    }
    let generation = terminal_generation(cx);
    cx.defer(move |cx| {
        if terminal_generation(cx) != generation {
            return;
        }
        // A terminal plugin that doesn't keep kills says it doesn't know
        // the method: nothing to resume.
        if let Err(err) = call_terminal(true, RESUME_KILLS, &[], cx) {
            log!("[closing] the terminal plugin's kills weren't resumed: {err}");
        }
    });
}

pub(super) fn terminal_generation(cx: &App) -> u64 {
    #[cfg(test)]
    if let Some(generation) = tests::fake_generation() {
        return generation;
    }
    registry::generation(TERMINAL_PLUGIN, cx)
}

/// A device was unpaired: its records go now.
pub(super) fn devices_changed(cx: &mut App) {
    closing(cx).synced = None;
    sync_devices(cx);
}

/// What pinning a terminal a view shows came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pinned {
    /// Saved, by the terminal plugin's instance of this generation.
    Saved(u64),
    /// No such terminal (yet): nothing to protect; asked again next time.
    Missing,
    /// Not saved, or the plugin couldn't be asked (busy, trapped, reloaded
    /// mid-call, the connection gone): the view's render fails, so the view
    /// ends (`ViewGone`) without showing the terminal. The computer may
    /// mount it again, which pins again.
    Unsaved,
}

/// Connection `conn`'s desktop view shows `process` in the terminal pane:
/// its device pins it.
pub(super) fn pin(conn: u64, process: &str, cx: &mut App) -> Pinned {
    let Some(device) = device_of(conn, cx) else { return Pinned::Unsaved };
    sync_devices(cx);
    let generation = terminal_generation(cx);
    let args = [device, process.to_owned()];
    match call_terminal(true, PIN, &args, cx).as_deref() {
        Ok("pinned") if generation != 0 && generation == terminal_generation(cx) => {
            Pinned::Saved(generation)
        }
        Ok("missing") => Pinned::Missing,
        _ => Pinned::Unsaved,
    }
}

/// After a successful [`proto::Request::TerminalAttach`]: the hold it gives,
/// for a connection granted closing, through a root mount of the built-in
/// terminal pane showing `process`. None otherwise, or with the device's
/// records full. An error when the terminal plugin couldn't save it: the
/// device's older hold, if any, is still its current one, so the attach
/// mustn't go on.
pub(super) fn hold(
    conn: u64,
    view: u64,
    process: &str,
    cx: &mut App,
) -> Result<Option<u64>, String> {
    if !may_close(conn, cx) || !terminal_builtin(cx) {
        return Ok(None);
    }
    let Some(context) = views::hold_context(conn, view, process, cx) else { return Ok(None) };
    let Ok(context) = serde_json::to_string(&context) else { return Ok(None) };
    let Some(device) = device_of(conn, cx) else { return Ok(None) };
    sync_devices(cx);
    let args = [device, process.to_owned(), context];
    // Only the plugin's explicit "no room" (empty) attaches without a
    // hold. Anything else that isn't a generation (a refused save, a
    // failed call, an answer not understood) may have left an older hold
    // current: the attach mustn't go on.
    match call_terminal(true, HOLD, &args, cx) {
        Ok(held) if held.is_empty() => Ok(None),
        Ok(held) => held.parse().map(Some).map_err(|err| {
            log!("[remote] the terminal plugin's hold “{held}” isn't a generation: {err}");
            HOLD_UNSAVED.to_owned()
        }),
        Err(err) => {
            log!("[remote] the terminal plugin couldn't give a hold: {err}");
            Err(HOLD_UNSAVED.into())
        }
    }
}

/// `Request::TerminalAttach`: attached, with the hold it gives. An attach
/// whose hold couldn't be saved is undone: the device's older right to
/// close the terminal is still its current one.
pub(super) fn attach(
    conn: u64,
    view: u64,
    process: &str,
    cx: &mut App,
) -> Result<proto::Response, String> {
    let handle = super::terminals::attach(conn, view, process, cx)?;
    match hold(conn, view, process, cx) {
        Ok(hold) => Ok(proto::Response::TerminalAttached { handle, hold }),
        Err(err) => {
            if let Err(gone) = super::terminals::detach(conn, handle, cx) {
                log!("[remote] undoing an attach whose hold wasn't saved: {gone}");
            }
            Err(err)
        }
    }
}

/// The token prefix of the terminal plugin's reaper rounds (its `REAP`).
const REAP_TIMER: &str = "reap:";

/// A timer `plugin`'s instance `serial` sets with `token` while a remote
/// view's input or render is being handled: if it's the built-in terminal
/// plugin's own reaper round, set by the built-in instance running now,
/// that serial. That round fires as this computer's own (the reaper ends
/// only what nothing protects), but only while that exact instance runs
/// ([`reaper_still`]). Any other timer keeps the remote provenance, so
/// what it sets off can't end a shell.
pub fn reaper_timer(plugin: &str, serial: u64, token: &str, cx: &App) -> Option<u64> {
    (plugin == TERMINAL_PLUGIN
        && token.starts_with(REAP_TIMER)
        && terminal_builtin_serial(cx) == Some(serial))
    .then_some(serial)
}

/// Whether the built-in terminal instance `serial` that set a reaper
/// timer is still the one running as `plugin`.
pub fn reaper_still(plugin: &str, serial: u64, cx: &App) -> bool {
    plugin == TERMINAL_PLUGIN && terminal_builtin_serial(cx) == Some(serial)
}

/// The serial of the terminal plugin's running instance, if it's the
/// built-in.
fn terminal_builtin_serial(cx: &App) -> Option<u64> {
    #[cfg(test)]
    if let Some(builtin) = tests::fake_builtin() {
        return builtin.then(tests::fake_serial);
    }
    let registry = cx.try_global::<registry::PluginRegistry>()?;
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let entry = registry.active(TERMINAL_PLUGIN, config)?;
    (entry.origin == registry::Origin::Builtin).then_some(entry.serial).flatten()
}

/// What an attach whose hold couldn't be given is told.
const HOLD_UNSAVED: &str = "The terminal couldn't be attached: its session couldn't be saved.";

/// What the terminal plugin found for a close before deciding.
enum Found {
    Stored(CloseOutcome, Option<RetainedWhy>),
    Mismatch,
    Hold(u64, String),
    NoHold,
}

fn parse_found(text: &str) -> Option<Found> {
    if let Some(rest) = text.strip_prefix("stored ") {
        let proto::Response::TerminalClosed { outcome, why } = closed(rest)? else { return None };
        return Some(Found::Stored(outcome, why));
    }
    if text == "mismatch" {
        return Some(Found::Mismatch);
    }
    if text == "none" {
        return Some(Found::NoHold);
    }
    let (head, context) = text.strip_prefix("hold ")?.split_once('\n')?;
    Some(Found::Hold(head.parse().ok()?, context.to_owned()))
}

/// The plugin's `<outcome> <why>` as the protocol's answer.
fn closed(text: &str) -> Option<proto::Response> {
    let (outcome, why) = text.split_once(' ').unwrap_or((text, ""));
    let outcome = match outcome {
        "closed" => CloseOutcome::Closed,
        "retained" => CloseOutcome::Retained,
        "not_offered" => CloseOutcome::NotOffered,
        "stale" => CloseOutcome::Stale,
        _ => return None,
    };
    let why = match why.trim() {
        "shown" => Some(RetainedWhy::Shown),
        "held" => Some(RetainedWhy::Held),
        "unsure" => Some(RetainedWhy::Unsure),
        _ => None,
    };
    Some(proto::Response::TerminalClosed { outcome, why })
}

/// `Request::TerminalClose`, decided (and recorded) or refused with
/// nothing changed.
pub(super) fn close(conn: u64, asked: &Asked, cx: &mut App) -> Result<proto::Response, String> {
    let device = device_of(conn, cx).ok_or(errors::GONE)?;
    // 1. Bounds.
    if !wire::valid_close_id(&asked.close)
        || asked.process.is_empty()
        || asked.process.len() > wire::MAX_PROCESS
        || asked.boot.len() > wire::MAX_PROCESS
    {
        return stop(&device, Err(errors::MALFORMED.into()), cx);
    }
    // 2. The connection.
    if !may_close(conn, cx) {
        return stop(&device, Err(errors::NOT_GRANTED.into()), cx);
    }
    sync_devices(cx);
    let args = [
        "check".to_owned(),
        device.clone(),
        asked.close.clone(),
        asked.process.clone(),
        asked.generation.to_string(),
        asked.boot.clone(),
    ];
    let found = match call_terminal(true, CLOSE, &args, cx) {
        Ok(text) => parse_found(&text).ok_or("The terminal plugin's answer wasn't understood.")?,
        Err(err) => return stop(&device, Err(err), cx),
    };
    // 3. Decided already: the same answer, whatever has changed since.
    let context = match found {
        Found::Stored(outcome, why) => {
            return stop(&device, Ok(proto::Response::TerminalClosed { outcome, why }), cx);
        }
        Found::Mismatch => return stop(&device, Err(errors::MISMATCH.into()), cx),
        // 4. This computer's run.
        _ if asked.boot != crate::handoff::boot_id() => {
            return stop(&device, Err(errors::RESTARTED.into()), cx);
        }
        // 5. The device's current hold.
        Found::Hold(generation, context) if generation == asked.generation => context,
        Found::Hold(..) | Found::NoHold => return stop(&device, Err(errors::STALE.into()), cx),
    };
    // 6. It decides from here, in its hold's reserved record. 7. Live
    // access to the exact pane it attached through.
    let access = live_access(conn, &asked.process, &context, cx);
    // 8. The layout, only for a close that may end the shell.
    let membership = if access {
        membership::query(&[("", asked.process.as_str())], cx)
            .first()
            .copied()
            .unwrap_or(Membership::Unsure)
    } else {
        Membership::Unsure
    };
    let viewers = views::terminal_viewers(&asked.process, cx);
    let remote = cx.global::<Remote>();
    let own = viewers.iter().any(|c| remote.conns.get(c).is_some_and(|c| c.device == device));
    let flag = |b: bool| if b { "1" } else { "0" }.to_owned();
    // 9. The plugin's rules, recorded with the hold spent.
    let args = [
        "decide".to_owned(),
        device,
        asked.close.clone(),
        asked.process.clone(),
        asked.generation.to_string(),
        asked.boot.clone(),
        if access { "ok" } else { "denied" }.to_owned(),
        membership::word(membership).to_owned(),
        flag(!viewers.is_empty()),
        flag(own),
    ];
    let decided = call_terminal(false, CLOSE, &args, cx)?;
    if decided == "stale" {
        return Err(errors::STALE.into());
    }
    closed(&decided).ok_or_else(|| "The terminal plugin's answer wasn't understood.".into())
}

/// Step 7: the hold's context still resolves to the built-in terminal
/// pane, connection `conn` could mount it again now by every check a mount
/// goes by, and it may use terminals.
fn live_access(conn: u64, process: &str, context: &str, cx: &App) -> bool {
    let Ok(context) = serde_json::from_str::<views::HoldContext>(context) else { return false };
    let terminals = cx
        .try_global::<Remote>()
        .and_then(|r| r.conns.get(&conn))
        .is_some_and(|c| c.granted.terminals);
    terminals
        && views::terminal_pane(&context.plugin, &context.surface, &context.reference)
            == Some(process)
        && terminal_builtin_for(Some(&context.reference), cx)
        && may_mount_again(conn, &context, cx)
}

fn may_mount_again(conn: u64, context: &views::HoldContext, cx: &App) -> bool {
    #[cfg(test)]
    if let Some(may) = tests::fake_mount() {
        return may;
    }
    views::may_mount_again(conn, context, cx)
}

/// `Request::TerminalCloseStatus`: the recorded answer, or `unknown`.
/// Never decides.
pub(super) fn status(conn: u64, close: &str, cx: &mut App) -> Result<proto::Response, String> {
    let device = device_of(conn, cx).ok_or(errors::GONE)?;
    if !wire::valid_close_id(close) {
        return stop(&device, Err(errors::MALFORMED.into()), cx);
    }
    if !may_close(conn, cx) {
        return stop(&device, Err(errors::NOT_GRANTED.into()), cx);
    }
    // A status never decides: over the limit, the plugin isn't asked.
    if limited(&device, cx) {
        return Err(errors::RATE.into());
    }
    let args = ["status".to_owned(), device.clone(), close.to_owned()];
    let answer =
        call_terminal(true, CLOSE, &args, cx).and_then(|text| match text.strip_prefix("stored ") {
            Some(rest) => closed(rest).ok_or_else(|| errors::UNKNOWN.to_owned()),
            None => Err(errors::UNKNOWN.to_owned()),
        });
    stop(&device, answer, cx)
}

// ---- This computer's own closes ------------------------------------------------------

/// This computer's trusted layout closed `terminal:<process>` on its
/// user's direct input (the captured close signal,
/// `layout_close::local_closed`). It settles for
/// [`LOCAL_SETTLE`], watched ([`local_batch`], [`local_answers`]), then
/// the terminal plugin decides: it ends only a terminal a computer showed
/// when nothing needs it any more. One no computer has shown is the
/// plugin's ordinary reaper's.
/// `serial`: the layout instance its authorization was issued to; a
/// switch or reload of the layout meanwhile cancels it for good.
pub fn local_closed(process: &str, serial: u64, cx: &mut App) {
    let state = closing(cx);
    state.next_local += 1;
    let id = state.next_local;
    if state.local.iter().filter(|l| !l.cancelled).count() >= MAX_LOCAL
        && let Some(oldest) = state.local.iter_mut().find(|l| !l.cancelled)
    {
        oldest.cancelled = true;
    }
    state.local.push(LocalClose { id, process: process.to_owned(), serial, cancelled: false });
    let provenance = crate::plugins::provenance::Captured::LOCAL;
    cx.spawn(async move |cx| {
        provenance
            .within(async move {
                cx.background_executor().timer(LOCAL_SETTLE).await;
                cx.update(|cx| settle_local(id, cx));
            })
            .await
    })
    .detach();
}

/// This computer's closes still settling, oldest
/// first, for the shared membership batch to ask about first.
pub fn local_batch(cx: &App) -> Vec<String> {
    cx.try_global::<Closing>()
        .map(|c| c.local.iter().filter(|l| !l.cancelled).map(|l| l.process.clone()).collect())
        .unwrap_or_default()
}

/// What the layout answered for the settling closes it
/// asked about (`asked`, with `answers` in the same order). Any that
/// weren't asked, or came back anything but `no`, are cancelled for good:
/// the shell parks.
pub fn local_answers(asked: &[String], answers: &[Membership], cx: &mut App) {
    let whole = asked.len() == answers.len();
    for local in closing(cx).local.iter_mut().filter(|l| !l.cancelled) {
        let answer = asked.iter().position(|p| *p == local.process).and_then(|i| answers.get(i));
        if !whole || answer != Some(&Membership::No) {
            local.cancelled = true;
        }
    }
}

/// A call into the trusted layout just completed: the closes settling are
/// asked about again, in the one query the event makes
/// (`computers::term_close::layout_invoked`, which asks about this
/// computer's closes first and then those waiting for paired computers),
/// and any it has again (or can't say) are cancelled. Nothing waiting: no query.
pub fn watch_local(cx: &mut App) {
    // Closes issued to another layout instance first: they're off for
    // good, so the batch doesn't ask about them.
    cancel_other_layouts(cx);
    crate::computers::term_close::layout_invoked(cx);
}

/// Settling closes issued to a layout instance that isn't the trusted
/// layout now (switched, reloaded, gone) are cancelled for good: another
/// instance's membership says nothing of what that one meant.
fn cancel_other_layouts(cx: &mut App) {
    let serial = membership::layout_serial(cx);
    for local in &mut closing(cx).local {
        if serial != Some(local.serial) {
            local.cancelled = true;
        }
    }
}

/// Which layout this computer's window runs now ([`LayoutIdentity`];
/// `None` serial: none trusted). A change of
/// either cancels the closes settling ([`layout_selection_changed`]).
pub fn layout_identity(cx: &App) -> LayoutIdentity {
    let picked = cx.global::<crate::plugins::config::UiConfig>().layout.clone();
    let runs =
        cx.try_global::<registry::PluginRegistry>().and_then(|_| registry::current_layout(cx));
    (picked, runs, membership::layout_serial(cx))
}

/// The layout picked in the settings, the one that runs, and the trusted
/// layout's instance serial.
pub type LayoutIdentity = (Option<String>, Option<String>, Option<u64>);

/// Whether any of this computer's own closes is still settling.
pub fn settling(cx: &App) -> bool {
    cx.try_global::<Closing>().is_some_and(|c| c.local.iter().any(|l| !l.cancelled))
}

/// The layout selection changed (`config::update`): every close settling
/// is cancelled for good, whichever layout is selected by the time it
/// settles (even the same instance again).
pub fn layout_selection_changed(cx: &mut App) {
    if settling(cx) {
        for local in &mut closing(cx).local {
            local.cancelled = true;
        }
    }
}

/// Settle `id` is up: decided now, with the layout asked again.
fn settle_local(id: u64, cx: &mut App) {
    cancel_other_layouts(cx);
    let local = &mut closing(cx).local;
    let Some(at) = local.iter().position(|l| l.id == id) else { return };
    let LocalClose { process, cancelled, .. } = local.remove(at);
    let verdict = if cancelled {
        "cancel"
    } else {
        let asked = membership::query(&[("", process.as_str())], cx);
        membership::word(asked.first().copied().unwrap_or(Membership::Unsure))
    };
    let remote_live = !views::terminal_viewers(&process, cx).is_empty();
    sync_devices(cx);
    let args = [process, verdict.to_owned(), if remote_live { "1" } else { "0" }.to_owned()];
    if let Err(err) = call_terminal(true, LOCAL_CLOSED, &args, cx) {
        log!("[remote] couldn't settle this computer's close of a terminal: {err}");
    }
}

#[cfg(test)]
#[path = "closing_tests.rs"]
mod tests;
