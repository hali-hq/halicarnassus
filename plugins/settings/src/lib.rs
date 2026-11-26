//! Settings (⌘,): a list of sections on the left and the picked one beside
//! it. Sections come from plugins: any manifest can add one with
//! `.settings(panel, title, icon)`, and its panel is mounted here. This
//! plugin adds the Claude section itself (config folder, prompt cache, idle
//! sessions): app settings no other plugin owns. Under Prompt cache it mounts
//! `hal.idle-compact`'s panel, which is about Claude's cache too.
//!
//! Sections can be grouped: a section joins another as one of its tabs by
//! mounting itself there (`host::extend` with `hal_sdk::settings_subsection`).
//! The list on the left then shows the group, and the group shows its
//! subsections as tabs above the panel. This plugin adds the Providers group
//! (`hal_sdk::SETTINGS_PROVIDERS`), which Claude joins; other agent providers
//! join it the same way.
//!
//! Open it at a section with `hal_sdk::open_settings(Some("<plugin>/<panel>"))`;
//! a subsection opens in its group, at its tab.
//!
//! The search box finds sections by name and the settings they declare
//! (`.setting(id, title, keywords)`); picking one opens its section with
//! `{"setting": "<id>"}` in the section's props, so it can highlight it.

mod keys;

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};

const CLAUDE_DIR_INPUT: &str = "claude-config-dir";
const SEARCH_INPUT: &str = "settings-search";
const KEYBINDINGS: &str = "hal.settings/keybindings";
/// Keys that move between a group's tabs (see `.key` in the manifest).
const NEXT_TAB: &str = "next-tab";
const PREVIOUS_TAB: &str = "previous-tab";
/// Compacting idle threads before Claude's cache expires: its own plugin,
/// whose panel the Claude section shows under Prompt cache.
const IDLE_COMPACT: &str = "hal.idle-compact";
/// The composer: its `models` panel, at the top of the Claude section, lists
/// Claude's models to tick or untick for the picker.
const COMPOSER: &str = "hal.composer";
/// The Claude Code provider: its `usage` panel shows the subscription's
/// remaining session and weekly allowance.
const CLAUDE: &str = "hal.claude";
/// Search results shown at most.
const MAX_HITS: usize = 40;
/// The idle-session slider's preset stops, in minutes (0: never, the last),
/// and their labels. A "custom" stop comes before them (see [`idle_stop`]).
const IDLE_STOPS: &[(u32, &str)] = &[
    (5, "5 minutes"),
    (15, "15 minutes"),
    (30, "30 minutes"),
    (60, "1 hour"),
    (120, "2 hours"),
    (240, "4 hours"),
    (480, "8 hours"),
    (1440, "1 day"),
    (0, "Never"),
];
/// The idle-session slider's action prefix (`host::sliders`).
const IDLE_SLIDER: &str = "idle-sessions";
/// The idle-session slider's first stop: whatever's typed in [`IDLE_INPUT`].
const IDLE_CUSTOM: u32 = 0;
/// The field for the idle-session timeout in minutes (empty: never).
const IDLE_INPUT: &str = "idle-minutes";
/// `set-timer` token: put the timeout in [`IDLE_INPUT`] once it's drawn.
const SYNC_IDLE: &str = "sync-idle-minutes";

/// A search result: a section, or a setting in one.
struct Hit {
    panel: String,
    setting: Option<String>,
    title: String,
    detail: String,
    icon: String,
}

/// Sections listed first, in this order; the rest follow in load order.
const ORDER: &[&str] = &[
    "hal.themes/themes",
    "hal.settings/providers",
    "hal.settings/claude",
    "hal.composer/settings",
    "hal.terminal/settings",
    "hal.files/settings",
    "hal.settings/keybindings",
    "hal.plugins/plugins",
    "hal.plugins/layout",
];
/// After every other section, as on a Mac.
const ABOUT: &str = "hal.about/settings";

#[derive(Default)]
struct Settings {
    /// The picked section's panel, qualified. Empty: the first one.
    section: String,
    /// The Settings view that last took its `section` prop. A new view (it
    /// was opened again) takes it again, so "open at X" works every time.
    took_prop: Option<u64>,
    /// What's typed in the Claude folder field.
    claude_dir: String,
    /// Why the last folder change was refused.
    claude_dir_error: Option<String>,
    /// Why the last prompt cache change wasn't saved.
    cache_error: Option<String>,
    /// Why turning Claude Code off was refused (the last provider on).
    claude_off_error: Option<String>,
    /// Why the last idle-session change wasn't saved.
    idle_error: Option<String>,
    /// The idle-session slider is at "custom" though the timeout is a
    /// preset: picked, and waiting for a number to be typed.
    idle_custom: bool,
    /// What's typed in [`IDLE_INPUT`] since it was last filled in, if
    /// anything: applied on Enter or when it loses the keyboard.
    idle_typed: Option<String>,
    /// The Claude section's view, to fill its fields in when it's new.
    claude_view: Option<u64>,
    /// What's typed in the search box, and the highlighted result.
    query: String,
    selected: usize,
    /// The setting search opened the section at (passed to it as a prop).
    highlight: Option<String>,
    /// Settings → Keybindings.
    kb: keys::Keybindings,
}
persist!(Settings { section, claude_dir });

