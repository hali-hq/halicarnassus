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
    /// The provider whose thread it went to (`hal.local`, `hal.claude`…),
    /// with the account chosen for it if any ([`slot`]).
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
    /// Its threads, by provider and account ([`slot`]). Saved before providers as `local` and
    /// `claude`, which [`restore`] reads.
    pub threads: BTreeMap<String, String>,
    pub asked: Vec<Asked>,
    /// The local model's escalate calls already sent on (tool ids).
    pub forwarded: Vec<String>,
}
persist!(Day { threads, asked, forwarded });

/// Where a day keeps the thread for `provider` on `account` ([`Day::threads`],
/// [`Asked::provider`]): the provider alone for no account or `main` (as days
/// from before accounts have it), else `provider#account`, so a question on
/// one account never goes to the thread of another.
pub fn slot(provider: &str, account: Option<&str>) -> String {
    match account {
        Some(account) if account != MAIN => format!("{provider}#{account}"),
        _ => provider.to_owned(),
    }
}

/// The account a saved omission means ([`slot`]).
const MAIN: &str = "main";

/// What a thread is bound to, as `thread-info` says: its model's provider
/// and, for a provider with accounts, (its account's provider, id,
/// removed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bound<'a> {
    pub provider: Option<&'a str>,
    pub account: Option<(&'a str, &'a str, bool)>,
}

/// Whether a question for `provider` on `account` may go to a day's
/// thread bound as `bound` (`None`: nothing known of it): only when it's
/// on that very provider and, for one that keeps accounts, that very
/// account. Anything unknown starts a new thread instead.
pub fn reusable(
    bound: Option<&Bound<'_>>,
    provider: &str,
    keeps_accounts: bool,
    account: Option<&str>,
) -> bool {
    let Some(bound) = bound else { return false };
    if bound.provider != Some(provider) {
        return false;
    }
    match (keeps_accounts, bound.account, account) {
        (false, None, _) => true,
        (true, Some((p, id, false)), Some(account)) => p == provider && id == account,
        _ => false,
    }
}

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

    /// Two accounts of one provider on one day are two threads: a
    /// question on Personal never counts as (or goes to) Work's.
    #[test]
    fn each_account_has_its_own_thread_in_a_day() {
        let (work, personal) = (slot(CLAUDE, Some("work")), slot(CLAUDE, Some("personal")));
        assert_ne!(work, personal);
        assert_eq!(slot(CLAUDE, None), CLAUDE, "days from before accounts");
        assert_eq!(slot(CLAUDE, Some("main")), CLAUDE, "main's is the day's thread from before");
        let mut day = Day::default();
        day.threads.insert(work.clone(), "t-work".into());
        day.asked.push(Asked { index: Some(0), ..asked(&work) });
        assert_eq!(day.thread(&personal), None);
        assert_eq!(day.next_index(&personal), 0);
        assert_eq!(day.next_index(&work), 1);
    }

    /// A day's thread takes a question only on the very provider and
    /// account the question resolves to: not after it was handed over to
    /// another provider, not after the default moved to another account,
    /// and not when nothing is known of it.
    #[test]
    fn a_days_thread_takes_only_its_own_providers_and_accounts_questions() {
        let on = |provider, account| Bound { provider: Some(provider), account };
        let work = on(CLAUDE, Some((CLAUDE, "work", false)));
        assert!(reusable(Some(&work), CLAUDE, true, Some("work")));
        // The default moved to Main since the morning.
        assert!(!reusable(Some(&work), CLAUDE, true, Some("main")));
        // Not resolved: a new thread, never a guess.
        assert!(!reusable(Some(&work), CLAUDE, true, None));
        // Handed over to a provider without accounts.
        let handed = on(LOCAL, None);
        assert!(!reusable(Some(&handed), CLAUDE, true, Some("work")));
        assert!(!reusable(Some(&handed), CLAUDE, false, None));
        assert!(reusable(Some(&handed), LOCAL, false, None));
        // Not bound yet, removed, or nothing known.
        assert!(!reusable(Some(&on(CLAUDE, None)), CLAUDE, true, Some("work")));
        let removed = on(CLAUDE, Some((CLAUDE, "work", true)));
        assert!(!reusable(Some(&removed), CLAUDE, true, Some("work")));
        assert!(!reusable(Some(&Bound::default()), CLAUDE, true, Some("work")));
        assert!(!reusable(None, LOCAL, false, None));
        // Codex, which shows no accounts: the host binds its threads to
        // main, and main is what the host resolves the question to.
        let codex = on("hal.codex", Some(("hal.codex", "main", false)));
        assert!(reusable(Some(&codex), "hal.codex", true, Some("main")));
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
