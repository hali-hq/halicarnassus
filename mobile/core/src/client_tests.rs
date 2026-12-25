//! [`HalClient`] with a fake platform: effects come out in order, outside
//! the lock, and async requests resolve with their replies.

use std::sync::Mutex;

use hal_remote_proto::secure::{self, Channel, HostOpening};
use hal_remote_proto::{ClientMessage, ReplyResult, Response, ServerMessage};
use tungstenite::Message;

use super::*;

/// The bytes between the test's server and its WebSocket.
#[derive(Default)]
struct Pipe {
    input: std::collections::VecDeque<u8>,
    output: Vec<u8>,
}

impl std::io::Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.input.is_empty() {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.input.read(buf)
    }
}

impl std::io::Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The Mac's side of one connection, in memory.
struct Server {
    ws: tungstenite::WebSocket<Pipe>,
}

impl Server {
    /// The `101` answering `request` (the client's upgrade request), with
    /// `extra` headers.
    fn upgrade(request: &[u8], extra: &str) -> Vec<u8> {
        let request = std::str::from_utf8(request).unwrap();
        let key = request
            .lines()
            .find_map(|line| {
                line.strip_prefix("Sec-WebSocket-Key: ")
                    .or_else(|| line.strip_prefix("sec-websocket-key: "))
            })
            .expect("a key");
        let accept = tungstenite::handshake::derive_accept_key(key.trim().as_bytes());
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n{extra}\r\n"
        )
        .into_bytes()
    }

    fn new() -> Self {
        let role = tungstenite::protocol::Role::Server;
        Server { ws: tungstenite::WebSocket::from_raw_socket(Pipe::default(), role, None) }
    }

    /// `message` as the bytes on the wire.
    fn say(&mut self, message: Message) -> Vec<u8> {
        self.ws.send(message).unwrap();
        std::mem::take(&mut self.ws.get_mut().output)
    }

    /// What the client's `bytes` say: its messages, pings and pongs too.
    fn hear(&mut self, bytes: &[u8]) -> Vec<Message> {
        self.ws.get_mut().input.extend(bytes);
        let mut heard = Vec::new();
        loop {
            match self.ws.read() {
                Ok(message) => heard.push(message),
                Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    return heard;
                }
                Err(tungstenite::Error::ConnectionClosed) => return heard,
                Err(error) => panic!("{error}"),
            }
        }
    }
}

/// What the fake platform was asked to do.
#[derive(Debug, PartialEq)]
enum Call {
    Open(u64, String, u16),
    Send(u64, Vec<u8>),
    Close(u64),
    Timer(u64, u64),
    Paired(MacPaths, String, Arc<Secret>, String),
    Paths(MacPaths),
    Wake,
}

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Call>>,
    /// Bytes handed over and not yet reported written.
    unwritten: std::sync::atomic::AtomicU64,
}

impl Fake {
    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }

    fn push(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }

    /// Report everything handed over so far as written (a fast network).
    fn write_all(&self, client: &HalClient) {
        let bytes = self.unwritten.swap(0, std::sync::atomic::Ordering::Relaxed);
        client.on_written(1, bytes);
    }
}

impl Platform for Fake {
    fn open_socket(&self, conn: u64, host: String, port: u16) {
        self.push(Call::Open(conn, host, port));
    }
    fn send_bytes(&self, conn: u64, bytes: Vec<u8>) {
        self.unwritten.fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        self.push(Call::Send(conn, bytes));
    }
    fn close_socket(&self, conn: u64) {
        self.push(Call::Close(conn));
    }
    fn set_timer(&self, timer: u64, delay_ms: u64) {
        self.push(Call::Timer(timer, delay_ms));
    }
    fn paired(&self, paths: MacPaths, device_id: String, token: Arc<Secret>, host_name: String) {
        self.push(Call::Paired(paths, device_id, token, host_name));
    }
    fn paths_changed(&self, paths: MacPaths) {
        self.push(Call::Paths(paths));
    }
    fn wake(&self) {
        self.push(Call::Wake);
    }
}

/// The bytes written on connection 1, joined.
fn sent(calls: &[Call]) -> Vec<u8> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Send(1, bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect()
}

/// The binary messages in `calls`, as `server` hears them.
fn messages(server: &mut Server, calls: &[Call]) -> Vec<Vec<u8>> {
    server
        .hear(&sent(calls))
        .into_iter()
        .filter_map(|m| match m {
            Message::Binary(bytes) => Some(bytes.to_vec()),
            _ => None,
        })
        .collect()
}

