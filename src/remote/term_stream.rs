//! The writer's side of a connection's attached terminals: frames cut from
//! the terminal cores' published screens, sent part by part between the
//! connection's other messages.
//!
//! - **Frames** ([`FrameJob`]): a full frame (no base) or the rows that
//!   differ from the screen the last frame committed to, plus the history
//!   rows numbered since, a gap for those skipped, and the metadata. Planned
//!   whole when it starts (so part 0 can say how many parts there are) and
//!   encoded one part at a time as the writer gets to it. The screens it's
//!   cut from stay pinned until its last part is written.
//! - **Pacing** ([`TermSource::next_part`]): one frame per handle every
//!   [`FRAME_EVERY`] at most, at most [`MAX_UNACKED`] unacknowledged; a
//!   change during the interval gets one trailing frame at its end. Work not
//!   started is conflated: a new frame diffs the newest screen against the
//!   last one sent. Handles take turns, one part each, and only when nothing
//!   else waits for the socket, so a reply waits behind one part at most.
//! - Only one part is encoded at a time per connection, so the encoded
//!   terminal bytes waiting to be written stay far below the plan's 1 MiB.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use hal_remote_proto::{
    self as proto, ServerMessage,
    term::{self as wire, Line, TermFrame, TermRow},
};

use super::server::Out;
use crate::processes::{term_core::Screen, term_link::Subscription};

/// The most often one handle gets a frame.
pub const FRAME_EVERY: Duration = Duration::from_millis(16);
/// The most frames one handle may have unacknowledged.
pub const MAX_UNACKED: u64 = wire::MAX_UNACKED;
/// The most encoded, unwritten terminal bytes per connection: one part is
/// encoded at a time, so far fewer wait.
#[cfg(test)]
pub const MAX_STAGED: usize = 1 << 20;
/// Room left in a part for the envelope and rounding.
const PART_SLACK: usize = 256;

/// One item of a frame: a screen row or a history row.
#[derive(Clone)]
struct Item {
    line: u64,
    row: Arc<Line>,
    history: bool,
}

/// A frame being sent.
pub struct FrameJob {
    handle: u64,
    rev: u64,
    base: Option<u64>,
    meta: wire::FrameMeta,
    items: Vec<Item>,
    /// Each part's items.
    parts: Vec<std::ops::Range<usize>>,
    next: usize,
    /// Its rows go without styles and links: with them the frame would pass
    /// [`wire::MAX_FRAME_BYTES`].
    plain: bool,
    /// The screen it's cut from, pinned until its last part is written.
    _pinned: Arc<Screen>,
}

/// How a handle's last frame left things, which the next frame diffs.
pub struct Sent<'a> {
    pub rev: u64,
    pub screen: &'a Screen,
}

impl FrameJob {
    /// The frame from `base` (the last frame's screen; `None` for a full
    /// frame) to `target`.
    pub fn new(
        handle: u64,
        rev: u64,
        base: Option<Sent<'_>>,
        target: Arc<Screen>,
        exit: Option<wire::ExitStatus>,
    ) -> FrameJob {
        let screen = &*target;
        let same_size = base.as_ref().is_some_and(|b| b.screen.size == screen.size);
        let mut items = Vec::with_capacity(screen.history.len() + screen.lines.len());
        // History first: rows that scrolled off sit above the screen's.
        let same_epoch =
            base.as_ref().is_some_and(|b| b.screen.history_epoch == screen.history_epoch);
        let sent_end = match &base {
            Some(b) if same_epoch => b.screen.history_end,
            _ => screen.history_start,
        };
        let new_history: Vec<&(u64, Arc<Line>)> =
            screen.history.iter().filter(|(n, _)| *n >= sent_end).collect();
        // Rows that went back onto the screen since: within the epoch.
        let retract =
            base.as_ref().filter(|_| same_epoch).and_then(|b| screen.retract_since(b.screen));
        let history_retract = retract.map(|r| r.from);
        // Rows skipped: from what A has up to the first sent. Rows that
        // scrolled off and came back before the last grow aren't missing;
        // those that scrolled off after it are (unless some before the
        // grow's rows are too: then from what A has).
        let first = new_history.first().map_or(screen.history_end, |(n, _)| *n);
        let have = sent_end.max(screen.history_start);
        let gap_from = match retract {
            Some(r) if r.from <= have => have.max(r.end),
            _ => have,
        };
        let gap = (first > gap_from).then_some(wire::Gap { from: gap_from, to: first });
        for (number, row) in new_history {
            items.push(Item { line: *number, row: row.clone(), history: true });
        }
        for (i, row) in screen.lines.iter().enumerate() {
            let changed = match &base {
                Some(b) if same_size => {
                    let before = &b.screen.lines[i];
                    !Arc::ptr_eq(before, row) && **before != **row
                }
                _ => true,
            };
            if changed {
                items.push(Item { line: i as u64, row: row.clone(), history: false });
            }
        }
        let palette = palette_changes(base.as_ref().map(|b| &*b.screen.palette), &screen.palette);
        let meta = wire::FrameMeta {
            rows: screen.size.rows,
            cols: screen.size.cols,
            size_seq: screen.size_seq,
            modes: screen.modes,
            cursor: screen.cursor,
            palette,
            history_epoch: screen.history_epoch,
            history_end: screen.history_end,
            gap,
            history_retract,
            uncertain: screen.uncertain,
            exit,
        };
        let mut job = FrameJob {
            handle,
            rev,
            base: base.map(|b| b.rev),
            meta,
            items,
            parts: Vec::new(),
            next: 0,
            plain: false,
            _pinned: target,
        };
        // Within the frame limit: its history goes first (as a gap), then
        // its rows' styles and links.
        if job.plan() > frame_limit() {
            job.drop_history();
            if job.plan() > frame_limit() {
                job.plain = true;
                job.plan();
            }
        }
        job
    }

