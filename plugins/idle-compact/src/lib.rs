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
//! Its setting lives in Settings › Claude, under Prompt cache: the Claude
//! section mounts this plugin's `settings` panel there.
//!
//! The host tracks the cache (`thread-info.cache-expires-at`); this plugin
//! only watches it with a timer and sends the command. It sends on its own
//! behalf, quietly (the thread keeps its place in the sidebar), and tags the
//! message with [`META_KEY`] so the conversation draws it as a divider
//! rather than a message from the user. As a built-in, its lone `/compact`
//! goes to the CLI without the sender line, which would stop it running.

use hal_sdk::*;

const ID: &str = "hal.idle-compact";
/// The provider whose threads are compacted (`host::thread-provider`).
const CLAUDE: &str = "hal.claude";
const SETTINGS: &str = "settings";
/// `host::kv_*`: the smallest context (in tokens) worth compacting. Unset: off.
const MIN_TOKENS_KEY: &str = "min-tokens";
/// The slider's stops: off, then the smallest context compacted, in tokens.
const STOPS: &[Option<u64>] = &[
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
];
/// The slider's action prefix (`host::sliders`).
const SLIDER: &str = "min-tokens";
/// The command sent.
const COMPACT: &str = "/compact";
/// `send-options.meta`: why the message was sent (the conversation plugin
/// looks for it).
const META_KEY: &str = "auto-compact";
const META_REASON: &str = "cache-expiry";
/// The compact request has to reach the API before the cache expires: never
/// start one later than this before expiry.
const MARGIN_SECS: u64 = 20;
/// Look again at least this often, for threads that finish a turn meanwhile.
const MAX_WAIT_SECS: u64 = 60;
/// How far back to look for the last message when deciding whether a
/// thread was just compacted.
const LOOKBACK_ITEMS: usize = 500;

#[derive(Default)]
struct IdleCompact {
    /// Compact threads with at least this many tokens of context. `None`: off.
    min_tokens: Option<u64>,
    /// Tags this instance's timers, so a chain left by an earlier build (timers
    /// outlive hot reloads) or by turning the setting off and on again dies out.
    generation: u64,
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
    /// Not yet: at this time (unix seconds), if nothing changes.
    At(u64),
    Never,
}

/// How long before expiry to compact: about two minutes for the hour-long
/// cache, one for the 5-minute one (whose break would otherwise be cut short).
fn lead_secs(ttl_secs: u32) -> u64 {
    if ttl_secs >= 3600 { 120 } else { 60 }
}

/// When `thread` is due, for threads of at least `min_tokens`.
fn due(thread: Watched, now: u64, min_tokens: u64) -> Due {
    let (Some(expires_at), Some(tokens)) = (thread.expires_at, thread.tokens) else {
        return Due::Never;
    };
    if !thread.idle || tokens < min_tokens {
        return Due::Never;
    }
    let latest = expires_at.saturating_sub(MARGIN_SECS);
    let from = expires_at.saturating_sub(lead_secs(thread.ttl_secs.unwrap_or(300)));
    if now >= latest {
        // Expired, or too close: compacting now would write it all again.
        Due::Never
    } else if now >= from {
        Due::Now
    } else {
        Due::At(from)
    }
}

/// The slider's stop for `min_tokens`: off is the first; a size between two
/// stops (saved by an older build) shows at the nearer one.
fn stop_of(min_tokens: Option<u64>) -> u32 {
    let Some(tokens) = min_tokens else { return 0 };
    let nearest = STOPS
        .iter()
        .enumerate()
        .filter_map(|(ix, stop)| Some((ix, stop.as_ref()?.abs_diff(tokens))))
        .min_by_key(|&(_, distance)| distance)
        .map_or(0, |(ix, _)| ix);
    u32::try_from(nearest).unwrap_or(0)
}

/// The size a stop of the slider stands for (`None`: off, or no such stop).
fn tokens_at(stop: u32) -> Option<u64> {
    STOPS.get(usize::try_from(stop).ok()?).copied().flatten()
}

/// The message is a `/compact` (with or without instructions).
fn is_compact(text: &str) -> bool {
    let text = text.trim();
    text == COMPACT || text.starts_with("/compact ") || text.starts_with("/compact\n")
}

/// The thread's last message was a compact, so there's nothing new to fold
/// in (its cache time doesn't move: the compact's request isn't reported).
fn just_compacted(thread: &str) -> bool {
    host::thread_items(thread)
        .iter()
        .rev()
        .take(LOOKBACK_ITEMS)
        .find_map(|key| match host::thread_item(thread, key.id)? {
            Item::User((text, _)) => Some(is_compact(&text)),
            _ => None,
        })
        .unwrap_or(false)
}

