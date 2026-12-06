//! The wire against a scripted server: real WebSocket bytes from
//! tungstenite's server side, and hand-made ones for what a well-behaved
//! server never sends.

use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::Role;

use super::*;

const URL: &str = "ws://192.168.1.5:7842/v1/ws";

/// The server's side of one connection, in memory.
pub(crate) struct Server {
    ws: WebSocket<Pipe>,
}

impl Server {
    /// The `101` answering `request` (the client's upgrade request), with
    /// `extra` headers.
    pub(crate) fn upgrade(request: &[u8], extra: &str) -> Vec<u8> {
        let request = std::str::from_utf8(request).unwrap();
        assert!(request.starts_with("GET /v1/ws HTTP/1.1\r\n"), "{request}");
        let key = request
            .lines()
            .find_map(|line| {
                line.strip_prefix("Sec-WebSocket-Key: ")
                    .or_else(|| line.strip_prefix("sec-websocket-key: "))
            })
            .expect("a key");
        let accept = derive_accept_key(key.trim().as_bytes());
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n{extra}\r\n"
        )
        .into_bytes()
    }

    pub(crate) fn new() -> Self {
        Server { ws: WebSocket::from_raw_socket(Pipe::default(), Role::Server, None) }
    }

    /// `message` as the bytes on the wire.
    pub(crate) fn say(&mut self, message: Message) -> Vec<u8> {
        self.ws.send(message).unwrap();
        std::mem::take(&mut self.ws.get_mut().output)
    }

    /// What the client's `bytes` say: its messages, pings and pongs too.
    pub(crate) fn hear(&mut self, bytes: &[u8]) -> Vec<Message> {
        self.ws.get_mut().input.extend(bytes);
        let mut heard = Vec::new();
        loop {
            match self.ws.read() {
                Ok(message) => heard.push(message),
                Err(error) if would_block(&error) => return heard,
                Err(WsError::ConnectionClosed) => return heard,
                Err(error) => panic!("{error}"),
            }
        }
    }
}

