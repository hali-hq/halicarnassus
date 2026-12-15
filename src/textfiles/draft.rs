//! The text of a file being edited: a draft (see `docs/design/file-editing.md`).
//!
//! A draft holds the text in a rope, lines split on `\n` only. A `\r` before
//! the `\n` is part of the line ending: positions ([`Pos`]) never point
//! inside a line ending, so no move or delete splits `\r\n`. Undo keeps whole
//! rope snapshots (a clone shares its nodes, so one costs only what changed).
//! Each edit group gets a new state id; the draft is dirty while its state
//! isn't the one on disk.
//!
//! This file is plain data and text work, with no GPUI: `super::drafts`
//! keeps the drafts and runs their loads, saves and disk checks.

use std::{
    borrow::Cow,
    collections::VecDeque,
    io::{self, BufReader, Read},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use ropey::Rope;
use serde::{Deserialize, Serialize};
use unicode_segmentation::GraphemeCursor;

use super::disk::Stamp;

/// The biggest file that can be edited: 500 MB. Its draft takes about 1.14
/// times that in memory.
pub const MAX_BYTES: u64 = 500 * 1024 * 1024;
/// The longest line a file can have to be edited, without its line break.
pub const MAX_LINE: u64 = 16 * 1024;
/// How far a file is looked at to tell whether it's binary (as
/// `TextFile::open` does).
const SNIFF: usize = 8 << 10;
/// How much of the file is read at a time while loading.
const READ_BUFFER: usize = 64 << 10;
const MAX_UNDO: usize = 200;
/// Typing merges into one undo step until a pause this long.
const MERGE_PAUSE: Duration = Duration::from_secs(1);

pub const TOO_BIG: &str = "it's over 500 MB";
pub const BINARY: &str = "it's binary";
pub const NOT_UTF8: &str = "it isn't UTF-8";
pub const LONG_LINE: &str = "a line is longer than 16 KB";

/// A new state id, never used before in this run.
pub fn new_state() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A place in the text: a line and a byte offset into it (before its line
/// ending, on a character boundary).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Pos {
    pub line: usize,
    pub byte: usize,
}

impl Pos {
    pub fn new(line: usize, byte: usize) -> Pos {
        Pos { line, byte }
    }
}

/// The selection: from the anchor to the head, where the caret is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
}

impl Sel {
    pub fn caret(at: Pos) -> Sel {
        Sel { anchor: at, head: at }
    }

    /// Its start and end, in order.
    pub fn range(self) -> (Pos, Pos) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// What an edit is, for merging undo steps: edits of one kind in a row
/// merge (except `Other`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Typing,
    DeleteBack,
    DeleteForward,
    /// An IME composition: its updates merge however slow they come.
    Compose,
    Other,
}

/// Where a key moves the caret within the text (up and down go by rows,
/// which the view knows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    Top,
    Bottom,
}

/// What happened to the file on disk while the draft had changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDisk {
    Changed,
    Deleted,
}

struct Snapshot {
    rope: Rope,
    sel: Sel,
    state: u64,
    /// The first line the step after it changed.
    first: usize,
}

pub struct Draft {
    pub rope: Rope,
    pub sel: Sel,
    /// The id of the current text.
    pub state: u64,
    /// The id of the text on disk; none when nothing matches it.
    pub saved: Option<u64>,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    /// The kind and time of the last edit, while the next can merge with it.
    merge: Option<(Kind, Instant)>,
    /// The file's first line ending, "\n" if none.
    pub line_ending: &'static str,
    /// "\t" if the first indented line starts with one, else 4 spaces.
    pub indent: &'static str,
    /// What the draft was loaded from or last saved as.
    pub disk: Stamp,
    /// A change on disk the user chose to keep their text over.
    pub seen: Option<Stamp>,
    /// A change on disk the user hasn't decided about, and its stamp.
    pub changed_on_disk: Option<(OnDisk, Stamp)>,
    pub saving: bool,
    /// ⌘S again while saving: save once more afterwards.
    pub save_again: bool,
    /// Why the last save failed.
    pub error: Option<String>,
}

