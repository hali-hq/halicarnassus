//! Keeps a loop of host events from freezing the window, and says which
//! plugin calls are slow.
//!
//! A plugin's effects are applied in the same pass as the call that asked
//! for them, and an app event they cause (the active thread changing, say)
//! reaches plugins in that pass too. So two plugins answering each other's
//! events never let the main thread get back to its run loop: no input, no
//! drawing, "not responding" (T-y0yc, 2026-11-24, after waking the Mac).
//!
//! [`hold`] counts broadcasts until the run loop turns. Past [`TURN_LIMIT`]
//! in one turn, the rest wait for the next turn ([`turned`]), so a loop
//! goes round once per turn, with input and frames in between, and the log
//! says which events and which plugins' effects kept it going.
//!
//! [`slow`] logs a plugin call that kept the main thread over [`SLOW`], by
//! plugin and what it was called for, at most once per [`SLOW_EVERY`] each.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use gpui::{App, Global};

use super::runtime::t;

/// Host events broadcast in one turn of the run loop before the rest wait
/// for the next. Far more than any real burst: a thread created, archived
/// or switched to is a handful.
const TURN_LIMIT: u32 = 500;
/// A plugin call longer than this is logged (unless `HAL_SLOW_CALLS` says
/// otherwise, see [`slow_threshold`]).
const SLOW: Duration = Duration::from_millis(50);
/// How often a plugin's slow calls, or the storms, are logged at most.
const SLOW_EVERY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Turn {
    /// Broadcasts this turn.
    count: u32,
    /// A task is set to run when the run loop turns.
    waiting: bool,
    /// Events held for the next turn, in order, each once.
    held: Vec<t::HostEvent>,
    /// This turn's broadcasts by event, for the log.
    events: BTreeMap<&'static str, u32>,
    /// The effects applied this turn while it was past half the limit, by
    /// plugin and effect: what kept the events coming.
    causes: BTreeMap<String, u32>,
    /// When a storm was last logged, and how many weren't since.
    logged: Option<Instant>,
    unlogged: u32,
}

impl Global for Turn {}

/// Whether to hold `event` back for the next turn of the run loop rather
/// than broadcast it now.
pub fn hold(event: &t::HostEvent, cx: &mut App) -> bool {
    let turn = cx.default_global::<Turn>();
    if !turn.waiting {
        turn.waiting = true;
        // Runs once this pass is over and the run loop has had its turn.
        cx.spawn(async move |cx| cx.update(turned)).detach();
    }
    let turn = cx.global_mut::<Turn>();
    if !turn.held.is_empty() || turn.count >= TURN_LIMIT {
        // Once, where it last came: A, B, A is delivered as B, A, so
        // plugins end where the host did.
        turn.held.retain(|held| held != event);
        turn.held.push(event.clone());
        return true;
    }
    turn.count += 1;
    *turn.events.entry(name(event)).or_default() += 1;
    false
}

/// Plugin `plugin` asked for `effect`: noted while a turn is busy enough
/// to be a loop, so the log can say what kept it going.
pub fn effect_applied(plugin: &str, effect: &impl std::fmt::Debug, cx: &mut App) {
    let Some(turn) = cx.try_global::<Turn>() else {
        return;
    };
    if turn.count < TURN_LIMIT / 2 {
        return;
    }
    let effect = format!("{effect:?}");
    let kind = effect.split(['(', ' ', '{']).next().unwrap_or_default();
    *cx.global_mut::<Turn>().causes.entry(format!("{plugin} {kind}")).or_default() += 1;
}

/// The run loop turned: log a storm, if there was one, and broadcast what
/// was held, in order.
fn turned(cx: &mut App) {
    let turn = cx.default_global::<Turn>();
    let held = std::mem::take(&mut turn.held);
    let events = std::mem::take(&mut turn.events);
    let causes = std::mem::take(&mut turn.causes);
    let count = std::mem::take(&mut turn.count);
    turn.waiting = false;
    if !held.is_empty() {
        let now = Instant::now();
        if turn.logged.is_none_or(|at| now.duration_since(at) >= SLOW_EVERY) {
            let unlogged = std::mem::take(&mut turn.unlogged);
            turn.logged = Some(now);
            let since = if unlogged > 0 {
                format!(" ({unlogged} more since the last of these)")
            } else {
                String::new()
            };
            log!(
                "[plugins] {count} host events in one pass, a loop? Held {} for the next. \
                 Events: {}. Effects that kept them coming: {}{since}",
                held.len(),
                tally(&events),
                if causes.is_empty() { "none".into() } else { tally(&causes) },
            );
        } else {
            turn.unlogged += 1;
        }
    }
    for event in held {
        super::registry::broadcast(event, cx);
    }
}

