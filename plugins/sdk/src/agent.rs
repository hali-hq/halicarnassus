//! Agent providers: run the app's threads on an agent CLI (Codex, Gemini
//! CLI, …) the way the app runs Claude Code.
//!
//! Add `.capability("agent-provider")` to your manifest (it needs no
//! approval), and `.capability("process")` to run the CLI. Then:
//!
//! 1. Say what you offer with [`provide`]: a name, whether the CLI is ready,
//!    and its models. The model picker lists them (qualified as
//!    `<your id>:<model>`); a new thread with one of them runs on you. Call
//!    it again when that changes (the CLI got installed, a login expired).
//! 2. The host asks for agents through your plugin's `call`. Hand those
//!    methods to [`Request::parse`] and answer at once: start the work,
//!    don't wait for it.
//!    - [`Request::Start`]: a thread wants an agent (start or resume one).
//!    - [`Request::Command`]: a message, interrupt, permission answer, ….
//!    - [`Request::Stop`]: the thread is done with it.
//! 3. Report what the agent does with [`emit`]: streamed text, tool calls,
//!    permission requests, the end of a turn, its exit.
//!
//! A session id names one agent the host asked for. Keep what you know about
//! each (its process id, how far you've read its output) in [`session`]
//! storage: your processes and that storage outlive your crashes, hot
//! reloads and the app's restarts in place, so a fresh instance picks up
//! where the last one stopped.
//!
//! ```ignore
//! fn call(&mut self, method: &str, args: Vec<String>, _: &Caller) -> Result<String, String> {
//!     match agent::Request::parse(method, &args) {
//!         Some(Ok(agent::Request::Start { session, config })) => self.start(session, config),
//!         Some(Ok(agent::Request::Command { session, command })) => self.command(&session, command),
//!         Some(Ok(agent::Request::Stop { session })) => self.stop(&session),
//!         Some(Err(err)) => return Err(err),
//!         None => return Err(format!("unknown method {method}")),
//!     }
//!     Ok(String::new())
//! }
//! ```
//!
//! [`session`]: crate::session

use std::collections::BTreeMap;

use crate::{
    PermissionMode, host,
    json::{Persist, Value},
    persist, persist_enum,
};

persist_enum!(PermissionMode {
    Auto,
    Ask,
    AcceptEdits,
    Plan,
    FullAccess
});

// ---- What you provide ---------------------------------------------------------------

/// What a provider offers (see [`provide`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderInfo {
    /// What to call it, e.g. `Codex`.
    pub name: String,
    /// The agent CLI is installed and ready (logged in, …).
    pub available: bool,
    /// Why it isn't available, or anything else the user should know.
    pub note: String,
    pub models: Vec<Model>,
    /// Your agents echo each user message as they read it
    /// ([`Event::UserEcho`]): a message sent mid-turn then joins the
    /// transcript where the agent took it in, not when it was sent.
    pub echoes: bool,
}
persist!(ProviderInfo {
    name,
    available,
    note,
    models, echoes });

/// A model you offer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// Your own value for it (the app adds `<your id>:` in front).
    pub value: String,
    pub display_name: String,
    pub description: String,
    /// Effort levels it accepts, e.g. `["low", "medium", "high"]`; empty if none.
    pub effort_levels: Vec<String>,
}
persist!(Model {
    value,
    display_name,
    description,
    effort_levels
});

/// Say what you offer. Call it in `init` and whenever it changes.
pub fn provide(info: &ProviderInfo) -> Result<(), String> {
    host::agent_provide(&info.to_json().to_string())
}

// ---- What the host asks -------------------------------------------------------------

/// A request from the host, through your plugin's `call`.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// `agent.start`: start (or resume) an agent for a thread.
    Start {
        session: String,
        config: StartRequest,
    },
    /// `agent.command`: something for the agent to do.
    Command { session: String, command: Command },
    /// `agent.stop`: the thread is done with this agent; end it.
    Stop { session: String },
}

