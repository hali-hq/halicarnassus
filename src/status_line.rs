//! One line that says what a thread is doing or waits on: the "At a glance"
//! palette's rows (`thread-lines`), paired devices' summaries
//! (`ThreadSummary::status_line`) and phone notifications all say it alike.
//!
//! Read from memory only: a thread's loaded items or held tail, and the
//! line its last turn left (`Thread::turn_line`). Never its transcript on
//! disk.

use std::path::Path;

use gpui::App;

use crate::{
    remote::convert::{QUESTION_TOOL, questions},
    thread::{Item, ItemKind, Thread, ToolCall},
};

/// What `thread` is doing or waits on, most pressing first: a permission
/// prompt or question, a secret request, a message that may not have gone,
/// the tool call a running turn is on, or what its last turn asked or said.
pub fn line(thread: &Thread, cx: &App) -> Option<String> {
    if let Some((_, tool)) = thread.pending_prompts().next() {
        return Some(prompt(tool, &thread.cwd));
    }
    if thread.secret_requests > 0
        && let Some(request) = crate::secrets::requests_for(&thread.id, cx).into_iter().next()
    {
        return Some(one_line(&format!("Wants secret {}: {}", request.name, request.why)));
    }
    if thread.has_unconfirmed() {
        return Some("A message may not have been delivered".to_owned());
    }
    if thread.is_running() {
        return running(thread.held_tail().0, &thread.cwd);
    }
    thread.turn_line().map(str::to_owned)
}

/// A permission prompt or question waiting on the user: the question's
/// first line, or the tool and what it would do ("Bash: cargo test").
pub fn prompt(tool: &ToolCall, cwd: &Path) -> String {
    let body = if tool.name == QUESTION_TOOL {
        questions(&tool.input)
            .first()
            .map_or_else(|| "A question for you.".into(), |q| q.question.clone())
    } else {
        call(tool, cwd)
    };
    one_line(&body)
}

/// A tool call in a few words: "Bash: cargo test".
fn call(tool: &ToolCall, cwd: &Path) -> String {
    let summary = crate::ui::tool_summary(&tool.name, &tool.input, cwd);
    if summary.is_empty() {
        format!("Wants to use {}.", tool.name)
    } else {
        format!("{}: {summary}", tool.name)
    }
}

/// The running turn's latest tool call in `items` (the thread's end), back
/// to the previous turn's end.
fn running(items: &[Item], cwd: &Path) -> Option<String> {
    items.iter().rev().take_while(|item| !matches!(item.kind, ItemKind::TurnEnd { .. })).find_map(
        |item| match &item.kind {
            ItemKind::Tool(tool) => Some(one_line(&call(tool, cwd))),
            _ => None,
        },
    )
}

/// The question an agent's message `item` ends on, if it asks one.
pub fn question(item: &Item) -> Option<String> {
    match &item.kind {
        ItemKind::Assistant { text, .. } => crate::asks::question(text).map(str::to_owned),
        _ => None,
    }
}

/// Why a turn failed, if it did: its result's error, or the last error
/// notice in `turn` (its items).
pub fn failure(turn: &[Item]) -> Option<String> {
    turn.iter().rev().find_map(|i| match &i.kind {
        ItemKind::TurnEnd { result, .. }
            if crate::remote::convert::turn_outcome(result.is_error, &result.subtype).0 =>
        {
            Some(result.result.clone().unwrap_or_else(|| result.subtype.clone()))
        }
        ItemKind::Notice { text, error: true, .. } => Some(text.clone()),
        _ => None,
    })
}

/// What a turn that just ended leaves to show (`Thread::turn_line`): why
/// it failed, else the question it ended on (`asked`, its item), else the
/// last sentence of its last reply, as the phone's notification tells it.
/// `turn`: the turn's items, its end included.
pub fn ended(turn: &[Item], asked: Option<&Item>) -> Option<String> {
    if let Some(error) = failure(turn) {
        return Some(one_line(&error));
    }
    if let Some(question) = asked.and_then(question) {
        return Some(one_line(&question));
    }
    let reply = turn.iter().rev().find_map(|item| match &item.kind {
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })?;
    Some(one_line(last_sentence(crate::asks::last_line(reply))))
}

/// The last sentence of `line`: what follows its last ". ", "! " or "? ".
fn last_sentence(line: &str) -> &str {
    let body = line.trim_end();
    let head = body.trim_end_matches(['.', '!', '?']);
    let cut = head
        .char_indices()
        .rev()
        .find(|&(at, c)| c == ' ' && head.get(..at).is_some_and(|h| h.ends_with(['.', '!', '?'])));
    cut.and_then(|(at, _)| body.get(at..)).map_or(body, str::trim_start)
}

/// A line: whitespace folded, cut short.
pub fn one_line(text: &str) -> String {
    const MAX: usize = 240;
    let folded: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= MAX {
        return folded;
    }
    let mut cut: String = folded.chars().take(MAX - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
#[path = "status_line_tests.rs"]
mod tests;
