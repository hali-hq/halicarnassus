//! Undoing closes: ⌘Z reopens the pane or tab closed last, where it was and
//! showing what it did (its tabs and their history too); ⌘⇧Z closes it again.
//!
//! Only what the user closes goes on the history (⌘W, a pane's or a tab's
//! ✕), not what closes for them (an archived thread, another plugin's
//! `close`). Each workspace keeps its own, in memory: a restart forgets it.

use super::*;

/// How many closes each workspace can undo.
const MAX_UNDO: usize = 20;

/// What ⌘Z and ⌘⇧Z go through.
#[derive(Debug, Default)]
pub(super) struct History {
    /// What the user closed, the latest last.
    pub(super) undo: Vec<Closed>,
    /// What ⌘Z reopened, the latest last. A new close forgets it.
    pub(super) redo: Vec<Reopened>,
}

/// Something the user closed.
#[derive(Debug)]
pub(super) enum Closed {
    /// A pane, with the tree as it was just before and the arrangement it
    /// left: while the panes are still arranged so, ⌘Z puts the tree back
    /// as it was, sizes and all.
    Pane { pane: Pane, before: Tile, after: Arrangement },
    /// A pane closed from the minimised bar, with its remembered split anchor.
    Minimised { pane: Pane, anchor: Option<Anchor> },
    /// One of a pane's tabs, its place in the strip, and whether it was the
    /// one shown.
    Tab { pane: u32, ix: usize, shown: bool, tab: Tab },
}

/// Something ⌘Z reopened, for ⌘⇧Z to close again.
#[derive(Debug)]
pub(super) enum Reopened {
    Pane(u32),
    /// A tab of `pane`, found by what it shows (other tabs may have moved).
    Tab {
        pane: u32,
        show: String,
    },
}

impl History {
    pub(super) fn push(&mut self, closed: Closed) {
        self.undo.push(closed);
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }
}

impl Tiling {
    /// The user closed something: what ⌘Z reopened can't be closed again
    /// with ⌘⇧Z any more.
    pub(super) fn forget_redo(&mut self) {
        self.history.redo.clear();
    }

    /// Close pane `pane` (never the last), remembering it for ⌘Z. Returns
    /// whether it closed.
    pub(super) fn close_undoably(&mut self, pane: u32) -> bool {
        if self.pane_count() <= 1 {
            return false;
        }
        let Some(closed) = self.root.pane(pane).cloned() else {
            return false;
        };
        crate::closing::note(self.pane_references(pane));
        let before = self.root.clone();
        self.close(pane);
        self.history.push(Closed::Pane { pane: closed, before, after: self.root.arrangement() });
        true
    }

    /// Close tab `ix` of `pane` (never its last), remembering it for ⌘Z.
    /// Returns whether it closed.
    pub(super) fn close_tab_undoably(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane_mut(pane).filter(|p| p.tab_count() > 1) else {
            return false;
        };
        let shown = ix == p.current_tab();
        let Some(tab) = p.tab_at(ix) else {
            return false;
        };
        let tab_refs = std::iter::once(&tab.show).chain(&tab.back).chain(&tab.forward);
        crate::closing::note(tab_refs.cloned());
        p.close_tab(ix);
        self.history.push(Closed::Tab { pane, ix, shown, tab });
        true
    }

    /// ⌘Z: reopen what was closed last and focus it. Returns the pane it's
    /// in, or `None` if there's nothing to reopen.
    pub(super) fn reopen(&mut self) -> Option<u32> {
        let closed = self.history.undo.pop()?;
        let (pane, reopened) = match closed {
            Closed::Pane { pane, before, after } => {
                let id = self.put_back(pane, before, &after);
                (id, Reopened::Pane(id))
            }
            Closed::Minimised { pane, anchor } => {
                let id = self.put_back_minimised(pane, None, None, anchor);
                (id, Reopened::Pane(id))
            }
            Closed::Tab { pane, ix, shown, tab } => match self.root.pane_mut(pane) {
                Some(p) => {
                    let show = tab.show.clone();
                    p.insert_tab(ix, tab, shown);
                    (pane, Reopened::Tab { pane, show })
                }
                // Its pane is gone: it comes back as a pane of its own.
                None => {
                    let mut p = Pane::new(self.next_id, "");
                    self.next_id += 1;
                    p.put_shown(tab);
                    let id = p.id;
                    let id = self.put_beside_command_pane(p).unwrap_or(id);
                    (id, Reopened::Pane(id))
                }
            },
        };
        self.history.redo.push(reopened);
        self.menu = None;
        self.confirm_close = None;
        self.focus(pane);
        Some(pane)
    }

    /// Put a closed pane back. While the panes are arranged as the close
    /// left them, the tree goes back to `before` (each pane showing what it
    /// does now); otherwise the pane goes beside the one it was next to, else
    /// beside the pane commands act on. Returns its id.
    fn put_back(&mut self, mut pane: Pane, before: Tile, after: &Arrangement) -> u32 {
        let old = pane.id;
        if self.has_pane(old) {
            pane.id = self.next_id;
            self.next_id += 1;
        } else if self.root.arrangement() == *after {
            let mut tree = before;
            tree.refill(&self.root, &pane);
            self.root = tree;
            self.added = None;
            self.drop_ghost();
            return pane.id;
        }
        let id = pane.id;
        match before.neighbour(old).filter(|(n, ..)| self.root.pane(*n).is_some()) {
            // It's in the tree, so the pane goes in.
            Some((neighbour, axis, first)) => {
                self.add_beside(neighbour, pane, axis, first);
                id
            }
            None => self.put_beside_command_pane(pane).unwrap_or(id),
        }
    }

