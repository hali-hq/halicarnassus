//! Part 3 of Settings → Remote: computers this Mac connects to (such as a
//! headless Linux server or another Mac).
//!
//! Uses the host's `remote-computers()` and `remote-computers-act(..)` calls
//! (redrawing on the `settings` topic):
//! - Lists paired computers with their state (status dot and words), project
//!   and thread counts, last connected time, and any note.
//! - "Add a computer" accepts a one-time pairing link (`hal remote pair` on a
//!   server, or Settings → Remote on another computer), immediately clears the
//!   input so the link is never shown or logged after submission, and shows
//!   the six digits to compare with Match / Doesn't match once the other
//!   computer answers.
//! - Rename, Forget (with inline confirmation), Retry, and Pair again when a
//!   computer no longer recognises this one.

use hal_sdk::host::{
    RemoteComputer, RemoteComputerAction, RemoteComputerDigits, RemoteComputerName,
    RemoteComputerState,
};
use hal_sdk::*;

/// Text input for pasting a one-time pairing link.
pub(crate) const LINK_INPUT: &str = "computer-link";
/// Text input for renaming a paired computer.
pub(crate) const RENAME_INPUT: &str = "computer-rename";
const INITIALS_INPUT: &str = "computer-initials";
/// Node id for Part 3's heading, used with `scroll_to_node`.
pub(crate) const SECTION_ID: &str = "section-computers";
/// Node id for the "Add a computer" / "Pair again" link card.
const ADD_CARD_ID: &str = "computer-add-card";

/// Whether computer `id` is connected now: its Settings draw only then
/// (offline, its last catalog still offers them).
fn connected(id: &str) -> bool {
    (host::remote_servers().iter())
        .any(|s| s.id == id && s.state == host::RemoteServerState::Connected)
}

/// Computer `id`'s Settings, a window on this one, if it offers them (an
/// older one doesn't): the reference to open.
pub(crate) fn settings_pane(id: &str) -> Option<String> {
    let place = format!("{}{id}", hal_sdk::remote::PREFIX);
    let panels = host::computer_panels(&place, "").ok()?;
    panels.into_iter().find(|p| p.plugin == "hal.settings").map(|p| p.panel)
}

/// A computer card's question before forgetting it.
fn render_forget_confirm(computer: &RemoteComputer, name: &str) -> El {
    let prompt = format!(
        "Forget “{name}”? This disconnects it and deletes its key from this device. \
         To remove this device from {name}, forget it there too."
    );
    div()
        .flex_col()
        .gap(8.)
        .pt(6.)
        .border_t(1.)
        .border_color("border")
        .child(text(prompt).text_xs().text_color("text-muted"))
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(8.)
                .child(
                    danger_button("Forget")
                        .on_click(action("c-forget-confirm", &computer.id))
                        .tooltip("Enter"),
                )
                .child(ghost_button("Cancel").on_click("c-forget-cancel").tooltip("Esc")),
        )
}

/// Why the "Add a computer" link form is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Adding {
    /// Adding a new computer.
    New,
    /// Re-pairing an already listed computer (its id; name is looked up live).
    Repair(String),
}

/// Inline rename state for one paired computer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Renaming {
    id: String,
    original: String,
    initials: String,
}

/// Deferred focus/text-fill scheduled on the next render so newly mounted
/// host text inputs exist before we focus or populate them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingFocus {
    Link { delay_ms: u32 },
    Rename { id: String, name: String },
}

/// What a one-shot focus timer should do when it fires.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TimerKind {
    FocusLink,
    FocusRename { id: String, name: String },
}

/// View-local state for Part 3 ("Computers this Mac connects to"); paired
/// computer state itself lives in the host (`host::remote_computers()`).
#[derive(Default)]
pub(crate) struct Computers {
    /// Whether the "Add a computer" link form is open.
    adding: Option<Adding>,
    /// Live text in [`LINK_INPUT`]; cleared immediately on submit and cancel,
    /// and never logged, displayed, or persisted.
    link_draft: String,
    /// Whether the user (or input command) already edited [`LINK_INPUT`] since
    /// opening the form, so a pending focus timer doesn't overwrite their paste.
    link_touched: bool,
    /// Inline rename form for one paired computer.
    renaming: Option<Renaming>,
    /// Live text in [`RENAME_INPUT`].
    rename_draft: String,
    initials_draft: String,
    /// Whether the user already edited [`RENAME_INPUT`] since opening it.
    rename_touched: bool,
    /// Computer id currently awaiting confirmation to forget.
    confirm_forget: Option<String>,
    /// `(computer_id, digits)` for every pairing prompt drawn on the last
    /// render: Match/Doesn't match only confirm digits the user actually saw.
    shown_digits: Vec<(String, String)>,
    /// Computer ids of every pairing card drawn on the last render, so Escape
    /// only cancels a pairing the user actually saw.
    shown_pairings: Vec<String>,
    /// Focus request to arm once the target input renders.
    pending_focus: Option<PendingFocus>,
    /// Active one-shot focus timer token and action.
    focus_timer: Option<(String, TimerKind)>,
    /// Error returned by the last action, if any.
    error: Option<String>,
    /// Informational warning (e.g. a "Pair again" link belonged to another computer).
    notice: Option<String>,
}

/// Status dot theme token and human-readable status label for a paired computer.
fn status_display(computer: &RemoteComputer) -> (&'static str, &'static str) {
    match computer.state {
        RemoteComputerState::Connected => ("success", "Connected"),
        RemoteComputerState::Connecting => ("info", "Connecting…"),
        RemoteComputerState::Pairing => ("info", "Pairing…"),
        RemoteComputerState::Offline if computer.unknown => ("warning", "Not recognised"),
        RemoteComputerState::Offline if computer.retrying => ("text-faint", "Offline · retrying"),
        RemoteComputerState::Offline => {
            let dot = if computer.note.is_some() { "warning" } else { "text-faint" };
            (dot, "Offline")
        }
        RemoteComputerState::Unpaired => ("danger", "Needs pairing"),
    }
}

