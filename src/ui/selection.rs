//! Mouse text selection across the transcript.
//!
//! GPUI's text elements aren't selectable, so every piece of transcript text
//! is wrapped in a [`Selectable`] element. During prepaint each one registers
//! its laid-out text with the shared [`SelectionState`]; the chat view
//! hit-tests against that registry on mouse events, and each `Selectable`
//! paints its own slice of the highlight.
//!
//! Blocks are keyed by `(item index, order within item)`, which is also
//! document order, so a selection is just an ordered pair of points.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

use gpui::{
    AnyElement, App, Bounds, DefiniteLength, Edges, Element, ElementId, EntityId, GlobalElementId,
    Hsla, InspectorElementId, IntoElement as _, LayoutId, Pixels, Point, SharedString, Style,
    StyledText, TextLayout, TransformationMatrix, Window, fill, point, px, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::{
    markdown::TableSort,
    text_input::{CHIP_PAD_X, CHIP_RADIUS},
    theme,
};

pub type BlockKey = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SelPoint {
    pub key: BlockKey,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Selection {
    pub anchor: SelPoint,
    pub head: SelPoint,
}

impl Selection {
    pub fn ordered(&self) -> (SelPoint, SelPoint) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

struct Entry {
    key: BlockKey,
    layout: TextLayout,
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests read where blocks were drawn"))]
    bounds: Bounds<Pixels>,
    /// The part of it that shows: `bounds` cut to what clips it. Only that
    /// is hit: text a box clips (a folded message's, past its last shown
    /// line) would take presses meant for what's drawn below it.
    shown: Bounds<Pixels>,
}

#[derive(Default)]
pub struct SelectionState {
    pub selection: Option<Selection>,
    pub dragging: bool,
    /// Blocks painted this frame, for hit-testing.
    frame: Vec<Entry>,
    /// Boxes drawn this frame over the blocks drawn before them (as many
    /// as `frame` held then): a table's pinned header, over its rows.
    covers: Vec<(usize, Bounds<Pixels>)>,
    /// Text of every block we've rendered, for copying.
    pub texts: BTreeMap<BlockKey, SharedString>,
    /// How each sorted markdown table is sorted, by the key of its first
    /// cell, with the fingerprint of the table it was chosen for (another
    /// table drawn under that key later isn't sorted by it): the view's,
    /// not the text's.
    pub tables: HashMap<BlockKey, (u64, TableSort)>,
    /// The view drawing this text, to draw again when a table's sort changes.
    pub owner: Option<EntityId>,
    /// The table whose copy button is hovered, so it shows its choices: its
    /// key and fingerprint, as in `tables`.
    pub copy_open: Option<(BlockKey, u64)>,
    /// Per-list prunes deferred while a selection (including a caret) lives in
    /// that list: `base -> (stride, keep_item_range)` (`None` = drop whole
    /// list). Flushed once the selection clears or moves to another list (not
    /// during a mouse drag).
    deferred_prunes: BTreeMap<usize, (usize, Option<Range<usize>>)>,
}

pub type SharedSelection = Rc<RefCell<SelectionState>>;

impl SelectionState {
    /// For the text `owner` draws.
    pub fn owned_by(owner: EntityId) -> Self {
        SelectionState { owner: Some(owner), ..SelectionState::default() }
    }

    /// Where each block was drawn this frame, in the order they were.
    #[cfg(test)]
    pub fn drawn(&self) -> Vec<(BlockKey, Bounds<Pixels>)> {
        self.frame.iter().map(|e| (e.key, e.bounds)).collect()
    }

    pub fn begin_frame(&mut self) {
        self.frame.clear();
        self.covers.clear();
    }

    /// Something opaque is drawn at `bounds`, over the blocks drawn so far:
    /// they can't be hit there.
    pub fn cover(&mut self, bounds: Bounds<Pixels>) {
        self.covers.push((self.frame.len(), bounds));
    }

    /// The block and offset exactly under `position`, if any.
    pub fn hit(&self, position: Point<Pixels>) -> Option<SelPoint> {
        // Blocks drawn before a cover over `position` are hidden under it.
        let visible_from = self
            .covers
            .iter()
            .filter(|(_, bounds)| bounds.contains(&position))
            .map(|&(drawn, _)| drawn)
            .max()
            .unwrap_or(0);
        let entry = self.frame[visible_from.min(self.frame.len())..]
            .iter()
            .find(|e| e.shown.contains(&position))?;
        // In a padded block's top or bottom margin: the line nearest it, not
        // the block's start or end.
        let text = entry.layout.bounds();
        let y = position.y.max(text.top()).min(text.bottom() - px(1.));
        Some(SelPoint { key: entry.key, offset: clamp_index(&entry.layout, point(position.x, y)) })
    }

    /// The closest text position to `position` (for drags that leave text).
    pub fn nearest(&self, position: Point<Pixels>) -> Option<SelPoint> {
        if let Some(hit) = self.hit(position) {
            return Some(hit);
        }
        let mut best: Option<(Pixels, SelPoint)> = None;
        // Nothing of a fully clipped block shows to be nearest to.
        for e in self.frame.iter().filter(|e| e.shown.size.height > px(0.)) {
            let (dist, offset) = if position.y < e.shown.top() {
                (e.shown.top() - position.y, 0)
            } else if position.y > e.shown.bottom() {
                (position.y - e.shown.bottom(), e.layout.len())
            } else {
                // Beside the block on the same rows.
                // (min/max, not clamp: empty blocks have zero width.)
                let x = position.x.min(e.shown.right() - px(1.)).max(e.shown.left());
                (px(0.), clamp_index(&e.layout, point(x, position.y)))
            };
            if best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, SelPoint { key: e.key, offset }));
            }
        }
        best.map(|(_, p)| p)
    }

    /// Selected byte range within one block.
    pub fn range_in(&self, key: BlockKey, len: usize) -> Option<Range<usize>> {
        let selection = self.selection?;
        if selection.is_empty() {
            return None;
        }
        let (start, end) = selection.ordered();
        if key < start.key || key > end.key {
            return None;
        }
        let from = if key == start.key { start.offset } else { 0 };
        let to = if key == end.key { end.offset } else { len };
        (from < to).then_some(from..to.min(len))
    }

    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        if selection.is_empty() {
            return None;
        }
        let (start, end) = selection.ordered();
        let mut parts = Vec::new();
        for (&key, text) in self.texts.range(start.key..=end.key) {
            let from = if key == start.key { start.offset } else { 0 };
            let to = if key == end.key { end.offset } else { text.len() };
            let from = floor_boundary(text, from);
            let to = floor_boundary(text, to);
            if from < to {
                parts.push(&text[from..to]);
            } else if key != start.key && key != end.key {
                parts.push("");
            }
        }
        let joined = parts.join("\n");
        (!joined.is_empty()).then_some(joined)
    }

    /// Word around a point (double-click).
    pub fn word_at(&self, at: SelPoint) -> Selection {
        let Some(text) = self.texts.get(&at.key) else {
            return Selection { anchor: at, head: at };
        };
        for (start, word) in text.split_word_bound_indices() {
            let end = start + word.len();
            if at.offset >= start && at.offset < end {
                return Selection {
                    anchor: SelPoint { key: at.key, offset: start },
                    head: SelPoint { key: at.key, offset: end },
                };
            }
        }
        Selection { anchor: at, head: at }
    }

    /// The whole block (triple-click).
    pub fn block_at(&self, at: SelPoint) -> Selection {
        let len = self.texts.get(&at.key).map_or(0, |t| t.len());
        Selection {
            anchor: SelPoint { key: at.key, offset: 0 },
            head: SelPoint { key: at.key, offset: len },
        }
    }

    /// Whether `self.selection` (including a caret, which shift-click or
    /// wheel-scroll drag can extend) overlaps `base..base + stride`.
    fn list_has_selection(&self, base: usize, stride: usize) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let end = base.saturating_add(stride);
        let (start, finish) = selection.ordered();
        start.key.0 < end && finish.key.0 >= base
    }

    fn remove_text_range(&mut self, items: Range<usize>, keep_frame: bool) {
        if items.start >= items.end {
            return;
        }
        let remove: Vec<BlockKey> = self
            .texts
            .range((items.start, 0)..(items.end, 0))
            .filter_map(|(&key, _)| {
                (!keep_frame || !self.frame.iter().any(|e| e.key.0 == key.0)).then_some(key)
            })
            .collect();
        for key in remove {
            self.texts.remove(&key);
        }
    }

    /// Forget cached text and table state for a list whose selection keys live
    /// in `base..base + stride` (when the list is dropped or fully replaced).
    pub fn prune_list(&mut self, base: usize, stride: usize) {
        let end = base.saturating_add(stride);
        self.tables.retain(|&(item, _), _| !(base..end).contains(&item));
        if self.copy_open.is_some_and(|((item, _), _)| (base..end).contains(&item)) {
            self.copy_open = None;
        }
        if self.list_has_selection(base, stride) {
            self.deferred_prunes.insert(base, (stride, None));
            return;
        }
        self.deferred_prunes.remove(&base);
        self.remove_text_range(base..end, false);
    }

    /// Forget cached text for rows of a list (`base..base + stride`) outside
    /// `keep_rows` (0-based row indices; row `r` uses item id `base + r + 1`).
    pub fn prune_outside(&mut self, base: usize, stride: usize, keep_rows: Range<usize>) {
        let list_end = base.saturating_add(stride);
        let keep_start = base.saturating_add(keep_rows.start).saturating_add(1).min(list_end);
        let keep_end = base.saturating_add(keep_rows.end).saturating_add(1).min(list_end);
        if self.list_has_selection(base, stride) {
            let entry =
                self.deferred_prunes.entry(base).or_insert((stride, Some(keep_start..keep_end)));
            if entry.1.is_some() {
                *entry = (stride, Some(keep_start..keep_end));
            }
            return;
        }
        if keep_start >= keep_end {
            self.remove_text_range(base..list_end, false);
        } else {
            self.remove_text_range(base..keep_start, false);
            self.remove_text_range(keep_end..list_end, false);
        }
    }

    /// Forget table sort/hover state for rows at or after `from_row` in a list.
    pub fn prune_tables_from(&mut self, base: usize, stride: usize, from_row: usize) {
        let start = base.saturating_add(from_row).saturating_add(1);
        let end = base.saturating_add(stride);
        if start >= end {
            return;
        }
        self.tables.retain(|&(item, _), _| !(start..end).contains(&item));
        if self.copy_open.is_some_and(|((item, _), _)| (start..end).contains(&item)) {
            self.copy_open = None;
        }
    }

    /// Update the active selection and release any deferred pruned keys whose
    /// list no longer holds the selection (keeping keys painted this frame).
    /// Returns whether a selection was active before.
    pub fn set_selection(&mut self, selection: Option<Selection>) -> bool {
        let had = self.selection.is_some();
        self.selection = selection;
        self.flush_deferred_prunes();
        had
    }

    /// Clear the active selection and release any deferred pruned keys.
    /// Returns whether a selection was active before.
    pub fn clear_selection(&mut self) -> bool {
        self.set_selection(None)
    }

    fn flush_deferred_prunes(&mut self) {
        if self.deferred_prunes.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.deferred_prunes);
        for (base, (stride, keep)) in pending {
            if self.list_has_selection(base, stride) {
                self.deferred_prunes.insert(base, (stride, keep));
                continue;
            }
            let list_end = base.saturating_add(stride);
            match keep {
                Some(keep_items) if keep_items.start < keep_items.end => {
                    self.remove_text_range(base..keep_items.start, true);
                    self.remove_text_range(keep_items.end..list_end, true);
                }
                _ => self.remove_text_range(base..list_end, true),
            }
        }
    }
}

