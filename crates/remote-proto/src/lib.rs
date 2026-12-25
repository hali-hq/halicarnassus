//! What Halicarnassus (the host) and its mobile apps say to each other.
//!
//! The host serves this, and the mobile core (`mobile/core`) speaks it, so the
//! two sides share these types and can't drift apart. They're the wire's own
//! shapes, not the host's stored ones: changing how threads are saved mustn't
//! break a phone app built earlier.
//!
//! # Transport
//!
//! - **One WebSocket per app**, at `ws://<address>/v1/ws`, by either of two
//!   paths (see "Paths"). Plain `ws://` on purpose: the security is end to
//!   end, in the frames themselves (below), and needs no certificates.
//! - **Binary frames**, each a piece of a sealed message (see [`secure`]). A
//!   message is one JSON [`ClientMessage`] up or [`ServerMessage`] down.
//!   Requests carry an `id` the reply repeats; events have none.
//!
//! # Paths
//!
//! A Mac offers one or both; the [`PairingLink`] and every [`Welcome`] say
//! which, and the app keeps them up to date.
//!
//! - **Tailscale:** `<mac>.<tailnet>.ts.net:<port>`. The host listens on a
//!   private local socket and manages a `tailscale serve --http` entry that
//!   forwards to it, so only the tailnet reaches it, and the host also checks
//!   the Tailscale login is the Mac owner's. Works wherever the phone has
//!   Tailscale on.
//! - **Local network** (off until the user turns it on): the host listens on
//!   the LAN and advertises itself with Bonjour (mDNS) as [`MDNS_SERVICE`],
//!   with its [`Welcome::mac_id`] in the TXT record under [`MDNS_ID_KEY`]. The
//!   app browses for that service, takes the instance whose id is its Mac's,
//!   and connects to the resolved address if [`lan_addr_ok`] accepts it,
//!   falling back to the last address it knew (from the link or a Welcome).
//!   No Tailscale needed; works only on the same network.
//!
//! When both work, the app prefers the local network (no relay), and moves
//! between them as the phone's network changes; when neither does, it shows
//! the Mac as unreachable and keeps trying.
//!
//! The host accepts local-network connections only from private, unique-local
//! or link-local addresses (never Tailscale's own `100.64/10` or
//! `fd7a:115c:a1e0::/48`, which the Tailscale path covers with its login
//! check), and never advertises one of Tailscale's addresses as its LAN one.
//!
//! On the local network anyone on it can reach the handshake, and mDNS
//! answers can be forged. Neither gets anyone in: an impostor fails the
//! handshake below (the app shows it as not its Mac and keeps looking), and
//! the host's pre-handshake limits (size, time, connection count) apply to
//! every listener. What the LAN path doesn't have is Tailscale's login check.
//!
//! # Security
//!
//! Every connection runs in a Noise channel ([`secure`]: `NNpsk0`,
//! X25519, ChaCha20-Poly1305, SHA-256) keyed by a secret both sides already
//! have: the pairing code when pairing, the device's token after. So:
//!
//! - **Neither secret crosses the wire in the clear**, and nothing about
//!   them can be learned from what does (both are 128+ random bits). The
//!   pairing code never crosses it at all; the token crosses once, sealed, in
//!   the Welcome that pairs.
//! - **Everything after the handshake is encrypted and authenticated**, both
//!   ways, with keys fresh to the connection (forward secrecy). Something in
//!   the middle (a hostile network answering for the Mac's name while the
//!   phone has Tailscale off, a relay, a compromised tailnet device) can't
//!   read, change, replay, reorder or inject a frame, nor take over a
//!   connection after it starts. Any failure closes the connection.
//! - **The host proves itself first.** The app learns whether it's talking
//!   to its Mac from the host's handshake reply, and sends nothing but the
//!   opening frame to anything else.
//!
//! The steps:
//!
//! 1. App: the opening frame ([`secure::ClientHandshake::start`]): in the
//!    clear, the [`secure::Opening`] (protocol, and the device id or "pairing",
//!    nothing secret), then the first Noise message.
//! 2. Host: looks up the secret, answers with the second Noise message
//!    ([`secure::HostOpening::accept`]), or with a [`secure::Refusal`] text
//!    frame and closes. A refusal is unauthenticated: the app shows it and
//!    retries with backoff, but never forgets its credentials over one.
//! 3. App: checks the reply ([`secure::ClientHandshake::finish`]) and hangs up
//!    if it fails. Then sends the reveal frame `finish` gives it, and
//!    [`Request::Hello`], both sealed.
//! 4. Host: acts on nothing before that Hello, the first message
//!    [`secure::Channel::open`] returns (it takes the reveal itself), which
//!    proves the app knows the secret. It answers [`Response::Welcome`], or an
//!    error reply and closes. Any request before the Hello is refused.
//!
//! **Pairing.** Settings on the Mac shows a QR code with a [`PairingLink`]
//! (the address and a one-time code that expires). The app scans it with its
//! own scanner, connects with [`secure::Auth::Pair`] and sends a Hello with
//! its `device_name`. Both sides then show the channel's
//! [`secure::Channel::pairing_code`], six digits fixed by commit-then-reveal
//! so a man in the middle who knows the code can't make them match; the Mac
//! asks "Pair 'Pixel 9'?" and the user checks the digits match and clicks
//! Allow. **The app confirms too**: it accepts a pairing Welcome only after
//! the user has tapped "Codes match" on the phone. Otherwise a man in the
//! middle who knows the code could skip the comparison by sending the phone a
//! Welcome of its own. Only then does
//! the Welcome carry a new `device_id` and `token` for the app to keep
//! (Keystore/Keychain). **The code is used up the moment the host answers a
//! pairing opening with it** (whatever happens next: the app hangs up, the
//! user denies, it times out), not at the Hello. Otherwise a man in the middle
//! who knows the code could open connection after connection to the Mac, read
//! each one's code from the host's reply (it holds both nonces by then) and
//! hang up until one matches the code its own phone leg shows. Used up at the
//! reply, it gets one guess in a million. The price: replaying a recorded
//! opening burns the code, and the user shows a new QR. An app whose pairing
//! connection drops must ask for a new QR rather than retry with the code. The user can revoke a device in Settings, which
//! also closes its connections.
//!
//! # Keeping up
//!
//! After the hello, a [`Mode::Full`] connection gets [`Event::Projects`] and an
//! [`Event::Thread`] for every thread, then those again whenever they change.
//! [`Request::OpenThread`] returns the end of a transcript and subscribes to
//! that thread's [`Event::Items`] until [`Request::CloseThread`]. A
//! [`Mode::Notifications`] connection gets only [`Event::Notify`]: it's what a
//! phone keeps open in the background.
//!
//! The connection drops when the Mac sleeps, the network changes or the app
//! restarts in place. The app reconnects with backoff, says hello again and
//! reopens the threads it shows: everything it gets then replaces what it had.
//!
//! # Plugin views
//!
//! Plugins keep running on the Mac. [`Request::MountView`] asks the Mac to
//! show a plugin panel for this connection: it renders it as it would in its
//! window, converts the tree to [`view`]'s schema and sends it as
//! [`Event::View`] (whole, whenever it changes), with the vector scenes it
//! names as [`Event::Scene`]. Taps come back as [`Request::ViewAction`]; the
//! Mac takes only actions it sent. Effects meant for the screen they came
//! from come back as events ([`Event::CopyText`]). [`Event::Catalog`] says
//! which fenced code block languages a plugin draws, and which panels have a
//! phone layout and where it goes ([`PanelScope`]: the app, a project or a
//! thread); a panel mounts with the project or thread it's shown for. Views
//! live as long as the connection: after a reconnect the app mounts them
//! again.
//!
//! Interactive panels: text inputs send their text ([`Request::ViewInput`]),
//! lists their rows on request ([`Request::ListRows`], [`Event::ListRows`]),
//! terminals and files their content on request ([`Request::TerminalScreen`],
//! [`Request::FileLines`]); a view's commands come as [`Event::ViewCommands`]
//! and run with [`Request::ViewCommand`]. What a phone's tap starts that
//! belongs on the phone comes back as events: [`Event::OpenThread`],
//! [`Event::OpenUrl`] for a web page, and
//! [`Event::CapabilityRefused`] for a capability only the Mac can grant.
//!
//! # Features
//!
//! A client may ask for more than the base protocol in its hello
//! ([`Request::Hello::features`]); the Mac grants those it knows
//! ([`Welcome::features`]) and keeps to them **for that connection
//! only**: an older phone on the same Mac gets exactly what it got before.
//!
//! - [`Feature::RichItems`]: every item it's sent (an open, earlier items,
//!   live [`Event::Items`]) carries [`Item::meta`]: its revision, how its
//!   row reads collapsed, its status, a short preview, who sent it, its
//!   turn, what detail there is to fetch, and a message's tags.
//! - [`Feature::ItemDetail`]: [`Request::ItemDetail`] reads an item's full
//!   tool input, output or subagent steps, in chunks of at most
//!   [`DETAIL_CHUNK`] bytes, [`MAX_DETAIL`] at most in all.
//! - [`Feature::SeenApart`]: [`Request::OpenThread`] only subscribes; the
//!   client says when the user looked with [`Request::MarkSeen`]. Without
//!   it, opening a thread marks it seen, as it always has.
//! - [`Feature::AllAlerts`]: [`Event::Notify`] for every finished turn and
//!   pending prompt, the host's own user at it or not: another computer
//!   decides itself whether to show one. Without it, the host keeps back
//!   alerts for turns not sent from that device while its user had input
//!   in the last two minutes.
//! - [`Feature::Computer`]: the client says it is another computer running
//!   Halicarnassus, not a phone. Messages it sends are labelled as coming
//!   from Halicarnassus on it, and turns it sent don't alert phones. An
//!   older host doesn't know it and treats the client as a phone.
//! - [`Feature::DesktopViews`]: the host's own desktop panels, drawn by it
//!   for this computer: a computer catalog, desktop mounts, view keys and
//!   the events for what their effects open on the client. Granted to
//!   every device paired as a computer; never to a phone. An older host
//!   never grants it, which is how a client tells one apart.
//! - [`Feature::TerminalInput`]: interactive terminals ([`term`]): attach
//!   to a terminal a desktop view shows, follow its screen as frames and
//!   type into it. Only with [`Feature::DesktopViews`].
//! - [`Feature::TerminalCreate`]: open a new terminal on the host
//!   ([`Request::TerminalCreate`]). Only with [`Feature::TerminalInput`].
//! - [`Feature::TerminalClose`]: closing a terminal's last view ends its
//!   shell on the host ([`Request::TerminalClose`]). Only with
//!   [`Feature::TerminalInput`].
//! - [`Feature::DesktopEvents`]: payload events for a desktop view: hover,
//!   slider stops, split sizes, drops and intercepted text input keys. The
//!   view's trees and behaviour offers carry what the client needs to send
//!   them. Granted only together with [`Feature::DesktopViews`].
//! - [`Feature::ThreadArchive`]: the archive beyond a plain list: pages of
//!   it scoped to a project, an archived thread's transcript read without
//!   restoring it, archiving, restoring and deleting from the client, and
//!   [`Event::ArchivedChanged`]. Granted to phones and computers alike.
//! - [`Feature::Projectless`]: conversations with no project. The "No
//!   project" group comes in [`Event::Projects`] as a [`Project`] with
//!   [`Project::projectless`] set and [`PROJECTLESS_KEY`] for a path, its
//!   threads name that key as their [`ThreadSummary::project`], and
//!   [`NewThread::projectless`] starts one. Without it the host sends none
//!   of them (live, archived or as alerts) and refuses their ids, as an
//!   older host does.
//! - [`Feature::HalCommands`]: the client's agents run `hal` commands here
//!   ([`Request::Hal`]: `thread`, `models` and the project list), and a
//!   thread here replies to the client's thread that wrote to it
//!   ([`Event::ThreadMessage`], answered with
//!   [`Request::ThreadMessageResult`]). Only with [`Feature::DesktopViews`].
//! - [`Feature::SecretRequests`]: the client shows a thread's
//!   [`ThreadSummary::secret_requests`] as a password box and answers with
//!   [`Request::AnswerSecret`]. A client without it is told only to update
//!   the app or answer on the desktop.
//! - [`Feature::Completion`]: the composer's `/` and `@` lists, as the host
//!   makes them for its own composer ([`Request::Commands`],
//!   [`Request::SearchFiles`]).
//! - [`Feature::ThreadOps`]: [`Request::ThreadOp`] renames, forks, moves to
//!   the background, stops a background task or sends a queued message
//!   now, and items carry [`ItemMeta::forkable`].
//! - [`Feature::Approvals`]: the host's approval cards
//!   ([`Event::Approvals`], answered with [`Request::AnswerApproval`]) and
//!   its own notifications ([`Event::AppNotifications`], acted on with
//!   [`Request::NotificationAction`]).
//! - [`Feature::Projects`]: the client adds and removes project folders
//!   here ([`Request::AddProject`], [`Request::RemoveProject`]), as
//!   `hal project add|remove` does.
//! - [`Feature::Documents`]: the PDFs a tool call showed
//!   ([`Tool::documents`]), served whole with [`Request::Document`].
//! - [`Feature::Mentions`]: issue search and selected thread and issue ranges
//!   on sends. Never send selections to a peer that has not granted this.
//! - [`Feature::Roles`]: a new thread starts as a role of the host's
//!   Orchestrator plugin ([`NewThread::role`]). Never send a role to a peer
//!   that has not granted this.
//! - [`Feature::ThreadsListed`]: [`Event::ThreadsListed`] follows the last
//!   [`Event::Thread`] a full connection's start sends, so the client drops
//!   the threads it held that weren't sent again.
//!
//! # Archived threads
//!
//! An archived thread is out of the live list ([`Event::ThreadRemoved`]),
//! but its transcript is kept. Each time a thread is archived its entry
//! gets a new [`ThreadSummary::archive_gen`], which no later archiving of
//! the same thread reuses: every request about an archived thread names
//! the generation it was listed with, and the host refuses one that's no
//! longer the thread's (it was restored, and maybe archived again since),
//! so a client acting on an old list can't restore or delete the wrong
//! copy. Reading an archived transcript never subscribes the connection
//! to it or marks it seen, and a pending prompt in it reads as denied.
//!
//! A client that shows archived threads under the ones that started them
//! asks for them by conversation ([`Request::Archived`]'s `families`), as
//! pages of single threads would part them. A conversation is an archived
//! thread whose parent isn't archived in the same project, with everything
//! archived under it. An older host answers without
//! [`Response::Archived`]'s `total`, with a page of single threads.
//!
//! # Compatibility
//!
//! [`PROTOCOL`] goes up only for changes an older peer would misread. New
//! request kinds, events and optional fields don't bump it: a peer ignores
//! events it doesn't know ([`Event::Unknown`]) and fields it doesn't know, and
//! answers a request it doesn't know with an error reply.

