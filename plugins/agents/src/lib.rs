//! A thread's subagents: every Agent (or older Task) tool call, what it was
//! asked, what it's doing and what it said. A section of the
//! conversation's drawer (`extend` at [`DRAWER`]), with "N agents" in the
//! header while any run.
//!
//! The transcript has each call's input, its steps and its result; the
//! host's task list (`host::thread_tasks`) adds what the stream says about
//! the ones it runs as tasks: status, times, tokens, the output file. A
//! background agent's tool call returns at once, so for those the task is
//! the truth about whether it's still running.

use std::collections::HashMap;

use hal_sdk::{
    interests::{Interest, Topic},
    json, *,
};

const ID: &str = "hal.agents";
/// Where the conversation mounts its drawer's sections.
const DRAWER: &str = "hal.conversation/drawer";
const SECTION: &str = "section";
const SUMMARY: &str = "summary";
/// The section's scrolling box, for `scroll_to_child`.
const ROWS: &str = "rows";
/// Tools that start a subagent.
const AGENT_TOOLS: [&str; 2] = ["Agent", "Task"];
/// Steps shown for the open agent (the latest).
const STEPS_SHOWN: usize = 8;
/// Characters of its prompt and of its result shown.
const PROMPT_CHARS: usize = 600;
const RESULT_CHARS: usize = 2000;
const TICK_MS: u32 = 1000;

/// Keys taken while the section has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 6] = [
    ("next", "Agents: Next agent", &["down", "j"]),
    ("prev", "Agents: Previous agent", &["up", "k"]),
    ("toggle", "Agents: Close the open agent, or open the newest", &["space"]),
    ("reveal", "Agents: Go to the tool call that started it", &["enter"]),
    ("output", "Agents: Open its transcript (JSONL)", &["o"]),
    ("stop", "Agents: Stop it", &["x"]),
];

/// One Agent tool call, as the transcript has it.
#[derive(Clone)]
struct Call {
    item: u64,
    description: String,
    /// `subagent_type`, e.g. "Explore".
    kind: String,
    prompt: String,
    model: String,
    effort: String,
    codex_child: Option<String>,
    background: bool,
    /// (text, is_error).
    output: Option<(String, bool)>,
    steps: Vec<SubStep>,
}

/// What's known of a thread's transcript: item id → its revision and,
/// for agent calls, the call. Items are fetched once, agents again when
/// their revision changes.
#[derive(Default)]
struct Transcript {
    seen: HashMap<u64, (u64, Option<Call>)>,
}

#[derive(Default)]
struct Agents {
    transcripts: HashMap<String, Transcript>,
    saved: HashMap<String, (u64, SavedDetails)>,
    /// Per thread: the open agent's item. None is open until one is picked.
    open: HashMap<String, u64>,
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The section view that last handled an event, and its thread.
    view: Option<(u64, String)>,
    /// The pending tick's token. Timers outlive a reload: one an earlier
    /// instance armed has another token and is dropped, so the chains
    /// don't double up.
    ticking: Option<String>,
    /// The threads our views on screen show (their `thread` props). Read
    /// again only when views come and go (`note_views`), not on every
    /// render: a streaming thread renders each view every frame.
    on_screen: Vec<String>,
}

struct SavedDetails {
    profile: Option<String>,
    path: Option<String>,
    report: Option<String>,
    steps: Vec<SubTool>,
}

impl SavedDetails {
    fn from_json(data: &json::Value) -> Self {
        let field = |name| data.get(name)?.as_str().map(str::to_owned);
        let steps = data
            .get("steps")
            .and_then(json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|step| {
                Some(SubTool {
                    id: String::new(),
                    name: step.get("name")?.as_str()?.to_owned(),
                    summary: step.get("summary")?.as_str()?.to_owned(),
                    status: match step.get("status")?.as_str()? {
                        "failed" => SubStatus::Failed,
                        "running" => SubStatus::Running,
                        _ => SubStatus::Done,
                    },
                })
            })
            .collect();
        Self { profile: field("profile"), path: field("path"), report: field("report"), steps }
    }
}

/// A call with what the host knows of its task.
struct Agent {
    call: Call,
    task: Option<BackgroundTask>,
    status: Status,
}

