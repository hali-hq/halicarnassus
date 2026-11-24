//! A day's conversation across two threads: one on a local model
//! (`hal.local`) and one on Claude, each started when first needed. A
//! thread can't change provider, so a question asked of the other kind of
//! model, or a local model's escalation, goes to the other thread. The
//! window shows the day's questions in the order they were asked, from
//! whichever thread has each.

use hal_sdk::{json::Persist, persist};

/// The local provider plugin; its models' values start `hal.local:`.
pub const LOCAL: &str = "hal.local";

/// Whether a model value is one of the local provider's.
pub fn is_local(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.strip_prefix(LOCAL).is_some_and(|rest| rest.starts_with(':')))
}

/// One question, as asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    /// It went to the day's Claude thread (else the local one).
    pub claude: bool,
    /// A local model's escalation, not a question the user typed there.
    pub escalated: bool,
    /// What was asked, to show until the thread has it.
    pub question: String,
}
persist!(Asked { claude, escalated, question });

/// A day's threads, and its questions in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    pub local: Option<String>,
    pub claude: Option<String>,
    pub asked: Vec<Asked>,
    /// The local model's escalate calls already sent on (tool ids).
    pub forwarded: Vec<String>,
}
persist!(Day { local, claude, asked, forwarded });

impl Day {
    /// The thread of a kind.
    pub fn thread(&self, claude: bool) -> Option<&String> {
        if claude { self.claude.as_ref() } else { self.local.as_ref() }
    }

    /// Both threads.
    pub fn threads(&self) -> impl Iterator<Item = &String> {
        self.local.iter().chain(self.claude.iter())
    }

    /// Which of its thread's questions question `ix` is (from 0): how many
    /// of the day's questions before it went to the same thread.
    pub fn nth(&self, ix: usize) -> usize {
        let Some(asked) = self.asked.get(ix) else { return 0 };
        self.asked[..ix].iter().filter(|a| a.claude == asked.claude).count()
    }
}

/// Days read back from `host::kv`, tolerating anything unreadable.
pub fn restore(saved: Option<String>) -> std::collections::BTreeMap<String, Day> {
    saved
        .and_then(|s| hal_sdk::json::Value::parse(&s))
        .and_then(|v| Persist::from_json(&v))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(claude: bool) -> Asked {
        Asked { claude, ..Asked::default() }
    }

    #[test]
    fn local_models_are_qualified() {
        assert!(is_local(Some("hal.local:qwen3.5:4b")));
        assert!(!is_local(Some("hal.localish:x")));
        assert!(!is_local(Some("claude-haiku-4-5")));
        assert!(!is_local(None));
    }

    #[test]
    fn questions_map_to_their_threads_exchanges() {
        let day = Day {
            asked: vec![asked(false), asked(true), asked(false), asked(true)],
            ..Day::default()
        };
        let nth: Vec<usize> = (0..4).map(|ix| day.nth(ix)).collect();
        assert_eq!(nth, [0, 0, 1, 1]);
    }
}
