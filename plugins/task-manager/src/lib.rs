//! The task manager: what the app and everything it runs costs, in memory and
//! CPU, like a browser's. One row for the app (split into window and GPU
//! memory, the heap, and the rest), one for the plugins, and one per thread's
//! agent session, terminal and anything else running under the app, each
//! with its processes underneath.
//!
//! The figures come from `host::resource-usage`, read once a second while the
//! panel is on screen. CPU is the share of one core used since the previous
//! reading.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
};

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::Panes,
    *,
};

const ID: &str = "hal.task-manager";
const PANEL: &str = "main";
/// The scrolling box of rows, for `scroll_to_child`.
const ROWS: &str = "rows";

fn rows_id(pane_key: &str) -> String {
    format!("{ROWS}:{pane_key}")
}
/// How often the figures refresh.
const TICK_MS: u32 = 1000;
/// Below this width the PID column goes.
const NARROW: f32 = 460.;

/// Keys the panel takes while it has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 9] = [
    ("next", "Task Manager: Next row", &["down", "j"]),
    ("prev", "Task Manager: Previous row", &["up", "k"]),
    ("expand", "Task Manager: Show what's inside", &["right", "l"]),
    ("collapse", "Task Manager: Hide what's inside", &["left", "h"]),
    ("open", "Task Manager: Open the thread, or show what's inside", &["enter"]),
    ("end", "Task Manager: End process", &["x"]),
    ("force", "Task Manager: Force end process", &["shift-x"]),
    ("reload", "Task Manager: Reload plugin", &["r"]),
    ("sort", "Task Manager: Sort by memory, CPU or name", &["s"]),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Memory,
    Cpu,
    Name,
}
persist_enum!(Sort { Memory, Cpu, Name });

impl Sort {
    fn next(self) -> Self {
        match self {
            Sort::Memory => Sort::Cpu,
            Sort::Cpu => Sort::Name,
            Sort::Name => Sort::Memory,
        }
    }
}

/// What's kept across reloads and crashes (in session state).
#[derive(Clone, Debug, Default)]
struct Saved {
    sort: Sort,
    /// Keys of the rows shown open.
    expanded: Vec<String>,
    /// Keys of the rows the user closed that are open by default.
    collapsed: Vec<String>,
    selected: String,
}
persist!(Saved { sort, expanded, collapsed, selected });

/// Per-pane UI state (keyed by layout slot via [`Panes`]), so two Task Manager
/// panes can sort, expand and select independently and workspace switches don't
/// reset them.
#[derive(Default)]
struct PaneUi {
    saved: Saved,
    /// A line under the table: what just happened, or what a key needs.
    status: Option<String>,
    /// A thread's session the user pressed "end" on once: pressing again ends it.
    confirm_end: Option<String>,
    /// Where the selected row was last shown: where the selection stays when
    /// that row goes away (its process ended).
    last_selected: usize,
}

#[derive(Default)]
struct TaskManager {
    /// Per-pane UI state, keyed by layout slot.
    panes: Panes<PaneUi>,
    /// Legacy single-pane saved state, handed to the first pane that opens.
    legacy: Option<Saved>,
    /// The view that last handled an event.
    view: Option<u64>,
    /// The newest reading and the one before it (for CPU rates).
    now: Option<UsageSample>,
    before: Option<UsageSample>,
    /// What `KEYS` are bound to now (read on first render).
    keys: keys::ViewKeys,
    /// The pending tick's token. Timers outlive a reload: one an earlier
    /// instance armed has another token and is dropped, so the chains
    /// don't double up.
    ticking: Option<String>,
}

/// What a row stands for, and so what its keys do.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// Part of the app's own figures: nothing to do.
    None,
    /// A thread's agent session: open the thread; end its process.
    Thread {
        id: String,
        pid: u32,
    },
    Plugin(String),
    Process(u32),
}

/// One row of the table, before it's flattened.
#[derive(Clone, Debug)]
struct Node {
    /// Stable across readings: what selection and expansion follow.
    key: String,
    label: String,
    /// Faint text after the label.
    detail: String,
    /// What it is, on hover.
    tooltip: String,
    icon: &'static str,
    memory: Option<u64>,
    /// Percent of one core.
    cpu: Option<f64>,
    pid: Option<u32>,
    target: Target,
    children: Vec<Node>,
    /// Children keep their order (the app's breakdown, a process tree's
    /// root first) rather than following the sort.
    fixed_order: bool,
    open_by_default: bool,
}

impl Node {
    fn new(key: impl Into<String>, label: impl Into<String>, icon: &'static str) -> Self {
        Node {
            key: key.into(),
            label: label.into(),
            detail: String::new(),
            tooltip: String::new(),
            icon,
            memory: None,
            cpu: None,
            pid: None,
            target: Target::None,
            children: Vec::new(),
            fixed_order: false,
            open_by_default: false,
        }
    }
}

