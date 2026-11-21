//! A process's output: a byte ring buffer addressed by absolute offsets, and
//! a light scanner for window titles (OSC 0/2) in PTY output.

use std::collections::VecDeque;

/// Keeps the last `cap` bytes of a stream. Offsets count every byte ever
/// pushed, so readers can tell when they've fallen behind.
pub struct Ring {
    buf: VecDeque<u8>,
    /// Absolute offset of `buf[0]`.
    start: u64,
    cap: usize,
}

impl Ring {
    pub fn new(cap: usize) -> Self {
        Ring {
            buf: VecDeque::new(),
            start: 0,
            cap: cap.max(1),
        }
    }

    /// Start over at absolute offset `start` with `data` (a ring saved by an
    /// earlier build of the app; see `crate::handoff`).
    pub fn restore(&mut self, start: u64, data: &[u8]) {
        self.buf.clear();
        self.start = start;
        self.push(data);
    }

    /// Absolute offset just past the newest byte.
    pub fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    pub fn push(&mut self, data: &[u8]) {
        if data.len() >= self.cap {
            // Only the tail of `data` survives.
            let skip = data.len() - self.cap;
            self.start = self.end() + skip as u64;
            self.buf.clear();
            self.buf.extend(&data[skip..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.start += overflow as u64;
        }
        self.buf.extend(data);
    }

    /// Up to `max` bytes from `offset` on: (data, start, end). `start` is
    /// past `offset` if those bytes were dropped; reading past the end gives
    /// nothing at the end.
    pub fn read(&self, offset: u64, max: usize) -> (Vec<u8>, u64, u64) {
        let end = self.end();
        let from = offset.clamp(self.start, end);
        let to = end.min(from.saturating_add(max as u64));
        let (a, b) = ((from - self.start) as usize, (to - self.start) as usize);
        (self.buf.range(a..b).copied().collect(), from, to)
    }
}

/// Finds `ESC ] 0;title BEL` / `ESC ] 2;title ESC \` in a byte stream, across
/// chunk boundaries. Not a VT parser: just enough for titles.
#[derive(Default)]
pub struct TitleScanner {
    state: State,
    osc: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum State {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
}

/// OSC strings longer than this aren't titles; stop collecting.
const MAX_OSC: usize = 4096;

impl TitleScanner {
    /// Feed bytes; returns the last title set in them, if any.
    pub fn feed(&mut self, data: &[u8]) -> Option<String> {
        let mut title = None;
        for &b in data {
            self.state = match (self.state, b) {
                (State::Ground, 0x1b) => State::Esc,
                (State::Ground, _) => State::Ground,
                (State::Esc, b']') => {
                    self.osc.clear();
                    State::Osc
                }
                (State::Esc, 0x1b) => State::Esc,
                (State::Esc, _) => State::Ground,
                (State::Osc, 0x07) => {
                    title = self.finish().or(title);
                    State::Ground
                }
                (State::Osc, 0x1b) => State::OscEsc,
                (State::Osc, 0x18 | 0x1a) => State::Ground, // CAN/SUB abort
                (State::Osc, b) => {
                    if self.osc.len() < MAX_OSC {
                        self.osc.push(b);
                    }
                    State::Osc
                }
                (State::OscEsc, b'\\') => {
                    title = self.finish().or(title);
                    State::Ground
                }
                // ESC inside an OSC that isn't ST: the OSC is cut short and
                // this ESC starts something new.
                (State::OscEsc, b']') => {
                    self.osc.clear();
                    State::Osc
                }
                (State::OscEsc, _) => State::Ground,
            };
        }
        title
    }

    fn finish(&mut self) -> Option<String> {
        let osc = std::mem::take(&mut self.osc);
        if osc.len() >= MAX_OSC {
            return None;
        }
        let text = String::from_utf8_lossy(&osc);
        let (code, rest) = text.split_once(';')?;
        matches!(code, "0" | "2").then(|| rest.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_reads_by_absolute_offset() {
        let mut ring = Ring::new(8);
        ring.push(b"hello");
        assert_eq!(ring.read(0, 100), (b"hello".to_vec(), 0, 5));
        assert_eq!(ring.read(2, 2), (b"ll".to_vec(), 2, 4));
        assert_eq!(ring.read(5, 10), (Vec::new(), 5, 5));
        assert_eq!(ring.read(99, 10), (Vec::new(), 5, 5));
    }

    #[test]
    fn ring_restore_keeps_absolute_offsets() {
        let mut ring = Ring::new(8);
        ring.restore(100, b"abc");
        assert_eq!(ring.end(), 103);
        assert_eq!(ring.read(0, 100), (b"abc".to_vec(), 100, 103));
        ring.push(b"de");
        assert_eq!(ring.read(102, 100), (b"cde".to_vec(), 102, 105));
    }

    #[test]
    fn ring_drops_oldest_and_reports_it() {
        let mut ring = Ring::new(8);
        ring.push(b"hello");
        ring.push(b"world!");
        assert_eq!(ring.end(), 11);
        // "hel" is gone: the read starts later than asked.
        assert_eq!(ring.read(0, 100), (b"loworld!".to_vec(), 3, 11));
        assert_eq!(ring.read(9, 100), (b"d!".to_vec(), 9, 11));
    }

    #[test]
    fn ring_keeps_tail_of_huge_push() {
        let mut ring = Ring::new(4);
        ring.push(b"ab");
        ring.push(b"0123456789");
        assert_eq!(ring.end(), 12);
        assert_eq!(ring.read(0, 100), (b"6789".to_vec(), 8, 12));
        ring.push(b"x");
        assert_eq!(ring.read(0, 100), (b"789x".to_vec(), 9, 13));
    }

    #[test]
    fn titles_from_osc_0_and_2() {
        let mut s = TitleScanner::default();
        assert_eq!(s.feed(b"abc\x1b]0;first\x07def"), Some("first".into()));
        assert_eq!(s.feed(b"\x1b]2;second\x1b\\"), Some("second".into()));
        // OSC 1 (icon name) and others aren't titles.
        assert_eq!(s.feed(b"\x1b]1;icon\x07\x1b]7;file:///tmp\x07"), None);
        // Other escape sequences pass through.
        assert_eq!(s.feed(b"\x1b[31mred\x1b[0m"), None);
    }

    #[test]
    fn titles_across_chunks() {
        let mut s = TitleScanner::default();
        assert_eq!(s.feed(b"\x1b"), None);
        assert_eq!(s.feed(b"]0;sp"), None);
        assert_eq!(s.feed(b"lit \xc3"), None);
        assert_eq!(s.feed(b"\xa9\x1b"), None);
        assert_eq!(s.feed(b"\\"), Some("split é".into()));
    }
}