use serde::{Deserialize, Serialize};

mod archive;
mod rich;
pub mod secure;
pub mod term;
pub mod view;

pub use archive::{ArchivedNode, Families, FamiliesAsked, archived_families};
pub use rich::{
    DETAIL_CHUNK, DetailChunk, DetailPart, DetailRequest, Feature, ItemMeta, ItemStatus,
    MAX_DETAIL, PREVIEW_LIMIT, SenderInfo, SubStep, SubStepStatus, ToolMeta, TurnEndMeta, preview,
};

pub use view::{
    Behaviours, Catalog, DropEdge, EntryOffer, FenceClaim, FormFactor, InputEvent, KeyOffer,
    LinkOffer, LinkOrigin, ListDropOffer, ListRow, PanelOffer, PanelScope, SliderOffer,
    VectorScene, ViewCommand, ViewNode, ViewerOffer, link_matches, link_pattern_ok,
};

/// The protocol version both sides must speak. See "Compatibility" above.
pub const PROTOCOL: u32 = 2;

/// The error a host answers a [`Request::Send`] or [`Request::NewThread`]
/// with when an [`Upload`] it names is gone (a host drops what a device
/// uploaded when its connections do): nothing ran, so a client may upload
/// again and send with a new op. Matched exactly: don't reword it.
pub const UPLOAD_LOST: &str = "An image didn't make it to the Mac: attach it again.";

/// Display text for [`UPLOAD_LOST`], whose wire value older clients match exactly.
pub const UPLOAD_LOST_MESSAGE: &str = "An image didn't reach the computer. Attach it again.";

/// Why a computer whose Orchestrator plugin is off starts no thread as a
/// role ([`NewThread::role`]): the host's answer, and what a client that
/// already knows ([`Project::orchestrate`]) says without asking.
pub const ROLES_OFF: &str = "Roles need the Orchestrator plugin on that computer, which isn't on \
                             there. Turn it on in that computer's Settings → Plugins.";

/// The most views one connection may mount at once.
pub const MAX_VIEWS: usize = 64;

/// How deep panels may mount panels on a phone ([`SlotOf`]): a view in a
/// slot has this many views around it at most.
pub const MAX_SLOT_DEPTH: usize = 4;

/// Which slot of which view a mounted view fills ([`Request::MountView`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotOf {
    /// The parent view's handle on this connection.
    pub parent: u64,
    /// The slot's id in the parent's tree.
    pub id: String,
}

/// The largest view tree the Mac sends a phone, as the JSON of the
/// [`Event::View`] message: a bigger one ends the view with
/// [`Event::ViewGone`]. A paired computer's desktop view goes up to the
/// channel's own ceiling ([`secure::MAX_MESSAGE`]). Also the size of each
/// [`Event::ListRows`] batch, for both.
pub const MAX_TREE_BYTES: usize = 1 << 20;

/// The largest vector scene the Mac sends a phone, as the JSON of the
/// [`Event::Scene`] message: a bigger one ends the view too. A desktop
/// view's go up to [`secure::MAX_MESSAGE`].
pub const MAX_SCENE_BYTES: usize = 4 << 20;

/// The most rows one [`Request::ListRows`] asks for.
pub const MAX_ROWS_ASKED: usize = 64;

/// The most rows of one lazy list a host keeps for a view: the ones most
/// recently asked for ([`Request::ListRows`]). It renders and sends again
/// only those when the plugin is rebuilt, and older ones stop being
/// clickable, so a client keeps no more than this many per list either
/// and asks again for a row it dropped.
pub const MAX_ROWS_HELD: usize = 256;

/// The most lines one [`Request::FileLines`] asks for.
pub const MAX_FILE_LINES: u32 = 500;

/// The most archived threads one [`Request::Archived`] page holds, and the
/// most conversations. A page by conversation (`families`) holds whole ones
/// only: it ends before one that would take it past this many threads, but
/// always holds one, so a conversation larger than this comes on a page of
/// its own, whole. So a page can have fewer conversations than its `limit`
/// and not be the last ([`Response::Archived`]'s `has_more`): the next
/// `offset` is this one plus the conversations it has, those of its threads
/// whose parent isn't on it.
pub const MAX_ARCHIVED_PAGE: u32 = 200;

/// The "No project" group's [`Project::path`], and so the
/// [`ThreadSummary::project`] of its threads ([`Feature::Projectless`]).
/// A key, not a folder: no absolute path looks like it, and a host never
/// takes it as a [`NewThread::cwd`], a terminal's or a panel's project.
pub const PROJECTLESS_KEY: &str = "hal:no-project";

/// [`Request::ArchiveThread`]'s error for a thread running a turn or
/// waiting on a prompt: ask the user, then send it again with `force`.
pub const ARCHIVE_BUSY: &str =
    "The thread is busy. Archiving it stops it: confirm to archive it anyway.";

/// The WebSocket's path on the host.
pub const WS_PATH: &str = "/v1/ws";

/// The Bonjour (mDNS / DNS-SD) service type a Mac advertises its
/// local-network listener as. See "Paths".
pub const MDNS_SERVICE: &str = "_halicarnassus._tcp";

/// The TXT record key holding the advertising Mac's [`Welcome::mac_id`].
pub const MDNS_ID_KEY: &str = "id";

// ---------------------------------------------------------------------------
// Envelopes

/// App → host: a request with the id its reply will carry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientMessage {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// The most a message carrying a terminal frame part may be: the part's
/// limit, its JSON escaped as text (each byte at most two), and room for
/// the envelope.
pub const MAX_FRAME_MESSAGE: usize = 2 * (term::MAX_PART + term::PART_SLACK) + 1024;

/// Why a message wasn't read ([`read_server_message`]).
#[derive(Debug)]
pub enum ReadError {
    /// A terminal frame part's message past [`MAX_FRAME_MESSAGE`]: refused
    /// before anything in it was decoded.
    TooBig,
    Json(serde_json::Error),
}

/// Fast prefix check (linear in the first key/value tokens): returns `true`
/// only when `bytes` begins with a literal JSON object whose leading
/// `"message"` tag is `"reply"`, or `"event"` immediately followed by a
/// literal (unescaped) `"event"` tag other than `"terminal_frame"`. Any other
/// shape (reordered keys, unicode escapes, or `"terminal_frame"`) returns
/// `false` so [`read_server_message`] falls back to the zero-buffer tag
/// pre-scan.
fn is_definitely_not_terminal_frame(bytes: &[u8]) -> bool {
    fn skip_ws(b: &[u8]) -> &[u8] {
        let i =
            b.iter().position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n')).unwrap_or(b.len());
        &b[i..]
    }
    fn take_simple_str(b: &[u8]) -> Option<(&[u8], &[u8])> {
        let b = skip_ws(b).strip_prefix(b"\"")?;
        let end = b.iter().position(|&c| c == b'"' || c == b'\\' || c < 0x20)?;
        if b[end] != b'"' {
            return None;
        }
        Some((&b[..end], &b[end + 1..]))
    }
    fn take_colon(b: &[u8]) -> Option<&[u8]> {
        skip_ws(b).strip_prefix(b":")
    }
    let Some(rest) = skip_ws(bytes).strip_prefix(b"{") else { return false };
    let Some((k1, rest)) = take_simple_str(rest) else { return false };
    if k1 != b"message" {
        return false;
    }
    let Some(rest) = take_colon(rest) else { return false };
    let Some((v1, rest)) = take_simple_str(rest) else { return false };
    let rest = skip_ws(rest);
    if v1 == b"reply" {
        return matches!(rest.first(), Some(b',' | b'}'));
    }
    if v1 != b"event" {
        return false;
    }
    let Some(rest) = rest.strip_prefix(b",") else { return false };
    let Some((k2, rest)) = take_simple_str(rest) else { return false };
    if k2 != b"event" {
        return false;
    }
    let Some(rest) = take_colon(rest) else { return false };
    let Some((v2, rest)) = take_simple_str(rest) else { return false };
    v2 != b"terminal_frame" && matches!(skip_ws(rest).first(), Some(b',' | b'}'))
}

