//! The client's state machine, sans IO: it takes what happened (a socket
//! opened, a frame came, a timer fired, the user asked for something) and
//! says what to do about it as [`Effect`]s, which the platform carries out.
//! Nothing here blocks, sleeps or touches a socket, so tests drive it with a
//! script.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use futures_channel::oneshot;
use hal_remote_proto::secure::{self, Channel, ClientHandshake};
use hal_remote_proto::{
    self as proto, ClientMessage, DetailPart, Event, Feature, ReplyResult, Request, Response,
};

use crate::detail::{DetailKey, DetailUpdate, Details};
use crate::limits;
use crate::transcript::{Applied, RawPatch, Transcript};
use crate::{Error, Secret};

/// Items asked for when a thread opens.
pub const OPEN_ITEMS: u32 = 60;
/// Items asked for by the first scroll back; each next one asks for twice as
/// many, up to [`MAX_EARLIER_ITEMS`].
pub const EARLIER_ITEMS: u32 = 60;
/// The most one scroll back asks for: under the Mac's cap of 500 a request.
pub const MAX_EARLIER_ITEMS: u32 = 480;
/// The most a reopen asks for, however far back the user had scrolled.
const REOPEN_MAX: usize = 1000;
/// How long the socket, handshake and hello may take before giving up on them.
pub const HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
/// Why pairing stopped when the user said the codes differ.
pub const PAIRING_CANCELLED: &str = "Pairing cancelled";
/// Why pairing stopped when nobody confirmed it in time.
pub const PAIRING_TIMED_OUT: &str =
    "Pairing wasn't confirmed in time. Show a new code on the computer and scan again.";
/// How long pairing waits for the user to click Allow on the Mac.
pub const PAIRING_TIMEOUT_MS: u64 = 5 * 60_000;
/// Why pairing stopped once its code was used up.
pub const PAIRING_INTERRUPTED: &str =
    "Pairing was interrupted. Show a new code on the computer and scan again.";
/// What to tell the user when whatever answered isn't their Mac.
const IMPOSTOR: &str = "Something other than the computer answered. Still looking for it.";
/// What to tell the user when a text frame isn't a refusal.
const NOT_UNDERSTOOD: &str = "The computer sent something this app doesn't understand";
/// The most a whole message is kept while pairing, until the Mac's welcome
/// counts (the user said the codes match): a peer that only knows the
/// pairing code can't make the app put together much. Bigger ones (a Mac
/// with many projects) are skipped as they arrive, frame by frame, like
/// the events they are, and come again after the reconnect. A welcome is a
/// few KiB.
pub const PAIRING_MAX_MESSAGE: usize = 256 * 1024;

/// What to show for a refusal. Never the refusal's own text: it's
/// unauthenticated, so anything that answers on the Mac's address could
/// write it.
fn refusal_text(reason: secure::RefusalReason) -> &'static str {
    match reason {
        secure::RefusalReason::UnknownDevice => {
            "The computer no longer recognises this phone. Pair it again in Settings → Remote \
             on the computer."
        }
        secure::RefusalReason::NoPairing => {
            "The computer has no pairing code on offer (it was used, taken back or expired). \
             Show a new code on the computer and scan again."
        }
        secure::RefusalReason::Protocol => {
            "The computer and this app speak different versions of the protocol: update the older one."
        }
        secure::RefusalReason::Unavailable => {
            "The computer isn't taking connections right now (too many, or its remote access is off)."
        }
        secure::RefusalReason::Other => "The computer turned the connection down.",
    }
}
/// Every refusal's text, for checking how they're worded.
#[cfg(test)]
pub(crate) fn refusal_texts() -> Vec<&'static str> {
    use secure::RefusalReason as R;
    [R::UnknownDevice, R::NoPairing, R::Protocol, R::Unavailable, R::Other]
        .into_iter()
        .map(refusal_text)
        .collect()
}

#[cfg(test)]
pub(crate) fn unreachable_text() -> &'static str {
    UNREACHABLE
}

/// The session's other fixed texts, for checking how they're worded.
#[cfg(test)]
pub(crate) fn other_texts() -> Vec<&'static str> {
    vec![
        IMPOSTOR,
        NOT_UNDERSTOOD,
        "The computer closed the connection",
        "The computer didn't answer",
        "The computer sent an unexpected connection response",
        "The computer sent something unexpected",
        "The computer didn't finish pairing this device",
        "The computer sent earlier items with a gap",
        "The computer sent an invalid item detail",
    ]
}

/// How long the local-network path may take to open a socket: it's a local
/// network, and a stale address there shouldn't hold up Tailscale for long.
const LAN_CONNECT_MS: u64 = 3_000;
/// Wait before reconnect attempt `n` (from 1) in `Mode::Full`; the last repeats.
const BACKOFF_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];
/// Wait before reconnect attempt `n` (from 1) in `Mode::Notifications`; ramps
/// up to five minutes so a sleeping computer doesn't wake a phone's radio every 30 s.
const NOTIFICATIONS_BACKOFF_MS: [u64; 8] =
    [1_000, 2_000, 5_000, 15_000, 30_000, 60_000, 120_000, 300_000];

/// How long after a hang-up ([`ExtOut::hang_up`]) the `n`th in a row
/// waits: 1 s doubling, at most a minute.
fn hang_up_delay(n: u32) -> u64 {
    (1_000u64 << n.min(6)).min(60_000)
}

/// Hang-ups this far apart (ms) don't count as in a row.
const HANG_UP_FORGIVEN_MS: u64 = 10 * 60 * 1000;

/// How long a message or new thread may wait for the connection, from when
/// it was made. The Mac remembers ops for ten minutes: past that, one sent
/// before (its reply lost) could run again, and a message that never went
/// shouldn't reach an agent long after the user moved on.
pub const HOLD_MS: u64 = 9 * 60_000;
/// The most messages and new threads waiting at once.
pub const MAX_HELD: usize = 20;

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
pub struct Clock(pub Box<dyn Fn() -> u64 + Send>);

impl Clock {
    pub fn system() -> Self {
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
pub type Responder = oneshot::Sender<Result<Response, Error>>;

/// What the platform must do.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Open a WebSocket to `url`; report on it as connection `conn`.
    Open { conn: u64, url: String },
    /// Send a binary frame on connection `conn`.
    Send { conn: u64, frame: Vec<u8> },
    /// Close connection `conn`; its later reports are ignored.
    Close { conn: u64 },
    /// Call back with `timer` after `delay_ms`, replacing any earlier timer.
    SetTimer { timer: u64, delay_ms: u64 },
    /// Pairing worked: keep the host's `paths`, `device_id` and `token` (and
    /// show `host_name`).
    Paired { paths: ServerPaths, device_id: String, token: Secret, host_name: String },
    /// A Welcome changed where the paired host can be reached: keep these.
    PathsChanged(ServerPaths),
    /// Something changed: take the changes.
    Wake,
}

/// The secret this device's connections are keyed by. Neither is ever sent:
/// it keys the Noise handshake ([`secure`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credentials {
    /// What an earlier pairing returned.
    Device { device_id: String, token: Secret },
    /// The one-time code from a pairing link.
    PairingCode { code: Secret },
}