fn clamp_index(layout: &TextLayout, position: Point<Pixels>) -> usize {
    match layout.index_for_position(position) {
        Ok(ix) | Err(ix) => ix.min(layout.len()),
    }
}

fn floor_boundary(text: &str, mut ix: usize) -> usize {
    ix = ix.min(text.len());
    while !text.is_char_boundary(ix) {
        ix -= 1;
    }
    ix
}

/// Hands out block keys while one transcript item renders.
pub struct SelCtx {
    pub state: SharedSelection,
    item: usize,
    seq: usize,
}

impl SelCtx {
    pub fn new(state: SharedSelection, item: usize) -> Self {
        // The item is re-rendering; drop text cached from its last render
        // (only its own blocks: the root renders item 0 every frame).
        {
            let mut st = state.borrow_mut();
            while let Some(key) = st.texts.range((item, 0)..(item + 1, 0)).next().map(|(&k, _)| k) {
                st.texts.remove(&key);
            }
        }
        SelCtx { state, item, seq: 0 }
    }

    /// The key the next selectable text gets.
    pub fn next_key(&self) -> BlockKey {
        (self.item, self.seq)
    }

    /// Make plain text selectable (styled by the inherited text style).
    pub fn text(&mut self, text: impl Into<SharedString>) -> Selectable {
        let text = text.into();
        let styled = StyledText::new(text.clone());
        self.styled(text, styled)
    }

