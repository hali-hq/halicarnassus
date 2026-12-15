//! A thread's token use, per API request and per turn, for the
//! `token-usage` host call (the Usage pane). Kept with the thread and saved
//! with it: compactly, as a long thread makes thousands of requests.

use std::{
    collections::BTreeMap,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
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

impl Tokens {
    /// Take in later figures for the same request. Counts only grow (a
    /// report may leave some out). Cache writes come as a pair: a split by
    /// lifetime replaces the one known unless it's less; one that's a
    /// guess (`unsplit`) only adds what's more than known, as 5-minute.
    fn merge(&mut self, new: Tokens, unsplit: bool) {
        self.input = self.input.max(new.input);
        self.output = self.output.max(new.output);
        self.cache_read = self.cache_read.max(new.cache_read);
        let known = self.written_5m.saturating_add(self.written_1h);
        let total = new.written_5m.saturating_add(new.written_1h);
        if !unsplit && total >= known {
            (self.written_5m, self.written_1h) = (new.written_5m, new.written_1h);
        } else if unsplit && total > known {
            self.written_5m = self.written_5m.saturating_add(total - known);
        }
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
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

impl From<Tokens> for crate::turn_usage::Tokens {
    fn from(t: Tokens) -> Self {
        Self {
            input: t.input,
            output: t.output,
            read: t.cache_read,
            w5m: t.written_5m,
            w1h: t.written_1h,
        }
    }
}

/// One API request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    /// Stable turn id this request belongs to, when recorded.
    #[serde(rename = "turn", skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The message it made (the agent's id), to merge later figures in.
    #[serde(rename = "msg", skip_serializing_if = "String::is_empty")]
    pub message_id: String,
    /// The first transcript item made from it; none for a subagent's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<u64>,
    /// When the reply started arriving (unix milliseconds).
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
    /// Stable turn id, when recorded.
    #[serde(rename = "turn", skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Its `TurnEnd` item.
    pub item: u64,
    /// When it ended (unix milliseconds).
    pub at_ms: u64,
    pub models: Vec<ModelShare>,
}

/// Lifecycle state of a recorded turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnStatus {
    Running,
    #[default]
    Completed,
    Interrupted,
    Error,
}

impl TurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Error => "error",
        }
    }

    pub fn from_turn_end(is_error: bool, subtype: &str) -> Self {
        if matches!(subtype, "error_during_execution" | "interrupted" | "cancelled") {
            Self::Interrupted
        } else if is_error {
            Self::Error
        } else {
            Self::Completed
        }
    }
}

/// Per-million-token USD pricing snapshotted onto a completed turn when the
/// provider did not report native USD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelRateSnapshot {
    #[serde(rename = "in")]
    pub input_per_m: f64,
    #[serde(rename = "out")]
    pub output_per_m: f64,
    #[serde(rename = "read", skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m: Option<f64>,
    #[serde(rename = "w5m", skip_serializing_if = "Option::is_none")]
    pub cache_write_5m_per_m: Option<f64>,
    #[serde(rename = "w1h", skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m: Option<f64>,
}

impl From<crate::turn_usage::ModelRate> for ModelRateSnapshot {
    fn from(r: crate::turn_usage::ModelRate) -> Self {
        Self {
            input_per_m: r.input_per_m,
            output_per_m: r.output_per_m,
            cache_read_per_m: r.cache_read_per_m,
            cache_write_5m_per_m: r.cache_write_5m_per_m,
            cache_write_1h_per_m: r.cache_write_1h_per_m,
        }
    }
}

impl From<ModelRateSnapshot> for crate::turn_usage::ModelRate {
    fn from(r: ModelRateSnapshot) -> Self {
        Self {
            input_per_m: r.input_per_m,
            output_per_m: r.output_per_m,
            cache_read_per_m: r.cache_read_per_m,
            cache_write_5m_per_m: r.cache_write_5m_per_m,
            cache_write_1h_per_m: r.cache_write_1h_per_m,
        }
    }
}

/// Per-turn attribution and timing metadata captured going forward.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnRecord {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_item: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_item: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_response_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    #[serde(deserialize_with = "lenient_turn_status")]
    pub status: TurnStatus,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub turn_usage_reported: bool,
    /// Matched catalog rates frozen onto the turn when it ended without native USD.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_prices: BTreeMap<String, ModelRateSnapshot>,
}

