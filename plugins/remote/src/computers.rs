//! Settings → Computers: this Mac as a client of other Halicarnassus
//! instances (such as a headless Linux server or another Mac).
//!
//! Uses the host's `remote-computers()` and `remote-computers-act(..)` calls
//! (redrawing on the `settings` topic):
//! - Lists paired computers with their state (status dot and words), project
//!   and thread counts, last connected time, and any note.
//! - "Add a computer" accepts a one-time pairing link (`hal remote pair` on a
//!   server, or Settings → Mobile on another Mac), immediately clears the
//!   input so the link is never shown or logged after submission, and shows
//!   the six digits to compare with Match / Doesn't match once the other
//!   computer answers.
//! - Rename, Forget (with inline confirmation), Retry, and Pair again when a
//!   computer no longer recognises this one.
//! - Keyboard-first: A adds, M/N confirm digits, ↑/↓ pick a paired computer,
//!   E renames, R retries, P pairs again, ⌫ forgets (Enter confirms, Esc
//!   cancels), and Esc cancels an open form or pairing.

use hal_sdk::host::{
    RemoteComputer, RemoteComputerAction, RemoteComputerDigits, RemoteComputerName,
    RemoteComputerState,
};
use hal_sdk::*;

/// The Computers Settings section panel name.
pub(crate) const SETTINGS: &str = "computers";
/// Text input for pasting a one-time pairing link.
pub(crate) const LINK_INPUT: &str = "computer-link";
/// Text input for renaming a paired computer.
pub(crate) const RENAME_INPUT: &str = "computer-rename";

/// Base view keys claimed while the Computers section has focus.
const BASE_KEYS: [&str; 9] = ["a", "m", "n", "up", "down", "e", "r", "p", "backspace"];

/// Why the "Add a computer" link form is open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Adding {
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
}

/// Deferred focus/text-fill scheduled on the next render so newly mounted
/// host text inputs exist before we focus or populate them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingFocus {
    Link { delay_ms: u32 },
    Rename(String),
}

/// What a one-shot focus timer should do when it fires.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TimerKind {
    FocusLink,
    FocusRename(String),
}

/// What pressing Escape at view level should close first.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EscapeTarget {
    ConfirmForget,
    Adding,
    Renaming,
    Pairing(String),
    None,
}

