//! Minimised panes: tucked into a slim bottom bar per workspace so the
//! remaining panes take up the room, while their threads and terminals keep
//! running offscreen.

use super::*;

/// Registered icon name for the header's minimise button.
pub const MINIMISE_ICON: &str = "hal.layouts/minus";
/// Stroke SVG matching the host's built-in 24×24 icons.
pub const MINIMISE_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/></svg>"#;

/// Height of the bottom bar when a workspace has minimised panes.
pub(super) const MINIMISED_BAR_H: f32 = 36.;

/// Fallback split placement for restoring a minimised pane after the layout
/// changed or across a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    pub(super) neighbour: u32,
    pub(super) axis: Axis,
    pub(super) before: bool,
}

/// A pane minimised to its workspace's bottom bar, with enough of its prior
/// position to return there on restore.
#[derive(Clone, Debug)]
pub struct MinimisedPane {
    pub pane: Pane,
    /// Tree before minimising, for exact in-session restore when `after` (the
    /// remaining tree's shape and sizes) still matches. Not persisted.
    pub(super) before: Option<Tile>,
    pub(super) after: Option<Vec<Node>>,
    /// Neighbouring pane and split side before minimising. Persisted.
    pub(super) anchor: Option<Anchor>,
}

/// Priority order for picking one live status mark across a minimised pane's
/// tabs (same urgency order as workspace tab badges).
fn status_rank(kind: StatusKind) -> u8 {
    match kind {
        StatusKind::Attention | StatusKind::Question | StatusKind::Decision => 0,
        StatusKind::Failed => 1,
        StatusKind::Working => 2,
        StatusKind::Done => 3,
        StatusKind::SubthreadsWorking => 4,
        StatusKind::Waiting => 5,
        StatusKind::Background => 6,
        StatusKind::Info => 7,
    }
}

impl Tiling {
    /// Minimised panes in this workspace, oldest minimised first.
    pub fn minimised_panes(&self) -> &[MinimisedPane] {
        &self.minimised
    }

    /// Whether `pane` can be minimised: it must be visible, must not hold the
    /// sidebar, and must leave at least one other non-sidebar pane visible.
    pub(super) fn can_minimise(&self, pane: u32) -> bool {
        let Some(p) = self.root.pane(pane) else {
            return false;
        };
        if p.holds_sidebar() {
            return false;
        }
        self.pane_ids()
            .into_iter()
            .filter(|&id| id != pane && self.root.pane(id).is_some_and(|o| !o.holds_sidebar()))
            .count()
            > 0
    }

    /// Minimise `pane` without host focus side effects (for tests and callers
    /// that manage focus themselves). Returns whether it was minimised.
    pub(super) fn minimise_pane(&mut self, pane: u32) -> bool {
        if !self.can_minimise(pane) {
            return false;
        }
        let Some(taken) = self.root.pane(pane).cloned() else {
            return false;
        };
        let before = self.root.clone();
        let anchor = before.neighbour(pane).map(|(neighbour, axis, before)| Anchor {
            neighbour,
            axis,
            before,
        });
        self.menu = None;
        if self.confirm_close == Some(pane) {
            self.confirm_close = None;
        }
        if self.query.as_ref().is_some_and(|(id, _)| *id == pane) {
            self.query = None;
        }
        if self.awaiting_thread == Some(pane) {
            self.awaiting_thread = None;
        }
        if self.split_for_thread == Some(pane) {
            self.split_for_thread = None;
        }
        if self.unsaved.as_ref().is_some_and(|u| u.pane == pane) {
            self.unsaved = None;
        }
        self.close(pane);
        self.minimised.push(MinimisedPane {
            pane: taken,
            before: Some(before),
            after: Some(self.shape()),
            anchor,
        });
        true
    }

    /// Minimise `pane` and hand keyboard focus to the remaining focused pane.
    pub fn minimise(&mut self, pane: u32) -> bool {
        if !self.minimise_pane(pane) {
            return false;
        }
        self.refocus_soon();
        true
    }

    /// ⇧⌘M: minimise the pane commands act on.
    pub fn minimise_focused(&mut self) -> bool {
        let pane = self.command_pane();
        self.minimise(pane)
    }

