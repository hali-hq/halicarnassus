//! Handing a thread over to another provider (see [`Thread::set_model`]).
//!
//! A session belongs to the provider that runs it: nothing else can resume
//! it. So when the user picks another provider's model for a thread that
//! has started, the old session ends and is kept as a [`PastSession`] (forks
//! from its part of the conversation go back to it), and the next message
//! starts a new session on the new provider. That message carries a
//! [`recap`] of the transcript so far, as an extra text block ahead of it,
//! so the new agent knows what was said and done. It's sent once and then
//! lives in the new provider's own session.
//!
//! [`Thread::set_model`]: super::Thread::set_model

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Item, ItemKind, ToolCall};

/// The preferred provider a thread's first message waits for, while it
/// starts: the thread runs on it once it's ready, and on another only if it
/// turns out to be unavailable (`agent::plugins::awaited_binding`, #440).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitedBinding {
    pub provider: String,
    /// The preference's model, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The account saved with the preference, for a provider with
    /// accounts (docs/design/provider-accounts.md §2): `None` is a saved
    /// omission, `main` ([`AwaitedBinding::account`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

impl AwaitedBinding {
    /// The account its first message runs on: the saved one, else `main`
    /// (a saved omission); none for a provider without accounts.
    pub fn account(&self) -> Option<String> {
        crate::agent::accounts::keeps_accounts(&self.provider).then(|| {
            self.account.clone().unwrap_or_else(|| crate::agent::accounts::MAIN.to_owned())
        })
    }
}

/// Who asks for a model change, which decides whether it may hand a bound
/// thread ([`Thread::is_bound`]) over to another provider. Only the user
/// decides that (docs/design/provider-accounts.md §8).
///
/// [`Thread::is_bound`]: super::Thread::is_bound
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// Nobody the user answered: another provider's model is refused for a
    /// bound thread (a plugin's change, an agent's, `hal` input's).
    Unconfirmed,
    /// The composer's ordinary pick, on the user's own click or key.
    /// Another provider's model for a bound thread isn't taken: the thread
    /// asks ([`ModelChange::Asks`]), every time.
    UserPick,
    /// The composer's answer to that question ("Hand over"), on the user's
    /// own click or key: it hands over only if it names the model asked
    /// about, while the thread is on the same binding and soon after.
    /// Otherwise it asks again.
    Answer,
    /// The question was dismissed (or couldn't be shown): it's over, and
    /// the model stays as it is. Anyone may end a question.
    Withdraw,
    /// Confirmed and checked elsewhere: a paired client's `transition`,
    /// or a phone's `handover`, as the remote server admits them.
    Confirmed,
}

/// What [`Thread::set_model`](super::Thread::set_model) did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelChange {
    /// Done (or nothing to do).
    Done,
    /// It would hand the thread over, or move it to another account: the
    /// user is to be asked about this model on this account, the
    /// composer's question ([`Handover::UserPick`]).
    Asks(String, Option<String>),
}

/// How long a handover question stays answerable, in seconds.
pub const QUESTION_LIFETIME: u64 = 120;

/// A handover (or a move to another account) the thread asked the user
/// about ([`ModelChange::Asks`]): the exact destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The model, as the thread keeps it (qualified): it names the
    /// provider.
    pub model: String,
    /// The account of that provider (`None`: a provider without accounts).
    pub account: Option<String>,
    /// [`Thread::binding_gen`](super::Thread::binding_gen) when it asked.
    pub generation: u64,
    /// Unix seconds.
    pub at: u64,
}

impl Asked {
    /// Whether picking `model` on `account` at `generation`, at `now`,
    /// answers it: the same destination, on the same binding, soon after.
    /// An answer about one account never answers a question about another.
    pub fn answered_by(
        &self,
        model: &str,
        account: Option<&str>,
        generation: u64,
        now: u64,
    ) -> bool {
        self.model == model
            && self.account.as_deref() == account
            && self.generation == generation
            && now.saturating_sub(self.at) <= QUESTION_LIFETIME
    }
}

/// A session the thread ran before it was handed over to another provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastSession {
    /// The provider that ran it.
    pub provider: String,
    /// The model it last ran, qualified (`<provider>:<model>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort it last ran at, if one was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The provider's id for it (what it resumes by).
    pub session: String,
    /// The provider account that ran it (`None`: the provider keeps none,
    /// or it ran before accounts, on `main`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The folder its newest copy is in (Claude Code's config folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<std::path::PathBuf>,
}

/// How much of the transcript a recap holds, in bytes of UTF-8 (about four
/// to a token in English; fewer tokens for other scripts, so it errs
/// small). The new model's window isn't known until its session starts,
/// so this leaves most of the smaller windows free: about 75k tokens of a
/// 200k-token window, and 15k of a local model's 32k.
pub fn budget(provider: &str) -> usize {
    if provider == "hal.local" { 60_000 } else { 300_000 }
}

