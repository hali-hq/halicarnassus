//! What the apps get: the wire's types reshaped for the UI (markdown parsed,
//! tool input pretty-printed, numbers as the platforms' signed integers).
//!
//! These are the core's own types rather than UniFFI wrappers of the wire's,
//! so the protocol crate stays free of binding concerns.

use std::sync::Arc;

use hal_remote_proto as proto;

use crate::Secret;
use crate::markdown::{self, MdBlock};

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
}

impl From<proto::Project> for ProjectInfo {
    fn from(p: proto::Project) -> Self {
        ProjectInfo { path: p.path, name: p.name, icon: p.icon.map(|i| i.0), threads: p.threads }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ThreadInfo {
    pub id: String,
    pub title: Option<String>,
    pub project: String,
    pub cwd: String,
    pub branch: Option<String>,
    pub running: bool,
    pub needs_input: bool,
    pub unseen: bool,
    /// Unix seconds.
    pub updated_at: i64,
    pub parent: Option<String>,
    pub model: Option<String>,
}

impl From<proto::ThreadSummary> for ThreadInfo {
    fn from(t: proto::ThreadSummary) -> Self {
        ThreadInfo {
            id: t.id,
            title: t.title,
            project: t.project,
            cwd: t.cwd,
            branch: t.branch,
            running: t.status == proto::ThreadStatus::Running,
            needs_input: t.needs_input,
            unseen: t.unseen,
            updated_at: to_i64(t.updated_at),
            parent: t.parent,
            model: t.model,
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
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
}

impl From<proto::Notification> for NotificationInfo {
    fn from(n: proto::Notification) -> Self {
        let kind = match n.kind {
            proto::NotificationKind::Finished => NotificationKind::Finished,
            proto::NotificationKind::NeedsInput => NotificationKind::NeedsInput,
            proto::NotificationKind::Failed => NotificationKind::Failed,
            proto::NotificationKind::Unknown => NotificationKind::Other,
        };
        NotificationInfo { thread: n.thread, kind, title: n.title, body: n.body }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ModelInfo {
    /// What [`NewThreadOptions::model`] takes.
    pub value: String,
    pub display_name: String,
    pub description: String,
    pub provider: String,
    pub effort_levels: Vec<String>,
    pub default: bool,
}

impl From<proto::Model> for ModelInfo {
    fn from(m: proto::Model) -> Self {
        ModelInfo {
            value: m.value,
            display_name: m.display_name,
            description: m.description,
            provider: m.provider,
            effort_levels: m.effort_levels,
            default: m.default,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PermissionMode {
    Auto,
    Ask,
    AcceptEdits,
    Plan,
    FullAccess,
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
    pub cwd: String,
    pub prompt: String,
    /// Upload refs from [`crate::HalClient::upload`].
    pub images: Vec<String>,
    /// A branch name: work in a new worktree on it.
    pub worktree: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<PermissionMode>,
    /// The op ([`proto::NewThread::op`]) this action goes by: random, made
    /// by the app per action, so it can cancel it while held
    /// ([`crate::HalClient::cancel_held`]).
    pub op: String,
}

impl From<NewThreadOptions> for proto::NewThread {
    fn from(o: NewThreadOptions) -> Self {
        proto::NewThread {
            cwd: o.cwd,
            prompt: o.prompt,
            images: o.images.into_iter().map(proto::Upload).collect(),
            worktree: o.worktree.filter(|w| !w.trim().is_empty()),
            model: o.model,
            effort: o.effort,
            mode: o.mode.map(Into::into),
            title: None,
            op: Some(o.op),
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
    },
    /// A kind this app doesn't know: draw nothing.
    Unknown,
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
    /// For a call of the Mac's own `hal` tool: how it reads, as the Mac's
    /// row does. Draw it instead of the name and summary.
    pub hal_call: Option<HalCallView>,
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
/// the plugins a `hal call` row mentions.
pub(crate) fn item_view(item: &proto::Item, ix: u64, plugins: &[proto::PluginName]) -> ItemView {
    let body = match &item.kind {
        proto::ItemKind::User { text, images, sender } => ItemBody::User {
            text: text.clone(),
            images: images.iter().map(|i| i.0.clone()).collect(),
            sender: sender.clone(),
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
                blocks: markdown::parse_linking(text, &linked),
                streaming: *streaming,
                images: refs,
            }
        }
        proto::ItemKind::Thinking { text, streaming } => {
            ItemBody::Thinking { text: text.clone(), streaming: *streaming }
        }
        proto::ItemKind::Tool(tool) => ItemBody::Tool { tool: tool_view(tool, plugins) },
        proto::ItemKind::TurnEnd { error, subtype, duration_ms, cost_usd } => ItemBody::TurnEnd {
            error: *error,
            subtype: subtype.clone(),
            duration_ms: duration_ms.map(to_i64),
            cost_usd: *cost_usd,
        },
        proto::ItemKind::Notice { text, error } => {
            ItemBody::Notice { text: text.clone(), error: *error }
        }
        proto::ItemKind::Unknown => ItemBody::Unknown,
    };
    ItemView { id: to_i64(item.id), ix: to_i64(ix), at: item.at.map(to_i64), body }
}

fn tool_view(tool: &proto::Tool, plugins: &[proto::PluginName]) -> ToolView {
    // `None` when it isn't whole JSON (cut short, or still streaming in).
    let input = serde_json::from_str::<serde_json::Value>(&tool.input).ok();
    ToolView {
        hal_call: (tool.name == hal_call::TOOL)
            .then(|| hal_call_view(tool, input.as_ref(), plugins)),
        name: tool.name.clone(),
        summary: tool.summary.clone(),
        // Indented for reading; anything else as it came.
        input: input
            .as_ref()
            .and_then(|value| serde_json::to_string_pretty(value).ok())
            .unwrap_or_else(|| tool.input.clone()),
        output: tool.output.as_ref().map(|o| ToolOutputView {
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

/// How a `hal` call reads: from its input's words, or, when the input was
/// cut short or isn't there, from the summary (the Mac's own command line,
/// itself cut short past a line's worth).
fn hal_call_view(
    tool: &proto::Tool,
    input: Option<&serde_json::Value>,
    plugins: &[proto::PluginName],
) -> HalCallView {
    let (words, command_line) = match input.and_then(hal_words) {
        Some(words) => {
            let line = hal_call::command_line(&words);
            (words, line)
        }
        None => (hal_call::words_from_summary(&tool.summary), tool.summary.clone()),
    };
    // The first match, as `hal call` picks one.
    let name = |given: &str| {
        plugins.iter().find(|p| hal_call::plugin_matches(&p.id, given)).map(|p| p.name.clone())
    };
    let call = hal_call::describe(&words, &name);
    HalCallView { title: call.title, detail: call.detail, command_line }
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
