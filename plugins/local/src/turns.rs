//! One agent: a lean loop over a chat-completions server.
//!
//! A message starts a turn: the system prompt, the conversation so far (read
//! back from the thread's transcript), and the message with the app's state
//! in front go to the model. Its reply streams into the transcript. Tool
//! calls run (reads at once, actions once the user allows them), their
//! results go back, and the model is asked again, until it answers without
//! calling a tool, escalates, or runs out of steps.
//!
//! Everything outside (the server, the app) is behind [`Env`], so tests run
//! whole turns over recorded responses.

use std::collections::BTreeMap;

use hal_sdk::{
    PermissionMode,
    agent::{self, ContentBlock, Event, PermissionRequest, ToolResult, TurnResult},
    http::Sse,
    json::Value,
    persist,
};

use crate::{
    chat::{self, Stream},
    json::{object, string},
    tools::{self, Call, Job},
    transport::Transport,
};

/// Model calls in one turn, at most: a small model that keeps calling tools
/// is lost, not working.
pub const MAX_STEPS: u32 = 8;

/// What a job came to: run already, or running in a process.
pub enum Started {
    Done {
        content: String,
        is_error: bool,
    },
    /// A process under this id; its output is the result.
    Process(String),
}

/// The world outside the loop.
pub trait Env {
    fn emit(&mut self, session: &str, events: &[Event]);
    fn transport(&mut self) -> &mut dyn Transport;
    /// The chat-completions URL.
    fn chat_url(&self) -> String;
    /// Milliseconds since the epoch.
    fn now_ms(&self) -> u64;
    /// The system prompt, and the state to put in front of a question
    /// (`focused`: the thread the user is looking at).
    fn context(&mut self, sess: &Sess, focused: Option<&str>) -> (String, String);
    /// The conversation before this turn, as chat messages.
    fn history(&mut self, sess: &Sess) -> Vec<Value>;
    /// What a call amounts to here (projects and thread ids looked up).
    fn resolve(&mut self, sess: &Sess, call: &Call) -> Result<Job, String>;
    /// Run a job; `key` names it (for its process).
    fn run(&mut self, sess: &Sess, key: &str, job: &Job) -> Started;
    /// Stop a job's process.
    fn kill(&mut self, process: &str);
    /// Hand the conversation to Claude; what to tell the model it came to.
    fn escalate(&mut self, sess: &Sess, reason: &str) -> Result<String, String>;
    /// Whether escalating waits for the user to confirm.
    fn confirm_escalation(&self) -> bool;
    /// A model call couldn't reach the server.
    fn server_lost(&mut self);
}

/// One tool call of the latest reply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub id: String,
    /// The model's name for the tool and its arguments.
    pub name: String,
    pub arguments: String,
    /// `ready`, `asking` (a permission card), `running` (a process) or `done`.
    pub state: String,
    pub process: Option<String>,
    pub result: Option<String>,
    pub is_error: bool,
    /// Its result has gone to the transcript.
    pub reported: bool,
}
persist!(Pending { id, name, arguments, state, process, result, is_error, reported });

/// A turn in progress.
#[derive(Clone, Debug, Default)]
pub struct Turn {
    /// The request's messages, system prompt first.
    pub messages: Vec<Value>,
    pub started_ms: u64,
    pub steps: u32,
    /// The model call in flight (a transport handle).
    pub request: Option<u32>,
    /// The id of the message streaming now.
    pub message_id: String,
    pub calls: Vec<Pending>,
    pub output_tokens: u64,
    /// The reason it was handed over, which ends it.
    pub escalated: Option<String>,
    /// Streaming state, not kept across reloads: a request in flight then
    /// is asked again.
    stream: Option<(Stream, Sse)>,
    error_body: String,
}
persist!(Turn {
    messages,
    started_ms,
    steps,
    request,
    message_id,
    calls,
    output_tokens,
    escalated
});

