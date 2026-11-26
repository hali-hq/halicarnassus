//! What `agy acp` says, as agent events, and what we say to it.
//!
//! Antigravity speaks the Agent Client Protocol: JSON-RPC 2.0 over stdio,
//! one message per line. A session streams `session/update` notifications
//! (message and thought chunks, tool calls and their updates, a plan, the
//! context window's use) while a `session/prompt` request runs; its answer
//! ends the turn. We turn those into the app's events, naming tools as the
//! app knows them (`Bash`, `Read`, `Edit`, `Write`, `mcp__<server>__<tool>`).
//! The shapes here are as `agy` 1.5.17 wrote them.

use std::collections::BTreeMap;

use hal_sdk::{
    PermissionMode,
    agent::{
        ContentBlock, ContextCategory, ContextKind, ContextUsage, McpServer, Model, ModelUsage,
        PermissionRequest, TokenCounts, ToolResult, TurnResult,
    },
    json::Value,
};

/// Effort levels as Antigravity names them, least first: its model ids end
/// in one (`gemini-3.8-flash-low`), and its `thought_level` option takes them.
const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

pub fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn u64_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).filter(|n| *n >= 0.).map(|n| n as u64)
}

/// A JSON-RPC id as a map key: a number's digits, else the string's text.
pub fn id_key(id: &Value) -> String {
    match (id.as_f64(), id.as_str()) {
        (Some(n), _) if n >= 0. && n.fract() == 0. && n < 9e15 => format!("{n:.0}"),
        (_, Some(s)) => s.to_owned(),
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
    object([
        ("jsonrpc", string("2.0")),
        ("id", Value::Number(id as f64)),
        ("method", string(method)),
        ("params", params),
    ])
}

pub fn notification(method: &str, params: Value) -> Value {
    object([("jsonrpc", string("2.0")), ("method", string(method)), ("params", params)])
}

pub fn response(id: Value, result: Value) -> Value {
    object([("jsonrpc", string("2.0")), ("id", id), ("result", result)])
}

pub fn error_response(id: Value, message: &str) -> Value {
    object([
        ("jsonrpc", string("2.0")),
        ("id", id),
        ("error", object([("code", Value::Number(-32601.)), ("message", string(message))])),
    ])
}

/// `initialize`: we offer the agent no file system or terminal of ours, so
/// it uses its own.
pub fn initialize() -> Value {
    object([("protocolVersion", Value::Number(1.)), ("clientCapabilities", object([]))])
}

/// `authenticate` with the Google login `agy` keeps: without it, a session
/// is refused even when the CLI is logged in.
pub fn authenticate() -> Value {
    object([("methodId", string("oauth-personal"))])
}

/// An MCP server as `session/new` takes it (its environment as a list).
pub fn mcp_server(server: &McpServer) -> Value {
    let env = server
        .env
        .iter()
        .map(|(name, value)| object([("name", string(name)), ("value", string(value))]))
        .collect();
    object([
        ("name", string(&server.name)),
        ("command", string(&server.command)),
        ("args", Value::Array(server.args.iter().map(|a| string(a)).collect())),
        ("env", Value::Array(env)),
    ])
}

/// Antigravity's mode for a permission mode. It has no full access: that's
/// `auto`, with us allowing whatever it still asks about.
pub fn mode_id(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "default",
        PermissionMode::AcceptEdits => "accept-edits",
        PermissionMode::Auto | PermissionMode::FullAccess => "auto",
        PermissionMode::Plan => "plan",
    }
}

/// `session/set_config_option` params: `model`, `thought_level` or `mode`.
pub fn set_option(session: &str, option: &str, value: &str) -> Value {
    object([("sessionId", string(session)), ("configId", string(option)), ("value", string(value))])
}

/// The app's content blocks (Anthropic's format) as an ACP prompt.
pub fn prompt(content: &[Value]) -> Vec<Value> {
    content
        .iter()
        .filter_map(|block| match block.get("type")?.as_str()? {
            "text" => {
                Some(object([("type", string("text")), ("text", block.get("text")?.clone())]))
            }
            "image" => {
                let source = block.get("source")?;
                Some(object([
                    ("type", string("image")),
                    ("mimeType", source.get("media_type")?.clone()),
                    ("data", source.get("data")?.clone()),
                ]))
            }
            _ => None,
        })
        .collect()
}