impl Agent {
    /// It runs in the background: asked to, or (agents run there by
    /// default now) its task says so. Its call then returns at once, and its
    /// result comes later, handed back (`host::task_report`).
    fn background(&self) -> bool {
        self.call.background || self.task.as_ref().is_some_and(|t| t.background)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Running,
    Done,
    Failed,
    Stopped,
}

impl Plugin for Agents {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Agents")
            .description(
                "A thread's subagents: what each is doing or did, in the conversation's drawer",
            )
            .panel(SECTION, "Subagents")
            .panel(SUMMARY, "Subagents: summary");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        host::extend(&[Extension {
            point: DRAWER.into(),
            panel: SECTION.into(),
            title: "Agents".into(),
            icon: "bot".into(),
            summary: SUMMARY.into(),
            order: 5,
        }]);
        self.note_views();
        self.declare(None);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let thread = prop(view, "thread").filter(|t| !t.is_empty());
        self.declare(thread.as_deref());
        declare_view(view.id, thread.as_deref());
        let Some(thread) = thread else {
            return div();
        };
        let agents = self.agents(&thread);
        if agents.iter().any(|a| a.status == Status::Running) && self.ticking.is_none() {
            let token = timer_token("tick");
            host::set_timer(TICK_MS, &token);
            self.ticking = Some(token);
        }
        match view.surface.as_str() {
            SUMMARY => summary(&agents),
            _ => self.section(view, &thread, &agents),
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, _: &Caller) -> Result<String, String> {
        let [thread, child, data] = args.as_slice() else {
            return Err("Expected thread, child and details".into());
        };
        if method != "child-details" {
            return Err(format!("Unknown method {method}"));
        }
        if let Some(&item) = self.open.get(thread)
            && self
                .transcripts
                .get(thread)
                .and_then(|t| t.seen.get(&item)?.1.as_ref()?.codex_child.as_ref())
                == Some(child)
        {
            let value = json::Value::parse(data).ok_or("Invalid child details")?;
            self.saved.insert(thread.clone(), (item, SavedDetails::from_json(&value)));
            host::request_render();
        }
        Ok(String::new())
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view
            && let Some(thread) = prop(view, "thread")
        {
            self.view = Some((view.id, thread));
        }
        match event {
            UiEvent::Timer(t) => {
                if self.ticking.as_ref() == Some(&t) {
                    self.ticking = None;
                    host::request_render();
                }
            }
            UiEvent::Action(action) => self.action(&action),
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.key(&key),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            HostEvent::ThreadDeleted(thread) => {
                self.saved.remove(&thread);
                self.transcripts.remove(&thread);
                self.open.remove(&thread);
            }
            HostEvent::ViewsChanged => self.note_views(),
            _ => {}
        }
    }
}

impl Agents {
    /// The thread's agent calls, newest first, with their tasks.
    fn agents(&mut self, thread: &str) -> Vec<Agent> {
        let transcript = self.transcripts.entry(thread.to_owned()).or_default();
        let keys = host::thread_items(thread);
        for key in &keys {
            match transcript.seen.get(&key.id) {
                // Not an agent call: an item's kind doesn't change.
                Some((_, None)) => continue,
                Some((rev, Some(_))) if *rev == key.rev => continue,
                _ => {}
            }
            let call = match host::thread_item(thread, key.id) {
                Some(Item::Tool(tool)) if AGENT_TOOLS.contains(&tool.name.as_str()) => {
                    Some(call_of(key.id, tool))
                }
                _ => None,
            };
            transcript.seen.insert(key.id, (key.rev, call));
        }
        let tasks = host::thread_tasks(thread);
        let running = host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
        let mut calls: Vec<&Call> =
            transcript.seen.values().filter_map(|(_, c)| c.as_ref()).collect();
        calls.sort_by_key(|c| std::cmp::Reverse(c.item));
        calls
            .into_iter()
            .map(|call| {
                let task = tasks.iter().find(|t| t.item == Some(call.item)).cloned();
                let status = status_of(call, task.as_ref(), running);
                Agent { call: call.clone(), task, status }
            })
            .collect()
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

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

    /// The open agent, if one was picked and is still there.
    fn open_index(&self, thread: &str, agents: &[Agent]) -> Option<usize> {
        let picked = self.open.get(thread)?;
        agents.iter().position(|a| a.call.item == *picked)
    }

    fn section(&mut self, view: &ViewInfo, thread: &str, agents: &[Agent]) -> El {
        self.sync_keys();
        if agents.is_empty() {
            return div().p(16.).flex_col().gap(6.)
                .child(text("No subagents yet").text_sm().text_color("text-muted"))
                .child(
                    text("When this conversation starts an agent, its assignment, progress and result appear here.")
                        .text_xs()
                        .text_color("text-faint"),
                );
        }
        let open_ix = self.open_index(thread, agents);
        let now = host::now();
        let rows = agents.iter().enumerate().map(|(ix, agent)| {
            let open = Some(ix) == open_ix;
            let saved = self
                .saved
                .get(thread)
                .filter(|(item, _)| *item == agent.call.item)
                .map(|(_, data)| data);
            let row = row(thread, agent, open, now, saved);
            if open { div().flex_col().child(row).child(detail(thread, agent, saved)) } else { row }
        });
        let key = |name: &str| self.keys_of(name).first().map(|k| key_label(k)).unwrap_or_default();
        let hints = [
            format!("{}{} open", key("prev"), key("next")),
            format!("{} close", key("toggle")),
            format!("{} go to call", key("reveal")),
            format!("{} transcript", key("output")),
            format!("{} stop", key("stop")),
        ];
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
                    .children(rows),
            )
            .child(
                div()
                    .flex_none()
                    .px(12.)
                    .py(6.)
                    .border_t(1.)
                    .border_color("border")
                    .text_xs()
                    .text_color("text-faint")
                    .truncate()
                    .child(hints.join("  ·  ")),
            )
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if name == "focus" {
            if let Ok(view) = arg.parse() {
                host::focus_view_itself(view);
            }
            return;
        }
        let Some((thread, item)) = arg.split_once('|') else { return };
        let Ok(item) = item.parse::<u64>() else { return };
        // Clicking the open agent closes it; anything else opens the one acted on.
        if name == "select" && self.open.get(thread) == Some(&item) {
            self.open.remove(thread);
            return;
        }
        self.open.insert(thread.to_owned(), item);
        let task = host::thread_tasks(thread).into_iter().find(|t| t.item == Some(item));
        match name {
            "reveal" => host::call_plugin(
                "hal.conversation",
                "reveal",
                &[thread.to_owned(), item.to_string()],
            ),
            "output" => {
                if let Some(file) = task.and_then(|t| t.output_file).or_else(|| {
                    self.saved.get(thread).filter(|(id, _)| *id == item)?.1.path.clone()
                }) {
                    workspace::open_in_thread_tab(
                        self.view.as_ref().map(|(v, _)| *v),
                        thread,
                        &Ref::file(file).as_string(),
                    );
                }
            }
            "stop" => {
                if let Some(task) = task.filter(|t| t.status == "running") {
                    host::stop_task(thread, &task.id);
                }
            }
            // "select": picked above.
            _ => {}
        }
    }

