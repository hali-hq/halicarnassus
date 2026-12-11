//! The native terminal element behind the `terminal` node kind: VT emulation
//! (alacritty_terminal), grid rendering, keyboard/paste/mouse input and PTY
//! resizing for a plugin-owned process (see src/processes).
//!
//! Each (plugin, process id) gets one `TerminalView` entity, kept in a global
//! map rather than in the plugin's view, so re-renders, hot reloads and
//! crash-reloads all re-attach to the same screen. A view replays the
//! process's buffered output on first attach, then follows `on_output`. It's
//! dropped once the process is forgotten.
//!
//! Keys: a keystroke interceptor (which runs before key bindings) sends
//! terminal keys (enter, escape, arrows, ctrl-…, option-as-meta) to the
//! focused terminal so app bindings like Esc don't steal them. Of the ⌘
//! keys it takes the macOS line-editing ones (⌘← ⌘→ ⌘⌫, and ⌘↑ ⌘↓ to
//! scroll) plus the clipboard keys (`keys::clipboard`: ⌘C and ⌘V, or
//! Ctrl+C and Ctrl+V elsewhere); other ⌘ shortcuts (⌘K and friends) and unbound
//! combinations pass through to the app. Keys the app's own interceptor
//! took first (`plugins::key_taken`) are left alone. Plain typing arrives
//! through the input handler, so IME works.
//!
//! What `hal` input types, pastes, clicks or scrolls into a terminal never
//! reaches its process: `processes::write_native` refuses it, so `hal keys`
//! can't run commands a thread's Bash rules don't allow.

pub(crate) mod colors;
mod element;
pub(crate) mod keys;
pub(crate) mod remote;
pub(crate) mod state;

use std::{collections::HashMap, ops::Range, rc::Rc};

use alacritty_terminal::{
    grid::Scroll,
    index::{Column, Line, Point as GridPoint, Side},
    selection::{Selection, SelectionType},
    term::TermMode,
};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, CursorStyle, Entity, EntityInputHandler,
    FocusHandle, Focusable, Global, InteractiveElement, IntoElement, Keystroke, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ScrollEvent, SharedString, Styled, UTF16Selection, Window, div, point,
};

use self::{
    element::{Metrics, PaintCacheKey, ShapedGrid, TerminalElement},
    state::{TermSize, TermState},
};
use crate::{plugins::runtime::t, processes, ui::theme};

/// The app's mono size (code blocks use it too).
pub(crate) const DEFAULT_FONT_SIZE: f32 = 12.5;
/// Output is pulled from the process in chunks of this size.
const READ_CHUNK: usize = 1 << 20;

pub fn element(
    plugin: &str,
    spec: &t::TerminalSpec,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    init(cx);
    sweep(cx);
    let theme_gen = theme::generation();
    if cx.global::<Store>().palette_gen != Some(theme_gen) {
        cx.global_mut::<Store>().palette_gen = Some(theme_gen);
        processes::sync_palette();
    }
    let key = (plugin.to_owned(), spec.process.clone());
    let view = match cx.global::<Store>().views.get(&key).cloned() {
        Some(view) => view,
        None => {
            let Some(view) = attach(plugin, &spec.process, cx) else {
                return missing(&spec.process);
            };
            // A terminal showing up for the first time (usually a new tab)
            // takes focus, so you can type straight away.
            let handle = view.read(cx).focus.clone();
            window.focus(&handle, cx);
            view
        }
    };
    let font_size = spec.font_size.filter(|s| *s >= 4.).unwrap_or(DEFAULT_FONT_SIZE);
    if view.read(cx).font_size != font_size {
        view.update(cx, |v, _| v.font_size = font_size);
    }
    view.into_any_element()
}

fn missing(process: &str) -> AnyElement {
    div()
        .size_full()
        .p_3()
        .text_xs()
        .text_color(theme::text_faint())
        .child(format!("No process “{process}”"))
        .into_any_element()
}

// ---- The global map ----------------------------------------------------------------

#[derive(Default)]
struct Store {
    views: HashMap<(String, String), Entity<TerminalView>>,
    /// The `theme::generation()` last synced to process terminal palettes.
    palette_gen: Option<u64>,
}

impl Global for Store {}

