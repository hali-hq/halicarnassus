//! A paired computer's terminal in a pane of this window
//! ([`hal_remote_proto::Feature::TerminalInput`]): the screen its computer
//! sends, drawn read-only from a [`ScreenModel`] (no emulator here), and
//! what the user does sent back as what they did (keys, text, pastes, mouse
//! events, the pane's size), for that computer to encode with its own modes.
//!
//! One view per (mount, process): the pane's selection, scroll into the
//! history, IME composition and drag are its own, anchored to rows by their
//! identity (a screen line, or a history number), and cleared when the model
//! says what they're anchored to may have moved ([`ScreenModel::resets`]).
//!
//! What `hal` types, pastes or clicks into it is refused here, before
//! anything is queued, as for a local terminal. An IME commit that arrives
//! after the pane lost focus (its focus token changed) is dropped.

use std::{collections::HashMap, ops::Range};

use alacritty_terminal::{
    term::{TermMode, cell::Flags, color::Colors},
    vte::ansi::{CursorShape, Rgb},
};
use gpui::{
    App, AppContext as _, Bounds, Context, CursorStyle, Entity, EntityInputHandler, FocusHandle,
    Focusable, Global, InteractiveElement, IntoElement, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled, UTF16Selection, Window, div, point,
    prelude::FluentBuilder as _, px,
};
use hal_remote_client::terminals::{HistoryEntry, Input, ScreenModel};
use hal_remote_proto::term::{self as wire, Line, TermColor};

use super::{
    DEFAULT_FONT_SIZE,
    colors::{self, Palette},
    element::{GridCell, GridCursor, GridLayout, GridSource, Metrics, Surface, TerminalElement},
    keys,
    state::TermSize,
};
use crate::{
    processes::term_core::mode_from,
    ui::{fonts, icons::Icon, theme},
};

/// What the computer side of the app does for a pane (`computers::terminals`).
pub trait Link {
    /// Attach to the terminal (again), unless that's under way.
    fn want(&self, server: &str, mount: u64, process: &str, cx: &mut App);
    /// Queue the user's input for `handle`.
    fn input(&self, server: &str, handle: u64, input: Input, cx: &mut App);
    /// Whether the computer is connected now.
    fn usable(&self, server: &str, cx: &App) -> bool;
    /// The computer's name, as banners say it.
    fn name(&self, _server: &str, _cx: &App) -> String {
        "The other computer".to_owned()
    }
}

/// A screen row or column (at most the protocol's 200 × 500) as the
/// wire's `u16`.
fn cell16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// Where a row of the viewport comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowId {
    /// A history row, by number (or a gap's first number).
    History(u64),
    /// A screen line.
    Screen(u16),
}

/// One end of a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Anchor {
    pub row: RowId,
    pub col: u16,
}

/// The views, by (mount, process), as the local ones are kept.
#[derive(Default)]
pub struct Store {
    pub views: HashMap<(u64, String), Entity<RemoteTerminalView>>,
}

impl Global for Store {}

pub struct RemoteTerminalView {
    pub server: String,
    pub mount: u64,
    pub process: String,
    pub handle: Option<u64>,
    /// The handle's first full frame has been applied: until then nothing
    /// shown is its terminal's, and no input goes.
    pub baseline: bool,
    pub model: ScreenModel,
    /// The model's resets this pane has caught up with.
    resets: u64,
    /// Why it couldn't attach, as the computer said.
    pub error: Option<String>,
    /// A refusal of the user's last input (`busy`), shown briefly.
    pub notice: Option<String>,
    focus: FocusHandle,
    pub font_size: f32,
    metrics: Option<Metrics>,
    /// Rows scrolled up into the history; 0: the live screen.
    scroll: usize,
    selection: Option<(Anchor, Anchor)>,
    selecting: bool,
    marked: Option<String>,
    /// Goes up with every focus change; an IME commit made under an older
    /// one is dropped.
    focus_token: u64,
    marked_token: u64,
    was_focused: bool,
    scroll_carry: f32,
    reporting: Option<MouseButton>,
    /// The cell the last reported drag was in: a move within it sends
    /// nothing.
    dragged: Option<(usize, usize)>,
    /// The size preference sent last: rows, cols and cell pixels.
    sent_size: Option<(u16, u16, u16, u16)>,
    /// What its history takes, as of the last frame.
    pub history_bytes: usize,
    link: std::rc::Rc<dyn Link>,
}

