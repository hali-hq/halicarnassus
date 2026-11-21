//! The Plugins panel: see what's running, customize any plugin with Claude
//! (edits hot-reload), create new ones from an idea, and rearrange the window:
//! pick a layout and choose which panel fills each region. Also the app's
//! settings (which Claude config folder sessions use).

use hal_sdk::*;

const NAME_INPUT: &str = "new-plugin-name";
const IDEA_INPUT: &str = "new-plugin-idea";
const CLAUDE_DIR_INPUT: &str = "claude-config-dir";

/// Regions the built-in layouts use, with what goes there by default.
const REGIONS: &[(&str, &str, &str)] = &[
    ("sidebar", "Sidebar", "hal.sidebar/threads"),
    ("header", "Title bar", "hal.conversation/header"),
    ("conversation", "Conversation", "hal.conversation/transcript"),
    ("composer", "Composer", "hal.composer/composer"),
    ("aside", "Side panel", ""),
];

#[derive(Default, Clone, Copy, PartialEq)]
enum Tab {
    #[default]
    Plugins,
    Layout,
    Create,
    Settings,
}
persist_enum!(Tab { Plugins, Layout, Create, Settings });

#[derive(Default)]
struct Manager {
    tab: Tab,
    expanded_error: Option<String>,
    region_menu: Option<String>,
    /// The customized plugin whose "Reset" was clicked once.
    confirm_reset: Option<String>,
    name: String,
    idea: String,
    /// What's typed in the Claude folder field.
    claude_dir: String,
    /// Why the last folder change was refused.
    claude_dir_error: Option<String>,
}
persist!(Manager { tab, name, idea });

impl Plugin for Manager {
    fn manifest(&self) -> Manifest {
        manifest("hal.plugins", "Plugins")
            .description("Manage, customize and create plugins; arrange the window")
            .panel("plugins", "Plugins")
            .command("open", "Plugins…", Some("cmd-,"))
            .command("new", "New plugin…", None)
            .command("settings", "Settings…", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(saved) = util::restore(previous) {
            *self = saved;
        }
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let in_modal = prop(view, "modal").is_some();
        let body = match self.tab {
            Tab::Plugins => self.plugins_tab(),
            Tab::Layout => self.layout_tab(),
            Tab::Create => self.create_tab(),
            Tab::Settings => self.settings_tab(),
        };
        div()
            .w_full()
            .when(in_modal, |d| {
                d.max_h(620.)
                    .rounded(14.)
                    .bg("surface-raised")
                    .border_1()
                    .border_color("border-strong")
                    .shadow()
            })
            .when(!in_modal, |d| d.h_full())
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .px(18.)
                    .pt(16.)
                    .pb(10.)
                    .flex_col()
                    .gap(10.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(icon("puzzle").size(16.).text_color("accent"))
                            .child(text("Plugins").text_base().semibold())
                            .child(div().flex_1())
                            .when(in_modal, |d| {
                                d.child(icon_button("x").tooltip("Close").on_click("close"))
                            }),
                    )
                    .child(
                        text(
                            "Everything in this window is a plugin. Customize one and Claude edits its \
                             source; the window updates as soon as it rebuilds.",
                        )
                        .text_xs()
                        .text_color("text-muted"),
                    )
                    .child(
                        div()
                            .flex_row()
                            .gap(4.)
                            .child(tab_button("Installed", Tab::Plugins, self.tab, "tab:plugins"))
                            .child(tab_button("Layout", Tab::Layout, self.tab, "tab:layout"))
                            .child(tab_button("New plugin", Tab::Create, self.tab, "tab:create"))
                            .child(tab_button("Settings", Tab::Settings, self.tab, "tab:settings")),
                    ),
            )
            .child(
                div()
                    .id("plugins-body")
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .px(18.)
                    .pb(18.)
                    .border_t(1.)
                    .border_color("border")
                    .pt(12.)
                    .child(body),
            )
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) => a,
            UiEvent::Command(c) => match c.as_str() {
                "open" => {
                    host::open_modal("hal.plugins/plugins", "{\"modal\":\"true\"}");
                    return;
                }
                "new" => {
                    self.tab = Tab::Create;
                    host::open_modal("hal.plugins/plugins", "{\"modal\":\"true\"}");
                    host::set_timer(30, "focus-name");
                    return;
                }
                "settings" => {
                    self.tab = Tab::Settings;
                    host::open_modal("hal.plugins/plugins", "{\"modal\":\"true\"}");
                    return;
                }
                _ => return,
            },
            UiEvent::Timer(t) if t == "focus-name" => {
                host::focus_input(NAME_INPUT);
                return;
            }
            UiEvent::InputChanged(state) => {
                match state.id.as_str() {
                    NAME_INPUT => self.name = state.text,
                    IDEA_INPUT => self.idea = state.text,
                    CLAUDE_DIR_INPUT => {
                        self.claude_dir = state.text;
                        self.claude_dir_error = None;
                    }
                    _ => {}
                }
                return;
            }
            UiEvent::InputSubmit(state) => {
                if state.id == NAME_INPUT {
                    host::focus_input(IDEA_INPUT);
                } else if state.id == CLAUDE_DIR_INPUT {
                    self.use_typed_claude_dir();
                } else {
                    self.create();
                }
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "close" => host::close_modal(),
            "tab" => {
                self.tab = match arg {
                    "layout" => Tab::Layout,
                    "create" => Tab::Create,
                    "settings" => Tab::Settings,
                    _ => Tab::Plugins,
                };
                self.region_menu = None;
            }
            "customize" => {
                host::close_modal();
                host::customize_plugin(arg);
            }
            "reload" => host::reload_plugin(arg),
            "merge-update" => {
                host::close_modal();
                host::merge_plugin_update(arg);
            }
            "reset" => {
                // Two clicks: the first arms the button.
                if self.confirm_reset.as_deref() == Some(arg) {
                    host::reset_plugin(arg);
                    self.confirm_reset = None;
                } else {
                    self.confirm_reset = Some(arg.to_owned());
                }
            }
            "enable" => host::set_plugin_enabled(arg, true),
            "disable" => host::set_plugin_enabled(arg, false),
            "toggle-error" => {
                self.expanded_error = if self.expanded_error.as_deref() == Some(arg) {
                    None
                } else {
                    Some(arg.to_owned())
                };
            }
            "layout" => host::set_layout(arg),
            "region-menu" => {
                self.region_menu = if self.region_menu.as_deref() == Some(arg) {
                    None
                } else {
                    Some(arg.to_owned())
                };
            }
            "close-menu" => self.region_menu = None,
            "assign" => {
                // "assign:<region>=<panel or empty>"
                if let Some((region, panel)) = arg.split_once('=') {
                    host::set_region_panel(region, (!panel.is_empty()).then_some(panel));
                }
                self.region_menu = None;
            }
            "create" => self.create(),
            // "claude-dir:<path>"; an empty path is the default.
            "claude-dir" => self.set_claude_dir(arg),
            "use-claude-dir" => self.use_typed_claude_dir(),
            "install-toolchain" => host::install_toolchain(),
            "remove-toolchain" => host::remove_toolchain(),
            _ => {}
        }
    }
}

