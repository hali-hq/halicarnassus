//! Settings contributed by the Claude Code provider.

use hal_sdk::{
    cli_update::{self, CliUpdate},
    env_vars,
    token_setting::{self, Handled, TokenSetting},
    *,
};

use super::accounts::Accounts;

const NAME_INPUT: &str = "account-name";
const DIR_INPUT: &str = "account-dir";
const RENAME_INPUT: &str = "account-rename";
const ENV_INPUT: &str = "account-env";
/// Compacting idle threads before Claude's cache expires: its own plugin,
/// whose panel the Claude section shows under Prompt cache.
const IDLE_COMPACT: &str = "hal.idle-compact";
/// The composer: its `models` panel, at the top of the Claude section, lists
/// Claude's models to tick or untick for the picker.
const COMPOSER: &str = "hal.composer";
/// The Refresh button under the model list.
pub(super) const REFRESH_MODELS: &str = "claude-refresh-models";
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

/// Where the model list stands, for the row under it.
pub(super) struct ModelList<'a> {
    /// A probe is asking the CLI for it.
    pub(super) listing: bool,
    /// The last probe got no list.
    pub(super) failed: bool,
    /// The CLI version that listed it.
    pub(super) version: Option<&'a str>,
}

pub(super) struct Settings {
    /// The auto-compact window, applied to sessions started after it changes.
    pub(super) compact: TokenSetting,
    /// What's typed for a new account: its name and folder.
    new_name: String,
    new_dir: String,
    /// Why the last account couldn't be added.
    add_error: Option<String>,
    /// The account being renamed, and its name as typed.
    renaming: Option<(String, String)>,
    /// The account whose variables are being edited, and what's typed.
    editing_env: Option<(String, String)>,
    /// Why turning Claude Code off was refused (the last provider on).
    pub(super) claude_off_error: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            compact: TokenSetting::new(AUTO_COMPACT),
            new_name: String::new(),
            new_dir: String::new(),
            add_error: None,
            renaming: None,
            editing_env: None,
            claude_off_error: None,
        }
    }
}

pub(super) fn manifest(builder: ManifestBuilder) -> ManifestBuilder {
    builder
        .settings("settings", "Claude Code", super::ICON)
        .setting("enabled", "Use Claude Code", "claude provider enable disable turn on off")
        .setting(
            "usage",
            "Usage allowance",
            "claude quota limit allowance remaining session week reset",
        )
        .setting(
            "accounts",
            "Accounts",
            "account login profile config folder CLAUDE_CONFIG_DIR environment variables env",
        )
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
        .setting(
            cli_update::SETTING,
            "CLI updates",
            "claude code cli update upgrade version auto-update latest",
        )
}

impl Settings {
    pub(super) fn handle(&mut self, event: &UiEvent) -> bool {
        if self.compact.handle(event) != Handled::No {
            return true;
        }
        let a = match event {
            UiEvent::InputChanged(state) => {
                match state.id.as_str() {
                    NAME_INPUT => self.new_name.clone_from(&state.text),
                    DIR_INPUT => self.new_dir.clone_from(&state.text),
                    RENAME_INPUT => {
                        if let Some((_, name)) = &mut self.renaming {
                            name.clone_from(&state.text);
                        }
                    }
                    ENV_INPUT => {
                        if let Some((_, typed)) = &mut self.editing_env {
                            typed.clone_from(&state.text);
                        }
                    }
                    _ => return false,
                }
                self.add_error = None;
                return true;
            }
            UiEvent::InputSubmit(state) => {
                match state.id.as_str() {
                    NAME_INPUT | DIR_INPUT => self.add_account(),
                    RENAME_INPUT => self.finish_rename(),
                    ENV_INPUT => self.save_env(),
                    _ => return false,
                }
                return true;
            }
            UiEvent::Action(a) => a,
            _ => return false,
        };
        let (name, arg) = a.split_once(':').unwrap_or((a.as_str(), ""));
        match name {
            "prompt-cache" => {
                host::kv_set("cache-1h", Some(if arg == "1h" { "on" } else { "off" }))
            }
            "account-add" => self.add_account(),
            "account-default" => {
                let mut accounts = Accounts::load();
                arg.clone_into(&mut accounts.default);
                accounts.save();
            }
            "account-remove" => {
                let mut accounts = Accounts::load();
                accounts.remove(arg);
                accounts.save();
            }
            "account-rename" => {
                let accounts = Accounts::load();
                let name = accounts.resolve(Some(arg)).map(|a| a.name.clone()).unwrap_or_default();
                self.editing_env = None;
                self.renaming = Some((arg.to_owned(), name.clone()));
                host::set_input_text(RENAME_INPUT, &name);
            }
            "account-rename-save" => self.finish_rename(),
            "account-rename-cancel" => self.renaming = None,
            "account-env" => {
                let accounts = Accounts::load();
                let env: Vec<_> = accounts
                    .resolve(Some(arg))
                    .map(|a| a.env.clone().into_iter().collect())
                    .unwrap_or_default();
                let typed = env_vars::text(&env);
                self.renaming = None;
                self.editing_env = Some((arg.to_owned(), typed.clone()));
                host::set_input_text(ENV_INPUT, &typed);
                host::focus_input(ENV_INPUT);
            }
            "account-env-save" => self.save_env(),
            "account-env-cancel" => self.editing_env = None,
            _ => return false,
        }
        true
    }

