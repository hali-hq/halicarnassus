// Adapted from Zed's GPUI text input example
// (https://github.com/zed-industries/zed/blob/da3a2740330a76c4c5985a4e34186962b5486db4/crates/gpui/examples/input.rs).
// Copyright 2022 - 2025 Zed Industries, Inc.
// Licensed under the Apache License, Version 2.0 (see `lints/third_party/zed-LICENSE-APACHE`).
// Modified for Halicarnassus: multi-line soft-wrapping layout, scrolling, undo/redo history,
// inline chips/spans, clipboard media handling, key interception, and focus events.

//! Multi-line, soft-wrapping text input with IME support.
//!
//! Adapted from GPUI's single-line `input.rs` example: the same
//! `EntityInputHandler` plumbing, laid out as one `WrappedLine` per
//! paragraph so the composer can hold multi-line prompts.

use std::{ops::Range, rc::Rc};

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase,
    ElementId, ElementInputHandler, Entity, EntityId, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, Font, GlobalElementId, Hitbox, HitboxBehavior, Hsla, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ScrollEvent, SharedString, Style, TextAlign, TextRun, TextStyle, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::theme;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteToLineStart,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        DocStart,
        DocEnd,
        Newline,
        Submit,
        Paste,
        Cut,
        Copy,
        ShowCharacterPalette,
        Undo,
        Redo,
    ]
);

const CONTEXT: &str = "TextInput";

pub fn bind_keys(cx: &mut App) {
    use crate::plugins::keys::binding;
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("shift-enter", Newline, c),
        KeyBinding::new("alt-enter", Newline, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("shift-backspace", Backspace, c),
        KeyBinding::new("alt-backspace", DeleteWordLeft, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("alt-left", WordLeft, c),
        KeyBinding::new("alt-right", WordRight, c),
        KeyBinding::new("alt-shift-left", SelectWordLeft, c),
        KeyBinding::new("alt-shift-right", SelectWordRight, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        binding("cmd-a", SelectAll, c),
        binding("cmd-v", Paste, c),
        binding("cmd-c", Copy, c),
        binding("cmd-x", Cut, c),
        // A field with nothing to undo or redo passes these on (to the
        // layout's undo of closed panes): see `TextInput::undo`.
        binding("cmd-z", Undo, c),
        binding("cmd-shift-z", Redo, c),
    ]);
    if crate::plugins::keys::MAC {
        cx.bind_keys([
            KeyBinding::new("cmd-backspace", DeleteToLineStart, c),
            KeyBinding::new("cmd-left", Home, c),
            KeyBinding::new("cmd-right", End, c),
            KeyBinding::new("cmd-shift-left", SelectHome, c),
            KeyBinding::new("cmd-shift-right", SelectEnd, c),
            KeyBinding::new("cmd-up", DocStart, c),
            KeyBinding::new("cmd-down", DocEnd, c),
            KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, c),
        ]);
    } else {
        // Windows and Linux: Ctrl moves by word, Home and End by line.
        cx.bind_keys([
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
            KeyBinding::new("ctrl-left", WordLeft, c),
            KeyBinding::new("ctrl-right", WordRight, c),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
            KeyBinding::new("shift-home", SelectHome, c),
            KeyBinding::new("shift-end", SelectEnd, c),
            KeyBinding::new("ctrl-home", DocStart, c),
            KeyBinding::new("ctrl-end", DocEnd, c),
            KeyBinding::new("ctrl-y", Redo, c),
        ]);
    }
}

pub enum TextInputEvent {
    Submit,
    /// Text or cursor changed.
    Changed,
    PasteImage(gpui::Image),
    PastePaths(Vec<std::path::PathBuf>),
    /// Gained focus.
    Focused,
    /// Lost focus.
    Blurred,
    /// A keystroke the owner asked to intercept (see `configure`).
    Key(String),
    /// A chip was clicked: its action (see `set_spans`).
    SpanClicked(String),
}

/// A range of the text drawn as a chip, which hands its `action` to the
/// owner when clicked. The input keeps it on its text as the text around it
/// changes, and drops it when its own text is edited.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    /// Byte range in the content, on char boundaries.
    pub range: Range<usize>,
    /// Empty: not clickable.
    pub action: String,
    /// Drawn in place of the chip's text; empty: draw the text. Only what's
    /// shown changes: the text is still what's edited and copied.
    #[serde(default)]
    pub label: String,
}

/// Which way to move an offset that falls inside a chip.
#[derive(Clone, Copy)]
enum Snap {
    Start,
    End,
    Nearest,
}

impl EventEmitter<TextInputEvent> for TextInput {}

/// How many steps back ⌘Z goes in a field.
const MAX_UNDO: usize = 200;
/// How much text those steps may hold between them: each keeps a copy of
/// the whole text, and a pasted log can be large.
const MAX_UNDO_BYTES: usize = 16 << 20;

/// The text, selection and chips at one moment, for ⌘Z to go back to.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    content: String,
    selected_range: Range<usize>,
    spans: Vec<Span>,
}

/// What an edit did: a run of typing, or of deleting a character at a
/// time, is one ⌘Z step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    /// One character typed, nothing replaced.
    Typing,
    /// One character deleted.
    Deleting,
    Other,
}

/// What ⌘Z and ⌘⇧Z go back and forward through. Only the user's edits go
/// on it: text a plugin sets (`set-input-text`) starts it afresh.
#[derive(Debug, Default)]
struct EditHistory {
    /// The text before each step, the latest last.
    undo: Vec<Snapshot>,
    /// What ⌘Z went back from, the latest last. A new edit forgets it.
    redo: Vec<Snapshot>,
    /// The kind of the last edit and where it left the cursor: an edit of
    /// the same kind right there joins its step.
    last: Option<(EditKind, usize)>,
}

impl EditHistory {
    /// Note `before`, the text as it is before an edit of `kind` that
    /// replaces `range` with `inserted` bytes: a new step, unless the edit
    /// carries on the last one's run.
    fn will_edit(
        &mut self,
        before: impl FnOnce() -> Snapshot,
        kind: EditKind,
        range: &Range<usize>,
        inserted: usize,
    ) {
        let carries_on = match (kind, self.last) {
            (EditKind::Typing, Some((EditKind::Typing, at))) => range.start == at,
            // Backspace (the range ends there) or Delete (it starts there).
            (EditKind::Deleting, Some((EditKind::Deleting, at))) => {
                range.end == at || range.start == at
            }
            _ => false,
        };
        if !carries_on {
            self.undo.push(before());
            let mut bytes: usize = self.undo.iter().map(|s| s.content.len()).sum();
            // Drop the oldest steps while over either limit; the latest
            // stays, however large.
            let mut left = self.undo.len();
            while left > 1 && (left > MAX_UNDO || bytes > MAX_UNDO_BYTES) {
                bytes -= self.undo[self.undo.len() - left].content.len();
                left -= 1;
            }
            self.undo.drain(..self.undo.len() - left);
        }
        self.redo.clear();
        self.last = Some((kind, range.start + inserted));
    }

    fn is_empty(&self) -> bool {
        self.undo.is_empty() && self.redo.is_empty()
    }
}

#[expect(clippy::struct_excessive_bools, reason = "independent input state flags")]
pub struct TextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    layout: Option<Rc<InputLayout>>,
    layout_key: Option<LayoutCacheKey>,
    /// Where the whole text was last painted (window coordinates): above
    /// the field's top by `scroll_top` when it's scrolled.
    last_bounds: Option<Bounds<Pixels>>,
    /// How many lines the field grows to before it scrolls; 0 for no limit.
    max_lines: u32,
    /// How far the text is scrolled up inside the field.
    scroll_top: Pixels,
    /// How far it can scroll vertically (as of the last paint).
    max_scroll: Pixels,
    /// How far a single-line field is scrolled horizontally.
    scroll_left: Pixels,
    /// How far a single-line field can scroll horizontally (as of the last paint).
    max_scroll_x: Pixels,
    /// The selection and text length the field last scrolled to show: when
    /// either changes (typing, ⌘V, moving the caret), the caret is brought
    /// into view again; scrolling by wheel changes neither, so it stays put.
    revealed: Option<(Range<usize>, usize)>,
    is_selecting: bool,
    /// Remembered x for consecutive up/down moves.
    preferred_x: Option<Pixels>,
    /// A completion popup owns up/down/enter/tab/escape while set.
    /// Keystrokes delivered as `TextInputEvent::Key` instead of editing.
    intercept: Vec<String>,
    was_focused: bool,
    /// Chips: sorted, non-overlapping, never empty.
    spans: Vec<Span>,
    /// The chip a mouse press landed on (its range): a release on the same
    /// chip, without dragging, clicks it.
    pressed_span: Option<Range<usize>>,
    /// The user's edits, for ⌘Z and ⌘⇧Z.
    history: EditHistory,
    /// A password field: drawn as dots, never copied or cut (see
    /// [`TextInput::set_masked`]).
    masked: bool,
    /// Bumped whenever `content`, `spans` or `placeholder` changes, so
    /// `InputElement`'s keyed measured layout invalidates Taffy's cached size.
    text_version: u64,
    #[cfg(test)]
    measure_calls: std::cell::Cell<usize>,
    #[cfg(test)]
    layout_calls: std::cell::Cell<usize>,
    #[cfg(test)]
    last_box_height: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