/// The pane for `process` of `server`'s mount `mount`, made the first time.
pub fn view(
    server: &str,
    mount: u64,
    process: &str,
    link: std::rc::Rc<dyn Link>,
    cx: &mut App,
) -> Entity<RemoteTerminalView> {
    let key = (mount, process.to_owned());
    if let Some(view) = cx.default_global::<Store>().views.get(&key).cloned() {
        return view;
    }
    let view = cx.new(|cx| RemoteTerminalView {
        server: server.to_owned(),
        mount,
        process: process.to_owned(),
        handle: None,
        baseline: false,
        model: ScreenModel::default(),
        resets: 0,
        error: None,
        notice: None,
        focus: cx.focus_handle(),
        font_size: DEFAULT_FONT_SIZE,
        metrics: None,
        scroll: 0,
        selection: None,
        selecting: false,
        marked: None,
        focus_token: 0,
        marked_token: 0,
        was_focused: false,
        scroll_carry: 0.,
        reporting: None,
        dragged: None,
        sent_size: None,
        history_bytes: 0,
        link,
    });
    cx.default_global::<Store>().views.insert(key, view.clone());
    init(cx);
    view
}

/// The terminal the user just opened on a computer, to focus once shown
/// (if that's soon: a request for one that never showed lapses), and the
/// focus it takes over: only if that still has the keyboard then.
#[derive(Default)]
struct FocusRequest(Option<(String, String, std::time::Instant, FocusHandle)>);

/// How long a [`FocusRequest`] waits for its terminal to show.
const FOCUS_REQUEST: std::time::Duration = std::time::Duration::from_secs(10);

impl Global for FocusRequest {}

/// Focus `server`'s terminal `process` when a pane first shows it, if
/// `from` (the pane that opened it) still has the keyboard then.
pub fn focus_when_shown(server: &str, process: &str, from: FocusHandle, cx: &mut App) {
    cx.default_global::<FocusRequest>().0 =
        Some((server.to_owned(), process.to_owned(), std::time::Instant::now(), from));
}

/// Whether a pane showing `server`'s `process` should take focus (once):
/// asked for, and the pane that asked still has the keyboard (the user
/// didn't move on meanwhile).
pub fn take_focus_request(server: &str, process: &str, window: &Window, cx: &mut App) -> bool {
    let Some(request) = cx.try_global::<FocusRequest>().and_then(|r| r.0.as_ref()) else {
        return false;
    };
    if request.2.elapsed() > FOCUS_REQUEST {
        cx.default_global::<FocusRequest>().0 = None;
        return false;
    }
    if (request.0.as_str(), request.1.as_str()) != (server, process) {
        return false;
    }
    let still = request.3.is_focused(window);
    cx.default_global::<FocusRequest>().0 = None;
    still
}

/// The views of `server`.
pub fn of_server(server: &str, cx: &App) -> Vec<Entity<RemoteTerminalView>> {
    cx.try_global::<Store>()
        .map(|s| s.views.values().filter(|v| v.read(cx).server == server).cloned().collect())
        .unwrap_or_default()
}

/// The view following `handle` of `server`.
pub fn by_handle(server: &str, handle: u64, cx: &App) -> Option<Entity<RemoteTerminalView>> {
    cx.try_global::<Store>()?
        .views
        .values()
        .find(|v| {
            let v = v.read(cx);
            v.server == server && v.handle == Some(handle)
        })
        .cloned()
}

/// The view of `process` in mount `mount`.
pub fn by_mount(mount: u64, process: &str, cx: &App) -> Option<Entity<RemoteTerminalView>> {
    cx.try_global::<Store>()?.views.get(&(mount, process.to_owned())).cloned()
}

/// Mount `mount` went: its terminals' panes go.
pub fn unmounted(mount: u64, cx: &mut App) {
    if let Some(store) = cx.try_global::<Store>() {
        if !store.views.keys().any(|(m, _)| *m == mount) {
            return;
        }
        cx.global_mut::<Store>().views.retain(|(m, _), _| *m != mount);
    }
}

/// Keys go to the focused remote terminal first, as to a local one.
fn init(cx: &mut App) {
    #[derive(Default)]
    struct Hooked;
    impl Global for Hooked {}
    if cx.has_global::<Hooked>() {
        return;
    }
    cx.set_global(Hooked);
    cx.intercept_keystrokes(|event, window, cx| {
        let Some(view) = cx
            .try_global::<Store>()
            .and_then(|s| s.views.values().find(|v| v.read(cx).focus.is_focused(window)).cloned())
        else {
            return;
        };
        if crate::plugins::key_taken(cx) {
            return;
        }
        let keystroke = event.keystroke.clone();
        if view.update(cx, |view, cx| view.keystroke(&keystroke, cx)) {
            cx.stop_propagation();
        }
    })
    .detach();
}

