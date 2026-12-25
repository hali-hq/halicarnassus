//! Halicarnassus's mobile core: the client side of the remote API
//! (`hal-remote-proto`), shared by the Android and iOS apps through UniFFI.
//!
//! It's sans-IO. The app opens plain TCP connections and runs timers, and
//! reports what happens ([`HalClient::on_connected`], [`HalClient::on_data`],
//! …); the core speaks WebSocket over those bytes itself, with hard limits
//! (`wire.rs`), keeps the state (projects,
//! threads, open transcripts), decides reconnects, and asks the app to act
//! through [`Platform`]. When something changes it calls [`Platform::wake`],
//! and the app takes everything changed since with [`HalClient::take_changes`]
//! when it's ready, so a fast stream costs one take per frame at most.
//!
//! Requests that answer (models, a new thread, an image) are `async`: Kotlin
//! suspend functions and Swift async ones, resolved when the reply arrives.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_channel::oneshot;
use hal_remote_client::{Action, Client};
use hal_remote_proto::{self as proto, ImageRef, Request, Response, Upload};

mod detail;
mod markdown;
mod mentions;
pub use mentions::*;
mod mounted;
mod session;
mod tool_input;
mod ui_tree;
mod views;

pub use detail::{DetailPart, DetailState, DetailUpdate};
pub use markdown::{FenceMount, MdAlign, MdBlock, MdCell, MdListItem, MdPicture, MdRow, MdSpan};
pub use mounted::{
    FenceClaim, InputEvent, LinkPanel, OpenUrl, PanelInfo, PanelScope, PhoneCatalog, UiCommand,
    UiCommands,
};
pub use session::{CapabilityNotice, Changes, Credentials, HeldOp, MacPaths, TerminalChanged};
pub use tool_input::{
    InputLine, InputView, LineKind, StepStatus, SubStepView, TodoStatus, TodoView, read_sub_steps,
    read_tool_input,
};
pub use ui_tree::*;
pub use views::*;

use session::{PhoneSession as _, Session};

/// A terminal's screen ([`HalClient::terminal_screen`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TerminalScreen {
    /// One string per row, trailing spaces trimmed.
    pub lines: Vec<String>,
    pub cols: u16,
    pub rows: u16,
}

/// A page of the Mac's archived threads ([`HalClient::archived_threads`]),
/// most recently archived first.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ArchivedPage {
    /// Each with its [`ThreadInfo::archived_at`] and
    /// [`ThreadInfo::archive_gen`].
    pub threads: Vec<ThreadInfo>,
    /// More past this page: ask again from the next offset, this one plus
    /// `conversations` (never plus the limit: a page can end before it).
    pub has_more: bool,
    /// How much of what `limit` and `offset` count is on this page: its
    /// conversations, or its threads when they weren't asked for by
    /// conversation or the Mac is an older one.
    #[uniffi(default = 0)]
    pub conversations: u32,
    /// Asked by conversation (`families`): how many there are on every page
    /// together. `None`: an older Mac, which sent a page of single threads.
    #[uniffi(default = None)]
    pub total: Option<u32>,
    /// Asked by conversation, without a query or `under`: the project's live
    /// threads with something archived under them (not in `total`).
    #[uniffi(default = [])]
    pub under: Vec<ArchivedUnder>,
}

/// What's archived under one live thread ([`ArchivedPage::under`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ArchivedUnder {
    pub thread: String,
    pub conversations: u32,
    /// All the threads in those conversations.
    pub threads: u32,
}

/// [`ArchivedPage::conversations`] of `threads` (`whole`: the page is of
/// conversations): those whose parent isn't on the page, and never none for
/// a page that has some, so the next offset always moves on.
fn conversations(threads: &[proto::ThreadSummary], whole: bool) -> u32 {
    let ids: HashSet<&str> = threads.iter().map(|t| t.id.as_str()).collect();
    let tops = threads.iter().filter(|t| t.parent.as_deref().is_none_or(|p| !ids.contains(p)));
    let count = if whole { tops.count().max(threads.len().min(1)) } else { threads.len() };
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// What archiving a thread did ([`HalClient::archive_thread`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ArchiveOutcome {
    /// It's in the archive now, at `archive_gen` (what an undo passes to
    /// [`HalClient::unarchive_thread`]). False for an untouched empty
    /// thread, which the Mac drops instead: offer no undo.
    pub archived: bool,
    pub archive_gen: Option<u64>,
}

/// Part of an archived thread's transcript ([`HalClient::open_archived`],
/// [`HalClient::earlier_archived`]): read only, it doesn't change.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ArchivedTranscript {
    pub thread: String,
    /// Items before the first one here: ask for them with
    /// [`HalClient::earlier_archived`] and the first one's id.
    pub earlier: i64,
    pub items: Vec<ItemView>,
}

/// Lines of a file ([`HalClient::file_lines`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FileLines {
    pub start: u64,
    pub lines: Vec<String>,
    /// Lines known so far; all of them once `done` (a big file is still
    /// being read on the Mac).
    pub total: u64,
    pub done: bool,
}

/// A secret (a device token, a pairing code) passed between the app and the
/// core. An object rather than a string, so the generated Kotlin and Swift
/// types print a handle and never the secret; `Debug` here prints nothing of
/// it either.
#[derive(PartialEq, Eq, uniffi::Object)]
pub struct Secret(hal_remote_client::Secret);

