//! A paired computer's interactive terminals, as a client keeps them
//! ([`hal_remote_proto::term`]): the screen it draws read-only
//! ([`ScreenModel`]), frames put back together from their parts
//! ([`Assembler`]), and each terminal's input waiting to go, in order
//! ([`InputQueue`]). No IO and no drawing: the caller sends the requests
//! these say to and draws the model.

use std::collections::{BTreeMap, HashMap, VecDeque};

use std::mem::size_of;

use hal_remote_proto::{
    Request,
    term::{
        self as wire, Cursor, ExitStatus, FrameMeta, Gap, Line, Modifiers, MouseButton, MouseKind,
        PaletteChange, Style, TermFrame, TermRow,
    },
};

/// The most history entries (rows and gaps) a client keeps per terminal;
/// older rows become a gap.
pub const MAX_HISTORY_ROWS: usize = 1000;
/// The most one frame may hold as its parts come in ([`part_bytes`]):
/// what a frame of [`wire::MAX_FRAME_BYTES`] can take in memory (a decoded
/// row element takes at most 4 times its JSON), plus each row's own.
pub const MAX_FRAME_MEMORY: usize =
    4 * wire::MAX_FRAME_BYTES + wire::MAX_FRAME_ROWS * size_of::<TermRow>();
/// The most one frame's rows may take decoded ([`decoded_bytes`]): links
/// resolve into every row that has them.
pub const MAX_DECODED_BYTES: usize = MAX_FRAME_MEMORY;
/// The most of incomplete frames a connection holds ([`part_bytes`]); past
/// it the handle whose part didn't fit attaches again.
pub const MAX_ASSEMBLY_BYTES: usize = 2 * MAX_FRAME_MEMORY;
/// The most terminal requests a connection has waiting for replies.
pub const MAX_OUTSTANDING: usize = 6;

/// One entry of a terminal's history, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEntry {
    Row(u64, Line),
    /// Rows `[from, to)` that scrolled by unseen (more than a screenful
    /// between frames, or dropped to stay within budget).
    Gap(Gap),
}

/// Why a frame couldn't be applied: the client attaches again, which brings
/// a fresh full frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Its base isn't the last frame applied.
    UnknownBase,
    /// A part missing, out of order, or from another frame.
    Parts,
    /// Something a host never sends (no metadata, or metadata past part
    /// zero, a row out of range, twice or of the wrong width, a baseline
    /// missing rows, an index its tables don't have).
    Malformed,
    /// It held more than a frame may ([`MAX_FRAME_MEMORY`],
    /// [`MAX_DECODED_BYTES`]), or incomplete frames passed
    /// [`MAX_ASSEMBLY_BYTES`].
    Budget,
}

/// A terminal's screen as its host last sent it, drawn read-only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenModel {
    /// The last frame applied; the next must name it as its base.
    pub rev: u64,
    pub rows: u16,
    pub cols: u16,
    pub size_seq: u64,
    /// [`wire::mode`] bits.
    pub modes: u64,
    pub cursor: Cursor,
    /// The program's palette changes, by index.
    pub palette: BTreeMap<u16, [u8; 3]>,
    pub lines: Vec<Line>,
    pub history: VecDeque<HistoryEntry>,
    pub history_epoch: u64,
    pub uncertain: bool,
    pub exit: Option<ExitStatus>,
    /// Goes up when what a pane anchored to may have moved or gone: a
    /// resize, a buffer switch, a history clear, history dropped. A pane
    /// clears or clamps its selection and scroll when it changes.
    pub resets: u64,
    /// Goes up with every frame applied.
    pub changes: u64,
}