impl Request {
    /// Read a `call`: `None` if it isn't an `agent.*` method, an error if
    /// its arguments don't make sense.
    pub fn parse(method: &str, args: &[String]) -> Option<Result<Request, String>> {
        let session = || {
            args.first()
                .cloned()
                .ok_or_else(|| format!("{method}: no session"))
        };
        let json = || {
            let text = args
                .get(1)
                .ok_or_else(|| format!("{method}: no argument"))?;
            Value::parse(text).ok_or_else(|| format!("{method}: not JSON"))
        };
        Some(match method {
            "agent.start" => (|| {
                let config =
                    StartRequest::from_json(&json()?).ok_or("agent.start: not a start request")?;
                Ok(Request::Start {
                    session: session()?,
                    config,
                })
            })(),
            "agent.command" => (|| {
                let command = Command::from_json(&json()?).ok_or("agent.command: not a command")?;
                Ok(Request::Command {
                    session: session()?,
                    command,
                })
            })(),
            "agent.stop" => session().map(|session| Request::Stop { session }),
            _ => return None,
        })
    }
}

/// How to start an agent ([`Request::Start`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StartRequest {
    /// The folder to work in.
    pub cwd: String,
    /// One of your model values; `None`: your default.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Resume this session (the `session_id` you reported in [`Event::SessionInfo`]).
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's history.
    pub fork_session: bool,
    /// Start a new session in a new git worktree of this name (Claude Code's
    /// `--worktree`); never set with `resume`. A provider that can't make
    /// one starts in `cwd`.
    pub worktree: Option<String>,
    /// Add this to the agent's system prompt (or its first message).
    pub append_system_prompt: Option<String>,
    /// Environment for the agent's process.
    pub env: BTreeMap<String, String>,
    /// The app's own tools, for the agent.
    pub hal: HalTools,
}

impl Default for StartRequest {
    fn default() -> Self {
        Self {
            cwd: String::new(),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Auto,
            resume: None,
            fork_session: false,
            worktree: None,
            append_system_prompt: None,
            env: BTreeMap::new(),
            hal: HalTools::default(),
        }
    }
}
persist!(StartRequest {
    cwd,
    model,
    effort,
    permission_mode,
    resume,
    fork_session,
    worktree,
    append_system_prompt,
    env,
    hal
});

/// The app's own tools: give the agent what it can take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HalTools {
    /// The thread the agent works for.
    pub thread: String,
    /// The `hal` MCP server, which lets the agent drive the app.
    pub mcp: McpServer,
    /// The thread's permission rules, in Claude Code's rule syntax.
    pub rules: Rules,
    /// A Claude Code plugin folder with the app's skills, if there is one.
    pub skills_dir: Option<String>,
    /// Claude Code `--settings` for the thread: the rules, the `hal` commands
    /// that are safe to run unasked, and hooks for the `hal` tool.
    pub claude_settings: Option<String>,
}
persist!(HalTools {
    thread,
    mcp,
    rules,
    skills_dir, claude_settings });

/// An MCP server run over stdio.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}
persist!(McpServer {
    name,
    command,
    args,
    env
});

/// Permission rules, e.g. `Bash(git push:*)` (as in
/// [`PermissionRules`](crate::PermissionRules)).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
}
persist!(Rules { allow, deny, ask });

/// Something for the agent to do ([`Request::Command`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// A user message: content blocks in the Anthropic Messages format,
    /// `{"type":"text","text":…}` and
    /// `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}`.
    Send {
        content: Vec<Value>,
    },
    /// Stop the running turn.
    Interrupt,
    /// Stop one of the tasks you reported ([`Event::Task`]).
    StopTask {
        task_id: String,
    },
    /// One of your model values, or `default`.
    SetModel {
        model: String,
    },
    /// `None`: your default.
    SetEffort {
        effort: Option<String>,
    },
    SetMode {
        mode: PermissionMode,
    },
    /// Report [`Event::ContextUsage`] (or [`Event::ContextUsageUnsupported`]).
    ContextUsage,
    /// Let the tool run: with `input` in place of what it asked for (say, a
    /// question's answers), and your suggested rules kept if `remember`.
    Allow {
        request: PermissionRequest,
        input: Option<Value>,
        remember: bool,
    },
    Deny {
        request: PermissionRequest,
    },
}

