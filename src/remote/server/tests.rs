//! The server over a real socket, with a tungstenite client speaking the
//! Noise channel: the handshake, pairing with the user's answer, refusals,
//! the limits before a connection proves itself, and what reaches the main
//! thread.

use std::{os::unix::net::UnixStream, path::PathBuf, time::Duration};

use std::net::{SocketAddr, TcpStream};

use futures::channel::mpsc::{TryRecvError, UnboundedReceiver, unbounded};
use hal_remote_proto::{
    ClientMessage, Mode, PROTOCOL, ReplyResult, Request, Response, ServerMessage,
    secure::{self, Auth, Channel, ClientHandshake, Refusal, RefusalReason},
};
use tungstenite::{Message, WebSocket, client::IntoClientRequest as _, http::HeaderValue};

use super::*;

struct Fixture {
    dir: PathBuf,
    socket: PathBuf,
    shared: Arc<Shared>,
    server: Option<Server>,
    inbound: UnboundedReceiver<Inbound>,
    tx: futures::channel::mpsc::UnboundedSender<Inbound>,
}

impl Fixture {
    fn new(name: &str, check_login: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("hal-remote-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("sock").join("r.sock");
        let shared = Arc::new(Shared {
            devices: devices::Store::new(dir.join("devices.json")),
            login: Mutex::new(Some("me@example.com".into())),
            offer: Mutex::new(None),
            paths: Mutex::new(Paths { mac_id: "0123456789abcdef".into(), ..Paths::default() }),
            plugins: Mutex::default(),
            open: Arc::default(),
            unauthenticated_tailnet: Arc::default(),
            unauthenticated_lan: Arc::default(),
        });
        let (tx, inbound) = unbounded();
        let server =
            Server::start(Listen::Unix(socket.clone()), check_login, shared.clone(), tx.clone())
                .unwrap();
        Fixture { dir, socket, shared, server: Some(server), inbound, tx }
    }

    fn ws(&self, path: &str, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        upgrade(Stream::Unix(stream), path, headers)
    }

    /// A local-network listener beside the Tailscale one, on loopback:
    /// (it, its address). Asked for the login check, which it never does.
    fn lan(&self) -> (Server, SocketAddr) {
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        (
            Server::start(Listen::Lan(addr), true, self.shared.clone(), self.tx.clone()).unwrap(),
            addr,
        )
    }

    fn ws_lan(&self, addr: SocketAddr, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
        let stream = TcpStream::connect(addr).map_err(tungstenite::Error::Io)?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        upgrade(Stream::Tcp(stream), WS_PATH, headers)
    }

    fn code(&self) -> String {
        self.shared.devices.lock().get_or_insert_with(Default::default).new_code(Instant::now())
    }

    fn code_on_offer(&self) -> Option<String> {
        self.shared.devices.lock().as_mut().and_then(|d| d.pairing_code(Instant::now()).ok())
    }

    /// The next message the main thread would get.
    fn inbound(&mut self) -> Inbound {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.inbound.try_recv() {
                Ok(inbound) => return inbound,
                Err(TryRecvError::Closed) => panic!("the server hung up"),
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => panic!("nothing came"),
            }
        }
    }

    /// Skip `DevicesChanged` (and earlier clients closing) to the next
    /// connection.
    fn connected(&mut self) -> (u64, String, Mode, Outbox) {
        loop {
            match self.inbound() {
                Inbound::Connected { conn, device, mode, out, .. } => {
                    return (conn, device, mode, out);
                }
                Inbound::Request { .. } | Inbound::PairRequest { .. } => {
                    panic!("expected a connection")
                }
                _ => {}
            }
        }
    }

    /// The next pairing request: (name, code, answer).
    fn pair_request(&mut self) -> (String, String, mpsc::Sender<bool>) {
        loop {
            if let Inbound::PairRequest { name, code, answer, .. } = self.inbound() {
                return (name, code, answer);
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

type Socket = WebSocket<Stream>;

/// What a test client connects by: the Tailscale path's socket, or TCP.
#[derive(Debug)]
enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.flush(),
            Stream::Tcp(s) => s.flush(),
        }
    }
}

/// The WebSocket upgrade, with `headers`.
fn upgrade(stream: Stream, path: &str, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
    let mut request = format!("ws://localhost{path}").into_client_request().unwrap();
    for (name, value) in headers {
        let name = tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap();
        request.headers_mut().insert(name, HeaderValue::from_str(value).unwrap());
    }
    tungstenite::client(request, stream).map(|(ws, _)| ws).map_err(|err| match err {
        tungstenite::HandshakeError::Failure(err) => err,
        tungstenite::HandshakeError::Interrupted(_) => tungstenite::Error::ConnectionClosed,
    })
}

/// A client past the Noise handshake.
struct Client {
    ws: Socket,
    channel: Channel,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Client")
    }
}

