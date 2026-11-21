//! The emulator state for one terminal: alacritty's `Term` (grid, scrollback,
//! modes, selection), the VT parser, and how far into the process's output
//! it has read. No GPUI here, so it's unit-testable.

use std::{cell::RefCell, rc::Rc};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::Dimensions,
    term::Config,
    vte::ansi::Processor,
};

use super::colors;

/// Grid size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermSize {
    pub rows: u16,
    pub cols: u16,
}

impl Dimensions for TermSize {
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

/// Collects the terminal's events; drained after each `feed`.
#[derive(Clone, Default)]
pub struct Listener(Rc<RefCell<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

pub struct TermState {
    pub term: Term<Listener>,
    parser: Processor,
    events: Listener,
    /// Absolute offset in the process's output just past what's been fed.
    pub offset: u64,
    pub size: TermSize,
    /// Cell size in whole pixels (for text-area size reports).
    pub cell_px: (u16, u16),
    /// The title set with OSC 0/2.
    pub title: Option<String>,
    /// Text the program asked to put on the clipboard (OSC 52), to apply.
    pub clipboard: Option<String>,
}

impl TermState {
    pub fn new(size: TermSize) -> Self {
        let events = Listener::default();
        let config = Config {
            scrolling_history: 10_000,
            ..Config::default()
        };
        TermState {
            term: Term::new(config, &size, events.clone()),
            parser: Processor::new(),
            events,
            offset: 0,
            size,
            cell_px: (8, 16),
            title: None,
            clipboard: None,
        }
    }

    /// Parse `bytes`. Returns what the terminal answers back to the program
    /// (cursor position reports, device attributes, color queries…), which
    /// the caller writes to the process.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.term, bytes);
        self.drain_events()
    }

    /// Feed a chunk read at `start..end` of the output stream.
    pub fn feed_chunk(&mut self, data: &[u8], end: u64) -> Vec<u8> {
        let reply = self.feed(data);
        self.offset = end;
        reply
    }

    fn drain_events(&mut self) -> Vec<u8> {
        let events = std::mem::take(&mut *self.events.0.borrow_mut());
        let mut reply = Vec::new();
        for event in events {
            match event {
                Event::PtyWrite(text) => reply.extend_from_slice(text.as_bytes()),
                Event::Title(title) => self.title = Some(title),
                Event::ResetTitle => self.title = None,
                Event::ClipboardStore(_, text) => self.clipboard = Some(text),
                Event::ColorRequest(index, format) => {
                    let color = colors::table(index, self.term.colors());
                    reply.extend_from_slice(format(colors::to_rgb(color)).as_bytes());
                }
                Event::TextAreaSizeRequest(format) => {
                    let size = WindowSize {
                        num_lines: self.size.rows,
                        num_cols: self.size.cols,
                        cell_width: self.cell_px.0,
                        cell_height: self.cell_px.1,
                    };
                    reply.extend_from_slice(format(size).as_bytes());
                }
                // Reading the clipboard from a program is refused (it could
                // exfiltrate whatever the user copied).
                Event::ClipboardLoad(..)
                | Event::MouseCursorDirty
                | Event::CursorBlinkingChange
                | Event::Wakeup
                | Event::Bell
                | Event::Exit
                | Event::ChildExit(_) => {}
            }
        }
        reply
    }

    /// Resize the grid (reflowing lines). Returns whether the size changed.
    pub fn resize(&mut self, size: TermSize) -> bool {
        let size = TermSize {
            rows: size.rows.max(1),
            cols: size.cols.max(2),
        };
        if size == self.size {
            return false;
        }
        self.size = size;
        self.term.resize(size);
        true
    }

    /// The visible screen as text, one string per row, trailing spaces
    /// trimmed (for tests and debugging).
    #[cfg(test)]
    pub fn screen_text(&self) -> Vec<String> {
        use alacritty_terminal::index::{Column, Line, Point};
        let grid = self.term.grid();
        (0..self.size.rows as i32)
            .map(|line| {
                let mut row = String::new();
                for col in 0..self.size.cols as usize {
                    let cell = &grid[Point::new(Line(line), Column(col))];
                    if cell
                        .flags
                        .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
                    {
                        continue;
                    }
                    row.push(cell.c);
                }
                row.trim_end().to_owned()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::{
        index::{Column, Line, Point},
        term::{TermMode, cell::Flags},
        vte::ansi::{Color, NamedColor, Rgb},
    };

    use super::*;

    fn term(rows: u16, cols: u16) -> TermState {
        TermState::new(TermSize { rows, cols })
    }

    fn cell(state: &TermState, line: i32, col: usize) -> &alacritty_terminal::term::cell::Cell {
        &state.term.grid()[Point::new(Line(line), Column(col))]
    }

    #[test]
    fn plain_text_and_newlines() {
        let mut t = term(4, 20);
        t.feed(b"hello\r\nworld");
        assert_eq!(t.screen_text(), ["hello", "world", "", ""]);
        let cursor = t.term.grid().cursor.point;
        assert_eq!((cursor.line.0, cursor.column.0), (1, 5));
    }

    #[test]
    fn sgr_colors_and_attributes() {
        let mut t = term(2, 40);
        t.feed(b"\x1b[31mR\x1b[1;32mG\x1b[0m\x1b[38;5;208mI\x1b[38;2;1;2;3mT\x1b[44mB\x1b[0;3;4mU\x1b[7mV");
        assert_eq!(cell(&t, 0, 0).fg, Color::Named(NamedColor::Red));
        assert_eq!(cell(&t, 0, 1).fg, Color::Named(NamedColor::Green));
        assert!(cell(&t, 0, 1).flags.contains(Flags::BOLD));
        assert_eq!(cell(&t, 0, 2).fg, Color::Indexed(208));
        assert!(!cell(&t, 0, 2).flags.contains(Flags::BOLD));
        assert_eq!(cell(&t, 0, 3).fg, Color::Spec(Rgb { r: 1, g: 2, b: 3 }));
        assert_eq!(cell(&t, 0, 4).bg, Color::Named(NamedColor::Blue));
        assert!(cell(&t, 0, 5).flags.contains(Flags::ITALIC | Flags::UNDERLINE));
        assert!(cell(&t, 0, 6).flags.contains(Flags::INVERSE));
    }

    #[test]
    fn cursor_movement_and_erase() {
        let mut t = term(5, 20);
        t.feed(b"aaaaa\r\nbbbbb\r\nccccc");
        // Up two lines, column 3, erase to end of line.
        t.feed(b"\x1b[2A\x1b[3G\x1b[K");
        assert_eq!(t.screen_text()[..3], ["aa", "bbbbb", "ccccc"]);
        // Absolute position (row 2, col 2) and overwrite.
        t.feed(b"\x1b[2;2HX");
        assert_eq!(t.screen_text()[1], "bXbbb");
        // Clear screen.
        t.feed(b"\x1b[2J\x1b[H");
        assert!(t.screen_text().iter().all(|r| r.is_empty()));
    }

    #[test]
    fn osc_titles() {
        let mut t = term(2, 20);
        t.feed(b"\x1b]0;first\x07");
        assert_eq!(t.title.as_deref(), Some("first"));
        t.feed(b"\x1b]2;second\x1b\\");
        assert_eq!(t.title.as_deref(), Some("second"));
    }

    #[test]
    fn wide_chars_take_two_cells() {
        let mut t = term(2, 10);
        t.feed("a漢b🦀c".as_bytes());
        assert_eq!(t.screen_text()[0], "a漢b🦀c");
        assert_eq!(cell(&t, 0, 1).c, '漢');
        assert!(cell(&t, 0, 1).flags.contains(Flags::WIDE_CHAR));
        assert!(cell(&t, 0, 2).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(cell(&t, 0, 3).c, 'b');
        assert_eq!(cell(&t, 0, 4).c, '🦀');
        assert_eq!(cell(&t, 0, 6).c, 'c');
    }

    #[test]
    fn utf8_split_across_chunks() {
        let mut t = term(2, 10);
        let bytes = "é漢".as_bytes();
        for b in bytes {
            t.feed(std::slice::from_ref(b));
        }
        assert_eq!(t.screen_text()[0], "é漢");
    }

    #[test]
    fn modes_and_replies() {
        let mut t = term(4, 20);
        assert!(!t.term.mode().contains(TermMode::APP_CURSOR));
        t.feed(b"\x1b[?1h\x1b[?2004h");
        assert!(t.term.mode().contains(TermMode::APP_CURSOR));
        assert!(t.term.mode().contains(TermMode::BRACKETED_PASTE));
        // Cursor position report.
        t.feed(b"\x1b[3;5H");
        assert_eq!(t.feed(b"\x1b[6n"), b"\x1b[3;5R");
        // Alternate screen.
        t.feed(b"\x1b[?1049h");
        assert!(t.term.mode().contains(TermMode::ALT_SCREEN));
    }

    #[test]
    fn scrollback_and_resize() {
        let mut t = term(3, 10);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(t.screen_text(), ["line8", "line9", ""]);
        assert_eq!(t.term.grid().history_size(), 8);
        assert!(t.resize(TermSize { rows: 5, cols: 10 }));
        assert!(!t.resize(TermSize { rows: 5, cols: 10 }));
        assert_eq!(t.size, TermSize { rows: 5, cols: 10 });
        assert_eq!(t.term.screen_lines(), 5);
        // Growing pulls lines back from history.
        assert_eq!(t.screen_text()[..3], ["line6", "line7", "line8"]);
    }

    #[test]
    fn offsets_track_chunks() {
        let mut t = term(2, 10);
        t.feed_chunk(b"abc", 3);
        t.feed_chunk(b"def", 6);
        assert_eq!(t.offset, 6);
        assert_eq!(t.screen_text()[0], "abcdef");
    }
}