/// Read `path` for editing: at most [`MAX_BYTES`], UTF-8, not binary, no
/// line over [`MAX_LINE`]. Meant for a background thread.
pub fn load(path: &Path) -> Result<Draft, String> {
    let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let meta = file.metadata().map_err(|err| err.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err(TOO_BIG.into());
    }
    let rope = read(file, MAX_BYTES)?;
    Ok(Draft::from_rope(rope, Stamp::of(&meta)))
}

/// `why` is about the file's content (it can't be edited), not a read
/// that failed.
pub fn refusal(why: &str) -> bool {
    [TOO_BIG, BINARY, NOT_UTF8, LONG_LINE].contains(&why)
}

/// The text `reader` gives, straight into a rope (the file isn't held twice),
/// if it can be edited: at most `max` bytes, not binary, UTF-8, no line over
/// [`MAX_LINE`].
fn read(reader: impl Read, max: u64) -> Result<Rope, String> {
    let mut reader = reader.take(max + 1);
    let mut head = Vec::with_capacity(SNIFF);
    (&mut reader).take(SNIFF as u64).read_to_end(&mut head).map_err(|err| err.to_string())?;
    if head.contains(&0) {
        return Err(BINARY.into());
    }
    let built = Rope::from_reader(BufReader::with_capacity(
        READ_BUFFER,
        head.as_slice().chain(&mut reader),
    ));
    let rope = match built {
        Ok(rope) => rope,
        // Cut off at `max`, maybe inside a character.
        Err(_) if reader.limit() == 0 => return Err(TOO_BIG.into()),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => return Err(NOT_UTF8.into()),
        Err(err) => return Err(err.to_string()),
    };
    if rope.len_bytes() as u64 > max {
        return Err(TOO_BIG.into());
    }
    if longest_line(&rope) > MAX_LINE {
        return Err(LONG_LINE.into());
    }
    Ok(rope)
}

/// The longest line's length in bytes, without its line ending.
fn longest_line(rope: &Rope) -> u64 {
    let (mut at, mut start, mut last, mut longest) = (0, 0, 0, 0);
    // The \r of a CRLF ending isn't part of the line.
    let length = |end: usize, from: usize, before: u8| {
        (end - from - usize::from(end > from && before == b'\r')) as u64
    };
    for chunk in rope.chunks().map(str::as_bytes) {
        for pos in memchr::memchr_iter(b'\n', chunk) {
            let before = if pos > 0 { chunk[pos - 1] } else { last };
            longest = longest.max(length(at + pos, start, before));
            start = at + pos + 1;
        }
        last = chunk.last().copied().unwrap_or(last);
        at += chunk.len();
    }
    longest.max(length(at, start, last))
}