/// What came back to an opening.
#[derive(Debug)]
enum Opened {
    Channel(Client),
    Refused(Refusal),
    /// Hung up without a word.
    Closed,
}

fn read(ws: &mut Socket) -> Option<Message> {
    loop {
        match ws.read() {
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(message) => return Some(message),
        }
    }
}

/// The opening and the host's answer, without the reveal.
fn answer(mut ws: Socket, auth: Auth, secret: &str) -> (Socket, ClientHandshake, Option<Message>) {
    let (handshake, opening) = ClientHandshake::start(auth, secret).unwrap();
    ws.send(Message::binary(opening)).unwrap();
    let reply = read(&mut ws);
    (ws, handshake, reply)
}

fn open(ws: Socket, auth: Auth, secret: &str) -> Opened {
    let (mut ws, handshake, reply) = answer(ws, auth, secret);
    match reply {
        Some(Message::Binary(reply)) => match handshake.finish(&reply) {
            Ok((channel, reveal)) => {
                ws.send(Message::binary(reveal)).unwrap();
                Opened::Channel(Client { ws, channel })
            }
            Err(_) => Opened::Closed,
        },
        Some(Message::Text(text)) => Opened::Refused(secure::read_refusal(text.as_str()).unwrap()),
        _ => Opened::Closed,
    }
}

impl Client {
    fn send(&mut self, id: u64, request: Request) {
        for frame in self.channel.seal_json(&ClientMessage { id, request }).unwrap() {
            self.ws.send(Message::binary(frame)).unwrap();
        }
    }

    fn send_raw(&mut self, json: &str) {
        for frame in self.channel.seal(json.as_bytes()).unwrap() {
            self.ws.send(Message::binary(frame)).unwrap();
        }
    }

    /// The next message; `None` once closed.
    fn recv(&mut self) -> Option<ServerMessage> {
        loop {
            let Message::Binary(frame) = read(&mut self.ws)? else { return None };
            if let Some(message) = self.channel.open_json(&frame).unwrap() {
                return Some(message);
            }
        }
    }

    fn reply(&mut self, id: u64) -> Result<Response, String> {
        match self.recv() {
            Some(ServerMessage::Reply { id: got, result }) => {
                assert_eq!(got, id);
                match result {
                    ReplyResult::Ok(response) => Ok(response),
                    ReplyResult::Error(err) => Err(err),
                }
            }
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    fn closed(&mut self) -> bool {
        self.recv().is_none()
    }

    fn hello(&mut self, name: Option<&str>) {
        let device_name = name.map(str::to_owned);
        self.send(1, Request::Hello { protocol: PROTOCOL, mode: Mode::Full, device_name });
    }
}

fn opened(opened: Opened) -> Client {
    match opened {
        Opened::Channel(client) => client,
        other => panic!("expected a channel, got {other:?}"),
    }
}

fn refused(opened: Opened) -> RefusalReason {
    match opened {
        Opened::Refused(refusal) => refusal.reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Pair a phone, the user allowing it: the client, its id and token.
fn pair(fixture: &mut Fixture, name: &str) -> (Client, String, String) {
    let code = fixture.code();
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code));
    client.hello(Some(name));
    let (asked, digits, answer) = fixture.pair_request();
    assert_eq!(asked, name);
    // The user sees the same six digits as the phone.
    assert_eq!(Some(digits.as_str()), client.channel.pairing_code());
    answer.send(true).unwrap();
    let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
    (client, welcome.device_id, welcome.token.unwrap())
}

#[test]
fn pairs_on_allow_then_connects_as_the_device() {
    let mut fixture = Fixture::new("pair", false);
    let (_, device, token) = pair(&mut fixture, "Pixel 9");
    assert_eq!(token.len(), 64);
    let (_, connected, mode, _) = fixture.connected();
    assert_eq!((connected.as_str(), mode), (device.as_str(), Mode::Full));
    assert_eq!(fixture.code_on_offer(), None, "the code is used up");

    let auth = Auth::Device { device_id: device.clone() };
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth, &token));
    client.hello(None);
    let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
    assert_eq!((welcome.device_id.as_str(), welcome.token), (device.as_str(), None));
    fixture.connected();
    let saved = std::fs::read_to_string(fixture.dir.join("devices.json")).unwrap();
    assert!(saved.contains("Pixel 9"));
}

