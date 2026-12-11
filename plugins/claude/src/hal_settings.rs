//! What a session gets from the app: its `--settings` (permission rules for
//! the `hal` CLI and the thread, the `hal hook` hooks, thinking summaries)
//! and the skills package's manifest. The app used to send the settings
//! (`HalTools::claude_settings`, deprecated); they're built here from the
//! rest of [`HalTools`] now, to the same JSON (the host's
//! `src/claude/integration.rs` and this crate's `tests/hal-settings.json`).

use std::collections::BTreeMap;

use hal_sdk::{agent::HalTools, json::Value};

use crate::protocol::object;

/// The `hal` tool as Claude Code names it (server `hal`, tool `hal`).
const TOOL: &str = "mcp__hal__hal";

/// The skills package's `.claude-plugin/plugin.json`, which the launch script
/// writes into the app's skills folder (`HalTools::skills_dir`) before
/// `claude` reads it as `--plugin-dir`. No `'`: it goes in single quotes.
pub const MANIFEST: &str = concat!(
    "{\n  \"name\": \"halicarnassus\",\n  \"version\": \"",
    env!("CARGO_PKG_VERSION"),
    "\",\n  \"description\": \"Change the Halicarnassus app from inside it: create and \
     customize its plugins.\"\n}"
);

/// `--settings` for a session: allow the pre-approved `hal` commands, let it
/// message the app's other threads without asking (`hal hook send-message`),
/// have the app decide about each call of the `hal` tool by its command
/// (`hal hook hal-tool`), and send thinking summaries (without
/// `showThinkingSummaries`, Claude Code leaves a thinking block's text out).
/// The thread's own rules go on top, its rules for `hal` commands written
/// for the CLI too ([`for_claude`]): Claude Code merges them with the user's
/// settings, and a deny wins over any allow. `None` without a `hal` CLI to
/// point at.
///
/// An older app sends no pre-approved commands: its own settings
/// (`claude_settings`) are used then, so its `hal` CLI calls don't all ask.
pub fn session_settings(tools: &HalTools) -> Option<String> {
    #[allow(deprecated, reason = "read only from an older app, which sends no preapproved list")]
    if tools.preapproved.is_empty()
        && let Some(settings) = &tools.claude_settings
    {
        return Some(settings.clone());
    }
    if tools.mcp.command.is_empty() {
        return None;
    }
    let hal = quote(&tools.mcp.command);
    let strings = |list: Vec<String>| Value::Array(list.into_iter().map(Value::String).collect());
    let mut allow: Vec<String> =
        tools.preapproved.iter().map(|command| format!("Bash({hal} {command}:*)")).collect();
    allow.extend(for_claude(&tools.rules.allow, &hal));
    let mut permissions = BTreeMap::from([("allow".to_owned(), strings(allow))]);
    for (name, rules) in [("deny", &tools.rules.deny), ("ask", &tools.rules.ask)] {
        if !rules.is_empty() {
            permissions.insert(name.to_owned(), strings(for_claude(rules, &hal)));
        }
    }
    let hook = |matcher: &str, name: &str| {
        let command = object([
            ("type", Value::String("command".into())),
            ("command", Value::String(format!("{hal} hook {name}"))),
            ("timeout", Value::Number(10.)),
        ]);
        object([
            ("matcher", Value::String(matcher.to_owned())),
            ("hooks", Value::Array(vec![command])),
        ])
    };
    let hooks = object([(
        "PreToolUse",
        Value::Array(vec![hook("SendMessage", "send-message"), hook(TOOL, "hal-tool")]),
    )]);
    let settings = object([
        ("permissions", Value::Object(permissions)),
        ("showThinkingSummaries", Value::Bool(true)),
        ("hooks", hooks),
    ]);
    Some(settings.to_string())
}

/// A path as the shell takes it: as it is when it's plain, else in single
/// quotes (as the app's skill writes it, so rules match what Claude runs).
fn quote(path: &str) -> String {
    if path.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:".contains(c)) {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// A thread's rules as Claude Code should see them: `hal(…)` rules (and
/// `mcp__hal__hal(…)`) become `Bash` rules for the CLI at `hal`, and
/// `Bash(hal …)` rules get a twin with that path, so they hold for the CLI
/// however it's run. Other rules pass through.
fn for_claude(rules: &[String], hal: &str) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        let trimmed = rule.trim();
        let inner = if trimmed == "hal" || trimmed == TOOL {
            Some("")
        } else {
            ["hal(", "mcp__hal__hal("]
                .iter()
                .find_map(|prefix| trimmed.strip_prefix(prefix))
                .and_then(|rest| rest.strip_suffix(')'))
        };
        match inner.map(wildcard) {
            Some((words, _)) if words.is_empty() => {
                out.push(TOOL.to_owned());
                out.push(format!("Bash({hal}:*)"));
            }
            Some((words, star)) => {
                out.push(format!("Bash({hal} {}{star})", words.join(" ")));
            }
            None => {
                out.push(rule.clone());
                if let Some(rest) = trimmed.strip_prefix("Bash(hal ")
                    && hal != "hal"
                {
                    out.push(format!("Bash({hal} {rest}"));
                }
            }
        }
    }
    out.dedup();
    out
}