impl Command {
    fn from_json(value: &Value) -> Option<Self> {
        let str_field = |key| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let request = || PermissionRequest::from_json(value.get("request")?);
        Some(match value.get("type")?.as_str()? {
            "send" => Command::Send {
                content: Vec::from_json(value.get("content")?)?,
            },
            "interrupt" => Command::Interrupt,
            "stop_task" => Command::StopTask {
                task_id: str_field("task_id")?,
            },
            "set_model" => Command::SetModel {
                model: str_field("model")?,
            },
            "set_effort" => Command::SetEffort {
                effort: str_field("effort"),
            },
            "set_mode" => Command::SetMode {
                mode: PermissionMode::from_json(value.get("mode")?)?,
            },
            "context_usage" => Command::ContextUsage,
            "allow" => Command::Allow {
                request: request()?,
                input: value.get("input").filter(|v| !v.is_null()).cloned(),
                remember: value
                    .get("remember")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            "deny" => Command::Deny {
                request: request()?,
            },
            _ => return None,
        })
    }
}

// ---- What you report ----------------------------------------------------------------

/// Send events for one of your sessions, in order.
pub fn emit(session: &str, events: &[Event]) -> Result<(), String> {
    let json = Value::Array(events.iter().map(Event::to_json).collect());
    host::agent_emit(session, &json.to_string())
}

/// What an agent did. Report what your agent has; the app copes with any
/// event never arriving.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Ready: what it offers here (models also go to [`provide`]).
    Initialized {
        models: Vec<Model>,
        commands: Vec<CommandInfo>,
        version: Option<String>,
    },
    /// The conversation was compacted: on request (`manual`) or by itself (`auto`).
    Compacted {
        trigger: Option<String>,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// Where the session stands, at the start of each turn. `session_id` is
    /// what [`StartRequest::resume`] gets back.
    SessionInfo {
        session_id: String,
        cwd: Option<String>,
        model: Option<String>,
        permission_mode: Option<PermissionMode>,
        skills: Vec<String>,
    },
    Skills {
        names: Vec<String>,
    },
    /// An assistant message starts streaming.
    MessageStart {
        message_id: String,
    },
    /// A content block of it starts (`index` counts within the message).
    BlockStart {
        index: u64,
        kind: BlockKind,
    },
    BlockDelta {
        index: u64,
        delta: Delta,
    },
    BlockStop {
        index: u64,
    },
    /// The whole message, which replaces what streamed. Without streaming,
    /// send just this.
    Assistant {
        message_id: String,
        /// Set when a subagent (that tool call) wrote it.
        parent_tool_use_id: Option<String>,
        blocks: Vec<ContentBlock>,
        cache: Option<CacheUsage>,
    },
    /// The agent read one of the user's messages: its text.
    UserEcho {
        text: String,
    },
    PeerMessage(PeerMessage),
    /// Tool calls finished.
    ToolResults {
        parent_tool_use_id: Option<String>,
        results: Vec<ToolResult>,
    },
    /// Ask the user before a tool runs; answered with [`Command::Allow`] or
    /// [`Command::Deny`].
    PermissionRequest(PermissionRequest),
    /// Never mind that request (the turn was interrupted, say).
    PermissionWithdrawn {
        request_id: String,
    },
    ContextUsageUnsupported,
    /// A command didn't work: which (its `type`), and why.
    CommandFailed {
        command: String,
        error: String,
    },
    ContextUsage(ContextUsage),
    Task(TaskEvent),
    /// The turn is over.
    Result(TurnResult),
    /// A line the agent wrote to stderr (shown if it exits unexpectedly).
    Stderr {
        line: String,
    },
    /// The agent's process started: its id (for the task manager, and to
    /// tell which thread a peer message came from).
    ProcessStarted { pid: i32 },
    /// The agent's process ended.
    Exited {
        code: Option<i32>,
    },
}

/// Fields first, then `"type"` (or another tag) on top.
fn tagged(tag: &str, ty: &str, fields: Value) -> Value {
    let mut map = match fields {
        Value::Object(map) => map,
        _ => BTreeMap::new(),
    };
    map.insert(tag.to_owned(), Value::String(ty.to_owned()));
    Value::Object(map)
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

impl Event {
    /// Its JSON, as `agent-emit` takes it.
    pub fn to_json(&self) -> Value {
        let (ty, fields) = match self {
            Event::Initialized {
                models,
                commands,
                version,
            } => (
                "initialized",
                object([
                    ("models", models.to_json()),
                    ("commands", commands.to_json()),
                    ("version", version.to_json()),
                ]),
            ),
            Event::Compacted {
                trigger,
                pre_tokens,
                post_tokens,
            } => (
                "compacted",
                object([
                    ("trigger", trigger.to_json()),
                    ("pre_tokens", pre_tokens.to_json()),
                    ("post_tokens", post_tokens.to_json()),
                ]),
            ),
            Event::SessionInfo {
                session_id,
                cwd,
                model,
                permission_mode,
                skills,
            } => (
                "session_info",
                object([
                    ("session_id", session_id.to_json()),
                    ("cwd", cwd.to_json()),
                    ("model", model.to_json()),
                    ("permission_mode", permission_mode.to_json()),
                    ("skills", skills.to_json()),
                ]),
            ),
            Event::Skills { names } => ("skills", object([("names", names.to_json())])),
            Event::MessageStart { message_id } => (
                "message_start",
                object([("message_id", message_id.to_json())]),
            ),
            Event::BlockStart { index, kind } => (
                "block_start",
                object([("index", index.to_json()), ("kind", kind.to_json())]),
            ),
            Event::BlockDelta { index, delta } => (
                "block_delta",
                object([("index", index.to_json()), ("delta", delta.to_json())]),
            ),
            Event::BlockStop { index } => ("block_stop", object([("index", index.to_json())])),
            Event::Assistant {
                message_id,
                parent_tool_use_id,
                blocks,
                cache,
            } => (
                "assistant",
                object([
                    ("message_id", message_id.to_json()),
                    ("parent_tool_use_id", parent_tool_use_id.to_json()),
                    (
                        "blocks",
                        Value::Array(blocks.iter().map(ContentBlock::to_json).collect()),
                    ),
                    ("cache", cache.to_json()),
                ]),
            ),
            Event::UserEcho { text } => ("user_echo", object([("text", text.to_json())])),
            Event::PeerMessage(peer) => ("peer_message", peer.to_json()),
            Event::ToolResults {
                parent_tool_use_id,
                results,
            } => (
                "tool_results",
                object([
                    ("parent_tool_use_id", parent_tool_use_id.to_json()),
                    ("results", results.to_json()),
                ]),
            ),
            Event::PermissionRequest(request) => ("permission_request", request.to_json()),
            Event::PermissionWithdrawn { request_id } => (
                "permission_withdrawn",
                object([("request_id", request_id.to_json())]),
            ),
            Event::ContextUsageUnsupported => ("context_usage_unsupported", object([])),
            Event::CommandFailed { command, error } => (
                "command_failed",
                object([("command", command.to_json()), ("error", error.to_json())]),
            ),
            Event::ContextUsage(usage) => ("context_usage", usage.to_json()),
            Event::Task(task) => ("task", task.to_json()),
            Event::Result(result) => ("result", result.to_json()),
            Event::Stderr { line } => ("stderr", object([("line", line.to_json())])),
            Event::ProcessStarted { pid } => ("process_started", object([("pid", pid.to_json())])),
            Event::Exited { code } => ("exited", object([("code", code.to_json())])),
        };
        tagged("type", ty, fields)
    }
}

/// A slash command or skill the agent accepts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
}
persist!(CommandInfo {
    name,
    description,
    argument_hint
});

/// What a streamed content block holds.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    Text,
    Thinking,
    /// A tool call, whose input streams as [`Delta::InputJson`].
    ToolUse {
        id: String,
        name: String,
    },
    Other,
}

