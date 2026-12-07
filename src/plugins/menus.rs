//! The app's menu bar. Plugins describe menus with `set-menus` (commands,
//! separators and items the system provides); a built-in, `hal.menu-bar`,
//! sets the usual ones. This module joins every plugin's menus, looks up
//! what each command says now (its title, whether it's on) and hands GPUI
//! the bar.
//!
//! The bar is set only when what it shows changes: macOS rebuilds every
//! menu each time, and GPUI keeps every item's action for good. GPUI reads
//! each item's shortcut from the keymap when the bar is set, so the
//! shortcuts are part of what's compared: a command's first key, and the
//! app's own keys. Changes come in bursts (a plugin sets several command
//! states at once), so `refresh_soon` waits for the burst to end.
//!
//! A command bound only while its plugin's view has the keyboard
//! (`scope-commands`) gets no shortcut in the menu: macOS would fire the
//! menu item on that key anywhere.

use gpui::{App, BorrowAppContext as _, Global, Menu, MenuItem, OsAction, SystemMenuType};

use super::{
    RunMenuCommand,
    config::UiConfig,
    keys,
    registry::PluginRegistry,
    runtime::{t, wit::hal::plugin::host as h},
};
use crate::ui::text_input;

/// Limits on what one plugin can put in the bar: plugin input is untrusted.
const MAX_MENUS: usize = 16;
const MAX_ITEMS: usize = 100;
const MAX_TITLE: usize = 80;

/// A line of a menu, resolved: what the bar shows.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    Command {
        id: String,
        title: String,
        on: bool,
        /// What GPUI shows as its shortcut: its first key. None for a
        /// scoped command, which gets an action nothing is bound to.
        keys: Option<String>,
        scoped: bool,
        /// The built-in menu bar's serial, on its closes of the trusted
        /// layout's (`layout_close::menu_closes`).
        from: Option<u64>,
    },
    Separator,
    System(System),
}

/// The items the system provides (`menu-item.system`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    Hide,
    HideOthers,
    ShowAll,
    Services,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Minimize,
    Zoom,
    FullScreen,
}

impl System {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "hide" => Self::Hide,
            "hide-others" => Self::HideOthers,
            "show-all" => Self::ShowAll,
            "services" => Self::Services,
            "quit" => Self::Quit,
            "undo" => Self::Undo,
            "redo" => Self::Redo,
            "cut" => Self::Cut,
            "copy" => Self::Copy,
            "paste" => Self::Paste,
            "select-all" => Self::SelectAll,
            "minimize" => Self::Minimize,
            "zoom" => Self::Zoom,
            "fullscreen" => Self::FullScreen,
            _ => return None,
        })
    }

    fn item(self) -> MenuItem {
        use super::{Hide, HideOthers, Minimize, QuitNow, ShowAll, ToggleFullScreen, Zoom};
        match self {
            Self::Hide => MenuItem::action(concat!("Hide ", env!("HAL_APP_NAME")), Hide),
            Self::HideOthers => MenuItem::action("Hide Others", HideOthers),
            Self::ShowAll => MenuItem::action("Show All", ShowAll),
            Self::Services => MenuItem::os_submenu("Services", SystemMenuType::Services),
            Self::Quit => MenuItem::action(concat!("Quit ", env!("HAL_APP_NAME")), QuitNow),
            Self::Undo => MenuItem::os_action("Undo", text_input::Undo, OsAction::Undo),
            Self::Redo => MenuItem::os_action("Redo", text_input::Redo, OsAction::Redo),
            Self::Cut => MenuItem::os_action("Cut", text_input::Cut, OsAction::Cut),
            Self::Copy => MenuItem::os_action("Copy", text_input::Copy, OsAction::Copy),
            Self::Paste => MenuItem::os_action("Paste", text_input::Paste, OsAction::Paste),
            Self::SelectAll => {
                MenuItem::os_action("Select All", text_input::SelectAll, OsAction::SelectAll)
            }
            Self::Minimize => MenuItem::action("Minimize", Minimize),
            Self::Zoom => MenuItem::action("Zoom", Zoom),
            Self::FullScreen => MenuItem::action("Toggle Full Screen", ToggleFullScreen),
        }
    }
}