/// A `hal(…)` rule's words, and the wildcard its `Bash` twin ends with: `*`
/// for a `*` right after the last word (`thread se*`: that word may go on),
/// else `:*` (commands starting with the words).
fn wildcard(inner: &str) -> (Vec<&str>, &'static str) {
    let inner = inner.trim();
    let (text, star) = match inner.strip_suffix(":*").or_else(|| inner.strip_suffix(" *")) {
        Some(prefix) => (prefix, ":*"),
        None => inner.strip_suffix('*').map_or((inner, ":*"), |prefix| (prefix, "*")),
    };
    (text.split_whitespace().collect(), star)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::{
        agent::{McpServer, Rules},
        json::Persist,
    };

    fn tools(command: &str, rules: Rules, preapproved: Vec<String>) -> HalTools {
        HalTools {
            mcp: McpServer { name: "hal".into(), command: command.into(), ..McpServer::default() },
            rules,
            preapproved,
            ..HalTools::default()
        }
    }

    /// The host wrote these with its own settings (`integration.rs`), as the
    /// app sent them in `claude_settings`: a thread with no rules, and one
    /// with allow, deny and ask rules.
    #[test]
    fn settings_match_what_the_app_sent() {
        let fixture = Value::parse(include_str!("../tests/hal-settings.json")).unwrap();
        let hal = fixture.get("hal").and_then(Value::as_str).unwrap();
        let preapproved = Vec::<String>::from_json(fixture.get("preapproved").unwrap()).unwrap();
        assert!(preapproved.iter().any(|c| c == "thread list"));
        let cases = fixture.get("cases").and_then(Value::as_array).unwrap();
        assert_eq!(cases.len(), 2);
        for case in cases {
            let rules = Rules::from_json(case.get("rules").unwrap()).unwrap();
            let built = session_settings(&tools(hal, rules.clone(), preapproved.clone())).unwrap();
            assert_eq!(&Value::parse(&built).unwrap(), case.get("settings").unwrap(), "{rules:?}");
        }
    }

    #[test]
    fn an_older_app_s_settings_are_used_as_it_sent_them() {
        let mut old = tools("/bin/hal", Rules::default(), Vec::new());
        #[allow(deprecated, reason = "what an older app sends")]
        {
            old.claude_settings = Some(r#"{"permissions":{"allow":["x"]}}"#.into());
        }
        assert_eq!(session_settings(&old).as_deref(), Some(r#"{"permissions":{"allow":["x"]}}"#));
        // A current app sends both: the list wins, and the old settings go unread.
        let mut both = old;
        both.preapproved = vec!["whoami".into()];
        let built = session_settings(&both).unwrap();
        assert!(built.contains("Bash(/bin/hal whoami:*)"), "{built}");
    }

    #[test]
    fn without_either_no_hal_command_is_preapproved() {
        let built = session_settings(&tools("/bin/hal", Rules::default(), Vec::new())).unwrap();
        let settings = Value::parse(&built).unwrap();
        let allow = settings.get("permissions").and_then(|p| p.get("allow")).unwrap();
        assert_eq!(allow.as_array().map(Vec::len), Some(0));
        // The hooks don't depend on it.
        let hooks = settings.get("hooks").and_then(|h| h.get("PreToolUse")).unwrap();
        assert_eq!(hooks.as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn no_cli_no_settings() {
        assert_eq!(session_settings(&HalTools::default()), None);
    }

    #[test]
    fn the_manifest_is_the_one_the_app_wrote() {
        let manifest = Value::parse(MANIFEST).unwrap();
        assert_eq!(manifest.get("name").and_then(Value::as_str), Some("halicarnassus"));
        assert!(!MANIFEST.contains('\''), "it goes in single quotes");
        assert!(MANIFEST.contains("\n  \"version\": \""), "{MANIFEST}");
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        assert_eq!(quote("/A/hal"), "/A/hal");
        assert_eq!(quote("/My Apps/hal"), "'/My Apps/hal'");
        assert_eq!(quote("/it's/hal"), "'/it'\\''s/hal'");
    }
}
