//! The WebSocket under the session, sans IO: the caller moves a plain TCP
//! connection's bytes ([`crate::Action::Connect`],
//! [`crate::Client::on_data`]) and this speaks WebSocket over them, so
//! every limit holds **while** bytes arrive, not after a library has put a
//! whole message together.
//!
//! - Before the Mac has proven itself (its handshake reply checks out), a
//!   frame or message, text included, may be at most
//!   [`secure::MAX_OPENING`]; after, [`secure::MAX_FRAME`] (one sealed
//!   frame). A header announcing more fails the connection before any of its
//!   payload is kept.
//! - No extensions: compression is never offered, and a reply that names an
//!   extension, or a frame with a reserved bit set (a compressed one), fails
//!   the connection.
//! - The upgrade's reply may be 64 KiB at most (tungstenite's own cap on
//!   an HTTP reply), and the connection gets no further until it's whole.
//! - Only a `101 Switching Protocols` opens it. Anything else, a redirect
//!   included, fails it: the connection only ever goes where the session
//!   dialled, an address its checks passed.
//!
//! [tungstenite] does the framing, over an in-memory pipe: the app's bytes go
//! in, what to write comes out. Memory stays bounded because the core reads
//! every message out of each chunk before taking the next one: at most a
//! chunk, plus one frame under its limit, waits in its buffers.
//!
//! Writes are paced: at most [`WRITE_WINDOW`] bytes are with the platform,
//! not yet written, at once ([`crate::Client::on_written`] gives credit
//! back). The rest waits here, up to [`MAX_QUEUED`]. So a big upload over a
//! slow network goes out as fast as the network takes it, and the platform
//! only has to notice writes that stop moving.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};

use hal_remote_proto::secure;
use tungstenite::client::IntoClientRequest as _;
use tungstenite::error::{Error as WsError, ProtocolError};
use tungstenite::handshake::client::{ClientHandshake, Request};
use tungstenite::handshake::{HandshakeError, MidHandshake};
use tungstenite::protocol::{Message, WebSocket, WebSocketConfig};

/// What to tell the user when the Mac sent more than the limit allows.
const TOO_BIG: &str = "The computer sent more than this app accepts";
/// When what answered doesn't speak WebSocket as the Mac does.
const NOT_WEBSOCKET: &str = "What answered isn't the computer's remote access";
/// When the Mac (or whatever answered) offered an extension.
const EXTENSION: &str = "The computer offered compression, which this app never accepts";
/// When the Mac didn't answer the last ping.
const SILENT: &str = "The computer stopped answering";
/// When something sent ping after ping before proving itself.
const TOO_MANY_PINGS: &str = "What answered keeps pinging instead of answering";
/// The most pings and pongs taken before the Mac proved itself. It sends
/// none then (it pings only an open channel), so this is slack.
const MAX_CONTROL_BEFORE_AUTH: u32 = 8;
/// Sending on a socket that isn't open.
const NOT_OPEN: &str = "The connection to the computer isn't open";
/// When more waits to be sent than [`MAX_QUEUED`].
const TOO_MUCH_WAITING: &str = "Too much is waiting to go to the computer";
/// The most bytes handed to the platform and not yet written. A write may
/// take it past this by one message (a sealed frame is at most 64 KiB).
pub const WRITE_WINDOW: usize = 1024 * 1024;
/// The most bytes waiting here for the window to open: two whole messages
/// of the largest size.
const MAX_QUEUED: usize = 2 * secure::MAX_MESSAGE;

/// The fixed texts, for checking how they're worded.
#[cfg(test)]
pub(crate) fn texts() -> Vec<&'static str> {
    vec![TOO_BIG, NOT_WEBSOCKET, EXTENSION, SILENT, NOT_OPEN, TOO_MUCH_WAITING]
}

/// What the platform must do with its TCP connections.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Io {
    /// Open a TCP connection to `host` (a name or an IP, IPv6 without
    /// brackets) on `port`, and report on it as connection `conn`.
    Connect { conn: u64, host: String, port: u16 },
    /// Write these bytes on connection `conn`, in order.
    Write { conn: u64, bytes: Vec<u8> },
    /// Close connection `conn`.
    Close { conn: u64 },
}

/// What a connection said.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    /// The WebSocket is open: the session can start its handshake.
    Opened,
    Binary(Vec<u8>),
    Text(String),
    /// The Mac closed the WebSocket. Its reason isn't kept: it's
    /// unauthenticated text.
    Closed,
    /// The connection broke, or broke a rule: close it. Why, in words of
    /// this app's own.
    Failed(String),
}