/// A menu, resolved.
#[derive(Clone, Debug, PartialEq)]
struct Resolved {
    title: String,
    lines: Vec<Line>,
}

/// The bar as last set, to skip setting it again unchanged.
#[derive(Default)]
struct Shown {
    bar: Option<Vec<Resolved>>,
    /// The app's own keys then (hide, quit…), which its items show.
    host_keys: Vec<Vec<String>>,
    /// A `refresh` is coming (`refresh_soon`).
    pending: bool,
}

impl Global for Shown {}

/// Keep the menus `plugin_id`'s instance with serial `serial` set
/// (`set-menus`) and update the bar. They're that instance's alone: a copy
/// and the built-in it hides share the id, and the built-in menu bar's
/// items can run as the user's key (`layout_close::run_menu_item`). Menus
/// from an instance that's no longer loaded are dropped.
pub fn set(plugin_id: &str, serial: u64, mut menus: Vec<h::Menu>, cx: &mut App) {
    menus.truncate(MAX_MENUS);
    for menu in &mut menus {
        menu.title = clip(&menu.title);
        menu.items.truncate(MAX_ITEMS);
        for item in &mut menu.items {
            match item {
                // Not the id: clipped, it would name no command.
                h::MenuItem::Command(c) => c.title = c.title.as_deref().map(clip),
                h::MenuItem::System(name) if System::parse(name).is_none() => {
                    let name = clip(name);
                    plugin_log!(plugin_id, "[menus] {plugin_id}: no system menu item “{name}”");
                }
                h::MenuItem::System(_) | h::MenuItem::Separator => {}
            }
        }
    }
    let kept = cx.update_global::<PluginRegistry, _>(|registry, _| {
        let entry = registry
            .entries
            .iter_mut()
            .find(|e| e.id() == Some(plugin_id) && e.serial == Some(serial));
        entry.map(|entry| {
            entry.menus = menus;
            entry.menus_from = Some(serial);
        })
    });
    if kept.is_none() {
        plugin_log!(plugin_id, "[menus] {plugin_id}: menus from an instance that's gone, dropped");
        return;
    }
    refresh_soon(cx);
}

/// `refresh` once the changes being made now are done (several effects in a
/// row, the keys being bound again).
pub fn refresh_soon(cx: &mut App) {
    let shown = cx.default_global::<Shown>();
    if shown.pending {
        return;
    }
    shown.pending = true;
    super::provenance::defer(cx, |cx| {
        cx.default_global::<Shown>().pending = false;
        refresh(cx);
    });
}

/// Set the bar if what it shows changed.
pub fn refresh(cx: &mut App) {
    let (plugin_menus, commands, scoped, host_keys) = {
        let config = cx.global::<UiConfig>();
        let registry = cx.global::<PluginRegistry>();
        let host_keys: Vec<Vec<String>> = keys::HOST_KEYS
            .iter()
            .map(|(id, _, default)| keys::effective(id, &[(*default).to_owned()], config))
            .collect();
        (
            registry.menus_with(config),
            registry.commands_with(config),
            registry.scoped_commands(),
            host_keys,
        )
    };
    let menu_bar = super::layout_close::trusted_menu_bar(cx);
    let bar = resolve(&plugin_menus, &commands, &scoped, menu_bar);
    let shown = cx.default_global::<Shown>();
    if shown.bar.as_ref() == Some(&bar) && shown.host_keys == host_keys {
        return;
    }
    // Ticks and titles change often (the sidebar shown or not); the log
    // says when the menus themselves do.
    let outline = |bar: &[Resolved]| -> String {
        let menus: Vec<String> =
            bar.iter().map(|m| format!("{} ({})", m.title, m.lines.len())).collect();
        menus.join(", ")
    };
    let outline_now = outline(&bar);
    if shown.bar.as_deref().map(outline).as_ref() != Some(&outline_now) {
        log!("[menus] menu bar: {outline_now}");
    }
    cx.set_menus(
        bar.iter().map(|menu| Menu::new(menu.title.clone()).items(menu.lines.iter().map(item))),
    );
    let shown = cx.default_global::<Shown>();
    shown.bar = Some(bar);
    shown.host_keys = host_keys;
}