    /// Make a prepared `StyledText` selectable.
    pub fn styled(&mut self, text: SharedString, styled: StyledText) -> Selectable {
        let layout = styled.layout().clone();
        self.wrap(text, layout, styled.into_any_element())
    }

    /// Wrap an element that renders `layout` (e.g. an `InteractiveText`).
    pub fn wrap(
        &mut self,
        text: SharedString,
        layout: TextLayout,
        inner: AnyElement,
    ) -> Selectable {
        let key = (self.item, self.seq);
        self.seq += 1;
        self.state.borrow_mut().texts.insert(key, text.clone());
        Selectable {
            key,
            text,
            layout,
            inner,
            state: self.state.clone(),
            icons: Vec::new(),
            chips: Vec::new(),
            code: Vec::new(),
            pad: None,
        }
    }
}

/// An icon drawn over a run of the text (one wide space, say), which holds
/// its place in the line.
pub struct InlineIcon {
    /// Byte range of the text it covers.
    pub range: Range<usize>,
    /// The icon's asset path (`Icon::path`).
    pub path: SharedString,
    pub color: Hsla,
}

pub struct Selectable {
    key: BlockKey,
    text: SharedString,
    layout: TextLayout,
    inner: AnyElement,
    state: SharedSelection,
    icons: Vec<InlineIcon>,
    chips: Vec<Range<usize>>,
    /// Inline code: a box behind each of these byte ranges.
    code: Vec<Range<usize>>,
    /// Room around the text that's part of it: a press there selects from
    /// the nearest character (`padded`).
    pad: Option<Edges<DefiniteLength>>,
}

