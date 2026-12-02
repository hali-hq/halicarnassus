//! The Token usage pane: a thread's turns on a real-time axis, with long
//! idle gaps squeezed into markers.
//!
//! What a pane shows is in its reference (`hal.usage:<id>`, see
//! [`Source`]), so the layout keeps it across restarts: a thread, or
//! `follow` (the thread you're in, as it changes). The header's menu
//! switches between them (`hal.layouts`' `show-instead`).
//!
//! From top to bottom: totals (main agent, then subagents), markers (user
//! messages, compactions, model switches), one bar per turn (or per request
//! of an expanded turn) stacked by cost or tokens, the cache's warm and
//! cold spells, the subagents' lane, the context and cumulative-cost lines
//! (a vector scene), the time axis and the selected bar's details.
//!
//! Only what's in the visible window is laid out; the window moves with
//! the selection, zoom and the pan buttons and keys.

use std::collections::HashSet;

use hal_sdk::{
    util::{format_cost, format_tokens},
    workspace, *,
};

use crate::{
    KIND, LAYOUTS, PANE_TITLE, UsagePlugin, display_cost, display_signed_cost, key_label,
    model::{self, Axis, Bar, BarId, MarkerKind, Scale, Tokens, Usage},
    overview::OverviewState,
    sub_tokens,
};

const LAUNCHER: &str = "new";
pub(crate) const OVERVIEW: &str = "overview";
pub(crate) const FOLLOW: &str = "follow";
pub(crate) const ALLOWANCE: &str = "allowance";

/// Row heights (px).
const MARK_H: f32 = 18.;
const BARS_H: f32 = 130.;
const BAND_H: f32 = 8.;
const LANE_H: f32 = 18.;
const LINES_H: f32 = 56.;
/// The lines' legend, above them.
const LEGEND_H: f32 = 14.;
const AXIS_H: f32 = 16.;
/// The narrowest and widest bar (px): a long turn's bar ends where it did.
const MIN_BAR: f64 = 3.;
const MAX_BAR: f64 = 36.;
/// Room left at the ends of the axis (px).
const PAD: f64 = 6.;
/// How far apart time labels are (px).
const TICK_PX: f64 = 120.;
/// How far each zoom step goes.
const ZOOM: f64 = 1.5;
/// The closest zoom: px per second of activity.
const MAX_PPS: f64 = 200.;
/// Threads listed in the menu.
const MENU_THREADS: usize = 15;
/// Colors of the stacked parts: read, written, uncached input, output,
/// and a cost with no tokens to split it by.
pub(crate) const PART_COLORS: [&str; 5] = ["success", "warning", "info", "accent", "text-faint"];
/// The subagents' lane.
const SUB_COLOR: &str = "text-muted";
pub(crate) const PART_NAMES: [&str; 5] =
    ["cache read", "cache written", "uncached input", "output", "cost"];

/// What a pane shows, as its reference's id says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// `new`: the launcher, which opens the cross-thread overview once drawn.
    #[default]
    Launcher,
    /// `overview`: cross-thread cost, tokens and charts across all threads.
    Overview,
    /// `allowance`: provider rate-limit windows and reset credits.
    Allowance,
    /// `follow`: the thread you're in, as it changes.
    Follow,
    /// `<thread id>`.
    Thread(String),
}

impl Source {
    pub fn parse(id: &str) -> Source {
        match id {
            "" | LAUNCHER => Source::Launcher,
            OVERVIEW => Source::Overview,
            ALLOWANCE => Source::Allowance,
            FOLLOW => Source::Follow,
            thread => Source::Thread(thread.to_owned()),
        }
    }

    pub fn id(&self) -> String {
        match self {
            Source::Launcher => LAUNCHER.to_owned(),
            Source::Overview => OVERVIEW.to_owned(),
            Source::Allowance => ALLOWANCE.to_owned(),
            Source::Follow => FOLLOW.to_owned(),
            Source::Thread(thread) => thread.clone(),
        }
    }

    pub fn reference(&self) -> String {
        Ref::new(KIND, self.id()).as_string()
    }

    pub fn of(view: &ViewInfo) -> Source {
        Ref::of(view).and_then(|r| r.id_of(KIND).map(Source::parse)).unwrap_or_default()
    }

    /// The thread it shows now.
    pub fn thread(&self) -> Option<String> {
        match self {
            Source::Thread(thread) => Some(thread.clone()),
            Source::Follow => followed(),
            Source::Overview | Source::Allowance | Source::Launcher => None,
        }
    }
}

/// Top-level tab active in the desktop Usage pane header.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeTab {
    Overview,
    Thread,
    Allowance,
}

/// Segmented `Overview | Thread | Allowance` switcher shared across the
/// desktop Usage pane headers.
pub(crate) fn mode_tabs(active: ModeTab) -> El {
    let tab = |label: &str, target: &str, on: bool| {
        div()
            .px(8.)
            .py(2.)
            .rounded(5.)
            .when(on, |d| d.bg("surface-hover").text_color("text").medium())
            .when(!on, |d| {
                d.cursor_pointer()
                    .hover(|s| s.text_color("text"))
                    .on_click(action("source", target))
            })
            .child(label.to_owned())
    };
    div()
        .flex_none()
        .flex_row()
        .text_xs()
        .text_color("text-muted")
        .p(2.)
        .rounded(6.)
        .border_1()
        .border_color("border")
        .child(tab("Overview", OVERVIEW, active == ModeTab::Overview))
        .child(tab("Thread", FOLLOW, active == ModeTab::Thread))
        .child(tab("Allowance", ALLOWANCE, active == ModeTab::Allowance))
}

/// Pure core of [`followed`]: only a workspace's own thread (never leaking
/// another workspace's active thread for `Here::Project` or `Here::Nothing`).
fn followed_in(here: &workspace::Here) -> Option<String> {
    here.thread().map(str::to_owned)
}

/// The thread you're in: the one the workspace on screen shows.
pub fn followed() -> Option<String> {
    followed_in(&workspace::here().or_active_thread())
}

/// A pane's own state (keyed by layout slot via `Panes`), so two panes never
/// share zoom, scroll, selection, expanded turns or units, and workspace
/// switches don't reset them.
#[derive(Default)]
pub struct PaneView {
    /// What it was drawn for last (its reference).
    reference: String,
    pub(crate) source: Source,
    /// The launcher asked to open the overview (once per view).
    launched: bool,
    /// The thread drawn last: another one starts over.
    thread: Option<String>,
    /// Bars in tokens rather than dollars for this pane.
    pub tokens: bool,
    /// The header's menu is open, and the row its highlight is on.
    pub menu: bool,
    menu_at: usize,
    /// State for the cross-thread overview (`Source::Overview`).
    pub(crate) overview: OverviewState,
    /// The marker picked with the marker keys (an index into the usage's
    /// markers); picking a bar drops it.
    marker: Option<usize>,
    /// Pixels per active second; none to fit the whole thread.
    pps: Option<f64>,
    /// How far the window is scrolled (px).
    offset: f64,
    selected: Option<BarId>,
    expanded: HashSet<usize>,
    /// The chart's width, as last drawn.
    width: f64,
    /// Bumped whenever `expanded` changes.
    expanded_rev: u64,
    /// The chart as last built, and what it was built from: a thread
    /// streaming renders the pane often with nothing new to show.
    pub(crate) chart: Option<(ChartKey, El)>,
    /// The host vector scene name currently uploaded for this pane (may differ
    /// from `scene_name(slot)` if first built while interim as `view-<id>`).
    pub(crate) scene: Option<String>,
}

