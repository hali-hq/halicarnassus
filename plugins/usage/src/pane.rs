//! The Token usage pane: a thread's turns laid out vertically in chronological
//! order, with stacked horizontal bars, a continuous prompt-cache rail, inline
//! idle-gap and compaction dividers, and synchronized vertical context and
//! cumulative-cost curves.
//!
//! What a pane shows is in its reference (`hal.usage:<id>`, see [`Source`]),
//! so the layout keeps it across restarts: a thread, or `follow` (the thread
//! you're in, as it changes). The header's menu switches between them
//! (`hal.layouts`' `show-instead`).

use std::collections::HashSet;

use hal_sdk::{util::format_tokens, workspace, *};

use crate::{
    KIND, LAYOUTS, PANE_TITLE, UsagePlugin, display_cost, display_signed_cost,
    model::{self, BarId, MarkerKind, Tokens, Usage},
    overview::{OverviewState, format_count, format_tokens_big, plural},
    sub_tokens, timeline,
};

const LAUNCHER: &str = "new";
pub(crate) const OVERVIEW: &str = "overview";
pub(crate) const FOLLOW: &str = "follow";
pub(crate) const ALLOWANCE: &str = "allowance";

/// Threads listed in the menu.
const MENU_THREADS: usize = 15;
/// Colors of the stacked parts: read, written, uncached input, output,
/// and a cost with no tokens to split it by.
pub(crate) const PART_COLORS: [&str; 5] = ["success", "warning", "info", "accent", "text-faint"];
pub(crate) const PART_NAMES: [&str; 5] =
    ["cache read", "cache written", "uncached input", "output", "cost"];

/// What a pane shows, as its reference's id says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// `new`: the launcher, which opens the cross-thread overview once drawn.
    Launcher,
    /// `overview` or an empty id: cross-thread cost, tokens and charts across all threads.
    #[default]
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
            LAUNCHER => Source::Launcher,
            "" | OVERVIEW => Source::Overview,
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
/// share selection, expanded turns or units, and workspace switches don't reset them.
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
    /// The marker picked with the marker keys or by clicking a divider
    /// (an index into `usage.markers`); picking a bar drops it.
    marker: Option<usize>,
    selected: Option<BarId>,
    expanded: HashSet<usize>,
    /// The timeline card's inner width, as last drawn.
    width: f64,
    /// Bumped whenever `expanded` changes.
    expanded_rev: u64,
    /// The timeline card as last built, and what it was built from: a thread
    /// streaming renders the pane often with nothing new to show.
    pub(crate) chart: Option<(ChartKey, El)>,
    /// The host vector scene name currently uploaded for this pane.
    pub(crate) scene: Option<String>,
}

/// What a pane's vertical timeline card depends on: data version, dollars or
/// tokens, rounded width, selection, picked marker, expanded turns, and UTC offset.
pub(crate) type ChartKey = (u64, bool, u32, Option<BarId>, Option<usize>, u64, i32);

/// The vector scene name of pane `key`'s timeline curves and gridlines.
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

/// Visual top-to-bottom sequence of selectable bars (turns, plus inline
/// main requests under expanded turns).
fn nav_bars(usage: &Usage, expanded: &HashSet<usize>) -> Vec<BarId> {
    let mut out = Vec::with_capacity(usage.turns.len());
    for (ti, turn) in usage.turns.iter().enumerate() {
        out.push(BarId { turn: ti, request: None });
        if expanded.contains(&ti) {
            for (ri, _) in turn.main_requests() {
                out.push(BarId { turn: ti, request: Some(ri) });
            }
        }
    }
    out
}

impl PaneView {
    /// Drop cached timeline nodes and clear any uploaded vector scene on the host.
    fn clear_timeline(&mut self) {
        self.chart = None;
        if let Some(scene) = self.scene.take() {
            host::clear_vector_scene(&scene);
        }
    }