#[test]
fn answering_a_pairing_uses_its_code_up_even_if_the_phone_hangs_up() {
    let fixture = Fixture::new("one-try", false);
    let code = fixture.code();
    // The host answers, then the other side drops it: no reveal, no Hello.
    let (ws, _, reply) = answer(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code);
    assert!(matches!(reply, Some(Message::Binary(_))));
    drop(ws);
    assert_eq!(fixture.code_on_offer(), None);
    // So a second try with the same code (another go at the six digits)
    // is refused.
    let second = open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code);
    assert_eq!(refused(second), RefusalReason::NoPairing);
}

#[test]
fn a_denied_pairing_makes_no_device() {
    let mut fixture = Fixture::new("deny", false);
    let code = fixture.code();
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code));
    client.hello(Some("Guest"));
    let (_, _, answer) = fixture.pair_request();
    answer.send(false).unwrap();
    assert!(client.reply(1).unwrap_err().contains("didn't allow"));
    assert!(client.closed());
    assert_eq!(fixture.code_on_offer(), None);
    let saved = std::fs::read_to_string(fixture.dir.join("devices.json")).unwrap_or_default();
    assert!(!saved.contains("Guest"));
}

#[test]
fn a_wrong_key_gets_no_answer_and_leaves_the_code() {
    let fixture = Fixture::new("wrong-key", false);
    let code = fixture.code();
    let wrong = "0".repeat(32);
    assert!(matches!(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &wrong), Opened::Closed));
    // Not answered, so not used: the real phone can still pair.
    assert_eq!(fixture.code_on_offer(), Some(code));
}

#[test]
fn refuses_unknown_devices_no_pairing_and_other_protocols() {
    let fixture = Fixture::new("refusals", false);
    let auth = Auth::Device { device_id: "nobody".into() };
    let unknown = open(fixture.ws(WS_PATH, &[]).unwrap(), auth, &"1".repeat(64));
    assert_eq!(refused(unknown), RefusalReason::UnknownDevice);
    let none = open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &"2".repeat(32));
    assert_eq!(refused(none), RefusalReason::NoPairing);

    // An opening from a newer app.
    let header = br#"{"protocol":99,"auth":"pair"}"#;
    let mut frame = u16::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    frame.extend_from_slice(header);
    frame.extend_from_slice(&[0; 48]);
    let mut ws = fixture.ws(WS_PATH, &[]).unwrap();
    ws.send(Message::binary(frame)).unwrap();
    let Some(Message::Text(text)) = read(&mut ws) else { panic!("expected a refusal") };
    assert_eq!(secure::read_refusal(text.as_str()).unwrap().reason, RefusalReason::Protocol);
}

#[test]
fn nothing_before_the_hello_and_no_text_frames() {
    let mut fixture = Fixture::new("before", false);
    let (_, device, token) = pair(&mut fixture, "Phone");
    let auth = Auth::Device { device_id: device };
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth, &token));
    client.send(7, Request::Models { cwd: None });
    assert_eq!(client.reply(7).unwrap_err(), "Say hello first.");
    assert!(client.closed());

    // A text frame where the opening goes.
    let mut ws = fixture.ws(WS_PATH, &[]).unwrap();
    ws.send(Message::text("hello")).unwrap();
    assert!(read(&mut ws).is_none());
}