/// A [`ServerMessage`] from its JSON. Messages past [`MAX_FRAME_MESSAGE`]
/// first run [`is_definitely_not_terminal_frame`]; when the prefix cannot rule
/// out a terminal frame, its tags are looked at first with nothing else built
/// (every other value skipped as it's read), so a terminal frame part's
/// message too big to be one is refused before decoding would buffer its
/// contents (a tagged enum's are, whole).
pub fn read_server_message(bytes: &[u8]) -> Result<ServerMessage, ReadError> {
    /// Just the tags; any other field is skipped, allocating nothing.
    #[derive(Deserialize)]
    struct Tags<'a> {
        #[serde(borrow, default)]
        message: Option<std::borrow::Cow<'a, str>>,
        #[serde(borrow, default)]
        event: Option<std::borrow::Cow<'a, str>>,
    }
    // Small enough for any message: read once.
    if bytes.len() <= MAX_FRAME_MESSAGE {
        return serde_json::from_slice(bytes).map_err(ReadError::Json);
    }
    if !is_definitely_not_terminal_frame(bytes) {
        let tags: Tags<'_> = serde_json::from_slice(bytes).map_err(ReadError::Json)?;
        if tags.message.as_deref() == Some("event")
            && tags.event.as_deref() == Some("terminal_frame")
        {
            return Err(ReadError::TooBig);
        }
    }
    let msg: ServerMessage = serde_json::from_slice(bytes).map_err(ReadError::Json)?;
    if matches!(msg, ServerMessage::Event(Event::TerminalFrame(_))) {
        return Err(ReadError::TooBig);
    }
    Ok(msg)
}

/// Host → app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The answer to the request with that id.
    Reply {
        id: u64,
        #[serde(flatten)]
        result: ReplyResult,
    },
    /// Something changed. Not an answer to anything.
    Event(Event),
}

/// A reply's outcome: `{"ok": …}` or `{"error": "…"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyResult {
    Ok(Response),
    /// What went wrong, in words fit to show the user.
    Error(String),
}

