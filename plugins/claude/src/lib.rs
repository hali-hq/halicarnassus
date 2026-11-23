//! Claude Code as an agent provider (`hal.claude`): each thread's agent is a
//! long-lived `claude -p` process speaking stream-json, which this plugin
//! starts, writes to and reads (see `sdk::agent`).
//!
//! The app falls back to running Claude Code natively when this plugin isn't
//! loaded or has crashed (`src/agent/session.rs`). Models, slash commands
//! and title suggestions still come from the app's own calls to the CLI.
//!
//! Each session's process is ours (the host keeps it through crashes, hot
//! reloads and restarts in place), and what we know about it is in session
//! storage: where in its output the next unread line starts, and the next
//! control request's number. A fresh instance carries on from there.

mod protocol;

use std::collections::BTreeMap;

use hal_sdk::{
    agent::{self, Command, Event, ProviderInfo, Request, StartRequest},
    json::{Persist, Value},
    process::{self, Output, Spawn},
    *,
};
use protocol::{CONTEXT_USAGE_REQUEST, object};

const ID: &str = "hal.claude";

/// Session storage key for [`Claude::sessions`].
const SESSIONS: &str = "sessions";

/// Most bytes of an unfinished line kept between reads. A line past this
/// (a giant tool result) is dropped rather than held on to.
const MAX_LINE: usize = 64 << 20;

/// One agent: the `claude` process whose id is the session id.
#[derive(Clone, Debug, Default)]
struct Sess {
    /// Where the line we haven't finished reading starts.
    offset: u64,
    /// The next control request's number (request ids are `<label>_<n>`).
    next_request: u64,
}
persist!(Sess {
    offset,
    next_request
});

/// Reading in progress: kept in memory only, since a fresh instance can read
/// the unfinished line again from [`Sess::offset`].
#[derive(Default)]
struct Reading {
    /// Read up to here.
    to: u64,
    /// The unfinished line so far.
    partial: Vec<u8>,
}

#[derive(Default)]
struct Claude {
    sessions: BTreeMap<String, Sess>,
    reading: BTreeMap<String, Reading>,
}

/// Write one message (a line of JSON) to a session's CLI.
fn write(id: &str, message: &Value) -> Result<(), String> {
    process::write(id, &format!("{message}\n"))
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[claude] events for {session}: {err}"));
    }
}

/// `claude -p` with the flags a thread's session needs, run through `env` so
/// variables the app wants gone (`HAL_UNSET`) are.
fn command(config: &StartRequest) -> Result<Vec<String>, String> {
    let bin = config
        .env
        .get("CLAUDE_BIN")
        .cloned()
        .ok_or("Couldn't find the `claude` CLI. Install Claude Code or set CLAUDE_BIN.")?;
    let mut cmd = vec!["/usr/bin/env".to_owned()];
    let unset = config
        .env
        .get("HAL_UNSET")
        .map(String::as_str)
        .unwrap_or_default();
    for name in unset.split(',').filter(|n| !n.is_empty()) {
        cmd.extend(["-u".to_owned(), name.to_owned()]);
    }
    for (key, value) in &config.env {
        if key != "CLAUDE_BIN" && key != "HAL_UNSET" {
            cmd.push(format!("{key}={value}"));
        }
    }
    cmd.push(bin);
    let flags = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Stream subagent text/tool use (tagged with parent_tool_use_id).
        "--forward-subagent-text",
        // Route permission prompts to us as `can_use_tool` control requests.
        "--permission-prompt-tool",
        "stdio",
        // Lets the user switch into Full access mid-session; it does not by
        // itself bypass anything.
        "--allow-dangerously-skip-permissions",
        // Echo each user message when the CLI reads it, so a message sent
        // mid-turn joins the transcript where it was read.
        "--replay-user-messages",
        "--permission-mode",
    ];
    cmd.extend(flags.map(str::to_owned));
    cmd.push(protocol::mode_value(config.permission_mode).to_owned());
    let mut flag = |name: &str, value: &Option<String>| {
        if let Some(value) = value {
            cmd.extend([name.to_owned(), value.clone()]);
        }
    };
    flag("--model", &config.model);
    flag("--effort", &config.effort);
    flag("--resume", &config.resume);
    flag("--append-system-prompt", &config.append_system_prompt);
    // The app's skills, as a session-only Claude Code plugin.
    flag("--plugin-dir", &config.hal.skills_dir);
    // The app's own `hal` commands that are safe to run unasked, and hooks.
    flag("--settings", &config.hal.claude_settings);
    if config.resume.is_some() && config.fork_session {
        cmd.push("--fork-session".into());
    }
    // The `hal` tool, for this thread. `=` keeps it to this one value.
    let mcp = &config.hal.mcp;
    let server = object([
        ("type", Value::String("stdio".into())),
        ("command", Value::String(mcp.command.clone())),
        ("args", mcp.args.to_json()),
        ("env", mcp.env.to_json()),
    ]);
    let servers = Value::Object(BTreeMap::from([(mcp.name.clone(), server)]));
    cmd.push(format!(
        "--mcp-config={}",
        object([("mcpServers", servers)])
    ));
    Ok(cmd)
}