impl Manager {
    fn create(&mut self) {
        if self.idea.trim().is_empty() {
            host::focus_input(IDEA_INPUT);
            return;
        }
        host::create_plugin(self.name.trim(), self.idea.trim());
        host::set_input_text(NAME_INPUT, "");
        host::set_input_text(IDEA_INPUT, "");
        self.name.clear();
        self.idea.clear();
        self.tab = Tab::Plugins;
        host::close_modal();
    }

    /// The typed folder (empty does nothing; the default has its own row).
    fn use_typed_claude_dir(&mut self) {
        let dir = self.claude_dir.trim().to_owned();
        if !dir.is_empty() {
            self.set_claude_dir(&dir);
        }
    }

    fn set_claude_dir(&mut self, dir: &str) {
        match host::set_claude_config_dir(Some(dir)) {
            Ok(()) => {
                self.claude_dir_error = None;
                self.claude_dir.clear();
                host::set_input_text(CLAUDE_DIR_INPUT, "");
            }
            Err(err) => self.claude_dir_error = Some(err),
        }
    }

    fn settings_tab(&self) -> El {
        let config = host::claude_config();
        let mut choices = config.found.clone();
        if !choices.contains(&config.default_dir) {
            choices.insert(0, config.default_dir.clone());
        }
        let options = choices.into_iter().map(|dir| {
            let on = dir == config.current;
            let is_default = dir == config.default_dir;
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(10.)
                .py(8.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                // The default is stored as "nothing chosen", so it keeps following
                // the environment the app was started in.
                .on_click(action("claude-dir", if is_default { "" } else { &dir }))
                .child(icon(if on { "check" } else { "folder" }).size(14.).text_color(if on {
                    "accent"
                } else {
                    "text-faint"
                }))
                .child(text(dir.clone()).flex_1().min_w_0().truncate().text_sm().mono())
                .when(is_default, |d| d.child(text("default").text_xs().text_color("text-faint")))
        });
        div()
            .flex_col()
            .gap(10.)
            .child(section("Claude config folder"))
            .child(
                text(
                    "The folder Claude Code keeps its login, settings, skills and sessions in \
                     (CLAUDE_CONFIG_DIR). Pick another to use a different account or setup. Threads \
                     carry over: when one continues, its session is copied into the new folder. \
                     Turns already running finish in the old one.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(div().flex_col().gap(6.).children(options))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div().flex_1().min_w_0().child(field(
                            text_input(CLAUDE_DIR_INPUT, "Another folder, e.g. ~/.claude-work").max_lines(1),
                        )),
                    )
                    .child(
                        primary_button("Use")
                            .when(self.claude_dir.trim().is_empty(), |d| d.opacity(0.5))
                            .on_click("use-claude-dir"),
                    ),
            )
            .when_some(self.claude_dir_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
    }

