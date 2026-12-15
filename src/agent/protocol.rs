//! What a thread and the agent running it say to each other, whichever agent
//! it is (see `docs/design/agent-providers.md`).
//!
//! A provider turns its CLI's own protocol into [`AgentEvent`]s and carries out
//! [`AgentCommand`]s. Both are plain data with a JSON form, which is how a
//! provider plugin will exchange them with the host: tagged by `"type"`, field
//! names in `snake_case`. Providers send the events they have; a thread copes
//! with any of them never arriving.
//!
//! The JSON form is a contract: add variants and optional fields, but don't
//! rename or remove any (see the round-trip tests below).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How much a thread's agent may do without asking.
///
/// Saved with threads and settings by variant name, so don't rename them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionMode {
    /// A classifier approves routine actions and blocks risky ones (Claude
    /// Code's "auto" mode). The default for new threads.
    Auto,
    /// Ask before anything that isn't read-only (Claude Code's "manual" mode).
    Ask,
    AcceptEdits,
    Plan,
    /// Bypass all permission prompts.
    FullAccess,
}

/// A model offered by an agent provider.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelInfo {
    /// What to pass to `set_model`, e.g. `"opus"` or `"default"`.
    pub value: String,
    pub display_name: String,
    pub description: String,
    /// Effort levels the model accepts, e.g. `["low", "medium", "high"]`.
    /// Empty when the model doesn't support effort.
    pub effort_levels: Vec<String>,
    /// A sub-heading in the picker, for providers that route to several
    /// back ends. `None`: listed under the provider alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// A slash command or skill the agent accepts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub argument_hint: String,
}

/// What a streamed content block holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockKind {
    Text,
    Thinking,
    ToolUse { id: String, name: String },
    Other,
}

/// A piece of a streamed content block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum Delta {
    Text(String),
    Thinking(String),
    /// More of a tool call's input, as JSON text.
    InputJson(String),
}

/// A content block of a complete assistant message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text { text: String },
    Thinking { text: String },
    ToolUse { id: String, name: String, input: Value },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

/// The agent asks before using a tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// Rules the agent suggests keeping if the user picks "always allow".
    #[serde(default)]
    pub suggestions: Vec<Value>,
}

/// How a turn ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnResult {
    pub is_error: bool,
    /// The agent's word for how it ended, e.g. `success` or `error_max_turns`.
    pub subtype: String,
    pub result: Option<String>,
    /// What the agent has cost so far, in US dollars: a running total, not
    /// this turn's share. Used only when [`AgentEvent::TurnUsage`] doesn't
    /// give every model's cost; it may start from what a resumed session
    /// cost before (Claude Code carries that over).
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// One slice of the context window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextCategory {
    /// Stable id, e.g. `system_prompt`, `messages`, `free_space`.
    pub id: String,
    pub name: String,
    pub tokens: u64,
    pub kind: ContextKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextKind {
    /// Occupies the window (system prompt, tools, messages, …).
    Used,
    /// Reserved headroom for auto-compaction.
    Buffer,
    Free,
}

/// How full the context window is, and with what.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextUsage {
    /// Used, buffer and free slices, in the agent's order.
    pub categories: Vec<ContextCategory>,
    /// What's inside "Messages": tool calls, tool results, … (non-zero only).
    #[serde(default)]
    pub message_parts: Vec<(String, u64)>,
    pub total_tokens: u64,
    pub max_tokens: u64,
    /// Auto-compaction kicks in at this many tokens (`None` when disabled).
    pub auto_compact_at: Option<u64>,
}

