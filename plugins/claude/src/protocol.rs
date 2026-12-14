//! Claude Code's `--output-format stream-json` protocol, read into agent
//! events, and the messages written to it.
//!
//! The CLI writes one JSON object per line. We read the events a thread cares
//! about and ignore everything else, so new fields or message types added by
//! later CLI versions don't break us.

use hal_sdk::{
    PermissionMode,
    agent::{
        BlockKind, CacheUsage, CommandInfo, ContentBlock, ContextCategory, ContextKind,
        ContextUsage, Delta, Event, Model, ModelUsage, PeerMessage, PermissionRequest,
        RequestUsage, TaskBrief, TaskEvent, TokenCounts, ToolResult, TurnResult,
    },
    json::Value,
};

/// Request-id prefix of context-usage requests (to recognize their errors).
pub const CONTEXT_USAGE_REQUEST: &str = "get_context_usage";

/// The CLI's name for a permission mode (`--permission-mode`, `set_permission_mode`).
pub fn mode_value(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::Ask => "manual",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Plan => "plan",
        PermissionMode::FullAccess => "bypassPermissions",
    }
}

/// A permission mode from the CLI's name for it.
pub fn parse_mode(value: &str) -> Option<PermissionMode> {
    Some(match value {
        "auto" => PermissionMode::Auto,
        "manual" | "default" => PermissionMode::Ask,
        "acceptEdits" => PermissionMode::AcceptEdits,
        "plan" => PermissionMode::Plan,
        "bypassPermissions" => PermissionMode::FullAccess,
        _ => return None,
    })
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn u64_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).filter(|n| *n >= 0.).map(|n| n as u64)
}

