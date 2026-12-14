//! The remote API's listener and connections, off the main thread.
//!
//! Each connection gets two threads. The reader does the WebSocket
//! handshake (the path, no `Origin`, and `tailscale serve`'s word on the
//! Tailscale user), then the Noise handshake (`hal_remote_proto::secure`)
//! and the sealed Hello that proves the app knows the secret, and only then
//! hands the main thread anything: [`Inbound::Connected`], each request,
//! [`Inbound::Closed`]. Pairing waits on the user's Allow in Settings
//! ([`Inbound::PairRequest`]). The writer seals and sends what the main
//! thread queues on the connection's [`Outbox`], plus a ping now and then so
//! a phone that vanished is noticed. Frames the reader's side of the
//! WebSocket protocol must send (pongs, the closing handshake) go through
//! the writer too, so the two never interleave on the socket.
//!
//! A paired phone can't pile work up on the Mac: each connection has at
//! most [`MAX_IN_FLIGHT`] requests waiting on the main thread or with
//! replies not yet written, and [`MAX_IN_FLIGHT_BYTES`] of replies (a
//! reply's size counts against its request's place once it's queued; an
//! image's is reserved before the file is read, [`Permit::reserve`]). Past
//! either, its reader stops reading (it waits for a place before reading
//! the next request) until replies are written, so TCP slows the phone
//! down. Nothing is dropped: a phone loading several
//! big images over a slow link just waits. What else waits to be written
//! (events) is capped too ([`OUTBOX_LEN`], [`OUTBOX_BYTES`]): a phone that
//! stops reading those is dropped. So is one that reads nothing at all: a
//! write that makes no progress for [`WRITE_TIMEOUT`] ends the connection,
//! its reader's wait included.

#[cfg(windows)]
use std::os::windows::io::AsRawSocket as Pollable;
#[cfg(unix)]
use std::os::{
    fd::AsRawFd as Pollable,
    unix::net::{UnixListener, UnixStream},
};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use futures::channel::mpsc::UnboundedSender;
use hal_remote_proto::{
    ClientMessage, Feature, Mode, PROTOCOL, PluginName, ReplyResult, Request, Response,
    ServerMessage, WS_PATH, Welcome,
    secure::{self, Auth, Channel, HostOpening, Refusal, RefusalReason},
};
use tungstenite::{
    Message, WebSocket,
    handshake::server::{ErrorResponse, Request as HttpRequest, Response as HttpResponse},
    http::StatusCode,
    protocol::{Role, WebSocketConfig},
};

use super::devices;

/// How long a new connection has, all told, to finish its handshake.
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
/// How much a connection may send before its handshake is done: the HTTP
/// upgrade, the opening and the Hello, pings and all.
const HELLO_BUDGET: usize = 8 * 1024;
/// How long a pairing waits for the user's Allow, looking for the answer
/// this often.
const PAIR_TIMEOUT: Duration = Duration::from_secs(120);
const PAIR_POLL: Duration = Duration::from_millis(250);
/// The largest frame taken once the channel is up (a sealed piece of a
/// message: Noise's limit, with room for the WebSocket's own framing).
const MAX_FRAME: usize = 70 * 1024;
/// Connections at once (all paths), and of those still in their
/// handshake, per path: strangers on the local network can't use up the
/// places a phone coming over Tailscale needs.
const MAX_CONNECTIONS: usize = 16;
const MAX_UNAUTHENTICATED: usize = 4;
/// Messages queued for a connection before it counts as fallen behind and
/// is dropped.
const OUTBOX_LEN: usize = 1024;
/// Bytes queued for a connection (its messages before sealing, replies
/// aside: those count against [`MAX_IN_FLIGHT_BYTES`]) before it counts as
/// fallen behind and is dropped. One message bigger than this still goes,
/// alone.
const OUTBOX_BYTES: usize = 64 << 20;
/// Requests a connection may have under way at once (passed to the main
/// thread and not yet answered, or answered and not yet written), and the
/// bytes of their replies. Past either, its reader waits before reading
/// more. An image's reply waits for room before it's made; one alone goes
/// whatever its size.
///
/// What this bounds is an honest phone's backlog over a slow link, not a
/// hostile one: a request's own size isn't counted (the reader holds one at
/// a time, up to the protocol's message limit), and replies the main thread
/// builds (a transcript, the archived threads) are counted once they're
/// queued, not before. Only a paired phone gets this far, and a paired
/// phone has the Mac's full power anyway (it can have an agent run any
/// command), so memory it could make the Mac use isn't a boundary to
/// defend.
const MAX_IN_FLIGHT: usize = 16;
const MAX_IN_FLIGHT_BYTES: usize = 32 << 20;
/// How long a Tailscale login check stays good for letting new connections
/// in. Older, a new connection checks again first (see [`Recheck`]).
pub const LOGIN_FRESH: Duration = Duration::from_secs(30);
/// How long a check that found something wrong holds before a new
/// connection looks again: short, as right after the Mac wakes Tailscale
/// may still be starting (or the CLI slow), and phones reconnect then.
pub const FAILURE_FRESH: Duration = Duration::from_secs(3);
/// How often the writer pings a quiet connection.
#[cfg(not(test))]
const PING_EVERY: Duration = Duration::from_secs(40);
/// In tests, with room for a test thread a loaded machine runs late
/// (`IDLE_TIMEOUT` minus this) before a quiet client is dropped.
#[cfg(test)]
const PING_EVERY: Duration = Duration::from_millis(500);
/// How often the writer pings a quiet background notifications connection:
/// slow enough to let a phone's cellular radio sleep between keepalives.
#[cfg(not(test))]
const NOTIFICATIONS_PING_EVERY: Duration = Duration::from_secs(240);
#[cfg(test)]
const NOTIFICATIONS_PING_EVERY: Duration = Duration::from_secs(1);
/// How long a write may go without any of it going out before the
/// connection is dropped: a phone that stopped reading (or a network that
/// stopped carrying) would otherwise hold its writer, and its reader
/// waiting for room, for good.
#[cfg(not(test))]
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(test)]
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a connection may stay silent (no pong either) before it's
/// dropped: a phone that went away without closing.
#[cfg(not(test))]
const IDLE_TIMEOUT: Duration = Duration::from_secs(100);
#[cfg(test)]
const IDLE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a background notifications connection may stay silent before
/// it's dropped.
#[cfg(not(test))]
const NOTIFICATIONS_IDLE_TIMEOUT: Duration = Duration::from_secs(540);
/// Well past `IDLE_TIMEOUT`: a test stays quiet between the two, and a
/// sleep can run long on a loaded machine.
#[cfg(test)]
const NOTIFICATIONS_IDLE_TIMEOUT: Duration = Duration::from_secs(6);

fn ping_interval(mode: Mode) -> Duration {
    match mode {
        Mode::Full => PING_EVERY,
        Mode::Notifications => NOTIFICATIONS_PING_EVERY,
    }
}

fn idle_timeout(mode: Mode) -> Duration {
    match mode {
        Mode::Full => IDLE_TIMEOUT,
        Mode::Notifications => NOTIFICATIONS_IDLE_TIMEOUT,
    }
}

/// What the connections' threads share with the main thread.
pub struct Shared {
    pub devices: devices::Store,
    /// The Tailscale login connections must come from (`tailscale serve`
    /// says whose device it is), and when that was checked.
    pub login: Mutex<Login>,
    /// One connection at a time checks Tailscale again ([`Recheck`]); the
    /// others wait, then use what it found.
    pub rechecking: Mutex<()>,
    /// The pairing code on offer, as Settings shows it (it holds the code:
    /// never logged).
    pub offer: Mutex<Option<super::Offer>>,
    /// What a Welcome says about this Mac and how to reach it.
    pub paths: Mutex<Paths>,
    /// The plugins a Welcome names, kept up to date by the main thread.
    pub plugins: Mutex<Versioned<Vec<PluginName>>>,
    /// What a Welcome says the plugins offer the phone, kept up to date by
    /// the main thread.
    pub catalog: Mutex<Versioned<hal_remote_proto::Catalog>>,
    /// What a Welcome says the plugins offer a computer that may use
    /// panels (`Feature::DesktopViews`), kept up to date by the main thread.
    pub computer_catalog: Mutex<Versioned<hal_remote_proto::Catalog>>,
    /// Connections open on every listener (a limit for the Mac), and of
    /// those still in their handshake, per path.
    pub open: Arc<AtomicUsize>,
    pub unauthenticated_tailnet: Arc<AtomicUsize>,
    pub unauthenticated_lan: Arc<AtomicUsize>,
}

/// A snapshot shared with connection threads, with a revision incremented on
/// each change so `welcome()` only resends when the value changed between
/// `Response::Welcome` and `Inbound::Connected`.
#[derive(Default)]
pub struct Versioned<T> {
    pub rev: u64,
    pub value: T,
}

/// The [`Versioned::rev`]s that `Response::Welcome` already delivered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WelcomeRevs {
    pub plugins: u64,
    pub catalog: u64,
    pub computer_catalog: u64,
}

/// The Tailscale login connections must come from, as last checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Login {
    /// The Mac's own login, if the last check found everything in order:
    /// Tailscale running and signed in as a user (not tagged), and our
    /// `serve` entry passing our port on to us, without Funnel. `None`:
    /// refuse them all.
    pub user: Option<String>,
    /// When that was found. Older than [`LOGIN_FRESH`] (or never), a new
    /// connection checks again before it's let in.
    pub checked: Option<Instant>,
}

impl Login {
    /// Whether the last check still holds: a good one for [`LOGIN_FRESH`],
    /// one that found something wrong only for [`FAILURE_FRESH`].
    fn fresh(&self) -> bool {
        let lasts = if self.user.is_some() { LOGIN_FRESH } else { FAILURE_FRESH };
        self.checked.is_some_and(|at| at.elapsed() < lasts)
    }

