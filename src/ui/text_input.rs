//! Multi-line, soft-wrapping text input with IME support.
//!
//! Grown out of GPUI's single-line `examples/input.rs`: the same
//! `EntityInputHandler` plumbing, but laid out as one `WrappedLine` per
//! paragraph so the composer can hold multi-line prompts.

use std::ops::Range;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px,
    relative, size,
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
    ]
);

const CONTEXT: &str = "TextInput";

pub fn bind_keys(cx: &mut App) {
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("shift-enter", Newline, c),
        KeyBinding::new("alt-enter", Newline, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("shift-backspace", Backspace, c),
        KeyBinding::new("alt-backspace", DeleteWordLeft, c),
        KeyBinding::new("cmd-backspace", DeleteToLineStart, c),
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
        KeyBinding::new("cmd-left", Home, c),
        KeyBinding::new("cmd-right", End, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("cmd-shift-left", SelectHome, c),
        KeyBinding::new("cmd-shift-right", SelectEnd, c),
        KeyBinding::new("cmd-up", DocStart, c),
        KeyBinding::new("cmd-down", DocEnd, c),
        KeyBinding::new("cmd-a", SelectAll, c),
        KeyBinding::new("cmd-v", Paste, c),
        KeyBinding::new("cmd-c", Copy, c),
        KeyBinding::new("cmd-x", Cut, c),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, c),
    ]);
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
}

impl EventEmitter<TextInputEvent> for TextInput {}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    layout: Option<InputLayout>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    /// Remembered x for consecutive up/down moves.
    preferred_x: Option<Pixels>,
    /// A completion popup owns up/down/enter/tab/escape while set.
    /// Keystrokes delivered as `TextInputEvent::Key` instead of editing.
    intercept: Vec<String>,
    was_focused: bool,
}

/// The last painted layout: one wrapped line per `\n`-separated paragraph.
struct InputLayout {
    lines: Vec<LayoutLine>,
    line_height: Pixels,
}

struct LayoutLine {
    /// Byte offset of this paragraph in the content.
    start: usize,
    wrapped: WrappedLine,
    top: Pixels,
    height: Pixels,
}

impl InputLayout {
    fn position_for_offset(&self, offset: usize) -> Point<Pixels> {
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

    fn offset_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(line) = self
            .lines
            .iter()
            .find(|l| position.y < l.top + l.height)
            .or(self.lines.last())
        else {
            return 0;
        };
        let local_y = (position.y - line.top).min(line.height - px(1.)).max(px(0.));
        let local = point(position.x.max(px(0.)), local_y);
        match line
            .wrapped
            .closest_index_for_position(local, self.line_height)
        {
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
            last_bounds: None,
            is_selecting: false,
            preferred_x: None,
            intercept: Vec::new(),
            was_focused: false,
        }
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
    }

