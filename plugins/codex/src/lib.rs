//! OpenAI's Codex as an agent provider (`hal.codex`): each thread's agent is
//! a `codex app-server` process holding one Codex thread (see `sdk::agent`
//! and `rpc`).
//!
//! - **Models:** at startup a short-lived app-server is asked for them
//!   (`model/list`); until it answers, or if `codex` can't run, the provider
//!   says it isn't available and the picker leaves its models out.
//! - **Sessions:** `agent.start` spawns the app-server, initializes it and
//!   starts, resumes or forks a Codex thread; its id is the session id the
//!   app resumes by. A message starts a turn (`turn/start`), or joins the
//!   running one (`turn/steer`). Approvals are permission cards. Permission
//!   modes map onto Codex's approval policy and sandbox (`rpc::policy`).
//! - **The `hal` tool** is given to Codex as an MCP server (`-c mcp_servers.hal…`).
//!
//! What we know about each session (the Codex thread, the turn, requests in
//! flight, approvals waiting) is in session storage, with the offset of the
//! next unread line, so a fresh instance (after a crash, reload or restart in
//! place) carries on.

mod rpc;

use std::collections::BTreeMap;

use hal_sdk::{
    PermissionMode,
    agent::{self, Command, Event, ProviderInfo, Request, StartRequest},
    json::Value,
    process::{self, Lines, Spawn},
    *,
};
use rpc::{object, str_field, string};

const ID: &str = "hal.codex";
const SESSIONS: &str = "sessions";
/// The short-lived app-server that lists models.
const PROBE: &str = "probe";

/// One agent: the `codex app-server` process whose id is the session id.
#[derive(Clone, Debug, Default)]
struct Sess {
    /// Where the next unread line of its output starts.
    offset: u64,
    next_id: u64,
    /// The Codex thread, once started.
    thread: Option<String>,
    /// The running turn: `Some("")` while `turn/start` hasn't answered.
    turn: Option<String>,
    cwd: String,
    mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    /// Requests waiting for an answer: id → what for (`thread`, `turn`, …).
    pending: BTreeMap<String, String>,
    /// Input for a turn that couldn't start yet (no thread, or one starting).
    queued: Vec<Value>,
    /// Input of `turn/steer` requests in flight, by id: if the turn ended
    /// meanwhile, it starts a new one instead.
    steering: BTreeMap<String, Value>,
    /// Approvals waiting for the user: our request id → the server's.
    /// Whether it's an MCP elicitation (answered with an action, not a decision).
    approvals: BTreeMap<String, (Value, bool)>,
    /// The latest tool call (an elicitation names only the MCP server).
    last_tool: Option<String>,
    /// The tool calls seen, by item: (name, input), for file-change approvals.
    tools: BTreeMap<String, (String, Value)>,
    /// The last context-window report.
    usage: Option<agent::ContextUsage>,
}
persist!(Sess {
    offset,
    next_id,
    thread,
    turn,
    cwd,
    mode,
    model,
    effort,
    pending,
    queued,
    steering,
    approvals,
    last_tool,
    tools,
    usage
});

#[derive(Default)]
struct Codex {
    sessions: BTreeMap<String, Sess>,
    lines: BTreeMap<String, Lines>,
    /// The model probe's output so far, and anything it said that isn't JSON.
    probe: Option<(Lines, Vec<String>)>,
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[codex] events for {session}: {err}"));
    }
}

fn provide(available: bool, note: &str, models: Vec<agent::Model>) {
    let info = ProviderInfo {
        name: "Codex".into(),
        available,
        note: note.into(),
        models,
        echoes: false,
    };
    if let Err(err) = agent::provide(&info) {
        host::log(&format!("[codex] {err}"));
    }
}

/// A TOML value for `-c key=value` (JSON's strings and arrays are TOML too).
fn toml_table(map: &BTreeMap<String, String>) -> String {
    let pairs: Vec<String> = map
        .iter()
        .map(|(k, v)| format!("{k}={}", string(v)))
        .collect();
    format!("{{{}}}", pairs.join(","))
}

/// `codex app-server`, with the thread's environment and the `hal` tool.
fn command(config: &StartRequest) -> Vec<String> {
    let mut cmd = vec!["/usr/bin/env".to_owned()];
    cmd.extend(config.env.iter().map(|(k, v)| format!("{k}={v}")));
    cmd.extend(["codex".to_owned(), "app-server".to_owned()]);
    let mcp = &config.hal.mcp;
    let key = format!("mcp_servers.{}", mcp.name);
    let args: Vec<Value> = mcp.args.iter().map(|a| string(a)).collect();
    for (field, value) in [
        ("command", string(&mcp.command).to_string()),
        ("args", Value::Array(args).to_string()),
        ("env", toml_table(&mcp.env)),
    ] {
        cmd.extend(["-c".to_owned(), format!("{key}.{field}={value}")]);
    }
    cmd
}