// ---------------------------------------------------------------------------
// Requests

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    /// The first message on every channel (see "Security"). Answered with
    /// [`Response::Welcome`]. `device_name`: when pairing, what Settings will
    /// show and ask about ("Pixel 9").
    Hello {
        protocol: u32,
        mode: Mode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
        /// What this client asks for beyond the base protocol (see
        /// "Features"). An older app sends none; the [`Welcome::features`]
        /// says which were granted.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<Feature>,
    },
    /// The models a new thread can use. Answered with [`Response::Models`].
    Models {
        /// The folder the new thread will work in: its project's own default
        /// model, if it has one, is the one marked [`Model::default`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Archived threads, most recently archived first, optionally matching a
    /// query (title, first message or project). Answered with
    /// [`Response::Archived`].
    ///
    /// With [`Feature::ThreadArchive`] the client may also scope it and
    /// page through it; an older host ignores those fields and sends every
    /// match.
    Archived {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        /// Only the threads that go back to this project when restored
        /// (its [`Project::path`], as [`ThreadSummary::project`] says).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// At most this many (the host caps it at [`MAX_ARCHIVED_PAGE`]);
        /// none: every match, as an older client asks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// Skip this many matches first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
        /// By conversation (see "Archived threads"): `limit` and `offset`
        /// count conversations, which come whole (see
        /// [`MAX_ARCHIVED_PAGE`]), each with its top thread first. A `limit`
        /// of 0 gets the counts alone. With a `query` (then only the title
        /// and first message count), a conversation comes with its matches
        /// and the threads those are under. Only with `project`; ignored
        /// without it, and by an older host.
        #[serde(default, skip_serializing_if = "is_false")]
        families: bool,
        /// With `families`: only the conversations this live thread of the
        /// project started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        under: Option<String>,
    },
    /// The last `last` items of an archived thread (its
    /// [`ThreadSummary::archive_gen`] as listed), read only: no
    /// [`Event::Items`] follow, and it isn't marked seen. Only with
    /// [`Feature::ThreadArchive`]. Answered with [`Response::Transcript`],
    /// or an error if that generation isn't archived any more.
    OpenArchived { thread: String, archive_gen: u64, last: u32 },
    /// Up to `count` items of an archived thread before the item with id
    /// `before`, as [`Request::EarlierItems`] for a live one. Only with
    /// [`Feature::ThreadArchive`]. Answered with [`Response::Transcript`].
    EarlierArchived { thread: String, archive_gen: u64, before: u64, count: u32 },
    /// Archive a live thread, as the host's sidebar does: it leaves the
    /// live list. A thread running a turn or waiting on a prompt is refused
    /// unless `force` (the user agreed to stop it). Only with
    /// [`Feature::ThreadArchive`]. Answered with [`Response::ArchiveResult`].
    ArchiveThread {
        thread: String,
        #[serde(default, skip_serializing_if = "is_false")]
        force: bool,
    },
    /// Restore archived thread `thread` at generation `archive_gen` to its
    /// project, without changing which thread the host's own window shows.
    /// Only with [`Feature::ThreadArchive`]. Answered with
    /// [`Response::Done`]; the thread comes as [`Event::Thread`], in no
    /// particular order with the reply.
    UnarchiveThread { thread: String, archive_gen: u64 },
    /// Delete archived thread `thread` at generation `archive_gen` for
    /// good. Never a live thread, nor a later archiving of it. Only with
    /// [`Feature::ThreadArchive`]. Answered with [`Response::Done`].
    DeleteArchivedThread { thread: String, archive_gen: u64 },
    /// The last `last` items of a thread, and its [`Event::Items`] from now
    /// on. Answered with [`Response::Transcript`]. Opening it again resends
    /// the end of it (after a reconnect, say).
    OpenThread { thread: String, last: u32 },
    /// Stop sending its [`Event::Items`].
    CloseThread { thread: String },
    /// The user looked at the thread: clear its unseen mark. A connection
    /// granted [`Feature::SeenApart`] sends it after an open; any client
    /// may send it to mark a thread seen without opening it (a phone's At a
    /// glance). An older host refuses it from a connection without
    /// [`Feature::SeenApart`]. Answered with [`Response::Done`].
    MarkSeen { thread: String },
    /// A chunk of an item's detail, which [`ItemMeta`] items leave out or
    /// cut short. Only on a connection granted [`Feature::ItemDetail`].
    /// `rev`: the item's [`ItemMeta::rev`] the client holds; if the item
    /// changed since, the reply is an error and the client asks again with
    /// the newer revision. Answered with [`Response::ItemDetail`].
    ItemDetail(DetailRequest),
    /// Up to `count` items before the item with id `before`, for scrolling
    /// back. Answered with [`Response::Transcript`].
    EarlierItems { thread: String, before: u64, count: u32 },
    /// Start a thread and send it its first message. Answered with
    /// [`Response::ThreadStarted`].
    NewThread(NewThread),
    /// A small page of project issues. Empty query: recent open issues.
    IssueSearch { project: String, query: String },
    /// Send a message. While a turn runs, it steers (the agent reads it at its
    /// next step), unless `queue`, which holds it until the turn ends.
    Send {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<Mention>,
        thread: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Upload>,
        #[serde(default, skip_serializing_if = "is_false")]
        queue: bool,
        /// See [`NewThread::op`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op: Option<String>,
    },
    /// Stop the turn in progress.
    Stop { thread: String },
    /// Cancel a queued message in a thread's outbox ([`Outgoing::id`], when
    /// [`OutgoingState::Queued`]). Steered messages are already with the agent
    /// and can't be cancelled. Answered with [`Response::Done`].
    Unqueue { thread: String, message: u64 },
    /// Move a thread to work in `folder` (an absolute path), as the Mac's
    /// "Move to project…" does: what waited is sent there. Moving a thread
    /// whose worktree is gone to that same folder makes it again
    /// ([`FolderGone`]). Answered with [`Response::Done`], or an error
    /// saying why it can't move. An older Mac answers it with an error.
    MoveThreadToFolder { thread: String, folder: String },
    /// Do `op` to thread `thread`, as the host's own sidebar and
    /// conversation do (only with [`Feature::ThreadOps`]). Answered with
    /// [`Response::ThreadStarted`] for a fork (the new thread's id), else
    /// [`Response::Done`]; or an error saying why it didn't.
    ThreadOp { thread: String, op: ThreadOp },
    /// Answer the permission prompt on a tool item ([`Tool::permission`]).
    /// `remember`: allow it from now on (the agent's suggested rule).
    AnswerPermission { thread: String, item: u64, allow: bool, remember: bool },
    /// Answer the questions on a tool item ([`Tool::questions`]): one per
    /// question, the chosen labels joined with ", " (or the user's own words).
    AnswerQuestion { thread: String, item: u64, answers: Vec<Answer> },
    /// Answer a [`SecretRequest`] (`secret`: its [`SecretRequest::id`]) on
    /// `thread`: the
    /// value the user pasted, or none to decline. Answered with
    /// [`Response::Done`], or an error if it was answered already or
    /// couldn't be stored (the request stays open then).
    AnswerSecret {
        thread: String,
        secret: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<SecretValue>,
    },
    /// An image's bytes. Answered with [`Response::Image`]. `max_px`: the
    /// longest side wanted, for a thumbnail. A bigger picture comes back
    /// shrunk to it (JPEG, or PNG when it has transparency; an animated GIF
    /// as its first frame); a smaller one, and every picture from an older
    /// host, comes back as it is. None: the picture as it is.
    Image {
        image: ImageRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_px: Option<u32>,
    },
    /// A document's bytes (a ref from [`Tool::documents`]), at most
    /// [`MAX_DOCUMENT_BYTES`]. Only with [`Feature::Documents`]. Answered
    /// with [`Response::Document`].
    Document { document: ImageRef },
    /// Hand the host an image to attach to a later [`Request::Send`] or
    /// [`Request::NewThread`]. Answered with [`Response::Uploaded`].
    Upload { name: String, media_type: String, data_base64: String },
    /// Switch a thread to another model ([`Model::value`], as
    /// [`Request::Models`] lists them for its folder), and to `effort` (one
    /// of that model's [`Model::effort_levels`]) with it. Left out, the
    /// thread keeps its effort if the new model takes it, else it gets the
    /// one the Mac would pick. Answered with [`Response::Done`]; the change
    /// comes back in an [`Event::Thread`].
    ///
    /// A thread that has started ([`ThreadSummary::started`]) and goes to
    /// another provider's model is handed over: its session ends there and
    /// the new provider gets a recap with the next message. `handover` says
    /// the client may do that: it asked the user, or (a paired computer)
    /// acts for them as its own model change would. Without it, such a
    /// switch is an error (as it is from an older app, which never sends
    /// it), and so is one while the thread is busy.
    SetModel {
        thread: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        handover: bool,
        /// Move it to this account ([`Account::id`]) of `model`'s provider
        /// too, after the model changes. A started
        /// thread's session moves with it, stopping a reply that's running:
        /// the client asks its user first. An older host ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// Change a thread's effort: one of its model's
    /// [`ThreadSummary::effort_levels`]. Answered with [`Response::Done`].
    SetEffort { thread: String, effort: String },
    /// Change what a thread may do unasked. Answered with [`Response::Done`].
    SetMode { thread: String, mode: PermissionMode },
    /// Mount a view of a plugin panel for this connection (see
    /// "Plugin views"). `view`: the app's own handle for it, unique on this
    /// connection. `show`: the reference, e.g. `panel:hal.diagrams/fence`.
    /// `height` 0: it fits its content. Answered with [`Response::Done`];
    /// the tree comes as [`Event::View`]. What [`Catalog::offers`] doesn't
    /// offer now is answered `Done`, with [`Event::ViewGone`] and
    /// `not_offered` (sent just before the `Done`). An error for a project or
    /// thread the Mac didn't send, one the panel's scope doesn't take, a
    /// panel that opens as a window, a handle in use, or too many views
    /// ([`MAX_VIEWS`]).
    ///
    /// [`FormFactor::Desktop`] (only with [`Feature::DesktopViews`]): the
    /// panel as the host's own window draws it, checked against the
    /// computer catalog ([`Catalog::offers_desktop`]) instead, with any
    /// context. Refused with an error without the grant.
    MountView {
        view: u64,
        show: String,
        #[serde(default)]
        props: String,
        width: f32,
        #[serde(default)]
        height: f32,
        #[serde(default)]
        form_factor: FormFactor,
        /// The project ([`Project::path`], one the Mac sent) it's shown
        /// for: the plugin sees it as `view-info.project`. A panel of
        /// [`Catalog::panels`] with a project mounts only with that one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// The thread ([`ThreadSummary::id`], one the Mac sent) a
        /// [`PanelScope::Thread`] panel is shown for: the plugin sees it as
        /// `view-info.thread`. Absent from an older phone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        /// A panel another view of this connection mounts (a
        /// [`view::NodeKind::Slot`] of its tree): `show` and `props` are
        /// that slot's, the catalog needn't offer it, and it takes its
        /// parent's project and thread. It goes when its parent does, or
        /// when its parent's trees stop showing the slot. Absent from an
        /// older phone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<SlotOf>,
    },
    /// A mounted view's box changed. Answered with [`Response::Done`].
    ResizeView {
        view: u64,
        width: f32,
        #[serde(default)]
        height: f32,
    },
    /// Stop showing a view. Answered with [`Response::Done`].
    UnmountView { view: u64 },
    /// A handler fired on the phone: `action` as a node or hotspot of the
    /// tree `rev` named it (a markdown `link` handler's, followed by the
    /// link's URL). Answered with [`Response::Done`], or an error for an
    /// action the Mac didn't send.
    ViewAction { view: u64, rev: u64, action: String },
    /// An icon, as a vector scene to tint with the text color (its colors
    /// are the token `current`). Answered with [`Response::Icon`]. A
    /// built-in name's is the same for the life of a Mac version; a
    /// plugin's own (`"<plugin id>/<name>"`) can change when the plugin
    /// does, and is the generic `tool` one while it has none.
    Icon { name: String },
    /// A text input of the view's tree (`input`: its id) on the phone: its
    /// whole `text` now and the cursor's byte offset. `seq` goes up with each
    /// edit the phone sends for the input; trees carry the last one the Mac
    /// applied ([`view::NodeKind::TextInput`]'s `edit`). Sent debounced while
    /// typing (`changed`), at once on `submit`. Answered with
    /// [`Response::Done`], or an error for an input the tree doesn't have.
    ViewInput {
        view: u64,
        input: String,
        text: String,
        #[serde(default)]
        cursor: u32,
        #[serde(default)]
        seq: u64,
        /// The last `reset` of the input's the phone had seen: an edit made
        /// before the plugin set the text itself doesn't undo that.
        #[serde(default)]
        reset: u64,
        #[serde(default)]
        event: InputEvent,
    },
    /// Rows of a lazy list in the view's tree (`list`: its id), by key, at
    /// most [`MAX_ROWS_ASKED`]: they come as [`Event::ListRows`]. Answered
    /// with [`Response::Done`]; keys the list doesn't have are skipped.
    ListRows { view: u64, list: String, keys: Vec<String> },
    /// Run one of the commands [`Event::ViewCommands`] listed for the view.
    /// Answered with [`Response::Done`].
    ViewCommand { view: u64, command: String },
    /// A key the view takes while it has the keyboard itself
    /// ([`Event::ViewKeys`]), by the [name](view::KeyOffer::name) the host
    /// listed: the client's own keymap decides what pressed it, so neither
    /// side's bindings need to match. Only with
    /// [`Feature::DesktopViews`]. Answered with [`Response::Done`], or an
    /// error for a key the view doesn't take.
    ViewKey { view: u64, key: String },
    /// Which mounted desktop view has the keyboard on the client (`None`:
    /// none of this computer's views). Only with [`Feature::DesktopViews`].
    /// Answered with [`Response::Done`].
    FocusView {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
    },
    /// The client's effective keybindings for a mounted desktop view's
    /// declared keys (`name -> chords`, empty if unbound on the client), so
    /// the host's key hints show what the client actually binds. Keys left
    /// out use the plugin's defaults. Only with [`Feature::DesktopViews`].
    /// Answered with [`Response::Done`].
    ViewKeybindings {
        view: u64,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        keys: std::collections::BTreeMap<String, Vec<String>>,
    },
    /// The pointer entered (`hovered`) or left a node with this hover action.
    /// The plugin gets `<action>:in` or `<action>:out`. Sent at most once a
    /// frame per action, the latest winning. Only with [`Feature::DesktopEvents`],
    /// for a desktop view. Answered with [`Response::Done`], or an error for
    /// an action no hover handler has.
    ViewHover { view: u64, action: String, hovered: bool },
    /// A slider of the view ([`view::Behaviours::sliders`]) moved to `stop`:
    /// the plugin gets `<slider>:<stop>`. Sent at most once a frame per slider,
    /// the latest winning. Only with [`Feature::DesktopEvents`], for a desktop
    /// view. Answered with [`Response::Done`], or an error for a slider the
    /// plugin didn't register or the tree doesn't draw, or a stop past its last.
    ViewSlide { view: u64, slider: String, stop: u32 },
    /// The user let go of a split's divider: its children's new shares, one
    /// each (the host normalizes them). Only with [`Feature::DesktopEvents`],
    /// for a desktop view. Answered with [`Response::Done`], or an error for
    /// a split the tree doesn't have or sizes that don't fit it.
    ViewSplit { view: u64, split: String, sizes: Vec<f32> },
    /// A drag from view `from` (this connection's; may be `view` itself),
    /// whose node's `drag` (or, with `reference`, `drag-reference`) action is
    /// `payload`, was dropped on view `view`'s node whose `drop` (or
    /// `drop-reference`) action is `target`, at `edge`. Without `reference`,
    /// both views must be the same plugin's. Only with [`Feature::DesktopEvents`],
    /// for a desktop view. Answered with [`Response::Done`], or an error for
    /// handlers the trees (or their rows) don't have.
    ViewDrop {
        view: u64,
        target: String,
        /// Ignored since a paired device is trusted; kept for older peers.
        from: u64,
        payload: String,
        #[serde(default)]
        edge: view::DropEdge,
        #[serde(default, skip_serializing_if = "is_false")]
        reference: bool,
    },
    /// A key text input `input` intercepts (its tree's `intercept`) was
    /// pressed, with the input's whole `text`, cursor, `seq` and `reset` as
    /// [`Request::ViewInput`] has them (the text applies first, as an edit).
    /// Only with [`Feature::DesktopEvents`], for a desktop view. Answered with
    /// [`Response::Done`], or an error for an input the tree doesn't have or
    /// a key it doesn't intercept.
    ViewInputKey {
        view: u64,
        input: String,
        key: String,
        text: String,
        #[serde(default)]
        cursor: u32,
        #[serde(default)]
        seq: u64,
        #[serde(default)]
        reset: u64,
    },
    /// The screen of a terminal in the view's tree
    /// ([`view::NodeKind::TerminalText`]), as text. Answered with
    /// [`Response::TerminalScreen`].
    TerminalScreen { view: u64, process: String },
    /// Lines of a file in the view's tree ([`view::NodeKind::FileText`]),
    /// from line `start` (0-based), at most [`MAX_FILE_LINES`]. Answered
    /// with [`Response::FileLines`].
    FileLines { view: u64, file: u32, start: u64, count: u32 },
    /// Open a new terminal on the host (only with
    /// [`Feature::TerminalCreate`]), in `project`'s folder (one the host
    /// sent), the folder of `thread`'s project, or the home folder with
    /// neither. `create`: a random id the client makes once and sends again
    /// on every retry, so a lost reply never opens a second terminal.
    /// Answered with [`Response::TerminalCreated`], or an error of
    /// [`term::errors`] (`ended`, `mismatch`, `full`, `not allowed`,
    /// `rate`, `no such project`, `restarted`: `boot` isn't the host's run,
    /// `busy`: try again shortly).
    TerminalCreate {
        create: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        /// The host's run ([`Event::TerminalBoot`]) when the client made
        /// `create`: a host that has started cold since refuses it
        /// (`restarted`) and starts nothing, as it can't know whether it
        /// opened one before. Without it, refused the same way.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        boot: Option<String>,
    },
    /// Follow and type into a terminal desktop view `view` shows (only with
    /// [`Feature::TerminalInput`]): `process` must be a terminal of its main
    /// tree. Answered with [`Response::TerminalAttached`]; its screen comes
    /// as [`Event::TerminalFrame`]s, a full one first.
    TerminalAttach { view: u64, process: String },
    /// The user closed the client's last view of terminal `process` (only
    /// with [`Feature::TerminalClose`]): end its shell unless the host still
    /// shows it. Sent again while no answer comes, so ending a terminal
    /// that's gone already answers `closed`. Answered with
    /// [`Response::TerminalClosed`].
    TerminalClose { process: String },
    /// Stop following a terminal. Answered with [`Response::Done`].
    TerminalDetach { handle: u64 },
    /// Every frame up to `rev` is applied. Answered with [`Response::Done`].
    TerminalAck { handle: u64, rev: u64 },
    /// The size the client would like (`rows` × `cols` cells of `cell_w` ×
    /// `cell_h` pixels). `seq` goes up with each; an older one is ignored.
    /// `claim`: the user is at it now (focus), so this size wins. Answered
    /// with [`Response::Done`].
    TerminalSize {
        handle: u64,
        seq: u64,
        rows: u16,
        cols: u16,
        #[serde(default)]
        cell_w: f32,
        #[serde(default)]
        cell_h: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        claim: bool,
    },
    /// A key the user pressed, by GPUI's name for it (`enter`, `up`, `a`).
    /// The host encodes it with the terminal's modes. Answered with
    /// [`Response::Done`] or an error of [`term::errors`].
    TerminalKey {
        handle: u64,
        key: String,
        #[serde(default)]
        modifiers: term::Modifiers,
    },
    /// Text the user typed or an input method committed, at most
    /// [`term::MAX_TEXT`] bytes.
    TerminalText { handle: u64, text: String },
    /// Part `part` of paste `paste` (an id of the client's), at most
    /// [`term::MAX_PASTE_PART`] bytes each and [`term::MAX_PASTE`] in all.
    /// The host pastes it whole once `last` is in.
    TerminalPaste { handle: u64, paste: u64, part: u32, last: bool, text: String },
    /// A mouse event at a screen cell of the frame whose size was
    /// `size_seq` ([`term::FrameMeta::size_seq`]): refused `stale` if the
    /// size changed since, or the program stopped asking for the mouse.
    TerminalMouse {
        handle: u64,
        size_seq: u64,
        kind: term::MouseKind,
        #[serde(default)]
        button: term::MouseButton,
        row: u16,
        col: u16,
        #[serde(default)]
        modifiers: term::Modifiers,
    },
    /// Run a `hal` command here for the client's thread `from` (only with
    /// [`Feature::HalCommands`]): `thread …`, `models`, or `project` (a
    /// newer host also takes `project add|remove`). Thread ids in what it
    /// prints are qualified with this host's id (`remote:<mac id>:<id>`).
    /// `cwd`: where relative paths in it resolve; without one, a command
    /// that needs a folder fails. Answered with [`Response::HalOutput`] once
    /// it's done, which for a wait may take as long as the wait; it ends
    /// with the connection. Never resent.
    Hal {
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<FromThread>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// The desktop's answer to an agent's pane request.
    PaneResult { op: String, result: Result<String, String> },
    /// What became of [`Event::ThreadMessage`] `op`: delivered (`error`
    /// none), or why not. Answered with [`Response::Done`].
    ThreadMessageResult {
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The slash commands (or, with `skills`, the skills) a thread here
    /// offers, as this host's own composer lists them: `thread`'s, or for a
    /// thread not started yet, those of project folder `cwd` for `model`'s
    /// provider (the default model's without one). Only with
    /// [`Feature::Completion`]. Answered with [`Response::Commands`].
    Commands {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        skills: bool,
    },
    /// Up to `limit` files (at most [`MAX_FILE_MATCHES`]) of folder `cwd`
    /// (a project's, or a thread's) that match `query` best, relative to
    /// it, as this host's own `@` menu finds them. Only with
    /// [`Feature::Completion`]. Answered with [`Response::Files`]; empty
    /// while the folder's index still loads.
    SearchFiles { cwd: String, query: String, limit: u32 },
    /// Answer approval card `id` ([`Event::Approvals`]) as the user. Only
    /// with [`Feature::Approvals`]. The host applies it only while that card
    /// is still up, so an answer to one answered elsewhere since does
    /// nothing: it answers with an error then. Answered with
    /// [`Response::Done`].
    AnswerApproval { id: u64, allow: bool },
    /// The user acted on the host's app notification `id`
    /// ([`Event::AppNotifications`]): its button `action`, or with none,
    /// dismissed it. Only with [`Feature::Approvals`]. Answered with
    /// [`Response::Done`].
    NotificationAction {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<String>,
    },
    /// Open folder `path` here as a project, as `hal project add` does: an
    /// absolute path, or one starting with `~` for this host's home. Only
    /// with [`Feature::Projects`]. Answered with [`Response::Done`] (the
    /// project then comes in [`Event::Projects`]), or an error saying why
    /// not: no such folder, the app's own folder, …
    AddProject { path: String },
    /// Close project `path` here (its folder, as [`Project::path`] has it),
    /// archiving its threads, as `hal project remove` does. Only with
    /// [`Feature::Projects`]. Answered with [`Response::Done`], or an error.
    RemoveProject { path: String },
    /// One this host doesn't know yet (from a newer app): answer it with an
    /// error reply, keeping the connection.
    #[serde(other)]
    Unknown,
}

/// An approval card waiting on the host ([`Event::Approvals`]), in the
/// words its own window shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// What [`Request::AnswerApproval`] names. Never reused while the
    /// host runs.
    pub id: u64,
    pub title: String,
    pub intro: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ApprovalItem>,
    pub outro: String,
    /// The small print under it (how to change the answer later).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// A line in an [`Approval`]'s list: a name, then what it means.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalItem {
    pub name: String,
    pub detail: String,
}

/// One of the host's own notifications ([`Event::AppNotifications`]): a
/// failed schedule, an update, a new model. Never a thread's: those come
/// as [`Event::Notify`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppNotification {
    /// What [`Request::NotificationAction`] names.
    pub id: u64,
    pub level: ToastLevel,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// A thread on the host it's about, which a click opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<NotificationButton>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sticky: bool,
}

/// A button on an [`AppNotification`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationButton {
    pub id: String,
    pub label: String,
}