impl RemoteTerminalView {
    /// Input may go: attached, its computer connected.
    fn live(&self, cx: &App) -> Option<u64> {
        self.handle.filter(|_| self.link.usable(&self.server, cx))
    }

    /// A new handle (or none): what was shown was another handle's, maybe
    /// another shell's. It goes; input waits for this one's first full
    /// frame.
    pub fn rebind(&mut self, handle: Option<u64>, cx: &mut Context<Self>) {
        self.handle = handle;
        self.baseline = false;
        // The new handle hasn't heard this pane's size, nor anything it was
        // in the middle of.
        self.sent_size = None;
        self.reporting = None;
        self.dragged = None;
        self.selecting = false;
        self.marked = None;
        let resets = self.model.resets + 1;
        self.model = ScreenModel { resets, ..ScreenModel::default() };
        self.applied(cx);
    }

    /// A whole frame of this pane's handle: applied, or refused whole (the
    /// model as it was). A full frame applied lets input go. Whether it
    /// applied.
    pub fn apply_frame(&mut self, parts: &[wire::TermFrame], cx: &mut Context<Self>) -> bool {
        let full = parts.first().is_some_and(|p| p.base.is_none());
        let applied = self.model.apply(parts).is_ok();
        if applied && full {
            self.baseline = true;
        }
        self.notice = None;
        self.applied(cx);
        applied
    }

    /// Send what the user did, unless `hal` did it (refused here, before
    /// anything is queued) or the terminal can't take it now.
    fn send(&mut self, input: Input, cx: &mut Context<Self>) -> bool {
        if crate::processes::refuse_driven_terminal(&self.server).is_err() {
            return false;
        }
        let Some(handle) = self.live(cx) else { return false };
        if !self.baseline || self.model.exit.is_some() {
            return false;
        }
        self.link.input(&self.server, handle, input, cx);
        true
    }

    /// Typing goes to the live screen.
    fn back_to_screen(&mut self, cx: &mut Context<Self>) {
        if self.scroll != 0 || self.selection.is_some() {
            self.scroll = 0;
            self.selection = None;
            cx.notify();
        }
    }

    fn modes(&self) -> TermMode {
        mode_from(self.model.modes)
    }

    fn keystroke(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let m = &keystroke.modifiers;
        if m.platform && !(m.control || m.alt || m.shift) {
            match keystroke.key.as_str() {
                "v" => {
                    self.paste(cx);
                    return true;
                }
                "c" => {
                    return match self.selection_text().filter(|s| !s.is_empty()) {
                        Some(text) => {
                            crate::dev_terminals::write_clipboard(text, cx);
                            true
                        }
                        None => false,
                    };
                }
                "up" | "down" => {
                    self.scroll = if keystroke.key == "up" { self.history_len() } else { 0 };
                    cx.notify();
                    return true;
                }
                _ => {}
            }
        } else if m.platform {
            return false;
        }
        if self.marked.is_some() {
            return false;
        }
        // Whether it's the terminal's, by the modes drawn; the computer
        // encodes it with its own.
        if keys::to_esc(keystroke, self.modes(), true).is_none() {
            return false;
        }
        let modifiers = wire::Modifiers {
            control: m.control,
            alt: m.alt,
            shift: m.shift,
            platform: m.platform,
            function: m.function,
        };
        let input = Input::Key { key: keystroke.key.clone(), modifiers };
        if self.send(input, cx) {
            self.back_to_screen(cx);
        }
        true
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = crate::dev_terminals::read_clipboard(cx).filter(|t| !t.is_empty()) else {
            return;
        };
        if text.len() > wire::MAX_PASTE {
            self.notice = Some(format!(
                "That paste is too big for a terminal on another computer ({} KiB at most).",
                wire::MAX_PASTE / 1024
            ));
            cx.notify();
            return;
        }
        if self.model.uncertain {
            return;
        }
        if self.send(Input::Paste(text), cx) {
            self.back_to_screen(cx);
        }
    }

    // ---- Rows ---------------------------------------------------------------------

    fn history_len(&self) -> usize {
        self.model.history.len()
    }