/// Everything an agent can tell its thread.
/// Correlation tag for host-side `agent.command` transport failures
/// ([`AgentEvent::DeliveryFailed`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryOrigin {
    /// Failed while dispatching the message that started `turn_id`.
    TurnStart { turn_id: String, written_count: usize },
    /// Failed while dispatching a mid-turn steer (`Thread::outbox` entry id).
    Steer { outgoing_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// The agent is ready: what it offers.
    Initialized {
        models: Vec<ModelInfo>,
        commands: Vec<CommandInfo>,
        version: Option<String>,
    },
    /// The conversation was compacted: on request (`manual`) or on its own
    /// near the context limit (`auto`).
    Compacted {
        trigger: Option<String>,
        /// The context's size before and after, in tokens.
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// Where the session stands, at the start of each turn.
    SessionInfo {
        /// What to resume it by later.
        session_id: String,
        /// The folder the session starts in.
        cwd: Option<String>,
        model: Option<String>,
        permission_mode: Option<PermissionMode>,
        /// The skills the user can run as `/name`.
        skills: Vec<String>,
    },
    /// The skills the user can run as `/name`, all of them, replacing what
    /// the session reported before (an empty list means none).
    Skills {
        names: Vec<String>,
    },
    MessageStart {
        message_id: String,
    },
    BlockStart {
        index: usize,
        kind: BlockKind,
    },
    BlockDelta {
        index: usize,
        delta: Delta,
    },
    BlockStop {
        index: usize,
    },
    /// A complete assistant message (authoritative content for streamed blocks).
    Assistant {
        message_id: String,
        /// Set when a subagent (that tool call) wrote it.
        parent_tool_use_id: Option<String>,
        blocks: Vec<ContentBlock>,
        /// How the request used the prompt cache.
        cache: Option<CacheUsage>,
    },
    /// A point the conversation can be resumed from later, leaving out what
    /// comes after it ([`StartRequest::resume_at`]): the agent's id for the
    /// message it just took in or wrote. Only an agent that can resume that
    /// way sends these; the thread's own messages only, not subagents'.
    /// Each also names that message in the thread's transcript (its
    /// `user` side or the agent's), so it can be found again later.
    Checkpoint {
        id: String,
        /// The user's side of the conversation (a message, tools' results),
        /// not the agent's.
        #[serde(default)]
        user: bool,
    },
    /// The agent read one of our user messages: its text.
    UserEcho {
        text: String,
    },
    /// Another session's message, which the agent took in on its own.
    PeerMessage(PeerMessage),
    ToolResults {
        parent_tool_use_id: Option<String>,
        results: Vec<ToolResult>,
    },
    PermissionRequest(PermissionRequest),
    /// The agent withdrew a permission request (e.g. after an interrupt).
    PermissionWithdrawn {
        request_id: String,
    },
    /// The agent can't report context usage: go without the meter.
    ContextUsageUnsupported,
    /// The agent refused a command: which, and why.
    CommandFailed {
        command: String,
        error: String,
    },
    /// Host-internal transport/dispatch failure for a correlated `Send` command
    /// (never emitted by plugins): lets `Thread` reconcile only the exact turn
    /// start or mid-turn steer that failed without racing a plugin's own
    /// `CommandFailed` + `Result` pair.
    DeliveryFailed {
        command: String,
        error: String,
        origin: DeliveryOrigin,
    },
    ContextUsage(ContextUsage),
    /// Work the session runs on its own: background commands, monitors,
    /// subagents.
    Task(TaskEvent),
    /// What an API request used. Send it after the request's
    /// [`AgentEvent::Assistant`], and again whenever the figures grow: the
    /// last one for a message counts.
    Usage(RequestUsage),
    /// What the turn used, per model, subagents included. Send it just
    /// before the turn's [`AgentEvent::Result`].
    TurnUsage {
        models: Vec<ModelUsage>,
    },
    /// The turn is over.
    Result(TurnResult),
    /// A line the agent's process wrote to stderr.
    Stderr {
        line: String,
    },
    /// The agent's process started: its id (for the task manager, and to
    /// tell which thread a peer message came from).
    ProcessStarted {
        pid: i32,
    },
    /// The agent's process ended.
    Exited {
        code: Option<i32>,
    },
    /// The provider's own state for this session (a small JSON value, such
    /// as the folder its transcript is in), replacing what it sent before;
    /// `null` clears it. The host saves it beside the session id and gives
    /// it back in [`StartRequest::session_state`] when it resumes or forks
    /// the session.
    SessionState {
        #[serde(default)]
        state: Value,
    },
    /// The folder the session works in now, when it moves away from where
    /// it started (a `cd`, a worktree).
    WorkDir {
        path: String,
    },
}

/// A task the agent runs beside the conversation: a background shell command
/// or monitor (`local_bash`), a subagent (`local_agent`), a workflow, ….
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "task", rename_all = "snake_case")]
pub enum TaskEvent {
    Started {
        id: String,
        /// The tool call that started it.
        tool_use_id: Option<String>,
        description: String,
        /// The agent's word for it, e.g. `local_bash`.
        kind: String,
        /// Started in the background (`false`: the turn waits for it).
        background: bool,
    },
    /// Every task running in the background now.
    Background { tasks: Vec<TaskBrief> },
    /// A new status (the agent's word, e.g. `killed`).
    Status { id: String, status: String },
    /// It ended.
    Ended {
        id: String,
        tool_use_id: Option<String>,
        /// `completed`, `failed`, `stopped`, ….
        status: String,
        output_file: Option<String>,
        summary: Option<String>,
    },
    /// How far along it is (subagents).
    Progress {
        id: String,
        tool_use_id: Option<String>,
        tokens: Option<u64>,
        tool_uses: Option<u64>,
        last_tool: Option<String>,
    },
}

/// One task running in the background (see [`TaskEvent::Background`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskBrief {
    pub id: String,
    pub kind: String,
    pub description: String,
}

/// How one API request used the prompt cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheUsage {
    pub read: u64,
    /// Written with the 5-minute and the 1-hour lifetime.
    pub written_5m: u64,
    pub written_1h: u64,
}

impl CacheUsage {
    /// The request touched the cache (which refreshes its lifetime).
    pub fn used(&self) -> bool {
        self.read + self.written_5m + self.written_1h > 0
    }
}

/// Tokens a request (or a turn) used, as the provider counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenCounts {
    /// The uncached part of the prompt.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// Written to the cache with the 5-minute and the 1-hour lifetime.
    pub written_5m: u64,
    pub written_1h: u64,
}

/// What one API request used (see [`AgentEvent::Usage`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestUsage {
    /// The message it made, as in [`AgentEvent::Assistant`]. Empty: the
    /// agent's own message streaming now (the last
    /// [`AgentEvent::MessageStart`]'s), for figures that come at the end of
    /// its stream.
    pub message_id: String,
    /// Set when a subagent (that tool call) made the request.
    pub parent_tool_use_id: Option<String>,
    /// The model that answered; `None`: as reported before for the message.
    pub model: Option<String>,
    pub tokens: TokenCounts,
    /// You knew only the total written to the cache: `written_5m` holds it
    /// all, a guess. It doesn't replace a split reported before for the
    /// message, unless it's more.
    pub writes_unsplit: bool,
}

