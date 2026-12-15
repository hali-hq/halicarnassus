//! One thread's agent: what we know about its `pi --mode rpc` process, and
//! how its records turn into the app's events. Nothing here does I/O: each
//! step returns the events to emit and the records to write ([`Out`]), so
//! the plugin carries them out and tests read them.
//!
//! - **Start:** `get_state` (its session id and file), then `set_model` with
//!   the exact back end and id. Sends wait until both answer.
//! - **Turns:** every send is a `prompt` with `streamingBehavior: "steer"`.
//!   The app's turn starts with the first one and ends once, at
//!   `agent_settled`; `agent_end`, `turn_end` and `abort`'s answer never end
//!   it. A prompt Pi handled without a run, or refused, ends it at once.
//! - **Stop:** `clear_queue`, then `abort`. Messages Pi drops unread say so.
//! - **Dialogs** an extension opens are answered as cancelled.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    PermissionMode,
    agent::{self, BlockKind, ContentBlock, Delta, Event},
    json::{Persist, Value},
    persist,
};

/// Why a send in another mode is refused.
pub const FULL_ACCESS_ONLY: &str = "Pi runs only in Full access: Pi has no permission prompts. \
Pick Full access in the composer's mode menu, then send again.";

/// One assistant message streaming now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stream {
    /// Our id for it (as in `MessageStart`).
    pub message_id: String,
    /// The `contentIndex` of each block that started.
    pub blocks: Vec<u64>,
}
persist!(Stream { message_id, blocks });

/// One agent: the `pi --mode rpc` process the session id names.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent persisted facts: ready, a turn is open, a run is active, announced"
)]
pub struct Sess {
    /// Where the next unread line of its output starts.
    pub offset: u64,
    /// The last request id we used.
    pub next_id: u64,
    /// The folder it runs in.
    pub cwd: String,
    /// Our model value (`<back end>/<id>`), if the thread names one.
    pub model: Option<String>,
    /// The thread's permission mode.
    pub mode: Option<PermissionMode>,
    /// The session the thread resumes: `get_state` must report this id.
    pub resume: Option<String>,
    /// Pi's session id and file, once `get_state` answered.
    pub session_id: Option<String>,
    pub session_file: Option<String>,
    /// `get_state` and `set_model` answered: sends go out.
    pub ready: bool,
    /// Why it can't take messages (a start that failed).
    pub failed: Option<String>,
    /// Requests waiting for an answer: id → what for.
    pub pending: BTreeMap<String, String>,
    /// Messages (the app's content blocks) waiting for `ready`.
    pub queued: Vec<Vec<Value>>,
    /// The app's turn is open: it ends at `agent_settled`.
    pub running: bool,
    /// Pi is running (`agent_start` came, `agent_settled` didn't).
    pub active: bool,
    /// Sent messages Pi hasn't read yet: (request id, their text).
    pub echoes: Vec<(String, String)>,
    /// `SessionInfo` and `SessionState` went out.
    pub announced: bool,
    /// The assistant message streaming now.
    pub stream: Option<Stream>,
    /// Assistant messages seen, for their ids.
    pub messages: u64,
    /// Tool calls the agent made itself this turn, whose results we show.
    pub tools: BTreeSet<String>,
    /// How the last assistant message stopped, its error, and its text.
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    pub last_text: Option<String>,
    /// This start's timeout timer: an earlier start's that fires late is ignored.
    pub start_timer: String,
}
persist!(Sess {
    offset,
    next_id,
    cwd,
    model,
    mode,
    resume,
    session_id,
    session_file,
    ready,
    failed,
    pending,
    queued,
    running,
    active,
    echoes,
    announced,
    stream,
    messages,
    tools,
    stop_reason,
    error,
    last_text,
    start_timer
});

/// Session storage: every session, and each one's next unread byte
/// (written on every read, so it's kept apart).
const SESSIONS: &str = "sessions";

fn offset_key(id: &str) -> String {
    format!("offset:{id}")
}

#[cfg(not(test))]
use hal_sdk::session as store;

/// Storage for tests: a map in memory.
#[cfg(test)]
pub mod store {
    use std::{cell::RefCell, collections::BTreeMap};

    thread_local! {
        pub static MAP: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
    }

    pub fn get(key: &str) -> Option<String> {
        MAP.with(|m| m.borrow().get(key).cloned())
    }

    pub fn set(key: &str, value: &str) {
        MAP.with(|m| m.borrow_mut().insert(key.to_owned(), value.to_owned()));
    }

    pub fn remove(key: &str) {
        MAP.with(|m| m.borrow_mut().remove(key));
    }
}

/// Every session we know, each with its latest offset.
pub fn load_all() -> BTreeMap<String, Sess> {
    let mut all: BTreeMap<String, Sess> = store::get(SESSIONS)
        .and_then(|t| Value::parse(&t))
        .and_then(|v| BTreeMap::from_json(&v))
        .unwrap_or_default();
    for (id, sess) in &mut all {
        if let Some(offset) = store::get(&offset_key(id)).and_then(|o| o.parse().ok()) {
            sess.offset = offset;
        }
    }
    all
}

pub fn save_all(all: &BTreeMap<String, Sess>) {
    store::set(SESSIONS, &all.to_json().to_string());
}

