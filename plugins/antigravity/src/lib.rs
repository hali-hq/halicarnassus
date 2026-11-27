//! Google's Antigravity as an agent provider (`hal.antigravity`): each
//! thread's agent is an `agy acp` process holding one Antigravity session,
//! spoken to over the Agent Client Protocol (see `sdk::agent` and `acp`).
//!
//! - **Off until the user turns it on** in Settings › Providers › Antigravity
//!   (this plugin's `settings` panel, kept in `host::kv`). While off,
//!   Antigravity isn't run and the picker leaves its models out; threads
//!   already on it keep working, as a thread can't change provider.
//! - **Models:** when on, at startup a short-lived `agy acp` opens a session
//!   and lists the models it offers (with their thinking levels as effort
//!   levels); until it answers, or if `agy` can't run or isn't logged in,
//!   the provider says it isn't available. The Settings tab says which.
//! - **Sessions:** `agent.start` spawns `agy acp`, logs in (`authenticate`)
//!   and opens a session (`session/new`) or picks one up
//!   (`session/resume`); its id is the session id the app resumes by. A
//!   message starts a turn (`session/prompt`). ACP can't add to a running
//!   turn, so a message sent meanwhile waits for it to end and starts the
//!   next; the agent's echo says when it was read. Model, thinking level
//!   and mode are session config options. Approvals are permission cards, and
//!   `ask_question` form elicitations (`elicitation/create`) are `AskUserQuestion`
//!   cards.
//! - **The `hal` tool** is given to Antigravity as an MCP server. Its calls
//!   go through without asking, unless the thread's rules ask before `hal`
//!   commands ([`agent::Rules::asks_before_hal`]).
//! - **Full access:** Antigravity has none; it runs in `auto` mode, and we
//!   allow whatever it still asks about.
//! - **No forks:** Antigravity can't copy a session, so forking a thread on
//!   it is refused.
//!
//! What we know about each session (the ACP session, the turn, requests in
//! flight, approvals waiting, the message streaming) is in session storage,
//! with the offset of the next unread line, so a fresh instance (after a
//! crash, reload or restart in place) carries on.

mod acp;
mod quota;

use std::collections::BTreeMap;

use acp::{object, str_field, string};
use hal_sdk::{
    PermissionMode,
    agent::{
        self, BlockKind, Command, ContentBlock, Delta, Event, ProviderInfo, Request, StartRequest,
    },
    json::Value,
    process::{self, Lines, Output, Spawn},
    *,
};

const ID: &str = "hal.antigravity";
const NAME: &str = "Antigravity";
const SESSIONS: &str = "sessions";
/// The short-lived `agy acp` that lists models.
const PROBE: &str = "probe";
/// `agy --version`, run while Antigravity is off to tell whether it's installed.
const DETECT: &str = "detect";
/// `agy --output-format json -p /usage`, run when Settings › Antigravity opens
/// (or on Refresh) to show each model group's remaining allowance.
const QUOTA: &str = "quota";
/// Re-check the usage allowance when Settings opens again after this many seconds.
const QUOTA_STALE_SECS: u64 = 60;
/// Our Settings section, a tab in Settings › Providers.
const SETTINGS: &str = "settings";
/// `host::kv_*`: `on` once the user turned Antigravity on. Unset: off.
const ENABLED_KEY: &str = "enabled";
/// The command that turns Antigravity on or off.
const TOGGLE: &str = "toggle";
const INSTALL_URL: &str = "https://antigravity.google";
/// What to do when Antigravity says it needs a login.
pub(crate) const LOG_IN: &str = "Antigravity isn't logged in: run `agy` in a terminal and log in.";
/// The composer: its `models` panel lists our models to tick or untick.
const COMPOSER: &str = "hal.composer";
/// The probe's requests: the one whose answer lists the models.
const PROBE_SESSION: u64 = 3;

/// Whether Antigravity can run threads, as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq)]
enum Status {
    /// Turned off in Settings: Antigravity isn't run.
    #[default]
    Off,
    /// Asking Antigravity for its models.
    Looking,
    /// Antigravity answered with this many models.
    Ready(usize),
    /// Why Antigravity can't run threads.
    Unavailable(String),
}

/// The agent's message streaming now: one block of text or thinking.
#[derive(Clone, Debug, Default, PartialEq)]
struct Open {
    /// Its id, as in `MessageStart`.
    message_id: String,
    /// Thinking rather than text.
    thinking: bool,
    /// What streamed so far.
    text: String,
}
persist!(Open { message_id, thinking, text });

/// A startup JSON-RPC request waiting for the previous step to answer.
#[derive(Clone, Debug, Default, PartialEq)]
struct RpcStep {
    purpose: String,
    method: String,
    params: Value,
}
persist!(RpcStep { purpose, method, params });

/// One agent: the `agy acp` process whose id is the session id.
#[derive(Clone, Debug, Default)]
struct Sess {
    /// Where the next unread line of its output starts.
    offset: u64,
    next_id: u64,
    /// The ACP session, once open.
    session: Option<String>,
    /// The session being picked up, while `session/resume` hasn't answered.
    resume: Option<String>,
    /// Startup requests (`authenticate`, `session/new` or `session/resume`)
    /// waiting for the previous one to answer.
    open_steps: Vec<RpcStep>,
    /// Config options (`model`, `thought_level`, `mode`) waiting to be sent
    /// one by one before the next turn starts.
    config_queue: Vec<(String, String)>,
    /// A `session/prompt` is running: a turn.
    prompting: bool,
    cwd: String,
    mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    /// The model the session runs on, as Antigravity names it (for usage).
    current_model: Option<String>,
    /// Requests waiting for an answer: id → what for (`session`, `prompt`, …).
    pending: BTreeMap<String, String>,
    /// Messages (the app's content blocks) waiting for the session, or for
    /// the running turn to end.
    queued: Vec<Vec<Value>>,
    /// Approvals waiting for the user: our request id → (the agent's
    /// request id, its params).
    approvals: BTreeMap<String, (Value, Value)>,
    /// Form elicitations (`ask_question`) waiting for the user: our request
    /// id → (the agent's request id, its params).
    elicitations: BTreeMap<String, (Value, Value)>,
    /// `ask_question` calls held back until `elicitation/create` arrives, so
    /// the transcript shows one `AskUserQuestion` card built from the schema
    /// instead of a raw `ask_question` row.
    deferred_questions: BTreeMap<String, Value>,
    /// Tool calls the user denied, whose results say so.
    denied: Vec<String>,
    /// Tool calls shown this turn: id → whether it has finished.
    tools: BTreeMap<String, bool>,
    /// The message streaming now.
    open: Option<Open>,
    /// Messages streamed so far, for their ids.
    messages: u64,
    /// The `hal` MCP server's name: Antigravity names its tool `mcp_<name>_hal`.
    hal: String,
    /// The thread's rules ask before `hal` commands.
    hal_asks: bool,
    /// The last context-window report.
    usage: Option<agent::ContextUsage>,
}
persist!(Sess {
    offset,
    next_id,
    session,
    resume,
    open_steps,
    config_queue,
    prompting,
    cwd,
    mode,
    model,
    effort,
    current_model,
    pending,
    queued,
    approvals,
    elicitations,
    deferred_questions,
    denied,
    tools,
    open,
    messages,
    hal,
    hal_asks,
    usage
});