/// One model's share of a turn (see [`AgentEvent::TurnUsage`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelUsage {
    pub model: String,
    pub tokens: TokenCounts,
    /// In US dollars; `None` when the provider doesn't say. When every
    /// model's is set, their sum is the turn's cost: everything billed.
    pub cost_usd: Option<f64>,
}

/// A message from another session (see [`AgentEvent::PeerMessage`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMessage {
    /// Its process id, when the agent checked it's a local session.
    pub pid: Option<i32>,
    /// Its address, e.g. `uds:/tmp/cc-socks/<pid>.sock`.
    pub from: String,
    /// The name the sender goes by, if it said.
    pub name: Option<String>,
    pub body: String,
    /// A subagent handing its report back: its task id and the report alone.
    pub handback: Option<(String, String)>,
}

/// What a thread asks of its agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentCommand {
    /// A user message, as content blocks in the Anthropic Messages format
    /// (`{"type":"text","text":…}`, `{"type":"image","source":{…}}`), which
    /// other providers convert.
    Send {
        content: Vec<Value>,
    },
    /// Stop the running turn.
    Interrupt,
    /// Stop one of the session's tasks.
    StopTask {
        task_id: String,
    },
    /// One of the provider's model values, or `default`: its default.
    SetModel {
        model: String,
    },
    /// `None`: the agent's default.
    SetEffort {
        effort: Option<String>,
    },
    SetMode {
        mode: PermissionMode,
    },
    /// Report [`AgentEvent::ContextUsage`] (or [`AgentEvent::ContextUsageUnsupported`]).
    ContextUsage,
    /// Let a tool run: with its input changed (`input`, e.g. a question's
    /// answers), and the agent's suggested rules kept (`remember`).
    Allow {
        request: PermissionRequest,
        input: Option<Value>,
        remember: bool,
    },
    Deny {
        request: PermissionRequest,
    },
}

/// When a provider can handle a text-only utility request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Utility {
    Standalone,
    AfterTurn,
}

/// What a provider plugin says about itself (`agent-provide`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "wire format: plugins built on older SDKs send these as separate flags"
)]
pub struct ProviderInfo {
    /// What to call it, e.g. `Codex`.
    pub name: String,
    /// Its agent CLI is installed and ready (logged in, …).
    pub available: bool,
    /// Why it isn't available, or anything else the user should know.
    pub note: String,
    /// The models it offers, with its own (unqualified) values.
    pub models: Vec<ModelInfo>,
    /// It also takes unlisted model ids that start with one of these (Claude
    /// Code lists aliases but takes full `claude-…` ids too).
    pub model_prefixes: Vec<String>,
    /// It's still finding out what it offers (see [`super::model_check`]).
    pub loading: bool,
    /// Unqualified value of the fast model for interactive helpers and background work.
    pub fast_model: Option<String>,
    /// How the provider handles `agent.utility`, if supported.
    pub utility: Option<Utility>,
    /// Its agents echo each user message as they read it
    /// ([`AgentEvent::UserEcho`]), so a message sent mid-turn joins the
    /// transcript where the agent took it in.
    pub echoes: bool,
    /// The user turned it off: it offers no models then, and doesn't count
    /// as one of the providers that are on.
    pub off: bool,
    /// Whether its CLI (or server) is there, when it knows, even while it's
    /// off: onboarding offers to turn on the ones that are. `None`: not known.
    pub installed: Option<bool>,
    /// It passes skills from other CLIs' folders on to its agent: it gets
    /// [`HalTools::imported_skills`] and the probe's skills. Others get none.
    pub imports_skills: bool,
    /// Why its sessions can't resume in another folder, if they can't: a
    /// started thread on it can't move (see `Thread::can_move_to`).
    pub cant_move: Option<String>,
    /// It answers `agent.prepare` ([`PrepareRequest`]): the host asks it
    /// before resuming a session, and before moving one to another account.
    pub prepares: bool,
    /// A line about it on the welcome screen.
    pub blurb: String,
    /// Where to get it, for the welcome screen and the setup draft.
    pub install_url: Option<String>,
    /// How to resume one of its sessions outside the app, for the
    /// conversation drawer ("Resumes with codex resume").
    pub resume_hint: Option<String>,
    /// Its icon's name. `None`: the neutral `bot`.
    pub icon: Option<String>,
    /// Its own panel (unqualified) that draws a thread's cost in the
    /// drawer's Session section, instead of Usage's estimate.
    pub cost_panel: Option<String>,
    /// The exact name under which its agents see the built-in diagrams
    /// skill. `None`: it has no skills, so no hint.
    pub diagrams_skill: Option<String>,
    /// Imported sessions resume in place: it can't fork them.
    pub imports_in_place: bool,
    /// The most bytes of transcript a handover recap to it holds. `None`:
    /// [`crate::thread::handover::DEFAULT_BUDGET`].
    pub recap_bytes: Option<usize>,
    /// The commands (program and arguments) Terminal may run for it: its
    /// sign-in and any other interactive screen of its CLI. Kept only from
    /// built-in plugins.
    pub sign_in: Vec<Vec<String>>,
    /// What it charges per model, for turns that report no cost: keyed by
    /// the model id a turn records (see [`crate::pricing`]).
    pub prices: Vec<ModelPrice>,
    /// The models.dev vendors (`openai`, `anthropic`, …) to look up a
    /// model it doesn't price in. Empty: none.
    pub models_dev: Vec<String>,
    /// The permission modes its agents run in; empty: every mode. A mode
    /// this build doesn't know is left out, not the whole announcement.
    #[serde(deserialize_with = "known_modes", skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<PermissionMode>,
    /// The user picks which of its models the picker shows: a new one is
    /// no news.
    pub picks_models: bool,
}