    /// Keep what a look at Tailscale that started at `started` found (the
    /// Mac's login, or why no one may connect), unless one that started
    /// later was kept already: a slow look mustn't undo a newer one's
    /// verdict, either way. Why the phones connected by the Tailscale path
    /// must go, if they must: the look failed, or found another login than
    /// the last (which is let in from now on).
    pub fn record(&mut self, started: Instant, found: Result<String, String>) -> Option<String> {
        if self.checked.is_some_and(|at| at > started) {
            return None;
        }
        self.checked = Some(started);
        let before = self.user.take();
        match found {
            Ok(now) => {
                let changed = before.is_some_and(|was| !was.eq_ignore_ascii_case(&now));
                self.user = Some(now);
                changed.then(|| {
                    "The remote computer is signed in to Tailscale as another user now.".to_owned()
                })
            }
            Err(why) => Some(why),
        }
    }
}

/// Look at Tailscale now (the CLI: slow, and on the connection's thread):
/// the login connections must come from if everything is in order (see
/// [`Login::user`]), else why not.
pub type Recheck = Arc<dyn Fn() -> Result<String, String> + Send + Sync>;

/// This Mac's id and the paths it offers now (`Welcome::mac_id`,
/// `tailnet`, `lan_port`), kept up to date by the main thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Paths {
    pub mac_id: String,
    pub tailnet: Option<String>,
    pub lan_port: Option<u16>,
}

/// Which path a connection came by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// `tailscale serve` (or the test listener standing in for it).
    Tailnet,
    /// The local network.
    Lan,
}

/// How a connection came: its path, which listener took it (each start of
/// one is a listener of its own), and on the Tailscale path the Mac's
/// login it was let in under. The main thread takes it only while all
/// three still hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub via: Via,
    pub listener: u64,
    pub login: Option<String>,
}

/// From a connection to the main thread.
pub enum Inbound {
    /// Said a good hello as `device`; now sends requests.
    Connected {
        conn: u64,
        route: Route,
        device: String,
        mode: Mode,
        /// What its hello asked for and this Mac granted.
        features: Vec<Feature>,
        /// The revisions of plugins/catalogs already sent in `Response::Welcome`.
        welcome_revs: WelcomeRevs,
        out: Outbox,
    },
    /// A request. `permit` holds its place among the connection's requests
    /// under way ([`MAX_IN_FLIGHT`]) until its reply is written: hand it to
    /// [`Outbox::reply`].
    Request { conn: u64, id: u64, request: Request, permit: Permit },
    /// Gone: it closed, or went quiet, or the server stopped.
    Closed { conn: u64 },
    /// A device paired (or was seen): Settings may show it.
    DevicesChanged,
    /// A phone that knows the pairing code asks to pair as `name`: ask the
    /// user (showing `code`, which the phone shows too) and answer.
    /// `computer`: its hello said it's another computer (the prompt warns
    /// what pairing one gives it).
    PairRequest {
        conn: u64,
        route: Route,
        name: String,
        code: String,
        computer: bool,
        answer: mpsc::Sender<bool>,
    },
    /// A pairing the user allowed didn't finish: say why in Settings.
    PairFailed { why: String },
    /// The pairing code on offer was used up (a phone's opening answered).
    CodeUsed,
    /// Bonjour's trouble (`Some`) while re-registering, or that it's back,
    /// for the local-network path's `generation`-th start.
    Bonjour { generation: u64, trouble: Option<String> },
    /// That pairing was answered, gave up or timed out: stop asking.
    /// `allowed`: the user said yes (it may still fail to finish).
    PairDone { conn: u64, allowed: bool },
    /// A connection checked Tailscale again ([`Recheck`]) and it's no longer
    /// in order (`why`), or the Mac's login changed: no one gets in until
    /// it is; hang up on the Tailscale path's phones.
    TailnetChanged { why: String },
    /// The Mac's addresses changed (Tailscale connected or went, Wi-Fi
    /// joined another network): look at Tailscale and the local address
    /// again ([`super::netwatch`]).
    NetworkChanged,
}

/// Where a connection listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listen {
    /// A Unix socket only the user can open: what `tailscale serve` passes
    /// connections on to.
    Unix(PathBuf),
    /// `127.0.0.1:<port>` (`0`: any free port; [`Server::listen`] says
    /// which). With a `prefix`, only requests whose path starts with it are
    /// served: what keeps other users' processes on this Mac, which can open
    /// the port but don't know the prefix, from posing as `tailscale serve`.
    Tcp { port: u16, prefix: Option<PathSecret> },
    /// The local network: every interface (`[::]:<port>`, IPv4 too), or
    /// loopback in tests.
    Lan(std::net::SocketAddr),
}

/// A random path prefix only `tailscale serve`'s entry and this app know
/// ([`Listen::Tcp`]): a bearer credential, so never logged or shown (its
/// `Debug` hides it). A new one for every listener.
#[derive(Clone, PartialEq, Eq)]
pub struct PathSecret(String);

impl PathSecret {
    pub fn new() -> Self {
        PathSecret(devices::random_hex(16))
    }

    /// The prefix itself, for `tailscale serve`'s target and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PathSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PathSecret(…)")
    }
}

/// The path a request asks for once `prefix`'s segment is taken off the
/// front (`/<prefix>/v1/ws` → `/v1/ws`), or `None` if it doesn't start
/// with it. The prefix is compared in constant time.
fn route_path<'a>(path: &'a str, prefix: Option<&PathSecret>) -> Option<&'a str> {
    let Some(prefix) = prefix else { return Some(path) };
    let want = prefix.expose().as_bytes();
    let rest = path.strip_prefix('/')?;
    let (head, tail) = rest.split_at_checked(want.len())?;
    let same = head.bytes().zip(want).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0;
    (same && tail.starts_with('/')).then_some(tail)
}

