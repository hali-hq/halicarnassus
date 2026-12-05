//! The terminal core: one authoritative emulator per PTY process, owned by
//! its reader thread (so `Send`, with no GPUI and no theme reads).
//!
//! It parses everything the process writes, in slices of at most [`SLICE`]
//! bytes. After each slice it collects the terminal's answers to queries
//! (which the reader writes back on the process's reply lane) and a
//! clipboard write (OSC 52), and moves scrolled-off rows into its own
//! [`HistoryStore`], where every row gets an absolute, monotonic number.
//!
//! When someone follows the terminal (a paired computer), the reader
//! [`publish`](TermCore::publish)es an immutable [`Screen`]: rows alacritty's
//! damage tracking says didn't change are shared (`Arc`) with the screen
//! before, so following it costs little more than what changed.
//!
//! **History, exactly.** Alacritty keeps at most [`ALACRITTY_HISTORY`] rows
//! of scrollback here. Whenever it holds [`MOVE_PAST`] or more (and
//! whenever a screen is published) the core moves them out and clears it.
//! A slice of plain output scrolls at most a row per byte, so the count
//! misses none; a scroll sequence (`CSI n S`) can scroll more, and when it
//! fills alacritty's history the rows before are lost uncounted: the core
//! starts a new history epoch then, as for a clear, rather than number
//! rows wrong. The store keeps the newest screenful of rows and counts the
//! rest.
//! A clear (`CSI 3 J`) can't be told by size alone once the core has emptied
//! alacritty's history, so the core also spots the sequence in the bytes and
//! feeds up to it separately: the history epoch goes up and the store
//! empties. The alternate screen has no history and never adds rows. A
//! resize moves the history out first, so rows already moved keep their
//! width and never reflow.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Row},
    index::{Column, Line as GridLine},
    term::{
        Config, TermDamage, TermMode,
        cell::{Cell, Flags},
        color::COUNT,
    },
    vte::ansi::{Color, CursorShape, Processor, Rgb},
};
use hal_remote_proto::term::{self as wire, Line, Style, TermColor};

use crate::ui::terminal::colors::{self, Palette};

/// The most bytes fed to the parser at once.
pub const SLICE: usize = 128;
/// Alacritty's scrollback in the core: room for the rows kept for a grow
/// ([`KEEP_FOR_GROW`]), [`MOVE_PAST`] rows and a slice's worth.
pub const ALACRITTY_HISTORY: usize = 512;
/// Rows moved out but kept in alacritty's scrollback too, so a taller
/// terminal pulls them back onto the screen as this computer's window does
/// (its cursor answers then match what the window shows): as many as a
/// grow can pull.
const KEEP_FOR_GROW: usize = wire::MAX_ROWS as usize;
/// At this many rows of alacritty scrollback, the core moves them out.
pub const MOVE_PAST: usize = 128;
/// Counted output never fills alacritty's history: reaching it means a
/// scroll sequence lost rows.
const _: () = assert!(KEEP_FOR_GROW + MOVE_PAST - 1 + SLICE < ALACRITTY_HISTORY);

/// Grid size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    /// At least one row and two columns, as alacritty needs.
    pub fn clamped(self) -> Size {
        Size { rows: self.rows.max(1), cols: self.cols.max(2) }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// Collects the emulator's events; drained after each slice. `Send`, unlike
/// the local view's listener.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<Event>>>);

impl EventListener for Sink {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

/// What feeding some output produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fed {
    /// Answers to the program's queries, for its reply lane.
    pub replies: Vec<u8>,
    /// A clipboard write (OSC 52) to deliver: the newest valid one. Its
    /// size is checked when it's delivered (only a paired computer's is
    /// capped, at [`wire::MAX_CLIPBOARD`]).
    pub clipboard: Option<String>,
    /// Something was fed: the screen may differ from the last published.
    pub changed: bool,
}

/// One published state of the terminal. Immutable: whoever holds it (a
/// connection building a frame) sees exactly this.
#[derive(Debug)]
pub struct Screen {
    pub size: Size,
    /// Goes up whenever the size changes.
    pub size_seq: u64,
    /// The screen's rows, top first.
    pub lines: Vec<Arc<Line>>,
    /// [`wire::mode`] bits.
    pub modes: u64,
    pub cursor: wire::Cursor,
    /// The program's palette changes (OSC 4/10/11/12), by alacritty's
    /// colour index.
    pub palette: Arc<[Option<[u8; 3]>]>,
    pub history_epoch: u64,
    /// The number of the first row of this epoch: none before it exists
    /// any more.
    pub history_start: u64,
    /// The number the next history row will get.
    pub history_end: u64,
    /// The newest history rows (at most a screenful), oldest first, by
    /// number.
    pub history: Vec<(u64, Arc<Line>)>,
    /// History rows that went back onto the screen (a taller terminal),
    /// the newest few. A frame from a screen with a lower
    /// [`Screen::retract_count`] retracts the lowest `from` after it.
    pub retracts: Vec<Retract>,
    pub retract_count: u64,
    pub uncertain: bool,
}

/// Rows that went back onto the screen at a grow: every row numbered
/// `from` on, when the next row to be numbered was `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retract {
    /// Counts retractions ([`Screen::retract_count`]).
    pub count: u64,
    pub from: u64,
    pub end: u64,
}

