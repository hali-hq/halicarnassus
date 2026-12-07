//! A desktop view's hovers and slider stops (`Request::ViewHover`,
//! `ViewSlide`), coalesced per view so its plugin hears the latest of each
//! at most once a batch. Pure: the caller keeps the timer.

use std::collections::BTreeMap;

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
