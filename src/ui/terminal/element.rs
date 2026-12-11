//! Painting a terminal grid with GPUI, after Zed's `terminal_element.rs`:
//! one shaped text run per row segment of same-styled cells (forced to the
//! cell width), merged background rectangles, selection, and the cursor.

use std::rc::Rc;

use alacritty_terminal::{
    Term,
    index::Point as GridPoint,
    term::cell::{Cell, Flags},
    vte::ansi::CursorShape,
};
use gpui::{
    App, Bounds, ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Font,
    FontFeatures, FontStyle, FontWeight, GlobalElementId, Hsla, LayoutId, Pixels, Point,
    ShapedLine, SharedString, Size, StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle,
    Window, fill, outline, point, prelude::*, px, relative, size,
};

use super::{
    TerminalView, colors,
    state::{Listener, TermSize},
};
use crate::ui::fonts;

/// Line height as a multiple of the font size.
const LINE_HEIGHT: f32 = 1.3;

/// Where the grid was last painted, for mapping mouse positions to cells.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub origin: Point<Pixels>,
    pub cell_width: Pixels,
    pub line_height: Pixels,
}

impl Metrics {
    /// The viewport cell under `position` (clamped to the grid), and whether
    /// it's in the right half of the cell.
    pub fn cell_at(&self, position: Point<Pixels>, size: TermSize) -> (usize, usize, bool) {
        let local = position - self.origin;
        let x = (local.x / self.cell_width).max(0.);
        let y = (local.y / self.line_height).max(0.);
        let col = (x as usize).min(size.cols.saturating_sub(1) as usize);
        let row = (y as usize).min(size.rows.saturating_sub(1) as usize);
        (row, col, x.fract() > 0.5)
    }
}

pub fn font() -> Font {
    Font {
        family: fonts::mono(),
        features: FontFeatures::disable_ligatures(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// Cell width and line height for the mono font at `font_size`.
pub fn cell_size(font_size: Pixels, window: &Window) -> (Pixels, Pixels) {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&font());
    let width =
        text_system.advance(font_id, font_size, 'm').map(|s| s.width).unwrap_or(font_size * 0.6);
    // Off the Mac, columns on whole device pixels: at 1x a 7.5 px cell puts
    // the cursor over the glyph before it on odd columns. (On the Mac's
    // Retina screens it's sharp as it is, and snapping would move columns.)
    let width = if cfg!(target_os = "macos") {
        width
    } else {
        let scale = window.scale_factor();
        px((f32::from(width) * scale).round() / scale)
    };
    // Whole pixels, so rows don't drift.
    (width, (font_size * LINE_HEIGHT).round())
}

/// A run of same-styled cells on one row.
#[derive(Debug)]
struct Run {
    row: usize,
    col: usize,
    cells: usize,
    text: String,
    style: TextRun,
}

#[derive(Debug)]
struct Rect {
    row: usize,
    col: usize,
    cells: usize,
    color: Hsla,
}

#[derive(Debug)]
enum CursorPaint {
    /// Filled block; the glyph under it is drawn in the background color.
    Block,
    Hollow,
    Beam,
    Underline,
}

#[derive(Debug)]
struct Cursor {
    row: usize,
    col: usize,
    cells: usize,
    shape: CursorPaint,
}

#[derive(Debug)]
pub struct GridLayout {
    backgrounds: Vec<Rect>,
    selections: Vec<Rect>,
    runs: Vec<Run>,
    cursor: Option<Cursor>,
}

fn push_rect(rects: &mut Vec<Rect>, row: usize, col: usize, cells: usize, color: Hsla) {
    if let Some(last) = rects.last_mut()
        && last.row == row
        && last.col + last.cells == col
        && last.color == color
    {
        last.cells += cells;
        return;
    }
    rects.push(Rect { row, col, cells, color });
}

fn same_style(a: &TextRun, b: &TextRun) -> bool {
    a.font == b.font
        && a.color == b.color
        && a.underline == b.underline
        && a.strikethrough == b.strikethrough
}

fn cell_style(flags: Flags, fg: Hsla, base: &Font) -> TextRun {
    let mut font = base.clone();
    if flags.contains(Flags::BOLD) {
        font.weight = FontWeight::BOLD;
    }
    if flags.contains(Flags::ITALIC) {
        font.style = FontStyle::Italic;
    }
    let underline = flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
        color: Some(fg),
        thickness: if flags.contains(Flags::DOUBLE_UNDERLINE) { px(2.) } else { px(1.) },
        wavy: flags.contains(Flags::UNDERCURL),
    });
    let strikethrough = flags
        .contains(Flags::STRIKEOUT)
        .then(|| StrikethroughStyle { color: Some(fg), thickness: px(1.) });
    TextRun { len: 0, font, color: fg, background_color: None, underline, strikethrough }
}

