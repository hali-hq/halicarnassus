//! What the apps get: the wire's types reshaped for the UI (markdown parsed,
//! tool input pretty-printed, numbers as the platforms' signed integers).
//!
//! These are the core's own types rather than UniFFI wrappers of the wire's,
//! so the protocol crate stays free of binding concerns.

use std::sync::Arc;

use hal_remote_proto as proto;

use crate::Secret;
use crate::markdown::{self, MdBlock};
use crate::tool_input::{self, InputView};

/// Where the connection to the Mac stands.
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum ConnectionState {
    /// No Mac to talk to: pair first.
    NotPaired,
    /// Opening the socket or saying hello. `attempt`: failures in a row before
    /// this one.
    Connecting {
        attempt: u32,
    },
    /// Pairing: show `code` ("123 456") and ask the user to check the Mac
    /// shows the same, then [`crate::HalClient::confirm_pairing`].
    /// `confirmed`: they did; now waiting for Allow on the Mac.
    Pairing {
        code: String,
        confirmed: bool,
    },
    Connected {
        host_name: String,
        host_version: String,
    },
    /// Lost or couldn't connect; tries again in `retry_in_ms`.
    /// `unknown_device`: a refusal said the Mac doesn't know this device
    /// (unauthenticated, so only a hint to offer pairing again).
    Waiting {
        attempt: u32,
        retry_in_ms: u64,
        error: String,
        unknown_device: bool,
    },
    /// Disconnected on purpose (the app went to the background).
    Paused,
    /// The Mac itself (over the secure channel) turned this device away: the
    /// user declined pairing, or another protocol. Doesn't retry.
    Refused {
        message: String,
    },
    /// No way to the Mac from the phone's network now (not on its local
    /// network, no Tailscale): `reason` says what would help. Tries again when
    /// the network changes.
    Unreachable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ProjectInfo {
    pub path: String,
    pub name: String,
    /// An image ref for [`crate::HalClient::image`].
    pub icon: Option<String>,
    /// Its threads' ids in the user's order.
    pub threads: Vec<String>,
    /// Whether the project is in a git repository with a main checkout (so a
    /// new thread can start in a new worktree). `None` from an older Mac.
    /// Always `Some(false)` for the "No project" group.
    pub git: Option<bool>,
    /// The "No project" group: `path` is [`crate::projectless_key`], not a
    /// folder. Start its threads with [`NewThreadOptions::projectless`];
    /// offer no worktree, terminal, files or project panels for it.
    #[uniffi(default = false)]
    pub projectless: bool,
    /// Whether its new threads start with Orchestrate on unless the user
    /// says otherwise (the project's setting on the Mac). `None`: the Mac
    /// can't start one that way (an older one, or its Orchestrator plugin is
    /// off), so offer it no Orchestrate.
    #[uniffi(default = None)]
    pub orchestrate: Option<bool>,
}

impl From<proto::Project> for ProjectInfo {
    fn from(p: proto::Project) -> Self {
        // Marked by the flag, or by the key from a Mac that left the flag
        // out: never a folder with git either way.
        let projectless = p.projectless || p.path == proto::PROJECTLESS_KEY;
        ProjectInfo {
            path: p.path,
            name: p.name,
            icon: p.icon.map(|i| i.0),
            threads: p.threads,
            git: if projectless { Some(false) } else { p.git },
            projectless,
            orchestrate: p.orchestrate,
        }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ThreadInfo {
    pub id: String,
    pub title: Option<String>,
    pub project: String,
    pub cwd: String,
    pub branch: Option<String>,
    /// How that worktree's branch stands against the default branch; `None`
    /// while unknown, outside a worktree, or from an older Mac. Defaults to
    /// `None` in Kotlin and Swift, so code making one needn't name it.
    #[uniffi(default = None)]
    pub worktree_status: Option<WorktreeStatus>,
    pub running: bool,
    pub needs_input: bool,
    pub pending_question: bool,
    pub bg_agents: i32,
    pub bg_commands: i32,
    pub unseen: bool,
    /// Its last turn ended on a question to the user: the item id of that
    /// message, so a dismissal of it can tell a new question. `None` while a
    /// turn runs and from an older Mac. Defaults to `None` in Kotlin and
    /// Swift.
    #[uniffi(default = None)]
    pub asked: Option<u64>,
    pub background: bool,
    /// Unix seconds.
    pub updated_at: i64,
    pub parent: Option<String>,
    /// The model as the Mac stores it.
    pub model: Option<String>,
    /// The [`ModelInfo::value`] it's listed under, to mark it in a picker.
    pub model_id: Option<String>,
    /// What to call it ("Opus 5.5"): the desktop's name, or one made from
    /// `model` when an older Mac doesn't say.
    pub model_name: Option<String>,
    /// The effort it runs at, as the desktop shows it: its chosen one if its
    /// model takes it, else high (or the model's top level). `None` for a
    /// model without levels.
    pub effort: Option<String>,
    /// The efforts its model takes (empty: none, or the Mac doesn't know).
    pub effort_levels: Vec<String>,
    /// The provider it runs on ("Claude Code"), as [`ModelInfo::provider`]
    /// names it. `None` from an older Mac. Defaults to `None` in Kotlin and
    /// Swift.
    #[uniffi(default = None)]
    pub provider: Option<String>,
    /// It has had a session, so another provider's model hands it over
    /// (see [`crate::HalClient::set_model`]). False from an older Mac.
    /// Defaults to false in Kotlin and Swift.
    #[uniffi(default = false)]
    pub started: bool,
    /// The account it runs on (its provider's), when its provider has more
    /// than one on the Mac: its initials go beside the model. Defaults to
    /// `None` in Kotlin and Swift.
    #[uniffi(default = None)]
    pub account: Option<AccountInfo>,
    pub mode: Option<PermissionMode>,
    /// How full its context window is, once its agent has said.
    pub context: Option<ContextInfo>,
    /// Messages waiting in the thread's outbox (queued or steering, not yet in
    /// the transcript).
    pub outbox: Vec<OutgoingMessage>,
    /// When it was archived (Unix seconds): only for a thread from
    /// [`crate::HalClient::archived_threads`]. Defaults to `None` in Kotlin
    /// and Swift.
    #[uniffi(default = None)]
    pub archived_at: Option<i64>,
    /// Which archiving of it this is: what the archive's calls
    /// ([`crate::HalClient::open_archived`] and the rest) take back, as
    /// is. Only for an archived thread. Defaults to `None` in Kotlin and
    /// Swift.
    #[uniffi(default = None)]
    pub archive_gen: Option<u64>,
    /// Secrets its agent asked for, oldest first: each a password box in
    /// the thread, answered with [`crate::HalClient::answer_secret`]. Empty
    /// from an older Mac; defaults to empty in Kotlin and Swift.
    #[uniffi(default = [])]
    pub secret_requests: Vec<SecretRequestInfo>,
    /// One line on what it does or waits on ("Bash: cargo test", the
    /// question it asked): At a glance shows it. `None` from an older Mac.
    /// Defaults to `None` in Kotlin and Swift.
    #[uniffi(default = None)]
    pub status_line: Option<String>,
    /// When its running turn started, in Unix milliseconds on the Mac's
    /// clock. `None` while idle and from an older Mac. Defaults to `None`
    /// in Kotlin and Swift.
    #[uniffi(default = None)]
    pub turn_started_at: Option<i64>,
}

/// A secret an agent asked the user for: its name and why. Never the value.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SecretRequestInfo {
    pub id: String,
    pub name: String,
    pub why: String,
}

/// How a thread's worktree branch stands against its repository's default
/// branch: the branch icon's color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum WorktreeStatus {
    /// Clean, and no commits since the branch was made (faint).
    Fresh,
    /// Uncommitted changes, or commits the default branch doesn't have
    /// (amber).
    Unmerged,
    /// Clean, and all its commits are in the default branch (green, the
    /// merge icon).
    Merged,
}

impl WorktreeStatus {
    /// From the wire; a state this build doesn't know is unknown.
    fn from_wire(status: proto::WorktreeStatus) -> Option<Self> {
        match status {
            proto::WorktreeStatus::Fresh => Some(Self::Fresh),
            proto::WorktreeStatus::Unmerged => Some(Self::Unmerged),
            proto::WorktreeStatus::Merged => Some(Self::Merged),
            proto::WorktreeStatus::Unknown => None,
        }
    }
}

/// Whether a waiting outbox message is already steering the agent or queued for
/// after the running turn ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum OutgoingState {
    Steering,
    Queued,
}