    /// The viewport's rows, top first: history entries scrolled into view,
    /// then screen lines.
    fn visible(&self) -> Vec<Visible<'_>> {
        let rows = self.model.rows as usize;
        let history = self.history_len();
        let scroll = self.scroll.min(history);
        let start = history - scroll;
        let mut out: Vec<Visible<'_>> = self
            .model
            .history
            .iter()
            .skip(start)
            .take(rows)
            .map(|entry| match entry {
                HistoryEntry::Row(n, line) => Visible::History(*n, line),
                HistoryEntry::Gap(gap) => Visible::Gap(*gap),
            })
            .collect();
        let screen = rows - out.len();
        out.extend(
            self.model
                .lines
                .iter()
                .take(screen)
                .enumerate()
                .map(|(i, l)| Visible::Screen(cell16(i), l)),
        );
        out
    }

    fn row_id(&self, row: usize) -> Option<RowId> {
        self.visible().get(row).map(Visible::id)
    }

    /// The selection's text, wrapped rows joined, spacers left out.
    fn selection_text(&self) -> Option<String> {
        let (a, b) = self.selection?;
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let rows: Vec<(RowId, &Line)> = self
            .model
            .history
            .iter()
            .filter_map(|e| match e {
                HistoryEntry::Row(n, line) => Some((RowId::History(*n), line)),
                HistoryEntry::Gap(_) => None,
            })
            .chain(self.model.lines.iter().enumerate().map(|(i, l)| (RowId::Screen(cell16(i)), l)))
            .filter(|(id, _)| *id >= start.row && *id <= end.row)
            .collect();
        Some(copy_rows(&rows, start, end))
    }

    // ---- Mouse --------------------------------------------------------------------

    /// The viewport cell under `position`, and whether it's on the grid
    /// (not in the padding).
    fn cell(&self, position: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let metrics = self.metrics?;
        let size = TermSize { rows: self.model.rows.max(1), cols: self.model.cols.max(1) };
        let local = position - metrics.origin;
        let inside = local.x >= Pixels::ZERO
            && local.y >= Pixels::ZERO
            && local.x < metrics.cell_width * size.cols as f32
            && local.y < metrics.line_height * size.rows as f32;
        let (row, col, _) = metrics.cell_at(position, size);
        Some((row, col, inside))
    }

    fn reports_mouse(&self, shift: bool) -> bool {
        self.model.modes & wire::mode::MOUSE != 0 && !shift && self.scroll == 0
    }

    fn mouse(
        &mut self,
        kind: wire::MouseKind,
        button: MouseButton,
        (row, col): (usize, usize),
        mods: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.uncertain {
            return false;
        }
        let button = match button {
            MouseButton::Middle => wire::MouseButton::Middle,
            MouseButton::Right => wire::MouseButton::Right,
            _ => wire::MouseButton::Left,
        };
        let modifiers = wire::Modifiers {
            control: mods.control,
            alt: mods.alt,
            shift: mods.shift,
            platform: mods.platform,
            function: mods.function,
        };
        self.send(
            Input::Mouse {
                size_seq: self.model.size_seq,
                kind,
                button,
                row: cell16(row),
                col: cell16(col),
                modifiers,
            },
            cx,
        )
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        let Some((row, col, inside)) = self.cell(event.position) else { return };
        if self.reports_mouse(event.modifiers.shift) {
            if inside
                && self.mouse(wire::MouseKind::Down, event.button, (row, col), event.modifiers, cx)
            {
                self.reporting = Some(event.button);
                self.dragged = Some((row, col));
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let Some(id) = self.row_id(row) else { return };
        // A double click takes the word, a triple click the row, as in a
        // local terminal.
        if event.click_count >= 2 && !event.modifiers.shift {
            let text = match self.visible().get(row) {
                Some(Visible::History(_, line) | Visible::Screen(_, line)) => line.text.clone(),
                _ => return,
            };
            let (from, to) = if event.click_count == 2 {
                word_at(&text, col)
            } else {
                (0, text.chars().count().saturating_sub(1))
            };
            self.selection =
                Some((Anchor { row: id, col: cell16(from) }, Anchor { row: id, col: cell16(to) }));
            self.selecting = false;
            cx.notify();
            return;
        }
        let at = Anchor { row: id, col: cell16(col) };
        self.selection = match (self.selection, event.modifiers.shift) {
            (Some((anchor, _)), true) => Some((anchor, at)),
            _ => Some((at, at)),
        };
        self.selecting = true;
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting {
            // Only when the program asks for drags, and once per cell.
            let wants = self.model.modes & (wire::mode::MOUSE_DRAG | wire::mode::MOUSE_MOTION) != 0;
            if wants
                && event.pressed_button == Some(button)
                && let Some((row, col, true)) = self.cell(event.position)
                && self.dragged != Some((row, col))
            {
                self.dragged = Some((row, col));
                self.mouse(wire::MouseKind::Drag, button, (row, col), event.modifiers, cx);
            }
            return;
        }
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let Some((row, col, _)) = self.cell(event.position) else { return };
        if let (Some(id), Some((anchor, _))) = (self.row_id(row), self.selection) {
            self.selection = Some((anchor, Anchor { row: id, col: cell16(col) }));
            cx.notify();
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting.take() {
            self.dragged = None;
            if let Some((row, col, true)) = self.cell(event.position) {
                self.mouse(wire::MouseKind::Up, button, (row, col), event.modifiers, cx);
            }
            return;
        }
        self.selecting = false;
        if self.selection.is_some_and(|(a, b)| a == b) {
            self.selection = None;
            cx.notify();
        }
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(metrics) = self.metrics else { return };
        let delta = event.delta.pixel_delta(metrics.line_height).y;
        self.scroll_carry += delta / metrics.line_height;
        #[expect(clippy::cast_possible_truncation, reason = "a wheel event's lines, a handful")]
        let lines = self.scroll_carry.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_carry -= lines as f32;
        cx.stop_propagation();
        let modes = self.model.modes;
        if self.reports_mouse(event.modifiers.shift) {
            if let Some((row, col, true)) = self.cell(event.position) {
                let kind =
                    if lines > 0 { wire::MouseKind::WheelUp } else { wire::MouseKind::WheelDown };
                for _ in 0..lines.unsigned_abs().min(10) {
                    self.mouse(kind, MouseButton::Left, (row, col), event.modifiers, cx);
                }
            }
        } else if modes & wire::mode::ALT_SCREEN != 0 && modes & wire::mode::ALTERNATE_SCROLL != 0 {
            // Full-screen programs without mouse support: arrows.
            let key = if lines > 0 { "up" } else { "down" };
            for _ in 0..lines.unsigned_abs().min(10) {
                let input = Input::Key { key: key.into(), modifiers: wire::Modifiers::default() };
                self.send(input, cx);
            }
        } else {
            let history = self.history_len();
            self.scroll = if lines > 0 {
                self.scroll.saturating_add(lines.unsigned_abs() as usize).min(history)
            } else {
                self.scroll.saturating_sub(lines.unsigned_abs() as usize)
            };
            cx.notify();
        }
    }

    /// A frame came: keep the pane's anchors if they still mean something.
    pub fn applied(&mut self, cx: &mut Context<Self>) {
        if self.model.resets != self.resets {
            self.resets = self.model.resets;
            self.selection = None;
            self.scroll = 0;
        }
        self.scroll = self.scroll.min(self.history_len());
        self.history_bytes = self.model.history_bytes();
        cx.notify();
    }

    /// The pane's preference changed (or it was just focused): say so.
    fn prefer(&mut self, fits: TermSize, cell_px: (u16, u16), claim: bool, cx: &mut Context<Self>) {
        let size = (fits.rows, fits.cols, cell_px.0, cell_px.1);
        if self.sent_size == Some(size) && !claim {
            return;
        }
        let Some(handle) = self.live(cx) else { return };
        self.sent_size = Some(size);
        let input = Input::Size {
            rows: fits.rows,
            cols: fits.cols,
            cell_w: f32::from(cell_px.0),
            cell_h: f32::from(cell_px.1),
            claim,
        };
        // A size isn't the user typing: never refused as `hal` input.
        self.link.input(&self.server, handle, input, cx);
    }

    /// Bounds of the cursor cell, for the IME candidate window.
    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let metrics = self.metrics?;
        let cursor = self.cursor()?;
        Some(Bounds::new(
            point(
                metrics.origin.x + metrics.cell_width * cursor.col as f32,
                metrics.origin.y + metrics.line_height * cursor.row as f32,
            ),
            gpui::size(metrics.cell_width, metrics.line_height),
        ))
    }

    fn cursor(&self) -> Option<GridCursor> {
        let c = self.model.cursor;
        if !c.visible || self.scroll > 0 {
            return None;
        }
        let shape = match c.shape {
            wire::CursorShape::Underline => CursorShape::Underline,
            wire::CursorShape::Beam => CursorShape::Beam,
            wire::CursorShape::HollowBlock => CursorShape::HollowBlock,
            _ => CursorShape::Block,
        };
        let wide = self
            .model
            .lines
            .get(c.row as usize)
            .is_some_and(|l| l.style_at(c.col).flags & wire::flags::WIDE != 0);
        Some(GridCursor { row: c.row as usize, col: c.col as usize, shape, wide })
    }

    /// The message shown over it, if any.
    /// What the banner under the rows says, and whether the user may
    /// dismiss it. Offline and an ended program aren't here: the remote
    /// view says the first, Terminal's own bar the second.
    fn banner(&self, cx: &App) -> Option<(String, bool)> {
        if let Some(error) = &self.error {
            return Some((error.clone(), false));
        }
        // Nothing more goes once it ended: nothing to warn about.
        if self.baseline && self.model.uncertain && self.model.exit.is_none() {
            let name = self.link.name(&self.server, cx);
            return Some((
                format!(
                    "{name} restarted: until this program switches screens, pasting and the \
                     mouse are off."
                ),
                false,
            ));
        }
        self.notice.clone().map(|notice| (notice, true))
    }

    /// Waiting for the handle's first full frame (connected, no error).
    fn connecting(&self, cx: &App) -> bool {
        !self.baseline && self.error.is_none() && self.link.usable(&self.server, cx)
    }
}

/// The columns (inclusive) of the word around column `col` of a row's
/// `text` (one character per column): letters, digits and the characters
/// paths and URLs use; anything else is a word of its own.
fn word_at(text: &str, col: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let Some(&at) = chars.get(col) else { return (col, col) };
    let wordy = |c: char| c.is_alphanumeric() || "_-./~:@%+#?=&".contains(c);
    if !wordy(at) {
        return (col, col);
    }
    let from = chars[..col].iter().rposition(|c| !wordy(*c)).map_or(0, |i| i + 1);
    let to = chars[col..].iter().position(|c| !wordy(*c)).map_or(chars.len(), |i| col + i) - 1;
    (from, to)
}

/// A row of the viewport.
pub enum Visible<'a> {
    History(u64, &'a Line),
    Gap(wire::Gap),
    Screen(u16, &'a Line),
}

impl Visible<'_> {
    fn id(&self) -> RowId {
        match self {
            Visible::History(n, _) => RowId::History(*n),
            Visible::Gap(gap) => RowId::History(gap.from),
            Visible::Screen(i, _) => RowId::Screen(*i),
        }
    }
}

/// The text of `rows` from `start` to `end` (inclusive), as copying takes
/// it: a row that wraps runs on into the next, spacers are nothing, and
/// trailing blanks at a row's end go.
pub fn copy_rows(rows: &[(RowId, &Line)], start: Anchor, end: Anchor) -> String {
    let mut out = String::new();
    for (i, (id, line)) in rows.iter().enumerate() {
        let from = if *id == start.row { start.col } else { 0 };
        let to = if *id == end.row { end.col.saturating_add(1) } else { u16::MAX };
        let mut text = String::new();
        for (col, c) in line.text.chars().enumerate() {
            let col = cell16(col);
            if col < from || col >= to {
                continue;
            }
            let flags = line.style_at(col).flags;
            if flags & (wire::flags::WIDE_SPACER | wire::flags::LEADING_WIDE_SPACER) != 0 {
                continue;
            }
            text.push(c);
            if let Some((_, extra)) = line.extras.iter().find(|(c, _)| *c == col) {
                text.push_str(extra);
            }
        }
        let last = i + 1 == rows.len();
        if line.wrapped && !last {
            out.push_str(&text);
        } else {
            out.push_str(text.trim_end());
            if !last {
                out.push('\n');
            }
        }
    }
    out
}

/// What [`layout_source`](super::element::layout_source) draws for a pane.
pub struct ModelSource<'a> {
    pub visible: Vec<Visible<'a>>,
    pub cols: u16,
    pub cursor: Option<GridCursor>,
    pub selection: Option<(Anchor, Anchor)>,
    pub palette: Palette,
    pub overrides: Colors,
}

