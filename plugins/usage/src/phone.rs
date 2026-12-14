//! Phone and tablet layouts for Token usage (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Designed for both a 344 dp Fold cover screen and a 700+ dp Fold inner screen /
//! tablet:
//! - Never repeats the app top bar's `"Token usage"` title or opens desktop
//!   overlays (`OverlayAnchor`), `hal.layouts` switches, or `host::open`.
//! - Every interactive control meets the 44 px touch target minimum.
//! - Charts render as responsive `VectorScene`s with tap-for-callout hotspots
//!   and `expand_vector_action` full-screen pinch-zoom buttons.
//! - Thread drill-down lives inside the same mounted view (in-view Overview <->
//!   Thread navigation) and pairs a unified timeline `VectorScene` with a
//!   bounded, paged turn-by-turn breakdown list so wire trees stay well under
//!   `MAX_TREE_BYTES`.

use std::collections::{HashMap, HashSet};

use hal_sdk::{util::format_tokens, *};

use crate::{
    FAKE_NOTE, UsagePlugin,
    allowance::{
        group_by_provider, groups_status, is_wide_touch, phone_allowance_body,
        phone_allowance_header,
    },
    display_cost, display_signed_cost,
    model::{self, Axis, BarId, MarkerKind, Turn, Usage},
    overview::{
        OTHER_COLOR, OverviewCtx, OverviewState, ProviderTotal, Range, SceneKey, bars_scene_name,
        build_donut_chart, build_time_slots, coverage_note, donut_scene_name, format_axis_val,
        format_count, format_model_name, format_tokens_big, format_usd, local_day_start,
        local_hour_start, nice_y_axis, plural, primary_secondary, progress_bar, project_label,
        provider_colors, provider_label, provider_name_map, provider_totals,
    },
    pane::{
        ALLOWANCE, OVERVIEW, PART_COLORS, PART_NAMES, Source, Span, bar_tip, clock, note, parts,
        thin, thin_runs, token_line,
    },
    sub_tokens,
};

/// Breakpoint (dp) above which the overview expands to 4-across KPIs and a
/// 2-column provider/project split (Fold inner screen & tablets).
pub(crate) const WIDE_WIDTH: f64 = 600.;
/// Below this chart width (dp), tighten axis margins and shorten hourly labels.
const COMPACT_CHART_WIDTH: f32 = 440.;
/// Turns rendered per page in the drill-down breakdown (keeps wire trees small).
const TURNS_PER_PAGE: usize = 30;
/// Maximum inline request rows rendered inside a single expanded turn.
const MAX_INLINE_REQUESTS: usize = 25;
/// Maximum UTF-8 characters kept for each turn's user-message preview line.
const MAX_PREVIEW_CHARS: usize = 120;
/// Cap on remote phone/tablet view states kept in memory (matches host 64-view cap).
pub(crate) const MAX_REMOTE_PANES: usize = 64;

/// Cache key for the phone thread timeline vector scene.
type TimelineSceneKey = (u64, bool, u32, i32);

/// Per-view state for a remote phone or tablet mount, isolated from desktop's
/// `Panes` slot map and `ViewsChanged` pruning.
pub(crate) struct RemotePane {
    pub(crate) source: Source,
    pub(crate) tokens: bool,
    pub(crate) overview: OverviewState,
    pub(crate) expanded: HashSet<usize>,
    pub(crate) turns_page: usize,
    pub(crate) last_used: u64,
    pub(crate) allowance_opened: bool,
    pub(crate) allowance_provider_filter: Option<String>,
    timeline_scene: Option<String>,
    timeline_key: Option<TimelineSceneKey>,
}

impl RemotePane {
    pub(crate) fn new(tokens: bool, tick: u64) -> Self {
        Self {
            source: Source::Overview,
            tokens,
            overview: OverviewState::default(),
            expanded: HashSet::new(),
            turns_page: 0,
            last_used: tick,
            allowance_opened: false,
            allowance_provider_filter: None,
            timeline_scene: None,
            timeline_key: None,
        }
    }

    pub(crate) fn clear_scenes(&mut self) {
        self.overview.clear_scenes();
        self.clear_timeline_scene();
    }

    fn clear_timeline_scene(&mut self) {
        if let Some(s) = self.timeline_scene.take() {
            host::clear_vector_scene(&s);
        }
        self.timeline_key = None;
    }
}

pub(crate) fn is_touch_form_factor(ff: FormFactor) -> bool {
    matches!(ff, FormFactor::Phone | FormFactor::Tablet)
}

fn phone_pane_key(view_id: u64) -> String {
    format!("phone-{view_id}")
}

fn timeline_scene_name(pane_key: &str) -> String {
    format!("timeline-{pane_key}")
}

/// Insert or touch `view_id` in `panes`, returning any LRU-evicted entry past `cap`.
fn touch_remote_map<'a>(
    panes: &'a mut HashMap<u64, RemotePane>,
    tick: &mut u64,
    view_id: u64,
    default_tokens: bool,
    cap: usize,
) -> (&'a mut RemotePane, Option<RemotePane>) {
    *tick = tick.saturating_add(1);
    let now = *tick;
    let evicted = if !panes.contains_key(&view_id) && panes.len() >= cap {
        panes
            .iter()
            .min_by_key(|(_, p)| p.last_used)
            .map(|(&id, _)| id)
            .and_then(|oldest| panes.remove(&oldest))
    } else {
        None
    };
    let entry = panes.entry(view_id).or_insert_with(|| RemotePane::new(default_tokens, now));
    entry.last_used = now;
    (entry, evicted)
}

impl UsagePlugin {
    /// Touch or create the remote pane state for `view_id`, evicting the least
    /// recently used entry (and its uploaded vector scenes) past [`MAX_REMOTE_PANES`].
    pub(crate) fn touch_remote_pane(&mut self, view_id: u64) -> &mut RemotePane {
        let (entry, evicted) = touch_remote_map(
            &mut self.remote_panes,
            &mut self.remote_tick,
            view_id,
            self.tokens,
            MAX_REMOTE_PANES,
        );
        if let Some(mut old) = evicted {
            old.clear_scenes();
        }
        entry
    }

    /// Render the phone/tablet Token usage panel (overview, allowance, or thread drill-down).
    pub(crate) fn phone_pane(&mut self, view: &ViewInfo) -> El {
        let (source, show_tokens) = {
            let remote = self.touch_remote_pane(view.id);
            (remote.source.clone(), remote.tokens)
        };
        let pane_key = phone_pane_key(view.id);
        match source {
            Source::Thread(thread) => self.phone_thread_pane(view, &pane_key, &thread, show_tokens),
            Source::Allowance => self.phone_allowance_pane(view, &pane_key),
            Source::Overview | Source::Launcher | Source::Follow => {
                self.phone_overview_pane(view, &pane_key, show_tokens)
            }
        }
    }

    /// Handle tap actions originating from a phone or tablet view.
    pub(crate) fn phone_action(&mut self, view_id: u64, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if self.allowance_action(view_id, true, name, arg) {
            return;
        }
        match name {
            "range" => {
                if let Some(r) = Range::parse(arg) {
                    let remote = self.touch_remote_pane(view_id);
                    remote.overview.range = r;
                }
                host::request_render();
            }
            "units" => {
                let on = {
                    let remote = self.touch_remote_pane(view_id);
                    remote.tokens = !remote.tokens;
                    remote.tokens
                };
                self.tokens = on;
                host::kv_set(crate::UNITS_KEY, on.then_some("on"));
                host::request_render();
            }
            "filter-project" => {
                let remote = self.touch_remote_pane(view_id);
                let next = if remote.overview.project_filter.as_deref() == Some(arg) {
                    None
                } else {
                    Some(arg.to_owned())
                };
                remote.overview.project_filter = next;
                host::request_render();
            }
            "filter-provider" => {
                let remote = self.touch_remote_pane(view_id);
                let next = if remote.overview.provider_filter.as_deref() == Some(arg) {
                    None
                } else {
                    Some(arg.to_owned())
                };
                remote.overview.provider_filter = next;
                host::request_render();
            }
            "clear-filters" => {
                let remote = self.touch_remote_pane(view_id);
                remote.overview.project_filter = None;
                remote.overview.provider_filter = None;
                host::request_render();
            }
            "allow-filter-provider" => {
                let remote = self.touch_remote_pane(view_id);
                let next = if remote.allowance_provider_filter.as_deref() == Some(arg) {
                    None
                } else {
                    Some(arg.to_owned())
                };
                remote.allowance_provider_filter = next;
                host::request_render();
            }
            "allow-clear-provider-filter" => {
                let remote = self.touch_remote_pane(view_id);
                remote.allowance_provider_filter = None;
                host::request_render();
            }
            "source" => {
                let target = match Source::parse(arg) {
                    Source::Thread(t) => Source::Thread(t),
                    Source::Allowance => Source::Allowance,
                    Source::Overview | Source::Launcher | Source::Follow => Source::Overview,
                };
                let remote = self.touch_remote_pane(view_id);
                if remote.source != target {
                    if target != Source::Allowance {
                        remote.allowance_opened = false;
                    }
                    remote.source = target;
                    remote.expanded.clear();
                    remote.turns_page = 0;
                    remote.clear_timeline_scene();
                }
                self.forget_threads();
                host::request_render();
            }
            "unarchive-open" => {
                if !arg.is_empty() {
                    host::unarchive_thread(arg);
                    let remote = self.touch_remote_pane(view_id);
                    remote.source = Source::Thread(arg.to_owned());
                    remote.expanded.clear();
                    remote.turns_page = 0;
                    remote.clear_timeline_scene();
                    host::request_render();
                }
            }
            "bar" => {
                let Some((turn_str, _)) = arg.split_once('|') else { return };
                let Ok(turn) = turn_str.parse::<usize>() else { return };
                let remote = self.touch_remote_pane(view_id);
                if !remote.expanded.remove(&turn) {
                    remote.expanded.insert(turn);
                }
                host::request_render();
            }
            "turns-page" => {
                if let Ok(page) = arg.parse::<usize>() {
                    let remote = self.touch_remote_pane(view_id);
                    remote.turns_page = page;
                    remote.expanded.clear();
                    host::request_render();
                }
            }
            _ => {}
        }
    }

    // ---- Phone overview ----------------------------------------------------