#[test]
fn passes_requests_on_and_answers_what_it_cant_read() {
    let mut fixture = Fixture::new("requests", false);
    let (mut client, _, _) = pair(&mut fixture, "Phone");
    let (conn, _, _, out) = fixture.connected();
    client.send(5, Request::Stop { thread: "t1".into() });
    match fixture.inbound() {
        Inbound::Request { conn: from, id: 5, request: Request::Stop { thread } } => {
            assert_eq!((from, thread.as_str()), (conn, "t1"));
        }
        _ => panic!("expected the request"),
    }
    out.reply(5, Ok(Response::Done));
    assert_eq!(client.reply(5).unwrap(), Response::Done);
    // One from a newer app reaches the main thread as unknown, to answer.
    client.send_raw(r#"{"id": 9, "request": "teleport"}"#);
    assert!(matches!(fixture.inbound(), Inbound::Request { id: 9, request: Request::Unknown, .. }));
    // One that isn't a request at all is answered here, by its id.
    client.send_raw(r#"{"id": 10, "request": 3}"#);
    assert!(client.reply(10).unwrap_err().contains("doesn't understand"));
    client.send(11, Request::Hello { protocol: PROTOCOL, mode: Mode::Full, device_name: None });
    assert!(client.reply(11).is_err());
    out.close();
    assert!(client.closed());
    assert!(matches!(fixture.inbound(), Inbound::Closed { conn: c } if c == conn));
}

#[test]
fn only_the_api_path_no_web_pages_and_the_macs_own_tailscale_user() {
    let fixture = Fixture::new("login", true);
    let status = |err: tungstenite::Error| match err {
        tungstenite::Error::Http(response) => response.status().as_u16(),
        other => panic!("expected an HTTP refusal, got {other}"),
    };
    let me = ("Tailscale-User-Login", "me@example.com");
    assert_eq!(status(fixture.ws("/other", &[me]).unwrap_err()), 404);
    assert_eq!(status(fixture.ws(WS_PATH, &[me, ("Origin", "null")]).unwrap_err()), 403);
    let web = ("Origin", "https://x.example");
    assert_eq!(status(fixture.ws(WS_PATH, &[me, web]).unwrap_err()), 403);
    // Tagged and shared devices come without the header.
    assert_eq!(status(fixture.ws(WS_PATH, &[]).unwrap_err()), 403);
    let them = ("Tailscale-User-Login", "them@example.com");
    assert_eq!(status(fixture.ws(WS_PATH, &[them]).unwrap_err()), 403);
    assert!(fixture.ws(WS_PATH, &[("Tailscale-User-Login", "Me@Example.com")]).is_ok());
    *fixture.shared.login.lock().unwrap() = None;
    assert_eq!(status(fixture.ws(WS_PATH, &[me]).unwrap_err()), 503);
}

#[test]
fn limits_connections_that_havent_proved_themselves() {
    let fixture = Fixture::new("limits", false);
    // Some that never say a word.
    let quiet: Vec<_> =
        (0..MAX_UNAUTHENTICATED).map(|_| fixture.ws(WS_PATH, &[]).unwrap()).collect();
    assert!(fixture.ws(WS_PATH, &[]).is_err(), "one more is turned away");
    drop(quiet);
    std::thread::sleep(Duration::from_millis(300));
    // Their places come back.
    let mut ws = fixture.ws(WS_PATH, &[]).unwrap();
    // More than an opening in one frame: hung up on.
    let _ = ws.send(Message::binary(vec![0u8; secure::MAX_OPENING + 1]));
    assert!(read(&mut ws).is_none());
    // More than a handshake's worth in small pieces: hung up on too.
    let mut ws = fixture.ws(WS_PATH, &[]).unwrap();
    for _ in 0..(HELLO_BUDGET / 100 + 1) {
        if ws.send(Message::Ping(vec![0u8; 100].into())).is_err() {
            break;
        }
    }
    assert!(read(&mut ws).is_none());
}

#[test]
fn decodes_encoded_logins() {
    assert_eq!(decode_header_word("me@example.com"), "me@example.com");
    assert_eq!(decode_header_word("=?utf-8?q?J=C3=B6rg_B?="), "Jörg B");
}

#[test]
fn the_socket_is_in_a_private_folder_and_goes_with_the_server() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut fixture = Fixture::new("socket", false);
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&fixture.socket) & 0o777, 0o600);
    let dir = fixture.socket.parent().unwrap().to_path_buf();
    assert_eq!(mode(&dir) & 0o777, 0o700);
    fixture.server.take().unwrap().stop();
    assert!(!fixture.socket.exists());
    // A stale socket left behind (a restart in place) is replaced, and a
    // folder others could enter is closed up first.
    drop(std::os::unix::net::UnixListener::bind(&fixture.socket).unwrap());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (tx, _rx) = unbounded();
    let server =
        Server::start(Listen::Unix(fixture.socket.clone()), false, fixture.shared.clone(), tx)
            .unwrap();
    assert_eq!(mode(&dir) & 0o777, 0o700);
    server.stop();
}

