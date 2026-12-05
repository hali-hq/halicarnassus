//! The encrypted channel every connection runs in (see the crate's "Security"
//! docs): a Noise `NNpsk0` handshake keyed by the pairing code or the device's
//! token, then every message sealed both ways. Sans-IO: the caller moves the
//! WebSocket frames, this turns them into messages and back.
//!
//! The handshake also fixes a six-digit [`Channel::pairing_code`] by
//! commit-then-reveal (as Bluetooth's numeric comparison does): the app
//! commits to a random nonce in its first message, the host answers with its
//! own, and the app reveals its nonce in its first sealed frame. A man in the
//! middle who knows the pairing code would have to pick its side of each
//! handshake before learning what the code on the other side depends on, so
//! it gets one guess in a million instead of trying keys until the codes
//! match.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest as _, Sha256};

use crate::PROTOCOL;

/// Noise's name for what we run: pre-shared key mixed in first, ephemeral
/// Diffie-Hellman both ways (forward secrecy), ChaCha20-Poly1305, SHA-256.
const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";

/// Mixed into the handshake ahead of the opening's bytes: a handshake for
/// anything else can't be passed off as one of ours.
const PROLOGUE: &[u8] = b"hal-remote/2";

/// The most an opening frame may be: its header and the first handshake
/// message (and the host's reply, or its refusal). This crate only sees
/// frames the WebSocket layer has already put together, so **both sides must
/// cap the WebSocket's message and frame size at this** while reading them,
/// before the other side is proven: the host until the app's Hello is read,
/// the app until the host's reply checks out. Only then raise it, to
/// [`MAX_FRAME`].
pub const MAX_OPENING: usize = 1024;

/// The most one message may be, once put back together from its frames
/// (an image, an upload). Bigger is refused, and the connection with it.
pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// Noise's own limit on a message, tag included.
const NOISE_MAX: usize = 65_535;

/// The most one sealed frame may be: what a WebSocket message carries once
/// the handshake is done. Either side can cap its WebSocket's message and
/// frame size at this from then on.
pub const MAX_FRAME: usize = NOISE_MAX;
const TAG: usize = 16;
/// Plaintext per frame: Noise's limit, less the tag and our flag byte.
const CHUNK: usize = NOISE_MAX - TAG - 1;
/// The flag byte each frame's plaintext starts with.
const MORE: u8 = 0;
const LAST: u8 = 1;
/// The app's first sealed frame: the nonce it committed to.
const REVEAL: u8 = 2;
/// Bytes in each side's pairing-code nonce, and in the app's commitment.
const NONCE: usize = 32;

/// Who the app says it is, in the clear at the start of the opening frame.
/// It holds nothing secret: the host needs it to pick the key, and it is bound
/// into the handshake, so changing it on the way fails the handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opening {
    /// [`PROTOCOL`] when the app was built.
    pub protocol: u32,
    pub auth: Auth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// A paired device, by the id its pairing gave it: the key is its token.
    Device { device_id: String },
    /// Pairing from a [`crate::PairingLink`]: the key is its code.
    Pair,
}

/// What the host sends instead of its handshake reply when it won't go on,
/// as a text frame, then closes. **Unauthenticated**: anything that answers on
/// the Mac's name can send one, so the app shows it but keeps its credentials
/// and keeps retrying (with backoff).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: RefusalReason,
    /// In words fit to show the user.
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// The Mac doesn't know this device (revoked, or another Mac's).
    UnknownDevice,
    /// No pairing code is on offer, or it expired.
    NoPairing,
    /// The app's [`PROTOCOL`] or [`Auth`] kind is one the host doesn't speak.
    Protocol,
    /// Too many connections, or the remote API is off.
    Unavailable,
    #[serde(other)]
    Other,
}

/// Why a frame, message or handshake was refused. Every one ends the
/// connection: once a [`Channel`] returns one, it refuses everything after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Not a frame or message of this protocol.
    Malformed,
    /// The other side doesn't know the secret, or a frame was changed,
    /// replayed, reordered or dropped on the way.
    Authentication,
    /// A frame or message past its limit.
    TooBig,
    /// Something failed on this side (no randomness, Noise's counter ran out).
    Internal,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Malformed => "malformed frame",
            Error::Authentication => "authentication failed",
            Error::TooBig => "message too big",
            Error::Internal => "internal error",
        })
    }
}

impl std::error::Error for Error {}

