use std::collections::BTreeMap;

use super::*;
use crate::{
    processes::{
        term_core::{Size, TermCore},
        term_link::TermShared,
    },
    ui::terminal::colors::Palette,
};

fn core(rows: u16, cols: u16) -> TermCore {
    TermCore::new(Size { rows, cols }, &Palette::current())
}

/// What a client keeps: enough to check a frame chain against the core.
#[derive(Default)]
struct Model {
    rev: u64,
    size: (u16, u16),
    lines: Vec<Line>,
    history: BTreeMap<u64, Line>,
    epoch: u64,
    gaps: Vec<wire::Gap>,
    palette: BTreeMap<u16, [u8; 3]>,
    cursor: wire::Cursor,
    exit: Option<wire::ExitStatus>,
}

impl Model {
    fn apply(&mut self, parts: &[TermFrame]) {
        let first = &parts[0];
        assert_eq!(first.parts as usize, parts.len());
        match first.base {
            None => *self = Model::default(),
            Some(base) => assert_eq!(base, self.rev, "frames chain"),
        }
        let meta = first.meta.clone().expect("part 0 has the metadata");
        if meta.history_epoch != self.epoch {
            self.history.clear();
            self.epoch = meta.history_epoch;
        }
        if (meta.rows, meta.cols) != self.size {
            self.size = (meta.rows, meta.cols);
            self.lines = vec![Line::blank(meta.cols); meta.rows as usize];
        }
        for change in &meta.palette {
            match change.rgb {
                Some(rgb) => self.palette.insert(change.index, rgb),
                None => self.palette.remove(&change.index),
            };
        }
        self.gaps.extend(meta.gap);
        self.cursor = meta.cursor;
        self.exit = meta.exit.or(self.exit);
        for (i, part) in parts.iter().enumerate() {
            assert_eq!(part.part as usize, i);
            for row in &part.rows {
                let line = Line::from_wire(row, &part.styles, &part.links).unwrap();
                self.lines[usize::try_from(row.line).unwrap()] = line;
            }
            for row in &part.history {
                let line = Line::from_wire(row, &part.styles, &part.links).unwrap();
                self.history.insert(row.line, line);
            }
        }
        self.rev = first.rev;
    }

    fn matches(&self, screen: &Screen) {
        assert_eq!(self.size, (screen.size.rows, screen.size.cols));
        let lines: Vec<&Line> = screen.lines.iter().map(|l| &**l).collect();
        assert_eq!(self.lines.iter().collect::<Vec<_>>(), lines);
        assert_eq!(self.cursor, screen.cursor);
        for (n, line) in &screen.history {
            assert_eq!(self.history.get(n), Some(&**line), "history row {n}");
        }
        let palette: BTreeMap<u16, [u8; 3]> = screen
            .palette
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.map(|c| (u16::try_from(i).unwrap(), c)))
            .collect();
        assert_eq!(self.palette, palette);
    }
}

fn parse(json: &str) -> TermFrame {
    match serde_json::from_str::<ServerMessage>(json).unwrap() {
        ServerMessage::Event(proto::Event::TerminalFrame(part)) => {
            part.decode().expect("a part A takes (within the wire limit)")
        }
        other => panic!("not a frame: {other:?}"),
    }
}

/// Every part of `job`, checked against the budget.
fn parts(mut job: FrameJob) -> Vec<TermFrame> {
    let mut out = Vec::new();
    while let Some((json, last)) = job.next_part() {
        let part = parse(&json);
        let inner = serde_json::to_string(&part).unwrap().len();
        assert!(inner <= wire::MAX_PART, "a part of {inner} bytes");
        out.push(part);
        if last {
            break;
        }
    }
    assert!(job.next_part().is_none());
    out
}

