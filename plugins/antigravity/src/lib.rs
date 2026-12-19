//! Google's Antigravity as an agent provider (`hal.antigravity`): each
//! thread's agent is an `agy acp` process holding one Antigravity session,
//! spoken to over the Agent Client Protocol (see `sdk::agent` and `acp`).
//!
//! - **Off until the user turns it on** in Settings › Providers › Antigravity
//!   (this plugin's `settings` panel, kept in `host::kv`). While off,
//!   Antigravity isn't run and the picker leaves its models out; threads
//!   already on it keep working until they're handed over to another provider.
//! - **Models:** when on, at startup a short-lived `agy acp` opens a session
//!   and lists the models it offers (with their thinking levels as effort
//!   levels); until it answers, or if `agy` can't run or isn't logged in,
//!   the provider says it isn't available. The Settings tab says which.
//! - **Sessions:** `agent.start` spawns `agy acp`, logs in (`authenticate`)
//!   and opens a session (`session/new`) or picks one up
//!   (`session/resume`); its id is the session id the app resumes by. A
//!   message starts a turn (`session/prompt`). One sent while a turn runs
//!   steers it: it's another `session/prompt`, which `agy` reads at the
//!   turn's next step. `agy` then answers the earlier request at once and
//!   the newest one carries the rest of the turn, so only the newest ends
//!   it ([`Sess::steer`]). Model, thinking level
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
//! - **Skills from other CLIs' folders** (`.claude/skills`, `.codex/skills`
//!   and the like, which the app finds) are copied into a package of the
//!   process's own and added to its workspace, after a throwaway session has
//!   listed what `agy` has itself: those names stay `agy`'s (`skills`). The
//!   start waits for it; the probe for the `/` menu does the same.
//!
//! What we know about each session (the ACP session, the turn, requests in
//! flight, approvals waiting, the message streaming) is in session storage,
//! with the offset of the next unread line, so a fresh instance (after a
//! crash, reload or restart in place) carries on.

mod acp;
mod children;
mod import;
mod prices;
mod quota;
mod skills;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use acp::{object, str_field, string};
use hal_sdk::{
    PermissionMode,
    agent::{
        self, BlockKind, Command, CommandInfo, ContentBlock, Delta, Event, ProviderInfo, Request,
        StartRequest,
    },
    allowance::{self, Source, emit::Emitter},
    cli_update::{self, CliUpdate},
    import as hal_import,
    json::Value,
    process::{self, Lines, Output, Spawn},
    *,
};

const ID: &str = "hal.antigravity";
/// The allowance source this plugin publishes (`hal_sdk::allowance`).
const SOURCE: &str = "antigravity";
/// Timer: Settings opened; read the allowance if it's old (outside `render`).
const QUOTA_CHECK: &str = "quota-check";
const NAME: &str = "Antigravity";
/// Antigravity's icon: in the manifest, Settings and what it announces.
const ICON: &str = "antigravity";
/// Why a started Antigravity thread can't move to another folder
/// ([`ProviderInfo::cant_move`]).
const CANT_MOVE: &str = "Antigravity threads can't move once they've started: Antigravity keeps \
a conversation in the folder it began in, so resumed elsewhere its commands would still run in \
the old folder.";
const SESSIONS: &str = "sessions";
/// Per-session stream byte offset key prefix (`offset:<id>`).
const OFFSET_PREFIX: &str = "offset:";
/// Session storage key for cached import offers and in-flight load recovery.
const IMPORT_STATE: &str = "import";
/// The short-lived `agy acp` that lists models.
const PROBE: &str = "probe";
/// Short-lived `agy acp` probes that fetch per-project slash commands & skills.
const PROJECT_PROBE: &str = "project-probe-";
/// Short-lived `agy acp` that lists importable sessions (`session/list`).
const IMPORT_LIST: &str = "import-list";
/// Short-lived `agy acp` that replays one session for import (`session/load`).
const IMPORT_LOAD: &str = "import-load";
/// `agy --version`, run while Antigravity is off to tell whether it's installed.
const DETECT: &str = "detect";
/// `agy --output-format json -p /usage`, run when Settings › Antigravity opens
/// (or on Refresh) to show each model group's remaining allowance.
const QUOTA: &str = "quota";
/// Re-check the usage allowance when Settings opens again after this many seconds.
const QUOTA_STALE_SECS: u64 = 60;
/// Timeout for per-project slash-command probes, in milliseconds.
const PROJECT_PROBE_TIMEOUT_MS: u32 = 20_000;
/// Timeout for `import.list` (`session/list`), in milliseconds.
const IMPORT_LIST_TIMEOUT_MS: u32 = 20_000;
/// Timeout for `import.load` (`session/load`), in milliseconds.
const IMPORT_LOAD_TIMEOUT_MS: u32 = 30_000;
/// Maximum `session/list` pages followed during one `import.list`.
const MAX_LIST_PAGES: usize = 50;
/// Our Settings section, a tab in Settings › Providers.
const SETTINGS: &str = "settings";
/// `host::kv_*`: `on` once the user turned Antigravity on. Unset: off.
const ENABLED_KEY: &str = "enabled";
/// `host::kv_*`: selected ACP auth method id (default: `oauth-personal`).
const AUTH_METHOD_KEY: &str = "auth-method";
/// The command that turns Antigravity on or off.
const TOGGLE: &str = "toggle";
const INSTALL_URL: &str = "https://antigravity.google";
/// What to do when Antigravity says it needs a login.
pub(crate) const LOG_IN: &str = "Antigravity isn't logged in: run `agy` in a terminal and log in.";
/// The composer: its `models` panel lists our models to tick or untick.
const COMPOSER: &str = "hal.composer";
const USAGE: &str = "hal.usage";
/// The integrated terminal plugin, used for `agy acp --login`.
const TERMINAL: &str = "hal.terminal";
/// Tells [`ACP_IN_REPO`] to make the package of skills passed on and add it
/// to the workspace.
const PACKAGE_ENV: &str = "HAL_SKILL_PACKAGE";
/// The project probe's requests after `initialize` (1) and `authenticate`
/// (2): the first `session/new` (a throwaway one, with skills to pass on),
/// the session opened once imported skills are ready, and closing the
/// throwaway one.
const PROBE_BASE: u64 = 3;
/// Lists kept from sessions not known yet, at most.
const MAX_EARLY: usize = 8;
const PROBE_FINAL: u64 = 4;
const PROBE_CLOSE: u64 = 5;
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
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent persisted facts: a turn runs, it's stopping, `hal` asks, own skill list"
)]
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
    /// The running turn was told to stop (`session/cancel`) and hasn't
    /// ended: messages wait for the next turn rather than steer this one.
    cancelling: bool,
    cwd: String,
    mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    /// The model the session runs on, as Antigravity names it (for usage).
    current_model: Option<String>,
    /// Requests waiting for an answer: id → what for (`session`, `prompt`,
    /// `steered` for a prompt a later one took over, …).
    pending: BTreeMap<String, String>,
    /// Messages (the app's content blocks) waiting for the session or for
    /// config options to apply.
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
    /// Active and completed subagents + child tool calls for this session.
    children: children::Children,
    /// Last slash commands emitted via `available_commands_update`.
    commands: Vec<CommandInfo>,
    /// Last skill names extracted from `available_commands_update`.
    skills: Vec<String>,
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
    /// Tokens of the prompts steers took over this turn: they add to the
    /// turn's own when it ends, as the app keeps one report per turn.
    steered_usage: Vec<agent::ModelUsage>,
    /// Skills from other CLIs' folders being passed on, and the package
    /// they're copied to (see `skills`).
    prep: Option<skills::Prep>,
    /// The app sends this session skills to pass on, so it reports its own
    /// list (`Event::Skills`) and leaves the folder's to probes.
    own_catalog: bool,
    /// Its first list of commands came: later ones go out only if changed.
    skills_sent: bool,
    /// Updates from a session not known yet, kept until the real one
    /// answers (its list may come first), at most [`MAX_EARLY`]. Saved
    /// with the output offset, so a reload doesn't lose them.
    early: Vec<Value>,
}
persist!(Sess {
    offset,
    next_id,
    session,
    resume,
    open_steps,
    config_queue,
    prompting,
    cancelling,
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
    children,
    skills,
    messages,
    hal,
    hal_asks,
    usage,
    steered_usage,
    prep,
    own_catalog,
    skills_sent,
    early
});

impl Sess {
    /// Its skills are ready: no throwaway session any more, and whether
    /// the real one may open now (not before `initialize` and
    /// `authenticate` answer; the last of them opens it then).
    fn skills_ready(&mut self) -> bool {
        self.open_steps.retain(|s| s.purpose != "skills-base");
        !self.pending.values().any(|p| p == "initialize" || p == "authenticate")
    }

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

    /// The `session/prompt` with request id `newest` steers the running
    /// turn: the earlier ones are answered without ending it.
    fn steer(&mut self, newest: &str) {
        for (_, purpose) in
            self.pending.iter_mut().filter(|(id, p)| id.as_str() != newest && *p == "prompt")
        {
            "steered".clone_into(purpose);
        }
    }

    /// The turn is over, however it ended: what streamed is complete, active
    /// subagent tasks close, and whatever it still asked about is withdrawn.
    fn end_turn(&mut self, child_status: &str) -> Vec<Event> {
        self.prompting = false;
        self.cancelling = false;
        self.steered_usage.clear();
        // Answers still due to prompts a steer took over count for nothing now.
        self.pending.retain(|_, p| p != "steered");
        self.tools.clear();
        self.deferred_questions.clear();
        self.denied.clear();
        let mut events = self.close();
        events.extend(self.children.end_turn(child_status));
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
        if let Some((child_id, _)) = acp::split_child_tool_id(&id) {
            let mut events = self.close();
            let denied = self.denied.contains(&id);
            events.extend(self.children.child_tool_call(
                &id,
                child_id,
                update,
                &self.servers(),
                denied,
                self.prompting,
            ));
            return events;
        }
        let is_ask = str_field(update, "name").as_deref() == Some("ask_question");
        let is_subagent = str_field(update, "name").as_deref() == Some("invoke_subagent");
        let deferred = if self.tools.contains_key(&id) {
            None
        } else if acp::finished(update) {
            // Finished without an `elicitation/create`: fall back to showing it normally.
            self.deferred_questions.remove(&id)
        } else if is_ask {
            self.deferred_questions.entry(id).or_insert_with(|| update.clone());
            return Vec::new();
        } else if self.deferred_questions.contains_key(&id) {
            return Vec::new();
        } else {
            None
        };
        let mut events = self.close();
        if !self.tools.contains_key(&id) {
            let source = deferred.as_ref().unwrap_or(update);
            let (name, input) = acp::tool(source, &self.servers());
            events.push(Event::Assistant {
                message_id: id.clone(),
                parent_tool_use_id: None,
                blocks: vec![acp::tool_use(&id, name, input)],
                cache: None,
            });
            self.tools.insert(id.clone(), false);
            if is_subagent {
                events.extend(self.children.launched(&id, acp::subagent_description(source)));
            }
        }
        if acp::finished(update) && self.tools.get(&id) == Some(&false) {
            self.tools.insert(id.clone(), true);
            let denied = self.denied.contains(&id);
            let is_subagent = is_subagent || self.children.is_subagent_call(&id);
            if is_subagent {
                self.children.bind_from_output(&id, update);
            }
            if let Some(mut result) = acp::tool_result(update, denied) {
                if is_subagent {
                    if !result.is_error && result.content.is_empty() {
                        result.content = "Agent launched".into();
                    }
                    let summary = result.is_error.then(|| result.content.clone());
                    events.extend(self.children.launch_finished(&id, result.is_error, summary));
                }
                events.push(Event::ToolResults { parent_tool_use_id: None, results: vec![result] });
            }
        }
        events
    }