/// A row as shown: a node at a depth.
#[derive(Clone, Debug)]
struct Row {
    depth: usize,
    expandable: bool,
    open: bool,
    node: Node,
}

impl Plugin for TaskManager {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Task Manager")
            .description("Memory and CPU of the app, its plugins, and every thread's agent session and process")
            .panel(PANEL, "Task Manager")
            .panel_scope(PANEL, PanelScope::App)
            .panel_icon(PANEL, "cpu")
            .command("open", "Task Manager", None)
            .capability("process");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        // The figures refresh on the panel's own timer. Panes are keyed by
        // slot (`views`) and keybindings invalidate the footer (`keybindings`).
        // `Topic::Threads` is subscribed per view in `render()` so idle plugins
        // with no open Task Manager pane don't wake on thread events.
        interests::subscribe(&[Interest::all(Topic::Views), Interest::all(Topic::Keybindings)]);
        if let Some(saved) = session::load::<BTreeMap<String, Saved>>("panes") {
            for (slot, saved) in saved {
                self.panes.insert_slot(slot, PaneUi { saved, ..PaneUi::default() });
            }
        } else if let Some(saved) = session::load::<Saved>("view") {
            self.legacy = Some(saved);
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        interests::subscribe_view(
            view.id,
            &[
                Interest::all(Topic::Threads),
                Interest::all(Topic::Views),
                Interest::all(Topic::Keybindings),
            ],
        );
        self.sync_keys();
        self.panes.learn(view.id);
        if self.now.is_none() {
            self.refresh();
        }
        self.tick();
        let legacy = &mut self.legacy;
        let _ = self.panes.get_or_insert_with(view.id, || PaneUi {
            saved: legacy.take().unwrap_or_default(),
            ..PaneUi::default()
        });
        let rows = self.rows(view.id);
        let wide = view.width == 0. || view.width >= NARROW;
        let selected = self.selected_index(view.id, &rows);
        if let Some(ix) = selected
            && let Some(pane) = self.panes.get_mut(view.id)
        {
            pane.last_selected = ix;
            pane.saved.selected.clone_from(&rows[ix].node.key);
        }
        let key = self.panes.key(view.id);
        let body = match &self.now {
            Some(now) if now.sampled_at > 0 => div()
                .id(rows_id(&key))
                .flex_1()
                .min_h_0()
                .scroll_y()
                .flex_col()
                .px(6.)
                .py(4.)
                .children(
                    rows.iter().enumerate().map(|(ix, r)| row(r, Some(ix) == selected, wide)),
                ),
            _ => div()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color("text-muted")
                .child("The app can't measure itself on this system."),
        };
        div()
            .size_full()
            .flex_col()
            .on_click(action("focus", view.id))
            .child(self.summary())
            .child(self.header(view.id, wide))
            .child(body)
            .child(self.footer(view.id))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view {
            self.panes.learn(view.id);
            self.view = Some(view.id);
        }
        match event {
            UiEvent::Timer(t) => {
                if self.ticking.as_ref() == Some(&t) {
                    self.ticking = None;
                    self.refresh();
                    host::request_render();
                }
            }
            UiEvent::Command(command) if command == "open" => {
                host::open(&Ref::panel(format!("{ID}/{PANEL}")).to_string(), Placement::Auto);
            }
            UiEvent::Action(action) => self.action(view.map(|v| v.id).or(self.view), &action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                if let Some(id) = view.map(|v| v.id).or(self.view) {
                    self.key(id, &input, &key);
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                self.keys.invalidate();
                host::request_render();
            }
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => {
                self.panes.sync(ID);
            }
            _ => {}
        }
    }

    fn call(
        &mut self,
        method: &str,
        _args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match method {
            "usage" => {
                self.refresh();
                Ok(self.report())
            }
            "help" | "" => {
                Ok("usage: what the app, its plugins and every process under it use now \
                               (memory, and CPU since the last reading)."
                    .into())
            }
            other => Err(format!("No method \"{other}\" (try `help`).")),
        }
    }
}

impl TaskManager {
    /// Read the figures now, keeping the previous reading for CPU rates.
    fn refresh(&mut self) {
        let sample = host::resource_usage();
        let changed = self.now.as_ref().is_none_or(|now| now.sampled_at != sample.sampled_at);
        if changed {
            self.before = self.now.take();
        }
        self.now = Some(sample);
    }

    /// Read again in a second, while the panel is on screen (it renders).
    fn tick(&mut self) {
        if self.ticking.is_none() {
            let token = timer_token("tick");
            host::set_timer(TICK_MS, &token);
            self.ticking = Some(token);
        }
    }

    fn save(&self) {
        let saved: BTreeMap<String, Saved> =
            self.panes.iter_slots().map(|(slot, p)| (slot.to_owned(), p.saved.clone())).collect();
        session::save("panes", &saved);
    }

    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }

    // ---- The model ---------------------------------------------------------------

    fn rows(&self, view: u64) -> Vec<Row> {
        let Some(now) = &self.now else {
            return Vec::new();
        };
        let saved = self.panes.get(view).map(|p| &p.saved);
        let sort = saved.map_or(Sort::Memory, |s| s.sort);
        let titles: HashMap<String, String> =
            host::threads().into_iter().map(|t| (t.id, t.title.unwrap_or_default())).collect();
        let nodes = tree(now, self.before.as_ref(), &titles);
        let mut rows = Vec::new();
        let expanded: HashSet<&str> =
            saved.into_iter().flat_map(|s| s.expanded.iter().map(String::as_str)).collect();
        let collapsed: HashSet<&str> =
            saved.into_iter().flat_map(|s| s.collapsed.iter().map(String::as_str)).collect();
        let is_open = |node: &Node| {
            !node.children.is_empty()
                && (expanded.contains(node.key.as_str())
                    || (node.open_by_default && !collapsed.contains(node.key.as_str())))
        };
        flatten(nodes, 0, sort, &is_open, &mut rows);
        rows
    }

    fn selected_index(&self, view: u64, rows: &[Row]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let (selected, last) =
            self.panes.get(view).map_or(("", 0), |p| (p.saved.selected.as_str(), p.last_selected));
        let gone = last.min(rows.len() - 1);
        Some(rows.iter().position(|r| r.node.key == selected).unwrap_or(gone))
    }

    fn select(&mut self, view: u64, key: &str) {
        let pane = self.panes.get_or_default(view);
        if pane.saved.selected != key {
            key.clone_into(&mut pane.saved.selected);
            pane.confirm_end = None;
            self.save();
        }
    }

    fn set_open(&mut self, view: u64, key: &str, open: bool) {
        let pane = self.panes.get_or_default(view);
        pane.saved.expanded.retain(|k| k != key);
        pane.saved.collapsed.retain(|k| k != key);
        if open {
            pane.saved.expanded.push(key.to_owned());
        } else {
            pane.saved.collapsed.push(key.to_owned());
        }
        self.save();
    }

    // ---- Doing things -----------------------------------------------------------------

    fn action(&mut self, view: Option<u64>, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if name == "focus" {
            if let Ok(view) = arg.parse() {
                host::focus_view_itself(view);
            }
            host::request_render();
            return;
        }
        let Some(view) = view else { return };
        match name {
            "sort" => {
                self.panes.get_or_default(view).saved.sort = match arg {
                    "cpu" => Sort::Cpu,
                    "name" => Sort::Name,
                    _ => Sort::Memory,
                };
                self.save();
            }
            "select" => self.select(view, arg),
            "toggle" => {
                self.select(view, arg);
                self.run(view, "toggle");
            }
            "open" | "end" | "force" | "reload" => {
                self.select(view, arg);
                self.run(view, name);
            }
            _ => {}
        }
        host::request_render();
    }

    /// A key the panel took while it had the keyboard.
    fn key(&mut self, view: u64, input: &InputState, key: &str) {
        let Some(name) = self.keys.resolve(&KEYS, input, key) else {
            return;
        };
        match name {
            "next" => self.step(view, 1),
            "prev" => self.step(view, -1),
            "sort" => {
                let pane = self.panes.get_or_default(view);
                pane.saved.sort = pane.saved.sort.next();
                self.save();
            }
            other => self.run(view, other),
        }
        host::request_render();
    }

    fn step(&mut self, view: u64, by: isize) {
        let rows = self.rows(view);
        let Some(here) = self.selected_index(view, &rows) else {
            return;
        };
        let Some(next) = here.checked_add_signed(by).filter(|ix| *ix < rows.len()) else {
            return;
        };
        self.select(view, &rows[next].node.key.clone());
        let key = self.panes.key(view);
        host::scroll_to_child(&rows_id(&key), u32::try_from(next).unwrap_or(u32::MAX));
    }

    /// Do `what` to the selected row.
    fn run(&mut self, view: u64, what: &str) {
        let rows = self.rows(view);
        let Some(ix) = self.selected_index(view, &rows) else {
            return;
        };
        let row = &rows[ix];
        let key = row.node.key.clone();
        match what {
            "expand" if row.expandable => self.set_open(view, &key, true),
            "collapse" if row.open => self.set_open(view, &key, false),
            // On a row inside another: go up to it.
            "collapse" if row.depth > 0 => {
                if let Some(parent) = rows[..ix].iter().rev().find(|r| r.depth < row.depth) {
                    let parent = parent.node.key.clone();
                    self.select(view, &parent);
                    if let Some(at) = rows.iter().position(|r| r.node.key == parent) {
                        let pane_key = self.panes.key(view);
                        host::scroll_to_child(
                            &rows_id(&pane_key),
                            u32::try_from(at).unwrap_or(u32::MAX),
                        );
                    }
                }
            }
            "toggle" if row.expandable => self.set_open(view, &key, !row.open),
            "open" => match &row.node.target {
                Target::Thread { id, .. } => {
                    host::open(&Ref::thread(id.clone()).to_string(), Placement::Auto)
                }
                _ if row.expandable => self.set_open(view, &key, !row.open),
                _ => {}
            },
            "reload" => match &row.node.target {
                Target::Plugin(id) => {
                    host::reload_plugin(id);
                    self.panes.get_or_default(view).status =
                        Some(format!("Reloaded {}.", row.node.label));
                }
                _ => {
                    self.panes.get_or_default(view).status =
                        Some("Only a plugin can be reloaded.".into());
                }
            },
            "end" | "force" => self.end(view, row.clone(), what == "force"),
            _ => {}
        }
    }

