//! Token usage: cost, tokens and prompt cache across threads (overview) and
//! turn by turn for a single thread, and what the cache saved in dollars.
//!
//! - **The pane** ([`pane`], `hal.usage:overview`, `hal.usage:<thread>`, or
//!   `hal.usage:follow`): *Token usage* (⌥⌘U, ⌘K, or a new pane's launcher
//!   `hal.usage:new`) opens the cross-thread overview ([`overview`], Today by
//!   default, with 7d/30d/All and project/provider filters). Clicking any
//!   thread drills into its turn-by-turn timeline (`hal.usage:<thread>`), with
//!   a back button (`/` or `⌫`) to return to the overview.
//! - **The summary** (`summary`, props `{"thread": …}`): cost, saved by
//!   cache, hit rate and the subagents' share, with a button that opens the
//!   pane directly on that thread's timeline. The conversation's drawer mounts
//!   it in its Session section.
//!
//! The conversation mounts the summary only while this plugin extends its
//! [`SESSION`] point; without it, Session shows its own Cost row.
//!
//! The figures come from `host::token_usage` and the transcript (user
//! messages, `turn-end` costs, `/compact` notes); [`model`] works them out.
//! They're worked out again only when an item is added, a turn starts or
//! ends, or the token log's revision moves; not while a reply streams into
//! its item. Panes keep their chart until that or the view changes, so a
//! streaming thread renders the same nodes, and the host draws nothing,
//! until a request lands. `hal call hal.usage stats` counts both.

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::Panes,
    util::format_cost,
    *,
};

mod allowance;
mod fixture;
mod model;
mod overview;
mod pane;
mod phone;
mod timeline;

use model::{
    Axis, Input, ModelIn, ModelPriceEntry, ModelRate, RequestIn, Tokens, TurnIn, TurnMetaInput,
    TurnStatus, Usage, UserIn,
};
use pane::{PaneView, Source};

const ID: &str = "hal.usage";
/// The kind of reference the pane shows (see [`Source`]).
const KIND: &str = "hal.usage";
const PANE: &str = "pane";
const ALLOWANCE_PANEL: &str = "allowance";
const SUMMARY: &str = "summary";
pub(crate) const CARD: &str = "card";
/// The pane's title, and its command's, so ⌘K lists them as one row.
const PANE_TITLE: &str = "Token usage";
/// The phone drawer entry's title for the standalone Allowance panel.
const ALLOWANCE_TITLE: &str = "Allowance";
const LAYOUTS: &str = "hal.layouts";
const CONVERSATION: &str = "hal.conversation";
/// The conversation's Session section mounts what extends this point.
const SESSION: &str = "hal.conversation/session";
/// Where the units choice is kept (set when tokens).
const UNITS_KEY: &str = "units-tokens";
/// How Claude Code frames a subagent's report it hands back as a user message.
const HANDBACK: &str = "[Subagent hand-back]";
/// Said wherever the fixture's made-up usage is shown.
const FAKE_NOTE: &str = "Made-up usage (fixture)";
/// How wide a squeezed idle gap is (px).
const GAP_PX: f64 = 28.;

/// Keys taken while a pane has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 28] = [
    ("prev", "Token usage: Previous bar", &["left", "h"]),
    ("next", "Token usage: Next bar", &["right", "l"]),
    ("first", "Token usage: First bar", &["home"]),
    ("last", "Token usage: Last bar", &["end"]),
    ("expand", "Token usage: Expand turn, open thread or confirm reset", &["enter"]),
    ("goto", "Token usage: Go to the conversation", &["g"]),
    ("units", "Token usage: Show dollars or tokens", &["t"]),
    ("follow", "Token usage: Follow the thread you're in", &["f"]),
    ("this-thread", "Token usage: Stay on this thread", &["p"]),
    ("overview", "Token usage: Back to overview", &["/", "backspace"]),
    ("range-today", "Token usage: Overview — Today", &["1"]),
    ("range-7d", "Token usage: Overview — Last 7 days", &["2"]),
    ("range-30d", "Token usage: Overview — Last 30 days", &["3"]),
    ("range-all", "Token usage: Overview — All time", &["4"]),
    ("list-up", "Token usage: Previous item in list or menu", &["k"]),
    ("list-down", "Token usage: Next item in list or menu", &["j"]),
    ("prev-marker", "Token usage: Previous marker (message, compaction, model)", &[","]),
    ("next-marker", "Token usage: Next marker (message, compaction, model)", &["."]),
    ("menu", "Token usage: Pick a thread or view", &["m"]),
    // Only while the thread menu, Thread timeline or Allowance tab is open
    // (or Esc clears a filter / cancels confirm): otherwise the arrows scroll the pane.
    ("menu-up", "Token usage: Previous item (arrow)", &["up"]),
    ("menu-down", "Token usage: Next item (arrow)", &["down"]),
    ("close-menu", "Token usage: Close menu, clear filters or cancel confirm", &["escape"]),
    // Only while the Allowance tab is active.
    ("allowance-refresh", "Allowance: Refresh focused provider", &["r"]),
    ("allowance-refresh-all", "Allowance: Refresh all providers", &["shift-r"]),
    ("allowance-reset", "Allowance: Reset (confirm, or open the provider's)", &["x"]),
    ("allowance-clear-cooldown", "Allowance: Clear cooldown", &["c"]),
    ("allowance-check-again", "Allowance: Check reset attempt again", &["a"]),
    ("allowance-toggle", "Allowance: Toggle folded row", &["space"]),
];
/// Keys taken only while a pane's thread menu is open (or in Allowance / active
/// filter / reset confirm): otherwise the arrows scroll the pane.
const MENU_ONLY: [&str; 3] = ["menu-up", "menu-down", "close-menu"];
/// Keys taken only while the Allowance tab is shown.
const ALLOWANCE_ONLY: [&str; 6] = [
    "allowance-refresh",
    "allowance-refresh-all",
    "allowance-reset",
    "allowance-clear-cooldown",
    "allowance-check-again",
    "allowance-toggle",
];

