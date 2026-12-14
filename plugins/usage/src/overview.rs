//! Cross-thread usage overview (`hal.usage:overview`): KPIs, hourly/daily spend
//! stacked by provider, provider donut & model breakdown, project split, and a
//! clickable Top Threads list that drills straight into each thread's
//! turn-by-turn timeline.

use std::{
    collections::{BTreeMap, HashMap},
    f32::consts::{FRAC_PI_2, TAU},
};

use hal_sdk::{
    util::{format_cost, format_tokens},
    *,
};

use crate::{
    UsagePlugin,
    pane::{Labels, ModeTab, Source, menu_entries, mode_tabs, thread_menu},
};

/// Theme series palette (same CVD-safer order as `hal.diagrams`).
const SERIES: [&str; 8] = [
    "series-1", "series-4", "series-7", "series-3", "series-5", "series-8", "series-2", "series-6",
];
pub(crate) const OTHER_COLOR: &str = "text-faint";

const BAR_CHART_H: f32 = 196.;
const DONUT_SIZE: f32 = 144.;
const MAX_DAILY_BARS: usize = 45;

/// Time range shown in the overview.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Range {
    #[default]
    Today,
    Days7,
    Days30,
    All,
}

impl Range {
    pub const ALL: [(Range, &'static str, &'static str, &'static str); 4] = [
        (Range::Today, "today", "Today", "1"),
        (Range::Days7, "7d", "7d", "2"),
        (Range::Days30, "30d", "30d", "3"),
        (Range::All, "all", "All", "4"),
    ];

    pub fn parse(s: &str) -> Option<Range> {
        Self::ALL.iter().find(|(_, id, ..)| *id == s).map(|(r, ..)| *r)
    }

    pub(crate) fn bucket(self) -> UsageBucket {
        match self {
            Range::Today => UsageBucket::Hour,
            Range::Days7 | Range::Days30 | Range::All => UsageBucket::Day,
        }
    }

    /// `(from_at, to_at)` in Unix seconds aligned to local midnight (`utc_offset`).
    pub fn bounds(self, now: u64, utc_offset: i32) -> (Option<u64>, Option<u64>) {
        let today = local_day_start(now, utc_offset);
        match self {
            Range::Today => (Some(today), Some(today.saturating_add(86_400))),
            Range::Days7 => {
                (Some(today.saturating_sub(6 * 86_400)), Some(today.saturating_add(86_400)))
            }
            Range::Days30 => {
                (Some(today.saturating_sub(29 * 86_400)), Some(today.saturating_add(86_400)))
            }
            Range::All => (None, None),
        }
    }
}

/// Per-pane state for the cross-thread overview.
#[derive(Default)]
pub struct OverviewState {
    pub range: Range,
    pub project_filter: Option<String>,
    pub provider_filter: Option<String>,
    /// Selected row index in Top Threads (for keyboard navigation).
    pub selected_thread: Option<usize>,
    /// Cached vector scene names uploaded to the host, so we clear them on exit.
    pub bars_scene: Option<String>,
    pub donut_scene: Option<String>,
    /// Last key used to build the bar chart scene.
    pub(crate) bars_key: Option<SceneKey>,
    /// Last key used to build the donut chart scene.
    pub(crate) donut_key: Option<SceneKey>,
}

pub(crate) type SceneKey = (u64, Range, bool, u32, Option<String>, Option<String>, i32, u64);

impl OverviewState {
    pub fn clear_scenes(&mut self) {
        if let Some(s) = self.bars_scene.take() {
            host::clear_vector_scene(&s);
        }
        if let Some(s) = self.donut_scene.take() {
            host::clear_vector_scene(&s);
        }
        self.bars_key = None;
        self.donut_key = None;
    }

    pub fn has_filter(&self) -> bool {
        self.project_filter.is_some() || self.provider_filter.is_some()
    }
}

/// Read-only display context threaded through overview rendering helpers.
pub(crate) struct OverviewCtx<'a> {
    pub(crate) range: Range,
    pub(crate) show_tokens: bool,
    pub(crate) providers: &'a [ProviderTotal],
    pub(crate) colors: &'a HashMap<String, &'static str>,
    pub(crate) provider_names: &'a ProviderNames,
    pub(crate) project_filter: Option<&'a str>,
    pub(crate) provider_filter: Option<&'a str>,
}

pub fn bars_scene_name(pane_key: &str) -> String {
    format!("overview-bars-{pane_key}")
}

pub fn donut_scene_name(pane_key: &str) -> String {
    format!("overview-donut-{pane_key}")
}

impl UsagePlugin {
    /// Render the cross-thread overview inside `view`.
    pub(crate) fn overview_pane(
        &mut self,
        view: &ViewInfo,
        pane_key: &str,
        menu: Option<usize>,
        show_tokens: bool,
        labels: &Labels,
    ) -> El {
        let now = host::now();
        let offset = host::utc_offset();
        let (range, project_filter, provider_filter, selected_thread) = {
            let Some(pane) = self.panes.get(view.id) else {
                return div();
            };
            (
                pane.overview.range,
                pane.overview.project_filter.clone(),
                pane.overview.provider_filter.clone(),
                pane.overview.selected_thread,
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
        let header_ctx = OverviewCtx {
            range,
            show_tokens,
            providers: &[],
            colors: &HashMap::new(),
            provider_names: &provider_names,
            project_filter: project_filter.as_deref(),
            provider_filter: provider_filter.as_deref(),
        };
        let header =
            overview_header(&header_ctx, menu, state.loading && state.data.is_some(), labels);

        let pane_w = if view.width > 0. { f64::from(view.width) } else { 860. };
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
                let (bars_name, donut_name, chart_w) =
                    self.sync_overview_scenes(view.id, pane_key, data, pane_w, (now, offset), &ctx);
                render_overview_body(
                    data,
                    &ctx,
                    pane_w,
                    chart_w,
                    &bars_name,
                    &donut_name,
                    selected_thread,
                )
            }
            (None, Some(err)) => {
                if let Some(pane) = self.panes.get_mut(view.id) {
                    pane.overview.clear_scenes();
                }
                div()
                    .p(20.)
                    .flex_col()
                    .gap(6.)
                    .child(text("Couldn't load usage overview.").text_sm().text_color("danger"))
                    .child(text(err.clone()).text_xs().text_color("text-muted"))
            }
            (None, None) => {
                if let Some(pane) = self.panes.get_mut(view.id) {
                    pane.overview.clear_scenes();
                }
                div()
                    .p(24.)
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(spinner())
                    .child(text("Loading usage…").text_sm().text_color("text-muted"))
            }
        };

        let enter = hal_sdk::util::pretty_keys("enter");
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(
                div()
                    .id(format!("overview-scroll-{pane_key}"))
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .child(body),
            )
            .child(keys::hint_bar(host::focused_view() == Some(view.id), || {
                [
                    ("1–4", "range"),
                    ("j/k", "threads"),
                    (enter.as_str(), "timeline"),
                    ("g", "conversation"),
                    (labels.units.as_str(), "$/tokens"),
                    (labels.menu.as_str(), "threads"),
                ]
            }))
    }