impl Credentials {
    fn secret(&self) -> &str {
        match self {
            Credentials::Device { token, .. } => token.reveal(),
            Credentials::PairingCode { code } => code.reveal(),
        }
    }
}

/// Where a host can be reached (see the proto's "Paths"). Not secret: the
/// caller keeps it with the pairing and passes it back to
/// [`Session::set_server`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerPaths {
    /// The host's id (16 hex digits, [`proto::Welcome::mac_id`]): how
    /// Bonjour answers are matched to it.
    pub server_id: String,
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
const UNREACHABLE: &str = "The computer isn't reachable: join its network, or turn on Tailscale.";

#[derive(Debug)]
struct Server {
    paths: ServerPaths,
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
    held: Option<Box<proto::Welcome>>,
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
    /// A request of the [`Extension`]'s: its reply goes back to it.
    Tagged(u64),
    /// A chunk of an item's detail, for that load of it
    /// ([`Details::start`]).
    Detail {
        key: DetailKey,
        load: u64,
    },
    /// Someone waits on it, or nobody does (`None`: a close, say).
    Call(Option<Responder>),
    /// A request with an `op` id: sent again, op and all, after a reconnect
    /// rather than failed, so it happens once.
    Retry(Box<Held>),
}

/// Changes the caller hasn't taken yet.
#[derive(Debug, Default)]
struct Dirty {
    connection: bool,
    projects: bool,
    plugins: bool,
    /// Report the granted features again (`report_all`), connection or not.
    granted: bool,
    approvals: bool,
    app_notifications: bool,
    threads: BTreeSet<String>,
    removed: BTreeSet<String>,
    archive: bool,
}

/// Everything that changed since the caller last took changes.
#[derive(Debug, Default)]
pub struct Changes {
    pub connection: Option<Connection>,
    /// Every project, when any changed.
    pub projects: Option<Vec<proto::Project>>,
    /// Whether the project list is this connection's: connected, and it
    /// came since the Welcome ([`Session::offers_project`]). Always said by
    /// [`Session::take_changes`], so a drop and a reconnect taken together
    /// can't pass the last connection's list off as this one's.
    pub synced: Option<bool>,
    /// Threads added or changed.
    pub threads: Vec<proto::ThreadSummary>,
    /// Threads gone (deleted, archived, or the client unpaired).
    pub removed_threads: Vec<String>,
    /// The host's archive changed ([`proto::Event::ArchivedChanged`]): a
    /// list of it shown is out of date. Never kept here: the caller asks
    /// for archived threads itself ([`proto::Request::Archived`]).
    pub archive_changed: bool,
    /// Open threads whose transcripts changed, by thread id.
    pub transcripts: Vec<RawPatch>,
    pub notifications: Vec<proto::Notification>,
    /// Threads whose notification should be cleared (answered prompt, new
    /// turn, or removed thread).
    pub withdrawn_notifications: Vec<String>,
    /// The host's plugins ([`Session::plugins`]), when they changed.
    pub plugins: Option<Arc<[proto::PluginName]>>,
    /// Item details asked for ([`Session::request_detail`]) that loaded,
    /// failed or went out of date.
    pub details: Vec<DetailUpdate>,
    /// The messages and new threads not answered yet (by their ops, in
    /// op order), when that list or whether one went out changed: see
    /// [`HeldOp`].
    pub held: Option<Vec<HeldOp>>,
    /// What the host granted this connection ([`Session::granted`]), when
    /// it connected: said with the [`Connection::Connected`] it brings.
    pub granted: Option<Vec<Feature>>,
    /// The host's approval cards ([`proto::Event::Approvals`]), when they
    /// changed.
    pub approvals: Option<Vec<proto::Approval>>,
    /// The host's own notifications ([`proto::Event::AppNotifications`]),
    /// when they changed.
    pub app_notifications: Option<Vec<proto::AppNotification>>,
}

/// A message or new thread with an op ([`Session::call`]) not answered yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldOp {
    pub op: String,
    /// It went out at least once: the host may have run it, so it can't be
    /// cancelled ([`Session::cancel_held`]) and, past [`HOLD_MS`], it ends
    /// [`crate::Error::Unconfirmed`] rather than
    /// [`crate::Error::Expired`].
    pub sent: bool,
}

/// Where the connection stands, for the caller to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    /// No host to talk to: pair first.
    NotPaired,
    /// Opening the socket or saying hello. `attempt`: failures in a row
    /// before this one.
    Connecting {
        attempt: u32,
    },
    /// Pairing: show `code` and ask the user to check the host shows the
    /// same, then [`Session::confirm_pairing`]. `confirmed`: they did; now
    /// waiting for Allow on the host.
    Pairing {
        code: String,
        confirmed: bool,
    },
    Connected {
        host_name: String,
        host_version: String,
    },
    /// Lost or couldn't connect; tries again in `retry_in_ms`.
    /// `unknown_device`: a refusal said the host doesn't know this device
    /// (unauthenticated, so only a hint to offer pairing again).
    Waiting {
        attempt: u32,
        retry_in_ms: u64,
        error: String,
        unknown_device: bool,
    },
    /// Disconnected on purpose ([`Session::pause`]).
    Paused,
    /// The host itself (over the secure channel) turned this device away:
    /// the user declined pairing, or another protocol. Doesn't retry.
    Refused {
        message: String,
    },
    /// No way to the host from this network now: `reason` says what would
    /// help. Tries again when the network changes.
    Unreachable {
        reason: String,
    },
}

/// What a session is and asks for.
#[derive(Clone, Debug)]
pub struct Options {
    /// What a pairing calls this device on the host ("Pixel 9").
    pub device_name: String,
    pub mode: proto::Mode,
    /// Which addresses this build accepts from the host:
    /// [`proto::Hosts::Strict`] in release, `Any` in debug.
    pub hosts: proto::Hosts,
    /// What to ask for beyond the base protocol. With
    /// [`Feature::SeenApart`], [`Session::open_thread`] never marks a thread
    /// seen, not even on a host that doesn't know the feature (there it
    /// waits for [`Session::mark_seen`]); without it, opening marks it seen,
    /// as it always has.
    pub features: Vec<Feature>,
}

/// What a client does beyond projects, threads and transcripts (the
/// phone's plugin views): the session calls it for what it doesn't keep
/// itself, and sends what it asks for.
pub trait Extension {
    /// The host's welcome counted, on this connection: `catalog` is what its
    /// plugins offer.
    fn welcome(&mut self, host_version: &str, catalog: Option<proto::Catalog>, out: &mut ExtOut) {
        let _ = (host_version, catalog, out);
    }

    /// The welcome's computer catalog ([`proto::Welcome::computer_catalog`],
    /// with [`Feature::DesktopViews`] only), just before
    /// [`Extension::welcome`].
    fn computer_catalog(&mut self, catalog: Option<proto::Catalog>) {
        let _ = catalog;
    }

    /// An event the session doesn't keep itself.
    fn event(&mut self, event: Event, out: &mut ExtOut) {
        let _ = (event, out);
    }

    /// The host's plugins changed.
    fn plugins_changed(&mut self, out: &mut ExtOut) {
        let _ = out;
    }

