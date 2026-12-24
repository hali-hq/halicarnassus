//! Settings (⌘,): a list of sections on the left and the picked one beside
//! it. Sections come from plugins: any manifest can add one with
//! `.settings(panel, title, icon)`, and its panel is mounted here. This
//! plugin owns settings shared across providers.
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

mod auto_archive;
mod keys;
mod projects;

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};

const SEARCH_INPUT: &str = "settings-search";
/// [`COMPUTER`]'s search box, and the action that opens one of its hits.
const COMPUTER_SEARCH: &str = "settings-computer-search";
const COMPUTER_HIT: &str = "computer-hit";
/// This computer's Settings as a paired computer shows it, in a window there
/// (`Settings::computer_frame`). A viewer of [`COMPUTER_KIND`], so this
/// Mac's own pickers leave it out, while paired computers are offered it as
/// an app-wide panel (`registry::computer_panels_of`).
const COMPUTER: &str = "computer";
const COMPUTER_KIND: &str = "hal.settings";
/// The action that picks a section in [`COMPUTER`].
const COMPUTER_SECTION: &str = "computer-section";
/// Sections a paired computer's [`COMPUTER`] leaves out: they arrange the
/// window you look at (its theme, keys, layout and sidebar), or pair this
/// computer with others, which from another computer would only cut the
/// connection it's shown over.
const NOT_ON_COMPUTERS: &[&str] = &[
    "hal.themes/themes",
    "hal.settings/keybindings",
    "hal.plugins/layout",
    "hal.sidebar/settings",
    "hal.key-helper/settings",
    "hal.remote/settings",
];
const KEYBINDINGS: &str = "hal.settings/keybindings";
/// Keys that move between a group's tabs (see `.key` in the manifest).
const NEXT_TAB: &str = "next-tab";
const PREVIOUS_TAB: &str = "previous-tab";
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
/// The field for a custom auto-archive delay (see `auto_archive::parse`).
const ARCHIVE_INPUT: &str = "auto-archive-delay";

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
    "hal.settings/sessions",
    "hal.composer/settings",
    "hal.settings/projects",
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
    /// Why the last idle-session change wasn't saved.
    idle_error: Option<String>,
    /// The idle-session slider is at "custom" though the timeout is a
    /// preset: picked, and waiting for a number to be typed.
    idle_custom: bool,
    /// What's typed in [`IDLE_INPUT`] since it was last filled in, if
    /// anything: applied on Enter or when it loses the keyboard.
    idle_typed: Option<String>,
    /// Why the last auto-archive change wasn't saved.
    archive_error: Option<String>,
    /// What's typed in [`ARCHIVE_INPUT`] since it was last filled in.
    archive_typed: Option<String>,
    /// The Sessions section's view, to fill its fields in when it's new.
    sessions_view: Option<u64>,
    /// What's typed in the search box, and the highlighted result.
    query: String,
    selected: usize,
    /// The setting search opened the section at (passed to it as a prop).
    highlight: Option<String>,
    /// The project Settings was opened for (`project` prop), passed on to
    /// the section it was opened at (Roles shows that project's roles)
    /// until another section is picked.
    project: String,
    /// Settings → Keybindings.
    kb: keys::Keybindings,
    /// Settings → Projects.
    projects_ui: projects::ProjectsUi,
    /// The section [`COMPUTER`] shows, and its view that last took its
    /// `section` prop.
    computer_section: String,
    computer_took: Option<u64>,
    /// [`COMPUTER`]'s search box is still to take the keyboard: once its
    /// view has it on the viewing computer, which a render says.
    computer_focus: bool,
    /// The setting [`COMPUTER`] was opened at, highlighted until another
    /// section is picked.
    computer_highlight: Option<String>,
    /// Why [`COMPUTER`] doesn't show the section it was opened at.
    computer_note: Option<String>,
    /// [`COMPUTER`]'s `project`, as `project` is.
    computer_project: String,
    /// What's typed in [`COMPUTER`]'s search box.
    computer_query: String,
}
persist!(Settings { section, computer_section });

