//! Notifications: draws the toasts in the window's bottom-right corner, and
//! sends the app's own notifications about threads.
//!
//! The host keeps the list (`host::notifications`): any plugin, or `hal
//! notify`, adds to it, and a notification stays there until its sender
//! withdraws it, the user dismisses it, or the user clicks it. This plugin
//! only draws them (`host::set_toast_panel`): a toast for each, newest at
//! the bottom. Info and success toasts fade after [`FADE_MS`] (not while
//! the pointer is over them); warnings, errors and sticky ones stay. A
//! faded toast's notification stays in the list. Notifications sent while
//! the user was looking at what they're about (`quiet`) get no toast.
//!
//! Thread notifications, sent from here:
//! - **needs you** (`thread.needs-input`): a permission prompt or question
//!   appeared. Withdrawn once it's answered.
//! - **finished** (`thread.finished`): a turn the user started ended in a
//!   foreground thread. Not for background threads, or turns a plugin or
//!   another thread started (such as a subthread prompt or idle-compact's
//!   `/compact`), which the user is not waiting on. Withdrawn when the next
//!   turn starts or the thread moves into background mode.
//!
//! The History panel (`history`, ⇧⌘H) lists every notification seen here,
//! so one whose toast faded or was withdrawn isn't lost.

mod history;

use std::collections::BTreeSet;

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

const ID: &str = "hal.notifications";
const TOASTS: &str = "toasts";
/// How long an info or success toast shows.
const FADE_MS: u32 = 6000;
/// After the pointer leaves, how long until toasts that were due to fade do.
const LINGER_MS: u32 = 1500;
/// The most toasts shown at once; older ones wait for a place.
const MAX_SHOWN: usize = 4;
/// The longest body a toast shows.
const MAX_BODY: usize = 240;
/// The most items looked through, newest first, for a finished turn's
/// message.
const MAX_ITEMS_BACK: usize = 400;

#[derive(Default)]
struct Notifications {
    /// Toasts that faded (their notifications are still in the list).
    faded: BTreeSet<u64>,
    /// Toasts given a fade timer.
    timed: BTreeSet<u64>,
    /// Toasts whose time is up, waiting for the pointer to leave.
    due: BTreeSet<u64>,
    /// The pointer is over the toasts.
    hovered: bool,
    history: history::History,
    /// Threads alerted for a queued message that may have been delivered.
    unconfirmed: BTreeSet<String>,
}

impl Notifications {
    /// The notifications that show as toasts now, oldest first.
    fn toasts(&self, all: &[Notification]) -> Vec<Notification> {
        all.iter().filter(|n| !n.quiet && !self.faded.contains(&n.id)).cloned().collect()
    }

    /// Give each new toast that fades its timer; forget ids that are gone.
    fn sync(&mut self) {
        let all = host::notifications();
        self.history.record(&all);
        let live: BTreeSet<u64> = all.iter().map(|n| n.id).collect();
        self.faded.retain(|id| live.contains(id));
        self.timed.retain(|id| live.contains(id));
        self.due.retain(|id| live.contains(id));
        for n in all.iter().filter(|n| !n.quiet && fades(n)) {
            if self.timed.insert(n.id) {
                host::set_timer(FADE_MS, &action("fade", n.id));
            }
        }
    }

    fn fade(&mut self, id: u64) {
        if self.hovered {
            self.due.insert(id);
        } else {
            self.faded.insert(id);
        }
    }

    fn hover(&mut self, on: bool) {
        self.hovered = on;
        if !on {
            for id in std::mem::take(&mut self.due) {
                host::set_timer(LINGER_MS, &action("fade", id));
            }
        }
    }