/// One agent the host asked for.
#[derive(Clone, Debug, Default)]
pub struct Sess {
    /// The thread it runs (its transcript is the conversation).
    pub thread: String,
    /// What the host resumes it by.
    pub session_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<PermissionMode>,
    /// The thread's environment (`HAL_SOCKET`, `HAL_THREAD`, …), for the
    /// `hal` commands its jobs run.
    pub env: BTreeMap<String, String>,
    /// Added to the system prompt.
    pub instructions: Option<String>,
    /// The plugin that started the thread: it handles escalations itself.
    pub parent_plugin: Option<String>,
    /// Tools (model names) the user allowed for the rest of the session.
    pub allowed: Vec<String>,
    pub turn: Option<Turn>,
    /// Messages that came while a turn ran: they join it at its next step.
    pub queued: Vec<String>,
    pub next_message: u64,
}
persist!(Sess {
    thread,
    session_id,
    cwd,
    model,
    effort,
    mode,
    env,
    instructions,
    parent_plugin,
    allowed,
    turn,
    queued,
    next_message
});

fn message(role: &str, content: &str) -> Value {
    object([("role", string(role)), ("content", string(content))])
}

impl Sess {
    /// The model to ask: the session's, else `default`.
    pub fn model_or<'a>(&'a self, default: &'a str) -> &'a str {
        self.model.as_deref().filter(|m| !m.is_empty() && *m != "default").unwrap_or(default)
    }

    fn mode(&self) -> PermissionMode {
        self.mode.unwrap_or(PermissionMode::Ask)
    }

    /// A user message.
    pub fn send(&mut self, env: &mut dyn Env, id: &str, text: String, default_model: &str) {
        if self.turn.is_some() {
            self.queued.push(text);
            return;
        }
        self.start_turn(env, id, text, default_model);
    }

    fn start_turn(&mut self, env: &mut dyn Env, id: &str, text: String, default_model: &str) {
        let (focused, text) = crate::prompt::focused_thread(&text);
        let (system, state) = env.context(self, focused.as_deref());
        let mut messages = vec![message("system", &system)];
        messages.extend(env.history(self));
        messages.push(message("user", &crate::prompt::question(&state, &text)));
        self.turn = Some(Turn { messages, started_ms: env.now_ms(), ..Turn::default() });
        env.emit(
            id,
            &[Event::SessionInfo {
                session_id: self.session_id.clone(),
                cwd: Some(self.cwd.clone()),
                model: Some(self.model_or(default_model).to_owned()),
                permission_mode: self.mode,
                skills: Vec::new(),
            }],
        );
        self.ask_model(env, id, default_model);
    }

    /// Send the conversation to the model.
    fn ask_model(&mut self, env: &mut dyn Env, id: &str, default_model: &str) {
        let model = self.model_or(default_model).to_owned();
        let effort = self.effort.clone();
        self.next_message += 1;
        let message_id = format!("{}-{}", self.session_id, self.next_message);
        let Some(turn) = &mut self.turn else { return };
        // Messages sent meanwhile join here, before the model's next step.
        for text in self.queued.drain(..) {
            turn.messages.push(message("user", &text));
        }
        turn.steps += 1;
        if turn.steps > MAX_STEPS {
            let text = format!(
                "I stopped after {MAX_STEPS} steps without an answer. Try asking more narrowly, \
                 or hand it to Claude."
            );
            return self.end(env, id, Some(text), false);
        }
        let body =
            chat::request_body(&model, &turn.messages, &tools::definitions(), effort.as_deref());
        let url = env.chat_url();
        match env.transport().start(&url, Some(&body), &format!("chat:{id}")) {
            Ok(handle) => {
                turn.request = Some(handle);
                turn.message_id = message_id.clone();
                turn.stream = Some((Stream::new(message_id), Sse::default()));
                turn.error_body.clear();
            }
            Err(err) => self.end(env, id, Some(format!("Couldn't reach the model: {err}")), true),
        }
    }

