//! `hal hook send-message`: a `PreToolUse` hook for `SendMessage`, which
//! every session the app starts runs (see `session_settings`). Threads in the
//! app may message each other without asking: they're all the user's, working
//! for them. Messages to other Claude sessions get the usual permission check.
//!
//! A local session's address is its socket, named after the `claude` process
//! (`uds:/tmp/cc-socks/<pid>.sock`), and the app knows the pid of every
//! session it started, so the hook asks it (`peer-is-thread <pid>`). Anything
//! else (a session's name, an unknown address, the app not answering) gets no
//! opinion from here, which leaves the decision to Claude Code.
//!
//! To one of the app's threads, the message also gets a line on top naming the
//! sending thread (`message-header`, the same one `hal thread send` adds), so
//! the recipient knows which thread wrote it, not just which process. The
//! app reads it back off when it shows the message.

use std::io::Read as _;

use serde_json::{Value, json};

/// Read the hook's input from stdin; print an "allow" decision if the
/// recipient is one of the app's threads (with the message under the
/// sender's header), else nothing.
pub fn run() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(input) = serde_json::from_str::<Value>(&input) else { return };
    if input["tool_name"] != "SendMessage" {
        return;
    }
    let Some(pid) = input["tool_input"]["to"].as_str().and_then(socket_pid) else { return };
    if let Ok((true, _)) = crate::ask(&["peer-is-thread".to_owned(), pid.to_string()]) {
        let mut decision = json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "permissionDecisionReason": "The recipient is another Halicarnassus thread",
            }
        });
        if let Ok((true, header)) = crate::ask(&["message-header".to_owned()])
            && let Some(input) = with_header(&input["tool_input"], header.trim())
        {
            decision["hookSpecificOutput"]["updatedInput"] = input;
        }
        println!("{decision}");
    }
}

/// The tool input with `header` above its message, or `None` if there's no
/// text message to put it on (or it's there already).
fn with_header(input: &Value, header: &str) -> Option<Value> {
    let message = input.get("message")?.as_str()?;
    if header.is_empty() || message.starts_with(header) {
        return None;
    }
    let mut input = input.clone();
    input["message"] = Value::String(format!("{header}\n\n{message}"));
    Some(input)
}

/// The process id in a local session's address, `uds:<dir>/<pid>.sock`.
fn socket_pid(to: &str) -> Option<i32> {
    let path = to.trim().strip_prefix("uds:")?;
    let file = path.rsplit('/').next()?;
    file.strip_suffix(".sock")?.parse().ok().filter(|pid| *pid > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_pid_from_a_local_address() {
        assert_eq!(socket_pid("uds:/tmp/cc-socks/12096.sock"), Some(12096));
        assert_eq!(socket_pid(" uds:/tmp/cc-socks/1.sock "), Some(1));
    }

    #[test]
    fn the_header_goes_on_text_messages_once() {
        let input = json!({ "to": "uds:/tmp/cc-socks/1.sock", "message": "hi", "summary": "s" });
        let headed = with_header(&input, "[From thread 1]").unwrap();
        assert_eq!(
            headed,
            json!({ "to": "uds:/tmp/cc-socks/1.sock", "message": "[From thread 1]\n\nhi", "summary": "s" })
        );
        assert_eq!(with_header(&headed, "[From thread 1]"), None);
        // Structured messages (shutdown requests and such) are left alone.
        assert_eq!(
            with_header(&json!({ "to": "x", "message": { "type": "shutdown_request" } }), "[h]"),
            None
        );
        assert_eq!(with_header(&input, ""), None);
    }

    #[test]
    fn nothing_from_names_or_other_addresses() {
        assert_eq!(socket_pid("halicarnassus-06"), None);
        assert_eq!(socket_pid("halicarnassus-06 [3fa9c1]"), None);
        assert_eq!(socket_pid("uds:/tmp/cc-socks/abc.sock"), None);
        assert_eq!(socket_pid("uds:/tmp/cc-socks/-5.sock"), None);
        assert_eq!(socket_pid("uds:/tmp/cc-socks/0.sock"), None);
        assert_eq!(socket_pid("/tmp/cc-socks/12096.sock"), None);
        assert_eq!(socket_pid(""), None);
    }
}