impl ModelSource<'_> {
    fn color(&self, color: TermColor) -> gpui::Hsla {
        match color {
            TermColor::Named(n) => colors::table_with(&self.palette, n as usize, &self.overrides),
            TermColor::Indexed(i) => colors::table_with(&self.palette, i as usize, &self.overrides),
            TermColor::Rgb([r, g, b]) => colors::from_rgb(Rgb { r, g, b }),
        }
    }

    fn selected(&self, row: RowId, col: u16) -> bool {
        let Some((a, b)) = self.selection else { return false };
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let at = Anchor { row, col };
        at >= start && at <= end && start != end
    }
}

/// The protocol's style flags as alacritty's, which the layout reads.
pub fn flags_of(bits: u16) -> Flags {
    use wire::flags as f;
    [
        (f::BOLD, Flags::BOLD),
        (f::DIM, Flags::DIM),
        (f::ITALIC, Flags::ITALIC),
        (f::UNDERLINE, Flags::UNDERLINE),
        (f::DOUBLE_UNDERLINE, Flags::DOUBLE_UNDERLINE),
        (f::UNDERCURL, Flags::UNDERCURL),
        (f::DOTTED_UNDERLINE, Flags::DOTTED_UNDERLINE),
        (f::DASHED_UNDERLINE, Flags::DASHED_UNDERLINE),
        (f::INVERSE, Flags::INVERSE),
        (f::HIDDEN, Flags::HIDDEN),
        (f::STRIKEOUT, Flags::STRIKEOUT),
        (f::WIDE, Flags::WIDE_CHAR),
        (f::WIDE_SPACER, Flags::WIDE_CHAR_SPACER),
        (f::LEADING_WIDE_SPACER, Flags::LEADING_WIDE_CHAR_SPACER),
    ]
    .iter()
    .filter(|(bit, _)| bits & bit != 0)
    .fold(Flags::empty(), |all, (_, flag)| all | *flag)
}

