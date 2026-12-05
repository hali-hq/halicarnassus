use hal_remote_proto::term::{FrameMeta, Style, TermColor, TermRow};

use super::*;

fn row(line: u64, text: &str) -> TermRow {
    TermRow { line, text: text.into(), ..TermRow::default() }
}

fn frame(rev: u64, base: Option<u64>, meta: FrameMeta, rows: Vec<TermRow>) -> TermFrame {
    TermFrame {
        handle: 1,
        rev,
        base,
        part: 0,
        parts: 1,
        meta: Some(meta),
        rows,
        ..TermFrame::default()
    }
}

fn meta(rows: u16, cols: u16) -> FrameMeta {
    FrameMeta { rows, cols, ..FrameMeta::default() }
}

#[test]
fn frames_apply_in_a_chain_and_a_broken_one_is_refused() {
    let mut m = ScreenModel::default();
    m.apply(&[frame(1, None, meta(2, 3), vec![row(0, "abc"), row(1, "def")])]).unwrap();
    assert_eq!(m.line_text(1).as_deref(), Some("def"));
    m.apply(&[frame(2, Some(1), meta(2, 3), vec![row(1, "xyz")])]).unwrap();
    assert_eq!((m.line_text(0).as_deref(), m.line_text(1).as_deref()), (Some("abc"), Some("xyz")));
    // Not based on the last applied.
    let stale = m.apply(&[frame(3, Some(1), meta(2, 3), vec![])]);
    assert_eq!(stale, Err(FrameError::UnknownBase));
    // Wrong width, or off the screen.
    assert_eq!(
        m.apply(&[frame(3, Some(2), meta(2, 3), vec![row(0, "toolong")])]),
        Err(FrameError::Malformed)
    );
    let mut m2 = m.clone();
    assert_eq!(
        m2.apply(&[frame(3, Some(2), meta(2, 3), vec![row(5, "abc")])]),
        Err(FrameError::Malformed)
    );
    // A full frame starts over, whatever came before.
    m.apply(&[frame(9, None, meta(1, 2), vec![row(0, "hi")])]).unwrap();
    assert_eq!((m.rows, m.cols, m.rev), (1, 2, 9));
}

#[test]
fn styles_links_palette_and_exit_come_through() {
    let red = Style { fg: TermColor::Indexed(1), ..Style::plain() };
    let mut m = ScreenModel::default();
    let mut f = frame(
        1,
        None,
        meta(1, 4),
        vec![TermRow {
            line: 0,
            text: "ab c".into(),
            styles: vec![(1, 0)],
            links: vec![(3, 4, 0)],
            ..TermRow::default()
        }],
    );
    f.styles = vec![red];
    f.links = vec!["https://example.com".into()];
    let m0 = f.meta.as_mut().unwrap();
    m0.palette = vec![wire::PaletteChange { index: 257, rgb: Some([1, 2, 3]) }];
    m0.exit = Some(ExitStatus::Exited { code: 1 });
    m.apply(&[f]).unwrap();
    assert_eq!(m.lines[0].style_at(1), red);
    assert_eq!(m.lines[0].links, [(3, 4, "https://example.com".to_owned())]);
    assert_eq!(m.palette.get(&257), Some(&[1, 2, 3]));
    // Exit stays once set.
    m.apply(&[frame(2, Some(1), meta(1, 4), vec![])]).unwrap();
    assert_eq!(m.exit, Some(ExitStatus::Exited { code: 1 }));
}

