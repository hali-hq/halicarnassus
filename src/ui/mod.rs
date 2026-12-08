//! Native UI primitives the plugin host renders with. Everything above this
//! level (layouts, panels) is drawn by plugins.

#[cfg(target_os = "macos")]
pub mod backdrop;
pub mod file_view;
pub mod fonts;
pub mod icons;
pub mod markdown;
pub mod motion;
pub mod remote_image;
pub mod scrollbar;
pub mod selection;
pub mod terminal;
pub mod text_input;
pub mod theme;
pub mod thumbnail;
#[cfg(target_os = "macos")]
pub mod webview;

use std::{path::Path, time::Duration};

use gpui::{
    Context, Easing, IntoElement, ParentElement, Render, SharedString, Styled, TimedTransformation,
    Transformation, Window, div, svg,
};
use serde_json::Value;

use crate::plugins::paths::PluginPath as _;

/// A plain text tooltip, as `.tooltip(move |_, cx| cx.new(|_| Tooltip(text.clone())).into())`.
pub struct Tooltip(pub SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::border_strong())
            .text_xs()
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

/// The pulsing activity dot.
///
/// It pulses on the GPU (a timed transformation of an SVG sprite): the window
/// presents the scene it already has with the dot's alpha moved on, rather
/// than being rebuilt. Don't make it an element animation (`with_animation`):
/// that rebuilds, lays out and paints the whole window on every display
/// refresh while any dot shows, which holds up input. 30 frames a second is
/// plenty for the pulse.
pub fn spinner() -> impl IntoElement {
    svg()
        .path(icons::DOT_PATH)
        .flex_none()
        .size_2()
        .text_color(theme::accent())
        .with_timed_transformation(
            TimedTransformation::new(Duration::from_millis(1000))
                .from(Transformation::alpha(0.25))
                .to(Transformation::alpha(1.))
                .with_easing(Easing::EaseInOut)
                .alternate()
                .with_max_fps(30.),
        )
}

/// One-line description of a tool call for the work log.
pub fn tool_summary(name: &str, input: &Value, cwd: &Path) -> String {
    let s = |key: &str| input.get(key).and_then(Value::as_str);
    let path = |key: &str| s(key).map(|p| relative_path(p, cwd));
    let summary = match name {
        "Bash" => s("command").map(|c| c.lines().next().unwrap_or("").to_owned()),
        "Read" | "Write" | "Edit" | "MultiEdit" => path("file_path"),
        "LS" => path("path"),
        "NotebookEdit" => path("notebook_path"),
        "Glob" | "Grep" => s("pattern").map(|p| match path("path") {
            Some(dir) => format!("{p}  in {dir}"),
            None => p.to_owned(),
        }),
        "WebFetch" => s("url").map(str::to_owned),
        "WebSearch" => s("query").map(str::to_owned),
        "Task" | "Agent" => s("description").map(str::to_owned),
        "TodoWrite" => {
            input.get("todos").and_then(Value::as_array).map(|t| format!("{} items", t.len()))
        }
        "Skill" => s("skill").or_else(|| s("command")).map(str::to_owned),
        "ExitPlanMode" => Some("Plan ready for review".to_owned()),
        "mcp__hal__hal" => hal_command_line(input),
        _ => input.as_object().and_then(|o| {
            o.values().find_map(Value::as_str).map(|v| v.lines().next().unwrap_or("").to_owned())
        }),
    };
    let mut summary = summary.unwrap_or_default();
    if summary.chars().count() > 160 {
        summary = summary.chars().take(160).collect::<String>() + "…";
    }
    summary
}

/// The `hal` tool's input (`{"args": [...]}`) as the command it runs:
/// `hal call tasks list`, with words that need it quoted for the shell.
pub fn hal_command_line(input: &Value) -> Option<String> {
    let args = input.get("args")?.as_array()?;
    let words = args.iter().map(|arg| {
        let word = arg.as_str().map_or_else(|| arg.to_string(), str::to_owned);
        let plain = !word.is_empty()
            && word.chars().all(|c| c.is_alphanumeric() || "-_./:=@,+%{}".contains(c));
        if plain { word } else { format!("'{}'", word.replace('\'', "'\\''")) }
    });
    Some(
        std::iter::once("hal".to_owned())
            .chain(words)
            .collect::<Vec<_>>()
            .join(" ")
            .replace('\n', " "),
    )
}

/// `path` relative to `cwd` when it's inside it, with forward slashes on
/// Windows (`src/a.rs`, whichever way the agent wrote it).
fn relative_path(path: &str, cwd: &Path) -> String {
    let path = Path::new(path);
    path.strip_prefix(cwd).unwrap_or(path).plugin_path()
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
        assert_eq!(tool_summary("LS", &json!({"path": "/repo/src"}), cwd), "src");
        assert_eq!(
            tool_summary("Grep", &json!({"pattern": "foo", "path": "/repo/src"}), cwd),
            "foo  in src"
        );
        assert_eq!(
            tool_summary(
                "mcp__hal__hal",
                &json!({"args": ["thread", "send", "ab", "--queue", "it's done\nok"]}),
                cwd
            ),
            "hal thread send ab --queue 'it'\\''s done ok'"
        );
        assert_eq!(
            tool_summary("mcp__hal__hal", &json!({"args": ["keys", "{enter}", ""]}), cwd),
            "hal keys {enter} ''"
        );
    }
}