/// One visible cell, as a [`GridSource`] gives it: colors resolved (before
/// inverse and dim), alacritty's flags.
pub struct GridCell<'a> {
    pub row: usize,
    pub col: usize,
    pub c: char,
    pub fg: Hsla,
    /// `None`: the default background, left unpainted.
    pub bg: Option<Hsla>,
    pub flags: Flags,
    /// Zero-width characters after `c`.
    pub extra: &'a str,
    pub selected: bool,
}

/// The cursor as a [`GridSource`] gives it, in visible rows.
#[derive(Clone)]
pub struct GridCursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// It's on a wide character.
    pub wide: bool,
}

/// What [`layout_grid`] draws from: a local terminal's emulator, or a
/// paired computer's screen as it sent it.
pub trait GridSource {
    fn cursor(&self) -> Option<GridCursor>;
    /// Each visible cell, row by row, left to right.
    fn cells(&self, f: &mut dyn FnMut(GridCell<'_>));
}

/// A local terminal's emulator.
struct TermSource<'a>(&'a Term<Listener>);

impl GridSource for TermSource<'_> {
    fn cursor(&self) -> Option<GridCursor> {
        let content = self.0.renderable_content();
        let point = content.cursor.point;
        let row = point.line.0 + i32::try_from(content.display_offset).unwrap_or(i32::MAX);
        (content.cursor.shape != CursorShape::Hidden && row >= 0).then(|| GridCursor {
            row: usize::try_from(row).unwrap_or_default(),
            col: point.column.0,
            shape: content.cursor.shape,
            wide: self.0.grid()[point].flags.contains(Flags::WIDE_CHAR),
        })
    }

    fn cells(&self, f: &mut dyn FnMut(GridCell<'_>)) {
        let content = self.0.renderable_content();
        let overrides = content.colors;
        // Once per layout, not per cell.
        let palette = colors::Palette::current();
        let resolve = |color| colors::resolve_with(&palette, color, overrides);
        let offset = i32::try_from(content.display_offset).unwrap_or(i32::MAX);
        let mut extra = String::new();
        for indexed in content.display_iter {
            let GridPoint { line, column } = indexed.point;
            let cell: &Cell = indexed.cell;
            extra.clear();
            if let Some(z) = cell.zerowidth() {
                extra.extend(z.iter());
            }
            f(GridCell {
                row: usize::try_from(line.0 + offset).unwrap_or_default(),
                col: column.0,
                c: if cell.c == '\t' { ' ' } else { cell.c },
                fg: resolve(cell.fg),
                bg: (!colors::is_default_bg(cell.bg)).then(|| resolve(cell.bg)),
                flags: cell.flags,
                extra: &extra,
                selected: content.selection.is_some_and(|s| s.contains(indexed.point)),
            });
        }
    }
}

/// Lay out a local terminal's visible screen.
pub fn layout_grid(term: &Term<Listener>, focused: bool) -> GridLayout {
    layout_source(&TermSource(term), focused)
}

/// Lay out what `source` shows.
pub fn layout_source(source: &dyn GridSource, focused: bool) -> GridLayout {
    let base_font = font();
    let cursor = source.cursor().map(|c| {
        let shape = match c.shape {
            _ if !focused => CursorPaint::Hollow,
            CursorShape::Block => CursorPaint::Block,
            CursorShape::Underline => CursorPaint::Underline,
            CursorShape::Beam => CursorPaint::Beam,
            _ => CursorPaint::Hollow,
        };
        Cursor { row: c.row, col: c.col, cells: if c.wide { 2 } else { 1 }, shape }
    });
    let block_at =
        cursor.as_ref().filter(|c| matches!(c.shape, CursorPaint::Block)).map(|c| (c.row, c.col));

    let mut layout =
        GridLayout { backgrounds: Vec::new(), selections: Vec::new(), runs: Vec::new(), cursor };
    let mut current: Option<Run> = None;
    let flush = |current: &mut Option<Run>, runs: &mut Vec<Run>| {
        if let Some(run) = current.take() {
            runs.push(run);
        }
    };

    source.cells(&mut |cell| {
        let (row, col) = (cell.row, cell.col);
        if current.as_ref().is_some_and(|r| r.row != row) {
            flush(&mut current, &mut layout.runs);
        }

        let mut fg = cell.fg;
        let mut bg = cell.bg;
        if cell.flags.contains(Flags::INVERSE) {
            let old_fg = fg;
            fg = bg.unwrap_or_else(colors::background);
            bg = Some(old_fg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = fg.opacity(0.66);
        }
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };

        if let Some(bg) = bg
            && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
        {
            push_rect(&mut layout.backgrounds, row, col, width, bg);
        }
        if cell.selected {
            push_rect(&mut layout.selections, row, col, 1, colors::selection());
        }
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            return;
        }

        let blank = cell.c == ' '
            && cell.extra.is_empty()
            && !cell.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        if cell.flags.contains(Flags::HIDDEN) || (blank && current.is_none()) {
            flush(&mut current, &mut layout.runs);
            return;
        }
        if block_at == Some((row, col)) {
            fg = colors::background();
        }
        let style = cell_style(cell.flags, fg, &base_font);

        let continues = current
            .as_ref()
            .is_some_and(|r| r.col + r.cells == col && same_style(&r.style, &style) && width == 1);
        if !continues {
            if blank {
                flush(&mut current, &mut layout.runs);
                return;
            }
            flush(&mut current, &mut layout.runs);
            current = Some(Run { row, col, cells: 0, text: String::new(), style });
        }
        let Some(run) = current.as_mut() else { return };
        run.text.push(cell.c);
        run.text.push_str(cell.extra);
        run.cells += 1;
        // A wide glyph spans two cells, but a forced-width line advances one
        // cell per glyph: end the run after it.
        if width == 2 {
            flush(&mut current, &mut layout.runs);
        }
    });
    flush(&mut current, &mut layout.runs);

