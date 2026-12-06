//! `hand-over [slot, reference, view]` (`docs/design/remote-workspaces.md`,
//! section 2): a context-following panel in a workspace tagged with a
//! paired computer's project asks for its pane to show that computer's
//! equivalent. The layout, not the plugin, picks the destination
//! (`hal_sdk::remote::hand_over_destination`), from the tag of the
//! workspace whose tree holds the pane, and swaps it in place.

use hal_sdk::host::{CatalogItem, ExtensionRef, ViewEntry};
use hal_sdk::remote;

use super::Workspaces;

/// What a paired computer offers a workspace about one of its projects:
/// its panels (an error says why none) and its pane picker's entries.
pub type Offers = (Result<Vec<ExtensionRef>, String>, Vec<CatalogItem>);

/// Whether `plugin`'s view `view`, the one asking, is what draws
/// `reference` in `pane` on this device, as the window's views say
/// (`host::views()`): only the plugin that really shows it there may hand
/// the pane over. Another plugin that happens to own the kind on the other
/// computer, or that names a pane it isn't in, may not. The view must sit
/// in this layout's own slot: a slot's name is only its parent's, so a view
/// embedded in another panel under the same name (`pane-3`) isn't that
/// pane, even when the pane shows the same reference.
pub fn shown_by(views: &[ViewEntry], view: u64, pane: u32, reference: &str, plugin: &str) -> bool {
    let layout =
        views.iter().find(|v| v.parent.is_none() && v.slot == "layout" && v.plugin == crate::ID);
    let asking = views.iter().find(|v| v.id == view);
    let (Some(layout), Some(v)) = (layout, asking) else { return false };
    v.parent == Some(layout.id)
        && v.plugin == plugin
        && v.reference == reference
        && crate::parse_pane_slot(&v.slot).ok() == Some(pane)
}

impl Workspaces {
    /// `plugin`'s pane `pane`, showing `reference` (in front or in a hidden
    /// tab), shows the paired computer's equivalent instead, if:
    /// - the workspace whose tree holds `pane` is tagged with a project on
    ///   a computer `paired` says is still paired (an untagged workspace, or
    ///   one tagged with this device's project or a forgotten computer's, is
    ///   left alone);
    /// - that computer offers an exact equivalent (`offers`, asked with the
    ///   tag, as `host::computer_panels`/`computer_entries`);
    /// - the pane still shows `reference`: an answer for a pane that moved
    ///   on is dropped.
    ///
    /// The focus, the workspace on screen and the tabs in front stay as
    /// they are, and `reference` is left out of the pane's Back and Forward.
    /// Returns whether the tree changed, else why not, for the log.
    pub fn hand_over(
        &mut self,
        pane: u32,
        reference: &str,
        plugin: &str,
        paired: impl Fn(&str) -> bool,
        offers: impl FnOnce(&str) -> Offers,
    ) -> Result<(), Refused> {
        let Some(ws) = self.list.iter_mut().find(|ws| ws.tiling.has_pane(pane)) else {
            return Err(Refused::MovedOn);
        };
        let Some(tag) = ws.project.as_deref() else { return Err(Refused::Untagged) };
        if remote::tagged_server(Some(tag), paired).is_none() {
            return Err(Refused::NotPaired);
        }
        let (panels, entries) = offers(tag);
        // Why it lists nothing (offline, older) is the panel's to say.
        let Ok(panels) = panels else { return Err(Refused::Unlisted) };
        let destination = remote::hand_over_destination(plugin, reference, &panels, &entries)
            .ok_or(Refused::NotOffered)?;
        if ws.tiling.hand_over_in_pane(pane, reference, &destination.reference) {
            Ok(())
        } else {
            Err(Refused::MovedOn)
        }
    }
}

/// Why [`Workspaces::hand_over`] left a pane as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The pane is gone, or shows something else now.
    MovedOn,
    /// Its workspace isn't tagged with another computer's project.
    Untagged,
    /// It's tagged with a computer that isn't paired (any more).
    NotPaired,
    /// That computer hasn't listed what it offers (offline, older).
    Unlisted,
    /// That computer offers no exact equivalent.
    NotOffered,
}

impl Refused {
    /// Why, as the log says it.
    pub fn why(self) -> &'static str {
        match self {
            Self::MovedOn => "the pane moved on",
            Self::Untagged => "its workspace isn't about another computer's project",
            Self::NotPaired => "its workspace's computer isn't paired",
            Self::Unlisted => "that computer hasn't listed its panels",
            Self::NotOffered => "that computer offers no equivalent",
        }
    }
}