/// The modes in a list that this build knows.
fn known_modes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PermissionMode>, D::Error> {
    let values: Vec<Value> = Deserialize::deserialize(d)?;
    Ok(values.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// A provider's price for one model (`ProviderInfo::prices`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelPrice {
    /// The model id a turn records, e.g. `gpt-5.3-codex`.
    pub model: String,
    pub rate: Rate,
    /// Other ids that cost the same (exact, not prefixes).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
}

/// USD per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rate {
    pub input_per_m: f64,
    pub output_per_m: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_5m_per_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m: Option<f64>,
}

impl From<Rate> for crate::turn_usage::ModelRate {
    fn from(r: Rate) -> Self {
        Self {
            input_per_m: r.input_per_m,
            output_per_m: r.output_per_m,
            cache_read_per_m: r.cache_read_per_m,
            cache_write_5m_per_m: r.cache_write_5m_per_m,
            cache_write_1h_per_m: r.cache_write_1h_per_m,
        }
    }
}

/// How a provider plugin is asked to make a session resumable on an account
/// (`agent.prepare [request, prepare-request]`), before the host resumes it
/// or moves it to that account. The plugin answers on the request's id with
/// [`AgentEvent::SessionState`] (the session's new state) or
/// [`AgentEvent::CommandFailed`] (why it can't, in a sentence).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrepareRequest {
    /// The session to resume ([`AgentEvent::SessionInfo`]'s `session_id`).
    pub resume: String,
    /// The account it will run on (`None`: the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The last [`AgentEvent::SessionState`] the provider sent for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_state: Option<Value>,
}

/// How a provider plugin is asked to start a thread's agent (`agent.start`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartRequest {
    pub cwd: String,
    /// One of the provider's model values (`None`: its default).
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Resume this session ([`AgentEvent::SessionInfo`]'s `session_id`).
    #[serde(default)]
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's history.
    #[serde(default)]
    pub fork_session: bool,
    /// With `resume`: only the conversation up to this
    /// [`AgentEvent::Checkpoint`], leaving out what came after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<String>,
    /// Start a new session in a new git worktree of this name, as Claude
    /// Code's `--worktree` does; never set with `resume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Add this to the agent's system prompt (or its first message).
    #[serde(default)]
    pub append_system_prompt: Option<String>,
    /// Environment for the agent's process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub hal: HalTools,
    /// The thread's account, if it names one: an id from the provider's own
    /// list on `hal.accounts/v1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// With `resume`: the last [`AgentEvent::SessionState`] the provider
    /// sent for that session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_state: Option<Value>,
    /// More folders the agent may read and edit, beside `cwd`: its project's
    /// extra folders that are there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
}

/// The app's own tools, for a provider to hand its agent as it can.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HalTools {
    /// The thread the agent works for.
    pub thread: String,
    /// The `hal` MCP server, which lets the agent drive the app.
    pub mcp: McpServer,
    /// The thread's permission rules, in Claude Code's rule syntax.
    #[serde(default)]
    pub rules: crate::thread::PermissionRules,
    /// A Claude Code plugin folder with the app's skills, if there is one.
    #[serde(default)]
    pub skills_dir: Option<String>,
    /// Claude Code `--settings` for the thread: the rules above, the `hal`
    /// commands that are safe to run unasked, and hooks for the `hal` tool.
    ///
    /// Deprecated: `hal.claude` builds its own from the fields here and
    /// [`Self::preapproved`]. Still sent to Claude sessions, so an older
    /// `hal.claude` launches with its hooks; a later release drops it.
    #[serde(default)]
    pub claude_settings: Option<String>,
    /// The `hal` commands (their first words, `thread list`) every thread
    /// may run without asking (`hal_rules::PREAPPROVED`), for a provider
    /// that writes its own rules for the `hal` CLI. Empty from an older app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preapproved: Vec<String>,
    /// Skills installed in the thread's repository and home folders, for the
    /// provider to pass on those its agent doesn't already have
    /// (`crate::skills`). `None` from an app that didn't resolve them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_skills: Option<ImportedSkills>,
}

/// The format of [`ImportedSkills`] this app writes. A reader that knows an
/// older one only reads the fields it knows.
pub const IMPORTED_SKILLS_VERSION: u32 = 1;

