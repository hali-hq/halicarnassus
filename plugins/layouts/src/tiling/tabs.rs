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
        if let Some(thread) = show.strip_prefix("thread:").filter(|t| !t.is_empty())
            && host::active_thread().as_deref() != Some(thread)
        {
            host::select_thread(thread);
        }
        focus_view_soon(pane);
    }

    /// Close tab `ix` of `pane` (the pane itself if it's the last). What it
    /// showed goes on running. Returns whether anything closed.
    pub fn close_tab(&mut self, pane: u32, ix: usize) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        if p.tab_count() < 2 {
            return ix == 0 && self.request_close(pane);
        }
        let shown = ix == p.current_tab();
        p.close_tab(ix);
        let show = p.show.clone();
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

    pub(super) fn new_tab_in(&mut self, pane: u32) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.add_tab("");
        self.menu = None;
        self.focus(pane);
        self.start_picking(pane);
        true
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
        let Some(p) = self.root.pane_mut(pane) else { return Err(format!("There's no pane-{pane} here.")) };
        match p.tab_showing(reference) {
            Some(ix) => {
                p.switch_tab(ix);
            }
            None if p.show.is_empty() => p.navigate(reference),
            None => p.add_tab(reference),
        }
        Ok(pane)
    }

    /// A reference dropped on `pane`'s tab strip: a new tab showing it, at
    /// strip place `ix` (the end if none).
    pub(super) fn drop_tab(&mut self, pane: u32, reference: &str, ix: Option<usize>) -> bool {
        if Ref::parse(reference).is_none() {
            return false;
        }
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.add_tab(reference);
        let to = ix.unwrap_or(usize::MAX).min(p.tab_count() - 1);
        p.move_tab(p.current_tab(), to);
        self.focus(pane);
        self.after_tab_change(pane, reference);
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