    /// The reply to a request it sent with a tag ([`ExtOut::send`]).
    fn reply(&mut self, tag: u64, result: ReplyResult, out: &mut ExtOut) {
        let _ = (tag, result, out);
    }

    /// Everything the host said is void: another host, or none.
    fn clear(&mut self) {}
}

impl Extension for () {}

/// What an [`Extension`] asks of the session.
#[derive(Debug, Default)]
pub struct ExtOut {
    requests: Vec<(Request, Option<u64>)>,
    changed: bool,
    redraw: Vec<fn(&proto::Item) -> bool>,
    /// The host broke a rule of the connection: close it (it reconnects
    /// and starts over from a Welcome), saying why.
    hang_up: Option<String>,
}

impl ExtOut {
    /// What it asked to send so far, with tags: for an extension's tests.
    pub fn requests(&self) -> &[(Request, Option<u64>)] {
        &self.requests
    }

    /// Send `request` if connected (dropped if not). `tag`: its reply goes
    /// to [`Extension::reply`] with it; `None`: nobody waits for it.
    pub fn send(&mut self, request: Request, tag: Option<u64>) {
        self.requests.push((request, tag));
    }

    /// Something the extension keeps changed: wake the caller.
    pub fn changed(&mut self) {
        self.changed = true;
    }

    /// Close this connection: the host said something it can't have
    /// meant. The session connects again after the usual wait, and the
    /// extension starts over from that connection's Welcome.
    pub fn hang_up(&mut self, why: &str) {
        self.hang_up = Some(why.to_owned());
        self.changed = true;
    }

    /// Whether it asked to close the connection (tests).
    pub fn hung_up(&self) -> bool {
        self.hang_up.is_some()
    }

    /// The items `which` picks would be drawn differently now: report them
    /// as changed in the next patches.
    pub fn redraw(&mut self, which: fn(&proto::Item) -> bool) {
        self.redraw.push(which);
    }
}
/// The client's state for one host.
pub struct Session<E = ()> {
    device_name: String,
    mode: proto::Mode,
    /// What the hello asks for ([`Options::features`]), and what the
    /// host's welcome granted of it on this connection.
    features: Vec<Feature>,
    granted: Vec<Feature>,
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
    /// Hang-ups an extension asked for ([`ExtOut::hang_up`]) in a row,
    /// and when the last was (ms): a host that keeps breaking the same
    /// rule waits longer each time, whatever Welcomes it sends between.
    hang_ups: u32,
    last_hang_up: u64,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    projects: Vec<proto::Project>,
    /// This connection's project list has come (since its Welcome): until
    /// it does, a new thread doesn't go ([`Session::offers_project`]).
    projects_fresh: bool,
    /// New threads go only into a project this connection's list has,
    /// exactly ([`Session::exact_new_threads`]).
    exact_new_threads: bool,
    threads: HashMap<String, proto::ThreadSummary>,
    /// The threads this connection's start has sent so far, until its
    /// [`Event::ThreadsListed`] (only from a host granting
    /// [`Feature::ThreadsListed`]): then those held and not in it go.
    listed: Option<HashSet<String>>,
    /// What `threads` holds, by [`limits::summary_bytes`].
    thread_bytes: usize,
    /// Threads the app shows, and their transcripts.
    open: HashMap<String, Transcript>,
    notifications: Vec<proto::Notification>,
    withdrawn_notifications: Vec<String>,
    /// The host's last [`Changes::approvals`] and
    /// [`Changes::app_notifications`], kept so `report_all` can say them again.
    approvals: Vec<proto::Approval>,
    app_notifications: Vec<proto::AppNotification>,
    /// The Mac's plugins' names, from its last Welcome, for `hal call` rows.
    plugins: Arc<[proto::PluginName]>,
    /// Item details asked for.
    details: Details,
    /// What the client does beyond this.
    ext: E,
    dirty: Dirty,
    /// The held ops last reported ([`Changes::held`]); `None` forces the next
    /// take to emit a full snapshot (empty included), then resumes deltas.
    reported_held: Option<Vec<HeldOp>>,
    /// A [`Effect::Wake`] is out that the app hasn't answered.
    woken: bool,
    effects: Vec<Effect>,
}

impl<E> std::fmt::Debug for Session<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("phase", &self.phase)
            .field("conn", &self.conn)
            .field("granted", &self.granted)
            .field("open", &self.open.len())
            .finish_non_exhaustive()
    }
}

impl<E: Extension> Session<E> {
    pub fn new(options: Options, ext: E) -> Self {
        Self::with_clock(options, ext, Clock::system())
    }

    pub fn with_clock(options: Options, ext: E, clock: Clock) -> Self {
        let Options { device_name, mode, hosts, features } = options;
        let max_detail_bytes = if features.contains(&Feature::Computer) {
            crate::detail::MAX_HELD_BYTES
        } else {
            crate::detail::PHONE_MAX_HELD_BYTES
        };
        Session {
            clock,
            hosts,
            features,
            granted: Vec::new(),
            details: Details::with_max_bytes(max_detail_bytes),
            ext,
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
            hang_ups: 0,
            last_hang_up: 0,
            next_id: 0,
            pending: HashMap::new(),
            projects: Vec::new(),
            projects_fresh: false,
            exact_new_threads: false,
            threads: HashMap::new(),
            listed: None,
            thread_bytes: 0,
            open: HashMap::new(),
            notifications: Vec::new(),
            withdrawn_notifications: Vec::new(),
            approvals: Vec::new(),
            app_notifications: Vec::new(),
            plugins: Arc::default(),
            dirty: Dirty { connection: true, ..Dirty::default() },
            reported_held: Some(Vec::new()),
            woken: false,
            effects: Vec::new(),
        }
    }

    /// The extension, to read what it keeps.
    pub fn ext(&self) -> &E {
        &self.ext
    }

    /// The extension, to change what it keeps outside the session's calls
    /// (what it asks for goes through [`Session::send_tagged`]).
    pub fn ext_mut(&mut self) -> &mut E {
        &mut self.ext
    }

    /// The host's id (its 16 hex digits), once it's known: from pairing or
    /// the paths it was set up with.
    pub fn server_id(&self) -> Option<&str> {
        self.server.as_ref().map(|s| s.paths.server_id.as_str())
    }

    /// Whether the host takes the archive's requests (it granted
    /// [`Feature::ThreadArchive`], which this client asked for). False until
    /// welcomed, and on an older host.
    pub fn supports_archive(&self) -> bool {
        self.granted(Feature::ThreadArchive)
    }

    /// The features the host granted this connection (none until welcomed).
    pub fn granted(&self, feature: Feature) -> bool {
        self.granted.contains(&feature)
    }

    /// The current connection's id; 0 when there's none.
    pub fn conn(&self) -> u64 {
        self.conn
    }

    /// The timer that counts now ([`Effect::SetTimer`]).
    pub fn timer(&self) -> u64 {
        self.timer
    }

    /// The effects to carry out, in order.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    // -----------------------------------------------------------------------
    // The connection

