//! The welcome on a first run (`host::first_run`), over the whole window
//! until it's done (`open-blocking`: Esc doesn't close it):
//!
//! 1. **Providers.** Claude Code, Codex, local models: whether each is
//!    installed (provider plugins find out when asked, `provider.detect`),
//!    a switch for each, and which one new threads use. A provider that turns
//!    out to be installed is switched on, one that isn't off, until the user
//!    switches it themselves. One has to stay on. Switches apply at once, as
//!    in Settings (Claude Code's through the host, the others' through their
//!    plugin's `provider.set-enabled`); the default is saved on Continue, as
//!    Settings' new-thread model.
//!
//!    Each provider that's on has a "Models · n of m" line that opens its
//!    checklist: which of its models the picker shows, all by default, at
//!    least one each. It's Settings' "Models in the picker" (the same list,
//!    `models::picker_models`), kept by the composer, which this tells
//!    (`show-model` / `hide-model`) as each box is ticked. A copy is kept
//!    here too, for drawing and for coming back after a quit.
//! 2. **Project.** A folder for the first thread (the host's folder picker),
//!    or none for now: the app then shows its empty state until there's one.
//!    Skipped when there's a project already (`halicarnassus <path>`).
//!
//! Where it got to is kept (`host::kv`), so quitting halfway comes back to
//! it; finishing marks it done, and it never shows again on this data folder
//! (even though skipping the folder leaves the app nothing to save, so the
//! host still calls the next launch a first run).
//! Every step works from the keyboard: the keys are rebindable (`.key`). The
//! cursor walks providers and the models of open checklists alike.

use std::collections::BTreeSet;

use hal_sdk::interests::{Interest, Topic};
use hal_sdk::*;

const ID: &str = "hal.onboarding";
const PANEL: &str = "welcome";
/// `host::kv`: the step to show, while onboarding isn't finished.
const STEP_KEY: &str = "step";
/// `host::kv`: set once onboarding is finished, so it never shows again.
const DONE_KEY: &str = "done";
/// `host::kv`: the models unticked here, as a JSON list of exact ids.
const HIDDEN_KEY: &str = "hidden-models";
/// `host::pick_folder` token.
const FOLDER: &str = "folder";
/// Claude Code's provider id.
const CLAUDE: &str = models::CLAUDE;
/// The plugin that keeps which models the picker shows.
const COMPOSER: &str = "hal.composer";

/// The keys, by name: (name, what it does, default keys).
const KEYS: &[(&str, &str, &[&str])] = &[
    ("up", "Welcome: select the row above", &["up", "k"]),
    ("down", "Welcome: select the row below", &["down", "j"]),
    ("toggle", "Welcome: turn the selected provider or model on or off", &["space"]),
    ("default", "Welcome: make the selected provider the default", &["d"]),
    ("expand", "Welcome: show the selected provider's models", &["right", "l"]),
    ("collapse", "Welcome: hide the selected provider's models", &["left", "h"]),
    ("next", "Welcome: continue", &["enter"]),
    ("back", "Welcome: back to providers", &["backspace"]),
    ("folder", "Welcome: choose a project folder", &["o"]),
    ("skip", "Welcome: skip choosing a project", &["s"]),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Providers,
    Project,
}

impl Step {
    fn key(self) -> &'static str {
        match self {
            Step::Providers => "providers",
            Step::Project => "project",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "providers" => Some(Step::Providers),
            "project" => Some(Step::Project),
            _ => None,
        }
    }
}

/// A model in a provider's checklist.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    /// Its exact id (`models::model_id`), as the picker's hidden list has it.
    id: String,
    name: String,
    description: String,
}

/// A line the cursor can be on: a provider (by its index in
/// `host::providers`), or one of its models in an open checklist.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Provider(usize),
    Model(usize, String),
}

impl Row {
    fn provider(&self) -> usize {
        match self {
            Row::Provider(ix) | Row::Model(ix, _) => *ix,
        }
    }
}

/// What the providers step shows: the providers, and each one's models.
struct Snapshot {
    providers: Vec<ProviderInfo>,
    /// By provider, in `providers`' order.
    models: Vec<Vec<Entry>>,
}