impl ScreenModel {
    /// Applies a whole frame (all its parts, in order). On an error the
    /// model is as it was: attach again (a full frame replaces it).
    pub fn apply(&mut self, parts: &[TermFrame]) -> Result<(), FrameError> {
        // Everything is checked, then decoded, before anything changes: a
        // frame that breaks a rule leaves the last good model as it was.
        let first = parts.first().ok_or(FrameError::Parts)?;
        if first.parts as usize != parts.len()
            || first.parts > wire::MAX_FRAME_PARTS
            || parts.iter().enumerate().any(|(i, p)| p.part as usize != i || p.rev != first.rev)
        {
            return Err(FrameError::Parts);
        }
        // Metadata in part zero only, valid.
        let meta = first.meta.as_ref().ok_or(FrameError::Malformed)?;
        check_meta(meta)?;
        if parts[1..].iter().any(|p| p.meta.is_some()) {
            return Err(FrameError::Malformed);
        }
        if first.base.is_some_and(|base| base != self.rev) {
            return Err(FrameError::UnknownBase);
        }
        // Counted before anything is decoded: each screen row once and in
        // range, all of them in a baseline (or after a resize), at most a
        // screenful of history, and what decoding would take.
        let mut seen = vec![false; usize::from(meta.rows)];
        let (mut history_rows, mut decoded) = (0usize, 0usize);
        for part in parts {
            for row in &part.rows {
                let at = usize::try_from(row.line).ok().ok_or(FrameError::Malformed)?;
                match seen.get_mut(at) {
                    Some(seen) if !*seen => *seen = true,
                    _ => return Err(FrameError::Malformed),
                }
            }
            history_rows += part.history.len();
            for row in part.rows.iter().chain(&part.history) {
                decoded += decoded_bytes(row, &part.links).ok_or(FrameError::Malformed)?;
            }
        }
        let whole = first.base.is_none() || (meta.rows, meta.cols) != (self.rows, self.cols);
        if history_rows > usize::from(wire::MAX_ROWS) || whole && seen.contains(&false) {
            return Err(FrameError::Malformed);
        }
        if decoded > MAX_DECODED_BYTES {
            return Err(FrameError::Budget);
        }
        let mut rows: Vec<(usize, Line)> = Vec::new();
        let mut history: Vec<(u64, Line)> = Vec::new();
        for part in parts {
            for row in &part.rows {
                // In range: checked above.
                let at = usize::try_from(row.line).unwrap_or(usize::MAX);
                let line = Line::from_wire_checked(row, meta.cols, &part.styles, &part.links)
                    .ok_or(FrameError::Malformed)?;
                rows.push((at, line));
            }
            for row in &part.history {
                // A history row keeps the width it scrolled off at.
                let width = u16::try_from(row.text.chars().count())
                    .ok()
                    .filter(|w| (1..=wire::MAX_COLS).contains(w))
                    .ok_or(FrameError::Malformed)?;
                let line = Line::from_wire_checked(row, width, &part.styles, &part.links)
                    .ok_or(FrameError::Malformed)?;
                let after = history.last().map(|(n, _)| *n).or_else(|| {
                    // A new epoch or a full frame starts the history over.
                    (first.base.is_some() && meta.history_epoch == self.history_epoch)
                        .then(|| self.last_number())
                        .flatten()
                });
                if after.is_some_and(|n| row.line <= n) {
                    return Err(FrameError::Malformed);
                }
                history.push((row.line, line));
            }
        }
        // Now nothing fails.
        if first.base.is_none() {
            let resets = self.resets + 1;
            *self = ScreenModel { resets, ..ScreenModel::default() };
        }
        if (meta.rows, meta.cols) != (self.rows, self.cols) {
            self.rows = meta.rows;
            self.cols = meta.cols;
            self.lines = vec![Line::blank(meta.cols); usize::from(meta.rows)];
            self.resets += 1;
        }
        if meta.history_epoch != self.history_epoch {
            self.history.clear();
            self.history_epoch = meta.history_epoch;
            self.resets += 1;
        }
        let mut retracted = false;
        if let Some(from) = meta.history_retract
            && self.retract(from)
        {
            retracted = true;
            self.resets += 1;
        }
        let alt = |modes: u64| modes & wire::mode::ALT_SCREEN != 0;
        if alt(meta.modes) != alt(self.modes) {
            self.resets += 1;
        }
        self.modes = meta.modes;
        self.size_seq = meta.size_seq;
        self.cursor = meta.cursor;
        self.uncertain = meta.uncertain;
        self.exit = meta.exit.or(self.exit);
        for change in &meta.palette {
            match change.rgb {
                Some(rgb) => self.palette.insert(change.index, rgb),
                None => self.palette.remove(&change.index),
            };
        }
        if let Some(gap) = meta.gap {
            // Not merged with a gap a retraction just cut: the numbers
            // between them were rows that came back, not rows missed.
            if retracted && matches!(self.history.back(), Some(HistoryEntry::Gap(_))) {
                if gap.to > gap.from {
                    self.history.push_back(HistoryEntry::Gap(gap));
                }
            } else {
                self.push_gap(gap);
            }
        }
        for (at, line) in rows {
            self.lines[at] = line;
        }
        for (number, line) in history {
            self.history.push_back(HistoryEntry::Row(number, line));
        }
        self.trim(MAX_HISTORY_ROWS);
        self.rev = first.rev;
        self.changes += 1;
        Ok(())
    }

