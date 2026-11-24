//! The app's menu bar: the usual Mac menus (the app's, File, Edit, View,
//! Window, Help), made of other plugins' commands. It's a table: edit
//! [`MENUS`] to move, rename or add items. A command whose plugin isn't
//! loaded is left out; the host shows each command's shortcut as it's bound
//! now, and ticks the ones that are on (the sidebar, focus mode).
//!
//! Other plugins can add their own menus with `host::set_menus`: a menu
//! with the same title as one of these is joined onto it.

use hal_sdk::host::{Menu, MenuCommand, MenuItem};
use hal_sdk::*;

/// One line of a menu.
enum Item {
    /// A command ("<plugin-id>/<name>") and what the menu calls it.
    Run(&'static str, &'static str),
    /// A command, titled as it titles itself now.
    RunAsIs(&'static str),
    Separator,
    /// One the system provides (see `menu-item.system` in the WIT).
    System(&'static str),
}

use Item::{Run, RunAsIs, Separator, System};

/// The bar. The first menu is the app's own (macOS names it after the app).
const MENUS: &[(&str, &[Item])] = &[
    (
        "Halicarnassus",
        &[
            Run("hal.about/open", "About Halicarnassus"),
            Separator,
            Run("hal.settings/open", "Settings…"),
            Run("hal.themes/settings", "Appearance…"),
            Run("hal.plugins/open", "Plugins…"),
            Separator,
            System("services"),
            Separator,
            System("hide"),
            System("hide-others"),
            System("show-all"),
            Separator,
            System("quit"),
        ],
    ),
    (
        "File",
        &[
            Run("hal.sidebar/new-thread", "New Thread"),
            Run("hal.layouts/new-thread-pane", "New Thread in a New Pane"),
            Run("hal.terminal/new-terminal", "New Terminal"),
            Run("hal.browser/new-page", "New Web Page"),
            Separator,
            Run("hal.layouts/new-tab", "New Tab"),
            Run("hal.layouts/pick-here", "New Pane…"),
            Run("hal.layouts/new-workspace", "New Workspace"),
            Separator,
            Run("hal.sidebar/open-folder", "Open Folder…"),
            Run("hal.import/open", "Import Conversations…"),
            Separator,
            Run("hal.layouts/close-pane", "Close Pane"),
            Run("hal.layouts/undo-close", "Reopen Closed Pane"),
            Run("hal.layouts/close-workspace", "Close Workspace"),
        ],
    ),
    (
        "Edit",
        &[
            System("undo"),
            System("redo"),
            Separator,
            System("cut"),
            System("copy"),
            System("paste"),
            System("select-all"),
        ],
    ),
    (
        "View",
        &[
            Run("hal.palette/open", "Command Palette…"),
            Separator,
            Run("hal.layouts/toggle-sidebar", "Sidebar"),
            Run("hal.files/toggle", "Files"),
            Run("hal.terminal/toggle", "Terminal"),
            Run("hal.layouts/focus-mode", "Focus Mode"),
            Separator,
            Run("hal.layouts/split-right", "Split Right"),
            Run("hal.layouts/split-down", "Split Down"),
            Run("hal.layouts/flip-split", "Flip Split"),
            Run("hal.layouts/equalize", "Equalize Pane Sizes"),
            Run("hal.layouts/reset-tiling", "Reset Panes"),
            Separator,
            Run("hal.layouts/back", "Back"),
            Run("hal.layouts/forward", "Forward"),
            Separator,
            RunAsIs("hal.changes/open-pane"),
            RunAsIs("hal.git-history/open"),
            Run("hal.sidebar/archived", "Archived Threads"),
            Run("hal.task-manager/open", "Task Manager"),
            Separator,
            System("fullscreen"),
        ],
    ),
    (
        "Window",
        &[
            System("minimize"),
            System("zoom"),
            Separator,
            Run("hal.layouts/next-tab", "Next Tab"),
            Run("hal.layouts/previous-tab", "Previous Tab"),
            Run("hal.layouts/rename-tab", "Rename Tab…"),
            Separator,
            Run("hal.layouts/next-workspace", "Next Workspace"),
            Run("hal.layouts/previous-workspace", "Previous Workspace"),
            Run("hal.layouts/workspace-menu", "Rename Workspace…"),
        ],
    ),
    (
        "Help",
        &[
            Run("hal.notifications/history", "Notification History"),
            Run("hal.plugins/log", "App Log"),
        ],
    ),
];

/// [`MENUS`] in the host's terms, with "Halicarnassus" written as `app`: the
/// copy built from source is Halicarnassium.
fn menus(app: &str) -> Vec<Menu> {
    MENUS
        .iter()
        .map(|(title, items)| Menu {
            title: title.replace("Halicarnassus", app),
            items: items
                .iter()
                .map(|item| match item {
                    Run(id, title) => MenuItem::Command(MenuCommand {
                        id: (*id).to_owned(),
                        title: Some(title.replace("Halicarnassus", app)),
                    }),
                    RunAsIs(id) => {
                        MenuItem::Command(MenuCommand { id: (*id).to_owned(), title: None })
                    }
                    Separator => MenuItem::Separator,
                    System(name) => MenuItem::System((*name).to_owned()),
                })
                .collect(),
        })
        .collect()
}

#[derive(Default)]
struct MenuBar;

impl Plugin for MenuBar {
    fn manifest(&self) -> Manifest {
        manifest("hal.menu-bar", "Menu bar").build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Nothing of the app's: it draws nothing, and the host keeps the
        // menus' shortcuts and ticks up to date itself.
        interests::subscribe(&[]);
        host::set_menus(&menus(&host::app_name()));
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        div()
    }
}

export_plugin!(MenuBar);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_qualified_and_every_title_is_set() {
        for (menu, items) in MENUS {
            assert!(!menu.is_empty());
            for item in *items {
                if let Run(id, _) | RunAsIs(id) = item {
                    let (plugin, name) = id.split_once('/').expect("<plugin-id>/<name>");
                    assert!(plugin.starts_with("hal.") && !name.is_empty(), "{id}");
                }
                if let Run(_, title) = item {
                    assert!(!title.is_empty());
                }
            }
        }
    }

    #[test]
    fn system_items_are_ones_the_host_knows() {
        const KNOWN: &[&str] = &[
            "hide",
            "hide-others",
            "show-all",
            "services",
            "quit",
            "undo",
            "redo",
            "cut",
            "copy",
            "paste",
            "select-all",
            "minimize",
            "zoom",
            "fullscreen",
        ];
        for (_, items) in MENUS {
            for item in *items {
                if let System(name) = item {
                    assert!(KNOWN.contains(name), "{name}");
                }
            }
        }
    }
}
