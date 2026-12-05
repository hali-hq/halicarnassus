//! How much a paired computer may ask of a desktop view's payload events
//! (`Request::ViewHover`, `ViewSlide`, `ViewSplit`, `ViewDrop`,
//! `ViewInputKey`), on this Mac's main thread: a budget per connection, and
//! hovers and slider stops coalesced per view. Pure: the caller keeps the
//! clock and the timer.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Events a connection may send a second, on average.
const RATE: f64 = 120.;
/// And at most at once.
const BURST: f64 = 240.;
/// How often dropped events are logged, at most.
const LOG_EVERY: Duration = Duration::from_secs(1);

/// A connection's budget for payload events: a token bucket.
#[derive(Debug)]
pub struct Budget {
    tokens: f64,
    at: Instant,
    /// Dropped since the last log line.
    dropped: u64,
    logged: Option<Instant>,
}

/// What [`Budget::take`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Spent {
    Ok,
    /// Over budget: drop it.
    Dropped,
    /// Over budget, and time to say so: this many dropped since the last
    /// time (this one included).
    DroppedLog(u64),
}

impl Budget {
    pub fn new(now: Instant) -> Self {
        Budget { tokens: BURST, at: now, dropped: 0, logged: None }
    }

    /// Spend one event at `now`.
    pub fn take(&mut self, now: Instant) -> Spent {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * RATE).min(BURST);
        self.at = now;
        if self.tokens >= 1. {
            self.tokens -= 1.;
            return Spent::Ok;
        }
        self.dropped += 1;
        if self.logged.is_some_and(|at| now.saturating_duration_since(at) < LOG_EVERY) {
            return Spent::Dropped;
        }
        self.logged = Some(now);
        Spent::DroppedLog(std::mem::take(&mut self.dropped))
    }
}

/// A coalesced event's kind: what its name means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Paced {
    /// A hover handler's action.
    Hover,
    /// A slider's prefix.
    Slide,
}

/// Hovers and slider stops accepted and not dispatched yet, per view: the
/// latest per hover or slider wins. Each is held for one mount (its
/// `view_id`, unique to it), and is checked again against that view when it
/// goes.
#[derive(Debug, Default)]
pub struct Coalesced {
    /// By view (connection, handle): the mount's `view_id`, and by kind and
    /// name, the value (a hover's 1 for in, 0 for out; a slider's stop).
    pending: BTreeMap<(u64, u64), (u64, ByName)>,
}

/// A view's held values, by kind and name.
type ByName = BTreeMap<(Paced, String), u32>;

/// One held: its kind, name and value.
pub type Held = (Paced, String, u32);

impl Coalesced {
    /// Hold `value` for mount `view_id` (at `view`)'s `name` of `kind`,
    /// replacing one held. What an earlier mount at `view` left goes.
    pub fn offer(&mut self, view: (u64, u64), view_id: u64, kind: Paced, name: &str, value: u32) {
        let held = self.pending.entry(view).or_insert_with(|| (view_id, BTreeMap::new()));
        if held.0 != view_id {
            *held = (view_id, BTreeMap::new());
        }
        held.1.insert((kind, name.to_owned()), value);
    }

    /// Everything held, by view and mount.
    pub fn take(&mut self) -> Vec<((u64, u64), u64, Vec<Held>)> {
        std::mem::take(&mut self.pending)
            .into_iter()
            .map(|(view, (view_id, held))| (view, view_id, flatten(held)))
            .collect()
    }

    /// What's held for `view`, and its mount.
    pub fn take_view(&mut self, view: (u64, u64)) -> Option<(u64, Vec<Held>)> {
        self.pending.remove(&view).map(|(view_id, held)| (view_id, flatten(held)))
    }

    /// The view at `view` ended: what it held goes.
    pub fn forget(&mut self, view: (u64, u64)) {
        self.pending.remove(&view);
    }

    /// Forget connection `conn`'s.
    pub fn closed(&mut self, conn: u64) {
        self.pending.retain(|(c, _), _| *c != conn);
    }
}

fn flatten(held: ByName) -> Vec<Held> {
    held.into_iter().map(|((kind, name), value)| (kind, name, value)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_allows_a_burst_then_its_rate() {
        let start = Instant::now();
        let mut budget = Budget::new(start);
        for _ in 0..240 {
            assert_eq!(budget.take(start), Spent::Ok);
        }
        assert_eq!(budget.take(start), Spent::DroppedLog(1), "the first drop is logged");
        assert_eq!(budget.take(start), Spent::Dropped, "then not again within the second");
        let later = start + Duration::from_millis(500);
        for _ in 0..60 {
            assert_eq!(budget.take(later), Spent::Ok, "120 a second come back");
        }
        assert_eq!(budget.take(later), Spent::Dropped);
        let much_later = start + Duration::from_secs(3);
        assert_eq!(budget.take(much_later), Spent::Ok);
        for _ in 0..239 {
            budget.take(much_later);
        }
        assert_eq!(budget.take(much_later), Spent::DroppedLog(3), "counted since the last line");
    }

    #[test]
    fn coalescing_keeps_the_last_of_each_for_one_mount() {
        let mut held = Coalesced::default();
        held.offer((1, 5), 900, Paced::Hover, "h", 1);
        held.offer((1, 5), 900, Paced::Hover, "h", 0);
        held.offer((1, 5), 900, Paced::Slide, "idle", 2);
        held.offer((1, 5), 900, Paced::Slide, "idle", 7);
        held.offer((1, 5), 900, Paced::Hover, "g", 1);
        held.offer((2, 5), 901, Paced::Hover, "h", 1);
        held.offer((1, 6), 902, Paced::Hover, "h", 1);
        held.closed(2);
        held.forget((1, 6));
        let hover = |name: &str, value| (Paced::Hover, name.to_owned(), value);
        assert_eq!(
            held.take(),
            [((1, 5), 900, vec![hover("g", 1), hover("h", 0), (Paced::Slide, "idle".into(), 7)])]
        );
        assert!(held.take().is_empty());
        // A new mount at the same handle starts afresh.
        held.offer((1, 5), 900, Paced::Hover, "h", 1);
        held.offer((1, 5), 903, Paced::Hover, "g", 1);
        assert_eq!(held.take_view((1, 5)), Some((903, vec![hover("g", 1)])));
        assert_eq!(held.take_view((1, 5)), None);
    }
}
