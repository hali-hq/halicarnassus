//! Usage allowance tab, session meter, and Settings card (`hal.allowance/v1`).
//!
//! Reads retained [`allowance::Source`] publications from app-wide emitter
//! plugins via [`channels::published`], caches decoded readings in
//! [`AllowanceState`] until `HostEvent::ChannelChanged`, groups them by
//! provider and account, and renders:
//! - The **Allowance tab** in the Usage pane (`hal.usage:allowance`, desktop and phone).
//! - The **Session meter** row inside the conversation drawer (`hal.usage/summary`).
//! - The **Settings card** (`hal.usage/card`, props `{"provider": "…"}`) for
//!   Settings › Providers.
//!
//! Refresh-on-open fires at most once per mount/reappear when a reading is
//! older than 60 s. At most one 60 s timer is armed from `render` while an
//! allowance view with timestamps is on screen, so hidden views cost zero CPU.

mod model;
pub(crate) mod phone;
mod quota;
mod resets;
mod view;

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    hash::BuildHasher,
    rc::Rc,
};

use hal_sdk::{
    allowance::{self, AttemptState, Emitted, OfferKind, State},
    *,
};

pub(crate) use model::{group_by_provider, groups_status, normalize_provider};
pub(crate) use phone::{is_wide_touch, phone_allowance_body, phone_allowance_header};

use model::{
    Scope, build_summary_pills, confirm_node_id, decode_args_2, decode_args_3,
    dispatch_refresh_calls, manual_refresh_calls, navigable_keys, needs_countdown_timer,
    provider_title, read_published, refresh_source, session_meter_info, source_node_id,
    stale_refresh_calls,
};
use resets::prune_confirm;
use view::{
    AllowanceKeys, RenderCtx, allowance_header, allowance_hints, provider_card, provider_card_body,
    session_row_el, summary_strip,
};

use crate::{
    CARD, ID, PANE, UsagePlugin,
    overview::{ProviderNames, provider_name_map},
    pane::{Labels, Source as PaneSource},
};

/// Sources older than this (in seconds) trigger a refresh once when a view opens.
const STALE_REFRESH_SECS: u64 = 60;
/// Session meter dims readings older than this (in seconds).
const SESSION_STALE_SECS: u64 = 300;
/// Countdown redraw cadence (ms), armed only from `render`.
const COUNTDOWN_TICK_MS: u32 = 60_000;
/// How long an inline notice (refused input, revision changed) stays visible.
const NOTICE_TTL_SECS: u64 = 15;
/// Max content width on desktop so wide panes stay scannable.
const DESKTOP_MAX_W: f32 = 760.;

/// Stable key for an emitted source: `(plugin_id, source_id)`.
pub(crate) type SourceKey = (String, String);

/// An open in-place reset confirmation, bound to one view and source revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfirmState {
    pub view_id: u64,
    pub plugin: String,
    pub source_id: String,
    pub offer_id: String,
    pub revision: u64,
    pub kind: OfferKind,
}

/// Expiring inline notice scoped to one view and source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoticeState {
    pub view_id: u64,
    pub key: SourceKey,
    pub message: String,
    pub expires_at: u64,
}

/// Plugin-level state for allowance views (tab, Settings card, countdown timer).
#[derive(Default)]
pub(crate) struct AllowanceState {
    /// Decoded `hal.allowance/v1` publications, cleared on `ChannelChanged`
    /// and filled lazily so streaming frames don't re-decode or deep-clone.
    pub(super) published: Option<Rc<[Emitted]>>,
    /// Cached `host::providers()` display names, cleared on `PluginsChanged`
    /// and `ChannelChanged`.
    provider_names: Option<Rc<ProviderNames>>,
    /// Focused account `(plugin, source_id)` per desktop Usage pane `view_id`.
    pub focused: HashMap<u64, SourceKey>,
    /// Source to focus & scroll to the next time a desktop Allowance tab draws
    /// (set when jumping from Settings › Providers' card).
    pub pending_focus: Option<SourceKey>,
    /// Active inline reset confirm (at most one at a time, desktop Allowance tab only).
    pub confirm: Option<ConfirmState>,
    /// Folded `not-applicable` sources the user explicitly opened.
    pub unfolded: HashSet<SourceKey>,
    /// Desktop view ids currently on screen showing Allowance or a Settings card.
    pub desktop_shown: HashSet<u64>,
    /// Active 60 s countdown timer token, if armed.
    pub timer: Option<String>,
    /// Monotonic counter mixed into generated attempt ids.
    attempt_seq: u64,
    /// Brief inline notice on a source (e.g. revision changed, refused).
    pub notice: Option<NoticeState>,
}

impl AllowanceState {
    /// Cached decoded publications; fills lazily from `channels::published`.
    pub(crate) fn emitted(&mut self) -> Rc<[Emitted]> {
        Rc::clone(self.published.get_or_insert_with(|| Rc::from(read_published())))
    }

    /// Cached provider display names; fills lazily from `host::providers`.
    pub(crate) fn provider_names(&mut self) -> Rc<ProviderNames> {
        Rc::clone(self.provider_names.get_or_insert_with(|| Rc::new(provider_name_map())))
    }

    /// Clear cached publications on `HostEvent::ChannelChanged`.
    pub(crate) fn invalidate_channel(&mut self) {
        self.published = None;
        self.provider_names = None;
    }

    /// Clear cached provider names on `HostEvent::PluginsChanged`.
    pub(crate) fn invalidate_providers(&mut self) {
        self.provider_names = None;
    }

    fn set_notice(&mut self, view_id: u64, key: SourceKey, message: impl Into<String>, now: u64) {
        self.notice = Some(NoticeState {
            view_id,
            key,
            message: message.into(),
            expires_at: now.saturating_add(NOTICE_TTL_SECS),
        });
    }

    fn active_notice(&self, view_id: u64, now: u64) -> Option<(&SourceKey, &str)> {
        let n = self.notice.as_ref()?;
        (n.view_id == view_id && now < n.expires_at).then_some((&n.key, n.message.as_str()))
    }
}

// ---- Plugin integration ----------------------------------------------------

impl UsagePlugin {
    /// Build dynamic keybinding labels for the Allowance tab from user bindings.
    fn allowance_keys(&self, labels: &Labels) -> AllowanceKeys {
        AllowanceKeys {
            nav_down: keys::label("list-down"),
            nav_up: keys::label("list-up"),
            arrow_down: keys::label("menu-down"),
            arrow_up: keys::label("menu-up"),
            refresh: keys::label("allowance-refresh"),
            refresh_all: keys::label("allowance-refresh-all"),
            reset: keys::label("allowance-reset"),
            cooldown: keys::label("allowance-clear-cooldown"),
            check_again: keys::label("allowance-check-again"),
            toggle: keys::label("allowance-toggle"),
            confirm: keys::label("expand"),
            cancel: keys::label("close-menu"),
            overview: labels.overview.clone(),
        }
    }

    /// Clear the allowance cache when `hal.allowance/v1` updates; prune an open
    /// confirm only if one is currently open.
    pub(crate) fn on_allowance_channel_changed(&mut self) {
        self.allowance.invalidate_channel();
        if self.allowance.confirm.is_some() {
            let emitted = self.allowance.emitted();
            prune_confirm(&mut self.allowance.confirm, &emitted, None);
            if self.allowance.confirm.is_none() {
                self.claimed_keys = None;
            }
        }
    }

    /// Refresh all emitters, or all emitters matching `provider`, using cached
    /// channel state.
    pub(crate) fn refresh_allowance_all(&mut self, provider: Option<&str>) {
        let norm = provider.map(normalize_provider);
        let scope = norm.as_deref().map_or(Scope::All, Scope::Provider);
        self.refresh_allowance_scope(scope);
    }