    // Trailing blanks that joined a run add nothing.
    for run in &mut layout.runs {
        let trimmed = run.text.trim_end_matches(' ').len();
        let dropped = run.text.len() - trimmed;
        if dropped > 0 && run.style.underline.is_none() && run.style.strikethrough.is_none() {
            run.text.truncate(trimmed);
            run.cells -= dropped;
        }
        run.style.len = run.text.len();
    }
    layout.runs.retain(|r| !r.text.is_empty());
    layout
}

// ---- The element ----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaintCacheKey {
    grid_version: u64,
    display_offset: usize,
    focused: bool,
    font_size_bits: u32,
    cell_width_bits: u32,
    scale_factor_bits: u32,
    theme_gen: u64,
    fonts_gen: u64,
}

pub(crate) struct ShapedGrid {
    layout: GridLayout,
    shaped: Vec<ShapedLine>,
}

fn shape_grid(
    layout: GridLayout,
    font_size: Pixels,
    cell_width: Pixels,
    window: &mut Window,
) -> ShapedGrid {
    let shaped = layout
        .runs
        .iter()
        .map(|run| {
            window.text_system().shape_line(
                SharedString::from(run.text.clone()),
                font_size,
                std::slice::from_ref(&run.style),
                Some(cell_width),
            )
        })
        .collect();
    ShapedGrid { layout, shaped }
}

/// What a [`TerminalElement`] draws: a local terminal's view, or a paired
/// computer's terminal as this pane shows it.
pub trait Surface: EntityInputHandler + 'static {
    fn font_size(&self) -> f32;
    fn focus_handle_of(&self) -> &FocusHandle;
    /// Where it's painted, its cells' size in pixels, and how many fit.
    fn place(
        &mut self,
        metrics: Metrics,
        cell_px: (u16, u16),
        fits: TermSize,
        focused: bool,
        cx: &mut gpui::Context<Self>,
    );
    fn layout(&self, focused: bool) -> GridLayout;
    /// IME composition in progress.
    fn marked(&self) -> Option<String>;
    /// Cached shaped grid, if this surface caches it.
    fn shaped_grid(
        &mut self,
        _focused: bool,
        _font_size: Pixels,
        _cell_width: Pixels,
        _window: &mut Window,
    ) -> Option<Rc<ShapedGrid>> {
        None
    }
}

