//! Vertical turn-by-turn token usage timeline for a single thread.
//!
//! Time flows top-to-bottom inside a natively scrolling container so long
//! threads with dozens of turns and idle gaps never squish or overlap:
//! - Left gutter: local timestamp + continuous vertical prompt-cache warmth rail.
//! - Main column: proportional horizontal stacked bars per turn (or per request
//!   when expanded) aligned over subtle vertical dashed scale gridlines, with
//!   inline idle-gap bands, compaction dividers, and model-switch markers.
//! - Right column (when wide enough): synchronized vertical Context (filled
//!   area + blue line) and Cumulative Cost (accent line) curves aligned 1:1
//!   with every row, with highlighted dots on the selected turn or request.

use std::collections::{HashMap, HashSet};

use hal_sdk::{util::format_tokens, *};

use crate::{
    display_cost,
    model::{self, BarId, MarkerKind, Usage},
    overview::{format_model_name, format_tokens_big, nice_y_axis},
    pane::{PART_COLORS, PART_NAMES, bar_tip, clock, parts},
    sub_tokens,
};

/// Layout constants (px).
const PAD_L: f32 = 10.;
const PAD_R: f32 = SCROLLBAR_GUTTER;
const TIME_W: f32 = 46.;
const GAP_1: f32 = 8.;
const CACHE_W: f32 = 14.;
const GAP_2: f32 = 8.;
const GAP_3: f32 = 10.;
const VAL_W: f32 = 68.;
const TRENDS_GAP: f32 = 12.;
const TRENDS_W_WIDE: f32 = 196.;
const TRENDS_W_MED: f32 = 144.;
const WIDE_THRESHOLD: f32 = 680.;
const MED_THRESHOLD: f32 = 520.;

const TOP_PAD: f32 = 6.;
const BOTTOM_PAD: f32 = 10.;
const TURN_ROW_H: f32 = 38.;
const TURN_SUB_EXTRA_H: f32 = 6.;
const REQ_ROW_H: f32 = 24.;
const GAP_ROW_H: f32 = 28.;
const MARKER_ROW_H: f32 = 26.;
const SUB_COLOR: &str = "text-muted";
const MAX_PREVIEW_CHARS: usize = 96;

/// Pixel column geometry shared by the sticky header, background vector scene,
/// and interactive foreground rows so every gridline and bar aligns to the px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Columns {
    pub(crate) inner_w: f32,
    pub(crate) time_x: f32,
    pub(crate) cache_cx: Option<f32>,
    pub(crate) bar_x: f32,
    pub(crate) bar_w: f32,
    pub(crate) val_x: f32,
    pub(crate) trends_x: f32,
    pub(crate) trends_w: f32,
    pub(crate) plot_x0: f32,
    pub(crate) plot_x1: f32,
}

impl Columns {
    pub(crate) fn compute(inner_w: f32, has_cache: bool, has_trends: bool) -> Self {
        let inner_w = inner_w.max(260.);
        let trends_w = if !has_trends {
            0.
        } else if inner_w >= WIDE_THRESHOLD {
            TRENDS_W_WIDE
        } else if inner_w >= MED_THRESHOLD {
            TRENDS_W_MED
        } else {
            0.
        };
        let cache_total = if has_cache { CACHE_W + GAP_2 } else { 0. };
        let trends_total = if trends_w > 0. { TRENDS_GAP + trends_w } else { 0. };
        let fixed = PAD_L + TIME_W + GAP_1 + cache_total + GAP_3 + VAL_W + trends_total + PAD_R;
        let bar_w = (inner_w - fixed).max(80.);

        let time_x = PAD_L;
        let cache_cx = has_cache.then_some(time_x + TIME_W + GAP_1 + CACHE_W / 2.);
        let bar_x = time_x + TIME_W + GAP_1 + cache_total;
        let val_x = bar_x + bar_w + GAP_3;
        let trends_x = val_x + VAL_W + if trends_w > 0. { TRENDS_GAP } else { 0. };
        let plot_x0 = trends_x + 6.;
        let plot_x1 = (trends_x + trends_w - 6.).max(plot_x0 + 1.);

        Self {
            inner_w,
            time_x,
            cache_cx,
            bar_x,
            bar_w,
            val_x,
            trends_x,
            trends_w,
            plot_x0,
            plot_x1,
        }
    }
}

/// One row in the vertical timeline.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowKind {
    Turn { turn_ix: usize, has_sub: bool, expanded: bool, req_count: usize, after_expiry: bool },
    Request { turn_ix: usize, req_ix: usize, req_num: usize, req_total: usize, after_expiry: bool },
    Gap { gap_ix: usize, expired: bool },
    Marker { marker_ix: usize, display_ms: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TimelineRow {
    pub(crate) kind: RowKind,
    pub(crate) y: f32,
    pub(crate) h: f32,
}

impl TimelineRow {
    pub(crate) fn cy(&self) -> f32 {
        self.y + self.h / 2.
    }
}

/// Highlighted point on the synchronized curves for the currently selected bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SelectedPoint {
    pub(crate) y: f32,
    pub(crate) h: f32,
    pub(crate) ctx_tokens: Option<u64>,
    pub(crate) cum_cost: Option<f64>,
}

/// Complete computed geometry for the vertical timeline.
#[derive(Clone, Debug)]
pub(crate) struct TimelineLayout {
    pub(crate) cols: Columns,
    pub(crate) rows: Vec<TimelineRow>,
    pub(crate) total_h: f32,
    pub(crate) axis_max: f64,
    pub(crate) ticks: Vec<f64>,
    pub(crate) ctx_max: u64,
    pub(crate) cost_max: f64,
    pub(crate) ctx_points: Vec<(f32, f32)>,
    pub(crate) cost_points: Vec<(f32, f32)>,
    pub(crate) compaction_dots: Vec<(f32, f32)>,
    pub(crate) selected_point: Option<SelectedPoint>,
}

/// Inputs for rendering the timeline card.
pub(crate) struct CardParams<'a> {
    pub(crate) usage: &'a Usage,
    pub(crate) expanded: &'a HashSet<usize>,
    pub(crate) selected: Option<BarId>,
    pub(crate) picked_marker: Option<usize>,
    pub(crate) show_tokens: bool,
    pub(crate) inner_w: f32,
    pub(crate) pane_key: &'a str,
    pub(crate) scene_name: &'a str,
    pub(crate) utc_offset: i32,
}

/// Shared read-only context passed to individual row renderers.
struct RenderCtx<'a> {
    usage: &'a Usage,
    layout: &'a TimelineLayout,
    show_tokens: bool,
    selected: Option<BarId>,
    picked_marker: Option<usize>,
    user_previews: HashMap<u64, (usize, String)>,
    pane_key: &'a str,
    utc_offset: i32,
}

/// Stable node id for a turn row (used by `host::scroll_to_node`).
pub(crate) fn turn_node_id(pane_key: &str, turn: usize) -> String {
    format!("tl-{pane_key}-t-{turn}")
}

/// Stable node id for an expanded request row (used by `host::scroll_to_node`).
pub(crate) fn req_node_id(pane_key: &str, turn: usize, req: usize) -> String {
    format!("tl-{pane_key}-r-{turn}-{req}")
}

/// Stable node id for a compaction or model-switch marker row.
pub(crate) fn marker_node_id(pane_key: &str, marker: usize) -> String {
    format!("tl-{pane_key}-m-{marker}")
}

/// Scroll target id for a selected `BarId`.
pub(crate) fn bar_node_id(pane_key: &str, id: BarId) -> String {
    match id.request {
        Some(ri) => req_node_id(pane_key, id.turn, ri),
        None => turn_node_id(pane_key, id.turn),
    }
}

/// Scroll target id for a picked marker (maps user markers to their turn row).
pub(crate) fn picked_marker_node_id(
    usage: &Usage,
    pane_key: &str,
    marker_ix: usize,
) -> Option<String> {
    let marker = usage.markers.get(marker_ix)?;
    match marker.kind {
        MarkerKind::User(_) => {
            if let Some(item) = marker.item
                && let Some(ti) = usage.turns.iter().position(|t| t.user == Some(item))
            {
                return Some(turn_node_id(pane_key, ti));
            }
            let ti = usage
                .turns
                .iter()
                .position(|t| t.end_ms >= marker.at_ms)
                .or_else(|| usage.turns.len().checked_sub(1))?;
            Some(turn_node_id(pane_key, ti))
        }
        MarkerKind::Compaction { .. } | MarkerKind::ModelSwitch { .. } => {
            Some(marker_node_id(pane_key, marker_ix))
        }
    }
}

