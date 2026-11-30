//! Read-only touch layout for `hal.agents` on phones and tablets
//! (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Designed for the right-hand conversation Panels pane (308–420 dp wide):
//! - Never repeats the pane header's `"Agents"` title or project eyebrow.
//! - Uses `view.thread` (falling back to the `"thread"` prop) with isolated
//!   per-view state capped at [`MAX_REMOTE_PANES`] (LRU) so desktop drawer
//!   state and `ViewsChanged` pruning never interfere.
//! - Every interactive control meets the 44 px minimum touch target, with no
//!   hover states, overlays, keyboard hints or desktop tooltips. The one
//!   mutation is Stop on a running agent's detail view (`phone:stop`), the
//!   same `host::stop_task` the Mac's Stop button sends, with no confirm step
//!   (the Mac has none); it reads "Stopping…" until the task's status moves.
//! - Bounds list rows, titles, tool steps, prompt previews, and result text so
//!   wire trees stay well below `MAX_TREE_BYTES` (1 MiB).

use std::collections::HashMap;

use hal_sdk::*;

use crate::{
    Agent, Status, agent_metadata, clip, doing_text, duration, short_count, status_info, title,
};

/// Cap on remote phone/tablet view states kept in memory (matches host 64-view cap).
pub(crate) const MAX_REMOTE_PANES: usize = 64;
/// Agents rendered per page in the phone list before "Show more".
pub(crate) const AGENT_PAGE: usize = 40;
/// Hard cap on agents rendered in one phone list tree.
pub(crate) const MAX_LIST_LIMIT: usize = 200;
/// Latest tool steps shown in detail view by default.
pub(crate) const STEPS_DEFAULT: usize = 15;
/// Additional earlier steps revealed per tap of "Show earlier steps".
pub(crate) const STEPS_STEP: usize = 25;
/// Hard cap on tool steps rendered in one phone tree.
pub(crate) const STEPS_MAX: usize = 80;
/// Maximum characters for a row title in the list view.
const ROW_TITLE_CHARS: usize = 240;
/// Maximum characters for the selectable title in the detail view.
const DETAIL_TITLE_CHARS: usize = 500;
/// Maximum characters for the live "doing" tool line.
const DOING_CHARS: usize = 300;
/// Prompt characters shown before the "Show full prompt" toggle.
pub(crate) const PROMPT_PREVIEW_CHARS: usize = 600;
/// Maximum prompt characters shown when expanded.
pub(crate) const PROMPT_MAX_CHARS: usize = 4000;
/// Maximum result characters shown in the detail view.
pub(crate) const RESULT_MAX_CHARS: usize = 4000;
/// How long the Copy button shows "Copied".
pub(crate) const COPIED_MS: u32 = 1500;
/// How long "Stopping…" waits for the task to stop before Stop is offered again.
pub(crate) const STOPPING_MS: u32 = 10_000;
/// Codex background launch receipt that a later final answer replaces.
const LAUNCH_RECEIPT: &str = "Agent launched";

pub(crate) fn is_touch_form_factor(ff: FormFactor) -> bool {
    matches!(ff, FormFactor::Phone | FormFactor::Tablet)
}

/// Per-view state for a remote phone or tablet mount, isolated from desktop's
/// `open` and `saved` maps.
pub(crate) struct RemotePane {
    pub(crate) thread: String,
    /// Open agent's transcript item id (`None` = list view).
    pub(crate) open: Option<u64>,
    /// Show only running agents in the list.
    pub(crate) running_only: bool,
    /// Agents shown before "Show more".
    pub(crate) list_limit: usize,
    /// Tool steps shown before "Show earlier steps".
    pub(crate) steps_limit: usize,
    /// Whether the prompt card is expanded past [`PROMPT_PREVIEW_CHARS`].
    pub(crate) full_prompt: bool,
    /// Pending timer token while the Copy button shows "Copied".
    pub(crate) copied_token: Option<String>,
    /// Stop was tapped: the task id and the timer token that gives up waiting.
    pub(crate) stopping: Option<(String, String)>,
    pub(crate) last_used: u64,
}

impl RemotePane {
    fn new(thread: String, tick: u64) -> Self {
        Self {
            thread,
            open: None,
            running_only: false,
            list_limit: AGENT_PAGE,
            steps_limit: STEPS_DEFAULT,
            full_prompt: false,
            copied_token: None,
            stopping: None,
            last_used: tick,
        }
    }

    fn reset_for_thread(&mut self, thread: String) {
        self.thread = thread;
        self.open = None;
        self.running_only = false;
        self.list_limit = AGENT_PAGE;
        self.steps_limit = STEPS_DEFAULT;
        self.full_prompt = false;
        self.copied_token = None;
        self.stopping = None;
    }

    fn open_agent(&mut self, item: u64) {
        self.open = Some(item);
        self.steps_limit = STEPS_DEFAULT;
        self.full_prompt = false;
        self.copied_token = None;
    }

