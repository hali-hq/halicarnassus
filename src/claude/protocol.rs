//! Typed view of the Claude Code `--output-format stream-json` protocol.
//!
//! The CLI emits one JSON object per line. We parse into a small set of
//! events the UI cares about and deliberately ignore everything else, so new
//! fields or message types added by future CLI versions don't break us.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A model the CLI reports as available (from the `initialize` handshake).
/// Saved between launches (see `thread::ModelCatalog`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ModelInfo {
    /// Value to pass to `--model` / `set_model`, e.g. `"opus"` or `"default"`.
    pub value: String,
    pub display_name: String,
    pub description: String,
    /// Effort levels the model accepts (`--effort` / `effortLevel`), e.g.
    /// `["low", "medium", "high"]`. Empty when the model doesn't support effort.
    pub effort_levels: Vec<String>,
}

/// A slash command or skill the CLI accepts (from the `initialize` handshake).
#[derive(Clone, Debug)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
}

#[derive(Clone, Debug)]
pub enum BlockKind {
    Text,
    Thinking,
    ToolUse { id: String, name: String },
    Other,
}

#[derive(Clone, Debug)]
pub enum Delta {
    Text(String),
    Thinking(String),
    InputJson(String),
}

/// A content block from a complete `assistant` message.
#[derive(Clone, Debug)]
pub enum ContentBlock {
    Text(String),
    Thinking(String),
    ToolUse { id: String, name: String, input: Value },
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub content: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub description: Option<String>,
    pub tool_use_id: Option<String>,
    /// Rules the CLI suggests persisting if the user picks "always allow".
    pub suggestions: Vec<Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TurnResult {
    pub is_error: bool,
    pub subtype: String,
    pub result: Option<String>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// One slice of the context window (from `get_context_usage`, i.e. `/context`).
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
    /// Used, buffer and free slices, in the CLI's order. (Deferred tools,
    /// which don't occupy the window, are dropped.)
    pub categories: Vec<ContextCategory>,
    /// What's inside "Messages": tool calls, tool results, … (non-zero only).
    #[serde(default)]
    pub message_parts: Vec<(String, u64)>,
    pub total_tokens: u64,
    pub max_tokens: u64,
    /// Auto-compaction kicks in at this many tokens (`None` when disabled).
    pub auto_compact_at: Option<u64>,
}

impl ContextUsage {
}

/// Everything the session reader can report to the UI.
#[derive(Clone, Debug)]
pub enum ClaudeEvent {
    /// Response to our `initialize` control request.
    Initialized {
        models: Vec<ModelInfo>,
        commands: Vec<CommandInfo>,
        version: Option<String>,
    },
    /// The CLI compacted the conversation (`system/compact_boundary`): by
    /// `/compact` (`manual`) or on its own near the context limit (`auto`).
    Compacted {
        trigger: Option<String>,
        /// The context's size before and after, in tokens.
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// The `system/init` message at the start of each turn.
    SystemInit {
        session_id: String,
        /// The folder the session starts in.
        cwd: Option<String>,
        model: Option<String>,
        permission_mode: Option<String>,
        /// The skills the user can run as `/name` (the message's `skills`).
        skills: Vec<String>,
    },
    /// Response to a `reload_skills` control request: the skills' names.
    Skills(Vec<String>),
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
        parent_tool_use_id: Option<String>,
        blocks: Vec<ContentBlock>,
        /// How the request used the prompt cache.
        cache: Option<CacheUsage>,
    },
    /// The CLI read one of our user messages (`--replay-user-messages`): its text.
    UserEcho {
        text: String,
    },
    /// Another Claude session's message (`SendMessage`), which the CLI took
    /// in on its own: who sent it and what it said, without Claude Code's
    /// envelope.
    PeerMessage(PeerMessage),
    ToolResults {
        parent_tool_use_id: Option<String>,
        results: Vec<ToolResult>,
    },
    PermissionRequest(PermissionRequest),
    /// The CLI withdrew a pending control request (e.g. after an interrupt).
    ControlCancelled {
        request_id: String,
    },
    ControlError {
        request_id: String,
        error: String,
    },
    /// Response to `get_context_usage`.
    ContextUsage(ContextUsage),
    /// Work the session runs on its own: background commands, monitors,
    /// subagents (the `task_*` and `background_tasks_changed` messages).
    Task(TaskEvent),
    Result(TurnResult),
    Stderr(String),
    Exited {
        code: Option<i32>,
    },
}

/// A task the CLI runs beside the conversation: a background shell command
/// or monitor (`local_bash`), a subagent (`local_agent`), a workflow, ….
#[derive(Clone, Debug, PartialEq)]
pub enum TaskEvent {
    /// `task_started`.
    Started {
        id: String,
        /// The tool call that started it.
        tool_use_id: Option<String>,
        description: String,
        /// The CLI's `task_type`, e.g. `local_bash`.
        kind: String,
        /// Started in the background (`false`: the turn waits for it).
        background: bool,
    },
    /// `background_tasks_changed`: every task running in the background now.
    Background(Vec<TaskBrief>),
    /// `task_updated` with a new status (the CLI's word, e.g. `killed`).
    Status { id: String, status: String },
    /// `task_notification`: it ended.
    Ended {
        id: String,
        tool_use_id: Option<String>,
        /// `completed`, `failed`, `stopped`, ….
        status: String,
        output_file: Option<String>,
        summary: Option<String>,
    },
    /// `task_progress` (subagents): how far along it is.
    Progress {
        id: String,
        tool_use_id: Option<String>,
        tokens: Option<u64>,
        tool_uses: Option<u64>,
        last_tool: Option<String>,
    },
}

/// One entry of `background_tasks_changed`.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskBrief {
    pub id: String,
    pub kind: String,
    pub description: String,
}