/// A message waiting in a thread's outbox on the Mac.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct OutgoingMessage {
    pub id: i64,
    pub text: String,
    pub state: OutgoingState,
    pub attachments: i32,
    pub sender: Option<String>,
}

impl OutgoingMessage {
    fn from_wire(o: proto::Outgoing) -> Option<Self> {
        let state = match o.state {
            proto::OutgoingState::Steering => OutgoingState::Steering,
            proto::OutgoingState::Queued => OutgoingState::Queued,
            proto::OutgoingState::Unknown => return None,
        };
        Some(OutgoingMessage {
            id: to_i64(o.id),
            text: o.text,
            state,
            attachments: i32::try_from(o.attachments).unwrap_or(i32::MAX),
            sender: o.sender.map(display_sender),
        })
    }
}

const LEGACY_MOBILE_PREFIX: &str = "the mobile app · ";

/// Drop the legacy `"the mobile app · "` prefix sent by older Macs so user
/// messages from a phone show only the device name.
fn display_sender(sender: String) -> String {
    sender.strip_prefix(LEGACY_MOBILE_PREFIX).map(str::to_owned).unwrap_or(sender)
}

fn display_sender_str(sender: &str) -> String {
    sender.strip_prefix(LEGACY_MOBILE_PREFIX).unwrap_or(sender).to_owned()
}

/// Fallback for older hosts that don't send `from_other`: thread and session
/// labels are quoted (`“…”`) or start with `"thread "`.
fn legacy_sender_is_other(sender: &str) -> bool {
    (sender.starts_with('“') && sender.ends_with('”')) || sender.starts_with("thread ")
}