struct LayoutCacheKey {
    text_version: u64,
    marked_range: Option<(usize, usize)>,
    single_line: bool,
    wrap_width_bits: Option<u32>,
    font: Font,
    color: Hsla,
    font_size_bits: u32,
    line_height_bits: u32,
    scale_factor_bits: u32,
    theme_gen: u64,
}

/// The last painted layout: one wrapped line per `\n`-separated paragraph
/// of the drawn text (see `display_text`).
struct InputLayout {
    lines: Vec<LayoutLine>,
    line_height: Pixels,
    /// Filled in by prepaint (empty while measuring).
    chips: Vec<ChipRect>,
    /// How the drawn text lines up with the content.
    map: DisplayMap,
}

/// How the drawn text lines up with the content: a labelled chip's text is
/// drawn as its label, which moves every offset after it.
#[derive(Debug, Default, PartialEq, Eq)]
struct DisplayMap {
    /// Each labelled chip's range in the content and in the drawn text, in order.
    chips: Vec<(Range<usize>, Range<usize>)>,
}

impl DisplayMap {
    /// Where a content offset is drawn. One inside a labelled chip goes to
    /// the label's nearer edge.
    fn to_display(&self, offset: usize) -> usize {
        map_offset(self.chips.iter().map(|(content, shown)| (content, shown)), offset)
    }

    /// The content offset drawn at `offset`. One inside a label goes to the
    /// chip's nearer edge.
    fn to_content(&self, offset: usize) -> usize {
        map_offset(self.chips.iter().map(|(content, shown)| (shown, content)), offset)
    }
}

/// `offset` carried across `pairs`, ranges that line up (`from` on the side
/// `offset` is on, `to` on the other), in order. An offset inside a `from`
/// goes to the nearer edge of its `to`.
fn map_offset<'a>(
    pairs: impl Iterator<Item = (&'a Range<usize>, &'a Range<usize>)>,
    offset: usize,
) -> usize {
    let mut mapped = offset;
    for (from, to) in pairs {
        if offset <= from.start {
            break;
        }
        if offset >= from.end {
            mapped = to.end + (offset - from.end);
        } else if offset - from.start <= from.end - offset {
            return to.start;
        } else {
            return to.end;
        }
    }
    mapped
}

/// The text to draw for `content` with these chips (valid, in order): each
/// labelled chip's text replaced by its label, kept on one line and together
/// when the text wraps (its spaces become no-break spaces).
fn display_text(content: &str, spans: &[Span]) -> (String, DisplayMap) {
    let mut text = String::with_capacity(content.len());
    let mut map = DisplayMap::default();
    let mut at = 0;
    for span in spans.iter().filter(|s| !s.label.is_empty()) {
        let Some(before) = content.get(at..span.range.start) else { continue };
        text.push_str(before);
        let start = text.len();
        text.extend(
            span.label
                .chars()
                .map(|c| if c.is_whitespace() || c.is_control() { '\u{a0}' } else { c }),
        );
        map.chips.push((span.range.clone(), start..text.len()));
        at = span.range.end;
    }
    text.push_str(content.get(at..).unwrap_or_default());
    (text, map)
}

/// A password field's text: a dot for each character but line breaks, each
/// mapped to the character it stands for.
fn masked_text(content: &str) -> (String, DisplayMap) {
    let mut text = String::with_capacity(content.len());
    let mut map = DisplayMap::default();
    for (at, c) in content.char_indices() {
        let start = text.len();
        text.push(if c == '\n' { '\n' } else { '•' });
        map.chips.push((at..at + c.len_utf8(), start..text.len()));
    }
    (text, map)
}

/// Where a chip was painted (local to the input), for hit-testing.
struct ChipRect {
    bounds: Bounds<Pixels>,
    /// The chip's range when it was painted: the layout can lag a frame
    /// behind the chips, so it's matched by range rather than by index.
    range: Range<usize>,
    /// Whether clicking this chip emits [`TextInputEvent::SpanClicked`].
    clickable: bool,
}

struct LayoutLine {
    /// Byte offset of this paragraph in the content.
    start: usize,
    wrapped: WrappedLine,
    top: Pixels,
    height: Pixels,
}

impl InputLayout {
    /// Where the content offset `offset` is drawn.
    fn position_for_offset(&self, offset: usize) -> Point<Pixels> {
        self.display_position(self.map.to_display(offset))
    }

    /// The content offset drawn nearest `position`.
    fn offset_for_position(&self, position: Point<Pixels>) -> usize {
        self.map.to_content(self.display_offset_for_position(position))
    }

    /// Where an offset in the drawn text is.
    fn display_position(&self, offset: usize) -> Point<Pixels> {
        for line in &self.lines {
            if offset <= line.start + line.wrapped.len() {
                let p = line
                    .wrapped
                    .position_for_index(offset - line.start, self.line_height)
                    .unwrap_or_default();
                return point(p.x, line.top + p.y);
            }
        }
        self.lines
            .last()
            .map(|l| point(l.wrapped.width(), l.top + l.height - self.line_height))
            .unwrap_or_default()
    }