/// The listener, accepting on its own thread until [`Server::stop`].
pub struct Server {
    listen: Listen,
    /// Which listener this is ([`Route::listener`]): never the same twice.
    generation: u64,
    /// A byte down it stops the accept loop.
    wake: Option<WakeTx>,
    /// The socket file this server made (device, inode): only that one is
    /// removed when it stops, never one a newer server made in its place.
    socket: Option<(u64, u64)>,
    /// The accept loop's thread, joined when it stops: the port is free
    /// again once `stop` returns.
    thread: Option<std::thread::JoinHandle<()>>,
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
static NEXT_LISTENER: AtomicU64 = AtomicU64::new(1);

impl Server {
    /// Listen, and serve each connection on threads of its own. `recheck`:
    /// connections come through `tailscale serve`, so refuse those whose
    /// Tailscale user isn't [`Shared::login`]'s, checking again with it
    /// first when that's stale (never on the LAN listener, which has no
    /// such headers).
    pub fn start(
        listen: Listen,
        recheck: Option<Recheck>,
        shared: Arc<Shared>,
        tx: UnboundedSender<Inbound>,
    ) -> Result<Server, String> {
        let mut socket = None;
        let via = if matches!(listen, Listen::Lan(_)) { Via::Lan } else { Via::Tailnet };
        let recheck = recheck.filter(|_| via == Via::Tailnet);
        let loopback = matches!(&listen, Listen::Lan(addr) if addr.ip().is_loopback());
        let generation = NEXT_LISTENER.fetch_add(1, Ordering::Relaxed);
        let prefix = match &listen {
            Listen::Tcp { prefix, .. } => prefix.clone(),
            _ => None,
        };
        let gate = Gate { recheck, via, listener: generation, loopback, prefix, shared };
        let mut listen = listen;
        let (wake_rx, wake_tx) =
            wake_pair().map_err(|err| format!("Couldn't start listening: {err}"))?;
        let thread = match &mut listen {
            Listen::Unix(path) => {
                let listener = bind_unix(path)?;
                socket = inode(path);
                spawn("remote-listen", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
            Listen::Tcp { port, .. } => {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, *port))
                    .map_err(|err| format!("Couldn't listen on 127.0.0.1:{port}: {err}"))?;
                // The port it got, when any free one would do.
                *port = listener
                    .local_addr()
                    .map_err(|err| format!("Couldn't listen on 127.0.0.1: {err}"))?
                    .port();
                spawn("remote-listen", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
            Listen::Lan(addr) => {
                let listener = bind_lan(*addr)
                    .map_err(|err| format!("Couldn't listen on port {}: {err}", addr.port()))?;
                spawn("remote-lan", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
        };
        Ok(Server { listen, generation, wake: Some(wake_tx), socket, thread: Some(thread) })
    }

    pub fn listen(&self) -> &Listen {
        &self.listen
    }

    /// Which listener this is ([`Route::listener`]).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Stop accepting, and return once the listener is closed (its port free,
    /// its socket file gone). Connections already made go when the main
    /// thread closes their outboxes.
    pub fn stop(mut self) {
        // A byte down the wake pipe ends the accept loop, which drops the
        // listener. Written, not only closed: a process spawned meanwhile may
        // hold the write end open (std sets close-on-exec in a second step).
        if let Some(wake) = self.wake.take() {
            ring(wake);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Listen::Unix(path) = &self.listen
            && self.socket.is_some()
            && inode(path) == self.socket
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
fn inode(_path: &std::path::Path) -> Option<(u64, u64)> {
    None
}

/// A file's (device, inode), to tell it from another made at the same path.
#[cfg(unix)]
fn inode(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

fn spawn(
    name: &str,
    f: impl FnOnce() + Send + 'static,
) -> Result<std::thread::JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map_err(|err| format!("Couldn't start a thread: {err}"))
}

#[cfg(windows)]
pub(super) fn ensure_private_dir(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("Couldn't make {}: {err}", dir.display()))
}

/// Make `dir` (and its parents) if need be, and check it's a real folder
/// of this user's that only they can enter, closing it up if others could.
#[cfg(unix)]
pub(super) fn ensure_private_dir(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|err| format!("Couldn't make {}: {err}", dir.display()))?;
    // SAFETY: `geteuid` only reads the process's credentials.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != me {
        return Err(format!("{} isn't a folder of this user's.", dir.display()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("Couldn't protect {}: {err}", dir.display()))?;
    }
    Ok(())
}

/// Never asked for: [`Listen::Tcp`] stands in for the socket on Windows.
#[cfg(windows)]
fn bind_unix(_path: &std::path::Path) -> Result<TcpListener, String> {
    Err("Tailscale can't pass connections to a socket on Windows.".into())
}

/// The local network's listener. `[::]` takes IPv4 too on macOS and Linux
/// (IPV6_V6ONLY is off there); std sets `SO_REUSEADDR`, so an off and on
/// isn't held up by the last connections' `TIME_WAIT`.
#[cfg(unix)]
fn bind_lan(addr: std::net::SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(addr)
}

/// The local network's listener. Windows makes `[::]` IPv6-only unless
/// told otherwise before `bind`, which std can't do. No `SO_REUSEADDR`:
/// on Windows it would let this bind over another live listener.
#[cfg(windows)]
fn bind_lan(addr: std::net::SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Type};
    let socket =
        socket2::Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&addr.into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

/// The accept loop's wake: a pipe (`poll` waits on it beside the listener).
#[cfg(unix)]
type WakeTx = std::io::PipeWriter;
#[cfg(unix)]
type WakeRx = std::io::PipeReader;

#[cfg(unix)]
fn wake_pair() -> io::Result<(WakeRx, WakeTx)> {
    std::io::pipe()
}

#[cfg(unix)]
fn ring(mut wake: WakeTx) {
    let _ = io::Write::write_all(&mut wake, &[1]);
}

/// The accept loop's wake on Windows, whose `WSAPoll` waits on sockets
/// only: two loopback UDP sockets connected to each other, so the kernel
/// drops a datagram from anyone else.
#[cfg(windows)]
type WakeTx = std::net::UdpSocket;
#[cfg(windows)]
type WakeRx = std::net::UdpSocket;

#[cfg(windows)]
fn wake_pair() -> io::Result<(WakeRx, WakeTx)> {
    let rx = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let tx = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    rx.connect(tx.local_addr()?)?;
    tx.connect(rx.local_addr()?)?;
    Ok((rx, tx))
}

/// A failed send would leave `stop` waiting in `join`: worth a log line.
#[cfg(windows)]
fn ring(wake: WakeTx) {
    if let Err(err) = wake.send(&[1]) {
        log!("[remote] couldn't wake the accept loop: {err}");
    }
}

/// Bind the socket at `path`, in a folder only this user can enter (made
/// so, or checked to be), so no one else can reach it or swap it, even for
/// the moment between binding and setting its mode. Replaces a socket a
/// previous run left behind.
#[cfg(unix)]
fn bind_unix(path: &std::path::Path) -> Result<UnixListener, String> {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
    let dir = path.parent().ok_or("The socket needs a folder.")?;
    ensure_private_dir(dir)?;
    // One left by an earlier run (a restart in place, a crash): nobody
    // answers on it. One that answers is another instance's.
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        if UnixStream::connect(path).is_ok() {
            return Err(format!("Something else is listening on {}.", path.display()));
        }
        let _ = std::fs::remove_file(path);
    }
    let listener = UnixListener::bind(path)
        .map_err(|err| format!("Couldn't listen on {}: {err}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|err| format!("Couldn't protect {}: {err}", path.display()))?;
    Ok(listener)
}

/// A listener the accept loop can wait on.
trait Listener: Pollable {
    type Stream: Socket;
    fn accept_one(&self) -> io::Result<Self::Stream>;
    fn set_nonblocking(&self) -> io::Result<()>;
}

impl Listener for TcpListener {
    type Stream = TcpStream;
    fn accept_one(&self) -> io::Result<TcpStream> {
        let (stream, _) = self.accept()?;
        // macOS hands it the listener's non-blocking mode: reads time out
        // instead.
        stream.set_nonblocking(false)?;
        Ok(stream)
    }
    fn set_nonblocking(&self) -> io::Result<()> {
        TcpListener::set_nonblocking(self, true)
    }
}

#[cfg(unix)]
impl Listener for UnixListener {
    type Stream = UnixStream;
    fn accept_one(&self) -> io::Result<UnixStream> {
        let (stream, _) = self.accept()?;
        stream.set_nonblocking(false)?;
        Ok(stream)
    }
    fn set_nonblocking(&self) -> io::Result<()> {
        UnixListener::set_nonblocking(self, true)
    }
}

/// Whether the listener has a connection (`true`) or the wake socket got
/// its byte (`false`): waits, without a timeout, on both.
#[cfg(windows)]
fn wait_for(listener: &impl Listener, wake: &WakeRx) -> bool {
    use std::os::windows::io::AsRawSocket as _;
    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, SOCKET, WSAPOLLFD, WSAPoll,
    };
    let pollfd = |raw: u64| WSAPOLLFD {
        fd: SOCKET::try_from(raw).unwrap_or(SOCKET::MAX),
        events: POLLRDNORM,
        revents: 0,
    };
    let mut fds = [pollfd(wake.as_raw_socket()), pollfd(listener.as_raw_socket())];
    // SAFETY: two valid `WSAPOLLFD`s on sockets that outlive the call; no
    // timeout: this waits, it doesn't poll.
    let ready = unsafe { WSAPoll(fds.as_mut_ptr(), 2, -1) };
    if ready < 0 {
        log!("[remote] stopped accepting connections: {}", io::Error::last_os_error());
        return false;
    }
    if fds[0].revents != 0 {
        return false;
    }
    // An error alone, no connection: `accept` would fail at once, over and
    // over.
    if fds[1].revents & POLLRDNORM == 0 && fds[1].revents & (POLLERR | POLLHUP | POLLNVAL) != 0 {
        log!("[remote] stopped accepting connections: the listener said {:#x}", fds[1].revents);
        return false;
    }
    true
}

/// Whether the listener has a connection (`true`) or the wake pipe closed
/// (`false`): waits, without a timeout, on both.
#[cfg(unix)]
fn wait_for(listener: &impl Listener, wake: &WakeRx) -> bool {
    use std::os::fd::AsRawFd as _;
    loop {
        let mut fds = [
            libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: two valid `pollfd`s on descriptors that outlive the call;
        // no timeout: this waits, it doesn't poll.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if matches!(err.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                continue;
            }
            log!("[remote] stopped accepting connections: {err}");
            return false;
        }
        if fds[0].revents != 0 {
            return false;
        }
        if fds[1].revents != 0 {
            return true;
        }
    }
}

fn accept_loop(
    listener: &impl Listener,
    wake: &WakeRx,
    gate: &Gate,
    tx: &UnboundedSender<Inbound>,
) {
    // Non-blocking, so a connection that went before `accept` doesn't stall
    // the loop.
    if let Err(err) = listener.set_nonblocking() {
        log!("[remote] couldn't listen: {err}");
        return;
    }
    while wait_for(listener, wake) {
        let Ok(stream) = listener.accept_one() else { continue };
        // The local network's listener answers on every interface: only
        // phones on a private network get past this, before a byte is read
        // or a place is taken.
        if gate.via == Via::Lan
            && !stream.peer_ip().is_some_and(|ip| lan_peer_ok(ip, gate.loopback))
        {
            continue;
        }
        // Too many at once: hang up before reading a byte.
        let Some(open) = Slot::take(&gate.shared.open, MAX_CONNECTIONS) else { continue };
        let waiting = match gate.via {
            Via::Tailnet => &gate.shared.unauthenticated_tailnet,
            Via::Lan => &gate.shared.unauthenticated_lan,
        };
        let Some(unauthenticated) = Slot::take(waiting, MAX_UNAUTHENTICATED) else {
            continue;
        };
        let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
        let (gate, tx) = (gate.clone(), tx.clone());
        let serving = move || {
            let _open = open;
            serve(stream, conn, unauthenticated, &gate, &tx);
        };
        if let Err(err) = spawn("remote-conn", serving) {
            log!("[remote] {err}");
        }
    }
}

/// What a connection's handshake and hello are checked against.
#[derive(Clone)]
struct Gate {
    /// Check the Tailscale login (`tailscale serve`'s headers), with this
    /// to look at Tailscale again when the last look is stale.
    recheck: Option<Recheck>,
    via: Via,
    /// The listener's [`Server::generation`].
    listener: u64,
    /// The LAN listener is on loopback (tests, `HAL_REMOTE_LAN_LOOPBACK`):
    /// loopback peers are let in.
    loopback: bool,
    /// The TCP listener's path prefix ([`Listen::Tcp`]).
    prefix: Option<PathSecret>,
    shared: Arc<Shared>,
}

/// Whether a peer may use the local-network path: a private IPv4 address,
/// a unique-local or link-local IPv6 one (or the IPv4-mapped form of a
/// private one), never Tailscale's ranges, and loopback only when the
/// listener is on loopback.
pub fn lan_peer_ok(ip: std::net::IpAddr, loopback: bool) -> bool {
    use std::net::IpAddr;
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    if ip.is_loopback() {
        return loopback;
    }
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            let unique_local = first & 0xfe00 == 0xfc00 && !super::lan::tailscale_v6(&v6);
            let link_local = first & 0xffc0 == 0xfe80;
            unique_local || link_local
        }
    }
}

/// One of a limited number of places, given back when dropped.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Slot> {
        count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < max).then_some(n + 1))
            .ok()
            .map(|_| Slot(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A socket the server can split between a reader and a writer.
pub trait Socket: Read + Write + Send + Sync + Sized + 'static {
    /// The peer's IP address (`None` on a Unix socket).
    fn peer_ip(&self) -> Option<std::net::IpAddr>;
    fn try_clone_socket(&self) -> io::Result<Self>;
    fn set_timeout(&self, timeout: Duration) -> io::Result<()>;
    /// How long one write may block without progress before it fails.
    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()>;
    fn hang_up(&self);
    /// Whether something (data, the end, an error) is there to read within
    /// `timeout`, without reading it: the pairing wait on Windows, where a
    /// receive that timed out leaves the connection in doubt.
    #[cfg(windows)]
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool>;
}

impl Socket for TcpStream {
    fn peer_ip(&self) -> Option<std::net::IpAddr> {
        self.peer_addr().ok().map(|addr| addr.ip())
    }
    fn try_clone_socket(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn set_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }
    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
        // Windows' `shutdown` doesn't wake a receive already waiting (a
        // silent phone's reader would wait for the idle timeout): cancel it.
        // Later ones fail at once.
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket as _;
            let handle = usize::try_from(self.as_raw_socket()).unwrap_or(usize::MAX);
            // SAFETY: a socket `self` holds open. The handles `try_clone`
            // makes share one socket object, so `CancelIoEx(handle, NULL)`
            // cancels the requests pending on that object from every
            // thread, the reader's `recv` included. A cancelled blocking
            // `recv` returns only after the kernel has let go of its
            // buffer, so no memory of ours is written after this.
            unsafe {
                windows_sys::Win32::System::IO::CancelIoEx(
                    std::ptr::without_provenance_mut(handle),
                    std::ptr::null(),
                )
            };
        }
    }
    #[cfg(windows)]
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        use std::os::windows::io::AsRawSocket as _;
        use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, SOCKET, WSAPOLLFD, WSAPoll};
        let mut fd = WSAPOLLFD {
            fd: SOCKET::try_from(self.as_raw_socket()).unwrap_or(SOCKET::MAX),
            events: POLLRDNORM,
            revents: 0,
        };
        let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one valid `WSAPOLLFD` on a socket that outlives the call.
        let ready = unsafe { WSAPoll(&raw mut fd, 1, ms) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        // An error or a hang-up counts: the read that follows reports it.
        Ok(fd.revents != 0)
    }
}