    fn phone_overview_pane(&mut self, view: &ViewInfo, pane_key: &str, show_tokens: bool) -> El {
        let now = host::now();
        let offset = host::utc_offset();
        let (range, project_filter, provider_filter) = {
            let remote = self.touch_remote_pane(view.id);
            (
                remote.overview.range,
                remote.overview.project_filter.clone(),
                remote.overview.provider_filter.clone(),
            )
        };
        let (from_at, to_at) = range.bounds(now, offset);
        let query = UsageQuery {
            from_at,
            to_at,
            bucket: range.bucket(),
            utc_offset: offset,
            project: project_filter.clone(),
            provider: provider_filter.clone(),
        };
        let state = host::usage_overview(&query);
        let provider_names = provider_name_map();
        let pane_w = if view.width > 0. { f64::from(view.width) } else { 360. };
        let wide = pane_w >= WIDE_WIDTH;

        let controls = phone_overview_controls(
            range,
            show_tokens,
            state.loading && state.data.is_some(),
            wide,
        );

        let body = match (&state.data, &state.error) {
            (Some(data), _) => {
                let providers = provider_totals(data, show_tokens);
                let colors = provider_colors(&providers);
                let ctx = OverviewCtx {
                    range,
                    show_tokens,
                    providers: &providers,
                    colors: &colors,
                    provider_names: &provider_names,
                    project_filter: project_filter.as_deref(),
                    provider_filter: provider_filter.as_deref(),
                };
                if data.totals.turns == 0 {
                    if let Some(remote) = self.remote_panes.get_mut(&view.id) {
                        remote.overview.clear_scenes();
                    }
                    phone_empty_overview(&ctx, if wide { 16. } else { 12. })
                } else {
                    let (bars_name, donut_name, chart_w, chart_h) = self
                        .sync_phone_overview_scenes(
                            view.id,
                            pane_key,
                            data,
                            pane_w,
                            (now, offset),
                            &ctx,
                        );
                    render_phone_overview_body(
                        data,
                        &ctx,
                        pane_w,
                        (chart_w, chart_h),
                        &bars_name,
                        &donut_name,
                    )
                }
            }
            (None, Some(err)) => {
                if let Some(remote) = self.remote_panes.get_mut(&view.id) {
                    remote.overview.clear_scenes();
                }
                div()
                    .p(20.)
                    .flex_col()
                    .gap(8.)
                    .child(
                        text("Couldn't load usage overview.")
                            .text_size(15.)
                            .medium()
                            .text_color("danger"),
                    )
                    .child(text(err.clone()).text_size(13.).text_color("text-muted"))
            }
            (None, None) => {
                if let Some(remote) = self.remote_panes.get_mut(&view.id) {
                    remote.overview.clear_scenes();
                }
                div()
                    .p(32.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(10.)
                    .child(spinner())
                    .child(text("Loading usage…").text_size(14.).text_color("text-muted"))
            }
        };

        div()
            .size_full()
            .flex_col()
            .child(phone_mode_bar(PhoneMode::Overview, wide))
            .child(controls)
            .child(
                div()
                    .id(format!("phone-overview-{pane_key}"))
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .child(body),
            )
    }

    // ---- Phone allowance ---------------------------------------------------

    /// Standalone phone/tablet Allowance panel (`hal.usage/allowance`), listed
    /// as its own drawer entry next to Token usage.
    pub(crate) fn phone_allowance_panel(&mut self, view: &ViewInfo) -> El {
        let provider_filter = self.touch_remote_pane(view.id).allowance_provider_filter.clone();
        let pane_key = format!("allowance-{}", phone_pane_key(view.id));
        let now = host::now();
        let emitted = self.allowance.emitted();
        self.maybe_refresh_phone_open(view.id, &emitted, now);
        self.arm_allowance_timer(&emitted);

        let wide = is_wide_touch(view);
        let names = self.allowance.provider_names();
        let groups = group_by_provider(&emitted, &names);
        let header = phone_allowance_header(&groups, now, wide);
        let body = phone_allowance_body(
            &groups,
            &self.allowance.unfolded,
            provider_filter.as_deref(),
            now,
            wide,
        );

        div().size_full().flex_col().child(header).child(
            div()
                .id(format!("phone-allowance-panel-{pane_key}"))
                .flex_1()
                .min_h_0()
                .scroll_y()
                .child(body),
        )
    }

    fn phone_allowance_pane(&mut self, view: &ViewInfo, pane_key: &str) -> El {
        let provider_filter = self.touch_remote_pane(view.id).allowance_provider_filter.clone();
        let now = host::now();
        let emitted = self.allowance.emitted();
        self.maybe_refresh_phone_open(view.id, &emitted, now);
        self.arm_allowance_timer(&emitted);

        let wide = is_wide_touch(view);
        let names = self.allowance.provider_names();
        let groups = group_by_provider(&emitted, &names);
        let (any_refreshing, _) = groups_status(&groups);
        let body = phone_allowance_body(
            &groups,
            &self.allowance.unfolded,
            provider_filter.as_deref(),
            now,
            wide,
        );

        div()
            .size_full()
            .flex_col()
            .child(phone_mode_bar(
                PhoneMode::Allowance {
                    refreshing: any_refreshing,
                    show_refresh: !groups.is_empty(),
                },
                wide,
            ))
            .child(
                div()
                    .id(format!("phone-allowance-{pane_key}"))
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .child(body),
            )
    }

    fn sync_phone_overview_scenes(
        &mut self,
        view_id: u64,
        pane_key: &str,
        data: &UsageOverviewData,
        pane_w: f64,
        (now, offset): (u64, i32),
        ctx: &OverviewCtx<'_>,
    ) -> (String, String, f32, f32) {
        let bars_name = bars_scene_name(pane_key);
        let donut_name = donut_scene_name(pane_key);
        let pad_total = if pane_w >= WIDE_WIDTH { 56. } else { 48. };
        let chart_w_px = (pane_w - pad_total).max(220.).round();
        let chart_w = chart_w_px as f32;
        let chart_h = phone_bar_chart_height(chart_w);
        let now_bucket = match ctx.range {
            Range::Today => local_hour_start(now, offset),
            Range::Days7 | Range::Days30 | Range::All => local_day_start(now, offset),
        };
        let scene_key: SceneKey = (
            data.revision,
            ctx.range,
            ctx.show_tokens,
            chart_w_px as u32,
            ctx.project_filter.map(str::to_owned),
            ctx.provider_filter.map(str::to_owned),
            offset,
            now_bucket,
        );
        if let Some(remote) = self.remote_panes.get_mut(&view_id) {
            let ov = &mut remote.overview;
            if ov.bars_key.as_ref() != Some(&scene_key)
                || ov.bars_scene.as_deref() != Some(bars_name.as_str())
            {
                if let Some(old) = ov.bars_scene.take()
                    && old != bars_name
                {
                    host::clear_vector_scene(&old);
                }
                let scene = build_phone_time_chart(data, ctx, chart_w, chart_h, now, offset);
                host::set_vector_scene(&bars_name, &scene);
                ov.bars_scene = Some(bars_name.clone());
                ov.bars_key = Some(scene_key.clone());
            }
            if ov.donut_key.as_ref() != Some(&scene_key)
                || ov.donut_scene.as_deref() != Some(donut_name.as_str())
            {
                if let Some(old) = ov.donut_scene.take()
                    && old != donut_name
                {
                    host::clear_vector_scene(&old);
                }
                let scene = build_donut_chart(data, ctx);
                host::set_vector_scene(&donut_name, &scene);
                ov.donut_scene = Some(donut_name.clone());
                ov.donut_key = Some(scene_key);
            }
        }
        (bars_name, donut_name, chart_w, chart_h)
    }

    // ---- Phone thread drill-down -------------------------------------------

    fn phone_thread_pane(
        &mut self,
        view: &ViewInfo,
        pane_key: &str,
        thread: &str,
        show_tokens: bool,
    ) -> El {
        let pane_w = if view.width > 0. { f64::from(view.width) } else { 360. };
        let wide = pane_w >= WIDE_WIDTH;

        let header = phone_drilldown_header(show_tokens, wide);
        let is_archived = host::thread(thread).is_none()
            && host::archived_threads().iter().any(|a| a.id == thread);

        let body = if is_archived {
            phone_archived_body(thread)
        } else {
            self.data(thread);
            self.render_phone_thread_body(view.id, pane_key, thread, pane_w, show_tokens)
        };

        div().size_full().flex_col().child(header).child(
            div()
                .id(format!("phone-thread-{pane_key}-{thread}"))
                .flex_1()
                .min_h_0()
                .scroll_y()
                .child(body),
        )
    }

    fn sync_phone_timeline_scene(
        &mut self,
        view_id: u64,
        pane_key: &str,
        thread: &str,
        (chart_w, chart_h): (f32, f32),
        show_tokens: bool,
        offset: i32,
    ) -> Option<String> {
        let data = self.threads.get(thread)?;
        let Some(axis) = &data.axis else {
            if let Some(remote) = self.remote_panes.get_mut(&view_id) {
                remote.clear_timeline_scene();
            }
            return None;
        };
        let name = timeline_scene_name(pane_key);
        let scene_key: TimelineSceneKey = (data.version, show_tokens, chart_w as u32, offset);
        let needs_upload = self.remote_panes.get(&view_id).is_none_or(|r| {
            r.timeline_key.as_ref() != Some(&scene_key)
                || r.timeline_scene.as_deref() != Some(name.as_str())
        });
        if needs_upload {
            let scene = build_phone_timeline_scene(
                &data.usage,
                axis,
                chart_w,
                chart_h,
                show_tokens,
                offset,
            );
            host::set_vector_scene(&name, &scene);
            if let Some(remote) = self.remote_panes.get_mut(&view_id) {
                if let Some(old) = remote.timeline_scene.take()
                    && old != name
                {
                    host::clear_vector_scene(&old);
                }
                remote.timeline_scene = Some(name.clone());
                remote.timeline_key = Some(scene_key);
            }
        }
        Some(name)
    }

    fn render_phone_thread_body(
        &mut self,
        view_id: u64,
        pane_key: &str,
        thread: &str,
        pane_w: f64,
        show_tokens: bool,
    ) -> El {
        let wide = pane_w >= WIDE_WIDTH;
        let pad_x: f32 = if wide { 16. } else { 12. };
        let chart_w = (pane_w - f64::from(pad_x) * 2. - 24.).max(220.).round() as f32;
        let chart_h = phone_timeline_height(chart_w);
        let offset = host::utc_offset();

        let timeline_scene_name_opt = self.sync_phone_timeline_scene(
            view_id,
            pane_key,
            thread,
            (chart_w, chart_h),
            show_tokens,
            offset,
        );

        let Some(data) = self.threads.get(thread) else {
            return div().p(20.).child(
                text("Couldn't load thread usage.").text_size(14.).text_color("text-muted"),
            );
        };
        let usage = &data.usage;
        let (expanded, turns_page) = self
            .remote_panes
            .get(&view_id)
            .map(|r| (r.expanded.clone(), r.turns_page))
            .unwrap_or_default();

        let thread_info = host::thread(thread);
        let title = thread_info
            .as_ref()
            .and_then(|t| t.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Untitled thread".into());
        let project = thread_info.as_ref().map(|t| project_label(&t.cwd)).filter(|p| !p.is_empty());

        let mut meta_parts = Vec::new();
        if let Some(p) = project {
            meta_parts.push(p);
        }
        meta_parts.push(format!(
            "{} turn{}",
            format_count(usage.turns.len() as u64),
            plural(usage.turns.len() as u64)
        ));

        let mut col = div().flex_col().gap(12.).px(pad_x).py(12.);
        if data.fake {
            col = col.child(
                div()
                    .px(10.)
                    .py(6.)
                    .rounded(ui::CARD_RADIUS)
                    .bg(faded("warning", 0.14))
                    .text_size(12.)
                    .text_color("warning")
                    .child(FAKE_NOTE),
            );
        }

        col = col
            .child(
                div()
                    .flex_col()
                    .gap(3.)
                    .child(
                        sel_text(title)
                            .text_size(17.)
                            .semibold()
                            .line_height(1.3)
                            .text_color("text"),
                    )
                    .child(text(meta_parts.join(" · ")).text_size(12.).text_color("text-faint")),
            )
            .child(phone_thread_totals(usage, wide));

        if let Some(n) = note(usage) {
            col = col.child(
                div().px(2.).text_size(12.).text_color("text-faint").line_height(1.4).child(n),
            );
        }

        if let Some(scene_name) = timeline_scene_name_opt {
            col = col.child(phone_timeline_card(usage, &scene_name, chart_w, chart_h));
        } else {
            let why = if usage.timeless > 0 {
                "Its turns are from before the app recorded when they ended: only their cost is known."
            } else {
                "Nothing yet: the thread hasn't used any tokens."
            };
            col = col.child(
                phone_card()
                    .child(text(why).text_size(13.).text_color("text-muted").line_height(1.4)),
            );
        }

        if !usage.turns.is_empty() {
            col = col.child(phone_turns_card(usage, show_tokens, offset, &expanded, turns_page));
        }

        col
    }
}

// ---- Overview UI components ------------------------------------------------

fn phone_card() -> El {
    div()
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(ui::MENU_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
}

#[derive(Clone, Copy)]
enum PhoneMode {
    Overview,
    Allowance { refreshing: bool, show_refresh: bool },
}

fn phone_mode_bar(mode: PhoneMode, wide: bool) -> El {
    let allowance_active = matches!(mode, PhoneMode::Allowance { .. });
    let (refreshing, show_refresh) = match mode {
        PhoneMode::Overview => (false, false),
        PhoneMode::Allowance { refreshing, show_refresh } => (refreshing, show_refresh),
    };
    let tab = |label: &str, target: &str, active: bool| {
        div()
            .flex_1()
            .min_w_0()
            .min_h(44.)
            .px(8.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .flex_row()
            .items_center()
            .justify_center()
            .text_size(13.)
            .nowrap()
            .when(active, |d| d.bg(faded("accent", 0.16)).text_color("accent").semibold())
            .when(!active, |d| d.text_color("text-muted").medium())
            .on_click(action("source", target))
            .child(label.to_owned())
    };
    let strip = div()
        .flex_1()
        .min_w_0()
        .flex_row()
        .p(2.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(tab("Overview", OVERVIEW, !allowance_active))
        .child(tab("Allowance", ALLOWANCE, allowance_active));

    div()
        .flex_none()
        .w_full()
        .px(if wide { 16. } else { 12. })
        .pt(8.)
        .pb(if allowance_active { 8. } else { 0. })
        .when(allowance_active, |d| d.border_b(1.).border_color("border"))
        .flex_row()
        .items_center()
        .gap(8.)
        .child(strip)
        .when(allowance_active && refreshing, |d| {
            d.child(div().min_h(44.).px(8.).flex_row().items_center().child(spinner()))
        })
        .when(allowance_active && !refreshing && show_refresh, |d| {
            d.child(
                div()
                    .flex_none()
                    .min_h(44.)
                    .px(12.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_size(13.)
                    .text_color("text-muted")
                    .on_click("allow-refresh-all")
                    .child(icon("refresh").size(14.)),
            )
        })
}

fn phone_overview_controls(range: Range, show_tokens: bool, refreshing: bool, wide: bool) -> El {
    let range_strip = div()
        .flex_1()
        .min_w_0()
        .flex_row()
        .p(2.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .children(Range::ALL.iter().map(|&(r, id, label, _)| {
            let active = r == range;
            div()
                .flex_1()
                .min_w_0()
                .min_h(44.)
                .px(4.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .flex_row()
                .items_center()
                .justify_center()
                .text_size(13.)
                .nowrap()
                .when(active, |d| d.bg(faded("accent", 0.16)).text_color("accent").semibold())
                .when(!active, |d| d.text_color("text-muted").medium())
                .on_click(action("range", id))
                .child(label)
        }));

    div()
        .flex_none()
        .w_full()
        .px(if wide { 16. } else { 12. })
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .flex_row()
        .items_center()
        .gap(8.)
        .child(range_strip)
        .when(refreshing, |d| d.child(spinner()))
        .child(phone_units_toggle(show_tokens))
}

fn phone_units_toggle(show_tokens: bool) -> El {
    let seg = |label: &str, active: bool| {
        div()
            .min_w(38.)
            .min_h(44.)
            .px(8.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .flex_row()
            .items_center()
            .justify_center()
            .text_size(13.)
            .nowrap()
            .when(active, |d| d.bg(faded("accent", 0.16)).text_color("accent").semibold())
            .when(!active, |d| d.text_color("text-muted").medium())
            .child(label.to_owned())
    };
    div()
        .flex_none()
        .flex_row()
        .p(2.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .on_click(action("units", ""))
        .child(seg("$", !show_tokens))
        .child(seg("Tok", show_tokens))
}

fn phone_active_filters(ctx: &OverviewCtx<'_>) -> Option<El> {
    if ctx.project_filter.is_none() && ctx.provider_filter.is_none() {
        return None;
    }
    let chip = |label: String, act: String| {
        div()
            .min_h(44.)
            .px(12.)
            .rounded(ui::CONTROL_RADIUS)
            .bg(faded("accent", 0.14))
            .border_1()
            .border_color(faded("accent", 0.35))
            .flex_row()
            .items_center()
            .gap(6.)
            .text_size(13.)
            .medium()
            .text_color("accent")
            .on_click(act)
            .child(text(label).truncate())
            .child(text("×").text_color("accent"))
    };
    let mut row = div().flex_row().flex_wrap().items_center().gap(8.);
    if let Some(proj) = ctx.project_filter {
        row = row.child(chip(project_label(proj), action("filter-project", proj)));
    }
    if let Some(prov) = ctx.provider_filter {
        row = row
            .child(chip(provider_label(prov, ctx.provider_names), action("filter-provider", prov)));
    }
    if ctx.project_filter.is_some() && ctx.provider_filter.is_some() {
        row = row.child(
            div()
                .min_h(44.)
                .px(12.)
                .rounded(ui::CONTROL_RADIUS)
                .border_1()
                .border_color("border")
                .flex_row()
                .items_center()
                .text_size(13.)
                .text_color("text-muted")
                .on_click(action("clear-filters", ""))
                .child("Clear all"),
        );
    }
    Some(row)
}

fn render_phone_overview_body(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    pane_w: f64,
    (chart_w, chart_h): (f32, f32),
    bars_scene: &str,
    donut_scene: &str,
) -> El {
    let totals = &data.totals;
    let wide = pane_w >= WIDE_WIDTH;
    let pad_x = if wide { 16. } else { 12. };

    let threads = if ctx.show_tokens { &data.threads_by_tokens } else { &data.threads_by_cost };
    let mut col = div().flex_col().gap(12.).px(pad_x).py(12.);

    if let Some(filters) = phone_active_filters(ctx) {
        col = col.child(filters);
    }

    col = col.child(phone_kpi_grid(totals, ctx.show_tokens, wide));

    if let Some(note) = coverage_note(totals) {
        col = col.child(
            div().px(2.).text_size(12.).text_color("text-faint").line_height(1.4).child(note),
        );
    }

    col = col.child(phone_time_chart_card(ctx, chart_w, chart_h, bars_scene));

    let pad_x_f64 = f64::from(pad_x);
    let half_card_w = if wide {
        (pane_w - pad_x_f64 * 2. - 12.) / 2. - 24.
    } else {
        pane_w - pad_x_f64 * 2. - 24.
    };
    let models_card = phone_provider_and_model_card(data, ctx, donut_scene, half_card_w >= 340.);
    let projects_card = phone_projects_card(&data.projects, ctx);

    if wide {
        col = col.child(
            div()
                .flex_row()
                .items_start()
                .gap(12.)
                .child(div().flex_1().min_w_0().child(models_card))
                .child(div().flex_1().min_w_0().child(projects_card)),
        );
    } else {
        col = col.child(models_card).child(projects_card);
    }

    col.child(phone_top_threads_card(threads, ctx))
}

fn phone_empty_overview(ctx: &OverviewCtx<'_>, pad_x: f32) -> El {
    let label = match ctx.range {
        Range::Today => "today",
        Range::Days7 => "in the last 7 days",
        Range::Days30 => "in the last 30 days",
        Range::All => "yet",
    };
    let mut detail = Vec::new();
    if let Some(p) = ctx.project_filter {
        detail.push(format!("project {}", project_label(p)));
    }
    if let Some(p) = ctx.provider_filter {
        detail.push(format!("provider {}", provider_label(p, ctx.provider_names)));
    }
    let has_filter = !detail.is_empty();
    let title = if has_filter {
        format!("No usage recorded {label} for {}.", detail.join(" · "))
    } else {
        format!("No usage recorded {label}.")
    };
    div()
        .px(pad_x)
        .py(24.)
        .flex_col()
        .gap(10.)
        .when_some(phone_active_filters(ctx), |d, f| d.child(f))
        .child(text(title).text_size(15.).medium().text_color("text-muted").line_height(1.35))
        .when(has_filter, |d| {
            d.child(
                div().flex_row().child(
                    div()
                        .min_h(44.)
                        .px(14.)
                        .rounded(ui::CONTROL_RADIUS)
                        .border_1()
                        .border_color("border")
                        .bg("surface")
                        .flex_row()
                        .items_center()
                        .text_size(14.)
                        .medium()
                        .text_color("text")
                        .on_click(action("clear-filters", ""))
                        .child("Clear filters"),
                ),
            )
        })
        .when(!has_filter && ctx.range == Range::Today, |d| {
            d.child(
                text("Try 7d, 30d or All above, or send a message in any thread.")
                    .text_size(13.)
                    .text_color("text-faint")
                    .line_height(1.4),
            )
        })
}

fn phone_metric_card(label: &str, value: String, sub: String, color: &str, emphasized: bool) -> El {
    div()
        .flex_1()
        .min_w_0()
        .flex_col()
        .gap(3.)
        .px(12.)
        .py(10.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color(if emphasized { "border-strong" } else { "border" })
        .child(text(label.to_owned()).text_size(11.).medium().text_color("text-faint").truncate())
        .child(text(value).text_size(18.).semibold().mono().text_color(color.to_owned()).truncate())
        .child(text(sub).text_size(11.).text_color("text-muted").truncate())
}

fn phone_kpi_grid(t: &UsageTotals, show_tokens: bool, wide: bool) -> El {
    let est = t.estimated_usd_turns > 0;
    let cache_written = t.cache_written_5m_tokens.saturating_add(t.cache_written_1h_tokens);
    let hit_denom =
        t.input_tokens.saturating_add(t.cache_read_tokens).saturating_add(cache_written);
    let hit_rate = (hit_denom > 0).then(|| t.cache_read_tokens as f64 / hit_denom as f64);

    let cost_sub = if t.sub_cost_usd > 0.0001 {
        format!(
            "main {} · sub {}",
            format_usd(t.main_cost_usd, est),
            format_usd(t.sub_cost_usd, est)
        )
    } else {
        format!("{} measured", format_count(t.usd_measured_turns))
    };
    let saved_color = if t.saved_usd < 0. { "danger" } else { "success" };
    let saved_sub = match hit_rate {
        Some(r) => format!("{:.0}% hit rate", r * 100.),
        None => "no prompt cache".into(),
    };
    let tok_sub = format!(
        "in {} · out {}",
        format_tokens_big(t.input_tokens),
        format_tokens_big(t.output_tokens),
    );
    let activity_sub = format!(
        "{} thread{} · {} req",
        format_count(t.threads),
        plural(t.threads),
        format_count(t.request_count),
    );

    let c1 = phone_metric_card(
        "Total cost",
        format_usd(t.cost_usd, est),
        cost_sub,
        "text",
        !show_tokens,
    );
    let c2 = phone_metric_card(
        "Saved by cache",
        format_usd(t.saved_usd, est),
        saved_sub,
        saved_color,
        false,
    );
    let c3 = phone_metric_card(
        "Total tokens",
        format_tokens_big(t.total_tokens),
        tok_sub,
        "text",
        show_tokens,
    );
    let c4 = phone_metric_card(
        "Activity",
        format!("{} turn{}", format_count(t.turns), plural(t.turns)),
        activity_sub,
        "text",
        false,
    );

    if wide {
        div().flex_row().gap(10.).child(c1).child(c2).child(c3).child(c4)
    } else {
        div()
            .flex_col()
            .gap(8.)
            .child(div().flex_row().gap(8.).child(c1).child(c2))
            .child(div().flex_row().gap(8.).child(c3).child(c4))
    }
}

fn phone_time_chart_card(
    ctx: &OverviewCtx<'_>,
    chart_w: f32,
    chart_h: f32,
    bars_scene: &str,
) -> El {
    let granularity = match ctx.range {
        Range::Today => "Hourly",
        Range::Days7 | Range::Days30 | Range::All => "Daily",
    };
    let metric = if ctx.show_tokens { "tokens" } else { "spend" };
    let title = format!("{granularity} {metric} by provider");

    let legend = div().flex_row().flex_wrap().items_center().gap(10.).children(
        ctx.providers.iter().map(|p| {
            let color = ctx.colors.get(&p.provider).copied().unwrap_or(OTHER_COLOR);
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .child(div().size(8.).rounded_full().flex_none().bg(color))
                .child(
                    text(provider_label(&p.provider, ctx.provider_names))
                        .text_size(12.)
                        .text_color("text-muted"),
                )
        }),
    );

    let expand_btn = div()
        .size(44.)
        .flex_none()
        .rounded(ui::CONTROL_RADIUS)
        .flex_row()
        .items_center()
        .justify_center()
        .text_color("text-muted")
        .on_click(expand_vector_action(bars_scene))
        .child(icon("maximize").size(16.));

    phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_col()
                        .gap(4.)
                        .child(text(title).text_size(14.).semibold().text_color("text"))
                        .when(!ctx.providers.is_empty(), |d| d.child(legend)),
                )
                .child(expand_btn),
        )
        .child(
            div()
                .w_full()
                .aspect_ratio(chart_w / chart_h)
                .child(image(format!("vector:{bars_scene}")).size_full()),
        )
        .child(text("Tap any bar for breakdown").text_size(11.).text_color("text-faint"))
}

fn phone_provider_and_model_card(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    donut_scene: &str,
    side_by_side_donut: bool,
) -> El {
    let total_val: f64 = ctx.providers.iter().map(|p| p.value(ctx.show_tokens)).sum();
    let provider_rows = div()
        .flex_1()
        .min_w_0()
        .flex_col()
        .gap(4.)
        .children(ctx.providers.iter().map(|p| phone_provider_row(p, total_val, ctx)));

    let donut_size = if side_by_side_donut { 124. } else { 120. };
    let donut = div()
        .size(donut_size)
        .flex_none()
        .child(image(format!("vector:{donut_scene}")).size_full());

    let provider_block = if side_by_side_donut {
        div().flex_row().items_center().gap(14.).child(donut).child(provider_rows)
    } else {
        div()
            .flex_col()
            .gap(10.)
            .child(div().w_full().flex_row().justify_center().child(donut))
            .child(provider_rows)
    };

    let mut models: Vec<&UsageModelRow> = data.models.iter().collect();
    models.sort_by(|a, b| {
        let va = if ctx.show_tokens { a.total_tokens as f64 } else { a.cost_usd };
        let vb = if ctx.show_tokens { b.total_tokens as f64 } else { b.cost_usd };
        vb.partial_cmp(&va).unwrap_or(std::cmp::Ordering::Equal)
    });
    let max_model = models
        .iter()
        .map(|m| if ctx.show_tokens { m.total_tokens as f64 } else { m.cost_usd })
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);

    let model_rows = div()
        .flex_col()
        .gap(8.)
        .children(models.into_iter().take(10).map(|m| phone_model_row(m, max_model, ctx)));

    phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(text("By provider & model").text_size(14.).semibold().text_color("text"))
                .when(ctx.providers.len() > 1, |d| {
                    d.child(text("Tap provider to filter").text_size(11.).text_color("text-faint"))
                }),
        )
        .child(provider_block)
        .when(!data.models.is_empty(), |d| {
            d.child(div().h(1.).w_full().bg("border")).child(model_rows)
        })
}

fn phone_provider_row(p: &ProviderTotal, total_val: f64, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&p.provider).copied().unwrap_or(OTHER_COLOR);
    let share = if total_val > 0. { p.value(ctx.show_tokens) / total_val * 100. } else { 0. };
    let active = ctx.provider_filter == Some(p.provider.as_str());
    let (primary, secondary) = primary_secondary(p.cost, p.tokens, p.estimated, ctx.show_tokens);

    div()
        .min_h(44.)
        .px(10.)
        .py(8.)
        .rounded(ui::CONTROL_RADIUS)
        .flex_row()
        .items_center()
        .gap(8.)
        .when(active, |d| {
            d.bg(faded("accent", 0.14)).border_1().border_color(faded("accent", 0.35))
        })
        .on_click(action("filter-provider", &p.provider))
        .child(div().size(9.).rounded_full().flex_none().bg(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(
                    text(provider_label(&p.provider, ctx.provider_names))
                        .text_size(14.)
                        .medium()
                        .text_color("text")
                        .truncate(),
                )
                .child(text(format!("{share:.0}%")).text_size(12.).mono().text_color("text-faint")),
        )
        .child(
            div()
                .flex_none()
                .flex_col()
                .items_end()
                .gap(1.)
                .child(text(primary).text_size(13.).semibold().mono().text_color("text").nowrap())
                .child(text(secondary).text_size(11.).mono().text_color("text-faint").nowrap()),
        )
}

fn phone_model_row(m: &UsageModelRow, max_model: f64, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&m.provider).copied().unwrap_or(OTHER_COLOR);
    let val = if ctx.show_tokens { m.total_tokens as f64 } else { m.cost_usd };
    let pct = (val / max_model).clamp(0., 1.) as f32;
    let label = format_model_name(&m.model);
    let (primary, secondary) =
        primary_secondary(m.cost_usd, m.total_tokens, m.estimated_usd, ctx.show_tokens);

    div()
        .flex_col()
        .gap(4.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(div().size(7.).rounded_full().flex_none().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(13.)
                        .medium()
                        .text_color("text")
                        .child(label),
                )
                .child(text(primary).text_size(13.).semibold().mono().text_color("text").nowrap()),
        )
        .child(div().pl(13.).text_size(11.).mono().text_color("text-faint").child(format!(
            "{secondary} · {} turn{}",
            format_count(m.turns),
            plural(m.turns)
        )))
        .child(progress_bar(pct, color))
}

fn phone_projects_card(projects: &[UsageProjectRow], ctx: &OverviewCtx<'_>) -> El {
    let mut sorted: Vec<&UsageProjectRow> = projects.iter().collect();
    sorted.sort_by(|a, b| {
        let va = if ctx.show_tokens { a.total_tokens as f64 } else { a.cost_usd };
        let vb = if ctx.show_tokens { b.total_tokens as f64 } else { b.cost_usd };
        vb.partial_cmp(&va).unwrap_or(std::cmp::Ordering::Equal)
    });
    let max_val = sorted
        .iter()
        .map(|p| if ctx.show_tokens { p.total_tokens as f64 } else { p.cost_usd })
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);
    let total_val: f64 = sorted
        .iter()
        .map(|p| if ctx.show_tokens { p.total_tokens as f64 } else { p.cost_usd })
        .sum();

    let rows = div().flex_col().gap(4.).children(sorted.into_iter().take(15).map(|p| {
        let val = if ctx.show_tokens { p.total_tokens as f64 } else { p.cost_usd };
        let pct = (val / max_val).clamp(0., 1.) as f32;
        let share = if total_val > 0. { val / total_val * 100. } else { 0. };
        let active = ctx.project_filter == Some(p.project.as_str());
        let name = project_label(&p.project);
        let (primary, secondary) =
            primary_secondary(p.cost_usd, p.total_tokens, p.estimated_usd, ctx.show_tokens);

        div()
            .min_h(44.)
            .px(10.)
            .py(8.)
            .rounded(ui::CONTROL_RADIUS)
            .flex_col()
            .gap(4.)
            .when(active, |d| {
                d.bg(faded("accent", 0.14)).border_1().border_color(faded("accent", 0.35))
            })
            .on_click(action("filter-project", &p.project))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(14.)
                            .medium()
                            .text_color("text")
                            .child(name),
                    )
                    .child(
                        text(primary).text_size(13.).semibold().mono().text_color("text").nowrap(),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(8.)
                    .child(
                        text(format!(
                            "{} thread{} · {} turn{}",
                            format_count(p.threads),
                            plural(p.threads),
                            format_count(p.turns),
                            plural(p.turns),
                        ))
                        .text_size(11.)
                        .text_color("text-faint")
                        .truncate(),
                    )
                    .child(
                        text(format!("{secondary} · {share:.0}%"))
                            .text_size(11.)
                            .mono()
                            .text_color("text-faint")
                            .nowrap(),
                    ),
            )
            .child(progress_bar(pct, "accent"))
    }));

    phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(text("By project").text_size(14.).semibold().text_color("text"))
                .child(text("Tap to filter").text_size(11.).text_color("text-faint")),
        )
        .child(rows)
}

fn phone_top_threads_card(threads: &[UsageThreadRow], ctx: &OverviewCtx<'_>) -> El {
    let max_val = threads
        .iter()
        .map(|t| if ctx.show_tokens { t.total_tokens as f64 } else { t.cost_usd })
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);

    let rows = div()
        .flex_col()
        .gap(2.)
        .children(threads.iter().take(20).map(|t| phone_thread_row(t, max_val, ctx)));

    phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(text("Top threads").text_size(14.).semibold().text_color("text"))
                .child(
                    text(if ctx.show_tokens { "By tokens" } else { "By cost" })
                        .text_size(11.)
                        .text_color("text-faint"),
                ),
        )
        .child(rows)
}

fn phone_thread_row(t: &UsageThreadRow, max_val: f64, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&t.provider).copied().unwrap_or(OTHER_COLOR);
    let val = if ctx.show_tokens { t.total_tokens as f64 } else { t.cost_usd };
    let pct = (val / max_val).clamp(0., 1.) as f32;
    let title = if t.title.is_empty() { "Untitled thread" } else { t.title.as_str() };
    let (primary, secondary) =
        primary_secondary(t.cost_usd, t.total_tokens, t.estimated_usd, ctx.show_tokens);