/// The bytes of every write in `io` for `conn`, joined.
fn written(io: &[Io], conn: u64) -> Vec<u8> {
    io.iter()
        .filter_map(|io| match io {
            Io::Write { conn: c, bytes } if *c == conn => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect()
}

/// A wire with connection 1 open (upgraded) to a [`Server`].
fn open() -> (Wire, Server) {
    let mut wire = Wire::default();
    wire.open(1, URL).unwrap();
    assert_eq!(wire.take_io(), [Io::Connect { conn: 1, host: "192.168.1.5".into(), port: 7842 }]);
    wire.connected(1).unwrap();
    let request = written(&wire.take_io(), 1);
    wire.written(1, request.len());
    assert!(wire.feed(1, &Server::upgrade(&request, "")));
    assert_eq!(wire.next(1, false), Some(Incoming::Opened));
    assert_eq!(wire.next(1, false), None);
    (wire, Server::new())
}

/// What `wire` handed over for connection 1, reported written at once (a
/// fast network).
fn write_out(wire: &mut Wire) -> Vec<u8> {
    let bytes = written(&wire.take_io(), 1);
    wire.written(1, bytes.len());
    bytes
}

/// A frame header, server to client (unmasked): `first` is FIN, RSV and
/// opcode; `len` the payload length it announces.
fn header(first: u8, len: u64) -> Vec<u8> {
    let mut header = vec![first];
    match len {
        0..=125 => header.push(len as u8),
        126..=0xffff => {
            header.push(126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        }
        _ => {
            header.push(127);
            header.extend_from_slice(&len.to_be_bytes());
        }
    }
    header
}

const FIN_BINARY: u8 = 0x82;
const FIN_TEXT: u8 = 0x81;

#[test]
fn it_upgrades_then_carries_binary_messages_both_ways() {
    let mut wire = Wire::default();
    wire.open(1, URL).unwrap();
    wire.take_io();
    wire.connected(1).unwrap();
    let request = written(&wire.take_io(), 1);
    let text = String::from_utf8(request.clone()).unwrap().to_ascii_lowercase();
    // Nothing offered that could change the bytes: no extension, no origin.
    assert!(!text.contains("sec-websocket-extensions"), "{text}");
    assert!(!text.contains("origin:"), "{text}");
    assert!(text.contains("host: 192.168.1.5:7842\r\n"), "{text}");
    // The upgrade and the first message can come in one chunk.
    let mut server = Server::new();
    let mut bytes = Server::upgrade(&request, "");
    bytes.extend(server.say(Message::binary(vec![1, 2, 3])));
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), Some(Incoming::Opened));
    assert_eq!(wire.next(1, false), Some(Incoming::Binary(vec![1, 2, 3])));
    assert_eq!(wire.next(1, false), None);
    wire.send(1, vec![4, 5]).unwrap();
    let heard = server.hear(&written(&wire.take_io(), 1));
    assert_eq!(heard, [Message::binary(vec![4, 5])]);
}

#[test]
fn ipv6_and_names_are_dialled_as_they_are() {
    let mut wire = Wire::default();
    wire.open(1, "ws://[fd00::5]:7842/v1/ws").unwrap();
    wire.open(2, "ws://mac.tail.ts.net:7841/v1/ws").unwrap();
    assert_eq!(
        wire.take_io(),
        [
            Io::Connect { conn: 1, host: "fd00::5".into(), port: 7842 },
            Io::Connect { conn: 2, host: "mac.tail.ts.net".into(), port: 7841 },
        ]
    );
    assert!(wire.open(3, "wss://mac.tail.ts.net/v1/ws").is_err());
    assert!(wire.open(3, "http://mac.tail.ts.net/v1/ws").is_err());
}

#[test]
fn a_frame_past_the_limit_fails_on_its_header_before_any_payload() {
    // Before the Mac proved itself: an opening's size, binary or text.
    for first in [FIN_BINARY, FIN_TEXT] {
        let (mut wire, _) = open();
        wire.feed(1, &header(first, secure::MAX_OPENING as u64 + 1));
        assert_eq!(wire.next(1, false), Some(Incoming::Failed(TOO_BIG.into())));
        // Done with: nothing more is read from it.
        assert!(!wire.feed(1, b"more"));
        assert_eq!(wire.next(1, false), None);
    }
    // Announcing gigabytes is refused the same way, with nothing kept.
    let (mut wire, _) = open();
    wire.feed(1, &header(FIN_BINARY, 1 << 40));
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(TOO_BIG.into())));

    // An opening's size is fine.
    let (mut wire, mut server) = open();
    wire.feed(1, &server.say(Message::binary(vec![0; secure::MAX_OPENING])));
    assert_eq!(wire.next(1, false), Some(Incoming::Binary(vec![0; secure::MAX_OPENING])));

    // Once it did, a sealed frame's size, and no more.
    let (mut wire, mut server) = open();
    wire.feed(1, &server.say(Message::binary(vec![0; secure::MAX_FRAME])));
    assert_eq!(wire.next(1, true), Some(Incoming::Binary(vec![0; secure::MAX_FRAME])));
    wire.feed(1, &header(FIN_BINARY, secure::MAX_FRAME as u64 + 1));
    assert_eq!(wire.next(1, true), Some(Incoming::Failed(TOO_BIG.into())));
}

#[test]
fn a_message_in_fragments_fails_once_they_pass_the_limit() {
    let (mut wire, _) = open();
    // Binary, not final; then continuations, none final.
    let half = secure::MAX_OPENING / 2 + 1;
    let mut bytes = header(0x02, half as u64);
    bytes.extend(vec![0; half]);
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), None);
    let mut bytes = header(0x00, half as u64);
    bytes.extend(vec![0; half]);
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(TOO_BIG.into())));
}

#[test]
fn compression_is_never_accepted() {
    // A reply that agrees to an extension nobody offered.
    let mut wire = Wire::default();
    wire.open(1, URL).unwrap();
    wire.connected(1).unwrap();
    let request = written(&wire.take_io(), 1);
    wire.feed(1, &Server::upgrade(&request, "Sec-WebSocket-Extensions: permessage-deflate\r\n"));
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(EXTENSION.into())));
    // A compressed frame (RSV1 set), on an upgrade that agreed to nothing.
    let (mut wire, _) = open();
    let mut bytes = header(FIN_BINARY | 0x40, 3);
    bytes.extend([1, 2, 3]);
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(EXTENSION.into())));
}

