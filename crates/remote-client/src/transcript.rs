//! One open thread's transcript: the stretch of it the caller holds, kept
//! up with [`Event::Items`](hal_remote_proto::Event::Items) deltas, and what
//! changed since the caller last looked, as raw [`proto::Item`]s.

use std::{collections::BTreeSet, sync::Arc};

use hal_remote_proto as proto;

/// The most items held per thread: past it (and some slack), the oldest go
/// (and can be read again by scrolling back).
pub const MAX_HELD_ITEMS: usize = 2_000;
const MAX_HELD: usize = MAX_HELD_ITEMS;
/// How far past [`MAX_HELD`] before trimming. Trimming reshapes the app's
/// list (a full resend), so it happens once per this many items, not on every
/// delta of a long thread.
const TRIM_SLACK: usize = 250;
/// The most held once the user scrolled back: trimming the oldest would take
/// away what they're reading, so it waits for this higher cap, and scrolling
/// back stops there.
const MAX_SCROLLED_BACK: usize = 4 * MAX_HELD;

/// What applying a delta found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Applied {
    Ok,
    /// Items are missing between what's held and what came: open it again.
    Resync,
}

#[derive(Debug, Default)]
pub(crate) struct Transcript {
    /// Items before `items[0]` that the Mac still has.
    earlier: u64,
    /// Item `earlier + i` at `i`.
    items: Vec<Arc<proto::Item>>,
    /// A transcript reply arrived since it was (re)opened.
    loaded: bool,
    loading_earlier: bool,
    error: Option<String>,
    /// The app must replace its whole list.
    reset: bool,
    /// Places (from 0) whose item changed or was added.
    changed: BTreeSet<usize>,
    /// Something else in the patch changed (length, loading, error).
    touched: bool,
    /// A delta didn't fit; deltas are ignored until a reopen replaces it all.
    stale: bool,
    /// The user scrolled back (earlier items were loaded) since it was last
    /// (re)opened.
    scrolled_back: bool,
    /// Not followed: opening it would mark it seen on this host, so it waits
    /// for the user to look ([`crate::Session::mark_seen`]).
    waiting_for_visit: bool,
    /// Pages of earlier items read since it was (re)opened: each next one
    /// asks for twice as many ([`Transcript::earlier_count`]).
    pages: u32,
}

/// What changed in an open thread's transcript since the last patch.
///
/// The caller keeps a list of items from place `earlier` on. With `reset`,
/// it replaces the whole list with `items`. Otherwise it replaces each item
/// at its place (`ix`, from the thread's start), or adds it at the end, then
/// drops any at or past `len`. Items keep their [`proto::Item::id`] for the
/// thread's life, so an id can key the caller's own state (a row expanded, a
/// detail fetched).
#[derive(Clone, Debug, PartialEq)]
pub struct RawPatch {
    pub thread: String,
    pub reset: bool,
    /// The place of the first item held.
    pub earlier: u64,
    /// The place past the last item held.
    pub len: u64,
    /// The items, changed or (with `reset`) all; each `ix` is its place.
    pub items: Vec<Arc<proto::Item>>,
    /// A transcript reply has come since it was (re)opened.
    pub loaded: bool,
    pub loading_earlier: bool,
    pub error: Option<String>,
    /// Not followed until the user looks at it (see
    /// [`crate::Session::open_thread`]): what's held may be out of date.
    pub waiting_for_visit: bool,
}