/// What a pane's chart depends on: the data's version, dollars or tokens,
/// width, zoom, scroll, selection, the picked marker, what's expanded and
/// the time zone (its labels).
pub(crate) type ChartKey =
    (u64, bool, u64, Option<u64>, u64, Option<BarId>, Option<usize>, u64, i32);

/// The vector scene of pane `key`'s lines.
pub fn scene_name(key: &str) -> String {
    format!("lines-{key}")
}

/// A row of the thread menu.
pub(crate) struct MenuEntry {
    label: String,
    hint: String,
    to: Source,
    checked: bool,
    tip: Option<String>,
}

impl PaneView {
    /// The scale drawn at: zoomed, or fitting the whole thread.
    fn scale(&self, axis: &Axis) -> Scale {
        self.pps.map_or_else(|| axis.fit(self.width - 2. * PAD), |pps| axis.at(pps))
    }

    /// Keep the scroll inside the axis.
    fn clamp(&mut self, axis: &Axis) {
        if self.pps.is_none() {
            self.offset = 0.;
            return;
        }
        let max = (axis.width(self.scale(axis)) + 2. * PAD - self.width).max(0.);
        self.offset = self.offset.clamp(0., max);
    }

    /// The bars as shown now.
    fn bars(&self, usage: &Usage) -> Vec<Bar> {
        model::bars(usage, &|t| self.expanded.contains(&t))
    }

    /// Pick the next (or previous) marker: from the one picked, else from
    /// the selected bar's time.
    fn step_marker(&mut self, usage: &Usage, axis: &Axis, bars: &[Bar], forward: bool) {
        let n = usage.markers.len();
        if n == 0 {
            return;
        }
        let from = self.marker.or_else(|| {
            let bar = self.selected.and_then(|s| bars.iter().find(|b| b.id == s))?;
            let after = usage.markers.partition_point(|m| m.at_ms <= bar.to_ms);
            // Forward from the last marker at or before it (none: the first);
            // back from the first after it.
            if forward { after.checked_sub(1) } else { Some(after) }
        });
        self.marker = Some(match (from, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(m), true) => (m + 1).min(n - 1),
            (Some(m), false) => m.saturating_sub(1),
        });
        self.reveal_marker(usage, axis);
    }

    /// Zoom by `factor`, keeping the selection (else the middle) where it
    /// is on screen; out no further than fitting, in no closer than [`MAX_PPS`].
    fn zoom(&mut self, axis: &Axis, bars: &[Bar], factor: f64) {
        let scale = self.scale(axis);
        let anchor = self
            .selected
            .and_then(|s| bars.iter().find(|b| b.id == s))
            .map_or_else(|| axis.ms_at(self.offset + self.width / 2. - PAD, scale), |b| b.to_ms);
        let screen = axis.x(anchor, scale) + PAD - self.offset;
        let fit = axis.fit(self.width - 2. * PAD).pps;
        let next = (scale.pps * factor).clamp(fit, MAX_PPS.max(fit));
        self.pps = if next <= fit * 1.0001 { None } else { Some(next) };
        self.offset = axis.x(anchor, self.scale(axis)) + PAD - screen;
        self.clamp(axis);
    }

    /// Scroll so the picked marker is in view.
    fn reveal_marker(&mut self, usage: &Usage, axis: &Axis) {
        let Some(marker) = self.marker.and_then(|m| usage.markers.get(m)) else { return };
        let x = axis.x(marker.at_ms, self.scale(axis)) + PAD;
        if x < self.offset + 20. || x > self.offset + self.width - 20. {
            self.offset = x - self.width / 2.;
        }
        self.clamp(axis);
    }

    /// Scroll so the selected bar is in view.
    fn reveal(&mut self, usage: &Usage, axis: &Axis) {
        let Some(sel) = self.selected else { return };
        let Some(bar) = self.bars(usage).into_iter().find(|b| b.id == sel) else { return };
        let scale = self.scale(axis);
        let (x0, x1) = (axis.x(bar.from_ms, scale) + PAD, axis.x(bar.to_ms, scale) + PAD);
        if x1 - x0 > self.width || x0 < self.offset {
            self.offset = x0 - 20.;
        } else if x1 > self.offset + self.width {
            self.offset = x1 - self.width + 20.;
        }
        self.clamp(axis);
    }
}

/// The key labels the pane shows, read before it borrows its state.
pub(crate) struct Labels {
    pub(crate) expand: String,
    pub(crate) goto: String,
    pub(crate) units: String,
    pub(crate) fit: String,
    pub(crate) follow: String,
    pub(crate) this_thread: String,
    pub(crate) overview: String,
    pub(crate) menu: String,
    pub(crate) hints: String,
}

impl UsagePlugin {
    pub(crate) fn pane(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        self.panes.learn(view.id);
        let key = self.panes.key(view.id);
        let reference = view.reference.clone();
        let default_tokens = self.tokens;
        let (source, menu, tokens) = {
            let pane = self.panes.get_or_insert_with(view.id, || PaneView {
                tokens: default_tokens,
                ..PaneView::default()
            });
            if pane.reference != reference {
                if pane.chart.take().is_some() {
                    host::clear_vector_scene(&scene_name(&key));
                }
                if pane.source == Source::Overview {
                    pane.overview.clear_scenes();
                }
                pane.reference.clone_from(&reference);
                pane.launched = false;
                pane.menu = false;
                pane.menu_at = 0;
            }
            let mut source = Source::of(view);
            let mut focus = false;
            if source == Source::Launcher {
                // The launcher becomes the cross-thread overview.
                if !pane.launched {
                    pane.launched = true;
                    host::call_plugin(
                        LAYOUTS,
                        "show-instead",
                        &[reference, Source::Overview.reference()],
                    );
                    focus = true;
                }
                source = Source::Overview;
            }
            pane.source = source.clone();
            let result = (source, pane.menu.then_some(pane.menu_at), pane.tokens);
            if focus {
                self.focus_next = true;
            }
            result
        };
        if std::mem::take(&mut self.focus_next) {
            host::focus_view_itself(view.id);
        }
        let labels = self.labels();
        if source == Source::Overview {
            return self.overview_pane(view, &key, menu, tokens, &labels);
        }
        if source == Source::Allowance {
            return self.allowance_pane(view, &key, &labels);
        }
        let thread = source.thread();
        let header = self.header(view.id, &source, thread.as_deref(), menu, tokens, &labels);
        let moved = self.panes.get(view.id).is_some_and(|p| p.thread != thread);
        let body = match thread {
            None => message(
                "No thread to show.",
                Some("Go to a thread, or pick one in the menu above."),
            ),
            Some(thread) => {
                if host::thread(&thread).is_none()
                    && host::archived_threads().iter().any(|a| a.id == thread)
                {
                    archived_thread_message(&thread)
                } else {
                    self.data(&thread);
                    self.body(view, &key, &thread, &labels)
                }
            }
        };
        // A following pane moved on: drop the thread it showed, unless
        // something else shows it.
        if moved {
            self.forget_threads();
        }
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(header)
            .child(div().flex_1().min_h_0().scroll_y().child(body))
            .child(
                div()
                    .flex_none()
                    .px(12.)
                    .py(4.)
                    .border_t(1.)
                    .border_color("border")
                    .text_xs()
                    .text_color("text-faint")
                    .truncate()
                    .child(labels.hints),
            )
    }

    fn labels(&self) -> Labels {
        let key = |name: &str| key_label(self.keys_of(name));
        Labels {
            expand: key("expand"),
            goto: key("goto"),
            units: key("units"),
            fit: key("fit"),
            follow: key("follow"),
            this_thread: key("this-thread"),
            overview: key("overview"),
            menu: key("menu"),
            hints: [
                format!("{} overview", key("overview")),
                format!("{}{} bars", key("prev"), key("next")),
                format!("{}{} markers", key("prev-marker"), key("next-marker")),
                format!("{} expand", key("expand")),
                format!("{} go to message", key("goto")),
                format!("{}{} zoom", key("zoom-in"), key("zoom-out")),
                format!("{} fit", key("fit")),
                format!("{} $/tokens", key("units")),
                format!("{} threads", key("menu")),
            ]
            .join("  ·  "),
        }
    }