/// The native item for `line`. A command runs as [`RunMenuCommand`], a
/// plain dispatch: any plugin can put any command in the bar under a title
/// of its choosing, so choosing it is never the user's own key
/// ([`RunPluginCommand`], which can authorize a close of a terminal on
/// another computer, `layout_close::run_key_command`), but for the built-in
/// menu bar's closes of the trusted layout's, checked again when chosen
/// (`layout_close::run_menu_item`). The shortcut it shows is bound to
/// `RunMenuCommand` only where no key reaches (`registry::rebind_keys`).
fn item(line: &Line) -> MenuItem {
    match line {
        Line::Command { id, title, on, from, .. } => command_item(id, title, *on, *from),
        Line::Separator => MenuItem::separator(),
        Line::System(system) => system.item(),
    }
}

/// The native item for command `id`, titled `title`, ticked when `on`,
/// put there by the built-in menu bar with serial `from`, if it was.
pub(crate) fn command_item(id: &str, title: &str, on: bool, from: Option<u64>) -> MenuItem {
    MenuItem::action(title.to_owned(), RunMenuCommand { id: id.to_owned(), from }).checked(on)
}

/// The bar from every plugin's menus (in load order)
/// and the commands there are now. Commands nobody has and system items
/// this build doesn't know are left out. With no menus at all, the app's
/// own bare bar. The closes of the trusted layout's that the built-in
/// menu bar (serial `menu_bar`) puts there carry that serial.
fn resolve(
    plugin_menus: &[(Option<u64>, Vec<h::Menu>)],
    commands: &[t::CommandRef],
    scoped: &[String],
    menu_bar: Option<u64>,
) -> Vec<Resolved> {
    let mut bar: Vec<Resolved> = Vec::new();
    for (serial, menus) in plugin_menus {
        let trusted = menu_bar.is_some() && *serial == menu_bar;
        for menu in menus {
            let title = clip(&menu.title);
            if title.is_empty() {
                continue;
            }
            let mut lines = Vec::new();
            for item in &menu.items {
                lines.push(match item {
                    h::MenuItem::Command(c) => {
                        let Some(command) = commands.iter().find(|r| r.id == c.id) else {
                            continue;
                        };
                        let title = clip(c.title.as_deref().unwrap_or(&command.title));
                        if title.is_empty() {
                            continue;
                        }
                        let scoped = scoped.contains(&c.id);
                        Line::Command {
                            id: c.id.clone(),
                            title,
                            on: command.on == Some(true),
                            keys: if scoped { None } else { command.keys.clone() },
                            scoped,
                            from: trusted
                                .then_some(*serial)
                                .flatten()
                                .filter(|_| super::layout_close::menu_closes(&c.id)),
                        }
                    }
                    h::MenuItem::Separator => Line::Separator,
                    h::MenuItem::System(name) => match System::parse(name) {
                        Some(system) => Line::System(system),
                        None => continue,
                    },
                });
            }
            match bar.iter_mut().find(|m| m.title == title) {
                Some(existing) => {
                    existing.lines.push(Line::Separator);
                    existing.lines.extend(lines);
                }
                None => bar.push(Resolved { title, lines }),
            }
        }
    }
    if bar.is_empty() {
        bar = fallback();
    }
    for menu in &mut bar {
        tidy(&mut menu.lines);
    }
    bar.retain(|m| !m.lines.is_empty());
    // Help stays last, as on every Mac app. The app's menu stays first.
    if let Some(ix) = bar.iter().skip(1).position(|m| m.title == "Help") {
        let help = bar.remove(ix + 1);
        bar.push(help);
    }
    bar
}