    /// History rows numbered `from` on went back onto the screen: they
    /// go, a gap reaching past `from` is cut there. Whether anything went.
    fn retract(&mut self, from: u64) -> bool {
        let before = self.history.len();
        let mut cut = false;
        self.history.retain_mut(|entry| match entry {
            HistoryEntry::Row(n, _) => *n < from,
            HistoryEntry::Gap(gap) => {
                if gap.to > from && gap.from < from {
                    gap.to = from;
                    cut = true;
                }
                gap.from < from
            }
        });
        cut || self.history.len() != before
    }

    fn last_number(&self) -> Option<u64> {
        self.history.iter().rev().find_map(|e| match e {
            HistoryEntry::Row(n, _) => Some(*n),
            HistoryEntry::Gap(g) => Some(g.to.saturating_sub(1)),
        })
    }

    /// Two gaps in a row are one: no rows came between them, so none of
    /// the rows they span were seen.
    fn push_gap(&mut self, gap: Gap) {
        if gap.to <= gap.from {
            return;
        }
        if let Some(HistoryEntry::Gap(last)) = self.history.back_mut() {
            last.from = last.from.min(gap.from);
            last.to = last.to.max(gap.to);
            return;
        }
        self.history.push_back(HistoryEntry::Gap(gap));
    }

    /// History rows held.
    pub fn history_rows(&self) -> usize {
        self.history.iter().filter(|e| matches!(e, HistoryEntry::Row(..))).count()
    }

    /// Roughly how many bytes its history takes.
    pub fn history_bytes(&self) -> usize {
        self.history
            .iter()
            .map(|e| match e {
                HistoryEntry::Row(_, line) => line_bytes(line),
                HistoryEntry::Gap(_) => 32,
            })
            .sum()
    }

    /// Keeps at most `entries` history entries (rows and gaps), the
    /// oldest rows becoming a gap.
    pub fn trim(&mut self, entries: usize) {
        let entries = entries.max(1);
        if self.history.len() <= entries {
            return;
        }
        // One left for the gap they become.
        let mut over = self.history.len() + 1 - entries;
        let mut gap: Option<Gap> = None;
        while over > 0 {
            match self.history.pop_front() {
                Some(HistoryEntry::Row(n, _)) => {
                    let from = gap.map_or(n, |g| g.from);
                    gap = Some(Gap { from, to: n + 1 });
                }
                Some(HistoryEntry::Gap(g)) => {
                    let from = gap.map_or(g.from, |old| old.from);
                    gap = Some(Gap { from, to: g.to });
                }
                None => break,
            }
            over -= 1;
        }
        // A gap right after merges in.
        if let Some(HistoryEntry::Gap(next)) = self.history.front().cloned()
            && let Some(g) = &mut gap
        {
            g.to = next.to;
            self.history.pop_front();
        }
        if let Some(gap) = gap {
            self.history.push_front(HistoryEntry::Gap(gap));
        }
        self.resets += 1;
    }

    /// The text of screen line `row`, trailing spaces trimmed (tests,
    /// dumps).
    pub fn line_text(&self, row: usize) -> Option<String> {
        self.lines.get(row).map(|l| l.text.trim_end().to_owned())
    }
}

fn line_bytes(line: &Line) -> usize {
    64 + line.text.len()
        + line.styles.len() * 40
        + line.extras.iter().map(|(_, e)| e.len() + 8).sum::<usize>()
        + line.links.iter().map(|(_, _, l)| l.len() + 8).sum::<usize>()
}

