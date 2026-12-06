//! Read-only touch layout for `hal.background` on phones and tablets
//! (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Designed for the right-hand conversation Panels pane (308–420 dp wide):
//! - Never repeats the pane header's `"Background"` title or project eyebrow.
//! - Uses `view.thread` (falling back to the `"thread"` prop) with isolated
//!   per-view state capped at [`MAX_REMOTE_PANES`] (LRU) so desktop selection
//!   never collides with phone views.
//! - Opens each viewed task's `output_file` lazily in event handlers via
//!   `host::file_open` / `host::file_lines`, caching bounded ANSI-stripped tail
//!   lines and refreshing live on `HostEvent::FileChanged` (plus a bounded
//!   post-open settle timer so fast-finishing files never race `FollowFile`)
//!   with zero disk I/O in `render()`. Falls back cleanly to `task_report` or
//!   (when no `output_file` exists) the launching tool call's output.
//! - The one mutation is Stop on a running task's detail view (`phone:stop`),
//!   the same `host::stop_task` the Mac's "Stop it" sends, with no confirm step
//!   (the Mac has none); it reads "Stopping…" until the task's status moves.
//!   Every interactive control meets the 44 px minimum touch target, with no
//!   hover states, overlays, desktop tooltips, or keyboard hints.

use std::collections::{HashMap, HashSet};

use hal_sdk::*;

use crate::{can_stop, duration, exit_code, is_running, kind_icon, title};

/// Cap on remote phone/tablet view states kept in memory (matches host 64-view cap).
pub(crate) const MAX_REMOTE_PANES: usize = 64;
/// Maximum simultaneously open `TextFile` handles for background task output.
const MAX_OPEN_FILES: usize = 8;
/// Cap on remembered per-path open errors.
const MAX_FILE_ERRORS: usize = 64;
/// Tasks rendered per page in the phone list before "Show more".
pub(crate) const TASK_PAGE: usize = 40;
/// Hard cap on tasks rendered in one phone list tree.
pub(crate) const MAX_LIST_LIMIT: usize = 200;
/// Tail lines shown by default when opening a task's output file.
pub(crate) const DEFAULT_TAIL_LINES: usize = 120;
/// Additional earlier lines loaded per tap of "Show earlier lines".
pub(crate) const TAIL_STEP: usize = 120;
/// Hard cap on tail lines loaded into one phone tree.
pub(crate) const MAX_TAIL_LINES: usize = 600;
/// Maximum bytes read per individual line from `host::file_lines`.
const MAX_LINE_BYTES: u32 = 2048;
/// Hard byte cap on rendered output text per tree (keeps wire JSON well under 1 MiB).
pub(crate) const MAX_OUTPUT_BYTES: usize = 48 * 1024;
/// Maximum characters for a row title in the list view.
const ROW_TITLE_CHARS: usize = 240;
/// Maximum characters for the selectable title in the detail view.
const DETAIL_TITLE_CHARS: usize = 500;
/// Maximum characters shown in the Command preview card.
const MAX_COMMAND_CHARS: usize = 1000;
/// Maximum characters shown in the Summary card.
const MAX_SUMMARY_CHARS: usize = 2000;
/// How long the Copy button shows "Copied".
pub(crate) const COPIED_MS: u32 = 1500;
/// How long "Stopping…" waits for the task to stop before Stop is offered again.
pub(crate) const STOPPING_MS: u32 = 10_000;
/// Bounded post-open settle delays while initial background indexing finishes
/// (bridges the race where `textfile-index` finishes before `Effect::FollowFile` attaches).
pub(crate) const SETTLE_DELAYS_MS: [u32; 5] = [50, 100, 250, 500, 1000];
/// Session-state key recording open `TextFile` handles so reloads never leak them.
const HANDLES_KEY: &str = "phone_output_handles";

pub(crate) fn is_touch_form_factor(ff: FormFactor) -> bool {
    matches!(ff, FormFactor::Phone | FormFactor::Tablet)
}

/// Per-view state for a remote phone or tablet mount.
pub(crate) struct RemotePane {
    pub(crate) thread: String,
    /// Open task id (`None` = list view).
    pub(crate) open: Option<String>,
    /// Last `output_file` path associated with `open`, used for handle reference
    /// tracking and preventing duplicate opens in `render()`.
    pub(crate) attempted_path: Option<String>,
    /// Show only running tasks in the list.
    pub(crate) running_only: bool,
    /// Tasks shown before "Show more".
    pub(crate) list_limit: usize,
    /// Tail lines requested for the currently open task's output file.
    pub(crate) tail_lines: usize,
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
            attempted_path: None,
            running_only: false,
            list_limit: TASK_PAGE,
            tail_lines: DEFAULT_TAIL_LINES,
            copied_token: None,
            stopping: None,
            last_used: tick,
        }
    }

    fn reset_for_thread(&mut self, thread: String) {
        self.thread = thread;
        self.open = None;
        self.attempted_path = None;
        self.running_only = false;
        self.list_limit = TASK_PAGE;
        self.tail_lines = DEFAULT_TAIL_LINES;
        self.copied_token = None;
        self.stopping = None;
    }

    pub(crate) fn open_task(&mut self, task_id: String, path: Option<String>) {
        self.open = Some(task_id);
        self.attempted_path = path;
        self.tail_lines = DEFAULT_TAIL_LINES;
        self.copied_token = None;
    }

    pub(crate) fn close_task(&mut self) {
        self.open = None;
        self.attempted_path = None;
        self.tail_lines = DEFAULT_TAIL_LINES;
        self.copied_token = None;
    }
}

