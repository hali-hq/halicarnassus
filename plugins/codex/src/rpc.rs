//! What `codex app-server` says, as agent events, and what we say to it.
//!
//! The app-server speaks JSON-RPC over stdio, one message per line, without
//! the `"jsonrpc"` member. Its notifications describe a thread as *items*
//! (an agent message, a command it ran, a file change, …) that start, stream
//! and complete; we turn them into the app's events, naming tools as the app
//! knows them (`Bash`, `Edit`, `WebSearch`, `mcp__<server>__<tool>`).

use std::collections::BTreeMap;

use hal_sdk::{
    PermissionMode,
    agent::{
        BlockKind, ContentBlock, ContextCategory, ContextKind, ContextUsage, Delta, Event, Model,
        PermissionRequest, ToolResult, TurnResult,
    },
    json::Value,
};

pub fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn u64_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).filter(|n| *n >= 0.).map(|n| n as u64)
}

/// A JSON-RPC id as a map key: a number's digits, else its JSON.
pub fn id_key(id: &Value) -> String {
    match id.as_f64() {
        Some(n) if n >= 0. && n.fract() == 0. && n < 9e15 => format!("{n:.0}"),
        _ => id.to_string(),
    }
}

/// An object from `(key, value)` pairs.
pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub fn string(s: &str) -> Value {
    Value::String(s.to_owned())
}

pub fn request(id: u64, method: &str, params: Value) -> Value {
    object([("id", Value::Number(id as f64)), ("method", string(method)), ("params", params)])
}

pub fn notification(method: &str) -> Value {
    object([("method", string(method))])
}

pub fn response(id: Value, result: Value) -> Value {
    object([("id", id), ("result", result)])
}

pub fn error_response(id: Value, message: &str) -> Value {
    object([
        ("id", id),
        ("error", object([("code", Value::Number(-32601.)), ("message", string(message))])),
    ])
}

/// The approval policy and sandbox for a permission mode.
pub fn policy(mode: PermissionMode) -> (&'static str, &'static str) {
    match mode {
        // Codex asks before anything it doesn't trust.
        PermissionMode::Ask => ("untrusted", "workspace-write"),
        PermissionMode::Auto | PermissionMode::AcceptEdits => ("on-request", "workspace-write"),
        PermissionMode::Plan => ("on-request", "read-only"),
        PermissionMode::FullAccess => ("never", "danger-full-access"),
    }
}

/// Where Codex routes approval requests for a permission mode: its built-in
/// safety reviewer in Auto mode (`auto_review`), else the user.
pub fn approvals_reviewer(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto_review",
        PermissionMode::Ask
        | PermissionMode::AcceptEdits
        | PermissionMode::Plan
        | PermissionMode::FullAccess => "user",
    }
}

/// A turn's sandbox (`turn/start` takes a policy, not a mode).
/// `dirs`: more folders it may write in, beside its own (workspace-write only).
pub fn sandbox_policy(mode: PermissionMode, dirs: &[String]) -> Value {
    match policy(mode).1 {
        "danger-full-access" => object([("type", string("dangerFullAccess"))]),
        "read-only" => {
            object([("type", string("readOnly")), ("networkAccess", Value::Bool(false))])
        }
        _ => object([
            ("type", string("workspaceWrite")),
            ("writableRoots", Value::Array(dirs.iter().map(|d| string(d)).collect())),
            ("networkAccess", Value::Bool(false)),
            ("excludeTmpdirEnvVar", Value::Bool(false)),
            ("excludeSlashTmp", Value::Bool(false)),
        ]),
    }
}

/// The app's content blocks (Anthropic's format) as Codex input.
pub fn input(content: &[Value]) -> Value {
    Value::Array(
        content
            .iter()
            .filter_map(|block| match block.get("type")?.as_str()? {
                "text" => Some(object([
                    ("type", string("text")),
                    ("text", block.get("text")?.clone()),
                    ("text_elements", Value::Array(Vec::new())),
                ])),
                "image" => {
                    let source = block.get("source")?;
                    let media = source.get("media_type")?.as_str()?;
                    let data = source.get("data")?.as_str()?;
                    Some(object([
                        ("type", string("image")),
                        ("url", string(&format!("data:{media};base64,{data}"))),
                    ]))
                }
                _ => None,
            })
            .collect(),
    )
}