/// The most files one [`Request::SearchFiles`] answers with.
pub const MAX_FILE_MATCHES: u32 = 50;

/// A slash command or skill ([`Response::Commands`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub argument_hint: String,
}

/// A thread of the client's that runs `hal` ([`Request::Hal`]) or of the
/// host's that replies ([`Event::ThreadMessage`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromThread {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub background: bool,
    /// Its deny and ask permission rules, which a thread it starts there
    /// inherits as a local one would (allow rules don't travel). Empty in a
    /// reply, and from older clients.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<String>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// What [`Request::ThreadOp`] does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ThreadOp {
    Rename {
        title: String,
    },
    /// Run in the background (or not): no alerts, out of the way.
    Background {
        on: bool,
    },
    /// A new thread from this one's conversation: all of it, or up to item
    /// `at` ([`ItemMeta::forkable`]). `id` (a UUID, only with `at`): the
    /// fork's id, which the client chooses so it can open the fork before
    /// the answer comes; a fork with that id already there is answered with
    /// it again, so a request sent twice forks once.
    Fork {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Stop background task `task` of the thread.
    StopTask {
        task: String,
    },
    /// Send queued message `message` ([`Outgoing::id`]) now: it steers the
    /// turn running.
    SendQueued {
        message: u64,
    },
    /// One this host doesn't know yet (from a newer app): refused.
    #[serde(other)]
    Unknown,
}

/// What a connection is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The app on screen: projects, threads, transcripts, notifications.
    #[default]
    Full,
    /// Only [`Event::Notify`], for staying connected in the background. It
    /// may ask nothing but [`Request::CloseThread`]: the host answers any
    /// other request with an error reply.
    Notifications,
}

/// One selected occurrence in the visible text, UTF-16, end exclusive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    pub start: i32,
    pub end: i32,
    pub target: MentionTarget,
}

/// A selection names its target independently of the visible label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionTarget {
    /// An id from this connection’s thread list.
    Thread(String),
    /// The repository from the search result and its issue number.
    Issue { repo: String, number: u64 },
}

/// One project issue returned by [`Request::IssueSearch`], including
/// the repository to use when selecting it and the URL for web links.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionIssue {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub closed: bool,
    pub url: String,
}

/// How [`Request::NewThread`] sets a thread up. Left out: what a new thread
/// in that project gets in the app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NewThread {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Mention>,
    /// The project's folder ([`Project::path`]), or a folder in it. Empty
    /// when `projectless`.
    pub cwd: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Upload>,
    /// Work in a new git worktree of the project's repository, on a branch of
    /// this name (as `hal thread new --worktree`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Work in a new git worktree of the project's repository, named
    /// automatically from the thread's title (as on the desktop). Ignored when
    /// `worktree` names a branch explicitly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_worktree: bool,
    /// A [`Model::value`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The account ([`Account::id`]) of `model`'s provider it runs on;
    /// left out, the default. An older host ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// One of the model's [`Model::effort_levels`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A conversation with no project, in a folder of its own the host
    /// makes ([`Feature::Projectless`]: only to a host that granted it).
    /// `cwd` is left empty, so an older host refuses it rather than starting
    /// it anywhere, and `worktree` and `new_worktree` are refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projectless: bool,
    /// A random id the app makes for this one user action and sends again
    /// with the same request if it retries after a reconnect (when the reply
    /// never came). The host does an op at most once per device (it
    /// remembers them for ten minutes) and answers a repeat with the first
    /// reply, so a retry can't start a second turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// Start it as this role of the host's Orchestrator plugin (an id of
    /// its Settings → Roles, as `hal thread new --role`): the role's model,
    /// effort and account, unless it lists none, and its prompt
    /// ([`Feature::Roles`]: only to a host that granted it). A host that
    /// can't give the role refuses the request and starts nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// A classifier approves routine actions and blocks risky ones.
    Auto,
    /// Ask before anything that isn't read-only.
    Ask,
    AcceptEdits,
    Plan,
    /// Never ask.
    FullAccess,
    /// One this peer doesn't know yet (from a newer one): a host refuses
    /// to set it; an app shows no mode.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub question: String,
    pub answer: String,
}

/// An image [`Request::Upload`] handed the host, to attach to a message.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Upload(pub String);

/// An image the host can send ([`Request::Image`]): an attachment in a
/// transcript, a picture a tool read or a reply links to, a project's
/// icon, or a web picture a view's web markdown shows. Opaque to the app; the host only answers
/// for refs it handed out, never for arbitrary paths.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageRef(pub String);

// ---------------------------------------------------------------------------
// Responses

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "one per reply, made and serialized at once; boxing Welcome would change every match on it"
)]
pub enum Response {
    Welcome(Welcome),
    Models {
        models: Vec<Model>,
        /// Claude's accounts, the default first, when there's more than one
        /// to choose from: Claude's models run on any of them. Empty from an
        /// older host. Kept for shipped clients; a newer one reads
        /// `provider_accounts`, and this only when that is empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accounts: Vec<Account>,
        /// The effort a new thread here starts at when none is given, as
        /// the host picks it for the [`Model::default`] one (the project's,
        /// Settings', or the thread it used last). None when it has no
        /// pick, and from an older host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Every provider's accounts (Claude's too), for each provider with
        /// more than one. A model's provider is its [`Model::value`] up to
        /// the first `:` (`hal.codex` in `hal.codex:gpt-6`). Account ids
        /// can repeat across providers. Empty from an older host: take
        /// `accounts` as `hal.claude`'s.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        provider_accounts: Vec<ProviderAccounts>,
    },
    Archived {
        threads: Vec<ThreadSummary>,
        /// More matches past this page ([`Request::Archived::limit`]).
        /// False from an older host, which sends them all.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_more: bool,
        /// How many conversations there are for the request, on every page
        /// together. Without a query, not those under a live thread (see
        /// `under`). Only for a request by `families`: none from an older
        /// host, which ignored that.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u32>,
        /// The project's live threads with something archived under them,
        /// for a request by `families` with neither a query nor `under`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        under: Vec<ArchivedUnder>,
    },
    Transcript(Transcript),
    /// [`Request::ArchiveThread`] went through. `archived`: it's in the
    /// archive now, at `archive_gen` (what an undo restores). False for an
    /// untouched empty thread, which is dropped rather than archived:
    /// there's nothing to undo.
    ArchiveResult {
        archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archive_gen: Option<u64>,
    },
    ThreadStarted {
        thread: String,
    },
    Image {
        media_type: String,
        data_base64: String,
        /// Its pixels per point (dp), when that isn't 1: a web picture drawn
        /// from SVG, which phones don't decode, at a phone's resolution, or a
        /// thumbnail ([`Request::Image`]'s `max_px`), often below 1 so it keeps
        /// the original's size in points. Draw it at its pixel size divided
        /// by this. None from an older Mac.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<f32>,
    },
    /// [`Request::Document`]'s PDF.
    Document {
        data_base64: String,
    },
    Uploaded {
        upload: Upload,
    },
    /// [`Request::Icon`]'s scene; none for a name the Mac doesn't know.
    Icon {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scene: Option<VectorScene>,
    },
    /// A chunk of an item's detail ([`Request::ItemDetail`]).
    ItemDetail(DetailChunk),
    /// Matches for [`Request::IssueSearch`], empty if no issue matches.
    Issues {
        rows: Vec<MentionIssue>,
    },
    /// [`Request::TerminalScreen`]'s screen: one string per row, trailing
    /// spaces trimmed, `cols` × `rows` as the terminal is now.
    TerminalScreen {
        lines: Vec<String>,
        cols: u16,
        rows: u16,
    },
    /// [`Request::FileLines`]'s lines from `start`; `total`: the lines known
    /// so far, all of them once `done` (a big file is still being indexed).
    FileLines {
        start: u64,
        lines: Vec<String>,
        total: u64,
        done: bool,
        /// The language the host highlights the file as (`Rust`), as its
        /// viewer says; none for plain text. A computer draws the lines in
        /// its colours. Absent from an older host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// [`Request::TerminalCreate`]'s terminal: the reference to show it by
    /// (`terminal:<id>`).
    TerminalCreated {
        reference: String,
    },
    /// [`Request::TerminalAttach`]'s handle, which every other terminal
    /// request and event names. Never reused on a connection.
    TerminalAttached {
        handle: u64,
    },
    /// What became of [`Request::TerminalClose`]'s shell.
    TerminalClosed {
        outcome: term::CloseOutcome,
    },
    /// [`Request::Hal`]'s output, as `hal` would print it; `ok`: whether it
    /// succeeded.
    HalOutput {
        ok: bool,
        output: String,
    },
    /// [`Request::Commands`]' list.
    Commands {
        commands: Vec<Command>,
    },
    /// [`Request::SearchFiles`]' matches, best first.
    Files {
        paths: Vec<String>,
    },
    /// Done, nothing to say.
    Done,
    /// One this app doesn't know yet (from a newer host): the request it
    /// answers fails with an error rather than waiting for ever.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: u32,
    /// The Mac's name, for the app to show ("Ada's MacBook Pro").
    pub host_name: String,
    /// The app's version string (`hal whoami`).
    pub host_version: String,
    /// What [`secure::Auth::Device`] takes from now on.
    pub device_id: String,
    /// This Mac's id: 16 lowercase hex digits, random, made once and kept.
    /// Not secret: it's how the app picks its Mac among Bonjour answers.
    pub mac_id: String,
    /// The Tailscale path's `<mac>.<tailnet>.ts.net:<port>`, when the Mac
    /// offers it now. The app keeps the latest, so a Mac that gains or loses
    /// Tailscale after pairing is still found, but only if it passes
    /// [`tailnet_addr_ok`] (and ignores a Welcome whose `mac_id` isn't its
    /// Mac's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    /// The local-network listener's port, when the Mac offers that path now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_port: Option<u16>,
    /// The Mac's plugins, as transcripts name them: a `hal call <plugin>`
    /// row says the plugin's name. Empty from an older Mac; the app then
    /// makes a name from the id. As of the hello; [`Event::Plugins`] brings
    /// later changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PluginName>,
    /// The features of the hello's [`Request::Hello::features`] this Mac
    /// grants this connection. Empty from an older Mac.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<Feature>,
    /// What the Mac's plugins offer the phone, as of the hello;
    /// [`Event::Catalog`] brings later changes. None from an older Mac,
    /// which mounts no views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<Catalog>,
    /// Only with [`Feature::DesktopViews`]: what the host's window offers
    /// this computer (see [`Catalog`]), as of the hello;
    /// [`Event::ComputerCatalog`] brings later changes. Empty while the
    /// host's plugins are still loading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_catalog: Option<Catalog>,
    /// Only when this connection paired: the token to keep and key later
    /// connections with. Never sent again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// A plugin's id ("halicarnassus.tasks") and its name ("Tasks").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginName {
    pub id: String,
    pub name: String,
}

impl std::fmt::Debug for Welcome {
    /// Without the token, so logging a message can't leak it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Welcome")
            .field("protocol", &self.protocol)
            .field("host_name", &self.host_name)
            .field("host_version", &self.host_version)
            .field("device_id", &self.device_id)
            .field("mac_id", &self.mac_id)
            .field("tailnet", &self.tailnet)
            .field("lan_port", &self.lan_port)
            .field("plugins", &self.plugins.len())
            .field("features", &self.features)
            .field("catalog", &self.catalog)
            .field("computer_catalog", &self.computer_catalog)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    /// What [`NewThread::model`] takes: `<provider>:<model>`.
    pub value: String,
    pub display_name: String,
    pub description: String,
    /// The provider's name ("Claude Code", "Codex"), to group them by.
    pub provider: String,
    /// Empty: the model takes no effort setting.
    pub effort_levels: Vec<String>,
    /// What a new thread gets when it doesn't say.
    pub default: bool,
    /// Its provider's icon name. `None` (from an older computer too): the
    /// neutral `bot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A sub-heading under its provider in a picker, for providers that
    /// route to several back ends. `None`: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The permission modes a thread on it may use, its provider's choice.
    /// Empty (from an older computer too): every mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<PermissionMode>,
}

/// One provider's accounts ([`Response::Models::provider_accounts`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccounts {
    /// The provider's id (`hal.claude`), as [`Model::value`]s start.
    pub provider: String,
    /// The default first.
    pub accounts: Vec<Account>,
}