/// Connection 1 comes up and upgrades: returns the server's side, and the
/// app's opening (the first message of the handshake).
fn upgrade(fake: &Fake, client: &HalClient) -> (Server, Vec<u8>) {
    client.on_connected(1);
    let request = sent(&fake.take());
    client.on_data(1, Server::upgrade(&request, ""));
    let mut server = Server::new();
    let opening = messages(&mut server, &fake.take()).remove(0);
    (server, opening)
}

/// The Mac's side: unseal what the app sent, seal what it says back.
struct Mac(Server, Channel);

impl Mac {
    fn last(&mut self, calls: &[Call]) -> ClientMessage {
        messages(&mut self.0, calls)
            .iter()
            .filter_map(|frame| self.1.open_json::<ClientMessage>(frame).unwrap())
            .last()
            .expect("a request")
    }

    fn reply(&mut self, client: &HalClient, id: u64, response: Response) {
        let message = ServerMessage::Reply { id, result: ReplyResult::Ok(response) };
        for frame in self.1.seal_json(&message).unwrap() {
            client.on_data(1, self.0.say(Message::binary(frame)));
        }
    }
}

/// Start a request (an async fn sends when first polled, as a Kotlin
/// suspend call does at once); then finish it once its reply is in.
fn start<F: Future>(future: F) -> std::pin::Pin<Box<F>> {
    let mut future = Box::pin(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(future.as_mut().poll(&mut cx).is_pending());
    future
}

const CODE: &str = "0123456789abcdef0123456789abcdef";
const MAC_ID: &str = "0123456789abcdef";

#[test]
fn pairs_then_answers_requests() {
    let fake = Arc::new(Fake::default());
    let client = HalClient::new(fake.clone(), "Pixel".into(), false, false, false);
    let text = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.tail.ts.net:7841");
    let link = parse_pairing_link(text, false).unwrap();
    client.set_server(link.paths.clone(), Credentials::PairingCode { code: link.code });
    assert_eq!(
        fake.take(),
        [Call::Open(1, "mac.tail.ts.net".into(), 7841), Call::Timer(1, 15_000), Call::Wake]
    );
    assert_eq!(client.take_changes().connection, Some(ConnectionState::Connecting { attempt: 0 }));

    let (mut server, opening) = upgrade(&fake, &client);
    let (reply, channel) = HostOpening::read(&opening).unwrap().accept(CODE).unwrap();
    client.on_data(1, server.say(Message::binary(reply)));
    let mut mac = Mac(server, channel);
    let hello = mac.last(&fake.take());
    assert!(matches!(hello.request, Request::Hello { device_name: Some(_), .. }));
    let welcome = proto::Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "1".into(),
        device_id: "dev".into(),
        token: Some("tok".into()),
        mac_id: MAC_ID.into(),
        tailnet: Some("mac.tail.ts.net:7841".into()),
        lan_port: None,
        plugins: Vec::new(),
        catalog: None,
        computer_catalog: None,
        features: Vec::new(),
    };
    mac.reply(&client, hello.id, Response::Welcome(welcome));
    client.confirm_pairing(true);
    let calls = fake.take();
    let paired = Call::Paired(link.paths, "dev".into(), Secret::new("tok".into()), "Studio".into());
    assert!(calls.contains(&paired), "{calls:?}");

    // An async request: sent at once, resolved by the reply.
    let models = start(client.models(None));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::Models { cwd: None });
    mac.reply(
        &client,
        request.id,
        Response::Models {
            models: vec![],
            accounts: vec![],
            effort: None,
            provider_accounts: vec![],
        },
    );
    assert_eq!(futures_executor::block_on(models).unwrap(), vec![]);

    let image = start(client.image("img".into(), Some(512)));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::Image { image: hal_remote_proto::ImageRef("img".into()), max_px: Some(512) }
    );
    let data_base64 = BASE64.encode([1, 2, 3]);
    mac.reply(
        &client,
        request.id,
        Response::Image { media_type: "image/png".into(), data_base64, scale: None },
    );
    assert_eq!(futures_executor::block_on(image).unwrap().bytes, [1, 2, 3]);

    // Sends carry an op of their own, so a retry can't run twice.
    let send = start(client.send("t".into(), "hi".into(), vec![], false, "op-hi".into()));
    let request = mac.last(&fake.take());
    let Request::Send { op: Some(op), .. } = &request.request else { panic!("{request:?}") };
    assert_eq!(op, "op-hi");
    assert_eq!(client.cancel_held("op-hi".into()), Err(ClientError::AlreadySent));
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(send).unwrap();

    // Switching model, effort and mode are plain requests the Mac answers.
    let set_model =
        start(client.set_model("t".into(), "m".into(), Some("low".into()), false, None));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::SetModel {
            thread: "t".into(),
            model: "m".into(),
            effort: Some("low".into()),
            handover: false,
            account: None,
        }
    );
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(set_model).unwrap();
    // A confirmed handover says so; the Mac's refusal comes back as an error.
    let hand_over = start(client.set_model("t".into(), "codex:m".into(), None, true, None));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::SetModel {
            thread: "t".into(),
            model: "codex:m".into(),
            effort: None,
            handover: true,
            account: None,
        }
    );
    let busy =
        ServerMessage::Reply { id: request.id, result: ReplyResult::Error("It's busy".into()) };
    for frame in mac.1.seal_json(&busy).unwrap() {
        client.on_data(1, mac.0.say(Message::binary(frame)));
    }
    let error = futures_executor::block_on(hand_over).unwrap_err();
    assert_eq!(error.to_string(), "It's busy");
    let set_effort = start(client.set_effort("t".into(), "max".into()));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::SetEffort { thread: "t".into(), effort: "max".into() });
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(set_effort).unwrap();
    let set_mode = start(client.set_mode("t".into(), PermissionMode::Plan));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::SetMode { thread: "t".into(), mode: proto::PermissionMode::Plan }
    );
    let refused = ServerMessage::Reply {
        id: request.id,
        result: ReplyResult::Error("This thread runs on Claude Code.".into()),
    };
    for frame in mac.1.seal_json(&refused).unwrap() {
        client.on_data(1, mac.0.say(Message::binary(frame)));
    }
    let error = futures_executor::block_on(set_mode).unwrap_err();
    assert_eq!(error.to_string(), "This thread runs on Claude Code.");

    let unqueue = start(client.unqueue("t".into(), 7));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::Unqueue { thread: "t".into(), message: 7 });
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(unqueue).unwrap();

    // A folder-gone notice's buttons: a move the Mac does, or says why not.
    let carry_on = start(client.move_thread_to_folder("t".into(), "/Users/me/app".into()));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::MoveThreadToFolder { thread: "t".into(), folder: "/Users/me/app".into() }
    );
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(carry_on).unwrap();
    let refused_move = start(client.move_thread_to_folder("t".into(), "/Users/me".into()));
    let request = mac.last(&fake.take());
    let why = "It's in /Users/me already.";
    let refused = ServerMessage::Reply { id: request.id, result: ReplyResult::Error(why.into()) };
    for frame in mac.1.seal_json(&refused).unwrap() {
        client.on_data(1, mac.0.say(Message::binary(frame)));
    }
    let error = futures_executor::block_on(refused_move).unwrap_err();
    assert_eq!(error, ClientError::Host { reason: why.into() });

    // Lost mid-request: the caller hears so instead of waiting forever.
    let stop = start(client.stop("t".into()));
    client.on_closed(1, None);
    let error = futures_executor::block_on(stop).unwrap_err();
    assert_eq!(error.to_string(), "The connection to the computer was lost");
    let error = futures_executor::block_on(client.stop("t".into())).unwrap_err();
    assert_eq!(error.to_string(), "Not connected to the computer");
}

