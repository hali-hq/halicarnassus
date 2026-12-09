//! Notifications: what plugins (`host::notify`) and `hal notify` tell the
//! user. The host keeps the list (replacing by key, withdrawing, dismissing,
//! routing clicks back to the sender); a plugin draws them, in the panel it
//! names with `set-toast-panel`, which `Root` mounts in the window's
//! bottom-right corner.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{App, Global};

use super::{registry, runtime::t};

/// The most notifications kept: the oldest go first.
const MAX_KEPT: usize = 100;

/// How many notifications one sender may send in [`RATE_WINDOW`].
const RATE_LIMIT: usize = 20;
const RATE_WINDOW: Duration = Duration::from_secs(10);

/// The longest title, body, key or kind kept (in chars), and the most
/// actions: senders are untrusted, and every toast render copies the list.
const MAX_TITLE: usize = 300;
const MAX_BODY: usize = 4000;
const MAX_KEY: usize = 200;
const MAX_ACTIONS: usize = 5;

/// The source of `hal notify`'s notifications.
pub const HAL: &str = "hal";

/// The notifications not yet withdrawn, dismissed or clicked, and who draws
/// them.
#[derive(Default)]
pub struct Notifications {
    /// Oldest first.
    items: Vec<t::Notification>,
    /// The panel that draws them ("<plugin-id>/<panel>"), if a plugin asked.
    toast_panel: Option<String>,
}

impl Global for Notifications {}

impl Notifications {
    pub fn items(&self) -> &[t::Notification] {
        &self.items
    }

    /// The panel drawing toasts, as "<plugin-id>/<panel>".
    pub fn toast_panel(&self) -> Option<&str> {
        self.toast_panel.as_deref()
    }

    /// Whether `panel` ("<plugin-id>/<panel>") draws the toasts, so isn't
    /// offered to panes.
    pub fn is_toast_panel(&self, panel: &str) -> bool {
        self.toast_panel.as_deref() == Some(panel)
    }

    /// Add `spec` from `source` as notification `id`, replacing the
    /// source's notification with the same key.
    fn add(
        &mut self,
        id: u64,
        source: &str,
        source_name: &str,
        spec: t::NotificationSpec,
        quiet: bool,
    ) {
        // Cut the same way `withdraw` cuts it, so they still match.
        let key = clip(&spec.key, MAX_KEY);
        if !key.is_empty() {
            self.items.retain(|n| !(n.source == source && n.key == key));
        }
        let mut actions = spec.actions;
        actions.truncate(MAX_ACTIONS);
        for action in &mut actions {
            action.label = clip(&action.label, MAX_KEY);
        }
        self.items.push(t::Notification {
            id,
            source: source.to_owned(),
            source_name: source_name.to_owned(),
            key,
            kind: clip(&spec.kind, MAX_KEY),
            level: spec.level,
            title: clip(&spec.title, MAX_TITLE),
            body: spec.body.map(|b| clip(&b, MAX_BODY)),
            open: spec.open,
            actions,
            sticky: spec.sticky,
            at: now_ms(),
            quiet,
        });
        if self.items.len() > MAX_KEPT {
            let excess = self.items.len() - MAX_KEPT;
            self.items.drain(..excess);
        }
    }

    /// Remove `source`'s notification with `key`; whether there was one.
    fn withdraw(&mut self, source: &str, key: &str) -> bool {
        let key = clip(key, MAX_KEY);
        let before = self.items.len();
        self.items.retain(|n| !(n.source == source && n.key == key));
        self.items.len() != before
    }

    /// Remove notification `id`, returning it.
    fn take(&mut self, id: u64) -> Option<t::Notification> {
        let at = self.items.iter().position(|n| n.id == id)?;
        Some(self.items.remove(at))
    }
}

/// When a sender sent its latest notifications, to hold it to
/// [`RATE_LIMIT`] per [`RATE_WINDOW`]. Each plugin instance keeps its own
/// (`HostState`); `hal notify` shares one.
#[derive(Default)]
pub struct RateLimit(VecDeque<Instant>);

