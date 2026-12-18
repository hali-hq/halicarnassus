//! Back-to-back tool calls fold into one row as they arrive: "4 calls ·
//! Bash cargo test …". A group is a run of at least [`MIN_CALLS`] tool calls
//! and their adjacent thoughts. A message, question card, preview card (a
//! finished `hal call preview show`, `preview_card`) or turn boundary ends
//! the group. Where quiet mode folds short updates (`quiet::fold_updates`),
//! one of those is part of the group too: "3 updates · 5 calls".
//!
//! Groups start folded even while calls run or after one fails. A pending
//! approval starts its group open so its controls are visible. Clicking the
//! header overrides the default for the life of the group.

use std::ops::Range;

use crate::quiet::Turn;

/// The fewest calls that make a group.
pub const MIN_CALLS: usize = 2;

/// What a transcript item is, as far as grouping goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Call(Call),
    /// Thinking, or text with nothing in it: part of a group it falls in.
    Quiet,
    /// A short update the agent wrote between calls, where those fold: part
    /// of a group it falls in, and counted in its header.
    Update,
    /// Anything else (text, a message, a question card, a preview card):
    /// ends a group.
    Other,
}

/// A group's highest-priority call determines its status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Call {
    Ok,
    Running,
    Failed,
    Pending,
}

/// A run of calls and quiet items, including thoughts at either end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub items: Range<usize>,
    /// The call shown in the folded header, even while a later thought streams.
    pub last_call: usize,
    pub count: usize,
    /// The short updates folded in with the calls.
    pub updates: usize,
    pub status: Call,
}

/// The groups in a transcript whose items are `kinds`, in order.
pub fn find(kinds: &[Kind]) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut at = 0;
    while at < kinds.len() {
        if kinds[at] == Kind::Other {
            at += 1;
            continue;
        }
        let mut end = at;
        let mut last_call = at;
        let mut count = 0;
        let mut updates = 0;
        let mut status = Call::Ok;
        while end < kinds.len() && kinds[end] != Kind::Other {
            match kinds[end] {
                Kind::Call(call) => {
                    count += 1;
                    status = status.max(call);
                    last_call = end;
                }
                Kind::Update => updates += 1,
                Kind::Quiet | Kind::Other => {}
            }
            end += 1;
        }
        if count >= MIN_CALLS {
            groups.push(Group { items: at..end, last_call, count, updates, status });
        }
        at = end;
    }
    groups
}

/// One row of the transcript's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// The item at this index, drawn as itself.
    Item(usize),
    /// A group's header, folded (its items aren't rows) or not.
    Header { group: Group, folded: bool },
    /// An earlier turn's line in quiet mode, folded (its items aren't rows)
    /// or not.
    Turn { turn: Turn, folded: bool },
    /// How many turns have lines above, in quiet mode (none: not known), how
    /// many below came since the user last read (the last one included), and
    /// the item right below.
    Earlier { turns: Option<usize>, new: usize, below: usize },
}

impl Row {
    /// The first item it shows, if it stands for any.
    pub fn first_item(&self) -> Option<usize> {
        match self {
            Row::Item(ix) => Some(*ix),
            Row::Header { group, .. } => Some(group.items.start),
            Row::Turn { turn, .. } => Some(turn.items.start),
            Row::Earlier { .. } => None,
        }
    }
}

/// The transcript's rows, for `len` items with these groups. `folded`
/// says whether a group is folded, given the group and whether it would
/// start folded.
pub fn rows(len: usize, groups: &[Group], folded: &impl Fn(&Group, bool) -> bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(len);
    let mut groups = groups.iter().peekable();
    let mut at = 0;
    while at < len {
        match groups.peek() {
            Some(group) if group.items.start == at => {
                let folded = folded(group, group.status != Call::Pending);
                rows.push(Row::Header { group: (*group).clone(), folded });
                if folded {
                    at = group.items.end;
                    groups.next();
                    continue;
                }
                groups.next();
            }
            _ => {}
        }
        rows.push(Row::Item(at));
        at += 1;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: Kind = Kind::Call(Call::Ok);
    const RUN: Kind = Kind::Call(Call::Running);
    const BAD: Kind = Kind::Call(Call::Failed);
    const ASK: Kind = Kind::Call(Call::Pending);
    const Q: Kind = Kind::Quiet;
    const UPD: Kind = Kind::Update;
    const TEXT: Kind = Kind::Other;

    fn default_rows(kinds: &[Kind]) -> Vec<Row> {
        rows(kinds.len(), &find(kinds), &|_, folded| folded)
    }

    #[test]
    fn groups_include_leading_intervening_and_trailing_thoughts() {
        let kinds = [TEXT, Q, OK, Q, OK, OK, Q, TEXT, OK, TEXT];
        assert_eq!(
            find(&kinds),
            vec![Group { items: 1..7, last_call: 5, count: 3, updates: 0, status: Call::Ok }]
        );
    }

    #[test]
    fn updates_are_part_of_the_group_and_counted() {
        // Two steps of an update and its calls are one group.
        let kinds = [TEXT, UPD, OK, OK, UPD, Q, OK, TEXT];
        assert_eq!(
            find(&kinds),
            vec![Group { items: 1..7, last_call: 6, count: 3, updates: 2, status: Call::Ok }]
        );
        // An update makes no group by itself: with one call it shows whole.
        assert!(find(&[TEXT, UPD, OK, TEXT]).is_empty());
    }

    #[test]
    fn a_lone_call_is_no_group() {
        assert!(find(&[Q, OK, Q, TEXT, Q, OK, Q]).is_empty());
    }

    #[test]
    fn live_and_failed_groups_start_folded() {
        for (kinds, status) in [([OK, Q, RUN], Call::Running), ([BAD, Q, OK], Call::Failed)] {
            let group = Group { items: 0..3, last_call: 2, count: 2, updates: 0, status };
            assert_eq!(default_rows(&kinds), vec![Row::Header { group, folded: true }]);
        }
    }

    #[test]
    fn pending_approval_starts_open_even_after_a_failure() {
        let group =
            Group { items: 0..2, last_call: 1, count: 2, updates: 0, status: Call::Pending };
        assert_eq!(
            default_rows(&[BAD, ASK]),
            vec![Row::Header { group, folded: false }, Row::Item(0), Row::Item(1)]
        );
    }

    #[test]
    fn expanded_group_stays_open_as_it_grows() {
        for kinds in [&[Q, OK, RUN][..], &[Q, OK, OK, Q], &[Q, OK, OK, Q, BAD, RUN]] {
            let groups = find(kinds);
            let open =
                rows(kinds.len(), &groups, &|group, default| group.items.start != 0 && default);
            assert!(matches!(open.first(), Some(Row::Header { folded: false, .. })));
            assert_eq!(open.len(), kinds.len() + 1);
        }
    }
}
