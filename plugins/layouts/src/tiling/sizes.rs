//! Pane sizes: Equalize and Flip split, and the sidebar's column. The
//! resize keys are in `resize`.

use super::*;

impl Tiling {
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
        self.added = None;
        let changed = self.root.equalize();
        if changed {
            self.scroll_all_current_tabs_into_view();
        }
        changed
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
        self.resize = None;
        self.added = None;
        self.scroll_all_current_tabs_into_view();
        true
    }

    /// ⌘B: hide the sidebar pane, or bring it back on the left at the width
    /// it had. In focus mode, where it's out of sight with the rest, it
    /// leaves focus mode with the sidebar shown.
    pub fn toggle_sidebar(&mut self) {
        if std::mem::take(&mut self.focus_mode) {
            if self.showing(SIDEBAR).is_none() {
                self.dock_sidebar();
            } else {
                self.scroll_all_current_tabs_into_view();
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