    fn render_toasts(&self) -> El {
        let toasts = self.toasts(&host::notifications());
        if toasts.is_empty() {
            return div();
        }
        // Paired computers' names, read once, only when one sent a toast.
        let remote = toasts.iter().any(|n| hal_sdk::remote::server_id(&n.source).is_some());
        let computers = remote.then(hal_sdk::remote::Computers::read);
        let hidden = toasts.len().saturating_sub(MAX_SHOWN);
        let shown = toasts.into_iter().skip(hidden);
        div()
            .w_full()
            .flex_col()
            .gap(8.)
            .on_hover("stack")
            .when(hidden > 0, |d| {
                d.child(
                    div().flex_row().justify_end().child(
                        text(format!("{hidden} more"))
                            .text_xs()
                            .text_color("text-faint")
                            .px(8.)
                            .py(2.)
                            .rounded_full()
                            .bg("surface-raised")
                            .border_1()
                            .border_color("border"),
                    ),
                )
            })
            .children(shown.map(|n| {
                let computer = (computers.as_ref())
                    .zip(hal_sdk::remote::server_id(&n.source))
                    .and_then(|(c, server)| c.name(server).map(str::to_owned));
                toast(&n, computer)
            }))
    }
}

/// Whether a notification's toast fades on its own.
fn fades(n: &Notification) -> bool {
    !n.sticky && matches!(n.level, NotificationLevel::Info | NotificationLevel::Success)
}

fn level_look(level: NotificationLevel) -> (&'static str, &'static str) {
    match level {
        NotificationLevel::Info => ("info", "accent"),
        NotificationLevel::Success => ("check", "success"),
        NotificationLevel::Warning => ("alert", "warning"),
        NotificationLevel::Error => ("alert", "danger"),
    }
}

const TOAST_RADIUS: f32 = 12.;
/// A toast's title wraps to this many lines before it's cut: the whole
/// sentence shows, not its first words.
const MAX_TITLE_LINES: u32 = 3;
/// A wrapped title's line height, as a multiple of its text size: GPUI's
/// default (about 1.6) spreads a wrapped title too far apart.
const TITLE_LINE_HEIGHT: f32 = 1.35;

/// `el` centred on the first line of a `text_sm` title at
/// [`TITLE_LINE_HEIGHT`], whatever the text size: a box one such line high
/// (an empty line of the same text sets it) holds it.
fn on_first_line(el: El) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .text_sm()
        .line_height(TITLE_LINE_HEIGHT)
        .child(text("\u{200B}"))
        .child(el)
}

/// A small mark naming the paired computer a toast came from: its icon
/// and name, as the sidebar shows it.
fn computer_chip(name: String) -> El {
    div()
        .flex_1()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(4.)
        .text_xs()
        .text_color("text-faint")
        .child(icon("cpu").size(11.).flex_none())
        .child(div().min_w_0().truncate().child(name))
}