impl Transcript {
    /// A transcript waiting for its first reply.
    pub(crate) fn new() -> Self {
        Transcript { reset: true, ..Transcript::default() }
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// The first item held, for asking what comes before it.
    pub(crate) fn first_id(&self) -> Option<u64> {
        self.items.first().map(|item| item.id)
    }

    pub(crate) fn can_load_earlier(&self) -> bool {
        self.loaded
            && self.earlier > 0
            && !self.loading_earlier
            && self.items.len() < MAX_SCROLLED_BACK
    }

    /// How many earlier items to ask for next: `first`, doubled for each
    /// page read since it was (re)opened, and at most `max`. Someone who
    /// keeps scrolling back gets there in fewer round trips.
    pub(crate) fn earlier_count(&self, first: u32, max: u32) -> u32 {
        first.saturating_mul(2u32.saturating_pow(self.pages)).min(max)
    }

    /// The end of the transcript, as an open (or reopen) returned it:
    /// diffs against what's already held when the window overlaps on matching
    /// ids (including a forward shift when a turn ran while away), falling
    /// back to replacing everything otherwise.
    pub(crate) fn replace(&mut self, transcript: proto::Transcript) {
        let mut incoming: Vec<Arc<proto::Item>> =
            transcript.items.into_iter().map(Arc::new).collect();
        incoming.sort_by_key(|item| item.ix);
        let state_changed =
            !self.loaded || self.loading_earlier || self.error.is_some() || self.waiting_for_visit;
        let overlap_offset = if self.loaded && !self.reset && !self.stale {
            transcript
                .earlier
                .checked_sub(self.earlier)
                .and_then(|d| usize::try_from(d).ok())
                .filter(|&offset| {
                    offset <= self.items.len()
                        && offset.saturating_add(incoming.len()) >= self.items.len()
                        && self.items[offset..]
                            .iter()
                            .zip(&incoming)
                            .all(|(old, new)| old.id == new.id)
                })
        } else {
            None
        };
        self.loaded = true;
        self.loading_earlier = false;
        self.error = None;
        self.stale = false;
        self.scrolled_back = false;
        self.waiting_for_visit = false;
        self.pages = 0;
        if let Some(offset) = overlap_offset {
            for (i, new) in incoming.into_iter().enumerate() {
                let place = offset + i;
                if let Some(old) = self.items.get_mut(place) {
                    if *old != new {
                        *old = new;
                        self.changed.insert(place);
                    }
                } else {
                    self.items.push(new);
                    self.changed.insert(place);
                }
            }
            if state_changed {
                self.touched = true;
            }
        } else {
            self.earlier = transcript.earlier;
            self.items = incoming;
            self.reset = true;
            self.changed.clear();
        }
        self.trim();
    }

    /// Not followed until the user looks (see `waiting_for_visit`).
    pub(crate) fn wait_for_visit(&mut self) {
        if !self.waiting_for_visit {
            self.waiting_for_visit = true;
            self.touched = true;
        }
    }

    /// The user looked: it's opened again, so it's followed once that
    /// reply comes.
    pub(crate) fn visited(&mut self) {
        if self.waiting_for_visit {
            self.waiting_for_visit = false;
            self.touched = true;
        }
    }

    /// The revision of item `id`, if it's held and has one.
    pub(crate) fn rev_of(&self, id: u64) -> Option<u64> {
        let item = self.items.iter().rev().find(|item| item.id == id)?;
        item.meta.as_ref().map(|meta| meta.rev)
    }

    /// Items from before the first one held.
    pub(crate) fn prepend(&mut self, transcript: proto::Transcript) {
        self.loading_earlier = false;
        self.touched = true;
        let mut items: Vec<Arc<proto::Item>> = transcript
            .items
            .into_iter()
            .filter(|item| item.ix < self.earlier)
            .map(Arc::new)
            .collect();
        if items.is_empty() {
            // Nothing more: the Mac has nothing before what's held.
            self.earlier = transcript.earlier.min(self.earlier);
            return;
        }
        items.sort_by_key(|item| item.ix);
        // They must run on, without a gap, into what's held.
        let runs_on = items.windows(2).all(|w| w[0].ix + 1 == w[1].ix)
            && items.last().is_some_and(|last| last.ix + 1 == self.earlier);
        if !runs_on {
            self.error = Some("The computer sent earlier items with a gap".to_owned());
            return;
        }
        self.earlier = items[0].ix;
        self.scrolled_back = true;
        self.pages = self.pages.saturating_add(1);
        items.append(&mut self.items);
        self.items = items;
        self.reset = true;
        self.changed.clear();
    }

    pub(crate) fn set_loading_earlier(&mut self) {
        self.loading_earlier = true;
        self.touched = true;
    }

    /// Stop waiting for a first reply that won't come.
    pub(crate) fn fail_if_unloaded(&mut self, error: &str) {
        if !self.loaded {
            self.fail(error.to_owned());
        }
    }

    pub(crate) fn fail(&mut self, error: String) {
        self.loading_earlier = false;
        self.error = Some(error);
        self.touched = true;
    }

    /// An [`Event::Items`](proto::Event::Items) delta: replace items by
    /// place, add new ones at the end, drop any past `len`.
    pub(crate) fn apply(&mut self, mut items: Vec<proto::Item>, len: u64) -> Applied {
        if !self.loaded || self.stale {
            // Before the reply that (re)opens it: that reply is newer.
            return Applied::Ok;
        }
        items.sort_by_key(|item| item.ix);
        for item in items {
            let Some(place) = item.ix.checked_sub(self.earlier) else {
                // Before the stretch held: the app reads it if it scrolls back.
                continue;
            };
            let place = usize::try_from(place).unwrap_or(usize::MAX);
            match self.items.get(place) {
                Some(held) if held.id == item.id => {
                    self.items[place] = Arc::new(item);
                    self.changed.insert(place);
                }
                Some(_) => {
                    // Something was inserted (or moved) here: reshape the list.
                    if let Some(old) = self.items.iter().position(|held| held.id == item.id) {
                        self.items.remove(old);
                    }
                    let place = place.min(self.items.len());
                    self.items.insert(place, Arc::new(item));
                    self.reset = true;
                }
                None if place == self.items.len() => {
                    self.items.push(Arc::new(item));
                    self.changed.insert(place);
                }
                None => return self.go_stale(),
            }
        }
        let keep = usize::try_from(len.saturating_sub(self.earlier)).unwrap_or(usize::MAX);
        if self.items.len() > keep {
            self.items.truncate(keep);
            self.touched = true;
        } else if self.items.len() < keep {
            return self.go_stale();
        }
        self.trim();
        Applied::Ok
    }

    /// Ask for one reopen, and ignore deltas until it comes.
    fn go_stale(&mut self) -> Applied {
        self.stale = true;
        Applied::Resync
    }

    /// Drop the oldest items down to the cap ([`MAX_HELD`], or
    /// [`MAX_SCROLLED_BACK`] once the user scrolled back), once past it by
    /// the slack.
    fn trim(&mut self) {
        let cap = if self.scrolled_back { MAX_SCROLLED_BACK } else { MAX_HELD };
        if self.items.len() <= cap + TRIM_SLACK {
            return;
        }
        let extra = self.items.len() - cap;
        self.items.drain(..extra);
        self.earlier += extra as u64;
        self.reset = true;
        self.changed.clear();
    }

    /// Send all of it again with the next patch.
    pub(crate) fn report_all(&mut self) {
        self.reset = true;
    }

    /// Mark the items `which` picks as changed: they're drawn differently
    /// now (the plugin names a `hal call` row shows changed, say).
    pub(crate) fn redraw(&mut self, which: fn(&proto::Item) -> bool) {
        for (i, item) in self.items.iter().enumerate() {
            if which(item) {
                self.changed.insert(i);
            }
        }
    }

    /// What changed since the last patch, if anything did.
    pub(crate) fn take_patch(&mut self, thread: &str) -> Option<RawPatch> {
        if !self.reset && !self.touched && self.changed.is_empty() {
            return None;
        }
        let earlier = self.earlier;
        let place = |i: usize| earlier + i as u64;
        // Each at its place: what the caller follows, whatever `ix` the host
        // sent. Share the `Arc` with zero deep-clones when `ix` already matches.
        let at = |i: usize, item: &mut Arc<proto::Item>| -> Arc<proto::Item> {
            let want = place(i);
            if item.ix != want {
                Arc::make_mut(item).ix = want;
            }
            Arc::clone(item)
        };
        let items = if self.reset {
            self.items.iter_mut().enumerate().map(|(i, item)| at(i, item)).collect()
        } else {
            self.changed.iter().filter_map(|&i| Some(at(i, self.items.get_mut(i)?))).collect()
        };
        let patch = RawPatch {
            thread: thread.to_owned(),
            reset: self.reset,
            earlier,
            len: place(self.items.len()),
            items,
            loaded: self.loaded,
            loading_earlier: self.loading_earlier,
            error: self.error.clone(),
            waiting_for_visit: self.waiting_for_visit,
        };
        self.reset = false;
        self.touched = false;
        self.changed.clear();
        Some(patch)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn notice(id: u64, ix: u64, text: &str) -> proto::Item {
        proto::Item {
            id,
            ix,
            at: None,
            kind: proto::ItemKind::Notice {
                text: text.into(),
                error: false,
                divider: false,
                folder_gone: None,
            },
            meta: None,
        }
    }

    fn texts(t: &Transcript) -> Vec<String> {
        t.items
            .iter()
            .map(|item| match &item.kind {
                proto::ItemKind::Notice { text, .. } => text.clone(),
                _ => String::new(),
            })
            .collect()
    }

    /// The caller's list, kept the way [`RawPatch`]'s docs say.
    pub(crate) fn follow(list: &mut Vec<Arc<proto::Item>>, patch: RawPatch) {
        if patch.reset {
            *list = patch.items;
            return;
        }
        for item in patch.items {
            let at = usize::try_from(item.ix - patch.earlier).unwrap();
            if at < list.len() {
                list[at] = item;
            } else {
                assert_eq!(at, list.len(), "new items come in order");
                list.push(item);
            }
        }
        list.truncate(usize::try_from(patch.len - patch.earlier).unwrap());
    }

    impl Transcript {
        fn patch(&mut self) -> Option<RawPatch> {
            self.take_patch("t")
        }
    }

    fn opened(earlier: u64, items: Vec<proto::Item>) -> Transcript {
        let mut t = Transcript::new();
        t.replace(proto::Transcript { thread: "t".into(), items, earlier });
        t
    }

    #[test]
    fn deltas_replace_append_and_cut() {
        let mut t = opened(10, vec![notice(1, 10, "a"), notice(2, 11, "b")]);
        let mut list = Vec::new();
        follow(&mut list, t.patch().unwrap());
        assert_eq!(list.len(), 2);
        assert!(t.patch().is_none(), "nothing changed since");

        assert_eq!(t.apply(vec![notice(3, 12, "c"), notice(2, 11, "B")], 13), Applied::Ok);
        let patch = t.patch().unwrap();
        assert!(!patch.reset);
        assert_eq!(patch.items.iter().map(|i| i.ix).collect::<Vec<_>>(), [11, 12]);
        follow(&mut list, patch);
        assert_eq!(texts(&t), ["a", "B", "c"]);
        assert_eq!(list.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 3]);

        // The thread was rewound to two items, then grew again.
        assert_eq!(t.apply(vec![], 12), Applied::Ok);
        assert_eq!(t.apply(vec![notice(4, 12, "d")], 13), Applied::Ok);
        follow(&mut list, t.patch().unwrap());
        assert_eq!(list.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 4]);
    }

