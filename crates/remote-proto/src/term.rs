//! Interactive terminals on a paired computer ([`crate::Feature::TerminalInput`],
//! [`crate::Feature::TerminalCreate`]).
//!
//! The host runs one emulator per PTY and is the only one: a client draws the
//! host's screen read-only, never parsing the program's output itself. After
//! [`crate::Request::TerminalAttach`] the host sends a full frame (the
//! baseline, `base: None`), then deltas: rows that changed since the frame
//! before, history rows that scrolled off since then, and the metadata (size,
//! modes, cursor, palette). Frames form a chain (`base` names the previous
//! revision sent on the handle), come in self-contained parts of at most
//! [`MAX_PART`] encoded bytes, and are applied whole once the last part is in,
//! then acknowledged ([`crate::Request::TerminalAck`]).
//!
//! Input goes the other way as what the user did (a key, text, a paste, a
//! mouse event), never as bytes: the host encodes it with the modes its
//! emulator has at that moment, so a client a frame behind can't send the
//! wrong encoding.
//!
//! Phones never get any of this: both features are granted only to a device
//! paired as a computer.
//!
//! Once released, any change to what a frame carries, or to a limit here a
//! client checks, needs a new [`crate::Feature`]: a frame a client can't
//! decode closes the connection, and one it refuses makes it attach again.
//! (Until then, both computers run the same build.)

use serde::{Deserialize, Serialize};

use crate::is_false;

// ---------------------------------------------------------------------------
// Limits

/// The most one frame part may be, encoded (its JSON, before it's wrapped
/// in a [`TermFramePart`]).
pub const MAX_PART: usize = 48 * 1024;
/// The most one [`crate::Request::TerminalText`] carries, in bytes.
pub const MAX_TEXT: usize = 4 * 1024;
/// The most one part of a paste carries, in bytes.
pub const MAX_PASTE_PART: usize = 32 * 1024;
/// The most one paste may be, all parts together, in bytes.
pub const MAX_PASTE: usize = 256 * 1024;
/// The most terminals one connection may have attached at once.
pub const MAX_HANDLES: usize = 8;
/// The fewest rows a client's preferred size may have.
pub const MIN_ROWS: u16 = 1;
/// The most rows a client's preferred size may have.
pub const MAX_ROWS: u16 = 200;
/// The fewest columns a client's preferred size may have.
pub const MIN_COLS: u16 = 2;
/// The most columns a client's preferred size may have.
pub const MAX_COLS: u16 = 500;
/// The most text a program's clipboard write (OSC 52) may carry, decoded:
/// a bigger one is dropped whole, never truncated.
pub const MAX_CLIPBOARD: usize = 64 * 1024;
/// The most zero-width characters one cell carries; more are dropped.
pub const MAX_EXTRAS_PER_CELL: usize = 4;
/// The most bytes of zero-width characters one row carries; more are dropped.
pub const MAX_EXTRAS_PER_ROW: usize = 2 * 1024;
/// The longest link target a row's link table carries, in bytes; a longer
/// link is sent as plain text.
pub const MAX_LINK: usize = 2 * 1024;
/// The most bytes of link targets one row resolves to (each run counts its
/// target); past it a row's later links are sent as plain text.
pub const MAX_LINK_BYTES_PER_ROW: usize = 8 * 1024;
/// How many palette entries there are (0–255, then the named colours).
pub const PALETTE_LEN: u16 = 269;
/// Room a part's envelope takes beyond [`MAX_PART`], for what a client
/// accepts.
pub const PART_SLACK: usize = 4 * 1024;
/// The most rows one frame carries: a screenful, and as many history
/// rows (a host keeps at most a screenful of new history per frame).
pub const MAX_FRAME_ROWS: usize = 2 * MAX_ROWS as usize;
/// The most parts one frame has: each carries a row at least (an empty
/// frame is one part).
pub const MAX_FRAME_PARTS: u32 = 2 * MAX_ROWS as u32;
/// The most frames a host sends one handle without their acks: a client
/// that holds more waiting to be applied drops the handle.
pub const MAX_UNACKED: u64 = 2;
/// The most one frame may be, all its parts' JSON together. A host keeps
/// under it: a frame's history goes first (sent as a gap), then its rows'
/// styles and links. A client budgets what it holds from this.
pub const MAX_FRAME_BYTES: usize = 8 << 20;