impl From<proto::ThreadSummary> for ThreadInfo {
    fn from(t: proto::ThreadSummary) -> Self {
        let effort = pinned_effort(t.effort.as_deref(), &t.effort_levels);
        let model_name = t.model_name.or_else(|| t.model.as_deref().map(fallback_model_name));
        ThreadInfo {
            id: t.id,
            title: t.title,
            project: t.project,
            cwd: t.cwd,
            branch: t.branch,
            worktree_status: t.worktree_status.and_then(WorktreeStatus::from_wire),
            running: t.status == proto::ThreadStatus::Running,
            needs_input: t.needs_input,
            pending_question: t.pending_question,
            bg_agents: i32::try_from(t.bg_agents).unwrap_or(i32::MAX),
            bg_commands: i32::try_from(t.bg_commands).unwrap_or(i32::MAX),
            unseen: t.unseen,
            asked: t.asked,
            background: t.background,
            updated_at: to_i64(t.updated_at),
            parent: t.parent,
            model: t.model,
            model_id: t.model_id,
            model_name,
            effort,
            effort_levels: t.effort_levels,
            provider: t.provider,
            started: t.started,
            // An older Mac names only a Claude thread's, in `account`.
            account: t.provider_account.or(t.account).map(Into::into),
            mode: t.mode.and_then(PermissionMode::from_wire),
            context: t.context.map(Into::into),
            outbox: t.outbox.into_iter().filter_map(OutgoingMessage::from_wire).collect(),
            archived_at: t.archived_at.map(to_i64),
            archive_gen: t.archive_gen,
            secret_requests: t
                .secret_requests
                .into_iter()
                .map(|r| SecretRequestInfo { id: r.id, name: r.name, why: r.why })
                .collect(),
            status_line: t.status_line,
            turn_started_at: t.turn_started_at.map(to_i64),
        }
    }
}

/// The desktop's pick when a thread hasn't chosen an effort its model takes.
fn pinned_effort(current: Option<&str>, levels: &[String]) -> Option<String> {
    if let Some(effort) = current.filter(|e| levels.iter().any(|l| l == e)) {
        return Some(effort.to_owned());
    }
    if levels.iter().any(|l| l == "high") {
        return Some("high".to_owned());
    }
    levels.last().cloned()
}

/// A model's name from its value alone ("hal.codex:gpt-5.5" → "gpt-5.5"):
/// for an older Mac's summary, which has no name.
fn fallback_model_name(model: &str) -> String {
    model.split_once(':').map_or(model, |(_, bare)| bare).to_owned()
}

/// How close a context window is to filling (auto-compaction, or its hard
/// limit): the meter's color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ContextLevel {
    Calm,
    /// From 75% of the way.
    Warning,
    /// From 90%.
    Danger,
}

/// A thread's context window, for its composer's meter and breakdown.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ContextInfo {
    pub total_tokens: i64,
    pub max_tokens: i64,
    /// Auto-compaction starts here; `None` when it's off.
    pub auto_compact_at: Option<i64>,
    /// How full: 0 to 1.
    pub fraction: f32,
    pub level: ContextLevel,
    /// What takes room, in the agent's order (non-empty only).
    pub used: Vec<ContextSliceInfo>,
    /// What "messages" is made of.
    pub message_parts: Vec<ContextSliceInfo>,
    /// Kept for auto-compaction (0 when there's none).
    pub buffer_tokens: i64,
    /// Free room; `None` when the agent didn't say (no row for it then).
    pub free_tokens: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ContextSliceInfo {
    /// Stable (`messages`, `system_tools`, …); empty for a message part.
    pub id: String,
    pub name: String,
    pub tokens: i64,
}

