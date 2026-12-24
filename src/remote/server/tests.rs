//! The server over a real socket, with a tungstenite client speaking the
//! Noise channel: the handshake, pairing with the user's answer, refusals,
//! the limits before a connection proves itself, and what reaches the main
//! thread.

#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::{path::PathBuf, time::Duration};

use std::net::{SocketAddr, TcpStream};

use futures::channel::mpsc::{TryRecvError, UnboundedReceiver, unbounded};
use hal_remote_proto::{
    ClientMessage, Mode, PROTOCOL, ReplyResult, Request, Response, ServerMessage,
    secure::{self, Auth, Channel, ClientHandshake, Refusal, RefusalReason},
};
use tungstenite::{Message, WebSocket, client::IntoClientRequest as _, http::HeaderValue};

use super::*;

/// The Tailscale path's listener: its socket (Unix), or a localhost port
/// without a prefix on Windows, where Tailscale can't use a socket.
struct Fixture {
    dir: PathBuf,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(windows)]
    port: u16,
    shared: Arc<Shared>,
    server: Option<Server>,
    inbound: UnboundedReceiver<Inbound>,
    tx: futures::channel::mpsc::UnboundedSender<Inbound>,
    /// What a connection's own look at Tailscale finds ([`Recheck`]), and
    /// how many times one looked.
    tailscale: Arc<Mutex<(Result<String, String>, usize)>>,
}

impl Fixture {
    fn new(name: &str, check_login: bool) -> Self {
        // A folder no earlier run used: one left by a process that had the
        // same id could hold anything.
        let dir =
            std::env::temp_dir().join(format!("hal-remote-{name}-{}", devices::random_hex(4)));
        std::fs::create_dir(&dir).unwrap();
        let shared = Arc::new(Shared {
            devices: devices::Store::new(dir.join("devices.json")),
            login: Mutex::new(Login {
                user: Some("me@example.com".into()),
                checked: Some(Instant::now()),
            }),
            rechecking: Mutex::new(()),
            offer: Mutex::new(None),
            paths: Mutex::new(Paths { mac_id: "0123456789abcdef".into(), ..Paths::default() }),
            plugins: Mutex::default(),
            catalog: Mutex::default(),
            computer_catalog: Mutex::default(),
            open: Arc::default(),
            unauthenticated_tailnet: Arc::default(),
            unauthenticated_lan: Arc::default(),
        });
        let (tx, inbound) = unbounded();
        let tailscale = Arc::new(Mutex::new((Ok("me@example.com".to_owned()), 0)));
        let recheck = check_login.then(|| recheck(&tailscale));
        #[cfg(unix)]
        let socket = dir.join("sock").join("r.sock");
        #[cfg(unix)]
        let listen = Listen::Unix(socket.clone());
        #[cfg(windows)]
        let listen = Listen::Tcp { port: 0, prefix: None };
        let server = Server::start(listen, recheck, shared.clone(), tx.clone()).unwrap();
        #[cfg(windows)]
        let Listen::Tcp { port, .. } = *server.listen() else { unreachable!() };
        Fixture {
            dir,
            #[cfg(unix)]
            socket,
            #[cfg(windows)]
            port,
            shared,
            server: Some(server),
            inbound,
            tx,
            tailscale,
        }
    }

    /// A connection on the Tailscale path, once the server has a place for
    /// it: one a test dropped gives its place back only when its thread
    /// notices, which can be after the next connection comes.
    fn ws(&self, path: &str, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
        room(&self.shared.unauthenticated_tailnet);
        self.ws_now(path, headers)
    }

    /// A connection on the Tailscale path, now, whether there's a place for
    /// it or not.
    fn ws_now(&self, path: &str, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
        #[cfg(unix)]
        let (stream, wrap) = (UnixStream::connect(&self.socket), Stream::Unix);
        #[cfg(windows)]
        let (stream, wrap) = (TcpStream::connect(("127.0.0.1", self.port)), Stream::Tcp);
        let stream = stream.map_err(tungstenite::Error::Io)?;
        // Fails (EINVAL) if the server hung up already: a refusal too.
        stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(tungstenite::Error::Io)?;
        upgrade(wrap(stream), path, headers)
    }

    /// A local-network listener beside the Tailscale one, on loopback:
    /// (it, its address). Asked for the login check, which it never does.
    fn lan(&self) -> (Server, SocketAddr) {
        // The free port found may be taken by another test before the
        // server binds it: try a few. (Any error is retried: a real one
        // still fails, five tries later.)
        let mut tries = 0;
        loop {
            let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
            let recheck = Some(recheck(&self.tailscale));
            match Server::start(Listen::Lan(addr), recheck, self.shared.clone(), self.tx.clone()) {
                Ok(server) => return (server, addr),
                Err(_) if tries < 5 => tries += 1,
                Err(err) => panic!("{err}"),
            }
        }
    }