/// `model/list`'s answer as the models we offer.
pub fn models(result: &Value) -> Vec<Model> {
    let Some(data) = result.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    data.iter()
        .filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true))
        .filter_map(|m| {
            Some(Model {
                value: str_field(m, "model").or_else(|| str_field(m, "id"))?,
                display_name: str_field(m, "displayName").or_else(|| str_field(m, "model"))?,
                description: str_field(m, "description").unwrap_or_default(),
                effort_levels: m
                    .get("supportedReasoningEfforts")
                    .and_then(Value::as_array)
                    .map(|efforts| {
                        efforts.iter().filter_map(|e| str_field(e, "reasoningEffort")).collect()
                    })
                    .unwrap_or_default(),
                group: None,
            })
        })
        .collect()
}

/// A tool call as the app shows it: (name, input).
pub fn tool(item: &Value) -> Option<(String, Value)> {
    Some(match item.get("type")?.as_str()? {
        "commandExecution" => {
            let actions = item.get("commandActions").and_then(Value::as_array);
            if let Some([action]) = actions.map(Vec::as_slice) {
                let native = match action.get("type").and_then(Value::as_str) {
                    Some("read") => str_field(action, "path")
                        .map(|p| ("Read", object([("file_path", string(&p))]))),
                    Some("listFiles") => Some((
                        "LS",
                        object([(
                            "path",
                            string(&str_field(action, "path").unwrap_or_else(|| ".".into())),
                        )]),
                    )),
                    Some("search") => str_field(action, "query").map(|q| {
                        (
                            "Grep",
                            object([
                                ("pattern", string(&q)),
                                ("path", string(&str_field(action, "path").unwrap_or_default())),
                            ]),
                        )
                    }),
                    _ => None,
                };
                if let Some((name, input)) = native {
                    return Some((name.into(), input));
                }
            }
            ("Bash".into(), object([("command", string(&shell_command(item)?))]))
        }
        "fileChange" => {
            let changes =
                item.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
            let path = |c: &Value| str_field(c, "path");
            let file = changes.first().and_then(path).unwrap_or_default();
            let diff: Vec<String> = changes.iter().filter_map(|c| str_field(c, "diff")).collect();
            let files: Vec<Value> =
                changes.iter().filter_map(|c| path(c).map(Value::String)).collect();
            (
                "Edit".to_owned(),
                object([
                    ("file_path", string(&file)),
                    ("files", Value::Array(files)),
                    ("diff", string(&diff.join("\n"))),
                ]),
            )
        }
        "sleep" => {
            let duration = u64_field(item, "durationMs")?;
            ("Sleep".into(), object([("duration", string(&format!("{duration} ms")))]))
        }
        "dynamicToolCall" => {
            let tool = str_field(item, "tool")?;
            let name = str_field(item, "namespace")
                .map_or_else(|| tool.clone(), |ns| format!("{ns}.{tool}"));
            (name, item.get("arguments").cloned().unwrap_or(Value::Null))
        }
        "mcpToolCall" => (
            format!("mcp__{}__{}", str_field(item, "server")?, str_field(item, "tool")?),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "webSearch" => (
            "WebSearch".to_owned(),
            object([("query", string(&str_field(item, "query").unwrap_or_default()))]),
        ),
        _ => return None,
    })
}

/// How a finished tool call came out.
pub(crate) fn tool_result(item: &Value) -> Option<ToolResult> {
    let id = str_field(item, "id")?;
    let status = str_field(item, "status").unwrap_or_default();
    let failed = matches!(status.as_str(), "failed" | "declined");
    let (content, is_error) = match item.get("type")?.as_str()? {
        "commandExecution" => {
            let code = item.get("exitCode").and_then(Value::as_f64);
            let output = str_field(item, "aggregatedOutput").unwrap_or_default();
            let output = match code {
                _ if output.is_empty() && status == "declined" => {
                    "The user denied this action.".to_owned()
                }
                Some(code) if code != 0. && output.is_empty() => format!("exit code {code}"),
                _ => output,
            };
            (output, failed || code.is_some_and(|c| c != 0.))
        }
        "dynamicToolCall" => {
            let content = item
                .get("contentItems")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|part| str_field(part, "text"))
                .collect::<Vec<_>>()
                .join("\n");
            (content, failed || item.get("success") == Some(&Value::Bool(false)))
        }
        "fileChange" => ((if failed { "Not applied" } else { "Applied" }).to_owned(), failed),
        "mcpToolCall" => {
            let error = item.get("error").and_then(|e| str_field(e, "message"));
            let text = item
                .get("result")
                .and_then(|r| r.get("content"))
                .and_then(Value::as_array)
                .map(|c| {
                    c.iter().filter_map(|b| str_field(b, "text")).collect::<Vec<_>>().join("\n")
                })
                .unwrap_or_default();
            (error.clone().unwrap_or(text), failed || error.is_some())
        }
        "sleep" | "webSearch" => (String::new(), failed),
        _ => return None,
    };
    Some(ToolResult { tool_use_id: id, content, is_error })
}

