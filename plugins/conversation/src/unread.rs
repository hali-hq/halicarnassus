//! What the user hasn't read yet: the "New messages" divider, the opening
//! hold and the "N new messages" pill. Also the pill of a message sent from
//! further up in quiet mode.
//!
//! The host keeps one read cursor per thread (`thread-info.unread-from`:
//! items with an id at or past it are unread) and tells us which row is the
//! lowest one on screen (`list-seen`). A *visit* is one view showing one
//! thread: it freezes where the divider goes when it starts, so rows don't
//! move under the user's eyes, and holds back marking anything read until
//! the user scrolls down or clicks the pill.

use std::collections::{HashMap, HashSet};

use hal_sdk::ItemKey;

use crate::groups::Row;

/// The divider row's key, after `<thread>|`.
pub const DIVIDER: &str = "unread";
/// The end sentinel's key, after `<thread>|`: `end@<last item>` in a local
/// transcript.
pub const END: &str = "end";

/// One view showing one thread.
#[derive(Debug, Default, PartialEq)]
pub struct Visit {
    pub thread: String,
    /// The first unread item id when the visit started: the divider goes
    /// before its row. None: nothing was unread.
    pub divider: Option<u64>,
    /// Opening hold: nothing is marked read until the user scrolls down
    /// past where they opened, or clicks the pill.
    pub held: bool,
    /// While held: what the rows the transcript opened on cover (see
    /// [`read_through`]), from the latest report the user didn't scroll.
    pub opened_at: Option<u64>,
    /// A row to put at the bottom of this view's list as it next renders
    /// (the divider, under what was read): `u32::MAX` for the end. The
    /// host sends a request from a render to that view alone, so two panes
    /// on one thread scroll on their own.
    pub scroll: Option<u32>,
    /// Just started: it opens at the divider once its rows are known.
    pub fresh: bool,
    /// The first item id that came after the visit started: a message of
    /// the user's own from there on ends the hold.
    pub since: u64,
    /// What the host last reported: whether the end row was the lowest on
    /// screen. None before the first report.
    at_end: Option<bool>,
    /// The window went to the background, when the thread's next item id
    /// was this, and hasn't come back (no report since): a message from
    /// there on starts a new visit, with its divider where the user stopped.
    away: Option<u64>,
    /// Quiet mode: the thread's last turn, and the first one shown whole,
    /// each by its first item (see [`Visit::whole_from`]).
    whole: Option<(u64, u64)>,
    /// The user sent a message, when the thread's next item id was this, and
    /// the list has been at its end since: it went there with the message,
    /// or the user scrolled there before the message's turn started.
    sent: Option<u64>,
    /// Quiet mode: the user sent a message while they read further up, when
    /// the thread's next item id was this. Nothing moved or folded, and a
    /// pill stands for the message until the list's end shows or the user
    /// clicks it (see [`Visit::stay_if_reading`]).
    stayed: Option<u64>,
    /// Quiet mode: the first of the turns that came since the user last read,
    /// by its first item. They stay marked until the user sends a message or
    /// leaves, though the thread counts as read once its end shows.
    pub new: Option<u64>,
    /// Those the user opened or saw whole, by first item.
    pub looked: HashSet<u64>,
    /// As this view next renders, scroll to this many rows above the one
    /// quiet mode's page starts with.
    pub above_page: Option<u32>,
    /// As this view next renders, put this turn's line at the top.
    pub opened_line: Option<u64>,
    /// Turns came since the window went to the background: back, the list
    /// goes to their lines, which following its end may have left above.
    came: bool,
}

/// Every view's visit, by view id.
#[derive(Default)]
pub struct Visits(HashMap<u64, Visit>);

impl Visits {
    /// View `view` draws `thread`'s transcript, whose cursor is
    /// `unread_from`, with `new` unread messages: its visit, started now if
    /// the view showed nothing or another thread, or if messages came while
    /// the user was away (`came_away`, see [`Visits::away`]).
    pub fn visit(
        &mut self,
        view: u64,
        thread: &str,
        unread_from: u64,
        new: usize,
        came_away: bool,
    ) -> &mut Visit {
        let visit = self.0.entry(view).or_default();
        if visit.thread != thread || came_away {
            *visit = Visit::start(thread, unread_from, new);
        }
        visit
    }

    /// Whether drawing `thread` in `view` starts a new visit.
    pub fn starts(&self, view: u64, thread: &str, came_away: bool) -> bool {
        came_away || self.0.get(&view).is_none_or(|v| v.thread != thread)
    }

    /// The window went to the background with `view` on screen, its
    /// thread's next item id `next`. A view at the end keeps following what
    /// comes (the window may still be in sight, on another screen); what
    /// comes stays unread, as nothing is reported while the window is in
    /// the background.
    pub fn unseen(&mut self, view: u64, next: u64) {
        let Some(visit) = self.0.get_mut(&view) else { return };
        visit.came = false;
        if visit.at_end != Some(true) {
            visit.away.get_or_insert(next);
        }
    }

    /// The window is active again: views that turns came to while it wasn't
    /// go to their lines. Whether any does.
    pub fn back(&mut self) -> bool {
        let mut any = false;
        for visit in self.0.values_mut() {
            if std::mem::take(&mut visit.came) {
                visit.above_page = Some(0);
                any = true;
            }
        }
        any
    }