#[test]
fn redirects_and_other_answers_are_never_followed() {
    for status in ["301 Moved Permanently", "302 Found", "307 Temporary Redirect", "200 OK"] {
        let mut wire = Wire::default();
        wire.open(1, URL).unwrap();
        wire.connected(1).unwrap();
        wire.take_io();
        let reply = format!(
            "HTTP/1.1 {status}\r\nLocation: ws://203.0.113.9:80/v1/ws\r\nContent-Length: 0\r\n\r\n"
        );
        wire.feed(1, reply.as_bytes());
        let Some(Incoming::Failed(error)) = wire.next(1, false) else { panic!("{status}") };
        let code = &status[..3];
        assert_eq!(
            error,
            format!("The computer answered with HTTP {code} instead of opening a connection")
        );
        assert!(!error.contains("203.0.113.9") && !error.contains("Found"));
        // Nothing dialled anywhere else.
        assert!(wire.take_io().iter().all(|io| !matches!(io, Io::Connect { .. })), "{status}");
    }
}

#[test]
fn an_endless_reply_header_is_cut_off() {
    let mut wire = Wire::default();
    wire.open(1, URL).unwrap();
    wire.connected(1).unwrap();
    wire.feed(1, b"HTTP/1.1 101 Switching Protocols\r\nX-Pad: ");
    assert_eq!(wire.next(1, false), None);
    let mut failed = None;
    for _ in 0..16 {
        wire.feed(1, &[b'a'; 8 * 1024]);
        if let Some(incoming) = wire.next(1, false) {
            failed = Some(incoming);
            break;
        }
    }
    assert_eq!(failed, Some(Incoming::Failed(TOO_BIG.into())));
}

#[test]
fn pings_are_answered_and_silence_ends_it() {
    let (mut wire, mut server) = open();
    // The server's ping gets a pong, unasked.
    wire.feed(1, &server.say(Message::Ping(vec![9].into())));
    assert_eq!(wire.next(1, true), None);
    let heard = server.hear(&write_out(&mut wire));
    assert_eq!(heard, [Message::Pong(vec![9].into())]);
    // Quiet: ping it. Its pong in between keeps it going.
    wire.idle(1).unwrap();
    let heard = server.hear(&write_out(&mut wire));
    assert!(matches!(heard[..], [Message::Ping(_)]), "{heard:?}");
    wire.feed(1, &server.say(Message::Pong(Default::default())));
    assert_eq!(wire.next(1, true), None);
    wire.idle(1).unwrap();
    write_out(&mut wire);
    // Written, then a whole idle period with nothing back: it's gone.
    wire.idle(1).unwrap();
    assert_eq!(wire.idle(1), Err(SILENT.into()));
    // Not open yet: idling is for the session's own timers to judge.
    let mut wire = Wire::default();
    wire.open(1, URL).unwrap();
    assert_eq!(wire.idle(1), Ok(()));
}

#[test]
fn a_close_from_the_server_is_answered_and_ends_it() {
    let (mut wire, mut server) = open();
    wire.feed(1, &server.say(Message::Close(None)));
    assert_eq!(wire.next(1, true), Some(Incoming::Closed));
    let heard = server.hear(&written(&wire.take_io(), 1));
    assert!(matches!(heard[..], [Message::Close(_)]), "{heard:?}");
    wire.close(1);
    assert_eq!(wire.take_io(), [Io::Close { conn: 1 }]);
    wire.close(1);
    assert_eq!(wire.take_io(), []);
}

#[test]
fn a_burst_of_pings_gets_one_write() {
    let (mut wire, mut server) = open();
    let mut bytes = Vec::new();
    for _ in 0..5000 {
        bytes.extend(server.say(Message::Ping(Default::default())));
    }
    bytes.extend(server.say(Message::binary(vec![1])));
    for _ in 0..5000 {
        bytes.extend(server.say(Message::Ping(vec![7].into())));
    }
    wire.feed(1, &bytes);
    // Read one by one (no recursion, no stack to blow), answered in one
    // write per call, not one per ping.
    assert_eq!(wire.next(1, true), Some(Incoming::Binary(vec![1])));
    let io = wire.take_io();
    assert_eq!(io.len(), 1, "{io:?}");
    assert_eq!(wire.next(1, true), None);
    let io = wire.take_io();
    assert_eq!(io.len(), 1, "{io:?}");
    // The last ping's pong is in it.
    let heard = server.hear(&written(&io, 1));
    assert_eq!(heard.last(), Some(&Message::Pong(vec![7].into())));
}