/// A thread's usage, worked out, and what it was worked out from.
#[derive(Default)]
struct ThreadData {
    /// When this changes, work it out again.
    stamp: Option<Stamp>,
    /// What the transcript's items are, read once each.
    seen: HashMap<u64, Seen>,
    usage: Usage,
    axis: Option<Axis>,
    /// Made-up usage (see [`fixture`]), from this time.
    fixture: Option<u64>,
    /// What's shown is the fixture's.
    fake: bool,
    /// Set whenever `usage` is worked out again ([`next_version`]).
    version: u64,
}

/// What a thread's usage was worked out from, in brief: the transcript's
/// length and its last item, whether a turn runs, the token log's revision
/// (usage lands with no item changing), and whether the fixture is on.
/// Not the last item's revision: it moves on every flush of a streaming
/// reply, and nothing read here changes in place (items are read once, by
/// id; a `/compact`'s note is read again on every rebuild).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    items: usize,
    last_item: u64,
    running: bool,
    revision: u64,
    pricing_revision: u64,
    fixture: FixtureMode,
}

/// A `turn-end` item's fields relevant to usage reconciliation.
#[derive(Clone)]
struct SeenEnd {
    at_ms: Option<u64>,
    cost: Option<f64>,
    output_tokens: Option<u64>,
    is_error: bool,
    subtype: String,
}

/// An item, as far as usage goes.
#[derive(Clone)]
enum Seen {
    User(UserIn),
    End(SeenEnd),
    Other,
}

/// Dev fixture mode (`hal call hal.usage fixture on|long|off`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FixtureMode {
    #[default]
    Off,
    Short,
    Long,
}

#[derive(Default)]
struct UsagePlugin {
    threads: HashMap<String, ThreadData>,
    panes: Panes<PaneView>,
    /// Default units for new panes: bars in tokens rather than dollars.
    tokens: bool,
    keys: keys::ViewKeys,
    /// The pane that last handled an event.
    view: Option<u64>,
    /// Give the next pane drawn the keyboard (just opened, or switched).
    focus_next: bool,
    /// What the catalog lists now: (reference, title, detail) each.
    published: Option<Vec<(String, String, String)>>,
    /// The pane command's key, as shown (none until read; cleared when keys change).
    open_key: Option<String>,
    /// Made-up usage for threads the host has none for (`fixture on|long`): a
    /// dev switch, kept in memory only, so a reload turns it off.
    fixture: FixtureMode,
    /// Last `(menu, filter, allowance, confirm, thread_tab)` flags used to claim conditional keys.
    claimed_keys: Option<(bool, bool, bool, bool, bool)>,
    /// Per-view state for remote phone/tablet mounts, isolated from desktop's
    /// `host::views()` / `ViewsChanged` pruning.
    remote_panes: HashMap<u64, phone::RemotePane>,
    remote_tick: u64,
    /// Shared state for the Allowance tab, Settings card and countdown timer.
    pub(crate) allowance: allowance::AllowanceState,
}

/// How often the costly steps ran (`stats`), to check that streaming
/// doesn't redo them.
pub(crate) struct Stats {
    pub builds: AtomicU64,
    pub charts: AtomicU64,
    pub renders: AtomicU64,
}

pub(crate) static STATS: Stats =
    Stats { builds: AtomicU64::new(0), charts: AtomicU64::new(0), renders: AtomicU64::new(0) };

