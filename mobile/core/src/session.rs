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

use crate::mounted::{
    InputEvent, LinkPanel, Mounted, OpenUrl, PanelInfo, PhoneCatalog, RawViews, UiCommands,
};
use crate::transcript::{Applied, RawPatch, Transcript};
use crate::ui_tree::{Theme, UiRows, UiScene, ViewUpdate};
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
const IMPOSTOR: &str = "Something other than your Mac answered. Still looking for it.";
/// What to tell the user when a text frame isn't a refusal.
const NOT_UNDERSTOOD: &str = "The Mac sent something this app doesn't understand";
/// The most a whole message is kept while pairing, until the Mac's welcome
/// counts (the user said the codes match): a peer that only knows the
/// pairing code can't make the app put together much. Bigger ones (a Mac
/// with many projects) are skipped as they arrive, frame by frame, like
/// the events they are, and come again after the reconnect. A welcome is a
/// few KiB.
const PAIRING_MAX_MESSAGE: usize = 256 * 1024;

/// What to show for a refusal. Never the refusal's own text: it's
/// unauthenticated, so anything that answers on the Mac's address could
/// write it.
fn refusal_text(reason: secure::RefusalReason) -> &'static str {
    match reason {
        secure::RefusalReason::UnknownDevice => {
            "The Mac said it doesn't know this phone. If you removed it in the Mac's \
             Settings → Mobile, pair it again."
        }
        secure::RefusalReason::NoPairing => {
            "The Mac has no pairing code on offer (it was used, taken back or expired). \
             Show a new code on your Mac and scan again."
        }
        secure::RefusalReason::Protocol => {
            "The Mac and this app speak different versions of the protocol: update the older one."
        }
        secure::RefusalReason::Unavailable => {
            "The Mac isn't taking connections right now (too many, or its remote access is off)."
        }
        secure::RefusalReason::Other => "The Mac turned the connection down.",
    }
}
/// How long the local-network path may take to open a socket: it's a local
/// network, and a stale address there shouldn't hold up Tailscale for long.
const LAN_CONNECT_MS: u64 = 3_000;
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
    /// Pairing worked: keep the Mac's `paths`, `device_id` and `token` (and
    /// show `host_name`).
    Paired { paths: MacPaths, device_id: String, token: Arc<Secret>, host_name: String },
    /// A Welcome changed where the paired Mac can be reached: keep these.
    PathsChanged(MacPaths),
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

/// Where a Mac can be reached (see the proto's "Paths"). Not secret: the app
/// keeps it with the pairing and passes it back to [`crate::HalClient::set_server`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MacPaths {
    /// The Mac's id (16 hex digits): how Bonjour answers are matched to it.
    pub mac_id: String,
    /// The Tailscale path, `<mac>.<tailnet>.ts.net:<port>`.
    pub tailnet: Option<String>,
    /// The last local-network address known, `<ip>:<port>`.
    pub lan: Option<String>,
}

/// One of a Mac's two ways in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Lan,
    Tailnet,
}

/// How often the hold's limit is checked while unreachable.
const HOLD_CHECK_MS: u64 = 30_000;

/// What to tell the user when no path can work from this network.
const UNREACHABLE: &str = "Your Mac isn't reachable: join its network, or turn on Tailscale.";

#[derive(Debug)]
struct Server {
    paths: MacPaths,
    credentials: Credentials,
}