fn bool_field(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

/// A JSON array of strings (`None` or anything else: empty).
fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Read one line the CLI wrote: its event (`None` for messages a thread
/// doesn't need), without the token usage [`parse_events`] adds.
#[cfg(test)]
pub fn parse_line(line: &str) -> Option<Event> {
    parse_message(&Value::parse(line)?)
}

/// Every event one line the CLI wrote makes: its event, and what it says
/// about token usage. A request's [`Event::Usage`] follows its
/// [`Event::Assistant`]; a turn's [`Event::TurnUsage`] comes before its
/// [`Event::Result`]. Empty for a line that isn't JSON.
pub fn parse_events(line: &str) -> Vec<Event> {
    let Some(msg) = Value::parse(line) else { return Vec::new() };
    let usage = parse_usage(&msg);
    let event = parse_message(&msg);
    let checkpoint = parse_checkpoint(&msg);
    match usage {
        Some(turn @ Event::TurnUsage { .. }) => {
            [Some(turn), event, checkpoint].into_iter().flatten().collect()
        }
        usage => [event, checkpoint, usage].into_iter().flatten().collect(),
    }
}

/// A message of the thread's own conversation (not a subagent's) that the
/// session's transcript keeps under its `uuid`: where a later resume can
/// cut it (`--resume-session-at`).
fn parse_checkpoint(msg: &Value) -> Option<Event> {
    let user = match msg.get("type")?.as_str()? {
        "user" => true,
        "assistant" => false,
        _ => return None,
    };
    if !msg.get("parent_tool_use_id").is_none_or(Value::is_null) {
        return None;
    }
    Some(Event::Checkpoint { id: str_field(msg, "uuid")?, user })
}

/// What a line says about token usage: a request's (its stream's start
/// and end, an `assistant` line) or a turn's (`result`).
fn parse_usage(msg: &Value) -> Option<Event> {
    let parent = str_field(msg, "parent_tool_use_id");
    match msg.get("type")?.as_str()? {
        // The figures as the reply started (output tokens so far). The
        // stream's start has them too, but subagents' replies don't stream.
        "assistant" => {
            let message = msg.get("message")?;
            let model = str_field(message, "model");
            // Made by Claude Code itself (an API error, "Login expired"):
            // no request.
            if model.as_deref() == Some("<synthetic>") {
                return None;
            }
            let (tokens, writes_unsplit) = parse_tokens(message.get("usage")?);
            if tokens == TokenCounts::default() {
                return None;
            }
            Some(Event::Usage(RequestUsage {
                message_id: str_field(message, "id").unwrap_or_default(),
                parent_tool_use_id: parent,
                model,
                tokens,
                writes_unsplit,
            }))
        }
        // The main agent's stream: its start (so a reply interrupted before
        // its first block is counted too), and its end, with the final
        // output for the message streaming now. Subagents' replies don't
        // stream: theirs keep the output counted at the start.
        "stream_event" if parent.is_none() => {
            let event = msg.get("event")?;
            match event.get("type")?.as_str()? {
                "message_start" => {
                    let message = event.get("message")?;
                    let (tokens, writes_unsplit) = parse_tokens(message.get("usage")?);
                    if tokens == TokenCounts::default() {
                        return None;
                    }
                    Some(Event::Usage(RequestUsage {
                        message_id: str_field(message, "id")?,
                        parent_tool_use_id: None,
                        model: str_field(message, "model"),
                        tokens,
                        writes_unsplit,
                    }))
                }
                "message_delta" => {
                    let (tokens, writes_unsplit) = parse_tokens(event.get("usage")?);
                    Some(Event::Usage(RequestUsage {
                        tokens,
                        writes_unsplit,
                        ..RequestUsage::default()
                    }))
                }
                _ => None,
            }
        }
        // This turn's share (`modelUsage` has the session's totals). Older
        // CLIs leave it out: the turn goes without.
        "result" => {
            let models = msg.get("model_usage_since_last_result")?.as_object()?;
            let models = models
                .iter()
                .map(|(model, usage)| ModelUsage {
                    model: model.clone(),
                    tokens: parse_model_tokens(usage),
                    cost_usd: usage.get("costUSD").and_then(Value::as_f64),
                })
                .collect();
            Some(Event::TurnUsage { models })
        }
        _ => None,
    }
}

/// A request's tokens, from a message's `usage`, and whether the cache
/// writes' split by lifetime is a guess (only their total was there).
fn parse_tokens(usage: &Value) -> (TokenCounts, bool) {
    let lifetimes =
        |c: &Value| (count(c, "ephemeral_5m_input_tokens"), count(c, "ephemeral_1h_input_tokens"));
    // By lifetime: on the usage itself, or (at the end of a stream) per
    // server-side iteration.
    let split =
        match (usage.get("cache_creation"), usage.get("iterations").and_then(Value::as_array)) {
            (Some(c), _) => Some(lifetimes(c)),
            (None, Some(iterations)) => Some(
                iterations
                    .iter()
                    .filter_map(|i| i.get("cache_creation"))
                    .map(lifetimes)
                    .fold((0u64, 0u64), |(a, b), (c, d)| {
                        (a.saturating_add(c), b.saturating_add(d))
                    }),
            ),
            (None, None) => None,
        };
    let total = count(usage, "cache_creation_input_tokens");
    let (written_5m, written_1h) = split.unwrap_or((0, 0));
    let (written_5m, written_1h, guessed) = with_unsplit(written_5m, written_1h, total);
    let tokens = TokenCounts {
        input: count(usage, "input_tokens"),
        output: count(usage, "output_tokens"),
        cache_read: count(usage, "cache_read_input_tokens"),
        written_5m,
        written_1h,
    };
    (tokens, guessed)
}

/// A token count (0 when missing).
fn count(value: &Value, key: &str) -> u64 {
    u64_field(value, key).unwrap_or(0)
}

/// One model's tokens, from a `result`'s `model_usage_since_last_result`.
fn parse_model_tokens(usage: &Value) -> TokenCounts {
    let (written_5m, written_1h, _) = with_unsplit(
        count(usage, "cacheCreationEphemeral5mInputTokens"),
        count(usage, "cacheCreationEphemeral1hInputTokens"),
        count(usage, "cacheCreationInputTokens"),
    );
    TokenCounts {
        input: count(usage, "inputTokens"),
        output: count(usage, "outputTokens"),
        cache_read: count(usage, "cacheReadInputTokens"),
        written_5m,
        written_1h,
    }
}

/// Cache writes by lifetime, with whatever of the `total` the split leaves
/// out (older CLIs report only the total; a partial split) counted as
/// 5-minute ones, and whether there was any: then the split is a guess.
fn with_unsplit(written_5m: u64, written_1h: u64, total: u64) -> (u64, u64, bool) {
    let missing = total.saturating_sub(written_5m.saturating_add(written_1h));
    (written_5m.saturating_add(missing), written_1h, missing > 0)
}

fn parse_message(msg: &Value) -> Option<Event> {
    let ty = msg.get("type")?.as_str()?;
    let parent = str_field(msg, "parent_tool_use_id");

    match ty {
        "system" => match msg.get("subtype").and_then(Value::as_str) {
            Some("init") => Some(Event::SessionInfo {
                session_id: str_field(msg, "session_id")?,
                cwd: str_field(msg, "cwd"),
                model: str_field(msg, "model"),
                permission_mode: str_field(msg, "permissionMode").as_deref().and_then(parse_mode),
                skills: names(msg.get("skills")),
            }),
            Some("compact_boundary") => {
                let meta = msg.get("compact_metadata");
                Some(Event::Compacted {
                    trigger: meta.and_then(|m| str_field(m, "trigger")),
                    pre_tokens: meta.and_then(|m| u64_field(m, "pre_tokens")),
                    post_tokens: meta.and_then(|m| u64_field(m, "post_tokens")),
                })
            }
            Some(subtype) => parse_task(subtype, msg).map(Event::Task),
            None => None,
        },

        // Partial streaming events. Subagent streams are skipped (the last
        // arm); their complete messages still arrive and are summarized under
        // the parent tool.
        "stream_event" if parent.is_none() => parse_stream_event(msg.get("event")?),

        "assistant" => {
            let message = msg.get("message")?;
            let blocks = message
                .get("content")?
                .as_array()?
                .iter()
                .filter_map(parse_content_block)
                .collect();
            Some(Event::Assistant {
                message_id: str_field(message, "id").unwrap_or_default(),
                parent_tool_use_id: parent,
                blocks,
                cache: message.get("usage").map(parse_cache),
            })
        }

        // Another session's message, which the CLI read on its own: not one
        // of ours, so not an echo of what we wrote.
        "user"
            if parent.is_none()
                && msg.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str)
                    == Some("peer") =>
        {
            parse_peer(msg).map(Event::PeerMessage)
        }

        // A message the CLI made itself (a task notification, a hook's
        // context: it replays those with `isSynthetic`): not one we wrote,
        // so not an echo.
        "user"
            if parent.is_none()
                && bool_field(msg, "isSynthetic") == Some(true)
                && is_echo(msg.get("message")?.get("content")?) =>
        {
            None
        }

        // One of our messages, echoed as the CLI reads it (`--replay-user-messages`).
        "user" if parent.is_none() && is_echo(msg.get("message")?.get("content")?) => {
            Some(Event::UserEcho { text: user_text(msg.get("message")?.get("content")?)? })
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
                        is_error: bool_field(block, "is_error").unwrap_or(false),
                    })
                })
                .collect();
            (!results.is_empty())
                .then_some(Event::ToolResults { parent_tool_use_id: parent, results })
        }

        "control_request" => {
            let request = msg.get("request")?;
            if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                return None;
            }
            Some(Event::PermissionRequest(PermissionRequest {
                request_id: str_field(msg, "request_id")?,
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

        "control_cancel_request" => {
            Some(Event::PermissionWithdrawn { request_id: str_field(msg, "request_id")? })
        }

        "control_response" => parse_control_response(msg.get("response")?),

        "result" => Some(Event::Result(TurnResult {
            is_error: bool_field(msg, "is_error").unwrap_or(false),
            subtype: str_field(msg, "subtype").unwrap_or_default(),
            result: str_field(msg, "result"),
            cost_usd: msg.get("total_cost_usd").and_then(Value::as_f64),
            duration_ms: u64_field(msg, "duration_ms"),
            output_tokens: msg.get("usage").and_then(|u| u64_field(u, "output_tokens")),
        })),

        _ => None,
    }
}

/// A user message of ours (text or blocks), not tool results.
fn is_echo(content: &Value) -> bool {
    content.as_str().is_some()
        || content.as_array().is_some_and(|blocks| {
            !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|b| b.get("type").and_then(Value::as_str) != Some("tool_result"))
        })
}