#[cfg(unix)]
impl Socket for UnixStream {
    fn peer_ip(&self) -> Option<std::net::IpAddr> {
        None
    }
    fn try_clone_socket(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn set_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }
    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

/// What the writer is asked to do.
pub enum Out {
    /// A message (JSON), sealed into binary frames; with a reply, the
    /// request's place among those under way, given back once it's written.
    Message(String, Option<Permit>),
    /// One whose sender waits to hear whether it was written.
    Acked(String, mpsc::Sender<bool>),
    /// The handshake's reply, as it is (binary).
    Binary(Vec<u8>),
    /// A refusal before the channel is up (text).
    Refusal(String),
    /// Bytes the reader's side wrote (the handshake's answer, pongs, the
    /// closing handshake), as they are.
    Raw(Vec<u8>),
    /// Hello succeeded in `Mode`: switch the writer's ping cadence to match.
    Authenticated(Mode),
    /// Close the WebSocket properly, then hang up.
    Close,
    /// Hang up now.
    HangUp,
    /// Look at the attached terminals: a screen was published, or an ack
    /// came ([`super::term_stream::TermSource::poke`]).
    Wake,
}

impl Out {
    /// The bytes it holds, counted against [`OUTBOX_BYTES`]: not a reply's,
    /// which its permit counts ([`Outbox::reply`]).
    fn bytes(&self) -> usize {
        match self {
            Out::Message(text, None) | Out::Acked(text, _) | Out::Refusal(text) => text.len(),
            Out::Binary(bytes) | Out::Raw(bytes) => bytes.len(),
            Out::Message(_, Some(_))
            | Out::Authenticated(_)
            | Out::Close
            | Out::HangUp
            | Out::Wake => 0,
        }
    }
}

/// Sends to one connection. Cheap to clone; sending never blocks, and
/// sending to a connection that's gone does nothing. A connection that
/// falls [`OUTBOX_LEN`] messages or [`OUTBOX_BYTES`] behind is dropped.
#[derive(Clone)]
pub struct Outbox {
    tx: mpsc::SyncSender<Out>,
    /// The bytes queued and not yet written.
    queued: Arc<AtomicUsize>,
    hang_up: Arc<dyn Fn() + Send + Sync>,
    /// The connection's attached terminals, whose frames the writer sends
    /// between its other messages.
    pub terminals: Arc<super::term_stream::TermSource>,
}

impl Outbox {
    /// An outbox for the writer at the other end of `rx`; `hang_up` shuts
    /// the socket.
    fn new(hang_up: impl Fn() + Send + Sync + 'static) -> (Outbox, mpsc::Receiver<Out>) {
        let (tx, rx) = mpsc::sync_channel(OUTBOX_LEN);
        let terminals = super::term_stream::TermSource::new(tx.clone());
        (Outbox { tx, queued: Arc::default(), hang_up: Arc::new(hang_up), terminals }, rx)
    }

    fn push(&self, out: Out) -> bool {
        let bytes = out.bytes();
        let queued = self.queued.fetch_add(bytes, Ordering::SeqCst);
        if queued > 0 && queued + bytes > OUTBOX_BYTES {
            self.queued.fetch_sub(bytes, Ordering::SeqCst);
            log!("[remote] a connection fell behind ({queued} bytes waiting): dropping it");
            (self.hang_up)();
            return false;
        }
        match self.tx.try_send(out) {
            Ok(()) => true,
            Err(err) => {
                self.queued.fetch_sub(bytes, Ordering::SeqCst);
                if matches!(err, mpsc::TrySendError::Full(_)) {
                    log!("[remote] a connection fell behind: dropping it");
                    (self.hang_up)();
                }
                false
            }
        }
    }

    /// Send a message already encoded as JSON (a [`ServerMessage`]), for a
    /// sender that measured it first.
    pub fn send_json(&self, text: String) {
        self.push(Out::Message(text, None));
    }

    pub fn send(&self, message: &ServerMessage) {
        match serde_json::to_string(message) {
            Ok(text) => {
                self.push(Out::Message(text, None));
            }
            Err(err) => log!("[remote] couldn't encode a message: {err}"),
        }
    }

    /// Send `message` and wait (a while) to hear whether it was written: a
    /// pairing's Welcome, which mustn't leave a device behind if the phone
    /// went.
    fn send_and_wait(&self, message: &ServerMessage) -> bool {
        let Ok(text) = serde_json::to_string(message) else { return false };
        let (written, heard) = mpsc::channel();
        self.push(Out::Acked(text, written))
            && heard.recv_timeout(Duration::from_secs(10)).unwrap_or(false)
    }

    fn refuse(&self, reason: RefusalReason, message: &str) {
        let refusal = Refusal { reason, message: message.to_owned() };
        if let Ok(text) = serde_json::to_string(&refusal) {
            self.push(Out::Refusal(text));
        }
    }

    /// Answer request `id`. `permit`: its place among the connection's
    /// requests under way ([`Inbound::Request`]), given back once the reply
    /// is written (or dropped with the connection). The reply's size counts
    /// against it until then, not against [`OUTBOX_BYTES`]: big replies
    /// waiting pause the reader rather than drop the phone.
    pub fn reply(&self, id: u64, result: Result<Response, String>, permit: Option<Permit>) {
        let result = match result {
            Ok(response) => ReplyResult::Ok(response),
            Err(err) => ReplyResult::Error(err),
        };
        match (serde_json::to_string(&ServerMessage::Reply { id, result }), permit) {
            (Ok(text), Some(permit)) => {
                permit.charge_reply(text.len());
                self.push(Out::Message(text, Some(permit)));
            }
            (Ok(text), None) => {
                self.push(Out::Message(text, None));
            }
            (Err(err), _) => log!("[remote] couldn't encode a reply: {err}"),
        }
    }

    /// Close the connection (after what's queued).
    pub fn close(&self) {
        self.push(Out::Close);
    }

    fn hang_up(&self) {
        if !self.push(Out::HangUp) {
            (self.hang_up)();
        }
    }

    /// Hang up now, dropping whatever is still queued (a forgotten phone).
    pub fn hang_up_now(&self) {
        (self.hang_up)();
    }

    /// An outbox with no connection behind it, for tests elsewhere: what's
    /// queued, and whether it was hung up on.
    #[cfg(test)]
    pub fn detached() -> (Outbox, mpsc::Receiver<Out>, Arc<std::sync::atomic::AtomicBool>) {
        let hung_up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = hung_up.clone();
        let (outbox, rx) = Outbox::new(move || flag.store(true, Ordering::SeqCst));
        (outbox, rx, hung_up)
    }
}

#[cfg(test)]
impl Out {
    /// Whether this is a message, for tests elsewhere: none may go to a
    /// connection turned away.
    pub fn is_message(&self) -> bool {
        matches!(self, Out::Message(..) | Out::Acked(..))
    }
}

/// A connection's requests under way ([`MAX_IN_FLIGHT`],
/// [`MAX_IN_FLIGHT_BYTES`]): its reader waits for room before passing the
/// next one on.
#[derive(Default)]
struct Budget {
    used: Mutex<Used>,
    /// Signalled when a request's place is given back, or the connection
    /// goes.
    freed: Condvar,
}

/// What a connection's [`Budget`] has given out.
#[derive(Default)]
struct Used {
    requests: usize,
    /// Replies' bytes: reserved ahead of them, or queued for the writer.
    bytes: usize,
    /// Replies waiting for room ([`Permit::reserve`]), oldest first, by
    /// ticket: only the oldest may take it.
    waiting: VecDeque<u64>,
    next_ticket: u64,
    /// The connection is going: stop waiting.
    closed: bool,
}

impl Budget {
    /// Wait for room for one more request, and take its place; `None` once
    /// the connection is going. Taken before the request is read, so what
    /// the reader holds past the limit is one message at most: its size is
    /// charged once it's in ([`Permit::charge`]).
    fn acquire(self: &Arc<Self>) -> Option<Permit> {
        let mut used = self.used();
        loop {
            if used.closed {
                return None;
            }
            if used.requests < MAX_IN_FLIGHT && used.bytes <= MAX_IN_FLIGHT_BYTES {
                used.requests += 1;
                drop(used);
                let held = Held { budget: self.clone(), bytes: Mutex::new((0, 0)) };
                return Some(Permit(Arc::new(held)));
            }
            used = self.wait(used);
        }
    }

