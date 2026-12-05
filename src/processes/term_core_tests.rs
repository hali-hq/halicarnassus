use super::*;

fn palette() -> Palette {
    let c = |v: u32| -> gpui::Hsla { gpui::rgb(v).into() };
    Palette {
        ansi: std::array::from_fn(|i| c(0x10_10_10 * u32::try_from(i).unwrap())),
        foreground: c(0x112233),
        background: c(0x445566),
        cursor: c(0x778899),
    }
}

fn core(rows: u16, cols: u16) -> TermCore {
    TermCore::new(Size { rows, cols }, &palette())
}

fn text(screen: &Screen) -> Vec<String> {
    screen.lines.iter().map(|l| l.text.trim_end().to_owned()).collect()
}

fn history_text(screen: &Screen) -> Vec<(u64, String)> {
    screen.history.iter().map(|(n, l)| (*n, l.text.trim_end().to_owned())).collect()
}

#[test]
fn identical_lines_are_counted_exactly() {
    let mut t = core(5, 10);
    // 1000 lines on a 5-row screen: 996 scroll off (the cursor ends on an
    // empty last row).
    for _ in 0..1000 {
        t.feed(b"same\r\n", true);
    }
    let screen = t.publish();
    assert_eq!(screen.history_end, 996);
    assert_eq!(screen.history.len(), 5, "a screenful kept");
    assert_eq!(screen.history.first().map(|(n, _)| *n), Some(991));
    assert!(history_text(&screen).iter().all(|(_, t)| t == "same"));
    // In one go, sliced, the count is the same.
    let mut t = core(5, 10);
    t.feed(&b"same\r\n".repeat(1000), true);
    assert_eq!(t.publish().history_end, 996);
}

#[test]
fn a_scroll_then_a_repaint_adds_one_row() {
    let mut t = core(3, 10);
    t.feed(b"a\r\nb\r\nc", true);
    assert_eq!(t.publish().history_end, 0);
    t.feed(b"\r\nd", true);
    // Repainted in place (ED 2 would push the screen into history, as
    // alacritty does).
    t.feed(b"\x1b[Hx\x1b[K\r\ny\x1b[K\r\nz\x1b[K", true);
    let screen = t.publish();
    assert_eq!(history_text(&screen), [(0, "a".to_owned())]);
    assert_eq!(text(&screen), ["x", "y", "z"]);
}

#[test]
fn reverse_and_margin_scrolls_add_no_history() {
    let mut t = core(4, 10);
    t.feed(b"1\r\n2\r\n3\r\n4", true);
    // Reverse index at the top, and scroll down.
    t.feed(b"\x1b[H\x1bM\x1b[2T", true);
    // A region below the top row: scrolling it adds nothing.
    t.feed(b"\x1b[2;4r\x1b[4;1H\n\n\n\n", true);
    let screen = t.publish();
    assert_eq!(screen.history_end, 0);
    assert!(screen.history.is_empty());
}

#[test]
fn the_alternate_screen_adds_no_rows() {
    let mut t = core(3, 10);
    t.feed(b"a\r\nb\r\nc\r\nd", true);
    let before = t.publish();
    assert_eq!(before.history_end, 1);
    // Enter, scroll a lot, publish, leave, publish.
    t.feed(b"\x1b[?1049h", true);
    t.feed(&b"x\r\n".repeat(50), true);
    let alt = t.publish();
    assert_eq!(alt.history_end, 1);
    assert!(alt.modes & wire::mode::ALT_SCREEN != 0);
    t.feed(b"\x1b[?1049l", true);
    let after = t.publish();
    assert_eq!(after.history_end, 1);
    assert_eq!(text(&after), ["b", "c", "d"]);
    // Entering and leaving between two publishes, too.
    t.feed(b"\x1b[?1049h", true);
    t.feed(&b"y\r\n".repeat(10), true);
    t.feed(b"\x1b[?1049l", true);
    assert_eq!(t.publish().history_end, 1);
}