/// The bytes between the app and tungstenite: what came in, waiting to be
/// read, and what to write, waiting to go.
#[derive(Debug, Default)]
struct Pipe {
    input: VecDeque<u8>,
    output: Vec<u8>,
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.input.is_empty() {
            // More comes with the next chunk.
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.input.read(buf)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum State {
    /// The TCP connection is being opened.
    Connecting(Request),
    /// The HTTP upgrade is under way.
    Upgrading(MidHandshake<ClientHandshake<Pipe>>),
    Open {
        ws: WebSocket<Pipe>,
        /// Whether the limits are raised (the Mac proved itself).
        secured: bool,
        /// This side's keep-alive ping.
        ping: Ping,
        /// Pings and pongs that came before the Mac proved itself.
        control: u32,
    },
    /// Failed or closed: nothing more is read from it.
    Done,
}

/// Where this side's keep-alive ping stands. Its answer is waited for only
/// once it's written: behind a slow upload it may take a while to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ping {
    /// None out, or something came in since.
    None,
    /// Queued or with the platform: written once [`Outbox::written`]
    /// reaches `end`. (If writes stop moving, the platform gives up on the
    /// connection itself.)
    Sending { end: u64 },
    /// Written; nothing has come in since.
    Written,
    /// Written, and a whole idle period passed since without a word: the
    /// next one ends the connection.
    Waited,
}

/// A connection's writes: what waits for the window, and what's out.
#[derive(Debug, Default)]
struct Outbox {
    queue: VecDeque<Vec<u8>>,
    /// Bytes in `queue`.
    queued: usize,
    /// Bytes handed to the platform and not yet reported written.
    outstanding: usize,
    /// Bytes reported written, ever.
    written: u64,
}

impl Outbox {
    /// Hand over what the window has room for.
    fn pump(&mut self, conn: u64, io: &mut Vec<Io>) {
        while self.outstanding < WRITE_WINDOW {
            let Some(bytes) = self.queue.pop_front() else { return };
            self.queued -= bytes.len();
            self.outstanding += bytes.len();
            io.push(Io::Write { conn, bytes });
        }
    }
}

/// Queue `bytes` to write on `conn`, and hand over what the window allows.
fn queue(
    outboxes: &mut HashMap<u64, Outbox>,
    io: &mut Vec<Io>,
    conn: u64,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let Some(outbox) = outboxes.get_mut(&conn) else { return Ok(()) };
    if bytes.is_empty() {
        return Ok(());
    }
    outbox.queued += bytes.len();
    if outbox.queued > MAX_QUEUED {
        return Err(TOO_MUCH_WAITING.to_owned());
    }
    outbox.queue.push_back(bytes);
    outbox.pump(conn, io);
    Ok(())
}

/// Every connection's WebSocket, by the session's connection id.
#[derive(Default)]
pub(crate) struct Wire {
    sockets: HashMap<u64, State>,
    /// Their writes, by the same id.
    outboxes: HashMap<u64, Outbox>,
    /// What the platform must do, oldest first.
    io: Vec<Io>,
}

/// The limits before the Mac proved itself: no frame or message past the
/// opening's size. No compression either way: tungstenite has none.
fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(secure::MAX_OPENING))
        .max_frame_size(Some(secure::MAX_OPENING))
}

/// Words for a tungstenite error. Never the peer's own text (a status
/// line's reason, a header): anything can answer on the Mac's address.
fn describe(error: &WsError) -> String {
    match error {
        WsError::Capacity(_) | WsError::AttackAttempt => TOO_BIG.to_owned(),
        WsError::Protocol(ProtocolError::NonZeroReservedBits) => EXTENSION.to_owned(),
        WsError::Http(response) => {
            format!(
                "The computer answered with HTTP {} instead of opening a connection",
                response.status().as_u16()
            )
        }
        WsError::Io(error) => format!("The connection broke ({})", error.kind()),
        WsError::ConnectionClosed | WsError::AlreadyClosed => {
            "The computer closed the connection".to_owned()
        }
        _ => NOT_WEBSOCKET.to_owned(),
    }
}

/// Whether tungstenite stopped only for want of bytes.
fn would_block(error: &WsError) -> bool {
    matches!(error, WsError::Io(e) if e.kind() == io::ErrorKind::WouldBlock)
}

