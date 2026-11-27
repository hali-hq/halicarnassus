//! The client's state machine, sans IO: it takes what happened (a socket
//! opened, a frame came, a timer fired, the user asked for something) and
//! says what to do about it as [`Effect`]s, which the platform carries out.
//! Nothing here blocks, sleeps or touches a socket, so tests drive it with a
//! script.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use futures_channel::oneshot;
use hal_remote_proto::secure::{self, Channel, ClientHandshake};
use hal_remote_proto::{self as proto, ClientMessage, Event, ReplyResult, Request, Response};

use crate::transcript::{Applied, RawPatch, Transcript};
use crate::views::{ConnectionState, NotificationInfo, ProjectInfo, ThreadInfo, TranscriptPatch};
use crate::{ClientError, Secret};

/// Items asked for when a thread opens.
pub(crate) const OPEN_ITEMS: u32 = 60;
/// Items asked for per scroll back.
pub(crate) const EARLIER_ITEMS: u32 = 60;
/// The most a reopen asks for, however far back the user had scrolled.
const REOPEN_MAX: usize = 1000;
/// How long the socket, handshake and hello may take before giving up on them.
pub(crate) const HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
/// Why pairing stopped when the user said the codes differ.
const PAIRING_CANCELLED: &str = "Pairing cancelled";
/// Why pairing stopped when nobody confirmed it in time.
const PAIRING_TIMED_OUT: &str =
    "Pairing wasn't confirmed in time. Show a new code on your Mac and scan again.";
/// How long pairing waits for the user to click Allow on the Mac.
pub(crate) const PAIRING_TIMEOUT_MS: u64 = 5 * 60_000;
/// Why pairing stopped once its code was used up.
const PAIRING_INTERRUPTED: &str =
    "Pairing was interrupted. Show a new code on your Mac and scan again.";
/// What to tell the user when whatever answered isn't their Mac.
const IMPOSTOR: &str = "Something other than your Mac answered: is Tailscale on?";
/// Wait before reconnect attempt `n` (from 1); the last repeats.
const BACKOFF_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];

/// How long a message or new thread may wait for the connection, from when
/// it was made. The Mac remembers ops for ten minutes: past that, one sent
/// before (its reply lost) could run again, and a message that never went
/// shouldn't reach an agent long after the user moved on.
pub(crate) const HOLD_MS: u64 = 9 * 60_000;
/// The most messages and new threads waiting at once.
pub(crate) const MAX_HELD: usize = 20;

/// A message or new thread with an op: it may wait for the connection.
#[derive(Debug)]
pub(crate) struct Held {
    op: String,
    request: Request,
    responder: Responder,
    /// When it was made ([`Clock`]).
    since_ms: u64,
    /// It went out (its frames were handed to the socket) at least once: the
    /// Mac may have run it, so it can't be cancelled, only sent again with
    /// the same op for the Mac to recognise.
    sent: bool,
}

/// Wall-clock milliseconds, a closure so tests can set the time. Wall time
/// rather than a monotonic clock: it counts the phone's sleep, which the
/// hold's limit must.
pub(crate) struct Clock(pub(crate) Box<dyn Fn() -> u64 + Send>);

impl Clock {
    pub(crate) fn system() -> Self {
        Clock(Box::new(|| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            now.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        }))
    }

    fn now(&self) -> u64 {
        (self.0)()
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clock")
    }
}

fn op_of(request: &Request) -> Option<&str> {
    match request {
        Request::NewThread(new) => new.op.as_deref(),
        Request::Send { op, .. } => op.as_deref(),
        _ => None,
    }
}

/// Where a reply goes.
pub(crate) type Responder = oneshot::Sender<Result<Response, ClientError>>;

/// What the platform must do.
#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    /// Open a WebSocket to `url`; report on it as connection `conn`.
    Open { conn: u64, url: String },
    /// Send a binary frame on connection `conn`.
    Send { conn: u64, frame: Vec<u8> },
    /// Close connection `conn`; its later reports are ignored.
    Close { conn: u64 },
    /// Call back with `timer` after `delay_ms`, replacing any earlier timer.
    SetTimer { timer: u64, delay_ms: u64 },
    /// Pairing worked: keep `device_id` and `token` for `host` (and show
    /// `host_name`).
    Paired { host: String, device_id: String, token: Arc<Secret>, host_name: String },
    /// Something changed: take the changes.
    Wake,
}