    fn sync_overview_scenes(
        &mut self,
        view_id: u64,
        pane_key: &str,
        data: &UsageOverviewData,
        pane_w: f64,
        (now, offset): (u64, i32),
        ctx: &OverviewCtx<'_>,
    ) -> (String, String, f32) {
        let bars_name = bars_scene_name(pane_key);
        let donut_name = donut_scene_name(pane_key);
        let chart_w_px = (pane_w - 48.).max(260.).round();
        let chart_w = chart_w_px as f32;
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
        if let Some(pane) = self.panes.get_mut(view_id) {
            if pane.overview.bars_key.as_ref() != Some(&scene_key)
                || pane.overview.bars_scene.as_deref() != Some(bars_name.as_str())
            {
                if let Some(old) = pane.overview.bars_scene.take()
                    && old != bars_name
                {
                    host::clear_vector_scene(&old);
                }
                let scene = build_time_chart(data, ctx, chart_w, now, offset);
                host::set_vector_scene(&bars_name, &scene);
                pane.overview.bars_scene = Some(bars_name.clone());
                pane.overview.bars_key = Some(scene_key.clone());
            }
            if pane.overview.donut_key.as_ref() != Some(&scene_key)
                || pane.overview.donut_scene.as_deref() != Some(donut_name.as_str())
            {
                if let Some(old) = pane.overview.donut_scene.take()
                    && old != donut_name
                {
                    host::clear_vector_scene(&old);
                }
                let scene = build_donut_chart(data, ctx);
                host::set_vector_scene(&donut_name, &scene);
                pane.overview.donut_scene = Some(donut_name.clone());
                pane.overview.donut_key = Some(scene_key);
            }
        }
        (bars_name, donut_name, chart_w)
    }

