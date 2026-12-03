//! Background commands and monitors reported by the thread's provider.
//! This section of the conversation drawer also supplies a running count
//! to its header. Subagents appear in their own section.

mod phone;

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};

const ID: &str = "hal.background";
/// Where the conversation mounts its drawer's sections.
const DRAWER: &str = "hal.conversation/drawer";
const SECTION: &str = "section";
const SUMMARY: &str = "summary";
/// The section's scrolling box, for `scroll_to_child`.
const ROWS: &str = "rows";
/// Refresh times shown while something runs.
const TICK_MS: u32 = 1000;
/// Refresh finished tasks' ages while one says seconds ("12 s ago"), and
/// while one says minutes or more.
const AGES_SECONDS_MS: u32 = 10_000;
const AGES_MINUTES_MS: u32 = 60_000;

/// Keys the section takes while it has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 5] = [
    ("next", "Background: Next task", &["down", "j"]),
    ("prev", "Background: Previous task", &["up", "k"]),
    ("reveal", "Background: Go to the tool call that started it", &["enter"]),
    ("output", "Background: Open its output", &["o"]),
    ("stop", "Background: Stop it", &["x"]),
];

#[derive(Default)]
struct Background {
    /// Per thread: the selected task's id.
    selected: HashMap<String, String>,
    /// Per remote phone/tablet view id, isolated from desktop selection.
    remote: HashMap<u64, phone::RemotePane>,
    /// Monotonic counter for remote LRU eviction.
    remote_tick: u64,
    /// Cached open output files for phone/tablet task detail views.
    outputs: phone::OutputStore,
    /// One-shot deferred file opens queued when an already-open task gains an `output_file`.
    pending_opens: HashMap<String, (u64, String)>,
    /// Bounded post-open settle timers (`token -> (path, attempt)`) bridging the
    /// race where `textfile-index` finishes before `Effect::FollowFile` attaches.
    pending_settles: HashMap<String, (String, usize)>,
    /// Paths currently covered by an in-flight settle timer.
    settle_paths: HashSet<String>,
    /// What `KEYS` are bound to now (read on first render: `keys_for` is
    /// empty during `init`).
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The section view that last handled an event, and its thread.
    view: Option<(u64, String)>,
    /// The pending tick's token. Timers outlive a reload: one an earlier
    /// instance armed has another token and is dropped, so the chains
    /// don't double up. With how long it waits.
    ticking: Option<(String, u32)>,
}