impl Snapshot {
    fn load() -> Self {
        let providers = host::providers();
        let known = models::Providers::load();
        let all = host::models();
        let models = providers
            .iter()
            .map(|p| {
                models::picker_models(&all, &p.id, &known)
                    .into_iter()
                    .map(|m| Entry {
                        id: models::model_id(m, &known),
                        name: m.display_name.clone(),
                        description: m.description.clone(),
                    })
                    .collect()
            })
            .collect();
        Snapshot { providers, models }
    }
}

#[derive(Default)]
struct Onboarding {
    /// Showing (or about to); `None` once finished, or never needed.
    step: Option<Step>,
    /// The row the keyboard is on, by its place in [`rows`].
    selected: usize,
    /// The provider new threads use; `None`: the first that's on.
    default: Option<String>,
    /// Providers whose model checklist is open.
    expanded: BTreeSet<String>,
    /// Models unticked here (exact ids): left out of the picker.
    hidden: BTreeSet<String>,
    /// Providers asked whether they're installed.
    asked: BTreeSet<String>,
    /// Providers switched by what was found (or by the user): not again.
    settled: BTreeSet<String>,
    /// A timer is armed to switch the providers detection just found.
    settling: bool,
    /// Why the last switch was refused.
    error: Option<String>,
    /// The view had the keyboard given to it.
    focused: Option<u64>,
}

/// Where to get each provider, for those that aren't installed.
fn install_url(id: &str) -> Option<&'static str> {
    match id {
        CLAUDE => Some("https://claude.com/claude-code"),
        "hal.codex" => Some("https://developers.openai.com/codex"),
        "hal.local" => Some("https://ollama.com"),
        _ => None,
    }
}

/// A provider's one-line description on the welcome.
fn blurb(id: &str) -> &'static str {
    match id {
        CLAUDE => "Anthropic's coding agent.",
        "hal.codex" => "OpenAI's coding agent.",
        "hal.local" => "Small models served on this Mac (Ollama, LM Studio…).",
        _ => "",
    }
}

/// What's known about whether it's there, in words.
fn status_line(p: &ProviderInfo) -> (&'static str, &'static str, String) {
    match (p.enabled, p.available, p.installed) {
        (true, true, _) => ("check", "success", "Ready".to_owned()),
        (_, _, Some(true)) => ("check", "success", "Installed".to_owned()),
        (_, _, Some(false)) => ("alert", "text-muted", "Not installed".to_owned()),
        (true, false, None) if !p.note.is_empty() => ("refresh", "text-muted", p.note.clone()),
        _ => ("refresh", "text-muted", "Checking…".to_owned()),
    }
}

/// The provider new threads would use: the chosen one while it's on, else
/// Claude Code if it's on, else the first that is.
fn effective_default(providers: &[ProviderInfo], chosen: Option<&str>) -> Option<String> {
    let on = |id: &str| providers.iter().any(|p| p.id == id && p.enabled);
    chosen
        .filter(|id| on(id))
        .map(str::to_owned)
        .or_else(|| on(CLAUDE).then(|| CLAUDE.to_owned()))
        .or_else(|| providers.iter().find(|p| p.enabled).map(|p| p.id.clone()))
}

/// The model to save as new threads' default for `provider`: none for Claude
/// Code (its own default), else the first it offers that isn't hidden.
fn default_model(provider: &str, models: &[Entry], hidden: &BTreeSet<String>) -> Option<String> {
    if provider == CLAUDE {
        return None;
    }
    models.iter().find(|m| !hidden.contains(&m.id)).map(|m| m.id.clone())
}

/// Which providers detection should switch, and how: (id, on). Only those
/// not settled yet whose install state is known now; Claude Code is left as
/// it is (on), since nothing else may be there.
fn to_settle(providers: &[ProviderInfo], settled: &BTreeSet<String>) -> Vec<(String, bool)> {
    providers
        .iter()
        .filter(|p| p.id != CLAUDE && !settled.contains(&p.id))
        .filter_map(|p| p.installed.map(|installed| (p.id.clone(), installed)))
        .collect()
}

/// The lines the cursor walks: each provider, then the models of its
/// checklist while that's open (and the provider is on).
fn rows(snap: &Snapshot, expanded: &BTreeSet<String>) -> Vec<Row> {
    let mut out = Vec::new();
    for (ix, p) in snap.providers.iter().enumerate() {
        out.push(Row::Provider(ix));
        if p.enabled && expanded.contains(&p.id) {
            out.extend(snap.models[ix].iter().map(|m| Row::Model(ix, m.id.clone())));
        }
    }
    out
}