impl Surface for TerminalView {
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
        _focused: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        self.metrics = Some(metrics);
        self.state.cell_px = cell_px;
        self.set_size(fits, cx);
    }

    fn layout(&self, focused: bool) -> GridLayout {
        layout_grid(&self.state.term, focused)
    }

    fn marked(&self) -> Option<String> {
        self.marked.clone()
    }

    fn shaped_grid(
        &mut self,
        focused: bool,
        font_size: Pixels,
        cell_width: Pixels,
        window: &mut Window,
    ) -> Option<Rc<ShapedGrid>> {
        let key = PaintCacheKey {
            grid_version: self.grid_version,
            display_offset: self.state.term.grid().display_offset(),
            focused,
            font_size_bits: f32::from(font_size).to_bits(),
            cell_width_bits: f32::from(cell_width).to_bits(),
            scale_factor_bits: window.scale_factor().to_bits(),
            theme_gen: crate::ui::theme::generation(),
            fonts_gen: fonts::generation(),
        };
        if let Some((cached_key, grid)) = &self.paint_cache
            && *cached_key == key
        {
            return Some(grid.clone());
        }
        #[cfg(test)]
        {
            self.shape_calls += 1;
        }
        let grid = Rc::new(shape_grid(self.layout(focused), font_size, cell_width, window));
        self.paint_cache = Some((key, grid.clone()));
        Some(grid)
    }
}

pub struct TerminalElement<V: Surface = TerminalView> {
    pub view: Entity<V>,
}

pub struct Prepainted {
    metrics: Metrics,
    font_size: Pixels,
    grid: Rc<ShapedGrid>,
    marked: Option<String>,
}