/// A line without its line ending.
pub(super) fn content(line: Cow<'_, str>) -> Cow<'_, str> {
    fn strip(s: &str) -> &str {
        s.strip_suffix('\n').map_or(s, |l| l.strip_suffix('\r').unwrap_or(l))
    }
    match line {
        Cow::Borrowed(s) => Cow::Borrowed(strip(s)),
        Cow::Owned(mut s) => {
            s.truncate(strip(&s).len());
            Cow::Owned(s)
        }
    }
}

/// Which sort of character `c` is, for word moves.
fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

impl Draft {
    pub fn new(text: &str, disk: Stamp) -> Draft {
        Draft::from_rope(Rope::from_str(text), disk)
    }

    pub fn from_rope(rope: Rope, disk: Stamp) -> Draft {
        let first = rope.line(0);
        let n = first.len_bytes();
        let crlf = n >= 2 && first.byte(n - 2) == b'\r' && first.byte(n - 1) == b'\n';
        let line_ending = if crlf { "\r\n" } else { "\n" };
        let indented =
            rope.lines().find_map(|l| l.bytes().next().filter(|b| matches!(b, b' ' | b'\t')));
        let indent = if indented == Some(b'\t') { "\t" } else { "    " };
        let state = new_state();
        Draft {
            rope,
            sel: Sel::default(),
            state,
            saved: Some(state),
            undo: VecDeque::new(),
            redo: Vec::new(),
            merge: None,
            line_ending,
            indent,
            disk,
            seen: None,
            changed_on_disk: None,
            saving: false,
            save_again: false,
            error: None,
        }
    }

    pub fn dirty(&self) -> bool {
        Some(self.state) != self.saved
    }

    pub fn lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Line `line`'s text, without its line ending.
    pub fn line(&self, line: usize) -> Cow<'_, str> {
        if line >= self.lines() {
            return Cow::Borrowed("");
        }
        content(self.rope.line(line).into())
    }

    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.lines() {
            return 0;
        }
        let slice = self.rope.line(line);
        let mut len = slice.len_bytes();
        for &end in b"\n\r" {
            if len > 0 && slice.byte(len - 1) == end {
                len -= 1;
            } else {
                break;
            }
        }
        len
    }

    /// The character index of `at`.
    pub fn char_at(&self, at: Pos) -> usize {
        let line = at.line.min(self.lines() - 1);
        let byte = self.rope.line_to_byte(line) + at.byte.min(self.line_len(line));
        self.rope.byte_to_char(byte)
    }

    /// The position of character index `at` (never inside a line ending).
    fn pos_at(&self, at: usize) -> Pos {
        let at = at.min(self.rope.len_chars());
        let line = self.rope.char_to_line(at);
        let byte = self.rope.char_to_byte(at) - self.rope.line_to_byte(line);
        Pos { line, byte: byte.min(self.line_len(line)) }
    }

    /// `at` moved onto the text: a line that exists, a byte on a character
    /// boundary at or before it.
    pub fn clamp(&self, at: Pos) -> Pos {
        self.pos_at(self.char_at(at))
    }

    /// The text from `from` to `to`.
    pub fn text(&self, from: Pos, to: Pos) -> String {
        self.rope.slice(self.char_at(from)..self.char_at(to)).to_string()
    }

    /// Replace `from..to` with `text` as an edit of `kind` at `now`; the
    /// caret goes after it. Returns the first line it changed.
    pub fn replace(&mut self, from: Pos, to: Pos, text: &str, kind: Kind, now: Instant) -> usize {
        let (a, b) = (self.char_at(from.min(to)), self.char_at(from.max(to)));
        let first = self.pos_at(a).line;
        self.begin(kind, first, now);
        self.rope.remove(a..b);
        self.rope.insert(a, text);
        self.sel = Sel::caret(self.pos_at(a + text.chars().count()));
        first
    }

    /// Start an edit: merge it into the last step, or start a step with a
    /// new state id.
    fn begin(&mut self, kind: Kind, first: usize, now: Instant) {
        let merges = self.merge.is_some_and(|(last, at)| {
            last == kind
                && kind != Kind::Other
                && (kind == Kind::Compose || now.saturating_duration_since(at) < MERGE_PAUSE)
        });
        match self.undo.back_mut() {
            Some(step) if merges => step.first = step.first.min(first),
            _ => {
                self.undo.push_back(Snapshot {
                    rope: self.rope.clone(),
                    sel: self.sel,
                    state: self.state,
                    first,
                });
                if self.undo.len() > MAX_UNDO {
                    self.undo.pop_front();
                }
                self.state = new_state();
            }
        }
        self.redo.clear();
        self.merge = Some((kind, now));
    }

    /// The next edit starts a step of its own (the caret moved, a
    /// composition ended, a save started).
    pub fn break_merge(&mut self) {
        self.merge = None;
    }

    /// Type `text` over the selection. Returns the first line changed.
    pub fn insert(&mut self, text: &str, kind: Kind, now: Instant) -> usize {
        let (from, to) = self.sel.range();
        self.replace(from, to, text, kind, now)
    }

    /// Paste `text`, its line breaks made the file's.
    pub fn paste(&mut self, text: &str, now: Instant) -> usize {
        let text = text.replace("\r\n", "\n");
        let text =
            if self.line_ending == "\n" { text } else { text.replace('\n', self.line_ending) };
        self.insert(&text, Kind::Other, now)
    }

    /// Delete the selection, or from the caret to where `motion` goes.
    /// Returns the first line changed, if anything was deleted.
    pub fn delete(&mut self, motion: Motion, now: Instant) -> Option<usize> {
        let (from, to, kind) = if self.sel.is_empty() {
            let head = self.sel.head;
            let to = self.moved(head, motion);
            let back =
                matches!(motion, Motion::Left | Motion::WordLeft | Motion::LineStart | Motion::Top);
            (head.min(to), head.max(to), if back { Kind::DeleteBack } else { Kind::DeleteForward })
        } else {
            let (from, to) = self.sel.range();
            (from, to, Kind::Other)
        };
        (from != to).then(|| self.replace(from, to, "", kind, now))
    }

    /// Put the caret at `to`, extending the selection (`select`) or not.
    pub fn move_to(&mut self, to: Pos, select: bool) {
        let to = self.clamp(to);
        self.sel = if select { Sel { anchor: self.sel.anchor, head: to } } else { Sel::caret(to) };
        self.break_merge();
    }

    pub fn select_all(&mut self) {
        let end = self.moved(Pos::default(), Motion::Bottom);
        self.sel = Sel { anchor: Pos::default(), head: end };
        self.break_merge();
    }

    /// Where `motion` takes the caret from `from`.
    pub fn moved(&self, from: Pos, motion: Motion) -> Pos {
        let from = self.clamp(from);
        let len = self.line_len(from.line);
        let last = self.lines() - 1;
        let at = |byte| Pos::new(from.line, byte);
        match motion {
            Motion::Left | Motion::WordLeft if from.byte == 0 => {
                if from.line == 0 {
                    from
                } else {
                    Pos::new(from.line - 1, self.line_len(from.line - 1))
                }
            }
            Motion::Right | Motion::WordRight if from.byte == len => {
                if from.line == last {
                    from
                } else {
                    Pos::new(from.line + 1, 0)
                }
            }
            Motion::Left | Motion::Right => {
                let line = self.line(from.line);
                let mut cursor = GraphemeCursor::new(from.byte, line.len(), true);
                let next = if motion == Motion::Left {
                    cursor.prev_boundary(&line, 0)
                } else {
                    cursor.next_boundary(&line, 0)
                };
                at(next.ok().flatten().unwrap_or(from.byte))
            }
            Motion::WordLeft => {
                let line = self.line(from.line);
                let (before, _) = line.split_at_checked(from.byte).unwrap_or((&line, ""));
                let mut chars =
                    before.char_indices().rev().skip_while(|(_, c)| class(*c) == 0).peekable();
                let Some(&(mut start, c)) = chars.peek() else { return at(0) };
                for (i, d) in chars {
                    if class(d) != class(c) {
                        break;
                    }
                    start = i;
                }
                at(start)
            }
            Motion::WordRight => {
                let line = self.line(from.line);
                let (_, rest) = line.split_at_checked(from.byte).unwrap_or((&line, ""));
                let mut chars = rest.char_indices().skip_while(|(_, c)| class(*c) == 0).peekable();
                let Some(&(_, c)) = chars.peek() else { return at(len) };
                let end = chars.find(|(_, d)| class(*d) != class(c)).map_or(rest.len(), |(i, _)| i);
                at(from.byte + end)
            }
            Motion::LineStart => at(0),
            Motion::LineEnd => at(len),
            Motion::Top => Pos::default(),
            Motion::Bottom => Pos::new(last, self.line_len(last)),
        }
    }

    /// The word (or run of spaces or punctuation) at `at`, selected.
    pub fn word_at(&self, at: Pos) -> Sel {
        let at = self.clamp(at);
        let line = self.line(at.line);
        let (before, after) = line.split_at_checked(at.byte).unwrap_or((&line, ""));
        let Some(c) = after.chars().next().or_else(|| before.chars().next_back()) else {
            return Sel::caret(at);
        };
        let same = |d: &char| class(*d) == class(c);
        let start =
            at.byte - before.chars().rev().take_while(same).map(char::len_utf8).sum::<usize>();
        let end = at.byte + after.chars().take_while(same).map(char::len_utf8).sum::<usize>();
        Sel { anchor: Pos::new(at.line, start), head: Pos::new(at.line, end) }
    }

    /// Undo the last step; the first line it changed.
    pub fn undo(&mut self) -> Option<usize> {
        let step = self.undo.pop_back()?;
        let first = step.first;
        let current = self.restore(step);
        self.redo.push(current);
        Some(first)
    }

    pub fn redo(&mut self) -> Option<usize> {
        let step = self.redo.pop()?;
        let first = step.first;
        let current = self.restore(step);
        self.undo.push_back(current);
        Some(first)
    }

    /// Go back to `step`; what was current, as a step.
    fn restore(&mut self, step: Snapshot) -> Snapshot {
        self.merge = None;
        Snapshot {
            rope: std::mem::replace(&mut self.rope, step.rope),
            sel: std::mem::replace(&mut self.sel, step.sel),
            state: std::mem::replace(&mut self.state, step.state),
            first: step.first,
        }
    }

    /// The document offset of `at` in UTF-16 code units (for the IME).
    pub fn to_utf16(&self, at: Pos) -> usize {
        self.rope.char_to_utf16_cu(self.char_at(at))
    }

    pub fn at_utf16(&self, at: usize) -> Pos {
        self.pos_at(self.rope.utf16_cu_to_char(at.min(self.rope.len_utf16_cu())))
    }

    /// A save starts from here: the next edit is a step of its own.
    pub fn start_save(&mut self) -> (Rope, u64) {
        self.break_merge();
        (self.rope.clone(), self.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(text: &str) -> Draft {
        Draft::new(text, Stamp::MISSING)
    }

    fn text(d: &Draft) -> String {
        d.rope.to_string()
    }

    fn read_bytes(bytes: &[u8], max: u64) -> Result<String, String> {
        read(bytes, max).map(|rope| rope.to_string())
    }

    #[test]
    fn edits_up_to_the_limits_and_no_further() {
        const MAX: u64 = 1 << 20;
        let mut big = vec![b'a'; usize::try_from(MAX).unwrap()];
        for i in (0..big.len()).step_by(1000) {
            big[i] = b'\n';
        }
        assert_eq!(read_bytes(&big, MAX).unwrap().len(), big.len(), "exactly the limit");
        big.push(b'a');
        assert_eq!(read_bytes(&big, MAX).unwrap_err(), TOO_BIG);
        // Cut off at the limit inside a character: too big, not "not UTF-8".
        big.truncate(big.len() - 1);
        big.extend("é".as_bytes());
        assert_eq!(read_bytes(&big, MAX).unwrap_err(), TOO_BIG);
        let line = "x".repeat(usize::try_from(MAX_LINE).unwrap());
        assert!(read_bytes(format!("a\n{line}\nb").as_bytes(), MAX).is_ok(), "a 16 KiB line");
        assert_eq!(read_bytes(format!("a\n{line}x\nb").as_bytes(), MAX).unwrap_err(), LONG_LINE);
        // The last line, without a line break, counts too.
        assert_eq!(read_bytes(format!("a\n{line}x").as_bytes(), MAX).unwrap_err(), LONG_LINE);
        // The \r of a CRLF ending doesn't count, wherever the rope's chunks
        // split the text.
        for pad in 0..2100 {
            let pad = "p".repeat(pad);
            let text = format!("{pad}\r\n{line}\r\nb");
            assert_eq!(read_bytes(text.as_bytes(), MAX), Ok(text), "{} bytes before", pad.len());
        }
        assert_eq!(read_bytes(format!("a\r\n{line}x\r\n").as_bytes(), MAX).unwrap_err(), LONG_LINE);
        assert!(refusal(LONG_LINE) && !refusal("No such file or directory (os error 2)"));
        assert_eq!(read_bytes(b"a\0b", MAX).unwrap_err(), BINARY);
        assert_eq!(read_bytes(b"caf\xe9", MAX).unwrap_err(), NOT_UTF8);
        assert_eq!(read_bytes(b"ab\xc3", MAX).unwrap_err(), NOT_UTF8, "a character cut by the end");
        // A bad byte past the part looked at for binary.
        let mut late = vec![b'a'; SNIFF * 3];
        late.push(0xff);
        assert_eq!(read_bytes(&late, MAX).unwrap_err(), NOT_UTF8);
        assert_eq!(read_bytes(b"", MAX).unwrap(), "");
    }

    #[test]
    fn loads_a_file_and_refuses_one_over_the_limit_without_reading_it() {
        let dir = std::env::temp_dir().join(format!("hal-draft-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, "\tone\r\ntwo\r\n").unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            (text(&loaded).as_str(), loaded.line_ending, loaded.indent),
            ("\tone\r\ntwo\r\n", "\r\n", "\t")
        );
        // Sparse: no disk space used, and nothing read.
        std::fs::File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(load(&path).err().as_deref(), Some(TOO_BIG));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_saved_state_through_undo_redo_and_typing() {
        let t0 = Instant::now();
        let mut d = draft("one\n");
        assert!(!d.dirty());
        d.move_to(Pos::new(0, 3), false);
        d.insert("!", Kind::Typing, t0);
        assert!(d.dirty());
        d.undo();
        assert!(!d.dirty(), "undone back to the saved text");
        d.redo();
        assert!(d.dirty());
        // Saved here: clean; undo makes it dirty, and typing then too.
        let (_, state) = d.start_save();
        d.saved = Some(state);
        assert!(!d.dirty());
        d.undo();
        assert!(d.dirty());
        d.insert("?", Kind::Typing, t0);
        assert!(d.dirty());
        assert_eq!(d.redo(), None, "typing drops what could be redone");
        assert_eq!(text(&d), "one?\n");
    }

    #[test]
    fn typing_during_a_save_stays_dirty() {
        let t0 = Instant::now();
        let mut d = draft("");
        d.insert("a", Kind::Typing, t0);
        let (rope, state) = d.start_save();
        // Within a second of the last key, but the save broke the merge.
        d.insert("b", Kind::Typing, t0);
        d.saved = Some(state);
        assert!(d.dirty());
        assert_eq!((rope.to_string(), text(&d)), ("a".into(), "ab".into()));
        d.undo();
        assert!(!d.dirty(), "back to what was saved");
    }

    #[test]
    fn typing_merges_until_a_break() {
        let t0 = Instant::now();
        let soon = t0 + Duration::from_millis(500);
        let mut d = draft("");
        d.insert("a", Kind::Typing, t0);
        d.insert("b", Kind::Typing, soon);
        d.undo();
        assert_eq!(text(&d), "", "one step");
        // A pause of a second.
        let mut d = draft("");
        d.insert("a", Kind::Typing, t0);
        d.insert("b", Kind::Typing, t0 + MERGE_PAUSE);
        d.undo();
        assert_eq!(text(&d), "a");
        // A caret move.
        let mut d = draft("");
        d.insert("a", Kind::Typing, t0);
        d.move_to(Pos::new(0, 0), false);
        d.insert("b", Kind::Typing, soon);
        d.undo();
        assert_eq!(text(&d), "a");
        // Another kind of edit.
        let mut d = draft("");
        d.insert("ab", Kind::Typing, t0);
        d.delete(Motion::Left, soon);
        d.undo();
        assert_eq!(text(&d), "ab");
        // A composition merges however slow, and stops when broken.
        let mut d = draft("");
        d.insert("x", Kind::Compose, t0);
        d.replace(Pos::new(0, 0), Pos::new(0, 1), "y", Kind::Compose, t0 + Duration::from_secs(9));
        d.break_merge();
        d.insert("z", Kind::Compose, t0 + Duration::from_secs(9));
        d.undo();
        assert_eq!(text(&d), "y");
        d.undo();
        assert_eq!(text(&d), "");
    }

    #[test]
    fn keeps_at_most_200_steps() {
        let t0 = Instant::now();
        let mut d = draft("");
        for _ in 0..=MAX_UNDO {
            d.insert("a", Kind::Other, t0);
        }
        let mut undone = 0;
        while d.undo().is_some() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO);
        assert_eq!(text(&d), "a");
        assert!(d.dirty(), "the saved step was trimmed: nothing matches it");
    }

    #[test]
    fn crlf_is_one_line_ending() {
        let t0 = Instant::now();
        let mut d = draft("ab\r\ncd\r\n");
        assert_eq!((d.line_ending, d.lines()), ("\r\n", 3));
        assert_eq!((d.line(0).as_ref(), d.line_len(0)), ("ab", 2));
        assert_eq!(d.moved(Pos::new(0, 2), Motion::Right), Pos::new(1, 0));
        assert_eq!(d.moved(Pos::new(1, 0), Motion::Left), Pos::new(0, 2));
        // A position inside the line ending is pulled before it.
        assert_eq!(d.clamp(Pos::new(0, 3)), Pos::new(0, 2));
        d.move_to(Pos::new(0, 2), false);
        d.delete(Motion::Right, t0);
        assert_eq!(text(&d), "abcd\r\n");
        d.insert(d.line_ending, Kind::Typing, t0);
        assert_eq!(text(&d), "ab\r\ncd\r\n");
        d.delete(Motion::Left, t0 + MERGE_PAUSE);
        assert_eq!(text(&d), "abcd\r\n");
        // Pasted line breaks become the file's.
        d.paste("x\ny\r\nz", t0);
        assert_eq!(text(&d), "abx\r\ny\r\nzcd\r\n");
    }

    #[test]
    fn odd_line_endings() {
        // A lone CR is text.
        let d = draft("a\rb\nc");
        assert_eq!((d.line(0).as_ref(), d.line_ending), ("a\rb", "\n"));
        // No final line break; an empty file; mixed endings.
        assert_eq!((d.lines(), d.line(1).as_ref()), (2, "c"));
        let empty = draft("");
        assert_eq!((empty.lines(), empty.line(0).as_ref()), (1, ""));
        assert_eq!(empty.moved(Pos::default(), Motion::Right), Pos::default());
        assert_eq!(empty.moved(Pos::default(), Motion::Bottom), Pos::default());
        let mixed = draft("a\r\nb\nc\r\n");
        assert_eq!(
            (mixed.line_ending, mixed.line(1).as_ref(), mixed.line(2).as_ref()),
            ("\r\n", "b", "c")
        );
        assert_eq!(draft("x\n\tindented\n").indent, "\t");
        assert_eq!(draft("x\n  two\n\ttab\n").indent, "    ");
    }

    #[test]
    fn moves_by_grapheme_and_word() {
        let d = draft("e\u{301}x foo_bar, baz");
        assert_eq!(d.moved(Pos::new(0, 0), Motion::Right), Pos::new(0, 3), "e and its accent");
        assert_eq!(d.moved(Pos::new(0, 3), Motion::Left), Pos::new(0, 0));
        assert_eq!(d.moved(Pos::new(0, 4), Motion::WordRight), Pos::new(0, 12));
        assert_eq!(d.moved(Pos::new(0, 12), Motion::WordRight), Pos::new(0, 13));
        assert_eq!(d.moved(Pos::new(0, 17), Motion::WordLeft), Pos::new(0, 14));
        assert_eq!(d.moved(Pos::new(0, 14), Motion::WordLeft), Pos::new(0, 12));
        let w = d.word_at(Pos::new(0, 7));
        assert_eq!(d.text(w.anchor, w.head), "foo_bar");
    }

    #[test]
    fn utf16_offsets_count_emoji_twice() {
        let mut d = draft("a😀b\n\tc");
        assert_eq!(d.to_utf16(Pos::new(0, 5)), 3, "after the emoji");
        assert_eq!(d.at_utf16(3), Pos::new(0, 5));
        assert_eq!(d.to_utf16(Pos::new(1, 1)), 6, "after the tab");
        assert_eq!(d.at_utf16(6), Pos::new(1, 1));
        // A composition after the tab: marked text replaced as it grows.
        let t0 = Instant::now();
        d.move_to(Pos::new(1, 1), false);
        d.insert("に", Kind::Compose, t0);
        d.replace(Pos::new(1, 1), d.sel.head, "日本", Kind::Compose, t0);
        assert_eq!(d.line(1).as_ref(), "\t日本c");
        assert_eq!(d.to_utf16(d.sel.head), 8);
        d.undo();
        assert_eq!(d.line(1).as_ref(), "\tc", "one composition, one step");
    }

    #[test]
    fn copies_a_large_selection_whole() {
        let big = "0123456789\n".repeat(400_000);
        let mut d = draft(&big);
        d.select_all();
        let (from, to) = d.sel.range();
        assert_eq!(d.text(from, to).len(), big.len());
        d.insert("", Kind::Other, Instant::now());
        assert_eq!(text(&d), "");
    }
}