#[test]
fn clearing_the_scrollback_bumps_the_epoch_even_with_none_left_in_alacritty() {
    let mut t = core(3, 10);
    t.feed(b"a\r\nb\r\nc\r\nd", true);
    let first = t.publish();
    assert_eq!((first.history_epoch, first.history.len()), (0, 1));
    // The screen doesn't change; the history goes.
    t.feed(b"\x1b[3J", true);
    let cleared = t.publish();
    assert_eq!(cleared.history_epoch, 1);
    assert!(cleared.history.is_empty());
    assert_eq!(cleared.history_end, 1, "numbers stay monotonic");
    assert_eq!(text(&cleared), text(&first));
    // Split across feeds, and with rows still in alacritty's history.
    t.feed(b"\r\ne\r\nf\x1b[", true);
    t.feed(b"3", true);
    t.feed(b"J", true);
    assert_eq!(t.publish().history_epoch, 2);
    // A different CSI (ED 2) isn't one.
    t.feed(b"\x1b[2J", true);
    assert_eq!(t.publish().history_epoch, 2);
}

#[test]
fn resizing_moves_history_out_first_without_reflow() {
    let mut t = core(3, 10);
    t.feed(b"0123456789\r\nb\r\nc\r\nd", true);
    assert_eq!(t.term().grid().history_size(), 1, "not moved yet");
    assert!(t.resize(Size { rows: 3, cols: 5 }));
    assert!(!t.resize(Size { rows: 3, cols: 5 }));
    let screen = t.publish();
    // The row that had scrolled off keeps its width.
    assert_eq!(screen.history[0].1.text, "0123456789");
    assert_eq!(screen.size_seq, 1);
    // A smaller screen pushes rows off: they're numbered after it.
    t.resize(Size { rows: 1, cols: 5 });
    let screen = t.publish();
    assert_eq!(history_text(&screen).last().map(|(n, _)| *n), Some(screen.history_end - 1));
    assert_eq!(screen.history.len(), 1, "the store keeps a screenful");
}

#[test]
fn a_flood_keeps_a_screen_and_counts_the_rest() {
    let mut t = core(4, 20);
    let mut bytes = Vec::new();
    for i in 0..10_000 {
        bytes.extend_from_slice(format!("line {i}\r\n").as_bytes());
    }
    t.feed(&bytes, true);
    let screen = t.publish();
    assert_eq!(screen.history_end, 10_000 - 3);
    assert_eq!(
        history_text(&screen),
        [
            (9993, "line 9993".to_owned()),
            (9994, "line 9994".to_owned()),
            (9995, "line 9995".to_owned()),
            (9996, "line 9996".to_owned()),
        ]
    );
    // Alacritty keeps no more than a grow can pull back.
    assert!(t.term().grid().history_size() <= KEEP_FOR_GROW);
}

/// A taller terminal pulls rows back from history as this computer's
/// window does, so the cursor the core reports is where the window shows
/// it; those rows leave the history (retracted), the rest stays.
#[test]
fn a_taller_terminal_pulls_rows_back_like_the_window() {
    use crate::ui::terminal::state::{TermSize, TermState};
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        write!(s, "line {i}\r\n").unwrap();
        s
    });
    let mut t = core(10, 20);
    let mut window = TermState::new(TermSize { rows: 10, cols: 20 });
    t.feed(lines.as_bytes(), true);
    window.feed(lines.as_bytes());
    let before = t.publish();
    t.resize(Size { rows: 30, cols: 20 });
    window.resize(TermSize { rows: 30, cols: 20 });
    let cursor = |t: &mut TermCore| t.feed(b"\x1b[6n", true).replies;
    let window_cursor = window.term.grid().cursor.point;
    let expected = format!("\x1b[{};{}R", window_cursor.line.0 + 1, window_cursor.column.0 + 1);
    assert_eq!(String::from_utf8(cursor(&mut t)).unwrap(), expected);
    let after = t.publish();
    // The rows that came back leave the history; the rest stays, in the
    // same epoch, and numbers go on.
    assert_eq!(after.history_epoch, before.history_epoch);
    let from = before.history_end - 20;
    assert_eq!(after.retract_since(&before).map(|r| r.from), Some(from));
    assert_eq!(after.history_end, before.history_end);
    assert!(after.history.iter().all(|(n, _)| *n < from));
    // 290 rows scrolled off; the 20 newest came back.
    assert_eq!(after.lines[0].text.trim_end(), "line 271");
}