    fn header(
        &self,
        view: u64,
        source: &Source,
        thread: Option<&str>,
        menu: Option<usize>,
        show_tokens: bool,
        labels: &Labels,
    ) -> El {
        let title = thread
            .and_then(host::thread)
            .and_then(|t| t.title)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                if thread.is_some() { "Untitled thread" } else { PANE_TITLE }.into()
            });
        let mut picker = div()
            .flex_row()
            .items_center()
            .gap(6.)
            .min_w_0()
            .px(6.)
            .py(3.)
            .rounded(6.)
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("menu", ""))
            .tooltip(format!("Pick the thread ({})", labels.menu))
            .child(icon("columns").size(14.).text_color("accent"))
            .child(div().max_w(280.).min_w_0().truncate().medium().child(title))
            .when(*source == Source::Follow, |d| {
                d.child(text("following").text_xs().text_color("accent"))
            })
            .child(icon("chevron-down").size(12.).text_color("text-faint"));
        if let Some(at) = menu {
            picker = picker.child(thread_menu(&menu_entries(source, thread, labels), at));
        }
        let units = |label: &str, on: bool| {
            div()
                .px(8.)
                .py(2.)
                .rounded(5.)
                .when(on, |d| d.bg("surface-hover").text_color("text"))
                .child(label.to_owned())
        };
        let small = |label: &str, tip: String, act: &str| {
            div()
                .px(6.)
                .py(2.)
                .rounded(5.)
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .tooltip(tip)
                .on_click(action(act, view))
                .child(label.to_owned())
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(8.)
            .py(6.)
            .border_b(1.)
            .border_color("border")
            .child(mode_tabs(ModeTab::Thread))
            .child(div().w(1.).h(14.).bg("border"))
            .child(div().flex_1().min_w_0().flex_row().child(picker))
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
                    .tooltip(format!("Bars in dollars or tokens ({})", labels.units))
                    .on_click(action("units", ""))
                    .child(units("$", !show_tokens))
                    .child(units("Tokens", show_tokens)),
            )
            .child(
                div()
                    .flex_none()
                    .flex_row()
                    .text_sm()
                    .child(small("‹", "Scroll back".into(), "pan-left"))
                    .child(small("›", "Scroll on".into(), "pan-right"))
                    .child(small("−", "Zoom out".into(), "zoom-out"))
                    .child(small("+", "Zoom in".into(), "zoom-in"))
                    .child(small("Fit", format!("Fit the whole thread ({})", labels.fit), "fit")),
            )
    }

    fn body(&mut self, view: &ViewInfo, pane_key: &str, thread: &str, labels: &Labels) -> El {
        let width = if view.width > 0. { f64::from(view.width) - 24. } else { 800. };
        let Some(data) = self.threads.get(thread) else { return div() };
        let Some(pane) = self.panes.get_mut(view.id) else { return div() };
        if pane.thread.as_deref() != Some(thread) {
            if let Some(scene) = pane.scene.take() {
                host::clear_vector_scene(&scene);
            }
            let reference = std::mem::take(&mut pane.reference);
            let tokens = pane.tokens;
            let overview = std::mem::take(&mut pane.overview);
            *pane = PaneView {
                reference,
                source: pane.source.clone(),
                launched: true,
                tokens,
                overview,
                ..PaneView::default()
            };
            pane.thread = Some(thread.to_owned());
        }
        pane.width = width.max(100.);
        let usage = &data.usage;
        let mut col = div().flex_col().gap(10.).p(12.).text_xs();
        if data.fake {
            col = col.child(div().text_color("warning").child(crate::FAKE_NOTE));
        }
        col = col.child(totals(usage));
        if let Some(note) = note(usage) {
            col = col.child(div().text_color("text-faint").child(note));
        }
        let Some(axis) = &data.axis else {
            // Nothing to draw: let the host drop the lines' scene.
            pane.chart = None;
            if let Some(scene) = pane.scene.take() {
                host::clear_vector_scene(&scene);
            }
            let why = if usage.timeless > 0 {
                "Its turns are from before the app recorded when they ended: only their cost is known."
            } else {
                "Nothing yet: the thread hasn't used any tokens."
            };
            return col.child(div().text_color("text-muted").child(why));
        };
        pane.clamp(axis);
        let target_scene = scene_name(pane_key);
        let key: ChartKey = (
            data.version,
            pane.tokens,
            pane.width.to_bits(),
            pane.pps.map(f64::to_bits),
            pane.offset.to_bits(),
            pane.selected,
            pane.marker,
            pane.expanded_rev,
            host::utc_offset(),
        );
        let chart = match &pane.chart {
            Some((built, chart))
                if *built == key && pane.scene.as_deref() == Some(target_scene.as_str()) =>
            {
                chart.clone()
            }
            _ => {
                if let Some(old) = pane.scene.take()
                    && old != target_scene
                {
                    host::clear_vector_scene(&old);
                }
                crate::STATS.charts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let chart = chart(usage, axis, pane, pane.tokens, &target_scene);
                pane.scene = Some(target_scene);
                pane.chart = Some((key, chart.clone()));
                chart
            }
        };
        col.child(chart).child(details(usage, pane, labels))
    }

    /// The pane's own clicks.
    pub(crate) fn pane_action(&mut self, view: u64, name: &str, arg: &str) {
        if self.allowance_action(view, false, name, arg) {
            return;
        }
        if self.overview_action(view, name, arg) {
            return;
        }
        match name {
            "focus" => host::focus_view_itself(view),
            // The menu's keys are taken only while it's open.
            "menu" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.menu = !pane.menu;
                    pane.menu_at = 0;
                }
                self.keys = None;
            }
            "close-menu" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.menu = false;
                }
                self.keys = None;
            }
            "source" => self.switch(view, &Source::parse(arg)),
            // "bar:<turn>|<request or ->": select it; again, expand or collapse it.
            "bar" => {
                let Some((turn, req)) = arg.split_once('|') else { return };
                let Ok(turn) = turn.parse() else { return };
                let id = BarId { turn, request: req.parse().ok() };
                let again = self.panes.get(view).is_some_and(|p| p.selected == Some(id));
                if again {
                    self.pane_key(view, "expand", "");
                } else if let Some(pane) = self.panes.get_mut(view) {
                    pane.selected = Some(id);
                    pane.marker = None;
                }
                host::focus_view_itself(view);
            }
            // "item:<id>": a marker's message.
            "item" => {
                if let (Ok(item), Some(thread)) =
                    (arg.parse::<u64>(), self.panes.get(view).and_then(|p| p.thread.clone()))
                {
                    reveal(&thread, item);
                }
            }
            "zoom-in" | "zoom-out" | "fit" | "pan-left" | "pan-right" => {
                self.pane_key(view, name, "");
            }
            _ => {}
        }
    }

    /// One of `KEYS` in pane `view`.
    pub(crate) fn pane_key(&mut self, view: u64, name: &str, raw_key: &str) {
        if self.menu_key(view, name) {
            return;
        }
        match self.panes.get(view).map(|p| &p.source) {
            Some(Source::Allowance) => return self.allowance_key(view, name, raw_key),
            Some(Source::Overview) => return self.overview_key(view, name),
            _ => {}
        }
        match name {
            "units" => return self.toggle_tokens(Some(view)),
            "overview" => return self.switch(view, &Source::Overview),
            "follow" => return self.switch(view, &Source::Follow),
            "this-thread" => {
                if let Some(thread) = self.panes.get(view).and_then(|p| p.thread.clone()) {
                    self.switch(view, &Source::Thread(thread));
                }
                return;
            }
            _ => {}
        }
        let Some(pane) = self.panes.get_mut(view) else { return };
        let Some(thread) = pane.thread.clone() else { return };
        let Some(data) = self.threads.get(&thread) else { return };
        let (usage, Some(axis)) = (&data.usage, &data.axis) else { return };
        let bars = pane.bars(usage);
        let at = pane.selected.and_then(|s| bars.iter().position(|b| b.id == s));
        let pick = |pane: &mut PaneView, ix: usize| {
            if let Some(bar) = bars.get(ix) {
                pane.selected = Some(bar.id);
                pane.marker = None;
            }
        };
        match name {
            "prev" => {
                pick(pane, at.map_or_else(|| bars.len().saturating_sub(1), |a| a.saturating_sub(1)))
            }
            "next" => pick(
                pane,
                at.map_or_else(|| bars.len().saturating_sub(1), |a| (a + 1).min(bars.len() - 1)),
            ),
            "first" => pick(pane, 0),
            "last" => pick(pane, bars.len().saturating_sub(1)),
            "expand" => {
                let Some(sel) = pane.selected else { return };
                pane.expanded_rev += 1;
                if !pane.expanded.remove(&sel.turn) {
                    pane.expanded.insert(sel.turn);
                    // Onto its first request, if it has any.
                    let first = usage.turns.get(sel.turn).and_then(|t| t.main_requests().next());
                    if let Some((ri, _)) = first {
                        pane.selected = Some(BarId { turn: sel.turn, request: Some(ri) });
                    }
                } else {
                    pane.selected = Some(BarId { turn: sel.turn, request: None });
                }
            }
            "prev-marker" | "next-marker" => {
                pane.step_marker(usage, axis, &bars, name == "next-marker");
                host::request_render();
                return;
            }
            "goto" => {
                if let Some(item) = pane.marker.and_then(|m| usage.markers.get(m)?.item) {
                    reveal(&thread, item);
                    return;
                }
                let Some(sel) = pane.selected else { return };
                let Some(turn) = usage.turns.get(sel.turn) else { return };
                let item = match sel.request {
                    Some(ri) => turn.requests.get(ri).and_then(|r| r.item),
                    None => turn.user.or_else(|| turn.requests.iter().find_map(|r| r.item)),
                };
                if let Some(item) = item {
                    reveal(&thread, item);
                }
                return;
            }
            "zoom-in" | "zoom-out" => {
                pane.zoom(axis, &bars, if name == "zoom-in" { ZOOM } else { 1. / ZOOM });
                host::request_render();
                return;
            }
            "fit" => {
                pane.pps = None;
                pane.offset = 0.;
                host::request_render();
                return;
            }
            "pan-left" | "pan-right" => {
                let step = pane.width * 0.8;
                pane.offset += if name == "pan-left" { -step } else { step };
                pane.clamp(axis);
                host::request_render();
                return;
            }
            _ => return,
        }
        pane.reveal(usage, axis);
        host::request_render();
    }

    /// The thread menu's keys: open it, move through it, pick, close.
    /// `false` when the key isn't the menu's (it's closed).
    fn menu_key(&mut self, view: u64, name: &str) -> bool {
        let Some(pane) = self.panes.get_mut(view) else { return false };
        if pane.source == Source::Allowance {
            return false;
        }
        if name == "menu" {
            pane.menu = !pane.menu;
            pane.menu_at = 0;
            self.keys = None;
            host::request_render();
            return true;
        }
        if !pane.menu {
            return false;
        }
        let source = pane.source.clone();
        let thread = source.thread();
        let entries = menu_entries(&source, thread.as_deref(), &self.labels());
        let Some(pane) = self.panes.get_mut(view) else { return false };
        match name {
            "menu-down" | "list-down" => {
                pane.menu_at = (pane.menu_at + 1).min(entries.len().saturating_sub(1))
            }
            "menu-up" | "list-up" => pane.menu_at = pane.menu_at.saturating_sub(1),
            "expand" => {
                if let Some(entry) = entries.get(pane.menu_at) {
                    let to = entry.to.clone();
                    self.switch(view, &to);
                }
            }
            "close-menu" => pane.menu = false,
            // The chart's keys would act on it behind the menu.
            _ => return true,
        }
        self.keys = None;
        host::request_render();
        true
    }

    /// Have pane `view` show `to` instead.
    pub(crate) fn switch(&mut self, view: u64, to: &Source) {
        let Some(pane) = self.panes.get_mut(view) else { return };
        pane.menu = false;
        self.keys = None;
        let to = to.reference();
        if pane.reference != to {
            host::call_plugin(LAYOUTS, "show-instead", &[pane.reference.clone(), to]);
            self.focus_next = true;
        }
        host::request_render();
    }
}

