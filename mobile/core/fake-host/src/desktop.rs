//! `--desktop-panels`: the fake host as a paired computer's window sees it
//! (`Feature::DesktopViews`), for checking workspaces about one of its
//! projects (`docs/design/remote-workspaces.md`). Its computer catalog
//! offers Files as a panel and the Changes and Git history launchers as
//! pane picker entries, under the app's own ids, so a context-following
//! panel's hand-over finds them; mounting one draws a card naming the
//! project it's for. It offers a build log in the viewer too (`LOG`), a
//! file view whose keys go to a line (⌘L: line 1,500) and find the next or
//! previous "step 3 " (⌘G, ⇧⌘G), moving the client's view of it
//! (`Event::FileViewScroll`).

use std::sync::atomic::{AtomicBool, Ordering};

use hal_remote_proto::view::{KeyOffer, Length, NodeKind, Style};
use hal_remote_proto::{Catalog, EntryOffer, Feature, PanelOffer, PanelScope, ViewerOffer};

use super::panels;
use super::views::Tree;

/// Whether `--desktop-panels` was given.
static ON: AtomicBool = AtomicBool::new(false);

pub const FILES: &str = "panel:hal.files/files";
pub const CHANGES: &str = "hal.changes.pane:new";
pub const HISTORY: &str = "hal.git-history:new";
pub const LOG: &str = "panel:hal.viewer/log";

pub fn enable() {
    ON.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// What this offers a computer's hello besides the host's own features:
/// its desktop views, when `--desktop-panels` is on.
pub fn offered() -> &'static [Feature] {
    if on() { &[Feature::Computer, Feature::DesktopViews] } else { &[] }
}

/// The computer catalog (`Welcome::computer_catalog`).
pub fn catalog() -> Catalog {
    let entry = |plugin: &str, reference: &str, title: &str, icon: &str| EntryOffer {
        plugin: plugin.into(),
        reference: reference.into(),
        title: title.into(),
        icon: Some(icon.into()),
        detail: None,
        keywords: Vec::new(),
        project: None,
    };
    let viewer = |kind: &str, panel: &str, title: &str| ViewerOffer {
        kind: kind.into(),
        panel: panel.into(),
        title: title.into(),
        project: None,
    };
    let panel = |plugin: &str, panel: &str, title: &str, scope, icon: &str| PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: title.into(),
        project: None,
        scope,
        icon: Some(icon.into()),
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    Catalog {
        panels: vec![
            panel("hal.files", "files", "Files", PanelScope::Project, "folder"),
            panel("hal.viewer", "log", "Build log", PanelScope::App, "file"),
        ],
        entries: vec![
            entry("hal.changes", CHANGES, "Changes", "git-branch"),
            entry("hal.git-history", HISTORY, "Git history", "history"),
        ],
        viewers: vec![
            viewer("hal.changes.pane", "hal.changes/pane", "Changes"),
            viewer("hal.git-history", "hal.git-history/pane", "Git history"),
        ],
        ..Catalog::default()
    }
}

/// Whether a computer may mount `show`.
pub fn offers(show: &str) -> bool {
    on() && [FILES, CHANGES, HISTORY, LOG].contains(&show)
}

/// The build log's keys, as the viewer offers its own.
pub fn log_keys() -> Vec<KeyOffer> {
    let key =
        |name: &str, chord: &str| KeyOffer { name: name.into(), defaults: vec![chord.into()] };
    vec![key("go-to-line", "cmd-l"), key("find-next", "cmd-g"), key("find-previous", "cmd-shift-g")]
}

/// Where the build log's key `name` puts the cursor, from `cursor`: the
/// line and whether to reveal it (a match) rather than bring it to the
/// top. None for another key, or no match that way.
pub fn log_key(name: &str, cursor: Option<u64>) -> Option<(u64, bool)> {
    let lines = super::tracker::FILE_LINES;
    let found = |n: &u64| n % 37 == 3;
    match name {
        "go-to-line" => Some((1_499, false)),
        "find-next" => {
            let from = cursor.map_or(0, |c| c + 1);
            (from..lines).find(found).map(|n| (n, true))
        }
        "find-previous" => (0..cursor.unwrap_or(lines)).rev().find(found).map(|n| (n, true)),
        _ => None,
    }
}

/// The plugin that draws `show` and its card, for `project`.
pub fn tree(show: &str, project: Option<&str>) -> (&'static str, Tree) {
    let name = project.and_then(|p| p.rsplit('/').next()).unwrap_or("No project");
    match show {
        CHANGES => ("hal.changes", panels::card("Changes", &format!("2 files changed in {name}."))),
        HISTORY => ("hal.git-history", panels::card("Git history", &format!("main in {name}."))),
        LOG => {
            let mut t = Tree::default();
            let file = t.add(
                NodeKind::FileText { file: super::tracker::FILE, line_numbers: true },
                vec![Style::Grow(1.0), Style::MinH(Length::Px(240.0))],
                vec![],
            );
            t.add(NodeKind::Container, vec![Style::FlexCol, Style::Grow(1.0)], vec![file]);
            ("hal.viewer", t)
        }
        _ => ("hal.files", panels::card("Files", &format!("The files in {name}, on this host."))),
    }
}

#[cfg(test)]
mod tests {
    use super::log_key;

    #[test]
    fn the_logs_keys_go_to_a_line_and_find_step_3() {
        assert_eq!(log_key("go-to-line", Some(4)), Some((1_499, false)));
        assert_eq!(log_key("find-next", None), Some((3, true)));
        assert_eq!(log_key("find-next", Some(3)), Some((40, true)));
        assert_eq!(log_key("find-previous", Some(40)), Some((3, true)));
        assert_eq!(log_key("find-previous", Some(3)), None);
        assert_eq!(log_key("find-next", Some(1_998)), None);
        assert_eq!(log_key("stop", None), None);
    }
}