#[test]
fn a_lost_upload_uses_the_phone_display_message() {
    let error =
        ClientError::from(hal_remote_client::Error::Host { reason: proto::UPLOAD_LOST.into() });
    assert_eq!(error.to_string(), proto::UPLOAD_LOST_MESSAGE);
}

/// A platform that calls back in from an effect gets its effects carried
/// out after the current ones, not deadlocked or dropped.
#[test]
fn reentrant_calls_queue_behind_the_drain() {
    struct Reenter {
        client: Mutex<Option<Arc<HalClient>>>,
        log: Mutex<Vec<String>>,
    }
    impl Platform for Reenter {
        fn open_socket(&self, conn: u64, _host: String, _port: u16) {
            self.log.lock().unwrap().push(format!("open {conn}"));
            let client = self.client.lock().unwrap().clone().unwrap();
            client.on_connected(conn);
        }
        fn send_bytes(&self, _conn: u64, bytes: Vec<u8>) {
            let upgrade = bytes.starts_with(b"GET /v1/ws ");
            self.log.lock().unwrap().push(format!("send upgrade={upgrade}"));
        }
        fn close_socket(&self, _conn: u64) {}
        fn set_timer(&self, _timer: u64, _delay_ms: u64) {}
        fn paired(&self, _: MacPaths, _: String, _: Arc<Secret>, _: String) {}
        fn paths_changed(&self, _: MacPaths) {}
        fn wake(&self) {
            self.log.lock().unwrap().push("wake".into());
        }
    }
    let platform = Arc::new(Reenter { client: Mutex::new(None), log: Mutex::new(Vec::new()) });
    let client = HalClient::new(platform.clone(), "Pixel".into(), false, false, false);
    *platform.client.lock().unwrap() = Some(client.clone());
    let code = Secret::new(CODE.into());
    let paths =
        MacPaths { mac_id: MAC_ID.into(), tailnet: Some("m.tail.ts.net:1".into()), lan: None };
    client.set_server(paths, Credentials::PairingCode { code });
    assert_eq!(*platform.log.lock().unwrap(), ["open 1", "wake", "send upgrade=true"]);
    *platform.client.lock().unwrap() = None;
}

