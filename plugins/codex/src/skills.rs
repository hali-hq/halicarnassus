//! Codex resolves an explicit skill by name and by its SKILL.md path.
use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{SlashCommand, host, json::Value};

use crate::rpc::{object, str_field, string};

pub fn roots(directory: &str) -> Value {
    object([("extraRoots", Value::Array(vec![string(&format!("{directory}/skills"))]))])
}

pub fn list(cwd: &str) -> Value {
    object([("cwds", Value::Array(vec![string(cwd)]))])
}

pub fn catalog(cwd: &str, result: &Value) -> (Vec<SlashCommand>, BTreeMap<String, String>) {
    let mut paths = BTreeMap::new();
    let mut commands = Vec::new();
    for entry in result.get("data").and_then(Value::as_array).into_iter().flatten() {
        if entry.get("cwd").and_then(Value::as_str) != Some(cwd) {
            continue;
        }
        for skill in entry.get("skills").and_then(Value::as_array).into_iter().flatten() {
            if skill.get("enabled") != Some(&Value::Bool(true)) {
                continue;
            }
            let (Some(name), Some(path)) = (str_field(skill, "name"), str_field(skill, "path"))
            else {
                continue;
            };
            if paths.contains_key(&name) {
                continue;
            }
            paths.insert(name.clone(), path);
            commands.push(SlashCommand {
                name,
                description: str_field(skill, "description").unwrap_or_default(),
                argument_hint: String::new(),
            });
        }
    }
    (commands, paths)
}

pub fn publish(cwd: &str, result: &Value) -> BTreeMap<String, String> {
    let (commands, paths) = catalog(cwd, result);
    if let Err(e) =
        host::agent_project_commands(cwd, &commands, &paths.keys().cloned().collect::<Vec<_>>())
    {
        host::log(&format!("[codex] project skills: {e}"));
    }
    paths
}

pub fn with_mentions(input: Value, paths: &BTreeMap<String, String>) -> Value {
    let Value::Array(mut blocks) = input else { return input };
    let mut mentions = BTreeSet::new();
    for block in &blocks {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        for word in block.get("text").and_then(Value::as_str).unwrap_or_default().split_whitespace()
        {
            // The composer inserts /name for a selected skill. Accept Codex's native $name too.
            if let Some(name) = word.strip_prefix('/').or_else(|| word.strip_prefix('$'))
                && let Some(path) = paths.get(name)
            {
                mentions.insert((name.to_owned(), path));
            }
        }
    }
    blocks.extend(mentions.into_iter().map(|(name, path)| {
        object([("type", string("skill")), ("name", string(&name)), ("path", string(path))])
    }));
    Value::Array(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_use_only_enabled_skills_for_this_cwd() {
        let list = Value::parse(r#"{"data":[{"cwd":"/p","skills":[{"name":"tasks","path":"/a/SKILL.md","enabled":true,"description":"Track work"},{"name":"hidden","path":"/b","enabled":false}]},{"cwd":"/q","skills":[{"name":"other","path":"/c","enabled":true}]}]}"#).unwrap();
        let (commands, paths) = catalog("/p", &list);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].description, "Track work");
        let input =
            Value::parse(r#"[{"type":"text","text":"Use /tasks $tasks /hidden $other"}]"#).unwrap();
        let out = with_mentions(input, &paths);
        assert_eq!(out.as_array().unwrap().len(), 2);
        assert_eq!(
            out.as_array().unwrap()[1],
            object([
                ("type", string("skill")),
                ("name", string("tasks")),
                ("path", string("/a/SKILL.md"))
            ])
        );
    }
}
