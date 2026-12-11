//! The History panel: every notification this plugin has seen, newest
//! first, so a toast that faded or was withdrawn isn't lost.
//!
//! The host forgets a notification once it's withdrawn, dismissed or
//! clicked, so the list is kept here, from what `host::notifications`
//! shows each time it changes, and saved with `host::kv_set` (the newest
//! [`MAX_KEPT`]). An entry is unread until the user clicks or dismisses it
//! (as a toast or here) or marks them all read.

use hal_sdk::{panes::Panes, *};

/// The panel's name.
pub const PANEL: &str = "history";
/// `host::kv_*`: the saved list.
const KV: &str = "history";
const MAX_KEPT: usize = 200;
/// The scrolling list, for `scroll_to_child`.
const ROWS: &str = "history-rows";

fn rows_id(pane_key: &str) -> String {
    format!("{ROWS}:{pane_key}")
}
/// The longest body a row shows.
const MAX_BODY: usize = 300;
/// The timer that draws the ages again.
const AGES_TIMER: &str = "history-ages";

/// The panel's keys while it has the keyboard: (name, title, defaults).
pub const KEYS: [(&str, &str, &[&str]); 6] = [
    ("history-next", "Notifications: Next", &["down", "j"]),
    ("history-prev", "Notifications: Previous", &["up", "k"]),
    ("history-open", "Notifications: Open", &["enter"]),
    ("history-remove", "Notifications: Remove from history", &["d", "backspace"]),
    ("history-read", "Notifications: Mark all read", &["m"]),
    ("history-clear", "Notifications: Clear history", &["shift-backspace"]),
];

#[derive(Clone, Default)]
pub struct Entry {
    pub id: u64,
    source: String,
    source_name: String,
    kind: String,
    /// "info", "success", "warning" or "error".
    level: String,
    title: String,
    body: String,
    /// What a click opens; empty for nothing.
    open: String,
    /// When it was sent (unix milliseconds).
    at: u64,
    /// Gone from the host's list (withdrawn, dismissed or clicked).
    closed: bool,
    read: bool,
}

persist!(Entry { id, source, source_name, kind, level, title, body, open, at, closed, read });

/// Who posts about other computers' threads (the host's remote client).
const REMOTE_SOURCE: &str = "hal.remote";

impl Entry {
    /// About another computer: posted by the remote client, or opening one
    /// of its threads.
    fn is_remote(&self) -> bool {
        self.source == REMOTE_SOURCE
            || self.open.strip_prefix("thread:").is_some_and(hal_sdk::is_remote)
            || hal_sdk::is_remote(&self.open)
    }
}

/// Per-pane selection state for Notification history, keyed by layout slot.
#[derive(Default)]
struct PaneUi {
    selected: Option<u64>,
}

#[derive(Default)]
pub struct History {
    /// Oldest first.
    entries: Vec<Entry>,
    /// Per-pane selection, keyed by layout slot.
    panes: Panes<PaneUi>,
    /// The keys bound to [`KEYS`] now, once asked.
    keys: keys::ViewKeys,
    /// The timer set to draw the ages ("4m") again, by token.
    ages_timer: Option<String>,
}

impl History {
    /// A timer fired: whether it was the ages timer. Rendering after this
    /// sets the next one; one set before a reload is left to lapse.
    pub fn timer(&mut self, token: &str) -> bool {
        if !token.starts_with(AGES_TIMER) {
            return false;
        }
        if self.ages_timer.as_deref() == Some(token) {
            self.ages_timer = None;
        }
        true
    }

    pub fn load() -> Self {
        let entries = host::kv_get(KV)
            .and_then(|saved| util::restore::<Vec<Entry>>(Some(saved)))
            .unwrap_or_default();
        History { entries, ..History::default() }
    }

    /// Save the list, without what's about another computer: its alerts
    /// (a thread's title, the start of a reply) stay in memory only, as
    /// everything remote does.
    fn save(&self) {
        let kept: Vec<Entry> = self.entries.iter().filter(|e| !e.is_remote()).cloned().collect();
        host::kv_set(KV, util::save(&kept).as_deref());
    }