impl Plugin for UsagePlugin {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Token usage")
            .description(
                "Cost, tokens and prompt cache across threads and turn by turn, and what the cache saved",
            )
            .panel(PANE, PANE_TITLE)
            .on_phone_in(PANE, PanelScope::App)
            .panel_icon(PANE, "columns")
            .panel(ALLOWANCE_PANEL, ALLOWANCE_TITLE)
            .phone_only_in(ALLOWANCE_PANEL, PanelScope::App)
            .panel_icon(ALLOWANCE_PANEL, "sliders")
            .viewer(KIND, PANE)
            .panel(SUMMARY, "Token usage: summary")
            // A line in the conversation's Session section, for its thread.
            .embedded(SUMMARY)
            .panel(CARD, "Token usage: allowance card")
            // Embedded in Settings › Providers (a paired computer's too), not a pane.
            .embedded(CARD)
            .command("open-pane", PANE_TITLE, Some("alt-cmd-u"))
            .command_keywords(
                "open-pane",
                &["usage", "tokens", "cost", "spend", "billing", "charts", "overview"],
            )
            .command("open-allowance", "Usage: Allowance", None)
            .command_keywords(
                "open-allowance",
                &["allowance", "quota", "limits", "rate limit", "reset", "usage"],
            )
            .command("refresh-allowance", "Token usage: Refresh allowance", None)
            .command_on_phone("refresh-allowance");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        self.tokens = host::kv_get(UNITS_KEY).is_some();
        host::extend(&[Extension {
            point: SESSION.into(),
            panel: SUMMARY.into(),
            title: PANE_TITLE.into(),
            icon: "columns".into(),
            summary: String::new(),
            order: 0,
        }]);
        self.publish();
        Self::declare_plugin();
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match (method, args.as_slice()) {
            // A dev switch: made-up usage for threads the host has none for.
            ("fixture", [mode]) => {
                let (next, label) = match mode.as_str() {
                    "on" => (FixtureMode::Short, "on"),
                    "long" => (FixtureMode::Long, "long"),
                    "off" => (FixtureMode::Off, "off"),
                    _ => return Err("Usage: fixture on|long|off".into()),
                };
                self.fixture = next;
                self.threads.clear();
                host::request_render();
                Ok(format!("Fixture {label}."))
            }
            ("fixture", _) => Err("Usage: fixture on|long|off".into()),
            // `hal quota`: every account's allowance, as text or JSON.
            ("quota", args) => Self::quota(args),
            ("turns", [thread]) => Ok(self.turns_report(thread)),
            ("turns", _) => Err("Usage: turns <thread>".into()),
            // How often renders, model builds and chart builds ran so far.
            ("stats", []) => Ok(format!(
                "renders {} · model builds {} · charts built {}",
                STATS.renders.load(Relaxed),
                STATS.builds.load(Relaxed),
                STATS.charts.load(Relaxed),
            )),
            _ => Err(format!("This plugin has no method \"{method}\".")),
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        STATS.renders.fetch_add(1, Relaxed);
        self.declare_view(view);
        match view.surface.as_str() {
            PANE if phone::is_touch_form_factor(view.form_factor) => self.phone_pane(view),
            PANE => self.pane(view),
            ALLOWANCE_PANEL if phone::is_touch_form_factor(view.form_factor) => {
                self.phone_allowance_panel(view)
            }
            SUMMARY => match prop(view, "thread").filter(|t| !t.is_empty()) {
                Some(thread) => self.summary(&thread),
                None => div(),
            },
            CARD => self.allowance_card(view),
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match &event {
            UiEvent::Timer(token) => {
                self.on_allowance_timer(token);
                return;
            }
            UiEvent::Command(command) => {
                match command.as_str() {
                    "open-pane" => self.open_pane(None, None),
                    "open-allowance" => self.open_allowance(),
                    "refresh-allowance" => self.refresh_allowance_all(None),
                    _ => {}
                }
                return;
            }
            _ => {}
        }
        if let Some(view) = view.filter(|v| {
            matches!(v.surface.as_str(), PANE | ALLOWANCE_PANEL)
                && phone::is_touch_form_factor(v.form_factor)
        }) {
            if let UiEvent::Action(action) = event {
                self.phone_action(view.id, &action);
            }
            return;
        }
        if let Some(view) = view.filter(|v| v.surface == PANE) {
            self.panes.learn(view.id);
            let switched = self.view != Some(view.id);
            self.view = Some(view.id);
            if switched {
                self.sync_keys();
            }
        }
        match event {
            UiEvent::Action(action) => self.action(view, &action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&input, &key),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => {
                let views = hal_sdk::panes::all_views();
                let dropped =
                    self.panes.sync_views_matching(&views, |v| v.plugin == ID && v.surface == PANE);
                for (_, mut pane) in dropped {
                    if let Some(scene) = pane.scene.take() {
                        host::clear_vector_scene(&scene);
                    }
                    pane.overview.clear_scenes();
                }
                // Off-screen panes keep their zoom, scroll, selection and
                // expanded turns, but drop their vector scenes until shown again.
                let on_screen: std::collections::HashSet<&str> = views
                    .iter()
                    .filter(|v| v.plugin == ID && v.surface == PANE && !v.slot.is_empty())
                    .map(|v| v.slot.as_str())
                    .collect();
                for (slot, pane) in self.panes.iter_slots_mut() {
                    if !on_screen.contains(slot) {
                        pane.chart = None;
                        if let Some(scene) = pane.scene.take() {
                            host::clear_vector_scene(&scene);
                        }
                        pane.overview.clear_scenes();
                        pane.menu = false;
                    }
                }
                self.sync_allowance_views(&views);
                self.forget_threads();
                self.publish();
            }
            HostEvent::ChannelChanged(ch) if ch == hal_sdk::allowance::CHANNEL => {
                self.on_allowance_channel_changed();
            }
            HostEvent::PluginsChanged => {
                self.allowance.invalidate_providers();
            }
            HostEvent::ThreadDeleted(thread) => {
                self.threads.remove(&thread);
            }
            HostEvent::KeybindingsChanged => {
                self.keys.invalidate();
                self.claimed_keys = None;
                self.open_key = None;
                host::request_render();
            }
            _ => {}
        }
    }
}

impl UsagePlugin {
    /// Plugin-wide interests for `on_host_event` (views, keys, plugins,
    /// deleted threads and allowance channel). Per-view `subscribe_view`
    /// handles `Topic::Models` and `Topic::ThreadItems`.
    fn declare_plugin() {
        interests::subscribe(&[
            Interest::all(Topic::Views),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Plugins),
            Interest::all(Topic::Threads),
            Interest::channels([hal_sdk::allowance::CHANNEL]),
        ]);
    }

