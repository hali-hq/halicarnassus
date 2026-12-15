//! One thread's agent: what we know about its `pi --mode rpc` process, and
//! how its records turn into the app's events. Nothing here does I/O: each
//! step returns the events to emit and the records to write ([`Out`]), so
//! the plugin carries them out and tests read them.
//!
//! - **Start and switches:** `get_state` (its session id and file), then
//!   `set_model` with the exact back end and id, then the chosen effort
//!   (`set_thinking_level`), then `get_state` again to confirm both. Sends
//!   wait until the chain answers; a model that fails blocks them, visibly,
//!   until another works. A model change mid-run takes the same path.
//! - **Turns:** every send is a `prompt` with `streamingBehavior: "steer"`.
//!   The app's turn starts with the first one and ends once, at
//!   `agent_settled`; `agent_end`, `turn_end` and `abort`'s answer never end
//!   it. A prompt Pi handled without a run, or refused, ends it at once.
//! - **Stop:** `clear_queue`, then `abort`. Messages Pi drops unread say so.
//! - **Usage:** one `Usage` per request (each assistant message, a tool's
//!   own model work, a compaction's summary), and `TurnUsage` just before
//!   the turn's `Result`, with what Pi says each model cost.
//! - **Compaction:** `/compact` runs Pi's `compact` (after the run, if one
//!   is going). `Compacted` comes from `compaction_end` only, on success.
//! - **Dialogs** an extension opens are answered as cancelled.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    PermissionMode,
    agent::{
        self, BlockKind, ContentBlock, ContextCategory, ContextKind, ContextUsage, Delta, Event,
        ModelUsage, RequestUsage, TokenCounts,
    },
    json::{Persist, Value},
    persist,
};

/// Why a send in another mode is refused.
pub const FULL_ACCESS_ONLY: &str = "Pi runs only in Full access: Pi has no permission prompts. \
Pick Full access in the composer's mode menu, then send again.";