impl Wire {
    /// What the platform must do, oldest first.
    pub(crate) fn take_io(&mut self) -> Vec<Io> {
        std::mem::take(&mut self.io)
    }

    /// Open connection `conn` to `url` (a `ws://` URL the session built from
    /// a checked address). `Err`: it can't be dialled, and why.
    pub(crate) fn open(&mut self, conn: u64, url: &str) -> Result<(), String> {
        let request = url.into_client_request().map_err(|_| NOT_WEBSOCKET.to_owned())?;
        let uri = request.uri();
        if uri.scheme_str() != Some("ws") {
            return Err(NOT_WEBSOCKET.to_owned());
        }
        let host = uri.host().ok_or_else(|| NOT_WEBSOCKET.to_owned())?;
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        let port = uri.port_u16().unwrap_or(80);
        self.io.push(Io::Connect { conn, host: host.to_owned(), port });
        self.sockets.insert(conn, State::Connecting(request));
        self.outboxes.insert(conn, Outbox::default());
        Ok(())
    }

    /// The TCP connection is up: ask to upgrade it.
    pub(crate) fn connected(&mut self, conn: u64) -> Result<(), String> {
        let Some(state) = self.sockets.get_mut(&conn) else { return Ok(()) };
        let State::Connecting(request) = std::mem::replace(state, State::Done) else {
            return Ok(());
        };
        let mid = ClientHandshake::start(Pipe::default(), request, Some(config()))
            .map_err(|error| describe(&error))?;
        // Writes the request, then stops for the reply.
        *state = match mid.handshake() {
            Err(HandshakeError::Interrupted(mut mid)) => {
                let bytes = std::mem::take(&mut mid.get_mut().get_mut().output);
                queue(&mut self.outboxes, &mut self.io, conn, bytes)?;
                State::Upgrading(mid)
            }
            Err(HandshakeError::Failure(error)) => return Err(describe(&error)),
            Ok(_) => return Err(NOT_WEBSOCKET.to_owned()),
        };
        Ok(())
    }

    /// Bytes that came in on `conn`; [`Wire::next`] reads them. `false`: no
    /// such connection (any more).
    pub(crate) fn feed(&mut self, conn: u64, bytes: &[u8]) -> bool {
        let pipe = match self.sockets.get_mut(&conn) {
            Some(State::Upgrading(mid)) => mid.get_mut().get_mut(),
            Some(State::Open { ws, ping, .. }) => {
                *ping = Ping::None;
                ws.get_mut()
            }
            _ => return false,
        };
        pipe.input.extend(bytes);
        true
    }

    /// The next thing `conn` said, from the bytes fed so far. `secured`:
    /// the Mac proved itself, so frames up to [`secure::MAX_FRAME`] are
    /// fine from here on. `None`: nothing more until more bytes come.
    pub(crate) fn next(&mut self, conn: u64, secured: bool) -> Option<Incoming> {
        let state = self.sockets.get_mut(&conn)?;
        let incoming = match state {
            State::Upgrading(_) => {
                let State::Upgrading(mid) = std::mem::replace(state, State::Done) else {
                    return None;
                };
                match mid.handshake() {
                    Err(HandshakeError::Interrupted(mid)) => {
                        *state = State::Upgrading(mid);
                        return None;
                    }
                    Err(HandshakeError::Failure(error)) => Incoming::Failed(describe(&error)),
                    // Never offered, so never agreed to (tungstenite doesn't
                    // check this itself).
                    Ok((_, response))
                        if response.headers().contains_key("Sec-WebSocket-Extensions") =>
                    {
                        Incoming::Failed(EXTENSION.to_owned())
                    }
                    Ok((ws, _)) => {
                        *state = State::Open { ws, secured: false, ping: Ping::None, control: 0 };
                        return Some(Incoming::Opened);
                    }
                }
            }
            State::Open { ws, secured: raised, control, .. } => {
                if secured && !*raised {
                    *raised = true;
                    ws.set_config(|config| {
                        config.max_message_size = Some(secure::MAX_FRAME);
                        config.max_frame_size = Some(secure::MAX_FRAME);
                    });
                }
                let incoming = loop {
                    match ws.read() {
                        Ok(Message::Binary(bytes)) => break Some(Incoming::Binary(bytes.into())),
                        Ok(Message::Text(text)) => {
                            break Some(Incoming::Text(text.as_str().to_owned()));
                        }
                        // The Mac sends none before it proved itself: a few
                        // are let through, a stream of them ends it.
                        Ok(Message::Ping(_) | Message::Pong(_)) if !secured => {
                            *control += 1;
                            if *control > MAX_CONTROL_BEFORE_AUTH {
                                break Some(Incoming::Failed(TOO_MANY_PINGS.to_owned()));
                            }
                        }
                        Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                        Ok(Message::Close(_)) => break Some(Incoming::Closed),
                        Err(error) if would_block(&error) => break None,
                        Err(error) => break Some(Incoming::Failed(describe(&error))),
                    }
                };
                // Pongs and the reply to a close go out together, once per
                // call however many pings came: one write, not one each.
                // The pipe never refuses a write, so this fails only once
                // the socket is closed, which `read` already said.
                let _ = ws.flush();
                let bytes = std::mem::take(&mut ws.get_mut().output);
                if let Err(error) = queue(&mut self.outboxes, &mut self.io, conn, bytes) {
                    *state = State::Done;
                    return Some(Incoming::Failed(error));
                }
                match incoming? {
                    incoming @ (Incoming::Binary(_) | Incoming::Text(_)) => return Some(incoming),
                    incoming => incoming,
                }
            }
            State::Connecting(_) | State::Done => return None,
        };
        *state = State::Done;
        Some(incoming)
    }