/// Color token for a paired computer's `note` line.
fn note_color(computer: &RemoteComputer) -> &'static str {
    if computer.unknown
        || matches!(computer.state, RemoteComputerState::Unpaired | RemoteComputerState::Connected)
        || (computer.state == RemoteComputerState::Offline && !computer.retrying)
    {
        "warning"
    } else {
        "text-muted"
    }
}

/// Whether the paired computer should offer "Pair again".
pub(crate) fn needs_repair(computer: &RemoteComputer) -> bool {
    computer.unknown || computer.state == RemoteComputerState::Unpaired
}

/// Human-readable project and thread counts.
fn counts_text(projects: u32, threads: u32) -> String {
    let p_word = if projects == 1 { "project" } else { "projects" };
    let t_word = if threads == 1 { "thread" } else { "threads" };
    format!("{projects} {p_word} · {threads} {t_word}")
}

/// Metadata summary line: counts (when known), last connected (when not
/// currently connected), and when paired.
fn meta_line(computer: &RemoteComputer, now: u64) -> String {
    let mut parts = Vec::with_capacity(3);
    if computer.state == RemoteComputerState::Connected
        || computer.last_connected.is_some()
        || computer.projects > 0
        || computer.threads > 0
    {
        parts.push(counts_text(computer.projects, computer.threads));
    }
    if computer.state != RemoteComputerState::Connected {
        match computer.last_connected {
            Some(at) => parts.push(format!("last connected {}", util::ago(at, now))),
            None => parts.push("not connected since launch".to_owned()),
        }
    }
    if let Some(at) = computer.paired_at {
        parts.push(format!("paired {}", util::ago(at, now)));
    }
    parts.join(" · ")
}

/// Warning text when the user opened "Pair again" for one computer but pasted
/// another computer's pairing link.
fn repair_mismatch_notice(mode: Option<&Adding>, added_id: &str) -> Option<String> {
    match mode {
        Some(Adding::Repair(expected)) if expected != added_id => {
            Some("That link is for another computer; it was added as a new one.".into())
        }
        _ => None,
    }
}

/// Small solid status dot.
fn status_dot(color: &str) -> El {
    div().flex_none().size(8.).rounded_full().bg(color)
}