    /// `quota [--json] [--refresh]`: every account's allowance, for `hal
    /// quota`. Reads the channel afresh rather than the cache, which only
    /// views keep current. With `--refresh` the answer is from before the
    /// reads it starts: ask again (as `hal quota` does) for their results.
    pub(crate) fn quota(args: &[String]) -> Result<String, String> {
        let options = quota::Options::parse(args)?;
        let emitted = read_published();
        let now = host::now();
        if options.refresh {
            dispatch_refresh_calls(stale_refresh_calls(&emitted, Scope::All, now));
        }
        let names = crate::overview::provider_name_map();
        Ok(if options.json {
            quota::report(&emitted, &names, now).to_string()
        } else {
            quota::text(&emitted, &names, now)
        })
    }

    fn refresh_allowance_scope(&mut self, scope: Scope<'_>) {
        let emitted = self.allowance.emitted();
        dispatch_refresh_calls(manual_refresh_calls(&emitted, scope));
    }

    /// Render the one-line Allowance row for `hal.usage/summary` (conversation
    /// drawer Session section). Uses cached publications and provider names so
    /// streaming `ThreadItems` frames never re-decode the channel.
    pub(crate) fn session_allowance_row(&mut self, thread: &str) -> Option<El> {
        let provider = host::thread_provider(thread).unwrap_or_else(|| "hal.claude".to_owned());
        let emitted = self.allowance.emitted();
        if emitted.is_empty() {
            return None;
        }
        let names = self.allowance.provider_names();
        let meter = session_meter_info(&emitted, &provider, host::now(), &names)?;
        Some(session_row_el(meter))
    }

    /// Arm the single 60 s countdown timer from `render` when any displayed
    /// source has relative timestamps and no timer is already pending.
    pub(crate) fn arm_allowance_timer(&mut self, sources: &[Emitted]) {
        if self.allowance.timer.is_none() && needs_countdown_timer(sources) {
            let token = timer_token("allowance-tick");
            host::set_timer(COUNTDOWN_TICK_MS, &token);
            self.allowance.timer = Some(token);
        }
    }

    /// Handle the 60 s countdown timer tick. Does not re-arm here: if an
    /// allowance view is still on screen, its next `render` re-arms it;
    /// otherwise timers stop completely.
    pub(crate) fn on_allowance_timer(&mut self, token: &str) {
        if self.allowance.timer.as_deref() == Some(token) {
            self.allowance.timer = None;
        }
    }

    /// Reconcile desktop allowance view tracking when `HostEvent::ViewsChanged`
    /// fires, so closing or switching off-screen resets refresh-on-open.
    pub(crate) fn sync_allowance_views(&mut self, views: &[ViewEntry]) {
        let active: HashSet<u64> = views
            .iter()
            .filter(|v| {
                v.plugin == ID
                    && (v.surface == CARD
                        || (v.surface == PANE
                            && Ref::parse(&v.reference).is_some_and(|r| {
                                r.id_of(crate::KIND).is_some_and(|id| {
                                    PaneSource::parse(id) == PaneSource::Allowance
                                })
                            })))
            })
            .map(|v| v.id)
            .collect();
        self.allowance.desktop_shown.retain(|id| active.contains(id));
        self.allowance.focused.retain(|id, _| active.contains(id));
        if let Some(c) = &self.allowance.confirm
            && !active.contains(&c.view_id)
        {
            self.allowance.confirm = None;
            self.claimed_keys = None;
        }
        if let Some(n) = &self.allowance.notice
            && !active.contains(&n.view_id)
        {
            self.allowance.notice = None;
        }
    }

    /// Trigger the >60 s refresh-on-open once for desktop `view_id` (Allowance
    /// tab or Settings card).
    pub(crate) fn maybe_refresh_desktop_open(
        &mut self,
        view_id: u64,
        scope: Scope<'_>,
        emitted: &[Emitted],
        now: u64,
    ) {
        if self.allowance.desktop_shown.insert(view_id) {
            dispatch_refresh_calls(stale_refresh_calls(emitted, scope, now));
        }
    }

    /// Trigger the >60 s refresh-on-open once for a phone/tablet Allowance view.
    pub(crate) fn maybe_refresh_phone_open(&mut self, view_id: u64, emitted: &[Emitted], now: u64) {
        let should_refresh = self.remote_panes.get_mut(&view_id).is_some_and(|r| {
            if r.allowance_opened {
                false
            } else {
                r.allowance_opened = true;
                true
            }
        });
        if should_refresh {
            dispatch_refresh_calls(stale_refresh_calls(emitted, Scope::All, now));
        }
    }

    /// Open Usage › Allowance focused and scrolled to `key` (called from the
    /// Settings › Providers card's reset buttons).
    pub(crate) fn open_allowance_for(&mut self, key: SourceKey) {
        self.allowance.pending_focus = Some(key);
        self.open_allowance();
    }

    /// Render the Mac Allowance tab (`hal.usage:allowance`).
    pub(crate) fn allowance_pane(
        &mut self,
        view: &ViewInfo,
        pane_key: &str,
        labels: &Labels,
    ) -> El {
        let now = host::now();
        let emitted = self.allowance.emitted();
        self.maybe_refresh_desktop_open(view.id, Scope::All, &emitted, now);
        if self.allowance.confirm.is_some() {
            prune_confirm(&mut self.allowance.confirm, &emitted, Some(view.id));
        }
        self.arm_allowance_timer(&emitted);

        let names = self.allowance.provider_names();
        let groups = group_by_provider(&emitted, &names);
        let nav = navigable_keys(&groups);
        if let Some(target) = self.allowance.pending_focus.take()
            && nav.contains(&target)
        {
            let node_id = source_node_id(pane_key, &target.0, &target.1);
            self.allowance.focused.insert(view.id, target);
            host::scroll_to_node(&node_id);
        }
        // Keep focus pointing at a live key if the previous one vanished.
        let focused = match self.allowance.focused.entry(view.id) {
            Entry::Occupied(e) if !nav.contains(e.get()) => {
                e.remove();
                None
            }
            Entry::Occupied(e) => Some(e.get().clone()),
            Entry::Vacant(_) => None,
        };
        let (any_refreshing, latest_fetched) = groups_status(&groups);
        let keys = self.allowance_keys(labels);

        let header = allowance_header(
            any_refreshing,
            latest_fetched.map(|at| allowance::age(at, now)),
            !groups.is_empty(),
            &keys,
        );

        let has_unknown_focused =
            focused.as_ref().is_some_and(|key| has_retryable_unknown(&emitted, key));

        let notice = self.allowance.active_notice(view.id, now);
        let ctx = RenderCtx {
            pane_key,
            now,
            in_settings: false,
            focused: focused.as_ref(),
            confirm: self.allowance.confirm.as_ref().filter(|c| c.view_id == view.id),
            unfolded: &self.allowance.unfolded,
            notice,
            keys: &keys,
        };

        let body = if groups.is_empty() {
            ui::empty_state("No allowance sources")
                .icon("sliders")
                .description(
                    "Turn on a provider or a proxy plugin that reports its allowance to see \
                     rate-limit windows and reset credits here.",
                )
                .into_el()
        } else {
            let pills = build_summary_pills(&groups, now);
            let mut inner = div().w_full().max_w(DESKTOP_MAX_W).flex_col().gap(14.);
            if !pills.is_empty() {
                inner = inner.child(summary_strip(&pills));
            }
            inner = inner.children(groups.iter().map(|g| provider_card(g, &ctx)));
            div().w_full().flex_col().items_center().p(16.).child(inner)
        };

        let confirming = self.allowance.confirm.as_ref().is_some_and(|c| c.view_id == view.id);
        let focused = host::focused_view() == Some(view.id);

        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(
                div()
                    .id(format!("allowance-scroll-{pane_key}"))
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .child(body),
            )
            .child(keys::hint_bar(focused, || {
                [(allowance_hints(&keys, confirming, has_unknown_focused), "")]
            }))
    }