impl TaskEvent {
    fn parse(subtype: &str, msg: &Value) -> Option<Self> {
        let id = || str_field(msg, "task_id");
        let tool_use_id = str_field(msg, "tool_use_id");
        Some(match subtype {
            "task_started" => TaskEvent::Started {
                id: id()?,
                tool_use_id,
                description: str_field(msg, "description").unwrap_or_default(),
                kind: str_field(msg, "task_type").unwrap_or_default(),
                background: msg.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(false),
            },
            "background_tasks_changed" => TaskEvent::Background(
                msg.get("tasks")?
                    .as_array()?
                    .iter()
                    .filter_map(|task| {
                        Some(TaskBrief {
                            id: str_field(task, "task_id")?,
                            kind: str_field(task, "task_type").unwrap_or_default(),
                            description: str_field(task, "description").unwrap_or_default(),
                        })
                    })
                    .collect(),
            ),
            "task_updated" => TaskEvent::Status {
                id: id()?,
                status: str_field(msg.get("patch")?, "status")?,
            },
            "task_notification" => TaskEvent::Ended {
                id: id()?,
                tool_use_id,
                status: str_field(msg, "status").unwrap_or_default(),
                output_file: str_field(msg, "output_file").filter(|f| !f.is_empty()),
                summary: str_field(msg, "summary").filter(|s| !s.is_empty()),
            },
            "task_progress" => {
                let usage = msg.get("usage");
                let count = |key| usage.and_then(|u| u.get(key)).and_then(Value::as_u64);
                TaskEvent::Progress {
                    id: id()?,
                    tool_use_id,
                    tokens: count("total_tokens"),
                    tool_uses: count("tool_uses"),
                    last_tool: str_field(msg, "last_tool_name"),
                }
            }
            _ => return None,
        })
    }
}

/// How one API request used the prompt cache (from its `usage`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CacheUsage {
    pub read: u64,
    /// Written with the 5-minute and the 1-hour lifetime.
    pub written_5m: u64,
    pub written_1h: u64,
}

impl CacheUsage {
    fn parse(usage: &Value) -> Option<Self> {
        let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
        let creation = usage.get("cache_creation");
        let mut cache = CacheUsage {
            read: n(usage.get("cache_read_input_tokens")),
            written_5m: n(creation.and_then(|c| c.get("ephemeral_5m_input_tokens"))),
            written_1h: n(creation.and_then(|c| c.get("ephemeral_1h_input_tokens"))),
        };
        // Older CLIs report only the total written (5-minute lifetime).
        if creation.is_none() {
            cache.written_5m = n(usage.get("cache_creation_input_tokens"));
        }
        Some(cache)
    }