/// Styled single-line input wrapper matching Settings' own fields.
fn field(input: El) -> El {
    div()
        .px(10.)
        .py(8.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("app-bg")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(input)
}

/// Destructive confirm button styled like Settings → Projects' archive confirm.
fn danger_button(label: &str) -> El {
    div()
        .px(10.)
        .py(4.)
        .rounded(ui::CONTROL_RADIUS)
        .text_sm()
        .medium()
        .text_color("danger")
        .border_1()
        .border_color("danger")
        .hover(|s| s.bg("danger-soft"))
        .child(text(label))
}

/// Stable DOM id for a paired computer card (used with `scroll_to_node`).
pub(crate) fn card_id(id: &str) -> String {
    format!("computer-{id}")
}

pub(crate) fn split_computers(
    all: Vec<RemoteComputer>,
) -> (Vec<RemoteComputer>, Vec<RemoteComputer>) {
    let mut pairings = Vec::new();
    let mut paired = Vec::new();
    for c in all {
        if c.pairing {
            pairings.push(c);
        } else {
            paired.push(c);
        }
    }
    (pairings, paired)
}

pub(crate) fn paired_computers() -> Vec<RemoteComputer> {
    host::remote_computers().into_iter().filter(|c| !c.pairing).collect()
}

impl Computers {
    /// Whether `self` owns the input id `id`.
    pub(crate) fn owns_input(id: &str) -> bool {
        matches!(id, LINK_INPUT | RENAME_INPUT | INITIALS_INPUT)
    }

    /// Whether `token` is this section's active focus timer.
    pub(crate) fn is_focus_timer(&self, token: &str) -> bool {
        self.focus_timer.as_ref().is_some_and(|(t, _)| t == token)
    }

    pub(crate) fn is_confirming_forget(&self) -> bool {
        self.confirm_forget.is_some()
    }

    pub(crate) fn is_adding(&self) -> bool {
        self.adding.is_some()
    }

    pub(crate) fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub(crate) fn first_shown_pairing(&self) -> Option<String> {
        self.shown_pairings.first().cloned()
    }

    #[cfg(test)]
    pub(crate) fn set_escape_flags_for_test(
        &mut self,
        confirm_forget: Option<&str>,
        adding: bool,
        renaming: bool,
        pairing: Option<&str>,
    ) {
        self.confirm_forget = confirm_forget.map(str::to_owned);
        self.adding = adding.then_some(Adding::New);
        self.renaming = renaming.then(|| Renaming {
            id: "c1".into(),
            original: "box".into(),
            initials: String::new(),
        });
        self.shown_pairings = pairing.into_iter().map(str::to_owned).collect();
    }

    /// Prune stale view-local pointers, arm any one-shot focus timer, and
    /// record drawn pairings/digits for the current render.
    pub(crate) fn reconcile_state(
        &mut self,
        pairings: &[RemoteComputer],
        paired: &[RemoteComputer],
    ) {
        if let Some(id) = &self.confirm_forget
            && !paired.iter().any(|c| c.id == *id)
        {
            self.confirm_forget = None;
        }
        if let Some(renaming) = &self.renaming
            && !paired.iter().any(|c| c.id == renaming.id)
        {
            self.renaming = None;
            self.rename_draft.clear();
            self.initials_draft.clear();
            self.rename_touched = false;
            self.error = None;
        }
        if let Some(Adding::Repair(id)) = &self.adding
            && !paired.iter().any(|c| c.id == *id)
        {
            self.adding = Some(Adding::New);
        }

        if let Some(pending) = self.pending_focus.take() {
            match pending {
                PendingFocus::Link { delay_ms } if self.adding.is_some() => {
                    let token = timer_token("focus-link");
                    host::set_timer(delay_ms, &token);
                    self.focus_timer = Some((token, TimerKind::FocusLink));
                }
                PendingFocus::Rename { id, name } if self.renaming.is_some() => {
                    let token = timer_token("focus-rename");
                    host::set_timer(30, &token);
                    self.focus_timer = Some((token, TimerKind::FocusRename { id, name }));
                }
                _ => {}
            }
        }

        // Record the exact pairings and digits drawn on this frame so Match /
        // Doesn't match and Esc only act on what the user actually saw.
        self.shown_pairings.clear();
        self.shown_digits.clear();
        for p in pairings {
            self.shown_pairings.push(p.id.clone());
            if p.state == RemoteComputerState::Pairing
                && !p.confirmed
                && let Some(digits) = &p.digits
            {
                self.shown_digits.push((p.id.clone(), digits.clone()));
            }
        }
    }

    /// Render Part 3: Computers this Mac connects to.
    pub(crate) fn render_section(
        &self,
        pairings: &[RemoteComputer],
        paired: &[RemoteComputer],
        picked_computer: Option<&str>,
        highlighted: Option<&str>,
        with_settings: &[String],
        now: u64,
    ) -> El {
        let intro = text(
            "Connect to Halicarnassus on another computer over Tailscale or your local network.",
        )
        .text_sm()
        .text_color("text-muted");

        let is_empty = paired.is_empty() && pairings.is_empty() && self.adding.is_none();
        let top_add_button = (!is_empty && self.adding.is_none()).then(|| {
            div().flex_row().child(button("Add a computer").on_click("c-add").tooltip("A"))
        });

        let names =
            hal_sdk::remote::disambiguated(paired.iter().map(|c| (c.id.as_str(), c.name.as_str())));
        let add_card = self.adding.as_ref().map(|mode| self.render_add_card(mode, paired, &names));

        let pairing_cards = (!pairings.is_empty())
            .then(|| div().flex_col().gap(8.).children(pairings.iter().map(render_pairing_card)));

        let list = if is_empty {
            Some(render_empty_state(highlighted == Some("add-computer")))
        } else if paired.is_empty() {
            None
        } else {
            Some(div().flex_col().gap(8.).children(paired.iter().zip(&names).map(|(c, name)| {
                let settings = with_settings.contains(&c.id);
                self.render_computer_card(
                    c,
                    name,
                    picked_computer == Some(c.id.as_str()),
                    settings,
                    now,
                )
            })))
        };

        let standalone_error = (self.adding.is_none() && self.renaming.is_none())
            .then(|| self.error.clone())
            .flatten();

        div()
            .id(SECTION_ID)
            .flex_col()
            .gap(10.)
            .child(settings_heading(
                "Computers this device connects to",
                highlighted == Some("computers") || highlighted == Some("add-computer"),
            ))
            .child(intro)
            .when_some(top_add_button, El::child)
            .when_some(add_card, El::child)
            .when_some(pairing_cards, El::child)
            .when_some(self.notice.clone(), |d, msg| {
                d.child(text(msg).text_sm().text_color("warning"))
            })
            .when_some(standalone_error, |d, err| d.child(text(err).text_sm().text_color("danger")))
            .when_some(list, El::child)
    }

    fn render_add_card(&self, mode: &Adding, paired: &[RemoteComputer], names: &[String]) -> El {
        let heading = match mode {
            Adding::New => "Add a computer".to_owned(),
            Adding::Repair(id) => match paired.iter().zip(names).find(|(c, _)| c.id == *id) {
                Some((_, name)) => format!("Pair “{name}” again"),
                None => "Add a computer".to_owned(),
            },
        };
        div()
            .id(ADD_CARD_ID)
            .flex_col()
            .gap(8.)
            .p(12.)
            .rounded(ui::CARD_RADIUS)
            .bg("surface")
            .border_1()
            .border_color("accent")
            .child(text(heading).text_sm().semibold())
            .child(
                text(
                    "Paste the one-time pairing link from the other computer: run hal remote \
                     pair on a server, or copy it from Settings → Remote on another computer.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(field(
                text_input(LINK_INPUT, "HAL-PAIR-3 …").max_lines(1).intercept(&["escape"]),
            ))
            .when_some(self.error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(8.)
                    .child(primary_button("Pair").on_click("c-add-submit").tooltip("Enter"))
                    .child(ghost_button("Cancel").on_click("c-add-cancel").tooltip("Esc")),
            )
    }

    fn render_computer_card(
        &self,
        computer: &RemoteComputer,
        name: &str,
        picked: bool,
        settings: bool,
        now: u64,
    ) -> El {
        let (dot_color, status_label) = status_display(computer);
        let border_color: Color = if picked {
            "accent".into()
        } else if needs_repair(computer) {
            faded("warning", 0.55)
        } else {
            "border".into()
        };

        let header = div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(8.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .flex_1()
                    .min_w(140.)
                    .child(status_dot(dot_color))
                    .child(div().min_w_0().tooltip(name).child(text(name).text_sm().semibold())),
            )
            .child(
                text(status_label)
                    .text_xs()
                    .medium()
                    .text_color(if dot_color == "text-faint" { "text-muted" } else { dot_color })
                    .flex_none()
                    .nowrap(),
            );

        let meta = text(meta_line(computer, now)).text_xs().text_color("text-muted");

        let note = computer
            .note
            .as_deref()
            .filter(|n| !n.is_empty())
            .map(|n| text(n.to_owned()).text_xs().text_color(note_color(computer)));

        let footer = self.render_computer_footer(computer, name, settings);

        div()
            .id(card_id(&computer.id))
            .flex_col()
            .gap(6.)
            .p(12.)
            .rounded(ui::CARD_RADIUS)
            .bg(if picked { "selection" } else { "surface" })
            .border_1()
            .border_color(border_color)
            .child(header)
            .child(meta)
            .when_some(note, El::child)
            .child(footer)
    }

    /// A computer card's rename form: its name and initials.
    fn render_rename_form(&self) -> El {
        let label = |name| text(name).text_xs().text_color("text-muted");
        let automatic =
            hal_sdk::remote::name_initials(&self.rename_draft).unwrap_or_else(|| "?".to_owned());
        div()
            .flex_col()
            .gap(6.)
            .pt(4.)
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(8.)
                    .child(
                        div().flex_1().min_w(140.).flex_col().gap(4.).child(label("Name")).child(
                            field(text_input(RENAME_INPUT, "").max_lines(1).intercept(&["escape"])),
                        ),
                    )
                    .child(
                        div().flex_none().w(68.).flex_col().gap(4.).child(label("Initials")).child(
                            field(
                                text_input(INITIALS_INPUT, automatic)
                                    .max_lines(1)
                                    .intercept(&["escape"]),
                            ),
                        ),
                    ),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(8.)
                    .child(primary_button("Save").on_click("c-rename-save").tooltip("Enter"))
                    .child(ghost_button("Cancel").on_click("c-rename-cancel").tooltip("Esc")),
            )
    }

    /// `settings`: it offers its Settings here ([`settings_pane`]).
    fn render_computer_footer(&self, computer: &RemoteComputer, name: &str, settings: bool) -> El {
        let is_renaming = self.renaming.as_ref().is_some_and(|r| r.id == computer.id);
        let is_confirming_forget = self.confirm_forget.as_deref() == Some(computer.id.as_str());

        if is_renaming {
            return self.render_rename_form();
        }
        if is_confirming_forget {
            return render_forget_confirm(computer, name);
        }

        let show_repair = needs_repair(computer);
        let show_retry = computer.state == RemoteComputerState::Offline;
        div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(6.)
            .when(show_repair, |d| {
                d.child(
                    primary_button("Pair again")
                        .on_click(action("c-pair-again", &computer.id))
                        .tooltip("G"),
                )
            })
            .when(show_retry, |d| {
                d.child(button("Retry").on_click(action("c-retry", &computer.id)).tooltip("R"))
            })
            .when(settings, |d| {
                d.child(
                    button("Settings")
                        .on_click(action("c-settings", &computer.id))
                        .tooltip(format!("Change {name}'s settings")),
                )
            })
            .child(button("Rename").on_click(action("c-rename", &computer.id)).tooltip("E"))
            .child(
                ghost_button("Forget")
                    .on_click(action("c-forget", &computer.id))
                    .tooltip(hal_sdk::util::pretty_keys("backspace")),
            )
    }

    pub(crate) fn handle_action(&mut self, action_str: &str, view_id: Option<u64>) {
        let (name, arg) = action_str.split_once(':').unwrap_or((action_str, ""));
        match name {
            "c-add" => self.open_add(Adding::New, 30),
            "c-add-submit" => self.submit_link(None, view_id),
            "c-add-cancel" => self.cancel_add(view_id),
            "c-pair-again" => {
                let target =
                    if arg.is_empty() { Adding::New } else { Adding::Repair(arg.to_owned()) };
                self.open_add(target, 30);
            }
            "c-match" => self.confirm_digits(arg, true),
            "c-mismatch" => self.confirm_digits(arg, false),
            "c-cancel" => self.act(&RemoteComputerAction::Cancel(arg.to_owned())),
            "c-retry" => self.act(&RemoteComputerAction::Retry(arg.to_owned())),
            "c-rename" => {
                if let Some(computer) =
                    host::remote_computers().into_iter().find(|c| !c.pairing && c.id == arg)
                {
                    self.start_rename(&computer);
                }
            }
            "c-rename-save" => self.submit_rename(None, view_id),
            "c-rename-cancel" => self.cancel_rename(view_id),
            "c-forget" => self.ask_forget(arg.to_owned()),
            "c-forget-confirm" => self.confirm_forget_now(arg.to_owned()),
            "c-forget-cancel" => self.cancel_forget(),
            "c-settings" => match settings_pane(arg).filter(|_| connected(arg)) {
                // In the window this Mac's Settings were in, in their place.
                Some(reference) => host::open(&reference, Placement::Auto),
                // Offline, or it stopped offering them since the button
                // was drawn: why, with Settings closed so the toast shows.
                None => {
                    host::close_modal();
                    let spec = NotificationSpec {
                        key: format!("remote-settings:{arg}"),
                        kind: "info".into(),
                        title: "Its Settings can't open here".into(),
                        body: Some(
                            "That computer doesn't offer them now: it's offline or runs an older \
                             Halicarnassus."
                                .into(),
                        ),
                        ..Default::default()
                    };
                    if let Err(err) = host::notify(&spec) {
                        host::log(&format!("couldn't say why Settings didn't open: {err}"));
                    }
                }
            },
            _ => {}
        }
    }

    pub(crate) fn handle_input(&mut self, event: UiEvent, view_id: Option<u64>) {
        match event {
            UiEvent::InputChanged(state) if state.id == LINK_INPUT => {
                self.on_link_changed(state.text);
            }
            UiEvent::InputSubmit(state) if state.id == LINK_INPUT => {
                self.submit_link(Some(&state.text), view_id);
            }
            UiEvent::InputKey((state, key)) if state.id == LINK_INPUT && key == "escape" => {
                self.cancel_add(view_id);
            }
            UiEvent::InputChanged(state) if state.id == RENAME_INPUT => {
                self.on_rename_changed(state.text);
            }
            UiEvent::InputChanged(state) if state.id == INITIALS_INPUT => {
                if self.initials_draft != state.text {
                    self.initials_draft = state.text;
                    self.error = None;
                }
            }
            UiEvent::InputSubmit(state)
                if matches!(state.id.as_str(), RENAME_INPUT | INITIALS_INPUT) =>
            {
                self.submit_rename(Some((&state.id, &state.text)), view_id);
            }
            UiEvent::InputKey((state, key))
                if matches!(state.id.as_str(), RENAME_INPUT | INITIALS_INPUT)
                    && key == "escape" =>
            {
                self.cancel_rename(view_id);
            }
            _ => {}
        }
    }

    pub(crate) fn handle_timer(&mut self, token: &str) {
        let Some((active, kind)) = self.focus_timer.as_ref() else { return };
        if active != token {
            return;
        }
        let kind = kind.clone();
        self.focus_timer = None;
        match kind {
            TimerKind::FocusLink if self.adding.is_some() => {
                if !self.link_touched {
                    host::set_input_text(LINK_INPUT, "");
                }
                host::scroll_to_node(ADD_CARD_ID);
                host::focus_input(LINK_INPUT);
            }
            TimerKind::FocusRename { id, name } if self.renaming.is_some() => {
                if !self.rename_touched {
                    host::set_input_text(RENAME_INPUT, &name);
                }
                host::set_input_text(INITIALS_INPUT, &self.initials_draft);
                host::scroll_to_node(&card_id(&id));
                host::select_input(RENAME_INPUT);
            }
            _ => {}
        }
    }

    /// Ignore `set_input_text` echoes that match `link_draft` so clearing the
    /// field on a failed submit never wipes `self.error`.
    fn on_link_changed(&mut self, text: String) {
        if text != self.link_draft {
            self.link_draft = text;
            self.link_touched = true;
            self.error = None;
            self.notice = None;
        }
    }

    /// Ignore `set_input_text` echoes that match `rename_draft`.
    fn on_rename_changed(&mut self, text: String) {
        if text != self.rename_draft {
            self.rename_draft = text;
            self.rename_touched = true;
            self.error = None;
        }
    }

    pub(crate) fn confirm_first_digits(&mut self, matches: bool) {
        if let Some((id, _)) = self.shown_digits.first().cloned() {
            self.confirm_digits(&id, matches);
        }
    }

    pub(crate) fn confirm_pending_forget(&mut self) {
        if let Some(id) = self.confirm_forget.clone() {
            self.confirm_forget_now(id);
        }
    }

    pub(crate) fn cancel_forget(&mut self) {
        self.confirm_forget = None;
        self.error = None;
    }

    pub(crate) fn cancel_pairing(&mut self, id: String) {
        self.act(&RemoteComputerAction::Cancel(id));
    }

    pub(crate) fn retry(&mut self, id: String) {
        self.act(&RemoteComputerAction::Retry(id));
    }

    fn digits_for_shown(&self, computer: &str) -> Option<String> {
        self.shown_digits.iter().find(|(id, _)| id == computer).map(|(_, d)| d.clone())
    }

    pub(crate) fn open_add(&mut self, target: Adding, delay_ms: u32) {
        self.renaming = None;
        self.rename_draft.clear();
        self.initials_draft.clear();
        self.rename_touched = false;
        self.confirm_forget = None;
        self.adding = Some(target);
        self.link_draft.clear();
        self.link_touched = false;
        self.error = None;
        self.notice = None;
        // Clear any unsubmitted link left in the host's input right away so it
        // never flashes when the card opens again.
        host::set_input_text(LINK_INPUT, "");
        self.pending_focus = Some(PendingFocus::Link { delay_ms });
    }

    fn submit_link(&mut self, submitted: Option<&str>, view_id: Option<u64>) {
        // Take and clear the link immediately so it is never shown again or
        // left in the input buffer, whether pairing succeeds or fails.
        let link = submitted.unwrap_or(self.link_draft.as_str()).trim().to_owned();
        self.link_draft.clear();
        self.link_touched = false;
        host::set_input_text(LINK_INPUT, "");
        if link.is_empty() {
            self.error = Some("Paste a pairing link first.".into());
            host::scroll_to_node(ADD_CARD_ID);
            host::focus_input(LINK_INPUT);
            return;
        }
        match host::remote_computers_act(&RemoteComputerAction::Add(link)) {
            Ok(added_id) => {
                self.notice = repair_mismatch_notice(self.adding.as_ref(), &added_id);
                self.adding = None;
                self.error = None;
                focus_view(view_id);
            }
            Err(err) => {
                self.error = Some(err);
                host::scroll_to_node(ADD_CARD_ID);
                host::focus_input(LINK_INPUT);
            }
        }
    }

    pub(crate) fn cancel_add(&mut self, view_id: Option<u64>) {
        self.adding = None;
        self.link_draft.clear();
        self.link_touched = false;
        self.error = None;
        self.notice = None;
        host::set_input_text(LINK_INPUT, "");
        focus_view(view_id);
    }

    pub(crate) fn start_rename(&mut self, computer: &RemoteComputer) {
        if self.adding.is_some() {
            self.adding = None;
            self.link_draft.clear();
            self.link_touched = false;
            host::set_input_text(LINK_INPUT, "");
        }
        self.confirm_forget = None;
        self.error = None;
        self.notice = None;
        self.rename_draft.clone_from(&computer.name);
        self.initials_draft = computer.initials.clone().unwrap_or_default();
        self.rename_touched = false;
        self.pending_focus =
            Some(PendingFocus::Rename { id: computer.id.clone(), name: computer.name.clone() });
        self.renaming = Some(Renaming {
            id: computer.id.clone(),
            original: computer.name.clone(),
            initials: self.initials_draft.clone(),
        });
    }

    fn submit_rename(&mut self, submitted: Option<(&str, &str)>, view_id: Option<u64>) {
        let Some(renaming) = self.renaming.as_ref() else { return };
        let value =
            |id, draft| submitted.filter(|(field, _)| *field == id).map_or(draft, |(_, text)| text);
        let name = value(RENAME_INPUT, &self.rename_draft).trim().to_owned();
        let initials = value(INITIALS_INPUT, &self.initials_draft).trim().to_owned();
        if name.is_empty() {
            self.error = Some("A computer needs a name.".into());
            host::scroll_to_node(&card_id(&renaming.id));
            return;
        }
        if name == renaming.original && initials == renaming.initials {
            self.cancel_rename(view_id);
            return;
        }
        let id = renaming.id.clone();
        match host::remote_computers_act(&RemoteComputerAction::Rename(RemoteComputerName {
            computer: id.clone(),
            name,
            initials: Some(initials),
        })) {
            Ok(_) => {
                self.renaming = None;
                self.rename_draft.clear();
                self.initials_draft.clear();
                self.rename_touched = false;
                self.error = None;
                focus_view(view_id);
            }
            Err(err) => {
                self.error = Some(err);
                host::scroll_to_node(&card_id(&id));
            }
        }
    }

    pub(crate) fn cancel_rename(&mut self, view_id: Option<u64>) {
        if self.renaming.take().is_some() {
            self.rename_draft.clear();
            self.initials_draft.clear();
            self.rename_touched = false;
            self.error = None;
            focus_view(view_id);
        }
    }

    pub(crate) fn ask_forget(&mut self, id: String) {
        if self.adding.is_some() {
            self.adding = None;
            self.link_draft.clear();
            self.link_touched = false;
            host::set_input_text(LINK_INPUT, "");
        }
        self.renaming = None;
        self.rename_draft.clear();
        self.initials_draft.clear();
        self.rename_touched = false;
        self.error = None;
        self.notice = None;
        self.confirm_forget = Some(id);
    }

    fn confirm_forget_now(&mut self, id: String) {
        self.confirm_forget = None;
        self.act(&RemoteComputerAction::Forget(id));
    }

    fn confirm_digits(&mut self, computer: &str, matches: bool) {
        let Some(digits) = self.digits_for_shown(computer) else { return };
        self.act(&RemoteComputerAction::Confirm(RemoteComputerDigits {
            computer: computer.to_owned(),
            digits,
            matches,
        }));
    }

    fn act(&mut self, action: &RemoteComputerAction) {
        self.notice = None;
        self.error = host::remote_computers_act(action).err();
    }
}

