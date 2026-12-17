//! The transcript's landmarks on its scrollbar: your prompts, failures,
//! what waits on you, and dividers. Worked out per item when it changes,
//! and placed on the rows the transcript really shows, so a folded group
//! of calls marks its header and the remote "load earlier" row counts.

use hal_sdk::{ListMarkEmphasis, list_marks::Mark};

use crate::groups::Row;

/// What an item is as a landmark, most urgent last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    Divider,
    Prompt,
    Failed,
    Waiting,
}

/// An item's landmark, kept with its revision.
#[derive(Clone, Debug, PartialEq)]
pub struct Landmark {
    pub what: What,
    pub title: String,
    pub detail: String,
    /// Unix seconds, when known.
    pub at: Option<u64>,
}

/// The most of an item's text a mark carries (the host keeps less).
const SNIPPET: usize = 240;

/// `text` on one line, cut to what a mark shows.
pub fn snippet(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if out.chars().count() >= SNIPPET {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if let Some((end, _)) = out.char_indices().nth(SNIPPET) {
        out.truncate(end);
    }
    out
}

/// The marks for a transcript's `rows`, which start `first_row` rows down
/// the list. `landmark` gives an item's. Prompts are numbered as turns
/// when `numbered` (the transcript starts at the thread's start).
pub fn marks<'a>(
    rows: &[Row],
    first_row: usize,
    numbered: bool,
    mut landmark: impl FnMut(usize) -> Option<&'a Landmark>,
) -> Vec<Mark> {
    let mut out = Vec::new();
    let mut turn = 0;
    for (at, row) in rows.iter().enumerate() {
        let Ok(row_ix) = u32::try_from(first_row + at) else { break };
        // Prompts in the row past the one it marks.
        let mut after = 0;
        let found = match row {
            &Row::Item(ix) => landmark(ix),
            // A folded group marks its header with its most urgent call; an
            // open one leaves it to the calls, rows of their own.
            // The first of the most urgent.
            Row::Header { group, folded: true } => group
                .items
                .clone()
                .filter_map(&mut landmark)
                .filter(|l| l.what >= What::Failed)
                .fold(None, |best: Option<&Landmark>, l| match best {
                    Some(best) if best.what >= l.what => Some(best),
                    _ => Some(l),
                }),
            // A turn's line marks its message, and counts those in it.
            Row::Turn { turn: earlier, folded: true } => {
                let mut prompts = (earlier.items.clone())
                    .filter_map(&mut landmark)
                    .filter(|l| l.what == What::Prompt);
                let first = prompts.next();
                after = prompts.count();
                first
            }
            Row::Header { folded: false, .. }
            | Row::Turn { folded: false, .. }
            | Row::Earlier { .. } => None,
        };
        let Some(found) = found else { continue };
        let mut title = found.title.clone();
        if found.what == What::Prompt {
            turn += 1;
            if numbered {
                title = format!("{title} · Turn {turn}");
            }
        }
        turn += after;
        out.push(Mark {
            row: row_ix,
            emphasis: match found.what {
                What::Divider => ListMarkEmphasis::Muted,
                What::Prompt => ListMarkEmphasis::Accent,
                What::Failed => ListMarkEmphasis::Danger,
                What::Waiting => ListMarkEmphasis::Attention,
            },
            title,
            detail: found.detail.clone(),
            at: found.at,
        });
    }
    out
}