/// A message's text, as the agent reads it (for its echo).
pub fn text_of(content: &[Value]) -> String {
    let texts: Vec<&str> = content
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    texts.join("\n")
}

/// The models a new session offers, from `session/new`'s answer: each
/// model of its `model` option, with the effort levels its ids come in
/// (`gemini-3.8-flash-low`, `-medium`, …). An agent without that option:
/// its model ids as they are.
pub fn models(result: &Value) -> Vec<Model> {
    let ids: Vec<String> = result
        .get("models")
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|m| str_field(m, "modelId")).collect())
        .unwrap_or_default();
    let options = result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|o| o.iter().find(|o| str_field(o, "id").as_deref() == Some("model")))
        .and_then(|o| o.get("options"))
        .and_then(Value::as_array);
    let Some(options) = options else {
        let available = result.get("models").and_then(|m| m.get("availableModels"));
        return available
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        Some(Model {
                            value: str_field(m, "modelId")?,
                            display_name: str_field(m, "name")?,
                            description: str_field(m, "description").unwrap_or_default(),
                            effort_levels: Vec::new(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
    };
    options
        .iter()
        .filter_map(|o| {
            let value = str_field(o, "value")?;
            let effort_levels = EFFORTS
                .iter()
                .filter(|e| ids.contains(&format!("{value}-{e}")))
                .map(|e| (*e).to_owned())
                .collect();
            Some(Model {
                display_name: str_field(o, "name").unwrap_or_else(|| value.clone()),
                description: str_field(o, "description").unwrap_or_default(),
                value,
                effort_levels,
            })
        })
        .collect()
}

/// The current value of one of a session's config options.
pub fn option_value(result: &Value, option: &str) -> Option<String> {
    result
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|o| str_field(o, "id").as_deref() == Some(option))
        .and_then(|o| str_field(o, "currentValue"))
}

/// The account's subscription tier ("Google AI Pro"), from `session/new`'s
/// `_meta.antigravity.tier.name`.
pub fn tier(result: &Value) -> Option<String> {
    result
        .get("_meta")?
        .get("antigravity")?
        .get("tier")
        .and_then(|t| str_field(t, "name"))
        .filter(|n| !n.is_empty())
}

/// A tool call as the app shows it: (name, input). `servers` are the MCP
/// servers we gave the agent: it names their tools `mcp_<server>_<tool>`.
pub fn tool(call: &Value, servers: &[String]) -> (String, Value) {
    let name = str_field(call, "name").unwrap_or_default();
    let kind = str_field(call, "kind").unwrap_or_default();
    let title = str_field(call, "title").unwrap_or_default();
    let args = call.get("rawInput").or_else(|| call.get("args")).cloned().unwrap_or(Value::Null);
    let arg = |keys: &[&str]| keys.iter().find_map(|k| str_field(&args, k));
    let path = || {
        call.get("locations")
            .and_then(Value::as_array)
            .and_then(|l| l.first())
            .and_then(|l| str_field(l, "path"))
            .or_else(|| arg(&["Path", "AbsolutePath", "TargetFile", "File", "path"]))
            .unwrap_or_default()
    };
    let mcp = servers.iter().find_map(|s| Some((s, name.strip_prefix(&format!("mcp_{s}_"))?)));
    if let Some((server, tool)) = mcp {
        return (format!("mcp__{server}__{tool}"), without_summary(args));
    }
    match kind.as_str() {
        "execute" => {
            let command = arg(&["CommandLine", "command"]).unwrap_or(title);
            let mut input = vec![("command", string(&command))];
            if let Some(summary) = arg(&["toolSummary"]) {
                input.push(("description", string(&summary)));
            }
            ("Bash".to_owned(), Value::Object(owned(input)))
        }
        "read" => ("Read".to_owned(), object([("file_path", string(&path()))])),
        "edit" => {
            let diff = diff(call);
            match diff {
                // A new file: all of it is new.
                Some((None, new)) => (
                    "Write".to_owned(),
                    object([("file_path", string(&path())), ("content", string(&new))]),
                ),
                Some((Some(old), new)) => (
                    "Edit".to_owned(),
                    object([
                        ("file_path", string(&path())),
                        ("old_string", string(&old)),
                        ("new_string", string(&new)),
                    ]),
                ),
                None => match (arg(&["Target", "TargetContent"]), arg(&["Replacement"])) {
                    (Some(old), Some(new)) => (
                        "Edit".to_owned(),
                        object([
                            ("file_path", string(&path())),
                            ("old_string", string(&old)),
                            ("new_string", string(&new)),
                        ]),
                    ),
                    _ => match arg(&["CodeContent", "Content"]) {
                        Some(content) => (
                            "Write".to_owned(),
                            object([("file_path", string(&path())), ("content", string(&content))]),
                        ),
                        None => ("Edit".to_owned(), object([("file_path", string(&path()))])),
                    },
                },
            }
        }
        "fetch" => match arg(&["Url", "url"]) {
            Some(url) => ("WebFetch".to_owned(), object([("url", string(&url))])),
            None => (
                "WebSearch".to_owned(),
                object([("query", string(&arg(&["Query", "query"]).unwrap_or(title)))]),
            ),
        },
        _ if name.is_empty() => (title, without_summary(args)),
        _ => (name, without_summary(args)),
    }
}

fn owned(fields: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// A tool's arguments without Antigravity's own `toolSummary`.
fn without_summary(args: Value) -> Value {
    match args {
        Value::Object(mut map) => {
            map.remove("toolSummary");
            Value::Object(map)
        }
        other => other,
    }
}

/// A file change's diff, if the call carries one: (old text, new text);
/// no old text for a new file.
fn diff(call: &Value) -> Option<(Option<String>, String)> {
    let content = call.get("content")?.as_array()?;
    let diff = content.iter().find(|c| str_field(c, "type").as_deref() == Some("diff"))?;
    Some((str_field(diff, "oldText"), str_field(diff, "newText").unwrap_or_default()))
}

/// Whether a tool call's update says it's over.
pub fn finished(update: &Value) -> bool {
    matches!(str_field(update, "status").as_deref(), Some("completed" | "failed"))
}

/// How a finished tool call came out.
pub fn tool_result(update: &Value, denied: bool) -> Option<ToolResult> {
    let id = str_field(update, "toolCallId")?;
    let failed = str_field(update, "status").as_deref() == Some("failed");
    let content = update.get("content").and_then(Value::as_array);
    let texts: Vec<String> = content
        .map(|c| {
            c.iter().filter_map(|c| c.get("content").and_then(|c| str_field(c, "text"))).collect()
        })
        .unwrap_or_default();
    let applied =
        content.is_some_and(|c| c.iter().any(|c| str_field(c, "type").as_deref() == Some("diff")));
    let raw = update.get("rawOutput").and_then(|o| str_field(o, "output"));
    let text = match (texts.is_empty(), raw) {
        (false, _) => texts.join("\n"),
        (true, Some(raw)) => raw,
        (true, None) if applied && !failed => "Applied".to_owned(),
        (true, None) => String::new(),
    };
    let text = clean_output(&text);
    let text = match text.is_empty() {
        true if denied => "The user denied this action.".to_owned(),
        true if failed => "It didn't run.".to_owned(),
        _ => text,
    };
    Some(ToolResult { tool_use_id: id, content: text, is_error: failed || denied })
}

/// A command's output without the times Antigravity puts on top
/// (`Created At: …`, `Completed At: …`).
fn clean_output(text: &str) -> String {
    let rest: Vec<&str> = text
        .lines()
        .skip_while(|l| l.starts_with("Created At: ") || l.starts_with("Completed At: "))
        .collect();
    if rest.len() == text.lines().count() {
        return text.to_owned();
    }
    let rest = rest.join("\n");
    let rest = rest.trim_start();
    match rest.strip_prefix("Command exited with code 0.") {
        Some(out) => {
            let out = out.trim();
            if out == "No output from the command." { String::new() } else { out.to_owned() }
        }
        None => rest.to_owned(),
    }
}

/// The agent's plan, as a `TodoWrite` call (the app draws its list).
pub fn plan(update: &Value) -> Value {
    let todos = update
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| {
                    let content = str_field(e, "content")?;
                    Some(object([
                        ("activeForm", string(&content)),
                        ("content", string(&content)),
                        ("status", string(&str_field(e, "status").unwrap_or_default())),
                    ]))
                })
                .collect()
        })
        .unwrap_or_default();
    object([("todos", Value::Array(todos))])
}

