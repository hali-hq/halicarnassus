//! Who is on which issue: claims kept here, per thread, not on GitHub.
//!
//! Every agent writes as the same GitHub account, so an assignee can't say
//! which thread holds an issue. A claim is the thread, the issue
//! (`owner/repo#n`) and when. The `in progress` label mirrors it on GitHub;
//! when setting or clearing the label fails, the wanted state stays in
//! [`Claims::labels`] and the next issue call tries again
//! ([`Claims::label_work`]). Calls run one at a time on the plugin's thread,
//! so checking and taking a claim can't interleave: [`Claims::claim`] is
//! atomic per issue.
//!
//! `issue-close` in a worktree leaves the issue open (it closes once the
//! branch lands, from the main checkout) and marks the claim
//! [`Finished`], with what to say when it's closed.

use std::collections::BTreeMap;

use hal_sdk::json::{Persist, Value};

/// Where the store is kept (`kv`).
pub(crate) const KV_KEY: &str = "issue-claims";

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Finished {
    pub(crate) branch: String,
    pub(crate) at: u64,
    pub(crate) comment: String,
    /// `completed` or `not_planned`.
    pub(crate) reason: String,
}
hal_sdk::persist!(Finished { branch, at, comment, reason });

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Claim {
    pub(crate) thread: String,
    pub(crate) at: u64,
    pub(crate) finished: Option<Finished>,
}
hal_sdk::persist!(Claim { thread, at, finished });

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Claims {
    /// By `owner/repo#n`.
    pub(crate) claims: BTreeMap<String, Claim>,
    /// `in progress` labels not yet confirmed: issue → whether it should be on.
    pub(crate) labels: BTreeMap<String, bool>,
}

impl Persist for Claims {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        map.insert("claims".to_owned(), self.claims.to_json());
        let labels = self.labels.iter().map(|(k, v)| (k.clone(), Value::Bool(*v))).collect();
        map.insert("labels".to_owned(), Value::Object(labels));
        Value::Object(map)
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(Claims {
            claims: value.get("claims").and_then(Persist::from_json).unwrap_or_default(),
            labels: value
                .get("labels")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect())
                .unwrap_or_default(),
        })
    }
}

/// Why a claim was refused.
#[derive(Debug, PartialEq)]
pub(crate) struct Held<'a>(pub(crate) &'a Claim);

impl Claims {
    pub(crate) fn get(&self, issue: &str) -> Option<&Claim> {
        self.claims.get(issue)
    }

    /// Take `issue` for `thread`, unless another thread holds it. Taking it
    /// again keeps the first time. Either way the label is wanted on.
    pub(crate) fn claim(&mut self, issue: &str, thread: &str, now: u64) -> Result<(), Held<'_>> {
        if self.claims.get(issue).is_some_and(|c| c.thread != thread) {
            return Err(Held(&self.claims[issue]));
        }
        self.claims.entry(issue.to_owned()).or_insert_with(|| Claim {
            thread: thread.to_owned(),
            at: now,
            finished: None,
        });
        self.labels.insert(issue.to_owned(), true);
        Ok(())
    }

    /// Drop the claim on `issue` (whoever holds it), wanting the label off.
    pub(crate) fn release(&mut self, issue: &str) -> Option<Claim> {
        self.labels.insert(issue.to_owned(), false);
        self.claims.remove(issue)
    }

    /// The label change for `issue` was confirmed as `on`. A change wanted
    /// since (a claim dropped while adding it) stays pending.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(hash_twice, reason = "`entry` needs an owned key; runs once per confirmed label")
    )]
    pub(crate) fn label_done(&mut self, issue: &str, on: bool) {
        if self.labels.get(issue) == Some(&on) {
            self.labels.remove(issue);
        }
    }

    /// The label changes still to make.
    pub(crate) fn label_work(&self) -> Vec<(String, bool)> {
        self.labels.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }

    /// Marks the claim on `issue` finished on a branch. An existing claim keeps
    /// its holder; with none, `thread` takes it.
    pub(crate) fn finish(&mut self, issue: &str, thread: &str, done: Finished, now: u64) {
        let claim = self.claims.entry(issue.to_owned()).or_insert_with(|| Claim {
            thread: thread.to_owned(),
            at: now,
            finished: None,
        });
        claim.finished = Some(done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_threads_one_issue_the_second_is_refused_and_named() {
        let mut c = Claims::default();
        assert!(c.claim("o/r#1", "thread-a", 10).is_ok());
        let Err(Held(holder)) = c.claim("o/r#1", "thread-b", 11) else { panic!() };
        assert_eq!(holder.thread, "thread-a");
        // Claiming again from the same thread keeps the first time.
        assert!(c.claim("o/r#1", "thread-a", 12).is_ok());
        assert_eq!(c.get("o/r#1").unwrap().at, 10);
        // Another issue is free.
        assert!(c.claim("o/r#2", "thread-b", 13).is_ok());
        // Released, the other thread can take it.
        assert_eq!(c.release("o/r#1").unwrap().thread, "thread-a");
        assert!(c.claim("o/r#1", "thread-b", 14).is_ok());
    }

    #[test]
    fn a_failed_label_update_stays_pending_until_confirmed() {
        let mut c = Claims::default();
        c.claim("o/r#1", "a", 1).unwrap();
        assert_eq!(c.label_work(), [("o/r#1".to_owned(), true)]);
        // The update failed: nothing confirmed, so the next call retries it.
        assert_eq!(c.label_work(), [("o/r#1".to_owned(), true)]);
        // Released before the retry landed: the retry's success doesn't clear
        // the newer wish to remove it.
        c.release("o/r#1");
        c.label_done("o/r#1", true);
        assert_eq!(c.label_work(), [("o/r#1".to_owned(), false)]);
        c.label_done("o/r#1", false);
        assert!(c.label_work().is_empty());
    }

    #[test]
    fn another_thread_records_it_finished_and_the_claim_stays() {
        let mut c = Claims::default();
        c.claim("o/r#1", "worker", 1).unwrap();
        let done = Finished {
            branch: "b".into(),
            at: 2,
            comment: "done".into(),
            reason: "completed".into(),
        };
        c.finish("o/r#1", "coordinator", done.clone(), 2);
        let claim = c.get("o/r#1").unwrap();
        assert_eq!(claim.thread, "worker");
        assert_eq!(claim.finished, Some(done));
    }

    #[test]
    fn the_store_round_trips() {
        let mut c = Claims::default();
        c.claim("o/r#1", "a", 1).unwrap();
        c.finish(
            "o/r#1",
            "a",
            Finished {
                branch: "b".into(),
                at: 2,
                comment: "done".into(),
                reason: "completed".into(),
            },
            2,
        );
        c.release("o/r#3");
        let back = Claims::from_json(&Value::parse(&c.to_json().to_string()).unwrap()).unwrap();
        assert_eq!(back, c);
    }
}