fn init(cx: &mut App) {
    if cx.has_global::<Store>() {
        return;
    }
    cx.set_global(Store::default());
    processes::on_output(cx, |plugin, id, _end, cx| {
        let key = (plugin.to_owned(), id.to_owned());
        if let Some(view) = cx.global::<Store>().views.get(&key).cloned() {
            view.update(cx, |view, cx| view.pull(true, cx));
        }
    });
    cx.intercept_keystrokes(|event, window, cx| {
        let Some(view) = focused(window, cx) else { return };
        let keystroke = event.keystroke.clone();
        // The app took it (⌘⌫ answering an approval card, Esc closing a
        // popup), or it's the app's Restart or Reload key: not the terminal's.
        if crate::plugins::key_taken(cx) || crate::plugins::keys::passes_terminal(&keystroke, cx) {
            return;
        }
        if view.update(cx, |view, cx| view.keystroke(&keystroke, cx)) {
            cx.stop_propagation();
        }
    })
    .detach();
}

/// The terminal that has keyboard focus, if any.
fn focused(window: &Window, cx: &App) -> Option<Entity<TerminalView>> {
    cx.try_global::<Store>()?.views.values().find(|v| v.read(cx).focus.is_focused(window)).cloned()
}

/// Drop terminals whose processes were forgotten.
fn sweep(cx: &mut App) {
    let gone: Vec<(String, String)> = cx
        .global::<Store>()
        .views
        .iter()
        .filter(|((plugin, id), view)| {
            !view.read(cx).detached && processes::is_pty(plugin, id, cx).is_none()
        })
        .map(|(key, _)| key.clone())
        .collect();
    if !gone.is_empty() {
        let store = cx.global_mut::<Store>();
        for key in gone {
            store.views.remove(&key);
        }
    }
}

fn attach(plugin: &str, id: &str, cx: &mut App) -> Option<Entity<TerminalView>> {
    let Some(pty) = processes::is_pty(plugin, id, cx) else {
        return demo(plugin, id, cx);
    };
    let view = cx.new(|cx| TerminalView::new(plugin, id, pty, false, cx));
    // Replay what's buffered. Answers to old queries in it are stale, so
    // they aren't sent.
    view.update(cx, |view, cx| view.pull(false, cx));
    cx.global_mut::<Store>().views.insert((plugin.to_owned(), id.to_owned()), view.clone());
    Some(view)
}

/// Dev-only (`--features dev-screenshot`): with `HAL_TERMINAL_DEMO` set, a
/// terminal node whose process doesn't exist shows canned output instead, so
/// rendering can be checked without a process registry.
#[cfg(feature = "dev-screenshot")]
fn demo(plugin: &str, id: &str, cx: &mut App) -> Option<Entity<TerminalView>> {
    std::env::var_os("HAL_TERMINAL_DEMO")?;
    let view = cx.new(|cx| {
        let mut view = TerminalView::new(plugin, id, true, true, cx);
        view.state.feed(DEMO.as_bytes());
        view
    });
    cx.global_mut::<Store>().views.insert((plugin.to_owned(), id.to_owned()), view.clone());
    Some(view)
}

#[cfg(not(feature = "dev-screenshot"))]
fn demo(_: &str, _: &str, _: &mut App) -> Option<Entity<TerminalView>> {
    None
}