impl Plugin for Settings {
    fn manifest(&self) -> Manifest {
        manifest("hal.settings", "Settings")
            .description("Settings, with sections any plugin can add")
            .window("settings", "Settings", WindowSize::Dialog)
            .settings("providers", "Providers", "bot")
            .settings("claude", "Claude", models::provider_icon(models::CLAUDE))
            .setting("enabled", "Use Claude Code", "claude provider enable disable turn on off")
            .setting(
                "usage",
                "Usage allowance",
                "claude quota limit allowance remaining session week reset",
            )
            .setting(
                "config-dir",
                "Claude config folder",
                "account login profile CLAUDE_CONFIG_DIR",
            )
            .setting("prompt-cache", "Prompt cache", "cost cache lifetime 1 hour 5 minutes ttl")
            .setting(
                "models",
                "Models in the picker",
                "hide show model list picker opus sonnet haiku fable",
            )
            // Drawn by hal.idle-compact's panel, mounted in this section.
            .setting(
                "compact",
                "Compact before the cache expires",
                "prompt cache expire expiry idle compact summary cost tokens",
            )
            .setting(
                "idle-sessions",
                "End idle sessions",
                "process memory timeout quit stop agent codex",
            )
            .settings("keybindings", "Keybindings", "command")
            .setting("shortcuts", "Keyboard shortcuts", "keys hotkeys keybindings bind chord")
            .command("open", "Settings…", Some("cmd-,"))
            .key(NEXT_TAB, "Settings: Next tab in a group", &["ctrl-tab"])
            .key(PREVIOUS_TAB, "Settings: Previous tab in a group", &["ctrl-shift-tab"])
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        interests::subscribe(&[
            // The sections and their groups (`settings_sections`,
            // `extensions`), which plugins are loaded (`plugins`) and the
            // commands Keybindings lists (`scoped_commands`).
            Interest::all(Topic::Plugins),
            // The tab keys and every shortcut, for search and Keybindings
            // (`keys_for`, `keybindings`).
            Interest::all(Topic::Keybindings),
            // The Claude section's config folder, prompt cache and idle
            // timeout (`claude_config`, `idle_session_minutes`).
            Interest::all(Topic::Settings),
        ]);
        // The presets, and the custom stop before them.
        host::sliders(&[(
            IDLE_SLIDER.to_owned(),
            u32::try_from(IDLE_STOPS.len() + 1).unwrap_or(u32::MAX),
        )]);
        if let Some(saved) = util::restore(previous) {
            *self = saved;
        }
        host::extend(&[settings_subsection(
            SETTINGS_PROVIDERS,
            "claude",
            "Claude",
            models::provider_icon(models::CLAUDE),
            0,
        )]);
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "claude" => {
                if self.claude_view != Some(view.id) {
                    // A new view: its field exists once it's drawn.
                    self.claude_view = Some(view.id);
                    host::set_timer(30, SYNC_IDLE);
                }
                self.claude_section(highlighted_setting(view).as_deref())
            }
            "keybindings" => self.kb.render(view),
            // Shown only while no provider has joined it.
            "providers" => div().p(18.).child(note("No agent provider adds settings.")),
            _ => self.frame(view),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) => a,
            UiEvent::Command(c) if c == "open" => {
                open_settings(None);
                return;
            }
            UiEvent::InputChanged(state) if state.id == CLAUDE_DIR_INPUT => {
                self.claude_dir = state.text;
                self.claude_dir_error = None;
                return;
            }
            UiEvent::InputSubmit(state) if state.id == CLAUDE_DIR_INPUT => {
                self.use_typed_claude_dir();
                return;
            }
            UiEvent::InputChanged(state) if state.id == IDLE_INPUT => {
                self.idle_typed = Some(state.text);
                self.idle_error = None;
                return;
            }
            UiEvent::InputSubmit(state) if state.id == IDLE_INPUT => {
                self.apply_typed_idle();
                return;
            }
            UiEvent::InputFocus((id, false)) if id == IDLE_INPUT => {
                self.apply_typed_idle();
                return;
            }
            UiEvent::Timer(t) if t == SYNC_IDLE => {
                fill_idle_input(host::idle_session_minutes());
                self.idle_typed = None;
                return;
            }
            UiEvent::InputChanged(state) if state.id == SEARCH_INPUT => {
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                }
                return;
            }
            // From the search box, or from the view itself (an empty id).
            UiEvent::InputKey((state, key)) if state.id == SEARCH_INPUT || state.id.is_empty() => {
                if let Some(forward) = tab_step(&key) {
                    self.step_tab(forward);
                    return;
                }
                if state.id.is_empty() {
                    return;
                }
                match key.as_str() {
                    "up" => self.selected = self.selected.saturating_sub(1),
                    "down" => self.selected += 1,
                    "enter" if !self.query.trim().is_empty() => self.pick(self.selected),
                    _ => {}
                }
                return;
            }
            UiEvent::Timer(t) if t == "focus-search" => {
                host::focus_input(SEARCH_INPUT);
                return;
            }
            UiEvent::InputChanged(state) if state.id == keys::FILTER_INPUT => {
                self.kb.input_changed(state.text);
                return;
            }
            UiEvent::KeyCaptured(key) => {
                self.kb.key_captured(key);
                return;
            }
            UiEvent::Timer(t) if t == "kb-fill-filter" => {
                self.kb.fill_filter();
                return;
            }
            UiEvent::Timer(t) if t.starts_with("kb-done:") => {
                self.kb.timer(t.strip_prefix("kb-done:").unwrap_or_default());
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        if self.kb.action(name, arg) {
            return;
        }
        match name {
            "section" => {
                self.kb.cancel();
                self.section = arg.to_owned();
                self.highlight = None;
                if !self.query.is_empty() {
                    self.query.clear();
                    host::set_input_text(SEARCH_INPUT, "");
                }
            }
            "hit" => {
                if let Ok(ix) = arg.parse() {
                    self.pick(ix);
                }
            }
            "prompt-cache" => self.cache_error = host::set_prompt_cache_1h(arg == "1h").err(),
            "claude-enabled" => {
                self.claude_off_error = host::set_claude_enabled(arg == "on").err();
            }
            IDLE_SLIDER => {
                let Ok(stop) = arg.parse::<u32>() else { return };
                if stop == IDLE_CUSTOM {
                    // Keep the timeout until a number is typed.
                    self.idle_custom = true;
                    host::focus_input(IDLE_INPUT);
                } else if let Some(&(minutes, _)) = IDLE_STOPS.get((stop - 1) as usize) {
                    self.idle_custom = false;
                    self.set_idle_minutes(minutes);
                }
            }
            // "claude-dir:<path>"; an empty path is the default.
            "claude-dir" => self.set_claude_dir(arg),
            "use-claude-dir" => self.use_typed_claude_dir(),
            _ => {}
        }
    }
}