    /// A connection on the local network, once there's a place for it.
    fn ws_lan(&self, addr: SocketAddr, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
        room(&self.shared.unauthenticated_lan);
        ws_lan_now(addr, headers)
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

/// A connection on the local network, now, whether there's a place for it
/// or not.
fn ws_lan_now(addr: SocketAddr, headers: &[(&str, &str)]) -> tungstenite::Result<Socket> {
    let stream = TcpStream::connect(addr).map_err(tungstenite::Error::Io)?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(tungstenite::Error::Io)?;
    upgrade(Stream::Tcp(stream), WS_PATH, headers)
}

/// How long a test waits for something the server does on its own threads.
const WAIT: Duration = Duration::from_secs(10);

/// Wait (for [`WAIT`] at most) until `cond` holds.
fn wait_until(what: &str, cond: impl FnMut() -> bool) {
    wait_within(what, WAIT, cond);
}

/// Wait (for `limit` at most) until `cond` holds.
fn wait_within(what: &str, limit: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !cond() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Wait until a place is free among `taken`, the connections that haven't
/// proved themselves yet.
fn room(taken: &AtomicUsize) {
    wait_until("a free place", || taken.load(Ordering::SeqCst) < MAX_UNAUTHENTICATED);
}

/// A look at Tailscale that finds what `found` says, counting the looks.
fn recheck(found: &Arc<Mutex<(Result<String, String>, usize)>>) -> Recheck {
    let found = found.clone();
    Arc::new(move || {
        let mut found = found.lock().unwrap();
        found.1 += 1;
        found.0.clone()
    })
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
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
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
#[expect(clippy::large_enum_variant, reason = "a test's short-lived result, made once per opening")]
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
        self.send(
            1,
            Request::Hello {
                protocol: PROTOCOL,
                mode: Mode::Full,
                device_name,
                features: Vec::new(),
            },
        );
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

/// An app from before features gets a welcome that grants none, and its
/// connection none; one that asks gets what this Mac knows of it, for its
/// connection alone.
#[test]
fn features_are_granted_per_connection_as_asked() {
    let mut fixture = Fixture::new("features", false);
    let (_, device, token) = pair(&mut fixture, "Pixel 9");
    fixture.connected();
    let connect = |fixture: &mut Fixture, features: Vec<Feature>| {
        let auth = Auth::Device { device_id: device.clone() };
        let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth, &token));
        let hello =
            Request::Hello { protocol: PROTOCOL, mode: Mode::Full, device_name: None, features };
        client.send(1, hello);
        let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
        let granted = loop {
            if let Inbound::Connected { features, .. } = fixture.inbound() {
                break features;
            }
        };
        (client, welcome, granted)
    };
    // The old phone: nothing asked, nothing granted, and no `features` on
    // the wire either way.
    let (_old, welcome, granted) = connect(&mut fixture, Vec::new());
    assert!(welcome.features.is_empty() && granted.is_empty());
    assert!(serde_json::to_value(&welcome).unwrap().get("features").is_none());
    // A new client, asking for one feature this Mac knows and one it doesn't.
    let asked = vec![Feature::SeenApart, Feature::Unknown, Feature::RichItems];
    let (_new, welcome, granted) = connect(&mut fixture, asked);
    assert_eq!(welcome.features, [Feature::RichItems, Feature::SeenApart]);
    assert_eq!(granted, welcome.features);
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
        Inbound::Request { conn: from, id: 5, request: Request::Stop { thread }, permit } => {
            assert_eq!((from, thread.as_str()), (conn, "t1"));
            out.reply(5, Ok(Response::Done), Some(permit));
        }
        _ => panic!("expected the request"),
    }
    assert_eq!(client.reply(5).unwrap(), Response::Done);
    // One from a newer app reaches the main thread as unknown, to answer.
    client.send_raw(r#"{"id": 9, "request": "teleport"}"#);
    assert!(matches!(fixture.inbound(), Inbound::Request { id: 9, request: Request::Unknown, .. }));
    // One that isn't a request at all is answered here, by its id.
    client.send_raw(r#"{"id": 10, "request": 3}"#);
    assert!(client.reply(10).unwrap_err().contains("doesn't understand"));
    client.send(
        11,
        Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Full,
            device_name: None,
            features: Vec::new(),
        },
    );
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
    fixture.shared.login.lock().unwrap().user = None;
    assert_eq!(status(fixture.ws(WS_PATH, &[me]).unwrap_err()), 503);
}

#[test]
fn limits_connections_that_havent_proved_themselves() {
    let fixture = Fixture::new("limits", false);
    // Some that never say a word.
    let quiet: Vec<_> =
        (0..MAX_UNAUTHENTICATED).map(|_| fixture.ws(WS_PATH, &[]).unwrap()).collect();
    assert!(fixture.ws_now(WS_PATH, &[]).is_err(), "one more is turned away");
    drop(quiet);
    // Their places come back, quickly.
    let taken = &fixture.shared.unauthenticated_tailnet;
    wait_within("the places back", Duration::from_secs(2), || taken.load(Ordering::SeqCst) == 0);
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

#[cfg(unix)]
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
    // A datagram socket: still a socket file, but a stream connect to it
    // always fails, even while a child another test forked holds a copy of
    // its descriptor (a listener's copy would answer).
    drop(std::os::unix::net::UnixDatagram::bind(&fixture.socket).unwrap());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (tx, _rx) = unbounded();
    let server =
        Server::start(Listen::Unix(fixture.socket.clone()), None, fixture.shared.clone(), tx)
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

#[cfg(unix)]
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
    fixture.shared.plugins.lock().unwrap().value = vec![tasks.clone()];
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
    assert!(ws_lan_now(addr, &[]).is_err());
    // ...but not the Tailscale path's.
    let tailnet: Vec<_> =
        (0..MAX_UNAUTHENTICATED).map(|_| fixture.ws(WS_PATH, &[]).unwrap()).collect();
    assert!(fixture.ws_now(WS_PATH, &[]).is_err(), "each path has its own places");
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
    // A port below the ephemeral range (macOS 49152+, Linux 32768+), so no
    // port-0 bind or outgoing connection can take it between `stop` and the
    // restart. (`lan()`'s port 0 pick could, and did.)
    let (lan, addr) = (20_000..30_000)
        .find_map(|port| {
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            Server::start(Listen::Lan(addr), None, fixture.shared.clone(), fixture.tx.clone())
                .ok()
                .map(|lan| (lan, addr))
        })
        .expect("a free port below the ephemeral range");
    assert!(fixture.ws_lan(addr, &[]).is_ok());
    // Joined: the listener is closed once `stop` returns, so it starts again
    // on the same port (off and on). The bind is retried briefly, on "in
    // use" only: a child another test forks in this process can hold a copy
    // of the old listener's descriptor until it execs, and another process's
    // copy of this test may hold the port for a moment.
    lan.stop();
    let (tx, _rx) = unbounded();
    let deadline = Instant::now() + Duration::from_secs(2);
    let again = loop {
        match Server::start(Listen::Lan(addr), None, fixture.shared.clone(), tx.clone()) {
            Ok(again) => break again,
            Err(err) if in_use(&err) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("the port should be free after stop: {err}"),
        }
    };
    assert!(fixture.ws_lan(addr, &[]).is_ok());
    again.stop();
}

#[cfg(unix)]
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

#[test]
fn a_stale_tailscale_check_is_redone_before_letting_anyone_in() {
    let mut fixture = Fixture::new("recheck", true);
    let me = ("Tailscale-User-Login", "me@example.com");
    let status = |err: tungstenite::Error| match err {
        tungstenite::Error::Http(response) => response.status().as_u16(),
        other => panic!("expected an HTTP refusal, got {other}"),
    };
    // Fresh: no look needed.
    assert!(fixture.ws(WS_PATH, &[me]).is_ok());
    assert_eq!(fixture.tailscale.lock().unwrap().1, 0);
    // Stale, and still in order: looked at once, then fresh again.
    fixture.shared.login.lock().unwrap().checked = None;
    assert!(fixture.ws(WS_PATH, &[me]).is_ok());
    assert!(fixture.ws(WS_PATH, &[me]).is_ok());
    assert_eq!(fixture.tailscale.lock().unwrap().1, 1);
    // Stale, and Funnel went on (or the entry went, or Tailscale stopped):
    // refused, no one gets in until a look finds it in order, and the main
    // thread hears, to hang up on the Tailscale path's phones.
    fixture.tailscale.lock().unwrap().0 = Err("Funnel makes it public".into());
    fixture.shared.login.lock().unwrap().checked = None;
    assert_eq!(status(fixture.ws(WS_PATH, &[me]).unwrap_err()), 503);
    assert!(matches!(fixture.inbound(), Inbound::TailnetChanged { why } if why.contains("Funnel")));
    assert_eq!(fixture.shared.login.lock().unwrap().user, None);
    assert_eq!(status(fixture.ws(WS_PATH, &[me]).unwrap_err()), 503);
    // A failure holds only a few seconds: after that, a new connection
    // looks again (Tailscale may just have been starting).
    let looks = fixture.tailscale.lock().unwrap().1;
    fixture.tailscale.lock().unwrap().0 = Ok("me@example.com".into());
    fixture.shared.login.lock().unwrap().checked =
        Instant::now().checked_sub(FAILURE_FRESH + Duration::from_millis(100));
    assert!(fixture.ws(WS_PATH, &[me]).is_ok());
    assert_eq!(fixture.tailscale.lock().unwrap().1, looks + 1);
    // Signed in as someone else now: the connection that found out is
    // refused, and the main thread hears (to hang up on the phones of the
    // last login); the new login is the Mac's from then on.
    *fixture.shared.login.lock().unwrap() =
        Login { user: Some("me@example.com".into()), checked: None };
    fixture.tailscale.lock().unwrap().0 = Ok("them@example.com".into());
    let them = ("Tailscale-User-Login", "them@example.com");
    assert_eq!(status(fixture.ws(WS_PATH, &[them]).unwrap_err()), 503);
    assert!(
        matches!(fixture.inbound(), Inbound::TailnetChanged { why } if why.contains("another user"))
    );
}

#[test]
fn a_connection_says_which_listener_and_login_let_it_in() {
    let mut fixture = Fixture::new("route", true);
    let generation = fixture.server.as_ref().unwrap().generation();
    let code = fixture.code();
    let ws = fixture.ws(WS_PATH, &[("Tailscale-User-Login", "Me@Example.com")]).unwrap();
    let mut client = opened(open(ws, Auth::Pair, &code));
    client.hello(Some("Pixel"));
    let route = loop {
        if let Inbound::PairRequest { route, answer, .. } = fixture.inbound() {
            answer.send(true).unwrap();
            break route;
        }
    };
    // The Mac's login as the main thread compares it, not the header's case.
    let expected =
        Route { via: Via::Tailnet, listener: generation, login: Some("me@example.com".into()) };
    assert_eq!(route, expected);
    assert!(client.reply(1).is_ok());
    let connected = loop {
        if let Inbound::Connected { route, .. } = fixture.inbound() {
            break route;
        }
    };
    assert_eq!(connected, expected);
    // Each listener is a new one, on either path.
    let (lan, _) = fixture.lan();
    assert_ne!(lan.generation(), generation);
    lan.stop();
}

#[test]
fn a_phone_cant_have_more_than_so_many_requests_under_way() {
    let mut fixture = Fixture::new("in-flight", false);
    let (mut client, _, _) = pair(&mut fixture, "Phone");
    let (_, _, _, out) = fixture.connected();
    let extra = 5;
    for id in 0..(MAX_IN_FLIGHT + extra) as u64 {
        client.send(id, Request::Stop { thread: "t".into() });
    }
    // Only so many reach the main thread while none is answered: the rest
    // wait unread (TCP slows the phone down), none dropped.
    let mut waiting = Vec::new();
    for _ in 0..MAX_IN_FLIGHT {
        let Inbound::Request { id, permit, .. } = fixture.inbound() else { panic!("a request") };
        waiting.push((id, permit));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(fixture.inbound.try_recv().is_err(), "past the limit, nothing more is read");
    // Each reply written makes room for one more, in order.
    let first: Vec<_> = waiting.drain(..extra).collect();
    for (id, permit) in first {
        out.reply(id, Ok(Response::Done), Some(permit));
        assert_eq!(client.reply(id).unwrap(), Response::Done);
        let Inbound::Request { id, permit, .. } = fixture.inbound() else { panic!("a request") };
        waiting.push((id, permit));
    }
    let mut ids: Vec<u64> = waiting.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    assert_eq!(ids, (extra as u64..(MAX_IN_FLIGHT + extra) as u64).collect::<Vec<_>>());
    // Permits dropped without a reply (the main thread gave up on them)
    // make room too: the next request gets through.
    drop(waiting);
    client.send(99, Request::Stop { thread: "t".into() });
    assert!(matches!(fixture.inbound(), Inbound::Request { id: 99, .. }));
}

#[test]
fn requests_under_way_are_counted_in_bytes_too() {
    /// Whether `f` finishes within a moment, on a thread of its own: (its
    /// answer, once it does).
    fn waits<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> std::sync::mpsc::Receiver<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx
    }
    let budget = Arc::new(Budget::default());
    // The place is taken before the message is read; its size counted
    // after. One past the limit (a message read in full) is as far as it
    // goes: the reader waits before reading another.
    let big = budget.acquire().unwrap();
    big.charge(MAX_IN_FLIGHT_BYTES + 1);
    let reader = budget.clone();
    let next = waits(move || reader.acquire().is_some());
    assert!(next.recv_timeout(Duration::from_millis(200)).is_err(), "the reader waits");
    drop(big);
    assert!(next.recv_timeout(Duration::from_secs(2)).unwrap());
    // Room for a reply is reserved before it's made: with others' bytes
    // filling the budget, it waits for them...
    let others = budget.acquire().unwrap();
    others.charge(MAX_IN_FLIGHT_BYTES - 10);
    let image = budget.acquire().unwrap();
    let reserving = image.clone();
    let reserved = waits(move || reserving.reserve(100));
    assert!(reserved.recv_timeout(Duration::from_millis(200)).is_err(), "waits for room");
    drop(others);
    assert_eq!(reserved.recv_timeout(Duration::from_secs(2)).unwrap(), Ok(()));
    // ...and alone it always has room, however big.
    let alone = image.clone();
    assert_eq!(waits(move || alone.reserve(4 * MAX_IN_FLIGHT_BYTES)).recv().unwrap(), Ok(()));
    // The reply then counts only what wasn't reserved for it.
    image.charge_reply(100 + 4 * MAX_IN_FLIGHT_BYTES + 7);
    assert_eq!(*image.bytes(), (100 + 4 * MAX_IN_FLIGHT_BYTES + 7, 0));
    // Closing stops a waiting reader (over the limit now: it waits), and a
    // waiting reply.
    let reader = budget.clone();
    let next = waits(move || reader.acquire().is_some());
    assert!(next.recv_timeout(Duration::from_millis(200)).is_err(), "the reader waits");
    budget.close();
    assert!(!next.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(image.reserve(1).unwrap_err().contains("closing"));
    assert!(budget.acquire().is_none());
    // Everything given back once the last copy goes.
    drop(image);
    let used = budget.used();
    assert_eq!((used.requests, used.bytes), (0, 0));
}

#[test]
fn a_phone_that_stops_reading_is_dropped_past_so_many_bytes() {
    let (out, _rx, hung_up) = Outbox::detached();
    // One bigger than the limit goes, alone...
    assert!(out.push(Out::Raw(vec![0; OUTBOX_BYTES + 1])));
    assert!(!hung_up.load(Ordering::SeqCst));
    // ...but nothing more while it waits: the connection fell behind.
    assert!(!out.push(Out::Raw(vec![0; 1])));
    assert!(hung_up.load(Ordering::SeqCst));
    // What's queued is counted while it waits, and only then.
    let (out, rx, hung_up) = Outbox::detached();
    assert!(out.push(Out::Raw(vec![0; OUTBOX_BYTES / 2])));
    assert!(out.push(Out::Raw(vec![0; OUTBOX_BYTES / 2])));
    assert_eq!(out.queued.load(Ordering::SeqCst), OUTBOX_BYTES);
    assert!(!out.push(Out::Raw(vec![0; 1])));
    assert!(hung_up.load(Ordering::SeqCst));
    drop(rx);
}

#[test]
fn big_replies_waiting_pause_the_reader_rather_than_drop_the_phone() {
    // Four big images asked for at once, over a slow link: more than the
    // outbox's byte limit waits to be written.
    let (out, rx, hung_up) = Outbox::detached();
    let budget = Arc::new(Budget::default());
    let image = "A".repeat(20 << 20);
    // The requests (small) are all in before any reply.
    let permits: Vec<Permit> = (0..4).map(|_| budget.acquire().unwrap()).collect();
    for (id, permit) in (0..).zip(permits) {
        let response = Response::Image {
            media_type: "image/png".into(),
            data_base64: image.clone(),
            scale: None,
        };
        out.reply(id, Ok(response), Some(permit));
    }
    // The phone isn't dropped: replies count against their requests' places,
    // not the outbox's bytes...
    assert!(!hung_up.load(Ordering::SeqCst));
    assert_eq!(out.queued.load(Ordering::SeqCst), 0);
    // ...so the reader takes no new request while they wait.
    let (tx, taken) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(budget.acquire().is_some());
    });
    assert!(taken.recv_timeout(Duration::from_millis(200)).is_err(), "the reader waits");
    // The writer gets through them (each permit goes with its reply).
    for _ in 0..4 {
        assert!(rx.recv().unwrap().is_message());
    }
    assert!(taken.recv_timeout(Duration::from_secs(2)).unwrap(), "room again");
    // Events still count against the outbox's bytes.
    assert!(out.push(Out::Raw(vec![0; OUTBOX_BYTES])));
    assert_eq!(out.queued.load(Ordering::SeqCst), OUTBOX_BYTES);
}

#[test]
fn a_failed_check_holds_only_a_few_seconds() {
    let ago = |d: Duration| Instant::now().checked_sub(d);
    let failed = |checked| Login { user: None, checked };
    assert!(failed(Some(Instant::now())).fresh());
    assert!(!failed(ago(FAILURE_FRESH + Duration::from_millis(10))).fresh());
    let good = |checked| Login { user: Some("me@example.com".into()), checked };
    assert!(good(ago(FAILURE_FRESH + Duration::from_millis(10))).fresh());
    assert!(!good(ago(LOGIN_FRESH)).fresh());
    assert!(!good(None).fresh());
}

#[test]
fn a_phone_that_never_reads_is_dropped_and_frees_its_reader() {
    let mut fixture = Fixture::new("never-reads", false);
    let (mut client, _, _) = pair(&mut fixture, "Phone");
    let (conn, _, _, out) = fixture.connected();
    // It asks far more than may be under way, and never reads a reply: so
    // the reader always has more to read, and waits for a place, not for
    // the phone (no idle timeout can end it). On a thread of its own, as
    // its writes block once the Mac stops reading; kept open till the end.
    let (done, finish) = std::sync::mpsc::channel::<()>();
    // Its own writes give up too, once the Mac stops reading for good.
    match client.ws.get_ref() {
        #[cfg(unix)]
        Stream::Unix(socket) => socket.set_write_timeout(Some(Duration::from_secs(1))).unwrap(),
        Stream::Tcp(socket) => socket.set_write_timeout(Some(Duration::from_secs(1))).unwrap(),
    }
    let phone = std::thread::spawn(move || {
        for id in 0..256 {
            let Ok(frames) = client
                .channel
                .seal_json(&ClientMessage { id, request: Request::Stop { thread: "t".into() } })
            else {
                break;
            };
            if frames.into_iter().any(|frame| client.ws.send(Message::binary(frame)).is_err()) {
                break;
            }
        }
        let _ = finish.recv();
    });
    // Each request that gets through is answered with more than the socket
    // holds, till the writer blocks for good on one.
    let image = "A".repeat(4 << 20);
    let started = Instant::now();
    loop {
        match fixture.inbound() {
            Inbound::Request { id, permit, .. } => {
                let response = Response::Image {
                    media_type: "image/png".into(),
                    data_base64: image.clone(),
                    scale: None,
                };
                out.reply(id, Ok(response), Some(permit));
            }
            // Past the write deadline the writer gives up and hangs up, and
            // the reader stops waiting: the main thread hears it went.
            Inbound::Closed { conn: closed } if closed == conn => break,
            _ => {}
        }
    }
    assert!(started.elapsed() >= WRITE_TIMEOUT, "not before the deadline");
    // Its place on the Mac is given back too.
    wait_until("its place back", || fixture.shared.open.load(Ordering::SeqCst) == 0);
    drop((done, out));
    phone.join().unwrap();
}

#[test]
fn many_big_image_replies_at_once_all_get_through() {
    // Sixteen requests under way, as many as may be: one reply already
    // queued, leaving little room, and fifteen big images each waiting for
    // room before it's made. As the writer gets through them, each next
    // one fits: none waits for good.
    let budget = Arc::new(Budget::default());
    let queued = budget.acquire().unwrap();
    queued.charge_reply(MAX_IN_FLIGHT_BYTES - 1024);
    #[expect(
        clippy::needless_collect,
        reason = "every permit is taken before the assert below, not as the threads start"
    )]
    let images: Vec<Permit> = (1..MAX_IN_FLIGHT).map(|_| budget.acquire().unwrap()).collect();
    assert_eq!(budget.used().requests, MAX_IN_FLIGHT);
    // The writer: a moment per reply, then it's given back.
    let (write, to_write) = std::sync::mpsc::channel::<Permit>();
    let writer = std::thread::spawn(move || {
        for reply in to_write {
            std::thread::sleep(Duration::from_millis(5));
            drop(reply);
        }
    });
    write.send(queued).unwrap();
    let image = 20 << 20;
    let makers: Vec<_> = images
        .into_iter()
        .map(|permit| {
            let write = write.clone();
            std::thread::spawn(move || {
                permit.reserve(image).unwrap();
                permit.charge_reply(image);
                write.send(permit).unwrap();
            })
        })
        .collect();
    drop(write);
    for maker in makers {
        wait_until("an image reply (one waiting for good?)", || maker.is_finished());
        maker.join().unwrap();
    }
    writer.join().unwrap();
    let used = budget.used();
    assert_eq!((used.requests, used.bytes, used.waiting.len()), (0, 0, 0));
}