impl Sess {
    /// `initialize`, `authenticate`, `session/new` or `session/resume` is
    /// still running or queued.
    fn starting(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p.as_str(), "initialize" | "authenticate" | "session"))
            || !self.open_steps.is_empty()
    }

    /// A `session/set_config_option` is in flight or queued.
    fn configuring(&self) -> bool {
        self.pending.values().any(|p| p == "config") || !self.config_queue.is_empty()
    }

    /// Queue a config option, replacing any older queued value for the same
    /// option while keeping newer options after it.
    fn queue_config(&mut self, option: &str, value: String) {
        self.config_queue.retain(|(existing, _)| existing != option);
        self.config_queue.push((option.to_owned(), value));
    }

    fn servers(&self) -> Vec<String> {
        vec![self.hal.clone()]
    }

    /// The streaming message is complete: its end, and the whole of it.
    fn close(&mut self) -> Vec<Event> {
        let Some(open) = self.open.take() else {
            return Vec::new();
        };
        let block = if open.thinking {
            ContentBlock::Thinking { text: open.text }
        } else {
            ContentBlock::Text { text: open.text }
        };
        vec![
            Event::BlockStop { index: 0 },
            Event::Assistant {
                message_id: open.message_id,
                parent_tool_use_id: None,
                blocks: vec![block],
                cache: None,
            },
        ]
    }

    /// The turn is over, however it ended: what streamed is complete, and
    /// whatever it still asked about is withdrawn.
    fn end_turn(&mut self) -> Vec<Event> {
        self.prompting = false;
        self.tools.clear();
        self.deferred_questions.clear();
        self.denied.clear();
        let mut events = self.close();
        for ours in std::mem::take(&mut self.approvals).into_keys() {
            events.push(Event::PermissionWithdrawn { request_id: ours });
        }
        for ours in std::mem::take(&mut self.elicitations).into_keys() {
            events.push(Event::PermissionWithdrawn { request_id: ours });
        }
        events
    }

    /// Stop: what to do, given where the session is.
    fn stop_plan(&self) -> StopPlan {
        match (&self.session, self.prompting) {
            (Some(_), true) => StopPlan::Cancel,
            // Messages wait for a session still opening or config still
            // applying: the host counts them as a running turn, which only a
            // Result ends.
            (_, false) if !self.queued.is_empty() => StopPlan::DropQueued,
            _ => StopPlan::Nothing,
        }
    }

    /// More of the agent's message or thinking. `prefix` makes its id unique
    /// in the thread (the app's session id: a resumed session counts again).
    fn chunk(&mut self, prefix: &str, thinking: bool, text: String) -> Vec<Event> {
        let delta =
            if thinking { Delta::Thinking(text.clone()) } else { Delta::Text(text.clone()) };
        if let Some(open) = self.open.as_mut().filter(|o| o.thinking == thinking) {
            open.text.push_str(&text);
            return vec![Event::BlockDelta { index: 0, delta }];
        }
        let mut events = self.close();
        self.messages += 1;
        let message_id = format!("{prefix}:{}", self.messages);
        let kind = if thinking { BlockKind::Thinking } else { BlockKind::Text };
        events.extend([
            Event::MessageStart { message_id: message_id.clone() },
            Event::BlockStart { index: 0, kind },
            Event::BlockDelta { index: 0, delta },
        ]);
        self.open = Some(Open { message_id, thinking, text });
        events
    }

    /// A tool call, shown once; its result once it has finished.
    fn tool_call(&mut self, update: &Value) -> Vec<Event> {
        let Some(id) = str_field(update, "toolCallId") else {
            return Vec::new();
        };
        let is_ask = str_field(update, "name").as_deref() == Some("ask_question");
        let deferred = if !self.tools.contains_key(&id)
            && (is_ask || self.deferred_questions.contains_key(&id))
        {
            if !acp::finished(update) {
                self.deferred_questions.entry(id).or_insert_with(|| update.clone());
                return Vec::new();
            }
            // Finished without an `elicitation/create`: fall back to showing it normally.
            self.deferred_questions.remove(&id)
        } else {
            None
        };
        let mut events = self.close();
        if !self.tools.contains_key(&id) {
            let (name, input) = acp::tool(deferred.as_ref().unwrap_or(update), &self.servers());
            events.push(Event::Assistant {
                message_id: id.clone(),
                parent_tool_use_id: None,
                blocks: vec![acp::tool_use(&id, name, input)],
                cache: None,
            });
            self.tools.insert(id.clone(), false);
        }
        if acp::finished(update) && self.tools.get(&id) == Some(&false) {
            self.tools.insert(id.clone(), true);
            let denied = self.denied.contains(&id);
            if let Some(result) = acp::tool_result(update, denied) {
                events.push(Event::ToolResults { parent_tool_use_id: None, results: vec![result] });
            }
        }
        events
    }

    /// Turn an ACP `elicitation/create` request into an `AskUserQuestion` card.
    /// Returns `None` if the request isn't a supported form schema.
    fn elicitation(&mut self, prefix: &str, rpc_id: Value, params: &Value) -> Option<Vec<Event>> {
        let ours = format!("e{}", acp::id_key(&rpc_id));
        let deferred_id =
            str_field(params, "toolCallId").filter(|id| self.deferred_questions.contains_key(id));
        // Reuse the deferred `ask_question` call's id so its completion update
        // attaches cleanly; for any other tool (or no id), mint a session-unique
        // id so resumed sessions or reused RPC ids never collide in `find_tool`.
        let next_msg = self.messages + 1;
        let tool_use_id =
            deferred_id.clone().unwrap_or_else(|| format!("{prefix}:elicit:{next_msg}"));
        let request = acp::elicitation_request(&ours, params, tool_use_id.clone())?;
        if let Some(id) = deferred_id {
            self.deferred_questions.remove(&id);
            self.tools.insert(id, false);
        } else {
            self.messages = next_msg;
        }
        let mut events = self.close();
        events.push(Event::Assistant {
            message_id: tool_use_id.clone(),
            parent_tool_use_id: None,
            blocks: vec![acp::tool_use(
                &tool_use_id,
                request.tool_name.clone(),
                request.input.clone(),
            )],
            cache: None,
        });
        self.elicitations.insert(ours, (rpc_id, params.clone()));
        events.push(Event::PermissionRequest(request));
        Some(events)
    }

    /// The agent's plan, as a to-do list.
    fn plan(&mut self, prefix: &str, update: &Value) -> Vec<Event> {
        let mut events = self.close();
        self.messages += 1;
        let id = format!("{prefix}:plan:{}", self.messages);
        events.push(Event::Assistant {
            message_id: id.clone(),
            parent_tool_use_id: None,
            blocks: vec![acp::tool_use(&id, "TodoWrite".to_owned(), acp::plan(update))],
            cache: None,
        });
        events.push(Event::ToolResults {
            parent_tool_use_id: None,
            results: vec![agent::ToolResult {
                tool_use_id: id,
                content: "Updated the plan.".to_owned(),
                is_error: false,
            }],
        });
        events
    }

    /// Whether to allow a request without asking: in full access, and the
    /// `hal` tool unless the thread's rules ask before it.
    fn allows_by_itself(&self, params: &Value) -> bool {
        let name = params.get("toolCall").and_then(|c| str_field(c, "name")).unwrap_or_default();
        self.mode == Some(PermissionMode::FullAccess)
            || (!self.hal_asks && name.starts_with(&format!("mcp_{}_", self.hal)))
    }
}

/// What Stop does ([`Sess::stop_plan`]).
#[derive(Debug, PartialEq)]
enum StopPlan {
    /// A turn runs: `session/cancel` it.
    Cancel,
    /// No session yet: drop the messages waiting for it, and end the turn.
    DropQueued,
    /// Nothing is running.
    Nothing,
}

/// A turn that can't run: says why, and ends it.
fn failed_turn(command: &str, error: String) -> Vec<Event> {
    vec![
        Event::CommandFailed { command: command.to_owned(), error: error.clone() },
        Event::Result(agent::TurnResult {
            is_error: true,
            subtype: "error".into(),
            result: Some(error),
            ..Default::default()
        }),
    ]
}

/// The end of a turn Stop ended before it started.
fn interrupted() -> Event {
    Event::Result(agent::TurnResult {
        is_error: true,
        subtype: "error_during_execution".into(),
        ..Default::default()
    })
}

/// What Antigravity said went wrong, with what to do about a login.
fn error_text(error: &Value) -> String {
    let message = str_field(error, "message").unwrap_or_else(|| error.to_string());
    if message.contains("Authentication required") { LOG_IN.to_owned() } else { message }
}

#[derive(Default)]
struct Antigravity {
    sessions: BTreeMap<String, Sess>,
    lines: BTreeMap<String, Lines>,
    /// The model probe's output so far, and anything it said that isn't JSON.
    probe: Option<(Lines, Vec<String>)>,
    /// The models the probe found, for which effort levels each takes.
    models: Vec<agent::Model>,
    /// The user's subscription tier ("Google AI Pro"), from the probe.
    tier: Option<String>,
    /// The usage-allowance check running now: its output reader and buffered text.
    quota_proc: Option<(Output, String)>,
    /// The last usage allowance report read, and when (Unix seconds).
    quota: Option<(quota::Quota, u64)>,
    /// Why the last usage-allowance check failed.
    quota_error: Option<String>,
    /// The Settings view that last triggered an automatic usage check.
    settings_view: Option<u64>,
    /// The user turned Antigravity on (in Settings).
    enabled: bool,
    status: Status,
    /// Whether `agy` is installed, once a probe or `provider.detect` found out.
    installed: Option<bool>,
    enable_after_detect: bool,
    /// Why turning Antigravity off was refused (it's the last provider on).
    refused: Option<String>,
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[antigravity] events for {session}: {err}"));
    }
}