/// The 32-byte Noise key for a secret (a pairing code or a device token).
/// Both are 128+ random bits, so one hash is enough to stretch it.
fn psk(secret: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"hal-remote/psk/2\0");
    hash.update(secret.as_bytes());
    hash.finalize().into()
}

fn commitment(nonce: &[u8; NONCE]) -> [u8; NONCE] {
    let mut hash = Sha256::new();
    hash.update(b"hal-remote/commit/2\0");
    hash.update(nonce);
    hash.finalize().into()
}

fn random_nonce() -> Result<[u8; NONCE], Error> {
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).map_err(|_| Error::Internal)?;
    Ok(nonce)
}

fn builder<'a>(prologue: &'a [u8], psk: &'a [u8; 32]) -> Result<snow::Builder<'a>, Error> {
    let params = NOISE.parse().map_err(|_| Error::Internal)?;
    snow::Builder::new(params)
        .prologue(prologue)
        .and_then(|b| b.psk(0, psk))
        .map_err(|_| Error::Internal)
}

fn prologue(header: &[u8]) -> Vec<u8> {
    let mut prologue = Vec::with_capacity(PROLOGUE.len() + header.len());
    prologue.extend_from_slice(PROLOGUE);
    prologue.extend_from_slice(header);
    prologue
}

// ---------------------------------------------------------------------------
// The app's side

/// The app's half-done handshake: [`ClientHandshake::start`] gives the opening
/// frame to send, [`ClientHandshake::finish`] takes the host's reply.
pub struct ClientHandshake {
    state: snow::HandshakeState,
    nonce: [u8; NONCE],
}

impl std::fmt::Debug for ClientHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientHandshake { .. }")
    }
}

impl ClientHandshake {
    /// Start one: returns it and the opening frame (binary) to send first.
    /// `secret`: the pairing code for [`Auth::Pair`], the token for
    /// [`Auth::Device`].
    pub fn start(auth: Auth, secret: &str) -> Result<(Self, Vec<u8>), Error> {
        let header = serde_json::to_vec(&Opening { protocol: PROTOCOL, auth })
            .map_err(|_| Error::Internal)?;
        let header_len = u16::try_from(header.len()).map_err(|_| Error::TooBig)?;
        let key = psk(secret);
        let prologue = prologue(&header);
        let mut state = builder(&prologue, &key)?.build_initiator().map_err(|_| Error::Internal)?;
        let nonce = random_nonce()?;
        let mut frame = Vec::with_capacity(2 + header.len() + 96);
        frame.extend_from_slice(&header_len.to_be_bytes());
        frame.extend_from_slice(&header);
        let mut message = [0u8; 128];
        let len =
            state.write_message(&commitment(&nonce), &mut message).map_err(|_| Error::Internal)?;
        frame.extend_from_slice(message.get(..len).ok_or(Error::Internal)?);
        if frame.len() > MAX_OPENING {
            return Err(Error::TooBig);
        }
        Ok((ClientHandshake { state, nonce }, frame))
    }

    /// The host's reply (binary). `Err`: whatever answered doesn't know the
    /// secret, so it isn't the Mac: hang up and send it nothing.
    ///
    /// `Ok`: the channel, and the reveal frame (binary) to send **before
    /// anything else**. The channel's [`Channel::pairing_code`] is ready.
    pub fn finish(mut self, frame: &[u8]) -> Result<(Channel, Vec<u8>), Error> {
        if frame.len() > MAX_OPENING {
            return Err(Error::Malformed);
        }
        let mut payload = [0u8; MAX_OPENING];
        // Reading it is what checks the host knows the key.
        let len =
            self.state.read_message(frame, &mut payload).map_err(|_| Error::Authentication)?;
        let host_nonce: [u8; NONCE] =
            payload.get(..len).and_then(|p| p.try_into().ok()).ok_or(Error::Authentication)?;
        if !self.state.is_handshake_finished() {
            return Err(Error::Authentication);
        }
        let code = comparison_code(self.state.get_handshake_hash(), &self.nonce, &host_nonce);
        let mut channel = Channel::new(self.state, Some(code), None)?;
        let reveal = channel.seal_frame(REVEAL, &self.nonce)?;
        Ok((channel, reveal))
    }
}

/// A text frame the host sent instead of its handshake reply. `None`: not a
/// refusal (treat it as a broken connection).
pub fn read_refusal(text: &str) -> Option<Refusal> {
    serde_json::from_str(text).ok()
}

// ---------------------------------------------------------------------------
// The host's side