/// Cached tail of one open background-task output file (`host::file_open`).
#[derive(Clone)]
pub(crate) struct OutputFile {
    pub(crate) handle: u32,
    pub(crate) path: String,
    /// Display-ready tail text (ANSI-stripped, bounded by [`MAX_OUTPUT_BYTES`]).
    pub(crate) text: String,
    /// Number of lines in `text`.
    pub(crate) shown_lines: usize,
    /// 0-based line index in the file where `text` starts.
    pub(crate) start_line: u64,
    /// Total indexed lines in the file so far.
    pub(crate) total_lines: u64,
    /// File size in bytes.
    pub(crate) size: u64,
    /// Whether initial indexing finished.
    pub(crate) done: bool,
    /// Whether the host detected binary content.
    pub(crate) binary: bool,
    /// Read/index error reported by `FileInfo`.
    pub(crate) error: Option<String>,
    /// True if `text` was trimmed to stay within [`MAX_OUTPUT_BYTES`].
    pub(crate) byte_capped: bool,
    pub(crate) last_used: u64,
}

/// Manages open output file handles and cached tail snapshots off `render()`.
#[derive(Default)]
pub(crate) struct OutputStore {
    files: HashMap<String, OutputFile>,
    errors: HashMap<String, String>,
    pub(crate) waiting: bool,
    pub(crate) declined: bool,
    tick: u64,
}

impl OutputStore {
    /// Close any file handles left over in host memory from a previous build or crash.
    pub(crate) fn close_stale_handles() {
        if let Some(handles) = session::load::<Vec<u32>>(HANDLES_KEY) {
            for handle in handles {
                host::file_close(handle);
            }
            session::save(HANDLES_KEY, &Vec::<u32>::new());
        }
    }

    fn save_handles(&self) {
        let handles: Vec<u32> = self.files.values().map(|f| f.handle).collect();
        session::save(HANDLES_KEY, &handles);
    }

    /// Re-check `"read-files"` after `HostEvent::PluginsChanged`. Returns paths
    /// that were newly opened and still need a post-open settle check, along
    /// with whether anything changed that requires a re-render.
    pub(crate) fn on_plugins_changed(
        &mut self,
        panes: &HashMap<u64, RemotePane>,
    ) -> (bool, Vec<String>) {
        if !self.waiting && !self.declined {
            return (false, Vec::new());
        }
        self.waiting = false;
        self.declined = false;
        self.errors.clear();
        match host::capability("read-files") {
            CapabilityState::Waiting | CapabilityState::Unasked => {
                self.waiting = true;
                (true, Vec::new())
            }
            CapabilityState::Declined => {
                self.declined = true;
                (true, Vec::new())
            }
            CapabilityState::Allowed | CapabilityState::Unavailable => {
                let mut wanted: HashMap<String, usize> = HashMap::new();
                for pane in panes.values() {
                    if let Some(path) = pane.attempted_path.as_deref() {
                        wanted
                            .entry(path.to_owned())
                            .and_modify(|n| *n = (*n).max(pane.tail_lines))
                            .or_insert(pane.tail_lines);
                    }
                }
                let mut settle = Vec::new();
                for (path, tail_lines) in wanted {
                    if self.open_or_refresh(&path, tail_lines) {
                        settle.push(path);
                    }
                }
                (true, settle)
            }
        }
    }

    pub(crate) fn get(&self, path: &str) -> Option<&OutputFile> {
        self.files.get(path)
    }

    pub(crate) fn error(&self, path: &str) -> Option<&str> {
        self.errors.get(path).map(String::as_str)
    }

    pub(crate) fn clear_error(&mut self, path: &str) {
        self.errors.remove(path);
    }

    pub(crate) fn needs_settle(&self, path: &str) -> bool {
        self.files.get(path).is_some_and(|f| !f.done && f.error.is_none())
    }

    /// Open `path` if not already open (reopening if the existing handle hit a
    /// permanent error) and populate its cached tail snapshot. Returns `true`
    /// if the file is still indexing and needs a bounded post-open settle check.
    pub(crate) fn open_or_refresh(&mut self, path: &str, tail_lines: usize) -> bool {
        self.tick = self.tick.saturating_add(1);
        let now = self.tick;
        if let Some(existing) = self.files.get_mut(path) {
            existing.last_used = now;
            let handle = existing.handle;
            if host::file(handle).is_some_and(|info| info.path == path && info.error.is_none()) {
                self.read_into(path, tail_lines);
                return self.needs_settle(path);
            }
            host::file_close(handle);
            self.files.remove(path);
            self.save_handles();
        }
        if self.waiting || self.declined {
            return false;
        }
        match host::file_open(path) {
            Ok(handle) => {
                self.errors.remove(path);
                if self.files.len() >= MAX_OPEN_FILES
                    && let Some(oldest) =
                        self.files.iter().min_by_key(|(_, f)| f.last_used).map(|(p, _)| p.clone())
                    && let Some(removed) = self.files.remove(&oldest)
                {
                    host::file_close(removed.handle);
                }
                self.files.insert(
                    path.to_owned(),
                    OutputFile {
                        handle,
                        path: path.to_owned(),
                        text: String::new(),
                        shown_lines: 0,
                        start_line: 0,
                        total_lines: 0,
                        size: 0,
                        done: false,
                        binary: false,
                        error: None,
                        byte_capped: false,
                        last_used: now,
                    },
                );
                self.save_handles();
                self.read_into(path, tail_lines);
                self.needs_settle(path)
            }
            Err(err) => {
                match host::capability("read-files") {
                    CapabilityState::Waiting | CapabilityState::Unasked => self.waiting = true,
                    CapabilityState::Declined => self.declined = true,
                    CapabilityState::Allowed | CapabilityState::Unavailable => {
                        if self.errors.len() >= MAX_FILE_ERRORS {
                            self.errors.clear();
                        }
                        self.errors.insert(path.to_owned(), err);
                    }
                }
                false
            }
        }
    }

    /// Re-read an already-open file by path (used by the post-open settle timer).
    /// Returns `true` if the file is still indexing.
    pub(crate) fn refresh_open(&mut self, path: &str, panes: &HashMap<u64, RemotePane>) -> bool {
        if !self.files.contains_key(path) {
            return false;
        }
        let tail_lines = max_tail_lines_for(path, panes);
        self.read_into(path, tail_lines);
        self.needs_settle(path)
    }