/// `agy acp`, with the thread's environment.
fn command(env: &BTreeMap<String, String>) -> Vec<String> {
    let mut cmd = vec!["/usr/bin/env".to_owned()];
    cmd.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    cmd.extend(["agy".to_owned(), "acp".to_owned()]);
    cmd
}

fn utility_text(output: &str) -> Option<String> {
    output.lines().rev().filter_map(Value::parse).find(|v| v.get("response").is_some()).and_then(
        |v| {
            if v.get("status").and_then(Value::as_str) == Some("SUCCESS") {
                v.get("response")?.as_str().map(str::to_owned)
            } else {
                None
            }
        },
    )
}

impl Antigravity {
    fn save(&self) {
        session::save(SESSIONS, &self.sessions);
    }

    fn write(id: &str, message: &Value) -> Result<(), String> {
        process::write(id, &format!("{message}\n"))
    }

    /// Send a request, remembering what it's for.
    fn request(
        &mut self,
        id: &str,
        purpose: &str,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        let n = {
            let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
            sess.next_id += 1;
            sess.next_id
        };
        Self::write(id, &acp::request(n, method, params))?;
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.pending.insert(n.to_string(), purpose.to_owned());
        }
        Ok(())
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        if config.fork_session {
            return Err("Antigravity can't fork a conversation: start a new thread instead.".into());
        }
        Spawn::new(command(&config.env)).cwd(&config.cwd).start(id)?;
        self.lines.remove(id);
        self.sessions.insert(
            id.to_owned(),
            Sess {
                cwd: config.cwd.clone(),
                mode: Some(config.permission_mode),
                model: config.model.clone().filter(|m| m != "default"),
                effort: config.effort.clone(),
                resume: config.resume.clone(),
                hal: config.hal.mcp.name.clone(),
                hal_asks: config.hal.rules.asks_before_hal(),
                ..Sess::default()
            },
        );
        if let Err(err) = self.open(id, config) {
            // Half started: nothing would ever answer it.
            self.stop(id);
            return Err(err);
        }
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    /// Log in and open (or pick up) the session in a process just started.
    /// `agy acp` handles each JSON-RPC request in its own goroutine, so we wait
    /// for each startup step before sending the next.
    fn open(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        let mut params = BTreeMap::from([
            ("cwd".to_owned(), string(&config.cwd)),
            ("mcpServers".to_owned(), Value::Array(vec![acp::mcp_server(&config.hal.mcp)])),
        ]);
        let method = match &config.resume {
            Some(session) => {
                params.insert("sessionId".into(), string(session));
                "session/resume"
            }
            None => {
                if let Some(prompt) = &config.append_system_prompt {
                    let append = object([("append", string(prompt))]);
                    let meta = object([("antigravity", object([("systemPrompt", append)]))]);
                    params.insert("_meta".into(), meta);
                }
                "session/new"
            }
        };
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.open_steps = vec![
                RpcStep {
                    purpose: "authenticate".into(),
                    method: "authenticate".into(),
                    params: acp::authenticate(),
                },
                RpcStep {
                    purpose: "session".into(),
                    method: method.into(),
                    params: Value::Object(params),
                },
            ];
        }
        self.request(id, "initialize", "initialize", acp::initialize())
    }

    /// Send the next queued startup step (`authenticate`, then `session/new` or
    /// `session/resume`). If writing fails, fail any queued turn and end the
    /// process so the thread doesn't hang.
    fn advance_open(&mut self, id: &str) -> Vec<Event> {
        let step = self.sessions.get_mut(id).and_then(|s| {
            if s.open_steps.is_empty() { None } else { Some(s.open_steps.remove(0)) }
        });
        let Some(step) = step else {
            return Vec::new();
        };
        if let Err(error) = self.request(id, &step.purpose, &step.method, step.params) {
            let mut queued = false;
            if let Some(sess) = self.sessions.get_mut(id) {
                sess.open_steps.clear();
                sess.resume = None;
                queued = !std::mem::take(&mut sess.queued).is_empty();
            }
            process::kill(id);
            return if queued {
                failed_turn("start", error)
            } else {
                vec![Event::CommandFailed { command: "start".into(), error }]
            };
        }
        Vec::new()
    }

    /// Set one of the session's options (`model`, `thought_level`, `mode`).
    fn set_option(&mut self, id: &str, option: &str, value: &str) -> Result<(), String> {
        let session = self
            .sessions
            .get(id)
            .and_then(|s| s.session.clone())
            .ok_or("Antigravity has no session yet.")?;
        self.request(
            id,
            "config",
            "session/set_config_option",
            acp::set_option(&session, option, value),
        )
    }

    /// Whether the session's model takes `effort` (unknown models: try it).
    fn takes_effort(&self, sess: &Sess, effort: &str) -> bool {
        let model = sess.model.as_ref().or(sess.current_model.as_ref());
        match model.and_then(|m| self.models.iter().find(|x| &x.value == m)) {
            Some(model) => model.effort_levels.iter().any(|e| e == effort),
            None => true,
        }
    }

    /// Queue the thread's model, thinking level and mode, and start sending
    /// them one by one. `model` goes first (picking one resets `thought_level`),
    /// and `mode` finishes before the next `session/prompt` starts.
    fn apply_settings(&mut self, id: &str, model: bool, effort: bool, mode: bool) -> Vec<Event> {
        let Some(sess) = self.sessions.get(id).cloned() else {
            return Vec::new();
        };
        let mut options = Vec::new();
        if model && let Some(model) = &sess.model {
            options.push(("model", model.clone()));
        }
        if effort
            && let Some(effort) = &sess.effort
            && self.takes_effort(&sess, effort)
        {
            options.push(("thought_level", effort.clone()));
        }
        if mode && let Some(mode) = sess.mode {
            options.push(("mode", acp::mode_id(mode).to_owned()));
        }
        if let Some(sess) = self.sessions.get_mut(id) {
            for (option, value) in options {
                sess.queue_config(option, value);
            }
        }
        self.pump_config(id)
    }

    /// Send the next queued config option, if none is already in flight.
    /// `agy acp` handles requests concurrently, so serializing them ensures
    /// `mode` and `thought_level` take effect before `session/prompt` runs.
    fn pump_config(&mut self, id: &str) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let next = match self.sessions.get_mut(id) {
                Some(sess)
                    if sess.session.is_some()
                        && !sess.pending.values().any(|p| p == "config")
                        && !sess.config_queue.is_empty() =>
                {
                    Some(sess.config_queue.remove(0))
                }
                _ => None,
            };
            let Some((option, value)) = next else {
                break;
            };
            match self.set_option(id, &option, &value) {
                Ok(()) => break,
                Err(error) => {
                    events.push(Event::CommandFailed { command: "set_config".into(), error });
                }
            }
        }
        events
    }

    /// Start a turn with these messages (the app's content blocks each).
    fn prompt(&mut self, id: &str, messages: &[Vec<Value>]) -> Result<Vec<Event>, String> {
        let session = self
            .sessions
            .get(id)
            .and_then(|s| s.session.clone())
            .ok_or("Antigravity has no session yet.")?;
        let blocks: Vec<Value> = messages.iter().flat_map(|m| acp::prompt(m)).collect();
        let echo: Vec<String> = messages.iter().map(|m| acp::text_of(m)).collect();
        let params = object([("sessionId", string(&session)), ("prompt", Value::Array(blocks))]);
        self.request(id, "prompt", "session/prompt", params)?;
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.prompting = true;
        }
        // The agent has read them now: they join the transcript here.
        Ok(vec![Event::UserEcho { text: echo.join("\n") }])
    }

    /// Start a turn, or wait for the session, pending config, or running turn.
    fn send(&mut self, id: &str, content: Vec<Value>) -> Result<Vec<Event>, String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        if sess.session.is_none() {
            if !sess.starting() {
                // The host counts the thread as running once a send is
                // accepted: only a Result ends that.
                let error = "Antigravity has no session to run this in: opening it failed.";
                return Ok(failed_turn("send", error.to_owned()));
            }
            sess.queued.push(content);
            return Ok(Vec::new());
        }
        if sess.prompting || sess.configuring() {
            sess.queued.push(content);
            return Ok(Vec::new());
        }
        self.prompt(id, &[content])
    }

    /// Everything that waited, as the next turn.
    fn flush(&mut self, id: &str) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        if sess.session.is_none() || sess.prompting || sess.configuring() || sess.queued.is_empty()
        {
            return Vec::new();
        }
        let messages = std::mem::take(&mut sess.queued);
        self.prompt(id, &messages).unwrap_or_else(|err| failed_turn("send", err))
    }

    fn command(&mut self, id: &str, command: Command) -> Result<Vec<Event>, String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let mut events = Vec::new();
        match command {
            Command::Send { content } => return self.send(id, content),
            Command::Interrupt => match sess.stop_plan() {
                StopPlan::Cancel => {
                    let session = sess.session.clone().unwrap_or_default();
                    let params = object([("sessionId", string(&session))]);
                    Self::write(id, &acp::notification("session/cancel", params))?;
                    // The agent needs the requests it's waiting on answered.
                    for (ours, (theirs, _)) in std::mem::take(&mut sess.approvals) {
                        Self::write(id, &acp::response(theirs, acp::permission_answer(None)))?;
                        events.push(Event::PermissionWithdrawn { request_id: ours });
                    }
                    for (ours, (theirs, _)) in std::mem::take(&mut sess.elicitations) {
                        Self::write(id, &acp::response(theirs, acp::elicitation_cancel()))?;
                        events.push(Event::PermissionWithdrawn { request_id: ours });
                    }
                }
                StopPlan::DropQueued => {
                    sess.queued.clear();
                    events.push(interrupted());
                }
                StopPlan::Nothing => {}
            },
            Command::SetModel { model } => {
                sess.model = Some(model).filter(|m| m != "default");
                if sess.session.is_some() && sess.model.is_some() {
                    events.extend(self.apply_settings(id, true, true, false));
                }
            }
            Command::SetEffort { effort } => {
                sess.effort = effort;
                if sess.session.is_some() {
                    events.extend(self.apply_settings(id, false, true, false));
                }
            }
            Command::SetMode { mode } => {
                sess.mode = Some(mode);
                if sess.session.is_some() {
                    events.extend(self.apply_settings(id, false, false, true));
                }
            }
            Command::ContextUsage => {
                // Known once a request has been made.
                events.extend(sess.usage.clone().map(Event::ContextUsage));
            }
            Command::StopTask { .. } => {
                return Err("Antigravity doesn't run background tasks.".into());
            }
            Command::Allow { request, input, remember } => {
                if let Some((theirs, params)) = sess.elicitations.remove(&request.request_id) {
                    let reply = acp::elicitation_answer(&params, input.as_ref())
                        .unwrap_or_else(acp::elicitation_decline);
                    Self::write(id, &acp::response(theirs, reply))?;
                } else {
                    let (theirs, params) = sess
                        .approvals
                        .remove(&request.request_id)
                        .ok_or("That request has been answered.")?;
                    let always = request.suggestions.first().and_then(Value::as_str);
                    // Never "always" unless asked: with no one-time option, the
                    // answer is cancelled.
                    let option = match always {
                        Some(always) if remember => Some(always.to_owned()),
                        _ => acp::option_of(&params, &["allow_once"]),
                    };
                    Self::write(
                        id,
                        &acp::response(theirs, acp::permission_answer(option.as_deref())),
                    )?;
                }
            }
            Command::Deny { request } => {
                if let Some((theirs, _)) = sess.elicitations.remove(&request.request_id) {
                    Self::write(id, &acp::response(theirs, acp::elicitation_decline()))?;
                } else {
                    let (theirs, params) = sess
                        .approvals
                        .remove(&request.request_id)
                        .ok_or("That request has been answered.")?;
                    if let Some(tool) = request.tool_use_id {
                        sess.denied.push(tool);
                    }
                    let option = acp::option_of(&params, &["reject_once", "reject_always"]);
                    Self::write(
                        id,
                        &acp::response(theirs, acp::permission_answer(option.as_deref())),
                    )?;
                }
            }
        }
        self.save();
        Ok(events)
    }

    fn stop(&mut self, id: &str) {
        process::kill(id);
        if !process::is_running(id) {
            process::forget(id);
        }
        self.sessions.remove(id);
        self.lines.remove(id);
        self.save();
    }

    fn read(&mut self, id: &str) {
        let Some(sess) = self.sessions.get(id) else {
            return;
        };
        let offset = sess.offset;
        let lines =
            self.lines.entry(id.to_owned()).or_insert_with(|| Lines::from_offset(id, offset));
        let read = lines.read();
        let start = lines.start();
        let mut events = Vec::new();
        for line in read.iter().filter(|l| !l.trim().is_empty()) {
            match Value::parse(line) {
                Some(message) => events.extend(self.message(id, &message)),
                // stderr shares the pipe.
                None => events.push(Event::Stderr { line: line.clone() }),
            }
        }
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.offset = start;
        }
        emit(id, &events);
        self.save();
    }

    /// One message from the agent: a response, a request or a notification.
    fn message(&mut self, id: &str, message: &Value) -> Vec<Event> {
        let rpc_id = message.get("id");
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (rpc_id, method) {
            (Some(rpc_id), None) => self.response(id, rpc_id, message),
            (Some(rpc_id), Some(method)) => self.agent_request(id, rpc_id.clone(), method, &params),
            (None, Some("session/update")) => self.update(id, &params),
            _ => Vec::new(),
        }
    }

    fn response(&mut self, id: &str, rpc_id: &Value, message: &Value) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let Some(purpose) = sess.pending.remove(&acp::id_key(rpc_id)) else {
            return Vec::new();
        };
        let result = message.get("result").cloned().unwrap_or(Value::Null);
        if let Some(error) = message.get("error") {
            let error = error_text(error);
            return match purpose.as_str() {
                // Nothing will run what waits for the session: end the turn
                // the thread is waiting on, if it is.
                // The process can't do anything without one: end it, so the
                // thread sees it exit and starts afresh next time.
                "session" => {
                    sess.resume = None;
                    let events = if std::mem::take(&mut sess.queued).is_empty() {
                        vec![Event::CommandFailed { command: "start".into(), error }]
                    } else {
                        failed_turn("start", error)
                    };
                    process::kill(id);
                    events
                }
                "prompt" => {
                    let mut events = sess.end_turn();
                    events.extend(failed_turn("send", error));
                    events.extend(self.flush(id));
                    events
                }
                // A login that failed shows when the session is refused.
                "initialize" | "authenticate" => {
                    host::log(&format!("[antigravity] {purpose}: {error}"));
                    self.advance_open(id)
                }
                "config" => {
                    let mut events = vec![Event::CommandFailed { command: purpose, error }];
                    events.extend(self.pump_config(id));
                    events.extend(self.flush(id));
                    events
                }
                _ => vec![Event::CommandFailed { command: purpose, error }],
            };
        }
        match purpose.as_str() {
            "initialize" | "authenticate" => self.advance_open(id),
            "session" => {
                let session = str_field(&result, "sessionId").or_else(|| sess.resume.take());
                sess.session = session.clone();
                sess.current_model = acp::option_value(&result, "model");
                let need_model = sess
                    .model
                    .as_deref()
                    .is_some_and(|m| acp::option_value(&result, "model").as_deref() != Some(m));
                let need_effort = sess.effort.as_deref().is_some_and(|e| {
                    need_model || acp::option_value(&result, "thought_level").as_deref() != Some(e)
                });
                let need_mode = sess.mode.is_some_and(|m| {
                    acp::option_value(&result, "mode").as_deref() != Some(acp::mode_id(m))
                });
                let mut events: Vec<Event> = session
                    .map(|session_id| Event::SessionInfo {
                        session_id,
                        cwd: Some(sess.cwd.clone()),
                        model: sess.model.clone(),
                        permission_mode: sess.mode,
                        skills: Vec::new(),
                    })
                    .into_iter()
                    .collect();
                events.extend(self.apply_settings(id, need_model, need_effort, need_mode));
                events.extend(self.flush(id));
                events
            }
            "config" => {
                if let Some(model) = acp::option_value(&result, "model") {
                    sess.current_model = Some(model);
                }
                let mut events = self.pump_config(id);
                events.extend(self.flush(id));
                events
            }
            "prompt" => {
                let mut events = sess.end_turn();
                let model = sess.current_model.clone().unwrap_or_else(|| NAME.to_owned());
                if let Some(usage) = acp::turn_usage(&result, &model) {
                    events.push(Event::TurnUsage { models: vec![usage] });
                }
                events.push(Event::Result(acp::turn_result(&result)));
                // Messages that waited for the turn to end start the next.
                events.extend(self.flush(id));
                events
            }
            _ => Vec::new(),
        }
    }

    fn agent_request(
        &mut self,
        id: &str,
        rpc_id: Value,
        method: &str,
        params: &Value,
    ) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let reply = |message: &Value| {
            if let Err(err) = Self::write(id, message) {
                host::log(&format!("[antigravity] {err}"));
            }
        };
        if method == "elicitation/create" {
            // Questions always go to the user, even in Full Access mode.
            return match sess.elicitation(id, rpc_id.clone(), params) {
                Some(events) => events,
                None => {
                    host::log("[antigravity] declined unsupported elicitation/create");
                    reply(&acp::response(rpc_id, acp::elicitation_decline()));
                    Vec::new()
                }
            };
        }
        if method != "session/request_permission" {
            // We offered no file system or terminal: nothing else should come.
            host::log(&format!("[antigravity] declined {method}"));
            reply(&acp::error_response(
                rpc_id,
                &format!("Halicarnassus doesn't support {method}."),
            ));
            return Vec::new();
        }
        if sess.allows_by_itself(params) {
            let option = acp::option_of(params, &["allow_once", "allow_always"]);
            reply(&acp::response(rpc_id, acp::permission_answer(option.as_deref())));
            return Vec::new();
        }
        let ours = format!("a{}", acp::id_key(&rpc_id));
        // The tool call it's about, shown first if it hasn't been.
        let mut events = params.get("toolCall").map(|c| sess.tool_call(c)).unwrap_or_default();
        match acp::permission_request(&ours, params, &sess.servers()) {
            Some(request) => {
                sess.approvals.insert(ours, (rpc_id, params.clone()));
                events.push(Event::PermissionRequest(request));
            }
            None => reply(&acp::response(rpc_id, acp::permission_answer(None))),
        }
        events
    }

    /// A `session/update`: the turn streaming.
    fn update(&mut self, id: &str, params: &Value) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let Some(update) = params.get("update") else {
            return Vec::new();
        };
        let text = || update.get("content").and_then(|c| str_field(c, "text"));
        match str_field(update, "sessionUpdate").as_deref() {
            Some("agent_message_chunk") => {
                text().map(|t| sess.chunk(id, false, t)).unwrap_or_default()
            }
            Some("agent_thought_chunk") => {
                text().map(|t| sess.chunk(id, true, t)).unwrap_or_default()
            }
            Some("tool_call" | "tool_call_update") => sess.tool_call(update),
            Some("plan") => sess.plan(id, update),
            Some("usage_update") => {
                sess.usage = acp::context_usage(update);
                sess.usage.clone().map(Event::ContextUsage).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    // ---- On or off -----------------------------------------------------------------

    /// Tell the host what we offer now, and remember it for Settings.
    fn report(&mut self, status: Status, models: Vec<agent::Model>) {
        let note = match &status {
            Status::Off => format!("Off: turn it on in Settings › Providers › {NAME}."),
            Status::Looking => format!("Looking for {NAME}…"),
            Status::Ready(_) => String::new(),
            Status::Unavailable(why) => why.clone(),
        };
        if matches!(status, Status::Ready(_)) {
            self.installed = Some(true);
        }
        let info = ProviderInfo {
            utility: Some(agent::Utility::Standalone),
            fast_model: models
                .iter()
                .find(|m| m.value.contains("hydrogen"))
                .map(|m| m.value.clone()),
            name: NAME.into(),
            available: matches!(status, Status::Ready(_)),
            note,
            models: models.clone(),
            echoes: true,
            off: !self.enabled,
            installed: self.installed,
        };
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[antigravity] {err}"));
        }
        if !models.is_empty() {
            self.models = models;
        }
        self.status = status;
    }

    /// Turn Antigravity on or off. Off is refused while no other provider is on.
    fn set_enabled(&mut self, on: bool) -> Result<(), String> {
        self.refused = None;
        self.enable_after_detect = false;
        if on == self.enabled {
            return Ok(());
        }
        if !on && !agent::others_on(ID) {
            self.refused = Some(agent::LAST_ONE.to_owned());
            return Err(agent::LAST_ONE.to_owned());
        }
        if on {
            self.enable_after_detect = true;
            self.detect();
        } else {
            self.enabled = false;
            host::kv_set(ENABLED_KEY, None);
            self.stop_probe();
            self.stop_quota();
            self.tier = None;
            self.quota = None;
            self.quota_error = None;
            self.report(Status::Off, Vec::new());
        }
        Ok(())
    }

    /// `provider.detect`: on, look for Antigravity and its models again; off,
    /// run only `agy --version`, to say whether it's installed.
    fn detect(&mut self) {
        if self.enabled {
            return self.look();
        }
        process::kill(DETECT);
        process::forget(DETECT);
        if let Err(err) = Spawn::new(["/usr/bin/env", "agy", "--version"]).start(DETECT) {
            host::log(&format!("[antigravity] detect: {err}"));
            self.detected(None);
        }
    }

    fn detected(&mut self, code: Option<i32>) {
        process::forget(DETECT);
        self.installed = Some(code == Some(0));
        if std::mem::take(&mut self.enable_after_detect) {
            if code == Some(0) {
                self.enabled = true;
                host::kv_set(ENABLED_KEY, Some("on"));
                return self.look();
            }
            self.refused =
                Some(format!("Install agy from {INSTALL_URL}, then turn the provider on again."));
        }
        if !self.enabled {
            self.report(Status::Off, Vec::new());
        }
    }

    // ---- The model probe ----------------------------------------------------------

    /// Look for Antigravity and its models (again).
    fn look(&mut self) {
        self.stop_probe();
        self.report(Status::Looking, Vec::new());
        self.probe();
    }

    fn stop_probe(&mut self) {
        self.probe = None;
        process::kill(PROBE);
        process::forget(PROBE);
    }

    /// Open a session in a short-lived `agy acp`: its answer lists the models.
    /// Steps are serialized because `agy acp` handles requests concurrently.
    fn probe(&mut self) {
        let start = Spawn::new(["/usr/bin/env", "agy", "acp"]).cwd("/tmp").start(PROBE);
        if let Err(err) = start {
            self.report(
                Status::Unavailable(format!("Couldn't run Antigravity: {err}")),
                Vec::new(),
            );
            return;
        }
        self.probe = Some((Lines::from_offset(PROBE, 0), Vec::new()));
        if let Err(err) = Self::write(PROBE, &acp::request(1, "initialize", acp::initialize())) {
            host::log(&format!("[antigravity] probe: {err}"));
        }
    }

    fn probe_output(&mut self) {
        let Some((lines, said)) = &mut self.probe else {
            return;
        };
        let mut next_writes = Vec::new();
        let mut done = None;
        for line in lines.read() {
            let Some(message) = Value::parse(&line) else {
                said.push(line);
                continue;
            };
            if message.get("method").is_some() {
                continue;
            }
            match message.get("id").and_then(Value::as_f64) {
                Some(1.) => {
                    next_writes.push(acp::request(2, "authenticate", acp::authenticate()));
                }
                Some(2.) => {
                    let session =
                        object([("cwd", string("/tmp")), ("mcpServers", Value::Array(Vec::new()))]);
                    next_writes.push(acp::request(PROBE_SESSION, "session/new", session));
                }
                Some(id) if id == PROBE_SESSION as f64 => {
                    done = Some(message);
                    break;
                }
                _ => {}
            }
        }
        for message in next_writes {
            if let Err(err) = Self::write(PROBE, &message) {
                host::log(&format!("[antigravity] probe: {err}"));
            }
        }
        let Some(message) = done else {
            return;
        };
        match (message.get("result"), message.get("error")) {
            (Some(result), _) => {
                let models = acp::models(result);
                self.tier = acp::tier(result);
                self.report(Status::Ready(models.len()), models);
                let settings_open =
                    self.settings_view.is_some_and(|id| host::views().iter().any(|v| v.id == id));
                if settings_open && self.quota_stale() {
                    self.fetch_quota();
                }
            }
            (None, error) => {
                let why = match error.map(error_text) {
                    Some(e) if e == LOG_IN => e,
                    e => format!("{NAME} couldn't list its models: {}", e.unwrap_or_default()),
                };
                self.report(Status::Unavailable(why), Vec::new());
            }
        }
        self.probe = None;
        process::kill(PROBE);
    }

    fn probe_exited(&mut self) {
        if let Some((_, said)) = self.probe.take() {
            let said = said.last().cloned().unwrap_or_default();
            let why = if said.contains("No such file") {
                self.installed = Some(false);
                format!("{NAME} isn't installed: get it from {INSTALL_URL}")
            } else {
                format!("{NAME} didn't start: {said}")
            };
            self.report(Status::Unavailable(why), Vec::new());
        }
        process::forget(PROBE);
    }

    // ---- Usage allowance ----------------------------------------------------------

    /// Whether the cached usage allowance is missing or old enough to re-check.
    fn quota_stale(&self) -> bool {
        self.quota_proc.is_none()
            && self
                .quota
                .as_ref()
                .is_none_or(|(_, at)| host::now().saturating_sub(*at) >= QUOTA_STALE_SECS)
    }

    fn stop_quota(&mut self) {
        self.quota_proc = None;
        process::kill(QUOTA);
        process::forget(QUOTA);
    }

    /// Run `agy --output-format json -p /usage` to read each model group's
    /// remaining allowance.
    fn fetch_quota(&mut self) {
        self.stop_quota();
        self.quota_error = None;
        let start = Spawn::new(["/usr/bin/env", "agy", "--output-format", "json", "-p", "/usage"])
            .cwd("/tmp")
            .start(QUOTA);
        if let Err(err) = start {
            self.quota_error = Some(format!("Couldn't run Antigravity: {err}"));
            return;
        }
        process::close_stdin(QUOTA);
        self.quota_proc = Some((Output::new(QUOTA), String::new()));
    }

    fn quota_output(&mut self) {
        let Some((out, buf)) = &mut self.quota_proc else {
            return;
        };
        buf.push_str(&out.read_string());
    }

    fn quota_exited(&mut self, code: Option<i32>) {
        if let Some((mut out, mut buf)) = self.quota_proc.take() {
            buf.push_str(&out.read_string());
            match quota::parse(&buf) {
                Some(report) => {
                    self.quota = Some((report, host::now()));
                    self.quota_error = None;
                }
                None => self.quota_error = Some(quota::failure(&buf, code)),
            }
        }
        process::forget(QUOTA);
    }
}

