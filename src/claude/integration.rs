//! Claude Code's skills manifest, CLI hooks and permission rules for Hal, as the deprecated
//! `HalTools::claude_settings` (an older `hal.claude` reads it; the current
//! one builds the same settings itself, `plugins/claude/src/hal_settings.rs`).
use crate::{
    plugins::{
        hal_rules,
        skill::{cli_path, quote},
    },
    thread::PermissionRules,
};

/// The skills folder's `.claude-plugin/plugin.json`. `hal.claude` writes the
/// same bytes as it launches (`hal_settings::MANIFEST`); the host writes it
/// too, for an older `hal.claude`. Remove with `claude_settings`.
pub(crate) fn manifest() -> String {
    format!(
        "{{\n  \"name\": \"halicarnassus\",\n  \"version\": {:?},\n  \"description\": \"Change the \
         Halicarnassus app from inside it: create and customize its plugins.\"\n}}\n",
        env!("CARGO_PKG_VERSION")
    )
}

/// Permission rules for `hal` (the CLI's path, quoted as the skill tells
/// Claude to run it), so they match wherever the app was launched from.
fn hal_permission_rules(hal: &str) -> Vec<String> {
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
    settings_for(rules, &quote(&cli_path()))
}

/// [`session_settings`] for the CLI at `hal` (quoted for the shell).
fn settings_for(rules: &PermissionRules, hal: &str) -> String {
    let hook = |name: &str| serde_json::json!([{ "type": "command", "command": format!("{hal} hook {name}"), "timeout": 10 }]);
    let mut allow = hal_permission_rules(hal);
    allow.extend(hal_rules::for_claude(&rules.allow, hal));
    let mut permissions = serde_json::json!({ "allow": allow });
    if !rules.deny.is_empty() {
        permissions["deny"] = serde_json::json!(hal_rules::for_claude(&rules.deny, hal));
    }
    if !rules.ask.is_empty() {
        permissions["ask"] = serde_json::json!(hal_rules::for_claude(&rules.ask, hal));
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
        let hal = quote(&cli_path());
        let rules = hal_permission_rules(&hal);
        let has = |command: &str| rules.iter().any(|r| r.ends_with(&format!(" {command}:*)")));
        for command in ["restart", "build", "ui", "click", "keys", "status", "views"] {
            assert!(has(command), "{command} should be pre-approved");
        }
        for command in
            ["grant", "revoke", "reset", "merge", "place", "layout", "new", "customize", "open"]
        {
            assert!(!has(command), "{command} must still ask");
        }
        assert!(rules.iter().all(|r| r.starts_with("Bash(") && r.contains(&hal)));
    }

    /// `hal.claude` builds these settings itself now; its test reads the
    /// same file and must come to the same JSON. A thread with no rules of
    /// its own, and one with allow, deny and ask rules (`hal(…)` ones
    /// among them), for a CLI path that needs quoting.
    #[test]
    fn the_claude_plugin_fixture_matches() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("plugins/claude/tests/hal-settings.json");
        let hal = "/Applications/Hal App.app/Contents/MacOS/hal";
        let own = |list: &[&str]| list.iter().map(|r| (*r).to_owned()).collect();
        let cases = [
            PermissionRules::default(),
            PermissionRules {
                allow: own(&[
                    "hal(thread send)",
                    "Bash(hal merge:*)",
                    "Read",
                    "Read",
                    "mcp__hal__hal",
                    "hal(x:*)",
                    "hal()",
                    "hal(*)",
                    "Bash(hal whoami)",
                    "  hal( thread   show )  ",
                    "hal(thread send)",
                ]),
                deny: own(&["hal", "Bash(git push:*)"]),
                ask: own(&["mcp__hal__hal(grant)", "hal(thread se*)"]),
            },
        ];
        let fixture = serde_json::json!({
            "hal": hal,
            "preapproved": hal_rules::PREAPPROVED,
            "cases": cases.iter().map(|rules| serde_json::json!({
                "rules": rules,
                "settings": serde_json::from_str::<serde_json::Value>(
                    &settings_for(rules, &quote(std::path::Path::new(hal))),
                ).unwrap(),
            })).collect::<Vec<_>>(),
        });
        if std::env::var_os("HAL_WRITE_FIXTURES").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&fixture).unwrap() + "\n").unwrap();
            return;
        }
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(fixture, on_disk, "run with HAL_WRITE_FIXTURES=1 if that's on purpose");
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