#[test]
fn a_frame_chain_rebuilds_the_cores_screen_and_history() {
    let mut core = core(6, 30);
    core.feed(b"\x1b]4;1;rgb:10/20/30\x07\x1b[31mred\x1b[0m plain\r\n", true);
    let mut model = Model::default();
    let first = core.publish();
    model.apply(&parts(FrameJob::new(7, 1, None, first.clone(), None)));
    model.matches(&first);
    let mut last = first;
    let mut rev = 1;
    for step in 0..40 {
        core.feed(format!("line {step} \x1b[1;3{}mbold\x1b[0m\r\n", step % 8).as_bytes(), true);
        if step == 20 {
            core.feed(b"\x1b]4;1;rgb:ff/00/00\x07\x1b]104;1\x07\x1b[3J", true);
        }
        if step % 3 != 0 {
            continue;
        }
        let next = core.publish();
        rev += 1;
        let job =
            FrameJob::new(7, rev, Some(Sent { rev: rev - 1, screen: &last }), next.clone(), None);
        model.apply(&parts(job));
        model.matches(&next);
        last = next;
    }
    assert!(model.epoch >= 1, "the clear arrived");
    // Rows skipped between frames (more than a screen) are a gap, exactly.
    let mut core2 = self::core(4, 20);
    let a = core2.publish();
    let mut m = Model::default();
    m.apply(&parts(FrameJob::new(1, 1, None, a.clone(), None)));
    core2.feed(&b"x\r\n".repeat(100), true);
    let b = core2.publish();
    m.apply(&parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &a }), b.clone(), None)));
    m.matches(&b);
    assert_eq!(m.gaps, [wire::Gap { from: 0, to: b.history_end - 4 }]);
    assert_eq!(m.history.len(), 4);
}

#[test]
fn a_dense_screen_splits_into_parts_within_the_budget() {
    let mut core = core(200, 500);
    let mut bytes = Vec::new();
    for row in 0..200 {
        for col in 0..500 {
            let c = (row * 500 + col) % 216 + 16;
            bytes.extend_from_slice(
                format!(
                    "\x1b[38;5;{c};48;2;{};{};{}m{}",
                    row,
                    col % 256,
                    c,
                    char::from(b'a' + u8::try_from(col % 26).unwrap())
                )
                .as_bytes(),
            );
        }
    }
    core.feed(&bytes, true);
    let screen = core.publish();
    let frames = parts(FrameJob::new(u64::MAX, u64::MAX - 1, None, screen.clone(), None));
    assert!(frames.len() > 10, "{} parts", frames.len());
    assert!(frames.len() * wire::MAX_PART > MAX_STAGED, "a frame bigger than the staging bound");
    let mut model = Model::default();
    model.apply(&frames);
    model.matches(&screen);
}

#[test]
fn an_unchanged_screen_sends_only_the_metadata_and_a_palette_change_makes_a_frame() {
    let mut core = core(4, 10);
    core.feed(b"hi", true);
    let a = core.publish();
    let b = core.publish();
    let frame = parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &a }), b, None));
    assert_eq!(frame.len(), 1);
    assert!(frame[0].rows.is_empty() && frame[0].history.is_empty());
    core.feed(b"\x1b]11;rgb:01/02/03\x07", true);
    let c = core.publish();
    let frame = parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &a }), c, None));
    let meta = frame[0].meta.as_ref().unwrap();
    assert_eq!(meta.palette, [wire::PaletteChange { index: 257, rgb: Some([1, 2, 3]) }]);
    assert!(frame[0].rows.is_empty());
}

/// A source with one attached terminal whose screens the test publishes.
fn source() -> (Arc<TermSource>, mpsc::Receiver<Out>, Arc<TermShared>, TermCore) {
    let (tx, rx) = mpsc::sync_channel(64);
    let source = TermSource::new(tx);
    let shared = Arc::new(TermShared::new().unwrap());
    let sub = Subscription::new(shared.clone(), source.waker());
    source.attach(5, sub);
    (source, rx, shared, core(4, 20))
}

fn take_frame(source: &TermSource, now: Instant) -> Option<Vec<TermFrame>> {
    let mut parts = Vec::new();
    loop {
        match source.next_part(now) {
            Pull::Part(json, _) => {
                let frame = parse(&json);
                let done = frame.part + 1 == frame.parts;
                parts.push(frame);
                if done {
                    return Some(parts);
                }
            }
            _ => return (!parts.is_empty()).then_some(parts),
        }
    }
}