impl ProviderAccounts {
    /// The accounts a [`Response::Models`] gives, by provider: its
    /// `provider_accounts`, else (from an older host) its `accounts` as
    /// `hal.claude`'s.
    pub fn catalog(accounts: Vec<Account>, provider_accounts: Vec<Self>) -> Vec<Self> {
        if !provider_accounts.is_empty() || accounts.is_empty() {
            return provider_accounts;
        }
        vec![Self { provider: CLAUDE.to_owned(), accounts }]
    }
}

/// Claude's provider id, which [`Response::Models::accounts`] belongs to.
pub const CLAUDE: &str = "hal.claude";

/// The provider a [`Model::value`] belongs to: up to its first `:`.
pub fn provider_of(value: &str) -> &str {
    value.split_once(':').map_or(value, |(provider, _)| provider)
}

/// One of a provider's accounts ([`Response::Models::accounts`] for
/// Claude's, [`ProviderAccounts`] for any provider's).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    /// What the user called it ("Work").
    pub name: String,
    /// Its badge ("W").
    pub initials: String,
    /// The [`Model::value`]s it offers, when the Mac knows: an account on
    /// another endpoint lists its own. Empty (or left out by an older Mac):
    /// all of its provider's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

/// What's archived under one live thread ([`Response::Archived`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedUnder {
    /// The live thread's id.
    pub thread: String,
    pub conversations: u32,
    /// All the threads in those conversations.
    pub threads: u32,
}

/// A stretch of a transcript, oldest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub thread: String,
    pub items: Vec<Item>,
    /// Items before the first one here, for [`Request::EarlierItems`].
    pub earlier: u64,
}

// ---------------------------------------------------------------------------
// Events

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Every project, in the user's order. Sent in full whenever one changes.
    Projects { projects: Vec<Project> },
    /// A thread appeared or changed (status, title, needs input, …).
    Thread(ThreadSummary),
    /// A thread was deleted or archived: drop it.
    ThreadRemoved { thread: String },
    /// A full connection's start has sent every thread: a thread the client
    /// holds from before that this connection didn't send is gone. Only with
    /// [`Feature::ThreadsListed`].
    ThreadsListed,
    /// The archive changed (a thread archived, restored or deleted, here or
    /// on another device): a list of it shown is out of date. Only with
    /// [`Feature::ThreadArchive`].
    ArchivedChanged,
    /// Items of an open thread that were added or changed since the last
    /// time, whole: replace the app's copy of each by id, or add it at
    /// [`Item::ix`]. `len`: how many items the thread has now; drop any at or
    /// past it.
    Items { thread: String, items: Vec<Item>, len: u64 },
    /// Worth telling the user, even with the app closed.
    Notify(Notification),
    /// Take back any notification for `thread` (its prompt was answered, a new
    /// turn began, or the thread went away).
    WithdrawNotify { thread: String },
    /// The Mac's plugins, as [`Welcome::plugins`] names them, now: sent when
    /// they change (they finish loading after a restart, one is installed)
    /// and when a full connection starts. Draw `hal call` rows with these.
    Plugins { plugins: Vec<PluginName> },
    /// A mounted view's whole tree, when it changed: replace the last one.
    /// `rev` goes up by one each time; [`Request::ViewAction`] names it.
    /// `plugin`: whose it is, which its [`Event::Scene`]s are keyed by.
    View { view: u64, rev: u64, plugin: String, nodes: Vec<ViewNode> },
    /// A vector scene a tree names ([`view::NodeKind::Vector`]), keyed by
    /// its plugin and name. Tracked **per mounted view**: sent before the
    /// first tree of each view that names it (a view mounted again, or a
    /// second view of the same thing, gets it again), and again when its
    /// `version` changes. So the app may drop scenes no mounted view names.
    Scene { plugin: String, name: String, version: u64, scene: VectorScene },
    /// A mounted view can't be shown any more (its plugin stopped or was
    /// removed, its reference stopped resolving, its tree grew too big). The
    /// Mac has forgotten it; the app falls back (a code block draws as code).
    ///
    /// `not_offered`: it went because the Mac doesn't offer it to the phone
    /// now (refused at mount, its plugin not loaded yet after a restart, or
    /// the catalog stopped listing it), not because it failed. Mount it again
    /// when an [`Event::Catalog`] offers it. False from an older Mac.
    ViewGone {
        view: u64,
        reason: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        not_offered: bool,
    },
    /// What the Mac's plugins offer the phone, when it changed.
    Catalog(Catalog),
    /// What the host's window offers this computer now
    /// ([`Welcome::computer_catalog`]), when it changed. Only with
    /// [`Feature::DesktopViews`]. An empty one: no plugin offers panels
    /// now (they're still loading, say).
    ComputerCatalog(Catalog),
    /// A phone action asked to copy this: put it on the phone's clipboard.
    /// `view`: the desktop view it came from ([`Feature::DesktopViews`]);
    /// drop it if that view went meanwhile. Absent for a phone's.
    CopyText {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
    },
    /// Rows of a view's lazy list ([`Request::ListRows`]), and the rows the
    /// phone holds again after the plugin was rebuilt. Each row is a tree as
    /// [`Event::View`]'s (root last); a row too big to send has no nodes.
    ListRows { view: u64, list: String, rows: Vec<ListRow> },
    /// What the view's plugin offers to run from it (what ⌘K lists for it
    /// on the Mac), after its first tree and whenever it changes.
    ViewCommands { view: u64, commands: Vec<ViewCommand> },
    /// A phone action needed a capability the user hasn't granted the
    /// plugin on the Mac: the plugin was refused, and nothing was asked.
    /// `reason` says to allow it on the Mac first. `view`: the view the
    /// action came from, when the Mac knows.
    CapabilityRefused {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
        plugin: String,
        capability: String,
        reason: String,
    },
    /// A phone action opened this conversation (a plugin started a thread
    /// and opened it): open it on the phone. `view` as for
    /// [`Event::CopyText`].
    OpenThread {
        thread: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
    },
    /// A phone action opened this web page: open it on the phone. A link a
    /// plugin opened (`open`) goes to the panel a catalog link offer names
    /// ([`Catalog::link_panel`]), else the browser; with `browser`, the
    /// plugin asked for the browser itself (`open-url`, "Open on GitHub"),
    /// as the Mac opens it, past any claim.
    /// `view` as for [`Event::CopyText`].
    OpenUrl {
        url: String,
        #[serde(default, skip_serializing_if = "is_false")]
        browser: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
    },
    /// A terminal in the view's tree has new output: ask for its screen
    /// ([`Request::TerminalScreen`]) if it's shown. Sent once until it's
    /// asked for.
    TerminalOutput { view: u64, process: String },
    /// Only with [`Feature::DesktopViews`]: a desktop view's action opened
    /// `reference` on the host (`panel:<plugin>/<panel>`, a file or another
    /// reference of the host's): open it on the client as a view of the
    /// host's, mounted with the context of `view` (the one it came from).
    /// `tab`: the plugin asked for a new tab. `instead`: the view asked to
    /// show it in its own place (`show-instead`): the client swaps the pane
    /// showing `view` for it, if a pane shows it (an older client ignores
    /// the field and opens it beside). A conversation comes as
    /// [`Event::OpenThread`], a web page as [`Event::OpenUrl`].
    Open {
        view: u64,
        reference: String,
        #[serde(default, skip_serializing_if = "is_false")]
        tab: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        props: String,
        #[serde(default, skip_serializing_if = "is_false")]
        instead: bool,
    },
    /// Only with [`Feature::DesktopViews`]: scroll desktop view `view` to
    /// the node with id `node` of its tree; with `child`, to that child of
    /// it (`scroll-to-child`).
    ViewScroll {
        view: u64,
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child: Option<u32>,
    },
    /// Only with [`Feature::DesktopViews`]: put the cursor of desktop view
    /// `view`'s file `file` (a [`view::NodeKind::FileText`]'s) on line `line`
    /// (0-based) and show it: near the top (`file-view-scroll`, go to line),
    /// or with `reveal`, scrolling only as far as it takes (`file-find-next`).
    /// The client asks for that part of the file ([`Request::FileLines`]) if
    /// it hasn't it. Nothing when the view doesn't show that file. An older
    /// client ignores it ([`Event::Unknown`]); an older host never sends it.
    FileViewScroll {
        view: u64,
        file: u32,
        line: u64,
        #[serde(default, skip_serializing_if = "is_false")]
        reveal: bool,
    },
    /// Only with [`Feature::DesktopViews`]: give desktop view `view` the
    /// keyboard: its text input `input`, or the view itself when None.
    ViewFocus {
        view: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    /// Only with [`Feature::DesktopViews`]: the keys desktop view `view`
    /// takes while it has the keyboard itself, after its first tree and
    /// when they change, each by name with the host's default chords. The
    /// client binds `<plugin>/<name>` to those defaults unless its own
    /// keymap rebinds that id, only while that view is focused; pressing
    /// one sends [`Request::ViewKey`] with the name.
    ViewKeys { view: u64, keys: Vec<view::KeyOffer> },
    /// Only with [`Feature::DesktopEvents`]: what desktop view `view`'s plugin
    /// registered that changes how the client draws it (sliders, list drop
    /// targets), after its first tree and whenever it changes.
    ViewBehaviours { view: u64, behaviours: view::Behaviours },
    /// Only with [`Feature::DesktopViews`]: a desktop view's action copied a
    /// picture: put it on the client's clipboard, fetched as
    /// [`Request::Image`] does.
    CopyImage { view: u64, image: ImageRef },
    /// Only with [`Feature::DesktopViews`]: a plugin's notification from a
    /// desktop view of this computer, to show on the client, naming the
    /// host (it came from there). `plugin_name`: the plugin as the user
    /// knows it. `key`: replaces the plugin's earlier one with the same key,
    /// when not empty.
    Toast {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<u64>,
        plugin: String,
        plugin_name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        key: String,
        #[serde(default)]
        level: ToastLevel,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// Only with [`Feature::TerminalInput`]: a part of an attached
    /// terminal's frame (see [`term`]).
    TerminalFrame(term::TermFramePart),
    /// Only with [`Feature::TerminalInput`]: the handle stopped; attach
    /// again if the terminal is still shown.
    TerminalGone { handle: u64, reason: term::GoneReason },
    /// Only with [`Feature::TerminalCreate`], right after the Welcome: the
    /// host's run, random, the same across its restarts in place and new
    /// when it starts cold. [`Request::TerminalCreate`] names it.
    TerminalBoot { boot: String },
    /// Only with [`Feature::AgentPanes`]. Empty arguments list workspaces. Otherwise
    /// the arguments are those of open, with the host's own references.
    AgentPane {
        op: String,
        thread: String,
        project: Option<String>,
        args: Vec<String>,
        check: bool,
    },
    /// Only with [`Feature::HalCommands`]: thread `from` here sends `text`
    /// to the client's thread `thread`, which wrote to this host before.
    /// `queue`: hold it until that thread's turn ends. The client answers
    /// with [`Request::ThreadMessageResult`] for `op`.
    ThreadMessage {
        op: String,
        thread: String,
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        queue: bool,
        from: FromThread,
    },
    /// Only with [`Feature::Approvals`]: every approval card waiting on the
    /// host, oldest first. Sent once connected and whenever it changes.
    Approvals { approvals: Vec<Approval> },
    /// Only with [`Feature::Approvals`]: the host's own notifications not
    /// yet handled, oldest first. Sent once connected and whenever they
    /// change.
    AppNotifications { notifications: Vec<AppNotification> },
    /// One this app doesn't know yet (from a newer host): ignore it.
    #[serde(other)]
    Unknown,
}

/// How much an [`Event::Toast`] matters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastLevel {
    #[default]
    Info,
    Success,
    Warning,
    Error,
    /// One this app doesn't know yet: show it as info.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Its folder on the Mac; what [`NewThread::cwd`] takes.
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<ImageRef>,
    /// Its threads' ids in the user's order (newest first unless moved).
    pub threads: Vec<String>,
    /// Whether this project's folder is in a git repository with a main
    /// checkout (so a new thread can start in a new worktree). `None` from an
    /// older host that didn't report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<bool>,
    /// The "No project" group ([`Feature::Projectless`]): `path` is
    /// [`PROJECTLESS_KEY`], `git` is `Some(false)`. Not a folder: start its
    /// threads with [`NewThread::projectless`], never by `cwd`, and don't
    /// offer terminals, files or project panels for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projectless: bool,
    /// Whether its new threads start with Orchestrate on (as the
    /// `coordinator` role, [`NewThread::role`]) unless the user says
    /// otherwise: the project's setting on the host. `None` when the host
    /// can't give roles (its Orchestrator plugin is off), and from an older
    /// host: offer no Orchestrate then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrate: Option<bool>,
}