impl Screen {
    /// This screen with its rows made over by `row` (what a frame without
    /// styles left the other side with).
    pub fn unstyled(&self, row: fn(&Line) -> Line) -> Screen {
        Screen {
            lines: self.lines.iter().map(|l| Arc::new(row(l))).collect(),
            palette: self.palette.clone(),
            history: self.history.clone(),
            retracts: self.retracts.clone(),
            ..*self
        }
    }

    /// Where a frame from `base` (an earlier screen of this epoch) to this
    /// one retracts history from, if rows went back since: the lowest
    /// `from`, with the newest `end` (rows numbered from there on scrolled
    /// off after the last grow). Several grows merge into one: a grow, a
    /// flood and another grow all before one frame leave no gap marker for
    /// rows that scrolled by between the two grows and were dropped (rare;
    /// the history just runs on past them).
    pub fn retract_since(&self, base: &Screen) -> Option<Retract> {
        if self.retract_count == base.retract_count {
            return None;
        }
        let since: Vec<&Retract> =
            self.retracts.iter().filter(|r| r.count > base.retract_count).collect();
        let end = since.iter().map(|r| r.end).max()?;
        let oldest = self.retracts.first().map_or(self.retract_count, |r| r.count);
        let from = if base.retract_count + 1 < oldest {
            // More grows than are remembered ([`RETRACTS`]) since that
            // frame: everything from the epoch's start, which drops rows A
            // could have kept (rare: that many grows between two frames).
            self.history_start
        } else {
            since.iter().map(|r| r.from).min()?
        };
        Some(Retract { count: self.retract_count, from, end })
    }
}

/// How many retractions a screen remembers ([`Screen::retracts`]).
const RETRACTS: usize = 16;

/// One history row: kept as alacritty's until a screen needs it.
struct HistoryRow {
    number: u64,
    raw: Option<Row<Cell>>,
    line: Option<Arc<Line>>,
}

/// Rows that scrolled off the top, numbered.
pub struct HistoryStore {
    epoch: u64,
    /// The first number of this epoch.
    start: u64,
    /// The number the next row gets.
    end: u64,
    rows: VecDeque<HistoryRow>,
    /// How many rows it keeps (a screenful).
    keep: usize,
}

impl HistoryStore {
    fn new(keep: usize) -> Self {
        HistoryStore { epoch: 0, start: 0, end: 0, rows: VecDeque::new(), keep: keep.max(1) }
    }

    fn clear(&mut self) {
        self.epoch += 1;
        self.start = self.end;
        self.rows.clear();
    }

    fn set_keep(&mut self, keep: usize) {
        self.keep = keep.max(1);
        while self.rows.len() > self.keep {
            self.rows.pop_front();
        }
    }
}

/// Scans output for `CSI 3 J` (clear the scrollback), across slices.
#[derive(Default)]
struct ClearScan {
    state: ScanState,
    params: [u8; 4],
    len: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    Csi,
    /// A CSI that can't be `3 J` (too long, intermediates): skip to its end.
    CsiIgnore,
}

impl ClearScan {
    /// Where in `bytes` the first `CSI 3 J` ends (just past its `J`).
    fn find(&mut self, bytes: &[u8]) -> Option<usize> {
        for (i, &b) in bytes.iter().enumerate() {
            if self.step(b) {
                return Some(i + 1);
            }
        }
        None
    }

