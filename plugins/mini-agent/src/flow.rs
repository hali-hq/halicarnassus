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
    /// Which of its thread's exchanges it is (from 0), as known when it was
    /// sent. `None` from before this was kept: see [`Day::nth`].
    pub index: Option<u64>,
}
persist!(Asked { claude, escalated, question, index });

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

    /// Which of its thread's questions question `ix` is (from 0), when it
    /// wasn't noted: how many of the day's questions before it went to the
    /// same thread. A message sent to the thread some other way (typed in
    /// it, `hal thread send`) puts this off by one; [`Asked::index`] isn't.
    pub fn nth(&self, ix: usize) -> usize {
        let Some(asked) = self.asked.get(ix) else { return 0 };
        self.asked[..ix].iter().filter(|a| a.claude == asked.claude).count()
    }

    /// The index the next question to a thread of a kind gets, at least:
    /// one past the last asked of it.
    pub fn next_index(&self, claude: bool) -> usize {
        self.asked.iter().enumerate().rev().find(|(_, a)| a.claude == claude).map_or(
            0,
            |(ix, a)| {
                a.index.and_then(|i| usize::try_from(i).ok()).unwrap_or_else(|| self.nth(ix)) + 1
            },
        )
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
        assert_eq!((day.next_index(false), day.next_index(true)), (2, 2));
    }

    #[test]
    fn noted_indexes_win() {
        // A message typed into the local thread put it one ahead.
        let day = Day {
            asked: vec![Asked { index: Some(3), ..asked(false) }, asked(true)],
            ..Day::default()
        };
        assert_eq!(day.next_index(false), 4);
        assert_eq!(day.next_index(true), 1);
        assert_eq!(Day::default().next_index(true), 0);
    }
}