#[test]
fn history_keeps_numbers_gaps_and_its_bound() {
    let mut m = ScreenModel::default();
    let mut first = frame(1, None, meta(1, 2), vec![row(0, "  ")]);
    first.history = vec![row(0, "a "), row(1, "b ")];
    m.apply(&[first]).unwrap();
    // More than a screenful went by: a gap, then the newest.
    let mut next = frame(2, Some(1), meta(1, 2), vec![]);
    next.meta.as_mut().unwrap().gap = Some(Gap { from: 2, to: 50 });
    next.history = vec![row(50, "c ")];
    m.apply(&[next]).unwrap();
    assert_eq!(m.history.len(), 4);
    assert_eq!(m.history[2], HistoryEntry::Gap(Gap { from: 2, to: 50 }));
    // Numbers only go up.
    let mut back = frame(3, Some(2), meta(1, 2), vec![]);
    back.history = vec![row(10, "x ")];
    assert_eq!(m.clone().apply(&[back]), Err(FrameError::Malformed));
    // A clear (new epoch) drops it, and says so.
    let resets = m.resets;
    let mut cleared = frame(3, Some(2), meta(1, 2), vec![]);
    cleared.meta.as_mut().unwrap().history_epoch = 1;
    m.apply(&[cleared]).unwrap();
    assert!(m.history.is_empty());
    assert!(m.resets > resets);
    // Past the bound, the oldest become one gap (a screenful a frame).
    let mut m = ScreenModel::default();
    let total = MAX_HISTORY_ROWS as u64 + 10;
    let mut base = None;
    for (rev, start) in (0..total).step_by(200).enumerate() {
        let rev = rev as u64 + 1;
        let mut f =
            frame(rev, base, meta(1, 2), if base.is_none() { vec![row(0, "  ")] } else { vec![] });
        f.history = (start..(start + 200).min(total)).map(|n| row(n, "r ")).collect();
        m.apply(&[f]).unwrap();
        base = Some(rev);
    }
    // Entries count, the gap included.
    assert_eq!(m.history.len(), MAX_HISTORY_ROWS);
    assert_eq!(m.history[0], HistoryEntry::Gap(Gap { from: 0, to: 11 }));
    m.trim(5);
    assert_eq!(m.history.len(), 5);
    assert_eq!(m.history[0], HistoryEntry::Gap(Gap { from: 0, to: total - 4 }));
}

/// Gap-only frames don't grow the history: gaps in a row are one entry.
#[test]
fn gaps_in_a_row_are_one_entry() {
    let mut m = ScreenModel::default();
    m.apply(&[frame(1, None, meta(1, 2), vec![row(0, "  ")])]).unwrap();
    for rev in 2..2000u64 {
        let mut f = frame(rev, Some(rev - 1), meta(1, 2), vec![]);
        f.meta.as_mut().unwrap().gap = Some(Gap { from: rev * 10, to: rev * 10 + 5 });
        m.apply(&[f]).unwrap();
    }
    assert_eq!(m.history.len(), 1);
    assert_eq!(m.history[0], HistoryEntry::Gap(Gap { from: 20, to: 19_995 }));
}

fn part(rev: u64, part: u32, parts: u32) -> TermFrame {
    TermFrame {
        handle: 1,
        rev,
        base: None,
        part,
        parts,
        meta: (part == 0).then(|| meta(1, 2)),
        ..TermFrame::default()
    }
}

#[test]
fn parts_are_assembled_in_order_or_not_at_all() {
    let mut a = Assembler::default();
    assert_eq!(a.part(part(1, 0, 3)), Ok(None));
    assert_eq!(a.part(part(1, 1, 3)), Ok(None));
    let whole = a.part(part(1, 2, 3)).unwrap().unwrap();
    assert_eq!(whole.len(), 3);
    // A missing part.
    a.part(part(2, 0, 3)).unwrap();
    assert_eq!(a.part(part(2, 2, 3)), Err(FrameError::Parts));
    // Out of order, from the start.
    assert_eq!(a.part(part(3, 1, 2)), Err(FrameError::Parts));
    // Another frame's part in the middle of one.
    a.part(part(4, 0, 2)).unwrap();
    assert_eq!(a.part(part(5, 1, 2)), Err(FrameError::Parts));
    // A single part frame is whole at once.
    assert_eq!(a.part(part(6, 0, 1)).unwrap().map(|p| p.len()), Some(1));
}

/// A part of a frame that would hold more than a frame may, or more than
/// the connection's frames may together, is refused as it comes.
#[test]
fn assemblies_are_budgeted_per_frame_and_per_connection() {
    // Parts of 1 MiB of link table each (no rows to count).
    let big = |handle, n| TermFrame {
        handle,
        rev: 1,
        part: n,
        parts: wire::MAX_FRAME_PARTS,
        meta: (n == 0).then(|| meta(1, 2)),
        links: vec!["x".repeat(1 << 20)],
        ..TermFrame::default()
    };
    let mut a = Assembler::default();
    let mut refused = None;
    for n in 0..wire::MAX_FRAME_PARTS {
        if a.part(big(1, n)) == Err(FrameError::Budget) {
            refused = Some(n);
            break;
        }
    }
    let n = refused.expect("one frame is bounded");
    assert!(n as usize <= MAX_FRAME_MEMORY >> 20, "{n}");
    assert_eq!(a.bytes(), 0, "what it held is dropped");
    // Three handles, each under a frame's bound, pass the connection's.
    let mut a = Assembler::default();
    let mut refused = false;
    'outer: for n in 0..wire::MAX_FRAME_PARTS {
        for handle in 1..=3 {
            if a.part(big(handle, n)) == Err(FrameError::Budget) {
                refused = true;
                break 'outer;
            }
        }
    }
    assert!(refused);
    assert!(a.bytes() <= MAX_ASSEMBLY_BYTES);
}