    /// Wait to be woken: a place given back, or the connection going (both
    /// under the lock, so no wakeup is missed).
    fn wait<'a>(&self, used: MutexGuard<'a, Used>) -> MutexGuard<'a, Used> {
        self.freed.wait(used).unwrap_or_else(|e| e.into_inner())
    }

    fn used(&self) -> MutexGuard<'_, Used> {
        self.used.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self) {
        self.used().closed = true;
        self.freed.notify_all();
    }
}

/// A request's place among its connection's requests under way, given back
/// when the last copy is dropped: once its reply is written, or with the
/// reply when the connection is gone. Cheap to clone (a copy can reserve
/// room for the reply off the main thread, [`Permit::reserve`]).
#[derive(Clone)]
pub struct Permit(Arc<Held>);

struct Held {
    budget: Arc<Budget>,
    /// The bytes charged (the request's, its reply's), and of those the ones
    /// reserved for the reply ahead of it.
    bytes: Mutex<(usize, usize)>,
}

impl Permit {
    #[cfg(test)]
    pub(super) fn detached() -> Self {
        Arc::new(Budget::default()).acquire().unwrap()
    }

    fn bytes(&self) -> MutexGuard<'_, (usize, usize)> {
        self.0.bytes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Count `bytes` more (its reply's) against the connection's requests
    /// under way, until this is given back. Doesn't wait.
    fn charge(&self, bytes: usize) {
        self.0.budget.used().bytes += bytes;
        self.bytes().0 += bytes;
    }

    /// Its reply of `bytes` is queued: count what wasn't reserved for it
    /// ([`Permit::reserve`]). Doesn't wait (the main thread queues it, and
    /// has built it by now): this bounds an honest phone's backlog, not a
    /// hostile one (see [`MAX_IN_FLIGHT_BYTES`]).
    fn charge_reply(&self, bytes: usize) {
        let reserved = std::mem::take(&mut self.bytes().1);
        self.charge(bytes.saturating_sub(reserved));
    }

    /// Wait for room for a reply of about `bytes` among the connection's
    /// requests under way (others' replies being written make it), and
    /// count it from now on. Blocks: off the main thread. Alone it always
    /// gets room, however big. `Err` once the connection is going.
    ///
    /// Never stuck: the bytes in its way are only replies reserved ahead of
    /// it (being made, then queued) or queued, which the writer drains (or
    /// its deadline ends the connection). Requests' own bytes aren't
    /// counted, and replies waiting for room hold none. Waiters go oldest
    /// first, so a big one isn't passed for good by smaller ones.
    pub fn reserve(&self, bytes: usize) -> Result<(), String> {
        let budget = &self.0.budget;
        let mut used = budget.used();
        let ticket = used.next_ticket;
        used.next_ticket += 1;
        used.waiting.push_back(ticket);
        loop {
            if used.closed {
                used.waiting.retain(|&t| t != ticket);
                return Err("This connection is closing.".into());
            }
            let mine = self.bytes().0;
            let others = used.bytes.saturating_sub(mine);
            let oldest = used.waiting.front() == Some(&ticket);
            if oldest && (others == 0 || used.bytes + bytes <= MAX_IN_FLIGHT_BYTES) {
                used.waiting.pop_front();
                used.bytes += bytes;
                drop(used);
                // The next oldest may fit too.
                budget.freed.notify_all();
                let mut held = self.bytes();
                held.0 += bytes;
                held.1 += bytes;
                return Ok(());
            }
            used = budget.wait(used);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let bytes = self.bytes.get_mut().unwrap_or_else(|e| e.into_inner()).0;
        let mut used = self.budget.used();
        used.requests = used.requests.saturating_sub(1);
        used.bytes = used.bytes.saturating_sub(bytes);
        drop(used);
        self.budget.freed.notify_all();
    }
}

/// The reader's half: reads the socket, and passes what it writes to the
/// writer. Until the handshake is done, reads have a deadline and a byte
/// budget, all told.
struct ReadHalf<S> {
    stream: S,
    out: Outbox,
    deadline: Option<Instant>,
    budget: Option<usize>,
    /// Waiting for a pairing's answer (see `waiting`).
    #[cfg(windows)]
    pairing: bool,
}

impl<S: Socket> ReadHalf<S> {
    /// Waiting for the user to allow a pairing: no deadline (the wait has
    /// its own), the budget still counting, and reads that come back every
    /// so often to look for the answer.
    #[cfg(unix)]
    fn waiting(&mut self) -> io::Result<()> {
        self.deadline = None;
        self.stream.set_timeout(PAIR_POLL)
    }

    /// As on Unix, but without a receive timeout: Windows leaves a
    /// connection whose receive timed out in an unknown state. Each read
    /// waits up to [`PAIR_POLL`] for data instead, and says `WouldBlock`
    /// if none came.
    #[cfg(windows)]
    fn waiting(&mut self) -> io::Result<()> {
        self.deadline = None;
        self.pairing = true;
        Ok(())
    }

    /// The handshake is done: no deadline or budget, only the idle timeout.
    fn authenticated(&mut self, mode: Mode) {
        self.deadline = None;
        self.budget = None;
        #[cfg(windows)]
        {
            self.pairing = false;
        }
        if let Err(err) = self.stream.set_timeout(idle_timeout(mode)) {
            log!("[remote] couldn't set idle timeout: {err}");
        }
    }
}

impl<S: Socket> Read for ReadHalf<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream.set_timeout(left)?;
        }
        #[cfg(windows)]
        if self.pairing && !self.stream.wait_readable(PAIR_POLL)? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let read = self.stream.read(buf)?;
        if let Some(budget) = &mut self.budget {
            *budget = budget.checked_sub(read).ok_or(io::ErrorKind::InvalidData)?;
        }
        Ok(read)
    }
}

impl<S> Write for ReadHalf<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.out.push(Out::Raw(buf.to_vec())) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serve<S: Socket>(
    stream: S,
    conn: u64,
    unauthenticated: Slot,
    gate: &Gate,
    tx: &UnboundedSender<Inbound>,
) {
    let (Ok(write_half), Ok(killer)) = (stream.try_clone_socket(), stream.try_clone_socket())
    else {
        return;
    };
    let budget = Arc::new(Budget::default());
    let closing = budget.clone();
    let (outbox, out_rx) = Outbox::new(move || {
        killer.hang_up();
        closing.close();
    });
    // A write that makes no progress for this long fails: the writer stops,
    // hangs up and closes the budget, so a reader waiting for room ends too.
    if write_half.set_write_timeout(WRITE_TIMEOUT).is_err() {
        return;
    }
    let channel = Arc::new(OnceLock::new());
    let sealer = channel.clone();
    let queued = outbox.queued.clone();
    let done = budget.clone();
    let terminals = outbox.terminals.clone();
    let writer = move || {
        write_loop(write_half, out_rx, &sealer, &queued, &terminals);
        // Its queue goes with it: nothing keeps it open.
        terminals.close();
        let c = &terminals.counters;
        let frames = c.frames.load(Ordering::Relaxed);
        if frames > 0 {
            let (parts, bytes) = (c.parts.load(Ordering::Relaxed), c.bytes.load(Ordering::Relaxed));
            log!(
                "[remote] terminal frames on a closed connection: {frames} frames, {parts} parts, {bytes} bytes"
            );
        }
        done.close();
    };
    if spawn("remote-write", writer).is_err() {
        return;
    }
    let read = ReadHalf {
        stream,
        out: outbox.clone(),
        deadline: Some(Instant::now() + HELLO_TIMEOUT),
        budget: Some(HELLO_BUDGET),
        #[cfg(windows)]
        pairing: false,
    };
    // Nothing bigger than an opening until the Hello is in.
    let config = WebSocketConfig::default()
        .max_message_size(Some(secure::MAX_OPENING))
        .max_frame_size(Some(secure::MAX_OPENING));
    // The Mac's login it was let in under, on the Tailscale path.
    let mut login = None;
    let mut probe = false;
    let check = |request: &HttpRequest, mut response: HttpResponse| {
        match check_request(request, gate, tx)? {
            Checked::Connect(found) => login = found,
            Checked::Probe(nonce) => {
                response.headers_mut().insert(PROBE_HEADER, nonce);
                probe = true;
            }
        }
        Ok(response)
    };
    let Ok(mut ws) = tungstenite::accept_hdr_with_config(read, check, Some(config)) else {
        // The refusal (if it got that far) is queued before this.
        outbox.hang_up();
        return;
    };
    // A probe has its answer (the upgrade, with its nonce): nothing more.
    if probe {
        outbox.close();
        return;
    }
    let route = Route { via: gate.via, listener: gate.listener, login };
    let Some((device, mode, features, welcome_revs)) =
        handshake(&mut ws, conn, &route, &outbox, &channel, &gate.shared, tx)
    else {
        outbox.close();
        return;
    };
    ws.get_mut().authenticated(mode);
    if !outbox.push(Out::Authenticated(mode)) {
        outbox.close();
        return;
    }
    drop(unauthenticated);
    if tx
        .unbounded_send(Inbound::Connected {
            conn,
            route,
            device,
            mode,
            features,
            welcome_revs,
            out: outbox.clone(),
        })
        .is_err()
    {
        outbox.close();
        return;
    }
    loop {
        // Room for it first: past the limit, nothing more is read (TCP
        // slows the phone down) until replies go out.
        let Some(permit) = budget.acquire() else { break };
        // Its own size isn't counted: what's bounded is what replies hold
        // (see `MAX_IN_FLIGHT_BYTES`). One message at most is in hand here.
        let Some(message) = next_message(&mut ws, &channel) else { break };
        let Some((id, request)) = parse(&message, &outbox) else { continue };
        if matches!(request, Request::Hello { .. }) {
            outbox.reply(id, Err("This connection said hello already.".into()), Some(permit));
            continue;
        }
        if tx.unbounded_send(Inbound::Request { conn, id, request, permit }).is_err() {
            break;
        }
    }
    let _ = tx.unbounded_send(Inbound::Closed { conn });
    outbox.hang_up();
}

