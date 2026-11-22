//! Settings (⌘,): a list of sections on the left and the picked one beside
//! it. Sections come from plugins: any manifest can add one with
//! `.settings(panel, title, icon)`, and its panel is mounted here. This
//! plugin adds the Claude section itself (config folder, prompt cache): app
//! settings no other plugin owns.
//!
//! Open it at a section with `hal_sdk::open_settings(Some("<plugin>/<panel>"))`.

use hal_sdk::*;

const CLAUDE_DIR_INPUT: &str = "claude-config-dir";

/// Sections listed first, in this order; the rest follow in load order.
const ORDER: &[&str] = &["hal.themes/themes", "hal.settings/claude", "hal.plugins/plugins", "hal.plugins/layout"];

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
}
persist!(Settings { section, claude_dir });

impl Plugin for Settings {
    fn manifest(&self) -> Manifest {
        manifest("hal.settings", "Settings")
            .description("Settings, with sections any plugin can add")
            .window("settings", "Settings", WindowSize::Dialog)
            .settings("claude", "Claude", "sparkle")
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
            "claude" => self.claude_section(),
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
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "section" => self.section = arg.to_owned(),
            "prompt-cache" => self.cache_error = host::set_prompt_cache_1h(arg == "1h").err(),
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
            self.took_prop = Some(view.id);
            if let Some(section) = prop(view, "section").filter(|s| !s.is_empty()) {
                self.section = section;
            }
        }
        let sections = Self::sections();
        let current = sections.iter().find(|s| s.panel == self.section).or(sections.first()).cloned();
        let nav = sections.iter().map(|s| {
            let on = current.as_ref().is_some_and(|c| c.panel == s.panel);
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
        // The host draws the window around this (a dialog: card, title, ✕).
        div()
            .size_full()
            .flex_row()
            .child(
                div()
                    .w(168.)
                    .flex_none()
                    .h_full()
                    .flex_col()
                    .gap(2.)
                    .p(10.)
                    .border_r(1.)
                    .border_color("border")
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
                            .flex_row()
                            .items_center()
                            .px(18.)
                            .pt(16.)
                            .pb(12.)
                            .child(
                                text(current.as_ref().map(|s| s.title.clone()).unwrap_or_default())
                                    .flex_1()
                                    .text_base()
                                    .semibold(),
                            ),
                    )
                    .child(div().flex_1().min_h_0().border_t(1.).border_color("border").child(match &current {
                        Some(s) => mount(Ref::panel(s.panel.clone()).as_string(), "section", "{}"),
                        None => div()
                            .p(18.)
                            .child(text("No plugin adds settings.").text_sm().text_color("text-muted")),
                    })),
            )
    }

    fn claude_section(&self) -> El {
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
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(heading("Claude config folder"))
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
            .child(heading("Prompt cache"))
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

fn heading(label: &str) -> El {
    text(label).text_xs().semibold().text_color("text-faint")
}

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
}

fn field(input: El) -> El {
    div().px(10.).py(8.).rounded(8.).bg("surface").border_1().border_color("border-strong").text_sm().child(input)
}

export_plugin!(Settings);