    #[test]
    fn a_gap_or_shortfall_asks_for_a_reopen_once() {
        let mut t = opened(0, vec![notice(1, 0, "a")]);
        assert_eq!(t.apply(vec![notice(3, 2, "c")], 3), Applied::Resync);
        // Later deltas wait for the reopen rather than asking again.
        assert_eq!(t.apply(vec![notice(4, 3, "d")], 4), Applied::Ok);
        t.replace(proto::Transcript {
            thread: "t".into(),
            items: vec![notice(4, 3, "d")],
            earlier: 3,
        });
        assert_eq!(t.apply(vec![notice(5, 4, "e")], 5), Applied::Ok);
        assert_eq!(t.len(), 2);
        let mut t = opened(0, vec![notice(1, 0, "a")]);
        assert_eq!(t.apply(vec![], 2), Applied::Resync);
    }

    #[test]
    fn an_insert_reshapes_the_list() {
        let mut t = opened(0, vec![notice(1, 0, "a"), notice(2, 1, "b")]);
        t.patch();
        assert_eq!(t.apply(vec![notice(9, 1, "new"), notice(2, 2, "b")], 3), Applied::Ok);
        let patch = t.patch().unwrap();
        assert!(patch.reset);
        let shape: Vec<_> = patch.items.iter().map(|i| (i.id, i.ix)).collect();
        assert_eq!(shape, [(1, 0), (9, 1), (2, 2)]);
    }