    fn key(&mut self, key: &str) {
        let Some((name, ..)) =
            KEYS.iter().find(|(name, ..)| self.keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        let Some((_, thread)) = self.view.clone() else { return };
        let agents = self.agents(&thread);
        let here = self.open_index(&thread, &agents);
        let next = match (*name, here) {
            ("toggle", Some(_)) => {
                self.open.remove(&thread);
                return;
            }
            // With none open, these open the newest.
            ("next" | "prev" | "toggle", None) => Some(0),
            ("next", Some(here)) => Some(here + 1),
            ("prev", Some(here)) => here.checked_sub(1),
            (other, Some(here)) => {
                let item = agents[here].call.item;
                return self.action(&format!("{other}:{thread}|{item}"));
            }
            (_, None) => None,
        };
        let Some(next) = next.filter(|ix| *ix < agents.len()) else { return };
        self.open.insert(thread.clone(), agents[next].call.item);
        host::scroll_to_child(ROWS, u32::try_from(next).unwrap_or(u32::MAX));
    }
}

/// What one section draws from: what's said in its own thread only, so it
/// doesn't render again while another thread streams. The rest as in
/// [`Agents::declare`].
fn declare_view(view: u64, thread: Option<&str>) {
    interests::subscribe_view(
        view,
        &[
            Interest::all(Topic::Views),
            Interest::threads(Topic::ThreadItems, thread),
            Interest::all(Topic::Threads),
            Interest::all(Topic::Keybindings),
        ],
    );
}

impl Agents {
    /// Note the threads our views on screen show (`on_screen`).
    fn note_views(&mut self) {
        self.on_screen = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID)
            .filter_map(|v| {
                let thread = json::Value::parse(&v.props)?.get("thread")?.as_str()?.to_owned();
                (!thread.is_empty()).then_some(thread)
            })
            .collect();
    }