/// How a failed model switch starts: a switch that works again clears it.
const MODEL_FAILED: &str = "Pi couldn't use";
/// Why an ended process takes nothing more.
const EXITED: &str = "Pi exited.";
/// Request purposes that hold sends back until they answer.
const SWITCHING: [&str; 3] = ["model", "effort", "confirm"];
/// Our extension's command that forks a new session through an entry.
const FORK_COMMAND: &str = "hal-fork";
/// The status our extension sets to the leaf entry after a run or compaction.
const CHECKPOINT_STATUS: &str = "hal.checkpoint";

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
    /// This start's (or switch's) timeout timer: an earlier one that fires
    /// late is ignored.
    pub start_timer: String,
    /// The effort the thread chose (`None`: Pi's default).
    pub effort: Option<String>,
    /// Pi's thinking level when it started: what `None` goes back to.
    pub default_effort: Option<String>,
    /// The model that answered last (`<back end>/<id>`), for usage that
    /// doesn't say.
    pub last_model: Option<String>,
    /// What this turn used so far, per model.
    pub turn_usage: Vec<ModelUsage>,
    /// A `/compact` that waits for the run to end: its instructions.
    pub compact_queued: Option<String>,
    /// The context's size after the last compaction, until Pi knows better.
    pub post_compact: Option<u64>,
    /// A fork from a point: the entry it goes through, until Pi forked.
    pub fork_at: Option<String>,
    /// The session Pi opened before forking from a point (a moved thread's
    /// copy, say): ours, so the import list leaves it out.
    pub fork_origin: Option<String>,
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
    start_timer,
    effort,
    default_effort,
    last_model,
    turn_usage,
    compact_queued,
    post_compact,
    fork_at,
    fork_origin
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
pub fn content_text(content: Option<&Value>) -> String {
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

/// `/compact`, with or without instructions: the instructions.
pub fn compact_command(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/compact")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn count(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(u64::from_json).unwrap_or_default()
}

/// Pi's `usage`: its tokens, whether the cache writes came unsplit, and what
/// Pi says it cost. `cacheWrite1h` is the part of `cacheWrite` kept an hour.
pub fn usage_of(usage: &Value) -> (TokenCounts, bool, f64) {
    let written = count(usage, "cacheWrite");
    let hour = usage.get("cacheWrite1h").and_then(u64::from_json);
    let tokens = TokenCounts {
        input: count(usage, "input"),
        output: count(usage, "output"),
        cache_read: count(usage, "cacheRead"),
        written_5m: written.saturating_sub(hour.unwrap_or_default()),
        written_1h: hour.unwrap_or_default().min(written),
    };
    let cost = usage.get("cost").and_then(|c| c.get("total")).and_then(Value::as_f64);
    (tokens, hour.is_none() && written > 0, cost.unwrap_or_default())
}

fn add_tokens(sum: &mut TokenCounts, more: &TokenCounts) {
    sum.input += more.input;
    sum.output += more.output;
    sum.cache_read += more.cache_read;
    sum.written_5m += more.written_5m;
    sum.written_1h += more.written_1h;
}

/// `get_session_stats`'s `contextUsage` as the meter shows it. Tokens are
/// `null` just after a compaction: `estimate` (its size after) stands in.
pub fn context_of(stats: &Value, estimate: Option<u64>) -> Option<ContextUsage> {
    let usage = stats.get("contextUsage")?;
    let window = usage.get("contextWindow").and_then(u64::from_json).filter(|w| *w > 0)?;
    let used = usage.get("tokens").and_then(u64::from_json).or(estimate)?.min(window);
    let slice = |id: &str, name: &str, tokens, kind| ContextCategory {
        id: id.into(),
        name: name.into(),
        tokens,
        kind,
    };
    Some(ContextUsage {
        categories: vec![
            slice("messages", "Conversation", used, ContextKind::Used),
            slice("free_space", "Free space", window - used, ContextKind::Free),
        ],
        message_parts: Vec::new(),
        total_tokens: used,
        max_tokens: window,
        auto_compact_at: None,
    })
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
            effort: config.effort.clone(),
            mode: Some(config.permission_mode),
            // A fork opens a new session: its id is Pi's to choose.
            resume: config
                .resume
                .clone()
                .filter(|_| !config.fork_session && config.resume_at.is_none()),
            fork_at: config.resume_at.clone().filter(|_| config.resume.is_some()),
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

    /// The Pi sessions this agent has used: the one it runs, and the one it
    /// forked from a point (a moved thread's copy, say). Not the session it
    /// resumes or forks before Pi opens it: an imported one stays importable.
    pub fn ours(&self) -> [Option<String>; 2] {
        [self.session_id.clone(), self.fork_origin.clone()]
    }

    /// Ask for the session's state, then set its model and effort. A fork
    /// from a point forks first, before anything can write to the original.
    pub fn open(&mut self) -> Out {
        let mut out = Out::default();
        if self.fork_at.is_some() {
            // `/hal-fork` must be there: Pi gives an unknown command to the
            // model, which would answer it in the original session.
            out.writes.push(self.request("commands", object([("type", string("get_commands"))])));
            return out;
        }
        out.writes.push(self.request("state", object([("type", string("get_state"))])));
        out.writes.extend(self.switch());
        out
    }

    /// The first step of a switch: the model if the thread names one, else
    /// the effort if it chose one. Sends wait until the chain answers.
    fn switch(&mut self) -> Option<Value> {
        let write = match self.model.clone().as_deref().and_then(split_model) {
            Some((backend, id)) => {
                let fields = object([
                    ("type", string("set_model")),
                    ("provider", string(backend)),
                    ("modelId", string(id)),
                ]);
                self.request("model", fields)
            }
            None => self.effort_request()?,
        };
        self.ready = false;
        Some(write)
    }

    /// Set the chosen effort, or Pi's default for none.
    fn effort_request(&mut self) -> Option<Value> {
        let level = self.effort.clone().or_else(|| self.default_effort.clone())?;
        let fields = object([("type", string("set_thinking_level")), ("level", string(&level))]);
        Some(self.request("effort", fields))
    }

    /// After the effort: ask what Pi runs now, before any send.
    fn confirm(&mut self) -> Out {
        let write = self.request("confirm", object([("type", string("get_state"))]));
        Out { events: Vec::new(), writes: vec![write], kill: false }
    }

    /// The app's `SetModel`, mid-run too: Pi takes it for its next request.
    pub fn set_model(&mut self, model: &str) -> Out {
        self.model = Some(model.to_owned()).filter(|m| m != "default");
        Out { events: Vec::new(), writes: self.switch().into_iter().collect(), kill: false }
    }

    /// The app's `SetEffort` (`None`: Pi's default).
    pub fn set_effort(&mut self, effort: Option<String>) -> Out {
        self.effort = effort;
        // A switch on its way applies it when its model answers.
        if self.failed.is_some() || self.pending.values().any(|p| p == "model") {
            return Out::default();
        }
        let Some(write) = self.effort_request() else { return Out::default() };
        self.ready = false;
        Out { events: Vec::new(), writes: vec![write], kill: false }
    }

    /// Whether a switch waits for an answer.
    pub fn switching(&self) -> bool {
        self.pending.values().any(|p| SWITCHING.contains(&p.as_str()))
    }

    /// The app's `ContextUsage`: ask Pi how full the window is.
    pub fn context(&mut self) -> Out {
        let gone = self.failed.as_deref().is_some_and(|f| !f.starts_with(MODEL_FAILED));
        if gone || self.session_id.is_none() {
            return Out::default();
        }
        let write = self.request("stats", object([("type", string("get_session_stats"))]));
        Out { events: Vec::new(), writes: vec![write], kill: false }
    }

    /// The thread's message: refused, queued until ready, or sent.
    pub fn send(&mut self, content: Vec<Value>) -> Out {
        if self.mode != Some(PermissionMode::FullAccess) {
            return Out {
                events: self.failed_turn(FULL_ACCESS_ONLY),
                writes: Vec::new(),
                kill: false,
            };
        }
        if let Some(why) = self.failed.clone() {
            return Out { events: self.failed_turn(&why), writes: Vec::new(), kill: false };
        }
        // Pi refuses prompts while it compacts: they wait for its answer.
        if !self.ready || self.pending.values().any(|p| p == "compact") {
            self.queued.push(content);
            return Out::default();
        }
        let (text, images) = prompt_parts(&content);
        if let Some(instructions) = compact_command(&text).filter(|_| images.is_empty()) {
            let instructions = instructions.to_owned();
            if self.active {
                // Pi's compact would abort the run: it goes once the run ends.
                self.compact_queued = Some(instructions);
                return Out::default();
            }
            return self.compact(&instructions);
        }
        self.prompt(&content)
    }

    /// Run Pi's `compact`: a turn of its own, ended by its answer.
    fn compact(&mut self, instructions: &str) -> Out {
        let mut fields = object([("type", string("compact"))]);
        if !instructions.is_empty()
            && let Value::Object(map) = &mut fields
        {
            map.insert("customInstructions".into(), string(instructions));
        }
        let write = self.request("compact", fields);
        self.running = true;
        Out { events: Vec::new(), writes: vec![write], kill: false }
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
        self.failed.get_or_insert_with(|| EXITED.to_owned());
    }

    /// Stop: drop the unread queue, then abort the run.
    pub fn interrupt(&mut self) -> Out {
        if self.running {
            let clear = self.request("clear", object([("type", string("clear_queue"))]));
            let abort = self.request("abort", object([("type", string("abort"))]));
            // Held back (a switch or a /compact on its way): Pi never saw them.
            let held = std::mem::take(&mut self.queued).into_iter().map(|c| prompt_parts(&c).0);
            let events = self
                .compact_queued
                .take()
                .map(|_| "/compact".to_owned())
                .into_iter()
                .chain(held)
                .map(|text| Event::CommandFailed {
                    command: "send".into(),
                    error: format!("Stopped before Pi read this message: {text}"),
                });
            return Out {
                events: events.into_iter().collect(),
                writes: vec![clear, abort],
                kill: false,
            };
        }
        if !self.queued.is_empty() {
            self.queued.clear();
            return Out::default().event(interrupted());
        }
        self.compact_queued = None;
        Out::default()
    }

    /// It can't take messages: say why, and end what waited. A run Pi has
    /// going ends on its own, at `agent_settled`.
    pub fn fail(&mut self, why: &str) -> Vec<Event> {
        self.failed = Some(why.to_owned());
        self.ready = false;
        let mut events = vec![Event::Stderr { line: why.to_owned() }];
        if self.active {
            if !std::mem::take(&mut self.queued).is_empty() {
                events.push(Event::CommandFailed { command: "send".into(), error: why.to_owned() });
            }
        } else if !self.queued.is_empty() || self.running {
            self.queued.clear();
            self.running = false;
            events.extend(self.failed_turn(why));
        }
        events
    }

    /// A model (or effort) switch failed: say so at once, and refuse sends
    /// until another model works. Nothing waiting runs on the old model.
    fn model_failed(&mut self, error: &str) -> Vec<Event> {
        let model = self.model.clone().unwrap_or_else(|| "the model".into());
        let why = format!(
            "{MODEL_FAILED} {model}: {error}. Pick another model, or check Settings › \
             Providers › Pi."
        );
        let mut events: Vec<Event> =
            self.fail(&why).into_iter().filter(|e| !matches!(e, Event::Stderr { .. })).collect();
        // Said once: as the error of a turn it ended, else on its own.
        if !events.iter().any(|e| matches!(e, Event::Result(_) | Event::CommandFailed { .. })) {
            events.push(Event::CommandFailed { command: "set_model".into(), error: why });
        }
        events
    }

    /// Timer `token` fired: if it's this start's or switch's and it hasn't
    /// answered, it took too long. A start that hangs is ended (`kill`); a
    /// switch that hangs blocks sends until another model works.
    pub fn start_timed_out(&mut self, token: &str) -> Out {
        if token != self.start_timer || self.ready || self.failed.is_some() {
            return Out::default();
        }
        if self.session_id.is_none() {
            let events = self.fail("Pi didn't answer within 30 seconds of starting.");
            return Out { events, writes: Vec::new(), kill: true };
        }
        if !self.switching() {
            return Out::default();
        }
        // Its late answers mean nothing now: the next switch decides.
        self.pending.retain(|_, p| !SWITCHING.contains(&p.as_str()));
        Out {
            events: self.model_failed("Pi didn't answer within 30 seconds"),
            writes: Vec::new(),
            kill: false,
        }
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
                if self.fork_at.is_some() && path == format!("command:{FORK_COMMAND}") {
                    let why = format!(
                        "Pi couldn't fork the conversation from that point: {error}. Fork from \
                         another message, or start a new thread."
                    );
                    return Out { events: self.fail(&why), writes: Vec::new(), kill: true };
                }
                Out::default().event(Event::CommandFailed {
                    command: "extension".into(),
                    error: format!("{path}: {error}"),
                })
            }
            "agent_start" => {
                // A run Pi starts on its own (a steer that came as the last
                // one settled) is a turn too.
                self.active = true;
                self.running = true;
                Out::default()
            }
            "compaction_end" => self.compaction_end(&record),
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
            "model" | "confirm" if !ok => Out {
                events: self.model_failed(error.trim_end_matches('.')),
                writes: Vec::new(),
                kill: false,
            },
            "model" => {
                // A model that works again takes messages again.
                if self.failed.as_deref().is_some_and(|f| f.starts_with(MODEL_FAILED)) {
                    self.failed = None;
                }
                // `set_model` resets the effort: set it again, then confirm.
                match self.effort_request() {
                    Some(write) => Out { events: Vec::new(), writes: vec![write], kill: false },
                    None => self.confirm(),
                }
            }
            "effort" => {
                let mut out = self.confirm();
                if !ok {
                    out.events.push(Event::CommandFailed { command: "set_effort".into(), error });
                }
                out
            }
            "confirm" => self.confirmed(data),
            "stats" if ok => {
                let usage = data.get("contextUsage").unwrap_or(&Value::Null);
                if usage.get("tokens").and_then(u64::from_json).is_some() {
                    self.post_compact = None;
                }
                let events = context_of(data, self.post_compact).map(Event::ContextUsage);
                Out { events: events.into_iter().collect(), writes: Vec::new(), kill: false }
            }
            "compact" => self.compact_answer(ok, &error),
            "commands" => self.fork_command(data),
            "fork" => self.forked(ok, &error),
            "origin" => {
                self.fork_origin = text_of(data, "sessionId").map(str::to_owned);
                Out::default()
            }
            "prompt" => self.prompt_answer(id, ok, &error, data),
            "clear" => self.dropped(data),
            // Pi hadn't started the run: nothing will settle it.
            "abort" if self.running && !self.active => {
                self.running = false;
                self.echoes.clear();
                let mut events = self.turn_usage();
                events.push(interrupted());
                Out { events, writes: Vec::new(), kill: false }
            }
            _ => Out::default(),
        }
    }

    /// Pi's commands came: fork through the entry, if `/hal-fork` is there.
    fn fork_command(&mut self, data: &Value) -> Out {
        let commands = data.get("commands").and_then(Value::as_array).into_iter().flatten();
        let listed = commands.into_iter().any(|c| text_of(c, "name") == Some(FORK_COMMAND));
        let Some(entry) = self.fork_at.clone().filter(|_| listed) else {
            let why = "Pi's hal extension didn't load, so the conversation can't be forked from \
                       that point. Fork the whole conversation, or start a new thread.";
            return Out { events: self.fail(why), writes: Vec::new(), kill: true };
        };
        let fields = object([
            ("type", string("prompt")),
            ("message", string(&format!("/{FORK_COMMAND} {entry}"))),
        ]);
        let origin = self.request("origin", object([("type", string("get_state"))]));
        Out { events: Vec::new(), writes: vec![origin, self.request("fork", fields)], kill: false }
    }

    /// `/hal-fork` ran: Pi runs the new session now (unless it failed, as
    /// its `extension_error` said already).
    fn forked(&mut self, ok: bool, error: &str) -> Out {
        if self.failed.is_some() {
            return Out::default();
        }
        if !ok {
            let why = format!("Pi couldn't fork the conversation from that point: {error}");
            return Out { events: self.fail(&why), writes: Vec::new(), kill: true };
        }
        self.fork_at = None;
        self.open()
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
        self.default_effort = text_of(data, "thinkingLevel").map(str::to_owned);
        self.check_ready()
    }

    /// `get_state` after a switch: Pi runs the model we asked for, at the
    /// effort we asked for or the nearest it offers.
    fn confirmed(&mut self, data: &Value) -> Out {
        if self.switching() {
            // A later switch is on its way: its own confirmation decides.
            return Out::default();
        }
        let model = data.get("model").unwrap_or(&Value::Null);
        let running = match (text_of(model, "provider"), text_of(model, "id")) {
            (Some(backend), Some(id)) => format!("{backend}/{id}"),
            _ => "no model".into(),
        };
        if let Some(wanted) = self.model.clone()
            && running != wanted
        {
            let events = self.model_failed(&format!("Pi runs {running} instead"));
            return Out { events, writes: Vec::new(), kill: false };
        }
        let mut out = self.check_ready();
        let level = text_of(data, "thinkingLevel").unwrap_or("off");
        if let Some(wanted) = self.effort.as_deref()
            && wanted != level
        {
            out.events.insert(
                0,
                Event::CommandFailed {
                    command: "set_effort".into(),
                    error: format!(
                        "{running} doesn't offer {wanted} effort: Pi runs it at {level}."
                    ),
                },
            );
        }
        out
    }

    /// `compact`'s answer ends its turn. `compaction_end` said how it went.
    fn compact_answer(&mut self, ok: bool, error: &str) -> Out {
        let mut events = Vec::new();
        if std::mem::take(&mut self.running) {
            events = if ok {
                let mut events = self.turn_usage();
                events.push(Event::Result(agent::TurnResult {
                    subtype: "success".into(),
                    ..Default::default()
                }));
                events
            } else {
                self.failed_turn(error)
            };
        }
        // What was sent while it compacted goes now.
        let flushed = self.flush();
        events.extend(flushed.events);
        Out { events, writes: flushed.writes, kill: false }
    }

    /// `compaction_end`: `Compacted` and its usage on success, once; a
    /// failure Pi chose to compact on its own is said. (A `/compact`'s
    /// failure comes with its answer.)
    fn compaction_end(&mut self, record: &Value) -> Out {
        let reason = text_of(record, "reason").unwrap_or_default();
        let Some(result) = record.get("result").filter(|r| r.as_object().is_some()) else {
            let error = text_of(record, "errorMessage").filter(|_| reason != "manual");
            return match error {
                Some(error) => Out::default()
                    .event(Event::CommandFailed { command: "compact".into(), error: error.into() }),
                None => Out::default(),
            };
        };
        let after = result.get("estimatedTokensAfter").and_then(u64::from_json);
        self.post_compact = after;
        let mut out = Out::default().event(Event::Compacted {
            trigger: Some(if reason == "manual" { "manual" } else { "auto" }.into()),
            pre_tokens: result.get("tokensBefore").and_then(u64::from_json),
            post_tokens: after,
        });
        if let Some(usage) = result.get("usage") {
            self.messages += 1;
            let id = format!("pi-compact-{}", self.messages);
            out.events.extend(self.usage(id, None, usage));
        }
        out
    }

    /// One request's usage, counted toward the turn. `model`: the one that
    /// answered, else the last one that did.
    fn usage(&mut self, message_id: String, model: Option<String>, usage: &Value) -> Option<Event> {
        usage.as_object()?;
        if model.is_some() {
            self.last_model.clone_from(&model);
        }
        let name = model.or_else(|| self.last_model.clone()).or_else(|| self.model.clone());
        let (tokens, writes_unsplit, cost) = usage_of(usage);
        let key = name.clone().unwrap_or_default();
        match self.turn_usage.iter_mut().find(|m| m.model == key) {
            Some(sum) => {
                add_tokens(&mut sum.tokens, &tokens);
                sum.cost_usd = Some(sum.cost_usd.unwrap_or_default() + cost);
            }
            None => {
                self.turn_usage.push(ModelUsage { model: key, tokens, cost_usd: Some(cost) });
            }
        }
        Some(Event::Usage(RequestUsage {
            message_id,
            parent_tool_use_id: None,
            model: name,
            tokens,
            writes_unsplit,
        }))
    }

    /// What the turn used, once, for just before its `Result`. A turn that
    /// used nothing still names its model, at no cost.
    fn turn_usage(&mut self) -> Vec<Event> {
        let mut models = std::mem::take(&mut self.turn_usage);
        if models.is_empty()
            && let Some(model) = self.model.clone().or_else(|| self.last_model.clone())
        {
            models.push(ModelUsage { model, cost_usd: Some(0.0), ..ModelUsage::default() });
        }
        if models.is_empty() { Vec::new() } else { vec![Event::TurnUsage { models }] }
    }

    /// A turn that can't run, or failed before Pi ran it: it ends with
    /// the error as its result (said once).
    fn failed_turn(&mut self, error: &str) -> Vec<Event> {
        let mut events = self.turn_usage();
        events.push(Event::Result(agent::TurnResult {
            is_error: true,
            subtype: "error".into(),
            result: Some(error.to_owned()),
            ..Default::default()
        }));
        events
    }

    /// Ready once `get_state` and `set_model` answered; then what waited goes.
    fn check_ready(&mut self) -> Out {
        if self.failed.is_some() || self.session_id.is_none() || self.switching() {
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
                state: object([
                    ("cwd", string(&self.cwd)),
                    ("session_file", string(&file)),
                    ("session_id", string(&id)),
                ]),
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
        if !std::mem::take(&mut self.running) {
            // The turn ended already (it settled as this came): say why only.
            return match ok {
                true => Out::default(),
                false => Out::default().event(Event::CommandFailed {
                    command: "send".into(),
                    error: error.to_owned(),
                }),
            };
        }
        if !ok {
            return Out { events: self.failed_turn(error), writes: Vec::new(), kill: false };
        }
        // An extension command or input handler took it: no run.
        let mut events = self.turn_usage();
        events.push(Event::Result(agent::TurnResult {
            subtype: "success".into(),
            ..Default::default()
        }));
        Out { events, writes: Vec::new(), kill: false }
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
            // The leaf after a run or a compaction: a fork from the turn's end
            // (or before the next message) goes through it. It names no
            // message: it's never right after an echo.
            "setStatus" if text_of(record, "statusKey") == Some(CHECKPOINT_STATUS) => {
                match text_of(record, "statusText").filter(|t| !t.is_empty()) {
                    Some(leaf) => {
                        Out::default().event(Event::Checkpoint { id: leaf.to_owned(), user: true })
                    }
                    None => Out::default(),
                }
            }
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
        match text_of(message, "role") {
            Some("assistant") => {}
            // A tool's own model work.
            Some("toolResult") => {
                let call = text_of(message, "toolCallId").unwrap_or_default();
                let usage = message.get("usage").unwrap_or(&Value::Null);
                let id = format!("pi-tool-{call}");
                return Out {
                    events: self.usage(id, None, usage).into_iter().collect(),
                    ..Out::default()
                };
            }
            _ => return Out::default(),
        }
        // One that didn't stream (a retry's error, say) still gets its own id.
        let message_id = self.stream.take().map_or_else(
            || {
                self.messages += 1;
                let stamp = message.get("timestamp").and_then(Value::as_f64).unwrap_or_default();
                format!("pi-{stamp:.0}-{}", self.messages)
            },
            |s| s.message_id,
        );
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
        let model = match (text_of(message, "provider"), text_of(message, "model")) {
            (Some(backend), Some(id)) => Some(format!("{backend}/{id}")),
            _ => None,
        };
        let usage = message.get("usage").unwrap_or(&Value::Null);
        let usage = self.usage(message_id.clone(), model, usage);
        let mut out = Out::default().event(Event::Assistant {
            message_id,
            parent_tool_use_id: None,
            blocks,
            cache: None,
        });
        out.events.extend(usage);
        out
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
        // A send Pi hasn't answered yet starts a run of its own.
        let pending = &self.pending;
        self.echoes.retain(|(id, _)| pending.contains_key(id));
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
        let mut out = Out { events: self.turn_usage(), ..Out::default() };
        out.events.push(Event::Result(result));
        // A `/compact` sent during the run goes now, as a turn of its own.
        if let Some(instructions) = self.compact_queued.take()
            && aborted != Some(true)
        {
            let compact = self.compact(&instructions);
            out.writes.extend(compact.writes);
        }
        out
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

    /// `get_state`'s answer to request `id`: Pi runs `model` at `level`.
    fn state(id: u64, model: &str, level: &str) -> String {
        let (backend, model) = split_model(model).unwrap();
        format!(
            r#"{{"id":"{id}","type":"response","command":"get_state","success":true,"data":{{"sessionId":"s-1","sessionFile":"/sessions/s-1.jsonl","model":{{"provider":"{backend}","id":"{model}"}},"thinkingLevel":"{level}"}}}}"#
        )
    }

    /// A session whose start has answered, as in the fixture (ids 1 to 3).
    fn ready() -> Sess {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/sessions/s-1.jsonl"}}"#);
        sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true,"data":{}}"#);
        assert!(!sess.ready, "not before Pi confirms it");
        sess.line(&state(3, "openrouter/org/model:free", "medium"));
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

    /// What the turns that ended said: each error, once.
    fn errors(events: &[Event]) -> Vec<String> {
        results(events).iter().filter(|r| r.is_error).filter_map(|r| r.result.clone()).collect()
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
        assert_eq!(out.writes[0].to_string(), r#"{"id":"3","type":"get_state"}"#, "it confirms");
        let out = sess.line(&state(3, "openrouter/org/model:free", "medium"));
        assert_eq!(
            out.writes[0].to_string(),
            r#"{"id":"4","images":[{"data":"AAAA","mimeType":"image/png","type":"image"}],"message":"look","streamingBehavior":"steer","type":"prompt"}"#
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
                "usage",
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
                "usage",
                "turn_usage",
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
        let Event::Usage(usage) = &out.events[9] else { panic!() };
        assert_eq!(usage.model.as_deref(), Some("example-backend/example-small"));
        assert_eq!(
            usage.tokens,
            TokenCounts {
                input: 120,
                output: 20,
                cache_read: 1000,
                written_5m: 100,
                written_1h: 200
            }
        );
        assert!(!usage.writes_unsplit, "Pi split the writes");
        let Event::Usage(second) = &out.events[20] else { panic!() };
        assert!(second.writes_unsplit && second.tokens.written_5m == 40, "no split: all in 5m");
        let Event::TurnUsage { models } = &out.events[21] else { panic!() };
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].tokens.input, 130);
        assert!((models[0].cost_usd.unwrap() - 0.0064).abs() < 1e-9);
        let Event::ToolResults { results: tools, .. } = &out.events[10] else { panic!() };
        assert_eq!((tools.len(), tools[0].content.as_str()), (1, "a.txt\n"), "not the nested one");
        let Event::SessionState { state } = &out.events[3] else { panic!() };
        assert_eq!(
            state.to_string(),
            r#"{"cwd":"/work/example-app","session_file":"/sessions/s-1.jsonl","session_id":"s-1"}"#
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
            r#"{"id":"5","type":"response","command":"prompt","success":true,"data":{"disposition":"queued"}}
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
        let out = sess.line(r#"{"id":"4","type":"response","command":"prompt","success":false,"error":"No API key"}"#);
        assert_eq!(errors(&out.events), ["No API key"]);
        assert!(failures(&out.events).is_empty(), "said once, as the turn's error");
        assert!(!sess.running);

        sess.send(vec![text_block("y")]);
        sess.line(r#"{"type":"agent_start"}"#);
        sess.send(vec![text_block("z")]);
        let out = sess.line(
            r#"{"id":"6","type":"response","command":"prompt","success":false,"error":"busy"}"#,
        );
        assert_eq!(failures(&out.events), ["busy"]);
        assert!(results(&out.events).is_empty() && sess.running, "the run goes on");
    }

    #[test]
    fn a_prompt_pi_handles_itself_ends_the_turn() {
        let mut sess = ready();
        sess.send(vec![text_block("/ext-command")]);
        let out = sess.line(r#"{"id":"4","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#);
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
            r#"{"id":"6","type":"response","command":"clear_queue","success":true,"data":{"steering":["unread steer"],"followUp":[]}}
{"id":"7","type":"response","command":"abort","success":true}"#,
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
            r#"{"id":"5","type":"response","command":"clear_queue","success":true,"data":{"steering":[],"followUp":[]}}
{"id":"6","type":"response","command":"abort","success":true}"#,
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
        assert_eq!(sess.start_timed_out(""), Out::default(), "the exit said it already");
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
            assert_eq!(errors(&out.events), [FULL_ACCESS_ONLY]);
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
        sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true}"#);
        let out = sess.line(&state(3, "openrouter/org/model:free", "medium"));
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
        assert!(errors(&out.events)[0].starts_with("Pi couldn't use openrouter/org/model:free"));
        let out = sess.set_model("openai-codex/gpt-6-luna");
        assert_eq!(out.writes[0].get("modelId").and_then(Value::as_str), Some("gpt-6-luna"));
        sess.line(r#"{"id":"3","type":"response","command":"set_model","success":true}"#);
        assert!(!sess.ready && sess.failed.is_none(), "it works again; Pi confirms it next");
        sess.line(&state(4, "openai-codex/gpt-6-luna", "medium"));
        assert!(sess.ready);
        assert_eq!(sess.send(vec![text_block("x")]).writes.len(), 1);
    }

    #[test]
    fn a_start_that_never_answers_fails_visibly() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.send(vec![text_block("x")]);
        sess.start_timer = "start:t1:new".into();
        // An earlier start's timer, firing late, leaves this one alone.
        assert_eq!(sess.start_timed_out("start:t1:old"), Out::default());
        let out = sess.start_timed_out("start:t1:new");
        assert!(results(&out.events)[0].is_error && out.kill);
        let mut started = ready();
        started.start_timer = "start:t1:new".into();
        assert_eq!(
            started.start_timed_out("start:t1:new"),
            Out::default(),
            "a started one is left alone"
        );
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

    fn usages(events: &[Event]) -> Vec<&RequestUsage> {
        events.iter().filter_map(|e| if let Event::Usage(u) = e { Some(u) } else { None }).collect()
    }

    fn kinds_of(writes: &[Value]) -> Vec<String> {
        writes.iter().filter_map(|w| w.get("type")?.as_str().map(str::to_owned)).collect()
    }

    #[test]
    fn a_model_change_mid_run_holds_sends_until_pi_confirms_it() {
        let mut sess = ready();
        sess.send(vec![text_block("work")]);
        sess.line(r#"{"type":"agent_start"}"#);
        let out = sess.set_model("openai-codex/gpt-6-luna");
        assert_eq!(kinds_of(&out.writes), ["set_model"]);
        assert!(!sess.ready && sess.switching());
        // A steer meanwhile waits: it must not reach Pi before the switch.
        assert_eq!(sess.send(vec![text_block("and this")]), Out::default());
        let out = sess.line(r#"{"id":"5","type":"response","command":"set_model","success":true}"#);
        assert_eq!(kinds_of(&out.writes), ["get_state"]);
        let out = sess.line(&state(6, "openai-codex/gpt-6-luna", "medium"));
        assert_eq!(kinds_of(&out.writes), ["prompt"]);
        assert_eq!(out.writes[0].get("streamingBehavior").and_then(Value::as_str), Some("steer"));
        assert!(sess.running, "the run goes on");
    }

    #[test]
    fn a_refused_model_says_so_at_once_and_nothing_runs_on_the_old_one() {
        let mut sess = ready();
        sess.set_model("gone/model");
        sess.send(vec![text_block("waiting")]);
        let out = sess.line(r#"{"id":"4","type":"response","command":"set_model","success":false,"error":"Model not found: gone/model"}"#);
        let said = errors(&out.events);
        assert!(said[0].starts_with("Pi couldn't use gone/model: Model not found"), "{said:?}");
        assert!(failures(&out.events).is_empty(), "the waiting send's turn says it, once");
        assert!(out.writes.is_empty());
        let again = sess.send(vec![text_block("x")]);
        assert!(again.writes.is_empty() && results(&again.events)[0].is_error);
        // Idle and nothing waiting: still said at once.
        let mut idle = ready();
        idle.set_model("gone/model");
        let out = idle.line(r#"{"id":"4","type":"response","command":"set_model","success":false,"error":"No API key for gone/model"}"#);
        assert_eq!(failures(&out.events).len(), 1);
        assert!(results(&out.events).is_empty());
    }

    #[test]
    fn a_switch_that_never_answers_blocks_sends_until_another_model_works() {
        let mut sess = ready();
        sess.set_model("slow/model");
        sess.start_timer = "start:t1:b".into();
        let out = sess.start_timed_out("start:t1:b");
        assert!(!out.kill, "the process stays: another model can still work");
        assert!(failures(&out.events)[0].contains("didn't answer within 30 seconds"));
        assert!(results(&sess.send(vec![text_block("x")]).events)[0].is_error);
        sess.set_model("openai-codex/gpt-6-luna");
        sess.line(r#"{"id":"5","type":"response","command":"set_model","success":true}"#);
        sess.line(&state(6, "openai-codex/gpt-6-luna", "medium"));
        assert!(sess.ready && sess.failed.is_none());
    }

    #[test]
    fn pi_running_another_model_than_asked_blocks_sends() {
        let mut sess = Sess::new(&config(PermissionMode::FullAccess));
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/s.jsonl"}}"#);
        sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true}"#);
        let out = sess.line(&state(3, "other/model", "medium"));
        assert!(failures(&out.events)[0].contains("Pi runs other/model instead"));
        assert!(!sess.ready);
    }

    #[test]
    fn effort_is_set_again_after_the_model_and_a_clamp_is_said() {
        let mut cfg = config(PermissionMode::FullAccess);
        cfg.effort = Some("xhigh".into());
        let mut sess = Sess::new(&cfg);
        sess.open();
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1","sessionFile":"/s.jsonl","thinkingLevel":"medium"}}"#);
        let out = sess.line(r#"{"id":"2","type":"response","command":"set_model","success":true}"#);
        assert_eq!(
            out.writes[0].to_string(),
            r#"{"id":"3","level":"xhigh","type":"set_thinking_level"}"#,
            "set_model reset it: set it again"
        );
        let out = sess
            .line(r#"{"id":"3","type":"response","command":"set_thinking_level","success":true}"#);
        assert_eq!(kinds_of(&out.writes), ["get_state"]);
        let out = sess.line(&state(4, "openrouter/org/model:free", "high"));
        assert_eq!(
            failures(&out.events),
            ["openrouter/org/model:free doesn't offer xhigh effort: Pi runs it at high."]
        );
        assert!(sess.ready, "a clamp doesn't block sends");

        // Back to the default: Pi's level when it started.
        let out = sess.set_effort(None);
        assert_eq!(
            out.writes[0].to_string(),
            r#"{"id":"5","level":"medium","type":"set_thinking_level"}"#
        );
        // Refused: said, and confirmed all the same.
        let out = sess.line(r#"{"id":"5","type":"response","command":"set_thinking_level","success":false,"error":"no"}"#);
        assert_eq!(failures(&out.events), ["no"]);
        assert_eq!(kinds_of(&out.writes), ["get_state"]);
        let out = sess.line(&state(6, "openrouter/org/model:free", "medium"));
        assert!(failures(&out.events).is_empty() && sess.ready, "no clamp to say for the default");
    }

    #[test]
    fn effort_chosen_during_a_switch_waits_for_its_model() {
        let mut sess = ready();
        sess.set_model("openai-codex/gpt-6-luna");
        assert_eq!(sess.set_effort(Some("low".into())), Out::default());
        let out = sess.line(r#"{"id":"4","type":"response","command":"set_model","success":true}"#);
        assert_eq!(out.writes[0].get("level").and_then(Value::as_str), Some("low"));
    }

    #[test]
    fn a_steer_as_the_run_settles_gets_a_turn_of_its_own_with_its_echo() {
        let mut sess = ready();
        sess.send(vec![text_block("first")]);
        feed(
            &mut sess,
            r#"{"id":"4","type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}
{"type":"agent_start"}
{"type":"message_start","message":{"role":"user","content":"first","timestamp":1}}"#,
        );
        sess.send(vec![text_block("late steer")]);
        // The run settles before Pi reads the steer.
        let out = sess.line(r#"{"type":"agent_settled","aborted":false}"#);
        assert_eq!(results(&out.events).len(), 1);
        assert_eq!(sess.echoes.len(), 1, "the unanswered steer keeps its echo");
        let out = feed(
            &mut sess,
            r#"{"id":"5","type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}
{"type":"agent_start"}
{"type":"message_start","message":{"role":"user","content":"late steer (expanded)","timestamp":2}}
{"type":"agent_settled","aborted":false}"#,
        );
        assert!(out.events.contains(&Event::UserEcho { text: "late steer".into() }));
        assert_eq!(results(&out.events).len(), 1, "its own turn ends too");
    }

    #[test]
    fn a_steer_refused_after_the_run_settled_ends_nothing_more() {
        let mut sess = ready();
        sess.send(vec![text_block("first")]);
        sess.line(r#"{"type":"agent_start"}"#);
        sess.send(vec![text_block("late")]);
        sess.line(r#"{"type":"agent_settled","aborted":false}"#);
        let out = sess.line(
            r#"{"id":"5","type":"response","command":"prompt","success":false,"error":"busy"}"#,
        );
        assert_eq!(failures(&out.events), ["busy"]);
        assert!(results(&out.events).is_empty());
    }

    #[test]
    fn a_billed_retry_and_a_tools_own_work_are_each_counted_once() {
        let mut sess = ready();
        sess.send(vec![text_block("x")]);
        let out = feed(
            &mut sess,
            r#"{"type":"agent_start"}
{"type":"message_end","message":{"role":"assistant","content":[],"provider":"b","model":"m","usage":{"input":100,"output":0,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.01}},"stopReason":"error","errorMessage":"529","timestamp":5}}
{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":1,"errorMessage":"529"}
{"type":"message_start","message":{"role":"assistant","content":[],"timestamp":6}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"provider":"b","model":"m","usage":{"input":100,"output":10,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.02}},"stopReason":"stop","timestamp":6}}
{"type":"message_end","message":{"role":"toolResult","toolCallId":"c1","usage":{"input":7,"output":3,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.001}},"content":[]}}
{"type":"agent_settled","aborted":false}"#,
        );
        let ids: Vec<&str> = usages(&out.events).iter().map(|u| u.message_id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids[0] != ids[1] && !ids[0].is_empty(), "the retry's error has its own id");
        assert_eq!(ids[2], "pi-tool-c1");
        assert_eq!(usages(&out.events)[2].model.as_deref(), Some("b/m"), "the last model");
        let turn = out.events.iter().find_map(|e| match e {
            Event::TurnUsage { models } => Some(models.clone()),
            _ => None,
        });
        let turn = turn.unwrap();
        assert_eq!((turn[0].tokens.input, turn[0].tokens.output), (207, 13));
        assert!((turn[0].cost_usd.unwrap() - 0.031).abs() < 1e-9);
        let at = |kind: &str| {
            out.events
                .iter()
                .position(|e| e.to_json().get("type").and_then(Value::as_str) == Some(kind))
        };
        assert_eq!(at("turn_usage").unwrap() + 1, at("result").unwrap(), "right before Result");
        let Some(Event::Result(result)) = out.events.last() else { panic!() };
        assert_eq!(result.cost_usd, None);
    }

    #[test]
    fn compact_runs_pi_compact_and_counts_once_on_success() {
        let mut sess = ready();
        let out = sess.send(vec![text_block("/compact keep the plan")]);
        assert_eq!(
            out.writes[0].to_string(),
            r#"{"customInstructions":"keep the plan","id":"4","type":"compact"}"#
        );
        let out = feed(
            &mut sess,
            r#"{"type":"compaction_start","reason":"manual"}
{"type":"compaction_end","reason":"manual","result":{"summary":"s","tokensBefore":9000,"estimatedTokensAfter":1200,"usage":{"input":9000,"output":300,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.05}}},"aborted":false,"willRetry":false}
{"id":"4","type":"response","command":"compact","success":true,"data":{"tokensBefore":9000,"estimatedTokensAfter":1200}}"#,
        );
        let compacted: Vec<&Event> =
            out.events.iter().filter(|e| matches!(e, Event::Compacted { .. })).collect();
        assert_eq!(
            compacted,
            [&Event::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(9000),
                post_tokens: Some(1200)
            }]
        );
        assert_eq!(usages(&out.events).len(), 1, "the summary's usage");
        assert!(!results(&out.events)[0].is_error && !sess.running);
        // Plain text that starts with it isn't the command.
        assert_eq!(kinds_of(&sess.send(vec![text_block("/compactify")]).writes), ["prompt"]);
    }

    #[test]
    fn a_send_during_compact_waits_for_its_answer() {
        let mut sess = ready();
        sess.send(vec![text_block("/compact")]);
        assert_eq!(sess.send(vec![text_block("next")]), Out::default(), "held");
        let out = feed(
            &mut sess,
            r#"{"type":"compaction_end","reason":"manual","result":{"tokensBefore":9000,"estimatedTokensAfter":1200,"usage":{"input":9000,"output":300,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.05}}},"aborted":false,"willRetry":false}
{"id":"4","type":"response","command":"compact","success":true,"data":{}}"#,
        );
        let done = results(&out.events);
        assert_eq!((done.len(), done[0].is_error), (1, false), "one success for the compaction");
        let usage_at = out.events.iter().position(|e| matches!(e, Event::TurnUsage { .. }));
        assert!(usage_at.is_some(), "its usage stays in its own turn");
        assert_eq!(kinds_of(&out.writes), ["prompt"]);
        assert_eq!(out.writes[0].get("message").and_then(Value::as_str), Some("next"));
        assert!(sess.running && sess.turn_usage.is_empty());
    }

    #[test]
    fn a_turn_that_used_nothing_names_the_chosen_model() {
        let mut sess = ready();
        sess.last_model = Some("openrouter/org/model:free".into());
        sess.set_model("openai-codex/gpt-6-luna");
        sess.line(r#"{"id":"4","type":"response","command":"set_model","success":true}"#);
        sess.line(&state(5, "openai-codex/gpt-6-luna", "medium"));
        sess.mode = Some(PermissionMode::Ask);
        let out = sess.send(vec![text_block("x")]);
        let Some(Event::TurnUsage { models }) = out.events.first() else { panic!() };
        assert_eq!(models[0].model, "openai-codex/gpt-6-luna", "not the one before the switch");
        assert_eq!(models[0].cost_usd, Some(0.0));
    }

    #[test]
    fn stop_drops_what_was_held_back() {
        let mut sess = ready();
        sess.send(vec![text_block("/compact")]);
        sess.send(vec![text_block("held")]);
        let out = sess.interrupt();
        assert_eq!(failures(&out.events), ["Stopped before Pi read this message: held"]);
        assert!(sess.queued.is_empty());
        let out = sess.line(
            r#"{"id":"4","type":"response","command":"compact","success":false,"error":"aborted"}"#,
        );
        assert!(out.writes.is_empty(), "nothing goes to Pi after Stop");
    }

    #[test]
    fn compaction_failures_are_said_once_and_count_nothing() {
        let mut sess = ready();
        sess.send(vec![text_block("/compact")]);
        let out = feed(
            &mut sess,
            r#"{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"errorMessage":"Compaction failed: Nothing to compact"}
{"id":"4","type":"response","command":"compact","success":false,"error":"Nothing to compact"}"#,
        );
        assert_eq!(errors(&out.events), ["Nothing to compact"]);
        assert!(failures(&out.events).is_empty(), "one banner, not two");
        let Some(Event::TurnUsage { models }) =
            out.events.iter().find(|e| matches!(e, Event::TurnUsage { .. }))
        else {
            panic!()
        };
        assert_eq!(
            models[0].model, "openrouter/org/model:free",
            "the model, without the app's prefix"
        );
        assert!(!out.events.iter().any(|e| matches!(e, Event::Compacted { .. })));
        // Pi's own: failure said; success counted as auto.
        let out = sess.line(r#"{"type":"compaction_end","reason":"threshold","aborted":false,"willRetry":false,"errorMessage":"Auto-compaction failed: 500"}"#);
        assert_eq!(failures(&out.events), ["Auto-compaction failed: 500"]);
        let out = sess.line(
            r#"{"type":"compaction_end","reason":"threshold","aborted":true,"willRetry":false}"#,
        );
        assert_eq!(out, Out::default());
        let out = sess.line(r#"{"type":"compaction_end","reason":"overflow","result":{"tokensBefore":5},"aborted":false,"willRetry":true}"#);
        assert!(matches!(&out.events[0], Event::Compacted { trigger: Some(t), .. } if t == "auto"));
    }

    #[test]
    fn compact_during_a_run_goes_once_it_settles() {
        let mut sess = ready();
        sess.send(vec![text_block("work")]);
        sess.line(r#"{"type":"agent_start"}"#);
        assert_eq!(sess.send(vec![text_block("/compact")]), Out::default());
        let out = sess.line(r#"{"type":"agent_settled","aborted":false}"#);
        assert_eq!(results(&out.events).len(), 1);
        assert_eq!(kinds_of(&out.writes), ["compact"]);
        assert!(sess.running, "the compaction is a turn of its own");
        // Stopped instead: it never runs, and says so.
        let mut stopped = ready();
        stopped.send(vec![text_block("work")]);
        stopped.line(r#"{"type":"agent_start"}"#);
        stopped.send(vec![text_block("/compact")]);
        let out = stopped.interrupt();
        assert_eq!(failures(&out.events), ["Stopped before Pi read this message: /compact"]);
        let out = stopped.line(r#"{"type":"agent_settled","aborted":true}"#);
        assert!(out.writes.is_empty());
    }

    #[test]
    fn pi_dying_mid_compaction_counts_nothing_and_takes_nothing_more() {
        let mut sess = ready();
        sess.send(vec![text_block("/compact")]);
        sess.line(r#"{"type":"compaction_start","reason":"manual"}"#);
        sess.exited();
        assert!(sess.context().writes.is_empty(), "nothing to ask");
        let out = sess.send(vec![text_block("x")]);
        assert!(out.writes.is_empty() && results(&out.events)[0].is_error);
    }

    #[test]
    fn the_context_meter_reads_session_stats_and_survives_compaction() {
        let mut sess = ready();
        let out = sess.context();
        assert_eq!(out.writes[0].to_string(), r#"{"id":"4","type":"get_session_stats"}"#);
        let out = sess.line(r#"{"id":"4","type":"response","command":"get_session_stats","success":true,"data":{"cost":9.9,"contextUsage":{"tokens":60000,"contextWindow":200000,"percent":30}}}"#);
        let Event::ContextUsage(usage) = &out.events[0] else { panic!() };
        assert_eq!((usage.total_tokens, usage.max_tokens), (60000, 200000));
        // Just after a compaction Pi doesn't know: its estimate stands in.
        sess.line(r#"{"type":"compaction_end","reason":"threshold","result":{"tokensBefore":60000,"estimatedTokensAfter":8000},"aborted":false,"willRetry":false}"#);
        sess.context();
        let out = sess.line(r#"{"id":"5","type":"response","command":"get_session_stats","success":true,"data":{"contextUsage":{"tokens":null,"contextWindow":200000,"percent":null}}}"#);
        let Event::ContextUsage(usage) = &out.events[0] else { panic!() };
        assert_eq!(usage.total_tokens, 8000);
        assert!(!out.events.contains(&Event::ContextUsageUnsupported));
        // Nothing known: no reading, and the meter isn't turned off.
        sess.post_compact = None;
        sess.context();
        let out = sess.line(r#"{"id":"6","type":"response","command":"get_session_stats","success":true,"data":{"contextUsage":{"tokens":null,"contextWindow":200000}}}"#);
        assert_eq!(out, Out::default());
        sess.context();
        let out = sess.line(r#"{"id":"7","type":"response","command":"get_session_stats","success":true,"data":{}}"#);
        assert_eq!(out, Out::default());
    }

    #[test]
    fn a_fork_takes_the_new_session_pi_opens() {
        let mut cfg = config(PermissionMode::FullAccess);
        cfg.resume = Some("s-1".into());
        cfg.fork_session = true;
        let mut sess = Sess::new(&cfg);
        sess.open();
        let out = sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-2","sessionFile":"/sessions/s-2.jsonl"}}"#);
        assert!(!out.kill && sess.failed.is_none());
        assert_eq!(sess.session_id.as_deref(), Some("s-2"));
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

    fn fork_config(at: &str) -> agent::StartRequest {
        agent::StartRequest {
            resume: Some("s-1".into()),
            fork_session: true,
            resume_at: Some(at.into()),
            ..config(PermissionMode::FullAccess)
        }
    }

    const COMMANDS: &str = r#"{"id":"1","type":"response","command":"get_commands","success":true,"data":{"commands":[{"name":"fix-tests","source":"prompt"},{"name":"hal-fork","source":"extension"}]}}"#;

    /// A fork from a point forks first (so nothing goes to the original),
    /// then starts as usual on the new session, whatever its id.
    #[test]
    fn a_fork_from_a_point_forks_through_the_entry_before_anything_else() {
        let mut sess = Sess::new(&fork_config("e-2"));
        assert_eq!((sess.resume.as_deref(), sess.fork_at.as_deref()), (None, Some("e-2")));
        let out = sess.open();
        assert_eq!(out.writes.len(), 1, "nothing but the check");
        assert_eq!(out.writes[0].to_string(), r#"{"id":"1","type":"get_commands"}"#);
        assert_eq!(sess.send(vec![text_block("go on")]), Out::default(), "waits");
        let out = sess.line(COMMANDS);
        // The session it forks from is noted: the import list leaves it out.
        assert_eq!(out.writes[0].to_string(), r#"{"id":"2","type":"get_state"}"#);
        assert_eq!(
            out.writes[1].to_string(),
            r#"{"id":"3","message":"/hal-fork e-2","type":"prompt"}"#
        );
        sess.line(r#"{"id":"2","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-copy"}}"#);
        assert_eq!(sess.fork_origin.as_deref(), Some("s-copy"));
        let out = sess.line(
            r#"{"id":"3","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
        );
        assert_eq!(sess.fork_at, None);
        assert_eq!(out.writes[0].to_string(), r#"{"id":"4","type":"get_state"}"#);
        assert_eq!(out.writes[1].get("type").and_then(Value::as_str), Some("set_model"));
        sess.line(r#"{"id":"4","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-2","sessionFile":"/sessions/s-2.jsonl"}}"#);
        sess.line(r#"{"id":"5","type":"response","command":"set_model","success":true}"#);
        let out = sess.line(&state(6, "openrouter/org/model:free", "medium"));
        assert!(sess.ready && sess.failed.is_none());
        assert_eq!(sess.session_id.as_deref(), Some("s-2"));
        assert_eq!(out.writes[0].get("message").and_then(Value::as_str), Some("go on"));
    }

    /// Without our command, `/hal-fork` would go to the model in the
    /// original session: the fork fails instead, visibly.
    #[test]
    fn a_fork_from_a_point_without_the_extension_fails_and_ends_pi() {
        let mut sess = Sess::new(&fork_config("e-2"));
        sess.open();
        sess.send(vec![text_block("go on")]);
        let out = sess.line(
            r#"{"id":"1","type":"response","command":"get_commands","success":true,"data":{"commands":[]}}"#,
        );
        assert!(out.kill && out.writes.is_empty());
        assert!(errors(&out.events)[0].contains("hal extension didn't load"), "{:?}", out.events);
    }

    /// An entry Pi doesn't have (stale, or from another session): Pi's error
    /// ends the start, and the message that waited says why.
    #[test]
    fn a_fork_from_an_unknown_entry_fails_visibly() {
        let mut sess = Sess::new(&fork_config("gone"));
        sess.open();
        sess.send(vec![text_block("go on")]);
        sess.line(COMMANDS);
        let out = sess.line(
            r#"{"type":"extension_error","extensionPath":"command:hal-fork","event":"command","error":"Invalid entry ID for forking"}"#,
        );
        assert!(out.kill);
        let said = errors(&out.events);
        assert!(
            said[0].contains("couldn't fork") && said[0].contains("Invalid entry ID"),
            "{said:?}"
        );
        // Pi's answer that follows changes nothing.
        let late = sess.line(
            r#"{"id":"3","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
        );
        assert_eq!(late, Out::default());
        // Another extension's error is only said.
        let mut other = Sess::new(&fork_config("e-2"));
        other.open();
        let out =
            other.line(r#"{"type":"extension_error","extensionPath":"/x.ts","error":"boom"}"#);
        assert!(!out.kill && other.failed.is_none());
    }

    /// An imported thread's start (a fork of Pi's session) doesn't count that
    /// session as ours: the import list keeps showing it, as imported. The
    /// new session Pi makes is ours once Pi names it.
    #[test]
    fn an_imported_session_stays_out_of_ours() {
        let config = agent::StartRequest {
            resume: Some("s-imported".into()),
            fork_session: true,
            ..config(PermissionMode::FullAccess)
        };
        let mut sess = Sess::new(&config);
        sess.open();
        assert_eq!(sess.ours(), [None, None]);
        sess.line(r#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-new","sessionFile":"/s/new.jsonl"}}"#);
        assert_eq!(sess.ours(), [Some("s-new".to_owned()), None]);
    }

    /// Pi refusing the `/hal-fork` prompt itself ends the start too.
    #[test]
    fn a_fork_pi_refuses_fails_visibly() {
        let mut sess = Sess::new(&fork_config("e-2"));
        sess.open();
        sess.send(vec![text_block("go on")]);
        sess.line(COMMANDS);
        let out = sess.line(
            r#"{"id":"3","type":"response","command":"prompt","success":false,"error":"Cannot submit a prompt now"}"#,
        );
        assert!(out.kill && out.writes.is_empty());
        let said = errors(&out.events);
        assert!(said[0].contains("couldn't fork") && said[0].contains("Cannot submit"), "{said:?}");
        assert!(sess.failed.is_some() && !sess.ready);
    }

    /// The extension's leaf after each run (or compaction) is a checkpoint
    /// that names no message; other statuses mean nothing.
    #[test]
    fn the_leaf_after_a_run_is_a_checkpoint() {
        let mut sess = ready();
        let status = |key: &str, text: &str| {
            format!(
                r#"{{"type":"extension_ui_request","id":"u","method":"setStatus","statusKey":"{key}","statusText":"{text}"}}"#
            )
        };
        let out = sess.line(&status("hal.checkpoint", "8cde78cd"));
        assert_eq!(out.events, [Event::Checkpoint { id: "8cde78cd".into(), user: true }]);
        assert!(out.writes.is_empty(), "fire and forget");
        assert_eq!(sess.line(&status("hal.checkpoint", "")), Out::default());
        assert_eq!(sess.line(&status("other", "x")), Out::default());
    }
}