#[test]
fn pairing_text_is_read_by_the_protocols_rules() {
    let text =
        format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.tail.ts.net:7841 lan=192.168.1.5:7842");
    let paths = parse_pairing_link(text, false).unwrap().paths;
    assert_eq!(paths.tailnet.as_deref(), Some("mac.tail.ts.net:7841"));
    assert_eq!(paths.lan.as_deref(), Some("192.168.1.5:7842"));
    // A private LAN address (the emulator's 10.0.2.2) passes in release builds too.
    let lan = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} lan=10.0.2.2:7841");
    assert!(parse_pairing_link(lan, false).is_some());
    // A Tailscale name outside .ts.net, or loopback, only in debug builds.
    let local = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.local:7841");
    assert_eq!(parse_pairing_link(local.clone(), false), None);
    assert!(parse_pairing_link(local, true).is_some());
    let v2 = format!("HAL-PAIR-2 mac.tail.ts.net:7841 {CODE}");
    assert_eq!(parse_pairing_link(v2, true), None);
}

/// A paired client dialling the Mac by its local address then Tailscale.
fn dialling(fake: &Arc<Fake>) -> Arc<HalClient> {
    let client = HalClient::new(fake.clone(), "Pixel".into(), false, false, false);
    let paths = MacPaths {
        mac_id: MAC_ID.into(),
        tailnet: Some("mac.tail.ts.net:7841".into()),
        lan: Some("192.168.1.5:7842".into()),
    };
    let token = Secret::new("tok".into());
    client.set_server(paths, Credentials::Device { device_id: "dev".into(), token });
    assert!(fake.take().contains(&Call::Open(1, "192.168.1.5".into(), 7842)));
    client
}

/// The connection was closed, and the next path dialled.
fn moved_on(fake: &Fake) {
    let calls = fake.take();
    assert!(calls.contains(&Call::Close(1)), "{calls:?}");
    assert!(calls.contains(&Call::Open(2, "mac.tail.ts.net".into(), 7841)), "{calls:?}");
}