impl Plugin for Settings {
    fn manifest(&self) -> Manifest {
        manifest("hal.settings", "Settings")
            .description("Settings, with sections any plugin can add")
            .window("settings", "Settings", WindowSize::Dialog)
            .settings("providers", "Providers", "bot")
            .settings("sessions", "Sessions", "bot")
            .setting(
                "idle-sessions",
                "End idle sessions",
                "process memory timeout quit stop agent codex",
            )
            .setting(
                "auto-archive",
                "Archive inactive worker threads",
                "auto archive background inactive old stale threads tidy clean up sidebar",
            )
            .settings("projects", "Projects", "folder")
            .setting(
                "project-name",
                "Project display name",
                "project rename title label display name",
            )
            .setting(
                "project-icon",
                "Project icon and initials",
                "project icon logo image initials badge avatar",
            )
            .setting(
                "project-folders",
                "Project extra folders",
                "project extra folders more repositories repos directories workspace multi root add dir",
            )
            .setting(
                "project-auto-archive",
                "Project auto-archive",
                "project auto archive background worker inactive old stale threads tidy clean up",
            )
            .setting(
                "project-defaults",
                "Project default provider, model and effort",
                "project default provider agent harness model effort reasoning",
            )
            .setting(
                "project-secrets",
                "Project secrets",
                "project secrets tokens passwords keys credentials api delete",
            )
            .settings("keybindings", "Keybindings", hal_sdk::util::command_icon())
            .setting("shortcuts", "Keyboard shortcuts", "keys hotkeys keybindings bind chord")
            .command("open", "Settings…", Some("cmd-,"))
            .panel(COMPUTER, "Settings")
            .panel_scope(COMPUTER, PanelScope::App)
            .panel_icon(COMPUTER, "sliders")
            .viewer(COMPUTER_KIND, COMPUTER)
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
            // The idle session timeout.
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
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "sessions" => {
                if self.sessions_view != Some(view.id) {
                    // A new view: its field exists once it's drawn.
                    self.sessions_view = Some(view.id);
                    host::set_timer(30, SYNC_IDLE);
                }
                self.sessions_section(highlighted_setting(view).as_deref())
            }
            "keybindings" => self.kb.render(view),
            "projects" => self.projects_ui.render(view, highlighted_setting(view).as_deref()),
            // Shown only while no provider has joined it.
            "providers" => div().p(18.).child(note("No agent provider adds settings.")),
            COMPUTER => self.computer_frame(view),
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
            UiEvent::InputChanged(state)
                if self.projects_ui.input_changed(&state.id, &state.text) =>
            {
                return;
            }
            UiEvent::InputSubmit(state) if self.projects_ui.input_commit(&state.id) => {
                return;
            }
            UiEvent::InputFocus((id, false)) if self.projects_ui.input_commit(&id) => {
                return;
            }
            UiEvent::Timer(t) if self.projects_ui.timer(&t) => {
                return;
            }
            UiEvent::FilesPicked((token, paths))
                if self.projects_ui.files_picked(&token, &paths) =>
            {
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
                fill_archive_input(host::get_auto_archive().hours);
                self.archive_typed = None;
                return;
            }
            UiEvent::InputChanged(state) if state.id == ARCHIVE_INPUT => {
                self.archive_typed = Some(state.text);
                self.archive_error = None;
                return;
            }
            UiEvent::InputSubmit(state) if state.id == ARCHIVE_INPUT => {
                self.apply_typed_archive();
                return;
            }
            UiEvent::InputFocus((id, false)) if id == ARCHIVE_INPUT => {
                self.apply_typed_archive();
                return;
            }
            UiEvent::InputChanged(state) if state.id == COMPUTER_SEARCH => {
                if state.text != self.computer_query {
                    self.computer_query = state.text;
                    self.selected = 0;
                }
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == COMPUTER_SEARCH => {
                match key.as_str() {
                    "up" => self.selected = self.selected.saturating_sub(1),
                    "down" => self.selected += 1,
                    "enter" if !self.computer_query.trim().is_empty() => {
                        self.pick_computer(self.selected);
                    }
                    _ => {}
                }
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
        if self.kb.action(name, arg) || self.projects_ui.action(name, arg) {
            return;
        }
        match name {
            "section" => {
                self.kb.cancel();
                self.projects_ui.flush_inputs();
                arg.clone_into(&mut self.section);
                self.highlight = None;
                self.project.clear();
                if !self.query.is_empty() {
                    self.query.clear();
                    host::set_input_text(SEARCH_INPUT, "");
                }
            }
            COMPUTER_SECTION => {
                self.projects_ui.flush_inputs();
                arg.clone_into(&mut self.computer_section);
                self.computer_highlight = None;
                self.computer_note = None;
                self.computer_project.clear();
                if !self.computer_query.is_empty() {
                    self.computer_query.clear();
                    host::set_input_text(COMPUTER_SEARCH, "");
                }
            }
            COMPUTER_HIT => {
                if let Ok(ix) = arg.parse() {
                    self.pick_computer(ix);
                }
            }
            "hit" => {
                if let Ok(ix) = arg.parse() {
                    self.pick(ix);
                }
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
            "auto-archive-toggle" => {
                let now = host::get_auto_archive();
                self.set_auto_archive(AutoArchive { enabled: !now.enabled, ..now });
            }
            "auto-archive-after" => {
                if let Ok(hours) = arg.parse() {
                    self.set_auto_archive(AutoArchive { enabled: true, hours });
                }
            }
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
            self.project = prop(view, "project").unwrap_or_default();
            if let Some(project) = initial_project(
                prop(view, "project"),
                || workspace::here().or_active_thread().local_project(),
                host::projects,
            ) {
                self.projects_ui.select(project);
            }
            migrate_section(&mut self.section, &mut self.highlight);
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
        let searching = !self.query.trim().is_empty();
        let search = search_box(SEARCH_INPUT, &intercept);
        if searching {
            let nav = sections.top().map(|s| nav_entry(s, false, "section"));
            let query = self.query.clone();
            let results = self.results(&sections, &query, "hit");
            return shell(search, nav, "Search".to_owned(), None, results);
        }
        let highlight = self.highlight.clone().unwrap_or_default();
        let Shown { top, title, tabs, body } =
            Shown::of(&sections, &self.section, &highlight, &self.project, "section");
        let nav = sections.top().map(|s| nav_entry(s, top.as_ref() == Some(&s.panel), "section"));
        shell(search, nav, title, tabs, body)
    }

    /// This computer's Settings as a paired computer shows it in a window
    /// ([`COMPUTER`]): its sections, less those about the window you look
    /// at ([`NOT_ON_COMPUTERS`]). It keeps its own section and search,
    /// so it and this Mac's Settings don't move each other.
    fn computer_frame(&mut self, view: &ViewInfo) -> El {
        if self.computer_took != Some(view.id) {
            // Opened at a section (`open_settings` in one of its sections),
            // with an empty search.
            self.computer_took = Some(view.id);
            self.computer_note = None;
            self.computer_query.clear();
            self.computer_focus = true;
            if let Some(mut section) = prop(view, "section").filter(|s| !s.is_empty()) {
                self.computer_highlight = highlighted_setting(view);
                migrate_section(&mut section, &mut self.computer_highlight);
                if NOT_ON_COMPUTERS.contains(&section.as_str()) {
                    // Left out here: say so, over the section shown.
                    let title = Sections::load().get(&section).map(|s| s.title.clone());
                    let title = title.unwrap_or_else(|| "That section".to_owned());
                    self.computer_note =
                        Some(format!("“{title}” is changed on that computer itself."));
                    self.computer_highlight = None;
                } else {
                    self.computer_section = section;
                }
            }
            // Opened for a project (`open_project_settings`): that project.
            self.computer_project = prop(view, "project").unwrap_or_default();
            if let Some(project) = prop(view, "project").filter(|p| !p.is_empty()) {
                self.projects_ui.select(project);
            }
        }
        // As `frame`'s does: the search box has the keyboard once it opens.
        if self.computer_focus && host::focused_view() == Some(view.id) {
            self.computer_focus = false;
            host::focus_input(COMPUTER_SEARCH);
        }
        let sections = Sections::load().for_computers();
        let search = search_box(COMPUTER_SEARCH, &["up", "down", "enter"]);
        if !self.computer_query.trim().is_empty() {
            let nav = sections.top().map(|s| nav_entry(s, false, COMPUTER_SECTION));
            let query = self.computer_query.clone();
            let results = self.results(&sections, &query, COMPUTER_HIT);
            return shell(search, nav, "Search".to_owned(), None, results);
        }
        let setting = self.computer_highlight.as_deref().unwrap_or_default();
        let Shown { top, title, tabs, body } = Shown::of(
            &sections,
            &self.computer_section,
            setting,
            &self.computer_project,
            COMPUTER_SECTION,
        );
        let on = |s: &SettingsSection| top.as_ref() == Some(&s.panel);
        let nav = sections.top().map(|s| nav_entry(s, on(s), COMPUTER_SECTION));
        // Why it shows another section than asked, above its tabs.
        let tabs = match self.computer_note.clone() {
            Some(why) => Some(
                div()
                    .mt(8.)
                    .child(text(why).text_sm().text_color("warning"))
                    .when_some(tabs, El::child),
            ),
            None => tabs,
        };
        shell(search, nav, title, tabs, body)
    }

    /// What matches the search: sections by name (and their plugin's), and
    /// the settings they declare by title and keywords. Best first.
    fn hits(sections: &Sections, query: &str) -> Vec<Hit> {
        let query = query.trim();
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

    /// The hits for `query`, each opened by action `open` with its index.
    fn results(&mut self, sections: &Sections, query: &str, open: &str) -> El {
        let hits = Self::hits(sections, query);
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
                    .on_click(action(open, ix))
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
        let Some(hit) = Self::hits(&Sections::load(), &self.query).into_iter().nth(ix) else {
            return;
        };
        self.kb.cancel();
        self.section = hit.panel;
        self.highlight = hit.setting;
        self.query.clear();
        self.selected = 0;
        host::set_input_text(SEARCH_INPUT, "");
    }

    /// [`Self::pick`] in [`COMPUTER`].
    fn pick_computer(&mut self, ix: usize) {
        let sections = Sections::load().for_computers();
        let Some(hit) = Self::hits(&sections, &self.computer_query).into_iter().nth(ix) else {
            return;
        };
        self.projects_ui.flush_inputs();
        self.computer_section = hit.panel;
        self.computer_highlight = hit.setting;
        self.computer_note = None;
        self.computer_query.clear();
        self.selected = 0;
        host::set_input_text(COMPUTER_SEARCH, "");
    }

    fn sessions_section(&self, hl: Option<&str>) -> El {
        let idle = host::idle_session_minutes();
        let idle_at = idle_stop(idle, self.idle_custom);
        div().size_full().scroll_y().p(18.).flex_col().gap(10.)
            .child(settings_heading("End idle sessions", hl == Some("idle-sessions")))
            .child(note(
                "Every thread you've written in keeps its agent and its MCP servers running. After this long with nothing running or waiting, the thread lets it \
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
            .child(div().h(1.).bg("border").my(8.))
            .child(self.archive_section(hl))
    }

    /// Settings → Sessions → Archive inactive worker threads: on or off, and after
    /// how long (a preset, or typed in [`ARCHIVE_INPUT`]).
    fn archive_section(&self, hl: Option<&str>) -> El {
        let AutoArchive { enabled, hours } = host::get_auto_archive();
        let presets = auto_archive::PRESETS.iter().map(|&preset| {
            ui::chip(auto_archive::label(preset))
                .selected(enabled && preset == hours)
                .dimmed(!enabled)
                .on_click(format!("auto-archive-after:{preset}"))
        });
        div()
            .flex_col()
            .gap(10.)
            .child(settings_heading("Archive inactive worker threads", hl == Some("auto-archive")))
            .child(note(
                "Background threads (the ones agents and schedules start, and any you move to the \
                 background) are archived after this long with no message either way. Your other \
                 conversations stay until you archive them. So do pinned threads, threads open in a \
                 pane or tab, ones with something running or waiting on you, and ones you restored. \
                 A project can set its own in Settings → Projects.",
            ))
            .child(ui::toggle(
                if enabled {
                    format!("Archive worker threads after {}", auto_archive::label(hours))
                } else {
                    "Archive inactive worker threads".to_owned()
                },
                enabled,
                "auto-archive-toggle",
            ))
            .child(
                div().flex_row().flex_wrap().items_center().gap(6.).children(presets).child(
                    number_field(text_input(ARCHIVE_INPUT, "or type").max_lines(1), "days")
                        .ml(6.)
                        .when(!enabled, |d| d.opacity(0.5)),
                ),
            )
            .child(note("Type a number of days, or add h or w for hours or weeks: 12h, 2w."))
            .when_some(self.archive_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
    }

    /// Save the auto-archive setting, and show its delay in its field.
    fn set_auto_archive(&mut self, next: AutoArchive) {
        self.archive_error = host::set_auto_archive(next).err();
        fill_archive_input(host::get_auto_archive().hours);
        self.archive_typed = None;
    }

    /// Apply what's typed in the auto-archive field, if anything was: it
    /// turns auto-archive on at that delay.
    fn apply_typed_archive(&mut self) {
        let Some(typed) = self.archive_typed.take() else { return };
        if typed.trim().is_empty() {
            fill_archive_input(host::get_auto_archive().hours);
            return;
        }
        match auto_archive::parse(&typed) {
            Some(hours) => self.set_auto_archive(AutoArchive { enabled: true, hours }),
            None => {
                self.archive_error =
                    Some("Type a number of days (up to 365), or hours or weeks: 12h, 2w.".into());
                // Still unapplied: try again on Enter.
                self.archive_typed = Some(typed);
            }
        }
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
}

/// The section picked in a Settings view, as drawn: the entry on the left
/// it's under, that entry's title, its group's tabs and the section itself.
struct Shown {
    /// The entry on the left's panel.
    top: Option<String>,
    title: String,
    tabs: Option<El>,
    body: El,
}

impl Shown {
    /// What `sections` shows for `picked`, the section mounted with
    /// `setting` highlighted and for `project` (empty: none); its tabs
    /// pick with `action`.
    fn of(
        sections: &Sections,
        picked: &str,
        setting: &str,
        project: &str,
        action_name: &str,
    ) -> Self {
        let current = sections.shown(picked);
        let top = current.map(|c| sections.top_of(c));
        let tabs = top.map(|t| sections.tabs(t)).unwrap_or_default();
        let body = match current {
            Some(s) => {
                let props = props(&[("setting", setting), ("project", project)]);
                mount(Ref::panel(s.panel.clone()).as_string(), "section", props)
            }
            None => div()
                .p(18.)
                .child(text("No plugin adds settings.").text_sm().text_color("text-muted")),
        };
        // A group's subsections, as tabs under its title.
        let tab_strip = (!tabs.is_empty()).then(|| {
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
                    .on_click(action(action_name, &t.panel))
                    .child(icon(&t.icon).size(13.).text_color(if on {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(text(if general { "General".to_owned() } else { t.title.clone() }))
            }))
        });
        Self {
            top: top.map(|t| t.panel.clone()),
            title: top.map(|s| s.title.clone()).unwrap_or_default(),
            tabs: tab_strip,
            body,
        }
    }
}

/// An entry in the list on the left, picked with `action_name`.
fn nav_entry(s: &SettingsSection, on: bool, action_name: &str) -> El {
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
        .on_click(action(action_name, &s.panel))
        .child(icon(&s.icon).size(14.).text_color(if on { "accent" } else { "text-faint" }))
        .child(text(s.title.clone()).truncate())
}

/// The search field atop the section list: input `id`, which takes `intercept`.
fn search_box(id: &str, intercept: &[&str]) -> El {
    div()
        .flex_none()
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
            div()
                .flex_1()
                .min_w_0()
                .child(text_input(id, "Search settings").intercept(intercept).max_lines(1)),
        )
}

/// A Settings view: the list on the left (under `search`), and the title,
/// tabs and body beside it.
fn shell(
    search: El,
    nav: impl Iterator<Item = El>,
    title: String,
    tabs: Option<El>,
    body: El,
) -> El {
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
                .child(search)
                // The sections scroll under the search field once they
                // outgrow the window.
                .child(div().flex_1().min_h_0().scroll_y().flex_col().gap(2.).children(nav)),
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
                        .when_some(tabs, El::child),
                )
                .child(div().flex_1().min_h_0().border_t(1.).border_color("border").child(body)),
        )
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

    /// Less the sections a paired computer isn't shown ([`NOT_ON_COMPUTERS`]).
    fn for_computers(mut self) -> Self {
        let kept = |panel: &str| !NOT_ON_COMPUTERS.contains(&panel);
        // A tab of a group left out goes with it (Workspaces with Layout),
        // rather than standing alone.
        let gone: Vec<String> =
            (self.subs.iter()).filter(|(g, _)| !kept(g)).map(|(_, s)| s.clone()).collect();
        self.all.retain(|s| kept(&s.panel) && !gone.contains(&s.panel));
        self.subs.retain(|(g, s)| kept(g) && kept(s));
        self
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

/// Put the auto-archive delay in its field.
fn fill_archive_input(hours: u32) {
    host::set_input_text(ARCHIVE_INPUT, &auto_archive::field_text(hours));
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

/// Map saved or deep-linked section ids from older versions onto their
/// current sections (before providers had their own sections, and before
/// Settings → Mobile and Settings → Computers merged into Settings → Remote).
fn migrate_section(section: &mut String, highlight: &mut Option<String>) {
    match section.as_str() {
        "hal.settings/claude" => {
            *section = if highlight.as_deref() == Some("idle-sessions") {
                "hal.settings/sessions"
            } else {
                "hal.claude/settings"
            }
            .into();
        }
        "hal.remote/computers" => {
            *section = "hal.remote/settings".into();
            if highlight.is_none() {
                *highlight = Some("computers".into());
            }
        }
        "hal.remote/mobile" => {
            *section = "hal.remote/settings".into();
        }
        _ => {}
    }
}

/// Which project Settings → Projects should preselect on a fresh window open:
/// an explicit `"project"` prop always wins; otherwise the current workspace's
/// local owning project if it matches one of the open projects.
fn initial_project(
    explicit: Option<String>,
    workspace_local_project: impl FnOnce() -> Option<String>,
    projects: impl FnOnce() -> Vec<Project>,
) -> Option<String> {
    if let Some(project) = explicit.filter(|p| !p.is_empty()) {
        return Some(project);
    }
    let candidate =
        workspace_local_project().filter(|p| !p.is_empty() && !hal_sdk::is_remote(p))?;
    projects().into_iter().any(|p| p.path == candidate).then_some(candidate)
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

    /// A tab of a group a paired computer's Settings leave out goes with it.
    #[test]
    fn a_left_out_groups_tabs_leave_with_it() {
        let sections = Sections {
            all: vec![
                section("hal.plugins/layout", 0),
                section("hal.layouts/settings", 0),
                section("hal.settings/providers", 0),
            ],
            subs: vec![("hal.plugins/layout".into(), "hal.layouts/settings".into())],
        }
        .for_computers();
        assert_eq!(panels(sections.all.iter().collect()), ["hal.settings/providers"]);
        assert!(sections.subs.is_empty());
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
    fn a_computers_settings_leave_out_the_windows_own_sections() {
        let all = vec![
            section("hal.themes/themes", 1),
            section("hal.settings/providers", 0),
            section("hal.codex/settings", 1),
            section("hal.settings/keybindings", 1),
            section("hal.remote/settings", 1),
            section("hal.about/settings", 0),
        ];
        let joined = vec![joined("hal.settings/providers", "hal.codex/settings", "Codex")];
        let s = Sections::group(all, joined).for_computers();
        let top = panels(s.top().collect());
        assert_eq!(top, ["hal.settings/providers", "hal.about/settings"]);
        // Groups keep their tabs.
        assert_eq!(s.shown("hal.settings/providers").unwrap().panel, "hal.codex/settings");
        // A section left out shows the first one instead.
        assert_eq!(s.shown("hal.themes/themes").unwrap().panel, "hal.codex/settings");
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

    fn project(path: &str) -> hal_sdk::Project {
        hal_sdk::Project {
            path: path.into(),
            name: path.rsplit('/').next().unwrap_or(path).into(),
            threads: Vec::new(),
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        }
    }

    #[test]
    fn initial_project_prefers_explicit_prop_then_matching_workspace_project() {
        use super::initial_project;

        // Explicit prop wins immediately without touching workspace or project list.
        let explicit = initial_project(
            Some("/repo/explicit".into()),
            || unreachable!("explicit prop wins"),
            || unreachable!("explicit prop wins"),
        );
        assert_eq!(explicit.as_deref(), Some("/repo/explicit"));

        // Blank explicit prop falls through to workspace's local project when open.
        let from_ws = initial_project(
            Some(String::new()),
            || Some("/repo/b".into()),
            || vec![project("/repo/a"), project("/repo/b")],
        );
        assert_eq!(from_ws.as_deref(), Some("/repo/b"));

        // Workspace project not in open projects keeps existing selection/fallback.
        let unmatched = initial_project(
            None,
            || Some("/repo/closed".into()),
            || vec![project("/repo/a"), project("/repo/b")],
        );
        assert_eq!(unmatched, None);

        // Remote or empty workspace preserves existing selection/fallback.
        let remote = initial_project(
            None,
            || Some("remote:srv:/repo/b".into()),
            || unreachable!("remote workspace rejected before listing projects"),
        );
        assert_eq!(remote, None);

        let empty =
            initial_project(None, || None, || unreachable!("empty workspace returns early"));
        assert_eq!(empty, None);
    }

    #[test]
    fn migrate_section_maps_legacy_remote_and_claude_panels() {
        use super::migrate_section;

        let mut sec = "hal.remote/computers".to_owned();
        let mut hl = None;
        migrate_section(&mut sec, &mut hl);
        assert_eq!(sec, "hal.remote/settings");
        assert_eq!(hl.as_deref(), Some("computers"));

        let mut sec = "hal.remote/computers".to_owned();
        let mut hl = Some("add-computer".to_owned());
        migrate_section(&mut sec, &mut hl);
        assert_eq!(sec, "hal.remote/settings");
        assert_eq!(hl.as_deref(), Some("add-computer"));

        let mut sec = "hal.remote/mobile".to_owned();
        let mut hl = None;
        migrate_section(&mut sec, &mut hl);
        assert_eq!(sec, "hal.remote/settings");
        assert_eq!(hl, None);

        let mut sec = "hal.settings/claude".to_owned();
        let mut hl = Some("idle-sessions".to_owned());
        migrate_section(&mut sec, &mut hl);
        assert_eq!(sec, "hal.settings/sessions");
    }
}