impl From<proto::ContextUsage> for ContextInfo {
    fn from(c: proto::ContextUsage) -> Self {
        let fraction = (c.total_tokens as f64 / c.max_tokens.max(1) as f64).clamp(0., 1.) as f32;
        // An auto-compaction point of 0 means none, not "already past it".
        let auto_compact_at = c.auto_compact_at.filter(|&n| n > 0);
        let limit = auto_compact_at.unwrap_or(c.max_tokens).max(1);
        let level = c.total_tokens as f64 / limit as f64;
        let level = if level >= 0.9 {
            ContextLevel::Danger
        } else if level >= 0.75 {
            ContextLevel::Warning
        } else {
            ContextLevel::Calm
        };
        let tokens_of = |kind: proto::ContextKind| {
            c.slices
                .iter()
                .filter(|s| s.kind == kind)
                .map(|s| s.tokens)
                .fold(0u64, u64::saturating_add)
        };
        let buffer_tokens = to_i64(tokens_of(proto::ContextKind::Buffer));
        let free_tokens = c
            .slices
            .iter()
            .any(|s| s.kind == proto::ContextKind::Free)
            .then(|| to_i64(tokens_of(proto::ContextKind::Free)));
        let used = c
            .slices
            .into_iter()
            .filter(|s| s.kind == proto::ContextKind::Used && s.tokens > 0)
            .map(|s| ContextSliceInfo { id: s.id, name: s.name, tokens: to_i64(s.tokens) })
            .collect();
        let message_parts = c
            .message_parts
            .into_iter()
            .filter(|p| p.tokens > 0)
            .map(|p| ContextSliceInfo { id: String::new(), name: p.name, tokens: to_i64(p.tokens) })
            .collect();
        ContextInfo {
            total_tokens: to_i64(c.total_tokens),
            max_tokens: to_i64(c.max_tokens),
            auto_compact_at: auto_compact_at.map(to_i64),
            fraction,
            level,
            used,
            message_parts,
            buffer_tokens,
            free_tokens,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NotificationKind {
    Finished,
    NeedsInput,
    Failed,
    /// From a newer Mac: a plain notification.
    Other,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct NotificationInfo {
    pub thread: String,
    /// A turn that ended on a question comes as `Finished` with [`Self::asked`]
    /// set, so an app that doesn't know questions yet shows it as finished.
    pub kind: NotificationKind,
    pub title: String,
    /// For a question, the question.
    pub body: String,
    /// The turn ended on a question to the user. Defaults to false in Kotlin
    /// and Swift.
    #[uniffi(default = false)]
    pub asked: bool,
}

impl From<proto::Notification> for NotificationInfo {
    fn from(n: proto::Notification) -> Self {
        let asked = n.kind == proto::NotificationKind::Asked;
        let kind = match n.kind {
            proto::NotificationKind::Finished | proto::NotificationKind::Asked => {
                NotificationKind::Finished
            }
            proto::NotificationKind::NeedsInput => NotificationKind::NeedsInput,
            proto::NotificationKind::Failed => NotificationKind::Failed,
            proto::NotificationKind::Unknown => NotificationKind::Other,
        };
        NotificationInfo { thread: n.thread, kind, title: n.title, body: n.body, asked }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ModelInfo {
    /// What [`NewThreadOptions::model`] takes.
    pub value: String,
    pub display_name: String,
    pub provider: String,
    pub effort_levels: Vec<String>,
    pub default: bool,
    /// The account it runs on: a provider with more than one has each of
    /// its models listed once per account. Defaults to `None` in Kotlin and
    /// Swift.
    #[uniffi(default = None)]
    pub account: Option<AccountInfo>,
    /// A sub-heading under its provider (and account) in a picker, for
    /// providers that route to several back ends. `None` from an older Mac.
    /// Defaults to `None` in Kotlin and Swift.
    #[uniffi(default = None)]
    pub group: Option<String>,
    /// The permission modes a thread on it may use, its provider's choice;
    /// the first is the one to switch to. Empty (from an older Mac too):
    /// every mode. Defaults to empty in Kotlin and Swift.
    #[uniffi(default = [])]
    pub modes: Vec<PermissionMode>,
    /// Its provider's icon name, built-in or a plugin's own
    /// (`HalClient::icon` draws either). `None` (from an older Mac too):
    /// the neutral `bot`. Defaults to `None` in Kotlin and Swift.
    #[uniffi(default = None)]
    pub icon: Option<String>,
}

impl From<proto::Model> for ModelInfo {
    fn from(m: proto::Model) -> Self {
        ModelInfo {
            value: m.value,
            display_name: m.display_name,
            provider: m.provider,
            effort_levels: m.effort_levels,
            default: m.default,
            account: None,
            group: m.group,
            modes: m.modes.into_iter().filter_map(PermissionMode::from_wire).collect(),
            icon: m.icon,
        }
    }
}

/// One of a provider's accounts on the Mac.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AccountInfo {
    pub id: String,
    /// What the user called it ("Work").
    pub name: String,
    /// Its badge ("W").
    pub initials: String,
}

impl From<proto::Account> for AccountInfo {
    fn from(a: proto::Account) -> Self {
        AccountInfo { id: a.id, name: a.name, initials: a.initials }
    }
}

/// Each provider's accounts, with the models each offers (empty: all).
type AccountsByProvider = Vec<(String, Vec<(Vec<String>, AccountInfo)>)>;

/// The models to offer: each provider's once per account of it that offers
/// them (the default first, which alone keeps the default mark), a provider
/// with no accounts listed as it is. `accounts` is by provider
/// ([`proto::ProviderAccounts::catalog`]); ids can repeat across providers.
pub(crate) fn models_by_account(
    models: Vec<proto::Model>,
    accounts: Vec<proto::ProviderAccounts>,
) -> Vec<ModelInfo> {
    // Each with the models it offers: all of its provider's when the Mac
    // didn't say.
    let accounts: AccountsByProvider = accounts
        .into_iter()
        .map(|p| {
            let list = p.accounts.into_iter();
            (p.provider, list.map(|mut a| (std::mem::take(&mut a.models), a.into())).collect())
        })
        .collect();
    let mut out = Vec::new();
    for m in models {
        let provider = proto::provider_of(&m.value);
        let Some((_, accounts)) =
            accounts.iter().find(|(p, list)| p == provider && !list.is_empty())
        else {
            out.push(m.into());
            continue;
        };
        for (ix, (offers, account)) in accounts.iter().enumerate() {
            if !offers.is_empty() && !offers.contains(&m.value) {
                continue;
            }
            let mut info = ModelInfo::from(m.clone());
            info.default &= ix == 0;
            info.account = Some(account.clone());
            out.push(info);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PermissionMode {
    Auto,
    Ask,
    AcceptEdits,
    Plan,
    FullAccess,
}

impl PermissionMode {
    /// `None` for one from a newer Mac.
    fn from_wire(mode: proto::PermissionMode) -> Option<Self> {
        Some(match mode {
            proto::PermissionMode::Auto => PermissionMode::Auto,
            proto::PermissionMode::Ask => PermissionMode::Ask,
            proto::PermissionMode::AcceptEdits => PermissionMode::AcceptEdits,
            proto::PermissionMode::Plan => PermissionMode::Plan,
            proto::PermissionMode::FullAccess => PermissionMode::FullAccess,
            proto::PermissionMode::Unknown => return None,
        })
    }
}

impl From<PermissionMode> for proto::PermissionMode {
    fn from(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::Auto => proto::PermissionMode::Auto,
            PermissionMode::Ask => proto::PermissionMode::Ask,
            PermissionMode::AcceptEdits => proto::PermissionMode::AcceptEdits,
            PermissionMode::Plan => proto::PermissionMode::Plan,
            PermissionMode::FullAccess => proto::PermissionMode::FullAccess,
        }
    }
}

/// How to start a thread. Left out: what the Mac gives a new thread there.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct NewThreadOptions {
    /// The project's folder. Ignored when `projectless`.
    pub cwd: String,
    pub prompt: String,
    /// Upload refs from [`crate::HalClient::upload`].
    pub images: Vec<String>,
    /// A branch name: work in a new worktree on it.
    pub worktree: Option<String>,
    /// Work in a new git worktree named automatically from the thread's title.
    pub new_worktree: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<PermissionMode>,
    /// The op ([`proto::NewThread::op`]) this action goes by: random, made
    /// by the app per action, so it can cancel it while held
    /// ([`crate::HalClient::cancel_held`]).
    pub op: String,
    /// A conversation with no project, in the "No project" group: the Mac
    /// makes its folder. Only to a Mac that offers it
    /// ([`crate::HalClient::supports_projectless`]). `cwd`, `worktree` and
    /// `new_worktree` are left out of the request.
    #[uniffi(default = false)]
    pub projectless: bool,
    /// The Claude account to run on ([`AccountInfo::id`], from the chosen
    /// [`ModelInfo::account`]); `None`: the default. Defaults to `None` in
    /// Kotlin and Swift.
    #[uniffi(default = None)]
    pub account: Option<String>,
    /// Start it with Orchestrate on, as the Mac's coordinator role: that
    /// role's model, effort and account win over these, and a Mac that can't
    /// give it refuses the start with the reason. Only for a project that
    /// offers it ([`ProjectInfo::orchestrate`]).
    #[uniffi(default = false)]
    pub orchestrate: bool,
}

/// The host's role a thread with Orchestrate on starts as.
const COORDINATOR: &str = "coordinator";

impl From<NewThreadOptions> for proto::NewThread {
    fn from(o: NewThreadOptions) -> Self {
        let projectless = o.projectless;
        proto::NewThread {
            mentions: Vec::new(),
            cwd: if projectless { String::new() } else { o.cwd },
            prompt: o.prompt,
            images: o.images.into_iter().map(proto::Upload).collect(),
            worktree: o.worktree.filter(|w| !projectless && !w.trim().is_empty()),
            new_worktree: o.new_worktree && !projectless,
            model: o.model,
            account: o.account,
            effort: o.effort,
            mode: o.mode.map(Into::into),
            title: None,
            projectless,
            op: Some(o.op),
            role: o.orchestrate.then(|| COORDINATOR.to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AnswerInfo {
    pub question: String,
    pub answer: String,
}

impl From<proto::Answer> for AnswerInfo {
    fn from(a: proto::Answer) -> Self {
        AnswerInfo { question: a.question, answer: a.answer }
    }
}

impl From<AnswerInfo> for proto::Answer {
    fn from(a: AnswerInfo) -> Self {
        proto::Answer { question: a.question, answer: a.answer }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ImageData {
    pub media_type: String,
    pub bytes: Vec<u8>,
    /// Its pixels per dp: draw it at its pixel size divided by this (a web
    /// picture the Mac drew from SVG is sharper than 1).
    pub scale: f32,
}

/// A pairing QR code, read. The code is a [`Secret`] so neither this nor
/// the generated Kotlin and Swift types ever print it.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PairingInfo {
    /// Where the Mac can be reached: pass to [`crate::HalClient::set_server`].
    pub paths: crate::MacPaths,
    pub code: Arc<Secret>,
}

// ---------------------------------------------------------------------------
// Transcripts

/// Changes to one open thread's transcript since the app last took them.
///
/// The app keeps a list where item `ix` sits at `ix - earlier`. With `reset`,
/// `items` is the whole list. Otherwise put each item at its place (replacing
/// what's there, or appending: new ones come in order), then cut the list to
/// `len - earlier`.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TranscriptPatch {
    pub thread: String,
    pub reset: bool,
    /// Items before the first one held, still on the Mac.
    pub earlier: i64,
    /// Items in the thread.
    pub len: i64,
    pub items: Vec<ItemView>,
    /// The first transcript arrived (an empty one shows "no messages" rather
    /// than a spinner).
    pub loaded: bool,
    pub loading_earlier: bool,
    /// Why it couldn't be opened, or earlier items couldn't be read.
    pub error: Option<String>,
}

impl TranscriptPatch {
    /// The client's raw patch as the app's views (parsing markdown), naming
    /// `plugins` as the Mac does and marking the code blocks `fences` claims.
    pub(crate) fn from_raw(
        patch: hal_remote_client::RawPatch,
        plugins: &[proto::PluginName],
        fences: &[proto::FenceClaim],
    ) -> Self {
        TranscriptPatch {
            thread: patch.thread,
            reset: patch.reset,
            earlier: to_i64(patch.earlier),
            len: to_i64(patch.len),
            items: patch
                .items
                .iter()
                .map(|item| item_view(item, item.ix, plugins, fences))
                .collect(),
            loaded: patch.loaded,
            loading_earlier: patch.loading_earlier,
            error: patch.error,
        }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ItemView {
    /// Stable for the thread's life: a list key.
    pub id: i64,
    pub ix: i64,
    pub at: Option<i64>,
    pub body: ItemBody,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
#[expect(
    clippy::large_enum_variant,
    reason = "made once per patch and handed to the app; UniFFI can't box a record"
)]
pub enum ItemBody {
    User {
        text: String,
        images: Vec<String>,
        sender: Option<String>,
        /// True when sent by another thread, a plugin, or an external session
        /// (not typed by the user on the Mac or on a phone).
        from_other: bool,
    },
    Assistant {
        blocks: Vec<MdBlock>,
        streaming: bool,
        /// Image refs of the pictures on the Mac it links to, in order (also
        /// on their links' spans, [`MdSpan::image`](crate::markdown::MdSpan)).
        images: Vec<String>,
    },
    Thinking {
        text: String,
        streaming: bool,
    },
    Tool {
        tool: ToolView,
    },
    TurnEnd {
        error: bool,
        subtype: String,
        duration_ms: Option<i64>,
        cost_usd: Option<f64>,
    },
    Notice {
        text: String,
        error: bool,
        /// A line across the transcript (a move to another account or
        /// provider), not a box.
        divider: bool,
        /// The thread's folder is gone and its messages wait: the buttons
        /// under the notice. None from an older Mac, and once one is picked.
        folder_gone: Option<FolderGoneView>,
    },
    /// A kind this app doesn't know: draw nothing.
    Unknown,
}

/// What a notice saying a thread's folder is gone offers, as buttons with
/// the Mac's labels. Each is a [`crate::HalClient::move_thread_to_folder`]:
/// to the thread's own folder ([`ThreadInfo::cwd`]) for "Recreate worktree",
/// to `continue_in` for the other.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FolderGoneView {
    /// The worktree's name, when "Recreate worktree" is on offer.
    pub recreate: Option<String>,
    /// The folder to carry on in, when "Continue in …" is on offer.
    pub continue_in: Option<String>,
    /// That button's label: "Continue in main checkout" beside "Recreate
    /// worktree", else "Continue in <folder's name>".
    pub continue_label: Option<String>,
}

impl From<&proto::FolderGone> for FolderGoneView {
    fn from(offer: &proto::FolderGone) -> Self {
        let continue_label = offer.continue_in.as_deref().map(|to| {
            if offer.recreate.is_some() {
                "Continue in main checkout".to_owned()
            } else {
                let name = to.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(to);
                format!("Continue in {name}")
            }
        });
        FolderGoneView {
            recreate: offer.recreate.clone(),
            continue_in: offer.continue_in.clone(),
            continue_label,
        }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ToolView {
    pub name: String,
    pub summary: String,
    /// The input, pretty-printed when it's whole JSON.
    pub input: String,
    pub output: Option<ToolOutputView>,
    pub permission: Option<PermissionState>,
    pub questions: Vec<QuestionView>,
    pub answers: Vec<AnswerInfo>,
    pub images: Vec<String>,
    /// What each of `images` shows, as the agent captioned it: always the
    /// same length as `images`, "" for one without.
    pub image_captions: Vec<String>,
    /// For a call of the Mac's own `hal` tool: how it reads, as the Mac's
    /// row does. Draw it instead of the name and summary.
    pub hal_call: Option<HalCallView>,
    /// For a finished, successful `hal call preview show` (or `show-at`)
    /// that showed pictures: draw it as a card of them instead of a tool row.
    /// The card ends a tool group (as a question card does), so it's always
    /// a row of its own, as the Mac's card is.
    pub preview: Option<PreviewCardView>,
    /// `input` is only the start of the input: the whole of it comes as
    /// [`crate::DetailPart::ToolInput`]. Known only from a Mac that sends
    /// item meta.
    #[uniffi(default = false)]
    pub input_truncated: bool,
    /// How `input` reads (a command, a diff, a checklist, a plan). `None`:
    /// show `input` itself, as for a cut or streaming one; the viewer reads
    /// the whole input ([`crate::read_tool_input`]). The source stays a tap
    /// away either way.
    #[uniffi(default = None)]
    pub input_view: Option<InputView>,
    /// How many steps its subagent took, and the last as a line, from a Mac
    /// that sends item meta. The open row fetches them all
    /// ([`crate::DetailPart::SubSteps`], read with [`crate::read_sub_steps`]).
    #[uniffi(default = 0)]
    pub steps: u32,
    #[uniffi(default = None)]
    pub last_step: Option<String>,
}

/// The pictures an agent showed the user with `hal call preview show`.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PreviewCardView {
    /// What the whole set is (`--title`), when the agent named it.
    pub title: Option<String>,
    /// The card's heading after "Preview · ": the title, else the picture's
    /// file name when it's one, else how many ("3 pictures").
    pub about: String,
    /// The picture the heading opens at, as the Mac's does: the call's start
    /// (`show-at`'s index), else 0.
    pub start: u32,
    pub pictures: Vec<PictureView>,
}

/// An image ref and what it shows.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PictureView {
    pub image: String,
    /// The agent's caption (`--caption`), if it gave one.
    pub caption: Option<String>,
}

/// A `hal` call read as what it does (see the `hal-call` crate).
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct HalCallView {
    /// "Halicarnassus · Thread · send d7faea42", beside the app's icon.
    pub title: String,
    /// The words the title leaves out (options, a message's text), on one
    /// line and cut short; often empty. Dimmer, after the title.
    pub detail: String,
    /// The whole command ("hal thread send d7faea42 -- 'Hi'"), for the
    /// expanded row instead of the input.
    pub command_line: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ToolOutputView {
    pub text: String,
    pub error: bool,
    pub truncated: bool,
    /// An Agent or Task call's report, whole and without Claude Code's
    /// frame, as markdown: draw it instead of `text`.
    #[uniffi(default = None)]
    pub report: Option<Vec<MdBlock>>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum PermissionState {
    Pending {
        description: Option<String>,
        can_remember: bool,
    },
    Allowed,
    Denied,
    /// From a newer Mac: show no buttons.
    Other,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct QuestionView {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOptionView>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct QuestionOptionView {
    pub label: String,
    pub description: String,
}

/// The view of `item`, placed at `ix` (its place in the app's list, which is
/// the item's own `ix` unless the list was reshaped since). `plugins` names
/// the plugins a `hal call` row mentions; `fences`, the code block languages
/// the Mac's plugins draw.
pub(crate) fn item_view(
    item: &proto::Item,
    ix: u64,
    plugins: &[proto::PluginName],
    fences: &[proto::FenceClaim],
) -> ItemView {
    let body = match &item.kind {
        proto::ItemKind::User { text, images, sender, from_other } => ItemBody::User {
            text: text.clone(),
            images: images.iter().map(|i| i.0.clone()).collect(),
            from_other: from_other
                .unwrap_or_else(|| sender.as_deref().is_some_and(legacy_sender_is_other)),
            sender: sender.as_deref().map(display_sender_str),
        },
        proto::ItemKind::Assistant { text, streaming, images } => {
            let linked: Vec<(String, String)> =
                images.iter().map(|i| (i.target.clone(), i.image.0.clone())).collect();
            let mut refs: Vec<String> = Vec::new();
            for (_, image) in &linked {
                if !refs.contains(image) {
                    refs.push(image.clone());
                }
            }
            ItemBody::Assistant {
                blocks: markdown::parse_linking(text, &linked, fences),
                streaming: *streaming,
                images: refs,
            }
        }
        proto::ItemKind::Thinking { text, streaming } => {
            ItemBody::Thinking { text: text.clone(), streaming: *streaming }
        }
        proto::ItemKind::Tool(tool) => {
            let meta = item.meta.as_ref().and_then(|meta| meta.tool.as_ref());
            ItemBody::Tool { tool: tool_view(tool, meta, plugins) }
        }
        proto::ItemKind::TurnEnd { error, subtype, duration_ms, cost_usd } => ItemBody::TurnEnd {
            error: *error,
            subtype: subtype.clone(),
            duration_ms: duration_ms.map(to_i64),
            cost_usd: *cost_usd,
        },
        proto::ItemKind::Notice { text, error, divider, folder_gone } => ItemBody::Notice {
            text: text.clone(),
            error: *error,
            divider: *divider,
            folder_gone: folder_gone.as_ref().map(FolderGoneView::from),
        },
        proto::ItemKind::Unknown => ItemBody::Unknown,
    };
    ItemView { id: to_i64(item.id), ix: to_i64(ix), at: item.at.map(to_i64), body }
}

/// `meta`: what the Mac says of the whole call, if it sends item meta.
fn tool_view(
    tool: &proto::Tool,
    meta: Option<&proto::ToolMeta>,
    plugins: &[proto::PluginName],
) -> ToolView {
    // `None` when it isn't whole JSON (cut short, or still streaming in).
    let input = serde_json::from_str::<serde_json::Value>(&tool.input).ok();
    let call = (tool.name == hal_call::TOOL).then(|| hal_call_words(tool, input.as_ref()));
    // Older Macs send no captions; a newer one sends them aligned.
    let image_captions: Vec<String> = (0..tool.images.len())
        .map(|i| tool.image_captions.get(i).cloned().unwrap_or_default())
        .collect();
    ToolView {
        // The whole input, as JSON, is longer than what came.
        input_truncated: meta.is_some_and(|meta| meta.input_bytes > tool.input.len() as u64),
        input_view: input
            .as_ref()
            .filter(|_| meta.is_none_or(|meta| meta.input_bytes <= tool.input.len() as u64))
            .and_then(|input| tool_input::read(&tool.name, input)),
        steps: meta.map_or(0, |meta| meta.sub_steps),
        last_step: meta.and_then(|meta| meta.last_step.clone()),
        preview: call.as_ref().and_then(|call| preview_card(tool, call, &image_captions)),
        hal_call: call.map(|call| hal_call_view(call.words, call.command_line, plugins)),
        image_captions,
        name: tool.name.clone(),
        summary: tool.summary.clone(),
        // Indented for reading; anything else as it came.
        input: input
            .as_ref()
            .and_then(|value| serde_json::to_string_pretty(value).ok())
            .unwrap_or_else(|| tool.input.clone()),
        output: tool.output.as_ref().map(|o| ToolOutputView {
            report: (matches!(tool.name.as_str(), "Agent" | "Task") && !o.error && !o.truncated)
                .then(|| markdown::parse_linking(&hal_call::agent_report(&o.text), &[], &[])),
            text: o.text.clone(),
            error: o.error,
            truncated: o.truncated,
        }),
        permission: tool.permission.as_ref().map(|p| match p {
            proto::Permission::Pending { description, can_remember } => PermissionState::Pending {
                description: description.clone(),
                can_remember: *can_remember,
            },
            proto::Permission::Allowed => PermissionState::Allowed,
            proto::Permission::Denied => PermissionState::Denied,
            proto::Permission::Unknown => PermissionState::Other,
        }),
        questions: tool
            .questions
            .iter()
            .map(|q| QuestionView {
                question: q.question.clone(),
                header: q.header.clone(),
                options: q
                    .options
                    .iter()
                    .map(|o| QuestionOptionView {
                        label: o.label.clone(),
                        description: o.description.clone(),
                    })
                    .collect(),
                multi_select: q.multi_select,
            })
            .collect(),
        answers: tool.answers.iter().cloned().map(Into::into).collect(),
        images: tool.images.iter().map(|i| i.0.clone()).collect(),
    }
}

/// A `hal` call's words and its command line.
struct HalWords {
    words: Vec<String>,
    command_line: String,
    /// The words are the input's. Otherwise they're the summary's, which
    /// keeps the shell's quotes (`--title 'Tab bar'` is two words there).
    exact: bool,
}

/// A `hal` call's words: from its input, or, when the input was cut short
/// or isn't there, from the summary (the Mac's own command line, itself cut
/// short past a line's worth).
fn hal_call_words(tool: &proto::Tool, input: Option<&serde_json::Value>) -> HalWords {
    match input.and_then(hal_words) {
        Some(words) => {
            let command_line = hal_call::command_line(&words);
            HalWords { words, command_line, exact: true }
        }
        None => HalWords {
            words: hal_call::words_from_summary(&tool.summary),
            command_line: tool.summary.clone(),
            exact: false,
        },
    }
}

/// How a `hal` call reads.
fn hal_call_view(
    words: Vec<String>,
    command_line: String,
    plugins: &[proto::PluginName],
) -> HalCallView {
    // The first match, as `hal call` picks one.
    let name = |given: &str| {
        plugins.iter().find(|p| hal_call::plugin_matches(&p.id, given)).map(|p| p.name.clone())
    };
    let call = hal_call::describe(&words, &name);
    HalCallView { title: call.title, detail: call.detail, command_line }
}

/// The card for `hal call preview show|show-at` once it succeeded and showed
/// pictures. Its title comes from the input's words; when there are none
/// (cut short) or they don't read, the card has no title.
fn preview_card(
    tool: &proto::Tool,
    call: &HalWords,
    captions: &[String],
) -> Option<PreviewCardView> {
    let [word, plugin, method, rest @ ..] = call.words.as_slice() else { return None };
    let is_show = word == "call"
        && hal_call::is_preview(plugin)
        && matches!(method.as_str(), "show" | "show-at");
    if !is_show || tool.output.as_ref().is_none_or(|o| o.error) || tool.images.is_empty() {
        return None;
    }
    // The summary's words keep shell quotes: they'd make a title of `'Tab`.
    let show = call.exact.then(|| hal_call::preview_show(method, rest).ok()).flatten();
    let pictures: Vec<PictureView> = tool
        .images
        .iter()
        .zip(captions)
        .map(|(image, caption)| PictureView {
            image: image.0.clone(),
            caption: Some(caption.trim().to_owned()).filter(|c| !c.is_empty()),
        })
        .collect();
    let title = show.as_ref().and_then(|s| s.title.clone());
    let about = match (&title, show.as_ref().map(|s| s.files.as_slice())) {
        (Some(title), _) => title.clone(),
        (None, Some([file])) if pictures.len() == 1 => hal_call::file_name(&file.path).to_owned(),
        _ if pictures.len() == 1 => "1 picture".to_owned(),
        _ => format!("{} pictures", pictures.len()),
    };
    // The Mac's start counts every file; a phone may have dropped some (a
    // PDF, a file it can't have), so the index only holds when none was.
    let start = show
        .as_ref()
        .filter(|s| s.files.len() == pictures.len())
        .map_or(0, |s| s.start.min(pictures.len() - 1));
    Some(PreviewCardView { title, about, start: u32::try_from(start).unwrap_or(0), pictures })
}

/// The command's words, from the tool's input (`{"args": [...]}`). `None`
/// when it isn't that shape.
fn hal_words(input: &serde_json::Value) -> Option<Vec<String>> {
    let args = input.get("args")?.as_array()?;
    Some(args.iter().map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned)).collect())
}

/// The platforms' integers are signed; ids and times never reach `i64::MAX`.
pub(crate) fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