#[uniffi::export]
impl Secret {
    #[uniffi::constructor]
    pub fn new(text: String) -> Arc<Self> {
        Arc::new(Secret(hal_remote_client::Secret::new(text)))
    }

    /// The secret itself: only for putting it in secure storage.
    pub fn reveal(&self) -> String {
        self.0.reveal().to_owned()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

uniffi::setup_scaffolding!();

/// What went wrong with a request, in words fit to show the user.
#[derive(Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum ClientError {
    #[error("Not connected to the computer")]
    NotConnected,
    #[error("The connection to the computer was lost")]
    Disconnected,
    #[error("{reason}")]
    Host { reason: String },
    #[error("The computer sent something this app doesn't understand")]
    Unexpected,
    /// A held message or new thread the user cancelled.
    #[error("Cancelled")]
    Cancelled,
    /// Too late to cancel: it went to the Mac.
    #[error("Already sent")]
    AlreadySent,
    /// Held so long the Mac might no longer recognise it as sent before.
    #[error("Not sent: the computer was unreachable for too long")]
    Expired,
    #[error("Too many messages are waiting to send")]
    TooManyWaiting,
    /// Held so long the Mac might no longer recognise it, after it had gone
    /// out once (its reply lost): it may or may not have run.
    #[error("Couldn't confirm it was sent: check the thread before sending it again")]
    Unconfirmed,
}

/// What the app does for the core. Calls come on whichever thread called
/// into the core; none of them may call back into [`HalClient`] before
/// returning (post to a queue or another thread instead).
#[uniffi::export(with_foreign)]
pub trait Platform: Send + Sync {
    /// Open a plain TCP connection to `host` (a name or an IP address) on
    /// `port`, and report on it as connection `conn`:
    /// [`HalClient::on_connected`] once it's up, [`HalClient::on_data`] with
    /// each read (in chunks of [`socket_read_chunk`] bytes at most),
    /// [`HalClient::on_idle`] each time nothing came for [`socket_idle_ms`]
    /// (or [`notifications_socket_idle_ms`] for a `notifications_only` client),
    /// and [`HalClient::on_closed`] when it ends. The core speaks WebSocket
    /// over it; everything inside is encrypted end to end. No proxy, no TLS.
    fn open_socket(&self, conn: u64, host: String, port: u16);
    /// Write `bytes` on connection `conn` after what was written before (if
    /// it's still open), then report them written with
    /// [`HalClient::on_written`]: more comes only as earlier writes finish.
    fn send_bytes(&self, conn: u64, bytes: Vec<u8>);
    /// Close connection `conn`.
    fn close_socket(&self, conn: u64);
    /// Call [`HalClient::on_timer`] with `timer` after `delay_ms`, dropping
    /// any timer set before.
    fn set_timer(&self, timer: u64, delay_ms: u64);
    /// Pairing worked: keep the Mac's `paths`, `device_id` and `token` (the
    /// token in secure storage), and pass them to [`HalClient::set_server`]
    /// (as [`Credentials::Device`]) from now on.
    fn paired(&self, paths: MacPaths, device_id: String, token: Arc<Secret>, host_name: String);
    /// The paired Mac's paths changed (a Welcome or Bonjour said so): keep
    /// these instead.
    fn paths_changed(&self, paths: MacPaths);
    /// Something changed: call [`HalClient::take_changes`] soon (not from
    /// inside this call).
    fn wake(&self);
}

/// The most the platform reads from a connection at once
/// ([`socket_read_chunk`]): the core reads every message out of a chunk
/// before the next, so this bounds what waits in its buffers.
const READ_CHUNK: u32 = 16 * 1024;

/// How long a connection may read nothing before [`HalClient::on_idle`]:
/// the core pings, and gives up once a whole idle period passes after its
/// ping was written with nothing back (90 to 135 s on a quiet connection).
const IDLE_MS: u32 = 45_000;

/// How long a background notifications connection (`notifications_only`) may
/// read nothing before [`HalClient::on_idle`] (3 min): keeps NAT/Tailscale
/// alive while letting a phone's cellular radio sleep between pings.
const NOTIFICATIONS_IDLE_MS: u32 = 180_000;

/// The most the platform may read from a connection at once (16 KiB).
#[uniffi::export]
pub fn socket_read_chunk() -> u32 {
    READ_CHUNK
}

/// How long a full connection may read nothing before the platform calls
/// [`HalClient::on_idle`] (45 s).
#[uniffi::export]
pub fn socket_idle_ms() -> u32 {
    IDLE_MS
}

/// How long a background notifications connection (`notifications_only`) may
/// read nothing before the platform calls [`HalClient::on_idle`] (3 min).
#[uniffi::export]
pub fn notifications_socket_idle_ms() -> u32 {
    NOTIFICATIONS_IDLE_MS
}

/// The "No project" group's key: its [`ProjectInfo::path`] and its
/// threads' [`ThreadInfo::project`]. Not a folder: key drafts and screens
/// for the group by it, and never send it as a [`NewThreadOptions::cwd`].
#[uniffi::export]
pub fn projectless_key() -> String {
    proto::PROJECTLESS_KEY.to_owned()
}

/// The client: one per Mac the app talks to.
#[derive(uniffi::Object)]
pub struct HalClient {
    state: Mutex<State>,
    platform: Arc<dyn Platform>,
}

struct State {
    /// The session over its connections' WebSockets, and the platform
    /// calls not yet made.
    client: Client<session::Phone>,
    /// A thread is carrying effects out; others leave theirs to it.
    draining: bool,
}

#[uniffi::export]
impl HalClient {
    /// `device_name`: what the Mac's Settings call this device when it pairs.
    /// `notifications_only`: a background connection that gets only
    /// notifications. `any_host`: debug builds only, as for
    /// [`parse_pairing_link`]: also accept Tailscale names outside `.ts.net`
    /// from the Mac. `secret_requests`: the app shows a thread's secret
    /// requests as a password box (else the Mac tells the user to update it
    /// or answer on the desktop).
    #[uniffi::constructor(default(secret_requests = false))]
    pub fn new(
        platform: Arc<dyn Platform>,
        device_name: String,
        notifications_only: bool,
        any_host: bool,
        secret_requests: bool,
    ) -> Arc<Self> {
        let mode = if notifications_only { proto::Mode::Notifications } else { proto::Mode::Full };
        let hosts = if any_host { proto::Hosts::Any } else { proto::Hosts::Strict };
        Arc::new(HalClient {
            state: Mutex::new(State {
                client: Client::new(session::session(device_name, mode, hosts, secret_requests)),
                draining: false,
            }),
            platform,
        })
    }

