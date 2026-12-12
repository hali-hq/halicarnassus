//! GFM tables, drawn natively: columns as wide as their cells (long text
//! wraps), numbers right-aligned in tabular figures, a header that stays in
//! view while a tall table scrolls past, wide tables scrolling sideways,
//! sorting by a click on a header, and copying as TSV, CSV or markdown.
//!
//! The sort is the view's (`SelectionState::tables`), not the text's: the
//! transcript keeps what the model wrote.

use std::{cell::RefCell, cmp::Ordering, collections::hash_map, rc::Rc, sync::LazyLock};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Div, ElementId, Font, FontFeatureTag,
    FontFeatures, FontWeight, GlobalElementId, InspectorElementId, LayoutId, MouseButton, Pixels,
    Position, Style, Transformation, Window, div, point, prelude::*, px, radians,
};
use pulldown_cmark::Alignment;

use super::{Ctx, Inline, render_inline_with, text_runs};
use crate::ui::{
    Tooltip, fonts,
    icons::Icon,
    selection::{BlockKey, SelectionState, SharedSelection},
    theme,
};

/// How wide a cell's text grows before it wraps.
const CELL_MAX_TEXT: Pixels = px(336.);

/// A cell's padding on either side of its text.
const CELL_PAD_X: Pixels = px(12.);

/// What a header leaves beside its text for the sort arrow: the arrow and
/// the gap before it.
const ARROW_ROOM: Pixels = px(16.);

/// What the last column leaves on its right for the header's copy button.
const COPY_ROOM: Pixels = px(24.);

/// The size of a table's text: 14 px, scaled to the text size picked.
fn text_size() -> Pixels {
    fonts::scaled(14.)
}

/// The hover group of a table and its copy button.
const GROUP: &str = "md-table";

/// Tabular (fixed-width) figures, so numbers in a column line up digit for digit.
const TNUM: FontFeatureTag = FontFeatureTag::expect_valid(*b"tnum");
static TABULAR: LazyLock<FontFeatures> = LazyLock::new(|| FontFeatures::new([(TNUM, 1)]));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Align {
    Left,
    Center,
    Right,
}

impl Align {
    /// A column's alignment as its delimiter row writes it (`:--`, `:-:`,
    /// `--:`); `None` for a plain `---`.
    pub(super) fn written(alignment: Alignment) -> Option<Align> {
        match alignment {
            Alignment::None => None,
            Alignment::Left => Some(Align::Left),
            Alignment::Center => Some(Align::Center),
            Alignment::Right => Some(Align::Right),
        }
    }
}

/// How a table's rows are sorted: by one column, up or down. Kept by the
/// view drawing the table (`SelectionState::tables`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableSort {
    pub column: usize,
    pub descending: bool,
}

impl TableSort {
    /// The sort after a click on `column`'s header: ascending, then
    /// descending, then back to the order the rows were written in.
    fn after_click(current: Option<TableSort>, column: usize) -> Option<TableSort> {
        match current {
            Some(sort) if sort.column == column && sort.descending => None,
            Some(sort) if sort.column == column => Some(TableSort { column, descending: true }),
            _ => Some(TableSort { column, descending: false }),
        }
    }
}

#[derive(Debug)]
pub(super) struct Table {
    pub(super) header: Vec<Inline>,
    /// Each with as many cells as `header`.
    pub(super) rows: Vec<Vec<Inline>>,
    /// Each column's alignment as written (see `Align::written`).
    written: Vec<Option<Align>>,
    /// Columns whose cells are all numbers (`number`), blanks aside.
    numeric: Vec<bool>,
    /// Each cell's markdown as written, header row first: what "copy as
    /// markdown" puts back together, formatting and links included.
    source: Vec<Vec<String>>,
    /// Its header's text, hashed: a sort the view keeps for the table drawn
    /// under some key applies only to a table with the same header (see
    /// `SelectionState::tables`). Rows aren't in it, so a sort holds while
    /// they stream in.
    fingerprint: u64,
    /// The row order of the last sort it was drawn with: sorting once when
    /// the sort changes, not on every frame.
    sorted: RefCell<Option<(TableSort, Rc<[usize]>)>>,
    /// Each column's widths (`Table::widths`), measured once for the text
    /// size it was measured at.
    widths: RefCell<Option<(Pixels, Rc<[Width]>)>>,
}

/// How wide a column is, padding included.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Width {
    /// With room: its widest cell's text on one line, up to
    /// `CELL_MAX_TEXT`, past which it wraps.
    want: Pixels,
    /// The least it shrinks to when its table doesn't fit: its longest word
    /// (as a browser's table does), and no more than `want`.
    floor: Pixels,
}