impl Selectable {
    /// `pad` around the text, as part of it: a press anywhere in that box (a
    /// code block's margin, beside a short line when the box is as wide as
    /// what it's in) selects from the nearest character instead of missing.
    pub fn padded(mut self, pad: Edges<DefiniteLength>) -> Self {
        self.pad = Some(pad);
        self
    }

    /// Draw `icons` over the text, once it's laid out.
    pub fn with_icons(mut self, icons: Vec<InlineIcon>) -> Self {
        self.icons = icons;
        self
    }

    /// Draw a pill behind each of these byte ranges of the text, like the
    /// composer's chips.
    pub fn with_chips(mut self, chips: Vec<Range<usize>>) -> Self {
        self.chips = chips;
        self
    }

    /// Draw inline code's box behind each of these byte ranges. It's
    /// painted here, under the selection, rather than as a text run's
    /// background, which would cover the selection.
    pub fn with_code(mut self, code: Vec<Range<usize>>) -> Self {
        self.code = code;
        self
    }
}

impl Element for Selectable {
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
        let inner = self.inner.request_layout(window, cx);
        let Some(pad) = self.pad else { return (inner, ()) };
        let style = Style { padding: pad, ..Style::default() };
        (window.request_layout(style, [inner], cx), ())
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
        self.inner.prepaint(window, cx);
        let shown = bounds.intersect(&window.content_mask().bounds);
        self.state.borrow_mut().frame.push(Entry {
            key: self.key,
            layout: self.layout.clone(),
            bounds,
            shown,
        });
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
        // The text's own box, inside any padding.
        let bounds = self.layout.bounds();
        let line_height = self.layout.line_height();
        for code in &self.code {
            for (top, left, right) in rows(&self.layout, &self.text, bounds, code) {
                let rect = Bounds::from_corners(point(left, top), point(right, top + line_height));
                window.paint_quad(fill(rect, theme::surface_raised()));
            }
        }
        for chip in &self.chips {
            for (top, left, right) in rows(&self.layout, &self.text, bounds, chip) {
                let pill = Bounds::from_corners(
                    point(left - CHIP_PAD_X, top + px(1.)),
                    point(right + CHIP_PAD_X, top + line_height - px(1.)),
                );
                window.paint_quad(fill(pill, theme::accent_soft()).corner_radii(CHIP_RADIUS));
            }
        }
        let range = self.state.borrow().range_in(self.key, self.layout.len());
        if let Some(range) = range {
            paint_highlight(&self.layout, bounds, range, window);
        }
        self.inner.paint(window, cx);
        paint_icons(&self.layout, &self.icons, window, cx);
    }
}