    /// Talk to the Mac at `paths` (from a pairing link, then as kept from
    /// [`Platform::paths_changed`]) and connect, by the local network when
    /// it can, else Tailscale.
    pub fn set_server(&self, paths: MacPaths, credentials: Credentials) {
        self.run(|s| s.set_server(paths.into(), credentials.into()));
    }

    /// The phone's networks changed: `on_lan`, on a local network (Wi-Fi or
    /// Ethernet); `on_tailnet`, Tailscale is up. Call once at start, then on
    /// every change.
    pub fn network_changed(&self, on_lan: bool, on_tailnet: bool) {
        self.run(|s| s.network_changed(on_lan, on_tailnet));
    }

    /// Bonjour found the Mac ([`mdns_service`], TXT [`mdns_id_key`] equal to
    /// its `mac_id`) at `addr`, `<ip>:<port>` (IPv6 as `[…]:port`).
    pub fn lan_found(&self, addr: String) {
        self.run(|s| s.lan_found(&addr));
    }

    /// Bonjour lost the Mac.
    pub fn lan_lost(&self) {
        self.run(Session::lan_lost);
    }

    /// Disconnect and drop everything: the app unpaired.
    pub fn forget(&self) {
        self.run(Session::forget);
    }

    /// Disconnect until [`HalClient::resume`] (the app left the screen).
    pub fn pause(&self) {
        self.run(Session::pause);
    }

    pub fn resume(&self) {
        self.run(Session::resume);
    }

    /// The user compared the pairing codes ([`ConnectionState::Pairing`]):
    /// `matches` completes pairing once the Mac allows it; otherwise it stops
    /// ("Pairing cancelled"), and the code is spent.
    pub fn confirm_pairing(&self, matches: bool) {
        self.run(|s| s.confirm_pairing(matches));
    }

    /// Reconnect now if waiting to (the network came back).
    pub fn retry_now(&self) {
        self.run(Session::retry_now);
    }

    /// Connection `conn` is up ([`Platform::open_socket`]).
    pub fn on_connected(&self, conn: u64) {
        self.run_client(|client| client.on_connected(conn));
    }

    /// Bytes read from connection `conn`, at most [`socket_read_chunk`].
    pub fn on_data(&self, conn: u64, data: Vec<u8>) {
        self.run_client(|client| client.on_data(conn, &data));
    }

    /// `bytes` of what [`Platform::send_bytes`] handed over for connection
    /// `conn` are written: more may follow. Call it as writes complete; the
    /// core keeps at most about a MiB unwritten with the platform.
    pub fn on_written(&self, conn: u64, bytes: u64) {
        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        self.run_client(|client| client.on_written(conn, bytes));
    }

    /// Connection `conn` read nothing for [`socket_idle_ms`] (or
    /// [`notifications_socket_idle_ms`] for a `notifications_only` client).
    pub fn on_idle(&self, conn: u64) {
        self.run_client(|client| client.on_idle(conn));
    }

    /// The connection closed or failed; `error` says why when it's known.
    pub fn on_closed(&self, conn: u64, error: Option<String>) {
        self.run_client(|client| client.on_closed(conn, error));
    }

    pub fn on_timer(&self, timer: u64) {
        self.run_client(|client| client.on_timer(timer));
    }

    /// Where the connection stands now.
    pub fn connection(&self) -> ConnectionState {
        self.lock().client.session().connection().into()
    }

    /// Everything that changed since the last take. Call it off the main
    /// thread: it parses changed messages' markdown.
    pub fn take_changes(&self) -> Changes {
        let raw = self.lock().client.run(|s| s.take_raw_changes());
        raw.finish()
    }

    /// Show a thread: its transcript comes in [`Changes::transcripts`] and
    /// keeps coming until [`HalClient::close_thread`].
    pub fn open_thread(&self, thread: String) {
        self.run(|s| s.open_thread(thread));
    }