    /// Narrow per-view subscriptions keep the cross-thread overview from
    /// re-rendering while unrelated threads stream.
    fn declare_view(&self, view: &ViewInfo) {
        let allowance_ch = Interest::channels([hal_sdk::allowance::CHANNEL]);
        match view.surface.as_str() {
            PANE if phone::is_touch_form_factor(view.form_factor) => {
                let source =
                    self.remote_panes.get(&view.id).map_or(&Source::Overview, |r| &r.source);
                match source {
                    Source::Thread(thread) => {
                        let own = vec![thread.clone()];
                        interests::subscribe_view(
                            view.id,
                            &[
                                Interest::all(Topic::Models),
                                Interest::threads(Topic::Threads, own.clone()),
                                Interest::threads(Topic::ThreadItems, own),
                            ],
                        );
                    }
                    Source::Allowance => {
                        interests::subscribe_view(
                            view.id,
                            &[Interest::all(Topic::Models), allowance_ch],
                        );
                    }
                    Source::Overview | Source::Launcher | Source::Follow => {
                        interests::subscribe_view(view.id, &[Interest::all(Topic::Models)]);
                    }
                }
            }
            PANE => match Source::of(view) {
                Source::Overview | Source::Launcher => {
                    let menu_open = self.panes.get(view.id).is_some_and(|p| p.menu);
                    let mut view_interests = vec![
                        Interest::all(Topic::Views),
                        Interest::all(Topic::Keybindings),
                        Interest::all(Topic::Models),
                    ];
                    if menu_open {
                        view_interests.push(Interest::all(Topic::Threads));
                    }
                    interests::subscribe_view(view.id, &view_interests);
                }
                Source::Allowance => {
                    interests::subscribe_view(
                        view.id,
                        &[
                            Interest::all(Topic::Views),
                            Interest::all(Topic::Keybindings),
                            Interest::all(Topic::Models),
                            allowance_ch,
                        ],
                    );
                }
                source => {
                    let own: Vec<String> = source.thread().into_iter().collect();
                    interests::subscribe_view(
                        view.id,
                        &[
                            Interest::all(Topic::Views),
                            Interest::all(Topic::Keybindings),
                            Interest::all(Topic::Threads),
                            Interest::all(Topic::Models),
                            Interest::threads(Topic::ThreadItems, own),
                        ],
                    );
                }
            },
            SUMMARY => {
                let own: Vec<String> =
                    prop(view, "thread").filter(|t| !t.is_empty()).into_iter().collect();
                interests::subscribe_view(
                    view.id,
                    &[
                        Interest::all(Topic::Keybindings),
                        Interest::all(Topic::Models),
                        Interest::threads(Topic::Threads, own.clone()),
                        Interest::threads(Topic::ThreadItems, own),
                        allowance_ch,
                    ],
                );
            }
            ALLOWANCE_PANEL => {
                interests::subscribe_view(view.id, &[Interest::all(Topic::Models), allowance_ch]);
            }
            CARD => {
                interests::subscribe_view(
                    view.id,
                    &[Interest::all(Topic::Views), Interest::all(Topic::Models), allowance_ch],
                );
            }
            _ => {}
        }
    }