    /// Since when `view`'s visit has been away (the first item id that
    /// came after), if it is.
    pub fn away(&self, view: u64) -> Option<u64> {
        self.0.get(&view)?.away
    }

    /// Every visit.
    pub fn all(&mut self) -> impl Iterator<Item = &mut Visit> {
        self.0.values_mut()
    }

    /// The views showing `thread`.
    pub fn views_of(&self, thread: &str) -> Vec<u64> {
        self.0.iter().filter(|(_, v)| v.thread == thread).map(|(&view, _)| view).collect()
    }

    pub fn get_mut(&mut self, view: u64) -> Option<&mut Visit> {
        self.0.get_mut(&view)
    }

    /// Views on screen now: the visits of the others end. Which ended.
    pub fn ended(&mut self, on_screen: impl Fn(u64) -> bool) -> Vec<u64> {
        let gone: Vec<u64> = self.0.keys().copied().filter(|&v| !on_screen(v)).collect();
        for view in &gone {
            self.0.remove(view);
        }
        gone
    }

    /// The user opened the turn of `thread` that starts at item `first`.
    pub fn looked_at(&mut self, thread: &str, first: u64) {
        for visit in self.0.values_mut().filter(|v| v.thread == thread) {
            visit.looked.insert(first);
        }
    }

    /// The visits showing `thread`.
    pub fn of<'a>(&'a mut self, thread: &'a str) -> impl Iterator<Item = &'a mut Visit> + 'a {
        self.0.values_mut().filter(move |v| v.thread == thread)
    }
}

impl Visit {
    /// A divider only with messages to read: rows such as a turn's end
    /// left unread under a reply that was read don't make one.
    fn start(thread: &str, unread_from: u64, new: usize) -> Self {
        let divider = (new > 0).then_some(unread_from);
        Visit {
            thread: thread.to_owned(),
            divider,
            held: divider.is_some(),
            opened_at: None,
            scroll: None,
            fresh: true,
            since: 0,
            at_end: None,
            away: None,
            whole: None,
            sent: None,
            stayed: None,
            new: None,
            looked: HashSet::new(),
            above_page: None,
            opened_line: None,
            came: false,
        }
    }

    /// The host says the lowest row on screen covers items up to `through`
    /// (none: rows above everything), whether the user scrolled since it
    /// last said, and whether that row is the end. What to mark read, if
    /// anything. Scrolling ends the hold once it shows more, or when the
    /// end shows already (rows that all fit can't move). So does a message
    /// of the user's own below the divider (`replied`): sending one moves
    /// the list to the end without a scroll, and they read what they
    /// answered.
    pub fn seen(
        &mut self,
        through: Option<u64>,
        scrolled: bool,
        at_end: bool,
        replied: bool,
    ) -> Option<u64> {
        // The first report of a visit is where it opened, whatever the user
        // did in that list before (on a visit that ended).
        let first = self.at_end.is_none();
        self.note_end(at_end);
        self.away = None;
        let scrolled = scrolled && !first;
        if self.held {
            if replied || (scrolled && (through > self.opened_at || at_end)) {
                self.held = false;
            } else {
                if !scrolled {
                    self.opened_at = through;
                }
                return None;
            }
        }
        through
    }

    /// Whether the list's end shows.
    pub fn note_end(&mut self, at_end: bool) {
        self.at_end = Some(at_end);
        if !at_end {
            self.sent = None;
        }
    }

    /// The user sent a message, when the thread's next item id was `next`:
    /// the list goes to its end.
    pub fn sent(&mut self, next: u64) {
        self.sent = Some(next);
        // They read the turns that came, or don't care to.
        if self.new.take().is_some() {
            self.divider = None;
        }
    }

    /// Quiet mode: the user sent a message, when the thread's next item id
    /// was `next`. Whether they read further up, where the list stays, with
    /// what they read still whole. No scroll folds it: the page turns when
    /// they click the message's pill ([`Visit::jump`]), with their next
    /// message sent from the end, or on a new visit. At the end the caller
    /// has the list show the message ([`Visit::sent`]), under what they
    /// answered.
    pub fn stay_if_reading(&mut self, next: u64) -> bool {
        if self.at_end != Some(false) {
            return false;
        }
        self.stayed = Some(next);
        true
    }

    /// The thread's next item id as the user last sent a message from further
    /// up, while its pill shows.
    pub fn stayed(&self) -> Option<u64> {
        self.stayed
    }

    /// The list's end shows, so the user has seen a message sent from further
    /// up and what came under it: its pill goes, and the page stays as it
    /// is. Whether there was one, for a render. (At the end before the
    /// message's turn starts, that turn goes under the last one, as one
    /// does when it's sent from there.)
    pub fn reached_end(&mut self) -> bool {
        if self.at_end != Some(true) {
            return false;
        }
        let Some(next) = self.stayed.take() else { return false };
        if self.whole.is_none_or(|(last, _)| last < next) {
            self.sent = Some(next);
        }
        true
    }

    /// Quiet mode shows the last turn whole and no other.
    pub fn only_last_turn(&self) -> bool {
        self.whole.is_some_and(|(last, from)| last == from)
    }

