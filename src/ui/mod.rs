//! Native UI primitives the plugin host renders with. Everything above this
//! level (layouts, panels) is drawn by plugins.

#[cfg(target_os = "macos")]
pub mod backdrop;
pub mod file_view;
pub mod icons;
pub mod markdown;
pub mod selection;
pub mod terminal;
pub mod text_input;
pub mod theme;

use std::{path::Path, time::Duration};

use gpui::{Animation, AnimationExt, IntoElement, Styled, div, pulsating_between};
use serde_json::Value;

/// The pulsing activity dot.
pub fn spinner(id: impl Into<gpui::ElementId>) -> impl IntoElement {
    div()
        .size_2()
        .rounded_full()
        .bg(theme::accent())
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1000))
                .repeat()
                .with_easing(pulsating_between(0.25, 1.)),
            |d, delta| d.opacity(delta),
        )
}

/// One-line description of a tool call for the work log.
pub fn tool_summary(name: &str, input: &Value, cwd: &Path) -> String {
    let s = |key: &str| input.get(key).and_then(Value::as_str);
    let path = |key: &str| s(key).map(|p| relative_path(p, cwd));
    let summary = match name {
        "Bash" => s("command").map(|c| c.lines().next().unwrap_or("").to_owned()),
        "Read" | "Write" | "Edit" | "MultiEdit" => path("file_path"),
        "NotebookEdit" => path("notebook_path"),
        "Glob" | "Grep" => s("pattern").map(|p| match path("path") {
            Some(dir) => format!("{p}  in {dir}"),
            None => p.to_owned(),
        }),
        "WebFetch" => s("url").map(str::to_owned),
        "WebSearch" => s("query").map(str::to_owned),
        "Task" | "Agent" => s("description").map(str::to_owned),
        "TodoWrite" => input
            .get("todos")
            .and_then(Value::as_array)
            .map(|t| format!("{} items", t.len())),
        "Skill" => s("skill").or(s("command")).map(str::to_owned),
        "ExitPlanMode" => Some("Plan ready for review".to_owned()),
        _ => input.as_object().and_then(|o| {
            o.values()
                .find_map(Value::as_str)
                .map(|v| v.lines().next().unwrap_or("").to_owned())
        }),
    };
    let mut summary = summary.unwrap_or_default();
    if summary.chars().count() > 160 {
        summary = summary.chars().take(160).collect::<String>() + "…";
    }
    summary
}

fn relative_path(path: &str, cwd: &Path) -> String {
    Path::new(path)
        .strip_prefix(cwd)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summarizes_tools() {
        let cwd = Path::new("/repo");
        assert_eq!(tool_summary("Bash", &json!({"command": "ls -la\necho"}), cwd), "ls -la");
        assert_eq!(tool_summary("Read", &json!({"file_path": "/repo/src/a.rs"}), cwd), "src/a.rs");
        assert_eq!(tool_summary("Grep", &json!({"pattern": "foo", "path": "/repo/src"}), cwd), "foo  in src");
    }
}