    pub fn close_thread(&self, thread: String) {
        self.run(|s| s.close_thread(&thread));
    }

    /// Read further back in an open thread.
    pub fn load_earlier(&self, thread: String) {
        self.run(|s| s.load_earlier(&thread));
    }

    /// Whether the Mac takes the archive's calls below (and says when its
    /// archive changes, [`Changes::archive_changed`]). False until
    /// connected, and with an older Mac, which only lists archived threads
    /// (`archived_threads` without paging).
    pub fn supports_archive(&self) -> bool {
        self.lock().client.session().supports_archive()
    }

    /// Whether the Mac takes conversations with no project
    /// ([`NewThreadOptions::projectless`]), and so sends the "No project"
    /// group ([`ProjectInfo::projectless`]). False until connected, and with
    /// an older Mac. The group in the project list says the same, offline
    /// too: offer "No project" when it's there.
    pub fn supports_projectless(&self) -> bool {
        self.lock().client.session().granted(proto::Feature::Projectless)
    }

    /// Whether the Mac sends the whole of an item cut short
    /// ([`HalClient::request_detail`]): offer "Show full output" only then.
    /// False until connected, and with an older Mac.
    pub fn supports_detail(&self) -> bool {
        let state = self.lock();
        let session = state.client.session();
        session.granted(proto::Feature::RichItems) && session.granted(proto::Feature::ItemDetail)
    }

    /// Whether the Mac serves the PDFs a tool call showed. False until
    /// connected, and with an older Mac.
    pub fn supports_documents(&self) -> bool {
        self.lock().client.session().granted(proto::Feature::Documents)
    }

    /// Fetch the whole of `part` of item `item` of an open thread, as it is
    /// now: [`Changes::details`] says when it's loading, ready, failed or out
    /// of date. Asking again for one loading or loaded changes nothing; for
    /// a failed one, it asks again. Needs [`HalClient::supports_detail`].
    pub fn request_detail(&self, thread: String, item: i64, part: DetailPart) {
        let Ok(item) = u64::try_from(item) else { return };
        self.run(|s| s.request_detail(&thread, item, part.into()));
    }

