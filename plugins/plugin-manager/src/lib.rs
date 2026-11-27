//! The Plugins and Layout sections of Settings: see what's running,
//! customize any plugin with Claude, load (publish) changes to their source,
//! create new ones from an idea, and arrange the window: pick a layout and
//! open any panel in a pane.

mod log;

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};

const NAME_INPUT: &str = "new-plugin-name";
const IDEA_INPUT: &str = "new-plugin-idea";
const PLUGINS: &str = "hal.plugins/plugins";
/// The timer that draws the plugins' ages again.
const AGES_TIMER: &str = "ages";
/// The tiling layout, and its panel of settings (shown under the layouts).

#[derive(Default)]
struct Manager {
    /// The Plugins section shows the new plugin form instead of the list.
    creating: bool,
    expanded_error: Option<String>,
    /// The customized plugin whose "Reset" was clicked once.
    confirm_reset: Option<String>,
    name: String,
    idea: String,
    /// The Plugins section view that last took Settings' `setting` prop.
    took_prop: Option<u64>,
    /// The Log panes.
    logs: log::Logs,
    /// The timer set to draw the plugins' ages ("built 5 min ago") again,
    /// by token (see [`AGES_TIMER`]).
    ages_timer: Option<String>,
}
persist!(Manager { creating, name, idea });