impl Codex {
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
    ) -> Result<String, String> {
        let sess = self
            .sessions
            .get_mut(id)
            .ok_or("There's no such session.")?;
        sess.next_id += 1;
        let n = sess.next_id;
        sess.pending.insert(n.to_string(), purpose.to_owned());
        Self::write(id, &rpc::request(n, method, params))?;
        Ok(n.to_string())
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        Spawn::new(command(config)).cwd(&config.cwd).start(id)?;
        self.lines.remove(id);
        self.sessions.insert(
            id.to_owned(),
            Sess {
                cwd: config.cwd.clone(),
                mode: Some(config.permission_mode),
                model: config.model.clone(),
                effort: config.effort.clone(),
                ..Sess::default()
            },
        );
        let client = object([
            ("name", string("halicarnassus")),
            ("title", string("Halicarnassus")),
            ("version", string(env!("CARGO_PKG_VERSION"))),
        ]);
        self.request(
            id,
            "initialize",
            "initialize",
            object([("clientInfo", client), ("capabilities", Value::Null)]),
        )?;
        Self::write(id, &rpc::notification("initialized"))?;
        let (approval, sandbox) = rpc::policy(config.permission_mode);
        let mut params = BTreeMap::from([
            ("cwd".to_owned(), string(&config.cwd)),
            ("approvalPolicy".to_owned(), string(approval)),
            ("sandbox".to_owned(), string(sandbox)),
        ]);
        if let Some(model) = &config.model {
            params.insert("model".into(), string(model));
        }
        let method = match &config.resume {
            Some(thread) => {
                params.insert("threadId".into(), string(thread));
                if config.fork_session {
                    "thread/fork"
                } else {
                    "thread/resume"
                }
            }
            None => {
                if let Some(prompt) = &config.append_system_prompt {
                    params.insert("developerInstructions".into(), string(prompt));
                }
                "thread/start"
            }
        };
        self.request(id, "thread", method, Value::Object(params))?;
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    /// Start a turn with `input`, or join the running one.
    fn send(&mut self, id: &str, input: Value) -> Result<(), String> {
        let sess = self
            .sessions
            .get_mut(id)
            .ok_or("There's no such session.")?;
        let Some(thread) = sess.thread.clone() else {
            sess.queued.push(input);
            return Ok(());
        };
        match sess.turn.clone() {
            // Starting: join it once it has an id.
            Some(turn) if turn.is_empty() => {
                sess.queued.push(input);
                Ok(())
            }
            Some(turn) => {
                let params = object([
                    ("threadId", string(&thread)),
                    ("input", input.clone()),
                    ("expectedTurnId", string(&turn)),
                ]);
                let n = self.request(id, "steer", "turn/steer", params)?;
                if let Some(sess) = self.sessions.get_mut(id) {
                    sess.steering.insert(n, input);
                }
                Ok(())
            }
            None => {
                let mode = sess.mode.unwrap_or(PermissionMode::Auto);
                let mut params = BTreeMap::from([
                    ("threadId".to_owned(), string(&thread)),
                    ("input".to_owned(), input),
                    ("approvalPolicy".to_owned(), string(rpc::policy(mode).0)),
                    ("sandboxPolicy".to_owned(), rpc::sandbox_policy(mode)),
                ]);
                if let Some(model) = sess.model.clone().filter(|m| m != "default") {
                    params.insert("model".into(), string(&model));
                }
                if let Some(effort) = &sess.effort {
                    params.insert("effort".into(), string(effort));
                }
                sess.turn = Some(String::new());
                self.request(id, "turn", "turn/start", Value::Object(params))?;
                Ok(())
            }
        }
    }

    /// Everything queued, as one input.
    fn flush(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else {
            return;
        };
        if sess.queued.is_empty() {
            return;
        }
        let input: Vec<Value> = std::mem::take(&mut sess.queued)
            .into_iter()
            .flat_map(|q| q.as_array().cloned().unwrap_or_default())
            .collect();
        if let Err(err) = self.send(id, Value::Array(input)) {
            emit(
                id,
                &[Event::CommandFailed {
                    command: "send".into(),
                    error: err,
                }],
            );
        }
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let sess = self
            .sessions
            .get_mut(id)
            .ok_or("There's no such session.")?;
        match command {
            Command::Send { content } => return self.send(id, rpc::input(&content)),
            Command::Interrupt => {
                if let (Some(thread), Some(turn)) = (
                    sess.thread.clone(),
                    sess.turn.clone().filter(|t| !t.is_empty()),
                ) {
                    let params = object([("threadId", string(&thread)), ("turnId", string(&turn))]);
                    self.request(id, "interrupt", "turn/interrupt", params)?;
                }
            }
            // Applied to the next turn.
            Command::SetModel { model } => sess.model = Some(model),
            Command::SetEffort { effort } => sess.effort = effort,
            Command::SetMode { mode } => sess.mode = Some(mode),
            Command::ContextUsage => {
                // Known once a request has been made.
                if let Some(usage) = sess.usage.clone() {
                    emit(id, &[Event::ContextUsage(usage)]);
                }
            }
            Command::StopTask { .. } => return Err("Codex doesn't run background tasks.".into()),
            Command::Allow {
                request, remember, ..
            } => {
                let (server, elicitation) = sess
                    .approvals
                    .remove(&request.request_id)
                    .ok_or("That request has been answered.")?;
                let answer = if elicitation {
                    rpc::elicitation_answer(true)
                } else {
                    let decision = match request.suggestions.first() {
                        Some(always) if remember => always.clone(),
                        _ => string("accept"),
                    };
                    object([("decision", decision)])
                };
                Self::write(id, &rpc::response(server, answer))?;
            }
            Command::Deny { request } => {
                let (server, elicitation) = sess
                    .approvals
                    .remove(&request.request_id)
                    .ok_or("That request has been answered.")?;
                let answer = if elicitation {
                    rpc::elicitation_answer(false)
                } else {
                    object([("decision", string("decline"))])
                };
                Self::write(id, &rpc::response(server, answer))?;
            }
        }
        self.save();
        Ok(())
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
        let lines = self
            .lines
            .entry(id.to_owned())
            .or_insert_with(|| Lines::from_offset(id, offset));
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

    /// One message from the app-server: a response, a request or a notification.
    fn message(&mut self, id: &str, message: &Value) -> Vec<Event> {
        let rpc_id = message.get("id");
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (rpc_id, method) {
            (Some(rpc_id), None) => self.response(id, rpc_id, message),
            (Some(rpc_id), Some(method)) => {
                self.server_request(id, rpc_id.clone(), method, &params)
            }
            (None, Some(method)) => self.notification(id, method, &params),
            (None, None) => Vec::new(),
        }
    }

    fn response(&mut self, id: &str, rpc_id: &Value, message: &Value) -> Vec<Event> {
        let key = rpc::id_key(&rpc_id);
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let Some(purpose) = sess.pending.remove(&key) else {
            return Vec::new();
        };
        let steered = sess.steering.remove(&key);
        if let Some(error) = message.get("error") {
            let error = str_field(error, "message").unwrap_or_else(|| error.to_string());
            return match purpose.as_str() {
                // The turn ended before the message joined it: start one.
                "steer" => {
                    if let Some(input) = steered {
                        sess.turn = None;
                        sess.queued.push(input);
                        self.flush(id);
                    }
                    Vec::new()
                }
                // Nothing will run: end the turn the thread is waiting on.
                "thread" | "turn" => {
                    sess.turn = None;
                    vec![
                        Event::CommandFailed {
                            command: purpose,
                            error: error.clone(),
                        },
                        Event::Result(agent::TurnResult {
                            is_error: true,
                            subtype: "error".into(),
                            result: Some(error),
                            ..Default::default()
                        }),
                    ]
                }
                _ => vec![Event::CommandFailed {
                    command: purpose,
                    error,
                }],
            };
        }
        let result = message.get("result").cloned().unwrap_or(Value::Null);
        match purpose.as_str() {
            "thread" => {
                let thread = result.get("thread");
                sess.thread = thread.and_then(|t| str_field(t, "id"));
                let model = str_field(&result, "model");
                let event = sess.thread.clone().map(|session_id| Event::SessionInfo {
                    session_id,
                    cwd: str_field(&result, "cwd").or_else(|| Some(sess.cwd.clone())),
                    model,
                    permission_mode: sess.mode,
                    skills: Vec::new(),
                });
                self.flush(id);
                event.into_iter().collect()
            }
            "turn" => {
                if let Some(turn) = result.get("turn").and_then(|t| str_field(t, "id")) {
                    // Unless it has already ended (`turn/completed` came first).
                    if sess.turn.as_deref() == Some("") {
                        sess.turn = Some(turn);
                    }
                }
                self.flush(id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn server_request(
        &mut self,
        id: &str,
        rpc_id: Value,
        method: &str,
        params: &Value,
    ) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let ours = format!("a{}", rpc::id_key(&rpc_id));
        let elicitation = method == "mcpServer/elicitation/request";
        let request = if elicitation {
            let last = sess
                .last_tool
                .as_ref()
                .and_then(|t| sess.tools.get_key_value(t));
            rpc::elicitation_request(&ours, params, last)
        } else {
            rpc::permission_request(&ours, method, params, &sess.tools)
        };
        match request {
            Some(request) => {
                sess.approvals.insert(ours, (rpc_id, elicitation));
                vec![Event::PermissionRequest(request)]
            }
            None => {
                // Questions and the like: not something the app shows yet.
                host::log(&format!("[codex] declined {method}: {params}"));
                let reply = rpc::error_response(
                    rpc_id,
                    &format!("Halicarnassus doesn't support {method} yet."),
                );
                if let Err(err) = Self::write(id, &reply) {
                    host::log(&format!("[codex] {err}"));
                }
                Vec::new()
            }
        }
    }

    fn notification(&mut self, id: &str, method: &str, params: &Value) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        match method {
            "turn/started" => {
                sess.turn = params.get("turn").and_then(|t| str_field(t, "id"));
                self.flush(id);
            }
            "turn/completed" => {
                sess.turn = None;
                sess.tools.clear();
                let events = rpc::events(method, params);
                // Messages that waited for the turn to end (a steer too late).
                self.flush(id);
                return events;
            }
            "item/started" => {
                if let Some(item) = params.get("item")
                    && let (Some(item_id), Some(tool)) = (str_field(item, "id"), rpc::tool(item))
                {
                    sess.last_tool = Some(item_id.clone());
                    sess.tools.insert(item_id, tool);
                }
            }
            "thread/tokenUsage/updated" => sess.usage = rpc::context_usage(params),
            "serverRequest/resolved" => {
                // Answered by someone else, or withdrawn (an interrupt).
                let key = params
                    .get("requestId")
                    .map(|r| format!("a{}", rpc::id_key(r)));
                if let Some(key) = key
                    && sess.approvals.remove(&key).is_some()
                {
                    return vec![Event::PermissionWithdrawn { request_id: key }];
                }
            }
            _ => {}
        }
        rpc::events(method, params)
    }

    // ---- The model probe ----------------------------------------------------------

    fn probe(&mut self) {
        let start = Spawn::new(["/usr/bin/env", "codex", "app-server"]).start(PROBE);
        if let Err(err) = start {
            provide(false, &format!("Couldn't run Codex: {err}"), Vec::new());
            return;
        }
        self.probe = Some((Lines::from_offset(PROBE, 0), Vec::new()));
        let client = object([
            ("name", string("halicarnassus")),
            ("title", Value::Null),
            ("version", string("0")),
        ]);
        let init = rpc::request(
            1,
            "initialize",
            object([("clientInfo", client), ("capabilities", Value::Null)]),
        );
        let list = rpc::request(2, "model/list", object([]));
        for message in [init, rpc::notification("initialized"), list] {
            if let Err(err) = Self::write(PROBE, &message) {
                host::log(&format!("[codex] probe: {err}"));
            }
        }
    }

    fn probe_output(&mut self) {
        let Some((lines, said)) = &mut self.probe else {
            return;
        };
        for line in lines.read() {
            let Some(message) = Value::parse(&line) else {
                said.push(line);
                continue;
            };
            if message.get("id").and_then(Value::as_f64) != Some(2.) {
                continue;
            }
            match message.get("result") {
                Some(result) => provide(true, "", rpc::models(result)),
                None => {
                    let error = message
                        .get("error")
                        .and_then(|e| str_field(e, "message"))
                        .unwrap_or_default();
                    provide(
                        false,
                        &format!("Codex couldn't list its models: {error}"),
                        Vec::new(),
                    );
                }
            }
            self.probe = None;
            process::kill(PROBE);
            return;
        }
    }

    fn probe_exited(&mut self) {
        if let Some((_, said)) = self.probe.take() {
            let said = said.last().cloned().unwrap_or_default();
            let note = if said.contains("No such file") {
                "Codex isn't installed: get it from https://developers.openai.com/codex".to_owned()
            } else {
                format!("Codex didn't start: {said}")
            };
            provide(false, &note, Vec::new());
        }
        process::forget(PROBE);
    }
}

impl Plugin for Codex {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Codex")
            .description("Runs threads on OpenAI's Codex")
            .capability("agent-provider")
            .capability("process")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        provide(false, "Looking for Codex…", Vec::new());
        process::kill(PROBE);
        process::forget(PROBE);
        self.probe();
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
            if info.id == PROBE {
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
                emit(
                    &info.id,
                    &[Event::Exited {
                        code: info.exit_code,
                    }],
                );
            }
        }
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        div()
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessOutput((id, _)) if id == PROBE => self.probe_output(),
            HostEvent::ProcessExited((id, _)) if id == PROBE => self.probe_exited(),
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
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            // `hal call codex refresh`: look for Codex and its models again.
            None if method == "refresh" => {
                process::kill(PROBE);
                process::forget(PROBE);
                self.probe();
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Codex);