#[cfg(test)]
mod tests {
    use hal_sdk::CatalogEntry;

    use super::super::{SPAN, Workspace};
    use super::*;
    use crate::tiling::{How, Tiling};

    const TAG: &str = "remote:b1:/w/app";
    const FILES: &str = "panel:hal.files/files";
    const CHANGES: &str = "hal.changes.pane:new";

    fn theirs(inner: &str) -> String {
        format!("remote:b1:{inner}#ctx={{\"project\":\"/w/app\"}}")
    }

    fn offers(tag: &str) -> Offers {
        assert_eq!(tag, TAG, "asked with the workspace's own tag");
        let panel = ExtensionRef {
            plugin: "hal.files".into(),
            plugin_name: "Files".into(),
            panel: theirs(FILES),
            title: "Files".into(),
            icon: "folder".into(),
            summary: String::new(),
            order: 0,
        };
        let entry = |inner: &str| CatalogItem {
            plugin: "hal.changes".into(),
            entry: CatalogEntry { reference: theirs(inner), ..Default::default() },
        };
        (Ok(vec![panel]), vec![entry("hal.changes.pane:/w/app"), entry(CHANGES)])
    }

    /// Two workspaces: the first tagged with `TAG`, the second with `other`;
    /// each shows `shown` in a pane. Returns them and those panes.
    fn two(shown: &str, other: Option<&str>) -> (Workspaces, u32, u32) {
        let mut w = Workspaces::default();
        w.list.push(Workspace::new(1, Tiling::for_workspace(SPAN, None)));
        w.list[0].project = Some(TAG.into());
        w.list[1].project = other.map(str::to_owned);
        let a = w.list[0].tiling.put(shown, How::Beside, None).expect("placed");
        let b = w.list[1].tiling.put(shown, How::Beside, None).expect("placed");
        (w, a, b)
    }

    #[test]
    fn a_tagged_workspaces_panel_and_launcher_become_their_exact_equivalents() {
        let (mut w, a, _) = two(FILES, None);
        assert_eq!(w.hand_over(a, FILES, "hal.files", |_| true, offers), Ok(()));
        assert!(w.list[0].tiling.shows(&theirs(FILES)));
        assert!(!w.list[0].tiling.shows(FILES));

        let (mut w, a, _) = two(CHANGES, None);
        assert_eq!(w.hand_over(a, CHANGES, "hal.changes", |_| true, offers), Ok(()));
        // The launcher, not the checkout open there already.
        assert!(w.list[0].tiling.shows(&theirs(CHANGES)));
    }

    #[test]
    fn untagged_local_and_forgotten_workspaces_keep_their_panes() {
        // The pane in the second workspace: untagged, then tagged locally.
        for other in [None, Some("/Users/me/app")] {
            let (mut w, _, b) = two(FILES, other);
            assert!(w.hand_over(b, FILES, "hal.files", |_| true, |_| unreachable!()).is_err());
            assert!(w.list[1].tiling.shows(FILES));
        }
        // A forgotten computer's tag routes nowhere.
        let (mut w, a, _) = two(FILES, None);
        assert_eq!(
            w.hand_over(a, FILES, "hal.files", |_| false, |_| unreachable!()),
            Err(Refused::NotPaired)
        );
        assert!(w.list[0].tiling.shows(FILES));
    }

    #[test]
    fn nothing_matching_another_plugin_or_an_offline_computer_changes_nothing() {
        let (mut w, a, _) = two(FILES, None);
        // Another plugin can't hand over Files.
        assert_eq!(
            w.hand_over(a, FILES, "hal.changes", |_| true, offers),
            Err(Refused::NotOffered)
        );
        // Offline before its first catalog: nothing to go to yet.
        let offline = |_: &str| (Err("Ada's MacBook Pro is offline.".to_owned()), vec![]);
        assert_eq!(w.hand_over(a, FILES, "hal.files", |_| true, offline), Err(Refused::Unlisted));
        // Not offered there.
        let none = |_: &str| (Ok(vec![]), vec![]);
        assert_eq!(w.hand_over(a, FILES, "hal.files", |_| true, none), Err(Refused::NotOffered));
        assert!(w.list[0].tiling.shows(FILES));
    }

    fn view(plugin: &str, slot: &str, reference: &str) -> ViewEntry {
        ViewEntry {
            id: 9,
            plugin: plugin.into(),
            surface: "pane".into(),
            reference: reference.into(),
            props: String::new(),
            parent: Some(1),
            slot: slot.into(),
        }
    }