#[test]
fn queries_are_answered_from_the_injected_palette() {
    let mut t = core(4, 20);
    assert_eq!(t.feed(b"\x1b[c", true).replies, b"\x1b[?6c");
    t.feed(b"\x1b[3;5H", true);
    assert_eq!(t.feed(b"\x1b[6n", true).replies, b"\x1b[3;5R");
    let fg = t.feed(b"\x1b]10;?\x07", true).replies;
    assert_eq!(String::from_utf8(fg).unwrap(), "\x1b]10;rgb:1111/2222/3333\x07");
    let bg = t.feed(b"\x1b]11;?\x07", true).replies;
    assert_eq!(String::from_utf8(bg).unwrap(), "\x1b]11;rgb:4444/5555/6666\x07");
    let red = t.feed(b"\x1b]4;1;?\x07", true).replies;
    assert_eq!(String::from_utf8(red).unwrap(), "\x1b]4;1;rgb:1010/1010/1010\x07");
    // A palette the program set wins, and is published.
    t.feed(b"\x1b]4;1;rgb:01/02/03\x07", true);
    let red = t.feed(b"\x1b]4;1;?\x07", true).replies;
    assert_eq!(String::from_utf8(red).unwrap(), "\x1b]4;1;rgb:0101/0202/0303\x07");
    assert_eq!(t.publish().palette[1], Some([1, 2, 3]));
    t.set_cell_px(7, 15);
    let area = t.feed(b"\x1b[14t", true).replies;
    assert_eq!(String::from_utf8(area).unwrap(), format!("\x1b[4;{};{}t", 4 * 15, 20 * 7));
}

#[test]
fn replaying_answers_nothing_and_copies_nothing() {
    let mut t = core(4, 20);
    let osc52 = b"\x1b]52;c;aGVsbG8=\x07";
    let replay = t.feed(&[&b"\x1b[c"[..], osc52].concat(), false);
    assert!(replay.replies.is_empty());
    assert_eq!(replay.clipboard, None);
    assert!(replay.changed);
    let live = t.feed(osc52, true);
    assert_eq!(live.clipboard.as_deref(), Some("hello"));
    // Reading the clipboard is never answered.
    assert!(t.feed(b"\x1b]52;c;?\x07", true).replies.is_empty());
    // Big: kept (a paired computer's delivery caps it, not the core).
    let big = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "x".repeat(wire::MAX_CLIPBOARD + 1),
    );
    let fed = t.feed(format!("\x1b]52;c;{big}\x07").as_bytes(), true);
    assert_eq!(fed.clipboard.map(|c| c.len()), Some(wire::MAX_CLIPBOARD + 1));
    // Not UTF-8: dropped.
    let fed = t.feed(b"\x1b]52;c;//79\x07", true);
    assert_eq!(fed.clipboard, None);
    // The newest of several wins.
    let fed = t.feed(b"\x1b]52;c;YQ==\x07\x1b]52;c;Yg==\x07", true);
    assert_eq!(fed.clipboard.as_deref(), Some("b"));
}

#[test]
fn published_screens_share_unchanged_rows() {
    let mut t = core(4, 20);
    t.feed(b"one\r\ntwo\r\nthree", true);
    let a = t.publish();
    t.feed(b"\x1b[2;1Hxyz", true);
    let b = t.publish();
    assert!(Arc::ptr_eq(&a.lines[0], &b.lines[0]));
    assert!(!Arc::ptr_eq(&a.lines[1], &b.lines[1]));
    assert_eq!(b.lines[1].text.trim_end(), "xyz");
    assert!(Arc::ptr_eq(&a.lines[2], &b.lines[2]));
    assert!(Arc::ptr_eq(&a.palette, &b.palette));
    // Nothing changed: everything shared.
    let c = t.publish();
    assert!(a.lines.iter().zip(&c.lines).skip(2).all(|(x, y)| Arc::ptr_eq(x, y)));
    // After forgetting, nothing is.
    t.forget_published();
    let d = t.publish();
    assert!(!Arc::ptr_eq(&c.lines[0], &d.lines[0]));
    assert_eq!(c.lines, d.lines);
}