    div()
        .min_h(56.)
        .px(8.)
        .py(10.)
        .rounded(ui::CONTROL_RADIUS)
        .flex_col()
        .gap(6.)
        .on_click(action("source", &t.thread_id))
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .child(div().mt(5.).size(8.).rounded_full().flex_none().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(14.)
                        .medium()
                        .line_height(1.3)
                        .text_color("text")
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .child(
                            text(primary)
                                .text_size(13.)
                                .semibold()
                                .mono()
                                .text_color("text")
                                .nowrap(),
                        )
                        .child(icon("chevron-right").size(14.).text_color("text-faint")),
                ),
        )
        .child(
            div()
                .pl(16.)
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(6.)
                .when(!t.project.is_empty(), |d| {
                    d.child(
                        div()
                            .px(6.)
                            .py(2.)
                            .rounded(ui::BADGE_RADIUS)
                            .bg("surface-hover")
                            .text_size(11.)
                            .text_color("text-muted")
                            .child(project_label(&t.project)),
                    )
                })
                .when(t.archived, |d| {
                    d.child(
                        div()
                            .px(6.)
                            .py(2.)
                            .rounded(ui::BADGE_RADIUS)
                            .border_1()
                            .border_color("border")
                            .text_size(11.)
                            .text_color("text-faint")
                            .child("archived"),
                    )
                })
                .child(
                    text(format!(
                        "{} turn{} · {secondary}",
                        format_count(t.turns),
                        plural(t.turns),
                    ))
                    .text_size(11.)
                    .mono()
                    .text_color("text-faint"),
                ),
        )
        .child(div().pl(16.).child(progress_bar(pct, color)))
}