#[test]
fn the_oldest_reply_waiting_goes_first() {
    let budget = Arc::new(Budget::default());
    let queued = budget.acquire().unwrap();
    queued.charge_reply(MAX_IN_FLIGHT_BYTES - 10);
    let (tx, went) = std::sync::mpsc::channel();
    let wait_for = |name: &'static str, bytes: usize| {
        let permit = budget.acquire().unwrap();
        let tx = tx.clone();
        std::thread::spawn(move || {
            permit.reserve(bytes).unwrap();
            let _ = tx.send(name);
            permit
        })
    };
    // A big one waits for room (and once it has it, leaves none for the
    // small one, so the order shows: both fitting at once would race)...
    let big = wait_for("big", MAX_IN_FLIGHT_BYTES - 3);
    wait_until("the big one waiting", || budget.used().waiting.len() == 1);
    // ...and a small one that would fit now waits behind it.
    let small = wait_for("small", 5);
    wait_until("the small one waiting", || budget.used().waiting.len() == 2);
    assert!(went.try_recv().is_err(), "neither goes yet");
    // The queued reply is written: the oldest goes first...
    drop(queued);
    assert_eq!(went.recv_timeout(Duration::from_secs(10)).unwrap(), "big");
    assert!(went.recv_timeout(Duration::from_millis(100)).is_err(), "no room for the small one");
    // ...then the next, once the big one is written.
    drop(big.join().unwrap());
    assert_eq!(went.recv_timeout(Duration::from_secs(10)).unwrap(), "small");
    drop(small.join().unwrap());
    assert_eq!(budget.used().bytes, 0);
}