    /// Pick the next (or previous) marker: from the one picked, else from
    /// the selected bar's time.
    fn step_marker(&mut self, usage: &Usage, forward: bool) -> Option<usize> {
        let n = usage.markers.len();
        if n == 0 {
            return None;
        }
        let from = self.marker.or_else(|| {
            let sel = self.selected?;
            let turn = usage.turns.get(sel.turn)?;
            let at_ms = match sel.request {
                Some(ri) => turn.requests.get(ri).map_or(turn.end_ms, |r| r.at_ms),
                None => turn.end_ms,
            };
            let after = usage.markers.partition_point(|m| m.at_ms <= at_ms);
            if forward { after.checked_sub(1) } else { Some(after) }
        });
        let next = match (from, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(m), true) => (m + 1).min(n - 1),
            (Some(m), false) => m.min(n).saturating_sub(1),
        };
        self.marker = Some(next);
        self.selected = None;
        Some(next)
    }
}

/// The key labels the pane shows, read before it borrows its state.
pub(crate) struct Labels {
    pub(crate) expand: String,
    pub(crate) goto: String,
    pub(crate) units: String,
    pub(crate) follow: String,
    pub(crate) this_thread: String,
    pub(crate) overview: String,
    pub(crate) menu: String,
    pub(crate) hints: Vec<(String, &'static str)>,
}

impl UsagePlugin {
    pub(crate) fn pane(&mut self, view: &ViewInfo) -> El {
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
                pane.clear_timeline();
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
        self.sync_keys();
        if std::mem::take(&mut self.focus_next) {
            host::focus_view_itself(view.id);
        }
        let labels = Self::labels();
        if source == Source::Overview {
            return self.overview_pane(view, &key, menu, tokens, &labels);
        }
        if source == Source::Allowance {
            return self.allowance_pane(view, &key, &labels);
        }
        let thread = source.thread();
        let header = Self::header(&source, thread.as_deref(), menu, tokens, &labels);
        let moved = self.panes.get(view.id).is_some_and(|p| p.thread != thread);
        let (main_area, inspector) = match thread {
            None => {
                if let Some(pane) = self.panes.get_mut(view.id) {
                    pane.clear_timeline();
                    pane.thread = None;
                    pane.selected = None;
                    pane.marker = None;
                }
                (
                    div().flex_1().min_h_0().scroll_y().child(message(
                        "No thread to show.",
                        Some("Go to a thread, or pick one in the menu above."),
                    )),
                    None,
                )
            }
            Some(thread) => {
                if host::thread(&thread).is_none()
                    && host::archived_threads().iter().any(|a| a.id == thread)
                {
                    if let Some(pane) = self.panes.get_mut(view.id) {
                        pane.clear_timeline();
                        pane.thread = None;
                        pane.selected = None;
                        pane.marker = None;
                    }
                    (
                        div().flex_1().min_h_0().scroll_y().child(archived_thread_message(&thread)),
                        None,
                    )
                } else {
                    self.data(&thread);
                    self.thread_body(view, &key, &thread, &labels)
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
            .child(main_area)
            .when_some(inspector, El::child)
            .child(keys::hint_bar(host::focused_view() == Some(view.id), || labels.hints))
    }

    fn labels() -> Labels {
        let key = keys::label;
        let nav_bars_hint = format!(
            "{}{} / {}{}",
            key("menu-up"),
            key("menu-down"),
            key("list-down"),
            key("list-up")
        );
        Labels {
            expand: key("expand"),
            goto: key("goto"),
            units: key("units"),
            follow: key("follow"),
            this_thread: key("this-thread"),
            overview: key("overview"),
            menu: key("menu"),
            hints: vec![
                (key("overview"), "overview"),
                (nav_bars_hint, "bars"),
                (format!("{}{}", key("prev-marker"), key("next-marker")), "markers"),
                (key("expand"), "expand"),
                (key("goto"), "go to message"),
                (key("units"), "$/tokens"),
                (key("menu"), "threads"),
            ],
        }
    }

    fn header(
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
            .child(div().max_w(320.).min_w_0().truncate().medium().child(title))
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
                    .cursor_pointer()
                    .tooltip(format!("Bars in dollars or tokens ({})", labels.units))
                    .on_click(action("units", ""))
                    .child(units("$", !show_tokens))
                    .child(units("Tokens", show_tokens)),
            )
    }

    fn thread_body(
        &mut self,
        view: &ViewInfo,
        pane_key: &str,
        thread: &str,
        labels: &Labels,
    ) -> (El, Option<El>) {
        // Inner width of the timeline card (pane width minus 2×12px padding and 2px card border).
        let width = if view.width > 0. { f64::from(view.width) - 26. } else { 800. };
        let Some(data) = self.threads.get(thread) else { return (div().flex_1(), None) };
        let Some(pane) = self.panes.get_mut(view.id) else { return (div().flex_1(), None) };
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
        pane.width = width.max(260.);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped positive pane width fits in u32"
        )]
        let inner_w = pane.width.round().clamp(260., 16_384.) as u32;
        let usage = &data.usage;

        let mut top_section = div().flex_none().flex_col().gap(8.);
        if data.fake {
            top_section = top_section.child(
                div()
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .bg(faded("warning", 0.12))
                    .text_color("warning")
                    .child(crate::FAKE_NOTE),
            );
        }
        top_section = top_section.child(totals(usage, pane.tokens, inner_w as f32));
        if let Some(note_text) = note(usage) {
            top_section = top_section.child(div().px(2.).text_color("text-faint").child(note_text));
        }

        if usage.is_empty() {
            pane.chart = None;
            if let Some(scene) = pane.scene.take() {
                host::clear_vector_scene(&scene);
            }
            let why = if usage.timeless > 0 {
                "Its turns are from before the app recorded when they ended: only their cost is known."
            } else {
                "Nothing yet: the thread hasn't used any tokens."
            };
            let empty = div()
                .flex_1()
                .min_h_0()
                .scroll_y()
                .p(12.)
                .text_xs()
                .flex_col()
                .gap(10.)
                .child(top_section)
                .child(
                    div()
                        .p(16.)
                        .rounded(8.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .text_color("text-muted")
                        .child(why),
                );
            return (empty, None);
        }

        let target_scene = scene_name(pane_key);
        let utc_offset = host::utc_offset();
        let key: ChartKey = (
            data.version,
            pane.tokens,
            inner_w,
            pane.selected,
            pane.marker,
            pane.expanded_rev,
            utc_offset,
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
                let chart = timeline::render_card(&timeline::CardParams {
                    usage,
                    expanded: &pane.expanded,
                    selected: pane.selected,
                    picked_marker: pane.marker,
                    show_tokens: pane.tokens,
                    inner_w: inner_w as f32,
                    pane_key,
                    scene_name: &target_scene,
                    utc_offset,
                });
                pane.scene = Some(target_scene);
                pane.chart = Some((key, chart.clone()));
                chart
            }
        };

        let inspector = pinned_inspector(usage, pane, view.id, labels);
        let short_pane = view.height > 0. && view.height < 460.;
        let main = if short_pane {
            div()
                .flex_1()
                .min_h_0()
                .scroll_y()
                .p(12.)
                .text_xs()
                .flex_col()
                .gap(10.)
                .child(top_section)
                .child(div().min_h(260.).flex_col().child(chart))
        } else {
            div()
                .flex_1()
                .min_h_0()
                .p(12.)
                .text_xs()
                .flex_col()
                .gap(10.)
                .child(top_section)
                .child(chart)
        };
        (main, Some(inspector))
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
                self.claimed_keys = None;
            }
            "close-menu" => {
                if let Some(pane) = self.panes.get_mut(view) {
                    pane.menu = false;
                }
                self.claimed_keys = None;
            }
            "source" => self.switch(view, &Source::parse(arg)),
            // "bar:<turn>|<request or ->": select it; clicking an already-selected
            // turn expands or collapses its requests inline.
            "bar" => {
                let Some((turn, req)) = arg.split_once('|') else { return };
                let Ok(turn) = turn.parse() else { return };
                let id = BarId { turn, request: req.parse().ok() };
                let again = self.panes.get(view).is_some_and(|p| p.selected == Some(id));
                if again && id.request.is_none() {
                    self.pane_key(view, "expand", "");
                } else if let Some(pane) = self.panes.get_mut(view) {
                    pane.selected = Some(id);
                    pane.marker = None;
                }
                host::focus_view_itself(view);
            }
            // "marker:<index>": select a compaction/model-switch divider; clicking
            // the already-selected marker reveals its conversation item.
            "marker" => {
                let Ok(mi) = arg.parse::<usize>() else { return };
                let again = self.panes.get(view).is_some_and(|p| p.marker == Some(mi));
                if again {
                    self.pane_key(view, "goto", "");
                } else if let Some(pane) = self.panes.get_mut(view) {
                    pane.marker = Some(mi);
                    pane.selected = None;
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
            "expand-selected" => self.pane_key(view, "expand", ""),
            "goto-selected" => self.pane_key(view, "goto", ""),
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
        let pane_key = self.panes.key(view);
        let Some(pane) = self.panes.get_mut(view) else { return };
        let Some(thread) = pane.thread.clone() else { return };
        let Some(data) = self.threads.get(&thread) else { return };
        let usage = &data.usage;
        if usage.is_empty() {
            return;
        }
        let bars = nav_bars(usage, &pane.expanded);
        let at = pane.selected.and_then(|s| bars.iter().position(|b| *b == s));
        let pick = |pane: &mut PaneView, ix: usize| -> Option<BarId> {
            let bar = *bars.get(ix)?;
            pane.selected = Some(bar);
            pane.marker = None;
            Some(bar)
        };
        let mut scroll_id: Option<String> = None;
        match name {
            "prev" | "list-up" | "menu-up" => {
                let target =
                    at.map_or_else(|| bars.len().saturating_sub(1), |a| a.saturating_sub(1));
                if let Some(bar) = pick(pane, target) {
                    scroll_id = Some(timeline::bar_node_id(&pane_key, bar));
                }
            }
            "next" | "list-down" | "menu-down" => {
                let target = at.map_or(0, |a| (a + 1).min(bars.len().saturating_sub(1)));
                if let Some(bar) = pick(pane, target) {
                    scroll_id = Some(timeline::bar_node_id(&pane_key, bar));
                }
            }
            "first" => {
                if let Some(bar) = pick(pane, 0) {
                    scroll_id = Some(timeline::bar_node_id(&pane_key, bar));
                }
            }
            "last" => {
                if let Some(bar) = pick(pane, bars.len().saturating_sub(1)) {
                    scroll_id = Some(timeline::bar_node_id(&pane_key, bar));
                }
            }
            "expand" => {
                let Some(sel) = pane.selected else { return };
                let Some(turn) = usage.turns.get(sel.turn) else { return };
                let req_count = turn.main_requests().count();
                if pane.expanded.remove(&sel.turn) {
                    pane.expanded_rev += 1;
                    let collapsed = BarId { turn: sel.turn, request: None };
                    pane.selected = Some(collapsed);
                    scroll_id = Some(timeline::bar_node_id(&pane_key, collapsed));
                } else if req_count > 1 {
                    pane.expanded.insert(sel.turn);
                    pane.expanded_rev += 1;
                    if let Some((ri, _)) = turn.main_requests().next() {
                        let first = BarId { turn: sel.turn, request: Some(ri) };
                        pane.selected = Some(first);
                        scroll_id = Some(timeline::bar_node_id(&pane_key, first));
                    }
                } else {
                    return;
                }
            }
            "prev-marker" | "next-marker" => {
                if let Some(mi) = pane.step_marker(usage, name == "next-marker") {
                    scroll_id = timeline::picked_marker_node_id(usage, &pane_key, mi);
                }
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
            _ => return,
        }
        if let Some(id) = scroll_id {
            host::scroll_to_node(&id);
        }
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
            self.claimed_keys = None;
            host::request_render();
            return true;
        }
        if !pane.menu {
            return false;
        }
        let source = pane.source.clone();
        let thread = source.thread();
        let entries = menu_entries(&source, thread.as_deref(), &Self::labels());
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
        self.claimed_keys = None;
        host::request_render();
        true
    }

    /// Have pane `view` show `to` instead.
    pub(crate) fn switch(&mut self, view: u64, to: &Source) {
        let Some(pane) = self.panes.get_mut(view) else { return };
        pane.menu = false;
        self.claimed_keys = None;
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

/// The thread menu's rows: overview, allowance, follow, stay (while following), recent threads.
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

/// Compact KPI summary strip for the thread (matching the Overview card aesthetic).
fn totals(usage: &Usage, show_tokens: bool, inner_w: f32) -> El {
    let cache = usage.has_cache;
    let est = usage.has_estimated_usd();
    let has_sub = !usage.sub.tokens.is_empty() || usage.sub.cost.is_some_and(|c| c > 0.);
    let req_count: usize = usage.turns.iter().map(|t| t.main_requests().count()).sum();
    let compactions =
        usage.markers.iter().filter(|m| matches!(m.kind, MarkerKind::Compaction { .. })).count();
    let peak_ctx = timeline::peak_context(usage);

    let total_tokens = sub_tokens(&usage.main.tokens).saturating_add(sub_tokens(&usage.sub.tokens));
    let combined_tokens = Tokens {
        input: usage.main.tokens.input.saturating_add(usage.sub.tokens.input),
        output: usage.main.tokens.output.saturating_add(usage.sub.tokens.output),
        read: usage.main.tokens.read.saturating_add(usage.sub.tokens.read),
        w5m: usage.main.tokens.w5m.saturating_add(usage.sub.tokens.w5m),
        w1h: usage.main.tokens.w1h.saturating_add(usage.sub.tokens.w1h),
    };

    let metric = |label: &str,
                  value: String,
                  tag: Option<&str>,
                  sub: String,
                  color: &str,
                  accent_border: bool| {
        div()
            .flex_1()
            .min_w_0()
            .flex_col()
            .gap(2.)
            .px(11.)
            .py(8.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color(if accent_border { "border-strong" } else { "border" })
            .child(text(label.to_owned()).text_size(11.).text_color("text-faint"))
            .child(
                div()
                    .flex_row()
                    .items_baseline()
                    .gap(5.)
                    .child(text(value).text_base().semibold().mono().text_color(color.to_owned()))
                    .when_some(tag, |d, t| {
                        d.child(text(t.to_owned()).text_size(10.).text_color("text-faint"))
                    }),
            )
            .child(text(sub).text_size(11.).text_color("text-muted").truncate())
    };

    let cost_val = usage.cost().map_or_else(|| "—".into(), |c| display_cost(c, est));
    let cost_sub = if has_sub {
        format!(
            "main {} · sub {}",
            usage.main.cost.map_or_else(|| "—".into(), |c| display_cost(c, est)),
            usage.sub.cost.map_or_else(|| "—".into(), |c| display_cost(c, est)),
        )
    } else if req_count > 0 {
        format!(
            "{} turn{} · {} req",
            format_count(usage.turns.len() as u64),
            plural(usage.turns.len() as u64),
            format_count(req_count as u64),
        )
    } else {
        format!(
            "{} turn{}",
            format_count(usage.turns.len() as u64),
            plural(usage.turns.len() as u64),
        )
    };

    let mut cards =
        vec![metric("Cost", cost_val, est.then_some("est."), cost_sub, "text", !show_tokens)];

    if cache {
        let (saved_val, saved_color) = match usage.saved() {
            Some(s) => (display_signed_cost(s, est), if s < 0. { "danger" } else { "success" }),
            None => ("—".into(), "text-muted"),
        };
        let hit_sub = match usage.main.tokens.hit_rate() {
            Some(rate) => format!("{:.0}% cache hit rate", rate * 100.),
            None => "no cache hits".into(),
        };
        cards.push(metric("Saved by cache", saved_val, None, hit_sub, saved_color, false));
    }

    let tok_val = if total_tokens > 0 { format_tokens_big(total_tokens) } else { "—".into() };
    let tok_sub = if !combined_tokens.is_empty() {
        compact_token_line(&combined_tokens, cache)
    } else {
        "no tokens recorded".into()
    };
    cards.push(metric("Total tokens", tok_val, None, tok_sub, "text", show_tokens));

    let mut act_parts = vec![format!(
        "{} turn{}",
        format_count(usage.turns.len() as u64),
        plural(usage.turns.len() as u64),
    )];
    if req_count > 0 {
        act_parts.push(format!("{} req", format_count(req_count as u64)));
    }
    if compactions > 0 {
        act_parts.push(format!("{compactions} compact"));
    }
    if peak_ctx > 0 {
        cards.push(metric(
            "Peak context",
            format_tokens(peak_ctx),
            None,
            act_parts.join(" · "),
            "info",
            false,
        ));
    } else {
        cards.push(metric(
            "Activity",
            format!(
                "{} turn{}",
                format_count(usage.turns.len() as u64),
                plural(usage.turns.len() as u64),
            ),
            None,
            if req_count > 0 {
                format!("{} requests", format_count(req_count as u64))
            } else {
                "turn summaries only".into()
            },
            "text",
            false,
        ));
    }

    // Use a single row on wide panes and a symmetric 2-column grid on narrow panes
    // so the 4th KPI never wraps alone onto an orphan row.
    let strip = if inner_w >= 620. || cards.len() <= 2 {
        div().flex_row().gap(8.).children(cards)
    } else {
        let mut iter = cards.into_iter();
        let row1: Vec<El> = iter.by_ref().take(2).collect();
        let row2: Vec<El> = iter.collect();
        div()
            .flex_col()
            .gap(8.)
            .child(div().flex_row().gap(8.).children(row1))
            .when(!row2.is_empty(), |d| d.child(div().flex_row().gap(8.).children(row2)))
    };

    if !has_sub {
        return strip;
    }

    let mut sub_parts = Vec::new();
    if let Some(c) = usage.sub.cost {
        sub_parts.push(display_cost(c, est));
    }
    if cache && let Some(s) = usage.sub.saved {
        sub_parts.push(format!("saved {}", display_signed_cost(s, est)));
    }
    if !usage.sub.tokens.is_empty() {
        sub_parts.push(token_line(&usage.sub.tokens, cache));
    }
    div().flex_col().gap(6.).child(strip).child(
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(2.)
            .child(text("Subagents").text_size(11.).text_color("text-faint"))
            .child(
                text(sub_parts.join(" · "))
                    .text_size(11.)
                    .mono()
                    .text_color("text-muted")
                    .truncate(),
            ),
    )
}

/// Compact token breakdown for tight KPI cards (`in 1.9k · read 8.5M · wr 554k · out 120k`).
fn compact_token_line(t: &Tokens, cache: bool) -> String {
    let mut parts = vec![format!("in {}", format_tokens(t.input))];
    if cache {
        parts.push(format!("read {}", format_tokens(t.read)));
        parts.push(format!("wr {}", format_tokens(t.written())));
    }
    parts.push(format!("out {}", format_tokens(t.output)));
    parts.join(" · ")
}

/// What's missing or estimated, if anything.
pub(crate) fn note(usage: &Usage) -> Option<String> {
    if usage.is_empty() && usage.timeless == 0 {
        return None;
    }
    let mut notes = Vec::new();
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

/// A bar to draw: where it is (screen px), how tall (any unit), and
/// whether it's selected. Used by `phone.rs`'s compact timeline scene.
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

/// One point per pixel column (the last in it), and always the first.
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

/// "14:05", local time.
pub(crate) fn clock(ms: u64, utc_offset: i32) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX) + i64::from(utc_offset);
    let day = secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3600, (day % 3600) / 60)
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
        Some(ri) => {
            let k = usage
                .turns
                .get(id.turn)
                .and_then(|turn| turn.main_requests().position(|(i, _)| i == ri))
                .map_or(ri + 1, |k| k + 1);
            format!("Turn {}, request {k}", id.turn + 1)
        }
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

/// Compact inspector bar pinned at the bottom of the Thread pane so the user
/// can always inspect any selected turn, request, or marker without scrolling.
fn pinned_inspector(usage: &Usage, pane: &PaneView, view: u64, labels: &Labels) -> El {
    let action_btn = |label: &str, shortcut: &str, act: &str| {
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(8.)
            .py(3.)
            .rounded(5.)
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .cursor_pointer()
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_click(action(act, view))
            .child(label.to_owned())
            .when(!shortcut.is_empty(), |d| {
                d.child(text(shortcut.to_owned()).text_size(10.).text_color("text-faint"))
            })
    };

    let bar_frame = |content: El, buttons: El| {
        div()
            .flex_none()
            .w_full()
            .px(12.)
            .py(7.)
            .bg("surface")
            .border_t(1.)
            .border_color("border")
            .flex_row()
            .items_center()
            .justify_between()
            .gap(12.)
            .text_xs()
            .child(div().flex_1().min_w_0().overflow_hidden().child(content))
            .child(buttons)
    };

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
        let btns =
            div().flex_none().flex_row().items_center().gap(6.).when(marker.item.is_some(), |d| {
                d.child(action_btn("Go to message", &labels.goto, "goto-selected"))
            });
        return bar_frame(
            sel_text(format!("{} · {what}", clock(marker.at_ms, offset)))
                .text_color("text")
                .truncate(),
            btns,
        );
    }

    let idle_hint = || {
        bar_frame(
            text("Pick a turn (click, or ↑ ↓ / j k) to inspect tokens, expand requests, or jump to the message.")
                .text_color("text-faint"),
            div(),
        )
    };
    let Some(sel) = pane.selected else { return idle_hint() };
    let Some(turn) = usage.turns.get(sel.turn) else { return idle_hint() };

    let offset = host::utc_offset();
    let (ctx_tok, cum_cost) = timeline::bar_trend_values(usage, sel);
    let est = usage.has_estimated_usd();
    let req_count = turn.main_requests().count();
    let mut parts: Vec<String> = Vec::new();
    let has_item: bool;

    match sel.request.and_then(|ri| Some((ri, turn.requests.get(ri)?))) {
        Some((ri, r)) => {
            has_item = r.item.is_some();
            let r_est = r.rate.is_some();
            let k = turn.main_requests().position(|(i, _)| i == ri).map_or(0, |k| k + 1);
            parts.push(clock(r.at_ms, offset));
            parts.push(format!("Turn {} · req {k}/{req_count}", sel.turn + 1));
            parts.push(r.model.clone());
            if !r.tokens.is_empty() {
                parts.push(token_line(&r.tokens, usage.has_cache));
            }
            if let Some(c) = r.cost() {
                parts.push(display_cost(c, r_est));
            }
            if usage.has_cache
                && let Some(s) = r.saved()
            {
                parts.push(format!("saved {}", display_signed_cost(s, r_est)));
            }
        }
        None => {
            has_item = turn.user.is_some() || turn.requests.iter().any(|r| r.item.is_some());
            let t_est = turn.is_estimated_usd();
            parts.push(format!("{}–{}", clock(turn.start_ms, offset), clock(turn.end_ms, offset)));
            parts.push(if turn.item.is_none() {
                format!("Turn {} (running)", sel.turn + 1)
            } else {
                format!("Turn {}", sel.turn + 1)
            });
            if req_count > 0 {
                parts.push(format!("{req_count} req"));
            }
            if !turn.models.is_empty() {
                parts.push(turn.models.join(", "));
            }
            if !turn.main.tokens.is_empty() {
                parts.push(token_line(&turn.main.tokens, usage.has_cache));
            }
            if let Some(c) = turn.main.cost {
                parts.push(display_cost(c, t_est));
            }
            if usage.has_cache
                && let Some(s) = turn.main.saved
            {
                parts.push(format!("saved {}", display_signed_cost(s, t_est)));
            }
            if let Some(c) = turn.sub.cost.filter(|c| *c > 0.) {
                parts.push(format!("sub {}", display_cost(c, t_est)));
            }
            if let Some(r) = turn.rewrite() {
                parts.push(format!("cache rewrite {}", display_cost(r, t_est)));
            }
        }
    }

    let summary_text = parts.join(" · ");
    let mut trend_line = div().flex_row().items_center().gap(10.);
    if let Some(ctx) = ctx_tok {
        trend_line = trend_line.child(
            text(format!("ctx {}", format_tokens(ctx))).mono().text_size(11.).text_color("info"),
        );
    }
    if let Some(cum) = cum_cost {
        trend_line = trend_line.child(
            text(format!("cum. {}", display_cost(cum, est)))
                .mono()
                .text_size(11.)
                .text_color("accent"),
        );
    }
    let summary_col = div()
        .flex_col()
        .gap(2.)
        .min_w_0()
        .child(sel_text(summary_text.clone()).text_color("text").truncate().tooltip(summary_text))
        .when(ctx_tok.is_some() || cum_cost.is_some(), |d| d.child(trend_line));

    let is_expanded = pane.expanded.contains(&sel.turn);
    let mut btns = div().flex_none().flex_row().items_center().gap(6.);
    if req_count > 1 {
        let lbl = if is_expanded { "Collapse" } else { "Expand" };
        btns = btns.child(action_btn(lbl, &labels.expand, "expand-selected"));
    }
    if has_item {
        btns = btns.child(action_btn("Go to message", &labels.goto, "goto-selected"));
    }

    bar_frame(summary_col, btns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_round_trip_through_their_ids() {
        for source in [
            Source::Launcher,
            Source::Overview,
            Source::Allowance,
            Source::Follow,
            Source::Thread("abc-123".into()),
        ] {
            assert_eq!(Source::parse(&source.id()), source);
        }
        assert_eq!(Source::parse(""), Source::Overview);
        assert_eq!(Source::parse("new"), Source::Launcher);
        assert_eq!(Source::default(), Source::Overview);
    }

    fn span(left: f64, w: f64, h: f64, selected: bool) -> Span {
        Span { left, w, h, selected }
    }

    #[test]
    fn overlapping_bars_keep_the_tallest_or_the_selected() {
        let spans = [
            span(0., 3., 5., false),
            span(1., 3., 9., false),
            span(2., 3., 7., false),
            span(10., 3., 1., false),
        ];
        assert_eq!(thin_runs(&spans), vec![1, 3]);
        let spans = [span(0., 3., 2., true), span(1., 3., 9., false)];
        assert_eq!(thin_runs(&spans), vec![0]);
        let spans = [span(0., 3., 9., false), span(1., 3., 2., true)];
        assert_eq!(thin_runs(&spans), vec![1]);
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

    #[test]
    fn nav_bars_includes_inline_requests_only_for_expanded_turns() {
        let (raw, users) = crate::fixture::build(1_700_000_000_000);
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = crate::input_from("fixture", "hal.claude", false, &raw, &turn_log, &[], users);
        let usage = model::build(&input);

        let collapsed = nav_bars(&usage, &HashSet::new());
        assert_eq!(collapsed.len(), 6);
        assert!(collapsed.iter().all(|b| b.request.is_none()));

        let mut expanded = HashSet::new();
        expanded.insert(0); // Turn 1 has 6 main requests.
        let with_turn0 = nav_bars(&usage, &expanded);
        assert_eq!(with_turn0.len(), 6 + 6);
        assert_eq!(with_turn0[0], BarId { turn: 0, request: None });
        assert_eq!(with_turn0[1], BarId { turn: 0, request: Some(0) });
        assert_eq!(with_turn0[7], BarId { turn: 1, request: None });
    }

    #[test]
    fn bar_tip_numbers_main_requests_skipping_subagents() {
        let (raw, users) = crate::fixture::build(1_700_000_000_000);
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = crate::input_from("fixture", "hal.claude", false, &raw, &turn_log, &[], users);
        let usage = model::build(&input);
        // Turn 2 has 1 main, 3 subagents, then 2 main requests: raw index 4 is main request #2.
        let second_main_ri = usage.turns[1].main_requests().nth(1).unwrap().0;
        assert!(second_main_ri > 1);
        let tip = bar_tip(&usage, BarId { turn: 1, request: Some(second_main_ri) });
        assert!(tip.starts_with("Turn 2, request 2\n"), "unexpected tip: {tip}");
    }

    #[test]
    fn step_marker_clamps_out_of_bounds_index_when_markers_shrink() {
        let (raw, users) = crate::fixture::build(1_700_000_000_000);
        let turn_log = hal_sdk::ThreadTurnLog {
            turns: Vec::new(),
            request_turns: Vec::new(),
            turn_summary_turns: Vec::new(),
            forked_from_item: None,
        };
        let input = crate::input_from("fixture", "hal.claude", false, &raw, &turn_log, &[], users);
        let usage = model::build(&input);
        let mut pane = PaneView { marker: Some(999), ..PaneView::default() };
        let stepped = pane.step_marker(&usage, false);
        assert_eq!(stepped, Some(usage.markers.len() - 1));
    }
}