    /// News on the model call `handle`.
    pub fn on_response(&mut self, env: &mut dyn Env, id: &str, handle: u32, default_model: &str) {
        let Some(turn) = &mut self.turn else { return };
        if turn.request != Some(handle) {
            return;
        }
        let Some(poll) = env.transport().poll(handle) else {
            // Gone: the app restarted under it. Ask again (this counts as a
            // step, so it can't go round for ever).
            turn.request = None;
            return self.ask_model(env, id, default_model);
        };
        let (stream, sse) = turn
            .stream
            .get_or_insert_with(|| (Stream::new(turn.message_id.clone()), Sse::default()));
        let mut events = Vec::new();
        if poll.status.is_some_and(|s| s >= 400) {
            turn.error_body.push_str(&String::from_utf8_lossy(&poll.body));
        } else {
            for event in sse.feed(&poll.body) {
                if !event.is_done() {
                    events.extend(stream.feed(&event.data));
                }
            }
        }
        env.emit(id, &events);
        if !poll.done {
            return;
        }
        env.transport().forget(handle);
        turn.request = None;
        if let Some(err) = poll.error {
            // Already in words for the user ("Nothing is listening at …").
            env.server_lost();
            return self.end(env, id, Some(err), true);
        }
        if let Some(status) = poll.status.filter(|s| *s >= 400) {
            let why = hal_sdk::http::status_error(status, &turn.error_body);
            return self.end(env, id, Some(why), true);
        }
        let Some((mut stream, _)) = turn.stream.take() else { return };
        let closing = stream.finish();
        env.emit(id, &closing);
        self.reply(env, id, stream, default_model);
    }

    /// The model's whole reply: show it, then answer it or run its calls.
    fn reply(&mut self, env: &mut dyn Env, id: &str, stream: Stream, default_model: &str) {
        let Some(turn) = &mut self.turn else { return };
        turn.output_tokens += stream.usage.map_or(0, |u| u.completion);
        turn.messages.push(stream.message());
        let mut blocks = Vec::new();
        if !stream.thinking.trim().is_empty() {
            blocks.push(ContentBlock::Thinking { text: stream.thinking.trim().to_owned() });
        }
        if !stream.text.is_empty() {
            blocks.push(ContentBlock::Text { text: stream.text.clone() });
        }
        turn.calls = stream
            .calls
            .iter()
            .map(|c| Pending {
                id: c.id.clone(),
                name: c.name.clone(),
                arguments: c.arguments.clone(),
                state: "ready".into(),
                ..Pending::default()
            })
            .collect();
        let calls = turn.calls.clone();
        for call in &calls {
            let (name, input) = match self.job(env, call) {
                Ok(job) => job.display(),
                Err(_) => (call.name.clone(), Value::parse(&call.arguments).unwrap_or_default()),
            };
            blocks.push(ContentBlock::ToolUse { id: call.id.clone(), name, input });
        }
        env.emit(
            id,
            &[Event::Assistant {
                message_id: stream.message_id.clone(),
                parent_tool_use_id: None,
                blocks,
                cache: None,
            }],
        );
        if calls.is_empty() {
            if !self.queued.is_empty() {
                return self.ask_model(env, id, default_model);
            }
            return self.end(env, id, Some(stream.text), false);
        }
        self.advance(env, id, default_model);
    }

    fn job(&mut self, env: &mut dyn Env, call: &Pending) -> Result<Job, String> {
        let parsed = Call::parse(&call.name, &call.arguments)?;
        env.resolve(self, &parsed)
    }

    /// Start what's ready; once every call is done, report them and go on.
    fn advance(&mut self, env: &mut dyn Env, id: &str, default_model: &str) {
        let Some(turn) = &self.turn else { return };
        let ready: Vec<Pending> =
            turn.calls.iter().filter(|c| c.state == "ready").cloned().collect();
        for call in ready {
            let job = self.job(env, &call);
            let outcome = match job {
                Err(err) => Some(Started::Done { content: err, is_error: true }),
                Ok(Job::Escalate { reason }) => self.escalate(env, id, &call, &reason),
                Ok(job) if job.acts() => self.act(env, id, &call, &job),
                Ok(job) => Some(env.run(self, &call.id, &job)),
            };
            if let Some(outcome) = outcome {
                self.settle(&call.id, outcome);
            }
        }
        self.report(env, id);
        let Some(turn) = &mut self.turn else { return };
        if turn.calls.iter().any(|c| c.state != "done") {
            return;
        }
        for call in &turn.calls {
            let mut fields = message("tool", call.result.as_deref().unwrap_or_default());
            if let Value::Object(map) = &mut fields {
                map.insert("tool_call_id".into(), string(&call.id));
            }
            turn.messages.push(fields);
        }
        turn.calls.clear();
        match turn.escalated.clone() {
            Some(reason) => {
                let text = match &self.parent_plugin {
                    Some(_) => format!("Handed to Claude: {reason}"),
                    None => format!("Handed this to Claude in a new thread: {reason}"),
                };
                self.next_message += 1;
                let message_id = format!("{}-{}", self.session_id, self.next_message);
                env.emit(
                    id,
                    &[Event::Assistant {
                        message_id,
                        parent_tool_use_id: None,
                        blocks: vec![ContentBlock::Text { text: text.clone() }],
                        cache: None,
                    }],
                );
                self.end(env, id, Some(text), false);
            }
            None => self.ask_model(env, id, default_model),
        }
    }