impl Settings {
    /// Show the next (or previous) of the shown group's tabs, wrapping around.
    fn step_tab(&mut self, forward: bool) {
        // The tabs aren't on screen while search results are.
        if !self.query.trim().is_empty() {
            return;
        }
        let sections = Sections::load();
        let Some(shown) = sections.shown(&self.section) else { return };
        let tabs = sections.tabs(sections.top_of(shown));
        let Some(at) = tabs.iter().position(|t| t.panel == shown.panel) else { return };
        let len = tabs.len();
        let Some(next) = tabs.get((if forward { at + 1 } else { at + len - 1 }) % len) else {
            return;
        };
        self.kb.cancel();
        self.section = next.panel.clone();
        self.highlight = None;
    }

    fn frame(&mut self, view: &ViewInfo) -> El {
        if self.took_prop != Some(view.id) {
            // Opened again: take its section, start with an empty search, and
            // give the search box the keyboard once it exists.
            self.took_prop = Some(view.id);
            if let Some(section) = prop(view, "section").filter(|s| !s.is_empty()) {
                self.section = section;
                // Opened at one of its settings (say, from a notification).
                self.highlight = highlighted_setting(view);
            }
            self.query.clear();
            host::set_timer(30, "focus-search");
        }
        let tab_keys = [host::keys_for(NEXT_TAB), host::keys_for(PREVIOUS_TAB)].concat();
        host::set_view_keys(&tab_keys);
        let intercept: Vec<&str> = ["up", "down", "enter"]
            .into_iter()
            .chain(tab_keys.iter().map(String::as_str))
            .collect();
        let sections = Sections::load();
        // The section shown, the entry on the left it's under, and its tabs.
        let current = sections.shown(&self.section);
        let top = current.map(|c| sections.top_of(c));
        let tabs = top.map(|t| sections.tabs(t)).unwrap_or_default();
        let searching = !self.query.trim().is_empty();
        let nav = sections.top().map(|s| {
            let on = !searching && top.is_some_and(|t| t.panel == s.panel);
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(6.)
                .rounded(6.)
                .text_sm()
                .when(on, |d| d.bg("surface-hover").text_color("text"))
                .when(!on, |d| d.text_color("text-muted"))
                .hover(|d| d.text_color("text"))
                .on_click(action("section", &s.panel))
                .child(icon(&s.icon).size(14.).text_color(if on { "accent" } else { "text-faint" }))
                .child(text(s.title.clone()).truncate())
        });
        let (title, body) = if searching {
            ("Search".to_owned(), self.results(&sections))
        } else {
            let body = match current {
                Some(s) => {
                    let props =
                        props(&[("setting", self.highlight.as_deref().unwrap_or_default())]);
                    mount(Ref::panel(s.panel.clone()).as_string(), "section", props)
                }
                None => div()
                    .p(18.)
                    .child(text("No plugin adds settings.").text_sm().text_color("text-muted")),
            };
            (top.map(|s| s.title.clone()).unwrap_or_default(), body)
        };
        // A group's subsections, as tabs under its title.
        let tab_strip = (!searching && !tabs.is_empty()).then(|| {
            div().flex_row().flex_wrap().gap(4.).mt(10.).children(tabs.iter().map(|t| {
                let on = current.is_some_and(|c| c.panel == t.panel);
                let general = top.is_some_and(|g| g.panel == t.panel);
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .when(on, |d| d.bg("surface-hover").text_color("text"))
                    .when(!on, |d| d.text_color("text-muted"))
                    .hover(|d| d.text_color("text"))
                    .on_click(action("section", &t.panel))
                    .child(icon(&t.icon).size(13.).text_color(if on {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(text(if general { "General".to_owned() } else { t.title.clone() }))
            }))
        });
        // The host draws the window around this (a dialog: card, title, ✕).
        div()
            .size_full()
            .flex_row()
            .child(
                div()
                    .w(180.)
                    .flex_none()
                    .h_full()
                    .flex_col()
                    .gap(2.)
                    .p(10.)
                    .border_r(1.)
                    .border_color("border")
                    .child(
                        div()
                            .mb(8.)
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .px(8.)
                            .py(6.)
                            .rounded(8.)
                            .bg("surface")
                            .border_1()
                            .border_color("border-strong")
                            .text_sm()
                            // Up 2px: centred on the text's capitals, not its line box.
                            .child(icon("search").size(13.).text_color("text-faint").mb(4.))
                            .child(
                                div().flex_1().min_w_0().child(
                                    text_input(SEARCH_INPUT, "Search settings")
                                        .intercept(&intercept)
                                        .max_lines(1),
                                ),
                            ),
                    )
                    .children(nav),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex_col()
                    .child(
                        div()
                            .flex_none()
                            .px(18.)
                            .pt(16.)
                            .pb(12.)
                            .child(text(title).text_base().semibold())
                            .when_some(tab_strip, El::child),
                    )
                    .child(
                        div().flex_1().min_h_0().border_t(1.).border_color("border").child(body),
                    ),
            )
    }

    /// What matches the search: sections by name (and their plugin's), and
    /// the settings they declare by title and keywords. Best first.
    fn hits(&self, sections: &Sections) -> Vec<Hit> {
        let query = self.query.trim();
        let mut hits: Vec<(i32, Hit)> = Vec::new();
        for s in &sections.all {
            // A subsection is found by its group's name too, and says where it is.
            let group = sections.group_of(s).map(|g| g.title.as_str());
            let (detail, path) = match group {
                Some(g) => (g.to_owned(), format!("{g} › {}", s.title)),
                None => ("Section".to_owned(), s.title.clone()),
            };
            if let Some(score) = match_score(
                query,
                &s.title,
                &format!("{} {}", s.plugin_name, group.unwrap_or_default()),
            ) {
                hits.push((
                    score + 1,
                    Hit {
                        panel: s.panel.clone(),
                        setting: None,
                        title: s.title.clone(),
                        detail,
                        icon: s.icon.clone(),
                    },
                ));
            }
            for item in &s.items {
                if let Some(score) =
                    match_score(query, &item.title, &format!("{} {path}", item.keywords))
                {
                    hits.push((
                        score,
                        Hit {
                            panel: s.panel.clone(),
                            setting: Some(item.id.clone()),
                            title: item.title.clone(),
                            detail: path.clone(),
                            icon: s.icon.clone(),
                        },
                    ));
                }
            }
        }
        // Shortcuts too: opening one shows it in Keybindings.
        let keybindings = sections.get(KEYBINDINGS);
        if let Some(section) = keybindings {
            for b in host::keybindings() {
                let keys: Vec<String> = b.keys.iter().map(|k| util::pretty_keys(k)).collect();
                if let Some(score) = match_score(query, &b.title, &format!("{} shortcut", b.owner))
                {
                    hits.push((
                        score - 2,
                        Hit {
                            panel: KEYBINDINGS.into(),
                            setting: Some(format!("kb:{}", b.id)),
                            title: b.title,
                            detail: if keys.is_empty() {
                                "No shortcut".into()
                            } else {
                                keys.join(", ")
                            },
                            icon: section.icon.clone(),
                        },
                    ));
                }
            }
        }
        hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        hits.into_iter().map(|(_, hit)| hit).take(MAX_HITS).collect()
    }

    fn results(&mut self, sections: &Sections) -> El {
        let hits = self.hits(sections);
        self.selected = self.selected.min(hits.len().saturating_sub(1));
        if hits.is_empty() {
            return div().p(18.).child(text("Nothing matches.").text_sm().text_color("text-muted"));
        }
        div().size_full().scroll_y().p(8.).flex_col().gap(2.).children(
            hits.into_iter().enumerate().map(|(ix, hit)| {
                let on = ix == self.selected;
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .px(10.)
                    .py(7.)
                    .rounded(8.)
                    .when(on, |d| d.bg("accent-soft"))
                    .hover(|d| d.bg("surface-hover"))
                    .on_click(action("hit", ix))
                    .child(icon(&hit.icon).size(14.).text_color(if on {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(text(hit.title).text_sm().text_color("text"))
                    .child(text(hit.detail).text_xs().text_color("text-faint"))
            }),
        )
    }

    /// Open the section a hit belongs to, at its setting.
    fn pick(&mut self, ix: usize) {
        let Some(hit) = self.hits(&Sections::load()).into_iter().nth(ix) else { return };
        self.kb.cancel();
        self.section = hit.panel;
        self.highlight = hit.setting;
        self.query.clear();
        self.selected = 0;
        host::set_input_text(SEARCH_INPUT, "");
    }

    fn claude_section(&self, hl: Option<&str>) -> El {
        let config = host::claude_config();
        let mut choices = config.found.clone();
        if !choices.contains(&config.default_dir) {
            choices.insert(0, config.default_dir.clone());
        }
        let options = choices.into_iter().map(|dir| {
            let is_default = dir == config.default_dir;
            // The default is stored as "nothing chosen", so it keeps following
            // the environment the app was started in.
            choice(dir == config.current, action("claude-dir", if is_default { "" } else { &dir }))
                .child(text(dir.clone()).flex_1().min_w_0().truncate().text_sm().mono())
                .when(is_default, |d| d.child(text("default").text_xs().text_color("text-faint")))
        });
        let claude_on =
            host::providers().iter().find(|p| p.id == "hal.claude").is_none_or(|p| p.enabled);
        let one_hour = host::prompt_cache_1h();
        let idle = host::idle_session_minutes();
        let idle_at = idle_stop(idle, self.idle_custom);
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use Claude Code", hl == Some("enabled")))
            .child(note(
                "Run threads on Claude Code. Off, its models leave the picker and new threads \
                 run on another provider. Threads already on Claude Code keep working.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(!claude_on, action("claude-enabled", "off"))
                            .flex_1()
                            .child(text("Off").text_sm()),
                    )
                    .child(
                        choice(claude_on, action("claude-enabled", "on"))
                            .flex_1()
                            .child(text("On").text_sm()),
                    ),
            )
            .when_some(self.claude_off_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("warning"))
            })
            .child(div().h(6.))
            .when(loaded(CLAUDE) && claude_on, |d| {
                let props =
                    props(&[("config_dir", &config.current), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{CLAUDE}/usage")).as_string();
                d.child(mount(panel, "claude-usage", props).h_auto().flex_none()).child(div().h(6.))
            })
            // Then where a "new model" notification opens Settings (there's
            // no scrolling to a setting).
            .when(loaded(COMPOSER) && claude_on, |d| {
                let props =
                    props(&[("provider", "hal.claude"), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{COMPOSER}/models")).as_string();
                d.child(mount(panel, "models", props).h_auto().flex_none()).child(div().h(6.))
            })
            .child(settings_heading("Claude config folder", hl == Some("config-dir")))
            .child(note(
                "The folder Claude Code keeps its login, settings, skills and sessions in \
                 (CLAUDE_CONFIG_DIR). Pick another to use a different account or setup. Threads \
                 carry over: when one continues, its session is copied into the new folder. \
                 Turns already running finish in the old one.",
            ))
            .child(div().flex_col().gap(6.).children(options))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div().flex_1().min_w_0().child(field(
                            text_input(CLAUDE_DIR_INPUT, "Another folder, e.g. ~/.claude-work")
                                .max_lines(1),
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
            .child(div().h(6.))
            .child(settings_heading("Prompt cache", hl == Some("prompt-cache")))
            .child(note(
                "How long Claude keeps a conversation cached between messages. Coming back after \
                 it expires means paying to write the whole conversation again. An hour costs a \
                 little more per message (cache writes 2x input instead of 1.25x) but covers \
                 breaks. Applies to sessions started after the change.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(one_hour, action("prompt-cache", "1h"))
                            .flex_1()
                            .child(text("1 hour").text_sm()),
                    )
                    .child(
                        choice(!one_hour, action("prompt-cache", "5m"))
                            .flex_1()
                            .child(text("5 minutes").text_sm()),
                    ),
            )
            .when_some(self.cache_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
            .when(loaded(IDLE_COMPACT), |d| {
                let props = props(&[("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{IDLE_COMPACT}/settings")).as_string();
                // As tall as its content: a mount fills its box, which here
                // is the whole scrolling column.
                d.child(div().h(6.)).child(mount(panel, "idle-compact", props).h_auto().flex_none())
            })
            .child(div().h(6.))
            .child(settings_heading("End idle sessions", hl == Some("idle-sessions")))
            .child(note(
                "Every thread you've written in keeps its agent running (Claude Code, its MCP \
                 servers). After this long with nothing running or waiting, the thread lets it \
                 go; the next message starts it again and picks up the conversation, after a few \
                 seconds' wait. Threads with background tasks, crons or loops keep theirs.",
            ))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(12.)
                    .child(
                        div().flex_1().child(dimmed_when(
                            slider(IDLE_SLIDER, idle_at),
                            idle_at == IDLE_CUSTOM,
                        )),
                    )
                    .child(
                        text(idle_label(idle, self.idle_custom))
                            .w(90.)
                            .flex_none()
                            .text_sm()
                            .text_color("text"),
                    )
                    .child(number_field(text_input(IDLE_INPUT, "never").max_lines(1), "minutes")),
            )
            .when_some(self.idle_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
    }

    /// Save the idle-session timeout, and show it in its field.
    fn set_idle_minutes(&mut self, minutes: u32) {
        if minutes != host::idle_session_minutes() {
            self.idle_error = host::set_idle_session_minutes(minutes).err();
        }
        fill_idle_input(host::idle_session_minutes());
        self.idle_typed = None;
    }

    /// Apply what's typed in the idle-session field, if anything was.
    fn apply_typed_idle(&mut self) {
        let Some(typed) = self.idle_typed.take() else { return };
        match parse_minutes(&typed) {
            Some(minutes) => {
                self.idle_custom = false;
                self.set_idle_minutes(minutes);
            }
            None => {
                self.idle_error =
                    Some("Type a number of minutes, or leave it empty for never.".into());
                // Still unapplied: try again on Enter.
                self.idle_typed = Some(typed);
            }
        }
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
}

/// Settings' sections, and which of them are tabs in a group.
struct Sections {
    /// Every section, the known ones first. A subsection has the title and
    /// icon it joined its group with.
    all: Vec<SettingsSection>,
    /// (group, subsection) panels, each group's in the order they joined in.
    subs: Vec<(String, String)>,
}

impl Sections {
    fn load() -> Self {
        let mut all = host::settings_sections();
        all.sort_by_key(|s| match ORDER.iter().position(|p| *p == s.panel) {
            Some(ix) => ix,
            None if s.panel == ABOUT => ORDER.len() + 1,
            None => ORDER.len(),
        });
        let joined = all
            .iter()
            .flat_map(|g| host::extensions(&g.panel).into_iter().map(|x| (g.panel.clone(), x)))
            .collect();
        Self::group(all, joined)
    }

    /// Nest the sections that joined another (`joined`: each group's panel
    /// and what joined it, in order). One level only: a group stays on the
    /// left even if it joined another, and a section that joined two groups
    /// goes in the first.
    fn group(mut all: Vec<SettingsSection>, joined: Vec<(String, ExtensionRef)>) -> Self {
        let mut subs: Vec<(String, ExtensionRef)> = Vec::new();
        for (group, x) in joined {
            let known = all.iter().any(|s| s.panel == x.panel);
            if known && x.panel != group && !subs.iter().any(|(_, s)| s.panel == x.panel) {
                subs.push((group, x));
            }
        }
        let groups: Vec<String> = subs.iter().map(|(g, _)| g.clone()).collect();
        subs.retain(|(_, x)| !groups.contains(&x.panel));
        for (_, x) in &subs {
            if let Some(s) = all.iter_mut().find(|s| s.panel == x.panel) {
                s.title.clone_from(&x.title);
                if !x.icon.is_empty() {
                    s.icon.clone_from(&x.icon);
                }
            }
        }
        Self { all, subs: subs.into_iter().map(|(g, x)| (g, x.panel)).collect() }
    }

    fn get(&self, panel: &str) -> Option<&SettingsSection> {
        self.all.iter().find(|s| s.panel == panel)
    }

    /// The group `s` is a tab of, if any.
    fn group_of(&self, s: &SettingsSection) -> Option<&SettingsSection> {
        self.subs.iter().find(|(_, sub)| *sub == s.panel).and_then(|(g, _)| self.get(g))
    }

    /// The entry on the left `s` is under: its group, or itself.
    fn top_of<'a>(&'a self, s: &'a SettingsSection) -> &'a SettingsSection {
        self.group_of(s).unwrap_or(s)
    }

    /// The entries on the left: every section that isn't a tab in a group.
    fn top(&self) -> impl Iterator<Item = &SettingsSection> {
        self.all.iter().filter(|s| self.group_of(s).is_none())
    }

    /// A group's tabs: its own panel first ("General") if it declares
    /// settings of its own, then its subsections. Empty if it isn't a group.
    fn tabs<'a>(&'a self, group: &'a SettingsSection) -> Vec<&'a SettingsSection> {
        let subs: Vec<&SettingsSection> = self
            .subs
            .iter()
            .filter(|(g, _)| *g == group.panel)
            .filter_map(|(_, s)| self.get(s))
            .collect();
        if subs.is_empty() || group.items.is_empty() {
            return subs;
        }
        std::iter::once(group).chain(subs).collect()
    }

    /// The section to show when `panel` is picked: it (else the first entry
    /// on the left), or for a group that isn't one of its own tabs, its first.
    fn shown(&self, panel: &str) -> Option<&SettingsSection> {
        let picked = self.get(panel).or_else(|| self.top().next())?;
        let tabs = self.tabs(picked);
        match tabs.first() {
            Some(first) if !tabs.iter().any(|t| t.panel == picked.panel) => Some(first),
            _ => Some(picked),
        }
    }
}

/// Whether a keystroke moves forward (or back) along a group's tabs, if it's
/// one of their keys.
fn tab_step(key: &str) -> Option<bool> {
    if host::keys_for(NEXT_TAB).iter().any(|k| k == key) {
        Some(true)
    } else if host::keys_for(PREVIOUS_TAB).iter().any(|k| k == key) {
        Some(false)
    } else {
        None
    }
}

/// How well `query` matches: every word in it must start a word of `title`
/// or `more` (else appear inside one). Words found in the title count most.
/// `None`: no match.
fn match_score(query: &str, title: &str, more: &str) -> Option<i32> {
    let words = |s: &str| {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (title, more) = (words(title), words(more));
    let mut score = 0;
    for q in words(query) {
        score += if title.iter().any(|w| w.starts_with(&q)) {
            30
        } else if more.iter().any(|w| w.starts_with(&q)) {
            12
        } else if title.iter().any(|w| w.contains(&q)) {
            8
        } else if more.iter().any(|w| w.contains(&q)) {
            3
        } else {
            return None;
        };
    }
    Some(score)
}

/// The idle-session slider's stop for `minutes`: a preset's, after the
/// custom stop; the custom stop for any other timeout, or when `custom` was
/// picked.
fn idle_stop(minutes: u32, custom: bool) -> u32 {
    match IDLE_STOPS.iter().position(|(stop, _)| *stop == minutes) {
        Some(ix) if !custom => u32::try_from(ix + 1).unwrap_or(IDLE_CUSTOM),
        _ => IDLE_CUSTOM,
    }
}

/// What the idle-session timeout reads as beside its slider: "Custom" while
/// `custom` is picked and the timeout is still a preset.
fn idle_label(minutes: u32, custom: bool) -> String {
    match IDLE_STOPS.iter().find(|(stop, _)| *stop == minutes) {
        Some(_) if custom => "Custom".to_owned(),
        Some((_, label)) => (*label).to_owned(),
        None if minutes == 1 => "1 minute".to_owned(),
        None if minutes.is_multiple_of(60) && minutes > 60 => format!("{} hours", minutes / 60),
        None => format!("{minutes} minutes"),
    }
}

/// A slider faded while it's on "custom": the field sets the value, and the
/// slider (parked at its end) says nothing about it. Hovering brings it
/// partway back, as it still takes a press or a drag.
fn dimmed_when(slider: El, custom: bool) -> El {
    slider.when(custom, |d| d.opacity(0.35).hover(|s| s.opacity(0.7)))
}

/// Put the idle-session timeout in its field (empty: never).
fn fill_idle_input(minutes: u32) {
    let text = if minutes == 0 { String::new() } else { minutes.to_string() };
    host::set_input_text(IDLE_INPUT, &text);
}

/// A typed number of minutes: empty (or 0) is never. Spaces, commas and
/// underscores between digits are ignored. `None`: not a number.
fn parse_minutes(typed: &str) -> Option<u32> {
    let digits: String = typed.chars().filter(|c| !matches!(c, ' ' | ',' | '_')).collect();
    if digits.is_empty() { Some(0) } else { digits.parse().ok() }
}

/// Whether plugin `id` is running (a mount of a panel it doesn't have draws
/// an error box).
fn loaded(id: &str) -> bool {
    host::plugins().iter().any(|p| p.id == id && p.state == PluginState::Loaded)
}

/// A selectable row: a check when picked. Add its label.
fn choice(on: bool, act: String) -> El {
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
        .on_click(act)
        .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
}

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
}

/// A narrow field for a number, with its unit after it.
fn number_field(input: El, unit: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .child(field(input).w(90.))
        // As wide for every unit, so the fields line up.
        .child(text(unit).w(48.).text_xs().text_color("text-muted"))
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

export_plugin!(Settings);

#[cfg(test)]
mod tests {
    use super::{
        IDLE_CUSTOM, IDLE_STOPS, Sections, idle_label, idle_stop, match_score, parse_minutes,
    };

    #[test]
    fn idle_timeouts_map_to_slider_stops() {
        for (ix, &(minutes, label)) in IDLE_STOPS.iter().enumerate() {
            assert_eq!(idle_stop(minutes, false) as usize, ix + 1);
            assert_eq!(idle_label(minutes, false), label);
            // Custom picked: there, whatever the timeout.
            assert_eq!(idle_stop(minutes, true), IDLE_CUSTOM);
            assert_eq!(idle_label(minutes, true), "Custom");
        }
        // Any other timeout is a custom one.
        assert_eq!(idle_stop(50, false), IDLE_CUSTOM);
        assert_eq!(idle_stop(100_000, false), IDLE_CUSTOM);
        assert_eq!(idle_label(180, false), "3 hours");
        assert_eq!(idle_label(45, false), "45 minutes");
        // A custom timeout reads as itself, picked or not.
        assert_eq!(idle_label(45, true), "45 minutes");
        assert_eq!(idle_label(1, false), "1 minute");
    }

    #[test]
    fn typed_minutes() {
        assert_eq!(parse_minutes("90"), Some(90));
        assert_eq!(parse_minutes(" 1,440 "), Some(1440));
        assert_eq!(parse_minutes(""), Some(0));
        assert_eq!(parse_minutes("0"), Some(0));
        assert_eq!(parse_minutes("1h"), None);
        assert_eq!(parse_minutes("-5"), None);
    }
    use hal_sdk::{ExtensionRef, SettingsItem, SettingsSection};

    fn section(panel: &str, items: usize) -> SettingsSection {
        SettingsSection {
            panel: panel.into(),
            title: panel.into(),
            icon: "puzzle".into(),
            plugin_name: String::new(),
            items: (0..items)
                .map(|i| SettingsItem {
                    id: i.to_string(),
                    title: String::new(),
                    keywords: String::new(),
                })
                .collect(),
        }
    }

    fn joined(group: &str, panel: &str, title: &str) -> (String, ExtensionRef) {
        let x = ExtensionRef {
            plugin: String::new(),
            plugin_name: String::new(),
            panel: panel.into(),
            title: title.into(),
            icon: String::new(),
            summary: String::new(),
            order: 0,
        };
        (group.into(), x)
    }

    fn panels(list: Vec<&SettingsSection>) -> Vec<&str> {
        list.into_iter().map(|s| s.panel.as_str()).collect()
    }

    #[test]
    fn subsections_leave_the_list_for_their_groups_tabs() {
        let all =
            vec![section("p", 0), section("claude", 2), section("codex", 1), section("theme", 1)];
        let s = Sections::group(
            all,
            vec![joined("p", "claude", "Claude"), joined("p", "codex", "Codex")],
        );
        assert_eq!(panels(s.top().collect()), ["p", "theme"]);
        let p = s.get("p").unwrap();
        // No settings of its own: no General tab, and picking it shows the first.
        assert_eq!(panels(s.tabs(p)), ["claude", "codex"]);
        assert_eq!(s.shown("p").unwrap().panel, "claude");
        assert_eq!(s.shown("codex").unwrap().panel, "codex");
        assert_eq!(s.top_of(s.get("codex").unwrap()).panel, "p");
        assert_eq!(s.get("claude").unwrap().title, "Claude");
        assert!(s.tabs(s.get("theme").unwrap()).is_empty());
        assert_eq!(s.shown("gone").unwrap().panel, "claude");
    }

    #[test]
    fn a_group_with_settings_of_its_own_shows_them_first() {
        let s = Sections::group(
            vec![section("p", 1), section("claude", 1)],
            vec![joined("p", "claude", "Claude")],
        );
        assert_eq!(panels(s.tabs(s.get("p").unwrap())), ["p", "claude"]);
        assert_eq!(s.shown("p").unwrap().panel, "p");
    }

    #[test]
    fn one_level_and_known_sections_only() {
        let all = vec![section("a", 0), section("b", 0), section("c", 0)];
        let s = Sections::group(
            all,
            vec![
                joined("a", "b", "B"),
                joined("b", "c", "C"),
                joined("a", "a", "self"),
                joined("a", "missing", "M"),
                joined("c", "b", "again"),
            ],
        );
        // b has a tab of its own, so it stays on the left; c is b's.
        assert_eq!(panels(s.top().collect()), ["a", "b"]);
        assert!(s.tabs(s.get("a").unwrap()).is_empty());
        assert_eq!(panels(s.tabs(s.get("b").unwrap())), ["c"]);
    }

    #[test]
    fn matches_whole_words_title_first() {
        assert!(match_score("font", "Model for new threads", "default opus").is_none());
        assert!(match_score("font", "Terminal font size", "text size").is_some());
        assert!(match_score("dark", "Theme", "dark light").is_some());
        let title = match_score("blur", "Blur", "frosted").unwrap();
        let keyword = match_score("blur", "Glass", "blur").unwrap();
        assert!(title > keyword);
        assert!(match_score("term font", "Terminal font size", "").is_some());
        assert!(match_score("", "Anything", "").is_some());
    }
}
