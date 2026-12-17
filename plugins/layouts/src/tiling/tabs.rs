//! Pane tabs: showing, cycling, opening, closing and dropping them.

use super::*;

/// The scrolling container of pane `pane`'s tab strip, for `scroll_to_child`.
pub(super) fn tab_strip_scroll_id(pane: u32) -> String {
    format!("tab-strip-scroll-{pane}")
}

/// The filter input of pane `pane`'s tab-list (overflow) menu.
pub(super) fn tab_list_input(pane: u32) -> String {
    format!("tab-list-{pane}")
}

impl Tiling {
    /// Scroll target for `pane`'s current tab, if it has a tab strip.
    pub(super) fn tab_strip_scroll_target(&self, pane: u32) -> Option<(String, u32)> {
        let p = self.root.pane(pane)?;
        (p.tab_count() > 1).then(|| {
            (tab_strip_scroll_id(pane), u32::try_from(p.current_tab()).unwrap_or(u32::MAX))
        })
    }

    /// Scroll `pane`'s tab strip so its current tab is in view (when it has one).
    pub(super) fn scroll_current_tab_into_view(&self, pane: u32) {
        let Some((id, ix)) = self.tab_strip_scroll_target(pane) else { return };
        #[cfg(target_arch = "wasm32")]
        host::scroll_to_child(&id, ix);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (id, ix);
    }

    /// Scroll every multi-tab pane's strip in this tiling to its current tab
    /// (called on load and workspace switch, never during `render`).
    pub fn scroll_all_current_tabs_into_view(&self) {
        for id in self.pane_ids() {
            self.scroll_current_tab_into_view(id);
        }
    }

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
        self.tab_list = None;
        self.query = None;
        self.confirm_close = None;
        let focused = self.focus_pane(pane);
        self.after_tab_change(pane, &show);
        switched || focused
    }

    /// Pane `pane` shows another tab now (`show`): it becomes the active
    /// thread if it's one, gets the keyboard, and scrolls its tab into view.
    pub(super) fn after_tab_change(&mut self, pane: u32, show: &str) {
        self.scroll_current_tab_into_view(pane);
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
        self.close_tab_with(pane, ix, true)
    }

    /// [`Self::close_tab`]; `ask`: ask first when it's the last tab of a
    /// file with unsaved changes.
    pub(super) fn close_tab_with(&mut self, pane: u32, ix: usize, ask: bool) -> bool {
        let Some(p) = self.root.pane(pane) else { return false };
        if p.tab_count() < 2 {
            return ix == 0 && self.request_close_with(pane, ask);
        }
        let shown = ix == p.current_tab();
        if ask && self.asks_unsaved(pane, ix) {
            return false;
        }
        self.forget_redo();
        if !self.close_tab_undoably(pane, ix) {
            return false;
        }
        if self.root.pane(pane).is_none_or(|p| p.tab_count() < 2)
            && self.tab_list.as_ref().is_some_and(|(id, _)| *id == pane)
        {
            self.tab_list = None;
        }
        let show = self.root.pane(pane).map(|p| p.show.clone()).unwrap_or_default();
        if shown {
            self.focus(pane);
            self.after_tab_change(pane, &show);
        } else {
            self.scroll_current_tab_into_view(pane);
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
        self.tab_list = None;
        self.focus(pane);
        self.scroll_current_tab_into_view(pane);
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
        self.tab_list = None;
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
        let pane = if self.root.pane(pane).is_none() {
            self.restore_minimised_pane(pane, None)?
        } else {
            pane
        };
        self.root.pane_mut(pane)?.add_tab(reference);
        self.focus(pane);
        self.scroll_current_tab_into_view(pane);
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
        self.tab_list = None;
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

    // ---- Overflow tab list menu ---------------------------------------------

    /// Whether pane `pane`'s tab-list menu is open.
    pub(super) fn tab_list_open(&self, pane: u32) -> bool {
        self.tab_list.as_ref().is_some_and(|(id, m)| *id == pane && m.is_open())
    }

    /// The open tab-list menu for `pane`, if it's open.
    pub(super) fn tab_list_menu_state(&self, pane: u32) -> Option<&ui::FilterMenu> {
        self.tab_list.as_ref().and_then(|(id, m)| (*id == pane && m.is_open()).then_some(m))
    }

    /// Open (or close) pane `pane`'s tab-list menu, highlighting its current tab.
    pub fn toggle_tab_list(&mut self, pane: u32) {
        if self.tab_list_open(pane) {
            self.close_tab_list();
            return;
        }
        let Some(p) = self.root.pane(pane).filter(|p| p.tab_count() > 1) else {
            return;
        };
        let current = p.current_tab();
        self.menu = None;
        self.tab_menu = None;
        self.confirm_close = None;
        self.focus_pane(pane);
        let mut menu = ui::FilterMenu::new();
        menu.open(tab_list_input(pane), current);
        self.tab_list = Some((pane, menu));
    }

    /// ⌥⌘T (Pane: List tabs…): open or close the tab-list menu on the pane
    /// commands act on (when it has more than one tab).
    pub fn open_tab_list(&mut self) {
        let pane = self.command_pane();
        self.toggle_tab_list(pane);
    }

    /// Close the tab-list menu and return keyboard focus to the pane.
    pub(super) fn close_tab_list(&mut self) {
        if let Some((pane, mut menu)) = self.tab_list.take() {
            menu.close();
            self.give_keyboard(pane);
        }
    }

    /// Consume any pending focus-on-open for the tab-list filter input (called
    /// from `&mut self` `Plugin::render` before drawing).
    pub fn take_tab_list_focus(&mut self) {
        if let Some((_, menu)) = &mut self.tab_list {
            menu.take_focus();
        }
    }

    /// Handle `UiEvent::InputChanged` if it belongs to the tab-list filter.
    pub(super) fn tab_list_input_changed(&mut self, state: &InputState) -> bool {
        self.tab_list.as_mut().is_some_and(|(_, menu)| menu.on_input_changed(state))
    }

    /// Handle `UiEvent::InputKey` if it belongs to the tab-list filter.
    /// Returns `None` if `state` isn't that filter; else whether the tree changed.
    pub(super) fn tab_list_key(&mut self, state: &InputState, key: &str) -> Option<bool> {
        let (pane, query) = {
            let (pane, menu) = self.tab_list.as_ref()?;
            if !menu.is_open() || menu.filter_id() != state.id {
                return None;
            }
            (*pane, menu.query().to_owned())
        };
        let matched = self.tab_list_matching_indices(pane, &query);
        let action = self.tab_list.as_mut()?.1.on_key(state, key, matched.len());
        Some(match action {
            ui::FilterAction::Submit(row) => {
                if let Some(&ix) = matched.get(row) {
                    self.show_tab(pane, ix)
                } else {
                    self.close_tab_list();
                    false
                }
            }
            ui::FilterAction::Close => {
                self.close_tab_list();
                false
            }
            _ => false,
        })
    }

    /// Strip indices of `pane`'s tabs matching `query`. When `query` is empty,
    /// returns all tabs with no host calls.
    fn tab_list_matching_indices(&self, pane: u32, query: &str) -> Vec<usize> {
        let Some(p) = self.root.pane(pane) else { return Vec::new() };
        let q = query.trim();
        if q.is_empty() {
            return (0..p.tab_count()).collect();
        }
        let catalog = host::catalog();
        let catalog_index = CatalogIndex::new(&catalog);
        let computers = OnceCell::new();
        let titles = super::render::ComputerTitles::read(p.tab_shows());
        tab_list_rows_with(
            p,
            q,
            |show| super::render::title_of_with_panel(&catalog_index, show, |r| titles.get(r)),
            |show| {
                hal_sdk::remote::pane_server(show).and_then(|_| {
                    let computers = computers.get_or_init(hal_sdk::remote::Computers::read);
                    let (s, _) = computers.of(show)?;
                    Some(computers.name(&s.id).unwrap_or(&s.name).to_owned())
                })
            },
        )
        .into_iter()
        .map(|row| row.ix)
        .collect()
    }
}

/// One row of a pane's tab-list (overflow) menu, shared between rendering and
/// keyboard filtering so Enter and arrow counts always match what's drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabListRow {
    pub(super) ix: usize,
    pub(super) show: String,
    pub(super) title: String,
    pub(super) detail: Option<String>,
    pub(super) computer: bool,
}