    /// The request touched the cache (which refreshes its lifetime).
    pub fn used(&self) -> bool {
        self.read + self.written_5m + self.written_1h > 0
    }
}

/// A message from another Claude session (see [`ClaudeEvent::PeerMessage`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerMessage {
    /// Its process id, when Claude Code checked it's a local session.
    pub pid: Option<i32>,
    /// Its address (`uds:/tmp/cc-socks/<pid>.sock`).
    pub from: String,
    /// The name Claude Code gave that session, if it said.
    pub name: Option<String>,
    pub body: String,
    /// A subagent handing its report back: its task id (`senderTaskId`) and
    /// the report alone (`handbackReportText`, without the frame around it).
    pub handback: Option<(String, String)>,
}

impl PeerMessage {
    /// From a `user` line Claude Code wrote for a peer's message: its
    /// `origin` says so (`{"kind":"peer","from":…,"verifiedPeerPid":…,
    /// "name":…,"body":…}`). The body is cut out of the envelope when the
    /// origin doesn't carry it.
    fn parse(msg: &Value) -> Option<Self> {
        let origin = msg.get("origin")?;
        if origin.get("kind").and_then(Value::as_str) != Some("peer") {
            return None;
        }
        let body = match str_field(origin, "body") {
            Some(body) => body,
            None => envelope_body(&user_text(msg.get("message")?.get("content")?)?)?,
        };
        Some(Self {
            pid: origin
                .get("verifiedPeerPid")
                .and_then(Value::as_i64)
                .and_then(|pid| i32::try_from(pid).ok()),
            from: str_field(origin, "from").unwrap_or_default(),
            name: str_field(origin, "name"),
            body,
            handback: str_field(origin, "senderTaskId").zip(str_field(origin, "handbackReportText")),
        })
    }
}

/// What's inside the first `<cross-session-message …>…</cross-session-message>`.
fn envelope_body(text: &str) -> Option<String> {
    const OPEN: &str = "<cross-session-message";
    const CLOSE: &str = "</cross-session-message>";
    let (_, tag) = text.split_once(OPEN)?;
    let (_, inner) = tag.split_once('>')?;
    let (body, _) = inner.split_once(CLOSE)?;
    Some(body.trim_matches('\n').to_owned())
}