/// `n`'s toast; `computer`: the paired computer it came from, if another's.
fn toast(n: &Notification, computer: Option<String>) -> El {
    let (glyph, color) = level_look(n.level);
    let urgent = !fades(n);
    let body = n.body.as_deref().map(|b| clip(b, MAX_BODY));
    let card_id = format!("toast-{}", n.id);
    let wash_alpha = if urgent { 0.11 } else { 0.06 };
    let rim_strength = if urgent { 0.88 } else { 0.50 };
    let wash = div().absolute().inset(0.).rounded(TOAST_RADIUS).bg_gradient(
        180.,
        faded(color, wash_alpha),
        faded(color, 0.),
    );
    let dismiss = div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .size(22.)
        .rounded(6.)
        .text_color("text-faint")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip("Dismiss")
        .on_click(action("dismiss", n.id))
        .child(icon("x").size(13.));
    let text_column = div()
        .flex_1()
        .min_w(0.)
        .flex_col()
        .gap(4.)
        .child(
            text(n.title.clone())
                .text_sm()
                .semibold()
                .line_height(TITLE_LINE_HEIGHT)
                .line_clamp(MAX_TITLE_LINES),
        )
        .when_some(body, |d, body| {
            d.child(text(body).text_xs().line_height(1.4).text_color("text-muted"))
        })
        .when(!n.actions.is_empty(), |d| {
            d.child(div().flex_row().flex_wrap().gap(6.).pt(8.).children(n.actions.iter().map(
                |a| button(a.label.clone()).on_click(action("act", format!("{}:{}", n.id, a.id))),
            )))
        });
    // The level icon beside the title's first line, whether or not a
    // paired computer's chip heads the toast.
    let content = div()
        .flex_1()
        .min_w(0.)
        .flex_row()
        .items_start()
        .gap(10.)
        .child(on_first_line(icon(glyph).size(16.).text_color(color).flex_none()))
        .child(text_column);
    let card = div()
        .id(card_id.clone())
        .w_full()
        .relative()
        .pl(13.)
        .pr(10.)
        .py(11.)
        .rounded(TOAST_RADIUS)
        .bg("surface-raised")
        .border_1()
        .border_color("border")
        .shadow()
        .cursor_pointer()
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("open", n.id))
        // A held window (`hal.held-window`) opens on a click too.
        .tooltip(if n.open.is_some() || n.kind == "hal.held-window" { "Open" } else { "Dismiss" })
        .child(wash);
    let card = match computer {
        // A paired computer's: its chip and the dismiss button on top, then
        // the toast as usual.
        Some(name) => card
            .flex_col()
            .gap(4.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_w_0()
                    .child(computer_chip(name))
                    .child(dismiss),
            )
            .child(content),
        None => card.flex_row().items_start().gap(10.).child(content).child(on_first_line(dismiss)),
    };
    div().w_full().relative().child(card).child(div().halo(Halo {
        target: card_id,
        color: faded(color, rim_strength),
        reach: 0.,
        radius: TOAST_RADIUS,
        clip: None,
    }))
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(text).trim_end()),
        None => text.to_owned(),
    }
}

// ---- Thread notifications ---------------------------------------------------

fn needs_input_key(thread: &str) -> String {
    format!("needs-input:{thread}")
}

/// Kept apart from [`needs_input_key`], so answering a prompt doesn't take
/// back the alert about a message that may have been delivered, or the
/// other way round.
fn needs_decision_key(thread: &str) -> String {
    format!("needs-decision:{thread}")
}

fn finished_key(thread: &str) -> String {
    format!("finished:{thread}")
}

fn thread_title(thread: &str) -> String {
    host::thread(thread)
        .and_then(|t| t.title)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "A thread".into())
}

fn send(spec: &NotificationSpec) {
    if let Err(err) = host::notify(spec) {
        host::log(&format!("couldn't notify “{}”: {err}", spec.title));
    }
}

/// A permission prompt or question appeared in `thread` (tool call `item`).
fn needs_input(thread: &str, item: u64, question: bool) {
    let tool = match host::thread_item(thread, item) {
        Some(Item::Tool(tool)) => Some(tool),
        _ => None,
    };
    let body = match (&tool, question) {
        (Some(tool), true) => {
            first_question(&tool.input).unwrap_or_else(|| "The agent has a question.".into())
        }
        (_, true) => "The agent has a question.".into(),
        (Some(tool), false) if !tool.summary.is_empty() => {
            format!("Allow {}: {}?", tool.name, tool.summary)
        }
        (Some(tool), false) => format!("Allow {}?", tool.name),
        (None, false) => "The agent asks to use a tool.".into(),
    };
    send(&NotificationSpec {
        key: needs_input_key(thread),
        kind: "thread.needs-input".into(),
        level: NotificationLevel::Warning,
        title: format!("{} needs you", thread_title(thread)),
        body: Some(body),
        open: Some(format!("thread:{thread}")),
        sticky: true,
        ..Default::default()
    });
}

/// Whether `thread` has a queued message that may have been delivered (its
/// agent stopped before saying it had it): the queue waits on the user.
fn has_unconfirmed(thread: &str) -> bool {
    host::thread(thread)
        .is_some_and(|t| t.outbox.iter().any(|o| host::outgoing_unconfirmed(thread, o.id)))
}