    /// If `key` is intercepted, report it to the owner instead of handling it.
    /// (Called from an app-wide keystroke interceptor, which runs before key
    /// bindings: a plain key-down listener would be too late for e.g. enter.)
    pub fn intercept_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        // Mid-composition (an IME), keys like Enter belong to the IME.
        if self.marked_range.is_none() && self.intercept.iter().any(|k| k == key) {
            cx.emit(TextInputEvent::Key(key.to_owned()));
            true
        } else {
            false
        }
    }

    /// Update the placeholder and intercepted keys (cheap when unchanged).
    pub fn configure(
        &mut self,
        placeholder: &str,
        intercept: &[String],
        _max_lines: u32,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if self.placeholder.as_ref() != placeholder {
            self.placeholder = placeholder.to_owned().into();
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
        let range = self.clamp_offset(range.start)..self.clamp_offset(range.end);
        self.content.replace_range(range.clone(), text);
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

    pub fn set_text(&mut self, text: impl Into<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.content = text.into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    // ---- Actions ----------------------------------------------------------

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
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
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.previous_word_start(self.cursor_offset()), window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word_end(self.cursor_offset()), window, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_word_start(self.cursor_offset()), window, cx);
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.next_word_end(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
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
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_word_start(self.cursor_offset()), window, cx);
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
            let start = if start == self.cursor_offset() {
                self.previous_boundary(start)
            } else {
                start
            };
            self.select_to(start, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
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
            let text = text.replace("\r\n", "\n");
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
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
        if !self.selected_range.is_empty() {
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

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = true;
        let offset = self.index_for_mouse_position(event.position);
        if event.click_count >= 2 {
            let (start, end) = (self.line_start(offset), self.line_end(offset));
            let (start, end) = if event.click_count == 2 {
                self.word_range_at(offset)
            } else {
                (start, end)
            };
            self.move_to(start, window, cx);
            self.select_to(end, window, cx);
        } else if event.modifiers.shift {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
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

    fn move_vertically(&mut self, direction: f32, select: bool, window: &Window, cx: &mut Context<Self>) {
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
        let target = self.clamp_offset(target);
        if select {
            self.select_to(target, window, cx);
        } else {
            self.move_to(target, window, cx);
        }
        self.preferred_x = Some(x);
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.layout.as_ref()) else {
            return 0;
        };
        if self.content.is_empty() {
            return 0;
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
        let mut offset = offset.min(self.content.len());
        while !self.content.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn line_start(&self, offset: usize) -> usize {
        self.content[..offset].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, offset: usize) -> usize {
        self.content[offset..]
            .find('\n')
            .map_or(self.content.len(), |i| offset + i)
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
        trimmed
            .rfind(|c: char| c.is_whitespace() || is_word_separator(c))
            .map_or(0, |i| {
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

fn is_word_separator(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '/' | '\\' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`'
            | '-' | '='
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

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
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
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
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
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        self.marked_range = (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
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
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(InputElement {
                input: cx.entity(),
            })
    }
}

// ---- Element ----------------------------------------------------------------

struct InputElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    layout: InputLayout,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
}

/// Shape `text` into one wrapped line per paragraph.
fn layout_text(
    text: &str,
    runs_for: impl Fn(Range<usize>) -> Vec<TextRun>,
    width: Option<Pixels>,
    window: &mut Window,
) -> InputLayout {
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let line_height = window.line_height();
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
        lines.push(LayoutLine {
            start,
            wrapped,
            top,
            height,
        });
        top += height;
        start += paragraph.len() + 1;
    }
    InputLayout { lines, line_height }
}

/// Build text runs for a slice of the content, underlining IME-marked text.
fn runs_for_range(
    range: Range<usize>,
    base: &TextRun,
    marked: Option<&Range<usize>>,
) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut push = |len: usize, underline: bool| {
        if len > 0 {
            runs.push(TextRun {
                len,
                underline: underline.then(|| UnderlineStyle {
                    color: Some(base.color),
                    thickness: px(1.),
                    wavy: false,
                }),
                ..base.clone()
            });
        }
    };
    match marked {
        Some(m) if m.start < range.end && m.end > range.start => {
            let ms = m.start.max(range.start);
            let me = m.end.min(range.end);
            push(ms - range.start, false);
            push(me - ms, true);
            push(range.end - me, false);
        }
        _ => push(range.len(), false),
    }
    runs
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
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.clone();
        let text_style = window.text_style();
        let layout_id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            });
            let input = input.read(cx);
            let text = if input.content.is_empty() {
                input.placeholder.to_string()
            } else {
                input.content.clone()
            };
            let base = TextRun {
                len: 0,
                font: text_style.font(),
                color: text_style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let layout = layout_text(&text, |r| runs_for_range(r, &base, None), width, window);
            size(width.unwrap_or_default(), layout.height())
        });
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
        let input = self.input.read(cx);
        let style = window.text_style();
        let is_placeholder = input.content.is_empty();
        let (text, color) = if is_placeholder {
            (input.placeholder.to_string(), theme::text_faint())
        } else {
            (input.content.clone(), style.color)
        };
        let base = TextRun {
            len: 0,
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked = input.marked_range.clone();
        let selected = input.selected_range.clone();
        let cursor_offset = if is_placeholder { 0 } else { input.cursor_offset() };

        let layout = layout_text(
            &text,
            |r| runs_for_range(r, &base, marked.as_ref()),
            Some(bounds.size.width),
            window,
        );
        let lh = layout.line_height;

        let cursor = selected.is_empty().then(|| {
            let p = layout.position_for_offset(cursor_offset);
            fill(
                Bounds::new(bounds.origin + p, size(px(1.5), lh)),
                theme::accent(),
            )
        });

        let mut selections = Vec::new();
        if !selected.is_empty() && !is_placeholder {
            let start = layout.position_for_offset(selected.start);
            let end = layout.position_for_offset(selected.end);
            let sel_color = theme::selection();
            let row = |top: Pixels, left: Pixels, right: Pixels| {
                fill(
                    Bounds::from_corners(
                        bounds.origin + point(left, top),
                        bounds.origin + point(right.max(left + px(4.)), top + lh),
                    ),
                    sel_color,
                )
            };
            if start.y == end.y {
                selections.push(row(start.y, start.x, end.x));
            } else {
                selections.push(row(start.y, start.x, bounds.size.width));
                let mut y = start.y + lh;
                while y < end.y {
                    selections.push(row(y, px(0.), bounds.size.width));
                    y += lh;
                }
                selections.push(row(end.y, px(0.), end.x));
            }
        }

        Some(PrepaintState {
            layout,
            cursor,
            selections,
        })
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
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        for selection in state.selections {
            window.paint_quad(selection);
        }
        let lh = state.layout.line_height;
        for line in &state.layout.lines {
            let _ = line.wrapped.paint(
                bounds.origin + point(px(0.), line.top),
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
        self.input.update(cx, |input, _| {
            input.layout = Some(state.layout);
            input.last_bounds = Some(bounds);
        });
    }
}