/// The slash commands and skills a control response lists (`initialize`,
/// `reload_plugins`), without internal ones (`__…`).
pub fn commands(payload: &Value) -> Vec<CommandInfo> {
    payload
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
        .unwrap_or_default()
}

fn parse_control_response(response: &Value) -> Option<Event> {
    let request_id = str_field(response, "request_id").unwrap_or_default();
    if response.get("subtype").and_then(Value::as_str) == Some("error") {
        let error = str_field(response, "error").unwrap_or_else(|| "unknown error".into());
        // Older CLIs can't do `get_context_usage`.
        return Some(if request_id.starts_with(CONTEXT_USAGE_REQUEST) {
            Event::ContextUsageUnsupported
        } else {
            Event::CommandFailed { command: request_id, error }
        });
    }
    let payload = response.get("response")?;
    if payload.get("categories").is_some() {
        return parse_context_usage(payload).map(Event::ContextUsage);
    }
    // `reload_skills` answers with the skills as `{name, …}` records.
    if let Some(skills) = payload.get("skills").and_then(Value::as_array) {
        return Some(Event::Skills {
            names: skills.iter().filter_map(|s| str_field(s, "name")).collect(),
        });
    }
    let models = payload.get("models")?.as_array()?;
    Some(Event::Initialized {
        commands: commands(payload),
        models: models
            .iter()
            .filter_map(|m| {
                Some(Model {
                    value: str_field(m, "value")?,
                    display_name: str_field(m, "displayName").or_else(|| str_field(m, "value"))?,
                    description: str_field(m, "description").unwrap_or_default(),
                    effort_levels: if bool_field(m, "supportsEffort") == Some(false) {
                        Vec::new()
                    } else {
                        names(m.get("supportedEffortLevels"))
                    },
                    group: None,
                })
            })
            .collect(),
        version: str_field(payload, "claude_code_version"),
    })
}

