//! Editing in a file view, once its file has a draft (`crate::textfiles::drafts`):
//! the caret and selection by column, the `edit-` keys, the mouse, the
//! IME, copy, cut and paste.
//!
//! Positions are bytes of a line; the view draws lines with tabs as four
//! spaces (`expand_tabs`) on a monospace grid, wide characters two columns,
//! so a column is found from the expanded line without laying it out.

use std::{ops::Range, time::Instant};

use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, KeyBinding, Pixels, Point, UTF16Selection,
    Window, point, px, size,
};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use super::{FileView, Verb, verb_for, wrap_rows};
use crate::{
    highlight::expand_tabs,
    textfiles::{
        Source,
        draft::{Draft, Kind, Motion, Pos, Sel},
        drafts,
    },
    ui::text_input,
};

/// What an `edit-` key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Move the caret; extending the selection (`true`) or not.
    Move(Step, bool),
    /// Delete the selection, or from the caret to where the motion goes.
    Delete(Motion),
    SelectAll,
    Newline,
    Tab,
    Undo,
    Redo,
    Cut,
    Paste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    To(Motion),
    Up,
    Down,
    PageUp,
    PageDown,
}

const STEPS: [(&str, Step); 12] = [
    ("left", Step::To(Motion::Left)),
    ("right", Step::To(Motion::Right)),
    ("word-left", Step::To(Motion::WordLeft)),
    ("word-right", Step::To(Motion::WordRight)),
    ("line-start", Step::To(Motion::LineStart)),
    ("line-end", Step::To(Motion::LineEnd)),
    ("top", Step::To(Motion::Top)),
    ("bottom", Step::To(Motion::Bottom)),
    ("up", Step::Up),
    ("down", Step::Down),
    ("page-up", Step::PageUp),
    ("page-down", Step::PageDown),
];

const OTHERS: [(&str, Edit); 12] = [
    ("delete-back", Edit::Delete(Motion::Left)),
    ("delete-forward", Edit::Delete(Motion::Right)),
    ("delete-word-back", Edit::Delete(Motion::WordLeft)),
    ("delete-word-forward", Edit::Delete(Motion::WordRight)),
    ("delete-line-start", Edit::Delete(Motion::LineStart)),
    ("select-all", Edit::SelectAll),
    ("newline", Edit::Newline),
    ("tab", Edit::Tab),
    ("undo", Edit::Undo),
    ("redo", Edit::Redo),
    ("cut", Edit::Cut),
    ("paste", Edit::Paste),
];

/// An `edit-` action by name: "edit-left", "edit-select-word-right",
/// "edit-delete-back"…
pub fn parse(name: &str) -> Option<Edit> {
    let name = name.strip_prefix("edit-")?;
    let step = |n: &str| STEPS.iter().find(|(s, _)| *s == n).map(|(_, step)| *step);
    if let Some(edit) = OTHERS.iter().find(|(n, _)| *n == name) {
        return Some(edit.1);
    }
    match name.strip_prefix("select-") {
        Some(rest) => step(rest).map(|s| Edit::Move(s, true)),
        None => step(name).map(|s| Edit::Move(s, false)),
    }
}

/// The `edit-` keys until a plugin sets its own (`file-view-keys`).
pub const DEFAULT_KEYS: [(&str, &str); 42] = [
    ("left", "edit-left"),
    ("right", "edit-right"),
    ("up", "edit-up"),
    ("down", "edit-down"),
    ("shift-left", "edit-select-left"),
    ("shift-right", "edit-select-right"),
    ("shift-up", "edit-select-up"),
    ("shift-down", "edit-select-down"),
    ("alt-left", "edit-word-left"),
    ("alt-right", "edit-word-right"),
    ("alt-shift-left", "edit-select-word-left"),
    ("alt-shift-right", "edit-select-word-right"),
    ("cmd-left", "edit-line-start"),
    ("cmd-right", "edit-line-end"),
    ("home", "edit-line-start"),
    ("end", "edit-line-end"),
    ("cmd-shift-left", "edit-select-line-start"),
    ("cmd-shift-right", "edit-select-line-end"),
    ("shift-home", "edit-select-line-start"),
    ("shift-end", "edit-select-line-end"),
    ("cmd-up", "edit-top"),
    ("cmd-down", "edit-bottom"),
    ("cmd-shift-up", "edit-select-top"),
    ("cmd-shift-down", "edit-select-bottom"),
    ("pageup", "edit-page-up"),
    ("pagedown", "edit-page-down"),
    ("shift-pageup", "edit-select-page-up"),
    ("shift-pagedown", "edit-select-page-down"),
    ("backspace", "edit-delete-back"),
    ("shift-backspace", "edit-delete-back"),
    ("delete", "edit-delete-forward"),
    ("alt-backspace", "edit-delete-word-back"),
    ("alt-delete", "edit-delete-word-forward"),
    ("cmd-backspace", "edit-delete-line-start"),
    ("enter", "edit-newline"),
    ("shift-enter", "edit-newline"),
    ("tab", "edit-tab"),
    ("cmd-a", "edit-select-all"),
    ("cmd-z", "edit-undo"),
    ("cmd-shift-z", "edit-redo"),
    ("cmd-x", "edit-cut"),
    ("cmd-v", "edit-paste"),
];