impl BlockKind {
    fn to_json(&self) -> Value {
        match self {
            BlockKind::Text => tagged("type", "text", object([])),
            BlockKind::Thinking => tagged("type", "thinking", object([])),
            BlockKind::ToolUse { id, name } => tagged(
                "type",
                "tool_use",
                object([("id", id.to_json()), ("name", name.to_json())]),
            ),
            BlockKind::Other => tagged("type", "other", object([])),
        }
    }
}

/// More of a streamed content block.
#[derive(Clone, Debug, PartialEq)]
pub enum Delta {
    Text(String),
    Thinking(String),
    /// More of a tool call's input, as JSON text.
    InputJson(String),
}

impl Delta {
    fn to_json(&self) -> Value {
        let (ty, text) = match self {
            Delta::Text(text) => ("text", text),
            Delta::Thinking(text) => ("thinking", text),
            Delta::InputJson(text) => ("input_json", text),
        };
        object([
            ("type", Value::String(ty.to_owned())),
            ("text", text.to_json()),
        ])
    }
}

/// A content block of a whole assistant message.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    /// A tool call. Show what it does with names the app knows where they
    /// fit (`Bash {command}`, `Read {file_path}`, `Edit`, `Write`,
    /// `WebSearch`, `mcp__<server>__<tool>`).
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

