//! Pane tabs: showing, cycling, opening, closing and dropping them.

use super::*;

impl Tiling {
    /// A tab that isn't shown but shows `reference`: its pane and place.
    pub(super) fn hidden_tab_showing(&self, reference: &str) -> Option<(u32, usize)> {
        self.pane_ids().into_iter().find_map(|id| {
            let p = self.root.pane(id)?;
            let ix = p.tab_showing(reference)?;
            (ix != p.current_tab()).then_some((id, ix))
        })
    }

    /// Bring a tab that shows `reference` to the front of its pane, and focus
    /// that pane. Returns the pane.
    pub(super) fn reveal_hidden_tab(&mut self, reference: &str) -> Option<u32> {
        let (id, ix) = self.hidden_tab_showing(reference)?;
        self.root.pane_mut(id)?.switch_tab(ix);
        self.focus(id);
        Some(id)
    }

    /// Show tab `ix` of `pane` and give it the keyboard (its picker if it
    /// shows nothing yet). Returns whether anything changed.
    pub fn show_tab(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        let switched = p.switch_tab(ix);
        let show = p.show.clone();
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
        let focused = self.focus_pane(pane);
        self.after_tab_change(pane, &show);
        switched || focused
    }

    /// Pane `pane` shows another tab now (`show`): it becomes the active
    /// thread if it's one, and gets the keyboard.
    pub(super) fn after_tab_change(&mut self, pane: u32, show: &str) {
        if show.is_empty() {
            self.start_picking(pane);
            return;
        }
        select_thread_of(show);
        focus_view_soon(pane);
    }

    /// Close tab `ix` of `pane` (the pane itself if it's the last). What it
    /// showed goes on running, and ⌘Z reopens it. Returns whether anything
    /// closed.
    pub fn close_tab(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane(pane) else { return false };
        if p.tab_count() < 2 {
            return ix == 0 && self.request_close(pane);
        }
        let shown = ix == p.current_tab();
        self.forget_redo();
        if !self.close_tab_undoably(pane, ix) {
            return false;
        }
        let show = self.root.pane(pane).map(|p| p.show.clone()).unwrap_or_default();
        if shown {
            self.focus(pane);
            self.after_tab_change(pane, &show);
        }
        true
    }

    /// ⌘T: a new tab in the pane the commands act on, asking what to show.
    pub fn new_tab(&mut self) {
        let pane = self.command_pane();
        self.new_tab_in(pane);
    }