/// The key context of a file view with a draft: the app's text keys (⌘Z,
/// ⌘V…) come as text-input actions there, ahead of plugins' commands, and
/// do what the plugin's keys say ([`FileView::text_action`]).
pub const CONTEXT: &str = "FileEdit";

pub fn bind_keys(cx: &mut gpui::App) {
    use crate::plugins::keys::binding;
    let c = Some(CONTEXT);
    let bindings: [KeyBinding; 5] = [
        binding("cmd-a", text_input::SelectAll, c),
        binding("cmd-x", text_input::Cut, c),
        binding("cmd-v", text_input::Paste, c),
        binding("cmd-z", text_input::Undo, c),
        binding("cmd-shift-z", text_input::Redo, c),
    ];
    cx.bind_keys(bindings);
}

/// Typed while the draft loads, applied once it's there.
pub enum Queued {
    Text(String),
    Edit(Edit),
    /// The click that started the load: the caret goes there.
    Press(Pos),
}

// ---- Columns ------------------------------------------------------------------------

/// Where byte `byte` of `line` is once its tabs are expanded.
pub fn expanded(line: &str, byte: usize) -> usize {
    let byte = byte.min(line.len());
    byte + 3 * line.as_bytes()[..byte].iter().filter(|b| **b == b'\t').count()
}

/// The byte of `line` at `at` in its expanded form; in a tab, its nearer
/// side.
pub fn collapse(line: &str, at: usize) -> usize {
    let mut x = 0;
    for (i, c) in line.char_indices() {
        let w = if c == '\t' { 4 } else { c.len_utf8() };
        if at < x + w {
            return if c == '\t' && at - x >= 2 { i + 1 } else { i };
        }
        x += w;
    }
    line.len()
}

/// The place in row `row` of expanded `text` nearest column `col`.
pub fn byte_at_col(text: &str, row: Range<usize>, col: usize) -> usize {
    let mut width = 0;
    let Some(part) = text.get(row.clone()) else { return row.end.min(text.len()) };
    for (i, c) in part.char_indices() {
        let w = c.width().unwrap_or(0);
        if w > 0 && width >= col {
            return row.start + i;
        }
        width += w;
    }
    row.end
}

/// Columns `range` of `text` takes.
pub fn cols(text: &str, range: Range<usize>) -> usize {
    text.get(range).map_or(0, |part| part.width())
}

/// Which of `rows` holds `at` (a row's end is the next one's start).
fn row_of(rows: &[Range<usize>], at: usize) -> usize {
    rows.iter().rposition(|r| r.start <= at).unwrap_or(0)
}

/// What one line shows of the draft: the selection and caret, in the
/// line's expanded bytes.
#[derive(Default)]
pub struct LineEdit {
    /// The selection on this line, and whether it goes on past its end.
    pub selected: Option<(Range<usize>, bool)>,
    pub caret: Option<usize>,
    pub marked: Option<Range<usize>>,
}