/// What a request is refused with: the reply's error text.
pub mod errors {
    /// The handle isn't valid (any more): attach again.
    pub const GONE: &str = "gone";
    /// The process has exited: the handle takes acks and detach only.
    pub const EXITED: &str = "exited";
    /// The process's input is full: try again later.
    pub const BUSY: &str = "busy";
    /// A mouse event for a size that's no longer the terminal's, or with
    /// mouse reporting off.
    pub const STALE: &str = "stale";
    /// The host isn't sure of the terminal's modes (after a restart in
    /// place): paste and mouse are refused until the program switches
    /// buffer.
    pub const UNCERTAIN: &str = "uncertain";
    /// [`crate::Request::TerminalCreate`]: the terminal it made has ended.
    pub const ENDED: &str = "ended";
    /// [`crate::Request::TerminalCreate`]: the id was used for another
    /// project or folder.
    pub const MISMATCH: &str = "mismatch";
    /// [`crate::Request::TerminalCreate`]: this device has too many
    /// terminals on the host.
    pub const FULL: &str = "full";
    /// [`crate::Request::TerminalCreate`]: the host's Terminal may not run
    /// programs.
    pub const NOT_ALLOWED: &str = "not allowed";
    /// [`crate::Request::TerminalCreate`]: too many in the last minute.
    pub const RATE: &str = "rate";
    /// [`crate::Request::TerminalCreate`]: a project or thread the host
    /// didn't send, or whose folder is gone.
    pub const NO_SUCH_PROJECT: &str = "no such project";
    /// [`crate::Request::TerminalCreate`]: the host started cold since the
    /// client made the request (or the client didn't say): nothing was
    /// started.
    pub const RESTARTED: &str = "restarted";
    /// [`crate::Request::TerminalClose`]: a close id that isn't
    /// [`super::CLOSE_ID_LEN`] hex characters, or a process name past
    /// [`super::MAX_PROCESS`].
    pub const MALFORMED: &str = "malformed";
    /// [`crate::Request::TerminalClose`]: this connection may not close
    /// terminals (unpaired, or not granted the feature).
    pub const NOT_GRANTED: &str = "not granted";
    /// [`crate::Request::TerminalCloseStatus`]: no decision is recorded for
    /// that close.
    pub const UNKNOWN: &str = "unknown";
}

/// A [`crate::Request::TerminalClose`] id: this many lowercase or uppercase
/// hex characters (128 random bits).
pub const CLOSE_ID_LEN: usize = 32;

/// The longest process name [`crate::Request::TerminalClose`] takes, in
/// bytes.
pub const MAX_PROCESS: usize = 128;