/// View-local state for Settings → Computers; paired computer state itself
/// lives in the host (`host::remote_computers()`).
#[derive(Default)]
pub(crate) struct Computers {
    /// Last rendered view id, for returning focus from inputs on Escape/Enter.
    view_id: Option<u64>,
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
    /// Whether the user already edited [`RENAME_INPUT`] since opening it.
    rename_touched: bool,
    /// Computer id currently awaiting confirmation to forget.
    confirm_forget: Option<String>,
    /// Paired computer id picked with the keyboard (↑/↓).
    picked: Option<String>,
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
fn needs_repair(computer: &RemoteComputer) -> bool {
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

/// Move keyboard selection through `paired`.
fn step_picked(paired: &[RemoteComputer], current: Option<&str>, forward: bool) -> Option<String> {
    if paired.is_empty() {
        return None;
    }
    let idx = current.and_then(|id| paired.iter().position(|c| c.id == id));
    let next = match (idx, forward) {
        (None, true) => 0,
        (None, false) => paired.len() - 1,
        (Some(i), true) => (i + 1).min(paired.len() - 1),
        (Some(i), false) => i.saturating_sub(1),
    };
    Some(paired[next].id.clone())
}

/// Which paired computer a keyboard shortcut (`E`, `R`, `P`, `⌫`) targets:
/// the picked one, or the sole paired computer when there is only one.
fn target_for_key<'a>(
    paired: &'a [RemoteComputer],
    picked: Option<&str>,
) -> Option<&'a RemoteComputer> {
    if let Some(id) = picked {
        return paired.iter().find(|c| c.id == id);
    }
    (paired.len() == 1).then(|| &paired[0])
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

/// View keys claimed for the current section state. Escape is claimed only
/// while an inline form, forget confirmation, or pairing card is active so
/// Escape still closes the Settings dialog when idle.
fn view_keys(has_cancelable: bool, confirming_forget: bool) -> Vec<String> {
    let mut keys: Vec<String> = BASE_KEYS.iter().map(|k| (*k).to_owned()).collect();
    if confirming_forget {
        keys.push("enter".to_owned());
    }
    if has_cancelable {
        keys.push("escape".to_owned());
    }
    keys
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
fn card_id(id: &str) -> String {
    format!("computer-{id}")
}

impl Computers {
    /// Invoked by the `add-computer` command (⌘K): open Settings → Computers
    /// with the link input open and focused.
    pub(crate) fn open_add_from_command(&mut self) {
        // Delay slightly past Settings' own 30 ms `focus-search` timer so the
        // link input receives focus when Settings opens fresh.
        self.open_add(Adding::New, 60);
        open_settings(Some(&format!("hal.remote/{SETTINGS}")));
    }

    /// Whether `event` belongs to the Computers section.
    pub(crate) fn handles(&self, view: Option<&ViewInfo>, event: &UiEvent) -> bool {
        match event {
            UiEvent::Command(c) => c == "add-computer",
            UiEvent::Action(a) => match view {
                Some(v) => v.surface == SETTINGS,
                None => a.starts_with("c-"),
            },
            UiEvent::InputChanged(s) | UiEvent::InputSubmit(s) => {
                s.id == LINK_INPUT || s.id == RENAME_INPUT
            }
            UiEvent::InputFocus((id, _)) => id == LINK_INPUT || id == RENAME_INPUT,
            UiEvent::InputKey((s, _)) => {
                if s.id == LINK_INPUT || s.id == RENAME_INPUT {
                    true
                } else {
                    s.id.is_empty() && view.is_some_and(|v| v.surface == SETTINGS)
                }
            }
            UiEvent::Timer(token) => self.focus_timer.as_ref().is_some_and(|(t, _)| t == token),
            _ => false,
        }
    }

    pub(crate) fn render(&mut self, view: &ViewInfo) -> El {
        self.view_id = Some(view.id);
        let (pairings, paired) = split_computers(host::remote_computers());
        self.reconcile_state(&pairings, &paired);

        let highlighted = highlighted_setting(view);
        let now = host::now();

        let intro = text(
            "Connect to Halicarnassus running on another computer — such as a headless Linux \
             server or another Mac — over Tailscale or your local network.",
        )
        .text_sm()
        .text_color("text-muted");

        let is_empty = paired.is_empty() && pairings.is_empty() && self.adding.is_none();
        let top_add_button = (!is_empty && self.adding.is_none()).then(|| {
            div().flex_row().child(button("Add a computer").on_click("c-add").tooltip("A"))
        });

        let add_card = self.adding.as_ref().map(|mode| self.render_add_card(mode, &paired));

        let pairing_cards = (!pairings.is_empty())
            .then(|| div().flex_col().gap(8.).children(pairings.iter().map(render_pairing_card)));

        let list_section = if is_empty {
            render_empty_state(highlighted.as_deref() == Some("add-computer"))
        } else if paired.is_empty() {
            div()
        } else {
            div()
                .flex_col()
                .gap(8.)
                .child(settings_heading(
                    "Paired computers",
                    highlighted.as_deref() == Some("computers"),
                ))
                .children(paired.iter().map(|c| self.render_computer_card(c, now)))
        };

        // Show errors outside the add card when the add card isn't showing them.
        let standalone_error = self.adding.is_none().then(|| self.error.clone()).flatten();

        div()
            .size_full()
            .id("computers-scroll")
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(14.)
            .child(settings_heading(
                "Remote computers",
                highlighted.as_deref() == Some("computers")
                    || highlighted.as_deref() == Some("add-computer"),
            ))
            .child(intro)
            .when_some(top_add_button, El::child)
            .when_some(add_card, El::child)
            .when_some(pairing_cards, El::child)
            .when_some(self.notice.clone(), |d, msg| {
                d.child(text(msg).text_sm().text_color("warning"))
            })
            .when_some(standalone_error, |d, err| d.child(text(err).text_sm().text_color("danger")))
            .child(list_section)
            .child(
                text(
                    "Keys: A adds a computer · M or N confirms digits · ↑ ↓ pick one · E renames \
                     · R retries · P pairs again · ⌫ forgets · Esc cancels",
                )
                .text_xs()
                .text_color("text-faint"),
            )
    }

    /// Prune stale view-local pointers, record drawn pairings/digits, arm any
    /// one-shot focus timer, and claim view keys for the current state.
    fn reconcile_state(&mut self, pairings: &[RemoteComputer], paired: &[RemoteComputer]) {
        if let Some(id) = &self.picked
            && !paired.iter().any(|c| c.id == *id)
        {
            self.picked = None;
        }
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
            self.rename_touched = false;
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
                PendingFocus::Rename(name) if self.renaming.is_some() => {
                    let token = timer_token("focus-rename");
                    host::set_timer(30, &token);
                    self.focus_timer = Some((token, TimerKind::FocusRename(name)));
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

        let has_cancelable = self.escape_target() != EscapeTarget::None;
        host::set_view_keys(&view_keys(has_cancelable, self.confirm_forget.is_some()));
    }

    fn render_add_card(&self, mode: &Adding, paired: &[RemoteComputer]) -> El {
        let heading = match mode {
            Adding::New => "Add a computer".to_owned(),
            Adding::Repair(id) => match paired.iter().find(|c| c.id == *id) {
                Some(c) => format!("Pair “{}” again", c.name),
                None => "Add a computer".to_owned(),
            },
        };
        div()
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
                     pair on a server, or copy it from Settings → Mobile on another Mac.",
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
                    .gap(8.)
                    .child(primary_button("Pair").on_click("c-add-submit").tooltip("Enter"))
                    .child(ghost_button("Cancel").on_click("c-add-cancel").tooltip("Esc")),
            )
    }

    fn render_computer_card(&self, computer: &RemoteComputer, now: u64) -> El {
        let picked = self.picked.as_deref() == Some(computer.id.as_str());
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
            .items_center()
            .justify_between()
            .gap(8.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .flex_1()
                    .min_w_0()
                    .child(status_dot(dot_color))
                    .child(text(computer.name.clone()).text_sm().semibold().truncate()),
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

        let footer = self.render_computer_footer(computer);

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

    fn render_computer_footer(&self, computer: &RemoteComputer) -> El {
        let is_renaming = self.renaming.as_ref().is_some_and(|r| r.id == computer.id);
        let is_confirming_forget = self.confirm_forget.as_deref() == Some(computer.id.as_str());

        if is_renaming {
            return div()
                .flex_col()
                .gap(8.)
                .pt(4.)
                .child(field(
                    text_input(RENAME_INPUT, "Computer name").max_lines(1).intercept(&["escape"]),
                ))
                .child(
                    div()
                        .flex_row()
                        .gap(8.)
                        .child(primary_button("Save").on_click("c-rename-save").tooltip("Enter"))
                        .child(ghost_button("Cancel").on_click("c-rename-cancel").tooltip("Esc")),
                );
        }

        if is_confirming_forget {
            return div()
                .flex_col()
                .gap(8.)
                .pt(6.)
                .border_t(1.)
                .border_color("border")
                .child(
                    text(format!(
                        "Forget “{}”? This disconnects it and deletes its key from this Mac. \
                         Remove this Mac on {} separately if you no longer want it listed there.",
                        computer.name, computer.name
                    ))
                    .text_xs()
                    .text_color("text-muted"),
                )
                .child(
                    div()
                        .flex_row()
                        .gap(8.)
                        .child(
                            danger_button("Forget")
                                .on_click(action("c-forget-confirm", &computer.id))
                                .tooltip("Enter"),
                        )
                        .child(ghost_button("Cancel").on_click("c-forget-cancel").tooltip("Esc")),
                );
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
                        .tooltip("P"),
                )
            })
            .when(show_retry, |d| {
                d.child(button("Retry").on_click(action("c-retry", &computer.id)).tooltip("R"))
            })
            .child(button("Rename").on_click(action("c-rename", &computer.id)).tooltip("E"))
            .child(ghost_button("Forget").on_click(action("c-forget", &computer.id)).tooltip("⌫"))
    }

    pub(crate) fn handle(&mut self, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "add-computer" => self.open_add_from_command(),
            UiEvent::Action(a) => self.handle_action(&a),
            UiEvent::InputChanged(state) if state.id == LINK_INPUT => {
                self.on_link_changed(state.text);
            }
            UiEvent::InputSubmit(state) if state.id == LINK_INPUT => {
                self.submit_link(Some(&state.text));
            }
            UiEvent::InputKey((state, key)) if state.id == LINK_INPUT && key == "escape" => {
                self.cancel_add();
            }
            UiEvent::InputChanged(state) if state.id == RENAME_INPUT => {
                self.on_rename_changed(state.text);
            }
            UiEvent::InputSubmit(state) if state.id == RENAME_INPUT => {
                self.submit_rename(Some(&state.text));
            }
            UiEvent::InputKey((state, key)) if state.id == RENAME_INPUT && key == "escape" => {
                self.cancel_rename();
            }
            UiEvent::Timer(token) => self.handle_timer(&token),
            UiEvent::InputKey((state, key)) if state.id.is_empty() => self.handle_view_key(&key),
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

    fn handle_timer(&mut self, token: &str) {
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
                host::focus_input(LINK_INPUT);
            }
            TimerKind::FocusRename(name) if self.renaming.is_some() => {
                if !self.rename_touched {
                    host::set_input_text(RENAME_INPUT, &name);
                }
                host::select_input(RENAME_INPUT);
            }
            _ => {}
        }
    }

    fn handle_action(&mut self, action_str: &str) {
        let (name, arg) = action_str.split_once(':').unwrap_or((action_str, ""));
        match name {
            "c-add" => self.open_add(Adding::New, 30),
            "c-add-submit" => self.submit_link(None),
            "c-add-cancel" => self.cancel_add(),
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
                    self.start_rename(computer.id, computer.name);
                }
            }
            "c-rename-save" => self.submit_rename(None),
            "c-rename-cancel" => self.cancel_rename(),
            "c-forget" => self.ask_forget(arg.to_owned()),
            "c-forget-confirm" => self.confirm_forget_now(arg.to_owned()),
            "c-forget-cancel" => {
                self.confirm_forget = None;
                self.error = None;
            }
            _ => {}
        }
    }

    fn handle_view_key(&mut self, key: &str) {
        match key {
            "a" => self.open_add(Adding::New, 30),
            "m" | "n" => {
                if let Some((id, _)) = self.shown_digits.first().cloned() {
                    self.confirm_digits(&id, key == "m");
                }
            }
            "enter" => {
                if let Some(id) = self.confirm_forget.clone() {
                    self.confirm_forget_now(id);
                }
            }
            "escape" => match self.escape_target() {
                EscapeTarget::ConfirmForget => {
                    self.confirm_forget = None;
                    self.error = None;
                }
                EscapeTarget::Adding => self.cancel_add(),
                EscapeTarget::Renaming => self.cancel_rename(),
                EscapeTarget::Pairing(id) => self.act(&RemoteComputerAction::Cancel(id)),
                EscapeTarget::None => {}
            },
            "down" | "up" => {
                let paired = paired_computers();
                if let Some(next) = step_picked(&paired, self.picked.as_deref(), key == "down") {
                    host::scroll_to_node(&card_id(&next));
                    self.picked = Some(next);
                }
            }
            "e" => {
                let paired = paired_computers();
                if let Some(c) = target_for_key(&paired, self.picked.as_deref()) {
                    self.start_rename(c.id.clone(), c.name.clone());
                }
            }
            "r" => {
                let paired = paired_computers();
                if let Some(c) = target_for_key(&paired, self.picked.as_deref())
                    && c.state == RemoteComputerState::Offline
                {
                    self.act(&RemoteComputerAction::Retry(c.id.clone()));
                }
            }
            "p" => {
                let paired = paired_computers();
                if let Some(c) = target_for_key(&paired, self.picked.as_deref())
                    && needs_repair(c)
                {
                    self.open_add(Adding::Repair(c.id.clone()), 30);
                }
            }
            "backspace" => {
                let paired = paired_computers();
                if let Some(c) = target_for_key(&paired, self.picked.as_deref()) {
                    self.ask_forget(c.id.clone());
                }
            }
            _ => {}
        }
    }

    fn escape_target(&self) -> EscapeTarget {
        if self.confirm_forget.is_some() {
            EscapeTarget::ConfirmForget
        } else if self.adding.is_some() {
            EscapeTarget::Adding
        } else if self.renaming.is_some() {
            EscapeTarget::Renaming
        } else if let Some(id) = self.shown_pairings.first() {
            EscapeTarget::Pairing(id.clone())
        } else {
            EscapeTarget::None
        }
    }

    fn digits_for_shown(&self, computer: &str) -> Option<String> {
        self.shown_digits.iter().find(|(id, _)| id == computer).map(|(_, d)| d.clone())
    }

    fn open_add(&mut self, target: Adding, delay_ms: u32) {
        self.renaming = None;
        self.rename_draft.clear();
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

    fn submit_link(&mut self, submitted: Option<&str>) {
        // Take and clear the link immediately so it is never shown again or
        // left in the input buffer, whether pairing succeeds or fails.
        let link = submitted.unwrap_or(self.link_draft.as_str()).trim().to_owned();
        self.link_draft.clear();
        self.link_touched = false;
        host::set_input_text(LINK_INPUT, "");
        if link.is_empty() {
            self.error = Some("Paste a pairing link first.".into());
            host::focus_input(LINK_INPUT);
            return;
        }
        match host::remote_computers_act(&RemoteComputerAction::Add(link)) {
            Ok(added_id) => {
                self.notice = repair_mismatch_notice(self.adding.as_ref(), &added_id);
                self.adding = None;
                self.error = None;
                self.focus_view();
            }
            Err(err) => {
                self.error = Some(err);
                host::focus_input(LINK_INPUT);
            }
        }
    }

    fn cancel_add(&mut self) {
        self.adding = None;
        self.link_draft.clear();
        self.link_touched = false;
        self.error = None;
        self.notice = None;
        host::set_input_text(LINK_INPUT, "");
        self.focus_view();
    }

    fn start_rename(&mut self, id: String, current_name: String) {
        if self.adding.is_some() {
            self.adding = None;
            self.link_draft.clear();
            self.link_touched = false;
            host::set_input_text(LINK_INPUT, "");
        }
        self.confirm_forget = None;
        self.error = None;
        self.notice = None;
        self.rename_draft.clone_from(&current_name);
        self.rename_touched = false;
        self.pending_focus = Some(PendingFocus::Rename(current_name.clone()));
        self.renaming = Some(Renaming { id, original: current_name });
    }

    fn submit_rename(&mut self, submitted: Option<&str>) {
        let Some(renaming) = self.renaming.as_ref() else { return };
        let name = submitted.unwrap_or(self.rename_draft.as_str()).trim().to_owned();
        if name.is_empty() {
            self.error = Some("A computer needs a name.".into());
            return;
        }
        if name == renaming.original {
            self.cancel_rename();
            return;
        }
        let id = renaming.id.clone();
        match host::remote_computers_act(&RemoteComputerAction::Rename(RemoteComputerName {
            computer: id,
            name,
        })) {
            Ok(_) => {
                self.renaming = None;
                self.rename_draft.clear();
                self.rename_touched = false;
                self.error = None;
                self.focus_view();
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn cancel_rename(&mut self) {
        if self.renaming.take().is_some() {
            self.rename_draft.clear();
            self.rename_touched = false;
            self.error = None;
            self.focus_view();
        }
    }

    fn ask_forget(&mut self, id: String) {
        if self.adding.is_some() {
            self.adding = None;
            self.link_draft.clear();
            self.link_touched = false;
            host::set_input_text(LINK_INPUT, "");
        }
        self.renaming = None;
        self.rename_draft.clear();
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

    fn focus_view(&self) {
        if let Some(view_id) = self.view_id {
            host::focus_view_itself(view_id);
        }
    }
}

fn split_computers(all: Vec<RemoteComputer>) -> (Vec<RemoteComputer>, Vec<RemoteComputer>) {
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

fn paired_computers() -> Vec<RemoteComputer> {
    host::remote_computers().into_iter().filter(|c| !c.pairing).collect()
}

/// Empty state explaining how to get a one-time pairing link on a server or
/// another Mac.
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
                        .items_center()
                        .gap(6.)
                        .child(text("On a server:").text_xs().text_color("text-muted"))
                        .child(command_pill),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .child(text("On another Mac:").text_xs().text_color("text-muted"))
                        .child(text("Settings → Mobile").text_xs().medium().text_color("text")),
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
                        .gap(8.)
                        .child(button("Try another link").on_click("c-add"))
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

    fn view_on(surface: &str) -> ViewInfo {
        ViewInfo {
            id: 1,
            surface: surface.into(),
            reference: String::new(),
            props: String::new(),
            width: 800.,
            height: 600.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        }
    }

    fn input_state(id: &str, text: &str) -> InputState {
        InputState {
            id: id.into(),
            text: text.into(),
            cursor: u32::try_from(text.len()).unwrap_or(u32::MAX),
        }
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
    fn keyboard_selection_steps_and_targets_lone_computer() {
        let empty: Vec<RemoteComputer> = Vec::new();
        assert_eq!(step_picked(&empty, None, true), None);
        assert!(target_for_key(&empty, None).is_none());

        let one = vec![computer("a", RemoteComputerState::Connected)];
        assert_eq!(target_for_key(&one, None).map(|c| c.id.as_str()), Some("a"));
        assert_eq!(step_picked(&one, None, true).as_deref(), Some("a"));
        assert_eq!(step_picked(&one, Some("a"), true).as_deref(), Some("a"));

        let two = vec![
            computer("a", RemoteComputerState::Connected),
            computer("b", RemoteComputerState::Offline),
        ];
        // With two computers, require picking one before acting.
        assert!(target_for_key(&two, None).is_none());
        assert_eq!(step_picked(&two, None, true).as_deref(), Some("a"));
        assert_eq!(step_picked(&two, Some("a"), true).as_deref(), Some("b"));
        assert_eq!(step_picked(&two, Some("b"), true).as_deref(), Some("b"));
        assert_eq!(step_picked(&two, Some("b"), false).as_deref(), Some("a"));
        assert_eq!(step_picked(&two, None, false).as_deref(), Some("b"));
        assert_eq!(target_for_key(&two, Some("b")).map(|c| c.id.as_str()), Some("b"));
    }

    #[test]
    fn escape_and_enter_are_only_claimed_when_needed() {
        let idle = view_keys(false, false);
        assert!(!idle.iter().any(|k| k == "escape"));
        assert!(!idle.iter().any(|k| k == "enter"));

        let pairing = view_keys(true, false);
        assert!(pairing.iter().any(|k| k == "escape"));
        assert!(!pairing.iter().any(|k| k == "enter"));

        let confirming = view_keys(true, true);
        assert!(confirming.iter().any(|k| k == "escape"));
        assert!(confirming.iter().any(|k| k == "enter"));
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
    fn routing_separates_computers_and_mobile_events() {
        let ui = Computers {
            focus_timer: Some(("focus-link:1".into(), TimerKind::FocusLink)),
            ..Computers::default()
        };
        let comp_view = view_on(SETTINGS);
        let mobile_view = view_on(crate::mobile::SETTINGS);

        // Commands.
        assert!(ui.handles(None, &UiEvent::Command("add-computer".into())));
        assert!(!ui.handles(None, &UiEvent::Command("pair".into())));

        // Actions route by surface (even if Mobile adds a `c-` action later).
        assert!(ui.handles(Some(&comp_view), &UiEvent::Action("c-add".into())));
        assert!(!ui.handles(Some(&mobile_view), &UiEvent::Action("c-future".into())));
        assert!(!ui.handles(Some(&mobile_view), &UiEvent::Action("cancel-pair".into())));
        assert!(!ui.handles(Some(&mobile_view), &UiEvent::Action("copy-link".into())));
        assert!(ui.handles(None, &UiEvent::Action("c-add".into())));
        assert!(!ui.handles(None, &UiEvent::Action("pair".into())));

        // Inputs belong to Computers regardless of view.
        assert!(ui.handles(None, &UiEvent::InputChanged(input_state(LINK_INPUT, "x"))));
        assert!(ui.handles(None, &UiEvent::InputSubmit(input_state(RENAME_INPUT, "y"))));
        assert!(
            ui.handles(None, &UiEvent::InputKey((input_state(LINK_INPUT, ""), "escape".into())))
        );
        assert!(!ui.handles(None, &UiEvent::InputChanged(input_state("other", "x"))));

        // View-level keys route strictly by surface.
        assert!(
            ui.handles(Some(&comp_view), &UiEvent::InputKey((input_state("", ""), "a".into())))
        );
        assert!(
            !ui.handles(Some(&mobile_view), &UiEvent::InputKey((input_state("", ""), "a".into())))
        );
        assert!(!ui.handles(None, &UiEvent::InputKey((input_state("", ""), "a".into()))));

        // Timers match only Computers' own active token.
        assert!(ui.handles(None, &UiEvent::Timer("focus-link:1".into())));
        assert!(!ui.handles(None, &UiEvent::Timer("expiry:1".into())));
    }

    #[test]
    fn confirm_digits_only_accepts_drawn_id() {
        let mut ui = Computers::default();
        ui.shown_digits.push(("aaaa".into(), "123 456".into()));
        assert_eq!(ui.digits_for_shown("aaaa").as_deref(), Some("123 456"));
        assert_eq!(ui.digits_for_shown("bbbb"), None);
    }

    #[test]
    fn escape_closes_innermost_prompt_first() {
        let mut ui = Computers::default();
        assert_eq!(ui.escape_target(), EscapeTarget::None);

        ui.shown_pairings.push("p1".into());
        assert_eq!(ui.escape_target(), EscapeTarget::Pairing("p1".into()));

        ui.renaming = Some(Renaming { id: "c1".into(), original: "box".into() });
        assert_eq!(ui.escape_target(), EscapeTarget::Renaming);

        ui.adding = Some(Adding::New);
        assert_eq!(ui.escape_target(), EscapeTarget::Adding);

        ui.confirm_forget = Some("c1".into());
        assert_eq!(ui.escape_target(), EscapeTarget::ConfirmForget);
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
