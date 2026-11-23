//! Pane sizes: the resize keys, Equalize and Flip split, and the sidebar's column.

use super::*;

/// The boundary a resize key moved, flashed for a moment: between children
/// `boundary` and `boundary + 1` of split `split`. `generation` matches the
/// timer that ends it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Flash {
    pub(super) split: u32,
    pub(super) boundary: usize,
    pub(super) generation: u32,
}

/// How long the moved boundary stays lit.
pub(super) const FLASH_MS: u32 = 450;

/// How much of the window a resize key moves a boundary by.
pub const RESIZE_STEP: f32 = 0.04;

/// The smallest share of the window a resize key leaves a tile.
pub(super) const MIN_SHARE: f32 = 0.06;

impl Tiling {
    /// ⌃⌘ + arrow: move one of the focused pane's boundaries in the
    /// arrow's direction by `step` of the window. The boundary on the
    /// arrow's side if there's one (the pane grows that way), else the
    /// opposite one (the window's edge is on the arrow's side, so the pane
    /// shrinks). Either is the one in the innermost split along that axis
    /// with a neighbour there: the boundary drawn next to the pane. Neither
    /// tile beside it goes below `MIN_SHARE` of the window. Lights up the
    /// boundary it moved (see [`Tiling::flash_timer`]); returns whether a
    /// size changed.
    pub fn move_boundary(&mut self, dir: Dir, step: f32) -> bool {
        let (axis, backward) = dir.axis();
        let pane = self.focused();
        let mut splits = Vec::new();
        self.root.splits_along(pane, axis, 1., &mut splits);
        let on_side = |a: &Along, backward: bool| if backward { a.ix > 0 } else { a.ix + 1 < a.len };
        // The boundary's index: between children `b` and `b + 1`.
        let (along, b) = match splits.iter().rev().find(|a| on_side(a, backward)) {
            Some(a) => (a, if backward { a.ix - 1 } else { a.ix }),
            None => match splits.iter().rev().find(|a| on_side(a, !backward)) {
                Some(a) => (a, if backward { a.ix } else { a.ix - 1 }),
                None => return false,
            },
        };
        let (split, span) = (along.split, along.span);
        let Some(sizes) = self.root.sizes_mut(split).filter(|_| span > 0.) else {
            return false;
        };
        let (by, min) = (if backward { -step } else { step } / span, MIN_SHARE / span);
        let pair = sizes[b] + sizes[b + 1];
        // Never past the minimum, nor further past it if it's there already.
        let before = (sizes[b] + by).clamp(min.min(sizes[b]), (pair - min).max(sizes[b]));
        if (before - sizes[b]).abs() < 1e-6 {
            return false;
        }
        sizes[b] = before;
        sizes[b + 1] = pair - before;
        let generation = self.flash.map_or(0, |f| f.generation.wrapping_add(1));
        self.flash = Some(Flash { split, boundary: b, generation });
        true
    }

    /// The timer that puts out the lit boundary, to start after
    /// [`Tiling::move_boundary`] moved one: how long, and its token.
    pub fn flash_timer(&self) -> Option<(u32, String)> {
        self.flash.map(|f| (FLASH_MS, format!("tile-flash:{}", f.generation)))
    }

    /// Put back the sizes `before` had, if the tree has its shape again.
    pub(super) fn restore_sizes(&mut self, before: &[Node]) {
        let now = self.shape();
        let same = now.len() == before.len()
            && now.iter().zip(before).all(|(a, b)| match (a, b) {
                (Node::Pane(a), Node::Pane(b)) => a == b,
                (Node::Split(a, x), Node::Split(b, y)) => a == b && x.len() == y.len(),
                _ => false,
            });
        if same {
            for node in before {
                if let Node::Split(id, sizes) = node {
                    self.root.set_sizes(*id, sizes);
                }
            }
        }
    }

    /// Layout: Equalize pane sizes: in every split, panes side by side (or
    /// stacked) get the same room, counting nested panes: a column holding
    /// two side by side gets twice the width of one holding one. The
    /// sidebar keeps its width. Returns whether a size changed.
    pub fn equalize(&mut self) -> bool {
        self.flash = None;
        self.added = None;
        self.root.equalize()
    }

    /// Pane: Flip split: the panes beside the focused one (in its split)
    /// go stacked if they were side by side, and side by side if they were
    /// stacked. The sidebar stays docked on the left. Returns whether the
    /// tree changed.
    pub fn flip_split(&mut self) -> bool {
        let pane = self.command_pane();
        if !self.root.flip_around(pane, &mut self.next_id) {
            return false;
        }
        self.root.simplify();
        self.flash = None;
        self.added = None;
        true
    }

    /// ⌘B: hide the sidebar pane, or bring it back on the left at the width
    /// it had. In focus mode, where it's out of sight with the rest, it
    /// leaves focus mode with the sidebar shown.
    pub fn toggle_sidebar(&mut self) {
        if std::mem::take(&mut self.focus_mode) {
            if self.showing(SIDEBAR).is_none() {
                self.dock_sidebar();
            }
            return;
        }
        if let Some(id) = self.showing(SIDEBAR) {
            if self.pane_count() > 1 {
                self.sidebar_share = self.root.extent(id).map(|(w, _)| w);
                self.close(id);
            }
            return;
        }
        self.dock_sidebar();
    }

    /// The sidebar's width share, if it's shown as the leftmost column.
    pub fn sidebar_width(&self) -> Option<f32> {
        let id = self.showing(SIDEBAR)?;
        self.root.extent(id).map(|(w, _)| w)
    }

    /// Make the sidebar look like another workspace's (the sidebar is
    /// shared): hidden if `share` is none, else shown at that width share.
    pub fn match_sidebar(&mut self, share: Option<f32>) {
        match (self.showing(SIDEBAR), share) {
            (Some(id), None) => {
                if self.pane_count() > 1 {
                    self.sidebar_share = self.root.extent(id).map(|(w, _)| w);
                    self.close(id);
                }
            }
            (None, Some(share)) => {
                self.sidebar_share = Some(share);
                self.dock_sidebar();
            }
            (Some(id), Some(share)) => {
                // Docked on the left of the root: take its width.
                if let Tile::Split { axis: Axis::Horizontal, sizes, children, .. } = &mut self.root
                    && matches!(children.first(), Some(Tile::Pane(p)) if p.id == id)
                    && (sizes[0] - share).abs() > 1e-3
                    && share > 0.05
                    && share < 0.6
                {
                    let rest: f32 = sizes[1..].iter().sum();
                    let scale = if rest > 0. { (1. - share) / rest } else { 0. };
                    for size in &mut sizes[1..] {
                        *size *= scale;
                    }
                    sizes[0] = share;
                }
            }
            (None, None) => {}
        }
        self.added = None;
    }

    /// Put the sidebar back on the left, at the width it had.
    pub(super) fn dock_sidebar(&mut self) {
        let pane = Pane::new(self.next_id, SIDEBAR);
        self.next_id += 1;
        let share = self.sidebar_share.filter(|s| *s > 0.05 && *s < 0.6).unwrap_or(SIDEBAR_SHARE);
        self.add(pane, |root, pane, next_id| {
            dock(root, pane, Axis::Horizontal, true, share, next_id);
            true
        });
    }
}