impl Plugin for Background {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Background")
            .description(
                "A thread's background commands and monitors, in the conversation's drawer",
            )
            .capability("read-files")
            .panel(SECTION, "Background")
            .on_phone_in(SECTION, PanelScope::Thread)
            .panel_icon(SECTION, "terminal")
            .panel(SUMMARY, "Background tasks: summary");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        phone::OutputStore::close_stale_handles();
        self.declare(None);
        host::extend(&[Extension {
            point: DRAWER.into(),
            panel: SECTION.into(),
            title: "Background".into(),
            icon: "terminal".into(),
            summary: SUMMARY.into(),
            order: 0,
        }]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let thread = thread_of(view);
        if phone::is_touch_form_factor(view.form_factor) {
            self.declare(thread.as_deref());
            declare_remote_view(view.id, thread.as_deref());
            let Some(thread) = thread else {
                return div();
            };
            let (_, evicted) = phone::touch_remote(
                &mut self.remote,
                &mut self.remote_tick,
                view.id,
                &thread,
                phone::MAX_REMOTE_PANES,
            );
            if evicted {
                self.outputs.prune_unreferenced(&self.remote);
            }
            let tasks = background_tasks(&thread);
            self.arm_timers(&tasks, false);
            let now = host::now();
            self.queue_pending_open_if_needed(view.id, &tasks);
            let Some(pane) = self.remote.get(&view.id) else {
                return div();
            };
            return phone::render(
                view.id,
                pane,
                &tasks,
                &self.outputs,
                now,
                |task| phone::task_command(&thread, task),
                |task| phone::task_fallback_output(&thread, task),
            );
        }
        declare_desktop_view(view.id);
        let Some(thread) = thread else {
            return div();
        };
        let tasks = background_tasks(&thread);
        self.arm_timers(&tasks, view.surface == SUMMARY);
        match view.surface.as_str() {
            SUMMARY => summary(&tasks),
            _ => self.section(view, &thread, &tasks),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view
            && phone::is_touch_form_factor(view.form_factor)
        {
            if let UiEvent::Action(action) = event
                && let Some(thread) = thread_of(view)
            {
                self.handle_phone_action(view.id, &thread, &action);
            }
            return;
        }
        if let Some(view) = view
            && let Some(thread) = prop(view, "thread")
        {
            self.view = Some((view.id, thread));
        }
        match event {
            UiEvent::Timer(t) => {
                let mut changed = false;
                if self.ticking.as_ref().is_some_and(|(token, _)| *token == t) {
                    self.ticking = None;
                    changed = true;
                }
                if let Some((view_id, path)) = self.pending_opens.remove(&t)
                    && let Some(pane) = self.remote.get(&view_id)
                    && pane.attempted_path.as_deref() == Some(path.as_str())
                {
                    let tail_lines = pane.tail_lines;
                    if self.outputs.open_or_refresh(&path, tail_lines) {
                        self.arm_settle(&path, 0);
                    }
                    changed = true;
                }
                if let Some((path, attempt)) = self.pending_settles.remove(&t) {
                    self.settle_paths.remove(&path);
                    if self.outputs.refresh_open(&path, &self.remote)
                        && attempt + 1 < phone::SETTLE_DELAYS_MS.len()
                    {
                        self.arm_settle(&path, attempt + 1);
                    }
                    changed = true;
                }
                for pane in self.remote.values_mut() {
                    if pane.copied_token.as_ref() == Some(&t) {
                        pane.copied_token = None;
                        changed = true;
                    }
                    if pane.stopping.as_ref().is_some_and(|(_, token)| *token == t) {
                        pane.stopping = None;
                        changed = true;
                    }
                }
                if changed {
                    host::request_render();
                }
            }
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&input.text, &key),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            HostEvent::FileChanged(handle) => {
                self.outputs.on_file_changed(handle, &self.remote);
            }
            HostEvent::PluginsChanged => {
                let (changed, settle) = self.outputs.on_plugins_changed(&self.remote);
                for path in settle {
                    self.arm_settle(&path, 0);
                }
                if changed {
                    host::request_render();
                }
            }
            HostEvent::ThreadDeleted(thread) => {
                self.selected.remove(&thread);
                self.remote.retain(|_, p| p.thread != thread);
                self.outputs.prune_unreferenced(&self.remote);
                self.declare(None);
            }
            _ => {}
        }
    }
}