    fn close_agent(&mut self) {
        self.open = None;
        self.steps_limit = STEPS_DEFAULT;
        self.full_prompt = false;
        self.copied_token = None;
    }
}

/// Insert or touch `view_id` in `panes`, evicting the least-recently-used entry past `cap`.
pub(crate) fn touch_remote<'a>(
    panes: &'a mut HashMap<u64, RemotePane>,
    tick: &mut u64,
    view_id: u64,
    thread: &str,
    cap: usize,
) -> &'a mut RemotePane {
    *tick = tick.saturating_add(1);
    let now = *tick;
    if !panes.contains_key(&view_id)
        && panes.len() >= cap
        && let Some(oldest) = panes.iter().min_by_key(|(_, p)| p.last_used).map(|(&id, _)| id)
    {
        panes.remove(&oldest);
    }
    let pane = panes.entry(view_id).or_insert_with(|| RemotePane::new(thread.to_owned(), now));
    pane.last_used = now;
    if pane.thread != thread {
        pane.reset_for_thread(thread.to_owned());
    }
    pane
}

/// Handle a phone/tablet tap action on `view_id`. Returns `true` if the action was
/// recognized.
pub(crate) fn handle_action(
    pane: &mut RemotePane,
    thread: &str,
    agents: &[Agent],
    action: &str,
) -> bool {
    if let Some(item) = action.strip_prefix("phone:open:") {
        if let Ok(item) = item.parse::<u64>()
            && agents.iter().any(|a| a.call.item == item)
        {
            pane.open_agent(item);
        }
        return true;
    }
    match action {
        "phone:back" => {
            pane.close_agent();
            true
        }
        "phone:toggle-running" => {
            pane.running_only = !pane.running_only;
            pane.list_limit = AGENT_PAGE;
            true
        }
        "phone:more" => {
            pane.list_limit = pane.list_limit.saturating_add(AGENT_PAGE).min(MAX_LIST_LIMIT);
            true
        }
        "phone:more-steps" => {
            pane.steps_limit = pane.steps_limit.saturating_add(STEPS_STEP).min(STEPS_MAX);
            true
        }
        "phone:toggle-prompt" => {
            pane.full_prompt = !pane.full_prompt;
            true
        }
        "phone:stop" => {
            if let Some(item) = pane.open
                && let Some(task) = agents
                    .iter()
                    .find(|a| a.call.item == item)
                    .and_then(|a| a.task.as_ref())
                    .filter(|t| can_stop(t))
            {
                host::stop_task(thread, &task.id);
                let token = timer_token("phone-stopping");
                host::set_timer(STOPPING_MS, &token);
                pane.stopping = Some((task.id.clone(), token));
            }
            true
        }
        "phone:copy-result" => {
            if let Some(item) = pane.open
                && let Some(agent) = agents.iter().find(|a| a.call.item == item)
                && let Some(text) = full_result_text(thread, agent)
            {
                host::copy_to_clipboard(&text);
                let token = timer_token("phone-copied");
                host::set_timer(COPIED_MS, &token);
                pane.copied_token = Some(token);
            }
            true
        }
        _ => false,
    }
}

/// Whether the phone offers Stop: the agent's task is running.
///
/// The Mac also asks the provider (`subagent::Details::can_stop`), but that
/// lookup only answers views in `host::views()`, which has no phone views.
/// Every provider's answer comes to the same thing: Claude Code says yes while
/// the task runs, Codex while its child does (a task that outlives its session
/// is marked stopped), and Antigravity and Local run no tasks.
pub(crate) fn can_stop(task: &BackgroundTask) -> bool {
    task.status == "running"
}

/// Render the phone/tablet view for `thread`'s subagents.
pub(crate) fn render(
    view_id: u64,
    pane: &RemotePane,
    agents: &[Agent],
    now: u64,
    result_of: impl Fn(&Agent) -> Option<String>,
) -> El {
    if let Some(item) = pane.open
        && let Some(agent) = agents.iter().find(|a| a.call.item == item)
    {
        return detail_view(view_id, pane, agent, now, result_of(agent));
    }
    list_view(view_id, pane, agents, now)
}

/// Full result text for `agent` across all providers (Claude Code, Codex,
/// Antigravity, Local), unclipped for Copy.
pub(crate) fn full_result_text(thread: &str, agent: &Agent) -> Option<String> {
    let report = agent.task.as_ref().and_then(|t| host::task_report(thread, &t.id));
    let call_output = agent.call.output.as_ref().map(|(s, _)| s.as_str());
    let summary = agent.task.as_ref().and_then(|t| t.summary.as_deref());
    let has_output_file = agent.task.as_ref().is_some_and(|t| t.output_file.is_some());
    pick_result_text(
        agent.background(),
        has_output_file,
        agent.status,
        report.as_deref(),
        call_output,
        summary,
    )
}

