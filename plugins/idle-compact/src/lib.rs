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

use hal_sdk::*;

const ID: &str = "hal.idle-compact";
/// The provider whose threads are compacted (`host::thread-provider`).
const CLAUDE: &str = "hal.claude";
const SETTINGS: &str = "settings";
/// `host::kv_*`: the smallest context (in tokens) worth compacting. Unset: off.
const MIN_TOKENS_KEY: &str = "min-tokens";
/// The slider's preset stops: off, then the smallest context compacted, in
/// tokens. A "custom" stop comes after them ([`CUSTOM`]).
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
/// The slider's last stop, after the presets: whatever's typed in [`INPUT`].
#[allow(clippy::cast_possible_truncation, reason = "ten stops; `try_from` isn't const")]
const CUSTOM: u32 = STOPS.len() as u32;
/// The field for the smallest context compacted, in tokens (empty: off).
const INPUT: &str = "min-tokens-field";
/// `set-timer` token: put the size in [`INPUT`] once it's drawn.
const SYNC_INPUT: &str = "sync-input";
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

#[derive(Default)]
struct IdleCompact {
    /// Compact threads with at least this many tokens of context. `None`: off.
    min_tokens: Option<u64>,
    /// Tags this instance's timers, so a chain left by an earlier build (timers
    /// outlive hot reloads) or by turning the setting off and on again dies out.
    generation: u64,
    /// The slider is at "custom" though the size is a preset: picked, and
    /// waiting for a number to be typed.
    custom: bool,
    /// What's typed in [`INPUT`] since it was last filled in, if anything:
    /// applied on Enter or when it loses the keyboard.
    typed: Option<String>,
    /// Why the typed size wasn't taken.
    error: Option<String>,
    /// The settings view, to fill its field in when it's new.
    view: Option<u64>,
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

/// The slider's stop for `min_tokens`: a preset's (off is the first); the
/// custom stop for any other size, or when `custom` was picked.
fn stop_of(min_tokens: Option<u64>, custom: bool) -> u32 {
    match STOPS.iter().position(|stop| *stop == min_tokens) {
        Some(ix) if !custom => u32::try_from(ix).unwrap_or(CUSTOM),
        _ => CUSTOM,
    }
}

/// A typed number of tokens: empty (or 0) is off. Spaces, commas and
/// underscores between digits are ignored.
fn parse_tokens(typed: &str) -> Result<Option<u64>, std::num::ParseIntError> {
    let digits: String = typed.chars().filter(|c| !matches!(c, ' ' | ',' | '_')).collect();
    if digits.is_empty() {
        return Ok(None);
    }
    digits.parse::<u64>().map(|n| (n > 0).then_some(n))
}

/// The slider faded while it's on "custom": the field sets the size, and the
/// slider (parked at its end) says nothing about it. Hovering brings it
/// partway back, as it still takes a press or a drag.
fn dimmed_when(slider: El, custom: bool) -> El {
    slider.when(custom, |d| d.opacity(0.35).hover(|s| s.opacity(0.7)))
}

/// Put the size in the field (empty: off).
fn fill_input(min_tokens: Option<u64>) {
    host::set_input_text(INPUT, &min_tokens.map(|n| n.to_string()).unwrap_or_default());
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
        if min_tokens != self.min_tokens {
            self.min_tokens = min_tokens;
            host::kv_set(MIN_TOKENS_KEY, min_tokens.map(|n| n.to_string()).as_deref());
            self.restart();
        }
        fill_input(self.min_tokens);
        self.typed = None;
    }

    /// The slider moved to `stop`.
    fn slid(&mut self, stop: u32) {
        if stop == CUSTOM {
            // Keep the size until a number is typed.
            self.custom = true;
            host::focus_input(INPUT);
        } else if let Some(&min_tokens) =
            usize::try_from(stop).ok().and_then(|stop| STOPS.get(stop))
        {
            self.custom = false;
            self.error = None;
            self.set_min_tokens(min_tokens);
        }
    }

    /// Apply what's typed in the field, if anything was.
    fn apply_typed(&mut self) {
        let Some(typed) = self.typed.take() else { return };
        match parse_tokens(&typed) {
            Ok(min_tokens) => {
                self.custom = false;
                self.set_min_tokens(min_tokens);
            }
            Err(_) => {
                self.error = Some("Type a number of tokens, or leave it empty for off.".into());
                // Still unapplied: try again on Enter.
                self.typed = Some(typed);
            }
        }
    }