/// Choose a uniform decimal precision across dollar X-axis ticks so ticks read
/// consistently (`$0`, `$0.50`, `$1.00`, `$1.50` instead of `$0`, `$0.50`, `$1`, `$1.5`).
pub(crate) fn dollar_axis_decimals(ticks: &[f64]) -> usize {
    let step = ticks.windows(2).map(|w| w[1] - w[0]).find(|&d| d > 0.).unwrap_or(1.);
    if step >= 1. && (step - step.round()).abs() < 1e-6 {
        0
    } else if step >= 0.01 {
        2
    } else if step >= 0.001 {
        3
    } else {
        4
    }
}

/// Format an axis tick value using uniform dollar precision (or compact tokens).
pub(crate) fn format_bar_axis_val(v: f64, show_tokens: bool, decimals: usize) -> String {
    if show_tokens {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped non-negative rounded axis tick fits in u64"
        )]
        let rounded = v.round().clamp(0., u64::MAX as f64) as u64;
        return format_tokens_big(rounded);
    }
    if v <= 0. { "$0".into() } else { format!("${v:.decimals$}") }
}

/// Maximum context tokens seen on any main-agent request in `usage`.
pub(crate) fn peak_context(usage: &Usage) -> u64 {
    usage
        .turns
        .iter()
        .flat_map(|t| t.requests.iter())
        .filter(|r| r.is_main())
        .map(|r| r.tokens.context())
        .max()
        .unwrap_or(0)
}

/// Look up the `(context_tokens, cumulative_cost)` at a selected `BarId`.
pub(crate) fn bar_trend_values(usage: &Usage, id: BarId) -> (Option<u64>, Option<f64>) {
    let Some(turn) = usage.turns.get(id.turn) else { return (None, None) };
    let mut cum = 0.0_f64;
    let mut any_cost = false;
    for t in usage.turns.iter().take(id.turn) {
        if let Some(c) = t.cost() {
            cum += c;
            any_cost = true;
        }
    }
    let before_turn = cum;
    match id.request {
        Some(ri) => {
            let ctx = turn.requests.get(ri).map(|r| r.tokens.context()).filter(|&c| c > 0);
            for (idx, r) in turn.requests.iter().enumerate() {
                if idx > ri {
                    break;
                }
                if r.is_main()
                    && let Some(c) = r.cost()
                {
                    cum += c;
                    any_cost = true;
                }
            }
            // Match `compute_curves`: reconcile the final main request with the turn's
            // total cost (including subagents) so the inspector and curve dot agree.
            if turn.main_requests().last().is_some_and(|(last, _)| last == ri)
                && let Some(tc) = turn.cost()
            {
                cum = cum.max(before_turn + tc);
                any_cost = true;
            }
            (ctx, any_cost.then_some(cum))
        }
        None => {
            let ctx =
                turn.main_requests().map(|(_, r)| r.tokens.context()).last().filter(|&c| c > 0);
            if let Some(c) = turn.cost() {
                cum += c;
                any_cost = true;
            }
            (ctx, any_cost.then_some(cum))
        }
    }
}

/// Build the full vertical timeline layout (rows, scales, and synchronized curve points).
pub(crate) fn build_layout(
    usage: &Usage,
    expanded: &HashSet<usize>,
    show_tokens: bool,
    selected: Option<BarId>,
    inner_w: f32,
) -> TimelineLayout {
    let ctx_max = peak_context(usage);
    let cost_max: f64 = usage.turns.iter().filter_map(model::Turn::cost).sum();
    let has_trends = ctx_max > 0 || cost_max > 0.;
    let has_cache_rail = usage.has_cache && !usage.spells.is_empty();
    let cols = Columns::compute(inner_w, has_cache_rail, has_trends);

    let effective_tokens = show_tokens && !usage.none_recorded();
    let mut raw_max = 0.0_f64;
    for (ti, turn) in usage.turns.iter().enumerate() {
        let main_v: f64 = parts(usage, BarId { turn: ti, request: None }, show_tokens).iter().sum();
        raw_max = raw_max.max(main_v).max(sub_value(turn, effective_tokens));
    }
    let (axis_max, ticks) = nice_y_axis(raw_max);

    let (rows, total_h) = build_rows(usage, expanded);
    let curves = compute_curves(usage, &rows, cols, ctx_max, cost_max, selected);

    TimelineLayout {
        cols,
        rows,
        total_h,
        axis_max,
        ticks,
        ctx_max,
        cost_max,
        ctx_points: curves.ctx_points,
        cost_points: curves.cost_points,
        compaction_dots: curves.compaction_dots,
        selected_point: curves.selected_point,
    }
}

fn build_rows(usage: &Usage, expanded: &HashSet<usize>) -> (Vec<TimelineRow>, f32) {
    let ordered = order_entries(usage);
    let mut rows = Vec::with_capacity(ordered.len() + expanded.len() * 4);
    let mut y = TOP_PAD;
    for entry in ordered {
        match entry {
            Entry::Turn(ti) => {
                let turn = &usage.turns[ti];
                let req_count = turn.main_requests().count();
                let is_expanded = expanded.contains(&ti) && req_count > 0;
                let has_sub = !turn.sub.tokens.is_empty() || turn.sub.cost.is_some_and(|c| c > 0.);
                let after_expiry = turn.requests.iter().any(|r| r.after_expiry);
                let h = TURN_ROW_H + if has_sub { TURN_SUB_EXTRA_H } else { 0. };
                rows.push(TimelineRow {
                    kind: RowKind::Turn {
                        turn_ix: ti,
                        has_sub,
                        expanded: is_expanded,
                        req_count,
                        after_expiry,
                    },
                    y,
                    h,
                });
                y += h;
                if is_expanded {
                    for (num, (ri, req)) in turn.main_requests().enumerate() {
                        rows.push(TimelineRow {
                            kind: RowKind::Request {
                                turn_ix: ti,
                                req_ix: ri,
                                req_num: num + 1,
                                req_total: req_count,
                                after_expiry: req.after_expiry,
                            },
                            y,
                            h: REQ_ROW_H,
                        });
                        y += REQ_ROW_H;
                    }
                }
            }
            Entry::Gap(gi) => {
                let expired = usage.gaps[gi].expired;
                rows.push(TimelineRow {
                    kind: RowKind::Gap { gap_ix: gi, expired },
                    y,
                    h: GAP_ROW_H,
                });
                y += GAP_ROW_H;
            }
            Entry::Marker { marker_ix, display_ms } => {
                rows.push(TimelineRow {
                    kind: RowKind::Marker { marker_ix, display_ms },
                    y,
                    h: MARKER_ROW_H,
                });
                y += MARKER_ROW_H;
            }
        }
    }
    (rows, (y + BOTTOM_PAD).max(80.))
}

struct CurveData {
    ctx_points: Vec<(f32, f32)>,
    cost_points: Vec<(f32, f32)>,
    compaction_dots: Vec<(f32, f32)>,
    selected_point: Option<SelectedPoint>,
}