#[test]
fn pings_before_the_mac_proved_itself_end_it_past_a_few() {
    let (mut wire, mut server) = open();
    let mut bytes = Vec::new();
    for _ in 0..MAX_CONTROL_BEFORE_AUTH {
        bytes.extend(server.say(Message::Ping(Default::default())));
    }
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), None);
    assert_eq!(wire.take_io().len(), 1);
    // The ones after are too many, however they're paced.
    wire.feed(1, &server.say(Message::Ping(Default::default())));
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(TOO_MANY_PINGS.into())));
    // A stream of them in one chunk: refused, with one write at most.
    let (mut wire, mut server) = open();
    let mut bytes = Vec::new();
    for _ in 0..5000 {
        bytes.extend(server.say(Message::Ping(Default::default())));
    }
    wire.feed(1, &bytes);
    assert_eq!(wire.next(1, false), Some(Incoming::Failed(TOO_MANY_PINGS.into())));
    assert!(wire.take_io().len() <= 1);
}

/// The bytes handed over in `io`, all connections.
fn handed(io: &[Io]) -> usize {
    io.iter()
        .map(|io| match io {
            Io::Write { bytes, .. } => bytes.len(),
            _ => 0,
        })
        .sum()
}

#[test]
fn writes_are_paced_by_what_the_platform_has_written() {
    let (mut wire, mut server) = open();
    wire.take_io();
    // 20 MiB in sealed-frame-sized messages, all at once (an upload).
    let count = 20 * 1024 * 1024 / secure::MAX_FRAME + 1;
    for i in 0..count {
        let mut message = vec![0u8; secure::MAX_FRAME];
        message[..8].copy_from_slice(&(i as u64).to_be_bytes());
        wire.send(1, message).unwrap();
    }
    // Only a window's worth is handed over until some is written.
    let mut io = wire.take_io();
    let mut out = handed(&io);
    assert!((WRITE_WINDOW..WRITE_WINDOW + secure::MAX_FRAME + 16).contains(&out), "{out}");
    let mut heard = 0;
    // A slow writer: 100 KiB at a time.
    while !io.is_empty() || out > 0 {
        let bytes = written(&io, 1);
        for message in server.hear(&bytes) {
            let Message::Binary(message) = message else { panic!() };
            assert_eq!(message[..8], (heard as u64).to_be_bytes());
            heard += 1;
        }
        let step = out.min(100 * 1024);
        wire.written(1, step);
        out -= step;
        io = wire.take_io();
        out += handed(&io);
        assert!(out < WRITE_WINDOW + secure::MAX_FRAME + 16, "{out}");
    }
    assert_eq!(heard, count);
}

#[test]
fn a_queue_that_never_drains_has_a_limit() {
    let (mut wire, _) = open();
    let mut sent = 0;
    let result = loop {
        if let Err(error) = wire.send(1, vec![0u8; secure::MAX_FRAME]) {
            break error;
        }
        sent += secure::MAX_FRAME;
        assert!(sent <= MAX_QUEUED + WRITE_WINDOW + secure::MAX_FRAME);
    };
    assert_eq!(result, TOO_MUCH_WAITING);
}

#[test]
fn a_ping_behind_a_slow_upload_waits_for_its_turn_to_be_answered() {
    let (mut wire, mut server) = open();
    // 20 MiB queued, a window of it with the platform.
    let count = 20 * 1024 * 1024 / secure::MAX_FRAME + 1;
    for _ in 0..count {
        wire.send(1, vec![1u8; secure::MAX_FRAME]).unwrap();
    }
    let mut io = wire.take_io();
    let mut out = handed(&io);
    let mut bytes = written(&io, 1);
    // Quiet ticks while it crawls out: the ping goes ahead of what waits,
    // and isn't waited for until it's written, so nothing fails.
    wire.idle(1).unwrap();
    let mut pinged = false;
    let mut heard = 0;
    while out > 0 {
        let step = out.min(64 * 1024);
        for message in server.hear(&bytes.drain(..step).collect::<Vec<_>>()) {
            match message {
                Message::Binary(_) => heard += 1,
                Message::Ping(_) => {
                    // Right after the window that was out, ahead of the rest.
                    assert!(!pinged && heard < count / 2, "{heard}");
                    pinged = true;
                }
                other => panic!("{other:?}"),
            }
        }
        wire.written(1, step);
        out -= step;
        io = wire.take_io();
        out += handed(&io);
        bytes.extend(written(&io, 1));
        if !pinged {
            wire.idle(1).unwrap();
        }
    }
    assert!(pinged);
    assert_eq!(heard, count);
    // Its answer clock starts once it's written.
    wire.idle(1).unwrap();
    assert_eq!(wire.idle(1), Err(SILENT.into()));
}