    /// Render the Settings › Providers allowance card (`hal.usage/card`,
    /// props `{"plugin": "…", "provider": "…"}`). Filtering by `plugin` keeps
    /// each Settings section scoped to its own emitter (e.g. `hal.claude` vs
    /// `hal.cliproxyapi`) while the Usage pane groups all sources by provider.
    pub(crate) fn allowance_card(&mut self, view: &ViewInfo) -> El {
        let now = host::now();
        let plugin_raw = prop(view, "plugin").unwrap_or_default();
        let plugin = plugin_raw.trim();
        let provider_raw = prop(view, "provider").unwrap_or_default();
        let provider = normalize_provider(&provider_raw);
        let highlighted = prop(view, "highlighted").as_deref() == Some("true")
            || highlighted_setting(view).as_deref() == Some("usage");

        let scope = if !plugin.is_empty() {
            Scope::Plugin(plugin)
        } else if !provider.is_empty() {
            Scope::Provider(&provider)
        } else {
            Scope::All
        };

        let all = self.allowance.emitted();
        self.maybe_refresh_desktop_open(view.id, scope, &all, now);
        let matching: Vec<Emitted> = all.iter().filter(|e| scope.matches(e)).cloned().collect();
        self.arm_allowance_timer(&matching);

        let names = self.allowance.provider_names();
        let groups = group_by_provider(&matching, &names);
        let (checking, latest) = groups_status(&groups);
        let updated = latest.map(|at| allowance::age(at, now));
        let refresh_act = (!groups.is_empty()).then(|| {
            if !plugin.is_empty() {
                action("allow-refresh-plugin", plugin)
            } else {
                action("allow-refresh-provider", &provider)
            }
        });

        let header = allowance_card_header(highlighted, updated, checking, refresh_act);

        let pane_key = format!("card-{}", view.id);
        let empty_keys = AllowanceKeys::default();
        let ctx = RenderCtx {
            pane_key: &pane_key,
            now,
            in_settings: true,
            focused: None,
            confirm: None,
            unfolded: &self.allowance.unfolded,
            notice: None,
            keys: &empty_keys,
        };

        let mut col = div().flex_col().gap(8.).child(header);
        if groups.is_empty() {
            let label = if !provider.is_empty() {
                format!("No allowance reading for {} yet.", provider_title(&provider, &names))
            } else if !plugin.is_empty() {
                "No allowance readings yet.".to_owned()
            } else {
                "No allowance emitter is active yet.".to_owned()
            };
            col = col.child(text(label).text_xs().text_color("text-muted"));
        } else {
            let multi_provider = groups.len() > 1;
            for group in &groups {
                if multi_provider {
                    col = col.child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .pt(4.)
                            .child(icon(&group.icon).size(13.).text_color("accent"))
                            .child(
                                text(group.title.clone()).text_xs().semibold().text_color("text"),
                            ),
                    );
                }
                col = col.child(provider_card_body(group, &ctx));
            }
        }
        col
    }

    /// Handle actions emitted by Allowance UI (Mac pane, Settings card, or phone).
    /// Returns `true` if handled.
    pub(crate) fn allowance_action(
        &mut self,
        view_id: u64,
        phone: bool,
        name: &str,
        arg: &str,
    ) -> bool {
        match name {
            "allow-refresh-all" => {
                self.allowance.notice = None;
                self.refresh_allowance_all(None);
                true
            }
            "allow-refresh-provider" => {
                self.allowance.notice = None;
                self.refresh_allowance_all((!arg.is_empty()).then_some(arg));
                true
            }
            "allow-refresh-plugin" => {
                self.allowance.notice = None;
                let scope = if arg.is_empty() { Scope::All } else { Scope::Plugin(arg) };
                self.refresh_allowance_scope(scope);
                true
            }
            "allow-refresh-source" => {
                self.allowance.notice = None;
                if let Some([plugin, source_id]) = decode_args_2(arg) {
                    refresh_source(&plugin, &source_id);
                }
                true
            }
            "allow-open-source" => {
                if !phone && let Some([plugin, source_id]) = decode_args_2(arg) {
                    self.open_allowance_for((plugin, source_id));
                }
                true
            }
            "allow-focus" => {
                if !phone && let Some([plugin, source_id]) = decode_args_2(arg) {
                    self.focus_allowance_source(view_id, (plugin, source_id));
                }
                true
            }
            "allow-jump" => {
                if let Some([plugin, source_id]) = decode_args_2(arg) {
                    let pane_key =
                        if phone { format!("phone-{view_id}") } else { self.panes.key(view_id) };
                    let node_id = source_node_id(&pane_key, &plugin, &source_id);
                    if !phone {
                        self.allowance.focused.insert(view_id, (plugin, source_id));
                        host::focus_view_itself(view_id);
                    }
                    host::scroll_to_node(&node_id);
                    host::request_render();
                }
                true
            }
            "allow-toggle-fold" => {
                if let Some([plugin, source_id]) = decode_args_2(arg) {
                    let key = (plugin, source_id);
                    if !self.allowance.unfolded.remove(&key) {
                        self.allowance.unfolded.insert(key);
                    }
                    host::request_render();
                }
                true
            }
            "allow-open-settings" => {
                if !phone && !arg.is_empty() {
                    open_provider_settings(arg);
                }
                true
            }
            "allow-start-reset"
            | "allow-cancel-reset"
            | "allow-confirm-reset"
            | "allow-check-again"
            | "allow-external-reset" => self.allowance_reset_action(view_id, phone, name, arg),
            _ => false,
        }
    }

    fn focus_allowance_source(&mut self, view_id: u64, key: SourceKey) {
        if self.allowance.confirm.as_ref().is_some_and(|c| {
            c.view_id == view_id
                && (c.plugin.as_str(), c.source_id.as_str()) != (key.0.as_str(), key.1.as_str())
        }) {
            self.allowance.confirm = None;
            self.claimed_keys = None;
        }
        self.allowance.focused.insert(view_id, key);
        host::focus_view_itself(view_id);
        host::request_render();
    }

    fn allowance_reset_action(&mut self, view_id: u64, phone: bool, name: &str, arg: &str) -> bool {
        match name {
            "allow-start-reset" if !phone => {
                if let Some([plugin, source_id, offer_id]) = decode_args_3(arg) {
                    self.open_reset_confirm(view_id, &plugin, &source_id, &offer_id);
                }
            }
            "allow-cancel-reset" => {
                self.allowance.confirm = None;
                self.claimed_keys = None;
                host::request_render();
            }
            "allow-confirm-reset" if !phone => self.confirm_reset(view_id),
            "allow-check-again" if !phone => {
                if let Some([plugin, source_id]) = decode_args_2(arg) {
                    self.check_again_unknown(view_id, &plugin, &source_id);
                }
            }
            "allow-external-reset" if !phone => {
                if let Some([plugin, source_id, offer_id]) = decode_args_3(arg) {
                    self.trigger_external_reset(view_id, &plugin, &source_id, &offer_id);
                }
            }
            _ => {}
        }
        true
    }

    /// Handle keyboard navigation and shortcuts while `view` shows `Source::Allowance`.
    pub(crate) fn allowance_key(&mut self, view: u64, name: &str, raw_key: &str) {
        // When an inline confirm is open for this view, Enter confirms,
        // Escape cancels, and the opening keys (x/c) never confirm.
        if self.allowance.confirm.as_ref().is_some_and(|c| c.view_id == view) {
            match name {
                "close-menu" => {
                    self.allowance.confirm = None;
                    self.claimed_keys = None;
                    host::request_render();
                }
                "expand" => {
                    // Never allow a key bound to reset/clear-cooldown to confirm.
                    // The caller passes `raw_key` empty on remote presses (where
                    // the event was dispatched by declared key name, and `raw_key`
                    // on the wire would carry this host's stroke rather than the
                    // viewer's), so this check runs on local presses only against
                    // this host's `host::keys_for`.
                    let is_opener = !raw_key.is_empty()
                        && (host::keys_for("allowance-reset").iter().any(|k| k == raw_key)
                            || host::keys_for("allowance-clear-cooldown")
                                .iter()
                                .any(|k| k == raw_key));
                    if !is_opener {
                        self.confirm_reset(view);
                    }
                }
                _ => {}
            }
            return;
        }

        match name {
            "overview" => self.switch(view, &PaneSource::Overview),
            "follow" => self.switch(view, &PaneSource::Follow),
            "allowance-refresh-all" => {
                self.allowance.notice = None;
                self.refresh_allowance_all(None);
            }
            "allowance-refresh" => {
                self.allowance.notice = None;
                let emitted = self.allowance.emitted();
                let provider = self.allowance.focused.get(&view).and_then(|(p, s)| {
                    emitted
                        .iter()
                        .find(|e| e.plugin == *p && e.source.id == *s)
                        .map(|e| normalize_provider(&e.source.provider))
                });
                let scope = provider.as_deref().map_or(Scope::All, Scope::Provider);
                dispatch_refresh_calls(manual_refresh_calls(&emitted, scope));
            }
            "list-down" | "menu-down" | "list-up" | "menu-up" => {
                self.allowance_key_move(view, matches!(name, "list-down" | "menu-down"));
            }
            "allowance-toggle" | "expand" => {
                self.allowance_key_activate(view, name == "expand");
            }
            "allowance-check-again" => {
                if let Some((plugin, source_id)) = self.allowance.focused.get(&view).cloned() {
                    self.check_again_unknown(view, &plugin, &source_id);
                }
            }
            "allowance-reset" | "allowance-clear-cooldown" => {
                self.allowance_key_reset(view, name == "allowance-clear-cooldown");
            }
            _ => {}
        }
    }

    fn allowance_key_move(&mut self, view: u64, down: bool) {
        let emitted = self.allowance.emitted();
        let names = self.allowance.provider_names();
        let groups = group_by_provider(&emitted, &names);
        let nav = navigable_keys(&groups);
        if nav.is_empty() {
            return;
        }
        let target = match self.allowance.focused.entry(view) {
            Entry::Occupied(mut e) => {
                let cur = nav.iter().position(|n| n == e.get());
                let next_ix = match (cur, down) {
                    (None, true) => 0,
                    (None, false) => nav.len() - 1,
                    (Some(i), true) => (i + 1).min(nav.len() - 1),
                    (Some(i), false) => i.saturating_sub(1),
                };
                let target = nav[next_ix].clone();
                e.insert(target.clone());
                target
            }
            Entry::Vacant(e) => {
                let next_ix = if down { 0 } else { nav.len() - 1 };
                let target = nav[next_ix].clone();
                e.insert(target.clone());
                target
            }
        };
        let pane_key = self.panes.key(view);
        let node_id = source_node_id(&pane_key, &target.0, &target.1);
        host::scroll_to_node(&node_id);
        host::request_render();
    }

    fn allowance_key_activate(&mut self, view: u64, allow_open_settings: bool) {
        let Some(focused) = self.allowance.focused.get(&view).cloned() else { return };
        let state = self
            .allowance
            .emitted()
            .iter()
            .find(|e| e.plugin == focused.0 && e.source.id == focused.1)
            .map(|e| e.source.state.clone());
        match state {
            Some(State::NotApplicable(_)) => {
                if !self.allowance.unfolded.remove(&focused) {
                    self.allowance.unfolded.insert(focused);
                }
                host::request_render();
            }
            Some(State::NeedsSetup(_)) if allow_open_settings => {
                open_provider_settings(&focused.0);
            }
            _ => {}
        }
    }

    fn allowance_key_reset(&mut self, view: u64, free_only: bool) {
        let Some(focused) = self.allowance.focused.get(&view).cloned() else { return };
        let emitted = self.allowance.emitted();
        let Some(resets) = emitted
            .iter()
            .find(|e| e.plugin == focused.0 && e.source.id == focused.1)
            .and_then(|e| e.source.resets.as_ref())
        else {
            return;
        };
        let usable: Vec<_> = resets.offers.iter().filter(|o| resets.can_reset(o)).collect();
        let groups = resets::group_offers(&usable);
        let mut spend_id: Option<String> = None;
        let mut external_id: Option<String> = None;
        let mut free_id: Option<String> = None;
        for g in groups {
            match g.pick.kind {
                OfferKind::Spend if spend_id.is_none() => spend_id = Some(g.pick.id.clone()),
                OfferKind::External if external_id.is_none() => {
                    external_id = Some(g.pick.id.clone())
                }
                OfferKind::Free if free_id.is_none() => free_id = Some(g.pick.id.clone()),
                OfferKind::Spend | OfferKind::External | OfferKind::Free => {}
            }
        }
        if free_only {
            if let Some(id) = free_id {
                self.open_reset_confirm(view, &focused.0, &focused.1, &id);
            }
            return;
        }
        if let Some(id) = spend_id {
            self.open_reset_confirm(view, &focused.0, &focused.1, &id);
        } else if let Some(id) = external_id {
            self.trigger_external_reset(view, &focused.0, &focused.1, &id);
        }
    }

    fn open_reset_confirm(&mut self, view_id: u64, plugin: &str, source_id: &str, offer_id: &str) {
        let emitted = self.allowance.emitted();
        let Some(entry) = emitted.iter().find(|e| e.plugin == plugin && e.source.id == source_id)
        else {
            return;
        };
        let Some(resets) = &entry.source.resets else { return };
        let Some(offer) = resets.offers.iter().find(|o| {
            let confirmable = match o.kind {
                OfferKind::Spend | OfferKind::Free => true,
                OfferKind::External => false,
            };
            o.id == offer_id && confirmable && resets.can_reset(o)
        }) else {
            return;
        };
        self.allowance.notice = None;
        self.allowance.confirm = Some(ConfirmState {
            view_id,
            plugin: plugin.to_owned(),
            source_id: source_id.to_owned(),
            offer_id: offer.id.clone(),
            revision: entry.source.revision,
            kind: offer.kind,
        });
        self.allowance.focused.insert(view_id, (plugin.to_owned(), source_id.to_owned()));
        let pane_key = self.panes.key(view_id);
        host::scroll_to_node(&confirm_node_id(&pane_key, plugin, source_id));
        self.claimed_keys = None;
        host::request_render();
    }

    fn confirm_reset(&mut self, view_id: u64) {
        let Some(confirm) = self.allowance.confirm.clone().filter(|c| c.view_id == view_id) else {
            return;
        };
        let now = host::now();
        if host::refuse_hal_input("spend a reset credit") {
            self.allowance.set_notice(
                view_id,
                (confirm.plugin, confirm.source_id),
                "A reset requires direct user input in the window.",
                now,
            );
            self.allowance.confirm = None;
            self.claimed_keys = None;
            host::request_render();
            return;
        }
        let emitted = self.allowance.emitted();
        let valid = emitted.iter().find(|e| {
            e.plugin == confirm.plugin
                && e.source.id == confirm.source_id
                && e.source.revision == confirm.revision
                && e.source.resets.as_ref().is_some_and(|r| {
                    r.offers.iter().any(|o| {
                        let confirmable = match o.kind {
                            OfferKind::Spend | OfferKind::Free => true,
                            OfferKind::External => false,
                        };
                        o.id == confirm.offer_id && confirmable && r.can_reset(o)
                    })
                })
        });
        self.allowance.confirm = None;
        self.claimed_keys = None;
        if valid.is_none() {
            self.allowance.set_notice(
                view_id,
                (confirm.plugin, confirm.source_id),
                "Allowance updated — review before resetting.",
                now,
            );
            host::request_render();
            return;
        }
        let attempt = self.next_attempt_id();
        let (method, args) = allowance::Request::Reset {
            source: confirm.source_id,
            offer: confirm.offer_id,
            attempt,
            revision: confirm.revision,
        }
        .to_call();
        host::call_plugin(&confirm.plugin, method, &args);
        host::request_render();
    }

    fn check_again_unknown(&mut self, view_id: u64, plugin: &str, source_id: &str) {
        let now = host::now();
        if host::refuse_hal_input("spend a reset credit") {
            self.allowance.set_notice(
                view_id,
                (plugin.to_owned(), source_id.to_owned()),
                "Checking a reset requires direct user input in the window.",
                now,
            );
            host::request_render();
            return;
        }
        let emitted = self.allowance.emitted();
        let Some(entry) = emitted.iter().find(|e| e.plugin == plugin && e.source.id == source_id)
        else {
            return;
        };
        let Some(resets) = entry.source.resets.as_ref().filter(|r| r.understood()) else {
            return;
        };
        let Some(attempt) = resets.attempt.as_ref().filter(|a| {
            a.state == AttemptState::Unknown && !a.id.is_empty() && !a.offer.is_empty()
        }) else {
            return;
        };
        let (method, args) = allowance::Request::Reset {
            source: entry.source.id.clone(),
            offer: attempt.offer.clone(),
            attempt: attempt.id.clone(),
            revision: entry.source.revision,
        }
        .to_call();
        host::call_plugin(plugin, method, &args);
        host::request_render();
    }

    fn trigger_external_reset(
        &mut self,
        view_id: u64,
        plugin: &str,
        source_id: &str,
        offer_id: &str,
    ) {
        let now = host::now();
        if host::refuse_hal_input("spend a reset credit") {
            self.allowance.set_notice(
                view_id,
                (plugin.to_owned(), source_id.to_owned()),
                "Opening a reset requires direct user input in the window.",
                now,
            );
            host::request_render();
            return;
        }
        let emitted = self.allowance.emitted();
        let Some(entry) = emitted.iter().find(|e| e.plugin == plugin && e.source.id == source_id)
        else {
            return;
        };
        let Some(resets) = &entry.source.resets else { return };
        let Some(offer) = resets.offers.iter().find(|o| {
            let is_external = match o.kind {
                OfferKind::External => true,
                OfferKind::Spend | OfferKind::Free => false,
            };
            o.id == offer_id && is_external && resets.can_reset(o)
        }) else {
            return;
        };
        let attempt = self.next_attempt_id();
        let (method, args) = allowance::Request::Reset {
            source: entry.source.id.clone(),
            offer: offer.id.clone(),
            attempt,
            revision: entry.source.revision,
        }
        .to_call();
        host::call_plugin(plugin, method, &args);
    }

    fn next_attempt_id(&mut self) -> String {
        self.allowance.attempt_seq = self.allowance.attempt_seq.wrapping_add(1);
        let rand =
            std::collections::hash_map::RandomState::new().hash_one(self.allowance.attempt_seq);
        format!("hal-{}-{}-{rand:x}", host::now(), self.allowance.attempt_seq)
    }
}