    /// Where a new visit opens in quiet mode: at the lines of the turns that
    /// came, else at the last turn's end, even with a divider in it. What
    /// shows counts as read.
    pub fn open_page(&mut self) {
        self.held = false;
        self.above_page = self.new.map(|_| 0);
        self.scroll = self.divider.filter(|_| self.new.is_none()).map(|_| u32::MAX);
    }

    /// The user opened the line of the turn that starts at item `first` in
    /// this view. A list at its end stays there as rows grow, so there the
    /// line goes to the top, for its turn to open under it.
    pub fn open_line(&mut self, first: u64) {
        self.opened_line = (self.at_end != Some(false)).then_some(first);
    }

    /// Whether item `id` came since the user last read: it was unread as the
    /// visit started, or came during it.
    pub fn came_since(&self, id: u64) -> bool {
        match self.divider {
            Some(divider) => id >= divider,
            None => !self.fresh && id >= self.since,
        }
    }

    /// The divider, unless the lines of the turns that came say it.
    pub fn shown_divider(&self) -> Option<u64> {
        self.divider.filter(|_| self.new.is_none())
    }

    /// Quiet mode was turned on or off: start over, at the end.
    pub fn requiet(&mut self) {
        self.whole = None;
        self.stayed = None;
        self.new = None;
        self.looked.clear();
        self.scroll = Some(u32::MAX);
    }

    /// Quiet mode: the first turn to show whole, as its first item. The
    /// last turn starts at item `last`, `unread` is the first unread
    /// message, and `turn_of` gives an item's turn.
    ///
    /// A new turn takes over only while the user is at the end, so what
    /// they read further up doesn't fold away under their eyes. One their
    /// message starts leaves the turn before it whole: they answered it,
    /// and may still read it. Their next message folds that one. Turns with
    /// messages they haven't seen are `new` from then on, unless they
    /// answered them.
    pub fn whole_from(
        &mut self,
        last: u64,
        unread: Option<u64>,
        turn_of: impl Fn(u64) -> Option<u64>,
    ) -> u64 {
        let from = match self.whole {
            Some((was, from)) if was == last => from,
            whole => {
                let sent = self.sent.take();
                // Those that were whole are read up to the first unread message.
                let unread_turn = unread.map(|id| turn_of(id).unwrap_or(0));
                let mut turn = whole.map(|(was, _)| was);
                while let Some(first) = turn.filter(|&t| whole.is_some_and(|(_, from)| t >= from)) {
                    if unread_turn.is_none_or(|unread| first < unread) {
                        self.looked.insert(first);
                    }
                    turn = first.checked_sub(1).and_then(&turn_of);
                }
                if sent.is_some_and(|next| unread.is_none_or(|id| id < next)) {
                    whole.map_or(last, |(was, _)| was)
                } else if let Some((_, from)) = whole
                    && self.at_end != Some(true)
                {
                    from
                } else {
                    let came = unread.filter(|&id| id < last).and_then(&turn_of);
                    self.new = self.new.or(came);
                    self.came |= came.is_some();
                    last
                }
            }
        };
        // Its turn may start earlier now (a remote thread's earlier items).
        let from = turn_of(from).unwrap_or(last);
        self.whole = Some((last, from));
        from
    }

    /// The pill was clicked: to the end, everything read. The pill of a
    /// message sent from further up turns the page to the last turn: the
    /// user asks for it, so what they read before folds.
    pub fn jump(&mut self) {
        if let Some(next) = self.stayed.take() {
            // For its turn, if that hasn't started.
            self.sent(next);
            if let Some((last, _)) = self.whole {
                self.whole = Some((last, last));
            }
        }
        self.held = false;
        self.scroll = Some(u32::MAX);
    }
}

/// Where the divider row goes among `rows`: before the first row that
/// shows an item at or past `divider`. A folded group holding it puts it
/// before its header, as does an open one that starts there.
pub fn divider_row(rows: &[Row], items: &[ItemKey], divider: u64) -> Option<usize> {
    rows.iter().position(|row| match row {
        &Row::Item(ix) => items[ix].id >= divider,
        Row::Header { group, folded: true } => items[group.items.end - 1].id >= divider,
        Row::Header { group, folded: false } => items[group.items.start].id >= divider,
        Row::Turn { turn, folded: true } => items[turn.items.end - 1].id >= divider,
        Row::Turn { turn, folded: false } => items[turn.items.start].id >= divider,
        Row::Earlier { .. } => false,
    })
}

/// Result of [`read_through_fast`]: either the read cursor was resolved
/// directly from the row key (`end@<id>`, `unread*` or a row of quiet mode's),
/// or full `items`/`rows` are needed (bare `end`, group headers, or normal item keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastReadThrough {
    Resolved(Option<u64>),
    NeedsRows,
}

/// Fast path for [`read_through`] when `key` (after `<thread>|`) names its
/// item directly (`end@<id>`) or is the unread divider (`unread*`), without
/// fetching `items` or building `rows`.
pub fn read_through_fast(key: &str, divider: Option<u64>) -> FastReadThrough {
    if let Some(id) = key.strip_prefix(END).and_then(|end| end.strip_prefix('@')) {
        return FastReadThrough::Resolved(id.parse().ok());
    }
    if let Some(before) = crate::quiet::read_before(key) {
        return FastReadThrough::Resolved(before.checked_sub(1));
    }
    // With the column's width after it, if not the default.
    if key.starts_with(DIVIDER) {
        return FastReadThrough::Resolved(divider.and_then(|id| id.checked_sub(1)));
    }
    FastReadThrough::NeedsRows
}