#[test]
fn frames_are_paced_with_one_trailing_frame_and_wait_for_acks() {
    let (source, rx, shared, mut core) = source();
    assert!(matches!(source.next_part(Instant::now()), Pull::Idle), "nothing published");
    core.feed(b"one", true);
    shared.published(core.publish());
    assert!(matches!(rx.try_recv(), Ok(Out::Wake)), "the writer is woken");
    let t0 = Instant::now();
    let first = take_frame(&source, t0).unwrap();
    assert_eq!(first[0].base, None);
    // Within the interval: held back, one trailing frame at its end.
    core.feed(b" two", true);
    shared.published(core.publish());
    core.feed(b" three", true);
    shared.published(core.publish());
    match source.next_part(t0 + Duration::from_millis(5)) {
        Pull::Until(at) => assert_eq!(at, t0 + FRAME_EVERY),
        _ => panic!("paced"),
    }
    let t1 = t0 + FRAME_EVERY;
    let second = take_frame(&source, t1).unwrap();
    assert_eq!(second[0].base, Some(1));
    assert!(second[0].rows[0].text.starts_with("one two three"), "conflated to the newest");
    // Two unacknowledged: no third until an ack.
    core.feed(b" four", true);
    shared.published(core.publish());
    let t2 = t1 + FRAME_EVERY * 2;
    assert!(take_frame(&source, t2).is_none());
    // Acks for frames not sent, or not newer, are ignored.
    source.ack(5, 9);
    assert!(take_frame(&source, t2).is_none());
    source.ack(5, 1);
    let third = take_frame(&source, t2).unwrap();
    assert_eq!(third[0].base, Some(2));
    source.ack(5, 1);
    core.feed(b" five", true);
    shared.published(core.publish());
    assert!(take_frame(&source, t2 + FRAME_EVERY).is_none(), "the stale ack didn't count");
    drop(rx);
}

#[test]
fn exit_is_sent_once_and_stays_set() {
    // Exited with nothing new to show: a frame says so.
    let (source, _rx, shared, mut core) = source();
    shared.published(core.publish());
    let t = Instant::now();
    take_frame(&source, t).unwrap();
    source.ack(5, 1);
    source.exited(5, wire::ExitStatus::Exited { code: 3 });
    let exit = take_frame(&source, t + FRAME_EVERY).unwrap();
    assert_eq!(exit[0].meta.as_ref().unwrap().exit, Some(wire::ExitStatus::Exited { code: 3 }));
    // Late output from a descendant still comes, still saying it exited.
    source.ack(5, 2);
    core.feed(b"late", true);
    shared.published(core.publish());
    let late = take_frame(&source, t + FRAME_EVERY * 2).unwrap();
    assert_eq!(late[0].meta.as_ref().unwrap().exit, Some(wire::ExitStatus::Exited { code: 3 }));
    assert!(late[0].rows[0].text.starts_with("late"));
    assert!(take_frame(&source, t + FRAME_EVERY * 3).is_none(), "only once for the exit itself");
}

#[test]
fn exit_during_a_multipart_baseline_comes_after_it() {
    let (tx, _rx) = mpsc::sync_channel(64);
    let source = TermSource::new(tx);
    let shared = Arc::new(TermShared::new().unwrap());
    source.attach(1, Subscription::new(shared.clone(), source.waker()));
    let mut core = core(200, 500);
    let mut bytes = Vec::new();
    for i in 0..100_000 {
        bytes.extend_from_slice(format!("\x1b[38;5;{}m#", i % 256).as_bytes());
    }
    core.feed(&bytes, true);
    shared.published(core.publish());
    let t = Instant::now();
    let Pull::Part(first, true) = source.next_part(t) else { panic!() };
    assert!(parse(&first).parts > 1);
    source.exited(1, wire::ExitStatus::Ended);
    // The baseline goes on, whole, without the exit...
    let mut parts = vec![parse(&first)];
    while let Pull::Part(json, false) = source.next_part(t) {
        parts.push(parse(&json));
    }
    assert_eq!(u32::try_from(parts.len()).unwrap(), parts[0].parts);
    assert_eq!(parts[0].meta.as_ref().unwrap().exit, None);
    // ...then a frame with it.
    let exit = take_frame(&source, t + FRAME_EVERY).unwrap();
    assert_eq!(exit[0].base, Some(1));
    assert_eq!(exit[0].meta.as_ref().unwrap().exit, Some(wire::ExitStatus::Ended));
}