/// Pure selection of an agent's result text (testable without host calls).
///
/// For background agents, Claude Code keeps its launch receipt in `call.output`
/// and populates `task.output_file` + `task_report` / `task.summary`, whereas
/// Codex replaces `call.output` with its final answer (without `output_file`).
pub(crate) fn pick_result_text(
    background: bool,
    has_output_file: bool,
    status: Status,
    report: Option<&str>,
    call_output: Option<&str>,
    summary: Option<&str>,
) -> Option<String> {
    if let Some(r) = report.filter(|s| !s.trim().is_empty()) {
        return Some(r.to_owned());
    }
    if background {
        if status == Status::Running {
            return None;
        }
        if !has_output_file
            && let Some(s) =
                call_output.filter(|s| !s.trim().is_empty() && s.trim() != LAUNCH_RECEIPT)
        {
            return Some(s.to_owned());
        }
        return summary.filter(|s| !s.trim().is_empty()).map(str::to_owned);
    }
    if let Some(s) = call_output.filter(|s| !s.trim().is_empty()) {
        return Some(s.to_owned());
    }
    if status != Status::Running {
        return summary.filter(|s| !s.trim().is_empty()).map(str::to_owned);
    }
    None
}

fn list_view(view_id: u64, pane: &RemotePane, agents: &[Agent], now: u64) -> El {
    if agents.is_empty() {
        return div()
            .size_full()
            .flex_col()
            .gap(6.)
            .p(20.)
            .child(text("No subagents yet").text_size(14.).medium().text_color("text-muted"))
            .child(
                text(
                    "When this conversation starts a subagent, its status, steps and result \
                     appear here.",
                )
                .text_size(13.)
                .text_color("text-faint"),
            );
    }

    let total = agents.len();
    let running = agents.iter().filter(|a| a.status == Status::Running).count();
    let failed = agents.iter().filter(|a| a.status == Status::Failed).count();
    // Auto-clear the Active filter once nothing is running so the list never looks empty.
    let active_filter = pane.running_only && running > 0;
    let show_filter = running > 0 && running < total;

    let mut summary = div().flex_row().items_center().gap(6.).flex_1().min_w_0();
    if running > 0 {
        summary = summary.child(spinner()).child(
            text(if running == total {
                format!("{running} working")
            } else {
                format!("{running} working · {total} total")
            })
            .text_size(13.)
            .text_color("text-muted")
            .truncate(),
        );
    } else {
        let plural = if total == 1 { "" } else { "s" };
        let label = if failed > 0 {
            format!("{total} agent{plural} · {failed} failed")
        } else {
            format!("{total} agent{plural}")
        };
        summary = summary.child(
            text(label)
                .text_size(13.)
                .text_color(if failed > 0 { "danger" } else { "text-muted" })
                .truncate(),
        );
    }

    let mut bar = div()
        .flex_none()
        .min_h(48.)
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(14.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .child(summary);
    if show_filter {
        bar = bar.child(touch_chip("Active", active_filter, "phone:toggle-running"));
    }

    let visible: Vec<&Agent> = if active_filter {
        agents.iter().filter(|a| a.status == Status::Running).collect()
    } else {
        agents.iter().collect()
    };
    let limit = pane.list_limit.min(MAX_LIST_LIMIT);
    let hidden = visible.len().saturating_sub(limit);

    let mut body = div()
        .id(format!("phone-agents-rows:{view_id}"))
        .flex_col()
        .scroll_y()
        .flex_1()
        .min_h_0()
        .pb(20.);
    for agent in visible.iter().take(limit) {
        body = body.child(agent_row(agent, now));
    }
    if hidden > 0 && limit < MAX_LIST_LIMIT {
        let can_show = hidden.min(MAX_LIST_LIMIT.saturating_sub(limit));
        body = body.child(load_more_row(format!("Show more ({can_show} more)"), "phone:more"));
    } else if hidden > 0 {
        body = body.child(
            text(format!("Showing newest {limit} of {} agents", visible.len()))
                .text_size(12.)
                .text_color("text-faint")
                .px(14.)
                .py(12.),
        );
    }

    div().size_full().flex_col().child(bar).child(body)
}

fn agent_row(agent: &Agent, now: u64) -> El {
    let call = &agent.call;
    let (status_label, status_color) = status_info(agent.status);
    let meta = agent_metadata(agent, status_label, now);
    let doing = doing_text(agent);
    let leading = if agent.status == Status::Running {
        div().flex_none().w(16.).pt(4.).flex_row().justify_center().child(spinner())
    } else {
        div().flex_none().w(16.).pt(3.).child(
            icon("bot").size(15.).text_color(if agent.status == Status::Failed {
                "danger"
            } else {
                "text-faint"
            }),
        )
    };

    let mut meta_row = div().flex_row().flex_wrap().items_center().gap(6.);
    meta_row = meta_row.child(
        div()
            .flex_row()
            .items_center()
            .gap(5.)
            .child(div().flex_none().size(6.).rounded_full().bg(status_color))
            .child(text(meta.join(" · ")).text_size(12.5).text_color("text-faint")),
    );
    if !call.kind.is_empty() {
        meta_row = meta_row.child(chip_badge(&call.kind));
    }

    let mut col = div()
        .flex_1()
        .min_w_0()
        .flex_col()
        .gap(4.)
        .child(
            text(clip(&title(call), ROW_TITLE_CHARS))
                .text_size(15.)
                .medium()
                .line_height(1.3)
                .text_color("text"),
        )
        .child(meta_row);

    if let Some(doing) = doing {
        col = col.child(
            text(clip(&doing, DOING_CHARS))
                .text_size(12.5)
                .mono()
                .text_color("text-muted")
                .truncate(),
        );
    }

    div()
        .min_h(56.)
        .flex_row()
        .items_start()
        .gap(10.)
        .px(14.)
        .py(11.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("phone:open:{}", call.item))
        .child(leading)
        .child(col)
        .child(
            div()
                .flex_none()
                .pt(3.)
                .child(icon("chevron-right").size(15.).text_color("text-faint")),
        )
}

fn detail_bar(status: Status) -> El {
    let (status_label, status_color) = status_info(status);
    let back = div()
        .min_h(44.)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .rounded(ui::CONTROL_RADIUS)
        .on_click("phone:back")
        .child(icon("arrow-left").size(16.).text_color("accent"))
        .child(text("All agents").text_size(14.).medium().text_color("accent"));

    let status_badge = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .rounded(ui::BADGE_RADIUS)
        .bg(match status {
            Status::Running => "accent-soft",
            Status::Failed => "danger-soft",
            Status::Done | Status::Stopped => "surface",
        })
        .child(if status == Status::Running {
            spinner()
        } else {
            div().flex_none().size(6.).rounded_full().bg(status_color)
        })
        .child(text(status_label).text_size(12.5).medium().text_color(match status {
            Status::Running => "accent",
            Status::Failed => "danger",
            Status::Done => "success",
            Status::Stopped => "text-muted",
        }));

    div()
        .flex_none()
        .min_h(48.)
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .pl(6.)
        .pr(14.)
        .py(2.)
        .border_b(1.)
        .border_color("border")
        .child(back)
        .child(status_badge)
}

fn detail_view(
    view_id: u64,
    pane: &RemotePane,
    agent: &Agent,
    now: u64,
    result: Option<String>,
) -> El {
    let call = &agent.call;
    let mut body = div()
        .id(format!("phone-agent-detail:{view_id}:{}", call.item))
        .flex_col()
        .scroll_y()
        .flex_1()
        .min_h_0()
        .p(14.)
        .pb(28.)
        .gap(14.);

    let mut header = div().flex_col().gap(8.).child(
        sel_text(clip(&title(call), DETAIL_TITLE_CHARS))
            .text_size(17.)
            .semibold()
            .line_height(1.3)
            .text_color("text"),
    );

    let mut badges = Vec::new();
    if !call.kind.is_empty() {
        badges.push(chip_badge(&call.kind));
    }
    if !call.model.is_empty() {
        badges.push(chip_badge(&call.model));
    }
    if !call.effort.is_empty() {
        badges.push(chip_badge(&call.effort));
    }
    if agent.background() {
        badges.push(chip_badge("background"));
    }
    if !badges.is_empty() {
        header = header.child(div().flex_row().flex_wrap().gap(6.).children(badges));
    }

    let stats = detail_stats(agent, now);
    if !stats.is_empty() {
        header = header.child(text(stats.join(" · ")).text_size(12.5).text_color("text-faint"));
    }
    body = body.child(header);

    if let Some(task) = agent.task.as_ref().filter(|t| can_stop(t)) {
        let stopping = pane.stopping.as_ref().is_some_and(|(id, _)| *id == task.id);
        body = body.child(stop_button(stopping));
    }

    if let Some(doing) = doing_text(agent) {
        body =
            body.child(
                div()
                    .flex_col()
                    .gap(6.)
                    .p(12.)
                    .rounded(ui::CARD_RADIUS)
                    .bg("surface")
                    .border(1.)
                    .border_color("border")
                    .child(
                        div().flex_row().items_center().gap(6.).child(spinner()).child(
                            text("Working on").text_size(12.).semibold().text_color("accent"),
                        ),
                    )
                    .child(
                        sel_text(clip(&doing, DOING_CHARS))
                            .text_size(13.)
                            .mono()
                            .line_height(1.4)
                            .text_color("text"),
                    ),
            );
    }

    body = body.child(steps_section(agent, pane.steps_limit));

    if !call.prompt.trim().is_empty() {
        body = body.child(prompt_section(&call.prompt, pane.full_prompt));
    }

    if let Some(full) = result {
        body = body.child(result_section(agent.status, &full, pane.copied_token.is_some()));
    }

    div().size_full().flex_col().child(detail_bar(agent.status)).child(body)
}

fn detail_stats(agent: &Agent, now: u64) -> Vec<String> {
    let mut stats = Vec::new();
    let tools = agent.task.as_ref().and_then(|t| t.tool_uses).unwrap_or_else(|| {
        agent.call.steps.iter().filter(|s| matches!(s, SubStep::Tool(_))).count() as u64
    });
    if tools > 0 {
        stats.push(format!("{tools} tool{}", if tools == 1 { "" } else { "s" }));
    }
    if let Some(tokens) = agent.task.as_ref().and_then(|t| t.tokens) {
        stats.push(format!("{} tokens", short_count(tokens)));
    }
    if let Some(task) = &agent.task {
        let end = task.ended_at.unwrap_or(now);
        stats.push(duration(end.saturating_sub(task.started_at)));
    }
    stats
}

fn steps_section(agent: &Agent, steps_limit: usize) -> El {
    let tools: Vec<&SubTool> = agent
        .call
        .steps
        .iter()
        .filter_map(|s| match s {
            SubStep::Tool(t) => Some(t),
            SubStep::Text(_) => None,
        })
        .collect();
    let total = tools.len();
    let shown = &tools[total.saturating_sub(steps_limit)..];
    let hidden = total.saturating_sub(shown.len());

    let heading_text = if total == 0 {
        "Steps".to_owned()
    } else if hidden > 0 {
        format!("Latest steps ({} of {total})", shown.len())
    } else {
        format!("Steps ({total})")
    };

    let mut section = div()
        .flex_col()
        .gap(6.)
        .child(text(heading_text).text_size(12.).semibold().text_color("text-faint"));

    if shown.is_empty() {
        let note = if agent.status == Status::Running {
            "Waiting for tool steps…"
        } else {
            "No tool steps recorded."
        };
        return section.child(text(note).text_size(13.).text_color("text-faint"));
    }

    if hidden > 0 && steps_limit < STEPS_MAX {
        let can_reveal = hidden.min(STEPS_MAX.saturating_sub(steps_limit));
        section = section.child(load_more_row(
            format!("Show earlier steps ({can_reveal} more)"),
            "phone:more-steps",
        ));
    } else if hidden > 0 {
        section = section.child(
            text(format!("{hidden} earlier steps omitted")).text_size(12.).text_color("text-faint"),
        );
    }

    let mut card = div()
        .flex_col()
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border(1.)
        .border_color("border")
        .overflow_hidden();
    for (ix, step) in shown.iter().enumerate() {
        let (mark, color) = match step.status {
            SubStatus::Running => ("•", "accent"),
            SubStatus::Failed => ("✗", "danger"),
            SubStatus::Done => ("✓", "success"),
        };
        let is_last = ix + 1 == shown.len();
        let mut content = div()
            .flex_1()
            .min_w_0()
            .flex_col()
            .gap(2.)
            .child(text(step.name.clone()).text_size(13.).medium().text_color("text"));
        if !step.summary.trim().is_empty() {
            content = content.child(
                text(clip(&step.summary, 240))
                    .text_size(12.)
                    .mono()
                    .line_height(1.35)
                    .text_color("text-muted"),
            );
        }
        card = card.child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .px(12.)
                .py(9.)
                .when(!is_last, |d| d.border_b(1.).border_color("border"))
                .child(div().flex_none().w(12.).pt(1.).text_size(13.).text_color(color).child(mark))
                .child(content),
        );
    }
    section.child(card)
}