    /// Build a `SessionInfo` event reflecting this session's current state.
    fn session_info(&self) -> Option<Event> {
        let session_id = self.session.clone()?;
        Some(Event::SessionInfo {
            session_id,
            cwd: Some(self.cwd.clone()),
            model: self.current_model.clone().or_else(|| self.model.clone()),
            permission_mode: self.mode,
            skills: self.skills.clone(),
        })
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
        let servers = std::slice::from_ref(&self.hal);
        let server = params.get("toolCall").and_then(|c| acp::mcp_tool(c, servers));
        self.mode == Some(PermissionMode::FullAccess)
            || (!self.hal_asks && server.is_some_and(|(s, _)| !s.is_empty() && s == self.hal))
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

/// Add `usage` to the turn's tokens for its model.
fn add_usage(models: &mut Vec<agent::ModelUsage>, usage: agent::ModelUsage) {
    let Some(same) = models.iter_mut().find(|m| m.model == usage.model) else {
        models.push(usage);
        return;
    };
    let (sum, add) = (&mut same.tokens, usage.tokens);
    sum.input += add.input;
    sum.output += add.output;
    sum.cache_read += add.cache_read;
    sum.written_5m += add.written_5m;
    sum.written_1h += add.written_1h;
    same.cost_usd = same.cost_usd.zip(usage.cost_usd).map(|(a, b)| a + b);
}

/// A turn that can't run: ends it with why as its error, said once (a
/// `CommandFailed` too would show it twice).
fn failed_turn(error: String) -> Vec<Event> {
    vec![Event::Result(agent::TurnResult {
        is_error: true,
        subtype: "error".into(),
        result: Some(error),
        ..Default::default()
    })]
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

struct ProjectProbe {
    cwd: String,
    lines: Lines,
    commands: Option<Vec<CommandInfo>>,
    timer: String,
    /// The folders its sessions get: the app's skills and its package.
    dirs: Vec<String>,
    /// `authenticate` answered: sessions may open.
    authed: bool,
    /// The final session was asked for.
    final_sent: bool,
    /// The final session's id, once it answered.
    final_id: Option<String>,
    /// Lists from sessions not known yet (the final one's may come before
    /// its answer), at most [`MAX_EARLY`].
    early: Vec<(String, Value)>,
    /// Skills from other CLIs' folders it lists too, once copied: the
    /// listing then comes from a second session ([`PROBE_FINAL`]).
    prep: Option<skills::Prep>,
}

/// What a probe's output asks of its skills preparation, in order.
#[derive(Debug, PartialEq)]
enum ProbeSkills {
    /// A throwaway session answered `session/new` (its result).
    Opened(Value),
    /// A throwaway session listed (its id, if it said, and the update).
    Listed(Option<String>, Value),
}

/// What [`ProjectProbe::step`] found in its output.
#[derive(Debug, Default)]
struct ProbeStep {
    /// Requests to send.
    writes: Vec<Value>,
    skills: Vec<ProbeSkills>,
    /// It has its list (in `commands`), or failed: report and end it.
    done: bool,
    /// What's odd about that list, to log (see `Prep::check`).
    odd: Vec<String>,
}

/// A list's names and descriptions.
fn listed(commands: &[CommandInfo]) -> Vec<(String, String)> {
    commands.iter().map(|c| (c.name.clone(), c.description.clone())).collect()
}

impl ProjectProbe {
    fn session_request(&self, id: u64) -> Value {
        let session = object([
            ("cwd", string(&self.cwd)),
            ("mcpServers", Value::Array(Vec::new())),
            ("additionalDirectories", Value::Array(self.dirs.iter().map(|d| string(d)).collect())),
        ]);
        acp::request(id, "session/new", session)
    }

    /// The session opened once its skills are ready.
    fn final_request(&self) -> Value {
        self.session_request(PROBE_FINAL)
    }

    /// Read `lines` of its output: `initialize` (1), `authenticate` (2),
    /// the first `session/new` ([`PROBE_BASE`]); with skills to pass on,
    /// that one is a throwaway whose list is what `agy` has, and the list
    /// comes from [`PROBE_FINAL`]'s, opened once they're ready. Nothing a
    /// throwaway session says counts once it's known.
    fn step(&mut self, lines: Vec<String>, auth_method: &str) -> ProbeStep {
        let mut step = ProbeStep::default();
        for line in lines {
            let Some(message) = Value::parse(&line) else { continue };
            let preparing = self.prep.as_ref().is_some_and(|p| !p.done());
            if message.get("method").and_then(Value::as_str) == Some("session/update") {
                let params = message.get("params");
                let from = params.and_then(|p| str_field(p, "sessionId"));
                let Some(update) = params.and_then(|p| p.get("update")).filter(|u| {
                    str_field(u, "sessionUpdate").as_deref() == Some("available_commands_update")
                }) else {
                    continue;
                };
                if preparing {
                    step.skills.push(ProbeSkills::Listed(from, update.clone()));
                    continue;
                }
                if let Some(prep) = &self.prep {
                    // Only the final session's list counts: one that comes
                    // before its id is known waits for it.
                    if prep.is_base(from.as_deref()) {
                        continue;
                    }
                    match (from, &self.final_id) {
                        (Some(from), Some(id)) if from == *id => {}
                        (Some(from), None) => {
                            if self.early.len() < MAX_EARLY {
                                self.early.push((from, update.clone()));
                            }
                            continue;
                        }
                        _ => continue,
                    }
                }
                if self.take_list(update, &mut step) {
                    break;
                }
                continue;
            }
            if message.get("method").is_some() {
                continue;
            }
            let rpc = message.get("id").map(acp::id_key);
            let rpc = rpc.as_deref().and_then(|n| n.parse::<u64>().ok());
            if message.get("error").is_some()
                && (rpc == Some(PROBE_BASE) || rpc == Some(PROBE_FINAL))
            {
                step.done = true;
                break;
            }
            match rpc {
                Some(1) => {
                    step.writes.push(acp::request(
                        2,
                        "authenticate",
                        acp::authenticate(auth_method),
                    ));
                }
                Some(2) => {
                    self.authed = true;
                    // Skills ready already (the deadline): straight to the
                    // final session.
                    if self.prep.as_ref().is_some_and(skills::Prep::done) {
                        self.final_sent = true;
                        step.writes.push(self.final_request());
                    } else {
                        step.writes.push(self.session_request(PROBE_BASE));
                    }
                }
                Some(PROBE_BASE) if self.prep.is_some() => {
                    let result = message.get("result").cloned().unwrap_or(Value::Null);
                    step.skills.push(ProbeSkills::Opened(result));
                }
                Some(PROBE_FINAL) if self.prep.is_some() => {
                    let result = message.get("result");
                    let Some(id) = result.and_then(|r| str_field(r, "sessionId")) else {
                        step.done = true;
                        break;
                    };
                    let early = std::mem::take(&mut self.early);
                    self.final_id = Some(id.clone());
                    for (from, update) in early {
                        if from == id && self.take_list(&update, &mut step) {
                            break;
                        }
                    }
                    if step.done {
                        break;
                    }
                }
                _ => {}
            }
        }
        step
    }

    /// Take `update`'s list as the folder's, if it has one (`agy` lists
    /// its own commands once loaded): whether the probe is done.
    fn take_list(&mut self, update: &Value, step: &mut ProbeStep) -> bool {
        let commands = acp::available_commands(update);
        if commands.is_empty() {
            return false;
        }
        if let Some(prep) = &self.prep {
            step.odd = prep.check(&listed(&commands));
        }
        self.commands = Some(commands);
        step.done = true;
        true
    }

    /// Open the final session, once, after `authenticate` answered (until
    /// then, that answer opens it): whether it's to be sent now.
    fn want_final(&mut self) -> bool {
        if !self.authed || self.final_sent {
            return false;
        }
        self.final_sent = true;
        true
    }
}

struct ImportList {
    lines: Lines,
    said: Vec<String>,
    offers: Vec<hal_import::Offer>,
    next_id: u64,
    list_id: u64,
    pages: usize,
    seen_cursors: BTreeSet<String>,
    timer: String,
}

struct ImportLoad {
    offer: hal_import::Offer,
    lines: Lines,
    said: Vec<String>,
    replay: import::Replay,
    timer: String,
}

/// Persisted across hot reloads so cached offers stay importable and any
/// interrupted `import.list`/`import.load` promise is cleanly settled on `init`.
#[derive(Clone, Debug, Default)]
struct ImportRecovery {
    offers: BTreeMap<String, hal_import::Offer>,
    loading: Vec<String>,
    list_in_flight: bool,
}
persist!(ImportRecovery { offers, loading, list_in_flight });

#[derive(Default)]
struct Antigravity {
    /// Runs `agy update` at launch, daily and on request.
    cli: CliUpdate,
    sessions: BTreeMap<String, Sess>,
    lines: BTreeMap<String, Lines>,
    /// The model probe's output so far, and anything it said that isn't JSON.
    probe: Option<(Lines, Vec<String>)>,
    /// Per-project slash-command probes (`provider.probe-project`).
    project_probes: BTreeMap<String, ProjectProbe>,
    next_project_probe: u64,
    /// Active `import.list` (`session/list`) process.
    import_list: Option<ImportList>,
    /// Cached offers from the last `import.list`, keyed by session id.
    import_offers: BTreeMap<String, hal_import::Offer>,
    /// Queued offer ids waiting for `import.load`.
    import_load_queue: VecDeque<String>,
    /// Active `import.load` (`session/load`) process.
    import_load: Option<ImportLoad>,
    /// The models the probe found, for which effort levels each takes.
    models: Vec<agent::Model>,
    /// The ACP server's version from `initialize`'s `agentInfo.version`.
    version: Option<String>,
    /// Selected ACP auth method id (persisted in `host::kv`).
    auth_method: String,
    /// Auth methods advertised by `initialize` (including terminal login).
    auth_methods: Vec<acp::AuthMethod>,
    /// True when the last probe failed due to missing authentication.
    needs_login: bool,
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
    /// The allowance published from `quota` (readings only: `agy` has no
    /// reset credits).
    allowance: Emitter,
    /// The user turned Antigravity on (in Settings).
    enabled: bool,
    status: Status,
    /// Whether `agy` is installed, once a probe or `provider.detect` found out.
    installed: Option<bool>,
    enable_after_detect: bool,
    /// Why turning Antigravity off was refused (it's the last provider on).
    refused: Option<String>,
    /// This instance's packages of imported skills start with it, so the
    /// clean-up at `init` leaves them alone.
    package_prefix: String,
    next_package: u64,
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[antigravity] events for {session}: {err}"));
    }
}

/// Starts `agy acp` (`$0`, with `$@` its flags) in the thread's folder, adding
/// the git directories outside that folder to the workspace with `--add-dir`.
/// agy's terminal sandbox (auto mode) only lets commands reach the workspace,
/// and git needs both: from a linked worktree, `.git` points into the main
/// checkout's (`fatal: not a git repository: (null)` without it), and from a
/// subfolder, git walks up to the repository's top, so the whole repository
/// opens, on purpose. Except when that top is the home folder or above it (a
/// dotfiles repository): that would open all of home, so git stays broken
/// there. Run by the child, so the lookup costs the plugin nothing; outside a
/// repository, or with git older than 2.31 (no `--path-format`, so the paths
/// aren't absolute), it adds nothing. Paths are physical, as git and the
/// sandbox see them (`/private/tmp`). With [`PACKAGE_ENV`] set, it first
/// makes that package of skills passed on (`skills`) and adds it too.
/// It also adds the temporary folder (`/tmp`, and `/private/tmp` where that
/// is its real path), so scratch work there never asks: Auto mode asks before
/// replacing a file outside the workspace, and a scratch copy needs that.
/// It runs in the checkout, so it finds `agy`, `git` and `mkdir` only in
/// `PATH`'s absolute folders (a `.` or relative entry can't put the
/// checkout's own in their place); `agy` itself gets `PATH` as it was.
const ACP_IN_REPO: &str = r#"
orig=$PATH
safe=
set -f
old_ifs=$IFS
IFS=:
for d in $PATH; do case $d in /*) safe=${safe:+$safe:}$d ;; esac; done
IFS=$old_ifs
set +f
PATH=$safe
agy=
case $0 in
/*) agy=$0 ;;
*/*) ;;
*)
  set -f; IFS=:
  for d in $safe; do
    if [ -f "$d/$0" ] && [ -x "$d/$0" ]; then agy=$d/$0; break; fi
  done
  IFS=$old_ifs; set +f ;;
esac
[ -n "$agy" ] || { echo "$0: not found on PATH" >&2; exit 127; }
if [ -n "${HAL_SKILL_PACKAGE:-}" ]; then
  (umask 077 && mkdir -p "$HAL_SKILL_PACKAGE/.agents/skills") || exit 1
  set -- "$@" --add-dir "$HAL_SKILL_PACKAGE"
  unset HAL_SKILL_PACKAGE