fn compute_curves(
    usage: &Usage,
    rows: &[TimelineRow],
    cols: Columns,
    ctx_max: u64,
    cost_max: f64,
    selected: Option<BarId>,
) -> CurveData {
    let plot_w = (cols.plot_x1 - cols.plot_x0).max(1.);
    let x_ctx = |tokens: u64| -> f32 {
        if ctx_max == 0 {
            cols.plot_x0
        } else {
            cols.plot_x0 + frac_f32(tokens as f64, ctx_max as f64) * plot_w
        }
    };
    let x_cost = |usd: f64| -> f32 {
        if cost_max <= 0. { cols.plot_x0 } else { cols.plot_x0 + frac_f32(usd, cost_max) * plot_w }
    };

    let mut out = CurveData {
        ctx_points: Vec::new(),
        cost_points: Vec::new(),
        compaction_dots: Vec::new(),
        selected_point: None,
    };
    let mut cum_cost = 0.0_f64;
    let mut turn_start_cum = 0.0_f64;
    let mut last_ctx_x: Option<f32> = None;
    let mut last_cost_x: Option<f32> = None;
    let mut cost_started = false;

    for row in rows {
        match row.kind {
            RowKind::Turn { turn_ix, expanded: is_expanded, .. } => {
                let turn = &usage.turns[turn_ix];
                turn_start_cum = cum_cost;
                if !cost_started && cost_max > 0. {
                    out.cost_points.push((cols.plot_x0, row.y + 3.));
                    last_cost_x = Some(cols.plot_x0);
                    cost_started = true;
                }
                if !is_expanded {
                    let main_reqs: Vec<&model::Request> =
                        turn.main_requests().map(|(_, r)| r).collect();
                    plot_turn_context(
                        row,
                        &main_reqs,
                        ctx_max,
                        &x_ctx,
                        &mut out.ctx_points,
                        &mut last_ctx_x,
                    );
                    let row_ctx = main_reqs.last().map(|r| r.tokens.context()).filter(|&c| c > 0);
                    let row_cost = turn.cost().map(|c| {
                        cum_cost += c;
                        let x = x_cost(cum_cost);
                        out.cost_points.push((x, row.cy()));
                        last_cost_x = Some(x);
                        cum_cost
                    });
                    if selected == Some(BarId { turn: turn_ix, request: None }) {
                        out.selected_point = Some(SelectedPoint {
                            y: row.y,
                            h: row.h,
                            ctx_tokens: row_ctx,
                            cum_cost: row_cost.or_else(|| (cost_max > 0.).then_some(cum_cost)),
                        });
                    }
                } else if selected == Some(BarId { turn: turn_ix, request: None }) {
                    // Expanded turn headers span child requests below that own the curve points,
                    // so draw only the crosshair band without floating detached dots on the header.
                    out.selected_point = Some(SelectedPoint {
                        y: row.y,
                        h: row.h,
                        ctx_tokens: None,
                        cum_cost: None,
                    });
                }
            }
            RowKind::Request { turn_ix, req_ix, req_num, req_total, .. } => {
                let turn = &usage.turns[turn_ix];
                let req = &turn.requests[req_ix];
                let c = req.tokens.context();
                if ctx_max > 0 && c > 0 {
                    let x = x_ctx(c);
                    out.ctx_points.push((x, row.cy()));
                    last_ctx_x = Some(x);
                }
                if let Some(rc) = req.cost() {
                    cum_cost += rc;
                }
                if req_num == req_total
                    && let Some(tc) = turn.cost()
                {
                    cum_cost = cum_cost.max(turn_start_cum + tc);
                }
                if cost_max > 0. {
                    let x = x_cost(cum_cost);
                    out.cost_points.push((x, row.cy()));
                    last_cost_x = Some(x);
                }
                if selected == Some(BarId { turn: turn_ix, request: Some(req_ix) }) {
                    out.selected_point = Some(SelectedPoint {
                        y: row.y,
                        h: row.h,
                        ctx_tokens: (c > 0).then_some(c),
                        cum_cost: (cost_max > 0.).then_some(cum_cost),
                    });
                }
            }
            RowKind::Gap { .. } => {
                if let Some(x) = last_ctx_x {
                    out.ctx_points.push((x, row.y + 2.));
                    out.ctx_points.push((x, row.y + row.h - 2.));
                }
                if let Some(x) = last_cost_x {
                    out.cost_points.push((x, row.y + 2.));
                    out.cost_points.push((x, row.y + row.h - 2.));
                }
            }
            RowKind::Marker { marker_ix, .. } => {
                if let Some(marker) = usage.markers.get(marker_ix)
                    && let MarkerKind::Compaction { before, after } = marker.kind
                    && ctx_max > 0
                {
                    if let Some(b) = before.filter(|&v| v > 0) {
                        let xb = x_ctx(b);
                        out.ctx_points.push((xb, row.y + 4.));
                        last_ctx_x = Some(xb);
                    }
                    if let Some(a) = after.filter(|&v| v > 0) {
                        let xa = x_ctx(a);
                        out.ctx_points.push((xa, row.y + row.h - 4.));
                        out.compaction_dots.push((xa, row.y + row.h - 4.));
                        last_ctx_x = Some(xa);
                    }
                }
            }
        }
    }
    out
}