impl Plugin for Manager {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(log::ID, "Plugins")
            .description("Manage, customize and create plugins; arrange the window")
            .settings("plugins", "Plugins", "puzzle")
            .setting("installed", "Installed plugins", "customize reload load changes publish live reload turn off disable reset update merge")
            .setting("new", "New plugin", "create build idea scaffold")
            .setting("toolchain", "Plugin toolchain", "rust wasm install remove compiler")
            .setting("logs", "Logs", "log app log debug output print stderr stdout disk file")
            .settings("layout", "Layout", "layout")
            .setting("layout", "Window layout", "tiling switch")
            .setting("panels", "Panels", "open in a pane sidebar terminal files")
            .command("open", "Plugins…", None)
            .command("new", "New plugin…", None)
            .command("log", "App log", None)
            .panel(log::PANEL, "Log")
            .viewer(log::ID, log::PANEL);
        for (name, title, defaults) in log::KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        // A log pane's lines need none: its own timer fetches them.
        interests::subscribe(&[
            // Plugins, their source and builds, layouts and panels, a log
            // pane's title (`plugins`, `plugin_sources`, `surfaces`,
            // `current_layout`).
            Interest::all(Topic::Plugins),
            // The panels Layout offers to open (`catalog`).
            Interest::all(Topic::Catalog),
            // Which of them are on screen (`shown`, from `views`).
            Interest::all(Topic::Views),
            // The toolchain and writing logs to disk (`toolchain`,
            // `log_to_disk`).
            Interest::all(Topic::Settings),
            // A log pane's keys (`keys_for`, read again when they change).
            Interest::all(Topic::Keybindings),
        ]);
        if let Some(saved) = util::restore(previous) {
            *self = saved;
        }
        // The app log, for pickers and ⌘K.
        self.logs.publish();
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        if caller.plugin.is_some() {
            return Err("Use the plugin enable action in Settings.".into());
        }
        let [id] = args.as_slice() else {
            return Err("Usage: enable <plugin id>".into());
        };
        if method != "enable" {
            return Err("Usage: enable <plugin id>".into());
        }
        let p = host::plugins()
            .into_iter()
            .find(|p| p.id == *id && !p.requirements.is_empty())
            .ok_or("No plugin with declared requirements has that id.")?;
        host::set_plugin_enabled(&p.id, true);
        Ok(format!("Checking requirements for {}. Read its status to verify enablement.", p.name))
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if let Some(log) = self.logs.render(view) {
            return log;
        }
        let hl = highlighted_setting(view);
        // Search opened Plugins at "New plugin" (or the list): show it, once
        // per view so "All plugins" still works.
        if view.surface == "plugins" && self.took_prop != Some(view.id) {
            self.took_prop = Some(view.id);
            match hl.as_deref() {
                Some("new") => self.creating = true,
                Some(_) => self.creating = false,
                None => {}
            }
        }
        let body = match view.surface.as_str() {
            "layout" => self.layout_tab(hl.as_deref()),
            _ if self.creating => self.create_tab(),
            _ => self.plugins_tab(hl.as_deref()),
        };
        div().size_full().scroll_y().p(18.).child(body)
    }

    fn render_item(&mut self, view: &ViewInfo, _list: &str, key: &str) -> El {
        self.logs.render_item(view, key)
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                self.logs.keybindings_changed();
                host::request_render();
            }
            HostEvent::ViewsChanged => self.logs.views_changed(),
            _ => {}
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) if self.logs.action(view, &a) => return,
            UiEvent::Action(a) => a,
            UiEvent::Timer(t) if log::Logs::is_timer(&t) => {
                self.logs.tick(&t);
                return;
            }
            // A key a Log pane asked for, while it has the keyboard.
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                self.logs.key(view, &key);
                return;
            }
            UiEvent::Command(c) => match c.as_str() {
                "open" => {
                    self.creating = false;
                    open_settings(Some(PLUGINS));
                    return;
                }
                "new" => {
                    self.creating = true;
                    open_settings(Some(PLUGINS));
                    host::set_timer(30, "focus-name");
                    return;
                }
                "log" => {
                    self.logs.action(view, "open-log");
                    return;
                }
                _ => return,
            },
            UiEvent::Timer(t) if t.starts_with(AGES_TIMER) => {
                // Rendering after this sets the next one. One a build
                // before this one set is left to lapse.
                if self.ages_timer.as_ref() == Some(&t) {
                    self.ages_timer = None;
                }
                return;
            }
            UiEvent::Timer(t) if t == "focus-name" => {
                host::focus_input(NAME_INPUT);
                return;
            }
            UiEvent::InputChanged(state) => {
                match state.id.as_str() {
                    NAME_INPUT => self.name = state.text,
                    IDEA_INPUT => self.idea = state.text,
                    _ => {}
                }
                return;
            }
            UiEvent::InputSubmit(state) => {
                if state.id == NAME_INPUT {
                    host::focus_input(IDEA_INPUT);
                } else {
                    self.create();
                }
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "new-plugin" => {
                self.creating = true;
                host::set_timer(30, "focus-name");
            }
            "back" => self.creating = false,
            "customize" => {
                host::close_modal();
                host::customize_plugin(arg);
            }
            "reload" => host::reload_plugin(arg),
            "live-on" => host::set_plugin_live_reload(arg, true),
            "live-off" => host::set_plugin_live_reload(arg, false),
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
            "setup-thread" => host::call_plugin("hal.onboarding", "setup-draft", &[arg.to_owned()]),
            "allow" | "disallow" => {
                // "<capability> <plugin id>".
                let Some((capability, plugin)) = arg.split_once(' ') else { return };
                if let Err(err) = host::set_capability(plugin, capability, name == "allow") {
                    host::log(&format!("[plugins] {err}"));
                }
            }
            "trust" | "distrust" => {
                if let Err(err) = host::set_project_trust(arg, name == "trust") {
                    host::log(&format!("[plugins] {err}"));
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
            "open-panel" => {
                host::close_modal();
                host::open(&Ref::panel(arg).as_string(), Placement::Auto);
            }
            "create" => self.create(),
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
        self.creating = false;
        host::close_modal();
    }

    /// The list says how long ago each plugin was built, and nothing else
    /// draws it again as time passes: a timer does, every minute, or every
    /// 10 s while one was built under a minute ago ("40 s ago").
    fn redraw_ages(&mut self, statuses: &[PluginStatus]) {
        if self.ages_timer.is_some() {
            return;
        }
        let now = host::now();
        let built = statuses.iter().filter_map(|p| p.build.as_ref()?.built_at);
        let Some(youngest) = built.map(|at| now.saturating_sub(at)).min() else { return };
        let token = timer_token(AGES_TIMER);
        host::set_timer(if youngest < 60 { 10_000 } else { 60_000 }, &token);
        self.ages_timer = Some(token);
    }

    fn plugins_tab(&mut self, hl: Option<&str>) -> El {
        let mut statuses = host::plugins();
        self.redraw_ages(&statuses);
        let sources = host::plugin_sources();
        let permissions = host::permissions();
        let has_unpublished = |id: &str| sources.iter().any(|s| s.id == id && s.unpublished);
        // Anything that needs attention first, changes waiting to load included.
        statuses.sort_by_key(|p| {
            let fine = p.update.is_none() && !p.paused && !has_unpublished(&p.id);
            (fine, !p.builtin, p.name.to_lowercase())
        });
        let mut col = div()
            .flex_col()
            .gap(8.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(12.)
                    .pb(4.)
                    .child(
                        text(
                            "Everything in this window is a plugin. Customize one and an agent edits its \
                             source; the window updates when the agent publishes the changes, or \
                             when you load them here.",
                        )
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color("text-muted"),
                    )
                    .child(primary_button("New plugin").flex_none().on_click("new-plugin")),
            )
            .child(toolchain_card(true))
            .child(self.logs_card(hl == Some("logs")))
            .when_some(projects_card(&host::project_trusts()), |d, card| d.child(card));
        // Built-ins share a source tree, so one banner covers them.
        let mut warnings: Vec<String> = Vec::new();
        for warning in statuses.iter().filter_map(|p| p.build.as_ref().and_then(off_main_warning)) {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        for warning in warnings {
            col = col.child(
                div()
                    .p(12.)
                    .rounded(10.)
                    .bg("surface")
                    .border_1()
                    .border_color("warning")
                    .flex_row()
                    .gap(8.)
                    .items_center()
                    .child(icon("alert").size(14.).text_color("warning").flex_none())
                    .child(text(warning).flex_1().min_w_0().text_xs().text_color("warning")),
            );
        }
        for p in statuses {
            let (badge, color) = match p.state {
                PluginState::Loaded if p.paused => ("paused", "warning"),
                PluginState::Loaded if p.error.is_some() => ("build failed", "warning"),
                PluginState::Loaded => ("running", "success"),
                PluginState::Building => ("building…", "info"),
                // New, waiting to be published (Load changes).
                PluginState::Failed if p.error.is_none() && p.build.is_none() => {
                    ("not loaded", "text-faint")
                }
                PluginState::Failed => ("failed", "danger"),
                PluginState::Disabled => ("off", "text-faint"),
            };
            let error_open = self.expanded_error.as_deref() == Some(p.id.as_str());
            let source = sources.iter().find(|s| s.id == p.id);
            let unpublished = source.is_some_and(|s| s.unpublished);
            let live = source.is_some_and(|s| s.live_reload);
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex_row()
                                            .items_center()
                                            .gap(8.)
                                            .child(text(p.name.clone()).text_sm().medium().truncate())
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
                                            }),
                                    )
                                    .child(text(p.id.clone()).text_xs().mono().text_color("text-faint").truncate()),
                            )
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
                                        .tooltip("Open a thread on this plugin's source")
                                        .on_click(action("customize", &p.id)),
                                )
                            })
                            .child(
                                icon_button("list")
                                    .tooltip("Log: what it printed, and the app's lines about it")
                                    .on_click(action("open-log", &p.id)),
                            )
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
                    .when(!p.requirements.is_empty(), |d| d.child(setup::requirements(&p))
                        .when(p.setup_error.is_some(), |d| d.child(ghost_button("Open setup draft").on_click(action("setup-thread",&p.id)))))
                    .when(!p.description.is_empty(), |d| {
                        d.child(text(p.description.clone()).text_xs().text_color("text-muted"))
                    })
                    .when_some(
                        permissions.iter().find(|x| x.id == p.id).and_then(permissions_row),
                        |d, row| d.child(row),
                    )
                    .when(p.build.is_some() || source.is_some(), |d| {
                        d.child(
                            div()
                                .flex_row()
                                .items_center()
                                .gap(8.)
                                .child(match &p.build {
                                    Some(build) => build_row(&p, build, unpublished).flex_1().min_w_0(),
                                    None => div().flex_1(),
                                })
                                .when(source.is_some(), |d| d.child(live_reload_toggle(&p.id, live))),
                        )
                    })
                    .when(unpublished, |d| d.child(unpublished_row(&p, live)))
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

    /// Where the logs are: the app's, each plugin's (its card's Log button),
    /// and the switch for writing them to disk.
    fn logs_card(&self, highlighted: bool) -> El {
        div()
            .p(12.)
            .rounded(10.)
            .bg("surface")
            .border_1()
            .border_color(if highlighted { "accent" } else { "border" })
            .flex_col()
            .gap(6.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(icon("list").size(14.).text_color("text-faint").flex_none())
                    .child(text("Logs").text_sm().medium().flex_1())
                    .child(ghost_button("App log").on_click("open-log")),
            )
            .child(
                text(
                    "The app's log has what it said about builds, loads, crashes and errors. Each \
                     plugin's Log button shows what it printed, with the app's lines about it. \
                     The agent can read them with `hal log`.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(log::Logs::disk_bar())
    }

    fn layout_tab(&self, hl: Option<&str>) -> El {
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
                .child(icon("layout").size(14.).text_color(if on {
                    "accent"
                } else {
                    "text-faint"
                }))
                .child(
                    div()
                        .flex_col()
                        .child(text(s.title.clone()).text_sm().medium())
                        .child(text(s.description.clone()).text_xs().text_color("text-muted")),
                )
        });
        let panels = host::catalog()
            .into_iter()
            .filter(|i| i.entry.reference.starts_with("panel:"))
            // Parts of a conversation pane, not worth a pane of their own.
            .filter(|i| {
                !i.entry.reference.starts_with("panel:hal.conversation/")
                    && i.entry.reference != "panel:hal.composer/composer"
            })
            .map(|item| {
                let id = item.entry.reference.trim_start_matches("panel:").to_owned();
                let on = shown(&item.entry.reference);
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .py(4.)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .child(text(item.entry.title).text_sm())
                            .child(text(id.clone()).text_xs().mono().text_color("text-faint")),
                    )
                    .child(if on {
                        text("Open").text_xs().text_color("text-faint")
                    } else {
                        ghost_button("Open in a pane").on_click(action("open-panel", &id))
                    })
            });
        div()
            .flex_col()
            .gap(14.)
            .child(settings_heading("Layout", hl == Some("layout")))
            .child(div().flex_col().gap(6.).children(layouts))
            .child(settings_heading("Panels", hl == Some("panels")))
            .child(
                text("Any plugin's panel can go in a pane. You can also pick one from a pane's menu or ⌘K.")
                    .text_xs()
                    .text_color("text-muted"),
            )
            .child(div().flex_col().children(panels))
    }

    fn create_tab(&self) -> El {
        div()
            .flex_col()
            .gap(10.)
            .child(
                div().flex_row().child(ghost_button("‹ All plugins").on_click("back")),
            )
            .child(toolchain_card(false))
            .child(
                text(
                    "Describe what you want. Halicarnassus scaffolds a plugin, opens it in a pane, \
                     and opens a thread that builds it. The pane updates each time the agent \
                     publishes a round of changes.",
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
                    primary_button("Create with agent")
                        .when(self.idea.trim().is_empty(), |d| d.opacity(0.5))
                        .on_click("create"),
                ),
            )
    }
}