    /// Handle actions specific to the overview view. Returns `true` if handled.
    pub(crate) fn overview_action(&mut self, view: u64, name: &str, arg: &str) -> bool {
        match name {
            "range" => {
                if let Some(r) = Range::parse(arg)
                    && let Some(pane) = self.panes.get_mut(view)
                {
                    pane.overview.range = r;
                    pane.overview.selected_thread = None;
                }
                host::focus_view_itself(view);
                true
            }
            "filter-project" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    let next = if pane.overview.project_filter.as_deref() == Some(arg) {
                        None
                    } else {
                        Some(arg.to_owned())
                    };
                    pane.overview.project_filter = next;
                    pane.overview.selected_thread = None;
                    self.claimed_keys = None;
                }
                host::focus_view_itself(view);
                true
            }
            "filter-provider" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    let next = if pane.overview.provider_filter.as_deref() == Some(arg) {
                        None
                    } else {
                        Some(arg.to_owned())
                    };
                    pane.overview.provider_filter = next;
                    pane.overview.selected_thread = None;
                    self.claimed_keys = None;
                }
                host::focus_view_itself(view);
                true
            }
            "clear-filters" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.overview.project_filter = None;
                    pane.overview.provider_filter = None;
                    pane.overview.selected_thread = None;
                    self.claimed_keys = None;
                }
                host::focus_view_itself(view);
                true
            }
            "open-convo" => {
                if !arg.is_empty() {
                    host::open(&Ref::thread(arg).as_string(), Placement::Auto);
                }
                true
            }
            "unarchive-open" => {
                if !arg.is_empty() {
                    host::unarchive_thread(arg);
                    self.switch(view, &Source::Thread(arg.to_owned()));
                }
                true
            }
            _ => false,
        }
    }

    /// Handle keyboard shortcuts while `view` is showing the overview.
    pub(crate) fn overview_key(&mut self, view: u64, name: &str) {
        match name {
            "units" => self.toggle_tokens(Some(view)),
            "follow" => self.switch(view, &Source::Follow),
            "range-today" => self.set_range(view, Range::Today),
            "range-7d" => self.set_range(view, Range::Days7),
            "range-30d" => self.set_range(view, Range::Days30),
            "range-all" => self.set_range(view, Range::All),
            "close-menu" => {
                if let Some(pane) = self.panes.get_mut(view)
                    && pane.overview.has_filter()
                {
                    pane.overview.project_filter = None;
                    pane.overview.provider_filter = None;
                    pane.overview.selected_thread = None;
                    self.claimed_keys = None;
                    host::request_render();
                }
            }
            "list-down" | "list-up" | "expand" | "goto" => {
                let Some(threads) = self.overview_threads_for(view) else { return };
                if threads.is_empty() {
                    return;
                }
                let count = threads.len();
                let current = self.panes.get(view).and_then(|p| p.overview.selected_thread);
                match name {
                    "list-down" => {
                        let next = current.map_or(0, |i| (i + 1).min(count - 1));
                        if let Some(pane) = self.panes.get_mut(view) {
                            pane.overview.selected_thread = Some(next);
                        }
                        host::request_render();
                    }
                    "list-up" => {
                        let prev = current.map_or(0, |i| i.saturating_sub(1));
                        if let Some(pane) = self.panes.get_mut(view) {
                            pane.overview.selected_thread = Some(prev);
                        }
                        host::request_render();
                    }
                    "expand" => {
                        let ix = current.unwrap_or(0).min(count - 1);
                        let id = threads[ix].thread_id.clone();
                        self.switch(view, &Source::Thread(id));
                    }
                    "goto" => {
                        let ix = current.unwrap_or(0).min(count - 1);
                        let row = &threads[ix];
                        if !row.archived {
                            host::open(
                                &Ref::thread(row.thread_id.as_str()).as_string(),
                                Placement::Auto,
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn set_range(&mut self, view: u64, range: Range) {
        if let Some(pane) = self.panes.get_mut(view) {
            pane.overview.range = range;
            pane.overview.selected_thread = None;
        }
        host::request_render();
    }

    fn overview_threads_for(&self, view: u64) -> Option<Vec<UsageThreadRow>> {
        let pane = self.panes.get(view)?;
        let now = host::now();
        let offset = host::utc_offset();
        let (from_at, to_at) = pane.overview.range.bounds(now, offset);
        let query = UsageQuery {
            from_at,
            to_at,
            bucket: pane.overview.range.bucket(),
            utc_offset: offset,
            project: pane.overview.project_filter.clone(),
            provider: pane.overview.provider_filter.clone(),
        };
        let state = host::usage_overview(&query);
        let data = state.data?;
        Some(if pane.tokens { data.threads_by_tokens } else { data.threads_by_cost })
    }
}

fn overview_header(
    ctx: &OverviewCtx<'_>,
    menu: Option<usize>,
    refreshing: bool,
    labels: &Labels,
) -> El {
    let mut picker = div()
        .flex_row()
        .items_center()
        .gap(5.)
        .px(7.)
        .py(3.)
        .rounded(6.)
        .text_xs()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .cursor_pointer()
        .on_click(action("menu", ""))
        .tooltip(format!("Switch to a thread ({})", labels.menu))
        .child("Threads")
        .child(icon("chevron-down").size(11.).text_color("text-faint"));
    if let Some(at) = menu {
        picker = picker.child(thread_menu(&menu_entries(&Source::Overview, None, labels), at));
    }

    let range_strip = div()
        .flex_none()
        .flex_row()
        .text_xs()
        .text_color("text-faint")
        .p(2.)
        .rounded(6.)
        .border_1()
        .border_color("border")
        .children(Range::ALL.iter().map(|&(r, id, label, key)| {
            let active = r == ctx.range;
            div()
                .px(8.)
                .py(2.)
                .rounded(5.)
                .cursor_pointer()
                .when(active, |d| d.bg("surface-hover").text_color("text").medium())
                .when(!active, |d| d.hover(|s| s.text_color("text")))
                .tooltip(format!("{label} ({key})"))
                .on_click(action("range", id))
                .child(label)
        }));

    let mut filters = div().flex_row().items_center().gap(6.).min_w_0();
    if let Some(proj) = ctx.project_filter {
        filters = filters.child(filter_chip(
            &project_label(proj),
            action("filter-project", proj),
            "Clear project filter",
        ));
    }
    if let Some(prov) = ctx.provider_filter {
        filters = filters.child(filter_chip(
            &provider_label(prov, ctx.provider_names),
            action("filter-provider", prov),
            "Clear provider filter",
        ));
    }

    let units = |label: &str, on: bool| {
        div()
            .px(8.)
            .py(2.)
            .rounded(5.)
            .when(on, |d| d.bg("surface-hover").text_color("text"))
            .child(label.to_owned())
    };

    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .child(mode_tabs(ModeTab::Overview))
        .child(picker)
        .child(range_strip)
        .child(div().flex_1().min_w_0().flex_row().items_center().gap(6.).child(filters))
        .when(refreshing, |d| d.child(spinner()))
        .child(
            div()
                .flex_none()
                .flex_row()
                .text_xs()
                .text_color("text-faint")
                .p(2.)
                .rounded(6.)
                .border_1()
                .border_color("border")
                .cursor_pointer()
                .tooltip(format!("Show dollars or tokens ({})", labels.units))
                .on_click(action("units", ""))
                .child(units("$", !ctx.show_tokens))
                .child(units("Tokens", ctx.show_tokens)),
        )
}

fn filter_chip(label: &str, act: String, tip: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(7.)
        .py(2.)
        .rounded(999.)
        .bg(faded("accent", 0.14))
        .text_xs()
        .text_color("accent")
        .cursor_pointer()
        .hover(|s| s.bg(faded("accent", 0.22)))
        .tooltip(tip.to_owned())
        .on_click(act)
        .child(text(label.to_owned()).truncate())
        .child(text("×").text_color("accent"))
}

fn render_overview_body(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    pane_w: f64,
    chart_w: f32,
    bars_scene: &str,
    donut_scene: &str,
    selected_thread: Option<usize>,
) -> El {
    let totals = &data.totals;
    if totals.turns == 0 {
        return empty_overview(ctx);
    }

    let wide = pane_w >= 720.;
    let threads = if ctx.show_tokens { &data.threads_by_tokens } else { &data.threads_by_cost };

    let mut col = div().flex_col().gap(12.).p(12.).text_xs();
    col = col.child(kpi_strip(totals, ctx.show_tokens));
    if let Some(note) = coverage_note(totals) {
        col = col.child(div().px(2.).text_color("text-faint").child(note));
    }

    col = col.child(time_chart_card(ctx, chart_w, bars_scene));

    let models_card = provider_and_model_card(data, ctx, donut_scene);
    let projects_card = projects_card(&data.projects, ctx);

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

    col.child(top_threads_card(threads, ctx, selected_thread))
}

fn empty_overview(ctx: &OverviewCtx<'_>) -> El {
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
        .p(24.)
        .flex_col()
        .gap(8.)
        .child(text(title).text_sm().text_color("text-muted"))
        .when(has_filter, |d| {
            d.child(
                div().flex_row().child(
                    div()
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .border_1()
                        .border_color("border")
                        .text_xs()
                        .text_color("text")
                        .cursor_pointer()
                        .hover(|s| s.bg("surface-hover"))
                        .on_click(action("clear-filters", ""))
                        .child("Clear filters"),
                ),
            )
        })
        .when(!has_filter && ctx.range == Range::Today, |d| {
            d.child(
                text("Try 7d, 30d or All above, or send a message in any thread.")
                    .text_xs()
                    .text_color("text-faint"),
            )
        })
}

fn card() -> El {
    div().flex_col().gap(10.).p(12.).rounded(8.).bg("surface").border_1().border_color("border")
}

fn kpi_strip(t: &UsageTotals, show_tokens: bool) -> El {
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
        format!("{} turns measured", format_count(t.usd_measured_turns))
    };
    let (saved, saved_color) = total_saved(t);
    let saved_sub = match hit_rate {
        Some(r) => format!("{:.0}% cache hit rate", r * 100.),
        None => "no prompt cache".into(),
    };
    let mut tok_parts = vec![
        format!("in {}", format_tokens_big(t.input_tokens)),
        format!("out {}", format_tokens_big(t.output_tokens)),
    ];
    if t.cache_read_tokens > 0 {
        tok_parts.push(format!("read {}", format_tokens_big(t.cache_read_tokens)));
    }
    if cache_written > 0 {
        tok_parts.push(format!("write {}", format_tokens_big(cache_written)));
    }
    let activity_sub = format!(
        "{} thread{} · {} req{} · {} tool{}",
        format_count(t.threads),
        plural(t.threads),
        format_count(t.request_count),
        plural(t.request_count),
        format_count(t.tool_call_count),
        plural(t.tool_call_count),
    );

    let metric = |label: &str, value: String, sub: String, color: &str, accent_border: bool| {
        div()
            .flex_1()
            .min_w(150.)
            .flex_col()
            .gap(3.)
            .px(12.)
            .py(10.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color(if accent_border { "border-strong" } else { "border" })
            .child(text(label.to_owned()).text_xs().text_color("text-faint"))
            .child(text(value).text_lg().semibold().text_color(color.to_owned()).mono())
            .child(text(sub).text_xs().text_color("text-muted").truncate())
    };

    div()
        .flex_row()
        .flex_wrap()
        .gap(8.)
        .child(metric("Total cost", format_total_usd(t), cost_sub, "text", !show_tokens))
        .child(metric("Saved by cache", saved, saved_sub, saved_color, false))
        .child(metric(
            "Total tokens",
            format_tokens_big(t.total_tokens),
            tok_parts.join(" · "),
            "text",
            show_tokens,
        ))
        .child(metric(
            "Activity",
            format!("{} turn{}", format_count(t.turns), plural(t.turns)),
            activity_sub,
            "text",
            false,
        ))
}

pub(crate) fn coverage_note(t: &UsageTotals) -> Option<String> {
    let mut notes = Vec::new();
    if t.estimated_usd_turns > 0 {
        notes.push(format!(
            "~ includes API-equivalent estimates for {} of {} turn{}.",
            t.estimated_usd_turns,
            t.turns,
            plural(t.turns),
        ));
    }
    if t.tokens_measured_turns < t.turns {
        notes.push(format!(
            "{} of {} turn{} fully measured (running or interrupted turns show partial usage).",
            t.tokens_measured_turns,
            t.turns,
            plural(t.turns),
        ));
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

fn time_chart_card(ctx: &OverviewCtx<'_>, chart_w: f32, bars_scene: &str) -> El {
    let granularity = match ctx.range {
        Range::Today => "Hourly",
        Range::Days7 | Range::Days30 | Range::All => "Daily",
    };
    let metric = if ctx.show_tokens { "tokens" } else { "spend" };
    let title = format!("{granularity} {metric} by provider");

    let legend = div().flex_row().flex_wrap().items_center().gap(10.).children(
        ctx.providers.iter().map(|p| {
            let color = ctx.colors.get(&p.provider).copied().unwrap_or(OTHER_COLOR);
            let active = ctx.provider_filter == Some(p.provider.as_str());
            let dimmed = ctx.provider_filter.is_some() && !active;
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(5.)
                .py(2.)
                .rounded(5.)
                .cursor_pointer()
                .when(active, |d| d.bg("surface-hover"))
                .when(dimmed, |d| d.opacity(0.45))
                .hover(|s| s.bg("surface-hover"))
                .tooltip(if active {
                    "Click to show all providers".into()
                } else {
                    format!("Filter to {}", provider_label(&p.provider, ctx.provider_names))
                })
                .on_click(action("filter-provider", &p.provider))
                .child(div().w(8.).h(8.).rounded(2.).bg(color))
                .child(
                    text(provider_label(&p.provider, ctx.provider_names)).text_color("text-muted"),
                )
        }),
    );

    card()
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(text(title).text_sm().medium().text_color("text"))
                .child(legend),
        )
        .child(
            div()
                .w(chart_w)
                .h(BAR_CHART_H)
                .child(image(format!("vector:{bars_scene}")).size_full()),
        )
}

fn provider_and_model_card(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    donut_scene: &str,
) -> El {
    let total_val: f64 = ctx.providers.iter().map(|p| p.value(ctx.show_tokens)).sum();
    let provider_rows = div()
        .flex_1()
        .min_w(140.)
        .flex_col()
        .gap(6.)
        .children(ctx.providers.iter().map(|p| provider_row(p, total_val, ctx)));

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
        .gap(6.)
        .children(models.into_iter().take(12).map(|m| model_row(m, max_model, ctx)));

    card()
        .child(text("By provider & model").text_sm().medium().text_color("text"))
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(14.)
                .child(
                    div()
                        .w(DONUT_SIZE)
                        .h(DONUT_SIZE)
                        .flex_none()
                        .child(image(format!("vector:{donut_scene}")).size_full()),
                )
                .child(provider_rows),
        )
        .when(!data.models.is_empty(), |d| {
            d.child(div().h(1.).w_full().bg("border")).child(model_rows)
        })
}

fn provider_row(p: &ProviderTotal, total_val: f64, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&p.provider).copied().unwrap_or(OTHER_COLOR);
    let share = if total_val > 0. { p.value(ctx.show_tokens) / total_val * 100. } else { 0. };
    let active = ctx.provider_filter == Some(p.provider.as_str());
    let (primary, secondary) = primary_secondary(p.cost, p.tokens, p.estimated, ctx.show_tokens);
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(6.)
        .py(4.)
        .rounded(6.)
        .cursor_pointer()
        .when(active, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("filter-provider", &p.provider))
        .tooltip(format!(
            "{} · {:.1}% · {} · {} ({} turn{})",
            provider_label(&p.provider, ctx.provider_names),
            share,
            format_usd(p.cost, p.estimated),
            format_tokens_big(p.tokens),
            p.turns,
            plural(p.turns),
        ))
        .child(div().w(8.).h(8.).rounded(2.).flex_none().bg(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .medium()
                .text_color("text")
                .child(provider_label(&p.provider, ctx.provider_names)),
        )
        .child(text(format!("{share:.0}%")).text_color("text-faint").mono())
        .child(text(primary).text_color("text").medium().mono())
        .child(text(secondary).text_color("text-faint").mono())
}

fn model_row(m: &UsageModelRow, max_model: f64, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&m.provider).copied().unwrap_or(OTHER_COLOR);
    let val = if ctx.show_tokens { m.total_tokens as f64 } else { m.cost_usd };
    let pct = (val / max_model).clamp(0., 1.) as f32;
    let label = format_model_name(&m.model);
    let (primary, secondary) =
        primary_secondary(m.cost_usd, m.total_tokens, m.estimated_usd, ctx.show_tokens);
    let tip = format!(
        "{} ({})\n{} · {} · {} turn{}\nin {} · out {} · read {} · write {}",
        label,
        provider_label(&m.provider, ctx.provider_names),
        format_usd(m.cost_usd, m.estimated_usd),
        format_tokens_big(m.total_tokens),
        m.turns,
        plural(m.turns),
        format_tokens_big(m.input_tokens),
        format_tokens_big(m.output_tokens),
        format_tokens_big(m.cache_read_tokens),
        format_tokens_big(m.cache_written_tokens),
    );
    div()
        .flex_col()
        .gap(3.)
        .tooltip(tip)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(div().w(6.).h(6.).rounded(999.).flex_none().bg(color))
                .child(div().flex_1().min_w_0().truncate().text_color("text").child(label))
                .child(text(format!("{}t", m.turns)).text_color("text-faint").mono())
                .child(text(secondary).text_color("text-faint").mono())
                .child(text(primary).text_color("text").medium().mono()),
        )
        .child(progress_bar(pct, color))
}

fn projects_card(projects: &[UsageProjectRow], ctx: &OverviewCtx<'_>) -> El {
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

    let rows = div().flex_col().gap(6.).children(sorted.into_iter().take(15).map(|p| {
        let val = if ctx.show_tokens { p.total_tokens as f64 } else { p.cost_usd };
        let pct = (val / max_val).clamp(0., 1.) as f32;
        let share = if total_val > 0. { val / total_val * 100. } else { 0. };
        let active = ctx.project_filter == Some(p.project.as_str());
        let name = project_label(&p.project);
        let (primary, secondary) =
            primary_secondary(p.cost_usd, p.total_tokens, p.estimated_usd, ctx.show_tokens);
        let path_tip = if p.project.is_empty() { "No project" } else { p.project.as_str() };
        let tip = format!(
            "{path_tip}\n{:.1}% · {} · {} · {} thread{}, {} turn{}\nClick to filter",
            share,
            format_usd(p.cost_usd, p.estimated_usd),
            format_tokens_big(p.total_tokens),
            p.threads,
            plural(p.threads),
            p.turns,
            plural(p.turns),
        );
        div()
            .flex_col()
            .gap(3.)
            .px(6.)
            .py(4.)
            .rounded(6.)
            .cursor_pointer()
            .when(active, |d| d.bg("surface-hover"))
            .hover(|s| s.bg("surface-hover"))
            .tooltip(tip)
            .on_click(action("filter-project", &p.project))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div().flex_1().min_w_0().truncate().medium().text_color("text").child(name),
                    )
                    .child(
                        text(format!(
                            "{} thread{} · {} turn{}",
                            p.threads,
                            plural(p.threads),
                            p.turns,
                            plural(p.turns),
                        ))
                        .text_color("text-faint")
                        .mono(),
                    )
                    .child(text(secondary).text_color("text-faint").mono())
                    .child(text(primary).text_color("text").medium().mono()),
            )
            .child(progress_bar(pct, "accent"))
    }));

    card()
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .child(text("By project").text_sm().medium().text_color("text"))
                .child(text("Click to filter").text_color("text-faint")),
        )
        .child(rows)
}

fn top_threads_card(
    threads: &[UsageThreadRow],
    ctx: &OverviewCtx<'_>,
    selected: Option<usize>,
) -> El {
    let max_val = threads
        .iter()
        .map(|t| if ctx.show_tokens { t.total_tokens as f64 } else { t.cost_usd })
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);

    let rows = div().flex_col().gap(2.).children(
        threads.iter().enumerate().map(|(ix, t)| thread_row(t, max_val, selected == Some(ix), ctx)),
    );

    card()
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(text("Top threads").text_sm().medium().text_color("text"))
                .child(
                    text(if ctx.show_tokens {
                        "Sorted by tokens · click a thread for its timeline"
                    } else {
                        "Sorted by cost · click a thread for its timeline"
                    })
                    .text_color("text-faint"),
                ),
        )
        .child(rows)
}