/// The `task_*` and `background_tasks_changed` messages.
fn parse_task(subtype: &str, msg: &Value) -> Option<TaskEvent> {
    let id = || str_field(msg, "task_id");
    let tool_use_id = str_field(msg, "tool_use_id");
    Some(match subtype {
        "task_started" => TaskEvent::Started {
            id: id()?,
            tool_use_id,
            description: str_field(msg, "description").unwrap_or_default(),
            kind: str_field(msg, "task_type").unwrap_or_default(),
            background: bool_field(msg, "is_backgrounded").unwrap_or(false),
        },
        "background_tasks_changed" => TaskEvent::Background {
            tasks: msg
                .get("tasks")?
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
        },
        "task_updated" => {
            TaskEvent::Status { id: id()?, status: str_field(msg.get("patch")?, "status")? }
        }
        "task_notification" => TaskEvent::Ended {
            id: id()?,
            tool_use_id,
            status: str_field(msg, "status").unwrap_or_default(),
            output_file: str_field(msg, "output_file").filter(|f| !f.is_empty()),
            summary: str_field(msg, "summary").filter(|s| !s.is_empty()),
        },
        "task_progress" => {
            let usage = msg.get("usage");
            TaskEvent::Progress {
                id: id()?,
                tool_use_id,
                tokens: usage.and_then(|u| u64_field(u, "total_tokens")),
                tool_uses: usage.and_then(|u| u64_field(u, "tool_uses")),
                last_tool: str_field(msg, "last_tool_name"),
            }
        }
        _ => return None,
    })
}

/// How a request used the prompt cache, from its `usage`.
fn parse_cache(usage: &Value) -> CacheUsage {
    let (tokens, _) = parse_tokens(usage);
    CacheUsage {
        read: tokens.cache_read,
        written_5m: tokens.written_5m,
        written_1h: tokens.written_1h,
    }
}

/// From a `user` line Claude Code wrote for a peer's message: its `origin`
/// says so (`{"kind":"peer","from":…,"verifiedPeerPid":…,"name":…,"body":…}`).
/// The body is cut out of the envelope when the origin doesn't carry it.
fn parse_peer(msg: &Value) -> Option<PeerMessage> {
    let origin = msg.get("origin")?;
    if origin.get("kind").and_then(Value::as_str) != Some("peer") {
        return None;
    }
    let body = match str_field(origin, "body") {
        Some(body) => body,
        None => envelope_body(&user_text(msg.get("message")?.get("content")?)?)?,
    };
    Some(PeerMessage {
        pid: origin
            .get("verifiedPeerPid")
            .and_then(Value::as_f64)
            .filter(|p| p.fract() == 0. && (1. ..=f64::from(i32::MAX)).contains(p))
            .map(|p| p as i32),
        from: str_field(origin, "from").unwrap_or_default(),
        name: str_field(origin, "name"),
        body,
        handback: str_field(origin, "senderTaskId").zip(str_field(origin, "handbackReportText")),
    })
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

fn parse_context_usage(payload: &Value) -> Option<ContextUsage> {
    let categories = payload
        .get("categories")?
        .as_array()?
        .iter()
        .filter_map(|c| {
            let kind = match c.get("kind").and_then(Value::as_str) {
                Some("buffer") => ContextKind::Buffer,
                Some("free") => ContextKind::Free,
                Some("deferred") => return None,
                _ if bool_field(c, "isDeferred") == Some(true) => return None,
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
                u64_field(b, key).filter(|&t| t > 0).map(|t| (label.to_owned(), t))
            })
            .collect()
        })
        .unwrap_or_default();
    let auto_compact = bool_field(payload, "isAutoCompactEnabled") != Some(false);
    Some(ContextUsage {
        categories,
        message_parts,
        total_tokens: u64_field(payload, "totalTokens")?,
        max_tokens: u64_field(payload, "maxTokens")?,
        auto_compact_at: u64_field(payload, "autoCompactThreshold").filter(|_| auto_compact),
    })
}