    /// Say what the sections care about: what's said in the threads they
    /// show (`rendering`, the one being drawn, which may have just mounted,
    /// and those of the others on screen).
    fn declare(&self, rendering: Option<&str>) {
        let threads = rendering.into_iter().chain(self.on_screen.iter().map(String::as_str));
        interests::subscribe(&[
            // Which threads the sections show (`views`).
            Interest::all(Topic::Views),
            // Their agent calls (`thread_items`, `thread_item`): only those
            // threads', as what's said streams.
            Interest::threads(Topic::ThreadItems, threads),
            // Their tasks, status and reports (`thread_tasks`, `thread`,
            // `task_report`), and any thread deleted, to forget it.
            Interest::all(Topic::Threads),
            // The section's keys (`keys_for`, read again when they change).
            Interest::all(Topic::Keybindings),
        ]);
    }
}

fn call_of(item: u64, tool: ToolItem) -> Call {
    let input = json::Value::parse(&tool.input);
    let field = |key: &str| {
        input
            .as_ref()
            .and_then(|i| i.get(key))
            .and_then(json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let background = input
        .as_ref()
        .and_then(|i| i.get("run_in_background"))
        .is_some_and(|v| matches!(v, json::Value::Bool(true)));
    Call {
        item,
        description: field("description"),
        kind: field("subagent_type"),
        prompt: field("prompt"),
        model: field("model"),
        effort: field("reasoning_effort"),
        codex_child: tool.id.strip_prefix("codex-agent-").map(str::to_owned),
        background,
        output: tool.output.map(|o| (o.content, o.is_error)),
        steps: tool.subagent,
    }
}

/// Whether it's still working. A task, if the host has one for it, knows;
/// else the call: no result yet means running while the thread is (and
/// stopped once it isn't), and a result means done (or failed).
fn status_of(call: &Call, task: Option<&BackgroundTask>, thread_running: bool) -> Status {
    if let Some(task) = task {
        return match task.status.as_str() {
            "running" => Status::Running,
            "failed" => Status::Failed,
            "stopped" => Status::Stopped,
            _ => Status::Done,
        };
    }
    match &call.output {
        None if thread_running => Status::Running,
        None => Status::Stopped,
        Some((_, true)) => Status::Failed,
        Some(_) => Status::Done,
    }
}

/// For the conversation's header: how many are working (nothing when none).
fn summary(agents: &[Agent]) -> El {
    let running: Vec<&Agent> = agents.iter().filter(|a| a.status == Status::Running).collect();
    if running.is_empty() {
        return div();
    }
    let names: Vec<String> = running.iter().map(|a| format!("• {}", title(&a.call))).collect();
    let n = running.len();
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
            .tooltip(format!("Agents working:\n{}", names.join("\n")))
            .child(icon("bot").size(12.))
            .child(format!("{n} agent{}", if n == 1 { "" } else { "s" })),
    )
}

fn title(call: &Call) -> String {
    if call.description.trim().is_empty() { "Agent".to_owned() } else { call.description.clone() }
}

fn agent_metadata(agent: &Agent, status: &str, now: u64) -> Vec<String> {
    let call = &agent.call;
    let tools = agent.task.as_ref().and_then(|t| t.tool_uses).unwrap_or_else(|| {
        call.steps.iter().filter(|s| matches!(s, SubStep::Tool(_))).count() as u64
    });
    let mut meta = vec![status.to_owned()];
    if !call.model.is_empty() {
        meta.push(call.model.clone());
    }
    if !call.effort.is_empty() {
        meta.push(call.effort.clone());
    }
    if tools > 0 {
        meta.push(format!("{tools} tool{}", if tools == 1 { "" } else { "s" }));
    }
    if let Some(tokens) = agent.task.as_ref().and_then(|t| t.tokens).filter(|t| *t > 0) {
        meta.push(format!("{} tokens", short_count(tokens)));
    }
    if let Some(task) = &agent.task {
        let end = task.ended_at.unwrap_or(now);
        meta.push(duration(end.saturating_sub(task.started_at)));
    }
    if agent.background() {
        meta.push("in the background".into());
    }
    meta
}

fn row(thread: &str, agent: &Agent, open: bool, now: u64, saved: Option<&SavedDetails>) -> El {
    let call = &agent.call;
    let arg = format!("{thread}|{}", call.item);
    let (status, color) = match agent.status {
        Status::Running => ("Working", "accent"),
        Status::Done => ("Done", "success"),
        Status::Failed => ("Failed", "danger"),
        Status::Stopped => ("Stopped", "text-faint"),
    };
    let mut meta = agent_metadata(agent, status, now);
    if call.model.is_empty()
        && let Some(profile) = saved.and_then(|d| d.profile.as_deref())
    {
        meta.insert(1, profile.to_owned());
    }
    // What it's doing now: its latest tool, while it works.
    let doing = (agent.status == Status::Running)
        .then(|| {
            agent.task.as_ref().and_then(|t| t.last_tool.clone()).or_else(|| {
                call.steps.iter().rev().find_map(|s| match s {
                    SubStep::Tool(t) => Some(format!("{} {}", t.name, t.summary)),
                    SubStep::Text(_) => None,
                })
            })
        })
        .flatten();
    div()
        .flex_row()
        .items_start()
        .gap(8.)
        .px(8.)
        .py(6.)
        .rounded(8.)
        .when(open, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("select:{arg}"))
        .child(div().flex_none().pt(2.).child(
            icon("bot").size(14.).text_color(if agent.status == Status::Running {
                "text"
            } else {
                "text-faint"
            }),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color("text")
                                .tooltip(call.description.clone())
                                .child(title(call)),
                        )
                        .when(!call.kind.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .px(5.)
                                    .rounded(4.)
                                    .bg("surface")
                                    .text_xs()
                                    .text_color("text-faint")
                                    .child(call.kind.clone()),
                            )
                        }),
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
                )
                .when_some(doing, |d, doing| {
                    d.child(div().text_xs().mono().text_color("text-muted").truncate().child(doing))
                }),
        )
}