/// A queued message in `thread` may have been delivered.
fn needs_decision(thread: &str) {
    send(&NotificationSpec {
        key: needs_decision_key(thread),
        kind: "thread.needs-input".into(),
        level: NotificationLevel::Warning,
        title: format!("{} needs you", thread_title(thread)),
        body: Some(
            "A message may have been delivered before the agent stopped. Send it again or \
             discard it: the queue waits until you do."
                .into(),
        ),
        open: Some(format!("thread:{thread}")),
        sticky: true,
        ..Default::default()
    });
}

impl Notifications {
    /// Alert once when a thread's queue starts waiting on a message that may
    /// have been delivered; withdraw it once that's settled.
    fn unconfirmed_changed(&mut self, thread: &str, needs_input: bool) {
        let now = needs_input && has_unconfirmed(thread);
        if now && self.unconfirmed.insert(thread.to_owned()) {
            needs_decision(thread);
        } else if !now && self.unconfirmed.remove(thread) {
            host::withdraw_notification(&needs_decision_key(thread));
        }
    }
}

/// AskUserQuestion's first question, from its input.
fn first_question(input: &str) -> Option<String> {
    let value = json::Value::parse(input)?;
    let first = value.get("questions")?.as_array()?.first()?.clone();
    first.get("question")?.as_str().map(str::to_owned)
}

/// What a reverse scan of a finished turn found, if the user is waiting on it.
struct FinishedSummary {
    end: Option<TurnEnd>,
    reply: Option<String>,
}

/// Inspect the completed turn (newest-first `recent`, bounded by `MAX_ITEMS_BACK`)
/// together with its recorded `turn_user_item` (and whether that initiator was
/// human). `last_body_id` is the highest `Tool`/`Thinking` item id (when those
/// kinds were skipped via `thread_items_of`) so a tool-only turn still prevents
/// matching an earlier turn's `TurnEnd`. Returns `None` when the user isn't
/// waiting on this turn.
fn summarize_finished_turn(
    turn_user_item: Option<(u64, bool)>,
    has_parent: bool,
    last_body_id: Option<u64>,
    recent: impl IntoIterator<Item = (u64, Item, bool)>,
) -> Option<FinishedSummary> {
    let mut saw_user = turn_user_item.is_some();
    let mut any_human_user = turn_user_item.is_some_and(|(_, is_human)| is_human);
    let turn_user_id = turn_user_item.map(|(id, _)| id);
    let mut end = None;
    let mut reply = None;
    let mut saw_body = false;

    for (id, item, is_human_sender) in recent {
        match item {
            Item::TurnEnd(turn) => {
                let body_after = saw_body || last_body_id.is_some_and(|b| b > id);
                if end.is_none() && !body_after {
                    end = Some(turn);
                } else {
                    // Reached the previous turn's boundary.
                    break;
                }
            }
            Item::Assistant((text, _)) => {
                saw_body = true;
                if reply.is_none() && !text.trim().is_empty() {
                    reply = Some(text);
                }
            }
            Item::User(_) => {
                saw_body = true;
                saw_user = true;
                if is_human_sender {
                    any_human_user = true;
                }
                if turn_user_id == Some(id) {
                    break;
                }
            }
            Item::Tool(_) | Item::Thinking(_) => saw_body = true,
            Item::Notice(_) => {}
        }
    }
    if (saw_user && !any_human_user) || (!saw_user && has_parent) {
        return None;
    }
    Some(FinishedSummary { end, reply })
}