    /// The Mac's archived threads, most recently archived first: those
    /// matching every word of `query` (title, first message or project),
    /// that go back to `project` (a [`ProjectInfo`]'s path), `limit` at most
    /// from `offset`. An older Mac ignores `project`, `limit` and `offset`
    /// and sends every match.
    ///
    /// `families` (with `project`): `limit` and `offset` count whole
    /// conversations, a top thread then everything archived under it (with
    /// `query`, its matches and what they're under), and `limit` 0 gets the
    /// counts alone. `under`: only those this live thread started.
    #[uniffi::method(default(
        project = None,
        query = None,
        limit = None,
        offset = None,
        families = false,
        under = None
    ))]
    pub async fn archived_threads(
        &self,
        project: Option<String>,
        query: Option<String>,
        limit: Option<u32>,
        offset: Option<u32>,
        families: bool,
        under: Option<String>,
    ) -> Result<ArchivedPage, ClientError> {
        let request = Request::Archived { query, project, limit, offset, families, under };
        match self.call(request).await? {
            Response::Archived { threads, has_more, total, under } => Ok(ArchivedPage {
                conversations: conversations(&threads, total.is_some()),
                threads: threads.into_iter().map(ThreadInfo::from).collect(),
                has_more,
                total,
                under: under
                    .into_iter()
                    .map(|u| ArchivedUnder {
                        thread: u.thread,
                        conversations: u.conversations,
                        threads: u.threads,
                    })
                    .collect(),
            }),
            _ => Err(ClientError::Unexpected),
        }
    }

    /// The last `last` items of archived thread `thread` at `archive_gen`
    /// (its [`ThreadInfo::archive_gen`]), read only: nothing follows, and
    /// it isn't marked seen. An error if it was restored or deleted since.
    pub async fn open_archived(
        &self,
        thread: String,
        archive_gen: u64,
        last: u32,
    ) -> Result<ArchivedTranscript, ClientError> {
        self.archived_transcript(Request::OpenArchived { thread, archive_gen, last }).await
    }

    /// Up to `count` items of archived thread `thread` before item `before`
    /// (an [`ItemView::id`]).
    pub async fn earlier_archived(
        &self,
        thread: String,
        archive_gen: u64,
        before: i64,
        count: u32,
    ) -> Result<ArchivedTranscript, ClientError> {
        let before = u64::try_from(before).map_err(|_| ClientError::Unexpected)?;
        let request = Request::EarlierArchived { thread, archive_gen, before, count };
        self.archived_transcript(request).await
    }

    /// Archive a thread, as the Mac's sidebar does. One running a turn or
    /// waiting on the user is refused with [`archive_busy_error`] unless
    /// `force`: ask the user whether to stop it, then call again with it.
    #[uniffi::method(default(force = false))]
    pub async fn archive_thread(
        &self,
        thread: String,
        force: bool,
    ) -> Result<ArchiveOutcome, ClientError> {
        match self.call(Request::ArchiveThread { thread, force }).await? {
            Response::ArchiveResult { archived, archive_gen } => {
                Ok(ArchiveOutcome { archived, archive_gen })
            }
            _ => Err(ClientError::Unexpected),
        }
    }

    /// Clear a thread's unseen mark without opening it: the user looked at
    /// it in At a glance. An older Mac refuses it.
    pub async fn mark_seen(&self, thread: String) -> Result<(), ClientError> {
        self.done(Request::MarkSeen { thread }).await
    }

    /// Restore archived thread `thread` at `archive_gen` to its project,
    /// leaving the Mac's window on the thread it shows. It comes back in
    /// [`Changes::threads`], maybe before this returns.
    pub async fn unarchive_thread(
        &self,
        thread: String,
        archive_gen: u64,
    ) -> Result<(), ClientError> {
        self.done(Request::UnarchiveThread { thread, archive_gen }).await
    }

    /// Delete archived thread `thread` at `archive_gen` for good. Never a
    /// live thread, nor a later archiving of it.
    pub async fn delete_archived_thread(
        &self,
        thread: String,
        archive_gen: u64,
    ) -> Result<(), ClientError> {
        self.done(Request::DeleteArchivedThread { thread, archive_gen }).await
    }

    /// The models a new thread can use, in `cwd` when given (whose project
    /// may have its own default, marked [`ModelInfo::default`]).
    pub async fn models(&self, cwd: Option<String>) -> Result<Vec<ModelInfo>, ClientError> {
        match self.call(Request::Models { cwd }).await? {
            Response::Models { models, accounts, provider_accounts, .. } => {
                let accounts = proto::ProviderAccounts::catalog(accounts, provider_accounts);
                Ok(views::models_by_account(models, accounts))
            }
            _ => Err(ClientError::Unexpected),
        }
    }

    /// Start a thread; returns its id. Made while disconnected, it waits for
    /// the connection, as [`HalClient::send`] does.
    pub async fn new_thread(&self, options: NewThreadOptions) -> Result<String, ClientError> {
        match self.call(Request::NewThread(options.into())).await? {
            Response::ThreadStarted { thread } => Ok(thread),
            _ => Err(ClientError::Unexpected),
        }
    }

    /// Send a message. While a turn runs it steers, unless `queue`. Made
    /// while disconnected, it waits for the connection (and goes once).
    /// `op`: random, made by the app for this one action (see
    /// [`HalClient::cancel_held`]).
    pub async fn send(
        &self,
        thread: String,
        text: String,
        images: Vec<String>,
        queue: bool,
        op: String,
    ) -> Result<(), ClientError> {
        let images = images.into_iter().map(Upload).collect();
        self.done(Request::Send { thread, text, images, queue, op: Some(op), mentions: Vec::new() })
            .await
    }

    /// Cancel a message or new thread still waiting for the connection, by
    /// its op: its call fails with [`ClientError::Cancelled`].
    /// [`ClientError::AlreadySent`] if it went to the Mac (or is done).
    pub fn cancel_held(&self, op: String) -> Result<(), ClientError> {
        self.run(|s| s.cancel_held(&op)).map_err(ClientError::from)
    }

    pub async fn stop(&self, thread: String) -> Result<(), ClientError> {
        self.done(Request::Stop { thread }).await
    }

    /// Cancel a queued message in a thread's outbox ([`OutgoingMessage::id`]).
    pub async fn unqueue(&self, thread: String, id: i64) -> Result<(), ClientError> {
        let message = u64::try_from(id).map_err(|_| ClientError::Unexpected)?;
        self.done(Request::Unqueue { thread, message }).await
    }

    /// Switch a thread to another model (a [`ModelInfo::value`] from
    /// [`HalClient::models`] for its folder), and to `effort` with it (one
    /// of that model's levels; `None`: the Mac keeps or picks one).
    ///
    /// Another provider's model for a thread that has started
    /// ([`ThreadInfo::started`]) hands it over: its session ends and the new
    /// provider gets a recap with the next message. Ask the user first, then
    /// send `handover`; without it the Mac refuses such a switch, and it
    /// refuses one while the thread is busy.
    ///
    /// `account` ([`ModelInfo::account`]) moves it to that account of the
    /// model's provider too, after the model changes; a started thread's session moves with it, stopping a reply that's
    /// running, so ask the user first.
    #[uniffi::method(default(effort = None, handover = false, account = None))]
    pub async fn set_model(
        &self,
        thread: String,
        model: String,
        effort: Option<String>,
        handover: bool,
        account: Option<String>,
    ) -> Result<(), ClientError> {
        self.done(Request::SetModel { thread, model, effort, handover, account }).await
    }

    /// Change a thread's effort: one of [`ThreadInfo::effort_levels`].
    pub async fn set_effort(&self, thread: String, effort: String) -> Result<(), ClientError> {
        self.done(Request::SetEffort { thread, effort }).await
    }

    /// Change what a thread may do unasked.
    pub async fn set_mode(&self, thread: String, mode: PermissionMode) -> Result<(), ClientError> {
        self.done(Request::SetMode { thread, mode: mode.into() }).await
    }

    /// Move a thread to work in `folder`, as a folder-gone notice's buttons
    /// do ([`FolderGoneView`]): its own folder makes the worktree again.
    /// What waited is sent there. The Mac's refusal is a
    /// [`ClientError::Host`] saying why.
    pub async fn move_thread_to_folder(
        &self,
        thread: String,
        folder: String,
    ) -> Result<(), ClientError> {
        self.done(Request::MoveThreadToFolder { thread, folder }).await
    }

    pub async fn answer_permission(
        &self,
        thread: String,
        item: i64,
        allow: bool,
        remember: bool,
    ) -> Result<(), ClientError> {
        let item = u64::try_from(item).map_err(|_| ClientError::Unexpected)?;
        self.done(Request::AnswerPermission { thread, item, allow, remember }).await
    }

    pub async fn answer_question(
        &self,
        thread: String,
        item: i64,
        answers: Vec<AnswerInfo>,
    ) -> Result<(), ClientError> {
        let item = u64::try_from(item).map_err(|_| ClientError::Unexpected)?;
        let answers = answers.into_iter().map(Into::into).collect();
        self.done(Request::AnswerQuestion { thread, item, answers }).await
    }

    /// Answer a secret request on `thread` with the value the user pasted,
    /// or none to decline. The value goes only in this request.
    pub async fn answer_secret(
        &self,
        thread: String,
        id: String,
        value: Option<String>,
    ) -> Result<(), ClientError> {
        let value = value.map(proto::SecretValue);
        self.done(Request::AnswerSecret { thread, secret: id, value }).await
    }

    /// An image's bytes (an attachment, a project's icon, a web picture a
    /// view shows). `max_px`: for a thumbnail, the longest side wanted; the
    /// Mac shrinks a bigger picture to it (an older Mac sends it whole).
    pub async fn image(
        &self,
        image: String,
        max_px: Option<u32>,
    ) -> Result<ImageData, ClientError> {
        match self.call(Request::Image { image: ImageRef(image), max_px }).await? {
            Response::Image { media_type, data_base64, scale } => {
                let bytes = BASE64.decode(data_base64).map_err(|_| ClientError::Unexpected)?;
                let scale = scale.filter(|s| s.is_finite() && *s > 0.).unwrap_or(1.);
                Ok(ImageData { media_type, bytes, scale })
            }
            _ => Err(ClientError::Unexpected),
        }
    }

    /// Mount a view of a plugin panel on the Mac (`show`: a reference such
    /// as a [`FenceMount::show`], with its `props`), `width` points wide and
    /// `height` tall (0: as tall as it draws itself). Returns its handle: its
    /// trees come in [`Changes::views`], until [`HalClient::unmount_view`]
    /// or a [`ViewUpdate::Gone`]. Made while disconnected, it mounts once
    /// connected; it's mounted again after every reconnect, with the same
    /// `project` and `thread`, as its [`PanelInfo::scope`] asks: neither for
    /// an app panel or a code block, the project (a [`ProjectInfo`]'s path,
    /// the one it was listed in by [`HalClient::panels_for`]) for a project
    /// panel, the thread's id and its project for a thread panel. The Mac
    /// refuses other mixes.
    #[uniffi::method(default(project = None, thread = None))]
    pub fn mount_view(
        &self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> u64 {
        self.run(|s| s.mount_view(show, props, width, height, project, thread))
    }

    /// Mount the panel a view's [`UiKind::Slot`] shows: `parent` is the
    /// view whose tree has it, `slot`, `show` and `props` are the slot's.
    /// Size it as [`HalClient::mount_view`] (height 0 when the slot's `fit`).
    /// Draw its trees in the slot's box; its taps go to its own handle. It
    /// takes its parent's project and thread, remounts with it after a
    /// reconnect, and goes with it: unmounting the parent unmounts it.
    /// Unmount it when the slot leaves the parent's tree, or shows
    /// something else.
    pub fn mount_slot(
        &self,
        parent: u64,
        slot: String,
        show: String,
        props: String,
        width: f32,
        height: f32,
    ) -> u64 {
        self.run(|s| s.mount_slot(parent, slot, show, props, width, height))
    }

    /// The plugin panel a tapped web link (`url`) opens in, full screen:
    /// a Mac plugin claims such links and has a phone panel for them (the
    /// same claim the Mac follows). None: open it in the browser. Mount its
    /// `panel.show` with its `props`; a [`PanelScope::Project`] panel with
    /// the project the phone shows (else the first it serves), an
    /// [`PanelScope::App`] one with none. Changes with the catalog.
    pub fn link_panel(&self, url: String) -> Option<LinkPanel> {
        self.lock().client.session().link_panel(&url)
    }

    /// The app-wide plugin panels, for the drawer, in the Mac's order. Empty
    /// until the catalog arrives (and while none has a phone layout);
    /// [`Changes::catalog`] says when it changes.
    pub fn app_panels(&self) -> Vec<PanelInfo> {
        self.lock().client.session().app_panels()
    }

    /// The plugin panels beside a conversation in `project` (a
    /// [`ProjectInfo`]'s path): the project's (those for every project, then
    /// its own), then the conversation's own ([`PanelScope::Thread`]), each
    /// in the Mac's order. Empty until the catalog arrives;
    /// [`Changes::catalog`] says when it changes. None for the "No project"
    /// group ([`projectless_key`]): the Mac shows no panel for it, nor for its
    /// conversations.
    pub fn panels_for(&self, project: String) -> Vec<PanelInfo> {
        if project == proto::PROJECTLESS_KEY {
            return Vec::new();
        }
        self.lock().client.session().panels_for(&project)
    }

    /// A mounted view's box changed.
    pub fn resize_view(&self, view: u64, width: f32, height: f32) {
        self.run(|s| s.resize_view(view, width, height));
    }

    pub fn unmount_view(&self, view: u64) {
        self.run(|s| s.unmount_view(view));
    }

    /// A handler of the view's tree fired: a node's [`UiNode::on_tap`] or
    /// [`UiNode::on_long_press`], a hotspot's action, or a markdown span's
    /// [`MdSpan::action`].
    pub fn view_action(&self, view: u64, action: String) {
        self.run(|s| s.view_action(view, action));
    }

    /// A text input of the view's tree ([`UiKind::TextInput`]) did `event`
    /// with `text` (all of it) and the cursor at byte `cursor`. Report
    /// [`InputEvent::Changed`] debounced, about 300 ms after typing stops;
    /// [`InputEvent::Submit`] at once. Made while disconnected, it's kept
    /// and reaches the Mac with the view's next mount.
    pub fn view_input(
        &self,
        view: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    ) {
        self.run(|s| s.view_input(view, input, text, cursor, event));
    }

    /// The rows `start..start + count` of a view's lazy list
    /// ([`UiKind::LazyList`]) are on screen (or about to be): the core asks the
    /// Mac for those it doesn't hold, and they come in [`Changes::rows`].
    /// Call it as the list scrolls; asking again costs nothing.
    pub fn list_rows(&self, view: u64, list: String, start: u32, count: u32) {
        self.run(|s| s.list_rows(view, &list, start, count));
    }

    /// What the view's plugin offers to run from it (the panel's ⋮ menu):
    /// what ⌘K lists for it on the Mac. [`Changes::commands`] says when
    /// they change.
    pub fn view_commands(&self, view: u64) -> Vec<UiCommand> {
        self.lock().client.run(|s| s.mounted().commands(view))
    }

    /// Run one of [`HalClient::view_commands`] in the view.
    pub fn run_view_command(&self, view: u64, command: String) {
        self.run(|s| s.run_view_command(view, command));
    }

    /// A terminal's screen ([`UiKind::Terminal`]), as text, one string per
    /// row. Ask again when [`Changes::terminals`] names it, while it's
    /// shown (at most about once a second).
    pub async fn terminal_screen(
        &self,
        view: u64,
        process: String,
    ) -> Result<TerminalScreen, ClientError> {
        match self.call(Request::TerminalScreen { view, process }).await? {
            Response::TerminalScreen { lines, cols, rows } => {
                Ok(TerminalScreen { lines, cols, rows })
            }
            _ => Err(ClientError::Unexpected),
        }
    }

    /// Lines of a file ([`UiKind::FileView`]) from `start` (0-based), at
    /// most 500: ask for those on screen as it scrolls.
    pub async fn file_lines(
        &self,
        view: u64,
        file: u32,
        start: u64,
        count: u32,
    ) -> Result<FileLines, ClientError> {
        let count = count.min(proto::MAX_FILE_LINES);
        match self.call(Request::FileLines { view, file, start, count }).await? {
            Response::FileLines { start, lines, total, done, .. } => {
                Ok(FileLines { start, lines, total, done })
            }
            _ => Err(ClientError::Unexpected),
        }
    }

    /// The app's colors for theme tokens (`accent`, `surface`,
    /// `text-muted`, …), 0xRRGGBBAA, and whether it's dark. Views and scenes
    /// come again in them.
    pub fn set_theme(&self, tokens: HashMap<String, u32>, dark: bool) {
        self.run(|s| s.set_theme(ui_tree::Theme::new(tokens, dark)));
    }

    /// An icon as a scene, drawn in [`UiColor::Current`]: tint it with the
    /// text color where it's shown. `None` for a name the Mac doesn't know,
    /// or an older Mac. A built-in one is kept for the Mac's version; a
    /// plugin's own (`"<plugin id>/<name>"`) is asked for every time, so ask
    /// again after a reconnect or a catalog change to see a new one.
    pub async fn icon(&self, name: String) -> Option<UiScene> {
        let key = format!("icon/{name}");
        let held = {
            let mut state = self.lock();
            state.client.run(|s| {
                let theme = s.mounted().theme();
                s.mounted().icon(&name).map(|scene| (scene, theme))
            })
        };
        if let Some((scene, theme)) = held {
            return scene.map(|scene| ui_tree::ui_scene(key, &scene, &theme));
        }
        let scene = match self.call(Request::Icon { name: name.clone() }).await {
            Ok(Response::Icon { scene }) => scene,
            Ok(_) | Err(ClientError::Host { .. }) => None,
            Err(_) => return None,
        };
        let theme = {
            let mut state = self.lock();
            state.client.run(|s| {
                s.mounted().keep_icon(name, scene.clone());
                s.mounted().theme()
            })
        };
        scene.map(|scene| ui_tree::ui_scene(key, &scene, &theme))
    }

    /// Hand the Mac an image to attach to a message; returns the ref to
    /// attach.
    pub async fn upload(
        &self,
        name: String,
        media_type: String,
        bytes: Vec<u8>,
    ) -> Result<String, ClientError> {
        let data_base64 = BASE64.encode(bytes);
        match self.call(Request::Upload { name, media_type, data_base64 }).await? {
            Response::Uploaded { upload } => Ok(upload.0),
            _ => Err(ClientError::Unexpected),
        }
    }
}