    /// A new tab at the end of `pane`'s strip (⌘T, the strip's +), asking
    /// what to show.
    pub(super) fn new_tab_in(&mut self, pane: u32) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.add_last_tab("");
        self.menu = None;
        self.focus(pane);
        self.start_picking(pane);
        true
    }

    /// ⌘1…⌘9, ⌘0: show tab `ix` (from 0) of the pane commands act on.
    /// Does nothing if that pane has no such tab or already shows it.
    pub fn switch_tab(&mut self, ix: usize) -> bool {
        let Some((pane, show)) = self.select_tab(ix) else {
            return false;
        };
        self.after_tab_change(pane, &show);
        true
    }

    /// [`Tiling::switch_tab`]'s change to the tree, without the host calls.
    pub(super) fn select_tab(&mut self, ix: usize) -> Option<(u32, String)> {
        let pane = self.command_pane();
        let p = self.root.pane_mut(pane)?;
        if !p.switch_tab(ix) {
            return None;
        }
        let show = p.show.clone();
        self.menu = None;
        self.tab_menu = None;
        self.query = None;
        self.confirm_close = None;
        self.focus_pane(pane);
        Some((pane, show))
    }

    /// ⌃Tab / ⌃⇧Tab: the next (or previous) tab of the pane the commands
    /// act on, wrapping around.
    pub fn cycle_tab(&mut self, forward: bool) -> bool {
        let pane = self.command_pane();
        let Some(p) = self.root.pane(pane) else { return false };
        let n = p.tab_count();
        if n < 2 {
            return false;
        }
        let ix = if forward { (p.current_tab() + 1) % n } else { (p.current_tab() + n - 1) % n };
        self.show_tab(pane, ix)
    }

    /// `open-in-tab` (the sidebar's ⌘⇧-click, `hal open --tab`): show
    /// `reference` in a new tab of the pane `open` would use. If a tab there
    /// shows it already, that one comes to the front. Returns whether the
    /// tree changed.
    pub fn open_in_tab(&mut self, reference: &str) -> bool {
        if reference == SIDEBAR
            && let Some((_, changed)) = self.raise_sidebar()
        {
            return changed;
        }
        let Some(pane) = self.target_pane() else { return self.open(reference, Placement::Beside) };
        let Some(p) = self.root.pane_mut(pane) else { return false };
        match p.tab_showing(reference) {
            Some(ix) => {
                p.switch_tab(ix);
            }
            None if p.show.is_empty() => p.navigate(reference),
            None => p.add_tab(reference),
        }
        self.focus(pane);
        self.after_tab_change(pane, reference);
        true
    }

    /// `reference` in a new tab of `pane` (the tab that shows it already
    /// comes to the front; an empty pane just shows it).
    pub(super) fn put_in_tab(&mut self, pane: u32, reference: &str) -> Result<u32, String> {
        let Some(p) = self.root.pane_mut(pane) else {
            return Err(format!("There's no pane-{pane} here."));
        };
        match p.tab_showing(reference) {
            Some(ix) => {
                p.switch_tab(ix);
            }
            None if p.show.is_empty() => p.navigate(reference),
            None => p.add_tab(reference),
        }
        Ok(pane)
    }

    /// Add the unshown child beside the ancestor's tabs, even if the selected
    /// tab in this pane is a picker.
    pub(crate) fn tab_with_ancestor(&mut self, pane: u32, reference: &str) -> Option<u32> {
        self.root.pane_mut(pane)?.add_tab(reference);
        self.focus(pane);
        Some(pane)
    }

    /// A reference dropped on `pane`'s tab strip, or its header when it has
    /// no strip: a new tab showing it, at strip place `ix` (the end if none).
    /// A tab that shows it already comes to the front instead, and a pane
    /// that shows nothing yet just shows it.
    pub(super) fn drop_tab(&mut self, pane: u32, reference: &str, ix: Option<usize>) -> bool {
        if Ref::parse(reference).is_none() {
            return false;
        }
        if reference == SIDEBAR
            && let Some((_, changed)) = self.raise_sidebar()
        {
            return changed;
        }
        if !self.put_dropped(pane, reference, ix) {
            return false;
        }
        self.focus(pane);
        self.after_tab_change(pane, reference);
        true
    }

    /// [`Tiling::drop_tab`]'s change to the tree, without the host calls.
    pub(super) fn put_dropped(&mut self, pane: u32, reference: &str, ix: Option<usize>) -> bool {
        // The sidebar shows nothing else, so it takes no tab.
        let Some(p) = self.root.pane_mut(pane).filter(|p| !p.holds_sidebar()) else {
            return false;
        };
        match p.tab_showing(reference) {
            Some(at) => {
                p.switch_tab(at);
            }
            // Nothing there yet (a picker, a new thread's composer).
            None if !is_place(&p.show) => p.navigate(reference),
            None => {
                p.add_tab(reference);
                let to = ix.unwrap_or(usize::MAX).min(p.tab_count() - 1);
                p.move_tab(p.current_tab(), to);
            }
        }
        true
    }

    /// Close pane `pane`'s tabs that show `reference`, as long as one tab
    /// is left (closing the pane is the caller's call). Returns whether any
    /// closed.
    ///
    /// Quietly: the pane may be in a workspace that isn't on screen, so the
    /// tab that comes to the front doesn't become the active thread or take
    /// the keyboard.
    pub(super) fn close_tabs_showing(&mut self, pane: u32, reference: &str) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        let mut closed = p.retain_hidden_tabs(|show| show != reference);
        if p.show == reference && p.tab_count() > 1 {
            let at = p.current_tab();
            closed |= p.close_tab(at);
        }
        closed
    }
}

// ---- A tab's menu: its name, closing it ----------------------------------------

/// A tab's open menu (right-click, or Pane: Rename tab for the shown one).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TabMenu {
    pub(super) pane: u32,
    pub(super) ix: usize,
    /// What the tab showed when the menu opened: if the tabs move about
    /// meanwhile, the menu follows it, or closes when it's gone.
    pub(super) show: String,
    /// The highlighted row under the name field (Close tab), `None` for the
    /// field itself.
    pub(super) picked: Option<usize>,
}

/// The rows of a tab's menu, under its name field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabMenuRow {
    Close,
}

/// The field in pane `pane`'s tab menu that names the tab.
pub(super) fn tab_name_input(pane: u32) -> String {
    format!("tab-name-{pane}")
}

impl Tiling {
    /// The tab whose menu is open, as the tabs are now: its pane and place.
    pub(super) fn tab_menu_target(&self) -> Option<(u32, usize)> {
        let menu = self.tab_menu.as_ref()?;
        let p = self.root.pane(menu.pane)?;
        let shows = p.tab_shows();
        if shows.get(menu.ix) == Some(&menu.show.as_str()) {
            return Some((menu.pane, menu.ix));
        }
        Some((menu.pane, p.tab_showing(&menu.show)?))
    }