/// An opening frame, read but not yet answered: check its protocol and look
/// up the secret its auth names, then [`HostOpening::accept`].
pub struct HostOpening<'a> {
    /// The app's [`PROTOCOL`]: refuse ([`RefusalReason::Protocol`]) one the
    /// host doesn't speak.
    pub protocol: u32,
    /// `None`: an auth kind this host doesn't know (from a newer app): refuse
    /// with [`RefusalReason::Protocol`].
    pub auth: Option<Auth>,
    header: &'a [u8],
    message: &'a [u8],
}

impl std::fmt::Debug for HostOpening<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostOpening")
            .field("protocol", &self.protocol)
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

/// An opening header read loosely, so a newer app's unknown auth kind still
/// gets a refusal rather than a dropped connection.
#[derive(Deserialize)]
struct LooseOpening {
    protocol: u32,
    auth: serde_json::Value,
}

impl<'a> HostOpening<'a> {
    /// Read the app's first frame (binary).
    pub fn read(frame: &'a [u8]) -> Result<Self, Error> {
        if frame.len() > MAX_OPENING {
            return Err(Error::TooBig);
        }
        let (len, rest) = frame.split_first_chunk::<2>().ok_or(Error::Malformed)?;
        let len = usize::from(u16::from_be_bytes(*len));
        let (header, message) = rest.split_at_checked(len).ok_or(Error::Malformed)?;
        let loose: LooseOpening = serde_json::from_slice(header).map_err(|_| Error::Malformed)?;
        let auth = serde_json::from_value(loose.auth).ok();
        Ok(HostOpening { protocol: loose.protocol, auth, header, message })
    }

    /// Answer it, keyed by `secret` (the code on offer or the device's
    /// token). Returns the reply frame (binary) to send and the channel.
    ///
    /// The channel is **not yet proof of the app**: a recorded opening can be
    /// replayed. Only the first message [`Channel::open`] returns shows the
    /// app knows the secret; act on nothing before it. (The host's own
    /// messages are safe to send at once: only that app can read them.)
    ///
    /// **Pairing: use the code up before sending this reply**, atomically,
    /// even if the app never gets further: whoever gets the reply can work
    /// out this connection's pairing code (see the crate's "Pairing" docs).
    pub fn accept(self, secret: &str) -> Result<(Vec<u8>, Channel), Error> {
        let key = psk(secret);
        let prologue = prologue(self.header);
        let mut state = builder(&prologue, &key)?.build_responder().map_err(|_| Error::Internal)?;
        let mut payload = [0u8; MAX_OPENING];
        let len =
            state.read_message(self.message, &mut payload).map_err(|_| Error::Authentication)?;
        let commit: [u8; NONCE] =
            payload.get(..len).and_then(|p| p.try_into().ok()).ok_or(Error::Authentication)?;
        let nonce = random_nonce()?;
        let mut reply = [0u8; 128];
        let len = state.write_message(&nonce, &mut reply).map_err(|_| Error::Internal)?;
        let reply = reply.get(..len).ok_or(Error::Internal)?.to_vec();
        let handshake_hash = state.get_handshake_hash().to_vec();
        let pending = PendingReveal { commit, host_nonce: nonce, handshake_hash };
        Ok((reply, Channel::new(state, None, Some(pending))?))
    }
}

// ---------------------------------------------------------------------------
// The channel

/// Both sides' channel once the handshake is done: [`Channel::seal`] a message
/// into frames to send, [`Channel::open`] frames as they arrive. Frames must
/// go in order and none may be lost: a gap fails the next one, and then the
/// connection must close (reconnecting makes a new channel).
pub struct Channel {
    transport: snow::TransportState,
    pairing_code: Option<String>,
    /// The host's, until the app's reveal arrives.
    pending: Option<PendingReveal>,
    partial: Vec<u8>,
    /// Whole messages bigger than this are skipped, not kept
    /// ([`Channel::skip_messages_over`]).
    skip_over: Option<usize>,
    /// Inside a message being skipped: its bytes so far.
    skipping: Option<usize>,
    /// A message began to be skipped since [`Channel::take_skipped`] last
    /// said so.
    skipped: bool,
    failed: bool,
}

struct PendingReveal {
    commit: [u8; NONCE],
    host_nonce: [u8; NONCE],
    handshake_hash: Vec<u8>,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Channel { .. }")
    }
}

impl Channel {
    fn new(
        state: snow::HandshakeState,
        pairing_code: Option<String>,
        pending: Option<PendingReveal>,
    ) -> Result<Self, Error> {
        let transport = state.into_transport_mode().map_err(|_| Error::Internal)?;
        Ok(Channel {
            transport,
            pairing_code,
            pending,
            partial: Vec::new(),
            skip_over: None,
            skipping: None,
            skipped: false,
            failed: false,
        })
    }