impl Plugin for Antigravity {
    fn manifest(&self) -> Manifest {
        manifest(ID, NAME)
            .description("Runs threads on Google's Antigravity")
            .capability("agent-provider")
            .capability("process")
            // Its section is a tab in Settings › Providers (see `init`).
            .settings(SETTINGS, NAME, models::provider_icon(ID))
            .setting(
                "enabled",
                "Use Antigravity",
                "antigravity agy google gemini provider enable disable turn on off models",
            )
            .setting(
                "usage",
                "Usage allowance",
                "antigravity quota limit allowance remaining weekly 5-hour refill reset",
            )
            .setting(
                "models",
                "Models in the picker",
                "antigravity gemini hide show model list picker",
            )
            .command(TOGGLE, "Antigravity: Turn on or off", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Nothing of the app's: its settings draw only what it knows, and it
        // hears about its own processes whatever it lists.
        interests::subscribe(&[]);
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        host::extend(&[settings_subsection(
            SETTINGS_PROVIDERS,
            SETTINGS,
            NAME,
            models::provider_icon(ID),
            3,
        )]);
        self.stop_quota();
        self.enabled = host::kv_get(ENABLED_KEY).is_some_and(|v| v == "on");
        if self.enabled {
            self.look();
        } else {
            self.stop_probe();
            self.report(Status::Off, Vec::new());
        }
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
            if info.id == PROBE || info.id == DETECT || info.id == QUOTA {
                continue;
            }
            if !self.sessions.contains_key(&info.id) {
                if !info.running {
                    process::forget(&info.id);
                }
                continue;
            }
            self.read(&info.id);
            if !info.running {
                emit(&info.id, &[Event::Exited { code: info.exit_code }]);
            }
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => {
                if self.settings_view != Some(view.id) {
                    self.settings_view = Some(view.id);
                    if self.enabled && matches!(self.status, Status::Ready(_)) && self.quota_stale()
                    {
                        self.fetch_quota();
                    }
                }
                self.settings(highlighted_setting(view).as_deref())
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            // A refusal (the last provider on) shows in Settings.
            UiEvent::Command(c) if c == TOGGLE => drop(self.set_enabled(!self.enabled)),
            UiEvent::Action(a) => match a.as_str() {
                "enabled:on" => drop(self.set_enabled(true)),
                "enabled:off" => drop(self.set_enabled(false)),
                "look-again" => self.look(),
                "refresh-quota" if self.enabled => self.fetch_quota(),
                _ => {}
            },
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, code)) if id.starts_with("utility-") => {
                hal_sdk::utility::exited(&id, code, utility_text);
            }
            HostEvent::ProcessOutput((id, _)) if id == PROBE => self.probe_output(),
            HostEvent::ProcessExited((id, _)) if id == PROBE => self.probe_exited(),
            HostEvent::ProcessOutput((id, _)) if id == QUOTA => self.quota_output(),
            HostEvent::ProcessExited((id, code)) if id == QUOTA => self.quota_exited(code),
            HostEvent::ProcessExited((id, code)) if id == DETECT => self.detected(code),
            HostEvent::ProcessOutput((id, _)) if self.sessions.contains_key(&id) => self.read(&id),
            HostEvent::ProcessExited((id, code)) if self.sessions.contains_key(&id) => {
                self.read(&id);
                emit(&id, &[Event::Exited { code }]);
            }
            // A session we stopped: let its output go.
            HostEvent::ProcessExited((id, _)) => process::forget(&id),
            _ => {}
        }
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        if method == "agent.utility" {
            let request = hal_sdk::utility::Request::parse(&args)?;
            if !self.enabled {
                return Err("Antigravity is off.".into());
            }
            let prompt =
                format!("{}\n\n<message>\n{}\n</message>", request.instructions, request.input);
            let cmd = [
                "agy",
                "--mode",
                "plan",
                "--sandbox",
                "--disable-slash-commands",
                "--settings",
                r#"{"permissions":{"deny":["command(*)","unsandboxed(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#,
                "--print-timeout",
                "60s",
                "--output-format",
                "json",
                "--model",
                request.model,
                "--print",
                &prompt,
            ];
            request.spawn(cmd.into_iter().map(str::to_owned).collect(), &_caller.cwd, "")?;
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => {
                let events = self.command(&session, command)?;
                emit(&session, &events);
            }
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            None if method == agent::DETECT => self.detect(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Say `on` or `off`.".into()),
            },
            // `hal call antigravity refresh`: look for it and its models again.
            None if method == "refresh" => {
                if !self.enabled {
                    return Err(format!(
                        "{NAME} is off: turn it on in Settings › Providers › {NAME}."
                    ));
                }
                self.look();
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

// ---- Settings › Providers › Antigravity ---------------------------------------------

impl Antigravity {
    fn settings(&self, hl: Option<&str>) -> El {
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use Antigravity", hl == Some("enabled")))
            .child(note(
                "Run threads on Google's Antigravity CLI (`agy`): its models join the model \
                 picker, and a new thread runs on Antigravity when you pick one. While it's \
                 off, the app doesn't run Antigravity at all. Threads already on it keep \
                 working either way.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(!self.enabled, action("enabled", "off"))
                            .flex_1()
                            .child(text("Off").text_sm()),
                    )
                    .child(
                        choice(self.enabled, action("enabled", "on"))
                            .flex_1()
                            .child(text("On").text_sm()),
                    ),
            )
            .when_some(self.refused.clone(), |d, why| {
                d.child(text(why).text_xs().text_color("warning"))
            })
            .when(self.enabled, |d| d.child(div().h(6.)).child(self.status_row()))
            .when(self.enabled && matches!(self.status, Status::Ready(_)), |d| {
                d.child(div().h(6.)).child(self.quota_section(hl == Some("usage")))
            })
            // Which models the picker lists: the composer's panel, which
            // keeps that choice for every provider.
            .when(matches!(self.status, Status::Ready(n) if n > 0), |d| {
                let props = props(&[("provider", ID), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{COMPOSER}/models")).as_string();
                d.child(div().h(6.)).child(mount(panel, "models", props).h_auto().flex_none())
            })
    }

    /// What the probe found, with a button to look again.
    fn status_row(&self) -> El {
        let ready = |n: usize| {
            let models = if n == 1 { "1 model".to_owned() } else { format!("{n} models") };
            match &self.tier {
                Some(tier) => format!("Ready: {models} · {tier}"),
                None => format!("Ready: {models}"),
            }
        };
        let (glyph, color, said) = match &self.status {
            Status::Off => return div(),
            Status::Looking => ("refresh", "text-muted", format!("Looking for {NAME}…")),
            Status::Ready(n) => ("check", "success", ready(*n)),
            Status::Unavailable(why) => ("alert", "danger", why.clone()),
        };
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(glyph).size(14.).text_color(color))
            .child(text(said).flex_1().min_w_0().text_sm())
            .when(self.status != Status::Looking, |d| {
                d.child(button("Look again").on_click("look-again"))
            })
    }

    /// Each model group's weekly and 5-hour allowance, with a Refresh button.
    fn quota_section(&self, highlighted: bool) -> El {
        let checking = self.quota_proc.is_some();
        let now = host::now();
        let updated = self.quota.as_ref().map(|(_, at)| util::ago(*at, now));
        let header = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(settings_heading("Usage allowance", highlighted))
            .child(div().flex_1())
            .when_some(updated, |d, ago| {
                d.child(text(format!("Updated {ago}")).text_xs().text_color("text-faint"))
            })
            .child(if checking {
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(spinner())
                    .child(text("Checking…").text_xs().text_color("text-muted"))
            } else {
                button("Refresh").on_click("refresh-quota")
            });
        let mut col = div().flex_col().gap(8.).child(header);
        if let Some(err) = &self.quota_error {
            col = col.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(icon("alert").size(14.).text_color("danger"))
                    .child(text(err.clone()).flex_1().min_w_0().text_xs().text_color("danger")),
            );
        }
        if let Some((report, _)) = &self.quota {
            if report.groups.is_empty() {
                col = col.child(note("Antigravity didn't report any quota groups."));
            } else {
                col = col.children(report.groups.iter().map(|g| quota_group(g, now)));
                if !report.about.is_empty() {
                    col = col.child(note(&report.about));
                }
            }
        } else if !checking && self.quota_error.is_none() {
            col = col.child(note("Click Refresh to check your remaining allowance."));
        }
        col
    }
}

/// One model group's card: its models and each limit bucket's remaining bar.
fn quota_group(group: &quota::Group, now: u64) -> El {
    div()
        .p(12.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_col()
        .gap(10.)
        .child(
            div()
                .flex_col()
                .gap(2.)
                .child(text(group.name.clone()).text_sm().semibold().text_color("text"))
                .when(!group.models.is_empty(), |d| {
                    d.child(text(group.models.clone()).text_xs().text_color("text-faint"))
                }),
        )
        .children(group.buckets.iter().map(|b| quota_bucket(b, now)))
}

fn quota_bucket(bucket: &quota::Bucket, now: u64) -> El {
    let color = quota::level_color(bucket.remaining);
    let pct_color = if bucket.remaining < 0.25 { color } else { "text" };
    let refill = bucket.reset.map(|r| quota::refills(r, now));
    div()
        .flex_col()
        .gap(5.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(bucket.label()).text_xs().medium().text_color("text-muted"))
                .child(div().flex_1())
                .when_some(refill, |d, r| d.child(text(r).text_xs().text_color("text-faint")))
                .child(
                    text(quota::left(bucket.remaining)).text_xs().medium().text_color(pct_color),
                ),
        )
        .child(
            div()
                .w_full()
                .h(6.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .child(div().h_full().w_frac(bucket.remaining as f32).rounded_full().bg(color)),
        )
}

/// One of a row of options, ticked when `on` (as Settings draws its own).
fn choice(on: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .when(on, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
}

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
}

export_plugin!(Antigravity);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utility_completion_reads_only_successful_cli_results() {
        assert_eq!(
            utility_text(
                r#"diagnostic
{"status":"SUCCESS","response":"Sidebar layout"}"#
            )
            .as_deref(),
            Some("Sidebar layout")
        );
        assert_eq!(utility_text(r#"{"status":"ERROR","response":"Login failed"}"#), None);
    }

    fn sess() -> Sess {
        Sess { hal: "hal".into(), ..Sess::default() }
    }

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn chunks_stream_as_messages() {
        let mut s = sess();
        let first = s.chunk("p", true, "hm".into());
        assert_eq!(
            first,
            [
                Event::MessageStart { message_id: "p:1".into() },
                Event::BlockStart { index: 0, kind: BlockKind::Thinking },
                Event::BlockDelta { index: 0, delta: Delta::Thinking("hm".into()) },
            ]
        );
        assert_eq!(s.chunk("p", true, "m".into()).len(), 1);
        // Text after thinking: the thinking is complete, a new message starts.
        let text = s.chunk("p", false, "done".into());
        assert_eq!(text[0], Event::BlockStop { index: 0 });
        assert_eq!(
            text[1],
            Event::Assistant {
                message_id: "p:1".into(),
                parent_tool_use_id: None,
                blocks: vec![ContentBlock::Thinking { text: "hmm".into() }],
                cache: None,
            }
        );
        assert_eq!(text[2], Event::MessageStart { message_id: "p:2".into() });
        assert_eq!(s.close().len(), 2);
        assert!(s.close().is_empty());
    }

    #[test]
    fn tool_calls_show_once_and_finish_once() {
        let mut s = sess();
        s.chunk("p", false, "Let me look.".into());
        let started = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"c1","name":"run_command","kind":"execute","status":"in_progress","rawInput":{"CommandLine":"ls"}}"#,
        );
        let events = s.tool_call(&started);
        // The text before it ends, then the call.
        assert!(matches!(events[0], Event::BlockStop { .. }));
        assert!(matches!(&events[2], Event::Assistant { message_id, .. } if message_id == "c1"));
        assert!(s.tool_call(&started).is_empty());
        let done = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","rawOutput":{"output":"a"}}"#,
        );
        assert!(matches!(&s.tool_call(&done)[..], [Event::ToolResults { .. }]));
        assert!(s.tool_call(&done).is_empty());
    }

    #[test]
    fn hal_calls_go_through_unless_the_rules_ask() {
        let hal = parse(r#"{"toolCall":{"name":"mcp_hal_hal"}}"#);
        let other = parse(r#"{"toolCall":{"name":"run_command"}}"#);
        let mut s = sess();
        assert!(s.allows_by_itself(&hal));
        assert!(!s.allows_by_itself(&other));
        s.hal_asks = true;
        assert!(!s.allows_by_itself(&hal));
        s.mode = Some(PermissionMode::FullAccess);
        assert!(s.allows_by_itself(&other));
    }

    #[test]
    fn a_turn_ends_the_same_way_however_it_ends() {
        let mut s = sess();
        s.prompting = true;
        s.chunk("p", false, "half".into());
        s.tools.insert("c1".into(), false);
        s.deferred_questions.insert("q1".into(), Value::Null);
        s.denied.push("c1".into());
        s.approvals.insert("a1".into(), (Value::String("1".into()), Value::Null));
        s.elicitations.insert("e2".into(), (Value::String("2".into()), Value::Null));
        let events = s.end_turn();
        assert!(matches!(events[0], Event::BlockStop { .. }));
        assert!(matches!(events[1], Event::Assistant { .. }));
        assert_eq!(events[2], Event::PermissionWithdrawn { request_id: "a1".into() });
        assert_eq!(events[3], Event::PermissionWithdrawn { request_id: "e2".into() });
        assert!(!s.prompting && s.tools.is_empty() && s.denied.is_empty());
        assert!(s.approvals.is_empty() && s.elicitations.is_empty());
        assert!(s.deferred_questions.is_empty() && s.open.is_none());
    }

    #[test]
    fn ask_question_defers_until_elicitation_and_completes_once() {
        let mut s = sess();
        s.chunk("p", true, "Thinking".into());
        let started = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"call_q","name":"ask_question","status":"in_progress","kind":"other","rawInput":{"questions":[{"question":"Color?","is_multi_select":false,"options":["Red","Blue"]}]}}"#,
        );
        let pending = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"call_q","name":"ask_question","status":"pending","kind":"other"}"#,
        );
        assert!(s.tool_call(&started).is_empty());
        assert!(s.tool_call(&pending).is_empty());
        assert!(s.deferred_questions.contains_key("call_q"));

        // Unsupported elicitation leaves deferred_questions intact.
        let bad = parse(r#"{"toolCallId":"call_q","mode":"url","url":"https://example.com"}"#);
        assert!(s.elicitation("p", Value::String("0".into()), &bad).is_none());
        assert!(s.deferred_questions.contains_key("call_q"));
        assert!(!s.tools.contains_key("call_q"));

        let elicit = parse(
            r#"{"toolCallId":"call_q","mode":"form","message":"The agent has a question.","requestedSchema":{"type":"object","properties":{"q1":{"type":"string","title":"Color?","oneOf":[{"const":"1","title":"Red"},{"const":"2","title":"Blue"}]},"q1_other":{"type":"string","title":"Other"}}}}"#,
        );
        let events = s.elicitation("p", Value::String("1".into()), &elicit).unwrap();
        // Closes thinking, emits AskUserQuestion tool_use + PermissionRequest with matching id.
        assert!(matches!(events[0], Event::BlockStop { .. }));
        assert!(matches!(events[1], Event::Assistant { .. }));
        assert!(matches!(
            &events[2],
            Event::Assistant { message_id, blocks, .. }
                if message_id == "call_q"
                    && matches!(&blocks[0], ContentBlock::ToolUse { id, name, .. } if id == "call_q" && name == "AskUserQuestion")
        ));
        assert!(matches!(
            &events[3],
            Event::PermissionRequest(req)
                if req.request_id == "e1"
                    && req.tool_name == "AskUserQuestion"
                    && req.tool_use_id.as_deref() == Some("call_q")
        ));
        assert!(!s.deferred_questions.contains_key("call_q"));
        assert!(s.elicitations.contains_key("e1"));

        // Post-answer progress update is ignored; completion emits ToolResults once.
        let running = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"call_q","status":"in_progress"}"#,
        );
        let done = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"call_q","status":"completed"}"#,
        );
        assert!(s.tool_call(&running).is_empty());
        assert!(matches!(&s.tool_call(&done)[..], [Event::ToolResults { .. }]));
        assert!(s.tool_call(&done).is_empty());
    }

    #[test]
    fn ask_question_without_elicitation_falls_back_on_completion() {
        let mut s = sess();
        let started = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"call_q","name":"ask_question","status":"in_progress","rawInput":{"questions":[{"question":"Color?","options":["Red"]}]}}"#,
        );
        let done = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"call_q","status":"completed"}"#,
        );
        assert!(s.tool_call(&started).is_empty());
        let events = s.tool_call(&done);
        assert!(matches!(
            &events[0],
            Event::Assistant { blocks, .. }
                if matches!(&blocks[0], ContentBlock::ToolUse { name, .. } if name == "ask_question")
        ));
        assert!(matches!(&events[1], Event::ToolResults { .. }));
    }

    #[test]
    fn elicitation_for_other_tool_uses_its_own_tool_id() {
        let mut s = sess();
        let mcp = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"call_mcp","name":"mcp_hal_hal","status":"in_progress","rawInput":{"args":["whoami"]}}"#,
        );
        assert!(!s.tool_call(&mcp).is_empty());
        let elicit = parse(
            r#"{"toolCallId":"call_mcp","mode":"form","requestedSchema":{"type":"object","properties":{"confirm":{"type":"boolean","title":"Continue?"}}}}"#,
        );
        let first = s.elicitation("s1", Value::String("7".into()), &elicit).unwrap();
        assert!(matches!(
            &first[1],
            Event::PermissionRequest(req)
                if req.request_id == "e7" && req.tool_use_id.as_deref() == Some("s1:elicit:1")
        ));
        // A second elicitation with the same RPC id gets a distinct tool_use_id.
        let second = s.elicitation("s1", Value::String("7".into()), &elicit).unwrap();
        assert!(matches!(
            &second[1],
            Event::PermissionRequest(req) if req.tool_use_id.as_deref() == Some("s1:elicit:2")
        ));
    }

    #[test]
    fn stop_ends_only_a_turn_that_runs() {
        let mut s = sess();
        // Nothing sent, or the session failed (that send ended its turn).
        assert_eq!(s.stop_plan(), StopPlan::Nothing);
        s.queued.push(Vec::new());
        assert_eq!(s.stop_plan(), StopPlan::DropQueued);
        // Queued while config options are still applying on an open session.
        s.session = Some("s".into());
        assert_eq!(s.stop_plan(), StopPlan::DropQueued);
        s.queued.clear();
        assert_eq!(s.stop_plan(), StopPlan::Nothing);
        s.prompting = true;
        assert_eq!(s.stop_plan(), StopPlan::Cancel);
    }

    #[test]
    fn startup_and_config_steps_count_as_in_flight() {
        let mut s = sess();
        assert!(!s.starting());
        assert!(!s.configuring());
        s.open_steps.push(RpcStep {
            purpose: "authenticate".into(),
            method: "authenticate".into(),
            params: Value::Null,
        });
        assert!(s.starting());
        s.open_steps.clear();
        s.pending.insert("1".into(), "initialize".into());
        assert!(s.starting());
        s.pending.clear();
        s.pending.insert("3".into(), "session".into());
        assert!(s.starting());
        s.pending.clear();
        assert!(!s.starting());

        s.queue_config("model", "gemini-4-neon".into());
        s.queue_config("thought_level", "low".into());
        s.queue_config("mode", "default".into());
        s.queue_config("mode", "auto".into());
        assert!(s.configuring());
        assert_eq!(
            s.config_queue,
            [
                ("model".into(), "gemini-4-neon".into()),
                ("thought_level".into(), "low".into()),
                ("mode".into(), "auto".into()),
            ]
        );
        s.config_queue.clear();
        s.pending.insert("4".into(), "config".into());
        assert!(s.configuring());
        s.pending.clear();
        assert!(!s.configuring());
    }

    #[test]
    fn sessions_round_trip() {
        let mut s = sess();
        s.open_steps.push(RpcStep {
            purpose: "authenticate".into(),
            method: "authenticate".into(),
            params: acp::authenticate(),
        });
        s.queue_config("mode", "auto".into());
        s.queued.push(vec![parse(r#"{"type":"text","text":"hi"}"#)]);
        s.approvals.insert("a1".into(), (Value::String("1".into()), parse(r#"{"options":[]}"#)));
        s.elicitations
            .insert("e2".into(), (Value::String("2".into()), parse(r#"{"mode":"form"}"#)));
        s.deferred_questions.insert("call_q".into(), parse(r#"{"name":"ask_question"}"#));
        s.chunk("p", false, "x".into());
        let back = <Sess as json::Persist>::from_json(&json::Persist::to_json(&s)).unwrap();
        assert_eq!(back.open_steps, s.open_steps);
        assert_eq!(back.config_queue, s.config_queue);
        assert_eq!(back.queued, s.queued);
        assert_eq!(back.approvals, s.approvals);
        assert_eq!(back.elicitations, s.elicitations);
        assert_eq!(back.deferred_questions, s.deferred_questions);
        assert_eq!(back.open, s.open);

        // Older persisted state without `open_steps`, `config_queue`, or elicitations still loads.
        let legacy = parse(r#"{"cwd":"/repo","mode":"auto"}"#);
        let restored = <Sess as json::Persist>::from_json(&legacy).unwrap();
        assert!(restored.open_steps.is_empty());
        assert!(restored.config_queue.is_empty());
        assert!(restored.elicitations.is_empty());
        assert!(restored.deferred_questions.is_empty());
    }

    #[test]
    fn login_errors_say_what_to_do() {
        assert_eq!(
            error_text(&parse(r#"{"code":-32000,"message":"Authentication required"}"#)),
            LOG_IN
        );
        assert_eq!(error_text(&parse(r#"{"message":"boom"}"#)), "boom");
    }
}