/// The handshake: only [`WS_PATH`], and behind `tailscale serve` only the
/// Mac's own Tailscale user's devices. The Mac's login it lets the
/// connection in under, when it checks one.
fn check_request(
    request: &HttpRequest,
    gate: &Gate,
    tx: &UnboundedSender<Inbound>,
) -> Result<Checked, ErrorResponse> {
    let refuse = |status: StatusCode, why: &str| {
        let mut response = ErrorResponse::new(Some(why.to_owned()));
        *response.status_mut() = status;
        response
    };
    // Browsers send one (a web page reaching for the socket); the apps don't.
    if request.headers().contains_key("Origin") {
        return Err(refuse(StatusCode::FORBIDDEN, "Not from a web page."));
    }
    // The prefix first, before anything else is looked at; and the same
    // answer for a wrong prefix as for a wrong path.
    let Some(path) = route_path(request.uri().path(), gate.prefix.as_ref()) else {
        return Err(refuse(StatusCode::NOT_FOUND, "Not found."));
    };
    if path == PROBE_PATH && gate.via == Via::Tailnet {
        return probe_nonce(request)
            .map(Checked::Probe)
            .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "Not a probe."));
    }
    if path != WS_PATH {
        return Err(refuse(StatusCode::NOT_FOUND, "Not found."));
    }
    let Some(recheck) = &gate.recheck else {
        return Ok(Checked::Connect(None));
    };
    let login = request
        .headers()
        .get("Tailscale-User-Login")
        .and_then(|value| value.to_str().ok())
        .map(decode_header_word)
        .filter(|login| !login.is_empty());
    let Some(login) = login else {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "The remote computer accepts connections only from devices signed in to its \
             Tailscale account. Tagged and shared devices can't connect.",
        ));
    };
    match current_login(&gate.shared, recheck, tx) {
        Some(ours) if ours.eq_ignore_ascii_case(&login) => Ok(Checked::Connect(Some(ours))),
        Some(_) => Err(refuse(
            StatusCode::FORBIDDEN,
            "This device is signed in to Tailscale as another user than the remote computer.",
        )),
        None => Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "The remote computer doesn't know its Tailscale user yet: is Tailscale running on it?",
        )),
    }
}

/// The path this app's own look through `tailscale serve` asks for
/// ([`probe`]): answered with the nonce it sent, so the app knows the
/// answer came from itself, not from Tailscale (a 502) or anything else.
pub const PROBE_PATH: &str = "/v1/hal-probe";
/// The header the probe's nonce goes in, both ways.
pub const PROBE_HEADER: &str = "Hal-Probe";

/// What [`check_request`] lets through.
enum Checked {
    /// A connection, let in under the Mac's login on the Tailscale path.
    Connect(Option<String>),
    /// A probe: answered with the upgrade, its nonce echoed, then closed.
    /// (An upgrade, not a refusal: `tailscale serve` turns any other answer
    /// to an upgrade request into a 502, which is what a probe looks for.)
    Probe(tungstenite::http::HeaderValue),
}

/// A probe's nonce, if it sent one.
fn probe_nonce(request: &HttpRequest) -> Option<tungstenite::http::HeaderValue> {
    request
        .headers()
        .get(PROBE_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|nonce| nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|nonce| tungstenite::http::HeaderValue::from_str(nonce).ok())
}

/// What a look through `tailscale serve` at this app found.
#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    /// This app answered, with the nonce sent.
    Answered,
    /// Tailscale answered 502: it couldn't reach the listener.
    BadGateway,
    /// Anything else (not connected, timed out, another answer).
    Failed(String),
}

/// Ask `http://<host>:<port><PROBE_PATH>` (the Mac's tailnet name, so the
/// request goes through `tailscale serve`) whether this app answers there.
/// Blocking, with timeouts: not on the main thread.
pub fn probe(host: &str, port: u16) -> Probe {
    let nonce = devices::random_hex(16);
    let addrs: Vec<std::net::SocketAddr> =
        match std::net::ToSocketAddrs::to_socket_addrs(&(host, port)) {
            Ok(addrs) => addrs.collect(),
            Err(err) => return Probe::Failed(format!("couldn't find {host}: {err}")),
        };
    let timeout = Duration::from_secs(5);
    // MagicDNS gives IPv6 and IPv4: the first that connects (each gets the
    // time that's left, out of `timeout` for them all).
    let deadline = Instant::now() + timeout;
    let mut last = format!("{host} has no address");
    let mut connected = None;
    for addr in addrs {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, left) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => last = format!("couldn't connect to {host}:{port}: {err}"),
        }
    }
    let Some(mut stream) = connected else { return Probe::Failed(last) };
    if let Err(err) = stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
    {
        return Probe::Failed(format!("couldn't set a timeout: {err}"));
    }
    // RFC 6455: 16 random bytes, base64.
    let mut raw = [0u8; 16];
    #[expect(clippy::expect_used, reason = "no safe fallback for a broken system RNG")]
    getrandom::fill(&mut raw).expect("the system's random number generator failed");
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
    let request = format!(
        "GET {PROBE_PATH} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: {key}\r\n{PROBE_HEADER}: {nonce}\r\n\r\n"
    );
    if let Err(err) = stream.write_all(request.as_bytes()) {
        return Probe::Failed(format!("couldn't ask: {err}"));
    }
    // The status line and headers: small, read until the blank line.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => head.push(byte[0]),
            Err(err) => return Probe::Failed(format!("no answer: {err}")),
        }
    }
    read_probe_answer(&String::from_utf8_lossy(&head), &nonce)
}

/// What a probe's answer (status line and headers) says, for `nonce`.
fn read_probe_answer(head: &str, nonce: &str) -> Probe {
    let mut lines = head.lines();
    let status = lines.next().and_then(|line| line.split_whitespace().nth(1)).unwrap_or("");
    match status {
        "101" => {
            let echoed = lines.filter_map(|line| line.split_once(':')).any(|(name, value)| {
                name.trim().eq_ignore_ascii_case(PROBE_HEADER) && value.trim() == nonce
            });
            if echoed { Probe::Answered } else { Probe::Failed("something else answered".into()) }
        }
        "502" => Probe::BadGateway,
        "" => Probe::Failed("no answer".into()),
        other => Probe::Failed(format!("it answered {other}")),
    }
}

/// The Mac's Tailscale login connections must come from: as last checked if
/// that's fresh, else checked again now (`recheck`, on this connection's
/// thread). Fails closed: a check that fails, or finds another login than
/// the last, lets no one in and tells the main thread
/// ([`Inbound::TailnetChanged`]), which hangs up on the Tailscale path's
/// phones and looks again itself.
fn current_login(
    shared: &Shared,
    recheck: &Recheck,
    tx: &UnboundedSender<Inbound>,
) -> Option<String> {
    let login = || shared.login.lock().unwrap_or_else(|e| e.into_inner());
    {
        let login = login();
        if login.fresh() {
            return login.user.clone();
        }
    }
    let _one_at_a_time = shared.rechecking.lock().unwrap_or_else(|e| e.into_inner());
    // Another connection may have looked meanwhile.
    {
        let login = login();
        if login.fresh() {
            return login.user.clone();
        }
    }
    let started = Instant::now();
    let found = recheck();
    let mut login = login();
    if let Some(why) = login.record(started, found) {
        drop(login);
        log!("[remote] Tailscale isn't as remote access needs it: {why}");
        // Not this one either way: the main thread looks again itself.
        let _ = tx.unbounded_send(Inbound::TailnetChanged { why });
        return None;
    }
    login.user.clone()
}