    /// Skip whole messages bigger than `max` from now on (`None`: keep them
    /// all, up to [`MAX_MESSAGE`]): their frames are still opened, one at a
    /// time, so the channel stays in step, but nothing of them is kept once
    /// they pass `max`, and [`Channel::open`] returns no message for them.
    /// For a peer not yet trusted with much (pairing, before the user
    /// compared the codes). Only this side's: nothing changes on the wire.
    pub fn skip_messages_over(&mut self, max: Option<usize>) {
        self.skip_over = max;
    }

    /// Whether a message began to be skipped ([`Channel::skip_messages_over`])
    /// since the last call: said on its first skipped frame, not its last,
    /// so the caller knows at once (it may stop skipping before the rest
    /// arrives; the message is skipped to its end regardless).
    pub fn take_skipped(&mut self) -> bool {
        std::mem::take(&mut self.skipped)
    }

    /// Six digits both ends of this connection get, formatted `"123 456"`:
    /// when pairing, the Mac and the phone show it so the user can see that
    /// the request they're allowing comes from their phone. A man in the
    /// middle can't steer it (see the module docs). The app has it at once;
    /// the host once the app's reveal frame has arrived, i.e. by the time
    /// [`Channel::open`] returns the first message.
    pub fn pairing_code(&self) -> Option<&str> {
        self.pairing_code.as_deref()
    }

    /// One message as frames (binary), to send in this order.
    pub fn seal(&mut self, message: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        if message.len() > MAX_MESSAGE {
            return Err(Error::TooBig);
        }
        let mut frames = Vec::with_capacity(message.len() / CHUNK + 1);
        let mut chunks = message.chunks(CHUNK).peekable();
        loop {
            let chunk = chunks.next().unwrap_or_default();
            let flag = if chunks.peek().is_some() { MORE } else { LAST };
            frames.push(self.seal_frame(flag, chunk)?);
            if flag == LAST {
                return Ok(frames);
            }
        }
    }

    fn seal_frame(&mut self, flag: u8, data: &[u8]) -> Result<Vec<u8>, Error> {
        if self.failed {
            return Err(Error::Authentication);
        }
        let mut plain = Vec::with_capacity(data.len() + 1);
        plain.push(flag);
        plain.extend_from_slice(data);
        let mut frame = vec![0u8; plain.len() + TAG];
        let len = self
            .transport
            .write_message(&plain, &mut frame)
            .map_err(|_| self.fail(Error::Internal))?;
        frame.truncate(len);
        Ok(frame)
    }

    fn fail(&mut self, error: Error) -> Error {
        self.failed = true;
        self.partial = Vec::new();
        self.pending = None;
        error
    }

    /// A frame that arrived. `Some`: it completed a message. Any `Err` means
    /// the connection is done: close it.
    pub fn open(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        if self.failed {
            return Err(Error::Authentication);
        }
        if frame.len() > NOISE_MAX || frame.len() <= TAG {
            return Err(self.fail(Error::Malformed));
        }
        let mut plain = vec![0u8; frame.len()];
        let Ok(len) = self.transport.read_message(frame, &mut plain) else {
            return Err(self.fail(Error::Authentication));
        };
        let Some((&flag, data)) = plain.get(..len).and_then(<[u8]>::split_first) else {
            return Err(self.fail(Error::Malformed));
        };
        if let Some(pending) = self.pending.take() {
            // The host's first frame must be the reveal, matching the commit.
            let nonce: Option<[u8; NONCE]> = data.try_into().ok();
            return match nonce {
                Some(nonce) if flag == REVEAL && commitment(&nonce) == pending.commit => {
                    self.pairing_code =
                        Some(comparison_code(&pending.handshake_hash, &nonce, &pending.host_nonce));
                    Ok(None)
                }
                _ => Err(self.fail(Error::Authentication)),
            };
        }
        if flag != MORE && flag != LAST {
            return Err(self.fail(Error::Malformed));
        }
        let len = self.skipping.unwrap_or(self.partial.len()) + data.len();
        if len > MAX_MESSAGE {
            return Err(self.fail(Error::TooBig));
        }
        if self.skipping.is_some() || self.skip_over.is_some_and(|max| len > max) {
            self.skipped |= self.skipping.is_none();
            self.partial = Vec::new();
            self.skipping = (flag == MORE).then_some(len);
            return Ok(None);
        }
        self.partial.extend_from_slice(data);
        Ok((flag == LAST).then(|| std::mem::take(&mut self.partial)))
    }