/// The most of one tool call's input or result a recap keeps, in bytes.
const TOOL_PART: usize = 1_500;

/// What the new agent reads first: the transcript in `items` (messages,
/// replies, tool calls with their results shortened; no thinking or
/// notices), the oldest turns left out when it's over `budget` bytes.
/// `agent` names the agent that wrote a reply, where it's known, so a
/// thread handed over more than once says whose each was. `None` when
/// there's nothing to recap.
///
/// It reads from the end and stops once the budget is spent, so the work is
/// about the size of the budget however long the transcript.
pub fn recap(
    items: &[Item],
    budget: usize,
    agent: impl Fn(&Item) -> Option<String>,
) -> Option<String> {
    // Whole turns, newest first, so a reply isn't kept without what it
    // answered. A turn is a message and what came after it; whatever came
    // before the first message is one too.
    let mut turns: Vec<String> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut size = 0;
    let mut left_out = 0;
    for (ix, item) in items.iter().enumerate().rev() {
        if let Some(part) = part(&item.kind, || agent(item)) {
            parts.push(part);
        }
        if !is_user(item) && !(ix == 0 && !parts.is_empty()) {
            continue;
        }
        parts.reverse();
        let turn = parts.join("\n\n");
        parts.clear();
        if !turns.is_empty() && size + turn.len() > budget {
            // This one and every one before it, counting what came before
            // the first message as one.
            let earlier = &items[..ix];
            left_out = 1 + earlier.iter().filter(|i| is_user(i)).count();
            if earlier.iter().take_while(|i| !is_user(i)).any(recapped) {
                left_out += 1;
            }
            break;
        }
        size += turn.len() + 2;
        turns.push(turn);
    }
    if turns.is_empty() {
        return None;
    }
    let mut out = String::from(
        "<handover>\nThis conversation was started with another agent and has been handed over \
         to you. Below is a recap of it so far, as the user saw it: their messages, the \
         replies, and the tools that ran (with their inputs and results shortened). Carry on \
         from where it left off; there's no need to redo earlier work. The user's next message \
         follows the recap.\n\n",
    );
    if left_out > 0 {
        let turns = if left_out == 1 { "turn" } else { "turns" };
        let _ = write!(out, "[{left_out} earlier {turns} left out to fit.]\n\n");
    }
    turns.reverse();
    let mut kept = turns.join("\n\n");
    // A single turn over the budget: keep its end, the latest part.
    if kept.len() > budget {
        let cut = kept.len() - budget;
        let at = (cut..kept.len()).find(|&i| kept.is_char_boundary(i)).unwrap_or(kept.len());
        kept = format!("[…]{}", &kept[at..]);
    }
    out.push_str(&kept);
    out.push_str("\n</handover>");
    Some(out)
}

fn is_user(item: &Item) -> bool {
    matches!(item.kind, ItemKind::User { .. })
}

/// Whether the item has a part in the recap (see [`part`]), without making it.
fn recapped(item: &Item) -> bool {
    match &item.kind {
        ItemKind::User { .. } | ItemKind::Tool(_) => true,
        ItemKind::Assistant { text, .. } => !text.trim().is_empty(),
        ItemKind::Thinking { .. } | ItemKind::TurnEnd { .. } | ItemKind::Notice { .. } => false,
    }
}

/// One item's part of the recap; `agent` names whoever wrote a reply.
fn part(kind: &ItemKind, agent: impl FnOnce() -> Option<String>) -> Option<String> {
    match kind {
        ItemKind::User { text, attachments, sender, .. } => {
            let who = match sender {
                Some(sender) => format!("Message from {}", sender.name()),
                None => "User".to_owned(),
            };
            let images = match attachments.len() {
                0 => String::new(),
                1 => " [1 image]".to_owned(),
                n => format!(" [{n} images]"),
            };
            Some(format!("## {who}{images}\n{}", text.trim()))
        }
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => {
            let who =
                agent().map_or_else(|| "Assistant".to_owned(), |a| format!("Assistant ({a})"));
            Some(format!("## {who}\n{}", text.trim()))
        }
        ItemKind::Tool(tool) => Some(tool_part(tool)),
        ItemKind::Assistant { .. }
        | ItemKind::Thinking { .. }
        | ItemKind::TurnEnd { .. }
        | ItemKind::Notice { .. } => None,
    }
}

fn tool_part(tool: &ToolCall) -> String {
    let input = match &tool.input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut out = format!("- Tool {}: {}", tool.name, shorten(&input, TOOL_PART));
    if let Some(answers) = &tool.answers {
        for (question, answer) in answers {
            let _ = write!(out, "\n  Q: {question}\n  A: {answer}");
        }
    }
    match &tool.output {
        Some(output) => {
            let label = if output.is_error { "Error" } else { "Result" };
            let result = shorten(output.content.trim(), TOOL_PART);
            let _ = write!(out, "\n  {label}: {}", result.replace('\n', "\n  "));
        }
        None => out.push_str("\n  (no result)"),
    }
    out
}