#[test]
fn notifications_connections_use_slower_keepalives_and_reset_ping_on_client_pings() {
    let mut fixture = Fixture::new("notif-keepalive", false);
    let (full_client, device, token) = pair(&mut fixture, "Phone");
    let (_, _, _, full_out) = fixture.connected();
    full_out.hang_up_now();
    drop(full_client);

    let ws = fixture.ws(WS_PATH, &[]).unwrap();
    let mut client = opened(open(ws, Auth::Device { device_id: device }, &token));
    client.send(
        1,
        Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Notifications,
            device_name: None,
            features: Vec::new(),
        },
    );
    assert!(matches!(client.reply(1), Ok(Response::Welcome(_))));
    let (conn, _, mode, out) = loop {
        if let Inbound::Connected { conn, device, mode, out, .. } = fixture.inbound() {
            break (conn, device, mode, out);
        }
    };
    assert_eq!(mode, Mode::Notifications);

    // 1. Pinging faster than NOTIFICATIONS_PING_EVERY (1 s) but slower than
    //    PING_EVERY (500 ms) keeps the Mac from sending unsolicited Pings,
    //    proving Out::Authenticated switched mode and Out::Raw reset the timer.
    //    A Ping the Mac sends anyway must come a whole NOTIFICATIONS_PING_EVERY
    //    after its timer last reset (a sleep that ran long under load), never
    //    sooner. `reset`: when the timer reset at the earliest. The first Pong
    //    comes after the switch (the outbox keeps order), so a Ping before it
    //    may still be the full mode's.
    let step = (PING_EVERY + NOTIFICATIONS_PING_EVERY) / 2;
    let mut reset: Option<Instant> = None;
    for round in 0..5 {
        if round > 0 {
            std::thread::sleep(step);
        }
        let sent = Instant::now();
        client.ws.send(Message::Ping(Default::default())).unwrap();
        loop {
            match client.ws.read().unwrap() {
                Message::Pong(_) => break,
                Message::Ping(_) => {
                    if let Some(at) = &mut reset {
                        let quiet = at.elapsed();
                        assert!(
                            quiet >= NOTIFICATIONS_PING_EVERY,
                            "an unsolicited Ping {quiet:?} after the last reset"
                        );
                        *at += NOTIFICATIONS_PING_EVERY;
                    }
                }
                frame => panic!("expected a Pong, got {frame:?}"),
            }
        }
        reset = Some(sent);
    }

    // 2. Stay completely silent past IDLE_TIMEOUT (2 s) but under
    //    NOTIFICATIONS_IDLE_TIMEOUT (6 s): the Mac sends a Ping after
    //    NOTIFICATIONS_PING_EVERY (1 s) and does NOT drop at IDLE_TIMEOUT.
    std::thread::sleep(IDLE_TIMEOUT + Duration::from_millis(150));
    let event = hal_remote_proto::Event::WithdrawNotify { thread: "t1".into() };
    out.send(&ServerMessage::Event(event.clone()));
    assert_eq!(client.recv(), Some(ServerMessage::Event(event)));
    assert!(!matches!(fixture.inbound.try_recv(), Ok(Inbound::Closed { conn: c }) if c == conn));

    out.hang_up_now();
    assert!(client.closed());
}