// ---- Drill-down UI components ----------------------------------------------

fn phone_drilldown_header(show_tokens: bool, wide: bool) -> El {
    let back = div()
        .min_h(44.)
        .px(8.)
        .rounded(ui::CONTROL_RADIUS)
        .flex_row()
        .items_center()
        .gap(6.)
        .text_color("accent")
        .on_click(action("source", "overview"))
        .child(icon("arrow-left").size(16.))
        .child(text("Overview").text_size(14.).medium());

    div()
        .flex_none()
        .w_full()
        .min_h(48.)
        .px(if wide { 12. } else { 8. })
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .child(back)
        .child(phone_units_toggle(show_tokens))
}

fn phone_archived_body(thread: &str) -> El {
    div().p(16.).child(
        phone_card()
            .child(text("This thread is archived.").text_size(15.).medium().text_color("text"))
            .child(
                text(
                    "Archived threads aren't loaded in memory, so their turn-by-turn timeline is unavailable until restored.",
                )
                .text_size(13.)
                .text_color("text-muted")
                .line_height(1.4),
            )
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(8.)
                    .child(
                        div()
                            .min_h(44.)
                            .px(14.)
                            .rounded(ui::CONTROL_RADIUS)
                            .bg(faded("accent", 0.16))
                            .border_1()
                            .border_color(faded("accent", 0.35))
                            .flex_row()
                            .items_center()
                            .text_size(13.)
                            .medium()
                            .text_color("accent")
                            .on_click(action("unarchive-open", thread))
                            .child("Unarchive & view timeline"),
                    )
                    .child(
                        div()
                            .min_h(44.)
                            .px(14.)
                            .rounded(ui::CONTROL_RADIUS)
                            .border_1()
                            .border_color("border")
                            .flex_row()
                            .items_center()
                            .text_size(13.)
                            .text_color("text-muted")
                            .on_click(action("source", "overview"))
                            .child("Back to overview"),
                    ),
            ),
    )
}