/// The bar while no plugin has set one: enough to hide, quit and edit text.
fn fallback() -> Vec<Resolved> {
    use System as S;
    let menu = |title: &str, items: &[Option<S>]| Resolved {
        title: title.to_owned(),
        lines: items.iter().map(|s| s.map_or(Line::Separator, Line::System)).collect(),
    };
    vec![
        menu(
            crate::locations::APP_NAME,
            &[Some(S::Hide), Some(S::HideOthers), Some(S::ShowAll), None, Some(S::Quit)],
        ),
        menu(
            "Edit",
            &[
                Some(S::Undo),
                Some(S::Redo),
                None,
                Some(S::Cut),
                Some(S::Copy),
                Some(S::Paste),
                Some(S::SelectAll),
            ],
        ),
        menu("Window", &[Some(S::Minimize), Some(S::Zoom), Some(S::FullScreen)]),
    ]
}

/// No separator first, last or twice in a row (items left out can leave
/// them so).
fn tidy(lines: &mut Vec<Line>) {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    for line in lines.drain(..) {
        if line == Line::Separator && out.last().is_none_or(|l| *l == Line::Separator) {
            continue;
        }
        out.push(line);
    }
    if out.last() == Some(&Line::Separator) {
        out.pop();
    }
    *lines = out;
}