impl Claude {
    fn save(&self) {
        session::save(SESSIONS, &self.sessions);
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        Spawn::new(command(config)?).cwd(&config.cwd).start(id)?;
        self.sessions.insert(id.to_owned(), Sess::default());
        self.reading.remove(id);
        self.control(
            id,
            "initialize",
            object([("subtype", Value::String("initialize".into()))]),
        )?;
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    fn control(&mut self, id: &str, label: &str, request: Value) -> Result<(), String> {
        let sess = self
            .sessions
            .get_mut(id)
            .ok_or("There's no such session.")?;
        let n = sess.next_request;
        sess.next_request += 1;
        self.save();
        write(
            id,
            &protocol::control_request(&format!("{label}_{n}"), request),
        )
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let s = |text: &str| Value::String(text.to_owned());
        match command {
            Command::Send { content } => write(id, &protocol::user_message(content)),
            Command::Interrupt => {
                self.control(id, "interrupt", object([("subtype", s("interrupt"))]))
            }
            // The CLI's own `stop_task`, as its task list does.
            Command::StopTask { task_id } => self.control(
                id,
                "stop_task",
                object([("subtype", s("stop_task")), ("task_id", s(&task_id))]),
            ),
            Command::SetModel { model } => self.control(
                id,
                "set_model",
                object([("subtype", s("set_model")), ("model", s(&model))]),
            ),
            Command::SetEffort { effort } => self.control(
                id,
                "apply_flag_settings",
                object([
                    ("subtype", s("apply_flag_settings")),
                    ("settings", object([("effortLevel", effort.to_json())])),
                ]),
            ),
            Command::SetMode { mode } => self.control(
                id,
                "set_permission_mode",
                object([
                    ("subtype", s("set_permission_mode")),
                    ("mode", s(protocol::mode_value(mode))),
                ]),
            ),
            // Local only: no API request.
            Command::ContextUsage => self.control(
                id,
                CONTEXT_USAGE_REQUEST,
                object([
                    ("subtype", s("get_context_usage")),
                    ("detail", s("summary")),
                ]),
            ),
            Command::Allow {
                request,
                input,
                remember,
            } => {
                let perms = remember.then_some(request.suggestions.as_slice());
                let input = input.unwrap_or_else(|| request.input.clone());
                write(
                    id,
                    &protocol::permission_allow(&request.request_id, input, perms),
                )
            }
            Command::Deny { request } => write(
                id,
                &protocol::permission_deny(&request.request_id, "The user denied this action."),
            ),
        }
    }

    fn stop(&mut self, id: &str) {
        process::kill(id);
        // Its output is kept until it's forgotten: once it has exited.
        if !process::is_running(id) {
            process::forget(id);
        }
        self.sessions.remove(id);
        self.reading.remove(id);
        self.save();
    }

    /// Read what the session's process wrote since last time, and report it.
    fn read(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else {
            return;
        };
        let reading = self.reading.entry(id.to_owned()).or_default();
        if reading.to < sess.offset {
            // A fresh instance: read the unfinished line again.
            *reading = Reading {
                to: sess.offset,
                partial: Vec::new(),
            };
        }
        let mut out = Output::from_offset(id, reading.to);
        let bytes = out.read();
        if out.missed > 0 {
            // The host dropped output we hadn't read: the line is lost.
            host::log(&format!(
                "[claude] {id}: {} bytes of output lost",
                out.missed
            ));
            reading.partial.clear();
        }
        reading.to = out.offset;
        reading.partial.extend_from_slice(&bytes);
        let Some(end) = reading.partial.iter().rposition(|&b| b == b'\n') else {
            if reading.partial.len() > MAX_LINE {
                reading.partial.clear();
                sess.offset = reading.to;
            }
            return;
        };
        let rest = reading.partial.split_off(end + 1);
        let lines = std::mem::replace(&mut reading.partial, rest);
        sess.offset = reading.to - reading.partial.len() as u64;
        let events: Vec<Event> = String::from_utf8_lossy(&lines)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| match protocol::parse_line(line) {
                Some(event) => Some(event),
                // A message a thread doesn't need.
                None if line.trim_start().starts_with('{') => None,
                // stderr shares the pipe: what isn't JSON is from there.
                None => Some(Event::Stderr {
                    line: line.to_owned(),
                }),
            })
            .collect();
        emit(id, &events);
        self.save();
    }
}

impl Plugin for Claude {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Claude Code")
            .description("Runs threads on Claude Code")
            .capability("agent-provider")
            .capability("process")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        // Models come from the app's own catalog; the rest is what matters.
        let info = ProviderInfo {
            name: "Claude Code".into(),
            available: true,
            echoes: true,
            ..Default::default()
        };
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[claude] {err}"));
        }
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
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
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Claude);