    #[expect(clippy::match_same_arms, reason = "the order of the arms is the state machine's")]
    fn step(&mut self, b: u8) -> bool {
        match (self.state, b) {
            (_, 0x1b) => self.state = ScanState::Escape,
            (_, 0x18 | 0x1a) => self.state = ScanState::Ground,
            (ScanState::Escape, b'[') => {
                self.state = ScanState::Csi;
                self.len = 0;
            }
            (ScanState::Escape, _) => self.state = ScanState::Ground,
            (ScanState::Csi, 0x30..=0x3f) => {
                if self.len < self.params.len() {
                    self.params[self.len] = b;
                    self.len += 1;
                } else {
                    self.state = ScanState::CsiIgnore;
                }
            }
            (ScanState::Csi, 0x20..=0x2f) => self.state = ScanState::CsiIgnore,
            (ScanState::Csi, 0x40..=0x7e) => {
                self.state = ScanState::Ground;
                return b == b'J' && self.params[..self.len] == *b"3";
            }
            (ScanState::CsiIgnore, 0x40..=0x7e) => self.state = ScanState::Ground,
            _ => {}
        }
        false
    }
}

pub struct TermCore {
    term: Term<Sink>,
    parser: Processor,
    sink: Sink,
    palette: Palette,
    history: HistoryStore,
    /// Alacritty's primary-screen scrollback, as of the last check: rows
    /// counted but not moved out yet.
    pending: usize,
    /// Rows in alacritty's scrollback moved out already (the oldest there,
    /// kept for a grow to pull back): never counted again.
    kept: usize,
    /// The numbers of the kept rows that have one in this epoch, in runs,
    /// oldest first; the newest of them are the newest rows kept (rows
    /// kept from before a new epoch have none, and are the oldest).
    runs: VecDeque<std::ops::Range<u64>>,
    /// Rows that went back onto the screen, the newest [`RETRACTS`]:
    /// `(count, from)`.
    retracts: VecDeque<Retract>,
    retract_count: u64,
    /// Resized while on the alternate screen: the primary screen's
    /// scrollback may have moved under it. Sorted out on the way back.
    alt_resized: bool,
    scan: ClearScan,
    size: Size,
    size_seq: u64,
    /// Cell size in pixels, for text-area size replies.
    cell_px: (u16, u16),
    /// The last published screen, whose unchanged rows the next shares.
    last: Option<Arc<Screen>>,
    /// Not sure the modes are the program's (after a restart in place, the
    /// rebuilt buffer and the saved one disagreed) until it switches buffer.
    uncertain: bool,
    /// Which buffer was active after the last slice, to see a switch.
    was_alt: bool,
}

impl TermCore {
    pub fn new(size: Size, palette: &Palette) -> Self {
        let size = size.clamped();
        let sink = Sink::default();
        let config = Config { scrolling_history: ALACRITTY_HISTORY, ..Config::default() };
        TermCore {
            term: Term::new(config, &size, sink.clone()),
            parser: Processor::new(),
            sink,
            palette: *palette,
            history: HistoryStore::new(size.rows as usize),
            pending: 0,
            kept: 0,
            runs: VecDeque::new(),
            retracts: VecDeque::new(),
            retract_count: 0,
            alt_resized: false,
            scan: ClearScan::default(),
            size,
            size_seq: 0,
            cell_px: (8, 16),
            last: None,
            uncertain: false,
            was_alt: false,
        }
    }

    /// Parse `bytes`. `live`: the process wrote them just now, so answer
    /// its queries and pass on its clipboard writes; replaying old output
    /// (after a restart in place) does neither.
    pub fn feed(&mut self, bytes: &[u8], live: bool) -> Fed {
        let mut fed = Fed { changed: !bytes.is_empty(), ..Fed::default() };
        for slice in bytes.chunks(SLICE) {
            let mut rest = slice;
            while !rest.is_empty() {
                let cleared = self.scan.find(rest);
                let (now, after) = rest.split_at(cleared.unwrap_or(rest.len()));
                self.parser.advance(&mut self.term, now);
                self.drain(live, &mut fed);
                let alt = self.alt();
                if alt != self.was_alt {
                    self.was_alt = alt;
                    // The program switched buffer: it knows which it's on.
                    self.uncertain = false;
                }
                self.check_history(cleared.is_some());
                rest = after;
            }
        }
        fed
    }