/// How much memory a frame part holds, its metadata included: what
/// [`MAX_FRAME_MEMORY`] and [`MAX_ASSEMBLY_BYTES`] count (and what a
/// client counts of whole frames waiting to be applied).
pub fn part_bytes(part: &TermFrame) -> usize {
    let row = |r: &TermRow| {
        size_of::<TermRow>()
            + r.text.len()
            + r.styles.len() * size_of::<(u16, u32)>()
            + r.extras.iter().map(|(_, e)| size_of::<(u16, String)>() + e.len()).sum::<usize>()
            + r.links.len() * size_of::<(u16, u16, u32)>()
    };
    let meta = part
        .meta
        .as_ref()
        .map_or(0, |m| size_of::<FrameMeta>() + m.palette.len() * size_of::<PaletteChange>());
    size_of::<TermFrame>()
        + meta
        + part.rows.iter().chain(&part.history).map(row).sum::<usize>()
        + part.styles.len() * size_of::<Style>()
        + part.links.iter().map(|l| size_of::<String>() + l.len()).sum::<usize>()
}

/// How much memory `row` takes decoded ([`Line`]), its links resolved
/// from `links`. `None`: a link index the table doesn't have.
pub fn decoded_bytes(row: &TermRow, links: &[String]) -> Option<usize> {
    let mut bytes = size_of::<Line>()
        + row.text.len()
        + row.styles.len() * size_of::<(u16, Style)>()
        + row.extras.iter().map(|(_, e)| size_of::<(u16, String)>() + e.len()).sum::<usize>();
    for (_, _, id) in &row.links {
        bytes += size_of::<(u16, u16, String)>() + links.get(*id as usize)?.len();
    }
    Some(bytes)
}

/// What can be told of a part on its own: its place among its frame's
/// parts, metadata in part zero only (and valid), at most a screenful of
/// rows and of history, and no more memory than a frame may hold. For
/// parts held before their handle is known too.
pub fn check_part(part: &TermFrame) -> Result<(), FrameError> {
    if part.parts == 0 || part.parts > wire::MAX_FRAME_PARTS || part.part >= part.parts {
        return Err(FrameError::Parts);
    }
    // Metadata comes in part zero, and only there.
    if (part.part == 0) != part.meta.is_some() {
        return Err(FrameError::Malformed);
    }
    if let Some(meta) = &part.meta {
        check_meta(meta)?;
    }
    if part.rows.len() > usize::from(wire::MAX_ROWS)
        || part.history.len() > usize::from(wire::MAX_ROWS)
    {
        return Err(FrameError::Malformed);
    }
    if part_bytes(part) > MAX_FRAME_MEMORY {
        return Err(FrameError::Budget);
    }
    Ok(())
}

/// Frame metadata a host could send: in range, a palette of real indices.
fn check_meta(meta: &FrameMeta) -> Result<(), FrameError> {
    if !(1..=wire::MAX_ROWS).contains(&meta.rows)
        || !(wire::MIN_COLS..=wire::MAX_COLS).contains(&meta.cols)
        || meta.palette.len() > usize::from(wire::PALETTE_LEN)
        || meta.palette.iter().any(|c| c.index >= wire::PALETTE_LEN)
        || meta.gap.is_some_and(|g| g.to < g.from)
    {
        return Err(FrameError::Malformed);
    }
    Ok(())
}

/// A frame coming in, its parts so far.
#[derive(Debug)]
struct Held {
    parts: Vec<TermFrame>,
    /// What they hold ([`part_bytes`]).
    bytes: usize,
    /// Its screen rows so far, and its size's (from part zero).
    rows: usize,
    screen: usize,
    history: usize,
}

/// Frames coming in parts on one connection, put back together per handle.
/// Each part is checked as it comes, before it's held: its metadata (part
/// zero's only), its rows' counts, and what the frame and the connection
/// hold.
#[derive(Debug, Default)]
pub struct Assembler {
    frames: HashMap<u64, Held>,
    bytes: usize,
}