/// Whether `close` is a well-formed [`crate::Request::TerminalClose`] id.
pub fn valid_close_id(close: &str) -> bool {
    close.len() == CLOSE_ID_LEN && close.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What the host decided about a [`crate::Request::TerminalClose`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseOutcome {
    /// The shell is ending.
    Closed,
    /// The shell keeps running, parked: see [`RetainedWhy`].
    Retained,
    /// The device no longer has access to that terminal's pane (the
    /// terminal restarted with a new id, the panel isn't offered, access
    /// was revoked): the shell keeps running.
    NotOffered,
    /// The hold was no longer the device's current one when the host
    /// decided: the shell keeps running.
    Stale,
    /// One this peer doesn't know: whether it closed is unconfirmed.
    #[serde(other)]
    Unknown,
}

/// Why a [`CloseOutcome::Retained`] shell keeps running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetainedWhy {
    /// It's open elsewhere: in the host's own window, or another view.
    Shown,
    /// Another device hasn't closed it, or the host's user kept it.
    Held,
    /// The host couldn't tell just now (its layout busy, reloading or not
    /// the built-in one).
    Unsure,
    /// One this peer doesn't know.
    #[serde(other)]
    Unknown,
}

/// The bits of [`FrameMeta::modes`]: what the program asked of the terminal
/// that matters for input and drawing. The protocol's own numbering, not
/// any emulator's.
pub mod mode {
    pub const APP_CURSOR: u64 = 1 << 0;
    pub const APP_KEYPAD: u64 = 1 << 1;
    pub const BRACKETED_PASTE: u64 = 1 << 2;
    pub const MOUSE_CLICK: u64 = 1 << 3;
    pub const MOUSE_DRAG: u64 = 1 << 4;
    pub const MOUSE_MOTION: u64 = 1 << 5;
    pub const SGR_MOUSE: u64 = 1 << 6;
    pub const UTF8_MOUSE: u64 = 1 << 7;
    pub const ALTERNATE_SCROLL: u64 = 1 << 8;
    pub const ALT_SCREEN: u64 = 1 << 9;
    pub const FOCUS_REPORTS: u64 = 1 << 10;
    pub const LINE_FEED_NEW_LINE: u64 = 1 << 11;
    pub const SHOW_CURSOR: u64 = 1 << 12;
    pub const KITTY_DISAMBIGUATE: u64 = 1 << 13;
    pub const KITTY_EVENT_TYPES: u64 = 1 << 14;
    pub const KITTY_ALTERNATE_KEYS: u64 = 1 << 15;
    pub const KITTY_ALL_AS_ESC: u64 = 1 << 16;
    pub const KITTY_ASSOCIATED_TEXT: u64 = 1 << 17;
    pub const INSERT: u64 = 1 << 18;
    pub const ORIGIN: u64 = 1 << 19;
    pub const LINE_WRAP: u64 = 1 << 20;
    /// Any of the mouse reporting modes.
    pub const MOUSE: u64 = MOUSE_CLICK | MOUSE_DRAG | MOUSE_MOTION;
}

/// The bits of [`Style::flags`].
pub mod flags {
    pub const BOLD: u16 = 1 << 0;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 4;
    pub const UNDERCURL: u16 = 1 << 5;
    pub const DOTTED_UNDERLINE: u16 = 1 << 6;
    pub const DASHED_UNDERLINE: u16 = 1 << 7;
    pub const INVERSE: u16 = 1 << 8;
    pub const HIDDEN: u16 = 1 << 9;
    pub const STRIKEOUT: u16 = 1 << 10;
    /// The first column of a wide character: it covers this cell and the next.
    pub const WIDE: u16 = 1 << 11;
    /// The second column of a wide character: its text is a space, drawn as
    /// nothing.
    pub const WIDE_SPACER: u16 = 1 << 12;
    /// A cell at the end of a wrapped row left empty because the wide
    /// character after it didn't fit: drawn as nothing, copied as nothing.
    pub const LEADING_WIDE_SPACER: u16 = 1 << 13;
}

// ---------------------------------------------------------------------------
// Frames

/// A frame part as it travels ([`crate::Event::TerminalFrame`]): its
/// handle, and the part itself as JSON text. A client checks that text's
/// size against [`MAX_PART`] before decoding it, so a part never expands
/// into memory before it's known to be one a host may send.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermFramePart {
    pub handle: u64,
    /// A [`TermFrame`] as JSON.
    pub part: String,
}

impl TermFramePart {
    pub fn encode(frame: &TermFrame) -> Self {
        // A frame of plain data always encodes.
        TermFramePart {
            handle: frame.handle,
            part: serde_json::to_string(frame).unwrap_or_default(),
        }
    }

    /// The part, if it's within what a host may send ([`MAX_PART`] and
    /// [`PART_SLACK`]) and is for its handle. `None`: broken, attach again.
    pub fn decode(&self) -> Option<TermFrame> {
        if self.part.len() > MAX_PART + PART_SLACK {
            return None;
        }
        serde_json::from_str::<TermFrame>(&self.part).ok().filter(|f| f.handle == self.handle)
    }
}

