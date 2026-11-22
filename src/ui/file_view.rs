//! The native element behind the `file-view` node: a read-only view of a
//! text file of any size, opened by a plugin with `file-open` (see
//! `crate::textfiles`).
//!
//! Only the lines on screen are drawn, and the position is a line number
//! (`u64`), not a pixel offset. GPUI's lists keep the scroll offset in `f32`
//! pixels, which can't address line 10,000,000 (1.8e8 px) to the pixel, so
//! this view scrolls by itself: the wheel and keys move `top`, and it draws
//! its own scrollbar.
//!
//! There's a cursor line (clicked, moved with the keys, or gone to from
//! code) and a selection of whole lines from an anchor to the cursor
//! (dragged, or extended with shift). What each key does is up to the
//! plugin (`file-view-keys`); [`DEFAULT_KEYS`] until it says. The matches of
//! the file's search (`file-find`) are highlighted in the lines on screen.
//!
//! A file being written to grows on screen (`crate::textfiles` watches it).
//! Scrolled to the end, the view stays at the end as lines arrive, like
//! `tail -f`; scrolled anywhere else, it stays put.
//!
//! Lines are coloured by language (`crate::highlight`): guessed from the
//! file's name and first line, or set by the plugin (`file-view-language`).
//! Blocks are highlighted on a background thread; until one is ready its
//! lines are drawn plain.
//!
//! Like terminals, each (plugin, file handle) gets one `FileView` entity in a
//! global map, so the position survives re-renders and hot reloads. It's
//! dropped once the plugin closes the file.

use std::{collections::HashMap, ops::Range, sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle, Entity,
    FocusHandle, Font, FontFeatures, FontStyle, FontWeight, Global, HighlightStyle,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement, Pixels, Render, ScrollEvent, SharedString, Styled, StyledText, Window, canvas,
    div, prelude::FluentBuilder as _, px,
};

use crate::{
    highlight::{FileHighlights, Language, Spans, expand_tabs},
    plugins::{keys, runtime::t},
    textfiles::{self, Find, STRIDE, TextFile},
    ui::{text_input, theme},
};

/// The app's mono size (code blocks and terminals use it too).
const DEFAULT_FONT_SIZE: f32 = 12.5;
const LINE_HEIGHT: f32 = 1.5;
const SCROLLBAR_W: f32 = 10.;
const MIN_THUMB: f32 = 24.;
/// Lines kept above a line scrolled to from code.
const CONTEXT_ABOVE: u64 = 3;
/// How often to re-read the line count while the file is being indexed or
/// searched.
const INDEX_POLL: Duration = Duration::from_millis(150);
/// How often to look whether the file grew, once it's indexed.
const GROWTH_POLL: Duration = Duration::from_millis(500);
/// Each line copied is cut here.
const COPY_LINE_LIMIT: usize = 1 << 20;
/// Copying a selection stops once it has this many bytes.
const COPY_LIMIT: usize = 32 << 20;
/// The most key bindings a plugin can set (`file-view-keys`).
const MAX_KEYS: usize = 128;

/// What a key can do in a file view (`file-view-keys` names them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    CursorUp,
    CursorDown,
    PageUp,
    PageDown,
    Top,
    Bottom,
    SelectUp,
    SelectDown,
    SelectPageUp,
    SelectPageDown,
    SelectTop,
    SelectBottom,
    SelectAll,
    Copy,
    ClearSelection,
    ScrollLeft,
    ScrollRight,
}