fn plot_turn_context(
    row: &TimelineRow,
    main_reqs: &[&model::Request],
    ctx_max: u64,
    x_ctx: &impl Fn(u64) -> f32,
    out: &mut Vec<(f32, f32)>,
    last_x: &mut Option<f32>,
) {
    if ctx_max == 0 || main_reqs.is_empty() {
        return;
    }
    if main_reqs.len() == 1 {
        let c = main_reqs[0].tokens.context();
        if c > 0 {
            let x = x_ctx(c);
            out.push((x, row.cy()));
            *last_x = Some(x);
        }
        return;
    }
    let y0 = row.y + 4.;
    let y1 = row.y + row.h - 4.;
    let denom = (main_reqs.len() - 1) as f32;
    let start_len = out.len();
    for (i, r) in main_reqs.iter().enumerate() {
        let c = r.tokens.context();
        if c > 0 {
            let x = x_ctx(c);
            let py = y0 + (i as f32 / denom) * (y1 - y0);
            // Thin sub-pixel vertical clusters on tool-heavy turns, keeping first and last per px row.
            let len = out.len();
            match out.last_mut() {
                Some(last) if len > start_len + 1 && last.1.floor() == py.floor() => {
                    *last = (x, py);
                }
                _ => out.push((x, py)),
            }
            *last_x = Some(x);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Turn(usize),
    Gap(usize),
    Marker { marker_ix: usize, display_ms: u64 },
}

/// Order turns, idle gaps, compactions and model switches chronologically.
///
/// Compactions and model switches that happen at the start (or on the first
/// main request) of a turn are anchored immediately *before* that turn so
/// `/compact` and model switches introduce the turn they affect and keep the
/// left timestamp column monotonically increasing.
fn order_entries(usage: &Usage) -> Vec<Entry> {
    let mut items: Vec<(u64, u8, usize, Entry)> =
        Vec::with_capacity(usage.turns.len() + usage.gaps.len() + usage.markers.len());
    for (ti, turn) in usage.turns.iter().enumerate() {
        items.push((turn.start_ms, 2, ti, Entry::Turn(ti)));
    }
    for (gi, gap) in usage.gaps.iter().enumerate() {
        // Only show idle dividers that sit strictly between two turns, so a mid-turn
        // pause or trailing span never dangles below the final turn.
        let between_turns = usage.turns.iter().any(|t| t.end_ms <= gap.from_ms)
            && usage.turns.iter().any(|t| t.start_ms >= gap.to_ms);
        if between_turns {
            items.push((gap.from_ms, 3, gi, Entry::Gap(gi)));
        }
    }
    for (mi, marker) in usage.markers.iter().enumerate() {
        if matches!(marker.kind, MarkerKind::User(_)) {
            continue;
        }
        let anchor_ms = usage
            .turns
            .iter()
            .find(|t| {
                // A turn that ended before the marker's item can't be the
                // one it introduces.
                t.item.zip(marker.item).is_none_or(|(end, item)| item < end)
                    && t.start_ms <= marker.at_ms
                    && marker.at_ms <= t.end_ms
                    && t.main_requests()
                        .next()
                        .is_some_and(|(_, first)| marker.at_ms <= first.at_ms)
            })
            .map_or(marker.at_ms, |t| t.start_ms);
        items.push((anchor_ms, 1, mi, Entry::Marker { marker_ix: mi, display_ms: anchor_ms }));
    }
    items.sort_by_key(|&(ms, prio, idx, _)| (ms, prio, idx));
    items.into_iter().map(|(_, _, _, e)| e).collect()
}

fn sub_value(turn: &model::Turn, show_tokens: bool) -> f64 {
    if show_tokens { sub_tokens(&turn.sub.tokens) as f64 } else { turn.sub.cost.unwrap_or(0.) }
}

fn frac_f32(num: f64, denom: f64) -> f32 {
    if denom <= 0. || !num.is_finite() || !denom.is_finite() {
        return 0.;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "normalized ratio in 0.0..=1.0 is safe to narrow to f32"
    )]
    let f = (num / denom).clamp(0., 1.) as f32;
    f
}

/// Build the lightweight background `VectorScene` (gridlines, continuous cache
/// warmth rail, gap tints, Context area + line, Cumulative Cost line, and
/// selected-row curve markers).
pub(crate) fn build_scene(layout: &TimelineLayout) -> VectorScene {
    let mut scene = VectorScene::new(layout.cols.inner_w, layout.total_h);
    scene = draw_bar_gridlines(scene, layout);
    scene = draw_cache_rail(scene, layout);
    if layout.cols.trends_w > 0. {
        scene = draw_trends_layer(scene, layout);
    }
    scene
}

fn draw_bar_gridlines(mut scene: VectorScene, layout: &TimelineLayout) -> VectorScene {
    let cols = layout.cols;
    let h = layout.total_h;
    for &tick in &layout.ticks {
        let x = cols.bar_x + frac_f32(tick, layout.axis_max) * cols.bar_w;
        let line = VectorPath::new((x, 0.)).line_to((x, h));
        let line = if tick == 0. {
            line.stroke(faded("border-strong", 0.7), 1.)
        } else {
            line.stroke(faded("border", 0.55), 1.).dashed(3., 4.)
        };
        scene = scene.shape(line);
    }
    scene
}

fn draw_cache_rail(mut scene: VectorScene, layout: &TimelineLayout) -> VectorScene {
    let Some(cx) = layout.cols.cache_cx else { return scene };
    let mut warm_start: Option<f32> = None;
    let mut last_y: f32 = TOP_PAD;
    let mut rewrite_dots: Vec<f32> = Vec::new();
    for row in &layout.rows {
        match row.kind {
            RowKind::Gap { expired: true, .. } => {
                if let Some(start) = warm_start.take()
                    && row.y > start
                {
                    scene = scene.shape(
                        VectorPath::new((cx, start))
                            .line_to((cx, row.y))
                            .stroke(faded("success", 0.65), 3.),
                    );
                }
                scene = scene.shape(
                    VectorPath::new((cx, row.y + 3.))
                        .line_to((cx, row.y + row.h - 3.))
                        .stroke(faded("warning", 0.6), 1.5)
                        .dashed(3., 3.),
                );
                last_y = row.y + row.h;
            }
            RowKind::Turn { after_expiry, .. } | RowKind::Request { after_expiry, .. } => {
                if warm_start.is_none() {
                    warm_start = Some(row.y + 4.);
                }
                last_y = row.y + row.h - 4.;
                if after_expiry {
                    rewrite_dots.push(row.cy());
                }
            }
            RowKind::Gap { expired: false, .. } | RowKind::Marker { .. } => {
                if warm_start.is_some() {
                    last_y = row.y + row.h;
                }
            }
        }
    }
    if let Some(start) = warm_start
        && last_y > start
    {
        scene = scene.shape(
            VectorPath::new((cx, start)).line_to((cx, last_y)).stroke(faded("success", 0.65), 3.),
        );
    }
    // Draw cache-rewrite dots on top of the rail so the green line never cuts through them.
    for cy in rewrite_dots {
        scene = scene
            .shape(VectorCircle::new(cx, cy, 4.5).fill("surface"))
            .shape(VectorCircle::new(cx, cy, 3.2).fill("warning"));
    }
    scene
}

fn draw_trends_layer(mut scene: VectorScene, layout: &TimelineLayout) -> VectorScene {
    let cols = layout.cols;
    let h = layout.total_h;
    let sep_x = cols.trends_x - TRENDS_GAP / 2.;
    scene = scene.shape(VectorPath::new((sep_x, 0.)).line_to((sep_x, h)).stroke("border", 1.));

    let plot_w = (cols.plot_x1 - cols.plot_x0).max(1.);
    for step in 0..=4 {
        let x = cols.plot_x0 + plot_w * (step as f32 / 4.);
        let line = VectorPath::new((x, 0.)).line_to((x, h));
        let line = if step == 0 {
            line.stroke(faded("border-strong", 0.65), 1.)
        } else {
            line.stroke(faded("border", 0.45), 1.).dashed(3., 4.)
        };
        scene = scene.shape(line);
    }

    // Layer 2's full-width rows already paint one uniform tint across gaps and
    // selected rows, so only draw the dashed crosshair line in the vector layer.
    if let Some(sel) = layout.selected_point {
        let cy = sel.y + sel.h / 2.;
        scene = scene.shape(
            VectorPath::new((cols.plot_x0, cy))
                .line_to((cols.plot_x1, cy))
                .stroke(faded("accent", 0.35), 1.)
                .dashed(2., 3.),
        );
    }

    if layout.ctx_points.len() == 1 {
        let (px, py) = layout.ctx_points[0];
        scene = scene
            .shape(VectorPath::new((cols.plot_x0, py)).line_to((px, py)).stroke("info", 1.75))
            .shape(VectorCircle::new(px, py, 3.).fill("info"));
    } else if layout.ctx_points.len() > 1 {
        let first_y = layout.ctx_points[0].1;
        let last_y = layout.ctx_points[layout.ctx_points.len() - 1].1;
        let mut area = VectorPath::new((cols.plot_x0, first_y));
        for &(px, py) in &layout.ctx_points {
            area = area.line_to((px, py));
        }
        area = area.line_to((cols.plot_x0, last_y)).close().fill(faded("info", 0.12));
        scene = scene
            .shape(area)
            .shape(VectorPath::polyline(layout.ctx_points.iter().copied()).stroke("info", 1.75));
    }

    if layout.cost_points.len() == 1 {
        let (px, py) = layout.cost_points[0];
        scene = scene
            .shape(VectorPath::new((cols.plot_x0, py)).line_to((px, py)).stroke("accent", 1.75))
            .shape(VectorCircle::new(px, py, 3.).fill("accent"));
    } else if layout.cost_points.len() > 1 {
        scene = scene
            .shape(VectorPath::polyline(layout.cost_points.iter().copied()).stroke("accent", 1.75));
    }

    for &(px, py) in &layout.compaction_dots {
        scene = scene
            .shape(VectorCircle::new(px, py, 4.5).fill(faded("warning", 0.25)))
            .shape(VectorCircle::new(px, py, 2.5).fill("warning"));
    }

    if let Some(sel) = layout.selected_point {
        let cy = sel.y + sel.h / 2.;
        if let Some(tokens) = sel.ctx_tokens
            && layout.ctx_max > 0
        {
            let px = cols.plot_x0 + frac_f32(tokens as f64, layout.ctx_max as f64) * plot_w;
            scene = scene
                .shape(VectorCircle::new(px, cy, 6.).fill(faded("info", 0.25)))
                .shape(VectorCircle::new(px, cy, 3.5).fill("info"));
        }
        if let Some(cost) = sel.cum_cost
            && layout.cost_max > 0.
        {
            let px = cols.plot_x0 + frac_f32(cost, layout.cost_max) * plot_w;
            scene = scene
                .shape(VectorCircle::new(px, cy, 6.).fill(faded("accent", 0.25)))
                .shape(VectorCircle::new(px, cy, 3.5).fill("accent"));
        }
    }
    scene
}

/// Truncate a single-line prompt preview safely at a UTF-8 char boundary.
fn truncate_preview(line: &str, max_chars: usize) -> String {
    match line.char_indices().nth(max_chars) {
        Some((ix, _)) => format!("{}…", line.get(..ix).unwrap_or(line).trim_end()),
        None => line.to_owned(),
    }
}

/// Render the full vertical timeline card: legend bar, sticky column scale
/// header, and scrollable multi-track timeline body.
pub(crate) fn render_card(params: &CardParams<'_>) -> El {
    let usage = params.usage;
    let layout =
        build_layout(usage, params.expanded, params.show_tokens, params.selected, params.inner_w);
    let scene = build_scene(&layout);
    let cols = layout.cols;
    let est = usage.has_estimated_usd();
    let has_sub = !usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.);
    let effective_tokens = params.show_tokens && !usage.none_recorded();

    let mut user_previews: HashMap<u64, (usize, String)> = HashMap::new();
    for (mi, marker) in usage.markers.iter().enumerate() {
        if let (Some(item), MarkerKind::User(body)) = (marker.item, &marker.kind) {
            let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            if !first.is_empty() {
                user_previews.insert(item, (mi, truncate_preview(first, MAX_PREVIEW_CHARS)));
            }
        }
    }

    let card_header = render_card_header(usage, &layout, has_sub, est);
    let col_header = render_column_header(&layout, effective_tokens, est);

    let ctx = RenderCtx {
        usage,
        layout: &layout,
        show_tokens: effective_tokens,
        selected: params.selected,
        picked_marker: params.picked_marker,
        user_previews,
        pane_key: params.pane_key,
        utc_offset: params.utc_offset,
    };

    let row_els: Vec<El> = layout
        .rows
        .iter()
        .map(|row| match row.kind {
            RowKind::Turn { turn_ix, has_sub, expanded, req_count, .. } => {
                render_turn_row(&ctx, row, turn_ix, has_sub, expanded, req_count)
            }
            RowKind::Request { turn_ix, req_ix, req_num, req_total, after_expiry } => {
                render_req_row(&ctx, row, turn_ix, req_ix, req_num, req_total, after_expiry)
            }
            RowKind::Gap { gap_ix, expired } => render_gap_row(&ctx, row, gap_ix, expired),
            RowKind::Marker { marker_ix, display_ms } => {
                render_marker_row(&ctx, row, marker_ix, display_ms)
            }
        })
        .collect();

    let canvas = div()
        .relative()
        .w(cols.inner_w)
        .h(layout.total_h)
        .child(
            div()
                .absolute()
                .left(0.)
                .top(0.)
                .w(cols.inner_w)
                .h(layout.total_h)
                .child(vector(params.scene_name, &scene).size_full()),
        )
        .child(div().relative().w(cols.inner_w).pt(TOP_PAD).flex_col().children(row_els));

    let scroll_body = div()
        .id(format!("timeline-scroll-{}", params.pane_key))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .child(canvas);

    div()
        .flex_1()
        .min_h_0()
        .flex_col()
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .overflow_hidden()
        .child(card_header)
        .child(col_header)
        .child(scroll_body)
}