/// The secret this device's connections are keyed by. Neither is ever sent:
/// it keys the Noise handshake ([`secure`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Credentials {
    /// What an earlier pairing returned.
    Device { device_id: String, token: Arc<Secret> },
    /// The one-time code from a pairing link.
    PairingCode { code: Arc<Secret> },
}

impl Credentials {
    fn secret(&self) -> &str {
        match self {
            Credentials::Device { token, .. } => token.text(),
            Credentials::PairingCode { code } => code.text(),
        }
    }
}

#[derive(Debug)]
struct Server {
    /// `<name>:<port>`.
    host: String,
    credentials: Credentials,
}

#[derive(Debug, PartialEq)]
enum Phase {
    Unpaired,
    Paused,
    Refused(String),
    /// The socket is being opened.
    Opening,
    /// Open; the opening frame is out, waiting for the Mac's reply.
    Handshaking,
    /// The Mac proved itself; the hello is out. When pairing, the
    /// comparison the user has to confirm on both sides.
    Greeting {
        pairing: Option<Comparison>,
    },
    Ready {
        host_name: String,
        host_version: String,
    },
    /// Waiting `delay_ms` to try again.
    Waiting {
        delay_ms: u64,
        error: String,
        /// The (unauthenticated) refusal said this device isn't known.
        unknown_device: bool,
    },
}

/// Pairing's numeric comparison: the code both sides show, whether the user
/// said it matches here, and the Mac's welcome if it came first. The welcome
/// counts only once the user confirmed: a man in the middle who knows the
/// pairing code could otherwise send one without the Mac's Allow.
#[derive(Debug, PartialEq)]
struct Comparison {
    code: String,
    confirmed: bool,
    held: Option<proto::Welcome>,
    /// Events that came after the held welcome (the Mac's projects and
    /// threads): applied with it.
    held_events: Vec<Event>,
}

/// The most events kept behind a held welcome before the connection is
/// given up on (a real Mac sends its projects and threads, then waits).
const MAX_HELD_EVENTS: usize = 10_000;

/// What a request's reply is for.
#[derive(Debug)]
enum Pending {
    Hello,
    Open {
        thread: String,
    },
    Earlier {
        thread: String,
    },
    /// Someone waits on it, or nobody does (`None`: a close, say).
    Call(Option<Responder>),
    /// A request with an `op` id: sent again, op and all, after a reconnect
    /// rather than failed, so it happens once.
    Retry(Box<Held>),
}

/// Changes the app hasn't taken yet.
#[derive(Debug, Default)]
struct Dirty {
    connection: bool,
    projects: bool,
    threads: BTreeSet<String>,
    removed: BTreeSet<String>,
}

/// Everything that changed since the app last took changes.
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct Changes {
    pub connection: Option<ConnectionState>,
    /// Every project, when any changed.
    pub projects: Option<Vec<ProjectInfo>>,
    /// Threads added or changed.
    pub threads: Vec<ThreadInfo>,
    /// Threads gone (deleted, archived, or the app unpaired).
    pub removed_threads: Vec<String>,
    /// Open threads whose transcripts changed.
    pub transcripts: Vec<TranscriptPatch>,
    pub notifications: Vec<NotificationInfo>,
}

#[derive(Debug)]
pub(crate) struct Session {
    device_name: String,
    mode: proto::Mode,
    server: Option<Server>,
    phase: Phase,
    /// The handshake under way, between the opening frame and the reply.
    handshake: Option<ClientHandshake>,
    /// The encrypted channel, once the Mac proved itself.
    channel: Option<Channel>,
    /// Requests with ops waiting for a connection to go (again) on, oldest
    /// first.
    resend: Vec<Held>,
    clock: Clock,
    /// The Mac answered this pairing code's opening, which uses it up: a
    /// dropped connection can't be retried with it.
    code_spent: bool,
    /// The current socket's id; 0 when there's none. Reports from others are stale.
    conn: u64,
    next_conn: u64,
    /// The timer that counts; earlier ones are stale.
    timer: u64,
    /// Failed connects in a row.
    attempt: u32,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    projects: Vec<proto::Project>,
    threads: HashMap<String, proto::ThreadSummary>,
    /// Threads the app shows, and their transcripts.
    open: HashMap<String, Transcript>,
    notifications: Vec<NotificationInfo>,
    dirty: Dirty,
    /// A [`Effect::Wake`] is out that the app hasn't answered.
    woken: bool,
    effects: Vec<Effect>,
}