impl Verb {
    const ALL: [(&'static str, Verb); 17] = [
        ("cursor-up", Verb::CursorUp),
        ("cursor-down", Verb::CursorDown),
        ("page-up", Verb::PageUp),
        ("page-down", Verb::PageDown),
        ("top", Verb::Top),
        ("bottom", Verb::Bottom),
        ("select-up", Verb::SelectUp),
        ("select-down", Verb::SelectDown),
        ("select-page-up", Verb::SelectPageUp),
        ("select-page-down", Verb::SelectPageDown),
        ("select-top", Verb::SelectTop),
        ("select-bottom", Verb::SelectBottom),
        ("select-all", Verb::SelectAll),
        ("copy", Verb::Copy),
        ("clear-selection", Verb::ClearSelection),
        ("scroll-left", Verb::ScrollLeft),
        ("scroll-right", Verb::ScrollRight),
    ];

    fn parse(name: &str) -> Option<Verb> {
        Verb::ALL.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }
}

/// The keys until a plugin sets its own (`file-view-keys`).
const DEFAULT_KEYS: [(&str, Verb); 22] = [
    ("up", Verb::CursorUp),
    ("down", Verb::CursorDown),
    ("pageup", Verb::PageUp),
    ("pagedown", Verb::PageDown),
    ("space", Verb::PageDown),
    ("home", Verb::Top),
    ("end", Verb::Bottom),
    ("cmd-up", Verb::Top),
    ("cmd-down", Verb::Bottom),
    ("shift-up", Verb::SelectUp),
    ("shift-down", Verb::SelectDown),
    ("shift-pageup", Verb::SelectPageUp),
    ("shift-pagedown", Verb::SelectPageDown),
    ("shift-home", Verb::SelectTop),
    ("shift-end", Verb::SelectBottom),
    ("cmd-shift-up", Verb::SelectTop),
    ("cmd-shift-down", Verb::SelectBottom),
    ("cmd-a", Verb::SelectAll),
    ("cmd-c", Verb::Copy),
    ("escape", Verb::ClearSelection),
    ("left", Verb::ScrollLeft),
    ("right", Verb::ScrollRight),
];

pub fn element(plugin: &str, spec: &t::FileViewSpec, cx: &mut App) -> AnyElement {
    if !cx.has_global::<Store>() {
        cx.set_global(Store::default());
    }
    sweep(cx);
    let key = (plugin.to_owned(), spec.file);
    let view = match cx.global::<Store>().views.get(&key).cloned() {
        Some(view) => view,
        None => {
            let Some(file) = textfiles::get(plugin, spec.file) else {
                return div()
                    .size_full()
                    .p_3()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child(format!("No open file {}", spec.file))
                    .into_any_element();
            };
            let pending = cx.global_mut::<Store>().pending.remove(&key);
            let choice = cx.global_mut::<Store>().languages.remove(&key);
            let view = cx.new(|cx| {
                let mut view = FileView::new(plugin, spec.file, file, cx);
                if let Some(line) = pending {
                    view.go_to(line);
                }
                if let Some(choice) = choice {
                    view.choice = choice;
                }
                view
            });
            cx.global_mut::<Store>().views.insert(key, view.clone());
            view
        }
    };
    let font_size = spec.font_size.filter(|s| *s >= 4.).unwrap_or(DEFAULT_FONT_SIZE);
    let line_numbers = spec.line_numbers;
    view.update(cx, |v, cx| {
        if v.font_size != font_size || v.line_numbers != line_numbers {
            v.font_size = font_size;
            v.line_numbers = line_numbers;
            cx.notify();
        }
    });
    view.into_any_element()
}

/// `file-view-scroll`: show `line` near the top of the plugin's views of the
/// file, or of the next one it draws, with the cursor on it.
pub fn scroll(plugin: &str, handle: u32, line: u64, cx: &mut App) {
    if !cx.has_global::<Store>() {
        cx.set_global(Store::default());
    }
    let key = (plugin.to_owned(), handle);
    match cx.global::<Store>().views.get(&key).cloned() {
        Some(view) => view.update(cx, |v, cx| {
            v.go_to(line);
            cx.notify();
        }),
        None => {
            cx.global_mut::<Store>().pending.insert(key, line);
        }
    }
}

/// `file-find-next`: put the cursor on `line` and scroll only as far as it
/// takes to show it with some context.
pub fn reveal(plugin: &str, handle: u32, line: u64, cx: &mut App) {
    if let Some(file) = textfiles::get(plugin, handle) {
        *file.pending_cursor.lock().unwrap() = None;
    }
    let view = cx.try_global::<Store>().and_then(|s| s.views.get(&(plugin.to_owned(), handle)).cloned());
    match view {
        Some(view) => view.update(cx, |v, cx| {
            v.anchor = None;
            v.cursor = Some(line);
            if line < v.top || line >= v.top + v.page() {
                v.top = line.saturating_sub(v.page() / 3);
                v.shift = 0.;
            }
            cx.notify();
        }),
        None => scroll(plugin, handle, line, cx),
    }
}

/// `file-view-keys`: what keys do in `plugin`'s file views. Unknown actions
/// and keystrokes that don't parse are dropped.
pub fn set_keys(plugin: &str, bindings: Vec<(String, String)>, cx: &mut App) {
    let parsed: Vec<(String, Verb)> = bindings
        .into_iter()
        .take(MAX_KEYS)
        .filter_map(|(key, action)| Some((keys::normalize(&key)?, Verb::parse(&action)?)))
        .collect();
    cx.default_global::<Store>().keys.insert(plugin.to_owned(), parsed);
}

/// `set-file-view-language`: highlight `plugin`'s view of file `handle` as
/// `language` (a name or an extension; "Plain Text" for none), or guess
/// again (`None`). An unknown language is plain text.
pub fn set_language(plugin: &str, handle: u32, language: Option<&str>, cx: &mut App) {
    let choice = match language {
        None => Choice::Auto,
        Some(name) => Language::named(name).map_or(Choice::Off, Choice::Set),
    };
    let key = (plugin.to_owned(), handle);
    match cx.default_global::<Store>().views.get(&key).cloned() {
        Some(view) => view.update(cx, |v, cx| {
            v.choice = choice;
            v.highlights = None;
            v.guessed = false;
            cx.notify();
        }),
        None => {
            cx.global_mut::<Store>().languages.insert(key, choice);
        }
    }
}

/// `file-view-language`: what `plugin`'s view of file `handle` is
/// highlighted as; none for plain text or before it's drawn.
pub fn language(plugin: &str, handle: u32, cx: &App) -> Option<String> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?.read(cx);
    view.highlights.as_ref().map(|h| h.language().name().to_owned())
}