/// Each part is checked as it comes: metadata in part zero only, a valid
/// palette, at most a screenful of rows and of history.
#[test]
fn parts_are_checked_as_they_come() {
    let mut a = Assembler::default();
    // Metadata (an oversized palette) in a later part.
    a.part(part(1, 0, 2)).unwrap();
    let mut later = part(1, 1, 2);
    later.meta = Some(FrameMeta {
        palette: vec![wire::PaletteChange { index: 1, rgb: None }; 100_000],
        ..meta(1, 2)
    });
    assert_eq!(a.part(later), Err(FrameError::Malformed));
    // An oversized palette in part zero.
    let mut first = part(2, 0, 2);
    first.meta.as_mut().unwrap().palette =
        vec![wire::PaletteChange { index: 1, rgb: None }; usize::from(wire::PALETTE_LEN) + 1];
    assert_eq!(a.part(first), Err(FrameError::Malformed));
    // No metadata in part zero.
    let mut bare = part(3, 0, 1);
    bare.meta = None;
    assert_eq!(a.part(bare), Err(FrameError::Malformed));
    // More screen rows than the screen has, across parts.
    let rows = |rev, n| TermFrame { rows: vec![row(0, "ab")], ..part(rev, n, 3) };
    a.part(rows(4, 0)).unwrap();
    assert_eq!(a.part(rows(4, 1)), Err(FrameError::Malformed));
    // More history than a screenful.
    let mut history = part(5, 0, 1);
    history.history = (0..=u64::from(wire::MAX_ROWS)).map(|n| row(n, "ab")).collect();
    assert_eq!(a.part(history), Err(FrameError::Malformed));
    // Too many parts.
    assert_eq!(a.part(part(6, 0, wire::MAX_FRAME_PARTS + 1)), Err(FrameError::Parts));
    assert_eq!(a.bytes(), 0);
}

#[test]
fn input_goes_in_order_merging_text_and_within_the_limit() {
    let mut q = InputQueue::default();
    q.push(1, Input::Text("a".into()));
    q.push(1, Input::Text("b".into()));
    q.push(1, Input::Key { key: "enter".into(), modifiers: Modifiers::default() });
    q.push(1, Input::Text("c".into()));
    q.ack(1, 3);
    q.ack(1, 4);
    let sent = q.next();
    let kinds: Vec<String> = sent.iter().map(|(_, r)| format!("{r:?}")).collect();
    assert!(kinds[0].contains("TerminalAck") && kinds[0].contains("rev: 4"), "{kinds:?}");
    assert!(kinds[1].contains("text: \"ab\""));
    assert!(kinds[2].contains("TerminalKey"));
    assert!(kinds[3].contains("text: \"c\""));
    // Six at most wait for replies.
    for _ in 0..10 {
        q.push(2, Input::Key { key: "x".into(), modifiers: Modifiers::default() });
    }
    assert_eq!(q.next().len(), MAX_OUTSTANDING - 4);
    assert!(q.next().is_empty());
    q.replied(1);
    assert_eq!(q.next().len(), 1);
    // A replaced handle drops what it hadn't sent, and its waiting replies.
    q.forget(2);
    assert!(!q.pending(2));
    assert_eq!(q.next().len(), 0);
    for _ in 0..4 {
        q.replied(1);
    }
    q.push(3, Input::Text("z".into()));
    assert_eq!(q.next().len(), 1);
}

#[test]
fn a_paste_goes_in_parts_back_to_back() {
    let mut q = InputQueue::default();
    let text = "é".repeat(wire::MAX_PASTE_PART);
    q.push(1, Input::Paste(text.clone()));
    q.push(1, Input::Text("after".into()));
    let sent = q.next();
    let parts: Vec<(u32, bool, usize)> = sent
        .iter()
        .filter_map(|(_, r)| match r {
            Request::TerminalPaste { part, last, text, .. } => Some((*part, *last, text.len())),
            _ => None,
        })
        .collect();
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().all(|(_, _, len)| *len <= wire::MAX_PASTE_PART));
    assert_eq!(parts[1].1, true);
    assert!(matches!(sent[2].1, Request::TerminalText { .. }), "nothing inside the paste");
}

