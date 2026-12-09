//! Claude Code's package manifest, CLI hooks and MCP configuration for Hal.
use crate::{
    plugins::{
        hal_rules,
        skill::{cli_path, quote},
    },
    thread::PermissionRules,
};

pub(crate) fn manifest() -> String {
    format!(
        "{{\n  \"name\": \"halicarnassus\",\n  \"version\": {:?},\n  \"description\": \"Change the \
         Halicarnassus app from inside it: create and customize its plugins.\"\n}}\n",
        env!("CARGO_PKG_VERSION")
    )
}

/// Permission rules for this install's `hal`, written exactly as the skill
/// tells Claude to run it (same path, same quoting), so they match wherever
/// the app was launched from.
fn hal_permission_rules() -> Vec<String> {
    let hal = quote(&cli_path());
    hal_rules::PREAPPROVED.iter().map(|command| format!("Bash({hal} {command}:*)")).collect()
}

/// `--settings` for a session: allow the pre-approved `hal` commands, let it
/// message the app's other threads without asking (`hal hook send-message`
/// says "allow" for those and nothing otherwise, so messages to other Claude
/// sessions still get the usual check), and have the app decide about each
/// call of the `hal` tool by its command (`hal hook hal-tool`; see
/// [`hal_rules`]), and send thinking summaries (without
/// `showThinkingSummaries`, Claude Code leaves a thinking block's text out).
/// A thread's own `rules` (from the plugin that started it) go on top, with
/// its rules for `hal` commands written for the CLI too
/// ([`hal_rules::for_claude`]): Claude Code merges them with the user's
/// settings, and a deny wins over any allow.
pub fn session_settings(rules: &PermissionRules) -> String {
    let hal = quote(&cli_path());
    let hook = |name: &str| serde_json::json!([{ "type": "command", "command": format!("{hal} hook {name}"), "timeout": 10 }]);
    let mut allow = hal_permission_rules();
    allow.extend(hal_rules::for_claude(&rules.allow, &hal));
    let mut permissions = serde_json::json!({ "allow": allow });
    if !rules.deny.is_empty() {
        permissions["deny"] = serde_json::json!(hal_rules::for_claude(&rules.deny, &hal));
    }
    if !rules.ask.is_empty() {
        permissions["ask"] = serde_json::json!(hal_rules::for_claude(&rules.ask, &hal));
    }
    serde_json::json!({
        "permissions": permissions,
        "showThinkingSummaries": true,
        "hooks": {
            "PreToolUse": [
                { "matcher": "SendMessage", "hooks": hook("send-message") },
                { "matcher": hal_rules::TOOL, "hooks": hook("hal-tool") },
            ],
        },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_rules_cover_routine_commands_only() {
        let rules = hal_permission_rules();
        let has = |command: &str| rules.iter().any(|r| r.ends_with(&format!(" {command}:*)")));
        for command in ["restart", "build", "ui", "click", "keys", "status", "views"] {
            assert!(has(command), "{command} should be pre-approved");
        }
        for command in
            ["grant", "revoke", "reset", "merge", "place", "layout", "new", "customize", "open"]
        {
            assert!(!has(command), "{command} must still ask");
        }
        assert!(rules.iter().all(|r| r.starts_with("Bash(") && r.contains(&quote(&cli_path()))));
    }

    #[test]
    fn sessions_get_the_tool_hook_and_rules_for_hal_commands_cover_the_cli() {
        let rules =
            PermissionRules { deny: vec!["hal(thread send)".into()], ..PermissionRules::default() };
        let settings: serde_json::Value = serde_json::from_str(&session_settings(&rules)).unwrap();
        assert_eq!(settings["showThinkingSummaries"], true);
        let hooks = settings["hooks"]["PreToolUse"].as_array().unwrap();
        let tool = hooks.iter().find(|h| h["matcher"] == hal_rules::TOOL).unwrap();
        assert!(tool["hooks"][0]["command"].as_str().unwrap().ends_with(" hook hal-tool"));
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny.len(), 1);
        assert!(deny[0].as_str().unwrap().ends_with(" thread send:*)"));
        assert!(deny[0].as_str().unwrap().starts_with("Bash("));
    }
}