/// One part of a frame, decoded ([`TermFramePart`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TermFrame {
    pub handle: u64,
    /// This frame's revision on the handle, going up by one per frame.
    pub rev: u64,
    /// The revision this frame changes; `None`: a full frame, the baseline
    /// (every screen row, and nothing assumed from before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<u64>,
    /// Which part this is, from 0, of `parts`.
    #[serde(default)]
    pub part: u32,
    pub parts: u32,
    /// The metadata, in part 0 only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<FrameMeta>,
    /// This part's styles, which its rows' runs index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<Style>,
    /// This part's link targets, which its rows' links index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Screen rows replaced, by [`TermRow::line`] (0 the top row).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<TermRow>,
    /// History rows appended since the frame before, by
    /// [`TermRow::line`] (their history numbers), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<TermRow>,
}

/// What a frame says about the terminal as a whole.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub rows: u16,
    pub cols: u16,
    /// Goes up whenever the terminal's size changes; mouse events name it
    /// ([`crate::Request::TerminalMouse::size_seq`]).
    #[serde(default)]
    pub size_seq: u64,
    /// The bits of [`mode`].
    #[serde(default)]
    pub modes: u64,
    pub cursor: Cursor,
    /// Palette entries the program changed since the frame before (all of
    /// them in a full frame).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palette: Vec<PaletteChange>,
    /// Goes up when the program clears the history (`CSI 3 J`): drop every
    /// history row held.
    #[serde(default)]
    pub history_epoch: u64,
    /// The history number the next history row will get: every row before
    /// it has been sent or skipped.
    #[serde(default)]
    pub history_end: u64,
    /// History rows that scrolled off but weren't sent (more than a screen
    /// of them since the frame before): `[from, to)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Gap>,
    /// History rows numbered from this one on went back onto the screen
    /// (the terminal got taller) since the frame before: drop them from the
    /// history held, keep the rest. Numbers still only go up: when those
    /// rows scroll off again they come with new ones. Applied before this
    /// frame's history rows and gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_retract: Option<u64>,
    /// The host isn't sure of the modes (after its restart in place):
    /// paste and mouse are refused. Say so.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uncertain: bool,
    /// The process has ended. Stays set from then on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<ExitStatus>,
}

/// A range of history numbers, `[from, to)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub from: u64,
    pub to: u64,
}

/// Where the cursor is, as an absolute screen cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub visible: bool,
    #[serde(default)]
    pub shape: CursorShape,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    HollowBlock,
    /// One this peer doesn't know: draw a block.
    #[serde(other)]
    Unknown,
}

/// A palette entry the program set (OSC 4, 10, 11, 12) or reset. `index`:
/// 0–255 the colour table, then the emulator's named colours (256 the
/// foreground, 257 the background, 258 the cursor, …). `rgb`: `None`, back
/// to the theme's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteChange {
    pub index: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rgb: Option<[u8; 3]>,
}

/// One row, screen or history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermRow {
    /// Its screen line (0 the top), or its history number.
    pub line: u64,
    /// It continues on the next row (soft-wrapped).
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrapped: bool,
    /// Exactly one character per column: the cell's character (a space for
    /// an empty cell and for spacers).
    pub text: String,
    /// `(start column, style)` runs: each column takes the style of the
    /// last run starting at or before it, the default style (index-less)
    /// before the first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<(u16, u32)>,
    /// Zero-width characters that follow a column's character: `(column,
    /// characters)`, at most [`MAX_EXTRAS_PER_CELL`] each and
    /// [`MAX_EXTRAS_PER_ROW`] bytes in all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<(u16, String)>,
    /// Hyperlinks (OSC 8): `(start column, end column exclusive, link)`
    /// into the part's link table. Shown as text; nothing opens them on
    /// hover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<(u16, u16, u32)>,
}