    /// `escalate`: left to the plugin that started the thread, else hand
    /// over now, or once the user confirms.
    fn escalate(
        &mut self,
        env: &mut dyn Env,
        id: &str,
        call: &Pending,
        reason: &str,
    ) -> Option<Started> {
        if let Some(turn) = &mut self.turn {
            turn.escalated = Some(reason.to_owned());
        }
        if let Some(plugin) = &self.parent_plugin {
            return Some(Started::Done {
                content: format!("Handed to {plugin}, which asks Claude."),
                is_error: false,
            });
        }
        if env.confirm_escalation() && !self.allowed.iter().any(|t| t == tools::ESCALATE) {
            self.ask(env, id, call, Some(format!("Ask Claude: {reason}")));
            return None;
        }
        Some(self.hand_over(env, reason))
    }

    fn hand_over(&mut self, env: &mut dyn Env, reason: &str) -> Started {
        match env.escalate(self, reason) {
            Ok(content) => Started::Done { content, is_error: false },
            Err(err) => {
                if let Some(turn) = &mut self.turn {
                    turn.escalated = None;
                }
                Started::Done { content: format!("Couldn't hand it over: {err}"), is_error: true }
            }
        }
    }

    /// An action: run it if the mode or an earlier "always" allows, else ask.
    fn act(&mut self, env: &mut dyn Env, id: &str, call: &Pending, job: &Job) -> Option<Started> {
        match self.mode() {
            PermissionMode::FullAccess => Some(env.run(self, &call.id, job)),
            PermissionMode::Plan => Some(Started::Done {
                content: "Plan mode is on: nothing may change. Say what you'd do instead.".into(),
                is_error: true,
            }),
            _ if self.allowed.contains(&call.name) => Some(env.run(self, &call.id, job)),
            _ => {
                self.ask(env, id, call, None);
                None
            }
        }
    }

    fn ask(&mut self, env: &mut dyn Env, id: &str, call: &Pending, description: Option<String>) {
        let (tool_name, input) = match self.job(env, call) {
            Ok(job) => job.display(),
            Err(_) => (call.name.clone(), Value::Null),
        };
        if let Some(turn) = &mut self.turn
            && let Some(pending) = turn.calls.iter_mut().find(|c| c.id == call.id)
        {
            pending.state = "asking".into();
        }
        let request = PermissionRequest {
            request_id: call.id.clone(),
            tool_name,
            input,
            description,
            tool_use_id: Some(call.id.clone()),
            suggestions: vec![object([("tool", string(&call.name))])],
        };
        env.emit(id, &[Event::PermissionRequest(request)]);
    }

    fn settle(&mut self, call_id: &str, outcome: Started) {
        let Some(turn) = &mut self.turn else { return };
        let Some(call) = turn.calls.iter_mut().find(|c| c.id == call_id) else { return };
        match outcome {
            Started::Done { content, is_error } => {
                call.state = "done".into();
                call.result = Some(content);
                call.is_error = is_error;
            }
            Started::Process(process) => {
                call.state = "running".into();
                call.process = Some(process);
            }
        }
    }

    /// Results not yet in the transcript.
    fn report(&mut self, env: &mut dyn Env, id: &str) {
        let Some(turn) = &mut self.turn else { return };
        let results: Vec<ToolResult> = turn
            .calls
            .iter_mut()
            .filter(|c| c.state == "done" && !c.reported)
            .map(|c| {
                c.reported = true;
                ToolResult {
                    tool_use_id: c.id.clone(),
                    content: c.result.clone().unwrap_or_default(),
                    is_error: c.is_error,
                }
            })
            .collect();
        if !results.is_empty() {
            env.emit(id, &[Event::ToolResults { parent_tool_use_id: None, results }]);
        }
    }

