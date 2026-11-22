//! `hal hook hal-tool`: a `PreToolUse` hook for the `hal` MCP tool
//! (`mcp__hal__hal`), which every session the app starts runs (see
//! `session_settings`). Claude Code's rules are per tool, and this one tool
//! runs every `hal` command, so the app decides by command
//! (`hal-tool-permission`): what the calling thread's rules deny is denied,
//! what they ask about is asked, and what they or the app allow runs without
//! asking. Anything else, or no answer from the app, gets no opinion from
//! here, which leaves the decision to Claude Code.

use std::io::Read as _;

use serde_json::{Value, json};

/// Read the hook's input from stdin; print the app's decision, if it has one.
pub fn run() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(input) = serde_json::from_str::<Value>(&input) else { return };
    if input["tool_name"] != "mcp__hal__hal" {
        return;
    }
    let Some(command) = words(&input["tool_input"]["args"]) else { return };
    let Ok((true, reply)) = crate::ask(&["hal-tool-permission".to_owned(), json!(command).to_string()]) else {
        return;
    };
    if let Some(output) = decision(&reply) {
        println!("{output}");
    }
}

/// The command's words, as the MCP server reads them (numbers and flags
/// count as words); `None` if it isn't a list of them, which the server
/// refuses anyway.
fn words(args: &Value) -> Option<Vec<String>> {
    args.as_array()?
        .iter()
        .map(|arg| match arg {
            Value::String(s) => Some(s.clone()),
            Value::Number(_) | Value::Bool(_) => Some(arg.to_string()),
            _ => None,
        })
        .collect()
}

/// The hook's output for the app's reply (`{"decision": …, "reason": …}`),
/// if it decided anything.
fn decision(reply: &str) -> Option<Value> {
    let reply: Value = serde_json::from_str(reply).ok()?;
    let decision = reply["decision"].as_str().filter(|d| matches!(*d, "allow" | "ask" | "deny"))?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": decision,
            "permissionDecisionReason": reply["reason"].as_str().unwrap_or_default(),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_words_like_the_server() {
        assert_eq!(words(&json!(["thread", "show", "ab", "--last", 5])).unwrap(), [
            "thread", "show", "ab", "--last", "5"
        ]);
        assert_eq!(words(&json!("thread list")), None);
        assert_eq!(words(&json!([{}])), None);
    }

    #[test]
    fn passes_on_the_apps_decision() {
        let out = decision(r#"{"decision":"deny","reason":"No."}"#).unwrap();
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(out["hookSpecificOutput"]["permissionDecisionReason"], "No.");
        assert!(decision(r#"{"decision":null,"reason":null}"#).is_none());
        assert!(decision(r#"{"decision":"maybe"}"#).is_none());
        assert!(decision("not json").is_none());
    }
}