    fn plugins_tab(&self) -> El {
        let mut statuses = host::plugins();
        // Anything that needs attention first.
        statuses.sort_by_key(|p| (p.update.is_none() && !p.paused, !p.builtin, p.name.to_lowercase()));
        let mut col = div().flex_col().gap(8.).child(toolchain_card(true));
        for p in statuses {
            let (badge, color) = match p.state {
                PluginState::Loaded if p.paused => ("paused", "warning"),
                PluginState::Loaded if p.error.is_some() => ("build failed", "warning"),
                PluginState::Loaded => ("running", "success"),
                PluginState::Building => ("building…", "info"),
                PluginState::Failed => ("failed", "danger"),
                PluginState::Disabled => ("off", "text-faint"),
            };
            let error_open = self.expanded_error.as_deref() == Some(p.id.as_str());
            col = col.child(
                div()
                    .p(12.)
                    .rounded(10.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .flex_col()
                    .gap(6.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(text(p.name.clone()).text_sm().medium())
                            .child(text(p.id.clone()).text_xs().mono().text_color("text-faint"))
                            .child(
                                div()
                                    .px(6.)
                                    .rounded(4.)
                                    .text_xs()
                                    .text_color(color)
                                    .bg("surface-raised")
                                    .child(badge),
                            )
                            .when(!p.builtin, |d| {
                                d.child(text("yours").text_xs().text_color("accent"))
                            })
                            .when(p.customized, |d| {
                                d.child(text("customized").text_xs().text_color("accent"))
                            })
                            .child(div().flex_1())
                            .when(p.customized, |d| {
                                let armed = self.confirm_reset.as_deref() == Some(p.id.as_str());
                                d.child(
                                    ghost_button(if armed { "Really reset?" } else { "Reset" })
                                        .tooltip("Go back to the built-in (your copy is kept in a backup folder)")
                                        .on_click(action("reset", &p.id)),
                                )
                            })
                            .when(p.has_source, |d| {
                                d.child(
                                    primary_button("Customize")
                                        .tooltip("Open a Claude thread on this plugin's source")
                                        .on_click(action("customize", &p.id)),
                                )
                            })
                            .child(
                                icon_button("refresh")
                                    .tooltip("Rebuild and reload")
                                    .on_click(action("reload", &p.id)),
                            )
                            .child(if p.state == PluginState::Disabled {
                                ghost_button("Turn on").on_click(action("enable", &p.id))
                            } else {
                                ghost_button("Turn off").on_click(action("disable", &p.id))
                            }),
                    )
                    .when(!p.description.is_empty(), |d| {
                        d.child(text(p.description.clone()).text_xs().text_color("text-muted"))
                    })
                    .when(p.paused, |d| {
                        d.child(
                            text(
                                "Your copy doesn't load, so the built-in version is running in its \
                                 place. Customize to fix it, or Reset to go back to the built-in.",
                            )
                            .text_xs()
                            .text_color("warning"),
                        )
                    })
                    .when_some(p.update.clone(), |d, update| d.child(update_card(&p.id, &update)))
                    .when_some(p.error.clone(), |d, err| {
                        let first = err.lines().next().unwrap_or_default().to_owned();
                        d.child(
                            div()
                                .flex_col()
                                .gap(4.)
                                .child(
                                    div()
                                        .flex_row()
                                        .gap(6.)
                                        .text_xs()
                                        .text_color("danger")
                                        .on_click(action("toggle-error", &p.id))
                                        .child(icon(if error_open { "chevron-down" } else { "chevron-right" }).size(12.))
                                        .child(text(first).truncate()),
                                )
                                .when(error_open, |d| {
                                    d.child(
                                        div()
                                            .p(8.)
                                            .rounded(6.)
                                            .bg("code-bg")
                                            .text_xs()
                                            .mono()
                                            .text_color("text-muted")
                                            .child(sel_text(err)),
                                    )
                                }),
                        )
                    }),
            );
        }
        col
    }

    fn layout_tab(&self) -> El {
        let surfaces = host::surfaces();
        let current = host::current_layout();
        let layouts = surfaces.iter().filter(|s| s.is_layout).map(|s| {
            let on = s.id == current;
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .p(10.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(action("layout", &s.id))
                .child(icon("layout").size(14.).text_color(if on { "accent" } else { "text-faint" }))
                .child(
                    div()
                        .flex_col()
                        .child(text(s.title.clone()).text_sm().medium())
                        .child(text(s.description.clone()).text_xs().text_color("text-muted")),
                )
        });
        let panels: Vec<&SurfaceRef> = surfaces.iter().filter(|s| !s.is_layout).collect();
        let regions = REGIONS.iter().map(|(region, label, default)| {
            let assigned = host::region_panel(region);
            let shown = assigned.clone().unwrap_or_else(|| {
                if default.is_empty() { "empty".into() } else { format!("default ({default})") }
            });
            let open = self.region_menu.as_deref() == Some(*region);
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .py(4.)
                .child(text(*label).w(110.).flex_none().text_sm().text_color("text-muted"))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_row()
                                .items_center()
                                .gap(6.)
                                .px(10.)
                                .py(5.)
                                .rounded(6.)
                                .bg("surface")
                                .border_1()
                                .border_color("border")
                                .hover(|s| s.bg("surface-hover"))
                                .on_click(action("region-menu", region))
                                .child(text(shown).flex_1().min_w_0().truncate().text_sm().mono())
                                .child(icon("chevron-down").size(12.).text_color("text-faint")),
                        )
                        .when(open, |d| {
                            let mut menu = overlay(OverlayAnchor::BelowLeft)
                                .on_click_outside("close-menu")
                                .mt(4.)
                                .w(380.)
                                .max_h(300.)
                                .id(format!("region-menu-{region}"))
                                .scroll_y()
                                .p(4.)
                                .rounded(10.)
                                .bg("surface-raised")
                                .border_1()
                                .border_color("border-strong")
                                .shadow()
                                .flex_col()
                                .child(menu_item(
                                    if default.is_empty() { "Empty" } else { "Default" },
                                    default,
                                    assigned.is_none(),
                                    format!("assign:{region}="),
                                ));
                            for panel in &panels {
                                menu = menu.child(menu_item(
                                    &panel.title,
                                    &panel.id,
                                    assigned.as_deref() == Some(panel.id.as_str()),
                                    format!("assign:{region}={}", panel.id),
                                ));
                            }
                            d.child(menu)
                        }),
                )
        });
        div()
            .flex_col()
            .gap(14.)
            .child(section("Layout"))
            .child(div().flex_col().gap(6.).children(layouts))
            .child(section("Regions"))
            .child(
                text("Layouts are made of regions. Put any plugin's panel in any region.")
                    .text_xs()
                    .text_color("text-muted"),
            )
            .child(div().flex_col().children(regions))
    }