    /// The user answered a permission card.
    pub fn answer(
        &mut self,
        env: &mut dyn Env,
        id: &str,
        request: &PermissionRequest,
        allow: bool,
        remember: bool,
        default_model: &str,
    ) -> Result<(), String> {
        let call = self
            .turn
            .as_ref()
            .and_then(|t| {
                t.calls.iter().find(|c| c.id == request.request_id && c.state == "asking")
            })
            .cloned()
            .ok_or("That request has been answered.")?;
        let outcome = if !allow {
            if let Some(turn) = &mut self.turn
                && call.name == tools::ESCALATE
            {
                turn.escalated = None;
            }
            Started::Done {
                content: "The user said no. Don't try it again; answer as best you can.".into(),
                is_error: true,
            }
        } else {
            if remember && !self.allowed.contains(&call.name) {
                self.allowed.push(call.name.clone());
            }
            match self.job(env, &call) {
                Ok(Job::Escalate { reason }) => self.hand_over(env, &reason),
                Ok(job) => env.run(self, &call.id, &job),
                Err(err) => Started::Done { content: err, is_error: true },
            }
        };
        self.settle(&call.id, outcome);
        self.advance(env, id, default_model);
        Ok(())
    }

    /// A job's process ended with `output`.
    pub fn process_done(
        &mut self,
        env: &mut dyn Env,
        id: &str,
        process: &str,
        content: String,
        is_error: bool,
        default_model: &str,
    ) {
        let Some(turn) = &self.turn else { return };
        let Some(call) = turn.calls.iter().find(|c| c.process.as_deref() == Some(process)) else {
            return;
        };
        let call_id = call.id.clone();
        self.settle(&call_id, Started::Done { content, is_error });
        self.advance(env, id, default_model);
    }

    /// Stop the turn: the model call, running jobs, cards waiting.
    pub fn interrupt(&mut self, env: &mut dyn Env, id: &str) {
        let Some(turn) = self.turn.take() else { return };
        if let Some(handle) = turn.request {
            env.transport().forget(handle);
        }
        let mut events = Vec::new();
        for call in &turn.calls {
            if let Some(process) = &call.process {
                env.kill(process);
            }
            if call.state == "asking" {
                events.push(Event::PermissionWithdrawn { request_id: call.id.clone() });
            }
        }
        self.queued.clear();
        events.push(Event::Result(TurnResult {
            is_error: true,
            subtype: "error_during_execution".into(),
            duration_ms: Some(env.now_ms().saturating_sub(turn.started_ms)),
            output_tokens: Some(turn.output_tokens),
            ..TurnResult::default()
        }));
        env.emit(id, &events);
    }

    /// End the turn with `text` (the answer, or what went wrong).
    fn end(&mut self, env: &mut dyn Env, id: &str, text: Option<String>, is_error: bool) {
        let Some(turn) = self.turn.take() else { return };
        let mut events = Vec::new();
        if is_error && let Some(error) = &text {
            events.push(Event::CommandFailed { command: "send".into(), error: error.clone() });
        }
        events.push(Event::Result(TurnResult {
            is_error,
            subtype: if is_error { "error" } else { "success" }.into(),
            result: text,
            cost_usd: None,
            duration_ms: Some(env.now_ms().saturating_sub(turn.started_ms)),
            output_tokens: Some(turn.output_tokens),
        }));
        env.emit(id, &events);
    }

    /// After a reload: the model call in flight lost its streaming state,
    /// so ask again.
    pub fn resume(&mut self, env: &mut dyn Env, id: &str, default_model: &str) {
        let Some(turn) = &mut self.turn else { return };
        if let Some(handle) = turn.request.take() {
            env.transport().forget(handle);
            turn.steps = turn.steps.saturating_sub(1);
            self.ask_model(env, id, default_model);
        }
    }

    /// What the user said in this conversation so far, as sent (the state
    /// left out), lower-cased: to tell a project they named from one the
    /// model picked.
    pub fn said(&self) -> String {
        let Some(turn) = &self.turn else { return String::new() };
        let mut said = String::new();
        for m in &turn.messages {
            if m.get("role").and_then(Value::as_str) != Some("user") {
                continue;
            }
            let text = m.get("content").and_then(Value::as_str).unwrap_or_default();
            let text = text.split_once(crate::prompt::LABEL).map_or(text, |(_, rest)| rest);
            said.push_str(&text.to_lowercase());
            said.push('\n');
        }
        said
    }