#[test]
fn handles_take_turns_one_part_each() {
    let (tx, _rx) = mpsc::sync_channel(64);
    let source = TermSource::new(tx);
    // Kept alive: their screens are the streams'.
    let mut kept = Vec::new();
    for handle in [1, 2] {
        let shared = Arc::new(TermShared::new().unwrap());
        source.attach(handle, Subscription::new(shared.clone(), source.waker()));
        let mut core = core(200, 500);
        core.feed(&b"\x1b[38;5;9m#\x1b[38;5;10m#".repeat(50_000), true);
        shared.published(core.publish());
        kept.push((shared, core));
    }
    let t = Instant::now();
    let mut order = Vec::new();
    for _ in 0..6 {
        let Pull::Part(json, _) = source.next_part(t) else { break };
        order.push(parse(&json).handle);
    }
    assert_eq!(kept.len(), 2);
    assert_eq!(order, [1, 2, 1, 2, 1, 2]);
}

#[test]
fn the_clients_model_after_a_frame_chain_equals_the_cores_screen() {
    use hal_remote_client::terminals::{HistoryEntry, ScreenModel};
    let mut core = core(5, 30);
    let mut model = ScreenModel::default();
    let mut last: Option<Arc<Screen>> = None;
    for step in 0..60 {
        core.feed(
            format!("\x1b[3{}mstep {step}\x1b[0m e\u{301} 漢\r\n", step % 8).as_bytes(),
            true,
        );
        if step == 30 {
            core.feed(b"\x1b[?1049hfull screen\x1b[H", true);
        }
        if step == 40 {
            core.feed(b"\x1b[?1049l", true);
        }
        if step % 4 != 0 {
            continue;
        }
        let next = core.publish();
        let rev = model.rev + 1;
        let base = last.as_deref().map(|screen| Sent { rev: model.rev, screen });
        let job = FrameJob::new(1, rev, base, next.clone(), None);
        model.apply(&parts(job)).unwrap();
        let lines: Vec<&Line> = next.lines.iter().map(|l| &**l).collect();
        assert_eq!(model.lines.iter().collect::<Vec<_>>(), lines);
        assert_eq!(model.cursor, next.cursor);
        assert_eq!(model.modes, next.modes);
        for (n, line) in &next.history {
            assert!(model.history.iter().any(|e| *e == HistoryEntry::Row(*n, (**line).clone())));
        }
        last = Some(next);
    }
}