    /// Talk to the Mac at `paths` from now on, and connect.
    pub fn set_server(&mut self, paths: ServerPaths, credentials: Credentials) {
        if matches!(credentials, Credentials::PairingCode { .. }) {
            // Nothing waits through a pairing: it may end with another Mac,
            // or none.
            self.close_socket();
            self.fail_pending();
            self.fail_resend();
        }
        if self.server.as_ref().is_some_and(|s| s.paths.server_id != paths.server_id) {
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
    pub fn forget(&mut self) {
        self.disconnect(Phase::Unpaired);
        self.fail_resend();
        self.server = None;
        self.clear_data();
    }

    /// Disconnect until [`Session::resume`] (the app went to the background).
    pub fn pause(&mut self) {
        if self.server.is_some() && !matches!(self.phase, Phase::Refused(_) | Phase::Paused) {
            self.disconnect(Phase::Paused);
        }
    }

    pub fn resume(&mut self) {
        self.expire_held();
        if self.phase == Phase::Paused {
            self.attempt = 0;
            self.connect();
        }
    }

    /// Try now rather than when the backoff ends (the network came back).
    pub fn retry_now(&mut self) {
        if matches!(self.phase, Phase::Waiting { .. } | Phase::Unreachable(_)) {
            self.attempt = 0;
            self.lan_failed = None;
            self.connect();
        }
    }

    /// The phone's networks changed: whether it's on a local network (Wi-Fi,
    /// Ethernet) and whether Tailscale is up.
    pub fn network_changed(&mut self, on_lan: bool, on_tailnet: bool) {
        if on_lan != self.on_lan {
            // Another network: what was learned about the last one is moot.
            self.lan_failed = None;
            self.lan_candidate = None;
            self.lan_moved = false;
        }
        self.on_lan = on_lan;
        self.on_tailnet = on_tailnet;
        match self.phase {
            Phase::Waiting { .. } | Phase::Unreachable(_) => {
                self.attempt = 0;
                self.connect();
            }
            Phase::Ready { .. } => self.move_to_lan(),
            _ => {}
        }
    }

    /// Bonjour found the paired Mac at `addr` (`<ip>:<port>`, whose TXT id
    /// matched). Ignored unless [`proto::lan_addr_ok`]: a forged answer can't
    /// point the app elsewhere. Only a candidate until a welcome over it.
    pub fn lan_found(&mut self, addr: &str) {
        if !proto::lan_addr_ok(addr) || self.server.is_none() {
            return;
        }
        self.lan_candidate = Some(addr.to_owned());
        match self.phase {
            Phase::Waiting { .. } | Phase::Unreachable(_) => {
                self.attempt = 0;
                self.connect();
            }
            Phase::Ready { .. } => self.move_to_lan(),
            _ => {}
        }
    }

    /// Bonjour lost the Mac: its answer is no longer a candidate. (What
    /// failed stays failed: losing and finding it again moves nothing.)
    pub fn lan_lost(&mut self) {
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
    pub fn on_open(&mut self, conn: u64) {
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
    pub fn on_closed(&mut self, conn: u64, error: Option<String>) {
        if conn != self.conn || conn == 0 {
            return;
        }
        self.conn = 0;
        self.handshake = None;
        self.channel = None;
        let error = error.unwrap_or_else(|| "The computer closed the connection".to_owned());
        if self.ready() {
            self.lost(error);
        } else {
            self.attempt_failed(error, false);
        }
    }

    pub fn on_timer(&mut self, timer: u64) {
        // Anything held is waiting for a connection (a reconnect timer runs,
        // every 30 s at most) or, connected, for this connection's project
        // list (a hold check runs): either checks the hold's limit too.
        self.expire_held();
        if timer != self.timer {
            return;
        }
        match &self.phase {
            Phase::Waiting { .. } => self.connect(),
            Phase::Greeting { pairing: Some(_) } => self.refuse(PAIRING_TIMED_OUT.to_owned()),
            Phase::Opening | Phase::Handshaking | Phase::Greeting { .. } => {
                self.close_socket();
                self.attempt_failed("The computer didn't answer".to_owned(), false);
            }
            // No reconnect timer runs here: keep checking the hold's limit,
            // as long as anything is held.
            Phase::Unreachable(_) | Phase::Ready { .. } => self.arm_hold_check(),
            Phase::Unpaired | Phase::Paused | Phase::Refused(_) => {}
        }
    }

    /// A binary frame: the handshake's reply, then sealed messages.
    pub fn on_binary(&mut self, conn: u64, frame: &[u8]) {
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
        let opened = channel.open_server_message(frame);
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
                self.lost(format!("The connection to the computer broke ({error})"));
            }
        }
    }

    /// A text frame: only ever a refusal, sent instead of the handshake's
    /// reply. Unauthenticated (anything could send one), so its reason picks
    /// one of this app's own texts (its words are never shown), the other
    /// path is tried, and the credentials stay.
    pub fn on_text(&mut self, conn: u64, text: &str) {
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
            features: self.features.clone(),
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

    /// While unreachable, or connected with new threads waiting for the
    /// project list, a timer only to fail held requests past their limit (no
    /// reconnect timer is running to do it), as long as any are held.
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
        let schedule: &[u64] = match self.mode {
            proto::Mode::Full => &BACKOFF_MS,
            proto::Mode::Notifications => &NOTIFICATIONS_BACKOFF_MS,
        };
        let step = usize::try_from(self.attempt).unwrap_or(usize::MAX).min(schedule.len()) - 1;
        let delay_ms = schedule[step];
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
                    let _ = responder.send(Err(Error::Disconnected));
                }
                Pending::Detail { key, load } => {
                    self.details.fail(&key, load, "The connection was lost".to_owned());
                    self.wake();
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
                | Pending::Tagged(_)
                | Pending::Call(None) => {}
            }
        }
    }

    /// Give up on requests waiting to be sent again (the Mac refused this
    /// device, or it's another Mac now).
    fn fail_resend(&mut self) {
        for held in self.resend.drain(..) {
            let _ = held.responder.send(Err(Error::Disconnected));
        }
    }

    /// Fail what has waited past [`HOLD_MS`].
    fn expire_held(&mut self) {
        let now = self.clock.now();
        let (old, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.resend)
            .into_iter()
            .partition(|held| now.saturating_sub(held.since_ms) >= HOLD_MS);
        self.resend = keep;
        let expired = !old.is_empty();
        for held in old {
            // One that went out may have run: say so rather than "not sent".
            let error = if held.sent { Error::Unconfirmed } else { Error::Expired };
            let _ = held.responder.send(Err(error));
        }
        if expired {
            self.wake();
        }
    }