    /// Calls running in processes, by process id.
    pub fn processes(&self) -> Vec<String> {
        self.turn
            .iter()
            .flat_map(|t| t.calls.iter())
            .filter(|c| c.state == "running")
            .filter_map(|c| c.process.clone())
            .collect()
    }
}

/// What the host's start request says about the thread, for a new [`Sess`].
pub fn new_session(
    session: &str,
    config: &agent::StartRequest,
    parent_plugin: Option<String>,
) -> Sess {
    let session_id = match (&config.resume, config.fork_session) {
        (Some(resume), false) => resume.clone(),
        _ => format!("local-{session}"),
    };
    Sess {
        thread: config.hal.thread.clone(),
        session_id,
        cwd: config.cwd.clone(),
        model: config.model.clone(),
        effort: config.effort.clone(),
        mode: Some(config.permission_mode),
        env: config.env.clone(),
        instructions: config.append_system_prompt.as_deref().map(own_instructions),
        parent_plugin,
        ..Sess::default()
    }
}

/// The host's appended prompt without its first paragraph about the app,
/// which is written for Claude Code (its `hal` tool) and costs a small model
/// time for nothing.
fn own_instructions(prompt: &str) -> String {
    prompt
        .split("\n\n")
        .filter(|p| !p.starts_with("You are running inside Halicarnassus"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Recording, Replay};

    #[derive(Default)]
    struct Fake {
        transport: Replay,
        events: Vec<Event>,
        confirm: bool,
        escalations: Vec<String>,
        ran: Vec<Job>,
        /// Jobs run in a process instead of at once.
        processes: bool,
        lost: bool,
    }

    impl Env for Fake {
        fn emit(&mut self, _session: &str, events: &[Event]) {
            self.events.extend(events.iter().cloned());
        }
        fn transport(&mut self) -> &mut dyn Transport {
            &mut self.transport
        }
        fn chat_url(&self) -> String {
            "http://localhost:11434/v1/chat/completions".into()
        }
        fn now_ms(&self) -> u64 {
            1000
        }
        fn context(&mut self, _sess: &Sess, focused: Option<&str>) -> (String, String) {
            ("SYSTEM".into(), format!("<context>focused={focused:?}</context>"))
        }
        fn history(&mut self, _sess: &Sess) -> Vec<Value> {
            vec![message("user", "earlier"), message("assistant", "reply")]
        }
        fn resolve(&mut self, _sess: &Sess, call: &Call) -> Result<Job, String> {
            Ok(match call.clone() {
                Call::ReadFile { path, offset } => Job::Read { path, offset },
                Call::CreateTask { title, description, .. } => {
                    Job::CreateTask { dir: "/p".into(), title, description }
                }
                Call::Escalate { reason } => Job::Escalate { reason },
                other => return Err(format!("not in tests: {other:?}")),
            })
        }
        fn run(&mut self, _sess: &Sess, key: &str, job: &Job) -> Started {
            self.ran.push(job.clone());
            if self.processes {
                Started::Process(format!("p-{key}"))
            } else {
                Started::Done { content: "1  # Halicarnassus".into(), is_error: false }
            }
        }
        fn kill(&mut self, _process: &str) {}
        fn escalate(&mut self, _sess: &Sess, reason: &str) -> Result<String, String> {
            self.escalations.push(reason.to_owned());
            Ok("Started Claude thread t2.".into())
        }
        fn confirm_escalation(&self) -> bool {
            self.confirm
        }
        fn server_lost(&mut self) {
            self.lost = true;
        }
    }

    const MODEL: &str = "qwen3.5:4b";

    fn sess() -> Sess {
        Sess {
            thread: "t1".into(),
            session_id: "s".into(),
            cwd: "/p".into(),
            mode: Some(PermissionMode::Ask),
            ..Sess::default()
        }
    }

    /// Answer every model call that's waiting, until none is.
    fn pump(sess: &mut Sess, env: &mut Fake) {
        while let Some(handle) = sess.turn.as_ref().and_then(|t| t.request) {
            sess.on_response(env, "a", handle, MODEL);
        }
    }

    fn result(env: &Fake) -> Option<&TurnResult> {
        env.events.iter().rev().find_map(|e| match e {
            Event::Result(r) => Some(r),
            _ => None,
        })
    }

    #[test]
    fn a_plain_answer_ends_the_turn() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/text.sse"))]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "<focused-thread id=\"f1\" />\nSay hello".into(), MODEL);
        pump(&mut s, &mut env);
        assert!(s.turn.is_none());
        let result = result(&env).unwrap();
        assert!(!result.is_error);
        assert_eq!(result.result.as_deref(), Some("Hello, there you are."));
        // The request: system, history, then the question with the state.
        let (url, body) = &env.transport.sent[0];
        assert!(url.ends_with("/chat/completions"));
        let messages = body.as_ref().unwrap().get("messages").unwrap().as_array().unwrap();
        assert_eq!(messages.len(), 4);
        let last = messages[3].get("content").and_then(Value::as_str).unwrap();
        assert_eq!(
            last,
            "<context>focused=Some(\"f1\")</context>\n\nThe user's message (reply to this \
             one):\nSay hello"
        );
        assert!(matches!(env.events[0], Event::SessionInfo { .. }));
    }

    #[test]
    fn a_read_runs_and_the_model_is_asked_again() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/tool.sse")),
                Recording::ok(include_str!("../tests/recorded/tool-result.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "What does README.md say first?".into(), MODEL);
        pump(&mut s, &mut env);
        assert_eq!(env.ran.len(), 1);
        assert!(env.events.iter().any(|e| matches!(e, Event::ToolResults { .. })));
        let shown = env.events.iter().find_map(|e| match e {
            Event::Assistant { blocks, .. } => blocks.iter().find_map(|b| match b {
                ContentBlock::ToolUse { name, .. } => Some(name.clone()),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(shown.as_deref(), Some("Read"));
        // The second request carries the call and its result.
        let body = env.transport.sent[1].1.as_ref().unwrap();
        let messages = body.get("messages").unwrap().as_array().unwrap();
        let roles: Vec<&str> =
            messages.iter().filter_map(|m| m.get("role").and_then(Value::as_str)).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user", "assistant", "tool"]);
        assert!(result(&env).unwrap().result.as_deref().unwrap().contains("Halicarnassus"));
    }

    #[test]
    fn escalating_hands_over_and_ends() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "Refactor the sidebar".into(), MODEL);
        pump(&mut s, &mut env);
        assert_eq!(env.escalations.len(), 1);
        assert_eq!(env.transport.sent.len(), 1, "no second model call");
        let result = result(&env).unwrap();
        assert!(result.result.as_deref().unwrap().starts_with("Handed this to Claude"));
    }

    #[test]
    fn escalating_can_wait_for_the_user() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            confirm: true,
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "Refactor the sidebar".into(), MODEL);
        pump(&mut s, &mut env);
        let Some(Event::PermissionRequest(request)) =
            env.events.iter().find(|e| matches!(e, Event::PermissionRequest(_))).cloned()
        else {
            panic!("no card: {:?}", env.events);
        };
        assert_eq!(request.tool_name, "escalate");
        assert!(env.escalations.is_empty());
        s.answer(&mut env, "a", &request, true, false, MODEL).unwrap();
        assert_eq!(env.escalations.len(), 1);
        assert!(s.turn.is_none());
        assert!(s.answer(&mut env, "a", &request, true, false, MODEL).is_err());
    }

    #[test]
    fn a_thread_a_plugin_started_leaves_escalating_to_it() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            ..Fake::default()
        };
        let mut s = Sess { parent_plugin: Some("hal.mini-agent".into()), ..sess() };
        s.send(&mut env, "a", "Refactor the sidebar".into(), MODEL);
        pump(&mut s, &mut env);
        assert!(env.escalations.is_empty());
        assert!(result(&env).unwrap().result.as_deref().unwrap().starts_with("Handed to Claude"));
    }

    #[test]
    fn actions_ask_and_a_no_goes_back_to_the_model() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_task","arguments":"{\"project\":\"p\",\"title\":\"Docs\"}"}}]},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(call),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            processes: true,
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "File a task".into(), MODEL);
        pump(&mut s, &mut env);
        let request = env
            .events
            .iter()
            .find_map(|e| match e {
                Event::PermissionRequest(r) => Some(r.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(request.tool_name, "Bash");
        assert!(env.ran.is_empty());
        s.answer(&mut env, "a", &request, false, false, MODEL).unwrap();
        pump(&mut s, &mut env);
        assert!(env.ran.is_empty());
        assert!(!result(&env).unwrap().is_error);
    }

    #[test]
    fn allowed_actions_run_in_a_process() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_task","arguments":"{\"project\":\"p\",\"title\":\"Docs\"}"}}]},"finish_reason":"tool_calls"}]}

