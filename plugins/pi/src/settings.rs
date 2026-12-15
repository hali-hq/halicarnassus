//! Settings › Providers › Pi: the Use Pi switch, what was found, the back
//! ends with Sign in, and the searchable list of models the picker shows,
//! grouped by back end (the approved mockups, #686).

use std::collections::BTreeSet;

use hal_sdk::{ui, *};

use crate::{INSTALL, Pi, Status, probe::PiModel};

/// The model filter's input.
const FILTER: &str = "pi-models-filter";
/// Timer: Settings opened again; look again quietly (outside `render`).
pub const REOPENED: &str = "settings-reopened";

/// What the tab shows beyond what Pi said: the filter, the Ticked toggle,
/// which groups are open.
#[derive(Default)]
pub struct Ui {
    pub filter: String,
    pub only_ticked: bool,
    /// Back ends whose group is open (while not filtering).
    pub expanded: BTreeSet<String>,
    /// The first group was opened once.
    pub opened: bool,
    /// Lines the model probe wrote that weren't records.
    pub probe_errors: Vec<String>,
    /// The Settings view showing us last.
    pub view: Option<u64>,
}

fn note(body: impl Into<String>) -> El {
    text(body.into()).text_xs().text_color("text-muted")
}

/// One of a row of options, ticked when `on` (as Settings draws its own).
fn choice(on: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(10.)
        .py(8.)
        .rounded(ui::CONTROL_RADIUS)
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .when(on, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
}

fn card() -> El {
    div().bg("surface").border_1().border_color("border").rounded(ui::CARD_RADIUS)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// A quiet text button (Select all, Clear).
fn quiet(label: &str, act: String) -> El {
    div()
        .px(6.)
        .py(2.)
        .rounded(ui::BADGE_RADIUS)
        .text_xs()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .on_click(act)
        .child(text(label))
}

impl Pi {
    pub(crate) fn settings(&mut self, view: &ViewInfo) -> El {
        if self.ui.view != Some(view.id) {
            self.ui.view = Some(view.id);
            if self.enabled && self.status != Status::Looking {
                // Not from here: what it finds is published.
                host::set_timer(0, REOPENED);
            }
        }
        let hl = highlighted_setting(view);
        let hl = hl.as_deref();
        let found = self.enabled && self.status == Status::Ready;
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use Pi", hl == Some("enabled")))
            .child(note(
                "Run threads on Pi (`pi`): its models join the model picker, and a new thread \
                 runs on Pi when you pick one. While it's off, the app doesn't run Pi at all. \
                 Threads already on Pi keep working either way.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(!self.enabled, action("enabled", "off"))
                            .flex_1()
                            .child(text("Off").text_sm()),
                    )
                    .child(
                        choice(self.enabled, action("enabled", "on"))
                            .flex_1()
                            .child(text("On").text_sm()),
                    ),
            )
            .when_some(self.refused.clone(), |d, why| {
                d.child(text(why).text_xs().text_color("warning"))
            })
            .when(self.enabled, |d| d.child(div().h(6.)).child(self.status_row()))
            .when(self.enabled && matches!(self.status, Status::Missing(_)), |d| {
                d.child(install_callout())
            })
            .when(found, |d| d.child(div().h(6.)).child(self.backends(hl == Some("backends"))))
            .when(found, |d| d.child(div().h(6.)).child(self.models(hl == Some("models"))))
    }

    fn status_row(&self) -> El {
        let version = self.version.as_deref().unwrap_or("?");
        let (glyph, color, said) = match &self.status {
            Status::Off => return div(),
            Status::Looking => ("refresh", "text-muted", "Looking for Pi…".to_owned()),
            Status::Missing(why) | Status::Broken(why) => ("alert", "danger", why.clone()),
            Status::Ready if self.catalog.is_empty() => (
                "alert",
                "warning",
                format!("pi {version} installed — sign in to a back end to load models"),
            ),
            Status::Ready => {
                let backends: BTreeSet<&str> =
                    self.catalog.iter().map(|m| m.backend.as_str()).collect();
                (
                    "check",
                    "success",
                    format!(
                        "Ready: pi {version} · {} · {}",
                        plural(backends.len(), "back end", "back ends"),
                        plural(self.catalog.len(), "model", "models")
                    ),
                )
            }
        };
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(glyph).size(14.).text_color(color))
            .child(text(said).flex_1().min_w_0().text_sm())
            .when(self.status != Status::Looking, |d| {
                d.child(button("Look again").on_click("look-again"))
            })
    }

    fn backends(&self, highlighted: bool) -> El {
        let all = crate::probe::backends(&self.catalog, &self.ticked);
        let count = |b: &str| self.catalog.iter().filter(|m| m.backend == b).count();
        let ready = |b: &str| self.auth.get(b).copied().unwrap_or(false) || count(b) > 0;
        let mut rows: Vec<(bool, &String)> = all.iter().map(|b| (ready(b), b)).collect();
        // Signed in first, each part by name.
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let signed = rows.iter().filter(|(r, _)| *r).count();
        div()
            .flex_col()
            .gap(6.)
            .child(
                div()
                    .flex_row()
                    .items_baseline()
                    .justify_between()
                    .child(settings_heading("Back ends", highlighted))
                    .child(
                        text(format!("{signed} of {} signed in", rows.len()))
                            .text_xs()
                            .text_color("text-faint"),
                    ),
            )
            .child(card().max_h(184.).scroll_y().flex_col().children(
                rows.into_iter().enumerate().map(|(i, (on, name))| {
                    let n = count(name);
                    let state = if on {
                        format!("Signed in · {}", plural(n, "model", "models"))
                    } else {
                        "Not signed in".to_owned()
                    };
                    let sign_in = div()
                        .flex_none()
                        .px(8.)
                        .py(2.)
                        .rounded(6.)
                        .text_xs()
                        .medium()
                        .when(on, |d| {
                            d.text_color("text-muted")
                                .hover(|s| s.bg("surface-hover").text_color("text"))
                        })
                        .when(!on, |d| {
                            d.bg("surface-raised")
                                .border_1()
                                .border_color("border-strong")
                                .text_color("text")
                                .hover(|s| s.bg("surface-hover"))
                        })
                        .tooltip(format!("Run pi auth login {name} in a terminal"))
                        .on_click(action("sign-in", name))
                        .child(text("Sign in…"));
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .px(10.)
                        .py(5.)
                        .when(i > 0, |d| d.border_t(1.).border_color("border"))
                        .child(div().size(7.).flex_none().rounded_full().bg(if on {
                            "success"
                        } else {
                            "border-strong"
                        }))
                        .child(
                            text(name.clone())
                                .text_sm()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if on { "text" } else { "text-muted" }),
                        )
                        .child(text(state).text_xs().nowrap().flex_none().text_color(if on {
                            "text-muted"
                        } else {
                            "text-faint"
                        }))
                        .child(sign_in)
                }),
            ))
    }

    /// The models the filter and the Ticked toggle let through.
    fn visible(&self) -> Vec<&PiModel> {
        let query = self.ui.filter.trim().to_lowercase();
        self.catalog
            .iter()
            .filter(|m| !self.ui.only_ticked || self.ticked.contains(&m.value()))
            .filter(|m| {
                query.is_empty()
                    || m.name.to_lowercase().contains(&query)
                    || m.id.to_lowercase().contains(&query)
                    || m.backend.to_lowercase().contains(&query)
            })
            .collect()
    }

    fn filtering(&self) -> bool {
        !self.ui.filter.trim().is_empty() || self.ui.only_ticked
    }

    fn models(&self, highlighted: bool) -> El {
        let ticked = self.catalog.iter().filter(|m| self.ticked.contains(&m.value())).count();
        let visible = self.visible();
        let searching = !self.ui.filter.trim().is_empty();
        let summary = if searching {
            let shown = visible.iter().filter(|m| self.ticked.contains(&m.value())).count();
            format!("{} · {shown} ticked", plural(visible.len(), "match", "matches"))
        } else if self.catalog.is_empty() {
            "0 models".to_owned()
        } else {
            format!("{ticked} of {} shown", self.catalog.len())
        };
        let backends: Vec<&str> = {
            let mut b: Vec<&str> = self.catalog.iter().map(|m| m.backend.as_str()).collect();
            b.sort_unstable();
            b.dedup();
            b
        };
        let with_matches: Vec<&str> =
            backends.iter().copied().filter(|b| visible.iter().any(|m| m.backend == *b)).collect();
        let hidden: Vec<&str> =
            backends.iter().copied().filter(|b| !with_matches.contains(b)).collect();
        let body = if self.catalog.is_empty() {
            div()
                .flex_col()
                .items_center()
                .gap(4.)
                .p(16.)
                .rounded(ui::CARD_RADIUS)
                .border_1()
                .border_color("border-strong")
                .child(text("No models available yet").text_sm().text_color("text-muted"))
                .child(note("Sign in to a back end above, then click Look again."))
        } else if visible.is_empty() && searching {
            div()
                .flex_col()
                .items_start()
                .gap(6.)
                .child(
                    text(format!("No models match \"{}\".", self.ui.filter.trim()))
                        .text_sm()
                        .text_color("text-muted"),
                )
                .child(ghost_button("Clear filter").on_click("clear-filter"))
        } else if visible.is_empty() {
            div()
                .flex_col()
                .items_start()
                .gap(6.)
                .child(text("No models are ticked yet.").text_sm().text_color("text-muted"))
                .child(ghost_button("Show all").on_click("only-ticked"))
        } else {
            let shown = if self.filtering() { with_matches.clone() } else { backends.clone() };
            div()
                .flex_col()
                .gap(6.)
                .children(shown.into_iter().map(|b| self.group(b, &visible)))
                .when(self.filtering() && !hidden.is_empty(), |d| {
                    let n = plural(hidden.len(), "back end", "back ends");
                    let why = if searching { "no matches" } else { "no ticked models" };
                    d.child(note(format!("{n} with {why} hidden ({}).", hidden.join(", "))))
                })
        };
        div()
            .flex_col()
            .gap(6.)
            .child(
                div()
                    .flex_row()
                    .items_baseline()
                    .justify_between()
                    .child(settings_heading("Models in the picker", highlighted))
                    .child(text(summary).text_xs().text_color("text-faint")),
            )
            .when(!self.catalog.is_empty(), |d| {
                d.child(note(
                    "Tick models to include in the model picker and ⌥P. Threads already on an \
                     unticked model keep it.",
                ))
                .child(self.toolbar(ticked))
            })
            // With Ticked on, the empty state below says it already.
            .when(!self.catalog.is_empty() && ticked == 0 && !self.ui.only_ticked, |d| {
                d.child(note("No models ticked — Pi won't appear in the model picker."))
            })
            .child(body)
    }

    fn toolbar(&self, ticked: usize) -> El {
        let active = !self.ui.filter.is_empty();
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(6.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color(if active { "accent" } else { "border-strong" })
                    .text_sm()
                    .child(
                        icon("search")
                            .size(13.)
                            .text_color(if active { "accent" } else { "text-faint" })
                            .mb(4.),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            text_input(FILTER, "Filter by model or back end…")
                                .max_lines(1)
                                .intercept(&["escape"]),
                        ),
                    )
                    .when(active, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color("text-faint")
                                .hover(|s| s.text_color("text"))
                                .on_click("clear-filter")
                                .child(icon("x").size(12.)),
                        )
                    }),
            )
            .child(
                ui::chip(format!("Ticked ({ticked})"))
                    .selected(self.ui.only_ticked)
                    .on_click("only-ticked"),
            )
    }

    fn group(&self, backend: &str, visible: &[&PiModel]) -> El {
        let all: Vec<&PiModel> = self.catalog.iter().filter(|m| m.backend == backend).collect();
        let shown: Vec<&&PiModel> = visible.iter().filter(|m| m.backend == backend).collect();
        let is_ticked = |m: &PiModel| self.ticked.contains(&m.value());
        let ticked_shown = shown.iter().filter(|m| is_ticked(m)).count();
        let open = if self.filtering() { true } else { self.ui.expanded.contains(backend) };
        let (label, lit) = if self.ui.filter.trim().is_empty() {
            let t = all.iter().filter(|m| is_ticked(m)).count();
            (format!("{t} / {}", all.len()), t > 0)
        } else {
            (
                format!("{ticked_shown} / {}", plural(shown.len(), "match", "matches")),
                ticked_shown > 0,
            )
        };
        let badge = ui::badge(label);
        let badge = if lit { badge.bg("accent-soft").color("accent") } else { badge };
        let header = div()
            .flex_row()
            .items_center()
            .gap(7.)
            .px(10.)
            .py(6.)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_row()
                    .items_center()
                    .gap(7.)
                    .on_click(action("group", backend))
                    .child(
                        icon(if open { "chevron-down" } else { "chevron-right" })
                            .size(12.)
                            .text_color("text-faint"),
                    )
                    .child(
                        text(backend.to_owned()).text_sm().medium().text_color("text").truncate(),
                    )
                    .child(badge),
            )
            .child(
                div()
                    .flex_row()
                    .gap(2.)
                    .when(ticked_shown < shown.len(), |d| {
                        d.child(quiet("Select all", action("all", backend)))
                    })
                    .when(ticked_shown > 0, |d| d.child(quiet("Clear", action("clear", backend)))),
            );
        card().flex_col().child(header).when(open, |d| {
            d.child(div().flex_col().border_t(1.).border_color("border").p(4.).gap(1.).children(
                shown.iter().map(|m| {
                    let on = is_ticked(m);
                    div()
                        .flex_row()
                        .items_center()
                        .gap(10.)
                        .px(8.)
                        .py(5.)
                        .rounded(ui::MENU_ITEM_RADIUS)
                        .hover(|s| s.bg("surface-hover"))
                        .on_click(action("tick", m.value()))
                        .child(
                            div()
                                .size(16.)
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .rounded(ui::BADGE_RADIUS)
                                .border_1()
                                .border_color(if on { "accent" } else { "border-strong" })
                                .when(on, |d| {
                                    d.bg("accent-soft")
                                        .child(icon("check").size(12.).text_color("accent"))
                                }),
                        )
                        .child(text(m.name.clone()).text_sm().text_color("text").flex_none())
                        .child(
                            text(m.hint())
                                .text_xs()
                                .mono()
                                .text_color("text-faint")
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                }),
            ))
        })
    }

    /// Clicks, the filter and the reopened timer.
    pub(crate) fn settings_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::InputChanged(state) if state.id == FILTER => self.ui.filter = state.text,
            UiEvent::InputKey((state, key)) if state.id == FILTER && key == "escape" => {
                if self.ui.filter.is_empty() {
                    host::close_modal();
                } else {
                    self.ui.filter.clear();
                    host::set_input_text(FILTER, "");
                }
            }
            UiEvent::Action(a) => self.settings_action(&a),
            _ => {}
        }
    }

    fn settings_action(&mut self, a: &str) {
        let (name, arg) = a.split_once(':').unwrap_or((a, ""));
        match name {
            // A refusal (the last provider on) shows in Settings.
            "enabled" => drop(self.set_enabled(arg == "on")),
            "look-again" => self.look(),
            "sign-in" => Self::sign_in(arg),
            "tick" => {
                let mut ticked = self.ticked.clone();
                if !ticked.remove(arg) {
                    ticked.insert(arg.to_owned());
                }
                self.set_ticked(ticked);
            }
            "group" => {
                if !self.ui.expanded.remove(arg) {
                    self.ui.expanded.insert(arg.to_owned());
                }
            }
            "all" | "clear" => {
                let values: Vec<String> = self
                    .visible()
                    .into_iter()
                    .filter(|m| m.backend == arg)
                    .map(PiModel::value)
                    .collect();
                let mut ticked = self.ticked.clone();
                for v in values {
                    if name == "all" {
                        ticked.insert(v);
                    } else {
                        ticked.remove(&v);
                    }
                }
                self.set_ticked(ticked);
            }
            "only-ticked" => self.ui.only_ticked = !self.ui.only_ticked,
            "copy-install" => host::copy_to_clipboard(INSTALL),
            "clear-filter" => {
                self.ui.filter.clear();
                host::set_input_text(FILTER, "");
            }
            _ => {}
        }
    }

    /// Open the first back end's group the first time there are models.
    pub(crate) fn open_first_group(&mut self) {
        if self.ui.opened {
            return;
        }
        let first = self.catalog.iter().map(|m| m.backend.clone()).min();
        if let Some(first) = first {
            self.ui.expanded.insert(first);
            self.ui.opened = true;
        }
    }
}

/// How to install `pi`, when it isn't there.
fn install_callout() -> El {
    card()
        .p(12.)
        .flex_col()
        .gap(8.)
        .child(text("Install Pi with npm, then click Look again:").text_sm().text_color("text"))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .pl(10.)
                .pr(4.)
                .py(4.)
                .rounded(ui::CONTROL_RADIUS)
                .bg("code-bg")
                .child(text(INSTALL).text_xs().mono().text_color("text").flex_1().min_w(0.))
                .child(ghost_button("Copy").on_click("copy-install")),
        )
        .child(note("The app looks for pi on your login shell's PATH."))
}