/// `(top, left, right)` of each line `range` covers, from where each
/// character starts and where the last one ends. A wrapped line starts at
/// the text's left edge, as the selection highlight does.
fn rows(
    layout: &TextLayout,
    text: &str,
    bounds: Bounds<Pixels>,
    range: &Range<usize>,
) -> Vec<(Pixels, Pixels, Pixels)> {
    let Some(slice) = text.get(range.clone()) else { return Vec::new() };
    let (Some(start), Some(end)) =
        (layout.position_for_index(range.start), layout.position_for_index(range.end))
    else {
        return Vec::new();
    };
    // On one line (the usual case), its ends are enough; walking every
    // character costs a pass over the line's glyphs each.
    if start.y == end.y {
        return if end.x > start.x { vec![(start.y, start.x, end.x)] } else { Vec::new() };
    }
    let mut rows: Vec<(Pixels, Pixels, Pixels)> = Vec::new();
    let offsets =
        slice.char_indices().map(|(i, _)| range.start + i).chain(std::iter::once(range.end));
    for offset in offsets {
        let Some(p) = layout.position_for_index(offset) else { continue };
        match rows.last_mut() {
            Some((top, left, right)) if *top == p.y => {
                *left = (*left).min(p.x);
                *right = (*right).max(p.x);
            }
            // Wrapped: this line starts at the text's left edge.
            Some(_) => rows.push((p.y, bounds.left(), p.x)),
            None => rows.push((p.y, p.x, p.x)),
        }
    }
    rows.retain(|(_, left, right)| right > left);
    rows
}

/// Each icon centered on the text it covers, at most 70% of a line tall.
fn paint_icons(layout: &TextLayout, icons: &[InlineIcon], window: &mut Window, cx: &App) {
    let line_height = layout.line_height();
    for icon in icons {
        let Some(start) = layout.position_for_index(icon.range.start) else {
            continue;
        };
        // The room it has, unless the line wraps inside it.
        let room = layout
            .position_for_index(icon.range.end)
            .filter(|end| end.y == start.y && end.x > start.x)
            .map_or(line_height, |end| end.x - start.x);
        let side = (line_height * 0.7).min(room);
        let origin = point(start.x + (room - side) / 2., start.y + (line_height - side) / 2.);
        let bounds = Bounds::new(origin, size(side, side));
        if let Err(err) = window.paint_svg(
            bounds,
            icon.path.clone(),
            None,
            TransformationMatrix::unit(),
            icon.color,
            cx,
        ) {
            log!("[markdown] icon {}: {err}", icon.path);
        }
    }
}