/// What B sends, A takes: frames of big screens, every cell its own
/// truecolour (and a screenful of history), through A's assembler and
/// model, part by part as they come off the wire. No part is refused, and
/// the model is the core's screen.
#[test]
fn what_the_host_sends_the_client_takes() {
    use hal_remote_client::terminals::{Assembler, ScreenModel};
    // A maximised 5K pane, ASCII art in truecolour, a gradient test at the
    // protocol's largest size, and links on every row.
    type Cell<'a> = &'a dyn Fn(usize, usize) -> String;
    let cases: [(u16, u16, Cell<'_>); 3] = [
        (96, 355, &|row, col| {
            format!("\x1b[38;2;{};{};{}m#", row % 256, col % 256, (row * col) % 256)
        }),
        (200, 500, &|row, col| {
            format!(
                "\x1b[38;2;{};{};{};48;2;{};{};{}m{}",
                row % 256,
                col % 256,
                (row + col) % 256,
                col % 256,
                row % 256,
                (row * 7 + col) % 256,
                char::from(b'a' + u8::try_from(col % 26).unwrap())
            )
        }),
        (50, 180, &|row, col| {
            format!("\x1b]8;;https://example.com/{row}/{col}/{}\x07x", "p".repeat(200))
        }),
    ];
    for (rows, cols, cell) in cases {
        let mut core = core(rows, cols);
        // Two screenfuls: the first scrolls into history.
        let mut bytes = Vec::new();
        for row in 0..usize::from(rows) * 2 {
            for col in 0..usize::from(cols) {
                bytes.extend_from_slice(cell(row, col).as_bytes());
            }
            if row + 1 < usize::from(rows) * 2 {
                bytes.extend_from_slice(b"\x1b[0m\r\n");
            }
        }
        core.feed(&bytes, true);
        let screen = core.publish();
        let mut job = FrameJob::new(3, 1, None, screen.clone(), None);
        let mut assembler = Assembler::default();
        let mut whole = None;
        let mut wire_bytes = 0;
        while let Some((json, last)) = job.next_part() {
            wire_bytes += json.len();
            whole = assembler.part(parse(&json)).expect("A takes every part");
            if last {
                break;
            }
        }
        assert!(wire_bytes <= wire::MAX_FRAME_BYTES, "{wire_bytes}");
        let parts = whole.expect("a whole frame");
        let mut model = ScreenModel::default();
        model.apply(&parts).expect("A applies it");
        for (i, line) in screen.lines.iter().enumerate() {
            assert_eq!(&model.lines[i], &**line, "row {i} of {rows}x{cols}");
        }
        // All of its history, or (past the frame limit) a gap for it.
        let gap = parts[0].meta.as_ref().and_then(|m| m.gap);
        match gap {
            None => assert_eq!(model.history.len(), screen.history.len()),
            Some(gap) => assert_eq!(gap.to, screen.history_end, "{rows}x{cols}"),
        }
    }
}

/// A frame too big for the limit keeps under it: its history goes first,
/// then its rows' styles.
#[test]
fn a_frame_too_big_for_the_limit_drops_history_then_styles() {
    // Every cell its own style, with long distinct links: far past the
    // limit as it is.
    let mut core = core(200, 500);
    let mut bytes = Vec::new();
    for row in 0..400usize {
        for col in 0..500usize {
            bytes.extend_from_slice(
                format!(
                    "\x1b]8;;https://example.com/{row}/{col}/{}\x07\x1b[38;2;{};{};{}mx",
                    "p".repeat(1500),
                    row % 256,
                    col % 256,
                    (row ^ col) % 256
                )
                .as_bytes(),
            );
        }
        if row < 399 {
            bytes.extend_from_slice(b"\r\n");
        }
    }
    core.feed(&bytes, true);
    let screen = core.publish();
    assert!(!screen.history.is_empty());
    let frames = parts(FrameJob::new(3, 1, None, screen.clone(), None));
    let wire_bytes: usize =
        frames.iter().map(|f| serde_json::to_string(f).map_or(0, |j| j.len())).sum();
    assert!(wire_bytes <= wire::MAX_FRAME_BYTES, "{wire_bytes}");
    assert!(frames.iter().all(|f| f.history.is_empty()), "history went first");
    let gap = frames[0].meta.as_ref().and_then(|m| m.gap).expect("sent as a gap");
    assert_eq!(gap.to, screen.history_end);
    let mut model = hal_remote_client::terminals::ScreenModel::default();
    model.apply(&frames).expect("A applies it");
    assert_eq!(model.line_text(0), screen.lines[0].text.trim_end().to_owned().into());
}

/// Concealed cells (SGR 8) stay hidden when a row goes without its
/// styles (a frame past its limit, or a row too dense alone): their text is
/// blank and their combining marks gone, one character per column still.
#[test]
fn degraded_rows_keep_concealed_cells_hidden() {
    let mut core = core(2, 40);
    let mut bytes = Vec::new();
    for col in 0..40usize {
        if col % 3 == 0 {
            bytes.extend_from_slice("\x1b[8mS\u{301}\x1b[28m".as_bytes());
        } else {
            bytes.extend_from_slice(format!("\x1b[38;5;{}mx", col + 16).as_bytes());
        }
    }
    core.feed(&bytes, true);
    let screen = core.publish();
    let row = &screen.lines[0];
    assert!(row.text.contains('S') && !row.extras.is_empty(), "concealed, not gone");
    // Without styles (a frame past its limit, or the last fallback).
    let mut tables = wire::Tables::default();
    let wired = super::fitting(row, 0, &mut tables, true);
    let line = Line::from_wire(&wired, &tables.styles, &tables.links).unwrap();
    assert!(line.styles.is_empty());
    assert_eq!(line.text.chars().count(), 40);
    assert!(!line.text.contains('S'), "{}", line.text);
    assert!(line.extras.is_empty());
    assert_eq!(line.text.chars().nth(1), Some('x'), "the rest stays");
    // With them: the cells say they're concealed.
    let mut tables = wire::Tables::default();
    let wired = super::fitting(row, 0, &mut tables, false);
    let line = Line::from_wire(&wired, &tables.styles, &tables.links).unwrap();
    assert!(line.style_at(0).flags & wire::flags::HIDDEN != 0);
}

/// A terminal dragged taller: the rows that came back onto the screen
/// leave A's history, and the rest of what A held stays.
#[test]
fn a_taller_terminal_keeps_as_earlier_history() {
    use hal_remote_client::terminals::{HistoryEntry, ScreenModel};
    let mut core = core(10, 20);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        std::fmt::Write::write_fmt(&mut s, format_args!("line {i}\r\n")).unwrap();
        s
    });
    core.feed(lines.as_bytes(), true);
    let first = core.publish();
    let mut model = ScreenModel::default();
    model.apply(&parts(FrameJob::new(1, 1, None, first.clone(), None))).unwrap();
    let held_before = model.history_rows();
    assert!(held_before > 0);
    // Five rows taller: the five newest of the screenful A holds go back.
    core.resize(Size { rows: 15, cols: 20 });
    let taller = core.publish();
    let frame =
        parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &first }), taller.clone(), None));
    let from = first.history_end - 5;
    assert_eq!(frame[0].meta.as_ref().unwrap().history_retract, Some(from));
    model.apply(&frame).unwrap();
    assert_eq!(model.history_epoch, first.history_epoch, "no new epoch");
    let numbers: Vec<u64> = model
        .history
        .iter()
        .filter_map(|e| if let HistoryEntry::Row(n, _) = e { Some(*n) } else { None })
        .collect();
    assert!(!numbers.is_empty() && numbers.iter().all(|n| *n < from), "{numbers:?}");
    assert_eq!(numbers.len(), held_before - 5);
    for (i, line) in taller.lines.iter().enumerate() {
        assert_eq!(&model.lines[i], &**line);
    }
    // Rows scrolling off again get new numbers, and A takes them.
    core.feed(b"more\r\n".repeat(40).as_slice(), true);
    let later = core.publish();
    model
        .apply(&parts(FrameJob::new(1, 3, Some(Sent { rev: 2, screen: &taller }), later, None)))
        .unwrap();
}

