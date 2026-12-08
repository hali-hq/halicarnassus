//! Made-up usage for developing the pane before the host records any:
//! turns of 1–10 requests, a subagent, a two-hour idle gap after which the
//! cache is written again, a `/compact` and a model switch.
//!
//! Only used when the host has nothing for a thread *and* the dev switch is
//! on (`hal call hal.usage fixture on`, kept in memory, so a reload turns it
//! off); never otherwise. Panes and the summary say it's made up.

use hal_sdk::{ModelTokens, RequestTokens, ThreadTokenUsage, TurnTokens};

use crate::model::UserIn;

const MIN: u64 = 60_000;

/// Dollars per input token, by model (made up, in the right ratios).
fn price(model: &str) -> f64 {
    match model {
        "claude-haiku-4-5" => 1e-6,
        "claude-sonnet-4-5" => 3e-6,
        _ => 5e-6,
    }
}

struct Builder {
    usage: ThreadTokenUsage,
    users: Vec<UserIn>,
    item: u64,
    /// The cache's size so far (what a request reads).
    cached: u64,
    /// This turn's requests start here.
    turn_from: usize,
}

impl Builder {
    fn next_item(&mut self) -> u64 {
        self.item += 1;
        self.item
    }

    fn user(&mut self, at_ms: u64, text: &str) {
        let item = self.next_item();
        self.users.push(UserIn { item, at_ms, text: text.into(), compact: None });
    }

    /// A main request reading what's cached and writing `write` more.
    fn request(&mut self, at_ms: u64, model: &str, write: u64, output: u64) {
        let item = Some(self.next_item());
        self.usage.requests.push(RequestTokens {
            item,
            at_ms,
            model: model.into(),
            subagent: None,
            input: 3 + output / 50,
            output,
            cache_read: self.cached,
            cache_written_5m: write,
            cache_written_1h: 0,
        });
        self.cached += write;
    }

    fn subagent(&mut self, at_ms: u64, call: &str, read: u64, write: u64, output: u64) {
        self.usage.requests.push(RequestTokens {
            item: None,
            at_ms,
            model: "claude-haiku-4-5".into(),
            subagent: Some(call.into()),
            input: 12,
            output,
            cache_read: read,
            cache_written_5m: write,
            cache_written_1h: 0,
        });
    }

    /// End the turn: its per-model totals and costs from its requests.
    fn end(&mut self, at_ms: u64) {
        let mut models: Vec<ModelTokens> = Vec::new();
        for r in &self.usage.requests[self.turn_from..] {
            let ix = match models.iter().position(|m| m.model == r.model) {
                Some(ix) => ix,
                None => {
                    models.push(ModelTokens {
                        model: r.model.clone(),
                        input: 0,
                        output: 0,
                        cache_read: 0,
                        cache_written_5m: 0,
                        cache_written_1h: 0,
                        cost: Some(0.),
                    });
                    models.len() - 1
                }
            };
            let m = &mut models[ix];
            m.input += r.input;
            m.output += r.output;
            m.cache_read += r.cache_read;
            m.cache_written_5m += r.cache_written_5m;
            m.cache_written_1h += r.cache_written_1h;
            let weight = r.input as f64
                + 0.1 * r.cache_read as f64
                + 1.25 * r.cache_written_5m as f64
                + 2. * r.cache_written_1h as f64
                + 5. * r.output as f64;
            m.cost = Some(m.cost.unwrap_or(0.) + weight * price(&r.model));
        }
        let item = self.next_item();
        self.usage.turns.push(TurnTokens { item, at_ms, models });
        self.turn_from = self.usage.requests.len();
    }
}

/// The fixture, starting at `t0` (unix ms): the usage, and the user
/// messages (one of them a `/compact`).
pub fn build(t0: u64) -> (ThreadTokenUsage, Vec<UserIn>) {
    let opus = "claude-opus-4-5";
    let sonnet = "claude-sonnet-4-5";
    let mut b = Builder {
        usage: ThreadTokenUsage { requests: Vec::new(), turns: Vec::new() },
        users: Vec::new(),
        item: 0,
        cached: 0,
        turn_from: 0,
    };
    let s = 1000;
    // 1: reading around, six requests.
    b.user(t0, "Look at the failing tests in the parser and tell me why they fail");
    b.cached = 0;
    b.request(t0 + 4 * s, opus, 24_000, 300);
    for (i, write) in [1_800, 3_200, 900, 2_400, 600].into_iter().enumerate() {
        b.request(t0 + (12 + 9 * i as u64) * s, opus, write, 200 + 150 * i as u64);
    }
    b.end(t0 + 60 * s);
    // 2: a subagent explores while the main agent waits.
    let t = t0 + 4 * MIN;
    b.user(t, "Have an agent find every caller of parse_header");
    b.request(t + 5 * s, opus, 1_200, 400);
    for i in 0..3 {
        b.subagent(t + (15 + 20 * i) * s, "toolu_explore", 8_000 * i, 9_000, 900);
    }
    b.request(t + 80 * s, opus, 3_800, 700);
    b.request(t + 95 * s, opus, 1_100, 1_400);
    b.end(t + 100 * s);
    // 3: ten requests of edits.
    let t = t0 + 8 * MIN;
    b.user(t, "Fix them, and add a test for the empty header");
    for i in 0..10u64 {
        b.request(t + (6 + 14 * i) * s, opus, 800 + 300 * (i % 4), 500 + 90 * i);
    }
    b.end(t + 150 * s);
    // 4: two hours later: the cache has expired and is written again.
    let t = t0 + 2 * 60 * MIN + 15 * MIN;
    b.user(t, "Back. Run the whole suite again?");
    let size = b.cached;
    b.cached = 0;
    b.request(t + 5 * s, opus, size, 250);
    b.request(t + 25 * s, opus, 2_000, 600);
    b.request(t + 40 * s, opus, 400, 800);
    b.end(t + 45 * s);
    // 5: a /compact.
    let t = t0 + 2 * 60 * MIN + 19 * MIN;
    let before = b.cached;
    b.user(t, "/compact");
    if let Some(u) = b.users.last_mut() {
        u.compact = Some((Some(before), Some(16_000)));
    }
    b.cached = 0;
    b.request(t + 20 * s, opus, 16_000, 2_200);
    b.end(t + 30 * s);
    // 6: on Sonnet now.
    let t = t0 + 2 * 60 * MIN + 22 * MIN;
    b.user(t, "Switch to Sonnet and tidy up the docs");
    b.cached = 0;
    b.request(t + 6 * s, sonnet, 17_000, 400);
    for i in 0..4u64 {
        b.request(t + (18 + 10 * i) * s, sonnet, 700, 300 + 200 * i);
    }
    b.end(t + 70 * s);
    (b.usage, b.users)
}