/// Whether `id` may be unticked: one of `models` has to stay shown.
fn can_hide(models: &[Entry], hidden: &BTreeSet<String>, id: &str) -> bool {
    models.iter().any(|m| m.id != id && !hidden.contains(&m.id))
}

fn load_hidden() -> BTreeSet<String> {
    let Some(saved) = host::kv_get(HIDDEN_KEY) else { return BTreeSet::new() };
    json::Value::parse(&saved)
        .as_ref()
        .and_then(json::Value::as_array)
        .map(|values| values.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn save_hidden(hidden: &BTreeSet<String>) {
    let values = hidden.iter().map(|v| json::Value::String(v.clone())).collect();
    let saved = (!hidden.is_empty()).then(|| json::Value::Array(values).to_string());
    host::kv_set(HIDDEN_KEY, saved.as_deref());
}

impl Onboarding {
    fn open() {
        host::open_blocking(&format!("{ID}/{PANEL}"), "{}");
    }

    fn go(&mut self, step: Step) {
        self.step = Some(step);
        self.error = None;
        host::kv_set(STEP_KEY, Some(step.key()));
    }

    fn finish(&mut self) {
        self.step = None;
        host::kv_set(STEP_KEY, None);
        host::kv_set(DONE_KEY, Some("1"));
        host::kv_set(HIDDEN_KEY, None);
        host::set_view_keys(&[]);
        host::close_modal();
    }

    /// Ask the provider plugins we haven't yet whether they're installed.
    fn detect(&mut self) {
        for p in host::providers() {
            if p.id != CLAUDE && self.asked.insert(p.id.clone()) {
                host::call_plugin(&p.id, agent::DETECT, &[]);
            }
        }
    }

    /// Turn a provider on or off, as the user (or detection) asked.
    fn switch(&mut self, id: &str, on: bool) {
        self.error = None;
        if id == CLAUDE {
            if let Err(err) = host::set_claude_enabled(on) {
                self.error = Some(err);
            }
            return;
        }
        if !on && !agent::others_on(id) {
            self.error = Some(agent::LAST_ONE.to_owned());
            return;
        }
        host::call_plugin(id, agent::SET_ENABLED, &[if on { "on" } else { "off" }.to_owned()]);
    }

    /// Tick or untick a model: the picker shows it or not.
    fn toggle_model(&mut self, models: &[Entry], id: &str) {
        self.error = None;
        let shown = self.hidden.contains(id);
        if !shown && !can_hide(models, &self.hidden, id) {
            self.error = Some("Keep at least one of its models.".to_owned());
            return;
        }
        if shown {
            self.hidden.remove(id);
        } else {
            self.hidden.insert(id.to_owned());
        }
        save_hidden(&self.hidden);
        let method = if shown { "show-model" } else { "hide-model" };
        host::call_plugin(COMPOSER, method, &[id.to_owned()]);
    }

    /// Switch the providers detection just found (or didn't).
    fn settle(&mut self) {
        self.settling = false;
        if self.step != Some(Step::Providers) {
            return;
        }
        let providers = host::providers();
        for (id, installed) in to_settle(&providers, &self.settled) {
            self.settled.insert(id.clone());
            let enabled = providers.iter().any(|p| p.id == id && p.enabled);
            if enabled != installed {
                self.switch(&id, installed);
                // Not a refusal of the user's: detection just leaves it.
                self.error = None;
            }
        }
    }

    fn act(&mut self, name: &str) {
        match self.step {
            Some(Step::Providers) => self.act_providers(name),
            Some(Step::Project) => match name {
                "back" => self.go(Step::Providers),
                // Enter does what the primary button does.
                "folder" | "next" => host::pick_folder(FOLDER, "Open Project"),
                "skip" => self.finish(),
                _ => {}
            },
            None => {}
        }
    }

    fn act_providers(&mut self, name: &str) {
        let snap = Snapshot::load();
        let all = rows(&snap, &self.expanded);
        self.selected = self.selected.min(all.len().saturating_sub(1));
        let Some(row) = all.get(self.selected).cloned() else { return };
        let ix = row.provider();
        let p = &snap.providers[ix];
        // A refusal is about the row it happened on.
        if matches!(name, "up" | "down" | "expand" | "collapse") {
            self.error = None;
        }
        match name {
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected = (self.selected + 1).min(all.len().saturating_sub(1)),
            "toggle" => match &row {
                Row::Provider(_) => {
                    self.settled.insert(p.id.clone());
                    let (id, on) = (p.id.clone(), !p.enabled);
                    self.switch(&id, on);
                }
                Row::Model(_, id) => self.toggle_model(&snap.models[ix], id),
            },
            "default" if p.enabled => self.default = Some(p.id.clone()),
            "expand" if p.enabled && !snap.models[ix].is_empty() => {
                self.expanded.insert(p.id.clone());
            }
            "collapse" => {
                self.expanded.remove(&p.id);
                // Back to the provider's own line.
                self.selected = all.iter().position(|r| *r == Row::Provider(ix)).unwrap_or(0);
            }
            "next" => self.providers_done(&snap),
            _ => {}
        }
    }

    /// Continue: save the default, then on to the project (unless there is
    /// one already).
    fn providers_done(&mut self, snap: &Snapshot) {
        let Some(default) = effective_default(&snap.providers, self.default.as_deref()) else {
            self.error = Some("Turn on at least one provider.".to_owned());
            return;
        };
        let models = snap.providers.iter().position(|p| p.id == default).map(|ix| &snap.models[ix]);
        let mut defaults = host::new_thread_defaults();
        defaults.model = models.and_then(|m| default_model(&default, m, &self.hidden));
        if let Err(err) = host::set_new_thread_defaults(&defaults) {
            host::log(&format!("[onboarding] saving the default provider: {err}"));
        }
        if host::projects().is_empty() {
            self.go(Step::Project);
        } else {
            self.finish();
        }
    }

    fn providers_step(&mut self) -> El {
        let snap = Snapshot::load();
        // What detection found, switched once the frame is out.
        if !self.settling && !to_settle(&snap.providers, &self.settled).is_empty() {
            self.settling = true;
            host::set_timer(0, &timer_token("settle"));
        }
        let all = rows(&snap, &self.expanded);
        self.selected = self.selected.min(all.len().saturating_sub(1));
        let default = effective_default(&snap.providers, self.default.as_deref());
        let mut cards: Vec<El> = Vec::new();
        for (ix, p) in snap.providers.iter().enumerate() {
            let at = |row: &Row| all.iter().position(|r| r == row);
            let open = p.enabled && self.expanded.contains(&p.id);
            let models = &snap.models[ix];
            let shown = models.iter().filter(|m| !self.hidden.contains(&m.id)).count();
            let line = (p.enabled && !models.is_empty()).then_some((shown, models.len(), open));
            let Some(row_ix) = at(&Row::Provider(ix)) else { continue };
            let mut card = div().flex_col().gap(2.).child(provider_row(
                p,
                self.selected == row_ix,
                default.as_deref() == Some(p.id.as_str()),
                row_ix,
                line,
            ));
            if open {
                card = card.children(models.iter().filter_map(|m| {
                    let row_ix = at(&Row::Model(ix, m.id.clone()))?;
                    let on = !self.hidden.contains(&m.id);
                    let locked = on && !can_hide(models, &self.hidden, &m.id);
                    Some(model_row(m, on, locked, self.selected == row_ix, row_ix))
                }));
            }
            cards.push(card);
        }
        let any_on = snap.providers.iter().any(|p| p.enabled);
        div()
            .flex_col()
            .gap(16.)
            .child(heading(
                "Welcome",
                "Pick the agents your threads run on, and which of their models to offer. You \
                 can change this later in Settings › Providers.",
            ))
            .child(div().flex_col().gap(8.).children(cards))
            .when_some(self.error.clone(), |d, e| d.child(text(e).text_xs().text_color("warning")))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(12.)
                    .child(hints(&[
                        ("toggle", "on/off"),
                        ("expand", "models"),
                        ("default", "default"),
                    ]))
                    .child(
                        primary_button("Continue")
                            .when(any_on, |b| b.on_click("key:next"))
                            .when(!any_on, |b| {
                                b.opacity(0.5).tooltip("Turn on at least one provider")
                            }),
                    ),
            )
    }

    fn project_step(&self) -> El {
        div()
            .flex_col()
            .gap(16.)
            .child(heading(
                "Choose a project",
                "Pick the folder you want to work in. Threads start there; you can add more \
                 projects any time.",
            ))
            .when_some(self.error.clone(), |d, e| d.child(text(e).text_xs().text_color("warning")))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(12.)
                    .child(ghost_button("Back").on_click("key:back").tooltip(key_label("back")))
                    .child(
                        div()
                            .flex_row()
                            .gap(8.)
                            .child(
                                button("Skip for now")
                                    .on_click("key:skip")
                                    .tooltip(key_label("skip")),
                            )
                            .child(
                                primary_button("Choose folder…")
                                    .on_click("key:folder")
                                    .tooltip(key_label("folder")),
                            ),
                    ),
            )
    }

    /// Claim the keys of the step on screen, and give the view the keyboard.
    fn claim_keys(&mut self, view: &ViewInfo) {
        let names: &[&str] = match self.step {
            Some(Step::Providers) => {
                &["up", "down", "toggle", "default", "expand", "collapse", "next"]
            }
            Some(Step::Project) => &["back", "folder", "skip", "next"],
            None => &[],
        };
        let keys: Vec<String> = names.iter().flat_map(|n| host::keys_for(n)).collect();
        host::set_view_keys(&keys);
        if self.focused != Some(view.id) {
            self.focused = Some(view.id);
            host::focus_view_itself(view.id);
        }
    }

    /// The name of the key `pressed` is bound to.
    fn key_name(pressed: &str) -> Option<&'static str> {
        KEYS.iter()
            .map(|(name, ..)| *name)
            .find(|name| host::keys_for(name).iter().any(|k| k == pressed))
    }
}