    fn create_tab(&self) -> El {
        div()
            .flex_col()
            .gap(10.)
            .child(toolchain_card(false))
            .child(
                text(
                    "Describe what you want. Halicarnassus scaffolds a plugin, shows it in the side \
                     panel, and opens a Claude thread that builds it. Every save updates the window.",
                )
                .text_sm()
                .text_color("text-muted"),
            )
            .child(section("Name"))
            .child(field(text_input(NAME_INPUT, "e.g. Cost tracker").max_lines(1)))
            .child(section("Idea"))
            .child(field(
                text_input(
                    IDEA_INPUT,
                    "e.g. A panel that charts how much each thread has cost, with a total for today",
                )
                .max_lines(6),
            ))
            .child(
                div().flex_row().child(div().flex_1()).child(
                    primary_button("Create with Claude")
                        .when(self.idea.trim().is_empty(), |d| d.opacity(0.5))
                        .on_click("create"),
                ),
            )
    }
}

/// A newer built-in that couldn't be merged into the user's copy by itself.
fn update_card(id: &str, update: &PluginUpdate) -> El {
    let detail = if update.conflicts.is_empty() {
        "The new version merges cleanly with your changes, but the result doesn't build.".to_owned()
    } else {
        format!(
            "The new version and your changes overlap in {}.",
            update.conflicts.join(", ")
        )
    };
    div()
        .p(10.)
        .rounded(8.)
        .bg("accent-soft")
        .border_1()
        .border_color(faded("accent", 0.4))
        .flex_col()
        .gap(6.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(icon("refresh").size(12.).text_color("accent"))
                .child(text("An update to this built-in needs merging").text_sm().medium()),
        )
        .child(
            text(format!(
                "{detail} Your copy keeps running until it's merged. Claude can finish the merge: it \
                 keeps your changes, adopts the new version's, and makes it build. A backup of your \
                 copy is kept."
            ))
            .text_xs()
            .text_color("text-muted"),
        )
        .when_some(update.build_error.clone(), |d, err| {
            d.child(
                div()
                    .p(8.)
                    .rounded(6.)
                    .bg("code-bg")
                    .text_xs()
                    .mono()
                    .text_color("text-muted")
                    .child(sel_text(err.lines().take(12).collect::<Vec<_>>().join("\n"))),
            )
        })
        .child(
            div().flex_row().child(
                primary_button("Merge with Claude").on_click(action("merge-update", id)),
            ),
        )
}