    /// Cancel a held request by its op, if it hasn't gone to the Mac. One
    /// that went (and lost its reply) stays held: it goes again with its op,
    /// and the Mac answers it without running it twice.
    pub fn cancel_held(&mut self, op: &str) -> Result<(), Error> {
        let at = self.resend.iter().position(|held| held.op == op && !held.sent);
        let held = at.map(|at| self.resend.remove(at)).ok_or(Error::AlreadySent)?;
        let _ = held.responder.send(Err(Error::Cancelled));
        self.wake();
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
        self.details.clear();
        self.ext.clear();
        self.notifications.clear();
        self.withdrawn_notifications.clear();
        self.approvals.clear();
        self.app_notifications.clear();
        self.dirty.approvals = true;
        self.dirty.app_notifications = true;
        self.projects.clear();
        self.dirty.projects = true;
        self.thread_bytes = 0;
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
    pub fn call(&mut self, request: Request, responder: Option<Responder>) -> Result<(), Error> {
        self.call_made(request, responder, None).map_err(|(error, _)| error)
    }

    /// [`Session::call`], answering a failure through `responder` too, so
    /// whoever waits on it hears of every outcome in one place. A held
    /// message or new thread counts its [`HOLD_MS`] from `made_ms` (the
    /// [`Clock`]'s time when the user made it: it may have waited for its
    /// images to upload first) rather than from now.
    pub fn request(&mut self, request: Request, responder: Responder, made_ms: Option<u64>) {
        self.forget_cancelled();
        if let Err((error, Some(responder))) = self.call_made(request, Some(responder), made_ms) {
            let _ = responder.send(Err(error));
        }
    }

    /// Requests whose caller stopped waiting (dropped its receiver: a read
    /// it no longer needs) are forgotten, before another goes: their reply,
    /// if it comes, is dropped as unknown, and they don't pile up.
    fn forget_cancelled(&mut self) {
        self.pending.retain(|_, p| !matches!(p, Pending::Call(Some(r)) if r.is_canceled()));
    }

    /// How many requests wait for a reply (tests).
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn call_made(
        &mut self,
        request: Request,
        responder: Option<Responder>,
        made_ms: Option<u64>,
    ) -> Result<(), (Error, Option<Responder>)> {
        let (op, responder) = match (op_of(&request).map(str::to_owned), responder) {
            (Some(op), Some(responder)) => (op, responder),
            (_, responder) => {
                if !self.ready() {
                    return Err((Error::NotConnected, responder));
                }
                self.send(request, Pending::Call(responder));
                return Ok(());
            }
        };
        if !self.ready() && !self.can_hold() {
            return Err((Error::NotConnected, Some(responder)));
        }
        if self.held_count() >= MAX_HELD {
            return Err((Error::TooManyWaiting, Some(responder)));
        }
        let since_ms = made_ms.unwrap_or_else(|| self.clock.now());
        let held = Held { op, request, responder, since_ms, sent: false };
        if self.ready() {
            self.admit(held);
            self.arm_hold_check();
        } else {
            self.resend.push(held);
            if matches!(self.phase, Phase::Unreachable(_)) {
                self.arm_hold_check();
            }
        }
        // Whoever shows held ops hears of this one ([`Changes::held`]).
        self.wake();
        Ok(())
    }

    /// From now on a new thread (`NewThread`, first sent or sent again) goes
    /// only once this connection's project list has come and lists its
    /// `cwd` exactly ([`Session::admit`]): a computer's promise to its user
    /// that a workspace's thread starts in the project it's about, not in a
    /// folder the host stopped offering. A phone, which may start one in a
    /// folder inside a project, doesn't ask for it.
    pub fn exact_new_threads(&mut self) {
        self.exact_new_threads = true;
    }

    /// Whether a new thread may start in project `cwd` (its path on the
    /// host) now: `Some(true)` once this connection's project list has come
    /// and lists it exactly, `Some(false)` when it came without it, `None`
    /// until it comes (not connected, or just welcomed). Only this
    /// connection's list counts: it starts over with every Welcome.
    pub fn offers_project(&self, cwd: &str) -> Option<bool> {
        (self.ready() && self.projects_fresh).then(|| self.projects.iter().any(|p| p.path == cwd))
    }

    /// Send `held` now, connected, if it may go: a new thread only once this
    /// connection's project list has its project ([`Session::offers_project`]),
    /// else it waits in `resend` for the list. If the list hasn't it, it
    /// stops: one that never went out is refused ([`Error::ProjectGone`]);
    /// one that went on an earlier connection may have run, so it's
    /// unconfirmed and keeps its op, never sent again. One past
    /// [`HOLD_MS`] never goes, whatever the list says: the host's memory of
    /// its op may be gone by now, so sending it again could run it twice.
    fn admit(&mut self, held: Held) {
        if self.clock.now().saturating_sub(held.since_ms) >= HOLD_MS {
            let error = if held.sent { Error::Unconfirmed } else { Error::Expired };
            let _ = held.responder.send(Err(error));
            self.wake();
            return;
        }
        // Recheck after every reconnect. Old hosts ignore unknown send fields.
        let selections = match &held.request {
            Request::Send { mentions, .. } => !mentions.is_empty(),
            Request::NewThread(new) => !new.mentions.is_empty(),
            _ => false,
        };
        if selections && !self.granted(Feature::Mentions) {
            let error = if held.sent {
                Error::Unconfirmed
            } else {
                Error::NotGranted { reason: "Update the computer to send mentions.".into() }
            };
            let _ = held.responder.send(Err(error));
            self.wake();
            return;
        }
        // A role never goes to a host that would start the thread without it.
        let role = matches!(&held.request, Request::NewThread(new) if new.role.is_some());
        if role && !self.granted(Feature::Roles) {
            let error = if held.sent {
                Error::Unconfirmed
            } else {
                Error::NotGranted {
                    reason: "Update the app on that computer to start a thread there as the \
                             coordinator."
                        .into(),
                }
            };
            let _ = held.responder.send(Err(error));
            self.wake();
            return;
        }
        // A phone's role is Orchestrate. The grant outlives the host's plugin;
        // this connection's list says whether it can give roles now, with any
        // project's `orchestrate` (the new thread's own may be gone). A
        // computer's (`exact_new_threads`) can be any role: the host answers.
        if role && !self.exact_new_threads {
            if !self.projects_fresh {
                self.resend.push(held);
                return;
            }
            if !self.projects.iter().any(|p| p.orchestrate.is_some()) {
                let error = if held.sent {
                    Error::Unconfirmed
                } else {
                    Error::NotGranted { reason: proto::ROLES_OFF.to_owned() }
                };
                let _ = held.responder.send(Err(error));
                self.wake();
                return;
            }
        }
        let offered = match &held.request {
            // A chat with no project names no folder: the list must have
            // the "No project" group.
            Request::NewThread(new) if self.exact_new_threads => {
                self.offers_project(if new.projectless { proto::PROJECTLESS_KEY } else { &new.cwd })
            }
            _ => Some(true),
        };
        match offered {
            Some(true) => self.send(held.request.clone(), Pending::Retry(Box::new(held))),
            None => self.resend.push(held),
            Some(false) => {
                let error = if held.sent { Error::Unconfirmed } else { Error::ProjectGone };
                let _ = held.responder.send(Err(error));
                self.wake();
            }
        }
    }

    /// [`Session::request`] for an image a new thread's first message takes,
    /// that thread being in `project` (its path on the host; local metadata
    /// that never goes on the wire). It's checked against this connection's
    /// project list right before the `Upload` goes out: without that
    /// project, nothing is sent ([`Error::ProjectGone`]); before the list
    /// comes, it isn't either ([`Error::NotConnected`]: it goes again once
    /// connected). An existing thread's images go by [`Session::request`].
    pub fn upload_for_new_thread(&mut self, request: Request, responder: Responder, project: &str) {
        match self.offers_project(project) {
            Some(true) => self.request(request, responder, None),
            Some(false) => drop(responder.send(Err(Error::ProjectGone))),
            None => drop(responder.send(Err(Error::NotConnected))),
        }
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

    /// Connected and welcomed: requests go out now.
    pub fn ready(&self) -> bool {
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
                self.lost(format!("Couldn't send to the computer ({error})"));
            }
        }
    }