    /// Add `pane` after the pane commands act on, along its longer side.
    /// Returns its id, if it went in.
    pub(super) fn put_beside_command_pane(&mut self, pane: Pane) -> Option<u32> {
        let target = self.command_pane();
        let id = pane.id;
        self.add_beside(target, pane, self.longer_side(target), false).then_some(id)
    }

    /// ⌘⇧Z: close again what ⌘Z reopened last (skipping what's gone since).
    /// Returns the pane to focus and whether the tab it shows changed (so
    /// it should get the keyboard), or `None` if nothing closed.
    pub(super) fn reclose(&mut self) -> Option<(u32, bool)> {
        while let Some(reopened) = self.history.redo.pop() {
            match reopened {
                Reopened::Pane(pane) => {
                    if self.close_undoably(pane) {
                        return Some((self.focused, false));
                    }
                }
                Reopened::Tab { pane, show } => {
                    let Some(p) = self.root.pane(pane) else {
                        continue;
                    };
                    let Some(ix) = p.tab_showing(&show) else {
                        continue;
                    };
                    if p.tab_count() > 1 {
                        let shown = ix == p.current_tab();
                        self.close_tab_undoably(pane, ix);
                        return Some((pane, shown));
                    }
                    // The pane's last tab now: the pane closes.
                    if self.close_undoably(pane) {
                        return Some((self.focused, false));
                    }
                }
            }
        }
        None
    }

    /// ⌘Z: reopen what was closed last. Returns whether anything did.
    pub fn undo_close(&mut self) -> bool {
        let Some(pane) = self.reopen() else {
            return false;
        };
        let show = self.root.pane(pane).map(|p| p.show.clone()).unwrap_or_default();
        self.after_tab_change(pane, &show);
        true
    }

    /// ⌘⇧Z: close again what ⌘Z reopened last. Returns whether anything
    /// closed.
    pub fn redo_close(&mut self) -> bool {
        let Some((pane, shown)) = self.reclose() else {
            return false;
        };
        if shown {
            let show = self.root.pane(pane).map(|p| p.show.clone()).unwrap_or_default();
            self.after_tab_change(pane, &show);
        }
        true
    }
}

impl Tile {
    /// Put `current`'s panes in place of this tree's ones with the same ids,
    /// and `closed` in its own place.
    pub(super) fn refill(&mut self, current: &Tile, closed: &Pane) {
        match self {
            Tile::Pane(p) if p.id == closed.id => *p = closed.clone(),
            Tile::Pane(p) => {
                if let Some(now) = current.pane(p.id) {
                    *p = now.clone();
                }
            }
            Tile::Split { children, .. } => {
                children.iter_mut().for_each(|c| c.refill(current, closed))
            }
        }
    }

    /// The pane right next to pane `pane` in its split, the axis of that
    /// split, and whether `pane` comes before it: for [`Tile::insert`] to put
    /// `pane` back there.
    pub(super) fn neighbour(&self, pane: u32) -> Option<(u32, Axis, bool)> {
        let Tile::Split { axis, children, .. } = self else {
            return None;
        };
        let Some(ix) = children.iter().position(|c| matches!(c, Tile::Pane(p) if p.id == pane))
        else {
            return children.iter().find_map(|c| c.neighbour(pane));
        };
        let mut ids = Vec::new();
        if ix > 0 {
            // The one before it, at the edge they share.
            children[ix - 1].pane_ids(&mut ids);
            ids.last().map(|id| (*id, *axis, false))
        } else {
            children.get(1)?.pane_ids(&mut ids);
            ids.first().map(|id| (*id, *axis, true))
        }
    }
}

impl Pane {
    /// Tab `ix` (in strip order), as it is.
    pub(super) fn tab_at(&self, ix: usize) -> Option<Tab> {
        if ix == self.at {
            return Some(Tab {
                show: self.show.clone(),
                back: self.back.clone(),
                forward: self.forward.clone(),
                name: self.name.clone(),
            });
        }
        self.tabs.get(if ix < self.at { ix } else { ix - 1 }).cloned()
    }

    /// Put `tab` at place `ix` in the strip (the end, if that's past it),
    /// and show it if `show`.
    pub(super) fn insert_tab(&mut self, ix: usize, tab: Tab, show: bool) {
        let ix = ix.min(self.tab_count());
        let mut all = std::mem::take(&mut self.tabs);
        all.insert(self.at, self.take_shown());
        all.insert(ix, tab);
        let at = if show {
            ix
        } else if ix <= self.at {
            self.at + 1
        } else {
            self.at
        };
        let shown = all.remove(at);
        self.put_shown(shown);
        self.tabs = all;
        self.at = at;
    }
}