fn phone_thread_totals(usage: &Usage, wide: bool) -> El {
    let est = usage.has_estimated_usd();
    let total_cost = usage.cost().map_or_else(|| "—".to_owned(), |c| display_cost(c, est));
    let cost_sub = if est { "estimated USD".into() } else { "total spend".into() };
    let has_sub = !usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.);

    let mut cards = vec![phone_metric_card("Cost", total_cost, cost_sub, "text", false)];

    if usage.has_cache
        && let Some(saved) = usage.saved()
    {
        let color = if saved < 0. { "danger" } else { "success" };
        let sub = usage
            .main
            .tokens
            .hit_rate()
            .map_or_else(|| "prompt cache".into(), |r| format!("{:.0}% hit rate", r * 100.));
        cards.push(phone_metric_card(
            "Saved by cache",
            display_signed_cost(saved, est),
            sub,
            color,
            false,
        ));
    }

    let main_tok = sub_tokens(&usage.main.tokens);
    let main_sub = format!(
        "in {} · out {}",
        format_tokens(usage.main.tokens.input),
        format_tokens(usage.main.tokens.output),
    );
    cards.push(phone_metric_card(
        "Main agent",
        format_tokens_big(main_tok),
        main_sub,
        "text",
        false,
    ));

    if has_sub {
        let sub_val = usage
            .sub
            .cost
            .map(|c| display_cost(c, est))
            .unwrap_or_else(|| format_tokens_big(sub_tokens(&usage.sub.tokens)));
        let sub_detail = format!("{} tokens", format_tokens_big(sub_tokens(&usage.sub.tokens)));
        cards.push(phone_metric_card("Subagents", sub_val, sub_detail, "text", false));
    }

    if wide {
        div().flex_row().gap(10.).children(cards)
    } else {
        let mut col = div().flex_col().gap(8.);
        let mut iter = cards.into_iter();
        while let Some(a) = iter.next() {
            match iter.next() {
                Some(b) => col = col.child(div().flex_row().gap(8.).child(a).child(b)),
                None => col = col.child(div().flex_row().gap(8.).child(a)),
            }
        }
        col
    }
}

fn phone_timeline_card(usage: &Usage, scene_name: &str, chart_w: f32, chart_h: f32) -> El {
    let legend = div().flex_row().flex_wrap().items_center().gap(10.).children(
        (0..4).filter(|i| usage.has_cache || *i >= 2).map(|i| {
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .child(div().size(8.).rounded_full().flex_none().bg(PART_COLORS[i]))
                .child(text(PART_NAMES[i]).text_size(11.).text_color("text-faint"))
        }),
    );

    let ctx_max = usage
        .turns
        .iter()
        .flat_map(|t| t.requests.iter())
        .filter(|r| r.is_main())
        .map(|r| r.tokens.context())
        .max()
        .unwrap_or(0);
    let cum_cost: f64 = usage.turns.iter().filter_map(Turn::cost).sum();

    let line_legend = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(12.)
        .when(ctx_max > 0, |d| {
            d.child(
                text(format!("Context up to {}", format_tokens(ctx_max)))
                    .text_size(11.)
                    .text_color("info"),
            )
        })
        .when(cum_cost > 0., |d| {
            d.child(
                text(format!("Cumulative {}", display_cost(cum_cost, usage.has_estimated_usd())))
                    .text_size(11.)
                    .text_color("accent"),
            )
        });

    let expand_btn = div()
        .size(44.)
        .flex_none()
        .rounded(ui::CONTROL_RADIUS)
        .flex_row()
        .items_center()
        .justify_center()
        .text_color("text-muted")
        .on_click(expand_vector_action(scene_name))
        .child(icon("maximize").size(16.));

    phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_col()
                        .gap(4.)
                        .child(text("Timeline").text_size(14.).semibold().text_color("text"))
                        .child(legend),
                )
                .child(expand_btn),
        )
        .child(
            div()
                .w_full()
                .aspect_ratio(chart_w / chart_h)
                .child(image(format!("vector:{scene_name}")).size_full()),
        )
        .child(line_legend)
}

/// Shared display context for rendering turn rows in [`phone_turns_card`].
struct TurnRowCtx {
    max_turn: f64,
    show_tokens: bool,
    utc_offset: i32,
}

/// Truncate a single preview line to at most `max_chars` Unicode scalar values,
/// keeping wire payloads bounded even if a user pasted a huge single-line blob.
fn truncate_preview(line: &str, max_chars: usize) -> String {
    match line.char_indices().nth(max_chars) {
        Some((byte_ix, _)) => format!("{}…", line.get(..byte_ix).unwrap_or(line).trim_end()),
        None => line.to_owned(),
    }
}

/// Format `(primary, secondary)` labels for a turn without inventing `$0.00`
/// for unpriced/local turns or `"0"` tokens for pre-recording cost-only turns.
fn format_turn_metrics(
    cost: Option<f64>,
    main_tok: u64,
    estimated: bool,
    show_tokens: bool,
) -> (String, String) {
    let cost_str = cost.map(|c| display_cost(c, estimated));
    let tok_str = (main_tok > 0).then(|| format_tokens_big(main_tok));
    if show_tokens {
        (tok_str.unwrap_or_else(|| "—".into()), cost_str.unwrap_or_default())
    } else {
        (cost_str.unwrap_or_else(|| "—".into()), tok_str.unwrap_or_default())
    }
}