impl ContentBlock {
    fn to_json(&self) -> Value {
        match self {
            ContentBlock::Text { text } => {
                tagged("type", "text", object([("text", text.to_json())]))
            }
            ContentBlock::Thinking { text } => {
                tagged("type", "thinking", object([("text", text.to_json())]))
            }
            ContentBlock::ToolUse { id, name, input } => tagged(
                "type",
                "tool_use",
                object([
                    ("id", id.to_json()),
                    ("name", name.to_json()),
                    ("input", input.clone()),
                ]),
            ),
        }
    }
}

/// How a tool call came out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub content: String,
    pub is_error: bool,
}
persist!(ToolResult {
    tool_use_id,
    content,
    is_error
});

/// The agent asks before using a tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionRequest {
    /// Your id for the request; it comes back with the answer.
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub description: Option<String>,
    /// The tool call it's about, if you reported one.
    pub tool_use_id: Option<String>,
    /// Rules to keep if the user picks "always allow" (yours to define).
    pub suggestions: Vec<Value>,
}
persist!(PermissionRequest {
    request_id,
    tool_name,
    input,
    description,
    tool_use_id,
    suggestions
});

/// How a turn ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnResult {
    pub is_error: bool,
    /// How it ended, e.g. `success`, `error_during_execution` (interrupted).
    pub subtype: String,
    pub result: Option<String>,
    /// What the agent has cost so far, in US dollars: a running total since
    /// its process started, not this turn's share.
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub output_tokens: Option<u64>,
}
persist!(TurnResult {
    is_error,
    subtype,
    result,
    cost_usd,
    duration_ms,
    output_tokens
});

/// How full the context window is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextUsage {
    pub categories: Vec<ContextCategory>,
    /// What's inside the messages: (label, tokens).
    pub message_parts: Vec<(String, u64)>,
    pub total_tokens: u64,
    pub max_tokens: u64,
    /// Compaction starts at this many tokens (`None`: never on its own).
    pub auto_compact_at: Option<u64>,
}
persist!(ContextUsage {
    categories,
    message_parts,
    total_tokens,
    max_tokens,
    auto_compact_at
});

/// One slice of the context window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextCategory {
    pub id: String,
    pub name: String,
    pub tokens: u64,
    pub kind: ContextKind,
}
persist!(ContextCategory {
    id,
    name,
    tokens,
    kind
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContextKind {
    #[default]
    Used,
    /// Kept free for compaction.
    Buffer,
    Free,
}
persist_enum!(ContextKind { Used, Buffer, Free });

/// Work the agent runs beside the conversation: a background command, a
/// subagent, ….
#[derive(Clone, Debug, PartialEq)]
pub enum TaskEvent {
    Started {
        id: String,
        tool_use_id: Option<String>,
        description: String,
        kind: String,
        background: bool,
    },
    /// Every task running in the background now.
    Background {
        tasks: Vec<TaskBrief>,
    },
    Status {
        id: String,
        status: String,
    },
    Ended {
        id: String,
        tool_use_id: Option<String>,
        status: String,
        output_file: Option<String>,
        summary: Option<String>,
    },
    Progress {
        id: String,
        tool_use_id: Option<String>,
        tokens: Option<u64>,
        tool_uses: Option<u64>,
        last_tool: Option<String>,
    },
}

impl TaskEvent {
    fn to_json(&self) -> Value {
        let (ty, fields) = match self {
            TaskEvent::Started {
                id,
                tool_use_id,
                description,
                kind,
                background,
            } => (
                "started",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("description", description.to_json()),
                    ("kind", kind.to_json()),
                    ("background", background.to_json()),
                ]),
            ),
            TaskEvent::Background { tasks } => ("background", object([("tasks", tasks.to_json())])),
            TaskEvent::Status { id, status } => (
                "status",
                object([("id", id.to_json()), ("status", status.to_json())]),
            ),
            TaskEvent::Ended {
                id,
                tool_use_id,
                status,
                output_file,
                summary,
            } => (
                "ended",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("status", status.to_json()),
                    ("output_file", output_file.to_json()),
                    ("summary", summary.to_json()),
                ]),
            ),
            TaskEvent::Progress {
                id,
                tool_use_id,
                tokens,
                tool_uses,
                last_tool,
            } => (
                "progress",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("tokens", tokens.to_json()),
                    ("tool_uses", tool_uses.to_json()),
                    ("last_tool", last_tool.to_json()),
                ]),
            ),
        };
        tagged("task", ty, fields)
    }
}

