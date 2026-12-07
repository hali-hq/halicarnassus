//! A day's conversation across threads, one per provider (`hal.local`,
//! Claude Code, Codex…), each started when first needed. Each provider
//! keeps its own thread (handing one over would replay the day's
//! conversation at every switch), so a question asked of another provider's
//! model, or a local model's escalation, goes to that provider's thread. The window
//! shows the day's questions in the order they were asked, from whichever
//! thread has each.

use std::collections::BTreeMap;

use hal_sdk::{
    json::{Persist, Value},
    models::CLAUDE,
    persist,
};

use crate::files::File;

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
    /// Saved before providers as `claude` (true or false), which
    /// [`restore`] reads.
    pub provider: String,
    /// A local model's escalation, not a question the user typed there.
    pub escalated: bool,
    /// What was asked, to show until the thread has it.
    pub question: String,
    /// Which of its thread's exchanges it is (from 0), as known when it was
    /// sent. `None` from before this was kept: see [`Day::nth`].
    pub index: Option<u64>,
    /// The files sent with it: what the window shows until the thread has
    /// it, and the only record of what the user attached that this plugin
    /// trusts (a transcript's `<attached-files>` block could be anyone's).
    pub files: Vec<File>,
}
persist!(Asked { provider, escalated, question, index, files });

/// A day's threads, and its questions in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    /// Its threads, by provider. Saved before providers as `local` and
    /// `claude`, which [`restore`] reads.
    pub threads: BTreeMap<String, String>,
    pub asked: Vec<Asked>,
    /// The local model's escalate calls already sent on (tool ids).
    pub forwarded: Vec<String>,
}
persist!(Day { threads, asked, forwarded });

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
}

/// A day as saved, read with what a day saved before providers kept: its
/// `local` and `claude` threads, and each question's `claude`.
fn read_day(saved: &Value) -> Option<Day> {
    let mut day = Day::from_json(saved)?;
    for (provider, key) in [(LOCAL, "local"), (CLAUDE, "claude")] {
        if let Some(thread) = saved.get(key).and_then(Value::as_str) {
            day.threads.entry(provider.to_owned()).or_insert_with(|| thread.to_owned());
        }
    }
    let asked = saved.get("asked").and_then(Value::as_array);
    for (asked, saved) in day.asked.iter_mut().zip(asked.into_iter().flatten()) {
        if asked.provider.is_empty() {
            let claude = saved.get("claude").and_then(Value::as_bool).unwrap_or(false);
            let provider = if claude { CLAUDE } else { LOCAL };
            provider.clone_into(&mut asked.provider);
        }
    }
    Some(day)
}

/// Days read back from `host::kv`, tolerating anything unreadable.
pub fn restore(saved: Option<String>) -> BTreeMap<String, Day> {
    let saved = saved.and_then(|s| Value::parse(&s));
    let days = saved.as_ref().and_then(Value::as_object).into_iter().flatten();
    days.filter_map(|(key, day)| Some((key.clone(), read_day(day)?))).collect()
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
        let providers: Vec<&str> = day.asked.iter().map(|a| a.provider.as_str()).collect();
        assert_eq!(providers, [LOCAL, CLAUDE]);
        // Saved again, it reads the same, without the old keys.
        let again = Persist::to_json(&restore(Some(saved.into()))).to_string();
        assert!(!again.contains("\"claude\""), "{again}");
        assert_eq!(restore(Some(again))["2026-11-24"], *day);
    }
}