#[test]
fn full_connections_reset_ping_timer_on_client_pings() {
    let mut fixture = Fixture::new("full-keepalive", false);
    let (mut client, _, _) = pair(&mut fixture, "Phone");
    let (_, _, mode, out) = fixture.connected();
    assert_eq!(mode, Mode::Full);

    // Pinging faster than PING_EVERY (500 ms) resets the server's ping timer
    // via Out::Raw (the Pong), so the Mac sends no unsolicited Pings.
    let step = PING_EVERY * 3 / 5;
    let mut reset: Option<Instant> = None;
    for round in 0..5 {
        if round > 0 {
            std::thread::sleep(step);
        }
        let sent = Instant::now();
        client.ws.send(Message::Ping(Default::default())).unwrap();
        loop {
            match client.ws.read().unwrap() {
                Message::Pong(_) => break,
                Message::Ping(_) => {
                    if let Some(at) = &mut reset {
                        let quiet = at.elapsed();
                        assert!(
                            quiet >= PING_EVERY,
                            "an unsolicited full-mode Ping {quiet:?} after the last reset"
                        );
                        *at += PING_EVERY;
                    }
                }
                frame => panic!("expected a Pong, got {frame:?}"),
            }
        }
        reset = Some(sent);
    }

    out.hang_up_now();
    assert!(client.closed());
}