impl HalClient {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic mid-update may leave the session half-changed. Carrying on
        // with it beats panicking in every later call across the FFI; the
        // next reconnect replaces whatever the Mac sent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change the session, then carry out what it asks, in order.
    fn run<R>(&self, change: impl FnOnce(&mut Session) -> R) -> R {
        self.run_client(|client| client.run(change))
    }

    /// [`HalClient::run`] for a change that involves the connections too.
    fn run_client<R>(&self, change: impl FnOnce(&mut Client<session::Phone>) -> R) -> R {
        let result = change(&mut self.lock().client);
        self.drain();
        result
    }

    /// Carry out queued actions outside the lock, one thread at a time so
    /// they keep their order (frames especially).
    fn drain(&self) {
        {
            let mut state = self.lock();
            if state.draining {
                return;
            }
            state.draining = true;
        }
        let panicked = Draining(self);
        loop {
            let action = {
                let mut state = self.lock();
                let Some(action) = state.client.next_action() else {
                    // Under the same lock as the check, so nothing queued
                    // after it is left waiting for a drainer that has gone.
                    state.draining = false;
                    std::mem::forget(panicked);
                    return;
                };
                action
            };
            let p = &self.platform;
            match action {
                Action::Connect { conn, host, port } => p.open_socket(conn, host, port),
                Action::Write { conn, bytes } => p.send_bytes(conn, bytes),
                Action::Close { conn } => p.close_socket(conn),
                Action::SetTimer { timer, delay_ms } => p.set_timer(timer, delay_ms),
                Action::Paired { paths, device_id, token, host_name } => {
                    p.paired(paths.into(), device_id, Arc::new(Secret(token)), host_name);
                }
                Action::PathsChanged(paths) => p.paths_changed(paths.into()),
                Action::Wake => p.wake(),
            }
        }
    }