    /// This frame goes without styles, as the last one did: rows that
    /// didn't change in `source` (the screen the last was cut from) are on
    /// A already as they'd go now, so they stay out.
    pub fn plain_again(&mut self, source: &Screen) {
        if !self.plain || source.size != self._pinned.size {
            return;
        }
        let lines = &source.lines;
        self.items.retain(|item| {
            item.history
                || usize::try_from(item.line)
                    .ok()
                    .and_then(|i| lines.get(i))
                    .is_none_or(|before| !Arc::ptr_eq(before, &item.row) && **before != *item.row)
        });
        self.plan();
    }

    /// Sends this frame's history rows as a gap instead.
    fn drop_history(&mut self) {
        let numbers = self.items.iter().filter(|i| i.history).map(|i| i.line);
        let Some(first) = self.meta.gap.map(|g| g.from).or_else(|| numbers.min()) else { return };
        self.items.retain(|i| !i.history);
        self.meta.gap = Some(wire::Gap { from: first, to: self.meta.history_end });
    }

    /// Splits the items into parts of at most [`wire::MAX_PART`] bytes,
    /// each with its own tables. Returns about how many bytes they come to.
    fn plan(&mut self) -> usize {
        // What the part's own JSON takes beyond its rows and tables: a
        // part is measured as A checks it, before its wrapping.
        let envelope = json_len(&self.frame_part(u32::MAX, u32::MAX, None, &[])) + PART_SLACK;
        let budget = wire::MAX_PART - envelope;
        let meta_len = json_len(&self.meta) + 10;
        let mut parts = Vec::new();
        let mut start = 0;
        let mut used = meta_len;
        let mut tables = wire::Tables::default();
        let plain = self.plain;
        let mut total = 0;
        let cost = |item: &Item, tables: &mut wire::Tables| -> usize {
            let (styles, links) = (tables.styles.len(), tables.links.len());
            let row = fitting(&item.row, item.line, tables, plain);
            json_len(&row)
                + 1
                + tables.styles[styles..].iter().map(|s| json_len(s) + 1).sum::<usize>()
                + tables.links[links..].iter().map(|l| json_len(l) + 1).sum::<usize>()
        };
        for (i, item) in self.items.iter().enumerate() {
            let c = cost(item, &mut tables);
            if used + c > budget && i > start {
                parts.push(start..i);
                total += used + envelope;
                start = i;
                tables = wire::Tables::default();
                used = cost(item, &mut tables);
            } else {
                used += c;
            }
        }
        parts.push(start..self.items.len());
        total += used + envelope;
        self.parts = parts;
        total
    }

