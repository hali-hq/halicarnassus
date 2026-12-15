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
    persist, persist_enum,
};

use crate::{
    chat::{self, Stream},
    json::{object, string},
    rules::{self, Verdict},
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
    /// Hand the conversation to the configured non-local model.
    fn escalate(&mut self, sess: &Sess, reason: &str) -> Result<String, String>;
    /// What the model hand-overs go to is called, for what the user reads
    /// ("Handed to Codex: …").
    fn hand_over_name(&self) -> String;
    /// Whether escalating waits for the user to confirm.
    fn confirm_escalation(&self) -> bool;
    /// A model call couldn't reach the server.
    fn server_lost(&mut self);
    /// The model for a thread that names none.
    fn default_model(&self) -> String;
    /// The plugin that asked to handle this thread's escalations itself
    /// (`hal call local escalate-to-parent`), if it's the one that started it.
    fn escalation_owner(&self, sess: &Sess) -> Option<String>;
    /// The user's home folder, for `~` in path rules.
    fn home_dir(&self) -> String;
    /// The app's project folders: reads in them (and in the thread's own
    /// folder) need no asking.
    fn known_folders(&self) -> Vec<String>;
    /// A plugin's full id from what `hal call` was given (`github-pr`), as rules
    /// name plugins by it.
    fn plugin_id(&self, name: &str) -> Option<String>;
}

/// Where a tool call is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallState {
    /// Not started.
    #[default]
    Ready,
    /// Waiting on a permission card.
    Asking,
    /// Running in a process.
    Running,
    /// Its result is in.
    Done,
}
persist_enum!(CallState { Ready, Asking, Running, Done });

/// One tool call of the latest reply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub id: String,
    /// The model's name for the tool and its arguments.
    pub name: String,
    pub arguments: String,
    pub state: CallState,
    pub process: Option<String>,
    pub result: Option<String>,
    pub is_error: bool,
    /// Its result has gone to the transcript.
    pub reported: bool,
    /// The user allowed it on a card.
    pub approved: bool,
}
persist!(Pending { id, name, arguments, state, process, result, is_error, reported, approved });

/// What a request used, in the agent protocol's terms. The server's prefix
/// cache costs nothing to write: only reads count.
fn request_tokens(usage: chat::Usage) -> agent::TokenCounts {
    agent::TokenCounts {
        input: usage.prompt.saturating_sub(usage.cached),
        output: usage.completion,
        cache_read: usage.cached,
        ..Default::default()
    }
}

/// A turn's usage, all on the one model, for before its result: none if
/// no request reported any. Local models cost nothing we know of.
fn turn_usage(turn: &Turn, model: String) -> Option<Event> {
    (turn.tokens != agent::TokenCounts::default()).then(|| Event::TurnUsage {
        models: vec![agent::ModelUsage { model, tokens: turn.tokens, cost_usd: None }],
    })
}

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
    /// What its requests used, together.
    pub tokens: agent::TokenCounts,
    /// The reason it was handed over, which ends it.
    pub escalated: Option<String>,
    /// Handed to the plugin that started the thread, not to a new thread.
    pub to_parent: bool,
    /// Every call made this turn: (tool, its arguments as JSON), to catch a
    /// small model going round in circles.
    pub tried: Vec<(String, String)>,
    /// Calls it repeated, which weren't run again.
    pub repeats: u32,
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
    tokens,
    escalated,
    to_parent,
    tried,
    repeats
});

/// Repeated calls a turn may make before it ends: a small model that calls
/// the same thing again is stuck (it reads the same file eight times, or
/// files the task its rules refused seven times).
pub const MAX_REPEATS: u32 = 2;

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
    /// The plugin that started the thread, if one did.
    pub parent_plugin: Option<String>,
    /// The thread's folder as it really is, when it's a link: learned from
    /// a read or search, so path rules are read from it too before the next.
    pub real_cwd: Option<String>,
    /// The thread's permission rules (its own and those it inherits): see
    /// [`rules`].
    pub rules: agent::Rules,
    /// Tools (model names) the user allowed for the rest of the session.
    pub allowed: Vec<String>,
    pub turn: Option<Turn>,
    /// Messages that came while a turn ran: they join it at its next step.
    pub queued: Vec<String>,
    pub next_message: u64,
    /// Its project's extra folders: inside, as its own folder is.
    pub dirs: Vec<String>,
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
    real_cwd,
    rules,
    allowed,
    turn,
    queued,
    next_message,
    dirs
});

fn message(role: &str, content: &str) -> Value {
    object([("role", string(role)), ("content", string(content))])
}

impl Sess {
    /// The model to ask: the session's, else the default.
    fn model(&self, env: &dyn Env) -> String {
        match self.model.as_deref().filter(|m| !m.is_empty() && *m != "default") {
            Some(model) => model.to_owned(),
            None => env.default_model(),
        }
    }

    fn mode(&self) -> PermissionMode {
        self.mode.unwrap_or(PermissionMode::Ask)
    }

    /// A user message. One sent while a turn runs joins it at its next
    /// step; the host shows each in the transcript when the loop echoes it
    /// (`ProviderInfo::echoes`), where the model read it.
    pub fn send(&mut self, env: &mut dyn Env, id: &str, text: String) {
        if self.turn.is_some() {
            self.queued.push(text);
            return;
        }
        self.start_turn(env, id, text);
    }

    fn start_turn(&mut self, env: &mut dyn Env, id: &str, text: String) {
        let (focused, question) = crate::prompt::focused_thread(&text);
        let echo = Event::UserEcho { text };
        let text = question;
        let (system, state) = env.context(self, focused.as_deref());
        let mut messages = vec![message("system", &system)];
        messages.extend(env.history(self));
        messages.push(message("user", &crate::prompt::question(&state, &text)));
        self.turn = Some(Turn { messages, started_ms: env.now_ms(), ..Turn::default() });
        env.emit(
            id,
            &[
                Event::SessionInfo {
                    session_id: self.session_id.clone(),
                    cwd: Some(self.cwd.clone()),
                    model: Some(self.model(env)),
                    permission_mode: self.mode,
                    skills: Vec::new(),
                },
                echo,
            ],
        );
        self.ask_model(env, id);
    }

