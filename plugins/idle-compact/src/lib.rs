//! Compact idle Claude Code threads just before Claude's prompt cache
//! expires.
//!
//! Coming back to a conversation after its cache has expired means paying to
//! write all of it again. With this on, a thread that has sat idle until a
//! minute or two before its cache expires gets `/compact`: the summary reads
//! the cached conversation (cheap), and what's left to write again later is
//! the much smaller summary. It costs a request each time, and the thread
//! keeps only the summary of what came before, so it's off by default and
//! only applies to threads at least as large as the chosen size.
//!
//! It's for Claude only. Anthropic charges extra to write the cache (2x
//! input for the hour-long one), so writing a whole conversation again is
//! what this saves. Other providers' caches work differently (OpenAI's has no
//! write premium and can last much longer), so their threads are left alone.
//! Its setting lives in Settings › Providers › Claude, under Prompt cache: the Claude
//! section mounts this plugin's `settings` panel there.
//!
//! The host tracks the cache (`thread-info.cache-expires-at`); this plugin
//! looks when a thread's state changes (a turn finishing, a status moving)
//! and at the next time one is due, and sends the command. With nothing due
//! it doesn't wake. It sends on its own behalf, quietly (the thread keeps
//! its place in the sidebar), and tags the message with [`META_KEY`] so the
//! conversation draws it as a divider rather than a message from the user.
//! As a built-in, its lone `/compact` goes to the CLI without the sender
//! line, which would stop it running.

use hal_sdk::{
    token_setting::{self, TokenSetting},
    *,
};

const ID: &str = "hal.idle-compact";
/// The provider whose threads are compacted (`host::thread-provider`).
const CLAUDE: &str = "hal.claude";
const SETTINGS: &str = "settings";
/// The smallest context compacted, in tokens: a slider of presets and a
/// field for any other size. Kept in `kv` under its key (none: off).
const MIN_TOKENS: token_setting::Spec = token_setting::Spec {
    key: "min-tokens",
    stops: &[
        None,
        Some(25_000),
        Some(50_000),
        Some(75_000),
        Some(100_000),
        Some(150_000),
        Some(200_000),
        Some(300_000),
        Some(400_000),
        Some(500_000),
    ],
    default: None,
    none_label: "Off",
    size_prefix: "Over ",
    min: 0,
};
/// The command sent.
const COMPACT: &str = "/compact";
/// `send-options.meta`: why the message was sent (the conversation plugin
/// looks for it).
const META_KEY: &str = "auto-compact";
const META_REASON: &str = "cache-expiry";
/// The compact request has to reach the API before the cache expires: never
/// start one later than this before expiry.
const MARGIN_SECS: u64 = 20;
/// How far back to look for the last message when deciding whether a
/// thread was just compacted.
const LOOKBACK_ITEMS: usize = 500;

struct IdleCompact {
    /// Compact threads with at least this many tokens of context. None: off.
    min_tokens: TokenSetting,
    /// Tags this instance's timers, so a chain left by an earlier build (timers
    /// outlive hot reloads) or by turning the setting off and on again dies out.
    generation: u64,
}

impl Default for IdleCompact {
    fn default() -> Self {
        Self { min_tokens: TokenSetting::new(MIN_TOKENS), generation: 0 }
    }
}

/// What a thread looks like from here (from `thread-info`).
#[derive(Clone, Copy, Debug)]
struct Watched {
    idle: bool,
    expires_at: Option<u64>,
    ttl_secs: Option<u32>,
    tokens: Option<u64>,
}

/// When a thread should be compacted.
#[derive(Debug, PartialEq)]
enum Due {
    Now,
    /// Not yet: look at this time (unix seconds), when its size is judged.
    At(u64),
    Never,
}

/// How long before expiry to compact: about two minutes for the hour-long
/// cache, one for the 5-minute one (whose break would otherwise be cut short).
fn lead_secs(ttl_secs: u32) -> u64 {
    if ttl_secs >= 3600 { 120 } else { 60 }
}

/// When `thread` is due, for threads of at least `min_tokens`: a live cache
/// is looked at when it would be due whatever its size, as the size may come
/// later.
fn due(thread: Watched, now: u64, min_tokens: u64) -> Due {
    let Some(expires_at) = thread.expires_at else {
        return Due::Never;
    };
    if !thread.idle {
        return Due::Never;
    }
    let latest = expires_at.saturating_sub(MARGIN_SECS);
    let from = expires_at.saturating_sub(lead_secs(thread.ttl_secs.unwrap_or(300)));
    if now >= latest {
        // Expired, or too close: compacting now would write it all again.
        Due::Never
    } else if now >= from {
        if thread.tokens.is_some_and(|tokens| tokens >= min_tokens) { Due::Now } else { Due::Never }
    } else {
        // The size is judged then: the host learns it after the turn has
        // ended, and no event says when it does.
        Due::At(from)
    }
}