impl Session {
    pub(crate) fn new(device_name: String, mode: proto::Mode) -> Self {
        Self::with_clock(device_name, mode, Clock::system())
    }

    pub(crate) fn with_clock(device_name: String, mode: proto::Mode, clock: Clock) -> Self {
        Session {
            clock,
            device_name,
            mode,
            server: None,
            phase: Phase::Unpaired,
            handshake: None,
            channel: None,
            resend: Vec::new(),
            code_spent: false,
            conn: 0,
            next_conn: 0,
            timer: 0,
            attempt: 0,
            next_id: 0,
            pending: HashMap::new(),
            projects: Vec::new(),
            threads: HashMap::new(),
            open: HashMap::new(),
            notifications: Vec::new(),
            dirty: Dirty { connection: true, ..Dirty::default() },
            woken: false,
            effects: Vec::new(),
        }
    }

    /// The effects to carry out, in order.
    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    // -----------------------------------------------------------------------
    // The connection

    /// Talk to `host` (`<name>:<port>`) from now on, and connect.
    pub(crate) fn set_server(&mut self, host: String, credentials: Credentials) {
        let host = host.trim_end_matches('/').to_owned();
        if matches!(credentials, Credentials::PairingCode { .. }) {
            // Nothing waits through a pairing: it may end with another Mac,
            // or none.
            self.close_socket();
            self.fail_pending();
            self.fail_resend();
        }
        if self.server.as_ref().is_some_and(|s| s.host != host) {
            // Another Mac: nothing the last one said applies, and nothing
            // waiting for this one may go to it. (`fail_pending` first: it
            // moves requests with ops into `resend`.)
            self.close_socket();
            self.fail_pending();
            self.fail_resend();
            self.clear_data();
        }
        self.server = Some(Server { host, credentials });
        self.code_spent = false;
        self.connect();
    }

    /// Forget the Mac: disconnect and drop everything it sent.
    pub(crate) fn forget(&mut self) {
        self.disconnect(Phase::Unpaired);
        self.fail_resend();
        self.server = None;
        self.clear_data();
    }

    /// Disconnect until [`Session::resume`] (the app went to the background).
    pub(crate) fn pause(&mut self) {
        if self.server.is_some() && !matches!(self.phase, Phase::Refused(_) | Phase::Paused) {
            self.disconnect(Phase::Paused);
        }
    }

    pub(crate) fn resume(&mut self) {
        self.expire_held();
        if self.phase == Phase::Paused {
            self.attempt = 0;
            self.connect();
        }
    }

    /// Try now rather than when the backoff ends (the network came back).
    pub(crate) fn retry_now(&mut self) {
        if matches!(self.phase, Phase::Waiting { .. }) {
            self.connect();
        }
    }

    /// The socket opened: start the handshake.
    pub(crate) fn on_open(&mut self, conn: u64) {
        if conn != self.conn || self.phase != Phase::Opening {
            return;
        }
        let Some(server) = &self.server else { return };
        let auth = match &server.credentials {
            Credentials::Device { device_id, .. } => {
                secure::Auth::Device { device_id: device_id.clone() }
            }
            Credentials::PairingCode { .. } => secure::Auth::Pair,
        };
        match ClientHandshake::start(auth, server.credentials.secret()) {
            Ok((handshake, frame)) => {
                self.handshake = Some(handshake);
                self.effects.push(Effect::Send { conn, frame });
                self.phase = Phase::Handshaking;
            }
            Err(error) => {
                self.close_socket();
                self.lost(format!("Couldn't start a secure connection: {error}"));
            }
        }
    }

    /// The socket closed or failed (`error` says why, when it does).
    pub(crate) fn on_closed(&mut self, conn: u64, error: Option<String>) {
        if conn != self.conn || conn == 0 {
            return;
        }
        self.conn = 0;
        self.handshake = None;
        self.channel = None;
        let error = error.unwrap_or_else(|| "The Mac closed the connection".to_owned());
        self.lost(error);
    }

    pub(crate) fn on_timer(&mut self, timer: u64) {
        // While anything is held there's no connection, so a reconnect timer
        // is running (every 30 s at most): it checks the hold's limit too.
        self.expire_held();
        if timer != self.timer {
            return;
        }
        match &self.phase {
            Phase::Waiting { .. } => self.connect(),
            Phase::Greeting { pairing: Some(_) } => self.refuse(PAIRING_TIMED_OUT.to_owned()),
            Phase::Opening | Phase::Handshaking | Phase::Greeting { .. } => {
                self.close_socket();
                self.lost("The Mac didn't answer".to_owned());
            }
            Phase::Unpaired | Phase::Paused | Phase::Refused(_) | Phase::Ready { .. } => {}
        }
    }