/// A Tailscale-path listener on localhost TCP (any free port, `prefix`),
/// checking the login: it, and its port.
fn tcp_server(fixture: &Fixture, prefix: Option<PathSecret>) -> (Server, u16) {
    let recheck = Some(recheck(&fixture.tailscale));
    let listen = Listen::Tcp { port: 0, prefix };
    let server =
        Server::start(listen, recheck, fixture.shared.clone(), fixture.tx.clone()).unwrap();
    let Listen::Tcp { port, .. } = *server.listen() else { unreachable!() };
    assert_ne!(port, 0, "the port it got");
    (server, port)
}

/// A connection to a TCP listener on `port`, once there's a place for it.
fn tcp_ws(
    fixture: &Fixture,
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
) -> tungstenite::Result<Socket> {
    room(&fixture.shared.unauthenticated_tailnet);
    let stream = TcpStream::connect(("127.0.0.1", port)).map_err(tungstenite::Error::Io)?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(tungstenite::Error::Io)?;
    upgrade(Stream::Tcp(stream), path, headers)
}

fn status_of(result: tungstenite::Result<Socket>) -> u16 {
    match result {
        Ok(_) => 101,
        Err(tungstenite::Error::Http(response)) => response.status().as_u16(),
        Err(err) => panic!("not an HTTP answer: {err}"),
    }
}

#[test]
fn the_tcp_listener_serves_only_behind_its_secret() {
    let fixture = Fixture::new("tcp-secret", true);
    let secret = PathSecret::new();
    let (server, port) = tcp_server(&fixture, Some(secret.clone()));
    let me = [("Tailscale-User-Login", "me@example.com")];
    let ws = format!("/{}{WS_PATH}", secret.expose());
    // Without the prefix, a wrong one, or one cut short: not found, as any
    // other path, before the login is looked at.
    let wrong = format!("/{}{WS_PATH}", PathSecret::new().expose());
    let short = format!("/{}{WS_PATH}", &secret.expose()[..31]);
    let glued = format!("/{}x{WS_PATH}", secret.expose());
    for path in [WS_PATH, wrong.as_str(), short.as_str(), glued.as_str(), "/"] {
        assert_eq!(status_of(tcp_ws(&fixture, port, path, &me)), 404, "{path}");
    }
    // With it: the usual checks, then the WebSocket.
    assert_eq!(status_of(tcp_ws(&fixture, port, &ws, &[])), 403);
    assert_eq!(status_of(tcp_ws(&fixture, port, &ws, &me)), 101);
    // The probe answers its nonce, behind the prefix only.
    let nonce = devices::random_hex(16);
    let probe = format!("/{}{PROBE_PATH}", secret.expose());
    room(&fixture.shared.unauthenticated_tailnet);
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut request = format!("ws://localhost{probe}").into_client_request().unwrap();
    request.headers_mut().insert(PROBE_HEADER, HeaderValue::from_str(&nonce).unwrap());
    let (mut ws, response) = tungstenite::client(request, Stream::Tcp(stream)).unwrap();
    assert_eq!(response.headers()[PROBE_HEADER], nonce.as_str());
    // And then it's closed: no handshake, no connection for the main thread.
    assert!(!matches!(ws.read(), Ok(Message::Text(_) | Message::Binary(_))));
    assert_eq!(status_of(tcp_ws(&fixture, port, &probe, &[(PROBE_HEADER, "not hex")])), 400);
    assert_eq!(status_of(tcp_ws(&fixture, port, PROBE_PATH, &[(PROBE_HEADER, &nonce)])), 404);
    server.stop();
}

