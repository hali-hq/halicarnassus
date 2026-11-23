//! Settings (⌘,): a list of sections on the left and the picked one beside
//! it. Sections come from plugins: any manifest can add one with
//! `.settings(panel, title, icon)`, and its panel is mounted here. This
//! plugin adds the Claude section itself (config folder, prompt cache, idle
//! sessions): app settings no other plugin owns. Under Prompt cache it mounts
//! `hal.idle-compact`'s panel, which is about Claude's cache too.
//!
//! Open it at a section with `hal_sdk::open_settings(Some("<plugin>/<panel>"))`.
//!
//! The search box finds sections by name and the settings they declare
//! (`.setting(id, title, keywords)`); picking one opens its section with
//! `{"setting": "<id>"}` in the section's props, so it can highlight it.

mod keys;

use hal_sdk::*;

const CLAUDE_DIR_INPUT: &str = "claude-config-dir";
const SEARCH_INPUT: &str = "settings-search";
const KEYBINDINGS: &str = "hal.settings/keybindings";
/// Compacting idle threads before Claude's cache expires: its own plugin,
/// whose panel the Claude section shows under Prompt cache.
const IDLE_COMPACT: &str = "hal.idle-compact";
/// Search results shown at most.
const MAX_HITS: usize = 40;
/// The idle-session timeouts offered, in minutes (0: never), and their labels.
const IDLE_CHOICES: &[(u32, &str)] =
    &[(15, "15 minutes"), (60, "1 hour"), (240, "4 hours"), (1440, "1 day"), (0, "Never")];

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
    "hal.settings/claude",
    "hal.composer/settings",
    "hal.terminal/settings",
    "hal.files/settings",
    "hal.settings/keybindings",
    "hal.plugins/plugins",
    "hal.plugins/layout",
];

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
    /// Why the last idle-session change wasn't saved.
    idle_error: Option<String>,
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
            .settings("claude", "Claude", "sparkle")
            .setting("config-dir", "Claude config folder", "account login profile CLAUDE_CONFIG_DIR")
            .setting("prompt-cache", "Prompt cache", "cost cache lifetime 1 hour 5 minutes ttl")
            // Drawn by hal.idle-compact's panel, mounted in this section.
            .setting(
                "compact",
                "Compact before the cache expires",
                "prompt cache expire expiry idle compact summary cost tokens",
            )
            .setting("idle-sessions", "End idle sessions", "process memory timeout quit stop agent codex")
            .settings("keybindings", "Keybindings", "command")
            .setting("shortcuts", "Keyboard shortcuts", "keys hotkeys keybindings bind chord")
            .command("open", "Settings…", Some("cmd-,"))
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
        match view.surface.as_str() {
            "claude" => self.claude_section(highlighted_setting(view).as_deref()),
            "keybindings" => self.kb.render(view),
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
            UiEvent::InputChanged(state) if state.id == SEARCH_INPUT => {
                if state.text != self.query {
                    self.query = state.text;
                    self.selected = 0;
                }
                return;
            }
            UiEvent::InputKey((state, key)) if state.id == SEARCH_INPUT => {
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
            "idle-sessions" => {
                if let Ok(minutes) = arg.parse() {
                    self.idle_error = host::set_idle_session_minutes(minutes).err();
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
    /// Every section, the known ones first.
    fn sections() -> Vec<SettingsSection> {
        let mut sections = host::settings_sections();
        sections.sort_by_key(|s| ORDER.iter().position(|p| *p == s.panel).unwrap_or(ORDER.len()));
        sections
    }

    fn frame(&mut self, view: &ViewInfo) -> El {
        if self.took_prop != Some(view.id) {
            // Opened again: take its section, start with an empty search, and
            // give the search box the keyboard once it exists.
            self.took_prop = Some(view.id);
            if let Some(section) = prop(view, "section").filter(|s| !s.is_empty()) {
                self.section = section;
                self.highlight = None;
            }
            self.query.clear();
            host::set_timer(30, "focus-search");
        }
        let sections = Self::sections();
        let current = sections.iter().find(|s| s.panel == self.section).or(sections.first()).cloned();
        let searching = !self.query.trim().is_empty();
        let nav = sections.iter().map(|s| {
            let on = !searching && current.as_ref().is_some_and(|c| c.panel == s.panel);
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
            let body = match &current {
                Some(s) => {
                    let props = props(&[("setting", self.highlight.as_deref().unwrap_or_default())]);
                    mount(Ref::panel(s.panel.clone()).as_string(), "section", props)
                }
                None => div().p(18.).child(text("No plugin adds settings.").text_sm().text_color("text-muted")),
            };
            (current.as_ref().map(|s| s.title.clone()).unwrap_or_default(), body)
        };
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
                                        .intercept(&["up", "down", "enter"])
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
                    .child(div().flex_none().px(18.).pt(16.).pb(12.).child(text(title).text_base().semibold()))
                    .child(div().flex_1().min_h_0().border_t(1.).border_color("border").child(body)),
            )
    }

    /// What matches the search: sections by name (and their plugin's), and
    /// the settings they declare by title and keywords. Best first.
    fn hits(&self, sections: &[SettingsSection]) -> Vec<Hit> {
        let query = self.query.trim();
        let mut hits: Vec<(i32, Hit)> = Vec::new();
        for s in sections {
            if let Some(score) = match_score(query, &s.title, &s.plugin_name) {
                hits.push((score + 1, Hit { panel: s.panel.clone(), setting: None, title: s.title.clone(), detail: "Section".into(), icon: s.icon.clone() }));
            }
            for item in &s.items {
                if let Some(score) = match_score(query, &item.title, &format!("{} {}", item.keywords, s.title)) {
                    hits.push((
                        score,
                        Hit {
                            panel: s.panel.clone(),
                            setting: Some(item.id.clone()),
                            title: item.title.clone(),
                            detail: s.title.clone(),
                            icon: s.icon.clone(),
                        },
                    ));
                }
            }
        }
        // Shortcuts too: opening one shows it in Keybindings.
        let keybindings = sections.iter().find(|s| s.panel == KEYBINDINGS);
        if let Some(section) = keybindings {
            for b in host::keybindings() {
                let keys: Vec<String> = b.keys.iter().map(|k| util::pretty_keys(k)).collect();
                if let Some(score) = match_score(query, &b.title, &format!("{} shortcut", b.owner)) {
                    hits.push((
                        score - 2,
                        Hit {
                            panel: KEYBINDINGS.into(),
                            setting: Some(format!("kb:{}", b.id)),
                            title: b.title,
                            detail: if keys.is_empty() { "No shortcut".into() } else { keys.join(", ") },
                            icon: section.icon.clone(),
                        },
                    ));
                }
            }
        }
        hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        hits.into_iter().map(|(_, hit)| hit).take(MAX_HITS).collect()
    }

    fn results(&mut self, sections: &[SettingsSection]) -> El {
        let hits = self.hits(sections);
        self.selected = self.selected.min(hits.len().saturating_sub(1));
        if hits.is_empty() {
            return div().p(18.).child(text("Nothing matches.").text_sm().text_color("text-muted"));
        }
        div().size_full().scroll_y().p(8.).flex_col().gap(2.).children(hits.into_iter().enumerate().map(|(ix, hit)| {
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
                .child(icon(&hit.icon).size(14.).text_color(if on { "accent" } else { "text-faint" }))
                .child(text(hit.title).text_sm().text_color("text"))
                .child(text(hit.detail).text_xs().text_color("text-faint"))
        }))
    }

    /// Open the section a hit belongs to, at its setting.
    fn pick(&mut self, ix: usize) {
        let Some(hit) = self.hits(&Self::sections()).into_iter().nth(ix) else { return };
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
        let one_hour = host::prompt_cache_1h();
        let idle = host::idle_session_minutes();
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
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
                    .child(div().flex_1().min_w_0().child(field(
                        text_input(CLAUDE_DIR_INPUT, "Another folder, e.g. ~/.claude-work").max_lines(1),
                    )))
                    .child(
                        primary_button("Use")
                            .when(self.claude_dir.trim().is_empty(), |d| d.opacity(0.5))
                            .on_click("use-claude-dir"),
                    ),
            )
            .when_some(self.claude_dir_error.clone(), |d, err| d.child(text(err).text_xs().text_color("danger")))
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
                    .child(choice(one_hour, action("prompt-cache", "1h")).flex_1().child(text("1 hour").text_sm()))
                    .child(
                        choice(!one_hour, action("prompt-cache", "5m")).flex_1().child(text("5 minutes").text_sm()),
                    ),
            )
            .when_some(self.cache_error.clone(), |d, err| d.child(text(err).text_xs().text_color("danger")))
            .when(loaded(IDLE_COMPACT), |d| {
                let props = props(&[("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{IDLE_COMPACT}/settings")).as_string();
                d.child(div().h(6.)).child(mount(panel, "idle-compact", props))
            })
            .child(div().h(6.))
            .child(settings_heading("End idle sessions", hl == Some("idle-sessions")))
            .child(note(
                "Every thread you've written in keeps its agent running (Claude Code, its MCP \
                 servers). After this long with nothing running or waiting, the thread lets it \
                 go; the next message starts it again and picks up the conversation, after a few \
                 seconds' wait. Threads with background tasks, crons or loops keep theirs.",
            ))
            .child(div().flex_row().gap(6.).children(IDLE_CHOICES.iter().map(|&(minutes, label)| {
                choice(idle == minutes, action("idle-sessions", minutes)).flex_1().child(text(label).text_sm())
            })))
            .when_some(self.idle_error.clone(), |d, err| d.child(text(err).text_xs().text_color("danger")))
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

/// How well `query` matches: every word in it must start a word of `title`
/// or `more` (else appear inside one). Words found in the title count most.
/// `None`: no match.
fn match_score(query: &str, title: &str, more: &str) -> Option<i32> {
    let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect::<Vec<_>>();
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

fn field(input: El) -> El {
    div().px(10.).py(8.).rounded(8.).bg("surface").border_1().border_color("border-strong").text_sm().child(input)
}

export_plugin!(Settings);

#[cfg(test)]
mod tests {
    use super::match_score;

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