impl Assembler {
    /// A part arrived. `Ok(Some)`: its frame is whole, to apply. An error
    /// drops what was held for that handle: attach again.
    pub fn part(&mut self, part: TermFrame) -> Result<Option<Vec<TermFrame>>, FrameError> {
        let handle = part.handle;
        let held = self.frames.remove(&handle);
        if let Some(held) = &held {
            self.bytes -= held.bytes;
        }
        check_part(&part)?;
        let mut held = match (held, &part.meta) {
            (None, Some(meta)) => Held {
                parts: Vec::new(),
                bytes: 0,
                rows: 0,
                screen: usize::from(meta.rows),
                history: 0,
            },
            (Some(held), None)
                if held.parts.len() == part.part as usize
                    && held
                        .parts
                        .first()
                        .is_some_and(|f| f.rev == part.rev && f.parts == part.parts) =>
            {
                held
            }
            _ => return Err(FrameError::Parts),
        };
        held.rows += part.rows.len();
        held.history += part.history.len();
        if held.rows > held.screen || held.history > usize::from(wire::MAX_ROWS) {
            return Err(FrameError::Malformed);
        }
        let size = part_bytes(&part);
        held.bytes += size;
        if held.bytes > MAX_FRAME_MEMORY || self.bytes + held.bytes > MAX_ASSEMBLY_BYTES {
            return Err(FrameError::Budget);
        }
        let last = part.part + 1 == part.parts;
        held.parts.push(part);
        if last {
            return Ok(Some(held.parts));
        }
        self.bytes += held.bytes;
        self.frames.insert(handle, held);
        Ok(None)
    }

    /// Forget what's held for `handle` (it was replaced or detached).
    pub fn drop_handle(&mut self, handle: u64) {
        if let Some(held) = self.frames.remove(&handle) {
            self.bytes -= held.bytes;
        }
    }

    /// Forget everything (the connection went).
    pub fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
    }

    /// What it holds now ([`part_bytes`]).
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Something the user did in a terminal, waiting to go.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Key {
        key: String,
        modifiers: Modifiers,
    },
    Text(String),
    Paste(String),
    Mouse {
        size_seq: u64,
        kind: MouseKind,
        button: MouseButton,
        row: u16,
        col: u16,
        modifiers: Modifiers,
    },
    /// The pane's preferred size; `claim`: it has the keyboard.
    Size {
        rows: u16,
        cols: u16,
        cell_w: f32,
        cell_h: f32,
        claim: bool,
    },
}

/// One handle's input and acks, in order.
#[derive(Debug, Default)]
struct Queue {
    input: VecDeque<Input>,
    /// A paste being sent: its id and what's left to send.
    paste: Option<(u64, u32, String)>,
    /// The newest revision applied and not acknowledged yet.
    ack: Option<u64>,
    /// Requests of this handle waiting for replies.
    waiting: usize,
}

/// The input of a connection's terminals, sent in order and paced: at most
/// [`MAX_OUTSTANDING`] requests waiting for replies across the connection,
/// one ack per handle (the newest), text merged while it waits.
#[derive(Debug, Default)]
pub struct InputQueue {
    queues: BTreeMap<u64, Queue>,
    waiting: usize,
    next_paste: u64,
    size_seq: u64,
    /// Whose turn it is next.
    turn: u64,
}

/// The longest text sent at once: what a request takes, on a character
/// boundary.
fn split_text(text: &str, max: usize) -> (&str, &str) {
    if text.len() <= max {
        return (text, "");
    }
    let mut at = max;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    text.split_at(at)
}

impl InputQueue {
    /// Queue `input` for `handle`, after what's queued already.
    pub fn push(&mut self, handle: u64, input: Input) {
        let queue = self.queues.entry(handle).or_default();
        match (queue.input.back_mut(), input) {
            // Typing while earlier text waits: one request.
            (Some(Input::Text(waiting)), Input::Text(more))
                if waiting.len() + more.len() <= wire::MAX_TEXT =>
            {
                waiting.push_str(&more);
            }
            // Only the newest size matters, unless it claims.
            (Some(Input::Size { claim: false, .. }), size @ Input::Size { .. }) => {
                queue.input.pop_back();
                queue.input.push_back(size);
            }
            (_, input) => queue.input.push_back(input),
        }
    }

