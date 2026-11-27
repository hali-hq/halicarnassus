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

use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use futures::channel::mpsc::UnboundedSender;
use hal_remote_proto::{
    ClientMessage, Mode, PROTOCOL, PluginName, ReplyResult, Request, Response, ServerMessage,
    WS_PATH, Welcome,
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
/// How often the writer pings a quiet connection.
#[cfg(not(test))]
const PING_EVERY: Duration = Duration::from_secs(40);
#[cfg(test)]
const PING_EVERY: Duration = Duration::from_millis(200);
/// How long a connection may stay silent (no pong either) before it's
/// dropped: a phone that went away without closing.
#[cfg(not(test))]
const IDLE_TIMEOUT: Duration = Duration::from_secs(100);
#[cfg(test)]
const IDLE_TIMEOUT: Duration = Duration::from_millis(700);

/// What the connections' threads share with the main thread.
pub struct Shared {
    pub devices: devices::Store,
    /// The Tailscale login connections must come from (`tailscale serve`
    /// says whose device it is), once known. `None`: refuse them all.
    pub login: Mutex<Option<String>>,
    /// The pairing code on offer, as Settings shows it (it holds the code:
    /// never logged).
    pub offer: Mutex<Option<super::Offer>>,
    /// What a Welcome says about this Mac and how to reach it.
    pub paths: Mutex<Paths>,
    /// The plugins a Welcome names, kept up to date by the main thread.
    pub plugins: Mutex<Vec<PluginName>>,
    /// Connections open on every listener (a limit for the Mac), and of
    /// those still in their handshake, per path.
    pub open: Arc<AtomicUsize>,
    pub unauthenticated_tailnet: Arc<AtomicUsize>,
    pub unauthenticated_lan: Arc<AtomicUsize>,
}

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

/// From a connection to the main thread.
pub enum Inbound {
    /// Said a good hello as `device`; now sends requests.
    Connected {
        conn: u64,
        via: Via,
        device: String,
        mode: Mode,
        out: Outbox,
    },
    Request {
        conn: u64,
        id: u64,
        request: Request,
    },
    /// Gone: it closed, or went quiet, or the server stopped.
    Closed {
        conn: u64,
    },
    /// A device paired (or was seen): Settings may show it.
    DevicesChanged,
    /// A phone that knows the pairing code asks to pair as `name`: ask the
    /// user (showing `code`, which the phone shows too) and answer.
    PairRequest {
        conn: u64,
        via: Via,
        name: String,
        code: String,
        answer: mpsc::Sender<bool>,
    },
    /// A pairing the user allowed didn't finish: say why in Settings.
    PairFailed {
        why: String,
    },
    /// The pairing code on offer was used up (a phone's opening answered).
    CodeUsed,
    /// Bonjour's trouble (`Some`) while re-registering, or that it's back,
    /// for the local-network path's `generation`-th start.
    Bonjour {
        generation: u64,
        trouble: Option<String>,
    },
    /// That pairing was answered, gave up or timed out: stop asking.
    /// `allowed`: the user said yes (it may still fail to finish).
    PairDone {
        conn: u64,
        allowed: bool,
    },
}

/// Where a connection listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listen {
    /// A Unix socket only the user can open: what `tailscale serve` passes
    /// connections on to.
    Unix(PathBuf),
    /// `127.0.0.1:<port>`.
    Tcp(u16),
    /// The local network: every interface (`[::]:<port>`, IPv4 too), or
    /// loopback in tests.
    Lan(std::net::SocketAddr),
}