impl<V: Surface> Element for TerminalElement<V> {
    type RequestLayoutState = ();
    type PrepaintState = Prepainted;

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
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepainted {
        let font_size = px(self.view.read(cx).font_size());
        let (cell_width, line_height) = cell_size(font_size, window);
        let cols = (bounds.size.width / cell_width).floor().clamp(2., u16::MAX as f32) as u16;
        let rows = (bounds.size.height / line_height).floor().clamp(1., u16::MAX as f32) as u16;
        // Snap to device pixels so glyphs don't shimmer between frames.
        let scale = window.scale_factor();
        let snap = |v: Pixels| px((f32::from(v) * scale).floor() / scale);
        let metrics = Metrics {
            origin: point(snap(bounds.origin.x), snap(bounds.origin.y)),
            cell_width,
            line_height,
        };
        let focused = self.view.read(cx).focus_handle_of().is_focused(window);
        let px = |v: f32| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to 0..=u16::MAX"
            )]
            let px = v.round().clamp(0., f32::from(u16::MAX)) as u16;
            px
        };
        let cell_px = (px(f32::from(cell_width)), px(f32::from(line_height)));
        let (cached, marked) = self.view.update(cx, |view, cx| {
            view.place(metrics, cell_px, TermSize { rows, cols }, focused, cx);
            let cached = view.shaped_grid(focused, font_size, cell_width, window);
            let marked = view.marked().filter(|m| !m.is_empty());
            (cached, marked)
        });
        let grid = cached.unwrap_or_else(|| {
            let layout = self.view.read(cx).layout(focused);
            Rc::new(shape_grid(layout, font_size, cell_width, window))
        });
        Prepainted { metrics, font_size, grid, marked }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.view.read(cx).focus_handle_of().clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);

        let Metrics { origin, cell_width, line_height } = state.metrics;
        let cell_bounds = |row: usize, col: usize, cells: usize| {
            Bounds::new(
                point(
                    (origin.x + cell_width * col as f32).floor(),
                    origin.y + line_height * row as f32,
                ),
                size((cell_width * cells as f32).ceil(), line_height),
            )
        };

        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            let layout = &state.grid.layout;
            window.paint_quad(fill(bounds, colors::background()));
            for rect in &layout.backgrounds {
                window.paint_quad(fill(cell_bounds(rect.row, rect.col, rect.cells), rect.color));
            }
            for rect in &layout.selections {
                window.paint_quad(fill(cell_bounds(rect.row, rect.col, rect.cells), rect.color));
            }
            if let Some(cursor) = &layout.cursor
                && matches!(cursor.shape, CursorPaint::Block)
                && state.marked.is_none()
            {
                window.paint_quad(fill(
                    cell_bounds(cursor.row, cursor.col, cursor.cells),
                    colors::cursor(),
                ));
            }

            for (run, line) in layout.runs.iter().zip(&state.grid.shaped) {
                let at = point(
                    origin.x + cell_width * run.col as f32,
                    origin.y + line_height * run.row as f32,
                );
                let _ = line.paint(at, line_height, TextAlign::Left, None, window, cx);
            }

            if let Some(cursor) = &layout.cursor {
                let b = cell_bounds(cursor.row, cursor.col, cursor.cells);
                match cursor.shape {
                    CursorPaint::Block => {}
                    CursorPaint::Hollow => {
                        window.paint_quad(outline(b, colors::cursor(), gpui::BorderStyle::Solid))
                    }
                    CursorPaint::Beam => window.paint_quad(fill(
                        Bounds::new(b.origin, size(px(2.), b.size.height)),
                        colors::cursor(),
                    )),
                    CursorPaint::Underline => window.paint_quad(fill(
                        Bounds::new(
                            point(b.origin.x, b.bottom() - px(2.)),
                            size(b.size.width, px(2.)),
                        ),
                        colors::cursor(),
                    )),
                }
                // IME composition, drawn over the cursor.
                if let Some(marked) = &state.marked {
                    let style = TextRun {
                        len: marked.len(),
                        font: font(),
                        color: colors::foreground(),
                        background_color: Some(colors::background()),
                        underline: Some(UnderlineStyle {
                            color: Some(colors::foreground()),
                            thickness: px(1.),
                            wavy: false,
                        }),
                        strikethrough: None,
                    };
                    let line = window.text_system().shape_line(
                        SharedString::from(marked.clone()),
                        state.font_size,
                        &[style],
                        None,
                    );
                    window.paint_quad(fill(
                        Bounds::new(b.origin, Size { width: line.width, height: line_height }),
                        colors::background(),
                    ));
                    let _ = line.paint(b.origin, line_height, TextAlign::Left, None, window, cx);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::terminal::state::TermState;

    fn grid(bytes: &[u8]) -> GridLayout {
        let mut state = TermState::new(TermSize { rows: 3, cols: 20 });
        state.feed(bytes);
        layout_grid(&state.term, true)
    }

    #[test]
    fn runs_batch_same_style_cells() {
        let layout = grid(b"ab cd\x1b[31mef\x1b[0m  g");
        let texts: Vec<(&str, usize, usize)> =
            layout.runs.iter().map(|r| (r.text.as_str(), r.col, r.cells)).collect();
        assert_eq!(texts, [("ab cd", 0, 5), ("ef", 5, 2), ("g", 9, 1)]);
        assert_eq!(layout.runs[1].style.color, colors::indexed(1));
    }

    #[test]
    fn wide_chars_get_their_own_run() {
        let layout = grid("a漢b".as_bytes());
        let texts: Vec<(&str, usize)> =
            layout.runs.iter().map(|r| (r.text.as_str(), r.col)).collect();
        assert_eq!(texts, [("a", 0), ("漢", 1), ("b", 3)]);
    }

    #[test]
    fn backgrounds_merge_and_inverse_swaps() {
        let layout = grid(b"\x1b[44mabc\x1b[0m \x1b[7mx");
        assert_eq!(layout.backgrounds.len(), 2);
        assert_eq!((layout.backgrounds[0].col, layout.backgrounds[0].cells), (0, 3));
        assert_eq!(layout.backgrounds[0].color, colors::indexed(4));
        // Inverse: the default foreground becomes the background.
        assert_eq!(layout.backgrounds[1].color, colors::foreground());
        assert_eq!(layout.runs.last().unwrap().style.color, colors::background());
    }

    #[test]
    fn block_cursor_inverts_its_glyph() {
        let layout = grid(b"abc\x1b[1G");
        let cursor = layout.cursor.as_ref().unwrap();
        assert_eq!((cursor.row, cursor.col), (0, 0));
        assert!(matches!(cursor.shape, CursorPaint::Block));
        assert_eq!(layout.runs[0].text, "a");
        assert_eq!(layout.runs[0].style.color, colors::background());
        assert_eq!(layout.runs[1].text, "bc");
    }
}