fn prompt_section(prompt: &str, expanded: bool) -> El {
    let exceeds_preview = prompt.chars().nth(PROMPT_PREVIEW_CHARS).is_some();
    let exceeds_max = expanded && prompt.chars().nth(PROMPT_MAX_CHARS).is_some();
    let limit = if expanded { PROMPT_MAX_CHARS } else { PROMPT_PREVIEW_CHARS };
    let shown = clip(prompt, limit);

    let mut section = div()
        .flex_col()
        .gap(6.)
        .child(text("Prompt").text_size(12.).semibold().text_color("text-faint"))
        .child(
            div()
                .p(12.)
                .rounded(ui::CARD_RADIUS)
                .bg("surface")
                .border(1.)
                .border_color("border")
                .child(sel_text(shown).text_size(13.5).line_height(1.45).text_color("text-muted")),
        );
    if exceeds_max {
        section = section.child(
            text("Truncated to 4,000 characters for display.")
                .text_size(12.)
                .text_color("text-faint"),
        );
    }
    if exceeds_preview {
        let label = if expanded { "Show less" } else { "Show full prompt" };
        section = section.child(load_more_row(label.to_owned(), "phone:toggle-prompt"));
    }
    section
}

fn result_section(status: Status, full: &str, copied: bool) -> El {
    let failed = status == Status::Failed;
    let truncated = full.chars().nth(RESULT_MAX_CHARS).is_some();
    let shown = clip(full, RESULT_MAX_CHARS);

    let copy_btn = div()
        .min_h(44.)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .rounded(ui::CONTROL_RADIUS)
        .on_click("phone:copy-result")
        .child(icon(if copied { "check" } else { "copy" }).size(15.).text_color(if copied {
            "success"
        } else {
            "text-muted"
        }))
        .child(
            text(if copied { "Copied" } else { "Copy" })
                .text_size(13.)
                .medium()
                .text_color(if copied { "success" } else { "text-muted" }),
        );

    let header = div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .child(
            text(if failed { "Error" } else { "Result" })
                .text_size(12.)
                .semibold()
                .text_color(if failed { "danger" } else { "text-faint" }),
        )
        .child(copy_btn);

    let card = div()
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg(if failed { "danger-soft" } else { "surface" })
        .border(1.)
        .border_color(if failed { "danger" } else { "border" })
        .child(div().text_size(14.).line_height(1.45).text_color("text").child(markdown(shown)));

    let mut section = div().flex_col().gap(4.).child(header).child(card);
    if truncated {
        section = section.child(
            text("Truncated for display — tap Copy for the full text.")
                .text_size(12.)
                .text_color("text-faint"),
        );
    }
    section
}