fn parse_stream_event(event: &Value) -> Option<Event> {
    let index = || u64_field(event, "index");
    match event.get("type")?.as_str()? {
        "message_start" => Some(Event::MessageStart {
            message_id: str_field(event.get("message")?, "id").unwrap_or_default(),
        }),
        "content_block_start" => {
            let block = event.get("content_block")?;
            let kind = match block.get("type").and_then(Value::as_str) {
                Some("text") => BlockKind::Text,
                Some("thinking") => BlockKind::Thinking,
                Some("tool_use" | "server_tool_use") => BlockKind::ToolUse {
                    id: str_field(block, "id").unwrap_or_default(),
                    name: str_field(block, "name").unwrap_or_default(),
                },
                _ => BlockKind::Other,
            };
            Some(Event::BlockStart { index: index()?, kind })
        }
        "content_block_delta" => {
            let delta = event.get("delta")?;
            let delta = match delta.get("type")?.as_str()? {
                "text_delta" => Delta::Text(str_field(delta, "text")?),
                "thinking_delta" => Delta::Thinking(str_field(delta, "thinking")?),
                "input_json_delta" => Delta::InputJson(str_field(delta, "partial_json")?),
                _ => return None,
            };
            Some(Event::BlockDelta { index: index()?, delta })
        }
        "content_block_stop" => Some(Event::BlockStop { index: index()? }),
        _ => None,
    }
}