    fn display_offset_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(line) =
            self.lines.iter().find(|l| position.y < l.top + l.height).or_else(|| self.lines.last())
        else {
            return 0;
        };
        let local_y = (position.y - line.top).min(line.height - px(1.)).max(px(0.));
        let local = point(position.x.max(px(0.)), local_y);
        match line.wrapped.closest_index_for_position(local, self.line_height) {
            Ok(ix) | Err(ix) => line.start + ix,
        }
    }

    fn height(&self) -> Pixels {
        self.lines.last().map(|l| l.top + l.height).unwrap_or_default()
    }
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        TextInput {
            focus_handle: cx.focus_handle(),
            content: String::new(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            layout: None,
            layout_key: None,
            last_bounds: None,
            max_lines: 0,
            scroll_top: px(0.),
            max_scroll: px(0.),
            scroll_left: px(0.),
            max_scroll_x: px(0.),
            revealed: None,
            is_selecting: false,
            preferred_x: None,
            intercept: Vec::new(),
            was_focused: false,
            spans: Vec::new(),
            pressed_span: None,
            history: EditHistory::default(),
            masked: false,
            text_version: 0,
            #[cfg(test)]
            measure_calls: std::cell::Cell::new(0),
            #[cfg(test)]
            layout_calls: std::cell::Cell::new(0),
            #[cfg(test)]
            last_box_height: px(0.),
        }
    }

    fn bump_text_version(&mut self) {
        self.text_version = self.text_version.wrapping_add(1);
    }

    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Replace the chips. Ranges that are empty, past the end, off a char
    /// boundary or overlapping an earlier one are left out.
    pub fn set_spans(&mut self, spans: Vec<Span>, cx: &mut Context<Self>) {
        let valid = valid_spans(&self.content, spans);
        if valid != self.spans {
            self.spans = valid;
            self.bump_text_version();
            cx.notify();
        }
    }

    /// Keep the chips on their text after `range` was replaced by `inserted`
    /// bytes: shift the ones after it, drop the ones it touched. Text typed
    /// right at a chip's edge stays outside it.
    fn adjust_spans(&mut self, range: &Range<usize>, inserted: usize) {
        adjust_spans(&mut self.spans, range, inserted);
    }

    /// Move an offset inside a chip to one of its edges: a chip is one unit.
    fn snap(&self, offset: usize, snap: Snap) -> usize {
        snap_offset(&self.spans, offset, snap)
    }

    /// The chip covering the grapheme in `range` (Backspace/Delete remove it whole).
    fn span_covering(&self, range: &Range<usize>) -> Option<Range<usize>> {
        self.spans
            .iter()
            .find(|s| s.range.start <= range.start && range.end <= s.range.end)
            .map(|s| s.range.clone())
    }

    /// The clickable chip painted under `position` (window coordinates).
    fn chip_at(&self, position: Point<Pixels>) -> Option<&Span> {
        let local = position - self.last_bounds?.origin;
        let chip = self.layout.as_ref()?.chips.iter().find(|c| c.bounds.contains(&local))?;
        self.spans.iter().find(|s| s.range == chip.range && !s.action.is_empty())
    }

    pub fn cursor(&self) -> usize {
        self.cursor_offset()
    }

    /// Start with `text` and the cursor at `cursor` (clamped to a char
    /// boundary), quietly: for text carried over a restart, which its owner
    /// already knows about.
    pub fn restore(&mut self, text: String, cursor: usize) {
        let mut at = cursor.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        self.content = text;
        self.selected_range = at..at;
        self.selection_reversed = false;
        self.spans.clear();
        self.history = EditHistory::default();
        self.bump_text_version();
    }

    /// If `key` is intercepted, report it to the owner instead of handling it.
    /// (Called from an app-wide keystroke interceptor, which runs before key
    /// bindings: a plain key-down listener would be too late for e.g. enter.)
    pub fn intercept_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        // Mid-composition (an IME), keys like Enter belong to the IME.
        if self.marked_range.is_some() {
            return false;
        }
        // The owner hears the key as it wrote it ("ctrl-n" off the Mac).
        match self.intercept.iter().find(|k| crate::plugins::keys::same(k, key)) {
            Some(k) => {
                cx.emit(TextInputEvent::Key(k.clone()));
                true
            }
            None => false,
        }
    }

    /// Update the placeholder, intercepted keys and how many lines the field
    /// grows to before it scrolls (cheap when unchanged).
    pub fn configure(
        &mut self,
        placeholder: &str,
        intercept: &[String],
        max_lines: u32,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if self.max_lines != max_lines {
            self.max_lines = max_lines;
            changed = true;
        }
        if self.placeholder.as_ref() != placeholder {
            self.placeholder = placeholder.to_owned().into();
            self.bump_text_version();
            changed = true;
        }
        if self.intercept != intercept {
            self.intercept = intercept.to_vec();
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Replace a byte range and put the cursor after the inserted text.
    pub fn replace_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = clamp_range(&self.content, range);
        self.will_edit(&range, text);
        self.content.replace_range(range.clone(), text);
        self.adjust_spans(&range, text.len());
        self.bump_text_version();
        let cursor = range.start + text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    /// Insert text at the cursor (replacing any selection).
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_range(self.selected_range.clone(), text, window, cx);
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn has_marked_text(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn has_history(&self) -> bool {
        !self.history.is_empty()
    }

    /// Replace the text (a plugin's `set-input-text`). ⌘Z doesn't go back
    /// past it: after a message is sent and the field cleared, ⌘Z reaches the
    /// layout again.
    pub fn set_text(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_text_quietly(text, window, cx);
        cx.emit(TextInputEvent::Changed);
    }

    /// [`Self::set_text`] without a `Changed` event: text its owner has
    /// already (another computer's view taking its own merged text).
    pub fn set_text_quietly(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.content = text.into();
        self.spans.clear();
        self.bump_text_version();
        self.history = EditHistory::default();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        self.scroll_top = px(0.);
        self.scroll_left = px(0.);
        self.revealed = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// Make it a password field: each character is drawn as a dot (line
    /// breaks stay), and ⌘C and ⌘X copy nothing.
    pub fn set_masked(&mut self) {
        if !self.masked {
            self.masked = true;
            self.bump_text_version();
        }
    }

    fn layout_cache_key(
        &self,
        style: &TextStyle,
        metrics: TextMetrics,
        wrap_width: Option<Pixels>,
        scale_factor: f32,
    ) -> LayoutCacheKey {
        let is_placeholder = self.content.is_empty();
        let color = if is_placeholder { theme::text_faint() } else { style.color };
        LayoutCacheKey {
            text_version: self.text_version,
            marked_range: self.marked_range.as_ref().map(|r| (r.start, r.end)),
            single_line: self.single_line(),
            wrap_width_bits: wrap_width.map(|w| f32::from(w).to_bits()),
            font: style.font(),
            color,
            font_size_bits: f32::from(metrics.font_size).to_bits(),
            line_height_bits: f32::from(metrics.line_height).to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            theme_gen: theme::generation(),
        }
    }

    /// Return the cached shaped layout if all inputs match, else shape and cache it.
    fn ensure_layout(
        &mut self,
        style: &TextStyle,
        metrics: TextMetrics,
        wrap_width: Option<Pixels>,
        window: &mut Window,
    ) -> Rc<InputLayout> {
        let key = self.layout_cache_key(style, metrics, wrap_width, window.scale_factor());
        if self.layout_key.as_ref() == Some(&key)
            && let Some(cached) = self.layout.clone()
        {
            return cached;
        }
        #[cfg(test)]
        self.layout_calls.set(self.layout_calls.get() + 1);
        let is_placeholder = self.content.is_empty();
        let ((text, map), color) = if is_placeholder {
            ((self.placeholder.to_string(), DisplayMap::default()), theme::text_faint())
        } else {
            (self.shown(), style.color)
        };
        let base = TextRun {
            len: 0,
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked =
            self.marked_range.as_ref().map(|m| map.to_display(m.start)..map.to_display(m.end));
        let shown: Vec<Range<usize>> = if is_placeholder {
            Vec::new()
        } else {
            self.spans
                .iter()
                .map(|s| map.to_display(s.range.start)..map.to_display(s.range.end))
                .collect()
        };
        let mut layout = layout_text(
            &text,
            map,
            |r| runs_for_range(r, &base, marked.as_ref(), &shown),
            wrap_width,
            metrics,
            window,
        );
        if !is_placeholder {
            for (span, shown) in self.spans.iter().zip(&shown) {
                let clickable = !span.action.is_empty();
                for rect in chip_rows(&layout, &text, shown) {
                    layout.chips.push(ChipRect {
                        bounds: rect,
                        range: span.range.clone(),
                        clickable,
                    });
                }
            }
        }
        let layout = Rc::new(layout);
        self.layout = Some(layout.clone());
        self.layout_key = Some(key);
        layout
    }

    /// The text to draw for the content (see [`display_text`]).
    fn shown(&self) -> (String, DisplayMap) {
        if self.masked {
            masked_text(&self.content)
        } else {
            display_text(&self.content, &self.spans)
        }
    }

    fn single_line(&self) -> bool {
        self.max_lines == 1
    }

    // ---- Actions ----------------------------------------------------------

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let to = self.snap(self.previous_boundary(self.cursor_offset()), Snap::Start);
            self.move_to(to, window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let to = self.snap(self.next_boundary(self.selected_range.end), Snap::End);
            self.move_to(to, window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx)
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(-1., false, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(1., false, window, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(-1., true, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(1., true, window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(
            self.snap(self.previous_boundary(self.cursor_offset()), Snap::Start),
            window,
            cx,
        );
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.snap(self.next_boundary(self.cursor_offset()), Snap::End), window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(
            self.snap(self.previous_word_start(self.cursor_offset()), Snap::Start),
            window,
            cx,
        );
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.snap(self.next_word_end(self.cursor_offset()), Snap::End), window, cx);
    }

    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(
            self.snap(self.previous_word_start(self.cursor_offset()), Snap::Start),
            window,
            cx,
        );
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.snap(self.next_word_end(self.cursor_offset()), Snap::End), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    /// Select all of the text (`select-input`).
    pub fn select_everything(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_all(&SelectAll, window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_start(self.cursor_offset()), window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_end(self.cursor_offset()), window, cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_start(self.cursor_offset()), window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_end(self.cursor_offset()), window, cx);
    }

    fn doc_start(&mut self, _: &DocStart, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn doc_end(&mut self, _: &DocEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            let prev = self.previous_boundary(cursor);
            if cursor == prev {
                return;
            }
            match self.span_covering(&(prev..cursor)) {
                Some(chip) => {
                    self.move_to(chip.start, window, cx);
                    self.select_to(chip.end, window, cx);
                }
                None => self.select_to(prev, window, cx),
            }
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(
                self.snap(self.previous_word_start(self.cursor_offset()), Snap::Start),
                window,
                cx,
            );
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_to_line_start(
        &mut self,
        _: &DeleteToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let start = self.line_start(self.cursor_offset());
            // At a line start, join with the previous line instead.
            let start =
                if start == self.cursor_offset() { self.previous_boundary(start) } else { start };
            self.select_to(start, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            let next = self.next_boundary(cursor);
            if cursor == next {
                return;
            }
            match self.span_covering(&(cursor..next)) {
                Some(chip) => {
                    self.move_to(chip.start, window, cx);
                    self.select_to(chip.end, window, cx);
                }
                None => self.select_to(next, window, cx),
            }
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.single_line() {
            return;
        }
        self.replace_text_in_range(None, "\n", window, cx);
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Submit);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        // Images and files copied in Finder become attachments/mentions.
        for entry in item.entries() {
            match entry {
                gpui::ClipboardEntry::Image(image) => {
                    cx.emit(TextInputEvent::PasteImage(image.clone()));
                    return;
                }
                gpui::ClipboardEntry::ExternalPaths(paths) => {
                    cx.emit(TextInputEvent::PastePaths(paths.paths().to_vec()));
                    return;
                }
                gpui::ClipboardEntry::String(_) => {}
            }
        }
        if let Some(text) = item.text() {
            let text = sanitize_paste(&text, self.single_line());
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        if self.selected_range.is_empty() {
            // Let the chat view copy its transcript selection instead.
            cx.propagate();
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.content[self.selected_range.clone()].to_string(),
        ));
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    /// ⌘Z: back a step. A field with nothing to undo or redo passes the key
    /// on, so ⌘Z reopens a closed pane while a fresh composer has the
    /// keyboard; one with a history keeps it, so undoing all the typing
    /// doesn't run on into the layout.
    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            cx.propagate();
            return;
        }
        // Mid-composition the text belongs to the IME.
        if self.marked_range.is_some() {
            return;
        }
        if let Some(earlier) = self.history.undo.pop() {
            let now = self.snapshot();
            self.history.redo.push(now);
            self.go_to(earlier, window, cx);
        }
    }

    /// ⌘⇧Z: forward a step (see [`TextInput::undo`]).
    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            cx.propagate();
            return;
        }
        if self.marked_range.is_some() {
            return;
        }
        if let Some(later) = self.history.redo.pop() {
            let now = self.snapshot();
            self.history.undo.push(now);
            self.go_to(later, window, cx);
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            spans: self.spans.clone(),
        }
    }

    /// Put the text, selection and chips back as `snapshot` has them.
    fn go_to(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.content = snapshot.content;
        self.selected_range = snapshot.selected_range;
        self.spans = snapshot.spans;
        self.bump_text_version();
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        self.history.last = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    /// Note the text before `range` is replaced with `new_text`, for ⌘Z.
    fn will_edit(&mut self, range: &Range<usize>, new_text: &str) {
        let kind = if new_text.is_empty()
            && !range.is_empty()
            && self.next_boundary(range.start) == range.end
        {
            EditKind::Deleting
        } else if range.is_empty() && new_text != "\n" && new_text.graphemes(true).count() == 1 {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        let (content, selected_range, spans) = (&self.content, &self.selected_range, &self.spans);
        let before = || Snapshot {
            content: content.clone(),
            selected_range: selected_range.clone(),
            spans: spans.clone(),
        };
        self.history.will_edit(before, kind, range, new_text.len());
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        let plain = event.click_count == 1 && !event.modifiers.shift;
        self.pressed_span = self.chip_at(event.position).filter(|_| plain).map(|s| s.range.clone());
        let offset = self.snap(self.index_for_mouse_position(event.position), Snap::Nearest);
        if event.click_count >= 2 {
            let (start, end) = (self.line_start(offset), self.line_end(offset));
            let (start, end) =
                if event.click_count == 2 { self.word_range_at(offset) } else { (start, end) };
            self.move_to(start, window, cx);
            self.select_to(end, window, cx);
        } else if event.modifiers.shift {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx)
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = false;
        let Some(pressed) = self.pressed_span.take() else { return };
        // A click, not a drag that started on the chip.
        if !self.selected_range.is_empty() {
            return;
        }
        if let Some(chip) = self.chip_at(event.position).filter(|s| s.range == pressed) {
            cx.emit(TextInputEvent::SpanClicked(chip.action.clone()));
        }
    }

    fn on_mouse_up_out(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
        self.pressed_span = None;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let offset = self.snap(self.index_for_mouse_position(event.position), Snap::Nearest);
            self.select_to(offset, window, cx);
        }
    }

    // ---- Cursor helpers ---------------------------------------------------

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.preferred_x = None;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify()
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.preferred_x = None;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify()
    }

    fn move_vertically(
        &mut self,
        direction: f32,
        select: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(layout) = &self.layout else { return };
        let cursor = self.cursor_offset();
        let pos = layout.position_for_offset(cursor);
        let x = self.preferred_x.unwrap_or(pos.x);
        let lh = layout.line_height;
        let target_y = pos.y + lh * direction + lh / 2.;
        let target = if target_y < px(0.) {
            0
        } else if target_y >= layout.height() {
            self.content.len()
        } else {
            layout.offset_for_position(point(x, target_y))
        };
        let target = self.snap(self.clamp_offset(target), Snap::Nearest);
        if select {
            self.select_to(target, window, cx);
        } else {
            self.move_to(target, window, cx);
        }
        self.preferred_x = Some(x);
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.layout.as_ref()) else {
            return 0;
        };
        if self.content.is_empty() {
            return 0;
        }
        if self.single_line() {
            return self.clamp_offset(
                layout.offset_for_position(point(position.x - bounds.origin.x, px(0.))),
            );
        }
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        self.clamp_offset(layout.offset_for_position(position - bounds.origin))
    }

    /// Layouts can lag the content by a frame; never hand out an invalid offset.
    fn clamp_offset(&self, offset: usize) -> usize {
        clamp_to_boundary(&self.content, offset)
    }

    fn line_start(&self, offset: usize) -> usize {
        self.content[..offset].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, offset: usize) -> usize {
        self.content[offset..].find('\n').map_or(self.content.len(), |i| offset + i)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn previous_word_start(&self, offset: usize) -> usize {
        let before = &self.content[..offset];
        let trimmed = before.trim_end();
        trimmed.rfind(|c: char| c.is_whitespace() || is_word_separator(c)).map_or(0, |i| {
            let i = i + trimmed[i..].chars().next().map_or(1, char::len_utf8);
            // If we were right after a separator, step over it.
            if i == trimmed.len() && i > 0 { self.previous_boundary(i) } else { i }
        })
    }

    fn next_word_end(&self, offset: usize) -> usize {
        let after = &self.content[offset..];
        let skipped = after.len() - after.trim_start().len();
        let rest = &after[skipped..];
        let word_len = rest
            .find(|c: char| c.is_whitespace() || is_word_separator(c))
            .map(|i| if i == 0 { rest.chars().next().map_or(0, char::len_utf8) } else { i })
            .unwrap_or(rest.len());
        offset + skipped + word_len
    }

    fn word_range_at(&self, offset: usize) -> (usize, usize) {
        if let Some(chip) = self.spans.iter().find(|s| s.range.contains(&offset)) {
            return (chip.range.start, chip.range.end);
        }
        for (start, word) in self.content.split_word_bound_indices() {
            let end = start + word.len();
            if offset >= start && offset < end {
                return (start, end);
            }
        }
        (offset, offset)
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }
}

/// `spans` sorted, without the ones that are empty, past the end of
/// `content`, off a char boundary or overlapping an earlier one.
fn valid_spans(content: &str, mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_by_key(|s| (s.range.start, s.range.end));
    let mut valid: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        let r = &span.range;
        let fits = r.start < r.end
            && r.end <= content.len()
            && content.is_char_boundary(r.start)
            && content.is_char_boundary(r.end)
            && valid.last().is_none_or(|prev| prev.range.end <= r.start);
        if fits {
            valid.push(span);
        }
    }
    valid
}

/// Keep chips on their text after `range` was replaced by `inserted` bytes:
/// shift the ones after it, drop the ones it touched. Text typed right at a
/// chip's edge stays outside it.
fn adjust_spans(spans: &mut Vec<Span>, range: &Range<usize>, inserted: usize) {
    spans.retain_mut(|span| {
        if span.range.end <= range.start {
            true
        } else if span.range.start >= range.end {
            span.range.start = span.range.start - range.len() + inserted;
            span.range.end = span.range.end - range.len() + inserted;
            true
        } else {
            false
        }
    });
}

/// `offset`, moved to an edge of the chip it falls inside, if any.
fn snap_offset(spans: &[Span], offset: usize, snap: Snap) -> usize {
    let Some(span) = spans.iter().find(|s| s.range.start < offset && offset < s.range.end) else {
        return offset;
    };
    match snap {
        Snap::Start => span.range.start,
        Snap::End => span.range.end,
        Snap::Nearest if offset - span.range.start <= span.range.end - offset => span.range.start,
        Snap::Nearest => span.range.end,
    }
}

fn is_word_separator(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '/'
            | '\\'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '"'
            | '\''
            | '`'
            | '-'
            | '='
    )
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.take().is_some() {
            self.bump_text_version();
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        if self.marked_range.is_some() {
            // Committing a composition: its step began with it.
            self.history.last = None;
        } else {
            self.will_edit(&range, new_text);
        }
        self.content.replace_range(range.clone(), new_text);
        self.adjust_spans(&range, new_text.len());
        self.bump_text_version();
        let cursor = range.start + new_text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range.take();
        self.preferred_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        // A composition starting is a step; its updates aren't.
        if self.marked_range.is_none() {
            self.will_edit(&range, new_text);
            self.history.last = None;
        }
        self.content.replace_range(range.clone(), new_text);
        self.adjust_spans(&range, new_text.len());
        self.bump_text_version();
        self.marked_range =
            (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let start = layout.position_for_offset(range.start);
        let end = layout.position_for_offset(range.end);
        Some(Bounds::from_corners(
            bounds.origin + start,
            bounds.origin + point(end.x.max(start.x), end.y + layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&point)?;
        let offset = self.layout.as_ref()?.offset_for_position(local);
        Some(self.offset_to_utf16(self.clamp_offset(offset)))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        if focused != self.was_focused {
            cx.emit(if focused { TextInputEvent::Focused } else { TextInputEvent::Blurred });
        }
        self.was_focused = focused;
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .w_full()
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(InputElement { input: cx.entity() })
    }
}

// ---- Element ----------------------------------------------------------------

struct InputElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    layout: Rc<InputLayout>,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
    /// Clickable chips, for the pointing-hand cursor.
    chip_hitboxes: Vec<Hitbox>,
    /// The field, for the scroll wheel.
    hitbox: Hitbox,
    /// Where the whole text is painted: the field's bounds, moved up by the
    /// scroll and as tall as the text.
    content: Bounds<Pixels>,
}

/// Font size and line height of the input's text.
///
/// Measuring runs later, during layout, when the window's text style stack no
/// longer holds the input's styles (a parent's `line_height(1.5)`, say), so
/// both phases take these from the style captured while building the element.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TextMetrics {
    font_size: Pixels,
    line_height: Pixels,
}

impl TextMetrics {
    fn new(style: &TextStyle, window: &Window) -> Self {
        let rem = window.rem_size();
        Self {
            font_size: style.font_size.to_pixels(rem),
            line_height: style.line_height_in_pixels(rem),
        }
    }
}

/// Shape `text` (the drawn text, lined up with the content by `map`) into
/// one wrapped line per paragraph, at `metrics`.
fn layout_text(
    text: &str,
    map: DisplayMap,
    runs_for: impl Fn(Range<usize>) -> Vec<TextRun>,
    width: Option<Pixels>,
    TextMetrics { font_size, line_height }: TextMetrics,
    window: &mut Window,
) -> InputLayout {
    let mut lines = Vec::new();
    let mut top = px(0.);
    let mut start = 0;
    for paragraph in text.split('\n') {
        let range = start..start + paragraph.len();
        let runs = runs_for(range);
        let wrapped = window
            .text_system()
            .shape_text(SharedString::from(paragraph.to_owned()), font_size, &runs, width, None)
            .ok()
            .and_then(|mut lines| lines.pop())
            .unwrap_or_default();
        let height = wrapped.size(line_height).height.max(line_height);
        lines.push(LayoutLine { start, wrapped, top, height });
        top += height;
        start += paragraph.len() + 1;
    }
    InputLayout { lines, line_height, chips: Vec::new(), map }
}

/// Build text runs for a slice of the drawn text, underlining IME-marked
/// text and coloring chips (all ranges in the drawn text).
fn runs_for_range(
    range: Range<usize>,
    base: &TextRun,
    marked: Option<&Range<usize>>,
    chips: &[Range<usize>],
) -> Vec<TextRun> {
    let mut cuts = vec![range.start, range.end];
    for r in marked.into_iter().chain(chips) {
        cuts.extend([r.start, r.end].into_iter().filter(|&c| range.start < c && c < range.end));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let chip_color = theme::accent();
    cuts.windows(2)
        .filter(|w| w[1] > w[0])
        .map(|w| {
            let underline = marked.is_some_and(|m| m.start <= w[0] && w[1] <= m.end);
            let chip = chips.iter().any(|c| c.start <= w[0] && w[1] <= c.end);
            TextRun {
                len: w[1] - w[0],
                color: if chip { chip_color } else { base.color },
                underline: underline.then(|| UnderlineStyle {
                    color: Some(base.color),
                    thickness: px(1.),
                    wavy: false,
                }),
                ..base.clone()
            }
        })
        .collect()
}

/// The rectangles (local to the input) a chip covers: one per visual row.
/// `text` is the drawn text and `range` the chip's range in it.
fn chip_rows(layout: &InputLayout, text: &str, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
    let mut rows: Vec<(Pixels, Pixels, Pixels)> = Vec::new(); // (top, left, right)
    let Some(chip_text) = text.get(range.clone()) else { return Vec::new() };
    let boundaries =
        chip_text.char_indices().map(|(i, _)| range.start + i).chain(std::iter::once(range.end));
    for offset in boundaries {
        let p = layout.display_position(offset);
        match rows.last_mut() {
            Some((top, left, right)) if *top == p.y => {
                *left = (*left).min(p.x);
                *right = (*right).max(p.x);
            }
            // The chip wrapped: the offset at the wrap reads as the end of
            // the row before, so this row starts at its beginning.
            Some(_) => rows.push((p.y, px(0.), p.x)),
            None => rows.push((p.y, p.x, p.x)),
        }
    }
    let lh = layout.line_height;
    rows.into_iter()
        .filter(|(_, left, right)| right > left)
        .map(|(top, left, right)| {
            Bounds::from_corners(
                point(left - CHIP_PAD_X, top + px(1.)),
                point(right + CHIP_PAD_X, top + lh - px(1.)),
            )
        })
        .collect()
}

/// How far a chip's pill reaches past its text on each side (in markdown
/// too: `selection::paint_chip`).
pub(crate) const CHIP_PAD_X: Pixels = px(3.);
/// The corner radius of a chip's pill.
pub(crate) const CHIP_RADIUS: Pixels = px(4.);

/// Everything `InputElement`'s measured size depends on besides the known
/// dimensions and available space Taffy passes in. While this equals the
/// previous frame's key, GPUI keeps Taffy's cached size instead of re-measuring
/// and dirtying every ancestor.
#[derive(Debug, PartialEq)]
enum InputMeasureKey {
    /// A single-line input is always one line tall regardless of its text.
    SingleLine { line_height: Pixels },
    MultiLine {
        entity_id: EntityId,
        text_version: u64,
        max_lines: u32,
        font: Font,
        metrics: TextMetrics,
        scale_factor: f32,
    },
}

impl Element for InputElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<PrepaintState>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.clone();
        let text_style = window.text_style();
        let metrics = TextMetrics::new(&text_style, window);
        let key = {
            let state = input.read(cx);
            if state.single_line() {
                InputMeasureKey::SingleLine { line_height: metrics.line_height }
            } else {
                InputMeasureKey::MultiLine {
                    entity_id: input.entity_id(),
                    text_version: state.text_version,
                    max_lines: state.max_lines,
                    font: text_style.font(),
                    metrics,
                    scale_factor: window.scale_factor(),
                }
            }
        };
        let layout_id = window.request_keyed_measured_layout(
            style,
            key,
            move |known, available, window, cx| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                });
                let height = input.update(cx, |input, _| {
                    #[cfg(test)]
                    input.measure_calls.set(input.measure_calls.get() + 1);
                    if input.single_line() {
                        return metrics.line_height;
                    }
                    let layout = input.ensure_layout(&text_style, metrics, width, window);
                    match input.max_lines {
                        0 => layout.height(),
                        n => layout.height().min(layout.line_height * n as f32),
                    }
                });
                size(width.unwrap_or_default(), height)
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let metrics = TextMetrics::new(&style, window);
        let (
            layout,
            is_placeholder,
            selected,
            cursor_offset,
            shows,
            follow_caret,
            single_line,
            focused,
            all_selected,
            scroll_top,
            scroll_left,
        ) = self.input.update(cx, |input, _| {
            let single_line = input.single_line();
            let layout = input.ensure_layout(
                &style,
                metrics,
                (!single_line).then_some(bounds.size.width),
                window,
            );
            let is_placeholder = input.content.is_empty();
            let selected = input.selected_range.clone();
            let cursor_offset = if is_placeholder { 0 } else { input.cursor_offset() };
            let shows = (input.selected_range.clone(), input.content.len());
            let follow_caret = input.revealed.as_ref() != Some(&shows);
            let focused = input.focus_handle.is_focused(window);
            let all_selected = !is_placeholder
                && !input.is_selecting
                && selected.start == 0
                && selected.end == input.content.len();
            (
                layout,
                is_placeholder,
                selected,
                cursor_offset,
                shows,
                follow_caret,
                single_line,
                focused,
                all_selected,
                input.scroll_top,
                input.scroll_left,
            )
        });
        let lh = layout.line_height;
        let caret = layout.position_for_offset(cursor_offset);
        let (scroll_top, max_scroll, scroll_left, max_scroll_x, content_width) = if single_line {
            let text_width = layout.lines.first().map_or(px(0.), |l| l.wrapped.width());
            let caret_pad = px(2.);
            let max_x = (text_width + caret_pad - bounds.size.width).max(px(0.));
            // Unfocused (or whole-text selected, e.g. ⌘L on a URL): show the
            // start of the text rather than stranding the user at the end.
            let left = if !focused || all_selected {
                px(0.)
            } else if follow_caret {
                reveal(scroll_left, caret.x, caret_pad, bounds.size.width)
            } else {
                scroll_left
            }
            .clamp(px(0.), max_x);
            (px(0.), px(0.), left, max_x, text_width.max(bounds.size.width))
        } else {
            // Taller than `max_lines`, the text scrolls vertically: an edit or
            // a caret move brings the caret into view.
            let max_y = (layout.height() - bounds.size.height).max(px(0.));
            let top = if follow_caret {
                reveal(scroll_top, caret.y, lh, bounds.size.height)
            } else {
                scroll_top
            }
            .clamp(px(0.), max_y);
            (top, max_y, px(0.), px(0.), bounds.size.width)
        };
        self.input.update(cx, |input, _| {
            input.scroll_top = scroll_top;
            input.max_scroll = max_scroll;
            input.scroll_left = scroll_left;
            input.max_scroll_x = max_scroll_x;
            input.revealed = Some(shows);
        });
        let origin = bounds.origin - point(scroll_left, scroll_top);
        let content = Bounds::new(origin, size(content_width, layout.height()));
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);

        let mut chip_hitboxes = Vec::new();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for chip in &layout.chips {
                if chip.clickable {
                    let on_screen = Bounds::new(origin + chip.bounds.origin, chip.bounds.size);
                    chip_hitboxes.push(window.insert_hitbox(on_screen, HitboxBehavior::Normal));
                }
            }
        });

        let cursor = selected
            .is_empty()
            .then(|| fill(Bounds::new(origin + caret, size(px(1.5), lh)), theme::accent()));

        let selections = if !selected.is_empty() && !is_placeholder {
            selection_quads(&layout, &selected, origin, bounds.size.width)
        } else {
            Vec::new()
        };

        Some(PrepaintState { layout, cursor, selections, chip_hitboxes, hitbox, content })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(state) = prepaint.take() else { return };
        let content = state.content;
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(content, self.input.clone()),
            cx,
        );
        let lh = state.layout.line_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let chip_bg = theme::accent_soft();
            for chip in &state.layout.chips {
                let rect = Bounds::new(content.origin + chip.bounds.origin, chip.bounds.size);
                window.paint_quad(fill(rect, chip_bg).corner_radii(CHIP_RADIUS));
            }
            for hitbox in &state.chip_hitboxes {
                window.set_cursor_style(CursorStyle::PointingHand, hitbox);
            }
            for selection in state.selections {
                window.paint_quad(selection);
            }
            for line in &state.layout.lines {
                let _ = line.wrapped.paint(
                    content.origin + point(px(0.), line.top),
                    lh,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if focus_handle.is_focused(window)
                && let Some(cursor) = state.cursor
            {
                window.paint_quad(cursor);
            }
        });
        // The wheel scrolls a field taller than its `max_lines`, or wider than
        // its box when single-line.
        let input = self.input.clone();
        let hitbox = state.hitbox;
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                return;
            }
            let delta = event.delta.pixel_delta(lh);
            input.update(cx, |input, cx| {
                if input.single_line() {
                    let left = (input.scroll_left - delta.x).clamp(px(0.), input.max_scroll_x);
                    if left != input.scroll_left {
                        input.scroll_left = left;
                        cx.notify();
                    }
                } else {
                    let top = (input.scroll_top - delta.y).clamp(px(0.), input.max_scroll);
                    if top != input.scroll_top {
                        input.scroll_top = top;
                        cx.notify();
                    }
                }
            });
        });
        self.input.update(cx, |input, _| {
            input.last_bounds = Some(content);
            #[cfg(test)]
            {
                input.last_box_height = bounds.size.height;
            }
        });
    }
}