    /// A request that couldn't go out: one with an op waits for the next
    /// connection; others fail (their responder drops, which reads as
    /// disconnected, and a detail says so).
    fn hold(&mut self, pending: Pending) {
        match pending {
            Pending::Retry(held) => self.resend.push(*held),
            Pending::Detail { key, load } => {
                self.details.fail(&key, load, "Not connected to the computer".to_owned());
                self.wake();
            }
            Pending::Hello
            | Pending::Open { .. }
            | Pending::Earlier { .. }
            | Pending::Tagged(_)
            | Pending::Call(_) => {}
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
    pub fn confirm_pairing(&mut self, matches: bool) {
        let Phase::Greeting { pairing: Some(comparison) } = &mut self.phase else { return };
        if !matches {
            return self.refuse(PAIRING_CANCELLED.to_owned());
        }
        comparison.confirmed = true;
        let dropped = comparison.dropped;
        match comparison.held.take() {
            Some(welcome) => self.pairing_welcome(*welcome, dropped),
            None => {
                self.dirty.connection = true;
                self.wake();
            }
        }
    }

    /// Show a thread: get the end of its transcript and follow it. Again for
    /// one already open: the caller gets all of it again.
    ///
    /// Opening a thread marks it seen, unless this client asked for
    /// [`Feature::SeenApart`]. Then on a host that grants it, it only
    /// follows the thread; on one that doesn't (an older host, where opening
    /// would mark it seen), it waits ([`RawPatch::waiting_for_visit`]) until
    /// [`Session::mark_seen`] says the user looked.
    pub fn open_thread(&mut self, thread: String) {
        self.open.insert(thread.clone(), Transcript::new());
        self.details.forget_thread(&thread);
        self.wake();
        if !self.ready() {
            return;
        }
        if self.open_marks_unasked() {
            if let Some(t) = self.open.get_mut(&thread) {
                t.wait_for_visit();
            }
        } else {
            self.send_open(thread, OPEN_ITEMS);
        }
    }

    /// The user looked at `thread` (a focused visit): clear its unseen mark
    /// on the host. On a host without [`Feature::SeenApart`] that takes
    /// opening it: an open thread opens again (waiting for this or not); one
    /// that isn't open is left alone. Ignored while disconnected: call it
    /// again once connected if the user is still looking.
    pub fn mark_seen(&mut self, thread: &str) {
        if !self.ready() {
            return;
        }
        if self.granted(Feature::SeenApart) {
            let request = Request::MarkSeen { thread: thread.to_owned() };
            return self.send(request, Pending::Call(None));
        }
        let Some(t) = self.open.get_mut(thread) else { return };
        let last = t.len().clamp(OPEN_ITEMS as usize, REOPEN_MAX);
        t.visited();
        self.send_open(thread.to_owned(), u32::try_from(last).unwrap_or(OPEN_ITEMS));
        self.wake();
    }

    /// Whether opening a thread now would mark it seen when this client
    /// asked for it not to: the host didn't grant [`Feature::SeenApart`].
    fn open_marks_unasked(&self) -> bool {
        self.features.contains(&Feature::SeenApart) && !self.granted(Feature::SeenApart)
    }

    pub fn close_thread(&mut self, thread: &str) {
        self.details.forget_thread(thread);
        if self.open.remove(thread).is_some() && self.ready() {
            let request = Request::CloseThread { thread: thread.to_owned() };
            self.send(request, Pending::Call(None));
        }
    }

    /// Read further back in an open thread, if there's more and it isn't
    /// already reading.
    pub fn load_earlier(&mut self, thread: &str) {
        let ready = self.ready();
        let Some(t) = self.open.get_mut(thread) else { return };
        let Some(before) = t.first_id().filter(|_| ready && t.can_load_earlier()) else {
            return;
        };
        t.set_loading_earlier();
        let count = t.earlier_count(EARLIER_ITEMS, MAX_EARLIER_ITEMS);
        let request = Request::EarlierItems { thread: thread.to_owned(), before, count };
        self.send(request, Pending::Earlier { thread: thread.to_owned() });
        self.wake();
    }

    /// Fetch `part` of item `item` of an open thread, as the caller holds it
    /// (its [`proto::ItemMeta::rev`]): [`Changes::details`] says when it's
    /// loading, ready or failed. Needs [`Feature::RichItems`] and
    /// [`Feature::ItemDetail`]. Asking again for what's loading or loaded at
    /// that revision changes nothing.
    pub fn request_detail(&mut self, thread: &str, item: u64, part: DetailPart) {
        let key = DetailKey { thread: thread.to_owned(), item, part };
        let rev = self.open.get(thread).and_then(|t| t.rev_of(item));
        let why = if !self.granted(Feature::ItemDetail) || !self.granted(Feature::RichItems) {
            Some("The host doesn't send item details")
        } else if rev.is_none() {
            Some("That item isn't held")
        } else {
            None
        };
        self.wake();
        if let Some(why) = why {
            return self.details.refuse(key, why.to_owned());
        }
        let rev = rev.unwrap_or_default();
        if let Some((request, load)) = self.details.start(key.clone(), rev) {
            self.send(Request::ItemDetail(request), Pending::Detail { key, load });
        }
    }

    /// Send `request` for the [`Extension`], if connected: its reply goes
    /// to [`Extension::reply`] with `tag` (`None`: nobody waits for it).
    /// Whether it went.
    pub fn send_tagged(&mut self, request: Request, tag: Option<u64>) -> bool {
        if !self.ready() {
            return false;
        }
        let pending = tag.map_or(Pending::Call(None), Pending::Tagged);
        self.send(request, pending);
        true
    }

    /// The extension no longer wants the reply to its request tagged `tag`
    /// (superseded or given up): it's forgotten, so a host that never
    /// answers can't grow what waits on it.
    pub fn forget_tagged(&mut self, tag: u64) {
        self.pending.retain(|_, p| !matches!(p, Pending::Tagged(t) if *t == tag));
    }

    /// Carry out what the extension asked for.
    fn ext_done(&mut self, out: ExtOut) {
        if !out.redraw.is_empty() {
            for transcript in self.open.values_mut() {
                for which in &out.redraw {
                    transcript.redraw(*which);
                }
            }
            self.wake();
        }
        if let Some(why) = out.hang_up {
            // Nothing it asked for goes on this connection. It waits before
            // connecting again, from 1 s doubling to a minute, counted
            // across connections (a Welcome doesn't start it over); after
            // ten quiet minutes the count starts over.
            let now = self.clock.now();
            if now.saturating_sub(self.last_hang_up) > HANG_UP_FORGIVEN_MS {
                self.hang_ups = 0;
            }
            self.last_hang_up = now;
            let delay_ms = hang_up_delay(self.hang_ups);
            self.hang_ups = self.hang_ups.saturating_add(1);
            self.close_socket();
            self.fail_pending();
            self.set_timer(delay_ms);
            self.set_phase(Phase::Waiting { delay_ms, error: why, unknown_device: false });
            self.wake();
            return;
        }
        for (request, tag) in out.requests {
            self.send_tagged(request, tag);
        }
        if out.changed {
            self.wake();
        }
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
                    Phase::Greeting { pairing: Some(c) } if !c.confirmed => {
                        c.held = Some(Box::new(welcome))
                    }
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
                self.refuse("The computer sent an unexpected connection response".to_owned());
            }
            (Pending::Open { thread }, result) => {
                let Some(t) = self.open.get_mut(&thread) else { return };
                match result {
                    ReplyResult::Ok(Response::Transcript(transcript)) => t.replace(transcript),
                    ReplyResult::Ok(_) => {
                        t.fail("The computer sent something unexpected".to_owned())
                    }
                    ReplyResult::Error(error) => t.fail(error),
                }
                self.wake();
            }
            (Pending::Earlier { thread }, result) => {
                let Some(t) = self.open.get_mut(&thread) else { return };
                match result {
                    ReplyResult::Ok(Response::Transcript(transcript)) => t.prepend(transcript),
                    ReplyResult::Ok(_) => {
                        t.fail("The computer sent something unexpected".to_owned())
                    }
                    ReplyResult::Error(error) => t.fail(error),
                }
                self.wake();
            }
            (Pending::Tagged(tag), result) => {
                let mut out = ExtOut::default();
                self.ext.reply(tag, result, &mut out);
                self.ext_done(out);
            }
            (Pending::Detail { key, load }, result) => {
                let next = match result {
                    ReplyResult::Ok(Response::ItemDetail(chunk)) => {
                        self.details.chunk(&key, load, chunk)
                    }
                    ReplyResult::Ok(_) => {
                        self.details.fail(
                            &key,
                            load,
                            "The computer sent something unexpected".into(),
                        );
                        None
                    }
                    ReplyResult::Error(error) => {
                        self.details.fail(&key, load, error);
                        None
                    }
                };
                if let Some(request) = next {
                    self.send(Request::ItemDetail(request), Pending::Detail { key, load });
                } else {
                    self.wake();
                }
            }
            (Pending::Retry(held), result) => {
                let result = match result {
                    ReplyResult::Ok(response) => Ok(response),
                    ReplyResult::Error(reason) => Err(Error::Host { reason }),
                };
                let _ = held.responder.send(result);
                self.wake();
            }
            (Pending::Call(responder), result) => {
                if let Some(responder) = responder {
                    let result = match result {
                        ReplyResult::Ok(response) => Ok(response),
                        ReplyResult::Error(reason) => Err(Error::Host { reason }),
                    };
                    let _ = responder.send(result);
                }
            }
        }
    }