    /// Refresh the cached tail when `HostEvent::FileChanged(handle)` arrives.
    pub(crate) fn on_file_changed(&mut self, handle: u32, panes: &HashMap<u64, RemotePane>) {
        let Some(path) = self.files.values().find(|f| f.handle == handle).map(|f| f.path.clone())
        else {
            return;
        };
        let tail_lines = max_tail_lines_for(&path, panes);
        self.read_into(&path, tail_lines);
    }

    /// Close open file handles that no live remote pane references anymore.
    pub(crate) fn prune_unreferenced(&mut self, panes: &HashMap<u64, RemotePane>) {
        let active: HashSet<&str> =
            panes.values().filter_map(|p| p.attempted_path.as_deref()).collect();
        let stale: Vec<String> =
            self.files.keys().filter(|p| !active.contains(p.as_str())).cloned().collect();
        if stale.is_empty() {
            return;
        }
        for path in stale {
            if let Some(removed) = self.files.remove(&path) {
                host::file_close(removed.handle);
            }
        }
        self.save_handles();
    }

    fn read_into(&mut self, path: &str, tail_lines: usize) {
        let Some(entry) = self.files.get_mut(path) else { return };
        let Some(info) = host::file(entry.handle) else { return };
        entry.size = info.size;
        entry.total_lines = info.lines;
        entry.done = info.done;
        entry.binary = info.binary;
        entry.error = info.error;
        if entry.binary || entry.error.is_some() || info.lines == 0 {
            entry.text.clear();
            entry.shown_lines = 0;
            entry.start_line = 0;
            entry.byte_capped = false;
            return;
        }
        let want = tail_lines.clamp(1, MAX_TAIL_LINES) as u64;
        let start = info.lines.saturating_sub(want);
        let count = u32::try_from(info.lines.saturating_sub(start)).unwrap_or(u32::MAX);
        let raw = host::file_lines(entry.handle, start, count, MAX_LINE_BYTES);
        let cleaned: Vec<String> = raw.iter().map(|line| clean_terminal_line(line)).collect();
        let (joined, kept, byte_capped) = join_tail_bounded(&cleaned, MAX_OUTPUT_BYTES);
        let dropped = cleaned.len().saturating_sub(kept);
        entry.text = joined;
        entry.shown_lines = kept;
        entry.start_line = start.saturating_add(dropped as u64);
        entry.byte_capped = byte_capped;
    }
}

fn max_tail_lines_for(path: &str, panes: &HashMap<u64, RemotePane>) -> usize {
    panes
        .values()
        .filter(|p| p.attempted_path.as_deref() == Some(path))
        .map(|p| p.tail_lines)
        .max()
        .unwrap_or(DEFAULT_TAIL_LINES)
}

/// Insert or touch `view_id` in `panes`, evicting the least-recently-used entry past `cap`.
pub(crate) fn touch_remote<'a>(
    panes: &'a mut HashMap<u64, RemotePane>,
    tick: &mut u64,
    view_id: u64,
    thread: &str,
    cap: usize,
) -> (&'a mut RemotePane, bool) {
    *tick = tick.saturating_add(1);
    let now = *tick;
    let mut evicted = false;
    if !panes.contains_key(&view_id)
        && panes.len() >= cap
        && let Some(oldest) = panes.iter().min_by_key(|(_, p)| p.last_used).map(|(&id, _)| id)
    {
        panes.remove(&oldest);
        evicted = true;
    }
    let pane = panes.entry(view_id).or_insert_with(|| RemotePane::new(thread.to_owned(), now));
    pane.last_used = now;
    if pane.thread != thread {
        pane.reset_for_thread(thread.to_owned());
        evicted = true;
    }
    (pane, evicted)
}

/// Extract the command string from a task's launching tool call, if present.
pub(crate) fn task_command(thread: &str, task: &BackgroundTask) -> Option<String> {
    let item_id = task.item?;
    let Some(Item::Tool(tool)) = host::thread_item(thread, item_id) else {
        return None;
    };
    let input = json::Value::parse(&tool.input)?;
    input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Extract fallback output for a task when no output file is cached.
///
/// Always checks `host::task_report`. Reads the launching tool call's output
/// only when `task.output_file` is `None` (e.g. Codex background terminals):
/// Claude Code's `tool.output` for a backgrounded Bash call is its launch
/// receipt, which must not shadow `PermissionNeeded` or `FileError`.
pub(crate) fn task_fallback_output(thread: &str, task: &BackgroundTask) -> Option<String> {
    if let Some(report) = host::task_report(thread, &task.id)
        && !report.trim().is_empty()
    {
        return Some(clean_multiline(&report, MAX_OUTPUT_BYTES));
    }
    if task.output_file.is_some() {
        return None;
    }
    let item_id = task.item?;
    let Some(Item::Tool(tool)) = host::thread_item(thread, item_id) else {
        return None;
    };
    let output = tool.output?;
    (!output.content.trim().is_empty()).then(|| clean_multiline(&output.content, MAX_OUTPUT_BYTES))
}

/// What `detail_view` shows for a task's output.
pub(crate) enum OutputView<'a> {
    File(&'a OutputFile),
    FileError(&'a str),
    PermissionNeeded { waiting: bool },
    Loading,
    Fallback(String),
    Empty,
}

/// Render the phone/tablet view for `thread`'s background tasks.
pub(crate) fn render(
    view_id: u64,
    pane: &RemotePane,
    tasks: &[BackgroundTask],
    outputs: &OutputStore,
    now: u64,
    command_of: impl Fn(&BackgroundTask) -> Option<String>,
    fallback_output_of: impl Fn(&BackgroundTask) -> Option<String>,
) -> El {
    if let Some(task_id) = pane.open.as_deref()
        && let Some(task) = tasks.iter().find(|t| t.id == task_id)
    {
        let command = command_of(task);
        let output_view = resolve_output_view(task, outputs, || fallback_output_of(task));
        return detail_view(view_id, pane, task, command, output_view, now);
    }
    list_view(view_id, pane, tasks, now)
}

pub(crate) fn resolve_output_view<'a>(
    task: &BackgroundTask,
    outputs: &'a OutputStore,
    fallback: impl FnOnce() -> Option<String>,
) -> OutputView<'a> {
    if let Some(path) = task.output_file.as_deref() {
        if let Some(file) = outputs.get(path) {
            return OutputView::File(file);
        }
        if outputs.declined || outputs.waiting {
            if let Some(fb) = fallback() {
                return OutputView::Fallback(fb);
            }
            return OutputView::PermissionNeeded { waiting: outputs.waiting };
        }
        if let Some(err) = outputs.error(path) {
            if let Some(fb) = fallback() {
                return OutputView::Fallback(fb);
            }
            return OutputView::FileError(err);
        }
        return OutputView::Loading;
    }
    match fallback() {
        Some(fb) => OutputView::Fallback(fb),
        None => OutputView::Empty,
    }
}