    /// [`Channel::seal`] for a value as JSON.
    pub fn seal_json<T: Serialize>(&mut self, value: &T) -> Result<Vec<Vec<u8>>, Error> {
        let json = serde_json::to_vec(value).map_err(|_| Error::Internal)?;
        self.seal(&json)
    }

    /// [`Channel::open`] for a [`crate::ServerMessage`], read with
    /// [`crate::read_server_message`]: a terminal frame part too big for one
    /// is refused before anything in it is decoded. Like
    /// [`Self::open_json`] otherwise.
    pub fn open_server_message(
        &mut self,
        frame: &[u8],
    ) -> Result<Option<crate::ServerMessage>, Error> {
        match self.open(frame)? {
            Some(message) => crate::read_server_message(&message)
                .map(Some)
                .map_err(|_| self.fail(Error::Malformed)),
            None => Ok(None),
        }
    }

    /// [`Channel::open`] for JSON. A message that isn't a `T` is
    /// `Err(Malformed)` and ends the channel like any other error. (The
    /// message types have fallbacks for kinds a newer peer adds, so this
    /// means a broken peer, not a newer one.)
    pub fn open_json<T: DeserializeOwned>(&mut self, frame: &[u8]) -> Result<Option<T>, Error> {
        match self.open(frame)? {
            Some(message) => {
                serde_json::from_slice(&message).map(Some).map_err(|_| self.fail(Error::Malformed))
            }
            None => Ok(None),
        }
    }
}

