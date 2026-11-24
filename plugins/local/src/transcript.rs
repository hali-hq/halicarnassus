//! Reading threads' transcripts: the conversation so far as chat messages
//! (the thread's transcript is the record, so nothing else is stored), a
//! thread's last entries as text for the model, and the conversation to
//! seed a Claude thread with.

use hal_sdk::{Item, json::Value};

use crate::json::{object, string};

/// Most characters of history sent with a question.
const HISTORY_CHARS: usize = 8_000;
/// Most characters of one history message.
const MESSAGE_CHARS: usize = 1_500;

/// Up to `max` items from the end of `thread`'s transcript, oldest first.
pub fn recent_items(thread: &str, max: usize) -> Vec<Item> {
    let keys = hal_sdk::host::thread_items(thread);
    let mut items: Vec<Item> = keys
        .iter()
        .rev()
        .take(max)
        .filter_map(|key| hal_sdk::host::thread_item(thread, key.id))
        .collect();
    items.reverse();
    items
}

/// The conversation before the turn now starting, as chat messages: the
/// items up to the last turn's end (what follows is this turn's message),
/// user and assistant text only, newest kept within [`HISTORY_CHARS`]. Tool
/// calls are left out: a small model reading them as text starts writing
/// them as text.
pub fn history(items: &[Item]) -> Vec<Value> {
    let end = items.iter().rposition(|i| matches!(i, Item::TurnEnd(_))).map_or(0, |ix| ix + 1);
    let mut messages: Vec<(&str, String)> = Vec::new();
    for item in &items[..end] {
        let (role, text) = match item {
            Item::User((text, _)) => ("user", strip_context(text)),
            Item::Assistant((text, _)) if !text.trim().is_empty() => ("assistant", text.clone()),
            _ => continue,
        };
        match messages.last_mut() {
            // Steps of one answer, as one message.
            Some((last, prior)) if *last == role => {
                prior.push_str("\n\n");
                prior.push_str(&text);
            }
            _ => messages.push((role, text)),
        }
    }
    let mut kept = Vec::new();
    let mut total = 0;
    for (role, text) in messages.into_iter().rev() {
        let text = cut(&text, MESSAGE_CHARS);
        total += text.len();
        if total > HISTORY_CHARS {
            break;
        }
        kept.push(object([("role", string(role)), ("content", string(&text))]));
    }
    // Start on a user message, as chat templates expect.
    while kept.last().and_then(|m| m.get("role")).and_then(Value::as_str) == Some("assistant") {
        kept.pop();
    }
    kept.reverse();
    kept
}

/// Items as lines for the model to read: `user: …`, `assistant: …`, one
/// line per tool call, newest kept within `max_chars`.
pub fn entries(items: &[Item], max_chars: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for item in items {
        let line = match item {
            Item::User((text, _)) => format!("user: {}", cut(&strip_context(text), 600)),
            Item::Assistant((text, _)) if !text.trim().is_empty() => {
                format!("assistant: {}", cut(text, 800))
            }
            Item::Tool(tool) => {
                let what = if tool.summary.is_empty() {
                    String::new()
                } else {
                    format!(" {}", tool.summary)
                };
                format!("(tool: {}{})", tool.name, cut(&what, 160))
            }
            Item::TurnEnd(end) if end.is_error => {
                format!("(turn failed: {})", end.message.clone().unwrap_or_default())
            }
            Item::Notice((text, _)) => format!("(note: {})", cut(text, 200)),
            _ => continue,
        };
        lines.push(line);
    }
    let mut kept = Vec::new();
    let mut total = 0;
    for line in lines.into_iter().rev() {
        total += line.len() + 1;
        if total > max_chars && !kept.is_empty() {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    kept.join("\n")
}

/// The first message of a Claude thread taking over: the reason, then the
/// conversation (as [`entries`]).
pub fn seed(reason: &str, model: &str, conversation: &str) -> String {
    format!(
        "A small local model ({model}) handed this conversation to you, because: {reason}\n\n\
         The conversation so far, oldest first:\n\n{conversation}\n\n\
         Pick it up from the user's last message: do what they asked."
    )
}

/// A question without the `<focused-thread …/>` line the mini-agent puts
/// in front.
fn strip_context(text: &str) -> String {
    crate::prompt::focused_thread(text).1
}

/// At most `max` bytes of `text` (on a character boundary), with "…" if cut.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text.get(..end).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::{PermissionState, ToolItem, TurnEnd};

    fn user(text: &str) -> Item {
        Item::User((text.into(), vec![]))
    }

    fn assistant(text: &str) -> Item {
        Item::Assistant((text.into(), false))
    }

    fn end() -> Item {
        Item::TurnEnd(TurnEnd {
            is_error: false,
            subtype: "success".into(),
            message: None,
            duration_ms: None,
            cost: None,
            output_tokens: None,
        })
    }

    fn tool(name: &str, summary: &str) -> Item {
        Item::Tool(ToolItem {
            id: "t".into(),
            name: name.into(),
            input: "{}".into(),
            summary: summary.into(),
            output: None,
            permission: PermissionState::None,
            permission_detail: None,
            can_always_allow: false,
            subagent: vec![],
            answers: None,
            expanded: false,
        })
    }

    #[test]
    fn history_stops_before_this_turn() {
        let items = [
            user("<focused-thread id=\"x\" />\nfirst"),
            tool("Read", "a.rs"),
            assistant("one"),
            assistant("two"),
            end(),
            user("now"),
        ];
        let history = history(&items);
        let texts: Vec<&str> =
            history.iter().filter_map(|m| m.get("content").and_then(Value::as_str)).collect();
        assert_eq!(texts, ["first", "one\n\ntwo"]);
    }

    #[test]
    fn history_keeps_the_newest() {
        let long = "x".repeat(1_400);
        let mut items = Vec::new();
        for _ in 0..20 {
            items.extend([user(&long), assistant(&long), end()]);
        }
        let history = history(&items);
        assert!(history.len() < 12, "{}", history.len());
        assert_eq!(history[0].get("role").and_then(Value::as_str), Some("user"));
    }

    #[test]
    fn entries_read_as_lines() {
        let items = [user("hi"), tool("Read", "README.md"), assistant("Hello")];
        assert_eq!(entries(&items, 1000), "user: hi\n(tool: Read README.md)\nassistant: Hello");
        assert_eq!(entries(&items, 10), "assistant: Hello");
    }

    #[test]
    fn cutting_respects_characters() {
        assert_eq!(cut("héllo", 2), "h…");
        assert_eq!(cut("abc", 5), "abc");
    }
}