#[cfg(feature = "dev-screenshot")]
const DEMO: &str = concat!(
    "\x1b]0;demo — zsh\x07",
    "\x1b[1;32mpi@mac\x1b[0m:\x1b[1;34m~/git/halicarnassus\x1b[0m$ ls --color\r\n",
    "\x1b[1;34msrc\x1b[0m  \x1b[1;34mplugins\x1b[0m  Cargo.toml  \x1b[1;32mscripts/bundle.sh\x1b[0m  README.md\r\n",
    "\x1b[1;32mpi@mac\x1b[0m:\x1b[1;34m~/git/halicarnassus\x1b[0m$ printf colors\r\n",
    "\x1b[30m black \x1b[31m red \x1b[32m green \x1b[33m yellow \x1b[34m blue \x1b[35m magenta \x1b[36m cyan \x1b[37m white\x1b[0m\r\n",
    "\x1b[90m black \x1b[91m red \x1b[92m green \x1b[93m yellow \x1b[94m blue \x1b[95m magenta \x1b[96m cyan \x1b[97m white\x1b[0m\r\n",
    "\x1b[41m  \x1b[42m  \x1b[43m  \x1b[44m  \x1b[45m  \x1b[46m  \x1b[47m  \x1b[0m ",
    "\x1b[48;5;196m  \x1b[48;5;208m  \x1b[48;5;226m  \x1b[48;5;46m  \x1b[48;5;21m  \x1b[48;5;93m  \x1b[48;5;240m  \x1b[48;5;250m  \x1b[0m ",
    "\x1b[48;2;255;100;0m  \x1b[48;2;0;160;255m  \x1b[48;2;120;60;200m  \x1b[0m\r\n",
    "\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4munderline\x1b[0m \x1b[9mstrike\x1b[0m \x1b[2mdim\x1b[0m \x1b[7minverse\x1b[0m ",
    "\x1b[38;2;255;140;80mtruecolor\x1b[0m \x1b[38;5;141m256-color\x1b[0m\r\n",
    "wide: 漢字かな 🦀 ✓ │ box ┌─┐ └─┘\r\n",
    "\x1b[1;32mpi@mac\x1b[0m:\x1b[1;34m~/git/halicarnassus\x1b[0m$ cargo test\r\n",
    "\x1b[1;32m   Compiling\x1b[0m halicarnassus v0.1.0\r\n",
    "\x1b[1;32m    Finished\x1b[0m `test` profile in 4.2s\r\n",
    "test result: \x1b[32mok\x1b[0m. 42 passed; 0 failed\r\n",
    "\x1b[1;32mpi@mac\x1b[0m:\x1b[1;34m~/git/halicarnassus\x1b[0m$ ",
);

// ---- The view ----------------------------------------------------------------------

pub struct TerminalView {
    plugin: String,
    id: String,
    pub(crate) state: TermState,
    pub(crate) focus: FocusHandle,
    pub(crate) font_size: f32,
    /// Where the grid was last painted.
    pub(crate) metrics: Option<Metrics>,
    pty: bool,
    /// Not backed by a process (the dev demo).
    detached: bool,
    /// IME composition in progress.
    pub(crate) marked: Option<String>,
    /// The preference stated last (size, cell pixels), and the terminal's
    /// shared state to read the applied size from: while the pane's size
    /// holds, a frame looks it up there, with no registry lookup.
    stated: Option<(TermSize, (u16, u16))>,
    shared: Option<std::sync::Arc<crate::processes::term_link::TermShared>>,
    /// Sub-line scroll distance carried between wheel events.
    scroll_carry: f32,
    selecting: bool,
    /// Which button a mouse report is in progress for.
    reporting: Option<MouseButton>,
    /// Bumped on every mutation to the terminal grid, selection, scroll offset,
    /// or size so unchanged paint frames reuse the shaped grid.
    pub(crate) grid_version: u64,
    pub(crate) paint_cache: Option<(PaintCacheKey, Rc<ShapedGrid>)>,
    #[cfg(test)]
    pub(crate) shape_calls: usize,
}

/// The most of a process's output [`screen_text`] replays.
const SCREEN_REPLAY: usize = 4 << 20;

/// `plugin`'s process `id`'s screen as text, emulated afresh from its
/// buffered output, at its PTY's size (else 24 × 80): one string per row,
/// and the size (cols, rows). For the phone's read-only terminal. No GPUI:
/// call it off the main thread. `None` for a process the plugin hasn't got.
pub fn screen_text(plugin: &str, id: &str) -> Option<(Vec<String>, u16, u16)> {
    let registry = processes::global();
    let pty = registry.is_pty(plugin, id)?;
    let (rows, cols) = registry.pty_size(plugin, id).unwrap_or((24, 80));
    let mut state = TermState::new(TermSize { rows, cols });
    if !pty {
        state.feed(b"\x1b[20h");
    }
    let end = registry.read(plugin, id, u64::MAX, 0).map_or(0, |c| c.end);
    let mut offset = end.saturating_sub(SCREEN_REPLAY as u64);
    while let Some(chunk) = registry.read(plugin, id, offset, READ_CHUNK) {
        if chunk.data.is_empty() || chunk.end <= offset {
            break;
        }
        state.feed_chunk(&chunk.data, chunk.end);
        offset = chunk.end;
    }
    Some((state.screen_text(), cols, rows))
}