    /// The tiling layout's own view, id 1.
    fn layout() -> ViewEntry {
        ViewEntry {
            id: 1,
            plugin: crate::ID.into(),
            surface: "tiling".into(),
            reference: String::new(),
            props: String::new(),
            parent: None,
            slot: "layout".into(),
        }
    }

    #[test]
    fn only_the_plugin_drawing_the_pane_here_may_hand_it_over() {
        let views = [layout(), view("hal.changes", "hal.layouts/pane-3", CHANGES)];
        assert!(shown_by(&views, 9, 3, CHANGES, "hal.changes"));
        // Another plugin claiming the kind (it owns it on the other
        // computer, say) isn't what draws it here.
        assert!(!shown_by(&views, 9, 3, CHANGES, "acme.changes"));
        // Not that pane, not what it shows, or not that view.
        assert!(!shown_by(&views, 9, 4, CHANGES, "hal.changes"));
        assert!(!shown_by(&views, 9, 3, "hal.changes.pane:follow", "hal.changes"));
        assert!(!shown_by(&views, 8, 3, CHANGES, "hal.changes"));
        // No layout view known: nothing is the layout's pane.
        assert!(!shown_by(&views[1..], 9, 3, CHANGES, "hal.changes"));
    }

    #[test]
    fn a_view_nested_under_a_panes_slot_name_isnt_that_pane() {
        // Pane 3 is a Files pinned to a folder (view 4). A Files following
        // the workspace, embedded in another panel (view 5) in a slot of
        // the same name, shows the same reference.
        let mut real = view("hal.files", "pane-3", FILES);
        real.id = 4;
        let mut host_panel = view("acme.board", "pane-4", "panel:acme.board/board");
        host_panel.id = 5;
        let mut nested = view("hal.files", "pane-3", FILES);
        nested.id = 6;
        nested.parent = Some(5);
        let views = [layout(), real, host_panel, nested];
        // The nested view asking can't hand pane 3 over…
        assert!(!shown_by(&views, 6, 3, FILES, "hal.files"));
        // …only the pane's own view can.
        assert!(shown_by(&views, 4, 3, FILES, "hal.files"));
    }

    #[test]
    fn retagging_leaves_a_resolved_local_changes_pane_alone() {
        // A workspace about this device's project: its Changes launcher
        // resolved to the project's checkout, then to a thread's.
        for resolved in ["hal.changes.pane:/Users/me/app", "hal.changes.pane:thread:t1"] {
            let (mut w, a, _) = two(resolved, None);
            w.list[0].project = Some("/Users/me/app".into());
            // Retagged with B's project (decided: it stays, marked as this
            // device's; only launchers and `follow` hand over).
            w.list[0].project = Some(TAG.into());
            assert_eq!(
                w.hand_over(a, resolved, "hal.changes", |_| true, offers),
                Err(Refused::NotOffered),
                "{resolved}"
            );
            assert!(w.list[0].tiling.shows(resolved));
            assert!(!w.list[0].tiling.shows(&theirs(CHANGES)));
        }
    }

    #[test]
    fn a_pinned_checkout_stays_on_this_device() {
        let pinned = "hal.changes.pane:/Users/me/app";
        let (mut w, a, _) = two(pinned, None);
        assert_eq!(
            w.hand_over(a, pinned, "hal.changes", |_| true, offers),
            Err(Refused::NotOffered)
        );
        assert!(w.list[0].tiling.shows(pinned));
    }

    #[test]
    fn a_pane_that_moved_on_or_went_is_left_alone_and_the_focus_stays() {
        let (mut w, a, _) = two(FILES, None);
        let active = w.active;
        w.list[0].tiling.put("thread:t1", How::Replace, Some(a)).expect("placed");
        assert_eq!(w.hand_over(a, FILES, "hal.files", |_| true, offers), Err(Refused::MovedOn));
        assert_eq!(
            w.hand_over(a + 1000, FILES, "hal.files", |_| true, offers),
            Err(Refused::MovedOn)
        );
        w.list[0].tiling.put(FILES, How::Replace, Some(a)).expect("placed");
        let focused_now = w.list[0].tiling.command_pane();
        assert_eq!(w.hand_over(a, FILES, "hal.files", |_| true, offers), Ok(()));
        assert_eq!(w.active, active);
        assert_eq!(w.list[0].tiling.command_pane(), focused_now);
    }
}
