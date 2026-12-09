//! A tool's input read as the Mac's row reads it: a Bash command as
//! `$ cmd`, an edit as a red and green diff, a written file as its text, a
//! to-do list as a checklist, a plan as markdown. Read by the fields' shape,
//! not the tool's name alone: Codex's `Edit` carries a unified diff, and an
//! approval may name only the file. Anything else, or anything that doesn't
//! parse (cut short, still streaming), shows its source: `None`.
//!
//! The same reading draws the row's box and the full-screen viewer, which
//! reads the whole input it fetched with [`read_tool_input`].

use hal_remote_proto as proto;
use serde_json::Value;

use crate::markdown::{self, MdBlock};

/// How a tool's input reads.
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum InputView {
    /// Lines in a code font, each coloured by its kind: a command, a diff,
    /// a file's text. `preview` is what the row's box shows: each run of
    /// one kind (an edit's old side, its new side, a file) cut at 40 lines,
    /// as the Mac's row does, with a [`LineKind::More`] line where it's cut.
    Lines { lines: Vec<InputLine>, preview: Vec<InputLine> },
    /// A to-do list.
    Todos { items: Vec<TodoView> },
    /// A plan, as markdown.
    Plan { blocks: Vec<MdBlock> },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct InputLine {
    pub text: String,
    pub kind: LineKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LineKind {
    /// A file's text, or a diff's unchanged line.
    Plain,
    /// A shell command (`$ cargo test`): the normal text colour.
    Command,
    Added,
    Removed,
    /// A diff's file or hunk header (`--- a/x`, `@@ -1 +1 @@`): dim.
    Header,
    /// Space between two edits of one call.
    Gap,
    /// In a preview: `text` more lines of the run above aren't shown.
    More,
}

/// Lines of one kind a row's box shows before "… N more lines", as on the Mac.
const PREVIEW_LINES: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TodoView {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
}

/// How the input `input` (JSON text) of a call of `name` reads: for the
/// whole input the viewer fetched. `None`: show it as it is. Slow for a big
/// one: call it off the main thread.
#[uniffi::export]
pub fn read_tool_input(name: String, input: String) -> Option<InputView> {
    read(&name, &serde_json::from_str::<Value>(&input).ok()?)
}

/// How `input` of a call of `name` reads, or `None` for none of the
/// shapes this knows.
pub(crate) fn read(name: &str, input: &Value) -> Option<InputView> {
    let s = |key: &str| input.get(key).and_then(Value::as_str);
    let lines = |lines: Vec<InputLine>| InputView::Lines { preview: preview(&lines), lines };
    match name {
        "Bash" => s("command")
            .map(|command| lines(text_lines(&format!("$ {command}"), LineKind::Command))),
        "Edit" => match (s("diff"), s("old_string"), s("new_string")) {
            (Some(diff), _, _) if !diff.trim().is_empty() => Some(lines(unified_diff(diff))),
            (_, Some(old), Some(new)) => Some(lines(edit_diff(old, new))),
            _ => None,
        },
        "MultiEdit" => input.get("edits").and_then(Value::as_array).and_then(|edits| {
            let mut out = Vec::new();
            for edit in edits {
                let field = |k: &str| edit.get(k).and_then(Value::as_str);
                if !out.is_empty() {
                    out.push(InputLine { text: String::new(), kind: LineKind::Gap });
                }
                out.extend(edit_diff(field("old_string")?, field("new_string")?));
            }
            Some(lines(out))
        }),
        "Write" => s("content").map(|content| lines(text_lines(content, LineKind::Plain))),
        "TodoWrite" => input.get("todos").and_then(Value::as_array).and_then(|todos| {
            let items = todos.iter().map(|todo| {
                let field = |k: &str| todo.get(k).and_then(Value::as_str);
                let status = match field("status") {
                    Some("completed") => TodoStatus::Done,
                    Some("in_progress") => TodoStatus::InProgress,
                    _ => TodoStatus::Pending,
                };
                Some(TodoView { text: field("content")?.to_owned(), status })
            });
            Some(InputView::Todos { items: items.collect::<Option<_>>()? })
        }),
        "ExitPlanMode" => s("plan")
            .map(|plan| InputView::Plan { blocks: markdown::parse_linking(plan, &[], &[]) }),
        _ => None,
    }
}

/// `lines` with each run of one kind cut at [`PREVIEW_LINES`].
fn preview(lines: &[InputLine]) -> Vec<InputLine> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let kind = lines[start].kind;
        let run = lines[start..].iter().take_while(|line| line.kind == kind).count();
        out.extend_from_slice(&lines[start..start + run.min(PREVIEW_LINES)]);
        if run > PREVIEW_LINES {
            out.push(InputLine { text: (run - PREVIEW_LINES).to_string(), kind: LineKind::More });
        }
        start += run;
    }
    out
}