#[test]
fn a_probe_tells_this_app_from_a_bad_gateway() {
    let fixture = Fixture::new("tcp-probe", true);
    let (server, port) = tcp_server(&fixture, None);
    assert_eq!(probe("127.0.0.1", port), Probe::Answered);
    server.stop();
    // What `tailscale serve` says when it can't reach the listener.
    let gateway = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = gateway.local_addr().unwrap().port();
    let answer = std::thread::spawn(move || {
        let (mut stream, _) = gateway.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    assert_eq!(probe("127.0.0.1", port), Probe::BadGateway);
    answer.join().unwrap();
    // Nothing there at all: port 1 (tcpmux) has no server and no test binds
    // it. A port freed from a 127.0.0.1:0 listener isn't safe: a test running
    // beside this one can bind it first.
    assert!(matches!(probe("127.0.0.1", 1), Probe::Failed(_)));
}

#[test]
fn probe_answers_are_read_strictly() {
    let nonce = "0123456789abcdef0123456789abcdef";
    let ok = format!("HTTP/1.1 101 Switching Protocols\r\nhal-probe: {nonce}\r\n\r\n");
    assert_eq!(read_probe_answer(&ok, nonce), Probe::Answered);
    let other =
        "HTTP/1.1 101 Switching Protocols\r\nHal-Probe: ffffffffffffffffffffffffffffffff\r\n\r\n";
    assert!(matches!(read_probe_answer(other, nonce), Probe::Failed(_)));
    assert!(matches!(
        read_probe_answer("HTTP/1.1 101 Switching Protocols\r\n\r\n", nonce),
        Probe::Failed(_)
    ));
    assert_eq!(read_probe_answer("HTTP/1.1 502 Bad Gateway\r\n\r\n", nonce), Probe::BadGateway);
    assert!(matches!(read_probe_answer("", nonce), Probe::Failed(_)));
    assert!(matches!(read_probe_answer("HTTP/1.1 404 Not Found\r\n\r\n", nonce), Probe::Failed(_)));
}

#[test]
fn the_prefix_must_be_exactly_the_first_segment() {
    let secret = PathSecret::new();
    let s = secret.expose();
    let ok = |path: &str| route_path(path, Some(&secret)).map(str::to_owned);
    assert_eq!(ok(&format!("/{s}{WS_PATH}")).as_deref(), Some(WS_PATH));
    let upper = s.to_ascii_uppercase();
    // Not quite it: a doubled slash on either side, another case, a byte
    // that isn't ASCII where the prefix ends, a query or nothing after it.
    for path in [
        format!("//{s}{WS_PATH}"),
        format!("{s}{WS_PATH}"),
        format!("/{upper}{WS_PATH}"),
        format!("/{}é{WS_PATH}", &s[..31]),
        format!("/{s}?{WS_PATH}"),
        format!("/{s}"),
        format!("/{s}x"),
        String::new(),
    ] {
        if upper == s && path.contains(&upper) {
            continue;
        }
        assert_eq!(ok(&path), None, "{path}");
    }
    // A doubled slash after it is passed on as is: no route matches it.
    assert_eq!(ok(&format!("/{s}/{WS_PATH}")).as_deref(), Some("//v1/ws"));
    // Without a prefix, the path is the path.
    assert_eq!(route_path(WS_PATH, None), Some(WS_PATH));
}

#[test]
fn a_probe_is_answered_only_on_the_tailscale_path_and_never_connects() {
    let mut fixture = Fixture::new("probe-paths", true);
    let nonce = devices::random_hex(16);
    // The local-network listener knows no probe.
    let (lan, addr) = fixture.lan();
    let stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let refused = upgrade(Stream::Tcp(stream), PROBE_PATH, &[(PROBE_HEADER, &nonce)]);
    assert_eq!(status_of(refused), 404);
    lan.stop();
    // On the Tailscale path it's answered, and nothing reaches the main
    // thread as a connection.
    let (server, port) = tcp_server(&fixture, None);
    assert_eq!(probe("127.0.0.1", port), Probe::Answered);
    std::thread::sleep(Duration::from_millis(200));
    while let Ok(message) = fixture.inbound.try_recv() {
        assert!(!matches!(message, Inbound::Connected { .. }), "a probe connected");
    }
    server.stop();
}

/// Pair a computer (its hello says so), the user allowing it: its id and
/// token.
fn pair_computer(fixture: &mut Fixture) -> (String, String) {
    let code = fixture.code();
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code));
    let hello = Request::Hello {
        protocol: PROTOCOL,
        mode: Mode::Full,
        device_name: Some("Mac".into()),
        features: Feature::ALL.to_vec(),
    };
    client.send(1, hello);
    let computer = loop {
        if let Inbound::PairRequest { computer, answer, .. } = fixture.inbound() {
            answer.send(true).unwrap();
            break computer;
        }
    };
    assert!(computer, "the prompt knows it's a computer");
    let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
    fixture.connected();
    (welcome.device_id, welcome.token.unwrap())
}

/// `DesktopViews` goes to every device paired as a computer and never to a
/// phone, whatever its hello asks: a phone's pairing that later says it's a
/// computer stays a phone, and a computer's pairing connecting without
/// saying so (an older client) isn't granted it either.
#[test]
fn a_computer_always_gets_desktop_views_and_a_phone_never() {
    let mut fixture = Fixture::new("desktop-views", false);
    let offer = hal_remote_proto::PanelOffer {
        plugin: "hal.files".into(),
        panel: "pane".into(),
        title: "Files".into(),
        project: None,
        scope: hal_remote_proto::PanelScope::Project,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    fixture.shared.computer_catalog.lock().unwrap().value.panels.push(offer);
    let connect = |fixture: &mut Fixture, device: &str, token: &str, features: Vec<Feature>| {
        let auth = Auth::Device { device_id: device.to_owned() };
        let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth, token));
        let hello =
            Request::Hello { protocol: PROTOCOL, mode: Mode::Full, device_name: None, features };
        client.send(1, hello);
        let Response::Welcome(welcome) = client.reply(1).unwrap() else { panic!("not welcomed") };
        fixture.connected();
        welcome
    };

    let (mac, token) = pair_computer(&mut fixture);
    let welcome = connect(&mut fixture, &mac, &token, Feature::ALL.to_vec());
    assert!(welcome.features.contains(&Feature::DesktopViews));
    assert!(welcome.features.contains(&Feature::TerminalInput), "terminals with panels");
    assert!(welcome.features.contains(&Feature::TerminalCreate));
    assert!(welcome.features.contains(&Feature::DesktopEvents));
    assert_eq!(welcome.computer_catalog.map(|c| c.panels.len()), Some(1));
    // The same pairing from an older client that doesn't say it's a
    // computer: not granted (it didn't ask), and still a computer after.
    let welcome = connect(&mut fixture, &mac, &token, vec![Feature::RichItems]);
    assert!(!welcome.features.contains(&Feature::DesktopViews));
    assert!(!welcome.features.contains(&Feature::DesktopEvents));
    assert_eq!(welcome.computer_catalog, None);
    let welcome = connect(&mut fixture, &mac, &token, Feature::ALL.to_vec());
    assert!(welcome.features.contains(&Feature::DesktopViews), "still a computer");

    // A phone paired the usual way, then claiming to be a computer.
    let (_, phone, token) = pair(&mut fixture, "Pixel");
    fixture.connected();
    let welcome = connect(&mut fixture, &phone, &token, Feature::ALL.to_vec());
    assert!(!welcome.features.contains(&Feature::DesktopViews));
    assert!(!welcome.features.contains(&Feature::TerminalInput), "never a phone's");
    assert!(!welcome.features.contains(&Feature::TerminalCreate));
    assert!(!welcome.features.contains(&Feature::DesktopEvents));
    assert_eq!(welcome.computer_catalog, None);
    // Paired before kinds were kept: a phone's, even saying it's a computer,
    // until it pairs again.
    let (old, token) = pair_computer(&mut fixture);
    fixture.shared.devices.lock().as_mut().unwrap().forget_kind(&old);
    let welcome = connect(&mut fixture, &old, &token, Feature::ALL.to_vec());
    assert!(!welcome.features.contains(&Feature::DesktopViews));
    assert!(!welcome.features.contains(&Feature::DesktopEvents));
    assert!(!welcome.features.contains(&Feature::TerminalInput), "unknown kind: no terminals");
    assert!(!welcome.features.contains(&Feature::TerminalCreate));
    let welcome = connect(&mut fixture, &old, &token, Feature::ALL.to_vec());
    assert!(!welcome.features.contains(&Feature::DesktopViews), "not learned from a hello");
    fixture.shared.devices.lock().as_mut().unwrap().revoke(&old);
    // Kept on disk as what each paired as.
    let saved = std::fs::read_to_string(fixture.dir.join("devices.json")).unwrap();
    assert!(saved.contains("\"computer\": true") && saved.contains("\"computer\": false"));
    assert!(!saved.contains("panels"));
}