"#;
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(call),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            processes: true,
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "File a task".into(), MODEL);
        pump(&mut s, &mut env);
        let request = env
            .events
            .iter()
            .find_map(|e| match e {
                Event::PermissionRequest(r) => Some(r.clone()),
                _ => None,
            })
            .unwrap();
        s.answer(&mut env, "a", &request, true, true, MODEL).unwrap();
        assert_eq!(s.processes(), ["p-c1"]);
        assert_eq!(s.allowed, ["create_task"]);
        s.process_done(&mut env, "a", "p-c1", "T-ab12".into(), false, MODEL);
        pump(&mut s, &mut env);
        assert!(s.turn.is_none());
        assert!(!result(&env).unwrap().is_error);
    }

    #[test]
    fn server_errors_end_the_turn() {
        let body = include_str!("../tests/recorded/err-model.txt").lines().next().unwrap();
        let mut env = Fake {
            transport: Replay::new([Recording { status: 404, body: body.into(), error: None }]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into(), MODEL);
        pump(&mut s, &mut env);
        let result = result(&env).unwrap();
        assert!(result.is_error);
        assert_eq!(result.result.as_deref(), Some("HTTP 404: model 'nope:1b' not found"));
    }

    #[test]
    fn a_server_that_isnt_there_says_so() {
        let mut env = Fake {
            transport: Replay::new([Recording {
                status: 0,
                body: String::new(),
                error: Some("Connection refused".into()),
            }]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into(), MODEL);
        pump(&mut s, &mut env);
        let result = result(&env).unwrap();
        assert_eq!(result.result.as_deref(), Some("Connection refused"));
        assert!(env.lost);
    }

    #[test]
    fn messages_during_a_turn_join_its_next_step() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "one".into(), MODEL);
        s.send(&mut env, "a", "two".into(), MODEL);
        pump(&mut s, &mut env);
        assert_eq!(env.transport.sent.len(), 2);
        let body = env.transport.sent[1].1.as_ref().unwrap();
        let messages = body.get("messages").unwrap().as_array().unwrap();
        assert_eq!(
            messages.last().and_then(|m| m.get("content")).and_then(Value::as_str),
            Some("two")
        );
        assert!(s.turn.is_none());
    }

    #[test]
    fn interrupting_withdraws_cards() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_task","arguments":"{\"title\":\"Docs\"}"}}]}}]}

"#;
        let mut env = Fake { transport: Replay::new([Recording::ok(call)]), ..Fake::default() };
        let mut s = sess();
        s.send(&mut env, "a", "File a task".into(), MODEL);
        pump(&mut s, &mut env);
        s.interrupt(&mut env, "a");
        assert!(env.events.iter().any(|e| matches!(e, Event::PermissionWithdrawn { .. })));
        assert_eq!(result(&env).unwrap().subtype, "error_during_execution");
    }

    #[test]
    fn sessions_survive_a_reload() {
        let mut s = sess();
        s.turn = Some(Turn { steps: 2, request: Some(7), ..Turn::default() });
        let saved = hal_sdk::json::Persist::to_json(&s);
        let back = <Sess as hal_sdk::json::Persist>::from_json(&saved).unwrap();
        assert_eq!(back.turn.as_ref().map(|t| (t.steps, t.request)), Some((2, Some(7))));
    }

    #[test]
    fn the_apps_paragraph_for_claude_is_left_out() {
        let prompt = "You are running inside Halicarnassus 0.1 …\n\nBe a mini-agent.";
        assert_eq!(own_instructions(prompt), "Be a mini-agent.");
    }
}