fn phone_turns_card(
    usage: &Usage,
    show_tokens: bool,
    utc_offset: i32,
    expanded: &HashSet<usize>,
    turns_page: usize,
) -> El {
    let max_turn: f64 = (0..usage.turns.len())
        .map(|ti| parts(usage, BarId { turn: ti, request: None }, show_tokens).iter().sum::<f64>())
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);

    // Map user item ids to a bounded first-line preview so giant single-line
    // pastes cannot blow past MAX_TREE_BYTES.
    let user_previews: HashMap<u64, String> = usage
        .markers
        .iter()
        .filter_map(|m| match (m.item, &m.kind) {
            (Some(id), MarkerKind::User(body)) => {
                let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                (!first.is_empty()).then(|| (id, truncate_preview(first, MAX_PREVIEW_CHARS)))
            }
            _ => None,
        })
        .collect();

    let total = usage.turns.len();
    let total_pages = total.div_ceil(TURNS_PER_PAGE).max(1);
    let page = turns_page.min(total_pages - 1);
    let start = page * TURNS_PER_PAGE;
    let end = (start + TURNS_PER_PAGE).min(total);
    let ctx = TurnRowCtx { max_turn, show_tokens, utc_offset };

    let rows = div().flex_col().gap(4.).children((start..end).map(|ti| {
        let preview =
            usage.turns[ti].user.and_then(|id| user_previews.get(&id).map(String::as_str));
        phone_turn_row(usage, ti, &ctx, expanded.contains(&ti), preview)
    }));

    let mut card = phone_card()
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    text(format!("Turns ({})", format_count(total as u64)))
                        .text_size(14.)
                        .semibold()
                        .text_color("text"),
                )
                .child(text("Tap to expand").text_size(11.).text_color("text-faint")),
        )
        .child(rows);

    if total_pages > 1 {
        card = card.child(phone_turns_pager(page, total_pages, start + 1, end, total));
    }

    card
}

fn phone_turns_pager(page: usize, total_pages: usize, from: usize, to: usize, total: usize) -> El {
    let nav_btn = |label: &str, target: Option<usize>| {
        let mut el = div()
            .min_h(44.)
            .px(12.)
            .rounded(ui::CONTROL_RADIUS)
            .border_1()
            .border_color("border")
            .flex_row()
            .items_center()
            .text_size(13.)
            .medium();
        if let Some(p) = target {
            el = el.text_color("accent").on_click(action("turns-page", p));
        } else {
            el = el.text_color("text-faint").opacity(0.45);
        }
        el.child(label.to_owned())
    };
    div()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .child(nav_btn("‹ Prev", page.checked_sub(1)))
        .child(
            text(format!("{from}–{to} of {}", format_count(total as u64)))
                .text_size(12.)
                .mono()
                .text_color("text-faint"),
        )
        .child(nav_btn("Next ›", (page + 1 < total_pages).then_some(page + 1)))
}