impl LineEdit {
    pub fn of(line: u64, text: &str, sel: Sel, marked: Option<(Pos, Pos)>) -> LineEdit {
        let line = usize::try_from(line).unwrap_or(usize::MAX);
        let span = |(from, to): (Pos, Pos)| {
            (from.line <= line && line <= to.line).then(|| {
                let start = if from.line == line { expanded(text, from.byte) } else { 0 };
                let end = if to.line == line {
                    expanded(text, to.byte)
                } else {
                    expanded(text, text.len())
                };
                (start..end, to.line > line)
            })
        };
        LineEdit {
            selected: span(sel.range()).filter(|(r, past)| !r.is_empty() || *past),
            caret: (sel.head.line == line).then(|| expanded(text, sel.head.byte)),
            marked: marked.and_then(span).map(|(r, _)| r),
        }
    }
}

// ---- The view -----------------------------------------------------------------------

impl FileView {
    /// The view's file has a draft, loaded or loading.
    pub(super) fn editing(&self, cx: &gpui::App) -> bool {
        drafts::exists(&self.key, cx)
    }

    /// A view of an editable file got the keyboard: load its draft.
    pub(super) fn focused(&mut self, cx: &mut Context<Self>) {
        if self.can_edit() {
            self.load_asked = true;
            let key = self.key.clone();
            cx.defer(move |cx| drafts::focus(&key, cx));
        }
    }

    /// The plugin lets this view edit its file, and the file can be.
    pub(super) fn can_edit(&self) -> bool {
        self.file.edit.load(std::sync::atomic::Ordering::Relaxed) && self.file.editable().is_ok()
    }

