//! One remote client ([`hal_remote_client::Client`]) and the I/O it asks
//! for: the real [`Link`].
//!
//! - **Sockets:** each connection has a thread that dials and then reads,
//!   [`READ_CHUNK`] bytes at a time (the client takes each chunk apart
//!   before the next is read, so this bounds what waits in it), and a
//!   thread that writes, in order, telling the client each write is done
//!   before the next. A read that waits [`IDLE`] tells the client the
//!   connection is idle: it pings, and gives up if the ping goes
//!   unanswered. That's the only wake while nothing happens.
//! - **Timers:** one at a time ([`Timers`], on the GPUI background
//!   executor); setting another drops (cancels) it.
//! - **The lock:** the client is behind a lock those threads take to report
//!   to it and carry out what it asks next. A report may be a whole message
//!   to decrypt and parse (up to the protocol's 32 MiB), so the main thread
//!   never takes it: what the app asks ([`Link::run`]) is queued and
//!   applied in order on the background executor, and shutting only sets a
//!   flag there.
//! - **Delivery:** when the client has something for the app (a change, a
//!   new key) one drain is scheduled on the background executor, however
//!   many changes come before it runs. It takes the changes and hands them
//!   to `notify`, which passes them to the main thread.
//!
//! Nothing here touches the main thread or the disk.

use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    net::{Shutdown, TcpStream, ToSocketAddrs as _},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use gpui::BackgroundExecutor;
use hal_remote_client::{Action, Client, Options};

use super::panels::{Desktop, Session};

use super::model::{Change, Drained, Link, LinkId, Out};

/// The most read from a socket at once.
const READ_CHUNK: usize = 16 * 1024;
/// How long a connection may read nothing before the client pings: the
/// phone's full-mode figure (`mobile/core`'s `IDLE_MS`).
const IDLE: Duration = Duration::from_secs(20);
/// How long dialling one address may take. The client's own timer gives
/// up sooner on the local network.
const DIAL: Duration = Duration::from_secs(15);

/// Hands a link's changes to the app. Called on a background thread, with
/// the link's lock held (so its deliveries stay in order): it must only
/// pass them on.
pub type Notify = Arc<dyn Fn(LinkId, Drained) + Send + Sync>;

/// Runs closures off the calling thread.
pub trait Timers: Send + Sync {
    /// Run `then` after `delay`, unless the [`Timer`] is dropped first.
    fn after(&self, delay: Duration, then: Box<dyn FnOnce() + Send>) -> Timer;
    /// Run `then` soon.
    fn spawn(&self, then: Box<dyn FnOnce() + Send>);
}

