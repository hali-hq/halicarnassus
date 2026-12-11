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
    RunMenuCommand, RunPluginCommand,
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

/// Keep the menus `plugin_id` set (`set-menus`) and update the bar.
pub fn set(plugin_id: &str, mut menus: Vec<h::Menu>, cx: &mut App) {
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
    cx.update_global::<PluginRegistry, _>(|registry, _| {
        for entry in registry.entries.iter_mut().filter(|e| e.id() == Some(plugin_id)) {
            entry.menus.clone_from(&menus);
        }
    });
    refresh_soon(cx);
}

/// `refresh` once the changes being made now are done (several effects in a
/// row, the keys being bound again). Skipped during startup before plugins are
/// ready; `plugins_changed` builds the full bar once they all load.
pub fn refresh_soon(cx: &mut App) {
    if !cx.try_global::<PluginRegistry>().is_some_and(|r| r.ready) {
        return;
    }
    let shown = cx.default_global::<Shown>();
    if shown.pending {
        return;
    }
    shown.pending = true;
    cx.defer(|cx| {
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
    let bar = resolve(&plugin_menus, &commands, &scoped);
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
    cx.set_menus(bar.iter().map(|menu| {
        Menu::new(menu.title.clone()).items(menu.lines.iter().map(|line| match line {
            Line::Command { id, title, on, scoped: false, .. } => {
                MenuItem::action(title.clone(), RunPluginCommand { id: id.clone() }).checked(*on)
            }
            Line::Command { id, title, on, scoped: true, .. } => {
                MenuItem::action(title.clone(), RunMenuCommand { id: id.clone() }).checked(*on)
            }
            Line::Separator => MenuItem::separator(),
            Line::System(system) => system.item(),
        }))
    }));
    let shown = cx.default_global::<Shown>();
    shown.bar = Some(bar);
    shown.host_keys = host_keys;
}

/// The bar from every plugin's menus (in load order)
/// and the commands there are now. Commands nobody has and system items
/// this build doesn't know are left out. With no menus at all, the app's
/// own bare bar.
fn resolve(
    plugin_menus: &[Vec<h::Menu>],
    commands: &[t::CommandRef],
    scoped: &[String],
) -> Vec<Resolved> {
    let mut bar: Vec<Resolved> = Vec::new();
    for menus in plugin_menus {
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

    fn titles(bar: &[Resolved]) -> Vec<&str> {
        bar.iter().map(|m| m.title.as_str()).collect()
    }

    #[test]
    fn no_menus_shows_the_apps_own() {
        let bar = resolve(&[], &[], &[]);
        assert_eq!(titles(&bar), [crate::locations::APP_NAME, "Edit", "Window"]);
    }

    #[test]
    fn commands_take_their_title_and_tick_unless_given_one() {
        let commands =
            [command("a/one", "A: One", None), command("a/focus", "Exit focus mode", Some(true))];
        let menus = vec![vec![menu("View", vec![run("a/one", Some("One")), run("a/focus", None)])]];
        let bar = resolve(&menus, &commands, &[]);
        assert_eq!(
            bar[0].lines,
            [
                Line::Command {
                    id: "a/one".into(),
                    title: "One".into(),
                    on: false,
                    keys: None,
                    scoped: false
                },
                Line::Command {
                    id: "a/focus".into(),
                    title: "Exit focus mode".into(),
                    on: true,
                    keys: None,
                    scoped: false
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
        let bar = resolve(&menus, &commands, &[]);
        assert_eq!(
            bar[0].lines,
            [Line::Command {
                id: "a/one".into(),
                title: "One".into(),
                on: false,
                keys: None,
                scoped: false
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
        let bar = resolve(&menus, &commands, &[]);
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
        let bar = resolve(&menus, &[], &[]);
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
        let bar = resolve(&menus, &[one, two], &["a/one".to_owned()]);
        assert_eq!(
            bar[0].lines,
            [
                Line::Command {
                    id: "a/one".into(),
                    title: "One".into(),
                    on: false,
                    keys: None,
                    scoped: true
                },
                Line::Command {
                    id: "a/two".into(),
                    title: "Two".into(),
                    on: false,
                    keys: Some("cmd-g".into()),
                    scoped: false
                },
            ]
        );
    }

    #[gpui::test]
    fn refresh_soon_is_gated_on_registry_ready(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(UiConfig::default());
            cx.set_global(PluginRegistry::default());
            assert!(!cx.global::<PluginRegistry>().ready);

            // Suppressed while plugins are still loading at startup.
            refresh_soon(cx);
            assert!(
                !cx.try_global::<Shown>().is_some_and(|s| s.pending),
                "refresh_soon must not schedule while !ready"
            );

            // Runs once startup finishes and ready is true.
            cx.global_mut::<PluginRegistry>().ready = true;
            refresh_soon(cx);
            assert!(cx.global::<Shown>().pending, "refresh_soon must schedule once ready");
        });
    }
}