#[test]
fn a_fake_endpoint_cant_make_the_app_keep_a_big_message() {
    // Before the handshake: a header announcing a gigabyte is the end of
    // it, with nothing of it kept; the app tries Tailscale.
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    upgrade(&fake, &client);
    let mut header = vec![0x82, 127];
    header.extend_from_slice(&(1u64 << 30).to_be_bytes());
    client.on_data(1, header);
    moved_on(&fake);
    // A big refusal is no different.
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    let (mut server, _) = upgrade(&fake, &client);
    let text = format!(r#"{{"reason":"other","message":"{}"}}"#, "x".repeat(2000));
    client.on_data(1, server.say(Message::text(text)));
    moved_on(&fake);
    // Nor is a redirect to somewhere the checks would never dial.
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    client.on_connected(1);
    fake.take();
    client.on_data(1, b"HTTP/1.1 302 Found\r\nLocation: ws://203.0.113.9/v1/ws\r\n\r\n".to_vec());
    moved_on(&fake);
    assert!(!format!("{:?}", fake.take()).contains("203.0.113.9"));
    // Nor an offer of compression.
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    client.on_connected(1);
    let request = sent(&fake.take());
    let reply = Server::upgrade(&request, "Sec-WebSocket-Extensions: permessage-deflate\r\n");
    client.on_data(1, reply);
    moved_on(&fake);
}

#[test]
fn the_wire_takes_sealed_frames_once_the_mac_proved_itself() {
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    let (mut server, opening) = upgrade(&fake, &client);
    let (reply, channel) = HostOpening::read(&opening).unwrap().accept("tok").unwrap();
    // The reply and the next frame in one chunk: the limit rises between them.
    let mut mac = Mac(server, channel);
    let mut bytes = mac.0.say(Message::binary(reply));
    let hello_id = 1;
    let welcome = proto::Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "1".into(),
        device_id: "dev".into(),
        token: None,
        mac_id: MAC_ID.into(),
        tailnet: None,
        lan_port: None,
        plugins: (0..3000)
            .map(|i| proto::PluginName { id: format!("p{i}"), name: format!("Plugin {i}") })
            .collect(),
        catalog: None,
        computer_catalog: None,
        features: Vec::new(),
    };
    let message =
        ServerMessage::Reply { id: hello_id, result: ReplyResult::Ok(Response::Welcome(welcome)) };
    let frames = mac.1.seal_json(&message).unwrap();
    assert!(frames.len() > 1 && frames[0].len() > secure::MAX_OPENING);
    for frame in frames {
        bytes.extend(mac.0.say(Message::binary(frame)));
    }
    client.on_data(1, bytes);
    assert!(!fake.take().contains(&Call::Close(1)));
    assert!(matches!(client.connection(), ConnectionState::Connected { .. }));
    server = mac.0;
    // Pinged when quiet, answered: still connected; then silence (a whole
    // idle period after the ping was written) ends it.
    fake.write_all(&client);
    client.on_idle(1);
    let heard = server.hear(&sent(&fake.take()));
    assert!(matches!(heard[..], [Message::Ping(_)]), "{heard:?}");
    fake.write_all(&client);
    client.on_data(1, server.say(Message::Pong(Default::default())));
    client.on_idle(1);
    fake.take();
    fake.write_all(&client);
    client.on_idle(1);
    assert!(!fake.take().contains(&Call::Close(1)));
    client.on_idle(1);
    assert!(fake.take().contains(&Call::Close(1)));
    assert!(matches!(
        client.connection(),
        ConnectionState::Connecting { .. } | ConnectionState::Waiting { .. }
    ));
}

#[test]
fn a_big_upload_over_a_slow_network_goes_out_as_writes_finish() {
    let fake = Arc::new(Fake::default());
    let client = dialling(&fake);
    let (server, opening) = upgrade(&fake, &client);
    let (reply, channel) = HostOpening::read(&opening).unwrap().accept("tok").unwrap();
    let mut mac = Mac(server, channel);
    client.on_data(1, mac.0.say(Message::binary(reply)));
    let hello = mac.last(&fake.take());
    let welcome = proto::Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "1".into(),
        device_id: "dev".into(),
        token: None,
        mac_id: MAC_ID.into(),
        tailnet: None,
        lan_port: None,
        plugins: Vec::new(),
        catalog: None,
        computer_catalog: None,
        features: Vec::new(),
    };
    mac.reply(&client, hello.id, Response::Welcome(welcome));
    fake.take();
    fake.write_all(&client);
    fake.unwritten.store(0, std::sync::atomic::Ordering::Relaxed);
    // 20 MiB of photo: base64 makes it 27, in sealed frames, all at once.
    let photo: Vec<u8> = (0..20 * 1024 * 1024).map(|i: u32| (i % 251) as u8).collect();
    let upload = start(client.upload("photo.jpg".into(), "image/jpeg".into(), photo.clone()));
    // A slow writer, 256 KiB at a time, and nothing read meanwhile (so the
    // app idles, and pings): never more than a window out with it, the
    // ping answered once the Mac gets it, and the upload arrives whole.
    let mut out: Vec<u8> = Vec::new();
    let mut frames = Vec::new();
    let mut pings = 0;
    loop {
        out.extend(sent(&fake.take()));
        assert!(out.len() < 1024 * 1024 + secure::MAX_FRAME + 16, "{}", out.len());
        if out.is_empty() {
            break;
        }
        client.on_idle(1);
        let step = out.len().min(256 * 1024);
        let written: Vec<u8> = out.drain(..step).collect();
        for message in mac.0.hear(&written) {
            match message {
                Message::Binary(frame) => frames.push(frame.to_vec()),
                Message::Ping(_) => {
                    pings += 1;
                    client.on_data(1, mac.0.say(Message::Pong(Default::default())));
                }
                other => panic!("{other:?}"),
            }
        }
        client.on_written(1, step as u64);
    }
    assert!(pings >= 1);
    assert!(matches!(client.connection(), ConnectionState::Connected { .. }));
    let request = frames
        .iter()
        .filter_map(|frame| mac.1.open_json::<ClientMessage>(frame).unwrap())
        .last()
        .expect("the upload");
    let Request::Upload { data_base64, .. } = &request.request else { panic!() };
    assert_eq!(BASE64.decode(data_base64).unwrap(), photo);
    mac.reply(&client, request.id, Response::Uploaded { upload: proto::Upload("up1".into()) });
    assert_eq!(futures_executor::block_on(upload).unwrap(), "up1");
}