    /// Send a binary message on `conn`.
    pub(crate) fn send(&mut self, conn: u64, message: Vec<u8>) -> Result<(), String> {
        match self.sockets.get_mut(&conn) {
            Some(State::Open { ws, .. }) => {
                ws.send(Message::binary(message)).map_err(|error| describe(&error))?;
                let bytes = std::mem::take(&mut ws.get_mut().output);
                queue(&mut self.outboxes, &mut self.io, conn, bytes)
            }
            // Closed by now: the session hears so separately.
            None | Some(State::Done) => Ok(()),
            Some(State::Connecting(_) | State::Upgrading(_)) => Err(NOT_OPEN.to_owned()),
        }
    }

    /// Nothing came in on `conn` for a while: ping it, or fail it if its
    /// ping was written a whole idle period ago and nothing came back.
    pub(crate) fn idle(&mut self, conn: u64) -> Result<(), String> {
        let Some(State::Open { ws, ping, .. }) = self.sockets.get_mut(&conn) else {
            return Ok(());
        };
        let Some(outbox) = self.outboxes.get_mut(&conn) else { return Ok(()) };
        match *ping {
            Ping::None => {
                ws.send(Message::Ping(Default::default())).map_err(|error| describe(&error))?;
                let bytes = std::mem::take(&mut ws.get_mut().output);
                // Ahead of what waits (an upload, say), behind what the
                // platform has: between whole frames, so sealed frames keep
                // their order.
                let end = outbox.written + (outbox.outstanding + bytes.len()) as u64;
                outbox.queued += bytes.len();
                outbox.queue.push_front(bytes);
                outbox.pump(conn, &mut self.io);
                *ping = Ping::Sending { end };
            }
            Ping::Sending { .. } => {}
            Ping::Written => *ping = Ping::Waited,
            Ping::Waited => return Err(SILENT.to_owned()),
        }
        Ok(())
    }

    /// The platform wrote `bytes` of what it was handed on `conn`: hand
    /// over more, as far as the window allows.
    pub(crate) fn written(&mut self, conn: u64, bytes: usize) {
        let Some(outbox) = self.outboxes.get_mut(&conn) else { return };
        outbox.outstanding = outbox.outstanding.saturating_sub(bytes);
        outbox.written += bytes as u64;
        if let Some(State::Open { ping, .. }) = self.sockets.get_mut(&conn)
            && let Ping::Sending { end } = *ping
            && outbox.written >= end
        {
            *ping = Ping::Written;
        }
        outbox.pump(conn, &mut self.io);
    }

    /// Close `conn` (the platform too) and forget it, if it's open.
    pub(crate) fn close(&mut self, conn: u64) {
        self.outboxes.remove(&conn);
        if self.sockets.remove(&conn).is_some() {
            self.io.push(Io::Close { conn });
        }
    }

    /// The platform says `conn` closed: forget it.
    pub(crate) fn closed(&mut self, conn: u64) {
        self.outboxes.remove(&conn);
        self.sockets.remove(&conn);
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
pub(crate) mod tests;