    /// `handle` applied frame `rev`: acknowledge it (only the newest goes).
    pub fn ack(&mut self, handle: u64, rev: u64) {
        let queue = self.queues.entry(handle).or_default();
        queue.ack = Some(queue.ack.map_or(rev, |a| a.max(rev)));
    }

    /// `handle` went (replaced, detached): everything it hadn't sent goes.
    pub fn forget(&mut self, handle: u64) {
        if let Some(queue) = self.queues.remove(&handle) {
            self.waiting -= queue.waiting;
        }
    }

    /// The connection went: nothing waits for a reply any more.
    pub fn clear(&mut self) {
        self.queues.clear();
        self.waiting = 0;
    }

    /// A reply came for one of `handle`'s requests.
    pub fn replied(&mut self, handle: u64) {
        if let Some(queue) = self.queues.get_mut(&handle)
            && queue.waiting > 0
        {
            queue.waiting -= 1;
            self.waiting -= 1;
        }
    }

    /// Whether `handle` has anything to send.
    pub fn pending(&self, handle: u64) -> bool {
        self.queues
            .get(&handle)
            .is_some_and(|q| q.ack.is_some() || q.paste.is_some() || !q.input.is_empty())
    }

    /// The requests to send now, as many as the limit allows, handles
    /// taking turns. Each counts as waiting until [`Self::replied`].
    pub fn next(&mut self) -> Vec<(u64, Request)> {
        let mut out = Vec::new();
        loop {
            let handles: Vec<u64> = {
                let (after, before): (Vec<u64>, Vec<u64>) =
                    self.queues.keys().copied().partition(|h| *h >= self.turn);
                after.into_iter().chain(before).collect()
            };
            let mut sent = false;
            for handle in handles {
                if self.waiting >= MAX_OUTSTANDING {
                    return out;
                }
                if let Some(request) = self.take(handle) {
                    self.turn = handle.wrapping_add(1);
                    if let Some(queue) = self.queues.get_mut(&handle) {
                        queue.waiting += 1;
                    }
                    self.waiting += 1;
                    out.push((handle, request));
                    sent = true;
                }
            }
            if !sent {
                return out;
            }
        }
    }

    fn take(&mut self, handle: u64) -> Option<Request> {
        let queue = self.queues.get_mut(&handle)?;
        if let Some(rev) = queue.ack.take() {
            return Some(Request::TerminalAck { handle, rev });
        }
        if let Some((paste, part, rest)) = queue.paste.take() {
            let (now, later) = split_text(&rest, wire::MAX_PASTE_PART);
            let last = later.is_empty();
            let request =
                Request::TerminalPaste { handle, paste, part, last, text: now.to_owned() };
            if !last {
                queue.paste = Some((paste, part + 1, later.to_owned()));
            }
            return Some(request);
        }
        Some(match queue.input.pop_front()? {
            Input::Key { key, modifiers } => Request::TerminalKey { handle, key, modifiers },
            Input::Text(text) => Request::TerminalText { handle, text },
            Input::Paste(text) => {
                self.next_paste += 1;
                queue.paste = Some((self.next_paste, 0, text));
                return self.take(handle);
            }
            Input::Mouse { size_seq, kind, button, row, col, modifiers } => {
                Request::TerminalMouse { handle, size_seq, kind, button, row, col, modifiers }
            }
            Input::Size { rows, cols, cell_w, cell_h, claim } => {
                self.size_seq += 1;
                Request::TerminalSize {
                    handle,
                    seq: self.size_seq,
                    rows,
                    cols,
                    cell_w,
                    cell_h,
                    claim,
                }
            }
        })
    }
}

/// Of the panes showing one terminal, the one whose size counts: the most
/// recently focused, else the most recently shown. `panes`: (pane, when it
/// was last focused, when it was first shown).
pub fn elect<P: Copy>(panes: &[(P, Option<u64>, u64)]) -> Option<P> {
    panes
        .iter()
        .max_by_key(|(_, focused, shown)| (focused.is_some(), focused.unwrap_or(0), *shown))
        .map(|(pane, _, _)| *pane)
}

#[cfg(test)]
#[path = "terminals_tests.rs"]
mod tests;