impl Background {
    fn declare(&self, rendering: Option<&str>) {
        let threads = rendering.into_iter().chain(self.remote.values().map(|p| p.thread.as_str()));
        interests::subscribe(&[
            Interest::all(Topic::Threads),
            Interest::threads(Topic::ThreadItems, threads),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Plugins),
        ]);
    }

    fn arm_settle(&mut self, path: &str, attempt: usize) {
        let Some(&delay) = phone::SETTLE_DELAYS_MS.get(attempt) else { return };
        if !self.settle_paths.insert(path.to_owned()) {
            return;
        }
        let token = timer_token("phone-settle");
        host::set_timer(delay, &token);
        self.pending_settles.insert(token, (path.to_owned(), attempt));
    }

    fn arm_timers(&mut self, tasks: &[BackgroundTask], is_summary: bool) {
        if tasks.iter().any(is_running) {
            self.tick(TICK_MS);
        } else if !is_summary {
            // The section shows when finished tasks ended.
            let now = host::now();
            let ages = tasks.iter().filter_map(|t| t.ended_at).map(|end| now.saturating_sub(end));
            if let Some(age) = ages.min() {
                self.tick(if age < 60 { AGES_SECONDS_MS } else { AGES_MINUTES_MS });
            }
        }
    }

    /// Keep `pane.attempted_path` in sync when an open task gains an `output_file`,
    /// queue a single deferred open if not yet opened, and arm a settle check if
    /// an open file finished indexing since its initial read (pure in-memory check,
    /// zero disk I/O in `render()`).
    fn queue_pending_open_if_needed(&mut self, view_id: u64, tasks: &[BackgroundTask]) {
        let Some(pane) = self.remote.get_mut(&view_id) else { return };
        let Some(task_id) = pane.open.as_deref() else { return };
        let Some(path) =
            tasks.iter().find(|t| t.id == task_id).and_then(|t| t.output_file.as_deref())
        else {
            return;
        };
        let path_changed = pane.attempted_path.as_deref() != Some(path);
        if path_changed {
            pane.attempted_path = Some(path.to_owned());
        }
        if let Some(file) = self.outputs.get(path) {
            if !file.done
                && file.error.is_none()
                && !self.settle_paths.contains(path)
                && host::file(file.handle).is_some_and(|info| {
                    info.done || info.lines != file.total_lines || info.error.is_some()
                })
            {
                let path = path.to_owned();
                self.arm_settle(&path, 0);
            }
            return;
        }
        if !path_changed
            || self.outputs.error(path).is_some()
            || self.outputs.waiting
            || self.outputs.declined
        {
            return;
        }
        let token = timer_token("phone-open");
        host::set_timer(0, &token);
        self.pending_opens.insert(token, (view_id, path.to_owned()));
    }

    fn handle_phone_action(&mut self, view_id: u64, thread: &str, action: &str) {
        let tasks = background_tasks(thread);
        let (pane, evicted) = phone::touch_remote(
            &mut self.remote,
            &mut self.remote_tick,
            view_id,
            thread,
            phone::MAX_REMOTE_PANES,
        );
        let mut need_settle: Option<String> = None;
        let mut need_prune = evicted;
        if let Some(task_id) = action.strip_prefix("phone:open:") {
            if let Some(task) = tasks.iter().find(|t| t.id == task_id) {
                let path = task.output_file.clone();
                pane.open_task(task.id.clone(), path.clone());
                let tail_lines = pane.tail_lines;
                if let Some(path) = path {
                    self.outputs.clear_error(&path);
                    if self.outputs.open_or_refresh(&path, tail_lines) {
                        need_settle = Some(path);
                    }
                }
                need_prune = true;
            }
        } else {
            match action {
                "phone:back" => {
                    pane.close_task();
                    need_prune = true;
                }
                "phone:toggle-running" => {
                    pane.running_only = !pane.running_only;
                    pane.list_limit = phone::TASK_PAGE;
                }
                "phone:more" => {
                    pane.list_limit =
                        pane.list_limit.saturating_add(phone::TASK_PAGE).min(phone::MAX_LIST_LIMIT);
                }
                "phone:more-output" => {
                    pane.tail_lines =
                        pane.tail_lines.saturating_add(phone::TAIL_STEP).min(phone::MAX_TAIL_LINES);
                    let tail_lines = pane.tail_lines;
                    if let Some(path) = pane.attempted_path.clone()
                        && self.outputs.open_or_refresh(&path, tail_lines)
                    {
                        need_settle = Some(path);
                    }
                }
                "phone:retry-output" => {
                    let tail_lines = pane.tail_lines;
                    let path = pane
                        .open
                        .as_deref()
                        .and_then(|id| tasks.iter().find(|t| t.id == id))
                        .and_then(|t| t.output_file.clone());
                    pane.attempted_path.clone_from(&path);
                    if let Some(path) = path {
                        self.outputs.clear_error(&path);
                        if self.outputs.open_or_refresh(&path, tail_lines) {
                            need_settle = Some(path);
                        }
                    }
                }
                "phone:stop" => {
                    if let Some(task_id) = pane.open.as_deref()
                        && let Some(task) = tasks.iter().find(|t| t.id == task_id)
                        && can_stop(task)
                    {
                        host::stop_task(thread, &task.id);
                        let token = timer_token("phone-stopping");
                        host::set_timer(phone::STOPPING_MS, &token);
                        pane.stopping = Some((task.id.clone(), token));
                    }
                }
                "phone:copy-output" => {
                    if let Some(task_id) = pane.open.as_deref()
                        && let Some(task) = tasks.iter().find(|t| t.id == task_id)
                        && let Some(text) = phone::copyable_output(task, &self.outputs, || {
                            phone::task_fallback_output(thread, task)
                        })
                    {
                        host::copy_to_clipboard(&text);
                        let token = timer_token("phone-copied");
                        host::set_timer(phone::COPIED_MS, &token);
                        pane.copied_token = Some(token);
                    }
                }
                _ => {}
            }
        }
        if let Some(path) = need_settle {
            self.arm_settle(&path, 0);
        }
        if need_prune {
            self.outputs.prune_unreferenced(&self.remote);
        }
    }

    /// Render again in `ms`, so running times count up and ages stay
    /// current, unless a tick at least as soon is set. A sooner one
    /// replaces a slower one, which then lapses.
    fn tick(&mut self, ms: u32) {
        if self.ticking.as_ref().is_some_and(|(_, set)| *set <= ms) {
            return;
        }
        let token = timer_token("tick");
        host::set_timer(ms, &token);
        self.ticking = Some((token, ms));
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// Read the keys once, and take them while the section has the keyboard.
    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let keys: Vec<_> =
                KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
            host::set_view_keys(
                &keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect::<Vec<_>>(),
            );
            self.keys = Some(keys);
        }
    }

    fn section(&mut self, view: &ViewInfo, thread: &str, tasks: &[BackgroundTask]) -> El {
        self.sync_keys();
        let selected = self.selected_index(thread, tasks);
        let now = host::now();
        let rows =
            tasks.iter().enumerate().map(|(ix, task)| row(thread, task, Some(ix) == selected, now));
        let empty = tasks.is_empty().then(|| {
            div()
                .p(16.)
                .flex_col()
                .gap(6.)
                .child(text("Nothing in the background").text_sm().text_color("text-muted"))
                .child(
                    text(
                        "Background commands and monitors appear here while they \
                         run, and for a while after. Agents have their own tab.",
                    )
                    .text_xs()
                    .text_color("text-faint"),
                )
        });
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(
                div()
                    .id(ROWS)
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .flex_col()
                    .p(6.)
                    .gap(2.)
                    .children(rows)
                    .when_some(empty, |d, e| d.child(e)),
            )
            .when(!tasks.is_empty(), |d| {
                d.child(self.hints(on_computer(view), selected.and_then(|i| tasks.get(i))))
            })
    }

    /// A faint line of the keys. In a paired computer's view, the keys it
    /// binds by default (its own keymap picks them; this Mac's bindings
    /// mean nothing there).
    fn hints(&self, on_computer: bool, selected: Option<&BackgroundTask>) -> El {
        let key = |name: &str| {
            let first = if on_computer {
                KEYS.iter().find(|(n, ..)| *n == name).and_then(|(.., d)| d.first().copied())
            } else {
                self.keys_of(name).first().map(String::as_str)
            };
            first.map(key_label).unwrap_or_default()
        };
        let mut parts = vec![
            format!("{}{} select", key("prev"), key("next")),
            format!("{} go to call", key("reveal")),
            format!("{} output", key("output")),
        ];
        if selected.is_some_and(can_stop) {
            parts.push(format!("{} stop", key("stop")));
        }
        div()
            .flex_none()
            .px(12.)
            .py(6.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .truncate()
            .child(parts.join("  ·  "))
    }

    /// The selected row: the one picked, else the first.
    fn selected_index(&self, thread: &str, tasks: &[BackgroundTask]) -> Option<usize> {
        if tasks.is_empty() {
            return None;
        }
        let picked = self.selected.get(thread);
        Some(picked.and_then(|id| tasks.iter().position(|t| &t.id == id)).unwrap_or(0))
    }

    fn select(&mut self, thread: &str, task: &str) {
        self.selected.insert(thread.to_owned(), task.to_owned());
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if name == "focus" {
            if let Ok(view) = arg.parse() {
                host::focus_view_itself(view);
            }
            return;
        }
        let Some((thread, task)) = arg.split_once('|') else { return };
        self.select(thread, task);
        let Some(task) = host::thread_tasks(thread).into_iter().find(|t| t.id == task) else {
            return;
        };
        match name {
            "stop" if can_stop(&task) => host::stop_task(thread, &task.id),
            "output" => {
                if let Some(file) = &task.output_file {
                    workspace::open_in_thread_tab(
                        self.view.as_ref().map(|(v, _)| *v),
                        thread,
                        &Ref::file(file.clone()).to_string(),
                    );
                }
            }
            "reveal" => {
                if let Some(item) = task.item {
                    host::call_plugin(
                        "hal.conversation",
                        "reveal",
                        &[thread.to_owned(), item.to_string()],
                    );
                }
            }
            // "select": picked above.
            _ => {}
        }
    }

    /// A key the section took while it had the keyboard: by its `name`
    /// when a paired computer pressed it (its keymap picked it), else by
    /// the keystroke this Mac binds.
    fn key(&mut self, name: &str, key: &str) {
        let Some((name, ..)) = KEYS.iter().find(|(n, ..)| {
            if name.is_empty() { self.keys_of(n).iter().any(|k| k == key) } else { *n == name }
        }) else {
            return;
        };
        let Some((_, thread)) = self.view.clone() else { return };
        let tasks = background_tasks(&thread);
        let Some(here) = self.selected_index(&thread, &tasks) else { return };
        let step = match *name {
            "next" => 1,
            "prev" => -1,
            other => {
                let id = &tasks[here].id;
                return self.action(&format!("{other}:{thread}|{id}"));
            }
        };
        let Some(next) = here.checked_add_signed(step).filter(|ix| *ix < tasks.len()) else {
            return;
        };
        self.select(&thread, &tasks[next].id);
        host::scroll_to_child(ROWS, u32::try_from(next).unwrap_or(u32::MAX));
    }
}

