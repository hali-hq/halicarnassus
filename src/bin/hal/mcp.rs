//! `hal mcp`: a stdio MCP server with one tool, `hal`, that every thread's
//! Claude session gets (the app passes it with `--mcp-config`; see
//! `skill::mcp_config`). The tool's input is the CLI's arguments as a list,
//! `{"args": ["thread", "list"]}`, and each call goes to the app exactly as
//! `hal thread list` would ([`crate::ask_as_tool`]): the reply's text is the
//! tool's result, and a command that fails is a tool error.
//!
//! The session's environment names the thread (`HAL_THREAD`), so the app
//! knows who's calling, applies that thread's rules for `hal` commands (a
//! `deny` is refused here too, not only by the permission hook) and can
//! nest the threads it starts under it.
//!
//! The protocol is JSON-RPC 2.0, one message per line. Calls run on threads
//! of their own (a `thread wait` can take minutes), and replies are written
//! whole, one at a time.

use std::{
    io::{BufRead as _, Write as _},
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};

/// The tool's name; Claude Code calls it `mcp__hal__hal`.
const TOOL: &str = "hal";

/// What a client that doesn't say gets.
const PROTOCOL_VERSION: &str = "2025-06-18";

const DESCRIPTION: &str = "Drive the Halicarnassus app this conversation runs in, as the `hal` \
command would: pass the command's arguments as a list, e.g. [\"thread\", \"list\"], \
[\"call\", \"tasks\", \"list\"], [\"thread\", \"send\", \"<id>\", \"--queue\", \"<text>\"]. \
[\"help\"] lists the commands; [\"<command>\", \"--help\"] shows one's usage.";

/// Serve on stdin and stdout until stdin closes.
pub fn run() {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let message = match serde_json::from_str::<Value>(&line) {
            Ok(message) => message,
            Err(err) => {
                send(
                    &out,
                    &error(&Value::Null, -32700, &format!("Parse error: {err}")),
                );
                continue;
            }
        };
        // Notifications (no id) need no answer: `initialized`, `cancelled`…
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or_default();
        if method == "tools/call" {
            let out = Arc::clone(&out);
            std::thread::spawn(move || send(&out, &call(&id, &message["params"])));
        } else {
            send(&out, &answer(&id, method, &message["params"]));
        }
    }
}

/// Write one message, whole, on a line of its own.
fn send(out: &Mutex<std::io::Stdout>, message: &Value) {
    // A poisoned lock only means another reply's write panicked; stdout is fine.
    let mut out = out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = writeln!(out, "{message}").and_then(|()| out.flush());
    drop(out);
    // The client has gone, most likely: stdin closes next and we exit.
    // Claude Code keeps a server's stderr in its MCP logs.
    if let Err(err) = written {
        eprintln!("hal mcp: couldn't write a reply: {err}");
    }
}

/// The reply to a request other than `tools/call`.
fn answer(id: &Value, method: &str, params: &Value) -> Value {
    match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .unwrap_or(PROTOCOL_VERSION);
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    // No `instructions`: Claude Code would put them in every
                    // session's system prompt. The skill teaches the tool.
                    "serverInfo": { "name": "hal", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({ "tools": [tool()] })),
        _ => error(id, -32601, &format!("Method not found: {method}")),
    }
}

fn tool() -> Value {
    json!({
        "name": TOOL,
        "description": DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The `hal` command and its arguments, one per item, unquoted: \
                                    [\"call\", \"tasks\", \"show\", \"T-ab12\"].",
                },
            },
            "required": ["args"],
            "additionalProperties": false,
        },
        "annotations": { "title": "Halicarnassus" },
    })
}

/// Run a `tools/call`: the command's reply, or a tool error saying why not.
fn call(id: &Value, params: &Value) -> Value {
    if params["name"] != TOOL {
        return error(id, -32602, &format!("Unknown tool: {}", params["name"]));
    }
    let (ok, text) = match arguments(&params["arguments"]) {
        Ok(args) => match crate::ask_as_tool(&args) {
            Ok((ok, output)) if output.is_empty() => {
                (ok, if ok { "Done." } else { "Failed." }.to_owned())
            }
            Ok(reply) => reply,
            Err(message) => (false, message),
        },
        Err(message) => (false, message),
    };
    result(
        id,
        json!({ "content": [{ "type": "text", "text": text }], "isError": !ok }),
    )
}

/// The command's words from the tool's input: `{"args": ["thread", "list"]}`.
pub fn arguments(input: &Value) -> Result<Vec<String>, String> {
    let Some(list) = input["args"].as_array() else {
        return Err(
            "Pass the command as `args`, a list of strings: {\"args\": [\"thread\", \"list\"]}."
                .to_owned(),
        );
    };
    list.iter()
        .map(|arg| match arg {
            Value::String(s) => Ok(s.clone()),
            // Numbers and flags are words too (`--last 5`).
            Value::Number(_) | Value::Bool(_) => Ok(arg.to_string()),
            _ => Err(format!("`args` holds strings only, not {arg}.")),
        })
        .collect()
}

fn result(id: &Value, result: Value) -> Value {
    let mut reply = json!({ "jsonrpc": "2.0", "id": id });
    reply["result"] = result;
    reply
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_echoes_the_clients_protocol_and_offers_tools() {
        let reply = answer(
            &json!(1),
            "initialize",
            &json!({ "protocolVersion": "2025-03-26" }),
        );
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        let reply = answer(&json!(2), "initialize", &json!({}));
        assert_eq!(reply["result"]["protocolVersion"], PROTOCOL_VERSION);
    }

    #[test]
    fn lists_one_tool_taking_a_list_of_words() {
        let reply = answer(&json!("a"), "tools/list", &Value::Null);
        let tools = reply["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "hal");
        assert_eq!(tools[0]["inputSchema"]["required"], json!(["args"]));
    }

    #[test]
    fn unknown_methods_are_errors() {
        let reply = answer(&json!(3), "resources/list", &Value::Null);
        assert_eq!(reply["error"]["code"], -32601);
    }

    #[test]
    fn reads_the_words_and_refuses_anything_else() {
        assert_eq!(
            arguments(&json!({ "args": ["thread", "show", "ab", "--last", 5] })).unwrap(),
            ["thread", "show", "ab", "--last", "5"]
        );
        assert!(arguments(&json!({ "args": "thread list" })).is_err());
        assert!(arguments(&json!({})).is_err());
        assert!(arguments(&json!({ "args": [["x"]] })).is_err());
    }

    #[test]
    fn calls_to_another_tool_are_refused() {
        let reply = call(
            &json!(4),
            &json!({ "name": "other", "arguments": { "args": [] } }),
        );
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[test]
    fn bad_input_is_a_tool_error_not_a_protocol_one() {
        let reply = call(
            &json!(5),
            &json!({ "name": "hal", "arguments": { "args": 1 } }),
        );
        assert_eq!(reply["result"]["isError"], true);
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("args")
        );
    }
}