fn render_card_header(usage: &Usage, layout: &TimelineLayout, has_sub: bool, est: bool) -> El {
    let mut bar_legend =
        div().flex_row().flex_wrap().items_center().gap(10.).text_color("text-faint");
    if usage.none_recorded() {
        bar_legend = bar_legend.child(legend_swatch(PART_COLORS[4], PART_NAMES[4], 8.));
    } else {
        for i in (0..4).filter(|&i| usage.has_cache || i >= 2) {
            bar_legend = bar_legend.child(legend_swatch(PART_COLORS[i], PART_NAMES[i], 8.));
        }
    }
    if has_sub {
        bar_legend = bar_legend.child(legend_swatch(SUB_COLOR, "subagents", 4.));
    }

    let mut curve_legend =
        div().flex_row().flex_wrap().items_center().gap(12.).text_color("text-faint");
    if layout.cols.trends_w > 0. {
        if layout.ctx_max > 0 {
            curve_legend = curve_legend.child(legend_line(
                "info",
                format!("context (peak {})", format_tokens(layout.ctx_max)),
            ));
        }
        if layout.cost_max > 0. {
            curve_legend = curve_legend.child(legend_line(
                "accent",
                format!("cum. cost ({})", display_cost(layout.cost_max, est)),
            ));
        }
    }

    div()
        .flex_none()
        .px(12.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.)
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(12.)
                .child(text("Turn timeline").text_xs().semibold().text_color("text"))
                .child(bar_legend),
        )
        .when(layout.cols.trends_w > 0., |d| d.child(curve_legend))
}

fn legend_swatch(color: &str, label: &str, h: f32) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(4.)
        .child(div().w(8.).h(h).rounded(2.).bg(color.to_owned()))
        .child(text(label.to_owned()).text_size(11.))
}

fn legend_line(color: &str, label: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(5.)
        .child(div().w(12.).h(2.).rounded(1.).bg(color.to_owned()))
        .child(text(label).text_size(11.))
}

fn render_column_header(layout: &TimelineLayout, show_tokens: bool, est: bool) -> El {
    let cols = layout.cols;
    let decimals = dollar_axis_decimals(&layout.ticks);

    let mut tick_els = Vec::new();
    let mut last_right = f32::NEG_INFINITY;
    let last_ix = layout.ticks.len().saturating_sub(1);
    for (i, &tick) in layout.ticks.iter().enumerate() {
        let x = frac_f32(tick, layout.axis_max) * cols.bar_w;
        let label = format_bar_axis_val(tick, show_tokens, decimals);
        if i == 0 {
            tick_els.push(
                div()
                    .absolute()
                    .left(0.)
                    .top(5.)
                    .text_size(10.)
                    .mono()
                    .text_color("text-faint")
                    .nowrap()
                    .child(label),
            );
            last_right = 28.;
        } else if i == last_ix {
            if cols.bar_w - 48. > last_right || layout.ticks.len() <= 2 {
                tick_els.push(
                    div()
                        .absolute()
                        .right(0.)
                        .top(5.)
                        .text_size(10.)
                        .mono()
                        .text_color("text-faint")
                        .nowrap()
                        .child(label),
                );
            }
        } else {
            let half = 28.;
            let left = x - half;
            if left > last_right + 6. && x + half < cols.bar_w - 42. {
                tick_els.push(
                    div()
                        .absolute()
                        .left(left)
                        .top(5.)
                        .w(half * 2.)
                        .text_center()
                        .text_size(10.)
                        .mono()
                        .text_color("text-faint")
                        .nowrap()
                        .child(label),
                );
                last_right = x + half;
            }
        }
    }

    let mut header = div()
        .flex_none()
        .w(cols.inner_w)
        .h(24.)
        .bg(faded("app-bg", 0.35))
        .border_b(1.)
        .border_color("border")
        .flex_row()
        .items_center()
        .pl(PAD_L)
        .pr(PAD_R)
        .child(
            div()
                .w(TIME_W)
                .flex_none()
                .text_right()
                .text_size(10.)
                .mono()
                .text_color("text-faint")
                .child("TIME"),
        )
        .child(div().w(GAP_1).flex_none());

    if cols.cache_cx.is_some() {
        header = header
            .child(
                div()
                    .w(CACHE_W)
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .tooltip("Prompt cache rail: green = warm, amber break = expired")
                    .child(div().w(6.).h(6.).rounded(999.).bg(faded("success", 0.75))),
            )
            .child(div().w(GAP_2).flex_none());
    }

    header = header
        .child(div().relative().w(cols.bar_w).h_full().flex_none().children(tick_els))
        .child(div().w(GAP_3).flex_none())
        .child(
            div()
                .w(VAL_W)
                .flex_none()
                .text_right()
                .text_size(10.)
                .mono()
                .text_color("text-faint")
                .child(if show_tokens { "TOKENS" } else { "COST" }),
        );

    if cols.trends_w > 0. {
        let mut right_peak = div().flex_row().items_center().gap(3.).text_size(10.).mono().nowrap();
        if layout.ctx_max > 0 {
            right_peak = right_peak.child(text(format_tokens(layout.ctx_max)).text_color("info"));
        }
        if layout.ctx_max > 0 && layout.cost_max > 0. {
            right_peak = right_peak.child(text("/").text_color("text-faint"));
        }
        if layout.cost_max > 0. {
            right_peak =
                right_peak.child(text(display_cost(layout.cost_max, est)).text_color("accent"));
        }
        // Seamless vertical divider aligned with `sep_x` in Layer 1.
        let half_gap = TRENDS_GAP / 2.;
        header = header
            .child(div().w(half_gap).flex_none())
            .child(div().w(1.).h_full().flex_none().bg("border"))
            .child(div().w((half_gap - 1.).max(0.)).flex_none())
            .child(
                div()
                    .w(cols.trends_w)
                    .flex_none()
                    .px(6.)
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(text("0").text_size(10.).mono().text_color("text-faint"))
                    .child(right_peak),
            );
    }

    header
}