fn allowance_card_header(
    highlighted: bool,
    updated: Option<String>,
    checking: bool,
    refresh_act: Option<String>,
) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(settings_heading("Usage allowance", highlighted))
        .child(div().flex_1())
        .when_some(updated, |d, ago| {
            d.child(text(format!("Updated {ago}")).text_xs().text_color("text-faint"))
        })
        .child(if checking {
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(spinner())
                .child(text("Checking…").text_xs().text_color("text-muted"))
        } else if let Some(act) = refresh_act {
            button("Refresh").on_click(act)
        } else {
            div()
        })
        .child(
            div()
                .px(6.)
                .py(3.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .text_xs()
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .cursor_pointer()
                .tooltip("Open Usage › Allowance")
                .on_click("open-allowance")
                .child(icon("external-link").size(12.)),
        )
}

fn has_retryable_unknown(emitted: &[Emitted], (plugin, source_id): &SourceKey) -> bool {
    emitted.iter().any(|e| {
        e.plugin == *plugin
            && e.source.id == *source_id
            && e.source.resets.as_ref().is_some_and(|r| {
                r.understood()
                    && r.attempt.as_ref().is_some_and(|a| {
                        a.state == AttemptState::Unknown && !a.id.is_empty() && !a.offer.is_empty()
                    })
            })
    })
}

