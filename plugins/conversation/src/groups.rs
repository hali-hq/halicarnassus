//! Back-to-back tool calls fold into one row as they arrive: "4 calls ·
//! Bash cargo test …". A group is a run of at least [`MIN_CALLS`] tool calls
//! with nothing but thinking between them; any text Claude writes, a
//! question card or a message ends it.
//!
//! Groups start folded even while calls run or after one fails. A pending
//! approval starts its group open so its controls are visible. Clicking the
//! header overrides the default for the life of the group.

use std::ops::Range;

/// The fewest calls that make a group.
pub const MIN_CALLS: usize = 2;

/// What a transcript item is, as far as grouping goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Call(Call),
    /// Thinking, or text with nothing in it: part of a group it falls in.
    Quiet,
    /// Anything else (text, a message, a question card): ends a group.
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

/// A group: the range of items from its first call to its last (thinking
/// before the first or after the last isn't in it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub items: Range<usize>,
    pub count: usize,
    pub status: Call,
}

/// The groups in a transcript whose items are `kinds`, in order.
pub fn find(kinds: &[Kind]) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut at = 0;
    while at < kinds.len() {
        if !matches!(kinds[at], Kind::Call(_)) {
            at += 1;
            continue;
        }
        // From this call through every call and quiet item after it.
        let mut end = at;
        let mut last_call = at;
        let mut count = 0;
        let mut status = Call::Ok;
        while end < kinds.len() && kinds[end] != Kind::Other {
            if let Kind::Call(call) = kinds[end] {
                count += 1;
                status = status.max(call);
                last_call = end;
            }
            end += 1;
        }
        if count >= MIN_CALLS {
            groups.push(Group { items: at..last_call + 1, count, status });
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
}

/// The transcript's rows, for `len` items with these groups. `folded`
/// says whether a group is folded, given whether it would start
/// folded and the index of its first item.
pub fn rows(len: usize, groups: &[Group], folded: &dyn Fn(usize, bool) -> bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(len);
    let mut groups = groups.iter().peekable();
    let mut at = 0;
    while at < len {
        match groups.peek() {
            Some(group) if group.items.start == at => {
                let folded = folded(at, group.status != Call::Pending);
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
    const TEXT: Kind = Kind::Other;

    fn default_rows(kinds: &[Kind]) -> Vec<Row> {
        rows(kinds.len(), &find(kinds), &|_, folded| folded)
    }

    #[test]
    fn back_to_back_calls_group_across_thinking() {
        let kinds = [TEXT, Q, OK, Q, OK, OK, Q, TEXT, OK, TEXT];
        assert_eq!(find(&kinds), vec![Group { items: 2..6, count: 3, status: Call::Ok }]);
    }

    #[test]
    fn a_lone_call_is_no_group() {
        assert!(find(&[TEXT, OK, Q, TEXT, OK]).is_empty());
    }

    #[test]
    fn live_and_failed_groups_start_folded() {
        for (kinds, status) in [([OK, Q, RUN], Call::Running), ([BAD, Q, OK], Call::Failed)] {
            let group = Group { items: 0..3, count: 2, status };
            assert_eq!(default_rows(&kinds), vec![Row::Header { group, folded: true }]);
        }
    }

    #[test]
    fn pending_approval_starts_open_even_after_a_failure() {
        let group = Group { items: 0..2, count: 2, status: Call::Pending };
        assert_eq!(
            default_rows(&[BAD, ASK]),
            vec![Row::Header { group, folded: false }, Row::Item(0), Row::Item(1)]
        );
    }

    #[test]
    fn expanded_group_stays_open_as_it_grows() {
        for kinds in [&[OK, RUN][..], &[OK, OK, Q, BAD, RUN]] {
            let groups = find(kinds);
            let open = rows(kinds.len(), &groups, &|first, default| first != 0 && default);
            assert!(matches!(open.first(), Some(Row::Header { folded: false, .. })));
            assert_eq!(open.len(), kinds.len() + 1);
        }
    }
}