#[test]
fn a_busy_connection_is_pinged_and_stays() {
    let mut fixture = Fixture::new("busy", false);
    let (mut client, _, _) = pair(&mut fixture, "Phone");
    let (conn, _, _, out) = fixture.connected();
    // The Mac streams for well past the idle timeout; the phone only reads
    // (answering pings as it does), never sending a request.
    let gap = Duration::from_millis(20);
    let count = (IDLE_TIMEOUT * 3).as_millis() / gap.as_millis();
    let streaming = std::thread::spawn(move || {
        for _ in 0..count {
            let event = hal_remote_proto::Event::ThreadRemoved { thread: "t".into() };
            out.send(&ServerMessage::Event(event));
            std::thread::sleep(gap);
        }
        out
    });
    for _ in 0..count {
        assert!(client.recv().is_some(), "the connection dropped while busy");
    }
    let out = streaming.join().unwrap();
    assert!(!matches!(fixture.inbound.try_recv(), Ok(Inbound::Closed { conn: c }) if c == conn));
    out.hang_up_now();
    assert!(client.closed());
}

/// A pairing waiting for the user: the client and the request's answer.
fn asking(fixture: &mut Fixture, name: &str) -> (Client, mpsc::Sender<bool>) {
    let code = fixture.code();
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code));
    client.hello(Some(name));
    let (_, _, answer) = fixture.pair_request();
    (client, answer)
}

/// The prompt was withdrawn: a `PairDone` came, and a late Allow adds
/// nothing.
fn withdrawn(fixture: &mut Fixture, answer: &mpsc::Sender<bool>) {
    loop {
        if let Inbound::PairDone { .. } = fixture.inbound() {
            break;
        }
    }
    let _ = answer.send(true);
    std::thread::sleep(Duration::from_millis(100));
    let devices = fixture.shared.devices.lock();
    assert!(devices.as_ref().unwrap().list().next().is_none());
}

#[test]
fn a_phone_that_goes_while_asking_withdraws_its_pairing() {
    let mut fixture = Fixture::new("gone", false);
    // Dropped without a word.
    let (client, answer) = asking(&mut fixture, "Dropped");
    drop(client);
    withdrawn(&mut fixture, &answer);
    // Closed properly, as OkHttp's `close(1000)` does: a Close frame, the
    // socket still open.
    let (mut client, answer) = asking(&mut fixture, "Closed");
    client.ws.close(None).unwrap();
    let _ = client.ws.flush();
    withdrawn(&mut fixture, &answer);
}

#[test]
fn a_phone_that_pings_while_asking_still_pairs() {
    let mut fixture = Fixture::new("pings", false);
    let (mut client, answer) = asking(&mut fixture, "Pinging");
    for _ in 0..6 {
        client.ws.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
        std::thread::sleep(PAIR_POLL / 2);
    }
    assert!(!matches!(fixture.inbound.try_recv(), Ok(Inbound::PairDone { .. })));
    answer.send(true).unwrap();
    let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
    assert!(welcome.token.is_some());
}

#[test]
fn nothing_but_pings_while_asking() {
    let mut fixture = Fixture::new("eager", false);
    let (mut client, answer) = asking(&mut fixture, "Eager");
    client.send(2, Request::Models { cwd: None });
    withdrawn(&mut fixture, &answer);
    assert!(client.reply(1).is_err());
}

#[test]
fn stopping_leaves_a_newer_servers_socket_alone() {
    let mut fixture = Fixture::new("inode", false);
    let old = fixture.server.take().unwrap();
    // A quick off and on: the new socket is in place before the old server
    // gets round to stopping.
    std::fs::remove_file(&fixture.socket).unwrap();
    let newer = std::os::unix::net::UnixListener::bind(&fixture.socket).unwrap();
    old.stop();
    assert!(fixture.socket.exists());
    drop(newer);
}

#[test]
fn the_local_network_listener_pairs_without_tailscales_headers() {
    let mut fixture = Fixture::new("lan", true);
    // The Tailscale path refuses a connection without its login header...
    assert!(fixture.ws(WS_PATH, &[]).is_err());
    // ...the local-network one has none to check, but still no web pages.
    let (lan, addr) = fixture.lan();
    let status = |err: tungstenite::Error| match err {
        tungstenite::Error::Http(response) => response.status().as_u16(),
        other => panic!("expected an HTTP refusal, got {other}"),
    };
    assert_eq!(status(fixture.ws_lan(addr, &[("Origin", "null")]).unwrap_err()), 403);
    *fixture.shared.paths.lock().unwrap() = Paths {
        mac_id: "0123456789abcdef".into(),
        tailnet: Some("mac.tail1.ts.net:47443".into()),
        lan_port: Some(addr.port()),
    };
    let tasks = PluginName { id: "halicarnassus.tasks".into(), name: "Tasks".into() };
    *fixture.shared.plugins.lock().unwrap() = vec![tasks.clone()];
    let code = fixture.code();
    let mut client = opened(open(fixture.ws_lan(addr, &[]).unwrap(), Auth::Pair, &code));
    client.hello(Some("Pixel"));
    let (_, _, answer) = fixture.pair_request();
    answer.send(true).unwrap();
    let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
    assert!(welcome.token.is_some());
    // The Welcome says how to reach this Mac from now on.
    assert_eq!(welcome.mac_id, "0123456789abcdef");
    assert_eq!(welcome.tailnet.as_deref(), Some("mac.tail1.ts.net:47443"));
    assert_eq!(welcome.lan_port, Some(addr.port()));
    // And names the plugins, for the phone's `hal call` rows.
    assert_eq!(welcome.plugins, [tasks]);
    lan.stop();
}