/// Rows sent without styles (a frame past its limit) go again, styled,
/// once a frame fits: what A has is what the next frame diffs.
#[test]
fn rows_sent_without_styles_go_again_with_them() {
    use std::sync::mpsc;

    use crate::processes::term_link::{Subscription, TermShared};
    let (tx, _rx) = mpsc::sync_channel(1 << 16);
    let source = TermSource::new(tx);
    let shared = Arc::new(TermShared::new().unwrap());
    source.attach(1, Subscription::new(shared.clone(), source.waker()));
    let frame = |source: &TermSource| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(parts) = take_frame(source, Instant::now()) {
                return parts;
            }
            assert!(Instant::now() < deadline, "no frame");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut core = core(4, 20);
    core.feed(b"\x1b[31mred\x1b[0m\r\n\x1b[32mgreen\x1b[0m", true);
    let styled = core.publish();
    // Past the limit (made small here): without styles.
    super::TEST_FRAME_LIMIT.set(Some(1));
    shared.published(styled);
    let first = frame(&source);
    assert!(first.iter().all(|p| p.styles.is_empty()));
    let mut model = hal_remote_client::terminals::ScreenModel::default();
    model.apply(&first).unwrap();
    source.ack(1, 1);
    // Nothing changed on B: still nothing goes until it does.
    super::TEST_FRAME_LIMIT.set(None);
    std::thread::sleep(FRAME_EVERY);
    assert!(take_frame(&source, Instant::now()).is_none(), "no frame for an unchanged screen");
    // A change elsewhere: the plain rows go again, styled.
    core.feed(b"\r\n\r\nmore", true);
    shared.published(core.publish());
    let second = frame(&source);
    model.apply(&second).unwrap();
    let fg = |row: usize| model.lines[row].style_at(0).fg;
    let plain = wire::TermColor::Named(wire::TermColor::FOREGROUND);
    assert_ne!(fg(0), plain, "red again");
    assert_ne!(fg(1), plain, "green again");
}