#[test]
fn the_most_recently_focused_pane_is_elected_else_the_newest_shown() {
    assert_eq!(elect::<u32>(&[]), None);
    assert_eq!(elect(&[(1, None, 5), (2, None, 9)]), Some(2));
    assert_eq!(elect(&[(1, Some(3), 5), (2, None, 9)]), Some(1));
    assert_eq!(elect(&[(1, Some(3), 5), (2, Some(4), 1)]), Some(2));
}

/// A model with one good frame applied, and a check that a refused frame
/// leaves it exactly so.
fn good() -> ScreenModel {
    let mut m = ScreenModel::default();
    m.apply(&[frame(1, None, meta(2, 4), vec![row(0, "abcd"), row(1, "efgh")])]).unwrap();
    m
}

fn refused(f: TermFrame) {
    let mut m = good();
    let before = m.clone();
    assert!(m.apply(&[f]).is_err());
    assert_eq!(m, before, "the last good model is untouched");
}

#[test]
fn a_frame_beyond_the_hosts_limits_is_refused_before_anything_is_allocated() {
    use hal_remote_proto::term::{MAX_COLS, MAX_ROWS};
    // u16 dimensions would allow gigabytes of blank cells.
    refused(frame(2, None, meta(u16::MAX, u16::MAX), vec![]));
    refused(frame(2, None, meta(MAX_ROWS + 1, 4), vec![]));
    refused(frame(2, None, meta(2, MAX_COLS + 1), vec![]));
    refused(frame(2, None, meta(0, 4), vec![]));
    // A row off the screen, or of the wrong width.
    refused(frame(2, Some(1), meta(2, 4), vec![row(2, "abcd")]));
    refused(frame(2, Some(1), meta(2, 4), vec![row(0, "abc")]));
    // Palette: an index past the table, or more entries than it has.
    let mut f = frame(2, Some(1), meta(2, 4), vec![]);
    f.meta.as_mut().unwrap().palette = vec![wire::PaletteChange { index: 9999, rgb: None }];
    refused(f);
    let mut f = frame(2, Some(1), meta(2, 4), vec![]);
    f.meta.as_mut().unwrap().palette = vec![wire::PaletteChange { index: 1, rgb: None }; 300];
    refused(f);
}

#[test]
fn runs_extras_and_links_must_fit_their_row_and_tables() {
    let styled = |styles: Vec<(u16, u32)>| {
        let mut f = frame(2, Some(1), meta(2, 4), vec![TermRow { styles, ..row(0, "abcd") }]);
        f.styles = vec![Style::plain(); 2];
        f
    };
    refused(styled(vec![(4, 0)]));
    refused(styled(vec![(2, 0), (1, 1)]));
    refused(styled(vec![(0, 5)]));
    let extras = |extras: Vec<(u16, String)>| {
        frame(2, Some(1), meta(2, 4), vec![TermRow { extras, ..row(0, "abcd") }])
    };
    refused(extras(vec![(4, "\u{301}".into())]));
    refused(extras(vec![(0, "\u{301}".repeat(wire::MAX_EXTRAS_PER_CELL + 1))]));
    refused(extras(
        (0..4)
            .map(|c| (c, "\u{301}\u{302}\u{303}\u{304}".repeat(1)))
            .chain([(0, "x".repeat(wire::MAX_EXTRAS_PER_ROW))])
            .collect(),
    ));
    let linked = |links: Vec<(u16, u16, u32)>, targets: Vec<String>| {
        let mut f = frame(2, Some(1), meta(2, 4), vec![TermRow { links, ..row(0, "abcd") }]);
        f.links = targets;
        f
    };
    let short = || vec!["https://example.com".to_owned()];
    refused(linked(vec![(2, 2, 0)], short()));
    refused(linked(vec![(0, 5, 0)], short()));
    refused(linked(vec![(0, 1, 3)], short()));
    refused(linked(vec![(0, 1, 0)], vec!["x".repeat(wire::MAX_LINK + 1)]));
    // Each run costs its target: many runs of one long link pass the row's
    // budget.
    let long = vec!["x".repeat(wire::MAX_LINK)];
    refused(linked((0..4).map(|c| (c, c + 1, 0)).chain([(0, 1, 0)]).collect(), long));
}