    /// Send `request`; resolves with its reply.
    fn call(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Response, ClientError>> + Send + 'static {
        let (responder, reply) = oneshot::channel();
        let sent = self.run(|s| s.call(request, Some(responder)));
        async move {
            sent?;
            let reply = reply.await.unwrap_or(Err(hal_remote_client::Error::Disconnected));
            reply.map_err(ClientError::from)
        }
    }

    /// Send `request`, which answers with part of an archived transcript.
    async fn archived_transcript(
        &self,
        request: Request,
    ) -> Result<ArchivedTranscript, ClientError> {
        let Response::Transcript(transcript) = self.call(request).await? else {
            return Err(ClientError::Unexpected);
        };
        let (plugins, catalog) = self.run(|s| (s.plugins(), s.mounted().catalog()));
        let items = (transcript.items.iter())
            .map(|item| views::item_view(item, item.ix, &plugins, &catalog.fences))
            .collect();
        Ok(ArchivedTranscript {
            thread: transcript.thread,
            earlier: views::to_i64(transcript.earlier),
            items,
        })
    }

    /// Send `request`, which answers with nothing to say.
    async fn done(&self, request: Request) -> Result<(), ClientError> {
        match self.call(request).await? {
            Response::Done => Ok(()),
            _ => Err(ClientError::Unexpected),
        }
    }
}