/// Put the "New messages" divider in `marks` (sorted by row) at `row`,
/// moving the marks of the rows at and under it down one, as the divider's
/// row moves those rows. Its mark is pinned: it keeps its spot, so a click
/// reaches it even where an approval or a failure crowds it.
pub fn with_divider(marks: &mut Vec<Mark>, row: usize) {
    let Ok(row) = u32::try_from(row) else { return };
    let at = marks.partition_point(|m| m.row < row);
    for mark in &mut marks[at..] {
        mark.row += 1;
    }
    marks.insert(
        at,
        Mark {
            row,
            emphasis: ListMarkEmphasis::Pinned,
            title: "New messages".into(),
            detail: "First unread message".into(),
            at: None,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::{Call, Group};

    fn mark(what: What, title: &str) -> Landmark {
        Landmark { what, title: title.into(), detail: format!("{title} detail"), at: None }
    }

    fn summary(marks: &[Mark]) -> Vec<(u32, String)> {
        marks.iter().map(|m| (m.row, m.title.clone())).collect()
    }

    #[test]
    fn a_folded_failed_group_marks_its_header_with_the_failing_call() {
        // A prompt, then a folded group of three calls whose last succeeded.
        let items = [
            Some(mark(What::Prompt, "You")),
            None,
            Some(mark(What::Failed, "Failed · Bash")),
            None,
        ];
        let group = Group { items: 1..4, last_call: 3, count: 3, status: Call::Failed };
        let rows = [Row::Item(0), Row::Header { group: group.clone(), folded: true }];
        let marks = marks(&rows, 0, true, |ix| items[ix].as_ref());
        assert_eq!(summary(&marks), [(0, "You · Turn 1".into()), (1, "Failed · Bash".into())]);
        assert!(marks[1].emphasis == ListMarkEmphasis::Danger);
        assert_eq!(marks[1].detail, "Failed · Bash detail");
        // Open, the header has none and the call marks its own row.
        let rows = [
            Row::Item(0),
            Row::Header { group, folded: false },
            Row::Item(1),
            Row::Item(2),
            Row::Item(3),
        ];
        let marks = super::marks(&rows, 0, true, |ix| items[ix].as_ref());
        assert_eq!(summary(&marks), [(0, "You · Turn 1".into()), (3, "Failed · Bash".into())]);
    }

    #[test]
    fn a_group_waiting_on_you_shows_the_wait_over_a_failure() {
        let items = [Some(mark(What::Failed, "Failed")), Some(mark(What::Waiting, "Waiting"))];
        let group = Group { items: 0..2, last_call: 1, count: 2, status: Call::Pending };
        let marks = marks(&[Row::Header { group, folded: true }], 0, true, |ix| items[ix].as_ref());
        assert_eq!(summary(&marks), [(0, "Waiting".into())]);
        assert!(marks[0].emphasis == ListMarkEmphasis::Attention);
    }

    #[test]
    fn an_answered_approval_loses_its_dot() {
        let rows = [Row::Item(0), Row::Item(1)];
        let waiting = [Some(mark(What::Prompt, "You")), Some(mark(What::Waiting, "Waiting"))];
        let answered = [Some(mark(What::Prompt, "You")), None];
        let before = marks(&rows, 0, true, |ix| waiting[ix].as_ref());
        let after = marks(&rows, 0, true, |ix| answered[ix].as_ref());
        assert_eq!(before.len(), 2);
        assert_eq!(summary(&after), [(0, "You · Turn 1".into())]);
        assert!(before != after);
    }

    #[test]
    fn a_remote_load_earlier_row_shifts_rows_and_drops_turn_numbers() {
        let items = [Some(mark(What::Prompt, "You")), Some(mark(What::Divider, "Compacted"))];
        let rows = [Row::Item(0), Row::Item(1)];
        let marks = marks(&rows, 1, false, |ix| items[ix].as_ref());
        assert_eq!(summary(&marks), [(1, "You".into()), (2, "Compacted".into())]);
        assert!(marks[1].emphasis == ListMarkEmphasis::Muted);
    }

    #[test]
    fn the_divider_takes_its_row_and_moves_the_rest_down() {
        let items = [Some(mark(What::Prompt, "You")), Some(mark(What::Failed, "Failed"))];
        let mut marks = marks(&[Row::Item(0), Row::Item(1)], 0, true, |ix| items[ix].as_ref());
        with_divider(&mut marks, 1);
        assert_eq!(
            summary(&marks),
            [(0, "You · Turn 1".into()), (1, "New messages".into()), (2, "Failed".into())]
        );
        assert!(marks[1].emphasis == ListMarkEmphasis::Pinned);
    }

    #[test]
    fn snippets_are_one_line_and_short() {
        assert_eq!(snippet("  Fix the\n\nbuild,  please "), "Fix the build, please");
        assert_eq!(snippet(&"word ".repeat(200)).chars().count(), SNIPPET);
    }

    #[test]
    fn a_turns_line_marks_its_message_and_keeps_the_count() {
        let prompt = || Some(mark(What::Prompt, "You"));
        // A turn with two messages, then one with one.
        let items = [prompt(), prompt(), None, prompt()];
        let turn = crate::quiet::Turn {
            items: 0..3,
            prompt: Some(0),
            calls: 0,
            failed: false,
            waiting: false,
        };
        let rows =
            [Row::Turn { turn, folded: true }, Row::Earlier { turns: 1, above: 2 }, Row::Item(3)];
        let marks = marks(&rows, 0, true, |ix| items[ix].as_ref());
        let got: Vec<_> = marks.iter().map(|m| (m.row, m.title.as_str())).collect();
        assert_eq!(got, [(0, "You · Turn 1"), (2, "You · Turn 3")]);
    }
}