fn heading(title: &str, body: &str) -> El {
    div()
        .flex_col()
        .gap(6.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(12.)
                .child(icon("halicarnassus").size(44.))
                .child(text(title.to_owned()).text_xl().semibold()),
        )
        .child(text(body.to_owned()).text_sm().text_color("text-muted"))
}

/// One provider: its switch, name, what's known about it, whether it's the
/// default, and (when it's on and has models) its "Models · n of m" line:
/// `models` is (shown, all, open). `row` is its place in [`rows`].
fn provider_row(
    p: &ProviderInfo,
    selected: bool,
    is_default: bool,
    row: usize,
    models: Option<(usize, usize, bool)>,
) -> El {
    let (glyph, color, said) = status_line(p);
    let missing = p.installed == Some(false);
    let switch = div()
        .flex_none()
        .w(34.)
        .h(20.)
        .rounded(10.)
        .p(2.)
        .flex_row()
        .when(p.enabled, |d| d.bg("accent").justify_end())
        .when(!p.enabled, |d| d.bg("border-strong"))
        .child(div().w(16.).h(16.).rounded(8.).bg("surface-raised"))
        .on_click(format!("toggle:{row}"))
        .tooltip(key_label("toggle"));
    let default_badge = if is_default {
        text("Default").text_xs().text_color("accent").flex_none()
    } else if p.enabled {
        ghost_button("Make default")
            .text_xs()
            .flex_none()
            .on_click(format!("default:{row}"))
            .tooltip(key_label("default"))
    } else {
        div()
    };
    let models_line = models.map(|(shown, all, open)| {
        let (chevron, key) =
            if open { ("chevron-down", "collapse") } else { ("chevron-right", "expand") };
        div()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(1.)
            .rounded(6.)
            .hover(|s| s.bg("surface-raised"))
            .on_click(format!("{key}:{row}"))
            .tooltip(key_label(key))
            .child(text(format!("Models · {shown} of {all}")).text_xs().text_color("text-muted"))
            .child(icon(chevron).size(12.).text_color("text-faint"))
    });
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .px(14.)
        .py(10.)
        .rounded(10.)
        .border_1()
        .border_color(if selected { "accent" } else { "border" })
        .bg(if selected { "surface-hover" } else { "surface" })
        .on_click(format!("select:{row}"))
        .child(switch)
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(2.)
                .child(text(p.name.clone()).text_sm().medium())
                .child(text(blurb(&p.id)).text_xs().text_color("text-muted"))
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .child(icon(glyph).size(12.).text_color(color))
                        .child(text(said).text_xs().text_color("text-muted").truncate().min_w_0())
                        .when_some(install_url(&p.id).filter(|_| missing), |d, url| {
                            d.child(
                                text("Install…")
                                    .text_xs()
                                    .text_color("accent")
                                    .on_click(format!("url:{url}")),
                            )
                        })
                        .when_some(models_line, |d, line| d.child(line)),
                ),
        )
        .child(default_badge)
}