/// A client paired with a Mac that grants `features`, ready for requests.
fn paired(features: Vec<proto::Feature>) -> (Arc<Fake>, Arc<HalClient>, Mac) {
    let fake = Arc::new(Fake::default());
    let client = HalClient::new(fake.clone(), "Pixel".into(), false, false, false);
    let text = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.tail.ts.net:7841");
    let link = parse_pairing_link(text, false).unwrap();
    client.set_server(link.paths.clone(), Credentials::PairingCode { code: link.code });
    fake.take();
    let (mut server, opening) = upgrade(&fake, &client);
    let (reply, channel) = HostOpening::read(&opening).unwrap().accept(CODE).unwrap();
    client.on_data(1, server.say(Message::binary(reply)));
    let mut mac = Mac(server, channel);
    let hello = mac.last(&fake.take());
    let Request::Hello { features: asked, .. } = &hello.request else { panic!() };
    assert_eq!(
        asked,
        &[
            proto::Feature::ThreadArchive,
            proto::Feature::Projectless,
            proto::Feature::ThreadsListed,
            proto::Feature::RichItems,
            proto::Feature::ItemDetail,
            proto::Feature::Documents,
            proto::Feature::Mentions,
            proto::Feature::Roles,
        ],
        "the phone asks for the archive, chats with no project, the end of the thread list, \
         rich items with their details, PDFs, mentions and roles"
    );
    let welcome = proto::Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "1".into(),
        device_id: "dev".into(),
        token: Some("tok".into()),
        mac_id: MAC_ID.into(),
        tailnet: Some("mac.tail.ts.net:7841".into()),
        lan_port: None,
        plugins: Vec::new(),
        catalog: None,
        computer_catalog: None,
        features,
    };
    mac.reply(&client, hello.id, Response::Welcome(welcome));
    client.confirm_pairing(true);
    fake.take();
    client.take_changes();
    (fake, client, mac)
}

fn archived_summary(id: &str, archive_gen: u64) -> proto::ThreadSummary {
    serde_json::from_value(serde_json::json!({
        "id": id, "project": "/p", "cwd": "/p", "status": "idle", "needs_input": false,
        "unseen": false, "updated_at": 1, "archived_at": 5, "archive_gen": archive_gen
    }))
    .unwrap()
}

