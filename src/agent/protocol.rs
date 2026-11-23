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

/// A model the agent offers. Saved between launches (see `thread::ModelCatalog`).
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
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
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
    /// What the agent's process has cost so far, in US dollars: a running
    /// total since it started, not this turn's share.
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
    /// The skills' names, when asked for again.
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
    ContextUsage(ContextUsage),
    /// Work the session runs on its own: background commands, monitors,
    /// subagents.
    Task(TaskEvent),
    /// The turn is over.
    Result(TurnResult),
    /// A line the agent's process wrote to stderr.
    Stderr {
        line: String,
    },
    /// The agent's process ended.
    Exited {
        code: Option<i32>,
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

/// A text block of a user message ([`AgentCommand::Send`]).
pub fn text_block(text: &str) -> Value {
    serde_json::json!({ "type": "text", "text": text })
}

/// An image block of a user message ([`AgentCommand::Send`]).
pub fn image_block(media_type: &str, base64_data: String) -> Value {
    serde_json::json!({
        "type": "image",
        "source": { "type": "base64", "media_type": media_type, "data": base64_data },
    })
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
                kind: BlockKind::ToolUse {
                    id: "t".into(),
                    name: "Bash".into(),
                },
            },
            json!({"type": "block_start", "index": 1, "kind": {"type": "tool_use", "id": "t", "name": "Bash"}}),
        );
        round_trip(
            AgentEvent::BlockDelta {
                index: 0,
                delta: Delta::InputJson("{\"a".into()),
            },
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
                cache: Some(CacheUsage {
                    read: 1,
                    written_5m: 0,
                    written_1h: 2,
                }),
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
            AgentEvent::Stderr { line: "x".into() },
            json!({"type": "stderr", "line": "x"}),
        );
        round_trip(
            AgentEvent::Exited { code: Some(1) },
            json!({"type": "exited", "code": 1}),
        );
    }

    #[test]
    fn commands_have_a_stable_json_form() {
        round_trip(
            AgentCommand::Send {
                content: vec![json!({"type": "text", "text": "hi"})],
            },
            json!({"type": "send", "content": [{"type": "text", "text": "hi"}]}),
        );
        round_trip(AgentCommand::Interrupt, json!({"type": "interrupt"}));
        round_trip(
            AgentCommand::SetEffort { effort: None },
            json!({"type": "set_effort", "effort": null}),
        );
        round_trip(
            AgentCommand::SetMode {
                mode: PermissionMode::Plan,
            },
            json!({"type": "set_mode", "mode": "Plan"}),
        );
    }

    /// Fields a provider leaves out take their defaults.
    #[test]
    fn optional_fields_can_be_left_out() {
        let event: AgentEvent =
            serde_json::from_value(json!({"type": "result", "subtype": "success"})).unwrap();
        assert_eq!(
            event,
            AgentEvent::Result(TurnResult {
                subtype: "success".into(),
                ..Default::default()
            })
        );
        let event: AgentEvent = serde_json::from_value(
            json!({"type": "permission_request", "request_id": "r", "tool_name": "Bash", "input": {}}),
        )
        .unwrap();
        assert!(matches!(event, AgentEvent::PermissionRequest(r) if r.suggestions.is_empty()));
    }
}