/// A task in the background ([`TaskEvent::Background`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskBrief {
    pub id: String,
    pub kind: String,
    pub description: String,
}
persist!(TaskBrief {
    id,
    kind,
    description
});

/// How a request used the prompt cache, in tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CacheUsage {
    pub read: u64,
    pub written_5m: u64,
    pub written_1h: u64,
}
persist!(CacheUsage {
    read,
    written_5m,
    written_1h
});

/// A message from another session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerMessage {
    pub pid: Option<i32>,
    pub from: String,
    pub name: Option<String>,
    pub body: String,
    /// A subagent handing its report back: (task id, report).
    pub handback: Option<(String, String)>,
}
persist!(PeerMessage {
    pid,
    from,
    name,
    body,
    handback
});

#[cfg(test)]
mod tests {
    use super::*;

    /// One of every event, as the host's test (`src/agent/protocol.rs`)
    /// builds them: both must match `tests/agent-events.json`.
    fn every_event() -> Vec<Event> {
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: Value::parse(r#"{"command":"ls"}"#).unwrap(),
            description: Some("List".into()),
            tool_use_id: Some("t".into()),
            suggestions: vec![],
        };
        vec![
            Event::Initialized {
                models: vec![Model {
                    value: "m".into(),
                    display_name: "M".into(),
                    description: "d".into(),
                    effort_levels: vec!["low".into()],
                }],
                commands: vec![CommandInfo {
                    name: "c".into(),
                    description: "d".into(),
                    argument_hint: "a".into(),
                }],
                version: Some("1".into()),
            },
            Event::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(10),
                post_tokens: None,
            },
            Event::SessionInfo {
                session_id: "s".into(),
                cwd: Some("/p".into()),
                model: None,
                permission_mode: Some(PermissionMode::FullAccess),
                skills: vec!["k".into()],
            },
            Event::Skills {
                names: vec!["k".into()],
            },
            Event::MessageStart {
                message_id: "m1".into(),
            },
            Event::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            },
            Event::BlockStart {
                index: 1,
                kind: BlockKind::ToolUse {
                    id: "t".into(),
                    name: "Bash".into(),
                },
            },
            Event::BlockDelta {
                index: 0,
                delta: Delta::Text("hi".into()),
            },
            Event::BlockDelta {
                index: 1,
                delta: Delta::InputJson("{".into()),
            },
            Event::BlockStop { index: 0 },
            Event::Assistant {
                message_id: "m1".into(),
                parent_tool_use_id: None,
                blocks: vec![
                    ContentBlock::Text { text: "hi".into() },
                    ContentBlock::Thinking { text: "hm".into() },
                    ContentBlock::ToolUse {
                        id: "t".into(),
                        name: "Bash".into(),
                        input: Value::parse(r#"{"command":"ls"}"#).unwrap(),
                    },
                ],
                cache: Some(CacheUsage {
                    read: 1,
                    written_5m: 2,
                    written_1h: 3,
                }),
            },
            Event::UserEcho {
                text: "hello".into(),
            },
            Event::PeerMessage(PeerMessage {
                pid: Some(7),
                from: "uds:x".into(),
                name: None,
                body: "b".into(),
                handback: Some(("a".into(), "r".into())),
            }),
            Event::ToolResults {
                parent_tool_use_id: Some("p".into()),
                results: vec![ToolResult {
                    tool_use_id: "t".into(),
                    content: "out".into(),
                    is_error: true,
                }],
            },
            Event::PermissionRequest(request),
            Event::PermissionWithdrawn {
                request_id: "r".into(),
            },
            Event::ContextUsageUnsupported,
            Event::CommandFailed {
                command: "set_model".into(),
                error: "no".into(),
            },
            Event::ContextUsage(ContextUsage {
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
            Event::Task(TaskEvent::Started {
                id: "b".into(),
                tool_use_id: Some("t".into()),
                description: "d".into(),
                kind: "local_bash".into(),
                background: true,
            }),
            Event::Task(TaskEvent::Background {
                tasks: vec![TaskBrief {
                    id: "b".into(),
                    kind: "local_bash".into(),
                    description: "d".into(),
                }],
            }),
            Event::Task(TaskEvent::Status {
                id: "b".into(),
                status: "killed".into(),
            }),
            Event::Task(TaskEvent::Ended {
                id: "b".into(),
                tool_use_id: None,
                status: "completed".into(),
                output_file: Some("/o".into()),
                summary: None,
            }),
            Event::Task(TaskEvent::Progress {
                id: "b".into(),
                tool_use_id: None,
                tokens: Some(3),
                tool_uses: Some(1),
                last_tool: Some("Read".into()),
            }),
            Event::Result(TurnResult {
                is_error: false,
                subtype: "success".into(),
                result: Some("done".into()),
                cost_usd: Some(0.25),
                duration_ms: Some(1200),
                output_tokens: Some(9),
            }),
            Event::Stderr {
                line: "warn".into(),
            },
            Event::ProcessStarted { pid: 42 },
            Event::Exited { code: Some(1) },
        ]
    }

    #[test]
    fn events_match_the_hosts_json() {
        let expected = Value::parse(include_str!("../tests/agent-events.json")).unwrap();
        let expected = expected.as_array().unwrap();
        let events = every_event();
        assert_eq!(events.len(), expected.len());
        for (event, expected) in events.iter().zip(expected) {
            assert_eq!(&event.to_json(), expected, "{event:?}");
        }
    }

    #[test]
    fn reads_the_hosts_commands() {
        let commands = Value::parse(include_str!("../tests/agent-commands.json")).unwrap();
        let commands: Vec<Command> = commands
            .as_array()
            .unwrap()
            .iter()
            .map(|c| Command::from_json(c).unwrap())
            .collect();
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "AskUserQuestion".into(),
            input: Value::parse("{}").unwrap(),
            description: None,
            tool_use_id: None,
            suggestions: vec![Value::parse(r#"{"type":"addRules"}"#).unwrap()],
        };
        assert_eq!(
            commands,
            [
                Command::Send {
                    content: vec![Value::parse(r#"{"type":"text","text":"hi"}"#).unwrap()]
                },
                Command::Interrupt,
                Command::StopTask {
                    task_id: "b".into()
                },
                Command::SetModel { model: "m".into() },
                Command::SetEffort { effort: None },
                Command::SetMode {
                    mode: PermissionMode::AcceptEdits
                },
                Command::ContextUsage,
                Command::Allow {
                    request: request.clone(),
                    input: Some(Value::parse(r#"{"answers":{}}"#).unwrap()),
                    remember: true,
                },
                Command::Deny { request },
            ]
        );
    }

    #[test]
    fn reads_the_hosts_start_request() {
        let args = vec![
            "s1".to_owned(),
            include_str!("../tests/agent-start.json").to_owned(),
        ];
        let Some(Ok(Request::Start { session, config })) = Request::parse("agent.start", &args)
        else {
            panic!("not a start request");
        };
        assert_eq!(session, "s1");
        assert_eq!(config.cwd, "/p");
        assert_eq!(config.model.as_deref(), Some("m"));
        assert_eq!(config.permission_mode, PermissionMode::Ask);
        assert_eq!(config.env.get("HAL_THREAD").map(String::as_str), Some("t"));
        assert_eq!(config.hal.mcp.args, ["mcp"]);
        assert_eq!(config.hal.rules.deny, ["Bash(rm:*)"]);
        assert!(config.hal.rules.allow.is_empty(), "left out when empty");
        assert_eq!(Request::parse("other", &args), None);
        assert!(matches!(
            Request::parse("agent.command", &args[..1]),
            Some(Err(_))
        ));
    }
}