    /// Drop the threads no view shows any more (also when a following pane
    /// moves to another thread).
    pub(crate) fn forget_threads(&mut self) {
        let mut shown: Vec<String> = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID)
            .filter_map(|v| {
                if v.surface == SUMMARY {
                    return json::Value::parse(&v.props)?
                        .get("thread")?
                        .as_str()
                        .map(str::to_owned);
                }
                let id = Ref::parse(&v.reference)?.id_of(KIND)?.to_owned();
                match Source::parse(&id) {
                    Source::Thread(thread) => Some(thread),
                    Source::Follow => pane::followed(),
                    Source::Overview | Source::Allowance | Source::Launcher => None,
                }
            })
            .collect();
        for remote in self.remote_panes.values() {
            if let Source::Thread(thread) = &remote.source {
                shown.push(thread.clone());
            }
        }
        self.threads.retain(|t, _| shown.contains(t));
    }

    /// The thread's usage, worked out again if its transcript changed.
    fn data(&mut self, thread: &str) -> &ThreadData {
        self.data_with(thread, false)
    }

    fn data_with(&mut self, thread: &str, load_if_unloaded: bool) -> &ThreadData {
        // Only `User` and `TurnEnd` items affect usage reconciliation: skipping
        // `Assistant`/`Tool`/`Thinking` avoids fetching 85–95% of items and keeps
        // streaming deltas from busting `stamp`. In render paths (`!load_if_unloaded`),
        // `None` means history is loading and `Topic::ThreadItems` will re-render;
        // CLI calls (`turns_report`) fall back to `thread_items` so the first call
        // doesn't return an empty report for an unloaded thread.
        let keys = match host::thread_items_of(thread, &[ItemKind::User, ItemKind::TurnEnd], &[]) {
            Some(keys) => keys,
            None if load_if_unloaded => host::thread_items(thread),
            None => return self.threads.entry(thread.to_owned()).or_default(),
        };
        let running = host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
        // `token-usage` copies the whole log: read it only when its
        // revision moved (or the transcript did).
        let fixture_mode = self.fixture;
        let stamp = Stamp {
            items: keys.len(),
            last_item: keys.last().map_or(0, |k| k.id),
            running,
            revision: host::token_usage_revision(thread),
            pricing_revision: host::pricing_revision(),
            fixture: fixture_mode,
        };
        let data = self.threads.entry(thread.to_owned()).or_default();
        if data.stamp == Some(stamp) {
            return data;
        }
        data.stamp = Some(stamp);
        populate_seen(
            &keys,
            &mut data.seen,
            |id| host::thread_item(thread, id),
            |id| host::item_time(thread, id),
        );
        let mut users: Vec<UserIn> = Vec::new();
        let mut ends: Vec<(u64, SeenEnd)> = Vec::new();
        for key in &keys {
            match data.seen.get(&key.id) {
                Some(Seen::User(user)) => {
                    let mut user = user.clone();
                    // A `/compact` the app ran says how the context changed;
                    // a message that merely says "/compact" doesn't.
                    if user.text.trim_start().starts_with("/compact") {
                        let (before, after) = compact_meta(thread, key.id);
                        if before.is_some() || after.is_some() {
                            user.compact = Some((before, after));
                        }
                    }
                    users.push(user);
                }
                Some(Seen::End(end)) => ends.push((key.id, end.clone())),
                _ => {}
            }
        }
        let mut recorded = host::token_usage(thread);
        let mut turn_log = host::thread_turns(thread);
        let provider = host::thread_provider(thread).unwrap_or_else(|| "hal.claude".into());
        data.fake = fixture_mode != FixtureMode::Off
            && recorded.requests.is_empty()
            && recorded.turns.is_empty();
        if data.fake {
            let lookback = if fixture_mode == FixtureMode::Long { 14 * 3600 } else { 3 * 3600 };
            let t0 = *data
                .fixture
                .get_or_insert_with(|| host::now().saturating_sub(lookback).saturating_mul(1000));
            let (fake, fake_users) = match fixture_mode {
                FixtureMode::Long => fixture::build_long(t0),
                FixtureMode::Short | FixtureMode::Off => fixture::build(t0),
            };
            recorded = fake;
            turn_log = ThreadTurnLog {
                turns: Vec::new(),
                request_turns: Vec::new(),
                turn_summary_turns: Vec::new(),
                forked_from_item: None,
            };
            users = fake_users;
            ends.clear();
        }
        let mut input = input_from(thread, &provider, running, &recorded, &turn_log, &ends, users);
        if !data.fake {
            input.prices = convert_prices(&host::thread_model_prices(thread));
        }
        data.usage = model::build(&input);
        STATS.builds.fetch_add(1, Relaxed);
        data.version = next_version();
        data.axis = (!data.usage.is_empty()).then(|| Axis::new(&data.usage, GAP_PX));
        data
    }

    /// `turns <thread>`: each turn's figures, against what its `turn-end`
    /// says it cost.
    fn turns_report(&mut self, thread: &str) -> String {
        let usage = &self.data_with(thread, true).usage;
        let cost = |c: Option<f64>| c.map_or_else(|| "—".to_owned(), format_cost);
        let mut out = vec![format!(
            "{} turns · cost {} (main {}, subagents {}) · saved {}",
            usage.turns.len(),
            cost(usage.cost()),
            cost(usage.main.cost),
            cost(usage.sub.cost),
            cost(usage.saved()),
        )];
        for (i, t) in usage.turns.iter().enumerate() {
            let main = t.main_requests().count();
            out.push(format!(
                "{:>3}  item {:<6} turn-end {:<9} counted {:<9} main {:<9} subagents {:<9} \
                 requests {main}+{} models {}",
                i + 1,
                t.item.map_or_else(|| "running".to_owned(), |i| i.to_string()),
                cost(t.reported),
                cost(t.cost()),
                cost(t.main.cost),
                cost(t.sub.cost),
                t.requests.len() - main,
                t.models.join(","),
            ));
        }
        out.join("\n")
    }

    /// The summary in the drawer's Session section.
    fn summary(&mut self, thread: &str) -> El {
        // The provider's own cost panel (Codex's), if it has one, from the
        // cached provider list.
        let names = self.allowance.provider_names();
        let cost_panel =
            host::thread_provider(thread).and_then(|p| names.cost_panel(&p).map(str::to_owned));
        let total = host::thread(thread).map_or(0., |t| t.total_cost);
        let key = self.open_key.get_or_insert_with(|| command_key("open-pane")).clone();
        let data = self.data(thread);
        let (usage, fake) = (&data.usage, data.fake);
        // The pane's figure: the thread's running total adds up turn-ends,
        // and older ones that resumed a session counted it again.
        let total = usage.cost().unwrap_or(total);
        let row = |label: &str, value: El| {
            div()
                .flex_row()
                .items_start()
                .gap(12.)
                .child(div().w(56.).flex_none().text_color("text-faint").child(label.to_owned()))
                .child(div().flex_1().min_w_0().text_color("text").child(value))
        };
        let est = usage.has_estimated_usd();
        let mut cost = div().flex_col().gap(2.);
        if let Some(panel) = cost_panel.filter(|_| !fake) {
            cost =
                cost.child(mount(Ref::panel(panel), "provider-cost", props(&[("thread", thread)])));
            if let Some(c) = usage.cost()
                && est
            {
                cost = cost.child(
                    sel_text(format!("~{} (est.)", format_cost(c))).text_color("text-muted"),
                );
            }
            let tokens = sub_tokens(&usage.main.tokens);
            if tokens > 0 {
                cost = cost.child(
                    text(format!("{} main-thread tokens", util::format_tokens(tokens)))
                        .text_color("text-muted"),
                );
            }
        } else if est && let Some(c) = usage.cost() {
            cost = cost.child(sel_text(format!("~{} (est.)", format_cost(c))));
        } else if usage.cost().is_none() && total <= 0. {
            // Nothing reported or priced: no cost, not $0.
            cost = cost.child(sel_text("—"));
        } else {
            cost = cost.child(sel_text(format_cost(total)));
        }
        let mut cache = Vec::new();
        if usage.has_cache {
            // Subagents' included, as in the pane.
            if let Some(saved) = usage.saved() {
                cache.push(format!("saved {} by cache", display_signed_cost(saved, est)));
            }
            if let Some(rate) = usage.main.tokens.hit_rate() {
                cache.push(format!("{:.0}% hit rate", rate * 100.));
            }
        }
        if !cache.is_empty() {
            cost = cost.child(div().text_color("text-muted").child(cache.join(" · ")));
        }
        let sub =
            (!usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.)).then(|| {
                let mut parts = Vec::new();
                if let Some(c) = usage.sub.cost {
                    parts.push(display_cost(c, est));
                }
                if usage.has_cache
                    && let Some(s) = usage.sub.saved
                {
                    parts.push(format!("saved {}", display_signed_cost(s, est)));
                }
                parts
                    .push(format!("{} tokens", util::format_tokens(sub_tokens(&usage.sub.tokens))));
                parts.join(" · ")
            });
        let tip = if key.is_empty() {
            "Open the thread's token usage timeline".to_owned()
        } else {
            format!("Open the thread's token usage timeline ({key})")
        };
        let allowance_row = self.session_allowance_row(thread);
        div()
            .flex_col()
            .gap(10.)
            .text_xs()
            .when(fake, |d| d.child(row("", div().text_color("warning").child(FAKE_NOTE))))
            .child(row("Cost", cost))
            .when_some(sub, |d, sub| {
                d.child(row("Subagents", div().text_color("text-muted").child(sub)))
            })
            .when_some(allowance_row, El::child)
            .child(row(
                "",
                div().flex_row().child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(8.)
                        .py(3.)
                        .rounded(6.)
                        .border_1()
                        .border_color("border")
                        .text_color("text-muted")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .cursor_pointer()
                        .tooltip(tip)
                        .on_click(action("open-thread", thread))
                        .child(icon("columns").size(12.))
                        .child("Open timeline")
                        .when(!key.is_empty(), |d| d.child(text(key).text_color("text-faint"))),
                ),
            ))
    }

    /// *Token usage*: the cross-thread overview by default, or (from a
    /// summary in the conversation drawer) that thread's timeline as a tab in
    /// its pane.
    fn open_pane(&mut self, view: Option<&ViewInfo>, thread: Option<&str>) {
        self.focus_next = true;
        if let Some(thread) = thread {
            let reference = Source::Thread(thread.to_owned()).reference();
            workspace::open_in_thread_tab(view.map(|v| v.id), thread, &reference);
        } else {
            host::open(&Source::Overview.reference(), Placement::Auto);
        }
    }

    /// Open the Usage pane directly on the Allowance tab.
    fn open_allowance(&mut self) {
        self.focus_next = true;
        host::open(&Source::Allowance.reference(), Placement::Auto);
    }

    /// List the pane's launcher in the catalog, and name the panes open
    /// (their tabs' titles).
    fn publish(&mut self) {
        let prefix = format!("{KIND}:");
        let mut shown: Vec<(String, String, String)> = vec![(
            Source::Launcher.reference(),
            PANE_TITLE.to_owned(),
            "Cost, tokens and cache across threads".to_owned(),
        )];
        let mut refs: Vec<String> = host::views()
            .into_iter()
            .map(|v| v.reference)
            .chain(host::offscreen())
            .filter(|r| r.starts_with(&prefix))
            .collect();
        refs.sort();
        refs.dedup();
        for reference in refs {
            let source = Source::parse(reference.strip_prefix(&prefix).unwrap_or_default());
            let (title, detail) = match &source {
                Source::Launcher => continue,
                Source::Overview => {
                    (PANE_TITLE.to_owned(), "Cost, tokens and cache across threads".to_owned())
                }
                Source::Allowance => (
                    format!("{PANE_TITLE} · Allowance"),
                    "Provider rate-limit windows and reset credits".to_owned(),
                ),
                Source::Follow => {
                    (format!("{PANE_TITLE} · Following"), "Follows the thread you're in".to_owned())
                }
                Source::Thread(thread) => {
                    let name = host::thread(thread)
                        .and_then(|t| t.title)
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| "Untitled thread".into());
                    (format!("{PANE_TITLE} · {name}"), name)
                }
            };
            shown.push((reference, title, detail));
        }
        if self.published.as_ref() == Some(&shown) {
            return;
        }
        let keywords: Vec<String> =
            ["usage", "tokens", "cost", "spend", "billing", "charts", "overview"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let entries: Vec<CatalogEntry> = shown
            .iter()
            .map(|(reference, title, detail)| CatalogEntry {
                reference: reference.clone(),
                title: title.clone(),
                icon: Some("columns".into()),
                detail: Some(detail.clone()),
                keywords: keywords.clone(),
                ..Default::default()
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(shown);
    }

    /// Read our keys and claim them (the menu's arrows only while a menu,
    /// Thread timeline, or Allowance is open; `escape` also while an overview
    /// filter or reset confirm is active; Allowance keys only while an
    /// Allowance tab is active).
    fn sync_keys(&mut self) {
        let menu = self.panes.values().any(|p| p.menu);
        let filter =
            self.panes.values().any(|p| p.source == Source::Overview && p.overview.has_filter());
        let active_pane = host::focused_view()
            .and_then(|v| self.panes.get(v))
            .or_else(|| self.view.and_then(|v| self.panes.get(v)));
        let allowance_tab = active_pane.map_or_else(
            || self.panes.values().any(|p| p.source == Source::Allowance),
            |p| p.source == Source::Allowance,
        );
        let thread_tab = active_pane.map_or_else(
            || self.panes.values().any(|p| matches!(p.source, Source::Thread(_) | Source::Follow)),
            |p| matches!(p.source, Source::Thread(_) | Source::Follow),
        );
        let allowance_confirm = self.allowance.confirm.is_some();
        let state = (menu, filter, allowance_tab, allowance_confirm, thread_tab);
        if self.claimed_keys != Some(state) {
            self.claimed_keys = Some(state);
            self.keys.sync_filtered(&KEYS, |name| {
                if name == "close-menu" {
                    menu || filter || allowance_confirm
                } else if MENU_ONLY.contains(&name) {
                    menu || allowance_tab || thread_tab
                } else if ALLOWANCE_ONLY.contains(&name) {
                    allowance_tab
                } else {
                    true
                }
            });
        }
    }

    fn key(&mut self, input: &InputState, key: &str) {
        let Some(name) = self.keys.resolve(&KEYS, input, key) else {
            return;
        };
        // Only pass a raw stroke for local key presses; remote presses arrive
        // already resolved by declared name.
        let local_key = if input.text.is_empty() { key } else { "" };
        if let Some(view) = self.view {
            self.pane_key(view, name, local_key);
        }
    }

    fn action(&mut self, view: Option<&ViewInfo>, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "open-thread" => self.open_pane(view, Some(arg)),
            "open-allowance" => self.open_allowance(),
            "units" => {
                let target = view.map(|v| v.id).or(self.view);
                self.toggle_tokens(target);
            }
            _ => {
                if let Some(view) = view {
                    if view.surface == CARD {
                        let is_phone = phone::is_touch_form_factor(view.form_factor);
                        self.allowance_action(view.id, is_phone, name, arg);
                    } else {
                        self.pane_action(view.id, name, arg);
                    }
                }
            }
        }
    }

    fn toggle_tokens(&mut self, view: Option<u64>) {
        let on = match view.and_then(|v| self.panes.get(v)) {
            Some(p) => !p.tokens,
            None => !self.tokens,
        };
        if let Some(v) = view
            && let Some(pane) = self.panes.get_mut(v)
        {
            pane.tokens = on;
        }
        self.tokens = on;
        host::kv_set(UNITS_KEY, on.then_some("on"));
        host::request_render();
    }
}