fn open_provider_settings(plugin_id: &str) {
    let section = host::settings_sections()
        .into_iter()
        .find(|s| s.panel.split_once('/').is_some_and(|(p, _)| p == plugin_id))
        .map(|s| s.panel);
    open_settings(section.as_deref());
}

#[cfg(test)]
mod tests {
    use hal_sdk::allowance::{Attempt, Balance, Bucket, Group, Offer, Resets, Source};

    use super::{
        model::{balance_row_labels, bucket_refill_text, decode_args, encode_args},
        resets::{confirm_copy, offer_count_label},
        *,
    };

    fn sample_bucket(id: &str, label: &str, remaining: f64, resets_at: Option<u64>) -> Bucket {
        Bucket { id: id.into(), label: label.into(), remaining, resets_at, ..Bucket::default() }
    }

    fn emitted(plugin: &str, source: Source) -> Emitted {
        Emitted { plugin: plugin.into(), key: source.id.clone(), source }
    }

    fn default_keys() -> AllowanceKeys {
        AllowanceKeys {
            nav_down: "j".into(),
            nav_up: "k".into(),
            arrow_down: "↓".into(),
            arrow_up: "↑".into(),
            refresh: "r".into(),
            refresh_all: hal_sdk::util::pretty_keys("shift-r"),
            reset: "x".into(),
            cooldown: "c".into(),
            check_again: "a".into(),
            toggle: "Space".into(),
            confirm: "↩".into(),
            cancel: "Esc".into(),
            overview: "/".into(),
        }
    }

    #[test]
    fn encodes_and_decodes_args_with_colons() {
        let encoded = encode_args(&["hal.codex", "codex:me@example.com", "credit:1"]);
        assert_eq!(
            decode_args(&encoded),
            Some(vec!["hal.codex".into(), "codex:me@example.com".into(), "credit:1".into()])
        );
        assert_eq!(decode_args("999:short"), None);
    }

    #[test]
    fn groups_by_provider_in_catalog_order_active_route_first_and_folds_not_applicable() {
        let mut acct_cool = Source::new("claude:acct-1", "claude", "cliproxyapi");
        acct_cool.account = Some("acct-1".into());
        acct_cool.state = State::Ok;

        let mut acct_active = Source::new("claude:acct-2", "claude", "cliproxyapi");
        acct_active.account = Some("acct-2".into());
        acct_active.active_route = true;
        acct_active.state = State::Ok;

        let mut direct_na = Source::new("claude:direct", "claude", "direct");
        direct_na.state = State::NotApplicable("Using a custom endpoint".into());

        let mut agy = Source::new("agy:me", "antigravity", "direct");
        agy.state = State::Ok;

        let mut codex = Source::new("codex:me", "codex", "direct");
        codex.state = State::Ok;

        let groups = group_by_provider(
            &[
                emitted("hal.antigravity", agy),
                emitted("hal.claude", direct_na),
                emitted("hal.cliproxyapi", acct_cool),
                emitted("hal.cliproxyapi", acct_active),
                emitted("hal.codex", codex),
            ],
            // The catalog's order, which isn't the ids' (Antigravity isn't loaded).
            &ProviderNames::new([
                ("hal.claude", "Claude Code", "claude"),
                ("hal.codex", "Codex", "codex"),
            ]),
        );

        let providers: Vec<&str> = groups.iter().map(|g| g.provider.as_str()).collect();
        assert_eq!(providers, ["claude", "codex", "antigravity"]);
        // Icons as announced; one that isn't loaded gets the neutral one.
        let icons: Vec<&str> = groups.iter().map(|g| g.icon.as_str()).collect();
        assert_eq!(icons, ["claude", "codex", "bot"]);
        assert_eq!(groups[2].title, "Antigravity", "a readable id when it isn't loaded");
        assert_eq!(groups[0].live.len(), 2);
        assert_eq!(groups[0].live[0].source.id, "claude:acct-2");
        assert_eq!(groups[0].live[1].source.id, "claude:acct-1");
        assert_eq!(groups[0].not_applicable.len(), 1);
        assert_eq!(groups[0].not_applicable[0].source.id, "claude:direct");
    }