fn thread_row(t: &UsageThreadRow, max_val: f64, is_selected: bool, ctx: &OverviewCtx<'_>) -> El {
    let color = ctx.colors.get(&t.provider).copied().unwrap_or(OTHER_COLOR);
    let val = if ctx.show_tokens { t.total_tokens as f64 } else { t.cost_usd };
    let pct = (val / max_val).clamp(0., 1.) as f32;
    let title = if t.title.is_empty() { "Untitled thread" } else { t.title.as_str() };
    let (primary, secondary) =
        primary_secondary(t.cost_usd, t.total_tokens, t.estimated_usd, ctx.show_tokens);
    let tip = format!(
        "{title}\n{} · {} · {} turn{}\nClick to inspect turn-by-turn timeline",
        provider_label(&t.provider, ctx.provider_names),
        project_label(&t.project),
        t.turns,
        plural(t.turns),
    );

    div()
        .flex_col()
        .gap(3.)
        .px(8.)
        .py(6.)
        .rounded(6.)
        .cursor_pointer()
        .when(is_selected, |d| d.bg(faded("accent", 0.14)))
        .hover(|s| s.bg("surface-hover"))
        .tooltip(tip)
        .on_click(action("source", &t.thread_id))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(div().w(7.).h(7.).rounded(999.).flex_none().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .child(div().truncate().medium().text_color("text").child(title.to_owned()))
                        .when(!t.project.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .px(5.)
                                    .py(1.)
                                    .rounded(4.)
                                    .bg("surface-hover")
                                    .text_color("text-faint")
                                    .child(project_label(&t.project)),
                            )
                        })
                        .when(t.archived, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .px(5.)
                                    .py(1.)
                                    .rounded(4.)
                                    .border_1()
                                    .border_color("border")
                                    .text_color("text-faint")
                                    .child("archived"),
                            )
                        }),
                )
                .child(text(format!("{}t", t.turns)).text_color("text-faint").mono())
                .child(text(secondary).text_color("text-faint").mono())
                .child(
                    div()
                        .w(82.)
                        .flex_none()
                        .text_right()
                        .medium()
                        .text_color("text")
                        .mono()
                        .child(primary),
                )
                .when(!t.archived, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .p(3.)
                            .rounded(4.)
                            .text_color("text-faint")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                            .tooltip("Open conversation")
                            .on_click(action("open-convo", &t.thread_id))
                            .child(icon("message").size(12.)),
                    )
                })
                .child(icon("chevron-right").size(12.).text_color("text-faint")),
        )
        .child(progress_bar(pct, color))
}