    fn drain(&mut self, live: bool, fed: &mut Fed) {
        let events = std::mem::take(&mut *self.sink.0.lock().unwrap_or_else(|e| e.into_inner()));
        if !live {
            return;
        }
        for event in events {
            match event {
                Event::PtyWrite(text) => fed.replies.extend_from_slice(text.as_bytes()),
                Event::ColorRequest(index, format) => {
                    let color = colors::table_with(&self.palette, index, self.term.colors());
                    fed.replies.extend_from_slice(format(colors::to_rgb(color)).as_bytes());
                }
                Event::TextAreaSizeRequest(format) => {
                    let size = WindowSize {
                        num_lines: self.size.rows,
                        num_cols: self.size.cols,
                        cell_width: self.cell_px.0,
                        cell_height: self.cell_px.1,
                    };
                    fed.replies.extend_from_slice(format(size).as_bytes());
                }
                // The newest wins.
                Event::ClipboardStore(_, text) => fed.clipboard = Some(text),
                // Reading the clipboard from a program is refused (it could
                // exfiltrate whatever the user copied).
                Event::ClipboardLoad(..)
                | Event::Title(_)
                | Event::ResetTitle
                | Event::MouseCursorDirty
                | Event::CursorBlinkingChange
                | Event::Wakeup
                | Event::Bell
                | Event::Exit
                | Event::ChildExit(_) => {}
            }
        }
    }