/// A follower of a terminal through `steps`: each `Some(size)` resizes
/// (rows), `None` publishes and sends a frame, `Text` feeds output. After
/// each frame no row is both in A's history and on its screen, and B's
/// screen agrees.
enum Step {
    Rows(u16),
    Feed(&'static str),
    /// `n` numbered lines of output.
    Lines(u32),
    Frame,
}

/// [`follow_with`], with no rows dropped: A's history has no gap but the
/// one before its first frame.
fn follow(steps: &[Step]) {
    follow_with(steps, false);
}

/// Follows `steps`; `drops`: rows may scroll by unseen (more than a
/// screenful between frames), so gaps may come.
fn follow_with(steps: &[Step], drops: bool) {
    use std::collections::HashSet;

    use hal_remote_client::terminals::{HistoryEntry, ScreenModel};
    let mut core = core(10, 20);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        std::fmt::Write::write_fmt(&mut s, format_args!("line {i}\r\n")).unwrap();
        s
    });
    core.feed(lines.as_bytes(), true);
    let mut sent = core.publish();
    let mut model = ScreenModel::default();
    model.apply(&parts(FrameJob::new(1, 1, None, sent.clone(), None))).unwrap();
    let mut rev = 1;
    // Numbers retracted (rows that went back onto the screen): history
    // may skip them.
    let mut retracted: Vec<std::ops::Range<u64>> = Vec::new();
    let texts = |rows: &mut dyn Iterator<Item = String>| -> HashSet<String> {
        rows.map(|t| t.trim_end().to_owned()).filter(|t| !t.is_empty()).collect()
    };
    for (i, step) in steps.iter().enumerate() {
        match step {
            Step::Rows(rows) => {
                core.resize(crate::processes::term_core::Size { rows: *rows, cols: 20 });
            }
            Step::Feed(text) => {
                core.feed(text.as_bytes(), true);
            }
            Step::Lines(n) => {
                let lines: String = (0..*n).fold(String::new(), |mut s, i| {
                    std::fmt::Write::write_fmt(&mut s, format_args!("more {i}\r\n")).unwrap();
                    s
                });
                core.feed(lines.as_bytes(), true);
            }
            Step::Frame => {
                let screen = core.publish();
                rev += 1;
                let frame = parts(FrameJob::new(
                    1,
                    rev,
                    Some(Sent { rev: rev - 1, screen: &sent }),
                    screen.clone(),
                    None,
                ));
                if frame[0].meta.as_ref().is_some_and(|m| m.history_retract.is_some())
                    && let Some(r) = screen.retract_since(&sent)
                {
                    retracted.push(r.from..r.end);
                }
                model.apply(&frame).unwrap();
                sent = screen;
                let on_screen = texts(&mut model.lines.iter().map(|l| l.text.clone()));
                let held = texts(&mut model.history.iter().filter_map(|e| match e {
                    HistoryEntry::Row(_, line) => Some(line.text.clone()),
                    HistoryEntry::Gap(_) => None,
                }));
                let both: Vec<_> = on_screen.intersection(&held).collect();
                assert!(both.is_empty(), "step {i}: on A's screen and in its history: {both:?}");
                let b_held = texts(&mut sent.history.iter().map(|(_, l)| l.text.clone()));
                let b_screen = texts(&mut sent.lines.iter().map(|l| l.text.clone()));
                let both: Vec<_> = b_screen.intersection(&b_held).collect();
                assert!(both.is_empty(), "step {i}: on B's screen and in its history: {both:?}");
                for (r, line) in sent.lines.iter().enumerate() {
                    assert_eq!(&model.lines[r], &**line, "step {i} row {r}");
                }
                // Nothing went missing unsaid: A's history runs on, number
                // after number, unless a gap says rows weren't shown; and
                // without drops, no gap but the one before the first frame.
                let skipped = |from: u64, to: u64| {
                    (from..to).all(|n| retracted.iter().any(|r| r.contains(&n)))
                };
                let mut next: Option<u64> = None;
                for (at, entry) in model.history.iter().enumerate() {
                    let (start, end) = match entry {
                        HistoryEntry::Row(n, _) => (*n, n + 1),
                        HistoryEntry::Gap(gap) => {
                            assert!(
                                drops || at == 0,
                                "step {i}: a gap {gap:?} with nothing dropped"
                            );
                            (gap.from, gap.to)
                        }
                    };
                    if let Some(expected) = next {
                        assert!(
                            start == expected || start > expected && skipped(expected, start),
                            "step {i}: rows {expected}..{start} missing unsaid"
                        );
                    }
                    next = Some(end);
                }
            }
        }
    }
}

#[test]
fn growing_twice_retracts_the_right_rows() {
    use Step::*;
    // With a frame after each grow, and with two grows between frames.
    follow(&[Rows(15), Frame, Rows(20), Frame]);
    follow(&[Rows(13), Rows(17), Rows(20), Frame]);
}

#[test]
fn growing_after_a_shrink_retracts_the_right_rows() {
    use Step::*;
    follow(&[Rows(15), Frame, Rows(8), Frame, Rows(14), Frame, Rows(19), Frame]);
}