impl Table {
    /// Rows (and their sources) are cut or padded to the header's width, as
    /// GFM does.
    pub(super) fn new(
        header: Vec<Inline>,
        mut rows: Vec<Vec<Inline>>,
        mut written: Vec<Option<Align>>,
        mut source: Vec<Vec<String>>,
    ) -> Self {
        let columns = header.len();
        for row in &mut rows {
            row.resize_with(columns, Inline::default);
        }
        written.resize(columns, None);
        source.resize_with(rows.len() + 1, Vec::new);
        for row in &mut source {
            row.resize_with(columns, String::new);
        }
        let numeric = (0..columns)
            .map(|column| {
                let mut any = false;
                let all = rows.iter().all(|row| {
                    let text = row[column].text.trim();
                    blank(text) || {
                        any = true;
                        number(text).is_some()
                    }
                });
                all && any
            })
            .collect();
        let fingerprint = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for cell in &header {
                cell.text.hash(&mut hasher);
            }
            hasher.finish()
        };
        Table {
            header,
            rows,
            written,
            fingerprint,
            numeric,
            source,
            sorted: RefCell::default(),
            widths: RefCell::default(),
        }
    }

    /// How a cell's runs differ from running text: the header's weight,
    /// and tabular figures in a number column.
    fn font(&self, column: usize, header: bool, font: &mut Font) {
        if header {
            font.weight = FontWeight::SEMIBOLD;
        }
        if self.numeric[column] {
            font.features = TABULAR.clone();
        }
    }

    /// Each column's widths (see `Width`), measured once per text size, so
    /// drawing the table lays out plain rows rather than sizing a grid
    /// every frame. A header leaves room for its sort arrow.
    fn widths(&self, window: &Window) -> Rc<[Width]> {
        let size = text_size();
        if let Some((measured_at, widths)) = &*self.widths.borrow()
            && *measured_at == size
        {
            return widths.clone();
        }
        let text_system = window.text_system();
        // A cell's text on one line, and its longest word.
        let measure = |inline: &Inline, column: usize, header: bool| {
            // (Not `is_blank`: an inline icon sits on a space, and has a width.)
            if inline.text.is_empty() {
                return (px(0.), px(0.));
            }
            // Cells are one line; text with a break in it wraps at the most.
            if inline.text.contains('\n') {
                return (CELL_MAX_TEXT, CELL_MAX_TEXT);
            }
            let runs = text_runs(inline, theme::text(), &|f| self.font(column, header, f));
            let line = text_system.shape_line(inline.source(), size, &runs, None);
            // A number keeps its unit beside it ("118 ms").
            if self.numeric[column] && !header {
                return (line.width, line.width);
            }
            (line.width, longest_word(&line, &inline.text))
        };
        // (Rounded up, so text exactly as wide as its column doesn't wrap.)
        let padded = |text: Pixels| text.min(CELL_MAX_TEXT).ceil() + px(1.) + CELL_PAD_X * 2.;
        let widths: Rc<[Width]> = (0..self.columns())
            .map(|column| {
                let (line, word) = measure(&self.header[column], column, true);
                // A centered header balances its arrow with a space as wide.
                let arrows = if self.align(column) == Align::Center { 2. } else { 1. };
                let room = ARROW_ROOM * arrows;
                let (mut widest, mut longest_word) = (line + room, word + room);
                for row in &self.rows {
                    let (line, word) = measure(&row[column], column, false);
                    widest = widest.max(line);
                    longest_word = longest_word.max(word);
                }
                // The last column keeps room for the copy button (see `cell`).
                let copy = if column + 1 == self.columns() { COPY_ROOM } else { px(0.) };
                let want = padded(widest) + copy;
                Width { want, floor: (padded(longest_word) + copy).min(want) }
            })
            .collect();
        *self.widths.borrow_mut() = Some((size, widths.clone()));
        widths
    }

    fn columns(&self) -> usize {
        self.header.len()
    }

    /// Written alignment wins; otherwise numbers go right, text left.
    fn align(&self, column: usize) -> Align {
        self.written[column].unwrap_or(if self.numeric[column] {
            Align::Right
        } else {
            Align::Left
        })
    }

    /// The sort `selection` keeps under `key`, if it was chosen for this
    /// table (by its fingerprint).
    fn sort_in(&self, selection: &SelectionState, key: BlockKey) -> Option<TableSort> {
        let &(fingerprint, sort) = selection.tables.get(&key)?;
        (fingerprint == self.fingerprint).then_some(sort)
    }

    /// The rows' order under `sort`, by index into `rows`; `None` for the
    /// order they were written in.
    fn order(&self, sort: Option<TableSort>) -> Option<Rc<[usize]>> {
        let sort = sort.filter(|sort| sort.column < self.columns())?;
        if let Some((cached, order)) = &*self.sorted.borrow()
            && *cached == sort
        {
            return Some(order.clone());
        }
        let order: Rc<[usize]> = self.sort(sort).into();
        *self.sorted.borrow_mut() = Some((sort, order.clone()));
        Some(order)
    }

    /// Numbers by value, text in natural order ("item 2" before "item 10")
    /// ignoring case. Blank cells go last either way; ties keep their order.
    fn sort(&self, sort: TableSort) -> Vec<usize> {
        let column = sort.column;
        let keys: Vec<Option<Key>> = self
            .rows
            .iter()
            .map(|row| {
                let text = row[column].text.trim();
                if blank(text) {
                    None
                } else if self.numeric[column] {
                    number(text).map(Key::Number)
                } else {
                    Some(Key::Text(text.to_lowercase()))
                }
            })
            .collect();
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&a, &b| match (&keys[a], &keys[b]) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => {
                let ordering = a.compare(b);
                if sort.descending { ordering.reverse() } else { ordering }
            }
        });
        order
    }

    /// The table as `format`, its rows in `order` (as drawn).
    fn copy(&self, order: Option<&[usize]>, format: CopyAs) -> String {
        let rows = (0..self.rows.len()).map(|i| order.map_or(i, |order| order[i]));
        let mut lines: Vec<String> = Vec::with_capacity(self.rows.len() + 2);
        match format {
            CopyAs::Tsv | CopyAs::Csv => {
                let line = |cells: &[Inline]| {
                    let cells = cells.iter().map(|cell| {
                        let text = plain(cell);
                        if format == CopyAs::Csv { csv_field(text) } else { text }
                    });
                    cells.collect::<Vec<_>>().join(if format == CopyAs::Csv { "," } else { "\t" })
                };
                lines.push(line(&self.header));
                lines.extend(rows.map(|row| line(&self.rows[row])));
            }
            CopyAs::Markdown => {
                let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
                lines.push(line(&self.source[0]));
                let delimiters: Vec<String> = self
                    .written
                    .iter()
                    .map(|align| {
                        match align {
                            None => "---",
                            Some(Align::Left) => ":--",
                            Some(Align::Center) => ":-:",
                            Some(Align::Right) => "--:",
                        }
                        .to_owned()
                    })
                    .collect();
                lines.push(line(&delimiters));
                lines.extend(rows.map(|row| line(&self.source[row + 1])));
            }
        }
        lines.join("\n")
    }
}

/// What a column sorts by.
enum Key {
    Number(f64),
    /// Lowercased.
    Text(String),
}

impl Key {
    fn compare(&self, other: &Key) -> Ordering {
        match (self, other) {
            (Key::Number(a), Key::Number(b)) => a.total_cmp(b),
            (Key::Text(a), Key::Text(b)) => natural(a, b),
            // A column is all numbers or sorts as text: these don't meet.
            (Key::Number(_), Key::Text(_)) => Ordering::Less,
            (Key::Text(_), Key::Number(_)) => Ordering::Greater,
        }
    }
}

/// `a` against `b`, with runs of digits compared as numbers.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let digits = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut run = String::new();
                    while let Some(c) = chars.next_if(char::is_ascii_digit) {
                        run.push(c);
                    }
                    run
                };
                let (x, y) = (digits(&mut a), digits(&mut b));
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                let ordering = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                a.next();
                b.next();
            }
        }
    }
}