    fn alt(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Counts what scrolled into alacritty's history since the last check,
    /// and moves it out once there's enough. `cleared`: the slice just fed
    /// ended with `CSI 3 J`.
    fn check_history(&mut self, cleared: bool) {
        if self.alt() {
            // The alternate screen has no history; the primary's is as it
            // was.
            return;
        }
        let now = self.term.grid().history_size();
        if std::mem::take(&mut self.alt_resized) {
            // Back from the alternate screen after a resize, which may have
            // reflowed or pulled back the primary's rows: what's there is
            // taken as already counted, from a new epoch.
            self.new_epoch();
            self.kept = now;
            self.pending = 0;
            return;
        }
        if now < self.kept + self.pending || (cleared && now == 0) {
            // Cleared by the program (CSI 3 J, a reset): not by us. What's
            // left (nothing, usually) isn't counted again.
            self.new_epoch();
            self.kept = now;
        } else if now >= ALACRITTY_HISTORY {
            // Full: rows may have gone uncounted (a scroll sequence). The
            // numbers start over rather than be wrong.
            self.new_epoch();
        }
        self.pending = now - self.kept;
        // At most KEEP_FOR_GROW + MOVE_PAST - 1 + SLICE rows stay: short of
        // alacritty's bound, so reaching it means rows went uncounted.
        if self.pending >= MOVE_PAST {
            self.move_history_out();
        }
    }

    /// Moves alacritty's primary-screen history into the store, numbering
    /// every new row, and drops all but the newest [`KEEP_FOR_GROW`] there.
    fn move_history_out(&mut self) {
        if self.alt() || self.pending == 0 {
            return;
        }
        let total = self.term.grid().history_size();
        let count = total.saturating_sub(self.kept);
        let keep = count.min(self.history.keep);
        let grid = self.term.grid();
        for j in (count - keep)..count {
            let line = GridLine(-line32(count - j));
            self.history.rows.push_back(HistoryRow {
                number: self.history.end + j as u64,
                raw: Some(grid[line].clone()),
                line: None,
            });
        }
        let first = self.history.end;
        self.history.end += count as u64;
        if count > 0 {
            self.runs.push_back(first..self.history.end);
        }
        let keep = self.history.keep;
        while self.history.rows.len() > keep {
            self.history.rows.pop_front();
        }
        let grid = self.term.grid_mut();
        self.kept = total.min(KEEP_FOR_GROW);
        grid.update_history(self.kept);
        grid.update_history(ALACRITTY_HISTORY);
        // The oldest went: their numbers too.
        let kept = self.kept as u64;
        let mut numbered: u64 = self.runs.iter().map(|r| r.end.saturating_sub(r.start)).sum();
        while numbered > kept {
            let Some(oldest) = self.runs.front_mut() else { break };
            let drop = (numbered - kept).min(oldest.end - oldest.start);
            oldest.start += drop;
            numbered -= drop;
            if oldest.is_empty() {
                self.runs.pop_front();
            }
        }
        self.pending = 0;
    }

    /// The history starts over (a new epoch): no kept row has a number in
    /// it.
    fn new_epoch(&mut self) {
        self.history.clear();
        self.runs.clear();
    }

    /// `pulled` of the newest kept rows went back onto the screen: their
    /// numbers, the lowest of them if any had one.
    fn pull_back(&mut self, pulled: usize) -> Option<u64> {
        let mut left = pulled as u64;
        let mut lowest = None;
        while left > 0 {
            let Some(newest) = self.runs.back_mut() else { break };
            let take = left.min(newest.end - newest.start);
            newest.end -= take;
            left -= take;
            lowest = Some(newest.end);
            if newest.is_empty() {
                self.runs.pop_back();
            }
        }
        lowest
    }

    /// After a restart in place: the input modes the last build's core had
    /// (`bits`, [`wire::mode`]), applied through the parser over what the
    /// output buffer rebuilt, which may have lost them (the ring wrapped).
    /// The buffer is never switched: that would swap and clear the grid. If
    /// the saved buffer (`alt`) isn't the rebuilt one, the core is
    /// [uncertain](Self::uncertain) until the program next switches.
    pub fn restore_modes(&mut self, bits: u64, alt: bool) {
        use wire::mode as m;
        let mut seq = String::new();
        // Mouse modes off first: setting one doesn't clear the others.
        const MOUSE: [&str; 5] = ["?1000", "?1002", "?1003", "?1005", "?1006"];
        for code in MOUSE {
            write!(seq, "\x1b[{code}l").ok();
        }
        for (bit, code) in [
            (m::APP_CURSOR, "?1"),
            (m::BRACKETED_PASTE, "?2004"),
            (m::MOUSE_CLICK, "?1000"),
            (m::MOUSE_DRAG, "?1002"),
            (m::MOUSE_MOTION, "?1003"),
            (m::UTF8_MOUSE, "?1005"),
            (m::SGR_MOUSE, "?1006"),
            (m::ALTERNATE_SCROLL, "?1007"),
            (m::FOCUS_REPORTS, "?1004"),
            (m::SHOW_CURSOR, "?25"),
            (m::LINE_WRAP, "?7"),
            (m::LINE_FEED_NEW_LINE, "20"),
            (m::INSERT, "4"),
        ] {
            let set = if bits & bit != 0 { 'h' } else { 'l' };
            // The mouse modes are off already.
            if set == 'h' || !MOUSE.contains(&code) {
                write!(seq, "\x1b[{code}{set}").ok();
            }
        }
        seq.push_str(if bits & m::APP_KEYPAD != 0 { "\x1b=" } else { "\x1b>" });
        // Kitty keyboard flags aren't restored: the cores never take them
        // (`kitty_keyboard` is off), so there are none to bring back.
        self.feed(seq.as_bytes(), false);
        self.was_alt = self.alt();
        self.uncertain = self.was_alt != alt;
    }

    /// Resize the grid. History is moved out first, so it never reflows.
    /// Returns whether the size changed.
    pub fn resize(&mut self, size: Size) -> bool {
        let size = size.clamped();
        if size == self.size {
            return false;
        }
        self.move_history_out();
        if self.alt() {
            // The primary screen (and its scrollback) resizes behind the
            // alternate one, out of reach of the grid here.
            self.alt_resized = true;
        } else if size.cols != self.size.cols {
            // Rows already moved out never reflow.
            self.term.grid_mut().clear_history();
            self.kept = 0;
            self.runs.clear();
        }
        let before = self.term.grid().history_size();
        self.size = size;
        self.size_seq += 1;
        self.term.resize(size);
        let after = self.term.grid().history_size();
        if after < before && !self.alt() {
            // Taller: the newest rows came back from history onto the
            // screen, as in this computer's window. They leave the history
            // (a frame says so); numbers go on from where they were.
            let pulled = (before - after).min(self.kept);
            self.kept -= pulled;
            if let Some(from) = self.pull_back(pulled) {
                self.retract(from.max(self.history.start));
            }
        }
        self.history.set_keep(size.rows as usize);
        // Rows a smaller screen pushed off the top are history now.
        self.check_history(false);
        true
    }

    /// History rows numbered `from` on went back onto the screen.
    fn retract(&mut self, from: u64) {
        self.history.rows.retain(|row| row.number < from);
        self.retract_count += 1;
        self.retracts.push_back(Retract { count: self.retract_count, from, end: self.history.end });
        while self.retracts.len() > RETRACTS {
            self.retracts.pop_front();
        }
    }

    /// The cell size text-area size replies report (the active side's).
    pub fn set_cell_px(&mut self, width: u16, height: u16) {
        self.cell_px = (width.max(1), height.max(1));
    }

    /// The theme's colours changed.
    pub fn set_palette(&mut self, palette: &Palette) {
        self.palette = *palette;
    }

    /// The input-relevant modes, as [`wire::mode`] bits.
    pub fn modes(&self) -> u64 {
        modes_of(*self.term.mode())
    }

    /// Unsure which buffer the program is in (see [`Self::restore_modes`]).
    pub fn uncertain(&self) -> bool {
        self.uncertain
    }

    /// The build before was unsure of the screen too (its own restart
    /// rebuilt it): so is this one, until the program next switches.
    pub fn keep_uncertain(&mut self) {
        self.uncertain = true;
    }

    /// Forget the last published screen, so the next shares nothing (no
    /// one followed it in between, so damage wasn't tracked).
    pub fn forget_published(&mut self) {
        self.last = None;
    }

    /// The screen as it is now. Rows damage tracking calls unchanged (and
    /// changed rows equal to the last) are shared with the last published
    /// screen. Moves pending history out, so every row scrolled off by now
    /// is numbered.
    pub fn publish(&mut self) -> Arc<Screen> {
        self.move_history_out();
        let size = self.size;
        let rows = size.rows as usize;
        let damaged: Option<Vec<bool>> = match self.term.damage() {
            TermDamage::Full => None,
            TermDamage::Partial(lines) => {
                let mut damaged = vec![false; rows];
                for bounds in lines {
                    if let Some(d) = damaged.get_mut(bounds.line) {
                        *d = true;
                    }
                }
                Some(damaged)
            }
        };
        let last = self.last.take().filter(|last| last.size == size);
        let grid = self.term.grid();
        let lines = (0..rows)
            .map(|i| {
                if let (Some(last), Some(damaged)) = (&last, &damaged)
                    && !damaged[i]
                {
                    return last.lines[i].clone();
                }
                let line = line_of(&grid[GridLine(line32(i))], size.cols);
                match &last {
                    Some(last) if *last.lines[i] == line => last.lines[i].clone(),
                    _ => Arc::new(line),
                }
            })
            .collect();
        self.term.reset_damage();
        let cols = size.cols;
        let history = self
            .history
            .rows
            .iter_mut()
            .map(|row| {
                let line = match (&row.line, row.raw.take()) {
                    (Some(line), _) => line.clone(),
                    (None, raw) => {
                        let line = Arc::new(raw.map_or_else(
                            || Line::blank(cols),
                            |raw| {
                                let width = col16(raw.len());
                                line_of(&raw, width)
                            },
                        ));
                        row.line = Some(line.clone());
                        line
                    }
                };
                (row.number, line)
            })
            .collect();
        let palette: Arc<[Option<[u8; 3]>]> = match &last {
            Some(last) if same_palette(&last.palette, self.term.colors()) => last.palette.clone(),
            _ => (0..COUNT).map(|i| self.term.colors()[i].map(|c| [c.r, c.g, c.b])).collect(),
        };
        let screen = Arc::new(Screen {
            size,
            size_seq: self.size_seq,
            lines,
            modes: self.modes(),
            cursor: self.cursor(),
            palette,
            history_epoch: self.history.epoch,
            history_start: self.history.start,
            history_end: self.history.end,
            history,
            retracts: self.retracts.iter().copied().collect(),
            retract_count: self.retract_count,
            uncertain: self.uncertain,
        });
        self.last = Some(screen.clone());
        screen
    }

    fn cursor(&self) -> wire::Cursor {
        let point = self.term.grid().cursor.point;
        let style = self.term.cursor_style();
        let shape = match style.shape {
            CursorShape::Block | CursorShape::Hidden => wire::CursorShape::Block,
            CursorShape::Underline => wire::CursorShape::Underline,
            CursorShape::Beam => wire::CursorShape::Beam,
            CursorShape::HollowBlock => wire::CursorShape::HollowBlock,
        };
        wire::Cursor {
            row: u16::try_from(point.line.0.max(0)).unwrap_or(u16::MAX),
            col: col16(point.column.0),
            visible: self.term.mode().contains(TermMode::SHOW_CURSOR)
                && style.shape != CursorShape::Hidden,
            shape,
        }
    }

    #[cfg(test)]
    pub(crate) fn term(&self) -> &Term<impl EventListener> {
        &self.term
    }
}

fn same_palette(last: &[Option<[u8; 3]>], now: &alacritty_terminal::term::color::Colors) -> bool {
    (0..COUNT).all(|i| last.get(i).copied().flatten() == now[i].map(|c| [c.r, c.g, c.b]))
}

/// A column (at most a row's width, a `u16`) as the wire's `u16`.
fn col16(col: usize) -> u16 {
    u16::try_from(col).unwrap_or(u16::MAX)
}

/// A row count (at most a screen's, or the history's 256) as alacritty's
/// `i32` line.
fn line32(rows: usize) -> i32 {
    i32::try_from(rows).unwrap_or(i32::MAX)
}

/// Alacritty's modes as [`wire::mode`] bits.
pub fn modes_of(mode: TermMode) -> u64 {
    use wire::mode as m;
    const MAP: [(TermMode, u64); 21] = [
        (TermMode::APP_CURSOR, m::APP_CURSOR),
        (TermMode::APP_KEYPAD, m::APP_KEYPAD),
        (TermMode::BRACKETED_PASTE, m::BRACKETED_PASTE),
        (TermMode::MOUSE_REPORT_CLICK, m::MOUSE_CLICK),
        (TermMode::MOUSE_DRAG, m::MOUSE_DRAG),
        (TermMode::MOUSE_MOTION, m::MOUSE_MOTION),
        (TermMode::SGR_MOUSE, m::SGR_MOUSE),
        (TermMode::UTF8_MOUSE, m::UTF8_MOUSE),
        (TermMode::ALTERNATE_SCROLL, m::ALTERNATE_SCROLL),
        (TermMode::ALT_SCREEN, m::ALT_SCREEN),
        (TermMode::FOCUS_IN_OUT, m::FOCUS_REPORTS),
        (TermMode::LINE_FEED_NEW_LINE, m::LINE_FEED_NEW_LINE),
        (TermMode::SHOW_CURSOR, m::SHOW_CURSOR),
        (TermMode::DISAMBIGUATE_ESC_CODES, m::KITTY_DISAMBIGUATE),
        (TermMode::REPORT_EVENT_TYPES, m::KITTY_EVENT_TYPES),
        (TermMode::REPORT_ALTERNATE_KEYS, m::KITTY_ALTERNATE_KEYS),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, m::KITTY_ALL_AS_ESC),
        (TermMode::REPORT_ASSOCIATED_TEXT, m::KITTY_ASSOCIATED_TEXT),
        (TermMode::INSERT, m::INSERT),
        (TermMode::ORIGIN, m::ORIGIN),
        (TermMode::LINE_WRAP, m::LINE_WRAP),
    ];
    MAP.iter().filter(|(t, _)| mode.contains(*t)).fold(0, |bits, (_, b)| bits | b)
}