pub(crate) fn primary_secondary(
    cost: f64,
    tokens: u64,
    estimated: bool,
    show_tokens: bool,
) -> (String, String) {
    if show_tokens {
        (format_tokens_big(tokens), format_usd(cost, estimated))
    } else {
        (format_usd(cost, estimated), format_tokens_big(tokens))
    }
}

pub(crate) fn progress_bar(fraction: f32, color: &str) -> El {
    let pct = fraction.clamp(0., 1.);
    div()
        .w_full()
        .h(4.)
        .rounded(2.)
        .bg(faded("text-faint", 0.14))
        .overflow_hidden()
        .child(div().h_full().w_frac(pct).rounded(2.).bg(color.to_owned()))
}

// ---- Vector charts ----------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct ProviderTotal {
    pub(crate) provider: String,
    pub(crate) cost: f64,
    pub(crate) tokens: u64,
    pub(crate) turns: u64,
    pub(crate) estimated: bool,
}

impl ProviderTotal {
    pub(crate) fn value(&self, show_tokens: bool) -> f64 {
        if show_tokens { self.tokens as f64 } else { self.cost }
    }
}

pub(crate) fn provider_totals(data: &UsageOverviewData, show_tokens: bool) -> Vec<ProviderTotal> {
    let mut map: HashMap<String, ProviderTotal> = HashMap::new();
    for m in &data.models {
        let e = map.entry(m.provider.clone()).or_insert_with(|| ProviderTotal {
            provider: m.provider.clone(),
            cost: 0.,
            tokens: 0,
            turns: 0,
            estimated: false,
        });
        e.cost += m.cost_usd;
        e.tokens = e.tokens.saturating_add(m.total_tokens);
        e.turns = e.turns.saturating_add(m.turns);
        e.estimated |= m.estimated_usd;
    }
    let mut out: Vec<ProviderTotal> = map.into_values().collect();
    out.sort_by(|a, b| {
        b.value(show_tokens)
            .partial_cmp(&a.value(show_tokens))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.provider.cmp(&b.provider))
    });
    out
}

pub(crate) fn provider_colors(providers: &[ProviderTotal]) -> HashMap<String, &'static str> {
    providers
        .iter()
        .enumerate()
        .map(|(i, p)| (p.provider.clone(), SERIES.get(i).copied().unwrap_or(OTHER_COLOR)))
        .collect()
}

pub(crate) struct TimeSlot {
    pub(crate) label: String,
    pub(crate) tip_title: String,
    /// `(provider, cost, tokens, turns)`
    pub(crate) parts: Vec<(String, f64, u64, u64)>,
}

impl TimeSlot {
    pub(crate) fn total(&self, show_tokens: bool) -> f64 {
        self.parts.iter().map(|(_, c, t, _)| if show_tokens { *t as f64 } else { *c }).sum()
    }
}

fn build_time_chart(
    data: &UsageOverviewData,
    ctx: &OverviewCtx<'_>,
    width: f32,
    now: u64,
    utc_offset: i32,
) -> VectorScene {
    let slots = build_time_slots(data, ctx.range, now, utc_offset, ctx.providers);
    let h = BAR_CHART_H;
    let pad_l: f32 = 58.;
    let pad_r: f32 = 12.;
    let pad_t: f32 = 12.;
    let pad_b: f32 = 24.;
    let plot_w = (width - pad_l - pad_r).max(40.);
    let plot_h = (h - pad_t - pad_b).max(40.);

    let raw_max = slots.iter().map(|s| s.total(ctx.show_tokens)).fold(0.0_f64, f64::max);
    let (y_max, y_ticks) = nice_y_axis(raw_max);

    let mut scene = VectorScene::new(width, h);

    // Y gridlines & labels.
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
            .shape(VectorText::new(pad_l - 8., y, label, 10.).color("text-faint").mono().end());
    }

    if slots.is_empty() {
        return scene;
    }

    let n = slots.len() as f32;
    let slot_w = plot_w / n;
    let bar_w = (slot_w * 0.68).clamp(3., 32.);
    let label_step = ((56. / slot_w).ceil().max(1.) as usize).max(1);
    let est_map: HashMap<&str, bool> =
        ctx.providers.iter().map(|p| (p.provider.as_str(), p.estimated)).collect();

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
            let seg_h = ((v / y_max) as f32 * plot_h).max(1.5);
            let top_y = (cursor_y - seg_h).max(pad_t);
            let actual_h = (cursor_y - top_y).max(0.5);
            let color = ctx.colors.get(prov).copied().unwrap_or(OTHER_COLOR);
            scene = scene.shape(VectorRect::new(x, top_y, bar_w, actual_h).radius(2.).fill(color));
            cursor_y = top_y;
        }

        if i.is_multiple_of(label_step) || (i == slots.len() - 1 && slots.len() <= 2) {
            scene = scene.shape(
                VectorText::new(cx, pad_t + plot_h + 13., slot.label.clone(), 10.)
                    .color("text-faint")
                    .mono()
                    .center(),
            );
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
            let hit_top = cursor_y.min(pad_t + plot_h - 14.);
            let hit_h = (pad_t + plot_h - hit_top).max(14.);
            scene = scene.shape(
                VectorHotspot::new(x - 1., hit_top, bar_w + 2., hit_h, "")
                    .radius(3.)
                    .tooltip(tip_lines.join("\n")),
            );
        }
    }

    scene
}

