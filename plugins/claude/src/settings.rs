//! Settings contributed by the Claude Code provider.

use hal_sdk::{
    token_setting::{self, Handled, TokenSetting},
    *,
};

const CLAUDE_DIR_INPUT: &str = "claude-config-dir";
/// Compacting idle threads before Claude's cache expires: its own plugin,
/// whose panel the Claude section shows under Prompt cache.
const IDLE_COMPACT: &str = "hal.idle-compact";
/// The composer: its `models` panel, at the top of the Claude section, lists
/// Claude's models to tick or untick for the picker.
const COMPOSER: &str = "hal.composer";
/// The Usage plugin: its `card` panel renders this provider's allowance.
const USAGE: &str = "hal.usage";
/// When Claude Code compacts a conversation on its own: the context size it
/// works to (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`). Auto leaves it to the CLI,
/// which uses the model's whole window when it has no tuned size for it.
pub(super) const AUTO_COMPACT: token_setting::Spec = token_setting::Spec {
    key: "auto-compact-window",
    stops: &[None, Some(200_000), Some(300_000), Some(400_000), Some(500_000), Some(750_000)],
    default: Some(400_000),
    none_label: "Auto",
    size_prefix: "",
    // The CLI refuses anything smaller.
    min: 100_000,
};

pub(super) struct Settings {
    /// The auto-compact window, applied to sessions started after it changes.
    pub(super) compact: TokenSetting,
    /// What's typed in the Claude folder field.
    claude_dir: String,
    /// Why the last folder change was refused.
    claude_dir_error: Option<String>,
    /// Why the last prompt cache change wasn't saved.
    cache_error: Option<String>,
    /// Why turning Claude Code off was refused (the last provider on).
    pub(super) claude_off_error: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            compact: TokenSetting::new(AUTO_COMPACT),
            claude_dir: String::new(),
            claude_dir_error: None,
            cache_error: None,
            claude_off_error: None,
        }
    }
}

pub(super) fn manifest(builder: ManifestBuilder) -> ManifestBuilder {
    builder
        .settings("settings", "Claude Code", models::provider_icon(super::ID))
        .setting("enabled", "Use Claude Code", "claude provider enable disable turn on off")
        .setting(
            "usage",
            "Usage allowance",
            "claude quota limit allowance remaining session week reset",
        )
        .setting("config-dir", "Claude config folder", "account login profile CLAUDE_CONFIG_DIR")
        .setting(
            "auto-compact",
            "Auto-compact",
            "auto compact autocompact context window size limit tokens summarize",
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
}

impl Settings {
    pub(super) fn handle(&mut self, event: &UiEvent) -> bool {
        if self.compact.handle(event) != Handled::No {
            return true;
        }
        let a = match event {
            UiEvent::InputChanged(state) if state.id == CLAUDE_DIR_INPUT => {
                self.claude_dir.clone_from(&state.text);
                self.claude_dir_error = None;
                return true;
            }
            UiEvent::InputSubmit(state) if state.id == CLAUDE_DIR_INPUT => {
                self.use_typed_claude_dir();
                return true;
            }
            UiEvent::Action(a) => a,
            _ => return false,
        };
        let (name, arg) = a.split_once(':').unwrap_or((a.as_str(), ""));
        match name {
            "prompt-cache" => self.cache_error = host::set_prompt_cache_1h(arg == "1h").err(),
            // "claude-dir:<path>"; an empty path is the default.
            "claude-dir" => self.set_claude_dir(arg),
            "use-claude-dir" => self.use_typed_claude_dir(),
            _ => return false,
        }
        true
    }
    pub(super) fn render(&self, hl: Option<&str>, claude_on: bool) -> El {
        let config = host::claude_config();
        let mut choices = config.found;
        if !choices.contains(&config.default_dir) {
            choices.insert(0, config.default_dir.clone());
        }
        if let Some(chosen) = config.chosen
            && !choices.contains(&chosen)
        {
            choices.push(chosen);
        }
        let options = choices.into_iter().map(|dir| {
            let is_default = dir == config.default_dir;
            // The default is stored as "nothing chosen", so it keeps following
            // the environment the app was started in.
            choice(dir == config.current, action("claude-dir", if is_default { "" } else { &dir }))
                .child(text(dir).flex_1().min_w_0().truncate().text_sm().mono())
                .when(is_default, |d| d.child(text("default").text_xs().text_color("text-faint")))
        });
        let one_hour = host::kv_get("cache-1h").as_deref() == Some("on");
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use Claude Code", hl == Some("enabled")))
            .child(note(
                "Run threads on Claude Code. Off, its models leave the picker and new threads \
                 use another provider. Running sessions can finish. Enable Claude Code again to resume a stopped session.",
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
            .when(plugin_loaded(USAGE) && claude_on, |d| {
                let props = props(&[
                    ("plugin", "hal.claude"),
                    ("provider", "claude"),
                    ("setting", hl.unwrap_or_default()),
                ]);
                let panel = Ref::panel(format!("{USAGE}/card")).as_string();
                d.child(mount(panel, "claude-allowance", props).h_auto().flex_none())
                    .child(div().h(6.))
            })
            // Then where a "new model" notification opens Settings (there's
            // no scrolling to a setting).
            .when(plugin_loaded(COMPOSER) && claude_on, |d| {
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
            .child(settings_heading("Auto-compact", hl == Some("auto-compact")))
            .child(note(
                "Claude Code summarizes a conversation on its own once its context nears this \
                 size, so long threads don't keep paying for (and slowing down on) everything \
                 said so far. Auto leaves it to Claude Code, which goes up to the model's whole \
                 window (1M on most models) unless it has a smaller size tuned for it. Applies \
                 to sessions started after the change.",
            ))
            .child(self.compact.row())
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
            .when(plugin_loaded(IDLE_COMPACT), |d| {
                let props = props(&[("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{IDLE_COMPACT}/settings")).as_string();
                // As tall as its content: a mount fills its box, which here
                // is the whole scrolling column.
                d.child(div().h(6.)).child(mount(panel, "idle-compact", props).h_auto().flex_none())
            })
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

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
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