/// How a run of cells looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Style {
    #[serde(default, skip_serializing_if = "TermColor::is_foreground")]
    pub fg: TermColor,
    #[serde(default = "TermColor::background", skip_serializing_if = "TermColor::is_background")]
    pub bg: TermColor,
    /// The underline's own colour, when the program set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<TermColor>,
    /// The bits of [`flags`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub flags: u16,
}

impl Style {
    /// The default style: default colours, no flags.
    pub fn plain() -> Self {
        Style {
            fg: TermColor::foreground(),
            bg: TermColor::background(),
            underline: None,
            flags: 0,
        }
    }
}

fn is_zero(value: &u16) -> bool {
    *value == 0
}

/// A colour as the program chose it: resolved by the client against its
/// theme and the [`FrameMeta::palette`] changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermColor {
    /// A named colour: 0–15 the ANSI colours, 256 the foreground, 257 the
    /// background, 258 the cursor, then the dim and bright variants (the
    /// emulator's numbering; see [`PaletteChange::index`]).
    Named(u16),
    /// An entry of the 256-colour table.
    Indexed(u8),
    Rgb([u8; 3]),
}

impl TermColor {
    pub const FOREGROUND: u16 = 256;
    pub const BACKGROUND: u16 = 257;

    pub fn foreground() -> Self {
        TermColor::Named(Self::FOREGROUND)
    }

    pub fn background() -> Self {
        TermColor::Named(Self::BACKGROUND)
    }

    fn is_foreground(&self) -> bool {
        *self == Self::foreground()
    }

    fn is_background(&self) -> bool {
        *self == Self::background()
    }
}

impl Default for TermColor {
    fn default() -> Self {
        Self::foreground()
    }
}

/// How the process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExitStatus {
    Exited {
        code: i32,
    },
    /// Killed, or the code isn't known.
    Ended,
    /// One this peer doesn't know: it ended.
    #[serde(other)]
    Unknown,
}

/// Why a handle stopped ([`crate::Event::TerminalGone`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoneReason {
    /// The view it was attached through stopped showing the process.
    NotShown,
    /// The view was unmounted.
    Unmounted,
    /// The view's plugin was swapped, crashed or stopped.
    Plugin,
    /// The plugin forgot the process.
    Forgotten,
    /// This device may no longer use terminals (unpaired, revoked).
    Revoked,
    /// The host's restart in place, or its own limits: attach again.
    Reset,
    /// One this peer doesn't know: attach again if the terminal is still
    /// shown.
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Input

/// The modifiers held with a key or mouse event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    #[serde(default, skip_serializing_if = "is_false")]
    pub control: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    /// ⌘ on a Mac.
    #[serde(default, skip_serializing_if = "is_false")]
    pub platform: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub function: bool,
}

/// What a mouse event was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKind {
    Down,
    Up,
    /// Moved with the button held.
    Drag,
    /// One notch of the wheel, up (away from the user) or down.
    WheelUp,
    WheelDown,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Middle,
    Right,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Rows as both sides hold them

/// A row with its styles and links resolved, as the host's emulator
/// publishes it and a client keeps it: [`TermRow`] without the part's
/// tables. Styles are runs that never start with the plain style at column
/// 0 and never repeat the style before them, so two equal rows compare
/// equal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub wrapped: bool,
    /// Exactly one character per column.
    pub text: String,
    /// `(start column, style)` runs; plain before the first.
    pub styles: Vec<(u16, Style)>,
    /// Zero-width characters after a column's character.
    pub extras: Vec<(u16, String)>,
    /// `(start, end exclusive, target)`.
    pub links: Vec<(u16, u16, String)>,
}

impl Line {
    /// A row of `cols` spaces.
    pub fn blank(cols: u16) -> Self {
        Line { text: " ".repeat(cols as usize), ..Line::default() }
    }

    /// The style of column `col`.
    pub fn style_at(&self, col: u16) -> Style {
        match self.styles.partition_point(|(start, _)| *start <= col) {
            0 => Style::plain(),
            n => self.styles[n - 1].1,
        }
    }