/// A user message's text: the string itself, or its text blocks joined.
fn user_text(content: &Value) -> Option<String> {
    match content.as_str() {
        Some(text) => Some(text.to_owned()),
        None => Some(
            content
                .as_array()?
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| str_field(b, "text"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// Parse one stdout line. Returns `None` for messages the UI doesn't need.
pub fn parse_line(line: &str) -> Option<ClaudeEvent> {
    let msg: Value = serde_json::from_str(line).ok()?;
    let ty = msg.get("type")?.as_str()?;
    let parent = msg
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .map(str::to_owned);

    match ty {
        "system" => match msg.get("subtype").and_then(Value::as_str) {
            Some("init") => Some(ClaudeEvent::SystemInit {
                session_id: str_field(&msg, "session_id")?,
                cwd: str_field(&msg, "cwd"),
                model: str_field(&msg, "model"),
                permission_mode: str_field(&msg, "permissionMode"),
                skills: names(msg.get("skills")),
            }),
            Some("compact_boundary") => {
                let meta = msg.get("compact_metadata");
                let n = |key: &str| meta.and_then(|m| m.get(key)).and_then(Value::as_u64);
                Some(ClaudeEvent::Compacted {
                    trigger: meta.and_then(|m| str_field(m, "trigger")),
                    pre_tokens: n("pre_tokens"),
                    post_tokens: n("post_tokens"),
                })
            }
            Some(subtype) => TaskEvent::parse(subtype, &msg).map(ClaudeEvent::Task),
            None => None,
        },

        // Partial streaming events. Subagent streams are skipped; their
        // complete messages still arrive and are summarized under the parent tool.
        "stream_event" if parent.is_none() => parse_stream_event(msg.get("event")?),
        "stream_event" => None,

        "assistant" => {
            let message = msg.get("message")?;
            let blocks = message
                .get("content")?
                .as_array()?
                .iter()
                .filter_map(parse_content_block)
                .collect();
            Some(ClaudeEvent::Assistant {
                message_id: str_field(message, "id").unwrap_or_default(),
                parent_tool_use_id: parent,
                blocks,
                cache: message.get("usage").and_then(CacheUsage::parse),
            })
        }

        // Another session's message, which the CLI read on its own: not
        // one of ours, so not an echo of what we wrote.
        "user"
            if parent.is_none()
                && msg.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str) == Some("peer") =>
        {
            PeerMessage::parse(&msg).map(ClaudeEvent::PeerMessage)
        }

        // One of our messages, echoed as the CLI reads it (`--replay-user-messages`).
        "user" if parent.is_none() && msg.get("message")?.get("content").is_some_and(|c| {
            c.as_array().is_some_and(|blocks| {
                !blocks.is_empty()
                    && blocks.iter().all(|b| b.get("type").and_then(Value::as_str) != Some("tool_result"))
            }) || c.is_string()
        }) =>
        {
            let text = user_text(msg.get("message")?.get("content")?)?;
            Some(ClaudeEvent::UserEcho { text })
        }

        "user" => {
            let content = msg.get("message")?.get("content")?.as_array()?;
            let results: Vec<ToolResult> = content
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
                .filter_map(|block| {
                    Some(ToolResult {
                        tool_use_id: str_field(block, "tool_use_id")?,
                        content: flatten_tool_result(block.get("content")),
                        is_error: block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
            (!results.is_empty()).then_some(ClaudeEvent::ToolResults {
                parent_tool_use_id: parent,
                results,
            })
        }

        "control_request" => {
            let request = msg.get("request")?;
            if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                return None;
            }
            Some(ClaudeEvent::PermissionRequest(PermissionRequest {
                request_id: str_field(&msg, "request_id")?,
                tool_name: str_field(request, "tool_name").unwrap_or_else(|| "tool".into()),
                input: request.get("input").cloned().unwrap_or(Value::Null),
                description: str_field(request, "description"),
                tool_use_id: str_field(request, "tool_use_id"),
                suggestions: request
                    .get("permission_suggestions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            }))
        }

        "control_cancel_request" => Some(ClaudeEvent::ControlCancelled {
            request_id: str_field(&msg, "request_id")?,
        }),

        "control_response" => {
            let response = msg.get("response")?;
            let request_id = str_field(response, "request_id").unwrap_or_default();
            if response.get("subtype").and_then(Value::as_str) == Some("error") {
                return Some(ClaudeEvent::ControlError {
                    request_id,
                    error: str_field(response, "error").unwrap_or_else(|| "unknown error".into()),
                });
            }
            let payload = response.get("response")?;
            if payload.get("categories").is_some() {
                return parse_context_usage(payload).map(ClaudeEvent::ContextUsage);
            }
            // `reload_skills` answers with the skills as `{name, …}` records.
            if let Some(skills) = payload.get("skills").and_then(Value::as_array) {
                return Some(ClaudeEvent::Skills(
                    skills.iter().filter_map(|s| str_field(s, "name")).collect(),
                ));
            }
            let models = payload.get("models")?.as_array()?;
            let commands = payload
                .get("commands")
                .and_then(Value::as_array)
                .map(|cmds| {
                    cmds.iter()
                        .filter_map(|c| {
                            let name = str_field(c, "name")?;
                            // Internal commands are prefixed with `__`.
                            (!name.starts_with("__")).then(|| CommandInfo {
                                name,
                                description: str_field(c, "description").unwrap_or_default(),
                                argument_hint: str_field(c, "argumentHint").unwrap_or_default(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(ClaudeEvent::Initialized {
                commands,
                models: models
                    .iter()
                    .filter_map(|m| {
                        Some(ModelInfo {
                            value: str_field(m, "value")?,
                            display_name: str_field(m, "displayName")
                                .or_else(|| str_field(m, "value"))?,
                            description: str_field(m, "description").unwrap_or_default(),
                            effort_levels: m
                                .get("supportedEffortLevels")
                                .and_then(Value::as_array)
                                .filter(|_| {
                                    m.get("supportsEffort").and_then(Value::as_bool) != Some(false)
                                })
                                .map(|levels| {
                                    levels
                                        .iter()
                                        .filter_map(|l| l.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                    })
                    .collect(),
                version: str_field(payload, "claude_code_version"),
            })
        }

        "result" => {
            let usage = msg.get("usage");
            Some(ClaudeEvent::Result(TurnResult {
                is_error: msg.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                subtype: str_field(&msg, "subtype").unwrap_or_default(),
                result: str_field(&msg, "result"),
                cost_usd: msg.get("total_cost_usd").and_then(Value::as_f64),
                duration_ms: msg.get("duration_ms").and_then(Value::as_u64),
                output_tokens: usage
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(Value::as_u64),
            }))
        }

        _ => None,
    }
}

fn parse_context_usage(payload: &Value) -> Option<ContextUsage> {
    let u64_field = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let categories = payload
        .get("categories")?
        .as_array()?
        .iter()
        .filter_map(|c| {
            let kind = match c.get("kind").and_then(Value::as_str) {
                Some("buffer") => ContextKind::Buffer,
                Some("free") => ContextKind::Free,
                Some("deferred") => return None,
                _ if c.get("isDeferred").and_then(Value::as_bool) == Some(true) => return None,
                _ => ContextKind::Used,
            };
            Some(ContextCategory {
                id: str_field(c, "id").unwrap_or_default(),
                name: str_field(c, "name")?,
                tokens: u64_field(c, "tokens").unwrap_or(0),
                kind,
            })
        })
        .collect();
    let message_parts = payload
        .get("messageBreakdown")
        .map(|b| {
            [
                ("toolCallTokens", "Tool calls"),
                ("toolResultTokens", "Tool results"),
                ("userMessageTokens", "Your messages"),
                ("assistantMessageTokens", "Claude's replies"),
                ("attachmentTokens", "Attachments"),
                ("redirectedContextTokens", "Redirected context"),
                ("unattributedTokens", "Other"),
            ]
            .into_iter()
            .filter_map(|(key, label)| {
                u64_field(b, key)
                    .filter(|&t| t > 0)
                    .map(|t| (label.to_owned(), t))
            })
            .collect()
        })
        .unwrap_or_default();
    let auto_compact = payload.get("isAutoCompactEnabled").and_then(Value::as_bool) != Some(false);
    Some(ContextUsage {
        categories,
        message_parts,
        total_tokens: u64_field(payload, "totalTokens")?,
        max_tokens: u64_field(payload, "maxTokens")?,
        auto_compact_at: u64_field(payload, "autoCompactThreshold").filter(|_| auto_compact),
    })
}

fn parse_stream_event(event: &Value) -> Option<ClaudeEvent> {
    let index = || event.get("index").and_then(Value::as_u64).map(|i| i as usize);
    match event.get("type")?.as_str()? {
        "message_start" => Some(ClaudeEvent::MessageStart {
            message_id: str_field(event.get("message")?, "id").unwrap_or_default(),
        }),
        "content_block_start" => {
            let block = event.get("content_block")?;
            let kind = match block.get("type").and_then(Value::as_str) {
                Some("text") => BlockKind::Text,
                Some("thinking") => BlockKind::Thinking,
                Some("tool_use") | Some("server_tool_use") => BlockKind::ToolUse {
                    id: str_field(block, "id").unwrap_or_default(),
                    name: str_field(block, "name").unwrap_or_default(),
                },
                _ => BlockKind::Other,
            };
            Some(ClaudeEvent::BlockStart {
                index: index()?,
                kind,
            })
        }
        "content_block_delta" => {
            let delta = event.get("delta")?;
            let delta = match delta.get("type")?.as_str()? {
                "text_delta" => Delta::Text(str_field(delta, "text")?),
                "thinking_delta" => Delta::Thinking(str_field(delta, "thinking")?),
                "input_json_delta" => Delta::InputJson(str_field(delta, "partial_json")?),
                _ => return None,
            };
            Some(ClaudeEvent::BlockDelta {
                index: index()?,
                delta,
            })
        }
        "content_block_stop" => Some(ClaudeEvent::BlockStop { index: index()? }),
        _ => None,
    }
}

fn parse_content_block(block: &Value) -> Option<ContentBlock> {
    match block.get("type")?.as_str()? {
        "text" => Some(ContentBlock::Text(str_field(block, "text")?)),
        "thinking" => Some(ContentBlock::Thinking(
            str_field(block, "thinking").unwrap_or_default(),
        )),
        "tool_use" | "server_tool_use" => Some(ContentBlock::ToolUse {
            id: str_field(block, "id")?,
            name: str_field(block, "name")?,
            input: block.get("input").cloned().unwrap_or(Value::Null),
        }),
        _ => None,
    }
}

/// Tool results are either a string or an array of content blocks.
fn flatten_tool_result(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => str_field(b, "text").unwrap_or_default(),
                Some("image") => "[image]".to_owned(),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A JSON array of strings (`None` or anything else: empty).
fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

// ---- Outbound messages -------------------------------------------------------

pub fn user_message(content: Vec<Value>) -> Value {
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
        "session_id": "",
    })
}

pub fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

pub fn image_block(media_type: &str, base64_data: String) -> Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "media_type": media_type, "data": base64_data },
    })
}

pub fn control_request(request_id: &str, request: Value) -> Value {
    json!({ "type": "control_request", "request_id": request_id, "request": request })
}

pub fn permission_allow(request_id: &str, input: &Value, updated_permissions: Option<&[Value]>) -> Value {
    let mut response = json!({ "behavior": "allow", "updatedInput": input });
    if let Some(perms) = updated_permissions {
        response["updatedPermissions"] = Value::Array(perms.to_vec());
    }
    control_success(request_id, response)
}

pub fn permission_deny(request_id: &str, message: &str) -> Value {
    control_success(
        request_id,
        json!({ "behavior": "deny", "message": message, "interrupt": false }),
    )
}

fn control_success(request_id: &str, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skills() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s","skills":["dataviz","halicarnassus:tasks"]}"#;
        match parse_line(init) {
            Some(ClaudeEvent::SystemInit { skills, .. }) => assert_eq!(skills, ["dataviz", "halicarnassus:tasks"]),
            other => panic!("{other:?}"),
        }
        let reload = r#"{"type":"control_response","response":{"subtype":"success","request_id":"r","response":{"skills":[{"name":"run","description":"d"},{"description":"no name"}]}}}"#;
        match parse_line(reload) {
            Some(ClaudeEvent::Skills(skills)) => assert_eq!(skills, ["run"]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parses_permission_request() {
        let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"description":"List","permission_suggestions":[{"type":"addRules"}],"tool_use_id":"t1"}}"#;
        let Some(ClaudeEvent::PermissionRequest(req)) = parse_line(line) else {
            panic!("expected permission request");
        };
        assert_eq!(req.request_id, "r1");
        assert_eq!(req.tool_name, "Bash");
        assert_eq!(req.tool_use_id.as_deref(), Some("t1"));
        assert_eq!(req.suggestions.len(), 1);
    }

    #[test]
    fn parses_text_delta() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"hi"}},"parent_tool_use_id":null}"#;
        match parse_line(line) {
            Some(ClaudeEvent::BlockDelta {
                index: 2,
                delta: Delta::Text(t),
            }) => assert_eq!(t, "hi"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn skips_subagent_stream_events() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}},"parent_tool_use_id":"toolu_1"}"#;
        assert!(parse_line(line).is_none());
    }

    /// As Claude Code 2.1.330 writes a background subagent's report.
    #[test]
    fn subagent_handbacks_name_their_task() {
        let line = r#"{"type":"user","message":{"role":"user","content":"x"},"parent_tool_use_id":null,"origin":{"kind":"peer","from":"a06aba","senderTaskId":"a06aba","name":"Explore","body":"[Subagent hand-back] … The report follows:\n  There are 2 files.","handback":true,"handbackReportText":"There are 2 files.","handbackToolUseId":"toolu_1"}}"#;
        let Some(ClaudeEvent::PeerMessage(peer)) = parse_line(line) else { panic!("not a peer message") };
        assert_eq!(peer.handback, Some(("a06aba".into(), "There are 2 files.".into())));
    }

    #[test]
    fn peer_messages_are_not_echoes() {
        // As Claude Code 2.1 writes one SendMessage delivered to an idle session.
        let line = r#"{"type":"user","message":{"role":"user","content":"Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/cc-socks/6485.sock\" from-name=\"proj-67\" from-mode=\"prompting\">\nping\n</cross-session-message>\n\nThis came from another Claude session."},"parent_tool_use_id":null,"isReplay":true,"isSynthetic":true,"origin":{"kind":"peer","from":"uds:/tmp/cc-socks/6485.sock","verifiedPeerPid":6485,"name":"proj-67","body":"ping","verifiedLocal":true}}"#;
        let expected = PeerMessage {
            pid: Some(6485),
            from: "uds:/tmp/cc-socks/6485.sock".into(),
            name: Some("proj-67".into()),
            body: "ping".into(),
            handback: None,
        };
        let peer = |line: &str| match parse_line(line) {
            Some(ClaudeEvent::PeerMessage(peer)) => peer,
            other => panic!("expected a peer message, got {other:?}"),
        };
        assert_eq!(peer(line), expected);
        // Without `body` in the origin, it's cut out of the envelope.
        assert_eq!(peer(&line.replace(r#","body":"ping""#, "")), expected);
    }

    #[test]
    fn envelope_bodies() {
        assert_eq!(envelope_body("x <cross-session-message from=\"a\">\nhi\nthere\n</cross-session-message> y").as_deref(), Some("hi\nthere"));
        assert_eq!(envelope_body("<cross-session-message from=\"a\">unclosed"), None);
        assert_eq!(envelope_body("plain"), None);
    }

    #[test]
    fn flattens_array_tool_results() {
        // A message of ours echoed back (`--replay-user-messages`) isn't a tool result.
        let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"parent_tool_use_id":null}"#;
        assert!(matches!(parse_line(echo), Some(ClaudeEvent::UserEcho { text }) if text == "hi"));
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"is_error":true}]}}"#;
        let Some(ClaudeEvent::ToolResults { results, .. }) = parse_line(line) else {
            panic!("expected tool results");
        };
        assert_eq!(results[0].content, "a\nb");
        assert!(results[0].is_error);
    }

    #[test]
    fn parses_context_usage() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"get_context_usage_3","response":{"categories":[{"id":"system_prompt","name":"System prompt","tokens":2522,"kind":"used"},{"id":"system_tools_deferred","name":"System tools (deferred)","tokens":19750,"isDeferred":true,"kind":"deferred"},{"id":"messages","name":"Messages","tokens":10,"kind":"used"},{"id":"autocompact_buffer","name":"Autocompact buffer","tokens":33000,"kind":"buffer"},{"id":"free_space","name":"Free space","tokens":945329,"kind":"free"}],"totalTokens":2532,"maxTokens":1000000,"autoCompactThreshold":967000,"isAutoCompactEnabled":true,"messageBreakdown":{"toolCallTokens":4,"toolResultTokens":0,"userMessageTokens":6}}}}"#;
        let Some(ClaudeEvent::ContextUsage(usage)) = parse_line(line) else {
            panic!("expected context usage");
        };
        assert_eq!(usage.total_tokens, 2532);
        assert_eq!(usage.max_tokens, 1_000_000);
        assert_eq!(usage.auto_compact_at, Some(967_000));
        assert_eq!(usage.categories.len(), 4, "deferred tools are dropped");
        assert_eq!(usage.categories[3].kind, ContextKind::Free);
        assert_eq!(
            usage.message_parts,
            vec![("Tool calls".to_owned(), 4), ("Your messages".to_owned(), 6)]
        );
    }

    #[test]
    fn parses_result() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1200,"num_turns":2,"total_cost_usd":0.01,"usage":{"input_tokens":5,"output_tokens":9}}"#;
        let Some(ClaudeEvent::Result(r)) = parse_line(line) else {
            panic!("expected result");
        };
        assert_eq!(r.duration_ms, Some(1200));
        assert_eq!(r.output_tokens, Some(9));
    }

    #[test]
    fn reads_a_compact_boundary() {
        let line = r#"{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"u","compact_metadata":{"trigger":"manual","pre_tokens":22819,"post_tokens":6164,"duration_ms":3795}}"#;
        let Some(ClaudeEvent::Compacted { trigger, pre_tokens, post_tokens }) = parse_line(line) else {
            panic!("expected a compact boundary");
        };
        assert_eq!(trigger.as_deref(), Some("manual"));
        assert_eq!((pre_tokens, post_tokens), (Some(22819), Some(6164)));
    }

    #[test]
    fn assistant_usage_says_how_the_cache_was_used() {
        let line = r#"{"type":"assistant","message":{"id":"m","content":[],"usage":{"cache_creation_input_tokens":204,"cache_read_input_tokens":22961,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":204}}}}"#;
        let Some(ClaudeEvent::Assistant { cache: Some(cache), .. }) = parse_line(line) else {
            panic!("expected cache usage");
        };
        assert_eq!(cache, CacheUsage { read: 22961, written_5m: 0, written_1h: 204 });
        assert!(cache.used());
        // Older CLIs: only the total written, at the 5-minute lifetime.
        let old = r#"{"type":"assistant","message":{"id":"m","content":[],"usage":{"cache_creation_input_tokens":10,"cache_read_input_tokens":0}}}"#;
        let Some(ClaudeEvent::Assistant { cache: Some(cache), .. }) = parse_line(old) else { panic!() };
        assert_eq!(cache.written_5m, 10);
    }

    /// Lines as CLI 2.1.330 writes them for a background command that was stopped.
    #[test]
    fn parses_task_messages() {
        let task = |line| match parse_line(line) {
            Some(ClaudeEvent::Task(task)) => Some(task),
            _ => None,
        };
        let started = r#"{"type":"system","subtype":"task_started","task_id":"b1","run_id":"r","tool_use_id":"toolu_1","description":"Sleep then echo","is_backgrounded":true,"task_type":"local_bash","session_id":"s"}"#;
        assert_eq!(
            task(started),
            Some(TaskEvent::Started {
                id: "b1".into(),
                tool_use_id: Some("toolu_1".into()),
                description: "Sleep then echo".into(),
                kind: "local_bash".into(),
                background: true,
            })
        );
        let running = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","run_id":"r","task_type":"local_bash","description":"Sleep then echo"}]}"#;
        let Some(TaskEvent::Background(tasks)) = task(running) else { panic!() };
        assert_eq!(tasks, [TaskBrief { id: "b1".into(), kind: "local_bash".into(), description: "Sleep then echo".into() }]);
        let updated = r#"{"type":"system","subtype":"task_updated","task_id":"b1","patch":{"status":"killed","end_time":1795387245059}}"#;
        assert_eq!(
            task(updated),
            Some(TaskEvent::Status { id: "b1".into(), status: "killed".into() })
        );
        // A patch without a status (say, a new description) isn't news.
        assert_eq!(task(r#"{"type":"system","subtype":"task_updated","task_id":"b1","patch":{"end_time":1}}"#), None);
        let ended = r#"{"type":"system","subtype":"task_notification","task_id":"b1","tool_use_id":"toolu_1","status":"stopped","output_file":"/tmp/b1.output","summary":"Sleep then echo"}"#;
        assert_eq!(
            task(ended),
            Some(TaskEvent::Ended {
                id: "b1".into(),
                tool_use_id: Some("toolu_1".into()),
                status: "stopped".into(),
                output_file: Some("/tmp/b1.output".into()),
                summary: Some("Sleep then echo".into()),
            })
        );
        assert_eq!(task(r#"{"type":"system","subtype":"status","status":"requesting"}"#), None);
    }
}