/// `file-view-state`: where `plugin`'s view of file `handle` is.
pub fn state(plugin: &str, handle: u32, cx: &App) -> Option<t::FileViewInfo> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?.read(cx);
    Some(t::FileViewInfo {
        top: view.top,
        rows: u32::try_from(view.page()).unwrap_or(u32::MAX),
        cursor: view.cursor,
        selection: view.selection(),
    })
}

#[derive(Default)]
struct Store {
    views: HashMap<(String, u32), Entity<FileView>>,
    /// Scrolls asked for before the view existed.
    pending: HashMap<(String, u32), u64>,
    /// Each plugin's keys (`file-view-keys`), normalized.
    keys: HashMap<String, Vec<(String, Verb)>>,
    /// Languages set before the view existed (`file-view-language`).
    languages: HashMap<(String, u32), Choice>,
}

/// Which language a view highlights as.
#[derive(Clone, Copy)]
enum Choice {
    /// Guessed from the file's name and first line.
    Auto,
    /// Plain text.
    Off,
    Set(Language),
}

impl Global for Store {}

/// Drop views (and pending scrolls) of files their plugin closed.
fn sweep(cx: &mut App) {
    let store = cx.global::<Store>();
    let gone = |(plugin, handle): &(String, u32)| textfiles::get(plugin, *handle).is_none();
    if store.views.keys().any(gone) || store.pending.keys().any(gone) || store.languages.keys().any(gone) {
        let store = cx.global_mut::<Store>();
        store.views.retain(|key, _| !gone(key));
        store.pending.retain(|key, _| !gone(key));
        store.languages.retain(|key, _| !gone(key));
    }
}

/// What `keystroke` does in `plugin`'s file views.
fn verb_for(plugin: &str, keystroke: &str, cx: &App) -> Option<Verb> {
    match cx.try_global::<Store>().and_then(|s| s.keys.get(plugin)) {
        Some(keys) => keys.iter().find(|(k, _)| k == keystroke).map(|(_, v)| *v),
        None => DEFAULT_KEYS.iter().find(|(k, _)| *k == keystroke).map(|(_, v)| *v),
    }
}