fn render_turn_row(
    ctx: &RenderCtx<'_>,
    row: &TimelineRow,
    turn_ix: usize,
    has_sub: bool,
    is_expanded: bool,
    req_count: usize,
) -> El {
    let cols = ctx.layout.cols;
    let turn = &ctx.usage.turns[turn_ix];
    let est = turn.is_estimated_usd();
    let p = parts(ctx.usage, BarId { turn: turn_ix, request: None }, ctx.show_tokens);
    let total_val: f64 = p.iter().sum();

    let is_selected = ctx.selected == Some(BarId { turn: turn_ix, request: None });
    let (marker_picked, preview) = match turn.user.and_then(|id| ctx.user_previews.get(&id)) {
        Some((mi, text)) => (ctx.picked_marker == Some(*mi), Some(text.as_str())),
        None => (false, None),
    };
    let highlighted = is_selected || marker_picked;

    let val_str = if ctx.show_tokens {
        let tok = sub_tokens(&turn.main.tokens);
        if tok > 0 { format_tokens_big(tok) } else { "—".into() }
    } else {
        turn.main.cost.or_else(|| turn.cost()).map_or_else(|| "—".into(), |c| display_cost(c, est))
    };

    let rewrite = turn.rewrite();
    let sub_val = sub_value(turn, ctx.show_tokens);
    let sub_label = has_sub.then(|| {
        if ctx.show_tokens {
            format!("sub {}", format_tokens_big(sub_tokens(&turn.sub.tokens)))
        } else {
            turn.sub.cost.map(|c| format!("sub {}", display_cost(c, est))).unwrap_or_else(|| {
                format!("sub {}", format_tokens_big(sub_tokens(&turn.sub.tokens)))
            })
        }
    });

    // Reserve a fixed 10px leading slot so `#1`, `#14`, `#21` align vertically across every row.
    let leading = if req_count > 1 {
        icon(if is_expanded { "chevron-down" } else { "chevron-right" })
            .size(10.)
            .text_color(if is_expanded { "accent" } else { "text-faint" })
    } else if preview.is_some() {
        icon("message").size(10.).text_color("text-faint")
    } else {
        div().w(10.).h(10.).flex_none()
    };

    let mut meta = div().h(15.).flex_row().items_center().gap(5.).min_w_0().child(leading).child(
        text(format!("#{}", turn_ix + 1)).text_size(10.5).mono().text_color(if highlighted {
            "accent"
        } else {
            "text-faint"
        }),
    );
    if let Some(prev) = preview {
        meta = meta.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(11.)
                .text_color(if highlighted { "text" } else { "text-muted" })
                .child(prev.to_owned()),
        );
    } else if let Some(model) = turn.models.first() {
        meta = meta.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(10.5)
                .mono()
                .text_color("text-faint")
                .child(format_model_name(model)),
        );
    } else {
        meta = meta.child(div().flex_1());
    }

    if turn.item.is_none() {
        meta = meta.child(
            div()
                .flex_none()
                .px(4.)
                .py(0.5)
                .rounded(3.)
                .bg(faded("accent", 0.18))
                .text_size(9.5)
                .medium()
                .text_color("accent")
                .child("running"),
        );
    }
    if let Some(rw) = rewrite {
        meta = meta.child(
            div()
                .flex_none()
                .px(4.)
                .py(0.5)
                .rounded(3.)
                .bg(faded("warning", 0.16))
                .text_size(9.5)
                .mono()
                .medium()
                .text_color("warning")
                .tooltip(format!("Cache expired: rewriting it cost {}", display_cost(rw, est)))
                .child(format!("↻ {}", display_cost(rw, est))),
        );
    }
    if let Some(sl) = sub_label {
        meta = meta.child(
            div()
                .flex_none()
                .px(4.)
                .py(0.5)
                .rounded(3.)
                .bg(faded("text-faint", 0.12))
                .text_size(9.5)
                .mono()
                .text_color("text-muted")
                .child(sl),
        );
    }
    if req_count > 1 {
        meta = meta.child(
            text(format!("{req_count}r"))
                .flex_none()
                .text_size(10.)
                .mono()
                .text_color("text-faint"),
        );
    } else if req_count == 0 {
        let dur_ms = turn.end_ms.saturating_sub(turn.start_ms);
        if dur_ms >= 60_000 {
            let dur = model::duration(dur_ms);
            meta = meta.child(
                div()
                    .flex_none()
                    .text_size(10.)
                    .mono()
                    .text_color("text-faint")
                    .tooltip(format!("Turn duration: {dur}"))
                    .child(dur),
            );
        }
    }

    let bar_w_px = if total_val > 0. && ctx.layout.axis_max > 0. {
        (frac_f32(total_val, ctx.layout.axis_max) * cols.bar_w).clamp(3., cols.bar_w)
    } else {
        0.
    };
    let bar = stacked_horizontal_bar(&p, total_val, bar_w_px, 10., 3.);

    let mut bar_col = div()
        .w(cols.bar_w)
        .flex_none()
        .flex_col()
        .justify_center()
        .gap(3.)
        .child(meta)
        .child(div().w_full().h(10.).flex_row().items_center().child(bar));

    if has_sub && sub_val > 0. && ctx.layout.axis_max > 0. {
        let sub_w_px = (frac_f32(sub_val, ctx.layout.axis_max) * cols.bar_w).clamp(3., cols.bar_w);
        bar_col = bar_col.child(
            div()
                .w_full()
                .h(4.)
                .flex_row()
                .items_center()
                .child(div().w(sub_w_px).h(4.).rounded(2.).bg(SUB_COLOR).opacity(0.85)),
        );
    }

    let mut el = div()
        .id(turn_node_id(ctx.pane_key, turn_ix))
        .relative()
        .w(cols.inner_w)
        .h(row.h)
        .flex_none()
        .flex_row()
        .items_center()
        .pl(PAD_L)
        .pr(PAD_R)
        .cursor_pointer()
        .when(highlighted, |d| d.bg(faded("accent", 0.13)))
        .when(!highlighted && is_expanded, |d| d.bg(faded("surface-raised", 0.4)))
        .hover(|s| s.bg(faded("surface-hover", 0.7)))
        .tooltip(bar_tip(ctx.usage, BarId { turn: turn_ix, request: None }))
        .on_click(action("bar", format!("{turn_ix}|-")))
        .when(highlighted, |d| {
            d.child(div().absolute().left(0.).top(2.).w(2.5).h(row.h - 4.).rounded(1.).bg("accent"))
        })
        .child(
            div()
                .w(TIME_W)
                .flex_none()
                .text_right()
                .text_size(10.5)
                .mono()
                .text_color(if highlighted { "text" } else { "text-faint" })
                .child(clock(turn.start_ms, ctx.utc_offset)),
        )
        .child(div().w(GAP_1).flex_none());

    if cols.cache_cx.is_some() {
        el = el.child(div().w(CACHE_W + GAP_2).flex_none());
    }

    el = el.child(bar_col).child(div().w(GAP_3).flex_none()).child(
        div()
            .w(VAL_W)
            .flex_none()
            .text_right()
            .text_size(11.5)
            .mono()
            .medium()
            .text_color(if highlighted { "text" } else { "text-muted" })
            .nowrap()
            .child(val_str),
    );

    if cols.trends_w > 0. {
        el = el.child(div().w(TRENDS_GAP + cols.trends_w).flex_none());
    }
    el
}

fn render_req_row(
    ctx: &RenderCtx<'_>,
    row: &TimelineRow,
    turn_ix: usize,
    req_ix: usize,
    req_num: usize,
    req_total: usize,
    after_expiry: bool,
) -> El {
    let cols = ctx.layout.cols;
    let req = &ctx.usage.turns[turn_ix].requests[req_ix];
    let est = req.rate.is_some();
    let p = parts(ctx.usage, BarId { turn: turn_ix, request: Some(req_ix) }, ctx.show_tokens);
    let total_val: f64 = p.iter().sum();
    let is_selected = ctx.selected == Some(BarId { turn: turn_ix, request: Some(req_ix) });

    let val_str = if ctx.show_tokens {
        let tok = sub_tokens(&req.tokens);
        if tok > 0 { format_tokens_big(tok) } else { "—".into() }
    } else {
        req.cost().map_or_else(|| "—".into(), |c| display_cost(c, est))
    };

    let bar_w_px = if total_val > 0. && ctx.layout.axis_max > 0. {
        (frac_f32(total_val, ctx.layout.axis_max) * cols.bar_w).clamp(3., cols.bar_w)
    } else {
        0.
    };
    let bar = stacked_horizontal_bar(&p, total_val, bar_w_px, 6., 2.);
    let branch = if req_num == req_total { "└" } else { "├" };
    let ctx_tok = req.tokens.context();
    let room_for_tag = cols.bar_w - bar_w_px >= 64.;

    let mut bar_row = div().w(cols.bar_w).flex_none().flex_row().items_center().gap(6.).child(bar);
    if after_expiry && cols.bar_w - bar_w_px >= 20. {
        bar_row = bar_row.child(text("↻").text_size(10.).text_color("warning"));
    }
    if ctx_tok > 0 && room_for_tag {
        bar_row = bar_row.child(
            text(format!("{} ctx", format_tokens(ctx_tok)))
                .text_size(9.5)
                .mono()
                .text_color("text-faint")
                .nowrap(),
        );
    }

    let mut el = div()
        .id(req_node_id(ctx.pane_key, turn_ix, req_ix))
        .relative()
        .w(cols.inner_w)
        .h(row.h)
        .flex_none()
        .flex_row()
        .items_center()
        .pl(PAD_L)
        .pr(PAD_R)
        .cursor_pointer()
        .when(is_selected, |d| d.bg(faded("accent", 0.15)))
        .when(!is_selected, |d| d.bg(faded("surface-raised", 0.35)))
        .hover(|s| s.bg(faded("surface-hover", 0.7)))
        .tooltip(format!(
            "{} · {}",
            clock(req.at_ms, ctx.utc_offset),
            bar_tip(ctx.usage, BarId { turn: turn_ix, request: Some(req_ix) })
        ))
        .on_click(action("bar", format!("{turn_ix}|{req_ix}")))
        .child(div().absolute().left(0.).top(0.).w(2.).h(row.h).bg(if is_selected {
            "accent"
        } else {
            "border-strong"
        }))
        .child(
            div()
                .w(TIME_W)
                .flex_none()
                .text_right()
                .text_size(10.)
                .mono()
                .text_color(if is_selected { "accent" } else { "text-faint" })
                .child(format!("{branch} r{req_num}")),
        )
        .child(div().w(GAP_1).flex_none());

    if cols.cache_cx.is_some() {
        el = el.child(div().w(CACHE_W + GAP_2).flex_none());
    }

    el = el.child(bar_row).child(div().w(GAP_3).flex_none()).child(
        div()
            .w(VAL_W)
            .flex_none()
            .text_right()
            .text_size(10.5)
            .mono()
            .text_color(if is_selected { "text" } else { "text-faint" })
            .nowrap()
            .child(val_str),
    );

    if cols.trends_w > 0. {
        el = el.child(div().w(TRENDS_GAP + cols.trends_w).flex_none());
    }
    el
}