/// A timer set: dropping it cancels it.
pub struct Timer(#[expect(dead_code, reason = "held to keep the timer set")] Box<dyn Send>);

/// [`Timers`] on the GPUI background executor: a task that sleeps, dropped
/// to cancel it.
pub struct Executor(pub BackgroundExecutor);

impl Timers for Executor {
    fn after(&self, delay: Duration, then: Box<dyn FnOnce() + Send>) -> Timer {
        let executor = self.0.clone();
        Timer(Box::new(self.0.spawn(async move {
            executor.timer(delay).await;
            then();
        })))
    }

    fn spawn(&self, then: Box<dyn FnOnce() + Send>) {
        self.0.spawn(async move { then() }).detach();
    }
}

/// A client and its I/O. Dropping it doesn't stop the I/O: [`Link::shut`]
/// does.
pub struct Driver {
    inner: Arc<Mutex<Inner>>,
    /// What the app asked, not yet applied.
    queue: Arc<Mutex<Queue>>,
    /// Shut: nothing more is applied or reported.
    shut: Arc<AtomicBool>,
    timers: Arc<dyn Timers>,
}

#[derive(Default)]
struct Queue {
    changes: Vec<Change>,
    /// A task to apply them is on its way.
    scheduled: bool,
}

struct Inner {
    id: LinkId,
    client: Client<Desktop>,
    sockets: HashMap<u64, Socket>,
    timer: Option<Timer>,
    timers: Arc<dyn Timers>,
    notify: Notify,
    /// What the app must keep (a new key, new paths).
    out: Vec<Out>,
    /// A drain is on its way.
    draining: bool,
    /// The computer's terminals, as its last Welcome granted them.
    terminals: super::panels::TermAccess,
    shut: Arc<AtomicBool>,
    /// This, for what's started from here (socket threads, timers).
    me: Weak<Mutex<Inner>>,
}

/// One connection, as the client knows it.
struct Socket {
    /// Set once it's connected.
    stream: Arc<OnceLock<TcpStream>>,
    /// Closed (by the client or a shut): don't connect, stop reading.
    closed: Arc<AtomicBool>,
    /// To the writer: bytes to write, in order. Dropped with the socket,
    /// which ends the writer.
    writes: mpsc::Sender<Vec<u8>>,
}

impl Socket {
    fn close(&self) {
        // Flag first, then shut what's connected: the dialling thread sets
        // the stream, then checks the flag, so one of the two sees the other.
        self.closed.store(true, Ordering::SeqCst);
        if let Some(stream) = self.stream.get() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Driver {
    pub fn new(id: LinkId, options: Options, timers: Arc<dyn Timers>, notify: Notify) -> Self {
        let shut = Arc::new(AtomicBool::new(false));
        let mut session = Session::new(options, Desktop::default());
        // A new thread starts only in a project the computer lists now.
        session.exact_new_threads();
        let inner = Arc::new_cyclic(|me| {
            Mutex::new(Inner {
                id,
                client: Client::new(session),
                sockets: HashMap::new(),
                timer: None,
                timers: timers.clone(),
                notify,
                out: Vec::new(),
                draining: false,
                terminals: super::panels::TermAccess::default(),
                shut: shut.clone(),
                me: me.clone(),
            })
        });
        Driver { inner, queue: Arc::default(), shut, timers }
    }
}

/// Lock the client behind `inner`, if it's still there and not shut.
fn locked(inner: &Weak<Mutex<Inner>>, then: impl FnOnce(&mut Inner)) {
    let Some(inner) = inner.upgrade() else { return };
    let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
    if inner.shut.load(Ordering::SeqCst) {
        return;
    }
    then(&mut inner);
}

/// Report to the client, then carry out what it asks.
fn with(inner: &Weak<Mutex<Inner>>, report: impl FnOnce(&mut Client<Desktop>)) {
    locked(inner, |inner| {
        report(&mut inner.client);
        inner.pump();
    });
}

/// Connection `conn` ended by itself (its dial failed, the peer closed, a
/// read failed): its socket goes (which ends its writer), and the client
/// hears why. (The client asks to close only connections it ends itself.)
fn closed(inner: &Weak<Mutex<Inner>>, conn: u64, error: Option<String>) {
    locked(inner, |inner| {
        if let Some(socket) = inner.sockets.remove(&conn) {
            socket.close();
        }
        inner.client.on_closed(conn, error);
        inner.pump();
    });
}

impl Inner {
    /// Carry out the client's actions, oldest first. Nothing here blocks or
    /// calls back into the client: threads and timers report later.
    fn pump(&mut self) {
        while let Some(action) = self.client.next_action() {
            match action {
                Action::Connect { conn, host, port } => self.connect(conn, host, port),
                Action::Write { conn, bytes } => {
                    // To a socket that's gone: nothing waits for its write.
                    if let Some(socket) = self.sockets.get(&conn) {
                        let _ = socket.writes.send(bytes);
                    }
                }
                Action::Close { conn } => {
                    if let Some(socket) = self.sockets.remove(&conn) {
                        socket.close();
                    }
                }
                Action::SetTimer { timer, delay_ms } => {
                    let me = self.me.clone();
                    let fire = Box::new(move || with(&me, |client| client.on_timer(timer)));
                    // Replaces (and so cancels) the last one.
                    self.timer = Some(self.timers.after(Duration::from_millis(delay_ms), fire));
                }
                Action::Paired { paths, device_id, token, host_name } => {
                    self.out.push(Out::Paired { paths, device_id, token, host_name });
                    self.tell();
                }
                Action::PathsChanged(paths) => {
                    self.out.push(Out::PathsChanged(paths));
                    self.tell();
                }
                Action::Wake => self.tell(),
            }
        }
    }

    /// Schedule a drain, unless one is on its way.
    fn tell(&mut self) {
        if self.draining {
            return;
        }
        self.draining = true;
        let me = self.me.clone();
        self.timers.spawn(Box::new(move || locked(&me, Inner::drain)));
    }

    /// Take what changed and hand it to the app.
    fn drain(&mut self) {
        self.draining = false;
        // Only what the app uses goes to the main thread: the connection,
        // the lists, the transcripts views show, notifications, held sends,
        // and panel catalog data. Include the plugin names again with a
        // catalog since a newly paired link can report it after its Welcome.
        let mut changes = self.client.run(Session::take_changes);
        let panels = self.client.run(|s| {
            let server = s.server_id().unwrap_or_default().to_owned();
            // Before this connection's Welcome, nothing's known of what it
            // grants: an offline computer isn't an older one.
            let granted = s.ready().then(|| s.granted(hal_remote_proto::Feature::DesktopViews));
            let events = s.granted(hal_remote_proto::Feature::DesktopEvents);
            let terminals = known_terminals(
                &mut self.terminals,
                s.ready().then(|| super::panels::TermAccess {
                    input: s.granted(hal_remote_proto::Feature::TerminalInput),
                    create: s.granted(hal_remote_proto::Feature::TerminalCreate),
                    close: s.granted(hal_remote_proto::Feature::TerminalClose),
                    boot: s.ext().boot.clone(),
                }),
            );
            let panels = s.ext_mut().take(&server, granted, events, terminals);
            if granted == Some(true) && changes.plugins.is_none() && panels.catalog.is_some() {
                changes.plugins = Some(s.plugins());
            }
            panels
        });
        let counts = self.client.session().counts();
        let out = std::mem::take(&mut self.out);
        self.pump();
        (self.notify)(self.id, Drained { changes, panels, out, counts });
    }

    /// Open connection `conn`: a thread dials, then reads; another writes.
    fn connect(&mut self, conn: u64, host: String, port: u16) {
        let (writes, to_write) = mpsc::channel::<Vec<u8>>();
        let socket = Socket {
            stream: Arc::new(OnceLock::new()),
            closed: Arc::new(AtomicBool::new(false)),
            writes,
        };
        let (stream, closed_flag, me) =
            (socket.stream.clone(), socket.closed.clone(), self.me.clone());
        let started = std::thread::Builder::new()
            .name("computer-socket".into())
            .spawn(move || run_socket(conn, &host, port, &stream, &closed_flag, to_write, &me));
        self.sockets.insert(conn, socket);
        if let Err(err) = started {
            // Not from here: the client may not be called back while it's
            // carrying out its actions.
            let me = self.me.clone();
            let error = format!("No thread: {err}");
            self.timers.spawn(Box::new(move || closed(&me, conn, Some(error))));
        }
    }
}

/// A connection's life: dial, start the writer, read until it ends.
fn run_socket(
    conn: u64,
    host: &str,
    port: u16,
    slot: &OnceLock<TcpStream>,
    closed_flag: &AtomicBool,
    to_write: mpsc::Receiver<Vec<u8>>,
    me: &Weak<Mutex<Inner>>,
) {
    let stream = match dial(host, port) {
        Ok(stream) => stream,
        Err(err) => {
            if !closed_flag.load(Ordering::SeqCst) {
                closed(me, conn, Some(err));
            }
            return;
        }
    };
    let writer = stream.try_clone();
    let _ = slot.set(stream);
    let Some(stream) = slot.get() else { return };
    if closed_flag.load(Ordering::SeqCst) {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let writer = match writer {
        Ok(writer) => writer,
        Err(err) => return closed(me, conn, Some(err.to_string())),
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(IDLE));
    let me_writer = me.clone();
    let wrote = std::thread::Builder::new()
        .name("computer-writer".into())
        .spawn(move || run_writer(conn, writer, &to_write, &me_writer));
    if let Err(err) = wrote {
        let _ = stream.shutdown(Shutdown::Both);
        return closed(me, conn, Some(format!("No thread: {err}")));
    }
    with(me, |client| client.on_connected(conn));
    read(conn, stream, closed_flag, me);
}

/// Resolve `host` and connect to the first address that answers.
fn dial(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = (host, port).to_socket_addrs().map_err(|err| err.to_string())?;
    let mut last = "no address".to_owned();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, DIAL) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err.to_string(),
        }
    }
    Err(last)
}

fn read(conn: u64, mut stream: &TcpStream, closed_flag: &AtomicBool, me: &Weak<Mutex<Inner>>) {
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let read = stream.read(&mut buf);
        if closed_flag.load(Ordering::SeqCst) {
            return;
        }
        match read {
            Ok(0) => return closed(me, conn, None),
            Ok(n) => with(me, |client| client.on_data(conn, &buf[..n])),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                with(me, |client| client.on_idle(conn));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return closed(me, conn, Some(err.to_string())),
        }
        if me.strong_count() == 0 {
            return;
        }
    }
}