impl RateLimit {
    /// Count a notification sent now, unless too many went out lately.
    pub fn admit(&mut self, now: Instant) -> Result<(), String> {
        while self.0.front().is_some_and(|&at| now.duration_since(at) >= RATE_WINDOW) {
            self.0.pop_front();
        }
        if self.0.len() >= RATE_LIMIT {
            return Err(format!(
                "Too many notifications: at most {RATE_LIMIT} in {} seconds.",
                RATE_WINDOW.as_secs()
            ));
        }
        self.0.push_back(now);
        Ok(())
    }
}

/// `hal notify`'s rate limit, shared by every caller.
#[derive(Default)]
struct HalRateLimit(RateLimit);

impl Global for HalRateLimit {}

/// A new notification's id. Handed out when a plugin calls `notify`, which
/// returns it at once; the notification itself is added once the call is
/// over (an effect).
///
/// Ids count up from the time the app started (unix milliseconds), not
/// from 1, so they don't repeat across restarts: plugins keep them (the
/// notifications plugin's history does), and a new notification that
/// reused a saved id would pass for one already seen.
pub fn next_id() -> u64 {
    static NEXT: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(now_ms().max(1)));
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `hal notify`: like a plugin's `notify`, from the "hal" source.
pub fn notify_from_hal(spec: t::NotificationSpec, cx: &mut App) -> Result<u64, String> {
    cx.default_global::<HalRateLimit>().0.admit(Instant::now())?;
    let id = next_id();
    notify(id, HAL, HAL, spec, cx);
    Ok(id)
}

/// Add notification `id` (already rate-limited) and tell plugins.
pub fn notify(id: u64, source: &str, source_name: &str, spec: t::NotificationSpec, cx: &mut App) {
    let quiet = spec.open.as_deref().is_some_and(|r| looking_at(r, cx));
    cx.default_global::<Notifications>().add(id, source, source_name, spec, quiet);
    changed(cx);
}

pub fn withdraw(source: &str, key: &str, cx: &mut App) {
    if cx.default_global::<Notifications>().withdraw(source, key) {
        changed(cx);
    }
}

pub fn dismiss(id: u64, cx: &mut App) {
    if let Some(notification) = cx.default_global::<Notifications>().take(id) {
        if notification.source == HAL {
            super::held::dismissed(&notification.key, cx);
        }
        // A paired computer's: dismissed there too.
        crate::computers::approvals::acted(&notification.source, &notification.key, None, cx);
        changed(cx);
    }
}

/// The user clicked notification `id` (`action`: none) or one of its
/// actions: remove it, open what it's about, and tell its sender.
pub fn activate(id: u64, action: Option<String>, cx: &mut App) {
    #[cfg(test)]
    super::drive::probe::saw("activate-notification");
    let Some(notification) = cx.default_global::<Notifications>().take(id) else {
        return;
    };
    changed(cx);
    if action.is_none()
        && let Some(reference) = notification.open.clone()
    {
        open(reference, &notification.source, cx);
    }
    // A paired computer's: its buttons act there, on its own notification.
    if crate::computers::approvals::acted(
        &notification.source,
        &notification.key,
        action.clone(),
        cx,
    ) {
        return;
    }
    // Whoever's click this is (see `drive::for_plugin`) goes with it.
    let principal = super::drive::for_plugin();
    if notification.source == HAL {
        // The app's own: a window a thread asked for, the update toast's buttons.
        let (key, action) = (notification.key, action);
        cx.defer(move |cx| {
            super::drive::as_plugin(principal, || {
                if super::held::activated(&key, action.as_deref(), cx) {
                    return;
                }
                // Installing an update (and restarting) is the user's call:
                // not another plugin's, through its `activate-notification`,
                // nor `hal` input's.
                if crate::processes::grants::builtins_withheld() {
                    log!(
                        "[notifications] {} can't act on the app's update notification (install, \
                         restart): only the user can, from the app's own toasts. Nothing tells a \
                         click in another plugin's toast panel from a call it makes itself.",
                        super::drive::who_asks()
                    );
                    return;
                }
                crate::updater::activated(&key, action.as_deref(), cx);
            });
        });
        return;
    }
    if registry::instance(&notification.source, cx).is_some() {
        let event = t::UiEvent::NotificationActivated(t::NotificationActivation {
            id,
            key: notification.key,
            action,
        });
        // Not from inside the effects of the call that asked: the sender
        // may be the plugin that drew the click. Still for whoever asked.
        cx.defer(move |cx| {
            super::drive::as_plugin(principal, || {
                registry::dispatch(&notification.source, None, event, cx);
            });
        });
    }
}

