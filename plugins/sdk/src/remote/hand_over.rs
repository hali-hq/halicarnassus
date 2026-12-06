//! A context-following panel in a workspace about another computer's
//! project hands its pane over to that computer's equivalent
//! (`docs/design/remote-workspaces.md`, section 2).
//!
//! A panel that opens on what the workspace is about (`workspace::here()`:
//! Files, Changes, Git history's launcher) can't show a folder that's on
//! another computer. Where it would say [`super::NOT_HERE`] in a workspace
//! tagged with that computer's project, it calls [`hand_over`] instead and
//! shows the reason it returns. The layout picks the destination and swaps
//! the pane in place, never moving the focus; this side only asks, once,
//! and says why it's waiting meanwhile.

use std::cell::RefCell;
use std::collections::HashSet;

use crate::host::{self, CatalogItem, ExtensionRef};
use crate::{FormFactor, Ref, ViewInfo};

/// The layout plugin that swaps the pane.
const LAYOUTS: &str = "hal.layouts";
/// Its method: `hand-over [slot, reference, view]`, from the plugin whose
/// view `view` shows `reference` in that slot (see [`destination`]).
pub const HAND_OVER: &str = "hand-over";

/// Hand-overs asked for already (view, slot, reference, destination): each
/// is asked once. A refused one (the pane moved on) isn't asked again, and
/// a new destination (the catalog arrived) is a new ask.
const ASKED_MAX: usize = 64;

thread_local! {
    static ASKED: RefCell<HashSet<(u64, String, String, String)>> =
        RefCell::new(HashSet::new());
}

/// Another computer's equivalent of a pane ([`destination`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Equivalent {
    /// What to show in its place: a `remote:` reference.
    pub reference: String,
    /// Its title there ("Files").
    pub title: String,
}

/// Another computer's equivalent of `reference`, a pane `plugin` shows
/// here, among what that computer offers a workspace about one of its
/// projects (`host::computer_panels(place, "")` and
/// `host::computer_entries(place)`): its reference there and its title.
///
/// The match is exact, so a hand-over never lands on something else:
/// - a panel (`panel:<plugin>/<panel>`) is the same plugin's same panel;
/// - a launcher (`<kind>:new`) is the entry `plugin` published there with
///   the same reference;
/// - anything else of `plugin`'s that follows the workspace (`<kind>:follow`)
///   is that computer's launcher of the same kind, `<kind>:new`, which opens
///   on what the workspace is about there. Never an item of that kind that's
///   open there already.
///
/// None for another plugin's panel, anything else (a pinned item such as
/// a checkout), a remote `reference`, or when that computer doesn't offer
/// it.
pub fn destination(
    plugin: &str,
    reference: &str,
    panels: &[ExtensionRef],
    entries: &[CatalogItem],
) -> Option<Equivalent> {
    if plugin.is_empty() || super::is_remote(reference) {
        return None;
    }
    fn inner(qualified: &str) -> Option<&str> {
        super::computer_reference(qualified).map(|(_, inner)| inner)
    }
    let parsed = Ref::parse(reference)?;
    if parsed.kind == Ref::PANEL {
        let (owner, _) = parsed.id.split_once('/')?;
        if owner != plugin {
            return None;
        }
        return (panels.iter())
            .find(|p| p.plugin == plugin && inner(&p.panel) == Some(reference))
            .map(|p| Equivalent { reference: p.panel.clone(), title: p.title.clone() });
    }
    // Only what follows the workspace hands over: a pinned item (a
    // checkout, a commit) shows what it shows on this device.
    if !matches!(parsed.id.as_str(), "new" | "follow") {
        return None;
    }
    let launcher = Ref::new(&parsed.kind, "new").as_string();
    (entries.iter())
        .find(|e| e.plugin == plugin && inner(&e.entry.reference) == Some(launcher.as_str()))
        .map(|e| Equivalent { reference: e.entry.reference.clone(), title: e.entry.title.clone() })
}

/// What [`step`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Say this, and don't ask the layout (yet).
    Wait(String),
    /// Ask the layout for the swap (to this reference), saying this.
    Ask { destination: String, reason: String },
}

/// The pure core of [`hand_over`]: what `plugin`'s pane showing
/// `reference` does, given what the computer `name` offers (`panels`'
/// error says why it offers nothing yet).
fn step(
    name: &str,
    plugin: &str,
    reference: &str,
    panels: Result<Vec<ExtensionRef>, String>,
    entries: &[CatalogItem],
) -> Step {
    let panels = match panels {
        Ok(panels) => panels,
        Err(why) => return Step::Wait(why),
    };
    match destination(plugin, reference, &panels, entries) {
        Some(Equivalent { reference: destination, title }) => {
            let reason = if title.trim().is_empty() {
                format!("Opening on {name}…")
            } else {
                format!("Opening {} on {name}…", title.trim())
            };
            Step::Ask { destination, reason }
        }
        None => Step::Wait(format!("{name} doesn't share this panel with this device.")),
    }
}