/// Write what comes, in order, saying each is written before the next.
/// Ends when the socket's sender goes (it closed) or a write fails (which
/// shuts the socket, so the reader reports why).
fn run_writer(
    conn: u64,
    mut stream: TcpStream,
    to_write: &mpsc::Receiver<Vec<u8>>,
    me: &Weak<Mutex<Inner>>,
) {
    while let Ok(bytes) = to_write.recv() {
        if let Err(err) = stream.write_all(&bytes) {
            log!("[computers] a write failed: {err}");
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        with(me, |client| client.on_written(conn, bytes.len()));
    }
}

impl Link for Driver {
    fn run(&self, change: Change) {
        if self.shut.load(Ordering::SeqCst) {
            return;
        }
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.changes.push(change);
        if queue.scheduled {
            return;
        }
        queue.scheduled = true;
        drop(queue);
        let (me, queue) = (Arc::downgrade(&self.inner), self.queue.clone());
        self.timers.spawn(Box::new(move || {
            locked(&me, |inner| {
                // Taken under the client's lock: changes queued later apply
                // after these, whichever task gets the lock first.
                let changes = {
                    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
                    queue.scheduled = false;
                    std::mem::take(&mut queue.changes)
                };
                for change in changes {
                    inner.client.run(change);
                }
                inner.pump();
            });
        }));
    }

    fn shut(&self) {
        self.shut.store(true, Ordering::SeqCst);
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).changes.clear();
        // Closing the sockets takes the client's lock: not on this thread.
        let inner = self.inner.clone();
        self.timers.spawn(Box::new(move || {
            let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.timer = None;
            inner.out.clear();
            for (_, socket) in inner.sockets.drain() {
                socket.close();
            }
        }));
    }
}