/// Show `reference` as `hal open` would: a web page like a clicked link,
/// anything else where the layout puts it.
fn open(reference: String, from: &str, cx: &mut App) {
    if reference.starts_with("https:") || reference.starts_with("http:") {
        registry::open_link(&reference, cx);
    } else {
        registry::open(reference, t::Placement::Auto, from, cx);
    }
}

/// `set-toast-panel`: `plugin`'s `panel` draws the toasts (`None`: stop
/// using `plugin`'s). The latest plugin to ask wins.
pub fn set_toast_panel(plugin: &str, panel: Option<String>, cx: &mut App) {
    match panel {
        Some(panel) => {
            cx.default_global::<Notifications>().toast_panel = Some(format!("{plugin}/{panel}"))
        }
        None => forget(plugin, cx),
    }
}

/// `plugin` reloaded or went away: its toast panel is no longer set.
pub fn forget(plugin: &str, cx: &mut App) {
    let Some(notifications) = cx.try_global::<Notifications>() else {
        return;
    };
    let owns = notifications
        .toast_panel
        .as_deref()
        .and_then(registry::split_qualified)
        .is_some_and(|(owner, _)| owner == plugin);
    if owns {
        cx.global_mut::<Notifications>().toast_panel = None;
    }
}

fn changed(cx: &mut App) {
    // Not from inside a plugin's call: the plugins being told may be the
    // one that sent it.
    cx.defer(|cx| registry::broadcast(t::HostEvent::NotificationsChanged, cx));
}

/// Whether the user is looking at `reference` now: it's on screen and the
/// window has the focus.
fn looking_at(reference: &str, cx: &App) -> bool {
    let focused = cx.active_window().is_some() || crate::dev::assume_focused();
    focused
        && cx
            .try_global::<super::screen::Screen>()
            .is_some_and(|s| s.views.iter().any(|v| v.reference == reference))
}

/// At most `max` chars of `text`.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text.get(..end).unwrap_or(text).to_owned(),
        None => text.to_owned(),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `hal notifications`: one line each, oldest first.