fn thread_of(view: &ViewInfo) -> Option<String> {
    view.thread
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| prop(view, "thread").filter(|t| !t.is_empty()))
}

/// Whether `view` is a paired computer's view of a section here: only those
/// come with the thread they're shown for (`view.thread`).
fn on_computer(view: &ViewInfo) -> bool {
    view.form_factor == FormFactor::Desktop && view.thread.as_deref().is_some_and(|t| !t.is_empty())
}

fn declare_desktop_view(view: u64) {
    interests::subscribe_view(
        view,
        &[Interest::all(Topic::Threads), Interest::all(Topic::Keybindings)],
    );
}

fn declare_remote_view(view: u64, thread: Option<&str>) {
    interests::subscribe_view(
        view,
        &[Interest::threads(Topic::Threads, thread), Interest::threads(Topic::ThreadItems, thread)],
    );
}

/// The thread's background commands and monitors: running ones first, then
/// the newest.
fn background_tasks(thread: &str) -> Vec<BackgroundTask> {
    let mut tasks: Vec<BackgroundTask> = host::thread_tasks(thread)
        .into_iter()
        .filter(|t| t.background && t.kind != "local_agent")
        .collect();
    tasks.sort_by(|a, b| is_running(b).cmp(&is_running(a)).then(b.started_at.cmp(&a.started_at)));
    tasks
}