    fn end(&mut self, view: u64, row: Row, force: bool) {
        let (pid, thread) = match &row.node.target {
            Target::Thread { pid, .. } => (*pid, true),
            Target::Process(pid) => (*pid, false),
            _ => {
                self.panes.get_or_default(view).status =
                    Some("That's part of the app itself: there's no process to end.".into());
                return;
            }
        };
        // Ending a session stops the thread's turn: make sure.
        let confirmed = self
            .panes
            .get(view)
            .is_some_and(|p| p.confirm_end.as_deref() == Some(row.node.key.as_str()));
        if thread && !confirmed {
            let key = keys::pretty(if force { "force" } else { "end" });
            let pane = self.panes.get_or_default(view);
            pane.status = Some(format!(
                "Ending “{}” stops its agent session and any turn in progress. Press {} again to end it.",
                row.node.label, key
            ));
            pane.confirm_end = Some(row.node.key);
            return;
        }
        let status = match host::end_process(pid, force) {
            Ok(()) => format!(
                "{} {} (pid {pid}).",
                if force { "Killed" } else { "Ended" },
                row.node.label
            ),
            Err(err) => err,
        };
        let pane = self.panes.get_or_default(view);
        pane.confirm_end = None;
        pane.status = Some(status);
    }

    // ---- Drawing --------------------------------------------------------------------

    /// The line at the top: the app and everything it runs, all told.
    fn summary(&self) -> El {
        let Some(now) = self.now.as_ref().filter(|n| n.sampled_at > 0) else {
            return div();
        };
        let total = now.app.footprint + now.processes.iter().map(|p| p.footprint).sum::<u64>();
        let cpu =
            rate(now.app.cpu_ns, self.before.as_ref().map(|b| b.app.cpu_ns), self.elapsed_ns())
                .map(|app| {
                    app + now
                        .processes
                        .iter()
                        .filter_map(|p| rate(p.cpu_ns, self.before_cpu(p.pid), self.elapsed_ns()))
                        .sum::<f64>()
                });
        let mut parts = vec![format!("{} in all", bytes(total))];
        if let Some(cpu) = cpu {
            parts.push(format!("{} CPU", percent(cpu)));
        }
        parts.push(format!(
            "{} process{}",
            now.processes.len() + 1,
            if now.processes.is_empty() { "" } else { "es" }
        ));
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .pt(10.)
            .pb(6.)
            .child(text("Halicarnassus and everything it runs").text_sm().medium().truncate())
            .child(text(parts.join(" · ")).text_xs().text_color("text-muted").nowrap())
    }