/// A version no thread's data has had: panes cache their chart by it, and
/// a thread's data can be dropped and worked out afresh (the fixture
/// switched), so a per-thread count would repeat.
fn next_version() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Fetch any uncached `User`/`TurnEnd` items in `keys` into `seen`.
fn populate_seen(
    keys: &[ItemKey],
    seen: &mut HashMap<u64, Seen>,
    mut read_item: impl FnMut(u64) -> Option<Item>,
    mut read_time: impl FnMut(u64) -> Option<u64>,
) {
    for key in keys {
        let Entry::Vacant(slot) = seen.entry(key.id) else { continue };
        let entry = match read_item(key.id) {
            // A subagent's report handed back to Claude isn't the user's.
            Some(Item::User((text, _))) if text.starts_with(HANDBACK) => Seen::Other,
            Some(Item::User((text, _))) => match read_time(key.id) {
                Some(at) => {
                    Seen::User(UserIn { item: key.id, at_ms: at * 1000, text, compact: None })
                }
                None => Seen::Other,
            },
            Some(Item::TurnEnd(end)) => Seen::End(SeenEnd {
                at_ms: read_time(key.id).map(|s| s * 1000),
                cost: end.cost,
                output_tokens: end.output_tokens,
                is_error: end.is_error,
                subtype: end.subtype,
            }),
            _ => Seen::Other,
        };
        slot.insert(entry);
    }
}