/// A header value as `tailscale serve` writes it: as it is, or as a
/// `=?utf-8?q?…?=` encoded word when it isn't ASCII.
fn decode_header_word(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let Some(body) = lower
        .starts_with("=?utf-8?q?")
        .then(|| value.get(10..value.len().saturating_sub(2)))
        .flatten()
        .filter(|_| value.ends_with("?="))
    else {
        return value.to_owned();
    };
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        match byte {
            b'_' => out.push(b' '),
            b'=' => {
                let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(decoded) => {
                        out.push(decoded);
                        i += 2;
                    }
                    None => out.push(byte),
                }
            }
            _ => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The handshake after the WebSocket's (see `hal_remote_proto`'s
/// "Security"): the opening, Noise keyed by the device's token or the
/// pairing code, then the sealed Hello, the first proof the app knows the
/// secret. Pairing also waits for the user's Allow. The device and mode,
/// once welcomed; `None` once refused (the refusal, if any, is queued).
#[expect(clippy::too_many_lines, reason = "handshake flow spans opening, pairing, and welcome")]
fn handshake<S: Socket>(
    ws: &mut WebSocket<ReadHalf<S>>,
    conn: u64,
    route: &Route,
    outbox: &Outbox,
    slot: &OnceLock<Mutex<Channel>>,
    shared: &Shared,
    tx: &UnboundedSender<Inbound>,
) -> Option<(String, Mode, Vec<Feature>, WelcomeRevs)> {
    let refuse = |reason, message: &str| {
        outbox.refuse(reason, message);
        None
    };
    let frame = next_binary(ws).filter(|f| f.len() <= secure::MAX_OPENING)?;
    let opening = HostOpening::read(&frame).ok()?;
    let Some(auth) = opening.auth.clone().filter(|_| opening.protocol == PROTOCOL) else {
        let newer =
            if opening.protocol > PROTOCOL { "the remote computer's app" } else { "this app" };
        return refuse(
            RefusalReason::Protocol,
            &format!(
                "This app and the remote computer's speak different versions of the protocol: update {newer}."
            ),
        );
    };
    // The key: the device's token, or the code on offer.
    let secret = {
        let mut devices = shared.devices.lock();
        let devices = devices.get_or_insert_with(Default::default);
        match &auth {
            Auth::Device { device_id } => {
                devices.token(device_id.as_str()).ok_or(RefusalReason::UnknownDevice)
            }
            Auth::Pair => {
                devices.pairing_code(Instant::now()).map_err(|_| RefusalReason::NoPairing)
            }
        }
    };
    let secret = match secret {
        Ok(secret) => secret,
        Err(RefusalReason::UnknownDevice) => {
            return refuse(
                RefusalReason::UnknownDevice,
                "The remote computer doesn't know this device any more: pair it again from the \
                 remote computer.",
            );
        }
        Err(reason) => {
            return refuse(
                reason,
                "There's no pairing code on offer (it was used, taken back or expired): start a \
                 new pairing on the remote computer and try again.",
            );
        }
    };
    // A wrong key gets no answer at all: nothing to learn from.
    let Ok((reply, channel)) = opening.accept(&secret) else {
        if auth == Auth::Pair
            && let Some(devices) = shared.devices.lock().as_mut()
        {
            devices.pairing_failed(&secret);
        }
        return None;
    };
    // Answering a pairing uses its code up, before the answer goes: whoever
    // gets the answer can work out this connection's six digits, so one
    // code mustn't buy a second try at matching the phone's.
    if auth == Auth::Pair
        && !shared.devices.lock().as_mut().is_some_and(|devices| devices.take_code(&secret))
    {
        return None;
    }
    if auth == Auth::Pair {
        *shared.offer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = tx.unbounded_send(Inbound::CodeUsed);
    }
    if slot.set(Mutex::new(channel)).is_err() {
        return None;
    }
    outbox.push(Out::Binary(reply));
    // Nothing counts until this: only the app with the secret can seal it.
    let message = next_message(ws, slot)?;
    let hello = serde_json::from_slice::<ClientMessage>(&message);
    let (id, protocol, mode, device_name, asked) = match hello {
        Ok(ClientMessage {
            id,
            request: Request::Hello { protocol, mode, device_name, features },
        }) => (id, protocol, mode, device_name, features),
        Ok(ClientMessage { id, .. }) => {
            outbox.reply(id, Err("Say hello first.".into()), None);
            return None;
        }
        Err(_) => {
            outbox.reply(message_id(&message), Err("Say hello first.".into()), None);
            return None;
        }
    };
    if protocol != PROTOCOL {
        outbox.reply(
            id,
            Err("This app and the remote computer's speak different protocols.".into()),
            None,
        );
        return None;
    }
    // Known to both sides once the app's first frame is in.
    let digits = slot
        .get()
        .and_then(|c| c.lock().unwrap_or_else(|e| e.into_inner()).pairing_code().map(str::to_owned))
        .unwrap_or_default();
    // Past the Hello: frames up to the channel's size from now on (the
    // channel itself limits whole messages).
    ws.set_config(|config| {
        config.max_message_size = Some(MAX_FRAME);
        config.max_frame_size = Some(MAX_FRAME);
    });
    let now = crate::store::now_unix();
    let computer = asked.contains(&Feature::Computer);
    // Saving: a pairing always, a known device only when its last-seen
    // time is stale (not on every connection). A device paired before its
    // kind was kept stays unknown, a phone's, whatever it says now.
    let mut save = true;
    let welcomed = match &auth {
        Auth::Device { device_id } => {
            save =
                (shared.devices.lock().as_mut()).is_some_and(|d| d.seen(device_id.as_str(), now));
            Ok((device_id.clone(), None))
        }
        Auth::Pair => pair(conn, route, &digits, device_name, computer, shared, tx, ws),
    };
    let (device, token) = match welcomed {
        Ok(welcomed) => welcomed,
        Err(err) => {
            outbox.reply(id, Err(err), None);
            return None;
        }
    };
    if save && let Err(err) = shared.devices.save() {
        log!("[remote] couldn't save the paired devices: {err}");
        if token.is_some() {
            // A pairing the next run wouldn't know: undo it.
            if let Some(devices) = shared.devices.lock().as_mut() {
                devices.revoke(&device);
            }
            outbox.reply(
                id,
                Err(format!("The remote computer couldn't save the pairing: {err}")),
                None,
            );
            return None;
        }
    }
    let paired = token.is_some();
    // Granted for this connection only: a phone that asked for nothing new
    // gets exactly what phones always got.
    let paired_computer = shared.devices.lock().as_ref().is_some_and(|d| d.is_computer(&device));
    let features = grant(&asked, computer, paired_computer);
    let desktop = features.contains(&Feature::DesktopViews);
    let paths = shared.paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (plugins, catalog, computer_catalog, welcome_revs) = if mode == Mode::Full {
        let (plugins_rev, plugins) = {
            let guard = shared.plugins.lock().unwrap_or_else(|e| e.into_inner());
            (guard.rev, guard.value.clone())
        };
        let (catalog_rev, catalog) = {
            let guard = shared.catalog.lock().unwrap_or_else(|e| e.into_inner());
            (guard.rev, guard.value.clone())
        };
        let (computer_catalog_rev, computer_catalog) = if desktop {
            let guard = shared.computer_catalog.lock().unwrap_or_else(|e| e.into_inner());
            (guard.rev, Some(guard.value.clone()))
        } else {
            (0, None)
        };
        (
            plugins,
            Some(catalog),
            computer_catalog,
            WelcomeRevs {
                plugins: plugins_rev,
                catalog: catalog_rev,
                computer_catalog: computer_catalog_rev,
            },
        )
    } else {
        // Notification-only connections never show plugins or catalogs.
        (Vec::new(), None, None, WelcomeRevs::default())
    };
    let welcome = ServerMessage::Reply {
        id,
        result: ReplyResult::Ok(Response::Welcome(Welcome {
            protocol: PROTOCOL,
            host_name: host_name(),
            host_version: crate::instance::VERSION.to_owned(),
            device_id: device.clone(),
            mac_id: paths.mac_id,
            tailnet: paths.tailnet,
            lan_port: paths.lan_port,
            plugins,
            features: features.clone(),
            catalog,
            computer_catalog,
            token,
        })),
    };
    if paired && !outbox.send_and_wait(&welcome) {
        // Allowed, but gone before it got its token: a device no phone has.
        if let Some(devices) = shared.devices.lock().as_mut() {
            devices.revoke(&device);
        }
        if let Err(err) = shared.devices.save() {
            log!("[remote] couldn't save undoing a pairing: {err}");
        }
        let _ = tx.unbounded_send(Inbound::PairFailed {
            why: "The phone left before pairing finished. Pair it again.".into(),
        });
        let _ = tx.unbounded_send(Inbound::DevicesChanged);
        return None;
    }
    if !paired {
        outbox.send(&welcome);
    }
    let _ = tx.unbounded_send(Inbound::DevicesChanged);
    Some((device, mode, features, welcome_revs))
}

/// A pairing, proved by its Hello: ask the user (showing `code`), and on
/// Allow make the device. Its id and token.
#[expect(clippy::too_many_arguments, reason = "the handshake's state, passed through once")]
fn pair<S: Socket>(
    conn: u64,
    route: &Route,
    code: &str,
    name: Option<String>,
    computer: bool,
    shared: &Shared,
    tx: &UnboundedSender<Inbound>,
    ws: &mut WebSocket<ReadHalf<S>>,
) -> Result<(String, Option<String>), String> {
    if code.is_empty() {
        return Err("The pairing couldn't be checked: try again.".into());
    }
    // Shown in Settings' prompt: cleaned as the device list keeps it.
    let name = devices::clean_name(&name.unwrap_or_default());
    let (answer, allowed) = mpsc::channel();
    let asked = Inbound::PairRequest {
        conn,
        route: route.clone(),
        name: name.clone(),
        code: code.to_owned(),
        computer,
        answer,
    };
    if tx.unbounded_send(asked).is_err() {
        return Err("The remote computer is closing.".into());
    }
    // Wait for the answer, reading the socket meanwhile to notice the client
    // going (a Close, the end of the stream, an error): the prompt goes with
    // it, so an Allow can't add a device that isn't there. Its pings are
    // answered; anything else is refused, as nothing comes before the
    // Welcome.
    if ws.get_mut().waiting().is_err() {
        let _ = tx.unbounded_send(Inbound::PairDone { conn, allowed: false });
        return Err("The remote computer couldn't wait for the answer: try again.".into());
    }
    let deadline = Instant::now() + PAIR_TIMEOUT;
    let answer = loop {
        match allowed.try_recv() {
            Ok(answer) => break Ok(answer),
            Err(mpsc::TryRecvError::Disconnected) => break Ok(false),
            Err(mpsc::TryRecvError::Empty) if Instant::now() >= deadline => break Ok(false),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        match ws.read() {
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            Ok(Message::Close(_)) => {
                let _ = ws.flush();
                break Err("The device went.");
            }
            Ok(_) => break Err("Nothing comes before the Welcome."),
            // Nothing yet. (A receive that timed out on Windows ends the
            // connection: the wait there never lets one.)
            Err(tungstenite::Error::Io(err))
                if err.kind() == io::ErrorKind::WouldBlock
                    || (cfg!(unix) && err.kind() == io::ErrorKind::TimedOut) => {}
            Err(_) => break Err("The device went."),
        }
    };
    let _ = tx.unbounded_send(Inbound::PairDone { conn, allowed: answer == Ok(true) });
    if !answer? {
        return Err("The remote computer didn't allow pairing.".into());
    }
    let device = shared
        .devices
        .lock()
        .as_mut()
        .map(|devices| {
            let kind = if computer { devices::Kind::Computer } else { devices::Kind::Phone };
            devices.add(&name, crate::store::now_unix(), kind)
        })
        .ok_or("The remote computer's paired devices aren't readable.")?;
    Ok((device.id, Some(device.token)))
}

/// The `id` of a message that isn't a request this host knows, or 0.
fn message_id(text: &[u8]) -> u64 {
    serde_json::from_slice::<serde_json::Value>(text)
        .ok()
        .and_then(|value| value["id"].as_u64())
        .unwrap_or(0)
}

/// A request, or `None` after answering what isn't one (with an error
/// reply if it has an id to answer).
fn parse(text: &[u8], outbox: &Outbox) -> Option<(u64, Request)> {
    match serde_json::from_slice::<ClientMessage>(text) {
        Ok(message) => Some((message.id, message.request)),
        Err(err) => {
            let id = serde_json::from_slice::<serde_json::Value>(text)
                .ok()
                .and_then(|value| value["id"].as_u64());
            match id {
                Some(id) => {
                    outbox.reply(
                        id,
                        Err(format!("The remote computer doesn't understand: {err}")),
                        None,
                    );
                }
                None => log!("[remote] ignored a message without an id: {err}"),
            }
            None
        }
    }
}

/// The next binary frame; `None` once the connection is done (closed,
/// broken, silent too long, or a text frame, which this protocol never
/// sends up).
fn next_binary<S: Read + Write>(ws: &mut WebSocket<S>) -> Option<Vec<u8>> {
    loop {
        match ws.read() {
            Ok(Message::Binary(bytes)) => return Some(bytes.to_vec()),
            Ok(Message::Close(_)) => {
                // Answer the close (through the writer), then stop.
                let _ = ws.flush();
                return None;
            }
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
            Ok(Message::Text(_)) | Err(_) => return None,
        }
    }
}

/// The next whole message through the channel; `None` once the connection
/// is done, or a frame fails to open (changed, replayed, out of order).
fn next_message<S: Read + Write>(
    ws: &mut WebSocket<S>,
    channel: &OnceLock<Mutex<Channel>>,
) -> Option<Vec<u8>> {
    let channel = channel.get()?;
    loop {
        let frame = next_binary(ws)?;
        // The writer seals with the same channel: hold it only to open.
        let opened = channel.lock().unwrap_or_else(|e| e.into_inner()).open(&frame);
        match opened {
            Ok(Some(message)) => return Some(message),
            Ok(None) => {}
            Err(_) => return None,
        }
    }
}

/// Seal a message into frames, if the channel is up.
fn seal(channel: &OnceLock<Mutex<Channel>>, json: &str) -> Option<Vec<Vec<u8>>> {
    channel.get()?.lock().unwrap_or_else(|e| e.into_inner()).seal(json.as_bytes()).ok()
}

/// Seal `json` and write its frames.
fn send_sealed<S: Socket>(
    ws: &mut WebSocket<S>,
    channel: &OnceLock<Mutex<Channel>>,
    json: &str,
) -> Result<(), ()> {
    let frames = seal(channel, json).ok_or(())?;
    frames.into_iter().try_for_each(|f| ws.send(Message::binary(f)).map_err(drop))
}

fn write_loop<S: Socket>(
    stream: S,
    rx: mpsc::Receiver<Out>,
    channel: &OnceLock<Mutex<Channel>>,
    queued: &AtomicUsize,
    terminals: &super::term_stream::TermSource,
) {
    use super::term_stream::Pull;
    let mut ws = WebSocket::from_raw_socket(stream, Role::Server, None);
    // Pings only once the handshake is done, at `ping_interval(mode)`: the
    // reader drops a connection it hears nothing from (not even a pong) for
    // `idle_timeout(mode)`, so server-to-client messages (`Out::Message`,
    // `Out::Acked`, `Pull::Part`) don't reset `pinged`. Answering a client's
    // ping (`Out::Raw`) resets `pinged` in both `Mode::Full` and
    // `Mode::Notifications` because the reader just heard from the peer, so
    // the two sides don't wake a phone's radio twice per period.
    let mut open = false;
    let mut mode = Mode::Full;
    let mut pinged = Instant::now();
    loop {
        let interval = ping_interval(mode);
        let mut wait = interval.saturating_sub(pinged.elapsed()).max(Duration::from_millis(1));
        // What's queued first; a terminal's part only when nothing is, so a
        // reply waits behind one part at most.
        let next = match rx.try_recv() {
            Ok(out) => Ok(out),
            Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
            Err(mpsc::TryRecvError::Empty) => {
                let now = Instant::now();
                match if open { terminals.next_part(now) } else { Pull::Idle } {
                    Pull::Part(json, _) => {
                        if send_sealed(&mut ws, channel, &json).is_err() {
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout)
                    }
                    Pull::Until(at) => {
                        wait = wait.min(at.saturating_duration_since(now));
                        rx.recv_timeout(wait.max(Duration::from_micros(100)))
                    }
                    Pull::Idle => rx.recv_timeout(wait),
                }
            }
        };
        if let Ok(out) = &next {
            queued.fetch_sub(out.bytes(), Ordering::SeqCst);
        }
        let sent = match next {
            // The permit (a reply's) goes once it's written.
            Ok(Out::Message(json, _permit)) => send_sealed(&mut ws, channel, &json),
            Ok(Out::Acked(json, written)) => {
                let sent = send_sealed(&mut ws, channel, &json);
                let _ = written.send(sent.is_ok());
                sent
            }
            Ok(Out::Binary(bytes)) => {
                open = true;
                ws.send(Message::binary(bytes)).map_err(drop)
            }
            Ok(Out::Refusal(text)) => ws.send(Message::text(text)).map_err(drop),
            Ok(Out::Raw(bytes)) => {
                let stream = ws.get_mut();
                let sent = stream.write_all(&bytes).and_then(|()| stream.flush()).map_err(drop);
                if sent.is_ok() {
                    pinged = Instant::now();
                }
                sent
            }
            Ok(Out::Authenticated(next_mode)) => {
                mode = next_mode;
                pinged = Instant::now();
                Ok(())
            }
            Ok(Out::Close) => {
                let _ = ws.close(None);
                let _ = ws.flush();
                break;
            }
            Ok(Out::Wake) => {
                terminals.woken();
                Ok(())
            }
            Ok(Out::HangUp) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
        };
        if sent.is_err() {
            break;
        }
        if pinged.elapsed() >= ping_interval(mode) {
            pinged = Instant::now();
            if open && ws.send(Message::Ping(Default::default())).is_err() {
                break;
            }
        }
    }
    ws.get_ref().hang_up();
}

/// What a hello asking for `asked` is granted: what this host knows of it,
/// less what the device's kind rules out. `computer`: the hello said it's
/// a computer ([`Feature::Computer`]); `paired_computer`: the device paired
/// as one (its stored kind, which a phone can't change by saying so).
pub(super) fn grant(asked: &[Feature], computer: bool, paired_computer: bool) -> Vec<Feature> {
    let mut features = Feature::granted(asked, &Feature::ALL);
    // Not by negotiation: only a device paired as a computer.
    if !(computer && paired_computer) {
        features.retain(|f| *f != Feature::DesktopViews);
    }
    // What needs a feature that went goes with it: a phone never gets
    // terminals.
    Feature::prune(&mut features);
    if !features.contains(&Feature::DesktopViews) {
        features.retain(|f| *f != Feature::DesktopEvents);
    }
    features
}

static HOST_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// [`host_name`] if it was looked up already (it runs a process the first
/// time).
pub(super) fn host_name_if_known() -> Option<String> {
    HOST_NAME.get().cloned()
}

/// The Mac's name as the user knows it ("Ada's MacBook Pro"), else its
/// host name.
pub(super) fn host_name() -> String {
    HOST_NAME.get_or_init(find_host_name).clone()
}

/// The PC's name (its DNS host name, as Settings > System shows it), else
/// `COMPUTERNAME`.
#[cfg(windows)]
fn find_host_name() -> String {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };
    let mut len = 0u32;
    // SAFETY: a null buffer with a size of 0 asks for the size needed
    // (characters, the NUL included), written to `len`.
    unsafe {
        GetComputerNameExW(ComputerNamePhysicalDnsHostname, std::ptr::null_mut(), &raw mut len)
    };
    let mut buf = vec![0u16; usize::try_from(len).unwrap_or(0)];
    // SAFETY: `buf` holds `len` UTF-16 units, as `len` says; on success
    // `len` becomes the name's length without the NUL.
    let ok = !buf.is_empty()
        && unsafe {
            GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &raw mut len)
        } != 0;
    let name = ok
        .then(|| {
            String::from_utf16_lossy(
                buf.get(..usize::try_from(len).unwrap_or(0)).unwrap_or_default(),
            )
        })
        .filter(|name| !name.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok().filter(|name| !name.is_empty()));
    name.unwrap_or_else(|| "Computer".to_owned())
}

#[cfg(unix)]
fn find_host_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            std::process::Command::new("/bin/hostname")
                .output()
                .ok()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        })
        .unwrap_or_else(|| "Computer".to_owned())
}

#[cfg(test)]
mod tests;
