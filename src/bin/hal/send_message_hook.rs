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

use std::io::Read as _;

use serde_json::{Value, json};

/// Read the hook's input from stdin; print an "allow" decision if the
/// recipient is one of the app's threads, else nothing.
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
        let decision = json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "permissionDecisionReason": "The recipient is another Halicarnassus thread",
            }
        });
        println!("{decision}");
    }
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