/// The context's size before and after a `/compact`, once it's done.
fn compact_meta(thread: &str, item: u64) -> (Option<u64>, Option<u64>) {
    let meta = host::item_meta(thread, item);
    let get = |key: &str| meta.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.parse().ok());
    (get("hal.compact.pre-tokens"), get("hal.compact.post-tokens"))
}

/// The model's input from what the host recorded and the transcript:
/// `ends` are the `turn-end` items.
fn input_from(
    thread_id: &str,
    default_provider: &str,
    thread_running: bool,
    recorded: &ThreadTokenUsage,
    turn_log: &ThreadTurnLog,
    ends: &[(u64, SeenEnd)],
    users: Vec<UserIn>,
) -> Input {
    let boundary = turn_log.forked_from_item;
    let ends: Vec<(u64, SeenEnd)> =
        ends.iter().filter(|(id, _)| boundary.is_none_or(|b| *id > b)).cloned().collect();
    let users: Vec<UserIn> =
        users.into_iter().filter(|u| boundary.is_none_or(|b| u.item > b)).collect();
    Input {
        thread_id: thread_id.to_owned(),
        default_provider: default_provider.to_owned(),
        thread_running,
        requests: convert_requests(&recorded.requests, &turn_log.request_turns),
        turns: convert_turns(&recorded.turns, &turn_log.turn_summary_turns, &ends),
        turn_meta: convert_turn_meta(&turn_log.turns),
        users,
        prices: Vec::new(),
    }
}

fn convert_prices(prices: &[ThreadModelPrice]) -> Vec<ModelPriceEntry> {
    prices
        .iter()
        .map(|p| ModelPriceEntry {
            turn_id: p.turn_id.clone(),
            model: p.model.clone(),
            effective_from: p.effective_from,
            rate: ModelRate {
                input_per_m: p.rate.input_per_m,
                output_per_m: p.rate.output_per_m,
                cache_read_per_m: p.rate.cache_read_per_m,
                cache_write_5m_per_m: p.rate.cache_write_5m_per_m,
                cache_write_1h_per_m: p.rate.cache_write_1h_per_m,
            },
        })
        .collect()
}

fn convert_requests(requests: &[RequestTokens], turn_ids: &[Option<String>]) -> Vec<RequestIn> {
    requests
        .iter()
        .enumerate()
        .map(|(ix, r)| RequestIn {
            turn_id: turn_ids.get(ix).cloned().flatten(),
            item: r.item,
            at_ms: r.at_ms,
            model: r.model.clone(),
            subagent: r.subagent.clone(),
            tokens: Tokens {
                input: r.input,
                output: r.output,
                read: r.cache_read,
                w5m: r.cache_written_5m,
                w1h: r.cache_written_1h,
            },
        })
        .collect()
}