pub fn reported_mode(settings: &Value, current: Option<PermissionMode>) -> Option<PermissionMode> {
    if settings.get("collaborationMode").and_then(|v| v.get("mode")).and_then(Value::as_str)
        == Some("plan")
    {
        return Some(PermissionMode::Plan);
    }
    let sandbox = settings.get("sandboxPolicy")?.get("type")?.as_str()?;
    let policy = settings.get("approvalPolicy")?.as_str()?;
    match (sandbox, policy) {
        ("readOnly", _) => Some(PermissionMode::Plan),
        ("dangerFullAccess", "never") => Some(PermissionMode::FullAccess),
        ("workspaceWrite", "untrusted") => Some(PermissionMode::Ask),
        ("workspaceWrite", "on-request") => {
            match settings.get("approvalsReviewer").and_then(Value::as_str) {
                Some("auto_review") => Some(PermissionMode::Auto),
                Some("user") => Some(PermissionMode::AcceptEdits),
                _ => current,
            }
        }
        _ => None,
    }
}

pub fn plan(id: &str, params: &Value) -> Vec<Event> {
    let Some(steps) = params.get("plan").and_then(Value::as_array) else { return Vec::new() };
    let todos = steps
        .iter()
        .filter_map(|s| {
            let step = str_field(s, "step")?;
            let status = match s.get("status")?.as_str()? {
                "inProgress" => "in_progress",
                "completed" => "completed",
                _ => "pending",
            };
            Some(object([
                ("content", string(&step)),
                ("activeForm", string(&step)),
                ("status", string(status)),
            ]))
        })
        .collect();
    vec![
        Event::Assistant {
            message_id: id.into(),
            parent_tool_use_id: None,
            cache: None,
            blocks: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "TodoWrite".into(),
                input: object([("todos", Value::Array(todos))]),
            }],
        },
        Event::ToolResults {
            parent_tool_use_id: None,
            results: vec![ToolResult {
                tool_use_id: id.into(),
                content: "Updated the plan.".into(),
                is_error: false,
            }],
        },
    ]
}

fn shell_command(item: &Value) -> Option<String> {
    if let Some([action]) = item.get("commandActions").and_then(Value::as_array).map(Vec::as_slice)
        && let Some(command) = str_field(action, "command")
    {
        return Some(command);
    }
    str_field(item, "command")
}

pub fn question(id: &str, params: &Value) -> Option<(PermissionRequest, Event)> {
    let item = str_field(params, "itemId")?;
    let questions = params.get("questions")?.as_array()?;
    // Answers are stored in the transcript and keyed by question text.
    let mut seen = std::collections::BTreeSet::new();
    let mut form = Vec::new();
    for q in questions {
        let text = q.get("question")?.as_str()?;
        if q.get("isSecret") == Some(&Value::Bool(true)) || !seen.insert(text) {
            return None;
        }
        q.get("id")?.as_str()?;
        form.push(object([
            ("question", string(text)),
            ("header", string(&str_field(q, "header").unwrap_or_default())),
            ("multiSelect", Value::Bool(false)),
            (
                "options",
                Value::Array(
                    q.get("options").and_then(Value::as_array).cloned().unwrap_or_default(),
                ),
            ),
        ]));
    }
    if form.is_empty() {
        return None;
    }
    let input = object([("questions", Value::Array(form))]);
    let name = "AskUserQuestion".to_owned();
    let row = Event::Assistant {
        message_id: item.clone(),
        parent_tool_use_id: None,
        blocks: vec![ContentBlock::ToolUse {
            id: item.clone(),
            name: name.clone(),
            input: input.clone(),
        }],
        cache: None,
    };
    Some((
        PermissionRequest {
            request_id: id.into(),
            tool_name: name,
            input,
            description: None,
            tool_use_id: Some(item),
            suggestions: Vec::new(),
        },
        row,
    ))
}