fn result_text(thread: &str, agent: &Agent) -> Option<String> {
    let call = &agent.call;
    if agent.background() {
        agent.task.as_ref().and_then(|t| {
            let report = call
                .codex_child
                .as_ref()
                .and(call.output.as_ref())
                .map(|(text, _)| text)
                .filter(|text| {
                    !text.is_empty() && text.as_str() != "Agent launched" && t.status != "running"
                })
                .cloned();
            report
                .or_else(|| host::task_report(thread, &t.id))
                .or_else(|| if t.status == "running" { None } else { t.summary.clone() })
        })
    } else {
        call.output.as_ref().map(|(text, _)| text.clone())
    }
    .map(|text| clip(&text, RESULT_CHARS))
}

/// The open agent: its prompt, its latest steps, its result,
/// and what you can do with it.
fn detail(thread: &str, agent: &Agent, saved: Option<&SavedDetails>) -> El {
    let call = &agent.call;
    let arg = format!("{thread}|{}", call.item);
    let heading =
        |label: &str| text(label.to_owned()).text_xs().semibold().text_color("text-faint");
    let tools: Vec<&SubTool> = call
        .steps
        .iter()
        .filter_map(|s| match s {
            SubStep::Tool(t) => Some(t),
            SubStep::Text(_) => None,
        })
        .collect();
    let need_steps = tools.is_empty();
    let tools = if need_steps {
        saved.into_iter().flat_map(|details| &details.steps).collect()
    } else {
        tools
    };
    let shown = &tools[tools.len().saturating_sub(STEPS_SHOWN)..];
    let steps = shown.iter().map(|t| {
        let (mark, color) = match t.status {
            SubStatus::Running => ("•", "accent"),
            SubStatus::Done => ("✓", "success"),
            SubStatus::Failed => ("✗", "danger"),
        };
        div()
            .flex_row()
            .gap(6.)
            .text_xs()
            .min_w_0()
            .child(div().flex_none().w(10.).text_color(color).child(mark))
            .child(div().flex_none().text_color("text-muted").child(t.name.clone()))
            .child(
                div().min_w_0().truncate().mono().text_color("text-faint").child(t.summary.clone()),
            )
    });
    // A background agent's call returns at once ("launched…"): its result
    // is the report it hands back.
    let result = result_text(thread, agent);
    let need_report = result.is_none() && agent.status != Status::Running;
    let result = result.or_else(|| {
        saved.filter(|_| need_report)?.report.as_deref().map(|r| clip(r, RESULT_CHARS))
    });
    let output_file = agent
        .task
        .as_ref()
        .and_then(|t| t.output_file.as_deref())
        .or_else(|| saved?.path.as_deref());
    let running_task = agent.task.as_ref().is_some_and(|t| t.status == "running");
    let button =
        |label: &str, act: &str| ghost_button(label.to_owned()).on_click(format!("{act}:{arg}"));
    div()
        .ml(30.)
        .mr(8.)
        .mb(8.)
        .flex_col()
        .gap(8.)
        .when(!call.prompt.is_empty(), |d| {
            d.child(heading("Asked")).child(
                div()
                    .text_xs()
                    .text_color("text-muted")
                    .max_lines(6)
                    .child(clip(&call.prompt, PROMPT_CHARS)),
            )
        })
        .when(!shown.is_empty(), |d| {
            let more = tools.len() - shown.len();
            d.child(heading(&if more > 0 {
                format!("Latest steps ({more} before)")
            } else {
                "Steps".to_owned()
            }))
            .child(div().flex_col().gap(2.).children(steps))
        })
        .when_some(result, |d, result| {
            d.child(heading(if agent.status == Status::Failed { "Error" } else { "Result" }))
                .child(div().text_xs().text_color("text").child(markdown(result)))
        })
        .when_some(call.codex_child.as_deref(), |d, child| {
            d.child(mount(
                Ref::panel("hal.codex/child-details"),
                "codex-child-details",
                props(&[
                    ("session", child),
                    ("report", if need_report { "yes" } else { "no" }),
                    ("steps", if need_steps { "yes" } else { "no" }),
                    ("thread", thread),
                ]),
            ))
        })
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(6.)
                .child(button("Go to call", "reveal"))
                .when(output_file.is_some(), |d| d.child(button("Transcript", "output")))
                .when(running_task, |d| d.child(button("Stop", "stop"))),
        )
}