    /// A binary frame: the handshake's reply, then sealed messages.
    pub(crate) fn on_binary(&mut self, conn: u64, frame: &[u8]) {
        if conn != self.conn || conn == 0 {
            return;
        }
        if let Some(handshake) = self.handshake.take() {
            return match handshake.finish(frame) {
                Ok((channel, reveal)) => self.secured(channel, reveal),
                // Whatever answered doesn't know the secret: tell it nothing.
                Err(_) => {
                    self.close_socket();
                    self.lost(IMPOSTOR.to_owned());
                }
            };
        }
        let Some(channel) = &mut self.channel else { return };
        match channel.open_json::<proto::ServerMessage>(frame) {
            Ok(Some(proto::ServerMessage::Reply { id, result })) => self.reply(id, result),
            // Only once welcomed: while pairing, the peer has so far shown
            // only that it knows the code. After a welcome held for the
            // user's comparison, they wait with it.
            Ok(Some(proto::ServerMessage::Event(event))) if self.ready() => self.event(event),
            Ok(Some(proto::ServerMessage::Event(event))) => self.hold_event(event),
            Ok(None) => {}
            Err(error) => {
                self.close_socket();
                self.lost(format!("The connection to the Mac broke ({error})"));
            }
        }
    }

    /// A text frame: only ever a refusal, sent instead of the handshake's
    /// reply. Unauthenticated (anything could send one), so it's shown and
    /// retried, and the credentials stay.
    pub(crate) fn on_text(&mut self, conn: u64, text: &str) {
        if conn != self.conn || conn == 0 {
            return;
        }
        let refusal = self.handshake.is_some().then(|| secure::read_refusal(text)).flatten();
        self.close_socket();
        match refusal {
            // No code on offer (expired, or used): only a new one helps.
            Some(refusal)
                if refusal.reason == secure::RefusalReason::NoPairing && self.pairing() =>
            {
                self.refuse(PAIRING_INTERRUPTED.to_owned());
            }
            Some(refusal) => {
                let unknown_device = refusal.reason == secure::RefusalReason::UnknownDevice;
                self.lost_with(refusal.message, unknown_device);
            }
            None => self.lost("The Mac sent something this app doesn't understand".to_owned()),
        }
    }

    /// The Mac proved itself: reveal this side's nonce (so both can show the
    /// pairing code), then say hello, sealed.
    fn secured(&mut self, channel: Channel, reveal: Vec<u8>) {
        let pairing = self.pairing();
        self.code_spent = pairing;
        let comparison = channel.pairing_code().filter(|_| pairing).map(|code| Comparison {
            code: code.to_owned(),
            confirmed: false,
            held: None,
            held_events: Vec::new(),
        });
        self.channel = Some(channel);
        self.effects.push(Effect::Send { conn: self.conn, frame: reveal });
        let hello = Request::Hello {
            protocol: proto::PROTOCOL,
            mode: self.mode,
            device_name: pairing.then(|| self.device_name.clone()),
        };
        self.send(hello, Pending::Hello);
        if pairing {
            // The user compares codes and clicks Allow on the Mac: give them time.
            self.set_timer(PAIRING_TIMEOUT_MS);
        }
        self.set_phase(Phase::Greeting { pairing: comparison });
    }

    fn connect(&mut self) {
        let Some(server) = &self.server else { return };
        let url = proto::ws_url(&server.host);
        self.close_socket();
        // Replies to the old socket's requests won't come.
        self.fail_pending();
        self.next_conn += 1;
        self.conn = self.next_conn;
        self.effects.push(Effect::Open { conn: self.conn, url });
        self.set_timer(HANDSHAKE_TIMEOUT_MS);
        self.set_phase(Phase::Opening);
    }

    fn close_socket(&mut self) {
        self.handshake = None;
        self.channel = None;
        if self.conn != 0 {
            self.effects.push(Effect::Close { conn: self.conn });
            self.conn = 0;
        }
    }

    fn disconnect(&mut self, phase: Phase) {
        self.close_socket();
        self.timer += 1;
        self.fail_pending();
        self.set_phase(phase);
    }

    /// The connection went away by itself: try again after a while.
    fn lost(&mut self, error: String) {
        self.lost_with(error, false);
    }