/// [`wire::mode`] bits as alacritty's modes (input encoding on the main
/// thread).
pub fn mode_from(bits: u64) -> TermMode {
    use wire::mode as m;
    let mut mode = TermMode::NONE;
    for (t, b) in [
        (TermMode::APP_CURSOR, m::APP_CURSOR),
        (TermMode::APP_KEYPAD, m::APP_KEYPAD),
        (TermMode::BRACKETED_PASTE, m::BRACKETED_PASTE),
        (TermMode::MOUSE_REPORT_CLICK, m::MOUSE_CLICK),
        (TermMode::MOUSE_DRAG, m::MOUSE_DRAG),
        (TermMode::MOUSE_MOTION, m::MOUSE_MOTION),
        (TermMode::SGR_MOUSE, m::SGR_MOUSE),
        (TermMode::UTF8_MOUSE, m::UTF8_MOUSE),
        (TermMode::ALTERNATE_SCROLL, m::ALTERNATE_SCROLL),
        (TermMode::ALT_SCREEN, m::ALT_SCREEN),
        (TermMode::FOCUS_IN_OUT, m::FOCUS_REPORTS),
        (TermMode::LINE_FEED_NEW_LINE, m::LINE_FEED_NEW_LINE),
        (TermMode::SHOW_CURSOR, m::SHOW_CURSOR),
        (TermMode::DISAMBIGUATE_ESC_CODES, m::KITTY_DISAMBIGUATE),
        (TermMode::REPORT_EVENT_TYPES, m::KITTY_EVENT_TYPES),
        (TermMode::REPORT_ALTERNATE_KEYS, m::KITTY_ALTERNATE_KEYS),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, m::KITTY_ALL_AS_ESC),
        (TermMode::REPORT_ASSOCIATED_TEXT, m::KITTY_ASSOCIATED_TEXT),
        (TermMode::INSERT, m::INSERT),
        (TermMode::ORIGIN, m::ORIGIN),
        (TermMode::LINE_WRAP, m::LINE_WRAP),
    ] {
        if bits & b != 0 {
            mode.insert(t);
        }
    }
    mode
}