/// "a ×3, b ×1", the most first.
fn tally<K: std::fmt::Display>(counts: &BTreeMap<K, u32>) -> String {
    let mut counts: Vec<_> = counts.iter().collect();
    counts.sort_by(|a, b| b.1.cmp(a.1));
    counts.iter().take(8).map(|(k, n)| format!("{k} ×{n}")).collect::<Vec<_>>().join(", ")
}

thread_local! {
    /// What plugins are being called for now, for [`slow`]'s log line.
    static CALLED_FOR: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// Per plugin: when a slow call was last logged, and how many weren't since.
    static SLOW_LOGGED: RefCell<HashMap<String, (Instant, u32)>> = RefCell::default();
}

/// While it lives, calls into plugins are for `what` (in [`slow`]'s log).
pub struct CalledFor(Option<&'static str>);

impl CalledFor {
    pub fn new(what: &'static str) -> Self {
        CalledFor(CALLED_FOR.replace(Some(what)))
    }
}

impl Drop for CalledFor {
    fn drop(&mut self) {
        CALLED_FOR.set(self.0);
    }
}

/// A call into `plugin` took `took`: log it if that's slow. `caller` says
/// where it was called from when nothing set [`CalledFor`].
pub fn slow(plugin: &str, took: Duration, caller: &std::panic::Location<'_>) {
    let (threshold, every) = slow_threshold();
    slow_with_threshold(plugin, took, caller, threshold, every);
}

#[inline]
fn slow_with_threshold(
    plugin: &str,
    took: Duration,
    caller: &std::panic::Location<'_>,
    threshold: Duration,
    every: Duration,
) {
    if took < threshold {
        return;
    }
    slow_at(plugin, took, caller, Instant::now(), every);
}

/// Rate-limited slow-call logger, split out so [`slow`]'s fast path stays tiny and tests can pass `now`.
#[cold]
fn slow_at(
    plugin: &str,
    took: Duration,
    caller: &std::panic::Location<'_>,
    now: Instant,
    every: Duration,
) {
    let unlogged = SLOW_LOGGED.with_borrow_mut(|logged| match logged.get_mut(plugin) {
        Some((at, unlogged)) if now.duration_since(*at) < every => {
            *unlogged += 1;
            None
        }
        _ => Some(logged.insert(plugin.to_owned(), (now, 0)).map_or(0, |(_, n)| n)),
    });
    let Some(unlogged) = unlogged else {
        return;
    };
    let what =
        CALLED_FOR.get().map_or_else(|| format!("from {caller}"), |what| format!("for {what}"));
    let since = if unlogged > 0 { format!(" ({unlogged} more since)") } else { String::new() };
    plugin_log!(plugin, "[plugins] {plugin}: a call {what} took {} ms{since}", took.as_millis());
}

/// How long a call must take to be logged, and how often per plugin at
/// most: [`SLOW`] and [`SLOW_EVERY`], or `HAL_SLOW_CALLS=<ms>` (a test hook,
/// see `dev.rs`), which logs every call over that.
fn slow_threshold() -> (Duration, Duration) {
    static AT: std::sync::OnceLock<(Duration, Duration)> = std::sync::OnceLock::new();
    *AT.get_or_init(|| match std::env::var("HAL_SLOW_CALLS").ok().and_then(|ms| ms.parse().ok()) {
        Some(ms) => (Duration::from_millis(ms), Duration::ZERO),
        None => (SLOW, SLOW_EVERY),
    })
}

/// The event's name, for the log.
pub fn name(event: &t::HostEvent) -> &'static str {
    use t::HostEvent as H;
    match event {
        H::ActiveThreadChanged(_) => "active-thread-changed",
        H::TurnStarted(_) => "turn-started",
        H::TurnFinished(_) => "turn-finished",
        H::ThreadCreated(_) => "thread-created",
        H::ThreadDeleted(_) => "thread-deleted",
        H::PluginsChanged => "plugins-changed",
        H::ProcessOutput(_) => "process-output",
        H::ProcessExited(_) => "process-exited",
        H::ProcessTitle(_) => "process-title",
        H::ViewsChanged => "views-changed",
        H::FocusChanged(_) => "focus-changed",
        H::CatalogChanged => "catalog-changed",
        H::PathChanged(_) => "path-changed",
        H::KeybindingsChanged => "keybindings-changed",
        H::ThreadInput(_) => "thread-input",
        H::ThreadStatusChanged(_) => "thread-status-changed",
        H::ThreadItemsChanged(_) => "thread-items-changed",
        H::ThreadRead(_) => "thread-read",
        H::ListSeen(_) => "list-seen",
        H::NotificationsChanged => "notifications-changed",
        H::MentionablesChanged => "mentionables-changed",
        H::FilesChanged(_) => "files-changed",
        H::GitChanged(_) => "git-changed",
        H::FileChanged(_) => "file-changed",
        H::WorkerMessage(_) => "worker-message",
        H::WorkerError(_) => "worker-error",
        H::ChannelChanged(_) => "channel-changed",
        H::PhoneViewsChanged => "phone-views-changed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_past_the_limit_holds_each_event_once() {
        let app = gpui::TestAppContext::single();
        let a = t::HostEvent::ActiveThreadChanged(Some("a".into()));
        let b = t::HostEvent::ActiveThreadChanged(Some("b".into()));
        let (passed, held) = app.update(|cx| {
            let passed =
                (0..TURN_LIMIT * 2).filter(|n| !hold(if n % 2 == 0 { &a } else { &b }, cx)).count();
            (passed, cx.global::<Turn>().held.clone())
        });
        assert_eq!(passed, TURN_LIMIT as usize);
        // The last one held was `b`.
        assert_eq!(held, [a.clone(), b.clone()]);
        let held = app.update(|cx| {
            hold(&a, cx);
            cx.global::<Turn>().held.clone()
        });
        assert_eq!(held, [b, a]);
    }

    #[test]
    fn tally_puts_the_most_first() {
        let counts = BTreeMap::from([("a", 1), ("b", 3), ("c", 2)]);
        assert_eq!(tally(&counts), "b ×3, c ×2, a ×1");
    }

    #[test]
    fn slow_logs_plugin_and_called_for_label() {
        let caller = std::panic::Location::caller();
        for (plugin, label) in [
            ("test.storm.render", "render"),
            ("test.storm.handle", "handle"),
            ("test.storm.process", "process-output"),
        ] {
            let _guard = CalledFor::new(label);
            slow_with_threshold(plugin, SLOW, caller, SLOW, SLOW_EVERY);
            let lines = crate::log::lines(Some(plugin), 0, 10);
            assert_eq!(lines.len(), 1);
            assert_eq!(
                lines[0].text,
                format!("[plugins] {plugin}: a call for {label} took {} ms", SLOW.as_millis())
            );
        }
    }

    #[test]
    fn slow_falls_back_to_caller_without_called_for() {
        let plugin = "test.storm.fallback";
        let caller = std::panic::Location::caller();
        assert_eq!(CALLED_FOR.get(), None);
        slow_with_threshold(plugin, Duration::from_millis(75), caller, SLOW, SLOW_EVERY);
        let lines = crate::log::lines(Some(plugin), 0, 10);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, format!("[plugins] {plugin}: a call from {caller} took 75 ms"));
    }

    #[test]
    fn slow_rate_limits_and_skips_fast_calls() {
        let plugin = "test.storm.ratelimit";
        let caller = std::panic::Location::caller();
        let _guard = CalledFor::new("render");

        // Fast calls below threshold log nothing.
        slow_with_threshold(
            plugin,
            SLOW.saturating_sub(Duration::from_millis(1)),
            caller,
            SLOW,
            SLOW_EVERY,
        );
        assert!(crate::log::lines(Some(plugin), 0, 10).is_empty());

        let t0 = Instant::now();
        slow_at(plugin, Duration::from_millis(60), caller, t0, SLOW_EVERY);
        // Two more within SLOW_EVERY are coalesced.
        slow_at(plugin, Duration::from_millis(65), caller, t0 + Duration::from_secs(1), SLOW_EVERY);
        slow_at(plugin, Duration::from_millis(70), caller, t0 + Duration::from_secs(5), SLOW_EVERY);
        assert_eq!(crate::log::lines(Some(plugin), 0, 10).len(), 1);

        // Once SLOW_EVERY elapses, the next slow call logs and reports the two skipped calls.
        slow_at(plugin, Duration::from_millis(80), caller, t0 + SLOW_EVERY, SLOW_EVERY);
        let lines = crate::log::lines(Some(plugin), 0, 10);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, format!("[plugins] {plugin}: a call for render took 60 ms"));
        assert_eq!(
            lines[1].text,
            format!("[plugins] {plugin}: a call for render took 80 ms (2 more since)")
        );
    }

    #[test]
    fn called_for_restores_outer_label_on_drop() {
        assert_eq!(CALLED_FOR.get(), None);
        {
            let _outer = CalledFor::new("handle");
            assert_eq!(CALLED_FOR.get(), Some("handle"));
            {
                let _inner = CalledFor::new("render");
                assert_eq!(CALLED_FOR.get(), Some("render"));
            }
            assert_eq!(CALLED_FOR.get(), Some("handle"));
        }
        assert_eq!(CALLED_FOR.get(), None);
    }
}