/// How a linked worktree's branch stands against the repository's default
/// branch ([`ThreadSummary::worktree_status`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    /// Clean, and no commits since the branch was made.
    Fresh,
    /// Uncommitted changes, or commits the default branch doesn't have.
    Unmerged,
    /// Clean, and all its commits are in the default branch.
    Merged,
    /// A state a newer host knows and this side doesn't: show it as
    /// unknown. A host never sends it.
    #[serde(other)]
    Unknown,
}

/// A secret an agent asked the user for, waiting on an answer
/// ([`ThreadSummary::secret_requests`]). Never holds the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRequest {
    /// What [`Request::AnswerSecret`] names.
    pub id: String,
    /// The secret's name (`API_TOKEN`).
    pub name: String,
    /// Why the agent needs it, in its words.
    pub why: String,
}

/// A secret's value, kept out of `Debug` output (and so out of logs).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(pub String);

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretValue(<hidden>)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its [`Project::path`].
    pub project: String,
    /// The folder it works in: the project's, or a worktree of it.
    pub cwd: String,
    /// The git branch it works on, if it's in a worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// How that worktree's branch stands against the repository's default
    /// branch. `None` while unknown, outside a worktree, or from an older
    /// host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_status: Option<WorktreeStatus>,
    pub status: ThreadStatus,
    /// When the running turn started, in Unix milliseconds on the host's
    /// clock: the app counts "Working for Ns" from it. `None` while idle,
    /// and from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<u64>,
    /// A permission prompt or question waits on the user.
    pub needs_input: bool,
    /// True when the pending prompt is a question (`AskUserQuestion`) rather
    /// than a tool permission approval. False from an older Mac.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_question: bool,
    /// Running background subagents on this thread. Zero from an older Mac.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub bg_agents: u32,
    /// Running background shell commands / monitors on this thread. Zero from an older Mac.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub bg_commands: u32,
    /// Finished since the user last looked at it (on any device).
    pub unseen: bool,
    /// Its last turn ended on a question to the user: the item id of the
    /// agent's final message. `None` otherwise, while a turn runs, and from
    /// an older Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<u64>,
    /// One line on what it's doing or waits on: the prompt or question, the
    /// tool call a running turn is on, or what its last turn asked or said.
    /// While it runs, a change to this alone isn't sent: it comes with the
    /// next summary sent for another reason. None from an older Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_line: Option<String>,
    /// Running in background mode: finished/error alerts and unseen badges are
    /// muted. False from an older Mac.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// Unix seconds.
    pub updated_at: u64,
    /// The thread that started it or that it's a fork of: the app nests it
    /// under that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Where it reports (`hal thread new` from a thread): a thread's id, or
    /// `reply:<device>:<id>` for a client's thread that started it, which
    /// that client nests it under. `None` from an older Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_to: Option<String>,
    /// The model it runs, as the Mac stores it (a provider's value, or an
    /// exact id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// That model's [`Model::value`], when the Mac's catalog knows it: what
    /// to match against [`Request::Models`] to mark the current one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// What the Mac's composer calls the model ("Opus 5.5"). Left out by
    /// an older Mac; the app then makes do with `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    /// The effort it runs at, if chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The efforts its model takes: empty when it takes none (or the Mac
    /// doesn't know).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    /// The display name of the provider it runs on, as [`Model::provider`]
    /// carries it ("Claude Code"). Left out by an older Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// It has had a session, so switching it to another provider's model is
    /// a handover (see [`Request::SetModel`]). False from an older Mac.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub started: bool,
    /// The Claude account it runs on, when it runs on Claude and there's
    /// more than one account. Left out by an older Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// The account it runs on, on any provider with more than one: one of
    /// its provider's (the provider of its [`Self::model_id`]). A newer
    /// client reads this, and `account` only when it's left out (by an
    /// older Mac).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_account: Option<Account>,
    /// What it may do unasked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// How full its context window is, once the agent has said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    /// Messages waiting in the thread's outbox (queued for after the turn, or
    /// steering not yet read by the agent). Empty from an older Mac.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbox: Vec<Outgoing>,
    /// Secrets an agent asked the user for (`hal secret ask`), oldest
    /// first. Empty from an older host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_requests: Vec<SecretRequest>,
    /// When it was archived (Unix seconds): only in
    /// [`Response::Archived`]'s list. None for a live thread, and from an
    /// older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
    /// Which archiving of it this is (see "Archived threads"): what
    /// [`Request::OpenArchived`] and the like name. Only in
    /// [`Response::Archived`]'s list, from a host that knows
    /// [`Feature::ThreadArchive`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_gen: Option<u64>,
    /// When the agent's prompt cache for it expires (Unix seconds, on the
    /// host's clock), once a request has used one. While it runs, a change
    /// to this alone waits for the next summary sent for another reason.
    /// None from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_expires_at: Option<u64>,
    /// That cache's lifetime in seconds (300 or 3600), with
    /// [`Self::cache_expires_at`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<u32>,
    /// The extra environment every process it starts gets (`hal thread
    /// env`), names and values. Empty from an older host.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
}

/// A message waiting in a thread's outbox (not yet in the transcript).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outgoing {
    pub id: u64,
    pub text: String,
    pub state: OutgoingState,
    /// How many images are attached to this message.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub attachments: u32,
    /// Who sent it, when not typed at the Mac (as [`ItemKind::User::sender`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// Queued, but it was written to the agent before its process went
    /// away, so it may have been delivered: it waits for the user to send it
    /// again or remove it, and what's queued behind it waits too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutgoingState {
    /// Written to the agent mid-turn; it reads it at its next step.
    Steering,
    /// Held by the Mac until the running turn ends (can be cancelled with
    /// [`Request::Unqueue`]).
    Queued,
    /// One this peer doesn't know yet (from a newer host).
    #[serde(other)]
    Unknown,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// How full a thread's context window is, and with what (the desktop's
/// context meter and its breakdown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    /// Tokens in the window now.
    pub total_tokens: u64,
    /// The window's size.
    pub max_tokens: u64,
    /// Auto-compaction starts at this many tokens; left out when it's off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_at: Option<u64>,
    /// What fills it, in the agent's order: used slices, the compaction
    /// buffer, free space.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slices: Vec<ContextSlice>,
    /// What the "messages" slice is made of (tool calls, results, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_parts: Vec<ContextPart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSlice {
    /// Stable: `system_prompt`, `system_tools`, `messages`, `free_space`, …
    pub id: String,
    pub name: String,
    pub tokens: u64,
    pub kind: ContextKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    /// Takes room in the window.
    Used,
    /// Kept free for auto-compaction.
    Buffer,
    Free,
    /// One this app doesn't know yet: leave it out.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    pub name: String,
    pub tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    /// A turn is in flight.
    Running,
    /// One this app doesn't know yet: show it as idle.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub thread: String,
    pub kind: NotificationKind,
    /// The thread's title, or its project's name.
    pub title: String,
    /// A line about it: the end of the reply, the tool asking, the error.
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// A turn ended.
    Finished,
    /// A permission prompt or question waits on the user.
    NeedsInput,
    /// A turn ended in an error.
    Failed,
    /// A turn ended on a question to the user (`ThreadSummary::asked`); the
    /// body is the question. An older app reads it as `Unknown`.
    Asked,
    /// One this app doesn't know yet: a plain notification.
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Transcript items