/// A turn of `thread` ended: say so, if the user is waiting on it.
fn finished(thread: &str) {
    host::withdraw_notification(&needs_input_key(thread));
    let Some(info) = host::thread(thread) else {
        return;
    };
    // A background thread reports to its caller, not to the user.
    if info.background {
        return;
    }
    let is_human = |id| host::item_sender(thread, id).is_none_or(|s| s.is_user());
    let turn_user_item = host::thread_turns(thread)
        .turns
        .last()
        .and_then(|t| t.user_item)
        .map(|id| (id, is_human(id)));
    // Fetch only `TurnEnd`, `Assistant` and `User` items; check `Tool`/`Thinking`
    // keys (never their bodies!) so `saw_body` stays exact without copying giant
    // tool outputs across WIT.
    let (keys, last_body_id) = match host::thread_items_of(
        thread,
        &[ItemKind::TurnEnd, ItemKind::Assistant, ItemKind::User],
        &[],
    ) {
        Some(keys) => {
            let last_body =
                host::thread_items_of(thread, &[ItemKind::Tool, ItemKind::Thinking], &[])
                    .and_then(|body| body.last().map(|k| k.id));
            (keys, last_body)
        }
        None => (host::thread_items(thread), None),
    };
    let recent = keys.into_iter().rev().take(MAX_ITEMS_BACK).filter_map(|key| {
        let item = host::thread_item(thread, key.id)?;
        let human = matches!(item, Item::User(_)) && is_human(key.id);
        Some((key.id, item, human))
    });
    let Some(FinishedSummary { end, reply }) =
        summarize_finished_turn(turn_user_item, info.parent.is_some(), last_body_id, recent)
    else {
        return;
    };
    let title = thread_title(thread);
    let failed = end.as_ref().filter(|e| e.is_error);
    let (level, title, body) = match failed {
        Some(end) => (
            NotificationLevel::Error,
            format!("{title} stopped with an error"),
            end.message.clone().or(reply),
        ),
        None => (NotificationLevel::Success, format!("{title} finished"), reply),
    };
    send(&NotificationSpec {
        key: finished_key(thread),
        kind: "thread.finished".into(),
        level,
        title,
        body: body.map(|b| first_paragraph(&b)),
        open: Some(format!("thread:{thread}")),
        ..Default::default()
    });
}

/// The first paragraph of a reply, as plain as it comes.
fn first_paragraph(text: &str) -> String {
    let para = text.trim().split("\n\n").next().unwrap_or_default();
    clip(&para.replace('\n', " "), MAX_BODY)
}