fn lenient_turn_status<'de, D>(deserializer: D) -> Result<TurnStatus, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or(TurnStatus::Completed))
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
    /// unless the agent gave none); `open` is where the message was
    /// recorded, if known (the main agent's message streaming now: its
    /// figures can come after many subagent requests); `item` is the
    /// message's first item, if it made one yet; `at_ms` is now. Returns
    /// where it's recorded, and whether anything changed.
    pub fn request(
        &mut self,
        usage: &RequestUsage,
        message_id: &str,
        open: Option<usize>,
        item: Option<u64>,
        turn_id: Option<&str>,
        at_ms: u64,
    ) -> (usize, bool) {
        let known = if message_id.is_empty() {
            None
        } else {
            open.filter(|&ix| self.requests.get(ix).is_some_and(|r| r.message_id == message_id))
                .or_else(|| {
                    let from = self.requests.len().saturating_sub(RECENT);
                    (from..self.requests.len())
                        .rev()
                        .find(|&ix| self.requests[ix].message_id == message_id)
                })
        };
        let Some(ix) = known else {
            self.requests.push(Request {
                turn_id: turn_id.map(str::to_owned),
                message_id: message_id.to_owned(),
                item: item.filter(|_| usage.parent_tool_use_id.is_none()),
                at_ms,
                model: usage.model.clone().unwrap_or_default(),
                subagent: usage.parent_tool_use_id.clone(),
                tokens: usage.tokens.into(),
            });
            return (self.requests.len() - 1, true);
        };
        let request = &mut self.requests[ix];
        let before = request.clone();
        request.tokens.merge(usage.tokens.into(), usage.writes_unsplit);
        if let Some(model) = usage.model.as_ref().filter(|m| !m.is_empty()) {
            request.model.clone_from(model);
        }
        if request.item.is_none() && request.subagent.is_none() {
            request.item = item;
        }
        if request.turn_id.is_none()
            && let Some(tid) = turn_id
        {
            request.turn_id = Some(tid.to_owned());
        }
        (ix, *request != before)
    }

    /// Record a turn's figures, at its `TurnEnd` item.
    pub fn turn(
        &mut self,
        models: Vec<ModelUsage>,
        item: u64,
        at_ms: u64,
        turn_id: Option<String>,
    ) {
        let models = models
            .into_iter()
            .map(|m| ModelShare { model: m.model, tokens: m.tokens.into(), cost: m.cost_usd })
            .collect();
        self.turns.push(Turn { turn_id, item, at_ms, models });
    }

    /// A turn ended: no more figures come for the main agent's messages,
    /// nor for any request outside the window, so their ids needn't be
    /// saved. Subagents' in the window may still get theirs (one running
    /// in the background).
    pub fn turn_ended(&mut self) {
        // One pass over all of them (a few thousand at most, once a turn):
        // what an earlier turn left, or a process that ended without one,
        // goes too.
        let window = self.requests.len().saturating_sub(RECENT);
        for (ix, request) in self.requests.iter_mut().enumerate() {
            if ix < window || request.subagent.is_none() {
                request.message_id.clear();
            }
        }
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
            writes_unsplit: false,
        }
    }

    #[test]
    fn merges_a_messages_repeats_and_keeps_the_last_figures() {
        let mut log = TokenLog::default();
        assert_eq!(
            log.request(&usage("m1", None, Some("haiku"), 5), "m1", None, None, None, 10),
            (0, true)
        );
        // Repeated per content block: nothing new.
        assert_eq!(
            log.request(&usage("m1", None, Some("haiku"), 5), "m1", Some(0), None, None, 11),
            (0, false)
        );
        // A subagent's in between, then the end of m1's stream.
        assert!(
            log.request(
                &usage("s1", Some("toolu_1"), Some("haiku"), 1),
                "s1",
                None,
                Some(4),
                None,
                12
            )
            .1
        );
        assert!(log.request(&usage("", None, None, 126), "m1", Some(0), Some(3), None, 13).1);
        assert_eq!(log.requests.len(), 2);
        let m1 = &log.requests[0];
        assert_eq!(
            (m1.tokens.output, m1.model.as_str(), m1.item, m1.at_ms),
            (126, "haiku", Some(3), 10)
        );
        let s1 = &log.requests[1];
        assert_eq!((s1.item, s1.subagent.as_deref()), (None, Some("toolu_1")));
    }

    /// The open message's end comes after more subagent requests than the
    /// window holds (several Agent calls, then a long streamed tool input).
    #[test]
    fn finds_the_open_message_past_many_subagent_requests() {
        let mut log = TokenLog::default();
        let (open, _) =
            log.request(&usage("m1", None, Some("haiku"), 5), "m1", None, Some(1), None, 10);
        for n in 0..100 {
            let id = format!("s{n}");
            log.request(&usage(&id, Some("t"), Some("haiku"), 1), &id, None, None, None, 11);
        }
        let (ix, changed) =
            log.request(&usage("", None, None, 300), "m1", Some(open), None, None, 12);
        assert_eq!((ix, changed), (open, true));
        assert_eq!(log.requests.len(), 101, "no duplicate");
        assert_eq!((log.requests[0].tokens.output, log.requests[0].model.as_str()), (300, "haiku"));
        // Once the turn is over, only subagents' ids in the window are kept,
        // and theirs still merge.
        log.turn_ended();
        assert!(log.requests[0].message_id.is_empty());
        assert!(log.requests[36].message_id.is_empty());
        assert_eq!(log.requests[37].message_id, "s36");
        assert!(
            !log.request(&usage("s99", Some("t"), Some("haiku"), 1), "s99", None, None, None, 13).1
        );
        assert_eq!(log.requests.len(), 101);
        // And at a later turn, the rest that left the window.
        log.request(&usage("m2", None, Some("haiku"), 5), "m2", None, None, None, 14);
        log.turn_ended();
        assert!(log.requests[37].message_id.is_empty());
        assert!(log.requests[101].message_id.is_empty());
        assert_eq!(log.requests[38].message_id, "s37");
    }

    /// Subagents' requests between the main agent's: once out of the
    /// window, a later turn's end drops their ids too.
    #[test]
    fn turn_ends_drop_ids_between_the_main_agents() {
        let mut log = TokenLog::default();
        for (id, parent) in [("s0", Some("t")), ("m1", None), ("s1", Some("t")), ("s2", Some("t"))]
            .into_iter()
            .chain([("m2", None), ("s3", Some("t"))])
        {
            log.request(&usage(id, parent, Some("haiku"), 1), id, None, None, None, 10);
        }
        log.turn_ended();
        let ids = |log: &TokenLog| {
            log.requests.iter().take(6).map(|r| r.message_id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&log), ["s0", "", "s1", "s2", "", "s3"]);
        for n in 0..100 {
            let id = format!("x{n}");
            log.request(&usage(&id, Some("t"), Some("haiku"), 1), &id, None, None, None, 11);
        }
        log.turn_ended();
        assert!(ids(&log).iter().all(String::is_empty), "{:?}", ids(&log));
        assert_eq!(log.requests.last().unwrap().message_id, "x99");
    }

    #[test]
    fn later_figures_dont_undo_what_was_known() {
        let mut log = TokenLog::default();
        log.request(&usage("m1", None, Some("haiku"), 7), "m1", None, None, None, 10);
        // A thin end of stream: only the output, and the total written
        // without its split.
        let thin = RequestUsage {
            tokens: TokenCounts { output: 146, written_5m: 9, ..Default::default() },
            writes_unsplit: true,
            ..RequestUsage::default()
        };
        assert!(log.request(&thin, "m1", Some(0), None, None, 11).1);
        let t = log.requests[0].tokens;
        assert_eq!(
            (t.input, t.output, t.cache_read, t.written_5m, t.written_1h),
            (2, 146, 100, 0, 9),
            "kept the input, cache read and split; took the output"
        );
        // An unsplit total that's more adds the rest as 5-minute.
        let more =
            RequestUsage { tokens: TokenCounts { written_5m: 12, ..Default::default() }, ..thin };
        log.request(&more, "m1", Some(0), None, None, 12);
        let t = log.requests[0].tokens;
        assert_eq!((t.written_5m, t.written_1h), (3, 9));
        // A split replaces a guess.
        let split = RequestUsage {
            tokens: TokenCounts { written_1h: 12, ..Default::default() },
            writes_unsplit: false,
            ..RequestUsage::default()
        };
        log.request(&split, "m1", Some(0), None, None, 13);
        let t = log.requests[0].tokens;
        assert_eq!((t.written_5m, t.written_1h), (0, 12));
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
            Some("turn-7".into()),
        );
        assert_eq!(log.turns[0].item, 7);
        assert_eq!(log.turns[0].turn_id.as_deref(), Some("turn-7"));
        assert_eq!(log.turns[0].models[0].tokens.output, 25);
        assert_eq!(log.turns[0].models[0].cost, Some(0.00035));
    }

    #[test]
    fn saves_compactly_and_reads_back() {
        let mut log = TokenLog::default();
        log.request(&usage("m1", None, Some("haiku"), 5), "m1", None, Some(3), None, 10);
        log.request(&usage("s1", Some("t"), Some("haiku"), 1), "s1", None, None, None, 11);
        log.turn(vec![ModelUsage { model: "haiku".into(), ..Default::default() }], 7, 12, None);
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