    fn lost_with(&mut self, error: String, unknown_device: bool) {
        if self.code_spent && self.pairing() {
            // The Mac used the code up when it answered: retrying can't work.
            return self.refuse(PAIRING_INTERRUPTED.to_owned());
        }
        self.fail_pending();
        self.attempt = self.attempt.saturating_add(1);
        let step = usize::try_from(self.attempt).unwrap_or(usize::MAX).min(BACKOFF_MS.len()) - 1;
        let delay_ms = BACKOFF_MS[step];
        self.set_timer(delay_ms);
        self.set_phase(Phase::Waiting { delay_ms, error, unknown_device });
    }

    /// The Mac turned this device away: stop until the app pairs again.
    fn refuse(&mut self, message: String) {
        self.close_socket();
        self.timer += 1;
        self.fail_pending();
        self.fail_resend();
        for t in self.open.values_mut() {
            t.fail_if_unloaded(&message);
        }
        self.set_phase(Phase::Refused(message));
    }

    fn set_timer(&mut self, delay_ms: u64) {
        self.timer += 1;
        self.effects.push(Effect::SetTimer { timer: self.timer, delay_ms });
    }

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.dirty.connection = true;
        self.wake();
    }

    fn fail_pending(&mut self) {
        // In the order they were sent, so held requests go again in it.
        let mut pending: Vec<_> = self.pending.drain().collect();
        pending.sort_by_key(|(id, _)| *id);
        for (_, pending) in pending {
            match pending {
                Pending::Call(Some(responder)) => {
                    let _ = responder.send(Err(ClientError::Disconnected));
                }
                // Reopened, and asked again if the user scrolls, after a reconnect.
                Pending::Earlier { thread } => {
                    if let Some(t) = self.open.get_mut(&thread) {
                        t.fail("The connection was lost".to_owned());
                        self.wake();
                    }
                }
                // Kept to go again, with its op, once connected.
                Pending::Retry(held) => self.resend.push(*held),
                Pending::Hello | Pending::Open { .. } | Pending::Call(None) => {}
            }
        }
    }

    /// Give up on requests waiting to be sent again (the Mac refused this
    /// device, or it's another Mac now).
    fn fail_resend(&mut self) {
        for held in self.resend.drain(..) {
            let _ = held.responder.send(Err(ClientError::Disconnected));
        }
    }

    /// Fail what has waited past [`HOLD_MS`].
    fn expire_held(&mut self) {
        let now = self.clock.now();
        let (old, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.resend)
            .into_iter()
            .partition(|held| now.saturating_sub(held.since_ms) >= HOLD_MS);
        self.resend = keep;
        for held in old {
            // One that went out may have run: say so rather than "not sent".
            let error = if held.sent { ClientError::Unconfirmed } else { ClientError::Expired };
            let _ = held.responder.send(Err(error));
        }
    }

    /// Cancel a held request by its op, if it hasn't gone to the Mac. One
    /// that went (and lost its reply) stays held: it goes again with its op,
    /// and the Mac answers it without running it twice.
    pub(crate) fn cancel_held(&mut self, op: &str) -> Result<(), ClientError> {
        let at = self.resend.iter().position(|held| held.op == op && !held.sent);
        let held = at.map(|at| self.resend.remove(at)).ok_or(ClientError::AlreadySent)?;
        let _ = held.responder.send(Err(ClientError::Cancelled));
        Ok(())
    }

    /// Messages and new threads not yet answered: waiting, or sent.
    fn held_count(&self) -> usize {
        let sent = self.pending.values().filter(|p| matches!(p, Pending::Retry(_))).count();
        self.resend.len() + sent
    }

    /// Drop everything the last Mac said, open threads included: their ids
    /// mean nothing to another Mac, and after forgetting nothing is shown.
    fn clear_data(&mut self) {
        self.open.clear();
        self.notifications.clear();
        self.projects.clear();
        self.dirty.projects = true;
        for id in self.threads.drain().map(|(id, _)| id) {
            self.dirty.threads.remove(&id);
            self.dirty.removed.insert(id);
        }
        self.wake();
    }

    // -----------------------------------------------------------------------
    // Requests

    /// Send `request`; the reply goes to `responder`. A message or new
    /// thread (one with an op) made while disconnected waits for the
    /// connection, as a paired device only, up to [`HOLD_MS`] and
    /// [`MAX_HELD`]. Anything else fails at once when not connected: the
    /// user should see that.
    pub(crate) fn call(
        &mut self,
        request: Request,
        responder: Option<Responder>,
    ) -> Result<(), ClientError> {
        let (op, responder) = match (op_of(&request).map(str::to_owned), responder) {
            (Some(op), Some(responder)) => (op, responder),
            (_, responder) => {
                if !self.ready() {
                    return Err(ClientError::NotConnected);
                }
                self.send(request, Pending::Call(responder));
                return Ok(());
            }
        };
        if !self.ready() && !self.can_hold() {
            return Err(ClientError::NotConnected);
        }
        if self.held_count() >= MAX_HELD {
            return Err(ClientError::TooManyWaiting);
        }
        let held = Held { op, request, responder, since_ms: self.clock.now(), sent: false };
        if self.ready() {
            self.send(held.request.clone(), Pending::Retry(Box::new(held)));
        } else {
            self.resend.push(held);
        }
        Ok(())
    }

    /// A connection is coming that requests may wait for: as a paired
    /// device (never while pairing), not unpaired or refused.
    fn can_hold(&self) -> bool {
        matches!(self.server.as_ref().map(|s| &s.credentials), Some(Credentials::Device { .. }))
            && !matches!(self.phase, Phase::Unpaired | Phase::Refused(_))
    }

    /// Connecting with a pairing code rather than as a paired device.
    fn pairing(&self) -> bool {
        matches!(
            self.server.as_ref().map(|s| &s.credentials),
            Some(Credentials::PairingCode { .. })
        )
    }

    fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
    }

    /// Seal and send a request. Only once there's a channel: everything
    /// after the handshake is encrypted.
    fn send(&mut self, request: Request, pending: Pending) {
        self.next_id += 1;
        let id = self.next_id;
        let Some(channel) = &mut self.channel else { return self.hold(pending) };
        match channel.seal_json(&ClientMessage { id, request }) {
            Ok(frames) => {
                let conn = self.conn;
                self.effects.extend(frames.into_iter().map(|frame| Effect::Send { conn, frame }));
                let pending = match pending {
                    Pending::Retry(mut held) => {
                        held.sent = true;
                        Pending::Retry(held)
                    }
                    pending => pending,
                };
                self.pending.insert(id, pending);
            }
            Err(error) => {
                self.hold(pending);
                self.close_socket();
                self.lost(format!("Couldn't send to the Mac ({error})"));
            }
        }
    }

    /// A request that couldn't go out: one with an op waits for the next
    /// connection; others fail (their responder drops, which reads as
    /// disconnected).
    fn hold(&mut self, pending: Pending) {
        if let Pending::Retry(held) = pending {
            self.resend.push(*held);
        }
    }

    fn hold_event(&mut self, event: Event) {
        let Phase::Greeting { pairing: Some(c) } = &mut self.phase else { return };
        if c.held.is_none() {
            return;
        }
        if c.held_events.len() >= MAX_HELD_EVENTS {
            return self.refuse(PAIRING_INTERRUPTED.to_owned());
        }
        c.held_events.push(event);
    }

    /// The user compared the pairing codes. `matches`: they're the same, so
    /// the Mac's welcome (now or when it comes) completes pairing. Otherwise
    /// stop: something else may be in the middle, and the code is spent.
    pub(crate) fn confirm_pairing(&mut self, matches: bool) {
        let Phase::Greeting { pairing: Some(comparison) } = &mut self.phase else { return };
        if !matches {
            return self.refuse(PAIRING_CANCELLED.to_owned());
        }
        comparison.confirmed = true;
        let events = std::mem::take(&mut comparison.held_events);
        match comparison.held.take() {
            Some(welcome) => {
                self.welcome(welcome);
                if self.ready() {
                    for event in events {
                        self.event(event);
                    }
                }
            }
            None => {
                self.dirty.connection = true;
                self.wake();
            }
        }
    }

    /// Show a thread: get the end of its transcript and follow it. Again for
    /// one already open: the app gets all of it again.
    pub(crate) fn open_thread(&mut self, thread: String) {
        if self.open.contains_key(&thread) {
            if let Some(t) = self.open.get_mut(&thread) {
                *t = Transcript::new();
            }
        } else {
            self.open.insert(thread.clone(), Transcript::new());
        }
        self.wake();
        if self.ready() {
            self.send_open(thread, OPEN_ITEMS);
        }
    }

    pub(crate) fn close_thread(&mut self, thread: &str) {
        if self.open.remove(thread).is_some() && self.ready() {
            let request = Request::CloseThread { thread: thread.to_owned() };
            self.send(request, Pending::Call(None));
        }
    }

    /// Read further back in an open thread, if there's more and it isn't
    /// already reading.
    pub(crate) fn load_earlier(&mut self, thread: &str) {
        let ready = self.ready();
        let Some(t) = self.open.get_mut(thread) else { return };
        let Some(before) = t.first_id().filter(|_| ready && t.can_load_earlier()) else {
            return;
        };
        t.set_loading_earlier();
        let request =
            Request::EarlierItems { thread: thread.to_owned(), before, count: EARLIER_ITEMS };
        self.send(request, Pending::Earlier { thread: thread.to_owned() });
        self.wake();
    }

    fn send_open(&mut self, thread: String, last: u32) {
        let request = Request::OpenThread { thread: thread.clone(), last };
        self.send(request, Pending::Open { thread });
    }

    // -----------------------------------------------------------------------
    // What the Mac says

    fn reply(&mut self, id: u64, result: ReplyResult) {
        let Some(pending) = self.pending.remove(&id) else { return };
        match (pending, result) {
            (Pending::Hello, ReplyResult::Ok(Response::Welcome(welcome))) => {
                match &mut self.phase {
                    // Not before the user said the codes match.
                    Phase::Greeting { pairing: Some(c) } if !c.confirmed => c.held = Some(welcome),
                    _ => self.welcome(welcome),
                }
            }
            // Sealed, so it's the Mac's own "no" (the user declined pairing,
            // the device was revoked): stop until the user acts.
            (Pending::Hello, ReplyResult::Error(error)) => self.refuse(error),
            (Pending::Hello, ReplyResult::Ok(_)) => {
                self.refuse("The Mac answered the hello with something else".to_owned());
            }
            (Pending::Open { thread }, result) => {
                let Some(t) = self.open.get_mut(&thread) else { return };
                match result {
                    ReplyResult::Ok(Response::Transcript(transcript)) => t.replace(transcript),
                    ReplyResult::Ok(_) => t.fail("The Mac sent something unexpected".to_owned()),
                    ReplyResult::Error(error) => t.fail(error),
                }
                self.wake();
            }
            (Pending::Earlier { thread }, result) => {
                let Some(t) = self.open.get_mut(&thread) else { return };
                match result {
                    ReplyResult::Ok(Response::Transcript(transcript)) => t.prepend(transcript),
                    ReplyResult::Ok(_) => t.fail("The Mac sent something unexpected".to_owned()),
                    ReplyResult::Error(error) => t.fail(error),
                }
                self.wake();
            }
            (Pending::Retry(held), result) => {
                let result = match result {
                    ReplyResult::Ok(response) => Ok(response),
                    ReplyResult::Error(reason) => Err(ClientError::Host { reason }),
                };
                let _ = held.responder.send(result);
            }
            (Pending::Call(responder), result) => {
                if let Some(responder) = responder {
                    let result = match result {
                        ReplyResult::Ok(response) => Ok(response),
                        ReplyResult::Error(reason) => Err(ClientError::Host { reason }),
                    };
                    let _ = responder.send(result);
                }
            }
        }
    }

    fn welcome(&mut self, welcome: proto::Welcome) {
        if welcome.protocol != proto::PROTOCOL {
            let message = format!(
                "The Mac speaks version {} of the protocol and this app speaks {}: update the older one",
                welcome.protocol,
                proto::PROTOCOL
            );
            return self.refuse(message);
        }
        let Some(server) = &mut self.server else { return };
        if let Credentials::PairingCode { .. } = server.credentials {
            let Some(token) = welcome.token else {
                return self.refuse("The Mac didn't send a token for this device".to_owned());
            };
            let device_id = welcome.device_id.clone();
            let token = Secret::new(token);
            server.credentials =
                Credentials::Device { device_id: device_id.clone(), token: token.clone() };
            let host = server.host.clone();
            let host_name = welcome.host_name.clone();
            self.effects.push(Effect::Paired { host, device_id, token, host_name });
        }
        self.attempt = 0;
        self.timer += 1;
        self.set_phase(Phase::Ready {
            host_name: welcome.host_name,
            host_version: welcome.host_version,
        });
        // Whatever comes now replaces what was held: open shown threads again.
        let mut reopen: Vec<_> = self
            .open
            .iter()
            .map(|(thread, t)| {
                let last = t.len().clamp(OPEN_ITEMS as usize, REOPEN_MAX);
                (thread.clone(), u32::try_from(last).unwrap_or(OPEN_ITEMS))
            })
            .collect();
        reopen.sort();
        for (thread, last) in reopen {
            self.send_open(thread, last);
        }
        // Requests the last connection lost, with their ops: the Mac does
        // each at most once.
        self.expire_held();
        for held in std::mem::take(&mut self.resend) {
            self.send(held.request.clone(), Pending::Retry(Box::new(held)));
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Projects { projects } => {
                self.projects = projects;
                self.dirty.projects = true;
            }
            Event::Thread(summary) => {
                self.dirty.removed.remove(&summary.id);
                self.dirty.threads.insert(summary.id.clone());
                self.threads.insert(summary.id.clone(), summary);
            }
            Event::ThreadRemoved { thread } => {
                if self.threads.remove(&thread).is_some() {
                    self.dirty.threads.remove(&thread);
                    self.dirty.removed.insert(thread);
                }
            }
            Event::Items { thread, items, len } => {
                let ready = self.ready();
                let Some(t) = self.open.get_mut(&thread) else { return };
                if t.apply(items, len) == Applied::Resync && ready {
                    let last = t.len().clamp(OPEN_ITEMS as usize, REOPEN_MAX);
                    self.send_open(thread, u32::try_from(last).unwrap_or(OPEN_ITEMS));
                }
            }
            Event::Notify(notification) => self.notifications.push(notification.into()),
            Event::Unknown => return,
        }
        self.wake();
    }

    fn wake(&mut self) {
        if !self.woken {
            self.woken = true;
            self.effects.push(Effect::Wake);
        }
    }

    // -----------------------------------------------------------------------
    // What the app sees

    pub(crate) fn connection(&self) -> ConnectionState {
        match &self.phase {
            Phase::Unpaired => ConnectionState::NotPaired,
            Phase::Paused => ConnectionState::Paused,
            Phase::Refused(message) => ConnectionState::Refused { message: message.clone() },
            Phase::Greeting { pairing: Some(c) } => {
                ConnectionState::Pairing { code: c.code.clone(), confirmed: c.confirmed }
            }
            Phase::Opening | Phase::Handshaking | Phase::Greeting { .. } => {
                ConnectionState::Connecting { attempt: self.attempt }
            }
            Phase::Ready { host_name, host_version } => ConnectionState::Connected {
                host_name: host_name.clone(),
                host_version: host_version.clone(),
            },
            Phase::Waiting { delay_ms, error, unknown_device } => ConnectionState::Waiting {
                attempt: self.attempt,
                retry_in_ms: *delay_ms,
                error: error.clone(),
                unknown_device: *unknown_device,
            },
        }
    }

    /// Everything that changed since last time, with transcripts still raw:
    /// [`RawChanges::finish`] parses their markdown, outside any lock. The
    /// next change wakes the app again.
    pub(crate) fn take_raw_changes(&mut self) -> RawChanges {
        self.woken = false;
        let dirty = std::mem::take(&mut self.dirty);
        let mut transcripts: Vec<_> =
            self.open.iter_mut().filter_map(|(thread, t)| t.take_patch(thread)).collect();
        transcripts.sort_by(|a, b| a.thread().cmp(b.thread()));
        let changes = Changes {
            connection: dirty.connection.then(|| self.connection()),
            projects: dirty
                .projects
                .then(|| self.projects.iter().cloned().map(ProjectInfo::from).collect()),
            threads: dirty
                .threads
                .iter()
                .filter_map(|id| self.threads.get(id).cloned().map(ThreadInfo::from))
                .collect(),
            removed_threads: dirty.removed.into_iter().collect(),
            transcripts: Vec::new(),
            notifications: std::mem::take(&mut self.notifications),
        };
        RawChanges { changes, transcripts }
    }

    #[cfg(test)]
    pub(crate) fn take_changes(&mut self) -> Changes {
        self.take_raw_changes().finish()
    }
}

/// [`Changes`] whose transcript items aren't views yet.
pub(crate) struct RawChanges {
    changes: Changes,
    transcripts: Vec<RawPatch>,
}

impl RawChanges {
    /// Make the item views (parsing markdown): the slow part, done unlocked.
    pub(crate) fn finish(self) -> Changes {
        let transcripts = self.transcripts.into_iter().map(RawPatch::finish).collect();
        Changes { transcripts, ..self.changes }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