/// At most `max` characters, with "…" when cut.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", text.get(..cut).unwrap_or(text).trim_end()),
        None => text.to_owned(),
    }
}

/// "950", "12k", "1.2M".
fn short_count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.),
    }
}

/// "12s", "3m 04s", "1h 02m".
fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

fn key_label(key: &str) -> String {
    match key {
        "down" => "↓".into(),
        "up" => "↑".into(),
        "enter" => "↩".into(),
        other => other.to_owned(),
    }
}

export_plugin!(Agents);

#[cfg(test)]
mod tests {
    use super::*;

    fn call(output: Option<(&str, bool)>) -> Call {
        Call {
            item: 1,
            description: "Find it".into(),
            kind: "Explore".into(),
            prompt: String::new(),
            model: String::new(),
            effort: String::new(),
            codex_child: None,
            background: false,
            output: output.map(|(t, e)| (t.to_owned(), e)),
            steps: Vec::new(),
        }
    }

    #[test]
    fn status_without_a_task_follows_the_call() {
        assert!(status_of(&call(None), None, true) == Status::Running);
        assert!(status_of(&call(None), None, false) == Status::Stopped);
        assert!(status_of(&call(Some(("found", false))), None, false) == Status::Done);
        assert!(status_of(&call(Some(("boom", true))), None, false) == Status::Failed);
    }

    #[test]
    fn formats() {
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(short_count(950), "950");
        assert_eq!(short_count(12_400), "12k");
        assert_eq!(short_count(1_250_000), "1.2M");
        assert_eq!(duration(184), "3m 04s");
    }
}