fn comparison_code(
    handshake_hash: &[u8],
    app_nonce: &[u8; NONCE],
    host_nonce: &[u8; NONCE],
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hal-remote/pairing-code/2\0");
    hash.update(handshake_hash);
    hash.update(app_nonce);
    hash.update(host_nonce);
    let digest: [u8; 32] = hash.finalize().into();
    let (first, _) = digest.split_first_chunk::<4>().unwrap_or((&[0; 4], &[]));
    let n = u32::from_be_bytes(*first) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(
        auth: Auth,
        client_secret: &str,
        host_secret: &str,
    ) -> Result<(Channel, Channel), Error> {
        let (client, opening) = ClientHandshake::start(auth, client_secret)?;
        let read = HostOpening::read(&opening)?;
        let (reply, mut host) = read.accept(host_secret)?;
        let (app, reveal) = client.finish(&reply)?;
        assert_eq!(host.pairing_code(), None);
        assert_eq!(host.open(&reveal)?, None);
        Ok((app, host))
    }

    /// A part of [`crate::term::MAX_PART`] that is mostly plain text fits one
    /// sealed frame. Denser JSON grows when it's wrapped as text (quotes
    /// escaped) and may take two, which is fine: a message may be several
    /// frames.
    #[test]
    fn the_largest_terminal_part_seals_into_one_frame() {
        let message = crate::tests::largest_part_message();
        assert!(message.len() <= CHUNK);
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        let frames = mac.seal(&message).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].len() <= MAX_FRAME);
        assert_eq!(app.open(&frames[0]).unwrap(), Some(message));
    }

    /// At the channel: a message carrying a part past the limit opens as a
    /// message (one string, no typed vectors) and its part never decodes;
    /// the largest real part opens and decodes.
    #[test]
    fn terminal_parts_are_size_checked_as_they_come_off_the_channel() {
        use crate::{Event, ServerMessage, term};
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        let mut open = |message: &[u8]| -> Option<term::TermFrame> {
            let mut opened = None;
            for frame in mac.seal(message).unwrap() {
                opened = app.open_server_message(&frame).unwrap().or(opened);
            }
            match opened {
                Some(ServerMessage::Event(Event::TerminalFrame(part))) => part.decode(),
                other => panic!("not a part: {other:?}"),
            }
        };
        assert!(open(&crate::tests::largest_part_message()).is_some());
        let rows = vec![r#"{"line":0,"text":""}"#; 3000].join(",");
        let part = format!(r#"{{"handle":1,"rev":1,"parts":1,"rows":[{rows}]}}"#);
        assert!(part.len() > term::MAX_PART + term::PART_SLACK);
        let message =
            serde_json::to_vec(&ServerMessage::Event(Event::TerminalFrame(term::TermFramePart {
                handle: 1,
                part,
            })))
            .unwrap();
        assert!(open(&message).is_none());
    }

    /// At the channel, before anything is decoded: a terminal frame's
    /// message too big to be one is refused, whatever it carries (huge or
    /// deep nested values beside the part), and a valid near-limit frame
    /// still reads.
    #[test]
    fn oversized_terminal_frame_messages_are_refused_before_decoding() {
        use crate::{ReadError, read_server_message};
        let envelope = |junk: &str| {
            format!(
                r#"{{"message":"event","event":"terminal_frame","handle":1,"part":"{{}}","junk":{junk}}}"#
            )
            .into_bytes()
        };
        // A wide array of tiny values, which a tagged enum would buffer
        // one by one.
        let wide = envelope(&format!("[{}]", vec!["0"; 4 * crate::MAX_FRAME_MESSAGE].join(",")));
        assert!(matches!(read_server_message(&wide), Err(ReadError::TooBig)));
        // Deep nesting: refused by the reader's depth limit, small or not.
        let deep = envelope(&format!("{}0{}", "[".repeat(5000), "]".repeat(5000)));
        assert!(read_server_message(&deep).is_err());
        let deeper =
            envelope(&format!("{}0{}", "[".repeat(crate::MAX_FRAME_MESSAGE), "]".repeat(10)));
        assert!(read_server_message(&deeper).is_err(), "refused at the depth limit, unbuilt");
        // Through a channel: refused, the channel ends.
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        let mut refused = false;
        for frame in mac.seal(&wide).unwrap() {
            if app.open_server_message(&frame).is_err() {
                refused = true;
            }
        }
        assert!(refused);
        // The largest real part reads.
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        let message = crate::tests::largest_part_message();
        let mut opened = None;
        for frame in mac.seal(&message).unwrap() {
            opened = app.open_server_message(&frame).unwrap().or(opened);
        }
        assert!(matches!(
            opened,
            Some(crate::ServerMessage::Event(crate::Event::TerminalFrame(_)))
        ));
    }

    #[test]
    fn both_sides_end_with_one_channel_and_one_code() {
        let (mut app, mut mac) =
            pair(Auth::Device { device_id: "d1".into() }, "token", "token").unwrap();
        assert!(app.pairing_code().is_some());
        assert_eq!(app.pairing_code(), mac.pairing_code());
        assert_eq!(app.pairing_code().map(str::len), Some(7));
        for message in [&b"hello"[..], b"", &vec![7u8; 3 * CHUNK + 5], &vec![1u8; 2 * CHUNK]] {
            let frames = app.seal(message).unwrap();
            assert_eq!(frames.len(), message.len().div_ceil(CHUNK).max(1));
            let mut got = None;
            for frame in &frames {
                assert!(got.is_none());
                got = mac.open(frame).unwrap();
            }
            assert_eq!(got.as_deref(), Some(message));
        }
        let frames = mac.seal_json(&vec!["back"]).unwrap();
        assert_eq!(app.open_json::<Vec<String>>(&frames[0]).unwrap(), Some(vec!["back".into()]));
    }

    #[test]
    fn a_host_without_the_secret_is_refused_before_the_app_sends_anything() {
        let (client, opening) = ClientHandshake::start(Auth::Pair, "code").unwrap();
        // A host keyed by another secret can't read the opening...
        let read = HostOpening::read(&opening).unwrap();
        assert_eq!(read.accept("guess").unwrap_err(), Error::Authentication);
        // ...and a reply it makes some other way doesn't fool the app.
        let (_, other) = ClientHandshake::start(Auth::Pair, "guess").unwrap();
        let (reply, _) = HostOpening::read(&other).unwrap().accept("guess").unwrap();
        assert_eq!(client.finish(&reply).unwrap_err(), Error::Authentication);
    }

    #[test]
    fn the_host_gets_its_code_only_from_a_reveal_that_matches_the_commitment() {
        let start = || {
            let (client, opening) = ClientHandshake::start(Auth::Pair, "code").unwrap();
            let (reply, mac) = HostOpening::read(&opening).unwrap().accept("code").unwrap();
            let (app, reveal) = client.finish(&reply).unwrap();
            (app, mac, reveal)
        };
        // Skipping the reveal: the first message is refused, not acted on.
        let (mut app, mut mac, _) = start();
        let hello = app.seal(b"hello").unwrap().remove(0);
        assert_eq!(mac.open(&hello).unwrap_err(), Error::Authentication);
        assert_eq!(mac.pairing_code(), None);
        // Revealing another nonce than the one committed to.
        let (mut app, mut mac, _) = start();
        let forged = app.seal_frame(REVEAL, &[0; NONCE]).unwrap();
        assert_eq!(mac.open(&forged).unwrap_err(), Error::Authentication);
        // A reveal sent again later is just a malformed frame.
        let (mut app, mut mac, reveal) = start();
        assert_eq!(mac.open(&reveal).unwrap(), None);
        let again = app.seal_frame(REVEAL, &app_nonce_for_test()).unwrap();
        assert_eq!(mac.open(&again).unwrap_err(), Error::Malformed);
    }

    fn app_nonce_for_test() -> [u8; NONCE] {
        [9; NONCE]
    }

    #[test]
    fn the_code_depends_on_both_nonces_so_neither_side_can_pick_it() {
        let hash = [3u8; 32];
        let base = comparison_code(&hash, &[1; NONCE], &[2; NONCE]);
        assert_ne!(base, comparison_code(&hash, &[0; NONCE], &[2; NONCE]));
        assert_ne!(base, comparison_code(&hash, &[1; NONCE], &[0; NONCE]));
        assert_ne!(base, comparison_code(&[4; 32], &[1; NONCE], &[2; NONCE]));
        // A man in the middle answering the app's opening many times (fresh
        // keys and nonces each time) can't see the app's code: it depends on
        // the app's nonce, which only the reveal shows, after the answer.
        let (_, opening) = ClientHandshake::start(Auth::Pair, "code").unwrap();
        for _ in 0..3 {
            let (_, mac) = HostOpening::read(&opening).unwrap().accept("code").unwrap();
            assert_eq!(mac.pairing_code(), None);
        }
    }

    #[test]
    fn unknown_auth_kinds_and_protocols_can_be_refused_politely() {
        let header = br#"{"protocol":7,"auth":{"passkey":{"id":"x"}}}"#;
        let mut frame = u16::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(header);
        frame.extend_from_slice(&[0; 48]);
        let read = HostOpening::read(&frame).unwrap();
        assert_eq!((read.protocol, read.auth), (7, None));
    }

    #[test]
    fn a_message_that_isnt_json_ends_the_channel() {
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        let bad = app.seal(b"not json").unwrap().remove(0);
        assert_eq!(mac.open_json::<Vec<u8>>(&bad).unwrap_err(), Error::Malformed);
        let good = app.seal_json(&vec![1u8]).unwrap().remove(0);
        assert_eq!(mac.open_json::<Vec<u8>>(&good).unwrap_err(), Error::Authentication);
    }

    #[test]
    fn changing_the_clear_header_fails_the_handshake() {
        let (_, mut opening) =
            ClientHandshake::start(Auth::Device { device_id: "aa".into() }, "t").unwrap();
        // Same length, other device: the prologue no longer matches.
        let at = opening.windows(2).position(|w| w == b"aa").unwrap();
        opening[at] = b'b';
        let read = HostOpening::read(&opening).unwrap();
        assert_eq!(read.auth, Some(Auth::Device { device_id: "ba".into() }));
        assert_eq!(read.accept("t").unwrap_err(), Error::Authentication);
    }

    #[test]
    fn a_replayed_opening_gives_a_channel_nobody_can_use() {
        let (_, opening) =
            ClientHandshake::start(Auth::Device { device_id: "d".into() }, "t").unwrap();
        let (_, mut first) = HostOpening::read(&opening).unwrap().accept("t").unwrap();
        let (_, mut second) = HostOpening::read(&opening).unwrap().accept("t").unwrap();
        // Each reply has a fresh ephemeral key: the two channels differ, and a
        // frame from one doesn't open on the other.
        let frames = first.seal(b"x").unwrap();
        assert_eq!(second.open(&frames[0]).unwrap_err(), Error::Authentication);
    }

    #[test]
    fn tampered_replayed_reordered_or_dropped_frames_end_the_channel() {
        let fresh = || pair(Auth::Device { device_id: "d".into() }, "t", "t").unwrap();

        let (mut app, mut mac) = fresh();
        let mut frame = app.seal(b"run this").unwrap().remove(0);
        frame[3] ^= 1;
        assert_eq!(mac.open(&frame).unwrap_err(), Error::Authentication);
        // And stays ended, even for a good frame.
        let good = app.seal(b"ok").unwrap().remove(0);
        assert_eq!(mac.open(&good).unwrap_err(), Error::Authentication);

        let (mut app, mut mac) = fresh();
        let one = app.seal(b"1").unwrap().remove(0);
        let two = app.seal(b"2").unwrap().remove(0);
        assert_eq!(mac.open(&one).unwrap(), Some(b"1".to_vec()));
        assert_eq!(mac.open(&one).unwrap_err(), Error::Authentication);

        let (mut app, mut mac) = fresh();
        let _one = app.seal(b"1").unwrap().remove(0);
        let two_again = app.seal(b"2").unwrap().remove(0);
        assert_eq!(mac.open(&two_again).unwrap_err(), Error::Authentication);
        drop(two);
    }

    #[test]
    fn sizes_are_bounded() {
        assert!(HostOpening::read(&vec![0u8; MAX_OPENING + 1]).is_err());
        assert!(HostOpening::read(&[0, 9, b'{']).is_err());
        assert!(HostOpening::read(&[]).is_err());
        let (mut app, _) = pair(Auth::Pair, "c", "c").unwrap();
        assert_eq!(app.seal(&vec![0u8; MAX_MESSAGE + 1]).unwrap_err(), Error::TooBig);
    }

    #[test]
    fn messages_past_the_limit_are_refused_while_arriving() {
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        // A peer that never sends a last chunk can't grow our buffer for ever.
        let mut refused = false;
        for _ in 0..=(MAX_MESSAGE / CHUNK + 1) {
            let mut plain = vec![MORE];
            plain.extend_from_slice(&vec![0u8; CHUNK]);
            let mut frame = vec![0u8; plain.len() + TAG];
            let len = app.transport.write_message(&plain, &mut frame).unwrap();
            frame.truncate(len);
            match mac.open(&frame) {
                Ok(None) => {}
                Err(Error::TooBig) => {
                    refused = true;
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(refused);
    }

    #[test]
    fn messages_past_a_skip_limit_are_skipped_frame_by_frame() {
        let (mut app, mut mac) = pair(Auth::Pair, "c", "c").unwrap();
        mac.skip_messages_over(Some(CHUNK + 10));
        // At the limit: kept.
        let frames = app.seal(&vec![7u8; CHUNK + 10]).unwrap();
        assert_eq!(mac.open(&frames[0]).unwrap(), None);
        assert_eq!(mac.open(&frames[1]).unwrap(), Some(vec![7u8; CHUNK + 10]));
        assert!(!mac.take_skipped());
        // Past it: every frame opened, nothing past the limit kept, and it's
        // said once, as soon as it starts. Turning skipping off midway
        // doesn't keep the rest of a message already skipped.
        let frames = app.seal(&vec![7u8; 3 * CHUNK]).unwrap();
        assert_eq!(mac.open(&frames[0]).unwrap(), None);
        assert!(!mac.take_skipped());
        assert_eq!(mac.open(&frames[1]).unwrap(), None);
        assert!(mac.take_skipped());
        mac.skip_messages_over(None);
        for frame in &frames[2..] {
            assert_eq!(mac.open(frame).unwrap(), None);
            assert!(mac.partial.is_empty());
        }
        assert!(!mac.take_skipped());
        mac.skip_messages_over(Some(CHUNK + 10));
        // A short one past the limit in one frame, then the channel goes on.
        mac.skip_messages_over(Some(4));
        assert_eq!(mac.open(&app.seal(b"12345").unwrap()[0]).unwrap(), None);
        assert!(mac.take_skipped());
        mac.skip_messages_over(None);
        assert_eq!(mac.open(&app.seal(b"12345").unwrap()[0]).unwrap(), Some(b"12345".to_vec()));
    }

    #[test]
    fn refusals_read_back_and_tolerate_new_reasons() {
        let text = r#"{"reason":"unknown_device","message":"Pair again"}"#;
        assert_eq!(
            read_refusal(text),
            Some(Refusal { reason: RefusalReason::UnknownDevice, message: "Pair again".into() })
        );
        let newer = r#"{"reason":"something_new","message":"x"}"#;
        assert_eq!(read_refusal(newer).map(|r| r.reason), Some(RefusalReason::Other));
        assert_eq!(read_refusal("garbage"), None);
    }

    #[test]
    fn the_clear_header_holds_no_secret() {
        let (_, opening) = ClientHandshake::start(Auth::Pair, "SECRETCODE").unwrap();
        let (_, opening2) =
            ClientHandshake::start(Auth::Device { device_id: "d".into() }, "SECRETTOKEN").unwrap();
        for frame in [opening, opening2] {
            assert!(!frame.windows(6).any(|w| w == b"SECRET"));
        }
    }
}