/// The item whose row is keyed `key` (after `<thread>|`: `<id>@<rev>` and
/// what else it depends on), if it's an item's.
pub fn item_row(key: &str) -> Option<u64> {
    key.split_once('@').and_then(|(id, _)| id.parse().ok())
}

/// The last item read once the user has seen the row keyed `key` (after
/// `<thread>|`) and those above it: none if no row has that key any more
/// (the rows changed since), or it's above every item.
///
/// An item covers itself; a folded group, the items it folds; an open
/// group's header, the divider, and anything above the items, none (so the
/// items above them); the end sentinel, everything.
pub fn read_through(
    key: &str,
    rows: &[Row],
    items: &[ItemKey],
    divider: Option<u64>,
) -> Option<u64> {
    if let FastReadThrough::Resolved(fast) = read_through_fast(key, divider) {
        return fast;
    }
    let before = |id: u64| id.checked_sub(1);
    // The last item when the row was drawn; a remote transcript's, the
    // last now.
    if key == END {
        return items.last().map(|k| k.id);
    }
    if let Some(first) = key.strip_prefix("g:").and_then(|g| g.split(':').next()) {
        let first: u64 = first.parse().ok()?;
        return rows.iter().find_map(|row| match row {
            Row::Header { group, folded } if items[group.items.start].id == first => {
                if *folded {
                    Some(items[group.items.end - 1].id)
                } else {
                    before(first)
                }
            }
            _ => None,
        });
    }
    let id: u64 = key.split(['@', '~', '#']).next()?.parse().ok()?;
    rows.iter().any(|row| matches!(row, &Row::Item(ix) if items[ix].id == id)).then_some(id)
}

/// Where a new visit's divider goes: the first unread item that isn't a
/// turn's end (`turn_end`), so the end of a reply already read stays above
/// it. `unread_from` if every unread item is one.
pub fn divider_from(
    items: &[ItemKey],
    mut turn_end: impl FnMut(usize) -> bool,
    unread_from: u64,
) -> u64 {
    let first = items.partition_point(|k| k.id < unread_from);
    (first..items.len()).find(|&ix| !turn_end(ix)).map_or(unread_from, |ix| items[ix].id)
}