    #[test]
    fn earlier_items_go_in_front() {
        let mut t = opened(2, vec![notice(3, 2, "c")]);
        t.patch();
        assert!(t.can_load_earlier());
        t.set_loading_earlier();
        assert!(!t.can_load_earlier());
        assert!(t.patch().unwrap().loading_earlier);
        t.prepend(proto::Transcript {
            thread: "t".into(),
            items: vec![notice(1, 0, "a"), notice(2, 1, "b")],
            earlier: 0,
        });
        let patch = t.patch().unwrap();
        assert!(patch.reset && !patch.loading_earlier);
        assert_eq!(patch.earlier, 0);
        assert_eq!(texts(&t), ["a", "b", "c"]);
        assert!(!t.can_load_earlier());
    }

    #[test]
    fn each_page_back_asks_for_twice_as_many_until_a_reopen() {
        let mut t = opened(1000, vec![notice(1001, 1000, "x")]);
        let mut asked = vec![t.earlier_count(60, 480)];
        for _ in 0..5 {
            let first = t.earlier - 1;
            t.set_loading_earlier();
            t.prepend(proto::Transcript {
                thread: "t".into(),
                items: vec![notice(first + 1, first, "old")],
                earlier: first,
            });
            asked.push(t.earlier_count(60, 480));
        }
        assert_eq!(asked, [60, 120, 240, 480, 480, 480]);
        // A page that brings nothing doesn't count.
        t.set_loading_earlier();
        t.prepend(proto::Transcript { thread: "t".into(), items: vec![], earlier: 0 });
        assert_eq!(t.earlier_count(60, u32::MAX), 60 * 32);
        // A reopen starts over.
        t.replace(proto::Transcript {
            thread: "t".into(),
            items: vec![notice(1001, 1000, "x")],
            earlier: 1000,
        });
        assert_eq!(t.earlier_count(60, 480), 60);
    }