/// The message is a `/compact` (with or without instructions).
fn is_compact(text: &str) -> bool {
    let text = text.trim();
    text == COMPACT || text.starts_with("/compact ") || text.starts_with("/compact\n")
}

/// The thread's last message was a compact, so there's nothing new to fold
/// in (its cache time doesn't move: the compact's request isn't reported).
fn just_compacted(thread: &str) -> bool {
    just_compacted_with(
        || host::thread_items_of(thread, &[ItemKind::User], &[]),
        || host::thread_items(thread),
        |id| host::thread_item(thread, id),
    )
}

fn just_compacted_with(
    user_keys: impl FnOnce() -> Option<Vec<ItemKey>>,
    all_keys: impl FnOnce() -> Vec<ItemKey>,
    mut read_item: impl FnMut(u64) -> Option<Item>,
) -> bool {
    match user_keys() {
        Some(keys) => keys
            .last()
            .and_then(|key| read_item(key.id))
            .is_some_and(|item| matches!(item, Item::User((text, _)) if is_compact(&text))),
        None => all_keys()
            .iter()
            .rev()
            .take(LOOKBACK_ITEMS)
            .find_map(|key| match read_item(key.id)? {
                Item::User((text, _)) => Some(is_compact(&text)),
                _ => None,
            })
            .unwrap_or(false),
    }
}

fn desired_interests(enabled: bool) -> Vec<interests::Interest> {
    if enabled { vec![interests::Interest::all(interests::Topic::Threads)] } else { Vec::new() }
}

impl IdleCompact {
    fn sync_interests(&self) {
        interests::subscribe(&desired_interests(self.min_tokens.value().is_some()));
    }

    /// Drop any pending timer and look now (if on).
    fn restart(&mut self) {
        self.generation += 1;
        self.sync_interests();
        if self.min_tokens.value().is_some() {
            self.check();
        }
    }

    /// Compact the threads that are due, then come back when the next one
    /// will be. Threads that change meanwhile bring a look of their own
    /// (`on_host_event`).
    fn check(&mut self) {
        let Some(min_tokens) = self.min_tokens.value() else {
            return;
        };
        let now = host::now();
        let mut next: Option<u64> = None;
        for summary in host::threads() {
            if summary.status != ThreadStatus::Idle
                || summary.needs_input
                || host::thread_provider(&summary.id).as_deref() != Some(CLAUDE)
            {
                continue;
            }
            let Some(info) = host::thread(&summary.id) else {
                continue;
            };
            let watched = Watched {
                idle: info.status == ThreadStatus::Idle
                    && !info.needs_input
                    && info.outbox.is_empty(),
                expires_at: info.cache_expires_at,
                ttl_secs: info.cache_ttl,
                tokens: info.context.as_ref().map(|c| c.total_tokens),
            };
            match due(watched, now, min_tokens) {
                Due::Now if !just_compacted(&summary.id) => {
                    host::log(&format!(
                        "compacting {} ({} tokens) before its cache expires",
                        summary.id,
                        watched.tokens.unwrap_or_default()
                    ));
                    let options = SendOptions {
                        as_plugin: true,
                        quiet: true,
                        meta: vec![(META_KEY.to_owned(), META_REASON.to_owned())],
                    };
                    host::send_with(&summary.id, COMPACT, &[], &options);
                }
                Due::At(at) => next = Some(next.map_or(at, |next| next.min(at))),
                Due::Now | Due::Never => {}
            }
        }
        if let Some(next) = next {
            let wait_ms = next.saturating_sub(now).max(1).saturating_mul(1000);
            host::set_timer(u32::try_from(wait_ms).unwrap_or(u32::MAX), &self.token());
        }
    }

    fn token(&self) -> String {
        format!("check:{}", self.generation)
    }