fn paint_highlight(
    layout: &TextLayout,
    bounds: Bounds<Pixels>,
    range: Range<usize>,
    window: &mut Window,
) {
    let line_height = layout.line_height();
    let (Some(start), Some(end)) =
        (layout.position_for_index(range.start), layout.position_for_index(range.end))
    else {
        return;
    };
    let color = theme::selection();
    let row = |top: Pixels, left: Pixels, right: Pixels| {
        fill(
            Bounds::from_corners(
                point(left, top),
                point(right.max(left + px(3.)), top + line_height),
            ),
            color,
        )
    };
    if start.y == end.y {
        window.paint_quad(row(start.y, start.x, end.x));
    } else {
        window.paint_quad(row(start.y, start.x, bounds.right()));
        let mut y = start.y + line_height;
        while y < end.y {
            window.paint_quad(row(y, bounds.left(), bounds.right()));
            y += line_height;
        }
        window.paint_quad(row(end.y, bounds.left(), end.x));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(texts: &[(BlockKey, &str)]) -> SelectionState {
        let mut s = SelectionState::default();
        for (k, t) in texts {
            s.texts.insert(*k, SharedString::from(t.to_string()));
        }
        s
    }

    #[test]
    fn rendering_an_item_again_forgets_only_its_own_text() {
        let state = Rc::new(RefCell::new(state_with(&[
            ((0, 0), "a"),
            ((0, 1), "b"),
            ((1, 0), "c"),
            ((2, 0), "d"),
            ((2, 3), "e"),
        ])));
        let _ = SelCtx::new(state.clone(), 2);
        let keys: Vec<BlockKey> = state.borrow().texts.keys().copied().collect();
        assert_eq!(keys, [(0, 0), (0, 1), (1, 0)]);
        let _ = SelCtx::new(state.clone(), 0);
        let keys: Vec<BlockKey> = state.borrow().texts.keys().copied().collect();
        assert_eq!(keys, [(1, 0)]);
    }

    #[test]
    fn copies_across_blocks_in_document_order() {
        let mut s =
            state_with(&[((0, 0), "hello world"), ((1, 0), "second"), ((1, 1), "third block")]);
        s.selection = Some(Selection {
            anchor: SelPoint { key: (1, 1), offset: 5 },
            head: SelPoint { key: (0, 0), offset: 6 },
        });
        assert_eq!(s.selected_text().as_deref(), Some("world\nsecond\nthird"));
        assert_eq!(s.range_in((1, 0), 6), Some(0..6));
        assert_eq!(s.range_in((0, 0), 11), Some(6..11));
    }

    #[test]
    fn word_and_block_selection() {
        let s = state_with(&[((2, 0), "fn add(a, b)")]);
        let at = SelPoint { key: (2, 0), offset: 4 };
        let w = s.word_at(at);
        assert_eq!((w.anchor.offset, w.head.offset), (3, 6));
        let b = s.block_at(at);
        assert_eq!((b.anchor.offset, b.head.offset), (0, 12));
    }

    #[test]
    fn prune_outside_preserves_active_selection_and_releases_on_clear() {
        const BASE: usize = 1_000_000;
        const STRIDE: usize = 1_000_000;
        let mut s = SelectionState::default();
        for row in 0..50 {
            s.texts.insert((BASE + row + 1, 0), SharedString::from(format!("row-{row}")));
        }
        // Select across rows 5..=7, then scroll far away to rows 40..50.
        s.set_selection(Some(Selection {
            anchor: SelPoint { key: (BASE + 6, 0), offset: 0 },
            head: SelPoint { key: (BASE + 8, 0), offset: 5 },
        }));
        s.prune_outside(BASE, STRIDE, 40..50);

        // While selection is active in this list, its texts stay intact so
        // Copy and shift-click/drag extension keep every row.
        assert_eq!(s.texts.len(), 50);
        assert_eq!(s.selected_text().as_deref(), Some("row-5\nrow-6\nrow-7"));

        // Clearing selection flushes the deferred prune, keeping rows 40..50.
        assert!(s.clear_selection());
        assert_eq!(s.texts.len(), 10);
        assert!(!s.texts.contains_key(&(BASE + 6, 0)));
    }

    #[test]
    fn shift_click_over_scrolled_off_rows_keeps_all_intermediate_text() {
        const BASE: usize = 1_000_000;
        const STRIDE: usize = 1_000_000;
        let mut s = SelectionState::default();
        for row in 0..=200 {
            s.texts.insert((BASE + row + 1, 0), SharedString::from(format!("row-{row}")));
        }
        // Place a caret (empty selection) in row 5.
        let anchor = SelPoint { key: (BASE + 6, 0), offset: 0 };
        s.set_selection(Some(Selection { anchor, head: anchor }));

        // Scroll down through several windows to row 200; deferred_prunes stays bounded.
        for start in (0..=180).step_by(20) {
            s.prune_outside(BASE, STRIDE, start..(start + 21).min(201));
        }
        assert_eq!(s.deferred_prunes.len(), 1);

        // Shift-click row 200: every row 5..=200 must be copied.
        s.set_selection(Some(Selection {
            anchor,
            head: SelPoint { key: (BASE + 201, 0), offset: "row-200".len() },
        }));
        let expected: String = (5..=200).map(|r| format!("row-{r}")).collect::<Vec<_>>().join("\n");
        assert_eq!(s.selected_text().as_deref(), Some(expected.as_str()));

        // Clearing selection prunes off-screen rows outside the latest window (180..201).
        assert!(s.clear_selection());
        assert_eq!(s.texts.len(), 21);
        assert!(!s.texts.contains_key(&(BASE + 6, 0)));
        assert!(s.texts.contains_key(&(BASE + 201, 0)));
    }

    #[test]
    fn prune_list_drops_texts_tables_and_copy_open_while_preserving_selection() {
        const STRIDE: usize = 1_000_000;
        let base_a = STRIDE;
        let base_b = 2 * STRIDE;
        let mut s = SelectionState::default();
        s.texts.insert((base_a + 1, 0), SharedString::from("thread-a-row-0"));
        s.texts.insert((base_a + 2, 0), SharedString::from("thread-a-row-1"));
        s.texts.insert((base_b + 1, 0), SharedString::from("thread-b-row-0"));
        s.tables.insert((base_a + 1, 0), (42, TableSort { column: 0, descending: false }));
        s.tables.insert((base_b + 1, 0), (99, TableSort { column: 1, descending: true }));
        s.copy_open = Some(((base_a + 1, 0), 42));

        // Active selection in list A protects its texts during drop.
        s.set_selection(Some(Selection {
            anchor: SelPoint { key: (base_a + 1, 0), offset: 0 },
            head: SelPoint { key: (base_a + 1, 0), offset: 8 },
        }));
        s.prune_list(base_a, STRIDE);

        assert_eq!(s.selected_text().as_deref(), Some("thread-a"));
        assert!(s.texts.contains_key(&(base_b + 1, 0)));
        assert!(!s.tables.contains_key(&(base_a + 1, 0)));
        assert!(s.tables.contains_key(&(base_b + 1, 0)));
        assert_eq!(s.copy_open, None);

        // Once selection clears, all of list A's deferred texts are released.
        s.clear_selection();
        assert_eq!(s.texts.len(), 1);
        assert!(s.texts.contains_key(&(base_b + 1, 0)));
    }
}