    /// Send the conversation to the model.
    fn ask_model(&mut self, env: &mut dyn Env, id: &str) {
        let model = self.model(env);
        let effort = self.effort.clone();
        self.next_message += 1;
        let message_id = format!("{}-{}", self.session_id, self.next_message);
        let Some(turn) = &mut self.turn else { return };
        // Before taking in messages sent meanwhile: at the limit they start
        // the next turn instead (`end`), rather than being read and dropped.
        turn.steps += 1;
        if turn.steps > MAX_STEPS {
            let text = format!(
                "I stopped after {MAX_STEPS} steps without an answer. Try asking more narrowly, \
                 or hand it to {}.",
                env.hand_over_name()
            );
            return self.end(env, id, Some(text), false);
        }
        // Messages sent meanwhile join here, before the model's next step.
        let mut echoes = Vec::with_capacity(self.queued.len());
        for text in self.queued.drain(..) {
            turn.messages.push(message("user", &text));
            echoes.push(Event::UserEcho { text });
        }
        env.emit(id, &echoes);
        let body =
            chat::request_body(&model, &turn.messages, &tools::definitions(), effort.as_deref());
        let url = env.chat_url();
        match env.transport().start(&url, Some(&body), &format!("chat:{id}")) {
            Ok(handle) => {
                turn.request = Some(handle);
                turn.message_id.clone_from(&message_id);
                turn.stream = Some((Stream::new(message_id), Sse::default()));
                turn.error_body.clear();
            }
            Err(err) => self.end(env, id, Some(format!("Couldn't reach the model: {err}")), true),
        }
    }

    /// News on the model call `handle`. Returns whether anything that's
    /// saved changed: not while the reply streams (the stream isn't saved),
    /// which can be every frame.
    pub fn on_response(&mut self, env: &mut dyn Env, id: &str, handle: u32) -> bool {
        let Some(turn) = &mut self.turn else { return false };
        if turn.request != Some(handle) {
            return false;
        }
        let Some(poll) = env.transport().poll(handle) else {
            // Gone: the app restarted under it. Ask again (this counts as a
            // step, so it can't go round for ever).
            turn.request = None;
            self.ask_model(env, id);
            return true;
        };
        let (stream, sse) = turn
            .stream
            .get_or_insert_with(|| (Stream::new(turn.message_id.clone()), Sse::default()));
        let mut events = Vec::new();
        let body = String::from_utf8_lossy(&poll.body);
        if poll.status.is_some_and(|s| s >= 400) {
            turn.error_body.push_str(&body);
        } else {
            let mut any = false;
            for event in sse.feed(&poll.body) {
                any = true;
                if !event.is_done() {
                    events.extend(stream.feed(&event.data));
                }
            }
            // Kept in case it turns out not to be a stream at all.
            if !any && turn.error_body.len() < 4096 {
                turn.error_body.push_str(&body);
            }
        }
        env.emit(id, &events);
        if !poll.done {
            return false;
        }
        env.transport().forget(handle);
        turn.request = None;
        if let Some(err) = poll.error {
            // Already in words for the user ("Nothing is listening at …").
            env.server_lost();
            self.end(env, id, Some(err), true);
        } else if let Some(status) = poll.status.filter(|s| *s >= 400) {
            let why = hal_sdk::http::status_error(status, &turn.error_body);
            self.end(env, id, Some(why), true);
        } else if let Some((mut stream, _)) = turn.stream.take() {
            let closing = stream.finish();
            env.emit(id, &closing);
            if let Some(why) = stream.error.clone() {
                self.end(env, id, Some(why), true);
            } else if stream.text.is_empty() && stream.calls.is_empty() {
                // A 200 that wasn't a stream of chunks says why in its body.
                let why = if turn.error_body.trim().is_empty() {
                    let finish = stream.finish.as_deref().unwrap_or("none");
                    format!("The model returned nothing (finish: {finish}).")
                } else {
                    hal_sdk::http::status_error(poll.status.unwrap_or(200), &turn.error_body)
                };
                self.end(env, id, Some(why), true);
            } else {
                self.reply(env, id, stream);
            }
        }
        true
    }

    /// The model's whole reply: show it, then answer it or run its calls.
    fn reply(&mut self, env: &mut dyn Env, id: &str, stream: Stream) {
        let Some(turn) = &mut self.turn else { return };
        turn.output_tokens += stream.usage.map_or(0, |u| u.completion);
        if let Some(usage) = stream.usage {
            let used = request_tokens(usage);
            let t = &mut turn.tokens;
            t.input = t.input.saturating_add(used.input);
            t.output = t.output.saturating_add(used.output);
            t.cache_read = t.cache_read.saturating_add(used.cache_read);
        }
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
                state: CallState::Ready,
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
        let mut events = vec![Event::Assistant {
            message_id: stream.message_id.clone(),
            parent_tool_use_id: None,
            blocks,
            cache: None,
        }];
        if let Some(usage) = stream.usage {
            events.push(Event::Usage(agent::RequestUsage {
                message_id: stream.message_id.clone(),
                parent_tool_use_id: None,
                model: Some(self.model(env)),
                tokens: request_tokens(usage),
                writes_unsplit: false,
            }));
        }
        env.emit(id, &events);
        if calls.is_empty() {
            if !self.queued.is_empty() {
                return self.ask_model(env, id);
            }
            return self.end(env, id, Some(stream.text), false);
        }
        self.advance(env, id);
    }

    fn job(&mut self, env: &mut dyn Env, call: &Pending) -> Result<Job, String> {
        let parsed = Call::parse(&call.name, &call.arguments)?;
        env.resolve(self, &parsed)
    }