fn phone_turn_row(
    usage: &Usage,
    ti: usize,
    ctx: &TurnRowCtx,
    is_expanded: bool,
    preview: Option<&str>,
) -> El {
    let turn = &usage.turns[ti];
    let est = turn.is_estimated_usd();
    let p = parts(usage, BarId { turn: ti, request: None }, ctx.show_tokens);
    let total_val: f64 = p.iter().sum();
    let bar_frac = (total_val / ctx.max_turn).clamp(0., 1.) as f32;
    let main_tok = sub_tokens(&turn.main.tokens);
    let (primary, secondary) = format_turn_metrics(turn.cost(), main_tok, est, ctx.show_tokens);
    let req_count = turn.main_requests().count();
    let rewrite = turn.rewrite();

    let mut sub_parts = Vec::new();
    if let Some(m) = turn.models.first() {
        sub_parts.push(m.clone());
    }
    if req_count > 0 {
        sub_parts.push(format!("{req_count} req"));
    }
    if !secondary.is_empty() {
        sub_parts.push(secondary);
    }
    if usage.has_cache
        && let Some(saved) = turn.main.saved
    {
        sub_parts.push(format!("saved {}", display_signed_cost(saved, est)));
    }
    if let Some(sub_c) = turn.sub.cost.filter(|c| *c > 0.) {
        sub_parts.push(format!("sub {}", display_cost(sub_c, est)));
    }

    let header = div()
        .min_h(52.)
        .px(10.)
        .py(8.)
        .flex_col()
        .gap(5.)
        .on_click(action("bar", format!("{ti}|-")))
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .child(
                            text(format!("Turn {}", ti + 1))
                                .text_size(13.)
                                .semibold()
                                .text_color("text"),
                        )
                        .child(
                            text(clock(turn.start_ms, ctx.utc_offset))
                                .text_size(11.)
                                .mono()
                                .text_color("text-faint"),
                        )
                        .when(turn.item.is_none(), |d| {
                            d.child(
                                div()
                                    .px(5.)
                                    .py(1.)
                                    .rounded(ui::BADGE_RADIUS)
                                    .bg(faded("accent", 0.16))
                                    .text_size(10.)
                                    .text_color("accent")
                                    .child("running"),
                            )
                        })
                        .when_some(rewrite, |d, r| {
                            d.child(
                                div()
                                    .px(5.)
                                    .py(1.)
                                    .rounded(ui::BADGE_RADIUS)
                                    .bg(faded("warning", 0.16))
                                    .text_size(10.)
                                    .mono()
                                    .text_color("warning")
                                    .child(format!("↻ {}", display_cost(r, est))),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .child(
                            text(primary)
                                .text_size(13.)
                                .semibold()
                                .mono()
                                .text_color("text")
                                .nowrap(),
                        )
                        .child(
                            icon(if is_expanded { "chevron-down" } else { "chevron-right" })
                                .size(14.)
                                .text_color("text-faint"),
                        ),
                ),
        )
        .when_some(preview, |d, text_preview| {
            d.child(
                text(text_preview.to_owned()).text_size(12.).text_color("text-muted").truncate(),
            )
        })
        .when(!sub_parts.is_empty(), |d| {
            d.child(
                text(sub_parts.join(" · "))
                    .text_size(11.)
                    .mono()
                    .text_color("text-faint")
                    .line_height(1.35),
            )
        })
        .child(stacked_part_bar(&p, bar_frac));

    div()
        .rounded(ui::CARD_RADIUS)
        .border_1()
        .border_color(if is_expanded { "border-strong" } else { "border" })
        .when(is_expanded, |d| d.bg("surface-raised"))
        .flex_col()
        .child(header)
        .when(is_expanded, |d| d.child(phone_turn_detail(usage, turn, ctx.utc_offset)))
}

fn phone_turn_detail(usage: &Usage, turn: &Turn, utc_offset: i32) -> El {
    let mut detail =
        div().px(10.).pb(10.).pt(6.).border_t(1.).border_color("border").flex_col().gap(6.);

    let main_reqs: Vec<&model::Request> = turn.main_requests().map(|(_, r)| r).collect();
    if turn.main.tokens.is_empty() && main_reqs.is_empty() {
        if !turn.sub.tokens.is_empty() {
            detail = detail.child(
                text(format!("Subagents: {}", token_line(&turn.sub.tokens, usage.has_cache)))
                    .text_size(11.)
                    .mono()
                    .text_color("text-muted"),
            );
        } else {
            detail = detail.child(
                text("No per-request breakdown recorded.").text_size(12.).text_color("text-faint"),
            );
        }
        return detail;
    }

    if !turn.main.tokens.is_empty() {
        detail = detail.child(
            text(token_line(&turn.main.tokens, usage.has_cache))
                .text_size(11.)
                .mono()
                .text_color("text-muted"),
        );
    }

    let total_reqs = main_reqs.len();
    for (idx, r) in main_reqs.iter().take(MAX_INLINE_REQUESTS).enumerate() {
        let r_est = r.rate.is_some();
        let r_cost = r.cost().map_or_else(|| "—".into(), |c| display_cost(c, r_est));
        let mut meta = vec![clock(r.at_ms, utc_offset), r.model.clone()];
        if usage.has_cache
            && let Some(s) = r.saved()
        {
            meta.push(format!("saved {}", display_signed_cost(s, r_est)));
        }
        detail = detail.child(
            div()
                .w_full()
                .px(8.)
                .py(6.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .bg("surface")
                .flex_col()
                .gap(2.)
                .child(
                    div()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(8.)
                        .child(
                            text(format!("Req {} of {total_reqs}", idx + 1))
                                .text_size(12.)
                                .medium()
                                .text_color("text"),
                        )
                        .child(text(r_cost).text_size(12.).semibold().mono().text_color("text")),
                )
                .child(
                    text(meta.join(" · "))
                        .text_size(11.)
                        .mono()
                        .text_color("text-faint")
                        .line_height(1.3),
                )
                .when(!r.tokens.is_empty(), |d| {
                    d.child(
                        text(token_line(&r.tokens, usage.has_cache))
                            .text_size(11.)
                            .mono()
                            .text_color("text-muted"),
                    )
                }),
        );
    }

    if total_reqs > MAX_INLINE_REQUESTS {
        let hidden = total_reqs - MAX_INLINE_REQUESTS;
        detail = detail.child(
            text(format!("+{hidden} more request{}", plural(hidden as u64)))
                .text_size(11.)
                .text_color("text-faint"),
        );
    }

    detail
}

fn stacked_part_bar(parts: &[f64; 5], total_frac: f32) -> El {
    let sum: f64 = parts.iter().sum();
    let track = div()
        .w_full()
        .h(5.)
        .rounded_full()
        .bg(faded("text-faint", 0.14))
        .overflow_hidden()
        .flex_row();
    if sum <= 0. || total_frac <= 0. {
        return track;
    }
    let fill = div()
        .h_full()
        .w_frac(total_frac.clamp(0.02, 1.))
        .flex_row()
        .overflow_hidden()
        .rounded_full()
        .children(
            (0..5)
                .filter(|&i| parts[i] > 0.)
                .map(|i| div().h_full().grow((parts[i] / sum) as f32).bg(PART_COLORS[i])),
        );
    track.child(fill)
}

// ---- Responsive vector charts ----------------------------------------------

pub(crate) fn phone_bar_chart_height(width: f32) -> f32 {
    if width < COMPACT_CHART_WIDTH { 176. } else { 210. }
}

pub(crate) fn phone_timeline_height(width: f32) -> f32 {
    if width < COMPACT_CHART_WIDTH { 196. } else { 224. }
}

/// Phone-tuned stacked bar chart: tighter left margin on 344 dp cover screens,
/// collision-free x-axis labels, and tall tappable hotspots for instant callouts.
pub(crate) fn build_phone_time_chart(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    width: f32,
    height: f32,
    now: u64,
    utc_offset: i32,
) -> VectorScene {
    let slots = build_time_slots(data, ctx.range, now, utc_offset, ctx.providers);
    let compact = width < COMPACT_CHART_WIDTH;
    let pad_l: f32 = if compact { 44. } else { 54. };
    let pad_r: f32 = 10.;
    let pad_t: f32 = 12.;
    let pad_b: f32 = 24.;
    let plot_w = (width - pad_l - pad_r).max(40.);
    let plot_h = (height - pad_t - pad_b).max(40.);

    let raw_max = slots.iter().map(|s| s.total(ctx.show_tokens)).fold(0.0_f64, f64::max);
    let (y_max, y_ticks) = nice_y_axis(raw_max);

    let mut scene = VectorScene::new(width, height).contain();

    for &tick in &y_ticks {
        let frac = if y_max > 0. { (tick / y_max) as f32 } else { 0. };
        let y = pad_t + plot_h * (1. - frac);
        let line = VectorPath::new((pad_l, y)).line_to((pad_l + plot_w, y));
        let line = if tick == 0. {
            line.stroke("border-strong", 1.)
        } else {
            line.stroke("border", 1.).dashed(3., 3.)
        };
        scene = scene.shape(line);
        let label = format_axis_val(tick, ctx.show_tokens);
        scene = scene
            .shape(VectorText::new(pad_l - 6., y, label, 10.).color("text-faint").mono().end());
    }

    if slots.is_empty() {
        return scene;
    }

    let n = slots.len() as f32;
    let slot_w = plot_w / n;
    let bar_w = (slot_w * 0.68).clamp(3., 30.);
    let min_label_gap = if compact { 58. } else { 54. };
    let label_step = ((min_label_gap / slot_w).ceil().max(1.) as usize).max(1);
    let est_map: HashMap<&str, bool> =
        ctx.providers.iter().map(|p| (p.provider.as_str(), p.estimated)).collect();

    let mut last_label_x = f32::NEG_INFINITY;

    for (i, slot) in slots.iter().enumerate() {
        let cx = pad_l + (i as f32 + 0.5) * slot_w;
        let x = cx - bar_w / 2.;
        let mut cursor_y = pad_t + plot_h;
        let mut total_cost = 0.;
        let mut total_tokens = 0u64;
        let mut total_turns = 0u64;
        let mut any_est = false;

        for (prov, cost, tokens, turns) in &slot.parts {
            total_cost += *cost;
            total_tokens = total_tokens.saturating_add(*tokens);
            total_turns = total_turns.saturating_add(*turns);
            any_est |= est_map.get(prov.as_str()).copied().unwrap_or(false);
            let v = if ctx.show_tokens { *tokens as f64 } else { *cost };
            if v <= 0. || y_max <= 0. {
                continue;
            }
            let seg_h = ((v / y_max) as f32 * plot_h).max(2.);
            let top_y = (cursor_y - seg_h).max(pad_t);
            let actual_h = (cursor_y - top_y).max(0.5);
            let color = ctx.colors.get(prov).copied().unwrap_or(OTHER_COLOR);
            scene = scene.shape(VectorRect::new(x, top_y, bar_w, actual_h).radius(2.).fill(color));
            cursor_y = top_y;
        }

        let want_label = i.is_multiple_of(label_step) || (i == slots.len() - 1 && slots.len() <= 2);
        if want_label && cx - last_label_x >= 38. && cx + 16. <= width {
            let x_label = if compact && ctx.range == Range::Today {
                compact_hour_label(&slot.label)
            } else {
                slot.label.clone()
            };
            scene = scene.shape(
                VectorText::new(cx, pad_t + plot_h + 13., x_label, 10.)
                    .color("text-faint")
                    .mono()
                    .center(),
            );
            last_label_x = cx;
        }

        if total_turns > 0 {
            let mut tip_lines = vec![
                slot.tip_title.clone(),
                format!(
                    "{} · {} · {} turn{}",
                    format_usd(total_cost, any_est),
                    format_tokens_big(total_tokens),
                    total_turns,
                    plural(total_turns),
                ),
            ];
            for (prov, cost, tokens, _) in &slot.parts {
                if *cost > 0. || *tokens > 0 {
                    let est = est_map.get(prov.as_str()).copied().unwrap_or(false);
                    tip_lines.push(format!(
                        "{}: {} · {}",
                        provider_label(prov, ctx.provider_names),
                        format_usd(*cost, est),
                        format_tokens_big(*tokens),
                    ));
                }
            }
            let hit_top = cursor_y.min(pad_t + plot_h - 24.);
            let hit_h = (pad_t + plot_h - hit_top).max(24.);
            scene = scene.shape(
                VectorHotspot::new(x - 1., hit_top, bar_w + 2., hit_h, "")
                    .radius(3.)
                    .tooltip(tip_lines.join("\n")),
            );
        }
    }

    scene
}

fn compact_hour_label(label: &str) -> String {
    match label.strip_suffix(":00").and_then(|h| h.parse::<u32>().ok()) {
        Some(h) => format!("{h}h"),
        None => label.to_owned(),
    }
}

/// Unified vector scene for a thread's timeline on phone/tablet: idle gaps,
/// stacked turn bars with tap hotspots, cache warm/cold strip, context &
/// cumulative-cost sparklines, and non-overlapping clock labels.
pub(crate) fn build_phone_timeline_scene(
    usage: &Usage,
    axis: &Axis,
    width: f32,
    height: f32,
    show_tokens: bool,
    utc_offset: i32,
) -> VectorScene {
    let mut scene = VectorScene::new(width, height).contain();
    let compact = width < COMPACT_CHART_WIDTH;
    let pad_x: f32 = 8.;
    let pad_t: f32 = 8.;
    let plot_w = (f64::from(width) - f64::from(pad_x) * 2.).max(60.);
    let scale = axis.fit(plot_w);
    let sx = |ms: u64| (axis.x(ms, scale) + f64::from(pad_x)) as f32;

    let bars_h: f32 = if compact { 96. } else { 112. };
    let band_h: f32 = if usage.has_cache { 6. } else { 0. };
    let band_y = pad_t + bars_h + 4.;
    let lines_y = band_y + if usage.has_cache { band_h + 8. } else { 4. };
    let axis_h: f32 = 18.;
    let lines_h = (height - lines_y - axis_h - 4.).max(32.);
    let axis_y = lines_y + lines_h + 12.;

    // 1. Idle gaps behind bars & lines.
    for gap in &usage.gaps {
        let gx = sx(gap.from_ms);
        let gw = (scale.gap as f32).max(4.);
        let fill = if gap.expired { faded("warning", 0.14) } else { faded("text-faint", 0.10) };
        scene = scene.shape(
            VectorRect::new(gx, pad_t, gw, (lines_y + lines_h - pad_t).max(1.))
                .radius(2.)
                .fill(fill),
        );
        if gw >= 12. {
            scene = scene.shape(
                VectorText::new(gx + gw / 2., pad_t + bars_h / 2., "≈", 10.)
                    .color("text-faint")
                    .center(),
            );
        }
    }

    // 2. Baseline under bars.
    scene = scene.shape(
        VectorPath::new((pad_x, pad_t + bars_h))
            .line_to((width - pad_x, pad_t + bars_h))
            .stroke("border-strong", 1.),
    );

    // 3. Stacked vertical turn bars (thinned cleanly on long threads).
    let turn_bars: Vec<(usize, [f64; 5], Span)> = usage
        .turns
        .iter()
        .enumerate()
        .map(|(ti, turn)| {
            let p = parts(usage, BarId { turn: ti, request: None }, show_tokens);
            let total: f64 = p.iter().sum();
            let x0 = f64::from(sx(turn.start_ms));
            let x1 = f64::from(sx(turn.end_ms));
            let w = (x1 - x0 - 1.).clamp(3., 24.);
            let left = (x1 - w).max(f64::from(pad_x));
            (ti, p, Span { left, w, h: total, selected: false })
        })
        .collect();
    let max_val =
        turn_bars.iter().map(|(_, _, s)| s.h).fold(0.0_f64, f64::max).max(f64::MIN_POSITIVE);
    let spans: Vec<Span> = turn_bars.iter().map(|(_, _, s)| *s).collect();

    for idx in thin_runs(&spans) {
        let (ti, p, span) = &turn_bars[idx];
        let x = span.left as f32;
        let w = span.w as f32;
        let mut cursor_y = pad_t + bars_h;
        for part_ix in [0, 1, 2, 3, 4] {
            if p[part_ix] <= 0. {
                continue;
            }
            let seg_h = ((p[part_ix] / max_val) as f32 * bars_h).max(1.5);
            let top_y = (cursor_y - seg_h).max(pad_t);
            let actual_h = (cursor_y - top_y).max(0.5);
            scene = scene.shape(
                VectorRect::new(x, top_y, w, actual_h).radius(1.5).fill(PART_COLORS[part_ix]),
            );
            cursor_y = top_y;
        }
        let tip = bar_tip(usage, BarId { turn: *ti, request: None });
        if !tip.is_empty() {
            let hit_top = cursor_y.min(pad_t + bars_h - 24.);
            let hit_h = (pad_t + bars_h - hit_top).max(24.);
            scene = scene.shape(
                VectorHotspot::new(x - 1., hit_top, w + 2., hit_h, "").radius(3.).tooltip(tip),
            );
        }
    }

    // 4. Cache warm/cold strip.
    if usage.has_cache {
        for spell in &usage.spells {
            let x0 = sx(spell.from_ms).max(pad_x);
            let x1 = sx(spell.to_ms).min(width - pad_x);
            if x1 <= x0 {
                continue;
            }
            let color = if spell.warm { faded("success", 0.55) } else { faded("text-faint", 0.25) };
            scene = scene.shape(
                VectorRect::new(x0, band_y, (x1 - x0).max(1.), band_h).radius(2.).fill(color),
            );
        }
    }

    // 5. Context & cumulative-cost sparklines.
    scene = scene.shape(
        VectorPath::new((pad_x, lines_y + lines_h))
            .line_to((width - pad_x, lines_y + lines_h))
            .stroke("border", 1.),
    );
    let line_y = |v: f64, max: f64| {
        lines_y + lines_h - 3. - (v / max.max(f64::MIN_POSITIVE)) as f32 * (lines_h - 6.)
    };
    let main_reqs: Vec<&model::Request> =
        usage.turns.iter().flat_map(|t| t.requests.iter()).filter(|r| r.is_main()).collect();
    let ctx_max = main_reqs.iter().map(|r| r.tokens.context()).max().unwrap_or(0) as f64;
    if ctx_max > 0. {
        let pts = thin(
            main_reqs
                .iter()
                .map(|r| (sx(r.at_ms), line_y(r.tokens.context() as f64, ctx_max)))
                .collect(),
        );
        if pts.len() > 1 {
            scene = scene.shape(VectorPath::polyline(pts).stroke("info", 1.5));
        }
    }
    let mut sum = 0.;
    let cum_raw: Vec<(u64, f64)> = usage
        .turns
        .iter()
        .filter_map(|t| {
            sum += t.cost()?;
            Some((t.end_ms, sum))
        })
        .collect();
    if sum > 0. {
        let pts = thin(cum_raw.into_iter().map(|(ms, v)| (sx(ms), line_y(v, sum))).collect());
        if pts.len() > 1 {
            scene = scene.shape(VectorPath::polyline(pts).stroke("accent", 1.5));
        }
    }

    // 6. Start, mid (when wide & distinct from both ends), and end clock labels.
    if let (Some(first), Some(last)) = (usage.turns.first(), usage.turns.last()) {
        let start_lbl = clock(first.start_ms, utc_offset);
        let end_lbl = clock(last.end_ms, utc_offset);
        scene = scene.shape(
            VectorText::new(pad_x, axis_y, start_lbl.clone(), 10.).color("text-faint").mono(),
        );
        if end_lbl != start_lbl {
            scene = scene.shape(
                VectorText::new(width - pad_x, axis_y, end_lbl.clone(), 10.)
                    .color("text-faint")
                    .mono()
                    .end(),
            );
        }
        if !compact && usage.turns.len() >= 4 {
            let mid_ms = axis.ms_at(plot_w / 2., scale);
            let mid_lbl = clock(mid_ms, utc_offset);
            if mid_lbl != start_lbl && mid_lbl != end_lbl {
                scene = scene.shape(
                    VectorText::new(width / 2., axis_y, mid_lbl, 10.)
                        .color("text-faint")
                        .mono()
                        .center(),
                );
            }
        }
    }

    scene
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_overview(
        buckets: Vec<UsageBucketRow>,
        models: Vec<UsageModelRow>,
    ) -> UsageOverviewData {
        UsageOverviewData {
            revision: 1,
            totals: UsageTotals {
                turns: 4,
                threads: 2,
                tokens_measured_turns: 4,
                usd_measured_turns: 4,
                estimated_usd_turns: 0,
                input_tokens: 10_000,
                output_tokens: 4_000,
                cache_read_tokens: 100_000,
                cache_written_5m_tokens: 12_000,
                cache_written_1h_tokens: 0,
                total_tokens: 126_000,
                cost_usd: 12.5,
                main_cost_usd: 10.0,
                sub_cost_usd: 2.5,
                saved_usd: 8.2,
                request_count: 10,
                tool_call_count: 6,
            },
            buckets,
            models,
            projects: Vec::new(),
            threads_by_cost: Vec::new(),
            threads_by_tokens: Vec::new(),
        }
    }

    #[test]
    fn compact_hour_label_shortens_full_hours() {
        assert_eq!(compact_hour_label("00:00"), "0h");
        assert_eq!(compact_hour_label("09:00"), "9h");
        assert_eq!(compact_hour_label("15:00"), "15h");
        assert_eq!(compact_hour_label("Nov 27"), "Nov 27");
    }

    #[test]
    fn phone_chart_heights_scale_by_width() {
        assert_eq!(phone_bar_chart_height(296.), 176.);
        assert_eq!(phone_bar_chart_height(640.), 210.);
        assert_eq!(phone_timeline_height(296.), 196.);
        assert_eq!(phone_timeline_height(640.), 224.);
    }

    #[test]
    fn truncate_preview_respects_utf8_boundaries() {
        assert_eq!(truncate_preview("short", 10), "short");
        assert_eq!(truncate_preview("hello world", 5), "hello…");
        let emoji = "🚀".repeat(20);
        let out = truncate_preview(&emoji, 5);
        assert_eq!(out, format!("{}…", "🚀".repeat(5)));
    }

    #[test]
    fn format_turn_metrics_avoids_fake_zero_cost_or_zero_tokens() {
        // Local / unpriced model: has tokens, no USD cost.
        assert_eq!(format_turn_metrics(None, 50_000, false, false), ("—".into(), "50k".into()));
        assert_eq!(format_turn_metrics(None, 50_000, false, true), ("50k".into(), String::new()));
        // Legacy pre-Nov-24 turn: has USD cost, no recorded tokens.
        assert_eq!(
            format_turn_metrics(Some(1.25), 0, false, false),
            ("$1.25".into(), String::new())
        );
        assert_eq!(format_turn_metrics(Some(1.25), 0, false, true), ("—".into(), "$1.25".into()));
        // Normal priced turn.
        assert_eq!(
            format_turn_metrics(Some(2.5), 120_000, true, false),
            ("~$2.50".into(), "120k".into())
        );
    }

    #[test]
    fn touch_remote_map_evicts_least_recently_used_past_cap() {
        let mut panes = HashMap::new();
        let mut tick = 0u64;
        for id in 1..=MAX_REMOTE_PANES as u64 {
            let (_, evicted) = touch_remote_map(&mut panes, &mut tick, id, false, MAX_REMOTE_PANES);
            assert!(evicted.is_none());
        }
        // Touch id 1 so id 2 becomes the oldest.
        let (_, evicted) = touch_remote_map(&mut panes, &mut tick, 1, false, MAX_REMOTE_PANES);
        assert!(evicted.is_none());
        assert_eq!(panes.len(), MAX_REMOTE_PANES);

        // Inserting one more evicts id 2, leaving id 1 intact.
        let (_, evicted) = touch_remote_map(
            &mut panes,
            &mut tick,
            MAX_REMOTE_PANES as u64 + 1,
            false,
            MAX_REMOTE_PANES,
        );
        assert!(evicted.is_some());
        assert_eq!(panes.len(), MAX_REMOTE_PANES);
        assert!(panes.contains_key(&1));
        assert!(!panes.contains_key(&2));
        assert!(panes.contains_key(&(MAX_REMOTE_PANES as u64 + 1)));
    }

    #[test]
    fn phone_time_chart_handles_empty_tokens_and_narrow_label_spacing() {
        let midnight = 1_795_759_200u64;
        let now = midnight + 23 * 3600;
        let offset = -6 * 3600;

        // Empty All-time chart still draws valid axes and zero hotspots.
        let empty = sample_overview(Vec::new(), Vec::new());
        let names = crate::overview::ProviderNames::default();
        let colors = HashMap::new();
        let empty_ctx = OverviewCtx {
            range: Range::All,
            show_tokens: true,
            providers: &[],
            colors: &colors,
            provider_names: &names,
            project_filter: None,
            provider_filter: None,
        };
        let scene = build_phone_time_chart(&empty, &empty_ctx, 296., 176., now, offset);
        assert!(!scene.shapes.iter().any(|s| matches!(s, VectorShape::Hotspot(_))));

        // Full 24h day on narrow 296 dp cover screen keeps x-axis labels >= 38 dp apart.
        let data = sample_overview(
            vec![
                UsageBucketRow {
                    bucket_start: midnight + 9 * 3600,
                    provider: "hal.claude".into(),
                    turns: 2,
                    total_tokens: 60_000,
                    cost_usd: 5.5,
                    saved_usd: 3.1,
                },
                UsageBucketRow {
                    bucket_start: midnight + 13 * 3600,
                    provider: "hal.codex".into(),
                    turns: 2,
                    total_tokens: 66_000,
                    cost_usd: 7.0,
                    saved_usd: 5.1,
                },
            ],
            vec![
                UsageModelRow {
                    provider: "hal.claude".into(),
                    model: "claude-opus-4-6".into(),
                    turns: 2,
                    input_tokens: 5_000,
                    output_tokens: 2_000,
                    cache_read_tokens: 50_000,
                    cache_written_tokens: 3_000,
                    total_tokens: 60_000,
                    cost_usd: 5.5,
                    saved_usd: 3.1,
                    estimated_usd: false,
                },
                UsageModelRow {
                    provider: "hal.codex".into(),
                    model: "gpt-5".into(),
                    turns: 2,
                    input_tokens: 5_000,
                    output_tokens: 2_000,
                    cache_read_tokens: 50_000,
                    cache_written_tokens: 9_000,
                    total_tokens: 66_000,
                    cost_usd: 7.0,
                    saved_usd: 5.1,
                    estimated_usd: false,
                },
            ],
        );
        for show_tokens in [false, true] {
            let providers = provider_totals(&data, show_tokens);
            let colors = provider_colors(&providers);
            let ctx = OverviewCtx {
                range: Range::Today,
                show_tokens,
                providers: &providers,
                colors: &colors,
                provider_names: &names,
                project_filter: None,
                provider_filter: None,
            };
            for w in [296.0_f32, 640.0_f32] {
                let h = phone_bar_chart_height(w);
                let scene = build_phone_time_chart(&data, &ctx, w, h, now, offset);
                assert_eq!(scene.width, w);
                assert_eq!(scene.height, h);
                assert!(scene.shapes.iter().any(|s| matches!(s, VectorShape::Hotspot(_))));
                let x_labels: Vec<f32> = scene
                    .shapes
                    .iter()
                    .filter_map(|s| match s {
                        VectorShape::Text(t) if t.y > h - 20. => Some(t.x),
                        _ => None,
                    })
                    .collect();
                for pair in x_labels.windows(2) {
                    assert!(
                        pair[1] - pair[0] >= 38.,
                        "x-axis labels collided on width {w}: {x_labels:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn phone_timeline_scene_deduplicates_clock_labels_and_handles_no_cache() {
        let t0 = 1_795_759_200_000u64 + 10 * 3_600_000;
        let (recorded, users) = crate::fixture::build(t0);
        let turn_log = ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = crate::input_from("t-1", "hal.claude", false, &recorded, &turn_log, &[], users);
        let mut usage = model::build(&input);
        let axis = Axis::new(&usage, crate::GAP_PX);
        for show_tokens in [false, true] {
            let scene =
                build_phone_timeline_scene(&usage, &axis, 640., 224., show_tokens, -6 * 3600);
            assert!(scene.shapes.iter().any(|s| matches!(s, VectorShape::Rect(_))));
            assert!(scene.shapes.iter().any(|s| matches!(s, VectorShape::Hotspot(_))));
            assert!(scene.shapes.iter().any(|s| matches!(s, VectorShape::Path(_))));
        }

        // Without cache and when all turns finish inside the same minute, clock labels stay unique.
        usage.has_cache = false;
        usage.spells.clear();
        for (i, turn) in usage.turns.iter_mut().enumerate() {
            turn.start_ms = t0 + (i as u64) * 5_000;
            turn.end_ms = turn.start_ms + 3_000;
        }
        let axis_short = Axis::new(&usage, crate::GAP_PX);
        let scene = build_phone_timeline_scene(&usage, &axis_short, 640., 224., false, -6 * 3600);
        let labels: Vec<&str> = scene
            .shapes
            .iter()
            .filter_map(|s| match s {
                VectorShape::Text(t) if t.y > 200. => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        let unique: HashSet<&str> = labels.iter().copied().collect();
        assert_eq!(labels.len(), unique.len(), "duplicate axis labels: {labels:?}");
    }
}