/// Lets the next caller drain if a platform call panicked mid-drain.
struct Draining<'a>(&'a HalClient);

impl Drop for Draining<'_> {
    fn drop(&mut self) {
        self.0.lock().draining = false;
    }
}

/// What [`HalClient::archive_thread`] fails with (as
/// [`ClientError::Host`]'s reason) for a thread running a turn or waiting on
/// the user: ask whether to stop it, then archive it with `force`.
#[uniffi::export]
pub fn archive_busy_error() -> String {
    proto::ARCHIVE_BUSY.to_owned()
}

/// Read the text of a pairing QR code (`HAL-PAIR-3 id=… code=… ts=… lan=…`),
/// scanned or pasted. `None`: not one. `any_host`: also loopback and Tailscale
/// names outside `.ts.net` (the emulator's `10.0.2.2` is private, so a
/// release build takes it as `lan`), for debug builds only.
#[uniffi::export]
pub fn parse_pairing_link(text: String, any_host: bool) -> Option<PairingInfo> {
    let hosts = if any_host { proto::Hosts::Any } else { proto::Hosts::Strict };
    proto::PairingLink::parse(&text, hosts).map(|link| PairingInfo {
        paths: MacPaths { mac_id: link.mac_id, tailnet: link.tailnet, lan: link.lan },
        code: Secret::new(link.code),
    })
}

/// The Bonjour service type a Mac advertises its local-network path as.
#[uniffi::export]
pub fn mdns_service() -> String {
    proto::MDNS_SERVICE.to_owned()
}

/// Whether `addr` (`<ip>:<port>`) is a local-network address the app may
/// dial: private IPv4 or unique-local IPv6, in canonical form. For picking
/// among a Bonjour answer's addresses; [`HalClient::lan_found`] checks again.
#[uniffi::export]
pub fn lan_addr_ok(addr: String) -> bool {
    proto::lan_addr_ok(&addr)
}

/// The TXT record key holding the advertising Mac's id.
#[uniffi::export]
pub fn mdns_id_key() -> String {
    proto::MDNS_ID_KEY.to_owned()
}

#[cfg(test)]
mod client_tests;