pub fn save_offset(id: &str, offset: u64) {
    store::set(&offset_key(id), &offset.to_string());
}

pub fn clear_offset(id: &str) {
    store::remove(&offset_key(id));
}

/// What a step asks for: events to emit, then records to write.
#[derive(Debug, Default, PartialEq)]
pub struct Out {
    pub events: Vec<Event>,
    pub writes: Vec<Value>,
    /// End the process: it holds a session we can't use.
    pub kill: bool,
}

impl Out {
    fn event(mut self, event: Event) -> Self {
        self.events.push(event);
        self
    }
}

/// `openrouter/org/model:free` → (`openrouter`, `org/model:free`): split once,
/// at the first slash.
pub fn split_model(value: &str) -> Option<(&str, &str)> {
    value.split_once('/').filter(|(backend, id)| !backend.is_empty() && !id.is_empty())
}

pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn string(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn text_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// A turn that can't run: says why, and ends it.
pub fn failed_turn(command: &str, error: &str) -> Vec<Event> {
    vec![
        Event::CommandFailed { command: command.to_owned(), error: error.to_owned() },
        Event::Result(agent::TurnResult {
            is_error: true,
            subtype: "error".into(),
            result: Some(error.to_owned()),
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

/// The app's content blocks as a prompt's `message` and `images`.
pub fn prompt_parts(content: &[Value]) -> (String, Vec<Value>) {
    let mut text = Vec::new();
    let mut images = Vec::new();
    for block in content {
        match text_of(block, "type") {
            Some("text") => text.extend(text_of(block, "text").map(str::to_owned)),
            Some("image") => {
                let source = block.get("source").unwrap_or(&Value::Null);
                if let (Some(data), Some(mime)) =
                    (text_of(source, "data"), text_of(source, "media_type"))
                {
                    images.push(object([
                        ("type", string("image")),
                        ("data", string(data)),
                        ("mimeType", string(mime)),
                    ]));
                }
            }
            _ => {}
        }
    }
    (text.join("\n"), images)
}

/// The text of a message's `content` (a string, or text blocks).
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| text_of(b, "type") == Some("text"))
            .filter_map(|b| text_of(b, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Pi's tool, as the app's shared views know it: `bash` is `Bash`, and the
/// file tools take `file_path`.
pub fn tool(name: &str, input: &Value) -> (String, Value) {
    let shared = match name {
        "bash" => "Bash",
        "read" => "Read",
        "write" => "Write",
        "edit" => "Edit",
        "grep" => "Grep",
        "find" => "Glob",
        "ls" => "LS",
        other => return (other.to_owned(), input.clone()),
    };
    let mut input = input.clone();
    if let Value::Object(map) = &mut input
        && let Some(path) = map.remove("path")
    {
        map.insert("file_path".into(), path);
    }
    (shared.to_owned(), input)
}

impl Sess {
    /// A new agent for a thread starting in `cwd`.
    pub fn new(config: &agent::StartRequest) -> Self {
        Sess {
            cwd: config.cwd.clone(),
            model: config.model.clone().filter(|m| m != "default"),
            mode: Some(config.permission_mode),
            resume: config.resume.clone(),
            ..Sess::default()
        }
    }

    /// A request, remembered under a new id as `purpose`.
    fn request(&mut self, purpose: &str, mut fields: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id.to_string();
        if let Value::Object(map) = &mut fields {
            map.insert("id".into(), Value::String(id.clone()));
        }
        self.pending.insert(id, purpose.to_owned());
        fields
    }

    /// Ask for the session's state and set its model.
    pub fn open(&mut self) -> Out {
        let mut out = Out::default();
        out.writes.push(self.request("state", object([("type", string("get_state"))])));
        if let Some(write) = self.set_model_request() {
            out.writes.push(write);
        }
        out
    }

    fn set_model_request(&mut self) -> Option<Value> {
        let model = self.model.clone()?;
        let (backend, id) = split_model(&model)?;
        let fields = object([
            ("type", string("set_model")),
            ("provider", string(backend)),
            ("modelId", string(id)),
        ]);
        Some(self.request("model", fields))
    }

    /// The app's `SetModel`: switch when no turn runs.
    pub fn set_model(&mut self, model: &str) -> Out {
        if self.running {
            return Out::default().event(Event::CommandFailed {
                command: "set_model".into(),
                error: "Pi can't change the model while a turn runs: stop it first.".into(),
            });
        }
        self.model = Some(model.to_owned()).filter(|m| m != "default");
        let mut out = Out::default();
        if let Some(write) = self.set_model_request() {
            self.ready = false;
            out.writes.push(write);
        }
        out
    }

    /// The thread's message: refused, queued until ready, or sent.
    pub fn send(&mut self, content: Vec<Value>) -> Out {
        if self.mode != Some(PermissionMode::FullAccess) {
            return Out {
                events: failed_turn("send", FULL_ACCESS_ONLY),
                writes: Vec::new(),
                kill: false,
            };
        }
        if let Some(why) = &self.failed {
            return Out { events: failed_turn("send", why), writes: Vec::new(), kill: false };
        }
        if !self.ready {
            self.queued.push(content);
            return Out::default();
        }
        self.prompt(&content)
    }

    fn prompt(&mut self, content: &[Value]) -> Out {
        let (text, images) = prompt_parts(content);
        let mut fields = object([
            ("type", string("prompt")),
            ("message", string(&text)),
            ("streamingBehavior", string("steer")),
        ]);
        if !images.is_empty()
            && let Value::Object(map) = &mut fields
        {
            map.insert("images".into(), Value::Array(images));
        }
        let write = self.request("prompt", fields);
        let id = text_of(&write, "id").unwrap_or_default().to_owned();
        self.echoes.push((id, text));
        self.running = true;
        Out { events: Vec::new(), writes: vec![write], kill: false }
    }

    /// Everything that waited for `ready`, as one prompt.
    fn flush(&mut self) -> Out {
        if !self.ready || self.queued.is_empty() {
            return Out::default();
        }
        let content: Vec<Value> = std::mem::take(&mut self.queued).into_iter().flatten().collect();
        self.send(content)
    }

    /// The last send never reached Pi (its write failed): the app keeps it.
    pub fn unsend(&mut self) {
        if let Some((id, _)) = self.echoes.pop() {
            self.pending.remove(&id);
        }
        self.running = self.active;
    }

    /// The process ended: nothing more goes to it.
    pub fn exited(&mut self) {
        self.ready = false;
        self.failed.get_or_insert_with(|| "Pi exited.".to_owned());
    }

    /// Stop: drop the unread queue, then abort the run.
    pub fn interrupt(&mut self) -> Out {
        if self.running {
            let clear = self.request("clear", object([("type", string("clear_queue"))]));
            let abort = self.request("abort", object([("type", string("abort"))]));
            return Out { events: Vec::new(), writes: vec![clear, abort], kill: false };
        }
        if !self.queued.is_empty() {
            self.queued.clear();
            return Out::default().event(interrupted());
        }
        Out::default()
    }

    /// It can't take messages: say why, and end what waited.
    pub fn fail(&mut self, why: &str) -> Vec<Event> {
        self.failed = Some(why.to_owned());
        self.ready = false;
        let mut events = vec![Event::Stderr { line: why.to_owned() }];
        if !self.queued.is_empty() || self.running {
            self.queued.clear();
            self.running = false;
            events.extend(failed_turn("send", why));
        }
        events
    }

    /// Timer `token` fired: if it's this start's and the start hasn't
    /// answered, it took too long.
    pub fn start_timed_out(&mut self, token: &str) -> Vec<Event> {
        if token != self.start_timer || self.ready || self.failed.is_some() {
            return Vec::new();
        }
        self.fail("Pi didn't answer within 30 seconds of starting.")
    }

    /// One line of the process's output.
    pub fn line(&mut self, line: &str) -> Out {
        let Some(record) = Value::parse(line) else {
            // stderr shares the pipe.
            return Out::default().event(Event::Stderr { line: line.to_owned() });
        };
        match text_of(&record, "type").unwrap_or_default() {
            "response" => self.response(&record),
            "extension_ui_request" => Self::dialog(&record),
            "extension_error" => {
                let path = text_of(&record, "extensionPath").unwrap_or("an extension");
                let error = text_of(&record, "error").unwrap_or_default();
                Out::default().event(Event::CommandFailed {
                    command: "extension".into(),
                    error: format!("{path}: {error}"),
                })
            }
            "agent_start" => {
                self.active = true;
                Out::default()
            }
            "agent_settled" => self.settled(record.get("aborted").and_then(Value::as_bool)),
            "message_start" => self.message_start(record.get("message").unwrap_or(&Value::Null)),
            "message_update" => self.message_update(&record),
            "message_end" => self.message_end(record.get("message").unwrap_or(&Value::Null)),
            "tool_execution_end" => self.tool_end(&record),
            _ => Out::default(),
        }
    }

    fn response(&mut self, record: &Value) -> Out {
        let id = text_of(record, "id").unwrap_or_default();
        let purpose = self.pending.remove(id).unwrap_or_default();
        let ok = record.get("success").and_then(Value::as_bool) == Some(true);
        let error = text_of(record, "error").unwrap_or("Pi gave no reason.").to_owned();
        let data = record.get("data").unwrap_or(&Value::Null);
        match purpose.as_str() {
            "state" if !ok => Out {
                events: self.fail(&format!("Pi couldn't start: {error}")),
                writes: vec![],
                kill: true,
            },
            "state" => self.got_state(data),
            "model" if !ok => {
                let model = self.model.clone().unwrap_or_default();
                let why = format!(
                    "Pi couldn't use {model}: {error}. Pick another model, or check Settings › \
                     Providers › Pi."
                );
                Out { events: self.fail(&why), writes: Vec::new(), kill: false }
            }
            "model" => {
                // A model that works again takes messages again.
                if self.failed.as_deref().is_some_and(|f| f.starts_with("Pi couldn't use")) {
                    self.failed = None;
                }
                self.check_ready()
            }
            "prompt" => self.prompt_answer(id, ok, &error, data),
            "clear" => self.dropped(data),
            // Pi hadn't started the run: nothing will settle it.
            "abort" if self.running && !self.active => {
                self.running = false;
                self.echoes.clear();
                Out::default().event(interrupted())
            }
            _ => Out::default(),
        }
    }

    fn got_state(&mut self, data: &Value) -> Out {
        let id = text_of(data, "sessionId").map(str::to_owned);
        if let Some(wanted) = self.resume.clone()
            && id.as_deref() != Some(wanted.as_str())
        {
            let found = id.unwrap_or_else(|| "none".into());
            let why = format!(
                "Pi opened session {found}, not {wanted}: the conversation's session file doesn't \
                 hold it any more, so it can't resume. Start a new thread to go on."
            );
            return Out { events: self.fail(&why), writes: Vec::new(), kill: true };
        }
        self.session_id = id;
        self.session_file = text_of(data, "sessionFile").map(str::to_owned);
        self.check_ready()
    }

    /// Ready once `get_state` and `set_model` answered; then what waited goes.
    fn check_ready(&mut self) -> Out {
        if self.failed.is_some()
            || self.session_id.is_none()
            || self.pending.values().any(|p| p == "model")
        {
            return Out::default();
        }
        self.ready = true;
        let mut out = Out::default();
        // A resumed session's id and file are known already, and the file exists.
        if self.resume.is_some() {
            out.events.extend(self.announce());
        }
        let flushed = self.flush();
        out.events.extend(flushed.events);
        out.writes.extend(flushed.writes);
        out
    }

    /// The session's id, mode and file, for the app to resume it by.
    fn announce(&mut self) -> Vec<Event> {
        if self.announced {
            return Vec::new();
        }
        let (Some(id), Some(file)) = (self.session_id.clone(), self.session_file.clone()) else {
            return Vec::new();
        };
        self.announced = true;
        vec![
            Event::SessionInfo {
                session_id: id.clone(),
                cwd: Some(self.cwd.clone()),
                model: self.model.clone(),
                permission_mode: self.mode,
                skills: Vec::new(),
            },
            Event::SessionState {
                state: object([("session_file", string(&file)), ("session_id", string(&id))]),
            },
        ]
    }

    fn prompt_answer(&mut self, id: &str, ok: bool, error: &str, data: &Value) -> Out {
        let disposition = text_of(data, "disposition").unwrap_or_default();
        if ok && disposition != "handled" {
            return Out::default();
        }
        self.echoes.retain(|(req, _)| req != id);
        if self.active {
            // A run goes on: only this message didn't make it.
            return Out::default().event(Event::CommandFailed {
                command: "send".into(),
                error: if ok { "Pi handled that message itself.".into() } else { error.to_owned() },
            });
        }
        self.running = false;
        if ok {
            // An extension command or input handler took it: no run.
            return Out::default().event(Event::Result(agent::TurnResult {
                subtype: "success".into(),
                ..Default::default()
            }));
        }
        Out { events: failed_turn("send", error), writes: Vec::new(), kill: false }
    }

    /// `clear_queue`'s answer: messages Pi dropped before reading them.
    fn dropped(&mut self, data: &Value) -> Out {
        let mut out = Out::default();
        for key in ["steering", "followUp"] {
            for text in data.get(key).and_then(Value::as_array).into_iter().flatten() {
                let Some(text) = text.as_str() else { continue };
                if let Some(at) = self.echoes.iter().position(|(_, t)| t == text) {
                    self.echoes.remove(at);
                }
                out.events.push(Event::CommandFailed {
                    command: "send".into(),
                    error: format!("Stopped before Pi read this message: {text}"),
                });
            }
        }
        out
    }

    fn dialog(record: &Value) -> Out {
        let id = text_of(record, "id").unwrap_or_default();
        match text_of(record, "method").unwrap_or_default() {
            "select" | "confirm" | "input" | "editor" => Out {
                events: Vec::new(),
                writes: vec![object([
                    ("type", string("extension_ui_response")),
                    ("id", string(id)),
                    ("cancelled", Value::Bool(true)),
                ])],
                kill: false,
            },
            "notify"
                if text_of(record, "notifyType")
                    .is_some_and(|t| t == "error" || t == "warning") =>
            {
                Out::default().event(Event::CommandFailed {
                    command: "extension".into(),
                    error: text_of(record, "message").unwrap_or_default().to_owned(),
                })
            }
            _ => Out::default(),
        }
    }

    fn message_start(&mut self, message: &Value) -> Out {
        match text_of(message, "role").unwrap_or_default() {
            "user" => {
                let read = content_text(message.get("content"));
                // The text as the user sent it, if we sent it.
                let text = if self.echoes.is_empty() { read } else { self.echoes.remove(0).1 };
                let mut out = Out::default().event(Event::UserEcho { text });
                out.events.extend(self.announce());
                out
            }
            "assistant" => {
                self.messages += 1;
                let stamp = message.get("timestamp").and_then(Value::as_f64).unwrap_or_default();
                let message_id = format!("pi-{stamp:.0}-{}", self.messages);
                self.stream = Some(Stream { message_id: message_id.clone(), ..Stream::default() });
                Out::default().event(Event::MessageStart { message_id })
            }
            _ => Out::default(),
        }
    }

    fn message_update(&mut self, record: &Value) -> Out {
        let Some(stream) = &mut self.stream else { return Out::default() };
        let update = record.get("assistantMessageEvent").unwrap_or(&Value::Null);
        let Some(index) = update.get("contentIndex").and_then(u64::from_json) else {
            return Out::default();
        };
        let delta = || text_of(update, "delta").unwrap_or_default().to_owned();
        let event = match text_of(update, "type").unwrap_or_default() {
            "text_start" => {
                stream.blocks.push(index);
                Event::BlockStart { index, kind: BlockKind::Text }
            }
            "thinking_start" => {
                stream.blocks.push(index);
                Event::BlockStart { index, kind: BlockKind::Thinking }
            }
            "toolcall_start" => {
                stream.blocks.push(index);
                let raw = text_of(update, "toolName").unwrap_or_default();
                let (name, _) = tool(raw, &Value::Null);
                let id = text_of(update, "id").unwrap_or_default().to_owned();
                Event::BlockStart { index, kind: BlockKind::ToolUse { id, name } }
            }
            "text_delta" => Event::BlockDelta { index, delta: Delta::Text(delta()) },
            "thinking_delta" => Event::BlockDelta { index, delta: Delta::Thinking(delta()) },
            "toolcall_delta" => Event::BlockDelta { index, delta: Delta::InputJson(delta()) },
            "text_end" | "thinking_end" | "toolcall_end" if stream.blocks.contains(&index) => {
                Event::BlockStop { index }
            }
            _ => return Out::default(),
        };
        Out::default().event(event)
    }

    fn message_end(&mut self, message: &Value) -> Out {
        if text_of(message, "role") != Some("assistant") {
            return Out::default();
        }
        let message_id = self.stream.take().map(|s| s.message_id).unwrap_or_default();
        let mut blocks = Vec::new();
        let mut text = Vec::new();
        for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
            match text_of(block, "type").unwrap_or_default() {
                "text" => {
                    let t = text_of(block, "text").unwrap_or_default().to_owned();
                    text.push(t.clone());
                    blocks.push(ContentBlock::Text { text: t });
                }
                "thinking" => blocks.push(ContentBlock::Thinking {
                    text: text_of(block, "thinking").unwrap_or_default().to_owned(),
                }),
                "toolCall" => {
                    let id = text_of(block, "id").unwrap_or_default().to_owned();
                    let raw = text_of(block, "name").unwrap_or_default();
                    let (name, input) = tool(raw, block.get("arguments").unwrap_or(&Value::Null));
                    self.tools.insert(id.clone());
                    blocks.push(ContentBlock::ToolUse { id, name, input });
                }
                _ => {}
            }
        }
        self.stop_reason = text_of(message, "stopReason").map(str::to_owned);
        self.error = text_of(message, "errorMessage").map(str::to_owned);
        if !text.is_empty() {
            self.last_text = Some(text.join("\n"));
        }
        Out::default().event(Event::Assistant {
            message_id,
            parent_tool_use_id: None,
            blocks,
            cache: None,
        })
    }

    fn tool_end(&mut self, record: &Value) -> Out {
        let id = text_of(record, "toolCallId").unwrap_or_default();
        // Only calls the agent made itself: nested ones are a tool's own.
        if !self.tools.remove(id) {
            return Out::default();
        }
        let result = record.get("result").unwrap_or(&Value::Null);
        Out::default().event(Event::ToolResults {
            parent_tool_use_id: None,
            results: vec![agent::ToolResult {
                tool_use_id: id.to_owned(),
                content: content_text(result.get("content")),
                is_error: record.get("isError").and_then(Value::as_bool) == Some(true),
            }],
        })
    }

    /// `agent_settled`: the app's turn ends here, once.
    fn settled(&mut self, aborted: Option<bool>) -> Out {
        self.active = false;
        self.stream = None;
        self.tools.clear();
        if !std::mem::take(&mut self.running) {
            return Out::default();
        }
        self.echoes.clear();
        let error = self.stop_reason.as_deref() == Some("error");
        let result = if aborted == Some(true) {
            agent::TurnResult {
                is_error: true,
                subtype: "error_during_execution".into(),
                ..Default::default()
            }
        } else if error {
            agent::TurnResult {
                is_error: true,
                subtype: "error".into(),
                result: Some(
                    self.error.clone().unwrap_or_else(|| "Pi's model request failed.".into()),
                ),
                ..Default::default()
            }
        } else {
            agent::TurnResult {
                subtype: "success".into(),
                result: self.last_text.clone(),
                ..Default::default()
            }
        };
        self.stop_reason = None;
        self.error = None;
        self.last_text = None;
        Out::default().event(Event::Result(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: &str = include_str!("fixtures/tool-turn.jsonl");

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    fn text_block(text: &str) -> Value {
        object([("type", string("text")), ("text", string(text))])
    }

    fn config(mode: PermissionMode) -> agent::StartRequest {
        agent::StartRequest {
            cwd: "/work/example-app".into(),
            model: Some("openrouter/org/model:free".into()),
            permission_mode: mode,
            ..Default::default()
        }
    }

    /// A session whose start has answered, as in the fixture (ids 1 and 2).
    fn ready() -> Sess {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/sessions/s-1.jsonl"}}"#);
        sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true,"data":{}}"#);
        assert!(sess.ready);
        sess
    }

    fn feed(sess: &mut Sess, lines: &str) -> Out {
        let mut out = Out::default();
        for line in lines.lines() {
            let step = sess.line(line);
            out.events.extend(step.events);
            out.writes.extend(step.writes);
        }
        out
    }

    fn results(events: &[Event]) -> Vec<&agent::TurnResult> {
        events
            .iter()
            .filter_map(|e| if let Event::Result(r) = e { Some(r) } else { None })
            .collect()
    }

    fn failures(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| {
                if let Event::CommandFailed { error, .. } = e { Some(error.clone()) } else { None }
            })
            .collect()
    }

    #[test]
    fn a_model_value_splits_once_at_the_first_slash() {
        assert_eq!(
            split_model("openrouter/org/model:free"),
            Some(("openrouter", "org/model:free"))
        );
        assert_eq!(split_model("openai-codex/gpt-6-luna"), Some(("openai-codex", "gpt-6-luna")));
        assert_eq!(split_model("no-backend"), None);
        assert_eq!(split_model("/x"), None);
        assert_eq!(split_model("x/"), None);
    }

    #[test]
    fn the_start_asks_for_the_state_then_sets_the_exact_model() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        let out = sess.open();
        assert_eq!(out.writes[0].to_string(), r#"{"id":"1","type":"get_state"}"#);
        assert_eq!(
            out.writes[1].to_string(),
            r#"{"id":"2","modelId":"org/model:free","provider":"openrouter","type":"set_model"}"#
        );
    }

    #[test]
    fn sends_wait_for_the_start_then_go_as_one_steering_prompt_with_images() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        let image = parse(
            r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}"#,
        );
        assert_eq!(sess.send(vec![text_block("look"), image]), Out::default(), "queued");
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/s.jsonl"}}"#);
        assert!(!sess.ready, "set_model hasn't answered");
        let out = sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true}"#);
        assert_eq!(
            out.writes[0].to_string(),
            r#"{"id":"3","images":[{"data":"AAAA","mimeType":"image/png","type":"image"}],"message":"look","streamingBehavior":"steer","type":"prompt"}"#
        );
        assert!(sess.running && sess.queued.is_empty());
        // A new session announces itself when Pi reads the first message,
        // once its file holds something.
        assert!(!out.events.iter().any(|e| matches!(e, Event::SessionInfo { .. })));
    }

    #[test]
    fn a_turn_streams_and_ends_once_at_agent_settled() {
        let mut sess = ready();
        sess.send(vec![text_block("List the files, then say done.")]);
        let out = feed(&mut sess, TURN);
        let kinds: Vec<String> = out
            .events
            .iter()
            .map(|e| e.to_json().get("type").and_then(Value::as_str).unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            kinds,
            [
                "command_failed", // the MCP warning, surfaced
                "user_echo",
                "session_info",
                "session_state",
                "message_start",
                "block_start",
                "block_delta",
                "block_stop",
                "assistant",
                "tool_results",
                "message_start",
                "block_start",
                "block_delta",
                "block_stop",
                "block_start",
                "block_delta",
                "block_delta",
                "block_stop",
                "assistant",
                "result",
            ]
        );
        let Event::UserEcho { text } = &out.events[1] else { panic!() };
        assert_eq!(text, "List the files, then say done.");
        let Event::Assistant { blocks, .. } = &out.events[8] else { panic!() };
        assert_eq!(
            blocks,
            &[ContentBlock::ToolUse {
                id: "call_a|fc_b".into(),
                name: "Bash".into(),
                input: parse(r#"{"command":"ls"}"#)
            }]
        );
        let Event::ToolResults { results: tools, .. } = &out.events[9] else { panic!() };
        assert_eq!((tools.len(), tools[0].content.as_str()), (1, "a.txt\n"), "not the nested one");
        let Event::SessionState { state } = &out.events[3] else { panic!() };
        assert_eq!(
            state.to_string(),
            r#"{"session_file":"/sessions/s-1.jsonl","session_id":"s-1"}"#
        );
        let done = results(&out.events);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].is_error, done[0].result.as_deref()), (false, Some("done")));
        assert!(!sess.running);
    }

    /// A reload mid-turn (the state saved and read back) carries on as if
    /// nothing happened: the same events, one Result.
    #[test]
    fn a_reload_mid_turn_carries_on() {
        let mut whole = ready();
        whole.send(vec![text_block("List the files, then say done.")]);
        let expected = feed(&mut whole, TURN);

        let mut first = ready();
        first.send(vec![text_block("List the files, then say done.")]);
        let lines: Vec<&str> = TURN.lines().collect();
        let mut out = feed(&mut first, &lines[..23].join("\n"));
        let mut second = Sess::from_json(&parse(&first.to_json().to_string())).unwrap();
        assert_eq!(second, first);
        let rest = feed(&mut second, &lines[23..].join("\n"));
        out.events.extend(rest.events);
        assert_eq!(out.events, expected.events);
    }

    #[test]
    fn a_steer_keeps_the_turn_and_only_settled_ends_it() {
        let mut sess = ready();
        sess.send(vec![text_block("first")]);
        feed(&mut sess, r#"{"type":"agent_start"}"#);
        let out = sess.send(vec![text_block("also this")]);
        assert_eq!(out.writes[0].get("streamingBehavior").and_then(Value::as_str), Some("steer"));
        let out = feed(
            &mut sess,
            r#"{"id":"4","type":"response","command":"prompt","success":true,"data":{"disposition":"queued"}}
{"type":"turn_end","message":{"role":"assistant","content":[]},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":true}"#,
        );
        assert!(results(&out.events).is_empty() && sess.running, "agent_end doesn't end it");
        let out = feed(&mut sess, r#"{"type":"agent_settled","aborted":false}"#);
        assert_eq!(results(&out.events).len(), 1);
    }

    #[test]
    fn a_refused_prompt_ends_an_idle_turn_but_not_a_running_one() {
        let mut sess = ready();
        sess.send(vec![text_block("x")]);
        let out = sess.line(r#"{"id":"3","type":"response","command":"prompt","success":false,"error":"No API key"}"#);
        assert_eq!(failures(&out.events), ["No API key"]);
        assert!(results(&out.events)[0].is_error && !sess.running);

        sess.send(vec![text_block("y")]);
        sess.line(r#"{"type":"agent_start"}"#);
        sess.send(vec![text_block("z")]);
        let out = sess.line(
            r#"{"id":"5","type":"response","command":"prompt","success":false,"error":"busy"}"#,
        );
        assert_eq!(failures(&out.events), ["busy"]);
        assert!(results(&out.events).is_empty() && sess.running, "the run goes on");
    }

    #[test]
    fn a_prompt_pi_handles_itself_ends_the_turn() {
        let mut sess = ready();
        sess.send(vec![text_block("/ext-command")]);
        let out = sess.line(r#"{"id":"3","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#);
        let done = results(&out.events);
        assert_eq!((done.len(), done[0].is_error), (1, false));
        assert!(!sess.running && sess.echoes.is_empty());
    }

    #[test]
    fn dialogs_are_cancelled_and_errors_surfaced() {
        let mut sess = ready();
        for method in ["select", "confirm", "input", "editor"] {
            let out = sess.line(&format!(r#"{{"type":"extension_ui_request","id":"d-{method}","method":"{method}","title":"?"}}"#));
            assert_eq!(
                out.writes[0].to_string(),
                format!(r#"{{"cancelled":true,"id":"d-{method}","type":"extension_ui_response"}}"#)
            );
        }
        let info = sess.line(r#"{"type":"extension_ui_request","id":"n","method":"notify","message":"hi","notifyType":"info"}"#);
        assert_eq!(info, Out::default());
        let out = sess.line(r#"{"type":"extension_error","extensionPath":"/x/ext.ts","event":"tool_call","error":"boom"}"#);
        assert_eq!(failures(&out.events), ["/x/ext.ts: boom"]);
        let out = sess.line("Warning: something on stderr");
        assert_eq!(out.events, [Event::Stderr { line: "Warning: something on stderr".into() }]);
    }

    #[test]
    fn stop_mid_turn_clears_the_queue_then_aborts_and_ends_at_settled() {
        let mut sess = ready();
        sess.send(vec![text_block("work")]);
        sess.line(r#"{"type":"agent_start"}"#);
        sess.send(vec![text_block("unread steer")]);
        let out = sess.interrupt();
        let types: Vec<_> = out.writes.iter().filter_map(|w| w.get("type")?.as_str()).collect();
        assert_eq!(types, ["clear_queue", "abort"]);
        let out = feed(
            &mut sess,
            r#"{"id":"5","type":"response","command":"clear_queue","success":true,"data":{"steering":["unread steer"],"followUp":[]}}
{"id":"6","type":"response","command":"abort","success":true}"#,
        );
        assert_eq!(failures(&out.events), ["Stopped before Pi read this message: unread steer"]);
        assert!(results(&out.events).is_empty(), "abort's answer doesn't end it");
        let out = sess.line(r#"{"type":"agent_settled","aborted":true}"#);
        let done = results(&out.events);
        assert_eq!((done[0].is_error, done[0].subtype.as_str()), (true, "error_during_execution"));
    }

    #[test]
    fn stop_before_pi_starts_the_run_ends_the_turn_at_abort() {
        let mut sess = ready();
        sess.send(vec![text_block("work")]);
        sess.interrupt();
        let out = feed(
            &mut sess,
            r#"{"id":"4","type":"response","command":"clear_queue","success":true,"data":{"steering":[],"followUp":[]}}
{"id":"5","type":"response","command":"abort","success":true}"#,
        );
        assert_eq!(results(&out.events).len(), 1);
        assert!(!sess.running);
        // A settle that comes after ends nothing more.
        assert!(
            results(&sess.line(r#"{"type":"agent_settled","aborted":true}"#).events).is_empty()
        );
    }

    #[test]
    fn a_send_whose_write_failed_is_taken_back() {
        let mut sess = ready();
        sess.send(vec![text_block("lost")]);
        sess.unsend();
        assert!(!sess.running && sess.echoes.is_empty() && sess.pending.is_empty());
        // Mid-run, the run goes on.
        sess.send(vec![text_block("a")]);
        sess.line(r#"{"type":"agent_start"}"#);
        sess.send(vec![text_block("b")]);
        sess.unsend();
        assert!(sess.running && sess.echoes.len() == 1);
    }

    #[test]
    fn an_exited_process_takes_nothing_more() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.exited();
        assert!(sess.start_timed_out("").is_empty(), "the exit said it already");
        let out = sess.send(vec![text_block("x")]);
        assert!(out.writes.is_empty() && results(&out.events)[0].is_error);
    }

    #[test]
    fn stop_while_idle_does_nothing_and_drops_what_waited() {
        let mut sess = ready();
        assert_eq!(sess.interrupt(), Out::default());
        let mut starting = Sess::new(&config(PermissionMode::FullAccess));
        starting.open();
        starting.send(vec![text_block("early")]);
        let out = starting.interrupt();
        assert!(out.writes.is_empty() && results(&out.events)[0].is_error);
        assert!(starting.queued.is_empty());
    }

    #[test]
    fn sends_in_other_modes_are_refused_never_run_as_full_access() {
        for mode in [
            PermissionMode::Auto,
            PermissionMode::Ask,
            PermissionMode::Plan,
            PermissionMode::AcceptEdits,
        ] {
            let mut sess = ready();
            sess.mode = Some(mode);
            let out = sess.send(vec![text_block("x")]);
            assert!(out.writes.is_empty(), "{mode:?}");
            assert_eq!(failures(&out.events), [FULL_ACCESS_ONLY]);
            assert!(results(&out.events)[0].is_error);
        }
    }

    #[test]
    fn a_resumed_session_must_be_the_same_one() {
        let mut cfg = config(PermissionMode::FullAccess);
        cfg.resume = Some("s-1".into());
        let mut sess = Sess::new(&cfg);
        sess.open();
        sess.send(vec![text_block("go on")]);
        let out = sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-other","sessionFile":"/s.jsonl"}}"#);
        assert!(sess.failed.as_deref().unwrap().contains("not s-1"));
        assert!(out.kill, "its process holds the wrong session");
        assert!(matches!(&out.events[0], Event::Stderr { .. }));
        assert!(results(&out.events)[0].is_error, "the waiting send fails, visibly");
        let again = sess.send(vec![text_block("retry")]);
        assert!(again.writes.is_empty() && results(&again.events)[0].is_error);

        // The same id: ready, and it says so at once (its file exists).
        let mut sess = Sess::new(&cfg);
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/s.jsonl"}}"#);
        let out = sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true}"#);
        assert!(sess.ready);
        assert!(
            matches!(&out.events[0], Event::SessionInfo { session_id, .. } if session_id == "s-1")
        );
    }

    #[test]
    fn a_model_that_went_away_fails_sends_until_another_works() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/s.jsonl"}}"#);
        sess.line(r#"{"id":"2","type":"response","command":"set_model","success":false,"error":"Model not found: openrouter/org/model:free"}"#);
        let out = sess.send(vec![text_block("x")]);
        assert!(failures(&out.events)[0].starts_with("Pi couldn't use openrouter/org/model:free"));
        let out = sess.set_model("openai-codex/gpt-6-luna");
        assert_eq!(out.writes[0].get("modelId").and_then(Value::as_str), Some("gpt-6-luna"));
        sess.line(r#"{"id":"3","type":"response","command":"set_model","success":true}"#);
        assert!(sess.ready && sess.failed.is_none());
        assert_eq!(sess.send(vec![text_block("x")]).writes.len(), 1);
    }

    #[test]
    fn a_start_that_never_answers_fails_visibly() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.send(vec![text_block("x")]);
        sess.start_timer = "start:t1:new".into();
        // An earlier start's timer, firing late, leaves this one alone.
        assert!(sess.start_timed_out("start:t1:old").is_empty());
        let events = sess.start_timed_out("start:t1:new");
        assert!(results(&events)[0].is_error);
        let mut started = ready();
        started.start_timer = "start:t1:new".into();
        assert!(started.start_timed_out("start:t1:new").is_empty(), "a started one is left alone");
    }

    #[test]
    fn a_failed_request_ends_the_turn_with_its_error() {
        let mut sess = ready();
        sess.send(vec![text_block("x")]);
        let out = feed(
            &mut sess,
            r#"{"type":"agent_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"timestamp":1}}
{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"429 rate limited","timestamp":1}}
{"type":"agent_settled","aborted":false}"#,
        );
        let done = results(&out.events);
        assert_eq!((done[0].is_error, done[0].result.as_deref()), (true, Some("429 rate limited")));
    }

    #[test]
    fn pi_tools_take_the_shared_names() {
        let (name, input) = tool("read", &parse(r#"{"path":"/a","offset":2}"#));
        assert_eq!(
            (name.as_str(), input.to_string()),
            ("Read", r#"{"file_path":"/a","offset":2}"#.into())
        );
        assert_eq!(tool("mcp__hal__hal", &Value::Null).0, "mcp__hal__hal");
    }

    #[test]
    fn sessions_round_trip_through_storage() {
        let mut all = BTreeMap::new();
        all.insert("t1".to_owned(), ready());
        save_all(&all);
        save_offset("t1", 42);
        let back = load_all();
        assert_eq!(back["t1"].offset, 42);
        assert_eq!(back["t1"].session_id.as_deref(), Some("s-1"));
        clear_offset("t1");
        assert_eq!(load_all()["t1"].offset, 0);
    }
}
