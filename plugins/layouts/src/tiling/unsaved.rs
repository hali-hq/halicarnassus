//! Closing the last tab of a file with unsaved changes asks first: Save,
//! Discard or Cancel. Which files have them, and how their saves go, comes
//! from the viewer (`hal_sdk::unsaved`). Undo, and closing a workspace,
//! don't ask: the viewer keeps the changes and says so.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use hal_sdk::unsaved::{self, Draft};

use super::*;

thread_local! {
    /// The files with unsaved changes, by path, as the viewer last said.
    static DRAFTS: RefCell<BTreeMap<String, Draft>> = RefCell::default();
    /// What the card asked the viewer to do (tests have no host).
    #[cfg(test)]
    pub(super) static ASKED: RefCell<Vec<(String, String)>> = RefCell::default();
}

/// Read the files with unsaved changes again (the channel changed).
pub fn refresh() {
    set(unsaved::all());
}

pub(super) fn set(drafts: BTreeMap<String, Draft>) {
    DRAFTS.with(|d| *d.borrow_mut() = drafts);
}

/// The file with unsaved changes a tab showing `show` edits, and how it
/// is: `file:<path>`, or with a line (`file:<path>:12`).
pub(super) fn draft_of(show: &str) -> Option<(String, Draft)> {
    let id = file_id(show)?;
    DRAFTS.with(|d| {
        let drafts = d.borrow();
        drafts.iter().find(|(path, _)| edits(&id, path)).map(|(p, d)| (p.clone(), d.clone()))
    })
}

/// The dot on a tab whose file has unsaved changes.
pub(super) fn dot() -> El {
    div().flex_none().size(6.).rounded(3.).bg("accent").tooltip("Unsaved changes")
}

/// A tab showing `show` edits a file with unsaved changes (its dot).
pub(super) fn has_draft(show: &str) -> bool {
    file_id(show).is_some_and(|id| DRAFTS.with(|d| d.borrow().keys().any(|path| edits(&id, path))))
}

fn file_id(show: &str) -> Option<String> {
    Some(Ref::parse(show)?.id_of(Ref::FILE)?.to_owned())
}

/// A `file:` id names `path`, maybe with a line after it, as the viewer
/// reads it (a file may have `:2` in its name).
fn edits(id: &str, path: &str) -> bool {
    id == path || Ref::file_location(id).0 == path
}

/// Whether tab reference `show` edits file `path`.
pub(super) fn edits_path(show: &str, path: &str) -> bool {
    file_id(show).is_some_and(|id| edits(&id, path))
}

/// Ask the viewer to `save` or `discard` `path`'s changes.
fn ask_viewer(method: &str, path: &str) {
    #[cfg(not(test))]
    host::call_plugin(unsaved::VIEWER, method, &[path.to_owned()]);
    #[cfg(test)]
    ASKED.with(|a| a.borrow_mut().push((method.to_owned(), path.to_owned())));
}

/// The card asking about a tab's unsaved changes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Unsaved {
    pub(super) pane: u32,
    /// What the tab shows.
    pub(super) show: String,
    /// The file, as the viewer names it.
    pub(super) path: String,
    pub(super) phase: Phase,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Phase {
    Asking,
    /// Saving: done once the viewer has had more than `tries` saves asked.
    Saving {
        tries: u64,
    },
    Discarding,
    /// The save failed, for this reason.
    Failed(String),
}