pub(crate) fn build_time_slots(
    data: &UsageOverviewData,
    range: Range,
    now: u64,
    utc_offset: i32,
    providers: &[ProviderTotal],
) -> Vec<TimeSlot> {
    let prov_order: Vec<&str> = providers.iter().map(|p| p.provider.as_str()).collect();
    let order_of = |p: &str| prov_order.iter().position(|&x| x == p).unwrap_or(usize::MAX);

    let today = local_day_start(now, utc_offset);
    let mut by_bucket: BTreeMap<u64, Vec<(String, f64, u64, u64)>> = BTreeMap::new();

    // Cap All-time bars at <= MAX_DAILY_BARS so very old/imported timestamps
    // can never cause an unbounded loop or overlapping 1px bars.
    let first_all = data.buckets.iter().map(|b| b.bucket_start).min().unwrap_or(today);
    let step_days = match range {
        Range::Today => 0u64,
        Range::Days7 | Range::Days30 => 1,
        Range::All => {
            let span_days = today.saturating_sub(first_all) / 86_400 + 1;
            let max_bars = MAX_DAILY_BARS as u64;
            if span_days <= max_bars {
                1
            } else if span_days <= max_bars * 7 {
                7
            } else {
                span_days.div_ceil(max_bars)
            }
        }
    };
    let step_secs = if step_days == 0 { 3600 } else { step_days.saturating_mul(86_400) };

    // Seed empty slots for continuous time axes (always bounded by checked_add).
    match range {
        Range::Today => {
            let cur_hour = local_hour_start(now, utc_offset);
            let start =
                data.buckets.iter().map(|b| b.bucket_start).min().map_or(today, |f| f.min(today));
            let end =
                cur_hour.max(today.saturating_add(5 * 3600)).min(today.saturating_add(23 * 3600));
            let mut t = start;
            while t <= end {
                by_bucket.entry(t).or_default();
                let Some(next) = t.checked_add(3600) else { break };
                t = next;
            }
        }
        Range::Days7 => {
            for d in (0..7u64).rev() {
                by_bucket.entry(today.saturating_sub(d * 86_400)).or_default();
            }
        }
        Range::Days30 => {
            for d in (0..30u64).rev() {
                by_bucket.entry(today.saturating_sub(d * 86_400)).or_default();
            }
        }
        Range::All => {
            if !data.buckets.is_empty() {
                let mut t = first_all;
                let mut count = 0usize;
                while t <= today && count <= MAX_DAILY_BARS + 2 {
                    by_bucket.entry(t).or_default();
                    count += 1;
                    let Some(next) = t.checked_add(step_secs) else { break };
                    t = next;
                }
            }
        }
    }

    for b in &data.buckets {
        let key = if step_days > 1 {
            let delta = b.bucket_start.saturating_sub(first_all) / step_secs;
            first_all.saturating_add(delta.saturating_mul(step_secs))
        } else {
            b.bucket_start
        };
        let entry = by_bucket.entry(key).or_default();
        if let Some(existing) = entry.iter_mut().find(|(p, ..)| p == &b.provider) {
            existing.1 += b.cost_usd;
            existing.2 = existing.2.saturating_add(b.total_tokens);
            existing.3 = existing.3.saturating_add(b.turns);
        } else {
            entry.push((b.provider.clone(), b.cost_usd, b.total_tokens, b.turns));
        }
    }

    by_bucket
        .into_iter()
        .map(|(start, mut parts)| {
            parts.sort_by_key(|(p, ..)| order_of(p));
            let (label, tip_title) = match range {
                Range::Today => {
                    let h = local_hour(start, utc_offset);
                    (format!("{h:02}:00"), format!("{h:02}:00 – {:02}:00", (h + 1) % 24))
                }
                Range::Days7 | Range::Days30 | Range::All => {
                    let d = format_local_day(start, utc_offset);
                    if step_days > 1 {
                        let end_d = format_local_day(
                            start.saturating_add((step_days - 1).saturating_mul(86_400)),
                            utc_offset,
                        );
                        (d.clone(), format!("{d} – {end_d}"))
                    } else {
                        (d.clone(), d)
                    }
                }
            };
            TimeSlot { label, tip_title, parts }
        })
        .collect()
}

