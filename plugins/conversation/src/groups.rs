//! Back-to-back tool calls fold into one row once they're done: "4 calls ·
//! Bash cargo test …". A group is a run of at least [`MIN_CALLS`] tool calls
//! with nothing but thinking between them; any text Claude writes, a
//! question card or a message ends it.
//!
//! A group shows its calls as usual while they run. Once something follows
//! it (or the thread stops), it gets a header row and starts folded, unless
//! a call failed or waits for approval: those stay in sight. A click on the
//! header folds or unfolds it, whatever it started as.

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

/// How a tool call stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Ok,
    Failed,
    /// Waiting for the user's approval.
    Pending,
    /// No output yet.
    Running,
}

/// A group: the range of items from its first call to its last (thinking
/// before the first or after the last isn't in it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub items: Range<usize>,
    /// Whether it's finished: something follows it, or the thread stopped.
    pub done: bool,
    /// Whether it starts folded once done: no call failed or waits.
    pub foldable: bool,
}

/// The groups in a transcript whose items are `kinds`, in order.
pub fn find(kinds: &[Kind], running: bool) -> Vec<Group> {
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
        while end < kinds.len() && kinds[end] != Kind::Other {
            if matches!(kinds[end], Kind::Call(_)) {
                last_call = end;
            }
            end += 1;
        }
        let items = at..last_call + 1;
        let calls: Vec<Call> = kinds[items.clone()]
            .iter()
            .filter_map(|k| match k {
                Kind::Call(c) => Some(*c),
                _ => None,
            })
            .collect();
        if calls.len() >= MIN_CALLS {
            groups.push(Group {
                done: end < kinds.len() || !running,
                foldable: !calls.iter().any(|c| matches!(c, Call::Failed | Call::Pending)),
                items,
            });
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
    /// A finished group's header, folded (its items aren't rows) or not.
    Header { items: Range<usize>, folded: bool },
}

/// The transcript's rows, for `len` items with these groups. `folded`
/// says whether a finished group is folded, given whether it would start
/// folded and the index of its first item.
pub fn rows(len: usize, groups: &[Group], folded: &dyn Fn(usize, bool) -> bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(len);
    let mut groups = groups.iter().filter(|g| g.done).peekable();
    let mut at = 0;
    while at < len {
        match groups.peek() {
            Some(group) if group.items.start == at => {
                let folded = folded(at, group.foldable);
                rows.push(Row::Header { items: group.items.clone(), folded });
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

    fn group(items: Range<usize>, done: bool, foldable: bool) -> Group {
        Group { items, done, foldable }
    }

    #[test]
    fn back_to_back_calls_group_across_thinking() {
        let kinds = [TEXT, Q, OK, Q, OK, OK, Q, TEXT, OK, TEXT];
        assert_eq!(find(&kinds, true), vec![group(2..6, true, true)]);
    }

    #[test]
    fn a_lone_call_is_no_group() {
        assert!(find(&[TEXT, OK, Q, TEXT, OK], false).is_empty());
    }

    #[test]
    fn a_group_at_the_end_is_done_only_once_the_thread_stops() {
        let kinds = [TEXT, OK, RUN];
        assert_eq!(find(&kinds, true), vec![group(1..3, false, true)]);
        assert_eq!(find(&kinds, false), vec![group(1..3, true, true)]);
    }

    #[test]
    fn failed_or_waiting_calls_keep_a_group_open() {
        assert!(!find(&[OK, BAD, TEXT], true)[0].foldable);
        assert!(!find(&[OK, ASK], false)[0].foldable);
    }

    #[test]
    fn folded_groups_are_one_row() {
        let kinds = [TEXT, OK, Q, OK, TEXT, OK, BAD, TEXT];
        let groups = find(&kinds, false);
        let rows = rows(kinds.len(), &groups, &|_, foldable| foldable);
        assert_eq!(
            rows,
            vec![
                Row::Item(0),
                Row::Header { items: 1..4, folded: true },
                Row::Item(4),
                Row::Header { items: 5..7, folded: false },
                Row::Item(5),
                Row::Item(6),
                Row::Item(7),
            ]
        );
    }

    #[test]
    fn running_groups_have_no_header() {
        let kinds = [TEXT, OK, OK];
        let rows = rows(kinds.len(), &find(&kinds, true), &|_, _| true);
        assert_eq!(rows, vec![Row::Item(0), Row::Item(1), Row::Item(2)]);
    }

    #[test]
    fn the_user_decides_over_the_default() {
        let kinds = [OK, OK, TEXT];
        let groups = find(&kinds, false);
        let open = rows(kinds.len(), &groups, &|_, _| false);
        assert_eq!(open.len(), 4);
        let shut = rows(kinds.len(), &groups, &|_, _| true);
        assert_eq!(shut, vec![Row::Header { items: 0..2, folded: true }, Row::Item(2)]);
    }
}