/// Full-width destructive Stop, or "Stopping…" (not tappable) once tapped.
fn stop_button(stopping: bool) -> El {
    let button = div()
        .min_h(44.)
        .flex_row()
        .items_center()
        .justify_center()
        .gap(8.)
        .px(14.)
        .rounded(ui::CONTROL_RADIUS)
        .border(1.)
        .border_color("danger")
        .bg("danger-soft");
    if stopping {
        button
            .child(spinner())
            .child(text("Stopping…").text_size(14.).medium().text_color("danger"))
    } else {
        button
            .on_click("phone:stop")
            .child(icon("stop").size(14.).text_color("danger"))
            .child(text("Stop agent").text_size(14.).semibold().text_color("danger"))
    }
}

fn chip_badge(label: &str) -> El {
    div()
        .flex_none()
        .px(7.)
        .py(2.)
        .rounded(ui::BADGE_RADIUS)
        .bg("surface")
        .border(1.)
        .border_color("border")
        .text_size(11.5)
        .text_color("text-muted")
        .child(label.to_owned())
}

fn touch_chip(label: &str, active: bool, action: &str) -> El {
    div().min_h(44.).flex_row().items_center().justify_center().on_click(action.to_owned()).child(
        div()
            .flex_row()
            .items_center()
            .gap(5.)
            .px(12.)
            .py(6.)
            .rounded(ui::CONTROL_RADIUS)
            .bg(if active { "accent-soft" } else { "surface" })
            .border(1.)
            .border_color(if active { "accent" } else { "border" })
            .child(text(label.to_owned()).text_size(12.5).medium().text_color(if active {
                "accent"
            } else {
                "text-muted"
            })),
    )
}