/// One entry of a transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Stable for the thread's life: deltas replace by it.
    pub id: u64,
    /// Where it is in the transcript, from 0.
    pub ix: u64,
    /// Unix seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(flatten)]
    pub kind: ItemKind,
    /// More about it, for a connection granted [`Feature::RichItems`]:
    /// never sent to others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Box<ItemMeta>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemKind {
    /// A message to the agent.
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        /// Who sent it when the user didn't, or sent it from a phone:
        /// another thread's title, a plugin, a schedule, or the phone's device
        /// name (older hosts sent `"the mobile app · <phone>"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<String>,
        /// Whether `sender` is another thread, a plugin, or an external session
        /// (not the user typing on a phone). `None` when omitted by older hosts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_other: Option<bool>,
    },
    /// The agent's reply, in markdown. `streaming`: still coming.
    Assistant {
        text: String,
        streaming: bool,
        /// The pictures on the Mac its links point to (`[shot](/tmp/a.png)`,
        /// `![](file:///…)`), in the order they appear: tap one to see it.
        /// Empty from an older Mac.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<LinkedImage>,
    },
    Thinking {
        text: String,
        streaming: bool,
    },
    Tool(Tool),
    TurnEnd {
        error: bool,
        /// The agent's word for how it ended (`success`, `error_max_turns`…).
        subtype: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
    /// Something the app says (a model switch, an error).
    Notice {
        text: String,
        error: bool,
        /// Drawn as a divider, not a box: the thread moved to another
        /// account or provider. Older apps ignore it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        divider: bool,
        /// The thread's folder is gone and its messages wait: what the
        /// notice offers ([`FolderGone`]). Only on the notice that still
        /// waits; it's sent again without once a choice is made. Absent
        /// from an older Mac; an older app ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder_gone: Option<FolderGone>,
    },
    /// A kind this app doesn't know yet (from a newer host): skip it.
    #[serde(other)]
    Unknown,
}

/// What a notice saying a thread's folder is gone offers. Each choice is a
/// [`Request::MoveThreadToFolder`]: to the thread's own folder
/// ([`ThreadSummary::cwd`]) to make the worktree again, or to
/// `continue_in`. At least one is there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderGone {
    /// The worktree's name, when it can be made again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recreate: Option<String>,
    /// A folder that's there to carry on in (the main checkout, usually).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_in: Option<String>,
}

/// A link in a reply to a picture on the Mac, or a web picture a view's web
/// markdown shows ([`view::ViewNode::images`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedImage {
    /// The link's destination as markdown reads it (after resolving a
    /// reference-style link), so the app can match it to the link it draws;
    /// for a web picture, its `http(s)` URL as written (`src`, or `![](…)`).
    pub target: String,
    pub image: ImageRef,
}

/// A tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    /// One line about what it does ("src/main.rs", "cargo test", "3 files"),
    /// as the desktop's collapsed row shows it.
    pub summary: String,
    /// Its input as JSON text, cut short past [`TEXT_LIMIT`].
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<ToolOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<Permission>,
    /// For a question tool (AskUserQuestion): what it asks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    /// And the answers given, once given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<Answer>,
    /// Images it returned or showed (a screenshot, a picture it read, one
    /// it previewed with `hal call preview show`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
    /// What each of [`Tool::images`] shows, as the agent captioned it
    /// (`hal call preview show --caption …`): the same length as `images`,
    /// "" for one without. Empty when none has a caption (and from older
    /// Macs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_captions: Vec<String>,
    /// The PDFs it showed (`hal call preview show`), for
    /// [`Request::Document`]. None from an older host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<ImageRef>,
}

/// The biggest document a host serves ([`Request::Document`]): its base64
/// reply stays well under the transport's largest message.
pub const MAX_DOCUMENT_BYTES: u64 = 20 << 20;

/// How much text one field carries before the host cuts it short and says so.
pub const TEXT_LIMIT: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Cut short past [`TEXT_LIMIT`] (`truncated`).
    pub text: String,
    pub error: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Permission {
    /// Waiting on the user: answer with [`Request::AnswerPermission`].
    Pending {
        /// Why the agent asks, when it says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Whether "always allow" is on offer (`remember`).
        can_remember: bool,
    },
    Allowed,
    Denied,
    /// One this app doesn't know yet: show no buttons.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    /// A short label for it ("Auth method").
    pub header: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

// ---------------------------------------------------------------------------
// Pairing

/// What the pairing QR code holds, as one line of space-separated fields:
///
/// `HAL-PAIR-3 id=<mac id> code=<code> ts=<mac>.<tailnet>.ts.net:<port> lan=<ip>:<port>`
///
/// `ts` and `lan` are each there when the Mac offers that path (at least
/// one is). On purpose not a URL, so a phone's camera doesn't hand it to
/// whichever app claims the scheme: only the Hali app's own scanner reads it
/// (or a paste).
#[derive(Clone, PartialEq, Eq)]
pub struct PairingLink {
    /// The Mac's [`Welcome::mac_id`].
    pub mac_id: String,
    /// The one-time code: 128 random bits, as 32 lowercase hex digits.
    pub code: String,
    /// The Tailscale path: `<mac>.<tailnet>.ts.net:<port>`.
    pub tailnet: Option<String>,
    /// The local-network path as the Mac saw it: `<ip>:<port>`, a private
    /// address ([`lan_addr_ok`]). Bonjour finds it again if it changes.
    pub lan: Option<String>,
}

impl std::fmt::Debug for PairingLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingLink")
            .field("mac_id", &self.mac_id)
            .field("tailnet", &self.tailnet)
            .field("lan", &self.lan)
            .finish_non_exhaustive()
    }
}

const PAIR_PREFIX: &str = "HAL-PAIR-3 ";

/// Which addresses [`PairingLink::parse`] accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hosts {
    /// What release builds take: `ts` a `<name>.ts.net:<port>`, `lan` a
    /// private address ([`lan_addr_ok`]).
    Strict,
    /// Also loopback and any `<name>:<port>` for `ts` (`127.0.0.1`, the
    /// emulator's `10.0.2.2`): debug builds, and a release build started
    /// with `HAL_DEV_COMPUTERS` (a test instance, to pair two release
    /// builds for measuring). Nothing a plugin or a client does sets it.
    Any,
}

impl PairingLink {
    /// Read one, as scanned or pasted. `None`: not a pairing link, or one
    /// `hosts` doesn't allow. Strict on purpose: the prefix, then `key=value`
    /// fields separated by single spaces, each known key at most once, no
    /// others; `id` 16 lowercase hex digits; `code` 32 to 64 (exactly as the
    /// Mac keys the handshake with it); at least one of `ts` and `lan`.
    pub fn parse(text: &str, hosts: Hosts) -> Option<Self> {
        let rest = text.trim().strip_prefix(PAIR_PREFIX)?;
        let (mut mac_id, mut code, mut tailnet, mut lan) = (None, None, None, None);
        for field in rest.split(' ') {
            let (key, value) = field.split_once('=')?;
            let slot = match key {
                "id" => &mut mac_id,
                "code" => &mut code,
                "ts" => &mut tailnet,
                "lan" => &mut lan,
                _ => return None,
            };
            if slot.replace(value.to_owned()).is_some() {
                return None;
            }
        }
        let mac_id = mac_id.filter(|id| mac_id_ok(id))?;
        let code = code.filter(|c| (32..=64).contains(&c.len()) && lower_hex(c))?;
        if tailnet.as_deref().is_some_and(|t| !tailnet_addr_ok(t, hosts)) {
            return None;
        }
        let lan_ok = |l: &str| lan_addr_ok(l) || (hosts == Hosts::Any && loopback(l));
        if lan.as_deref().is_some_and(|l| !lan_ok(l)) {
            return None;
        }
        (tailnet.is_some() || lan.is_some()).then_some(PairingLink { mac_id, code, tailnet, lan })
    }
}

impl std::fmt::Display for PairingLink {
    /// The QR code's text. It holds the code: show it, never log it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{PAIR_PREFIX}id={} code={}", self.mac_id, self.code)?;
        if let Some(tailnet) = &self.tailnet {
            write!(f, " ts={tailnet}")?;
        }
        if let Some(lan) = &self.lan {
            write!(f, " lan={lan}")?;
        }
        Ok(())
    }
}

/// Whether a [`Welcome::mac_id`] or link `id` has the right form: 16
/// lowercase hex digits.
pub fn mac_id_ok(id: &str) -> bool {
    id.len() == 16 && lower_hex(id)
}

fn lower_hex(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether a Tailscale-path address is one the app may connect to:
/// `<name>:<port>`, a lowercase DNS name (letters, digits, `-`, `.`), and for
/// [`Hosts::Strict`] one under `.ts.net`. For a link's `ts` and a
/// [`Welcome::tailnet`] alike: the app dials nothing that fails it.
pub fn tailnet_addr_ok(addr: &str, hosts: Hosts) -> bool {
    let Some((name, port)) = addr.rsplit_once(':') else { return false };
    let name_ok = !name.is_empty()
        && name.len() <= 253
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-'])
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    let tailnet_ok = match hosts {
        Hosts::Strict => name.ends_with(".ts.net") && name.matches('.').count() >= 3,
        Hosts::Any => true,
    };
    port_ok(port) && name_ok && tailnet_ok
}

fn port_ok(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p != 0)
}

/// Whether an `<ip>:<port>` is somewhere the app may connect to for the
/// local-network path: a private IPv4 address (`10/8`, `172.16/12`,
/// `192.168/16`) or a unique-local IPv6 one (`fc00::/7`, written `[…]:port`),
/// in canonical form. For a link's `lan` and for Bonjour answers alike: a
/// forged answer can't point the app at the internet.
pub fn lan_addr_ok(addr: &str) -> bool {
    let Ok(socket) = addr.parse::<std::net::SocketAddr>() else { return false };
    if socket.port() == 0 || socket.to_string() != addr {
        return false;
    }
    match socket.ip() {
        std::net::IpAddr::V4(ip) => ip.is_private(),
        std::net::IpAddr::V6(ip) => (ip.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn loopback(addr: &str) -> bool {
    addr.parse::<std::net::SocketAddr>().is_ok_and(|s| s.ip().is_loopback() && s.port() != 0)
}

/// The WebSocket address for a `<host>:<port>` of either path.
pub fn ws_url(addr: &str) -> String {
    format!("ws://{addr}{WS_PATH}")
}

/// Cut `text` to at most [`TEXT_LIMIT`] bytes on a character boundary.
/// Returns whether it cut anything.
pub fn truncate(text: &mut String) -> bool {
    if text.len() <= TEXT_LIMIT {
        return false;
    }
    let mut end = TEXT_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

#[cfg(test)]
mod tests;

/// Group selected occurrences by target so a message only pays for each
/// context once. Stored ranges use UTF-8 bytes, as the desktop parser does.
pub fn mention_ranges<'a>(
    text: &str,
    mentions: &'a [Mention],
) -> Result<Vec<(&'a MentionTarget, String)>, String> {
    use std::fmt::Write as _;
    let mut groups: Vec<(&MentionTarget, String)> = Vec::new();
    let mut cursor = text.char_indices();
    let mut units = 0;
    let mut byte = 0;
    let mut advance = |to: i32| {
        while units < to {
            let (i, c) = cursor.next()?;
            units += i32::try_from(c.len_utf16()).ok()?;
            byte = i + c.len_utf8();
        }
        (units == to).then_some(byte)
    };
    // A later pick may precede an earlier one. The host trims the message
    // before storing it, so offsets are relative to the first visible byte.
    let leading = text.len() - text.trim_start().len();
    let mut sorted: Vec<_> = mentions.iter().collect();
    sorted.sort_unstable_by_key(|m| m.start);
    for m in sorted {
        let invalid = "A mention changed. Select it again.";
        let start = advance(m.start).ok_or(invalid)?;
        let end = advance(m.end).ok_or(invalid)?;
        if start >= end || text[start..end].trim().is_empty() {
            return Err(invalid.into());
        }
        let start = start.checked_sub(leading).ok_or(invalid)?;
        let end = end - leading;
        if let Some((_, spans)) = groups.iter_mut().find(|(t, _)| **t == m.target) {
            let _ = write!(spans, ",{start}-{end}");
        } else {
            groups.push((&m.target, format!("{start}-{end}")));
        }
    }
    Ok(groups)
}