    #[test]
    fn earlier_items_with_a_gap_are_refused() {
        let mut t = opened(5, vec![notice(6, 5, "f")]);
        t.set_loading_earlier();
        t.prepend(proto::Transcript {
            thread: "t".into(),
            items: vec![notice(1, 0, "a")],
            earlier: 0,
        });
        let patch = t.patch().unwrap();
        assert_eq!(patch.earlier, 5);
        assert!(patch.error.is_some() && !patch.loading_earlier);
    }

    #[test]
    fn only_the_newest_items_are_held_trimmed_in_batches() {
        let over = (MAX_HELD + TRIM_SLACK) as u64;
        let mut t = opened(0, (0..over).map(|i| notice(i, i, "x")).collect());
        assert_eq!(t.len(), MAX_HELD + TRIM_SLACK, "within the slack: kept");
        t.patch();
        // One more trims back to the cap, in one reshape...
        assert_eq!(t.apply(vec![notice(over, over, "y")], over + 1), Applied::Ok);
        let patch = t.patch().unwrap();
        assert!(patch.reset);
        assert_eq!(patch.items.len(), MAX_HELD);
        assert_eq!(patch.earlier, over + 1 - MAX_HELD as u64);
        // ...and the next delta is a small patch again.
        assert_eq!(t.apply(vec![notice(over + 1, over + 1, "z")], over + 2), Applied::Ok);
        let patch = t.patch().unwrap();
        assert!(!patch.reset && patch.items.len() == 1);
    }