#[derive(Debug, PartialEq)]
enum Phase {
    Unpaired,
    Paused,
    Refused(String),
    /// No path can work from the phone's network now: waits for it to change.
    Unreachable(String),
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
///
/// Events before then aren't kept, however many come: the peer has only
/// shown it knows the code. If any were dropped, the app connects again
/// as the newly paired device once the welcome counts, and the Mac sends
/// them all afresh.
#[derive(Debug, PartialEq)]
struct Comparison {
    code: String,
    confirmed: bool,
    held: Option<proto::Welcome>,
    /// Events came (and were dropped) before the welcome counted.
    dropped: bool,
}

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
    /// A view's mount: an error ends it.
    Mount {
        view: u64,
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
    /// Threads whose notification should be cleared (answered prompt, new turn,
    /// or removed thread).
    pub withdrawn_notifications: Vec<String>,
    /// Mounted plugin views whose trees changed, or that went.
    pub views: Vec<ViewUpdate>,
    /// Vector scenes the views' trees name, new since the last take: keep
    /// them by key until no tree names them.
    pub scenes: Vec<UiScene>,
    /// A plugin view asked to copy this: put it on the clipboard.
    pub copy_text: Option<String>,
    /// What the Mac's plugins offer (code block languages, panels with a
    /// phone layout), when it changed.
    pub catalog: Option<PhoneCatalog>,
    /// Rows of the views' lazy lists that arrived.
    pub rows: Vec<UiRows>,
    /// Views whose commands (their ⋮ menu) changed.
    pub commands: Vec<UiCommands>,
    /// A tap on a view needed something only the Mac can allow: say so
    /// on that view.
    pub refused: Vec<CapabilityNotice>,
    /// A tap on a view opened this conversation: open it.
    pub open_thread: Option<String>,
    /// A tap on a view opened this web page: open it in its panel, else
    /// the browser.
    pub open_url: Option<OpenUrl>,
    /// Terminals in views with new output: fetch the shown ones' screens
    /// again ([`crate::HalClient::terminal_screen`]).
    pub terminals: Vec<TerminalChanged>,
}

/// A tap on a plugin view needed a capability the user hasn't given the
/// plugin on the Mac: nothing was asked, and the plugin was refused.
/// `reason` says to allow it on the Mac first.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CapabilityNotice {
    /// The view the tap was in, when the Mac knows.
    pub view: Option<u64>,
    pub plugin: String,
    /// Its name on the Mac ("threads", "process", "read-files"…).
    pub capability: String,
    pub reason: String,
}

/// A terminal of a view has new output ([`Changes::terminals`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TerminalChanged {
    pub view: u64,
    pub process: String,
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
    /// What the platform says the phone's networks are: a local network
    /// (Wi-Fi, Ethernet), and Tailscale. Until told, both.
    on_lan: bool,
    on_tailnet: bool,
    /// The path of the connection (or attempt) under way.
    path: Option<Path>,
    /// Paths tried since the round of attempts began: each failure before a
    /// welcome tries one not yet tried before backing off.
    tried: Vec<Path>,
    /// The local-network address the last failed attempt used: skipped on
    /// this network (not dialled first, not moved to) until another address
    /// turns up or the network changes.
    lan_failed: Option<String>,
    /// What Bonjour last found the Mac at on this network: preferred to the
    /// kept address, but unverified (anyone on the network can answer), so
    /// kept only after a welcome over it.
    lan_candidate: Option<String>,
    /// A move from Tailscale to the local network was made on this network:
    /// no more until a LAN connection works or the network changes, so
    /// flapping (or forged) Bonjour answers can't keep dropping a connection.
    lan_moved: bool,
    /// The local address the attempt under way dialled.
    dialled_lan: Option<String>,
    /// Which addresses this build accepts from the Mac: [`proto::Hosts::Strict`]
    /// in release, `Any` in debug.
    hosts: proto::Hosts,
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
    withdrawn_notifications: Vec<String>,
    /// What views' taps set off for the app (see [`Changes`]).
    refused: Vec<CapabilityNotice>,
    open_thread: Option<String>,
    /// A web page a tap opened, and whether the plugin asked for the browser.
    open_url: Option<(String, bool)>,
    terminals: Vec<TerminalChanged>,
    /// The Mac's plugins' names, from its last Welcome, for `hal call` rows.
    plugins: Arc<[proto::PluginName]>,
    /// Plugin views, their scenes, the catalog and the theme.
    mounted: Mounted,
    dirty: Dirty,
    /// A [`Effect::Wake`] is out that the app hasn't answered.
    woken: bool,
    effects: Vec<Effect>,
}