    fn header(&self, view: u64, wide: bool) -> El {
        let sort = self.panes.get(view).map_or(Sort::Memory, |p| p.saved.sort);
        let column = |label: &str, by: Sort, arg: &str| {
            let on = sort == by;
            div()
                .flex_row()
                .gap(2.)
                .items_center()
                .cursor_pointer()
                .text_color(if on { "text" } else { "text-faint" })
                .hover(|s| s.text_color("text"))
                .on_click(format!("sort:{arg}"))
                .child(label.to_owned())
                .when(on, |d| d.child(icon("chevron-down").size(10.)))
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .px(14.)
            .py(4.)
            .border_b(1.)
            .border_color("border")
            .text_xs()
            .child(div().flex_1().min_w_0().child(column("Task", Sort::Name, "name")))
            .child(div().w(84.).flex_row().justify_end().child(column(
                "Memory",
                Sort::Memory,
                "memory",
            )))
            .child(div().w(64.).flex_row().justify_end().child(column("CPU", Sort::Cpu, "cpu")))
            .when(wide, |d| {
                d.child(div().w(64.).text_right().text_color("text-faint").child("PID"))
            })
            .child(div().w(54.))
    }

    fn footer(&self, view: u64) -> El {
        let focused = host::focused_view() == Some(view);
        let status = self.panes.get(view).and_then(|p| p.status.clone());
        let hints = keys::hint_text(focused, "  ·  ", || {
            let key = keys::pretty;
            [
                (format!("{}{}", key("prev"), key("next")), "select"),
                (format!("{}{}", key("collapse"), key("expand")), "open/close"),
                (key("open"), "open thread"),
                (key("end"), "end"),
                (key("reload"), "reload plugin"),
                (key("sort"), "sort"),
            ]
        });
        div()
            .flex_none()
            .flex_col()
            .border_t(1.)
            .border_color("border")
            .when_some(status, |d, status| {
                d.child(div().px(12.).pt(6.).text_xs().text_color("text-muted").child(status))
            })
            .child(div().px(12.).py(6.).text_xs().text_color("text-faint").truncate().child(hints))
    }

    // ---- For `hal call task-manager usage` -------------------------------------------

    fn report(&self) -> String {
        let mut out = String::new();
        let expand_all = |_: &Node| true;
        let Some(now) = &self.now else { return out };
        let titles: HashMap<String, String> =
            host::threads().into_iter().map(|t| (t.id, t.title.unwrap_or_default())).collect();
        let mut rows = Vec::new();
        flatten(tree(now, self.before.as_ref(), &titles), 0, Sort::Memory, &expand_all, &mut rows);
        let _ = writeln!(out, "{:<56} {:>10} {:>7} {:>7}", "Task", "Memory", "CPU", "PID");
        for row in rows {
            let n = &row.node;
            let mut label = format!("{}{}", "  ".repeat(row.depth), n.label);
            if matches!(n.target, Target::Thread { .. }) {
                label.push_str(" (agent session)");
            } else if !n.detail.is_empty() {
                let _ = write!(label, " ({})", n.detail);
            }
            let label: String = label.chars().take(56).collect();
            let _ = writeln!(
                out,
                "{label:<56} {:>10} {:>7} {:>7}",
                n.memory.map(bytes).unwrap_or_default(),
                n.cpu.map(percent).unwrap_or_default(),
                n.pid.map(|p| p.to_string()).unwrap_or_default(),
            );
        }
        let total = now.app.footprint + now.processes.iter().map(|p| p.footprint).sum::<u64>();
        let _ = writeln!(out, "\nThe app and everything it runs: {}", bytes(total));
        out.push_str(
            "Plugin memory is WebAssembly memory inside the app's own figure (an upper bound).\n",
        );
        out
    }

    fn elapsed_ns(&self) -> Option<u64> {
        let now = self.now.as_ref()?.sampled_at;
        let before = self.before.as_ref()?.sampled_at;
        (before > 0 && now > before).then(|| (now - before) * 1_000_000)
    }

    fn before_cpu(&self, pid: u32) -> Option<u64> {
        self.before.as_ref()?.processes.iter().find(|p| p.pid == pid).map(|p| p.cpu_ns)
    }
}

/// One row of the table, with its actions when it's selected.
fn row(row: &Row, selected: bool, wide: bool) -> El {
    let node = &row.node;
    let key = &node.key;
    let faint = matches!(node.target, Target::None) && row.depth > 0;
    let chevron = if row.expandable {
        icon_button(if row.open { "chevron-down" } else { "chevron-right" })
            .on_click(format!("toggle:{key}"))
    } else {
        div().w(24.).flex_none()
    };
    let button = |name: &str, tip: &str, act: &str| {
        icon_button(name).tooltip(tip.to_owned()).on_click(format!("{act}:{key}"))
    };
    let buttons = div().w(54.).flex_none().flex_row().justify_end().gap(2.).when(selected, |d| {
        match &node.target {
            Target::Thread { .. } => d
                .child(button("message", "Open the thread", "open"))
                .child(button("stop", "End its agent session", "end")),
            Target::Process(_) => d.child(button("x", "End process", "end")),
            Target::Plugin(_) => d.child(button("refresh", "Reload plugin", "reload")),
            Target::None => d,
        }
    });
    div()
        .flex_row()
        .items_center()
        .h(28.)
        .pl(4. + 16. * row.depth as f32)
        .pr(4.)
        .rounded(6.)
        .text_sm()
        .when(selected, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("select:{key}"))
        .child(chevron)
        .child(icon(node.icon).size(14.).text_color(if faint {
            "text-faint"
        } else {
            "text-muted"
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(6.)
                .pl(6.)
                .when(!node.tooltip.is_empty(), |d| d.tooltip(node.tooltip.clone()))
                .child(
                    div()
                        .truncate()
                        .text_color(if faint { "text-muted" } else { "text" })
                        .child(node.label.clone()),
                )
                .when(!node.detail.is_empty(), |d| {
                    d.child(
                        // Shrinks too, so a long detail (a terminal's id) in a
                        // narrow pane can't run into the Memory column.
                        text(node.detail.clone())
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color("text-faint"),
                    )
                }),
        )
        .child(
            div()
                .w(84.)
                .flex_none()
                .text_right()
                .mono()
                .text_xs()
                .child(node.memory.map(bytes).unwrap_or_default()),
        )
        .child(
            div()
                .w(64.)
                .flex_none()
                .text_right()
                .mono()
                .text_xs()
                .text_color("text-muted")
                .child(node.cpu.map(percent).unwrap_or_default()),
        )
        .when(wide, |d| {
            d.child(
                div()
                    .w(64.)
                    .flex_none()
                    .text_right()
                    .mono()
                    .text_xs()
                    .text_color("text-faint")
                    .child(node.pid.map(|p| p.to_string()).unwrap_or_default()),
            )
        })
        .child(buttons)
}

/// The table, from a reading (and the one before it, for CPU).
fn tree(
    now: &UsageSample,
    before: Option<&UsageSample>,
    titles: &HashMap<String, String>,
) -> Vec<Node> {
    let elapsed = before
        .map(|b| b.sampled_at)
        .filter(|&b| b > 0 && now.sampled_at > b)
        .map(|b| (now.sampled_at - b) * 1_000_000);
    let cpu_before: HashMap<u32, u64> =
        before.map(|b| b.processes.iter().map(|p| (p.pid, p.cpu_ns)).collect()).unwrap_or_default();
    let busy_before: HashMap<&str, u64> = before
        .map(|b| b.plugins.iter().map(|p| (p.id.as_str(), p.busy_ns)).collect())
        .unwrap_or_default();
    let cpu_of = |p: &ProcessUsage| rate(p.cpu_ns, cpu_before.get(&p.pid).copied(), elapsed);

    let mut nodes = vec![
        app_node(&now.app, before.map(|b| b.app.cpu_ns), elapsed),
        plugins_node(&now.plugins, &busy_before, elapsed),
    ];

    // Everything under the app, a group per child of the app.
    let mut children: HashMap<u32, Vec<&ProcessUsage>> = HashMap::new();
    for p in &now.processes {
        children.entry(p.parent).or_default().push(p);
    }
    for root in children.get(&now.app.pid).cloned().unwrap_or_default() {
        let mut group = if let Some(thread) = &root.thread {
            let title = titles.get(thread).filter(|t| !t.is_empty()).cloned();
            let mut g = Node::new(
                format!("thread:{thread}"),
                title.unwrap_or_else(|| "New thread".into()),
                "message",
            );
            g.tooltip = "A thread's agent session, and what it runs".into();
            g.target = Target::Thread { id: thread.clone(), pid: root.pid };
            g
        } else if let Some((plugin, id)) = &root.plugin_process {
            let name = now
                .plugins
                .iter()
                .find(|p| &p.id == plugin)
                .map_or(plugin.as_str(), |p| p.name.as_str());
            let mut g = Node::new(
                format!("proc:{plugin}/{id}"),
                format!("{name}: {}", root.name),
                "terminal",
            );
            g.detail.clone_from(id);
            g.target = Target::Process(root.pid);
            g
        } else {
            let mut g = Node::new(format!("pid:{}", root.pid), root.name.clone(), "tool");
            g.target = Target::Process(root.pid);
            g
        };
        group.pid = Some(root.pid);
        group.fixed_order = true;
        // The root itself, then what runs under it.
        let mut inside = Vec::new();
        subtree(root, 0, &children, &cpu_of, &mut inside);
        group.memory = Some(inside.iter().filter_map(|n| n.memory).sum());
        group.cpu = sum_cpu(&inside);
        // A lone process needs no rows inside.
        if inside.len() > 1 {
            group.children = nest(inside);
        }
        nodes.push(group);
    }
    nodes
}

/// The app, split up.
fn app_node(app: &AppUsage, cpu_before: Option<u64>, elapsed: Option<u64>) -> Node {
    let mut app_node = Node::new("app", "Halicarnassus", "halicarnassus");
    app_node.detail = "this app".into();
    app_node.memory = Some(app.footprint);
    app_node.cpu = rate(app.cpu_ns, cpu_before, elapsed);
    app_node.pid = Some(app.pid);
    app_node.fixed_order = true;
    app_node.open_by_default = true;
    // Only the Mac splits the app's memory up: elsewhere there are no parts to show.
    if app.graphics == 0 && app.heap == 0 {
        return app_node;
    }
    let rest = app.footprint.saturating_sub(app.graphics + app.heap);
    for (key, label, tooltip, icon, memory) in [
        (
            "app:graphics",
            "Window and GPU",
            "The window's frame buffers (a few, each the size of the window) and GPU memory: glyph and image atlases, drawing buffers.",
            "layout",
            app.graphics,
        ),
        (
            "app:heap",
            "Heap in use",
            "Memory the app has allocated and not freed: threads, transcripts, text layout, highlighting.",
            "list",
            app.heap_in_use.min(app.heap),
        ),
        (
            "app:heap-free",
            "Heap, freed and kept",
            "Memory freed but still held by the allocator for reuse. The system takes it back when it needs it.",
            "list",
            app.heap.saturating_sub(app.heap_in_use),
        ),
        (
            "app:other",
            "Code and the rest",
            "Everything else: the app's own data, stacks, the plugins' WebAssembly memory.",
            "code",
            rest,
        ),
    ] {
        let mut part = Node::new(key, label, icon);
        part.tooltip = tooltip.into();
        part.memory = Some(memory);
        app_node.children.push(part);
    }
    app_node
}

/// The plugins: their WebAssembly memory, inside the app's own figure.
fn plugins_node(
    plugins_now: &[PluginUsage],
    busy_before: &HashMap<&str, u64>,
    elapsed: Option<u64>,
) -> Node {
    let mut plugins = Node::new("plugins", "Plugins", "puzzle");
    plugins.detail = "inside the app".into();
    for p in plugins_now {
        let mut node = Node::new(format!("plugin:{}", p.id), p.name.clone(), "puzzle");
        node.detail.clone_from(&p.id);
        node.memory = Some(p.memory);
        node.cpu = rate(p.busy_ns, busy_before.get(p.id.as_str()).copied(), elapsed);
        node.target = Target::Plugin(p.id.clone());
        plugins.children.push(node);
    }
    plugins.memory = Some(plugins.children.iter().filter_map(|n| n.memory).sum());
    plugins.cpu = sum_cpu(&plugins.children);
    plugins
}

/// A process and everything under it, depth first, as (depth-tagged) nodes.
fn subtree(
    p: &ProcessUsage,
    depth: usize,
    children: &HashMap<u32, Vec<&ProcessUsage>>,
    cpu_of: &dyn Fn(&ProcessUsage) -> Option<f64>,
    out: &mut Vec<Node>,
) {
    let mut node = Node::new(format!("pid:{}", p.pid), p.name.clone(), "terminal");
    node.memory = Some(p.footprint);
    node.cpu = cpu_of(p);
    node.pid = Some(p.pid);
    node.target = Target::Process(p.pid);
    // Depth rides along in `detail` until `nest` builds the tree.
    node.detail = depth.to_string();
    out.push(node);
    for child in children.get(&p.pid).into_iter().flatten() {
        subtree(child, depth + 1, children, cpu_of, out);
    }
}

/// Depth-tagged nodes (from `subtree`) into a tree, each open by default.
fn nest(flat: Vec<Node>) -> Vec<Node> {
    fn take(flat: &mut std::iter::Peekable<std::vec::IntoIter<Node>>, depth: usize) -> Vec<Node> {
        let mut out = Vec::new();
        while let Some(next) = flat.peek() {
            let d: usize = next.detail.parse().unwrap_or(0);
            if d < depth {
                break;
            }
            let Some(mut node) = flat.next() else { break };
            node.detail.clear();
            node.children = take(flat, d + 1);
            node.open_by_default = true;
            out.push(node);
        }
        out
    }
    take(&mut flat.into_iter().peekable(), 0)
}

fn sum_cpu(nodes: &[Node]) -> Option<f64> {
    let rates: Vec<f64> = nodes.iter().filter_map(|n| n.cpu).collect();
    (!rates.is_empty()).then(|| rates.iter().sum())
}

/// Sort and flatten the shown rows. The app stays first.
fn flatten(
    mut nodes: Vec<Node>,
    depth: usize,
    sort: Sort,
    is_open: &impl Fn(&Node) -> bool,
    out: &mut Vec<Row>,
) {
    if depth == 0 {
        // The app first; the rest by the sort.
        let app = nodes.iter().position(|n| n.key == "app").map(|ix| nodes.remove(ix));
        sort_nodes(&mut nodes, sort);
        if let Some(app) = app {
            nodes.insert(0, app);
        }
    }
    for node in nodes {
        let open = is_open(&node);
        let mut node = node;
        let mut children = std::mem::take(&mut node.children);
        if !node.fixed_order {
            sort_nodes(&mut children, sort);
        }
        let expandable = !children.is_empty();
        out.push(Row { depth, expandable, open, node });
        if open {
            flatten(children, depth + 1, sort, is_open, out);
        }
    }
}

fn sort_nodes(nodes: &mut [Node], sort: Sort) {
    match sort {
        Sort::Memory => nodes.sort_by_key(|n| Reverse(n.memory)),
        Sort::Cpu => nodes.sort_by(|a, b| b.cpu.unwrap_or(0.).total_cmp(&a.cpu.unwrap_or(0.))),
        Sort::Name => nodes.sort_by_key(|n| n.label.to_lowercase()),
    }
}

/// Percent of one core used between two readings of a CPU time.
fn rate(now_ns: u64, before_ns: Option<u64>, elapsed_ns: Option<u64>) -> Option<f64> {
    let elapsed = elapsed_ns.filter(|&e| e > 0)?;
    let used = now_ns.saturating_sub(before_ns?);
    Some(used as f64 / elapsed as f64 * 100.)
}

fn percent(p: f64) -> String {
    if p < 0.05 {
        "0%".into()
    } else if p < 10. {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}

/// "980 KB", "41.2 MB", "1.13 GB" (powers of 1024, as Activity Monitor).
fn bytes(n: u64) -> String {
    const KB: f64 = 1024.;
    let n = n as f64;
    if n < KB * KB {
        format!("{:.0} KB", n / KB)
    } else if n < KB * KB * KB {
        let mb = n / KB / KB;
        if mb < 100. { format!("{mb:.1} MB") } else { format!("{mb:.0} MB") }
    } else {
        format!("{:.2} GB", n / KB / KB / KB)
    }
}

export_plugin!(TaskManager);

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, name: &str, footprint: u64, cpu_ns: u64) -> ProcessUsage {
        ProcessUsage {
            pid,
            parent,
            name: name.into(),
            footprint,
            cpu_ns,
            thread: None,
            plugin_process: None,
        }
    }

    fn sample(at: u64, processes: Vec<ProcessUsage>) -> UsageSample {
        UsageSample {
            sampled_at: at,
            app: AppUsage {
                pid: 1,
                footprint: 400 << 20,
                footprint_peak: 500 << 20,
                cpu_ns: 0,
                graphics: 250 << 20,
                heap: 120 << 20,
                heap_in_use: 75 << 20,
            },
            plugins: vec![PluginUsage {
                id: "hal.x".into(),
                name: "X".into(),
                memory: 2 << 20,
                busy_ns: 0,
                calls: 3,
            }],
            processes,
        }
    }

    #[test]
    fn formats() {
        assert_eq!(bytes(1000 * 1024), "1000 KB");
        assert_eq!(bytes(41 << 20), "41.0 MB");
        assert_eq!(bytes(300 << 20), "300 MB");
        assert_eq!(bytes(3 << 30), "3.00 GB");
        assert_eq!(percent(0.01), "0%");
        assert_eq!(percent(3.21), "3.2%");
        assert_eq!(percent(42.4), "42%");
        assert_eq!(rate(2_000_000, Some(1_000_000), Some(10_000_000)), Some(10.));
        assert_eq!(rate(2_000_000, None, Some(10_000_000)), None);
    }

    #[test]
    fn an_app_without_a_memory_split_has_no_parts() {
        let mut now = sample(1000, Vec::new());
        now.app.graphics = 0;
        now.app.heap = 0;
        now.app.heap_in_use = 0;
        let app = app_node(&now.app, None, None);
        assert_eq!(app.memory, Some(400 << 20));
        assert!(app.children.is_empty());
        // The Mac's split gives four.
        assert_eq!(app_node(&sample(1000, Vec::new()).app, None, None).children.len(), 4);
    }

    #[test]
    fn a_session_groups_what_it_runs() {
        let mut claude = process(10, 1, "claude", 100 << 20, 0);
        claude.thread = Some("t1".into());
        let before = sample(1000, vec![claude.clone(), process(11, 10, "zsh", 2 << 20, 0)]);
        claude.cpu_ns = 500_000_000;
        let now = sample(
            2000,
            vec![
                claude,
                process(11, 10, "zsh", 2 << 20, 0),
                process(12, 11, "cargo", 50 << 20, 0),
                process(20, 1, "git", 1 << 20, 0),
            ],
        );
        let titles = HashMap::from([("t1".to_owned(), "Fix the bug".to_owned())]);
        let nodes = tree(&now, Some(&before), &titles);
        let session = nodes.iter().find(|n| n.key == "thread:t1").expect("a group for the session");
        assert_eq!(session.label, "Fix the bug");
        assert_eq!(session.memory, Some(152 << 20));
        assert_eq!(session.cpu, Some(50.));
        assert_eq!(session.target, Target::Thread { id: "t1".into(), pid: 10 });
        // claude › zsh › cargo
        assert_eq!(session.children.len(), 1);
        assert_eq!(session.children[0].label, "claude");
        assert_eq!(session.children[0].children[0].children[0].label, "cargo");
        // A lone process: no rows inside.
        let git = nodes.iter().find(|n| n.key == "pid:20").expect("git");
        assert!(git.children.is_empty());

        let mut rows = Vec::new();
        flatten(nodes, 0, Sort::Memory, &|n: &Node| n.open_by_default, &mut rows);
        let keys: Vec<&str> = rows.iter().map(|r| r.node.key.as_str()).collect();
        // The app first, open; then by memory: the session, plugins, git.
        assert_eq!(
            keys,
            [
                "app",
                "app:graphics",
                "app:heap",
                "app:heap-free",
                "app:other",
                "thread:t1",
                "plugins",
                "pid:20"
            ]
        );
        assert_eq!(rows[4].node.memory, Some(30 << 20));
    }
}