/// One model in an open checklist: ticked when the picker shows it; the last
/// one ticked can't be unticked.
fn model_row(m: &Entry, on: bool, locked: bool, selected: bool, row: usize) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .ml(60.)
        .px(10.)
        .py(5.)
        .rounded(8.)
        .border_1()
        .border_color(if selected { "accent" } else { "app-bg" })
        .when(selected, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("toggle:{row}"))
        .when(locked, |d| d.opacity(0.6).tooltip("One of its models has to stay"))
        .child(
            div()
                .size(16.)
                .flex_none()
                .rounded(4.)
                .border_1()
                .border_color(if on { "accent" } else { "border-strong" })
                .when(on, |d| d.bg("accent-soft"))
                .items_center()
                .justify_center()
                .child(icon("check").size(12.).text_color("accent").when(!on, |d| d.opacity(0.))),
        )
        .child(text(m.name.clone()).text_sm().flex_none())
        .child(
            text(m.description.clone())
                .text_xs()
                .text_color("text-faint")
                .flex_1()
                .min_w_0()
                .truncate(),
        )
}

/// "Space on/off · → models · D default": the keys of the step, as bound now.
fn hints(names: &[(&str, &str)]) -> El {
    let parts: Vec<String> = names
        .iter()
        .filter_map(|(name, what)| {
            host::keys_for(name).first().map(|k| format!("{} {what}", util::pretty_keys(k)))
        })
        .collect();
    text(parts.join(" · ")).text_xs().text_color("text-faint")
}