/// Screen rows come once each and in range, a baseline has them all, and a
/// frame has at most a screenful of history.
#[test]
fn rows_are_unique_in_range_and_a_baseline_is_complete() {
    // Twice the same row (decoded twice, then one dropped).
    refused(frame(2, Some(1), meta(2, 4), vec![row(0, "abcd"), row(0, "abcd")]));
    // Across parts too.
    let mut a = frame(2, Some(1), meta(2, 4), vec![row(1, "abcd")]);
    a.parts = 2;
    let b =
        TermFrame { part: 1, meta: None, ..frame(2, Some(1), meta(2, 4), vec![row(1, "abcd")]) };
    let mut m = good();
    let before = m.clone();
    assert_eq!(m.apply(&[a, b]), Err(FrameError::Malformed));
    assert_eq!(m, before);
    // Out of range.
    refused(frame(2, Some(1), meta(2, 4), vec![row(u64::MAX, "abcd")]));
    // A baseline, or a resize, without every row.
    refused(frame(2, None, meta(2, 4), vec![row(0, "abcd")]));
    refused(frame(2, Some(1), meta(3, 4), vec![row(0, "abcd"), row(1, "abcd")]));
    // More than a screenful of history.
    let mut f = frame(2, Some(1), meta(2, 4), vec![]);
    f.history = (0..=u64::from(wire::MAX_ROWS)).map(|n| row(n, "ab")).collect();
    refused(f);
    // Metadata past part zero.
    let mut a = frame(2, Some(1), meta(2, 4), vec![]);
    a.parts = 2;
    let b = TermFrame { part: 1, ..frame(2, Some(1), meta(2, 4), vec![]) };
    let mut m = good();
    assert_eq!(m.apply(&[a, b]), Err(FrameError::Malformed));
}

/// Links resolve into every run that has them: what decoding takes counts
/// each, and the most a host may send stays within the decoded budget.
#[test]
fn link_expansion_is_counted_per_run() {
    let link = "x".repeat(wire::MAX_LINK);
    let runs: Vec<(u16, u16, u32)> = (0..4).map(|c| (c, c + 1, 0)).collect();
    let r = TermRow { links: runs, ..row(0, &"a".repeat(500)) };
    let one = decoded_bytes(&r, std::slice::from_ref(&link)).unwrap();
    assert!(one >= wire::MAX_LINK_BYTES_PER_ROW, "{one}");
    assert_eq!(decoded_bytes(&r, &[]), None, "an index the table doesn't have");
    // The worst a host may send: every row of a frame at its limits.
    let worst = TermRow {
        text: "\u{10348}".repeat(usize::from(wire::MAX_COLS)),
        styles: (0..wire::MAX_COLS).map(|c| (c, 0)).collect(),
        extras: (0..wire::MAX_EXTRAS_PER_ROW / 4).map(|c| (c as u16, "\u{301}".into())).collect(),
        ..r
    };
    let per_row = decoded_bytes(&worst, std::slice::from_ref(&link)).unwrap();
    assert!(per_row * wire::MAX_FRAME_ROWS <= MAX_DECODED_BYTES, "{per_row}");
}

/// Rows that went back onto the screen (a taller terminal) leave the
/// history held; the rest stays, and numbers go on from where they were.
#[test]
fn retracted_history_rows_go_and_the_rest_stays() {
    let mut m = ScreenModel::default();
    let mut first = frame(1, None, meta(1, 2), vec![row(0, "  ")]);
    first.history = (0..10).map(|n| row(n, "r ")).collect();
    m.apply(&[first]).unwrap();
    let resets = m.resets;
    let mut taller = frame(2, Some(1), meta(3, 2), vec![row(0, "r "), row(1, "r "), row(2, "  ")]);
    taller.meta.as_mut().unwrap().history_retract = Some(8);
    m.apply(&[taller]).unwrap();
    assert_eq!(m.history_rows(), 8, "rows 0 to 7 kept");
    assert!(m.resets > resets);
    // Those rows scroll off again with new numbers.
    let mut again = frame(3, Some(2), meta(3, 2), vec![]);
    again.history = vec![row(10, "r "), row(11, "r ")];
    m.apply(&[again]).unwrap();
    assert_eq!(m.history_rows(), 10);
    // A gap reaching past it is cut there.
    let mut m = ScreenModel::default();
    m.apply(&[frame(1, None, meta(1, 2), vec![row(0, "  ")])]).unwrap();
    let mut gap = frame(2, Some(1), meta(1, 2), vec![]);
    gap.meta.as_mut().unwrap().gap = Some(Gap { from: 0, to: 50 });
    m.apply(&[gap]).unwrap();
    let mut back = frame(3, Some(2), meta(1, 2), vec![]);
    back.meta.as_mut().unwrap().history_retract = Some(40);
    m.apply(&[back]).unwrap();
    assert_eq!(m.history[0], HistoryEntry::Gap(Gap { from: 0, to: 40 }));
}