#[test]
fn the_archive_is_read_and_changed_through_the_mac() {
    let (fake, client, mut mac) = paired(vec![proto::Feature::ThreadArchive]);
    assert!(client.supports_archive());

    let page = start(client.archived_threads(
        Some("/p".into()),
        None,
        Some(20),
        Some(40),
        true,
        Some("t".into()),
    ));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::Archived {
            query: None,
            project: Some("/p".into()),
            limit: Some(20),
            offset: Some(40),
            families: true,
            under: Some("t".into()),
        }
    );
    let threads = vec![archived_summary("a", 7)];
    mac.reply(
        &client,
        request.id,
        Response::Archived {
            threads,
            has_more: true,
            total: Some(3),
            under: vec![proto::ArchivedUnder {
                thread: "live".into(),
                conversations: 1,
                threads: 2,
            }],
        },
    );
    let page = futures_executor::block_on(page).unwrap();
    assert!(page.has_more);
    assert_eq!(page.total, Some(3));
    assert_eq!((page.under[0].thread.as_str(), page.under[0].threads), ("live", 2));
    assert_eq!((page.threads[0].archive_gen, page.threads[0].archived_at), (Some(7), Some(5)));
    // Never among the live threads.
    assert!(client.take_changes().threads.is_empty());

    // What the next offset adds: conversations, however few the limit left
    // on a page that ended early, or an older Mac's single threads.
    let child = |id: &str, parent: &str| proto::ThreadSummary {
        parent: Some(parent.into()),
        ..archived_summary(id, 1)
    };
    let mut counted = |threads: Vec<proto::ThreadSummary>, total| {
        let page =
            start(client.archived_threads(Some("/p".into()), None, Some(50), None, true, None));
        let request = mac.last(&fake.take());
        let reply = Response::Archived { threads, has_more: true, total, under: vec![] };
        mac.reply(&client, request.id, reply);
        futures_executor::block_on(page).unwrap().conversations
    };
    let two =
        || vec![archived_summary("a", 7), child("b", "a"), child("c", "b"), child("d", "live")];
    assert_eq!(counted(two(), Some(9)), 2);
    assert_eq!(counted(two(), None), 4);
    assert_eq!(counted(vec![child("x", "y"), child("y", "x")], Some(9)), 1, "always moves on");
    assert_eq!(counted(vec![], Some(9)), 0);

    let open = start(client.open_archived("a".into(), 7, 30));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::OpenArchived { thread: "a".into(), archive_gen: 7, last: 30 }
    );
    let item = proto::Item {
        id: 9,
        ix: 4,
        at: None,
        kind: proto::ItemKind::Assistant {
            text: "**Done**".into(),
            streaming: false,
            images: vec![],
        },
        meta: None,
    };
    let transcript = proto::Transcript { thread: "a".into(), items: vec![item], earlier: 4 };
    mac.reply(&client, request.id, Response::Transcript(transcript));
    let read = futures_executor::block_on(open).unwrap();
    assert_eq!((read.earlier, read.items.len(), read.items[0].ix), (4, 1, 4));
    assert!(
        matches!(&read.items[0].body, ItemBody::Assistant { blocks, .. } if !blocks.is_empty())
    );
    let earlier = start(client.earlier_archived("a".into(), 7, 9, 10));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::EarlierArchived { thread: "a".into(), archive_gen: 7, before: 9, count: 10 }
    );
    let empty = proto::Transcript { thread: "a".into(), items: vec![], earlier: 0 };
    mac.reply(&client, request.id, Response::Transcript(empty));
    assert!(futures_executor::block_on(earlier).unwrap().items.is_empty());

    let archive = start(client.archive_thread("b".into(), false));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::ArchiveThread { thread: "b".into(), force: false });
    let busy = ServerMessage::Reply {
        id: request.id,
        result: ReplyResult::Error(proto::ARCHIVE_BUSY.into()),
    };
    for frame in mac.1.seal_json(&busy).unwrap() {
        client.on_data(1, mac.0.say(Message::binary(frame)));
    }
    let error = futures_executor::block_on(archive).unwrap_err();
    assert_eq!(error, ClientError::Host { reason: archive_busy_error() });
    let archive = start(client.archive_thread("b".into(), true));
    let request = mac.last(&fake.take());
    mac.reply(
        &client,
        request.id,
        Response::ArchiveResult { archived: true, archive_gen: Some(8) },
    );
    let outcome = futures_executor::block_on(archive).unwrap();
    assert_eq!(outcome, ArchiveOutcome { archived: true, archive_gen: Some(8) });

    let restore = start(client.unarchive_thread("b".into(), 8));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::UnarchiveThread { thread: "b".into(), archive_gen: 8 });
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(restore).unwrap();
    let delete = start(client.delete_archived_thread("a".into(), 7));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::DeleteArchivedThread { thread: "a".into(), archive_gen: 7 }
    );
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(delete).unwrap();

    let changed = ServerMessage::Event(proto::Event::ArchivedChanged);
    for frame in mac.1.seal_json(&changed).unwrap() {
        client.on_data(1, mac.0.say(Message::binary(frame)));
    }
    assert!(client.take_changes().archive_changed);
    assert!(!client.take_changes().archive_changed);
}

#[test]
fn an_older_mac_offers_no_archive_calls() {
    let (_fake, client, _mac) = paired(Vec::new());
    assert!(!client.supports_archive());
    assert!(!client.supports_projectless());
}