    pub(super) fn blurred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let still = super::views_of(&self.key, Some(cx.entity_id()), cx)
            .iter()
            .any(|v| v.read(cx).focus.is_focused(window));
        self.marked = None;
        self.load_asked = false;
        let key = self.key.clone();
        cx.defer(move |cx| drafts::blur(&key, still, cx));
    }

    /// The rows line text `text` (expanded) is drawn in.
    fn rows(&self, text: &str) -> Vec<Range<usize>> {
        if self.wrap {
            wrap_rows(text, self.cols)
        } else {
            std::iter::once(0..text.len()).collect()
        }
    }

    /// Change the draft with `f`, which returns the first line it changed,
    /// if it did; the views of the draft redraw from there.
    fn change(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Draft, Instant) -> Option<usize>,
    ) {
        let changed = drafts::update(&self.key, cx, |d| f(d, Instant::now()));
        if let Some(Some(first)) = changed {
            self.goal = None;
            self.draft_changed(Some(first), cx);
            super::redraw(&self.key, Some(first), Some(cx.entity_id()), cx);
            drafts::edited(&self.key, cx);
        }
        self.reveal_caret(cx);
        cx.notify();
    }

    /// Do what an `edit-` key asked.
    pub(super) fn edit(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let Some(draft) = drafts::get(&self.key, cx) else {
            if self.editing(cx) {
                self.queued.push(Queued::Edit(edit));
            }
            return;
        };
        let rows = self.page().saturating_sub(1).max(1);
        match edit {
            Edit::Move(Step::Up, select) => self.vertical(-1, select, cx),
            Edit::Move(Step::Down, select) => self.vertical(1, select, cx),
            Edit::Move(Step::PageUp, select) => {
                self.vertical(-i64::try_from(rows).unwrap_or(1), select, cx)
            }
            Edit::Move(Step::PageDown, select) => {
                self.vertical(i64::try_from(rows).unwrap_or(1), select, cx)
            }
            Edit::Move(Step::To(motion), select) => {
                let sel = draft.sel;
                let to = match motion {
                    // Left and right with a selection go to its ends.
                    Motion::Left if !select && !sel.is_empty() => sel.range().0,
                    Motion::Right if !select && !sel.is_empty() => sel.range().1,
                    _ => draft.moved(sel.head, motion),
                };
                self.change(cx, |d, _| {
                    d.move_to(to, select);
                    None
                });
            }
            Edit::Delete(motion) => self.change(cx, |d, now| d.delete(motion, now)),
            Edit::SelectAll => self.change(cx, |d, _| {
                d.select_all();
                None
            }),
            Edit::Newline => {
                self.change(cx, |d, now| Some(d.insert(d.line_ending, Kind::Typing, now)))
            }
            Edit::Tab => self.change(cx, |d, now| Some(d.insert(d.indent, Kind::Typing, now))),
            Edit::Undo => self.change(cx, |d, _| d.undo()),
            Edit::Redo => self.change(cx, |d, _| d.redo()),
            Edit::Cut => {
                if !draft.sel.is_empty() {
                    self.copy_selection(cx);
                    self.change(cx, |d, now| Some(d.insert("", Kind::Other, now)));
                }
            }
            Edit::Paste => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                if let Some(text) = text {
                    self.change(cx, |d, now| Some(d.paste(&text, now)));
                }
            }
        }
    }

    /// Type `text` (from the input handler).
    fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if drafts::get(&self.key, cx).is_none() {
            self.queued.push(Queued::Text(text.to_owned()));
            return;
        }
        self.change(cx, |d, now| Some(d.insert(text, Kind::Typing, now)));
    }

    /// The draft is there: apply what was typed while it loaded.
    pub(super) fn apply_queued(&mut self, cx: &mut Context<Self>) {
        for queued in std::mem::take(&mut self.queued) {
            match queued {
                Queued::Text(text) => self.type_text(&text, cx),
                Queued::Edit(edit) => self.edit(edit, cx),
                Queued::Press(at) => self.change(cx, |d, _| {
                    d.move_to(at, false);
                    None
                }),
            }
        }
    }

    /// Move the caret `rows` rows down (up when negative), keeping to the
    /// column it started at; past the first or last row, to that end.
    fn vertical(&mut self, rows: i64, select: bool, cx: &mut Context<Self>) {
        let Some(draft) = drafts::get(&self.key, cx) else { return };
        let head = draft.sel.head;
        let line = draft.line(head.line).into_owned();
        let text = expand_tabs(&line);
        let at = expanded(&line, head.byte);
        let here = self.rows(&text);
        let row = row_of(&here, at);
        let col = self.goal.unwrap_or_else(|| cols(&text, here[row].start..at));
        let from = (head.line as u64, row as u64);
        let n = rows.unsigned_abs();
        let (to, short) = if rows < 0 { self.back(from, n) } else { self.forward(from, n) };
        let to = if short > 0 && to == from {
            draft.moved(head, if rows < 0 { Motion::Top } else { Motion::Bottom })
        } else {
            let line = self.source.line(to.0);
            let text = expand_tabs(&line);
            let rows = self.rows(&text);
            let row = rows[usize::try_from(to.1).unwrap_or(0).min(rows.len() - 1)].clone();
            Pos::new(
                usize::try_from(to.0).unwrap_or(0),
                collapse(&line, byte_at_col(&text, row, col)),
            )
        };
        self.change(cx, |d, _| {
            d.move_to(to, select);
            None
        });
        self.goal = Some(col);
    }

    /// Scroll the least it takes to show the caret.
    fn reveal_caret(&mut self, cx: &gpui::App) {
        let Some(head) = drafts::get(&self.key, cx).map(|d| d.sel.head) else { return };
        let line = self.source.line(head.line as u64);
        let text = expand_tabs(&line);
        let at = expanded(&line, head.byte);
        let rows = self.rows(&text);
        let row = row_of(&rows, at);
        let pos = (head.line as u64, row as u64);
        let top = (self.top, self.row);
        if pos < top || (pos == top && self.shift > 0.) {
            self.set_pos(pos);
        } else {
            let (bottom, _) = self.forward(top, self.page() - 1);
            if pos > bottom {
                let top = self.back(pos, self.page() - 1).0;
                self.set_pos(top);
            }
        }
        if !self.wrap {
            let x = cols(&text, 0..at) as f32 * self.char_w;
            let width = self.bounds.map_or(400., |b| f32::from(b.size.width))
                - self.text_x()
                - super::SCROLLBAR_W;
            let margin = self.char_w * 4.;
            if x < self.left {
                self.left = (x - margin).max(0.);
            } else if x > self.left + width - self.char_w {
                self.left = x - width + margin;
            }
        }
    }

    /// Where text starts in the view, px from its left edge.
    fn text_x(&self) -> f32 {
        (if self.line_numbers { self.gutter_w } else { 0. }) + self.char_w
    }

    /// The place at `local` (px from the view's top left), as last drawn.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "floored or rounded, and at least 0: a row and a column on screen"
    )]
    pub(super) fn pos_at(&self, local: Point<Pixels>) -> Option<Pos> {
        let ix = ((f32::from(local.y) + self.shift) / self.line_h).floor().max(0.) as usize;
        let &(line, start) = self.drawn.get(ix).or_else(|| self.drawn.last())?;
        let text = self.source.line(line);
        let expanded = expand_tabs(&text);
        let rows = self.rows(&expanded);
        let row = rows[row_of(&rows, start)].clone();
        let col = ((f32::from(local.x) - self.text_x() + self.left) / self.char_w).round().max(0.)
            as usize;
        Some(Pos::new(
            usize::try_from(line).ok()?,
            collapse(&text, byte_at_col(&expanded, row, col)),
        ))
    }

    /// Where `at` is drawn, px from the view's top left, if it's on screen.
    fn xy_of(&self, at: Pos) -> Option<(f32, f32)> {
        let line = self.source.line(at.line as u64);
        let text = expand_tabs(&line);
        let byte = expanded(&line, at.byte);
        let ix = self.drawn.iter().rposition(|&(l, start)| l == at.line as u64 && start <= byte)?;
        let x =
            self.text_x() + cols(&text, self.drawn[ix].1..byte) as f32 * self.char_w - self.left;
        Some((x, ix as f32 * self.line_h - self.shift))
    }

    /// A press in the text: place the caret, select a word (double click)
    /// or extend the selection (shift).
    pub(super) fn press(
        &mut self,
        local: Point<Pixels>,
        clicks: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.pos_at(local) else { return };
        self.change(cx, |d, _| {
            if clicks == 2 {
                d.sel = d.word_at(at);
                d.break_merge();
            } else {
                d.move_to(at, shift);
            }
            None
        });
    }

    /// The pointer dragged to `local`: the selection follows it.
    pub(super) fn drag_text(&mut self, local: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(at) = self.pos_at(local) {
            self.change(cx, |d, _| {
                d.move_to(at, true);
                None
            });
        }
    }

    /// Copy the selection, all of it, read from the rope on a background
    /// thread.
    pub(super) fn copy_selection(&self, cx: &mut Context<Self>) {
        let Some(draft) = drafts::get(&self.key, cx) else { return };
        let (from, to) = draft.sel.range();
        let (rope, range) = (draft.rope.clone(), draft.char_at(from)..draft.char_at(to));
        if range.is_empty() {
            return;
        }
        let read = cx.background_executor().spawn(async move { rope.slice(range).to_string() });
        cx.spawn(async move |_, cx| {
            let text = read.await;
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
        })
        .detach();
    }

    /// A text-input action (⌘Z, ⌘V…, see [`CONTEXT`]) for `keys`: what the
    /// plugin's keys say `keys` does, else it passes on (to the layout's
    /// undo, say).
    pub(super) fn text_action(&mut self, keys: &str, cx: &mut Context<Self>) {
        match verb_for(&self.plugin, keys, true, cx) {
            Some(Verb::Edit(edit)) => self.edit(edit, cx),
            _ => cx.propagate(),
        }
    }

    /// Code moved the cursor to `line` (`file-view-scroll`, a match): with
    /// a draft, the caret goes to its start.
    pub(super) fn caret_to_line(&mut self, line: u64, cx: &mut Context<Self>) {
        let at = Pos::new(usize::try_from(line).unwrap_or(usize::MAX), 0);
        drafts::update(&self.key, cx, |d| d.move_to(at, false));
    }

    /// The draft as the IME sees it.
    fn draft<'a>(&self, cx: &'a gpui::App) -> Option<&'a Draft> {
        drafts::get(&self.key, cx)
    }
}