pub fn question_answer(params: &Value, input: Option<&Value>) -> Value {
    let answers = input.and_then(|v| v.get("answers"));
    let mut mapped = BTreeMap::new();
    for question in params.get("questions").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = str_field(question, "id")
            && let Some(answer) = question
                .get("question")
                .and_then(Value::as_str)
                .and_then(|q| answers?.get(q))
                .and_then(Value::as_str)
        {
            mapped.insert(id, object([("answers", Value::Array(vec![string(answer)]))]));
        }
    }
    object([("answers", Value::Object(mapped))])
}

/// A notification about the session's thread, as events.
pub fn events(method: &str, params: &Value) -> Vec<Event> {
    let item = params.get("item");
    let item_type = item.and_then(|i| i.get("type")).and_then(Value::as_str).unwrap_or_default();
    let item_id = item.and_then(|i| str_field(i, "id")).unwrap_or_default();
    match method {
        "item/started" => match item_type {
            "agentMessage" | "plan" | "reasoning" => {
                let kind =
                    if item_type == "reasoning" { BlockKind::Thinking } else { BlockKind::Text };
                vec![
                    Event::MessageStart { message_id: item_id },
                    Event::BlockStart { index: 0, kind },
                ]
            }
            _ => match item.and_then(tool) {
                Some((name, input)) => vec![Event::Assistant {
                    message_id: item_id.clone(),
                    parent_tool_use_id: None,
                    blocks: vec![ContentBlock::ToolUse { id: item_id, name, input }],
                    cache: None,
                }],
                None => Vec::new(),
            },
        },
        "item/agentMessage/delta" | "item/plan/delta" => delta(params, Delta::Text),
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            delta(params, Delta::Thinking)
        }
        // A new summary part: keep it apart from the one before, as
        // `item/completed` does.
        "item/reasoning/summaryPartAdded"
            if params.get("summaryIndex").and_then(Value::as_f64).is_some_and(|i| i > 0.0) =>
        {
            vec![Event::BlockDelta { index: 0, delta: Delta::Thinking("\n\n".into()) }]
        }
        "item/completed" => {
            let Some(item) = item else { return Vec::new() };
            let block = match item_type {
                "agentMessage" | "plan" => {
                    Some(ContentBlock::Text { text: str_field(item, "text").unwrap_or_default() })
                }
                "reasoning" => {
                    let parts = |key| -> Vec<String> {
                        item.get(key)
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter().filter_map(Value::as_str).map(str::to_owned).collect()
                            })
                            .unwrap_or_default()
                    };
                    let summary = parts("summary");
                    let text = if summary.is_empty() { parts("content") } else { summary };
                    Some(ContentBlock::Thinking { text: text.join("\n\n") })
                }
                _ => None,
            };
            match block {
                Some(block) => vec![
                    Event::BlockStop { index: 0 },
                    Event::Assistant {
                        message_id: item_id,
                        parent_tool_use_id: None,
                        blocks: vec![block],
                        cache: None,
                    },
                ],
                None => tool_result(item)
                    .map(|result| {
                        vec![Event::ToolResults { parent_tool_use_id: None, results: vec![result] }]
                    })
                    .unwrap_or_default(),
            }
        }
        "turn/completed" => {
            let Some(turn) = params.get("turn") else {
                return Vec::new();
            };
            let status = str_field(turn, "status").unwrap_or_default();
            vec![Event::Result(TurnResult {
                is_error: status != "completed",
                subtype: match status.as_str() {
                    "completed" => "success",
                    "interrupted" => "error_during_execution",
                    _ => "error",
                }
                .to_owned(),
                result: turn.get("error").and_then(|e| str_field(e, "message")),
                cost_usd: None,
                duration_ms: u64_field(turn, "durationMs"),
                output_tokens: None,
            })]
        }
        "thread/compacted" => {
            vec![Event::Compacted { trigger: None, pre_tokens: None, post_tokens: None }]
        }
        "thread/tokenUsage/updated" => {
            context_usage(params).map(Event::ContextUsage).into_iter().collect()
        }
        "error" => params
            .get("error")
            .and_then(|e| str_field(e, "message"))
            .map(|line| Event::Stderr { line })
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn delta(params: &Value, make: fn(String) -> Delta) -> Vec<Event> {
    str_field(params, "delta")
        .map(|d| Event::BlockDelta { index: 0, delta: make(d) })
        .into_iter()
        .collect()
}