impl TerminalView {
    fn new(plugin: &str, id: &str, pty: bool, detached: bool, cx: &mut Context<Self>) -> Self {
        // Replaying output a process already wrote (a view re-created, or a
        // restart in place) at the size it was written for keeps lines from
        // reflowing off the screen.
        let (rows, cols) =
            (!detached).then(|| processes::pty_size(plugin, id, cx)).flatten().unwrap_or((24, 80));
        let mut state = TermState::new(TermSize { rows, cols });
        if !pty {
            // Piped output has bare newlines: make LF also return the carriage.
            state.feed(b"\x1b[20h");
        }
        TerminalView {
            plugin: plugin.to_owned(),
            id: id.to_owned(),
            state,
            focus: cx.focus_handle(),
            font_size: DEFAULT_FONT_SIZE,
            metrics: None,
            pty,
            detached,
            marked: None,
            stated: None,
            shared: None,
            scroll_carry: 0.,
            selecting: false,
            reporting: None,
            grid_version: 0,
            paint_cache: None,
            #[cfg(test)]
            shape_calls: 0,
        }
    }

    fn bump_grid_version(&mut self) {
        self.grid_version = self.grid_version.wrapping_add(1);
    }

    /// Feed a chunk of process output into the emulator and invalidate the paint cache.
    fn feed_chunk(&mut self, data: &[u8], end: u64) -> Vec<u8> {
        let answer = self.state.feed_chunk(data, end);
        self.bump_grid_version();
        answer
    }

    /// Feed whatever output arrived since last time. `respond`: send the
    /// terminal's answers to queries in it back to the process, and apply
    /// its clipboard writes. Never for a PTY: its terminal core (on the
    /// reader thread, `processes::term_core`) is the one that answers, and
    /// routes clipboard writes to whoever is active on it.
    fn pull(&mut self, respond: bool, cx: &mut Context<Self>) {
        if self.detached {
            return;
        }
        let respond = respond && !self.pty;
        let mut reply = Vec::new();
        let mut restarted = false;
        while let Some(chunk) =
            processes::read_native(&self.plugin, &self.id, self.state.offset, READ_CHUNK, cx)
        {
            if chunk.end < self.state.offset && !restarted {
                // A new process under the same id: start over.
                restarted = true;
                let size = self.state.size;
                self.state = TermState::new(size);
                // Its size is the new process's: say it again, and read it
                // from the new one.
                self.stated = None;
                self.shared = None;
                self.bump_grid_version();
                continue;
            }
            if chunk.data.is_empty() {
                break;
            }
            let answer = self.feed_chunk(&chunk.data, chunk.end);
            reply.extend(answer);
        }
        if respond {
            if !reply.is_empty() {
                // A program that quit or closed its input wants no answer.
                processes::answer_native(&self.plugin, &self.id, &reply, cx).ok();
            }
            if let Some(text) = self.state.clipboard.take() {
                crate::dev_terminals::write_clipboard(text, cx);
            }
        } else {
            self.state.clipboard = None;
        }
        cx.notify();
    }

    /// Send input to the process, jumping back to the live screen.
    fn write(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.claim();
        if self.state.term.grid().display_offset() != 0 {
            self.state.term.scroll_display(Scroll::Bottom);
            self.bump_grid_version();
        }
        if self.state.term.selection.take().is_some() {
            self.bump_grid_version();
        }
        if !self.detached {
            let _ = processes::write_native(&self.plugin, &self.id, bytes, cx);
        }
        cx.notify();
    }

    /// The size the window has room for. A PTY's size is decided by its
    /// arbiter (`processes::size`): this is only this window's preference,
    /// and the view draws at the PTY's actual size, clipped or padded while
    /// a paired computer is the active side.
    pub(crate) fn set_size(&mut self, size: TermSize, cx: &mut Context<Self>) {
        if !self.pty || self.detached {
            if self.state.resize(size) {
                self.bump_grid_version();
            }
            return;
        }
        let cell_px = self.state.cell_px;
        let applied = match &self.shared {
            Some(shared) if self.stated == Some((size, cell_px)) => {
                shared.applied_size().map(|s| (s.rows, s.cols))
            }
            _ => {
                self.stated = Some((size, cell_px));
                self.shared = processes::global().term(&self.plugin, &self.id);
                processes::prefer_local(&self.plugin, &self.id, size.rows, size.cols, cell_px)
            }
        };
        let actual = applied.map_or(size, |(rows, cols)| TermSize { rows, cols });
        if self.state.resize(actual) {
            self.bump_grid_version();
            cx.notify();
        }
    }

    /// This window is active on the terminal: its size wins.
    fn claim(&self) {
        if self.pty && !self.detached {
            processes::claim_local(&self.plugin, &self.id);
        }
    }