/// Build the filtered rows of `pane`'s tab-list menu. `one_computer` is
/// computed once so computer marks and name matching appear only when tabs
/// span multiple computers (including this Mac).
pub(super) fn tab_list_rows_with(
    pane: &Pane,
    query: &str,
    mut title_for: impl FnMut(&str) -> String,
    mut computer_for: impl FnMut(&str) -> Option<String>,
) -> Vec<TabListRow> {
    let shows = pane.tab_shows();
    let one_computer = shows
        .first()
        .and_then(|s| hal_sdk::remote::pane_server(s))
        .is_some_and(|first| shows.iter().all(|s| hal_sdk::remote::pane_server(s) == Some(first)));
    let q = query.trim();
    let mut rows = Vec::new();
    for (ix, (show, name)) in shows.into_iter().zip(pane.tab_names()).enumerate() {
        let shown = title_for(show);
        let computer = if one_computer { None } else { computer_for(show) };
        if !tab_matches_query(name, &shown, computer.as_deref(), q) {
            continue;
        }
        let (title, detail) = match name {
            Some(name) => (name.to_owned(), Some(shown)),
            None => (shown, None),
        };
        rows.push(TabListRow {
            ix,
            show: show.to_owned(),
            title,
            detail,
            computer: computer.is_some(),
        });
    }
    rows
}

/// Whether a tab matches the tab-list filter `query` (case-insensitive
/// substring against its custom name, shown title, or computer name).
pub(super) fn tab_matches_query(
    name: Option<&str>,
    shown: &str,
    computer: Option<&str>,
    query: &str,
) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    name.is_some_and(|n| n.to_lowercase().contains(&q))
        || shown.to_lowercase().contains(&q)
        || computer.is_some_and(|c| c.to_lowercase().contains(&q))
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