    /// Settings › Providers › Claude, under Prompt cache (mounted there, so it sizes to
    /// its content).
    fn settings(&self, hl: Option<&str>) -> El {
        div()
            .flex_col()
            .gap(10.)
            .child(settings_heading("Compact before the cache expires", hl == Some("compact")))
            .child(
                text(
                    "With this on, a thread left idle gets /compact a minute or two before its \
                     cache expires (after the time picked above), so coming back later only pays \
                     to write the summary again, not the whole conversation.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                text(
                    "Each compact costs a request, even if you never come back, and the thread then \
                     keeps only a summary of what came before. Only threads whose context is over \
                     the size you pick are compacted. Threads on other agents are left alone: \
                     their caches cost and last differently.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(self.min_tokens.row())
    }
}

impl Plugin for IdleCompact {
    fn manifest(&self) -> Manifest {
        // No section of its own: Settings › Providers › Claude mounts the panel (and
        // lists the setting for search).
        manifest(ID, "Compact when idle")
            .description("Compact idle Claude threads just before their prompt cache expires")
            .panel(SETTINGS, "Compact when idle")
            // A part of Settings, not a pane.
            .not_on_computers(SETTINGS)
            .embedded(SETTINGS)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // The presets, and the custom stop after them.
        host::sliders(&[self.min_tokens.slider()]);
        self.min_tokens.load();
        // A fresh tag per load: an earlier build's timer chain still fires
        // into this one, and must not double up with ours. Random, not the
        // time: two loads within a second would share it.
        self.generation = {
            use std::hash::BuildHasher;
            std::collections::hash_map::RandomState::new().hash_one(host::now())
        };
        // Subscribes to `Topic::Threads` only when enabled (`&[]` when off).
        self.restart();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => {
                self.min_tokens.seen(view.id);
                self.settings(highlighted_setting(view).as_deref())
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match self.min_tokens.handle(&event) {
            token_setting::Handled::Changed => self.restart(),
            token_setting::Handled::Yes => {}
            token_setting::Handled::No => {
                if let UiEvent::Timer(token) = event
                    && token == self.token()
                {
                    self.check();
                }
            }
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // When a thread is due may have moved: look again, under a new
            // tag so the timer armed for the old answer dies out.
            HostEvent::TurnFinished(_)
            | HostEvent::ThreadStatusChanged(_)
            | HostEvent::ThreadCreated(_)
            | HostEvent::ThreadDeleted(_) => self.restart(),
            _ => {}
        }
    }
}

export_plugin!(IdleCompact);

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Watched = Watched {
        idle: true,
        expires_at: Some(10_000),
        ttl_secs: Some(3600),
        tokens: Some(80_000),
    };

    #[test]
    fn compacts_in_the_last_minutes_before_expiry() {
        assert_eq!(due(HOUR, 6_400, 50_000), Due::At(9_880));
        assert_eq!(due(HOUR, 9_879, 50_000), Due::At(9_880));
        assert_eq!(due(HOUR, 9_880, 50_000), Due::Now);
        assert_eq!(due(HOUR, 9_979, 50_000), Due::Now);
        // Too close, or gone: a compact would pay for the whole write.
        assert_eq!(due(HOUR, 9_980, 50_000), Due::Never);
        assert_eq!(due(HOUR, 12_000, 50_000), Due::Never);
    }

    #[test]
    fn the_short_cache_gets_a_minute() {
        let short = Watched { ttl_secs: Some(300), ..HOUR };
        assert_eq!(due(short, 9_939, 50_000), Due::At(9_940));
        assert_eq!(due(short, 9_940, 50_000), Due::Now);
    }

    #[test]
    fn leaves_small_busy_and_unknown_threads_alone() {
        assert_eq!(due(HOUR, 9_900, 100_000), Due::Never);
        assert_eq!(due(Watched { idle: false, ..HOUR }, 9_900, 50_000), Due::Never);
        assert_eq!(due(Watched { tokens: None, ..HOUR }, 9_900, 50_000), Due::Never);
        assert_eq!(due(Watched { expires_at: None, ..HOUR }, 9_900, 50_000), Due::Never);
    }

    #[test]
    fn judges_the_size_when_due() {
        // Small or not known yet: looked at again when it would be due.
        assert_eq!(due(HOUR, 6_400, 100_000), Due::At(9_880));
        assert_eq!(due(Watched { tokens: None, ..HOUR }, 6_400, 50_000), Due::At(9_880));
    }

    #[test]
    fn knows_a_compact() {
        assert!(is_compact("/compact"));
        assert!(is_compact(" /compact keep the plan "));
        assert!(!is_compact("/compactify"));
        assert!(!is_compact("please /compact"));
    }

    #[test]
    fn disabled_default_subscribes_to_nothing_and_enabling_watches_threads() {
        let plugin = IdleCompact::default();
        assert!(plugin.min_tokens.value().is_none());
        assert!(desired_interests(false).is_empty());
        assert_eq!(desired_interests(true).len(), 1);
    }

    #[test]
    fn just_compacted_reads_only_last_user_item_when_filtered() {
        let user_keys: Vec<ItemKey> = (0..50).map(|i| ItemKey { id: i * 20 + 1, rev: 1 }).collect();
        let mut calls = 0usize;
        let compacted = just_compacted_with(
            || Some(user_keys.clone()),
            || unreachable!("should not scan all items when thread_items_of succeeds"),
            |id| {
                calls += 1;
                assert_eq!(id, 981);
                Some(Item::User(("/compact".into(), Vec::new())))
            },
        );
        assert!(compacted);
        assert_eq!(calls, 1);

        calls = 0;
        let not_compacted = just_compacted_with(
            || Some(user_keys),
            || unreachable!(),
            |_| {
                calls += 1;
                Some(Item::User(("regular prompt".into(), Vec::new())))
            },
        );
        assert!(!not_compacted);
        assert_eq!(calls, 1);
    }
}