/// Text to copy when the user taps Copy in the task detail view.
pub(crate) fn copyable_output(
    task: &BackgroundTask,
    outputs: &OutputStore,
    fallback: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(path) = task.output_file.as_deref()
        && let Some(file) = outputs.get(path)
        && !file.binary
        && !file.text.is_empty()
    {
        return Some(file.text.clone());
    }
    fallback().filter(|s| !s.is_empty())
}

fn list_view(view_id: u64, pane: &RemotePane, tasks: &[BackgroundTask], now: u64) -> El {
    if tasks.is_empty() {
        return div()
            .size_full()
            .flex_col()
            .gap(6.)
            .p(20.)
            .child(
                text("Nothing in the background").text_size(14.).medium().text_color("text-muted"),
            )
            .child(
                text(
                    "Background commands and monitors appear here while they run, and for a \
                     while after.",
                )
                .text_size(13.)
                .text_color("text-faint"),
            );
    }

    let total = tasks.len();
    let running = tasks.iter().filter(|t| is_running(t)).count();
    let failed = tasks.iter().filter(|t| t.status == "failed").count();
    let active_filter = pane.running_only && running > 0;
    let show_filter = running > 0 && running < total;

    let mut summary = div().flex_row().items_center().gap(6.).flex_1().min_w_0();
    if running > 0 {
        summary = summary.child(spinner()).child(
            text(if running == total {
                format!("{running} running")
            } else {
                format!("{running} running · {total} total")
            })
            .text_size(13.)
            .text_color("text-muted")
            .truncate(),
        );
    } else {
        let plural = if total == 1 { "" } else { "s" };
        let label = if failed > 0 {
            format!("{total} task{plural} · {failed} failed")
        } else {
            format!("{total} task{plural}")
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
        bar = bar.child(touch_chip("Running", active_filter, "phone:toggle-running"));
    }

    let visible: Vec<&BackgroundTask> = if active_filter {
        tasks.iter().filter(|t| is_running(t)).collect()
    } else {
        tasks.iter().collect()
    };
    let limit = pane.list_limit.min(MAX_LIST_LIMIT);
    let hidden = visible.len().saturating_sub(limit);

    let mut body = div()
        .id(format!("phone-bg-rows:{view_id}"))
        .flex_col()
        .scroll_y()
        .flex_1()
        .min_h_0()
        .pb(20.);
    for task in visible.iter().take(limit) {
        body = body.child(task_row(task, now));
    }
    if hidden > 0 && limit < MAX_LIST_LIMIT {
        let can_show = hidden.min(MAX_LIST_LIMIT.saturating_sub(limit));
        body = body.child(load_more_row(format!("Show more ({can_show} more)"), "phone:more"));
    } else if hidden > 0 {
        body = body.child(
            text(format!("Showing newest {limit} of {} tasks", visible.len()))
                .text_size(12.)
                .text_color("text-faint")
                .px(14.)
                .py(12.),
        );
    }

    div().size_full().flex_col().child(bar).child(body)
}

fn task_row(task: &BackgroundTask, now: u64) -> El {
    let running = is_running(task);
    let (status_label, status_color) = status_info(&task.status);
    let meta = task_metadata(task, status_label, now);

    let leading = if running {
        div().flex_none().w(16.).pt(4.).flex_row().justify_center().child(spinner())
    } else {
        div().flex_none().w(16.).pt(3.).child(
            icon(kind_icon(task)).size(15.).text_color(if task.status == "failed" {
                "danger"
            } else {
                "text-faint"
            }),
        )
    };

    let mut meta_row = div().flex_row().flex_wrap().items_center().gap(6.).child(
        div()
            .flex_row()
            .items_center()
            .gap(5.)
            .child(div().flex_none().size(6.).rounded_full().bg(status_color))
            .child(text(meta.join(" · ")).text_size(12.5).text_color("text-faint")),
    );
    if task.output_file.is_some() {
        meta_row = meta_row.child(chip_badge("output"));
    }

    let col = div()
        .flex_1()
        .min_w_0()
        .flex_col()
        .gap(4.)
        .child(
            text(clip_chars(&title(task), ROW_TITLE_CHARS))
                .text_size(15.)
                .medium()
                .line_height(1.3)
                .text_color("text"),
        )
        .child(meta_row);

    div()
        .min_h(56.)
        .flex_row()
        .items_start()
        .gap(10.)
        .px(14.)
        .py(11.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("phone:open:{}", task.id))
        .child(leading)
        .child(col)
        .child(
            div()
                .flex_none()
                .pt(3.)
                .child(icon("chevron-right").size(15.).text_color("text-faint")),
        )
}

fn detail_bar(status: &str, running: bool) -> El {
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
        .child(text("All tasks").text_size(14.).medium().text_color("accent"));

    let status_badge = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .rounded(ui::BADGE_RADIUS)
        .bg(match status {
            "running" => "accent-soft",
            "failed" => "danger-soft",
            _ => "surface",
        })
        .child(if running {
            spinner()
        } else {
            div().flex_none().size(6.).rounded_full().bg(status_color)
        })
        .child(text(status_label).text_size(12.5).medium().text_color(match status {
            "running" => "accent",
            "failed" => "danger",
            "stopped" => "text-muted",
            _ => "success",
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
    task: &BackgroundTask,
    command: Option<String>,
    output: OutputView<'_>,
    now: u64,
) -> El {
    let running = is_running(task);
    let mut body = div()
        .id(format!("phone-bg-detail:{view_id}:{}", task.id))
        .flex_col()
        .scroll_y()
        .flex_1()
        .min_h_0()
        .p(14.)
        .pb(28.)
        .gap(14.);

    let task_title = title(task);
    let mut header = div().flex_col().gap(8.).child(
        sel_text(clip_chars(&task_title, DETAIL_TITLE_CHARS))
            .text_size(17.)
            .semibold()
            .line_height(1.3)
            .text_color("text"),
    );

    let mut badges = vec![chip_badge(kind_label(task))];
    if let Some(exit) = task.summary.as_deref().and_then(exit_code) {
        badges.push(danger_badge(&exit));
    }
    header = header.child(div().flex_row().flex_wrap().gap(6.).children(badges));

    let timing = timing_line(task, now);
    if !timing.is_empty() {
        header = header.child(text(timing).text_size(12.5).text_color("text-faint"));
    }
    body = body.child(header);

    if can_stop(task) {
        let stopping = pane.stopping.as_ref().is_some_and(|(id, _)| *id == task.id);
        body = body.child(stop_button(stopping));
    }

    if let Some(cmd) = command.filter(|c| c != &task_title) {
        body = body.child(command_card(&cmd));
    }

    if let Some(summary) = informative_summary(task, &task_title) {
        let failed = task.status == "failed";
        body = body.child(
            div()
                .p(11.)
                .rounded(ui::CARD_RADIUS)
                .bg(if failed { "danger-soft" } else { "surface" })
                .border(1.)
                .border_color(if failed { "danger" } else { "border" })
                .child(
                    sel_text(clip_chars(summary, MAX_SUMMARY_CHARS))
                        .text_size(13.)
                        .line_height(1.4)
                        .text_color(if failed { "danger" } else { "text-muted" }),
                ),
        );
    }

    body = body.child(output_section(pane, running, output));
    div().size_full().flex_col().child(detail_bar(&task.status, running)).child(body)
}

fn command_card(cmd: &str) -> El {
    div()
        .flex_col()
        .gap(6.)
        .child(text("Command").text_size(12.).semibold().text_color("text-faint"))
        .child(
            div()
                .p(12.)
                .rounded(ui::CARD_RADIUS)
                .bg("code-bg")
                .border(1.)
                .border_color("border")
                .scroll_x()
                .child(
                    sel_text(clip_chars(cmd, MAX_COMMAND_CHARS))
                        .text_size(12.5)
                        .mono()
                        .line_height(1.45)
                        .nowrap()
                        .text_color("text"),
                ),
        )
}

/// Suppress boilerplate `"Background command \"…\" completed (exit code 0)"`
/// lines on completed tasks since the header already shows the title and `Done`.
fn informative_summary<'a>(task: &'a BackgroundTask, task_title: &str) -> Option<&'a str> {
    let summary = task.summary.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    if summary == task_title {
        return None;
    }
    if task.status != "failed" && summary.ends_with("completed (exit code 0)") {
        return None;
    }
    Some(summary)
}

fn output_section(pane: &RemotePane, running: bool, output: OutputView<'_>) -> El {
    let copied = pane.copied_token.is_some();
    match output {
        OutputView::File(file) => file_output_section(pane, running, file, copied),
        OutputView::Loading => div()
            .flex_col()
            .gap(6.)
            .child(output_header("", false, false))
            .child(loading_output_card()),
        OutputView::PermissionNeeded { waiting } => {
            div().flex_col().gap(6.).child(output_header("", false, false)).child(notice_card(
                if waiting {
                    "Waiting for file access on the computer to show task output."
                } else {
                    "Background needs file access on the computer to show task output."
                },
                None,
            ))
        }
        OutputView::FileError(err) => {
            div().flex_col().gap(6.).child(output_header("", false, false)).child(notice_card(
                &format!("Couldn't read the output file ({err})."),
                Some(("Try again", "phone:retry-output")),
            ))
        }
        OutputView::Fallback(text_out) => div()
            .flex_col()
            .gap(6.)
            .child(output_header("From tool call", true, copied))
            .child(code_output_box(&text_out)),
        OutputView::Empty => {
            div().flex_col().gap(6.).child(output_header("", false, false)).child(notice_card(
                if running {
                    "Running — output will appear here once captured."
                } else {
                    "No output captured for this task."
                },
                None,
            ))
        }
    }
}

fn file_output_section(pane: &RemotePane, running: bool, file: &OutputFile, copied: bool) -> El {
    let mut meta_parts = Vec::new();
    if running {
        meta_parts.push("Live".to_owned());
    }
    if file.total_lines > 0 {
        if file.start_line > 0 {
            meta_parts.push(format!("last {} of {} lines", file.shown_lines, file.total_lines));
        } else {
            meta_parts.push(format!(
                "{} line{}",
                file.total_lines,
                if file.total_lines == 1 { "" } else { "s" }
            ));
        }
    }
    if file.size > 0 {
        meta_parts.push(format_bytes(file.size));
    }
    let can_copy = !file.binary && !file.text.is_empty();
    let header = output_header(&meta_parts.join(" · "), can_copy, copied);

    if let Some(err) = file.error.as_deref() {
        return div()
            .flex_col()
            .gap(6.)
            .child(header)
            .child(notice_card(err, Some(("Try again", "phone:retry-output"))));
    }
    if file.binary {
        return div().flex_col().gap(6.).child(header).child(notice_card(
            &format!("Binary output ({}) — can't display as text.", format_bytes(file.size)),
            None,
        ));
    }
    if !file.done && file.total_lines == 0 {
        return div().flex_col().gap(6.).child(header).child(loading_output_card());
    }
    if file.text.is_empty() {
        let msg = if running { "Waiting for output…" } else { "No output yet." };
        return div().flex_col().gap(6.).child(header).child(notice_card(msg, None));
    }

    let mut section = div().flex_col().gap(6.).child(header);
    if file.start_line > 0 && pane.tail_lines < MAX_TAIL_LINES && !file.byte_capped {
        section = section.child(load_more_row(
            format!("Show earlier lines ({} above)", file.start_line),
            "phone:more-output",
        ));
    } else if file.start_line > 0 {
        section = section.child(
            text(format!("{} earlier lines omitted to fit", file.start_line))
                .text_size(12.)
                .text_color("text-faint"),
        );
    }
    section.child(code_output_box(&file.text))
}

fn loading_output_card() -> El {
    div()
        .p(16.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border(1.)
        .border_color("border")
        .flex_row()
        .items_center()
        .gap(8.)
        .child(spinner())
        .child(text("Loading output…").text_size(13.).text_color("text-muted"))
}

fn output_header(meta: &str, can_copy: bool, copied: bool) -> El {
    let mut left = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .flex_1()
        .min_w_0()
        .child(text("Output").text_size(12.).semibold().text_color("text-faint"));
    if !meta.is_empty() {
        left = left.child(text(meta.to_owned()).text_size(12.).text_color("text-faint"));
    }
    let mut row = div().flex_row().items_center().justify_between().gap(8.).child(left);
    if can_copy {
        row =
            row.child(
                div()
                    .min_h(44.)
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .rounded(ui::CONTROL_RADIUS)
                    .on_click("phone:copy-output")
                    .child(
                        icon(if copied { "check" } else { "copy" })
                            .size(15.)
                            .text_color(if copied { "success" } else { "text-muted" }),
                    )
                    .child(
                        text(if copied { "Copied" } else { "Copy" })
                            .text_size(13.)
                            .medium()
                            .text_color(if copied { "success" } else { "text-muted" }),
                    ),
            );
    }
    row
}

fn code_output_box(content: &str) -> El {
    div()
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("code-bg")
        .border(1.)
        .border_color("border")
        .scroll_x()
        .child(
            sel_text(content.to_owned())
                .text_size(12.5)
                .mono()
                .line_height(1.45)
                .nowrap()
                .text_color("text"),
        )
}

fn notice_card(message: &str, retry: Option<(&str, &str)>) -> El {
    let mut card = div()
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(if retry.is_some() { ui::MENU_RADIUS } else { ui::CARD_RADIUS })
        .bg("surface")
        .border(1.)
        .border_color("border")
        .child(text(message.to_owned()).text_size(13.).line_height(1.4).text_color("text-muted"));
    if let Some((label, action)) = retry {
        card = card.child(load_more_row(label.to_owned(), action));
    }
    card
}

fn status_info(status: &str) -> (&'static str, &'static str) {
    match status {
        "running" => ("Running", "accent"),
        "failed" => ("Failed", "danger"),
        "stopped" => ("Stopped", "text-faint"),
        _ => ("Done", "success"),
    }
}

fn kind_label(task: &BackgroundTask) -> &'static str {
    match (task.tool.as_deref(), task.kind.as_str()) {
        (Some("Monitor"), _) => "Monitor",
        (_, "local_bash") | (Some("Bash"), _) => "Bash",
        (_, "codex_terminal_readonly") => "Terminal",
        _ => "Command",
    }
}

fn task_metadata(task: &BackgroundTask, status: &str, now: u64) -> Vec<String> {
    let when = if is_running(task) {
        duration(now.saturating_sub(task.started_at))
    } else {
        let ran = task.ended_at.map(|end| duration(end.saturating_sub(task.started_at)));
        let ago = task.ended_at.map(|end| util::ago(end, now));
        [ran, ago].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    let mut meta = vec![status.to_owned()];
    if let Some(exit) = task.summary.as_deref().and_then(exit_code) {
        meta.push(exit);
    }
    if !when.is_empty() {
        meta.push(when);
    }
    if let Some(n) = task.tool_uses.filter(|n| *n > 0) {
        meta.push(format!("{n} tool{}", if n == 1 { "" } else { "s" }));
    }
    meta
}

fn timing_line(task: &BackgroundTask, now: u64) -> String {
    if is_running(task) {
        format!("Running for {}", duration(now.saturating_sub(task.started_at)))
    } else {
        let ran = task
            .ended_at
            .map(|end| format!("Ran {}", duration(end.saturating_sub(task.started_at))));
        let ago = task.ended_at.map(|end| util::ago(end, now));
        [ran, ago].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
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
            .child(text("Stop task").text_size(14.).semibold().text_color("danger"))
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

fn danger_badge(label: &str) -> El {
    div()
        .flex_none()
        .px(7.)
        .py(2.)
        .rounded(ui::BADGE_RADIUS)
        .bg("danger-soft")
        .border(1.)
        .border_color("danger")
        .text_size(11.5)
        .text_color("danger")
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

/// Strip ANSI escape codes (CSI, OSC, 2-byte ESC), collapse `\r` terminal
/// progress overwrites to their final visible text, and drop non-tab control chars.
pub(crate) fn clean_terminal_line(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('\r');
    let active = trimmed.rsplit('\r').find(|seg| !seg.is_empty()).unwrap_or("");
    strip_ansi(active)
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Clean multi-line fallback output from the tail only, stopping once
/// `max_bytes` is reached so huge tool outputs never clean discarded prefix lines.
pub(crate) fn clean_multiline(raw: &str, max_bytes: usize) -> String {
    if max_bytes == 0 || raw.is_empty() {
        return String::new();
    }
    let mut kept_rev: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for line in raw.lines().rev() {
        let cleaned = clean_terminal_line(line);
        let sep = usize::from(!kept_rev.is_empty());
        let need = cleaned.len() + sep;
        if bytes + need > max_bytes {
            if kept_rev.is_empty() {
                let cut = cleaned.len().saturating_sub(max_bytes);
                let safe_cut = (cut..=cleaned.len())
                    .find(|&i| cleaned.is_char_boundary(i))
                    .unwrap_or(cleaned.len());
                return cleaned.get(safe_cut..).unwrap_or_default().to_owned();
            }
            break;
        }
        bytes += need;
        kept_rev.push(cleaned);
    }
    kept_rev.reverse();
    kept_rev.join("\n")
}

/// Join the tail of `lines` with `\n` so the result never exceeds `max_bytes`.
/// Returns `(joined, kept_lines, was_capped)`.
pub(crate) fn join_tail_bounded(lines: &[String], max_bytes: usize) -> (String, usize, bool) {
    if lines.is_empty() || max_bytes == 0 {
        return (String::new(), 0, !lines.is_empty());
    }
    let mut bytes = 0usize;
    let mut start = lines.len();
    for (idx, line) in lines.iter().enumerate().rev() {
        let sep = usize::from(start < lines.len());
        let need = line.len() + sep;
        if bytes + need > max_bytes {
            break;
        }
        bytes += need;
        start = idx;
    }
    if start == lines.len() {
        let last = &lines[lines.len() - 1];
        let cut = last.len().saturating_sub(max_bytes);
        let safe_cut = (cut..=last.len()).find(|&i| last.is_char_boundary(i)).unwrap_or(last.len());
        return (last.get(safe_cut..).unwrap_or_default().to_owned(), 1, true);
    }
    let capped = start > 0;
    let kept = lines.len() - start;
    (lines[start..].join("\n"), kept, capped)
}

fn clip_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", s.get(..cut).unwrap_or(s).trim_end()),
        None => s.to_owned(),
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = 1024. * 1024.;
    const GB: f64 = 1024. * 1024. * 1024.;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else if (bytes as f64) < GB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.1} GB", bytes as f64 / GB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Background, SECTION, SUMMARY, thread_of};

    fn make_task(id: &str, status: &str, output_file: Option<&str>) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            kind: "local_bash".into(),
            tool: Some("Bash".into()),
            item: Some(10),
            description: format!("Run test suite {id}"),
            background: true,
            status: status.into(),
            started_at: 100,
            ended_at: (status != "running").then_some(142),
            output_file: output_file.map(str::to_owned),
            summary: (status == "failed").then(|| "Background command failed (exit code 2)".into()),
            tokens: None,
            tool_uses: None,
            last_tool: None,
        }
    }

    fn make_output_file(path: &str, text: &str, start_line: u64, total_lines: u64) -> OutputFile {
        OutputFile {
            handle: 1,
            path: path.into(),
            text: text.into(),
            shown_lines: text.lines().count(),
            start_line,
            total_lines,
            size: 4096,
            done: true,
            binary: false,
            error: None,
            byte_capped: false,
            last_used: 1,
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
    fn manifest_opts_section_into_thread_scope_with_read_files() {
        let manifest = Background::default().manifest();
        assert!(manifest.capabilities.iter().any(|c| c == "read-files"));
        let section = manifest.panels.iter().find(|p| p.name == SECTION).expect("section panel");
        assert!(section.form_factors.contains(&FormFactor::Phone));
        assert_eq!(section.phone_scope, PanelScope::Thread);
        assert_eq!(section.icon.as_deref(), Some("terminal"));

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
        let (p1, ev1) = touch_remote(&mut panes, &mut tick, 1, "t1", 2);
        assert!(!ev1);
        p1.open_task("b1".into(), Some("/tmp/b1.log".into()));
        let (_, ev2) = touch_remote(&mut panes, &mut tick, 2, "t2", 2);
        assert!(!ev2);
        // Touch 1 so 2 becomes oldest.
        touch_remote(&mut panes, &mut tick, 1, "t1", 2);
        let (_, ev3) = touch_remote(&mut panes, &mut tick, 3, "t3", 2);
        assert!(ev3);
        assert!(panes.contains_key(&1));
        assert!(!panes.contains_key(&2));
        assert!(panes.contains_key(&3));

        // Switching thread resets open task and marks evicted so handles prune.
        let (p, ev4) = touch_remote(&mut panes, &mut tick, 1, "t-other", 2);
        assert!(ev4);
        assert_eq!(p.open, None);
        assert_eq!(p.attempted_path, None);
    }

    #[test]
    fn clean_terminal_line_strips_ansi_osc_st_control_and_cr() {
        assert_eq!(clean_terminal_line("\x1b[32mPASS\x1b[0m tests/foo.rs\r"), "PASS tests/foo.rs");
        assert_eq!(clean_terminal_line("10%\r50%\r\x1b[1;34m100% done\x1b[0m"), "100% done");
        // BEL-terminated OSC
        assert_eq!(clean_terminal_line("\x1b]8;;https://example.com\x07link\x1b]8;;\x07"), "link");
        // ST-terminated OSC (\x1b\\)
        assert_eq!(clean_terminal_line("\x1b]0;Window Title\x1b\\hello"), "hello");
        // Unterminated CSI and OSC do not panic or leak garbage
        assert_eq!(clean_terminal_line("ok\x1b[38;5"), "ok");
        assert_eq!(clean_terminal_line("ok\x1b]0;unterminated"), "ok");
        // Control bytes dropped while tabs are preserved
        assert_eq!(clean_terminal_line("col1\t\x00\x07col2"), "col1\tcol2");
    }

    #[test]
    fn join_tail_bounded_and_clean_multiline_respect_byte_limits_and_utf8() {
        let lines = vec!["aaa".into(), "bbb".into(), "ccc".into()];
        assert_eq!(join_tail_bounded(&lines, 0), (String::new(), 0, true));
        let (joined, kept, capped) = join_tail_bounded(&lines, 7);
        assert_eq!(joined, "bbb\nccc");
        assert_eq!(kept, 2);
        assert!(capped);

        // 2-byte and 4-byte UTF-8 characters stay valid when a single line exceeds max_bytes.
        let wide = vec!["é".repeat(20)];
        let (out, kept, capped) = join_tail_bounded(&wide, 5);
        assert_eq!(kept, 1);
        assert!(capped);
        assert_eq!(out, "éé");

        let emoji = vec!["🚀".repeat(10)];
        let (out_e, kept_e, capped_e) = join_tail_bounded(&emoji, 6);
        assert_eq!(kept_e, 1);
        assert!(capped_e);
        assert_eq!(out_e, "🚀");

        assert_eq!(clean_multiline("old\n\x1b[31mkeep1\x1b[0m\nkeep2", 11), "keep1\nkeep2");
    }

    #[test]
    fn resolve_output_view_and_copyable_cover_all_states() {
        let with_file = make_task("b1", "completed", Some("/tmp/b1.log"));
        let without_file = make_task("c1", "completed", None);
        let mut store = OutputStore::default();

        // Loading when output_file exists and nothing is cached yet.
        assert!(matches!(resolve_output_view(&with_file, &store, || None), OutputView::Loading));

        // PermissionNeeded (waiting vs declined) is not shadowed when no task_report fallback exists.
        store.waiting = true;
        assert!(matches!(
            resolve_output_view(&with_file, &store, || None),
            OutputView::PermissionNeeded { waiting: true }
        ));
        store.waiting = false;
        store.declined = true;
        assert!(matches!(
            resolve_output_view(&with_file, &store, || None),
            OutputView::PermissionNeeded { waiting: false }
        ));
        store.declined = false;

        // FileError when open failed and no fallback exists.
        store.errors.insert("/tmp/b1.log".into(), "not found".into());
        assert!(matches!(
            resolve_output_view(&with_file, &store, || None),
            OutputView::FileError("not found")
        ));

        // Cached File wins and skips invoking fallback closure.
        store
            .files
            .insert("/tmp/b1.log".into(), make_output_file("/tmp/b1.log", "hello output", 0, 1));
        let mut fallback_called = false;
        assert!(matches!(
            resolve_output_view(&with_file, &store, || {
                fallback_called = true;
                Some("unused".into())
            }),
            OutputView::File(_)
        ));
        assert!(!fallback_called);
        assert_eq!(copyable_output(&with_file, &store, || None).as_deref(), Some("hello output"));

        // Without output_file: Fallback vs Empty.
        assert!(matches!(
            resolve_output_view(&without_file, &store, || Some("tool out".into())),
            OutputView::Fallback(_)
        ));
        assert!(matches!(resolve_output_view(&without_file, &store, || None), OutputView::Empty));
        assert_eq!(
            copyable_output(&without_file, &store, || Some("tool out".into())).as_deref(),
            Some("tool out")
        );
    }

    #[test]
    fn format_bytes_scales_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn phone_list_and_detail_satisfy_touch_and_output_invariants() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        let (pane, _) = touch_remote(&mut panes, &mut tick, 9, "t1", MAX_REMOTE_PANES);
        let outputs = OutputStore::default();

        let empty = render(9, pane, &[], &outputs, 200, |_| None, |_| None);
        assert!(collect_text(&empty).contains("Nothing in the background"));
        assert_phone_invariants(empty);

        let mut tasks: Vec<BackgroundTask> = (0..(TASK_PAGE + 3))
            .map(|i| make_task(&format!("b{i}"), "completed", Some("/tmp/out.log")))
            .collect();
        tasks[0].status = "running".into();
        tasks[0].ended_at = None;
        let list = render(9, pane, &tasks, &outputs, 200, |_| None, |_| None);
        let list_txt = collect_text(&list);
        assert!(list_txt.contains("1 running"));
        assert!(list_txt.contains("Show more (3 more)"));
        assert_phone_invariants(list);

        let mut outputs = OutputStore::default();
        outputs.files.insert(
            "/tmp/out.log".into(),
            make_output_file("/tmp/out.log", "line 101\nline 102", 100, 102),
        );
        pane.open_task("b0".into(), Some("/tmp/out.log".into()));
        let detail =
            render(9, pane, &tasks, &outputs, 200, |_| Some("cargo test --all".into()), |_| None);
        let detail_txt = collect_text(&detail);
        assert!(detail_txt.contains("All tasks"));
        assert!(detail_txt.contains("cargo test --all"));
        assert!(detail_txt.contains("Show earlier lines (100 above)"));
        assert!(detail_txt.contains("line 101\nline 102"));
        assert_phone_invariants(detail);

        let codex = vec![make_task("codex-terminal-1", "failed", None)];
        pane.open_task("codex-terminal-1".into(), None);
        let detail_fb = render(
            9,
            pane,
            &codex,
            &outputs,
            200,
            |_| Some("npm run dev".into()),
            |_| Some("Error: port in use".into()),
        );
        let fb_txt = collect_text(&detail_fb);
        assert!(fb_txt.contains("exit 2"));
        assert!(fb_txt.contains("Error: port in use"));
        assert_phone_invariants(detail_fb);
    }

    #[test]
    fn stop_shows_for_a_running_task_and_waits_while_stopping() {
        let mut panes = HashMap::new();
        let mut tick = 0;
        let (pane, _) = touch_remote(&mut panes, &mut tick, 4, "t1", MAX_REMOTE_PANES);
        let outputs = OutputStore::default();
        let has_stop = |el: &El| {
            el.clone().into_nodes().iter().any(|n| n.on.iter().any(|h| h.action == "phone:stop"))
        };
        let mut tasks = vec![make_task("b1", "running", None)];
        pane.open_task("b1".into(), None);

        let detail = render(4, pane, &tasks, &outputs, 200, |_| None, |_| None);
        assert!(has_stop(&detail));
        assert!(collect_text(&detail).contains("Stop task"));
        assert_phone_invariants(detail);

        pane.stopping = Some(("b1".into(), "token".into()));
        let stopping = render(4, pane, &tasks, &outputs, 200, |_| None, |_| None);
        assert!(!has_stop(&stopping));
        assert!(collect_text(&stopping).contains("Stopping…"));
        assert_phone_invariants(stopping);

        tasks[0].status = "stopped".into();
        tasks[0].ended_at = Some(150);
        let stopped = render(4, pane, &tasks, &outputs, 200, |_| None, |_| None);
        let txt = collect_text(&stopped);
        assert!(!has_stop(&stopped) && !txt.contains("Stopping…"));
        assert!(txt.contains("Stopped"));

        // Codex's read-only terminals can't be stopped, as on the Mac.
        let mut readonly = make_task("b2", "running", None);
        readonly.kind = "codex_terminal_readonly".into();
        pane.open_task("b2".into(), None);
        let ro = render(4, pane, &[readonly], &outputs, 200, |_| None, |_| None);
        assert!(!has_stop(&ro));
    }
}