    fn welcome(&mut self, welcome: proto::Welcome) {
        if welcome.protocol != proto::PROTOCOL {
            let message = format!(
                "The computer speaks version {} of the protocol and this app speaks {}: update the older one",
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
        if !proto::mac_id_ok(&welcome.mac_id) || welcome.mac_id != server.paths.server_id {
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
        let paths = ServerPaths { server_id: welcome.mac_id.clone(), tailnet, lan };
        let paths_changed = server.paths != paths;
        server.paths = paths.clone();
        if let Credentials::PairingCode { .. } = server.credentials {
            let Some(token) = welcome.token else {
                return self.refuse("The computer didn't finish pairing this device".to_owned());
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
        if *self.plugins != *welcome.plugins {
            self.plugins = welcome.plugins.into();
            self.dirty.plugins = true;
        }
        // What this connection may use: what was asked and granted both.
        self.granted = Feature::granted(&self.features, &welcome.features);
        // The threads come again now; held ones stay shown until the end
        // of the list says which are gone.
        self.listed = self.granted(Feature::ThreadsListed).then(HashSet::new);
        // Item revisions are this connection's (they start again with the
        // host): details held from the last one are out of date.
        self.details.outdate_all();
        let mut out = ExtOut::default();
        let computer_catalog =
            welcome.computer_catalog.filter(|_| self.granted.contains(&Feature::DesktopViews));
        self.ext.computer_catalog(computer_catalog);
        self.ext.welcome(&welcome.host_version, welcome.catalog, &mut out);
        for which in std::mem::take(&mut out.redraw) {
            for transcript in self.open.values_mut() {
                transcript.redraw(which);
            }
        }
        self.set_phase(Phase::Ready {
            host_name: welcome.host_name,
            host_version: welcome.host_version,
        });
        // Whatever comes now replaces what was held: open shown threads
        // again. Unless opening would mark them seen when this client asked
        // it not to: those wait for the user to look (`mark_seen`).
        let defer = self.open_marks_unasked();
        let mut reopen: Vec<_> = self
            .open
            .iter_mut()
            .filter_map(|(thread, t)| {
                if defer {
                    t.wait_for_visit();
                    return None;
                }
                let last = t.len().clamp(OPEN_ITEMS as usize, REOPEN_MAX);
                Some((thread.clone(), u32::try_from(last).unwrap_or(OPEN_ITEMS)))
            })
            .collect();
        reopen.sort();
        for (thread, last) in reopen {
            self.send_open(thread, last);
        }
        // And what the extension sends again (the plugin views it shows).
        self.ext_done(out);
        // Requests the last connection lost, with their ops: the Mac does
        // each at most once. New threads wait for this connection's project
        // list ([`Session::admit`]).
        self.expire_held();
        self.projects_fresh = false;
        for held in std::mem::take(&mut self.resend) {
            self.admit(held);
        }
        // Those waiting for the list still have a limit, list or not.
        self.arm_hold_check();
    }

    /// Keep a thread's summary, within [`limits`]: one past them is dropped
    /// (a new one when there are too many, or any too big), and an earlier
    /// version of it stays.
    fn keep_thread(&mut self, summary: proto::ThreadSummary) {
        if !limits::summary_ok(&summary) {
            return;
        }
        if self.threads.get(&summary.id) == Some(&summary) {
            return;
        }
        let size = limits::summary_bytes(&summary);
        let old = self.threads.get(&summary.id).map_or(0, limits::summary_bytes);
        let new = !self.threads.contains_key(&summary.id);
        if (new && self.threads.len() >= limits::MAX_THREADS)
            || self.thread_bytes - old + size > limits::MAX_SUMMARIES_BYTES
        {
            return;
        }
        self.thread_bytes = self.thread_bytes - old + size;
        self.dirty.removed.remove(&summary.id);
        self.dirty.threads.insert(summary.id.clone());
        self.threads.insert(summary.id.clone(), summary);
    }

    /// Forget a thread the host no longer lists.
    fn drop_thread(&mut self, thread: String) {
        if let Some(old) = self.threads.remove(&thread) {
            self.thread_bytes -= limits::summary_bytes(&old);
            self.dirty.threads.remove(&thread);
            self.dirty.removed.insert(thread);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Projects { projects } => {
                let kept = limits::projects_kept(projects);
                if self.projects != kept {
                    self.projects = kept;
                    self.dirty.projects = true;
                }
                if self.ready() {
                    // New threads waiting for it go, or stop, now.
                    self.projects_fresh = true;
                    for held in std::mem::take(&mut self.resend) {
                        self.admit(held);
                    }
                    self.arm_hold_check();
                }
            }
            Event::Thread(summary) => {
                if let Some(listed) = &mut self.listed {
                    listed.insert(summary.id.clone());
                }
                self.keep_thread(summary);
            }
            Event::ThreadRemoved { thread } => self.drop_thread(thread),
            Event::ThreadsListed => {
                // Archived or deleted while this client was away.
                let Some(listed) = self.listed.take() else { return };
                let gone: Vec<String> =
                    self.threads.keys().filter(|id| !listed.contains(*id)).cloned().collect();
                for thread in gone {
                    self.drop_thread(thread);
                }
            }
            Event::Items { thread, items, len } => {
                let ready = self.ready();
                let defer = self.open_marks_unasked();
                let Some(t) = self.open.get_mut(&thread) else { return };
                // Details held for an older version of an item are out of date.
                for item in &items {
                    let rev = item.meta.as_ref().map(|meta| meta.rev);
                    self.details.item_changed(&thread, item.id, rev);
                }
                if t.apply(items, len) == Applied::Resync && ready {
                    // Opening it again would mark it seen on this host when
                    // this client asked it not to: wait for the user to look.
                    if defer {
                        t.wait_for_visit();
                    } else {
                        let last = t.len().clamp(OPEN_ITEMS as usize, REOPEN_MAX);
                        self.send_open(thread, u32::try_from(last).unwrap_or(OPEN_ITEMS));
                    }
                }
            }
            Event::Notify(notification) => {
                self.withdrawn_notifications.retain(|t| t != &notification.thread);
                self.notifications.retain(|n| n.thread != notification.thread);
                self.notifications.push(notification);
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
                self.dirty.plugins = true;
                let mut out = ExtOut::default();
                self.ext.plugins_changed(&mut out);
                self.ext_done(out);
            }
            Event::ArchivedChanged => self.dirty.archive = true,
            Event::Approvals { approvals } => {
                self.approvals = approvals;
                self.dirty.approvals = true;
            }
            Event::AppNotifications { notifications } => {
                self.app_notifications = notifications;
                self.dirty.app_notifications = true;
            }
            Event::Unknown => return,
            // Plugin views and what their taps set off: the extension's.
            event => {
                let mut out = ExtOut::default();
                self.ext.event(event, &mut out);
                return self.ext_done(out);
            }
        }
        self.wake();
    }

    /// Ask the caller to take changes ([`Effect::Wake`]), once until it
    /// does: for what an extension keeps outside the session's calls.
    pub fn wake(&mut self) {
        if !self.woken {
            self.woken = true;
            self.effects.push(Effect::Wake);
        }
    }

    // -----------------------------------------------------------------------
    // What the app sees

    pub fn connection(&self) -> Connection {
        match &self.phase {
            Phase::Unpaired => Connection::NotPaired,
            Phase::Paused => Connection::Paused,
            Phase::Refused(message) => Connection::Refused { message: message.clone() },
            Phase::Unreachable(reason) => Connection::Unreachable { reason: reason.clone() },
            Phase::Greeting { pairing: Some(c) } => {
                Connection::Pairing { code: c.code.clone(), confirmed: c.confirmed }
            }
            Phase::Opening | Phase::Handshaking | Phase::Greeting { .. } => {
                Connection::Connecting { attempt: self.attempt }
            }
            Phase::Ready { host_name, host_version } => Connection::Connected {
                host_name: host_name.clone(),
                host_version: host_version.clone(),
            },
            Phase::Waiting { delay_ms, error, unknown_device } => Connection::Waiting {
                attempt: self.attempt,
                retry_in_ms: *delay_ms,
                error: error.clone(),
                unknown_device: *unknown_device,
            },
        }
    }

    /// Everything that changed since the caller last took changes. The next
    /// change wakes it again.
    pub fn take_changes(&mut self) -> Changes {
        self.woken = false;
        let dirty = std::mem::take(&mut self.dirty);
        let mut transcripts: Vec<_> =
            self.open.iter_mut().filter_map(|(thread, t)| t.take_patch(thread)).collect();
        transcripts.sort_by(|a, b| a.thread.cmp(&b.thread));
        Changes {
            connection: dirty.connection.then(|| self.connection()),
            projects: dirty.projects.then(|| self.projects.clone()),
            synced: Some(self.ready() && self.projects_fresh),
            threads: dirty.threads.iter().filter_map(|id| self.threads.get(id).cloned()).collect(),
            removed_threads: dirty.removed.into_iter().collect(),
            archive_changed: dirty.archive,
            transcripts,
            notifications: std::mem::take(&mut self.notifications),
            withdrawn_notifications: std::mem::take(&mut self.withdrawn_notifications),
            plugins: dirty.plugins.then(|| self.plugins.clone()),
            details: self.details.take_updates(),
            held: self.held_changes(),
            granted: ((dirty.connection || dirty.granted) && self.ready())
                .then(|| self.granted.clone()),
            approvals: dirty.approvals.then(|| self.approvals.clone()),
            app_notifications: dirty.app_notifications.then(|| self.app_notifications.clone()),
        }
    }

    /// The held ops now, if they aren't what was last reported.
    fn held_changes(&mut self) -> Option<Vec<HeldOp>> {
        let waiting = self.resend.iter();
        let pending = self.pending.values().filter_map(|p| match p {
            Pending::Retry(held) => Some(&**held),
            _ => None,
        });
        let mut now: Vec<HeldOp> = waiting
            .chain(pending)
            .map(|held| HeldOp { op: held.op.clone(), sent: held.sent })
            .collect();
        now.sort_by(|a, b| a.op.cmp(&b.op));
        if self.reported_held.as_deref() == Some(now.as_slice()) {
            return None;
        }
        self.reported_held = Some(now.clone());
        Some(now)
    }

    /// Report everything held again with the next changes: the projects,
    /// every thread, the plugins, the granted features, the approval cards
    /// and app notifications, and each open transcript whole. For a caller
    /// that dropped what came before (it took a pairing's changes as not yet
    /// its own, say).
    pub fn report_all(&mut self) {
        self.dirty.projects = true;
        self.dirty.plugins = true;
        self.dirty.granted = true;
        self.dirty.approvals = true;
        self.dirty.app_notifications = true;
        self.dirty.threads.extend(self.threads.keys().cloned());
        self.reported_held = None;
        for transcript in self.open.values_mut() {
            transcript.report_all();
        }
        self.wake();
    }

    /// How many projects and threads the host shares, as kept.
    pub fn counts(&self) -> (usize, usize) {
        (self.projects.len(), self.threads.len())
    }

    /// The host's plugins, as its transcripts name them (`hal call` rows).
    pub fn plugins(&self) -> Arc<[proto::PluginName]> {
        self.plugins.clone()
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