/// Where `text`'s words are, by byte: what a line doesn't break inside.
/// Runs of anything but whitespace, where the spaces that don't break a line
/// (no-break, narrow no-break, figure) and the one an inline icon sits on
/// (`ICON_SPACE`) count as part of a word.
fn words(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let breaks = |c: char| {
        c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{202f}' | '\u{2007}' | '\u{2003}')
    };
    let mut start = None;
    let ends = text.char_indices().chain(std::iter::once((text.len(), ' ')));
    ends.filter_map(move |(at, c)| match (breaks(c), start) {
        (true, Some(from)) => {
            start = None;
            Some(from..at)
        }
        (false, None) => {
            start = Some(at);
            None
        }
        _ => None,
    })
}

/// How wide `text`'s longest word is (`words`), as `line` (`text`,
/// shaped) draws it. One pass over the glyphs, not one per word.
fn longest_word(line: &gpui::LineLayout, text: &str) -> Pixels {
    // Where each glyph starts, by its byte in `text`, in byte order.
    let mut starts: Vec<(usize, Pixels)> =
        line.runs.iter().flat_map(|run| &run.glyphs).map(|g| (g.index, g.position.x)).collect();
    starts.sort_by_key(|&(index, _)| index);
    // The x of the first glyph at or after `index` (`LineLayout::x_for_index`).
    let x = |index: usize| {
        let at = starts.partition_point(|&(start, _)| start < index);
        starts.get(at).map_or(line.width, |&(_, x)| x)
    };
    words(text).map(|word| x(word.end) - x(word.start)).fold(px(0.), Pixels::max)
}

/// A cell that says nothing: empty, or a dash or "n/a" standing in for a value.
fn blank(text: &str) -> bool {
    matches!(text, "" | "-" | "–" | "—" | "?" | "…" | "..." | "n/a" | "N/A")
}

/// The number a cell shows: digits with an optional sign, currency,
/// grouping commas, decimal point, and a short unit or percent after
/// ("$1,200", "-3.5%", "12 ms", "4.2k", "10 GB/s"). `None` for anything
/// else, versions ("1.2.3") and dates included.
fn number(text: &str) -> Option<f64> {
    let mut rest = text.trim();
    let mut negative = false;
    // Signs and currency, in either order: "-$5", "$-5", "€ 12".
    while let Some(c) = rest.chars().next() {
        match c {
            '-' | '−' => negative = !negative,
            '+' | '~' | '≈' | '$' | '€' | '£' | '¥' | '₹' | '¢' => {}
            _ => break,
        }
        rest = rest[c.len_utf8()..].trim_start();
    }
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | ',' | '_')))
        .unwrap_or(rest.len());
    let (digits, unit) = rest.split_at(end);
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let unit = unit.trim();
    let short_unit = unit.chars().count() <= 4
        && unit
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '%' | '‰' | '°' | '×' | '+' | '/'));
    if !short_unit {
        return None;
    }
    let value: f64 = digits.replace([',', '_'], "").parse().ok()?;
    Some(if negative { -value } else { value })
}

