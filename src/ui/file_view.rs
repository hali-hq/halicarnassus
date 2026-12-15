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
//! A file being written to grows on screen (`crate::textfiles` follows it
//! and says when it changed; nothing polls while it doesn't).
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
//!
//! A file the plugin lets its views edit (`file-edit`) gets a draft when a
//! view of it gets the keyboard (`crate::textfiles::drafts`): the view then
//! draws the draft's text, with a caret, and the `edit-` keys and typing
//! change it ([`edit`]). Until then it reads the disk as above.

mod edit;

use std::{
    borrow::Cow, cell::Cell, collections::HashMap, ops::Range, rc::Rc, sync::Arc, time::Duration,
};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle,
    ElementInputHandler, Entity, FocusHandle, Font, FontFeatures, FontStyle, FontWeight, Global,
    HighlightStyle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Pixels, Render, ScrollEvent, SharedString, Styled, StyledText,
    Subscription, Window, canvas, div, prelude::FluentBuilder as _, px,
};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::{
    highlight::{FileHighlights, Language, Spans, expand_tabs},
    plugins::{keys, runtime::t},
    textfiles::{self, Find, STRIDE, Source, TextFile, draft, drafts},
    ui::{fonts, text_input, theme},
};

pub use edit::{CONTEXT as EDIT_CONTEXT, bind_keys};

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
/// The most rows one scroll event moves (a fling, while wrapping, walks
/// rows one line at a time).
const MAX_SCROLL_ROWS: u64 = 10_000;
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
    /// An `edit-` action: only with a draft.
    Edit(edit::Edit),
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
        Verb::ALL
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| *v)
            .or_else(|| edit::parse(name).map(Verb::Edit))
    }

    /// Whether it does anything in a view with a draft (`editing`) or
    /// without: `edit-` actions only with one, copy in both.
    fn applies(self, editing: bool) -> bool {
        match self {
            Verb::Copy => true,
            Verb::Edit(_) => editing,
            _ => !editing,
        }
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
            let wrap = cx.global_mut::<Store>().wraps.remove(&key);
            let view = cx.new(|cx| {
                let mut view = FileView::new(plugin, spec.file, file, cx);
                if let Some(line) = pending {
                    view.go_to(line);
                }
                if let Some(choice) = choice {
                    view.choice = choice;
                }
                view.wrap = wrap.unwrap_or(false);
                view
            });
            cx.global_mut::<Store>().views.insert(key, view.clone());
            view
        }
    };
    let font_size = f32::from(fonts::scaled_mono(
        spec.font_size.filter(|s| *s >= 4.).unwrap_or(DEFAULT_FONT_SIZE),
    ));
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
            v.caret_to_line(line, cx);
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
    let view =
        cx.try_global::<Store>().and_then(|s| s.views.get(&(plugin.to_owned(), handle)).cloned());
    match view {
        Some(view) => view.update(cx, |v, cx| {
            v.anchor = None;
            v.cursor = Some(line);
            v.caret_to_line(line, cx);
            if line < v.top || line >= v.top + v.page() {
                v.top = line.saturating_sub(v.page() / 3);
                v.row = 0;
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

/// `set-file-view-wrap`: soft-wrap `plugin`'s view of file `handle`, or not.
pub fn set_wrap(plugin: &str, handle: u32, wrap: bool, cx: &mut App) {
    let key = (plugin.to_owned(), handle);
    match cx.default_global::<Store>().views.get(&key).cloned() {
        Some(view) => view.update(cx, |v, cx| {
            if v.wrap != wrap {
                v.wrap = wrap;
                v.row = 0;
                v.shift = 0.;
                cx.notify();
            }
        }),
        None => {
            cx.global_mut::<Store>().wraps.insert(key, wrap);
        }
    }
}

/// `file-view-language`: what `plugin`'s view of file `handle` is
/// highlighted as; none for plain text or before it's drawn.
pub fn language(plugin: &str, handle: u32, cx: &App) -> Option<String> {
    let key = (plugin.to_owned(), handle);
    let store = cx.try_global::<Store>();
    if let Some(view) = store.and_then(|s| s.views.get(&key)) {
        return view.read(cx).highlights.as_ref().map(|h| h.language().name().to_owned());
    }
    // Not drawn here (another device's view of it; a headless Mac draws
    // none): what was set for it, else what its name says. Not its first
    // line: that's a read of the disk, and this runs on the main thread.
    let language = match store.and_then(|s| s.languages.get(&key)) {
        Some(Choice::Set(language)) => Some(*language),
        Some(Choice::Off) => None,
        Some(Choice::Auto) | None => {
            textfiles::get(plugin, handle).and_then(|f| Language::detect(f.path(), ""))
        }
    };
    language.map(|l| l.name().to_owned())
}

/// `file-view-state`: where `plugin`'s view of file `handle` is.
pub fn state(plugin: &str, handle: u32, cx: &App) -> Option<t::FileViewInfo> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?.read(cx);
    let (cursor, selection) = match drafts::get(&view.key, cx).map(|d| d.sel.range()) {
        Some((from, to)) => {
            let (from, to) = (from.line as u64, to.line as u64);
            (
                Some(drafts::get(&view.key, cx).map_or(from, |d| d.sel.head.line as u64)),
                (from != to).then_some((from, to)),
            )
        }
        None => (view.cursor, view.selection()),
    };
    Some(t::FileViewInfo {
        top: view.top,
        rows: u32::try_from(view.page()).unwrap_or(u32::MAX),
        cursor,
        selection,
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
    /// Soft wrap set before the view existed (`set-file-view-wrap`).
    wraps: HashMap<(String, u32), bool>,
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
    if store.views.keys().any(gone)
        || store.pending.keys().any(gone)
        || store.languages.keys().any(gone)
        || store.wraps.keys().any(gone)
    {
        let store = cx.global_mut::<Store>();
        store.views.retain(|key, _| !gone(key));
        store.pending.retain(|key, _| !gone(key));
        store.languages.retain(|key, _| !gone(key));
        store.wraps.retain(|key, _| !gone(key));
    }
}

/// What `keystroke` does in `plugin`'s file views, with a draft
/// (`editing`) or without.
fn verb_for(plugin: &str, keystroke: &str, editing: bool, cx: &App) -> Option<Verb> {
    match cx.try_global::<Store>().and_then(|s| s.keys.get(plugin)) {
        Some(keys) => keys
            .iter()
            .find(|(k, v)| v.applies(editing) && crate::plugins::keys::same(k, keystroke))
            .map(|(_, v)| *v),
        None => {
            let edits = edit::DEFAULT_KEYS
                .iter()
                .filter_map(|(k, a)| Some((*k, Verb::Edit(edit::parse(a)?))));
            DEFAULT_KEYS
                .iter()
                .copied()
                .chain(edits)
                .find(|(k, v)| v.applies(editing) && *k == keystroke)
                .map(|(_, v)| v)
        }
    }
}

/// The views of `key`'s file, whichever handle they show it by, but `skip`
/// (one being updated, which can't be read).
fn views_of(key: &drafts::Key, skip: Option<gpui::EntityId>, cx: &App) -> Vec<Entity<FileView>> {
    let Some(store) = cx.try_global::<Store>() else { return Vec::new() };
    let views = store.views.values().filter(|v| Some(v.entity_id()) != skip);
    views.filter(|v| v.read(cx).key == *key).cloned().collect()
}

/// `key`'s draft changed from line `from` (`None`: it loaded, was dropped
/// or replaced): its views (but `skip`) read it again and redraw.
pub fn draft_changed(key: &drafts::Key, from: Option<usize>, cx: &mut App) {
    redraw(key, from, None, cx);
}

fn redraw(key: &drafts::Key, from: Option<usize>, skip: Option<gpui::EntityId>, cx: &mut App) {
    for view in views_of(key, skip, cx) {
        view.update(cx, |v, cx| v.draft_changed(from, cx));
    }
}

/// How a file view's text is measured: what a remote file view
/// (`PluginView::remote_text`) draws with to look like this one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub font_size: f32,
    pub char_w: f32,
    pub line_h: f32,
}

impl Metrics {
    /// At `font_size` (a plugin's, else the app's mono size, scaled as the
    /// user set it), as `window` draws the mono font.
    pub fn new(font_size: Option<f32>, window: &Window) -> Self {
        let font_size = f32::from(fonts::scaled_mono(
            font_size.filter(|s| *s >= 4.).unwrap_or(DEFAULT_FONT_SIZE),
        ));
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&font());
        let char_w = text_system
            .advance(font_id, px(font_size), 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(font_size * 0.6);
        Self { font_size, char_w, line_h: (font_size * LINE_HEIGHT).round() }
    }

    /// The line numbers' gutter for a file of `total` lines.
    pub fn gutter_w(&self, total: u64) -> f32 {
        gutter_w(total, self.char_w)
    }
}

/// The gutter for a file of `total` lines, its numbers `char_w` wide.
#[expect(clippy::cast_precision_loss, reason = "a digit count")]
fn gutter_w(total: u64, char_w: f32) -> f32 {
    let digits = total.max(1).to_string().len().max(3) as f32;
    (digits + 2.5) * char_w
}

fn font() -> Font {
    Font {
        family: fonts::mono(),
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
    /// Text, in a draft: the selection follows the pointer.
    Text,
}

// ---- The view ----------------------------------------------------------------------

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view settings and flags (wrap, line numbers, load asked…)"
)]
pub struct FileView {
    plugin: String,
    handle: u32,
    file: Arc<TextFile>,
    /// What's drawn: the file, or its draft's text.
    source: Source,
    /// The file's draft key.
    key: drafts::Key,
    /// Bumped when the draft's text changes, for [`Self::max_pos`].
    rev: u64,
    /// Moving up and down keeps to this column.
    goal: Option<usize>,
    /// The IME's composition, while one goes on.
    marked: Option<(draft::Pos, draft::Pos)>,
    /// Keys typed while the draft loads.
    queued: Vec<edit::Queued>,
    /// A draft was asked for since this view got the keyboard.
    load_asked: bool,
    /// Loading the draft on focus, dropping it on blur.
    focus_watch: Vec<Subscription>,
    focus: FocusHandle,
    font_size: f32,
    line_numbers: bool,
    /// The first line on screen, and which of its rows starts the screen
    /// (0 unless wrapping).
    top: u64,
    row: u64,
    /// How far that row is scrolled up out of view, px (`0 ≤ shift <
    /// line_h`): the trackpad scrolls smoothly; keys and code go to whole
    /// rows (zero).
    shift: f32,
    /// Soft wrap: long lines break into rows as wide as the view.
    wrap: bool,
    /// Characters a row holds when wrapping, from the last layout.
    cols: usize,
    /// The line each row drawn last time shows, from the top (partly
    /// hidden) row, and where the row starts in the tab-expanded line: for
    /// clicks.
    drawn: Vec<(u64, usize)>,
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
    /// Waits to draw again: while the file is indexed or searched, a moment;
    /// after that, until it changes. Dropped with the view.
    polling: Option<gpui::Task<()>>,
    /// The file's [`TextFile::version`] the last render drew.
    seen: u64,
    /// The last render showed the end of the file, with the top here: if
    /// nothing has moved it since, it follows the end as the file grows.
    following: Option<Pos>,
    choice: Choice,
    /// The highlighter for the language in use, if any.
    highlights: Option<FileHighlights>,
    /// `Auto` has guessed (from the first line too, once there is one).
    guessed: bool,
    /// Redraws once the blocks asked for are highlighted.
    highlight_wait: Option<gpui::Task<()>>,
    /// Memoized [`Self::max_pos`].
    cached_max_pos: Cell<Option<(MaxPosKey, Pos)>>,
    #[cfg(test)]
    max_pos_computes: Cell<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MaxPosKey {
    version: u64,
    rev: u64,
    total: u64,
    wrap: bool,
    cols: usize,
    page: u64,
}

impl FileView {
    fn new(plugin: &str, handle: u32, file: Arc<TextFile>, cx: &mut Context<Self>) -> Self {
        FileView {
            plugin: plugin.to_owned(),
            handle,
            source: Source::Disk(file.clone()),
            key: textfiles::draft_key(plugin, &file),
            rev: 0,
            goal: None,
            marked: None,
            queued: Vec::new(),
            load_asked: false,
            focus_watch: Vec::new(),
            file,
            focus: cx.focus_handle(),
            font_size: DEFAULT_FONT_SIZE,
            line_numbers: true,
            top: 0,
            row: 0,
            shift: 0.,
            wrap: false,
            cols: 80,
            drawn: Vec::new(),
            left: 0.,
            cursor: None,
            anchor: None,
            bounds: None,
            line_h: (DEFAULT_FONT_SIZE * LINE_HEIGHT).round(),
            char_w: DEFAULT_FONT_SIZE * 0.6,
            gutter_w: 0.,
            drag: Drag::None,
            polling: None,
            seen: 0,
            following: None,
            choice: Choice::Auto,
            highlights: None,
            guessed: false,
            highlight_wait: None,
            cached_max_pos: Cell::new(None),
            #[cfg(test)]
            max_pos_computes: Cell::new(0),
        }
    }

    /// Whole lines that fit on screen.
    fn page(&self) -> u64 {
        self.bounds
            .map(|b| (f32::from(b.size.height) / self.line_h).floor() as u64)
            .unwrap_or(40)
            .max(1)
    }

    fn last_line(&self) -> u64 {
        self.source.line_count().saturating_sub(1)
    }

    /// Rows line `line` takes: 1 unless wrapping.
    fn rows_of(&self, line: u64) -> u64 {
        if !self.wrap {
            return 1;
        }
        wrap_rows(&expand_tabs(&self.source.line(line)), self.cols).len() as u64
    }

    fn forward(&self, pos: Pos, n: u64) -> (Pos, u64) {
        walk_forward(pos, n, self.last_line(), |l| self.rows_of(l))
    }

    fn back(&self, pos: Pos, n: u64) -> (Pos, u64) {
        walk_back(pos, n, |l| self.rows_of(l))
    }

    /// The furthest the top can go: the last row at the bottom.
    fn max_pos(&self) -> Pos {
        let total = self.source.line_count();
        if total == 0 {
            return (0, 0);
        }
        let page = self.page();
        let key = MaxPosKey {
            version: self.file.version(),
            rev: self.rev,
            total,
            wrap: self.wrap,
            cols: self.cols,
            page,
        };
        if let Some((cached_key, pos)) = self.cached_max_pos.get()
            && cached_key == key
        {
            return pos;
        }
        #[cfg(test)]
        self.max_pos_computes.set(self.max_pos_computes.get() + 1);
        let last = total - 1;
        let pos = self.back((last, self.rows_of(last) - 1), page.saturating_sub(1)).0;
        self.cached_max_pos.set(Some((key, pos)));
        pos
    }

    /// Put the top at `pos` (a whole row), no further than the end allows.
    fn set_pos(&mut self, pos: Pos) {
        (self.top, self.row) = pos.min(self.max_pos());
        self.shift = 0.;
    }

    fn set_top(&mut self, top: u64) {
        self.set_pos((top, 0));
    }

    /// Scroll by `dy` px (down when positive), smoothly: whole rows move
    /// the top, the rest is the shift. It stops on a whole row at either end.
    fn scroll_px(&mut self, dy: f32) {
        if dy == 0. || !dy.is_finite() {
            return;
        }
        let at = self.shift + dy;
        let whole = (at / self.line_h).floor();
        let rest = (at - whole * self.line_h).clamp(0., self.line_h);
        // Saturating, and a fling can't walk the whole file.
        let n = (whole.abs() as u64).min(MAX_SCROLL_ROWS);
        let pos = (self.top, self.row);
        let (to, short) = if whole < 0. { self.back(pos, n) } else { self.forward(pos, n) };
        let max = self.max_pos();
        if to >= max {
            (self.top, self.row, self.shift) = (max.0, max.1, 0.);
        } else {
            (self.top, self.row) = to;
            self.shift = if short > 0 { 0. } else { rest };
        }
    }

    /// Scroll by whole rows (down when positive).
    fn scroll_rows(&mut self, rows: i64) {
        let pos = (self.top, self.row);
        let n = rows.unsigned_abs();
        let to = if rows < 0 { self.back(pos, n).0 } else { self.forward(pos, n).0 };
        self.set_pos(to);
    }

    fn go_to(&mut self, line: u64) {
        self.cursor = Some(line);
        self.anchor = None;
        self.top = line.saturating_sub(CONTEXT_ABOVE);
        self.row = 0;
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
        if line < self.top || (line == self.top && (self.row > 0 || self.shift > 0.)) {
            self.set_pos((line, 0));
            return;
        }
        // Its last row must be within a page of the top.
        let end = (line, self.rows_of(line) - 1);
        let (bottom, _) = self.forward((self.top, self.row), page - 1);
        if end > bottom {
            let top = self.back(end, page - 1).0;
            self.set_pos(top);
        }
    }

    /// Scroll a page of `rows` (up when negative) and keep the cursor where
    /// it was on screen; at the start or end, go to the first or last line.
    fn page_by(&mut self, rows: i64, select: bool) {
        let before = (self.top, self.row);
        // The cursor line's first row on screen, counted from the top.
        let at = self.cursor.and_then(|c| self.drawn.iter().position(|l| l.0 == c));
        self.scroll_rows(rows);
        if (self.top, self.row) == before {
            self.move_cursor(if rows < 0 { 0 } else { self.last_line() }, select);
            return;
        }
        // The line now at that spot is on screen: no scrolling for it (a
        // line taller than the screen would pull the view back).
        let line = match at {
            Some(at) => self.forward((self.top, self.row), at as u64).0.0,
            None => self.top,
        };
        self.anchor = if select { self.anchor.or(self.cursor).or(Some(line)) } else { None };
        self.cursor = Some(line);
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
            Verb::PageUp | Verb::SelectPageUp => self.page_by(-page_i, verb == Verb::SelectPageUp),
            Verb::PageDown | Verb::SelectPageDown => {
                self.page_by(page_i, verb == Verb::SelectPageDown)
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
            // Wrapped lines have nothing to the right.
            Verb::ScrollLeft | Verb::ScrollRight if self.wrap => {}
            Verb::ScrollLeft => self.left = (self.left - self.char_w * 8.).max(0.),
            Verb::ScrollRight => self.left += self.char_w * 8.,
            Verb::Edit(edit) => self.edit(edit, cx),
        }
        true
    }

    /// The draft changed from line `from` (`None`: it loaded, or was
    /// dropped or replaced): read it again.
    fn draft_changed(&mut self, from: Option<usize>, cx: &mut Context<Self>) {
        let source = edit::source_of(self, cx);
        if let Some(highlights) = &self.highlights {
            match from {
                Some(line) => highlights.invalidate_from(line as u64, source.clone()),
                None => highlights.set_source(source.clone()),
            }
        }
        self.source = source;
        self.rev += 1;
        // Keys typed while it loaded go into it; a load that stopped
        // (refused, or the view lost the keyboard) drops them.
        if !self.editing(cx) {
            self.queued.clear();
        } else if from.is_none() {
            self.apply_queued(cx);
        }
        cx.notify();
    }

    /// Copy the selected lines (or the cursor's), each cut at
    /// [`COPY_LINE_LIMIT`], stopping at [`COPY_LIMIT`] bytes. Read on a
    /// background thread: a big selection is a lot of disk.
    fn copy(&self, cx: &mut Context<Self>) {
        if self.editing(cx) {
            self.copy_selection(cx);
            return;
        }
        let Some((first, last)) = self.selection().or_else(|| self.cursor.map(|c| (c, c))) else {
            return;
        };
        let file = self.file.clone();
        let read = cx
            .background_executor()
            .spawn(async move { file.copy_range(first, last, COPY_LINE_LIMIT, COPY_LIMIT) });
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
        if !self.wrap {
            self.left = (self.left - f32::from(delta.x)).max(0.);
        }
        self.scroll_px(-f32::from(delta.y));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let pressed = crate::plugins::keys::written(&event.keystroke);
        // With a draft, keys that do nothing here go to the input handler.
        let Some(verb) = verb_for(&self.plugin, &pressed, self.editing(cx), cx) else { return };
        if self.apply(verb, cx) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// ⌘C is bound to plugin views' Copy action, which GPUI dispatches
    /// before key listeners see it: copy here if this plugin's keys say ⌘C
    /// copies, else let it pass.
    fn on_copy(&mut self, _: &text_input::Copy, _: &mut Window, cx: &mut Context<Self>) {
        if verb_for(&self.plugin, "cmd-c", self.editing(cx), cx) == Some(Verb::Copy) {
            self.copy(cx);
        } else {
            cx.propagate();
        }
    }

    /// The line at `y` px from the top of the text, as last drawn.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "floored, and not below 0"
    )]
    fn line_at(&self, y: f32) -> u64 {
        let ix = ((y + self.shift) / self.line_h).floor();
        let line = if ix < 0. {
            self.top
        } else {
            self.drawn.get(ix as usize).or_else(|| self.drawn.last()).map_or(self.top, |r| r.0)
        };
        line.min(self.last_line())
    }

    /// A press, in the view that was drawn at `bounds` (two panes can show
    /// one view).
    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        // Already focused: no focus event comes.
        self.focused(cx);
        let Some(bounds) = bounds else { return };
        let local = event.position - bounds.origin;
        let on_scrollbar = f32::from(local.x) >= f32::from(bounds.size.width) - SCROLLBAR_W;
        if on_scrollbar && self.max_pos() > (0, 0) {
            self.drag = Drag::Thumb;
            self.drag_to(f32::from(local.y), bounds);
        } else if local.y >= px(0.) && self.editing(cx) {
            self.press(local, event.click_count, event.modifiers.shift, cx);
            self.drag = Drag::Text;
        } else if local.y >= px(0.) && self.source.line_count() > 0 {
            let line = self.line_at(f32::from(local.y));
            // Shift-click extends the selection from where it started.
            self.anchor = if event.modifiers.shift { self.anchor.or(self.cursor) } else { None }
                .or(Some(line));
            self.cursor = Some(line);
            self.drag = Drag::Lines;
            // The draft is loading: the caret goes here once it's there.
            if self.can_edit()
                && let Some(at) = self.pos_at(local)
            {
                self.queued.push(edit::Queued::Press(at));
            }
        }
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if self.drag == Drag::None {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = Drag::None;
            return;
        }
        let Some(bounds) = bounds else { return };
        let local = event.position - bounds.origin;
        let y = f32::from(local.y);
        if self.drag == Drag::Thumb {
            self.drag_to(y, bounds);
        } else {
            // Past the top or bottom edge, the view scrolls along.
            let height = f32::from(bounds.size.height);
            if y < 0. {
                self.scroll_rows(-1);
            } else if y > height {
                self.scroll_rows(1);
            }
            let y = y.clamp(0., (height - 1.).max(0.));
            if self.drag == Drag::Text {
                self.drag_text(gpui::point(local.x, px(y)), cx);
            } else {
                self.cursor = Some(self.line_at(y));
            }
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
        let line = (fraction as f64 * self.max_pos().0 as f64).round() as u64;
        self.set_top(line);
    }

    /// The thumb's height and top for a view `height` px tall.
    fn thumb(&self, height: f32) -> (f32, f32) {
        let total = self.source.line_count().max(1) as f64;
        let page = self.page() as f64;
        let thumb = ((page / total) as f32 * height).clamp(MIN_THUMB.min(height), height);
        let max_top = self.max_pos().0;
        let within = if self.wrap { 0. } else { f64::from(self.shift / self.line_h) };
        let top = self.top as f64 + within;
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
                let first = if total > 0 {
                    self.file.lines(0, 1, 256).pop().unwrap_or_default()
                } else {
                    String::new()
                };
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
            self.highlights = language.map(|l| FileHighlights::new(l, self.source.clone()));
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
                let done = this.update(cx, |view, _| {
                    !view.highlights.as_ref().is_some_and(FileHighlights::pending)
                });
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
    /// changes ([`TextFile::next_change`]).
    fn poll(&mut self, find: Option<&Find>, cx: &mut Context<Self>) {
        if self.polling.is_some() {
            return;
        }
        let busy = !self.file.is_indexed() || find.is_some_and(|f| !f.info().done);
        // As of this render: a change since then is drawn at once.
        let next = (!busy).then(|| self.file.next_change(self.seen));
        self.polling = Some(cx.spawn(async move |this, cx| {
            match next {
                None => cx.background_executor().timer(INDEX_POLL).await,
                // Fails once the file is closed: nothing more to draw.
                Some(next) => {
                    if next.await.is_err() {
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.polling = None;
                cx.notify();
            });
        }));
    }

    // ---- Drawing ---------------------------------------------------------------------

    /// One row: `range` of line `line`'s (tab-expanded) `text`, with the
    /// line's search `matches` and highlight `spans` that fall in it.
    /// The line number shows on its first row.
    /// With a draft, `edit` is its selection and caret on the line, and
    /// `last` says this is the line's last row.
    #[expect(clippy::too_many_arguments, reason = "one row's parts, gathered once per line")]
    fn row(
        &self,
        line: u64,
        text: &str,
        range: Range<usize>,
        matches: &[Range<usize>],
        spans: Option<&Spans>,
        edit: &edit::LineEdit,
        last: bool,
    ) -> impl IntoElement {
        let overlays = self.overlays(text, &range, edit, last);
        let selected = self.selection().is_some_and(|(a, b)| (a..=b).contains(&line));
        let cursor = self.cursor == Some(line);
        let first = range.start == 0;
        // Ranges of the line, as ranges of this row.
        let clip = |r: &Range<usize>| {
            let (start, end) = (r.start.max(range.start), r.end.min(range.end));
            (start < end).then(|| start - range.start..end - range.start)
        };
        let colours: Vec<(Range<usize>, HighlightStyle)> = spans
            .into_iter()
            .flatten()
            // Spans come from another thread; never split a character.
            .filter(|(r, _)| {
                r.end <= text.len()
                    && text.is_char_boundary(r.start)
                    && text.is_char_boundary(r.end)
            })
            .filter_map(|(r, kind)| {
                Some((
                    clip(r)?,
                    HighlightStyle { color: Some(kind.color()), ..HighlightStyle::default() },
                ))
            })
            .collect();
        let found: Vec<Range<usize>> = matches.iter().filter_map(clip).collect();
        // `range` is a whole line or a row from `wrap_rows`: on char boundaries.
        let text = SharedString::from(text[range].to_owned());
        let content: AnyElement = if found.is_empty() && colours.is_empty() {
            text.into_any_element()
        } else {
            let style = HighlightStyle {
                background_color: Some(theme::warning().opacity(0.35)),
                ..HighlightStyle::default()
            };
            let highlights =
                gpui::combine_highlights(colours, found.into_iter().map(|r| (r, style)));
            StyledText::new(text).with_highlights(highlights).into_any_element()
        };
        let number = if first {
            SharedString::from((line + 1).to_string())
        } else {
            SharedString::default()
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
                        .text_color(if cursor || selected {
                            theme::text_muted()
                        } else {
                            theme::text_faint()
                        })
                        .child(number),
                )
            })
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .relative()
                        .ml(px(-self.left))
                        .pl(px(self.char_w))
                        .whitespace_nowrap()
                        .children(overlays.0)
                        .child(content)
                        .children(overlays.1),
                ),
            )
    }

    /// What a row draws of a draft: the selection (under the text), and the
    /// caret and composition's underline (over it).
    fn overlays(
        &self,
        text: &str,
        range: &Range<usize>,
        edit: &edit::LineEdit,
        last: bool,
    ) -> (Option<AnyElement>, Vec<AnyElement>) {
        let x = |at: usize| {
            let at = at.clamp(range.start, range.end);
            self.char_w + edit::cols(text, range.start..at) as f32 * self.char_w
        };
        let bar = |from: f32, to: f32, top: f32, height: f32| {
            div().absolute().left(px(from)).w(px((to - from).max(0.))).top(px(top)).h(px(height))
        };
        let selected =
            edit.selected.as_ref().filter(|(r, _)| r.start <= range.end && r.end >= range.start);
        let selection = selected.map(|(r, past)| {
            let end = x(r.end) + if *past && last { self.char_w / 2. } else { 0. };
            bar(x(r.start), end, 0., self.line_h).bg(theme::selection()).into_any_element()
        });
        let mut over = Vec::new();
        if let Some(m) = edit.marked.as_ref().filter(|m| m.start < range.end && m.end > range.start)
        {
            over.push(
                bar(x(m.start), x(m.end), self.line_h - 2., 1.)
                    .bg(theme::text())
                    .into_any_element(),
            );
        }
        if let Some(c) = edit.caret.filter(|c| range.start <= *c && (*c < range.end || last)) {
            over.push(bar(x(c), x(c) + 2., 0., self.line_h).bg(theme::accent()).into_any_element());
        }
        (selection, over)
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

        if self.focus_watch.is_empty() {
            self.focus_watch = vec![
                cx.on_focus(&self.focus, window, |this, _, cx| this.focused(cx)),
                cx.on_blur(&self.focus, window, |this, window, cx| this.blurred(window, cx)),
            ];
        }
        // It had the keyboard before it could edit (focused before it was
        // first drawn, or before the plugin allowed editing).
        if !self.load_asked && self.focus.is_focused(window) {
            self.focused(cx);
        }
        // The draft's text if there is one (another view of it may have
        // changed it), else the file.
        let source = edit::source_of(self, cx);
        let draft = drafts::get(&self.key, cx).map(|d| d.sel);
        if matches!(source, Source::Draft(_)) != matches!(self.source, Source::Draft(_)) {
            if let Some(highlights) = &self.highlights {
                highlights.set_source(source.clone());
            }
            self.marked = None;
        }
        self.source = source;
        if let Some(sel) = draft {
            (self.cursor, self.anchor) = (Some(sel.head.line as u64), None);
        }
        let editing = self.editing(cx);

        // Read once: the index thread adds lines meanwhile, and everything
        // below has to agree on the count. The version first, so a change
        // while this draws is drawn next.
        self.seen = self.file.version();
        let total = self.source.line_count();
        let indexed = draft.is_some() || self.file.is_indexed();
        self.gutter_w = gutter_w(total, self.char_w);
        if self.wrap {
            // What fits beside the gutter, its padding and the scrollbar.
            let gutter = if self.line_numbers { self.gutter_w } else { 0. };
            let width = self.bounds.map_or(800., |b| f32::from(b.size.width))
                - gutter
                - self.char_w
                - SCROLLBAR_W;
            self.cols = ((width / self.char_w).floor() as usize).max(8);
            self.left = 0.;
        } else {
            self.row = 0;
        }
        // The width changed: a row past the top line's last.
        if self.top < total {
            self.row = self.row.min(self.rows_of(self.top) - 1);
        }
        let max = self.max_pos();
        // The file was replaced by a shorter one: a cursor past its end goes.
        // (Not while indexing: a line gone to may not be indexed yet.)
        if indexed && self.cursor.is_some_and(|c| c >= total) {
            self.cursor = None;
            self.anchor = None;
        }
        // At the end last time and not moved since: stay at the end.
        let follow = self.following == Some((self.top, self.row));
        if follow || (self.top, self.row) >= max {
            (self.top, self.row, self.shift) = (max.0, max.1, 0.);
        }
        let at = (self.top, self.row);
        // Only once indexed: a file opened while it's indexed isn't at its
        // end just because the lines found so far fit.
        self.following = if indexed { (at >= max).then_some(at) } else { follow.then_some(at) };

        let find =
            if editing { drafts::current_find(&self.key, cx) } else { self.file.current_find() };
        let finder = find.as_deref().and_then(|f| LineFinder::new(&f.query, f.case_sensitive));
        self.pick_language(total);
        // Two more rows than fit: the partly visible ones at the top and
        // bottom.
        let want = usize::try_from(self.page() + 2).unwrap_or(usize::MAX);
        let mut lines = Vec::with_capacity(want);
        let mut drawn = Vec::with_capacity(want);
        // Lines from disk come a block at a time (one read per block, not per row).
        let mut block: Option<Block> = None;
        let (mut line, mut skip) = (self.top, self.row);
        while lines.len() < want && line < total {
            let n = line / STRIDE;
            if block.as_ref().is_none_or(|(b, _, _)| *b != n) {
                let texts = match &self.source {
                    Source::Disk(file) => Some(file.block(n)),
                    Source::Draft(_) => None,
                };
                block = Some((n, self.highlights.as_ref().and_then(|h| h.block(n)), texts));
            }
            let texts = block.as_ref().and_then(|(_, _, t)| t.as_ref());
            let raw = match texts {
                Some(texts) => texts.get((line % STRIDE) as usize).cloned().unwrap_or_default(),
                None => self.source.line(line),
            };
            let text = expand_tabs(&raw);
            let spans =
                block.as_ref().and_then(|(_, s, _)| s.as_ref()?.get((line % STRIDE) as usize));
            let matches = finder.as_ref().map(|f| f.matches_in(&text)).unwrap_or_default();
            let edit = draft
                .map(|sel| edit::LineEdit::of(line, &raw, sel, self.marked))
                .unwrap_or_default();
            let ranges = if self.wrap {
                wrap_rows(&text, self.cols)
            } else {
                std::iter::once(0..text.len()).collect()
            };
            let count = ranges.len();
            for (ix, range) in
                ranges.into_iter().enumerate().skip(usize::try_from(skip).unwrap_or(usize::MAX))
            {
                if lines.len() >= want {
                    break;
                }
                let start = range.start;
                let row = self.row(line, &text, range, &matches, spans, &edit, ix + 1 == count);
                lines.push(row.into_any_element());
                drawn.push((line, start));
            }
            skip = 0;
            line += 1;
        }
        self.drawn = drawn;
        self.poll(find.as_deref(), cx);
        self.wait_for_highlights(cx);

        let this = cx.entity();
        // Where this element is painted: two panes can show one view, and
        // each hit-tests its own.
        let painted: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
        let height = self.bounds.map_or(0., |b| f32::from(b.size.height));
        let scrollable = max > (0, 0);
        let (thumb_h, thumb_top) = self.thumb(height);

        div()
            .id(SharedString::from(format!("file-view-{}-{}", self.plugin, self.handle)))
            .track_focus(&self.focus)
            .key_context(if editing { "FileView FileEdit" } else { "FileView" })
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(theme::code_bg())
            .font_family(fonts::mono())
            .text_size(font_size)
            .line_height(px(self.line_h))
            .text_color(theme::text())
            .cursor(CursorStyle::Arrow)
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(Self::on_copy))
            .on_action(
                cx.listener(|this, _: &text_input::SelectAll, _, cx| this.text_action("cmd-a", cx)),
            )
            .on_action(
                cx.listener(|this, _: &text_input::Cut, _, cx| this.text_action("cmd-x", cx)),
            )
            .on_action(
                cx.listener(|this, _: &text_input::Paste, _, cx| this.text_action("cmd-v", cx)),
            )
            .on_action(
                cx.listener(|this, _: &text_input::Undo, _, cx| this.text_action("cmd-z", cx)),
            )
            .on_action(
                cx.listener(|this, _: &text_input::Redo, _, cx| {
                    this.text_action("cmd-shift-z", cx)
                }),
            )
            .on_mouse_down(MouseButton::Left, {
                let painted = painted.clone();
                cx.listener(move |this, event, window, cx| {
                    this.on_mouse_down(event, painted.get(), window, cx)
                })
            })
            .on_mouse_move({
                let painted = painted.clone();
                cx.listener(move |this, event, _, cx| this.on_mouse_move(event, painted.get(), cx))
            })
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            // Measure the view: rows and the scrollbar depend on its height.
            .child(
                canvas(
                    {
                        let this = this.clone();
                        move |bounds, _, cx| {
                            painted.set(Some(bounds));
                            this.update(cx, |view, cx| {
                                if view.bounds != Some(bounds) {
                                    view.bounds = Some(bounds);
                                    cx.notify();
                                }
                            })
                        }
                    },
                    // Typing and the IME, while there's a draft.
                    move |bounds, _, window, cx| {
                        if editing {
                            let focus = this.read(cx).focus.clone();
                            window.handle_input(&focus, ElementInputHandler::new(bounds, this), cx);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(div().flex().flex_col().mt(px(-self.shift)).children(lines))
            .when(scrollable && height > 0., |d| {
                d.child(
                    div().absolute().top_0().right_0().w(px(SCROLLBAR_W)).h_full().child(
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

/// Where a line breaks into rows `cols` columns wide (byte ranges): after
/// the last space in a row if there's one, else mid-word. The font is
/// monospaced, with wide characters (CJK, emoji) two columns, so this is
/// what's drawn, and every line's height is known without laying it out.
/// An empty line is one empty row.
fn wrap_rows(text: &str, cols: usize) -> Vec<Range<usize>> {
    let cols = cols.max(1);
    let mut rows = Vec::new();
    let (mut start, mut width, mut space) = (0, 0, None);
    for (i, c) in text.char_indices() {
        let w = c.width().unwrap_or(0);
        if width + w > cols && i > start {
            // Both just after an ASCII space or at a char's start (`i`).
            let end = space.filter(|&s| s > start).unwrap_or(i);
            rows.push(start..end);
            width = text[end..i].width();
            start = end;
            space = None;
            // What carried over, and a wide character, may still not fit.
            if width + w > cols && i > start {
                rows.push(start..i);
                (start, width) = (i, 0);
            }
        }
        width += w;
        if c == ' ' {
            space = Some(i + 1);
        }
    }
    rows.push(start..text.len());
    rows
}

/// A position in the view: a line and a row of it (0 unless wrapping).
type Pos = (u64, u64);

/// `n` rows after `pos`, stopping at the last row of line `last`; and how
/// many of the `n` were left when it stopped. `rows(line)` is how many rows
/// a line takes.
fn walk_forward(pos: Pos, n: u64, last: u64, rows: impl Fn(u64) -> u64) -> (Pos, u64) {
    let (mut line, mut row) = pos;
    let mut n = n;
    while n > 0 {
        let count = rows(line).max(1);
        let left = count - 1 - row.min(count - 1);
        if n <= left {
            return ((line, row + n), 0);
        }
        if line >= last {
            return ((line, count - 1), n - left);
        }
        n -= left + 1;
        line += 1;
        row = 0;
    }
    ((line, row), 0)
}

/// `n` rows before `pos`, stopping at the first row; and how many of the
/// `n` were left when it stopped.
fn walk_back(pos: Pos, n: u64, rows: impl Fn(u64) -> u64) -> (Pos, u64) {
    let (mut line, mut row) = pos;
    let mut n = n;
    while n > 0 {
        if n <= row {
            return ((line, row - n), 0);
        }
        if line == 0 {
            return ((0, 0), n - row);
        }
        n -= row + 1;
        line -= 1;
        row = rows(line).max(1) - 1;
    }
    ((line, row), 0)
}

/// `from` moved by `delta` lines, not below 0.
fn offset(from: u64, delta: i64) -> u64 {
    if delta < 0 {
        from.saturating_sub(delta.unsigned_abs())
    } else {
        from.saturating_add(delta.unsigned_abs())
    }
}

/// Finds a query in lines, ASCII letters in either case unless
/// `case_sensitive`. Made once a frame, not once a line. Lowercasing ASCII
/// keeps byte offsets, and a match of valid UTF-8 in valid UTF-8 starts and
/// ends on char boundaries.
struct LineFinder {
    finder: memchr::memmem::Finder<'static>,
    case_sensitive: bool,
}

impl LineFinder {
    /// None for an empty query, which matches nothing.
    fn new(query: &str, case_sensitive: bool) -> Option<Self> {
        if query.is_empty() {
            return None;
        }
        let needle = if case_sensitive {
            Cow::Borrowed(query)
        } else {
            Cow::Owned(query.to_ascii_lowercase())
        };
        Some(LineFinder {
            finder: memchr::memmem::Finder::new(needle.as_bytes()).into_owned(),
            case_sensitive,
        })
    }

    /// Where the query occurs in `text` (byte ranges).
    fn matches_in(&self, text: &str) -> Vec<Range<usize>> {
        let hay = if self.case_sensitive || !text.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Borrowed(text.as_bytes())
        } else {
            Cow::Owned(text.to_ascii_lowercase().into_bytes())
        };
        let len = self.finder.needle().len();
        self.finder.find_iter(&hay).map(|at| at..at + len).collect()
    }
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
    let total = view.source.line_count();
    let end = view.top.saturating_add(view.page()).min(total);
    let first = (view.top + 1).min(end);
    let indexing = if view.file.is_indexed() { "" } else { " (indexing)" };
    let indexing = match drafts::get(&view.key, cx) {
        Some(d) if d.dirty() => " · draft, unsaved",
        Some(_) => " · draft",
        None => indexing,
    };
    let cursor = view.cursor.map(|line| format!(" · cursor {}", line + 1)).unwrap_or_default();
    let selection = view
        .selection()
        .map(|(a, b)| format!(" · selected {}–{}", a + 1, b + 1))
        .unwrap_or_default();
    let find = view.file.current_find().map(|f| {
        let info = f.info();
        let state = if info.done { "" } else { ", searching" };
        format!(" · {} matching lines for {:?}{state}", info.matches, info.query)
    });
    let find = find.unwrap_or_default();
    let language =
        view.highlights.as_ref().map(|h| format!(" · {}", h.language().name())).unwrap_or_default();
    let wrapped = if view.wrap { " · wrapped" } else { "" };
    let summary = format!(
        "lines {first}–{end} of {total}{indexing}{language}{wrapped}{cursor}{selection}{find}"
    );
    let count = usize::try_from(end - view.top.min(end)).unwrap_or(0);
    let lines = match &view.source {
        Source::Disk(file) => {
            (view.top..).zip(file.lines(view.top, count, textfiles::VIEW_LINE_BYTES)).collect()
        }
        Source::Draft(_) => {
            (view.top..view.top + count as u64).map(|l| (l, view.source.line(l))).collect()
        }
    };
    Some(Shown { summary, lines })
}

/// A block being drawn: its number, its colours if they're done, and its
/// lines when they come from disk.
type Block = (u64, Option<Arc<[Spans]>>, Option<Arc<[String]>>);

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
        let matches_in = |text: &str, query: &str, case_sensitive| {
            LineFinder::new(query, case_sensitive).map(|f| f.matches_in(text)).unwrap_or_default()
        };
        assert_eq!(matches_in("all lower error", "Error", false), vec![10..15]);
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
    fn wraps_at_spaces_else_mid_word() {
        let rows = |text: &str, cols| {
            wrap_rows(text, cols).into_iter().map(|r| text[r].to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(rows("hello wide world", 8), ["hello ", "wide ", "world"]);
        assert_eq!(rows("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(rows("", 4), [""]);
        assert_eq!(rows("short", 80), ["short"]);
        assert_eq!(rows("ééé ééé", 4), ["ééé ", "ééé"]);
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let rows = |text: &str, cols| {
            wrap_rows(text, cols).into_iter().map(|r| text[r].to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(rows("日本語のテキスト", 6), ["日本語", "のテキ", "スト"]);
        assert_eq!(rows("ab日本", 3), ["ab", "日", "本"]);
        // What carries over from the last space, plus a wide character, may
        // still be too wide: it breaks again.
        assert_eq!(rows(" abc日", 4), [" ", "abc", "日"]);
        // Wider than a row on its own: a row of its own.
        assert_eq!(rows("日日", 1), ["日", "日"]);
        // Zero-width (a combining accent) stays with its letter.
        assert_eq!(rows("abe\u{301}", 3), ["abe\u{301}"]);
    }

    #[test]
    fn walks_rows_across_lines() {
        // Lines 0..5 take 1, 3, 1, 2, 1 rows.
        let rows = |line: u64| [1, 3, 1, 2, 1][line as usize];
        assert_eq!(walk_forward((0, 0), 2, 4, rows), ((1, 1), 0));
        assert_eq!(walk_forward((1, 1), 3, 4, rows), ((3, 0), 0));
        assert_eq!(walk_forward((3, 1), 5, 4, rows), ((4, 0), 4));
        assert_eq!(walk_back((3, 1), 3, rows), ((1, 2), 0));
        assert_eq!(walk_back((1, 1), 5, rows), ((0, 0), 3));
        // Not wrapping: one row a line.
        assert_eq!(walk_forward((10, 0), 5, 100, |_| 1), ((15, 0), 0));
        assert_eq!(walk_back((3, 0), 5, |_| 1), ((0, 0), 2));
    }

    #[test]
    fn offsets_stop_at_zero() {
        assert_eq!(offset(5, -10), 0);
        assert_eq!(offset(5, 3), 8);
        assert_eq!(offset(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn max_pos_memoizes_wrapped_calls_and_invalidates_on_changes() {
        use std::fmt::Write as _;

        let mut text = String::new();
        for i in 0..200 {
            writeln!(
                text,
                "line {i:04}: the quick brown fox jumps over the lazy dog repeatedly to wrap"
            )
            .unwrap();
        }
        let dir = std::env::temp_dir().join(format!("hal-fv-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wrapped.txt");
        std::fs::write(&path, &text).unwrap();
        let file = TextFile::open(&path).unwrap();
        for _ in 0..500 {
            if file.is_indexed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(file.is_indexed());

        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let view = cx.update(|_, cx| {
            cx.new(|cx| {
                let mut v = FileView::new("test", 1, file, cx);
                v.wrap = true;
                v.cols = 30;
                v.bounds =
                    Some(Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(300.), px(600.))));
                v
            })
        });
        cx.update(|_, cx| {
            let first = view.read(cx).max_pos();
            assert_eq!(view.read(cx).max_pos_computes.get(), 1);
            for _ in 0..50 {
                assert_eq!(view.read(cx).max_pos(), first);
            }
            assert_eq!(view.read(cx).max_pos_computes.get(), 1, "unchanged calls should hit cache");

            // Changing wrap cols invalidates.
            view.update(cx, |v, _| v.cols = 60);
            let wider = view.read(cx).max_pos();
            assert_eq!(view.read(cx).max_pos_computes.get(), 2);
            assert!(wider <= first);

            // Changing viewport height (rows_visible) invalidates.
            view.update(cx, |v, _| {
                v.bounds =
                    Some(Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(300.), px(300.))));
            });
            let shorter = view.read(cx).max_pos();
            assert_eq!(view.read(cx).max_pos_computes.get(), 3);
            assert!(shorter >= wider);

            // Toggling wrap off invalidates.
            view.update(cx, |v, _| v.wrap = false);
            let _ = view.read(cx).max_pos();
            assert_eq!(view.read(cx).max_pos_computes.get(), 4);
        });
        std::fs::remove_dir_all(&dir).ok();
    }
}