/// Where plugins get built: the Rust toolchain, with a one-click install.
/// `full` also shows the compact ready state (the Create tab hides it).
fn toolchain_card(full: bool) -> El {
    let tc = host::toolchain();
    let card = || {
        div()
            .p(12.)
            .rounded(10.)
            .border_1()
            .flex_col()
            .gap(8.)
    };
    match tc.state {
        ToolchainState::Ready => {
            if !full {
                return div();
            }
            let who = if tc.managed { "installed by Halicarnassus" } else { "your Rust" };
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(4.)
                .text_xs()
                .text_color("text-faint")
                .child(icon("check").size(12.).text_color("success"))
                .child(text(format!("Plugin toolchain ready: Rust {} ({who})", tc.version)))
                .child(div().flex_1())
                .when(tc.managed, |d| {
                    d.child(ghost_button("Remove").tooltip("Delete the private toolchain").on_click("remove-toolchain"))
                })
        }
        ToolchainState::Installing => card()
            .bg("surface")
            .border_color("border")
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(spinner())
                    .child(text("Installing the plugin toolchain…").text_sm().medium()),
            )
            .child(text(tc.detail).text_xs().mono().text_color("text-muted").truncate()),
        ToolchainState::Missing | ToolchainState::Failed => {
            let failed = tc.state == ToolchainState::Failed;
            card()
                .bg(if failed { "danger-soft" } else { "accent-soft" })
                .border_color(faded(if failed { "danger" } else { "accent" }, 0.4))
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .child(icon("code").size(14.).text_color(if failed { "danger" } else { "accent" }))
                        .child(
                            text(if failed {
                                "Installing the plugin toolchain failed"
                            } else {
                                "Customizing and creating plugins needs a Rust compiler"
                            })
                            .text_sm()
                            .medium(),
                        ),
                )
                .child(
                    text(
                        "Halicarnassus can install a private copy (minimal Rust with the WebAssembly \
                         target, about 425 MB on disk, once). It lives in the app's data folder: no \
                         Xcode, no admin password, nothing else on your Mac changes.",
                    )
                    .text_xs()
                    .text_color("text-muted"),
                )
                .when(!tc.detail.is_empty(), |d| {
                    d.child(text(tc.detail.clone()).text_xs().mono().text_color("text-faint"))
                })
                .child(
                    div().flex_row().child(
                        primary_button(if failed { "Try again" } else { "Install toolchain" })
                            .on_click("install-toolchain"),
                    ),
                )
        }
    }
}

fn tab_button(label: &str, tab: Tab, current: Tab, act: &str) -> El {
    let on = tab == current;
    div()
        .px(10.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .when(on, |d| d.bg("surface-hover").text_color("text"))
        .when(!on, |d| d.text_color("text-muted"))
        .hover(|s| s.text_color("text"))
        .on_click(act)
        .child(label)
}

fn section(label: &str) -> El {
    text(label).text_xs().semibold().text_color("text-faint")
}

fn field(input: El) -> El {
    div()
        .px(10.)
        .py(8.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(input)
}

fn menu_item(title: &str, detail: &str, selected: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(6.)
        .rounded(6.)
        .text_sm()
        .when(selected, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(text(title.to_owned()).flex_none())
        .child(
            text(detail.to_owned())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .mono()
                .text_color("text-faint"),
        )
}

export_plugin!(Manager);