impl GridSource for ModelSource<'_> {
    fn cursor(&self) -> Option<GridCursor> {
        self.cursor.as_ref().map(|c| GridCursor {
            row: c.row,
            col: c.col,
            shape: c.shape,
            wide: c.wide,
        })
    }

    fn cells(&self, f: &mut dyn FnMut(GridCell<'_>)) {
        for (row, visible) in self.visible.iter().enumerate() {
            let (id, line) = match visible {
                Visible::History(_, line) | Visible::Screen(_, line) => (visible.id(), *line),
                Visible::Gap(gap) => {
                    let text = format!("··· {} rows not shown ···", gap.to - gap.from);
                    for (col, c) in text.chars().take(self.cols as usize).enumerate() {
                        f(GridCell {
                            row,
                            col,
                            c,
                            fg: colors::foreground().opacity(0.5),
                            bg: None,
                            flags: Flags::ITALIC,
                            extra: "",
                            selected: false,
                        });
                    }
                    continue;
                }
            };
            let mut runs = line.styles.iter().peekable();
            let mut style = wire::Style::plain();
            for (col, c) in line.text.chars().enumerate().take(self.cols as usize) {
                let col16 = cell16(col);
                while let Some((start, next)) = runs.peek() {
                    if *start > col16 {
                        break;
                    }
                    style = *next;
                    runs.next();
                }
                let extra =
                    line.extras.iter().find(|(at, _)| *at == col16).map_or("", |(_, e)| e.as_str());
                let bg = (style.bg != TermColor::background()).then(|| self.color(style.bg));
                f(GridCell {
                    row,
                    col,
                    c,
                    fg: self.color(style.fg),
                    bg,
                    flags: flags_of(style.flags),
                    extra,
                    selected: self.selected(id, col16),
                });
            }
        }
    }
}