fi
dirs=$(git rev-parse --path-format=absolute --show-toplevel --git-common-dir 2>/dev/null) || dirs=
top=${dirs%%
*}
common=${dirs#*
}
case $top in /*)
  case "$HOME/" in "${top%/}"/*) ;; *) [ "$top" = "$(pwd -P)" ] || set -- "$@" --add-dir "$top" ;; esac
  case "$common/" in "$top"/*) ;; *) set -- "$@" --add-dir "$common" ;; esac
esac
for d in /tmp /private/tmp; do [ -d "$d" ] && set -- "$@" --add-dir "$d"; done
PATH=$orig
exec "$agy" acp "$@"
"#;

/// `agy acp`, with the thread's environment, Halicarnassus's skills dir,
/// the package of skills passed on (`package`, made first) and the
/// repository's git directories ([`ACP_IN_REPO`]).
fn command(config: &StartRequest, package: Option<&str>) -> Spawn {
    let mut cmd: Vec<String> = ["/bin/sh", "-c", ACP_IN_REPO, "agy"].map(str::to_owned).into();
    if let Some(dir) = config.hal.skills_dir.as_deref().filter(|d| !d.is_empty()) {
        cmd.extend(["--add-dir".to_owned(), dir.to_owned()]);
    }
    let spawn = config.env.iter().fold(Spawn::new(cmd).cwd(&config.cwd), |s, (k, v)| s.env(k, v));
    match package {
        Some(package) => spawn.env(PACKAGE_ENV, package),
        None => spawn,
    }
}

/// The app's `hal` CLI, beside its binary: what copies skills passed on
/// (`hal skills stage`). Plugins' processes aren't given `HAL_CLI`.
fn hal_cli() -> String {
    cli_beside(&host::app_info().app_path)
}

/// `hal` beside the app at `app` (a `.app` bundle, or the binary itself).
fn cli_beside(app: &str) -> String {
    let app = app.trim_end_matches('/');
    if app.ends_with(".app") {
        return format!("{app}/Contents/MacOS/hal");
    }
    let exe = if app.ends_with(".exe") { ".exe" } else { "" };
    match app.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/hal{exe}"),
        None => format!("hal{exe}"),
    }
}

/// The app's own skills (`HalTools::skills_dir`), which every session gets.
fn builtin_skills() -> String {
    format!("{}/agent-skills", host::app_info().data_dir)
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

fn offset_key(id: &str) -> String {
    format!("{OFFSET_PREFIX}{id}")
}

#[cfg(not(test))]
mod state {
    use super::*;

    pub fn load_sessions() -> BTreeMap<String, Sess> {
        session::load(SESSIONS).unwrap_or_default()
    }

    pub fn save_sessions(sessions: &BTreeMap<String, Sess>) {
        session::save(SESSIONS, sessions);
    }

    pub fn load_offset(id: &str) -> Option<u64> {
        session::get(&offset_key(id))?.parse().ok()
    }

    pub fn save_offset(id: &str, offset: u64) {
        session::set(&offset_key(id), &offset.to_string());
    }

    pub fn clear_offset(id: &str) {
        session::remove(&offset_key(id));
    }
}

#[cfg(test)]
mod state {
    use std::cell::RefCell;

    use hal_sdk::json::Persist;

    use super::*;

    #[derive(Default)]
    pub struct Store {
        pub map: BTreeMap<String, String>,
        pub sessions_saves: usize,
        pub offset_writes: usize,
        pub bytes_written: usize,
    }

    thread_local! {
        static STORE: RefCell<Store> = RefCell::new(Store::default());
    }

    pub fn reset() {
        STORE.with(|s| *s.borrow_mut() = Store::default());
    }

    pub fn get(key: &str) -> Option<String> {
        STORE.with(|s| s.borrow().map.get(key).cloned())
    }

    pub fn set_raw(key: &str, value: &str) {
        STORE.with(|s| s.borrow_mut().map.insert(key.to_owned(), value.to_owned()));
    }

    pub fn stats() -> (usize, usize, usize) {
        STORE.with(|s| {
            let s = s.borrow();
            (s.sessions_saves, s.offset_writes, s.bytes_written)
        })
    }

    pub fn load_sessions() -> BTreeMap<String, Sess> {
        get(SESSIONS)
            .and_then(|text| Value::parse(&text))
            .and_then(|v| BTreeMap::<String, Sess>::from_json(&v))
            .unwrap_or_default()
    }

    pub fn save_sessions(sessions: &BTreeMap<String, Sess>) {
        let encoded = sessions.to_json().to_string();
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.sessions_saves += 1;
            s.bytes_written += encoded.len();
            s.map.insert(SESSIONS.to_owned(), encoded);
        });
    }

    pub fn load_offset(id: &str) -> Option<u64> {
        get(&offset_key(id))?.parse().ok()
    }

    pub fn save_offset(id: &str, offset: u64) {
        let key = offset_key(id);
        let value = offset.to_string();
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.offset_writes += 1;
            s.bytes_written += value.len();
            s.map.insert(key, value);
        });
    }

    pub fn clear_offset(id: &str) {
        let key = offset_key(id);
        STORE.with(|s| {
            s.borrow_mut().map.remove(&key);
        });
    }
}

impl Antigravity {
    fn save(&self) {
        state::save_sessions(&self.sessions);
    }

    fn load_sessions(&mut self) {
        self.sessions = state::load_sessions();
        for (id, sess) in &mut self.sessions {
            if let Some(offset) = state::load_offset(id) {
                sess.offset = offset;
            }
        }
    }

    /// Serialize in-progress streaming messages (`open`) across hot-swap / `hal restart`.
    /// Kept out of `Sess` persistence so streaming chunks never serialize `open`.
    fn save_open(&self) -> Option<String> {
        let open: BTreeMap<String, Open> = self
            .sessions
            .iter()
            .filter_map(|(id, sess)| sess.open.clone().map(|o| (id.clone(), o)))
            .collect();
        (!open.is_empty()).then(|| json::Persist::to_json(&open).to_string())
    }

    /// Restore in-progress streaming messages carried across hot-swap / `hal restart`.
    fn restore_open(&mut self, previous: Option<&str>) {
        let Some(raw) = previous else { return };
        let Some(open) = Value::parse(raw)
            .and_then(|v| <BTreeMap<String, Open> as json::Persist>::from_json(&v))
        else {
            return;
        };
        for (id, open) in open {
            if let Some(sess) = self.sessions.get_mut(&id) {
                sess.open = Some(open);
            }
        }
    }

    fn write(id: &str, message: &Value) -> Result<(), String> {
        process::write(id, &format!("{message}\n"))
    }

    /// Send a request, remembering what it's for. Returns its id.
    fn request(
        &mut self,
        id: &str,
        purpose: &str,
        method: &str,
        params: Value,
    ) -> Result<u64, String> {
        let n = {
            let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
            sess.next_id += 1;
            sess.next_id
        };
        Self::write(id, &acp::request(n, method, params))?;
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.pending.insert(n.to_string(), purpose.to_owned());
        }
        Ok(n)
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        if config.fork_session {
            return Err("Antigravity can't fork a conversation: start a new thread instead.".into());
        }
        let old = self.sessions.get_mut(id).and_then(|old| old.prep.take());
        self.drop_package(id, old);
        let prep = config.hal.imported_skills.clone().and_then(|imports| {
            let (package, staging) = self.new_package(id);
            skills::Prep::new(package, staging, Some(imports))
        });
        let package = prep.as_ref().map(|p| p.package.as_str());
        command(config, package).start(id)?;
        self.lines.remove(id);
        state::clear_offset(id);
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
                prep,
                own_catalog: config.hal.imported_skills.is_some(),
                ..Sess::default()
            },
        );
        if let Err(err) = self.open(id, config) {
            // Half started: nothing would ever answer it.
            self.stop(id);
            return Err(err);
        }
        self.begin_prep(id);
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    // ---- Skills from other CLIs' folders (`skills`) --------------------------------

    /// A fresh package folder for `owner`'s process, and where it's staged.
    fn new_package(&mut self, owner: &str) -> (String, String) {
        self.next_package += 1;
        let data = host::app_info().data_dir;
        let name = skills::package_name(&self.package_prefix, owner, self.next_package);
        (
            format!("{}/{name}", skills::packages_root(&data)),
            format!("{}/{name}", skills::staging_root(&data)),
        )
    }

    /// Start preparing `owner`'s skills: the deadline, and reading `agy`'s
    /// settings if the checkout's trust matters. A reader that doesn't
    /// start counts as untrusted.
    fn begin_prep(&mut self, owner: &str) {
        let Some(prep) = self.prep_mut(owner) else { return };
        let token = skills::timer(skills::PREP, owner, &prep.package);
        host::set_timer(skills::PREP_TIMEOUT_MS, &token);
        if !prep.needs_trust() {
            return;
        }
        let settings = skills::settings_file(&host::home_dir());
        let id = format!("{}{owner}", skills::TRUST);
        if let Err(err) = Spawn::new(skills::command(&["trust", &settings])).start(&id) {
            host::log(&format!("[antigravity] reading agy's settings: {err}"));
            let next = self.prep_mut(owner).map(|p| p.set_trust(None));
            if let Some(next) = next {
                self.prep_next(owner, next);
            }
        }
    }

    /// After a reload: carry on with each running session's unfinished
    /// prep. Timers didn't survive, and a helper may be gone.
    fn resume_preps(&mut self) {
        let running: Vec<String> =
            process::list().into_iter().filter(|p| p.running).map(|p| p.id).collect();
        let owners: Vec<String> = self
            .sessions
            .iter()
            .filter(|(id, s)| running.contains(id) && s.prep.as_ref().is_some_and(|p| !p.done()))
            .map(|(id, _)| id.clone())
            .collect();
        for owner in owners {
            let has = |kind: &str| running.contains(&format!("{kind}{owner}"));
            let (trust, copy, withdraw) =
                (has(skills::TRUST), has(skills::COPY), has(skills::WITHDRAW));
            let Some(prep) = self.prep_mut(&owner) else { continue };
            let package = prep.package.clone();
            let next = match prep.phase {
                skills::Phase::Choosing if prep.needs_trust() && !trust => {
                    self.begin_prep(&owner);
                    continue;
                }
                // A copier lost with the reload may have published: withdraw.
                skills::Phase::Copying if !copy => prep.give_up(),
                skills::Phase::Withdrawing if !withdraw => prep.withdraw_again(),
                skills::Phase::Withdrawing => {
                    let token = skills::timer(skills::WITHDRAW, &owner, &package);
                    host::set_timer(skills::WITHDRAW_TIMEOUT_MS, &token);
                    skills::Next::Wait
                }
                _ => skills::Next::Wait,
            };
            host::set_timer(
                skills::PREP_TIMEOUT_MS,
                &skills::timer(skills::PREP, &owner, &package),
            );
            self.prep_next(&owner, next);
        }
    }

    /// Remove `folders` in a helper process.
    fn remove_folders(&mut self, folders: &[&str]) {
        self.next_package += 1;
        let id = format!("{}{}-{}", skills::REMOVE, self.package_prefix, self.next_package);
        let mut args = vec!["remove"];
        args.extend(folders);
        if let Err(err) = Spawn::new(skills::command(&args)).start(&id) {
            host::log(&format!("[antigravity] removing imported skills: {err}"));
        }
    }

    /// Nothing uses `prep`'s package any more: stop its helpers and remove it.
    fn drop_package(&mut self, owner: &str, prep: Option<skills::Prep>) {
        let Some(prep) = prep else { return };
        for helper in [skills::TRUST, skills::COPY, skills::WITHDRAW] {
            let id = format!("{helper}{owner}");
            process::kill(&id);
            process::forget(&id);
        }
        self.remove_folders(&[&prep.package, &prep.staging]);
    }

    /// Remove the packages no running session of ours uses, left by an
    /// earlier instance (a crash, a reload, a restart). Only what's older
    /// than the clean itself goes, and never this instance's.
    fn clean_packages(&self, processes: &[ProcessInfo]) {
        let running = |id: &str| processes.iter().any(|p| p.id == id && p.running);
        let data = host::app_info().data_dir;
        let mut args = vec![
            "clean".to_owned(),
            skills::packages_root(&data),
            skills::staging_root(&data),
            self.package_prefix.clone(),
        ];
        args.extend(
            self.sessions
                .iter()
                .filter(|(id, _)| running(id))
                .filter_map(|(_, s)| s.prep.as_ref())
                .filter_map(|p| p.package.rsplit('/').next().map(str::to_owned)),
        );
        let id = format!("{}-{}", skills::CLEAN, self.package_prefix);
        if let Err(err) = Spawn::new(skills::command(&args)).start(&id) {
            host::log(&format!("[antigravity] cleaning up imported skills: {err}"));
        }
    }

    /// The prep of `owner` (a session or a probe).
    fn prep_mut(&mut self, owner: &str) -> Option<&mut skills::Prep> {
        match self.sessions.get_mut(owner) {
            Some(sess) => sess.prep.as_mut(),
            None => self.project_probes.get_mut(owner).and_then(|p| p.prep.as_mut()),
        }
    }

    /// Carry on with `owner`'s prep: run a helper, or open its real session.
    fn prep_next(&mut self, owner: &str, next: skills::Next) {
        if let Some(prep) = self.prep_mut(owner) {
            for line in std::mem::take(&mut prep.logs) {
                host::log(&format!("[antigravity] imported skills: {line}"));
            }
        }
        match next {
            skills::Next::Wait => {}
            skills::Next::Run(args) => {
                let withdraw = args.first().is_some_and(|a| a == "withdraw");
                let kind = if withdraw { skills::WITHDRAW } else { skills::COPY };
                let id = format!("{kind}{owner}");
                process::forget(&id);
                let mut spawn = Spawn::new(skills::command(&args));
                if !withdraw {
                    // The copier: the app's CLI, in the app's data folder.
                    spawn = spawn
                        .env("HAL_CLI", &hal_cli())
                        .env("HAL_DATA_DIR", &host::app_info().data_dir);
                }
                // Saved first: a reload while it runs knows what it was.
                self.save();
                if withdraw && let Some(prep) = self.prep_mut(owner) {
                    let token = skills::timer(skills::WITHDRAW, owner, &prep.package);
                    host::set_timer(skills::WITHDRAW_TIMEOUT_MS, &token);
                }
                if let Err(err) = spawn.start(&id) {
                    host::log(&format!("[antigravity] imported skills: {err}"));
                    let next = self
                        .prep_mut(owner)
                        .map(|p| if withdraw { p.withdrawn("") } else { p.not_copied() });
                    if let Some(next) = next {
                        self.prep_next(owner, next);
                    }
                }
            }
            skills::Next::Stop => {
                // What's in the package can't be vouched for: no session
                // may open with it. Its exit cleans up.
                process::kill(owner);
                self.save();
            }
            skills::Next::Open => {
                // Nothing left to publish: what's staged goes.
                if let Some(staging) = self.prep_mut(owner).map(|p| p.staging.clone()) {
                    self.remove_folders(&[&staging]);
                }
                if let Some(sess) = self.sessions.get_mut(owner) {
                    if sess.skills_ready() {
                        let events = self.advance_open(owner);
                        emit(owner, &events);
                    }
                    self.save();
                } else {
                    self.open_probe_final(owner);
                }
            }
        }
    }

    /// `owner`'s prep gives up (the deadline, a failure): what's published
    /// stays, the rest goes.
    fn prep_give_up(&mut self, owner: &str, why: &str) {
        let Some(prep) = self.prep_mut(owner) else { return };
        // Done, or withdrawing (which has its own deadline): nothing to do,
        // and a running withdrawal is left to finish.
        if prep.done() || prep.phase == skills::Phase::Withdrawing {
            return;
        }
        // A throwaway session that never listed is still open.
        let close = if prep.taken.is_none() { prep.bases.clone() } else { Vec::new() };
        let next = prep.give_up();
        host::log(&format!("[antigravity] imported skills: {why}"));
        // A late trust answer or copy record mustn't count: stop both (a
        // withdrawal has its own id and isn't one of them).
        for helper in [skills::TRUST, skills::COPY] {
            let id = format!("{helper}{owner}");
            process::kill(&id);
            process::forget(&id);
        }
        self.close_bases(owner, &close);
        self.prep_next(owner, next);
    }

    /// A skills helper process ended (`id`): read what it said.
    fn helper_exited(&mut self, id: &str) {
        let output = Output::new(id).read();
        process::forget(id);
        if let Some(owner) = id.strip_prefix(skills::TRUST) {
            let text = String::from_utf8_lossy(&output);
            let read = Some(text.as_ref()).filter(|o| !o.is_empty());
            if let Some(next) = self.prep_mut(owner).map(|p| p.set_trust(read)) {
                self.prep_next(owner, next);
            }
        } else if let Some(owner) = id.strip_prefix(skills::WITHDRAW) {
            let text = String::from_utf8_lossy(&output);
            if let Some(next) = self.prep_mut(owner).map(|p| p.withdrawn(&text)) {
                self.prep_next(owner, next);
            }
        } else if let Some(owner) = id.strip_prefix(skills::COPY)
            && let Some(next) = self.prep_mut(owner).map(|p| p.copied(&output))
        {
            self.prep_next(owner, next);
        }
    }

    /// The throwaway session `from` of `owner` listed what `agy` has:
    /// close it and choose. `agy` may list before it answers `session/new`.
    fn base_listed(&mut self, owner: &str, from: Option<String>, update: &Value) {
        let names: Vec<String> =
            acp::available_commands(update).into_iter().map(|c| c.name).collect();
        // Not loaded yet: `agy` always lists its own commands.
        if names.is_empty() {
            return;
        }
        let Some(prep) = self.prep_mut(owner) else { return };
        let (next, close) = prep.listed(from, names);
        self.close_bases(owner, &close);
        self.prep_next(owner, next);
    }

    /// A throwaway session of `owner` answered `session/new` (`result`).
    fn base_opened(&mut self, owner: &str, result: &Value) {
        let Some(base) = str_field(result, "sessionId") else { return };
        let Some(prep) = self.prep_mut(owner) else { return };
        if prep.base_opened(&base) {
            self.close_bases(owner, &[base]);
        }
    }

    fn close_bases(&mut self, owner: &str, bases: &[String]) {
        for base in bases {
            let close = object([("sessionId", string(base))]);
            let sent = if self.sessions.contains_key(owner) {
                self.request(owner, "skills-close", "session/close", close).map(drop)
            } else {
                Self::write(owner, &acp::request(PROBE_CLOSE, "session/close", close))
            };
            if let Err(err) = sent {
                host::log(&format!("[antigravity] closing a session: {err}"));
            }
        }
    }

    /// Log what's odd about the real session's list (see `Prep::check`).
    fn check_listed(prep: &skills::Prep, commands: &[CommandInfo]) {
        for odd in prep.check(&listed(commands)) {
            host::log(&format!("[antigravity] imported skills: {odd}"));
        }
    }

    /// Log in and open (or pick up) the session in a process just started.
    /// `agy acp` handles each JSON-RPC request in its own goroutine, so we wait
    /// for each startup step before sending the next.
    fn open(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        let mut params = BTreeMap::from([
            ("cwd".to_owned(), string(&config.cwd)),
            ("mcpServers".to_owned(), Value::Array(vec![acp::mcp_server(&config.hal.mcp)])),
        ]);
        let package = self.sessions.get(id).and_then(|s| s.prep.as_ref()).map(|p| &p.package);
        let dirs: Vec<Value> = config
            .hal
            .skills_dir
            .iter()
            .filter(|d| !d.is_empty())
            .chain(package)
            // Its project's extra folders, for new and resumed sessions alike.
            .chain(&config.dirs)
            .map(|d| string(d))
            .collect();
        let dirs = Value::Array(dirs);
        if dirs.as_array().is_some_and(|d| !d.is_empty()) {
            params.insert("additionalDirectories".into(), dirs.clone());
        }
        // With skills to pass on, a throwaway session first lists what
        // `agy` has, while the package is empty (`skills::Prep`).
        let base = package.is_some().then(|| RpcStep {
            purpose: "skills-base".into(),
            method: "session/new".into(),
            params: object([
                ("cwd", string(&config.cwd)),
                ("mcpServers", Value::Array(Vec::new())),
                ("additionalDirectories", dirs),
            ]),
        });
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
        let auth = acp::authenticate(&self.auth_method);
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.open_steps = std::iter::once(RpcStep {
                purpose: "authenticate".into(),
                method: "authenticate".into(),
                params: auth,
            })
            .chain(base)
            .chain([RpcStep {
                purpose: "session".into(),
                method: method.into(),
                params: Value::Object(params),
            }])
            .collect();
        }
        self.request(id, "initialize", "initialize", acp::initialize()).map(drop)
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
                failed_turn(error)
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
        .map(drop)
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
        // How many options from the front of the queue were tried: the ones
        // that failed, and the one that went out. They leave it together.
        let mut taken = 0;
        loop {
            let next = match self.sessions.get(id) {
                Some(sess)
                    if sess.session.is_some() && !sess.pending.values().any(|p| p == "config") =>
                {
                    sess.config_queue.get(taken).cloned()
                }
                _ => None,
            };
            let Some((option, value)) = next else {
                break;
            };
            taken += 1;
            match self.set_option(id, &option, &value) {
                Ok(()) => break,
                Err(error) => {
                    events.push(Event::CommandFailed { command: "set_config".into(), error });
                }
            }
        }
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.config_queue.drain(..taken);
        }
        events
    }

    /// Start a turn with these messages (the app's content blocks each), or
    /// steer the one running.
    fn prompt(&mut self, id: &str, messages: &[Vec<Value>]) -> Result<Vec<Event>, String> {
        let session = self
            .sessions
            .get(id)
            .and_then(|s| s.session.clone())
            .ok_or("Antigravity has no session yet.")?;
        let blocks: Vec<Value> = messages.iter().flat_map(|m| acp::prompt(m)).collect();
        let echo: Vec<String> = messages.iter().map(|m| acp::text_of(m)).collect();
        let params = object([("sessionId", string(&session)), ("prompt", Value::Array(blocks))]);
        let newest = self.request(id, "prompt", "session/prompt", params)?;
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.steer(&newest.to_string());
            sess.prompting = true;
        }
        // They join the transcript here: a new turn reads them now, and a
        // steered one at its next step, which `agy` doesn't report.
        Ok(vec![Event::UserEcho { text: echo.join("\n") }])
    }

    /// Start a turn or steer the running one, or wait for the session or
    /// pending config.
    fn send(&mut self, id: &str, content: Vec<Value>) -> Result<Vec<Event>, String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        if sess.session.is_none() {
            if !sess.starting() {
                // The host counts the thread as running once a send is
                // accepted: only a Result ends that.
                let error = "Antigravity has no session to run this in: opening it failed.";
                return Ok(failed_turn(error.to_owned()));
            }
            sess.queued.push(content);
            return Ok(Vec::new());
        }
        if sess.configuring() || sess.cancelling {
            sess.queued.push(content);
            return Ok(Vec::new());
        }
        self.prompt(id, &[content])
    }

    /// Everything that waited, as the next turn or a steer.
    fn flush(&mut self, id: &str) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        if sess.session.is_none() || sess.configuring() || sess.cancelling || sess.queued.is_empty()
        {
            return Vec::new();
        }
        let steering = sess.prompting;
        let messages = std::mem::take(&mut sess.queued);
        self.prompt(id, &messages).unwrap_or_else(|error| {
            if steering {
                // The running turn goes on: only this send failed.
                vec![Event::CommandFailed { command: "send".into(), error }]
            } else {
                failed_turn(error)
            }
        })
    }

    fn command(&mut self, id: &str, command: Command) -> Result<Vec<Event>, String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let mut events = Vec::new();
        match command {
            Command::Send { content } => events = self.send(id, content)?,
            Command::Interrupt => match sess.stop_plan() {
                StopPlan::Cancel => {
                    let session = sess.session.clone().unwrap_or_default();
                    let params = object([("sessionId", string(&session))]);
                    Self::write(id, &acp::notification("session/cancel", params))?;
                    sess.cancelling = true;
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
        let prep = self.sessions.remove(id).and_then(|s| s.prep);
        self.drop_package(id, prep);
        self.lines.remove(id);
        state::clear_offset(id);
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
        if read.is_empty() {
            return;
        }
        let start = lines.start();
        let events = self.process_lines(id, &read, start);
        emit(id, &events);
    }

    fn process_lines(&mut self, id: &str, read: &[String], start: u64) -> Vec<Event> {
        if read.is_empty() || !self.sessions.contains_key(id) {
            return Vec::new();
        }
        let mut events = Vec::new();
        let mut dirty = false;
        for line in read.iter().filter(|l| !l.trim().is_empty()) {
            match Value::parse(line) {
                Some(message) => {
                    let (msg_events, msg_dirty) = self.message(id, &message);
                    events.extend(msg_events);
                    dirty |= msg_dirty;
                }
                // stderr shares the pipe.
                None => events.push(Event::Stderr { line: line.clone() }),
            }
        }
        if let Some(sess) = self.sessions.get_mut(id)
            && start != sess.offset
        {
            sess.offset = start;
            state::save_offset(id, start);
        }
        if dirty {
            self.save();
        }
        events
    }

    /// One message from the agent: a response, a request or a notification.
    /// Returns the emitted events and whether persisted session state changed.
    fn message(&mut self, id: &str, message: &Value) -> (Vec<Event>, bool) {
        let rpc_id = message.get("id");
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").unwrap_or(&Value::Null);
        match (rpc_id, method) {
            (Some(rpc_id), None) => (self.response(id, rpc_id, message), true),
            (Some(rpc_id), Some(method)) => {
                (self.agent_request(id, rpc_id.clone(), method, params), true)
            }
            (None, Some("session/update")) => {
                let is_chunk = params
                    .get("update")
                    .and_then(|u| u.get("sessionUpdate"))
                    .and_then(Value::as_str)
                    .is_some_and(|k| k == "agent_message_chunk" || k == "agent_thought_chunk");
                let prev = self.sessions.get(id).map(|s| (s.messages, s.early.len()));
                let events = self.update(id, params);
                let dirty =
                    !is_chunk || self.sessions.get(id).map(|s| (s.messages, s.early.len())) != prev;
                (events, dirty)
            }
            _ => (Vec::new(), false),
        }
    }

    fn response(&mut self, id: &str, rpc_id: &Value, message: &Value) -> Vec<Event> {
        let key = acp::id_key(rpc_id);
        let session =
            self.sessions.get(id).and_then(|s| s.pending.get(&key)).is_some_and(|p| p == "session");
        let mut events = self.respond(id, rpc_id, message);
        // The real session is known now: what it said first counts.
        if session && let Some(sess) = self.sessions.get_mut(id) {
            let early = std::mem::take(&mut sess.early);
            if sess.session.is_some() {
                for params in early {
                    events.extend(self.update(id, &params));
                }
            }
        }
        events
    }

    #[expect(clippy::too_many_lines, reason = "one arm per request purpose")]
    fn respond(&mut self, id: &str, rpc_id: &Value, message: &Value) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let Some(purpose) = sess.pending.remove(&acp::id_key(rpc_id)) else {
            return Vec::new();
        };
        let result = message.get("result").unwrap_or(&Value::Null);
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
                        failed_turn(error)
                    };
                    process::kill(id);
                    events
                }
                // The turn goes on under the steer that took it over.
                "steered" => {
                    host::log(&format!("[antigravity] steered prompt: {error}"));
                    Vec::new()
                }
                // A steer refused: the turn goes on under the earlier
                // prompt, if it hasn't been answered.
                "prompt" if sess.pending.values().any(|p| p == "steered") => {
                    let earlier = sess
                        .pending
                        .iter_mut()
                        .filter(|(_, p)| *p == "steered")
                        .max_by_key(|(n, _)| n.parse::<u64>().unwrap_or(0));
                    if let Some((_, purpose)) = earlier {
                        "prompt".clone_into(purpose);
                    }
                    let error =
                        format!("{error} The message didn't reach the agent: send it again.");
                    vec![Event::CommandFailed { command: "send".into(), error }]
                }
                "prompt" => {
                    let mut events = sess.end_turn("failed");
                    events.extend(failed_turn(error));
                    events.extend(self.flush(id));
                    events
                }
                // No list of what `agy` has: open without imports.
                "skills-base" => {
                    self.prep_give_up(id, &format!("listing agy's skills: {error}"));
                    Vec::new()
                }
                "skills-close" => Vec::new(),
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
            "initialize" => {
                if let Some(version) = acp::agent_version(result) {
                    self.version = Some(version);
                }
                self.advance_open(id)
            }
            "authenticate" => self.advance_open(id),
            "skills-base" => {
                self.base_opened(id, result);
                Vec::new()
            }
            "session" => {
                let session = str_field(result, "sessionId").or_else(|| sess.resume.take());
                sess.session.clone_from(&session);
                sess.current_model = acp::option_value(result, "model");
                let need_model = sess
                    .model
                    .as_deref()
                    .is_some_and(|m| acp::option_value(result, "model").as_deref() != Some(m));
                let need_effort = sess.effort.as_deref().is_some_and(|e| {
                    need_model || acp::option_value(result, "thought_level").as_deref() != Some(e)
                });
                let need_mode = sess.mode.is_some_and(|m| {
                    acp::option_value(result, "mode").as_deref() != Some(acp::mode_id(m))
                });
                let reported_model = if need_model {
                    sess.model.clone()
                } else {
                    sess.current_model.clone().or_else(|| sess.model.clone())
                };
                let mut events: Vec<Event> = session
                    .map(|session_id| Event::SessionInfo {
                        session_id,
                        cwd: Some(sess.cwd.clone()),
                        model: reported_model,
                        permission_mode: sess.mode,
                        skills: sess.skills.clone(),
                    })
                    .into_iter()
                    .collect();
                events.extend(self.apply_settings(id, need_model, need_effort, need_mode));
                events.extend(self.flush(id));
                events
            }
            "config" => {
                let mut changed = false;
                if let Some(model) = acp::option_value(result, "model")
                    && sess.current_model.as_deref() != Some(model.as_str())
                {
                    sess.current_model = Some(model);
                    changed = true;
                }
                let mut events = Vec::new();
                let still_configuring = sess.configuring();
                if (!still_configuring || changed)
                    && let Some(info) = sess.session_info()
                {
                    events.push(info);
                }
                events.extend(self.pump_config(id));
                events.extend(self.flush(id));
                events
            }
            // A prompt a steer took over: `agy` answers it at once, and the
            // turn goes on under the steer. Only its tokens count.
            "steered" => {
                let model = sess.current_model.clone().unwrap_or_else(|| NAME.to_owned());
                if let Some(usage) = acp::turn_usage(result, &model) {
                    add_usage(&mut sess.steered_usage, usage);
                }
                Vec::new()
            }
            "prompt" => {
                let turn_result = acp::turn_result(result);
                let child_status = match turn_result.subtype.as_str() {
                    "success" => "completed",
                    "error_during_execution" => "stopped",
                    _ => "failed",
                };
                let mut models = std::mem::take(&mut sess.steered_usage);
                let mut events = sess.end_turn(child_status);
                let model = sess.current_model.clone().unwrap_or_else(|| NAME.to_owned());
                if let Some(usage) = acp::turn_usage(result, &model) {
                    add_usage(&mut models, usage);
                }
                if !models.is_empty() {
                    events.push(Event::TurnUsage { models });
                }
                events.push(Event::Result(turn_result));
                // Messages held back (sent after a Stop, or while config
                // applied) start the next turn.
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
                if let Some(tool_id) = request.tool_use_id.as_deref()
                    && acp::split_child_tool_id(tool_id).is_some()
                {
                    sess.children.mark_prompted(tool_id);
                }
                sess.approvals.insert(ours, (rpc_id, params.clone()));
                events.push(Event::PermissionRequest(request));
            }
            None => reply(&acp::response(rpc_id, acp::permission_answer(None))),
        }
        events
    }

    /// A `session/update`: the turn streaming, plus commands and live config sync.
    fn update(&mut self, id: &str, params: &Value) -> Vec<Event> {
        // While skills are prepared, only throwaway sessions run, and
        // nothing they say counts later; after, only the real session does.
        if let Some(sess) = self.sessions.get(id)
            && let Some(prep) = &sess.prep
        {
            let from = str_field(params, "sessionId");
            if !prep.done() {
                if let Some(update) = params.get("update")
                    && str_field(update, "sessionUpdate").as_deref()
                        == Some("available_commands_update")
                {
                    self.base_listed(id, from, update);
                }
                return Vec::new();
            }
            // Only the real session counts; until it answers `session/new`
            // its id isn't known, so what comes first waits for it.
            let known = sess.session.as_deref().or(sess.resume.as_deref());
            match (from.as_deref(), known) {
                (Some(from), Some(known)) if from == known => {}
                (Some(from), None) if !prep.is_base(Some(from)) => {
                    if let Some(sess) = self.sessions.get_mut(id)
                        && sess.early.len() < MAX_EARLY
                    {
                        sess.early.push(params.clone());
                    }
                    return Vec::new();
                }
                _ => return Vec::new(),
            }
        }
        let models = self.models.clone();
        let version = self.version.clone();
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
            Some("available_commands_update") => {
                let commands = acp::available_commands(update);
                if commands.is_empty() || commands == sess.commands {
                    return Vec::new();
                }
                let skills = acp::skill_names(&commands);
                // The first list always goes out whole, empty or not, so the
                // app stops offering what another process had.
                let skills_changed = skills != sess.skills || !sess.skills_sent;
                if !sess.skills_sent
                    && let Some(prep) = &sess.prep
                {
                    Self::check_listed(prep, &commands);
                }
                sess.skills_sent = true;
                sess.commands.clone_from(&commands);
                sess.skills = skills;
                // Given skills to pass on, the folder's commands are its
                // probes' (given the newest skills), and this session's
                // skills are its own.
                let commands = if sess.own_catalog { Vec::new() } else { commands };
                let mut events = vec![Event::Initialized { models, commands, version }];
                if skills_changed && let Some(info) = sess.session_info() {
                    events.push(info);
                }
                if skills_changed && sess.own_catalog {
                    events.push(Event::Skills { names: sess.skills.clone() });
                }
                events
            }
            Some("current_mode_update") => {
                if sess.configuring() {
                    return Vec::new();
                }
                let Some(mode_id) = str_field(update, "currentModeId") else {
                    return Vec::new();
                };
                let Some(next) = acp::merged_mode(sess.mode, &mode_id) else {
                    return Vec::new();
                };
                if sess.mode == Some(next) {
                    return Vec::new();
                }
                sess.mode = Some(next);
                sess.session_info().into_iter().collect()
            }
            Some("config_option_update") => {
                if sess.configuring() {
                    return Vec::new();
                }
                let mut changed = false;
                if let Some(model) = acp::option_value(update, "model")
                    && sess.current_model.as_deref() != Some(model.as_str())
                {
                    sess.current_model = Some(model.clone());
                    sess.model = Some(model);
                    changed = true;
                }
                if let Some(effort) = acp::option_value(update, "thought_level")
                    && sess.effort.as_deref() != Some(effort.as_str())
                {
                    sess.effort = Some(effort);
                }
                if let Some(mode_id) = acp::option_value(update, "mode")
                    && let Some(next) = acp::merged_mode(sess.mode, &mode_id)
                    && sess.mode != Some(next)
                {
                    sess.mode = Some(next);
                    changed = true;
                }
                if changed { sess.session_info().into_iter().collect() } else { Vec::new() }
            }
            _ => Vec::new(),
        }
    }

    // ---- On or off -----------------------------------------------------------------

    /// Tell the host what we offer now, and remember it for Settings.
    fn report(&mut self, status: Status, models: Vec<agent::Model>) {
        let note = match &status {
            Status::Off => format!("Off: {}.", agent::turn_on_hint(NAME, ID)),
            Status::Looking => format!("Looking for {NAME}…"),
            Status::Ready(_) => String::new(),
            Status::Unavailable(why) => why.clone(),
        };
        if matches!(status, Status::Ready(_)) {
            self.installed = Some(true);
        }
        let info = ProviderInfo {
            model_prefixes: Vec::new(),
            loading: matches!(status, Status::Looking),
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
            prepares: false,
            off: !self.enabled,
            installed: self.installed,
            imports_skills: true,
            // `session/resume` takes a `cwd`, but agy keeps the session's
            // workspace: the new folder only joins it, and commands still run
            // in the old one.
            cant_move: Some(CANT_MOVE.into()),
            install_url: Some("https://antigravity.google".into()),
            resume_hint: Some("Resumes with agy --conversation".into()),
            icon: Some(ICON.into()),
            diagrams_skill: Some("diagrams".into()),
            // ACP has no `session/fork`: an imported session resumes in place.
            imports_in_place: true,
            sign_in: self.terminal_login_command().into_iter().collect(),
            prices: prices::all(),
            models_dev: vec!["google".into(), "anthropic".into()],
            ..ProviderInfo::default()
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
            self.stop_project_probes();
            self.stop_import(true);
            self.stop_quota();
            self.needs_login = false;
            self.tier = None;
            self.quota = None;
            self.quota_error = None;
            self.report(Status::Off, Vec::new());
            self.publish_allowance();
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
        if let Err(err) = Spawn::new(["agy", "--version"]).start(DETECT) {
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
                self.publish_allowance();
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
        self.needs_login = false;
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
        let start = Spawn::new(["agy", "acp"]).cwd(&hal_sdk::process::temp_dir()).start(PROBE);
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
        let auth_method = self.auth_method.clone();
        let Some((lines, said)) = &mut self.probe else {
            return;
        };
        let mut next_writes = Vec::new();
        let mut done = None;
        let mut init_methods = None;
        let mut init_version = None;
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
                    if let Some(result) = message.get("result") {
                        let methods = acp::auth_methods(result);
                        if !methods.is_empty() {
                            init_methods = Some(methods);
                        }
                        if let Some(version) = acp::agent_version(result) {
                            init_version = Some(version);
                        }
                    }
                    next_writes.push(acp::request(
                        2,
                        "authenticate",
                        acp::authenticate(&auth_method),
                    ));
                }
                Some(2.) => {
                    let session = object([
                        ("cwd", string(&hal_sdk::process::temp_dir())),
                        ("mcpServers", Value::Array(Vec::new())),
                    ]);
                    next_writes.push(acp::request(PROBE_SESSION, "session/new", session));
                }
                Some(id) if id == PROBE_SESSION as f64 => {
                    done = Some(message);
                    break;
                }
                _ => {}
            }
        }
        if let Some(methods) = init_methods {
            self.auth_methods = methods;
        }
        if let Some(version) = init_version {
            self.version = Some(version);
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
                self.needs_login = false;
                let models = acp::models(result);
                self.tier = acp::tier(result);
                self.report(Status::Ready(models.len()), models);
                self.publish_allowance();
                let settings_open =
                    self.settings_view.is_some_and(|id| host::views().iter().any(|v| v.id == id));
                if settings_open && self.quota_stale() {
                    self.fetch_quota();
                }
            }
            (None, error) => {
                let err_text = error.map(error_text);
                self.needs_login = err_text.as_deref() == Some(LOG_IN);
                self.publish_allowance();
                let why = match err_text {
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

    // ---- Per-project slash commands & skills probe --------------------------------

    fn stop_project_probes(&mut self) {
        let ids: Vec<String> = self.project_probes.keys().cloned().collect();
        for id in ids {
            self.drop_project_probe(&id);
        }
    }

    /// List the commands and skills `agy` offers in `cwd`, as a thread's
    /// session would have them: with the app's skills and, given `imports`,
    /// the skills it passes on (`skills::Prep`, as a session does). A probe
    /// running for the folder with the same skills is left to finish; one
    /// with others is replaced.
    fn start_project_probe(
        &mut self,
        cwd: String,
        imports: Option<agent::ImportedSkills>,
    ) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let generation = imports.as_ref().map(|i| i.generation);
        let running: Vec<(String, bool)> = self
            .project_probes
            .iter()
            .filter(|(_, p)| p.cwd == cwd)
            .map(|(id, p)| {
                (id.clone(), p.prep.as_ref().map(|p| p.imports.generation) == generation)
            })
            .collect();
        if running.iter().any(|(_, same)| *same) {
            return Ok(());
        }
        for (id, _) in running {
            self.drop_project_probe(&id);
        }
        let id = format!("{PROJECT_PROBE}{}", self.next_project_probe);
        self.next_project_probe += 1;
        let prep = imports.filter(|i| !i.skills.is_empty()).and_then(|imports| {
            let (package, staging) = self.new_package(&id);
            skills::Prep::new(package, staging, Some(imports))
        });
        let builtin = builtin_skills();
        let mut spawn = Spawn::new(
            ["/bin/sh", "-c", ACP_IN_REPO, "agy", "--add-dir", &builtin].map(str::to_owned),
        )
        .cwd(&cwd);
        let mut dirs = vec![builtin];
        dirs.extend(prep.as_ref().map(|p| p.package.clone()));
        if let Some(prep) = &prep {
            spawn = spawn.env(PACKAGE_ENV, &prep.package);
        }
        spawn.start(&id)?;
        let timer = timer_token(&id);
        // Preparing skills has its own deadline: the probe's starts after.
        let timeout =
            PROJECT_PROBE_TIMEOUT_MS + if prep.is_some() { skills::PREP_TIMEOUT_MS } else { 0 };
        self.project_probes.insert(
            id.clone(),
            ProjectProbe {
                cwd,
                lines: Lines::from_offset(&id, 0),
                commands: None,
                timer: timer.clone(),
                dirs,
                authed: false,
                final_sent: false,
                final_id: None,
                early: Vec::new(),
                prep,
            },
        );
        host::set_timer(timeout, &timer);
        self.begin_prep(&id);
        if let Err(err) = Self::write(&id, &acp::request(1, "initialize", acp::initialize())) {
            host::log(&format!("[antigravity] project probe {id}: {err}"));
            self.finish_project_probe(&id);
        }
        Ok(())
    }

    fn project_probe_output(&mut self, id: &str) {
        let auth_method = self.auth_method.clone();
        let Some(probe) = self.project_probes.get_mut(id) else {
            return;
        };
        let lines = probe.lines.read();
        let step = probe.step(lines, &auth_method);
        for message in &step.writes {
            if let Err(err) = Self::write(id, message) {
                host::log(&format!("[antigravity] project probe {id}: {err}"));
                return self.finish_project_probe(id);
            }
        }
        for event in step.skills {
            match event {
                ProbeSkills::Opened(result) => self.base_opened(id, &result),
                ProbeSkills::Listed(from, update) => self.base_listed(id, from, &update),
            }
        }
        for odd in step.odd {
            host::log(&format!("[antigravity] imported skills: {odd}"));
        }
        if step.done {
            self.finish_project_probe(id);
        }
    }

    /// The probe's skills are ready: open the session that lists them, and
    /// give it the probe's time from now.
    fn open_probe_final(&mut self, id: &str) {
        let Some(probe) = self.project_probes.get_mut(id) else { return };
        if !probe.want_final() {
            return;
        }
        probe.timer = timer_token(id);
        host::set_timer(PROJECT_PROBE_TIMEOUT_MS, &probe.timer);
        if let Err(err) = Self::write(id, &probe.final_request()) {
            host::log(&format!("[antigravity] project probe {id}: {err}"));
            self.finish_project_probe(id);
        }
    }

    /// Stop a probe without reporting it.
    fn drop_project_probe(&mut self, id: &str) {
        if let Some(mut probe) = self.project_probes.remove(id) {
            process::kill(id);
            process::forget(id);
            self.drop_package(id, probe.prep.take());
        }
    }

    fn finish_project_probe(&mut self, id: &str) {
        let Some(mut probe) = self.project_probes.remove(id) else {
            return;
        };
        process::kill(id);
        self.drop_package(id, probe.prep.take());
        if let Some(commands) = probe.commands {
            let skills = acp::skill_names(&commands);
            let slash: Vec<SlashCommand> = commands
                .into_iter()
                .map(|c| SlashCommand {
                    name: c.name,
                    description: c.description,
                    argument_hint: c.argument_hint,
                })
                .collect();
            if let Err(err) = host::agent_project_commands(&probe.cwd, &slash, &skills) {
                host::log(&format!("[antigravity] project commands: {err}"));
            }
        }
    }

    // ---- Importing Antigravity CLI conversations (`session/list` + `session/load`) ---

    fn offer_import(offers: &[hal_import::Offer], complete: bool) {
        if let Err(err) = hal_import::offer(offers, complete) {
            host::log(&format!("[antigravity] import offer: {err}"));
        }
    }

    fn deliver_import(id: &str, result: Result<&hal_import::Conversation, String>) {
        if let Err(err) = hal_import::deliver(id, result) {
            host::log(&format!("[antigravity] import deliver {id}: {err}"));
        }
    }

    fn save_import_state(&self) {
        let mut loading = Vec::new();
        if let Some(active) = &self.import_load {
            loading.push(active.offer.id.clone());
        }
        loading.extend(self.import_load_queue.iter().cloned());
        session::save(
            IMPORT_STATE,
            &ImportRecovery {
                offers: self.import_offers.clone(),
                loading,
                list_in_flight: self.import_list.is_some(),
            },
        );
    }

    fn recover_import_state(&mut self) {
        let saved: ImportRecovery = session::load(IMPORT_STATE).unwrap_or_default();
        if self.enabled {
            self.import_offers = saved.offers;
        } else {
            self.import_offers.clear();
        }
        let had_list_proc = process::is_running(IMPORT_LIST);
        process::kill(IMPORT_LIST);
        process::forget(IMPORT_LIST);
        process::kill(IMPORT_LOAD);
        process::forget(IMPORT_LOAD);
        for id in saved.loading {
            Self::deliver_import(
                &id,
                Err("Antigravity reloaded before the import finished. Try again.".into()),
            );
        }
        if !self.enabled {
            if saved.list_in_flight || had_list_proc {
                Self::offer_import(&[], true);
            }
        } else if saved.list_in_flight || had_list_proc {
            let cached: Vec<hal_import::Offer> = self.import_offers.values().cloned().collect();
            Self::offer_import(&cached, true);
        }
        self.save_import_state();
    }

    fn stop_import(&mut self, clear_offers: bool) {
        let was_listing = self.import_list.take().is_some();
        process::kill(IMPORT_LIST);
        process::forget(IMPORT_LIST);
        if let Some(load) = self.import_load.take() {
            Self::deliver_import(&load.offer.id, Err("Antigravity was turned off.".into()));
        }
        for id in std::mem::take(&mut self.import_load_queue) {
            Self::deliver_import(&id, Err("Antigravity was turned off.".into()));
        }
        process::kill(IMPORT_LOAD);
        process::forget(IMPORT_LOAD);
        if clear_offers {
            self.import_offers.clear();
            Self::offer_import(&[], true);
        } else if was_listing {
            let cached: Vec<hal_import::Offer> = self.import_offers.values().cloned().collect();
            Self::offer_import(&cached, true);
        }
        self.save_import_state();
    }

    fn start_import_list(&mut self) -> Result<(), String> {
        if !self.enabled {
            Self::offer_import(&[], true);
            return Ok(());
        }
        self.import_list = None;
        process::kill(IMPORT_LIST);
        process::forget(IMPORT_LIST);
        Spawn::new(["agy", "acp"]).cwd(&hal_sdk::process::temp_dir()).start(IMPORT_LIST)?;
        let timer = timer_token(IMPORT_LIST);
        self.import_list = Some(ImportList {
            lines: Lines::from_offset(IMPORT_LIST, 0),
            said: Vec::new(),
            offers: Vec::new(),
            next_id: 2,
            list_id: 0,
            pages: 0,
            seen_cursors: BTreeSet::new(),
            timer: timer.clone(),
        });
        host::set_timer(IMPORT_LIST_TIMEOUT_MS, &timer);
        if let Err(err) =
            Self::write(IMPORT_LIST, &acp::request(1, "initialize", acp::initialize()))
        {
            self.import_list = None;
            process::kill(IMPORT_LIST);
            self.save_import_state();
            return Err(err);
        }
        self.save_import_state();
        Ok(())
    }

    fn import_list_output(&mut self) {
        let auth_method = self.auth_method.clone();
        let Some(state) = &mut self.import_list else {
            return;
        };
        let mut next_writes = Vec::new();
        let mut finished = false;
        for line in state.lines.read() {
            let Some(message) = Value::parse(&line) else {
                state.said.push(line);
                continue;
            };
            if message.get("method").is_some() {
                continue;
            }
            let Some(id) = message.get("id").and_then(Value::as_f64) else {
                continue;
            };
            if let Some(err) = message.get("error") {
                host::log(&format!("[antigravity] import list: {}", error_text(err)));
                finished = true;
                break;
            }
            if id == 1. {
                next_writes.push(acp::request(2, "authenticate", acp::authenticate(&auth_method)));
                state.next_id = 3;
            } else if id == 2. {
                let req_id = state.next_id;
                state.next_id += 1;
                state.list_id = req_id;
                state.pages = 1;
                next_writes.push(acp::request(req_id, "session/list", object([])));
            } else if state.list_id != 0 && id == state.list_id as f64 {
                if let Some(result) = message.get("result") {
                    let (page, cursor) = import::list_page(result);
                    state.offers.extend(page);
                    if let Some(cursor) = cursor
                        && state.pages < MAX_LIST_PAGES
                        && state.seen_cursors.insert(cursor.clone())
                    {
                        let req_id = state.next_id;
                        state.next_id += 1;
                        state.list_id = req_id;
                        state.pages += 1;
                        next_writes.push(acp::request(
                            req_id,
                            "session/list",
                            object([("cursor", string(&cursor))]),
                        ));
                    } else {
                        finished = true;
                        break;
                    }
                } else {
                    finished = true;
                    break;
                }
            }
        }
        for message in next_writes {
            if let Err(err) = Self::write(IMPORT_LIST, &message) {
                host::log(&format!("[antigravity] import list: {err}"));
                finished = true;
                break;
            }
        }
        if finished {
            self.finish_import_list(false);
        }
    }

    fn finish_import_list(&mut self, timed_out: bool) {
        if let Some(state) = self.import_list.take() {
            if timed_out {
                host::log("[antigravity] import list timed out");
            }
            self.import_offers = state.offers.iter().map(|o| (o.id.clone(), o.clone())).collect();
            Self::offer_import(&state.offers, true);
            process::kill(IMPORT_LIST);
            self.save_import_state();
        }
    }

    fn import_list_exited(&mut self) {
        if let Some(state) = self.import_list.take() {
            if let Some(last) = state.said.last() {
                host::log(&format!("[antigravity] import list exited early: {last}"));
            }
            self.import_offers = state.offers.iter().map(|o| (o.id.clone(), o.clone())).collect();
            Self::offer_import(&state.offers, true);
            self.save_import_state();
        }
        process::forget(IMPORT_LIST);
    }

    fn queue_import_load(&mut self, id: String) -> Result<(), String> {
        if !self.enabled {
            return Err("Antigravity is off.".into());
        }
        if !self.import_offers.contains_key(&id) {
            return Err(format!("No Antigravity session {id} was found."));
        }
        if self.import_load.as_ref().is_some_and(|l| l.offer.id == id)
            || self.import_load_queue.contains(&id)
        {
            return Ok(());
        }
        self.import_load_queue.push_back(id);
        self.pump_import_load();
        Ok(())
    }

    fn pump_import_load(&mut self) {
        while self.import_load.is_none()
            && let Some(id) = self.import_load_queue.pop_front()
        {
            let Some(offer) = self.import_offers.get(&id).cloned() else {
                Self::deliver_import(&id, Err("That Antigravity session wasn't found.".into()));
                continue;
            };
            process::kill(IMPORT_LOAD);
            process::forget(IMPORT_LOAD);
            // Always spawn in the temp folder so sessions from deleted worktrees can still
            // replay via `session/load`; `app_state::import_thread` falls back cleanly.
            if let Err(err) =
                Spawn::new(["agy", "acp"]).cwd(&hal_sdk::process::temp_dir()).start(IMPORT_LOAD)
            {
                Self::deliver_import(&id, Err(format!("Couldn't start Antigravity: {err}")));
                continue;
            }
            if let Err(err) =
                Self::write(IMPORT_LOAD, &acp::request(1, "initialize", acp::initialize()))
            {
                process::kill(IMPORT_LOAD);
                Self::deliver_import(&id, Err(err));
                continue;
            }
            let timer = timer_token(IMPORT_LOAD);
            host::set_timer(IMPORT_LOAD_TIMEOUT_MS, &timer);
            self.import_load = Some(ImportLoad {
                offer,
                lines: Lines::from_offset(IMPORT_LOAD, 0),
                said: Vec::new(),
                replay: import::Replay::default(),
                timer,
            });
        }
        self.save_import_state();
    }

    fn import_load_output(&mut self) {
        let auth_method = self.auth_method.clone();
        let Some(state) = &mut self.import_load else {
            return;
        };
        let mut next_writes = Vec::new();
        let mut done: Option<Result<Value, String>> = None;
        for line in state.lines.read() {
            let Some(message) = Value::parse(&line) else {
                state.said.push(line);
                continue;
            };
            if message.get("method").and_then(Value::as_str) == Some("session/update") {
                if let Some(update) = message.get("params").and_then(|p| p.get("update")) {
                    state.replay.push(update);
                }
                continue;
            }
            if message.get("method").is_some() {
                continue;
            }
            let Some(id) = message.get("id").and_then(Value::as_f64) else {
                continue;
            };
            if let Some(err) = message.get("error") {
                done = Some(Err(error_text(err)));
                break;
            }
            match id {
                1. => {
                    next_writes.push(acp::request(
                        2,
                        "authenticate",
                        acp::authenticate(&auth_method),
                    ));
                }
                2. => {
                    let params = object([
                        ("sessionId", string(&state.offer.id)),
                        ("cwd", string(&state.offer.cwd)),
                        ("mcpServers", Value::Array(Vec::new())),
                    ]);
                    next_writes.push(acp::request(3, "session/load", params));
                }
                3. => {
                    done = Some(
                        message
                            .get("result")
                            .cloned()
                            .ok_or_else(|| "Antigravity returned an empty load response.".into()),
                    );
                    break;
                }
                _ => {}
            }
        }
        for message in next_writes {
            if let Err(err) = Self::write(IMPORT_LOAD, &message) {
                done = Some(Err(err));
                break;
            }
        }
        let Some(done) = done else {
            return;
        };
        if let Some(state) = self.import_load.take() {
            let delivered = done.and_then(|res| state.replay.finish(&state.offer, &res, ID));
            Self::deliver_import(&state.offer.id, delivered.as_ref().map_err(Clone::clone));
            process::kill(IMPORT_LOAD);
        }
        self.pump_import_load();
    }

    fn import_load_timed_out(&mut self) {
        if let Some(state) = self.import_load.take() {
            Self::deliver_import(
                &state.offer.id,
                Err("Timed out while loading the Antigravity session.".into()),
            );
            process::kill(IMPORT_LOAD);
        }
        self.pump_import_load();
    }

    fn import_load_exited(&mut self) {
        if let Some(state) = self.import_load.take() {
            let reason = state
                .said
                .last()
                .cloned()
                .unwrap_or_else(|| "Antigravity exited before loading the session.".into());
            Self::deliver_import(&state.offer.id, Err(reason));
        }
        process::forget(IMPORT_LOAD);
        self.pump_import_load();
    }

    // ---- Auth method & terminal login ---------------------------------------------

    fn set_auth_method(&mut self, method: &str) {
        let method = if method.is_empty() { acp::DEFAULT_AUTH_METHOD } else { method };
        if self.auth_method == method {
            return;
        }
        method.clone_into(&mut self.auth_method);
        let store = (method != acp::DEFAULT_AUTH_METHOD).then_some(method);
        host::kv_set(AUTH_METHOD_KEY, store);
        if self.enabled {
            self.look();
        }
    }

    /// Auth methods shown in Settings (non-terminal), falling back to defaults.
    fn selectable_auth_methods(&self) -> Vec<acp::AuthMethod> {
        let methods: Vec<acp::AuthMethod> =
            self.auth_methods.iter().filter(|m| !m.terminal).cloned().collect();
        if methods.is_empty() { acp::default_auth_methods() } else { methods }
    }

    /// Command arguments for `agy acp <args>` terminal login, if advertised.
    fn terminal_login_args(&self) -> Option<Vec<String>> {
        if let Some(method) = self.auth_methods.iter().find(|m| m.terminal) {
            let args = if method.args.is_empty() {
                vec!["--login".to_owned()]
            } else {
                method.args.clone()
            };
            return Some(args);
        }
        // Before `initialize` answers, still offer `--login` if login is needed.
        self.auth_methods.is_empty().then(|| vec!["--login".to_owned()])
    }

    /// `agy acp <args>` for a terminal login, if advertised: what Terminal
    /// runs for us (announced as `sign_in`).
    fn terminal_login_command(&self) -> Option<Vec<String>> {
        let mut command: Vec<String> = ["agy", "acp"].map(str::to_owned).into();
        command.extend(self.terminal_login_args()?);
        Some(command)
    }

    fn open_terminal_login(&mut self) {
        if host::refuse_hal_input("open an Antigravity login terminal") {
            return;
        }
        let Some(command) = self.terminal_login_command() else {
            return;
        };
        let mut args = vec!["Antigravity login".to_owned()];
        args.extend(command);
        host::close_modal();
        host::call_plugin(TERMINAL, "run", &args);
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

    /// Read the allowance again, unless a read is under way already: Settings,
    /// the Usage pane and the phone share it.
    fn refresh_quota(&mut self) {
        if self.enabled && self.quota_proc.is_none() {
            self.fetch_quota();
        }
    }

    /// Run `agy --output-format json -p /usage` to read each model group's
    /// remaining allowance.
    fn fetch_quota(&mut self) {
        self.stop_quota();
        self.quota_error = None;
        let start = Spawn::new(["agy", "--output-format", "json", "-p", "/usage"])
            .cwd(&hal_sdk::process::temp_dir())
            .start(QUOTA);
        match start {
            Ok(()) => {
                process::close_stdin(QUOTA);
                self.quota_proc = Some((Output::new(QUOTA), String::new()));
            }
            Err(err) => self.quota_error = Some(format!("Couldn't run Antigravity: {err}")),
        }
        self.publish_allowance();
    }

    /// The allowance as readers should see it now; `None` while Antigravity
    /// is off.
    fn allowance_source(&self) -> Option<Source> {
        if !self.enabled {
            return None;
        }
        let base = self
            .allowance
            .current(SOURCE)
            .cloned()
            .unwrap_or_else(|| Source::new(SOURCE, "antigravity", "direct"));
        let mut source = match &self.quota {
            Some((quota, at)) => quota.source(base, *at),
            None => base,
        };
        quota::scope(&mut source);
        if self.tier.is_some() {
            source.plan.clone_from(&self.tier);
        }
        if self.quota_proc.is_some() {
            source.state = allowance::State::Refreshing;
        } else if self.needs_login {
            source.state = allowance::State::NeedsSetup("Log in to Antigravity".to_owned());
        } else if let Some(err) = &self.quota_error {
            source.state = allowance::State::Error(err.clone());
        }
        Some(source)
    }

    /// Publish the allowance (or withdraw it while Antigravity is off).
    fn publish_allowance(&mut self) {
        match self.allowance_source() {
            // No resets: nothing for a reading to settle.
            Some(source) => self.allowance.publish(source, None, None),
            None => self.allowance.withdraw(SOURCE),
        }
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
            self.publish_allowance();
        }
        process::forget(QUOTA);
    }
}

impl Plugin for Antigravity {
    fn manifest(&self) -> Manifest {
        manifest(ID, NAME)
            .description("Runs threads on Google's Antigravity")
            .capability("agent-provider")
            .capability("importer")
            .capability("process")
            // Its section is a tab in Settings › Providers (see `init`).
            .settings(SETTINGS, NAME, ICON)
            .setting(
                "enabled",
                "Use Antigravity",
                "antigravity agy google gemini provider enable disable turn on off models",
            )
            .setting(
                "auth",
                "Authentication",
                "antigravity auth login google enterprise api key vertex credentials account",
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
            .setting(
                cli_update::SETTING,
                "CLI updates",
                "antigravity agy cli update upgrade version auto-update latest",
            )
            .command(TOGGLE, "Antigravity: Turn on or off", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        // Nothing of the app's: its settings draw only what it knows, and it
        // hears about its own processes whatever it lists.
        interests::subscribe(&[interests::Interest::all(interests::Topic::Plugins)]);
        self.load_sessions();
        self.restore_open(previous.as_deref());
        self.package_prefix =
            timer_token("p").rsplit(':').next().unwrap_or_default().chars().take(8).collect();
        host::extend(&[settings_subsection(SETTINGS_PROVIDERS, SETTINGS, NAME, ICON, 3)]);
        self.stop_quota();
        self.allowance = Emitter::load();
        self.stop_project_probes();
        self.cli = CliUpdate::new(NAME, "agy", "command -v agy");
        self.cli.init();
        self.auth_method = host::kv_get(AUTH_METHOD_KEY)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| acp::DEFAULT_AUTH_METHOD.to_owned());
        self.enabled = host::kv_get(ENABLED_KEY).is_some_and(|v| v == "on");
        self.recover_import_state();
        if self.enabled {
            self.look();
        } else {
            self.stop_probe();
            self.report(Status::Off, Vec::new());
        }
        // What happened while no instance was running (a crash, a reload).
        let processes = process::list();
        for info in &processes {
            if skills::is_helper(&info.id) {
                let owner = skills::owner(&info.id);
                let old_clean = info.id.starts_with(skills::CLEAN);
                if old_clean || owner.is_some_and(|o| o.starts_with(PROJECT_PROBE)) {
                    // Its probe is gone (below); an earlier instance's
                    // cleaner works from what that instance kept.
                    process::kill(&info.id);
                    process::forget(&info.id);
                } else if !info.running {
                    self.helper_exited(&info.id);
                }
                continue;
            }
            if info.id == PROBE
                || info.id == DETECT
                || info.id == QUOTA
                || info.id == IMPORT_LIST
                || info.id == IMPORT_LOAD
            {
                continue;
            }
            if let Some(n) = info.id.strip_prefix(PROJECT_PROBE).and_then(|n| n.parse::<u64>().ok())
            {
                self.next_project_probe = self.next_project_probe.max(n + 1);
                process::kill(&info.id);
                process::forget(&info.id);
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
                let prep = self.sessions.get_mut(&info.id).and_then(|s| s.prep.take());
                self.drop_package(&info.id, prep);
            }
        }
        self.resume_preps();
        self.clean_packages(&processes);
        self.save();
        // The last reading (or a stub), so readers list it before it's read.
        self.publish_allowance();
    }

    fn save_state(&self) -> Option<String> {
        self.save_open()
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => {
                if self.settings_view != Some(view.id) {
                    self.settings_view = Some(view.id);
                    if self.enabled && self.needs_login && self.status != Status::Looking {
                        self.look();
                    } else if self.enabled
                        && matches!(self.status, Status::Ready(_))
                        && self.quota_stale()
                    {
                        // Not from here: `render` can't publish what it finds.
                        host::set_timer(0, QUOTA_CHECK);
                    }
                }
                self.settings(highlighted_setting(view).as_deref())
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Timer(ref token) if skills::timed(skills::PREP, token).is_some() => {
                let Some((owner, package)) = skills::timed(skills::PREP, token) else { return };
                if self.prep_mut(owner).is_some_and(|p| p.package == package && !p.done()) {
                    self.prep_give_up(owner, "preparing took too long");
                }
            }
            UiEvent::Timer(ref token) if skills::timed(skills::WITHDRAW, token).is_some() => {
                let Some((owner, package)) = skills::timed(skills::WITHDRAW, token) else { return };
                let owner = owner.to_owned();
                let next = self
                    .prep_mut(&owner)
                    .filter(|p| p.package == package)
                    .map(skills::Prep::withdraw_timed_out);
                if let Some(next) = next {
                    process::kill(&format!("{}{owner}", skills::WITHDRAW));
                    self.prep_next(&owner, next);
                }
            }
            UiEvent::Timer(token) if self.cli.timer(&token, self.enabled) => {}
            UiEvent::Timer(token) if token == QUOTA_CHECK => {
                if self.quota_stale() {
                    self.refresh_quota();
                }
            }
            UiEvent::Timer(token) => {
                if let Some(probe_id) = self
                    .project_probes
                    .iter()
                    .find(|(_, p)| p.timer == token)
                    .map(|(id, _)| id.clone())
                {
                    self.finish_project_probe(&probe_id);
                } else if self.import_list.as_ref().is_some_and(|l| l.timer == token) {
                    self.finish_import_list(true);
                } else if self.import_load.as_ref().is_some_and(|l| l.timer == token) {
                    self.import_load_timed_out();
                }
            }
            // A refusal (the last provider on) shows in Settings.
            UiEvent::Command(c) if c == TOGGLE => drop(self.set_enabled(!self.enabled)),
            UiEvent::Action(a) => match a.as_str() {
                "enabled:on" => drop(self.set_enabled(true)),
                "enabled:off" => drop(self.set_enabled(false)),
                "look-again" => self.look(),
                cli_update::ACTION if self.enabled => self.cli.run(),
                "login" => self.open_terminal_login(),
                _ if let Some(method) = a.strip_prefix("auth:") => self.set_auth_method(method),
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
            HostEvent::ProcessOutput((id, _)) if id.starts_with(PROJECT_PROBE) => {
                self.project_probe_output(&id);
            }
            HostEvent::ProcessExited((id, _)) if id.starts_with(PROJECT_PROBE) => {
                self.project_probe_output(&id);
                self.finish_project_probe(&id);
                process::forget(&id);
            }
            HostEvent::ProcessOutput((id, _)) if id == IMPORT_LIST => self.import_list_output(),
            HostEvent::ProcessExited((id, _)) if id == IMPORT_LIST => {
                self.import_list_output();
                self.import_list_exited();
            }
            HostEvent::ProcessOutput((id, _)) if id == IMPORT_LOAD => self.import_load_output(),
            HostEvent::ProcessExited((id, _)) if id == IMPORT_LOAD => {
                self.import_load_output();
                self.import_load_exited();
            }
            HostEvent::ProcessOutput((id, _)) if id == QUOTA => self.quota_output(),
            HostEvent::ProcessExited((id, code)) if id == QUOTA => self.quota_exited(code),
            HostEvent::ProcessExited((id, code)) if id == DETECT => self.detected(code),
            HostEvent::ProcessExited((id, code)) if id == cli_update::PROCESS => {
                self.cli.exited(code)
            }
            HostEvent::ProcessExited((id, _)) if skills::is_helper(&id) => self.helper_exited(&id),
            HostEvent::ProcessOutput((id, _)) if skills::is_helper(&id) => {}
            HostEvent::ProcessOutput((id, _)) if self.sessions.contains_key(&id) => self.read(&id),
            HostEvent::ProcessExited((id, code)) if self.sessions.contains_key(&id) => {
                self.read(&id);
                emit(&id, &[Event::Exited { code }]);
                // Nothing runs on its package any more.
                let prep = self.sessions.get_mut(&id).and_then(|s| s.prep.take());
                self.drop_package(&id, prep);
                self.save();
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
        if let Some(request) = allowance::Request::parse(method, &args) {
            return match request? {
                allowance::Request::Refresh { source } => {
                    if source.is_none_or(|s| s == SOURCE) {
                        self.refresh_quota();
                    }
                    Ok(String::new())
                }
                allowance::Request::Reset { .. } => {
                    Err("Antigravity has no reset credits.".to_owned())
                }
            };
        }
        if method == hal_sdk::subagent::CANCEL {
            return Ok(String::new());
        }
        if method == hal_sdk::subagent::DETAILS {
            let request = hal_sdk::subagent::Request::parse(ID, &args)?;
            request.publish(&hal_sdk::subagent::Details { can_stop: false, ..Default::default() });
            return Ok(String::new());
        }
        if let Some(req) = hal_import::Request::parse(method, &args) {
            match req? {
                hal_import::Request::List => self.start_import_list()?,
                hal_import::Request::Load { id } => self.queue_import_load(id)?,
            }
            return Ok(String::new());
        }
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
            None if method == "provider.probe-project" => {
                let cwd = args.first().ok_or("Missing cwd")?.clone();
                self.start_project_probe(cwd, agent::ImportedSkills::from_probe(&args))?;
            }
            // `hal call antigravity refresh`: look for it and its models again.
            None if method == "refresh" => {
                if !self.enabled {
                    return Err(format!("{NAME} is off: {}.", agent::turn_on_hint(NAME, ID)));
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
            .when(self.enabled, |d| {
                d.child(div().h(6.)).child(self.auth_section(hl == Some("auth")))
            })
            .when(
                plugin_loaded(USAGE) && self.enabled && matches!(self.status, Status::Ready(_)),
                |d| {
                    let props = props(&[
                        ("plugin", ID),
                        ("provider", "antigravity"),
                        ("setting", hl.unwrap_or_default()),
                    ]);
                    let panel = Ref::panel(format!("{USAGE}/card")).as_string();
                    d.child(div().h(6.))
                        .child(mount(panel, "allowance", props).h_auto().flex_none())
                },
            )
            // Which models the picker lists: the composer's panel, which
            // keeps that choice for every provider.
            .when(matches!(self.status, Status::Ready(n) if n > 0), |d| {
                let props = props(&[("provider", ID), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{COMPOSER}/models")).as_string();
                d.child(div().h(6.)).child(mount(panel, "models", props).h_auto().flex_none())
            })
            .when(self.enabled, |d| d.child(div().h(6.)).child(self.cli.section(hl)))
    }

    /// What the probe found, with Log in (when unauthenticated) and Look again.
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
        let show_login = self.needs_login && self.terminal_login_args().is_some();
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(glyph).size(14.).text_color(color))
            .child(text(said).flex_1().min_w_0().text_sm())
            .when(show_login && self.status != Status::Looking, |d| {
                d.child(primary_button("Log in").on_click("login"))
            })
            .when(self.status != Status::Looking, |d| {
                d.child(button("Look again").on_click("look-again"))
            })
    }

    /// Authentication method picker (`oauth-personal`, `oauth-business`,
    /// `gemini-api-key`, `agent-platform`).
    fn auth_section(&self, highlighted: bool) -> El {
        let methods = self.selectable_auth_methods();
        let rows = methods.into_iter().map(|m| {
            let selected = self.auth_method == m.id;
            choice(selected, action("auth", &m.id)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(text(m.name).text_sm().text_color("text"))
                    .when(!m.description.is_empty(), |d| {
                        d.child(text(m.description).text_xs().text_color("text-muted"))
                    }),
            )
        });
        div()
            .flex_col()
            .gap(6.)
            .child(settings_heading("Authentication", highlighted))
            .child(note("Choose how Antigravity authenticates new sessions."))
            .children(rows)
    }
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
        let generic = parse(
            r#"{"toolCall":{"name":"call_mcp_tool","rawInput":{"ServerName":"hal","ToolName":"hal","Arguments":{"args":["whoami"]}}}}"#,
        );
        let other_server = parse(
            r#"{"toolCall":{"name":"call_mcp_tool","rawInput":{"ServerName":"github","ToolName":"merge"}}}"#,
        );
        let other = parse(r#"{"toolCall":{"name":"run_command"}}"#);
        let mut s = sess();
        assert!(s.allows_by_itself(&hal));
        assert!(s.allows_by_itself(&generic));
        assert!(!s.allows_by_itself(&other_server));
        assert!(!s.allows_by_itself(&other));
        s.hal_asks = true;
        assert!(!s.allows_by_itself(&hal));
        assert!(!s.allows_by_itself(&generic));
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
        let events = s.end_turn("completed");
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
            params: acp::authenticate(acp::DEFAULT_AUTH_METHOD),
        });
        s.queue_config("mode", "auto".into());
        s.queued.push(vec![parse(r#"{"type":"text","text":"hi"}"#)]);
        s.approvals.insert("a1".into(), (Value::String("1".into()), parse(r#"{"options":[]}"#)));
        s.elicitations
            .insert("e2".into(), (Value::String("2".into()), parse(r#"{"mode":"form"}"#)));
        s.deferred_questions.insert("call_q".into(), parse(r#"{"name":"ask_question"}"#));
        s.children.launched("call_sub", "Helper".into());
        s.skills = vec!["ui-plugins".into()];
        s.chunk("p", false, "x".into());
        let back = <Sess as json::Persist>::from_json(&json::Persist::to_json(&s)).unwrap();
        assert_eq!(back.open_steps, s.open_steps);
        assert_eq!(back.config_queue, s.config_queue);
        assert_eq!(back.queued, s.queued);
        assert_eq!(back.approvals, s.approvals);
        assert_eq!(back.elicitations, s.elicitations);
        assert_eq!(back.deferred_questions, s.deferred_questions);
        assert_eq!(back.children, s.children);
        assert_eq!(back.skills, s.skills);
        assert!(back.open.is_none());

        // Older persisted state without `open_steps`, `config_queue`, elicitations, or children still loads.
        let legacy = parse(r#"{"cwd":"/repo","mode":"Auto"}"#);
        let restored = <Sess as json::Persist>::from_json(&legacy).unwrap();
        assert_eq!(restored.mode, Some(PermissionMode::Auto));
        assert!(restored.open_steps.is_empty());
        assert!(restored.config_queue.is_empty());
        assert!(restored.elicitations.is_empty());
        assert!(restored.deferred_questions.is_empty());
        assert!(restored.skills.is_empty());
    }

    #[test]
    fn login_errors_say_what_to_do() {
        assert_eq!(
            error_text(&parse(r#"{"code":-32000,"message":"Authentication required"}"#)),
            LOG_IN
        );
        assert_eq!(error_text(&parse(r#"{"message":"boom"}"#)), "boom");
    }

    #[test]
    fn command_passes_skills_dir_as_add_dir() {
        let mut config = StartRequest::default();
        config.env.insert("TERM".into(), "dumb".into());
        let start = ["/bin/sh", "-c", ACP_IN_REPO, "agy"];
        let spawn = command(&config, None);
        assert_eq!(spawn.options().command, start);
        assert_eq!(spawn.options().env, [("TERM".to_owned(), "dumb".to_owned())]);
        config.hal.skills_dir = Some("/data/agent-skills".into());
        let mut with_skills = start.to_vec();
        with_skills.extend(["--add-dir", "/data/agent-skills"]);
        assert_eq!(command(&config, None).options().command, with_skills);
        // The package goes to the launcher, which makes it first.
        let with_package = command(&config, Some("/data/imported-skills/antigravity/p-1"));
        assert_eq!(with_package.options().command, with_skills);
        assert_eq!(
            with_package.options().env[1],
            (PACKAGE_ENV.to_owned(), "/data/imported-skills/antigravity/p-1".to_owned())
        );
    }

    #[test]
    fn the_cli_is_beside_the_app() {
        assert_eq!(
            cli_beside("/Applications/Example.app"),
            "/Applications/Example.app/Contents/MacOS/hal"
        );
        assert_eq!(cli_beside("/src/target/debug/halicarnassus"), "/src/target/debug/hal");
        assert_eq!(cli_beside("C:/hal/bin/halicarnassus.exe"), "C:/hal/bin/hal.exe");
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_never_runs_the_checkouts_tools() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("hal-agy-path-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("ran");
        for tool in ["agy", "git", "mkdir"] {
            let path = dir.join(tool);
            std::fs::write(&path, format!("#!/bin/sh\necho {tool} >> '{}'\n", mark.display()))
                .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // `.` and an empty entry first: the checkout's own tools come first
        // to a plain lookup.
        let path = format!(".::{}", std::env::var("PATH").unwrap_or_default());
        let run = |name: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", ACP_IN_REPO, name])
                .env("PATH", &path)
                .env(PACKAGE_ENV, dir.join("pkg"))
                .current_dir(&dir)
                .output()
                .unwrap()
        };
        let out = run("agy");
        assert!(!mark.exists(), "ran {:?}", std::fs::read_to_string(&mark));
        // No `agy` on the absolute part of PATH (as here): it says so.
        if !out.status.success() {
            assert_eq!(out.status.code(), Some(127));
        }
        assert!(!run("./agy").status.success(), "a relative name isn't looked up");
        assert!(!mark.exists());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_launcher_makes_the_package_and_adds_it() {
        let dir = std::env::temp_dir().join(format!("hal-agy-launch-{}", std::process::id()));
        let package = dir.join("pkg");
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", ACP_IN_REPO, "echo", "--add-dir", "/skills"])
            .env(PACKAGE_ENV, &package)
            .current_dir(std::env::temp_dir())
            .output()
            .unwrap();
        let flags = String::from_utf8_lossy(&out.stdout);
        assert!(
            flags.starts_with(&format!("acp --add-dir /skills --add-dir {}", package.display()))
        );
        assert!(package.join(".agents/skills").is_dir());
        drop(std::fs::remove_dir_all(&dir));
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// The flags [`ACP_IN_REPO`] would start `agy acp` with in `dir`, given
    /// `--add-dir /skills`: `$0` is `echo` here, so it prints them. Git looks
    /// no higher than `root`; `home` is `$HOME`.
    fn acp_flags(root: &std::path::Path, home: &std::path::Path, dir: &std::path::Path) -> String {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", ACP_IN_REPO, "echo", "--add-dir", "/skills"])
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CEILING_DIRECTORIES", root)
            .env("HOME", home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let flags = String::from_utf8(out.stdout).unwrap().trim_end().to_owned();
        // The temporary folders come last, every time.
        let tmp = ["/tmp", "/private/tmp"]
            .into_iter()
            .filter(|d| std::path::Path::new(d).is_dir())
            .fold(String::new(), |all, d| all + " --add-dir " + d);
        assert!(!tmp.is_empty());
        flags.strip_suffix(&tmp).unwrap_or_else(|| panic!("no {tmp:?} in {flags:?}")).to_owned()
    }

    #[test]
    fn acp_adds_the_git_dirs_outside_the_thread_folder() {
        let root = std::env::temp_dir().join(format!("hal-agy-acp-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        // Physical, as git prints it (`/var` is `/private/var` on macOS).
        let root = root.canonicalize().unwrap();
        let main = root.join("main");
        std::fs::create_dir_all(main.join("sub")).unwrap();
        git(&main, &["init", "-q"]);
        std::fs::write(main.join("sub/a.txt"), "a\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-qm", "init"]);
        // Linked worktrees inside the main checkout, as the app makes them.
        let wt = main.join(".hal/worktrees/topic");
        git(&main, &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()]);
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let (main_s, wt_s) = (main.display(), wt.display());
        let acp_flags_home =
            |home: &std::path::Path, dir: &std::path::Path| acp_flags(&root, home, dir);
        let acp_flags = |dir: &std::path::Path| acp_flags_home(&root.join("home"), dir);

        // Main checkout's top: everything git needs is inside it already.
        assert_eq!(acp_flags(&main), "acp --add-dir /skills");
        // A subfolder: git walks up to the top.
        assert_eq!(
            acp_flags(&main.join("sub")),
            format!("acp --add-dir /skills --add-dir {main_s}")
        );
        // A linked worktree: its `.git` points into the main checkout's.
        assert_eq!(acp_flags(&wt), format!("acp --add-dir /skills --add-dir {main_s}/.git"));
        assert_eq!(
            acp_flags(&wt.join("sub")),
            format!("acp --add-dir /skills --add-dir {wt_s} --add-dir {main_s}/.git")
        );
        // A dotfiles repository at home (or above it): its top would open all
        // of home, so only the git dir is added.
        assert_eq!(acp_flags_home(&main, &main.join("sub")), "acp --add-dir /skills");
        assert_eq!(
            acp_flags_home(&wt, &wt.join("sub")),
            format!("acp --add-dir /skills --add-dir {main_s}/.git")
        );
        assert_eq!(acp_flags_home(&main.join("sub"), &main.join("sub")), "acp --add-dir /skills");
        // Not a repository: nothing added.
        assert_eq!(acp_flags(&plain), "acp --add-dir /skills");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_session_given_skills_lists_them_once_and_only_its_own() {
        let imports = agent::ImportedSkills {
            version: 1,
            generation: 2,
            skills: vec![agent::ImportedSkill {
                name: "notes".into(),
                path: "/tmp/example-app/.claude/skills/notes".into(),
                scope: "repo".into(),
                ..agent::ImportedSkill::default()
            }],
            trust_paths: vec!["/tmp/example-app".into()],
        };
        let mut plugin = Antigravity::default();
        let mut s = sess();
        s.prep = skills::Prep::new(
            "/tmp/data/imported-skills/antigravity/p-1".into(),
            "/tmp/data/imported-skills/antigravity-staging/p-1".into(),
            Some(imports),
        );
        s.own_catalog = true;
        plugin.sessions.insert("s1".into(), s);
        let list = |names: &[&str]| {
            let cmds: Vec<String> =
                names.iter().map(|n| format!(r#"{{"name":"{n}","description":"d"}}"#)).collect();
            parse(&format!(
                r#"{{"update":{{"sessionUpdate":"available_commands_update","availableCommands":[{}]}}}}"#,
                cmds.join(",")
            ))
        };
        // The throwaway session's list is what `agy` has: reserved, not shown.
        assert!(plugin.update("s1", &list(&["plan", "notes"])).is_empty());
        let prep = plugin.sessions["s1"].prep.clone().unwrap();
        assert_eq!(prep.taken, Some(vec!["plan".to_owned(), "notes".to_owned()]));
        assert!(!prep.done() && prep.candidates.is_empty());
        // Another list from it while preparing changes nothing.
        assert!(plugin.update("s1", &list(&["plan"])).is_empty());
        assert_eq!(plugin.sessions["s1"].prep.as_ref().unwrap().taken, prep.taken);
        // Ready, with the real session open: its skills are the thread's own,
        // and the folder's commands are left to probes.
        let s = plugin.sessions.get_mut("s1").unwrap();
        let prep = s.prep.as_mut().unwrap();
        prep.phase = skills::Phase::Done;
        prep.copied = vec![skills::Copied { name: "deploy".into(), description: "d".into() }];
        // Before the real session answers, a list waits for its id; one
        // that doesn't say which session it's from is dropped.
        let mut early = list(&["plan", "notes", "deploy"]);
        if let Value::Object(params) = &mut early {
            params.insert("sessionId".into(), string("acp-real"));
        }
        assert!(plugin.update("s1", &early).is_empty());
        assert!(plugin.update("s1", &list(&["swarm"])).is_empty());
        assert_eq!(plugin.sessions["s1"].early.len(), 1);
        let s = plugin.sessions.get_mut("s1").unwrap();
        s.early.clear();
        s.session = Some("acp-real".into());
        let mut real = list(&["plan", "notes", "deploy"]);
        if let Value::Object(params) = &mut real {
            params.insert("sessionId".into(), string("acp-real"));
        }
        let events = plugin.update("s1", &real);
        assert!(matches!(&events[0], Event::Initialized { commands, .. } if commands.is_empty()));
        assert!(matches!(
            events.last(),
            Some(Event::Skills { names }) if names == &["notes".to_owned(), "deploy".to_owned()]
        ));
        // Anything from another session (the throwaway one) is ignored.
        let mut stray = list(&["swarm"]);
        if let Value::Object(params) = &mut stray {
            params.insert("sessionId".into(), string("acp-base"));
        }
        assert!(plugin.update("s1", &stray).is_empty());
        assert_eq!(plugin.sessions["s1"].skills, ["notes", "deploy"]);
    }

    fn probe_with_skills() -> ProjectProbe {
        let imports = agent::ImportedSkills {
            skills: vec![agent::ImportedSkill {
                name: "notes".into(),
                path: "/tmp/example-app/.claude/skills/notes".into(),
                scope: "home".into(),
                ..agent::ImportedSkill::default()
            }],
            ..agent::ImportedSkills::default()
        };
        ProjectProbe {
            cwd: "/tmp/example-app".into(),
            lines: Lines::from_offset("probe", 0),
            commands: None,
            timer: String::new(),
            dirs: vec!["/tmp/data/agent-skills".into(), "/tmp/data/pkg".into()],
            authed: false,
            final_sent: false,
            final_id: None,
            early: Vec::new(),
            prep: skills::Prep::new(
                "/tmp/data/pkg".into(),
                "/tmp/data/stage".into(),
                Some(imports),
            ),
        }
    }

    /// A `session/update` from session `from` listing `names`.
    fn list(from: &str, names: &[&str]) -> String {
        let cmds: Vec<String> =
            names.iter().map(|n| format!(r#"{{"name":"{n}","description":"d"}}"#)).collect();
        format!(
            r#"{{"method":"session/update","params":{{"sessionId":"{from}","update":{{"sessionUpdate":"available_commands_update","availableCommands":[{}]}}}}}}"#,
            cmds.join(",")
        )
    }

    #[test]
    fn a_probe_lists_skills_from_a_session_opened_once_they_are_ready() {
        let mut probe = probe_with_skills();
        let line = |v: &str| vec![v.to_owned()];
        let ids = |step: &ProbeStep| -> Vec<String> {
            step.writes.iter().filter_map(|w| w.get("id").map(acp::id_key)).collect()
        };
        assert_eq!(ids(&probe.step(line(r#"{"id":1,"result":{}}"#), "m")), ["2"]);
        assert!(!probe.want_final(), "not before `authenticate` answers");
        let step = probe.step(line(r#"{"id":2,"result":{}}"#), "m");
        assert_eq!(ids(&step), ["3"]);
        let dirs = step.writes[0].get("params").and_then(|p| p.get("additionalDirectories"));
        assert_eq!(dirs.and_then(Value::as_array).map(Vec::len), Some(2));
        // The throwaway session lists before it answers: both go to the prep,
        // and nothing is reported yet.
        let step = probe.step(
            vec![list("base", &["plan"]), r#"{"id":3,"result":{"sessionId":"base"}}"#.into()],
            "m",
        );
        assert!(!step.done && step.writes.is_empty());
        assert_eq!(step.skills.len(), 2);
        assert!(matches!(&step.skills[0], ProbeSkills::Listed(Some(f), _) if f == "base"));
        assert!(
            matches!(&step.skills[1], ProbeSkills::Opened(r) if str_field(r, "sessionId").as_deref() == Some("base"))
        );
        // What the plugin does with them: the base is known, the copy runs.
        let prep = probe.prep.as_mut().unwrap();
        let (next, close) = prep.listed(Some("base".into()), vec!["plan".into()]);
        assert!(matches!(next, skills::Next::Run(args) if args[0] == "stage"));
        assert_eq!(close, ["base"]);
        assert!(!prep.base_opened("base"));
        let out = skills::tests::copier(&[(0, "notes", false)], &[], true);
        assert_eq!(prep.copied(&out), skills::Next::Open);
        // The final session, once; a late list from the base is ignored.
        assert!(probe.want_final() && !probe.want_final());
        assert_eq!(probe.final_request().get("id").map(acp::id_key).as_deref(), Some("4"));
        let step = probe.step(line(&list("base", &["plan", "swarm"])), "m");
        assert!(!step.done && step.skills.is_empty());
        // The final session lists before it answers, as does one nobody
        // knows: only the final one's counts, once its id is known.
        let step = probe.step(
            vec![
                list("stray", &["plan", "evil"]),
                list("real", &["plan", "notes"]),
                r#"{"id":4,"result":{"sessionId":"real"}}"#.into(),
            ],
            "m",
        );
        assert!(step.done && step.odd.is_empty());
        let names: Vec<_> = probe.commands.iter().flatten().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["plan", "notes"]);
        // An error on either session ends the probe.
        let mut failed = ProjectProbe { prep: None, commands: None, ..probe };
        assert!(failed.step(line(r#"{"id":3,"error":{"code":1}}"#), "m").done);
    }

    #[test]
    fn a_probe_whose_skills_gave_up_before_login_opens_its_final_session_after() {
        let mut probe = probe_with_skills();
        let line = |v: &str| vec![v.to_owned()];
        probe.step(line(r#"{"id":1,"result":{}}"#), "m");
        // The deadline, before `authenticate` answered: nothing is sent yet.
        assert_eq!(probe.prep.as_mut().unwrap().give_up(), skills::Next::Open);
        assert!(!probe.want_final());
        // Its answer opens the final session, with no throwaway one.
        let step = probe.step(line(r#"{"id":2,"result":{}}"#), "m");
        let ids: Vec<String> =
            step.writes.iter().filter_map(|w| w.get("id").map(acp::id_key)).collect();
        assert_eq!(ids, ["4"]);
        assert!(!probe.want_final(), "sent once");
        // A list before its answer from a session it never opened, which
        // answers too late: not the folder's.
        let step = probe.step(line(&list("late-base", &["plan"])), "m");
        assert!(!step.done);
        let step = probe.step(
            vec![r#"{"id":4,"result":{"sessionId":"real"}}"#.into(), list("real", &["plan"])],
            "m",
        );
        assert!(step.done);
        let names: Vec<_> = probe.commands.iter().flatten().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["plan"]);
    }

    #[test]
    fn ready_skills_open_the_session_only_after_the_handshake() {
        let step = |purpose: &str| RpcStep {
            purpose: purpose.into(),
            method: "m".into(),
            params: Value::Null,
        };
        let mut s = sess();
        s.open_steps = vec![step("skills-base"), step("session")];
        s.pending.insert("2".into(), "authenticate".into());
        // The deadline before `authenticate` answered: the throwaway
        // session is dropped, and the real one waits for that answer.
        assert!(!s.skills_ready());
        assert_eq!(s.open_steps, [step("session")]);
        s.pending.clear();
        assert!(s.skills_ready());
    }

    #[test]
    fn the_deadline_leaves_a_running_withdrawal_alone() {
        let mut plugin = Antigravity::default();
        let mut s = sess();
        let mut prep = skills::Prep::new(
            "/tmp/p".into(),
            "/tmp/s".into(),
            Some(agent::ImportedSkills {
                skills: vec![agent::ImportedSkill {
                    name: "x".into(),
                    scope: "home".into(),
                    path: "/h/x".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        )
        .unwrap();
        prep.phase = skills::Phase::Withdrawing;
        s.prep = Some(prep);
        plugin.sessions.insert("s1".into(), s);
        // (Nothing killed, nothing logged: no host call is made here.)
        plugin.prep_give_up("s1", "preparing took too long");
        let prep = plugin.sessions["s1"].prep.as_ref().unwrap();
        assert_eq!(prep.phase, skills::Phase::Withdrawing);
    }

    #[test]
    fn a_session_round_trips_its_skills_prep() {
        let mut s = sess();
        s.prep = skills::Prep::new(
            "/tmp/p".into(),
            "/tmp/s".into(),
            Some(agent::ImportedSkills {
                skills: vec![agent::ImportedSkill { name: "x".into(), ..Default::default() }],
                ..Default::default()
            }),
        );
        s.own_catalog = true;
        s.early = vec![parse(r#"{"sessionId":"acp-real","update":{}}"#)];
        let back = <Sess as json::Persist>::from_json(&json::Persist::to_json(&s)).unwrap();
        assert_eq!(back.prep, s.prep);
        assert!(back.own_catalog);
        assert_eq!(back.early, s.early);
    }

    #[test]
    fn available_commands_mode_and_config_updates_sync_session() {
        let mut plugin = Antigravity { version: Some("1.5.18".into()), ..Antigravity::default() };
        let mut s = sess();
        s.session = Some("acp-1".into());
        s.cwd = "/repo".into();
        s.mode = Some(PermissionMode::Auto);
        s.current_model = Some("gemini-4-neon".into());
        plugin.sessions.insert("s1".into(), s);

        let cmds = parse(
            r#"{"update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"plan","description":"Plan"},{"name":"ui-plugins","description":"Change Halicarnassus"}]}}"#,
        );
        let events = plugin.update("s1", &cmds);
        assert!(matches!(
            &events[0],
            Event::Initialized { commands, version, .. }
                if commands.len() == 2 && version.as_deref() == Some("1.5.18")
        ));
        assert!(matches!(
            &events[1],
            Event::SessionInfo { skills, .. } if skills == &["ui-plugins".to_owned()]
        ));
        // Duplicate command update is ignored.
        assert!(plugin.update("s1", &cmds).is_empty());

        // Mode change from Antigravity updates session mode and emits SessionInfo.
        let plan_mode =
            parse(r#"{"update":{"sessionUpdate":"current_mode_update","currentModeId":"plan"}}"#);
        let events = plugin.update("s1", &plan_mode);
        assert!(matches!(
            &events[..],
            [Event::SessionInfo { permission_mode: Some(PermissionMode::Plan), .. }]
        ));

        // FullAccess isn't downgraded when Antigravity echoes "auto".
        plugin.sessions.get_mut("s1").unwrap().mode = Some(PermissionMode::FullAccess);
        let auto_mode =
            parse(r#"{"update":{"sessionUpdate":"current_mode_update","currentModeId":"auto"}}"#);
        assert!(plugin.update("s1", &auto_mode).is_empty());
        assert_eq!(plugin.sessions["s1"].mode, Some(PermissionMode::FullAccess));

        // Config option update syncs model, effort, and mode (only when not configuring).
        let cfg = parse(
            r#"{"update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","currentValue":"gemini-4-carbon"},{"id":"thought_level","currentValue":"low"},{"id":"mode","currentValue":"accept-edits"}]}}"#,
        );
        plugin.sessions.get_mut("s1").unwrap().queue_config("mode", "auto".into());
        assert!(plugin.update("s1", &cfg).is_empty());
        plugin.sessions.get_mut("s1").unwrap().config_queue.clear();
        let events = plugin.update("s1", &cfg);
        assert!(matches!(
            &events[..],
            [Event::SessionInfo {
                model: Some(m),
                permission_mode: Some(PermissionMode::AcceptEdits),
                ..
            }] if m == "gemini-4-carbon"
        ));
        assert_eq!(plugin.sessions["s1"].effort.as_deref(), Some("low"));
    }

    #[test]
    fn subagent_tool_call_and_child_updates_wire_into_parent_card() {
        let mut s = sess();
        s.prompting = true;
        let launch = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"call_sub","name":"invoke_subagent","status":"in_progress","kind":"other","rawInput":{"Role":"Inspector","TypeName":"research","Prompt":"Check Cargo.toml"}}"#,
        );
        let events = s.tool_call(&launch);
        assert!(matches!(
            &events[0],
            Event::Assistant { blocks, .. }
                if matches!(&blocks[0], ContentBlock::ToolUse { id, name, .. } if id == "call_sub" && name == "Agent")
        ));
        assert!(matches!(
            &events[1],
            Event::Task(agent::TaskEvent::Started { id, kind, background: true, .. })
                if id == "call_sub" && kind == "local_agent"
        ));

        let launch_done = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"call_sub","name":"invoke_subagent","status":"completed","kind":"other"}"#,
        );
        let done_events = s.tool_call(&launch_done);
        assert!(matches!(
            &done_events[..],
            [Event::ToolResults { parent_tool_use_id: None, results }]
                if results[0].content == "Agent launched"
        ));

        let child = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"child-uuid:call_r","name":"read_file","status":"in_progress","kind":"read","locations":[{"path":"/repo/Cargo.toml"}]}"#,
        );
        let child_events = s.tool_call(&child);
        assert!(matches!(
            &child_events[0],
            Event::Assistant { parent_tool_use_id: Some(parent), .. } if parent == "call_sub"
        ));
        assert!(matches!(
            &child_events[1],
            Event::Task(agent::TaskEvent::Progress { id, tool_uses: Some(1), .. })
                if id == "call_sub"
        ));

        let end = s.end_turn("completed");
        assert!(matches!(
            &end[..],
            [Event::Task(agent::TaskEvent::Ended { id, status, .. })]
                if id == "call_sub" && status == "completed"
        ));
    }

    #[test]
    fn config_response_emits_updated_session_info_for_resolved_model() {
        let mut plugin = Antigravity::default();
        let mut s = sess();
        s.session = Some("acp-1".into());
        s.cwd = "/repo".into();
        s.mode = Some(PermissionMode::Auto);
        s.current_model = Some("gemini-4-neon".into());
        s.pending.insert("5".into(), "config".into());
        plugin.sessions.insert("s1".into(), s);

        let reply = parse(
            r#"{"jsonrpc":"2.0","id":5,"result":{"configOptions":[{"id":"model","currentValue":"gemini-4-carbon"}]}}"#,
        );
        let events = plugin.response("s1", &Value::Number(5.), &reply);
        assert!(matches!(
            &events[..],
            [Event::SessionInfo { session_id, model: Some(m), .. }]
                if session_id == "acp-1" && m == "gemini-4-carbon"
        ));
        assert_eq!(plugin.sessions["s1"].current_model.as_deref(), Some("gemini-4-carbon"));
    }

    #[test]
    fn a_steer_takes_the_turn_over_from_earlier_prompts() {
        let mut s = sess();
        s.pending.insert("4".into(), "prompt".into());
        s.pending.insert("5".into(), "config".into());
        s.pending.insert("6".into(), "prompt".into());
        s.steer("6");
        assert_eq!(s.pending["4"], "steered");
        assert_eq!(s.pending["5"], "config");
        assert_eq!(s.pending["6"], "prompt");
    }

    /// A plugin with session `s1` running a turn its prompt `4` started,
    /// which prompt `5` steered.
    fn steered_plugin() -> Antigravity {
        let mut plugin = Antigravity::default();
        let mut s = sess();
        s.session = Some("acp-1".into());
        s.current_model = Some("gemini-4-neon".into());
        s.prompting = true;
        s.pending.insert("4".into(), "steered".into());
        s.pending.insert("5".into(), "prompt".into());
        plugin.sessions.insert("s1".into(), s);
        plugin
    }

    #[test]
    fn only_the_newest_prompt_ends_a_steered_turn() {
        let mut plugin = steered_plugin();
        // `agy` answers the earlier prompt as soon as the steer arrives.
        let first = parse(
            r#"{"id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":100,"outputTokens":10,"cachedReadTokens":0}}}"#,
        );
        assert!(plugin.response("s1", &Value::Number(4.), &first).is_empty());
        assert!(plugin.sessions["s1"].prompting);
        let last = parse(
            r#"{"id":5,"result":{"stopReason":"end_turn","usage":{"inputTokens":20,"outputTokens":2,"cachedReadTokens":90}}}"#,
        );
        let events = plugin.response("s1", &Value::Number(5.), &last);
        let usage = events.iter().find_map(|e| match e {
            Event::TurnUsage { models } => Some(models.clone()),
            _ => None,
        });
        let usage = usage.expect("the turn's usage");
        assert_eq!(usage.len(), 1);
        assert_eq!((usage[0].tokens.input, usage[0].tokens.output), (120, 12));
        assert_eq!(usage[0].tokens.cache_read, 90);
        assert!(matches!(events.last(), Some(Event::Result(r)) if !r.is_error));
        let s = &plugin.sessions["s1"];
        assert!(!s.prompting && s.steered_usage.is_empty() && s.pending.is_empty());
    }

    #[test]
    fn a_turn_that_cant_run_ends_saying_why_once() {
        let events = failed_turn("no session".into());
        assert!(
            matches!(&events[..], [Event::Result(r)] if r.is_error && r.result.as_deref() == Some("no session"))
        );
    }

    #[test]
    fn a_refused_steer_leaves_the_turn_running() {
        let mut plugin = steered_plugin();
        let refused = parse(r#"{"id":5,"error":{"code":-32000,"message":"busy"}}"#);
        let events = plugin.response("s1", &Value::Number(5.), &refused);
        assert!(matches!(&events[..], [Event::CommandFailed { command, .. }] if command == "send"));
        let s = &plugin.sessions["s1"];
        assert!(s.prompting);
        assert_eq!(s.pending.get("4").map(String::as_str), Some("prompt"));
    }

    #[test]
    fn usage_adds_up_per_model() {
        let usage = |model: &str, input| agent::ModelUsage {
            model: model.into(),
            tokens: agent::TokenCounts { input, ..Default::default() },
            cost_usd: None,
        };
        let mut models = Vec::new();
        add_usage(&mut models, usage("a", 1));
        add_usage(&mut models, usage("b", 2));
        add_usage(&mut models, usage("a", 3));
        let inputs: Vec<_> = models.iter().map(|m| (m.model.as_str(), m.tokens.input)).collect();
        assert_eq!(inputs, [("a", 4), ("b", 2)]);
    }

    #[test]
    fn answers_due_after_the_turn_ends_count_for_nothing() {
        let mut plugin = steered_plugin();
        // After a Stop, `agy` may answer the newest prompt first.
        let last = parse(r#"{"id":5,"result":{"stopReason":"cancelled"}}"#);
        plugin.response("s1", &Value::Number(5.), &last);
        let first = parse(
            r#"{"id":4,"result":{"stopReason":"cancelled","usage":{"inputTokens":100,"outputTokens":10}}}"#,
        );
        assert!(plugin.response("s1", &Value::Number(4.), &first).is_empty());
        let s = &plugin.sessions["s1"];
        assert!(s.steered_usage.is_empty() && s.pending.is_empty());
    }

    #[test]
    fn messages_wait_while_a_stop_or_config_is_in_progress() {
        let text = || vec![parse(r#"{"type":"text","text":"hi"}"#)];
        let mut plugin = steered_plugin();
        plugin.sessions.get_mut("s1").unwrap().cancelling = true;
        assert!(plugin.send("s1", text()).unwrap().is_empty());
        assert_eq!(plugin.sessions["s1"].queued.len(), 1);
        // Held for the next turn: the cancelled one ends without starting it.
        assert!(plugin.flush("s1").is_empty());

        let mut plugin = steered_plugin();
        plugin.sessions.get_mut("s1").unwrap().config_queue.push(("mode".into(), "auto".into()));
        assert!(plugin.send("s1", text()).unwrap().is_empty());
        assert_eq!(plugin.sessions["s1"].queued.len(), 1);
    }

    #[test]
    fn a_stop_in_progress_ends_with_the_turn() {
        let mut s = sess();
        s.prompting = true;
        s.cancelling = true;
        s.pending.insert("4".into(), "steered".into());
        s.steered_usage.push(agent::ModelUsage::default());
        s.end_turn("stopped");
        assert!(!s.cancelling && s.pending.is_empty() && s.steered_usage.is_empty());
    }

    #[test]
    fn streaming_avoids_full_session_saves_and_persists_offset() {
        state::reset();
        let mut plugin = Antigravity::default();
        for i in 0..5 {
            let mut s = sess();
            s.session = Some(format!("acp-session-{i}"));
            s.cwd = format!("/Users/me/example-app-{i}");
            s.mode = Some(PermissionMode::Auto);
            s.current_model = Some("gemini-4-neon".into());
            s.prompting = true;
            s.skills = vec!["plan".into(), "review".into(), "test".into()];
            plugin.sessions.insert(format!("s{i}"), s);
        }
        plugin.save();
        let (init_saves, _, _) = state::stats();
        assert_eq!(init_saves, 1);

        // Empty read does zero session writes.
        let stats_before_empty = state::stats();
        assert!(plugin.process_lines("s0", &[], 0).is_empty());
        assert_eq!(state::stats(), stats_before_empty);

        let chunk_text = "x".repeat(80);
        let lines: Vec<String> = (0..500)
            .map(|i| {
                let kind = if i < 250 { "agent_thought_chunk" } else { "agent_message_chunk" };
                format!(
                    r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-session-0","update":{{"sessionUpdate":"{kind}","content":{{"type":"text","text":"{chunk_text}"}}}}}}}}"#
                )
            })
            .collect();

        let (saves_0, offsets_0, bytes_0) = state::stats();
        let mut offset = 0u64;
        for line in &lines {
            offset += line.len() as u64 + 1;
            let events = plugin.process_lines("s0", std::slice::from_ref(line), offset);
            assert!(!events.is_empty());
        }
        let (saves_1, offsets_1, bytes_1) = state::stats();
        let full_saves = saves_1 - saves_0;
        let offset_writes = offsets_1 - offsets_0;
        let total_bytes = bytes_1 - bytes_0;
        // Only the two block starts (thinking + text) bump `messages` and save `sessions`.
        assert_eq!(full_saves, 2);
        assert_eq!(offset_writes, 500);
        assert!(total_bytes < 20_000, "unexpected bytes written: {total_bytes}");
        assert_eq!(state::load_offset("s0"), Some(offset));

        // Hot reload restores offset from `offset:<id>` and resumes cleanly without `open`.
        let mut reloaded = Antigravity::default();
        reloaded.load_sessions();
        assert_eq!(reloaded.sessions["s0"].offset, offset);
        assert!(reloaded.sessions["s0"].open.is_none());
        let next_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-session-0","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"after reload"}}}}"#.to_owned();
        let resumed = reloaded.process_lines("s0", &[next_line], offset + 100);
        assert!(matches!(resumed.first(), Some(Event::MessageStart { .. })));

        // Structural change (tool call) persists to `sessions`.
        let saves_before_tool = state::stats().0;
        let tool_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-session-0","update":{"sessionUpdate":"tool_call","toolCallId":"call_1","name":"read_file","status":"in_progress","kind":"read"}}}"#.to_owned();
        reloaded.process_lines("s0", &[tool_line], offset + 200);
        assert_eq!(state::stats().0, saves_before_tool + 1);
        let mut reloaded2 = Antigravity::default();
        reloaded2.load_sessions();
        assert!(reloaded2.sessions["s0"].tools.contains_key("call_1"));

        // Clearing offset removes `offset:<id>`.
        state::clear_offset("s0");
        assert_eq!(state::load_offset("s0"), None);
    }

    #[test]
    fn load_sessions_falls_back_to_legacy_offset() {
        state::reset();
        state::set_raw(
            SESSIONS,
            r#"{"legacy":{"offset":4242,"cwd":"/repo","open":{"message_id":"m1","thinking":false,"text":"old"}}}"#,
        );
        let mut plugin = Antigravity::default();
        plugin.load_sessions();
        assert_eq!(plugin.sessions["legacy"].offset, 4242);
        assert!(plugin.sessions["legacy"].open.is_none());
    }

    #[test]
    fn command_send_persists_session_state() {
        state::reset();
        let mut plugin = Antigravity::default();
        let mut s = sess();
        s.pending.insert("1".into(), "session".into());
        plugin.sessions.insert("s0".into(), s);

        let events = plugin
            .command("s0", Command::Send { content: vec![parse(r#"{"type":"text","text":"hi"}"#)] })
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(state::stats().0, 1);

        let mut reloaded = Antigravity::default();
        reloaded.load_sessions();
        assert_eq!(reloaded.sessions["s0"].queued.len(), 1);
    }

    #[test]
    fn open_message_survives_save_state_and_init_without_splitting_or_session_writes() {
        state::reset();
        let mut plugin = Antigravity::default();
        let mut s = sess();
        s.session = Some("acp-session-0".into());
        s.cwd = "/Users/me/example-app".into();
        s.prompting = true;
        plugin.sessions.insert("s0".into(), s);
        plugin.save();

        // Stream 500 chunks of one text message.
        let chunk_text = "x".repeat(64);
        let line = format!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-session-0","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"{chunk_text}"}}}}}}}}"#
        );
        let (saves_before, _, _) = state::stats();
        let mut offset = 0u64;
        for _ in 0..500 {
            offset += line.len() as u64 + 1;
            let _ = plugin.process_lines("s0", std::slice::from_ref(&line), offset);
        }
        // Only the initial MessageStart bumped `messages` and saved `sessions`,
        // and `open` is never written into `session::save`.
        assert_eq!(state::stats().0 - saves_before, 1);
        let raw_sessions = state::get(SESSIONS).unwrap_or_default();
        assert!(!raw_sessions.contains("\"open\""), "open must not be persisted in sessions");

        let open_before = plugin.sessions["s0"].open.clone().expect("open message active");
        let saved = plugin.save_state().expect("save_state carries active open message");

        // Hot-swap / hal restart: load_sessions + restore_open(Some(saved)) restores
        // `open` so the next chunk continues the same message without splitting.
        let mut reloaded = Antigravity::default();
        reloaded.load_sessions();
        reloaded.restore_open(Some(&saved));
        assert_eq!(reloaded.sessions["s0"].open.as_ref(), Some(&open_before));
        let next_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-session-0","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":" after reload"}}}}"#.to_owned();
        let resumed = reloaded.process_lines("s0", &[next_line], offset + 100);
        assert_eq!(
            resumed,
            vec![Event::BlockDelta { index: 0, delta: Delta::Text(" after reload".into()) }],
        );
        assert_eq!(
            reloaded.sessions["s0"].open.as_ref().map(|o| o.message_id.as_str()),
            Some(open_before.message_id.as_str()),
        );
        reloaded.save();
        assert!(
            !state::get(SESSIONS).unwrap_or_default().contains("\"open\""),
            "save after reload must still keep open out of sessions"
        );

        // Absent or malformed previous state is ignored cleanly.
        let mut malformed = Antigravity::default();
        malformed.load_sessions();
        malformed.restore_open(Some("{not json"));
        assert!(malformed.sessions["s0"].open.is_none());
    }
}