fn load_more_row(label: String, action: &str) -> El {
    div()
        .min_h(44.)
        .flex_row()
        .items_center()
        .justify_center()
        .px(14.)
        .py(8.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border(1.)
        .border_color("border")
        .on_click(action.to_owned())
        .child(text(label).text_size(13.).medium().text_color("accent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Agents, Call, SECTION, SUMMARY, thread_of};

    fn make_agent(item: u64, status: Status, steps: usize) -> Agent {
        let step_list = (0..steps)
            .map(|i| {
                SubStep::Tool(SubTool {
                    id: format!("t{i}"),
                    name: "Read".into(),
                    summary: format!("src/file_{i}.rs"),
                    status: if i + 1 == steps && status == Status::Running {
                        SubStatus::Running
                    } else {
                        SubStatus::Done
                    },
                })
            })
            .collect();
        Agent {
            call: Call {
                item,
                description: format!("Inspect module {item}"),
                kind: "Explore".into(),
                prompt: "Find every caller of this function.".into(),
                model: "sonnet".into(),
                effort: "medium".into(),
                background: false,
                output: (status == Status::Done).then(|| ("Found 3 callers.".into(), false)),
                steps: step_list,
            },
            task: None,
            status,
        }
    }

    fn assert_phone_invariants(el: El) {
        let nodes = el.into_nodes();
        for node in &nodes {
            assert!(node.tooltip.is_none(), "phone tree must not contain tooltips");
            assert!(node.hover.is_empty(), "phone tree must not contain hover styles");
            assert!(
                !matches!(node.kind, NodeKind::Overlay(_) | NodeKind::TextInput(_)),
                "phone tree must not contain overlays or text inputs"
            );
            for handler in &node.on {
                assert!(
                    !handler.action.starts_with("stop:")
                        && !handler.action.starts_with("reveal:")
                        && !handler.action.starts_with("output:"),
                    "phone tree must not offer desktop/mutation action: {}",
                    handler.action
                );
                let min_h = node.style.iter().find_map(|s| match s {
                    Style::MinH(Length::Px(px)) | Style::H(Length::Px(px)) => Some(*px),
                    _ => None,
                });
                assert!(
                    min_h.is_some_and(|h| h >= 44.),
                    "clickable node `{}` must have min_h >= 44, got {:?}",
                    handler.action,
                    min_h
                );
            }
        }
    }

    fn collect_text(el: &El) -> String {
        el.clone()
            .into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(t) => Some(t.content),
                NodeKind::Markdown(m) => Some(m),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn manifest_opts_section_into_thread_scope_only() {
        let manifest = Agents::default().manifest();
        let section = manifest.panels.iter().find(|p| p.name == SECTION).expect("section panel");
        assert!(section.form_factors.contains(&FormFactor::Phone));
        assert_eq!(section.phone_scope, PanelScope::Thread);
        assert_eq!(section.icon.as_deref(), Some("bot"));

        let summary = manifest.panels.iter().find(|p| p.name == SUMMARY).expect("summary panel");
        assert!(summary.form_factors.is_empty());
    }

    #[test]
    fn thread_of_prefers_view_thread_over_props() {
        let view = ViewInfo {
            id: 1,
            surface: SECTION.into(),
            props: r#"{"thread":"prop-t"}"#.into(),
            reference: String::new(),
            width: 360.,
            height: 640.,
            form_factor: FormFactor::Phone,
            project: Some("/repo".into()),
            thread: Some("view-t".into()),
        };
        assert_eq!(thread_of(&view).as_deref(), Some("view-t"));

        let desktop = ViewInfo { thread: None, form_factor: FormFactor::Desktop, ..view };
        assert_eq!(thread_of(&desktop).as_deref(), Some("prop-t"));
    }

    #[test]
    fn lru_evicts_oldest_and_resets_on_thread_change() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        touch_remote(&mut panes, &mut tick, 1, "t1", 2).open_agent(10);
        touch_remote(&mut panes, &mut tick, 2, "t2", 2);
        touch_remote(&mut panes, &mut tick, 1, "t1", 2);
        touch_remote(&mut panes, &mut tick, 3, "t3", 2);
        assert!(panes.contains_key(&1));
        assert!(!panes.contains_key(&2));
        assert!(panes.contains_key(&3));

        let p = touch_remote(&mut panes, &mut tick, 1, "t-other", 2);
        assert_eq!(p.open, None);
    }

    #[test]
    fn pick_result_text_handles_all_providers_and_launch_receipts() {
        // Background running hides launch receipt.
        assert_eq!(
            pick_result_text(true, false, Status::Running, None, Some("Agent launched"), None),
            None
        );
        // Background finished with task report wins.
        assert_eq!(
            pick_result_text(
                true,
                true,
                Status::Done,
                Some("Final report"),
                Some("Async agent launched successfully…"),
                Some("Short"),
            )
            .as_deref(),
            Some("Final report")
        );
        // Claude Code background agent (has_output_file = true) skips call.output launch receipt
        // and falls back to task.summary when report is absent.
        assert_eq!(
            pick_result_text(
                true,
                true,
                Status::Failed,
                None,
                Some("Async agent launched successfully…"),
                Some("Agent failed: permission denied"),
            )
            .as_deref(),
            Some("Agent failed: permission denied")
        );
        // Codex background finished (has_output_file = false) uses final ToolResult when not receipt.
        assert_eq!(
            pick_result_text(true, false, Status::Done, None, Some("Codex final answer"), None)
                .as_deref(),
            Some("Codex final answer")
        );
        // Codex background finished with only launch receipt falls back to summary.
        assert_eq!(
            pick_result_text(
                true,
                false,
                Status::Done,
                None,
                Some("Agent launched"),
                Some("Task summary"),
            )
            .as_deref(),
            Some("Task summary")
        );
        // Foreground uses tool output directly.
        assert_eq!(
            pick_result_text(false, false, Status::Done, None, Some("Foreground output"), None)
                .as_deref(),
            Some("Foreground output")
        );
    }

    #[test]
    fn running_filter_auto_clears_and_list_limit_is_capped() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        let pane = touch_remote(&mut panes, &mut tick, 3, "t1", MAX_REMOTE_PANES);
        pane.running_only = true;

        // When no agents are running, running_only auto-clears instead of stranding an empty list.
        let done_agents = vec![make_agent(1, Status::Done, 2), make_agent(2, Status::Failed, 1)];
        let list = render(3, pane, &done_agents, 1000, |_| None);
        let txt = collect_text(&list);
        assert!(txt.contains("2 agents · 1 failed"));
        assert!(txt.contains("Inspect module 1"));
        assert_phone_invariants(list);

        // Repeated phone:more caps at MAX_LIST_LIMIT.
        for _ in 0..20 {
            handle_action(pane, "t1", &done_agents, "phone:more");
        }
        assert_eq!(pane.list_limit, MAX_LIST_LIMIT);
    }

    #[test]
    fn phone_list_and_detail_satisfy_touch_and_pagination_invariants() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        let pane = touch_remote(&mut panes, &mut tick, 7, "t1", MAX_REMOTE_PANES);

        let empty = render(7, pane, &[], 1000, |_| None);
        assert!(collect_text(&empty).contains("No subagents yet"));
        assert_phone_invariants(empty);

        let mut agents: Vec<Agent> =
            (0..(AGENT_PAGE as u64 + 5)).map(|i| make_agent(i + 1, Status::Done, 3)).collect();
        agents[0].status = Status::Running;
        let list = render(7, pane, &agents, 1000, |_| None);
        let list_txt = collect_text(&list);
        assert!(list_txt.contains("1 working"));
        assert!(list_txt.contains("Show more (5 more)"));
        assert_phone_invariants(list);

        let mut big = make_agent(99, Status::Done, 35);
        big.call.prompt = "x".repeat(PROMPT_MAX_CHARS + 100);
        let detail_agents = vec![big];
        assert!(handle_action(pane, "t1", &detail_agents, "phone:open:99"));
        let detail =
            render(7, pane, &detail_agents, 1000, |_| Some("y".repeat(RESULT_MAX_CHARS + 50)));
        let detail_txt = collect_text(&detail);
        assert!(detail_txt.contains("All agents"));
        assert!(detail_txt.contains("Latest steps (15 of 35)"));
        assert!(detail_txt.contains("Show earlier steps (20 more)"));
        assert!(detail_txt.contains("Show full prompt"));
        assert!(detail_txt.contains("Truncated for display"));
        assert_phone_invariants(detail);

        assert!(handle_action(pane, "t1", &detail_agents, "phone:more-steps"));
        assert_eq!(pane.steps_limit, STEPS_DEFAULT + STEPS_STEP);
        assert!(handle_action(pane, "t1", &detail_agents, "phone:toggle-prompt"));
        assert!(pane.full_prompt);
        let expanded = render(7, pane, &detail_agents, 1000, |_| None);
        assert!(collect_text(&expanded).contains("Truncated to 4,000 characters"));
        assert_phone_invariants(expanded);

        assert!(handle_action(pane, "t1", &detail_agents, "phone:back"));
        assert_eq!(pane.open, None);
    }

    fn agent_task(item: u64, status: &str) -> BackgroundTask {
        BackgroundTask {
            id: format!("task-{item}"),
            kind: "local_agent".into(),
            tool: Some("Agent".into()),
            item: Some(item),
            description: format!("Inspect module {item}"),
            background: true,
            status: status.into(),
            started_at: 100,
            ended_at: (status != "running").then_some(142),
            output_file: None,
            summary: None,
            tokens: None,
            tool_uses: None,
            last_tool: None,
        }
    }

    #[test]
    fn stop_shows_for_a_running_task_and_waits_while_stopping() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        let pane = touch_remote(&mut panes, &mut tick, 5, "t1", MAX_REMOTE_PANES);
        let mut agent = make_agent(4, Status::Running, 2);
        agent.task = Some(agent_task(4, "running"));
        let mut agents = vec![agent];
        assert!(handle_action(pane, "t1", &agents, "phone:open:4"));

        let detail = render(5, pane, &agents, 1000, |_| None);
        let nodes = detail.clone().into_nodes();
        assert!(nodes.iter().any(|n| n.on.iter().any(|h| h.action == "phone:stop")));
        assert!(collect_text(&detail).contains("Stop agent"));
        assert_phone_invariants(detail);

        // Tapped: "Stopping…" and nothing to tap again.
        pane.stopping = Some(("task-4".into(), "token".into()));
        let stopping = render(5, pane, &agents, 1000, |_| None);
        assert!(collect_text(&stopping).contains("Stopping…"));
        assert!(
            !stopping
                .clone()
                .into_nodes()
                .iter()
                .any(|n| n.on.iter().any(|h| h.action == "phone:stop"))
        );
        assert_phone_invariants(stopping);

        // Once it stopped, no Stop at all.
        agents[0].task = Some(agent_task(4, "stopped"));
        agents[0].status = Status::Stopped;
        let stopped = render(5, pane, &agents, 1000, |_| None);
        let txt = collect_text(&stopped);
        assert!(!txt.contains("Stop agent") && !txt.contains("Stopping…"));
        assert!(txt.contains("Stopped"));

        // Without a task (an older foreground call), nothing to stop.
        agents[0].task = None;
        agents[0].status = Status::Running;
        let no_task = render(5, pane, &agents, 1000, |_| None);
        assert!(!collect_text(&no_task).contains("Stop agent"));
    }
}