/// Scroll the conversation to an item, showing the thread if it isn't.
fn reveal(thread: &str, item: u64) {
    let item = visible_item(thread, item);
    let reference = Ref::thread(thread).as_string();
    if !shown(&reference) {
        host::open(&reference, Placement::Auto);
    }
    host::call_plugin(crate::CONVERSATION, "reveal", &[thread.to_owned(), item.to_string()]);
}

/// The item to show for `item`: a request's first item can be empty
/// (redacted) thinking, which the transcript doesn't show, so the next one.
fn visible_item(thread: &str, item: u64) -> u64 {
    let empty = |id: u64| matches!(host::thread_item(thread, id), Some(Item::Thinking((text, ..))) if text.trim().is_empty());
    if !empty(item) {
        return item;
    }
    host::thread_items(thread)
        .into_iter()
        .map(|k| k.id)
        .skip_while(|id| *id != item)
        .find(|id| !empty(*id))
        .unwrap_or(item)
}

/// The thread menu's rows: overview, follow, stay (while following), recent threads.
pub(crate) fn menu_entries(
    source: &Source,
    thread: Option<&str>,
    labels: &Labels,
) -> Vec<MenuEntry> {
    let mut out = vec![
        MenuEntry {
            label: "Overview (all threads)".into(),
            hint: labels.overview.clone(),
            to: Source::Overview,
            checked: *source == Source::Overview,
            tip: None,
        },
        MenuEntry {
            label: "Allowance (rate limits & resets)".into(),
            hint: String::new(),
            to: Source::Allowance,
            checked: *source == Source::Allowance,
            tip: None,
        },
        MenuEntry {
            label: "Follow the thread you're in".into(),
            hint: labels.follow.clone(),
            to: Source::Follow,
            checked: *source == Source::Follow,
            tip: None,
        },
    ];
    if let Some(thread) = thread.filter(|_| *source == Source::Follow) {
        out.push(MenuEntry {
            label: "Stay on this thread".into(),
            hint: labels.this_thread.clone(),
            to: Source::Thread(thread.to_owned()),
            checked: false,
            tip: None,
        });
    }
    let mut threads = host::threads();
    threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    let now = host::now();
    out.extend(threads.into_iter().take(MENU_THREADS).map(|t| {
        let to = Source::Thread(t.id);
        MenuEntry {
            label: t.title.filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled".into()),
            hint: util::short_age(now.saturating_sub(t.updated_at)),
            checked: *source == to,
            to,
            tip: Some(t.cwd),
        }
    }));
    out
}