pub(crate) fn build_donut_chart(data: &UsageOverviewData, ctx: &OverviewCtx<'_>) -> VectorScene {
    let size = DONUT_SIZE;
    let cx = size / 2.;
    let cy = size / 2.;
    let outer_r = size * 0.46;
    let inner_r = size * 0.31;
    let mut scene = VectorScene::new(size, size).contain();

    let total: f64 = ctx.providers.iter().map(|p| p.value(ctx.show_tokens)).sum();
    if total <= 0. {
        scene = scene.shape(
            VectorCircle::new(cx, cy, (outer_r + inner_r) / 2.).stroke("border", outer_r - inner_r),
        );
        if !ctx.show_tokens {
            // A dash when nothing has a cost, as the Total cost tile says.
            scene = scene.shape(
                VectorText::new(cx, cy, format_total_usd(&data.totals), 12.)
                    .color("text-muted")
                    .weight(Weight::Semibold)
                    .mono()
                    .center(),
            );
        }
        return scene;
    }

    let mut angle = -FRAC_PI_2;
    let gap = if ctx.providers.iter().filter(|p| p.value(ctx.show_tokens) > 0.).count() > 1 {
        0.03_f32
    } else {
        0.
    };

    for p in ctx.providers {
        let v = p.value(ctx.show_tokens);
        if v <= 0. {
            continue;
        }
        let sweep = ((v / total) as f32 * TAU).min(TAU);
        let a0 = angle + gap / 2.;
        let a1 = (angle + sweep - gap / 2.).max(a0 + 0.01);
        let color = ctx.colors.get(&p.provider).copied().unwrap_or(OTHER_COLOR);
        scene = scene.shape(donut_arc(cx, cy, inner_r, outer_r, a0, a1, color));
        angle += sweep;
    }

    let center_text = if ctx.show_tokens {
        format_tokens_big(data.totals.total_tokens)
    } else {
        format_total_usd(&data.totals)
    };
    let center_size = if center_text.len() >= 9 { 10.5 } else { 12. };
    scene = scene.shape(
        VectorText::new(cx, cy, center_text, center_size)
            .color("text")
            .weight(Weight::Semibold)
            .mono()
            .center(),
    );

    let tip = ctx
        .providers
        .iter()
        .map(|p| {
            let pct = p.value(ctx.show_tokens) / total * 100.;
            format!(
                "{}: {:.1}% ({} · {})",
                provider_label(&p.provider, ctx.provider_names),
                pct,
                format_usd(p.cost, p.estimated),
                format_tokens_big(p.tokens),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    scene = scene.shape(VectorHotspot::new(0., 0., size, size, "").radius(size / 2.).tooltip(tip));

    scene
}

/// Closed ring sector from angle `a0` to `a1` (radians), approximated with
/// enough straight segments to look smooth at retina DPI.
fn donut_arc(
    cx: f32,
    cy: f32,
    inner_r: f32,
    outer_r: f32,
    a0: f32,
    a1: f32,
    color: &str,
) -> VectorPath {
    let steps = (((a1 - a0).abs() / TAU * 64.).ceil().clamp(4., 64.)) as usize;
    let pt = |r: f32, a: f32| (cx + r * a.cos(), cy + r * a.sin());
    let mut path = VectorPath::new(pt(outer_r, a0));
    for i in 1..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        path = path.line_to(pt(outer_r, a));
    }
    for i in (0..=steps).rev() {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        path = path.line_to(pt(inner_r, a));
    }
    path.close().fill(color)
}

// ---- Time, scale & formatting helpers --------------------------------------

fn to_local_secs(unix_sec: u64, utc_offset: i32) -> i64 {
    i64::try_from(unix_sec).unwrap_or(i64::MAX).saturating_add(i64::from(utc_offset))
}

/// Local midnight (00:00:00) of the day containing `unix_sec`, expressed back
/// in Unix seconds.
pub fn local_day_start(unix_sec: u64, utc_offset: i32) -> u64 {
    let floored = to_local_secs(unix_sec, utc_offset).div_euclid(86_400) * 86_400;
    u64::try_from(floored.saturating_sub(i64::from(utc_offset))).unwrap_or(0)
}

pub fn local_hour_start(unix_sec: u64, utc_offset: i32) -> u64 {
    let floored = to_local_secs(unix_sec, utc_offset).div_euclid(3600) * 3600;
    u64::try_from(floored.saturating_sub(i64::from(utc_offset))).unwrap_or(0)
}

fn local_hour(unix_sec: u64, utc_offset: i32) -> i64 {
    to_local_secs(unix_sec, utc_offset).rem_euclid(86_400) / 3600
}

/// Format a Unix timestamp as `"Nov 27"` in local time (Howard Hinnant's civil
/// date algorithm, zero dependencies).
pub fn format_local_day(unix_sec: u64, utc_offset: i32) -> String {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let z = to_local_secs(unix_sec, utc_offset).div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let idx = usize::try_from(month.saturating_sub(1)).unwrap_or(0);
    let mon = MONTHS.get(idx).copied().unwrap_or("");
    format!("{mon} {day}")
}

/// Compute a clean `(y_max, ticks)` for 0..=raw_max (4–5 ticks).
pub(crate) fn nice_y_axis(raw_max: f64) -> (f64, Vec<f64>) {
    if !raw_max.is_finite() || raw_max <= 0. {
        return (1., vec![0., 1.]);
    }
    let step = nice_step(raw_max / 4.);
    let top = (raw_max / step).ceil() * step;
    let count = ((top / step).round().clamp(1., 8.)) as usize;
    let ticks = (0..=count).map(|i| i as f64 * step).collect();
    (top, ticks)
}

fn nice_step(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0. {
        return 1.;
    }
    let pow = 10f64.powf(raw.log10().floor());
    let frac = raw / pow;
    let nice = if frac <= 1. {
        1.
    } else if frac <= 2. {
        2.
    } else if frac <= 5. {
        5.
    } else {
        10.
    };
    nice * pow
}

pub(crate) fn format_axis_val(v: f64, show_tokens: bool) -> String {
    if show_tokens {
        format_tokens_big(v.round().max(0.) as u64)
    } else if v == 0. {
        "$0".into()
    } else if v >= 1000. {
        format!("${}", format_count(v.round().max(0.) as u64))
    } else if v >= 10. {
        format!("${v:.0}")
    } else if v >= 1. {
        format!("${v:.1}")
    } else {
        format!("${v:.2}")
    }
}

/// Compact token formatting supporting billions (`1.06B`), millions (`180.6M`),
/// thousands (`21.1k`), and raw integers.
pub fn format_tokens_big(n: u64) -> String {
    if n >= 1_000_000_000 {
        let v = n as f64 / 1_000_000_000.;
        let s = format!("{v:.2}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{s}B")
    } else {
        format_tokens(n)
    }
}

/// The totals' cost, or a dash when no turn in them has one: nothing priced
/// them, which isn't a cost of $0.
pub(crate) fn format_total_usd(t: &UsageTotals) -> String {
    if t.usd_measured_turns == 0 && t.cost_usd == 0. {
        "—".into()
    } else {
        format_usd(t.cost_usd, t.estimated_usd_turns > 0)
    }
}

/// What the cache saved in the totals, and its colour: a dash when no turn
/// in them has a cost, as for [`format_total_usd`].
pub(crate) fn total_saved(t: &UsageTotals) -> (String, &'static str) {
    if t.usd_measured_turns == 0 && t.saved_usd == 0. {
        ("—".into(), "text-muted")
    } else {
        let color = if t.saved_usd < 0. { "danger" } else { "success" };
        (format_usd(t.saved_usd, t.estimated_usd_turns > 0), color)
    }
}

pub(crate) fn format_usd(usd: f64, estimated: bool) -> String {
    let base = if usd.abs() >= 1000. {
        let cents = (usd.abs() * 100.).round().max(0.) as u64;
        format!("${}.{:02}", format_count(cents / 100), cents % 100)
    } else {
        format_cost(usd.abs())
    };
    let sign = if usd < 0. { "−" } else { "" };
    if estimated { format!("~{sign}{base}") } else { format!("{sign}{base}") }
}

pub(crate) fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        let rem = s.len() - i;
        if i > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub(crate) fn project_label(path: &str) -> String {
    if path.is_empty() {
        return "No project".into();
    }
    path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path).to_owned()
}

/// The loaded providers in catalog order (`host::providers()`'s), each
/// with its name and the icon it announces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProviderNames(Vec<ProviderName>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderName {
    pub id: String,
    pub name: String,
    pub icon: String,
    /// Its own panel for a thread's cost (qualified), if it has one.
    pub cost_panel: Option<String>,
}

impl ProviderNames {
    /// From (id, name, icon), in catalog order.
    #[cfg(test)]
    pub(crate) fn new<'a>(list: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> Self {
        Self(
            list.into_iter()
                .map(|(id, name, icon)| ProviderName {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    icon: icon.to_owned(),
                    cost_panel: None,
                })
                .collect(),
        )
    }

    /// The providers loaded now.
    pub(crate) fn load() -> Self {
        let facts = hal_sdk::models::Facts::load();
        Self(
            host::providers()
                .into_iter()
                .map(|p| ProviderName {
                    icon: facts.icon(&p.id).to_owned(),
                    cost_panel: facts.provider(&p.id).cost_panel.clone(),
                    id: p.id,
                    name: p.name,
                })
                .collect(),
        )
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &ProviderName> {
        self.0.iter()
    }

    /// Provider `id`'s name, if it's loaded and has one.
    pub(crate) fn get(&self, id: &str) -> Option<&str> {
        self.0.iter().find(|p| p.id == id && !p.name.is_empty()).map(|p| p.name.as_str())
    }

    /// Provider `id`'s own panel for a thread's cost, if it announces one.
    pub(crate) fn cost_panel(&self, id: &str) -> Option<&str> {
        self.0.iter().find(|p| p.id == id)?.cost_panel.as_deref()
    }

    /// The provider an allowance source names (`claude`, as
    /// [`crate::allowance::model::normalize_provider`] makes it), and its
    /// place in the catalog.
    pub(crate) fn find(&self, provider: &str) -> Option<(usize, &ProviderName)> {
        self.0
            .iter()
            .enumerate()
            .find(|(_, p)| crate::allowance::normalize_provider(&p.id) == provider)
    }
}

