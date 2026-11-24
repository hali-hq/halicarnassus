//! A thread's token use, per API request and per turn, for the
//! `token-usage` host call (the Usage pane). Kept with the thread and saved
//! with it: compactly, as a long thread makes thousands of requests.

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::agent::protocol::{ModelUsage, RequestUsage, TokenCounts};

/// A new value for a thread's `token-usage-revision`: never one handed out
/// before, by this process or (going by the clock) an earlier one, so a
/// plugin that kept one across a restart or a thread being replaced still
/// sees a change.
pub fn next_revision() -> u64 {
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| AtomicU64::new(crate::store::now_unix_ms().max(1)))
        .fetch_add(1, Ordering::Relaxed)
}

/// How far back a request's later figures look for it: Claude Code repeats
/// a message right after itself, a subagent's between the parent's.
const RECENT: usize = 64;

/// Tokens, saved with short keys and without zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tokens {
    #[serde(rename = "in", skip_serializing_if = "is_zero")]
    pub input: u64,
    #[serde(rename = "out", skip_serializing_if = "is_zero")]
    pub output: u64,
    #[serde(rename = "read", skip_serializing_if = "is_zero")]
    pub cache_read: u64,
    #[serde(rename = "w5m", skip_serializing_if = "is_zero")]
    pub written_5m: u64,
    #[serde(rename = "w1h", skip_serializing_if = "is_zero")]
    pub written_1h: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl From<TokenCounts> for Tokens {
    fn from(t: TokenCounts) -> Self {
        Tokens {
            input: t.input,
            output: t.output,
            cache_read: t.cache_read,
            written_5m: t.written_5m,
            written_1h: t.written_1h,
        }
    }
}

/// One API request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    /// The message it made (the agent's id), to merge later figures in.
    #[serde(rename = "msg", skip_serializing_if = "String::is_empty")]
    pub message_id: String,
    /// The first transcript item made from it; none for a subagent's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<u64>,
    /// When it arrived (unix milliseconds).
    pub at_ms: u64,
    pub model: String,
    /// The Agent/Task tool call whose subagent made it.
    #[serde(rename = "sub", skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    #[serde(flatten)]
    pub tokens: Tokens,
}

/// One model's share of a turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelShare {
    pub model: String,
    #[serde(flatten)]
    pub tokens: Tokens,
    /// US dollars, when the provider said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

/// One turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Turn {
    /// Its `TurnEnd` item.
    pub item: u64,
    /// When it ended (unix milliseconds).
    pub at_ms: u64,
    pub models: Vec<ModelShare>,
}

/// A thread's token use, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenLog {
    pub requests: Vec<Request>,
    pub turns: Vec<Turn>,
}

impl TokenLog {
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty() && self.turns.is_empty()
    }

    /// Record a request's figures, or newer ones for a request recorded
    /// already (the same message). `message_id` is resolved (never empty
    /// unless the agent gave none); `item` is the message's first item, if
    /// it made one yet; `at_ms` is now. Whether anything changed.
    pub fn request(
        &mut self,
        usage: &RequestUsage,
        message_id: &str,
        item: Option<u64>,
        at_ms: u64,
    ) -> bool {
        let tokens = Tokens::from(usage.tokens);
        let known = (!message_id.is_empty())
            .then(|| {
                let skip = self.requests.len().saturating_sub(RECENT);
                self.requests.iter_mut().skip(skip).rev().find(|r| r.message_id == message_id)
            })
            .flatten();
        let Some(request) = known else {
            self.requests.push(Request {
                message_id: message_id.to_owned(),
                item: item.filter(|_| usage.parent_tool_use_id.is_none()),
                at_ms,
                model: usage.model.clone().unwrap_or_default(),
                subagent: usage.parent_tool_use_id.clone(),
                tokens,
            });
            return true;
        };
        let before = request.clone();
        request.tokens = tokens;
        if let Some(model) = &usage.model {
            request.model.clone_from(model);
        }
        if request.item.is_none() && request.subagent.is_none() {
            request.item = item;
        }
        *request != before
    }

    /// Record a turn's figures, at its `TurnEnd` item.
    pub fn turn(&mut self, models: Vec<ModelUsage>, item: u64, at_ms: u64) {
        let models = models
            .into_iter()
            .map(|m| ModelShare { model: m.model, tokens: m.tokens.into(), cost: m.cost_usd })
            .collect();
        self.turns.push(Turn { item, at_ms, models });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(id: &str, parent: Option<&str>, model: Option<&str>, output: u64) -> RequestUsage {
        RequestUsage {
            message_id: id.into(),
            parent_tool_use_id: parent.map(Into::into),
            model: model.map(Into::into),
            tokens: TokenCounts { input: 2, output, cache_read: 100, written_5m: 0, written_1h: 9 },
        }
    }

    #[test]
    fn merges_a_messages_repeats_and_keeps_the_last_figures() {
        let mut log = TokenLog::default();
        assert!(log.request(&usage("m1", None, Some("haiku"), 5), "m1", None, 10));
        // Repeated per content block: nothing new.
        assert!(!log.request(&usage("m1", None, Some("haiku"), 5), "m1", None, 11));
        // A subagent's in between, then the end of m1's stream.
        assert!(log.request(&usage("s1", Some("toolu_1"), Some("haiku"), 1), "s1", Some(4), 12));
        assert!(log.request(&usage("", None, None, 126), "m1", Some(3), 13));
        assert_eq!(log.requests.len(), 2);
        let m1 = &log.requests[0];
        assert_eq!(
            (m1.tokens.output, m1.model.as_str(), m1.item, m1.at_ms),
            (126, "haiku", Some(3), 10)
        );
        let s1 = &log.requests[1];
        assert_eq!((s1.item, s1.subagent.as_deref()), (None, Some("toolu_1")));
    }

    #[test]
    fn records_turns() {
        let mut log = TokenLog::default();
        log.turn(
            vec![ModelUsage {
                model: "haiku".into(),
                tokens: TokenCounts { input: 4, output: 25, ..Default::default() },
                cost_usd: Some(0.00035),
            }],
            7,
            1000,
        );
        assert_eq!(log.turns[0].item, 7);
        assert_eq!(log.turns[0].models[0].tokens.output, 25);
        assert_eq!(log.turns[0].models[0].cost, Some(0.00035));
    }

    #[test]
    fn saves_compactly_and_reads_back() {
        let mut log = TokenLog::default();
        log.request(&usage("m1", None, Some("haiku"), 5), "m1", Some(3), 10);
        log.request(&usage("s1", Some("t"), Some("haiku"), 1), "s1", None, 11);
        log.turn(vec![ModelUsage { model: "haiku".into(), ..Default::default() }], 7, 12);
        let json = serde_json::to_string(&log).unwrap();
        assert!(json.contains(r#"{"msg":"m1","item":3,"at_ms":10,"model":"haiku","in":2,"out":5,"read":100,"w1h":9}"#), "{json}");
        assert!(json.contains(r#""sub":"t""#), "{json}");
        assert!(!json.contains("w5m"), "zeros are left out: {json}");
        assert_eq!(serde_json::from_str::<TokenLog>(&json).unwrap(), log);
        // What a later build may add is ignored; what's missing is empty.
        let later: TokenLog =
            serde_json::from_str(r#"{"requests":[{"at_ms":1,"model":"m","new":true}]}"#).unwrap();
        assert_eq!(later.requests[0].tokens, Tokens::default());
        assert!(later.turns.is_empty());
    }
}