    #[test]
    fn summary_strip_sorts_most_urgent_first() {
        let now = 10_000;
        let mut claude = Source::new("claude:2", "claude", "cliproxyapi");
        claude.account = Some("acct-2".into());
        claude.active_route = true;
        claude.state = State::Ok;
        claude.fetched_at = Some(now - 30);
        claude.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.18, Some(now + 7200))],
            ..Group::default()
        }];

        let mut codex = Source::new("codex:me", "codex", "direct");
        codex.state = State::Ok;
        codex.fetched_at = Some(now - 30);
        codex.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.95, Some(now + 7200))],
            ..Group::default()
        }];

        let mut agy = Source::new("agy:me", "antigravity", "direct");
        agy.state = State::Ok;
        agy.fetched_at = Some(now - 30);
        agy.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.04, Some(now + 1800))],
            ..Group::default()
        }];

        let groups = group_by_provider(
            &[
                emitted("hal.claude", claude),
                emitted("hal.codex", codex),
                emitted("hal.antigravity", agy),
            ],
            &ProviderNames::default(),
        );
        let pills = build_summary_pills(&groups, now);
        let order: Vec<&str> = pills.iter().map(|p| p.urgency.4.as_str()).collect();
        assert_eq!(order, ["antigravity", "claude", "codex"]);
        assert_eq!(pills[0].headline, "4%");
        assert_eq!(pills[1].account.as_deref(), Some("acct-2"));
        assert_eq!(pills[1].headline, "18%");
    }

    #[test]
    fn passed_window_is_neutral_not_urgent_and_never_reset_ready() {
        let now = 10_000;
        // Passed 2% window on Codex with a usable Spend offer.
        let mut codex = Source::new("codex:me", "codex", "direct");
        codex.state = State::Ok;
        codex.fetched_at = Some(now - 3_600);
        codex.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.02, Some(now - 60))],
            ..Group::default()
        }];
        codex.resets = Some(Resets {
            offers: vec![Offer {
                id: "credit".into(),
                label: "Reset credit".into(),
                kind: OfferKind::Spend,
                usable_now: true,
                ..Offer::default()
            }],
            ..Resets::default()
        });

        // Live 40% window on Claude (healthy, but live).
        let mut claude = Source::new("claude:me", "claude", "direct");
        claude.state = State::Ok;
        claude.fetched_at = Some(now - 30);
        claude.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.40, Some(now + 3600))],
            ..Group::default()
        }];

        let groups = group_by_provider(
            &[emitted("hal.codex", codex), emitted("hal.claude", claude)],
            &ProviderNames::default(),
        );
        let pills = build_summary_pills(&groups, now);
        // Live Claude (tier 4) ranks ahead of passed-only Codex (tier 5).
        assert_eq!(pills[0].urgency.4, "claude");
        assert_eq!(pills[1].urgency.4, "codex");
        assert!(!pills[1].urgent);
        assert!(!pills[1].has_usable_reset);
        assert_eq!(pills[1].color, "text-muted");
        assert_eq!(pills[1].headline, "Window passed");
        assert_eq!(pills[1].refill.as_deref(), Some("Refresh"));
    }

    #[test]
    fn unknown_attempt_surfaces_first_in_summary_strip() {
        let now = 10_000;
        let mut codex = Source::new("codex:me", "codex", "direct");
        codex.state = State::Ok;
        codex.fetched_at = Some(now - 20);
        codex.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.90, Some(now + 3600))],
            ..Group::default()
        }];
        codex.resets = Some(Resets {
            attempt: Some(Attempt {
                offer: "next".into(),
                id: "a1".into(),
                state: AttemptState::Unknown,
                at: now - 10,
                message: None,
            }),
            ..Resets::default()
        });

        let mut claude = Source::new("claude:me", "claude", "direct");
        claude.state = State::Ok;
        claude.fetched_at = Some(now - 20);
        claude.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.05, Some(now + 3600))],
            ..Group::default()
        }];

        let groups = group_by_provider(
            &[emitted("hal.claude", claude), emitted("hal.codex", codex)],
            &ProviderNames::default(),
        );
        let pills = build_summary_pills(&groups, now);
        assert_eq!(pills[0].urgency.4, "codex");
        assert!(pills[0].has_unknown_attempt);
    }

    #[test]
    fn window_passed_shows_refresh_not_refilled() {
        let bucket = sample_bucket("5h", "5-hour", 0.12, Some(2_000));
        assert_eq!(
            bucket_refill_text(&bucket, Some(1_000), 2_500),
            Some(("Window passed: refresh".to_owned(), true))
        );
        assert_eq!(
            bucket_refill_text(&bucket, Some(1_000), 1_500),
            Some(("Refills in 9 min".to_owned(), false))
        );
    }

    #[test]
    fn unknown_offer_count_is_not_zero_and_confirm_copy_respects_clears() {
        let mut src = Source::new("codex:me", "codex", "direct");
        src.account = Some("me@example.com".into());
        src.groups = vec![Group {
            id: "codex".into(),
            buckets: vec![
                sample_bucket("codex.primary", "5-hour", 0.05, None),
                sample_bucket("codex.secondary", "Weekly", 0.40, None),
            ],
            ..Group::default()
        }];

        let unknown_count = Offer {
            id: "next".into(),
            label: "Reset credit".into(),
            kind: OfferKind::Spend,
            clears: None,
            left: None,
            total: None,
            usable_now: true,
            ..Offer::default()
        };
        assert_eq!(offer_count_label(&unknown_count), None);
        let (h, d) = confirm_copy(&src, &unknown_count).expect("spend copy");
        assert_eq!(h, "Spend 1 reset credit?");
        assert!(d.contains("Resets the eligible windows."));

        let zero_count = Offer { left: Some(0), ..unknown_count.clone() };
        assert_eq!(offer_count_label(&zero_count).as_deref(), Some("0 left"));

        let specific = Offer {
            clears: Some(vec!["codex.primary".into(), "codex.secondary".into()]),
            left: Some(2),
            total: Some(3),
            ..unknown_count.clone()
        };
        assert_eq!(offer_count_label(&specific).as_deref(), Some("2/3 left"));
        let (h, d) = confirm_copy(&src, &specific).expect("spend copy");
        assert_eq!(h, "Spend 1 reset credit (2 of 3 left)?");
        assert!(d.contains("Clears 5-hour + Weekly."));

        let external = Offer { kind: OfferKind::External, ..unknown_count };
        assert_eq!(confirm_copy(&src, &external), None);
    }

    #[test]
    fn stale_refresh_batches_per_plugin_and_skips_fresh_or_refreshing() {
        let now = 1_000;
        let mut fresh = Source::new("a", "claude", "direct");
        fresh.fetched_at = Some(now - 30);
        let mut stale = Source::new("b", "claude", "cliproxyapi");
        stale.fetched_at = Some(now - 90);
        let mut never = Source::new("c", "codex", "cliproxyapi");
        never.fetched_at = None;
        let mut busy = Source::new("d", "antigravity", "direct");
        busy.state = State::Refreshing;

        let list = vec![
            emitted("hal.claude", fresh),
            emitted("hal.cliproxyapi", stale),
            emitted("hal.cliproxyapi", never),
            emitted("hal.antigravity", busy),
        ];
        // Both cliproxyapi sources are stale -> one batched plugin-wide refresh.
        assert_eq!(
            stale_refresh_calls(&list, Scope::All, now),
            vec![("hal.cliproxyapi".to_owned(), None)]
        );
        // Provider-filtered to claude -> only cliproxyapi's claude source `b`.
        assert_eq!(
            stale_refresh_calls(&list, Scope::Provider("claude"), now),
            vec![("hal.cliproxyapi".to_owned(), Some("b".to_owned()))]
        );
        // Plugin-filtered to hal.claude -> skips hal.cliproxyapi entirely.
        assert_eq!(stale_refresh_calls(&list, Scope::Plugin("hal.claude"), now), vec![]);
        assert_eq!(
            stale_refresh_calls(&list, Scope::Plugin("hal.cliproxyapi"), now),
            vec![("hal.cliproxyapi".to_owned(), None)]
        );
        assert_eq!(
            manual_refresh_calls(&list, Scope::Plugin("hal.claude")),
            vec![("hal.claude".to_owned(), None)]
        );
    }

    #[test]
    fn session_meter_picks_active_route_and_dims_when_stale() {
        let now = 10_000;
        let mut s = Source::new("claude:2", "claude", "cliproxyapi");
        s.account = Some("acct-2".into());
        s.active_route = true;
        s.fetched_at = Some(now - 400);
        s.state = State::Ok;
        s.groups = vec![Group {
            id: "g".into(),
            buckets: vec![Bucket {
                id: "5h".into(),
                label: "5-hour".into(),
                window: Some("5h".into()),
                remaining: 0.18,
                resets_at: Some(now + 7200),
                ..Bucket::default()
            }],
            ..Group::default()
        }];
        let meter = session_meter_info(
            &[emitted("hal.cliproxyapi", s)],
            "hal.claude",
            now,
            &ProviderNames::default(),
        )
        .expect("meter");
        assert_eq!(meter.headline, "18% left");
        assert_eq!(meter.window_label.as_deref(), Some("5h"));
        assert_eq!(meter.account.as_deref(), Some("acct-2"));
        assert!(meter.stale);
        assert_eq!(meter.color, "warning");
        assert!(
            session_meter_info(&[], "hal.local", now, &ProviderNames::default()).is_none(),
            "no emitter -> omit row"
        );
    }

    #[test]
    fn prune_confirm_respects_view_id_and_clears_on_revision_or_attempt() {
        let mut src = Source::new("codex:me", "codex", "direct");
        src.revision = 5;
        src.resets = Some(Resets {
            offers: vec![Offer { id: "next".into(), usable_now: true, ..Offer::default() }],
            attempt: None,
            ..Resets::default()
        });
        let mut confirm = Some(ConfirmState {
            view_id: 1,
            plugin: "hal.codex".into(),
            source_id: "codex:me".into(),
            offer_id: "next".into(),
            revision: 5,
            kind: OfferKind::Spend,
        });
        // Another view (e.g. a Settings card on view_id 2) never closes view 1's confirm.
        prune_confirm(&mut confirm, &[], Some(2));
        assert!(confirm.is_some());

        prune_confirm(&mut confirm, &[emitted("hal.codex", src.clone())], Some(1));
        assert!(confirm.is_some());

        // Revision bumped -> confirm closes.
        let mut bumped = src.clone();
        bumped.revision = 6;
        prune_confirm(&mut confirm, &[emitted("hal.codex", bumped)], None);
        assert!(confirm.is_none());

        // Pending attempt -> confirm closes.
        confirm = Some(ConfirmState {
            view_id: 1,
            plugin: "hal.codex".into(),
            source_id: "codex:me".into(),
            offer_id: "next".into(),
            revision: 5,
            kind: OfferKind::Spend,
        });
        src.resets.as_mut().unwrap().attempt = Some(Attempt {
            offer: "next".into(),
            id: "a1".into(),
            state: AttemptState::Pending,
            at: 100,
            message: None,
        });
        prune_confirm(&mut confirm, &[emitted("hal.codex", src)], None);
        assert!(confirm.is_none());
    }

    #[test]
    fn phone_renders_read_only_resets_and_setup_note() {
        let now = 10_000;
        let mut codex = Source::new("codex:me", "codex", "direct");
        codex.state = State::NeedsSetup("Log in to Codex".into());
        codex.fetched_at = Some(now - 20);
        codex.groups = vec![Group {
            id: "codex".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.12, Some(now + 3600))],
            ..Group::default()
        }];
        codex.resets = Some(Resets {
            offers: vec![
                Offer {
                    id: "spend".into(),
                    label: "Reset credit".into(),
                    kind: OfferKind::Spend,
                    left: Some(2),
                    total: Some(3),
                    usable_now: true,
                    ..Offer::default()
                },
                Offer {
                    id: "cool".into(),
                    label: "Clear cooldown".into(),
                    kind: OfferKind::Free,
                    usable_now: true,
                    ..Offer::default()
                },
            ],
            attempt: Some(Attempt {
                offer: "spend".into(),
                id: "a1".into(),
                state: AttemptState::Unknown,
                at: now - 10,
                message: None,
            }),
            ..Resets::default()
        });
        let groups = group_by_provider(&[emitted("hal.codex", codex)], &ProviderNames::default());
        let unfolded = HashSet::new();
        let nodes = phone::phone_allowance_body(&groups, &unfolded, None, now, false).into_nodes();
        let actions: Vec<&str> =
            nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.as_str())).collect();
        assert!(!actions.iter().any(|a| a.starts_with("allow-start-reset")));
        assert!(!actions.iter().any(|a| a.starts_with("allow-confirm-reset")));
        assert!(!actions.iter().any(|a| a.starts_with("allow-check-again")));
        assert!(!actions.iter().any(|a| a.starts_with("allow-open-settings")));
        assert!(actions.iter().any(|a| a.starts_with("allow-refresh")));

        let texts: Vec<&str> = nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Text(t) => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("Set up on the computer")));
        assert!(texts.iter().any(|t| t.contains("Reset outcome unclear")));
    }

    #[test]
    fn error_and_newer_reset_version_keep_reading_and_block_resets() {
        let now = 10_000;
        let mut src = Source::new("claude:me", "claude", "direct");
        src.state = State::Error("Timed out".into());
        src.fetched_at = Some(now - 120);
        src.groups = vec![Group {
            id: "g".into(),
            buckets: vec![sample_bucket("5h", "5-hour", 0.32, Some(now + 3600))],
            ..Group::default()
        }];
        src.resets = Some(Resets {
            schema_version: allowance::RESETS_VERSION + 1,
            offers: vec![Offer {
                id: "next".into(),
                label: "Reset credit".into(),
                kind: OfferKind::Spend,
                usable_now: true,
                ..Offer::default()
            }],
            attempt: None,
        });
        let groups = group_by_provider(&[emitted("hal.claude", src)], &ProviderNames::default());
        let unfolded = HashSet::new();
        let keys = default_keys();
        let ctx = RenderCtx {
            pane_key: "pane-1",
            now,
            in_settings: false,
            focused: None,
            confirm: None,
            unfolded: &unfolded,
            notice: None,
            keys: &keys,
        };
        let nodes = provider_card(&groups[0], &ctx).into_nodes();
        let texts: Vec<&str> = nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Text(t) => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("Timed out")));
        assert!(texts.iter().any(|t| t.contains("32% left")));
        assert!(texts.iter().any(|t| t.contains("newer protocol")));
        let actions: Vec<&str> =
            nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.as_str())).collect();
        assert!(!actions.iter().any(|a| a.starts_with("allow-start-reset")));
    }

    #[test]
    fn external_offer_hands_off_on_mac_routes_from_settings_and_is_read_only_on_phone() {
        let now = 10_000;
        let mut src = Source::new("claude:direct", "claude", "direct");
        src.state = State::Ok;
        src.fetched_at = Some(now - 30);
        src.resets = Some(Resets {
            offers: vec![Offer {
                id: "limit-reset".into(),
                label: "Reset in Claude Code".into(),
                kind: OfferKind::External,
                usable_now: true,
                detail: Some("Opens Claude Code's /limit-reset in a terminal.".into()),
                ..Offer::default()
            }],
            attempt: None,
            ..Resets::default()
        });
        let groups = group_by_provider(&[emitted("hal.claude", src)], &ProviderNames::default());
        let unfolded = HashSet::new();
        let keys = default_keys();

        // Mac pane: handoff button (`allow-external-reset`, never `allow-start-reset`) + helper note.
        let mac_ctx = RenderCtx {
            pane_key: "pane-1",
            now,
            in_settings: false,
            focused: None,
            confirm: None,
            unfolded: &unfolded,
            notice: None,
            keys: &keys,
        };
        let mac_nodes = provider_card(&groups[0], &mac_ctx).into_nodes();
        let mac_actions: Vec<&str> =
            mac_nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.as_str())).collect();
        assert!(mac_actions.iter().any(|a| a.starts_with("allow-external-reset")));
        assert!(!mac_actions.iter().any(|a| a.starts_with("allow-start-reset")));
        let mac_texts: Vec<&str> = mac_nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Text(t) => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        assert!(mac_texts.contains(&"Reset in Claude Code…"));
        assert!(mac_texts.iter().any(|t| t.contains("/limit-reset")));

        // Settings card: reset button routes to `allow-open-source` (opens Allowance tab).
        let settings_ctx = RenderCtx { in_settings: true, ..mac_ctx };
        let settings_nodes = provider_card_body(&groups[0], &settings_ctx).into_nodes();
        let settings_actions: Vec<&str> =
            settings_nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.as_str())).collect();
        assert!(settings_actions.iter().any(|a| a.starts_with("allow-open-source")));
        assert!(!settings_actions.iter().any(|a| a.starts_with("allow-external-reset")));
        assert!(!settings_actions.iter().any(|a| a.starts_with("allow-start-reset")));

        // Phone: read-only row ("Open on your Mac"), zero reset actions.
        let phone_nodes =
            phone::phone_allowance_body(&groups, &unfolded, None, now, false).into_nodes();
        let phone_actions: Vec<&str> =
            phone_nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.as_str())).collect();
        assert!(!phone_actions.iter().any(|a| a.starts_with("allow-external-reset")));
        assert!(!phone_actions.iter().any(|a| a.starts_with("allow-start-reset")));
        let phone_texts: Vec<&str> = phone_nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Text(t) => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        assert!(phone_texts.iter().any(|t| t.contains("Open on the computer")));
    }

    #[test]
    fn balance_row_labels_show_remaining_percent_alongside_spent_cap() {
        let extra = Balance {
            id: "extra".into(),
            label: "Extra usage".into(),
            used: Some("$4.20".into()),
            limit: Some("$50.00".into()),
            remaining: Some(0.916),
            ..Balance::default()
        };
        assert_eq!(
            balance_row_labels(&extra),
            (Some("$4.20 of $50.00 spent".into()), "92% left".into(), "text")
        );
        let low = Balance { remaining: Some(0.08), ..extra };
        assert_eq!(
            balance_row_labels(&low),
            (Some("$4.20 of $50.00 spent".into()), "8% left".into(), "danger")
        );
    }

    #[test]
    fn allowance_hints_follow_custom_keybindings() {
        let mut keys = default_keys();
        keys.confirm = "Space".into();
        keys.cancel = "q".into();
        keys.check_again = "u".into();
        assert_eq!(allowance_hints(&keys, true, false), "Space confirm  ·  q cancel");
        let unknown_hints = allowance_hints(&keys, false, true);
        assert!(unknown_hints.contains("u check reset"));
        assert!(!unknown_hints.contains("x reset"));
    }

    #[test]
    fn groups_identical_offers_picks_earliest_expiry_and_updates_confirm_copy() {
        let now = 10_000;
        let spend = |id: &str, label: &str, clears: Option<&[&str]>, exp: Option<u64>| Offer {
            id: id.into(),
            label: label.into(),
            kind: OfferKind::Spend,
            clears: clears.map(|ids| ids.iter().map(|s| (*s).to_owned()).collect()),
            left: Some(1),
            total: Some(1),
            expires_at: exp,
            usable_now: true,
            ..Offer::default()
        };
        let mut src = Source::new("codex:me", "codex", "direct");
        src.account = Some("me@example.com".into());
        src.state = State::Ok;
        src.fetched_at = Some(now - 20);
        src.groups = vec![Group {
            id: "codex".into(),
            buckets: vec![
                sample_bucket("5h", "5-hour", 0.12, Some(now + 3600)),
                sample_bucket("7d", "Weekly", 0.40, Some(now + 86_400)),
            ],
            ..Group::default()
        }];
        let offers = vec![
            spend("c-late", "Full reset", Some(&["5h", "7d"]), Some(now + 50_000)),
            spend("c-early", "Full reset", Some(&["7d", "5h"]), Some(now + 5_000)),
            spend("c-none", "Full reset", Some(&["5h", "7d"]), None),
            spend("c-5h-only", "Full reset", Some(&["5h"]), Some(now + 20_000)),
            spend("m-1", "Model reset", None, None),
            spend("m-2", "Model reset", None, None),
        ];
        let refs: Vec<&Offer> = offers.iter().collect();
        let grouped = resets::group_offers(&refs);
        assert_eq!(grouped.len(), 3);

        // 3 identical Full resets -> picks earliest expiry (`c-early`), "Full reset · 3 left".
        assert_eq!(grouped[0].merged(), 3);
        assert_eq!(grouped[0].pick.id, "c-early");
        assert_eq!(grouped[0].earliest_expiry, Some(now + 5_000));
        assert_eq!(resets::offer_button_label(&grouped[0]), "Full reset · 3 left");
        let (headline, detail) =
            resets::confirm_copy_grouped(&src, &grouped[0]).expect("confirm copy");
        assert_eq!(headline, "Spend 1 of 3 full resets?");
        assert!(detail.contains("Clears 5-hour + Weekly."));

        // Distinct clears stays separate; 2 Model resets merge cleanly.
        assert_eq!(resets::offer_button_label(&grouped[1]), "Full reset · 1/1 left");
        assert_eq!(resets::offer_button_label(&grouped[2]), "Model reset · 2 left");
        assert_eq!(
            resets::confirm_copy_grouped(&src, &grouped[2]).expect("model copy").0,
            "Spend 1 of 2 model resets?"
        );

        // Phone renders one grouped read-only row per group instead of 6 duplicate lines.
        src.resets = Some(Resets { offers, attempt: None, ..Resets::default() });
        let pgroups = group_by_provider(&[emitted("hal.codex", src)], &ProviderNames::default());
        let unfolded = HashSet::new();
        let texts: Vec<String> = phone::phone_allowance_body(&pgroups, &unfolded, None, now, false)
            .into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(t) => Some(t.content),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "Full reset · 3 left"));
        assert!(texts.iter().any(|t| t == "Model reset · 2 left"));
        assert!(texts.iter().any(|t| t == "Reset on the computer"));
    }
}