pub(crate) fn provider_name_map() -> ProviderNames {
    ProviderNames::load()
}

/// Provider `id`'s name, else its id without `hal.` (one no longer loaded).
pub(crate) fn provider_label(id: &str, names: &ProviderNames) -> String {
    match names.get(id) {
        Some(name) => name.to_owned(),
        None => id.strip_prefix("hal.").unwrap_or(id).to_owned(),
    }
}

pub(crate) fn format_model_name(raw: &str) -> String {
    if raw.is_empty() {
        return "(unknown)".into();
    }
    raw.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(measured: u64, cost: f64, saved: f64) -> UsageTotals {
        UsageTotals {
            turns: 1,
            threads: 1,
            tokens_measured_turns: 1,
            usd_measured_turns: measured,
            estimated_usd_turns: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_written_5m_tokens: 0,
            cache_written_1h_tokens: 0,
            total_tokens: 0,
            cost_usd: cost,
            main_cost_usd: cost,
            sub_cost_usd: 0.,
            saved_usd: saved,
            request_count: 0,
            tool_call_count: 0,
        }
    }

    #[test]
    fn no_cost_is_a_dash_and_a_reported_zero_is_zero() {
        // Nothing priced or reported.
        assert_eq!(format_total_usd(&totals(0, 0., 0.)), "—");
        assert_eq!(total_saved(&totals(0, 0., 0.)), ("—".to_owned(), "text-muted"));
        // A reported $0 is a cost.
        assert_ne!(format_total_usd(&totals(1, 0., 0.)), "—");
        assert_eq!(total_saved(&totals(1, 0., 0.)).1, "success");
        // A partial (interrupted) turn with a cost isn't measured, but has one.
        assert_ne!(format_total_usd(&totals(0, 0.5, 0.1)), "—");
    }

    fn empty_data(buckets: Vec<UsageBucketRow>) -> UsageOverviewData {
        UsageOverviewData {
            revision: 1,
            totals: UsageTotals {
                turns: 0,
                threads: 0,
                tokens_measured_turns: 0,
                usd_measured_turns: 0,
                estimated_usd_turns: 0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_written_5m_tokens: 0,
                cache_written_1h_tokens: 0,
                total_tokens: 0,
                cost_usd: 0.,
                main_cost_usd: 0.,
                sub_cost_usd: 0.,
                saved_usd: 0.,
                request_count: 0,
                tool_call_count: 0,
            },
            buckets,
            models: Vec::new(),
            projects: Vec::new(),
            threads_by_cost: Vec::new(),
            threads_by_tokens: Vec::new(),
        }
    }

    #[test]
    fn local_day_and_hour_align_with_negative_offset() {
        let midnight = 1_795_759_200u64;
        let now = midnight + 15 * 3600 + 3 * 60 + 21;
        let offset = -6 * 3600;
        assert_eq!(local_day_start(now, offset), midnight);
        assert_eq!(local_hour_start(now, offset), midnight + 15 * 3600);
        assert_eq!(local_hour(midnight + 15 * 3600, offset), 15);
        assert_eq!(format_local_day(midnight, offset), "Nov 27");
        assert_eq!(format_local_day(midnight - 86_400, offset), "Nov 26");
    }

    #[test]
    fn range_bounds_cover_today_7d_30d_and_all() {
        let midnight = 1_795_759_200u64;
        let now = midnight + 12 * 3600;
        let offset = -6 * 3600;
        assert_eq!(Range::Today.bounds(now, offset), (Some(midnight), Some(midnight + 86_400)));
        assert_eq!(
            Range::Days7.bounds(now, offset),
            (Some(midnight - 6 * 86_400), Some(midnight + 86_400))
        );
        assert_eq!(
            Range::Days30.bounds(now, offset),
            (Some(midnight - 29 * 86_400), Some(midnight + 86_400))
        );
        assert_eq!(Range::All.bounds(now, offset), (None, None));
    }

    #[test]
    fn formats_billions_and_counts_cleanly() {
        assert_eq!(format_tokens_big(1_058_164_077), "1.06B");
        assert_eq!(format_tokens_big(2_000_000_000), "2B");
        assert_eq!(format_tokens_big(180_578_433), "180.6M");
        assert_eq!(format_count(3809), "3,809");
        assert_eq!(format_count(42), "42");
        assert_eq!(format_usd(2673.20, true), "~$2,673.20");
        assert_eq!(format_usd(-12.50, false), "−$12.50");
        assert_eq!(project_label("/Users/pi/git/halicarnassus"), "halicarnassus");
        assert_eq!(project_label(""), "No project");
    }

    #[test]
    fn nice_y_axis_produces_clean_steps() {
        let (top, ticks) = nice_y_axis(104.41);
        assert_eq!(top, 150.);
        assert_eq!(ticks, vec![0., 50., 100., 150.]);
    }

    #[test]
    fn build_time_slots_seeds_gaps_and_caps_very_old_all_time_spans() {
        let midnight = 1_795_759_200u64;
        let now = midnight + 15 * 3600;
        let offset = -6 * 3600;

        // Today seeds hourly slots 00:00..=15:00 (16 slots) even with one active hour.
        let today_data = empty_data(vec![UsageBucketRow {
            bucket_start: midnight + 12 * 3600,
            provider: "hal.claude".into(),
            turns: 3,
            total_tokens: 1000,
            cost_usd: 5.0,
            saved_usd: 1.0,
        }]);
        let today_slots = build_time_slots(&today_data, Range::Today, now, offset, &[]);
        assert_eq!(today_slots.len(), 16);
        assert_eq!(today_slots[0].label, "00:00");
        assert_eq!(today_slots[12].label, "12:00");
        assert_eq!(today_slots[12].parts.len(), 1);
        assert_eq!(today_slots[15].label, "15:00");

        // 7d always has 7 daily slots; 30d has 30.
        assert_eq!(build_time_slots(&empty_data(vec![]), Range::Days7, now, offset, &[]).len(), 7);
        assert_eq!(
            build_time_slots(&empty_data(vec![]), Range::Days30, now, offset, &[]).len(),
            30
        );

        // All-time with empty data has 0 slots.
        assert!(build_time_slots(&empty_data(vec![]), Range::All, now, offset, &[]).is_empty());

        // All-time spanning from epoch 0 to 2026 must cap buckets instead of creating thousands.
        let ancient = empty_data(vec![
            UsageBucketRow {
                bucket_start: 0,
                provider: "hal.claude".into(),
                turns: 1,
                total_tokens: 10,
                cost_usd: 1.0,
                saved_usd: 0.,
            },
            UsageBucketRow {
                bucket_start: midnight,
                provider: "hal.claude".into(),
                turns: 1,
                total_tokens: 20,
                cost_usd: 2.0,
                saved_usd: 0.,
            },
        ]);
        let all_slots = build_time_slots(&ancient, Range::All, now, offset, &[]);
        assert!(all_slots.len() <= MAX_DAILY_BARS + 3, "got {} slots", all_slots.len());
    }
}