#[test]
fn a_mac_that_grants_it_takes_chats_with_no_project() {
    let (fake, client, mut mac) =
        paired(vec![proto::Feature::ThreadArchive, proto::Feature::Projectless]);
    assert!(client.supports_projectless());
    let options = NewThreadOptions {
        cwd: String::new(),
        prompt: "hi".into(),
        images: vec![],
        worktree: None,
        new_worktree: false,
        model: None,
        effort: None,
        mode: None,
        op: "op-pl".into(),
        projectless: true,
        account: None,
        orchestrate: false,
    };
    let started = start(client.new_thread(options));
    let request = mac.last(&fake.take());
    let Request::NewThread(new) = &request.request else { panic!("{request:?}") };
    assert!(new.projectless && new.cwd.is_empty());
    mac.reply(&client, request.id, Response::ThreadStarted { thread: "t-9".into() });
    assert_eq!(futures_executor::block_on(started).unwrap(), "t-9");
}

/// A tool call whose output came cut short, at revision `rev` (`None`: an
/// older Mac, no meta).
fn cut_tool(id: u64, rev: Option<u64>) -> proto::Item {
    proto::Item {
        id,
        ix: 0,
        at: None,
        kind: proto::ItemKind::Tool(proto::Tool {
            name: "Bash".into(),
            summary: "cat big.log".into(),
            input: r#"{"command":"cat big.log"}"#.into(),
            output: Some(proto::ToolOutput { text: "x".repeat(16), error: false, truncated: true }),
            permission: None,
            questions: Vec::new(),
            answers: Vec::new(),
            images: Vec::new(),
            image_captions: Vec::new(),
            documents: Vec::new(),
        }),
        meta: rev.map(|rev| Box::new(proto::ItemMeta { rev, ..proto::ItemMeta::default() })),
    }
}

/// Open thread "t" holding `item`.
fn open_with(fake: &Fake, client: &HalClient, mac: &mut Mac, item: proto::Item) {
    client.open_thread("t".into());
    let open = mac.last(&fake.take());
    let transcript = proto::Transcript { thread: "t".into(), items: vec![item], earlier: 0 };
    mac.reply(client, open.id, Response::Transcript(transcript));
    fake.take();
    client.take_changes();
}

#[test]
fn a_cut_output_loads_whole_from_a_mac_that_sends_details() {
    let features = vec![proto::Feature::RichItems, proto::Feature::ItemDetail];
    let (fake, client, mut mac) = paired(features);
    assert!(client.supports_detail());
    assert!(!client.supports_documents());
    open_with(&fake, &client, &mut mac, cut_tool(7, Some(3)));

    client.request_detail("t".into(), 7, DetailPart::ToolOutput);
    let asked = mac.last(&fake.take());
    let Request::ItemDetail(request) = &asked.request else { panic!("{asked:?}") };
    assert_eq!((request.item, request.rev, request.offset), (7, 3, 0));
    assert_eq!(request.part, proto::DetailPart::ToolOutput);
    let loading = client.take_changes().details;
    assert_eq!(
        loading,
        [DetailUpdate {
            thread: "t".into(),
            item: 7,
            part: DetailPart::ToolOutput,
            rev: 3,
            state: DetailState::Loading,
        }]
    );
    let whole = "y".repeat(40 * 1024);
    let chunk = proto::DetailChunk {
        item: 7,
        rev: 3,
        part: proto::DetailPart::ToolOutput,
        offset: 0,
        total: whole.len() as u64,
        text: whole.clone(),
        truncated: true,
    };
    mac.reply(&client, asked.id, Response::ItemDetail(chunk));
    let ready = client.take_changes().details.remove(0);
    assert_eq!(ready.state, DetailState::Ready { text: whole, truncated: true });
}

#[test]
fn an_older_mac_offers_no_details_and_asking_fails_without_a_request() {
    let (fake, client, mut mac) = paired(vec![proto::Feature::ThreadArchive]);
    assert!(!client.supports_detail());
    open_with(&fake, &client, &mut mac, cut_tool(7, None));
    client.request_detail("t".into(), 7, DetailPart::ToolOutput);
    assert!(messages(&mut mac.0, &fake.take()).is_empty(), "nothing asked of it");
    let update = client.take_changes().details.remove(0);
    assert!(matches!(update.state, DetailState::Failed { .. }), "{update:?}");
    // A negative id (never the Mac's) is ignored.
    client.request_detail("t".into(), -1, DetailPart::ToolOutput);
    assert!(client.take_changes().details.is_empty());
}