/// How full the context window is, from a `usage_update`.
pub fn context_usage(update: &Value) -> Option<ContextUsage> {
    let window = u64_field(update, "size").filter(|s| *s > 0)?;
    let used = u64_field(update, "used")?.min(window);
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

/// What a turn used, from `session/prompt`'s answer (its `usage`).
pub fn turn_usage(result: &Value, model: &str) -> Option<ModelUsage> {
    let usage = result.get("usage")?;
    let n = |key| u64_field(usage, key).unwrap_or(0);
    Some(ModelUsage {
        model: model.to_owned(),
        tokens: TokenCounts {
            input: n("inputTokens"),
            output: n("outputTokens"),
            cache_read: n("cachedReadTokens"),
            written_5m: n("cachedWriteTokens"),
            written_1h: 0,
        },
        cost_usd: None,
    })
}

/// The end of a turn, from `session/prompt`'s answer.
pub fn turn_result(result: &Value) -> TurnResult {
    let reason = str_field(result, "stopReason").unwrap_or_default();
    let (subtype, said) = match reason.as_str() {
        "end_turn" => ("success", None),
        "cancelled" => ("error_during_execution", None),
        "max_tokens" => ("error", Some("Antigravity reached its output limit.")),
        "max_turn_requests" => ("error", Some("Antigravity reached its limit of steps.")),
        "refusal" => ("error", Some("Antigravity refused to go on.")),
        _ => ("error", None),
    };
    TurnResult {
        is_error: reason != "end_turn",
        subtype: subtype.to_owned(),
        result: said.map(str::to_owned),
        cost_usd: None,
        duration_ms: None,
        output_tokens: result.get("usage").and_then(|u| u64_field(u, "outputTokens")),
    }
}

/// A permission request (`id` is ours for it): the tool as the app shows
/// it, with "always allow" when Antigravity offers it.
pub fn permission_request(
    id: &str,
    params: &Value,
    servers: &[String],
) -> Option<PermissionRequest> {
    let call = params.get("toolCall")?;
    let (tool_name, input) = tool(call, servers);
    let always = option_of(params, &["allow_always"]);
    Some(PermissionRequest {
        request_id: id.to_owned(),
        tool_name,
        input,
        description: str_field(call, "title"),
        tool_use_id: str_field(call, "toolCallId"),
        suggestions: always.map(|a| string(&a)).into_iter().collect(),
    })
}

/// The id of the request's first option of one of these kinds.
pub fn option_of(params: &Value, kinds: &[&str]) -> Option<String> {
    let options = params.get("options")?.as_array()?;
    kinds.iter().find_map(|kind| {
        options
            .iter()
            .find(|o| str_field(o, "kind").as_deref() == Some(kind))
            .and_then(|o| str_field(o, "optionId"))
    })
}

/// The answer to a permission request: an option, or `None` for cancelled.
pub fn permission_answer(option: Option<&str>) -> Value {
    let outcome = match option {
        Some(option) => object([("outcome", string("selected")), ("optionId", string(option))]),
        None => object([("outcome", string("cancelled"))]),
    };
    object([("outcome", outcome)])
}

/// A tool call as an assistant message holding it.
pub fn tool_use(id: &str, name: String, input: Value) -> ContentBlock {
    ContentBlock::ToolUse { id: id.to_owned(), name, input }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    fn hal() -> Vec<String> {
        vec!["hal".to_owned()]
    }

    #[test]
    fn commands_read_and_edits() {
        let run = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"c1","name":"run_command","args":{"CommandLine":"echo hi > x.txt","toolSummary":"Create x.txt"},"status":"in_progress","kind":"execute","title":"echo hi > x.txt","rawInput":{"CommandLine":"echo hi > x.txt","WaitMsBeforeAsync":5000,"toolSummary":"Create x.txt"}}"#,
        );
        let (name, input) = tool(&run, &hal());
        assert_eq!(name, "Bash");
        assert_eq!(str_field(&input, "command").as_deref(), Some("echo hi > x.txt"));
        assert_eq!(str_field(&input, "description").as_deref(), Some("Create x.txt"));

        let read = parse(
            r#"{"toolCallId":"c2","name":"read_file","kind":"read","title":"File x.txt","locations":[{"path":"/p/x.txt"}],"rawInput":{"Path":"/p/x.txt"}}"#,
        );
        assert_eq!(tool(&read, &hal()), ("Read".into(), parse(r#"{"file_path":"/p/x.txt"}"#)));

        // Before its diff comes, from its arguments; then from the diff.
        let edit = parse(
            r#"{"toolCallId":"c3","name":"edit_file","kind":"edit","locations":[{"path":"/p/x.txt"}],"rawInput":{"Path":"/p/x.txt","Replacement":"bye","Target":"hi"}}"#,
        );
        let (name, input) = tool(&edit, &hal());
        assert_eq!(name, "Edit");
        assert_eq!(str_field(&input, "old_string").as_deref(), Some("hi"));
        let diffed = parse(
            r#"{"toolCallId":"c3","name":"edit_file","kind":"edit","locations":[{"path":"/p/y.txt"}],"rawInput":{},"content":[{"type":"diff","path":"/p/y.txt","newText":"new"}]}"#,
        );
        assert_eq!(
            tool(&diffed, &hal()),
            ("Write".into(), parse(r#"{"file_path":"/p/y.txt","content":"new"}"#))
        );
    }

    #[test]
    fn mcp_tools_take_the_apps_names() {
        let call = parse(
            r#"{"toolCallId":"c","name":"mcp_hal_hal","kind":"other","title":"Run mcp_hal_hal","rawInput":{"args":["whoami"],"toolSummary":"Check"}}"#,
        );
        assert_eq!(tool(&call, &hal()), ("mcp__hal__hal".into(), parse(r#"{"args":["whoami"]}"#)));
        // Another server's keeps Antigravity's name.
        assert_eq!(tool(&call, &[]).0, "mcp_hal_hal");
    }

    #[test]
    fn results_lose_the_timestamps() {
        let done = parse(
            r#"{"toolCallId":"c1","status":"completed","kind":"execute","rawOutput":{"output":"x","exit_code":0},"content":[{"type":"content","content":{"type":"text","text":"Created At: 2026-11-25T16:55:31-06:00\nCompleted At: 2026-11-25T16:55:31-06:00\nCommand exited with code 0.\n\nNo output from the command."}}]}"#,
        );
        let result = tool_result(&done, false).unwrap();
        assert_eq!((result.content.as_str(), result.is_error), ("", false));
        let out = clean_output(
            "Created At: a\nCompleted At: b\nCommand exited with code 0.\n\nOutput:\nhello",
        );
        assert_eq!(out, "Output:\nhello");
        let failed = clean_output("Created At: a\nCompleted At: b\nCommand exited with code 1.");
        assert_eq!(failed, "Command exited with code 1.");
        assert_eq!(clean_output("plain"), "plain");

        let edited = parse(
            r#"{"toolCallId":"c3","status":"completed","rawOutput":{},"content":[{"type":"diff","path":"/p","newText":"bye\n","oldText":"hi\n"}]}"#,
        );
        assert_eq!(tool_result(&edited, false).unwrap().content, "Applied");

        let denied = parse(r#"{"toolCallId":"c4","status":"failed","rawOutput":{"output":""}}"#);
        let result = tool_result(&denied, true).unwrap();
        assert_eq!(result.content, "The user denied this action.");
        assert!(result.is_error);
    }

    #[test]
    fn permission_requests() {
        let params = parse(
            r#"{"sessionId":"s","toolCall":{"toolCallId":"c1","name":"run_command","kind":"execute","title":"rm x","rawInput":{"CommandLine":"rm x"}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"always","name":"Always","kind":"allow_always"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}"#,
        );
        let request = permission_request("a1", &params, &hal()).unwrap();
        assert_eq!(request.tool_name, "Bash");
        assert_eq!(request.tool_use_id.as_deref(), Some("c1"));
        assert_eq!(request.suggestions, [string("always")]);
        assert_eq!(option_of(&params, &["allow_once", "allow_always"]).as_deref(), Some("allow"));
        assert_eq!(option_of(&params, &["reject_once"]).as_deref(), Some("deny"));
        assert_eq!(
            permission_answer(Some("deny")),
            parse(r#"{"outcome":{"outcome":"selected","optionId":"deny"}}"#)
        );
        assert_eq!(permission_answer(None), parse(r#"{"outcome":{"outcome":"cancelled"}}"#));
    }

    #[test]
    fn models_with_their_efforts() {
        let result = parse(
            r#"{"sessionId":"s","models":{"availableModels":[{"modelId":"gemini-4-neon-high","name":"Gemini 4 Neon (High)"},{"modelId":"gemini-4-neon-xhigh","name":"x"},{"modelId":"gemini-4-neon-low","name":"x"},{"modelId":"gemini-pro-orchestrator","name":"Orchestrator"},{"modelId":"gpt-oss-120b-medium","name":"GPT-OSS"}],"currentModelId":"gemini-4-neon-high"},"configOptions":[{"id":"model","currentValue":"gemini-4-neon","options":[{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"gemini-pro-orchestrator","name":"Orchestrator (Carbon)"},{"value":"gpt-oss-120b-medium","name":"GPT-OSS 120B (Medium)"}]},{"id":"thought_level","currentValue":"high","options":[]}]}"#,
        );
        let models = models(&result);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].value, "gemini-4-neon");
        assert_eq!(models[0].display_name, "Gemini 4 Neon");
        assert_eq!(models[0].effort_levels, ["low", "high", "xhigh"]);
        assert!(models[1].effort_levels.is_empty());
        assert!(models[2].effort_levels.is_empty());
        assert_eq!(option_value(&result, "model").as_deref(), Some("gemini-4-neon"));
        assert_eq!(option_value(&result, "thought_level").as_deref(), Some("high"));
        let with_tier = parse(r#"{"_meta":{"antigravity":{"tier":{"name":"Google AI Pro"}}}}"#);
        assert_eq!(tier(&with_tier).as_deref(), Some("Google AI Pro"));
        assert_eq!(tier(&result), None);

        // No config options: the ids as they are.
        let bare = parse(
            r#"{"models":{"availableModels":[{"modelId":"m-low","name":"M (Low)"}],"currentModelId":"m-low"}}"#,
        );
        let models = super::models(&bare);
        assert_eq!(
            (models[0].value.as_str(), models[0].display_name.as_str()),
            ("m-low", "M (Low)")
        );
    }

    #[test]
    fn turns_end_with_their_usage() {
        let done = parse(
            r#"{"stopReason":"end_turn","usage":{"inputTokens":16099,"outputTokens":108,"cachedReadTokens":22839,"cachedWriteTokens":0,"thoughtTokens":0,"totalTokens":39046}}"#,
        );
        let result = turn_result(&done);
        assert!(!result.is_error);
        assert_eq!(result.output_tokens, Some(108));
        let usage = turn_usage(&done, "gemini-3.8-flash").unwrap();
        assert_eq!((usage.tokens.input, usage.tokens.cache_read), (16099, 22839));

        let stopped = turn_result(&parse(r#"{"stopReason":"cancelled"}"#));
        assert_eq!((stopped.is_error, stopped.subtype.as_str()), (true, "error_during_execution"));
        let refused = turn_result(&parse(r#"{"stopReason":"refusal"}"#));
        assert!(refused.result.is_some());
    }

    #[test]
    fn context_and_prompts() {
        let usage = context_usage(&parse(r#"{"used":9526,"size":1048576}"#)).unwrap();
        assert_eq!((usage.total_tokens, usage.max_tokens), (9526, 1_048_576));
        assert!(context_usage(&parse(r#"{"used":0,"size":0}"#)).is_none());

        let content = vec![
            parse(r#"{"type":"text","text":"hi"}"#),
            parse(
                r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAA"}}"#,
            ),
        ];
        let blocks = prompt(&content);
        assert_eq!(blocks[1], parse(r#"{"type":"image","mimeType":"image/png","data":"AAA"}"#));
        assert_eq!(text_of(&content), "hi");
    }

    #[test]
    fn plans_are_todo_lists() {
        let update = parse(
            r#"{"sessionUpdate":"plan","entries":[{"content":"Read it","priority":"high","status":"completed"},{"content":"Fix it","priority":"high","status":"in_progress"}]}"#,
        );
        let todos = plan(&update);
        let list = todos.get("todos").and_then(Value::as_array).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(str_field(&list[1], "status").as_deref(), Some("in_progress"));
    }

    #[test]
    fn ids_as_keys() {
        assert_eq!(id_key(&Value::Number(3.)), "3");
        assert_eq!(id_key(&string("1")), "1");
        assert_eq!(
            mcp_server(&McpServer {
                name: "hal".into(),
                command: "/bin/hal".into(),
                args: vec!["mcp".into()],
                env: [("A".to_owned(), "b".to_owned())].into(),
            }),
            parse(
                r#"{"name":"hal","command":"/bin/hal","args":["mcp"],"env":[{"name":"A","value":"b"}]}"#
            )
        );
    }
}