    /// The rows under a tab menu's name field.
    pub(super) fn tab_menu_rows(&self, pane: u32) -> Vec<TabMenuRow> {
        let tabs = self.root.pane(pane).map_or(0, Pane::tab_count);
        if tabs > 1 { vec![TabMenuRow::Close] } else { Vec::new() }
    }

    /// Open (or close) tab `ix` of `pane`'s menu, with its name field
    /// focused and selected.
    pub fn toggle_tab_menu(&mut self, pane: u32, ix: usize) {
        if self.tab_menu_target() == Some((pane, ix)) {
            self.close_tab_menu();
            return;
        }
        let Some(p) = self.root.pane(pane) else { return };
        let Some(show) = p.tab_shows().get(ix).map(|s| (*s).to_owned()) else { return };
        let name = p.tab_names()[ix].unwrap_or_default().to_owned();
        self.menu = None;
        self.tab_menu = Some(TabMenu { pane, ix, show, picked: None });
        host::set_input_text(&tab_name_input(pane), &name);
        host::set_timer(30, &format!("tab-focus-name:{pane}"));
    }

    /// Pane: Rename tab: the menu of the shown tab of the pane the commands
    /// act on (in its header, when it has only the one tab).
    pub fn rename_tab(&mut self) {
        let pane = self.command_pane();
        let Some(ix) = self.root.pane(pane).map(Pane::current_tab) else { return };
        self.toggle_tab_menu(pane, ix);
    }

    /// Close the tab menu and give the keyboard back to the pane it had.
    pub(super) fn close_tab_menu(&mut self) {
        if self.tab_menu.take().is_some() {
            self.refocus_soon();
        }
    }

    /// Name the tab whose menu is open `text`. Returns whether it changed.
    fn rename_menu_tab(&mut self, text: &str) -> bool {
        let Some((pane, ix)) = self.tab_menu_target() else { return false };
        self.root.pane_mut(pane).is_some_and(|p| p.rename_tab(ix, text))
    }

    /// Row `row` of the tab menu, clicked or picked with Enter. Returns
    /// whether the tree changed.
    pub(super) fn pick_tab_menu(&mut self, row: usize) -> bool {
        let Some((pane, ix)) = self.tab_menu_target() else {
            self.tab_menu = None;
            return false;
        };
        match self.tab_menu_rows(pane).get(row) {
            Some(TabMenuRow::Close) => {
                self.tab_menu = None;
                self.close_tab(pane, ix)
            }
            None => false,
        }
    }

    /// The tab menu's name field changed, or got a key it intercepts
    /// (`key`). `None` if `input` isn't that field; else whether the tree
    /// changed.
    pub(super) fn tab_menu_input(
        &mut self,
        input: &str,
        text: &str,
        key: Option<&str>,
    ) -> Option<bool> {
        let pane = self.tab_menu.as_ref().map(|m| m.pane)?;
        if input != tab_name_input(pane) {
            return None;
        }
        let Some(key) = key else { return Some(self.rename_menu_tab(text)) };
        let rows = self.tab_menu_rows(pane).len();
        let picked = self.tab_menu.as_ref().and_then(|m| m.picked);
        Some(match key {
            "down" | "up" => {
                let picked = match key {
                    "down" if rows > 0 => Some(picked.map_or(0, |p| (p + 1).min(rows - 1))),
                    "down" => None,
                    _ => picked.and_then(|p| p.checked_sub(1)),
                };
                if let Some(menu) = &mut self.tab_menu {
                    menu.picked = picked;
                }
                false
            }
            "enter" => match picked {
                Some(row) => self.pick_tab_menu(row),
                None => {
                    self.close_tab_menu();
                    false
                }
            },
            "escape" => {
                self.close_tab_menu();
                false
            }
            _ => false,
        })
    }
}

/// `<prefix><pane>:<tab>` (a tab's drag payload or drop action).
pub(super) fn pane_and_tab(s: &str, prefix: &str) -> Option<(u32, usize)> {
    let (pane, tab) = s.strip_prefix(prefix)?.split_once(':')?;
    Some((pane.parse().ok()?, tab.parse().ok()?))
}

/// Where a tab dragged from place `from` lands when dropped on the tab at
/// `onto`: before it on its left half, after it on its right half (the
/// places counted with the dragged tab still in the strip).
pub(super) fn drop_place(from: usize, onto: usize, edge: DropEdge) -> usize {
    let after = match edge {
        DropEdge::Right | DropEdge::Bottom => true,
        DropEdge::Left | DropEdge::Top => false,
        DropEdge::Center => from < onto,
    };
    let slot = onto + usize::from(after);
    if slot > from { slot - 1 } else { slot }
}