fn key_label(name: &str) -> String {
    host::keys_for(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default()
}

impl Plugin for Onboarding {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Welcome")
            .description("The welcome on a first run: providers and models, then a project")
            .panel(PANEL, "Welcome");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        interests::subscribe(&[
            // Which providers there are, what they say, and their models
            // (`providers`, `models`).
            Interest::all(Topic::Models),
            // Whether there's a project yet (`projects`).
            Interest::all(Topic::Threads),
            // Provider plugins loading after us, to ask them too.
            Interest::all(Topic::Plugins),
            // The keys (`keys_for`).
            Interest::all(Topic::Keybindings),
        ]);
        // Done is remembered here: skipping the folder leaves the app with
        // nothing to save, so it starts as a first run again.
        if host::first_run() && host::kv_get(STEP_KEY).is_none() && host::kv_get(DONE_KEY).is_none()
        {
            host::kv_set(STEP_KEY, Some(Step::Providers.key()));
        }
        self.step = host::kv_get(STEP_KEY).as_deref().and_then(Step::parse);
        self.hidden = load_hidden();
        if self.step.is_some() {
            Self::open();
            self.detect();
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface != PANEL {
            return div();
        }
        self.claim_keys(view);
        let body = match self.step {
            Some(Step::Providers) => self.providers_step(),
            Some(Step::Project) => self.project_step(),
            None => div(),
        };
        div()
            .size_full()
            .bg("app-bg")
            .flex_col()
            .items_center()
            .justify_center()
            .p(24.)
            .child(div().w_full().max_w(560.).min_h_0().scroll_y().child(body))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                if let Some(name) = Self::key_name(&key) {
                    self.act(name);
                }
            }
            UiEvent::Action(a) => {
                let (name, arg) = a.split_once(':').unwrap_or((a.as_str(), ""));
                let row: Option<usize> = arg.parse().ok();
                match name {
                    "key" => self.act(arg),
                    "select" => self.selected = row.unwrap_or(self.selected),
                    "toggle" | "default" | "expand" | "collapse" => {
                        self.selected = row.unwrap_or(self.selected);
                        self.act(name);
                    }
                    "url" => host::open_url(arg),
                    _ => {}
                }
            }
            UiEvent::Timer(t) if t.starts_with("settle") => self.settle(),
            UiEvent::FilesPicked((token, paths)) if token == FOLDER => {
                if let Some(path) = paths.into_iter().next() {
                    host::new_thread(Some(&path));
                    self.finish();
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if matches!(event, HostEvent::PluginsChanged) && self.step.is_some() {
            self.detect();
        }
    }
}

export_plugin!(Onboarding);

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, enabled: bool, installed: Option<bool>) -> ProviderInfo {
        ProviderInfo {
            id: id.into(),
            name: id.into(),
            available: enabled && installed == Some(true),
            note: String::new(),
            enabled,
            installed,
        }
    }

    fn entry(id: &str) -> Entry {
        Entry { id: id.into(), name: id.into(), description: String::new() }
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_default_is_the_chosen_one_while_its_on_else_claude_else_the_first_on() {
        let all = [
            provider(CLAUDE, true, Some(true)),
            provider("hal.codex", true, Some(true)),
            provider("hal.local", false, Some(false)),
        ];
        assert_eq!(effective_default(&all, None).as_deref(), Some(CLAUDE));
        assert_eq!(effective_default(&all, Some("hal.codex")).as_deref(), Some("hal.codex"));
        assert_eq!(effective_default(&all, Some("hal.local")).as_deref(), Some(CLAUDE), "off");
        let no_claude = [provider(CLAUDE, false, Some(false)), provider("hal.codex", true, None)];
        assert_eq!(effective_default(&no_claude, None).as_deref(), Some("hal.codex"));
        assert_eq!(effective_default(&[provider(CLAUDE, false, None)], None), None);
    }

    #[test]
    fn the_default_model_is_claudes_own_or_the_first_one_shown() {
        let codex = [entry("hal.codex:gpt-5.5"), entry("hal.codex:gpt-5")];
        assert_eq!(default_model(CLAUDE, &[entry("claude-opus-5-5")], &set(&[])), None);
        assert_eq!(
            default_model("hal.codex", &codex, &set(&[])).as_deref(),
            Some("hal.codex:gpt-5.5")
        );
        assert_eq!(
            default_model("hal.codex", &codex, &set(&["hal.codex:gpt-5.5"])).as_deref(),
            Some("hal.codex:gpt-5"),
            "a hidden model isn't the default"
        );
        assert_eq!(default_model("hal.local", &[], &set(&[])), None);
    }

    #[test]
    fn detection_switches_each_plugin_once_when_known_and_never_claude() {
        let all = [
            provider(CLAUDE, true, Some(false)),
            provider("hal.codex", false, Some(true)),
            provider("hal.local", true, Some(false)),
            provider("hal.other", false, None),
        ];
        let mut settled = BTreeSet::new();
        assert_eq!(
            to_settle(&all, &settled),
            vec![("hal.codex".to_owned(), true), ("hal.local".to_owned(), false)]
        );
        settled.insert("hal.codex".to_owned());
        assert_eq!(to_settle(&all, &settled), vec![("hal.local".to_owned(), false)]);
    }

    #[test]
    fn open_checklists_of_providers_that_are_on_add_their_models_as_rows() {
        let snap = Snapshot {
            providers: vec![provider(CLAUDE, true, Some(true)), provider("hal.codex", false, None)],
            models: vec![vec![entry("a"), entry("b")], vec![entry("hal.codex:x")]],
        };
        assert_eq!(rows(&snap, &set(&[])), vec![Row::Provider(0), Row::Provider(1)]);
        assert_eq!(
            rows(&snap, &set(&[CLAUDE, "hal.codex"])),
            vec![
                Row::Provider(0),
                Row::Model(0, "a".into()),
                Row::Model(0, "b".into()),
                Row::Provider(1),
            ],
            "Codex is off: its checklist stays shut"
        );
    }

    #[test]
    fn one_model_of_each_provider_stays_shown() {
        let models = [entry("a"), entry("b")];
        assert!(can_hide(&models, &set(&[]), "a"));
        assert!(!can_hide(&models, &set(&["b"]), "a"), "a is the last one shown");
        assert!(!can_hide(&[entry("a")], &set(&[]), "a"));
    }

    #[test]
    fn steps_round_trip_through_their_keys() {
        for step in [Step::Providers, Step::Project] {
            assert_eq!(Step::parse(step.key()), Some(step));
        }
        assert_eq!(Step::parse("done"), None);
    }
}