/// A cell's text on one line, as a spreadsheet takes it.
fn plain(cell: &Inline) -> String {
    // (`split_whitespace` drops the spaces inline icons sit on, too.)
    cell.text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` as one CSV field, quoted when it has to be.
fn csv_field(text: String) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyAs {
    Tsv,
    Csv,
    Markdown,
}

// ---- Drawing --------------------------------------------------------------------

pub(super) fn render(table: &Rc<Table>, ctx: &mut Ctx<'_>) -> AnyElement {
    let columns = table.columns();
    if columns == 0 {
        return div().into_any_element();
    }
    // The table's sort is kept under the key its first cell gets.
    let key = ctx.sel.next_key();
    let sort = table.sort_in(&ctx.sel.state.borrow(), key);
    let order = table.order(sort);
    let widths = table.widths(ctx.window);
    // The header comes first, so selection keys run in reading order.
    let header = div()
        .flex()
        .flex_none()
        .bg(theme::surface_raised())
        .border_b_1()
        .border_color(theme::border_strong())
        .children((0..columns).map(|column| {
            let last = column + 1 == columns;
            let copy = last.then(|| copy_button(table, order.as_ref(), key, ctx));
            header_cell(table, &widths, column, sort, key, copy, ctx)
        }));
    let pinned = Pinned::default();
    let mut rows = Vec::with_capacity(table.rows.len() + 2);
    rows.push(
        HeaderSlot { header: Some(header.into_any_element()), pinned: pinned.clone() }
            .into_any_element(),
    );
    for i in 0..table.rows.len() {
        let row = &table.rows[order.as_ref().map_or(i, |order| order[i])];
        let cells = row.iter().enumerate().map(|(column, inline)| {
            cell(table, &widths, column).child(cell_text(table, column, false, inline, ctx))
        });
        let row = div()
            .flex()
            .flex_none()
            .when(i % 2 == 1, |d| d.bg(theme::text().opacity(0.035)))
            .children(cells.collect::<Vec<_>>());
        rows.push(row.into_any_element());
    }
    // Last, so the header is drawn over the rows it passes while it's pinned.
    rows.push(HeaderPainter { pinned, selection: ctx.sel.state.clone() }.into_any_element());
    // As wide as its columns want, or the message, whichever is less: the
    // columns shrink to fit (see `cell`), down to their floors, past which
    // the box scrolls sideways. Saying the widths, rather than leaving them
    // to the rows, also saves sizing every row to its content first.
    let width = widths.iter().fold(px(0.), |sum, w| sum + w.want);
    let floor = widths.iter().fold(px(0.), |sum, w| sum + w.floor);
    let body = div().flex().flex_col().w_full().min_w(floor).children(rows);
    let scroller = div()
        .id(ctx.next_id())
        .flex()
        .w_full()
        .overflow_x_scroll()
        // A vertical wheel scrolls the conversation, not this.
        .restrict_scroll_to_axis()
        .border_1()
        .border_color(theme::border())
        .rounded_md()
        .text_size(text_size())
        .child(body);
    div().group(GROUP).w(width + px(2.)).max_w_full().child(scroller).into_any_element()
}

/// A cell's box, its content lined up as its column is. Its column's width,
/// or less when the table doesn't fit: every row's cells have the same
/// basis, floor and shrink, so the columns stay lined up row to row, and
/// columns with the most room above their floor give up the most, so short
/// columns keep their width while long text wraps. (A left-aligned cell is a plain box, its text as wide as the
/// cell: the fewest nodes to lay out, which counts with thousands of cells.)
fn cell(table: &Table, widths: &[Width], column: usize) -> Div {
    let Width { want, floor } = widths[column];
    // The last column, in every row, keeps the room the header's copy
    // button sits in, so its cells line up with its header.
    let right = CELL_PAD_X + if column + 1 == table.columns() { COPY_ROOM } else { px(0.) };
    let mut cell =
        div().flex_basis(want).flex_grow_0().min_w(floor).pl(CELL_PAD_X).pr(right).py_1p5();
    // Flex shrink is weighed by the basis inside the padding: this makes
    // what each column gives up proportional to the square of its slack,
    // `want - floor`, so long text gives up nearly all of it before a short
    // header has to wrap.
    let slack = f32::from(want - floor);
    let inner = f32::from(want - CELL_PAD_X - right).max(1.);
    cell.style().flex_shrink = Some(slack * slack / inner);
    cell.map(|d| match table.align(column) {
        Align::Left => d,
        Align::Center => d.flex().items_start().justify_center(),
        Align::Right => d.flex().items_start().justify_end(),
    })
}

fn cell_text(
    table: &Table,
    column: usize,
    header: bool,
    inline: &Inline,
    ctx: &mut Ctx<'_>,
) -> AnyElement {
    let adjust = |f: &mut Font| table.font(column, header, f);
    render_inline_with(inline, ctx, theme::text(), &adjust)
}

/// A header cell: sorts the table by its column when clicked.
fn header_cell(
    table: &Table,
    widths: &[Width],
    column: usize,
    sort: Option<TableSort>,
    key: BlockKey,
    copy: Option<AnyElement>,
    ctx: &mut Ctx<'_>,
) -> AnyElement {
    // Always there, hidden while the table isn't sorted by this column, so
    // sorting doesn't change how wide the column is.
    let sorted = sort.filter(|sort| sort.column == column);
    let arrow = Icon::ArrowUp
        .svg()
        .size_3()
        .flex_none()
        .text_color(theme::text_muted())
        .when(sorted.is_none(), |arrow| arrow.invisible())
        .when(sorted.is_some_and(|sort| sort.descending), |arrow| {
            arrow.with_transformation(Transformation::rotate(radians(std::f32::consts::PI)))
        });
    // Numbers line up on the right, so the arrow goes on the text's left there.
    // Centered, it's balanced by a space as wide on the other side, so the
    // text centers where the cells' do.
    let (before, after) = match table.align(column) {
        Align::Right => (Some(arrow.into_any_element()), None),
        Align::Left => (None, Some(arrow.into_any_element())),
        Align::Center => {
            let space = div().flex_none().size_3().into_any_element();
            (Some(space), Some(arrow.into_any_element()))
        }
    };
    // `min_w_0`: beside the arrow, a word too long for the cell breaks
    // rather than spilling out.
    let text = div().min_w_0().child(cell_text(table, column, true, &table.header[column], ctx));
    let state = ctx.sel.state.clone();
    let fingerprint = table.fingerprint;
    cell(table, widths, column)
        .id(ctx.next_id())
        .relative()
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface_hover()))
        .children(before)
        .child(text)
        .children(after)
        .children(copy)
        .on_click(move |event, window, cx| {
            // Selecting the header's text isn't sorting: the end of a drag,
            // a double or triple click (a word, the cell), a shift-click
            // (extending a selection).
            if let ClickEvent::Mouse(click) = event {
                let moved = click.up.position - click.down.position;
                if moved.x.abs() + moved.y.abs() > px(4.)
                    || click.down.click_count > 1
                    || click.down.modifiers.shift
                {
                    return;
                }
            }
            let mut state = state.borrow_mut();
            let entry = state.tables.entry(key);
            let current = match &entry {
                hash_map::Entry::Occupied(e) if e.get().0 == fingerprint => Some(e.get().1),
                _ => None,
            };
            match (TableSort::after_click(current, column), entry) {
                (Some(sort), entry) => {
                    entry.insert_entry((fingerprint, sort));
                }
                (None, hash_map::Entry::Occupied(e)) => {
                    e.remove();
                }
                (None, hash_map::Entry::Vacant(_)) => {}
            }
            match state.owner {
                Some(owner) => cx.notify(owner),
                None => window.refresh(),
            }
        })
        .into_any_element()
}

/// A table's copy button, in the room its last header cell leaves for it
/// (`COPY_ROOM`): shown while the table is hovered, and offering TSV, CSV
/// and markdown while it's hovered itself. Being in the header, it scrolls
/// and pins with it.
fn copy_button(
    table: &Rc<Table>,
    order: Option<&Rc<[usize]>>,
    key: BlockKey,
    ctx: &mut Ctx<'_>,
) -> AnyElement {
    // Whether the choices show is state, set on hover, so they're laid out
    // when they're drawn (a hover style can't add them: it's only known at
    // paint, after layout).
    let state = ctx.sel.state.clone();
    let fingerprint = table.fingerprint;
    let open = state.borrow().copy_open == Some((key, fingerprint));
    let formats = [
        (CopyAs::Tsv, "TSV", "Copy as tab-separated values, which spreadsheets paste as cells"),
        (CopyAs::Csv, "CSV", "Copy as comma-separated values"),
        (CopyAs::Markdown, "MD", "Copy as markdown"),
    ];
    let choices = open.then(|| {
        div()
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(theme::surface_raised())
            .children(formats.map(|(format, label, tip)| {
                let (table, order) = (table.clone(), order.cloned());
                div()
                    .id(ctx.next_id())
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                    .child(label)
                    .tooltip(move |_, cx| cx.new(|_| Tooltip(tip.into())).into())
                    .on_click(move |_, _, cx| {
                        let text = table.copy(order.as_deref(), format);
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    })
            }))
    });
    let icon = div()
        .flex_none()
        .size(COPY_ROOM - px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .when(open, |d| d.bg(theme::surface_hover()))
        .child(Icon::Copy.svg().size_3().text_color(theme::text_muted()));
    div()
        .id(ctx.next_id())
        .absolute()
        .top(px(5.))
        .right(px(5.))
        // Grows to the left as the choices show, over the header.
        .flex()
        .items_center()
        .gap_0p5()
        .cursor_default()
        .when(!open, |d| d.invisible().group_hover(GROUP, |s| s.visible()))
        // A press here is the button's: it doesn't sort the column under
        // it or start selecting the header's text.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_hover(move |hovered, window, cx| {
            let mut state = state.borrow_mut();
            let open = state.copy_open == Some((key, fingerprint));
            if *hovered == open {
                return;
            }
            state.copy_open = hovered.then_some((key, fingerprint));
            match state.owner {
                Some(owner) => cx.notify(owner),
                None => window.refresh(),
            }
        })
        .children(choices)
        .child(icon)
        .into_any_element()
}

/// How far down something laid out at `bounds` moves to stay in view: to
/// the top of what's visible of the box clipping it (the content mask), but
/// not out past that box's bottom.
fn pin(bounds: Bounds<Pixels>, window: &Window) -> Pixels {
    let mask = window.content_mask().bounds;
    (mask.top() - bounds.top()).min(mask.bottom() - bounds.bottom()).max(px(0.))
}

/// A table's header, laid out by its `HeaderSlot`, for its `HeaderPainter`
/// to draw.
type Pinned = Rc<RefCell<Option<(AnyElement, LayoutId)>>>;

/// Where a table's header goes: it's laid out here, at the top of the
/// rows, but drawn by the `HeaderPainter` after them, so that pinned (see
/// `pin`) it covers the rows it passes rather than they it. Both are
/// children of the same box, so the header is drawn in the same place, ids
/// and clipping it would have been drawn in here.
struct HeaderSlot {
    header: Option<AnyElement>,
    pinned: Pinned,
}

impl Element for HeaderSlot {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut header = self.header.take().unwrap_or_else(|| div().into_any_element());
        let layout = header.request_layout(window, cx);
        *self.pinned.borrow_mut() = Some((header, layout));
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Draws the header its `HeaderSlot` laid out, after the rows.
struct HeaderPainter {
    pinned: Pinned,
    /// Told where the header covers the rows, so a press there can't
    /// select text hidden under it.
    selection: SharedSelection,
}

impl Element for HeaderPainter {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // Takes no room.
        let style = Style { position: Position::Absolute, ..Style::default() };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let (mut header, layout) = self.pinned.borrow_mut().take()?;
        let laid_out = window.layout_bounds(layout);
        let shift = pin(laid_out, window);
        let drawn = Bounds { origin: laid_out.origin + point(px(0.), shift), ..laid_out };
        self.selection.borrow_mut().cover(drawn.intersect(&window.content_mask().bounds));
        window.with_element_offset(point(px(0.), shift), |window| header.prepaint(window, cx));
        Some(header)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        header: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(header) = header {
            header.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::ui::markdown::{Block, parse};

    fn table(text: &str) -> Rc<Table> {
        match parse(text, false).into_iter().next() {
            Some(Block::Table(table)) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    /// Draws a markdown document in a box that clips it, as a scrolling
    /// conversation does.
    struct Harness {
        doc: super::super::Document,
        state: crate::ui::selection::SharedSelection,
        scrolled: Pixels,
    }

    impl gpui::Render for Harness {
        fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let mut sel = crate::ui::selection::SelCtx::new(self.state.clone(), 1);
            let md =
                super::super::render("md", &self.doc, &mut sel, Default::default(), None, window);
            div()
                .size_full()
                .overflow_hidden()
                .child(div().relative().top(-self.scrolled).child(md))
        }
    }

    /// The fingerprint of the first table in `markdown`.
    fn fingerprint(markdown: &str) -> u64 {
        let doc = super::super::Document::parse(markdown, false);
        doc.blocks
            .iter()
            .find_map(|b| if let Block::Table(t) = b { Some(t.fingerprint) } else { None })
            .unwrap()
    }

    /// Each cell's text and where it was drawn, header first, when
    /// `markdown` is drawn `scrolled` down by that much in a box 200 high,
    /// with `saved` kept as the sort of a table after one paragraph; and the
    /// selection state it was drawn with.
    fn draw(
        markdown: &str,
        scrolled: f32,
        saved: Option<(u64, TableSort)>,
    ) -> (Vec<(String, Bounds<Pixels>)>, SharedSelection) {
        draw_in(px(800.), markdown, scrolled, saved)
    }

    /// `draw`, in a box `width` wide.
    fn draw_in(
        width: Pixels,
        markdown: &str,
        scrolled: f32,
        saved: Option<(u64, TableSort)>,
    ) -> (Vec<(String, Bounds<Pixels>)>, SharedSelection) {
        use gpui::{AvailableSpace, size};
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let state = Rc::new(RefCell::new(SelectionState::default()));
        if let Some(saved) = saved {
            state.borrow_mut().tables.insert((1, 1), saved);
        }
        let harness = Harness {
            doc: super::super::Document::parse(markdown, false),
            state: state.clone(),
            scrolled: px(scrolled),
        };
        let view = cx.update(|_, cx| cx.new(|_| harness));
        let space = size(AvailableSpace::Definite(width), AvailableSpace::Definite(px(200.)));
        cx.draw(point(px(0.), px(0.)), space, |_, _| div().size_full().child(view));
        let cells = {
            let state = state.borrow();
            let mut drawn = state.drawn();
            drawn.sort_by_key(|(key, _)| *key);
            drawn.into_iter().map(|(key, bounds)| (state.texts[&key].to_string(), bounds)).collect()
        };
        (cells, state)
    }

    /// A code block wraps its long lines rather than running past the
    /// pane, and a press anywhere in it (its margin, beside a short line)
    /// starts a selection at the nearest character instead of missing.
    #[test]
    fn code_blocks_wrap_and_their_margins_select() {
        // Wider than the pane, but short enough to show whole in its 200 high box.
        let long = "word ".repeat(30);
        let markdown = format!("```\nshort\n{long}\n```");
        let (drawn, state) = draw_in(px(400.), &markdown, 0., None);
        let (text, bounds) = &drawn[0];
        assert!(text.starts_with("short\n"));
        assert!(bounds.right() <= px(400.), "it fits the pane: {bounds:?}");
        assert!(bounds.size.height > px(60.), "the long line wraps: {bounds:?}");
        assert!(bounds.bottom() < px(200.), "it all shows: {bounds:?}");
        let state = state.borrow();
        let first_line = bounds.top() + px(12.);
        let margin = state.hit(point(bounds.left() + px(2.), first_line));
        assert_eq!(margin.map(|p| p.offset), Some(0), "the left margin starts the line");
        let beside = state.hit(point(bounds.right() - px(20.), first_line));
        assert_eq!(beside.map(|p| p.offset), Some(5), "beside a short line is its end");
        // Above "ort" in the top margin: that column of the first line, not
        // the block's start.
        let above =
            state.hit(point(bounds.left() + px(12.) + px(7.5) * 3.5, bounds.top() + px(2.)));
        assert!(above.is_some_and(|p| (2..=4).contains(&p.offset)), "{above:?}");
        // Below the last line: that line, not the block's end.
        let below = state.hit(point(bounds.left() + px(14.), bounds.bottom() - px(2.)));
        assert!(below.is_some_and(|p| p.offset < text.len()), "{below:?}");
    }

    /// Text a box clips can't be pressed: past the clip, a press goes to
    /// what's drawn there (a folded message's hidden lines took presses
    /// meant for the reply below it).
    #[test]
    fn clipped_text_is_not_hit() {
        let long = "word ".repeat(2000);
        let (drawn, state) = draw(&long, 0., None);
        let (_, bounds) = &drawn[0];
        assert!(bounds.bottom() > px(400.), "the paragraph runs past the clip: {bounds:?}");
        let state = state.borrow();
        let x = bounds.left() + px(20.);
        assert!(state.hit(point(x, px(100.))).is_some(), "shown text is hit");
        assert_eq!(state.hit(point(x, px(300.))), None, "clipped text isn't");
        // A drag past the clip ends at the last shown text, not at the hidden end.
        let nearest = state.nearest(point(x, px(300.))).unwrap();
        assert!(nearest.offset < long.len());
    }

    /// A table wider than its message shrinks its long-text columns to fit
    /// rather than cutting them off: every cell's text stays inside its own
    /// column and inside the box, the columns still line up, and only the
    /// long text wraps.
    #[test]
    fn a_table_too_wide_for_its_message_fits_by_wrapping_long_text() {
        let markdown = "| Service | Region | p95 latency | Error rate | Monthly cost | Notes |\n\
            |---|:-:|--:|--:|--:|---|\n\
            | api-gateway | us-east-1 | 42 ms | 0.12% | $1,240 | Fronts every public request; retries idempotent calls once with jitter |\n\
            | auth | eu-west-1 | 118 ms | 1.4% | $310 | Token refresh spikes after deploys |\n\
            | search | us-east-1 | 9 ms | 0.01% | $4,980 | |\n\
            | billing | us-west-2 | 260 ms | 3.2% | $720 | Slow under month-end load; see the capacity plan |\n";
        let width = px(720.);
        let (cells, _) = draw_in(width, markdown, 0., None);
        // Rows of (text, bounds): the header, then each row, six cells each.
        let rows: Vec<&[(String, Bounds<Pixels>)]> = cells.chunks(6).collect();
        assert_eq!(rows.len(), 5);
        for row in &rows {
            for pair in row.windows(2) {
                let ((a, left), (b, right)) = (&pair[0], &pair[1]);
                if !a.is_empty() && !b.is_empty() {
                    assert!(left.right() < right.left(), "{a:?} runs into {b:?}");
                }
            }
            for (text, bounds) in row.iter() {
                assert!(bounds.right() < width - px(1.), "{text:?} is cut off at {bounds:?}");
            }
        }
        // Each column's cells line up, as the column aligns them.
        let t = table(markdown);
        let lined_up = |rows: &[&[(String, Bounds<Pixels>)]]| {
            for row in &rows[1..] {
                for (column, (text, b)) in row.iter().enumerate() {
                    let head = rows[0][column].1;
                    // (An empty cell has nothing to line up.)
                    let (cell, head) = match t.align(column) {
                        _ if text.is_empty() => continue,
                        Align::Left => (b.left(), head.left()),
                        Align::Right => (b.right(), head.right()),
                        Align::Center => (b.center().x, head.center().x),
                    };
                    assert!((cell - head).abs() <= px(1.), "{text:?} isn't lined up: {b:?}");
                }
            }
        };
        lined_up(&rows);
        // The notes wrap; the short cells don't.
        let line = rows[2][0].1.size.height;
        assert!(rows[1][5].1.size.height > line);
        for row in &rows[1..] {
            for (text, b) in &row[..5] {
                assert_eq!(b.size.height, line, "{text:?} wraps: {b:?}");
            }
        }

        // With room, nothing shrinks: the notes keep to their widest.
        let (cells, _) = draw_in(px(1400.), markdown, 0., None);
        let notes = cells.chunks(6).nth(1).unwrap()[5].1;
        assert!(notes.size.height > line && notes.size.width > CELL_MAX_TEXT - px(40.));

        // Too narrow for even the longest words: the columns keep to them,
        // lined up, and the table scrolls sideways instead.
        let (cells, _) = draw_in(px(300.), markdown, 0., None);
        let rows: Vec<&[(String, Bounds<Pixels>)]> = cells.chunks(6).collect();
        lined_up(&rows);
        assert!(rows[1][5].1.right() > px(300.));
        let narrowest = rows[1..].iter().map(|row| row[5].1.size.width).fold(px(1e6), Pixels::min);
        assert!(narrowest > px(60.), "the notes were squeezed past their words: {narrowest:?}");
    }

    /// A centered header that's its column's widest cell keeps to one line
    /// (it holds two arrows' room), and a right-aligned last column lines up
    /// with its header (both keep the copy button's room).
    #[test]
    fn headers_keep_their_room() {
        let markdown = "| Status | Item | Cost |\n|:-:|---|--:|\n| ok | apples | $3 |\n| no | kiwis | $1,250 |\n";
        let (cells, _) = draw_in(px(600.), markdown, 0., None);
        let rows: Vec<&[(String, Bounds<Pixels>)]> = cells.chunks(3).collect();
        let line = rows[1][1].1.size.height;
        assert_eq!(rows[0][0].1.size.height, line, "the centered header wraps");
        for row in &rows[1..] {
            assert!((row[0].1.center().x - rows[0][0].1.center().x).abs() <= px(1.));
            assert_eq!(row[2].1.right(), rows[0][2].1.right());
        }
    }

    /// Hovering a table's copy button shows its choices, and a click on one
    /// copies, without sorting the column under it or selecting text.
    #[test]
    fn the_copy_button_copies_without_sorting() {
        use gpui::{Modifiers, point as at};
        let markdown = "Intro\n\n| name | n |\n|---|---|\n| b | 2 |\n| a | 1 |\n";
        let mut app = gpui::TestAppContext::single();
        let state = Rc::new(RefCell::new(SelectionState::default()));
        let harness = Harness {
            doc: super::super::Document::parse(markdown, false),
            state: state.clone(),
            scrolled: px(0.),
        };
        let (_, cx) = app.add_window_view(|_, _| harness);
        let frame = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
        };
        frame(cx);
        // The last header's text; the button is to its right, in the header.
        let header = {
            let state = state.borrow();
            let drawn = state.drawn();
            drawn.iter().find(|(key, _)| *key == (1, 2)).unwrap().1
        };
        let y = header.center().y;
        // Hover along the header until the button opens.
        let mut icon = None;
        for x in (0..400).map(|x| header.right() + px(x as f32)) {
            cx.simulate_mouse_move(at(x, y), None, Modifiers::default());
            if state.borrow().copy_open.is_some() {
                icon = Some(x);
                break;
            }
        }
        let icon = icon.expect("the copy button never opened");
        assert_eq!(state.borrow().copy_open, Some(((1, 1), fingerprint(markdown))));
        frame(cx);
        // MD is the choice beside the button.
        cx.simulate_mouse_move(at(icon - px(12.), y), None, Modifiers::default());
        cx.simulate_click(at(icon - px(12.), y), Modifiers::default());
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("| name | n |\n| --- | --- |\n| b | 2 |\n| a | 1 |"));
        assert!(state.borrow().tables.is_empty(), "the click sorted the table");
        // A click on the button itself doesn't sort either.
        cx.simulate_click(at(icon + px(4.), y), Modifiers::default());
        assert!(state.borrow().tables.is_empty(), "the click sorted the table");
        // Leaving closes it.
        cx.simulate_mouse_move(at(px(1.), px(1.)), None, Modifiers::default());
        assert_eq!(state.borrow().copy_open, None);
        frame(cx);
    }

    /// A column of inline icons keeps room for them.
    #[test]
    fn icon_cells_have_their_width() {
        let markdown = "| ok | x |\n|---|---|\n| ![](icon:check) | a |\n";
        let t = table(markdown);
        assert!(!t.rows[0][0].text.is_empty());
        let (cells, _) = draw_in(px(100.), markdown, 0., None);
        let (icon, next) = (cells[2].1, cells[3].1);
        assert!(icon.size.width > px(8.), "{icon:?}");
        assert!(icon.right() < next.left());
    }

    /// One pass over the glyphs measures words as `x_for_index` does.
    #[test]
    fn longest_word_matches_x_for_index() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        cx.update(|window, _| {
            let text = "a wide word, éclair\u{a0}ms and more";
            let inline = parse(text, false);
            let Some(Block::Paragraph(inline)) = inline.first() else { panic!() };
            let runs = text_runs(inline, theme::text(), &|_| {});
            let line = window.text_system().shape_line(inline.source(), px(14.), &runs, None);
            let slow = words(&inline.text)
                .map(|w| line.x_for_index(w.end) - line.x_for_index(w.start))
                .fold(px(0.), Pixels::max);
            assert_eq!(longest_word(&line, &inline.text), slow);
            // "éclair ms" (a no-break space) is one word, the widest.
            let joined = words(&inline.text).map(|w| &inline.text[w]).find(|w| w.contains('m'));
            assert_eq!(joined, Some("éclair\u{a0}ms"));
        });
    }

    #[test]
    fn draws_columns_lined_up_and_wraps_only_long_text() {
        let long = "a long note that goes on well past the widest a cell may grow, so it wraps onto more lines";
        let markdown = format!(
            "| name | qty | note |\n|---|---|---|\n| apples | 3 | short |\n| kiwis | 1,250 | {long} |\n"
        );
        let (cells, _) = draw(&markdown, 0., None);
        let at = |text: &str| cells.iter().find(|(t, _)| t == text).unwrap().1;
        // Text columns line up on the left, number columns on the right.
        assert_eq!(at("name").left(), at("apples").left());
        assert_eq!(at("name").left(), at("kiwis").left());
        assert_eq!(at("qty").right(), at("3").right());
        assert_eq!(at("qty").right(), at("1,250").right());
        assert_eq!(at("note").left(), at(long).left());
        // Columns follow each other, each as wide as its widest cell.
        assert!(at("kiwis").right() < at("1,250").left());
        assert!(at("1,250").right() < at("short").left());
        // Short cells keep to one line; the long one wraps at the cap.
        assert_eq!(at("apples").size.height, at("short").size.height);
        assert!(at(long).size.height > at("short").size.height * 2.);
        assert!(at(long).size.width <= CELL_MAX_TEXT + px(1.));
        // Rows in order, the header on top.
        assert!(at("name").bottom() <= at("apples").top());
        assert!(at("apples").bottom() <= at("kiwis").top());
    }

    #[test]
    fn draws_rows_sorted_and_the_header_pinned_while_scrolled_past() {
        let rows = (1..=30).fold(String::new(), |mut rows, n| {
            let _ = writeln!(rows, "| item {n} | {} |", n * 7 % 31);
            rows
        });
        let markdown = format!("Intro\n\n| name | n |\n|---|---|\n{rows}");
        // The first three rows' names, top to bottom.
        let first_rows = |cells: &[(String, Bounds<Pixels>)]| {
            let mut drawn: Vec<_> = cells.iter().skip(3).step_by(2).collect();
            drawn.sort_by(|a, b| f32::from(a.1.top()).total_cmp(&f32::from(b.1.top())));
            drawn.iter().take(3).map(|(t, _)| t.clone()).collect::<Vec<_>>()
        };
        // Sorted by n, down: the rows are drawn in that order.
        let sort = TableSort { column: 1, descending: true };
        let (cells, _) = draw(&markdown, 0., Some((fingerprint(&markdown), sort)));
        // n = 7n mod 31: 30 for n = 22, 29 for n = 13, 28 for n = 4.
        assert_eq!(first_rows(&cells), ["item 22", "item 13", "item 4"]);
        // A sort chosen for another table under the same key isn't this one's.
        let (cells, _) = draw(&markdown, 0., Some((fingerprint(&markdown) ^ 1, sort)));
        assert_eq!(first_rows(&cells), ["item 1", "item 2", "item 3"]);

        // Unscrolled, the header sits below the intro.
        let (cells, _) = draw(&markdown, 0., None);
        let header = cells.iter().find(|(t, _)| t == "name").unwrap().1;
        assert!(header.top() > px(20.));
        // Scrolled well into the table, it's drawn at the top of the box,
        // over the rows passing under it.
        let (cells, state) = draw(&markdown, 400., None);
        let header = cells.iter().find(|(t, _)| t == "name").unwrap().1;
        assert!(header.top() >= px(0.) && header.top() < px(12.), "{header:?}");
        let under =
            cells.iter().find(|(t, b)| t.starts_with("item") && b.bottom() > px(0.)).unwrap();
        assert!(under.1.top() < header.bottom());
        // A press on it reaches its own text, and never the rows' text under
        // it, padding included (`under`'s text reaches up into it).
        let state = state.borrow();
        let on_name = point(header.left() + px(2.), header.center().y);
        assert_eq!(state.hit(on_name).map(|p| p.key), Some((1, 1)));
        for y in (0..f32::from(header.bottom() + px(4.)) as i32).map(|y| px(y as f32)) {
            for x in (0..300).step_by(5).map(|x| px(x as f32)) {
                if let Some(hit) = state.hit(point(x, y)) {
                    assert!(hit.key.1 <= 2, "a row's text under the header at {x:?}, {y:?}");
                }
            }
        }
        drop(state);
        // Scrolled past the table, it leaves with the table's bottom.
        let (cells, _) = draw(&markdown, 2000., None);
        let header = cells.iter().find(|(t, _)| t == "name").unwrap().1;
        assert!(header.bottom() < px(0.), "{header:?}");
    }

    fn column(table: &Table, column: usize, order: Option<&[usize]>) -> Vec<String> {
        (0..table.rows.len())
            .map(|i| table.rows[order.map_or(i, |o| o[i])][column].text.to_string())
            .collect()
    }

    #[test]
    fn numbers() {
        for (text, value) in [
            ("42", 42.),
            ("-3.5%", -3.5),
            ("$1,200", 1200.),
            ("−$5", -5.),
            ("12 ms", 12.),
            ("4.2k", 4.2),
            ("10 GB/s", 10.),
            (".5", 0.5),
            ("+7", 7.),
        ] {
            assert_eq!(number(text), Some(value), "{text}");
        }
        for text in ["1.2.3", "2024-01-05", "v2", "Q1", "12 items", "abc", "$", "#3", "1 2"] {
            assert_eq!(number(text), None, "{text}");
        }
    }

    #[test]
    fn number_columns_align_right_unless_written_otherwise() {
        let t = table(
            "| name | cost | n | id |\n|---|---|:-:|---|\n| a | $3 | 1 | 1.2.3 |\n| b | — | 2 | 4 |\n",
        );
        assert_eq!(t.numeric, [false, true, true, false]);
        let aligns: Vec<Align> = (0..4).map(|c| t.align(c)).collect();
        assert_eq!(aligns, [Align::Left, Align::Right, Align::Center, Align::Left]);
        // All blank isn't a number column.
        let t = table("| a |\n|---|\n| - |\n");
        assert_eq!(t.numeric, [false]);
    }

    #[test]
    fn rows_are_padded_and_cut_to_the_header() {
        let t = table("| a | b |\n|---|---|\n| 1 |\n| 1 | 2 | 3 |\n");
        assert!(t.rows.iter().all(|row| row.len() == 2));
        assert!(t.source.iter().all(|row| row.len() == 2));
        assert_eq!(t.source.len(), 3);
    }

    #[test]
    fn sorts_numbers_by_value_and_text_naturally_blanks_last() {
        let t = table(
            "| item | n |\n|---|---|\n| item 10 | 1,000 |\n| Item 2 | -5 |\n| | 20 |\n| apple | n/a |\n",
        );
        let up = TableSort { column: 0, descending: false };
        let order = t.order(Some(up)).unwrap();
        assert_eq!(column(&t, 0, Some(&order)), ["apple", "Item 2", "item 10", ""]);
        let down = TableSort { column: 1, descending: true };
        let order = t.order(Some(down)).unwrap();
        assert_eq!(column(&t, 1, Some(&order)), ["1,000", "20", "-5", "n/a"]);
        // Cached until the sort changes.
        assert!(Rc::ptr_eq(&order, &t.order(Some(down)).unwrap()));
        assert!(t.order(None).is_none());
        assert!(t.order(Some(TableSort { column: 9, descending: false })).is_none());
    }

    #[test]
    fn header_clicks_cycle_up_down_and_off() {
        let up = TableSort::after_click(None, 1);
        assert_eq!(up, Some(TableSort { column: 1, descending: false }));
        let down = TableSort::after_click(up, 1);
        assert_eq!(down, Some(TableSort { column: 1, descending: true }));
        assert_eq!(TableSort::after_click(down, 1), None);
        assert_eq!(
            TableSort::after_click(down, 0),
            Some(TableSort { column: 0, descending: false })
        );
    }

    #[test]
    fn copies_as_drawn() {
        let t = table(
            "| name | note |\n|:--|--:|\n| **b**, x | [link](https://x.y) |\n| a | say \"hi\" \\| bye |\n",
        );
        assert_eq!(t.copy(None, CopyAs::Tsv), "name\tnote\nb, x\tlink\na\tsay \"hi\" | bye");
        let order = t.order(Some(TableSort { column: 0, descending: false }));
        assert_eq!(
            t.copy(order.as_deref(), CopyAs::Csv),
            "name,note\na,\"say \"\"hi\"\" | bye\"\n\"b, x\",link"
        );
        assert_eq!(
            t.copy(order.as_deref(), CopyAs::Markdown),
            "| name | note |\n| :-- | --: |\n| a | say \"hi\" \\| bye |\n| **b**, x | [link](https://x.y) |"
        );
    }

    #[test]
    fn words_by_byte() {
        let text = " Fronts\u{2003}é-x  every\tpub ";
        let found: Vec<&str> = words(text).map(|r| &text[r]).collect();
        // (An inline icon's space is part of its word.)
        assert_eq!(found, ["Fronts\u{2003}é-x", "every", "pub"]);
        assert_eq!(words("").count(), 0);
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural("a2", "a10"), Ordering::Less);
        assert_eq!(natural("a02", "a2"), Ordering::Equal);
        assert_eq!(natural("b", "a10"), Ordering::Greater);
        assert_eq!(natural("a", "ab"), Ordering::Less);
    }
}