    /// A minimised pane holding a tab showing `reference`: its pane id and tab
    /// index in strip order.
    pub(super) fn minimised_tab_showing(&self, reference: &str) -> Option<(u32, usize)> {
        self.minimised.iter().find_map(|m| m.pane.tab_showing(reference).map(|ix| (m.pane.id, ix)))
    }

    /// Restore the minimised pane containing `reference`, switching to that
    /// tab and focusing the pane (pure tree update, no host focus calls).
    pub(super) fn reveal_minimised(&mut self, reference: &str) -> Option<u32> {
        let (id, ix) = self.minimised_tab_showing(reference)?;
        self.restore_minimised_pane(id, Some(ix))
    }

    /// Restore minimised pane `pane` back into the tiling tree (optionally
    /// switching to tab `switch_to`), focusing it. Pure tree update.
    pub(super) fn restore_minimised_pane(
        &mut self,
        pane: u32,
        switch_to: Option<usize>,
    ) -> Option<u32> {
        let pos = self.minimised.iter().position(|m| m.pane.id == pane)?;
        let mut entry = self.minimised.remove(pos);
        if let Some(ix) = switch_to {
            entry.pane.switch_tab(ix);
        }
        let id =
            self.put_back_minimised(entry.pane, entry.before, entry.after.as_deref(), entry.anchor);
        self.menu = None;
        self.confirm_close = None;
        self.focus(id);
        Some(id)
    }

    /// Put a minimised (or closed-from-minimised) pane back into `self.root`:
    /// exact snapshot when the remaining tree's shape and sizes still match,
    /// else beside its remembered neighbour if still visible, else beside the
    /// command pane.
    pub(super) fn put_back_minimised(
        &mut self,
        mut pane: Pane,
        before: Option<Tile>,
        after: Option<&[Node]>,
        anchor: Option<Anchor>,
    ) -> u32 {
        let old = pane.id;
        if self.has_pane(old) {
            pane.id = self.next_id;
            self.next_id += 1;
        } else if let (Some(before), Some(after)) = (before, after)
            && self.shape() == after
        {
            let mut tree = before;
            tree.refill(&self.root, &pane);
            self.root = tree;
            self.added = None;
            self.drop_ghost();
            return pane.id;
        }
        let id = pane.id;
        if let Some(anchor) = anchor.filter(|a| self.root.pane(a.neighbour).is_some()) {
            self.add_beside(anchor.neighbour, pane, anchor.axis, anchor.before);
            return id;
        }
        self.put_beside_command_pane(pane).unwrap_or(id)
    }

    /// Quietly update a minimised pane for `put` (`How::Tab`, `How::Auto`, or
    /// `How::Replace`) without un-minimising it or stealing focus.
    pub(super) fn put_in_minimised(&mut self, pane: u32, reference: &str, how: How) -> Option<u32> {
        let entry = self.minimised.iter_mut().find(|m| m.pane.id == pane)?;
        match how {
            How::Tab => match entry.pane.tab_showing(reference) {
                Some(ix) => {
                    entry.pane.switch_tab(ix);
                }
                None if entry.pane.show.is_empty() => entry.pane.navigate(reference),
                None => entry.pane.add_tab(reference),
            },
            How::Auto => match entry.pane.tab_showing(reference) {
                Some(ix) => {
                    entry.pane.switch_tab(ix);
                }
                None => entry.pane.navigate(reference),
            },
            How::Replace => entry.pane.navigate(reference),
            How::Beside => return None,
        }
        Some(pane)
    }

    /// A visible neighbour to split beside when `put(..., How::Beside, Some(pane))`
    /// targets a minimised pane: its saved anchor neighbour if still visible.
    pub(super) fn minimised_anchor_neighbour(&self, pane: u32) -> Option<u32> {
        self.minimised
            .iter()
            .find(|m| m.pane.id == pane)
            .and_then(|m| m.anchor)
            .map(|a| a.neighbour)
            .filter(|&n| self.root.pane(n).is_some())
    }