impl Surface for RemoteTerminalView {
    fn font_size(&self) -> f32 {
        self.font_size
    }

    fn focus_handle_of(&self) -> &FocusHandle {
        &self.focus
    }

    fn place(
        &mut self,
        metrics: Metrics,
        cell_px: (u16, u16),
        fits: TermSize,
        focused: bool,
        cx: &mut Context<Self>,
    ) {
        self.metrics = Some(metrics);
        if self.handle.is_none() && self.error.is_none() {
            let (server, mount, process) = (self.server.clone(), self.mount, self.process.clone());
            let link = self.link.clone();
            cx.defer(move |cx| link.want(&server, mount, &process, cx));
        }
        // Focus moved: a new token, and focusing claims the size.
        let claim = focused && !self.was_focused;
        if focused != self.was_focused {
            self.was_focused = focused;
            self.focus_token += 1;
        }
        let fits = TermSize {
            rows: fits.rows.clamp(wire::MIN_ROWS, wire::MAX_ROWS),
            cols: fits.cols.clamp(wire::MIN_COLS, wire::MAX_COLS),
        };
        self.prefer(fits, cell_px, claim, cx);
    }

    fn layout(&self, focused: bool) -> GridLayout {
        let mut overrides = Colors::default();
        for (index, [r, g, b]) in &self.model.palette {
            if (*index as usize) < alacritty_terminal::term::color::COUNT {
                overrides[*index as usize] = Some(Rgb { r: *r, g: *g, b: *b });
            }
        }
        let source = ModelSource {
            visible: self.visible(),
            cols: self.model.cols,
            cursor: self.cursor(),
            selection: self.selection,
            palette: Palette::current(),
            overrides,
        };
        super::element::layout_source(&source, focused)
    }