fn parse_content_block(block: &Value) -> Option<ContentBlock> {
    match block.get("type")?.as_str()? {
        "text" => Some(ContentBlock::Text { text: str_field(block, "text")? }),
        "thinking" => {
            Some(ContentBlock::Thinking { text: str_field(block, "thinking").unwrap_or_default() })
        }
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

// ---- Messages to the CLI ------------------------------------------------------------

/// An object from `(key, value)` pairs.
pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn string(s: &str) -> Value {
    Value::String(s.to_owned())
}

/// A user turn made of content blocks (text and/or images).
pub fn user_message(content: Vec<Value>) -> Value {
    object([
        ("type", string("user")),
        ("message", object([("role", string("user")), ("content", Value::Array(content))])),
        ("parent_tool_use_id", Value::Null),
        ("session_id", string("")),
    ])
}

pub fn control_request(request_id: &str, request: Value) -> Value {
    object([
        ("type", string("control_request")),
        ("request_id", string(request_id)),
        ("request", request),
    ])
}

pub fn permission_allow(
    request_id: &str,
    input: Value,
    updated_permissions: Option<&[Value]>,
) -> Value {
    let mut response = object([("behavior", string("allow")), ("updatedInput", input)]);
    if let (Some(perms), Value::Object(map)) = (updated_permissions, &mut response) {
        map.insert("updatedPermissions".into(), Value::Array(perms.to_vec()));
    }
    control_success(request_id, response)
}

pub fn permission_deny(request_id: &str, message: &str) -> Value {
    control_success(
        request_id,
        object([
            ("behavior", string("deny")),
            ("message", string(message)),
            ("interrupt", Value::Bool(false)),
        ]),
    )
}

fn control_success(request_id: &str, response: Value) -> Value {
    object([
        ("type", string("control_response")),
        (
            "response",
            object([
                ("subtype", string("success")),
                ("request_id", string(request_id)),
                ("response", response),
            ]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skills() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s","skills":["dataviz","halicarnassus:tasks"],"permissionMode":"acceptEdits"}"#;
        match parse_line(init) {
            Some(Event::SessionInfo { skills, permission_mode, .. }) => {
                assert_eq!(skills, ["dataviz", "halicarnassus:tasks"]);
                assert_eq!(permission_mode, Some(PermissionMode::AcceptEdits));
            }
            other => panic!("{other:?}"),
        }
        let reload = r#"{"type":"control_response","response":{"subtype":"success","request_id":"r","response":{"skills":[{"name":"run","description":"d"},{"description":"no name"}]}}}"#;
        assert_eq!(parse_line(reload), Some(Event::Skills { names: vec!["run".into()] }));
    }

    #[test]
    fn the_threads_own_messages_are_checkpoints() {
        let checkpoints = |line: &str| -> Vec<String> {
            parse_events(line)
                .into_iter()
                .filter_map(|e| match e {
                    Event::Checkpoint { id, .. } => Some(id),
                    _ => None,
                })
                .collect()
        };
        // After the echo itself, so a message joins the transcript before it.
        let echo = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hi"},"parent_tool_use_id":null}"#;
        let events = parse_events(echo);
        assert!(
            matches!(&events[..], [Event::UserEcho { .. }, Event::Checkpoint { id, user: true }] if id == "u1")
        );
        let reply = r#"{"type":"assistant","uuid":"a1","message":{"id":"m","content":[{"type":"text","text":"x"}]},"parent_tool_use_id":null}"#;
        assert_eq!(checkpoints(reply), ["a1"]);
        // A subagent's are in a transcript of their own; streaming and the
        // turn's result aren't kept at all.
        let sub = r#"{"type":"assistant","uuid":"s1","message":{"id":"m","content":[]},"parent_tool_use_id":"t"}"#;
        let stream = r#"{"type":"stream_event","uuid":"e1","event":{"type":"ping"},"parent_tool_use_id":null}"#;
        let result = r#"{"type":"result","uuid":"r1","subtype":"success","is_error":false}"#;
        for line in [sub, stream, result] {
            assert!(checkpoints(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn parses_initialize() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"initialize_1","response":{"models":[{"value":"opus","displayName":"Opus","description":"d","supportedEffortLevels":["low","high"]},{"value":"haiku","supportsEffort":false,"supportedEffortLevels":["low"]}],"commands":[{"name":"compact","description":"c","argumentHint":"x"},{"name":"__hidden"}],"claude_code_version":"2.1"}}}"#;
        let Some(Event::Initialized { models, commands, version }) = parse_line(line) else {
            panic!()
        };
        assert_eq!(models[0].effort_levels, ["low", "high"]);
        assert_eq!(models[1].display_name, "haiku");
        assert!(models[1].effort_levels.is_empty());
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].argument_hint, "x");
        assert_eq!(version.as_deref(), Some("2.1"));
    }

    #[test]
    fn parses_permission_request() {
        let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"description":"List","permission_suggestions":[{"type":"addRules"}],"tool_use_id":"t1"}}"#;
        let Some(Event::PermissionRequest(req)) = parse_line(line) else {
            panic!("expected permission request")
        };
        assert_eq!(req.request_id, "r1");
        assert_eq!(req.tool_name, "Bash");
        assert_eq!(req.tool_use_id.as_deref(), Some("t1"));
        assert_eq!(req.suggestions.len(), 1);
    }

    #[test]
    fn parses_stream_events() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"hi"}},"parent_tool_use_id":null}"#;
        assert_eq!(
            parse_line(line),
            Some(Event::BlockDelta { index: 2, delta: Delta::Text("hi".into()) })
        );
        let sub = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}},"parent_tool_use_id":"toolu_1"}"#;
        assert_eq!(parse_line(sub), None, "subagent streams are skipped");
        let tool = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t","name":"Read"}}}"#;
        assert_eq!(
            parse_line(tool),
            Some(Event::BlockStart {
                index: 1,
                kind: BlockKind::ToolUse { id: "t".into(), name: "Read".into() }
            })
        );
    }

    #[test]
    fn peer_messages_are_not_echoes() {
        let line = r#"{"type":"user","message":{"role":"user","content":"Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/cc-socks/6485.sock\" from-name=\"proj-67\" from-mode=\"prompting\">\nping\n</cross-session-message>\n\nThis came from another Claude session."},"parent_tool_use_id":null,"isReplay":true,"isSynthetic":true,"origin":{"kind":"peer","from":"uds:/tmp/cc-socks/6485.sock","verifiedPeerPid":6485,"name":"proj-67","body":"ping","verifiedLocal":true}}"#;
        let expected = PeerMessage {
            pid: Some(6485),
            from: "uds:/tmp/cc-socks/6485.sock".into(),
            name: Some("proj-67".into()),
            body: "ping".into(),
            handback: None,
        };
        assert_eq!(parse_line(line), Some(Event::PeerMessage(expected.clone())));
        // Without `body` in the origin, it's cut out of the envelope.
        assert_eq!(
            parse_line(&line.replace(r#","body":"ping""#, "")),
            Some(Event::PeerMessage(expected))
        );
    }

    #[test]
    fn echoes_and_tool_results() {
        let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"parent_tool_use_id":null}"#;
        assert_eq!(parse_line(echo), Some(Event::UserEcho { text: "hi".into() }));
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"is_error":true}]}}"#;
        let Some(Event::ToolResults { results, .. }) = parse_line(line) else {
            panic!("expected tool results")
        };
        assert_eq!(results[0].content, "a\nb");
        assert!(results[0].is_error);
    }

    #[test]
    fn reads_control_errors() {
        let error = |id: &str| {
            parse_line(&format!(
                r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{id}","error":"nope"}}}}"#
            ))
        };
        assert_eq!(error("get_context_usage_4"), Some(Event::ContextUsageUnsupported));
        assert_eq!(
            error("set_model_2"),
            Some(Event::CommandFailed { command: "set_model_2".into(), error: "nope".into() })
        );
    }

    #[test]
    fn parses_context_usage() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"get_context_usage_3","response":{"categories":[{"id":"system_prompt","name":"System prompt","tokens":2522,"kind":"used"},{"id":"system_tools_deferred","name":"System tools (deferred)","tokens":19750,"isDeferred":true,"kind":"deferred"},{"id":"free_space","name":"Free space","tokens":945329,"kind":"free"}],"totalTokens":2532,"maxTokens":1000000,"autoCompactThreshold":967000,"isAutoCompactEnabled":true,"messageBreakdown":{"toolCallTokens":4,"toolResultTokens":0}}}}"#;
        let Some(Event::ContextUsage(usage)) = parse_line(line) else {
            panic!("expected context usage")
        };
        assert_eq!(
            (usage.total_tokens, usage.max_tokens, usage.auto_compact_at),
            (2532, 1_000_000, Some(967_000))
        );
        assert_eq!(usage.categories.len(), 2, "deferred tools are dropped");
        assert_eq!(usage.message_parts, vec![("Tool calls".to_owned(), 4)]);
    }

    #[test]
    fn parses_results_compaction_and_cache() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1200,"total_cost_usd":0.01,"usage":{"output_tokens":9}}"#;
        let Some(Event::Result(r)) = parse_line(line) else { panic!("expected result") };
        assert_eq!((r.duration_ms, r.output_tokens, r.cost_usd), (Some(1200), Some(9), Some(0.01)));
        let compact = r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":22819,"post_tokens":6164}}"#;
        assert_eq!(
            parse_line(compact),
            Some(Event::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(22819),
                post_tokens: Some(6164)
            })
        );
        let assistant = r#"{"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"x"}],"usage":{"cache_creation_input_tokens":10,"cache_read_input_tokens":3}}}"#;
        let Some(Event::Assistant { cache: Some(cache), blocks, .. }) = parse_line(assistant)
        else {
            panic!()
        };
        assert_eq!(cache, CacheUsage { read: 3, written_5m: 10, written_1h: 0 });
        assert_eq!(blocks, [ContentBlock::Text { text: "x".into() }]);
    }

    /// Lines as Claude Code 2.x writes them (`--include-partial-messages`).
    #[test]
    fn parses_token_usage() {
        let tokens = |input, output, cache_read, written_5m, written_1h| TokenCounts {
            input,
            output,
            cache_read,
            written_5m,
            written_1h,
        };
        let usage = |id: &str, model: Option<&str>, tokens, writes_unsplit| {
            Event::Usage(RequestUsage {
                message_id: id.into(),
                parent_tool_use_id: None,
                model: model.map(Into::into),
                tokens,
                writes_unsplit,
            })
        };
        // The stream's start: its event, then the request's usage so far
        // (a reply interrupted before its first block still counts).
        let start = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"id":"m1","model":"claude-haiku-5-5","content":[],"usage":{"input_tokens":2,"cache_creation_input_tokens":494,"cache_read_input_tokens":23053,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":494},"output_tokens":7}}}}"#;
        let events = parse_events(start);
        assert!(matches!(&events[0], Event::MessageStart { message_id } if message_id == "m1"));
        assert_eq!(
            events[1],
            usage("m1", Some("claude-haiku-5-5"), tokens(2, 7, 23053, 0, 494), false)
        );
        // An assistant line: its event, then the request's usage.
        let assistant = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","model":"claude-haiku-5-5","content":[{"type":"text","text":"x"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":494,"cache_read_input_tokens":23053,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":494},"output_tokens":7}}}"#;
        let events = parse_events(assistant);
        assert!(matches!(&events[0], Event::Assistant { message_id, .. } if message_id == "m1"));
        assert_eq!(
            events[1],
            usage("m1", Some("claude-haiku-5-5"), tokens(2, 7, 23053, 0, 494), false)
        );
        // A subagent's, with its tool call; no split by lifetime (an older
        // CLI): all 5-minute, a guess.
        let sub = r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"id":"s1","model":"claude-haiku-5-5","content":[{"type":"text","text":"pong"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":11917,"cache_read_input_tokens":0,"output_tokens":1}}}"#;
        let events = parse_events(sub);
        let Event::Usage(sub) = &events[1] else { panic!("{events:?}") };
        assert_eq!(sub.parent_tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!((sub.tokens, sub.writes_unsplit), (tokens(2, 1, 0, 11917, 0), true));
        // Claude Code's own messages (an API error) aren't requests.
        let synthetic = r#"{"type":"assistant","message":{"id":"x","model":"<synthetic>","content":[{"type":"text","text":"API Error"}],"usage":{"input_tokens":0,"output_tokens":0}}}"#;
        assert!(matches!(&parse_events(synthetic)[..], [Event::Assistant { .. }]));
        let bare = r#"{"type":"assistant","message":{"id":"m","content":[]}}"#;
        assert_eq!(parse_events(bare).len(), 1, "no usage, no usage event");
        // The end of the main agent's stream: the final output, for the
        // message streaming now; the split is per iteration.
        let delta = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":2,"cache_creation_input_tokens":494,"cache_read_input_tokens":23053,"output_tokens":146,"iterations":[{"input_tokens":2,"output_tokens":146,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":494},"type":"message"}]}}}"#;
        assert_eq!(parse_events(delta), [usage("", None, tokens(2, 146, 23053, 0, 494), false)]);
        // A thin one: only the output, or a total written without a split.
        let thin = r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":146,"cache_creation_input_tokens":494}}}"#;
        assert_eq!(parse_events(thin), [usage("", None, tokens(0, 146, 0, 494, 0), true)]);
        // Iterations without their split: a guess too.
        let partial = r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"cache_creation_input_tokens":494,"iterations":[{"type":"message","input_tokens":2}]}}}"#;
        assert_eq!(parse_events(partial), [usage("", None, tokens(0, 0, 0, 494, 0), true)]);
        // A stream starting with no figures: nothing to record.
        let empty = r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m","usage":{"input_tokens":0,"output_tokens":0}}}}"#;
        assert_eq!(parse_events(empty).len(), 1);
        // Without usage, nothing; a subagent's stream isn't read.
        assert!(
            parse_events(r#"{"type":"stream_event","event":{"type":"message_delta"}}"#).is_empty()
        );
        assert!(
            parse_events(
                &delta.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"t""#)
            )
            .is_empty()
        );
        // The result: the turn's usage per model first, then the result.
        let result = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.005,"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"costUSD":0.005}},"model_usage_since_last_result":{"claude-haiku-5-5":{"inputTokens":4,"outputTokens":25,"cacheReadInputTokens":23606,"cacheCreationInputTokens":515,"costUSD":0.00035196,"cacheCreationEphemeral5mInputTokens":0,"cacheCreationEphemeral1hInputTokens":515}}}"#;
        let events = parse_events(result);
        assert_eq!(
            events[0],
            Event::TurnUsage {
                models: vec![ModelUsage {
                    model: "claude-haiku-5-5".into(),
                    tokens: tokens(4, 25, 23606, 0, 515),
                    cost_usd: Some(0.00035196),
                }]
            }
        );
        assert!(matches!(events[1], Event::Result(_)));
        // An older CLI's result: no turn usage (none made up).
        let old = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01}"#;
        assert!(matches!(&parse_events(old)[..], [Event::Result(_)]));
        assert!(parse_events("not json").is_empty());
        // Huge counts don't overflow.
        let huge = format!(
            r#"{{"cache_creation_input_tokens":1,"iterations":[{{"cache_creation":{{"ephemeral_5m_input_tokens":{m}}}}},{{"cache_creation":{{"ephemeral_5m_input_tokens":{m}}}}}]}}"#,
            m = u64::MAX
        );
        let _ = parse_tokens(&Value::parse(&huge).unwrap());
    }

    #[test]
    fn parses_task_messages() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"toolu_1","description":"Sleep","is_backgrounded":true,"task_type":"local_bash"}"#;
        assert_eq!(
            parse_line(started),
            Some(Event::Task(TaskEvent::Started {
                id: "b1".into(),
                tool_use_id: Some("toolu_1".into()),
                description: "Sleep".into(),
                kind: "local_bash".into(),
                background: true,
            }))
        );
        let updated =
            r#"{"type":"system","subtype":"task_updated","task_id":"b1","patch":{"end_time":1}}"#;
        assert_eq!(parse_line(updated), None, "a patch without a status isn't news");
    }

    #[test]
    fn writes_messages_the_cli_reads() {
        let allow = permission_allow("r", Value::parse("{}").unwrap(), Some(&[Value::Bool(true)]));
        assert_eq!(
            allow.to_string(),
            r#"{"response":{"request_id":"r","response":{"behavior":"allow","updatedInput":{},"updatedPermissions":[true]},"subtype":"success"},"type":"control_response"}"#
        );
        let user = user_message(vec![Value::String("x".into())]);
        assert_eq!(
            user.get("message").and_then(|m| m.get("role")).and_then(Value::as_str),
            Some("user")
        );
    }

    #[test]
    fn synthetic_user_replays_do_not_emit_user_echo() {
        // Synthetic string content is dropped.
        let syn_str = r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":"<task-notification>done</task-notification>"}}"#;
        assert_eq!(parse_line(syn_str), None);

        // Synthetic text-block array is dropped.
        let syn_blocks = r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":[{"type":"text","text":"hook context"}]}}"#;
        assert_eq!(parse_line(syn_blocks), None);

        // Synthetic message with tool_result still parses the tool result.
        let syn_tool = r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#;
        assert_eq!(
            parse_line(syn_tool),
            Some(Event::ToolResults {
                parent_tool_use_id: None,
                results: vec![ToolResult {
                    tool_use_id: "toolu_1".into(),
                    content: "ok".into(),
                    is_error: false,
                }],
            })
        );

        // Real (non-synthetic) user echo still emits UserEcho.
        let real_str = r#"{"type":"user","message":{"role":"user","content":"hello"}}"#;
        assert_eq!(parse_line(real_str), Some(Event::UserEcho { text: "hello".into() }));

        let real_false = r#"{"type":"user","isSynthetic":false,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#;
        assert_eq!(parse_line(real_false), Some(Event::UserEcho { text: "hi".into() }));
    }
}
