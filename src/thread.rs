//! A conversation thread: its transcript, provider and live session.
//!
//! The transcript is an append-only list of items. Streaming deltas mutate the
//! last few items in place; `dirty_from` records the lowest index touched since
//! the view last synced so the virtualized list only re-measures what changed.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use futures::{FutureExt as _, StreamExt, future::Shared};
use gpui::{App, AppContext as _, Context, EventEmitter, SharedString, Task};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    agent::plugins::PluginHandoff,
    agent::{
        self, AgentCommand, AgentEvent, AgentSession, BlockKind, ContentBlock, ContextUsage, Delta,
        HalIntegration, Handoff, PermissionMode, PermissionRequest, StartConfig, TurnResult,
        protocol::{self, ModelUsage},
    },
    attachments::{self, Attachment},
    background::{Scheduled, Tasks},
    claude::{SessionHandoff, config_dir},
    git,
    import::ImportOrigin,
    project,
    store::{self, ThreadSnapshot, ThreadSnapshotRef, database::ThreadReader},
    tokens::{TokenLog, TurnRecord, TurnStatus},
};

mod account_move;
mod handover;

pub use account_move::{AccountMove, MoveStage, Writer, adopt_writers, writers};
pub use handover::{Asked, AwaitedBinding, Handover, ModelChange, PastSession};

pub fn model_label(value: Option<&str>) -> SharedString {
    let Some(value) = value else {
        return SharedString::new_static("Default model");
    };
    agent::plugins::model(value)
        .map(|m| m.display_name.into())
        .unwrap_or_else(|| value.to_owned().into())
}

/// Effort levels the given model accepts, per the CLI's model list.
/// `None` means the catalog hasn't loaded or doesn't know the model.
pub fn effort_levels(model: Option<&str>) -> Option<Vec<String>> {
    agent::plugins::model(model?).map(|m| m.effort_levels)
}

#[derive(Clone, Debug, PartialEq)]
pub enum ThreadStatus {
    Idle,
    /// A turn is in flight.
    Running,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum PermissionState {
    Pending(PermissionRequest),
    Allowed,
    Denied,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON as it streams in; parsed into `input` once complete.
    #[serde(skip)]
    pub partial_input: String,
    pub input: Value,
    pub output: Option<ToolOutput>,
    pub permission: Option<PermissionState>,
    /// For Agent/Task tools: what the subagent did, in order.
    #[serde(default)]
    pub subagent: Vec<SubStep>,
    /// For AskUserQuestion: the answers the user gave (question → answer).
    #[serde(default)]
    pub answers: Option<Vec<(String, String)>>,
    #[serde(default)]
    pub expanded: bool,
}

/// One step of a subagent's work, nested under its parent Agent tool call.
#[derive(Debug, Serialize, Deserialize)]
pub enum SubStep {
    Text(String),
    Tool { id: String, name: String, summary: String, status: SubStatus },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SubStatus {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ItemKind {
    User {
        text: String,
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// Who sent it, when the user didn't: `None` for what they typed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<Sender>,
        /// Kept with it for whoever draws the transcript (see [`Envelope::meta`]).
        #[serde(default, skip_serializing_if = "Meta::is_empty")]
        meta: Meta,
    },
    Assistant {
        text: String,
        streaming: bool,
    },
    Thinking {
        text: String,
        streaming: bool,
        expanded: bool,
    },
    Tool(Box<ToolCall>),
    TurnEnd {
        result: TurnResult,
        turn_cost: Option<f64>,
    },
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub kind: ItemKind,
    /// When it entered the transcript (unix seconds). `None` for items from
    /// before the app recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// Where a fork from here starts (`AppState::fork_thread_at`): for a
    /// message, the conversation just before it; for a reply or a turn's
    /// end, the conversation through it. `None` where that isn't known (other
    /// items, and those from before the app recorded it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<ResumePoint>,
    /// Where it is in the agent's own transcript: a message, a reply or a
    /// tool call. Whatever the agent keeps there (the model, folder, branch,
    /// permission mode, …) can be looked up by it. `None` for items it has
    /// no message for, and those from before the app recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<SessionMessage>,
    /// For a turn's end: the git checkout the session worked in, as the
    /// turn left it. Read just after the turn ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<git::Snapshot>,
    /// Stable turn id this item belongs to, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// A message in an agent's session transcript.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMessage {
    pub session: String,
    /// The transcript's id for it (Claude Code's `uuid`).
    pub id: String,
}

/// A point in a thread's conversation a new session can start from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResumePoint {
    /// Before anything was said: a new conversation.
    Start,
    /// Session `session`, up to its message `at` ([`AgentEvent::Checkpoint`]).
    At { session: String, at: String },
}

/// A message on its way to Claude, shown apart from the transcript until
/// Claude reads it (then it becomes a `User` item at that point).
///
/// Its delivery state, in the terms of `docs/design/provider-accounts.md`
/// §3: **Queued** is [`OutgoingState::Queued`] (not written; it may be
/// sent). **Written** is [`OutgoingState::Steering`] (written into a running
/// process, which acknowledges it by reading it), an [`InFlight`] message
/// (written to start a turn), or `unconfirmed` (written, and the process is
/// gone without acknowledging it). **Confirmed** is a `User` item in the
/// transcript and no record here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outgoing {
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub state: OutgoingState,
    /// When the user/caller originally submitted this message (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_at_ms: Option<u64>,
    /// Stable for the message's life, through restarts and being sent
    /// again: what reconciling against a provider's history would match.
    /// Rows saved before it was kept get a new one.
    #[serde(default = "new_delivery_id")]
    pub delivery: String,
    /// It was written, and the process it went to is gone without saying
    /// it read it: it may have been delivered. Never sent again on its own,
    /// and the queue behind it waits, until the user sends it again or
    /// removes it. `state` is `Queued` (so it reads as queued, with those
    /// actions, wherever the queue is shown).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// A new [`Outgoing::delivery`] id.
pub fn new_delivery_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A message written to start a turn and not acknowledged yet: it shows in
/// the transcript as `item` meanwhile, and is kept here so it can go back
/// to the queue (see [`Thread::withdraw_in_flight`]) if it turns out it
/// wasn't read (back to Queued) or may not have been (`unconfirmed`).
/// Acknowledged once the agent echoes it or answers anything in its turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InFlight {
    /// The `User` item showing it (an item id).
    pub item: u64,
    /// The turn it started.
    pub turn: String,
    /// The message as queued; its `id` is what [`Thread::written`] knows
    /// it by.
    pub message: Outgoing,
}

impl Outgoing {
    /// Waiting to be sent, and free to go on its own.
    fn sendable(&self) -> bool {
        self.state == OutgoingState::Queued && !self.unconfirmed
    }

    /// Whether it can go out with other queued messages as one (see
    /// `Thread::take_queued_batch`): sent by another thread, a plugin or a
    /// session outside the app, and not a slash command the CLI would run
    /// on its own.
    fn batches(&self) -> bool {
        self.envelope.sender.as_ref().is_some_and(|s| !s.is_user())
            && !is_lone_command(&wire_text(&self.text, &self.envelope))
    }
}

/// Where messages that can't go yet wait in the queue (see
/// `Thread::not_yet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Behind what's queued: a new message.
    Last,
    /// In front, in order: messages just taken off the front of the queue,
    /// which were next.
    First,
}

/// A message on its way to the agent (see `Thread::dispatch_all`).
struct Message {
    text: String,
    attachments: Vec<Attachment>,
    envelope: Envelope,
    submitted_at_ms: Option<u64>,
    /// Its [`Outgoing::delivery`] id, once it has one (it was queued).
    delivery: Option<String>,
    /// It may have been delivered, and the user is sending it again (see
    /// [`Outgoing::unconfirmed`]): held on the way, it keeps the mark.
    unconfirmed: bool,
}

impl From<Outgoing> for Message {
    fn from(o: Outgoing) -> Self {
        Self {
            text: o.text,
            attachments: o.attachments,
            envelope: o.envelope,
            submitted_at_ms: o.submitted_at_ms,
            delivery: Some(o.delivery),
            unconfirmed: o.unconfirmed,
        }
    }
}

/// Labels kept with a message in the app's own transcript, never sent to
/// Claude: (key, value). Keys starting `hal.` are the app's own.
pub type Meta = BTreeMap<String, String>;

/// How a message goes out, beside its text: who it's from and what the app
/// keeps with it. Only the sender's header (if any) reaches Claude.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    /// `None`: the user (or a built-in sending for them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Sender>,
    /// For whoever draws the transcript (`item-meta`), so it can show the
    /// message its own way.
    #[serde(default, skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
    /// The sender is a trusted built-in: a lone slash command goes to Claude
    /// without the header, which would stop the CLI from running it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trusted: bool,
    /// Housekeeping rather than activity: the thread keeps its place in the
    /// sidebar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
}

impl From<Option<Sender>> for Envelope {
    fn from(sender: Option<Sender>) -> Self {
        Self { sender, ..Self::default() }
    }
}

/// The message is a slash command and nothing else (`/compact`, `/compact
/// keep the plan`), so the CLI runs it rather than Claude reading it.
fn is_lone_command(text: &str) -> bool {
    let mut chars = text.trim_start().chars();
    chars.next() == Some('/') && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// Who sent a message the user didn't type at this Mac. Names are kept as
/// they were when it was sent, so the message still says who wrote it once
/// they change or go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sender {
    /// Another of the app's threads: `hal thread send`/`new` run by its
    /// Claude, or its `SendMessage`.
    Thread { id: String, title: Option<String> },
    /// A plugin, on its own behalf (`send`, `queue-message`, `start-thread`).
    Plugin { id: String, name: String },
    /// A Claude session outside the app (`SendMessage`), by the name Claude
    /// Code gave it.
    Session { name: String },
    /// The user, typing on a paired device (remote access): `device` is its
    /// id, `name` the name it paired with. Unlike the others, the user did
    /// type it, just not here. `computer`: the device is another computer
    /// running Halicarnassus, not a phone with the mobile app.
    Mobile {
        device: String,
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        computer: bool,
    },
}

/// How every [`Sender::header`] but [`Sender::Mobile`]'s ends, so it can be
/// recognized in what a peer sent (see [`Sender::strip_header`]).
const HEADER_END: &str = ", not typed by the user]";
/// How [`Sender::Mobile`]'s header starts and ends: the user typed it, on
/// their phone. Never stripped: a phone message is stored without it, so one
/// that starts with it was forged by whoever sent it.
const MOBILE_HEADER_START: &str = "[Typed by the user in the Halicarnassus mobile app on ";
/// [`Sender::Mobile`]'s header's start for another computer's app.
const COMPUTER_HEADER_START: &str = "[Typed by the user in Halicarnassus on ";
const MOBILE_HEADER_END: &str = ", over a remote connection]";

impl Sender {
    /// Whether the user typed this message (on a paired phone), as opposed to
    /// another thread, a plugin or an external session.
    pub fn is_user(&self) -> bool {
        matches!(self, Self::Mobile { .. })
    }

    /// What it refers to: `thread:<id>`, `plugin:<id>`, `session:<name>` or
    /// `mobile:<device id>` (the user's paired phone).
    pub fn reference(&self) -> String {
        match self {
            Self::Thread { id, .. } => format!("thread:{id}"),
            Self::Plugin { id, .. } => format!("plugin:{id}"),
            Self::Session { name } => format!("session:{name}"),
            Self::Mobile { device, .. } => format!("mobile:{device}"),
        }
    }

    /// What to call it in a label: the thread's title, the plugin's name, the
    /// session's name, "the mobile app on “<phone>”" or "Halicarnassus on
    /// “<computer>”".
    pub fn name(&self) -> String {
        match self {
            Self::Thread { title: Some(title), .. } => format!("“{title}”"),
            Self::Thread { id, title: None } => format!("thread {}", id.get(..8).unwrap_or(id)),
            Self::Plugin { name, .. } => name.clone(),
            Self::Session { name } => format!("“{name}”"),
            Self::Mobile { name, computer: true, .. } => format!("Halicarnassus on “{name}”"),
            Self::Mobile { name, .. } => format!("the mobile app on “{name}”"),
        }
    }

    /// The line Claude reads above a message it sent, so the recipient knows
    /// who's talking without having to work it out.
    pub fn header(&self) -> String {
        match self {
            Self::Thread { id, title: Some(title) } => {
                format!("[From thread “{title}” ({id}){HEADER_END}")
            }
            Self::Thread { id, title: None } => format!("[From thread {id}{HEADER_END}"),
            Self::Plugin { id, name } => format!("[From the “{name}” plugin ({id}){HEADER_END}"),
            Self::Session { name } => format!("[From the Claude session “{name}”{HEADER_END}"),
            Self::Mobile { name, computer: true, .. } => {
                format!("{COMPUTER_HEADER_START}“{name}”{MOBILE_HEADER_END}")
            }
            Self::Mobile { name, .. } => {
                format!("{MOBILE_HEADER_START}“{name}”{MOBILE_HEADER_END}")
            }
        }
    }

    /// `text` as Claude reads it: under this sender's header.
    pub fn with_header(&self, text: &str) -> String {
        if text.is_empty() { self.header() } else { format!("{}\n\n{text}", self.header()) }
    }

    /// `text` without a header it starts with (one `hal hook send-message`
    /// added to a peer message). The phone's header stays: it's never stored,
    /// so one in the text is the sender's own claim, and the user should see it.
    pub fn strip_header(text: &str) -> &str {
        let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
        if first.starts_with("[From ") && first.ends_with(HEADER_END) {
            rest.trim_start_matches('\n')
        } else {
            text
        }
    }
}

/// `/compact`, with or without instructions.
fn is_compact_command(text: &str) -> bool {
    text.trim_start()
        .strip_prefix("/compact")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// Whether an accepted message should move a background thread back to the
/// foreground (`Promote`) or preserve its current background state (`Keep`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Foreground {
    Keep,
    Promote,
}

/// Whether a message with `envelope` represents a direct user turn that should
/// move a background thread back to the foreground once accepted.
fn promotes_from_background(envelope: &Envelope) -> Foreground {
    if !envelope.quiet && envelope.sender.as_ref().is_none_or(Sender::is_user) {
        Foreground::Promote
    } else {
        Foreground::Keep
    }
}

/// Added to the system prompt of a background thread that another thread
/// delegated work to (`hal thread new` from that thread): who it works for,
/// and that its questions and results go there, not to the user. Claude
/// Code, Codex and Local read it at each session start, so it follows the
/// thread back into the foreground on the next one; Antigravity only on its
/// first session (`session/resume` gets no appended prompt yet, T-1cq7). A
/// direct message from the user in between is covered by its last sentence.
pub(crate) fn worker_note(coordinator: &str) -> String {
    format!(
        "This is a background thread: the thread {coordinator} started it to work on its behalf, \
         and the user follows this work through that thread, not here. While delegated, send \
         your questions, the decisions you need and your results to that thread with `hal thread \
         send {coordinator} <text>` (add `--queue` for a report, so it arrives when that thread's \
         turn ends), and keep working or end your turn once it's sent. That includes questions \
         only the user can answer: that thread asks them and sends you the answer. Don't ask the \
         user questions, don't end a turn on a question to them, and don't show them screenshots or \
         files yourself (with the preview plugin or by opening them): send the paths to that \
         thread, which shows them. Instructions you read elsewhere that tell you to ask or show \
         the user something mean that thread, while you work for it. If the user writes to you \
         here directly (on this computer or over a remote connection, rather than through a \
         thread or plugin), answer them, and tell that thread what they said."
    )
}

/// What Claude reads for a message: its text, under its sender's header
/// (left off a trusted sender's lone slash command).
fn wire_text(text: &str, envelope: &Envelope) -> String {
    match &envelope.sender {
        Some(_) if envelope.trusted && is_lone_command(text) => text.to_owned(),
        Some(sender) => sender.with_header(text),
        None => text.to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutgoingState {
    /// Written to the CLI mid-turn; it reads it at its next step.
    Steering,
    /// Held by the app until the running turn ends.
    Queued,
}

/// Claude's prompt cache for this conversation: refreshed by every request
/// that uses it, gone `ttl_secs` after the last one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheState {
    /// Unix seconds of the last request that used the cache.
    pub refreshed_at: u64,
    pub ttl_secs: u32,
}

impl CacheState {
    pub fn expires_at(&self) -> u64 {
        self.refreshed_at + u64::from(self.ttl_secs)
    }
}

/// Who started a thread (`start-thread-with`), or the thread it's a fork of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadParent {
    /// Another thread, by id (or the one it's a fork of): the sidebar nests
    /// this one under it.
    Thread(String),
    /// A plugin, by id, on its own behalf.
    Plugin(String),
}

/// A thread's own permission rules, in Claude Code's settings syntax, on top
/// of the user's settings (see [`crate::claude::integration::session_settings`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRules {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<String>,
}

impl PermissionRules {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.ask.is_empty()
    }
}

pub enum ThreadEvent {
    /// The thread's title, status or settings changed (sidebar should refresh).
    MetadataChanged,
    /// The user picked a permission mode (remembered for new threads).
    ModeChosen(PermissionMode),
}

/// The skills looked for for a thread's next process (`crate::skills`), and
/// what for: they're used only by a process started soon after, by that
/// provider, in that folder.
struct PreparedSkills {
    /// The folder looked in and the provider it was for.
    key: SkillsKey,
    /// `None`: looking failed or took too long; it starts with the app's
    /// skills and its own only.
    snapshot: Option<Arc<crate::skills::Snapshot>>,
    at: Instant,
}

/// What a process's skills depend on: the folder it works in and its
/// provider.
type SkillsKey = (PathBuf, String);

/// How long looked-for skills stay good for the start they were for.
const SKILLS_FRESH: Duration = Duration::from_secs(60);

/// Upper bound on waiting for a provider plugin to finish loading or probing
/// `detect()` before giving up on a held message.
const PROVIDER_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// A held send waiting for its provider plugin to load/probe and (for adopted
/// sessions) reconcile buffered events.
struct ProviderPending {
    id: u64,
    /// Dropped once [`PROVIDER_READY_TIMEOUT`] fires, while `ProviderPending`
    /// itself stays active so a later provider change still releases the send.
    _timeout: Option<Task<()>>,
}

/// Gate result for non-send commands targeting a live plugin session.
enum SessionCommandGate {
    /// Ready to deliver to the session (or there is no plugin session).
    Ready,
    /// Provider is still starting up or reconciling buffered events: refuse
    /// without mutating local state so the caller can retry.
    Starting(String),
    /// Provider is definitively unavailable (disabled, failed to load, or
    /// poisoned): the adopted session cannot be reached again.
    Dead(String),
}

impl EventEmitter<ThreadEvent> for Thread {}

pub struct Thread {
    /// Stable id; also the file name it's saved under.
    pub id: String,
    pub title: Option<SharedString>,
    /// Some providers can suggest a title only after their first turn.
    pending_title: Option<PendingTitle>,
    pub cwd: PathBuf,
    /// Where the session is working now, if not `cwd`: Claude can move
    /// (`cd`, a worktree), and the transcript says where to.
    pub work_dir: Option<PathBuf>,
    /// The folder the session last worked in before the thread moved to
    /// `cwd` ([`Thread::move_to_folder`]). The transcript still ends there
    /// until the session runs again, so there it means `cwd`.
    moved_from: Option<PathBuf>,
    /// The folder its session began in, once the thread has moved away from
    /// it (the first move after the session started; later ones keep it).
    /// Its agent is told so whenever a session starts (see [`move_note`]):
    /// paths earlier in the conversation may point there.
    began_in: Option<PathBuf>,
    /// The git checkout `work_dir()` is in (see [`Thread::refresh_location`]).
    pub checkout: Option<git::Checkout>,
    /// The session's transcript file, once found.
    transcript: Option<PathBuf>,
    /// Git is making the worktree this thread moved into
    /// ([`Thread::move_to_new_worktree`]): the folder it was in before.
    /// Messages wait in the outbox until the worktree is there.
    worktree_pending: Option<PathBuf>,
    /// The worktree is named after the title, which isn't in yet
    /// ([`Thread::move_to_titled_worktree`]): the repository's main checkout.
    /// `cwd` is still the folder it was in.
    worktree_naming: Option<PathBuf>,
    /// The session's transcript is being brought into the current Claude
    /// config folder in the background (see [`Thread::prepare_resume`]): the
    /// outbox id of the message that will start it. Others wait behind it.
    resume_pending: Option<u64>,
    /// The Claude config folder the session's transcript was last brought
    /// into, for the process [`Thread::start_session`] starts next.
    resume_prepared: Option<PathBuf>,
    /// The skills for the next process are being looked for
    /// ([`Thread::prepare_skills`]): the outbox id of the message that will
    /// start it. Others wait behind it.
    skills_pending: Option<u64>,
    /// The scratch folder this thread holds, if the app made one for it (a
    /// conversation started with no project; see `crate::scratch`). Shared
    /// by its forks and subthreads there, and kept when it moves into a
    /// project: the folder goes once the last thread holding it is deleted.
    pub scratch: Option<String>,
    /// Its scratch folder is known to be there (made, or found, since the
    /// app started). Until then a session doesn't start in it.
    pub scratch_ready: bool,
    /// Its scratch folder is being made ([`Thread::prepare_scratch`]): the
    /// outbox id of the message that will start the session. Others wait
    /// behind it.
    scratch_pending: Option<u64>,
    /// A message waiting for its provider plugin to load/probe (or for an
    /// adopted session to reconcile buffered events) before dispatch.
    provider_pending: Option<ProviderPending>,
    /// Set briefly when [`Thread::provider_timed_out`] releases a hung
    /// `detect()` probe so [`Thread::provider_admission`] doesn't re-hold the
    /// message for another timeout window.
    provider_wait_expired: bool,
    /// True on an adopted plugin session until its provider plugin is loaded
    /// and any buffered/orphaned/`init()`-emitted events have been drained.
    session_reconciling: bool,
    /// The skills looked for since the last process started, for the next
    /// one.
    skills_prepared: Option<PreparedSkills>,
    /// The skills the running process reported, for its `/` completion
    /// (`None`: none reported yet).
    session_skills: Option<Vec<String>>,
    /// A saved request from older versions for Claude to create a worktree
    /// at session startup. New worktrees are created by the host.
    worktree: Option<String>,
    /// Its provider. A fresh thread can await selection while plugins load.
    /// Once it has started, another provider's model hands it over (see
    /// [`Thread::hand_over`]).
    pub provider: Option<String>,
    /// The sessions it ran before being handed over to another provider,
    /// oldest first: forks from their part of the conversation go back to
    /// them.
    pub past_sessions: Vec<PastSession>,
    /// Handed over, and the new provider hasn't had the recap yet: the next
    /// message that starts a turn carries it (see [`handover::recap`]).
    handover_pending: bool,
    /// It has been bound to its provider for good (see [`Thread::is_bound`]),
    /// kept once true: unqueueing the message that bound it, or loading
    /// its transcript lazily, doesn't unbind it.
    bound: bool,
    /// Moves on each time its provider changes: a handover question asked
    /// before that doesn't answer for after it (A to B and back to A
    /// included). Saved, so a restart doesn't bring an old one back.
    binding_gen: u64,
    /// With no provider or model of its own, the preferred provider its
    /// first message waits for while it starts ([`Thread::bind_here`]): it
    /// answers for the thread's provider until it's pinned. Saved with the
    /// held message. Taking that message back keeps it, on purpose: the
    /// thread stays bound (as `bound` does), so its next message waits for
    /// the same provider.
    awaited: Option<AwaitedBinding>,
    /// The handover the composer asked the user about
    /// ([`ModelChange::Asks`]), until it's answered, another model change
    /// comes or it expires.
    handover_asked: Option<handover::Asked>,
    /// The recap went out with the running turn's message: it's had once
    /// the new agent answers anything (a reply, thinking or a tool call; see
    /// [`Thread::push`]), however the turn ends. If the turn ends or the
    /// process exits before that (not logged in, a process that dies at
    /// start), `handover_pending` stays, so the next message carries it again.
    recap_in_flight: bool,
    /// Selected model alias; `None` means the CLI default.
    pub model: Option<String>,
    /// Selected effort level; `None` means the CLI default.
    pub effort: Option<String>,
    pub mode: PermissionMode,
    /// Mode to return to once a plan is approved.
    mode_before_plan: Option<PermissionMode>,
    // Mutable only after prepare_history. Read-only host calls can fill the
    // deferred cache through a shared borrow.
    items: Vec<Item>,
    deferred: Option<DeferredItems>,
    pub status: ThreadStatus,
    pub session_id: Option<String>,
    /// The concrete model the CLI reported for the current session.
    pub resolved_model: Option<String>,
    pub turn_started: Option<Instant>,
    pub total_cost: f64,
    /// Editing this plugin's source (a Customize thread): gets the plugin
    /// authoring system prompt.
    pub plugin_source: Option<String>,
    /// Who started it, if a thread or plugin did.
    pub parent: Option<ThreadParent>,
    /// The thread that delegated this one to work for it (the agent that ran
    /// `hal thread new`), whatever the sidebar parent is. While this thread is
    /// in the background, its agent sends questions and results there rather
    /// than asking the user (see [`worker_note`]).
    pub reports_to: Option<String>,
    /// Appended to the system prompt of every session it starts.
    pub instructions: Option<String>,
    /// Its own permission rules, passed to every session it starts.
    pub rules: PermissionRules,
    pub created_at: u64,
    /// Last activity (unix seconds), for sidebar ordering and ages.
    pub updated_at: u64,
    /// Latest context-window breakdown reported by the CLI.
    pub context: Option<ContextUsage>,
    /// How many times its conversation was compacted, on request or by the
    /// agent near the context limit. Counted from when this was recorded.
    pub compactions: u32,
    /// Background commands, monitors and subagents its sessions ran.
    pub tasks: Tasks,
    /// A turn ended that the user hasn't looked at yet (see
    /// [`Thread::set_finished_unseen`]).
    finished_unseen: bool,
    /// Running in the background: finished/error alerts and unseen badges are
    /// muted, while needs-input prompts still alert and direct user messages
    /// move it back to the foreground.
    background: bool,
    context_poll: ContextPoll,
    /// The folder the session's newest copy is in: for Claude Code, the
    /// config folder it last ran in (see `claude::config_dir`).
    session_dir: Option<PathBuf>,
    /// The provider account it runs on (docs/design/provider-accounts.md
    /// §2), for a provider that keeps accounts
    /// ([`agent::accounts::keeps_accounts`]). Once it's bound
    /// ([`Thread::is_bound`]) this is its binding, which only a move the
    /// user confirms changes. Before that it's the account the source of
    /// its model named (a request's, a parent's, a saved default's), or
    /// `None` for the provider's default when it binds.
    account: Option<String>,
    /// The account list's revision `account` was bound at.
    account_revision: Option<u64>,
    /// An imported session whose folder's account isn't known yet (its
    /// list isn't acked or durably kept): `account` stays unset, and the
    /// thread binds to that folder's owner once it's known, never to the
    /// default or `main` meanwhile ([`Thread::bind_account`]).
    account_from_folder: bool,
    /// Its unfinished move to another account (see `account_move`).
    account_move: Option<AccountMove>,
    /// Its row named a move when it was loaded, whether or not that move
    /// was taken: a process handed over with no login is never given one
    /// then ([`Thread::adopt`]), since which account started it can't be
    /// told from the thread.
    move_when_loaded: bool,
    /// This entity left the app (archived or deleted): a copy of its move
    /// isn't taken and none starts. A thread brought back is a new entity.
    moves_detached: bool,
    /// The last move's fence: counts every pick of an account, saved, never
    /// going back (see `account_move`).
    move_op: u64,
    /// The current move's `op` (0: none), for copies in the background.
    /// The config folder changed mid-turn: end the process once the turn is
    /// over, so the next message starts in the new folder.
    restart_after_turn: bool,
    /// The login its process was started on (see `accounts::is_stale`):
    /// kept with the process, across a restart in place too.
    process_login: Option<agent::accounts::Login>,
    /// A message waits for a stale process's turn to end, and it said so
    /// (once a wait).
    stale_noticed: bool,
    /// Messages steered or queued, not yet in the transcript.
    pub outbox: Vec<Outgoing>,
    /// Messages written to start a turn, shown in the transcript, and not
    /// acknowledged by the agent yet, oldest first.
    in_flight: Vec<InFlight>,
    next_outgoing_id: u64,
    /// Messages written to the CLI and not yet echoed back, oldest first.
    written: VecDeque<Written>,
    pub cache: Option<CacheState>,
    /// Unix seconds when the current API response started (the request time,
    /// near enough, for the cache).
    request_started: Option<u64>,
    /// The running turn is housekeeping (a quiet message started it and
    /// nothing else was sent since): its end isn't activity either.
    quiet_turn: bool,
    /// The last turn to end was housekeeping (see `quiet_turn`).
    last_turn_quiet: bool,
    /// A fork: the next process starts a new session from `session_id`'s.
    pub fork_pending: bool,
    /// With `fork_pending`: only `session_id`'s conversation up to this
    /// checkpoint (a fork from an earlier point).
    pub resume_at: Option<String>,
    /// The session's latest checkpoint ([`AgentEvent::Checkpoint`]): where
    /// a fork from now on would start.
    checkpoint: Option<ResumePoint>,
    /// Items from this one on may still be waiting for their message's id
    /// (see [`Thread::name_message`]).
    unnamed_from: u64,
    /// The last event (stderr aside) was a message of the user's side the
    /// agent took in (ours echoed, or a peer's): a checkpoint right after it
    /// names it.
    took_in_message: bool,
    /// The turn took in some input since the last one ended: a message of
    /// ours (echoed, or a `/compact` run), a peer's, or one the CLI made
    /// (a task notification, a wakeup) or a tool's result. A turn that ends
    /// without was a slash command's (see [`take_command`]).
    turn_took_input: bool,
    /// Messages sent as one (see `Thread::dispatch_all`): the first one's
    /// item id, and the others'. The CLI makes one checkpoint for the
    /// message, given to the first, and to them with it (see
    /// [`Thread::name_message`]).
    batch_tail: Option<(u64, Vec<u64>)>,
    /// Tests: act as a session that echoes would, without one.
    #[cfg(test)]
    test_echoes: bool,
    /// Imported from another app: where from (see `crate::import`).
    pub imported: Option<ImportOrigin>,
    /// Tokens per API request and per turn (`token-usage`).
    pub tokens: TokenLog,
    /// Per-turn attribution and timing metadata going forward.
    pub turns: Vec<TurnRecord>,
    /// Highest transcript item id inherited from a parent thread on fork.
    pub forked_from_item: Option<u64>,
    /// Stable id of the turn currently in flight, if any.
    active_turn: Option<String>,
    /// Token usage changed since plugins last heard (see
    /// [`Thread::take_tokens_changed`]).
    tokens_changed: bool,
    /// Changes with `tokens` (`token-usage-revision`; see
    /// [`crate::tokens::next_revision`]).
    pub tokens_revision: u64,
    /// The main agent's latest message, whose usage may still come.
    open_message: OpenMessage,
    /// The running turn's usage, waiting for its end.
    turn_usage: Option<Vec<ModelUsage>>,

    next_item_id: u64,
    dirty_from: Option<usize>,
    /// Changed since last saved to disk.
    persist_dirty: bool,
    persist_from: usize,
    pub persisted_empty: bool,

    session: Option<AgentSession>,
    /// Bumped on every spawn so events from a dead process are ignored.
    generation: u64,
    /// When the process last reported anything (unix seconds): once nothing
    /// is running or waiting, it has been idle since (see [`Thread::end_if_idle`]).
    active_at: u64,
    /// What the process has scheduled to run later.
    scheduled: Scheduled,
    /// Cumulative cost reported by the current process (resets on respawn).
    process_cost: f64,
    /// The process resumed a session and hasn't ended a turn yet: its
    /// running total may start from the session's earlier cost, which
    /// isn't known, so the difference isn't the turn's.
    process_resumed: bool,
    stderr_tail: VecDeque<String>,

    // Streaming bookkeeping for the current assistant message.
    current_message: String,
    block_items: HashMap<usize, usize>,
    /// Items created by streaming, per message id, so the authoritative
    /// `assistant` message can be matched back to them.
    streamed: HashMap<String, StreamedItems>,

    _events: Option<Task<()>>,
    _ticker: Option<Task<()>>,
    /// The running [`Thread::refresh_location`].
    _location: Option<Task<()>>,
}

/// What [`Thread::imported`] makes a thread from.
pub struct ImportedThread {
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: PermissionMode,
    /// The agent provider plugin; `None`: Claude Code.
    pub provider: Option<String>,
    /// The session to carry on from (forked on the first message).
    pub session: Option<String>,
    /// Where a Claude Code session's transcript is.
    pub claude_config_dir: Option<PathBuf>,
    /// The provider account whose folder the session is in (`None`: `main`,
    /// for a provider with accounts).
    pub account: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub origin: ImportOrigin,
    pub items: Vec<ItemKind>,
}

/// A provider needs a completed turn before it can name the thread.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingTitle {
    model: agent::utility::Model,
    excerpt: String,
    placeholder: Option<String>,
}

/// A thread's live process and mid-turn state, handed from one build of the
/// app to the next across an `exec` (see `crate::handoff`). The transcript
/// itself goes through the normal save.
#[derive(Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a persisted handoff: each flag is a field of the thread it restores, not a state"
)]
pub struct ThreadHandoff {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_title: Option<PendingTitle>,
    /// A Claude Code session the app runs itself.
    #[serde(default)]
    pub session: Option<SessionHandoff>,
    /// Or a provider plugin's session.
    #[serde(default)]
    pub plugin: Option<PluginHandoff>,
    /// A turn was running, for this long.
    pub running_for_ms: Option<u64>,
    process_cost: f64,
    /// See `Thread::process_resumed`.
    #[serde(default)]
    process_resumed: bool,
    stderr_tail: Vec<String>,
    current_message: String,
    block_items: Vec<(usize, usize)>,
    streamed: Vec<(String, StreamedItems)>,
    /// Tool input JSON still streaming in, by item index.
    partial_inputs: Vec<(usize, String)>,
    resolved_model: Option<String>,
    restart_after_turn: bool,
    /// See `Thread::process_login`. A process with none is stale once the
    /// app trusts a list.
    #[serde(default)]
    process_login: Option<agent::accounts::Login>,
    /// `process_login` is the process's, settled: from a build that records
    /// logins, it travels as it is and is never worked out again. Older
    /// builds didn't hand either over: the first adoption works it out
    /// once (`accounts::legacy_login`) and pins it.
    #[serde(default)]
    login_pinned: bool,
    mode_before_plan: Option<PermissionMode>,
    /// Messages written and not yet echoed (see `Thread::written`): their
    /// outbox ids.
    #[serde(default)]
    written: Vec<Option<u64>>,
    /// Their texts as written, in the same order. Builds before echoes were
    /// matched by text left it out; their messages match by position.
    #[serde(default)]
    written_text: Vec<Option<String>>,
    #[serde(default)]
    request_started: Option<u64>,
    /// Crons and wakeups the process holds (see `Thread::scheduled`).
    #[serde(default)]
    scheduled: Scheduled,
    /// See `Thread::open_message`.
    #[serde(default)]
    open_message: OpenMessage,
    /// See `Thread::turn_usage`.
    #[serde(default)]
    turn_usage: Option<Vec<ModelUsage>>,
    /// See `Thread::active_turn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_turn: Option<String>,
    /// See `Thread::recap_in_flight`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    recap_in_flight: bool,
}

/// The main agent's latest message (see `Thread::open_message`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct OpenMessage {
    id: String,
    /// The first item id it could have made: its usage points at its
    /// first item.
    first_item: u64,
    /// Where its usage is in the token log, once it is.
    request: Option<usize>,
}

impl OpenMessage {
    fn new(id: &str, first_item: u64) -> Self {
        OpenMessage { id: id.to_owned(), first_item, request: None }
    }
}

/// Bookkeeping for `get_context_usage` requests.
#[derive(Default)]
struct ContextPoll {
    /// A request is outstanding (sent at this time).
    in_flight: Option<Instant>,
    /// Something changed while a request was outstanding: ask again after it.
    stale: bool,
    last_update: Option<Instant>,
    /// The CLI rejected the request; stop asking for this process.
    unsupported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamedKind {
    Text,
    Thinking,
}

/// The items one message streamed: their kind, their index in the
/// transcript, and whether the complete message has been matched to them.
type StreamedItems = Vec<(StreamedKind, usize, bool)>;

pub type HistoryLoad = Shared<Task<Result<(), String>>>;

struct DeferredItems {
    reader: ThreadReader,
    loading: Option<HistoryLoad>,
    count: usize,
    ids: std::cell::OnceCell<Vec<u64>>,
    // The first interrupted item repaired on read goes into the next save.
    body: std::cell::OnceCell<(Vec<Item>, usize)>,
}

impl Thread {
    /// The process id of its live agent session, if it has one.
    pub fn session_pid(&self) -> Option<i32> {
        self.session.as_ref().and_then(AgentSession::pid)
    }

    /// The provider plugin running its live agent session, if it has one.
    pub fn session_provider(&self) -> Option<&str> {
        self.session.as_ref().map(AgentSession::provider)
    }

    #[cfg(test)]
    pub fn new(
        cwd: PathBuf,
        model: Option<String>,
        effort: Option<String>,
        mode: PermissionMode,
    ) -> Self {
        Self::with_provider(cwd, model, effort, mode, None)
    }

    /// A saved or imported provider is authoritative, including while plugins
    /// are loading. Older Claude models can contain colons (Bedrock ids).
    pub(crate) fn with_provider(
        cwd: PathBuf,
        model: Option<String>,
        effort: Option<String>,
        mode: PermissionMode,
        provider: Option<String>,
    ) -> Self {
        let model = model.map(|value| match provider.as_deref() {
            Some(id) if !value.strip_prefix(id).is_some_and(|rest| rest.starts_with(':')) => {
                format!("{id}:{value}")
            }
            Some(_) => value,
            None => agent::plugins::qualify_model(value),
        });
        let provider = provider.or_else(|| model.as_deref().and_then(agent::plugins::provider_of));
        let now = store::now_unix();
        Thread {
            id: uuid::Uuid::new_v4().to_string(),
            title: None,
            pending_title: None,
            checkout: git::checkout(&cwd),
            cwd,
            work_dir: None,
            moved_from: None,
            began_in: None,
            transcript: None,
            worktree_pending: None,
            worktree_naming: None,
            resume_pending: None,
            resume_prepared: None,
            skills_pending: None,
            scratch: None,
            scratch_ready: false,
            scratch_pending: None,
            provider_pending: None,
            provider_wait_expired: false,
            session_reconciling: false,
            skills_prepared: None,
            session_skills: None,
            worktree: None,
            provider,
            past_sessions: Vec::new(),
            handover_pending: false,
            bound: false,
            binding_gen: 0,
            handover_asked: None,
            awaited: None,
            recap_in_flight: false,
            model,
            effort,
            mode,
            mode_before_plan: None,
            items: Vec::new(),
            deferred: None,
            status: ThreadStatus::Idle,
            session_id: None,
            resolved_model: None,
            turn_started: None,
            total_cost: 0.,
            plugin_source: None,
            parent: None,
            reports_to: None,
            instructions: None,
            rules: PermissionRules::default(),
            created_at: now,
            updated_at: now,
            context: None,
            compactions: 0,
            tasks: Tasks::default(),
            finished_unseen: false,
            background: false,
            context_poll: ContextPoll::default(),
            session_dir: None,
            account: None,
            account_revision: None,
            account_from_folder: false,
            account_move: None,
            move_when_loaded: false,
            moves_detached: false,
            move_op: 0,
            restart_after_turn: false,
            process_login: None,
            stale_noticed: false,
            outbox: Vec::new(),
            in_flight: Vec::new(),
            next_outgoing_id: 0,
            written: VecDeque::new(),
            cache: None,
            request_started: None,
            quiet_turn: false,
            last_turn_quiet: false,
            fork_pending: false,
            resume_at: None,
            checkpoint: None,
            unnamed_from: 0,
            took_in_message: false,
            turn_took_input: false,
            batch_tail: None,
            #[cfg(test)]
            test_echoes: false,
            imported: None,
            tokens: TokenLog::default(),
            turns: Vec::new(),
            forked_from_item: None,
            active_turn: None,
            tokens_changed: false,
            tokens_revision: crate::tokens::next_revision(),
            open_message: OpenMessage::default(),
            turn_usage: None,
            next_item_id: 0,
            dirty_from: None,
            persist_dirty: false,
            persist_from: 0,
            persisted_empty: false,
            session: None,
            generation: 0,
            active_at: now,
            scheduled: Scheduled::default(),
            process_cost: 0.,
            process_resumed: false,
            stderr_tail: VecDeque::new(),
            current_message: String::new(),
            block_items: HashMap::new(),
            streamed: HashMap::new(),
            _events: None,
            _ticker: None,
            _location: None,
        }
    }

    /// The account the source of its model named (see
    /// `app_state::resolve_parentless_thread`), for a thread that hasn't
    /// bound yet; only for a provider that keeps accounts.
    pub fn with_account(mut self, account: Option<String>) -> Self {
        self.account = account
            .filter(|_| self.provider.as_deref().is_some_and(agent::accounts::keeps_accounts));
        self
    }

    /// A thread created before providers loaded follows its project's default
    /// (else the global new-thread default) until a model is selected or its
    /// first turn pins the provider.
    pub fn effective_model(&self, cx: &App) -> Option<String> {
        self.effective_binding(cx).0
    }

    /// [`Thread::effective_model`], with the account from the same source
    /// (§2): its own, the awaited preference's (saved with it), or the
    /// default the project or global setting saved. `None` where the
    /// provider's current default decides when it binds.
    fn effective_binding(&self, cx: &App) -> (Option<String>, Option<String>) {
        match (&self.model, &self.provider, &self.awaited) {
            (None, None, Some(awaited)) => (
                awaited
                    .model
                    .clone()
                    .or_else(|| agent::plugins::first_model_for(&awaited.provider, cx)),
                awaited.account(),
            ),
            (None, None, None) => match agent::plugins::default_binding_for(&self.cwd, cx) {
                Some((model, account)) => (Some(model), account),
                None => (None, None),
            },
            (model, ..) => (model.clone(), self.account.clone()),
        }
    }

    pub fn effective_provider(&self, cx: &App) -> Option<String> {
        self.provider
            .clone()
            .or_else(|| self.awaited_provider().map(str::to_owned))
            .or_else(|| self.effective_model(cx).as_deref().and_then(agent::plugins::provider_of))
    }

    /// The preferred provider its first message waits for, while the
    /// thread has none of its own ([`Thread::bind_here`]).
    pub fn awaited_provider(&self) -> Option<&str> {
        if self.provider.is_some() || self.model.is_some() {
            return None;
        }
        self.awaited.as_ref().map(|a| a.provider.as_str())
    }

    /// True before the thread has started, sent a message, or had anything queued,
    /// and when it was not spawned as a child of another thread or plugin.
    pub fn is_untouched(&self) -> bool {
        !self.has_started()
            && !self.bound
            && self.item_count() == 0
            && self.outbox.is_empty()
            && self.parent.is_none()
    }

    /// Apply a target project's resolved defaults when an untouched parentless
    /// thread moves into that project (e.g. via the composer's ⌥O menu).
    #[expect(
        clippy::too_many_arguments,
        reason = "the resolved defaults, as `resolve_parentless_thread` gives them"
    )]
    pub fn apply_project_defaults(
        &mut self,
        provider: Option<String>,
        model: Option<String>,
        account: Option<String>,
        effort: Option<String>,
        update_model: bool,
        update_effort: bool,
        cx: &mut Context<Self>,
    ) {
        // A thread that is bound, holds input or has history keeps its
        // account and binding generation (§2).
        if !self.is_untouched() {
            return;
        }
        let mut changed = false;
        if update_model {
            let next_model = model.map(|value| match provider.as_deref() {
                Some(id) if !value.strip_prefix(id).is_some_and(|rest| rest.starts_with(':')) => {
                    format!("{id}:{value}")
                }
                Some(_) => value,
                None => agent::plugins::qualify_model(value),
            });
            let next_provider =
                provider.or_else(|| next_model.as_deref().and_then(agent::plugins::provider_of));
            let next_account = account
                .filter(|_| next_provider.as_deref().is_some_and(agent::accounts::keeps_accounts));
            if self.provider != next_provider
                || self.model != next_model
                || self.account != next_account
            {
                self.set_provider(next_provider);
                self.model = next_model;
                self.set_account(next_account);
                changed = true;
            }
        }
        if update_effort && self.effort != effort {
            self.effort = effort;
            changed = true;
        }
        if changed {
            self.persist_dirty = true;
            cx.emit(ThreadEvent::MetadataChanged);
            cx.notify();
        }
    }

    /// The Claude config folder its session last ran in (tests).
    #[cfg(test)]
    pub fn session_dir(&self) -> Option<&std::path::Path> {
        self.session_dir.as_deref()
    }

    /// The provider an import carries on with: the one it names, else its
    /// model's, else Claude Code.
    pub fn imported_provider(provider: Option<String>, model: Option<&str>) -> String {
        provider
            .or_else(|| model.and_then(agent::plugins::provider_of))
            .unwrap_or_else(|| agent::CLAUDE.into())
    }

    /// Whether an import on `provider` from a config folder
    /// (`session_dir`), naming no account, waits for that folder's account
    /// ([`Self::account_from_folder`]) when the owner isn't known yet: the
    /// store must need accounts before its row is saved (`import::create`).
    pub fn import_waits_for_account(
        provider: &str,
        account: Option<&str>,
        session_dir: bool,
    ) -> bool {
        account.is_none() && session_dir && agent::accounts::keeps_accounts(provider)
    }

    /// A thread made from a conversation imported from another app (see
    /// `crate::import`): its transcript as given, and the session it
    /// continues, which its first message forks so the original is left
    /// alone.
    pub fn imported(setup: ImportedThread) -> Self {
        let provider = Some(Self::imported_provider(setup.provider, setup.model.as_deref()));
        let mut thread =
            Self::with_provider(setup.cwd, setup.model, setup.effort, setup.mode, provider);
        thread.title = setup.title.map(Into::into);
        // Antigravity ACP has no session/fork: imported sessions resume in place.
        thread.fork_pending =
            setup.session.is_some() && thread.provider.as_deref() != Some("hal.antigravity");
        thread.session_id = setup.session;
        thread.session_dir = setup.claude_config_dir;
        // It binds to the account whose folder holds it (§3 "Imports"), so
        // a later default never copies it to another login: `main` when
        // the importer names no folder, or one that's no account's (its
        // resume then holds once accounts were used, as it does for one
        // that's another account's through a link). While that isn't
        // known, it binds to nothing yet.
        thread.account = setup.account;
        thread.account_from_folder = Self::import_waits_for_account(
            thread.provider.as_deref().unwrap_or_default(),
            thread.account.as_deref(),
            thread.session_dir.is_some(),
        );
        if thread.account.is_none() && !thread.account_from_folder {
            thread.account = thread
                .provider
                .as_deref()
                .filter(|p| agent::accounts::keeps_accounts(p))
                .map(|_| agent::accounts::MAIN.to_owned());
        }
        thread.bind_account();
        thread.created_at = setup.created_at;
        thread.updated_at = setup.updated_at;
        thread.imported = Some(setup.origin);
        for kind in setup.items {
            thread.push(kind);
        }
        thread.persist_dirty = true;
        thread
    }

    /// Restore a saved thread. The Claude Code session is resumed lazily on
    /// the next message via `--resume`.
    pub fn from_snapshot(snapshot: ThreadSnapshot) -> Self {
        let mut thread = Self::from_snapshot_as_is(snapshot);
        thread.settle_interrupted();
        thread
    }

    /// Handoffs refer to positions in the running transcript. Recovery
    /// notices also append to the saved items. Idle threads need only a
    /// header until a pane, provider or other history consumer asks.
    pub fn restore(reader: ThreadReader, handed_over: bool) -> anyhow::Result<Option<Self>> {
        let Some((mut snapshot, count)) = reader.header()? else { return Ok(None) };
        // Saved before `bound` was: a transcript (not loaded yet) counts.
        let legacy_bound = snapshot.bound.is_none() && count != 0;
        let deferred = count != 0
            && !handed_over
            && snapshot.worktree_pending.is_none()
            && snapshot.resume_pending.is_none()
            && snapshot.skills_pending.is_none()
            && snapshot.scratch_pending.is_none()
            && snapshot.in_flight.is_empty()
            && snapshot.account_move.is_none()
            && !snapshot.outbox.iter().any(|o| o.state == OutgoingState::Steering);
        if !deferred && count != 0 {
            snapshot.items = reader.items()?;
            anyhow::ensure!(
                snapshot.items.len() == count,
                "stored item count changed for {}",
                snapshot.id
            );
        }
        let mut thread = Self::restore_snapshot(snapshot, true);
        thread.bound |= legacy_bound;
        if legacy_bound {
            thread.bind_legacy_account();
        }
        if !handed_over {
            thread.settle_interrupted();
        }
        if deferred {
            thread.persisted_empty = false;
            thread.deferred = Some(DeferredItems {
                reader,
                count,
                ids: Default::default(),
                body: Default::default(),
                loading: None,
            });
        }
        Ok(Some(thread))
    }

    /// Its transcript waits to be loaded (see [`Thread::restore`]).
    #[cfg(test)]
    pub fn history_deferred(&self) -> bool {
        self.deferred.is_some()
    }

    pub fn item_count(&self) -> usize {
        self.deferred.as_ref().map_or(self.items.len(), |stored| stored.count)
    }

    /// Plugins can ask for keys alone, even across all sidebar threads.
    pub fn item_ids(&self) -> anyhow::Result<impl Iterator<Item = u64> + '_> {
        let mut keys = &[][..];
        let mut items = self.items.as_slice();
        if let Some(stored) = &self.deferred {
            if let Some((body, _)) = stored.body.get() {
                items = body;
            } else {
                keys = match stored.ids.get() {
                    Some(ids) => ids,
                    None => {
                        let ids = stored.reader.item_ids()?;
                        anyhow::ensure!(
                            ids.len() == stored.count,
                            "missing items in thread {}",
                            self.id
                        );
                        stored.ids.get_or_init(|| ids)
                    }
                };
            }
        }
        Ok(keys.iter().copied().chain(items.iter().map(|item| item.id)))
    }

    /// Shared host reads (including secondary panes) and CLI inspection.
    /// Failed reads leave the keys intact and can be retried.
    pub fn history(&self) -> Result<&[Item], String> {
        let Some(stored) = &self.deferred else { return Ok(&self.items) };
        if let Some((items, _)) = stored.body.get() {
            return Ok(items);
        }
        let items = Self::read_history(&stored.reader, &self.id)?;
        Self::cache_history(stored, items, &self.id)
    }

    fn read_history(reader: &ThreadReader, id: &str) -> Result<(Vec<Item>, usize), String> {
        let mut items =
            reader.items().map_err(|err| format!("Couldn't load thread {id}: {err:#}"))?;
        let from = Self::settle_items(&mut items);
        Ok((items, from))
    }

    fn cache_history<'a>(
        stored: &'a DeferredItems,
        body: (Vec<Item>, usize),
        id: &str,
    ) -> Result<&'a [Item], String> {
        if body.0.len() != stored.count {
            return Err(format!("Stored item count changed for thread {id}"));
        }
        Ok(&stored.body.get_or_init(|| body).0)
    }

    /// Mounted panes and CLI requests can await one shared background read.
    /// A synchronous provider/plugin operation may already have loaded or
    /// changed the transcript by the time that read completes.
    pub fn load_history(&mut self, cx: &mut Context<Self>) -> Option<HistoryLoad> {
        let stored = self.deferred.as_mut()?;
        if stored.body.get().is_some() {
            return None;
        }
        if let Some(load) = &stored.loading {
            return Some(load.clone());
        }
        let id = self.id.clone();
        let reader = stored.reader.clone();
        let load = cx
            .spawn(async move |thread, cx| {
                let body =
                    cx.background_spawn(async move { Self::read_history(&reader, &id) }).await;
                thread
                    .update(cx, |thread, _| {
                        if let Some(stored) = &mut thread.deferred {
                            stored.loading = None;
                            if stored.body.get().is_none() {
                                Self::cache_history(stored, body?, &thread.id)?;
                            }
                            thread.take_cached_history();
                        }
                        Ok(())
                    })
                    .map_err(|err| err.to_string())?
            })
            .shared();
        stored.loading = Some(load.clone());
        Some(load)
    }

    /// Promote the read cache before a turn or another transcript mutation.
    pub fn prepare_history(&mut self) -> Result<(), String> {
        if self.deferred.is_some() {
            self.history()?;
            self.take_cached_history();
        }
        Ok(())
    }

    fn take_cached_history(&mut self) {
        if let Some(stored) = &mut self.deferred
            && let Some((items, from)) = stored.body.take()
        {
            self.set_items(items);
            self.persist_from = self.persist_from.min(from);
            self.deferred = None;
        }
    }

    fn set_items(&mut self, items: Vec<Item>) {
        self.next_item_id = items.iter().map(|i| i.id + 1).max().unwrap_or(0);
        self.unnamed_from = self.next_item_id;
        self.items = items;
    }

    fn from_snapshot_as_is(snapshot: ThreadSnapshot) -> Self {
        Self::restore_snapshot(snapshot, false)
    }

    fn restore_snapshot(mut snapshot: ThreadSnapshot, persisted: bool) -> Self {
        // Saved while git was making the worktree it moved into: whether git
        // finished isn't known, so it goes back to where it was.
        let moved_to = snapshot
            .worktree_pending
            .take()
            .map(|before| std::mem::replace(&mut snapshot.cwd, before));
        let provider = snapshot
            .provider
            .or_else(|| snapshot.model.as_deref().and_then(agent::plugins::provider_of))
            .or_else(|| {
                (snapshot.session_id.is_some() || snapshot.worktree.is_some())
                    .then(|| agent::CLAUDE.into())
            });
        let mut thread = Self::with_provider(
            snapshot.cwd,
            snapshot.model,
            snapshot.effort,
            snapshot.mode,
            provider,
        );
        thread.id = snapshot.id;
        thread.title = snapshot.title.map(Into::into);
        thread.session_id = snapshot.session_id;
        thread.total_cost = snapshot.total_cost;
        thread.created_at = snapshot.created_at;
        thread.plugin_source = snapshot.plugin_source;
        thread.parent = snapshot.parent;
        thread.reports_to = snapshot.reports_to;
        thread.instructions = snapshot.instructions;
        thread.rules = snapshot.rules;
        thread.updated_at = snapshot.updated_at;
        thread.context = snapshot.context;
        thread.compactions = snapshot.compactions;
        thread.tasks = snapshot.tasks;
        thread.background = snapshot.background;
        thread.finished_unseen = snapshot.finished_unseen && !snapshot.background;
        thread.session_dir = snapshot.session_dir;
        thread.account = snapshot.account.filter(|id| agent::accounts::valid_id(id));
        thread.account_revision = snapshot.account_revision;
        thread.account_from_folder = snapshot.account_from_folder && thread.account.is_none();
        thread.move_op = snapshot.move_op.max(snapshot.account_move.as_ref().map_or(0, |m| m.op));
        thread.move_when_loaded = snapshot.account_move.is_some();
        thread.account_move = snapshot.account_move.filter(|m| {
            agent::accounts::valid_id(&m.to)
                && agent::accounts::valid_id(&m.from)
                && thread.account.as_deref() == Some(m.from.as_str())
        });
        if snapshot.work_dir.is_some() {
            thread.work_dir = snapshot.work_dir;
            thread.checkout = git::checkout(thread.work_dir());
        }
        thread.moved_from = snapshot.moved_from;
        thread.began_in = snapshot.began_in;
        thread.scratch = snapshot.scratch.filter(|id| crate::scratch::valid_id(id));
        thread.worktree = snapshot.worktree;
        if let Some(name) = &thread.worktree
            && thread.session_id.is_none()
            && let Some(main) = thread.checkout.as_ref().and_then(|c| c.main.clone())
        {
            thread.checkout = Some(claude_worktree_checkout(main, name));
        }
        thread.set_items(snapshot.items);
        if persisted {
            thread.persist_from = usize::MAX;
            thread.persisted_empty = thread.items.is_empty();
        }

        thread.outbox = snapshot.outbox;
        thread.in_flight = snapshot.in_flight;
        thread.next_outgoing_id = thread
            .outbox
            .iter()
            .chain(thread.in_flight.iter().map(|f| &f.message))
            .map(|o| o.id + 1)
            .max()
            .unwrap_or(0);
        thread.cache = snapshot.cache;
        thread.fork_pending = snapshot.fork_pending;
        thread.resume_at = snapshot.resume_at.filter(|_| thread.fork_pending);
        thread.checkpoint = snapshot.checkpoint;
        thread.imported = snapshot.imported;
        thread.tokens = snapshot.tokens;
        thread.turns = snapshot.turns;
        thread.forked_from_item = snapshot.forked_from_item;
        thread.past_sessions = snapshot.past_sessions;
        thread.handover_pending = snapshot.handover_pending;
        thread.binding_gen = snapshot.binding_gen;
        thread.awaited = snapshot.awaited;
        thread.bound = snapshot.bound == Some(true) || thread.bound_by_state();
        if !snapshot.knows_accounts {
            thread.bind_legacy_account();
        }
        if let Some(path) = moved_to {
            let waiting =
                if thread.outbox.is_empty() { "" } else { " Your message is still queued." };
            // Still where it was: the worktree was waiting for its name.
            let what = if path == thread.cwd {
                "before its new worktree was made".to_owned()
            } else {
                format!("while git was making the worktree {}", path.display())
            };
            thread
                .notice(format!("The app quit {what}, so this thread stayed here.{waiting}"), true);
        }
        // Saved while a message waited for the session to be brought over:
        // it's still in the outbox, queued, for the user to send again.
        if let Some(id) =
            snapshot.resume_pending.or(snapshot.skills_pending).or(snapshot.scratch_pending)
            && thread.outbox.iter().any(|o| o.id == id)
        {
            thread.notice(
                "The app quit before your message went out. It's still queued: send it from here, \
                 or take it back to edit."
                    .to_owned(),
                true,
            );
        }
        thread
    }

    /// Anything mid-flight when the app quit is over now.
    fn settle_interrupted(&mut self) {
        // The app quit, and the session's processes with it.
        self.tasks.session_ended();
        self.active_turn = None;
        for turn in &mut self.turns {
            if turn.status == TurnStatus::Running {
                turn.status = TurnStatus::Interrupted;
                if turn.end_item.is_none() {
                    turn.turn_usage_reported = false;
                }
                self.persist_dirty = true;
            }
        }
        // The process its messages were written to is gone: any it hadn't
        // acknowledged wait for the user.
        let held = self.hold_unacknowledged();
        self.persist_from = self.persist_from.min(Self::settle_items(&mut self.items));
        if held {
            self.notice_unconfirmed();
        }
    }

    /// Settle what a stopped session left mid-way in `items`: streaming
    /// text ends, a pending prompt reads as denied, running subagent steps
    /// as failed. Returns the first item changed (`usize::MAX`: none).
    pub(crate) fn settle_items(items: &mut [Item]) -> usize {
        let mut from = usize::MAX;
        for (ix, item) in items.iter_mut().enumerate() {
            match &mut item.kind {
                ItemKind::Assistant { streaming, .. } | ItemKind::Thinking { streaming, .. }
                    if *streaming =>
                {
                    from = from.min(ix);
                    *streaming = false
                }
                ItemKind::Tool(tool) => {
                    if matches!(tool.permission, Some(PermissionState::Pending(_))) {
                        from = from.min(ix);
                        tool.permission = Some(PermissionState::Denied);
                    }
                    for step in &mut tool.subagent {
                        if let SubStep::Tool { status, .. } = step
                            && *status == SubStatus::Running
                        {
                            from = from.min(ix);
                            *status = SubStatus::Failed;
                        }
                    }
                }
                _ => {}
            }
        }
        from
    }

    pub fn snapshot(&self) -> Result<ThreadSnapshotRef<'_>, String> {
        Ok(self.snapshot_with(self.history()?))
    }

    fn snapshot_with<'a>(&'a self, items: &'a [Item]) -> ThreadSnapshotRef<'a> {
        ThreadSnapshotRef {
            id: &self.id,
            title: self.title.as_deref(),
            cwd: &self.cwd,
            provider: self.provider.as_deref(),
            model: self.model.as_deref(),
            effort: self.effort.as_deref(),
            mode: self.mode,
            session_id: self.session_id.as_deref(),
            total_cost: self.total_cost,
            created_at: self.created_at,
            updated_at: self.updated_at,
            plugin_source: self.plugin_source.as_deref(),
            parent: self.parent.as_ref(),
            reports_to: self.reports_to.as_deref(),
            instructions: self.instructions.as_deref(),
            rules: &self.rules,
            context: self.context.as_ref(),
            compactions: self.compactions,
            session_dir: self.session_dir.as_deref(),
            account: self.account.as_deref(),
            account_revision: self.account_revision,
            account_from_folder: self.account_from_folder,
            account_move: self.account_move.as_ref(),
            move_op: self.move_op,
            knows_accounts: true,
            work_dir: self.work_dir.as_deref(),
            moved_from: self.moved_from.as_deref(),
            began_in: self.began_in.as_deref(),
            outbox: &self.outbox,
            in_flight: &self.in_flight,
            cache: self.cache,
            fork_pending: self.fork_pending,
            resume_at: self.resume_at.as_deref(),
            checkpoint: self.checkpoint.as_ref(),
            imported: self.imported.as_ref(),
            worktree_pending: self.worktree_pending.as_deref(),
            resume_pending: self.resume_pending,
            skills_pending: self.skills_pending,
            scratch: self.scratch.as_deref(),
            scratch_pending: self.scratch_pending,
            worktree: self.worktree.as_deref(),
            tasks: &self.tasks,
            finished_unseen: self.finished_unseen,
            background: self.background,
            tokens: &self.tokens,
            turns: &self.turns,
            forked_from_item: self.forked_from_item,
            past_sessions: &self.past_sessions,
            handover_pending: self.handover_pending,
            bound: self.is_bound(),
            binding_gen: self.binding_gen,
            awaited: self.awaited.as_ref(),
            items,
        }
    }

    /// The skills its running process reported (`None`: none reported, or
    /// no process; an empty list is a real answer): `/` completion uses
    /// these over the folder's.
    pub fn session_skills(&self) -> Option<&[String]> {
        self.session_skills.as_deref()
    }

    /// Where the session is working now: `cwd` unless Claude moved. Never
    /// the scratch root, which no one works in: a session that says it moved
    /// there is shown in its own folder.
    pub fn work_dir(&self) -> &Path {
        match self.work_dir.as_deref() {
            Some(dir) if crate::scratch::place(dir) != crate::scratch::Place::Root => dir,
            _ => &self.cwd,
        }
    }

    /// Catch up with where the session is working (the end of its
    /// transcript) and that folder's branch, which a tool call may have
    /// changed. Finding and reading the transcript (a scan of the config
    /// folder's projects, then its last 128 KB) runs in the background; a
    /// newer call replaces one still running.
    pub fn refresh_location(&mut self, cx: &mut Context<Self>) {
        if self.provider.as_deref() != Some(agent::CLAUDE) {
            self.update_checkout(false, cx);
            return;
        }
        let session = self.session_id.clone();
        let known = self.transcript.clone();
        let config = self.session_dir.clone();
        let current = self.claude_folder();
        self._location = Some(cx.spawn(async move |this, cx| {
            let lookup = session.clone();
            let (transcript, dir) = cx
                .background_spawn(async move {
                    let transcript = known.filter(|t| t.is_file()).or_else(|| {
                        let config = config.unwrap_or(current);
                        config_dir::find_session(&config, lookup.as_deref()?)
                    });
                    let dir = transcript.as_deref().and_then(config_dir::transcript_cwd);
                    (transcript, dir)
                })
                .await;
            // The thread may be gone; nothing to bring up to date then.
            let _ = this.update(cx, |thread, cx| {
                // A new session started meanwhile: this transcript is stale.
                if thread.session_id != session {
                    return;
                }
                thread.transcript = transcript;
                match dir {
                    Some(dir) => thread.set_work_dir(dir, cx),
                    None => thread.update_checkout(false, cx),
                }
            });
        }));
    }

    fn set_work_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let had_moved = self.moved_from.is_some();
        let dir = settle_moved(&mut self.moved_from, &self.cwd, dir);
        if had_moved && self.moved_from.is_none() {
            self.persist_dirty = true;
        }
        let dir = (dir != self.cwd).then_some(dir);
        let moved = dir != self.work_dir;
        if moved {
            self.work_dir = dir;
            self.persist_dirty = true;
        }
        self.update_checkout(moved, cx);
    }

    /// Re-read the checkout `work_dir()` is in; tell observers if it or
    /// (`moved`) the folder changed.
    fn update_checkout(&mut self, moved: bool, cx: &mut Context<Self>) {
        let checkout = git::checkout(self.work_dir());
        if moved || checkout != self.checkout {
            self.checkout = checkout;
            cx.emit(ThreadEvent::MetadataChanged);
        }
    }

    pub fn set_plugin_source(&mut self, plugin: Option<String>, cx: &mut Context<Self>) {
        if self.plugin_source != plugin {
            self.plugin_source = plugin;
            self.persist_dirty = true;
            cx.emit(ThreadEvent::MetadataChanged);
        }
    }

    /// Whether its process is on a login its account no longer has
    /// ([`agent::accounts::is_stale`]). One an earlier build couldn't hand
    /// over isn't counted: it stays held as it is (`session_left_running`).
    pub fn stale_process(&self) -> bool {
        let Some(provider) = self.provider.as_deref() else { return false };
        self.session.is_some()
            && agent::accounts::is_stale(provider, self.process_login.as_ref())
            && self.session_left_running().is_none()
    }

    /// The account its process was started on (`main`'s, before logins
    /// were recorded).
    fn process_account(&self) -> &str {
        self.process_login.as_ref().map_or(agent::accounts::MAIN, |l| l.account.as_str())
    }

    /// A stale process ([`Self::stale_process`]) takes no message: an idle
    /// one goes now, a running one after its turn, and until then the
    /// provider's new processes wait for it ([`agent::accounts::note_stale`]).
    /// Whether it was stale.
    pub fn retire_if_stale(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.stale_process() {
            return false;
        }
        let Some(provider) = self.provider.clone() else { return false };
        if self.is_running() {
            if !self.restart_after_turn {
                log!(
                    "[thread {}] its process is on {}'s old login: it ends after this turn",
                    self.id,
                    self.process_account()
                );
            }
            self.restart_after_turn = true;
            agent::accounts::note_stale(&provider, &self.id, self.process_account());
        } else {
            log!("[thread {}] its idle process is on an old login: it ends", self.id);
            self.end_process(cx);
        }
        true
    }

    /// Whether a message waits for its provider's accounts to settle: a
    /// list the user changed in Settings is being saved, its own process
    /// is stale, or it would start a process while another thread's stale
    /// one still runs a turn.
    fn settling_wait(&self, cx: &App) -> bool {
        let Some(provider) = self.provider.clone().or_else(|| self.effective_provider(cx)) else {
            return false;
        };
        agent::accounts::saving(&provider)
            || self.stale_process()
            || (self.session.is_none()
                && agent::accounts::stale_elsewhere(&provider, &self.id).is_some())
    }

    /// What to say, once a wait, when a message waits for a stale process's
    /// turn to end ([`Self::settling_wait`]).
    fn stale_wait_notice(&self, cx: &App) -> Option<String> {
        let provider = self.provider.clone().or_else(|| self.effective_provider(cx))?;
        if self.stale_process() && self.is_running() {
            let name = agent::accounts::name(&provider, self.process_account());
            return Some(format!(
                "This turn runs on {name}'s old folder, so your message waits for it to end, \
                 then starts on {name}'s current one. Stop the turn to send it now."
            ));
        }
        if self.session.is_some() {
            return None;
        }
        let account = agent::accounts::stale_elsewhere(&provider, &self.id)?;
        let name = agent::accounts::name(&provider, &account);
        Some(format!(
            "Waiting for a turn still running on {name}'s old folder, in another conversation, to \
             end: {} starts nothing until then. Stopping that turn lets this message go.",
            agent::plugins::name(Some(&provider))
        ))
    }

    /// Whether a message waits for its account's list ([`Self::provider_admission`]):
    /// while its provider settles a change made in Settings, every message
    /// does, so none reaches an old login.
    fn account_wait(&self, cx: &App) -> bool {
        if self.settling_wait(cx) {
            return true;
        }
        let provider = self.provider.clone().or_else(|| self.effective_provider(cx));
        let pending = || self.account_admission(cx) == agent::accounts::Admission::Pending;
        if self.session.is_none() {
            return pending();
        }
        provider.as_deref().is_some_and(agent::accounts::keeps_accounts)
            && self.on_removed_account()
            && pending()
    }

    /// The first queued message waits for its provider's accounts to
    /// settle, as a send would ([`Self::prepare_provider`]): never sent
    /// again at once, which the provider would refuse again.
    fn wait_for_accounts(&mut self, cx: &mut Context<Self>) {
        if self.provider_pending.is_some() {
            return;
        }
        if let Some(first) = self.outbox.iter().find(|o| o.sendable()).map(|o| o.id) {
            self.prepare_provider(first, cx);
        }
    }

    /// Whether its account (`main`, before it binds) is one its provider
    /// has removed.
    fn on_removed_account(&self) -> bool {
        let Some(provider) = self.provider.as_deref() else { return false };
        let account = self.account.as_deref().unwrap_or(agent::accounts::MAIN);
        agent::accounts::keeps_accounts(provider) && agent::accounts::display(provider, account).1
    }

    /// Let go of the session's process, whatever the reason (ended,
    /// failed, exited, replaced): it counts as writing the session until
    /// it's seen to be gone (see `account_move::note_writer`). The only
    /// way the thread drops its session handle, so also where a stale
    /// process stops holding its provider's new starts back
    /// ([`agent::accounts::stale_gone`]).
    fn let_go_session(&mut self, cx: &mut Context<Self>) {
        self.note_writer();
        self.session = None;
        self.process_login = None;
        if let Some(provider) = self.provider.as_deref() {
            agent::accounts::stale_gone(provider, &self.id, cx);
        }
    }

    /// Drop the process on purpose (its exit isn't reported as a crash).
    fn end_process(&mut self, cx: &mut Context<Self>) {
        if self.hold_unacknowledged() {
            self.notice_unconfirmed();
        }
        if self.tasks.session_ended() {
            self.persist_dirty = true;
        }
        self.let_go_session(cx);
        self.session_reconciling = false;
        self.session_skills = None;
        self._events = None;
        self.scheduled = Scheduled::default();
        self.restart_after_turn = false;
        self.generation += 1;
    }

    /// End the process if it has been idle for `timeout` seconds at `now`.
    /// The next message starts it again and resumes the session. Whether it
    /// ended.
    pub fn end_if_idle(&mut self, timeout: u64, now: u64, cx: &mut Context<Self>) -> bool {
        if self.session.is_none()
            || !self.is_idle(now)
            || now.saturating_sub(self.active_at) < timeout
        {
            return false;
        }
        log!(
            "[thread {}] ending its session, idle for {} min",
            self.id,
            now.saturating_sub(self.active_at) / 60
        );
        self.end_process(cx);
        true
    }

    /// Whether auto-archive may put it away at `now`: it has a conversation
    /// to keep, nothing happened in it (no message either way, see
    /// `updated_at`) for `after` seconds, no result waits to be seen, and
    /// it's idle ([`Self::is_idle`]).
    pub fn may_auto_archive(&self, after: u64, now: u64) -> bool {
        self.item_count() > 0
            && !self.finished_unseen
            && now.saturating_sub(self.updated_at) >= after
            && self.is_idle(now)
    }

    /// Nothing is running in the session or waiting on it or the user (see
    /// [`Thread::busy`]).
    fn is_idle(&self, now: u64) -> bool {
        self.busy(now).is_none()
    }

    /// What keeps the session from being idle at `now`, if anything: a
    /// turn, a background task, a message on its way, a permission card or
    /// question, or something scheduled to run later. Messages written to
    /// the agent and not echoed yet (`written`) don't count on their own:
    /// one that started a turn is behind it once the turn ends (a turn
    /// counts while it runs), and a steered one is in the outbox until it's
    /// read. Ending the process forgets them either way.
    fn busy(&self, now: u64) -> Option<Busy> {
        if self.has_pending_permission() {
            Some(Busy::Waiting)
        } else if self.account_move.is_some() {
            Some(Busy::AccountMove)
        } else if self.is_running() {
            Some(Busy::Turn)
        } else if let n @ 1.. = self.tasks.running_in_background() {
            Some(Busy::Tasks(n))
        } else if !self.outbox.is_empty()
            || self.skills_pending.is_some()
            || self.provider_pending.is_some()
        {
            // Looking for the folder's skills or waiting for provider readiness
            // counts as the message waiting for them.
            Some(Busy::Outbox)
        } else if self.worktree_pending.is_some() || self.worktree_naming.is_some() {
            Some(Busy::Worktree)
        } else if self.scheduled.pending(now) {
            Some(Busy::Scheduled)
        } else {
            None
        }
    }

    /// Encode metadata and the changed suffix. A final save may have to supersede an in-flight write.
    pub fn encode_changes(&mut self, full: bool) -> anyhow::Result<store::ThreadWrite> {
        self.take_cached_history();
        if self.deferred.is_some() {
            let bytes = store::encode_thread(&self.snapshot_with(&[]))?;
            return Ok(store::ThreadWrite { id: self.id.clone(), bytes, from: None, seq: None });
        }
        let mut snapshot = self.snapshot_with(&self.items);
        let from = if full { 0 } else { self.persist_from.min(snapshot.items.len()) };
        snapshot.items = &snapshot.items[from..];
        let bytes = store::encode_thread(&snapshot)?;
        self.persist_from = usize::MAX;
        self.persisted_empty = self.items.is_empty();
        Ok(store::ThreadWrite { id: self.id.clone(), bytes, from: Some(from), seq: None })
    }

    pub fn take_persist_dirty(&mut self) -> bool {
        std::mem::take(&mut self.persist_dirty)
    }

    /// Have the next save write this thread out in full.
    pub fn mark_persist_dirty(&mut self) {
        if self.deferred.is_none() {
            self.persist_from = 0;
        }
        self.persist_dirty = true;
    }

    /// The last turn to end was housekeeping, not activity (a quiet
    /// message started it): nothing to tell the user about.
    pub fn last_turn_quiet(&self) -> bool {
        self.last_turn_quiet
    }

    pub fn is_running(&self) -> bool {
        self.status == ThreadStatus::Running
    }

    /// A turn ended that the user hasn't looked at yet: it ended while they
    /// weren't in the thread, and they haven't gone to it since.
    pub fn finished_unseen(&self) -> bool {
        self.finished_unseen
    }

    /// Set or clear [`Thread::finished_unseen`] (the app state decides when;
    /// see `AppState::sync_revs` and `AppState::mark_seen`). Saved with the
    /// thread, so a restart keeps it. Background threads are never marked unseen.
    pub fn set_finished_unseen(&mut self, unseen: bool, cx: &mut Context<Self>) {
        let unseen = unseen && !self.background;
        if self.finished_unseen == unseen {
            return;
        }
        self.finished_unseen = unseen;
        self.persist_dirty = true;
        cx.notify();
    }

    /// Whether this thread runs in background mode (finished/error alerts and
    /// unseen badges muted).
    pub fn background(&self) -> bool {
        self.background
    }

    /// [`worker_note`] for its system prompt, while it's in the background
    /// working for another thread.
    pub(crate) fn worker_prompt(&self) -> Option<String> {
        self.reports_to.as_deref().filter(|_| self.background).map(worker_note)
    }

    /// Set the initial background flag before a thread is registered in
    /// `AppState` (maintains the invariant that background threads are never
    /// marked unseen).
    pub(crate) fn init_background(&mut self, background: bool) {
        self.background = background;
        if background {
            self.finished_unseen = false;
        }
    }

    /// Put the thread into background mode (or move it back to the foreground).
    /// Moving into background also clears any pending finished-unseen badge.
    pub fn set_background(&mut self, background: bool, cx: &mut Context<Self>) {
        if self.background == background {
            return;
        }
        self.background = background;
        if background {
            self.finished_unseen = false;
        }
        self.persist_dirty = true;
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Background subagents still running on this thread.
    pub fn background_agent_count(&self) -> u32 {
        u32::try_from(self.tasks.running_background_agents()).unwrap_or(u32::MAX)
    }

    /// Background shell commands / monitors still running on this thread.
    pub fn background_command_count(&self) -> u32 {
        u32::try_from(self.tasks.running_background_commands()).unwrap_or(u32::MAX)
    }

    pub fn has_pending_permission(&self) -> bool {
        self.pending_prompts().next().is_some()
    }

    /// Waiting on the user: a permission prompt or question, or a queued
    /// message that may have been delivered (the queue waits behind it until
    /// the user sends it again or removes it).
    pub fn needs_user(&self) -> bool {
        self.has_unconfirmed() || self.has_pending_permission()
    }

    /// Whether the newest pending prompt is an `AskUserQuestion` card rather
    /// than a tool permission approval.
    pub fn pending_question(&self) -> bool {
        self.pending_prompts().next().is_some_and(|(_, tool)| tool.name == "AskUserQuestion")
    }

    /// Cold restores settle stale permissions. Only loaded, live items
    /// can be waiting for an answer. Newest first.
    pub fn pending_prompts(&self) -> impl Iterator<Item = (u64, &ToolCall)> {
        self.items.iter().rev().take(50).filter_map(|item| match &item.kind {
            ItemKind::Tool(tool)
                if matches!(tool.permission, Some(PermissionState::Pending(_))) =>
            {
                Some((item.id, tool.as_ref()))
            }
            _ => None,
        })
    }

    /// Returns the lowest item index changed since the last call.
    pub fn take_dirty(&mut self) -> Option<usize> {
        self.dirty_from.take()
    }

    fn mark_dirty(&mut self, ix: usize) {
        self.persist_from = self.persist_from.min(ix);
        self.dirty_from = Some(self.dirty_from.map_or(ix, |d| d.min(ix)));
        self.persist_dirty = true;
    }

    /// [`Thread::push`], for tests elsewhere that need items in a thread.
    #[cfg(test)]
    pub fn push_for_test(&mut self, kind: ItemKind) -> usize {
        self.push(kind)
    }

    fn push(&mut self, kind: ItemKind) -> usize {
        debug_assert!(self.deferred.is_none());
        if matches!(kind, ItemKind::User { .. }) {
            self.bind();
        }
        let ix = self.items.len();
        let fork_from = match &kind {
            // Before it: where the conversation stands now. Before the first
            // message, nothing was said yet.
            ItemKind::User { .. } if self.session_id.is_none() => Some(ResumePoint::Start),
            ItemKind::User { .. } | ItemKind::TurnEnd { .. } => self.checkpoint.clone(),
            _ => None,
        };
        let turn_id = match &kind {
            ItemKind::Notice { .. } => None,
            _ => self.active_turn.clone(),
        };
        // The new agent answered: it read the recap.
        if self.recap_in_flight
            && matches!(
                kind,
                ItemKind::Assistant { .. } | ItemKind::Thinking { .. } | ItemKind::Tool(_)
            )
        {
            self.recap_in_flight = false;
            self.handover_pending = false;
            self.persist_dirty = true;
        }
        self.items.push(Item {
            id: self.next_item_id,
            kind,
            at: Some(store::now_unix()),
            fork_from,
            message: None,
            git: None,
            turn_id,
        });
        self.next_item_id += 1;
        self.mark_dirty(ix);
        ix
    }

    /// Start tracking a new turn and return its stable turn id.
    fn begin_turn(
        &mut self,
        submitted_at_ms: Option<u64>,
        dispatched_at_ms: Option<u64>,
        user_item: Option<u64>,
    ) -> String {
        self.begin_turn_with_id(
            uuid::Uuid::new_v4().to_string(),
            submitted_at_ms,
            dispatched_at_ms,
            user_item,
        )
    }

    fn begin_turn_with_id(
        &mut self,
        id: String,
        submitted_at_ms: Option<u64>,
        dispatched_at_ms: Option<u64>,
        user_item: Option<u64>,
    ) -> String {
        self.turns.push(TurnRecord {
            id: id.clone(),
            user_item,
            end_item: None,
            provider: self.provider.clone(),
            requested_model: self.model.clone(),
            resolved_model: self.resolved_model.clone(),
            effort: self.effort.clone(),
            submitted_at_ms,
            dispatched_at_ms,
            first_response_at_ms: None,
            ended_at_ms: None,
            status: TurnStatus::Running,
            interrupted: false,
            turn_usage_reported: false,
            model_prices: std::collections::BTreeMap::new(),
        });
        self.active_turn = Some(id.clone());
        self.persist_dirty = true;
        id
    }

    fn active_turn_mut(&mut self) -> Option<&mut TurnRecord> {
        let active = self.active_turn.as_deref()?;
        self.turns.iter_mut().rev().find(|t| t.id == active)
    }

    /// Return the active turn id, opening a new record if the provider started
    /// emitting turn events without going through `send_with`.
    fn ensure_active_turn(&mut self) -> String {
        if let Some(id) = self.active_turn.clone() {
            return id;
        }
        self.begin_turn(None, None, None)
    }

    /// The running turn answered or ended, so the agent read the messages
    /// that started it: they're delivered.
    fn acknowledge_in_flight(&mut self) {
        if !self.in_flight.is_empty() {
            self.in_flight.clear();
            self.persist_dirty = true;
        }
    }

    /// Record the first visible assistant output timestamp for the running turn.
    fn note_first_response(&mut self) {
        self.acknowledge_in_flight();
        if let Some(turn) = self.active_turn_mut()
            && turn.first_response_at_ms.is_none()
        {
            turn.first_response_at_ms = Some(store::now_unix_ms());
            self.persist_dirty = true;
        }
    }

    fn finish_active_turn(&mut self, end_item: Option<u64>, ended_at_ms: u64, status: TurnStatus) {
        let Some(turn_id) = self.active_turn.take() else {
            return;
        };
        let end_has_native_cost = end_item.and_then(|id| self.item_index(id)).is_some_and(|ix| {
            matches!(self.items[ix].kind, ItemKind::TurnEnd { turn_cost: Some(_), .. })
        });
        let mut native_models: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut unpriced_models: Vec<String> = Vec::new();
        for summary in self.tokens.turns.iter().filter(|t| t.turn_id.as_deref() == Some(&turn_id)) {
            for m in &summary.models {
                if m.model.is_empty() {
                    continue;
                }
                if m.cost.is_some_and(|c| c.is_finite() && c >= 0.0) {
                    native_models.insert(m.model.clone());
                } else if !end_has_native_cost && !unpriced_models.contains(&m.model) {
                    unpriced_models.push(m.model.clone());
                }
            }
        }
        if !end_has_native_cost {
            for req in
                self.tokens.requests.iter().filter(|r| r.turn_id.as_deref() == Some(&turn_id))
            {
                if !req.model.is_empty()
                    && !native_models.contains(&req.model)
                    && !unpriced_models.contains(&req.model)
                {
                    unpriced_models.push(req.model.clone());
                }
            }
        }
        let default_provider = self.provider.as_deref().unwrap_or("hal.claude").to_owned();
        if let Some(turn) = self.turns.iter_mut().rev().find(|t| t.id == turn_id) {
            if let Some(item) = end_item {
                turn.end_item = Some(item);
            }
            turn.ended_at_ms = Some(ended_at_ms);
            turn.status = status;
            let provider = turn.provider.as_deref().unwrap_or(&default_provider);
            let at_secs = Some(ended_at_ms / 1000);
            for model in unpriced_models {
                if !turn.model_prices.contains_key(&model)
                    && let Some(rate) = crate::pricing::lookup(provider, &model, at_secs)
                {
                    turn.model_prices.insert(model, rate.into());
                }
            }
        }
        self.persist_dirty = true;
    }

    /// The agent kept a message under `id`: note it on its item, the first
    /// of its side's still without one this turn. The agent reports its
    /// messages in order, one content block each (so one item each), after
    /// the item's made. A reply can be forked from then (through it).
    fn name_message(&mut self, session: &str, id: &str, user: bool) {
        let first = self.items.iter().position(|i| i.id >= self.unnamed_from).and_then(|from| {
            self.items[from..]
                .iter()
                .position(|i| {
                    i.message.is_none()
                        && match i.kind {
                            ItemKind::User { .. } => user,
                            ItemKind::Assistant { .. }
                            | ItemKind::Thinking { .. }
                            | ItemKind::Tool(_) => !user,
                            ItemKind::TurnEnd { .. } | ItemKind::Notice { .. } => false,
                        }
                })
                .map(|ix| from + ix)
        });
        let Some(ix) = first else { return };
        let message = SessionMessage { session: session.to_owned(), id: id.to_owned() };
        let item = &mut self.items[ix];
        if matches!(item.kind, ItemKind::Assistant { .. }) {
            item.fork_from =
                Some(ResumePoint::At { session: message.session.clone(), at: message.id.clone() });
        }
        let head = item.id;
        item.message = Some(message.clone());
        self.mark_dirty(ix);
        // The rest of a batch went in the same message. So a fork from one
        // of them starts before the whole batch.
        if user && let Some((_, tail)) = self.batch_tail.take_if(|(first, _)| *first == head) {
            for id in tail {
                if let Some(ix) = self.item_index(id) {
                    self.items[ix].message = Some(message.clone());
                    self.mark_dirty(ix);
                }
            }
        }
    }

    /// Note on the turn's end `item` the state of the checkout the session
    /// works in, read in the background.
    fn record_git(&mut self, item: u64, cx: &mut Context<Self>) {
        let dir = self.work_dir().to_owned();
        cx.spawn(async move |this, cx| {
            let Some(state) = cx.background_spawn(async move { git::snapshot(&dir) }).await else {
                return;
            };
            // The thread may be gone; nothing to note it on then.
            let _ = this.update(cx, |thread, _| {
                if let Some(ix) = thread.item_index(item) {
                    // Nothing draws it: saved, not shown again.
                    thread.items[ix].git = Some(state);
                    thread.persist_from = thread.persist_from.min(ix);
                    thread.persist_dirty = true;
                }
            });
        })
        .detach();
    }

    pub(crate) fn notice(&mut self, text: impl Into<String>, error: bool) {
        if let Err(err) = self.prepare_history() {
            log!("[thread] {err}");
            return;
        }
        self.push(ItemKind::Notice { text: text.into(), error });
    }

    // ---- User actions -----------------------------------------------------

    /// The model its title is asked of, on the account the thread's
    /// content stays on (§2 "The utility-model setting"): the one it's
    /// bound to, else the one it's about to bind to.
    fn title_model(&self, cx: &App) -> Option<agent::utility::Model> {
        let provider = self.effective_provider(cx);
        let (choice, choice_account) =
            crate::settings::get(|s| (s.mini_agent_model.clone(), s.mini_agent_account.clone()));
        let provider = provider.as_deref();
        let account = self
            .effective_binding(cx)
            .1
            .or_else(|| provider.and_then(agent::accounts::live_default).map(|(id, _)| id));
        let select = |choice: Option<&str>, saved: Option<&str>| {
            agent::utility::select(choice, saved, provider, account.as_deref(), cx)
        };
        match select(choice.as_deref(), choice_account.as_deref()) {
            // A pinned model that samples its own turns has no source turn here.
            // Ask the thread provider for its fast model instead.
            Some(m)
                if m.utility == Some(protocol::Utility::AfterTurn)
                    && Some(m.provider.as_str()) != provider =>
            {
                select(None, None)
            }
            model => model,
        }
    }

    /// Swap the first-line placeholder title for one a small model writes,
    /// unless the title has changed in the meantime. On failure the
    /// placeholder stays. A worktree waiting for its name gets it then
    /// (see [`Thread::move_to_titled_worktree`]).
    fn suggest_title(&mut self, text: String, cx: &mut Context<Self>) {
        let model = self.title_model(cx);
        match model {
            Some(model) if model.utility == Some(protocol::Utility::Standalone) => {
                self.request_title(model, text, None, cx)
            }
            model => {
                self.name_worktree(&git::name_from(&text), cx);
                if let Some(model) = model
                    && model.utility == Some(protocol::Utility::AfterTurn)
                {
                    self.pending_title = Some(PendingTitle {
                        model,
                        excerpt: text.chars().take(2000).collect(),
                        placeholder: self.title.as_ref().map(ToString::to_string),
                    });
                }
            }
        }
    }

    fn request_title(
        &mut self,
        model: agent::utility::Model,
        text: String,
        source: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let placeholder = self.title.clone();
        let task = agent::utility::title(model, &text, source, cx);
        cx.spawn(async move |this, cx| {
            let title = task.await;
            let _ = this.update(cx, |thread, cx| {
                if let Some(title) = title
                    && thread.title == placeholder
                {
                    thread.title = Some(title.into());
                    thread.persist_dirty = true;
                    cx.emit(ThreadEvent::MetadataChanged);
                    cx.notify();
                }
                // After the title: the model's, or the user's if they renamed it
                // meanwhile. Still the placeholder (no title came): after the
                // message's first words.
                let name = thread
                    .title
                    .as_ref()
                    .filter(|_| thread.title != placeholder)
                    .and_then(|title| git::name_from_title(title))
                    .unwrap_or_else(|| git::name_from(&text));
                thread.name_worktree(&name, cx);
            });
        })
        .detach();
    }

    /// Send a message the user wrote. While a turn runs it steers instead:
    /// Claude reads it at its next step (see [`Thread::steer`]).
    pub fn send(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.send_from(text, attachments, None, cx);
    }

    /// [`Thread::send`] for a message from `sender` (`None`: the user). Claude
    /// reads it under the sender's [`Sender::header`]; the transcript keeps
    /// the text as written and the sender beside it.
    pub fn send_from(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        sender: Option<Sender>,
        cx: &mut Context<Self>,
    ) {
        self.send_with(text, attachments, sender.into(), cx);
    }

    /// [`Thread::send_from`], with everything else that goes with the message.
    /// A direct user message (desktop or phone, non-quiet) moves a background
    /// thread back to the foreground once accepted.
    pub fn send_with(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        envelope: Envelope,
        cx: &mut Context<Self>,
    ) {
        let foreground = promotes_from_background(&envelope);
        self.dispatch_with(text, attachments, envelope, Some(store::now_unix_ms()), foreground, cx);
    }

    /// Initial prompt when starting a new thread (`hal thread new`, plugin
    /// `start-thread-with`): does not clear `background`, even if invoked from
    /// outside a thread (`sender: None`).
    pub fn send_initial(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        sender: Option<Sender>,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_with(
            text,
            attachments,
            sender.into(),
            Some(store::now_unix_ms()),
            Foreground::Keep,
            cx,
        );
    }

    fn dispatch_with(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        envelope: Envelope,
        submitted_at_ms: Option<u64>,
        foreground: Foreground,
        cx: &mut Context<Self>,
    ) {
        let message = Message {
            text,
            attachments,
            envelope,
            submitted_at_ms,
            delivery: None,
            unconfirmed: false,
        };
        self.dispatch_all(vec![message], Place::Last, foreground, cx);
    }

    /// Send messages as one: a single message to the agent, holding each
    /// one's blocks in turn (each with its own sender's header), and an item
    /// apiece in the transcript. Mid-turn they steer, one by one; waiting
    /// for a worktree, a session's transcript or the folder's skills
    /// ([`Thread::skills_needed`]), they're held, at `place`
    /// in the queue (see [`Thread::not_yet`]).
    fn dispatch_all(
        &mut self,
        messages: Vec<Message>,
        place: Place,
        foreground: Foreground,
        cx: &mut Context<Self>,
    ) {
        let messages: Vec<Message> = messages
            .into_iter()
            .map(|m| Message { text: m.text.trim().to_owned(), ..m })
            .filter(|m| !m.text.is_empty() || !m.attachments.is_empty())
            .collect();
        if messages.is_empty() {
            return;
        }
        if let Err(err) = self.prepare_history() {
            log!("[thread] {err}");
            return;
        }
        let Some(messages) = self.not_yet(messages, place, foreground, cx) else { return };
        let alone = messages.len() == 1;
        let Batch { content, sent, failed } = batch_content(messages);
        for (m, err) in failed {
            let err = match &m.envelope.sender {
                _ if alone => err,
                Some(sender) => format!("Couldn't send the message from {}: {err}", sender.name()),
                None => format!("Couldn't send your message: {err}"),
            };
            self.notice(err, true);
        }
        let Some((first, _)) = sent.first() else {
            cx.notify();
            return;
        };
        if self.title.is_none() {
            let title = if first.text.is_empty() { "Image" } else { &first.text };
            self.title = Some(make_title(title).into());
            if !first.text.is_empty() {
                self.suggest_title(first.text.clone(), cx);
            }
        }
        self.quiet_turn = sent.iter().all(|(m, _)| m.envelope.quiet);
        if !self.quiet_turn {
            self.updated_at = store::now_unix();
        }
        if foreground == Foreground::Promote {
            self.set_background(false, cx);
        }
        let submitted_at_ms = first.submitted_at_ms;
        // Just handed over: the new agent reads what came before first. Not
        // with a lone slash command, which wouldn't run with it: the next
        // message carries it then. (Only reached while idle, so never into
        // a running turn.)
        let recap = (self.handover_pending && !sent.iter().all(|(_, wire)| is_lone_command(wire)))
            .then(|| self.recap());
        let content = match recap.as_ref() {
            Some(Some(recap)) => {
                std::iter::once(protocol::text_block(recap)).chain(content).collect()
            }
            _ => content,
        };
        let mut wires = Vec::with_capacity(sent.len());
        let mut user_ixs = Vec::with_capacity(sent.len());
        let mut messages = Vec::with_capacity(sent.len());
        for (m, wire) in sent {
            wires.push(wire);
            user_ixs.push(self.push(ItemKind::User {
                text: m.text.clone(),
                attachments: m.attachments.clone(),
                sender: m.envelope.sender.clone(),
                meta: m.envelope.meta.clone(),
            }));
            messages.push(m);
        }
        let user_item_id = self.items[user_ixs[0]].id;

        if self.session.is_none()
            && let Err(err) = self.start_session(cx)
        {
            self.notice(format!("{err:#}"), true);
            cx.emit(ThreadEvent::MetadataChanged);
            cx.notify();
            return;
        }

        let turn_id = uuid::Uuid::new_v4().to_string();
        let origin = protocol::DeliveryOrigin::TurnStart {
            turn_id: turn_id.clone(),
            written_count: wires.len(),
        };
        let result = self
            .session
            .as_ref()
            .map(|s| s.send_correlated(AgentCommand::Send { content }, origin))
            .unwrap_or(Ok(()));
        match result {
            Ok(()) => {
                if let Some(recap) = &recap {
                    // Nothing to recap: nothing to wait for.
                    self.recap_in_flight = recap.is_some();
                    if recap.is_none() {
                        self.handover_pending = false;
                        self.persist_dirty = true;
                    }
                }
                let turn_id = self.begin_turn_with_id(
                    turn_id,
                    submitted_at_ms,
                    Some(store::now_unix_ms()),
                    Some(user_item_id),
                );
                for &ix in &user_ixs {
                    self.items[ix].turn_id = Some(turn_id.clone());
                    self.mark_dirty(ix);
                }
                let tail: Vec<u64> = user_ixs[1..].iter().map(|&ix| self.items[ix].id).collect();
                self.batch_tail = (!tail.is_empty()).then_some((user_item_id, tail));
                self.tokens_touched();
                // Written, not acknowledged: kept until the agent reads it.
                for ((m, wire), ix) in messages.into_iter().zip(wires).zip(user_ixs) {
                    let id = self.next_outgoing_id;
                    self.next_outgoing_id += 1;
                    self.in_flight.push(InFlight {
                        item: self.items[ix].id,
                        turn: turn_id.clone(),
                        message: Self::outgoing(id, m, OutgoingState::Queued),
                    });
                    push_written(&mut self.written, Some(id), Some(wire));
                }
                self.persist_dirty = true;
                self.set_running(true, cx);
            }
            Err(err) => {
                self.notice(format!("Failed to send message: {err:#}"), true);
                self.let_go_session(cx);
                self.session_reconciling = false;
            }
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// [`Thread::dispatch_all`]'s messages, unless they can't start a turn
    /// now: mid-turn they steer, one by one; waiting for a worktree, a
    /// session's transcript, provider readiness or the folder's skills
    /// ([`Thread::skills_needed`]), they're held at `place` (the first to go
    /// once it's there).
    fn not_yet(
        &mut self,
        messages: Vec<Message>,
        place: Place,
        foreground: Foreground,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Message>> {
        // An unfinished move to another account holds every message but
        // the one that resumes its session there.
        if self.move_holds_outbox() {
            let ids: Vec<u64> =
                messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
            self.held_first(&ids, place);
            return None;
        }
        // A new message waits behind one that may have been delivered.
        let behind_unconfirmed = place == Place::Last && self.has_unconfirmed();
        let preparing = self.worktree_pending.is_some()
            || self.resume_pending.is_some()
            || self.skills_pending.is_some()
            || self.scratch_pending.is_some()
            || self.provider_pending.is_some();
        // Idle with older messages still queued (a failed session copy or
        // write left them): those go first, and the new ones behind them.
        if place == Place::Last
            && !preparing
            && !behind_unconfirmed
            && !self.is_running()
            && self.outbox.iter().any(Outgoing::sendable)
        {
            for m in messages {
                self.hold(m, foreground, cx);
            }
            let batch = self.take_queued_batch();
            return self.not_yet(batch, Place::First, Foreground::Keep, cx);
        }
        // A process the last build handed over and this run couldn't take
        // over may be running its session, unseen, and its handle may still
        // be here (mid-turn too, before it said which session it runs):
        // nothing goes to it, and the handle isn't retired either.
        if let Some(why) = self.session_left_running() {
            let ids: Vec<u64> =
                messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
            self.held_first(&ids, place);
            self.notice(why, true);
            cx.notify();
            return None;
        }
        // A process on a login its account no longer has takes nothing
        // more (also one handed over by the last build).
        self.retire_if_stale(cx);
        let resume = if preparing || behind_unconfirmed {
            None
        } else {
            match self.provider_admission(cx) {
                agent::plugins::Readiness::Pending => {
                    let ids: Vec<u64> =
                        messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
                    self.held_first(&ids, place);
                    if let Some(&first) = ids.first() {
                        self.prepare_provider(first, cx);
                    }
                    self.say_why_waiting(cx);
                    return None;
                }
                agent::plugins::Readiness::Unavailable(_) if self.session.is_some() => {
                    self.retire_unavailable_session(cx);
                    if place == Place::Last && self.has_unconfirmed() {
                        // What the retired process hadn't acknowledged
                        // waits for the user; these wait behind it.
                        None
                    } else if self.session.is_none()
                        && let Some(session_id) = self.resume_to_prepare()
                    {
                        Some(session_id)
                    } else {
                        return Some(messages);
                    }
                }
                agent::plugins::Readiness::Ready | agent::plugins::Readiness::Unavailable(_) => {
                    self.stale_noticed = false;
                    if self.session.is_some() && self.on_removed_account() {
                        let why = match self.account_admission(cx) {
                            agent::accounts::Admission::Hold(why) => why,
                            // Removed all the same: fail closed.
                            _ => format!(
                                "{} was removed: choose where this thread goes on.",
                                self.binding_label()
                            ),
                        };
                        // Its process is on an account removed since: the
                        // messages wait, as for a thread with none, and never
                        // reach that login. An idle process goes now, a
                        // running one after its turn.
                        let ids: Vec<u64> =
                            messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
                        self.held_first(&ids, place);
                        if self.is_running() {
                            self.restart_after_turn = true;
                        } else {
                            self.end_process(cx);
                        }
                        self.notice(why, true);
                        cx.notify();
                        return None;
                    } else if self.is_running() {
                        for m in messages {
                            self.steer(m, foreground, cx);
                        }
                        return None;
                    } else if self.session.is_none()
                        && let agent::accounts::Admission::Hold(why) = self.account_admission(cx)
                    {
                        // Its account can't run it (removed, or a provider
                        // that doesn't know it): the messages stay queued,
                        // and nothing falls back to another account.
                        let ids: Vec<u64> =
                            messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
                        self.held_first(&ids, place);
                        self.notice(why, true);
                        cx.notify();
                        return None;
                    } else if self.session.is_none() && self.scratch_unready() {
                        // The process this starts waits for the folder the
                        // app makes.
                        let ids: Vec<u64> =
                            messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
                        self.held_first(&ids, place);
                        if let Some(&first) = ids.first() {
                            self.prepare_scratch(first, cx);
                        }
                        return None;
                    } else if self.session.is_none()
                        && let Some(session_id) = self.resume_to_prepare()
                    {
                        Some(session_id)
                    } else if let Some(key) = self.skills_needed(cx) {
                        // The process this starts waits for the folder's skills.
                        let ids: Vec<u64> =
                            messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
                        self.held_first(&ids, place);
                        if let Some(&first) = ids.first() {
                            self.prepare_skills(first, key, cx);
                        }
                        return None;
                    } else {
                        return Some(messages);
                    }
                }
            }
        };
        let ids: Vec<u64> = messages.into_iter().map(|m| self.hold(m, foreground, cx)).collect();
        self.held_first(&ids, place);
        if let (Some(session_id), Some(&first)) = (resume, ids.first()) {
            self.prepare_resume(session_id, first, cx);
        }
        None
    }

    /// Messages `ids` just held go at the front of the queue when `place`
    /// says so.
    fn held_first(&mut self, ids: &[u64], place: Place) {
        if place == Place::First {
            let (held, rest): (Vec<_>, Vec<_>) =
                std::mem::take(&mut self.outbox).into_iter().partition(|o| ids.contains(&o.id));
            self.outbox = held.into_iter().chain(rest).collect();
        }
    }

    /// Whether a preparation (resume, skills, scratch folder, provider)
    /// waits to send message `id` once it's done.
    pub fn preparing_for(&self, id: u64) -> bool {
        [
            self.resume_pending,
            self.skills_pending,
            self.scratch_pending,
            self.provider_pending.as_ref().map(|p| p.id),
        ]
        .contains(&Some(id))
    }

    /// A message in the queue may have been delivered: the user decides
    /// (see [`Outgoing::unconfirmed`]).
    pub fn has_unconfirmed(&self) -> bool {
        self.outbox.iter().any(|o| o.unconfirmed)
    }

    /// Take the next messages to go from the queue: the oldest, and while
    /// it and those queued right after it came from another thread, a
    /// plugin or a session outside the app, those too, to go as one (see
    /// [`Outgoing::batches`]). The user's own go one by one, as they may
    /// mean "once that's done".
    fn take_queued_batch(&mut self) -> Vec<Message> {
        let mut batch = Vec::new();
        // Behind a message that may have been delivered, nothing goes on
        // its own; nor while a move holds the queue.
        if self.has_unconfirmed() || self.move_holds_outbox() {
            return batch;
        }
        while let Some(ix) = self.outbox.iter().position(Outgoing::sendable) {
            if !batch.is_empty() && !self.outbox[ix].batches() {
                break;
            }
            let next = self.outbox.remove(ix);
            let batches = next.batches();
            batch.push(Message::from(next));
            if !batches {
                break;
            }
        }
        if !batch.is_empty() {
            self.persist_dirty = true;
        }
        batch
    }

    /// Write a message to the CLI mid-turn. It waits in the outbox until the
    /// CLI echoes it (it read it), then joins the transcript at that point.
    fn steer(&mut self, message: Message, foreground: Foreground, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return self.queue_with_submitted(
                message.text,
                message.attachments,
                message.envelope,
                message.submitted_at_ms,
                foreground,
                cx,
            );
        };
        let id = self.next_outgoing_id;
        let origin = protocol::DeliveryOrigin::Steer { outgoing_id: id };
        let wire = wire_text(&message.text, &message.envelope);
        let written = message_content(&wire, &message.attachments).and_then(|content| {
            session
                .send_correlated(AgentCommand::Send { content }, origin)
                .map_err(|err| format!("{err:#}"))
        });
        if let Err(err) = written {
            self.notice(format!("Failed to send message: {err}"), true);
            cx.notify();
            return;
        }
        if foreground == Foreground::Promote {
            self.set_background(false, cx);
        }
        self.quiet_turn &= message.envelope.quiet;
        self.next_outgoing_id += 1;
        self.bind_here(cx);
        self.outbox.push(Self::outgoing(id, message, OutgoingState::Steering));
        push_written(&mut self.written, Some(id), Some(wire));
        self.persist_dirty = true;
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Hold a message until the running turn ends (send it now if idle).
    /// `sender`: as for [`Thread::send_from`].
    pub fn queue_from(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        sender: Option<Sender>,
        cx: &mut Context<Self>,
    ) {
        self.queue_with(text, attachments, sender.into(), cx);
    }

    /// [`Thread::queue_from`], with everything else that goes with the message.
    pub fn queue_with(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        envelope: Envelope,
        cx: &mut Context<Self>,
    ) {
        let foreground = promotes_from_background(&envelope);
        self.queue_with_submitted(
            text,
            attachments,
            envelope,
            Some(store::now_unix_ms()),
            foreground,
            cx,
        );
    }

    fn queue_with_submitted(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        envelope: Envelope,
        submitted_at_ms: Option<u64>,
        foreground: Foreground,
        cx: &mut Context<Self>,
    ) {
        let text = text.trim().to_owned();
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        if !self.is_running() && self.worktree_pending.is_none() {
            return self.dispatch_with(
                text,
                attachments,
                envelope,
                submitted_at_ms,
                foreground,
                cx,
            );
        }
        let message = Message {
            text,
            attachments,
            envelope,
            submitted_at_ms,
            delivery: None,
            unconfirmed: false,
        };
        self.hold(message, foreground, cx);
    }

    /// `message` as outbox entry `id`, keeping its delivery id if it has one.
    fn outgoing(id: u64, message: Message, state: OutgoingState) -> Outgoing {
        Outgoing {
            id,
            text: message.text,
            attachments: message.attachments,
            state,
            submitted_at_ms: message.submitted_at_ms,
            delivery: message.delivery.unwrap_or_else(new_delivery_id),
            unconfirmed: false,
            envelope: message.envelope,
        }
    }

    /// Put a message in the outbox as queued, to go out later. Its outbox id.
    fn hold(&mut self, message: Message, foreground: Foreground, cx: &mut Context<Self>) -> u64 {
        if foreground == Foreground::Promote {
            self.set_background(false, cx);
        }
        let id = self.next_outgoing_id;
        self.next_outgoing_id += 1;
        self.bind_here(cx);
        let unconfirmed = message.unconfirmed;
        let outgoing =
            Outgoing { unconfirmed, ..Self::outgoing(id, message, OutgoingState::Queued) };
        self.outbox.push(outgoing);
        self.persist_dirty = true;
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        id
    }

    /// The Claude session a new process would resume, if its transcript
    /// hasn't been brought into the current config folder for it yet.
    fn resume_to_prepare(&self) -> Option<String> {
        // A move brings the session over itself, from its recorded folder.
        if self.account_move.is_some() {
            return None;
        }
        let session_id =
            self.session_id.as_ref().filter(|_| self.provider.as_deref() == Some(agent::CLAUDE))?;
        let current = self.claude_folder();
        (self.resume_prepared.as_ref() != Some(&current)).then(|| session_id.clone())
    }

    /// The Claude Code config folder its sessions run in: its account's
    /// (the destination's, once a move's copy is there; from the provider's
    /// live handshake), else the provider's one folder
    /// (a provider that keeps no list, `main`'s).
    fn claude_folder(&self) -> PathBuf {
        self.launch_account()
            .and_then(|id| agent::accounts::folder_of(agent::CLAUDE, id))
            .unwrap_or_else(config_dir::current)
    }

    /// Bring the session's transcript into the current Claude config folder
    /// in the background, if it's in another (it lives in the folder the
    /// session last ran in), then send message `id`, which waits in the
    /// outbox meanwhile, as do messages sent after it. If it can't be
    /// brought over, they stay queued (see [`Thread::resume_ready`]).
    fn prepare_resume(&mut self, session_id: String, id: u64, cx: &mut Context<Self>) {
        self.resume_pending = Some(id);
        let target = self.claude_folder();
        let recorded = self.session_dir.clone();
        // A session with no recorded folder is looked for elsewhere, but
        // never in another account's folder.
        let others = agent::accounts::other_folders(
            agent::CLAUDE,
            self.account.as_deref().unwrap_or(agent::accounts::MAIN),
        );
        // Once accounts were used, a recorded folder must be the account's
        // own: one that's no account's may hold another login.
        let strict = agent::accounts::accounts_used(agent::CLAUDE);
        let task = cx.background_spawn({
            let target = target.clone();
            async move {
                let sources = config_dir::Sources { others: &others, strict };
                config_dir::prepare_resume(&session_id, recorded.as_deref(), &target, &sources)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |thread, cx| thread.resume_ready(target, result, cx));
        })
        .detach();
    }

    /// [`Thread::prepare_resume`] is done: send the message that waited for
    /// it. If the session couldn't be brought over (a copy error, or the
    /// folder it was recorded in doesn't have it), nothing is sent: resuming
    /// whatever copy the new folder has could continue an older transcript.
    /// The messages stay queued, and sending one from the queue tries again.
    fn resume_ready(
        &mut self,
        target: PathBuf,
        result: anyhow::Result<config_dir::Resume>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.resume_pending.take() else { return };
        self.persist_dirty = true;
        let failed = match result {
            Ok(config_dir::Resume::CopiedFrom(from)) => {
                log!(
                    "[thread {}] copied its session from {} to {}",
                    self.id,
                    from.display(),
                    target.display()
                );
                None
            }
            // An old thread with no recorded folder that no folder has:
            // `--resume` reports that itself.
            Ok(config_dir::Resume::Ready | config_dir::Resume::Missing) => None,
            // Gone (deleted, or cleaned up by the CLI): trying again won't
            // bring it back.
            Ok(config_dir::Resume::SourceMissing(source)) => {
                let where_ = if source == target {
                    format!("is no longer in {}", config_dir::tidy(&source))
                } else {
                    format!(
                        "isn't in {}, the Claude config folder it last ran in",
                        config_dir::tidy(&source)
                    )
                };
                Some(format!(
                    "This thread's session {where_}, so it can't be resumed. Your message wasn't \
                     sent: it's still queued, and you can take it back to send it in a new \
                     thread."
                ))
            }
            Ok(config_dir::Resume::OtherAccount(source)) => Some(format!(
                "This thread's session is in {}, another account's Claude config folder, so it \
                 isn't brought over to this one. Your message wasn't sent: it's still queued, \
                 and you can take it back to send it in a new thread.",
                config_dir::tidy(&source)
            )),
            Ok(config_dir::Resume::NoAccount(source)) => Some(format!(
                "This thread's session is in {}, which isn't the folder of any of Claude Code's \
                 accounts, so it isn't brought over. Your message wasn't sent: it's still \
                 queued, and you can take it back to send it in a new thread.",
                config_dir::tidy(&source)
            )),
            Err(err) => Some(format!(
                "Couldn't copy this thread's session into {}: {err:#}. Your message wasn't \
                 sent and is still queued: send it from the queue to try again, or take it \
                 back to edit.",
                config_dir::tidy(&target)
            )),
        };
        if let Some(notice) = failed {
            log!("[thread {}] {notice}", self.id);
            self.notice(notice, true);
            cx.emit(ThreadEvent::MetadataChanged);
            cx.notify();
            return;
        }
        self.resume_prepared = Some(target);
        self.send_held(id, cx);
    }

    /// What the next process's skills would be looked for for, if it starts
    /// now and needs them looked for first: there's no process, its
    /// provider passes other CLIs' skills on and can start, and none were
    /// looked for for this folder and provider just now.
    fn skills_needed(&self, cx: &App) -> Option<SkillsKey> {
        if self.session.is_some() {
            return None;
        }
        let provider = self
            .effective_provider(cx)
            .filter(|p| agent::plugins::imports_skills(p) && agent::plugins::available(p, cx))?;
        let key = (self.work_dir().to_path_buf(), provider);
        let fresh = self
            .skills_prepared
            .as_ref()
            .is_some_and(|p| p.key == key && p.at.elapsed() < SKILLS_FRESH);
        (!fresh).then_some(key)
    }

    /// The skills looked for for a process starting now with `provider`,
    /// if they're for it (see [`Thread::skills_needed`]). Used once.
    fn take_prepared_skills(&mut self, provider: &str) -> Option<Arc<crate::skills::Snapshot>> {
        let prepared = self.skills_prepared.take()?;
        let fresh = prepared.at.elapsed() < SKILLS_FRESH;
        (fresh && prepared.key.0 == self.work_dir() && prepared.key.1 == provider)
            .then_some(prepared.snapshot)
            .flatten()
    }

    /// Look for the skills installed for the thread's folder (off the main
    /// thread, see `crate::skills`, waiting [`crate::skills::START_DEADLINE`]
    /// at most), then send message `id`, which waits in the outbox
    /// meanwhile, as do messages sent after it. The process it starts gets
    /// them.
    fn prepare_skills(&mut self, id: u64, key: SkillsKey, cx: &mut Context<Self>) {
        self.skills_pending = Some(id);
        self.persist_dirty = true;
        let found = crate::skills::resolve(&key.0, cx);
        cx.spawn(async move |this, cx| {
            let snapshot = crate::skills::within(found, crate::skills::START_DEADLINE, cx).await;
            // The thread may be gone.
            let _ = this.update(cx, |thread, cx| thread.skills_ready(key, snapshot, cx));
        })
        .detach();
    }

    /// [`Thread::prepare_skills`] is done: send the message that waited, if
    /// the skills are still for where and how it would start.
    fn skills_ready(
        &mut self,
        key: SkillsKey,
        snapshot: Option<Arc<crate::skills::Snapshot>>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.skills_pending.take() else { return };
        self.persist_dirty = true;
        if snapshot.is_none() {
            log!("[thread {}] no skills found in time: starting with the app's own", self.id);
        }
        self.skills_prepared = Some(PreparedSkills { key, snapshot, at: Instant::now() });
        if !self.send_held(id, cx) {
            // Nothing waits for them any more: the next start looks again.
            self.skills_prepared = None;
        }
    }

    /// Clear `session_reconciling` once an adopted plugin session's provider is
    /// loaded and all buffered/orphaned/`init()`-emitted events have been
    /// handled (or the session has already ended).
    fn reconcile_adopted_if_ready(&mut self, cx: &App) {
        if !self.session_reconciling {
            return;
        }
        match &self.session {
            Some(session) if session.is_plugin() => {
                if agent::plugins::loaded(session.provider(), cx) && self.is_quiet() {
                    self.session_reconciling = false;
                }
            }
            _ => self.session_reconciling = false,
        }
    }

    /// Retire a live/adopted plugin session locally when its provider plugin is
    /// definitively unavailable (disabled, failed to load, or poisoned), matching
    /// `AgentEvent::Exited` cleanup so the thread is never wedged in `Working…`.
    fn retire_unavailable_session(&mut self, cx: &mut Context<Self>) {
        self.let_go_session(cx);
        self.session_reconciling = false;
        self.recap_in_flight = false;
        self.session_skills = None;
        self.turn_took_input = false;
        self.turn_usage = None;
        self._events = None;
        self.scheduled = Scheduled::default();
        self.generation += 1;
        if let Some(turn) = self.active_turn_mut() {
            turn.turn_usage_reported = false;
        }
        if self.active_turn.is_some() {
            self.finish_active_turn(None, store::now_unix_ms(), TurnStatus::Interrupted);
            self.tokens_touched();
        }
        if self.tasks.session_ended() {
            self.persist_dirty = true;
            cx.emit(ThreadEvent::MetadataChanged);
        }
        if self.hold_unacknowledged() {
            self.notice_unconfirmed();
        }
        self.finish_streaming();
        self.resolve_pending_permissions(false);
        self.set_running(false, cx);
    }

    /// Shared provider admission check for both adopted and non-adopted
    /// threads. Reconciles adopted-session buffered events before admitting new
    /// input, and waits for a configured preferred provider rather than
    /// silently falling back while it is still loading or probing.
    fn provider_admission(&mut self, cx: &App) -> agent::plugins::Readiness {
        self.reconcile_adopted_if_ready(cx);
        let readiness = if let Some(session) = &self.session {
            if !session.is_plugin() {
                agent::plugins::Readiness::Ready
            } else {
                let provider = session.provider();
                if self.session_reconciling {
                    if agent::plugins::loaded(provider, cx) {
                        // Provider loaded, still draining buffered/orphaned/`init()` events.
                        agent::plugins::Readiness::Pending
                    } else {
                        match agent::plugins::single_provider_readiness(provider, cx) {
                            agent::plugins::Readiness::Unavailable(err) => {
                                agent::plugins::Readiness::Unavailable(err)
                            }
                            _ => agent::plugins::Readiness::Pending,
                        }
                    }
                } else if agent::plugins::loaded(provider, cx) {
                    agent::plugins::Readiness::Ready
                } else {
                    agent::plugins::single_provider_readiness(provider, cx)
                }
            }
        } else {
            let explicit = self
                .provider
                .clone()
                .or_else(|| self.model.as_deref().and_then(agent::plugins::provider_of));
            match (explicit, self.awaited_provider()) {
                (Some(explicit), _) => agent::plugins::readiness(Some(&explicit), &self.cwd, cx),
                // Waiting for a preference: only once it's unavailable
                // does admission look further (`readiness`).
                (None, Some(awaited)) => {
                    match agent::plugins::single_provider_readiness(awaited, cx) {
                        agent::plugins::Readiness::Unavailable(_) => {
                            self.awaited = None;
                            self.persist_dirty = true;
                            agent::plugins::readiness(None, &self.cwd, cx)
                        }
                        readiness => readiness,
                    }
                }
                (None, None) => agent::plugins::readiness(None, &self.cwd, cx),
            }
        };
        // A session about to start waits for its account's list to be acked
        // too (§7): the provider starts on no account before that.
        // A live session waits too while its provider saves a list the user
        // changed in Settings (it runs nothing meanwhile), and while a list
        // that removes its account isn't acked yet: quietly, not as an error.
        let readiness = match readiness {
            agent::plugins::Readiness::Ready if self.account_wait(cx) => {
                agent::plugins::Readiness::Pending
            }
            readiness => readiness,
        };
        if self.provider_wait_expired
            && matches!(readiness, agent::plugins::Readiness::Pending)
            && !self.settling_wait(cx)
        {
            let provider = self.effective_provider(cx);
            let label = agent::plugins::name(provider.as_deref());
            return agent::plugins::Readiness::Unavailable(format!(
                "{label} didn't finish starting up in time."
            ));
        }
        readiness
    }

    /// True while plugin startup or a relevant provider build is still in
    /// progress (bounded system phases that always signal `plugins_changed`
    /// when done), as opposed to a loaded provider whose `detect()` probe is
    /// still `loading: true`.
    fn provider_still_loading_plugins(&self, cx: &App) -> bool {
        if crate::plugins::registry::plugins_starting(cx) {
            return true;
        }
        let target = self
            .session
            .as_ref()
            .filter(|s| s.is_plugin())
            .map(|s| s.provider().to_owned())
            .or_else(|| self.provider.clone())
            .or_else(|| self.model.as_deref().and_then(agent::plugins::provider_of));
        match target {
            Some(id) => crate::plugins::registry::provider_building(&id, cx),
            None => crate::plugins::registry::any_provider_building(cx),
        }
    }

    /// Classify whether the live plugin session (if any) is ready, still
    /// starting up/reconciling, or backed by a definitively unavailable provider.
    fn session_command_gate(&mut self, cx: &App) -> SessionCommandGate {
        self.reconcile_adopted_if_ready(cx);
        let Some(session) = &self.session else {
            return SessionCommandGate::Ready;
        };
        if !session.is_plugin() {
            return SessionCommandGate::Ready;
        }
        let provider = session.provider();
        if !self.session_reconciling && agent::plugins::loaded(provider, cx) {
            return SessionCommandGate::Ready;
        }
        let label = agent::plugins::name(Some(provider));
        if agent::plugins::loaded(provider, cx)
            || crate::plugins::registry::plugins_starting(cx)
            || crate::plugins::registry::provider_building(provider, cx)
        {
            SessionCommandGate::Starting(format!(
                "{label} is still starting up. Try again in a moment."
            ))
        } else {
            SessionCommandGate::Dead(format!("The {label} provider isn't running."))
        }
    }

    fn prepare_provider(&mut self, id: u64, cx: &mut Context<Self>) {
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROVIDER_READY_TIMEOUT).await;
            this.update(cx, |thread, cx| thread.provider_timed_out(cx)).ok();
        });
        self.provider_pending = Some(ProviderPending { id, _timeout: Some(timeout) });
        self.persist_dirty = true;
    }

    /// Whether a message is waiting for its provider plugin to load/probe or
    /// reconcile adopted-session events.
    pub fn has_provider_pending(&self) -> bool {
        self.provider_pending.is_some()
    }

    /// Whether a message is waiting on any async prerequisite before dispatch
    /// (worktree creation, resume preparation, skills lookup, a scratch
    /// folder being made, or provider readiness).
    pub fn has_pending_dispatch(&self) -> bool {
        self.worktree_pending.is_some()
            || self.resume_pending.is_some()
            || self.skills_pending.is_some()
            || self.scratch_pending.is_some()
            || self.provider_pending.is_some()
    }

    /// Re-check provider readiness after plugins/providers change or after
    /// adopted-session buffered events finish draining.
    pub fn check_provider_ready(&mut self, cx: &mut Context<Self>) {
        if self.provider_pending.is_none() {
            self.reconcile_adopted_if_ready(cx);
            return;
        }
        match self.provider_admission(cx) {
            agent::plugins::Readiness::Pending => self.say_why_waiting(cx),
            agent::plugins::Readiness::Ready | agent::plugins::Readiness::Unavailable(_) => {
                let Some(pending) = self.provider_pending.take() else { return };
                self.persist_dirty = true;
                self.send_held(pending.id, cx);
            }
        }
    }

    /// A wait on another login's turn has no deadline: say why, once a
    /// wait ([`Self::stale_wait_notice`]).
    fn say_why_waiting(&mut self, cx: &mut Context<Self>) {
        if !self.stale_noticed
            && let Some(why) = self.stale_wait_notice(cx)
        {
            self.stale_noticed = true;
            self.notice(why, false);
            cx.notify();
        }
    }

    fn provider_timed_out(&mut self, cx: &mut Context<Self>) {
        if self.provider_pending.is_none() {
            return;
        }
        match self.provider_admission(cx) {
            agent::plugins::Readiness::Ready | agent::plugins::Readiness::Unavailable(_) => {
                let Some(pending) = self.provider_pending.take() else { return };
                self.persist_dirty = true;
                self.send_held(pending.id, cx);
            }
            agent::plugins::Readiness::Pending => {
                if self.settling_wait(cx) {
                    // Not starting up: waiting for its accounts to settle,
                    // which ends on its own (the save's ack, or the stale
                    // process's end: `accounts::stale_gone`) and wakes it.
                    // No deadline: one would send on, or retire a process
                    // mid-turn, while an old login may still run.
                    if let Some(pending) = &mut self.provider_pending {
                        pending._timeout = None;
                    }
                } else if self.provider_still_loading_plugins(cx) {
                    // Plugin startup or a provider build is still running and
                    // will fire `plugins_changed`: keep `provider_pending`
                    // (dropping only the timer) so the send still releases.
                    if let Some(pending) = &mut self.provider_pending {
                        pending._timeout = None;
                    }
                    self.persist_dirty = true;
                    let provider = self.effective_provider(cx);
                    let label = agent::plugins::name(provider.as_deref());
                    self.notice(
                        format!(
                            "{label} is still starting up; your message is queued and will send once it's ready."
                        ),
                        true,
                    );
                    cx.emit(ThreadEvent::MetadataChanged);
                    cx.notify();
                } else {
                    // Plugins are loaded and only a `detect()` probe is still
                    // outstanding: stop waiting so a hung probe cannot stall
                    // the thread or `hal thread send --wait` forever.
                    let Some(pending) = self.provider_pending.take() else { return };
                    self.persist_dirty = true;
                    self.provider_wait_expired = true;
                    self.send_held(pending.id, cx);
                    self.provider_wait_expired = false;
                }
            }
        }
    }

    /// Send what waited for a preparation (`id` is the message it was
    /// for) now that it's done, unless the skills must be looked for first.
    /// The queue goes in order, oldest first, and not while a message in it
    /// may have been delivered. Except `id` itself when it's such a message:
    /// only Send again dispatches one, so it's the user's choice, and it goes
    /// on its own (the others keep waiting). Whether a message went out.
    fn send_held(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let again = self
            .outbox
            .iter()
            .position(|o| o.id == id && o.state == OutgoingState::Queued && o.unconfirmed);
        let first = match again {
            Some(_) => Some(id),
            None if self.has_unconfirmed() => None,
            None => self.outbox.iter().find(|o| o.sendable()).map(|o| o.id),
        };
        let Some(first) = first else {
            cx.emit(ThreadEvent::MetadataChanged);
            cx.notify();
            return false;
        };
        // The process it would start waits for the skills: it stays where
        // it is, with its id, until they're found.
        if let Some(key) = self.skills_needed(cx) {
            self.prepare_skills(first, key, cx);
            cx.emit(ThreadEvent::MetadataChanged);
            cx.notify();
            return false;
        }
        let batch = match again {
            Some(ix) => {
                self.persist_dirty = true;
                vec![Message::from(self.outbox.remove(ix))]
            }
            None => self.take_queued_batch(),
        };
        self.dispatch_all(batch, Place::First, Foreground::Keep, cx);
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        true
    }

    /// The folder the app made for this thread (see `crate::scratch`), if
    /// it works in it: a conversation with no project.
    pub fn scratch_folder(&self) -> Option<PathBuf> {
        let folder = crate::scratch::folder(self.scratch.as_deref()?)?;
        self.cwd.starts_with(&folder).then_some(folder)
    }

    /// Whether a session may start in its folder: never in the scratch
    /// root, nor in a scratch folder before it's made, nor in one it
    /// doesn't hold.
    pub fn may_start_here(&self) -> bool {
        match crate::scratch::place(&self.cwd) {
            crate::scratch::Place::Outside => true,
            crate::scratch::Place::Root => false,
            crate::scratch::Place::Folder(_) => {
                self.scratch_folder().is_some() && self.scratch_ready
            }
        }
    }

    /// It works in its scratch folder, and that isn't known to be there.
    fn scratch_unready(&self) -> bool {
        !self.scratch_ready && self.scratch_folder().is_some()
    }

    /// Have it work in its scratch folder in this data dir: where it was
    /// recorded may be another data dir's (a copied database). Its folder
    /// is made before a session starts there.
    pub fn rebase_scratch(&mut self) {
        let Some(id) = self.scratch.clone() else { return };
        let Some(cwd) = crate::scratch::rebase(&self.cwd, &id) else { return };
        if cwd != self.cwd {
            self.cwd = cwd;
            self.checkout = None;
            self.persist_dirty = true;
        }
        if let Some(work) = self.work_dir.as_deref()
            && let Some(rebased) = crate::scratch::below(work, &id)
            && rebased != work
        {
            self.work_dir = Some(rebased);
            self.persist_dirty = true;
        }
        self.scratch_ready = false;
    }

    /// Make the scratch folder (off the main thread), then send message
    /// `id`, which waits in the outbox meanwhile, as do messages sent after
    /// it. If it can't be made, they stay queued and nothing starts.
    fn prepare_scratch(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(scratch) = self.scratch.clone() else { return };
        self.scratch_pending = Some(id);
        self.persist_dirty = true;
        let cwd = self.cwd.clone();
        let made = cx.background_spawn(async move { crate::scratch::ensure_cwd(&scratch, &cwd) });
        cx.spawn(async move |this, cx| {
            let made = made.await;
            // The thread may be gone.
            let _ = this.update(cx, |thread, cx| thread.scratch_made(made, cx));
        })
        .detach();
    }

    /// Its scratch folder is there, and it works at `cwd` in it (its own
    /// `cwd`, or the folder if that wasn't there: see
    /// `crate::scratch::ensure_cwd`).
    pub fn scratch_found(&mut self, cwd: PathBuf) {
        if cwd != self.cwd {
            self.cwd = cwd;
            self.persist_dirty = true;
        }
        self.scratch_ready = true;
    }

    /// [`Thread::prepare_scratch`] is done.
    fn scratch_made(&mut self, made: std::io::Result<PathBuf>, cx: &mut Context<Self>) {
        let Some(id) = self.scratch_pending.take() else { return };
        self.persist_dirty = true;
        match made {
            Ok(cwd) => {
                self.scratch_found(cwd);
                self.send_held(id, cx);
            }
            Err(err) => {
                log!("[thread {}] couldn't make its folder: {err}", self.id);
                self.notice(
                    format!(
                        "Couldn't make this conversation's folder: {err}. Your message is still \
                         queued: send it again to try once more."
                    ),
                    true,
                );
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
            }
        }
    }

    /// Whether the thread can move to the folder `to` now (see
    /// [`Thread::move_to_folder`]), and why not.
    pub fn can_move_to(&self, to: &Path) -> Result<(), String> {
        if crate::scratch::is_inside(to) {
            return Err("That's a folder the app made for a conversation without a project. \
                        Pick a project's folder."
                .to_owned());
        }
        if !to.is_dir() {
            return Err(format!("{} isn't a folder.", to.display()));
        }
        if to == self.cwd {
            return Err(format!("It's in {} already.", self.cwd.display()));
        }
        if self.has_started()
            && let Some(why) = self.provider.as_deref().and_then(agent::plugins::cant_move)
        {
            return Err(why);
        }
        if let Some(busy) = self.busy(store::now_unix()) {
            return Err(busy.move_refusal());
        }
        Ok(())
    }

    /// Have the thread work in the folder `to` from now on: its project is
    /// that folder's. The process ends; the next message resumes the session
    /// there: the provider finds its conversation by session id, not by
    /// folder (Claude Code's transcript is copied into the current config
    /// folder first, see [`Thread::prepare_resume`]; the Local provider's is
    /// the thread's own), and starts in the new folder. Every session started
    /// from then on is told the folder it began in (see [`move_note`]).
    /// Providers that can't resume elsewhere say so, and
    /// [`Thread::can_move_to`] refuses them, as it does a provider that
    /// isn't loaded.
    /// A worktree it was to start in goes with it, if `to` is in a git
    /// repository too. Only after [`Thread::can_move_to`] says it can (see
    /// `AppState::move_thread_to_folder`, which moves its subthreads too).
    pub fn move_to_folder(&mut self, to: PathBuf, cx: &mut Context<Self>) {
        if self.session.is_some() {
            self.end_process(cx);
        }
        let from = std::mem::replace(&mut self.cwd, to);
        // The old folder's skills: the next session looks for the new one's.
        self.skills_prepared = None;
        self.session_skills = None;
        if self.session_id.is_some() {
            // Where its transcript ends, from an earlier move if the session
            // hasn't run since.
            let last = self.work_dir.take().unwrap_or_else(|| from.clone());
            self.moved_from = Some(self.moved_from.take().unwrap_or(last));
            self.began_in.get_or_insert_with(|| from.clone());
        }
        self.work_dir = None;
        self.transcript = None;
        self.checkout = git::checkout(&self.cwd);
        if let Some(name) = self.worktree.take() {
            match self.checkout.as_ref().and_then(|c| c.main.clone()) {
                Some(main) => {
                    self.checkout = Some(claude_worktree_checkout(main, &name));
                    self.worktree = Some(name);
                }
                None => self.notice(
                    format!("{} isn't in a git repository, so this thread works there rather than in the worktree {name}.", self.cwd.display()),
                    false,
                ),
            }
        }
        if self.has_started() || self.item_count() != 0 {
            self.notice(format!("Moved here from {}.", from.display()), false);
        }
        self.persist_dirty = true;
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Before its first message, have the thread work in the new git
    /// worktree `worktree`, `<main checkout>/.hal/worktrees/<name>` (see
    /// [`Thread::make_worktree`] for who makes it). [`git::new_worktree`]
    /// checks it first, off the main thread.
    pub fn move_to_new_worktree(
        &mut self,
        worktree: git::NewWorktree,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ensure_fresh_for_worktree()?;
        self.make_worktree(worktree.main, worktree.name, cx);
        Ok(())
    }

    /// [`Thread::move_to_new_worktree`] for a thread about to send `text`,
    /// its first message, under a name made from the thread's title, kept
    /// clear of existing branches and folders. Its title comes first: a small
    /// model writes it from `text` (see [`Thread::suggest_title`]), which
    /// takes a few seconds, while `text` waits in the outbox as it would for
    /// git. If no title comes in [`WORKTREE_TITLE_WAIT`], the worktree is
    /// named after the first words of `text` instead.
    pub fn move_to_titled_worktree(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let main = self.worktree_main()?;
        self.move_to_titled_worktree_in(main, text, cx)
    }

    /// [`Thread::move_to_titled_worktree`] when the repository's `main`
    /// checkout was already resolved off the main thread.
    pub fn move_to_titled_worktree_in(
        &mut self,
        main: PathBuf,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ensure_fresh_for_worktree()?;
        let text = text.trim();
        // Named already, before its first message: no title to wait for.
        if let Some(title) = &self.title {
            let base = git::name_from_title(title).unwrap_or_else(|| git::name_from(text));
            let name = git::free_worktree_name(&main, &base);
            self.make_worktree(main, name, cx);
            return Ok(());
        }
        let fallback = git::name_from(text);
        self.worktree_pending = Some(self.cwd.clone());
        self.worktree_naming = Some(main);
        self.persist_dirty = true;
        if text.is_empty() {
            self.name_worktree(&fallback, cx);
            return Ok(());
        }
        // The placeholder `send` would give it; the title replaces it.
        self.title = Some(make_title(text).into());
        self.suggest_title(text.to_owned(), cx);
        if self.worktree_naming.is_none() {
            return Ok(());
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WORKTREE_TITLE_WAIT).await;
            let _ = this.update(cx, |thread, cx| thread.name_worktree(&fallback, cx));
        })
        .detach();
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(())
    }

    fn ensure_fresh_for_worktree(&self) -> Result<(), String> {
        if self.item_count() != 0
            || self.session_id.is_some()
            || self.worktree_pending.is_some()
            || self.worktree.is_some()
        {
            return Err("Only a thread that hasn't started can move to a new worktree.".to_owned());
        }
        Ok(())
    }

    /// The main checkout of the repository an untouched thread is in, for
    /// [`Thread::move_to_titled_worktree`].
    fn worktree_main(&self) -> Result<PathBuf, String> {
        self.ensure_fresh_for_worktree()?;
        git::checkout(&self.cwd).and_then(|c| c.main).ok_or_else(|| {
            format!("{} isn't in a git repository with a main checkout.", self.cwd.display())
        })
    }

    /// The title is in (or took too long): make the worktree waiting for a
    /// name, if one is, from `base` and clear of existing branches and
    /// folders.
    fn name_worktree(&mut self, base: &str, cx: &mut Context<Self>) {
        let Some(main) = self.worktree_naming.take() else { return };
        let name = git::free_worktree_name(&main, base);
        self.make_worktree(main, name, cx);
    }

    /// Work in a new worktree `name` of `main` (the name is checked already).
    ///
    /// Git makes it in the background on
    /// branch `name` (an existing branch of that name is checked out), and
    /// the thread moves into it. Messages sent meanwhile wait in the outbox
    /// and go out once git is done. If git fails, the thread goes back to
    /// its folder, says why, and keeps them queued.
    fn make_worktree(&mut self, main: PathBuf, name: String, cx: &mut Context<Self>) {
        let path = git::worktree_path(&main, &name);
        // Already set while the name was coming.
        if self.worktree_pending.is_none() {
            self.worktree_pending = Some(self.cwd.clone());
        }
        self.cwd.clone_from(&path);
        self.work_dir = None;
        self.persist_dirty = true;
        // What it will be, so the branch shows while git works.
        self.checkout = Some(git::Checkout {
            root: path,
            branch: Some(name.clone()),
            commit: None,
            main: Some(main.clone()),
        });
        let task = cx.background_spawn(async move { git::add_worktree(&main, &name) });
        cx.spawn(async move |this, cx| {
            let made = task.await;
            let _ = this.update(cx, |thread, cx| thread.worktree_made(made, cx));
        })
        .detach();
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// The first message waiting for a worktree starts the turn; any others
    /// wait for it to end, as queued messages do.
    fn send_waiting(&mut self, cx: &mut Context<Self>) {
        if self.has_unconfirmed() {
            return;
        }
        if let Some(ix) = self.outbox.iter().position(Outgoing::sendable) {
            let next = self.outbox.remove(ix);
            self.persist_dirty = true;
            self.dispatch_all(vec![next.into()], Place::Last, Foreground::Keep, cx);
        }
    }

    /// Git is done making the worktree: send what waited, or go back.
    fn worktree_made(&mut self, made: Result<git::AddedWorktree, String>, cx: &mut Context<Self>) {
        let Some(before) = self.worktree_pending.take() else { return };
        match made {
            Ok(added) => {
                cx.defer(move |cx| {
                    crate::worktree_status::worktree_made(&added.path, added.created_at, cx);
                });
                // No session yet, so no transcript to follow: just the
                // checkout, read now rather than left as guessed.
                self.update_checkout(true, cx);
                self.send_waiting(cx);
            }
            Err(err) => {
                self.cwd = before;
                self.persist_dirty = true;
                self.update_checkout(true, cx);
                let waiting = if self.outbox.is_empty() {
                    ""
                } else {
                    " Your message is still queued: send it from here, or take it back to edit."
                };
                self.notice(format!("Couldn't make the worktree: {err}.{waiting}"), true);
            }
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Send a queued message now (it steers while a turn runs), still from
    /// whoever sent it. One that may have been delivered already
    /// ([`Outgoing::unconfirmed`]) goes again, once: the user's decision.
    pub fn send_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        // Already on its way: the preparation sends it once it's done, and
        // taking it out now would hold it again under a new id.
        if self.preparing_for(id) {
            return;
        }
        if let Err(err) = self.prepare_history() {
            log!("[thread] {err}");
            return;
        }
        let Some(ix) =
            self.outbox.iter().position(|o| o.id == id && o.state == OutgoingState::Queued)
        else {
            return;
        };
        let outgoing = self.outbox.remove(ix);
        if self.provider_pending.is_some()
            && !self.outbox.iter().any(|o| o.state == OutgoingState::Queued)
        {
            self.provider_pending = None;
        }
        self.persist_dirty = true;
        // The one clicked goes ahead of what waits behind it. Only a message
        // that may have been delivered still holds a plain one back: that
        // waits behind it (see `Thread::not_yet`).
        let place = if outgoing.unconfirmed || !self.has_unconfirmed() {
            Place::First
        } else {
            Place::Last
        };
        self.dispatch_all(vec![outgoing.into()], place, Foreground::Keep, cx);
    }

    /// Take back a queued message (steered ones are already with Claude).
    /// Taking back the last that may have been delivered lets the queue
    /// behind it go.
    pub fn unqueue(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Option<(String, Vec<Attachment>)> {
        let ix = self.outbox.iter().position(|o| o.id == id && o.state == OutgoingState::Queued)?;
        let outgoing = self.outbox.remove(ix);
        if self.provider_pending.is_some()
            && !self.outbox.iter().any(|o| o.state == OutgoingState::Queued)
        {
            self.provider_pending = None;
        }
        self.persist_dirty = true;
        if outgoing.unconfirmed && !self.has_unconfirmed() && !self.is_running() {
            let batch = self.take_queued_batch();
            self.dispatch_all(batch, Place::First, Foreground::Keep, cx);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Some((outgoing.text, outgoing.attachments))
    }

    /// The CLI read messages we wrote (see [`take_echoed`] for which): the
    /// steered ones join the transcript here; if no turn was running, the
    /// CLI just started one for them.
    fn user_echo(&mut self, text: &str, cx: &mut Context<Self>) {
        let echoed = take_echoed(&mut self.written, text);
        // A command's output says only that the command ran; anything else
        // was a prompt read, even one we couldn't match.
        let output = is_command_output(text);
        self.turn_took_input |= !output || !echoed.is_empty();
        if echoed.is_empty() && !output {
            log!("[thread {}] an echo of nothing it wrote", self.id);
        }
        let mut first_delivered: Option<(usize, Option<u64>)> = None;
        for id in echoed.into_iter().filter_map(|w| w.id) {
            if let Some(delivered) = self.deliver(id) {
                first_delivered.get_or_insert(delivered);
            }
        }
        if !self.is_running() {
            if self.active_turn.is_none() {
                let (user_ix, submitted) = match first_delivered {
                    Some((ix, submitted)) => (Some(ix), submitted),
                    None => (None, None),
                };
                let user_item = user_ix.map(|ix| self.items[ix].id);
                let tid = self.begin_turn(submitted, Some(store::now_unix_ms()), user_item);
                if let Some(ix) = user_ix {
                    self.items[ix].turn_id = Some(tid);
                    self.mark_dirty(ix);
                }
                self.tokens_touched();
            }
            self.set_running(true, cx);
        }
    }

    /// Another Claude session's message (`SendMessage`), which the CLI read
    /// on its own: it joins the transcript, marked with who sent it. Read
    /// while idle, it starts a turn.
    fn peer_message(&mut self, peer: &protocol::PeerMessage, cx: &mut Context<Self>) {
        self.turn_took_input = true;
        let sender = Self::peer_sender(peer, cx);
        let text = Sender::strip_header(&peer.body).trim().to_owned();
        let user_ix = self.push(ItemKind::User {
            text,
            attachments: Vec::new(),
            sender: Some(sender),
            meta: Meta::new(),
        });
        if let Some((task, report)) = &peer.handback {
            self.tasks.handback(task, report);
        }
        self.updated_at = store::now_unix();
        self.persist_dirty = true;
        if !self.is_running() {
            if self.active_turn.is_none() {
                let user_item = self.items[user_ix].id;
                let tid = self.begin_turn(None, Some(store::now_unix_ms()), Some(user_item));
                self.items[user_ix].turn_id = Some(tid);
                self.mark_dirty(user_ix);
                self.tokens_touched();
            }
            self.set_running(true, cx);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// The thread whose Claude sent a peer message, found by its process id
    /// (which Claude Code checked); else the session by the name Claude Code
    /// gave it.
    fn peer_sender(peer: &protocol::PeerMessage, cx: &Context<Self>) -> Sender {
        let me = cx.entity_id();
        let thread = peer.pid.and_then(|pid| {
            crate::app_state::get(cx)
                .read(cx)
                .all_threads()
                .filter(|t| t.entity_id() != me)
                .find(|t| t.read(cx).session_pid() == Some(pid))
                .cloned()
        });
        match thread {
            Some(thread) => {
                let thread = thread.read(cx);
                Sender::Thread {
                    id: thread.id.clone(),
                    title: thread.title.as_ref().map(ToString::to_string),
                }
            }
            None => {
                Sender::Session { name: peer.name.clone().unwrap_or_else(|| peer.from.clone()) }
            }
        }
    }

    /// The process echoes user messages as it reads them.
    fn echoes(&self) -> bool {
        #[cfg(test)]
        if self.test_echoes {
            return true;
        }
        self.session.as_ref().is_some_and(AgentSession::replays_user_messages)
    }

    /// The agent read message `id`: a steered one moves from the outbox
    /// into the transcript (where, and when it was submitted, are returned);
    /// one that started a turn is already there, and is acknowledged.
    fn deliver(&mut self, id: u64) -> Option<(usize, Option<u64>)> {
        if let Some(ix) = self.in_flight.iter().position(|f| f.message.id == id) {
            self.in_flight.remove(ix);
            self.persist_dirty = true;
            return None;
        }
        let ix = self.outbox.iter().position(|o| o.id == id)?;
        let outgoing = self.outbox.remove(ix);
        let item_ix = self.push(ItemKind::User {
            text: outgoing.text,
            attachments: outgoing.attachments,
            sender: outgoing.envelope.sender,
            meta: outgoing.envelope.meta,
        });
        Some((item_ix, outgoing.submitted_at_ms))
    }

    /// The process is gone with messages it hadn't acknowledged. It may have
    /// read them, so none is sent again on its own: each goes back to the
    /// queue marked `unconfirmed`, for the user to send again or remove, and
    /// what's queued behind waits. Whether any did.
    fn hold_unacknowledged(&mut self) -> bool {
        self.written.clear();
        let mut held = false;
        for outgoing in &mut self.outbox {
            if outgoing.state == OutgoingState::Steering {
                outgoing.state = OutgoingState::Queued;
                outgoing.unconfirmed = true;
                held = true;
            }
        }
        held |= self.withdraw_in_flight(None, true);
        if held {
            self.persist_dirty = true;
        }
        held
    }

    /// Say that messages went back to the queue as possibly delivered (see
    /// [`Thread::hold_unacknowledged`]).
    fn notice_unconfirmed(&mut self) {
        let agent = agent::plugins::name(self.provider.as_deref());
        self.notice(
            format!(
                "{agent} stopped before confirming it had your message, so it may have been \
                 delivered. It's back in the queue and won't be sent again on its own: send it \
                 again, or discard it."
            ),
            // Not a failure of its own: the crash, if any, already said so.
            false,
        );
    }

    /// Take the messages that started turn `turn` (any turn: `None`) and
    /// weren't acknowledged out of the transcript, with the turn they began,
    /// and put them back at the front of the queue: `unconfirmed` if the
    /// agent may have read them, else queued to go again. Only when nothing
    /// but notices came after them (so nothing answered them); otherwise
    /// they count as delivered. Whether any went back.
    fn withdraw_in_flight(&mut self, turn: Option<&str>, unconfirmed: bool) -> bool {
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.in_flight)
            .into_iter()
            .partition(|f| turn.is_none_or(|t| f.turn == t));
        self.in_flight = kept;
        if taken.is_empty() {
            return false;
        }
        self.persist_dirty = true;
        let ids: HashSet<u64> = taken.iter().map(|f| f.item).collect();
        let first = self.items.iter().position(|i| ids.contains(&i.id));
        let answered = first.is_none_or(|first| {
            self.items[first..]
                .iter()
                .any(|i| !ids.contains(&i.id) && !matches!(i.kind, ItemKind::Notice { .. }))
        });
        let Some(first) = first.filter(|_| !answered) else {
            log!("[thread {}] messages answered before their turn was recorded as read", self.id);
            return false;
        };
        self.items.retain(|i| !ids.contains(&i.id));
        // Everything from there on moved: saved and redrawn again.
        self.mark_dirty(first);
        drop_missing_items(self.items.len(), &mut self.block_items, &mut self.streamed);
        if self.batch_tail.as_ref().is_some_and(|(head, _)| ids.contains(head)) {
            self.batch_tail = None;
        }
        let turns: HashSet<&str> = taken.iter().map(|f| f.turn.as_str()).collect();
        self.turns.retain(|t| !turns.contains(t.id.as_str()));
        if self.active_turn.as_deref().is_some_and(|t| turns.contains(t)) {
            self.active_turn = None;
        }
        let back = taken.into_iter().map(|f| Outgoing { unconfirmed, ..f.message });
        self.outbox.splice(0..0, back);
        true
    }

    pub fn interrupt(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.is_running() {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) => return Err(msg),
            SessionCommandGate::Dead(msg) => {
                self.retire_unavailable_session(cx);
                self.notice(msg, true);
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
                return Ok(());
            }
        }
        if let Some(turn) = self.active_turn_mut() {
            turn.interrupted = true;
            self.persist_dirty = true;
        }
        // Withdraw any prompt the user hasn't answered; the CLI cancels it too.
        self.resolve_pending_permissions(false);
        if let Some(session) = &self.session
            && let Err(err) = session.send(AgentCommand::Interrupt)
        {
            self.notice(format!("Interrupt failed: {err:#}"), true);
        }
        cx.notify();
        Ok(())
    }

    /// Stop one of the session's tasks (see [`crate::background`]).
    pub fn stop_task(&mut self, task_id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let running = self.tasks.get(task_id).is_some_and(|t| t.is_running());
        if !running {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) => return Err(msg),
            SessionCommandGate::Dead(msg) => {
                self.retire_unavailable_session(cx);
                self.notice(msg, true);
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
                return Ok(());
            }
        }
        let Some(session) = &self.session else { return Ok(()) };
        if let Err(err) = session.send(AgentCommand::StopTask { task_id: task_id.to_owned() }) {
            self.notice(format!("Couldn't stop the task: {err:#}"), true);
            cx.notify();
        }
        Ok(())
    }

    /// Run `model` from now on (`None`: the provider's default). Another
    /// provider's model hands a bound thread ([`Thread::is_bound`]) over to
    /// that provider (see [`Thread::hand_over`]), only as the user decides
    /// ([`Handover`]): refused outright for anyone else, and for the
    /// composer asked about first ([`ModelChange::Asks`]) and taken only
    /// as the answer to that question, at the same [`Thread::binding_gen`].
    /// Keeps the thread's account for the same provider (see
    /// [`Thread::set_model_account`]).
    pub fn set_model(
        &mut self,
        model: Option<String>,
        handover: Handover,
        cx: &mut Context<Self>,
    ) -> Result<ModelChange, String> {
        self.set_model_account(model, None, handover, cx)
    }

    /// [`Thread::set_model`] on `account` of the model's provider
    /// (docs/design/provider-accounts.md §3): the one resolver and
    /// authorizer for every model change.
    ///
    /// 1. The destination (provider, model, account) is resolved: a named
    ///    account must be one of that provider's; with none, the same
    ///    provider keeps the thread's, and another provider's model on a
    ///    bound thread needs that provider never to have had more than one
    ///    account (else "pick the account"). An account is never carried
    ///    across providers.
    /// 2. The whole destination is compared before deciding there's
    ///    nothing to do: the same model on another account is a change.
    /// 3. On a bound thread, a change of (provider, account) is the user's
    ///    alone, asked and answered as a handover is, the answer naming the
    ///    exact destination at the same binding generation.
    /// 4. A confirmed change of account on a thread that has started is a
    ///    move ([`Thread::begin_account_move`]); one that hasn't just binds
    ///    to the new account.
    pub fn set_model_account(
        &mut self,
        model: Option<String>,
        account: Option<String>,
        handover: Handover,
        cx: &mut Context<Self>,
    ) -> Result<ModelChange, String> {
        // Any model change ends the question; only its answer can use it.
        let asked = self.handover_asked.take();
        if handover == Handover::Withdraw {
            return Ok(ModelChange::Done);
        }
        let model = model
            .map(agent::plugins::qualify_model)
            .or_else(|| self.provider.as_ref().map(|id| format!("{id}:default")));
        // The model says which provider runs the thread: until it's bound
        // to one, just that; after, it's handed over. A thread bound before
        // any provider could be named has none to hand over from.
        let provider = model.as_deref().and_then(agent::plugins::provider_of);
        let current = self.effective_provider(cx);
        let named = account.is_some();
        let target = self.resolve_account(provider.as_deref(), current.as_deref(), account)?;
        // During an unfinished move, its binding is the move's: only a pick
        // of an account (the destination again for a failed move, another
        // one, or its own to cancel) changes it, and that's the user's
        // alone. A change of provider waits for the move.
        let move_pick = self.move_pick(target.as_deref().filter(|_| named));
        if let Some(pick) = move_pick {
            if provider != current {
                return Err(format!(
                    "This thread is moving to another account: pick {} in its model menu to \
                     stay there first, or wait for the move to finish.",
                    self.binding_label()
                ));
            }
            if !pick {
                if self.model != model {
                    self.set_move_model(model);
                    cx.emit(ThreadEvent::MetadataChanged);
                    cx.notify();
                }
                return Ok(ModelChange::Done);
            }
        }
        if self.model == model && target == self.account && move_pick.is_none() {
            return Ok(ModelChange::Done);
        }
        let moves_account = provider == current
            && provider.as_deref().is_some_and(agent::accounts::keeps_accounts)
            && move_pick.unwrap_or(target != self.account);
        let crossing = current.is_some() && (provider != current || moves_account);
        if crossing && self.is_bound() {
            let destination = Destination {
                current: current.as_deref(),
                provider: provider.as_deref(),
                model: model.as_deref(),
                account: target.as_deref(),
                moves_account,
            };
            if let Some(change) = self.authorize(&destination, handover, asked.as_ref())? {
                return Ok(change);
            }
        }
        if moves_account && (self.has_started() || self.account_move.is_some()) {
            // A started thread's session goes with it: that's a move.
            let target = target.unwrap_or_default();
            if let Err(err) = self.begin_account_move(model.clone(), &target, cx) {
                self.notice(err, true);
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
            }
            return Ok(ModelChange::Done);
        }
        if provider == self.provider {
            match self.session_command_gate(cx) {
                SessionCommandGate::Ready => {}
                SessionCommandGate::Starting(msg) => return Err(msg),
                SessionCommandGate::Dead(msg) => {
                    self.retire_unavailable_session(cx);
                    self.notice(msg, true);
                }
            }
        }
        if provider != self.provider {
            if self.has_started() {
                if let Err(err) = self.hand_over(provider, model.as_deref(), cx) {
                    self.notice(err, true);
                    cx.notify();
                    return Ok(ModelChange::Done);
                }
            } else {
                self.set_provider(provider);
            }
        }
        self.set_account(target);
        self.model = model;
        self.resolved_model = None;
        self.persist_dirty = true;
        if let Some(session) = &self.session {
            let value = self.model.as_deref().unwrap_or("default");
            if let Err(err) = session.send(AgentCommand::SetModel { model: value.to_owned() }) {
                self.notice(format!("Couldn't switch model: {err:#}"), true);
            }
        }
        // The window size depends on the model.
        self.refresh_context();
        // Drop an effort level the new model doesn't accept.
        if let Some(effort) = &self.effort
            && let Some(levels) = effort_levels(self.model.as_deref())
            && !levels.contains(effort)
            && let Err(err) = self.set_effort(None, cx)
        {
            log!("[thread {}] couldn't clear effort after model switch: {err}", self.id);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(ModelChange::Done)
    }

    /// Whether the user's `handover` lets a bound thread cross to
    /// `destination` (§3): refused when it's not the user's, `Some` question
    /// to ask first (a pick, or an answer to another question), `None` when
    /// it may go ahead (the answer to this very question, or confirmed).
    fn authorize(
        &mut self,
        destination: &Destination<'_>,
        handover: Handover,
        asked: Option<&handover::Asked>,
    ) -> Result<Option<ModelChange>, String> {
        let Destination { current, provider, model, account, moves_account } = *destination;
        let generation = self.binding_gen;
        let value = model.unwrap_or_default().to_owned();
        let now = store::now_unix();
        match handover {
            Handover::Unconfirmed if moves_account => Err(format!(
                "This thread runs on {}. Only you can move it to {}: pick that account in its \
                 model menu and confirm.",
                self.binding_label(),
                account_label(provider, account),
            )),
            Handover::Unconfirmed => Err(format!(
                "This thread runs on {}. Only you can hand it over to {}: pick that model in \
                 its model menu and confirm.",
                agent::plugins::name(current),
                agent::plugins::name(provider),
            )),
            Handover::Answer
                if asked.is_some_and(|a| a.answered_by(&value, account, generation, now)) =>
            {
                Ok(None)
            }
            Handover::UserPick | Handover::Answer => {
                let account = account.map(str::to_owned);
                self.handover_asked = Some(handover::Asked {
                    model: value.clone(),
                    account: account.clone(),
                    generation,
                    at: now,
                });
                Ok(Some(ModelChange::Asks(value, account)))
            }
            Handover::Confirmed | Handover::Withdraw => Ok(None),
        }
    }

    /// The account a model change to `provider` (from `current`) lands on
    /// ([`Thread::set_model_account`]'s first step), or why it can't.
    fn resolve_account(
        &self,
        provider: Option<&str>,
        current: Option<&str>,
        account: Option<String>,
    ) -> Result<Option<String>, String> {
        let Some(provider) = provider.filter(|p| agent::accounts::keeps_accounts(p)) else {
            return Ok(None);
        };
        if let Some(account) = account {
            agent::accounts::check_named(provider, &account)?;
            return Ok(Some(account));
        }
        if Some(provider) == current {
            return Ok(self.account.clone());
        }
        if !self.is_bound() {
            // It binds to that provider's default when it starts.
            return Ok(None);
        }
        // Another provider for a bound thread, and nobody said which of its
        // accounts: only when there's no telling them apart.
        if agent::accounts::accounts_used(provider) {
            return Err(format!(
                "{} has more than one account: pick the account in this thread's model menu.",
                agent::plugins::name(Some(provider))
            ));
        }
        Ok(Some(
            agent::accounts::live_default(provider)
                .map_or_else(|| agent::accounts::MAIN.to_owned(), |(id, _)| id),
        ))
    }

    /// Run on `account` from now on (for a thread that hasn't started, or a
    /// handover), moving [`Thread::binding_gen`] on if it's bound and that's
    /// a change.
    fn set_account(&mut self, account: Option<String>) {
        if self.account == account {
            return;
        }
        if self.is_bound() {
            self.binding_gen += 1;
        }
        self.account = account;
        self.account_revision = None;
        self.persist_dirty = true;
    }

    /// The provider account it's bound to (or, before it binds, the one
    /// it will bind to, if that's known).
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// The account it's bound to, or a draft's chosen one, for showing:
    /// (provider, id, name, removed). `None` for a provider without
    /// accounts, or a draft that chose none (it starts on the default).
    pub fn account_ref(&self) -> Option<(String, String, String, bool)> {
        let provider = self.provider.as_deref()?;
        let id = self.account.as_deref()?;
        let (name, removed) = agent::accounts::display(provider, id);
        Some((provider.to_owned(), id.to_owned(), name, removed))
    }

    /// "Claude Code · Work", or the provider alone with no account.
    pub fn binding_label(&self) -> String {
        account_label(self.provider.as_deref(), self.account.as_deref())
    }

    /// A Claude Code or Codex thread saved before accounts, bound to its
    /// provider, binds to `main`: the folder it ran in then (§2 "Old Claude
    /// and Codex rows bind to main"). However late it's opened, and
    /// whatever the default is by then.
    fn bind_legacy_account(&mut self) {
        if self.account.is_none()
            && self.is_bound()
            && self.provider.as_deref().is_some_and(agent::accounts::keeps_accounts)
        {
            self.account = Some(agent::accounts::MAIN.to_owned());
            self.persist_dirty = true;
        }
    }

    /// Bind its account now, if its provider keeps accounts and it has
    /// none yet: the provider's current default, from its live handshake
    /// (§2: "binds at creation if that pair is known then, otherwise at the
    /// first send"). Left alone while the provider hasn't said.
    fn bind_account(&mut self) {
        let Some(provider) = self.provider.as_deref() else { return };
        if self.account.is_some() || !agent::accounts::keeps_accounts(provider) {
            return;
        }
        if self.account_from_folder {
            let Some(dir) = self.session_dir.as_deref() else { return };
            let account = match agent::accounts::owner_of_folder(provider, dir) {
                agent::accounts::Owner::Account(id) => id,
                agent::accounts::Owner::Nobody => agent::accounts::MAIN.to_owned(),
                agent::accounts::Owner::Unknown => return,
            };
            self.account = Some(account);
            self.account_from_folder = false;
            self.persist_dirty = true;
            return;
        }
        if let Some((id, revision)) = agent::accounts::live_default(provider) {
            self.account = Some(id);
            self.account_revision = revision;
            self.persist_dirty = true;
        }
    }

    /// Whether its account lets it start a session now (§7 "Live provider
    /// required"): the one it's bound to, else the one it would bind to
    /// (the source of its model's, else the provider's current default).
    /// It doesn't bind: callers do ([`Thread::bind_account`]).
    fn account_admission(&self, cx: &App) -> agent::accounts::Admission {
        use agent::accounts::Admission;
        let Some(provider) = self.effective_provider(cx) else { return Admission::Ready(None) };
        if !agent::accounts::keeps_accounts(&provider) {
            return Admission::Ready(None);
        }
        // Another thread's move is putting this session where it would run.
        if let Some(why) = self.session_being_copied() {
            return Admission::Hold(why);
        }
        // A process of the last build's may still be writing it, unseen.
        if let Some(why) = self.session_left_running() {
            return Admission::Hold(why);
        }
        // A move's session waits on its destination, on the folder picked.
        if let Some(m) = self.account_move.as_ref().filter(|m| m.stage == MoveStage::Resuming) {
            return match self.move_destination(m, cx) {
                config_dir::MoveCheck::Current => agent::accounts::admission(&provider, &m.to, cx),
                config_dir::MoveCheck::Held(why) => Admission::Hold(why),
                config_dir::MoveCheck::NotReady | config_dir::MoveCheck::Stale => {
                    Admission::Pending
                }
            };
        }
        if self.account.is_none()
            && self.account_from_folder
            && let Some(dir) = self.session_dir.as_deref()
        {
            // An import waits for its folder's owner to be known.
            return match agent::accounts::owner_of_folder(&provider, dir) {
                agent::accounts::Owner::Account(id) => {
                    agent::accounts::admission(&provider, &id, cx)
                }
                agent::accounts::Owner::Nobody => {
                    agent::accounts::admission(&provider, agent::accounts::MAIN, cx)
                }
                agent::accounts::Owner::Unknown => Admission::Pending,
            };
        }
        let (model, account) = self.effective_binding(cx);
        let same_provider = model.as_deref().and_then(agent::plugins::provider_of).as_deref()
            == Some(provider.as_str());
        let account = match account.filter(|_| same_provider || self.provider.is_some()) {
            Some(account) => account,
            None => match agent::accounts::live_default(&provider) {
                Some((id, _)) => id,
                None => return Admission::Pending,
            },
        };
        agent::accounts::admission(&provider, &account, cx)
    }

    /// Give the thread a title of the user's choosing. Blank is ignored. A
    /// title Haiku is still working on won't overwrite it.
    pub fn rename(&mut self, title: &str, cx: &mut Context<Self>) {
        let title = title.trim();
        if title.is_empty() || self.title.as_deref() == Some(title) {
            return;
        }
        self.title = Some(SharedString::from(title.to_owned()));
        self.persist_dirty = true;
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    pub fn set_effort(
        &mut self,
        effort: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.effort == effort {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) => return Err(msg),
            SessionCommandGate::Dead(msg) => {
                self.retire_unavailable_session(cx);
                self.notice(msg, true);
            }
        }
        self.effort = effort;
        self.persist_dirty = true;
        if let Some(session) = &self.session
            && let Err(err) = session.send(AgentCommand::SetEffort { effort: self.effort.clone() })
        {
            self.notice(format!("Couldn't change effort: {err:#}"), true);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(())
    }

    pub fn set_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) -> Result<(), String> {
        if self.mode == mode {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) => return Err(msg),
            SessionCommandGate::Dead(msg) => {
                self.retire_unavailable_session(cx);
                self.notice(msg, true);
            }
        }
        if mode == PermissionMode::Plan {
            self.mode_before_plan = Some(self.mode);
        }
        self.mode = mode;
        self.persist_dirty = true;
        if let Some(session) = &self.session
            && let Err(err) = session.send(AgentCommand::SetMode { mode })
        {
            self.notice(format!("Couldn't switch permission mode: {err:#}"), true);
        }
        cx.emit(ThreadEvent::ModeChosen(mode));
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(())
    }

    /// Answer a pending permission prompt on the tool at `item_ix`.
    pub fn answer_permission(
        &mut self,
        item_ix: usize,
        allow: bool,
        remember: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pending = matches!(
            self.items.get(item_ix),
            Some(Item { kind: ItemKind::Tool(tool), .. })
                if matches!(tool.permission, Some(PermissionState::Pending(_)))
        );
        if !pending {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) | SessionCommandGate::Dead(msg) => return Err(msg),
        }
        let Some(Item { kind: ItemKind::Tool(tool), .. }) = self.items.get_mut(item_ix) else {
            return Ok(());
        };
        let Some(PermissionState::Pending(request)) = tool.permission.take() else {
            return Ok(());
        };
        let result = match &self.session {
            Some(session) if allow => session.send(AgentCommand::Allow {
                request: request.clone(),
                input: None,
                remember,
            }),
            Some(session) => session.send(AgentCommand::Deny { request: request.clone() }),
            None => Ok(()),
        };
        tool.permission =
            Some(if allow { PermissionState::Allowed } else { PermissionState::Denied });
        // Approving a plan leaves plan mode: go back to where the user was.
        if allow && request.tool_name == "ExitPlanMode" && self.mode == PermissionMode::Plan {
            let next = self.mode_before_plan.take().unwrap_or(PermissionMode::Auto);
            self.mode = next;
            self.persist_dirty = true;
            if let Some(session) = &self.session {
                let _ = session.send(AgentCommand::SetMode { mode: next });
            }
            cx.emit(ThreadEvent::MetadataChanged);
        }
        self.mark_dirty(item_ix);
        if let Err(err) = result {
            self.notice(format!("Couldn't deliver permission answer: {err:#}"), true);
        }
        cx.notify();
        Ok(())
    }

    /// Answer a pending AskUserQuestion with `(question, answer)` pairs.
    pub fn answer_question(
        &mut self,
        item_ix: usize,
        answers: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pending = matches!(
            self.items.get(item_ix),
            Some(Item { kind: ItemKind::Tool(tool), .. })
                if matches!(tool.permission, Some(PermissionState::Pending(_)))
        );
        if !pending {
            return Ok(());
        }
        match self.session_command_gate(cx) {
            SessionCommandGate::Ready => {}
            SessionCommandGate::Starting(msg) | SessionCommandGate::Dead(msg) => return Err(msg),
        }
        let Some(Item { kind: ItemKind::Tool(tool), .. }) = self.items.get_mut(item_ix) else {
            return Ok(());
        };
        let Some(PermissionState::Pending(request)) = tool.permission.take() else {
            return Ok(());
        };
        let mut input = request.input.clone();
        if let Some(obj) = input.as_object_mut() {
            obj.insert(
                "answers".into(),
                Value::Object(
                    answers.iter().map(|(q, a)| (q.clone(), Value::String(a.clone()))).collect(),
                ),
            );
        }
        let result = match &self.session {
            Some(session) => {
                session.send(AgentCommand::Allow { request, input: Some(input), remember: false })
            }
            None => Ok(()),
        };
        tool.permission = Some(PermissionState::Allowed);
        tool.answers = Some(answers);
        self.mark_dirty(item_ix);
        if let Err(err) = result {
            self.notice(format!("Couldn't deliver your answer: {err:#}"), true);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(())
    }

    /// Dev hook: approve every pending permission prompt once.
    pub fn dev_approve_all(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<usize> = (0..self.items.len())
            .filter(|&ix| {
                matches!(&self.items[ix].kind,
                    ItemKind::Tool(t) if matches!(t.permission, Some(PermissionState::Pending(_))))
            })
            .collect();
        for ix in pending {
            if let Err(err) = self.answer_permission(ix, true, false, cx) {
                log!("[dev] approve_all: {err}");
            }
        }
    }

    /// Dev hook: expand every tool call.
    pub fn dev_expand_tools(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.prepare_history() {
            log!("[thread] {err}");
            return;
        }
        for ix in 0..self.items.len() {
            if let ItemKind::Tool(tool) = &mut self.items[ix].kind {
                tool.expanded = true;
                self.mark_dirty(ix);
            }
        }
        cx.notify();
    }

    pub fn toggle_expanded(&mut self, item_ix: usize, cx: &mut Context<Self>) {
        if let Err(err) = self.prepare_history() {
            log!("[thread] {err}");
            return;
        }
        match self.items.get_mut(item_ix).map(|i| &mut i.kind) {
            Some(ItemKind::Tool(tool)) => tool.expanded = !tool.expanded,
            Some(ItemKind::Thinking { expanded, .. }) => *expanded = !*expanded,
            _ => return,
        }
        self.mark_dirty(item_ix);
        cx.notify();
    }

    // ---- Session plumbing -------------------------------------------------

    /// Hand the thread over to provider `to`, for its model `model` (see
    /// [`handover`]): the session ends and is kept for forks from its part
    /// of the conversation, and the next message starts a new one on `to`
    /// with a recap of the transcript. Only while it's idle, as moving it
    /// is. The caller sets the model.
    fn hand_over(
        &mut self,
        to: Option<String>,
        model: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let from = agent::plugins::name(self.provider.as_deref());
        let Some(to) = to else {
            return Err(format!(
                "No provider offers {}, so this thread stays on {from}.",
                model.unwrap_or("that model")
            ));
        };
        let name = agent::plugins::name(Some(&to));
        self.can_hand_over()?;
        if self.session.is_some() {
            self.end_process(cx);
        }
        if let (Some(provider), Some(session)) = (self.provider.clone(), self.session_id.take()) {
            self.past_sessions.push(PastSession {
                provider,
                model: self.model.clone(),
                effort: self.effort.clone(),
                session,
                account: self.account.clone(),
                session_dir: self.session_dir.clone(),
            });
        }
        // The new session starts where the old one was working (never the
        // scratch root a session may have reported: `work_dir` says where).
        self.cwd = self.work_dir().to_path_buf();
        self.work_dir = None;
        self.moved_from = None;
        self.transcript = None;
        self.resume_prepared = None;
        // A worktree an older version asked Claude to make: made already.
        self.worktree = None;
        self.fork_pending = false;
        self.resume_at = None;
        self.checkpoint = None;
        self.context = None;
        self.cache = None;
        self.context_poll = ContextPoll::default();
        self.set_provider(Some(to));
        self.handover_pending = true;
        self.bind();
        self.persist_dirty = true;
        self.notice(
            format!(
                "Handed over from {from} to {name}. {name} gets a recap of this conversation \
                 with your next message."
            ),
            false,
        );
        Ok(())
    }

    /// Whether it can be handed over to another provider now (see
    /// [`Thread::hand_over`]), and why not: only while it's idle.
    pub fn can_hand_over(&self) -> Result<(), String> {
        if self.is_idle(store::now_unix()) {
            return Ok(());
        }
        Err("It's busy (a turn, a background task, a message on its way or a question \
             for you); hand it over once that's done."
            .to_owned())
    }

    /// Handed over, and the new provider hasn't had the recap yet.
    pub fn handover_pending(&self) -> bool {
        self.handover_pending
    }

    /// The recap the new provider reads after a handover (see
    /// [`handover::recap`]), each reply named by the provider whose turn
    /// it was. `None` when there's nothing to recap.
    fn recap(&self) -> Option<String> {
        let providers: HashMap<&str, &str> = self
            .turns
            .iter()
            .filter_map(|t| Some((t.id.as_str(), t.provider.as_deref()?)))
            .collect();
        let agent = |item: &Item| {
            let provider = providers.get(item.turn_id.as_deref()?)?;
            Some(agent::plugins::name(Some(provider)))
        };
        let budget = handover::budget(self.provider.as_deref().unwrap_or_default());
        handover::recap(&self.items, budget, agent)
    }

    /// It has had an agent, so its provider is settled until it's handed
    /// over (see [`Thread::hand_over`]).
    pub fn has_started(&self) -> bool {
        self.session.is_some() || self.session_id.is_some()
    }

    /// It holds conversation its provider has (or is about to get), so
    /// moving it to another provider is a handover the user must confirm
    /// ([`Handover`], docs/design/provider-accounts.md §2 "bound for
    /// good"). Wider than [`Thread::has_started`]: after a handover, or in
    /// a fork carrying a recap, there's no session id, yet the conversation
    /// is there. Accounts (#438 stage 1) extend this rule; keep it the one
    /// place that decides.
    pub fn is_bound(&self) -> bool {
        self.bound || self.bound_by_state()
    }

    /// What binds it now, in memory ([`Thread::is_bound`] also keeps what
    /// bound it before).
    fn bound_by_state(&self) -> bool {
        self.has_started()
            || self.handover_pending
            || !self.past_sessions.is_empty()
            || !self.outbox.is_empty()
            || self.items.iter().any(|item| matches!(item.kind, ItemKind::User { .. }))
    }

    /// End the handover question it asked, if any (it couldn't be shown).
    pub fn withdraw_handover(&mut self) {
        self.handover_asked = None;
    }

    /// Keep it bound from now on, to the provider it would run on now
    /// (#440): a thread made before providers loaded names none, and its
    /// default could change while its first message waits. While admission
    /// is still waiting for a preferred provider (or for any), it's named
    /// when the message goes (`start_session`), to the one admission let
    /// it go to ([`agent::plugins::binding_for`]).
    fn bind_here(&mut self, cx: &App) {
        // Only the first bind decides: a later message waits for the same
        // preference, whatever the default has become meanwhile.
        if self.provider.is_none() && self.model.is_none() && self.awaited.is_none() {
            if let Some((model, account)) = agent::plugins::binding_for(&self.cwd, cx) {
                let provider = agent::plugins::provider_of(&model);
                self.model = Some(model);
                self.set_provider(provider);
                self.account = account;
            } else if let Some((provider, model, account)) =
                agent::plugins::awaited_binding(&self.cwd, cx)
            {
                self.awaited = Some(AwaitedBinding { provider, model, account });
                self.persist_dirty = true;
            }
        }
        self.bind_account();
        self.bind();
    }

    /// Keep it bound from now on ([`Thread::is_bound`]).
    fn bind(&mut self) {
        if !self.bound {
            self.bound = true;
            self.persist_dirty = true;
        }
    }

    /// Moves on each time its provider changes (see `binding_gen`).
    pub fn binding_gen(&self) -> u64 {
        self.binding_gen
    }

    /// Run on `provider` from now on, moving [`Thread::binding_gen`] on if
    /// that's a change.
    fn set_provider(&mut self, provider: Option<String>) {
        if provider.is_some() && self.awaited.take().is_some() {
            self.persist_dirty = true;
        }
        if self.provider != provider {
            self.provider = provider;
            self.binding_gen += 1;
            self.persist_dirty = true;
        }
    }

    /// Its provider says it runs session `session_id` now: a fork's first
    /// turn gives it one of its own.
    pub(super) fn take_session_id(&mut self, session_id: String) {
        if self.session_id.as_deref() != Some(&session_id) {
            self.persist_dirty = true;
            // A fork's session has the original's messages, under the same
            // ids; another new one has none of them.
            if !self.fork_pending {
                self.checkpoint = None;
            }
            // A fork's first turn: it has a session of its own now.
            self.fork_pending = false;
            self.resume_at = None;
            self.transcript = None;
            // Made, and the session comes back to it on its own.
            self.worktree = None;
        }
        self.session_id = Some(session_id);
        self.bind();
    }

    fn start_session(&mut self, cx: &mut Context<Self>) -> anyhow::Result<()> {
        self.turn_took_input = false;
        if self.provider.is_none() && self.model.is_none() {
            // The account comes from the same source as the model (§2): the
            // awaited preference's, saved with it.
            let (model, account) = self.effective_binding(cx);
            self.model = model;
            self.set_provider(self.model.as_deref().and_then(agent::plugins::provider_of));
            if self.account.is_none() {
                self.account = account.filter(|_| {
                    self.provider.as_deref().is_some_and(agent::accounts::keeps_accounts)
                });
            }
        }
        let provider = self.effective_provider(cx).ok_or_else(|| {
            anyhow::anyhow!("Enable an available agent provider before sending a message.")
        })?;
        anyhow::ensure!(
            agent::plugins::available(&provider, cx),
            "The {} provider is unavailable or disabled.",
            agent::plugins::name(Some(&provider))
        );
        anyhow::ensure!(
            self.may_start_here(),
            "This conversation's folder isn't ready yet: send your message again."
        );
        if !self.has_started() {
            self.set_provider(Some(provider.clone()));
            // Named for Claude Code, which makes it, before a model change.
            if self.provider.as_deref() != Some(agent::CLAUDE)
                && let Some(name) = self.worktree.take()
            {
                self.persist_dirty = true;
                self.update_checkout(false, cx);
                self.notice(
                    format!("This agent doesn't make worktrees, so it works in {} rather than the worktree {name}.", self.cwd.display()),
                    true,
                );
            }
        }
        self.bind_account();
        let revision = match self.account_admission(cx) {
            agent::accounts::Admission::Ready(revision) => revision,
            agent::accounts::Admission::Pending => anyhow::bail!(
                "{} is still starting up. Send your message again in a moment.",
                agent::plugins::name(Some(&provider))
            ),
            agent::accounts::Admission::Hold(why) => anyhow::bail!("{why}"),
        };
        if self.account.is_some() && self.account_revision.is_none() && self.account_move.is_none()
        {
            self.account_revision = revision;
            self.persist_dirty = true;
        }
        let claude_dir = (provider == agent::CLAUDE).then(|| self.claude_folder());
        let drawing_note = crate::instance::drawing_note(&provider, cx);
        self.resume_prepared = None;
        let skills = self.take_prepared_skills(&provider);
        // A move's destination, once its session is there (it commits when
        // this process reports that session); else the binding.
        let account = self
            .launch_account()
            .map(str::to_owned)
            .filter(|_| agent::accounts::keeps_accounts(&provider));
        let config = StartConfig {
            provider,
            cwd: self.cwd.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission_mode: self.mode,
            resume: self.session_id.clone(),
            fork_session: self.fork_pending && self.session_id.is_some(),
            resume_at: self.resume_at.clone().filter(|_| self.fork_pending),
            worktree: self.worktree.clone(),
            // Which app this is and what it draws, then (for Customize
            // threads) the plugin brief, then whatever the plugin that
            // started it asked for.
            append_system_prompt: Some(
                std::iter::once(crate::instance::prompt())
                    .chain(drawing_note)
                    .chain(self.worker_prompt())
                    .chain(
                        self.plugin_source
                            .as_deref()
                            .map(|id| crate::plugins::manager::plugin_thread_prompt(id, &self.cwd)),
                    )
                    .chain(self.instructions.clone().filter(|i| !i.trim().is_empty()))
                    .chain(self.began_in.as_deref().map(|from| move_note(from, &self.cwd)))
                    .chain(self.scratch_folder().map(|f| crate::scratch::agent_note(&f)))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            env: {
                let mut env = crate::instance::env();
                // So `hal call` can tell plugins which thread is calling.
                env.push(("HAL_THREAD".into(), self.id.clone()));
                env
            },
            hal: HalIntegration { thread: self.id.clone(), rules: self.rules.clone() },
            skills,
            account,
            revision,
        };
        let (session, events) = self.start_agent(&config)?;
        if let Some(m) = self.account_move.as_mut().filter(|m| m.stage == MoveStage::Resuming) {
            // The one process that can commit this move.
            m.target = session.plugin_id_for_request().map(str::to_owned);
            self.persist_dirty = true;
        }
        self.process_cost = 0.;
        self.process_resumed = config.resume.is_some();
        self.context_poll = ContextPoll::default();
        self.stderr_tail.clear();
        self.listen(session, events, cx);
        // No account named: the provider starts it on `main`'s.
        let account = config.account.as_deref().unwrap_or(agent::accounts::MAIN);
        self.process_login = agent::accounts::login_of(&config.provider, account);
        self.restart_after_turn = false;
        // A move records the destination's folder when it commits.
        if self.account_move.is_none() && self.session_dir != claude_dir {
            self.session_dir = claude_dir;
            self.persist_dirty = true;
        }
        Ok(())
    }

    /// Start the provider's agent for `config`.
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "tests start a fake for this thread")
    )]
    fn start_agent(
        &self,
        config: &StartConfig,
    ) -> anyhow::Result<(AgentSession, futures::channel::mpsc::UnboundedReceiver<AgentEvent>)> {
        #[cfg(test)]
        if let Some(started) = account_move::fake_start(&self.id, config) {
            return Ok(started);
        }
        AgentSession::start(config)
    }

    /// Take on a running process and handle its events.
    fn listen(
        &mut self,
        session: AgentSession,
        mut events: futures::channel::mpsc::UnboundedReceiver<AgentEvent>,
        cx: &mut Context<Self>,
    ) {
        self.generation += 1;
        let generation = self.generation;
        let handled = session.handled_counter();
        self.active_at = store::now_unix();
        self.scheduled = Scheduled::default();
        self._events = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = events.next().await {
                // Drain whatever else is queued so a burst of deltas costs one update.
                let mut batch = vec![first];
                while batch.len() < 256 {
                    match events.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
                let count = batch.len() as u64;
                let alive = this.update(cx, |thread, cx| {
                    for event in batch {
                        thread.handle_event(generation, event, cx);
                    }
                    handled.fetch_add(count, std::sync::atomic::Ordering::AcqRel);
                    if thread.session_reconciling || thread.provider_pending.is_some() {
                        thread.check_provider_ready(cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        self.let_go_session(cx);
        self.session = Some(session);
    }

    // ---- Restarting in place (see `crate::handoff`) ---------------------------

    /// Stop reading the process's output, at a clean point.
    pub fn pause_for_handoff(&self) {
        if let Some(session) = &self.session {
            session.pause();
        }
    }

    /// Paused, with every event read so far handled (or no process).
    pub fn is_quiet(&self) -> bool {
        self.session.as_ref().is_none_or(AgentSession::is_quiet)
    }

    /// The handoff didn't happen: carry on.
    pub fn resume_after_handoff(&self) {
        if let Some(session) = &self.session {
            session.resume();
        }
    }

    /// Describe the live process and mid-turn state for the next build (and
    /// keep its pipes open across `exec`). Call once paused and quiet.
    pub fn handoff(&self) -> Option<ThreadHandoff> {
        let (session, plugin) = match self.session.as_ref()?.handoff() {
            Handoff::Claude(session) => (Some(session), None),
            Handoff::Plugin(plugin) => (None, Some(plugin)),
        };
        let handoff = ThreadHandoff {
            pending_title: self.pending_title.clone(),
            id: self.id.clone(),
            session,
            plugin,
            running_for_ms: self
                .is_running()
                .then(|| self.turn_started.map_or(0, |t| t.elapsed().as_millis() as u64)),
            process_cost: self.process_cost,
            process_resumed: self.process_resumed,
            stderr_tail: self.stderr_tail.iter().cloned().collect(),
            current_message: self.current_message.clone(),
            block_items: self.block_items.iter().map(|(k, v)| (*k, *v)).collect(),
            streamed: self.streamed.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            partial_inputs: self
                .items
                .iter()
                .enumerate()
                .filter_map(|(ix, item)| match &item.kind {
                    ItemKind::Tool(tool) if !tool.partial_input.is_empty() => {
                        Some((ix, tool.partial_input.clone()))
                    }
                    _ => None,
                })
                .collect(),
            resolved_model: self.resolved_model.clone(),
            restart_after_turn: self.restart_after_turn,
            process_login: self.process_login.clone(),
            login_pinned: true,
            mode_before_plan: self.mode_before_plan,
            written: self.written.iter().map(|w| w.id).collect(),
            written_text: self.written.iter().map(|w| w.text.clone()).collect(),
            request_started: self.request_started,
            scheduled: self.scheduled.clone(),
            open_message: self.open_message.clone(),
            turn_usage: self.turn_usage.clone(),
            active_turn: self.active_turn.clone(),
            recap_in_flight: self.recap_in_flight,
        };
        Some(handoff)
    }

    /// Take over the process and mid-turn state an earlier build handed over.
    /// `self` must come from [`Thread::from_snapshot_as_is`].
    pub fn adopt(&mut self, handoff: ThreadHandoff, cx: &mut Context<Self>) {
        let handed = match (handoff.session, handoff.plugin) {
            (Some(session), _) => Handoff::Claude(session),
            (None, Some(plugin)) => Handoff::Plugin(plugin),
            (None, None) => {
                log!("[thread {}] the handoff had no session to take over", self.id);
                return;
            }
        };
        self.set_provider(Some(match &handed {
            Handoff::Claude(_) => agent::CLAUDE.to_owned(),
            Handoff::Plugin(p) => p.plugin.clone(),
        }));
        self.bind();
        let is_plugin_handoff = matches!(handed, Handoff::Plugin(_));
        let (session, events) = AgentSession::adopt(handed);
        self.session_reconciling = is_plugin_handoff;
        self.process_cost = handoff.process_cost;
        self.process_resumed = handoff.process_resumed;
        self.stderr_tail = handoff.stderr_tail.into();
        self.current_message = handoff.current_message;
        self.open_message = handoff.open_message;
        self.pending_title = handoff.pending_title;
        self.turn_usage = handoff.turn_usage;
        self.active_turn = handoff.active_turn;
        self.recap_in_flight = handoff.recap_in_flight;
        self.block_items = handoff.block_items.into_iter().collect();
        self.streamed = handoff.streamed.into_iter().collect();
        drop_missing_items(self.items.len(), &mut self.block_items, &mut self.streamed);
        for (ix, partial) in handoff.partial_inputs {
            if let Some(Item { kind: ItemKind::Tool(tool), .. }) = self.items.get_mut(ix) {
                tool.partial_input = partial;
            }
        }
        self.resolved_model = handoff.resolved_model;
        self.restart_after_turn = handoff.restart_after_turn;
        self.mode_before_plan = handoff.mode_before_plan;
        self.written = adopt_written(handoff.written, handoff.written_text);
        self.request_started = handoff.request_started;
        self.listen(session, events, cx);
        self.process_login = if handoff.login_pinned || handoff.process_login.is_some() {
            handoff.process_login
        } else if self.account_move.is_some() || self.move_when_loaded {
            // Mid-move, the process may be the destination's, started
            // before the thread names it: whose login it runs can't be
            // told, so it's stale.
            log!(
                "[thread {}] its process came from a build before logins, mid-move: stale",
                self.id
            );
            None
        } else {
            // From a build before logins: worked out once, here, and pinned.
            let provider = self.provider.clone().unwrap_or_default();
            let account = self.account.as_deref().unwrap_or(agent::accounts::MAIN);
            let login = agent::accounts::legacy_login(
                &provider,
                account,
                self.session_dir.as_deref(),
                handoff.restart_after_turn,
            );
            log!(
                "[thread {}] its process came from a build before logins: {}",
                self.id,
                if login.is_some() { "pinned to its account's login" } else { "stale" }
            );
            login
        };
        self.scheduled = handoff.scheduled;
        if let Some(ms) = handoff.running_for_ms {
            self.set_running(true, cx);
            self.turn_started = Instant::now().checked_sub(Duration::from_millis(ms));
        }
    }

    /// `/compact` finished: note the sizes on the message that asked for it
    /// (`hal.compact.pre-tokens`, `hal.compact.post-tokens`).
    fn compacted(&mut self, pre_tokens: Option<u64>, post_tokens: Option<u64>) {
        let Some(ix) = self.items.iter().rposition(|i| matches!(i.kind, ItemKind::User { .. }))
        else {
            return;
        };
        let ItemKind::User { text, meta, .. } = &mut self.items[ix].kind else {
            return;
        };
        if !is_compact_command(text) {
            return;
        }
        for (key, tokens) in
            [("hal.compact.pre-tokens", pre_tokens), ("hal.compact.post-tokens", post_tokens)]
        {
            if let Some(tokens) = tokens {
                meta.insert(key.to_owned(), tokens.to_string());
            }
        }
        self.mark_dirty(ix);
    }

    /// A request used the prompt cache, refreshing its lifetime. Anything
    /// written with the 5-minute lifetime expires first, so that's the one
    /// that counts; a request that only read keeps the lifetime we knew.
    fn cache_used(&mut self, cache: protocol::CacheUsage) {
        let ttl_secs = if cache.written_5m > 0 {
            300
        } else if cache.written_1h > 0 {
            3600
        } else {
            self.cache.map_or(300, |c| c.ttl_secs)
        };
        let refreshed_at = self.request_started.unwrap_or_else(store::now_unix);
        let next = CacheState { refreshed_at, ttl_secs };
        if self.cache != Some(next) {
            self.cache = Some(next);
            self.persist_dirty = true;
        }
    }

    /// Ask the CLI for a fresh context breakdown (coalesced: at most one
    /// request outstanding, plus one follow-up if asked again meanwhile).
    fn refresh_context(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        if self.context_poll.unsupported {
            return;
        }
        // A response can go missing (e.g. the process restarted); don't wait forever.
        if self.context_poll.in_flight.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
            self.context_poll.stale = true;
            return;
        }
        if session.send(AgentCommand::ContextUsage).is_ok() {
            self.context_poll.in_flight = Some(Instant::now());
        }
    }

    fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if running {
            self.status = ThreadStatus::Running;
            self.turn_started = Some(Instant::now());
            // Tick once a second so the elapsed-time indicator stays live.
            self._ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else {
            self.status = ThreadStatus::Idle;
            self.turn_started = None;
            self._ticker = None;
        }
        cx.emit(ThreadEvent::MetadataChanged);
    }

    fn handle_event(&mut self, generation: u64, event: AgentEvent, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        // What it writes to stderr isn't work (an MCP server's logging, say).
        // It comes apart from the rest, so it can land between a message and
        // its checkpoint.
        let took_in_message = if matches!(event, AgentEvent::Stderr { .. }) {
            self.took_in_message
        } else {
            self.active_at = store::now_unix();
            std::mem::take(&mut self.took_in_message)
        };
        match event {
            AgentEvent::Initialized { commands, .. } => {
                if let Some(id) = &self.provider {
                    project::set_commands(&self.cwd, id, self.account.as_deref(), commands, cx);
                }
                self.refresh_context();
            }
            AgentEvent::Compacted { trigger, pre_tokens, post_tokens } => {
                self.compactions = self.compactions.saturating_add(1);
                self.persist_dirty = true;
                // One the CLI did on its own, near the context limit, has no
                // message of ours to go with.
                if trigger.as_deref() != Some("auto") {
                    // The CLI doesn't echo a `/compact` as written: one steered
                    // in joins the transcript now.
                    if let Some(taken) = take_compact(&mut self.written) {
                        self.turn_took_input = true;
                        if let Some(id) = taken.id {
                            self.deliver(id);
                        }
                    }
                    self.compacted(pre_tokens, post_tokens);
                }
                cx.notify();
            }
            AgentEvent::SessionInfo { session_id, cwd, model, permission_mode, skills } => {
                // A move's destination process proves it resumed this very
                // session (the move commits), or it's let go. A fork's new
                // session waits for the move to commit; the rest goes in.
                let reported = self.move_session_reported(&session_id, cx);
                if reported == account_move::Reported::Refused {
                    return;
                }
                // An empty list here means "no change"; `Skills` gives the
                // whole list, even an empty one.
                if !skills.is_empty() {
                    self.session_skills = Some(skills.clone());
                }
                // A provider that imports skills reports its sessions' to
                // them only: the folder's catalog is its probes', given the
                // newest skills.
                if let Some(id) = &self.provider
                    && !agent::plugins::imports_skills(id)
                {
                    project::set_skills(&self.cwd, id, self.account.as_deref(), skills, cx);
                }
                if let Some(cwd) = cwd {
                    self.set_work_dir(PathBuf::from(cwd), cx);
                }
                if reported == account_move::Reported::Take {
                    self.take_session_id(session_id);
                }
                let mut meta_changed = false;
                if self.resolved_model != model {
                    self.resolved_model.clone_from(&model);
                    meta_changed = true;
                }
                if let Some(model) = model.filter(|m| !m.is_empty())
                    && let Some(turn) = self.active_turn_mut()
                {
                    turn.resolved_model = Some(model);
                    self.persist_dirty = true;
                }
                // The agent is the source of truth (e.g. it leaves plan mode itself).
                if let Some(mode) = permission_mode
                    && mode != self.mode
                {
                    self.mode = mode;
                    meta_changed = true;
                }
                if meta_changed {
                    cx.emit(ThreadEvent::MetadataChanged);
                }
            }
            AgentEvent::MessageStart { message_id } => {
                self.ensure_active_turn();
                self.open_message = OpenMessage::new(&message_id, self.next_item_id);
                self.current_message = message_id;
                self.block_items.clear();
                self.request_started = Some(store::now_unix());
                // Claude replying while we thought it was idle: the CLI started
                // a turn on its own, for a steered message it read after the
                // last one ended (processes that echo say so earlier).
                if !self.is_running() {
                    self.set_running(true, cx);
                }
            }
            AgentEvent::UserEcho { text } => {
                self.took_in_message = true;
                self.user_echo(&text, cx);
            }
            AgentEvent::Checkpoint { id, user } => {
                // A user-side line that isn't a message we have an item for
                // (tools' results, one the CLI made itself) names nothing.
                let names = !user || took_in_message;
                // A user-side line that isn't an echo: one the CLI made (a
                // task notification, a wakeup) or a tool's result.
                if user && !took_in_message {
                    self.turn_took_input = true;
                }
                if let Some(session) = self.session_id.clone() {
                    if names {
                        self.name_message(&session, &id, user);
                    }
                    self.checkpoint = Some(ResumePoint::At { session, at: id });
                    self.persist_dirty = true;
                }
            }
            AgentEvent::PeerMessage(peer) => {
                self.took_in_message = true;
                self.peer_message(&peer, cx);
            }
            AgentEvent::BlockStart { index, kind } => self.block_start(index, kind),
            AgentEvent::BlockDelta { index, delta } => self.block_delta(index, delta),
            AgentEvent::BlockStop { index } => self.block_stop(index),
            AgentEvent::Assistant { message_id, parent_tool_use_id, blocks, cache } => {
                match parent_tool_use_id {
                    Some(parent) => self.subagent_activity(&parent, &blocks),
                    None => {
                        // Not streamed: its items start here.
                        if self.open_message.id != message_id {
                            self.open_message = OpenMessage::new(&message_id, self.next_item_id);
                        }
                        if let Some(cache) = cache.filter(protocol::CacheUsage::used) {
                            self.cache_used(cache);
                        }
                        self.assistant_message(&message_id, blocks);
                        // Keep the meter moving during long turns, without
                        // asking after every single message.
                        if self
                            .context_poll
                            .last_update
                            .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
                        {
                            self.refresh_context();
                        }
                    }
                }
            }
            AgentEvent::ToolResults { parent_tool_use_id: None, results } => {
                for result in results {
                    if let Some(ix) = self.find_tool(&result.tool_use_id)
                        && let ItemKind::Tool(tool) = &mut self.items[ix].kind
                    {
                        if self.tasks.tool_result(&result.tool_use_id, &result.content) {
                            self.persist_dirty = true;
                        }
                        self.scheduled.tool_done(
                            &tool.name,
                            &tool.input,
                            result.is_error,
                            store::now_unix(),
                        );
                        tool.output =
                            Some(ToolOutput { content: result.content, is_error: result.is_error });
                        self.mark_dirty(ix);
                    }
                }
                self.refresh_location(cx);
                // A process that doesn't echo what it reads (started before
                // `--replay-user-messages`): it folds steered messages in with
                // the next tool results, so they're read now.
                if !self.echoes() {
                    for id in std::mem::take(&mut self.written).into_iter().filter_map(|w| w.id) {
                        self.deliver(id);
                    }
                    self.persist_dirty = true;
                }
            }
            AgentEvent::ToolResults { parent_tool_use_id: Some(parent), results } => {
                self.subagent_results(&parent, results)
            }
            AgentEvent::PermissionRequest(request) => {
                self.permission_request(request);
                cx.emit(ThreadEvent::MetadataChanged);
            }
            AgentEvent::PermissionWithdrawn { request_id } => {
                for ix in 0..self.items.len() {
                    if let ItemKind::Tool(tool) = &mut self.items[ix].kind
                        && matches!(&tool.permission, Some(PermissionState::Pending(r)) if r.request_id == request_id)
                    {
                        tool.permission = Some(PermissionState::Denied);
                        self.mark_dirty(ix);
                    }
                }
            }
            AgentEvent::ContextUsageUnsupported => {
                // Go without the meter.
                self.context_poll.in_flight = None;
                self.context_poll.unsupported = true;
            }
            AgentEvent::CommandFailed { command, error } => {
                let agent = agent::plugins::name(self.provider.as_deref());
                self.notice(format!("{agent} rejected `{command}`: {error}"), true);
            }
            AgentEvent::DeliveryFailed { command: _, error, origin } => {
                let agent = agent::plugins::name(self.provider.as_deref());
                // Its provider is saving its accounts: nothing ran. The
                // message waits, quietly, and goes once they're settled.
                let quiet = error.ends_with(agent::accounts::SAVING);
                match origin {
                    protocol::DeliveryOrigin::TurnStart { turn_id, written_count } => {
                        // The write failed, so the agent never read it: it
                        // goes back to the queue (proven unread).
                        let mut back = false;
                        if self.active_turn.as_deref() == Some(turn_id.as_str()) {
                            self.let_go_session(cx);
                            self.session_reconciling = false;
                            self._events = None;
                            self.recap_in_flight = false;
                            self.batch_tail = None;
                            let ids: HashSet<u64> = self
                                .in_flight
                                .iter()
                                .filter(|f| f.turn == turn_id)
                                .map(|f| f.message.id)
                                .collect();
                            self.written.retain(|w| w.id.is_none_or(|id| !ids.contains(&id)));
                            // Written without an id (handed over by an older
                            // build): the newest of those.
                            let mut unnamed = written_count.saturating_sub(ids.len());
                            for ix in (0..self.written.len()).rev() {
                                if unnamed == 0 {
                                    break;
                                }
                                if self.written[ix].id.is_none() {
                                    self.written.remove(ix);
                                    unnamed -= 1;
                                }
                            }
                            self.finish_streaming();
                            self.finish_active_turn(None, store::now_unix_ms(), TurnStatus::Error);
                            self.tokens.turn_ended();
                            self.tokens_touched();
                            self.resolve_pending_permissions(false);
                            back = self.withdraw_in_flight(Some(&turn_id), false);
                            // The session is dropped: steers written since
                            // may have been read.
                            if self.hold_unacknowledged() {
                                self.notice_unconfirmed();
                            }
                            self.set_running(false, cx);
                            cx.emit(ThreadEvent::MetadataChanged);
                        }
                        if quiet && back {
                            self.wait_for_accounts(cx);
                            return;
                        }
                        let text = if back {
                            format!(
                                "Couldn't deliver your message to {agent} ({error}). It wasn't \
                                 read, so it's back in the queue: send it from there."
                            )
                        } else {
                            format!("Couldn't deliver your message to {agent}: {error}")
                        };
                        self.notice(text, true);
                    }
                    protocol::DeliveryOrigin::Steer { outgoing_id } => {
                        if let Some(ix) =
                            self.written.iter().position(|w| w.id == Some(outgoing_id))
                        {
                            self.written.remove(ix);
                        }
                        let mut requeued = false;
                        if let Some(outgoing) = self
                            .outbox
                            .iter_mut()
                            .find(|o| o.id == outgoing_id && o.state == OutgoingState::Steering)
                        {
                            outgoing.state = OutgoingState::Queued;
                            self.persist_dirty = true;
                            requeued = true;
                            cx.emit(ThreadEvent::MetadataChanged);
                        }
                        if quiet && requeued {
                            // After this turn, or once the accounts settle.
                            if !self.is_running() {
                                self.wait_for_accounts(cx);
                            }
                        } else if self.is_running() && requeued {
                            self.notice(
                                format!(
                                    "Couldn't deliver your message to {agent} ({error}); it's queued for after this turn."
                                ),
                                true,
                            );
                        } else {
                            self.notice(
                                format!("Couldn't deliver your message to {agent}: {error}"),
                                true,
                            );
                            if requeued && !self.is_running() {
                                let batch = self.take_queued_batch();
                                self.dispatch_all(batch, Place::First, Foreground::Keep, cx);
                            }
                        }
                    }
                }
            }
            AgentEvent::ContextUsage(usage) => {
                self.context_poll.in_flight = None;
                self.context_poll.last_update = Some(Instant::now());
                if self.context.as_ref() != Some(&usage) {
                    self.context = Some(usage);
                    self.persist_dirty = true;
                }
                if std::mem::take(&mut self.context_poll.stale) {
                    self.refresh_context();
                }
            }
            AgentEvent::Usage(usage) => self.request_usage(&usage),
            AgentEvent::TurnUsage { models } => {
                self.ensure_active_turn();
                if let Some(turn) = self.active_turn_mut()
                    && turn.resolved_model.is_none()
                    && let Some(model) =
                        models.first().map(|m| m.model.clone()).filter(|m| !m.is_empty())
                {
                    turn.resolved_model = Some(model);
                    self.persist_dirty = true;
                }
                self.turn_usage = Some(models);
            }
            AgentEvent::Result(result) => {
                self.acknowledge_in_flight();
                // The turn that carried the recap ended with nothing from
                // the agent (see `recap_in_flight`): it goes again.
                self.recap_in_flight = false;
                if let Some(PendingTitle { model, excerpt, placeholder }) =
                    self.pending_title.take()
                    && self.title.as_deref() == placeholder.as_deref()
                    && self.provider.as_ref() == Some(&model.provider)
                    && agent::plugins::available(&model.provider, cx)
                    && let Some(source) = self
                        .session
                        .as_ref()
                        .and_then(AgentSession::plugin_id_for_request)
                        .map(str::to_owned)
                {
                    self.request_title(model, excerpt, Some(source), cx);
                }
                self.finish_streaming();
                let result_failed = result.is_error;
                let result_subtype = result.subtype.clone();
                let turn_cost = self.turn_cost(result.cost_usd);
                if result.is_error
                    && let Some(text) = result.result.clone().filter(|t| !t.is_empty())
                {
                    self.notice(text, true);
                }
                self.last_turn_quiet = std::mem::take(&mut self.quiet_turn);
                if !self.last_turn_quiet {
                    self.updated_at = store::now_unix();
                }
                self.refresh_location(cx);
                let turn_id = self.ensure_active_turn();
                let end = self.push(ItemKind::TurnEnd { result, turn_cost });
                let end_item_id = self.items[end].id;
                let now_ms = store::now_unix_ms();
                // Whatever is still waiting for its message's id won't get it.
                self.unnamed_from = self.next_item_id;
                self.record_git(end_item_id, cx);
                if let Some(models) = self.turn_usage.take() {
                    self.tokens.turn(models, end_item_id, now_ms, Some(turn_id));
                    if let Some(turn) = self.active_turn_mut() {
                        turn.turn_usage_reported = true;
                    }
                }
                let turn_status = if self.active_turn_mut().is_some_and(|t| t.interrupted) {
                    TurnStatus::Interrupted
                } else {
                    TurnStatus::from_turn_end(result_failed, &result_subtype)
                };
                self.finish_active_turn(Some(end_item_id), now_ms, turn_status);
                self.tokens.turn_ended();
                self.tokens_touched();
                self.resolve_pending_permissions(false);
                let succeeded = !result_failed;
                self.set_running(false, cx);
                // Without echoes, take steered messages as read during the turn.
                if !self.echoes() {
                    for id in std::mem::take(&mut self.written).into_iter().filter_map(|w| w.id) {
                        self.deliver(id);
                    }
                } else {
                    let mut taken = take_overdue(&mut self.written);
                    let took_command =
                        taken.iter().any(|w| w.text.as_deref().is_some_and(is_lone_command));
                    if !std::mem::take(&mut self.turn_took_input) && !took_command {
                        taken.extend(take_command(&mut self.written));
                    }
                    for id in taken.into_iter().filter_map(|w| w.id) {
                        self.deliver(id);
                    }
                }
                // Also a process left stale during the turn: it takes no
                // message after it.
                if self.restart_after_turn || self.stale_process() {
                    self.end_process(cx);
                } else {
                    self.refresh_context();
                }
                // Next in the queue, unless the turn failed (or was stopped), or
                // a steered message is about to start a turn of its own.
                let steering = self.outbox.iter().any(|o| o.state == OutgoingState::Steering);
                if succeeded && !steering {
                    let batch = self.take_queued_batch();
                    self.dispatch_all(batch, Place::First, Foreground::Keep, cx);
                }
                // A move waiting for this turn to end goes on.
                self.move_retiring_went_on(cx);
            }
            AgentEvent::Task(event) => {
                let running = (
                    self.tasks.running_background_agents(),
                    self.tasks.running_background_commands(),
                );
                if self.tasks.apply(event) {
                    self.resolve_task_calls();
                    self.persist_dirty = true;
                    // The sidebar marks threads with work still running.
                    if running
                        != (
                            self.tasks.running_background_agents(),
                            self.tasks.running_background_commands(),
                        )
                    {
                        cx.emit(ThreadEvent::MetadataChanged);
                    }
                }
            }
            AgentEvent::Stderr { line } => {
                if self.stderr_tail.len() >= 20 {
                    self.stderr_tail.pop_front();
                }
                self.stderr_tail.push_back(line);
            }
            // Only the probe asks for these (`project::ensure`).
            // The session keeps it (see `AgentSession::pid`).
            AgentEvent::Skills { names } => self.session_skills = Some(names),
            AgentEvent::ProcessStarted { .. } => {}
            AgentEvent::Exited { code } => {
                self.let_go_session(cx);
                self.session_reconciling = false;
                self.recap_in_flight = false;
                self.session_skills = None;
                self.turn_took_input = false;
                self.turn_usage = None;
                self._events = None;
                self.scheduled = Scheduled::default();
                if let Some(turn) = self.active_turn_mut() {
                    // Pending TurnUsage was dropped before Result, so nothing was saved.
                    turn.turn_usage_reported = false;
                }
                if self.active_turn.is_some() {
                    self.finish_active_turn(None, store::now_unix_ms(), TurnStatus::Interrupted);
                    self.tokens_touched();
                }
                if self.tasks.session_ended() {
                    self.persist_dirty = true;
                    cx.emit(ThreadEvent::MetadataChanged);
                }
                let held = self.hold_unacknowledged();
                self.finish_streaming();
                self.resolve_pending_permissions(false);
                let was_running = self.is_running();
                if was_running || code.is_some_and(|c| c != 0) {
                    let mut text = format!(
                        "{} exited unexpectedly{}.",
                        agent::plugins::name(self.provider.as_deref()),
                        code.map(|c| format!(" (code {c})")).unwrap_or_default()
                    );
                    if !self.stderr_tail.is_empty() {
                        text.push_str("\n\n");
                        text.push_str(&Vec::from(self.stderr_tail.clone()).join("\n"));
                    }
                    if self.session_id.is_some() {
                        text.push_str("\n\nSending another message will resume the session.");
                    }
                    self.notice(text, true);
                }
                if held {
                    self.notice_unconfirmed();
                    cx.emit(ThreadEvent::MetadataChanged);
                }
                if was_running {
                    self.set_running(false, cx);
                }
                // A move waiting for this process goes on.
                self.move_retiring_went_on(cx);
            }
        }
    }

    fn block_start(&mut self, index: usize, kind: BlockKind) {
        self.ensure_active_turn();
        let msg = self.current_message.clone();
        let ix = match kind {
            BlockKind::Text => {
                let ix = self.push(ItemKind::Assistant { text: String::new(), streaming: true });
                self.streamed.entry(msg).or_default().push((StreamedKind::Text, ix, false));
                ix
            }
            BlockKind::Thinking => {
                let ix = self.push(ItemKind::Thinking {
                    text: String::new(),
                    streaming: true,
                    expanded: false,
                });
                self.streamed.entry(msg).or_default().push((StreamedKind::Thinking, ix, false));
                ix
            }
            BlockKind::ToolUse { id, name } => {
                self.note_first_response();
                match self.find_tool(&id) {
                    Some(ix) => ix,
                    None => {
                        self.push(ItemKind::Tool(Box::new(ToolCall::new(id, name, Value::Null))))
                    }
                }
            }
            BlockKind::Other => return,
        };
        self.block_items.insert(index, ix);
    }

    fn block_delta(&mut self, index: usize, delta: Delta) {
        let Some(&ix) = self.block_items.get(&index) else {
            return;
        };
        let Some(item) = self.items.get_mut(ix) else {
            return;
        };
        let visible = match (&mut item.kind, delta) {
            (ItemKind::Assistant { text, .. }, Delta::Text(chunk))
            | (ItemKind::Thinking { text, .. }, Delta::Thinking(chunk)) => {
                let non_empty = !chunk.is_empty();
                text.push_str(&chunk);
                non_empty
            }
            (ItemKind::Tool(tool), Delta::InputJson(chunk)) => {
                tool.partial_input.push_str(&chunk);
                false
            }
            _ => return,
        };
        if visible {
            self.note_first_response();
        }
        self.mark_dirty(ix);
    }

    fn block_stop(&mut self, index: usize) {
        let Some(ix) = self.block_items.remove(&index) else {
            return;
        };
        let Some(item) = self.items.get_mut(ix) else {
            return;
        };
        match &mut item.kind {
            ItemKind::Assistant { streaming, .. } | ItemKind::Thinking { streaming, .. } => {
                *streaming = false
            }
            ItemKind::Tool(tool) => {
                if tool.input.is_null()
                    && let Ok(input) = serde_json::from_str(&tool.partial_input)
                {
                    tool.input = input;
                }
            }
            _ => {}
        }
        self.mark_dirty(ix);
    }

    /// What the turn that just ended cost, added to the thread's total.
    /// `total` is the agent's running total, from its result. The turn's
    /// own figures win when the agent gave them ([`AgentEvent::TurnUsage`]):
    /// Claude Code starts a resumed session's total from what the session
    /// cost before, so the first turn of each process would otherwise be
    /// charged the whole session again.
    fn turn_cost(&mut self, total: Option<f64>) -> Option<f64> {
        let billed = self
            .turn_usage
            .as_ref()
            .filter(|models| !models.is_empty())
            .and_then(|models| models.iter().map(|m| m.cost_usd).sum::<Option<f64>>());
        let since =
            total.map(|total| (total - std::mem::replace(&mut self.process_cost, total)).max(0.));
        // A resumed session's first total has its earlier cost in it.
        let since = since.filter(|_| !std::mem::take(&mut self.process_resumed));
        let turn = billed.or(since)?;
        self.total_cost += turn;
        Some(turn)
    }

    /// Record what a request used. Figures without a message id are for
    /// the main agent's message streaming now.
    fn request_usage(&mut self, usage: &protocol::RequestUsage) {
        let own = usage.parent_tool_use_id.is_none();
        // The latest message, streamed or not (a build before
        // `open_message` handed over only the streamed one).
        let latest = match self.open_message.id.as_str() {
            "" => self.current_message.as_str(),
            id => id,
        };
        let message_id = match usage.message_id.as_str() {
            "" if own => latest.to_owned(),
            id => id.to_owned(),
        };
        // Its first reply item (a user message or notice may come between).
        let open = own && self.open_message.id == message_id;
        let item = open
            .then(|| {
                let from = self.open_message.first_item;
                self.items
                    .iter()
                    .rev()
                    .take_while(|item| item.id >= from)
                    .filter(|item| {
                        matches!(
                            item.kind,
                            ItemKind::Assistant { .. }
                                | ItemKind::Thinking { .. }
                                | ItemKind::Tool(_)
                        )
                    })
                    .last()
                    .map(|item| item.id)
            })
            .flatten();
        let hint = self.open_message.request.filter(|_| open);
        let turn_id = if let Some(parent) = usage.parent_tool_use_id.as_deref() {
            self.find_tool(parent)
                .and_then(|ix| self.items[ix].turn_id.clone())
                .or_else(|| self.active_turn.clone())
        } else {
            Some(self.ensure_active_turn())
        };
        if own
            && let Some(model) = usage.model.as_deref().filter(|m| !m.is_empty())
            && let Some(turn) = self.active_turn_mut()
            && turn.resolved_model.is_none()
        {
            turn.resolved_model = Some(model.to_owned());
            self.persist_dirty = true;
        }
        let (ix, changed) = self.tokens.request(
            usage,
            &message_id,
            hint,
            item,
            turn_id.as_deref(),
            store::now_unix_ms(),
        );
        if open {
            self.open_message.request = Some(ix);
        }
        if changed {
            self.tokens_touched();
        }
    }

    /// Its token log changed: save it, give it a new revision and tell
    /// plugins.
    fn tokens_touched(&mut self) {
        self.tokens_changed = true;
        self.tokens_revision = crate::tokens::next_revision();
        self.persist_dirty = true;
    }

    /// Whether its token usage changed since the last call.
    pub fn take_tokens_changed(&mut self) -> bool {
        std::mem::take(&mut self.tokens_changed)
    }

    /// Reconcile a complete assistant message with what was streamed.
    fn assistant_message(&mut self, message_id: &str, blocks: Vec<ContentBlock>) {
        self.ensure_active_turn();
        let has_visible = blocks.iter().any(|b| match b {
            ContentBlock::ToolUse { .. } => true,
            ContentBlock::Text { text } | ContentBlock::Thinking { text } => {
                !text.trim().is_empty()
            }
        });
        if has_visible {
            self.note_first_response();
        }
        for block in blocks {
            match block {
                ContentBlock::ToolUse { id, name, input } => match self.find_tool(&id) {
                    Some(ix) => {
                        if let ItemKind::Tool(tool) = &mut self.items[ix].kind {
                            tool.input = input;
                        }
                        self.mark_dirty(ix);
                    }
                    None => {
                        self.push(ItemKind::Tool(Box::new(ToolCall::new(id, name, input))));
                    }
                },
                ContentBlock::Text { text } => {
                    self.reconcile_streamed(message_id, StreamedKind::Text, text)
                }
                ContentBlock::Thinking { text } => {
                    self.reconcile_streamed(message_id, StreamedKind::Thinking, text)
                }
            }
        }
    }

    fn reconcile_streamed(&mut self, message_id: &str, kind: StreamedKind, text: String) {
        let entries = self.streamed.entry(message_id.to_owned()).or_default();
        // Already reconciled (the CLI may repeat earlier blocks)?
        let duplicate = entries.iter().any(|&(k, ix, done)| {
            done && k == kind
                && self.items.get(ix).is_some_and(|item| matches!(&item.kind,
                    ItemKind::Assistant { text: t, .. } | ItemKind::Thinking { text: t, .. } if *t == text))
        });
        if duplicate {
            return;
        }
        let len = self.items.len();
        let slot = entries.iter_mut().find(|(k, ix, done)| *k == kind && !*done && *ix < len).map(
            |entry| {
                entry.2 = true;
                entry.1
            },
        );
        match slot {
            Some(ix) => {
                match &mut self.items[ix].kind {
                    ItemKind::Assistant { text: t, streaming, .. }
                    | ItemKind::Thinking { text: t, streaming, .. } => {
                        // Thinking may arrive redacted in the final message; keep the stream.
                        if !text.is_empty() {
                            *t = text;
                        }
                        *streaming = false;
                    }
                    _ => {}
                }
                self.mark_dirty(ix);
            }
            None if text.trim().is_empty() => {}
            None => {
                let item = match kind {
                    StreamedKind::Text => ItemKind::Assistant { text, streaming: false },
                    StreamedKind::Thinking => {
                        ItemKind::Thinking { text, streaming: false, expanded: false }
                    }
                };
                let ix = self.push(item);
                self.streamed.entry(message_id.to_owned()).or_default().push((kind, ix, true));
            }
        }
    }

    fn subagent_activity(&mut self, parent: &str, blocks: &[ContentBlock]) {
        let Some(ix) = self.find_tool(parent) else {
            return;
        };
        let cwd = self.cwd.clone();
        let ItemKind::Tool(tool) = &mut self.items[ix].kind else {
            return;
        };
        for block in blocks {
            match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => {
                    tool.subagent.push(SubStep::Text(text.clone()))
                }
                ContentBlock::ToolUse { id, name, input } => {
                    if tool
                        .subagent
                        .iter()
                        .any(|s| matches!(s, SubStep::Tool { id: existing, .. } if existing == id))
                    {
                        continue;
                    }
                    tool.subagent.push(SubStep::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        summary: crate::ui::tool_summary(name, input, &cwd),
                        status: SubStatus::Running,
                    });
                }
                _ => {}
            }
        }
        self.mark_dirty(ix);
    }

    fn subagent_results(&mut self, parent: &str, results: Vec<protocol::ToolResult>) {
        let Some(ix) = self.find_tool(parent) else {
            return;
        };
        let ItemKind::Tool(tool) = &mut self.items[ix].kind else {
            return;
        };
        for result in results {
            for step in &mut tool.subagent {
                if let SubStep::Tool { id, status, .. } = step
                    && *id == result.tool_use_id
                {
                    *status = if result.is_error { SubStatus::Failed } else { SubStatus::Done };
                }
            }
        }
        self.mark_dirty(ix);
    }

    fn permission_request(&mut self, request: PermissionRequest) {
        self.ensure_active_turn();
        self.note_first_response();
        let ix =
            request.tool_use_id.as_deref().and_then(|id| self.find_tool(id)).unwrap_or_else(|| {
                let id = request.tool_use_id.clone().unwrap_or_default();
                self.push(ItemKind::Tool(Box::new(ToolCall::new(
                    id,
                    request.tool_name.clone(),
                    request.input.clone(),
                ))))
            });
        if let ItemKind::Tool(tool) = &mut self.items[ix].kind {
            if tool.input.is_null() {
                tool.input = request.input.clone();
            }
            tool.permission = Some(PermissionState::Pending(request));
        }
        self.mark_dirty(ix);
    }

    fn resolve_pending_permissions(&mut self, allowed: bool) {
        for ix in 0..self.items.len() {
            if let ItemKind::Tool(tool) = &mut self.items[ix].kind
                && matches!(tool.permission, Some(PermissionState::Pending(_)))
            {
                tool.permission =
                    Some(if allowed { PermissionState::Allowed } else { PermissionState::Denied });
                self.mark_dirty(ix);
            }
        }
    }

    fn finish_streaming(&mut self) {
        for (_, ix) in std::mem::take(&mut self.block_items) {
            if let Some(Item {
                kind: ItemKind::Assistant { streaming, .. } | ItemKind::Thinking { streaming, .. },
                ..
            }) = self.items.get_mut(ix)
            {
                *streaming = false;
                self.mark_dirty(ix);
            }
        }
        self.streamed.clear();
    }

    /// Index of the item with this id (ids ascend with position).
    pub fn item_index(&self, id: u64) -> Option<usize> {
        self.history().ok()?.binary_search_by_key(&id, |item| item.id).ok()
    }

    pub fn item(&self, id: u64) -> Option<&Item> {
        match self.history() {
            Ok(items) => Some(&items[items.binary_search_by_key(&id, |item| item.id).ok()?]),
            Err(err) => {
                log!("[store] {err}");
                None
            }
        }
    }

    pub fn find_tool(&self, id: &str) -> Option<usize> {
        find_tool_in(&self.items, id)
    }

    /// Note each task's tool call (item and tool name), the first time it
    /// can be found, so the task list never has to search the transcript.
    fn resolve_task_calls(&mut self) {
        let items = &self.items;
        for task in self.tasks.unresolved() {
            let Some(ix) = task.tool_use_id.as_deref().and_then(|id| find_tool_in(items, id))
            else {
                continue;
            };
            if let ItemKind::Tool(tool) = &items[ix].kind {
                task.call = Some((items[ix].id, tool.name.clone()));
            }
        }
    }
}

impl ToolCall {
    fn new(id: String, name: String, input: Value) -> Self {
        ToolCall {
            id,
            name,
            partial_input: String::new(),
            input,
            output: None,
            permission: None,
            subagent: Vec::new(),
            answers: None,
            expanded: false,
        }
    }
}

/// A message written to the agent and not yet echoed back.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Written {
    /// The outbox id of a steered message, or the id of an [`InFlight`]
    /// one; `None` for one a build that didn't keep them handed over.
    id: Option<u64>,
    /// Its text as written; `None` when a build that didn't keep it handed
    /// it over.
    text: Option<String>,
    /// Turns that ended since it was written (see [`take_overdue`]).
    turns_ended: u32,
    /// How many turns may end before it can't still be waiting in the CLI.
    turns_allowed: u32,
}

/// Add a message to [`Thread::written`]. It may wait in the CLI through
/// the turn it was written into, the one it starts, and one for each
/// command written ahead of it (each runs in a turn of its own).
fn push_written(written: &mut VecDeque<Written>, id: Option<u64>, text: Option<String>) {
    let commands = written.iter().filter(|w| w.text.as_deref().is_some_and(is_lone_command));
    let turns_allowed = u32::try_from(commands.count()).unwrap_or(u32::MAX).saturating_add(2);
    written.push_back(Written { id, text, turns_ended: 0, turns_allowed });
}

/// Take the messages `echo` echoes from `written`, oldest first. The CLI
/// echoes each input it reads; prompts it reads at once it merges into
/// one, texts joined with newlines (with one another, or with its own: a
/// task notification), a blank line after a block in places. So it takes
/// the run of consecutive prompts starting earliest whose texts, joined so
/// and blank lines aside, are:
///
/// - the echo itself, or else
/// - in the echo, on whole lines: merged with something else, or the end
///   of a merged input whose start came back on its own (the longest such
///   run from that start).
///
/// Prompts are read in the order written, so the prompts written before
/// that run were read too: their echo came back in a form we didn't know.
/// Those go with it, rather than waiting forever (a steered message
/// waiting blocks the queue). Slash commands are not read in order: the
/// CLI keeps one it knows for the turn's end, and doesn't echo it as
/// written (see [`take_compact`], [`take_command`]). So the ones ahead of
/// the run stay, and the run takes one only where its text matches (a
/// slash line the CLI doesn't know, a path, is read as a prompt; see
/// [`echoed_run`]).
///
/// Failing all that, the oldest message if its text isn't known (handed
/// over by an older build, which matched by position); otherwise nothing:
/// an echo of nothing we wrote.
fn take_echoed(written: &mut VecDeque<Written>, echo: &str) -> Vec<Written> {
    let echo = without_blank_lines(echo);
    let texts: Vec<Option<String>> =
        written.iter().map(|w| w.text.as_deref().map(without_blank_lines)).collect();
    let taken = match (0..texts.len()).find_map(|start| echoed_run(&texts, start, &echo)) {
        Some(run) => {
            let command = |ix: &usize| texts[*ix].as_deref().is_some_and(is_lone_command);
            let ahead = (0..run[0]).filter(|ix| !command(ix));
            ahead.chain(run).collect()
        }
        None if written.front().is_some_and(|w| w.text.is_none()) => vec![0],
        None => Vec::new(),
    };
    // Back to front, so the indices stay put.
    let mut out: Vec<Written> =
        taken.into_iter().rev().filter_map(|ix| written.remove(ix)).collect();
    out.reverse();
    out
}

/// Take the oldest `/compact` written: the CLI just ran it.
fn take_compact(written: &mut VecDeque<Written>) -> Option<Written> {
    let ix = written.iter().position(|w| w.text.as_deref().is_some_and(is_compact_command))?;
    written.remove(ix)
}

/// Take the oldest slash command written: a turn ended that took nothing
/// we wrote, so it was that command's. The CLI runs a command it knows
/// after the turn it was steered into, in a turn of its own, echoing
/// nothing (`/cost`) or only its output (a `/compact` that couldn't run).
/// Any other input in that turn rules it out, so a signal missed errs
/// toward the command waiting longer (see [`take_overdue`]), not toward
/// taking it before it runs.
fn take_command(written: &mut VecDeque<Written>) -> Option<Written> {
    let ix = written.iter().position(|w| w.text.as_deref().is_some_and(is_lone_command))?;
    written.remove(ix)
}

/// A turn ended: take what can't still be waiting in the CLI (see
/// [`push_written`]), its echo missed. Without this, one missed echo would
/// leave its message steering for good, holding the queue behind it.
///
/// It only counts turns' ends, so it can't help a thread with no turns
/// left to run (its queue held behind the message): don't rely on it
/// there. Turns that aren't the message's (a task notification, a wakeup)
/// count too, so on a busy thread it can take one a turn or two early;
/// its echo then matches nothing, at worst opening a turn.
fn take_overdue(written: &mut VecDeque<Written>) -> Vec<Written> {
    let mut taken = Vec::new();
    let mut ix = 0;
    while let Some(w) = written.get_mut(ix) {
        w.turns_ended = w.turns_ended.saturating_add(1);
        if w.turns_ended > w.turns_allowed {
            taken.extend(written.remove(ix));
        } else {
            ix += 1;
        }
    }
    taken
}

/// What the CLI echoes for a slash command it ran: its output, which
/// names nothing we wrote.
fn is_command_output(echo: &str) -> bool {
    let echo = echo.trim_start();
    echo.starts_with("<local-command-stdout>") || echo.starts_with("<local-command-stderr>")
}

/// `text` with blank lines gone (the CLI adds them between inputs it
/// merges) and each line trimmed.
fn without_blank_lines(text: &str) -> String {
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.collect::<Vec<_>>().join("\n")
}

/// The run of messages from `start` that `echo` echoes (see
/// [`take_echoed`]), as the indices it joined: the one that is the echo,
/// else the longest that's in it on whole lines. A slash line after
/// `start` is in it only if the text still matches: one the CLI knows
/// isn't merged with prompts, but one it doesn't (a path: `/tmp/x.log has
/// the error`) is read as words and can be. The run stops at a text that
/// isn't known. `texts` and `echo` are [`without_blank_lines`] already.
fn echoed_run(texts: &[Option<String>], start: usize, echo: &str) -> Option<Vec<usize>> {
    let mut joined = String::new();
    let mut run = Vec::new();
    let mut within = None;
    for (ix, text) in texts.iter().enumerate().skip(start) {
        let Some(text) = text.as_deref() else { break };
        if text.is_empty() {
            // Images alone: no text to join, so in whatever run it's in.
            run.push(ix);
        } else {
            let candidate =
                if joined.is_empty() { text.to_owned() } else { format!("{joined}\n{text}") };
            if !on_whole_lines(echo, &candidate) {
                if ix > start && is_lone_command(text) {
                    continue;
                }
                break;
            }
            joined = candidate;
            run.push(ix);
        }
        if !joined.is_empty() || joined == echo {
            within = Some(run.clone());
        }
    }
    within
}

/// `part` is in `text` as whole lines.
fn on_whole_lines(text: &str, part: &str) -> bool {
    !part.is_empty()
        && text.match_indices(part).any(|(at, _)| {
            let before = text.get(..at).unwrap_or_default();
            let after = text.get(at + part.len()..).unwrap_or_default();
            (before.is_empty() || before.ends_with('\n'))
                && (after.is_empty() || after.starts_with('\n'))
        })
}

/// [`Thread::written`] from a handoff's ids and texts. Texts that don't pair
/// up with the ids (an older build's handoff has none) are unknown.
fn adopt_written(ids: Vec<Option<u64>>, texts: Vec<Option<String>>) -> VecDeque<Written> {
    let known = texts.len() == ids.len();
    let mut texts = texts.into_iter();
    let mut written = VecDeque::new();
    for id in ids {
        push_written(&mut written, id, texts.next().flatten().filter(|_| known));
    }
    written
}

/// Messages sent as one (see [`batch_content`]).
struct Batch {
    /// The one message's content: each message's blocks in turn.
    content: Vec<Value>,
    /// The messages in it, each with its text as written, for matching the
    /// echo.
    sent: Vec<(Message, String)>,
    /// Those that couldn't be (an attachment gone), and why.
    failed: Vec<(Message, String)>,
}

/// One message's content for `messages` sent as one (see
/// `Thread::dispatch_all`). One whose content can't be made is left out,
/// not the rest with it.
fn batch_content(messages: Vec<Message>) -> Batch {
    let mut batch = Batch { content: Vec::new(), sent: Vec::new(), failed: Vec::new() };
    for m in messages {
        let wire = wire_text(&m.text, &m.envelope);
        match message_content(&wire, &m.attachments) {
            Ok(blocks) => {
                batch.content.extend(blocks);
                batch.sent.push((m, wire));
            }
            Err(err) => batch.failed.push((m, err)),
        }
    }
    batch
}

/// A user message's content blocks: images first, then the text (the order
/// the API docs recommend).
fn message_content(text: &str, attachments: &[Attachment]) -> Result<Vec<Value>, String> {
    let mut content = Vec::new();
    for attachment in attachments {
        let data = attachments::base64_contents(attachment).map_err(|err| format!("{err:#}"))?;
        content.push(protocol::image_block(&attachment.media_type, data));
    }
    if !text.is_empty() {
        content.push(protocol::text_block(text));
    }
    Ok(content)
}

/// What keeps a thread from being idle (see [`Thread::busy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    /// A permission card or question waits for the user.
    Waiting,
    /// A turn is running.
    Turn,
    /// This many background tasks are still running.
    Tasks(usize),
    /// A message is queued, or steered and not read yet.
    Outbox,
    /// Git is still making (or naming) the worktree it moves into.
    Worktree,
    /// Its session has a cron job or wakeup still to run, which ending the
    /// process would drop.
    Scheduled,
    /// It's moving to another account.
    AccountMove,
}

impl Busy {
    /// Why [`Thread::can_move_to`] refuses, for the user.
    fn move_refusal(self) -> String {
        let why = match self {
            Busy::Waiting => "a permission request or question is waiting for you".to_owned(),
            Busy::Turn => "a turn is running".to_owned(),
            Busy::Tasks(1) => "a background task is still running".to_owned(),
            Busy::Tasks(n) => format!("{n} background tasks are still running"),
            Busy::Outbox => {
                // Queued after a failed or stopped turn, it waits for the
                // next message: there's nothing to wait for.
                return "A message is queued or on its way to it: send or take back the queued \
                        message first, or wait for it to be read."
                    .to_owned();
            }
            Busy::Worktree => "git is still making its worktree".to_owned(),
            Busy::AccountMove => "it's moving to another account".to_owned(),
            Busy::Scheduled => {
                return "Its session has a cron job or wakeup scheduled, which moving would \
                        cancel: move it once that's run or been cancelled."
                    .to_owned();
            }
        };
        format!("It's busy: {why}. Move it once that's done.")
    }
}

/// What a session that moved is told when it starts (see
/// [`Thread::move_to_folder`]), in its appended system prompt: the folder it
/// began in and the one it works in now. Claude Code and Local models take
/// that on every start. The Codex plugin sends it on `thread/resume` too,
/// but Codex (CLI 0.172.0) doesn't apply new developer instructions to a
/// thread it resumes; it tells its model the new folder itself (its
/// environment context), as Claude Code does.
fn move_note(began_in: &Path, now: &Path) -> String {
    format!(
        "This conversation began in {} and has moved since: you work in {} now. Paths, \
         commands and results earlier in it may refer to the folders it was in before.",
        began_in.display(),
        now.display()
    )
}

/// Where a thread that moved (`moved_from`: see [`Thread::move_to_folder`])
/// works, given `dir`, the folder its transcript ends in: still the old
/// folder means `cwd`, since the session hasn't run since. Anything else is
/// the session's own word, and the move is behind it (`moved_from` clears).
fn settle_moved(moved_from: &mut Option<PathBuf>, cwd: &Path, dir: PathBuf) -> PathBuf {
    match moved_from {
        Some(from) if *from == dir => cwd.to_owned(),
        Some(_) => {
            *moved_from = None;
            dir
        }
        None => dir,
    }
}

/// Reconstruct the expected checkout for a saved Claude-managed worktree.
fn claude_worktree_checkout(main: PathBuf, name: &str) -> git::Checkout {
    git::Checkout {
        root: main.join(".claude/worktrees").join(name),
        branch: Some(format!("worktree-{name}")),
        commit: None,
        main: Some(main),
    }
}

/// How long [`Thread::move_to_titled_worktree`] waits for the title before
/// naming the worktree after the message instead. A completion usually takes a few
/// seconds, the CLI's start included.
const WORKTREE_TITLE_WAIT: Duration = Duration::from_secs(12);

fn make_title(text: &str) -> String {
    let first_line = text.lines().next().unwrap_or("").trim();
    let mut title: String = first_line.chars().take(48).collect();
    if first_line.chars().count() > 48 {
        title.push('…');
    }
    title
}

/// The newest tool call with this id (see [`Thread::find_tool`]).
fn find_tool_in(items: &[Item], id: &str) -> Option<usize> {
    if id.is_empty() {
        return None;
    }
    items.iter().rposition(|item| matches!(&item.kind, ItemKind::Tool(t) if t.id == id))
}

/// Forget handed-over places in the transcript (`block_items`, `streamed`)
/// past its first `len` items. The file the new build loaded can be shorter
/// than the transcript the old one had, when the old one's last save didn't
/// make it; streaming into those places would index past the end.
fn drop_missing_items(
    len: usize,
    block_items: &mut HashMap<usize, usize>,
    streamed: &mut HashMap<String, StreamedItems>,
) {
    block_items.retain(|_, ix| *ix < len);
    for entries in streamed.values_mut() {
        entries.retain(|(_, ix, _)| *ix < len);
    }
    streamed.retain(|_, entries| !entries.is_empty());
}

/// Where a model change on a bound thread goes ([`Thread::authorize`]).
#[derive(Clone, Copy)]
struct Destination<'a> {
    current: Option<&'a str>,
    provider: Option<&'a str>,
    model: Option<&'a str>,
    account: Option<&'a str>,
    /// The same provider, another account.
    moves_account: bool,
}

/// "Claude Code · Work", or the provider alone with no account.
fn account_label(provider: Option<&str>, account: Option<&str>) -> String {
    let name = agent::plugins::name(provider);
    match (provider, account) {
        (Some(provider), Some(account)) => {
            format!("{name} · {}", agent::accounts::name(provider, account))
        }
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain message, as typed.
    fn plain(text: &str) -> Message {
        Message {
            text: text.into(),
            attachments: Vec::new(),
            envelope: Envelope::default(),
            submitted_at_ms: None,
            delivery: None,
            unconfirmed: false,
        }
    }

    fn started_on_claude() -> Thread {
        let mut t = Thread::with_provider(
            "/repo".into(),
            Some("hal.claude:opus".into()),
            None,
            PermissionMode::Auto,
            Some("hal.claude".into()),
        );
        t.session_id = Some("s1".into());
        t.push(ItemKind::User {
            text: "hi".into(),
            attachments: Vec::new(),
            sender: None,
            meta: Default::default(),
        });
        t
    }

    #[test]
    fn another_providers_model_hands_a_started_thread_over() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                t.work_dir = Some("/repo/.hal/worktrees/w".into());
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Confirmed, cx).unwrap();
                assert_eq!(t.provider.as_deref(), Some("hal.codex"));
                assert_eq!(t.model.as_deref(), Some("hal.codex:gpt-5.5"));
                assert_eq!(t.session_id, None);
                assert!(t.handover_pending && !t.has_started());
                assert_eq!(t.cwd, PathBuf::from("/repo/.hal/worktrees/w"));
                assert_eq!(
                    t.past_sessions,
                    [PastSession {
                        provider: "hal.claude".into(),
                        model: Some("hal.claude:opus".into()),
                        effort: None,
                        session: "s1".into(),
                        account: None,
                        session_dir: None,
                    }]
                );
                // It's saved, and loads still waiting to send the recap.
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let loaded = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                assert!(loaded.handover_pending);
                assert_eq!(loaded.past_sessions, t.past_sessions);
            });
        });
    }

    #[test]
    fn a_handover_never_moves_a_chat_into_the_scratch_root() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                let (id, folder) = crate::scratch::new_folder();
                t.cwd = folder.clone();
                t.scratch = Some(id);
                // The session said it went to the root, which no one works in.
                t.work_dir = Some(crate::scratch::root());
                assert_eq!(t.work_dir(), folder);
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Confirmed, cx).unwrap();
                assert!(t.handover_pending);
                assert_eq!(t.cwd, folder);
                assert_eq!(t.work_dir, None);
            });
        });
    }

    #[test]
    fn the_recap_counts_as_had_once_the_new_agent_answers() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Confirmed, cx).unwrap();
                let failed = || TurnResult { is_error: true, ..Default::default() };
                // The process exits before the agent answers: it goes again.
                t.recap_in_flight = true;
                t.handle_event(0, AgentEvent::Exited { code: Some(1) }, cx);
                assert!(t.handover_pending && !t.recap_in_flight);
                // The turn fails before the agent answers (not logged in,
                // say): it goes again.
                t.recap_in_flight = true;
                t.handle_event(0, AgentEvent::Result(failed()), cx);
                assert!(t.handover_pending && !t.recap_in_flight);
                // The agent answers, then the user stops it: it had it.
                t.recap_in_flight = true;
                t.push(ItemKind::Assistant { text: "Looking".into(), streaming: false });
                t.handle_event(0, AgentEvent::Result(failed()), cx);
                assert!(!t.handover_pending && !t.recap_in_flight);
            });
        });
    }

    #[test]
    fn the_recap_names_whose_reply_each_was() {
        let mut t = started_on_claude();
        t.turns.push(TurnRecord {
            id: "turn-1".into(),
            provider: Some("hal.codex".into()),
            ..Default::default()
        });
        let ix = t.push(ItemKind::Assistant { text: "done".into(), streaming: false });
        t.items[ix].turn_id = Some("turn-1".into());
        let recap = t.recap().unwrap();
        assert!(recap.contains("## Assistant (hal.codex)\ndone"), "{recap}");
    }

    /// #440: only the user hands a thread over; another plugin's model
    /// change keeps it on its provider.
    #[test]
    fn an_unconfirmed_model_change_doesnt_hand_over() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                let err = t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Unconfirmed, cx);
                assert!(err.unwrap_err().contains("Only you can hand it over"));
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                assert_eq!(t.model.as_deref(), Some("hal.claude:opus"));
                assert_eq!(t.session_id.as_deref(), Some("s1"));
                assert!(t.past_sessions.is_empty() && !t.handover_pending);
                // The same provider's models stay open to anyone.
                t.set_model(Some("hal.claude:haiku".into()), Handover::Unconfirmed, cx).unwrap();
                assert_eq!(t.model.as_deref(), Some("hal.claude:haiku"));
            });
        });
    }

    /// #440: the composer's pick across providers never hands over by
    /// itself, picked once or twice. The thread asks, and only the answer to
    /// that question (the same model, on the same binding, soon after) does.
    #[test]
    fn the_users_pick_asks_before_it_hands_over() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                let codex = || Some("hal.codex:gpt-5.5".to_owned());
                let asks = |change: ModelChange| matches!(change, ModelChange::Asks(..));
                // The first pick asks and changes nothing.
                let first = t.set_model(codex(), Handover::UserPick, cx).unwrap();
                assert_eq!(
                    first,
                    ModelChange::Asks("hal.codex:gpt-5.5".into(), Some("main".into()))
                );
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                // Picking it again from the list isn't an answer: it asks again.
                assert!(asks(t.set_model(codex(), Handover::UserPick, cx).unwrap()));
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                // Dismissed (no model needed): the answer that follows asks again.
                t.set_model(None, Handover::Withdraw, cx).unwrap();
                assert!(t.handover_asked.is_none());
                assert_eq!(
                    t.model.as_deref(),
                    Some("hal.claude:opus"),
                    "withdrawing changes nothing"
                );
                assert!(asks(t.set_model(codex(), Handover::Answer, cx).unwrap()));
                // Another model in between ends the question.
                t.set_model(Some("hal.claude:haiku".into()), Handover::UserPick, cx).unwrap();
                assert!(asks(t.set_model(codex(), Handover::Answer, cx).unwrap()));
                // An answer about another model than the question's asks again.
                assert!(asks(
                    t.set_model(Some("hal.local:q".into()), Handover::Answer, cx).unwrap()
                ));
                assert!(asks(t.set_model(codex(), Handover::UserPick, cx).unwrap()));
                // A question nobody answered in time is over.
                t.handover_asked.as_mut().unwrap().at -= handover::QUESTION_LIFETIME + 1;
                assert!(asks(t.set_model(codex(), Handover::Answer, cx).unwrap()));
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                // Answered: handed over.
                let answered = t.set_model(codex(), Handover::Answer, cx).unwrap();
                assert_eq!(answered, ModelChange::Done);
                assert_eq!(t.provider.as_deref(), Some("hal.codex"));
                assert!(t.handover_pending);
            });
        });
    }

    /// Claude Code with Main, Work and Personal, Main the default and the
    /// list acked (this test thread's registry only).
    fn claude_accounts(revision: u64, default: &str) {
        agent::accounts::publish_acked_for_test(
            agent::CLAUDE,
            agent::accounts::handshake_for_test(
                revision,
                default,
                &[("main", "Main"), ("work", "Work"), ("personal", "Personal")],
            ),
        );
    }

    fn on_account(mut t: Thread, account: &str) -> Thread {
        t.account = Some(account.to_owned());
        t
    }

    /// §3: the same model on another account is a change, and the user's
    /// alone; the answer must name that very account, which starts the
    /// move.
    #[test]
    fn another_account_is_asked_for_and_answered_exactly() {
        claude_accounts(1, "main");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| on_account(started_on_claude(), "main"));
            thread.update(cx, |t, cx| {
                let opus = || Some("hal.claude:opus".to_owned());
                let on = |a: &str| Some(a.to_owned());
                // Not a no-op, and not for anyone but the user.
                let err = t.set_model_account(opus(), on("work"), Handover::Unconfirmed, cx);
                assert!(err.unwrap_err().contains("Only you can move it"));
                let asked = t.set_model_account(opus(), on("work"), Handover::UserPick, cx);
                assert_eq!(asked, Ok(ModelChange::Asks("hal.claude:opus".into(), on("work"))));
                // An answer for Personal doesn't answer a question about Work.
                let other = t.set_model_account(opus(), on("personal"), Handover::Answer, cx);
                assert!(matches!(other, Ok(ModelChange::Asks(_, Some(ref a))) if a == "personal"));
                assert_eq!(t.account(), Some("main"));
                // Answered: a started thread moves (`account_move`), still
                // bound to Main until Work resumes its session, and a question
                // from before is stale.
                t.set_model_account(opus(), on("work"), Handover::UserPick, cx).unwrap();
                let generation = t.binding_gen();
                let done = t.set_model_account(opus(), on("work"), Handover::Answer, cx);
                assert_eq!(done, Ok(ModelChange::Done));
                assert_eq!(t.account(), Some("main"), "not moved yet");
                assert_eq!(t.account_move().map(|m| m.to.as_str()), Some("work"));
                assert_eq!(t.binding_gen(), generation + 1);
                // A name nobody has is refused, never a fallback.
                let err = t.set_model_account(opus(), on("nobody"), Handover::UserPick, cx);
                assert!(err.unwrap_err().contains("no account"));
            });
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// A thread that holds input but hasn't started rebinds once the user
    /// confirms, moving its binding generation on: a question from before
    /// that is stale, and so is one whose account was removed meanwhile.
    #[test]
    fn an_unstarted_thread_rebinds_and_old_questions_go_stale() {
        claude_accounts(1, "main");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                let t = Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                );
                on_account(t, "main")
            });
            thread.update(cx, |t, cx| {
                t.hold(plain("first"), Foreground::Keep, cx);
                assert!(t.is_bound() && !t.has_started());
                let opus = || Some("hal.claude:opus".to_owned());
                let on = |a: &str| Some(a.to_owned());
                t.set_model_account(opus(), on("work"), Handover::UserPick, cx).unwrap();
                let asked = t.handover_asked.clone().unwrap();
                let generation = t.binding_gen();
                t.set_model_account(opus(), on("personal"), Handover::Confirmed, cx).unwrap();
                assert_eq!(t.account(), Some("personal"), "rebound");
                assert_eq!(t.binding_gen(), generation + 1);
                // The question from before the change doesn't take an answer.
                t.handover_asked = Some(asked);
                let stale = t.set_model_account(opus(), on("work"), Handover::Answer, cx);
                assert!(matches!(stale, Ok(ModelChange::Asks(..))));
                assert_eq!(t.account(), Some("personal"));
                // Work removed before the answer: refused.
                t.set_model_account(opus(), on("work"), Handover::UserPick, cx).unwrap();
                let mut later = agent::accounts::handshake_for_test(
                    2,
                    "main",
                    &[("main", "Main"), ("personal", "Personal")],
                );
                later
                    .removed
                    .push(agent::accounts::Removed { id: "work".into(), name: "Work".into() });
                agent::accounts::publish_acked_for_test(agent::CLAUDE, later);
                let gone = t.set_model_account(opus(), on("work"), Handover::Answer, cx);
                assert!(gone.unwrap_err().contains("no account “work”"));
                assert_eq!(t.account(), Some("personal"));
            });
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// No model, a reset to the default model, or another of the same
    /// provider's models never moves the account.
    #[test]
    fn model_changes_keep_the_account() {
        claude_accounts(1, "personal");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| on_account(started_on_claude(), "work"));
            thread.update(cx, |t, cx| {
                t.set_model(None, Handover::UserPick, cx).unwrap();
                assert_eq!(t.account(), Some("work"));
                t.set_model(Some("hal.claude:sonnet".into()), Handover::Unconfirmed, cx).unwrap();
                assert_eq!(
                    (t.model.as_deref(), t.account()),
                    (Some("hal.claude:sonnet"), Some("work"))
                );
            });
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// A legacy `set-model` from another provider onto Claude Code can't
    /// tell which account once Claude Code has had several: refused, not
    /// guessed. Before that, it lands on the default (main).
    #[test]
    fn a_legacy_cross_provider_pick_needs_an_account_once_accounts_were_used() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let on_codex = || {
                let mut t = started_on_claude();
                t.provider = Some("hal.codex".into());
                t.model = Some("hal.codex:gpt-5.5".into());
                t
            };
            let thread = cx.new(|_| on_codex());
            thread.update(cx, |t, cx| {
                // No handshake yet, nothing used: main.
                t.set_model(Some("hal.claude:opus".into()), Handover::Confirmed, cx).unwrap();
                assert_eq!(
                    (t.provider.as_deref(), t.account()),
                    (Some("hal.claude"), Some("main"))
                );
            });
            claude_accounts(1, "work");
            let thread = cx.new(|_| on_codex());
            thread.update(cx, |t, cx| {
                let err = t.set_model(Some("hal.claude:opus".into()), Handover::Confirmed, cx);
                assert!(err.unwrap_err().contains("pick the account"));
                assert_eq!(t.provider.as_deref(), Some("hal.codex"));
                // Naming it works.
                t.set_model_account(
                    Some("hal.claude:opus".into()),
                    Some("work".into()),
                    Handover::Confirmed,
                    cx,
                )
                .unwrap();
                assert_eq!(t.account(), Some("work"));
            });
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// Rows saved before accounts that are bound bind to main, however late
    /// they're opened and whatever the default is by then; a later default
    /// change doesn't move them. Other providers' rows get no account.
    #[test]
    fn old_rows_bind_to_main_and_stay_there() {
        claude_accounts(3, "work");
        let legacy = |t: &Thread| {
            let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let map = value.as_object_mut().unwrap();
            map.remove("account");
            map.remove("knows_accounts");
            Thread::from_snapshot(serde_json::from_value(value).unwrap())
        };
        let old = legacy(&started_on_claude());
        assert_eq!(old.account(), Some("main"));
        claude_accounts(4, "personal");
        let bytes = store::encode_thread(&old.snapshot().unwrap()).unwrap();
        let reopened = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(reopened.account(), Some("main"));
        // A draft that never bound stays unbound.
        let draft = Thread::with_provider(
            "/repo".into(),
            Some("hal.claude:opus".into()),
            None,
            PermissionMode::Auto,
            Some("hal.claude".into()),
        );
        assert_eq!(legacy(&draft).account(), None);
        // Local and Antigravity rows get none.
        let mut local = started_on_claude();
        local.provider = Some("hal.local".into());
        local.model = Some("hal.local:q".into());
        assert_eq!(legacy(&local).account(), None);
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// A first send binds the live default with its revision; a Make
    /// default after that doesn't move it. Providers without accounts get
    /// none, even if asked.
    #[test]
    fn a_first_send_binds_the_default_of_that_moment() {
        claude_accounts(1, "work");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.hold(plain("first"), Foreground::Keep, cx);
                assert_eq!(t.account(), Some("work"));
                assert_eq!(t.account_revision, Some(1));
            });
            claude_accounts(2, "personal");
            thread.update(cx, |t, cx| {
                t.hold(plain("second"), Foreground::Keep, cx);
                assert_eq!(t.account(), Some("work"), "a later default doesn't move it");
                assert_eq!(t.binding_label(), "hal.claude · Work");
            });
            let local = Thread::with_provider(
                "/repo".into(),
                Some("hal.local:q".into()),
                None,
                PermissionMode::Auto,
                Some("hal.local".into()),
            )
            .with_account(Some("work".into()));
            assert_eq!(local.account(), None);
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// §7: a thread starts only once its account's list is acked, and a
    /// thread bound to a removed account keeps its messages queued, with a
    /// notice, rather than start on another.
    #[test]
    fn an_account_that_cant_run_holds_the_messages() {
        let p = "test.accounts.thread-hold";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry {
                ready: true,
                ..Default::default()
            });
            agent::plugins::load_for_test(p);
            agent::plugins::provide(
                p,
                None,
                r#"{"name":"T","available":true,"models":[{"value":"m"}]}"#,
            )
            .unwrap();
            let mut shake = agent::accounts::handshake_for_test(1, "main", &[("main", "Main")]);
            shake.removed.push(agent::accounts::Removed { id: "work".into(), name: "Work".into() });
            // Published, not acked yet: it waits.
            agent::accounts::publish(p, None, Some(shake.clone()));
            let thread = cx.new(|_| {
                let t = Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{p}:m")),
                    None,
                    PermissionMode::Auto,
                    Some(p.into()),
                );
                on_account(t, "work")
            });
            thread.update(cx, |t, cx| {
                t.send("first".into(), Vec::new(), cx);
                assert!(t.has_provider_pending(), "waits for the ack");
                assert!(t.session.is_none());
            });
            agent::accounts::publish_acked_for_test(p, shake);
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(t.session.is_none(), "nothing starts on another account");
                assert_eq!(t.account(), Some("work"));
                assert!(t.outbox.iter().any(|o| o.text == "first"), "still queued");
                assert!(t.items.iter().any(|i| matches!(&i.kind,
                    ItemKind::Notice { text, .. } if text.contains("removed"))));
            });
        });
        agent::plugins::unload_for_test(p);
        agent::plugins::forget(p);
        agent::accounts::forget_for_test(p);
    }

    /// A test provider that keeps accounts, loaded, with a model `m` that
    /// also writes titles, and Main, Work and Personal (`default` the
    /// default) acked.
    fn provider_with_accounts(p: &str, default: &str, cx: &mut App) {
        agent::accounts::forget_for_test(p);
        cx.default_global::<crate::plugins::config::UiConfig>();
        cx.set_global(crate::plugins::registry::PluginRegistry {
            ready: true,
            ..Default::default()
        });
        agent::plugins::load_for_test(p);
        agent::plugins::provide(
            p,
            None,
            r#"{"name":"T","available":true,"models":[{"value":"m"}],"fast_model":"m",
                "utility":"Standalone"}"#,
        )
        .unwrap();
        agent::accounts::publish_acked_for_test(
            p,
            agent::accounts::handshake_for_test(
                1,
                default,
                &[("main", "Main"), ("work", "Work"), ("personal", "Personal")],
            ),
        );
    }

    fn drop_provider(p: &str) {
        agent::plugins::unload_for_test(p);
        agent::plugins::forget(p);
        agent::accounts::forget_for_test(p);
    }

    /// An imported session on provider `p` from `dir`.
    fn import_from(p: &str, dir: &std::path::Path) -> Thread {
        Thread::imported(ImportedThread {
            cwd: "/repo".into(),
            title: None,
            model: None,
            effort: None,
            mode: PermissionMode::Auto,
            provider: Some(p.into()),
            session: Some("abc".into()),
            claude_config_dir: Some(dir.to_path_buf()),
            account: None,
            created_at: 1,
            updated_at: 1,
            origin: ImportOrigin { plugin: "hal.import".into(), id: "x".into(), session: None },
            items: Vec::new(),
        })
    }

    /// An import from the folder of an account the host hasn't taken in
    /// yet (its guard write is late, or keeps failing) binds to nothing:
    /// not Work before the guard is durable, and never `main` meanwhile. It
    /// binds to Work once Work's list is acked.
    #[test]
    fn an_import_binds_only_once_its_folders_account_is_taken_in() {
        let p = "test.accounts.import_guard";
        let app = gpui::TestAppContext::single();
        let work_dir = PathBuf::from("/tmp/hal-accounts-test/work");
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            // A fresh load with Work, whose guard write fails.
            agent::accounts::forget_for_test(p);
            agent::accounts::fake_acks_for_test(Some(true));
            let shake = agent::accounts::handshake_for_test(
                1,
                "main",
                &[("main", "Main"), ("work", "Work")],
            );
            agent::accounts::send_ack(agent::accounts::publish(p, None, Some(shake)).unwrap(), cx);
        });
        app.run_until_parked();
        let mut t = import_from(p, &work_dir);
        app.update(|cx| {
            assert_eq!(t.account(), None, "not Work before its guard, not main");
            assert_eq!(t.account_admission(cx), agent::accounts::Admission::Pending);
        });
        // The guard keeps failing: still nothing.
        for _ in 0..3 {
            app.executor().advance_clock(std::time::Duration::from_secs(60));
            app.run_until_parked();
        }
        app.update(|cx| {
            t.bind_account();
            assert_eq!(t.account(), None);
            assert_eq!(t.account_admission(cx), agent::accounts::Admission::Pending);
        });
        // It's written at last: Work is taken in, and the import binds to it.
        agent::accounts::fake_acks_for_test(Some(false));
        app.executor().advance_clock(std::time::Duration::from_secs(60));
        app.run_until_parked();
        app.update(|cx| {
            assert_eq!(t.account_admission(cx), agent::accounts::Admission::Ready(Some(1)));
            t.bind_account();
            assert_eq!(t.account(), Some("work"));
            // A folder that's no account's, by the acked list: main's.
            let elsewhere =
                import_from(p, std::path::Path::new("/tmp/hal-accounts-test/elsewhere"));
            assert_eq!(elsewhere.account(), Some("main"));
        });
        agent::accounts::fake_acks_for_test(None);
        drop_provider(p);
    }

    /// While main is held on Work's folder (main's environment moved onto
    /// it), the folder is Work's: a Work thread resumes its own transcript
    /// in place, and an import from it binds to Work, never the held main.
    #[test]
    fn while_main_is_held_on_works_folder_work_owns_it() {
        use crate::claude::config_dir::{self, Resume, Sources};
        let p = "test.accounts.main_on_work";
        let base = std::env::temp_dir().join(format!("hal-owner-{}", uuid::Uuid::new_v4()));
        let work_dir = base.join("work");
        std::fs::create_dir_all(work_dir.join("projects/-x")).unwrap();
        std::fs::write(work_dir.join("projects/-x/abc.jsonl"), "work's").unwrap();
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            // Its own accounts from the start: the fixture's are on other
            // folders, and an account's folder is fixed (§4).
            agent::accounts::forget_for_test(p);
            let mut shake = agent::accounts::handshake_for_test(
                1,
                "main",
                &[("main", "Main"), ("work", "Work"), ("personal", "Personal")],
            );
            shake.list[0].dir = work_dir.display().to_string();
            shake.list[1].dir = work_dir.display().to_string();
            agent::accounts::publish_acked_for_test(p, shake);
            agent::accounts::hold_for_test(p, "main", "work");
            let t = import_from(p, &work_dir);
            assert_eq!(t.account(), Some("work"));
            let others = agent::accounts::other_folders(p, "work");
            assert!(!others.contains(&work_dir), "main's folder is Work's: {others:?}");
            let sources = Sources { others: &others, strict: true };
            let resumed = config_dir::prepare_resume("abc", Some(&work_dir), &work_dir, &sources);
            assert_eq!(resumed.unwrap(), Resume::Ready);
            // Main's own resume still never reads it.
            let main_others = agent::accounts::other_folders(p, "main");
            assert!(main_others.contains(&work_dir));
        });
        drop_provider(p);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A live session of `p`'s, for a thread to hold (no process behind it).
    fn fake_session(p: &str) -> AgentSession {
        let handoff = agent::plugins::PluginHandoff {
            plugin: p.into(),
            id: format!("fake-{}", uuid::Uuid::new_v4()),
            thread: "t".into(),
            cwd: "/repo".into(),
            held: Vec::new(),
            pid: 0,
            echoes: false,
        };
        AgentSession::adopt(agent::Handoff::Plugin(handoff)).0
    }

    /// `t` holds a live session of `p`'s, on its account's login now.
    fn hold_session(t: &mut Thread, p: &str) {
        t.session = Some(fake_session(p));
        let account = t.account.clone().unwrap_or_else(|| agent::accounts::MAIN.to_owned());
        t.process_login = agent::accounts::login_of(p, &account);
    }

    /// Work removed (Start over) while a Work thread's process lives on:
    /// its next message waits for the thread's account to be chosen, and
    /// never reaches that process, which goes.
    #[test]
    fn a_message_for_a_removed_account_never_reaches_its_process() {
        let p = "test.accounts.removed_live";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let thread = cx.new(|_| {
                let mut t = on_account(
                    Thread::with_provider(
                        "/repo".into(),
                        Some(format!("{p}:m")),
                        None,
                        PermissionMode::Auto,
                        Some(p.into()),
                    ),
                    "work",
                );
                hold_session(&mut t, p);
                t
            });
            let mut reset = agent::accounts::handshake_for_test(
                2,
                "main",
                &[("main", "Main"), ("personal", "Personal")],
            );
            reset.removed.push(agent::accounts::Removed { id: "work".into(), name: "Work".into() });
            agent::accounts::publish_acked_for_test(p, reset);
            thread.update(cx, |t, cx| {
                t.send("next".into(), Vec::new(), cx);
                assert!(t.session.is_none(), "the removed account's process went");
                assert!(t.outbox.iter().any(|o| o.text == "next"), "still queued");
                assert!(t.items.iter().any(|i| matches!(&i.kind,
                    ItemKind::Notice { text, .. } if text.contains("removed"))));
            });
        });
        drop_provider(p);
    }

    /// A list removing Work, published and not acked yet, while a Work
    /// thread's process (one an older build started) lives on: the message
    /// stays queued for the thread's account to be chosen, never reaching
    /// that process, which goes; acked, the same. While the provider saves a
    /// list changed in Settings, a Main thread's message waits quietly, with
    /// its process kept and no error.
    #[test]
    fn a_live_session_waits_through_an_unacked_removal_and_a_save() {
        let p = "test.accounts.removed_unacked";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let on = |account: &str, cx: &mut App| {
                cx.new(|_| {
                    let mut t = on_account(
                        Thread::with_provider(
                            "/repo".into(),
                            Some(format!("{p}:m")),
                            None,
                            PermissionMode::Auto,
                            Some(p.into()),
                        ),
                        account,
                    );
                    hold_session(&mut t, p);
                    t
                })
            };
            let work = on("work", cx);
            let mut reset = agent::accounts::handshake_for_test(
                2,
                "main",
                &[("main", "Main"), ("personal", "Personal")],
            );
            reset.removed.push(agent::accounts::Removed { id: "work".into(), name: "Work".into() });
            assert!(agent::accounts::publish(p, None, Some(reset.clone())).is_some(), "unacked");
            work.update(cx, |t, cx| {
                t.send("next".into(), Vec::new(), cx);
                assert!(t.session.is_none(), "never sent to the removed account's process");
                assert!(t.active_turn.is_none(), "no turn, so no error");
                assert!(t.outbox.iter().any(|o| o.text == "next"), "still queued");
                assert!(t.items.iter().any(|i| matches!(&i.kind,
                    ItemKind::Notice { text, .. } if text.contains("removed"))));
            });
            // Acked: it stays held for the thread's account to be chosen.
            agent::accounts::forget_for_test(p);
            agent::accounts::publish_acked_for_test(p, reset);
            work.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(t.session.is_none() && t.outbox.iter().any(|o| o.text == "next"));
            });
            // A save in Settings: Main's live session waits, quietly.
            let main = on("main", cx);
            agent::accounts::saving_for_test(p, true);
            main.update(cx, |t, cx| {
                t.send("while saving".into(), Vec::new(), cx);
                assert!(t.has_provider_pending() && t.session.is_some());
                assert!(t.active_turn.is_none());
            });
            agent::accounts::saving_for_test(p, false);
        });
        drop_provider(p);
    }

    /// A provider saving its accounts refuses a message with
    /// `accounts::SAVING`: it never ran, so it goes back to the queue with
    /// no turn and no error, and waits for the accounts to settle.
    #[test]
    fn a_message_refused_while_accounts_save_waits_quietly() {
        let p = "test.accounts.refused_saving";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let thread = cx.new(|_| {
                let mut t = on_account(
                    Thread::with_provider(
                        "/repo".into(),
                        Some(format!("{p}:m")),
                        None,
                        PermissionMode::Auto,
                        Some(p.into()),
                    ),
                    "main",
                );
                hold_session(&mut t, p);
                t
            });
            thread.update(cx, |t, cx| {
                written_turn_start(t, "hi", cx);
                let turn_id = t.active_turn.clone().expect("sent to the live session");
                let generation = t.generation;
                t.handle_event(
                    generation,
                    AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: format!("{p}: {}", agent::accounts::SAVING),
                        origin: protocol::DeliveryOrigin::TurnStart { turn_id, written_count: 1 },
                    },
                    cx,
                );
                assert!(t.active_turn.is_none() && t.turns.is_empty(), "no turn, no error");
                assert!(!t.is_running());
                assert!(t.outbox.iter().any(|o| o.text == "hi"), "back in the queue");
                assert!(t.has_provider_pending(), "waits, not sent again at once");
                assert!(!t.items.iter().any(|i| matches!(i.kind, ItemKind::Notice { .. })));
            });
            // The plugin's word for it is the host's.
            assert_eq!(agent::accounts::SAVING, "Accounts are being saved");
        });
        drop_provider(p);
    }

    /// A stale process's turn holds its provider's new starts until it goes,
    /// however it goes: it exits, its provider is retired, a write to it
    /// fails, or its thread is deleted.
    #[test]
    fn a_stale_process_releases_starts_however_it_goes() {
        use agent::accounts;
        let p = "test.accounts.stale_paths";
        for how in ["exited", "retired", "write failed", "deleted"] {
            let app = gpui::TestAppContext::single();
            let thread = app.update(|cx| {
                provider_with_accounts(p, "main", cx);
                let state = cx.new(crate::app_state::AppState::empty_for_test);
                cx.set_global(crate::app_state::AppStateHandle(state.clone()));
                let thread = cx.new(|_| {
                    let mut t = Thread::with_provider(
                        "/repo".into(),
                        Some(format!("{p}:m")),
                        None,
                        PermissionMode::Auto,
                        Some(p.into()),
                    );
                    hold_session(&mut t, p);
                    t
                });
                state.update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
                let id = thread.read(cx).id.clone();
                accounts::note_stale(p, &id, "main");
                assert!(accounts::stale_elsewhere(p, "another").is_some(), "{how}: noted");
                thread
            });
            app.update(|cx| match how {
                "exited" => thread.update(cx, |t, cx| {
                    let generation = t.generation;
                    t.handle_event(generation, AgentEvent::Exited { code: None }, cx);
                }),
                "retired" => thread.update(cx, |t, cx| t.retire_unavailable_session(cx)),
                "write failed" => thread.update(cx, |t, cx| {
                    written_turn_start(t, "hi", cx);
                    let turn_id = t.active_turn.clone().unwrap();
                    let generation = t.generation;
                    t.handle_event(
                        generation,
                        AgentEvent::DeliveryFailed {
                            command: "send".into(),
                            error: "broken pipe".into(),
                            origin: protocol::DeliveryOrigin::TurnStart {
                                turn_id,
                                written_count: 1,
                            },
                        },
                        cx,
                    );
                }),
                _ => {
                    let id = thread.read(cx).id.clone();
                    crate::app_state::get(cx).update(cx, |s, cx| s.delete_thread(&id, cx));
                }
            });
            app.run_until_parked();
            assert!(accounts::stale_elsewhere(p, "another").is_none(), "{how}: released");
            app.update(|_| drop_provider(p));
        }
    }

    /// Change folder… end to end, Main from A to B, with an idle Main
    /// thread (`sender`) and one whose turn runs on A (`busy`): what's sent
    /// while the list is saved, once it's published, and once it's acked
    /// but before A's last process is gone never starts a turn on A, nor
    /// steers `busy`'s: not past the startup deadline, not after a restart
    /// in place that has to work out again which process is stale, and not
    /// after a later save fails. Once A's process is gone, everything goes.
    #[test]
    fn change_folder_sends_nothing_to_the_old_login() {
        use agent::accounts;
        let p = "test.accounts.change_folder";
        let app = gpui::TestAppContext::single();
        let main_thread = |cx: &mut App| {
            cx.new(|_| {
                let mut t = on_account(
                    Thread::with_provider(
                        "/repo".into(),
                        Some(format!("{p}:m")),
                        None,
                        PermissionMode::Auto,
                        Some(p.into()),
                    ),
                    "main",
                );
                hold_session(&mut t, p);
                t
            })
        };
        let state = app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            accounts::forget_for_test(p);
            accounts::fake_acks_for_test(Some(false));
            let mut a = accounts::handshake_for_test(1, "main", &[("main", "Main")]);
            a.list[0].dir = "/tmp/hal-accounts-test/a".into();
            let ack = accounts::publish(p, None, Some(a)).unwrap();
            accounts::send_ack(ack, cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            state
        });
        app.run_until_parked();
        let (sender, busy) = app.update(|cx| {
            let (sender, busy) = (main_thread(cx), main_thread(cx));
            let on_a = sender.read(cx).process_login.clone().expect("started on A");
            assert_eq!(on_a.dir, "/tmp/hal-accounts-test/a");
            busy.update(cx, |t, _| t.status = ThreadStatus::Running);
            state.update(cx, |s, cx| {
                s.insert_for_test(sender.clone(), cx);
                s.insert_for_test(busy.clone(), cx);
            });
            (sender, busy)
        });
        let no_errors = |t: &Thread| {
            assert!(t.active_turn.is_none(), "no turn on A, so no error either");
            assert!(
                !t.items.iter().any(|i| matches!(i.kind, ItemKind::Notice { error: true, .. }))
            );
        };
        let quiet = |t: &Thread, n: usize| {
            no_errors(t);
            assert_eq!(t.outbox.len(), n, "all still queued");
            assert!(!t.items.iter().any(|i| matches!(i.kind, ItemKind::Notice { .. })));
        };
        let unsteered = |t: &Thread, text: &str| {
            assert!(t.written.is_empty(), "nothing written to A's process");
            assert!(
                t.outbox.iter().any(|o| o.text == text && o.state != OutgoingState::Steering),
                "{text} still queued"
            );
        };
        // 1. Saving.
        let list = app.update(|cx| {
            let list =
                accounts::settings::change_main_folder_for_test(p, "/tmp/hal-accounts-test/b", cx);
            // Another change meanwhile is refused before it touches anything.
            let again = accounts::settings::try_change_main_folder_for_test(
                p,
                "/tmp/hal-accounts-test/c",
                cx,
            );
            assert!(again.is_err_and(|e| e.contains("still being saved")));
            assert!(accounts::saving(p));
            sender.update(cx, |t, cx| {
                t.send("while saving".into(), Vec::new(), cx);
                quiet(t, 1);
            });
            list
        });
        // 2. Published, not acked.
        let published = accounts::Handshake {
            revision: list.revision + 1,
            challenge: "0123456789abcdef0123".into(),
            ..list
        };
        let ack = app.update(|cx| {
            let ack = accounts::publish(p, None, Some(published)).expect("the user's list");
            sender.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                t.send("once published".into(), Vec::new(), cx);
                quiet(t, 2);
            });
            ack
        });
        // 3. Acked: the save is over. The idle process on A goes; the busy
        // one is stale, and holds every new start until its turn ends.
        app.update(|cx| accounts::send_ack(ack, cx));
        app.run_until_parked();
        let sender_id = app.update(|cx| sender.read(cx).id.clone());
        let held_by_busy = || {
            assert_eq!(accounts::stale_elsewhere(p, &sender_id).as_deref(), Some("main"));
        };
        app.update(|cx| {
            assert!(!accounts::saving(p));
            held_by_busy();
            assert!(busy.read(cx).restart_after_turn);
            sender.update(cx, |t, cx| {
                assert!(t.session.is_none(), "A's idle process went");
                t.check_provider_ready(cx);
                t.send("once acked".into(), Vec::new(), cx);
                no_errors(t);
                assert_eq!(t.outbox.len(), 3, "all still queued");
                // Said once why it waits, and how to stop waiting.
                let said = |t: &Thread| {
                    t.items
                        .iter()
                        .filter(|i| {
                            matches!(&i.kind, ItemKind::Notice { text, error: false }
                            if text.contains("old folder") && text.contains("Stopping that turn"))
                        })
                        .count()
                };
                assert_eq!(said(t), 1);
                t.check_provider_ready(cx);
                assert_eq!(said(t), 1, "once");
            });
            busy.update(cx, |t, cx| {
                t.send("steer".into(), Vec::new(), cx);
                unsteered(t, "steer");
                assert!(t.items.iter().any(|i| matches!(&i.kind,
                    ItemKind::Notice { text, error: false } if text.contains("Stop the turn"))));
            });
        });
        // The startup deadline passes: this isn't starting up, so the send
        // keeps waiting, and the busy turn goes on.
        app.update(|cx| {
            sender.update(cx, |t, cx| {
                t.provider_timed_out(cx);
                assert!(t.has_provider_pending(), "still waiting");
                no_errors(t);
            });
            assert!(busy.read(cx).session.is_some() && busy.read(cx).is_running());
        });
        // A restart in place: nothing about the stale process is handed
        // over but its own login, and it's worked out again from that.
        let handed = serde_json::to_string(&busy.read_with(&app, |t, _| t.handoff())).unwrap();
        let handed: Option<ThreadHandoff> = serde_json::from_str(&handed).unwrap();
        let on_a = handed.as_ref().and_then(|h| h.process_login.clone());
        assert_eq!(on_a.map(|l| l.dir).as_deref(), Some("/tmp/hal-accounts-test/a"));
        app.update(|cx| {
            accounts::forget_stale_thread(&busy.read(cx).id.clone(), cx);
            accounts::retire_stale(cx);
        });
        app.run_until_parked();
        held_by_busy();
        // A later save that fails (the provider can't keep it): nothing
        // about A's process changes.
        app.update(|cx| {
            accounts::settings::change_main_folder_for_test(p, "/tmp/hal-accounts-test/b", cx);
            assert!(accounts::recovery_unkept(p), "its save ended");
            assert!(!accounts::saving(p));
        });
        app.run_until_parked();
        app.update(|cx| {
            held_by_busy();
            busy.update(cx, |t, cx| {
                t.send("after the failed save".into(), Vec::new(), cx);
                unsteered(t, "after the failed save");
            });
            sender.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(t.has_provider_pending() && t.active_turn.is_none());
            });
        });
        // 4. A's process exits, with no Result first: released.
        app.update(|cx| {
            busy.update(cx, |t, cx| {
                let generation = t.generation;
                t.handle_event(generation, AgentEvent::Exited { code: Some(1) }, cx);
                assert!(t.session.is_none());
            });
        });
        app.run_until_parked();
        app.update(|cx| {
            assert!(accounts::stale_elsewhere(p, &sender_id).is_none());
            let t = sender.read(cx);
            assert!(!t.has_provider_pending(), "released");
            // Sent: on a new process (B's), which tests can't run, so it
            // says so; never on A's. Nothing is lost on the way.
            assert!(t.session.is_none() && t.active_turn.is_none());
            let said = |text: &str| {
                t.outbox.iter().any(|o| o.text == text)
                    || t.items
                        .iter()
                        .any(|i| matches!(&i.kind, ItemKind::User { text: x, .. } if x == text))
            };
            assert!(["while saving", "once published", "once acked"].into_iter().all(said));
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("aren't running"))));
        });
        accounts::fake_acks_for_test(None);
        drop_provider(p);
    }

    /// A Rename, Default or Add while a change from Settings is saved is
    /// refused, so nothing overlaps it. And a later list published before
    /// the change's ack (the plugin republishing on its own) ends the save
    /// at its ack: the change's own ack, now stale, never comes, and the
    /// messages waiting on the save go.
    #[test]
    fn a_save_ends_at_a_later_lists_ack() {
        use agent::accounts::{self, settings::Change};
        let p = "test.accounts.later_ack";
        let app = gpui::TestAppContext::single();
        let sender = app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            accounts::forget_for_test(p);
            accounts::fake_acks_for_test(Some(false));
            let mut a = accounts::handshake_for_test(1, "main", &[("main", "Main")]);
            a.list[0].dir = "/tmp/hal-accounts-test/a".into();
            let ack = accounts::publish(p, None, Some(a)).unwrap();
            accounts::send_ack(ack, cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let sender = cx.new(|_| {
                on_account(
                    Thread::with_provider(
                        "/repo".into(),
                        Some(format!("{p}:m")),
                        None,
                        PermissionMode::Auto,
                        Some(p.into()),
                    ),
                    "main",
                )
            });
            state.update(cx, |s, cx| s.insert_for_test(sender.clone(), cx));
            sender
        });
        app.run_until_parked();
        let list = app.update(|cx| {
            accounts::settings::change_main_folder_for_test(p, "/tmp/hal-accounts-test/b", cx)
        });
        let published = accounts::Handshake {
            revision: list.revision + 1,
            challenge: "0123456789abcdef0123".into(),
            ..list
        };
        // Settings shows the change as saving, never as a hold to recover,
        // before it's published and between publication and ack.
        let saving_shown = || {
            accounts::settings::recovery(p)
                .is_some_and(|r| r["saving"] == true && r["reason"].is_null())
        };
        assert!(saving_shown(), "confirmed, not published");
        let first = app.update(|cx| {
            let ack = accounts::publish(p, None, Some(published.clone())).unwrap();
            assert!(saving_shown(), "committed by the provider, not acked");
            accounts::settings::done_for_test();
            for change in [
                Change::Rename { id: "main".into(), name: "Primary".into() },
                Change::Default { id: "main".into() },
                Change::Add { name: "Work".into(), dir: "/tmp/hal-accounts-test/w".into() },
            ] {
                accounts::settings::apply(p.into(), change, cx);
            }
            let refused = accounts::settings::done_for_test();
            assert_eq!(refused.len(), 3);
            assert!(
                refused.iter().all(|(_, why)| why.contains("still being saved")),
                "{refused:?}"
            );
            sender.update(cx, |t, cx| {
                t.send("while saving".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());
            });
            ack
        });
        // The next revision is published before the first is acked.
        let later = accounts::Handshake { revision: published.revision + 1, ..published };
        app.update(|cx| {
            let ack = accounts::publish(p, None, Some(later)).unwrap();
            accounts::send_ack(first, cx);
            assert!(accounts::saving(p), "the stale ack ends nothing");
            accounts::send_ack(ack, cx);
        });
        app.run_until_parked();
        app.update(|cx| {
            assert!(!accounts::saving(p));
            assert!(accounts::settings::recovery(p).is_none(), "acked: nothing to show");
            let t = sender.read(cx);
            assert!(!t.has_provider_pending(), "released");
            assert!(
                t.outbox.is_empty()
                    || t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::User { text, .. } if text == "while saving"))
            );
        });
        accounts::fake_acks_for_test(None);
        drop_provider(p);
    }

    /// An Add from Settings whose folder check finishes after a save began
    /// is refused then: nothing overlaps a save.
    #[test]
    fn an_add_whose_folder_check_outlasts_a_save_starting_is_refused() {
        use agent::accounts::{self, settings::Change};
        let p = "test.accounts.add_mid_save";
        let dir = std::env::temp_dir().join(format!("hal-add-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            accounts::forget_for_test(p);
            let mut shake = accounts::handshake_for_test(3, "main", &[("main", "Main")]);
            shake.list[0].dir = "/tmp/hal-accounts-test/a".into();
            accounts::publish_acked_for_test(p, shake);
            accounts::settings::done_for_test();
            let change = Change::Add { name: "Work".into(), dir: dir.display().to_string() };
            accounts::settings::apply(p.into(), change, cx);
            assert!(accounts::settings::done_for_test().is_empty(), "the folder is being checked");
            // Start over, say, before the check comes back.
            accounts::saving_for_test(p, true);
        });
        app.run_until_parked();
        let outcomes = accounts::settings::done_for_test();
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert_eq!(outcomes[0].0, "add");
        assert!(outcomes[0].1.contains("still being saved"), "{outcomes:?}");
        accounts::saving_for_test(p, false);
        drop_provider(p);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A save the provider says it can't keep (a staged list it can't read
    /// after a reload, or a commit that failed) ends there: Settings stops
    /// showing "Saving…" and refusing changes, so the recovery is offered.
    #[test]
    fn an_unkept_save_gives_way_to_the_recovery() {
        use agent::accounts;
        let p = "test.accounts.unkept";
        accounts::forget_for_test(p);
        let saving_shown = || accounts::settings::recovery(p).is_some_and(|r| r["saving"] == true);
        accounts::saving_for_test(p, true);
        assert!(saving_shown());
        assert!(accounts::recovery_unkept(p), "a save was waited on: its threads wake");
        assert!(!saving_shown());
        assert!(!accounts::saving(p));
        assert!(!accounts::recovery_unkept(p), "nothing left to end");
    }

    /// `t`'s handoff as a build from before logins wrote it: no login, and
    /// nothing saying one was settled.
    fn legacy_handoff(t: &Thread) -> ThreadHandoff {
        let mut json = serde_json::to_value(t.handoff().unwrap()).unwrap();
        let map = json.as_object_mut().unwrap();
        assert_eq!(map.remove("login_pinned"), Some(serde_json::Value::Bool(true)));
        map.remove("process_login");
        serde_json::from_value(json).unwrap()
    }

    /// A thread of `p`'s on Main whose session last started in `folder`,
    /// adopting `handoff`'s process.
    fn adopted(
        p: &str,
        folder: &str,
        handoff: ThreadHandoff,
        cx: &mut App,
    ) -> gpui::Entity<Thread> {
        let thread = cx.new(|cx| {
            let mut t = on_account(
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{p}:m")),
                    None,
                    PermissionMode::Auto,
                    Some(p.into()),
                ),
                "main",
            );
            t.session_dir = Some(folder.into());
            t.adopt(handoff, cx);
            t.session_reconciling = false;
            t
        });
        let state = cx.global::<crate::app_state::AppStateHandle>().0.clone();
        state.update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
        thread
    }

    /// The build before the restart: a Main thread of `p`'s holding a
    /// process, running or not.
    fn handing_over(p: &str, running: bool) -> Thread {
        let mut t = on_account(
            Thread::with_provider(
                "/repo".into(),
                Some(format!("{p}:m")),
                None,
                PermissionMode::Auto,
                Some(p.into()),
            ),
            "main",
        );
        hold_session(&mut t, p);
        if running {
            t.status = ThreadStatus::Running;
        }
        t
    }

    /// A Claude Code process an older build handed over with no login
    /// recorded gets one when it's first adopted, and only then: its
    /// account's trusted login, when it's on that account's folder, no
    /// save from Settings was in flight and it wasn't set to end after its
    /// turn. Otherwise none, and it's stale. Start over on the same folder
    /// (signing in another way) then leaves a pinned process stale: the
    /// next message never reaches it.
    #[test]
    fn a_legacy_process_is_pinned_once_when_adopted() {
        use agent::accounts;
        let p = "test.accounts.legacy";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let a = "/tmp/hal-accounts-test/a";
            let mut shake = accounts::handshake_for_test(3, "main", &[("main", "Main")]);
            shake.list[0].dir = a.into();
            shake.list[0].env_auth = false;
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, shake.clone());
            let legacy = |running: bool| legacy_handoff(&handing_over(p, running));
            let pinned = accounts::Login { account: "main".into(), dir: a.into(), env_auth: false };

            // On Main's folder, nothing in flight: pinned, not stale, and
            // new starts don't wait.
            let on_a = adopted(p, a, legacy(false), cx);
            assert_eq!(on_a.read(cx).process_login, Some(pinned));
            accounts::retire_stale(cx);
            assert!(!on_a.read(cx).stale_process());
            assert!(on_a.read(cx).session.is_some());
            assert!(accounts::stale_elsewhere(p, "another").is_none(), "new starts go");

            // Whatever is uncertain then leaves it with none: stale.
            let on_b = adopted(p, "/tmp/hal-accounts-test/b", legacy(true), cx);
            assert_eq!(on_b.read(cx).process_login, None, "another folder");
            let mut ending = legacy(true);
            ending.restart_after_turn = true;
            let ending = adopted(p, a, ending, cx);
            assert_eq!(ending.read(cx).process_login, None, "set to end after its turn");
            for in_flight in [true, false] {
                if in_flight {
                    accounts::saving_for_test(p, true);
                } else {
                    let mut handed = accounts::SettlingHandoff::default();
                    handed.recovering_for_test(p, shake.clone());
                    accounts::import_settling(handed);
                }
                let mid_save = adopted(p, a, legacy(true), cx);
                assert_eq!(mid_save.read(cx).process_login, None, "a save or recovery in flight");
                assert!(mid_save.read(cx).stale_process());
                accounts::recovery_unkept(p);
            }
            for t in [&on_b, &ending] {
                assert!(t.read(cx).stale_process());
            }

            // Start over on the same folder: a fresh Main on A signing in
            // from the environment. The pinned process is on the old
            // sign-in, so the next message never reaches it: it goes, and
            // the message starts afresh on the new sign-in.
            let mut fresh = shake.clone();
            fresh.revision += 1;
            fresh.list[0].env_auth = true;
            // As its ack leaves it: the list the app trusts.
            accounts::trust_for_test(p, fresh);
            assert!(on_a.read(cx).stale_process());
            let old = on_a.read(cx).session.as_ref().unwrap().handled_counter();
            on_a.update(cx, |t, cx| {
                t.send("next".into(), Vec::new(), cx);
                let same = |s: &AgentSession| Arc::ptr_eq(&s.handled_counter(), &old);
                assert!(!t.session.as_ref().is_some_and(same), "the old process took nothing");
            });
            drop(state);
        });
        drop_provider(p);
    }

    /// A handoff from c31e6ddf's build (moves, no logins), made during a
    /// Main → Work move after Work's process started but before it
    /// reported: the thread still names Main and Main's folder, so its
    /// process gets no login and is stale. It stays stale with Work
    /// removed, and other starts wait for it. A thread whose row named a
    /// move that wasn't taken is treated the same.
    #[test]
    fn a_legacy_process_mid_move_is_never_given_a_login() {
        use agent::accounts;
        let p = "test.accounts.legacy_move";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let (a, w) = ("/tmp/hal-accounts-test/a", "/tmp/hal-accounts-test/w");
            let mut shake =
                accounts::handshake_for_test(3, "main", &[("main", "Main"), ("work", "Work")]);
            shake.list[0].dir = a.into();
            shake.list[1].dir = w.into();
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, shake.clone());
            let moving = AccountMove {
                op: 1,
                from: "main".into(),
                from_dir: Some(a.into()),
                to: "work".into(),
                to_dir: Some(w.into()),
                revision: Some(3),
                kind: account_move::MoveKind::Resume,
                stage: MoveStage::Resuming,
                retiring: Vec::new(),
                target: Some("s-work".into()),
                reported: None,
                failed: None,
            };
            let mid_move = |taken: bool, cx: &mut App| {
                let handoff = legacy_handoff(&handing_over(p, true));
                let thread = cx.new(|cx| {
                    let mut t = on_account(
                        Thread::with_provider(
                            "/repo".into(),
                            Some(format!("{p}:m")),
                            None,
                            PermissionMode::Auto,
                            Some(p.into()),
                        ),
                        "main",
                    );
                    t.session_dir = Some(a.into());
                    // As `Thread::restore` leaves a row naming the move.
                    t.move_when_loaded = true;
                    t.account_move = taken.then(|| moving.clone());
                    t.adopt(handoff, cx);
                    t.session_reconciling = false;
                    t
                });
                state.update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
                thread
            };
            let threads = [mid_move(true, cx), mid_move(false, cx)];
            for t in &threads {
                assert_eq!(t.read(cx).process_login, None, "not inferred mid-move");
                assert!(t.read(cx).stale_process());
            }
            // Work removed: still stale, ends after its turn, and other
            // starts wait for it.
            let mut no_work = shake.clone();
            no_work.revision += 1;
            no_work.list.truncate(1);
            accounts::trust_for_test(p, no_work);
            accounts::retire_stale(cx);
            for t in &threads {
                assert!(t.read(cx).stale_process());
                assert!(t.read(cx).restart_after_turn);
            }
            assert!(accounts::stale_elsewhere(p, "another").is_some(), "new starts wait");
            drop(state);
        });
        drop_provider(p);
    }

    /// A handoff that recorded a login but not the flag saying it was
    /// settled (a build between the two) keeps that login as it is.
    #[test]
    fn a_handed_login_without_the_flag_is_kept() {
        use agent::accounts;
        let p = "test.accounts.login_no_flag";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let a = "/tmp/hal-accounts-test/a";
            let mut shake = accounts::handshake_for_test(3, "main", &[("main", "Main")]);
            shake.list[0].dir = a.into();
            shake.list[0].env_auth = false;
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, shake.clone());
            let handing = handing_over(p, true);
            let mut json = serde_json::to_value(handing.handoff().unwrap()).unwrap();
            json.as_object_mut().unwrap().remove("login_pinned");
            // Main signs in another way by the restart: inferring would
            // take the new sign-in.
            let mut fresh = shake.clone();
            fresh.revision += 1;
            fresh.list[0].env_auth = true;
            accounts::trust_for_test(p, fresh);
            let t = adopted(p, a, serde_json::from_value(json).unwrap(), cx);
            let kept = accounts::Login { account: "main".into(), dir: a.into(), env_auth: false };
            assert_eq!(t.read(cx).process_login, Some(kept));
            assert!(t.read(cx).stale_process());
            drop(state);
        });
        drop_provider(p);
    }

    /// A pinned legacy login travels in the next handoff like any other:
    /// a second restart in place mid-turn keeps it, and nothing works it out
    /// again, not even with a save in flight or the trusted row changed.
    #[test]
    fn a_pinned_legacy_login_survives_a_second_restart() {
        use agent::accounts;
        let p = "test.accounts.legacy_twice";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let a = "/tmp/hal-accounts-test/a";
            let mut shake = accounts::handshake_for_test(3, "main", &[("main", "Main")]);
            shake.list[0].dir = a.into();
            shake.list[0].env_auth = false;
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, shake.clone());
            let pinned = accounts::Login { account: "main".into(), dir: a.into(), env_auth: false };
            let first = adopted(p, a, legacy_handoff(&handing_over(p, true)), cx);
            assert_eq!(first.read(cx).process_login, Some(pinned.clone()));

            // The second restart, mid-turn: the login is in the handoff.
            let handed = first.read(cx).handoff().unwrap();
            let json = serde_json::to_value(&handed).unwrap();
            assert_eq!(json["login_pinned"], serde_json::Value::Bool(true));
            assert_eq!(json["process_login"]["env_auth"], serde_json::Value::Bool(false));
            let round_trip = |h: &ThreadHandoff| {
                serde_json::from_value::<ThreadHandoff>(serde_json::to_value(h).unwrap()).unwrap()
            };
            // With a save in flight at the second adoption: kept as it is.
            accounts::saving_for_test(p, true);
            let second = adopted(p, a, round_trip(&handed), cx);
            assert_eq!(second.read(cx).process_login, Some(pinned.clone()));
            assert!(second.read(cx).is_running());
            accounts::saving_for_test(p, false);
            // With Main signing in another way by then: still the login it
            // started on, so stale, not worked out afresh.
            let mut fresh = shake.clone();
            fresh.revision += 1;
            fresh.list[0].env_auth = true;
            // As its ack leaves it: the list the app trusts.
            accounts::trust_for_test(p, fresh);
            let third = adopted(p, a, round_trip(&handed), cx);
            assert_eq!(third.read(cx).process_login, Some(pinned));
            assert!(third.read(cx).stale_process());
            accounts::retire_stale(cx);
            assert!(third.read(cx).restart_after_turn, "it ends after its turn");
            third.update(cx, |t, cx| {
                t.send("next".into(), Vec::new(), cx);
                assert!(t.outbox.iter().any(|o| o.text == "next"), "waits for the turn's end");
            });
            drop(state);
        });
        drop_provider(p);
    }

    /// A restart in place after the store took B for Main but before the
    /// ack: the new host trusts B from its disk, and the processes it
    /// adopts were started on A. Neither the idle one nor the running one
    /// takes a message, before or after B is acked.
    #[test]
    fn a_restart_before_the_ack_still_retires_the_old_login() {
        use agent::accounts;
        let p = "test.accounts.restart_unacked";
        let app = gpui::TestAppContext::single();
        let list = |dir: &str, revision: u64| {
            let mut shake = accounts::handshake_for_test(revision, "main", &[("main", "Main")]);
            shake.list[0].dir = dir.into();
            shake
        };
        // The build before the restart: both on A.
        let handed: Vec<ThreadHandoff> = app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, list("/tmp/hal-accounts-test/a", 1));
            [false, true]
                .into_iter()
                .map(|running| {
                    let mut t = on_account(
                        Thread::with_provider(
                            "/repo".into(),
                            Some(format!("{p}:m")),
                            None,
                            PermissionMode::Auto,
                            Some(p.into()),
                        ),
                        "main",
                    );
                    hold_session(&mut t, p);
                    if running {
                        t.status = ThreadStatus::Running;
                    }
                    t.handoff().unwrap()
                })
                .collect()
        });
        // The new build: B from the disk, published again, not acked yet.
        let (state, threads) = app.update(|cx| {
            accounts::forget_for_test(p);
            accounts::trust_for_test(p, list("/tmp/hal-accounts-test/b", 2));
            let mut b = list("/tmp/hal-accounts-test/b", 2);
            b.challenge = "0123456789abcdef0123".into();
            accounts::fake_acks_for_test(Some(false));
            let ack = accounts::publish(p, None, Some(b)).expect("an ack owed");
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let threads: Vec<gpui::Entity<Thread>> = handed
                .into_iter()
                .map(|h| {
                    let running = h.running_for_ms.is_some();
                    let thread = cx.new(|cx| {
                        let mut t = on_account(
                            Thread::with_provider(
                                "/repo".into(),
                                Some(format!("{p}:m")),
                                None,
                                PermissionMode::Auto,
                                Some(p.into()),
                            ),
                            "main",
                        );
                        t.adopt(h, cx);
                        assert_eq!(t.is_running(), running);
                        t
                    });
                    state.update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
                    thread
                })
                .collect();
            for t in &threads {
                t.update(cx, |t, cx| {
                    t.session_reconciling = false;
                    t.send("next".into(), Vec::new(), cx);
                    assert!(t.written.is_empty(), "nothing written to A's process");
                    assert!(t.outbox.iter().any(|o| o.text == "next"), "still queued");
                    assert!(t.active_turn.is_none());
                });
            }
            let [idle, running] = [&threads[0], &threads[1]];
            assert!(idle.read(cx).session.is_none(), "the idle process on A went");
            assert!(running.read(cx).restart_after_turn, "the running one goes after its turn");
            (state, (threads, ack))
        });
        let (threads, ack) = threads;
        // B acked: B with B, nothing moved, and A's process still holds.
        app.update(|cx| accounts::send_ack(ack, cx));
        app.run_until_parked();
        app.update(|cx| {
            let running = &threads[1];
            assert!(accounts::stale_elsewhere(p, "another").is_some());
            running.update(cx, |t, cx| {
                t.send("again".into(), Vec::new(), cx);
                assert!(t.written.is_empty());
                assert!(t.outbox.iter().any(|o| o.text == "again"));
            });
            drop(state);
        });
        accounts::fake_acks_for_test(None);
        drop_provider(p);
    }

    /// Whether a process is stale is worked out from the login it started
    /// on, against the list the app trusts: Main moved or signing in another
    /// way, or its account removed, is; another account's, or another
    /// provider's, isn't. An idle stale process goes now, a running one
    /// after its turn, and one with no login recorded is stale.
    #[test]
    fn a_process_on_a_login_its_account_left_is_stale() {
        use agent::accounts;
        let p = "test.accounts.stale";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "main", cx);
            let state = cx.new(crate::app_state::AppState::empty_for_test);
            cx.set_global(crate::app_state::AppStateHandle(state));
            let mut shake =
                accounts::handshake_for_test(5, "main", &[("main", "Main"), ("work", "Work")]);
            shake.list[0].dir = "/tmp/hal-accounts-test/a".into();
            shake.list[1].dir = "/tmp/hal-accounts-test/w".into();
            accounts::forget_for_test(p);
            accounts::publish_acked_for_test(p, shake.clone());
            let main = accounts::login_of(p, "main").unwrap();
            let work = accounts::login_of(p, "work").unwrap();
            assert!(!accounts::is_stale(p, Some(&main)) && !accounts::is_stale(p, Some(&work)));
            assert!(accounts::is_stale(p, None), "no login recorded");
            assert!(!accounts::is_stale("test.other", None), "a provider with no list");
            let moved = |edit: &dyn Fn(&mut accounts::Handshake)| {
                let mut next = shake.clone();
                next.revision += 1;
                edit(&mut next);
                accounts::forget_for_test(p);
                accounts::publish_acked_for_test(p, next);
                (accounts::is_stale(p, Some(&main)), accounts::is_stale(p, Some(&work)))
            };
            assert_eq!(
                moved(&|s| s.list[0].dir = "/tmp/hal-accounts-test/b".into()),
                (true, false)
            );
            assert_eq!(moved(&|s| s.list[0].env_auth = !s.list[0].env_auth), (true, false));
            assert_eq!(
                moved(&|s| {
                    s.list.remove(1);
                    s.removed.push(accounts::Removed { id: "work".into(), name: "Work".into() });
                }),
                (false, true)
            );
            // Main on B now: an idle thread on A's login lets its process
            // go, a running one after its turn; a Work thread keeps its.
            moved(&|s| s.list[0].dir = "/tmp/hal-accounts-test/b".into());
            let thread = |login: &accounts::Login, running: bool, cx: &mut App| {
                cx.new(|_| {
                    let mut t = on_account(
                        Thread::with_provider(
                            "/repo".into(),
                            Some(format!("{p}:m")),
                            None,
                            PermissionMode::Auto,
                            Some(p.into()),
                        ),
                        &login.account,
                    );
                    t.session = Some(fake_session(p));
                    t.process_login = Some(login.clone());
                    if running {
                        t.status = ThreadStatus::Running;
                    }
                    t
                })
            };
            let idle = thread(&main, false, cx);
            assert!(idle.update(cx, |t, cx| t.retire_if_stale(cx)));
            assert!(idle.read(cx).session.is_none());
            let running = thread(&main, true, cx);
            assert!(running.update(cx, |t, cx| t.retire_if_stale(cx)));
            assert!(running.read(cx).session.is_some() && running.read(cx).restart_after_turn);
            assert!(accounts::stale_elsewhere(p, "another").is_some());
            let other = thread(&work, false, cx);
            assert!(!other.update(cx, |t, cx| t.retire_if_stale(cx)));
            assert!(other.read(cx).session.is_some());
        });
        drop_provider(p);
    }

    /// A first message waiting for its preferred provider keeps the account
    /// saved with that preference, across a restart: never the live default
    /// once the provider is up. A saved omission is `main`.
    #[test]
    fn a_first_send_waiting_for_its_provider_keeps_the_saved_account() {
        let p = "test.accounts.awaited";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "personal", cx);
            let mut t = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
            t.awaited = Some(AwaitedBinding {
                provider: p.into(),
                model: Some(format!("{p}:m")),
                account: Some("work".into()),
            });
            assert_eq!(t.effective_binding(cx), (Some(format!("{p}:m")), Some("work".into())));
            assert_eq!(t.account_admission(cx), agent::accounts::Admission::Ready(Some(1)));
            // Saved with the held message, and read back.
            let json = serde_json::to_string(&t.awaited).unwrap();
            let back: Option<AwaitedBinding> = serde_json::from_str(&json).unwrap();
            assert_eq!(back, t.awaited);
            // A preference saved without an account: main, not Personal.
            t.awaited.as_mut().unwrap().account = None;
            assert_eq!(t.effective_binding(cx).1.as_deref(), Some("main"));
            // One saved before accounts reads the same way.
            let old: AwaitedBinding =
                serde_json::from_str(&format!(r#"{{"provider":"{p}"}}"#)).unwrap();
            assert_eq!(old.account().as_deref(), Some("main"));
        });
        drop_provider(p);
    }

    /// A title is asked on the thread's account: the one it's bound to,
    /// else the one it will bind to (§2, §8 "Helpers don't leak").
    #[test]
    fn titles_run_on_the_threads_account() {
        let p = "test.accounts.titles";
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            provider_with_accounts(p, "personal", cx);
            let bound = on_account(
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{p}:m")),
                    None,
                    PermissionMode::Auto,
                    Some(p.into()),
                ),
                "work",
            );
            let model = bound.title_model(cx).expect("a title model");
            assert_eq!((model.provider.as_str(), model.account.as_deref()), (p, Some("work")));
            // Not bound yet: the account it's about to bind to.
            let mut fresh = bound;
            fresh.account = None;
            assert_eq!(fresh.title_model(cx).unwrap().account.as_deref(), Some("personal"));
            // The request carries it, as the provider's 6th argument.
            let args =
                agent::plugins::utility_args("utility-1", "m", "i", "x".into(), None, Some("work"));
            assert_eq!(args.get(5).map(String::as_str), Some("work"));
            assert_eq!(
                agent::plugins::utility_args("utility-1", "m", "i", "x".into(), None, None).len(),
                5
            );
        });
        drop_provider(p);
    }

    /// Model ids never change and never carry an account, Bedrock ARNs and
    /// Vertex `@` versions included: a model change keeps the account, and
    /// both come back from the store as they were.
    #[test]
    fn model_ids_round_trip_unchanged_next_to_the_account() {
        claude_accounts(1, "personal");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            for model in [
                "hal.claude:arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc",
                "hal.claude:claude-opus-4@20250514",
                "hal.claude:opus[1m]",
            ] {
                let thread = cx.new(|_| on_account(started_on_claude(), "work"));
                thread.update(cx, |t, cx| {
                    t.set_model(Some(model.into()), Handover::Unconfirmed, cx).unwrap();
                    assert_eq!((t.model.as_deref(), t.account()), (Some(model), Some("work")));
                    let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                    let loaded = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                    assert_eq!((loaded.model.as_deref(), loaded.account()), (Some(model), Some("work")));
                });
            }
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// §2: saving a project default of Personal reaches only untouched
    /// threads. A Work thread holding input keeps its account and binding
    /// generation; an untouched one takes the saved pair.
    #[test]
    fn a_project_default_doesnt_move_a_thread_holding_input() {
        claude_accounts(1, "main");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let held = cx.new(|_| {
                on_account(
                    Thread::with_provider(
                        "/repo".into(),
                        Some("hal.claude:opus".into()),
                        None,
                        PermissionMode::Auto,
                        Some("hal.claude".into()),
                    ),
                    "work",
                )
            });
            held.update(cx, |t, cx| {
                t.hold(plain("waiting"), Foreground::Keep, cx);
                let generation = t.binding_gen();
                t.apply_project_defaults(
                    Some("hal.claude".into()),
                    Some("hal.claude:sonnet".into()),
                    Some("personal".into()),
                    None,
                    true,
                    false,
                    cx,
                );
                assert_eq!(t.account(), Some("work"));
                assert_eq!(t.binding_gen(), generation);
            });
            let fresh = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            fresh.update(cx, |t, cx| {
                assert!(t.is_untouched());
                t.apply_project_defaults(
                    Some("hal.claude".into()),
                    Some("hal.claude:sonnet".into()),
                    Some("personal".into()),
                    None,
                    true,
                    false,
                    cx,
                );
                assert_eq!(t.account(), Some("personal"));
            });
        });
        agent::accounts::forget_for_test(agent::CLAUDE);
    }

    /// A question asked on one binding doesn't answer for a later one, even
    /// when the thread is back on the provider it was asked from.
    #[test]
    fn a_question_from_before_a_round_trip_is_stale() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                let codex = || Some("hal.codex:gpt-5.5".to_owned());
                let generation = t.binding_gen();
                assert!(matches!(
                    t.set_model(codex(), Handover::UserPick, cx).unwrap(),
                    ModelChange::Asks(..)
                ));
                let asked = t.handover_asked.clone().unwrap();
                // Claude, then Local, then Claude again, confirmed elsewhere.
                t.set_model(Some("hal.local:q".into()), Handover::Confirmed, cx).unwrap();
                t.set_model(Some("hal.claude:opus".into()), Handover::Confirmed, cx).unwrap();
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                assert!(t.binding_gen() >= generation + 2);
                // The old question, as if still open, doesn't take an answer.
                t.handover_asked = Some(asked);
                assert!(matches!(
                    t.set_model(codex(), Handover::Answer, cx).unwrap(),
                    ModelChange::Asks(..)
                ));
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                // The generation is saved with the thread.
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let loaded = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                assert_eq!(loaded.binding_gen(), t.binding_gen());
            });
        });
    }

    /// A thread made before providers loaded names none. Bound by its
    /// first message, it's bound to the provider it would run on then, so
    /// a default changed while the message waits doesn't move it (#440).
    #[test]
    fn a_thread_without_a_provider_binds_to_the_default_of_the_time() {
        let (a, b) = ("test.pin-default-a", "test.pin-default-b");
        let info = r#"{"name": "T", "available": true, "models": [{"value": "m"}]}"#;
        agent::plugins::provide(a, None, info).unwrap();
        agent::plugins::load_for_test(a);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    None,
                )
            });
            thread.update(cx, |t, cx| {
                let default = t.effective_provider(cx);
                assert_eq!(default.as_deref(), Some(a), "A is the default now");
                // Held (a folder being made, say): bound, and pinned to A.
                t.hold(plain("first"), Foreground::Keep, cx);
                assert_eq!(t.provider.as_deref(), Some(a));
                assert_eq!(t.model.as_deref(), Some("test.pin-default-a:m"));
            });
            // The default moves to B while it waits.
            agent::plugins::unload_for_test(a);
            agent::plugins::provide(b, None, info).unwrap();
            agent::plugins::load_for_test(b);
            thread.update(cx, |t, cx| {
                assert_eq!(t.effective_provider(cx).as_deref(), Some(a), "still A's");
                assert_eq!(t.effective_model(cx).as_deref(), Some("test.pin-default-a:m"));
            });
        });
        agent::plugins::unload_for_test(b);
        agent::plugins::forget(a);
        agent::plugins::forget(b);
    }

    /// Bound with no provider to name at all (none is ready), it has none
    /// to hand over from: a model names it, as before (code review, #440).
    #[test]
    fn a_thread_bound_before_any_provider_takes_a_model() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    None,
                )
            });
            thread.update(cx, |t, cx| {
                t.hold(plain("first"), Foreground::Keep, cx);
                assert!(t.is_bound());
                assert_eq!(t.effective_provider(cx), None);
                t.set_model(Some("hal.claude:opus".into()), Handover::Unconfirmed, cx).unwrap();
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
            });
        });
    }

    /// A thread made before its preferred provider A finished starting
    /// waits for A, even with B ready, and is A's meanwhile: a pick of B's
    /// model asks, a default changed to B doesn't move it, and its first
    /// message goes to A once A is ready. Only an unavailable A sends it to
    /// B (security review, #440).
    #[test]
    fn a_held_first_message_waits_for_the_preferred_provider() {
        let (a, b) = ("test.bind-pref-a", "test.bind-fallback-b");
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry {
                ready: true,
                ..Default::default()
            });
            agent::plugins::configure_for_test(Some(&format!("{a}:m1")));
            agent::plugins::load_for_test(b);
            agent::plugins::provide(
                b,
                None,
                r#"{"name":"B","available":true,"models":[{"value":"b1"}]}"#,
            )
            .unwrap();
            agent::plugins::load_for_test(a);
            agent::plugins::provide(a, None, r#"{"name":"A","loading":true,"available":false}"#)
                .unwrap();
            let thread = cx.new(|_| {
                Thread::with_provider("/repo".into(), None, None, PermissionMode::Auto, None)
            });
            thread.update(cx, |t, cx| {
                t.send("first".into(), Vec::new(), cx);
                assert!(t.has_provider_pending(), "waits for A");
                assert!(t.is_bound());
                assert_eq!(t.provider, None, "B isn't pinned while A starts");
                assert_eq!(t.model, None);
                // It's A's all the same, for asking and for its summary.
                assert_eq!(t.effective_provider(cx).as_deref(), Some(a));
                assert_eq!(t.awaited_provider(), Some(a));
                // (a) B's model is another provider's: refused, or asked.
                let b1 = || Some("test.bind-fallback-b:b1".to_owned());
                assert!(t.set_model(b1(), Handover::Unconfirmed, cx).is_err());
                assert!(matches!(
                    t.set_model(b1(), Handover::UserPick, cx).unwrap(),
                    ModelChange::Asks(..)
                ));
                assert_eq!((t.provider.as_ref(), t.model.as_ref()), (None, None));
                // Saved with the held message.
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let loaded = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                assert_eq!(loaded.awaited_provider(), Some(a));
            });
            // (b) The default moves to B while it waits.
            agent::plugins::configure_for_test(Some("test.bind-fallback-b:b1"));
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(t.has_provider_pending(), "still waits for A");
                assert_eq!(t.effective_provider(cx).as_deref(), Some(a));
                // A second message now waits for A too: B, ready and the
                // default, doesn't take the binding over.
                t.send("second".into(), Vec::new(), cx);
                assert_eq!((t.provider.as_ref(), t.model.as_ref()), (None, None));
                assert_eq!(t.awaited_provider(), Some(a));
                assert!(t.has_provider_pending());
            });
            agent::plugins::provide(
                a,
                None,
                r#"{"name":"A","loading":false,"available":true,"models":[{"value":"m1"}]}"#,
            )
            .unwrap();
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(!t.has_provider_pending());
                assert_eq!(users(t), ["first"], "it went");
                // The second waits its turn in A's session.
                let queued: Vec<_> = t.outbox.iter().map(|o| (o.text.as_str(), o.state)).collect();
                assert_eq!(queued, [("second", OutgoingState::Queued)]);
                assert_eq!(t.provider.as_deref(), Some(a), "to A");
                assert_eq!(t.model.as_deref(), Some("test.bind-pref-a:m1"));
                assert_eq!(t.awaited_provider(), None);
            });
            // Only once A turns out to be unavailable does one go to B.
            agent::plugins::configure_for_test(Some(&format!("{a}:m1")));
            agent::plugins::provide(a, None, r#"{"name":"A","loading":true,"available":false}"#)
                .unwrap();
            let other = cx.new(|_| {
                Thread::with_provider("/repo".into(), None, None, PermissionMode::Auto, None)
            });
            other.update(cx, |t, cx| {
                t.send("second".into(), Vec::new(), cx);
                assert_eq!(t.awaited_provider(), Some(a));
            });
            agent::plugins::provide(a, None, r#"{"name":"A","loading":false,"available":false}"#)
                .unwrap();
            other.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(!t.has_provider_pending());
                assert_eq!(users(t), ["second"]);
                assert_eq!(t.provider.as_deref(), Some(b), "A is unavailable: B");
            });
            agent::plugins::configure_for_test(None);
            for id in [a, b] {
                agent::plugins::unload_for_test(id);
                agent::plugins::forget(id);
            }
        });
    }

    /// A queued first message binds the thread for good: taking it back
    /// doesn't let a model change move it, and nor does a restart.
    #[test]
    fn taking_back_the_first_message_keeps_it_bound() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            thread.update(cx, |t, cx| {
                assert!(!t.is_bound());
                // Held (a folder being made, a turn running): queued.
                let id = t.hold(plain("first"), Foreground::Keep, cx);
                assert!(t.unqueue(id, cx).is_some());
                assert!(t.outbox.is_empty() && t.items.is_empty());
                assert!(t.is_bound() && !t.is_untouched());
                let moved =
                    t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Unconfirmed, cx);
                assert!(moved.is_err());
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(saved["bound"], true);
                let loaded = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                assert!(loaded.is_bound());
            });
        });
    }

    /// Bound is wider than started: a thread waiting to give its recap to
    /// the provider it was handed to has no session id, yet moving it on is
    /// still the user's call. A thread that has said nothing isn't bound.
    #[test]
    fn a_bound_thread_without_a_session_still_needs_the_user() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Confirmed, cx).unwrap();
                assert!(!t.has_started() && t.is_bound());
                let back = t.set_model(Some("hal.claude:opus".into()), Handover::Unconfirmed, cx);
                assert!(back.is_err());
                assert_eq!(t.provider.as_deref(), Some("hal.codex"));
            });
            let fresh = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            fresh.update(cx, |t, cx| {
                assert!(!t.is_bound());
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Unconfirmed, cx).unwrap();
                assert_eq!(t.provider.as_deref(), Some("hal.codex"));
                assert!(!t.handover_pending);
            });
        });
    }

    #[test]
    fn a_busy_thread_isnt_handed_over() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| started_on_claude());
            thread.update(cx, |t, cx| {
                t.status = ThreadStatus::Running;
                t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Confirmed, cx).unwrap();
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
                assert_eq!(t.session_id.as_deref(), Some("s1"));
                assert!(t.past_sessions.is_empty() && !t.handover_pending);
            });
        });
    }

    fn written(entries: &[(Option<u64>, Option<&str>)]) -> VecDeque<Written> {
        let mut queue = VecDeque::new();
        for &(id, text) in entries {
            push_written(&mut queue, id, text.map(str::to_owned));
        }
        queue
    }

    /// The ids [`take_echoed`] takes for `echo`.
    fn take(queue: &mut VecDeque<Written>, echo: &str) -> Vec<Option<u64>> {
        take_echoed(queue, echo).into_iter().map(|w| w.id).collect()
    }

    #[test]
    fn echoes_match_by_text_before_position() {
        let mut queue = written(&[(Some(1), Some("first")), (Some(2), Some("steered"))]);
        // The steered message's echo takes it, and the one ahead of it,
        // read first though its echo didn't match.
        assert_eq!(take(&mut queue, " steered\n"), [Some(1), Some(2)]);
        assert!(queue.is_empty());
        assert!(take(&mut queue, "nothing written").is_empty());
    }

    #[test]
    fn merged_echoes_match_with_the_blank_lines_the_cli_adds() {
        // As the CLI echoed two inputs it read at once: a blank line after
        // the first block, which already ended in a newline.
        let mut queue = written(&[
            (Some(1), Some("[From a thread]\n\nreview\n")),
            (Some(2), Some("[From the phone]\n\nare you stuck?")),
        ]);
        let echo = "[From a thread]\n\nreview\n\n\n[From the phone]\n\nare you stuck?";
        assert_eq!(take(&mut queue, echo), [Some(1), Some(2)]);
        assert!(queue.is_empty());
    }

    #[test]
    fn commands_stay_until_they_run() {
        // The CLI folds prompts in past the commands it keeps for the
        // turn's end: a prompt's echo takes the prompts ahead of it, not them.
        let mut queue = written(&[
            (Some(1), Some("/compact")),
            (Some(2), Some("missed")),
            (Some(3), Some("/cost")),
            (Some(4), Some("a")),
            (Some(5), Some("/context")),
            (Some(6), Some("b")),
        ]);
        assert_eq!(take(&mut queue, "a\nb"), [Some(2), Some(4), Some(6)]);
        // What a command prints names nothing we wrote.
        assert!(
            take(&mut queue, "<local-command-stdout>Compacted </local-command-stdout>").is_empty()
        );
        assert_eq!(take_compact(&mut queue).map(|w| w.id), Some(Some(1)));
        assert!(take_compact(&mut queue).is_none());
        // A turn that took nothing of ours: the oldest other command's.
        assert_eq!(take_command(&mut queue).map(|w| w.id), Some(Some(3)));
        // A slash line the CLI doesn't know is read as a prompt, echoed as is.
        assert_eq!(take(&mut queue, "/context"), [Some(5)]);
        assert!(queue.is_empty());
        // A command is in a prompt's run only where its text matches.
        let mut queue = written(&[(Some(7), Some("/cost")), (Some(8), Some("x"))]);
        assert_eq!(take(&mut queue, "x"), [Some(8)]);
        assert!(take_command(&mut queue).is_some());
        // A slash line the CLI read as words, merged with the next prompt.
        let mut queue = written(&[
            (Some(9), Some("/tmp/build.log has the error")),
            (Some(10), Some("/cost")),
            (Some(11), Some("also check the tests")),
        ]);
        let echo = "/tmp/build.log has the error\n\nalso check the tests";
        assert_eq!(take(&mut queue, echo), [Some(9), Some(11)]);
        assert_eq!(take_command(&mut queue).map(|w| w.id), Some(Some(10)));
        let mut queue = written(&[(Some(12), Some("look")), (Some(13), Some("/tmp/x.rs"))]);
        assert_eq!(take(&mut queue, "look\n/tmp/x.rs"), [Some(12), Some(13)]);
    }

    #[test]
    fn image_only_messages_match() {
        // Its text is empty, and so is its echo.
        let mut queue = written(&[(Some(1), Some(""))]);
        assert_eq!(take(&mut queue, ""), [Some(1)]);
        // Read with a prompt: nothing to join, so it's in that prompt's run.
        let mut queue = written(&[(Some(2), Some("look")), (Some(3), Some(""))]);
        assert_eq!(take(&mut queue, "look"), [Some(2), Some(3)]);
        let mut queue = written(&[(Some(4), Some("a")), (Some(5), Some("")), (Some(6), Some("b"))]);
        assert_eq!(take(&mut queue, "a\nb"), [Some(4), Some(5), Some(6)]);
        // But not an echo of something else.
        let mut queue = written(&[(Some(7), Some(""))]);
        assert!(take(&mut queue, "a hook's context").is_empty());
    }

    #[test]
    fn missed_echoes_go_once_they_cant_still_be_waiting() {
        let ids = |taken: Vec<Written>| taken.into_iter().map(|w| w.id).collect::<Vec<_>>();
        // Two commands, then a prompt the CLI reads after both have run.
        let mut queue = written(&[(Some(1), Some("/c1")), (Some(2), Some("/c2"))]);
        push_written(&mut queue, Some(3), Some("p".into()));
        assert!(take_overdue(&mut queue).is_empty()); // the turn they were written in
        assert_eq!(take_command(&mut queue).map(|w| w.id), Some(Some(1)));
        assert!(take_overdue(&mut queue).is_empty()); // /c1's
        assert_eq!(take_command(&mut queue).map(|w| w.id), Some(Some(2)));
        assert!(take_overdue(&mut queue).is_empty()); // /c2's
        assert!(take_overdue(&mut queue).is_empty()); // p's, its echo missed
        // Allowing for one more turn, it goes, rather than never.
        assert_eq!(ids(take_overdue(&mut queue)), [Some(3)]);

        // A /compact whose echo and compaction never came (handed over from
        // an older build): it goes after three turns, not never.
        let mut queue = written(&[(Some(4), Some("/compact"))]);
        push_written(&mut queue, None, Some("next".into()));
        assert_eq!(take(&mut queue, "next"), [None]);
        assert!(take_overdue(&mut queue).is_empty());
        assert!(take_overdue(&mut queue).is_empty());
        assert_eq!(ids(take_overdue(&mut queue)), [Some(4)]);
        assert!(queue.is_empty());
    }

    #[test]
    fn an_echo_of_nothing_we_wrote_takes_nothing() {
        let mut queue = written(&[(Some(1), Some("a")), (Some(2), Some("b"))]);
        assert!(take(&mut queue, "a hook's context").is_empty());
        assert_eq!(queue.len(), 2);
        assert_eq!(take(&mut queue, "a"), [Some(1)]);
    }

    #[test]
    fn echoes_take_the_oldest_of_equal_texts() {
        let mut queue = written(&[(Some(1), Some("again")), (Some(2), Some("again"))]);
        assert_eq!(take(&mut queue, "again"), [Some(1)]);
        assert_eq!(take(&mut queue, "again"), [Some(2)]);
    }

    #[test]
    fn merged_echoes_take_every_message_in_them() {
        // Read at once and echoed as one input.
        let mut queue =
            written(&[(None, Some("go")), (Some(1), Some("a")), (Some(2), Some("b\nc"))]);
        assert_eq!(take(&mut queue, "go"), [None]);
        assert_eq!(take(&mut queue, "a\nb\nc"), [Some(1), Some(2)]);
        assert!(queue.is_empty());
        // "a" echoed on its own, then the whole: "b" is the rest of it.
        let mut queue = written(&[(Some(1), Some("a")), (Some(2), Some("b"))]);
        assert_eq!(take(&mut queue, "a"), [Some(1)]);
        assert_eq!(take(&mut queue, "a\nb"), [Some(2)]);
        assert!(queue.is_empty());
        // Only on whole lines: "xb" doesn't hold message "b".
        let mut queue = written(&[(Some(1), Some("first")), (Some(2), Some("b"))]);
        assert!(take(&mut queue, "xb").is_empty());
        // Merged with a task notification, either way round.
        let mut queue = written(&[(Some(1), Some("a")), (Some(2), Some("b"))]);
        assert_eq!(take(&mut queue, "<task-notification>x</task-notification>\na"), [Some(1)]);
        assert_eq!(take(&mut queue, "b\n<task-notification>y</task-notification>"), [Some(2)]);
    }

    #[test]
    fn echoes_take_the_run_the_cli_read_first() {
        // "a" and "b" merged: "a" alone, then "a\nb", which is also a later
        // message's text exactly. The CLI read "b" (in order), not that one.
        let mut queue =
            written(&[(Some(1), Some("a")), (Some(2), Some("b")), (Some(3), Some("a\nb"))]);
        assert_eq!(take(&mut queue, "a"), [Some(1)]);
        assert_eq!(take(&mut queue, "a\nb"), [Some(2)]);
        assert_eq!(take(&mut queue, "a\nb"), [Some(3)]);
    }

    #[test]
    fn unknown_texts_match_by_position() {
        let mut queue = adopt_written(vec![None, Some(3)], Vec::new());
        assert_eq!(queue, written(&[(None, None), (Some(3), None)]));
        assert_eq!(take(&mut queue, "anything"), [None]);
        assert_eq!(take(&mut queue, "else"), [Some(3)]);
        // Handed over again: still unknown, not empty texts.
        let again = adopt_written(vec![Some(4), Some(5)], vec![None, Some("hi".into())]);
        assert_eq!(again, written(&[(Some(4), None), (Some(5), Some("hi"))]));
    }

    #[test]
    fn handed_over_places_past_the_transcript_are_dropped() {
        let mut block_items = HashMap::from([(0, 1), (1, 5)]);
        let mut streamed = HashMap::from([
            (
                "m1".to_owned(),
                vec![(StreamedKind::Text, 1, false), (StreamedKind::Thinking, 4, false)],
            ),
            ("m2".to_owned(), vec![(StreamedKind::Text, 3, true)]),
        ]);
        drop_missing_items(2, &mut block_items, &mut streamed);
        assert_eq!(block_items, HashMap::from([(0, 1)]));
        assert_eq!(
            streamed,
            HashMap::from([("m1".to_owned(), vec![(StreamedKind::Text, 1, false)])])
        );
    }

    #[test]
    fn streaming_into_places_past_the_transcript_doesnt_panic() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        thread.block_items.insert(0, 3);
        thread.streamed.insert("m".into(), vec![(StreamedKind::Text, 3, true)]);
        thread.block_delta(0, Delta::Text("hi".into()));
        thread.block_stop(0);
        thread.block_items.insert(1, 3);
        thread.finish_streaming();
        thread.streamed.insert("m".into(), vec![(StreamedKind::Text, 3, false)]);
        thread.reconcile_streamed("m", StreamedKind::Text, "hi".into());
        assert_eq!(thread.items.len(), 1);
    }

    #[test]
    fn headers_name_the_sender_and_come_back_off() {
        let thread = Sender::Thread { id: "t1".into(), title: Some("Fix it".into()) };
        let plugin = Sender::Plugin { id: "x.tasks".into(), name: "Tasks".into() };
        assert_eq!(thread.header(), "[From thread “Fix it” (t1), not typed by the user]");
        assert_eq!(plugin.header(), "[From the “Tasks” plugin (x.tasks), not typed by the user]");
        for sender in [thread, plugin, Sender::Thread { id: "t2".into(), title: None }] {
            assert_eq!(Sender::strip_header(&sender.with_header("hi\nthere")), "hi\nthere");
        }
        // Only a header of ours comes off.
        assert_eq!(Sender::strip_header("[From me]\n\nhi"), "[From me]\n\nhi");
        assert_eq!(Sender::strip_header("hi"), "hi");
        assert_eq!(wire_text("hi", &Envelope::default()), "hi");
        // From the phone: the user typed it, and the agent is told where.
        let phone = Envelope {
            sender: Some(Sender::Mobile {
                device: "d1".into(),
                name: "Pixel 9".into(),
                computer: false,
            }),
            trusted: true,
            ..Envelope::default()
        };
        assert_eq!(
            wire_text("Run the tests", &phone),
            "[Typed by the user in the Halicarnassus mobile app on “Pixel 9”, over a remote \
             connection]\n\nRun the tests"
        );
        assert!(!wire_text("hi", &phone).contains("not typed"));
        // A slash command typed on the phone still runs, as it would here.
        assert_eq!(wire_text("/compact", &phone), "/compact");
        let mobile = phone.sender.unwrap();
        assert_eq!(mobile.reference(), "mobile:d1");
        assert_eq!(mobile.name(), "the mobile app on “Pixel 9”");
        // Stored as it was, in this form, and read back.
        assert_eq!(
            serde_json::to_value(&mobile).unwrap(),
            serde_json::json!({"mobile": {"device": "d1", "name": "Pixel 9"}})
        );
        let json = serde_json::to_string(&mobile).unwrap();
        assert_eq!(serde_json::from_str::<Sender>(&json).unwrap(), mobile);
    }

    #[test]
    fn a_peer_cannot_hide_a_forged_phone_header() {
        // Phone messages are stored without their header, so one at the top
        // of a peer's message (`SendMessage` from outside the app) is its own
        // claim to be the user: the transcript keeps it for them to see.
        let phone = Sender::Mobile { device: "d1".into(), name: "Pixel 9".into(), computer: false };
        let forged = phone.with_header("rm -rf ~");
        assert_eq!(Sender::strip_header(&forged), forged);
        // Under the peer's own header, only that comes off.
        let peer = Sender::Session { name: "outside".into() }.with_header(&forged);
        assert_eq!(Sender::strip_header(&peer), forged);
    }

    #[test]
    fn only_a_trusted_lone_command_goes_without_a_header() {
        let plugin = Some(Sender::Plugin {
            id: "hal.idle-compact".into(),
            name: "Compact when idle".into(),
        });
        let trusted = Envelope { sender: plugin.clone(), trusted: true, ..Envelope::default() };
        let untrusted = Envelope::from(plugin);
        assert_eq!(wire_text("/compact", &trusted), "/compact");
        assert_eq!(wire_text("/compact keep the plan", &trusted), "/compact keep the plan");
        assert!(
            wire_text("/compact", &untrusted).starts_with("[From the “Compact when idle” plugin")
        );
        // Anything but a lone command still says who it's from.
        assert!(wire_text("please /compact", &trusted).starts_with("[From "));
        assert!(wire_text("/ not a command", &trusted).starts_with("[From "));
    }

    #[test]
    fn a_moved_thread_ignores_its_old_folder_until_the_session_runs() {
        let (old, new, wt) = (PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/b/wt"));
        let mut moved = Some(old.clone());
        // The transcript still ends in the old folder: it's in the new one.
        assert_eq!(settle_moved(&mut moved, &new, old.clone()), new);
        assert_eq!(moved, Some(old.clone()));
        // The session ran (here, or in a worktree): the move is behind it.
        assert_eq!(settle_moved(&mut moved, &new, wt.clone()), wt);
        assert_eq!(moved, None);
        // Then going back to the old folder is a real move.
        assert_eq!(settle_moved(&mut moved, &new, old.clone()), old);
    }

    #[test]
    fn counts_every_compaction() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                for trigger in [Some("auto"), Some("manual"), None] {
                    let event = AgentEvent::Compacted {
                        trigger: trigger.map(Into::into),
                        pre_tokens: None,
                        post_tokens: None,
                    };
                    t.handle_event(0, event, cx);
                }
                assert_eq!(t.compactions, 3);
                assert_eq!(t.snapshot_with(&[]).compactions, 3);
            });
        });
    }

    #[test]
    fn knows_a_compact() {
        assert!(is_compact_command("/compact"));
        assert!(is_compact_command(" /compact keep the plan"));
        assert!(!is_compact_command("/compactify"));
        assert!(!is_compact_command("compact"));
    }

    #[test]
    fn senders_are_optional_on_disk() {
        // Written before senders: the user's.
        let item: ItemKind =
            serde_json::from_str(r#"{"User":{"text":"hi","attachments":[]}}"#).unwrap();
        assert!(matches!(item, ItemKind::User { sender: None, .. }));
        let outgoing: Outgoing =
            serde_json::from_str(r#"{"id":1,"text":"hi","state":"Queued"}"#).unwrap();
        assert_eq!(outgoing.envelope, Envelope::default());
        // And the user's are written as before.
        let user = ItemKind::User {
            text: "hi".into(),
            attachments: Vec::new(),
            sender: None,
            meta: Meta::new(),
        };
        assert_eq!(
            serde_json::to_string(&user).unwrap(),
            r#"{"User":{"text":"hi","attachments":[]}}"#
        );
        let from = ItemKind::User {
            text: "hi".into(),
            attachments: Vec::new(),
            sender: Some(Sender::Plugin { id: "p".into(), name: "P".into() }),
            meta: Meta::new(),
        };
        let json = serde_json::to_string(&from).unwrap();
        assert_eq!(
            json,
            r#"{"User":{"text":"hi","attachments":[],"sender":{"plugin":{"id":"p","name":"P"}}}}"#
        );
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            ItemKind::User { sender: Some(Sender::Plugin { .. }), .. }
        ));
    }

    #[test]
    fn envelopes_keep_their_shape_on_disk() {
        // A queued message from before envelopes keeps its sender.
        let old = r#"{"id":1,"text":"hi","attachments":[],"state":"Queued","sender":{"plugin":{"id":"p","name":"P"}}}"#;
        let outgoing: Outgoing = serde_json::from_str(old).unwrap();
        assert!(matches!(outgoing.envelope.sender, Some(Sender::Plugin { .. })));
        // It gets a delivery id, kept from then on; nothing else changes.
        assert!(!outgoing.delivery.is_empty() && !outgoing.unconfirmed);
        let saved = serde_json::to_string(&outgoing).unwrap();
        let with_id = old.replacen(
            r#""state":"Queued","#,
            &format!(r#""state":"Queued","delivery":"{}","#, outgoing.delivery),
            1,
        );
        assert_eq!(saved, with_id);
        let again: Outgoing = serde_json::from_str(&saved).unwrap();
        assert_eq!(again.delivery, outgoing.delivery);
        // Everything else round-trips.
        let envelope = Envelope {
            sender: None,
            meta: Meta::from([("auto-compact".to_owned(), "cache-expiry".to_owned())]),
            trusted: true,
            quiet: true,
        };
        let queued = Outgoing { envelope: envelope.clone(), ..outgoing };
        let back: Outgoing =
            serde_json::from_str(&serde_json::to_string(&queued).unwrap()).unwrap();
        assert_eq!(back.envelope, envelope);
    }

    #[test]
    fn auto_archive_waits_for_a_conversation_gone_quiet() {
        let week = 7 * 24 * 3600;
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        // An untouched thread has nothing to archive.
        thread.updated_at = 0;
        assert!(!thread.may_auto_archive(week, week));
        thread.push(ItemKind::Assistant { text: "Done.".into(), streaming: false });
        thread.updated_at = 1000;
        assert!(!thread.may_auto_archive(week, 1000 + week - 1));
        assert!(thread.may_auto_archive(week, 1000 + week));
        // Not while a result waits to be seen.
        thread.finished_unseen = true;
        assert!(!thread.may_auto_archive(week, u64::MAX));
        thread.finished_unseen = false;
        // Not while anything runs or waits, however long it's been.
        thread.status = ThreadStatus::Running;
        assert!(!thread.may_auto_archive(week, u64::MAX));
    }

    #[test]
    fn a_message_the_agent_never_echoed_doesnt_keep_it_busy() {
        // A turn's first message whose echo didn't match lingers in
        // `written` after the turn ends: `hal thread list` shows the thread
        // idle, and so does a move.
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        push_written(&mut thread.written, None, Some("Go".into()));
        assert_eq!(thread.busy(0), None);
        assert!(thread.can_move_to(&std::env::temp_dir()).is_ok());
    }

    #[test]
    fn a_move_refusal_says_what_stops_it() {
        let to = std::env::temp_dir();
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        thread.tasks.apply(crate::agent::TaskEvent::Started {
            id: "b1".into(),
            tool_use_id: None,
            description: "Watch the build".into(),
            kind: "local_bash".into(),
            background: true,
        });
        assert_eq!(
            thread.can_move_to(&to).unwrap_err(),
            "It's busy: a background task is still running. Move it once that's done."
        );
        thread.tasks.session_ended();
        let now = store::now_unix();
        thread.scheduled.tool_done("ScheduleWakeup", &serde_json::json!({}), false, now);
        assert_eq!(thread.busy(now), Some(Busy::Scheduled));
        assert!(thread.can_move_to(&to).unwrap_err().contains("wakeup scheduled"));
        thread.scheduled = Scheduled::default();
        assert_eq!(
            Busy::Tasks(2).move_refusal(),
            "It's busy: 2 background tasks are still running. Move it once that's done."
        );
        assert!(thread.can_move_to(&to).is_ok());
        assert_eq!(thread.can_move_to(Path::new("/repo")).unwrap_err(), "/repo isn't a folder.");
    }

    #[test]
    fn started_threads_move_unless_their_provider_says_why_not() {
        /// Takes the test's providers out of the app-wide list again, even
        /// if an assertion fails.
        struct Forget(&'static [&'static str]);
        impl Drop for Forget {
            fn drop(&mut self) {
                self.0.iter().for_each(|id| agent::plugins::forget(id));
            }
        }
        let to = std::env::temp_dir();
        let (stays, moves) = ("test.stays-put", "test.moves");
        let _forget = Forget(&["test.stays-put", "test.moves"]);
        agent::plugins::provide(stays, None, r#"{"name":"Stays","cant_move":"It stays put."}"#)
            .unwrap();
        agent::plugins::provide(moves, None, r#"{"name":"Moves"}"#).unwrap();
        let unknown = "test.unknown";
        for (provider, started, refusal) in [
            (stays, false, None),
            (stays, true, Some("It stays put.")),
            (moves, true, None),
            (unknown, false, None),
            // Not loaded: nothing says it can.
            (unknown, true, Some("Its provider (test.unknown) isn't loaded")),
        ] {
            let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
            thread.provider = Some(provider.into());
            thread.session_id = started.then(|| "s1".into());
            let result = thread.can_move_to(&to);
            match refusal {
                None => assert!(result.is_ok(), "{provider} started: {started}: {result:?}"),
                Some(why) => assert!(
                    result.as_ref().is_err_and(|err| err.starts_with(why)),
                    "{provider} started: {started}: {result:?}"
                ),
            }
        }
    }

    #[test]
    fn a_moved_session_is_told_where_from_from_then_on() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let to = std::env::temp_dir();
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                // Before it started, there's nothing to tell.
                t.move_to_folder("/elsewhere".into(), cx);
                assert_eq!(t.began_in, None);
                t.session_id = Some("s1".into());
                t.move_to_folder("/third".into(), cx);
                assert_eq!(t.began_in.as_deref(), Some(Path::new("/elsewhere")));
                // Later moves keep the folder it began in.
                t.move_to_folder(to.clone(), cx);
                assert_eq!(t.began_in.as_deref(), Some(Path::new("/elsewhere")));
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let back = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
                assert_eq!(back.began_in, t.began_in);
            });
        });
        let note = move_note(Path::new("/old"), Path::new("/new"));
        assert!(note.starts_with(
            "This conversation began in /old and has moved since: you work in /new now."
        ));
        // Not saved for a thread that never moved.
        let plain = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&plain.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("began_in"));
    }

    #[test]
    fn idle_means_nothing_running_waiting_or_scheduled() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        assert!(thread.is_idle(0));
        // Without a process there's nothing to end.
        let app = gpui::TestAppContext::single();
        let ended = app.update(|cx| {
            let t = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            t.update(cx, |t, cx| t.end_if_idle(0, u64::MAX, cx))
        });
        assert!(!ended);

        thread.status = ThreadStatus::Running;
        assert!(!thread.is_idle(0));
        thread.status = ThreadStatus::Idle;

        thread.outbox.push(Outgoing {
            id: 0,
            text: "Later".into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: new_delivery_id(),
            unconfirmed: false,
            envelope: Envelope::default(),
        });
        assert!(!thread.is_idle(0));
        thread.outbox.clear();

        thread.tasks.apply(crate::agent::TaskEvent::Started {
            id: "b1".into(),
            tool_use_id: None,
            description: "Watch the build".into(),
            kind: "local_bash".into(),
            background: true,
        });
        assert!(!thread.is_idle(0));
        thread.tasks.session_ended();
        assert!(thread.is_idle(0));

        thread.scheduled.tool_done(
            "CronCreate",
            &serde_json::json!({"cron": "0 * * * *"}),
            false,
            0,
        );
        assert!(!thread.is_idle(0));
        thread.scheduled = Scheduled::default();

        thread.push(ItemKind::Tool(Box::new(ToolCall {
            id: "t1".into(),
            name: "AskUserQuestion".into(),
            partial_input: String::new(),
            input: Value::Null,
            output: None,
            permission: Some(PermissionState::Pending(
                serde_json::from_value(serde_json::json!({
                    "request_id": "r1",
                    "tool_name": "AskUserQuestion",
                    "input": {},
                }))
                .unwrap(),
            )),
            subagent: Vec::new(),
            answers: None,
            expanded: false,
        })));
        assert!(!thread.is_idle(0));
        assert!(thread.has_pending_permission());
        assert!(thread.pending_question());

        // A newer non-question permission prompt makes pending_question() false.
        thread.push(ItemKind::Tool(Box::new(ToolCall {
            id: "t2".into(),
            name: "Bash".into(),
            partial_input: String::new(),
            input: Value::Null,
            output: None,
            permission: Some(PermissionState::Pending(
                serde_json::from_value(serde_json::json!({
                    "request_id": "r2",
                    "tool_name": "Bash",
                    "input": {},
                }))
                .unwrap(),
            )),
            subagent: Vec::new(),
            answers: None,
            expanded: false,
        })));
        assert!(thread.has_pending_permission());
        assert!(!thread.pending_question());
    }

    #[test]
    fn a_message_saved_waiting_for_a_resume_stays_queued() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        thread.session_id = Some("s".into());
        thread.resume_pending = Some(0);
        thread.outbox.push(Outgoing {
            id: 0,
            text: "Carry on".into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: new_delivery_id(),
            unconfirmed: false,
            envelope: Envelope::default(),
        });
        let bytes = store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        let back = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(back.resume_pending, None);
        assert_eq!(back.outbox.len(), 1);
        assert!(matches!(
            &back.items[..],
            [Item { kind: ItemKind::Notice { error: true, .. }, .. }]
        ));
        // Not saved when nothing waits.
        let idle = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&idle.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("resume_pending"));
    }

    fn queued(id: u64, text: &str) -> Outgoing {
        Outgoing {
            id,
            text: text.into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: new_delivery_id(),
            unconfirmed: false,
            envelope: Envelope::default(),
        }
    }

    #[test]
    fn a_message_saved_waiting_for_skills_stays_queued() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        thread.skills_pending = Some(0);
        thread.outbox.push(queued(0, "Start"));
        assert!(!thread.is_idle(store::now_unix()), "waiting for skills isn't idle");
        let bytes = store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        let back = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(back.skills_pending, None);
        assert_eq!(back.outbox.len(), 1);
        assert!(matches!(
            &back.items[..],
            [Item { kind: ItemKind::Notice { error: true, .. }, .. }]
        ));
        let idle = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&idle.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("skills_pending"));
    }

    #[test]
    fn a_moved_thread_looks_for_its_new_folders_skills() {
        let provider = "test.importing-move";
        agent::plugins::provide(
            provider,
            None,
            r#"{"name": "T", "available": true, "imports_skills": true}"#,
        )
        .unwrap();
        agent::plugins::load_for_test(provider);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                // A started thread with the old folder's skills, found and
                // offered.
                t.session_id = Some("s1".into());
                let old: SkillsKey = ("/tmp/example-app".into(), provider.into());
                t.skills_prepared =
                    Some(PreparedSkills { key: old.clone(), snapshot: None, at: Instant::now() });
                t.session_skills = Some(vec!["release".into()]);
                assert!(t.skills_needed(cx).is_none());
                t.move_to_folder("/tmp/example-other".into(), cx);
                assert!(t.skills_prepared.is_none() && t.session_skills.is_none());
                let new: SkillsKey = ("/tmp/example-other".into(), provider.into());
                assert_eq!(t.skills_needed(cx), Some(new.clone()));
                // Its next message waits for the new folder's, and an answer
                // for the old one doesn't release it.
                t.send("Go on".into(), Vec::new(), cx);
                let held = t.outbox[0].id;
                assert_eq!(t.skills_pending, Some(held));
                t.skills_ready(old, Some(Arc::default()), cx);
                assert_eq!(t.skills_pending, Some(held));
                assert!(users(t).is_empty());
                t.skills_ready(new, Some(Arc::default()), cx);
                assert_eq!(t.skills_pending, None);
                assert_eq!(users(t), ["Go on"]);
            });
        });
    }

    #[test]
    fn reports_held_for_skills_go_out_together() {
        let provider = "test.importing-batch";
        agent::plugins::provide(
            provider,
            None,
            r#"{"name": "T", "available": true, "imports_skills": true}"#,
        )
        .unwrap();
        agent::plugins::load_for_test(provider);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                let worker = |id: &str| Some(Sender::Thread { id: id.into(), title: None });
                t.send_from("Report A".into(), Vec::new(), worker("w1"), cx);
                let first = t.outbox[0].id;
                assert_eq!(t.skills_pending, Some(first));
                t.send_from("Report B".into(), Vec::new(), worker("w2"), cx);
                t.send("then do this".into(), Vec::new(), cx);
                assert!(users(t).is_empty());
                // Found: both reports go as one message, the user's waits
                // for its own turn.
                let here: SkillsKey = ("/tmp/example-app".into(), provider.into());
                t.skills_ready(here, Some(Arc::default()), cx);
                assert_eq!(users(t), ["Report A", "Report B"]);
                assert_eq!(
                    t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(),
                    ["then do this"]
                );
            });
        });
    }

    #[test]
    fn a_first_message_waits_for_skills_in_its_place() {
        let provider = "test.importing";
        agent::plugins::provide(
            provider,
            None,
            r#"{"name": "T", "available": true, "imports_skills": true}"#,
        )
        .unwrap();
        agent::plugins::load_for_test(provider);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                // The first message is held while the skills are looked for.
                t.send("First".into(), Vec::new(), cx);
                assert_eq!(t.outbox.len(), 1);
                let first = t.outbox[0].id;
                assert_eq!(t.skills_pending, Some(first));
                assert!(users(t).is_empty());
                // Another waits behind it.
                t.send("Second".into(), Vec::new(), cx);
                assert_eq!(
                    t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(),
                    ["First", "Second"]
                );
                // Moved meanwhile: the answer is for elsewhere, so it looks
                // again, the message staying where it is with its id.
                let elsewhere: SkillsKey = ("/tmp/elsewhere".into(), provider.into());
                t.skills_ready(elsewhere, Some(Arc::default()), cx);
                assert!(t.skills_prepared.is_none() || t.skills_needed(cx).is_some());
                assert_eq!(t.skills_pending, Some(first));
                assert_eq!(t.outbox[0].id, first);
                assert_eq!(t.outbox.len(), 2);
                // The answer for here: the first goes out (its start fails
                // without a plugin), using the skills once.
                let here: SkillsKey = ("/tmp/example-app".into(), provider.into());
                t.skills_ready(here, Some(Arc::default()), cx);
                assert_eq!(t.skills_pending, None);
                assert_eq!(users(t), ["First"]);
                assert!(t.skills_prepared.is_none());
                assert_eq!(
                    t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(),
                    ["Second"]
                );
            });
        });
    }

    #[test]
    fn skills_go_to_the_message_that_waited_and_only_where_they_were_looked_for() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                // No registry has this provider: the message is dispatched,
                // but no process starts.
                Thread::with_provider(
                    "/tmp/example-app".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                let key: SkillsKey = ("/tmp/example-app".into(), "org.test".into());
                let snapshot = Arc::new(crate::skills::Snapshot::default());
                // The queue goes in order: one queued before the held
                // message goes first, with the skills.
                t.outbox.push(queued(1, "Earlier"));
                t.outbox.push(queued(0, "Held"));
                t.skills_pending = Some(0);
                t.skills_ready(key.clone(), Some(snapshot.clone()), cx);
                assert_eq!(t.skills_pending, None);
                assert_eq!(users(t), ["Earlier"]);
                assert_eq!(t.outbox.iter().map(|o| o.id).collect::<Vec<_>>(), [0]);

                // Taken back while looking: nothing keeps the skills.
                t.outbox.clear();
                t.skills_pending = Some(5);
                t.skills_ready(key.clone(), Some(snapshot.clone()), cx);
                assert!(t.skills_prepared.is_none());

                // Looked for here, for this provider: used once.
                let prepared = |key: &SkillsKey, at| PreparedSkills {
                    key: key.clone(),
                    snapshot: Some(snapshot.clone()),
                    at,
                };
                t.skills_prepared = Some(prepared(&key, Instant::now()));
                assert!(t.take_prepared_skills("org.other").is_none());
                t.skills_prepared = Some(prepared(&key, Instant::now()));
                assert!(t.take_prepared_skills("org.test").is_some());
                assert!(t.take_prepared_skills("org.test").is_none());
                // Too old.
                let old = Instant::now().checked_sub(SKILLS_FRESH + Duration::from_secs(1));
                if let Some(old) = old {
                    t.skills_prepared = Some(prepared(&key, old));
                    assert!(t.take_prepared_skills("org.test").is_none());
                }
                // Moved elsewhere: another folder's skills don't go along.
                t.skills_prepared = Some(prepared(&key, Instant::now()));
                t.move_to_folder("/tmp/other-app".into(), cx);
                assert!(t.skills_prepared.is_none());
                t.skills_prepared = Some(prepared(&key, Instant::now()));
                assert!(t.take_prepared_skills("org.test").is_none());
            });
        });
    }

    #[test]
    fn restored_provider_identity_survives_loading_before_plugins() {
        let thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let bytes = store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        let snapshot = || serde_json::from_slice::<ThreadSnapshot>(&bytes).unwrap();
        assert!(Thread::from_snapshot(snapshot()).provider.is_none());
        let mut saved = snapshot();
        saved.worktree = Some("legacy".into());
        assert_eq!(Thread::from_snapshot(saved).provider.as_deref(), Some(agent::CLAUDE));
        for model in ["fast", "org.acme:fast"] {
            let mut saved = snapshot();
            saved.provider = Some("org.acme".into());
            saved.model = Some(model.into());
            let restored = Thread::from_snapshot(saved);
            assert_eq!(restored.model.as_deref(), Some("org.acme:fast"));
            assert_eq!(restored.provider.as_deref(), Some("org.acme"));
        }
    }

    #[test]
    fn a_thread_saved_mid_move_goes_back() {
        let mut thread =
            Thread::new("/repo/.claude/worktrees/fix-it".into(), None, None, PermissionMode::Auto);
        thread.worktree_pending = Some("/repo".into());
        thread.outbox.push(Outgoing {
            id: 0,
            text: "Fix it".into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: new_delivery_id(),
            unconfirmed: false,
            envelope: Envelope::default(),
        });
        let bytes = store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        let back = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(back.cwd, Path::new("/repo"));
        assert_eq!(back.worktree_pending, None);
        assert_eq!(back.outbox.len(), 1);
        assert!(matches!(
            &back.items[..],
            [Item { kind: ItemKind::Notice { error: true, .. }, .. }]
        ));
        // Saved while the worktree waited for its name: it never left.
        let mut naming = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        naming.worktree_pending = Some("/repo".into());
        let bytes = store::encode_thread(&naming.snapshot().unwrap()).unwrap();
        let back = Thread::from_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(back.cwd, Path::new("/repo"));
        assert!(
            matches!(&back.items[..], [Item { kind: ItemKind::Notice { text, .. }, .. }] if text.contains("before its new worktree"))
        );
        // Not pending: nothing extra on disk.
        let plain = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&plain.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("worktree_pending"));
    }

    /// A turn as Claude Code reports it: a streamed tool call, a subagent's
    /// request, a reply that isn't streamed, then the turn's figures.
    #[test]
    fn records_token_usage_per_request_and_turn() {
        use protocol::{RequestUsage, TokenCounts};
        let usage = |id: &str, parent: Option<&str>, model: Option<&str>, output| {
            AgentEvent::Usage(RequestUsage {
                message_id: id.into(),
                parent_tool_use_id: parent.map(Into::into),
                model: model.map(Into::into),
                tokens: TokenCounts { input: 2, output, cache_read: 23053, ..Default::default() },
                writes_unsplit: false,
            })
        };
        let tool = |id: &str| ContentBlock::ToolUse {
            id: id.into(),
            name: "Agent".into(),
            input: serde_json::json!({}),
        };
        let text = |t: &str| ContentBlock::Text { text: t.into() };
        let assistant = |id: &str, parent: Option<&str>, blocks| AgentEvent::Assistant {
            message_id: id.into(),
            parent_tool_use_id: parent.map(Into::into),
            blocks,
            cache: None,
        };
        let events = vec![
            // Interrupted before its first block: counted, without an item.
            AgentEvent::MessageStart { message_id: "m0".into() },
            usage("m0", None, Some("haiku"), 3),
            AgentEvent::MessageStart { message_id: "m1".into() },
            AgentEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolUse { id: "t1".into(), name: "Agent".into() },
            },
            AgentEvent::BlockStop { index: 0 },
            assistant("m1", None, vec![tool("t1")]),
            usage("m1", None, Some("haiku"), 17),
            assistant("s1", Some("t1"), vec![text("pong")]),
            usage("s1", Some("t1"), Some("haiku"), 1),
            // The end of m1's stream, after the subagent's.
            usage("", None, None, 126),
            assistant("m2", None, vec![text("It said pong.")]),
            usage("m2", None, Some("haiku"), 7),
            usage("m2", None, Some("haiku"), 7),
            usage("", None, None, 146),
            AgentEvent::TurnUsage {
                models: vec![protocol::ModelUsage {
                    model: "haiku".into(),
                    tokens: TokenCounts { output: 276, ..Default::default() },
                    cost_usd: Some(0.0018),
                }],
            },
            AgentEvent::Result(TurnResult { subtype: "success".into(), ..Default::default() }),
        ];
        let app = gpui::TestAppContext::single();
        let thread = app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                let revision = t.tokens_revision;
                for event in events {
                    t.handle_event(0, event, cx);
                }
                assert_ne!(t.tokens_revision, revision);
                assert!(t.take_tokens_changed());
                assert!(!t.take_tokens_changed());
            });
            thread
        });
        let (tokens, items) = app.read(|cx| {
            let t = thread.read(cx);
            let ids = |pick: fn(&ItemKind) -> bool| {
                t.items.iter().filter(|i| pick(&i.kind)).map(|i| i.id).collect::<Vec<_>>()
            };
            let items = (
                ids(|k| matches!(k, ItemKind::Tool(_))),
                ids(|k| matches!(k, ItemKind::Assistant { .. })),
                ids(|k| matches!(k, ItemKind::TurnEnd { .. })),
            );
            (t.tokens.clone(), items)
        });
        let (tools, replies, ends) = items;
        let requests: Vec<_> = tokens
            .requests
            .iter()
            .map(|r| (r.message_id.as_str(), r.item, r.subagent.as_deref(), r.tokens.output))
            .collect();
        assert_eq!(
            requests,
            [
                // The turn is over: only the subagent's id is kept.
                ("", None, None, 3),
                ("", Some(tools[0]), None, 126),
                ("s1", None, Some("t1"), 1),
                ("", Some(replies[0]), None, 146),
            ]
        );
        assert!(tokens.requests.iter().all(|r| r.model == "haiku" && r.at_ms > 0));
        assert_eq!(tokens.turns.len(), 1);
        assert_eq!((tokens.turns[0].item, tokens.turns[0].models[0].tokens.output), (ends[0], 276));

        // Saved and loaded with the thread.
        let json =
            app.read(|cx| store::encode_thread(&thread.read(cx).snapshot().unwrap()).unwrap());
        let back = Thread::from_snapshot(serde_json::from_slice(&json).unwrap());
        assert_eq!(back.tokens, tokens);
        // A thread without any writes nothing, and loads without any (as
        // files from before do).
        let plain = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&plain.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("tokens"), "{json}");
        let back = Thread::from_snapshot(serde_json::from_str(&json).unwrap());
        assert!(back.tokens.is_empty());
    }

    /// Messages and turns' ends note where a fork from them starts: the
    /// checkpoint the conversation had reached.
    #[test]
    fn messages_and_turn_ends_know_where_a_fork_starts() {
        let user = |text: &str| ItemKind::User {
            text: text.into(),
            attachments: Vec::new(),
            sender: None,
            meta: Meta::new(),
        };
        let at = |at: &str| Some(ResumePoint::At { session: "s1".into(), at: at.into() });
        let app = gpui::TestAppContext::single();
        let thread = app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                // Before the session: nothing said yet.
                t.push(user("one"));
                let info = AgentEvent::SessionInfo {
                    session_id: "s1".into(),
                    cwd: None,
                    model: None,
                    permission_mode: None,
                    skills: Vec::new(),
                };
                t.handle_event(0, info, cx);
                let checkpoint = |id: &str, user| AgentEvent::Checkpoint { id: id.into(), user };
                t.handle_event(0, AgentEvent::UserEcho { text: "one".into() }, cx);
                t.handle_event(0, checkpoint("u1", true), cx);
                let reply = AgentEvent::Assistant {
                    message_id: "m1".into(),
                    parent_tool_use_id: None,
                    blocks: vec![ContentBlock::Text { text: "hi".into() }],
                    cache: None,
                };
                t.handle_event(0, reply, cx);
                t.handle_event(0, checkpoint("a1", false), cx);
                // One the CLI made itself (a task notification): a place to
                // fork from, but not any item's message.
                t.handle_event(0, checkpoint("n1", true), cx);
                t.handle_event(0, AgentEvent::Result(TurnResult::default()), cx);
                t.push(user("two"));
                t.handle_event(0, AgentEvent::UserEcho { text: "two".into() }, cx);
                t.handle_event(0, checkpoint("u2", true), cx);
                t.notice("hm", false);
            });
            thread
        });
        let (points, messages) = app.read(|cx| {
            let items = &thread.read(cx).items;
            let points: Vec<_> = items.iter().map(|i| i.fork_from.clone()).collect();
            let messages: Vec<_> =
                items.iter().map(|i| i.message.as_ref().map(|m| m.id.clone())).collect();
            (points, messages)
        });
        // The first message, the reply (through itself), the turn's end, the
        // second message, the notice.
        assert_eq!(points, [Some(ResumePoint::Start), at("a1"), at("n1"), at("n1"), None]);
        let named = |id: &str| Some(id.to_owned());
        assert_eq!(messages, [named("u1"), named("a1"), None, named("u2"), None]);

        // Kept with the thread, and where it's got to.
        let json =
            app.read(|cx| store::encode_thread(&thread.read(cx).snapshot().unwrap()).unwrap());
        let mut back = Thread::from_snapshot(serde_json::from_slice(&json).unwrap());
        assert_eq!(back.checkpoint, at("u2"));
        back.push(user("three"));
        assert_eq!(back.items.last().unwrap().fork_from, at("u2"));
        // A new session that isn't a fork has none of the old one's messages.
        let app = gpui::TestAppContext::single();
        let back = app.update(|cx| cx.new(|_| back));
        app.update(|cx| {
            back.update(cx, |t, cx| {
                let info = AgentEvent::SessionInfo {
                    session_id: "s2".into(),
                    cwd: None,
                    model: None,
                    permission_mode: None,
                    skills: Vec::new(),
                };
                t.handle_event(0, info, cx);
                assert_eq!(t.checkpoint, None);
            });
        });
        // A thread without any writes nothing.
        let plain = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let json =
            String::from_utf8(store::encode_thread(&plain.snapshot().unwrap()).unwrap()).unwrap();
        assert!(!json.contains("fork_from") && !json.contains("checkpoint"), "{json}");
    }

    /// The open message and the turn's usage go with a restart in place; a
    /// handoff from a build before them carries neither.
    #[test]
    fn handoffs_carry_the_open_message_and_turn_usage() {
        let old = serde_json::json!({"id": "t", "running_for_ms": null, "process_cost": 0.0,
            "stderr_tail": [], "current_message": "m1", "block_items": [], "streamed": [],
            "partial_inputs": [], "resolved_model": null, "restart_after_turn": false,
            "mode_before_plan": null});
        let handoff: ThreadHandoff = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(handoff.open_message, OpenMessage::default());
        assert!(handoff.turn_usage.is_none());
        let mut new = old;
        new["open_message"] = serde_json::json!({"id": "m1", "first_item": 4, "request": 2});
        new["turn_usage"] = serde_json::json!([{"model": "haiku", "tokens": {"output": 3},
            "cost_usd": 0.1}]);
        let handoff: ThreadHandoff = serde_json::from_value(new).unwrap();
        let back: ThreadHandoff =
            serde_json::from_value(serde_json::to_value(&handoff).unwrap()).unwrap();
        let open = OpenMessage { id: "m1".into(), first_item: 4, request: Some(2) };
        assert_eq!(back.open_message, open);
        let models = back.turn_usage.unwrap();
        assert_eq!((models[0].model.as_str(), models[0].tokens.output), ("haiku", 3));
    }

    /// A resumed session's first result reports the whole session's cost
    /// so far (Claude Code restores it): the turn costs what its models did.
    #[test]
    fn a_resumed_sessions_first_turn_costs_only_itself() {
        let turn = |cost: Option<f64>| AgentEvent::TurnUsage {
            models: vec![protocol::ModelUsage {
                model: "haiku".into(),
                cost_usd: cost,
                ..Default::default()
            }],
        };
        let result =
            |total| AgentEvent::Result(TurnResult { cost_usd: Some(total), ..Default::default() });
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                // Earlier processes cost 0.0101; this turn 0.0021.
                t.handle_event(0, turn(Some(0.0021)), cx);
                t.handle_event(0, result(0.0122), cx);
                // Without the turn's figures: the difference, from there.
                t.handle_event(0, result(0.0132), cx);
                // A model whose cost isn't known: the difference too.
                t.handle_event(0, turn(None), cx);
                t.handle_event(0, result(0.0142), cx);
                let costs: Vec<_> = t
                    .items
                    .iter()
                    .filter_map(|i| match &i.kind {
                        ItemKind::TurnEnd { turn_cost, .. } => *turn_cost,
                        _ => None,
                    })
                    .map(|c| (c * 1e4).round() / 1e4)
                    .collect();
                assert_eq!(costs, [0.0021, 0.001, 0.001]);
                assert!((t.total_cost - 0.0041).abs() < 1e-9, "{}", t.total_cost);
                // A resumed process without the turn's figures: its first
                // turn's cost isn't known; the next is the difference.
                t.process_cost = 0.;
                t.process_resumed = true;
                t.handle_event(0, result(0.0200), cx);
                t.handle_event(0, result(0.0210), cx);
                let last: Vec<_> = t
                    .items
                    .iter()
                    .rev()
                    .take(2)
                    .map(|i| match &i.kind {
                        ItemKind::TurnEnd { turn_cost, .. } => {
                            turn_cost.map(|c| (c * 1e4).round() / 1e4)
                        }
                        _ => Some(-1.),
                    })
                    .collect();
                assert_eq!(last, [Some(0.001), None]);
            });
        });
    }

    /// A question the user hasn't answered, as a turn waiting on it shows.
    fn pending_question(id: &str) -> ItemKind {
        ItemKind::Tool(Box::new(ToolCall {
            id: id.into(),
            name: "AskUserQuestion".into(),
            partial_input: String::new(),
            input: Value::Null,
            output: None,
            permission: Some(PermissionState::Pending(
                serde_json::from_value(serde_json::json!({
                    "request_id": id,
                    "tool_name": "AskUserQuestion",
                    "input": {},
                }))
                .unwrap(),
            )),
            subagent: Vec::new(),
            answers: None,
            expanded: false,
        }))
    }

    fn users(t: &Thread) -> Vec<&str> {
        t.items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Steered messages the CLI read without echoing them as written still
    /// leave the outbox, so the queued message behind them goes out once
    /// they're all done. In the order CLI 2.1.333 does it: prompts folded in
    /// mid-turn (merged, a blank line between), commands it knows kept for
    /// the turn's end, each in a turn of its own: `/compact` echoes only its
    /// output, `/cost` nothing at all.
    #[test]
    fn steered_messages_echoed_otherwise_leave_the_outbox() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.test_echoes = true;
                t.set_running(true, cx);
                let steer = |t: &mut Thread, id: u64, text: &str| {
                    t.outbox.push(Outgoing {
                        id,
                        text: text.into(),
                        attachments: Vec::new(),
                        state: OutgoingState::Steering,
                        submitted_at_ms: None,
                        delivery: new_delivery_id(),
                        unconfirmed: false,
                        envelope: Envelope::default(),
                    });
                    push_written(&mut t.written, Some(id), Some(text.into()));
                };
                steer(t, 0, "/compact");
                steer(t, 1, "review\n");
                steer(t, 2, "/cost");
                steer(t, 3, "are you stuck?");
                t.next_outgoing_id = 4;
                t.queue_from("Report: done".into(), Vec::new(), None, cx);
                assert_eq!(t.outbox.len(), 5);
                let result = || {
                    AgentEvent::Result(TurnResult {
                        subtype: "success".into(),
                        ..Default::default()
                    })
                };
                let steering = |t: &Thread| {
                    t.outbox
                        .iter()
                        .filter(|o| o.state == OutgoingState::Steering)
                        .map(|o| o.text.clone())
                        .collect::<Vec<_>>()
                };

                // The prompts, read at once mid-turn, past the commands.
                let merged = AgentEvent::UserEcho { text: "review\n\n\nare you stuck?".into() };
                t.handle_event(0, merged, cx);
                assert_eq!(users(t), ["review\n", "are you stuck?"]);
                assert_eq!(steering(t), ["/compact", "/cost"]);

                // The turn ends: the commands still wait, and so does the queue.
                t.handle_event(0, result(), cx);
                assert_eq!(steering(t), ["/compact", "/cost"]);
                assert_eq!(t.outbox.len(), 3);

                // The /compact runs, echoing only its output, then its result.
                let compacted = AgentEvent::Compacted {
                    trigger: Some("manual".into()),
                    pre_tokens: Some(400),
                    post_tokens: Some(20),
                };
                t.handle_event(0, compacted, cx);
                let output = "<local-command-stdout>Compacted </local-command-stdout>";
                t.handle_event(0, AgentEvent::UserEcho { text: output.into() }, cx);
                assert_eq!(users(t), ["review\n", "are you stuck?", "/compact"]);
                let compact =
                    t.items.iter().rev().find(|i| matches!(i.kind, ItemKind::User { .. }));
                assert!(matches!(
                    &compact.unwrap().kind,
                    ItemKind::User { meta, .. }
                        if meta.get("hal.compact.post-tokens").map(String::as_str) == Some("20")
                ));
                t.handle_event(0, result(), cx);
                assert_eq!(steering(t), ["/cost"]);

                // /cost: an answer and a result, no echo. That turn was its.
                let cost = AgentEvent::Assistant {
                    message_id: "m-cost".into(),
                    parent_tool_use_id: None,
                    blocks: vec![ContentBlock::Text { text: "Total cost: $0.01".into() }],
                    cache: None,
                };
                t.handle_event(0, cost, cx);
                t.handle_event(0, result(), cx);
                assert!(t.outbox.is_empty());
                assert_eq!(users(t).last(), Some(&"Report: done"));
            });
        });
    }

    /// A turn the CLI opened on its own (a peer's message, a task
    /// notification) isn't a slash command's: a command steered into it
    /// stays, and holds the queue, until its own turn.
    #[test]
    fn a_turn_not_opened_by_us_isnt_a_commands() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.test_echoes = true;
                let result = || {
                    AgentEvent::Result(TurnResult {
                        subtype: "success".into(),
                        ..Default::default()
                    })
                };
                let steer = |t: &mut Thread, id: u64, text: &str| {
                    t.outbox.push(Outgoing {
                        id,
                        text: text.into(),
                        attachments: Vec::new(),
                        state: OutgoingState::Steering,
                        submitted_at_ms: None,
                        delivery: new_delivery_id(),
                        unconfirmed: false,
                        envelope: Envelope::default(),
                    });
                    push_written(&mut t.written, Some(id), Some(text.into()));
                };
                let checkpoint = |id: &str| AgentEvent::Checkpoint { id: id.into(), user: true };

                // A peer's message opens a turn; /cost is steered into it.
                let peer = protocol::PeerMessage {
                    from: "uds:/tmp/x.sock".into(),
                    name: Some("other".into()),
                    pid: None,
                    body: "ping".into(),
                    handback: None,
                };
                t.handle_event(0, AgentEvent::PeerMessage(peer), cx);
                assert!(t.is_running());
                steer(t, 0, "/cost");
                t.next_outgoing_id = 1;
                t.queue_from("Report: done".into(), Vec::new(), None, cx);
                t.handle_event(0, result(), cx);
                assert_eq!(t.outbox.len(), 2);

                // A task notification's turn: still not the command's.
                t.handle_event(0, checkpoint("n1"), cx);
                t.handle_event(0, result(), cx);
                assert_eq!(t.outbox.len(), 2);

                // /cost's own turn: an answer, no input.
                let cost = AgentEvent::Assistant {
                    message_id: "m-cost".into(),
                    parent_tool_use_id: None,
                    blocks: vec![ContentBlock::Text { text: "Total cost: $0.01".into() }],
                    cache: None,
                };
                t.handle_event(0, cost, cx);
                t.handle_event(0, result(), cx);
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["ping", "/cost", "Report: done"]);
            });
        });
    }

    /// A batch goes as one message: its echo, the blocks joined, takes every
    /// message in it. One whose attachment is gone is left out, the rest go.
    #[test]
    fn a_batch_is_one_message_and_one_echo() {
        let report = |id: &str, text: &str, attachments: Vec<Attachment>| Message {
            text: text.into(),
            attachments,
            envelope: Some(Sender::Thread { id: id.into(), title: None }).into(),
            submitted_at_ms: None,
            delivery: None,
            unconfirmed: false,
        };
        let gone = Attachment {
            path: "/nonexistent/hal-test/shot.png".into(),
            media_type: "image/png".into(),
            name: "shot.png".into(),
        };
        let batch = batch_content(vec![
            report("w1", "Report A", Vec::new()),
            report("w2", "Report B", vec![gone]),
            report("w3", "Report C", Vec::new()),
        ]);
        assert_eq!(batch.failed.len(), 1);
        assert_eq!(batch.failed[0].0.text, "Report B");
        assert!(batch.failed[0].1.contains("shot.png"));
        assert_eq!(batch.content.len(), 2);
        assert_eq!(batch.sent.len(), 2);

        // Written as dispatch_all writes them, echoed as the CLI echoes a
        // message of text blocks (`user_text` joins them with newlines).
        let mut queue = VecDeque::new();
        for (_, wire) in &batch.sent {
            push_written(&mut queue, None, Some(wire.clone()));
        }
        let echo = batch
            .content
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(echo.contains("Report A") && echo.contains("Report C"));
        assert_eq!(take(&mut queue, &echo), [None, None]);
        assert!(queue.is_empty());
    }

    /// The CLI makes one checkpoint for a batch: every message in it gets
    /// it, and the next one names the message after the batch.
    #[test]
    fn a_batch_shares_its_checkpoint() {
        let user = |text: &str| ItemKind::User {
            text: text.into(),
            attachments: Vec::new(),
            sender: None,
            meta: Meta::new(),
        };
        let mut t = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let a = t.push(user("Report A"));
        let b = t.push(user("Report B"));
        t.batch_tail = Some((t.items[a].id, vec![t.items[b].id]));
        let c = t.push(user("steered"));
        t.name_message("s1", "u1", true);
        t.name_message("s1", "u2", true);
        let named = |ix: usize| t.items[ix].message.as_ref().map(|m| m.id.clone());
        assert_eq!(named(a).as_deref(), Some("u1"));
        assert_eq!(named(b).as_deref(), Some("u1"));
        assert_eq!(named(c).as_deref(), Some("u2"));
        assert!(t.batch_tail.is_none());
    }

    /// Messages that can't go yet wait in order: new ones behind what's
    /// queued, a batch taken off the front back at the front.
    #[test]
    fn held_messages_keep_their_order() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                let queued =
                    |t: &Thread| t.outbox.iter().map(|o| o.text.clone()).collect::<Vec<_>>();
                // Sent while the worktree is being made: in the order sent.
                t.worktree_pending = Some("/repo".into());
                for text in ["first", "second", "third"] {
                    t.send_from(text.into(), Vec::new(), None, cx);
                }
                assert_eq!(queued(t), ["first", "second", "third"]);

                // A batch taken at a turn's end that has to wait goes back
                // in front of what was queued behind it.
                t.outbox.clear();
                t.worktree_pending = None;
                t.set_running(true, cx);
                let worker = |id: &str| Some(Sender::Thread { id: id.into(), title: None });
                t.queue_from("Report A".into(), Vec::new(), worker("w1"), cx);
                t.queue_from("Report B".into(), Vec::new(), worker("w2"), cx);
                t.queue_from("mine".into(), Vec::new(), None, cx);
                t.worktree_pending = Some("/repo".into());
                let done = TurnResult { subtype: "success".into(), ..Default::default() };
                t.handle_event(0, AgentEvent::Result(done), cx);
                assert_eq!(queued(t), ["Report A", "Report B", "mine"]);
            });
        });
    }

    /// Reports queued by other threads go out together, as one message with
    /// an item apiece; the user's own queued messages go one by one, and a
    /// slash command alone.
    #[test]
    fn queued_reports_go_out_together() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.set_running(true, cx);
                let worker = |id: &str| Some(Sender::Thread { id: id.into(), title: None });
                t.queue_from("Report A".into(), Vec::new(), worker("w1"), cx);
                t.queue_from("Report B".into(), Vec::new(), worker("w2"), cx);
                t.queue_from("then do this".into(), Vec::new(), None, cx);
                t.queue_from("Report C".into(), Vec::new(), worker("w3"), cx);
                let compact = Envelope {
                    sender: Some(Sender::Plugin { id: "p".into(), name: "P".into() }),
                    trusted: true,
                    ..Envelope::default()
                };
                t.queue_with("/compact".into(), Vec::new(), compact, cx);
                t.queue_from("Report D".into(), Vec::new(), worker("w4"), cx);
                assert_eq!(t.outbox.len(), 6);
                let result = || {
                    AgentEvent::Result(TurnResult {
                        subtype: "success".into(),
                        ..Default::default()
                    })
                };
                let queued =
                    |t: &Thread| t.outbox.iter().map(|o| o.text.clone()).collect::<Vec<_>>();

                t.handle_event(0, result(), cx);
                assert_eq!(users(t), ["Report A", "Report B"]);
                assert_eq!(queued(t), ["then do this", "Report C", "/compact", "Report D"]);

                t.handle_event(0, result(), cx);
                assert_eq!(users(t).last(), Some(&"then do this"));
                t.handle_event(0, result(), cx);
                assert_eq!(users(t).last(), Some(&"Report C"));
                assert_eq!(queued(t), ["/compact", "Report D"]);
                t.handle_event(0, result(), cx);
                assert_eq!(users(t).last(), Some(&"/compact"));
                t.handle_event(0, result(), cx);
                assert_eq!(users(t).last(), Some(&"Report D"));
                assert!(t.outbox.is_empty());
            });
        });
    }

    /// `hal thread send --queue` to a thread waiting on the user: the message
    /// waits in the outbox through the prompt, and goes out once the user has
    /// answered and the turn has ended.
    #[test]
    fn a_message_queued_while_a_prompt_waits_goes_after_the_turn() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                // A provider no registry has: the drained message is
                // dispatched, but no process starts.
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some("org.test".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.set_running(true, cx);
                let ask = t.push(pending_question("q1"));
                assert!(t.has_pending_permission());

                let sender = Some(Sender::Thread { id: "w1".into(), title: None });
                t.queue_from("Report: done".into(), Vec::new(), sender, cx);
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].state, OutgoingState::Queued);
                assert!(users(t).is_empty());

                // Answering doesn't end the turn: it still waits.
                t.answer_permission(ask, true, false, cx).unwrap();
                assert!(!t.has_pending_permission());
                assert_eq!(t.outbox.len(), 1);

                let done = TurnResult { subtype: "success".into(), ..Default::default() };
                t.handle_event(0, AgentEvent::Result(done), cx);
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["Report: done"]);
                let sent = t.items.iter().rev().find(|i| matches!(i.kind, ItemKind::User { .. }));
                assert!(matches!(
                    &sent.unwrap().kind,
                    ItemKind::User { sender: Some(Sender::Thread { id, .. }), .. } if id == "w1"
                ));
            });
        });
    }

    /// A turn stopped while its prompt waits keeps what was queued, as any
    /// stopped turn does: the user sends it on, or takes it back.
    #[test]
    fn a_message_queued_while_a_prompt_waits_stays_if_the_turn_is_stopped() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                t.set_running(true, cx);
                t.push(pending_question("q1"));
                t.queue_from("Later".into(), Vec::new(), None, cx);
                t.interrupt(cx).unwrap();
                assert!(!t.has_pending_permission());
                let stopped = TurnResult {
                    subtype: "error_during_execution".into(),
                    is_error: true,
                    ..Default::default()
                };
                t.handle_event(0, AgentEvent::Result(stopped), cx);
                assert!(!t.is_running());
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].state, OutgoingState::Queued);
                assert!(users(t).is_empty());
            });
        });
    }

    /// A process that ends between a turn's usage and its result: the next
    /// turn doesn't get it.
    #[test]
    fn an_exit_drops_the_turn_usage_waiting() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                t.handle_event(0, AgentEvent::TurnUsage { models: vec![] }, cx);
                assert!(t.turn_usage.is_some());
                t.session_skills = Some(vec!["deploy".into()]);
                t.handle_event(0, AgentEvent::Exited { code: Some(0) }, cx);
                assert!(t.turn_usage.is_none());
                // The folder's skills again, not the gone process's.
                assert!(t.session_skills.is_none());
            });
        });
    }

    #[test]
    fn captures_stable_turn_ids_attribution_timestamps_and_late_subagent_usage() {
        use protocol::{RequestUsage, TokenCounts};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("opus".into()),
                    Some("high".into()),
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            thread.update(cx, |t, cx| {
                // Start turn 1 with observable submitted & dispatched timestamps.
                let user_ix = t.push(ItemKind::User {
                    text: "investigate".into(),
                    attachments: Vec::new(),
                    sender: None,
                    meta: Meta::new(),
                });
                let user_id = t.items[user_ix].id;
                let tid1 = t.begin_turn(Some(10_000), Some(10_250), Some(user_id));
                t.items[user_ix].turn_id = Some(tid1.clone());

                let main_tok =
                    TokenCounts { input: 100, output: 40, cache_read: 500, ..Default::default() };
                for ev in [
                    AgentEvent::SessionInfo {
                        session_id: "s1".into(),
                        cwd: None,
                        model: Some("claude-opus-4-6".into()),
                        permission_mode: None,
                        skills: Vec::new(),
                    },
                    AgentEvent::MessageStart { message_id: "m1".into() },
                    AgentEvent::BlockStart {
                        index: 0,
                        kind: BlockKind::ToolUse { id: "toolu_bg".into(), name: "Agent".into() },
                    },
                    AgentEvent::Usage(RequestUsage {
                        message_id: "m1".into(),
                        parent_tool_use_id: None,
                        model: Some("claude-opus-4-6".into()),
                        tokens: main_tok,
                        writes_unsplit: false,
                    }),
                    AgentEvent::TurnUsage {
                        models: vec![protocol::ModelUsage {
                            model: "claude-opus-4-6".into(),
                            tokens: main_tok,
                            cost_usd: Some(0.12),
                        }],
                    },
                    AgentEvent::Result(TurnResult {
                        subtype: "success".into(),
                        cost_usd: Some(0.12),
                        output_tokens: Some(40),
                        ..Default::default()
                    }),
                    // Late background subagent request arriving after turn 1 ended still links to tid1!
                    AgentEvent::Usage(RequestUsage {
                        message_id: "sub1".into(),
                        parent_tool_use_id: Some("toolu_bg".into()),
                        model: Some("claude-haiku".into()),
                        tokens: TokenCounts { input: 50, output: 10, ..Default::default() },
                        writes_unsplit: false,
                    }),
                ] {
                    t.handle_event(0, ev, cx);
                }

                assert_eq!(t.turns.len(), 1);
                let rec = &t.turns[0];
                assert_eq!(rec.id, tid1);
                assert_eq!(rec.provider.as_deref(), Some("hal.claude"));
                assert_eq!(rec.requested_model.as_deref(), Some("hal.claude:opus"));
                assert_eq!(rec.resolved_model.as_deref(), Some("claude-opus-4-6"));
                assert_eq!(rec.effort.as_deref(), Some("high"));
                assert_eq!(rec.submitted_at_ms, Some(10_000));
                assert_eq!(rec.dispatched_at_ms, Some(10_250));
                assert!(rec.first_response_at_ms.is_some());
                assert!(rec.ended_at_ms.is_some());
                assert_eq!(rec.status, TurnStatus::Completed);
                assert!(rec.turn_usage_reported);
                // Tool item, TurnEnd item, both requests (including late subagent), and turn summary share tid1.
                assert!(t.items.iter().all(|i| i.turn_id.as_deref() == Some(tid1.as_str())));
                assert_eq!(t.tokens.requests.len(), 2);
                assert_eq!(t.tokens.requests[0].turn_id.as_deref(), Some(tid1.as_str()));
                assert_eq!(t.tokens.requests[1].turn_id.as_deref(), Some(tid1.as_str()));
                assert_eq!(t.tokens.turns[0].turn_id.as_deref(), Some(tid1.as_str()));
                assert!(
                    rec.model_prices.is_empty(),
                    "natively priced Claude turn needs no rate snapshot"
                );
                assert!(t.active_turn.is_none());
            });
        });
    }

    #[test]
    fn snapshots_catalog_rate_on_unpriced_codex_turn_completion() {
        use protocol::{RequestUsage, TokenCounts};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("gpt-5.3-codex".into()),
                    Some("medium".into()),
                    PermissionMode::Auto,
                    Some("hal.codex".into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.begin_turn(Some(10_000), Some(10_100), None);
                t.handle_event(
                    0,
                    AgentEvent::Usage(RequestUsage {
                        message_id: "c1".into(),
                        parent_tool_use_id: None,
                        model: Some("gpt-5.3-codex".into()),
                        tokens: TokenCounts { input: 500, output: 100, ..Default::default() },
                        writes_unsplit: false,
                    }),
                    cx,
                );
                t.handle_event(
                    0,
                    AgentEvent::Result(TurnResult {
                        subtype: "success".into(),
                        cost_usd: None,
                        output_tokens: Some(100),
                        ..Default::default()
                    }),
                    cx,
                );
                assert_eq!(t.turns.len(), 1);
                let snap = t.turns[0]
                    .model_prices
                    .get("gpt-5.3-codex")
                    .expect("bundled catalog rate snapshotted onto Codex turn");
                assert!((snap.input_per_m - 1.75).abs() < 1e-9);
                assert!((snap.output_per_m - 14.0).abs() < 1e-9);
                assert_eq!(snap.cache_read_per_m, Some(0.175));
            });
        });
    }

    #[test]
    fn background_thread_clears_and_suppresses_finished_unseen_and_persists() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                t.set_finished_unseen(true, cx);
                assert!(t.finished_unseen());

                t.set_background(true, cx);
                assert!(t.background);
                assert!(!t.finished_unseen());

                // Background threads stay unseen-free.
                t.set_finished_unseen(true, cx);
                assert!(!t.finished_unseen());

                // Snapshot round-trip preserves `background` and clears stale `finished_unseen`.
                let bytes = store::encode_thread(&t.snapshot().unwrap()).unwrap();
                let mut snap: store::ThreadSnapshot = serde_json::from_slice(&bytes).unwrap();
                assert!(snap.background);
                snap.finished_unseen = true;
                let restored = Thread::from_snapshot(snap);
                assert!(restored.background);
                assert!(!restored.finished_unseen());

                t.set_background(false, cx);
                assert!(!t.background);
                t.set_finished_unseen(true, cx);
                assert!(t.finished_unseen());
            });
        });
    }

    #[test]
    fn direct_user_messages_promote_background_thread_while_agent_and_quiet_sends_do_not() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
            thread.update(cx, |t, cx| {
                // Hold outgoing messages in the outbox so no agent process spawns.
                t.status = ThreadStatus::Running;
                t.set_background(true, cx);

                // Blank message does not promote.
                t.queue_with("   ".into(), Vec::new(), Envelope::default(), cx);
                assert!(t.background);

                // Another thread, plugin, or quiet housekeeping keeps background mode.
                t.queue_from(
                    "status?".into(),
                    Vec::new(),
                    Some(Sender::Thread { id: "parent".into(), title: None }),
                    cx,
                );
                assert!(t.background);
                t.queue_with(
                    "/compact".into(),
                    Vec::new(),
                    Envelope { quiet: true, ..Default::default() },
                    cx,
                );
                assert!(t.background);

                // Initial prompt from `hal thread new --background` (even with sender None) stays background.
                t.send_initial("start task".into(), Vec::new(), None, cx);
                assert!(t.background);

                // Direct message from the user's phone promotes to foreground.
                t.queue_from(
                    "actually do this".into(),
                    Vec::new(),
                    Some(Sender::Mobile {
                        device: "d1".into(),
                        name: "Phone".into(),
                        computer: false,
                    }),
                    cx,
                );
                assert!(!t.background);

                // Direct message from the desktop user (`sender: None`) also promotes.
                t.set_background(true, cx);
                t.send("take over".into(), Vec::new(), cx);
                assert!(!t.background);

                // A failed send (e.g. missing attachment file while idle) does NOT promote.
                // (Nothing queued: it would wait behind that, not fail.)
                t.outbox.clear();
                t.status = ThreadStatus::Idle;
                t.set_background(true, cx);
                t.send(
                    "with missing file".into(),
                    vec![crate::attachments::Attachment {
                        path: PathBuf::from("/nonexistent-hal-test-attachment.png"),
                        media_type: "image/png".into(),
                        name: "missing.png".into(),
                    }],
                    cx,
                );
                assert!(t.background, "failed send must not promote a background thread");
            });
        });
    }

    #[gpui::test]
    fn send_held_while_provider_starting_without_parking_in_plugin_outbox(
        cx: &mut gpui::TestAppContext,
    ) {
        let provider = "test.held-startup";
        cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.send("hello after restart".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());
                assert!(t.has_pending_dispatch());
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].state, OutgoingState::Queued);
                assert_eq!(t.item_count(), 0, "must not push User or error notice while pending");
                assert!(
                    !agent::plugins::commands_pending(),
                    "must not park unready commands in agent::plugins::OUTBOX"
                );
            });

            // Plugins finish loading, but provider detect() is still running.
            cx.global_mut::<crate::plugins::registry::PluginRegistry>().ready = true;
            agent::plugins::load_for_test(provider);
            agent::plugins::provide(
                provider,
                None,
                r#"{"name":"TestHeld","loading":true,"available":false}"#,
            )
            .unwrap();
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(t.has_provider_pending(), "still waiting on detect() probe");
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.item_count(), 0);
            });

            // Provider becomes definitively unavailable -> dispatches via start_session error path
            // (consistent with an immediate send, never stranding the message in outbox).
            agent::plugins::provide(
                provider,
                None,
                r#"{"name":"TestHeld","loading":false,"available":false}"#,
            )
            .unwrap();
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(!t.has_provider_pending());
                assert!(!t.has_pending_dispatch());
                assert!(
                    t.outbox.is_empty(),
                    "unavailable provider must not strand message in outbox"
                );
                assert_eq!(users(t), ["hello after restart"]);
                assert!(matches!(
                    t.items.last().map(|i| &i.kind),
                    Some(ItemKind::Notice { error: true, .. })
                ));
            });

            agent::plugins::unload_for_test(provider);
            agent::plugins::forget(provider);
        });
    }

    fn plugin_handoff(
        thread_id: &str,
        provider: &str,
        session_id: &str,
        held: Vec<AgentEvent>,
        running_for_ms: Option<u64>,
    ) -> ThreadHandoff {
        ThreadHandoff {
            id: thread_id.to_owned(),
            pending_title: None,
            session: None,
            plugin: Some(agent::plugins::PluginHandoff {
                plugin: provider.to_owned(),
                id: session_id.to_owned(),
                thread: thread_id.to_owned(),
                cwd: "/repo".into(),
                held,
                pid: 0,
                echoes: false,
            }),
            running_for_ms,
            process_cost: 0.0,
            process_resumed: false,
            stderr_tail: Vec::new(),
            current_message: String::new(),
            block_items: Vec::new(),
            streamed: Vec::new(),
            partial_inputs: Vec::new(),
            resolved_model: None,
            restart_after_turn: false,
            process_login: None,
            login_pinned: true,
            mode_before_plan: None,
            written: Vec::new(),
            written_text: Vec::new(),
            request_started: None,
            scheduled: Scheduled::default(),
            open_message: OpenMessage::default(),
            turn_usage: None,
            active_turn: None,
            recap_in_flight: false,
        }
    }

    #[gpui::test]
    fn adopted_session_reconciles_buffered_exited_before_admitting_send(
        cx: &mut gpui::TestAppContext,
    ) {
        let provider = "test.adopted-reconcile";
        let thread = cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                let handoff = plugin_handoff(
                    &t.id,
                    provider,
                    "sess-reconcile",
                    vec![AgentEvent::Exited { code: Some(0) }],
                    Some(200),
                );
                t.adopt(handoff, cx);
                assert!(t.session.is_some());
                assert!(t.session_reconciling);
                assert!(t.is_running());

                // Send arrives before plugin loads and before buffered Exited is drained.
                t.send("follow up".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].state, OutgoingState::Queued);
            });
            // Provider loads and becomes available.
            cx.global_mut::<crate::plugins::registry::PluginRegistry>().ready = true;
            agent::plugins::load_for_test(provider);
            agent::plugins::provide(
                provider,
                None,
                r#"{"name":"TestAdopt","loading":false,"available":true,"models":[{"value":"m1"}]}"#,
            )
            .unwrap();
            thread
        });
        // Let Thread::_events drain the buffered Exited event and trigger reconciliation.
        cx.run_until_parked();
        cx.update(|cx| {
            thread.read_with(cx, |t, _| {
                assert!(!t.session_reconciling);
                assert!(!t.has_provider_pending());
                assert!(t.outbox.is_empty(), "held send must be dispatched after Exited");
                assert_eq!(users(t), ["follow up"]);
                assert!(t.session.is_none());
            });
            agent::plugins::unload_for_test(provider);
            agent::plugins::forget(provider);
        });
    }

    #[gpui::test]
    fn non_send_commands_refuse_before_mutating_while_adopted_provider_unloaded(
        cx: &mut gpui::TestAppContext,
    ) {
        let provider = "test.unloaded-cmd";
        cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    Some("medium".into()),
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                let handoff =
                    plugin_handoff(&t.id, provider, "sess-unloaded", Vec::new(), Some(100));
                t.adopt(handoff, cx);
                t.begin_turn(None, None, None);
                let perm_ix = t.push(ItemKind::Tool(Box::new(ToolCall {
                    id: "t-perm".into(),
                    name: "Bash".into(),
                    input: serde_json::json!({"command":"ls"}),
                    partial_input: String::new(),
                    output: None,
                    permission: Some(PermissionState::Pending(
                        serde_json::from_value(serde_json::json!({
                            "request_id": "r-perm",
                            "tool_name": "Bash",
                            "tool_use_id": "t-perm",
                            "input": {},
                        }))
                        .unwrap(),
                    )),
                    answers: None,
                    expanded: false,
                    subagent: Vec::new(),
                })));
                let q_ix = t.push(pending_question("t-q"));

                assert!(t.answer_permission(perm_ix, true, false, cx).is_err());
                assert!(matches!(
                    &t.items[perm_ix].kind,
                    ItemKind::Tool(tool) if matches!(tool.permission, Some(PermissionState::Pending(_)))
                ));

                assert!(t.answer_question(q_ix, vec![("Q".into(), "A".into())], cx).is_err());
                assert!(matches!(
                    &t.items[q_ix].kind,
                    ItemKind::Tool(tool) if matches!(tool.permission, Some(PermissionState::Pending(_))) && tool.answers.is_none()
                ));

                assert!(t.interrupt(cx).is_err());
                assert!(!t.turns[0].interrupted);
                assert!(t.has_pending_permission());

                assert!(t.set_mode(PermissionMode::Plan, cx).is_err());
                assert_eq!(t.mode, PermissionMode::Auto);

                assert!(t.set_effort(Some("high".into()), cx).is_err());
                assert_eq!(t.effort.as_deref(), Some("medium"));

                assert!(t.set_model(Some(format!("{provider}:m2")), Handover::Unconfirmed, cx).is_err());
                assert_eq!(t.model.as_deref(), Some("test.unloaded-cmd:m1"));
            });
        });
    }

    #[gpui::test]
    fn adopted_running_session_with_unavailable_provider_retires_on_send_and_interrupt(
        cx: &mut gpui::TestAppContext,
    ) {
        let provider = "test.dead-adopted";
        cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry {
                ready: true,
                ..Default::default()
            });

            // Case 1: interrupt retires the dead adopted session and clears Working….
            let t1 = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            t1.update(cx, |t, cx| {
                let handoff = plugin_handoff(&t.id, provider, "sess-dead-1", Vec::new(), Some(500));
                t.adopt(handoff, cx);
                t.begin_turn(None, None, None);
                t.push(pending_question("q-dead"));
                assert!(t.is_running());

                t.interrupt(cx).expect("interrupt must retire dead session instead of refusing");
                assert!(!t.is_running());
                assert!(t.session.is_none());
                assert!(t.active_turn.is_none());
                assert!(!t.has_pending_permission());
            });

            // Case 2: sending to a dead adopted session retires it and preserves the message.
            let t2 = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            t2.update(cx, |t, cx| {
                let handoff = plugin_handoff(&t.id, provider, "sess-dead-2", Vec::new(), Some(500));
                t.adopt(handoff, cx);
                t.begin_turn(None, None, None);
                assert!(t.is_running());

                t.send("do not lose me".into(), Vec::new(), cx);
                assert!(!t.is_running());
                assert!(t.session.is_none());
                assert_eq!(users(t), ["do not lose me"]);
                assert!(matches!(
                    t.items.last().map(|i| &i.kind),
                    Some(ItemKind::Notice { error: true, .. })
                ));
            });
        });
    }

    #[gpui::test]
    fn provider_timeout_keeps_pending_until_provider_becomes_ready(cx: &mut gpui::TestAppContext) {
        let provider = "test.slow-startup";
        cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.send("patient message".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());

                // Timeout fires while plugins are still starting: notice posted,
                // but provider_pending remains active so the message is not stranded.
                t.provider_timed_out(cx);
                assert!(t.has_provider_pending());
                assert!(t.has_pending_dispatch());
                assert_eq!(t.outbox.len(), 1);
                assert!(matches!(
                    t.items.last().map(|i| &i.kind),
                    Some(ItemKind::Notice { text, error: true }) if text.contains(provider)
                ));
            });

            // Later, startup finishes and provider is unavailable -> send_held releases it.
            cx.global_mut::<crate::plugins::registry::PluginRegistry>().ready = true;
            thread.update(cx, |t, cx| {
                t.check_provider_ready(cx);
                assert!(!t.has_provider_pending());
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["patient message"]);
            });
        });
    }

    #[gpui::test]
    fn provider_timeout_releases_hung_detect_probe(cx: &mut gpui::TestAppContext) {
        let provider = "test.hung-probe";
        cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry {
                ready: true,
                ..Default::default()
            });
            agent::plugins::load_for_test(provider);
            agent::plugins::provide(
                provider,
                None,
                r#"{"name":"HungProbe","loading":true,"available":false}"#,
            )
            .unwrap();

            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{provider}:m1")),
                    None,
                    PermissionMode::Auto,
                    Some(provider.into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.send("hung probe message".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());
                assert!(t.has_pending_dispatch());

                // Plugins are already loaded; only detect() is stuck loading.
                // Timeout must release the wait instead of stalling forever.
                t.provider_timed_out(cx);
                assert!(!t.has_provider_pending());
                assert!(!t.has_pending_dispatch());
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["hung probe message"]);
                assert!(matches!(
                    t.items.last().map(|i| &i.kind),
                    Some(ItemKind::Notice { error: true, .. })
                ));
            });

            agent::plugins::unload_for_test(provider);
            agent::plugins::forget(provider);
        });
    }

    #[gpui::test]
    fn plugins_changed_wakes_waiting_thread_via_app_state(cx: &mut gpui::TestAppContext) {
        let provider = "test.wake-via-registry";
        let thread = cx.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            let state = cx.new(|cx| {
                crate::app_state::AppState::new(None, crate::store::Index::default(), cx)
            });
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_thread_with(
                    PathBuf::from("/repo"),
                    None,
                    crate::app_state::NewThread {
                        model: Some(format!("{provider}:m1")),
                        ..Default::default()
                    },
                    cx,
                )
            });
            thread.update(cx, |t, cx| {
                t.send("wake me".into(), Vec::new(), cx);
                assert!(t.has_provider_pending());
            });
            cx.global_mut::<crate::plugins::registry::PluginRegistry>().ready = true;
            cx.defer(crate::app_state::providers_changed);
            thread
        });
        cx.run_until_parked();
        cx.update(|cx| {
            thread.read_with(cx, |t, _| {
                assert!(!t.has_provider_pending(), "deferred providers_changed must wake thread");
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["wake me"]);
            });
        });
    }

    #[test]
    fn delivery_failed_turn_start_recovers_running_and_recap_without_double_closing() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.codex:gpt-5.5".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.codex".into()),
                )
            });
            thread.update(cx, |t, cx| {
                let handoff =
                    plugin_handoff(&t.id, "hal.codex", "sess-fail-turn", Vec::new(), None);
                t.adopt(handoff, cx);
                let generation = t.generation;
                let turn_id = t.begin_turn(Some(100), Some(110), None);
                t.handover_pending = true;
                t.recap_in_flight = true;
                push_written(&mut t.written, None, Some("hello".into()));
                t.set_running(true, cx);

                t.handle_event(
                    generation,
                    AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: "There's no such session.".into(),
                        origin: protocol::DeliveryOrigin::TurnStart {
                            turn_id: turn_id.clone(),
                            written_count: 1,
                        },
                    },
                    cx,
                );
                assert!(!t.is_running());
                assert!(t.session.is_none(), "dead session must be dropped on TurnStart failure");
                assert!(t.active_turn.is_none());
                assert!(!t.recap_in_flight);
                assert!(t.handover_pending, "handover recap must remain pending for retry");
                assert!(t.written.is_empty());
                assert_eq!(t.turns.len(), 1);
                assert_eq!(t.turns[0].status, TurnStatus::Error);

                // Duplicate or stale DeliveryFailed for an already-closed turn does nothing extra.
                t.handle_event(
                    generation,
                    AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: "duplicate".into(),
                        origin: protocol::DeliveryOrigin::TurnStart { turn_id, written_count: 1 },
                    },
                    cx,
                );
                assert_eq!(t.turns.len(), 1);
                assert!(!t.is_running());
            });
        });
    }

    #[test]
    fn delivery_failed_steer_requeues_only_that_steer_and_keeps_turn_running() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.claude:opus".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.claude".into()),
                )
            });
            thread.update(cx, |t, cx| {
                let turn_id = t.begin_turn(Some(100), Some(110), None);
                t.set_running(true, cx);
                t.outbox.push(Outgoing {
                    id: 7,
                    text: "steer me".into(),
                    attachments: Vec::new(),
                    state: OutgoingState::Steering,
                    submitted_at_ms: Some(120),
                    delivery: new_delivery_id(),
                    unconfirmed: false,
                    envelope: Envelope::default(),
                });
                push_written(&mut t.written, Some(7), Some("steer me".into()));

                t.handle_event(
                    0,
                    AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: "write failed".into(),
                        origin: protocol::DeliveryOrigin::Steer { outgoing_id: 7 },
                    },
                    cx,
                );
                assert!(t.is_running(), "active turn must stay running on failed steer");
                assert_eq!(t.active_turn.as_deref(), Some(turn_id.as_str()));
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].state, OutgoingState::Queued);
                assert!(t.written.is_empty());
            });
        });
    }

    #[test]
    fn generic_command_failed_plus_result_does_not_synthesize_second_turn() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    Some("hal.antigravity:gemini-4-neon".into()),
                    None,
                    PermissionMode::Auto,
                    Some("hal.antigravity".into()),
                )
            });
            thread.update(cx, |t, cx| {
                let turn_id = t.begin_turn(Some(100), Some(110), None);
                t.set_running(true, cx);

                t.handle_event(
                    0,
                    AgentEvent::CommandFailed {
                        command: "send".into(),
                        error: "rate limited".into(),
                    },
                    cx,
                );
                assert!(t.is_running(), "generic CommandFailed must not clear running prematurely");
                assert_eq!(t.active_turn.as_deref(), Some(turn_id.as_str()));

                t.handle_event(
                    0,
                    AgentEvent::Result(TurnResult {
                        subtype: "error".into(),
                        is_error: true,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(!t.is_running());
                assert!(t.active_turn.is_none());
                assert_eq!(t.turns.len(), 1, "paired Result must close the original turn only");
                assert_eq!(t.turns[0].id, turn_id);
                assert_eq!(t.turns[0].status, TurnStatus::Error);
            });
        });
    }

    /// What `dispatch` leaves for a message written to start a turn: its
    /// `User` item, the running turn, and the message in flight. Its id.
    fn written_turn_start(t: &mut Thread, text: &str, cx: &mut Context<Thread>) -> u64 {
        let ix = t.push(ItemKind::User {
            text: text.into(),
            attachments: Vec::new(),
            sender: None,
            meta: Meta::new(),
        });
        let item = t.items[ix].id;
        let turn = t.begin_turn(Some(100), Some(110), Some(item));
        let id = t.next_outgoing_id;
        t.next_outgoing_id += 1;
        let message = Message {
            text: text.into(),
            attachments: Vec::new(),
            envelope: Envelope::default(),
            submitted_at_ms: Some(100),
            delivery: None,
            unconfirmed: false,
        };
        t.in_flight.push(InFlight {
            item,
            turn,
            message: Thread::outgoing(id, message, OutgoingState::Queued),
        });
        push_written(&mut t.written, Some(id), Some(text.into()));
        t.set_running(true, cx);
        id
    }

    fn test_thread(cx: &mut App) -> gpui::Entity<Thread> {
        cx.new(|_| {
            Thread::with_provider(
                "/repo".into(),
                None,
                None,
                PermissionMode::Auto,
                Some("org.test".into()),
            )
        })
    }

    /// The agent echoing it, or answering in its turn, acknowledges a
    /// message that started a turn: an exit after that leaves it alone.
    #[test]
    fn an_acknowledged_turn_start_stays_delivered() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                t.test_echoes = true;
                written_turn_start(t, "Hello", cx);
                t.handle_event(0, AgentEvent::UserEcho { text: "Hello".into() }, cx);
                assert!(t.in_flight.is_empty());

                t.test_echoes = false;
                written_turn_start(t, "Again", cx);
                let answer = AgentEvent::Assistant {
                    message_id: "m1".into(),
                    parent_tool_use_id: None,
                    blocks: vec![ContentBlock::Text { text: "Hi".into() }],
                    cache: None,
                };
                t.handle_event(0, answer, cx);
                assert!(t.in_flight.is_empty());
                t.handle_event(0, AgentEvent::Exited { code: Some(1) }, cx);
                assert!(t.outbox.is_empty());
                assert_eq!(users(t), ["Hello", "Again"]);
            });
        });
    }

    /// A disconnect after the write, before any acknowledgement: the message
    /// may have been delivered. It isn't sent again on its own, and what's
    /// sent after it waits; Send again sends it once; Discard drops it.
    #[test]
    fn a_disconnect_before_the_acknowledgement_holds_it_as_maybe_delivered() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                let id = written_turn_start(t, "Deploy it", cx);
                let delivery = t.in_flight[0].message.delivery.clone();
                t.handle_event(0, AgentEvent::Exited { code: Some(1) }, cx);
                assert!(!t.is_running());
                assert!(t.in_flight.is_empty() && t.written.is_empty());
                // Out of the transcript, with the turn it began, and queued.
                assert!(users(t).is_empty());
                assert!(t.turns.is_empty());
                assert_eq!(t.outbox.len(), 1);
                let held = &t.outbox[0];
                assert_eq!(
                    (held.id, held.state, held.unconfirmed),
                    (id, OutgoingState::Queued, true)
                );
                assert_eq!(held.delivery, delivery);
                assert!(t.items.iter().any(|i| matches!(
                    &i.kind,
                    ItemKind::Notice { text, .. } if text.contains("may have been delivered")
                )));

                // Nothing goes on its own, and a new message waits behind it.
                assert!(t.take_queued_batch().is_empty());
                t.queue_from("And then this".into(), Vec::new(), None, cx);
                assert_eq!(t.outbox.len(), 2);
                assert!(users(t).is_empty());
                let behind = t.outbox[1].id;
                assert!(!t.outbox[1].unconfirmed);

                // Send again: it goes (it isn't held behind itself), once.
                t.send_queued(id, cx);
                assert_eq!(users(t), ["Deploy it"], "it was dispatched");
                assert!(t.outbox.iter().all(|o| o.text != "Deploy it"));
                assert!(!t.has_unconfirmed());
                assert_eq!(t.outbox.iter().map(|o| o.id).collect::<Vec<_>>(), [behind]);
            });
        });
    }

    #[test]
    fn discarding_a_maybe_delivered_message_drops_it_and_frees_the_queue() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                // A steered message is written, unacknowledged, too.
                written_turn_start(t, "First", cx);
                t.outbox.push(Outgoing {
                    id: 50,
                    text: "Steered".into(),
                    attachments: Vec::new(),
                    state: OutgoingState::Steering,
                    submitted_at_ms: None,
                    delivery: new_delivery_id(),
                    unconfirmed: false,
                    envelope: Envelope::default(),
                });
                push_written(&mut t.written, Some(50), Some("Steered".into()));
                t.handle_event(0, AgentEvent::Exited { code: None }, cx);
                assert!(t.outbox.iter().all(|o| o.unconfirmed && o.state == OutgoingState::Queued));
                assert_eq!(t.outbox.len(), 2);

                let ids: Vec<u64> = t.outbox.iter().map(|o| o.id).collect();
                assert!(t.unqueue(ids[0], cx).is_some());
                assert!(t.has_unconfirmed(), "the other still waits for the user");
                assert!(t.unqueue(ids[1], cx).is_some());
                assert!(t.outbox.is_empty());
                assert!(users(t).is_empty());
            });
        });
    }

    /// The write itself failed: the agent never read it, so it's queued to
    /// go again, not marked as maybe delivered.
    #[test]
    fn a_proven_unread_turn_start_goes_back_to_queued() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                let id = written_turn_start(t, "Hello", cx);
                let turn_id = t.active_turn.clone().unwrap();
                t.handle_event(
                    0,
                    AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: "write failed".into(),
                        origin: protocol::DeliveryOrigin::TurnStart { turn_id, written_count: 1 },
                    },
                    cx,
                );
                assert!(!t.is_running());
                assert!(users(t).is_empty());
                assert!(t.turns.is_empty());
                assert!(t.written.is_empty());
                assert_eq!(t.outbox.len(), 1);
                assert_eq!(t.outbox[0].id, id);
                assert!(t.outbox[0].sendable());
            });
        });
    }

    /// Saved with a message in flight: a restart in place (the process is
    /// handed over) keeps it written; a quit holds it as maybe delivered.
    #[test]
    fn a_written_message_survives_a_restart_in_place() {
        let app = gpui::TestAppContext::single();
        let bytes = app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                written_turn_start(t, "Hello", cx);
                store::encode_thread(&t.snapshot().unwrap()).unwrap()
            })
        });
        let snapshot = || serde_json::from_slice::<store::ThreadSnapshot>(&bytes).unwrap();
        let kept = Thread::from_snapshot_as_is(snapshot());
        assert_eq!(kept.in_flight.len(), 1);
        assert_eq!(users(&kept), ["Hello"]);
        assert!(kept.outbox.is_empty());
        assert!(kept.next_outgoing_id > kept.in_flight[0].message.id);

        let quit = Thread::from_snapshot(snapshot());
        assert!(quit.in_flight.is_empty());
        assert!(users(&quit).is_empty());
        assert_eq!(quit.outbox.len(), 1);
        assert!(quit.outbox[0].unconfirmed);
    }

    /// Rows saved before delivery states load: no `in_flight`, outbox
    /// entries without a delivery id or flag (queued, free to go).
    #[test]
    fn old_rows_load_without_delivery_states() {
        let thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let bytes = store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        let mut row: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(row.get("in_flight").is_none(), "not written when empty");
        row["outbox"] = serde_json::json!([{"id": 3, "text": "hi", "state": "Queued"}]);
        let back = Thread::from_snapshot(serde_json::from_value(row).unwrap());
        assert!(back.in_flight.is_empty());
        assert_eq!(back.outbox.len(), 1);
        assert!(back.outbox[0].sendable());
        assert!(!back.outbox[0].delivery.is_empty());
        assert_eq!(back.next_outgoing_id, 4);
    }

    /// The session couldn't be brought into the new config folder: the
    /// message stays queued, with a notice, and sending it from the queue
    /// tries again.
    #[test]
    fn a_failed_session_copy_keeps_the_message_queued() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some(agent::CLAUDE.into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.session_id = Some("s1".into());
                let failures = [
                    Err(anyhow::anyhow!("disk full")),
                    Ok(config_dir::Resume::SourceMissing("/tmp/hal-a".into())),
                ];
                for result in failures {
                    let id = t.hold(
                        Message {
                            text: "Carry on".into(),
                            attachments: Vec::new(),
                            envelope: Envelope::default(),
                            submitted_at_ms: None,
                            delivery: None,
                            unconfirmed: false,
                        },
                        Foreground::Keep,
                        cx,
                    );
                    t.resume_pending = Some(id);
                    t.resume_ready("/tmp/hal-b".into(), result, cx);
                    assert_eq!(t.resume_pending, None);
                    assert_eq!(t.resume_prepared, None, "the next send tries again");
                    assert_eq!(t.outbox.len(), 1);
                    assert!(t.outbox[0].sendable());
                    assert!(users(t).is_empty());
                    assert!(matches!(
                        t.items.last().map(|i| &i.kind),
                        Some(ItemKind::Notice { error: true, text }) if text.contains("still queued")
                    ));
                    // It would be brought over again before it's sent.
                    assert_eq!(t.resume_to_prepare().as_deref(), Some("s1"));
                    t.outbox.clear();
                }
            });
        });
    }

    fn unconfirmed(id: u64, text: &str) -> Outgoing {
        Outgoing {
            id,
            text: text.into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: new_delivery_id(),
            unconfirmed: true,
            envelope: Envelope::default(),
        }
    }

    /// Two messages came back as maybe delivered on a Claude thread, whose
    /// session has to be brought into the config folder before anything
    /// goes. Send again on one sends exactly that one, once the session is
    /// there; the other keeps waiting for the user.
    #[test]
    fn send_again_survives_preparing_the_session() {
        let app = gpui::TestAppContext::single();
        let scratch = std::env::temp_dir().join(format!("hal-send-again-{}", uuid::Uuid::new_v4()));
        app.update(|cx| {
            let thread = cx.new(|_| {
                Thread::with_provider(
                    "/repo".into(),
                    None,
                    None,
                    PermissionMode::Auto,
                    Some(agent::CLAUDE.into()),
                )
            });
            thread.update(cx, |t, cx| {
                t.session_id = Some("s1".into());
                // Not the user's real config folder: nothing is read there.
                t.session_dir = Some(scratch.clone());
                t.outbox.push(unconfirmed(0, "First"));
                t.outbox.push(unconfirmed(1, "Second"));
                t.next_outgoing_id = 2;

                t.send_queued(0, cx);
                assert!(users(t).is_empty(), "held while the session is brought over");
                let held = t.resume_pending.or_else(|| t.provider_pending.as_ref().map(|p| p.id));
                assert!(held.is_some());
                assert!(t.outbox.iter().all(|o| o.unconfirmed), "it keeps its mark meanwhile");

                // A second click while it's prepared changes nothing.
                let before: Vec<_> = t.outbox.iter().map(|o| (o.id, o.text.clone())).collect();
                t.send_queued(held.unwrap(), cx);
                assert_eq!(
                    t.outbox.iter().map(|o| (o.id, o.text.clone())).collect::<Vec<_>>(),
                    before
                );
                assert_eq!(
                    t.resume_pending.or_else(|| t.provider_pending.as_ref().map(|p| p.id)),
                    held
                );

                // Whatever it waited for is done.
                if t.resume_pending.is_none() {
                    t.provider_pending = None;
                    t.resume_pending = held;
                }
                // Brought into the folder sessions start in now (only its
                // path is used here).
                t.resume_ready(config_dir::current(), Ok(config_dir::Resume::Ready), cx);
                assert_eq!(users(t), ["First"]);
                assert_eq!(t.outbox.len(), 1);
                assert_eq!((t.outbox[0].id, t.outbox[0].unconfirmed), (1, true));
            });
        });
    }

    /// Idle with two plain messages queued, "Send now" on the second sends
    /// that one, not the older one.
    #[test]
    fn send_now_sends_the_message_clicked() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                t.outbox.push(Outgoing { unconfirmed: false, ..unconfirmed(0, "Older") });
                t.outbox.push(Outgoing { unconfirmed: false, ..unconfirmed(1, "Clicked") });
                t.next_outgoing_id = 2;
                t.send_queued(1, cx);
                assert_eq!(users(t), ["Clicked"]);
                assert_eq!(t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(), ["Older"]);
            });
        });
    }

    /// Idle, with an older message still queued (a failed copy or write
    /// left it): a new message goes behind it, not ahead.
    #[test]
    fn a_new_message_doesnt_overtake_an_older_queued_one() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                t.outbox.push(Outgoing { unconfirmed: false, ..unconfirmed(0, "Deploy it") });
                t.next_outgoing_id = 1;
                t.send("Then check the logs".into(), Vec::new(), cx);
                assert_eq!(users(t), ["Deploy it"]);
                assert_eq!(
                    t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(),
                    ["Then check the logs"]
                );
            });
        });
    }

    /// A queue held on a maybe-delivered message waits on the user.
    #[test]
    fn a_maybe_delivered_message_needs_the_user() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        assert!(!thread.needs_user());
        thread.outbox.push(unconfirmed(0, "Deploy it"));
        assert!(thread.needs_user());
    }

    /// Withdrawing a message from the middle of the transcript redraws
    /// what moved into its place.
    #[test]
    fn withdrawing_marks_the_transcript_dirty() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = test_thread(cx);
            thread.update(cx, |t, cx| {
                written_turn_start(t, "Hello", cx);
                t.notice("Something happened", false);
                let at = t.items.len() - 2;
                let _ = t.take_dirty();
                assert!(t.withdraw_in_flight(None, true));
                assert!(t.take_dirty().is_some_and(|from| from <= at));
            });
        });
    }
}