#[test]
fn growing_after_a_scroll_retracts_the_right_rows() {
    use Step::*;
    follow(&[Rows(15), Frame, Feed("a\r\nb\r\nc\r\n"), Frame, Rows(25), Frame]);
    // A scroll then a grow before the next frame: no gap for rows that are
    // on screen.
    follow(&[Frame, Feed("a\r\nb\r\nc\r\n"), Rows(15), Frame]);
}

/// Output flooding after a grow, before the next frame: the rows that
/// scrolled by unseen after the grow are a gap, the ones that came back
/// aren't.
#[test]
fn a_flood_after_a_grow_sends_the_gap_it_made() {
    use Step::*;
    follow_with(&[Frame, Feed("a\r\nb\r\nc\r\n"), Rows(15), Lines(100), Frame], true);
}

#[test]
fn a_scroll_then_a_grow_sends_no_gap_for_rows_on_screen() {
    let mut core = core(10, 20);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        std::fmt::Write::write_fmt(&mut s, format_args!("line {i}\r\n")).unwrap();
        s
    });
    core.feed(lines.as_bytes(), true);
    let base = core.publish();
    core.feed(b"x\r\ny\r\nz\r\n", true);
    core.resize(crate::processes::term_core::Size { rows: 15, cols: 20 });
    let screen = core.publish();
    let frame = parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &base }), screen, None));
    let meta = frame[0].meta.as_ref().unwrap();
    assert!(meta.history_retract.is_some());
    assert_eq!(meta.gap, None);
}

/// A grow on the alternate screen: A gets no retraction, and its history
/// resets once, when the program leaves it.
#[test]
fn a_grow_on_the_alternate_screen_retracts_nothing() {
    let mut core = core(10, 20);
    let lines: String = (0..300).fold(String::new(), |mut s, i| {
        std::fmt::Write::write_fmt(&mut s, format_args!("line {i}\r\n")).unwrap();
        s
    });
    core.feed(lines.as_bytes(), true);
    let base = core.publish();
    core.feed(b"\x1b[?1049h", true);
    core.resize(crate::processes::term_core::Size { rows: 20, cols: 20 });
    let alt = core.publish();
    let frame = parts(FrameJob::new(1, 2, Some(Sent { rev: 1, screen: &base }), alt.clone(), None));
    assert_eq!(frame[0].meta.as_ref().unwrap().history_retract, None);
    assert_eq!(alt.history_epoch, base.history_epoch);
    core.feed(b"\x1b[?1049l", true);
    let back = core.publish();
    assert_eq!(back.history_epoch, base.history_epoch + 1, "reset once");
    let frame = parts(FrameJob::new(1, 3, Some(Sent { rev: 2, screen: &alt }), back, None));
    assert_eq!(frame[0].meta.as_ref().unwrap().history_retract, None);
}

/// Frames that keep going without styles send only the rows that changed
/// on B, not every row because A's lack the styles.
#[test]
fn frames_without_styles_send_only_what_changed() {
    use std::sync::mpsc;

    use crate::processes::term_link::{Subscription, TermShared};
    let (tx, _rx) = mpsc::sync_channel(1 << 16);
    let source = TermSource::new(tx);
    let shared = Arc::new(TermShared::new().unwrap());
    source.attach(1, Subscription::new(shared.clone(), source.waker()));
    let frame = |source: &TermSource| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(parts) = take_frame(source, Instant::now()) {
                return parts;
            }
            assert!(Instant::now() < deadline, "no frame");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut core = core(4, 20);
    core.feed(b"\x1b[31mred\x1b[0m\r\n\x1b[32mgreen\x1b[0m\r\nthird", true);
    super::TEST_FRAME_LIMIT.set(Some(1));
    shared.published(core.publish());
    let first = frame(&source);
    assert_eq!(first.iter().map(|p| p.rows.len()).sum::<usize>(), 4);
    source.ack(1, 1);
    std::thread::sleep(FRAME_EVERY);
    core.feed(b"!", true);
    shared.published(core.publish());
    let second = frame(&source);
    super::TEST_FRAME_LIMIT.set(None);
    assert!(second.iter().all(|p| p.styles.is_empty()));
    assert_eq!(second.iter().map(|p| p.rows.len()).sum::<usize>(), 1, "only the row typed in");
}