pub(crate) fn can_stop(task: &BackgroundTask) -> bool {
    is_running(task) && task.kind != "codex_terminal_readonly"
}

pub(crate) fn is_running(task: &BackgroundTask) -> bool {
    task.status == "running"
}

/// For the conversation's header: how many are running (nothing when none).
fn summary(tasks: &[BackgroundTask]) -> El {
    let running: Vec<&BackgroundTask> = tasks.iter().filter(|t| is_running(t)).collect();
    if running.is_empty() {
        return div();
    }
    let names: Vec<String> = running.iter().map(|t| format!("• {}", title(t))).collect();
    div().h_full().flex_row().items_center().child(
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(8.)
            .py(2.)
            .rounded_full()
            .bg("surface-hover")
            .text_xs()
            .text_color("text-muted")
            .nowrap()
            .tooltip(format!("Running in the background:\n{}", names.join("\n")))
            .child(spinner())
            .child(format!("{} running", running.len())),
    )
}

fn row(thread: &str, task: &BackgroundTask, selected: bool, now: u64) -> El {
    let arg = format!("{thread}|{}", task.id);
    let running = is_running(task);
    let (status, color) = match task.status.as_str() {
        "running" => ("Running", "accent"),
        "failed" => ("Failed", "danger"),
        "stopped" => ("Stopped", "text-faint"),
        _ => ("Done", "success"),
    };
    let when = if running {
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
    let button = |name: &str, tip: &str, act: &str| {
        icon_button(name).tooltip(tip.to_owned()).on_click(format!("{act}:{arg}"))
    };
    div()
        .flex_row()
        .items_start()
        .gap(8.)
        .px(8.)
        .py(6.)
        .rounded(8.)
        .when(selected, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("select:{arg}"))
        .child(div().flex_none().pt(2.).child(
            icon(kind_icon(task)).size(14.).text_color(if running { "text" } else { "text-faint" }),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(
                    div()
                        .text_sm()
                        .text_color(if running { "text" } else { "text-muted" })
                        .truncate()
                        .tooltip(task.description.clone())
                        .child(title(task)),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .text_xs()
                        .text_color("text-faint")
                        .child(div().flex_none().size(6.).rounded_full().bg(color))
                        .child(div().truncate().child(meta.join(" · "))),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex_row()
                .gap(2.)
                .when(task.item.is_some(), |d| {
                    d.child(button("message", "Go to the tool call", "reveal"))
                })
                .when(task.output_file.is_some(), |d| {
                    d.child(button("file", "Open its output", "output"))
                })
                .when(can_stop(task), |d| d.child(button("stop", "Stop it", "stop"))),
        )
}

/// What it is, in a few words: its description, else its kind.
pub(crate) fn title(task: &BackgroundTask) -> String {
    if !task.description.trim().is_empty() {
        return task.description.clone();
    }
    match (task.tool.as_deref(), task.kind.as_str()) {
        (Some(tool), _) => tool.to_owned(),
        (None, "local_agent") => "Agent".into(),
        _ => "Command".into(),
    }
}

pub(crate) fn kind_icon(task: &BackgroundTask) -> &'static str {
    match (task.tool.as_deref(), task.kind.as_str()) {
        (Some("Monitor"), _) => "search",
        (_, "local_agent") | (Some("Agent" | "Task"), _) => "bot",
        (_, "local_bash") | (Some("Bash"), _) => "terminal",
        _ => "tool",
    }
}

/// "exit 1" from Claude Code's "… completed (exit code 1)".
pub(crate) fn exit_code(summary: &str) -> Option<String> {
    let code = summary
        .strip_prefix("exit code ")
        .or_else(|| summary.rsplit_once("(exit code ")?.1.strip_suffix(')'))?;
    (code != "0").then(|| format!("exit {code}"))
}

/// "12s", "3m 04s", "1h 02m".
pub(crate) fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// How a key looks in the hint line: "↓", "↩", "x".
fn key_label(key: &str) -> String {
    match key {
        "down" => "↓".into(),
        "up" => "↑".into(),
        "enter" => "↩".into(),
        other => other.to_owned(),
    }
}

export_plugin!(Background);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(duration(5), "5s");
        assert_eq!(duration(184), "3m 04s");
        assert_eq!(duration(3720), "1h 02m");
        assert_eq!(exit_code("Background command \"x\" completed (exit code 0)"), None);
        assert_eq!(
            exit_code("Background command \"x\" failed (exit code 2)").as_deref(),
            Some("exit 2")
        );
    }
}