    /// The next part as the JSON to send, and whether it was the last.
    pub fn next_part(&mut self) -> Option<(String, bool)> {
        let range = self.parts.get(self.next)?.clone();
        // A frame has at most a few hundred parts (its rows' count).
        let part = u32::try_from(self.next).unwrap_or(u32::MAX);
        let parts = u32::try_from(self.parts.len()).unwrap_or(u32::MAX);
        let meta = (part == 0).then(|| self.meta.clone());
        let items: Vec<Item> = self.items[range].to_vec();
        self.next += 1;
        Some((self.encode_part(part, parts, meta, &items), self.next == self.parts.len()))
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// A part as the message it goes in: its JSON wrapped as text
    /// ([`wire::TermFramePart`]).
    fn encode_part(
        &self,
        part: u32,
        parts: u32,
        meta: Option<wire::FrameMeta>,
        items: &[Item],
    ) -> String {
        let part = wire::TermFramePart::encode(&self.frame_part(part, parts, meta, items));
        serde_json::to_string(&ServerMessage::Event(proto::Event::TerminalFrame(part)))
            .unwrap_or_default()
    }

    fn frame_part(
        &self,
        part: u32,
        parts: u32,
        meta: Option<wire::FrameMeta>,
        items: &[Item],
    ) -> TermFrame {
        let mut tables = wire::Tables::default();
        let mut rows = Vec::new();
        let mut history = Vec::new();
        for item in items {
            let row = fitting(&item.row, item.line, &mut tables, self.plain);
            if item.history { history.push(row) } else { rows.push(row) }
        }
        TermFrame {
            handle: self.handle,
            rev: self.rev,
            base: self.base,
            part,
            parts,
            meta,
            styles: tables.styles,
            links: tables.links,
            rows,
            history,
        }
    }

    /// Its rows go without styles: what it leaves A with isn't the
    /// screen it was cut from.
    pub fn plain(&self) -> bool {
        self.plain
    }
}

/// What a frame's plan keeps under: [`wire::MAX_FRAME_BYTES`], less room
/// for estimates (a plan measures each row, not each part's final JSON).
const FRAME_LIMIT: usize = wire::MAX_FRAME_BYTES - wire::MAX_FRAME_BYTES / 8;

#[cfg(test)]
thread_local! {
    /// Tests: a smaller [`FRAME_LIMIT`], on this thread.
    pub static TEST_FRAME_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn frame_limit() -> usize {
    #[cfg(test)]
    if let Some(limit) = TEST_FRAME_LIMIT.get() {
        return limit;
    }
    FRAME_LIMIT
}

/// The most a row may take on its own, its tables included: a part's
/// budget less room for the envelope and part 0's metadata (a full palette).
const ROW_LIMIT: usize = wire::MAX_PART - 12 * 1024;

/// `row` on the wire, its styles and links added to `tables`, without
/// what wouldn't fit a part on its own: its links first, then its
/// underline colours, then its styles (a pathological row of hundreds of
/// distinct colours and links). `plain`: without styles and links at all
/// (a frame that would be too big with them).
fn fitting(row: &Line, line: u64, tables: &mut wire::Tables, plain: bool) -> TermRow {
    if plain {
        return unstyled(row).to_wire(line, tables);
    }
    let alone = |row: &Line| {
        let mut own = wire::Tables::default();
        let wired = row.to_wire(line, &mut own);
        json_len(&wired) + json_len(&own.styles) + json_len(&own.links)
    };
    // A generous bound, so ordinary rows aren't measured twice.
    let bound = row.text.len() * 2
        + row.styles.len() * 160
        + row.extras.iter().map(|(_, e)| e.len() * 2 + 12).sum::<usize>()
        + row.links.iter().map(|(_, _, l)| l.len() * 2 + 24).sum::<usize>()
        + 64;
    if bound <= ROW_LIMIT || alone(row) <= ROW_LIMIT {
        return row.to_wire(line, tables);
    }
    let mut lesser = Line { links: Vec::new(), ..row.clone() };
    if alone(&lesser) > ROW_LIMIT {
        let styles = std::mem::take(&mut lesser.styles);
        for (col, style) in styles {
            lesser.push_style(col, wire::Style { underline: None, ..style });
        }
        if alone(&lesser) > ROW_LIMIT {
            lesser = unstyled(&lesser);
        }
    }
    lesser.to_wire(line, tables)
}

/// `row` without styles or links, its concealed cells (SGR 8) blanked and
/// their combining marks dropped, so dropping the styles shows nothing the
/// program hid. One character per column still.
fn unstyled(row: &Line) -> Line {
    let hidden = |col: usize| {
        u16::try_from(col).is_ok_and(|c| row.style_at(c).flags & wire::flags::HIDDEN != 0)
    };
    let text = row.text.chars().enumerate().map(|(col, c)| if hidden(col) { ' ' } else { c });
    Line {
        wrapped: row.wrapped,
        text: text.collect(),
        styles: Vec::new(),
        extras: row.extras.iter().filter(|(col, _)| !hidden(usize::from(*col))).cloned().collect(),
        links: Vec::new(),
    }
}

fn json_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Counting can't fail; a value that can't be written counts as what
    // was written of it.
    serde_json::to_writer(&mut count, value).ok();
    count.0
}

/// The palette entries that differ from `base` (all set ones without a
/// base).
fn palette_changes(
    base: Option<&[Option<[u8; 3]>]>,
    now: &[Option<[u8; 3]>],
) -> Vec<wire::PaletteChange> {
    now.iter()
        .enumerate()
        .filter(|(i, rgb)| match base {
            Some(base) => base.get(*i).copied().flatten() != **rgb,
            None => rgb.is_some(),
        })
        .filter_map(|(i, rgb)| {
            Some(wire::PaletteChange { index: u16::try_from(i).ok()?, rgb: *rgb })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The connection's streams

/// One attached terminal, as the writer streams it.
/// What the writer alone works on (behind [`Cell::work`], which only the
/// writer locks, so building a frame never holds up the main thread).
pub struct Stream {
    sub: Subscription,
    /// The screen the last frame committed to: what A has, which the next
    /// frame diffs.
    sent: Option<Arc<Screen>>,
    /// The published screen it was cut from (the same one, unless the
    /// frame went without styles).
    sent_from: Option<Arc<Screen>>,
    /// The last frame started.
    rev: u64,
    last_frame: Option<Instant>,
    job: Option<FrameJob>,
    exit_sent: bool,
}

/// One attached terminal: what the main thread sets without waiting for
/// the writer (acks, the exit), and the writer's work.
pub struct Cell {
    /// The last frame fully written, and the last acknowledged.
    written: AtomicU64,
    acked: AtomicU64,
    exit: Mutex<Option<wire::ExitStatus>>,
    work: Mutex<Stream>,
}

impl Cell {
    fn exit(&self) -> Option<wire::ExitStatus> {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the writer should do about terminals now.
pub enum Pull {
    /// Write this part; `true` when it starts a frame.
    Part(String, bool),
    /// Nothing now; look again by then.
    Until(Instant),
    /// Nothing until woken.
    Idle,
}

/// Counters for `hal log` and the benchmarks.
#[derive(Default)]
pub struct Counters {
    pub frames: AtomicU64,
    pub parts: AtomicU64,
    pub bytes: AtomicU64,
}

#[derive(Default)]
struct State {
    streams: BTreeMap<u64, Arc<Cell>>,
    /// Whose turn it is: the handle after the last one served.
    turn: u64,
}

/// A connection's attached terminals, shared by the main thread (which
/// attaches, acks and detaches) and the connection's writer (which pulls
/// parts). Wakes the writer through its outbox when a screen is published.
pub struct TermSource {
    state: Mutex<State>,
    /// The writer's queue, to wake it; taken when the connection goes.
    wake: Mutex<Option<mpsc::SyncSender<Out>>>,
    pending: AtomicBool,
    pub counters: Counters,
}

impl TermSource {
    pub fn new(wake: mpsc::SyncSender<Out>) -> Arc<Self> {
        Arc::new(TermSource {
            state: Mutex::default(),
            wake: Mutex::new(Some(wake)),
            pending: AtomicBool::new(false),
            counters: Counters::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wake the writer to look at its terminals (once until it has).
    pub fn poke(&self) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let wake = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wake) = wake.as_ref()
            && wake.try_send(Out::Wake).is_err()
        {
            // Full: the writer has plenty to do and will look anyway.
            self.pending.store(false, Ordering::Release);
        }
    }

    /// The writer woke for a poke.
    pub fn woken(&self) {
        self.pending.store(false, Ordering::Release);
    }

    /// The connection is gone: no more wakes, no more streams.
    pub fn close(&self) {
        self.wake.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.lock().streams.clear();
    }

    /// A waker for a subscription: pokes this source's writer.
    pub fn waker(self: &Arc<Self>) -> crate::processes::term_link::Waker {
        let source = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(source) = source.upgrade() {
                source.poke();
            }
        })
    }

    pub fn attach(&self, handle: u64, sub: Subscription) {
        let cell = Cell {
            written: AtomicU64::new(0),
            acked: AtomicU64::new(0),
            exit: Mutex::new(None),
            work: Mutex::new(Stream {
                sub,
                sent: None,
                sent_from: None,
                rev: 0,
                last_frame: None,
                job: None,
                exit_sent: false,
            }),
        };
        self.lock().streams.insert(handle, Arc::new(cell));
        self.poke();
    }

    fn cell(&self, handle: u64) -> Option<Arc<Cell>> {
        self.lock().streams.get(&handle).cloned()
    }

    pub fn detach(&self, handle: u64) {
        self.lock().streams.remove(&handle);
    }

    /// A cumulative acknowledgment: ignored for a frame not written yet, or
    /// not newer than the last.
    pub fn ack(&self, handle: u64, rev: u64) {
        let Some(cell) = self.cell(handle) else { return };
        if rev > cell.written.load(Ordering::Acquire) || rev <= cell.acked.load(Ordering::Acquire) {
            return;
        }
        cell.acked.fetch_max(rev, Ordering::AcqRel);
        self.poke();
    }

    /// The process ended: frames say so from now on.
    pub fn exited(&self, handle: u64, status: wire::ExitStatus) {
        let Some(cell) = self.cell(handle) else { return };
        let mut exit = cell.exit.lock().unwrap_or_else(PoisonError::into_inner);
        if exit.is_none() {
            *exit = Some(status);
            drop(exit);
            self.poke();
        }
    }

    /// The next part to write, by turns, or when to look again.
    pub fn next_part(&self, now: Instant) -> Pull {
        // The shared lock only to see whose turn it is; frames are built on
        // each stream's own state, which only this writer locks.
        let cells: Vec<(u64, Arc<Cell>)> = {
            let state = self.lock();
            let turn = state.turn;
            let (after, before): (Vec<_>, Vec<_>) =
                state.streams.iter().map(|(h, c)| (*h, c.clone())).partition(|(h, _)| *h >= turn);
            drop(state);
            after.into_iter().chain(before).collect()
        };
        let mut until: Option<Instant> = None;
        for (handle, cell) in cells {
            let pulled =
                cell.work.lock().unwrap_or_else(PoisonError::into_inner).pull(handle, now, &cell);
            match pulled {
                Pull::Part(json, first) => {
                    let mut state = self.lock();
                    // Detached meanwhile: its part goes nowhere.
                    if !state.streams.contains_key(&handle) {
                        continue;
                    }
                    state.turn = handle + 1;
                    drop(state);
                    self.counters.parts.fetch_add(1, Ordering::Relaxed);
                    self.counters.bytes.fetch_add(json.len() as u64, Ordering::Relaxed);
                    if first {
                        self.counters.frames.fetch_add(1, Ordering::Relaxed);
                    }
                    return Pull::Part(json, first);
                }
                Pull::Until(at) => until = Some(until.map_or(at, |u| u.min(at))),
                Pull::Idle => {}
            }
        }
        until.map_or(Pull::Idle, Pull::Until)
    }
}

impl Stream {
    fn pull(&mut self, handle: u64, now: Instant, cell: &Cell) -> Pull {
        if let Some(job) = &mut self.job {
            let Some((json, last)) = job.next_part() else {
                self.job = None;
                return Pull::Idle;
            };
            if last {
                cell.written.store(job.rev(), Ordering::Release);
                self.job = None;
            }
            return Pull::Part(json, false);
        }
        let Some(latest) = self.sub.latest() else { return Pull::Idle };
        let exit = cell.exit();
        let changed = self.sent_from.as_ref().is_none_or(|sent| !Arc::ptr_eq(sent, &latest))
            || (exit.is_some() && !self.exit_sent);
        if !changed || self.rev - cell.acked.load(Ordering::Acquire) >= MAX_UNACKED {
            return Pull::Idle;
        }
        if let Some(last) = self.last_frame
            && now < last + FRAME_EVERY
        {
            return Pull::Until(last + FRAME_EVERY);
        }
        let base = self.sent.as_ref().map(|screen| Sent { rev: self.rev, screen });
        self.rev += 1;
        let mut job = FrameJob::new(handle, self.rev, base, latest.clone(), exit);
        // Without styles again: diff what changed on B, not the styles A
        // never got (or every row would go every time).
        let last_plain = self
            .sent
            .as_ref()
            .zip(self.sent_from.as_ref())
            .is_some_and(|(a, b)| !Arc::ptr_eq(a, b));
        if last_plain && let Some(from) = &self.sent_from {
            job.plain_again(from);
        }
        self.exit_sent |= exit.is_some();
        // Rows sent without styles are what A has: the next frame diffs
        // them, so they go again, styled, once they fit.
        self.sent =
            Some(if job.plain() { Arc::new(latest.unstyled(unstyled)) } else { latest.clone() });
        self.sent_from = Some(latest);
        self.last_frame = Some(now);
        match job.next_part() {
            Some((json, last)) => {
                if last {
                    cell.written.store(self.rev, Ordering::Release);
                } else {
                    self.job = Some(job);
                }
                Pull::Part(json, true)
            }
            None => Pull::Idle,
        }
    }
}

#[cfg(test)]
#[path = "term_stream_tests.rs"]
mod tests;
