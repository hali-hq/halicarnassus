//! A day's conversation across threads, one per provider (`hal.local`,
//! Claude Code, Codex…), each started when first needed. A thread can't
//! change provider, so a question asked of another provider's model, or a
//! local model's escalation, goes to that provider's thread. The window
//! shows the day's questions in the order they were asked, from whichever
//! thread has each.

use std::collections::BTreeMap;

use hal_sdk::{json::Persist, models::CLAUDE, persist};

/// The local provider plugin; its models' values start `hal.local:`.
pub const LOCAL: &str = "hal.local";

/// Whether a model value is one of the local provider's.
pub fn is_local(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.strip_prefix(LOCAL).is_some_and(|rest| rest.starts_with(':')))
}

/// One question, as asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    /// The provider whose thread it went to (`hal.local`, `hal.claude`…).
    pub provider: String,
    /// From before providers: it went to the day's Claude thread (else the
    /// local one). Read into `provider` ([`restore`]).
    pub claude: bool,
    /// A local model's escalation, not a question the user typed there.
    pub escalated: bool,
    /// What was asked, to show until the thread has it.
    pub question: String,
    /// Which of its thread's exchanges it is (from 0), as known when it was
    /// sent. `None` from before this was kept: see [`Day::nth`].
    pub index: Option<u64>,
}
persist!(Asked { provider, claude, escalated, question, index });

/// A day's threads, and its questions in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    /// Its threads, by provider.
    pub threads: BTreeMap<String, String>,
    /// From before providers: its local and Claude threads, read into
    /// `threads` ([`restore`]).
    pub local: Option<String>,
    pub claude: Option<String>,
    pub asked: Vec<Asked>,
    /// The local model's escalate calls already sent on (tool ids).
    pub forwarded: Vec<String>,
}
persist!(Day { threads, local, claude, asked, forwarded });

impl Day {
    /// A provider's thread.
    pub fn thread(&self, provider: &str) -> Option<&String> {
        self.threads.get(provider)
    }

    /// Its threads.
    pub fn threads(&self) -> impl Iterator<Item = &String> {
        self.threads.values()
    }

    /// Which of its thread's questions question `ix` is (from 0), when it
    /// wasn't noted: how many of the day's questions before it went to the
    /// same thread. A message sent to the thread some other way (typed in
    /// it, `hal thread send`) puts this off by one; [`Asked::index`] isn't.
    pub fn nth(&self, ix: usize) -> usize {
        let Some(asked) = self.asked.get(ix) else { return 0 };
        self.asked[..ix].iter().filter(|a| a.provider == asked.provider).count()
    }

    /// The index the next question to a provider's thread gets, at least:
    /// one past the last asked of it.
    pub fn next_index(&self, provider: &str) -> usize {
        self.asked.iter().enumerate().rev().find(|(_, a)| a.provider == provider).map_or(
            0,
            |(ix, a)| {
                a.index.and_then(|i| usize::try_from(i).ok()).unwrap_or_else(|| self.nth(ix)) + 1
            },
        )
    }

    /// Fold what a day from before providers kept into `threads` and each
    /// question's `provider`.
    pub fn upgrade(mut self) -> Self {
        if let Some(local) = self.local.take() {
            self.threads.entry(LOCAL.to_owned()).or_insert(local);
        }
        if let Some(claude) = self.claude.take() {
            self.threads.entry(CLAUDE.to_owned()).or_insert(claude);
        }
        for asked in &mut self.asked {
            if asked.provider.is_empty() {
                asked.provider = if asked.claude { CLAUDE } else { LOCAL }.to_owned();
            }
            asked.claude = false;
        }
        self
    }
}

/// Days read back from `host::kv`, tolerating anything unreadable.
pub fn restore(saved: Option<String>) -> BTreeMap<String, Day> {
    let days: BTreeMap<String, Day> = saved
        .and_then(|s| hal_sdk::json::Value::parse(&s))
        .and_then(|v| Persist::from_json(&v))
        .unwrap_or_default();
    days.into_iter().map(|(key, day)| (key, day.upgrade())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(provider: &str) -> Asked {
        Asked { provider: provider.to_owned(), ..Asked::default() }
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
            asked: vec![asked(LOCAL), asked(CLAUDE), asked(LOCAL), asked("hal.codex")],
            ..Day::default()
        };
        let nth: Vec<usize> = (0..4).map(|ix| day.nth(ix)).collect();
        assert_eq!(nth, [0, 0, 1, 0]);
        assert_eq!((day.next_index(LOCAL), day.next_index(CLAUDE)), (2, 1));
        assert_eq!(day.next_index("hal.codex"), 1);
    }

    #[test]
    fn noted_indexes_win() {
        // A message typed into the local thread put it one ahead.
        let day = Day {
            asked: vec![Asked { index: Some(3), ..asked(LOCAL) }, asked(CLAUDE)],
            ..Day::default()
        };
        assert_eq!(day.next_index(LOCAL), 4);
        assert_eq!(day.next_index(CLAUDE), 1);
        assert_eq!(Day::default().next_index(CLAUDE), 0);
    }

    #[test]
    fn days_from_before_providers_read_as_providers() {
        let saved = r#"{"2026-11-24":{"local":"l","claude":"c","asked":[
            {"claude":false,"question":"a"},{"claude":true,"question":"b"}],"forwarded":[]}}"#;
        let day = &restore(Some(saved.into()))["2026-11-24"];
        assert_eq!(day.thread(LOCAL).map(String::as_str), Some("l"));
        assert_eq!(day.thread(CLAUDE).map(String::as_str), Some("c"));
        assert_eq!((day.local.as_ref(), day.claude.as_ref()), (None, None));
        let providers: Vec<&str> = day.asked.iter().map(|a| a.provider.as_str()).collect();
        assert_eq!(providers, [LOCAL, CLAUDE]);
    }
}