#[test]
fn cells_keep_their_exact_columns() {
    let mut t = core(3, 6);
    // Accented (combining), a wide glyph at the right margin, a narrow
    // overwrite of a wide one, emoji with a variation selector.
    t.feed("e\u{301}abcd漢".as_bytes(), true);
    t.feed("\r\n漢字\x1b[1Gx".as_bytes(), true);
    let screen = t.publish();
    let row0 = &screen.lines[0];
    assert_eq!(row0.text.chars().count(), 6);
    assert_eq!(row0.extras, [(0, "\u{301}".to_owned())]);
    // 漢 didn't fit after "eabc" + one column: it wrapped, leaving a
    // leading spacer.
    assert!(row0.wrapped);
    assert!(row0.style_at(5).flags & wire::flags::LEADING_WIDE_SPACER != 0);
    let row1 = &screen.lines[1];
    assert!(row1.text.starts_with("漢"));
    let row2 = &screen.lines[2];
    assert!(row2.text.starts_with('x'), "{row2:?}");
    assert!(row2.style_at(0).flags & wire::flags::WIDE == 0);
    assert!(row2.text.chars().nth(2) == Some('字'));
    assert_eq!(screen.history_end, 0);
    let rows: Vec<_> = screen.lines.iter().map(|l| l.text.chars().count()).collect();
    assert_eq!(rows, [6, 6, 6]);
    t.feed("\r\n\u{2764}\u{fe0f}".as_bytes(), true);
    let screen = t.publish();
    let heart = &screen.lines[2];
    assert!(heart.text.starts_with('\u{2764}'));
    assert_eq!(heart.extras, [(0, "\u{fe0f}".to_owned())]);
}

#[test]
fn modes_round_trip_through_wire_bits() {
    let mode = TermMode::APP_CURSOR | TermMode::BRACKETED_PASTE | TermMode::SGR_MOUSE;
    assert_eq!(mode_from(modes_of(mode)), mode);
    let mut t = core(2, 10);
    t.feed(b"\x1b[?1h\x1b[?2004h\x1b[?1000h", true);
    let bits = t.modes();
    assert!(bits & wire::mode::APP_CURSOR != 0);
    assert!(bits & wire::mode::BRACKETED_PASTE != 0);
    assert!(bits & wire::mode::MOUSE_CLICK != 0);
}

#[test]
fn restored_modes_apply_over_a_replay_that_lost_them() {
    let mut t = core(4, 20);
    t.feed(b"plain text, the mode sequences long gone", false);
    let bits = wire::mode::APP_CURSOR
        | wire::mode::BRACKETED_PASTE
        | wire::mode::MOUSE_DRAG
        | wire::mode::SGR_MOUSE
        | wire::mode::SHOW_CURSOR
        | wire::mode::LINE_WRAP;
    t.restore_modes(bits, false);
    assert_eq!(t.modes() & !wire::mode::ALTERNATE_SCROLL, bits);
    assert!(!t.uncertain());
    assert_eq!(text(&t.publish())[0], "plain text, the mode", "the screen is untouched");
}

#[test]
fn a_buffer_that_disagrees_is_uncertain_until_the_program_switches() {
    // vim entered the alternate screen before the ring's start: the replay
    // rebuilt the primary screen.
    let mut t = core(4, 20);
    t.feed(b"$ vim notes.txt\r\n~\r\n~", false);
    t.restore_modes(wire::mode::ALT_SCREEN | wire::mode::SHOW_CURSOR, true);
    assert!(t.uncertain());
    assert!(t.modes() & wire::mode::ALT_SCREEN == 0, "never switched by us");
    assert!(t.publish().uncertain);
    // Leaving the alternate screen it isn't on: no switch, still unsure.
    t.feed(b"\x1b[?1049l", true);
    assert!(t.uncertain());
    // Entering it: a switch the program made.
    t.feed(b"\x1b[?1049h", true);
    assert!(!t.uncertain());
    // Agreeing buffers are certain.
    let mut t = core(4, 20);
    t.feed(b"\x1b[?1049hfull screen", false);
    t.restore_modes(wire::mode::ALT_SCREEN, true);
    assert!(!t.uncertain());
}