/// How many of `counts` (one per item: whether it's a message the pill
/// counts) are at or past `unread_from`.
pub fn count(items: &[ItemKey], mut counts: impl FnMut(usize) -> bool, unread_from: u64) -> usize {
    let first = items.partition_point(|k| k.id < unread_from);
    (first..items.len()).filter(|&ix| counts(ix)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::{Call, Group};

    fn keys(ids: &[u64]) -> Vec<ItemKey> {
        ids.iter().map(|&id| ItemKey { id, rev: 0 }).collect()
    }

    fn items(rows: usize) -> Vec<Row> {
        (0..rows).map(Row::Item).collect()
    }

    #[test]
    fn a_visit_opens_held_at_the_first_unread_item() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", 3, 2, false);
        assert_eq!((visit.divider, visit.held), (Some(3), true));
        // Nothing unread: no divider and no hold.
        let visit = visits.visit(2, "t", 6, 0, false);
        assert_eq!((visit.divider, visit.held), (None, false));
        // A thread with no items.
        assert_eq!(visits.visit(3, "u", 0, 0, false).divider, None);
        // Saved before the cursor: everything read.
        assert_eq!(visits.visit(4, "v", u64::MAX, 0, false).divider, None);
    }

    #[test]
    fn the_divider_stays_put_while_the_visit_lasts() {
        let mut visits = Visits::default();
        visits.visit(1, "t", 3, 2, false);
        // The cursor moves on (read here, or on the phone): same divider.
        assert_eq!(visits.visit(1, "t", 6, 2, false).divider, Some(3));
        // Views changing elsewhere keep it.
        assert!(visits.ended(|v| v == 1).is_empty());
        assert_eq!(visits.visit(1, "t", 6, 2, false).divider, Some(3));
        // Off screen (another workspace) and back: a new visit, from the
        // cursor as it is then.
        assert_eq!(visits.ended(|_| false), [1]);
        assert_eq!(visits.visit(1, "t", 6, 0, false).divider, None);
        // The view shows another thread: a new visit too.
        assert_eq!(visits.visit(1, "u", 2, 1, false).divider, Some(2));
    }

    #[test]
    fn two_views_on_one_thread_have_their_own_visits() {
        let mut visits = Visits::default();
        visits.visit(1, "t", 3, 2, false);
        visits.visit(2, "t", 3, 2, false);
        visits.get_mut(1).unwrap().jump();
        assert_eq!(visits.get_mut(1).unwrap().scroll, Some(u32::MAX));
        assert!(visits.get_mut(2).unwrap().held, "the other pane still holds");
        assert_eq!(visits.get_mut(2).unwrap().scroll, None);
        assert_eq!(visits.of("t").count(), 2);
    }

    #[test]
    fn the_hold_marks_nothing_until_the_user_scrolls_down() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", 3, 3, false);
        // Opens with everything on screen: nothing read, however long.
        assert_eq!(visit.seen(Some(9), false, false, false), None);
        assert_eq!(visit.seen(Some(9), false, false, false), None);
        // A scroll that goes no lower: still held.
        assert_eq!(visit.seen(Some(9), true, false, false), None);
        assert!(visit.held);
        // Opened partway, scrolled down: read from there on.
        let visit = visits.visit(2, "t", 3, 3, false);
        assert_eq!(visit.seen(Some(4), false, false, false), None);
        assert_eq!(visit.seen(Some(6), true, false, false), Some(6));
        assert!(!visit.held);
        assert_eq!(visit.seen(Some(7), false, false, false), Some(7), "following new rows");
        // The pill ends the hold too.
        let visit = visits.visit(3, "t", 3, 3, false);
        visit.jump();
        assert_eq!(visit.seen(Some(9), false, false, false), Some(9));
        // Nothing unread: no hold, rows are read as they come.
        let visit = visits.visit(4, "t", 10, 0, false);
        assert_eq!(visit.seen(Some(9), false, false, false), Some(9));
    }

    #[test]
    fn the_users_reply_ends_the_hold() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", 3, 2, false);
        assert_eq!(visit.seen(Some(5), false, false, false), None);
        // They sent a message: the list jumped to the end without a scroll,
        // and what's above their message is read.
        assert_eq!(visit.seen(Some(9), false, true, true), Some(9));
        assert!(!visit.held);
        assert_eq!(visit.seen(Some(12), false, true, false), Some(12), "the rest of the visit");
        // A reply alone ends it, short of the end too.
        let visit = visits.visit(2, "t", 3, 2, false);
        assert_eq!(visit.seen(Some(5), false, false, false), None);
        assert_eq!(visit.seen(Some(6), false, false, true), Some(6));
    }

    #[test]
    fn messages_that_come_while_the_user_is_away_start_a_new_visit() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", 3, 0, false);
        assert_eq!(visit.seen(Some(5), false, true, false), Some(5));
        // The window went to the background at the end: it follows.
        visits.unseen(1, 6);
        assert_eq!(visits.away(1), None);
        // Scrolled up, then the window went with the next item at 6.
        let visit = visits.get_mut(1).unwrap();
        visit.seen(Some(4), true, false, false);
        visits.unseen(1, 6);
        visits.unseen(1, 8);
        assert_eq!(visits.away(1), Some(6), "from when it first went");
        // Nothing came: the visit, and where the list is, stay.
        assert!(!visits.starts(1, "t", false));
        visits.visit(1, "t", 3, 0, false);
        assert_eq!(visits.away(1), Some(6), "the same visit");
        // Messages came: a new visit, its divider where the user stopped.
        assert!(visits.starts(1, "t", true));
        let visit = visits.visit(1, "t", 6, 2, true);
        assert_eq!((visit.divider, visit.held, visit.fresh), (Some(6), true, true));
        assert_eq!(visits.away(1), None, "it started afresh");
        // Back: the first report ends the time away.
        visits.visit(2, "t", 9, 0, false);
        visits.unseen(2, 9);
        let visit = visits.get_mut(2).unwrap();
        visit.seen(Some(9), false, true, false);
        assert_eq!(visits.away(2), None);
    }

    #[test]
    fn a_scroll_from_before_the_visit_doesnt_end_its_hold() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", 3, 3, false);
        // The list was scrolled in an earlier visit: the first report says
        // so, but it's where this one opened.
        assert_eq!(visit.seen(Some(5), true, false, false), None);
        assert!(visit.held);
        assert_eq!(visit.seen(Some(7), true, false, false), Some(7));
        // Everything unread: the divider tops the list, the opening covers
        // no item, and scrolling down still ends the hold.
        let visit = visits.visit(2, "t", 0, 5, false);
        assert_eq!(visit.seen(None, false, false, false), None);
        assert_eq!(visit.seen(Some(2), true, false, false), Some(2));
    }

    #[test]
    fn rows_left_unread_with_no_message_make_no_divider() {
        let mut visits = Visits::default();
        // A turn's end left below the cursor under a reply that was read:
        // no message to count, so no divider, no hold, and it's read as
        // soon as it shows.
        let visit = visits.visit(1, "t", 8, 0, false);
        assert_eq!((visit.divider, visit.held), (None, false));
        assert_eq!(visit.seen(Some(8), false, true, false), Some(8));
    }

    #[test]
    fn a_scroll_where_the_end_shows_ends_the_hold() {
        let mut visits = Visits::default();
        // Every unread row fits: the end shows, a scroll can't move it.
        let visit = visits.visit(1, "t", 3, 2, false);
        assert_eq!(visit.seen(Some(9), false, true, false), None);
        assert_eq!(visit.seen(Some(9), true, true, false), Some(9));
        assert!(!visit.held);
        // Partway down, a scroll that goes no lower still holds.
        let visit = visits.visit(2, "t", 3, 2, false);
        assert_eq!(visit.seen(Some(5), false, false, false), None);
        assert_eq!(visit.seen(Some(5), true, false, false), None);
        assert!(visit.held);
    }

    #[test]
    fn a_thread_that_starts_empty_reads_its_rows_as_they_come() {
        let mut visits = Visits::default();
        // The empty state (or a paired computer's thread): nothing unread.
        visits.visit(1, "t", u64::MAX, 0, false);
        // The user's first message arrives with the cursor still at 0.
        let visit = visits.visit(1, "t", 0, 0, false);
        assert_eq!((visit.divider, visit.held), (None, false));
        assert_eq!(visit.seen(Some(0), false, false, false), Some(0));
        // A view leaving an old thread for an empty one starts afresh.
        visits.visit(2, "old", 3, 2, false);
        assert_eq!(visits.visit(2, "new", u64::MAX, 0, false).divider, None);
    }

    #[test]
    fn the_end_row_covers_the_last_item_it_names() {
        let ids = keys(&[0, 1, 4]);
        let rows = items(3);
        assert_eq!(read_through("end@4", &rows, &ids, None), Some(4));
        // Rows arrived since the key was made: only what it named.
        let more = keys(&[0, 1, 4, 5]);
        assert_eq!(read_through("end@4", &items(4), &more, None), Some(4));
        assert_eq!(read_through("end", &rows, &ids, None), Some(4), "a remote transcript's");
        assert_eq!(read_through("endless@1", &rows, &ids, None), None);
    }

    #[test]
    fn a_new_visits_divider_skips_the_end_of_a_reply_already_read() {
        let ids = keys(&[0, 1, 2, 3]);
        // Item 1 is the read reply's turn end; 2 starts the new turn.
        assert_eq!(divider_from(&ids, |ix| ix == 1, 1), 2);
        assert_eq!(divider_from(&ids, |ix| ix == 1, 2), 2);
        // Only turn ends unread: where the cursor is.
        assert_eq!(divider_from(&ids, |ix| ix == 3, 3), 3);
    }

    #[test]
    fn the_divider_goes_before_the_row_that_shows_the_first_unread_item() {
        let ids = keys(&[0, 1, 2, 3, 4, 5]);
        assert_eq!(divider_row(&items(6), &ids, 3), Some(3));
        assert_eq!(divider_row(&items(6), &ids, 6), None);
        // Items 1–4 folded: the boundary inside puts it before the header.
        let group = Group { items: 1..5, last_call: 4, count: 3, updates: 0, status: Call::Ok };
        let folded =
            [Row::Item(0), Row::Header { group: group.clone(), folded: true }, Row::Item(5)];
        assert_eq!(divider_row(&folded, &ids, 3), Some(1));
        assert_eq!(divider_row(&folded, &ids, 5), Some(2));
        // Open: before the item's own row.
        let open = [
            Row::Item(0),
            Row::Header { group, folded: false },
            Row::Item(1),
            Row::Item(2),
            Row::Item(3),
            Row::Item(4),
            Row::Item(5),
        ];
        assert_eq!(divider_row(&open, &ids, 3), Some(4));
        assert_eq!(divider_row(&open, &ids, 1), Some(1), "the whole group: before its header");
    }

    #[test]
    fn only_an_items_row_names_an_item() {
        assert_eq!(item_row("7@0~r"), Some(7));
        assert_eq!(item_row("end@5"), None);
        assert_eq!(item_row("g:10:14:5:0:ok:f:1"), None);
    }

    #[test]
    fn rows_map_to_the_items_they_show() {
        let ids = keys(&[0, 1, 2, 3, 4, 7]);
        let group = Group { items: 1..5, last_call: 3, count: 2, updates: 0, status: Call::Ok };
        let folded =
            [Row::Item(0), Row::Header { group: group.clone(), folded: true }, Row::Item(5)];
        assert_eq!(read_through("0@2", &folded, &ids, None), Some(0));
        assert_eq!(read_through("7@0~r", &folded, &ids, None), Some(7));
        // A folded group covers every item it folds, past its last call.
        assert_eq!(read_through("g:1:3:2:0:ok:f:0", &folded, &ids, None), Some(4));
        // Open, its header covers none: the items above it.
        let open = [Row::Item(0), Row::Header { group, folded: false }, Row::Item(1)];
        assert_eq!(read_through("g:1:3:2:0:ok:o:0", &open, &ids, None), Some(0));
        assert_eq!(read_through(DIVIDER, &open, &ids, Some(3)), Some(2));
        // At a width other than the default, its key says which.
        assert_eq!(read_through("unreadw2", &open, &ids, Some(3)), Some(2));
        assert_eq!(read_through(DIVIDER, &open, &ids, Some(0)), None);
        assert_eq!(read_through("end", &open, &ids, None), Some(7));
        // Rows changed since the host measured: an item no row shows.
        assert_eq!(read_through("3@0", &folded, &ids, None), None);
        assert_eq!(read_through("9@0", &folded, &ids, None), None);
        assert_eq!(read_through("end", &[], &[], None), None);
    }

    #[test]
    fn the_count_is_of_messages_at_or_past_the_cursor() {
        let ids = keys(&[0, 1, 2, 5, 6]);
        let messages = [true, false, true, false, true];
        assert_eq!(count(&ids, |ix| messages[ix], 2), 2);
        assert_eq!(count(&ids, |ix| messages[ix], 3), 1);
        assert_eq!(count(&ids, |ix| messages[ix], 7), 0);
        assert_eq!(count(&[], |_| true, 0), 0);
    }

    /// Turns that start at items 0, 10, 20…
    #[expect(clippy::unnecessary_wraps, reason = "what `whole_from` takes")]
    fn tens(item: u64) -> Option<u64> {
        Some(item / 10 * 10)
    }

    #[test]
    fn quiet_mode_opens_on_the_last_turn() {
        let mut visit = Visit::start("t", u64::MAX, 0);
        assert_eq!(visit.whole_from(20, None, tens), 20);
        assert!(visit.only_last_turn());
        // Unread in the last turn: still only that one.
        assert_eq!(Visit::start("t", 23, 1).whole_from(20, Some(23), tens), 20);
        assert_eq!(visit.new, None);
    }

    #[test]
    fn turns_that_came_are_new_until_the_user_sends_or_leaves() {
        // Two turns came while the user was away: the last one shows whole.
        let mut visit = Visit::start("t", 13, 2);
        assert_eq!((visit.whole_from(20, Some(13), tens), visit.new), (20, Some(10)));
        visit.open_page();
        assert_eq!((visit.held, visit.above_page, visit.scroll), (false, Some(0), None));
        // Read now, and another comes while they look: the group goes on, and
        // the turn they saw whole isn't marked.
        visit.seen(Some(25), false, true, false);
        assert_eq!((visit.whole_from(30, None, tens), visit.new), (30, Some(10)));
        assert!(visit.looked.contains(&20) && !visit.looked.contains(&10));
        assert_eq!(visit.shown_divider(), None);
        // They answer, into the turn under way: the marks go at once.
        visit.sent(35);
        assert_eq!((visit.whole_from(30, None, tens), visit.new), (30, None));
        assert_eq!(visit.shown_divider(), None);
    }

    #[test]
    fn a_line_opened_at_the_end_goes_to_the_top() {
        let mut visit = Visit::start("t", 13, 2);
        visit.seen(Some(25), false, true, false);
        visit.open_line(10);
        assert_eq!(visit.opened_line.take(), Some(10));
        // Further up, nothing moves.
        visit.seen(Some(12), true, false, false);
        visit.open_line(10);
        assert_eq!(visit.opened_line, None);
    }

    #[test]
    fn turns_read_whole_dont_come_back_as_new() {
        // A group, and a last turn (20) taller than the pane.
        let mut visit = Visit::start("t", 13, 2);
        visit.whole_from(20, Some(13), tens);
        visit.open_page();
        visit.seen(Some(20), false, false, false);
        // Another comes, and they read both to the end.
        assert_eq!(visit.whole_from(30, Some(23), tens), 20);
        visit.seen(Some(35), true, true, false);
        assert_eq!(visit.whole_from(40, None, tens), 40);
        assert!(visit.looked.contains(&20) && visit.looked.contains(&30));
        // Two more, the first of them read.
        visit.seen(Some(45), false, false, false);
        visit.whole_from(50, None, tens);
        visit.seen(Some(55), true, true, false);
        visit.whole_from(60, Some(53), tens);
        assert!(visit.looked.contains(&40) && !visit.looked.contains(&50));
    }

    #[test]
    fn turns_that_came_to_a_window_in_the_background_are_in_view_once_its_back() {
        let mut visits = Visits::default();
        let visit = visits.visit(1, "t", u64::MAX, 0, false);
        visit.whole_from(10, None, tens);
        visit.seen(Some(15), false, true, false);
        // Back with nothing new: the list stays where it is.
        visits.unseen(1, 16);
        assert!(!visits.back());
        // Two turns come to the list at its end, which follows it.
        visits.unseen(1, 16);
        let visit = visits.get_mut(1).unwrap();
        visit.whole_from(20, None, tens);
        assert_eq!(visit.whole_from(30, Some(25), tens), 30);
        assert_eq!((visit.new, visit.above_page), (Some(20), None));
        assert!(visits.back());
        assert_eq!(visits.get_mut(1).unwrap().above_page, Some(0));
        // That was once.
        assert!(!visits.back());
    }

    #[test]
    fn an_unread_message_in_the_last_turn_opens_at_its_end() {
        let mut visit = Visit::start("t", 23, 1);
        visit.whole_from(20, Some(23), tens);
        visit.open_page();
        assert_eq!((visit.above_page, visit.scroll), (None, Some(u32::MAX)));
    }

    #[test]
    fn a_new_turn_folds_the_last_one_only_at_the_end() {
        let mut visit = Visit::start("t", u64::MAX, 0);
        visit.whole_from(10, None, tens);
        // Reading further up: nothing folds, also once they're back.
        visit.seen(Some(12), true, false, false);
        assert_eq!(visit.whole_from(20, None, tens), 10);
        visit.seen(Some(25), true, true, false);
        assert_eq!(visit.whole_from(20, None, tens), 10);
        // The next one does.
        assert_eq!(visit.whole_from(30, None, tens), 30);
        // Over a reply that came unseen, which is marked.
        assert_eq!((visit.whole_from(40, Some(35), tens), visit.new), (40, Some(30)));
        assert!(!visit.looked.contains(&30));
    }

    #[test]
    fn what_was_unread_or_comes_during_a_visit_came_since_the_user_last_read() {
        // Unread from item 5 as the visit starts.
        let visit = Visit::start("t", 5, 1);
        assert_eq!([4, 5, 9].map(|id| visit.came_since(id)), [false, true, true]);
        // Nothing unread: what comes once its rows are known.
        let mut visit = Visit::start("t", u64::MAX, 0);
        assert!(!visit.came_since(9));
        (visit.fresh, visit.since) = (false, 8);
        assert_eq!([7, 8].map(|id| visit.came_since(id)), [false, true]);
    }

    #[test]
    fn a_message_the_user_sends_leaves_what_they_answered_whole() {
        let mut visit = Visit::start("t", 5, 1);
        visit.seen(Some(5), false, false, false);
        visit.whole_from(0, Some(5), tens);
        // They answer without scrolling: the reply above counts as unread
        // until the list says where it went. It stays whole over their
        // message's turn, without its mark.
        visit.new = Some(0);
        visit.sent(6);
        assert_eq!((visit.whole_from(10, Some(5), tens), visit.new), (0, None));
        // Their next message, from the end, folds it.
        visit.seen(Some(15), false, true, false);
        visit.sent(16);
        assert_eq!(visit.whole_from(20, None, tens), 10);
        // That was for one turn: the next comes by itself, and takes the page.
        assert_eq!(visit.whole_from(30, None, tens), 30);
        // Sent, but the user scrolled up before its turn started.
        visit.sent(33);
        visit.seen(Some(32), true, false, false);
        assert_eq!(visit.whole_from(40, None, tens), 30);
    }

    #[test]
    fn a_message_sent_from_further_up_leaves_the_page_until_the_user_asks() {
        let mut visit = Visit::start("t", u64::MAX, 0);
        visit.whole_from(10, None, tens);
        // Before the list says where it is, and at its end: as ever.
        assert!(!visit.stay_if_reading(16));
        visit.seen(Some(15), false, true, false);
        assert!(!visit.stay_if_reading(16) && !visit.reached_end());
        // Reading further up: the reply stays whole over their message's turn.
        visit.seen(Some(12), true, false, false);
        assert!(visit.stay_if_reading(16) && !visit.reached_end());
        assert_eq!(visit.whole_from(20, Some(21), tens), 10);
        // The pill is for the last message sent from there.
        assert!(visit.stay_if_reading(23));
        assert_eq!(visit.stayed(), Some(23));
        // Down at the end, the pill goes, once, and nothing folds.
        visit.seen(Some(25), true, true, false);
        assert!(visit.reached_end() && !visit.reached_end());
        assert_eq!((visit.whole_from(20, None, tens), visit.stayed()), (10, None));
        // Their next message, sent from the end, folds what they read then,
        // and not the turn of the message before.
        visit.sent(26);
        assert_eq!(visit.whole_from(30, None, tens), 20);
        // One sent from further up whose turn started before the end showed
        // leaves nothing behind: a turn that comes by itself takes the page.
        visit.seen(Some(32), true, false, false);
        assert!(visit.stay_if_reading(36));
        assert_eq!(visit.whole_from(40, None, tens), 20);
        visit.seen(Some(45), true, true, false);
        assert!(visit.reached_end());
        assert_eq!(visit.whole_from(50, None, tens), 50);
    }

    #[test]
    fn the_pill_of_a_message_sent_from_further_up_turns_its_page() {
        let mut visit = Visit::start("t", u64::MAX, 0);
        visit.whole_from(10, None, tens);
        visit.seen(Some(12), true, false, false);
        assert!(visit.stay_if_reading(16));
        assert_eq!(visit.whole_from(20, Some(21), tens), 10);
        // A click: to the end, on the message's page, and the turns that
        // came lose their marks.
        visit.new = Some(10);
        visit.jump();
        assert_eq!((visit.scroll, visit.new, visit.stayed()), (Some(u32::MAX), None, None));
        assert_eq!(visit.whole_from(20, Some(21), tens), 20);
        // Clicked before the message's turn starts, that turn goes under
        // the one the click left whole.
        visit.seen(Some(22), true, false, false);
        assert!(visit.stay_if_reading(26));
        visit.jump();
        assert_eq!(visit.whole_from(30, None, tens), 20);
        // So does one the user was at the end for as it started.
        visit.seen(Some(32), true, false, false);
        assert!(visit.stay_if_reading(36));
        visit.seen(Some(35), true, true, false);
        assert!(visit.reached_end());
        assert_eq!(visit.whole_from(40, None, tens), 30);
        // Quiet mode turned off and on forgets one.
        visit.seen(Some(42), true, false, false);
        assert!(visit.stay_if_reading(46));
        visit.requiet();
        assert_eq!(visit.stayed(), None);
    }

    #[test]
    fn a_reply_to_a_message_sent_mid_turn_is_marked_until_its_read() {
        let mut visit = Visit::start("t", u64::MAX, 0);
        assert_eq!(visit.whole_from(10, None, tens), 10);
        visit.seen(Some(12), false, true, false);
        // Into the turn under way, whose reply comes with the user away.
        visit.sent(13);
        assert_eq!(visit.whole_from(10, Some(15), tens), 10);
        // Another turn starts by itself: the reply's has a marked line.
        assert_eq!((visit.whole_from(20, Some(15), tens), visit.new), (20, Some(10)));
    }

    #[test]
    fn earlier_items_coming_in_keep_the_last_turn_whole() {
        // A remote thread held from item 15, in the middle of a turn.
        let mut visit = Visit::start("t", u64::MAX, 0);
        assert_eq!(visit.whole_from(15, None, |_| Some(15)), 15);
        visit.seen(Some(16), true, false, false);
        assert_eq!(visit.whole_from(10, None, tens), 10);
        assert!(visit.only_last_turn());
    }
}
