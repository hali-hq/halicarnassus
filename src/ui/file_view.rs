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
//! Like terminals, each (plugin, file handle) gets one `FileView` entity in a
//! global map, so the position survives re-renders and hot reloads. It's
//! dropped once the plugin closes the file.

use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle, Entity,
    FocusHandle, Font, FontFeatures, FontStyle, FontWeight, Global, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels,
    Render, ScrollEvent, SharedString, Styled, Window, canvas, div, prelude::FluentBuilder as _,
    px,
};

use crate::{
    plugins::runtime::t,
    textfiles::{self, STRIDE, TextFile},
    ui::theme,
};

/// The app's mono size (code blocks and terminals use it too).
const DEFAULT_FONT_SIZE: f32 = 12.5;
const LINE_HEIGHT: f32 = 1.5;
const SCROLLBAR_W: f32 = 10.;
const MIN_THUMB: f32 = 24.;
/// Lines kept above a line scrolled to from code.
const CONTEXT_ABOVE: u64 = 3;
/// How often to re-read the line count while the file is being indexed.
const INDEX_POLL: Duration = Duration::from_millis(150);
/// A full line copied with ⌘C is cut here.
const COPY_LIMIT: usize = 1 << 20;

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
            let view = cx.new(|cx| {
                let mut view = FileView::new(plugin, spec.file, file, cx);
                if let Some(line) = pending {
                    view.go_to(line);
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
/// file, or of the next one it draws.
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

#[derive(Default)]
struct Store {
    views: HashMap<(String, u32), Entity<FileView>>,
    /// Scrolls asked for before the view existed.
    pending: HashMap<(String, u32), u64>,
}

impl Global for Store {}

/// Drop views (and pending scrolls) of files their plugin closed.
fn sweep(cx: &mut App) {
    let store = cx.global::<Store>();
    let gone = |(plugin, handle): &(String, u32)| textfiles::get(plugin, *handle).is_none();
    if store.views.keys().any(gone) || store.pending.keys().any(gone) {
        let store = cx.global_mut::<Store>();
        store.views.retain(|key, _| !gone(key));
        store.pending.retain(|key, _| !gone(key));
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
    /// Wheel distance (in lines) not yet turned into whole lines.
    carry: f32,
    /// Horizontal scroll, px.
    left: f32,
    /// The line clicked or scrolled to (⌘C copies it).
    highlight: Option<u64>,
    /// Where the text area was last laid out.
    bounds: Option<Bounds<Pixels>>,
    /// Pixels per line and per character, from the last render.
    line_h: f32,
    char_w: f32,
    gutter_w: f32,
    dragging_thumb: bool,
    polling: bool,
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
            carry: 0.,
            left: 0.,
            highlight: None,
            bounds: None,
            line_h: (DEFAULT_FONT_SIZE * LINE_HEIGHT).round(),
            char_w: DEFAULT_FONT_SIZE * 0.6,
            gutter_w: 0.,
            dragging_thumb: false,
            polling: false,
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

    fn set_top(&mut self, top: u64) {
        self.top = top.min(self.max_top());
    }

    fn scroll_by(&mut self, lines: i64) {
        let top = if lines < 0 {
            self.top.saturating_sub(lines.unsigned_abs())
        } else {
            self.top.saturating_add(lines as u64)
        };
        self.set_top(top);
    }

    fn go_to(&mut self, line: u64) {
        self.highlight = Some(line);
        self.top = line.saturating_sub(CONTEXT_ABOVE);
        // Clamped at the next render, once the size and line count are known.
    }

    // ---- Input -----------------------------------------------------------------------

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(self.line_h));
        cx.stop_propagation();
        self.left = (self.left - f32::from(delta.x)).max(0.);
        self.carry -= f32::from(delta.y) / self.line_h;
        let lines = self.carry.trunc();
        self.carry -= lines;
        if lines != 0. {
            self.scroll_by(lines as i64);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let page = self.page().saturating_sub(1).max(1) as i64;
        let cmd = keystroke.modifiers.platform;
        match keystroke.key.as_str() {
            "up" if cmd => self.top = 0,
            "down" if cmd => self.top = self.max_top(),
            "up" => self.scroll_by(-1),
            "down" => self.scroll_by(1),
            "pageup" => self.scroll_by(-page),
            "pagedown" | "space" => self.scroll_by(page),
            "home" => self.top = 0,
            "end" => self.top = self.max_top(),
            "left" => self.left = (self.left - self.char_w * 8.).max(0.),
            "right" => self.left += self.char_w * 8.,
            "c" if cmd => {
                if let Some(line) = self.highlight
                    && let Some(text) = self.file.lines(line, 1, COPY_LIMIT).pop()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some(bounds) = self.bounds else { return };
        let local = event.position - bounds.origin;
        let on_scrollbar = f32::from(local.x) >= f32::from(bounds.size.width) - SCROLLBAR_W;
        if on_scrollbar && self.max_top() > 0 {
            self.dragging_thumb = true;
            self.drag_to(f32::from(local.y), bounds);
        } else if local.y >= px(0.) {
            let line = self.top + (f32::from(local.y) / self.line_h) as u64;
            if line < self.file.line_count() {
                self.highlight = Some(line);
            }
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.dragging_thumb {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging_thumb = false;
            return;
        }
        if let Some(bounds) = self.bounds {
            self.drag_to(f32::from((event.position - bounds.origin).y), bounds);
            cx.notify();
        }
    }

    /// Put the scrollbar thumb's middle at `y` (px from the top of the view).
    fn drag_to(&mut self, y: f32, bounds: Bounds<Pixels>) {
        let height = f32::from(bounds.size.height);
        let (thumb, _) = self.thumb(height);
        let track = (height - thumb).max(1.);
        let fraction = ((y - thumb / 2.) / track).clamp(0., 1.);
        self.top = (fraction as f64 * self.max_top() as f64).round() as u64;
    }

    /// The thumb's height and top for a view `height` px tall.
    fn thumb(&self, height: f32) -> (f32, f32) {
        let total = self.file.line_count().max(1) as f64;
        let page = self.page() as f64;
        let thumb = ((page / total) as f32 * height).clamp(MIN_THUMB.min(height), height);
        let max_top = self.max_top();
        let at = if max_top == 0 { 0. } else { self.top as f64 / max_top as f64 };
        (thumb, (height - thumb) * at as f32)
    }

    /// Re-render while the file is still being indexed, so the line count
    /// and scrollbar keep up.
    fn poll_index(&mut self, cx: &mut Context<Self>) {
        if self.polling || self.file.is_indexed() {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(INDEX_POLL).await;
            let _ = this.update(cx, |this, cx| {
                this.polling = false;
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Drawing ---------------------------------------------------------------------

    fn row(&self, line: u64, text: &str) -> impl IntoElement {
        let highlighted = self.highlight == Some(line);
        div()
            .h(px(self.line_h))
            .flex()
            .flex_row()
            .when(highlighted, |d| d.bg(theme::surface_hover()))
            .when(self.line_numbers, |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(px(self.gutter_w))
                        .pr(px(self.char_w * 1.5))
                        .flex()
                        .justify_end()
                        .text_color(if highlighted { theme::text_muted() } else { theme::text_faint() })
                        .child(SharedString::from((line + 1).to_string())),
                )
            })
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .ml(px(-self.left))
                        .pl(px(self.char_w))
                        .whitespace_nowrap()
                        .child(SharedString::from(expand_tabs(text))),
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

        let total = self.file.line_count();
        self.set_top(self.top);
        let digits = total.max(1).to_string().len().max(3) as f32;
        self.gutter_w = (digits + 2.5) * self.char_w;

        // One more than fits, for the partly visible row at the bottom.
        let rows = self.page() + 1;
        let end = self.top.saturating_add(rows).min(total);
        let mut lines = Vec::with_capacity((end - self.top) as usize);
        let mut block: Option<(u64, Arc<Vec<String>>)> = None;
        for line in self.top..end {
            let n = line / STRIDE;
            if block.as_ref().is_none_or(|(b, _)| *b != n) {
                block = Some((n, self.file.block(n)));
            }
            let text = block
                .as_ref()
                .and_then(|(_, b)| b.get((line % STRIDE) as usize))
                .map_or("", String::as_str);
            lines.push(self.row(line, text).into_any_element());
        }
        self.poll_index(cx);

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
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging_thumb = false),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging_thumb = false))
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
            .child(div().flex().flex_col().children(lines))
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
                                .bg(if self.dragging_thumb {
                                    theme::text_faint()
                                } else {
                                    theme::border_strong()
                                }),
                        ),
                )
            })
    }
}

/// Tabs as 4 spaces (text runs don't lay out tab stops).
fn expand_tabs(text: &str) -> String {
    if text.contains('\t') { text.replace('\t', "    ") } else { text.to_owned() }
}

/// The focus handle of `plugin`'s view of file `handle`, once it's drawn.
pub fn focus_handle(plugin: &str, handle: u32, cx: &App) -> Option<FocusHandle> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), handle))?;
    Some(view.read(cx).focus.clone())
}