/// A row's links stay within what a client accepts, the run still open at
/// the row's end included: five different 2 KB links side by side.
#[test]
fn a_rows_links_stay_within_what_a_client_takes() {
    let mut t = core(2, 40);
    let mut out = String::new();
    for i in 0..5 {
        let target = format!("https://example.com/{i}/{}", "x".repeat(2000));
        write!(out, "\x1b]8;;{target}\x07L").unwrap();
    }
    t.feed(out.as_bytes(), true);
    let line = t.publish().lines[0].clone();
    let resolved: usize = line.links.iter().map(|(_, _, l)| l.len()).sum();
    assert!(resolved <= wire::MAX_LINK_BYTES_PER_ROW, "{resolved}");
    assert!(!line.links.is_empty());
    let mut tables = wire::Tables::default();
    let row = line.to_wire(0, &mut tables);
    assert!(Line::from_wire_checked(&row, 40, &tables.styles, &tables.links).is_some());
}

/// A scroll sequence can scroll more rows than alacritty keeps: the rows
/// before are lost uncounted, so the history starts a new epoch rather than
/// number them wrong.
#[test]
fn a_scroll_past_alacrittys_history_starts_a_new_epoch() {
    // Each scrolls a screenful (50 rows) in 5 bytes.
    let mut t = core(50, 10);
    t.feed(b"a\r\nb\r\n", true);
    let before = t.publish();
    t.feed("\x1b[99S".repeat(20).as_bytes(), true);
    let after = t.publish();
    assert!(after.history_epoch > before.history_epoch);
    // Plain output never does, a row a byte included.
    let mut t = core(4, 10);
    let epoch = t.publish().history_epoch;
    t.feed("\n".repeat(1000).as_bytes(), true);
    let screen = t.publish();
    assert_eq!(screen.history_epoch, epoch);
    assert_eq!(screen.history_end, 997);
}

/// A width change while a program has the alternate screen: back on the
/// primary screen, rows already numbered aren't counted again (a new epoch
/// instead).
#[test]
fn a_width_change_on_the_alternate_screen_counts_nothing_twice() {
    let mut t = core(10, 40);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        write!(s, "line {i}\r\n").unwrap();
        s
    });
    t.feed(lines.as_bytes(), true);
    let before = t.publish();
    t.feed(b"\x1b[?1049h", true);
    t.resize(Size { rows: 10, cols: 30 });
    t.feed(b"\x1b[?1049l", true);
    let after = t.publish();
    assert_eq!(after.history_end, before.history_end, "nothing numbered again");
    // Output after it counts as usual.
    t.feed(b"next\r\n", true);
    assert_eq!(t.publish().history_end, before.history_end + 1);
}

/// A height change on the alternate screen (taller or shorter): back on
/// the primary screen, a new epoch, no row numbered twice, nothing
/// retracted.
#[test]
fn a_height_change_on_the_alternate_screen_counts_nothing_twice() {
    for rows in [20, 5] {
        let mut t = core(10, 20);
        let lines: String = (0..300).fold(String::new(), |mut s, i| {
            write!(s, "line {i}\r\n").unwrap();
            s
        });
        t.feed(lines.as_bytes(), true);
        let before = t.publish();
        t.feed(b"\x1b[?1049h", true);
        t.resize(Size { rows, cols: 20 });
        t.feed(b"\x1b[?1049l", true);
        let after = t.publish();
        assert_eq!(after.history_epoch, before.history_epoch + 1, "{rows} rows");
        assert_eq!(after.history_end, before.history_end, "{rows} rows");
        assert_eq!(after.retract_count, before.retract_count, "{rows} rows");
    }
}

/// More grows between two frames than a screen remembers: the frame
/// retracts from the epoch's start (coherent, if more than needed).
#[test]
fn more_grows_than_remembered_retract_from_the_epochs_start() {
    let mut t = core(10, 20);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        write!(s, "line {i}\r\n").unwrap();
        s
    });
    t.feed(lines.as_bytes(), true);
    let before = t.publish();
    for rows in 11..=(11 + u16::try_from(RETRACTS).unwrap() + 1) {
        t.resize(Size { rows, cols: 20 });
    }
    let after = t.publish();
    let retract = after.retract_since(&before).unwrap();
    assert_eq!(retract.from, after.history_start);
    // A few grows: exactly the rows that came back.
    let mut t = core(10, 20);
    t.feed(lines.as_bytes(), true);
    let before = t.publish();
    for rows in 11..=13 {
        t.resize(Size { rows, cols: 20 });
    }
    let after = t.publish();
    assert_eq!(after.retract_since(&before).unwrap().from, before.history_end - 3);
}