impl Session {
    pub(crate) fn new(device_name: String, mode: proto::Mode, hosts: proto::Hosts) -> Self {
        Self::with_clock(device_name, mode, hosts, Clock::system())
    }

    pub(crate) fn with_clock(
        device_name: String,
        mode: proto::Mode,
        hosts: proto::Hosts,
        clock: Clock,
    ) -> Self {
        Session {
            clock,
            hosts,
            lan_candidate: None,
            lan_moved: false,
            dialled_lan: None,
            on_lan: true,
            on_tailnet: true,
            path: None,
            tried: Vec::new(),
            lan_failed: None,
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
            withdrawn_notifications: Vec::new(),
            refused: Vec::new(),
            open_thread: None,
            open_url: None,
            terminals: Vec::new(),
            plugins: Arc::default(),
            mounted: Mounted::default(),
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

    /// Talk to the Mac at `paths` from now on, and connect.
    pub(crate) fn set_server(&mut self, paths: MacPaths, credentials: Credentials) {
        if matches!(credentials, Credentials::PairingCode { .. }) {
            // Nothing waits through a pairing: it may end with another Mac,
            // or none.
            self.close_socket();
            self.fail_pending();
            self.fail_resend();
        }
        if self.server.as_ref().is_some_and(|s| s.paths.mac_id != paths.mac_id) {
            // Another Mac: nothing the last one said applies, and nothing
            // waiting for this one may go to it. (`fail_pending` first: it
            // moves requests with ops into `resend`.)
            self.close_socket();
            self.fail_pending();
            self.fail_resend();
            self.clear_data();
        }
        self.server = Some(Server { paths, credentials });
        self.code_spent = false;
        self.lan_failed = None;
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
        if matches!(self.phase, Phase::Waiting { .. } | Phase::Unreachable(_)) {
            self.connect();
        }
    }

    /// The phone's networks changed: whether it's on a local network (Wi-Fi,
    /// Ethernet) and whether Tailscale is up.
    pub(crate) fn network_changed(&mut self, on_lan: bool, on_tailnet: bool) {
        if on_lan != self.on_lan {
            // Another network: what was learned about the last one is moot.
            self.lan_failed = None;
            self.lan_candidate = None;
            self.lan_moved = false;
        }
        self.on_lan = on_lan;
        self.on_tailnet = on_tailnet;
        match self.phase {
            Phase::Waiting { .. } | Phase::Unreachable(_) => self.connect(),
            Phase::Ready { .. } => self.move_to_lan(),
            _ => {}
        }
    }

    /// Bonjour found the paired Mac at `addr` (`<ip>:<port>`, whose TXT id
    /// matched). Ignored unless [`proto::lan_addr_ok`]: a forged answer can't
    /// point the app elsewhere. Only a candidate until a welcome over it.
    pub(crate) fn lan_found(&mut self, addr: &str) {
        if !proto::lan_addr_ok(addr) || self.server.is_none() {
            return;
        }
        self.lan_candidate = Some(addr.to_owned());
        match self.phase {
            Phase::Waiting { .. } | Phase::Unreachable(_) => self.connect(),
            Phase::Ready { .. } => self.move_to_lan(),
            _ => {}
        }
    }

    /// Bonjour lost the Mac: its answer is no longer a candidate. (What
    /// failed stays failed: losing and finding it again moves nothing.)
    pub(crate) fn lan_lost(&mut self) {
        self.lan_candidate = None;
    }

    /// The local-network address to dial: Bonjour's answer on this network,
    /// else the one kept.
    fn lan_addr(&self) -> Option<&str> {
        let kept = self.server.as_ref().and_then(|s| s.paths.lan.as_deref());
        self.lan_candidate.as_deref().or(kept)
    }

    /// Connected over Tailscale while the local network would do: move over
    /// (no relay). Requests in flight are held and go again with their ops.
    fn move_to_lan(&mut self) {
        if self.path != Some(Path::Tailnet)
            || !self.usable(Path::Lan)
            || self.lan_moved
            || self.lan_failed_here()
        {
            return;
        }
        self.lan_moved = true;
        self.close_socket();
        self.fail_pending();
        self.tried.clear();
        self.dial(Path::Lan);
    }

    fn usable(&self, path: Path) -> bool {
        let Some(server) = &self.server else { return false };
        match path {
            Path::Lan => self.on_lan && self.lan_addr().is_some(),
            Path::Tailnet => self.on_tailnet && server.paths.tailnet.is_some(),
        }
    }

    /// The next path to try this round: the local network first, unless
    /// its address already failed on this network (then it comes last: it
    /// may be the only way, so it's still tried, just not first).
    fn next_path(&self) -> Option<Path> {
        let order = if self.lan_failed_here() {
            [Path::Tailnet, Path::Lan]
        } else {
            [Path::Lan, Path::Tailnet]
        };
        order.into_iter().find(|path| self.usable(*path) && !self.tried.contains(path))
    }

    /// Whether the LAN address to dial now already failed on this network.
    fn lan_failed_here(&self) -> bool {
        self.lan_failed.is_some() && self.lan_failed.as_deref() == self.lan_addr()
    }

    /// Whether `conn` is the connection under way and the Mac proved itself
    /// on it (its handshake reply checked out): its WebSocket may then take
    /// frames up to [`secure::MAX_FRAME`].
    pub(crate) fn proven(&self, conn: u64) -> bool {
        conn != 0 && conn == self.conn && self.channel.is_some()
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
                if self.path == Some(Path::Lan) {
                    self.set_timer(HANDSHAKE_TIMEOUT_MS);
                }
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
        if self.ready() {
            self.lost(error);
        } else {
            self.attempt_failed(error, false);
        }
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
                self.attempt_failed("The Mac didn't answer".to_owned(), false);
            }
            // No reconnect timer runs here: keep checking the hold's limit.
            Phase::Unreachable(_) => self.arm_hold_check(),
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
                // Whatever answered doesn't know the secret: tell it nothing,
                // and look for the Mac on the other path.
                Err(_) => {
                    self.close_socket();
                    self.attempt_failed(IMPOSTOR.to_owned(), false);
                }
            };
        }
        let Some(channel) = &mut self.channel else { return };
        let opened = channel.open_json::<proto::ServerMessage>(frame);
        let skipped = channel.take_skipped();
        match opened {
            Ok(Some(proto::ServerMessage::Reply { id, result })) => self.reply(id, result),
            // Only once welcomed: while pairing, the peer has so far shown
            // only that it knows the code. After a welcome held for the
            // user's comparison, they wait with it.
            Ok(Some(proto::ServerMessage::Event(event))) if self.ready() => self.event(event),
            Ok(Some(proto::ServerMessage::Event(_))) => self.drop_event(),
            // A message too big to keep before the codes match was skipped.
            Ok(None) if skipped => self.drop_event(),
            Ok(None) => {}
            Err(error) => {
                self.close_socket();
                self.lost(format!("The connection to the Mac broke ({error})"));
            }
        }
    }

    /// A text frame: only ever a refusal, sent instead of the handshake's
    /// reply. Unauthenticated (anything could send one), so its reason picks
    /// one of this app's own texts (its words are never shown), the other
    /// path is tried, and the credentials stay.
    pub(crate) fn on_text(&mut self, conn: u64, text: &str) {
        if conn != self.conn || conn == 0 {
            return;
        }
        let reason = self.handshake.is_some().then(|| secure::read_refusal(text)).flatten();
        let reason = reason.map(|refusal| refusal.reason);
        self.close_socket();
        let Some(reason) = reason else {
            return self.attempt_failed(NOT_UNDERSTOOD.to_owned(), false);
        };
        let message = refusal_text(reason).to_owned();
        // No code on offer (expired, or used): only a new one helps, once
        // no other path is left that might reach the real Mac.
        if reason == secure::RefusalReason::NoPairing
            && self.pairing()
            && self.next_path().is_none()
        {
            return self.refuse(message);
        }
        let unknown_device = reason == secure::RefusalReason::UnknownDevice;
        self.attempt_failed(message, unknown_device);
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
            dropped: false,
        });
        let mut channel = channel;
        if pairing {
            // Back to keeping them all once the welcome counts.
            channel.skip_messages_over(Some(PAIRING_MAX_MESSAGE));
        }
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

    /// Start a round of attempts: the best path first, the other if it fails.
    fn connect(&mut self) {
        if self.server.is_none() {
            return;
        }
        self.close_socket();
        // Replies to the old socket's requests won't come.
        self.fail_pending();
        self.tried.clear();
        match self.next_path() {
            Some(path) => self.dial(path),
            None => {
                // Nothing to dial from here: wait for the network to change.
                self.path = None;
                self.set_phase(Phase::Unreachable(UNREACHABLE.to_owned()));
                self.arm_hold_check();
            }
        }
    }

    /// Open a socket on `path`.
    fn dial(&mut self, path: Path) {
        let Some(server) = &self.server else { return };
        let addr = match path {
            Path::Lan => self.lan_addr(),
            Path::Tailnet => server.paths.tailnet.as_deref(),
        };
        let Some(addr) = addr.map(str::to_owned) else { return };
        let url = proto::ws_url(&addr);
        self.close_socket();
        self.tried.push(path);
        self.path = Some(path);
        self.dialled_lan = (path == Path::Lan).then_some(addr);
        self.next_conn += 1;
        self.conn = self.next_conn;
        self.effects.push(Effect::Open { conn: self.conn, url });
        // A local socket opens fast or not at all; the handshake then gets
        // the full time (`on_open` sets it).
        self.set_timer(if path == Path::Lan { LAN_CONNECT_MS } else { HANDSHAKE_TIMEOUT_MS });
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

    /// While unreachable, a timer only to fail held requests past their limit
    /// (no reconnect timer is running to do it), as long as any are held.
    fn arm_hold_check(&mut self) {
        if self.resend.is_empty() {
            self.timer += 1;
        } else {
            self.set_timer(HOLD_CHECK_MS);
        }
    }

    /// An attempt failed before the Mac welcomed this device: try the other
    /// path now if there's one left this round, else back off.
    fn attempt_failed(&mut self, error: String, unknown_device: bool) {
        if self.code_spent && self.pairing() {
            // The Mac used the code up when it answered: no path can help.
            return self.refuse(PAIRING_INTERRUPTED.to_owned());
        }
        if self.path == Some(Path::Lan) {
            self.lan_failed = self.dialled_lan.clone();
        }
        match self.next_path() {
            Some(path) => {
                self.fail_pending();
                self.dial(path);
            }
            None => self.lost_with(error, unknown_device),
        }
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
                // Mounted again after a reconnect.
                Pending::Hello
                | Pending::Open { .. }
                | Pending::Mount { .. }
                | Pending::Call(None) => {}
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
        self.mounted.forget();
        self.notifications.clear();
        self.withdrawn_notifications.clear();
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
            if matches!(self.phase, Phase::Unreachable(_)) {
                self.arm_hold_check();
            }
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

    /// An event before the welcome counted: dropped. While pairing, noted,
    /// so the Mac is asked for everything again once it does.
    fn drop_event(&mut self) {
        if let Phase::Greeting { pairing: Some(c) } = &mut self.phase {
            c.dropped = true;
        }
    }

    /// Pairing's welcome counts now. If events were dropped before it,
    /// connect again as the newly paired device: the Mac sends its
    /// projects and threads to every new connection.
    fn pairing_welcome(&mut self, welcome: proto::Welcome, dropped: bool) {
        self.welcome(welcome);
        if dropped && self.ready() {
            self.connect();
        }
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
        let dropped = comparison.dropped;
        match comparison.held.take() {
            Some(welcome) => self.pairing_welcome(welcome, dropped),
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

    /// Mount a plugin view; returns its handle. Mounted again after each
    /// reconnect, until [`Session::unmount_view`].
    pub(crate) fn mount_view(
        &mut self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> u64 {
        let (view, request) = self.mounted.mount(show, props, width, height, project, thread, None);
        if self.ready() {
            self.send(request, Pending::Mount { view });
        }
        view
    }

    /// Mount the panel in slot `slot` of view `parent`; returns its
    /// handle. It goes with its parent.
    pub(crate) fn mount_slot(
        &mut self,
        parent: u64,
        slot: String,
        show: String,
        props: String,
        width: f32,
        height: f32,
    ) -> u64 {
        let slot = Some(hal_remote_proto::SlotOf { parent, id: slot });
        let (view, request) = self.mounted.mount(show, props, width, height, None, None, slot);
        if self.ready() {
            self.send(request, Pending::Mount { view });
        }
        view
    }

    /// The panel a web link opens in (see [`Mounted::link_panel`]).
    pub(crate) fn link_panel(&self, url: &str) -> Option<LinkPanel> {
        self.mounted.link_panel(url)
    }

    /// The drawer's panels (see [`Mounted::app_panels`]).
    pub(crate) fn app_panels(&self) -> Vec<PanelInfo> {
        self.mounted.app_panels()
    }

    /// The panels beside a conversation in `project` (see
    /// [`Mounted::panels_for`]).
    pub(crate) fn panels_for(&self, project: &str) -> Vec<PanelInfo> {
        self.mounted.panels_for(project)
    }

    pub(crate) fn resize_view(&mut self, view: u64, width: f32, height: f32) {
        if let Some(request) = self.mounted.resize(view, width, height)
            && self.ready()
        {
            self.send(request, Pending::Call(None));
        }
    }

    pub(crate) fn unmount_view(&mut self, view: u64) {
        if let Some(request) = self.mounted.unmount(view)
            && self.ready()
        {
            self.send(request, Pending::Call(None));
        }
    }

    /// A text input did `event`: kept, and told the Mac when connected
    /// (after a reconnect the core sends it again itself).
    pub(crate) fn view_input(
        &mut self,
        view: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    ) {
        if let Some(request) = self.mounted.input(view, input, text, cursor, event)
            && self.ready()
        {
            self.send(request, Pending::Call(None));
        }
    }

    /// Ask for the rows of a view's list on screen that the core lacks.
    pub(crate) fn list_rows(&mut self, view: u64, list: &str, start: u32, count: u32) {
        if !self.ready() {
            return;
        }
        for request in self.mounted.list_rows(view, list, start, count) {
            self.send(request, Pending::Call(None));
        }
    }

    pub(crate) fn run_view_command(&mut self, view: u64, command: String) {
        if let Some(request) = self.mounted.run_command(view, command)
            && self.ready()
        {
            self.send(request, Pending::Call(None));
        }
    }

    /// A handler fired: dropped while disconnected (the tree it came from
    /// is stale by the time a new one comes).
    pub(crate) fn view_action(&mut self, view: u64, action: String) {
        if let Some(request) = self.mounted.action(view, action)
            && self.ready()
        {
            self.send(request, Pending::Call(None));
        }
    }

    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.mounted.set_theme(theme);
        self.wake();
    }

    pub(crate) fn mounted(&mut self) -> &mut Mounted {
        &mut self.mounted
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
                    Phase::Greeting { pairing: Some(c) } => {
                        let dropped = c.dropped;
                        self.pairing_welcome(welcome, dropped);
                    }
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
            (Pending::Mount { view }, ReplyResult::Error(reason)) => {
                if self.mounted.view_gone(view, reason, false) {
                    self.wake();
                }
            }
            (Pending::Mount { .. }, ReplyResult::Ok(_)) => {}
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
        let hosts = self.hosts;
        let dialled_lan = self.dialled_lan.clone().filter(|_| self.path == Some(Path::Lan));
        let Some(server) = &mut self.server else { return };
        // Authenticated, but still checked: the Mac this device paired with
        // has one id, and an address that fails the rules isn't kept to dial.
        if !proto::mac_id_ok(&welcome.mac_id) || welcome.mac_id != server.paths.mac_id {
            self.close_socket();
            return self.attempt_failed(IMPOSTOR.to_owned(), false);
        }
        // A Welcome without the Tailscale name (the Mac's Tailscale path was
        // down when this connection came) keeps the one known: it comes
        // back up, and the phone must still find it once off Wi-Fi. (A Mac
        // whose Tailscale path is gone for good can't say so: the name stays
        // until it sends another or the phone pairs again. It was checked
        // when kept, and the Mac's id is checked on every connection.)
        let tailnet = welcome
            .tailnet
            .clone()
            .filter(|t| proto::tailnet_addr_ok(t, hosts))
            .or_else(|| server.paths.tailnet.clone());
        // Where the Mac says it can be reached now. The local address's IP is
        // the one this side reached it at (dialled now, else kept); Bonjour
        // finds it again when it moves.
        let lan = welcome.lan_port.and_then(|port| {
            let known = dialled_lan.as_deref().or(server.paths.lan.as_deref())?;
            let ip = known.parse::<std::net::SocketAddr>().ok()?.ip();
            Some(std::net::SocketAddr::new(ip, port).to_string())
        });
        let paths = MacPaths { mac_id: welcome.mac_id.clone(), tailnet, lan };
        let paths_changed = server.paths != paths;
        server.paths = paths.clone();
        if let Credentials::PairingCode { .. } = server.credentials {
            let Some(token) = welcome.token else {
                return self.refuse("The Mac didn't send a token for this device".to_owned());
            };
            let device_id = welcome.device_id.clone();
            let token = Secret::new(token);
            server.credentials =
                Credentials::Device { device_id: device_id.clone(), token: token.clone() };
            let host_name = welcome.host_name.clone();
            self.effects.push(Effect::Paired { paths, device_id, token, host_name });
        } else if paths_changed {
            self.effects.push(Effect::PathsChanged(paths));
        }
        // The local network worked: a later move to it is fine again. (Not on
        // a Tailscale welcome: that's often the fallback from a failed LAN.)
        if self.path == Some(Path::Lan) {
            self.lan_failed = None;
            self.lan_moved = false;
        }
        self.attempt = 0;
        self.timer += 1;
        if let Some(channel) = &mut self.channel {
            // A pairing's welcome counts only now: every message from here.
            channel.skip_messages_over(None);
        }
        // Before the threads open again below, so their rows name plugins
        // and their code blocks know which plugins draw them.
        self.plugins = welcome.plugins.into();
        let (mounts, catalog_changed) =
            self.mounted.welcome(&welcome.host_version, welcome.catalog);
        if catalog_changed {
            for transcript in self.open.values_mut() {
                transcript.touch_replies();
            }
        }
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
        // And the plugin views it shows.
        for request in mounts {
            let Request::MountView { view, .. } = &request else { continue };
            let view = *view;
            self.send(request, Pending::Mount { view });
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
            Event::Notify(notification) => {
                self.withdrawn_notifications.retain(|t| t != &notification.thread);
                self.notifications.retain(|n| n.thread != notification.thread);
                self.notifications.push(notification.into());
            }
            Event::WithdrawNotify { thread } => {
                self.notifications.retain(|n| n.thread != thread);
                if !self.withdrawn_notifications.contains(&thread) {
                    self.withdrawn_notifications.push(thread);
                }
            }
            Event::Plugins { plugins } => {
                if *self.plugins == *plugins {
                    return;
                }
                self.plugins = plugins.into();
                // Their `hal call` rows name plugins: draw those again.
                for transcript in self.open.values_mut() {
                    transcript.touch_hal_calls();
                }
            }
            Event::View { view, rev, plugin, nodes } => {
                let (changed, requests) = self.mounted.tree(view, rev, plugin, nodes);
                for request in requests {
                    self.send(request, Pending::Call(None));
                }
                if !changed {
                    return;
                }
            }
            Event::ListRows { view, list, rows } => {
                if !self.mounted.rows(view, list, rows) {
                    return;
                }
            }
            Event::ViewCommands { view, commands } => {
                if !self.mounted.set_commands(view, commands) {
                    return;
                }
            }
            Event::CapabilityRefused { view, plugin, capability, reason } => {
                self.refused.push(CapabilityNotice { view, plugin, capability, reason });
            }
            Event::OpenThread { thread } => self.open_thread = Some(thread),
            Event::OpenUrl { url, browser } => self.open_url = Some((url, browser)),
            Event::TerminalOutput { view, process } => {
                let changed = TerminalChanged { view, process };
                if !self.terminals.contains(&changed) {
                    self.terminals.push(changed);
                }
            }
            Event::Scene { plugin, name, version, scene } => {
                self.mounted.scene(plugin, name, version, scene);
            }
            Event::ViewGone { view, reason, not_offered } => {
                if !self.mounted.view_gone(view, reason, not_offered) {
                    return;
                }
            }
            Event::Catalog(catalog) => {
                if !self.mounted.set_catalog(catalog) {
                    return;
                }
                // Views the Mac didn't offer before (its plugins loading
                // after a restart) mount again now that it does.
                for (view, request) in self.mounted.remount_offered() {
                    self.send(request, Pending::Mount { view });
                }
                // Which of their code blocks plugins draw changed.
                for transcript in self.open.values_mut() {
                    transcript.touch_replies();
                }
            }
            Event::CopyText { text } => self.mounted.copy(text),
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
            Phase::Unreachable(reason) => ConnectionState::Unreachable { reason: reason.clone() },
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
            withdrawn_notifications: std::mem::take(&mut self.withdrawn_notifications),
            views: Vec::new(),
            scenes: Vec::new(),
            copy_text: None,
            catalog: None,
            rows: Vec::new(),
            commands: Vec::new(),
            refused: std::mem::take(&mut self.refused),
            open_thread: self.open_thread.take(),
            open_url: self.open_url.take().map(|(url, browser)| {
                let panel = if browser { None } else { self.mounted.link_panel(&url) };
                OpenUrl { url, panel }
            }),
            terminals: std::mem::take(&mut self.terminals),
        };
        RawChanges {
            changes,
            transcripts,
            plugins: self.plugins.clone(),
            catalog: self.mounted.catalog(),
            views: self.mounted.take(),
        }
    }

    #[cfg(test)]
    pub(crate) fn take_changes(&mut self) -> Changes {
        self.take_raw_changes().finish()
    }
}

/// [`Changes`] whose transcript items and plugin views aren't the apps'
/// model yet.
pub(crate) struct RawChanges {
    changes: Changes,
    transcripts: Vec<RawPatch>,
    plugins: Arc<[proto::PluginName]>,
    catalog: Arc<proto::Catalog>,
    views: RawViews,
}

impl RawChanges {
    /// Make the item views (parsing markdown) and fold the plugin views'
    /// trees: the slow part, done unlocked.
    pub(crate) fn finish(mut self) -> Changes {
        let transcripts = self
            .transcripts
            .into_iter()
            .map(|patch| patch.finish(&self.plugins, &self.catalog.fences))
            .collect();
        let copy_text = self.views.copy_text.take();
        let catalog = self.views.catalog.take();
        let commands = std::mem::take(&mut self.views.commands);
        let (views, rows, scenes) = self.views.finish();
        Changes { transcripts, views, scenes, copy_text, catalog, rows, commands, ..self.changes }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