    /// Restore minimised pane `pane`, select its thread if any, and focus it.
    pub fn restore_minimised(&mut self, pane: u32) -> bool {
        let Some(id) = self.restore_minimised_pane(pane, None) else {
            return false;
        };
        let show = self.root.pane(id).map(|p| p.show.clone()).unwrap_or_default();
        self.after_tab_change(id, &show);
        true
    }

    /// Restore the most recently minimised pane in this workspace.
    pub fn restore_last_minimised(&mut self) -> bool {
        let Some(id) = self.minimised.last().map(|m| m.pane.id) else {
            return false;
        };
        self.restore_minimised(id)
    }

    /// Close minimised pane `pane` purely (no unsaved-draft prompt check),
    /// recording it for ⌘Z undo and notifying `closing`.
    pub(super) fn close_minimised_pane(&mut self, pane: u32) -> bool {
        let Some(pos) = self.minimised.iter().position(|m| m.pane.id == pane) else {
            return false;
        };
        let entry = self.minimised.remove(pos);
        let mut refs = Vec::new();
        entry.pane.visit_references(&mut |r| {
            refs.push(r.to_owned());
            true
        });
        crate::closing::note(refs);
        self.forget_redo();
        self.history.push(Closed::Minimised { pane: entry.pane, anchor: entry.anchor });
        true
    }

    /// Close minimised pane `pane` from the bottom bar.
    ///
    /// Guards against accidental data or process loss:
    /// - If any tab holds the sole open copy of a file with unsaved changes,
    ///   restores the pane onto screen and opens the Save/Discard card for
    ///   that tab (closing only that tab if confirmed, leaving any other tabs
    ///   safe on screen).
    /// - If any tab is busy (a running terminal or active turn in the catalog),
    ///   restores the pane onto screen and opens the "Close this pane?" confirm
    ///   card instead of killing it on one click.
    pub fn close_minimised(&mut self, pane: u32) -> bool {
        let catalog = host::catalog();
        self.close_minimised_with(pane, |show| {
            catalog.iter().any(|i| i.entry.reference == show && i.entry.busy)
        })
    }

    /// Pure core of [`Self::close_minimised`], parameterized on whether a tab's
    /// reference is busy so unit tests can exercise both guards without a host.
    pub(super) fn close_minimised_with(
        &mut self,
        pane: u32,
        is_busy: impl Fn(&str) -> bool,
    ) -> bool {
        let unsaved_tab = self.minimised.iter().find(|m| m.pane.id == pane).and_then(|m| {
            m.pane.tab_shows().into_iter().enumerate().find_map(|(ix, show)| {
                let (path, _) = unsaved::draft_of(show)?;
                (!self.other_pane_edits_same_draft(pane, &path)).then_some(ix)
            })
        });
        if let Some(ix) = unsaved_tab
            && let Some(id) = self.restore_minimised_pane(pane, Some(ix))
        {
            self.asks_unsaved(id, ix);
            return true;
        }
        let busy_tab = self.minimised.iter().find(|m| m.pane.id == pane).and_then(|m| {
            m.pane
                .tab_shows()
                .into_iter()
                .enumerate()
                .find_map(|(ix, show)| is_busy(show).then_some(ix))
        });
        if let Some(ix) = busy_tab
            && let Some(id) = self.restore_minimised_pane(pane, Some(ix))
        {
            self.confirm_close = Some(id);
            return true;
        }
        self.close_minimised_pane(pane)
    }

    /// Whether another pane (visible, another minimised pane, or another
    /// workspace) edits the same unsaved file `path` as `pane`.
    fn other_pane_edits_same_draft(&self, pane: u32, path: &str) -> bool {
        let in_root = self.pane_ids().into_iter().filter(|&id| id != pane).any(|id| {
            self.root
                .pane(id)
                .is_some_and(|p| p.tab_shows().into_iter().any(|s| unsaved::edits_path(s, path)))
        });
        let in_other_minimised = self
            .minimised
            .iter()
            .filter(|m| m.pane.id != pane)
            .any(|m| m.pane.tab_shows().into_iter().any(|s| unsaved::edits_path(s, path)));
        let in_elsewhere = self.elsewhere.iter().any(|s| unsaved::edits_path(s, path));
        in_root || in_other_minimised || in_elsewhere
    }