/// Skill packages found for a thread's folder (`crate::skills`): the
/// repository's (the folder's own, then each one above it up to the root),
/// then the home folder's, each kept apart, so a name can come once in each.
/// A provider keeps its agent's own skills and names, leaves out what it
/// may not take (untrusted repository ones, manual-only ones it can't keep
/// so), and of the rest takes those whose names are free, first one first.
/// Sent at `agent.start` and as the second argument of
/// `provider.probe-project` (JSON).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSkills {
    /// [`IMPORTED_SKILLS_VERSION`] when written.
    pub version: u32,
    /// Which resolution this is, for one folder: a larger number is newer,
    /// and the same number means the same list.
    pub generation: u64,
    #[serde(default)]
    pub skills: Vec<ImportedSkill>,
    /// The folders the checkout may be known by (the folder, its
    /// repository's root, a linked worktree's main checkout): a provider
    /// passes on `repo` skills only if its CLI already trusts one of them,
    /// as it would its own repository skills. `home` skills always go.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trust_paths: Vec<String>,
}

/// One skill package: `<root>/<folder>/SKILL.md`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSkill {
    /// Its frontmatter `name` (else the folder's name): letters, digits,
    /// `-`, `_` and `.`, safe as a file name.
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The package's folder, symlinks resolved: inside the repository for
    /// `repo` skills, inside the home skills folder for `home` ones.
    pub path: String,
    /// Which CLI's skills folder it was found in: `claude`, `agents` or
    /// `codex`.
    pub kind: String,
    /// `repo` (the thread's folder or one above it) or `home`.
    pub scope: String,
    /// Only the user may invoke it (Claude's `disable-model-invocation`,
    /// Codex's `allow_implicit_invocation: false`): a provider that can't
    /// say so to its agent leaves it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_only: bool,
}

/// An MCP server run over stdio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// A text block of a user message ([`AgentCommand::Send`]).
pub fn text_block(text: &str) -> Value {
    serde_json::json!({ "type": "text", "text": text })
}