    /// Bring the list up to date with the host's: add new notifications,
    /// close the ones that are gone. Returns whether any local (persisted)
    /// entry changed.
    fn record_entries(&mut self, live: &[Notification]) -> bool {
        let mut local_changed = false;
        for n in live {
            if !self.entries.iter().any(|e| e.id == n.id) {
                let item = entry(n);
                if !item.is_remote() {
                    local_changed = true;
                }
                self.entries.push(item);
            }
        }
        for e in self.entries.iter_mut().filter(|e| !e.closed) {
            if !live.iter().any(|n| n.id == e.id) {
                e.closed = true;
                if !e.is_remote() {
                    local_changed = true;
                }
            }
        }
        if self.entries.len() > MAX_KEPT {
            let excess = self.entries.len() - MAX_KEPT;
            if self.entries[..excess].iter().any(|e| !e.is_remote()) {
                local_changed = true;
            }
            self.entries.drain(..excess);
        }
        local_changed
    }

    /// Bring the list up to date with the host's: add new notifications,
    /// close the ones that are gone.
    pub fn record(&mut self, live: &[Notification]) {
        if self.record_entries(live) {
            self.save();
        }
    }

    /// The user handled notification `id` (clicked or dismissed it).
    pub fn mark_read(&mut self, id: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id && !e.read) {
            e.read = true;
            if !e.is_remote() {
                self.save();
            }
        }
    }

    pub fn unread(&self) -> usize {
        self.entries.iter().filter(|e| !e.read).count()
    }

    pub fn keybindings_changed(&mut self) {
        self.keys.invalidate();
    }

    pub fn views_changed(&mut self) {
        self.panes.sync(super::ID);
    }

    /// The entries newest first, as the panel lists them.
    fn newest_first(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().rev()
    }

    /// Open entry `id`: still live, it's as if its toast were clicked;
    /// otherwise what it's about is shown, if anything.
    fn open(&mut self, view: Option<u64>, id: u64) {
        let Some(e) = self.entries.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        if let Some(view) = view {
            self.panes.get_or_default(view).selected = Some(id);
        }
        self.mark_read(id);
        if !e.closed {
            host::activate_notification(id, None);
        } else if !e.open.is_empty() {
            host::open(&e.open, Placement::Auto);
        }
    }

    fn remove(&mut self, id: u64) {
        let Some(at) = self.entries.iter().position(|e| e.id == id) else {
            return;
        };
        if !self.entries[at].closed {
            host::dismiss_notification(id);
        }
        // Select the next row down (an older entry), else the one above.
        let below = at.checked_sub(1).and_then(|i| self.entries.get(i)).map(|e| e.id);
        let above = self.entries.get(at + 1).map(|e| e.id);
        self.entries.remove(at);
        let next = below.or(above);
        for pane in self.panes.values_mut() {
            if pane.selected == Some(id) {
                pane.selected = next;
            }
        }
        self.save();
    }

    fn mark_all_read(&mut self) {
        for e in &mut self.entries {
            e.read = true;
        }
        self.save();
    }

    fn clear(&mut self) {
        // Only the history: live notifications stay (they'd come back anyway).
        self.entries.retain(|e| !e.closed);
        for e in &mut self.entries {
            e.read = true;
        }
        for pane in self.panes.values_mut() {
            pane.selected = None;
        }
        self.save();
    }

    /// Move the selection `step` rows down the panel (towards older ones).
    fn step(&mut self, view: u64, step: isize) {
        let ids: Vec<u64> = self.newest_first().map(|e| e.id).collect();
        if ids.is_empty() {
            return;
        }
        let selected = self.panes.get(view).and_then(|p| p.selected);
        let here = selected.and_then(|id| ids.iter().position(|&i| i == id));
        let next = match here {
            None => 0,
            Some(ix) => ix.saturating_add_signed(step).min(ids.len() - 1),
        };
        self.panes.get_or_default(view).selected = Some(ids[next]);
        let key = self.panes.key(view);
        host::scroll_to_child(&rows_id(&key), u32::try_from(next).unwrap_or(u32::MAX));
    }

    /// The selected entry in `view`, or the newest.
    fn current(&self, view: u64) -> Option<u64> {
        self.panes
            .get(view)
            .and_then(|p| p.selected)
            .filter(|id| self.entries.iter().any(|e| e.id == *id))
            .or_else(|| self.newest_first().next().map(|e| e.id))
    }

    /// An action from the panel ("history-open:<id>", …); whether it was one.
    pub fn action(&mut self, view: Option<&ViewInfo>, name: &str, arg: &str) -> bool {
        if let Some(view) = view {
            self.panes.learn(view.id);
        }
        let id = arg.parse::<u64>().ok();
        match (name, id) {
            ("history-focus", Some(view)) => host::focus_view_itself(view),
            ("history-open", Some(id)) => self.open(view.map(|v| v.id), id),
            ("history-remove", Some(id)) => self.remove(id),
            ("history-read", _) => self.mark_all_read(),
            ("history-clear", _) => self.clear(),
            _ => return false,
        }
        true
    }

    /// A key pressed while the panel has the keyboard.
    pub fn key(&mut self, view: Option<&ViewInfo>, input: &InputState, key: &str) {
        let Some(view) = view else { return };
        self.panes.learn(view.id);
        let Some(name) = self.keys.resolve(&KEYS, input, key) else {
            return;
        };
        match name {
            "history-next" => self.step(view.id, 1),
            "history-prev" => self.step(view.id, -1),
            "history-open" => {
                if let Some(id) = self.current(view.id) {
                    self.open(Some(view.id), id);
                }
            }
            "history-remove" => {
                if let Some(id) = self.current(view.id) {
                    self.remove(id);
                }
            }
            "history-read" => self.mark_all_read(),
            "history-clear" => self.clear(),
            _ => {}
        }
    }

    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }

    /// The panel. `toasts`: the notifications whose toasts are up now.
    pub fn render(&mut self, view: &ViewInfo, toasts: &[u64]) -> El {
        self.sync_keys();
        self.panes.learn(view.id);
        let key = self.panes.key(view.id);
        // Ages count in minutes: draw them again once a minute while the
        // panel is drawn. Nothing else does while the list is quiet.
        if self.ages_timer.is_none() {
            let token = timer_token(AGES_TIMER);
            host::set_timer(60_000, &token);
            self.ages_timer = Some(token);
        }
        let now_ms = host::now().saturating_mul(1000);
        let focused = host::focused_view() == Some(view.id);
        // The selection shows only while the panel has the keyboard.
        let selected = self.current(view.id).filter(|_| focused);
        let unread = self.unread();
        let rows: Vec<El> = self
            .newest_first()
            .map(|e| row(e, Some(e.id) == selected, toasts.contains(&e.id), now_ms))
            .collect();
        let header = div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(14.)
            .py(10.)
            .border_b(1.)
            .border_color("border")
            .child(text("Notifications").text_sm().semibold())
            .when(unread > 0, |d| {
                d.child(
                    text(format!("{unread} unread"))
                        .text_xs()
                        .text_color("accent")
                        .px(6.)
                        .py(1.)
                        .rounded_full()
                        .bg("accent-soft"),
                )
            })
            .child(div().flex_1())
            .when(unread > 0, |d| d.child(ghost_button("Mark all read").on_click("history-read")))
            .when(!self.entries.is_empty(), |d| {
                d.child(ghost_button("Clear").on_click("history-clear"))
            });
        let body = if rows.is_empty() {
            div()
                .p(24.)
                .flex_col()
                .items_center()
                .gap(6.)
                .child(text("No notifications yet.").text_sm().text_color("text-muted"))
                .child(
                    text("Toasts land here too, so one that faded isn't lost.")
                        .text_xs()
                        .text_color("text-faint"),
                )
        } else {
            div().flex_col().gap(8.).p(10.).children(rows)
        };
        let hint_bar = keys::hint_bar(focused, || {
            let label = keys::pretty;
            [
                (format!("{}{}", label("history-prev"), label("history-next")), "select"),
                (label("history-open"), "open"),
                (label("history-remove"), "remove"),
                (label("history-read"), "mark read"),
                (label("history-clear"), "clear"),
            ]
        });
        div()
            .size_full()
            .flex_col()
            .on_click(action("history-focus", view.id))
            .child(header)
            .child(div().id(rows_id(&key)).flex_1().min_h(0.).scroll_y().flex_col().child(body))
            .child(hint_bar)
    }
}