/// Its source changed since the running build (or it hasn't loaded yet):
/// saving doesn't load anything, so offer to.
fn unpublished_row(p: &PluginStatus, live: bool) -> El {
    let (title, detail) = if p.build.is_none() {
        ("Not loaded yet", "Its source hasn't been built and loaded.")
    } else if live {
        ("Unpublished changes", "Live reload loads them once they build.")
    } else {
        ("Unpublished changes", "Saved edits to its source aren't running yet.")
    };
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .p(8.)
        .rounded(8.)
        .bg("surface-raised")
        .child(icon("alert").size(12.).text_color("warning").flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .child(text(title).text_xs().medium().text_color("warning"))
                .child(text(detail).text_xs().text_color("text-muted")),
        )
        .child(
            primary_button("Load changes")
                .flex_none()
                .tooltip("Build its source now and swap the build in (the old one keeps running if it fails)")
                .on_click(action("reload", &p.id)),
        )
}

/// "Live reload" with a check: when on, saving the plugin's source rebuilds
/// and reloads it right away.
fn live_reload_toggle(id: &str, on: bool) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(6.)
        .py(2.)
        .rounded(6.)
        .hover(|s| s.bg("surface-hover"))
        .tooltip(if on {
            "Saving its source rebuilds and reloads it right away. Click to wait for Load changes instead."
        } else {
            "Rebuild and reload it every time its source is saved, instead of waiting for Load changes \
             (handy for tweaking a theme or layout by hand)"
        })
        .on_click(action(if on { "live-off" } else { "live-on" }, id))
        .child(
            div()
                .size(12.)
                .rounded(3.)
                .border_1()
                .border_color(if on { "accent" } else { "border-strong" })
                .when(on, |d| d.bg("accent"))
                .flex_row()
                .items_center()
                .justify_center()
                .when(on, |d| d.child(icon("check").size(10.).text_color("app-bg"))),
        )
        .child(text("Live reload").text_xs().text_color(if on { "text" } else { "text-faint" }))
}