fn color_of(color: Color) -> TermColor {
    match color {
        Color::Named(named) => TermColor::Named(named as u16),
        Color::Indexed(index) => TermColor::Indexed(index),
        Color::Spec(Rgb { r, g, b }) => TermColor::Rgb([r, g, b]),
    }
}

fn flags_of(flags: Flags) -> u16 {
    use wire::flags as f;
    const MAP: [(Flags, u16); 14] = [
        (Flags::BOLD, f::BOLD),
        (Flags::DIM, f::DIM),
        (Flags::ITALIC, f::ITALIC),
        (Flags::UNDERLINE, f::UNDERLINE),
        (Flags::DOUBLE_UNDERLINE, f::DOUBLE_UNDERLINE),
        (Flags::UNDERCURL, f::UNDERCURL),
        (Flags::DOTTED_UNDERLINE, f::DOTTED_UNDERLINE),
        (Flags::DASHED_UNDERLINE, f::DASHED_UNDERLINE),
        (Flags::INVERSE, f::INVERSE),
        (Flags::HIDDEN, f::HIDDEN),
        (Flags::STRIKEOUT, f::STRIKEOUT),
        (Flags::WIDE_CHAR, f::WIDE),
        (Flags::WIDE_CHAR_SPACER, f::WIDE_SPACER),
        (Flags::LEADING_WIDE_CHAR_SPACER, f::LEADING_WIDE_SPACER),
    ];
    MAP.iter().filter(|(a, _)| flags.contains(*a)).fold(0, |bits, (_, b)| bits | b)
}