fn render_gap_row(ctx: &RenderCtx<'_>, row: &TimelineRow, gap_ix: usize, expired: bool) -> El {
    let cols = ctx.layout.cols;
    let gap = &ctx.usage.gaps[gap_ix];
    let label = format!("≈ {}", gap.label());
    let tip = format!(
        "{} – {} · {}",
        clock(gap.from_ms, ctx.utc_offset),
        clock(gap.to_ms, ctx.utc_offset),
        gap.label()
    );
    let band_w = cols.bar_w + GAP_3 + VAL_W;
    let line_color = if expired { faded("warning", 0.35) } else { faded("border", 0.8) };

    let pill = div()
        .flex_none()
        .px(8.)
        .py(1.5)
        .rounded(999.)
        .border_1()
        .text_size(10.5)
        .mono()
        .nowrap()
        .when(expired, |d| {
            d.bg(faded("warning", 0.14))
                .border_color(faded("warning", 0.38))
                .medium()
                .text_color("warning")
        })
        .when(!expired, |d| d.bg("surface").border_color("border").text_color("text-faint"))
        .child(label);

    let mut el = div()
        .w(cols.inner_w)
        .h(row.h)
        .flex_none()
        .flex_row()
        .items_center()
        .pl(PAD_L)
        .pr(PAD_R)
        .when(expired, |d| d.bg(faded("warning", 0.07)))
        .when(!expired, |d| d.bg(faded("text-faint", 0.035)))
        .tooltip(tip)
        .child(
            div()
                .w(TIME_W)
                .flex_none()
                .text_right()
                .text_size(10.)
                .text_color(if expired { "warning" } else { "text-faint" })
                .opacity(0.6)
                .child("⋮"),
        )
        .child(div().w(GAP_1).flex_none());

    if cols.cache_cx.is_some() {
        el = el.child(div().w(CACHE_W + GAP_2).flex_none());
    }

    el = el.child(
        div()
            .w(band_w)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(div().w(14.).h(1.).flex_none().bg(line_color.clone()))
            .child(pill)
            .child(div().flex_1().h(1.).bg(line_color)),
    );

    if cols.trends_w > 0. {
        el = el.child(div().w(TRENDS_GAP + cols.trends_w).flex_none());
    }
    el
}

fn render_marker_row(
    ctx: &RenderCtx<'_>,
    row: &TimelineRow,
    marker_ix: usize,
    display_ms: u64,
) -> El {
    let cols = ctx.layout.cols;
    let marker = &ctx.usage.markers[marker_ix];
    let is_picked = ctx.picked_marker == Some(marker_ix);
    let band_w = cols.bar_w + GAP_3 + VAL_W;

    let (icon_name, accent, title, detail, extra_badge, tip) = match &marker.kind {
        MarkerKind::Compaction { before, after } => {
            let (det, drop_badge, tip) = match (before, after) {
                (Some(b), Some(a)) => {
                    let drop = (*b > *a && *b > 0)
                        .then(|| format!("−{:.0}%", (1. - *a as f64 / *b as f64) * 100.));
                    let s = format!("{} → {}", format_tokens(*b), format_tokens(*a));
                    (s.clone(), drop, format!("Compacted: {s}"))
                }
                _ => (String::new(), None, "Compacted".into()),
            };
            ("archive", "warning", "Compacted", det, drop_badge, tip)
        }
        MarkerKind::ModelSwitch { from, to } => (
            "sparkle",
            "info",
            "Model",
            format!("{} → {}", format_model_name(from), format_model_name(to)),
            None,
            format!("Model switched: {from} → {to}"),
        ),
        MarkerKind::User(_) => return div().h(0.),
    };

    let pill = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(2.)
        .rounded(5.)
        .border_1()
        .bg(faded(accent, if is_picked { 0.22 } else { 0.11 }))
        .border_color(faded(accent, if is_picked { 0.55 } else { 0.3 }))
        .child(icon(icon_name).size(11.).text_color(accent))
        .child(text(title).text_size(10.5).medium().text_color(accent))
        .when(!detail.is_empty(), |d| {
            d.child(text(detail).text_size(10.5).mono().text_color("text").truncate())
        })
        .when_some(extra_badge, |d, badge| {
            d.child(text(badge).text_size(10.).mono().text_color(accent).nowrap())
        });

    let mut el = div()
        .id(marker_node_id(ctx.pane_key, marker_ix))
        .relative()
        .w(cols.inner_w)
        .h(row.h)
        .flex_none()
        .flex_row()
        .items_center()
        .pl(PAD_L)
        .pr(PAD_R)
        .cursor_pointer()
        .when(is_picked, |d| d.bg(faded(accent, 0.10)))
        .hover(|s| s.bg(faded("surface-hover", 0.6)))
        .tooltip(tip)
        .on_click(action("marker", marker_ix))
        .when(is_picked, |d| {
            d.child(div().absolute().left(0.).top(2.).w(2.5).h(row.h - 4.).rounded(1.).bg(accent))
        })
        .child(
            div()
                .w(TIME_W)
                .flex_none()
                .text_right()
                .text_size(10.5)
                .mono()
                .text_color(if is_picked { accent } else { "text-faint" })
                .child(clock(display_ms, ctx.utc_offset)),
        )
        .child(div().w(GAP_1).flex_none());

    if cols.cache_cx.is_some() {
        el = el.child(div().w(CACHE_W + GAP_2).flex_none());
    }

    el = el.child(
        div()
            .w(band_w)
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(pill)
            .child(div().flex_1().h(1.).bg(faded(accent, 0.25))),
    );

    if cols.trends_w > 0. {
        el = el.child(div().w(TRENDS_GAP + cols.trends_w).flex_none());
    }
    el
}