/// A title, trimmed to one line of reasonable length.
fn clip(title: &str) -> String {
    let line = title.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= MAX_TITLE {
        return line.to_owned();
    }
    let mut clipped: String = line.chars().take(MAX_TITLE).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(id: &str, title: &str, on: Option<bool>) -> t::CommandRef {
        t::CommandRef {
            id: id.into(),
            title: title.into(),
            keys: None,
            plugin_name: String::new(),
            on,
            keywords: Vec::new(),
        }
    }

    fn run(id: &str, title: Option<&str>) -> h::MenuItem {
        h::MenuItem::Command(h::MenuCommand { id: id.into(), title: title.map(Into::into) })
    }

    fn menu(title: &str, items: Vec<h::MenuItem>) -> h::Menu {
        h::Menu { title: title.into(), items }
    }

    /// Menus from plugins with no serial.
    fn from(menus: Vec<Vec<h::Menu>>) -> Vec<(Option<u64>, Vec<h::Menu>)> {
        menus.into_iter().map(|m| (None, m)).collect()
    }

    fn titles(bar: &[Resolved]) -> Vec<&str> {
        bar.iter().map(|m| m.title.as_str()).collect()
    }

    #[test]
    fn only_the_trusted_menu_bars_closes_carry_its_serial() {
        let commands = [
            command("hal.layouts/close-pane", "Pane: Close", None),
            command("hal.layouts/new-workspace", "Workspace: New", None),
        ];
        let file = || {
            vec![menu(
                "File",
                vec![run("hal.layouts/close-pane", None), run("hal.layouts/new-workspace", None)],
            )]
        };
        let froms = |bar: &[Resolved]| -> Vec<Option<u64>> {
            bar[0]
                .lines
                .iter()
                .filter_map(|l| match l {
                    Line::Command { from, .. } => Some(*from),
                    _ => None,
                })
                .collect()
        };
        // The menu bar (serial 7) and another plugin (serial 9).
        let menus = vec![(Some(7), file()), (Some(9), file())];
        let bar = resolve(&menus, &commands, &[], Some(7));
        assert_eq!(froms(&bar), [Some(7), None, None, None]);
        // No trusted menu bar running: nobody's.
        let bar = resolve(&menus, &commands, &[], None);
        assert_eq!(froms(&bar), [None, None, None, None]);
    }

    #[test]
    fn no_menus_shows_the_apps_own() {
        let bar = resolve(&[], &[], &[], None);
        assert_eq!(titles(&bar), [crate::locations::APP_NAME, "Edit", "Window"]);
    }

    #[test]
    fn commands_take_their_title_and_tick_unless_given_one() {
        let commands =
            [command("a/one", "A: One", None), command("a/focus", "Exit focus mode", Some(true))];
        let menus = vec![vec![menu("View", vec![run("a/one", Some("One")), run("a/focus", None)])]];
        let bar = resolve(&from(menus), &commands, &[], None);
        assert_eq!(
            bar[0].lines,
            [
                Line::Command {
                    id: "a/one".into(),
                    title: "One".into(),
                    on: false,
                    keys: None,
                    scoped: false,
                    from: None
                },
                Line::Command {
                    id: "a/focus".into(),
                    title: "Exit focus mode".into(),
                    on: true,
                    keys: None,
                    scoped: false,
                    from: None
                },
            ]
        );
    }

    #[test]
    fn missing_commands_and_unknown_system_items_are_left_out_tidily() {
        let commands = [command("a/one", "One", None)];
        let menus = vec![vec![menu(
            "File",
            vec![
                run("gone/x", None),
                h::MenuItem::Separator,
                run("a/one", None),
                h::MenuItem::Separator,
                h::MenuItem::System("teleport".into()),
                h::MenuItem::Separator,
            ],
        )]];
        let bar = resolve(&from(menus), &commands, &[], None);
        assert_eq!(
            bar[0].lines,
            [Line::Command {
                id: "a/one".into(),
                title: "One".into(),
                on: false,
                keys: None,
                scoped: false,
                from: None
            }]
        );
    }

    #[test]
    fn same_titled_menus_join_and_help_stays_last() {
        let commands = [command("a/one", "One", None), command("b/two", "Two", None)];
        let menus = vec![
            vec![
                menu("App", vec![h::MenuItem::System("quit".into())]),
                menu("Help", vec![run("a/one", None)]),
                menu("Tools", vec![run("a/one", None)]),
            ],
            vec![menu("Tools", vec![run("b/two", None)]), menu("Extra", vec![run("b/two", None)])],
        ];
        let bar = resolve(&from(menus), &commands, &[], None);
        assert_eq!(titles(&bar), ["App", "Tools", "Extra", "Help"]);
        assert_eq!(bar[1].lines.len(), 3, "joined with a separator: {:?}", bar[1].lines);
        assert_eq!(bar[1].lines[1], Line::Separator);
    }

    #[test]
    fn empty_menus_and_titles_are_dropped() {
        let menus = vec![vec![
            menu("App", vec![h::MenuItem::System("quit".into())]),
            menu("Empty", vec![run("gone/x", None), h::MenuItem::Separator]),
            menu("  ", vec![h::MenuItem::System("copy".into())]),
        ]];
        let bar = resolve(&from(menus), &[], &[], None);
        assert_eq!(titles(&bar), ["App"]);
    }

    #[test]
    fn long_or_multiline_titles_are_clipped() {
        assert_eq!(clip(" Two\nlines "), "Two");
        let long = "x".repeat(200);
        assert_eq!(clip(&long).chars().count(), MAX_TITLE + 1);
    }

    #[test]
    fn scoped_commands_show_no_shortcut() {
        let mut one = command("a/one", "One", None);
        one.keys = Some("cmd-f".into());
        let mut two = command("a/two", "Two", None);
        two.keys = Some("cmd-g".into());
        let menus = vec![vec![menu("Edit", vec![run("a/one", None), run("a/two", None)])]];
        let bar = resolve(&from(menus), &[one, two], &["a/one".to_owned()], None);
        assert_eq!(
            bar[0].lines,
            [
                Line::Command {
                    id: "a/one".into(),
                    title: "One".into(),
                    on: false,
                    keys: None,
                    scoped: true,
                    from: None
                },
                Line::Command {
                    id: "a/two".into(),
                    title: "Two".into(),
                    on: false,
                    keys: Some("cmd-g".into()),
                    scoped: false,
                    from: None
                },
            ]
        );
    }
}