fn entry(n: &Notification) -> Entry {
    let level = match n.level {
        NotificationLevel::Info => "info",
        NotificationLevel::Success => "success",
        NotificationLevel::Warning => "warning",
        NotificationLevel::Error => "error",
    };
    Entry {
        id: n.id,
        source: n.source.clone(),
        source_name: n.source_name.clone(),
        kind: n.kind.clone(),
        level: level.into(),
        title: n.title.clone(),
        body: n.body.clone().unwrap_or_default(),
        open: n.open.clone().unwrap_or_default(),
        at: n.at,
        closed: false,
        // Sent about what the user was looking at: they've seen it.
        read: n.quiet,
    }
}

fn row(e: &Entry, selected: bool, toast: bool, now_ms: u64) -> El {
    let (glyph, color) = match e.level.as_str() {
        "success" => ("check", "success"),
        "warning" => ("alert", "warning"),
        "error" => ("alert", "danger"),
        _ => ("info", "accent"),
    };
    let age = util::short_age(now_ms.saturating_sub(e.at) / 1000);
    let mut meta = vec![e.source_name.clone(), age];
    if toast {
        meta.push("toast up".into());
    }
    // One card per entry: the icon, then the title (wrapped, like the
    // toast's), who and when below it, and the body on one line below that.
    div()
        .id(format!("entry-{}", e.id))
        .px(10.)
        .py(7.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color(if selected { "accent" } else { "border" })
        .flex_row()
        .items_start()
        .gap(8.)
        .cursor_pointer()
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("history-open", e.id))
        .tooltip(if e.open.is_empty() { &e.kind } else { &e.open })
        .child(super::on_first_line(icon(glyph).size(13.).text_color(color).flex_none()))
        .child(
            div()
                .flex_1()
                .min_w(0.)
                .flex_col()
                .gap(1.)
                .child(
                    div()
                        .flex_row()
                        .items_start()
                        .gap(6.)
                        .child(
                            text(e.title.clone())
                                .flex_1()
                                .min_w(0.)
                                .text_sm()
                                .line_height(super::TITLE_LINE_HEIGHT)
                                .line_clamp(super::MAX_TITLE_LINES)
                                .when(!e.read, |t| t.semibold())
                                .text_color(if e.read { "text-muted" } else { "text" }),
                        )
                        .when(!e.read, |d| {
                            d.child(super::on_first_line(
                                div().flex_none().w(6.).h(6.).rounded_full().bg("accent"),
                            ))
                        })
                        .child(super::on_first_line(
                            div()
                                .flex_none()
                                .p(2.)
                                .rounded(4.)
                                .text_color("text-faint")
                                .hover(|s| s.bg("surface-raised").text_color("text"))
                                .tooltip("Remove from history")
                                .on_click(action("history-remove", e.id))
                                .child(icon("x").size(11.)),
                        )),
                )
                .child(text(meta.join(" · ")).truncate().text_xs().text_color("text-faint"))
                .when(!e.body.is_empty(), |d| {
                    d.child(
                        text(super::clip(&e.body, MAX_BODY))
                            .text_xs()
                            .truncate()
                            .text_color("text-muted"),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_about_other_computers_are_never_saved() {
        let entry = |source: &str, open: &str| Entry {
            source: source.into(),
            open: open.into(),
            title: "Fix the build".into(),
            ..Entry::default()
        };
        assert!(entry("hal.remote", "thread:remote:s1:t1").is_remote());
        assert!(entry("hal.remote", "").is_remote());
        assert!(entry("user.other", "thread:remote:s1:t1").is_remote());
        assert!(!entry("hal.notifications", "thread:5d2c").is_remote());
        assert!(!entry("hal.changes", "").is_remote());
    }

    #[test]
    fn remote_only_updates_skip_persisted_save() {
        let notif = |id: u64, source: &str, open: Option<&str>| Notification {
            id,
            source: source.into(),
            source_name: String::new(),
            key: format!("k:{id}"),
            kind: "thread.finished".into(),
            level: NotificationLevel::Success,
            title: "Done".into(),
            body: None,
            open: open.map(str::to_owned),
            sticky: false,
            quiet: false,
            at: 1000,
            actions: Vec::new(),
        };

        let mut history = History::default();
        let remote = notif(1, REMOTE_SOURCE, Some("thread:remote:s1:t1"));
        // Adding and closing a remote notification triggers 0 persisted saves.
        assert!(!history.record_entries(std::slice::from_ref(&remote)));
        assert_eq!(history.entries.len(), 1);
        assert!(!history.record_entries(&[]));
        assert!(history.entries[0].closed);

        // Adding and closing a local notification DOES trigger a save.
        let local = notif(2, "hal.notifications", Some("thread:t1"));
        assert!(history.record_entries(std::slice::from_ref(&local)));
        assert!(!history.record_entries(std::slice::from_ref(&local)));
        assert!(history.record_entries(&[]));
    }
}