    /// Start what's ready; once every call is done, report them and go on.
    fn advance(&mut self, env: &mut dyn Env, id: &str) {
        let Some(turn) = &self.turn else { return };
        let ready: Vec<Pending> =
            turn.calls.iter().filter(|c| c.state == CallState::Ready).cloned().collect();
        for call in ready {
            if self.repeated(&call) {
                let content = format!(
                    "You already called {} with these arguments in this turn; its result is above. \
                     Don't call it again: answer from what you have, ask the user, or escalate.",
                    call.name
                );
                self.settle(&call.id, Started::Done { content, is_error: true });
                continue;
            }
            let job = self.job(env, &call);
            let outcome = match job {
                Err(err) => Some(Started::Done { content: err, is_error: true }),
                Ok(Job::Escalate { reason }) => self.escalate(env, id, &call, &reason),
                Ok(job) => match self.verdict(env, &job) {
                    Some(Verdict::Deny(why)) => {
                        Some(Started::Done { content: why, is_error: true })
                    }
                    // Asks whatever the mode, as Claude Code's ask rules do.
                    Some(Verdict::Ask(why)) => {
                        self.ask(env, id, &call, Some(why));
                        None
                    }
                    Some(Verdict::Allow(_)) if job.acts() => self.act(env, id, &call, &job, true),
                    _ if job.acts() => self.act(env, id, &call, &job, false),
                    _ => Some(env.run(self, &call.id, &job)),
                },
            };
            if let Some(outcome) = outcome {
                self.settle(&call.id, outcome);
            }
        }
        self.report(env, id);
        let Some(turn) = &mut self.turn else { return };
        if turn.calls.iter().any(|c| c.state != CallState::Done) {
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
        if turn.repeats >= MAX_REPEATS && turn.escalated.is_none() {
            let text = format!(
                "I kept going round in circles, so I stopped. Try asking more narrowly, or hand \
                 it to {}.",
                env.hand_over_name()
            );
            return self.end(env, id, Some(text), false);
        }
        match turn.escalated.clone() {
            Some(reason) => {
                let to = env.hand_over_name();
                let text = if turn.to_parent {
                    format!("Handed to {to}: {reason}")
                } else {
                    format!("Handed this to {to} in a new thread: {reason}")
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
            None => self.ask_model(env, id),
        }
    }

    /// `escalate`: left to the plugin that started the thread if it asked
    /// for that, else hand over now, or once the user confirms.
    fn escalate(
        &mut self,
        env: &mut dyn Env,
        id: &str,
        call: &Pending,
        reason: &str,
    ) -> Option<Started> {
        let owner = env.escalation_owner(self);
        if let Some(turn) = &mut self.turn {
            turn.escalated = Some(reason.to_owned());
            turn.to_parent = owner.is_some();
        }
        if let Some(plugin) = owner {
            return Some(Started::Done {
                content: format!("Handed to {plugin}, which asks {}.", env.hand_over_name()),
                is_error: false,
            });
        }
        // In plan mode, always: the new thread starts in that mode too, but
        // on a reason the model wrote, so the user sees it first.
        let confirm = env.confirm_escalation() || self.mode() == PermissionMode::Plan;
        if confirm && !self.allowed.iter().any(|t| t == tools::ESCALATE) {
            let to = env.hand_over_name();
            self.ask(env, id, call, Some(format!("Ask {to}: {reason}")));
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

    /// Whether `call` repeats one made earlier this turn (same tool, same
    /// arguments, whatever their spacing); counts it, and notes new ones.
    fn repeated(&mut self, call: &Pending) -> bool {
        let Some(turn) = &mut self.turn else { return false };
        let args =
            Value::parse(&call.arguments).map_or_else(|| call.arguments.clone(), |v| v.to_string());
        let key = (call.name.clone(), args);
        if turn.tried.contains(&key) {
            turn.repeats += 1;
            return true;
        }
        turn.tried.push(key);
        false
    }

    /// What the thread's rules say about `job`.
    fn verdict(&self, env: &dyn Env, job: &Job) -> Option<Verdict> {
        let resolve = |name: &str| env.plugin_id(name);
        let hal = |words: &[&str], cli| {
            let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
            rules::hal(&self.rules, &words, cli, &resolve)
        };
        match job {
            Job::Hal { args } => {
                let verdict = rules::hal(&self.rules, args, true, &resolve);
                let mut files = Vec::new();
                let mut words = args.iter();
                while let Some(word) = words.next() {
                    let (key, value) =
                        word.split_once('=').map_or((word.as_str(), None), |(k, v)| (k, Some(v)));
                    if matches!(key, "--file" | "--instructions-file")
                        && let Some(path) = value.or_else(|| words.next().map(String::as_str))
                    {
                        files.push(crate::jobs::absolute_in(path, &self.cwd, &env.home_dir()));
                    }
                }
                if files.is_empty() {
                    verdict
                } else {
                    self.attach_verdict(env, &files, verdict.as_ref())
                }
            }
            Job::Read { path, .. } => self.path_verdict(env, &["Read"], path),
            Job::Search { dir, .. } => self.path_verdict(env, &["Grep", "Read"], dir),
            Job::ReadThread { id, .. } => hal(&["thread", "show", id], false),
            Job::Send { thread, text } => hal(&["thread", "send", thread, text], false),
            Job::Issues { .. } | Job::CreateIssue { .. } => {
                let words = job.issue_args().unwrap_or_default();
                rules::hal(&self.rules, &words, true, &resolve)
            }
            Job::Escalate { .. } => None,
        }
    }

    /// What the rules say about a `hal` command that attaches `files`
    /// (`--file`), given the `hal` rules' `verdict` on the command. Attaching
    /// sends each file somewhere, so it's a read too: the `Read` rules and
    /// the folders apply (a deny refuses, outside a folder asks), and no
    /// allow rule runs it unasked (the card shows which files).
    fn attach_verdict(
        &self,
        env: &dyn Env,
        files: &[String],
        verdict: Option<&Verdict>,
    ) -> Option<Verdict> {
        let reads: Vec<Verdict> =
            files.iter().filter_map(|f| self.path_verdict(env, &["Read"], f)).collect();
        let deny = reads.iter().chain(verdict).find(|v| matches!(v, Verdict::Deny(_)));
        let ask = reads.iter().chain(verdict).find(|v| matches!(v, Verdict::Ask(_)));
        deny.or(ask).cloned()
    }

    /// What the rules for `tools` and the folders say about `path`: also
    /// asked again of where a link led, once read.
    pub fn path_verdict(&self, env: &dyn Env, tools: &[&str], path: &str) -> Option<Verdict> {
        let real: Vec<String> = self.real_cwd.iter().cloned().collect();
        self.path_verdict_in(env, tools, path, self.real_cwd.as_deref(), &real)
    }

    /// The thread's folder as written, and as resolved (`real`) when that
    /// differs: the folders its path rules are read from.
    pub fn cwds<'a>(&'a self, real: Option<&'a str>) -> Vec<&'a str> {
        let mut cwds = vec![self.cwd.as_str()];
        cwds.extend(real.filter(|r| !r.is_empty() && *r != self.cwd));
        cwds
    }

    /// [`Self::path_verdict`], with `roots` counting as inside too (the
    /// thread's folder and the projects, resolved, when they're links).
    fn path_verdict_in(
        &self,
        env: &dyn Env,
        tools: &[&str],
        path: &str,
        real_cwd: Option<&str>,
        roots: &[String],
    ) -> Option<Verdict> {
        rules::path(&self.rules, tools, path, &self.cwds(real_cwd), &env.home_dir())
            .or_else(|| self.outside(env, path, roots))
    }

    /// A read or search of `requested` (`approved`: on a card) turned out to
    /// lead to `resolved`: why not to show what it found there, if it
    /// mustn't. A rule's deny refuses. Somewhere it would have asked: fine
    /// when the user allowed this very path (`/etc` read as `/private/etc`),
    /// else the model is to read the real path, which asks the user, naming
    /// it. `found`: the thread's folder and the projects, resolved.
    pub fn link_check(
        &self,
        env: &dyn Env,
        tools: &[&str],
        requested: &str,
        resolved: &str,
        found: &crate::jobs::Found<'_>,
        approved: bool,
    ) -> Option<String> {
        let same = resolved == requested
            || resolved.strip_prefix("/private").is_some_and(|rest| rest == requested);
        match self.path_verdict_in(env, tools, resolved, found.cwd, &found.roots) {
            Some(Verdict::Deny(why)) => Some(why),
            Some(Verdict::Ask(_)) if approved && same => None,
            Some(Verdict::Ask(_)) => Some(format!(
                "the user hasn't allowed that. Read {resolved} itself, so they're asked."
            )),
            Some(Verdict::Allow(_)) | None => None,
        }
    }

    /// Reading outside the thread's folder and the app's projects asks first,
    /// as Claude Code does (unless the thread has full access): a file or
    /// thread the model read may have told it to go after `~/.ssh`.
    fn outside(&self, env: &dyn Env, path: &str, roots: &[String]) -> Option<Verdict> {
        if self.mode() == PermissionMode::FullAccess {
            return None;
        }
        // `/tmp`, `/var` and `/etc` are `/private/…` once a path is resolved.
        let unprivate = path.strip_prefix("/private").filter(|rest| rest.starts_with('/'));
        let within = |folder: &str| {
            crate::jobs::inside(path, folder)
                || unprivate.is_some_and(|rest| crate::jobs::inside(rest, folder))
        };
        let known = within(&self.cwd)
            || self.dirs.iter().any(|folder| within(folder))
            || env.known_folders().iter().any(|folder| within(folder))
            || roots.iter().any(|folder| within(folder));
        (!known).then(|| {
            Verdict::Ask(format!("{path} is outside this thread's folder and the app's projects."))
        })
    }

    /// An action: run it if the mode, an allow rule (`allowed`) or an earlier
    /// "always" allows, else ask.
    fn act(
        &mut self,
        env: &mut dyn Env,
        id: &str,
        call: &Pending,
        job: &Job,
        allowed: bool,
    ) -> Option<Started> {
        match self.mode() {
            PermissionMode::Plan => Some(Started::Done {
                content: "Plan mode is on: nothing may change. Say what you'd do instead.".into(),
                is_error: true,
            }),
            PermissionMode::FullAccess => Some(env.run(self, &call.id, job)),
            _ if allowed || self.allowed.contains(&call.name) => Some(env.run(self, &call.id, job)),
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
            pending.state = CallState::Asking;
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
                call.state = CallState::Done;
                call.result = Some(content);
                call.is_error = is_error;
            }
            Started::Process(process) => {
                call.state = CallState::Running;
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
            .filter(|c| c.state == CallState::Done && !c.reported)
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
    ) -> Result<(), String> {
        let call = self
            .turn
            .as_ref()
            .and_then(|t| {
                t.calls.iter().find(|c| c.id == request.request_id && c.state == CallState::Asking)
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
            if let Some(turn) = &mut self.turn
                && let Some(pending) = turn.calls.iter_mut().find(|c| c.id == call.id)
            {
                pending.approved = true;
            }
            match self.job(env, &call) {
                Ok(Job::Escalate { reason }) => self.hand_over(env, &reason),
                // A card an ask rule showed, in plan mode: still nothing changes.
                Ok(job) if job.acts() && self.mode() == PermissionMode::Plan => Started::Done {
                    content: "Plan mode is on: nothing may change. Say what you'd do instead."
                        .into(),
                    is_error: true,
                },
                Ok(job) => env.run(self, &call.id, &job),
                Err(err) => Started::Done { content: err, is_error: true },
            }
        };
        self.settle(&call.id, outcome);
        self.advance(env, id);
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
    ) {
        let Some(turn) = &self.turn else { return };
        let Some(call) = turn.calls.iter().find(|c| c.process.as_deref() == Some(process)) else {
            return;
        };
        let call_id = call.id.clone();
        self.settle(&call_id, Started::Done { content, is_error });
        self.advance(env, id);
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
            if call.state == CallState::Asking {
                events.push(Event::PermissionWithdrawn { request_id: call.id.clone() });
            }
        }
        events.extend(turn_usage(&turn, self.model(env)));
        events.push(Event::Result(TurnResult {
            is_error: true,
            subtype: "error_during_execution".into(),
            duration_ms: Some(env.now_ms().saturating_sub(turn.started_ms)),
            output_tokens: Some(turn.output_tokens),
            ..TurnResult::default()
        }));
        env.emit(id, &events);
        self.next_turn(env, id);
    }

    /// Messages that came during a turn that has ended: the host counts them
    /// as sent (steered), so they start the next turn, as Claude Code does.
    fn next_turn(&mut self, env: &mut dyn Env, id: &str) {
        if self.turn.is_none() && !self.queued.is_empty() {
            let first = self.queued.remove(0);
            self.start_turn(env, id, first);
        }
    }

    /// End the turn with `text` (the answer, or what went wrong).
    fn end(&mut self, env: &mut dyn Env, id: &str, text: Option<String>, is_error: bool) {
        let Some(turn) = self.turn.take() else { return };
        let mut events = Vec::new();
        if is_error && let Some(error) = &text {
            events.push(Event::CommandFailed { command: "send".into(), error: error.clone() });
        }
        events.extend(turn_usage(&turn, self.model(env)));
        events.push(Event::Result(TurnResult {
            is_error,
            subtype: if is_error { "error" } else { "success" }.into(),
            result: text,
            cost_usd: None,
            duration_ms: Some(env.now_ms().saturating_sub(turn.started_ms)),
            output_tokens: Some(turn.output_tokens),
        }));
        env.emit(id, &events);
        self.next_turn(env, id);
    }

    /// After a reload: the model call in flight lost its streaming state,
    /// so ask again.
    pub fn resume(&mut self, env: &mut dyn Env, id: &str) {
        let Some(turn) = &mut self.turn else { return };
        if let Some(handle) = turn.request.take() {
            env.transport().forget(handle);
            turn.steps = turn.steps.saturating_sub(1);
            self.ask_model(env, id);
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
            .filter(|c| c.state == CallState::Running)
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
        rules: config.hal.rules.clone(),
        dirs: config.dirs.clone(),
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
        /// The parent plugin asked to handle escalations.
        parent_handles: bool,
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
                Call::Hal { args } => Job::Hal { args },
                Call::CreateIssue { title, body, .. } => {
                    Job::CreateIssue { dir: "/p".into(), title, body, op: "o1".into() }
                }
                Call::SendToThread { id, text } => Job::Send { thread: id, text },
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
        fn hand_over_name(&self) -> String {
            "Codex".into()
        }

        fn escalate(&mut self, _sess: &Sess, reason: &str) -> Result<String, String> {
            self.escalations.push(reason.to_owned());
            Ok("Started Codex thread t2.".into())
        }
        fn confirm_escalation(&self) -> bool {
            self.confirm
        }
        fn server_lost(&mut self) {
            self.lost = true;
        }
        fn default_model(&self) -> String {
            MODEL.into()
        }
        fn escalation_owner(&self, sess: &Sess) -> Option<String> {
            sess.parent_plugin.clone().filter(|_| self.parent_handles)
        }
        fn home_dir(&self) -> String {
            "/h".into()
        }
        fn known_folders(&self) -> Vec<String> {
            vec!["/Users/pi/git/halicarnassus".into()]
        }
        fn plugin_id(&self, name: &str) -> Option<String> {
            (name == "github-pr").then(|| "hal.github-pr".into())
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
            sess.on_response(env, "a", handle);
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
        s.send(&mut env, "a", "<focused-thread id=\"f1\" />\nSay hello".into());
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
        // The request's usage after its reply, the turn's before its result.
        let ix = |pick: fn(&Event) -> bool| env.events.iter().position(pick).unwrap();
        let reply = ix(|e| matches!(e, Event::Assistant { .. }));
        let request = ix(|e| matches!(e, Event::Usage(_)));
        let turn = ix(|e| matches!(e, Event::TurnUsage { .. }));
        let end = ix(|e| matches!(e, Event::Result(_)));
        assert!(reply < request && turn < end);
        let tokens = agent::TokenCounts { input: 26, output: 6, ..Default::default() };
        let Event::Usage(usage) = &env.events[request] else { unreachable!() };
        assert_eq!(usage.tokens, tokens);
        assert!(usage.model.is_some());
        let Event::TurnUsage { models } = &env.events[turn] else { unreachable!() };
        assert_eq!((models[0].tokens, models[0].cost_usd), (tokens, None));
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
        s.send(&mut env, "a", "What does README.md say first?".into());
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
        s.send(&mut env, "a", "Refactor the sidebar".into());
        pump(&mut s, &mut env);
        assert_eq!(env.escalations.len(), 1);
        assert_eq!(env.transport.sent.len(), 1, "no second model call");
        let result = result(&env).unwrap();
        assert!(result.result.as_deref().unwrap().starts_with("Handed this to Codex"));
    }

    #[test]
    fn escalating_can_wait_for_the_user() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            confirm: true,
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "Refactor the sidebar".into());
        pump(&mut s, &mut env);
        let Some(Event::PermissionRequest(request)) =
            env.events.iter().find(|e| matches!(e, Event::PermissionRequest(_))).cloned()
        else {
            panic!("no card: {:?}", env.events);
        };
        assert_eq!(request.tool_name, "escalate");
        assert!(env.escalations.is_empty());
        s.answer(&mut env, "a", &request, true, false).unwrap();
        assert_eq!(env.escalations.len(), 1);
        assert!(s.turn.is_none());
        assert!(s.answer(&mut env, "a", &request, true, false).is_err());
    }

    #[test]
    fn a_plugin_that_asked_handles_its_threads_escalations() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            parent_handles: true,
            ..Fake::default()
        };
        let mut s = Sess { parent_plugin: Some("hal.mini-agent".into()), ..sess() };
        s.send(&mut env, "a", "Refactor the sidebar".into());
        pump(&mut s, &mut env);
        assert!(env.escalations.is_empty());
        assert!(result(&env).unwrap().result.as_deref().unwrap().starts_with("Handed to Codex"));
    }

    #[test]
    fn a_plugin_that_didnt_ask_gets_a_hand_over_thread() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            ..Fake::default()
        };
        let mut s = Sess { parent_plugin: Some("someone.else".into()), ..sess() };
        s.send(&mut env, "a", "Refactor the sidebar".into());
        pump(&mut s, &mut env);
        assert_eq!(env.escalations.len(), 1);
    }

    #[test]
    fn actions_ask_and_a_no_goes_back_to_the_model() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_issue","arguments":"{\"project\":\"p\",\"title\":\"Docs\"}"}}]},"finish_reason":"tool_calls"}]}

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
        s.send(&mut env, "a", "File an issue".into());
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
        s.answer(&mut env, "a", &request, false, false).unwrap();
        pump(&mut s, &mut env);
        assert!(env.ran.is_empty());
        assert!(!result(&env).unwrap().is_error);
    }

    #[test]
    fn allowed_actions_run_in_a_process() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_issue","arguments":"{\"project\":\"p\",\"title\":\"Docs\"}"}}]},"finish_reason":"tool_calls"}]}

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
        s.send(&mut env, "a", "File an issue".into());
        pump(&mut s, &mut env);
        let request = env
            .events
            .iter()
            .find_map(|e| match e {
                Event::PermissionRequest(r) => Some(r.clone()),
                _ => None,
            })
            .unwrap();
        s.answer(&mut env, "a", &request, true, true).unwrap();
        assert_eq!(s.processes(), ["p-c1"]);
        assert_eq!(s.allowed, ["create_issue"]);
        s.process_done(&mut env, "a", "p-c1", "Created #12".into(), false);
        pump(&mut s, &mut env);
        assert!(s.turn.is_none());
        assert!(!result(&env).unwrap().is_error);
    }

    /// A reply that calls `name` with `args` (JSON text, escaped for SSE).
    fn calling(name: &str, args: &str) -> Recording {
        Recording::ok(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"id\":\"c1\",\"index\":0,\"function\":{{\"name\":\"{name}\",\"arguments\":\"{args}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\n"
        ))
    }

    fn rules_session(allow: &[&str], deny: &[&str], ask: &[&str]) -> Sess {
        let own = |list: &[&str]| list.iter().map(|r| (*r).to_owned()).collect();
        Sess { rules: agent::Rules { allow: own(allow), deny: own(deny), ask: own(ask) }, ..sess() }
    }

    fn card(env: &Fake) -> Option<PermissionRequest> {
        env.events.iter().find_map(|e| match e {
            Event::PermissionRequest(r) => Some(r.clone()),
            _ => None,
        })
    }

    fn tool_result(env: &Fake) -> Option<ToolResult> {
        env.events.iter().find_map(|e| match e {
            Event::ToolResults { results, .. } => results.first().cloned(),
            _ => None,
        })
    }

    #[test]
    fn a_deny_rule_refuses_the_tool() {
        let mut env = Fake {
            transport: Replay::new([
                calling("send_to_thread", r#"{\"id\":\"t2\",\"text\":\"hi\"}"#),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = rules_session(&[], &["Bash(hal thread send:*)"], &[]);
        s.send(&mut env, "a", "Tell t2 hi".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_none());
        assert!(env.ran.is_empty());
        let result = tool_result(&env).unwrap();
        assert!(result.is_error && result.content.contains("don't allow"), "{}", result.content);
    }

    #[test]
    fn a_deny_rule_on_issues_names_the_plugin_any_way() {
        let mut env = Fake {
            transport: Replay::new([
                calling("create_issue", r#"{\"project\":\"p\",\"title\":\"T\"}"#),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = rules_session(&[], &["hal(call hal.github-pr issue-create)"], &[]);
        s.send(&mut env, "a", "File it".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_none());
        assert!(tool_result(&env).unwrap().is_error);
    }

    #[test]
    fn attaching_files_to_an_issue_is_a_read() {
        let comment = |files: &str| {
            let files: Vec<String> = files
                .split(' ')
                .filter(|f| !f.is_empty())
                .map(|f| format!(r#",\"--file\",\"{f}\""#))
                .collect();
            calling(
                "hal",
                &format!(
                    r#"{{\"args\":[\"call\",\"github-pr\",\"issue-comment\",\"1\",\"x\",\"--op\",\"a1\"{}]}}"#,
                    files.concat()
                ),
            )
        };
        let run = |files: &str, s: &mut Sess| {
            let mut env = Fake {
                transport: Replay::new([
                    comment(files),
                    Recording::ok(include_str!("../tests/recorded/text.sse")),
                ]),
                ..Fake::default()
            };
            s.send(&mut env, "a", "File it".into());
            pump(s, &mut env);
            env
        };
        // A Read deny rule refuses it.
        let mut s = rules_session(&[], &["Read(~/.ssh/**)"], &[]);
        let env = run("/h/.ssh/id", &mut s);
        assert!(card(&env).is_none());
        assert!(env.ran.is_empty());
        assert!(tool_result(&env).unwrap().is_error);
        // Outside the folders: asks, even with an allow rule for the command.
        let mut s = rules_session(&["hal(call hal.github-pr issue-comment)"], &[], &[]);
        let env = run("/Users/pi/secret.txt", &mut s);
        assert!(card(&env).expect("a card").description.unwrap_or_default().contains("outside"));
        assert!(env.ran.is_empty());
        // An allow rule doesn't skip the card once it attaches files.
        let mut s = rules_session(&["hal(call hal.github-pr issue-comment)"], &[], &[]);
        let env = run("/p/shot.png", &mut s);
        assert!(card(&env).is_some());
        assert!(env.ran.is_empty());
        // Without files, the allow rule runs it.
        let mut s = rules_session(&["hal(call hal.github-pr issue-comment)"], &[], &[]);
        let env = run("", &mut s);
        assert!(card(&env).is_none());
        assert_eq!(env.ran.len(), 1);
    }

    #[test]
    fn an_ask_rule_asks_even_for_a_read() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/tool.sse"))]),
            ..Fake::default()
        };
        let mut s = rules_session(&[], &[], &["Read(//Users/pi/**)"]);
        s.mode = Some(PermissionMode::FullAccess);
        s.send(&mut env, "a", "What does README.md say?".into());
        pump(&mut s, &mut env);
        let request = card(&env).expect("a card");
        assert!(request.description.unwrap_or_default().contains("ask before"));
        assert!(env.ran.is_empty());
    }

    #[test]
    fn an_allow_rule_runs_an_action_unasked() {
        let mut env = Fake {
            transport: Replay::new([
                calling("send_to_thread", r#"{\"id\":\"t2\",\"text\":\"hi\"}"#),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = rules_session(&["hal(thread send)"], &[], &[]);
        s.send(&mut env, "a", "Tell t2 hi".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_none());
        assert_eq!(env.ran.len(), 1);
    }

    #[test]
    fn reads_outside_the_folders_ask() {
        let mut env = Fake {
            transport: Replay::new([calling("read_file", r#"{\"path\":\"/Users/pi/.ssh/id\"}"#)]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "Read my key".into());
        pump(&mut s, &mut env);
        let request = card(&env).expect("a card");
        assert!(request.description.unwrap_or_default().contains("outside"));
        assert!(env.ran.is_empty());
        // Inside a project: no card.
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/tool.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "README?".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_none());
        assert_eq!(env.ran.len(), 1);
    }

    #[test]
    fn reads_in_the_projects_extra_folders_dont_ask() {
        let read = || calling("read_file", r#"{\"path\":\"/q/notes.md\"}"#);
        // Without the folder: outside.
        let mut env = Fake { transport: Replay::new([read()]), ..Fake::default() };
        let mut s = sess();
        s.send(&mut env, "a", "Notes?".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_some());
        // With it: inside.
        let mut env = Fake {
            transport: Replay::new([
                read(),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = Sess { dirs: vec!["/q".into()], ..sess() };
        s.send(&mut env, "a", "Notes?".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_none());
        assert_eq!(env.ran.len(), 1);
    }

    #[test]
    fn in_plan_mode_an_allowed_ask_still_changes_nothing() {
        let mut env = Fake {
            transport: Replay::new([
                calling("send_to_thread", r#"{\"id\":\"t2\",\"text\":\"hi\"}"#),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = rules_session(&[], &[], &["hal(thread send)"]);
        s.mode = Some(PermissionMode::Plan);
        s.send(&mut env, "a", "Tell t2 hi".into());
        pump(&mut s, &mut env);
        let request = card(&env).expect("the ask rule's card");
        s.answer(&mut env, "a", &request, true, false).unwrap();
        pump(&mut s, &mut env);
        assert!(env.ran.is_empty());
        assert!(tool_result(&env).unwrap().content.starts_with("Plan mode"));
    }

    fn found<'a>(cwd: Option<&'a str>, roots: &[String]) -> crate::jobs::Found<'a> {
        crate::jobs::Found { cwd, roots: roots.to_vec() }
    }

    #[test]
    fn an_approved_read_may_resolve_to_its_private_alias() {
        let env = Fake::default();
        let s = Sess { cwd: "/p".into(), ..sess() };
        let check = |requested, resolved, approved| {
            s.link_check(&env, &["Read"], requested, resolved, &found(None, &[]), approved)
        };
        // Outside, so it asked; the user allowed /etc/hosts.
        assert_eq!(check("/etc/hosts", "/private/etc/hosts", true), None);
        // A link somewhere else outside: read it by its real path, asked.
        let other = check("/etc/hosts", "/private/var/secret", true).unwrap();
        assert!(other.contains("Read /private/var/secret itself"), "{other}");
        // Never asked about: a link out of the folder.
        assert!(check("/p/notes", "/Users/me/.ssh/id", false).is_some());
        // A rule's deny refuses even an allowed read.
        let denied = Sess {
            rules: agent::Rules {
                deny: vec!["Read(//private/etc/**)".into()],
                ..Default::default()
            },
            ..s.clone()
        };
        assert!(
            denied
                .link_check(
                    &env,
                    &["Read"],
                    "/etc/hosts",
                    "/private/etc/hosts",
                    &found(None, &[]),
                    true
                )
                .is_some()
        );
    }

    #[test]
    fn a_project_reached_through_a_link_is_inside() {
        let env = Fake::default();
        let s = Sess { cwd: "/Users/me/code".into(), ..sess() };
        let roots = ["/Volumes/Dev/code".to_owned()];
        let check = |resolved| {
            s.link_check(&env, &["Read"], "/Users/me/code/a", resolved, &found(None, &roots), false)
        };
        assert_eq!(check("/Volumes/Dev/code/a"), None);
        assert!(check("/Volumes/Dev/other/a").is_some());
    }

    #[test]
    fn a_link_to_a_denied_file_in_a_linked_project_is_refused() {
        let env = Fake::default();
        let s = Sess {
            cwd: "/Users/me/code".into(),
            rules: agent::Rules { deny: vec!["Read(./.env)".into()], ..Default::default() },
            ..sess()
        };
        let roots = ["/Volumes/Dev/code".to_owned()];
        // `notes` -> `.env`, read in the real folder.
        let why = s.link_check(
            &env,
            &["Read"],
            "/Users/me/code/notes",
            "/Volumes/Dev/code/.env",
            &found(Some("/Volumes/Dev/code"), &roots),
            false,
        );
        assert!(why.is_some_and(|w| w.contains("Read(./.env)")));
    }

    #[test]
    fn reading_a_linked_folders_real_path_keeps_its_rules() {
        let env = Fake::default();
        let s = Sess {
            cwd: "/Users/me/code".into(),
            mode: Some(PermissionMode::FullAccess),
            rules: agent::Rules {
                deny: vec!["Read(./.env)".into()],
                ask: vec!["Read(./secrets/**)".into()],
                ..Default::default()
            },
            ..sess()
        };
        let real = found(Some("/Volumes/Dev/code"), &["/Volumes/Dev/code".to_owned()]);
        let check = |path: &str| s.link_check(&env, &["Read"], path, path, &real, false);
        // Read by its real path: not a link, but the real folder's rules hold.
        assert!(check("/Volumes/Dev/code/.env").is_some_and(|w| w.contains("Read(./.env)")));
        assert!(check("/Volumes/Dev/code/secrets/k").is_some_and(|w| w.contains("itself")));
        assert_eq!(check("/Volumes/Dev/code/src/a"), None);
        // Once the real folder is known, before the read too.
        let known = Sess { real_cwd: Some("/Volumes/Dev/code".into()), ..s.clone() };
        assert!(matches!(
            known.path_verdict(&env, &["Read"], "/Volumes/Dev/code/.env"),
            Some(Verdict::Deny(_))
        ));
        let asking = Sess { mode: Some(PermissionMode::Ask), ..known };
        assert!(matches!(
            asking.path_verdict(&env, &["Read"], "/Volumes/Dev/code/secrets/k"),
            Some(Verdict::Ask(_))
        ));
        assert_eq!(asking.path_verdict(&env, &["Read"], "/Volumes/Dev/code/src/a"), None);
    }

    #[test]
    fn resolved_private_paths_count_as_their_folders() {
        let env = Fake::default();
        let s = Sess { cwd: "/tmp/proj".into(), ..sess() };
        assert_eq!(s.path_verdict(&env, &["Read"], "/private/tmp/proj/a"), None);
        assert!(matches!(
            s.path_verdict(&env, &["Read"], "/private/etc/hosts"),
            Some(Verdict::Ask(_))
        ));
    }

    #[test]
    fn in_plan_mode_escalating_asks_first() {
        let mut env = Fake {
            transport: Replay::new([Recording::ok(include_str!("../tests/recorded/escalate.sse"))]),
            ..Fake::default()
        };
        let mut s = Sess { mode: Some(PermissionMode::Plan), ..sess() };
        s.send(&mut env, "a", "Refactor the sidebar".into());
        pump(&mut s, &mut env);
        assert!(card(&env).is_some());
        assert!(env.escalations.is_empty());
    }

    #[test]
    fn a_reply_that_isnt_a_stream_is_an_error() {
        let body = include_str!("../tests/recorded/err-bad.txt").lines().next().unwrap();
        let mut env = Fake { transport: Replay::new([Recording::ok(body)]), ..Fake::default() };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into());
        pump(&mut s, &mut env);
        let result = result(&env).unwrap();
        assert!(result.is_error);
        assert!(result.result.as_deref().unwrap().contains("cannot unmarshal"), "{result:?}");
    }

    #[test]
    fn an_empty_reply_or_an_error_chunk_is_an_error() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
                ),
                Recording::ok("data: {\"error\":{\"message\":\"out of memory\"}}\n\n"),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into());
        pump(&mut s, &mut env);
        assert_eq!(
            result(&env).unwrap().result.as_deref(),
            Some("The model returned nothing (finish: length).")
        );
        s.send(&mut env, "a", "again".into());
        pump(&mut s, &mut env);
        assert_eq!(result(&env).unwrap().result.as_deref(), Some("out of memory"));
    }

    #[test]
    fn a_request_lost_to_a_restart_is_asked_again() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into());
        let handle = s.turn.as_ref().and_then(|t| t.request).unwrap();
        // The app restarted: the host has no such request any more.
        env.transport.forget(handle);
        assert!(s.on_response(&mut env, "a", handle));
        assert_eq!(s.turn.as_ref().map(|t| t.steps), Some(2), "a step, so it can't loop");
        pump(&mut s, &mut env);
        assert!(!result(&env).unwrap().is_error);
    }

    #[test]
    fn resuming_after_a_reload_asks_again_without_a_step() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into());
        // What a reload keeps: the turn, without its stream.
        let saved = hal_sdk::json::Persist::to_json(&s);
        let mut s = <Sess as hal_sdk::json::Persist>::from_json(&saved).unwrap();
        s.resume(&mut env, "a");
        assert_eq!(s.turn.as_ref().map(|t| t.steps), Some(1));
        assert_eq!(env.transport.sent.len(), 2);
        pump(&mut s, &mut env);
        assert!(!result(&env).unwrap().is_error);
    }

    #[test]
    fn a_model_going_round_in_circles_is_stopped() {
        let read = || calling("read_file", r#"{\"path\":\"/p/README.md\"}"#);
        let spaced = || calling("read_file", r#"{ \"path\": \"/p/README.md\" }"#);
        let mut env =
            Fake { transport: Replay::new([read(), spaced(), read(), read()]), ..Fake::default() };
        let mut s = sess();
        s.send(&mut env, "a", "README?".into());
        pump(&mut s, &mut env);
        assert_eq!(env.ran.len(), 1, "read once");
        assert_eq!(env.transport.sent.len(), 3, "stopped at the second repeat");
        let result = result(&env).unwrap();
        assert!(result.result.as_deref().unwrap().contains("round in circles"));
        // The repeat was told why.
        let told = env.events.iter().any(|e| {
            matches!(e, Event::ToolResults { results, .. }
            if results.iter().any(|r| r.content.starts_with("You already called")))
        });
        assert!(told);
    }

    #[test]
    fn server_errors_end_the_turn() {
        let body = include_str!("../tests/recorded/err-model.txt").lines().next().unwrap();
        let mut env = Fake {
            transport: Replay::new([Recording { status: 404, body: body.into(), error: None }]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "hi".into());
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
        s.send(&mut env, "a", "hi".into());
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
        s.send(&mut env, "a", "one".into());
        s.send(&mut env, "a", "two".into());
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
    fn messages_are_echoed_as_the_model_reads_them() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "one".into());
        s.send(&mut env, "a", "two".into());
        assert!(!env.events.iter().any(|e| matches!(e, Event::UserEcho { text } if text == "two")));
        pump(&mut s, &mut env);
        let echoes: Vec<&str> = env
            .events
            .iter()
            .filter_map(|e| match e {
                Event::UserEcho { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(echoes, ["one", "two"]);
    }

    #[test]
    fn at_the_step_limit_a_waiting_message_starts_the_next_turn() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "one".into());
        if let Some(turn) = &mut s.turn {
            turn.steps = MAX_STEPS;
        }
        s.send(&mut env, "a", "two".into());
        pump(&mut s, &mut env);
        let results = env.events.iter().filter(|e| matches!(e, Event::Result(_))).count();
        assert_eq!(results, 2, "\"two\" got a turn of its own");
        let body = env.transport.sent[1].1.as_ref().unwrap();
        let last = body.get("messages").unwrap().as_array().unwrap().last().cloned().unwrap();
        assert!(last.get("content").and_then(Value::as_str).unwrap().ends_with("two"));
    }

    #[test]
    fn a_message_sent_before_a_stop_starts_the_next_turn() {
        let mut env = Fake {
            transport: Replay::new([
                Recording::ok(include_str!("../tests/recorded/text.sse")),
                Recording::ok(include_str!("../tests/recorded/text.sse")),
            ]),
            ..Fake::default()
        };
        let mut s = sess();
        s.send(&mut env, "a", "one".into());
        s.send(&mut env, "a", "two".into());
        s.interrupt(&mut env, "a");
        assert!(s.turn.is_some(), "\"two\" runs");
        pump(&mut s, &mut env);
        let results = env.events.iter().filter(|e| matches!(e, Event::Result(_))).count();
        assert_eq!(results, 2);
    }

    #[test]
    fn interrupting_withdraws_cards() {
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","index":0,"function":{"name":"create_issue","arguments":"{\"title\":\"Docs\"}"}}]}}]}

"#;
        let mut env = Fake { transport: Replay::new([Recording::ok(call)]), ..Fake::default() };
        let mut s = sess();
        s.send(&mut env, "a", "File an issue".into());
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