impl Plugin for Notifications {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Notifications")
            .description(
                "Toasts for notifications, and the app's own: a thread needs you, or finished",
            )
            .panel(TOASTS, "Notifications")
            .panel(history::PANEL, "Notification history")
            .panel_scope(history::PANEL, PanelScope::App)
            .panel_icon(history::PANEL, "bell")
            .command("history", "Notification history", Some("cmd-shift-h"))
            .command("open-newest", "Open the newest notification", Some("cmd-shift-j"))
            .command("dismiss-all", "Dismiss all notifications", Some("cmd-shift-x"));
        for (name, title, defaults) in history::KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        host::set_toast_panel(Some(TOASTS));
        // The toasts and History draw the list (`notifications`); History
        // shows its keys (`keybindings`) and its selection only while it
        // has focus (`views`). Turns starting and ending and prompts
        // appearing (`threads`, every thread) send the thread
        // notifications; a turn's reply is read when it ends, so not
        // `thread-items`. A paired computer's toast names it, as Settings
        // calls it (`settings`).
        interests::subscribe(&[
            Interest::all(Topic::Notifications),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Views),
            Interest::all(Topic::Threads),
            Interest::all(Topic::Settings),
        ]);
        self.history = history::History::load();
        if let Some(previous) = previous {
            self.faded = previous.split(',').filter_map(|id| id.parse().ok()).collect();
            // Toasts timed before the reload fade now rather than never.
            self.timed = host::notifications().iter().map(|n| n.id).collect();
            self.faded.extend(host::notifications().iter().filter(|n| fades(n)).map(|n| n.id));
        }
        // Prompts already waiting (the app restarted, or this loaded late).
        for thread in host::threads().iter().filter(|t| t.needs_input) {
            let keys = host::thread_items_of(&thread.id, &[ItemKind::Tool], &[])
                .unwrap_or_else(|| host::thread_items(&thread.id));
            let pending =
                keys.iter().rev().find_map(|key| match host::thread_item(&thread.id, key.id) {
                    Some(Item::Tool(tool))
                        if tool.permission == PermissionState::Pending
                            || is_open_question(&tool) =>
                    {
                        Some((key.id, tool.name == "AskUserQuestion"))
                    }
                    _ => None,
                });
            if let Some((item, question)) = pending {
                needs_input(&thread.id, item, question);
            } else {
                self.unconfirmed_changed(&thread.id, true);
            }
        }
        self.sync();
    }

    fn save_state(&self) -> Option<String> {
        Some(self.faded.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            TOASTS => self.render_toasts(),
            history::PANEL => {
                let toasts: Vec<u64> =
                    self.toasts(&host::notifications()).iter().map(|n| n.id).collect();
                self.history.render(view, &toasts)
            }
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Action(a) => {
                let (name, arg) = a.split_once(':').unwrap_or((a.as_str(), ""));
                match name {
                    "open" => {
                        if let Ok(id) = arg.parse() {
                            self.history.mark_read(id);
                            host::activate_notification(id, None);
                        }
                    }
                    "dismiss" => {
                        if let Ok(id) = arg.parse() {
                            self.history.mark_read(id);
                            host::dismiss_notification(id);
                        }
                    }
                    "act" => {
                        if let Some((id, act)) = arg.split_once(':')
                            && let Ok(id) = id.parse()
                        {
                            self.history.mark_read(id);
                            host::activate_notification(id, Some(act));
                        }
                    }
                    "stack" => self.hover(arg == "in"),
                    _ => {
                        self.history.action(view, name, arg);
                    }
                }
            }
            UiEvent::Timer(token) => {
                if self.history.timer(&token) {
                    return;
                }
                if let Some(id) = token.strip_prefix("fade:").and_then(|id| id.parse().ok()) {
                    self.fade(id);
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                self.history.key(view, &input, &key);
            }
            UiEvent::Command(name) => {
                let toasts = self.toasts(&host::notifications());
                match name.as_str() {
                    "open-newest" => {
                        if let Some(n) = toasts.last() {
                            self.history.mark_read(n.id);
                            host::activate_notification(n.id, None);
                        }
                    }
                    "dismiss-all" => {
                        for n in &toasts {
                            self.history.mark_read(n.id);
                            host::dismiss_notification(n.id);
                        }
                    }
                    "history" => {
                        let reference = format!("panel:{ID}/{}", history::PANEL);
                        if shown(&reference) {
                            host::close(&reference);
                        } else {
                            host::open(&reference, Placement::Auto);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::NotificationsChanged => self.sync(),
            HostEvent::KeybindingsChanged => {
                self.history.keybindings_changed();
                host::request_render();
            }
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => {
                self.history.views_changed();
            }
            HostEvent::ThreadInput(input) if input.pending => {
                needs_input(&input.thread, input.item, input.question)
            }
            HostEvent::ThreadInput(input) => {
                // `needs_input` also covers a message that may have been
                // delivered, which has its own alert: only another prompt
                // keeps this one.
                if !host::thread(&input.thread)
                    .is_some_and(|t| t.needs_input && !has_unconfirmed(&input.thread))
                {
                    host::withdraw_notification(&needs_input_key(&input.thread));
                }
            }
            HostEvent::TurnStarted(thread) => host::withdraw_notification(&finished_key(&thread)),
            HostEvent::TurnFinished(thread) => finished(&thread),
            HostEvent::ThreadStatusChanged(ev) => {
                self.unconfirmed_changed(&ev.thread, ev.needs_input);
                let key = finished_key(&ev.thread);
                if host::thread(&ev.thread).is_some_and(|t| t.background)
                    && host::notifications().iter().any(|n| n.source == ID && n.key == key)
                {
                    host::withdraw_notification(&key);
                }
            }
            HostEvent::ThreadDeleted(thread) => {
                self.unconfirmed.remove(&thread);
                host::withdraw_notification(&needs_input_key(&thread));
                host::withdraw_notification(&needs_decision_key(&thread));
                host::withdraw_notification(&finished_key(&thread));
            }
            _ => {}
        }
    }
}

/// An AskUserQuestion not yet answered.
fn is_open_question(tool: &ToolItem) -> bool {
    tool.name == "AskUserQuestion" && tool.answers.is_none() && tool.output.is_none()
}

export_plugin!(Notifications);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_keeps_short_text_and_cuts_long_text_on_a_char() {
        assert_eq!(clip("  hi  ", 10), "hi");
        assert_eq!(clip("héllo wörld", 5), "héllo…");
    }

    #[test]
    fn first_paragraph_joins_its_lines() {
        assert_eq!(first_paragraph("Done.\nAll tests pass.\n\nDetails…"), "Done. All tests pass.");
    }

    #[test]
    fn first_question_reads_ask_user_questions_input() {
        let input =
            r#"{"questions":[{"question":"Which one?","options":[]},{"question":"Second"}]}"#;
        assert_eq!(first_question(input).as_deref(), Some("Which one?"));
        assert_eq!(first_question("{}"), None);
    }

    #[test]
    fn finished_turn_attribution_respects_turn_boundaries_peer_messages_and_long_turns() {
        let user = |id, human| (id, Item::User(("hi".into(), Vec::new())), human);
        let reply = |id, text: &str| (id, Item::Assistant((text.into(), false)), false);
        let end = |id| {
            (
                id,
                Item::TurnEnd(TurnEnd {
                    subtype: "success".into(),
                    cost: Some(0.),
                    duration_ms: Some(0),
                    output_tokens: None,
                    is_error: false,
                    message: None,
                }),
                false,
            )
        };

        // Mid-turn peer message does not suppress a human-started turn.
        let summary = summarize_finished_turn(
            Some((1, true)),
            false,
            None,
            [end(4), reply(3, "Done"), user(2, false), user(1, true)],
        )
        .unwrap();
        assert_eq!(summary.reply.as_deref(), Some("Done"));

        // Human mid-turn steer notifies even when a peer started the turn.
        let summary = summarize_finished_turn(
            Some((1, false)),
            true,
            None,
            [end(4), reply(3, "Updated"), user(2, true), user(1, false)],
        )
        .unwrap();
        assert_eq!(summary.reply.as_deref(), Some("Updated"));

        // Long turn (> MAX_ITEMS_BACK): initiator isn't in `recent`, still notifies via `turn_user_item`.
        let summary =
            summarize_finished_turn(Some((1, true)), true, None, [end(500), reply(499, "All set")])
                .unwrap();
        assert_eq!(summary.reply.as_deref(), Some("All set"));

        // Untracked peer turn with no trailing TurnEnd/Assistant must stop at
        // Turn 1's TurnEnd rather than leaking Turn 1's human message & reply.
        let leaked = summarize_finished_turn(
            None,
            false,
            None,
            [user(4, false), end(3), reply(2, "Old reply"), user(1, true)],
        );
        assert!(leaked.is_none());

        // Tool-only turn without TurnEnd: `last_body_id` (> previous TurnEnd)
        // prevents matching Turn 1's TurnEnd without fetching any Tool item.
        let tool_only_aborted = summarize_finished_turn(
            None,
            false,
            Some(5),
            [end(3), reply(2, "Old reply"), user(1, true)],
        )
        .unwrap();
        assert!(tool_only_aborted.end.is_none());
        assert!(tool_only_aborted.reply.is_none());

        // Tool-only turn WITH TurnEnd: `last_body_id` (< TurnEnd) still captures
        // this turn's TurnEnd without fetching any Tool item.
        let tool_only_done = summarize_finished_turn(
            Some((4, true)),
            false,
            Some(5),
            [end(6), user(4, true), end(3), reply(2, "Old reply"), user(1, true)],
        )
        .unwrap();
        assert!(tool_only_done.end.is_some());
        assert!(tool_only_done.reply.is_none());
    }
}