/// Selection highlight quads across one or more visual lines.
fn selection_quads(
    layout: &InputLayout,
    selected: &Range<usize>,
    origin: Point<Pixels>,
    width: Pixels,
) -> Vec<PaintQuad> {
    let lh = layout.line_height;
    let start = layout.position_for_offset(selected.start);
    let end = layout.position_for_offset(selected.end);
    let sel_color = theme::selection();
    let row = |top: Pixels, left: Pixels, right: Pixels| {
        fill(
            Bounds::from_corners(
                origin + point(left, top),
                origin + point(right.max(left + px(4.)), top + lh),
            ),
            sel_color,
        )
    };
    let mut selections = Vec::new();
    if start.y == end.y {
        selections.push(row(start.y, start.x, end.x));
    } else {
        selections.push(row(start.y, start.x, width));
        let mut y = start.y + lh;
        while y < end.y {
            selections.push(row(y, px(0.), width));
            y += lh;
        }
        selections.push(row(end.y, px(0.), end.x));
    }
    selections
}

/// Normalize pasted text: `\r\n` → `\n` for multi-line inputs, and strip
/// surrounding newlines / flatten internal line breaks for single-line ones.
fn sanitize_paste(text: &str, single_line: bool) -> String {
    if single_line {
        text.trim_matches(['\r', '\n']).replace("\r\n", " ").replace(['\r', '\n'], " ")
    } else {
        text.replace("\r\n", "\n")
    }
}

