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
        CommandInfo, ContentBlock, ContextCategory, ContextKind, ContextUsage, McpServer, Model,
        ModelUsage, PermissionRequest, TokenCounts, ToolResult, TurnResult,
    },
    json::Value,
};

/// Effort levels as Antigravity names them, least first: its model ids end
/// in one (`gemini-3.8-flash-low`), and its `thought_level` option takes them.
const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// Default ACP authentication method: the user's personal Google login.
pub const DEFAULT_AUTH_METHOD: &str = "oauth-personal";

/// Built-in slash commands that are not skills (used to separate `/` commands
/// from `$` skills in `available_commands_update`).
const BUILTIN_COMMANDS: &[&str] = &[
    "goal", "compact", "schedule", "browser", "plan", "grill-me", "teamwork", "learn", "boost",
    "help", "clear", "usage", "model", "mode",
];

/// An authentication method advertised by `agy acp` in `initialize`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Terminal-auth method (`type: "terminal"`), launched via `agy acp <args>`.
    pub terminal: bool,
    pub args: Vec<String>,
}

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

/// `initialize`: identify Halicarnassus and advertise form elicitation (for
/// `ask_question`) and terminal auth (`agy acp --login`), with no client file
/// system or terminal delegation so the agent uses its own.
pub fn initialize() -> Value {
    object([
        ("protocolVersion", Value::Number(1.)),
        (
            "clientInfo",
            object([
                ("name", string("Halicarnassus")),
                ("version", string(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
        (
            "clientCapabilities",
            object([
                ("elicitation", object([("form", object([]))])),
                ("auth", object([("terminal", Value::Bool(true))])),
            ]),
        ),
    ])
}

/// `authenticate` with the chosen auth method (`oauth-personal`,
/// `oauth-business`, `gemini-api-key`, `agent-platform`, …): without it, a
/// session is refused even when the CLI is logged in.
pub fn authenticate(method_id: &str) -> Value {
    let method = if method_id.is_empty() { DEFAULT_AUTH_METHOD } else { method_id };
    object([("methodId", string(method))])
}

/// Authentication methods advertised by `initialize`'s result.
pub fn auth_methods(result: &Value) -> Vec<AuthMethod> {
    result
        .get("authMethods")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let id = str_field(m, "id").filter(|s| !s.is_empty())?;
                    let name = str_field(m, "name").unwrap_or_else(|| id.clone());
                    let description = str_field(m, "description").unwrap_or_default();
                    let terminal = str_field(m, "type").as_deref() == Some("terminal");
                    let args = m
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                        .unwrap_or_default();
                    Some(AuthMethod { id, name, description, terminal, args })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Fallback auth methods when `initialize` hasn't answered yet.
pub fn default_auth_methods() -> Vec<AuthMethod> {
    [
        ("oauth-personal", "Log in with Google", "Log in with your Google account"),
        (
            "oauth-business",
            "Log in with Gemini Enterprise",
            "Log in with your Gemini Enterprise account",
        ),
        ("gemini-api-key", "Gemini API key", "Use an API key with Gemini Developer API"),
        (
            "agent-platform",
            "Gemini Enterprise Agent Platform",
            "Use Gemini Enterprise Agent Platform with Application Default Credentials",
        ),
    ]
    .into_iter()
    .map(|(id, name, description)| AuthMethod {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        terminal: false,
        args: Vec::new(),
    })
    .collect()
}

/// The ACP server's version from `initialize`'s `agentInfo.version`.
pub fn agent_version(result: &Value) -> Option<String> {
    result.get("agentInfo").and_then(|info| str_field(info, "version")).filter(|v| !v.is_empty())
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

/// Halicarnassus's permission mode for an Antigravity mode id.
pub fn permission_mode(mode: &str) -> Option<PermissionMode> {
    match mode {
        "default" => Some(PermissionMode::Ask),
        "accept-edits" => Some(PermissionMode::AcceptEdits),
        "auto" => Some(PermissionMode::Auto),
        "plan" => Some(PermissionMode::Plan),
        _ => None,
    }
}

/// Apply an incoming Antigravity mode id without downgrading `FullAccess` when
/// Antigravity echoes `"auto"` (since `FullAccess` runs Antigravity in `"auto"`).
pub fn merged_mode(current: Option<PermissionMode>, mode: &str) -> Option<PermissionMode> {
    let incoming = permission_mode(mode)?;
    if current == Some(PermissionMode::FullAccess) && incoming == PermissionMode::Auto {
        Some(PermissionMode::FullAccess)
    } else {
        Some(incoming)
    }
}

/// Slash commands and discovered skills from an `available_commands_update`.
pub fn available_commands(update: &Value) -> Vec<CommandInfo> {
    update
        .get("availableCommands")
        .and_then(Value::as_array)
        .map(|cmds| {
            cmds.iter()
                .filter_map(|cmd| {
                    let name = str_field(cmd, "name")
                        .map(|n| n.trim_start_matches('/').to_owned())
                        .filter(|n| !n.is_empty())?;
                    let description = str_field(cmd, "description").unwrap_or_default();
                    let argument_hint = cmd
                        .get("input")
                        .and_then(|input| str_field(input, "hint"))
                        .unwrap_or_default();
                    Some(CommandInfo { name, description, argument_hint })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The skill names inside `commands` (everything except built-in slash commands),
/// for `$` completion in the composer.
pub fn skill_names(commands: &[CommandInfo]) -> Vec<String> {
    commands
        .iter()
        .filter(|c| !BUILTIN_COMMANDS.contains(&c.name.as_str()))
        .map(|c| c.name.clone())
        .collect()
}

/// Split a child subagent tool call id (`<childConversationId>:<toolCallId>`)
/// into `(child_id, inner_id)`. Parent tool call ids have no `:` separator.
pub fn split_child_tool_id(tool_call_id: &str) -> Option<(&str, &str)> {
    let (child, inner) = tool_call_id.split_once(':')?;
    (!child.is_empty() && !inner.is_empty()).then_some((child, inner))
}

/// Short label for an `invoke_subagent` call (its `Role`, else first line of
/// `Prompt`, else `"Subagent"`).
pub fn subagent_description(call: &Value) -> String {
    let args = call.get("rawInput").or_else(|| call.get("args"));
    let field = |key: &str| args.and_then(|a| str_field(a, key)).filter(|s| !s.trim().is_empty());
    field("Role")
        .or_else(|| {
            field("Prompt").and_then(|p| p.lines().next().map(str::trim).map(str::to_owned))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Subagent".into())
}

pub use hal_sdk::util::parse_iso_secs;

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
                            group: None,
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
                group: None,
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
        .filter(|v| !v.is_empty())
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

/// The (server, tool) of an MCP tool call. Antigravity calls them through
/// `call_mcp_tool` (`ServerName`, `ToolName`, `Arguments`); older builds named
/// them `mcp_<server>_<tool>`, which only `servers` (ours) can split.
pub fn mcp_tool(call: &Value, servers: &[String]) -> Option<(String, String)> {
    let name = str_field(call, "name").unwrap_or_default();
    if name == "call_mcp_tool" {
        let args = call.get("rawInput").or_else(|| call.get("args"))?;
        return Some((str_field(args, "ServerName")?, str_field(args, "ToolName")?));
    }
    servers.iter().filter(|s| !s.is_empty()).find_map(|s| {
        let tool = name.strip_prefix(&format!("mcp_{s}_"))?;
        Some((s.clone(), tool.to_owned()))
    })
}

/// A tool call as the app shows it: (name, input). MCP tools become
/// `mcp__<server>__<tool>` ([`mcp_tool`]; `servers` are the ones we gave it).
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
    if let Some((server, tool)) = mcp_tool(call, servers) {
        let input = match name.as_str() {
            "call_mcp_tool" => args.get("Arguments").cloned().unwrap_or(Value::Null),
            _ => args,
        };
        return (format!("mcp__{server}__{tool}"), without_summary(input));
    }
    match name.as_str() {
        "grep_search" => {
            let pattern = arg(&["Query", "Pattern", "pattern", "query"]).unwrap_or(title);
            let mut input = vec![("pattern", string(&pattern))];
            if let Some(dir) = arg(&["SearchPath", "Directory", "Path", "path"]) {
                input.push(("path", string(&dir)));
            }
            return ("Grep".to_owned(), Value::Object(owned(input)));
        }
        "find_by_name" => {
            let pattern = arg(&["Pattern", "Glob", "pattern", "glob"]).unwrap_or(title);
            let mut input = vec![("pattern", string(&pattern))];
            if let Some(dir) = arg(&["SearchDirectory", "Directory", "Path", "path"]) {
                input.push(("path", string(&dir)));
            }
            return ("Glob".to_owned(), Value::Object(owned(input)));
        }
        "list_dir" => {
            let dir = arg(&["DirectoryPath", "Path", "Directory", "path"])
                .or_else(|| {
                    let p = path();
                    (!p.is_empty()).then_some(p)
                })
                .unwrap_or(title);
            return ("LS".to_owned(), object([("path", string(&dir))]));
        }
        "update_steps" => {
            return ("TodoWrite".to_owned(), steps_to_todos(&args));
        }
        "invoke_subagent" => {
            let description = subagent_description(call);
            let mut input = vec![
                ("description", string(&description)),
                ("run_in_background", Value::Bool(true)),
            ];
            if let Some(prompt) = arg(&["Prompt", "prompt"]) {
                input.push(("prompt", string(&prompt)));
            }
            if let Some(kind) = arg(&["TypeName", "type_name", "subagent_type"]) {
                input.push(("subagent_type", string(&kind)));
            }
            if let Some(model) = arg(&["Model", "model"]).filter(|m| m != "inherit") {
                input.push(("model", string(&model)));
            }
            return ("Agent".to_owned(), Value::Object(owned(input)));
        }
        "search_web" => {
            let query = arg(&["query", "Query"]).unwrap_or(title);
            return ("WebSearch".to_owned(), object([("query", string(&query))]));
        }
        "read_url_content" => {
            let url = arg(&["Url", "url"]).unwrap_or(title);
            return ("WebFetch".to_owned(), object([("url", string(&url))]));
        }
        _ => {}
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
        "search" => {
            if let Some(pattern) = arg(&["Query", "query"]) {
                let mut input = vec![("pattern", string(&pattern))];
                if let Some(dir) = arg(&["SearchPath", "Directory", "Path", "path"]) {
                    input.push(("path", string(&dir)));
                }
                ("Grep".to_owned(), Value::Object(owned(input)))
            } else {
                let pattern = arg(&["Pattern", "pattern", "Glob", "glob"]).unwrap_or(title);
                let mut input = vec![("pattern", string(&pattern))];
                if let Some(dir) =
                    arg(&["SearchDirectory", "SearchPath", "Directory", "Path", "path"])
                {
                    input.push(("path", string(&dir)));
                }
                ("Glob".to_owned(), Value::Object(owned(input)))
            }
        }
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
        _ if matches!(name.as_str(), "read_file" | "view_file") => {
            ("Read".to_owned(), object([("file_path", string(&path()))]))
        }
        _ if name.is_empty() => (title, without_summary(args)),
        _ => (name, without_summary(args)),
    }
}

/// Convert `update_steps`'s `steps` array (`{title, status}`) into Halicarnassus's
/// `TodoWrite` input (`todos: [{content, activeForm, status}]`), normalizing
/// Antigravity's `"done"` status to `"completed"`.
fn steps_to_todos(args: &Value) -> Value {
    let todos = args
        .get("steps")
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .filter_map(|step| {
                    let content =
                        str_field(step, "title").or_else(|| str_field(step, "content"))?;
                    let raw_status = str_field(step, "status");
                    let status = match raw_status.as_deref() {
                        Some("done" | "completed") => "completed",
                        Some("in_progress") => "in_progress",
                        Some(other) => other,
                        None => "pending",
                    };
                    Some(object([
                        ("activeForm", string(&content)),
                        ("content", string(&content)),
                        ("status", string(status)),
                    ]))
                })
                .collect()
        })
        .unwrap_or_default();
    object([("todos", Value::Array(todos))])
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

/// Whether a tool call update carries a file diff in `content`.
pub fn has_diff(call: &Value) -> bool {
    diff(call).is_some()
}

/// Convert an `ask_question` tool call's `rawInput` into `AskUserQuestion`
/// input (`{"questions": [...]}`) for imported transcript replay.
pub fn ask_question_input(call: &Value) -> Option<Value> {
    let args = call.get("rawInput").or_else(|| call.get("args"))?;
    let raw_qs = args.get("questions")?.as_array()?;
    if raw_qs.is_empty() {
        return None;
    }
    let questions: Vec<Value> = raw_qs
        .iter()
        .filter_map(|q| {
            let question = str_field(q, "question")?;
            let multi = q
                .get("is_multi_select")
                .or_else(|| q.get("multiSelect"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| match o {
                            Value::String(label) => Some(object([
                                ("label", string(label)),
                                ("description", string("")),
                            ])),
                            Value::Object(_) => Some(object([
                                ("label", string(&str_field(o, "label")?)),
                                (
                                    "description",
                                    string(&str_field(o, "description").unwrap_or_default()),
                                ),
                            ])),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(object([
                ("question", string(&question)),
                ("header", string(&str_field(q, "header").unwrap_or_default())),
                ("multiSelect", Value::Bool(multi)),
                ("options", Value::Array(options)),
            ]))
        })
        .collect();
    (!questions.is_empty()).then(|| object([("questions", Value::Array(questions))]))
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
    // File actions' titles are `File <path relative to the thread's folder>`,
    // full of `..` for a file outside it: show the absolute path instead.
    let description = match (str_field(call, "title"), str_field(&input, "file_path")) {
        (Some(title), Some(path)) if title.starts_with("File ") && !path.is_empty() => Some(path),
        (title, _) => title,
    };
    Some(PermissionRequest {
        request_id: id.to_owned(),
        tool_name,
        input,
        description,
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

/// One choice in a form-elicitation field (`oneOf`/`anyOf` or `enum`).
struct Choice {
    /// The value `agy acp` expects back in `content` (`const` or enum string).
    value: String,
    /// What the user sees on the card.
    label: String,
    description: String,
}

enum FieldKind {
    SingleChoice { choices: Vec<Choice>, other_key: Option<String> },
    MultiChoice { choices: Vec<Choice>, other_key: Option<String> },
    FreeText,
    Boolean,
    Number { integer: bool },
}

struct ElicitationField {
    key: String,
    question: String,
    kind: FieldKind,
}

/// Natural ordering for property keys (`q1`, `q2`, …, `q10`) so `BTreeMap`'s
/// lexicographic order doesn't put `q10` before `q2`.
fn property_order(key: &str) -> (&str, Option<u64>, &str) {
    let prefix = key.trim_end_matches(|c: char| c.is_ascii_digit());
    let suffix = key.strip_prefix(prefix).unwrap_or("");
    let num = (!suffix.is_empty()).then(|| suffix.parse::<u64>().ok()).flatten();
    (prefix, num, key)
}

fn choices_of(schema: &Value) -> Vec<Choice> {
    if let Some(items) =
        schema.get("oneOf").or_else(|| schema.get("anyOf")).and_then(Value::as_array)
    {
        return items
            .iter()
            .filter_map(|item| {
                let value = str_field(item, "const")?;
                let label = str_field(item, "title").unwrap_or_else(|| value.clone());
                let description = str_field(item, "description").unwrap_or_default();
                Some(Choice { value, label, description })
            })
            .collect();
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let names = schema.get("enumNames").and_then(Value::as_array);
        return values
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let value = v.as_str()?.to_owned();
                let label = names
                    .and_then(|n| n.get(i))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.clone());
                Some(Choice { value, label, description: String::new() })
            })
            .collect();
    }
    Vec::new()
}

fn is_plain_string(schema: &Value) -> bool {
    str_field(schema, "type").as_deref() == Some("string") && choices_of(schema).is_empty()
}

fn is_choice_field(schema: &Value) -> bool {
    match str_field(schema, "type").as_deref() {
        Some("array") => true,
        Some("string") => !choices_of(schema).is_empty(),
        _ => false,
    }
}

/// Parse an ACP `elicitation/create` `requestedSchema` into ordered questions.
/// Companion `<key>_other` string fields are folded into their parent choice
/// field so the card's built-in "Other…" input populates them.
fn elicitation_fields(params: &Value) -> Vec<ElicitationField> {
    if matches!(str_field(params, "mode").as_deref(), Some(m) if m != "form") {
        return Vec::new();
    }
    let Some(properties) =
        params.get("requestedSchema").and_then(|s| s.get("properties")).and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = properties.keys().collect();
    keys.sort_by(|a, b| property_order(a).cmp(&property_order(b)));

    let mut fields = Vec::new();
    let mut seen_questions: BTreeMap<String, usize> = BTreeMap::new();
    for key in keys {
        // Companion free-form field (`q1_other`) belongs to `q1`, not a question of its own.
        if let Some(parent) = key.strip_suffix("_other")
            && let Some(parent_schema) = properties.get(parent)
            && is_plain_string(&properties[key])
            && is_choice_field(parent_schema)
        {
            continue;
        }
        let prop = &properties[key];
        let other_key = {
            let candidate = format!("{key}_other");
            properties.get(&candidate).is_some_and(is_plain_string).then_some(candidate)
        };
        let kind = match str_field(prop, "type").as_deref() {
            Some("string") => {
                let choices = choices_of(prop);
                if choices.is_empty() {
                    FieldKind::FreeText
                } else {
                    FieldKind::SingleChoice { choices, other_key }
                }
            }
            Some("array") => {
                let choices = prop.get("items").map(choices_of).unwrap_or_default();
                FieldKind::MultiChoice { choices, other_key }
            }
            Some("boolean") => FieldKind::Boolean,
            Some("integer") => FieldKind::Number { integer: true },
            Some("number") => FieldKind::Number { integer: false },
            _ => continue,
        };
        let base = str_field(prop, "title")
            .filter(|s| !s.is_empty())
            .or_else(|| str_field(prop, "description").filter(|s| !s.is_empty()))
            .unwrap_or_else(|| key.clone());
        let count = seen_questions.entry(base.clone()).or_insert(0);
        *count += 1;
        let question = if *count == 1 { base } else { format!("{base} ({count})") };
        fields.push(ElicitationField { key: key.clone(), question, kind });
    }
    fields
}

/// An ACP `elicitation/create` request as Halicarnassus's `AskUserQuestion` card.
pub fn elicitation_request(
    id: &str,
    params: &Value,
    tool_use_id: String,
) -> Option<PermissionRequest> {
    let fields = elicitation_fields(params);
    if fields.is_empty() {
        return None;
    }
    let questions = fields
        .into_iter()
        .map(|field| {
            let (multi, options) = match field.kind {
                FieldKind::SingleChoice { choices, .. } => (
                    false,
                    choices
                        .into_iter()
                        .map(|c| {
                            object([
                                ("label", string(&c.label)),
                                ("description", string(&c.description)),
                            ])
                        })
                        .collect(),
                ),
                FieldKind::MultiChoice { choices, .. } => (
                    true,
                    choices
                        .into_iter()
                        .map(|c| {
                            object([
                                ("label", string(&c.label)),
                                ("description", string(&c.description)),
                            ])
                        })
                        .collect(),
                ),
                FieldKind::Boolean => (
                    false,
                    vec![
                        object([("label", string("Yes")), ("description", string(""))]),
                        object([("label", string("No")), ("description", string(""))]),
                    ],
                ),
                FieldKind::FreeText | FieldKind::Number { .. } => (false, Vec::new()),
            };
            object([
                ("question", string(&field.question)),
                ("header", string("")),
                ("multiSelect", Value::Bool(multi)),
                ("options", Value::Array(options)),
            ])
        })
        .collect();
    Some(PermissionRequest {
        request_id: id.to_owned(),
        tool_name: "AskUserQuestion".to_owned(),
        input: object([("questions", Value::Array(questions))]),
        description: str_field(params, "message"),
        tool_use_id: Some(tool_use_id),
        suggestions: Vec::new(),
    })
}

/// Split a multi-select answer (`", "`-joined option labels in option order,
/// optionally followed by a free-form "Other" answer) back into `(consts, other)`.
/// Prefers an exact match consuming the whole string so labels containing `", "`
/// or sharing a prefix with another label stay unambiguous.
fn split_multi_answer<'a>(choices: &'a [Choice], answer: &'a str) -> (Vec<&'a str>, &'a str) {
    const MAX_STEPS: usize = 1024;
    fn search<'a>(
        choices: &'a [Choice],
        index: usize,
        rest: &'a str,
        chosen: &mut Vec<&'a str>,
        best: &mut Option<(bool, usize, Vec<&'a str>, &'a str)>,
        steps: &mut usize,
    ) {
        if *steps >= MAX_STEPS {
            return;
        }
        *steps += 1;
        if let Some((exact, best_len, _, _)) = best.as_ref()
            && *exact
            && *best_len >= chosen.len() + (choices.len() - index)
        {
            return;
        }
        // Record stopping here: whatever remains is the optional "Other" answer.
        let exact = rest.is_empty();
        let better = match best.as_ref() {
            None => true,
            Some((best_exact, best_len, _, _)) => {
                (exact && !best_exact) || (exact == *best_exact && chosen.len() > *best_len)
            }
        };
        if better {
            *best = Some((exact, chosen.len(), chosen.clone(), rest));
        }
        if rest.is_empty() {
            return;
        }
        for (i, choice) in choices.iter().enumerate().skip(index) {
            if rest == choice.label {
                chosen.push(&choice.value);
                search(choices, i + 1, "", chosen, best, steps);
                chosen.pop();
            } else if let Some(after) =
                rest.strip_prefix(&choice.label).and_then(|s| s.strip_prefix(", "))
            {
                chosen.push(&choice.value);
                search(choices, i + 1, after, chosen, best, steps);
                chosen.pop();
            }
        }
    }

    let mut chosen = Vec::new();
    let mut best = None;
    let mut steps = 0;
    search(choices, 0, answer, &mut chosen, &mut best, &mut steps);
    match best {
        Some((_, _, selected, other)) => (selected, other.trim()),
        None => (Vec::new(), answer.trim()),
    }
}

/// Translate the user's `AskUserQuestion` answers (`input.answers`) into an ACP
/// `elicitation/create` `accept` result. Returns `None` if no answers arrived.
pub fn elicitation_answer(params: &Value, input: Option<&Value>) -> Option<Value> {
    let answers = input?.get("answers")?.as_object()?;
    let fields = elicitation_fields(params);
    if fields.is_empty() {
        return None;
    }
    let mut content = BTreeMap::new();
    for field in fields {
        let Some(answer) = answers.get(&field.question).and_then(Value::as_str) else {
            continue;
        };
        match field.kind {
            FieldKind::SingleChoice { choices, other_key } => {
                if let Some(choice) = choices.iter().find(|c| c.label == answer) {
                    content.insert(field.key, string(&choice.value));
                } else if let Some(other_key) = other_key {
                    content.insert(other_key, string(answer));
                } else {
                    content.insert(field.key, string(answer));
                }
            }
            FieldKind::MultiChoice { choices, other_key } => {
                let (selected, other) = split_multi_answer(&choices, answer);
                let mut values: Vec<Value> = selected.into_iter().map(string).collect();
                if !other.is_empty() {
                    if let Some(other_key) = other_key {
                        content.insert(other_key, string(other));
                    } else {
                        values.push(string(other));
                    }
                }
                if !values.is_empty() {
                    content.insert(field.key, Value::Array(values));
                }
            }
            FieldKind::FreeText => {
                content.insert(field.key, string(answer));
            }
            FieldKind::Boolean => match answer {
                "Yes" => {
                    content.insert(field.key, Value::Bool(true));
                }
                "No" => {
                    content.insert(field.key, Value::Bool(false));
                }
                _ => {}
            },
            FieldKind::Number { integer } => {
                let trimmed = answer.trim();
                let parsed = if integer {
                    trimmed.parse::<i64>().ok().map(|n| n as f64)
                } else {
                    trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
                };
                if let Some(n) = parsed {
                    content.insert(field.key, Value::Number(n));
                }
            }
        }
    }
    Some(object([("action", string("accept")), ("content", Value::Object(content))]))
}

pub fn elicitation_decline() -> Value {
    object([("action", string("decline"))])
}

pub fn elicitation_cancel() -> Value {
    object([("action", string("cancel"))])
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

        // Antigravity 1.5.26 calls every MCP tool through `call_mcp_tool`.
        let generic = parse(
            r#"{"toolCallId":"c","name":"call_mcp_tool","kind":"execute","title":"MCP Tool hal","rawInput":{"Arguments":{"args":["whoami"]},"ServerName":"hal","ToolName":"hal"}}"#,
        );
        assert_eq!(
            tool(&generic, &hal()),
            ("mcp__hal__hal".into(), parse(r#"{"args":["whoami"]}"#))
        );
        // Any server's: the call names it.
        assert_eq!(tool(&generic, &[]).0, "mcp__hal__hal");
        let broken = parse(r#"{"name":"call_mcp_tool","kind":"execute","title":"MCP Tool"}"#);
        assert_eq!(mcp_tool(&broken, &hal()), None);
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

        // A file action shows its absolute path, not agy's relative title.
        let write = parse(
            r#"{"toolCall":{"toolCallId":"c2","name":"write_file","kind":"edit","title":"File ../../../private/tmp/x/Cargo.toml","locations":[{"path":"/private/tmp/x/Cargo.toml"}],"rawInput":{"Path":"/tmp/x/Cargo.toml","CodeContent":"a"}},"options":[]}"#,
        );
        let request = permission_request("a2", &write, &hal()).unwrap();
        assert_eq!(request.tool_name, "Write");
        assert_eq!(request.description.as_deref(), Some("/private/tmp/x/Cargo.toml"));
        // Without a path, the title stays.
        let bare = parse(
            r#"{"toolCall":{"toolCallId":"c3","name":"edit_file","kind":"edit","title":"File x"},"options":[]}"#,
        );
        assert_eq!(
            permission_request("a3", &bare, &hal()).unwrap().description.as_deref(),
            Some("File x")
        );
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

    #[test]
    fn initialize_advertises_client_info_elicitation_and_terminal_auth() {
        let init = initialize();
        assert_eq!(init.get("protocolVersion"), Some(&Value::Number(1.)));
        assert_eq!(
            init.get("clientInfo").and_then(|c| str_field(c, "name")).as_deref(),
            Some("Halicarnassus")
        );
        assert_eq!(
            init.get("clientInfo").and_then(|c| str_field(c, "version")).as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            init.get("clientCapabilities"),
            Some(&parse(r#"{"elicitation":{"form":{}},"auth":{"terminal":true}}"#))
        );
        assert_eq!(authenticate("oauth-business"), parse(r#"{"methodId":"oauth-business"}"#));
        assert_eq!(authenticate(""), parse(r#"{"methodId":"oauth-personal"}"#));
    }

    #[test]
    fn parses_auth_methods_version_commands_modes_and_child_ids() {
        let init_res = parse(
            r#"{"agentInfo":{"name":"Antigravity ACP Server","version":"1.5.18"},"authMethods":[{"id":"oauth-personal","name":"Log in with Google","description":"Personal"},{"id":"terminal-login","name":"Terminal","description":"SSH","type":"terminal","args":["--login"]}]}"#,
        );
        assert_eq!(agent_version(&init_res).as_deref(), Some("1.5.18"));
        let methods = auth_methods(&init_res);
        assert_eq!(methods.len(), 2);
        assert!(!methods[0].terminal);
        assert!(methods[1].terminal);
        assert_eq!(methods[1].args, ["--login"]);

        let cmds_upd = parse(
            r#"{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"plan","description":"Plan carefully"},{"name":"/ui-plugins","description":"Change Halicarnassus","input":{"hint":"<topic>"}}]}"#,
        );
        let cmds = available_commands(&cmds_upd);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "plan");
        assert_eq!(cmds[1].name, "ui-plugins");
        assert_eq!(cmds[1].argument_hint, "<topic>");
        assert_eq!(skill_names(&cmds), ["ui-plugins"]);

        assert_eq!(permission_mode("default"), Some(PermissionMode::Ask));
        assert_eq!(permission_mode("accept-edits"), Some(PermissionMode::AcceptEdits));
        assert_eq!(permission_mode("auto"), Some(PermissionMode::Auto));
        assert_eq!(permission_mode("plan"), Some(PermissionMode::Plan));
        assert_eq!(
            merged_mode(Some(PermissionMode::FullAccess), "auto"),
            Some(PermissionMode::FullAccess)
        );
        assert_eq!(
            merged_mode(Some(PermissionMode::FullAccess), "plan"),
            Some(PermissionMode::Plan)
        );

        assert_eq!(split_child_tool_id("conv-1:call_9"), Some(("conv-1", "call_9")));
        assert_eq!(split_child_tool_id("call_9"), None);
        assert_eq!(split_child_tool_id(":call_9"), None);
        assert_eq!(parse_iso_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_secs("2026-11-27T15:00:37Z"), Some(1_795_791_637));
        assert_eq!(parse_iso_secs("2026-11-27T09:00:37-06:00"), Some(1_795_791_637));
        assert_eq!(parse_iso_secs("2026-11-27T20:30:37.500+05:30"), Some(1_795_791_637));
        assert_eq!(parse_iso_secs("2026-11-27T25:00:00Z"), None);
        assert_eq!(parse_iso_secs("2026-11-27T12:60:00Z"), None);
        assert_eq!(parse_iso_secs("2026-11-27T-1:00:00Z"), None);
        assert_eq!(parse_iso_secs("2026-11-27T15:00:37+99:00"), None);
        // Empty option values are ignored.
        assert_eq!(
            option_value(
                &parse(r#"{"configOptions":[{"id":"model","currentValue":""}]}"#),
                "model"
            ),
            None
        );
    }

    #[test]
    fn maps_search_list_steps_and_subagent_tools_natively() {
        let grep = parse(
            r#"{"toolCallId":"c1","name":"grep_search","kind":"search","rawInput":{"Query":"elicitation","SearchPath":"/repo/src"}}"#,
        );
        assert_eq!(
            tool(&grep, &hal()),
            ("Grep".into(), parse(r#"{"pattern":"elicitation","path":"/repo/src"}"#))
        );

        let glob = parse(
            r#"{"toolCallId":"c2","name":"find_by_name","kind":"search","rawInput":{"Pattern":"*.rs","SearchDirectory":"/repo/plugins"}}"#,
        );
        assert_eq!(
            tool(&glob, &hal()),
            ("Glob".into(), parse(r#"{"pattern":"*.rs","path":"/repo/plugins"}"#))
        );

        let ls = parse(
            r#"{"toolCallId":"c3","name":"list_dir","kind":"other","rawInput":{"DirectoryPath":"/repo/src"}}"#,
        );
        assert_eq!(tool(&ls, &hal()), ("LS".into(), parse(r#"{"path":"/repo/src"}"#)));

        let steps = parse(
            r#"{"toolCallId":"c4","name":"update_steps","kind":"other","rawInput":{"steps":[{"title":"Step 1","status":"done"},{"title":"Step 2","status":"in_progress"},{"title":"Step 3","status":"pending"}]}}"#,
        );
        let (name, input) = tool(&steps, &hal());
        assert_eq!(name, "TodoWrite");
        let todos = input.get("todos").and_then(Value::as_array).unwrap();
        assert_eq!(todos.len(), 3);
        assert_eq!(str_field(&todos[0], "status").as_deref(), Some("completed"));
        assert_eq!(str_field(&todos[0], "content").as_deref(), Some("Step 1"));
        assert_eq!(str_field(&todos[1], "status").as_deref(), Some("in_progress"));

        let sub = parse(
            r#"{"toolCallId":"c5","name":"invoke_subagent","kind":"other","rawInput":{"TypeName":"research","Role":"Cargo Reader","Prompt":"Read Cargo.toml","Model":"inherit"}}"#,
        );
        assert_eq!(
            tool(&sub, &hal()),
            (
                "Agent".into(),
                parse(
                    r#"{"description":"Cargo Reader","prompt":"Read Cargo.toml","subagent_type":"research","run_in_background":true}"#
                )
            )
        );
    }

    #[test]
    fn elicitation_maps_ask_question_schema_and_answers() {
        let params = parse(
            r#"{
                "sessionId":"s",
                "toolCallId":"call_1",
                "mode":"form",
                "message":"The agent has 2 questions.",
                "requestedSchema":{
                    "type":"object",
                    "properties":{
                        "q1":{
                            "type":"string",
                            "title":"Pick a color?",
                            "oneOf":[{"const":"1","title":"Red"},{"const":"2","title":"Blue"}]
                        },
                        "q1_other":{
                            "type":"string",
                            "title":"Other",
                            "description":"Optional free-form answer to: Pick a color?"
                        },
                        "q2":{
                            "type":"array",
                            "title":"Pick fruits?",
                            "items":{
                                "anyOf":[
                                    {"const":"1","title":"Apple, Honeycrisp"},
                                    {"const":"2","title":"Banana"},
                                    {"const":"3","title":"Cherry"}
                                ]
                            }
                        },
                        "q2_other":{
                            "type":"string",
                            "title":"Other",
                            "description":"Optional free-form answer to: Pick fruits?"
                        }
                    }
                }
            }"#,
        );
        let req = elicitation_request("e1", &params, "call_1".into()).unwrap();
        assert_eq!(req.tool_name, "AskUserQuestion");
        assert_eq!(req.tool_use_id.as_deref(), Some("call_1"));
        assert_eq!(req.description.as_deref(), Some("The agent has 2 questions."));
        let qs = req.input.get("questions").and_then(Value::as_array).unwrap();
        assert_eq!(qs.len(), 2);
        assert_eq!(str_field(&qs[0], "question").as_deref(), Some("Pick a color?"));
        assert_eq!(qs[0].get("multiSelect"), Some(&Value::Bool(false)));
        assert_eq!(str_field(&qs[1], "question").as_deref(), Some("Pick fruits?"));
        assert_eq!(qs[1].get("multiSelect"), Some(&Value::Bool(true)));

        // Predefined single choice + multi-select with a comma in the label and an "Other" write-in.
        let answer = elicitation_answer(
            &params,
            Some(&parse(
                r#"{"answers":{"Pick a color?":"Blue","Pick fruits?":"Apple, Honeycrisp, Cherry, Mango, ripe"}}"#,
            )),
        )
        .unwrap();
        assert_eq!(
            answer,
            parse(
                r#"{"action":"accept","content":{"q1":"2","q2":["1","3"],"q2_other":"Mango, ripe"}}"#
            )
        );

        // Single-select write-in goes to `q1_other`, omitting `q1`.
        let other = elicitation_answer(
            &params,
            Some(&parse(r#"{"answers":{"Pick a color?":"Purple","Pick fruits?":"Banana"}}"#)),
        )
        .unwrap();
        assert_eq!(
            other,
            parse(r#"{"action":"accept","content":{"q1_other":"Purple","q2":["2"]}}"#)
        );

        // Missing `answers` (e.g. generic approve) returns None so the caller declines.
        assert_eq!(elicitation_answer(&params, None), None);
        assert_eq!(elicitation_answer(&params, Some(&parse("{}"))), None);
        assert_eq!(elicitation_decline(), parse(r#"{"action":"decline"}"#));
        assert_eq!(elicitation_cancel(), parse(r#"{"action":"cancel"}"#));
    }

    #[test]
    fn elicitation_orders_numbered_questions_and_handles_prefixes_and_primitives() {
        // q10 must come after q2, not before it.
        let params = parse(
            r#"{
                "mode":"form",
                "requestedSchema":{
                    "type":"object",
                    "properties":{
                        "q1":{"type":"string","title":"First"},
                        "q2":{"type":"boolean","title":"Proceed?"},
                        "q10":{"type":"integer","title":"Count"},
                        "q11":{
                            "type":"array",
                            "title":"Shades",
                            "items":{"enum":["Red","Red, Green"]}
                        }
                    }
                }
            }"#,
        );
        let req = elicitation_request("e2", &params, "elicit:e2".into()).unwrap();
        let titles: Vec<String> = req
            .input
            .get("questions")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(|q| str_field(q, "question"))
            .collect();
        assert_eq!(titles, ["First", "Proceed?", "Count", "Shades"]);

        let reply = elicitation_answer(
            &params,
            Some(&parse(
                r#"{"answers":{"First":"hello","Proceed?":"Yes","Count":"42","Shades":"Red, Green"}}"#,
            )),
        )
        .unwrap();
        assert_eq!(
            reply,
            parse(
                r#"{"action":"accept","content":{"q1":"hello","q2":true,"q10":42,"q11":["Red, Green"]}}"#
            )
        );

        // Plain string `foo` + `foo_other` keeps both fields, and MultiChoice without
        // `_other` preserves a write-in alongside predefined choices.
        let extra = parse(
            r#"{
                "mode":"form",
                "requestedSchema":{
                    "type":"object",
                    "properties":{
                        "foo":{"type":"string","title":"Name"},
                        "foo_other":{"type":"string","title":"Nickname"},
                        "tags":{"type":"array","title":"Tags","items":{"enum":["a","b"]}}
                    }
                }
            }"#,
        );
        let extra_req = elicitation_request("e5", &extra, "s:elicit:1".into()).unwrap();
        let extra_titles: Vec<String> = extra_req
            .input
            .get("questions")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(|q| str_field(q, "question"))
            .collect();
        assert_eq!(extra_titles, ["Name", "Nickname", "Tags"]);
        let extra_reply = elicitation_answer(
            &extra,
            Some(&parse(r#"{"answers":{"Name":"Ada","Nickname":"Countess","Tags":"a, custom"}}"#)),
        )
        .unwrap();
        assert_eq!(
            extra_reply,
            parse(
                r#"{"action":"accept","content":{"foo":"Ada","foo_other":"Countess","tags":["a","custom"]}}"#
            )
        );

        // URL mode and empty schemas are declined.
        let url_mode = parse(r#"{"mode":"url","url":"https://example.com"}"#);
        assert!(elicitation_request("e3", &url_mode, "elicit:e3".into()).is_none());
        let empty = parse(r#"{"mode":"form","requestedSchema":{"type":"object","properties":{}}}"#);
        assert!(elicitation_request("e4", &empty, "elicit:e4".into()).is_none());
    }
}