/// The menu, its row `at` highlighted.
pub(crate) fn thread_menu(entries: &[MenuEntry], at: usize) -> El {
    let mut rows = entries.iter().enumerate().map(|(i, e)| {
        let mut item = ui::menu_item(&e.label)
            .hint(&e.hint)
            .selected(e.checked)
            .highlighted(i == at)
            .on_click(action("source", e.to.id()));
        if let Some(tip) = &e.tip {
            item = item.tooltip(tip.clone());
        }
        item.into_el()
    });
    let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, action("close-menu", ""))
        .w(320.)
        .max_h(420.)
        .scroll_y();
    // Overview, follow (and stay), then a heading, then the threads.
    let fixed = entries.iter().take_while(|e| e.tip.is_none()).count();
    for row in rows.by_ref().take(fixed) {
        menu = menu.child(row);
    }
    menu.child(ui::menu_heading("Threads")).children(rows)
}

fn archived_thread_message(thread: &str) -> El {
    div()
        .p(20.)
        .flex_col()
        .gap(10.)
        .child(text("This thread is archived.").text_sm().text_color("text-muted"))
        .child(
            text("Archived threads aren't loaded in memory, so their turn-by-turn timeline is unavailable until restored.")
                .text_xs()
                .text_color("text-faint"),
        )
        .child(
            div()
                .flex_row()
                .gap(8.)
                .child(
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
                        .on_click(action("unarchive-open", thread))
                        .child("Unarchive & view timeline"),
                )
                .child(
                    div()
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .text_xs()
                        .text_color("text-muted")
                        .cursor_pointer()
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .on_click(action("source", OVERVIEW))
                        .child("Back to overview"),
                ),
        )
}

fn message(title: &str, detail: Option<&str>) -> El {
    div()
        .p(16.)
        .flex_col()
        .gap(4.)
        .child(text(title.to_owned()).text_sm().text_color("text-muted"))
        .when_some(detail, |d, detail| {
            d.child(text(detail.to_owned()).text_xs().text_color("text-faint"))
        })
}

/// "in 1.2k · read 2.3M · written 120k · out 45k" (no cache parts without a cache).
pub(crate) fn token_line(t: &Tokens, cache: bool) -> String {
    let mut parts = vec![format!("in {}", format_tokens(t.input))];
    if cache {
        parts.push(format!("read {}", format_tokens(t.read)));
        parts.push(format!("written {}", format_tokens(t.written())));
    }
    parts.push(format!("out {}", format_tokens(t.output)));
    parts.join(" · ")
}

/// Main agent, then subagents: cost, saved, hit rate, tokens.
fn totals(usage: &Usage) -> El {
    let cache = usage.has_cache;
    let est = usage.has_estimated_usd();
    let figure = |label: &str, value: String, color: &str| {
        div()
            .flex_col()
            .gap(1.)
            .child(text(label.to_owned()).text_color("text-faint"))
            .child(text(value).text_base().medium().text_color(color.to_owned()))
    };
    let total = usage.cost().map_or_else(
        || "—".to_owned(),
        |c| if est { format!("~{} (est.)", format_cost(c)) } else { format_cost(c) },
    );
    let mut top = div().flex_row().flex_wrap().gap(20.).child(figure("Cost", total, "text"));
    if cache {
        if let Some(saved) = usage.saved() {
            let color = if saved < 0. { "danger" } else { "success" };
            top = top.child(figure("Saved by cache", display_signed_cost(saved, est), color));
        }
        if let Some(rate) = usage.main.tokens.hit_rate() {
            top = top.child(figure("Cache hits", format!("{:.0}%", rate * 100.), "text"));
        }
    }
    let line = |label: &str, split: &model::Split| {
        let mut parts = Vec::new();
        if let Some(c) = split.cost {
            parts.push(display_cost(c, est));
        }
        if cache && let Some(s) = split.saved {
            parts.push(format!("saved {}", display_signed_cost(s, est)));
        }
        if !split.tokens.is_empty() {
            parts.push(token_line(&split.tokens, cache));
        }
        div()
            .flex_row()
            .gap(8.)
            .child(div().w(72.).flex_none().text_color("text-faint").child(label.to_owned()))
            .child(div().flex_1().min_w_0().text_color("text-muted").child(parts.join(" · ")))
    };
    let has_sub = !usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.);
    div()
        .flex_col()
        .gap(6.)
        .child(top)
        .child(line("Main agent", &usage.main))
        .when(has_sub, |d| d.child(line("Subagents", &usage.sub)))
}