/// One alacritty row as a [`Line`] of exactly `cols` cells.
pub fn line_of(row: &Row<Cell>, cols: u16) -> Line {
    let mut line =
        Line { text: String::with_capacity(cols as usize), wrapped: false, ..Line::default() };
    let mut extras_bytes = 0;
    // What the row's links resolve to, each run counting its target.
    let mut link_bytes = 0;
    let mut link: Option<(u16, String)> = None;
    let width = (cols as usize).min(row.len());
    for col in 0..width {
        let cell = &row[Column(col)];
        let spacer =
            cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
        let c = if spacer || cell.c.is_control() { ' ' } else { cell.c };
        line.text.push(c);
        let style = Style {
            fg: color_of(cell.fg),
            bg: color_of(cell.bg),
            underline: cell.underline_color().map(color_of),
            flags: flags_of(cell.flags),
        };
        line.push_style(col16(col), style);
        if let Some(extra) = cell.zerowidth() {
            let text: String = extra.iter().take(wire::MAX_EXTRAS_PER_CELL).collect();
            if extras_bytes + text.len() <= wire::MAX_EXTRAS_PER_ROW {
                extras_bytes += text.len();
                line.extras.push((col16(col), text));
            }
        }
        // The open run counts too: it's pushed when the next one starts.
        let open = link.as_ref().map(|(_, target)| target.as_str());
        let uri = cell.hyperlink().map(|h| h.uri().to_owned()).filter(|u| {
            open == Some(u.as_str())
                || u.len() <= wire::MAX_LINK
                    && link_bytes + open.map_or(0, str::len) + u.len()
                        <= wire::MAX_LINK_BYTES_PER_ROW
        });
        match (&mut link, uri) {
            (Some((_, open)), Some(uri)) if *open == uri => {}
            (current, uri) => {
                if let Some((start, target)) = current.take() {
                    link_bytes += target.len();
                    line.links.push((start, col16(col), target));
                }
                *current = uri.map(|uri| (col16(col), uri));
            }
        }
    }
    if let Some((start, target)) = link {
        line.links.push((start, col16(width), target));
    }
    for _ in width..cols as usize {
        line.text.push(' ');
    }
    line.wrapped = width > 0 && row[Column(width - 1)].flags.contains(Flags::WRAPLINE);
    line
}

#[cfg(test)]
#[path = "term_core_tests.rs"]
mod tests;