    #[test]
    fn what_the_user_scrolled_back_to_isnt_trimmed_away() {
        let held = MAX_HELD as u64;
        let first = 10_000;
        let mut t = opened(first, (first..first + held).map(|i| notice(i, i, "x")).collect());
        t.set_loading_earlier();
        let older = (first - 100..first).map(|i| notice(i, i, "old")).collect();
        t.prepend(proto::Transcript { thread: "t".into(), items: older, earlier: first - 100 });
        t.patch();
        // A long stream after scrolling back: small patches, the old items stay.
        for ix in (first + held..).take(TRIM_SLACK * 2) {
            assert_eq!(t.apply(vec![notice(ix, ix, "new")], ix + 1), Applied::Ok);
            assert!(!t.patch().unwrap().reset);
        }
        assert_eq!(t.first_id(), Some(first - 100));
        // Scrolling back stops at the higher cap.
        let mut far = opened(0, vec![]);
        far.items = (0..MAX_SCROLLED_BACK as u64).map(|i| Arc::new(notice(i, i, "x"))).collect();
        far.earlier = 5;
        assert!(!far.can_load_earlier());
    }

    #[test]
    fn deltas_before_the_first_reply_are_dropped() {
        let mut t = Transcript::new();
        assert_eq!(t.apply(vec![notice(1, 0, "a")], 1), Applied::Ok);
        let patch = t.patch().unwrap();
        assert!(patch.reset && !patch.loaded && patch.items.is_empty());
        let patch = opened(0, vec![notice(1, 0, "x")]).patch().unwrap();
        assert!(matches!(patch.items[0].kind, proto::ItemKind::Notice { .. }));
    }

    #[test]
    fn patches_share_items_by_arc_without_deep_cloning() {
        let mut t = opened(2, vec![notice(3, 2, "c"), notice(4, 3, "d")]);
        let reset = t.patch().unwrap();
        assert!(reset.reset);
        assert!(Arc::ptr_eq(&t.items[0], &reset.items[0]));
        assert!(Arc::ptr_eq(&t.items[1], &reset.items[1]));

        assert_eq!(t.apply(vec![notice(5, 4, "e")], 5), Applied::Ok);
        let delta = t.patch().unwrap();
        assert!(!delta.reset && delta.items.len() == 1);
        assert!(Arc::ptr_eq(&t.items[2], &delta.items[0]));

        t.set_loading_earlier();
        t.prepend(proto::Transcript {
            thread: "t".into(),
            items: vec![notice(1, 0, "a"), notice(2, 1, "b")],
            earlier: 0,
        });
        let prepended = t.patch().unwrap();
        assert!(prepended.reset);
        assert!(Arc::ptr_eq(&reset.items[0], &prepended.items[2]));
        assert!(Arc::ptr_eq(&reset.items[1], &prepended.items[3]));
        assert!(Arc::ptr_eq(&delta.items[0], &prepended.items[4]));
    }