    fn marked(&self) -> Option<String> {
        self.marked.clone()
    }
}

impl Focusable for RemoteTerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RemoteTerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let banner = self.banner(cx);
        let connecting = self.connecting(cx);
        div()
            .id(SharedString::from(format!("remote-terminal-{}-{}", self.mount, self.process)))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .relative()
            .bg(colors::background())
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .flex()
            .flex_col()
            // The rows shrink above the banner, never under it.
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(TerminalElement { view: cx.entity() })
                    .when(connecting, |d| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .text_size(fonts::scaled(12.))
                                .text_color(theme::text_muted())
                                .child(crate::ui::spinner())
                                .child("Connecting to the terminal…"),
                        )
                    }),
            )
            .when_some(banner, |d, (text, dismissible)| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .mx_2()
                        .mb_2()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme::warning().opacity(0.35))
                        .bg(theme::warning_soft())
                        .text_size(fonts::scaled(12.))
                        .text_color(theme::text())
                        .child(Icon::Alert.svg().size_3().flex_none().text_color(theme::warning()))
                        .child(div().flex_1().min_w_0().child(text))
                        .when(dismissible, |d| {
                            d.child(
                                div()
                                    .id("dismiss-terminal-notice")
                                    .flex_none()
                                    .px_1()
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .text_color(theme::text_muted())
                                    .hover(|s| s.bg(theme::surface_raised()))
                                    .child("✕")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|pane, _, _, cx| {
                                        pane.notice = None;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
            })
    }
}

/// Typed text and IME commits arrive here.
impl EntityInputHandler for RemoteTerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composed = self.marked.take().is_some();
        // A commit of a composition begun before focus moved: dropped.
        if composed && self.marked_token != self.focus_token {
            cx.notify();
            return;
        }
        self.commit(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _selected: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.is_none() {
            self.marked_token = self.focus_token;
        }
        self.marked = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.cursor_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl RemoteTerminalView {
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// A paste of `text`, as ⌘V with it on the clipboard.
    pub fn paste_text(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() || text.len() > wire::MAX_PASTE || self.model.uncertain {
            return;
        }
        if self.send(Input::Paste(text), cx) {
            self.back_to_screen(cx);
        }
    }

    /// `HAL_TERMINAL_INPUT`'s key: as the keystroke would be.
    pub fn dev_key(&mut self, key: &str, mods: wire::Modifiers, cx: &mut Context<Self>) {
        let keystroke = Keystroke {
            modifiers: gpui::Modifiers {
                control: mods.control,
                alt: mods.alt,
                shift: mods.shift,
                platform: mods.platform,
                function: mods.function,
            },
            key: key.to_owned(),
            key_char: None,
        };
        self.keystroke(&keystroke, cx);
    }

    /// `HAL_TERMINAL_INPUT`'s mouse event at a cell.
    pub fn dev_mouse(
        &mut self,
        row: u16,
        col: u16,
        kind: wire::MouseKind,
        button: wire::MouseButton,
        cx: &mut Context<Self>,
    ) {
        let button = match button {
            wire::MouseButton::Middle => MouseButton::Middle,
            wire::MouseButton::Right => MouseButton::Right,
            _ => MouseButton::Left,
        };
        self.mouse(kind, button, (row.into(), col.into()), gpui::Modifiers::default(), cx);
    }

    /// `HAL_TERMINAL_INPUT`'s focus change: a composition begun before it
    /// is stale.
    pub fn dev_focus_moved(&mut self) {
        self.focus_token += 1;
    }

    /// Text typed or committed: sent in pieces the protocol takes.
    pub fn commit(&mut self, text: &str, cx: &mut Context<Self>) {
        let mut rest = text;
        while !rest.is_empty() {
            let mut at = rest.len().min(wire::MAX_TEXT);
            while !rest.is_char_boundary(at) {
                at -= 1;
            }
            let (now, later) = rest.split_at(at);
            if !self.send(Input::Text(now.to_owned()), cx) {
                return;
            }
            rest = later;
        }
        self.back_to_screen(cx);
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