/// The listener, accepting on its own thread until [`Server::stop`].
pub struct Server {
    listen: Listen,
    /// Closed to stop the accept loop.
    wake: Option<std::io::PipeWriter>,
    /// The socket file this server made (device, inode): only that one is
    /// removed when it stops, never one a newer server made in its place.
    socket: Option<(u64, u64)>,
    /// The accept loop's thread, joined when it stops: the port is free
    /// again once `stop` returns.
    thread: Option<std::thread::JoinHandle<()>>,
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

impl Server {
    /// Listen, and serve each connection on threads of its own. `check_login`:
    /// connections come through `tailscale serve`, so refuse those whose
    /// Tailscale user isn't [`Shared::login`] (never on the LAN listener,
    /// which has no such headers).
    pub fn start(
        listen: Listen,
        check_login: bool,
        shared: Arc<Shared>,
        tx: UnboundedSender<Inbound>,
    ) -> Result<Server, String> {
        let mut socket = None;
        let via = if matches!(listen, Listen::Lan(_)) { Via::Lan } else { Via::Tailnet };
        let check_login = check_login && via == Via::Tailnet;
        let loopback = matches!(&listen, Listen::Lan(addr) if addr.ip().is_loopback());
        let gate = Gate { check_login, via, loopback, shared };
        let (wake_rx, wake_tx) =
            std::io::pipe().map_err(|err| format!("Couldn't start listening: {err}"))?;
        let thread = match &listen {
            Listen::Unix(path) => {
                let listener = bind_unix(path)?;
                socket = inode(path);
                spawn("remote-listen", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
            Listen::Tcp(port) => {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, *port))
                    .map_err(|err| format!("Couldn't listen on 127.0.0.1:{port}: {err}"))?;
                spawn("remote-listen", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
            Listen::Lan(addr) => {
                // `[::]` takes IPv4 too on macOS (IPV6_V6ONLY is off).
                let listener = TcpListener::bind(addr)
                    .map_err(|err| format!("Couldn't listen on port {}: {err}", addr.port()))?;
                spawn("remote-lan", move || accept_loop(&listener, &wake_rx, &gate, &tx))?
            }
        };
        Ok(Server { listen, wake: Some(wake_tx), socket, thread: Some(thread) })
    }

    pub fn listen(&self) -> &Listen {
        &self.listen
    }

    /// Stop accepting, and return once the listener is closed (its port free,
    /// its socket file gone). Connections already made go when the main
    /// thread closes their outboxes.
    pub fn stop(mut self) {
        // A byte down the wake pipe ends the accept loop, which drops the
        // listener. Written, not only closed: a process spawned meanwhile may
        // hold the write end open (std sets close-on-exec in a second step).
        if let Some(mut wake) = self.wake.take() {
            let _ = io::Write::write_all(&mut wake, &[1]);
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

/// A file's (device, inode), to tell it from another made at the same path.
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

/// Make `dir` (and its parents) if need be, and check it's a real folder
/// of this user's that only they can enter, closing it up if others could.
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

/// Bind the socket at `path`, in a folder only this user can enter (made
/// so, or checked to be), so no one else can reach it or swap it, even for
/// the moment between binding and setting its mode. Replaces a socket a
/// previous run left behind.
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
trait Listener: std::os::fd::AsRawFd {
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

/// Whether the listener has a connection (`true`) or the wake pipe closed
/// (`false`): waits, without a timeout, on both.
fn wait_for(listener: &impl Listener, wake: &std::io::PipeReader) -> bool {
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
    wake: &std::io::PipeReader,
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
    check_login: bool,
    via: Via,
    /// The LAN listener is on loopback (tests, `HAL_REMOTE_LAN_LOOPBACK`):
    /// loopback peers are let in.
    loopback: bool,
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
    fn hang_up(&self);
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
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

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
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

/// What the writer is asked to do.
enum Out {
    /// A message (JSON), sealed into binary frames.
    Message(String),
    /// One whose sender waits to hear whether it was written.
    Acked(String, mpsc::Sender<bool>),
    /// The handshake's reply, as it is (binary).
    Binary(Vec<u8>),
    /// A refusal before the channel is up (text).
    Refusal(String),
    /// Bytes the reader's side wrote (the handshake's answer, pongs, the
    /// closing handshake), as they are.
    Raw(Vec<u8>),
    /// Close the WebSocket properly, then hang up.
    Close,
    /// Hang up now.
    HangUp,
}

/// Sends to one connection. Cheap to clone; sending never blocks, and
/// sending to a connection that's gone does nothing. A connection that
/// falls [`OUTBOX_LEN`] messages behind is dropped.
#[derive(Clone)]
pub struct Outbox {
    tx: mpsc::SyncSender<Out>,
    hang_up: Arc<dyn Fn() + Send + Sync>,
}

impl Outbox {
    fn push(&self, out: Out) -> bool {
        match self.tx.try_send(out) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                log!("[remote] a connection fell behind: dropping it");
                (self.hang_up)();
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }

    pub fn send(&self, message: &ServerMessage) {
        match serde_json::to_string(message) {
            Ok(text) => {
                self.push(Out::Message(text));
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

    pub fn reply(&self, id: u64, result: Result<Response, String>) {
        let result = match result {
            Ok(response) => ReplyResult::Ok(response),
            Err(err) => ReplyResult::Error(err),
        };
        self.send(&ServerMessage::Reply { id, result });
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
}

/// The reader's half: reads the socket, and passes what it writes to the
/// writer. Until the handshake is done, reads have a deadline and a byte
/// budget, all told.
struct ReadHalf<S> {
    stream: S,
    out: Outbox,
    deadline: Option<Instant>,
    budget: Option<usize>,
}

impl<S: Socket> ReadHalf<S> {
    /// Waiting for the user to allow a pairing: no deadline (the wait has
    /// its own), the budget still counting, and reads that come back every
    /// so often to look for the answer.
    fn waiting(&mut self) -> io::Result<()> {
        self.deadline = None;
        self.stream.set_timeout(PAIR_POLL)
    }

    /// The handshake is done: no deadline or budget, only the idle timeout.
    fn authenticated(&mut self) {
        self.deadline = None;
        self.budget = None;
        let _ = self.stream.set_timeout(IDLE_TIMEOUT);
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
    let (out_tx, out_rx) = mpsc::sync_channel(OUTBOX_LEN);
    let outbox = Outbox { tx: out_tx, hang_up: Arc::new(move || killer.hang_up()) };
    let channel = Arc::new(OnceLock::new());
    let sealer = channel.clone();
    if spawn("remote-write", move || write_loop(write_half, out_rx, &sealer)).is_err() {
        return;
    }
    let read = ReadHalf {
        stream,
        out: outbox.clone(),
        deadline: Some(Instant::now() + HELLO_TIMEOUT),
        budget: Some(HELLO_BUDGET),
    };
    // Nothing bigger than an opening until the Hello is in.
    let config = WebSocketConfig::default()
        .max_message_size(Some(secure::MAX_OPENING))
        .max_frame_size(Some(secure::MAX_OPENING));
    let check = |request: &HttpRequest, response: HttpResponse| {
        check_request(request, gate).map(|()| response)
    };
    let Ok(mut ws) = tungstenite::accept_hdr_with_config(read, check, Some(config)) else {
        // The refusal (if it got that far) is queued before this.
        outbox.hang_up();
        return;
    };
    let Some((device, mode)) =
        handshake(&mut ws, conn, gate.via, &outbox, &channel, &gate.shared, tx)
    else {
        outbox.close();
        return;
    };
    ws.get_mut().authenticated();
    drop(unauthenticated);
    let via = gate.via;
    if tx
        .unbounded_send(Inbound::Connected { conn, via, device, mode, out: outbox.clone() })
        .is_err()
    {
        outbox.close();
        return;
    }
    while let Some(message) = next_message(&mut ws, &channel) {
        let Some((id, request)) = parse(&message, &outbox) else { continue };
        if matches!(request, Request::Hello { .. }) {
            outbox.reply(id, Err("This connection said hello already.".into()));
            continue;
        }
        if tx.unbounded_send(Inbound::Request { conn, id, request }).is_err() {
            break;
        }
    }
    let _ = tx.unbounded_send(Inbound::Closed { conn });
    outbox.hang_up();
}

/// The handshake: only [`WS_PATH`], and behind `tailscale serve` only the
/// Mac's own Tailscale user's devices.
fn check_request(request: &HttpRequest, gate: &Gate) -> Result<(), ErrorResponse> {
    let refuse = |status: StatusCode, why: &str| {
        let mut response = ErrorResponse::new(Some(why.to_owned()));
        *response.status_mut() = status;
        response
    };
    // Browsers send one (a web page reaching for the socket); the apps don't.
    if request.headers().contains_key("Origin") {
        return Err(refuse(StatusCode::FORBIDDEN, "Not from a web page."));
    }
    if request.uri().path() != WS_PATH {
        return Err(refuse(StatusCode::NOT_FOUND, "Not found."));
    }
    if !gate.check_login {
        return Ok(());
    }
    let login = request
        .headers()
        .get("Tailscale-User-Login")
        .and_then(|value| value.to_str().ok())
        .map(decode_header_word)
        .filter(|login| !login.is_empty());
    let Some(login) = login else {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "This Mac takes connections only from devices signed in to Tailscale as its own \
             user, not tagged or shared ones.",
        ));
    };
    let ours = gate.shared.login.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match ours {
        Some(ours) if ours.eq_ignore_ascii_case(&login) => Ok(()),
        Some(_) => Err(refuse(
            StatusCode::FORBIDDEN,
            "This device is signed in to Tailscale as another user than the Mac.",
        )),
        None => Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "The Mac doesn't know its Tailscale user yet: is Tailscale running on it?",
        )),
    }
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
fn handshake<S: Socket>(
    ws: &mut WebSocket<ReadHalf<S>>,
    conn: u64,
    via: Via,
    outbox: &Outbox,
    slot: &OnceLock<Mutex<Channel>>,
    shared: &Shared,
    tx: &UnboundedSender<Inbound>,
) -> Option<(String, Mode)> {
    let refuse = |reason, message: &str| {
        outbox.refuse(reason, message);
        None
    };
    let frame = next_binary(ws).filter(|f| f.len() <= secure::MAX_OPENING)?;
    let opening = HostOpening::read(&frame).ok()?;
    let Some(auth) = opening.auth.clone().filter(|_| opening.protocol == PROTOCOL) else {
        let newer = if opening.protocol > PROTOCOL { "the Mac's app" } else { "this app" };
        return refuse(
            RefusalReason::Protocol,
            &format!(
                "This app and the Mac's speak different versions of the protocol: update {newer}."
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
                "This Mac doesn't know this phone any more: pair it again from the Mac's \
                 Settings → Mobile.",
            );
        }
        Err(reason) => {
            return refuse(
                reason,
                "There's no pairing code on offer (it was used, taken back or expired): show a \
                 new QR code in the Mac's Settings → \
                 Mobile and scan it.",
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
    let (id, protocol, mode, device_name) = match serde_json::from_slice::<ClientMessage>(&message)
    {
        Ok(ClientMessage { id, request: Request::Hello { protocol, mode, device_name } }) => {
            (id, protocol, mode, device_name)
        }
        Ok(ClientMessage { id, .. }) => {
            outbox.reply(id, Err("Say hello first.".into()));
            return None;
        }
        Err(_) => {
            outbox.reply(message_id(&message), Err("Say hello first.".into()));
            return None;
        }
    };
    if protocol != PROTOCOL {
        outbox.reply(id, Err("This app and the Mac's speak different protocols.".into()));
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
    // Saving: a pairing always, a known device only when its last-seen
    // time is stale (not on every connection).
    let mut save = true;
    let welcomed = match &auth {
        Auth::Device { device_id } => {
            save = shared.devices.lock().as_mut().is_some_and(|d| d.seen(device_id.as_str(), now));
            Ok((device_id.clone(), None))
        }
        Auth::Pair => pair(conn, via, &digits, device_name, shared, tx, ws),
    };
    let (device, token) = match welcomed {
        Ok(welcomed) => welcomed,
        Err(err) => {
            outbox.reply(id, Err(err));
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
            outbox.reply(id, Err(format!("The Mac couldn't save the pairing: {err}")));
            return None;
        }
    }
    let paired = token.is_some();
    let paths = shared.paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
            plugins: shared.plugins.lock().unwrap_or_else(|e| e.into_inner()).clone(),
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
    Some((device, mode))
}

/// A pairing, proved by its Hello: ask the user (showing `code`), and on
/// Allow make the device. Its id and token.
fn pair<S: Socket>(
    conn: u64,
    via: Via,
    code: &str,
    name: Option<String>,
    shared: &Shared,
    tx: &UnboundedSender<Inbound>,
    ws: &mut WebSocket<ReadHalf<S>>,
) -> Result<(String, Option<String>), String> {
    if code.is_empty() {
        return Err("The pairing couldn't be checked: try again.".into());
    }
    let name: String = name.unwrap_or_default().trim().chars().take(64).collect();
    let name = if name.is_empty() { "Phone".to_owned() } else { name };
    let (answer, allowed) = mpsc::channel();
    let asked =
        Inbound::PairRequest { conn, via, name: name.clone(), code: code.to_owned(), answer };
    if tx.unbounded_send(asked).is_err() {
        return Err("The Mac is closing.".into());
    }
    // Wait for the answer, reading the socket meanwhile to notice the phone
    // going (a Close, the end of the stream, an error): the prompt goes with
    // it, so an Allow can't add a phone that isn't there. Its pings are
    // answered; anything else is refused, as nothing comes before the
    // Welcome.
    if ws.get_mut().waiting().is_err() {
        let _ = tx.unbounded_send(Inbound::PairDone { conn, allowed: false });
        return Err("The Mac couldn't wait for the answer: try again.".into());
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
                break Err("The phone went.");
            }
            Ok(_) => break Err("Nothing comes before the Welcome."),
            Err(tungstenite::Error::Io(err))
                if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => break Err("The phone went."),
        }
    };
    let _ = tx.unbounded_send(Inbound::PairDone { conn, allowed: answer == Ok(true) });
    if !answer? {
        return Err("The Mac didn't allow pairing.".into());
    }
    let device = shared
        .devices
        .lock()
        .as_mut()
        .map(|devices| devices.add(&name, crate::store::now_unix()))
        .ok_or("The Mac's paired devices aren't readable.")?;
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
                Some(id) => outbox.reply(id, Err(format!("The Mac doesn't understand: {err}"))),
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

fn write_loop<S: Socket>(stream: S, rx: mpsc::Receiver<Out>, channel: &OnceLock<Mutex<Channel>>) {
    let mut ws = WebSocket::from_raw_socket(stream, Role::Server, None);
    // Pings only once the handshake is done, every `PING_EVERY` whether or
    // not messages go meanwhile: the reader drops a connection it hears
    // nothing from (not even a pong) for `IDLE_TIMEOUT`, busy or not.
    let mut open = false;
    let mut pinged = Instant::now();
    loop {
        let wait = PING_EVERY.saturating_sub(pinged.elapsed()).max(Duration::from_millis(1));
        let sent = match rx.recv_timeout(wait) {
            Ok(Out::Message(json)) => send_sealed(&mut ws, channel, &json),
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
                stream.write_all(&bytes).and_then(|()| stream.flush()).map_err(drop)
            }
            Ok(Out::Close) => {
                let _ = ws.close(None);
                let _ = ws.flush();
                break;
            }
            Ok(Out::HangUp) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
        };
        if sent.is_err() {
            break;
        }
        if pinged.elapsed() >= PING_EVERY {
            pinged = Instant::now();
            if open && ws.send(Message::Ping(Default::default())).is_err() {
                break;
            }
        }
    }
    ws.get_ref().hang_up();
}

/// The Mac's name as the user knows it ("Ada's MacBook Pro"), else its
/// host name.
pub(super) fn host_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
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
            .unwrap_or_else(|| "Mac".to_owned())
    })
    .clone()
}

#[cfg(test)]
mod tests;