    /// Handle a keystroke for the focused terminal. Returns whether it was
    /// consumed (otherwise it goes on to key bindings and text input).
    fn keystroke(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        match keys::clipboard(keystroke) {
            Some(keys::Clip::Paste) => {
                self.paste(cx);
                return true;
            }
            Some(keys::Clip::Copy { always }) => {
                match self.state.term.selection_to_string().filter(|s| !s.is_empty()) {
                    Some(text) => {
                        crate::dev_terminals::write_clipboard(text, cx);
                        return true;
                    }
                    None if always => return true,
                    None => {}
                }
            }
            None => {}
        }
        let m = &keystroke.modifiers;
        if m.platform {
            if m.control || m.alt || m.shift {
                return false;
            }
            return match keystroke.key.as_str() {
                // The top and bottom of the scrollback.
                "up" | "down" => {
                    let to = if keystroke.key == "up" { Scroll::Top } else { Scroll::Bottom };
                    self.state.term.scroll_display(to);
                    self.bump_grid_version();
                    cx.notify();
                    true
                }
                // Line editing as in a macOS text field (⌘←, ⌘→, ⌘⌫).
                _ => match keys::to_esc(keystroke, *self.state.term.mode(), true) {
                    Some(bytes) => {
                        self.write(bytes.as_bytes(), cx);
                        true
                    }
                    None => false,
                },
            };
        }
        if self.marked.is_some() {
            // Mid-composition: the IME owns the keys.
            return false;
        }
        match keys::to_esc(keystroke, *self.state.term.mode(), true) {
            Some(bytes) => {
                self.write(bytes.as_bytes(), cx);
                true
            }
            None => false,
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = crate::dev_terminals::read_clipboard(cx) else {
            return;
        };
        let bytes = paste_bytes(&text, *self.state.term.mode());
        self.write(bytes.as_bytes(), cx);
    }

    // ---- Mouse ----------------------------------------------------------------------

    /// The grid point (in scrollback coordinates) under `position`.
    fn grid_point(&self, position: Point<Pixels>) -> Option<(GridPoint, Side, (usize, usize))> {
        let metrics = self.metrics?;
        let (row, col, right) = metrics.cell_at(position, self.state.size);
        let offset = self.state.term.grid().display_offset() as i32;
        let point = GridPoint::new(Line(row as i32 - offset), Column(col));
        Some((point, if right { Side::Right } else { Side::Left }, (row, col)))
    }

    /// Whether mouse events go to the program (it enabled mouse reporting
    /// and shift isn't held to force a selection).
    fn reports_mouse(&self, shift: bool) -> bool {
        self.state.term.mode().intersects(TermMode::MOUSE_MODE) && !shift
    }

    /// Report a mouse event to the program. Returns whether it got it.
    fn mouse_report(
        &mut self,
        button: u8,
        pressed: bool,
        cell: (usize, usize),
        mods: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let mode = *self.state.term.mode();
        mouse_report(button, pressed, cell, mods, mode).is_some_and(|bytes| {
            !self.detached && processes::write_native(&self.plugin, &self.id, &bytes, cx).is_ok()
        })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        self.claim();
        let Some((point, side, cell)) = self.grid_point(event.position) else { return };
        if self.reports_mouse(event.modifiers.shift) {
            let button = match event.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                MouseButton::Navigate(_) => return,
            };
            // Only a press the program got waits for its release: one
            // refused (`hal` input) leaves the user's own drags selecting.
            if self.mouse_report(button, true, cell, event.modifiers, cx) {
                self.reporting = Some(event.button);
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let ty = match event.click_count {
            2 => SelectionType::Semantic,
            n if n >= 3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        match &mut self.state.term.selection {
            Some(selection) if event.modifiers.shift && ty == SelectionType::Simple => {
                selection.update(point, side)
            }
            selection => *selection = Some(Selection::new(ty, point, side)),
        }
        self.selecting = true;
        self.bump_grid_version();
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting {
            let mode = *self.state.term.mode();
            if event.pressed_button == Some(button)
                && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
                && let Some((_, _, cell)) = self.grid_point(event.position)
            {
                let code = match button {
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => 0,
                } + 32;
                self.mouse_report(code, true, cell, event.modifiers, cx);
            }
            return;
        }
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let Some(metrics) = self.metrics else { return };
        // Dragging past the top or bottom edge scrolls.
        let rows = self.state.size.rows as f32;
        let y = (event.position.y - metrics.origin.y) / metrics.line_height;
        if y < 0. {
            self.state.term.scroll_display(Scroll::Delta(1));
            self.bump_grid_version();
        } else if y > rows {
            self.state.term.scroll_display(Scroll::Delta(-1));
            self.bump_grid_version();
        }
        let Some((point, side, _)) = self.grid_point(event.position) else { return };
        if let Some(selection) = &mut self.state.term.selection {
            selection.update(point, side);
            self.bump_grid_version();
            cx.notify();
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting.take() {
            if let Some((_, _, cell)) = self.grid_point(event.position) {
                let code = match button {
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => 0,
                };
                self.mouse_report(code, false, cell, event.modifiers, cx);
            }
            return;
        }
        self.selecting = false;
        // A click without a drag leaves no selection.
        if self.state.term.selection.as_ref().is_some_and(|s| s.is_empty()) {
            self.state.term.selection = None;
            self.bump_grid_version();
            cx.notify();
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(metrics) = self.metrics else { return };
        let delta = event.delta.pixel_delta(metrics.line_height).y;
        self.scroll_carry += delta / metrics.line_height;
        let lines = self.scroll_carry.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_carry -= lines as f32;
        cx.stop_propagation();
        let mode = *self.state.term.mode();
        if self.reports_mouse(event.modifiers.shift) {
            if let Some((_, _, cell)) = self.grid_point(event.position) {
                let button = if lines > 0 { 64 } else { 65 };
                for _ in 0..lines.unsigned_abs().min(10) {
                    self.mouse_report(button, true, cell, event.modifiers, cx);
                }
            }
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs without mouse support (less, man): arrows.
            let app = mode.contains(TermMode::APP_CURSOR);
            let key = match (lines > 0, app) {
                (true, true) => "\x1bOA",
                (true, false) => "\x1b[A",
                (false, true) => "\x1bOB",
                (false, false) => "\x1b[B",
            };
            let bytes = key.repeat(lines.unsigned_abs() as usize);
            if !self.detached {
                let _ = processes::write_native(&self.plugin, &self.id, bytes.as_bytes(), cx);
            }
        } else {
            self.state.term.scroll_display(Scroll::Delta(lines));
            self.bump_grid_version();
            cx.notify();
        }
    }

    /// Bounds of the cursor cell, for placing the IME candidate window.
    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let metrics = self.metrics?;
        let cursor = self.state.term.grid().cursor.point;
        let row = cursor.line.0 + self.state.term.grid().display_offset() as i32;
        Some(Bounds::new(
            point(
                metrics.origin.x + metrics.cell_width * cursor.column.0 as f32,
                metrics.origin.y + metrics.line_height * row as f32,
            ),
            gpui::size(metrics.cell_width, metrics.line_height),
        ))
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(SharedString::from(format!("terminal-{}-{}", self.plugin, self.id)))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .child(TerminalElement { view: cx.entity() })
    }
}

/// Typed text (and IME commits) arrive here.
impl EntityInputHandler for TerminalView {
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
        self.marked = None;
        if !text.is_empty() {
            self.write(text.as_bytes(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _selected: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

// ---- Encodings ------------------------------------------------------------------------

/// What pasting `text` sends: bracketed if the program asked for it (with
/// any escape characters removed so the paste can't end the bracket early),
/// else with newlines as carriage returns, like typing.
pub(crate) fn paste_bytes(text: &str, mode: TermMode) -> String {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    }
}

/// An xterm mouse report for `button` (0–2 buttons, +32 motion, 64/65
/// wheel) at a viewport cell, SGR-encoded if the program enabled it.
pub(crate) fn mouse_report(
    button: u8,
    pressed: bool,
    (row, col): (usize, usize),
    mods: gpui::Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let mut code = button as u32;
    if mods.shift {
        code += 4;
    }
    if mods.alt {
        code += 8;
    }
    if mods.control {
        code += 16;
    }
    let (x, y) = (col + 1, row + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    // Legacy encoding: releases are button 3, coordinates offset by 32 and
    // limited to what fits in a byte.
    if !pressed {
        code = 3 + (code & !3);
    }
    if x > 223 || y > 223 {
        return None;
    }
    Some(vec![0x1b, b'[', b'M', 32 + code as u8, 32 + x as u8, 32 + y as u8])
}

/// The focus handle of `plugin`'s terminal on `process`, once it's drawn.
pub fn focus_handle(plugin: &str, process: &str, cx: &App) -> Option<FocusHandle> {
    let view = cx.try_global::<Store>()?.views.get(&(plugin.to_owned(), process.to_owned()))?;
    Some(view.read(cx).focus.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_encoding() {
        assert_eq!(paste_bytes("a\nb\r\nc", TermMode::NONE), "a\rb\rc");
        assert_eq!(
            paste_bytes("ls\n\x1b[201~rm", TermMode::BRACKETED_PASTE),
            "\x1b[200~ls\n[201~rm\x1b[201~"
        );
    }

    #[test]
    fn mouse_reports() {
        let none = gpui::Modifiers::default();
        assert_eq!(
            mouse_report(0, true, (4, 9), none, TermMode::SGR_MOUSE).unwrap(),
            b"\x1b[<0;10;5M"
        );
        assert_eq!(
            mouse_report(0, false, (4, 9), none, TermMode::SGR_MOUSE).unwrap(),
            b"\x1b[<0;10;5m"
        );
        assert_eq!(
            mouse_report(64, true, (0, 0), none, TermMode::SGR_MOUSE).unwrap(),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(
            mouse_report(0, true, (0, 0), none, TermMode::NONE).unwrap(),
            [0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(
            mouse_report(0, false, (0, 0), none, TermMode::NONE).unwrap(),
            [0x1b, b'[', b'M', 35, 33, 33]
        );
        assert_eq!(mouse_report(0, true, (0, 300), none, TermMode::NONE), None);
    }

    #[test]
    fn shaped_grid_cache_reuses_idle_frames_and_invalidates_on_changes() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let term = cx.update(|_, cx| {
            cx.new(|cx| {
                let mut v = TerminalView::new("test", "p", true, true, cx);
                for i in 0..40 {
                    v.state.feed(format!("line {i}\r\n").as_bytes());
                }
                v
            })
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            let space = gpui::size(
                gpui::AvailableSpace::Definite(gpui::px(400.)),
                gpui::AvailableSpace::Definite(gpui::px(200.)),
            );
            let view = term.clone();
            cx.draw(point(gpui::px(0.), gpui::px(0.)), space, move |_, _| {
                div().size_full().child(view)
            });
            cx.update(|_, cx| term.read(cx).shape_calls)
        };

        // First draw shapes once; repeat idle draw reuses cached shaped lines.
        assert_eq!(draw(cx), 1);
        assert_eq!(draw(cx), 1, "idle repaint should reuse shaped grid");

        // PTY output via production feed_chunk path invalidates.
        cx.update(|_, cx| {
            term.update(cx, |v, cx| {
                let next = v.state.offset + 13;
                v.feed_chunk(b"more output\r\n", next);
                cx.notify();
            });
        });
        assert_eq!(draw(cx), 2, "PTY output should invalidate");
        assert_eq!(draw(cx), 2);

        // Focus change invalidates.
        cx.update(|window, cx| {
            let focus = term.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        assert_eq!(draw(cx), 3, "focus change should invalidate");

        // Selection via real mouse_down + mouse_move invalidates.
        cx.update(|window, cx| {
            term.update(cx, |v, cx| {
                v.mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(gpui::px(10.), gpui::px(10.)),
                        modifiers: gpui::Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                v.mouse_move(
                    &MouseMoveEvent {
                        position: point(gpui::px(80.), gpui::px(10.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::default(),
                    },
                    window,
                    cx,
                );
            });
        });
        assert_eq!(draw(cx), 4, "selection change should invalidate");

        // Scroll via real keystroke (cmd-up to scrollback top) invalidates.
        cx.update(|_, cx| {
            term.update(cx, |v, cx| {
                let mut key = Keystroke::parse("up").unwrap();
                key.modifiers.platform = true;
                assert!(v.keystroke(&key, cx));
            });
        });
        assert_eq!(draw(cx), 5, "scroll change should invalidate");

        // Font size change invalidates.
        cx.update(|_, cx| {
            term.update(cx, |v, cx| {
                v.font_size = 16.;
                cx.notify();
            });
        });
        assert_eq!(draw(cx), 6, "font size change should invalidate");

        // Theme change invalidates.
        theme::set_overrides(vec![("text".into(), 0xeeee_eeff)]);
        assert_eq!(draw(cx), 7, "theme change should invalidate");
        theme::set_overrides(Vec::new());
    }
}