/// A newer built-in that couldn't be merged into the user's copy by itself.
fn update_card(id: &str, update: &PluginUpdate) -> El {
    let detail = if update.conflicts.is_empty() {
        "The new version merges cleanly with your changes, but the result doesn't build.".to_owned()
    } else {
        format!("The new version and your changes overlap in {}.", update.conflicts.join(", "))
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
                "{detail} Your copy keeps running until it's merged. An agent can finish the merge: it \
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
                primary_button("Merge with agent").on_click(action("merge-update", id)),
            ),
        )
}

/// Where plugins get built: the Rust toolchain, with a one-click install.
/// `full` also shows the compact ready state (the Create tab hides it).
fn toolchain_card(full: bool) -> El {
    let tc = host::toolchain();
    let card = || div().p(12.).rounded(10.).border_1().flex_col().gap(8.);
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
                    d.child(
                        ghost_button("Remove")
                            .tooltip("Delete the private toolchain")
                            .on_click("remove-toolchain"),
                    )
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

/// A plugin's capabilities the user decides on, and its project's trust,
/// as chips that switch them. None when there's nothing to decide.
fn permissions_row(p: &PluginPermissions) -> Option<El> {
    if p.capabilities.is_empty() && p.project.is_none() {
        return None;
    }
    let mut row = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .child(text("May").text_xs().text_color("text-faint"));
    if let Some(folder) = &p.project {
        // Only a trusted project's plugins load, so this is on.
        row = row.child(
            chip("check", &format!("load from {}", folder_name(folder)), "success")
                .tooltip(format!(
                    "You trust the plugins of {folder}. Click to stop: they unload, and you can \
                 trust them again under Project plugins."
                ))
                .on_click(action("distrust", folder)),
        );
    }
    for c in &p.capabilities {
        let label = capability_label(&c.name);
        let (glyph, color, tip, next) = match c.state {
            CapabilityState::Allowed => {
                ("check", "success", "Allowed. Click to stop allowing it.", "disallow")
            }
            CapabilityState::Declined | CapabilityState::Unavailable => {
                ("x", "text-faint", "Not allowed. Click to allow it.", "allow")
            }
            CapabilityState::Unasked => (
                "help",
                "text-faint",
                "Not asked yet: the plugin asks when it first needs it. Click to allow it now.",
                "allow",
            ),
            CapabilityState::Waiting => {
                ("help", "info", "Being asked now. Click to allow it.", "allow")
            }
        };
        row = row.child(
            chip(glyph, label, color)
                .tooltip(tip)
                .on_click(action(next, format!("{} {}", c.name, p.id))),
        );
    }
    Some(row)
}

/// One switch of [`permissions_row`] or [`projects_card`].
fn chip(glyph: &str, label: &str, color: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(6.)
        .py(2.)
        .rounded(4.)
        .bg("surface-raised")
        .hover(|s| s.bg("surface-hover"))
        .text_xs()
        .text_color(color)
        .child(icon(glyph).size(11.))
        .child(text(label.to_owned()))
}

/// What the user is asked to let a plugin do, finishing "May …".
fn capability_label(name: &str) -> &str {
    match name {
        "process" => "run processes",
        "read-files" => "read files",
        "write-files" => "write files",
        "threads" => "drive threads",
        "web" => "open web pages",
        "local-network" => "reach local servers",
        other => other,
    }
}

fn folder_name(folder: &str) -> &str {
    folder.trim_end_matches('/').rsplit('/').next().unwrap_or(folder)
}

/// The projects you've said whether to trust the plugins of, each with a
/// switch: the only way back to one you said no to, since its plugins
/// aren't listed. None when there are none.
fn projects_card(trusts: &[ProjectTrust]) -> Option<El> {
    if trusts.is_empty() {
        return None;
    }
    let mut card = div()
        .p(12.)
        .rounded(10.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_col()
        .gap(6.)
        .child(text("Project plugins").text_sm().medium())
        .child(
            text(
                "Projects can bring their own plugins. They load only from projects you trust, \
                 and get what you allowed when you trusted it.",
            )
            .text_xs()
            .text_color("text-muted"),
        );
    for t in trusts {
        let (glyph, label, color, next, tip) = if t.trusted {
            ("check", "trusted", "success", "distrust", "Click to stop: its plugins unload.")
        } else {
            (
                "x",
                "not trusted",
                "text-faint",
                "trust",
                "Click to trust it: its plugins build and load.",
            )
        };
        card = card.child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_col()
                        .child(text(folder_name(&t.folder).to_owned()).text_xs())
                        .child(
                            text(t.folder.clone())
                                .text_xs()
                                .mono()
                                .text_color("text-faint")
                                .truncate(),
                        ),
                )
                .child(
                    chip(glyph, label, color)
                        .flex_none()
                        .tooltip(tip)
                        .on_click(action(next, &t.folder)),
                ),
        );
    }
    Some(card)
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

export_plugin!(Manager);

// ---- Build info --------------------------------------------------------------------

/// "tasks worktree, tasks @ 1a2b3c4" or "main @ 7a83742".
fn checkout_label(git: &SourceGit) -> String {
    let at = format!("{} @ {}", git.branch.as_deref().unwrap_or("detached"), git.commit);
    match &git.main_checkout {
        Some(_) => format!("{} worktree, {at}", git.root.rsplit('/').next().unwrap_or(&git.root)),
        None => at,
    }
}

/// "v0.1.0 · built 2 min ago · tasks worktree, tasks @ 1a2b3c4 · 3 uncommitted
/// changes", with where it came from in the tooltip.
fn build_row(p: &PluginStatus, build: &PluginBuild, unpublished: bool) -> El {
    let mut parts = Vec::new();
    if !p.version.is_empty() {
        parts.push(format!("v{}", p.version));
    }
    parts.push(match build.built_at {
        Some(at) => format!("built {}", util::ago(at, host::now())),
        None => "built at an unknown time".into(),
    });
    if let Some(git) = &build.git {
        parts.push(checkout_label(git));
        match git.uncommitted {
            Some(0) | None => {}
            Some(1) => parts.push("1 uncommitted change".into()),
            Some(n) => parts.push(format!("{n} uncommitted changes")),
        }
    }
    let mut tip = Vec::new();
    if let Some(dir) = &p.source_dir {
        tip.push(format!("Source: {dir}"));
    }
    tip.push(format!("Running: {}", build.wasm));
    tip.push(
        if build.fresh { "Built by this app" } else { "Already built when the app loaded it" }
            .to_owned(),
    );
    // Off main is flagged once, in a banner above the cards.
    // Unpublished changes get a row of their own below.
    let color = if unpublished { "warning" } else { "text-faint" };
    text(parts.join(" · ")).text_xs().text_color(color).truncate().tooltip(tip.join("\n"))
}

/// Why a built-in's source is out of the ordinary (`plugin-build.off-main`).
fn off_main_warning(build: &PluginBuild) -> Option<String> {
    let git = build.git.as_ref().filter(|_| build.off_main)?;
    let from = match (&git.main_checkout, &git.branch) {
        (Some(_), Some(branch)) => format!(
            "the {} worktree (branch {branch}), not the main checkout",
            git.root.rsplit('/').next().unwrap_or(&git.root)
        ),
        (Some(_), None) => format!("the worktree {}, not the main checkout", git.root),
        (None, Some(branch)) => format!("branch {branch}, not the default branch"),
        (None, None) => format!("a detached HEAD ({}), not the default branch", git.commit),
    };
    Some(format!(
        "Built-in plugins are built from {from}: fixes that land on main won't reach this app."
    ))
}