/// What's missing or estimated, if anything.
pub(crate) fn note(usage: &Usage) -> Option<String> {
    if usage.is_empty() && usage.timeless == 0 {
        return None;
    }
    let mut notes = Vec::new();
    // Before the app recorded usage (24 Nov), or a provider that doesn't
    // report it.
    if usage.none_recorded() {
        notes.push(
            "No usage recorded (turns from before 24 Nov, or a provider that doesn't report \
             it): the bars show each turn's cost from the transcript, where a turn that \
             resumed a session may count that session's earlier cost again."
                .to_owned(),
        );
    } else if usage.unrecorded > 0 {
        notes.push(format!(
            "{} turn{} {} only a cost (from before 24 Nov, or no usage reported). \
             A turn that resumed a session may count that session's earlier cost again.",
            usage.unrecorded,
            if usage.unrecorded == 1 { "" } else { "s" },
            if usage.unrecorded == 1 { "has" } else { "have" }
        ));
    }
    if usage.has_estimated_usd() {
        notes.push(
            "Estimated from model pricing catalog (API-equivalent rates, not billed USD)."
                .to_owned(),
        );
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// A bar's stacked parts (read, written, input, output, cost alone) in
/// dollars or tokens.
pub(crate) fn parts(usage: &Usage, id: BarId, tokens: bool) -> [f64; 5] {
    let Some((t, cost, _)) = model::bar_tokens(usage, id) else { return [0.; 5] };
    let w = t.weight();
    // A thread with no tokens recorded at all shows its costs either way.
    let tokens = tokens && !usage.none_recorded();
    if !tokens && let Some([a, b, c, d]) = model::bar_parts_cost(usage, id) {
        return [a, b, c, d, 0.];
    }
    let [a, b, c, d] = match (tokens, cost) {
        (true, _) => t.parts(),
        (false, Some(cost)) if w > 0. => t.parts_cost(cost / w),
        (false, Some(cost)) => return [0., 0., 0., 0., cost],
        (false, None) => [0.; 4],
    };
    [a, b, c, d, 0.]
}

/// An absolutely placed box.
fn place(x: f64, y: f32, w: f64, h: f32) -> El {
    div().absolute().left(x as f32).top(y).w(w as f32).h(h)
}

/// What's in view: the axis at its zoom, and the window scrolled to.
struct Window<'a> {
    usage: &'a Usage,
    axis: &'a Axis,
    pane: &'a PaneView,
    tokens: bool,
    scale: Scale,
    /// Where the window starts on the axis (px).
    lo: f64,
}

impl Window<'_> {
    /// Screen x of a time.
    fn sx(&self, ms: u64) -> f64 {
        self.axis.x(ms, self.scale) + PAD - self.lo
    }

    /// Whether screen span `x0..x1` is (partly) in the window.
    fn visible(&self, x0: f64, x1: f64) -> bool {
        x1 >= -1. && x0 <= self.pane.width + 1.
    }

    /// A bar's screen span: it ends where its turn or request did.
    fn span(&self, from_ms: u64, to_ms: u64) -> (f64, f64) {
        let (x0, x1) = (self.sx(from_ms), self.sx(to_ms));
        let w = (x1 - x0 - 1.).clamp(MIN_BAR, MAX_BAR);
        (x1 - w, w)
    }

    /// Idle gaps, behind everything, `h` tall.
    fn gaps(&self, h: f32) -> impl Iterator<Item = El> + '_ {
        self.usage.gaps.iter().filter_map(move |gap| {
            let x = self.sx(gap.from_ms);
            if !self.visible(x, x + self.scale.gap) {
                return None;
            }
            let color = if gap.expired { faded("warning", 0.12) } else { faded("text-faint", 0.1) };
            Some(
                place(x, 0., self.scale.gap, h)
                    .bg(color)
                    .tooltip(gap.label())
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(text("≈").text_color("text-faint")),
            )
        })
    }

    /// The bars, stacked by their parts, scaled to the tallest.
    fn bars(&self) -> Vec<El> {
        let bars = self.pane.bars(self.usage);
        let max = bars
            .iter()
            .map(|b| parts(self.usage, b.id, self.tokens).iter().sum::<f64>())
            .fold(0., f64::max)
            .max(f64::MIN_POSITIVE);
        // Bars that would overlap (zoomed out on a long thread) are thinned
        // (see `thin_runs`): nobody sees the others, and a long thread at
        // fit would draw thousands.
        let visible: Vec<(&Bar, Span)> = bars
            .iter()
            .filter_map(|bar| {
                let (left, w) = self.span(bar.from_ms, bar.to_ms);
                let total: f64 = parts(self.usage, bar.id, self.tokens).iter().sum();
                let selected = self.pane.selected == Some(bar.id);
                self.visible(left, left + w).then_some((bar, Span { left, w, h: total, selected }))
            })
            .collect();
        let spans: Vec<Span> = visible.iter().map(|(_, s)| *s).collect();
        let mut out = Vec::new();
        for (bar, Span { left, w, .. }) in thin_runs(&spans).into_iter().map(|i| visible[i]) {
            let p = parts(self.usage, bar.id, self.tokens);
            let selected = self.pane.selected == Some(bar.id);
            let request = bar.id.request.map_or_else(|| "-".to_owned(), |r| r.to_string());
            let mut column = place(left, MARK_H, w, BARS_H)
                .flex_col()
                .justify_end()
                .cursor_pointer()
                .rounded(2.)
                .when(selected, |d| d.bg(faded("accent", 0.18)))
                .hover(|s| s.bg("surface-hover"))
                .tooltip(bar_tip(self.usage, bar.id))
                .on_click(action("bar", format!("{}|{request}", bar.id.turn)));
            // Top to bottom: what's drawn last in the stack first.
            for i in [4, 3, 2, 1, 0] {
                let h = (p[i] / max * f64::from(BARS_H)) as f32;
                if h >= 0.5 {
                    column = column.child(div().flex_none().w_full().h(h).bg(PART_COLORS[i]));
                }
            }
            out.push(column);
        }
        out
    }

    /// The turn after an expiry: what writing the cache again cost.
    fn rewrites(&self) -> impl Iterator<Item = El> + '_ {
        self.usage.turns.iter().filter_map(move |turn| {
            let req = turn.requests.iter().find(|r| r.after_expiry)?;
            let x = self.sx(req.at_ms);
            if !self.visible(x, x + 60.) {
                return None;
            }
            let cost = turn
                .rewrite()
                .map(|c| display_cost(c, turn.is_estimated_usd()))
                .unwrap_or_default();
            Some(
                div()
                    .absolute()
                    .left(x as f32 + 2.)
                    .top(MARK_H)
                    .nowrap()
                    .text_color("warning")
                    .tooltip(format!("The cache had expired: writing it again cost {cost}"))
                    .child(format!("↻ {cost}")),
            )
        })
    }

    /// User messages, compactions and model switches.
    fn markers(&self) -> impl Iterator<Item = El> + '_ {
        // One marker per few px: zoomed out, the rest would draw on top.
        let mut last_x = f64::NEG_INFINITY;
        self.usage.markers.iter().enumerate().filter_map(move |(i, marker)| {
            let x = self.sx(marker.at_ms);
            let picked = self.pane.marker == Some(i);
            if !self.visible(x - 6., x + 6.) || (x - last_x < 4. && !picked) {
                return None;
            }
            last_x = x;
            let (name, color, tip) = match &marker.kind {
                MarkerKind::User(text) => ("message", "text-muted", util::truncate_lines(text, 8)),
                MarkerKind::Compaction { before, after } => (
                    "archive",
                    "warning",
                    match (before, after) {
                        (Some(b), Some(a)) => {
                            format!("Compacted: {} → {}", format_tokens(*b), format_tokens(*a))
                        }
                        _ => "Compacted".into(),
                    },
                ),
                MarkerKind::ModelSwitch { from, to } => {
                    ("sparkle", "info", format!("Model: {from} → {to}"))
                }
            };
            let m = place(x - 6., 2., 12., 14.)
                .rounded(3.)
                .when(picked, |d| d.bg(faded("accent", 0.3)))
                .tooltip(tip)
                .child(icon(name).size(12.).text_color(color));
            Some(match marker.item {
                Some(item) => m.cursor_pointer().on_click(action("item", item)),
                None => m,
            })
        })
    }

    /// The cache's warm and cold spells, at `y`.
    fn band(&self, y: f32) -> impl Iterator<Item = El> + '_ {
        self.usage.spells.iter().filter_map(move |spell| {
            let (x0, x1) = (self.sx(spell.from_ms), self.sx(spell.to_ms));
            if !self.visible(x0, x1) {
                return None;
            }
            let (x0, x1) = (x0.max(-2.), x1.min(self.pane.width + 2.));
            let color = if spell.warm { faded("success", 0.55) } else { faded("text-faint", 0.25) };
            Some(
                place(x0, y, (x1 - x0).max(1.), BAND_H)
                    .rounded(2.)
                    .bg(color)
                    .tooltip(if spell.warm { "Cache warm" } else { "Cache cold (expired)" }),
            )
        })
    }

    /// Subagents, at `y`: a bar per collapsed turn, a tick per request of
    /// an expanded one.
    fn lane(&self, y: f32) -> Vec<El> {
        let mut out = vec![
            div()
                .absolute()
                .left(2.)
                .top(y + 2.)
                .text_color("text-faint")
                .opacity(0.7)
                .child("subagents"),
        ];
        let value = |t: &Tokens, cost: Option<f64>| {
            if self.tokens { sub_tokens(t) as f64 } else { cost.unwrap_or(0.) }
        };
        let max = self
            .usage
            .turns
            .iter()
            .map(|t| value(&t.sub.tokens, t.sub.cost))
            .fold(0., f64::max)
            .max(f64::MIN_POSITIVE);
        // A bar per collapsed turn, a tick per request of an expanded one,
        // then thinned like the main bars.
        let mut marks: Vec<(Span, String)> = Vec::new();
        for (ti, turn) in self.usage.turns.iter().enumerate() {
            let v = value(&turn.sub.tokens, turn.sub.cost);
            if v <= 0. {
                continue;
            }
            if !self.pane.expanded.contains(&ti) {
                let (left, w) = self.span(turn.start_ms, turn.end_ms);
                if self.visible(left, left + w) {
                    let tip = format!(
                        "Subagents: {} · {}",
                        turn.sub.cost.map_or_else(|| "—".into(), format_cost),
                        format_tokens(sub_tokens(&turn.sub.tokens))
                    );
                    marks.push((Span { left, w, h: v, selected: false }, tip));
                }
                continue;
            }
            for r in turn.requests.iter().filter(|r| !r.is_main()) {
                let x = self.sx(r.at_ms);
                if self.visible(x - 2., x + 2.) {
                    let h = value(&r.tokens, r.cost());
                    let span = Span { left: x - 1., w: 2., h, selected: false };
                    marks.push((span, format!("Subagent: {}", req_tip(r))));
                }
            }
        }
        let spans: Vec<Span> = marks.iter().map(|(s, _)| *s).collect();
        for i in thin_runs(&spans) {
            let (span, tip) = &marks[i];
            let h = ((span.h / max) * f64::from(LANE_H)).max(2.) as f32;
            out.push(
                place(span.left, y + LANE_H - h, span.w, h)
                    .rounded(1.)
                    .bg(SUB_COLOR)
                    .tooltip(tip.clone()),
            );
        }
        out
    }

    /// Context and cumulative cost, drawn as the vector scene `scene`, at `y`.
    fn lines(&self, scene: &str, y: f32) -> [El; 2] {
        let (shapes, legend) = lines(self.usage, self.axis, self.scale, self.lo, self.pane.width);
        let drawn = VectorScene::new(self.pane.width as f32, LINES_H).shapes(shapes);
        [
            place(0., y + LEGEND_H, self.pane.width, LINES_H)
                .child(vector(scene, &drawn).size_full()),
            div()
                .absolute()
                .left(4.)
                .top(y)
                .flex_row()
                .gap(10.)
                .child(text(legend.0).text_color("info"))
                .child(text(legend.1).text_color("accent")),
        ]
    }

    /// Time labels every [`TICK_PX`], and the gaps' notes, at `y`.
    fn labels(&self, y: f32) -> Vec<El> {
        let mut out = Vec::new();
        let offset = host::utc_offset();
        let first = (self.lo / TICK_PX).floor().max(0.) as u32;
        let mut last_label: Option<String> = None;
        for k in first.. {
            let x = f64::from(k) * TICK_PX + PAD - self.lo;
            if x > self.pane.width {
                break;
            }
            let ms = self.axis.ms_at(x + self.lo - PAD, self.scale);
            let near_gap = self.usage.gaps.iter().any(|g| {
                let gx = self.sx(g.from_ms);
                x > gx - 50. && x < gx + 170.
            });
            let label = clock(ms, offset);
            // Zoomed in, neighbouring ticks can fall in the same minute.
            if near_gap || last_label.as_deref() == Some(label.as_str()) {
                continue;
            }
            out.push(
                div()
                    .absolute()
                    .left(x as f32)
                    .top(y)
                    .nowrap()
                    .text_color("text-faint")
                    .child(format!("│ {label}")),
            );
            last_label = Some(label);
        }
        for gap in &self.usage.gaps {
            let x = self.sx(gap.from_ms);
            if !self.visible(x, x + 160.) {
                continue;
            }
            out.push(
                div()
                    .absolute()
                    .left(x as f32)
                    .top(y)
                    .nowrap()
                    .text_color(if gap.expired { "warning" } else { "text-faint" })
                    .child(gap.label()),
            );
        }
        out
    }
}