/// What a drain says of the computer's terminals: what this connection's
/// Welcome granted (`now`), or before one, what was last known. An offline
/// computer hasn't taken input or creating away, and saying so would tell
/// every waiting pane its access changed.
fn known_terminals(
    last: &mut super::panels::TermAccess,
    now: Option<super::panels::TermAccess>,
) -> super::panels::TermAccess {
    if let Some(now) = now {
        *last = now;
    }
    last.clone()
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// [`Timers`] on plain threads (GPUI's test executor takes no work from
    /// other threads).
    struct Threads;

    impl Timers for Threads {
        fn after(&self, delay: Duration, then: Box<dyn FnOnce() + Send>) -> Timer {
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                if !flag.load(Ordering::SeqCst) {
                    then();
                }
            });
            Timer(Box::new(Cancel(cancelled)))
        }

        fn spawn(&self, then: Box<dyn FnOnce() + Send>) {
            std::thread::spawn(then);
        }
    }

    #[test]
    fn terminal_access_holds_until_the_next_welcome() {
        use super::super::panels::TermAccess;
        let mut last = TermAccess::default();
        let granted =
            TermAccess { input: true, create: true, close: false, boot: Some("run-1".into()) };
        assert_eq!(known_terminals(&mut last, Some(granted.clone())), granted);
        // Offline or connecting again: nothing's known, so nothing changes.
        assert_eq!(known_terminals(&mut last, None), granted);
        assert_eq!(known_terminals(&mut last, None), granted);
        // The next Welcome says what's granted now, even less.
        let fewer =
            TermAccess { input: true, create: false, close: false, boot: Some("run-2".into()) };
        assert_eq!(known_terminals(&mut last, Some(fewer.clone())), fewer);
        assert_eq!(known_terminals(&mut last, None), fewer);
    }

    struct Cancel(Arc<AtomicBool>);

    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn driver(port: u16) -> (Driver, mpsc::Receiver<Drained>) {
        let (tx, drained) = mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move |id, d| {
            assert_eq!(id, 7);
            let _ = tx.lock().unwrap().send(d);
        });
        let options = Options {
            device_name: "test".into(),
            mode: hal_remote_proto::Mode::Full,
            hosts: hal_remote_proto::Hosts::Any,
            features: Vec::new(),
        };
        let driver = Driver::new(7, options, Arc::new(Threads), notify);
        let paths = hal_remote_client::ServerPaths {
            server_id: "0123456789abcdef".into(),
            tailnet: Some(format!("127.0.0.1:{port}")),
            lan: None,
        };
        let code = hal_remote_client::Credentials::PairingCode {
            code: hal_remote_client::Secret::new("0".repeat(32)),
        };
        driver.run(Box::new(move |s| {
            s.network_changed(false, true);
            s.set_server(paths, code);
        }));
        (driver, drained)
    }

    /// Read the client's WebSocket upgrade request.
    fn upgrade(peer: &mut TcpStream) {
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = peer.read(&mut buf).unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
        }
        assert!(got.starts_with(b"GET /v1/ws HTTP/1.1"), "{}", String::from_utf8_lossy(&got));
    }

    fn sockets(driver: &Driver) -> usize {
        driver.inner.lock().unwrap().sockets.len()
    }

    /// Wait (bounded) until `done` holds.
    fn eventually(done: impl Fn() -> bool) -> bool {
        for _ in 0..500 {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A socket opens, its bytes go out, an answer that isn't a WebSocket
    /// ends it and the app hears of it, and shutting stops it all.
    #[test]
    fn a_socket_connects_reads_and_closes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (driver, drained) = driver(listener.local_addr().unwrap().port());
        let (mut peer, _) = listener.accept().unwrap();
        drop(listener);
        upgrade(&mut peer);
        // Something that isn't a WebSocket answers: the client gives up on
        // it, says so, and closes.
        peer.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n").unwrap();
        let mut rest = Vec::new();
        let _ = peer.read_to_end(&mut rest);
        let mut waited = false;
        while let Ok(d) = drained.recv_timeout(Duration::from_secs(5)) {
            if let Some(hal_remote_client::Connection::Waiting { .. }) = d.changes.connection {
                waited = true;
                break;
            }
        }
        assert!(waited, "the app heard it's waiting to try again");
        assert!(eventually(|| sockets(&driver) == 0));
        driver.shut();
        // A shut driver applies nothing more.
        driver.run(Box::new(|s| s.retry_now()));
        assert!(driver.queue.lock().unwrap().changes.is_empty());
    }

    /// A connection the peer drops goes, with its writer: nothing is left
    /// open (the client asks to close only connections it ends).
    #[test]
    fn a_connection_the_peer_drops_leaves_nothing_behind() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (driver, _drained) = driver(listener.local_addr().unwrap().port());
        let (mut peer, _) = listener.accept().unwrap();
        upgrade(&mut peer);
        assert_eq!(sockets(&driver), 1);
        // Tries again refused, so they don't linger either.
        drop(listener);
        drop(peer);
        assert!(eventually(|| sockets(&driver) == 0), "the socket went");
        driver.shut();
    }
}