/// A longer 22-turn multi-session fixture with several idle gaps, cache expiries,
/// subagents, two compactions and a model switch, for verifying scrolling overflow.
pub fn build_long(t0: u64) -> (ThreadTokenUsage, Vec<UserIn>) {
    let opus = "claude-opus-4-5";
    let sonnet = "claude-sonnet-4-5";
    let mut b = Builder {
        usage: ThreadTokenUsage { requests: Vec::new(), turns: Vec::new() },
        users: Vec::new(),
        item: 0,
        cached: 0,
        turn_from: 0,
    };
    let s = 1000;
    let prompts = [
        "Inspect the parser crate and list the failing edge cases",
        "Check how streaming headers are buffered across chunks",
        "Have an agent search for every caller of decode_frame",
        "Sketch a zero-copy slice design for header tokens",
        "Implement the zero-copy parser in src/parser.rs",
        "Add unit tests for split UTF-8 boundaries and empty lines",
        "Run the benchmark suite and compare allocations",
        "Tighten the hot loop so it avoids cloning header names",
        "Back after lunch: review the diff and check clippy warnings",
        "Wire the new decoder into the connection pool",
        "Trace why the keep-alive test timed out on chunked bodies",
        "Fix the EOF flush path and add a regression test",
        "Have an agent audit error messages for consistency",
        "/compact",
        "Continue with the streaming trailer implementation",
        "Add fuzz targets for malformed chunk lengths",
        "Morning check-in: inspect yesterday's fuzz findings",
        "Clamp oversized chunk headers before allocating",
        "Switch to Sonnet for the changelog and migration guide",
        "Update examples in README to show the streaming API",
        "/compact",
        "Run the full test suite and verify release build",
    ];
    let mut t = t0;
    let mut model = opus;
    for (i, prompt) in prompts.iter().enumerate() {
        // Insert realistic idle gaps (both short warm gaps and long cache-expired ones).
        let gap_min = match i {
            0 => 0,
            3 | 6 | 11 | 15 | 19 => 12,
            8 => 55,
            16 => 540, // 9h overnight break -> cache expired
            _ => 3,
        };
        t += gap_min * MIN;
        if i == 18 {
            model = sonnet;
        }
        let is_compact = *prompt == "/compact";
        let before = b.cached;
        b.user(t, prompt);
        if is_compact {
            if let Some(u) = b.users.last_mut() {
                u.compact = Some((Some(before), Some(28_000)));
            }
            b.cached = 0;
            b.request(t + 18 * s, model, 28_000, 1_800);
            b.end(t + 26 * s);
            t += 30 * s;
            continue;
        }
        // On the first turn after a long expired break, rewrite the whole cache.
        if gap_min >= 50 {
            let size = b.cached.max(48_000);
            b.cached = 0;
            b.request(t + 5 * s, model, size, 450);
        } else if i == 0 {
            b.request(t + 4 * s, model, 36_000, 350);
        }
        let reqs = match i % 5 {
            0 => 4,
            1 => 2,
            2 => 6,
            3 => 3,
            _ => 9,
        };
        for r in 0..reqs {
            b.request(
                t + (10 + 11 * r) * s,
                model,
                1_400 + 600 * ((i as u64 + r) % 4),
                320 + 180 * r,
            );
        }
        if i == 2 || i == 12 {
            for k in 0..3u64 {
                b.subagent(t + (15 + 16 * k) * s, "toolu_explore", 9_000 * k, 11_000, 850);
            }
        }
        let dur = (16 + 11 * reqs) * s;
        b.end(t + dur);
        t += dur;
    }
    (b.usage, b.users)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{input_from, model};

    #[test]
    fn the_fixture_has_everything_the_pane_draws() {
        let (usage, users) = build(1_000_000);
        let ends = Vec::new();
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = input_from("fixture", "hal.claude", false, &usage, &turn_log, &ends, users);
        let built = model::build(&input);
        assert_eq!(built.turns.len(), 6);
        assert_eq!(built.gaps.len(), 1);
        assert!(built.gaps[0].expired);
        assert!(built.turns[3].rewrite().is_some());
        assert!(built.sub.cost.unwrap() > 0.);
        assert!(
            built.markers.iter().any(|m| matches!(m.kind, model::MarkerKind::Compaction { .. }))
        );
        assert!(
            built.markers.iter().any(|m| matches!(m.kind, model::MarkerKind::ModelSwitch { .. }))
        );
        assert!(built.saved().unwrap() > 0.);
    }
}