    #[test]
    fn replace_diffs_unchanged_and_trailing_updates_and_resets_on_reshape() {
        let initial: Vec<proto::Item> =
            (0..200u64).map(|i| notice(i + 1, i, &format!("msg-{i}"))).collect();
        let mut t = opened(0, initial.clone());
        let mut list = Vec::new();
        let first = t.patch().unwrap();
        assert!(first.reset);
        assert_eq!(first.items.len(), 200);
        follow(&mut list, first);

        // Reconnect with 200 identical items: no reset, no patch emitted at all.
        t.replace(proto::Transcript { thread: "t".into(), items: initial.clone(), earlier: 0 });
        assert!(t.patch().is_none(), "200 unchanged items must emit zero items");

        // Reconnect with 199 unchanged + 1 updated + 2 appended: reset == false, 3 items only.
        let mut grown = initial.clone();
        grown[199] = notice(200, 199, "msg-199-updated");
        grown.push(notice(201, 200, "msg-200"));
        grown.push(notice(202, 201, "msg-201"));
        t.replace(proto::Transcript { thread: "t".into(), items: grown.clone(), earlier: 0 });
        let patch = t.patch().unwrap();
        assert!(!patch.reset, "diffable reconnect must keep reset == false");
        assert_eq!(patch.items.len(), 3);
        assert_eq!(patch.len, 202);
        follow(&mut list, patch);
        assert_eq!(list.len(), 202);
        assert_eq!(texts(&t)[199], "msg-199-updated");
        assert_eq!(texts(&t)[201], "msg-201");

        // Forward sliding window (e.g. a turn ran while backgrounded): diffs cleanly without reset.
        let mut shifted: Vec<proto::Item> =
            (5..205u64).map(|i| notice(i + 1, i, &format!("msg-{i}"))).collect();
        shifted[199 - 5] = notice(200, 199, "msg-199-updated");
        t.replace(proto::Transcript { thread: "t".into(), items: shifted, earlier: 5 });
        let patch = t.patch().unwrap();
        assert!(!patch.reset, "overlapping forward shift must diff without reset");
        assert_eq!(patch.earlier, 0);
        assert_eq!(patch.len, 205);
        assert_eq!(patch.items.len(), 3, "only newly appended items 202..205 emit");
        follow(&mut list, patch);
        assert_eq!(list.len(), 205);

        // Forward gap past held items: falls back to full reset.
        let gapped: Vec<proto::Item> =
            (210..220u64).map(|i| notice(i + 1, i, &format!("msg-{i}"))).collect();
        t.replace(proto::Transcript { thread: "t".into(), items: gapped, earlier: 210 });
        let patch = t.patch().unwrap();
        assert!(patch.reset, "gap past held items must fall back to reset");
        assert_eq!(patch.earlier, 210);
        follow(&mut list, patch);

        // Backward `earlier` shift: falls back to full reset.
        let earlier_back: Vec<proto::Item> =
            (205..220u64).map(|i| notice(i + 1, i, &format!("msg-{i}"))).collect();
        t.replace(proto::Transcript { thread: "t".into(), items: earlier_back, earlier: 205 });
        let patch = t.patch().unwrap();
        assert!(patch.reset, "backward earlier shift must fall back to reset");
        assert_eq!(patch.earlier, 205);
        follow(&mut list, patch);

        // Item id shifted in place: falls back to full reset.
        let mut id_changed: Vec<proto::Item> =
            (205..220u64).map(|i| notice(i + 1, i, &format!("msg-{i}"))).collect();
        id_changed[5] = notice(9999, 210, "replaced-id");
        t.replace(proto::Transcript {
            thread: "t".into(),
            items: id_changed.clone(),
            earlier: 205,
        });
        let patch = t.patch().unwrap();
        assert!(patch.reset, "shifted item id must fall back to reset");
        follow(&mut list, patch);

        // Items shrank: falls back to full reset.
        id_changed.truncate(5);
        t.replace(proto::Transcript { thread: "t".into(), items: id_changed, earlier: 205 });
        let patch = t.patch().unwrap();
        assert!(patch.reset, "shrunk transcript must fall back to reset");
        assert_eq!(patch.items.len(), 5);
    }
}