    fn add_account(&mut self) {
        let mut accounts = Accounts::load();
        match accounts.add(&self.new_name, &self.new_dir) {
            Ok(()) => {
                accounts.save();
                self.new_name.clear();
                self.new_dir.clear();
                host::set_input_text(NAME_INPUT, "");
                host::set_input_text(DIR_INPUT, "");
            }
            Err(err) => self.add_error = Some(err),
        }
    }

    fn finish_rename(&mut self) {
        if let Some((id, name)) = self.renaming.take() {
            let mut accounts = Accounts::load();
            accounts.rename(&id, &name);
            accounts.save();
        }
    }

    /// Give the account being edited the variables typed; with a word that
    /// isn't `KEY=VALUE`, keep editing (the row says why).
    fn save_env(&mut self) {
        let Some((id, typed)) = &self.editing_env else { return };
        let Ok(env) = env_vars::parse(typed) else { return };
        let mut accounts = Accounts::load();
        accounts.set_env(id, env);
        accounts.save();
        self.editing_env = None;
    }

    /// Each account: its initials, name and folder, and what can be done
    /// with it; then a row to add one.
    fn accounts(&self) -> El {
        let accounts = Accounts::load();
        let rows = accounts.list.iter().map(|a| {
            let is_default = a.id == accounts.default;
            let renaming = self.renaming.as_ref().is_some_and(|(id, _)| *id == a.id);
            let editing_env =
                self.editing_env.as_ref().filter(|(id, _)| *id == a.id).map(|(_, t)| t.as_str());
            let env: Vec<_> = a.env.clone().into_iter().collect();
            let label = if let Some(typed) = editing_env {
                let (hint, color) = match env_vars::parse(typed) {
                    Ok(env) if env.is_empty() => ("No variables".to_owned(), "text-muted"),
                    Ok(_) => ("Copied into each new thread on it".to_owned(), "text-muted"),
                    Err(word) => (format!("\"{word}\" isn't KEY=VALUE"), "danger"),
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(4.)
                    .child(field(
                        text_input(ENV_INPUT, "KEY=VALUE KEY2=VALUE2").mono().max_lines(1),
                    ))
                    .child(text(hint).text_xs().text_color(color))
            } else if renaming {
                div().flex_1().min_w_0().child(field(text_input(RENAME_INPUT, "Name").max_lines(1)))
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .child(
                        div()
                            .flex_row()
                            .gap(6.)
                            .items_center()
                            .child(text(a.name.clone()).text_sm().truncate())
                            .when(is_default, |d| {
                                d.child(text("default").text_xs().text_color("text-faint"))
                            }),
                    )
                    .child(text(a.dir.clone()).text_xs().mono().text_color("text-muted").truncate())
                    .when(!env.is_empty(), |d| {
                        d.child(
                            text(env_vars::text(&env))
                                .text_xs()
                                .mono()
                                .text_color("text-faint")
                                .truncate(),
                        )
                    })
            };
            let buttons = if editing_env.is_some() {
                div()
                    .flex_row()
                    .gap(6.)
                    .child(primary_button("Save").on_click("account-env-save"))
                    .child(button("Cancel").on_click("account-env-cancel"))
            } else if renaming {
                div()
                    .flex_row()
                    .gap(6.)
                    .child(primary_button("Save").on_click("account-rename-save"))
                    .child(button("Cancel").on_click("account-rename-cancel"))
            } else {
                div()
                    .flex_row()
                    .gap(6.)
                    .when(!is_default, |d| {
                        d.child(button("Make default").on_click(action("account-default", &a.id)))
                    })
                    // A value with spaces (set with `account-env`) can't
                    // round-trip through the one-line field.
                    .when(env_vars::editable(&env), |d| {
                        d.child(button("Environment…").on_click(action("account-env", &a.id)))
                    })
                    .child(button("Rename").on_click(action("account-rename", &a.id)))
                    .child(button("Remove").on_click(action("account-remove", &a.id)))
            };
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(10.)
                .py(8.)
                .rounded(8.)
                .border_1()
                .border_color("border")
                .child(ui::account_badge(a.initials.clone()))
                .child(label)
                .child(buttons)
        });
        let can_add = !self.new_name.trim().is_empty() && !self.new_dir.trim().is_empty();
        div()
            .flex_col()
            .gap(6.)
            .children(rows)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(div().w(140.).child(field(text_input(NAME_INPUT, "Name").max_lines(1))))
                    .child(div().flex_1().min_w_0().child(field(
                        text_input(DIR_INPUT, "Folder, e.g. ~/.claude-work").max_lines(1),
                    )))
                    .child(
                        primary_button("Add")
                            .when(!can_add, |d| d.opacity(0.5))
                            .on_click("account-add"),
                    ),
            )
            .when_some(self.add_error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
    }
    pub(super) fn render(
        &self,
        hl: Option<&str>,
        claude_on: bool,
        models: &ModelList<'_>,
        cli: &CliUpdate,
    ) -> El {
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
                d.child(mount(panel, "models", props).h_auto().flex_none())
                    .child(model_list_row(models))
                    .child(div().h(6.))
            })
            .child(settings_heading("Accounts", hl == Some("accounts")))
            .child(note(
                "Each account is a Claude Code config folder (CLAUDE_CONFIG_DIR) with its own \
                 login, settings and sessions. New threads start on the default, and changing it \
                 doesn't move existing ones; pick another in the model menu. To log in to a \
                 new folder, run `CLAUDE_CONFIG_DIR=<folder> claude` in a terminal. An \
                 account's environment variables are copied into each new thread on it when \
                 the thread starts; a thread's own variables win, and later changes leave \
                 existing threads alone.",
            ))
            .child(self.accounts())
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
            .when(plugin_loaded(IDLE_COMPACT), |d| {
                let props = props(&[("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{IDLE_COMPACT}/settings")).as_string();
                // As tall as its content: a mount fills its box, which here
                // is the whole scrolling column.
                d.child(div().h(6.)).child(mount(panel, "idle-compact", props).h_auto().flex_none())
            })
            .when(claude_on, |d| d.child(div().h(6.)).child(cli.section(hl)))
    }
}