impl EntityInputHandler for FileView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let d = self.draft(cx)?;
        let (from, to) = (d.at_utf16(range.start), d.at_utf16(range.end));
        *actual = Some(d.to_utf16(from)..d.to_utf16(to));
        Some(d.text(from, to))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let d = self.draft(cx)?;
        let (from, to) = d.sel.range();
        Some(UTF16Selection {
            range: d.to_utf16(from)..d.to_utf16(to),
            reversed: d.sel.head < d.sel.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let ((from, to), d) = (self.marked?, self.draft(cx)?);
        Some(d.to_utf16(from)..d.to_utf16(to))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        drafts::update(&self.key, cx, Draft::break_merge);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.marked.take();
        if range.is_none() && composing.is_none() {
            self.type_text(text, cx);
            return;
        }
        // Committing a composition merges into its step, which then ends.
        let kind = if composing.is_some() { Kind::Compose } else { Kind::Typing };
        self.change(cx, |d, now| {
            let (from, to) = match range {
                Some(r) => (d.at_utf16(r.start), d.at_utf16(r.end)),
                None => composing.unwrap_or_else(|| d.sel.range()),
            };
            let first = d.replace(from, to, text, kind, now);
            if kind == Kind::Compose {
                d.break_merge();
            }
            Some(first)
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.marked;
        let mut marked = None;
        self.change(cx, |d, now| {
            let (from, to) = match (range, composing) {
                (Some(r), _) => (d.at_utf16(r.start), d.at_utf16(r.end)),
                (None, Some(m)) => m,
                (None, None) => d.sel.range(),
            };
            // A composition starting is a step of its own.
            if composing.is_none() {
                d.break_merge();
            }
            let start = from.min(to);
            let first = d.replace(from, to, text, Kind::Compose, now);
            marked = (!text.is_empty()).then_some((start, d.sel.head));
            if let Some(sel) = selected {
                let base = d.to_utf16(start);
                let len = text.encode_utf16().count();
                d.sel = Sel {
                    anchor: d.at_utf16(base + sel.start.min(len)),
                    head: d.at_utf16(base + sel.end.min(len)),
                };
            }
            Some(first)
        });
        self.marked = marked;
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let at = self.draft(cx)?.at_utf16(range.start);
        let (x, y) = self.xy_of(at)?;
        Some(Bounds::new(
            bounds.origin + point(px(x), px(y)),
            size(px(self.char_w), px(self.line_h)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        at: Point<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let local = at - self.bounds?.origin;
        let pos = self.pos_at(local)?;
        Some(self.draft(cx)?.to_utf16(pos))
    }
}

/// The text a view shows: its draft's when it has one.
pub fn source_of(view: &FileView, cx: &gpui::App) -> Source {
    match drafts::get(&view.key, cx) {
        Some(d) => Source::Draft(d.rope.clone()),
        None => Source::Disk(view.file.clone()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{AppContext as _, TestAppContext};

    use super::*;
    use crate::{
        plugins::keys,
        textfiles::{self, TextFile},
    };

    #[test]
    fn maps_tabs_and_columns_on_wrapped_rows() {
        let line = "ab\tcd";
        assert_eq!(expanded(line, 3), 6, "after the tab");
        // Inside the tab's four spaces: its nearer side.
        assert_eq!((collapse(line, 3), collapse(line, 4), collapse(line, 6)), (2, 3, 3));
        let text = expand_tabs(line);
        let rows = wrap_rows(&text, 4);
        assert_eq!(rows, [0..4, 4..8]);
        // The caret after the tab is on the second row, two columns in.
        let at = expanded(line, 3);
        assert_eq!((row_of(&rows, at), cols(&text, rows[1].start..at)), (1, 2));
        // A click at column 3 of that row is before the "d".
        assert_eq!(collapse(line, byte_at_col(&text, rows[1].clone(), 3)), 4);
        // Wide characters take two columns.
        assert_eq!(byte_at_col("日本", 0..6, 2), 3);
        assert_eq!(byte_at_col("日本", 0..6, 9), 6);
        // What a line draws of a selection from line 0 to line 1.
        let sel = Sel { anchor: Pos::new(0, 1), head: Pos::new(1, 3) };
        let first = LineEdit::of(0, line, sel, None);
        assert_eq!((first.selected, first.caret), (Some((1..8, true)), None));
        let second = LineEdit::of(1, line, sel, Some((Pos::new(1, 0), Pos::new(1, 2))));
        assert_eq!(
            (second.selected, second.caret, second.marked),
            (Some((0..6, false)), Some(6), Some(0..2))
        );
    }

    #[test]
    fn names_every_edit_action_and_binds_defaults() {
        for (key, action) in DEFAULT_KEYS {
            assert!(parse(action).is_some(), "{action}");
            assert_eq!(keys::normalize(key).as_deref(), Some(key), "{key}");
        }
        assert_eq!(
            parse("edit-select-word-left"),
            Some(Edit::Move(Step::To(Motion::WordLeft), true))
        );
        assert_eq!(parse("edit-select-all"), Some(Edit::SelectAll));
        assert_eq!(parse("edit-delete-back"), Some(Edit::Delete(Motion::Left)));
        assert_eq!((parse("select-all"), parse("edit-nope")), (None, None));
        assert_eq!(Verb::parse("edit-undo"), Some(Verb::Edit(Edit::Undo)));
    }

    #[test]
    fn keys_do_what_they_do_with_a_draft_or_without() {
        let app = TestAppContext::single();
        app.update(|cx| {
            assert_eq!(verb_for("p", "up", false, cx), Some(Verb::CursorUp));
            assert_eq!(
                verb_for("p", "up", true, cx),
                Some(Verb::Edit(Edit::Move(Step::Up, false)))
            );
            assert_eq!(verb_for("p", "space", true, cx), None, "typed");
            assert_eq!(verb_for("p", "cmd-c", true, cx), Some(Verb::Copy));
            super::super::set_keys(
                "p",
                vec![("cmd-z".into(), "edit-undo".into()), ("down".into(), "cursor-down".into())],
                cx,
            );
            assert_eq!(verb_for("p", "down", true, cx), None);
            assert_eq!(verb_for("p", "down", false, cx), Some(Verb::CursorDown));
            assert_eq!(verb_for("p", "cmd-z", true, cx), Some(Verb::Edit(Edit::Undo)));
            assert_eq!(verb_for("p", "cmd-z", false, cx), None);
        });
    }

    #[test]
    fn types_while_loading_then_composes() {
        let dir = std::env::temp_dir().join(format!("hal-fv-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ime.txt");
        std::fs::write(&path, "\tc\n").unwrap();
        let file = TextFile::open(&path).unwrap();
        for _ in 0..500 {
            if file.is_indexed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        textfiles::open_as("test-ime", 1, file.clone());
        file.edit.store(true, std::sync::atomic::Ordering::Relaxed);
        let key = textfiles::draft_key("test-ime", &file);

        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let view = cx.update(|_, cx| {
            let view = cx.new(|cx| FileView::new("test-ime", 1, file.clone(), cx));
            cx.default_global::<super::super::Store>()
                .views
                .insert(("test-ime".into(), 1), view.clone());
            view
        });
        // Typed before the draft has loaded: kept, and typed after.
        cx.update(|window, cx| {
            drafts::focus(&key, cx);
            view.update(cx, |v, cx| v.replace_text_in_range(None, "x", window, cx));
        });
        cx.run_until_parked();
        let text = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| drafts::get(&key, cx).unwrap().rope.to_string())
        };
        assert_eq!(text(cx), "x\tc\n");
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.edit(Edit::Move(Step::To(Motion::Right), false), cx);
                v.replace_and_mark_text_in_range(None, "に", None, window, cx);
                assert_eq!(v.marked_text_range(window, cx), Some(2..3), "after x and the tab");
                v.replace_and_mark_text_in_range(None, "日本", Some(2..2), window, cx);
                assert_eq!(v.marked_text_range(window, cx), Some(2..4));
                assert_eq!(v.selected_text_range(false, window, cx).map(|s| s.range), Some(4..4));
                v.replace_text_in_range(None, "日本", window, cx);
                assert_eq!(v.marked_text_range(window, cx), None);
                v.replace_text_in_range(None, "!", window, cx);
            });
        });
        assert_eq!(text(cx), "x\t日本!c\n");
        cx.update(|_, cx| view.update(cx, |v, cx| v.edit(Edit::Undo, cx)));
        assert_eq!(text(cx), "x\t日本c\n", "the composition ended: typing after it is a step");
        cx.update(|_, cx| view.update(cx, |v, cx| v.edit(Edit::Undo, cx)));
        assert_eq!(text(cx), "x\tc\n", "one composition, one step");
        // Typed while a load that then stopped ran: not typed into the next.
        cx.update(|window, cx| {
            // Dropped and, being focused, loaded again from disk.
            drafts::resolve(&key, false, cx);
            view.update(cx, |v, cx| v.replace_text_in_range(None, "q", window, cx));
            drafts::blur(&key, false, cx);
            drafts::focus(&key, cx);
        });
        cx.run_until_parked();
        assert_eq!(text(cx), "\tc\n");
        textfiles::close_plugin("test-ime");
    }
}