pub fn describe(cx: &App) -> String {
    let Some(notifications) = cx.try_global::<Notifications>() else {
        return "No notifications.".into();
    };
    if notifications.items.is_empty() {
        return "No notifications.".into();
    }
    notifications
        .items
        .iter()
        .map(|n| {
            let mut line = format!("{}  {}  {}  {}", n.id, level_name(n.level), n.source, n.title);
            if let Some(body) = &n.body {
                let _ = write!(line, " — {body}");
            }
            let mut tags = Vec::new();
            if !n.kind.is_empty() {
                tags.push(format!("kind {}", n.kind));
            }
            if !n.key.is_empty() {
                tags.push(format!("key {}", n.key));
            }
            if let Some(open) = &n.open {
                tags.push(format!("opens {open}"));
            }
            if n.sticky {
                tags.push("sticky".into());
            }
            if n.quiet {
                tags.push("quiet".into());
            }
            if !tags.is_empty() {
                let _ = write!(line, "  [{}]", tags.join(", "));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn level_name(level: t::NotificationLevel) -> &'static str {
    match level {
        t::NotificationLevel::Info => "info",
        t::NotificationLevel::Success => "success",
        t::NotificationLevel::Warning => "warning",
        t::NotificationLevel::Error => "error",
    }
}

pub fn parse_level(name: &str) -> Option<t::NotificationLevel> {
    Some(match name {
        "info" => t::NotificationLevel::Info,
        "success" => t::NotificationLevel::Success,
        "warning" => t::NotificationLevel::Warning,
        "error" => t::NotificationLevel::Error,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &str, title: &str) -> t::NotificationSpec {
        t::NotificationSpec {
            key: key.into(),
            kind: "test".into(),
            level: t::NotificationLevel::Info,
            title: title.into(),
            body: None,
            open: None,
            actions: Vec::new(),
            sticky: false,
        }
    }

    fn titles(n: &Notifications) -> Vec<&str> {
        n.items.iter().map(|n| n.title.as_str()).collect()
    }

    #[test]
    fn a_key_replaces_only_the_same_sources_notification() {
        let mut n = Notifications::default();
        n.add(1, "a", "A", spec("k", "first"), false);
        n.add(2, "b", "B", spec("k", "other source"), false);
        n.add(3, "a", "A", spec("", "no key"), false);
        n.add(4, "a", "A", spec("", "no key again"), false);
        n.add(5, "a", "A", spec("k", "second"), false);
        assert_eq!(titles(&n), ["other source", "no key", "no key again", "second"]);
        assert_eq!(n.items.last().map(|n| n.id), Some(5));
    }

    #[test]
    fn withdraw_takes_back_only_the_senders_own() {
        let mut n = Notifications::default();
        n.add(1, "a", "A", spec("k", "a's"), false);
        n.add(2, "b", "B", spec("k", "b's"), false);
        assert!(n.withdraw("a", "k"));
        assert!(!n.withdraw("a", "k"));
        assert_eq!(titles(&n), ["b's"]);
    }

    #[test]
    fn only_the_newest_are_kept() {
        let mut n = Notifications::default();
        for i in 0..MAX_KEPT + 5 {
            n.add(i as u64, "a", "A", spec("", &i.to_string()), false);
        }
        assert_eq!(n.items.len(), MAX_KEPT);
        assert_eq!(n.items.first().map(|n| n.title.as_str()), Some("5"));
    }

    #[test]
    fn long_text_from_a_sender_is_cut() {
        let mut n = Notifications::default();
        let mut long = spec("", &"é".repeat(MAX_TITLE + 10));
        long.actions = (0..9)
            .map(|i| t::NotificationAction { id: i.to_string(), label: "x".into() })
            .collect();
        n.add(1, "a", "A", long, false);
        assert_eq!(n.items[0].title.chars().count(), MAX_TITLE);
        assert_eq!(n.items[0].actions.len(), MAX_ACTIONS);
    }

    #[test]
    fn take_removes_by_id() {
        let mut n = Notifications::default();
        n.add(1, "a", "A", spec("", "one"), false);
        n.add(2, "a", "A", spec("", "two"), false);
        assert_eq!(n.take(1).map(|n| n.title), Some("one".into()));
        assert!(n.take(1).is_none());
        assert_eq!(titles(&n), ["two"]);
    }

    #[test]
    fn ids_start_past_the_last_runs() {
        // Not from 1: from this run's start time (well past 2023 here), so
        // above any id a run before it handed out, one per notification.
        let first = next_id();
        assert!(first > 1_700_000_000_000);
        assert!(next_id() > first);
    }

    #[test]
    fn the_rate_limit_lets_a_burst_through_then_waits() {
        let mut limit = RateLimit::default();
        let start = Instant::now();
        for _ in 0..RATE_LIMIT {
            assert!(limit.admit(start).is_ok());
        }
        assert!(limit.admit(start + Duration::from_secs(1)).is_err());
        assert!(limit.admit(start + RATE_WINDOW).is_ok());
    }
}