    /// Adds a run of `style` from `col`, keeping the runs normal. Columns
    /// must come in order.
    pub fn push_style(&mut self, col: u16, style: Style) {
        let current = self.styles.last().map_or(Style::plain(), |(_, s)| *s);
        if style != current {
            self.styles.push((col, style));
        }
    }

    /// This row on the wire as `line`, its styles and links added to
    /// `tables`.
    pub fn to_wire(&self, line: u64, tables: &mut Tables) -> TermRow {
        TermRow {
            line,
            wrapped: self.wrapped,
            text: self.text.clone(),
            styles: self.styles.iter().map(|(col, style)| (*col, tables.style(*style))).collect(),
            extras: self.extras.clone(),
            links: self
                .links
                .iter()
                .map(|(start, end, target)| (*start, *end, tables.link(target)))
                .collect(),
        }
    }

    /// A row from the wire, checked against what a host may send: exactly
    /// `cols` characters (at most [`MAX_COLS`]), style runs in order inside
    /// the row, extras and links inside it and within their bounds, every
    /// index in the part's tables. `None` for anything else; nothing big is
    /// allocated before it's checked.
    pub fn from_wire_checked(
        row: &TermRow,
        cols: u16,
        styles: &[Style],
        links: &[String],
    ) -> Option<Line> {
        if cols > MAX_COLS || row.text.len() > usize::from(cols) * 4 {
            return None;
        }
        if row.text.chars().count() != usize::from(cols) {
            return None;
        }
        let mut last: Option<u16> = None;
        for (col, id) in &row.styles {
            if *col >= cols || last.is_some_and(|l| *col <= l) || *id as usize >= styles.len() {
                return None;
            }
            last = Some(*col);
        }
        let mut extras = 0;
        for (col, extra) in &row.extras {
            extras += extra.len();
            if *col >= cols
                || extra.chars().count() > MAX_EXTRAS_PER_CELL
                || extras > MAX_EXTRAS_PER_ROW
            {
                return None;
            }
        }
        let mut link_bytes = 0;
        for (start, end, id) in &row.links {
            let target = links.get(*id as usize)?;
            link_bytes += target.len();
            if start >= end
                || *end > cols
                || target.len() > MAX_LINK
                || link_bytes > MAX_LINK_BYTES_PER_ROW
            {
                return None;
            }
        }
        Line::from_wire(row, styles, links)
    }

    /// A row from the wire, its indices looked up in its part's tables.
    /// `None` for an index the tables don't have. Unchecked otherwise: a
    /// client takes rows with [`Line::from_wire_checked`].
    pub fn from_wire(row: &TermRow, styles: &[Style], links: &[String]) -> Option<Line> {
        let mut line = Line {
            wrapped: row.wrapped,
            text: row.text.clone(),
            extras: row.extras.clone(),
            ..Line::default()
        };
        for (col, id) in &row.styles {
            line.push_style(*col, *styles.get(*id as usize)?);
        }
        for (start, end, id) in &row.links {
            line.links.push((*start, *end, links.get(*id as usize)?.clone()));
        }
        Some(line)
    }
}

/// A part's style and link tables, filled while its rows are encoded.
#[derive(Clone, Debug, Default)]
pub struct Tables {
    pub styles: Vec<Style>,
    pub links: Vec<String>,
    style_ids: std::collections::HashMap<Style, u32>,
    link_ids: std::collections::HashMap<String, u32>,
}

impl Tables {
    pub fn style(&mut self, style: Style) -> u32 {
        *self.style_ids.entry(style).or_insert_with(|| {
            self.styles.push(style);
            (self.styles.len() - 1) as u32
        })
    }

    pub fn link(&mut self, target: &str) -> u32 {
        if let Some(id) = self.link_ids.get(target) {
            return *id;
        }
        self.links.push(target.to_owned());
        let id = (self.links.len() - 1) as u32;
        self.link_ids.insert(target.to_owned(), id);
        id
    }
}