impl Tiling {
    /// Whether another tab in this workspace (visible or minimised) or in
    /// another workspace (`elsewhere`) edits the same unsaved file as
    /// `(pane, ix)` showing `show`.
    pub(super) fn other_tab_edits_same_draft(&self, pane: u32, ix: usize, path: &str) -> bool {
        let mut others: Vec<String> = Vec::new();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            let shows = p.tab_shows().into_iter().enumerate();
            others.extend(shows.filter(|(i, _)| (id, *i) != (pane, ix)).map(|(_, s)| s.to_owned()));
        }
        for m in &self.minimised {
            let shows = m.pane.tab_shows().into_iter().enumerate();
            others.extend(
                shows.filter(|(i, _)| (m.pane.id, *i) != (pane, ix)).map(|(_, s)| s.to_owned()),
            );
        }
        others.iter().chain(&self.elsewhere).filter_map(|s| file_id(s)).any(|id| edits(&id, path))
    }

    /// Closing tab `ix` of `pane` would close the last tab of a file with
    /// unsaved changes: ask instead, and return true.
    pub(super) fn asks_unsaved(&mut self, pane: u32, ix: usize) -> bool {
        let Some(show) =
            self.root.pane(pane).and_then(|p| p.tab_shows().get(ix).map(|s| (*s).to_owned()))
        else {
            return false;
        };
        let Some((path, _)) = draft_of(&show) else { return false };
        if self.other_tab_edits_same_draft(pane, ix, &path) {
            return false;
        }
        self.menu = None;
        self.tab_menu = None;
        self.confirm_close = None;
        self.unsaved = Some(Unsaved { pane, show, path, phase: Phase::Asking });
        true
    }

    /// The card's buttons: `unsaved-cancel`, `unsaved-discard` or
    /// `unsaved-save`. Nothing closes yet: `unsaved_changed` does that.
    pub(super) fn unsaved_action(&mut self, name: &str) {
        let Some(card) = self.unsaved.as_mut() else { return };
        match name {
            "unsaved-discard" => {
                ask_viewer("discard", &card.path);
                card.phase = Phase::Discarding;
            }
            "unsaved-save" => {
                let tries = draft_of(&card.show).map_or(0, |(_, d)| d.tries);
                ask_viewer("save", &card.path);
                card.phase = Phase::Saving { tries };
            }
            _ => self.unsaved = None,
        }
    }

    /// The viewer's files changed: once the card's file has no unsaved
    /// changes after Save or Discard, its tab closes; a save that failed
    /// says why. Returns whether the tree changed.
    pub fn unsaved_changed(&mut self) -> bool {
        // A tab edited for the first time is kept (`preview_in_tab`), as
        // long as a tab shows it.
        let mut shown = BTreeSet::new();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            shown.extend(p.tab_shows().into_iter().map(str::to_owned));
        }
        for m in &self.minimised {
            shown.extend(m.pane.tab_shows().into_iter().map(str::to_owned));
        }
        let kept: BTreeSet<String> =
            shown.into_iter().filter(|s| self.kept.contains(s) || has_draft(s)).collect();
        let changed = kept != self.kept;
        self.kept = kept;
        self.card_changed() || changed
    }

    /// The card's file after the viewer's files changed: see
    /// [`Self::unsaved_changed`].
    fn card_changed(&mut self) -> bool {
        let Some(card) = self.unsaved.as_mut() else { return false };
        let now = draft_of(&card.show).filter(|(path, _)| *path == card.path).map(|(_, d)| d);
        match (&card.phase, now) {
            (Phase::Saving { .. } | Phase::Discarding, None) => {
                let card = self.unsaved.take();
                card.is_some_and(|card| self.close_asked(card.pane, &card.show))
            }
            // Saved some other way while it asked: nothing to ask about.
            (_, None) => {
                self.unsaved = None;
                false
            }
            (Phase::Saving { tries }, Some(draft)) if draft.tries > *tries && !draft.saving => {
                card.phase = match (draft.error, draft.changed) {
                    (Some(error), _) => Phase::Failed(format!("Couldn't save: {error}")),
                    (None, Some(change)) => Phase::Failed(format!(
                        "It {} on disk: open it to keep your text or reload.",
                        match change {
                            DiskChange::Changed => "changed",
                            DiskChange::Deleted => "was deleted",
                        }
                    )),
                    // Typed into while it saved: still unsaved.
                    (None, None) => Phase::Asking,
                };
                false
            }
            _ => false,
        }
    }

    /// The card, under `pane`'s header, if it asks about one of its tabs.
    pub(super) fn unsaved_card(&self, pane: u32) -> Option<El> {
        let card = self.unsaved.as_ref().filter(|c| c.pane == pane)?;
        let name = card.path.rsplit('/').next().unwrap_or(&card.path);
        let (note, decide) = match &card.phase {
            Phase::Asking => (None, true),
            Phase::Saving { .. } => (Some(("Saving…".to_owned(), "text-muted")), false),
            Phase::Discarding => (Some(("Discarding…".to_owned(), "text-muted")), false),
            Phase::Failed(why) => (Some((why.clone(), "warning")), true),
        };
        let buttons = div()
            .flex_row()
            .justify_end()
            .gap(6.)
            .child(ghost_button("Cancel").on_click("unsaved-cancel"))
            .when(decide, |d| {
                d.child(
                    ghost_button("Discard")
                        .text_color("danger")
                        .hover(|s| s.bg("danger-soft").text_color("danger"))
                        .on_click("unsaved-discard"),
                )
                .child(primary_button("Save").on_click("unsaved-save"))
            });
        let card = ui::menu_frame(OverlayAnchor::BelowRight, "unsaved-cancel")
            .id(format!("tile-unsaved-{pane}"))
            .w(300.)
            .p(12.)
            .gap(10.)
            .child(
                text(format!("“{name}” has unsaved changes."))
                    .text_sm()
                    .medium()
                    .text_color("text"),
            )
            .when_some(note, |d, (note, color)| d.child(text(note).text_xs().text_color(color)))
            .child(buttons);
        // Hung from the right end of a line under the header.
        let anchor = div().relative().child(card);
        Some(div().relative().flex_none().h(0.).flex_row().justify_end().pr(8.).child(anchor))
    }

    /// Close the tab showing `show` in `pane` without asking.
    fn close_asked(&mut self, pane: u32, show: &str) -> bool {
        let Some(ix) = self.root.pane(pane).and_then(|p| p.tab_showing(show)) else {
            return false;
        };
        self.close_tab_with(pane, ix, false)
    }
}