#[test]
fn notifications_welcome_omits_plugins_and_catalog() {
    let mut fixture = Fixture::new("notifications-welcome", false);
    let offer = hal_remote_proto::PanelOffer {
        plugin: "tasks".into(),
        panel: "board".into(),
        title: "Tasks".into(),
        project: None,
        scope: hal_remote_proto::PanelScope::App,
        icon: Some("list".into()),
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    {
        let mut plugins = fixture.shared.plugins.lock().unwrap();
        plugins.rev = 3;
        plugins.value.push(PluginName { id: "tasks".into(), name: "Tasks".into() });
    }
    {
        let mut catalog = fixture.shared.catalog.lock().unwrap();
        catalog.rev = 5;
        catalog.value.panels.push(offer);
    }

    let (_, device, token) = pair(&mut fixture, "Pixel");
    fixture.connected();

    let auth = Auth::Device { device_id: device };
    let mut notif = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth.clone(), &token));
    notif.send(
        1,
        Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Notifications,
            device_name: None,
            features: vec![Feature::Projectless],
        },
    );
    let Response::Welcome(welcome) = notif.reply(1).unwrap() else { panic!("not welcomed") };
    assert!(welcome.plugins.is_empty(), "notifications welcome must omit plugins");
    assert_eq!(welcome.catalog, None, "notifications welcome must omit catalog");
    assert_eq!(welcome.computer_catalog, None);

    let mut full = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), auth, &token));
    full.send(
        1,
        Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Full,
            device_name: None,
            features: vec![Feature::Projectless],
        },
    );
    let Response::Welcome(welcome) = full.reply(1).unwrap() else { panic!("not welcomed") };
    assert_eq!(welcome.plugins.len(), 1);
    assert_eq!(welcome.catalog.as_ref().map(|c| c.panels.len()), Some(1));
    assert_eq!(welcome.computer_catalog, None);
    let mut saw_revs = None;
    for _ in 0..8 {
        if let Inbound::Connected { mode: Mode::Full, welcome_revs, .. } = fixture.inbound() {
            saw_revs = Some(welcome_revs);
            break;
        }
    }
    assert_eq!(saw_revs, Some(WelcomeRevs { plugins: 3, catalog: 5, computer_catalog: 0 }));
}

/// A bind failed because the port is taken (macOS, Linux, Windows' words).
fn in_use(err: &str) -> bool {
    err.contains("Address already in use") || err.contains("os error 10048")
}

/// The user takes a while to answer while the phone says nothing: the wait
/// (on Windows, without receive timeouts) keeps the connection usable.
#[test]
fn a_long_silent_pairing_wait_leaves_the_connection_usable() {
    let mut fixture = Fixture::new("pair-pause", false);
    let code = fixture.code();
    let mut client = opened(open(fixture.ws(WS_PATH, &[]).unwrap(), Auth::Pair, &code));
    client.hello(Some("Phone"));
    let (_, _, answer) = fixture.pair_request();
    std::thread::sleep(PAIR_POLL * 12);
    answer.send(true).unwrap();
    assert!(matches!(client.reply(1), Ok(Response::Welcome(_))));
    let (conn, ..) = fixture.connected();
    client.send(2, Request::Models { cwd: None });
    loop {
        match fixture.inbound() {
            Inbound::Request { conn: c, id: 2, .. } if c == conn => break,
            Inbound::Closed { .. } => panic!("closed after the wait"),
            _ => {}
        }
    }
}

/// Hanging up on a phone that's open but silent ends its reader at once,
/// not at the idle timeout.
#[test]
fn hanging_up_on_a_silent_phone_ends_its_reader_at_once() {
    let mut fixture = Fixture::new("hang-up", false);
    let (_client, _, _) = pair(&mut fixture, "Phone");
    let (conn, _, _, out) = fixture.connected();
    let started = Instant::now();
    out.hang_up_now();
    loop {
        if let Inbound::Closed { conn: closed } = fixture.inbound()
            && closed == conn
        {
            break;
        }
    }
    let limit = IDLE_TIMEOUT / 2;
    assert!(started.elapsed() < limit, "closed only after {:?}", started.elapsed());
    wait_within("its place back", limit, || fixture.shared.open.load(Ordering::SeqCst) == 0);
}

/// The local network's port taken by something else: the error names the
/// port, and the Tailscale path still serves.
#[test]
fn a_taken_local_network_port_says_so_and_tailscale_still_works() {
    let fixture = Fixture::new("lan-taken", false);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let Err(err) =
        Server::start(Listen::Lan(addr), None, fixture.shared.clone(), fixture.tx.clone())
    else {
        panic!("bound over a live listener");
    };
    assert!(err.contains(&addr.port().to_string()), "{err}");
    assert!(fixture.ws(WS_PATH, &[]).is_ok());
}

/// Windows makes `[::]` IPv6-only unless told otherwise: a phone with an
/// IPv4 address still reaches the dual-stack listener. (Accepted raw: the
/// server would refuse a loopback peer on the wildcard address.)
#[cfg(windows)]
#[test]
fn an_ipv4_client_reaches_the_wildcard_listener() {
    let listener = bind_lan(SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, 0))).unwrap();
    let port = listener.local_addr().unwrap().port();
    let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (_, peer) = listener.accept().unwrap();
    assert_eq!(peer.ip(), "::ffff:127.0.0.1".parse::<std::net::IpAddr>().unwrap());
}

/// Off and on with a phone still connected, on the wildcard address the
/// app uses: the new listener binds.
#[cfg(windows)]
#[test]
fn off_and_on_on_the_wildcard_address_with_a_phone_connected() {
    let fixture = Fixture::new("lan-wildcard", false);
    let wildcard = |port| SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port));
    let (lan, port) = (20_000..30_000)
        .find_map(|port| {
            Server::start(
                Listen::Lan(wildcard(port)),
                None,
                fixture.shared.clone(),
                fixture.tx.clone(),
            )
            .ok()
            .map(|lan| (lan, port))
        })
        .expect("a free port below the ephemeral range");
    // A connection by this PC's own network address is served (a private
    // peer); one by loopback is dropped by the server, its end closing first.
    let ip = crate::remote::lan::local_address().expect("a network address");
    let kept = fixture.ws_lan(SocketAddr::new(ip, port), &[]).unwrap();
    let _loopback = TcpStream::connect(("127.0.0.1", port)).unwrap();
    lan.stop();
    let (tx, _rx) = unbounded();
    let again = Server::start(Listen::Lan(wildcard(port)), None, fixture.shared.clone(), tx)
        .expect("the port should be free after stop");
    drop(kept);
    again.stop();
}