fn font() -> Font {
    Font {
        family: theme::MONO_FONT.into(),
        features: FontFeatures::disable_ligatures(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// What a press in the view is dragging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    None,
    /// The scrollbar's thumb.
    Thumb,
    /// Lines: the selection follows the pointer.
    Lines,
}

// ---- The view ----------------------------------------------------------------------

pub struct FileView {
    plugin: String,
    handle: u32,
    file: Arc<TextFile>,
    focus: FocusHandle,
    font_size: f32,
    line_numbers: bool,
    /// The first line on screen.
    top: u64,
    /// How far `top` is scrolled up out of view, px (`0 ≤ shift <
    /// line_h`): the trackpad scrolls smoothly; keys and code go to whole
    /// lines (zero).
    shift: f32,
    /// Horizontal scroll, px.
    left: f32,
    /// The cursor line: clicked, moved with the keys, or scrolled to.
    cursor: Option<u64>,
    /// Where the selection started; it runs to the cursor.
    anchor: Option<u64>,
    /// Where the text area was last laid out.
    bounds: Option<Bounds<Pixels>>,
    /// Pixels per line and per character, from the last render.
    line_h: f32,
    char_w: f32,
    gutter_w: f32,
    drag: Drag,
    polling: bool,
    /// The last render showed the end of the file, with `top` here: if
    /// nothing has moved it since, it follows the end as the file grows.
    following: Option<u64>,
    choice: Choice,
    /// The highlighter for the language in use, if any.
    highlights: Option<FileHighlights>,
    /// `Auto` has guessed (from the first line too, once there is one).
    guessed: bool,
    /// Redraws once the blocks asked for are highlighted.
    highlight_wait: Option<gpui::Task<()>>,
}

impl FileView {
    fn new(plugin: &str, handle: u32, file: Arc<TextFile>, cx: &mut Context<Self>) -> Self {
        FileView {
            plugin: plugin.to_owned(),
            handle,
            file,
            focus: cx.focus_handle(),
            font_size: DEFAULT_FONT_SIZE,
            line_numbers: true,
            top: 0,
            shift: 0.,
            left: 0.,
            cursor: None,
            anchor: None,
            bounds: None,
            line_h: (DEFAULT_FONT_SIZE * LINE_HEIGHT).round(),
            char_w: DEFAULT_FONT_SIZE * 0.6,
            gutter_w: 0.,
            drag: Drag::None,
            polling: false,
            following: None,
            choice: Choice::Auto,
            highlights: None,
            guessed: false,
            highlight_wait: None,
        }
    }

    /// Whole lines that fit on screen.
    fn page(&self) -> u64 {
        self.bounds
            .map(|b| (f32::from(b.size.height) / self.line_h).floor() as u64)
            .unwrap_or(40)
            .max(1)
    }

    fn max_top(&self) -> u64 {
        self.file.line_count().saturating_sub(self.page())
    }

    fn last_line(&self) -> u64 {
        self.file.line_count().saturating_sub(1)
    }

    fn set_top(&mut self, top: u64) {
        self.top = top.min(self.max_top());
        self.shift = 0.;
    }

    /// Scroll by `dy` px (down when positive), smoothly.
    fn scroll_px(&mut self, dy: f32) {
        (self.top, self.shift) = scrolled(self.top, self.shift, dy, self.line_h, self.max_top());
    }

    fn scroll_by(&mut self, lines: i64) {
        self.set_top(offset(self.top, lines));
    }

    fn go_to(&mut self, line: u64) {
        self.cursor = Some(line);
        self.anchor = None;
        self.top = line.saturating_sub(CONTEXT_ABOVE);
        self.shift = 0.;
        // Clamped at the next render, once the size and line count are known.
    }

    /// The selected lines, first and last, when there's more than the
    /// cursor's.
    fn selection(&self) -> Option<(u64, u64)> {
        let (anchor, cursor) = (self.anchor?, self.cursor?);
        (anchor != cursor).then(|| (anchor.min(cursor), anchor.max(cursor)))
    }

    /// Put the cursor on `line`, extending the selection (`select`) or
    /// dropping it, and scroll the least it takes to show it.
    fn move_cursor(&mut self, line: u64, select: bool) {
        let line = line.min(self.last_line());
        if select {
            self.anchor = self.anchor.or(self.cursor).or(Some(line));
        } else {
            self.anchor = None;
        }
        self.cursor = Some(line);
        let page = self.page();
        // A line partly scrolled out at the top counts as out of view.
        if line < self.top || (line == self.top && self.shift > 0.) {
            self.top = line;
            self.shift = 0.;
        } else if line >= self.top + page {
            self.top = line + 1 - page;
            self.shift = 0.;
        }
    }

    /// Where the cursor moves from: the cursor, else the first line on
    /// screen.
    fn from(&self) -> u64 {
        self.cursor.unwrap_or(self.top)
    }

    /// Do what a key asked. Returns whether it was used (an Escape with
    /// nothing selected passes on).
    fn apply(&mut self, verb: Verb, cx: &mut Context<Self>) -> bool {
        let page = self.page().saturating_sub(1).max(1);
        let page_i = i64::try_from(page).unwrap_or(i64::MAX);
        match verb {
            Verb::CursorUp => self.move_cursor(offset(self.from(), -1), false),
            Verb::CursorDown => self.move_cursor(offset(self.from(), 1), false),
            Verb::SelectUp => self.move_cursor(offset(self.from(), -1), true),
            Verb::SelectDown => self.move_cursor(offset(self.from(), 1), true),
            Verb::PageUp | Verb::SelectPageUp => {
                self.scroll_by(-page_i);
                self.move_cursor(offset(self.from(), -page_i), verb == Verb::SelectPageUp);
            }
            Verb::PageDown | Verb::SelectPageDown => {
                self.scroll_by(page_i);
                self.move_cursor(offset(self.from(), page_i), verb == Verb::SelectPageDown);
            }
            Verb::Top => self.move_cursor(0, false),
            Verb::Bottom => self.move_cursor(self.last_line(), false),
            Verb::SelectTop => self.move_cursor(0, true),
            Verb::SelectBottom => self.move_cursor(self.last_line(), true),
            Verb::SelectAll => {
                self.anchor = Some(0);
                self.cursor = Some(self.last_line());
            }
            Verb::Copy => self.copy(cx),
            Verb::ClearSelection => {
                if self.selection().is_none() {
                    return false;
                }
                self.anchor = None;
            }
            Verb::ScrollLeft => self.left = (self.left - self.char_w * 8.).max(0.),
            Verb::ScrollRight => self.left += self.char_w * 8.,
        }
        true
    }

    /// Copy the selected lines (or the cursor's), each cut at
    /// [`COPY_LINE_LIMIT`], stopping at [`COPY_LIMIT`] bytes. Read on a
    /// background thread: a big selection is a lot of disk.
    fn copy(&self, cx: &mut Context<Self>) {
        let Some((first, last)) = self.selection().or(self.cursor.map(|c| (c, c))) else { return };
        let file = self.file.clone();
        let read = cx.background_executor().spawn(async move { file.copy_range(first, last, COPY_LINE_LIMIT, COPY_LIMIT) });
        // On the app, not the view: the copy happens even if the view has
        // gone by then.
        cx.spawn(async move |_, cx| {
            let text = read.await;
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
        })
        .detach();
    }

    // ---- Input -----------------------------------------------------------------------

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(self.line_h));
        cx.stop_propagation();
        self.left = (self.left - f32::from(delta.x)).max(0.);
        self.scroll_px(-f32::from(delta.y));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let pressed = event.keystroke.unparse(gpui::OperatingSystem::Mac);
        let Some(verb) = verb_for(&self.plugin, &pressed, cx) else { return };
        if self.apply(verb, cx) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// ⌘C is bound to plugin views' Copy action, which GPUI dispatches
    /// before key listeners see it: copy here if this plugin's keys say ⌘C
    /// copies, else let it pass.
    fn on_copy(&mut self, _: &text_input::Copy, _: &mut Window, cx: &mut Context<Self>) {
        if verb_for(&self.plugin, "cmd-c", cx) == Some(Verb::Copy) {
            self.copy(cx);
        } else {
            cx.propagate();
        }
    }

    /// The line at `y` px from the top of the text, clamped to the file.
    fn line_at(&self, y: f32) -> u64 {
        let rows = ((y + self.shift) / self.line_h).floor();
        let line = if rows < 0. { self.top.saturating_sub((-rows) as u64) } else { self.top + rows as u64 };
        line.min(self.last_line())
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some(bounds) = self.bounds else { return };
        let local = event.position - bounds.origin;
        let on_scrollbar = f32::from(local.x) >= f32::from(bounds.size.width) - SCROLLBAR_W;
        if on_scrollbar && self.max_top() > 0 {
            self.drag = Drag::Thumb;
            self.drag_to(f32::from(local.y), bounds);
        } else if local.y >= px(0.) && self.file.line_count() > 0 {
            let line = self.line_at(f32::from(local.y));
            // Shift-click extends the selection from where it started.
            self.anchor = if event.modifiers.shift { self.anchor.or(self.cursor) } else { None }.or(Some(line));
            self.cursor = Some(line);
            self.drag = Drag::Lines;
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag == Drag::None {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = Drag::None;
            return;
        }
        let Some(bounds) = self.bounds else { return };
        let y = f32::from((event.position - bounds.origin).y);
        if self.drag == Drag::Thumb {
            self.drag_to(y, bounds);
        } else {
            // Past the top or bottom edge, the view scrolls along.
            let height = f32::from(bounds.size.height);
            if y < 0. {
                self.scroll_by(-1);
            } else if y > height {
                self.scroll_by(1);
            }
            self.cursor = Some(self.line_at(y.clamp(0., (height - 1.).max(0.))));
        }
        cx.notify();
    }

    fn end_drag(&mut self) {
        self.drag = Drag::None;
    }

    /// Put the scrollbar thumb's middle at `y` (px from the top of the view).
    fn drag_to(&mut self, y: f32, bounds: Bounds<Pixels>) {
        let height = f32::from(bounds.size.height);
        let (thumb, _) = self.thumb(height);
        let track = (height - thumb).max(1.);
        let fraction = ((y - thumb / 2.) / track).clamp(0., 1.);
        self.top = (fraction as f64 * self.max_top() as f64).round() as u64;
        self.shift = 0.;
    }

    /// The thumb's height and top for a view `height` px tall.
    fn thumb(&self, height: f32) -> (f32, f32) {
        let total = self.file.line_count().max(1) as f64;
        let page = self.page() as f64;
        let thumb = ((page / total) as f32 * height).clamp(MIN_THUMB.min(height), height);
        let max_top = self.max_top();
        let top = self.top as f64 + f64::from(self.shift / self.line_h);
        let at = if max_top == 0 { 0. } else { (top / max_top as f64).min(1.) };
        (thumb, (height - thumb) * at as f32)
    }

    /// Set up highlighting for the chosen language; for `Auto`, guess from
    /// the name and, once the file has a line, its first line.
    fn pick_language(&mut self, total: u64) {
        let language = match self.choice {
            Choice::Off => None,
            Choice::Set(language) => Some(language),
            Choice::Auto if self.guessed => return,
            Choice::Auto => {
                let first = if total > 0 { self.file.lines(0, 1, 256).pop().unwrap_or_default() } else { String::new() };
                self.guessed = total > 0;
                Language::detect(self.file.path(), &first)
            }
        };
        let same = match (&self.highlights, language) {
            (Some(h), Some(l)) => h.language().name() == l.name(),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.highlights = language.map(|l| FileHighlights::new(l, self.file.clone()));
        }
    }

    /// Blocks on screen are being highlighted: redraw once they're done.
    fn wait_for_highlights(&mut self, cx: &mut Context<Self>) {
        let Some(highlights) = &self.highlights else { return };
        if self.highlight_wait.is_some() || !highlights.pending() {
            return;
        }
        self.highlight_wait = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(INDEX_POLL).await;
                let done = this.update(cx, |view, _| !view.highlights.as_ref().is_some_and(FileHighlights::pending));
                match done {
                    Ok(false) => {}
                    // Done, or the view is gone.
                    Ok(true) | Err(_) => break,
                }
            }
            this.update(cx, |view, cx| {
                view.highlight_wait = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Re-render while the file is being indexed or searched, so the line
    /// count, scrollbar and matches keep up; after that, whenever the file
    /// grows (checked every [`GROWTH_POLL`] for as long as the view lives).
    fn poll(&mut self, find: Option<&Find>, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        let busy = !self.file.is_indexed() || find.is_some_and(|f| !f.info().done);
        let file = self.file.clone();
        let lines = file.line_count();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(if busy { INDEX_POLL } else { GROWTH_POLL }).await;
                if busy || file.line_count() != lines || !file.is_indexed() {
                    break;
                }
                // Stop once the view is gone.
                if this.update(cx, |_, _| ()).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.polling = false;
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Drawing ---------------------------------------------------------------------

    fn row(&self, line: u64, text: &str, find: Option<&Find>, spans: Option<&Spans>) -> impl IntoElement {
        let selected = self.selection().is_some_and(|(a, b)| (a..=b).contains(&line));
        let cursor = self.cursor == Some(line);
        let text = expand_tabs(text);
        let matches = find.map(|f| matches_in(&text, &f.query, f.case_sensitive)).unwrap_or_default();
        let colours: Vec<(Range<usize>, HighlightStyle)> = spans
            .into_iter()
            .flatten()
            // Spans come from another thread; never split a character.
            .filter(|(r, _)| r.end <= text.len() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
            .map(|(r, kind)| (r.clone(), HighlightStyle { color: Some(kind.color()), ..HighlightStyle::default() }))
            .collect();
        let text = SharedString::from(text);
        let content: AnyElement = if matches.is_empty() && colours.is_empty() {
            text.into_any_element()
        } else {
            let found = HighlightStyle {
                background_color: Some(theme::warning().opacity(0.35)),
                ..HighlightStyle::default()
            };
            let highlights = gpui::combine_highlights(colours, matches.into_iter().map(|r| (r, found)));
            StyledText::new(text).with_highlights(highlights).into_any_element()
        };
        div()
            .h(px(self.line_h))
            .flex()
            .flex_row()
            .when(selected, |d| d.bg(theme::selection()))
            .when(cursor && !selected, |d| d.bg(theme::surface_hover()))
            .when(self.line_numbers, |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(px(self.gutter_w))
                        .pr(px(self.char_w * 1.5))
                        .flex()
                        .justify_end()
                        .text_color(if cursor || selected { theme::text_muted() } else { theme::text_faint() })
                        .child(SharedString::from((line + 1).to_string())),
                )
            })
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    div().ml(px(-self.left)).pl(px(self.char_w)).whitespace_nowrap().child(content),
                ),
            )
    }
}

impl Render for FileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = px(self.font_size);
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&font());
        self.char_w = text_system
            .advance(font_id, font_size, 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(self.font_size * 0.6);
        self.line_h = (self.font_size * LINE_HEIGHT).round();

        // Read once: the index thread adds lines meanwhile, and everything
        // below has to agree on the count.
        let total = self.file.line_count();
        let indexed = self.file.is_indexed();
        let max_top = total.saturating_sub(self.page());
        // The file was replaced by a shorter one: a cursor past its end goes.
        // (Not while indexing: a line gone to may not be indexed yet.)
        if indexed && self.cursor.is_some_and(|c| c >= total) {
            self.cursor = None;
            self.anchor = None;
        }
        // At the end last time and not moved since: stay at the end.
        let follow = self.following == Some(self.top);
        if follow {
            self.top = max_top;
        }
        if self.top >= max_top {
            self.top = max_top;
            self.shift = 0.;
        }
        // Only once indexed: a file opened while it's indexed isn't at its
        // end just because the lines found so far fit.
        self.following = if indexed { (self.top >= max_top).then_some(self.top) } else { follow.then_some(self.top) };
        let digits = total.max(1).to_string().len().max(3) as f32;
        self.gutter_w = (digits + 2.5) * self.char_w;

        let find = self.file.current_find();
        self.pick_language(total);
        // Two more than fit: the partly visible rows at the top and bottom.
        let rows = self.page() + 2;
        let end = self.top.saturating_add(rows).min(total);
        let mut lines = Vec::with_capacity(usize::try_from(end.saturating_sub(self.top)).unwrap_or(0));
        type Block = (u64, Arc<Vec<String>>, Option<Arc<Vec<Spans>>>);
        let mut block: Option<Block> = None;
        for line in self.top..end {
            let n = line / STRIDE;
            if block.as_ref().is_none_or(|(b, _, _)| *b != n) {
                let spans = self.highlights.as_ref().and_then(|h| h.block(n));
                block = Some((n, self.file.block(n), spans));
            }
            let ix = (line % STRIDE) as usize;
            let text = block.as_ref().and_then(|(_, b, _)| b.get(ix)).map_or("", String::as_str);
            let spans = block.as_ref().and_then(|(_, _, s)| s.as_ref()?.get(ix));
            lines.push(self.row(line, text, find.as_deref(), spans).into_any_element());
        }
        self.poll(find.as_deref(), cx);
        self.wait_for_highlights(cx);

        let this = cx.entity();
        let height = self.bounds.map_or(0., |b| f32::from(b.size.height));
        let scrollable = total > self.page();
        let (thumb_h, thumb_top) = self.thumb(height);

        div()
            .id(SharedString::from(format!("file-view-{}-{}", self.plugin, self.handle)))
            .track_focus(&self.focus)
            .key_context("FileView")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(theme::code_bg())
            .font_family(theme::MONO_FONT)
            .text_size(font_size)
            .line_height(px(self.line_h))
            .text_color(theme::text())
            .cursor(CursorStyle::Arrow)
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(Self::on_copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            // Measure the view: rows and the scrollbar depend on its height.
            .child(
                canvas(
                    move |bounds, _, cx| {
                        this.update(cx, |view, cx| {
                            if view.bounds != Some(bounds) {
                                view.bounds = Some(bounds);
                                cx.notify();
                            }
                        })
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(div().flex().flex_col().mt(px(-self.shift)).children(lines))
            .when(scrollable && height > 0., |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .w(px(SCROLLBAR_W))
                        .h_full()
                        .child(
                            div()
                                .absolute()
                                .top(px(thumb_top))
                                .right(px(2.))
                                .w(px(SCROLLBAR_W - 4.))
                                .h(px(thumb_h))
                                .rounded_full()
                                .bg(if self.drag == Drag::Thumb {
                                    theme::text_faint()
                                } else {
                                    theme::border_strong()
                                }),
                        ),
                )
            })
    }
}

/// Where (`top`, `shift`) ends up scrolled by `dy` px: whole lines move the
/// top line, the rest is the shift (`0 ≤ shift < line_h`). It stops on a
/// whole line at either end (`max_top` is the last top line).
fn scrolled(top: u64, shift: f32, dy: f32, line_h: f32, max_top: u64) -> (u64, f32) {
    if dy == 0. || !dy.is_finite() || line_h <= 0. {
        return (top, shift);
    }
    let at = shift + dy;
    let whole = (at / line_h).floor();
    let rest = (at - whole * line_h).clamp(0., line_h);
    // Saturating: a huge fling can't wrap.
    let lines = whole as i64;
    if lines < 0 && lines.unsigned_abs() > top {
        return (0, 0.);
    }
    let top = offset(top, lines);
    if top >= max_top { (max_top, 0.) } else { (top, rest) }
}

/// `from` moved by `delta` lines, not below 0.
fn offset(from: u64, delta: i64) -> u64 {
    if delta < 0 { from.saturating_sub(delta.unsigned_abs()) } else { from.saturating_add(delta.unsigned_abs()) }
}

/// Where `query` occurs in `text` (byte ranges), ASCII letters in either case
/// unless `case_sensitive`. Lowercasing ASCII keeps byte offsets, and a
/// match of valid UTF-8 in valid UTF-8 starts and ends on char boundaries.
fn matches_in(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let (hay, needle) = if case_sensitive {
        (text.as_bytes().to_vec(), query.as_bytes().to_vec())
    } else {
        (text.to_ascii_lowercase().into_bytes(), query.to_ascii_lowercase().into_bytes())
    };
    memchr::memmem::find_iter(&hay, &needle).map(|at| at..at + needle.len()).collect()
}

/// What a file view shows, for `hal ui`.
pub struct Shown {
    /// "lines 1–40 of 200000 · cursor 12", numbered from 1 as shown.
    pub summary: String,
    /// The lines on screen (0-based numbers) and their text, cut like the
    /// view cuts them.
    pub lines: Vec<(u64, String)>,
}

/// What `plugin`'s view of file `handle` shows, once it's drawn.
pub fn describe(plugin: &str, handle: u32, cx: &App) -> Option<Shown> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?.read(cx);
    let total = view.file.line_count();
    let end = view.top.saturating_add(view.page()).min(total);
    let first = (view.top + 1).min(end);
    let indexing = if view.file.is_indexed() { "" } else { " (indexing)" };
    let cursor = view.cursor.map(|line| format!(" · cursor {}", line + 1)).unwrap_or_default();
    let selection = view.selection().map(|(a, b)| format!(" · selected {}–{}", a + 1, b + 1)).unwrap_or_default();
    let find = view.file.current_find().map(|f| {
        let info = f.info();
        let state = if info.done { "" } else { ", searching" };
        format!(" · {} matching lines for {:?}{state}", info.matches, info.query)
    });
    let find = find.unwrap_or_default();
    let language = view.highlights.as_ref().map(|h| format!(" · {}", h.language().name())).unwrap_or_default();
    let summary = format!("lines {first}–{end} of {total}{indexing}{language}{cursor}{selection}{find}");
    let count = usize::try_from(end - view.top.min(end)).unwrap_or(0);
    let texts = view.file.lines(view.top, count, textfiles::VIEW_LINE_BYTES);
    let lines = (view.top..).zip(texts).collect();
    Some(Shown { summary, lines })
}

/// The focus handle of `plugin`'s view of file `handle`, once it's drawn.
pub fn focus_handle(plugin: &str, handle: u32, cx: &App) -> Option<FocusHandle> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?;
    Some(view.read(cx).focus.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_matches_in_a_line() {
        assert_eq!(matches_in("Error: error ERROR", "error", false), vec![0..5, 7..12, 13..18]);
        assert_eq!(matches_in("Error: error ERROR", "error", true), vec![7..12]);
        assert_eq!(matches_in("é error", "ERROR", false), vec![3..8]);
        assert!(matches_in("anything", "", false).is_empty());
    }

    #[test]
    fn names_every_verb_and_binds_defaults() {
        for (name, verb) in Verb::ALL {
            assert_eq!(Verb::parse(name), Some(verb));
        }
        assert_eq!(Verb::parse("nope"), None);
        // The defaults are written the way keystrokes are compared.
        for (key, _) in DEFAULT_KEYS {
            assert_eq!(keys::normalize(key).as_deref(), Some(key), "{key}");
        }
    }

    #[test]
    fn scrolls_by_pixels() {
        // 20 px lines: 30 px down from line 10 is line 11, 10 px into it.
        assert_eq!(scrolled(10, 0., 30., 20., 100), (11, 10.));
        // Back up past the start of line 11 and into line 10.
        assert_eq!(scrolled(11, 10., -15., 20., 100), (10, 15.));
        // Stops on whole lines at the ends.
        assert_eq!(scrolled(1, 5., -100., 20., 100), (0, 0.));
        assert_eq!(scrolled(99, 5., 100., 20., 100), (100, 0.));
        assert_eq!(scrolled(5, 3., f32::NAN, 20., 100), (5, 3.));
        assert_eq!(scrolled(5, 0., -1e30, 20., 100), (0, 0.));
    }

    #[test]
    fn offsets_stop_at_zero() {
        assert_eq!(offset(5, -10), 0);
        assert_eq!(offset(5, 3), 8);
        assert_eq!(offset(u64::MAX, 1), u64::MAX);
    }
}