#[test]
fn strangers_on_the_local_network_cant_lock_out_tailscale() {
    let fixture = Fixture::new("lan-limits", false);
    let (lan, addr) = fixture.lan();
    // Quiet connections on the local network use up its places...
    let quiet: Vec<_> =
        (0..MAX_UNAUTHENTICATED).map(|_| fixture.ws_lan(addr, &[]).unwrap()).collect();
    assert!(fixture.ws_lan(addr, &[]).is_err());
    // ...but not the Tailscale path's.
    let tailnet: Vec<_> =
        (0..MAX_UNAUTHENTICATED).map(|_| fixture.ws(WS_PATH, &[]).unwrap()).collect();
    assert!(fixture.ws(WS_PATH, &[]).is_err(), "each path has its own places");
    // The total is the Mac's, whichever path they come by.
    assert_eq!(fixture.shared.open.load(Ordering::SeqCst), 2 * MAX_UNAUTHENTICATED);
    drop((quiet, tailnet));
    lan.stop();
}

#[test]
fn only_private_network_peers_use_the_local_network() {
    let ok = |ip: &str, loopback: bool| lan_peer_ok(ip.parse().unwrap(), loopback);
    for ip in ["192.168.1.5", "10.1.2.3", "172.20.0.9", "fd12::5", "fe80::1", "::ffff:192.168.1.5"]
    {
        assert!(ok(ip, false), "{ip}");
    }
    let outside = [
        // Tailscale (its CGNAT range and its unique-local one), the
        // internet, the IPv4-mapped form of a public address.
        "100.101.102.103",
        "fd7a:115c:a1e0::1",
        "203.0.113.9",
        "2001:db8::1",
        "::ffff:203.0.113.9",
    ];
    for ip in outside {
        assert!(!ok(ip, false), "{ip}");
    }
    // Loopback only when the listener is on loopback.
    assert!(!ok("127.0.0.1", false) && !ok("::1", false));
    assert!(ok("127.0.0.1", true) && ok("::ffff:127.0.0.1", true));
}

#[test]
fn a_stopped_local_network_listener_lets_go_of_its_port() {
    let fixture = Fixture::new("lan-stop", false);
    let (lan, addr) = fixture.lan();
    assert!(fixture.ws_lan(addr, &[]).is_ok());
    // Joined: the port is free once `stop` returns, so it starts again on
    // the same port at once (off and on), no waiting. (Not "nothing answers
    // there": a test running alongside may take the port meanwhile.)
    lan.stop();
    let (tx, _rx) = unbounded();
    let again = Server::start(Listen::Lan(addr), false, fixture.shared.clone(), tx)
        .expect("the port is free right after stop");
    assert!(fixture.ws_lan(addr, &[]).is_ok());
    again.stop();
}

#[test]
fn stopping_returns_even_with_the_wake_pipe_held_open_elsewhere() {
    use std::os::fd::AsRawFd as _;
    let fixture = Fixture::new("held", false);
    let (lan, _) = fixture.lan();
    // As a process spawned at the wrong moment would: another copy of the
    // write end, so closing ours alone wouldn't hang the pipe up.
    let fd = lan.wake.as_ref().unwrap().as_raw_fd();
    // SAFETY: duplicates a descriptor we own; the copy is closed below.
    let copy = unsafe { libc::dup(fd) };
    assert!(copy >= 0);
    let (done_tx, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        lan.stop();
        let _ = done_tx.send(());
    });
    let stopped = done.recv_timeout(Duration::from_secs(5)).is_ok();
    // SAFETY: the copy made above, closed once.
    unsafe { libc::close(copy) };
    assert!(stopped, "stop hung on a wake pipe held open elsewhere");
}