fn stacked_horizontal_bar(
    parts: &[f64; 5],
    total: f64,
    width_px: f32,
    height_px: f32,
    radius: f32,
) -> El {
    if total <= 0. || width_px <= 0. {
        return div().w(0.).h(height_px);
    }
    div().w(width_px).h(height_px).rounded(radius).overflow_hidden().flex_row().children(
        (0..5)
            .filter(|&i| parts[i] > 0.)
            .map(|i| div().h_full().grow(frac_f32(parts[i], total)).bg(PART_COLORS[i])),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixture, input_from, model};

    fn fixture_usage() -> Usage {
        let (raw, users) = fixture::build(1_700_000_000_000);
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = input_from("fixture", "hal.claude", false, &raw, &turn_log, &[], users);
        model::build(&input)
    }

    #[test]
    fn columns_adapt_across_wide_medium_and_narrow_widths() {
        let wide = Columns::compute(900., true, true);
        assert_eq!(wide.trends_w, TRENDS_W_WIDE);
        assert!(wide.cache_cx.is_some());
        assert!(wide.bar_w > 400.);

        let med = Columns::compute(580., true, true);
        assert_eq!(med.trends_w, TRENDS_W_MED);
        assert!(med.bar_w > 200.);

        let narrow = Columns::compute(420., true, true);
        assert_eq!(narrow.trends_w, 0.);
        assert!(narrow.bar_w > 200.);

        let no_cache = Columns::compute(900., false, false);
        assert!(no_cache.cache_cx.is_none());
        assert_eq!(no_cache.trends_w, 0.);
        assert!(no_cache.bar_w > wide.bar_w);
    }

    #[test]
    fn fixture_orders_gap_compaction_and_model_switch_before_their_turns() {
        let usage = fixture_usage();
        let layout = build_layout(&usage, &HashSet::new(), false, None, 880.);

        let kinds: Vec<&'static str> = layout
            .rows
            .iter()
            .map(|r| match r.kind {
                RowKind::Turn { .. } => "turn",
                RowKind::Request { .. } => "req",
                RowKind::Gap { expired: true, .. } => "gap-expired",
                RowKind::Gap { expired: false, .. } => "gap",
                RowKind::Marker { marker_ix, .. } => match usage.markers[marker_ix].kind {
                    MarkerKind::Compaction { .. } => "compact",
                    MarkerKind::ModelSwitch { .. } => "model",
                    MarkerKind::User(_) => "user",
                },
            })
            .collect();

        assert_eq!(
            kinds,
            vec!["turn", "turn", "turn", "gap-expired", "turn", "compact", "turn", "model", "turn"]
        );
    }

    #[test]
    fn rows_never_overlap_vertically_and_expand_inserts_requests_inline() {
        let usage = fixture_usage();
        let mut expanded = HashSet::new();
        expanded.insert(2);
        let layout =
            build_layout(&usage, &expanded, false, Some(BarId { turn: 2, request: Some(0) }), 880.);

        let req_rows = layout
            .rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Request { turn_ix: 2, .. }))
            .count();
        assert_eq!(req_rows, 10);

        for pair in layout.rows.windows(2) {
            assert!(
                (pair[0].y + pair[0].h - pair[1].y).abs() < 1e-4,
                "rows must stack seamlessly without overlap or stray gaps"
            );
        }
        assert!(layout.total_h > layout.rows.last().unwrap().y + layout.rows.last().unwrap().h);
        assert!(layout.selected_point.is_some());
    }

    #[test]
    fn cumulative_cost_curve_is_monotonically_non_decreasing_in_x_and_y() {
        let usage = fixture_usage();
        let layout = build_layout(&usage, &HashSet::new(), false, None, 880.);
        assert!(layout.cost_points.len() >= 6);
        for pair in layout.cost_points.windows(2) {
            assert!(pair[1].0 >= pair[0].0 - 1e-4, "cumulative cost x must not decrease");
            assert!(pair[1].1 >= pair[0].1 - 1e-4, "timeline y must increase downward");
        }
    }

    #[test]
    fn context_curve_drops_on_compaction_and_scene_builds_cleanly() {
        let usage = fixture_usage();
        let layout = build_layout(
            &usage,
            &HashSet::new(),
            false,
            Some(BarId { turn: 3, request: None }),
            880.,
        );
        assert!(layout.ctx_max > 0);
        assert!(!layout.compaction_dots.is_empty());
        let scene = build_scene(&layout);
        assert_eq!(scene.width, layout.cols.inner_w);
        assert_eq!(scene.height, layout.total_h);
        assert!(!scene.shapes.is_empty());
    }

    #[test]
    fn axis_ticks_use_consistent_dollar_precision() {
        let ticks_half = [0., 0.5, 1.0, 1.5];
        let dec = dollar_axis_decimals(&ticks_half);
        assert_eq!(dec, 2);
        let formatted: Vec<String> =
            ticks_half.iter().map(|&v| format_bar_axis_val(v, false, dec)).collect();
        assert_eq!(formatted, vec!["$0", "$0.50", "$1.00", "$1.50"]);

        let ticks_int = [0., 1., 2., 3.];
        assert_eq!(dollar_axis_decimals(&ticks_int), 0);
        assert_eq!(format_bar_axis_val(2.0, false, 0), "$2");

        let ticks_tiny = [0., 0.002, 0.004];
        assert_eq!(dollar_axis_decimals(&ticks_tiny), 3);
        assert_eq!(format_bar_axis_val(0.002, false, 3), "$0.002");

        assert_eq!(format_bar_axis_val(1_500_000., true, 0), "1.5M");
    }

    /// A `/compact` sent in the same second a turn ended is drawn after
    /// that turn, whether its one request came at its end or before.
    #[test]
    fn a_same_second_compaction_is_drawn_after_the_turn_before_it() {
        let tokens = model::Tokens { input: 10, output: 10, read: 1000, w5m: 0, w1h: 0 };
        let req = |at_ms: u64| model::RequestIn {
            turn_id: None,
            item: Some(at_ms * 10),
            at_ms,
            model: "opus".into(),
            subagent: None,
            tokens,
        };
        let user = |item: u64, at_ms: u64, compact: bool| model::UserIn {
            item,
            at_ms,
            text: "hi".into(),
            compact: compact.then_some((Some(1000), Some(100))),
        };
        for first in [12_300, 12_800] {
            let input = model::Input {
                requests: vec![req(first), req(14_000)],
                turns: vec![
                    model::TurnIn { item: 128_005, at_ms: Some(12_800), ..Default::default() },
                    model::TurnIn { item: 150_005, at_ms: Some(15_000), ..Default::default() },
                ],
                users: vec![
                    user(1, 12_000, false),
                    user(128_006, 12_000, true),
                    user(128_007, 13_000, false),
                ],
                ..Default::default()
            };
            let usage = model::build(&input);
            let order: Vec<String> = order_entries(&usage)
                .into_iter()
                .map(|e| match e {
                    Entry::Turn(ti) => format!("turn{ti}"),
                    Entry::Gap(_) => "gap".into(),
                    Entry::Marker { .. } => "compact".into(),
                })
                .collect();
            assert_eq!(order, ["turn0", "compact", "turn1"], "first request at {first}");
        }
    }

    #[test]
    fn single_turn_thread_builds_scene_without_panicking() {
        let mut usage = Usage::default();
        usage.turns.push(model::Turn {
            item: Some(1),
            user: None,
            start_ms: 1_000_000,
            end_ms: 1_005_000,
            main: model::Split {
                tokens: model::Tokens { input: 500, output: 100, read: 0, w5m: 0, w1h: 0 },
                cost: Some(0.01),
                saved: None,
            },
            recorded: true,
            ..model::Turn::default()
        });
        let layout = build_layout(&usage, &HashSet::new(), false, None, 600.);
        assert_eq!(layout.rows.len(), 1);
        let scene = build_scene(&layout);
        assert!(!scene.shapes.is_empty());
    }

    #[test]
    fn many_idle_gaps_each_get_their_own_row_without_overlap() {
        let t0 = 1_700_000_000_000u64;
        let mut usage = Usage::default();
        for i in 0..26u64 {
            let start = t0 + i * 10 * 60_000;
            usage.turns.push(model::Turn {
                item: Some(i + 1),
                start_ms: start,
                end_ms: start + 60_000,
                main: model::Split {
                    tokens: model::Tokens { input: 100, output: 50, read: 0, w5m: 0, w1h: 0 },
                    cost: Some(0.05),
                    saved: None,
                },
                recorded: true,
                ..model::Turn::default()
            });
            if i < 25 {
                usage.gaps.push(model::Gap {
                    from_ms: start + 60_000,
                    to_ms: start + 10 * 60_000,
                    expired: i % 5 == 0,
                });
            }
        }
        let layout = build_layout(&usage, &HashSet::new(), false, None, 720.);
        let gap_rows = layout.rows.iter().filter(|r| matches!(r.kind, RowKind::Gap { .. })).count();
        assert_eq!(gap_rows, 25);
        for pair in layout.rows.windows(2) {
            assert!(pair[1].y >= pair[0].y + pair[0].h - 1e-4);
        }
    }

    #[test]
    fn anchored_marker_keeps_displayed_timestamps_monotonic() {
        let (raw, users) = fixture::build_long(1_700_000_000_000);
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = input_from("long", "hal.claude", false, &raw, &turn_log, &[], users);
        let usage = model::build(&input);
        let layout = build_layout(&usage, &HashSet::new(), false, None, 880.);
        let mut prev_ms = 0u64;
        for row in &layout.rows {
            let ms = match row.kind {
                RowKind::Turn { turn_ix, .. } => usage.turns[turn_ix].start_ms,
                RowKind::Marker { display_ms, .. } => display_ms,
                RowKind::Gap { .. } | RowKind::Request { .. } => continue,
            };
            assert!(ms >= prev_ms, "displayed timestamps must not move backward");
            prev_ms = ms;
        }
    }

    #[test]
    fn expanded_turn_with_subagents_reconciles_curve_and_inspector() {
        let usage = fixture_usage();
        // Turn 2 (index 1) has 3 main requests and 3 subagent requests.
        let last_main_ri = usage.turns[1].main_requests().last().unwrap().0;
        let sel = BarId { turn: 1, request: Some(last_main_ri) };
        let mut expanded = HashSet::new();
        expanded.insert(1);

        let layout = build_layout(&usage, &expanded, false, Some(sel), 880.);
        let sp = layout.selected_point.expect("selected request point");
        let (_, inspector_cum) = bar_trend_values(&usage, sel);
        let expected_cum: f64 = usage.turns[..=1].iter().filter_map(model::Turn::cost).sum();

        assert!(
            (sp.cum_cost.unwrap() - expected_cum).abs() < 1e-9,
            "curve point must include turn subagent cost on the final main request"
        );
        assert!(
            (inspector_cum.unwrap() - sp.cum_cost.unwrap()).abs() < 1e-9,
            "inspector cumulative cost must match plotted curve dot"
        );

        // Selecting an expanded turn's header row omits detached curve dots.
        let hdr =
            build_layout(&usage, &expanded, false, Some(BarId { turn: 1, request: None }), 880.);
        let hsp = hdr.selected_point.expect("expanded header highlight");
        assert_eq!(hsp.ctx_tokens, None);
        assert_eq!(hsp.cum_cost, None);
    }

    #[test]
    fn minimum_width_with_cache_never_overflows_inner_width() {
        let cols = Columns::compute(260., true, false);
        let total = PAD_L + TIME_W + GAP_1 + CACHE_W + GAP_2 + cols.bar_w + GAP_3 + VAL_W + PAD_R;
        assert!(total <= cols.inner_w + 1e-3, "total {total} exceeded inner_w {}", cols.inner_w);
    }

    #[test]
    fn turn_summary_only_provider_omits_cache_rail_and_trailing_gaps() {
        let mut usage = Usage { has_cache: true, ..Usage::default() };
        usage.turns.push(model::Turn {
            item: Some(1),
            user: Some(1),
            start_ms: 1_000_000,
            end_ms: 1_000_000 + 39 * 60_000,
            main: model::Split {
                tokens: model::Tokens {
                    input: 50_000,
                    output: 10_000,
                    read: 1_000_000,
                    w5m: 0,
                    w1h: 0,
                },
                cost: Some(9.63),
                saved: Some(4.0),
            },
            recorded: true,
            ..model::Turn::default()
        });
        // Even if a stray gap inside the turn existed, timeline must not emit it below the last turn.
        usage.gaps.push(model::Gap {
            from_ms: 1_000_000,
            to_ms: 1_000_000 + 39 * 60_000,
            expired: false,
        });
        let layout = build_layout(&usage, &HashSet::new(), false, None, 800.);
        assert!(layout.cols.cache_cx.is_none(), "no cache rail without cache spell data");
        assert_eq!(layout.rows.len(), 1, "no dangling gap row after the final turn");
    }
}