pub fn final_answer(item: &Value) -> Option<&str> {
    (item.get("type")?.as_str()? == "agentMessage"
        && item.get("phase")?.as_str()? == "final_answer")
        .then(|| item.get("text")?.as_str())
        .flatten()
}

/// Thread totals identify repeat deliveries; last contains this single request.
pub fn request_usage(
    params: &Value,
    model: Option<String>,
    child: Option<&str>,
) -> Option<(Event, u64)> {
    let usage = params.get("tokenUsage")?;
    let total = u64_field(usage.get("total")?, "totalTokens")?;
    let last = usage.get("last")?;
    let read = u64_field(last, "cachedInputTokens")?;
    let input = u64_field(last, "inputTokens")?.saturating_sub(read);
    let thread = params.get("threadId")?.as_str()?;
    let turn = params.get("turnId")?.as_str()?;
    Some((
        Event::Usage(hal_sdk::agent::RequestUsage {
            message_id: format!("codex:{thread}:{turn}:{total}"),
            parent_tool_use_id: child.map(|id| format!("codex-agent-{id}")),
            model,
            tokens: hal_sdk::agent::TokenCounts {
                input,
                cache_read: read,
                output: u64_field(last, "outputTokens")?,
                ..Default::default()
            },
            writes_unsplit: false,
        }),
        total,
    ))
}

/// How full the context window is, from `thread/tokenUsage/updated`: the
/// last request's tokens are what the conversation takes up now.
pub fn context_usage(params: &Value) -> Option<ContextUsage> {
    let usage = params.get("tokenUsage")?;
    let window = u64_field(usage, "modelContextWindow")?;
    let used = u64_field(usage.get("last")?, "totalTokens")?.min(window);
    let slice = |id: &str, name: &str, tokens, kind| ContextCategory {
        id: id.into(),
        name: name.into(),
        tokens,
        kind,
    };
    Some(ContextUsage {
        categories: vec![
            slice("messages", "Conversation", used, ContextKind::Used),
            slice("free_space", "Free space", window - used, ContextKind::Free),
        ],
        message_parts: Vec::new(),
        total_tokens: used,
        max_tokens: window,
        auto_compact_at: None,
    })
}

/// An approval the server asks for, as a permission request (`id` is ours
/// for it). `tools` has the inputs of the tool calls seen so far, by item.
pub fn permission_request(
    id: &str,
    method: &str,
    params: &Value,
    tools: &BTreeMap<String, (String, Value)>,
) -> Option<PermissionRequest> {
    let item = str_field(params, "itemId")?;
    let (tool_name, input) = match method {
        "item/commandExecution/requestApproval" => {
            let command = shell_command(params)?;
            ("Bash".to_owned(), object([("command", string(&command))]))
        }
        "item/fileChange/requestApproval" => tools.get(&item).cloned().unwrap_or_else(|| {
            (
                "Edit".to_owned(),
                object([(
                    "file_path",
                    string(&str_field(params, "grantRoot").unwrap_or_default()),
                )]),
            )
        }),
        _ => return None,
    };
    // "Always allow": the amendment Codex proposes (this command from now
    // on), or approval for the rest of the session.
    let decisions = params.get("availableDecisions").and_then(Value::as_array);
    let always = decisions.and_then(|d| {
        d.iter().find(|d| d.get("acceptWithExecpolicyAmendment").is_some()).cloned().or_else(|| {
            d.iter()
                .any(|d| d.as_str() == Some("acceptForSession"))
                .then(|| string("acceptForSession"))
        })
    });
    let always = always.or_else(|| {
        (method == "item/fileChange/requestApproval").then(|| string("acceptForSession"))
    });
    Some(PermissionRequest {
        request_id: id.to_owned(),
        tool_name,
        input,
        description: str_field(params, "reason"),
        tool_use_id: Some(item),
        suggestions: always.into_iter().collect(),
    })
}