    /// Close tabs showing `reference` inside minimised panes, dropping a
    /// minimised pane if that was its last tab. Returns whether any changed.
    pub(super) fn close_minimised_reference(&mut self, reference: &str) -> bool {
        let mut changed = false;
        let mut keep = Vec::with_capacity(self.minimised.len());
        for mut m in std::mem::take(&mut self.minimised) {
            changed |= m.pane.retain_hidden_tabs(|show| show != reference);
            if m.pane.show == reference {
                changed = true;
                if m.pane.tab_count() > 1 {
                    let at = m.pane.current_tab();
                    m.pane.close_tab(at);
                    keep.push(m);
                }
            } else {
                keep.push(m);
            }
        }
        self.minimised = keep;
        changed
    }

    /// Draw the slim bottom bar for minimised panes. Only called when
    /// `self.minimised` is non-empty (and never in focus mode).
    pub(super) fn minimised_bar(&self, cx: &Ctx) -> El {
        let mut chips = div()
            .id("minimised-bar-scroll")
            .flex_1()
            .min_w_0()
            .flex_row()
            .items_center()
            .gap(6.)
            .scroll_x();
        for entry in &self.minimised {
            chips = chips.child(Self::minimised_chip(&entry.pane, cx));
        }
        div()
            .id("minimised-bar")
            .flex_none()
            .w_full()
            .h(MINIMISED_BAR_H)
            .px(ISLAND_GAP)
            .pb(ISLAND_GAP / 2.)
            .flex_row()
            .items_center()
            .gap(8.)
            .child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .pl(2.)
                    .text_xs()
                    .text_color("text-faint")
                    .child(icon(MINIMISE_ICON).size(11.))
                    .child("Minimised"),
            )
            .child(chips)
    }

    fn minimised_chip(pane: &Pane, cx: &Ctx) -> El {
        let id = pane.id;
        let shows = pane.tab_shows();
        let names = pane.tab_names();
        let active_title = pane.shown_name().map_or_else(|| cx.title(&pane.show), str::to_owned);
        let extra = pane.tab_count().saturating_sub(1);
        let tooltip = if extra > 0 {
            let others: Vec<String> = shows
                .iter()
                .zip(&names)
                .enumerate()
                .filter(|&(ix, _)| ix != pane.current_tab())
                .map(|(_, (show, name))| name.map_or_else(|| cx.title(show), str::to_owned))
                .collect();
            format!("{active_title} (+{extra}: {}) — Click to restore", others.join(", "))
        } else {
            format!("{active_title} — Click to restore")
        };
        // Pick the most urgent live status across all tabs in this pane.
        let best_status = shows
            .iter()
            .filter_map(|&show| cx.status(show).map(|status| (show, status)))
            .min_by_key(|(_, status)| status_rank(status.kind));
        let marks = best_status.map(|(show, status)| cx.tab_marks(show, &status).0);
        let dirty = shows.iter().any(|show| unsaved::has_draft(show));

        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .h(26.)
            .pl(10.)
            .pr(4.)
            .min_w(100.)
            .max_w(220.)
            .rounded(7.)
            .text_sm()
            .border_1()
            .border_color("border")
            .bg("surface-raised")
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .tooltip(tooltip)
            .on_click(action("tile-restore", id))
            .on_middle_click(action("tile-minimised-close", id))
            .when_some(marks, El::child)
            .when(dirty, |d| d.child(unsaved::dot()))
            .child(div().flex_1().min_w_0().truncate().child(active_title))
            .when(extra > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(4.)
                        .py(1.)
                        .rounded(4.)
                        .bg("surface-hover")
                        .text_xs()
                        .text_color("text-muted")
                        .child(format!("+{extra}")),
                )
            })
            .child(
                div()
                    .flex_none()
                    .size(16.)
                    .rounded(4.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip("Close minimised pane")
                    .on_click(action("tile-minimised-close", id))
                    .child(icon("x").size(10.)),
            )
    }
}