fn text_lines(text: &str, kind: LineKind) -> Vec<InputLine> {
    text.lines().map(|line| InputLine { text: line.to_owned(), kind }).collect()
}

/// An edit's old text as removed lines and its new text as added ones, as
/// the Mac's row draws them.
fn edit_diff(old: &str, new: &str) -> Vec<InputLine> {
    let removed = old.lines().map(|line| (format!("- {line}"), LineKind::Removed));
    let added = new.lines().map(|line| (format!("+ {line}"), LineKind::Added));
    removed.chain(added).map(|(text, kind)| InputLine { text, kind }).collect()
}

/// A unified diff's lines by kind. Outside a hunk every line is a header
/// (`diff --git`, `--- a/x`, `+++ b/x`); a `---` line followed by `+++`
/// starts the next file's.
fn unified_diff(diff: &str) -> Vec<InputLine> {
    let all: Vec<&str> = diff.lines().collect();
    // No hunk at all: a new file's text, as Codex sends one.
    if !all.iter().any(|line| line.starts_with("@@")) {
        return text_lines(diff, LineKind::Plain);
    }
    let mut in_hunk = false;
    let mut out = Vec::with_capacity(all.len());
    for (i, line) in all.iter().enumerate() {
        let next_is_new = all.get(i + 1).is_some_and(|next| next.starts_with("+++ "));
        if line.starts_with("diff ") || (line.starts_with("--- ") && next_is_new) {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
            out.push(InputLine { text: (*line).to_owned(), kind: LineKind::Header });
            continue;
        }
        let kind = match line.as_bytes().first() {
            _ if !in_hunk => LineKind::Header,
            Some(b'+') => LineKind::Added,
            Some(b'-') => LineKind::Removed,
            _ => LineKind::Plain,
        };
        out.push(InputLine { text: (*line).to_owned(), kind });
    }
    out
}

/// A step of a subagent's work, as the open row lists them.
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum SubStepView {
    /// What it said, as markdown (its first 12 lines, as on the Mac).
    Text { blocks: Vec<MdBlock> },
    /// A tool it called: `title` (its name, or a `hal` call's title) and
    /// `detail` (its summary).
    Tool { title: String, detail: String, status: StepStatus },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum StepStatus {
    Running,
    Done,
    Failed,
}

/// The steps in a subagent's steps detail ([`crate::DetailPart::SubSteps`],
/// a JSON list), or `None` when it doesn't parse (the Mac cut it short at
/// its limit): then show it as text.
#[uniffi::export]
pub fn read_sub_steps(json: String) -> Option<Vec<SubStepView>> {
    let steps: Vec<proto::SubStep> = serde_json::from_str(&json).ok()?;
    Some(steps.into_iter().filter_map(step_view).collect())
}

fn step_view(step: proto::SubStep) -> Option<SubStepView> {
    Some(match step {
        proto::SubStep::Text { text } => {
            let first: Vec<&str> = text.trim().lines().take(12).collect();
            SubStepView::Text { blocks: markdown::parse_linking(&first.join("\n"), &[], &[]) }
        }
        proto::SubStep::Tool { name, summary, status, .. } => {
            let status = match status {
                proto::SubStepStatus::Running => StepStatus::Running,
                proto::SubStepStatus::Failed => StepStatus::Failed,
                proto::SubStepStatus::Done | proto::SubStepStatus::Unknown => StepStatus::Done,
            };
            let (title, detail) = if name == hal_call::TOOL {
                let call = hal_call::describe(&hal_call::words_from_summary(&summary), &|_| None);
                (call.title, call.detail)
            } else {
                (name, summary)
            };
            SubStepView::Tool { title, detail, status }
        }
        proto::SubStep::Unknown => return None,
    })
}

#[cfg(test)]
#[path = "tool_input_tests.rs"]
mod tests;