    /// Drop any pending timer and look now (if on).
    fn restart(&mut self) {
        self.generation += 1;
        if self.min_tokens.is_some() {
            self.check();
        }
    }

    /// Compact the threads that are due, then come back when the next one
    /// will be. Threads that change meanwhile bring a look of their own
    /// (`on_host_event`).
    fn check(&mut self) {
        let Some(min_tokens) = self.min_tokens else {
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
        let stop = stop_of(self.min_tokens, self.custom);
        // "Custom" while it's picked and the size is still a preset.
        let label = match self.min_tokens {
            n if self.custom && STOPS.contains(&n) => "Custom".to_owned(),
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
                    .child(div().flex_1().child(dimmed_when(slider(SLIDER, stop), stop == CUSTOM)))
                    .child(text(label).w(90.).flex_none().text_sm().text_color("text"))
                    .child(
                        div()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .child(
                                div()
                                    .w(90.)
                                    .px(10.)
                                    .py(8.)
                                    .rounded(8.)
                                    .bg("surface")
                                    .border_1()
                                    .border_color("border-strong")
                                    .text_sm()
                                    .child(text_input(INPUT, "off").max_lines(1)),
                            )
                            // As wide as Settings' units, so the fields line up.
                            .child(text("tokens").w(48.).text_xs().text_color("text-muted")),
                    ),
            )
            .when_some(self.error.clone(), |d, err| d.child(text(err).text_xs().text_color("danger")))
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
        // Threads: when one finishes a turn or its status moves, when it's
        // due may have too. Its panel draws only its own setting.
        interests::subscribe(&[interests::Interest::all(interests::Topic::Threads)]);
        // The presets, and the custom stop after them.
        host::sliders(&[(SLIDER.to_owned(), CUSTOM + 1)]);
        self.min_tokens = host::kv_get(MIN_TOKENS_KEY).and_then(|v| v.parse().ok());
        // A fresh tag per load: an earlier build's timer chain still fires
        // into this one, and must not double up with ours. Random, not the
        // time: two loads within a second would share it.
        self.generation = {
            use std::hash::BuildHasher;
            std::collections::hash_map::RandomState::new().hash_one(host::now())
        };
        self.restart();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => {
                if self.view != Some(view.id) {
                    // A new view: its field exists once it's drawn.
                    self.view = Some(view.id);
                    host::set_timer(30, SYNC_INPUT);
                }
                self.settings(highlighted_setting(view).as_deref())
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Timer(token) if token == self.token() => self.check(),
            UiEvent::Timer(token) if token == SYNC_INPUT => {
                fill_input(self.min_tokens);
                self.typed = None;
            }
            UiEvent::Action(a) => {
                let stop = a.strip_prefix(SLIDER).and_then(|rest| rest.strip_prefix(':'));
                if let Some(stop) = stop.and_then(|s| s.parse().ok()) {
                    self.slid(stop);
                }
            }
            UiEvent::InputChanged(state) if state.id == INPUT => {
                self.typed = Some(state.text);
                self.error = None;
            }
            UiEvent::InputSubmit(state) if state.id == INPUT => self.apply_typed(),
            UiEvent::InputFocus((id, false)) if id == INPUT => self.apply_typed(),
            _ => {}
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
    fn sizes_map_to_slider_stops() {
        for (ix, &size) in STOPS.iter().enumerate() {
            assert_eq!(stop_of(size, false) as usize, ix);
            // Custom picked: there, whatever the size.
            assert_eq!(stop_of(size, true), CUSTOM);
        }
        assert_eq!(stop_of(None, false), 0);
        // Any other size is a custom one.
        assert_eq!(stop_of(Some(60_000), false), CUSTOM);
        assert_eq!(stop_of(Some(10_000_000), false), CUSTOM);
    }

    #[test]
    fn typed_sizes() {
        assert_eq!(parse_tokens("120000"), Ok(Some(120_000)));
        assert_eq!(parse_tokens(" 120,000 "), Ok(Some(120_000)));
        assert_eq!(parse_tokens("1_000_000"), Ok(Some(1_000_000)));
        assert_eq!(parse_tokens(""), Ok(None));
        assert_eq!(parse_tokens("0"), Ok(None));
        assert!(parse_tokens("120k").is_err());
        assert!(parse_tokens("-1").is_err());
    }

    #[test]
    fn knows_a_compact() {
        assert!(is_compact("/compact"));
        assert!(is_compact(" /compact keep the plan "));
        assert!(!is_compact("/compactify"));
        assert!(!is_compact("please /compact"));
    }
}
