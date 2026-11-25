//! GFM tables, drawn natively: columns as wide as their cells (long text
//! wraps), numbers right-aligned in tabular figures, a header that stays in
//! view while a tall table scrolls past, wide tables scrolling sideways,
//! sorting by a click on a header, and copying as TSV, CSV or markdown.
//!
//! The sort is the view's (`SelectionState::tables`), not the text's: the
//! transcript keeps what the model wrote.

use std::{cell::RefCell, cmp::Ordering, rc::Rc, sync::Arc, sync::LazyLock};

use gpui::{
    AbsoluteLength, AnyElement, App, Bounds, ClickEvent, ClipboardItem, Div, ElementId, Font,
    FontFeatures, FontWeight, GlobalElementId, InspectorElementId, LayoutId, Pixels, Position,
    Style, Transformation, Window, div, point, prelude::*, px, radians, rems,
};
use pulldown_cmark::Alignment;

use super::{Ctx, Inline, render_inline_with, text_runs};
use crate::ui::{
    Tooltip,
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

/// The size of a table's text (`text_sm`).
const TEXT_SIZE: AbsoluteLength = AbsoluteLength::Rems(rems(0.875));

/// The hover group of a table and its copy buttons.
const GROUP: &str = "md-table";

/// Tabular (fixed-width) figures, so numbers in a column line up digit for digit.
static TABULAR: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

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
    /// Each column's width (`Table::widths`), measured once for the text
    /// size it was measured at.
    widths: RefCell<Option<(Pixels, Rc<[Pixels]>)>>,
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

    /// Each column's width, padding included: its widest cell's text (and
    /// the header's, with room for the sort arrow), up to `CELL_MAX_TEXT`,
    /// past which long text wraps. Measured once per text size, so drawing
    /// the table lays out plain rows rather than sizing a grid every frame.
    fn widths(&self, window: &Window) -> Rc<[Pixels]> {
        let size = TEXT_SIZE.to_pixels(window.rem_size());
        if let Some((measured_at, widths)) = &*self.widths.borrow()
            && *measured_at == size
        {
            return widths.clone();
        }
        let text_system = window.text_system();
        let measure = |inline: &Inline, column: usize, header: bool| {
            if inline.text.is_empty() {
                return px(0.);
            }
            // Cells are one line; text with a break in it wraps at the most.
            if inline.text.contains('\n') {
                return CELL_MAX_TEXT;
            }
            let runs = text_runs(inline, theme::text(), &|f| self.font(column, header, f));
            text_system.shape_line(inline.source(), size, &runs, None).width
        };
        let widths: Rc<[Pixels]> = (0..self.columns())
            .map(|column| {
                let header = measure(&self.header[column], column, true) + ARROW_ROOM;
                let widest = self
                    .rows
                    .iter()
                    .map(|row| measure(&row[column], column, false))
                    .fold(header, |a, b| a.max(b));
                // (Rounded up, so text exactly as wide as its column doesn't wrap.)
                widest.min(CELL_MAX_TEXT).ceil() + px(1.) + CELL_PAD_X * 2.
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
        .children((0..columns).map(|column| header_cell(table, &widths, column, sort, key, ctx)));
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
    // As wide as its columns, so the box around it has something to scroll.
    // Saying so, rather than leaving it to the rows, saves sizing every row
    // to its content before laying it out.
    let width = widths.iter().fold(px(0.), |sum, &w| sum + w);
    let body = div().flex().flex_col().flex_none().w(width).children(rows);
    let scroller = div()
        .id(ctx.next_id())
        .flex()
        .min_w_0()
        .overflow_x_scroll()
        // As for code blocks: a vertical wheel scrolls the conversation, not this.
        .restrict_scroll_to_axis()
        .border_1()
        .border_color(theme::border())
        .rounded_md()
        .text_size(TEXT_SIZE)
        .child(body);
    // Clips the copy buttons, which follow a tall table down (`Sticky`), to
    // its box: as tall as the table, or the buttons beside a shorter one.
    div()
        .group(GROUP)
        .flex()
        .items_start()
        .gap_1()
        .w_full()
        .overflow_hidden()
        .child(scroller)
        .child(Sticky(toolbar(table, order.as_ref(), ctx).into_any_element()))
        .into_any_element()
}

/// A cell's box, as wide as its column, its content lined up as the column is.
/// (A left-aligned cell is a plain box, its text as wide as the cell: the
/// fewest nodes to lay out, which counts with thousands of cells.)
fn cell(table: &Table, widths: &[Pixels], column: usize) -> Div {
    div().flex_none().w(widths[column]).px(CELL_PAD_X).py_1p5().map(|d| match table.align(column) {
        Align::Left => d,
        Align::Center => d.flex().justify_center(),
        Align::Right => d.flex().justify_end(),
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
    widths: &[Pixels],
    column: usize,
    sort: Option<TableSort>,
    key: BlockKey,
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
    let (before, after) =
        if table.align(column) == Align::Right { (Some(arrow), None) } else { (None, Some(arrow)) };
    // `min_w_0`: beside the arrow, a word too long for the cell breaks
    // rather than spilling out.
    let text = div().min_w_0().child(cell_text(table, column, true, &table.header[column], ctx));
    let state = ctx.sel.state.clone();
    let fingerprint = table.fingerprint;
    cell(table, widths, column)
        .id(ctx.next_id())
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface_hover()))
        .children(before)
        .child(text)
        .children(after)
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
            let current = state
                .tables
                .get(&key)
                .filter(|(drawn, _)| *drawn == fingerprint)
                .map(|&(_, sort)| sort);
            match TableSort::after_click(current, column) {
                Some(sort) => state.tables.insert(key, (fingerprint, sort)),
                None => state.tables.remove(&key),
            };
            match state.owner {
                Some(owner) => cx.notify(owner),
                None => window.refresh(),
            }
        })
        .into_any_element()
}

/// The copy buttons beside a table, shown while it's hovered.
fn toolbar(table: &Rc<Table>, order: Option<&Rc<[usize]>>, ctx: &mut Ctx<'_>) -> Div {
    let buttons = [
        (CopyAs::Tsv, "TSV", "Copy as tab-separated values, which spreadsheets paste as cells"),
        (CopyAs::Csv, "CSV", "Copy as comma-separated values"),
        (CopyAs::Markdown, "MD", "Copy as markdown"),
    ];
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .invisible()
        .group_hover(GROUP, |s| s.visible())
        .children(buttons.map(|(format, label, tip)| {
            let (table, order) = (table.clone(), order.cloned());
            div()
                .id(ctx.next_id())
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .text_xs()
                .text_color(theme::text_faint())
                .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                .child(Icon::Copy.svg().size_3().flex_none().text_color(theme::text_faint()))
                .child(label)
                .tooltip(move |_, cx| cx.new(|_| Tooltip(tip.into())).into())
                .on_click(move |_, _, cx| {
                    let text = table.copy(order.as_deref(), format);
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                })
        }))
}

/// Keeps its child in view while the box clipping it (the content mask)
/// scrolls past its top: moved down to the top of what's visible, but no
/// further than the bottom of what clips it.
struct Sticky(AnyElement);

impl Element for Sticky {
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
        (self.0.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let shift = pin(bounds, window);
        window.with_element_offset(point(px(0.), shift), |window| self.0.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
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
            let md = super::super::render("md", &self.doc, &mut sel, None, None, window);
            div()
                .size_full()
                .overflow_hidden()
                .child(div().relative().top(-self.scrolled).child(md))
        }
    }

    /// The fingerprint of the first table in `markdown`.
    fn fingerprint(markdown: &str) -> u64 {
        let doc = super::super::Document::parse(markdown, false);
        doc.0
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
        let space = size(AvailableSpace::Definite(px(800.)), AvailableSpace::Definite(px(200.)));
        cx.draw(point(px(0.), px(0.)), space, |_, _| div().size_full().child(view));
        let cells = {
            let state = state.borrow();
            let mut drawn = state.drawn();
            drawn.sort_by_key(|(key, _)| *key);
            drawn.into_iter().map(|(key, bounds)| (state.texts[&key].to_string(), bounds)).collect()
        };
        (cells, state)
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
        let rows: String = (1..=30).map(|n| format!("| item {n} | {} |\n", n * 7 % 31)).collect();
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
            .map(|i| table.rows[order.map_or(i, |o| o[i])][column].text.clone())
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
    fn natural_order() {
        assert_eq!(natural("a2", "a10"), Ordering::Less);
        assert_eq!(natural("a02", "a2"), Ordering::Equal);
        assert_eq!(natural("b", "a10"), Ordering::Greater);
        assert_eq!(natural("a", "ab"), Ordering::Less);
    }
}