fn convert_models(turn: &TurnTokens) -> Vec<ModelIn> {
    turn.models
        .iter()
        .map(|m| ModelIn {
            model: m.model.clone(),
            tokens: Tokens {
                input: m.input,
                output: m.output,
                read: m.cache_read,
                w5m: m.cache_written_5m,
                w1h: m.cache_written_1h,
            },
            cost: m.cost,
        })
        .collect()
}

fn convert_turns(
    recorded: &[TurnTokens],
    turn_ids: &[Option<String>],
    ends: &[(u64, SeenEnd)],
) -> Vec<TurnIn> {
    let by_item: HashMap<u64, (&TurnTokens, Option<String>)> = recorded
        .iter()
        .enumerate()
        .map(|(ix, t)| (t.item, (t, turn_ids.get(ix).cloned().flatten())))
        .collect();
    let end_items: HashSet<u64> = ends.iter().map(|(item, _)| *item).collect();
    let mut turns: Vec<TurnIn> = ends
        .iter()
        .map(|(item, end)| match by_item.get(item) {
            Some((turn, tid)) => TurnIn {
                turn_id: tid.clone(),
                item: *item,
                at_ms: Some(turn.at_ms),
                cost: end.cost,
                output_tokens: end.output_tokens,
                is_error: end.is_error,
                subtype: end.subtype.clone(),
                has_summary: true,
                models: convert_models(turn),
            },
            None => TurnIn {
                turn_id: None,
                item: *item,
                at_ms: end.at_ms,
                cost: end.cost,
                output_tokens: end.output_tokens,
                is_error: end.is_error,
                subtype: end.subtype.clone(),
                has_summary: false,
                models: Vec::new(),
            },
        })
        .collect();
    for (ix, turn) in recorded.iter().enumerate() {
        if !end_items.contains(&turn.item) {
            turns.push(TurnIn {
                turn_id: turn_ids.get(ix).cloned().flatten(),
                item: turn.item,
                at_ms: Some(turn.at_ms),
                cost: None,
                output_tokens: None,
                is_error: false,
                subtype: "success".into(),
                has_summary: true,
                models: convert_models(turn),
            });
        }
    }
    turns
}

fn convert_turn_meta(meta: &[TurnMeta]) -> Vec<TurnMetaInput> {
    meta.iter()
        .map(|m| TurnMetaInput {
            id: m.id.clone(),
            user_item: m.user_item,
            end_item: m.end_item,
            provider: m.provider.clone(),
            requested_model: m.requested_model.clone(),
            resolved_model: m.resolved_model.clone(),
            effort: m.effort.clone(),
            submitted_at_ms: m.submitted_at_ms,
            dispatched_at_ms: m.dispatched_at_ms,
            first_response_at_ms: m.first_response_at_ms,
            ended_at_ms: m.ended_at_ms,
            status: TurnStatus::parse(&m.status),
            turn_usage_reported: m.turn_usage_reported,
        })
        .collect()
}

/// The tokens a subagent used, all told.
fn sub_tokens(t: &Tokens) -> u64 {
    t.total()
}

/// "$0.12", or "−$0.03" for what cost more than it saved.
fn signed_cost(usd: f64) -> String {
    if usd < 0. { format!("−{}", format_cost(-usd)) } else { format_cost(usd) }
}

/// Format a USD amount, prefixed with `~` when estimated from pricing catalog.
fn display_cost(usd: f64, estimated: bool) -> String {
    if estimated { format!("~{}", format_cost(usd)) } else { format_cost(usd) }
}

/// Format a signed USD amount, prefixed with `~` when estimated.
fn display_signed_cost(usd: f64, estimated: bool) -> String {
    if estimated { format!("~{}", signed_cost(usd)) } else { signed_cost(usd) }
}

/// What one of our commands is bound to, as macOS shows it (`keys-for`
/// covers declared keys, not commands).
fn command_key(name: &str) -> String {
    let id = format!("{ID}/{name}");
    host::keybindings()
        .into_iter()
        .find(|k| k.id == id)
        .and_then(|k| k.keys.into_iter().next())
        .map(|k| util::pretty_keys(&k))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn populate_seen_with_filtered_keys_skips_non_usage_items() {
        // Simulated 1,000-item thread: 50 User, 50 TurnEnd, 900 Tool/Thinking/Assistant.
        let filtered_keys: Vec<ItemKey> = (1..=1000u64)
            .filter(|id| id % 20 == 1 || id % 20 == 0)
            .map(|id| ItemKey { id, rev: 1 })
            .collect();
        assert_eq!(filtered_keys.len(), 100);

        let mut seen = HashMap::new();
        let mut calls = 0usize;
        populate_seen(
            &filtered_keys,
            &mut seen,
            |id| {
                calls += 1;
                if id % 20 == 1 {
                    Some(Item::User((format!("msg {id}"), Vec::new())))
                } else {
                    Some(Item::TurnEnd(TurnEnd {
                        subtype: "success".into(),
                        cost: Some(0.01),
                        duration_ms: Some(100),
                        output_tokens: Some(50),
                        is_error: false,
                        message: None,
                    }))
                }
            },
            |id| Some(1_700_000_000 + id),
        );

        assert_eq!(calls, 100);
        assert_eq!(seen.len(), 100);
        // Re-running with the same filtered keys makes 0 additional WIT calls.
        populate_seen(
            &filtered_keys,
            &mut seen,
            |_| {
                calls += 1;
                None
            },
            |_| None,
        );
        assert_eq!(calls, 100);
    }
}

export_plugin!(UsagePlugin);