/// The chart: markers, bars, cache band, subagents, lines and the axis,
/// for what's in the window only.
fn chart(usage: &Usage, axis: &Axis, pane: &PaneView, tokens: bool, scene: &str) -> El {
    let win = Window { usage, axis, pane, tokens, scale: pane.scale(axis), lo: pane.offset };
    let has_sub = !usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.);
    let band_y = MARK_H + BARS_H + 2.;
    let lane_y = band_y + if usage.has_cache { BAND_H + 2. } else { 0. };
    let lines_y = lane_y + if has_sub { LANE_H + 2. } else { 0. };
    let axis_y = lines_y + LEGEND_H + LINES_H + 2.;
    let height = axis_y + AXIS_H + 18.;
    div()
        .relative()
        .w(pane.width as f32)
        .h(height)
        .overflow_hidden()
        .children(win.gaps(axis_y))
        .children(win.bars())
        .children(win.rewrites())
        .children(win.markers())
        .when(usage.has_cache, |d| d.children(win.band(band_y)))
        .when(has_sub, |d| d.children(win.lane(lane_y)))
        .children(win.lines(scene, lines_y))
        .children(win.labels(axis_y))
}

/// The lines' shapes, in screen px, and their legends.
fn lines(
    usage: &Usage,
    axis: &Axis,
    scale: Scale,
    lo: f64,
    width: f64,
) -> (Vec<VectorShape>, (String, String)) {
    let h = f64::from(LINES_H);
    let y = |v: f64, max: f64| (h - 3. - v / max.max(f64::MIN_POSITIVE) * (h - 8.)) as f32;
    let sx = |ms: u64| (axis.x(ms, scale) + PAD - lo) as f32;
    let main: Vec<&model::Request> =
        usage.turns.iter().flat_map(|t| t.requests.iter()).filter(|r| r.is_main()).collect();
    let ctx_max_tokens = main.iter().map(|r| r.tokens.context()).max().unwrap_or(0);
    let ctx_max = ctx_max_tokens as f64;
    let ctx: Vec<(f32, f32)> =
        main.iter().map(|r| (sx(r.at_ms), y(r.tokens.context() as f64, ctx_max))).collect();
    let mut sum = 0.;
    let cum: Vec<(f32, f32)> = usage
        .turns
        .iter()
        .filter_map(|t| {
            sum += t.cost()?;
            Some((t.end_ms, sum))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(ms, v)| (sx(ms), y(v, sum)))
        .collect();
    let mut shapes = Vec::new();
    for (points, color) in
        [(thin(clip(&ctx, width as f32)), "info"), (thin(clip(&cum, width as f32)), "accent")]
    {
        if points.len() > 1 {
            shapes.push(VectorPath::polyline(points).stroke(color, 1.5).into());
        }
    }
    let legend = (
        if ctx_max > 0. {
            format!("context, up to {}", format_tokens(ctx_max_tokens))
        } else {
            String::new()
        },
        if sum > 0. { format!("cost so far, {}", format_cost(sum)) } else { String::new() },
    );
    (shapes, legend)
}

/// A bar to draw: where it is (screen px), how tall (any unit), and
/// whether it's selected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Span {
    pub(crate) left: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
    pub(crate) selected: bool,
}

/// Which of `spans` (in order) to draw: of each run that would overlap,
/// the selected one, else the tallest.
pub(crate) fn thin_runs(spans: &[Span]) -> Vec<usize> {
    let mut kept: Vec<usize> = Vec::new();
    for (i, span) in spans.iter().enumerate() {
        match kept.last_mut() {
            Some(last) if span.left < spans[*last].left + spans[*last].w - 0.5 => {
                let prev = spans[*last];
                if span.selected || (!prev.selected && span.h > prev.h) {
                    *last = i;
                }
            }
            _ => kept.push(i),
        }
    }
    kept
}

/// One point per pixel column (the last in it), and always the first: a
/// long thread zoomed out has many requests to a column.
pub(crate) fn thin(points: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(points.len().min(4096));
    for p in points {
        let n = out.len();
        match out.last_mut() {
            Some(last) if n > 1 && last.0.floor() == p.0.floor() => *last = p,
            _ => out.push(p),
        }
    }
    out
}

/// The points in the window, plus one either side so the line reaches the edges.
fn clip(points: &[(f32, f32)], width: f32) -> Vec<(f32, f32)> {
    let from = points.iter().position(|p| p.0 >= 0.).map_or(points.len(), |i| i.saturating_sub(1));
    let to = points.iter().rposition(|p| p.0 <= width).map_or(0, |i| (i + 2).min(points.len()));
    if from >= to { Vec::new() } else { points[from..to].to_vec() }
}

/// "14:05", local time.
pub(crate) fn clock(ms: u64, utc_offset: i32) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX) + i64::from(utc_offset);
    let day = secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3600, (day % 3600) / 60)
}

fn req_tip(r: &model::Request) -> String {
    let est = r.rate.is_some();
    let mut parts = vec![r.model.clone(), token_line(&r.tokens, true)];
    if let Some(c) = r.cost() {
        parts.push(display_cost(c, est));
    }
    parts.join(" · ")
}