/// An image block of a user message ([`AgentCommand::Send`]).
///
/// `json!` copies what it's given, so the (often large) data is moved in after.
pub fn image_block(media_type: &str, base64_data: String) -> Value {
    let mut block = serde_json::json!({
        "type": "image",
        "source": { "type": "base64", "media_type": media_type },
    });
    block["source"]["data"] = Value::String(base64_data);
    block
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Serializes to `expected` and reads back as itself.
    fn round_trip<T>(value: T, expected: Value)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(&value).expect("serializes");
        assert_eq!(json, expected);
        let back: T = serde_json::from_value(json).expect("deserializes");
        assert_eq!(back, value);
    }

    /// The JSON form of every event: a contract with provider plugins.
    #[test]
    fn events_have_a_stable_json_form() {
        round_trip(
            AgentEvent::Initialized {
                models: vec![ModelInfo {
                    value: "opus".into(),
                    display_name: "Opus".into(),
                    description: String::new(),
                    effort_levels: vec!["low".into()],
                    group: None,
                }],
                commands: vec![CommandInfo {
                    name: "compact".into(),
                    description: "d".into(),
                    argument_hint: String::new(),
                }],
                version: Some("2.1".into()),
            },
            json!({"type": "initialized",
                "models": [{"value": "opus", "display_name": "Opus", "description": "", "effort_levels": ["low"]}],
                "commands": [{"name": "compact", "description": "d", "argument_hint": ""}],
                "version": "2.1"}),
        );
        round_trip(
            AgentEvent::SessionInfo {
                session_id: "s".into(),
                cwd: None,
                model: Some("m".into()),
                permission_mode: Some(PermissionMode::AcceptEdits),
                skills: vec![],
            },
            json!({"type": "session_info", "session_id": "s", "cwd": null, "model": "m",
                "permission_mode": "AcceptEdits", "skills": []}),
        );
        round_trip(
            AgentEvent::BlockStart {
                index: 1,
                kind: BlockKind::ToolUse { id: "t".into(), name: "Bash".into() },
            },
            json!({"type": "block_start", "index": 1, "kind": {"type": "tool_use", "id": "t", "name": "Bash"}}),
        );
        round_trip(
            AgentEvent::BlockDelta { index: 0, delta: Delta::InputJson("{\"a".into()) },
            json!({"type": "block_delta", "index": 0, "delta": {"type": "input_json", "text": "{\"a"}}),
        );
        round_trip(
            AgentEvent::Assistant {
                message_id: "m".into(),
                parent_tool_use_id: None,
                blocks: vec![
                    ContentBlock::Text { text: "hi".into() },
                    ContentBlock::ToolUse {
                        id: "t".into(),
                        name: "Read".into(),
                        input: json!({"file_path": "/a"}),
                    },
                ],
                cache: Some(CacheUsage { read: 1, written_5m: 0, written_1h: 2 }),
            },
            json!({"type": "assistant", "message_id": "m", "parent_tool_use_id": null,
                "blocks": [{"type": "text", "text": "hi"},
                    {"type": "tool_use", "id": "t", "name": "Read", "input": {"file_path": "/a"}}],
                "cache": {"read": 1, "written_5m": 0, "written_1h": 2}}),
        );
        round_trip(
            AgentEvent::PeerMessage(PeerMessage {
                pid: Some(1),
                from: "uds:x".into(),
                name: None,
                body: "b".into(),
                handback: Some(("t".into(), "r".into())),
            }),
            json!({"type": "peer_message", "pid": 1, "from": "uds:x", "name": null, "body": "b",
                "handback": ["t", "r"]}),
        );
        round_trip(
            AgentEvent::PermissionRequest(PermissionRequest {
                request_id: "r".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "ls"}),
                description: None,
                tool_use_id: Some("t".into()),
                suggestions: vec![],
            }),
            json!({"type": "permission_request", "request_id": "r", "tool_name": "Bash",
                "input": {"command": "ls"}, "description": null, "tool_use_id": "t", "suggestions": []}),
        );
        round_trip(
            AgentEvent::ContextUsageUnsupported,
            json!({"type": "context_usage_unsupported"}),
        );
        round_trip(
            AgentEvent::Task(TaskEvent::Background {
                tasks: vec![TaskBrief {
                    id: "b".into(),
                    kind: "local_bash".into(),
                    description: "d".into(),
                }],
            }),
            json!({"type": "task", "task": "background",
                "tasks": [{"id": "b", "kind": "local_bash", "description": "d"}]}),
        );
        round_trip(
            AgentEvent::Task(TaskEvent::Started {
                id: "b".into(),
                tool_use_id: None,
                description: "d".into(),
                kind: "local_agent".into(),
                background: true,
            }),
            json!({"type": "task", "task": "started", "id": "b", "tool_use_id": null, "description": "d",
                "kind": "local_agent", "background": true}),
        );
        round_trip(
            AgentEvent::Result(TurnResult {
                subtype: "success".into(),
                cost_usd: Some(0.5),
                ..Default::default()
            }),
            json!({"type": "result", "is_error": false, "subtype": "success", "result": null, "cost_usd": 0.5,
                "duration_ms": null, "output_tokens": null}),
        );
        round_trip(
            AgentEvent::Usage(RequestUsage {
                message_id: String::new(),
                parent_tool_use_id: None,
                model: None,
                tokens: TokenCounts { output: 7, ..Default::default() },
                writes_unsplit: false,
            }),
            json!({"type": "usage", "message_id": "", "parent_tool_use_id": null, "model": null,
                "tokens": {"input": 0, "output": 7, "cache_read": 0, "written_5m": 0, "written_1h": 0}, "writes_unsplit": false}),
        );
        round_trip(
            AgentEvent::TurnUsage { models: vec![] },
            json!({"type": "turn_usage", "models": []}),
        );
        round_trip(AgentEvent::Stderr { line: "x".into() }, json!({"type": "stderr", "line": "x"}));
        round_trip(AgentEvent::Exited { code: Some(1) }, json!({"type": "exited", "code": 1}));
    }

    #[test]
    fn commands_have_a_stable_json_form() {
        round_trip(
            AgentCommand::Send { content: vec![json!({"type": "text", "text": "hi"})] },
            json!({"type": "send", "content": [{"type": "text", "text": "hi"}]}),
        );
        round_trip(AgentCommand::Interrupt, json!({"type": "interrupt"}));
        round_trip(
            AgentCommand::SetEffort { effort: None },
            json!({"type": "set_effort", "effort": null}),
        );
        round_trip(
            AgentCommand::SetMode { mode: PermissionMode::Plan },
            json!({"type": "set_mode", "mode": "Plan"}),
        );
    }

    #[test]
    fn start_requests_have_a_stable_json_form() {
        round_trip(
            StartRequest {
                cwd: "/p".into(),
                model: Some("gpt-5.5".into()),
                effort: None,
                permission_mode: PermissionMode::Ask,
                resume: None,
                fork_session: false,
                resume_at: None,
                worktree: None,
                account: None,
                session_state: None,
                dirs: vec!["/q".into()],
                append_system_prompt: Some("hi".into()),
                env: BTreeMap::from([("HAL_THREAD".into(), "t".into())]),
                hal: HalTools {
                    thread: "t".into(),
                    mcp: McpServer {
                        name: "hal".into(),
                        command: "/bin/hal".into(),
                        args: vec!["mcp".into()],
                        env: BTreeMap::new(),
                    },
                    rules: crate::thread::PermissionRules::default(),
                    skills_dir: None,
                    claude_settings: None,
                    preapproved: Vec::new(),
                    imported_skills: None,
                },
            },
            json!({"cwd": "/p", "model": "gpt-5.5", "effort": null, "permission_mode": "Ask", "resume": null,
                "fork_session": false, "append_system_prompt": "hi", "env": {"HAL_THREAD": "t"},
                "hal": {"thread": "t", "mcp": {"name": "hal", "command": "/bin/hal", "args": ["mcp"], "env": {}},
                    "rules": {}, "skills_dir": null, "claude_settings": null}, "dirs": ["/q"]}),
        );
        let info: ProviderInfo = serde_json::from_value(json!({"name": "Codex", "available": true,
            "models": [{"value": "gpt-5.5", "display_name": "GPT-5.5"}]}))
        .unwrap();
        assert_eq!(info.models[0].display_name, "GPT-5.5");
        assert!(info.note.is_empty());
    }

    /// One of every event, as the SDK's test (`plugins/sdk/src/agent.rs`)
    /// builds them: both must match `plugins/sdk/tests/agent-events.json`.
    fn every_event() -> Vec<AgentEvent> {
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: json!({"command": "ls"}),
            description: Some("List".into()),
            tool_use_id: Some("t".into()),
            suggestions: vec![],
        };
        vec![
            AgentEvent::Initialized {
                models: vec![ModelInfo {
                    value: "m".into(),
                    display_name: "M".into(),
                    description: "d".into(),
                    effort_levels: vec!["low".into()],
                    group: None,
                }],
                commands: vec![CommandInfo {
                    name: "c".into(),
                    description: "d".into(),
                    argument_hint: "a".into(),
                }],
                version: Some("1".into()),
            },
            AgentEvent::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(10),
                post_tokens: None,
            },
            AgentEvent::SessionInfo {
                session_id: "s".into(),
                cwd: Some("/p".into()),
                model: None,
                permission_mode: Some(PermissionMode::FullAccess),
                skills: vec!["k".into()],
            },
            AgentEvent::Skills { names: vec!["k".into()] },
            AgentEvent::MessageStart { message_id: "m1".into() },
            AgentEvent::BlockStart { index: 0, kind: BlockKind::Text },
            AgentEvent::BlockStart {
                index: 1,
                kind: BlockKind::ToolUse { id: "t".into(), name: "Bash".into() },
            },
            AgentEvent::BlockDelta { index: 0, delta: Delta::Text("hi".into()) },
            AgentEvent::BlockDelta { index: 1, delta: Delta::InputJson("{".into()) },
            AgentEvent::BlockStop { index: 0 },
            AgentEvent::Assistant {
                message_id: "m1".into(),
                parent_tool_use_id: None,
                blocks: vec![
                    ContentBlock::Text { text: "hi".into() },
                    ContentBlock::Thinking { text: "hm".into() },
                    ContentBlock::ToolUse {
                        id: "t".into(),
                        name: "Bash".into(),
                        input: json!({"command": "ls"}),
                    },
                ],
                cache: Some(CacheUsage { read: 1, written_5m: 2, written_1h: 3 }),
            },
            AgentEvent::UserEcho { text: "hello".into() },
            AgentEvent::Checkpoint { id: "u".into(), user: true },
            AgentEvent::PeerMessage(PeerMessage {
                pid: Some(7),
                from: "uds:x".into(),
                name: None,
                body: "b".into(),
                handback: Some(("a".into(), "r".into())),
            }),
            AgentEvent::ToolResults {
                parent_tool_use_id: Some("p".into()),
                results: vec![ToolResult {
                    tool_use_id: "t".into(),
                    content: "out".into(),
                    is_error: true,
                }],
            },
            AgentEvent::PermissionRequest(request),
            AgentEvent::PermissionWithdrawn { request_id: "r".into() },
            AgentEvent::ContextUsageUnsupported,
            AgentEvent::CommandFailed { command: "set_model".into(), error: "no".into() },
            AgentEvent::ContextUsage(ContextUsage {
                categories: vec![ContextCategory {
                    id: "messages".into(),
                    name: "Messages".into(),
                    tokens: 5,
                    kind: ContextKind::Buffer,
                }],
                message_parts: vec![("Tool calls".into(), 4)],
                total_tokens: 5,
                max_tokens: 100,
                auto_compact_at: Some(90),
            }),
            AgentEvent::Task(TaskEvent::Started {
                id: "b".into(),
                tool_use_id: Some("t".into()),
                description: "d".into(),
                kind: "local_bash".into(),
                background: true,
            }),
            AgentEvent::Task(TaskEvent::Background {
                tasks: vec![TaskBrief {
                    id: "b".into(),
                    kind: "local_bash".into(),
                    description: "d".into(),
                }],
            }),
            AgentEvent::Task(TaskEvent::Status { id: "b".into(), status: "killed".into() }),
            AgentEvent::Task(TaskEvent::Ended {
                id: "b".into(),
                tool_use_id: None,
                status: "completed".into(),
                output_file: Some("/o".into()),
                summary: None,
            }),
            AgentEvent::Task(TaskEvent::Progress {
                id: "b".into(),
                tool_use_id: None,
                tokens: Some(3),
                tool_uses: Some(1),
                last_tool: Some("Read".into()),
            }),
            AgentEvent::Usage(RequestUsage {
                message_id: "m1".into(),
                parent_tool_use_id: Some("t".into()),
                model: Some("opus".into()),
                tokens: TokenCounts {
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    written_5m: 4,
                    written_1h: 5,
                },
                writes_unsplit: true,
            }),
            AgentEvent::TurnUsage {
                models: vec![ModelUsage {
                    model: "opus".into(),
                    tokens: TokenCounts { input: 1, ..Default::default() },
                    cost_usd: Some(0.5),
                }],
            },
            AgentEvent::Result(TurnResult {
                is_error: false,
                subtype: "success".into(),
                result: Some("done".into()),
                cost_usd: Some(0.25),
                duration_ms: Some(1200),
                output_tokens: Some(9),
            }),
            AgentEvent::Stderr { line: "warn".into() },
            AgentEvent::ProcessStarted { pid: 42 },
            AgentEvent::Exited { code: Some(1) },
            AgentEvent::SessionState { state: json!({"config_dir": "/c"}) },
            AgentEvent::WorkDir { path: "/p/sub".into() },
        ]
    }

    fn every_command() -> Vec<AgentCommand> {
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "AskUserQuestion".into(),
            input: json!({}),
            description: None,
            tool_use_id: None,
            suggestions: vec![json!({"type": "addRules"})],
        };
        vec![
            AgentCommand::Send { content: vec![text_block("hi")] },
            AgentCommand::Interrupt,
            AgentCommand::StopTask { task_id: "b".into() },
            AgentCommand::SetModel { model: "m".into() },
            AgentCommand::SetEffort { effort: None },
            AgentCommand::SetMode { mode: PermissionMode::AcceptEdits },
            AgentCommand::ContextUsage,
            AgentCommand::Allow {
                request: request.clone(),
                input: Some(json!({"answers": {}})),
                remember: true,
            },
            AgentCommand::Deny { request },
        ]
    }

    fn prepare_request() -> PrepareRequest {
        PrepareRequest {
            resume: "s".into(),
            account: Some("work".into()),
            session_state: Some(json!({"config_dir": "/c"})),
        }
    }

    fn start_request() -> StartRequest {
        StartRequest {
            cwd: "/p".into(),
            model: Some("m".into()),
            effort: Some("high".into()),
            permission_mode: PermissionMode::Ask,
            resume: Some("s".into()),
            fork_session: true,
            resume_at: Some("u".into()),
            worktree: None,
            account: Some("work".into()),
            session_state: Some(json!({"config_dir": "/c"})),
            dirs: Vec::new(),
            append_system_prompt: Some("hi".into()),
            env: BTreeMap::from([("HAL_THREAD".into(), "t".into())]),
            hal: HalTools {
                thread: "t".into(),
                mcp: McpServer {
                    name: "hal".into(),
                    command: "/bin/hal".into(),
                    args: vec!["mcp".into()],
                    env: BTreeMap::from([("HAL_THREAD".into(), "t".into())]),
                },
                rules: crate::thread::PermissionRules {
                    deny: vec!["Bash(rm:*)".into()],
                    ..Default::default()
                },
                skills_dir: Some("/skills".into()),
                claude_settings: Some("{}".into()),
                preapproved: vec!["thread list".into()],
                imported_skills: Some(ImportedSkills {
                    version: IMPORTED_SKILLS_VERSION,
                    generation: 3,
                    skills: vec![
                        ImportedSkill {
                            name: "release-notes".into(),
                            description: "Write release notes".into(),
                            path: "/tmp/example-app/.claude/skills/release-notes".into(),
                            kind: "claude".into(),
                            scope: "repo".into(),
                            manual_only: false,
                        },
                        ImportedSkill {
                            name: "deploy".into(),
                            description: "Deploy by hand".into(),
                            path: "/tmp/home/.claude/skills/deploy".into(),
                            kind: "claude".into(),
                            scope: "home".into(),
                            manual_only: true,
                        },
                    ],
                    trust_paths: vec!["/tmp/example-app".into()],
                }),
            },
        }
    }

    /// The JSON the SDK's tests check themselves against
    /// (`plugins/sdk/tests/agent-*.json`). `HAL_WRITE_FIXTURES=1` rewrites
    /// them after a deliberate change.
    #[test]
    fn the_sdk_fixtures_match() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/sdk/tests");
        let fixtures = [
            ("agent-events.json", serde_json::to_value(every_event()).unwrap()),
            ("agent-commands.json", serde_json::to_value(every_command()).unwrap()),
            ("agent-start.json", serde_json::to_value(start_request()).unwrap()),
            ("agent-prepare.json", serde_json::to_value(prepare_request()).unwrap()),
        ];
        for (name, value) in fixtures {
            let path = dir.join(name);
            if std::env::var_os("HAL_WRITE_FIXTURES").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n")
                    .unwrap();
                continue;
            }
            let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                value, on_disk,
                "{name} differs: run with HAL_WRITE_FIXTURES=1 if that's on purpose"
            );
        }
        // And the host reads its own events back.
        let back: Vec<AgentEvent> =
            serde_json::from_value(serde_json::to_value(every_event()).unwrap()).unwrap();
        assert_eq!(back, every_event());
    }

    /// Fields a provider leaves out take their defaults.
    #[test]
    fn optional_fields_can_be_left_out() {
        let event: AgentEvent =
            serde_json::from_value(json!({"type": "result", "subtype": "success"})).unwrap();
        assert_eq!(
            event,
            AgentEvent::Result(TurnResult { subtype: "success".into(), ..Default::default() })
        );
        let event: AgentEvent = serde_json::from_value(
            json!({"type": "permission_request", "request_id": "r", "tool_name": "Bash", "input": {}}),
        )
        .unwrap();
        assert!(matches!(event, AgentEvent::PermissionRequest(r) if r.suggestions.is_empty()));
    }

    /// A start request from an app without imported skills still reads, and
    /// one with a newer list version keeps the fields this app knows.
    #[test]
    fn imported_skills_are_optional_and_versioned() {
        let mut old = serde_json::to_value(start_request()).unwrap();
        old["hal"].as_object_mut().unwrap().remove("imported_skills");
        let read: StartRequest = serde_json::from_value(old).unwrap();
        assert_eq!(read.hal.imported_skills, None);
        let newer: ImportedSkills = serde_json::from_value(json!({"version": 9, "generation": 1,
            "skills": [{"name": "a", "path": "/tmp/a", "kind": "agents",
                "scope": "home", "extra": true}], "more": 1}))
        .unwrap();
        assert_eq!(newer.skills[0].name, "a");
        assert_eq!(newer.skills[0].description, "");
        assert!(!newer.skills[0].manual_only && newer.trust_paths.is_empty());
    }

    #[test]
    fn image_block_shape() {
        assert_eq!(
            image_block("image/png", "AAAA".to_owned()),
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" },
            })
        );
    }
}