/// An MCP server asking the user (`mcpServer/elicitation/request`): Codex
/// asks this way before an MCP tool call. It names only the server, so it's
/// tied to the latest tool call, when that's one of the server's.
pub fn elicitation_request(
    id: &str,
    params: &Value,
    last: Option<(&String, &(String, Value))>,
) -> Option<PermissionRequest> {
    let server = str_field(params, "serverName")?;
    let prefix = format!("mcp__{server}__");
    let (tool_use_id, (tool_name, input)) = match last {
        Some((item, (name, input))) if name.starts_with(&prefix) => {
            (Some(item.clone()), (name.clone(), input.clone()))
        }
        _ => (None, (format!("{prefix}tool"), Value::Null)),
    };
    Some(PermissionRequest {
        request_id: id.to_owned(),
        tool_name,
        input,
        description: str_field(params, "message"),
        tool_use_id,
        suggestions: Vec::new(),
    })
}

/// The answer to an elicitation: go ahead (with nothing filled in), or not.
pub fn elicitation_answer(accept: bool) -> Value {
    let content = if accept { Value::Object(BTreeMap::new()) } else { Value::Null };
    object([
        ("action", string(if accept { "accept" } else { "decline" })),
        ("content", content),
        ("_meta", Value::Null),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn questions_map_free_text_and_options_back_to_ids() {
        let params = parse(
            r#"{"itemId":"i","questions":[{"id":"one","question":"Which?","header":"Pick","options":[{"label":"Blue","description":"Sky"}]},{"id":"two","question":"Why?","options":null}]}"#,
        );
        let (request, _) = question("a1", &params).unwrap();
        assert_eq!(request.tool_name, "AskUserQuestion");
        let input = parse(r#"{"answers":{"Why?":"I like it","Which?":"Blue"}}"#);
        assert_eq!(
            question_answer(&params, Some(&input)),
            parse(r#"{"answers":{"one":{"answers":["Blue"]},"two":{"answers":["I like it"]}}}"#)
        );
        assert_eq!(question_answer(&params, None), parse(r#"{"answers":{}}"#));
        assert!(question("a2",&parse(r#"{"itemId":"i","questions":[{"id":"one","question":"Token?","isSecret":true}]}"#)).is_none());
    }

    #[test]
    fn compound_commands_keep_the_full_shell_operation() {
        let entry = parse(
            r#"{"type":"commandExecution","command":"cat f && ls","commandActions":[{"type":"read","path":"f","command":"cat f"},{"type":"listFiles","command":"ls"}]}"#,
        );
        assert_eq!(
            tool(&entry),
            Some(("Bash".into(), object([("command", string("cat f && ls"))])))
        );
        for (action, name, key, value) in [
            (r#"{"type":"read","path":"f"}"#, "Read", "file_path", "f"),
            (r#"{"type":"search","query":"term"}"#, "Grep", "pattern", "term"),
            (r#"{"type":"listFiles","path":"src"}"#, "LS", "path", "src"),
        ] {
            let entry = object([
                ("type", string("commandExecution")),
                ("commandActions", Value::Array(vec![parse(action)])),
            ]);
            let (tool, input) = tool(&entry).unwrap();
            assert_eq!(tool, name);
            assert_eq!(str_field(&input, key).as_deref(), Some(value));
        }
    }

    #[test]
    fn plan_updates_end_the_native_checklist_row() {
        let events = plan("p", &parse(r#"{"plan":[{"step":"Read","status":"inProgress"}]}"#));
        assert!(
            matches!(events.as_slice(),[Event::Assistant{blocks,..},Event::ToolResults{results,..}] if matches!(&blocks[0],ContentBlock::ToolUse{name,input,..} if name=="TodoWrite" && input.get("todos").unwrap().as_array().unwrap()[0].get("status")==Some(&string("in_progress"))) && results[0].tool_use_id=="p")
        );
    }

    /// As Codex 0.171 wrote them for `echo hi > x.txt`.
    #[test]
    fn a_command_and_its_approval() {
        let started = parse(
            r#"{"item":{"type":"commandExecution","id":"exec-1","command":"/bin/zsh -lc 'echo hi > x.txt'","cwd":"/p","status":"inProgress","commandActions":[{"type":"unknown","command":"echo hi > x.txt"}],"aggregatedOutput":null,"exitCode":null},"threadId":"t","turnId":"u"}"#,
        );
        let started = events("item/started", &started);
        let Some(Event::Assistant { blocks, .. }) = started.first() else { panic!("{started:?}") };
        let ContentBlock::ToolUse { id, name, input } = &blocks[0] else { panic!() };
        assert_eq!((id.as_str(), name.as_str()), ("exec-1", "Bash"));
        assert_eq!(input.get("command").and_then(Value::as_str), Some("echo hi > x.txt"));

        let approval = parse(
            r#"{"kind":"command","threadId":"t","turnId":"u","itemId":"exec-1","command":"/bin/zsh -lc 'echo hi > x.txt'","commandActions":[{"type":"unknown","command":"echo hi > x.txt"}],"availableDecisions":["accept",{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["echo"]}},"cancel"]}"#,
        );
        let request = permission_request(
            "a0",
            "item/commandExecution/requestApproval",
            &approval,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(request.tool_use_id.as_deref(), Some("exec-1"));
        assert_eq!(request.suggestions.len(), 1, "always allow: the amendment");

        let completed = parse(
            r#"{"item":{"type":"commandExecution","id":"exec-1","status":"completed","aggregatedOutput":null,"exitCode":0},"threadId":"t"}"#,
        );
        assert_eq!(
            events("item/completed", &completed),
            [Event::ToolResults {
                parent_tool_use_id: None,
                results: vec![ToolResult {
                    tool_use_id: "exec-1".into(),
                    content: String::new(),
                    is_error: false
                }],
            }]
        );
    }

    #[test]
    fn a_declined_command_says_so() {
        let declined = parse(
            r#"{"item":{"type":"commandExecution","id":"e","status":"declined","aggregatedOutput":null,"exitCode":null}}"#,
        );
        let [Event::ToolResults { results, .. }] = &events("item/completed", &declined)[..] else {
            panic!()
        };
        assert_eq!(results[0].content, "The user denied this action.");
        assert!(results[0].is_error);
    }

    #[test]
    fn elicitations_belong_to_the_last_tool_call() {
        let params =
            parse(r#"{"threadId":"t","serverName":"hal","mode":"form","message":"Allow hal?"}"#);
        let tool = ("mcp__hal__hal".to_owned(), parse(r#"{"args":["whoami"]}"#));
        let item = "call-1".to_owned();
        let request = elicitation_request("a3", &params, Some((&item, &tool))).unwrap();
        assert_eq!(
            (request.tool_name.as_str(), request.tool_use_id.as_deref()),
            ("mcp__hal__hal", Some("call-1"))
        );
        assert_eq!(
            elicitation_answer(false).get("action").and_then(Value::as_str),
            Some("decline")
        );
    }

    #[test]
    fn messages_stream() {
        let started = parse(r#"{"item":{"type":"agentMessage","id":"m1","text":""}}"#);
        assert_eq!(
            events("item/started", &started),
            [
                Event::MessageStart { message_id: "m1".into() },
                Event::BlockStart { index: 0, kind: BlockKind::Text }
            ]
        );
        let delta = parse(r#"{"itemId":"m1","delta":"do"}"#);
        assert_eq!(
            events("item/agentMessage/delta", &delta),
            [Event::BlockDelta { index: 0, delta: Delta::Text("do".into()) }]
        );
        let done = parse(r#"{"item":{"type":"agentMessage","id":"m1","text":"done"}}"#);
        assert_eq!(
            events("item/completed", &done)[1],
            Event::Assistant {
                message_id: "m1".into(),
                parent_tool_use_id: None,
                blocks: vec![ContentBlock::Text { text: "done".into() }],
                cache: None,
            }
        );
    }

    #[test]
    fn reasoning_summary_parts_stream_apart() {
        let part = |i: u64| {
            events("item/reasoning/summaryPartAdded", &parse(&format!(r#"{{"summaryIndex":{i}}}"#)))
        };
        assert_eq!(part(0), []);
        assert_eq!(
            part(1),
            [Event::BlockDelta { index: 0, delta: Delta::Thinking("\n\n".into()) }]
        );
        let delta = parse(r#"{"itemId":"r1","delta":"Reading"}"#);
        assert_eq!(
            events("item/reasoning/summaryTextDelta", &delta),
            [Event::BlockDelta { index: 0, delta: Delta::Thinking("Reading".into()) }]
        );
    }

    #[test]
    fn turns_end() {
        let done =
            parse(r#"{"turn":{"id":"u","status":"interrupted","error":null,"durationMs":7473}}"#);
        let [Event::Result(result)] = &events("turn/completed", &done)[..] else { panic!() };
        assert_eq!(result.subtype, "error_during_execution");
        assert_eq!(result.duration_ms, Some(7473));
    }

    #[test]
    fn reads_usage_and_models() {
        let usage = parse(
            r#"{"tokenUsage":{"total":{"totalTokens":39658},"last":{"totalTokens":19859},"modelContextWindow":258400}}"#,
        );
        let usage = context_usage(&usage).unwrap();
        assert_eq!((usage.total_tokens, usage.max_tokens), (19859, 258_400));
        let list = parse(
            r#"{"data":[{"id":"a","model":"gpt-6.2-sol","displayName":"GPT-6.2-Sol","description":"Fast","hidden":false,"supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"high"}]},{"id":"h","model":"secret","displayName":"S","hidden":true}]}"#,
        );
        let models = models(&list);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].value, "gpt-6.2-sol");
        assert_eq!(models[0].effort_levels, ["low", "high"]);
    }

    #[test]
    fn converts_input() {
        let content = vec![
            parse(r#"{"type":"text","text":"hi"}"#),
            parse(
                r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAA"}}"#,
            ),
        ];
        let input = input(&content);
        let items = input.as_array().unwrap();
        assert_eq!(items[0].get("text").and_then(Value::as_str), Some("hi"));
        assert_eq!(items[1].get("url").and_then(Value::as_str), Some("data:image/png;base64,AAA"));
    }

    #[test]
    fn permission_modes_map_policy_sandbox_and_reviewer() {
        assert_eq!(policy(PermissionMode::Ask), ("untrusted", "workspace-write"));
        assert_eq!(policy(PermissionMode::Auto), ("on-request", "workspace-write"));
        assert_eq!(policy(PermissionMode::AcceptEdits), ("on-request", "workspace-write"));
        assert_eq!(policy(PermissionMode::Plan), ("on-request", "read-only"));
        assert_eq!(policy(PermissionMode::FullAccess), ("never", "danger-full-access"));

        assert_eq!(approvals_reviewer(PermissionMode::Auto), "auto_review");
        assert_eq!(approvals_reviewer(PermissionMode::Ask), "user");
        assert_eq!(approvals_reviewer(PermissionMode::AcceptEdits), "user");
        assert_eq!(approvals_reviewer(PermissionMode::Plan), "user");
        assert_eq!(approvals_reviewer(PermissionMode::FullAccess), "user");
    }

    #[test]
    fn extra_folders_are_writable_roots_where_the_workspace_is() {
        let dirs = ["/q/one".to_owned()];
        let roots = |mode| sandbox_policy(mode, &dirs).get("writableRoots").cloned();
        assert_eq!(roots(PermissionMode::Auto), Some(Value::Array(vec![string("/q/one")])));
        // Read-only and full access have no roots to add.
        assert_eq!(roots(PermissionMode::Plan), None);
        assert_eq!(roots(PermissionMode::FullAccess), None);
    }
}