/// A bar's tooltip: what it cost and used.
pub(crate) fn bar_tip(usage: &Usage, id: BarId) -> String {
    let Some((t, cost, saved)) = model::bar_tokens(usage, id) else { return String::new() };
    let est = usage.turns.get(id.turn).is_some_and(|turn| match id.request {
        Some(ri) => turn.requests.get(ri).is_some_and(|r| r.rate.is_some()),
        None => turn.is_estimated_usd(),
    });
    let mut lines = Vec::new();
    lines.push(match id.request {
        Some(ri) => format!("Turn {}, request {}", id.turn + 1, ri + 1),
        None => format!("Turn {}", id.turn + 1),
    });
    if let Some(c) = cost {
        lines.push(match saved.filter(|_| usage.has_cache) {
            Some(s) => format!("{} · saved {}", display_cost(c, est), display_signed_cost(s, est)),
            None => display_cost(c, est),
        });
    }
    if !t.is_empty() {
        lines.push(token_line(&t, usage.has_cache));
    }
    lines.join("\n")
}

/// The selected bar, in a line.
fn details(usage: &Usage, pane: &PaneView, labels: &Labels) -> El {
    let legend = div().flex_row().flex_wrap().gap(10.).text_color("text-faint").children(
        (0..4).filter(|i| usage.has_cache || *i >= 2).map(|i| {
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .child(div().w(8.).h(8.).rounded(2.).bg(PART_COLORS[i]))
                .child(PART_NAMES[i])
        }),
    );
    if let Some(marker) = pane.marker.and_then(|m| usage.markers.get(m)) {
        let offset = host::utc_offset();
        let what = match &marker.kind {
            MarkerKind::User(text) => {
                format!("Message: {}", text.lines().next().unwrap_or_default())
            }
            MarkerKind::Compaction { before: Some(b), after: Some(a) } => {
                format!("Compacted: {} → {}", format_tokens(*b), format_tokens(*a))
            }
            MarkerKind::Compaction { .. } => "Compacted".into(),
            MarkerKind::ModelSwitch { from, to } => format!("Model: {from} → {to}"),
        };
        return div()
            .flex_col()
            .gap(6.)
            .child(legend)
            .child(sel_text(format!("{} · {what}", clock(marker.at_ms, offset))).truncate())
            .child(div().text_color("text-faint").child(format!("{} go to it", labels.goto)));
    }
    let Some(sel) = pane.selected else {
        return div().flex_col().gap(6.).child(legend).child(
            div().text_color("text-faint").child("Pick a bar (click, or ← →) to see what it used."),
        );
    };
    let Some(turn) = usage.turns.get(sel.turn) else { return legend };
    let offset = host::utc_offset();
    let mut parts: Vec<String> = Vec::new();
    match sel.request.and_then(|ri| Some((ri, turn.requests.get(ri)?))) {
        Some((ri, r)) => {
            let est = r.rate.is_some();
            let n = turn.main_requests().count();
            let k = turn.main_requests().position(|(i, _)| i == ri).map_or(0, |k| k + 1);
            parts.push(clock(r.at_ms, offset));
            parts.push(format!("turn {} · request {k} of {n}", sel.turn + 1));
            parts.push(r.model.clone());
            parts.push(token_line(&r.tokens, usage.has_cache));
            if let Some(c) = r.cost() {
                parts.push(display_cost(c, est));
            }
            if usage.has_cache
                && let Some(s) = r.saved()
            {
                parts.push(format!("saved {}", display_signed_cost(s, est)));
            }
        }
        None => {
            let est = turn.is_estimated_usd();
            parts.push(format!("{}–{}", clock(turn.start_ms, offset), clock(turn.end_ms, offset)));
            let n = turn.main_requests().count();
            parts.push(if turn.item.is_none() {
                format!("turn {} (running)", sel.turn + 1)
            } else {
                format!("turn {}", sel.turn + 1)
            });
            if n > 0 {
                parts.push(format!("{n} request{}", if n == 1 { "" } else { "s" }));
            }
            if !turn.models.is_empty() {
                parts.push(turn.models.join(", "));
            }
            if !turn.main.tokens.is_empty() {
                parts.push(token_line(&turn.main.tokens, usage.has_cache));
            }
            if let Some(c) = turn.main.cost {
                parts.push(display_cost(c, est));
            }
            if usage.has_cache
                && let Some(s) = turn.main.saved
            {
                parts.push(format!("saved {}", display_signed_cost(s, est)));
            }
            if let Some(c) = turn.sub.cost.filter(|c| *c > 0.) {
                parts.push(format!("subagents {}", display_cost(c, est)));
            }
            if let Some(r) = turn.rewrite() {
                parts.push(format!("cache rewritten: {}", display_cost(r, est)));
            }
        }
    }
    let hint = match sel.request {
        Some(_) => format!("{} collapse · {} go to it", labels.expand, labels.goto),
        None => format!("{} expand · {} go to the message", labels.expand, labels.goto),
    };
    div()
        .flex_col()
        .gap(6.)
        .child(legend)
        .child(sel_text(parts.join(" · ")).text_color("text"))
        .child(div().text_color("text-faint").child(hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_round_trip_through_their_ids() {
        for source in
            [Source::Launcher, Source::Overview, Source::Follow, Source::Thread("abc-123".into())]
        {
            assert_eq!(Source::parse(&source.id()), source);
        }
        assert_eq!(Source::parse(""), Source::Launcher);
    }

    #[test]
    fn lines_are_clipped_to_the_window_with_a_point_either_side() {
        let pts = [(-50., 0.), (-10., 0.), (10., 0.), (90., 0.), (130., 0.), (200., 0.)];
        assert_eq!(clip(&pts, 100.), pts[1..5].to_vec());
        assert!(clip(&[(-5., 0.)], 100.).is_empty());
    }

    fn span(left: f64, w: f64, h: f64, selected: bool) -> Span {
        Span { left, w, h, selected }
    }

    #[test]
    fn overlapping_bars_keep_the_tallest_or_the_selected() {
        // Three overlapping, then one apart.
        let spans = [
            span(0., 3., 5., false),
            span(1., 3., 9., false),
            span(2., 3., 7., false),
            span(10., 3., 1., false),
        ];
        assert_eq!(thin_runs(&spans), vec![1, 3]);
        // The selected one wins against a taller neighbour, either side.
        let spans = [span(0., 3., 2., true), span(1., 3., 9., false)];
        assert_eq!(thin_runs(&spans), vec![0]);
        let spans = [span(0., 3., 9., false), span(1., 3., 2., true)];
        assert_eq!(thin_runs(&spans), vec![1]);
        // Bars that just touch both stay.
        let spans = [span(0., 3., 2., false), span(3., 3., 1., false)];
        assert_eq!(thin_runs(&spans), vec![0, 1]);
    }

    #[test]
    fn lines_keep_the_first_point_and_the_last_per_column() {
        let pts = vec![(0.1, 1.), (0.5, 2.), (0.9, 3.), (1.2, 4.), (1.8, 5.), (3.0, 6.)];
        assert_eq!(thin(pts), vec![(0.1, 1.), (0.9, 3.), (1.8, 5.), (3.0, 6.)]);
    }

    #[test]
    fn the_clock_is_local() {
        assert_eq!(clock(3_600_000 * 13 + 5 * 60_000, -6 * 3600), "07:05");
    }

    #[test]
    fn followed_only_returns_workspaces_own_thread() {
        assert_eq!(followed_in(&workspace::Here::Thread("t1".into())).as_deref(), Some("t1"));
        assert_eq!(followed_in(&workspace::Here::Project("/repo".into())), None);
        assert_eq!(followed_in(&workspace::Here::Nothing), None);
        assert_eq!(followed_in(&workspace::Here::Unknown), None);
    }
}