/// In a workspace tagged with another computer's project, hand the pane
/// `view` (showing `reference`, one of your own) over to that computer's
/// equivalent ([`destination`]), and say what to show meanwhile instead of
/// [`super::NOT_HERE`]: that it's opening there, or why it can't yet (that
/// computer is offline or older, or doesn't share this panel). The layout
/// swaps the pane in place without taking the focus, only while the pane
/// still shows `reference` and the workspace is still tagged. Reading what
/// that computer offers subscribes the view to `catalog`, so it renders
/// again (and asks) once that computer's list arrives.
///
/// None where it doesn't apply: keep saying `NOT_HERE`. That's a view
/// another device mounted (a phone's, a paired computer's), a workspace
/// that isn't tagged with a paired computer's project (an untagged one
/// showing another computer's thread), or no layout context yet. It
/// never falls back to this device's folder.
///
/// Call it from `render`: it asks the layout once per view, pane and
/// destination while the view waits on that answer. A render that finds
/// nothing to ask (the workspace on screen isn't tagged, that computer is
/// offline) forgets the ask, so one the layout refused (it goes by the
/// pane's own workspace) is asked again once it applies again.
pub fn hand_over(view: &ViewInfo, reference: &str) -> Option<String> {
    // Another device's view (its project or thread comes with it, or it's
    // drawn on a phone) stays: this device's window isn't where it is.
    if view.form_factor != FormFactor::Desktop || view.project.is_some() || view.thread.is_some() {
        return None;
    }
    let asking = asking(view, reference);
    if asking.is_none() {
        // Not waiting on that ask now (the workspace on screen is
        // another, or untagged): a later one, tagged again, asks again.
        forget(view.id);
    }
    asking
}

/// [`hand_over`] for this device's desktop view.
fn asking(view: &ViewInfo, reference: &str) -> Option<String> {
    let project = crate::workspace::tagged_project()?;
    let servers = host::remote_servers();
    let server = super::server_id(&project)?;
    let ix = servers.iter().position(|s| s.id == server)?;
    let name = super::display_names(&servers).swap_remove(ix);
    let views = host::views();
    let Some(entry) = views.iter().find(|v| v.id == view.id) else {
        // A phone's views aren't in this window's list; a new one of this
        // window's isn't yet (it is on the next render).
        if host::phone_views().iter().any(|v| v.id == view.id) {
            return None;
        }
        return Some(format!("Opening on {name}…"));
    };
    // Only a pane of the window's layout hands over: a view embedded in
    // another panel isn't the layout's to swap.
    let layout = views.iter().find(|v| v.parent.is_none() && v.slot == "layout");
    if entry.parent.is_none() || entry.parent != layout.map(|l| l.id) {
        return None;
    }
    let entries = host::computer_entries(&project).unwrap_or_default();
    match step(&name, &entry.plugin, reference, host::computer_panels(&project, ""), &entries) {
        Step::Wait(reason) => {
            forget(view.id);
            Some(reason)
        }
        Step::Ask { destination, reason } => {
            let key = (view.id, entry.slot.clone(), reference.to_owned(), destination);
            if first_ask(key) {
                let args = [entry.slot.clone(), reference.to_owned(), view.id.to_string()];
                host::call_plugin(LAYOUTS, HAND_OVER, &args);
            }
            Some(reason)
        }
    }
}

/// Forget what `view` asked: it isn't waiting on that answer any more.
fn forget(view: u64) {
    ASKED.with_borrow_mut(|asked| asked.retain(|(v, ..)| *v != view));
}