/// Under the model list: which CLI listed it, and a button to ask again.
fn model_list_row(models: &ModelList<'_>) -> El {
    let said = match (models.listing, models.version) {
        (true, _) => "Asking Claude Code for its models…".to_owned(),
        (false, Some(v)) => format!("Listed by Claude Code {v}"),
        (false, None) => "Claude Code hasn't listed its models yet".to_owned(),
    };
    div()
        .flex_col()
        .gap(6.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(if models.listing {
                    spinner()
                } else {
                    icon("refresh").size(14.).text_color("text-muted")
                })
                .child(text(said).flex_1().min_w_0().text_sm())
                .when(!models.listing, |d| {
                    d.child(button("Refresh models").on_click(REFRESH_MODELS))
                }),
        )
        .child(note(
            "The list comes from the Claude Code CLI. A new model shows here once the CLI \
             knows it: update the CLI under CLI updates, then refresh.",
        ))
        .when(models.failed && !models.listing, |d| {
            d.child(
                text(
                    "Claude Code didn't list its models. Check that it's installed and logged in, then refresh.",
                )
                .text_xs()
                .text_color("warning"),
            )
        })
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

#[cfg(test)]
mod tests {
    use hal_sdk::{El, EventKind, NodeKind};

    use super::{ModelList, REFRESH_MODELS, model_list_row};

    fn texts(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(spec) => Some(spec.content),
                _ => None,
            })
            .collect()
    }

    fn clicks(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .flat_map(|n| n.on)
            .filter(|h| h.event == EventKind::Click)
            .map(|h| h.action)
            .collect()
    }

    #[test]
    fn the_row_names_the_cli_and_offers_refresh() {
        let models = ModelList { listing: false, failed: false, version: Some("2.1.0") };
        let said = texts(model_list_row(&models));
        assert!(said.iter().any(|t| t == "Listed by Claude Code 2.1.0"), "{said:?}");
        assert!(!said.iter().any(|t| t.contains("didn't list")), "{said:?}");
        assert_eq!(clicks(model_list_row(&models)), [REFRESH_MODELS]);
    }

    #[test]
    fn while_listing_there_is_no_button_and_no_warning() {
        let models = ModelList { listing: true, failed: true, version: Some("2.1.0") };
        let said = texts(model_list_row(&models));
        assert!(said.iter().any(|t| t == "Asking Claude Code for its models…"), "{said:?}");
        assert!(!said.iter().any(|t| t.contains("didn't list")), "{said:?}");
        assert!(clicks(model_list_row(&models)).is_empty());
    }

    #[test]
    fn a_failed_list_says_why_and_can_be_refreshed() {
        let models = ModelList { listing: false, failed: true, version: None };
        let said = texts(model_list_row(&models));
        assert!(said.iter().any(|t| t == "Claude Code hasn't listed its models yet"), "{said:?}");
        assert!(said.iter().any(|t| t.contains("didn't list its models")), "{said:?}");
        assert_eq!(clicks(model_list_row(&models)), [REFRESH_MODELS]);
    }
}