/// `text`, cut to about `max` bytes with a note of how much went.
fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let at = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    format!("{} […{} more bytes]", &text[..at], text.len() - at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::ToolOutput;

    fn item(id: u64, kind: ItemKind) -> Item {
        Item { id, kind, at: None, fork_from: None, message: None, git: None, turn_id: None }
    }

    fn user(id: u64, text: &str) -> Item {
        item(
            id,
            ItemKind::User {
                text: text.into(),
                attachments: Vec::new(),
                sender: None,
                meta: Default::default(),
            },
        )
    }

    fn reply(id: u64, text: &str) -> Item {
        item(id, ItemKind::Assistant { text: text.into(), streaming: false })
    }

    fn tool(id: u64, name: &str, input: Value, result: &str) -> Item {
        item(
            id,
            ItemKind::Tool(Box::new(ToolCall {
                id: format!("t{id}"),
                name: name.into(),
                partial_input: String::new(),
                input,
                output: Some(ToolOutput { content: result.into(), is_error: false }),
                permission: None,
                subagent: Vec::new(),
                answers: None,
                expanded: false,
            })),
        )
    }

    #[test]
    fn recaps_messages_replies_and_tools_but_not_thinking() {
        let items = vec![
            user(0, "Fix the build"),
            item(1, ItemKind::Thinking { text: "hmm".into(), streaming: false, expanded: false }),
            tool(2, "Bash", serde_json::json!({"command": "cargo build"}), "error[E0425]"),
            reply(3, "Fixed the missing import."),
            item(4, ItemKind::Notice { text: "Moved here".into(), error: false }),
        ];
        let recap = recap(&items, 10_000, |_| None).unwrap();
        assert!(recap.starts_with("<handover>"), "{recap}");
        assert!(recap.contains("## User\nFix the build"), "{recap}");
        assert!(recap.contains("- Tool Bash: {\"command\":\"cargo build\"}"), "{recap}");
        assert!(recap.contains("Result: error[E0425]"), "{recap}");
        assert!(recap.contains("## Assistant\nFixed the missing import."), "{recap}");
        assert!(!recap.contains("hmm") && !recap.contains("Moved here"), "{recap}");
        assert!(recap.ends_with("</handover>"));
    }

    #[test]
    fn replies_say_which_agent_wrote_them() {
        let items = vec![user(0, "hi"), reply(1, "hello"), reply(2, "again")];
        let named = |i: &Item| (i.id == 1).then(|| "Codex".to_owned());
        let recap = recap(&items, 10_000, named).unwrap();
        assert!(recap.contains("## Assistant (Codex)\nhello"), "{recap}");
        assert!(recap.contains("## Assistant\nagain"), "{recap}");
    }

    #[test]
    fn what_came_before_the_first_message_is_a_turn_too() {
        let items = vec![reply(0, "imported note"), user(1, "go"), reply(2, &"z".repeat(50))];
        let all = recap(&items, 10_000, |_| None).unwrap();
        assert!(all.contains("imported note") && !all.contains("left out"), "{all}");
        let last = recap(&items, 60, |_| None).unwrap();
        assert!(last.contains("[1 earlier turn left out to fit.]"), "{last}");
        assert!(!last.contains("imported note"), "{last}");
    }

    #[test]
    fn nothing_said_is_no_recap() {
        let notice = item(0, ItemKind::Notice { text: "hi".into(), error: false });
        assert_eq!(recap(&[notice], 10_000, |_| None), None);
    }

    #[test]
    fn long_tool_results_are_shortened() {
        let long = "x".repeat(10_000);
        let recap = recap(&[user(0, "go"), tool(1, "Read", Value::Null, &long)], 100_000, |_| None)
            .unwrap();
        assert!(recap.contains("more bytes]"), "{recap}");
        assert!(recap.len() < 3_000, "{}", recap.len());
    }

    #[test]
    fn the_oldest_turns_go_first_to_fit() {
        let items: Vec<Item> = (0..10)
            .flat_map(|n| [user(n * 2, &format!("ask {n}")), reply(n * 2 + 1, &"a".repeat(100))])
            .collect();
        let recap = recap(&items, 400, |_| None).unwrap();
        assert!(recap.contains("ask 9"), "{recap}");
        assert!(!recap.contains("ask 0"), "{recap}");
        let kept = (0..10).filter(|n| recap.contains(&format!("ask {n}\n"))).count();
        assert!(recap.contains(&format!("[{} earlier turns left out to fit.]", 10 - kept)));
    }

    #[test]
    fn one_turn_over_the_budget_keeps_its_end() {
        let items = vec![user(0, "kickoff"), reply(1, &format!("{}é the end", "b".repeat(1_000)))];
        let recap = recap(&items, 100, |_| None).unwrap();
        assert!(recap.contains("[…]"), "{recap}");
        assert!(recap.contains("the end"), "{recap}");
        assert!(!recap.contains("kickoff"), "{recap}");
    }
}