impl IdleCompact {
    fn set_min_tokens(&mut self, min_tokens: Option<u64>) {
        self.min_tokens = min_tokens;
        host::kv_set(MIN_TOKENS_KEY, min_tokens.map(|n| n.to_string()).as_deref());
        self.restart();
    }

    /// Drop any pending timer and look now (if on).
    fn restart(&mut self) {
        self.generation += 1;
        if self.min_tokens.is_some() {
            self.check();
        }
    }

    /// Compact the threads that are due, then come back when the next one
    /// will be (or in a minute, whichever is sooner).
    fn check(&mut self) {
        let Some(min_tokens) = self.min_tokens else {
            return;
        };
        let now = host::now();
        let mut next = now + MAX_WAIT_SECS;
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
                Due::At(at) => next = next.min(at),
                Due::Now | Due::Never => {}
            }
        }
        let wait_ms = next.saturating_sub(now).max(1) * 1000;
        host::set_timer(u32::try_from(wait_ms).unwrap_or(u32::MAX), &self.token());
    }

    fn token(&self) -> String {
        format!("check:{}", self.generation)
    }

    /// Settings › Claude, under Prompt cache (mounted there, so it sizes to
    /// its content).
    fn settings(&self, hl: Option<&str>) -> El {
        let label = match self.min_tokens {
            Some(n) => format!("Over {}", util::format_tokens(n)),
            None => "Off".to_owned(),
        };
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
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(12.)
                    .child(div().flex_1().child(slider(SLIDER, stop_of(self.min_tokens))))
                    .child(text(label).w(90.).flex_none().text_sm().text_color("text")),
            )
    }
}

impl Plugin for IdleCompact {
    fn manifest(&self) -> Manifest {
        // No section of its own: Settings › Claude mounts the panel (and
        // lists the setting for search).
        manifest(ID, "Compact when idle")
            .description("Compact idle Claude threads just before their prompt cache expires")
            .panel(SETTINGS, "Compact when idle")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        host::sliders(&[(SLIDER.to_owned(), u32::try_from(STOPS.len()).unwrap_or(u32::MAX))]);
        self.min_tokens = host::kv_get(MIN_TOKENS_KEY).and_then(|v| v.parse().ok());
        // A fresh tag per load: an earlier build's timer chain still fires
        // into this one, and must not double up with ours.
        self.generation = host::now();
        self.restart();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => self.settings(highlighted_setting(view).as_deref()),
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Timer(token) if token == self.token() => self.check(),
            UiEvent::Action(a) => {
                let stop = a.strip_prefix(SLIDER).and_then(|rest| rest.strip_prefix(':'));
                if let Some(stop) = stop.and_then(|s| s.parse().ok()) {
                    let min_tokens = tokens_at(stop);
                    if min_tokens != self.min_tokens {
                        self.set_min_tokens(min_tokens);
                    }
                }
            }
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
        let short = Watched {
            ttl_secs: Some(300),
            ..HOUR
        };
        assert_eq!(due(short, 9_939, 50_000), Due::At(9_940));
        assert_eq!(due(short, 9_940, 50_000), Due::Now);
    }

    #[test]
    fn leaves_small_busy_and_unknown_threads_alone() {
        assert_eq!(due(HOUR, 9_900, 100_000), Due::Never);
        assert_eq!(
            due(
                Watched {
                    idle: false,
                    ..HOUR
                },
                9_900,
                50_000
            ),
            Due::Never
        );
        assert_eq!(
            due(
                Watched {
                    tokens: None,
                    ..HOUR
                },
                9_900,
                50_000
            ),
            Due::Never
        );
        assert_eq!(
            due(
                Watched {
                    expires_at: None,
                    ..HOUR
                },
                9_900,
                50_000
            ),
            Due::Never
        );
    }

    #[test]
    fn sizes_map_to_slider_stops_and_back() {
        assert_eq!(stop_of(None), 0);
        assert_eq!(tokens_at(0), None);
        for stop in 1..u32::try_from(STOPS.len()).unwrap() {
            assert_eq!(stop_of(tokens_at(stop)), stop);
        }
        // Between stops: the nearer one.
        assert_eq!(stop_of(Some(60_000)), 2);
        assert_eq!(stop_of(Some(10_000_000)), 9);
        assert_eq!(tokens_at(99), None);
    }

    #[test]
    fn knows_a_compact() {
        assert!(is_compact("/compact"));
        assert!(is_compact(" /compact keep the plan "));
        assert!(!is_compact("/compactify"));
        assert!(!is_compact("please /compact"));
    }
}