/// How far to scroll a field `viewport` tall (or wide), now scrolled by `scroll`,
/// to show the span of size `span` starting at `caret`: the least move that does it.
fn reveal(scroll_top: Pixels, caret_top: Pixels, line_height: Pixels, viewport: Pixels) -> Pixels {
    if caret_top < scroll_top {
        caret_top
    } else if caret_top + line_height > scroll_top + viewport {
        caret_top + line_height - viewport
    } else {
        scroll_top
    }
}

/// `offset`, moved back to a char boundary inside `text`.
fn clamp_to_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// `range` made safe to edit `text` with: both ends on char boundaries inside it, in order.
/// Plugins pass ranges (`replace-input-range`), and a reversed one would panic in
/// `String::replace_range`.
fn clamp_range(text: &str, range: Range<usize>) -> Range<usize> {
    let (start, end) = (clamp_to_boundary(text, range.start), clamp_to_boundary(text, range.end));
    start.min(end)..start.max(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_scrolls_just_enough_to_show_the_caret() {
        let (lh, view) = (px(20.), px(100.));
        // Already in view: stays put.
        assert_eq!(reveal(px(0.), px(40.), lh, view), px(0.));
        assert_eq!(reveal(px(0.), px(80.), lh, view), px(0.));
        // A new line below the bottom: scrolls down by one line.
        assert_eq!(reveal(px(0.), px(100.), lh, view), px(20.));
        // ⌘↓ to the end of a long text: its last line sits at the bottom.
        assert_eq!(reveal(px(0.), px(480.), lh, view), px(400.));
        // Above the top: that line comes to the top.
        assert_eq!(reveal(px(200.), px(60.), lh, view), px(60.));
    }

    #[test]
    #[expect(
        clippy::reversed_empty_ranges,
        reason = "reversed ranges are what plugins may send, and what this checks"
    )]
    fn ranges_from_plugins_are_clamped_and_ordered() {
        let text = "héllo"; // é is two bytes: 1..3
        assert_eq!(clamp_range(text, 1..3), 1..3);
        assert_eq!(clamp_range(text, 5..2), 1..5);
        assert_eq!(clamp_range(text, 2..99), 1..6);
        assert_eq!(clamp_range(text, 99..0), 0..6);
        let mut edited = text.to_owned();
        edited.replace_range(clamp_range(text, 4..1), "x");
        assert_eq!(edited, "hxlo");
    }

    fn span(range: Range<usize>) -> Span {
        Span { range, action: "open".into(), label: String::new() }
    }

    fn labelled(range: Range<usize>, label: &str) -> Span {
        Span { label: label.into(), ..span(range) }
    }

    fn ranges(spans: &[Span]) -> Vec<Range<usize>> {
        spans.iter().map(|s| s.range.clone()).collect()
    }

    fn snap(text: &str) -> Snapshot {
        Snapshot { content: text.into(), selected_range: text.len()..text.len(), spans: Vec::new() }
    }

    #[test]
    fn runs_of_typing_or_deleting_are_one_undo_step() {
        let mut h = EditHistory::default();
        // "ab" typed, then a paste: two steps.
        h.will_edit(|| snap(""), EditKind::Typing, &(0..0), 1);
        h.will_edit(|| snap("a"), EditKind::Typing, &(1..1), 1);
        h.will_edit(|| snap("ab"), EditKind::Other, &(2..2), 5);
        assert_eq!(h.undo, [snap(""), snap("ab")]);
        // Typing elsewhere, after a move, is a new step.
        h.will_edit(|| snap("abhello"), EditKind::Typing, &(7..7), 1);
        h.will_edit(|| snap("abhello!"), EditKind::Typing, &(0..0), 1);
        assert_eq!(h.undo.len(), 4);
        // Backspaces in a row are one step, and Deletes too.
        h.will_edit(|| snap("!abhello!"), EditKind::Deleting, &(8..9), 0);
        h.will_edit(|| snap("!abhello"), EditKind::Deleting, &(7..8), 0);
        h.will_edit(|| snap("!abhell"), EditKind::Deleting, &(7..8), 0);
        assert_eq!(h.undo.len(), 5);
        // An edit forgets what ⌘Z went back from.
        h.redo.push(snap("x"));
        h.will_edit(|| snap("y"), EditKind::Other, &(0..1), 0);
        assert!(h.redo.is_empty());
    }

    #[test]
    fn undo_history_stays_bounded() {
        let mut h = EditHistory::default();
        for i in 0..MAX_UNDO + 10 {
            h.will_edit(|| snap(&i.to_string()), EditKind::Other, &(0..0), 0);
        }
        assert_eq!(h.undo.len(), MAX_UNDO);
        assert_eq!(h.undo[0], snap("10"));
        // And so does the text they keep.
        let big = "x".repeat(MAX_UNDO_BYTES / 3);
        for _ in 0..5 {
            h.will_edit(|| snap(&big), EditKind::Other, &(0..0), 0);
        }
        assert!(h.undo.iter().map(|s| s.content.len()).sum::<usize>() <= MAX_UNDO_BYTES);
        assert_eq!(h.undo.len(), 3);
    }

    #[test]
    fn invalid_and_overlapping_spans_are_left_out() {
        let content = "hi @é.rs and @b";
        let spans =
            vec![span(14..16), span(3..9), span(5..7), span(4..5), span(9..9), span(15..20)];
        // 4..5 splits "é"; 5..7 overlaps 3..9; 9..9 is empty; 15..20 runs past the end.
        assert_eq!(ranges(&valid_spans(content, spans)), [3..9, 14..16]);
    }

    #[test]
    #[expect(
        clippy::single_range_in_vec_init,
        reason = "a list holding one chip's range is what's compared"
    )]
    fn spans_follow_edits_around_them_and_drop_when_edited() {
        let mut spans = vec![span(3..8), span(10..12)];
        // Typing before the first chip shifts both.
        adjust_spans(&mut spans, &(0..0), 2);
        assert_eq!(ranges(&spans), [5..10, 12..14]);
        // Typing right at a chip's edges stays outside it.
        adjust_spans(&mut spans, &(10..10), 1);
        adjust_spans(&mut spans, &(5..5), 1);
        assert_eq!(ranges(&spans), [6..11, 14..16]);
        // Deleting text between them shifts the second only.
        adjust_spans(&mut spans, &(11..13), 0);
        assert_eq!(ranges(&spans), [6..11, 12..14]);
        // Typing inside a chip drops it.
        adjust_spans(&mut spans, &(8..8), 1);
        assert_eq!(ranges(&spans), [13..15]);
        // So does a deletion that reaches into it.
        adjust_spans(&mut spans, &(10..14), 0);
        assert!(spans.is_empty());
    }

    #[test]
    fn offsets_inside_a_chip_snap_to_its_edges() {
        let spans = [span(4..10)];
        assert_eq!(snap_offset(&spans, 4, Snap::End), 4);
        assert_eq!(snap_offset(&spans, 10, Snap::Start), 10);
        assert_eq!(snap_offset(&spans, 9, Snap::Start), 4);
        assert_eq!(snap_offset(&spans, 5, Snap::End), 10);
        assert_eq!(snap_offset(&spans, 6, Snap::Nearest), 4);
        assert_eq!(snap_offset(&spans, 8, Snap::Nearest), 10);
        assert_eq!(snap_offset(&spans, 2, Snap::Nearest), 2);
    }

    #[test]
    fn labelled_chips_are_drawn_as_their_labels() {
        let content = "see @thread:fix-it, @a.rs and @thread:x";
        let spans = [labelled(4..18, "@Fix it"), span(20..25), labelled(30..39, "@X\ny")];
        let (text, map) = display_text(content, &spans);
        assert_eq!(text, "see @Fix\u{a0}it, @a.rs and @X\u{a0}y");
        assert_eq!(map.chips, [(4..18, 4..12), (30..39, 24..29)]);
        // Offsets before, at the edges of, between and after chips line up.
        for (content_at, shown_at) in
            [(0, 0), (4, 4), (18, 12), (20, 14), (25, 19), (30, 24), (39, 29)]
        {
            assert_eq!(map.to_display(content_at), shown_at);
            assert_eq!(map.to_content(shown_at), content_at);
        }
        // Inside a chip, either way, goes to the nearer edge.
        assert_eq!(map.to_content(6), 4);
        assert_eq!(map.to_content(11), 18);
        assert_eq!(map.to_display(16), 12);
        // Without labels, nothing moves.
        let (plain, map) = display_text(content, &[span(4..18)]);
        assert_eq!((plain.as_str(), map), (content, DisplayMap::default()));
    }

    #[test]
    fn a_masked_field_draws_dots_that_map_back_to_each_character() {
        let (text, map) = masked_text("aé\nb");
        assert_eq!(text, "••\n•");
        assert_eq!(map.to_display(1), "•".len(), "after the a");
        assert_eq!(map.to_content("••".len()), 3, "after the é");
        assert_eq!(map.to_content(text.len()), 5);
    }

    #[test]
    fn single_line_paste_strips_and_flattens_newlines() {
        assert_eq!(sanitize_paste("https://example.com\n", true), "https://example.com");
        assert_eq!(sanitize_paste("line 1\r\nline 2\n", true), "line 1 line 2");
        assert_eq!(sanitize_paste("line 1\r\nline 2\n", false), "line 1\nline 2\n");
    }

    fn draw_input(
        cx: &mut gpui::VisualTestContext,
        input: &Entity<TextInput>,
        width: Pixels,
        font_size: Pixels,
    ) -> Pixels {
        let space = size(AvailableSpace::Definite(width), AvailableSpace::Definite(px(600.)));
        let view = input.clone();
        cx.draw(point(px(0.), px(0.)), space, move |_, _| {
            div().w_full().text_size(font_size).line_height(font_size * 1.5).child(view)
        });
        cx.update(|_, cx| input.read(cx).last_box_height)
    }

    #[test]
    fn keyed_measure_reuses_size_until_an_input_changes() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let input = cx.update(|_, cx| cx.new(|cx| TextInput::new("short", cx)));

        let calls = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| input.read(cx).measure_calls.get())
        };

        // First frame measures; a repeat frame with nothing changed reuses Taffy's cache.
        let h1 = draw_input(cx, &input, px(240.), px(14.));
        let after_first = calls(cx);
        assert!(after_first > 0);
        assert_eq!(draw_input(cx, &input, px(240.), px(14.)), h1);
        assert_eq!(calls(cx), after_first, "unchanged frame should not re-measure");

        // Changing placeholder while empty invalidates and re-measures.
        cx.update(|_, cx| {
            input.update(cx, |i, cx| {
                i.configure("line one\nline two\nline three", &[], 0, cx);
            });
        });
        let h_placeholder = draw_input(cx, &input, px(240.), px(14.));
        assert!(h_placeholder > h1);
        let c = calls(cx);
        assert!(c > after_first);
        // Steady state again: no re-measure.
        assert_eq!(draw_input(cx, &input, px(240.), px(14.)), h_placeholder);
        assert_eq!(calls(cx), c);

        // Typing / setting text invalidates.
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.set_text("hello", window, cx));
        });
        let h_one_line = draw_input(cx, &input, px(240.), px(14.));
        assert!(h_one_line < h_placeholder);
        let c = calls(cx);

        // Moving the cursor alone does not invalidate layout.
        cx.update(|_, cx| {
            input.update(cx, |i, cx| {
                i.selected_range = 2..2;
                cx.notify();
            });
        });
        assert_eq!(draw_input(cx, &input, px(240.), px(14.)), h_one_line);
        assert_eq!(calls(cx), c, "cursor move should not re-measure");

        // Multi-line text via insert, then undo/redo.
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.insert("\nsecond\nthird\nfourth", window, cx));
        });
        let h_four = draw_input(cx, &input, px(240.), px(14.));
        assert!(h_four > h_one_line * 3.);
        let c_four = calls(cx);
        assert!(c_four > c);

        // max_lines caps height and re-measures.
        cx.update(|_, cx| {
            input.update(cx, |i, cx| i.configure("short", &[], 2, cx));
        });
        let h_capped = draw_input(cx, &input, px(240.), px(14.));
        assert!(h_capped < h_four);
        assert!(calls(cx) > c_four);

        // Uncap and verify undo shrinks back.
        cx.update(|_, cx| {
            input.update(cx, |i, cx| i.configure("short", &[], 0, cx));
        });
        let _ = draw_input(cx, &input, px(240.), px(14.));
        let c_before_undo = calls(cx);
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.undo(&Undo, window, cx));
        });
        let h_undone = draw_input(cx, &input, px(240.), px(14.));
        assert_eq!(h_undone, h_one_line);
        assert!(calls(cx) > c_before_undo);

        // Labelled span expands display text and re-measures.
        let c_before_span = calls(cx);
        cx.update(|_, cx| {
            input.update(cx, |i, cx| {
                i.set_spans(
                    vec![labelled(0..5, "a very long chip label that wraps across lines")],
                    cx,
                );
            });
        });
        let _ = draw_input(cx, &input, px(80.), px(14.));
        assert!(calls(cx) > c_before_span);

        // Resizing width wraps text and re-measures without any text change.
        cx.update(|window, cx| {
            input.update(cx, |i, cx| {
                i.set_text("one two three four five six seven eight nine ten", window, cx);
            });
        });
        let h_wide = draw_input(cx, &input, px(600.), px(14.));
        let c_wide = calls(cx);
        let h_narrow = draw_input(cx, &input, px(80.), px(14.));
        assert!(h_narrow > h_wide);
        assert!(calls(cx) > c_wide);

        // Font size change re-measures and changes height.
        let c_before_font = calls(cx);
        let h_big = draw_input(cx, &input, px(600.), px(28.));
        assert!(h_big > h_wide);
        assert!(calls(cx) > c_before_font);

        // restore() invalidates too.
        let c_before_restore = calls(cx);
        cx.update(|_, cx| {
            input.update(cx, |i, _| i.restore("a\nb\nc".into(), 0));
        });
        let h_restored = draw_input(cx, &input, px(600.), px(14.));
        assert!(h_restored > h_wide);
        assert!(calls(cx) > c_before_restore);
    }

    #[test]
    fn single_line_keyed_measure_skips_remeasure_when_text_changes() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let input = cx.update(|_, cx| {
            cx.new(|cx| {
                let mut i = TextInput::new("Search…", cx);
                i.configure("Search…", &[], 1, cx);
                i
            })
        });

        let calls = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| input.read(cx).measure_calls.get())
        };

        let h1 = draw_input(cx, &input, px(240.), px(14.));
        let c1 = calls(cx);
        assert!(c1 > 0);

        // Typing in a single-line input never changes its height, so Taffy keeps its size.
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.set_text("hello world, lots of text here", window, cx));
        });
        assert_eq!(draw_input(cx, &input, px(240.), px(14.)), h1);
        assert_eq!(calls(cx), c1, "single-line text edits should not re-measure");

        // Changing font size / line height invalidates.
        let h2 = draw_input(cx, &input, px(240.), px(24.));
        assert!(h2 > h1);
        assert!(calls(cx) > c1);
    }

    #[test]
    fn layout_cache_reuses_shaped_text_and_invalidates_on_every_input_change() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let input = cx.update(|_, cx| cx.new(|cx| TextInput::new("Type here…", cx)));
        let shapes =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| input.read(cx).layout_calls.get());

        // First draw shapes once (reused between request_layout and prepaint).
        let _ = draw_input(cx, &input, px(240.), px(14.));
        assert_eq!(shapes(cx), 1, "initial draw should shape once, not twice");

        // Repeat draw with nothing changed hits the cache.
        let _ = draw_input(cx, &input, px(240.), px(14.));
        assert_eq!(shapes(cx), 1, "unchanged repaint should reuse cached layout");

        // Text edit shapes once (shared between measure and prepaint).
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.set_text("hello world\nsecond line", window, cx));
        });
        let _ = draw_input(cx, &input, px(240.), px(14.));
        assert_eq!(shapes(cx), 2, "keystroke/edit should shape once, not twice");

        // Cursor move, selection, and scroll reuse the cached layout.
        cx.update(|_, cx| {
            input.update(cx, |i, cx| {
                i.selected_range = 2..7;
                i.scroll_top = px(4.);
                cx.notify();
            });
        });
        let _ = draw_input(cx, &input, px(240.), px(14.));
        assert_eq!(shapes(cx), 2, "cursor/selection/scroll should reuse cached layout");

        // Width change invalidates.
        let _ = draw_input(cx, &input, px(120.), px(14.));
        assert_eq!(shapes(cx), 3, "width change should invalidate");

        // IME marked_range invalidates on mark and unmark.
        cx.update(|window, cx| {
            input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "あ", None, window, cx);
            });
        });
        let _ = draw_input(cx, &input, px(120.), px(14.));
        assert_eq!(shapes(cx), 4, "marking text should invalidate");
        cx.update(|window, cx| {
            input.update(cx, |i, cx| i.unmark_text(window, cx));
        });
        let _ = draw_input(cx, &input, px(120.), px(14.));
        assert_eq!(shapes(cx), 5, "unmarking text should invalidate");

        // Masked mode invalidates.
        cx.update(|_, cx| {
            input.update(cx, |i, _| i.set_masked());
        });
        let _ = draw_input(cx, &input, px(120.), px(14.));
        assert_eq!(shapes(cx), 6, "set_masked should invalidate");

        // Theme change invalidates.
        theme::set_overrides(vec![("accent".into(), 0xff00_ff00)]);
        let _ = draw_input(cx, &input, px(120.), px(14.));
        assert_eq!(shapes(cx), 7, "theme change should invalidate");
        theme::set_overrides(Vec::new());
    }
}