/// Whether `key` hasn't been asked yet (and remember it).
fn first_ask(key: (u64, String, String, String)) -> bool {
    ASKED.with_borrow_mut(|asked| {
        if asked.contains(&key) {
            return false;
        }
        if asked.len() >= ASKED_MAX {
            asked.clear();
        }
        asked.insert(key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CatalogEntry;

    const B: &str = "remote:b1";

    fn panel(plugin: &str, panel: &str) -> ExtensionRef {
        ExtensionRef {
            plugin: plugin.into(),
            plugin_name: plugin.into(),
            panel: format!("{B}:panel:{plugin}/{panel}#ctx={{\"project\":\"/w/app\"}}"),
            title: "Files".into(),
            icon: "folder".into(),
            summary: String::new(),
            order: 0,
        }
    }

    fn entry(plugin: &str, inner: &str, title: &str) -> CatalogItem {
        CatalogItem {
            plugin: plugin.into(),
            entry: CatalogEntry {
                reference: format!("{B}:{inner}#ctx={{\"project\":\"/w/app\"}}"),
                title: title.into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn a_panel_becomes_the_same_plugins_same_panel_there() {
        let panels = [panel("hal.usage", "card"), panel("hal.files", "files")];
        let Equivalent { reference: to, title } =
            destination("hal.files", "panel:hal.files/files", &panels, &[]).expect("offered");
        assert!(to.starts_with("remote:b1:panel:hal.files/files#ctx="), "{to}");
        assert_eq!(title, "Files");
        // Another plugin can't hand over Files, and a panel not offered there
        // goes nowhere.
        assert_eq!(destination("hal.usage", "panel:hal.files/files", &panels, &[]), None);
        assert_eq!(destination("hal.files", "panel:hal.files/other", &panels, &[]), None);
        assert_eq!(destination("hal.files", "panel:hal.files/files", &[], &[]), None);
    }

    #[test]
    fn a_launcher_becomes_the_exact_launcher_never_an_open_item_of_its_kind() {
        // What's open there is listed first, as a catalog may list it.
        let entries = [
            entry("hal.changes", "hal.changes.pane:/w/app/.hal/worktrees/x", "Changes · x"),
            entry("hal.other", "hal.changes.pane:new", "Impostor"),
            entry("hal.changes", "hal.changes.pane:new", "Changes"),
        ];
        let Equivalent { reference: to, title } =
            destination("hal.changes", "hal.changes.pane:new", &[], &entries).expect("offered");
        assert!(to.starts_with("remote:b1:hal.changes.pane:new#ctx="), "{to}");
        assert_eq!(title, "Changes");
        // Following the workspace: that computer's launcher of the kind.
        let follow =
            destination("hal.changes", "hal.changes.pane:follow", &[], &entries).expect("offered");
        assert_eq!(follow.reference, to);
        // An open item of the kind isn't a launcher: without one, nothing.
        assert_eq!(destination("hal.changes", "hal.changes.pane:new", &[], &entries[..1]), None);
        // Remote references aren't handed over again.
        assert_eq!(destination("hal.changes", &entries[2].entry.reference, &[], &entries), None);
        // A pinned checkout here shows this device's folder: it stays.
        let pinned = "hal.changes.pane:/Users/me/app";
        assert_eq!(destination("hal.changes", pinned, &[], &entries), None);
    }

    #[test]
    fn the_reason_comes_from_the_computers_own_answer() {
        let offline = Err("Ada's MacBook Pro is offline.".to_owned());
        assert_eq!(
            step("Ada's MacBook Pro", "hal.files", "panel:hal.files/files", offline, &[]),
            Step::Wait("Ada's MacBook Pro is offline.".into())
        );
        assert_eq!(
            step("Ada's MacBook Pro", "hal.files", "panel:hal.files/files", Ok(vec![]), &[]),
            Step::Wait("Ada's MacBook Pro doesn't share this panel with this device.".into())
        );
        let Step::Ask { destination, reason } = step(
            "Ada's MacBook Pro",
            "hal.files",
            "panel:hal.files/files",
            Ok(vec![panel("hal.files", "files")]),
            &[],
        ) else {
            panic!("should ask")
        };
        assert!(destination.starts_with("remote:b1:panel:hal.files/files"));
        assert_eq!(reason, "Opening Files on Ada's MacBook Pro…");
        // No wording names the kind of computer this is.
        assert!(!reason.contains("Mac ") && !reason.contains("this Mac"));
    }

    #[test]
    fn each_hand_over_is_asked_once() {
        let key = |dest: &str| {
            (7, "pane-3".to_owned(), "panel:hal.files/files".to_owned(), dest.to_owned())
        };
        assert!(first_ask(key("remote:b1:panel:hal.files/files")));
        assert!(!first_ask(key("remote:b1:panel:hal.files/files")));
        assert!(first_ask(key("remote:b2:panel:hal.files/files")));
    }

    #[test]
    fn an_ask_the_view_stopped_waiting_on_is_asked_again() {
        let key = |view: u64| {
            (
                view,
                "pane-4".to_owned(),
                "panel:hal.files/files".to_owned(),
                "remote:b1:x".to_owned(),
            )
        };
        assert!(first_ask(key(8)) && first_ask(key(9)));
        // View 8 rendered for an untagged workspace (the layout refused
        // the ask meanwhile): tagged again, it asks again, saying
        // "Opening…" only while that ask can still be answered.
        forget(8);
        assert!(first_ask(key(8)));
        assert!(!first_ask(key(9)));
    }
}