fn focus_view(view_id: Option<u64>) {
    if let Some(view_id) = view_id {
        host::focus_view_itself(view_id);
    }
}

/// Empty state explaining how to get a one-time pairing link on a server or
/// another computer.
fn render_empty_state(highlighted: bool) -> El {
    let command_pill = div()
        .px(6.)
        .py(1.)
        .rounded(ui::BADGE_RADIUS)
        .bg("code-bg")
        .border_1()
        .border_color("border")
        .child(text("hal remote pair").text_xs().mono().text_color("text"));
    div()
        .flex_col()
        .gap(10.)
        .p(16.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color(if highlighted { "accent" } else { "border" })
        .child(text("No computers paired yet").text_sm().semibold())
        .child(
            text("Get a one-time pairing link from the other computer, then paste it here:")
                .text_sm()
                .text_color("text-muted"),
        )
        .child(
            div()
                .flex_col()
                .gap(6.)
                .child(
                    div()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(6.)
                        .child(text("On a server:").text_xs().text_color("text-muted"))
                        .child(command_pill),
                )
                .child(
                    div()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(6.)
                        .child(text("On another computer:").text_xs().text_color("text-muted"))
                        .child(text("Settings → Remote").text_xs().medium().text_color("text")),
                ),
        )
        .child(
            div()
                .pt(2.)
                .flex_row()
                .child(primary_button("Add a computer").on_click("c-add").tooltip("A")),
        )
}

/// Card for an in-flight or stopped pairing (`computer.pairing == true`).
fn render_pairing_card(computer: &RemoteComputer) -> El {
    match computer.state {
        RemoteComputerState::Pairing if !computer.confirmed => {
            if let Some(digits) = &computer.digits {
                div()
                    .flex_col()
                    .gap(8.)
                    .p(12.)
                    .rounded(ui::CARD_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color("accent")
                    .child(text(format!("Pair with “{}”?", computer.name)).semibold())
                    .child(
                        text("Confirm only if the other computer shows these same digits:")
                            .text_sm()
                            .text_color("text-muted"),
                    )
                    .child(text(digits.clone()).text_xl().semibold().mono())
                    .child(
                        div()
                            .flex_row()
                            .flex_wrap()
                            .gap(8.)
                            .child(
                                primary_button("Match")
                                    .on_click(action("c-match", &computer.id))
                                    .tooltip("M"),
                            )
                            .child(
                                button("Doesn't match")
                                    .on_click(action("c-mismatch", &computer.id))
                                    .tooltip("N"),
                            )
                            .child(
                                ghost_button("Cancel")
                                    .on_click(action("c-cancel", &computer.id))
                                    .tooltip("Esc"),
                            ),
                    )
            } else {
                render_pairing_progress(computer, "Waiting for digits from the other computer…")
            }
        }
        RemoteComputerState::Pairing => render_pairing_progress(
            computer,
            "Digits matched. Waiting for the other computer to allow it…",
        ),
        RemoteComputerState::Connecting | RemoteComputerState::Connected => {
            render_pairing_progress(computer, "Connecting…")
        }
        RemoteComputerState::Unpaired | RemoteComputerState::Offline => {
            let dot =
                if computer.state == RemoteComputerState::Unpaired { "danger" } else { "warning" };
            div()
                .flex_col()
                .gap(8.)
                .p(12.)
                .rounded(ui::CARD_RADIUS)
                .bg("surface")
                .border_1()
                .border_color(faded("warning", 0.55))
                .child(div().flex_row().items_center().gap(8.).child(status_dot(dot)).child(
                    text(format!("Couldn't pair with “{}”", computer.name)).text_sm().semibold(),
                ))
                .when_some(computer.note.as_deref().filter(|n| !n.is_empty()), |d, note| {
                    d.child(text(note.to_owned()).text_sm().text_color("text-muted"))
                })
                .child(
                    div()
                        .flex_row()
                        .flex_wrap()
                        .gap(8.)
                        .child(button("Try another link").on_click("c-add").tooltip("A"))
                        .child(
                            ghost_button("Dismiss")
                                .on_click(action("c-cancel", &computer.id))
                                .tooltip("Esc"),
                        ),
                )
        }
    }
}

fn render_pairing_progress(computer: &RemoteComputer, subtitle: &str) -> El {
    div()
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(status_dot("info"))
                .child(text(format!("Pairing with “{}”", computer.name)).text_sm().semibold()),
        )
        .child(text(subtitle).text_sm().text_color("text-muted"))
        .when_some(computer.note.as_deref().filter(|n| !n.is_empty()), |d, note| {
            d.child(text(note.to_owned()).text_xs().text_color("warning"))
        })
        .child(div().flex_row().child(
            ghost_button("Cancel").on_click(action("c-cancel", &computer.id)).tooltip("Esc"),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer(id: &str, state: RemoteComputerState) -> RemoteComputer {
        RemoteComputer {
            id: id.into(),
            name: format!("server-{id}"),
            initials: None,
            state,
            pairing: false,
            digits: None,
            confirmed: false,
            note: None,
            retrying: false,
            unknown: false,
            projects: 0,
            threads: 0,
            paired_at: Some(1000),
            last_connected: None,
        }
    }

    #[test]
    fn settings_shows_only_for_a_computer_that_offers_them() {
        let computer = computer("0123456789ab064e", RemoteComputerState::Connected);
        let ui = Computers::default();
        let card = |settings| {
            let nodes = ui.render_computer_card(&computer, &computer.name, false, settings, 1000);
            format!("{:?}", nodes.into_nodes())
        };
        assert!(card(true).contains("c-settings:0123456789ab064e"));
        // An older computer offers none: no button.
        assert!(!card(false).contains("c-settings"));
    }

    #[test]
    fn look_alike_computers_show_distinct_names_without_renaming_them() {
        let mut first = computer("0123456789ab064e", RemoteComputerState::Connected);
        let mut second = computer("fedcba98765409ab", RemoteComputerState::Unpaired);
        first.name = "Build box".into();
        second.name.clone_from(&first.name);
        let mut ui = Computers { confirm_forget: Some(first.id.clone()), ..Computers::default() };
        let section =
            ui.render_section(&[], &[first.clone(), second.clone()], None, None, &[], 1000);
        let nodes = section.into_nodes();
        let has_text = |label: &str| {
            nodes
                .iter()
                .any(|node| matches!(&node.kind, NodeKind::Text(t) if t.content.contains(label)))
        };
        assert!(has_text("Build box (…064e)"));
        assert!(has_text("Build box (…09ab)"));
        assert!(has_text("Forget “Build box (…064e)”?"));
        assert!(nodes.iter().any(|node| node.tooltip.as_deref() == Some("Build box (…064e)")));

        ui.start_rename(&first);
        assert_eq!(ui.rename_draft, first.name);
        ui.adding = Some(Adding::Repair(second.id.clone()));
        let section = ui.render_section(&[], &[first, second], None, None, &[], 1000);
        assert!(section.into_nodes().iter().any(
            |node| matches!(&node.kind, NodeKind::Text(t) if t.content == "Pair “Build box (…09ab)” again")
        ));
    }

    #[test]
    fn rename_validation_appears_once_inside_the_computer_card() {
        let computer = computer("build-box", RemoteComputerState::Connected);
        let mut ui = Computers::default();
        ui.start_rename(&computer);
        let error = "Enter one or two initials.";
        ui.error = Some(error.into());
        let is_error = |node: &Node| matches!(&node.kind, NodeKind::Text(t) if t.content == error);

        let section =
            ui.render_section(&[], std::slice::from_ref(&computer), None, None, &[], 1000);
        assert_eq!(section.into_nodes().iter().filter(|node| is_error(node)).count(), 1);

        let card =
            ui.render_computer_card(&computer, &computer.name, false, false, 1000).into_nodes();
        let message = card.iter().position(is_error).expect("inline validation");
        let save = card
            .iter()
            .position(|node| node.on.iter().any(|handler| handler.action == "c-rename-save"))
            .expect("save button");
        assert!(message < save);
    }

    #[test]
    fn status_display_covers_every_state_and_flag() {
        assert_eq!(
            status_display(&computer("a", RemoteComputerState::Connected)),
            ("success", "Connected")
        );
        assert_eq!(
            status_display(&computer("a", RemoteComputerState::Connecting)),
            ("info", "Connecting…")
        );
        assert_eq!(
            status_display(&computer("a", RemoteComputerState::Pairing)),
            ("info", "Pairing…")
        );
        assert_eq!(
            status_display(&computer("a", RemoteComputerState::Unpaired)),
            ("danger", "Needs pairing")
        );

        let mut offline_retrying = computer("a", RemoteComputerState::Offline);
        offline_retrying.retrying = true;
        assert_eq!(status_display(&offline_retrying), ("text-faint", "Offline · retrying"));

        let mut offline_locked = computer("a", RemoteComputerState::Offline);
        offline_locked.note = Some("Keychain is locked".into());
        assert_eq!(status_display(&offline_locked), ("warning", "Offline"));

        let offline_quiet = computer("a", RemoteComputerState::Offline);
        assert_eq!(status_display(&offline_quiet), ("text-faint", "Offline"));

        let mut unknown = computer("a", RemoteComputerState::Offline);
        unknown.retrying = true;
        unknown.unknown = true;
        assert_eq!(status_display(&unknown), ("warning", "Not recognised"));
    }

    #[test]
    fn counts_text_handles_singular_and_plural() {
        assert_eq!(counts_text(0, 0), "0 projects · 0 threads");
        assert_eq!(counts_text(1, 1), "1 project · 1 thread");
        assert_eq!(counts_text(3, 12), "3 projects · 12 threads");
    }

    #[test]
    fn meta_line_formats_connected_and_offline_states() {
        let mut connected = computer("a", RemoteComputerState::Connected);
        connected.projects = 2;
        connected.threads = 5;
        connected.paired_at = Some(1000);
        connected.last_connected = Some(1500);
        assert_eq!(meta_line(&connected, 1600), "2 projects · 5 threads · paired 10 min ago");

        let mut offline = computer("a", RemoteComputerState::Offline);
        offline.projects = 1;
        offline.threads = 0;
        offline.paired_at = Some(1000);
        offline.last_connected = Some(1480);
        assert_eq!(
            meta_line(&offline, 1600),
            "1 project · 0 threads · last connected 2 min ago · paired 10 min ago"
        );

        let never = computer("a", RemoteComputerState::Offline);
        assert_eq!(meta_line(&never, 1600), "not connected since launch · paired 10 min ago");
    }

    #[test]
    fn needs_repair_only_when_unknown_or_unpaired() {
        assert!(!needs_repair(&computer("a", RemoteComputerState::Connected)));
        assert!(!needs_repair(&computer("a", RemoteComputerState::Offline)));
        assert!(needs_repair(&computer("a", RemoteComputerState::Unpaired)));

        let mut unknown = computer("a", RemoteComputerState::Offline);
        unknown.unknown = true;
        assert!(needs_repair(&unknown));
    }

    #[test]
    fn note_color_highlights_problems_and_mutes_transient_retries() {
        let mut retrying = computer("a", RemoteComputerState::Offline);
        retrying.retrying = true;
        retrying.note = Some("Connection refused".into());
        assert_eq!(note_color(&retrying), "text-muted");

        let mut unknown = retrying;
        unknown.unknown = true;
        assert_eq!(note_color(&unknown), "warning");

        let mut save_problem = computer("a", RemoteComputerState::Connected);
        save_problem.note = Some("Couldn't save it in Settings".into());
        assert_eq!(note_color(&save_problem), "warning");

        let mut locked = computer("a", RemoteComputerState::Offline);
        locked.retrying = false;
        locked.note = Some("Keychain is locked".into());
        assert_eq!(note_color(&locked), "warning");
    }

    #[test]
    fn clear_echo_keeps_error_until_user_types() {
        let mut ui = Computers::default();
        // Simulated failed submit: draft cleared and error set, then host
        // echoes `InputChanged("")` from `set_input_text(LINK_INPUT, "")`.
        ui.link_draft.clear();
        ui.error = Some("That isn't a pairing link.".into());
        ui.on_link_changed(String::new());
        assert_eq!(ui.error.as_deref(), Some("That isn't a pairing link."));
        assert!(!ui.link_touched);

        // Once the user actually edits the input, the error clears.
        ui.on_link_changed("HAL-PAIR-3".into());
        assert_eq!(ui.error, None);
        assert!(ui.link_touched);

        // Same for rename input echo.
        ui.rename_draft = "dev".into();
        ui.rename_touched = false;
        ui.error = Some("A computer needs a name.".into());
        ui.on_rename_changed("dev".into());
        assert_eq!(ui.error.as_deref(), Some("A computer needs a name."));
        assert!(!ui.rename_touched);
        ui.on_rename_changed("prod".into());
        assert_eq!(ui.error, None);
        assert!(ui.rename_touched);
    }

    #[test]
    fn confirm_digits_only_accepts_drawn_id() {
        let mut ui = Computers::default();
        ui.shown_digits.push(("aaaa".into(), "123 456".into()));
        assert_eq!(ui.digits_for_shown("aaaa").as_deref(), Some("123 456"));
        assert_eq!(ui.digits_for_shown("bbbb"), None);
    }

    #[test]
    fn repair_mismatch_warns_only_when_link_names_another_computer() {
        let repair = Adding::Repair("aaaa".into());
        assert_eq!(repair_mismatch_notice(Some(&Adding::New), "bbbb"), None);
        assert_eq!(repair_mismatch_notice(Some(&repair), "aaaa"), None);
        assert!(repair_mismatch_notice(Some(&repair), "bbbb").is_some());
        assert_eq!(repair_mismatch_notice(None, "bbbb"), None);
    }
}
