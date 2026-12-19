//! OpenAI's Codex as an agent provider (`hal.codex`): each thread's agent is
//! a `codex app-server` process holding one Codex thread (see `sdk::agent`
//! and `rpc`).
//!
//! - **Off until the user turns it on** in Settings › Providers › Codex (this
//!   plugin's `settings` panel, kept in `host::kv`). While off, Codex isn't
//!   run and the picker leaves its models out; threads already on Codex keep
//!   working until they're handed over to another provider.
//! - **Models:** when on, at startup a short-lived app-server is asked for
//!   them (`model/list`); until it answers, or if `codex` can't run, the
//!   provider says it isn't available and the picker leaves its models out.
//!   The Settings tab says which.
//! - **Sessions:** `agent.start` spawns the app-server, initializes it and
//!   starts, resumes or forks a Codex thread; its id is the session id the
//!   app resumes by. A message starts a turn (`turn/start`), or joins the
//!   running one (`turn/steer`). Approvals are permission cards. Permission
//!   modes map onto Codex's approval policy, sandbox and approvals reviewer
//!   (`rpc::policy`, `rpc::approvals_reviewer`).
//! - **The `hal` tool** is given to Codex in the thread's MCP configuration,
//!   whose calls Codex makes without asking (`default_tools_approval_mode`),
//!   unless the thread's rules ask before `hal` commands: then each call is
//!   a permission card ([`hal_approval`]).
//!
//! What we know about each session (the Codex thread, the turn, requests in
//! flight, approvals waiting) is in session storage, with the offset of the
//! next unread line, so a fresh instance (after a crash, reload or restart in
//! place) carries on.

mod children;
mod drawer;
mod import;
mod prices;
mod queries;
mod quota;
mod recorded;
mod rpc;
mod skills;
mod terminals;
use queries::{Queries, Query};

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    PermissionMode,
    agent::{self, Command, Event, ImportedSkills, ProviderInfo, Request, StartRequest},
    allowance::{
        self, AttemptState, Source,
        emit::{self as allowance_emit, Begun, Emitter, Record},
    },
    cli_update::{self, CliUpdate},
    json::Value,
    process::{self, Lines, Spawn},
    token_setting::{self, Handled, TokenSetting},
    *,
};
use rpc::{object, str_field, string};

const ID: &str = "hal.codex";
/// Codex's icon: in the manifest, Settings and what it announces.
const ICON: &str = "codex";
/// The panel that draws a Codex thread's cost.
const THREAD_COST: &str = "thread-cost";
/// `codex login`, the command Terminal runs for us; `DEVICE_AUTH` added for
/// a sign-in on another device.
const LOGIN: [&str; 2] = ["codex", "login"];
const DEVICE_AUTH: &str = "--device-auth";
const SESSIONS: &str = "sessions";
/// Per-session stream byte offset key prefix (`offset:<id>`).
const OFFSET_PREFIX: &str = "offset:";
/// The short-lived app-server that lists models.
const PROBE: &str = "probe";
/// `codex --version`, run while Codex is off to tell whether it's installed.
const DETECT: &str = "detect";
/// The short-lived app-server that reads `account/rateLimits/read`.
const QUOTA: &str = "quota";
/// Re-check the usage allowance when Settings opens again after this many seconds.
const QUOTA_STALE_SECS: u64 = 60;
/// Timer: Settings opened; read the allowance if it's old (outside `render`).
const QUOTA_CHECK: &str = "quota-check";
/// The allowance source this plugin publishes (`hal_sdk::allowance`).
const SOURCE: &str = "codex";
/// The short-lived app-server that spends a reset credit: followed by the
/// attempt's id, so a stopped one's output and exit can't pass for a later
/// attempt's.
const RESET: &str = "allowance-reset:";
/// Gives up waiting for an attempt's answer (it's unknown then): followed
/// by the attempt's id. Timers outlive the attempt (and a reload), so the
/// id says which one it was for.
const RESET_TIMEOUT: &str = "allowance-reset-timeout:";
/// How long to wait for it, in milliseconds.
const RESET_TIMEOUT_MS: u32 = 60_000;
/// Our Settings section, a tab in Settings › Providers.
const SETTINGS: &str = "settings";
/// `host::kv_*`: `on` once the user turned Codex on. Unset: off.
const ENABLED_KEY: &str = "enabled";
/// The command that turns Codex on or off.
const TOGGLE: &str = "toggle";
const INSTALL_URL: &str = "https://developers.openai.com/codex";
/// The composer: its `models` panel lists our models to tick or untick.
const COMPOSER: &str = "hal.composer";
const USAGE: &str = "hal.usage";

/// Whether Codex can run threads, as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq)]
enum Status {
    /// Turned off in Settings: Codex isn't run.
    #[default]
    Off,
    /// Asking Codex for its models.
    Looking,
    /// Codex answered with this many models.
    Ready(usize),
    /// Why Codex can't run threads.
    Unavailable(String),
}

/// One agent: the `codex app-server` process whose id is the session id.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "persisted session state: independent flags, read back by older and newer builds"
)]
struct Sess {
    /// Where the next unread line of its output starts.
    offset: u64,
    next_id: u64,
    /// The Codex thread, once started.
    thread: Option<String>,
    /// The completed turn a text-only sample can use.
    last_turn: Option<String>,
    /// The running turn: `Some("")` while `turn/start` hasn't answered.
    turn: Option<String>,
    cwd: String,
    mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    resolved_model: Option<String>,
    hal_thread: String,
    local_settings_pending: bool,
    turn_model: Option<String>,
    plan_updates: u64,
    skill_paths: BTreeMap<String, String>,
    questions: BTreeMap<String, (Value, Value)>,
    /// Requests waiting for an answer: id → what for (`thread`, `turn`, …).
    pending: BTreeMap<String, String>,
    /// Input for a turn that couldn't start yet (no thread, or one starting).
    queued: Vec<Value>,
    /// Stop was asked for while `turn/start` hadn't answered: interrupt the
    /// turn as soon as it has an id.
    interrupt: bool,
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
    children: children::Children,
    terminals: terminals::Terminals,
    terminal_list_unavailable: bool,
    /// The last context-window report.
    usage: Option<agent::ContextUsage>,
    /// Its skills' setup: the app's root and the imported skills it took,
    /// kept for as long as the process runs, reloads included.
    setup: skills::Setup,
    /// The app sent it imported skills (or none): its skill list is its
    /// own, reported to its thread, not as the folder's (which the app's
    /// probes, given the newest skills, report).
    own_catalog: bool,
    /// `thread/start`, `resume` or `fork` (method, params), waiting for the
    /// skills to be set up.
    deferred_thread: Option<String>,
    deferred_params: Option<Value>,
    /// The session's developer instructions ([`instructions`]).
    instructions: Option<String>,
    /// The Codex thread whose instructions a resumed or forked one carries
    /// (`None` for a new thread, which Codex gives them itself): Codex keeps
    /// them from when that thread began ([`instructions_note`]).
    instructions_of: Option<String>,
    /// Its project's extra folders, writable beside `cwd` in every turn.
    dirs: Vec<String>,
}
persist!(Sess {
    offset,
    next_id,
    thread,
    last_turn,
    turn,
    cwd,
    mode,
    model,
    effort,
    resolved_model,
    hal_thread,
    local_settings_pending,
    turn_model,
    plan_updates,
    skill_paths,
    questions,
    pending,
    queued,
    interrupt,
    steering,
    approvals,
    last_tool,
    tools,
    children,
    terminals,
    terminal_list_unavailable,
    usage,
    setup,
    own_catalog,
    deferred_thread,
    deferred_params,
    instructions,
    instructions_of,
    dirs
});

/// What Stop does, given where the session's turn is.
#[derive(Debug, PartialEq)]
enum StopPlan {
    /// A turn with an id is running: `turn/interrupt` it.
    Interrupt,
    /// `turn/start` hasn't answered: interrupt the turn once it has an id.
    WhenStarted,
    /// No turn yet, but input waits for the thread (or there's no thread):
    /// drop the input and end the turn.
    DropQueued,
    /// Nothing is running.
    Nothing,
}

impl Sess {
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(hash_twice, reason = "the question stays if the answer can't be written")
    )]
    fn answer_question(&mut self, id: &str, command: &Command) -> Result<bool, String> {
        let (request, input) = match command {
            Command::Allow { request, input, .. } => (request, input.as_ref()),
            Command::Deny { request } => (request, None),
            _ => return Ok(false),
        };
        let Some((server, params)) = self.questions.get(&request.request_id) else {
            return Ok(false);
        };
        Codex::write(id, &rpc::response(server.clone(), rpc::question_answer(params, input)))?;
        self.questions.remove(&request.request_id);
        if let Some(tool_use_id) = request.tool_use_id.clone() {
            emit(
                id,
                &[Event::ToolResults {
                    parent_tool_use_id: None,
                    results: vec![agent::ToolResult {
                        tool_use_id,
                        content: if input.is_some() { "Answered" } else { "Declined" }.into(),
                        is_error: false,
                    }],
                }],
            );
        }
        Ok(true)
    }

    fn collaboration_mode(&self, mode: PermissionMode) -> Option<Value> {
        let model =
            self.model.as_deref().filter(|m| *m != "default").or(self.resolved_model.as_deref())?;
        let settings = object([
            ("model", string(model)),
            ("reasoning_effort", self.effort.as_deref().map_or(Value::Null, string)),
            ("developer_instructions", Value::Null),
        ]);
        Some(object([
            ("mode", string(if mode == PermissionMode::Plan { "plan" } else { "default" })),
            ("settings", settings),
        ]))
    }

    fn record_usage(&mut self, params: &Value) -> Option<Event> {
        self.usage = rpc::context_usage(params);
        let model = self
            .turn_model
            .clone()
            .or_else(|| self.resolved_model.clone())
            .or_else(|| self.model.clone());
        rpc::request_usage(params, model, None).map(|(usage, _)| usage)
    }

    fn reset_turn_model(&mut self) -> Option<Event> {
        self.turn_model.take()?;
        Some(Event::SessionInfo {
            session_id: self.thread.clone()?,
            model: self.resolved_model.clone(),
            cwd: None,
            permission_mode: None,
            skills: Vec::new(),
        })
    }

    /// Adopted after a reload with its thread running: its setup is
    /// settled, even as saved by a build that didn't keep that.
    fn adopted(&mut self) {
        if self.thread.is_some() {
            self.setup.settled = true;
        }
    }

    /// The answer `message` to its setup's request for `purpose`: the next
    /// step, and what to tell. Whatever the step, its routes (`skill_paths`)
    /// lose what's no longer verified at once, before anything is sent or
    /// flushed, even when the next request can't be written.
    fn setup_answer(&mut self, purpose: &str, message: &Value) -> (skills::Next, Vec<Event>) {
        let next = self.setup.answer(purpose, message);
        let before = self.skill_paths.len();
        let setup = &self.setup;
        self.skill_paths.retain(|name, path| setup.verified(name, path));
        let changed = self.skill_paths.len() != before;
        let events = match (&next, message.get("result")) {
            (skills::Next::Done, Some(result)) => self.listed(result),
            // Kept, but on a list that can be read: offer what it verifies
            // (a skill of Codex's own just added among them).
            (skills::Next::Kept, Some(result))
                if purpose == skills::LIST && self.setup.readable(result) =>
            {
                self.listed(result)
            }
            // Something failed once settled, or a route went: tell what's
            // still offered.
            _ if matches!(next, skills::Next::Kept) || changed => self.told(),
            _ => Vec::new(),
        };
        (next, events)
    }

    /// Its routes, as its thread hears of them (a session with its own
    /// catalog).
    fn told(&self) -> Vec<Event> {
        if self.own_catalog {
            return vec![Event::Skills { names: self.skill_paths.keys().cloned().collect() }];
        }
        Vec::new()
    }

    /// Its final skill list (`skills/list`'s `result`): the skills a turn
    /// can mention. A session with its own catalog tells its thread, as the
    /// whole list even when empty (`Event::Skills`); an older app's goes to
    /// the folder's.
    fn listed(&mut self, result: &Value) -> Vec<Event> {
        if !self.own_catalog {
            self.skill_paths = skills::publish(&self.cwd, result, &self.setup);
            return Vec::new();
        }
        self.skill_paths = skills::catalog(&self.cwd, result, &self.setup).1;
        vec![Event::Skills { names: self.skill_paths.keys().cloned().collect() }]
    }

    fn report_settings(&mut self, method: &str, params: &Value) -> Option<Event> {
        let session_id = self.thread.clone()?;
        let model = if method == "model/rerouted" {
            self.turn_model = str_field(params, "toModel");
            self.turn_model.clone()
        } else {
            if self.local_settings_pending {
                return None;
            }
            let settings = params.get("threadSettings")?;
            let model = str_field(settings, "model");
            if self.resolved_model != model && self.model.as_deref().is_some_and(|m| m != "default")
            {
                self.model.clone_from(&model);
            }
            self.resolved_model.clone_from(&model);
            if settings.get("effort").is_some() {
                let effort = str_field(settings, "effort");
                if effort != self.effort {
                    self.effort.clone_from(&effort);
                    if !self.hal_thread.is_empty() {
                        host::set_effort(&self.hal_thread, effort.as_deref());
                    }
                }
            }
            if let Some(mode) = rpc::reported_mode(settings, self.mode) {
                self.mode = Some(mode);
            }
            model
        };
        Some(Event::SessionInfo {
            session_id,
            cwd: None,
            model,
            permission_mode: self.mode,
            skills: Vec::new(),
        })
    }

    /// A `thread/start`, `resume` or `fork` is waiting for its answer.
    fn starting_thread(&self) -> bool {
        self.deferred_thread.is_some() || self.pending.values().any(|p| p == "thread")
    }

    fn stop_plan(&self) -> StopPlan {
        match self.turn.as_deref() {
            Some("") => StopPlan::WhenStarted,
            Some(_) if self.thread.is_some() => StopPlan::Interrupt,
            // No thread: input waits for it, or the host still thinks a turn
            // runs (it does whenever it sent something); either way only a
            // Result ends that.
            _ if !self.queued.is_empty() || self.thread.is_none() => StopPlan::DropQueued,
            _ => StopPlan::Nothing,
        }
    }

    /// Whether to approve an incoming server request without prompting:
    /// switching to Full access mid-turn takes effect on the next `turn/start`,
    /// so non-elicitation approvals arriving during the current turn are
    /// allowed directly.
    fn allows_by_itself(&self, elicitation: bool) -> bool {
        self.mode == Some(PermissionMode::FullAccess) && !elicitation
    }
}

/// Codex's feature that offers its question tool (`request_user_input`)
/// outside Plan mode too. Codex 0.178 lists it as under development.
const QUESTION_FEATURE: &str = "features.default_mode_request_user_input";

/// How a thread asks the user. Codex's own instructions for its Default mode
/// keep the question tool for optional questions and have the model write
/// the ones it needs answered as text; the app shows a card for whatever the
/// tool asks. Tool search is named because Codex 0.178 defers the tool: asked
/// in a live turn whether it had it, the model said no until it searched.
const QUESTION_NOTE: &str = "Halicarnassus shows `request_user_input` to the user as a question \
    card and waits for the answer. When you need the user's answer, ask with that tool, also \
    when you can't continue without the answer; find it with tool search if it isn't listed. \
    Don't write such questions as plain text. If the tool isn't available, end your reply on \
    the question.";

/// A session's developer instructions: the host's (`append_system_prompt`),
/// then [`QUESTION_NOTE`].
fn instructions(host: Option<&str>) -> String {
    match host.map(str::trim).filter(|host| !host.is_empty()) {
        Some(host) => format!("{host}\n\n{QUESTION_NOTE}"),
        None => QUESTION_NOTE.to_owned(),
    }
}

/// A thread's config overrides: Hal's MCP server and [`QUESTION_FEATURE`].
/// The feature goes here and not in `session_spawn`: Codex ignores a feature
/// it doesn't know in a request, but won't start with one in `-c`.
fn thread_config(hal: &agent::HalTools, cwd: &str) -> Value {
    let mut config = BTreeMap::from([(QUESTION_FEATURE.to_owned(), Value::Bool(true))]);
    if let Value::Object(mcp) = hal_mcp_config(hal, cwd) {
        config.extend(mcp);
    }
    Value::Object(config)
}

/// Where the digest of the instructions a Codex thread last received is
/// kept (`host::kv`, so it outlives the session).
fn instructions_key(thread: &str) -> String {
    format!("instructions:{thread}")
}

/// A stable digest of instructions (FNV-1a, 64 bits), so storage holds a
/// short value per thread rather than the text.
fn instructions_digest(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// What to tell a thread that carries instructions from an earlier session
/// (`carried`: their digest, `None` when unknown) so that it follows
/// `current`. `None` when they're the same, or when there's nothing to say.
fn instructions_note(carried: Option<&str>, current: &str) -> Option<String> {
    if carried == Some(instructions_digest(current).as_str()) {
        return None;
    }
    if current.trim().is_empty() {
        return carried.map(|_| {
            "The instructions Halicarnassus gave you earlier in this thread no longer apply."
                .to_owned()
        });
    }
    Some(format!(
        "Halicarnassus changed your instructions for this thread. These replace the ones it \
         gave you earlier:\n\n{current}"
    ))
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

/// The end of a turn Stop dropped before it started, as Codex reports one it
/// interrupted.
fn interrupted() -> Event {
    Event::Result(agent::TurnResult {
        is_error: true,
        subtype: "error_during_execution".into(),
        ..Default::default()
    })
}

/// A reset credit being spent: the attempt, and the app-server's output.
struct ResetRun {
    record: Record,
    /// A new attempt, or "Check again": a refusal of a resend may follow a
    /// first send that went through, so it stays unknown.
    begun: Begun,
    /// The app-server's process id.
    process: String,
    lines: Lines,
    said: Vec<String>,
}

/// The timer that gives up on attempt `id`.
fn reset_timeout(id: &str) -> String {
    format!("{RESET_TIMEOUT}{id}")
}

/// Whether the timer `token` gives up on the attempt being sent now.
fn times_out(token: &str, current: Option<&str>) -> bool {
    token.strip_prefix(RESET_TIMEOUT).is_some_and(|id| current == Some(id))
}

/// When Codex compacts a conversation on its own: the context size it works
/// to (`model_auto_compact_token_limit`). Auto leaves it to Codex, which
/// compacts near the model's window. The presets stay under the smallest
/// window its models have (about 258k).
const AUTO_COMPACT: token_setting::Spec = token_setting::Spec {
    key: "auto-compact-window",
    stops: &[None, Some(100_000), Some(150_000), Some(200_000), Some(250_000)],
    default: None,
    none_label: "Auto",
    size_prefix: "",
    min: 50_000,
};

/// The auto-compact window setting ([`AUTO_COMPACT`]).
struct AutoCompact(TokenSetting);

impl Default for AutoCompact {
    fn default() -> Self {
        Self(TokenSetting::new(AUTO_COMPACT))
    }
}
#[derive(Default)]
struct Codex {
    /// Runs `codex update` at launch, daily and on request.
    cli: CliUpdate,
    queries: Queries,
    /// Folders where imported skills couldn't be taken off again
    /// ([`skills::Next::Failed`]): their processes start without imports
    /// until the plugin reloads.
    no_imports: BTreeSet<String>,
    drawer: drawer::DrawerReads,
    sessions: BTreeMap<String, Sess>,
    lines: BTreeMap<String, Lines>,
    /// The model probe's output so far, and anything it said that isn't JSON.
    probe: Option<(Lines, Vec<String>)>,
    /// The usage-allowance check running now: its lines and any non-JSON text.
    quota_proc: Option<(Lines, Vec<String>)>,
    /// The last usage allowance report read, and when (Unix seconds).
    quota: Option<(quota::Quota, u64)>,
    /// Why the last usage-allowance check failed.
    quota_error: Option<String>,
    /// The Settings view that last triggered an automatic usage check.
    settings_view: Option<u64>,
    /// The auto-compact window, applied to sessions started after it changes.
    compact: AutoCompact,
    /// When the read under way began.
    quota_started: u64,
    /// When the last full read began: its reset credits are that recent.
    /// A session's `account/rateLimits/updated` leaves them as they were.
    credits_read_at: Option<u64>,
    /// The allowance published from `quota`, and the reset attempts.
    allowance: Emitter,
    /// The reset being sent now.
    reset: Option<ResetRun>,
    /// The user turned Codex on (in Settings).
    enabled: bool,
    status: Status,
    /// Whether `codex` is installed, once a probe or `provider.detect`
    /// found out.
    installed: Option<bool>,
    enable_after_detect: bool,
    /// Why turning Codex off was refused (it's the last provider on).
    refused: Option<String>,
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[codex] events for {session}: {err}"));
    }
}

fn sample_text(message: &Value) -> Result<String, String> {
    if let Some(error) = message.get("error").and_then(|e| str_field(e, "message")) {
        return Err(error);
    }
    message
        .get("result")
        .and_then(|r| str_field(r, "text"))
        .ok_or_else(|| "Codex returned no assistant text.".to_owned())
}

fn provide(
    available: bool,
    note: &str,
    models: Vec<agent::Model>,
    off: bool,
    installed: Option<bool>,
    loading: bool,
) {
    let info = ProviderInfo {
        model_prefixes: Vec::new(),
        loading,
        utility: Some(agent::Utility::AfterTurn),
        fast_model: models
            .iter()
            .find(|m| {
                m.value.contains("mini")
                    || m.value.contains("spark")
                    || m.description.to_ascii_lowercase().starts_with("fast")
            })
            .map(|m| m.value.clone()),
        name: "Codex".into(),
        available,
        note: note.into(),
        models,
        echoes: false,
        prepares: false,
        off,
        installed,
        imports_skills: true,
        cant_move: None,
        blurb: "OpenAI's coding agent.".into(),
        install_url: Some("https://developers.openai.com/codex".into()),
        resume_hint: Some("Resumes with codex resume".into()),
        icon: Some(ICON.into()),
        cost_panel: Some(THREAD_COST.into()),
        diagrams_skill: Some("diagrams".into()),
        sign_in: vec![login_command(false), login_command(true)],
        prices: prices::all(),
        models_dev: vec!["openai".into()],
        ..ProviderInfo::default()
    };
    if let Err(err) = agent::provide(&info) {
        host::log(&format!("[codex] {err}"));
    }
}

/// `codex login`, with `--device-auth` for a sign-in on another device.
fn login_command(device: bool) -> Vec<String> {
    let mut command: Vec<String> = LOGIN.map(str::to_owned).into();
    if device {
        command.push(DEVICE_AUTH.to_owned());
    }
    command
}

/// `codex app-server`, with the thread's environment and auto-compact window
/// (`None`: Codex's own). Hal's MCP server stays off until the thread has
/// the host's routing configuration.
fn session_spawn(config: &StartRequest, compact_window: Option<u64>) -> Spawn {
    let mut cmd = vec!["codex".to_owned(), "app-server".to_owned()];
    if let Some(window) = compact_window {
        cmd.extend(["-c".to_owned(), format!("model_auto_compact_token_limit={window}")]);
    }
    let key = format!("mcp_servers.{}", config.hal.mcp.name);
    // Even disabled entries need a valid transport in Codex's base config.
    cmd.extend([
        "-c".to_owned(),
        format!("{key}.command=\"/usr/bin/false\""),
        "-c".to_owned(),
        format!("{key}.enabled=false"),
    ]);
    let mut spawn = Spawn::new(cmd).cwd(&config.cwd);
    for (name, value) in &config.env {
        spawn = spawn.env(name, value);
    }
    spawn
}

/// Put the routing values in the thread request on stdin. Codex merges the
/// request's literal env entries over project and user config, then applies
/// the merged literal env after inherited variables when launching MCP.
/// An empty CLI env table would merge into the existing table and leave its
/// literal entries in place.
fn hal_mcp_config(hal: &agent::HalTools, cwd: &str) -> Value {
    let mcp = &hal.mcp;
    // An inherited or configured HAL_DATA_DIR would take precedence over
    // HAL_SOCKET in the Hal CLI. Use only the socket chosen by the host.
    // Windows has no `env`: there the CLI runs directly, without the
    // `env -u HAL_DATA_DIR` guard, so a HAL_DATA_DIR Codex's config sets wins there.
    let (command, args) = if hal_sdk::path::is_windows(&mcp.command) {
        (mcp.command.as_str(), mcp.args.iter().map(|arg| string(arg)).collect())
    } else {
        let args = [string("-u"), string("HAL_DATA_DIR"), string("--")]
            .into_iter()
            .chain(std::iter::once(string(&mcp.command)))
            .chain(mcp.args.iter().map(|arg| string(arg)))
            .collect();
        ("/usr/bin/env", args)
    };
    let server = object([
        ("enabled", Value::Bool(true)),
        // The socket is on this host. Don't send the process or its env to a
        // configured executor, or let config choose the server's directory.
        ("environment_id", string("local")),
        ("cwd", string(cwd)),
        ("command", string(command)),
        ("args", Value::Array(args)),
        (
            "env",
            Value::Object(
                mcp.env.iter().map(|(key, value)| (key.clone(), string(value))).collect(),
            ),
        ),
        ("env_vars", Value::Array(vec![])),
        ("required", Value::Bool(false)),
        ("startup_readiness", string("connection")),
        // Codex 0.172's default. Seconds takes precedence over its legacy ms field.
        ("startup_timeout_sec", Value::Number(30.)),
        ("default_tools_approval_mode", string(hal_approval(&hal.rules))),
    ]);
    object([("mcp_servers", Value::Object(BTreeMap::from([(mcp.name.clone(), server)])))])
}

/// Codex's approval mode for the `hal` MCP server: `prompt` (ask before
/// every call) when the thread's ask rules cover `hal` commands
/// ([`agent::Rules::asks_before_hal`]), else `approve`.
fn hal_approval(rules: &agent::Rules) -> &'static str {
    if rules.asks_before_hal() { "prompt" } else { "approve" }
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

impl Codex {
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
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        sess.next_id += 1;
        let n = sess.next_id;
        Self::write(id, &rpc::request(n, method, params))?;
        sess.pending.insert(n.to_string(), purpose.to_owned());
        Ok(n.to_string())
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        session_spawn(config, self.compact.0.value()).start(id)?;
        let instructions = instructions(config.append_system_prompt.as_deref());
        self.lines.remove(id);
        state::clear_offset(id);
        self.sessions.insert(
            id.to_owned(),
            Sess {
                cwd: config.cwd.clone(),
                dirs: config.dirs.clone(),
                hal_thread: config.hal.thread.clone(),
                local_settings_pending: true,
                mode: Some(config.permission_mode),
                model: config.model.clone(),
                effort: config.effort.clone(),
                setup: skills::Setup::new(
                    &config.cwd,
                    config.hal.skills_dir.clone(),
                    config
                        .hal
                        .imported_skills
                        .clone()
                        .filter(|_| !self.no_imports.contains(&config.cwd)),
                ),
                own_catalog: config.hal.imported_skills.is_some(),
                instructions: Some(instructions.clone()),
                instructions_of: config.resume.clone(),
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
            object([
                ("clientInfo", client),
                ("capabilities", object([("experimentalApi", Value::Bool(true))])),
            ]),
        )?;
        Self::write(id, &rpc::notification("initialized"))?;
        // With skills to import, the thread waits for them to be set up
        // (`skills::Setup`).
        let importing = self.sessions.get(id).is_some_and(|s| s.setup.imports.is_some());
        if let Some(first) = self.sessions.get(id).map(|s| s.setup.start()) {
            self.setup_step(id, first)?;
        }
        let (approval, sandbox) = rpc::policy(config.permission_mode);
        let mut params = BTreeMap::from([
            ("cwd".to_owned(), string(&config.cwd)),
            ("config".to_owned(), thread_config(&config.hal, &config.cwd)),
            ("approvalPolicy".to_owned(), string(approval)),
            (
                "approvalsReviewer".to_owned(),
                string(rpc::approvals_reviewer(config.permission_mode)),
            ),
            ("sandbox".to_owned(), string(sandbox)),
        ]);
        if let Some(model) = config.model.as_ref().filter(|m| m.as_str() != "default") {
            params.insert("model".into(), string(model));
        }
        // The instructions can change between sessions (a thread moved
        // out of the background loses its worker note, a moved one is told
        // so), but Codex (CLI 0.172.0) applies them only on `thread/start`: a
        // resumed or forked thread keeps the instructions it began with.
        // Changed ones reach it as a note once its thread is up
        // (`deliver_instructions`).
        params.insert("developerInstructions".into(), string(&instructions));
        let method = match &config.resume {
            Some(thread) => {
                params.insert("threadId".into(), string(thread));
                if config.fork_session { "thread/fork" } else { "thread/resume" }
            }
            None => "thread/start",
        };
        if importing && let Some(sess) = self.sessions.get_mut(id) {
            sess.deferred_thread = Some(method.to_owned());
            sess.deferred_params = Some(Value::Object(params));
        } else {
            self.request(id, "thread", method, Value::Object(params))?;
        }
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    /// Start a turn with `input`, or join the running one.
    fn send(&mut self, id: &str, input: Value) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let Some(thread) = sess.thread.clone() else {
            // Starting or resuming the thread failed: nothing would run it.
            if !sess.starting_thread() {
                // The host counts the thread as running once a send is
                // accepted: only a Result ends that, an error alone wouldn't.
                let error = "Codex has no thread to run this in: starting it failed.";
                emit(id, &failed_turn(error.to_owned()));
                return Ok(());
            }
            sess.queued.push(input);
            return Ok(());
        };
        if sess
            .pending
            .values()
            .any(|purpose| skills::is_setup(purpose) || purpose == "instructions")
            && sess.turn.is_none()
        {
            sess.queued.push(input);
            return Ok(());
        }
        match sess.turn.clone() {
            // Starting: join it once it has an id.
            Some(turn) if turn.is_empty() => {
                sess.queued.push(input);
                Ok(())
            }
            Some(turn) => {
                let params = object([
                    ("threadId", string(&thread)),
                    ("input", skills::with_mentions(input.clone(), &sess.skill_paths)),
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
                    ("input".to_owned(), skills::with_mentions(input, &sess.skill_paths)),
                    ("approvalPolicy".to_owned(), string(rpc::policy(mode).0)),
                    ("approvalsReviewer".to_owned(), string(rpc::approvals_reviewer(mode))),
                    ("sandboxPolicy".to_owned(), rpc::sandbox_policy(mode, &sess.dirs)),
                    // Without it Codex sends reasoning items with no text.
                    ("summary".to_owned(), string("detailed")),
                ]);
                if let Some(model) = sess.model.clone().filter(|m| m != "default") {
                    params.insert("model".into(), string(&model));
                }
                if let Some(effort) = &sess.effort {
                    params.insert("effort".into(), string(effort));
                }
                if let Some(collaboration) = sess.collaboration_mode(mode) {
                    params.insert("collaborationMode".into(), collaboration);
                }
                sess.local_settings_pending = false;
                sess.turn = Some(String::new());
                self.request(id, "turn", "turn/start", Value::Object(params))?;
                Ok(())
            }
        }
    }

    /// Send the next request of the session's skill setup, or finish it.
    fn setup_step(&mut self, id: &str, next: skills::Next) -> Result<(), String> {
        match next {
            skills::Next::Request(purpose, method, params) => {
                self.request(id, purpose, method, params).map(|_| ())
            }
            skills::Next::Done | skills::Next::Kept => {
                self.skills_ready(id);
                Ok(())
            }
            skills::Next::Failed => {
                self.skills_failed(id);
                Ok(())
            }
        }
    }

    /// Imported skills may still be set on this app-server and can't be
    /// taken off: stop it rather than run a turn there, and start the
    /// folder's next one without imports (it's resumed on the next send).
    fn skills_failed(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else { return };
        self.no_imports.insert(sess.cwd.clone());
        sess.deferred_thread = None;
        sess.deferred_params = None;
        let waiting = std::mem::take(&mut sess.queued);
        let error = "Codex couldn't take imported skills off again, so its process was stopped. \
                     Send again to start it with its own skills only."
            .to_owned();
        host::log(&format!("[codex] {id}: {error}"));
        if waiting.is_empty() {
            emit(id, &[Event::CommandFailed { command: "start".into(), error }]);
        } else {
            emit(id, &failed_turn(error));
        }
        process::kill(id);
        self.save();
    }

    /// The session's skills are set up: start the thread that waited for
    /// them, else send what waited.
    fn skills_ready(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else { return };
        let (Some(method), params) = (sess.deferred_thread.take(), sess.deferred_params.take())
        else {
            return self.flush(id);
        };
        self.save();
        let params = params.unwrap_or_else(|| object([]));
        if let Err(err) = self.request(id, "thread", &method, params) {
            let error = format!("Codex couldn't start its thread: {err}");
            // Nothing would run what waits: end it as a failed send would.
            let waiting = self.sessions.get_mut(id).map(|s| std::mem::take(&mut s.queued));
            if waiting.is_some_and(|q| !q.is_empty()) {
                emit(id, &failed_turn(error));
            } else {
                emit(id, &[Event::CommandFailed { command: "start".into(), error }]);
            }
        }
    }

    /// Give a resumed or forked thread the host's instructions when they
    /// differ from the ones it last received (Codex keeps those), as a
    /// developer message added to its history, and record them as its own.
    /// Whether a note went out (its answer then runs the queued input).
    fn deliver_instructions(&mut self, id: &str) -> bool {
        let Some(sess) = self.sessions.get(id) else {
            return false;
        };
        let Some(thread) = sess.thread.clone() else {
            return false;
        };
        let current = sess.instructions.clone().unwrap_or_default();
        let digest = instructions_digest(&current);
        let note = sess.instructions_of.as_ref().and_then(|of| {
            let carried = host::kv_get(&instructions_key(of));
            instructions_note(carried.as_deref(), &current)
        });
        // Recorded before the note is answered, on purpose: retrying would
        // fail on every resume with a Codex that lacks `thread/inject_items`.
        let key = instructions_key(&thread);
        if host::kv_get(&key).as_deref() != Some(digest.as_str()) {
            host::kv_set(&key, Some(&digest));
        }
        let Some(note) = note else {
            return false;
        };
        let message = object([
            ("type", string("message")),
            ("role", string("developer")),
            (
                "content",
                Value::Array(vec![object([
                    ("type", string("input_text")),
                    ("text", string(&note)),
                ])]),
            ),
        ]);
        let params =
            object([("threadId", string(&thread)), ("items", Value::Array(vec![message]))]);
        match self.request(id, "instructions", "thread/inject_items", params) {
            Ok(_) => true,
            Err(err) => {
                host::log(&format!("[codex] instructions note for {id}: {err}"));
                false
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
            emit(id, &[Event::CommandFailed { command: "send".into(), error: err }]);
        }
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        if sess.answer_question(id, &command)? {
            self.save();
            return Ok(());
        }
        match command {
            Command::Send { content } => self.send(id, rpc::input(&content))?,
            Command::Interrupt => match sess.stop_plan() {
                StopPlan::Interrupt => {
                    // A message that waited for the turn to end (a failed
                    // steer) mustn't start the next one after a Stop.
                    sess.queued.clear();
                    self.interrupt(id)?;
                }
                StopPlan::WhenStarted => {
                    sess.interrupt = true;
                    sess.queued.clear();
                }
                StopPlan::DropQueued => {
                    sess.queued.clear();
                    emit(id, &[interrupted()]);
                }
                StopPlan::Nothing => {}
            },
            // Applied to the next turn.
            Command::SetModel { model } => {
                sess.local_settings_pending = true;
                sess.model = Some(model);
            }
            Command::SetEffort { effort } => {
                if sess.effort != effort {
                    sess.local_settings_pending = true;
                    sess.effort = effort;
                }
            }
            Command::SetMode { mode } => {
                sess.local_settings_pending = true;
                sess.mode = Some(mode);
            }
            Command::ContextUsage => {
                // Known once a request has been made.
                if let Some(usage) = sess.usage.clone() {
                    emit(id, &[Event::ContextUsage(usage)]);
                }
            }
            Command::StopTask { task_id } if sess.terminals.process_for(&task_id).is_some() => {
                let process = sess.terminals.process_for(&task_id).unwrap_or_default();
                let thread = sess.thread.as_deref().ok_or("No Codex thread for this terminal.")?;
                let params = object([("threadId", string(thread)), ("processId", string(process))]);
                self.request(
                    id,
                    &format!("stop-terminal:{task_id}"),
                    "thread/backgroundTerminals/terminate",
                    params,
                )?;
            }
            Command::StopTask { task_id } => {
                if sess.thread.as_deref() == Some(&task_id) || !sess.children.running(&task_id) {
                    return Err("This Codex agent has no running task.".into());
                }
                let params = object([
                    ("threadId", string(&task_id)),
                    ("limit", Value::Number(1.)),
                    ("itemsView", string("notLoaded")),
                ]);
                self.request(id, &format!("stop-child:{task_id}"), "thread/turns/list", params)?;
            }
            Command::Allow { request, remember, .. } => {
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

    /// Interrupt the running turn (it has an id).
    fn interrupt(&mut self, id: &str) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        sess.interrupt = false;
        let (Some(thread), Some(turn)) = (sess.thread.clone(), sess.turn.clone()) else {
            return Ok(());
        };
        let params = object([("threadId", string(&thread)), ("turnId", string(&turn))]);
        self.request(id, "interrupt", "turn/interrupt", params)?;
        Ok(())
    }

    /// The turn has its id now: interrupt it if Stop came while it started.
    fn interrupt_if_asked(&mut self, id: &str) {
        let asked = self
            .sessions
            .get(id)
            .is_some_and(|s| s.interrupt && s.turn.as_deref().is_some_and(|t| !t.is_empty()));
        if asked && let Err(err) = self.interrupt(id) {
            emit(id, &[Event::CommandFailed { command: "interrupt".into(), error: err }]);
        }
    }

    fn stop(&mut self, id: &str) {
        if id.starts_with("utility-") {
            // The host dropped a timed-out sample. The source session keeps running.
            if let Some((source, request_id)) = self.sessions.iter().find_map(|(source, s)| {
                let key = s.pending.iter().find(|(_, p)| p.as_str() == id)?.0;
                Some((source.clone(), Value::parse(key)?))
            }) && let Err(error) = self.request(
                &source,
                "cancel-sample",
                "thread/sample/cancel",
                object([("requestId", request_id)]),
            ) {
                host::log(&format!("[codex] cancelling sample for {source}: {error}"));
            }
            return;
        }
        process::kill(id);
        if !process::is_running(id) {
            process::forget(id);
        }
        self.sessions.remove(id);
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

    /// Whether a server notification can mutate persisted [`Sess`] state.
    /// Defaults to `true` (fail-safe) except for pure streaming delta notifications.
    fn notification_mutates_session(method: &str) -> bool {
        !matches!(
            method,
            "item/agentMessage/delta"
                | "item/reasoning/textDelta"
                | "item/reasoning/summaryTextDelta"
                | "item/reasoning/summaryPartAdded"
                | "item/plan/delta"
                | "item/commandExecution/outputDelta"
                | "item/fileChange/outputDelta"
        )
    }

    /// One message from the app-server: a response, a request or a notification.
    /// Returns the emitted events and whether persisted session state changed.
    fn message(&mut self, id: &str, message: &Value) -> (Vec<Event>, bool) {
        let rpc_id = message.get("id");
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").unwrap_or(&Value::Null);
        match (rpc_id, method) {
            (Some(rpc_id), None) => (self.response(id, rpc_id, message), true),
            (Some(rpc_id), Some(method)) => {
                (self.server_request(id, rpc_id.clone(), method, params), true)
            }
            (None, Some(method)) => {
                let events = self.notification(id, method, params);
                (events, Self::notification_mutates_session(method))
            }
            (None, None) => (Vec::new(), false),
        }
    }

    fn request_failed(
        &mut self,
        id: &str,
        purpose: &str,
        error: String,
        error_value: &Value,
        steered: Option<Value>,
    ) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else { return Vec::new() };
        match purpose {
            "terminals" => {
                sess.terminal_list_unavailable = error_value.get("code").and_then(Value::as_f64)
                    == Some(-32601.)
                    || error.contains("experimentalApi");
                host::log(&format!("[codex] background terminals: {error}"));
                if sess.terminal_list_unavailable && sess.turn.is_none() {
                    sess.terminals.after_turn()
                } else {
                    Vec::new()
                }
            }
            // The message didn't join the turn: it starts the next one,
            // now if the turn has ended, or when it does
            // (`turn/completed` flushes the queue).
            "steer" => {
                if let Some(input) = steered {
                    sess.queued.push(input);
                    if sess.turn.is_none() {
                        self.flush(id);
                    } else {
                        host::log(&format!("[codex] steer: {error}; waiting for the turn"));
                    }
                }
                Vec::new()
            }
            // The thread works without it: say so, and run what waited.
            "instructions" => {
                host::log(&format!("[codex] instructions note for {id}: {error}"));
                self.flush(id);
                vec![Event::CommandFailed { command: purpose.to_owned(), error }]
            }
            // Nothing will run: end the turn the thread is waiting on.
            "thread" | "turn" => {
                sess.turn = None;
                sess.interrupt = false;
                // Without a thread nothing would ever run them.
                if purpose == "thread" {
                    sess.queued.clear();
                }
                failed_turn(error)
            }
            _ => vec![Event::CommandFailed { command: purpose.to_owned(), error }],
        }
    }
    fn response(&mut self, id: &str, rpc_id: &Value, message: &Value) -> Vec<Event> {
        let key = rpc::id_key(rpc_id);
        let Some(sess) = self.sessions.get_mut(id) else {
            return Vec::new();
        };
        let Some(purpose) = sess.pending.remove(&key) else {
            return Vec::new();
        };
        if purpose.starts_with("utility-") {
            let text = sample_text(message);
            hal_sdk::utility::finish(&purpose, text);
            return Vec::new();
        }
        if purpose == "recover-model" {
            sess.resolved_model = message
                .get("result")
                .and_then(|r| r.get("thread"))
                .and_then(|t| str_field(t, "model"));
            return Vec::new();
        }
        if skills::is_setup(&purpose) {
            let (next, events) = sess.setup_answer(&purpose, message);
            let imported = !(sess.setup.chosen.is_empty() && sess.setup.removed.is_empty());
            let settled = sess.setup.settled;
            self.save();
            if let Err(err) = self.setup_step(id, next) {
                host::log(&err);
                // Roots it couldn't put right may still be set: while
                // starting, stop it; once its thread runs, keep it (only
                // what's verified is offered, `Sess::listed`).
                if imported && !settled { self.skills_failed(id) } else { self.skills_ready(id) }
            }
            return events;
        }
        let steered = sess.steering.remove(&key);
        if let Some(error) = message.get("error") {
            let error = str_field(error, "message").unwrap_or_else(|| error.to_string());
            return self.request_failed(
                id,
                &purpose,
                error,
                message.get("error").unwrap_or(&Value::Null),
                steered,
            );
        }
        let result = message.get("result").unwrap_or(&Value::Null);
        if purpose == "terminals" {
            let events = sess.terminals.page(result);
            if let Some(cursor) = str_field(result, "nextCursor")
                && let Some(thread) = sess.thread.clone()
            {
                self.list_terminals(id, &thread, Some(cursor));
            }
            return events;
        }
        if let Some(task) = purpose.strip_prefix("stop-terminal:") {
            if result.get("terminated") == Some(&Value::Bool(true)) {
                return sess.terminals.stopped(task);
            }
            if sess.terminals.process_for(task).is_some() {
                return vec![Event::CommandFailed {
                    command: "stop_task".into(),
                    error: "Codex could not terminate this terminal.".into(),
                }];
            }
            return Vec::new();
        }
        if let Some(child) = purpose.strip_prefix("stop-child:") {
            if !sess.children.running(child) {
                return Vec::new();
            }
            return self.stop_child_turn(id, child, result);
        }
        match purpose.as_str() {
            "thread" => {
                let thread = result.get("thread");
                sess.thread = thread.and_then(|t| str_field(t, "id"));
                let model = str_field(result, "model");
                sess.resolved_model.clone_from(&model);
                let event = sess.thread.clone().map(|session_id| Event::SessionInfo {
                    session_id,
                    cwd: str_field(result, "cwd").or_else(|| Some(sess.cwd.clone())),
                    model,
                    permission_mode: sess.mode,
                    skills: sess.skill_paths.keys().cloned().collect(),
                });
                // Queued input waits for the note: a turn started meanwhile
                // might not see it.
                if !self.deliver_instructions(id) {
                    self.flush(id);
                }
                event.into_iter().collect()
            }
            "instructions" => {
                self.flush(id);
                Vec::new()
            }
            "turn" => {
                if let Some(turn) = result.get("turn").and_then(|t| str_field(t, "id")) {
                    // Unless it has already ended (`turn/completed` came first).
                    if sess.turn.as_deref() == Some("") {
                        sess.turn = Some(turn);
                    }
                }
                self.interrupt_if_asked(id);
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
        if method == "item/tool/requestUserInput" {
            if let Some((request, row)) = rpc::question(&ours, params) {
                sess.questions.insert(ours, (rpc_id, params.clone()));
                return vec![row, Event::PermissionRequest(request)];
            }
            if let Err(err) =
                Self::write(id, &rpc::error_response(rpc_id, "Unsupported question form"))
            {
                host::log(&err);
            }
            return Vec::new();
        }
        let elicitation = method == "mcpServer/elicitation/request";
        let request = if elicitation {
            let last = sess.last_tool.as_ref().and_then(|t| sess.tools.get_key_value(t));
            rpc::elicitation_request(&ours, params, last)
        } else {
            rpc::permission_request(&ours, method, params, &sess.tools)
        };
        match request {
            Some(_) if sess.allows_by_itself(elicitation) => {
                let answer = object([("decision", string("accept"))]);
                if let Err(err) = Self::write(id, &rpc::response(rpc_id, answer)) {
                    host::log(&format!("[codex] {err}"));
                }
                Vec::new()
            }
            Some(request) => {
                sess.approvals.insert(ours, (rpc_id, elicitation));
                vec![Event::PermissionRequest(request)]
            }
            None => {
                // Not something the app shows yet.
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

    fn stop_child_turn(&mut self, id: &str, child: &str, result: &Value) -> Vec<Event> {
        let turn = result
            .get("data")
            .and_then(Value::as_array)
            .and_then(|turns| turns.first())
            .filter(|turn| turn.get("status").and_then(Value::as_str) == Some("inProgress"))
            .and_then(|turn| str_field(turn, "id"));
        let result = turn
            .ok_or_else(|| "Codex did not report an active child turn.".to_owned())
            .and_then(|turn| {
                let params = object([("threadId", string(child)), ("turnId", string(&turn))]);
                self.request(id, "stop_task", "turn/interrupt", params)
            });
        result
            .err()
            .map(|error| Event::CommandFailed { command: "stop_task".into(), error })
            .into_iter()
            .collect()
    }

    fn list_terminals(&mut self, id: &str, thread: &str, cursor: Option<String>) {
        let params = object([
            ("threadId", string(thread)),
            ("cursor", cursor.map_or(Value::Null, Value::String)),
        ]);
        if let Err(error) = self.request(id, "terminals", "thread/backgroundTerminals/list", params)
        {
            host::log(&format!("[codex] background terminals: {error}"));
        }
    }

    fn terminal_events(&mut self, id: &str, method: &str, params: &Value) -> Vec<Event> {
        let Some(sess) = self.sessions.get_mut(id) else { return Vec::new() };
        // Once the parent advances with a command still open, Codex can
        // distinguish a yielded terminal from an ordinary foreground command.
        let inspect = matches!(
            method,
            "item/started"
                | "turn/completed"
                | "thread/tokenUsage/updated"
                | "item/commandExecution/terminalInteraction"
        ) && sess.terminals.undiscovered()
            && !sess.terminal_list_unavailable
            && !sess.pending.values().any(|p| p == "terminals");
        let inspect = inspect.then(|| sess.thread.clone()).flatten();
        let mut extra = Vec::new();
        if let Some(item) = params.get("item") {
            extra = sess.terminals.item(method, item);
        }
        if let Some(thread) = inspect {
            self.list_terminals(id, &thread, None);
        }

        extra
    }

    fn notification(&mut self, id: &str, method: &str, params: &Value) -> Vec<Event> {
        // Any session's: they share the account.
        if method == "account/rateLimits/updated" {
            if let Some(snapshot) = params.get("rateLimits") {
                self.rate_limits_updated(snapshot);
            }
            return Vec::new();
        }
        let Some(sess) = self.sessions.get_mut(id) else { return Vec::new() };
        if method == "serverRequest/resolved" {
            let key = params.get("requestId").map(|r| format!("a{}", rpc::id_key(r)));
            if let Some(key) = key
                && (sess.approvals.remove(&key).is_some() || sess.questions.remove(&key).is_some())
            {
                return vec![Event::PermissionWithdrawn { request_id: key }];
            }
            return Vec::new();
        }
        if let Some(thread) = params.get("threadId").and_then(Value::as_str)
            && sess.thread.as_deref().is_some_and(|root| root != thread)
        {
            if method == "turn/completed" {
                self.drawer.finished(thread);
            }
            return sess.children.child_notification(thread, method, params);
        }
        if method == "turn/plan/updated" {
            sess.plan_updates += 1;
            let key = format!(
                "{}:plan:{}",
                str_field(params, "turnId").unwrap_or_default(),
                sess.plan_updates
            );
            return rpc::plan(&key, params);
        }
        if matches!(method, "thread/settings/updated" | "model/rerouted") {
            return sess.report_settings(method, params).into_iter().collect();
        }
        if method == "skills/changed" {
            if !sess.pending.values().any(|p| skills::is_setup(p)) {
                let cwd = sess.cwd.clone();
                if let Err(err) = self.request(id, skills::LIST, "skills/list", skills::list(&cwd))
                {
                    host::log(&err);
                }
            }
            return Vec::new();
        }
        let mut extra = self.terminal_events(id, method, params);
        let Some(sess) = self.sessions.get_mut(id) else { return extra };
        if matches!(method, "item/started" | "item/completed")
            && let Some(item) = params.get("item")
        {
            let events = sess.children.item(item, sess.thread.as_deref());
            if !events.is_empty() {
                return events;
            }
        }
        match method {
            "turn/started" => {
                extra.extend(sess.reset_turn_model());
                sess.turn = params.get("turn").and_then(|t| str_field(t, "id"));
                self.interrupt_if_asked(id);
                self.flush(id);
            }
            "turn/completed" => {
                sess.last_turn = params.get("turn").and_then(|turn| str_field(turn, "id"));
                if let Some(thread) = &sess.thread {
                    self.drawer.finished(thread);
                }
                sess.turn = None;
                sess.interrupt = false;
                sess.tools.clear();
                extra.extend(
                    std::mem::take(&mut sess.questions)
                        .into_keys()
                        .map(|request_id| Event::PermissionWithdrawn { request_id }),
                );
                if sess.terminal_list_unavailable {
                    extra.extend(sess.terminals.after_turn());
                }
                extra.extend(rpc::events(method, params));
                // Messages that waited for the turn to end (a steer too late).
                self.flush(id);
                return extra;
            }
            "item/started" => {
                if let Some(item) = params.get("item")
                    && let (Some(item_id), Some(tool)) = (str_field(item, "id"), rpc::tool(item))
                {
                    sess.last_tool = Some(item_id.clone());
                    sess.tools.insert(item_id, tool);
                }
            }
            "thread/tokenUsage/updated" => extra.extend(sess.record_usage(params)),
            _ => {}
        }
        extra.extend(rpc::events(method, params));
        extra
    }

    // ---- On or off -----------------------------------------------------------------

    /// Tell the host what we offer now, and remember it for Settings.
    fn report(&mut self, status: Status, models: Vec<agent::Model>) {
        let note = match &status {
            Status::Off => format!("Off: {}.", agent::turn_on_hint("Codex", ID)),
            Status::Looking => "Looking for Codex…".to_owned(),
            Status::Ready(_) => String::new(),
            Status::Unavailable(why) => why.clone(),
        };
        if matches!(status, Status::Ready(_)) {
            self.installed = Some(true);
        }
        let ready = matches!(status, Status::Ready(_));
        let looking = matches!(status, Status::Looking);
        provide(ready, &note, models, !self.enabled, self.installed, looking);
        self.status = status;
    }

    /// Turn Codex on or off. Off is refused while no other provider is on.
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
            self.queries.cancel_all();
            self.enabled = false;
            host::kv_set(ENABLED_KEY, None);
            self.stop_probe();
            self.stop_quota();
            self.quota = None;
            self.quota_error = None;
            self.credits_read_at = None;
            self.report(Status::Off, Vec::new());
            self.publish_allowance();
        }
        Ok(())
    }

    /// `provider.detect`: on, look for Codex and its models again; off, run
    /// only `codex --version`, to say whether it's installed.
    fn detect(&mut self) {
        if self.enabled {
            return self.look();
        }
        process::kill(DETECT);
        process::forget(DETECT);
        if let Err(err) = Spawn::new(["codex", "--version"]).start(DETECT) {
            host::log(&format!("[codex] detect: {err}"));
            self.detected(None);
        }
    }

    fn detected(&mut self, code: Option<i32>) {
        process::forget(DETECT);
        self.installed = Some(code == Some(0));
        if std::mem::take(&mut self.enable_after_detect) {
            if code == Some(0) {
                self.enabled = true;
                if let Err(err) = self.queries.start(Query::Account) {
                    host::log(&err);
                }
                host::kv_set(ENABLED_KEY, Some("on"));
                self.publish_allowance();
                return self.look();
            }
            self.refused =
                Some(format!("Install codex from {INSTALL_URL}, then turn the provider on again."));
        }
        if !self.enabled {
            self.report(Status::Off, Vec::new());
        }
    }

    // ---- The model probe ----------------------------------------------------------

    /// Look for Codex and its models (again).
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

    fn probe(&mut self) {
        let start = Spawn::new(["codex", "app-server"]).start(PROBE);
        if let Err(err) = start {
            self.report(Status::Unavailable(format!("Couldn't run Codex: {err}")), Vec::new());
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
                Some(result) => {
                    let models = rpc::models(result);
                    self.report(Status::Ready(models.len()), models);
                    let settings_open = self
                        .settings_view
                        .is_some_and(|id| host::views().iter().any(|v| v.id == id));
                    if settings_open && self.quota_stale() {
                        self.fetch_quota();
                    }
                }
                None => {
                    let error = message
                        .get("error")
                        .and_then(|e| str_field(e, "message"))
                        .unwrap_or_default();
                    let why = format!("Codex couldn't list its models: {error}");
                    self.report(Status::Unavailable(why), Vec::new());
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
            let why = if said.contains("No such file") {
                self.installed = Some(false);
                format!("Codex isn't installed: get it from {INSTALL_URL}")
            } else {
                format!("Codex didn't start: {said}")
            };
            self.report(Status::Unavailable(why), Vec::new());
        }
        process::forget(PROBE);
    }

    // ---- Usage allowance ----------------------------------------------------------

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

    /// Ask a short-lived `codex app-server` for `account/rateLimits/read`.
    fn fetch_quota(&mut self) {
        self.stop_quota();
        self.quota_error = None;
        self.quota_started = host::now();
        let start = Spawn::new(["codex", "app-server"]).start(QUOTA);
        if let Err(err) = start {
            self.quota_error = Some(format!("Couldn't run Codex: {err}"));
            self.publish_allowance();
            return;
        }
        self.quota_proc = Some((Lines::from_offset(QUOTA, 0), Vec::new()));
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
        let limits = rpc::request(2, "account/rateLimits/read", object([]));
        for message in [init, rpc::notification("initialized"), limits] {
            if let Err(err) = Self::write(QUOTA, &message) {
                host::log(&format!("[codex] quota: {err}"));
            }
        }
        self.publish_allowance();
    }

    fn quota_output(&mut self) {
        let Some((lines, said)) = &mut self.quota_proc else {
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
                Some(result) => match quota::parse(result) {
                    Some(report) => {
                        self.quota = Some((report, host::now()));
                        self.credits_read_at = Some(self.quota_started);
                        self.quota_error = None;
                    }
                    None => {
                        self.quota_error =
                            Some("Codex didn't report any usage allowance data.".to_owned());
                    }
                },
                None => {
                    let error = message
                        .get("error")
                        .and_then(|e| str_field(e, "message"))
                        .unwrap_or_default();
                    self.quota_error = Some(if error.is_empty() {
                        "Couldn't read the usage allowance.".to_owned()
                    } else {
                        format!("Couldn't read the usage allowance: {error}")
                    });
                }
            }
            self.quota_proc = None;
            process::kill(QUOTA);
            self.publish_allowance();
            return;
        }
    }

    fn quota_exited(&mut self) {
        if let Some((_, said)) = self.quota_proc.take() {
            let said = said.last().cloned().unwrap_or_default();
            self.quota_error = Some(if said.is_empty() {
                "Couldn't read the usage allowance.".to_owned()
            } else {
                format!("Couldn't read the usage allowance: {said}")
            });
            self.publish_allowance();
        }
        process::forget(QUOTA);
    }

    /// A running session's `account/rateLimits/updated`: merge it into the
    /// last reading, for free.
    fn rate_limits_updated(&mut self, snapshot: &Value) {
        let now = host::now();
        match &mut self.quota {
            Some((quota, at)) => {
                quota.merge(snapshot);
                *at = now;
            }
            None => {
                let mut map = BTreeMap::new();
                map.insert("rateLimits".to_owned(), snapshot.clone());
                match quota::parse(&Value::Object(map)) {
                    Some(quota) => self.quota = Some((quota, now)),
                    None => return,
                }
            }
        }
        self.publish_allowance();
    }

    // ---- The published allowance ----------------------------------------------------

    /// Who the allowance is for, to tell accounts apart: the backend's
    /// account id, else the signed-in email.
    fn allowance_account(&self) -> Option<String> {
        self.quota
            .as_ref()
            .and_then(|(q, _)| q.account_id.clone())
            .or_else(|| self.queries.account.clone())
    }

    /// The allowance as readers should see it now; `None` while Codex is off.
    fn allowance_source(&self) -> Option<Source> {
        if !self.enabled {
            return None;
        }
        let base = self
            .allowance
            .current(SOURCE)
            .cloned()
            .unwrap_or_else(|| Source::new(SOURCE, "codex", "direct"));
        let mut source = match &self.quota {
            Some((quota, at)) => quota.source(base, *at),
            None => base,
        };
        quota::scope(&mut source);
        if let Some(account) = &self.queries.account {
            source.account = Some(account.clone());
        }
        if self.quota_proc.is_some() {
            source.state = allowance::State::Refreshing;
        } else if self.queries.login {
            source.state = allowance::State::NeedsSetup("Log in to Codex".to_owned());
        } else if let Some(err) = &self.quota_error {
            source.state = allowance::State::Error(err.clone());
        }
        Some(source)
    }

    /// Publish the allowance (or withdraw it while Codex is off).
    fn publish_allowance(&mut self) {
        let account = self.allowance_account();
        match self.allowance_source() {
            Some(source) => {
                self.allowance.publish(source, account.as_deref(), self.credits_read_at)
            }
            None => self.allowance.withdraw(SOURCE),
        }
    }

    /// `allowance.refresh` and `allowance.reset` (`hal_sdk::allowance`).
    fn allowance_call(
        &mut self,
        request: allowance::Request,
        caller: &Caller,
    ) -> Result<(), String> {
        match request {
            allowance::Request::Refresh { source } => {
                if source.is_none_or(|s| s == SOURCE) {
                    if self.enabled
                        && let Err(err) = self.queries.start(Query::Account)
                    {
                        host::log(&err);
                    }
                    self.refresh_quota();
                }
                Ok(())
            }
            allowance::Request::Reset { source, offer, attempt, revision } => {
                allowance_emit::authorize_reset(caller)?;
                if source != SOURCE {
                    return Err(format!("There's no allowance {source} here."));
                }
                if !self.enabled {
                    return Err("Codex is off.".to_owned());
                }
                if self.reset.is_some() {
                    return Err("A reset is already under way.".to_owned());
                }
                let account = self.allowance_account();
                self.allowance.begin(
                    &source,
                    &offer,
                    &attempt,
                    revision,
                    account.as_deref(),
                    |o| quota::consume_params(&o.id, &attempt).to_string(),
                )?;
                Ok(())
            }
        }
    }

    /// The attempt is on disk: spend the credit, with a short-lived
    /// app-server, exactly as the saved request says.
    fn send_reset(&mut self, record: Record, begun: Begun) {
        let account = self.allowance_account();
        let not_sent = |this: &mut Self, why: String| {
            this.allowance.settle(
                &record.source,
                &record.id,
                begun.failed(),
                Some(why),
                account.as_deref(),
            );
        };
        if account != record.account {
            return not_sent(self, "This is another account now.".to_owned());
        }
        let Some(params) = Value::parse(&record.request) else {
            return not_sent(self, "The saved request isn't readable.".to_owned());
        };
        let process = format!("{RESET}{}", record.id);
        process::kill(&process);
        process::forget(&process);
        if let Err(err) = Spawn::new(["codex", "app-server"]).start(&process) {
            return not_sent(self, format!("Couldn't run Codex: {err}"));
        }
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
        for message in [init, rpc::notification("initialized")] {
            if let Err(err) = Self::write(&process, &message) {
                process::kill(&process);
                return not_sent(self, format!("Couldn't talk to Codex: {err}"));
            }
        }
        let timeout = reset_timeout(&record.id);
        self.reset = Some(ResetRun {
            record,
            begun,
            lines: Lines::from_offset(&process, 0),
            process: process.clone(),
            said: Vec::new(),
        });
        // From here on it may have been sent: whatever goes wrong is unknown.
        let consume = rpc::request(2, "account/rateLimitResetCredit/consume", params);
        if let Err(err) = Self::write(&process, &consume) {
            return self
                .reset_done(AttemptState::Unknown, Some(format!("Couldn't send it: {err}")));
        }
        host::set_timer(RESET_TIMEOUT_MS, &timeout);
    }

    /// The reset app-server `process` wrote something.
    fn reset_output(&mut self, process: &str) {
        let Some(run) = self.reset.as_mut().filter(|r| r.process == process) else { return };
        for line in run.lines.read() {
            let Some(message) = Value::parse(&line) else {
                run.said.push(line);
                continue;
            };
            if message.get("id").and_then(Value::as_f64) == Some(2.) {
                let (state, why) = quota::outcome(&message);
                return self.reset_done(state, why);
            }
        }
    }

    fn reset_exited(&mut self, process: &str) {
        self.reset_output(process);
        if let Some(run) = self.reset.as_ref().filter(|r| r.process == process) {
            let said = run.said.last().cloned().unwrap_or_default();
            self.reset_done(
                AttemptState::Unknown,
                Some(format!("Codex stopped before answering. {said}").trim_end().to_owned()),
            );
        }
        process::forget(process);
    }

    /// The reset came to `state`: publish it, then read the allowance again.
    /// A resend the provider refused unread stays unknown ([`Begun::outcome`]).
    fn reset_done(&mut self, state: AttemptState, message: Option<String>) {
        let Some(run) = self.reset.take() else { return };
        process::kill(&run.process);
        let account = self.allowance_account();
        self.allowance.settle(
            &run.record.source,
            &run.record.id,
            run.begun.outcome(state),
            message,
            account.as_deref(),
        );
        // A fresh read, even if one is under way: one that started before
        // the attempt can't settle it.
        if self.enabled {
            self.fetch_quota();
        }
    }
}

impl Plugin for Codex {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Codex")
            .description("Runs threads on OpenAI's Codex")
            .capability("agent-provider")
            .capability(hal_sdk::import::CAPABILITY)
            .capability("read-files")
            .capability("process")
            // Its section is a tab in Settings › Providers (see `init`).
            .panel(THREAD_COST, "Codex thread cost")
            // Embedded in the conversation's drawer and Usage, not a pane.
            .not_on_computers(THREAD_COST)
            .embedded(THREAD_COST)
            .settings(SETTINGS, "Codex", ICON)
            .setting(
                "enabled",
                "Use Codex",
                "codex openai gpt provider enable disable turn on off models",
            )
            .setting(
                "usage",
                "Usage allowance",
                "codex openai quota limit allowance remaining weekly 5-hour refill reset",
            )
            .setting("models", "Models in the picker", "codex gpt hide show model list picker")
            .setting(
                "auto-compact",
                "Auto-compact",
                "codex auto compact autocompact context window size limit tokens summarize",
            )
            .setting(
                cli_update::SETTING,
                "CLI updates",
                "codex cli update upgrade version auto-update latest",
            )
            .command(TOGGLE, "Codex: Turn on or off", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        // Nothing of the app's: its settings draw only what it knows, and it
        // hears about its own processes whatever it lists.
        interests::subscribe(&[
            interests::Interest::all(interests::Topic::Views),
            interests::Interest::all(interests::Topic::Plugins),
        ]);
        self.load_sessions();
        host::sliders(&[self.compact.0.slider()]);
        self.compact.0.load();
        self.cli = CliUpdate::new("Codex", "codex", "command -v codex");
        self.cli.init();
        Queries::recover_imports();
        host::extend(&[settings_subsection(SETTINGS_PROVIDERS, SETTINGS, "Codex", ICON, 1)]);
        self.stop_quota();
        self.allowance = Emitter::load();
        self.enabled = host::kv_get(ENABLED_KEY).is_some_and(|v| v == "on");
        if self.enabled {
            self.look();
        } else {
            self.stop_probe();
            self.report(Status::Off, Vec::new());
        }
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
            if drawer::owns(&info.id) || Queries::owns(&info.id) {
                process::kill(&info.id);
                process::forget(&info.id);
                continue;
            }
            // An answer to a reset an earlier instance sent is too late: the
            // attempt is unknown now (`Emitter::load`).
            if info.id.starts_with("allowance-reset") {
                process::kill(&info.id);
                process::forget(&info.id);
                continue;
            }
            if info.id == PROBE || info.id == DETECT || info.id == QUOTA {
                continue;
            }
            if !self.sessions.contains_key(&info.id) {
                if !info.running {
                    process::forget(&info.id);
                }
                continue;
            }
            if info.running
                && let Some(sess) = self.sessions.get_mut(&info.id)
            {
                sess.adopted();
            }
            if info.running
                && self.sessions.get(&info.id).is_some_and(|s| {
                    s.thread.is_some()
                        && s.resolved_model.is_none()
                        && !s.pending.values().any(|p| p == "recover-model")
                })
            {
                let Some(sess) = self.sessions.get_mut(&info.id) else { continue };
                let thread = sess.thread.clone().unwrap_or_default();
                // The roots it had: the app's and the imported skills it
                // took (an older build's session: the app's, kept as its
                // setup so the answers to come are read for its folder).
                if sess.setup.cwd.is_empty() {
                    let dir = format!("{}/agent-skills", host::app_info().data_dir);
                    sess.setup = skills::Setup::new(&sess.cwd, Some(dir), None);
                }
                let restore = sess.setup.restore();
                if let Err(err) = self
                    .request(
                        &info.id,
                        "recover-model",
                        "thread/read",
                        object([("threadId", string(&thread))]),
                    )
                    .and_then(|_| self.setup_step(&info.id, restore))
                {
                    host::log(&err);
                }
            }
            self.read(&info.id);
            if !info.running {
                emit(&info.id, &[Event::Exited { code: info.exit_code }]);
            }
        }
        // The last reading (or a stub), so readers list it before it's read.
        self.publish_allowance();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            THREAD_COST => self.drawer.render(view, self.enabled),
            SETTINGS => {
                self.compact.0.seen(view.id);
                if self.settings_view != Some(view.id) {
                    self.settings_view = Some(view.id);
                    if self.enabled
                        && let Err(err) = self.queries.start(Query::Account)
                    {
                        host::log(&err);
                    }
                    if self.enabled && matches!(self.status, Status::Ready(_)) && self.quota_stale()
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

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some((record, begun)) = self.allowance.saved(&event) {
            return self.send_reset(record, begun);
        }
        if self.compact.0.handle(&event) != Handled::No {
            return;
        }
        match event {
            UiEvent::Timer(token) if self.cli.timer(&token, self.enabled) => {}
            UiEvent::Timer(id) if id == QUOTA_CHECK => {
                if self.quota_stale() {
                    self.refresh_quota();
                }
            }
            UiEvent::Timer(token)
                if times_out(&token, self.reset.as_ref().map(|r| r.record.id.as_str())) =>
            {
                self.reset_done(
                    AttemptState::Unknown,
                    Some("Codex didn't answer in time.".to_owned()),
                );
            }
            UiEvent::Timer(id) if Queries::owns(&id) => {
                self.queries.finish(&id, Err("The Codex query timed out.".into()))
            }
            // A refusal (the last provider on) shows in Settings.
            UiEvent::Command(c) if c == TOGGLE => drop(self.set_enabled(!self.enabled)),
            UiEvent::Action(a) => match a.as_str() {
                "refresh-drawer" => {
                    if let Some(view) = view {
                        self.drawer.refresh(view);
                        host::request_render();
                    }
                }
                "enabled:on" => drop(self.set_enabled(true)),
                "enabled:off" => drop(self.set_enabled(false)),
                cli_update::ACTION if self.enabled => self.cli.run(),
                "login" | "device-login"
                    if self.enabled
                        && self.queries.login
                        && !host::refuse_hal_input("open a Codex login terminal") =>
                {
                    let mut args = vec!["Codex login".to_owned()];
                    args.extend(login_command(a == "device-login"));
                    host::close_modal();
                    host::call_plugin("hal.terminal", "run", &args);
                }
                "look-again" => self.look(),
                _ => {}
            },
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::WorkerMessage((name, msg)) if name == "recorded-usage" => {
                self.drawer.recorded(&msg)
            }
            HostEvent::ProcessOutput((id, _)) if Queries::owns(&id) => {
                let signed_in = (self.queries.account.clone(), self.queries.login);
                self.queries.output(&id);
                // The account it read (or that it needs a login) shows there.
                if signed_in != (self.queries.account.clone(), self.queries.login) {
                    self.publish_allowance();
                }
            }
            HostEvent::ProcessExited((id, _)) if Queries::owns(&id) => {
                self.queries.output(&id);
                self.queries.finish(&id, Err("Codex exited before answering.".into()));
                process::forget(&id);
            }
            HostEvent::ProcessOutput((id, _)) if id.starts_with(RESET) => self.reset_output(&id),
            HostEvent::ProcessExited((id, _)) if id.starts_with(RESET) => self.reset_exited(&id),
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => self.drawer.forget_closed(),
            HostEvent::ProcessOutput((id, _)) if drawer::owns(&id) => self.drawer.output(&id),
            HostEvent::ProcessExited((id, _)) if drawer::owns(&id) => self.drawer.exited(&id),
            HostEvent::ProcessOutput((id, _)) if id == PROBE => self.probe_output(),
            HostEvent::ProcessExited((id, _)) if id == PROBE => self.probe_exited(),
            HostEvent::ProcessOutput((id, _)) if id == QUOTA => self.quota_output(),
            HostEvent::ProcessExited((id, _)) if id == QUOTA => self.quota_exited(),
            HostEvent::ProcessExited((id, code)) if id == DETECT => self.detected(code),
            HostEvent::ProcessExited((id, code)) if id == cli_update::PROCESS => {
                self.cli.exited(code)
            }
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

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        if let Some(request) = allowance::Request::parse(method, &args) {
            self.allowance_call(request?, caller)?;
            return Ok(String::new());
        }
        if let Some(request) = hal_sdk::import::Request::parse(method, &args) {
            match request? {
                hal_sdk::import::Request::List if !self.enabled => {
                    hal_sdk::import::offer(&[], true)?
                }
                hal_sdk::import::Request::List => self.queries.start(Query::List(Vec::new()))?,
                hal_sdk::import::Request::Load { id } if self.enabled => {
                    self.queries.start(Query::Load(id, Default::default()))?
                }
                hal_sdk::import::Request::Load { .. } => return Err("Codex is off.".into()),
            }
            return Ok(String::new());
        }
        if method == "provider.probe-project" {
            if self.enabled
                && let Some(cwd) = args.first()
            {
                let imports = ImportedSkills::from_probe(&args).filter(|i| !i.skills.is_empty());
                self.queries.start(Query::Skills(cwd.clone(), imports))?;
            }
            return Ok(String::new());
        }
        if method == hal_sdk::subagent::CANCEL {
            if let [token] = args.as_slice() {
                self.drawer.cancel(token);
            }
            return Ok(String::new());
        }
        if method == hal_sdk::subagent::DETAILS {
            let request = hal_sdk::subagent::Request::parse(ID, &args)?;
            let can_stop = self.sessions.values().any(|s| s.children.running(&request.task));
            self.drawer.child(request, self.enabled, can_stop);
            return Ok(String::new());
        }
        if method == "agent.utility" {
            let request = hal_sdk::utility::Request::parse(&args)?;
            if !self.enabled {
                return Err("Codex is off.".into());
            }
            let source = request.source.ok_or("Codex needs a completed turn to sample.")?;
            let session =
                self.sessions.get(source).ok_or("The source session is no longer running.")?;
            let thread = session.thread.as_deref().ok_or("The source session has no thread.")?;
            let turn =
                session.last_turn.as_deref().ok_or("The source thread has no completed turn.")?;
            let params = object([
                ("threadId", string(thread)),
                ("expectedTurnId", string(turn)),
                ("model", string(request.model)),
                ("disableMcp", Value::Bool(true)),
                (
                    "prompt",
                    string(&format!(
                        "{}\n\n<message>\n{}\n</message>",
                        request.instructions, request.input
                    )),
                ),
            ]);
            self.request(source, request.session, "thread/sample", params)?;
            self.save();
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            None if method == agent::DETECT => self.detect(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Say `on` or `off`.".into()),
            },
            // `hal call codex refresh`: look for Codex and its models again.
            None if method == "refresh" => {
                if !self.enabled {
                    return Err(format!("Codex is off: {}.", agent::turn_on_hint("Codex", ID)));
                }
                self.look();
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

// ---- Settings › Providers › Codex ---------------------------------------------------

impl Codex {
    fn settings(&self, hl: Option<&str>) -> El {
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use Codex", hl == Some("enabled")))
            .child(note(
                "Run threads on OpenAI's Codex CLI: its models join the model picker, and a new \
                 thread runs on Codex when you pick one. While it's off, the app doesn't run \
                 Codex at all. Threads already on Codex keep working either way.",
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
                d.when_some(self.queries.account.clone(), |d, account| {
                    d.child(note(&format!("Signed in with {account}")))
                })
                .when(self.queries.login, |d| {
                    d.child(
                        div()
                            .flex_row()
                            .gap(6.)
                            .child(button("Log in to Codex").on_click("login"))
                            .child(button("Use a device code").on_click("device-login")),
                    )
                })
                .when(
                    plugin_loaded(USAGE) && matches!(self.status, Status::Ready(_)),
                    |d| {
                        let props = props(&[
                            ("plugin", ID),
                            ("provider", "codex"),
                            ("setting", hl.unwrap_or_default()),
                        ]);
                        let panel = Ref::panel(format!("{USAGE}/card")).as_string();
                        d.child(div().h(6.))
                            .child(mount(panel, "allowance", props).h_auto().flex_none())
                    },
                )
            })
            // Which models the picker lists: the composer's panel, which
            // keeps that choice for every provider.
            .when(matches!(self.status, Status::Ready(n) if n > 0), |d| {
                let props = props(&[("provider", ID), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{COMPOSER}/models")).as_string();
                d.child(div().h(6.)).child(mount(panel, "models", props).h_auto().flex_none())
            })
            .child(div().h(6.))
            .child(settings_heading("Auto-compact", hl == Some("auto-compact")))
            .child(note(
                "Codex summarizes a conversation on its own once its context nears this size, \
                 so long threads don't keep paying for everything said so far. Auto leaves it \
                 to Codex, which compacts near the model's window. Applies to sessions started \
                 after the change.",
            ))
            .child(self.compact.0.row())
            .when(self.enabled, |d| d.child(div().h(6.)).child(self.cli.section(hl)))
    }

    /// What the probe found, with a button to look again.
    fn status_row(&self) -> El {
        let ready = |n: usize| {
            let models = if n == 1 { "1 model".to_owned() } else { format!("{n} models") };
            match self.quota.as_ref().and_then(|(q, _)| q.plan.as_deref()) {
                Some(plan) => format!("Ready: {models} · {plan}"),
                None => format!("Ready: {models}"),
            }
        };
        let (glyph, color, said) = match &self.status {
            Status::Off => return div(),
            Status::Looking => ("refresh", "text-muted", "Looking for Codex…".to_owned()),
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

export_plugin!(Codex, worker: recorded::Recorded);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_instructions_get_a_note_once() {
        let old = instructions_digest("Report to your coordinator.");
        let note = instructions_note(Some(&old), "Moved from /Users/me/old.");
        assert!(note.is_some_and(|n| n.ends_with("\n\nMoved from /Users/me/old.")));
        // Recorded as delivered, the same instructions say nothing again.
        let now = instructions_digest("Moved from /Users/me/old.");
        assert_eq!(instructions_note(Some(&now), "Moved from /Users/me/old."), None);
        // Unknown (a thread from before the record): they're sent.
        assert!(instructions_note(None, "Moved from /Users/me/old.").is_some());
    }

    #[test]
    fn instructions_taken_away_are_withdrawn() {
        let old = instructions_digest("Report to your coordinator.");
        assert!(instructions_note(Some(&old), "").is_some_and(|n| n.contains("no longer apply")));
        assert_eq!(instructions_note(None, ""), None);
        assert_eq!(instructions_note(Some(&instructions_digest("")), ""), None);
    }

    #[test]
    fn every_thread_is_told_how_to_ask_and_gets_the_question_tool() {
        assert_eq!(instructions(None), QUESTION_NOTE);
        assert_eq!(instructions(Some("  ")), QUESTION_NOTE);
        assert_eq!(
            instructions(Some("Report to your coordinator.")),
            format!("Report to your coordinator.\n\n{QUESTION_NOTE}")
        );
        // A thread from before the note is told once, when it's resumed.
        let before = instructions_digest("Report to your coordinator.");
        let now = instructions(Some("Report to your coordinator."));
        assert!(instructions_note(Some(&before), &now).is_some_and(|n| n.contains(QUESTION_NOTE)));
        assert_eq!(instructions_note(Some(&instructions_digest(&now)), &now), None);

        let mut hal = agent::HalTools::default();
        hal.mcp.name = "hal".into();
        let config = thread_config(&hal, "/example/thread");
        assert_eq!(
            config.get("features.default_mode_request_user_input").and_then(Value::as_bool),
            Some(true)
        );
        assert!(config.get("mcp_servers").and_then(|servers| servers.get("hal")).is_some());
    }

    #[test]
    fn instructions_digest_is_stable() {
        // Stored across builds: it must never change for the same text.
        assert_eq!(instructions_digest(""), "cbf29ce484222325");
        assert_eq!(instructions_digest("a"), "af63dc4c8601ec8c");
    }

    #[test]
    fn session_and_mcp_environment_values_stay_out_of_argv() {
        let mut request = StartRequest {
            cwd: "/example/project".into(),
            env: BTreeMap::from([("OPENAI_API_KEY".into(), "dummy-key with spaces=1".into())]),
            ..Default::default()
        };
        request.hal.mcp.name = "hal".into();
        request.hal.mcp.env.insert("HAL_SOCKET".into(), "/example/test socket".into());
        request.hal.mcp.env.insert("HAL_THREAD".into(), "example-thread".into());
        let spawn = session_spawn(&request, Some(100_000));
        let opts = spawn.options();
        assert_eq!(opts.cwd, request.cwd);
        assert_eq!(opts.command[..2], ["codex", "app-server"]);
        assert!(opts.command.contains(&r#"mcp_servers.hal.command="/usr/bin/false""#.into()));
        assert!(opts.command.contains(&"mcp_servers.hal.enabled=false".into()));
        // Codex won't start with a feature it doesn't know in `-c`.
        assert!(opts.command.iter().all(|arg| !arg.contains("features.")));
        for (name, value) in &request.env {
            assert!(opts.env.contains(&(name.clone(), value.clone())));
        }
        for value in request.env.values().chain(request.hal.mcp.env.values()) {
            assert!(opts.command.iter().all(|arg| !arg.contains(value)));
        }
    }

    #[test]
    fn mcp_runs_the_cli_directly_on_windows() {
        let hal = agent::HalTools {
            mcp: agent::McpServer {
                name: "hal".into(),
                command: r"C:\hal\bin\hal.exe".into(),
                args: vec!["mcp".into()],
                env: BTreeMap::new(),
            },
            ..Default::default()
        };
        let config = hal_mcp_config(&hal, "C:/example/thread");
        let server = config.get("mcp_servers").unwrap().get("hal").unwrap();
        assert_eq!(server.get("command").and_then(Value::as_str), Some(r"C:\hal\bin\hal.exe"));
        let args = server.get("args").and_then(Value::as_array).unwrap();
        assert_eq!(args.iter().filter_map(Value::as_str).collect::<Vec<_>>(), ["mcp"]);
    }

    #[cfg(unix)]
    #[test]
    fn mcp_routing_wins_after_merging_config_and_environment() {
        let hal = agent::HalTools {
            mcp: agent::McpServer {
                name: "hal".into(),
                command: "/usr/bin/printenv".into(),
                args: vec![],
                env: BTreeMap::from([
                    ("HAL_SOCKET".into(), "/example/test socket".into()),
                    ("HAL_THREAD".into(), "example-thread".into()),
                ]),
            },
            ..Default::default()
        };
        let request_config = hal_mcp_config(&hal, "/example/thread");
        let server = request_config.get("mcp_servers").unwrap().get("hal").unwrap();
        let mut launch = BTreeMap::from([
            ("environment_id".to_owned(), string("example-remote")),
            ("cwd".to_owned(), string("/example/other-project")),
            ("required".to_owned(), Value::Bool(true)),
            ("startup_readiness".to_owned(), string("catalog")),
            ("startup_timeout_sec".to_owned(), Value::Number(0.)),
        ]);
        launch.extend(server.as_object().unwrap().clone());
        assert_eq!(launch.get("enabled").and_then(Value::as_bool), Some(true));
        assert_eq!(launch.get("environment_id").and_then(Value::as_str), Some("local"));
        assert_eq!(launch.get("cwd").and_then(Value::as_str), Some("/example/thread"));
        assert_eq!(launch.get("required").and_then(Value::as_bool), Some(false));
        assert_eq!(launch.get("startup_readiness").and_then(Value::as_str), Some("connection"));
        assert_eq!(launch.get("startup_timeout_sec").and_then(Value::as_f64), Some(30.));
        // Model Codex's two merges: the thread config overrides individual
        // literal env keys, then that merged table overrides inherited env.
        let mut literals = BTreeMap::from([
            ("HAL_SOCKET", "/example/stale socket"),
            ("HAL_THREAD", "stale-thread"),
            ("HAL_DATA_DIR", "/example/stale data dir"),
            ("HAL_CODEX_MCP_0", "/example/stale alias"),
            ("HAL_CODEX_MCP_1", "stale-alias"),
        ]);
        literals.extend(
            server
                .get("env")
                .unwrap()
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str().unwrap())),
        );
        let mut effective = BTreeMap::from([
            ("HAL_SOCKET", "/example/inherited socket"),
            ("HAL_THREAD", "inherited-thread"),
        ]);
        effective.extend(literals);
        let args = server.get("args").unwrap().as_array().unwrap();
        let child = std::process::Command::new(server.get("command").unwrap().as_str().unwrap())
            .args(args.iter().map(|value| value.as_str().unwrap()))
            .env_clear()
            .envs(effective)
            .output()
            .unwrap();
        assert!(child.status.success());
        let env = std::str::from_utf8(&child.stdout).unwrap();
        assert!(env.lines().any(|line| line == "HAL_SOCKET=/example/test socket"));
        assert!(env.lines().any(|line| line == "HAL_THREAD=example-thread"));
        assert!(!env.lines().any(|line| line.starts_with("HAL_DATA_DIR=")));
    }

    #[test]
    fn a_reset_timeout_gives_up_only_on_its_own_attempt() {
        let token = reset_timeout("a1");
        assert!(times_out(&token, Some("a1")));
        // Attempt a1's timer firing while a2 is being sent.
        assert!(!times_out(&token, Some("a2")));
        assert!(!times_out(&token, None));
        assert!(!times_out("quota-check", Some("a1")));
    }

    #[test]
    fn plan_uses_resolved_model_and_native_mode_instructions() {
        let sess = Sess {
            model: Some("default".into()),
            resolved_model: Some("codex".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        let mode = sess.collaboration_mode(PermissionMode::Plan).unwrap();
        assert_eq!(mode,Value::parse(r#"{"mode":"plan","settings":{"model":"codex","reasoning_effort":"high","developer_instructions":null}}"#).unwrap());
        assert_eq!(
            str_field(&sess.collaboration_mode(PermissionMode::Auto).unwrap(), "mode").as_deref(),
            Some("default")
        );
    }

    #[test]
    fn questions_wait_for_answers_even_with_full_access_and_survive_reload() {
        use hal_sdk::json::Persist;
        let mut plugin = Codex::default();
        plugin.sessions.insert(
            "s".into(),
            Sess { mode: Some(PermissionMode::FullAccess), ..Default::default() },
        );
        let params =
            Value::parse(r#"{"itemId":"item","questions":[{"id":"color","question":"Color?"}]}"#)
                .unwrap();
        let events =
            plugin.server_request("s", Value::Number(3.), "item/tool/requestUserInput", &params);
        assert!(matches!(
            events.as_slice(),
            [Event::Assistant { .. }, Event::PermissionRequest(_)]
        ));
        let saved = plugin.sessions["s"].to_json();
        plugin.sessions.insert("s".into(), Sess::from_json(&saved).unwrap());
        let resolved = plugin.notification(
            "s",
            "serverRequest/resolved",
            &object([("requestId", Value::Number(3.))]),
        );
        assert!(
            matches!(resolved.as_slice(),[Event::PermissionWithdrawn{request_id}] if request_id=="a3")
        );
        assert!(plugin.sessions["s"].questions.is_empty());
    }
    #[test]
    fn rerouting_preserves_the_model_for_the_next_turn() {
        let mut sess = Sess {
            thread: Some("t".into()),
            resolved_model: Some("chosen".into()),
            ..Default::default()
        };
        let event = sess
            .report_settings("model/rerouted", &object([("toModel", string("other"))]))
            .unwrap();
        assert!(matches!(event,Event::SessionInfo{model:Some(m),..} if m=="other"));
        assert_eq!(sess.resolved_model.as_deref(), Some("chosen"));
    }
    #[test]
    fn a_native_sample_returns_text_only() {
        let reply = |text| object([("result", object([("text", text)]))]);
        assert_eq!(sample_text(&reply(string("Sidebar layout"))).unwrap(), "Sidebar layout");
        assert!(sample_text(&reply(Value::Null)).is_err(), "a tool attempt has no text");
        assert_eq!(
            sample_text(&object([("error", object([("message", string("Cancelled"))]))]))
                .unwrap_err(),
            "Cancelled"
        );
    }

    fn sess(thread: Option<&str>, turn: Option<&str>, queued: usize) -> Sess {
        Sess {
            thread: thread.map(str::to_owned),
            turn: turn.map(str::to_owned),
            queued: vec![Value::Array(Vec::new()); queued],
            ..Sess::default()
        }
    }

    #[test]
    fn drawer_tracks_the_child_across_spawn_parent_completion_and_reload() {
        use agent::TaskEvent;
        use json::Persist;
        let mut codex = Codex::default();
        codex.sessions.insert("session".into(), sess(Some("root"), Some("turn"), 0));
        let spawn = Value::parse(r#"{"threadId":"root","item":{"type":"collabAgentToolCall","tool":"spawnAgent","prompt":"Review code","status":"completed","receiverThreadIds":["child"],"agentsStates":{}}}"#).unwrap();
        let events = codex.notification("session", "item/completed", &spawn);
        let [
            Event::Assistant { blocks, .. },
            Event::Task(TaskEvent::Started {
                id,
                tool_use_id: Some(call),
                kind,
                background: true,
                ..
            }),
            Event::ToolResults { results, .. },
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert!(
            matches!(&blocks[..], [agent::ContentBlock::ToolUse { id, name, .. }] if id == call && name == "Agent")
        );
        assert_eq!(id, "child");
        assert_eq!(kind, "local_agent");
        assert_eq!(results[0].tool_use_id, *call);
        let parent_done =
            Value::parse(r#"{"threadId":"root","turn":{"id":"turn","status":"completed"}}"#)
                .unwrap();
        codex.notification("session", "turn/completed", &parent_done);
        let restored = Sess::from_json(&codex.sessions["session"].to_json()).unwrap();
        assert!(restored.children.running("child"));
        codex.sessions.insert("session".into(), restored);
        let wait = Value::parse(r#"{"threadId":"root","item":{"type":"collabAgentToolCall","tool":"wait","agentsStates":{"child":{"status":"completed","message":"Review finished"}}}}"#).unwrap();
        let events = codex.notification("session", "item/completed", &wait);
        assert!(
            matches!(&events[..], [Event::Task(TaskEvent::Ended {id, status, summary: Some(report), ..})] if id == "child" && status == "completed" && report == "Review finished")
        );
        assert!(!codex.sessions["session"].children.running("child"));
    }

    #[test]
    fn child_activity_and_turns_leave_the_parent_turn_running() {
        use agent::TaskEvent;
        let mut codex = Codex::default();
        codex.sessions.insert("s".into(), sess(Some("root"), Some("parent-turn"), 0));
        let activity = Value::parse(r#"{"threadId":"root","item":{"type":"subAgentActivity","agentThreadId":"child","agentPath":"/root/reviewer","kind":"started"}}"#).unwrap();
        codex.notification("s", "item/started", &activity);
        assert!(codex.notification("s", "item/completed", &activity).is_empty());
        let done = Value::parse(r#"{"threadId":"child","turn":{"status":"interrupted"}}"#).unwrap();
        let events = codex.notification("s", "turn/completed", &done);
        assert!(
            matches!(&events[..], [Event::Task(TaskEvent::Ended { status, .. })] if status == "stopped")
        );
        assert_eq!(codex.sessions["s"].turn.as_deref(), Some("parent-turn"));
    }

    #[test]
    fn stop_interrupts_a_running_turn() {
        assert_eq!(sess(Some("t"), Some("u"), 0).stop_plan(), StopPlan::Interrupt);
    }

    #[test]
    fn stop_waits_for_a_starting_turn() {
        assert_eq!(sess(Some("t"), Some(""), 0).stop_plan(), StopPlan::WhenStarted);
        assert_eq!(sess(Some("t"), Some(""), 2).stop_plan(), StopPlan::WhenStarted);
    }

    #[test]
    fn stop_drops_input_waiting_for_the_thread() {
        assert_eq!(sess(None, None, 1).stop_plan(), StopPlan::DropQueued);
        assert_eq!(sess(Some("t"), None, 0).stop_plan(), StopPlan::Nothing);
    }

    #[test]
    fn stop_without_a_thread_ends_the_turn() {
        // The thread failed to start: Stop still ends what the host runs.
        assert_eq!(sess(None, None, 0).stop_plan(), StopPlan::DropQueued);
    }

    #[test]
    fn a_turn_that_cant_run_ends_saying_why_once() {
        let events = failed_turn("no thread".into());
        assert!(
            matches!(&events[..], [Event::Result(r)] if r.is_error && r.result.as_deref() == Some("no thread"))
        );
    }

    #[test]
    fn a_thread_request_in_flight_counts_as_starting() {
        let mut s = sess(None, None, 0);
        assert!(!s.starting_thread());
        s.pending.insert("2".into(), "thread".into());
        assert!(s.starting_thread());
    }

    #[test]
    fn a_thread_waiting_for_its_skills_counts_as_starting_and_its_roots_survive_reload() {
        use hal_sdk::json::Persist;
        let mut s = sess(None, None, 0);
        s.deferred_thread = Some("thread/start".into());
        s.deferred_params = Some(object([("cwd", string("/tmp/example-app"))]));
        s.setup =
            skills::Setup::new("/tmp/example-app", Some("/tmp/data/agent-skills".into()), None);
        s.setup.chosen = vec![agent::ImportedSkill {
            name: "release".into(),
            path: "/tmp/example-app/.claude/skills/release".into(),
            ..Default::default()
        }];
        assert!(s.starting_thread());
        assert!(skills::is_setup(skills::LIST_BASE) && skills::is_setup(skills::TRUST));
        let back = Sess::from_json(&s.to_json()).unwrap();
        assert_eq!(back.setup, s.setup);
        assert_eq!(back.deferred_thread.as_deref(), Some("thread/start"));
        // Restoring after a reload sets the same roots again.
        assert!(matches!(back.setup.restore(), skills::Next::Request(skills::ROOTS, _, _)));
        // Saved by an older build: nothing imported, nothing waiting.
        let old = Sess::from_json(&Value::parse(r#"{"thread":"t"}"#).unwrap()).unwrap();
        assert!(old.setup.chosen.is_empty() && old.setup.cwd.is_empty() && !old.own_catalog);
        assert!(!old.starting_thread());
    }

    #[test]
    fn a_failed_correction_after_settling_keeps_the_session_and_offers_only_verified_skills() {
        let mut s = settled_with(&["release", "notes"]);
        let mentions = |s: &Sess, text: &str| {
            let input =
                Value::Array(vec![object([("type", string("text")), ("text", string(text))])]);
            skills::with_mentions(input, &s.skill_paths).as_array().unwrap().len() - 1
        };
        assert_eq!(mentions(&s, "/release /notes"), 2);
        // `release` is listed renamed: its route goes at once, before the
        // corrective set is even sent (so a write failure leaves none).
        let (next, events) =
            s.setup_answer(skills::LIST, &listed(&[("shipit", "release"), ("notes", "notes")]));
        assert!(matches!(next, skills::Next::Request(skills::ROOTS, ..)));
        assert!(matches!(&events[..], [Event::Skills { names }] if names == &["notes"]));
        assert_eq!(mentions(&s, "/release $release /shipit"), 0);
        // Then `notes` is listed renamed to `deploy` (a disabled name of
        // Codex's own): already corrected once, so kept, and its route goes
        // too, though the session goes on.
        let ok = object([("result", object([]))]);
        assert!(matches!(s.setup_answer(skills::ROOTS, &ok).0, skills::Next::Request(..)));
        let (next, _) = s.setup_answer(skills::LIST, &listed(&[("deploy", "notes")]));
        assert_eq!(next, skills::Next::Kept);
        assert_eq!(mentions(&s, "/notes $notes /deploy"), 0);
        // A refused set later: still running, nothing offered comes back.
        let refused = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        assert_eq!(s.setup_answer(skills::ROOTS, &refused).0, skills::Next::Kept);
        assert!(s.skill_paths.is_empty());
    }

    #[test]
    fn a_rename_next_to_an_error_drops_its_route_and_the_others_wait_for_a_readable_list() {
        let mut s = settled_with(&["notes", "plan"]);
        let mentions = |s: &Sess, text: &str| {
            let input =
                Value::Array(vec![object([("type", string("text")), ("text", string(text))])]);
            skills::with_mentions(input, &s.skill_paths).as_array().unwrap().len() - 1
        };
        assert_eq!(mentions(&s, "/notes /plan"), 2);
        // One list: `notes` shown as `deploy`, and an error on `plan`.
        let list = Value::parse(
            r#"{"result":{"data":[{"cwd":"/tmp/example-app",
            "errors":[{"path":"/tmp/home/.claude/skills/plan/SKILL.md","message":"bad"}],
            "skills":[{"name":"deploy","path":"/tmp/home/.claude/skills/notes/SKILL.md","enabled":true}]}]}}"#,
        )
        .unwrap();
        let (next, events) = s.setup_answer(skills::LIST, &list);
        assert_eq!(next, skills::Next::Kept);
        assert!(matches!(&events[..], [Event::Skills { names }] if names.is_empty()));
        // No route to either; the process keeps running.
        assert_eq!(mentions(&s, "/notes $notes /deploy /plan"), 0);
        assert!(s.setup.removed.contains(&"/tmp/home/.claude/skills/notes".to_owned()));
        // A readable list confirms `plan` again: its route is back, `notes`
        // stays off.
        let (_, events) = s.setup_answer(skills::LIST, &listed(&[("plan", "plan")]));
        assert!(matches!(&events[..], [Event::Skills { names }] if names == &["plan"]));
        assert_eq!(mentions(&s, "/plan /notes"), 1);
    }

    #[test]
    fn kept_on_a_readable_list_offers_a_skill_codex_just_added() {
        let mut s = settled_with(&["release"]);
        // Renamed, and corrected once already: kept; the same list brings
        // a new skill of Codex's own, offered at once.
        s.setup.corrected = true;
        let list = Value::parse(
            r#"{"result":{"data":[{"cwd":"/tmp/example-app","skills":[
            {"name":"shipit","path":"/tmp/home/.claude/skills/release/SKILL.md","enabled":true},
            {"name":"fresh","path":"/tmp/example-app/.agents/skills/fresh/SKILL.md","enabled":true}]}]}}"#,
        )
        .unwrap();
        let (next, events) = s.setup_answer(skills::LIST, &list);
        assert_eq!(next, skills::Next::Kept);
        assert!(matches!(&events[..], [Event::Skills { names }] if names == &["fresh"]));
    }

    /// A settled session with imports `names` (each at
    /// `/tmp/home/.claude/skills/<name>`), verified and offered.
    fn settled_with(names: &[&str]) -> Sess {
        let mut s = sess(Some("t"), Some("turn-1"), 0);
        s.cwd = "/tmp/example-app".into();
        s.own_catalog = true;
        s.setup = skills::Setup::new("/tmp/example-app", Some("/tmp/d".into()), None);
        s.setup.chosen = names
            .iter()
            .map(|n| agent::ImportedSkill {
                name: (*n).into(),
                path: format!("/tmp/home/.claude/skills/{n}"),
                ..Default::default()
            })
            .collect();
        let all: Vec<(&str, &str)> = names.iter().map(|n| (*n, *n)).collect();
        let (next, _) = s.setup_answer(skills::LIST, &listed(&all));
        assert_eq!(next, skills::Next::Done);
        assert!(s.setup.settled);
        s
    }

    /// A `skills/list` answer for `/tmp/example-app` with (name, folder
    /// under `/tmp/home/.claude/skills`) pairs, enabled.
    fn listed(skills: &[(&str, &str)]) -> Value {
        let skills = skills
            .iter()
            .map(|(name, folder)| {
                object([
                    ("name", string(name)),
                    ("path", string(&format!("/tmp/home/.claude/skills/{folder}/SKILL.md"))),
                    ("enabled", Value::Bool(true)),
                ])
            })
            .collect();
        object([(
            "result",
            object([(
                "data",
                Value::Array(vec![object([
                    ("cwd", string("/tmp/example-app")),
                    ("skills", Value::Array(skills)),
                ])]),
            )]),
        )])
    }

    #[test]
    fn a_live_session_from_an_older_build_counts_as_settled_when_adopted() {
        use hal_sdk::json::Persist;
        // Saved before `settled` was kept: an import, a running thread whose
        // model is known (no model to recover).
        let saved = Value::parse(
            r#"{"thread":"t","resolved_model":"m","setup":{"cwd":"/tmp/example-app","builtin":"/tmp/d",
            "chosen":[{"name":"notes","path":"/tmp/home/.claude/skills/notes"}]}}"#,
        )
        .unwrap();
        let mut s = Sess::from_json(&saved).unwrap();
        assert!(!s.setup.settled && !s.setup.chosen.is_empty());
        s.adopted();
        assert!(s.setup.settled);
        // So a failed correction leaves it running.
        let failed = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        assert_eq!(s.setup.answer(skills::ROOTS, &failed), skills::Next::Kept);
        // One still starting stays strict.
        let mut starting =
            Sess::from_json(&Value::parse(r#"{"setup":{"cwd":"/tmp/example-app"}}"#).unwrap())
                .unwrap();
        starting.adopted();
        assert!(!starting.setup.settled);
    }

    #[test]
    fn a_session_with_its_own_catalog_tells_its_thread_not_the_folder() {
        let mut s = sess(Some("t"), None, 0);
        s.cwd = "/tmp/example-app".into();
        s.own_catalog = true;
        let listed = Value::parse(
            r#"{"data":[{"cwd":"/tmp/example-app","skills":[
            {"name":"notes","path":"/tmp/home/.claude/skills/notes/SKILL.md","enabled":true}]}]}"#,
        )
        .unwrap();
        let events = s.listed(&listed);
        assert!(matches!(&events[..], [Event::Skills { names }] if names == &["notes"]));
        assert!(s.skill_paths.contains_key("notes"));
        // Every skill gone: the thread hears the empty list.
        let empty = Value::parse(r#"{"data":[{"cwd":"/tmp/example-app","skills":[]}]}"#).unwrap();
        assert!(matches!(&s.listed(&empty)[..], [Event::Skills { names }] if names.is_empty()));
    }

    #[test]
    fn hal_ask_rules_make_codex_ask_before_hal_calls() {
        let ask = |rules: &[&str]| {
            hal_approval(&agent::Rules {
                ask: rules.iter().map(|r| (*r).to_owned()).collect(),
                ..agent::Rules::default()
            })
        };
        // Which rules count is `Rules::asks_before_hal`'s, tested in the SDK.
        assert_eq!(ask(&[]), "approve");
        assert_eq!(ask(&["Bash(hal thread send:*)"]), "prompt");
    }

    #[test]
    fn sessions_saved_before_the_interrupt_flag_load() {
        let old = Value::parse(r#"{"offset":3,"thread":"t","queued":[]}"#).unwrap();
        let sess = <Sess as json::Persist>::from_json(&old).unwrap();
        assert!(!sess.interrupt);
        assert_eq!(sess.thread.as_deref(), Some("t"));
    }

    #[test]
    fn full_access_allows_non_elicitation_approvals_mid_turn() {
        let mut s = sess(Some("t"), Some("u"), 0);
        s.mode = Some(PermissionMode::Auto);
        assert!(!s.allows_by_itself(false));
        assert!(!s.allows_by_itself(true));
        s.mode = Some(PermissionMode::FullAccess);
        assert!(s.allows_by_itself(false));
        assert!(!s.allows_by_itself(true));
    }

    #[test]
    fn streaming_avoids_full_session_saves_and_persists_offset() {
        state::reset();
        let mut plugin = Codex::default();
        for i in 0..5 {
            let mut s = sess(Some(&format!("thread-{i}")), Some(&format!("turn-{i}")), 0);
            s.cwd = format!("/Users/me/example-app-{i}");
            s.mode = Some(PermissionMode::Auto);
            s.resolved_model = Some("gpt-6-astra".into());
            s.skill_paths.insert("plan".into(), "/Users/me/.codex/skills/plan/SKILL.md".into());
            plugin.sessions.insert(format!("s{i}"), s);
        }
        plugin.save();

        // Empty read does zero session writes.
        let stats_before_empty = state::stats();
        assert!(plugin.process_lines("s0", &[], 0).is_empty());
        assert_eq!(state::stats(), stats_before_empty);

        let chunk_text = "x".repeat(80);
        let lines: Vec<String> = (0..500)
            .map(|i| {
                let method = if i < 250 {
                    "item/reasoning/textDelta"
                } else {
                    "item/agentMessage/delta"
                };
                format!(
                    r#"{{"method":"{method}","params":{{"threadId":"thread-0","turnId":"turn-0","itemId":"item-1","delta":"{chunk_text}"}}}}"#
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
        assert_eq!(full_saves, 0);
        assert_eq!(offset_writes, 500);
        assert!(total_bytes < 5_000, "unexpected bytes written: {total_bytes}");
        assert_eq!(state::load_offset("s0"), Some(offset));

        // Hot reload restores offset from `offset:<id>`.
        let mut reloaded = Codex::default();
        reloaded.load_sessions();
        assert_eq!(reloaded.sessions["s0"].offset, offset);

        // Structural change (`turn/completed`) persists to `sessions`.
        let saves_before_turn = state::stats().0;
        let done_line =
            r#"{"method":"turn/completed","params":{"threadId":"thread-0","turn":{"id":"turn-0","status":"completed"}}}"#
                .to_owned();
        reloaded.process_lines("s0", &[done_line], offset + 100);
        assert_eq!(state::stats().0, saves_before_turn + 1);
        let mut reloaded2 = Codex::default();
        reloaded2.load_sessions();
        assert_eq!(reloaded2.sessions["s0"].turn, None);
        assert_eq!(reloaded2.sessions["s0"].last_turn.as_deref(), Some("turn-0"));

        // Clearing offset removes `offset:<id>`.
        state::clear_offset("s0");
        assert_eq!(state::load_offset("s0"), None);
    }

    #[test]
    fn load_sessions_falls_back_to_legacy_offset() {
        state::reset();
        state::set_raw(SESSIONS, r#"{"legacy":{"offset":9001,"thread":"t1","cwd":"/repo"}}"#);
        let mut plugin = Codex::default();
        plugin.load_sessions();
        assert_eq!(plugin.sessions["legacy"].offset, 9001);
        assert_eq!(plugin.sessions["legacy"].thread.as_deref(), Some("t1"));
    }

    #[test]
    fn command_send_persists_session_state() {
        state::reset();
        let mut plugin = Codex::default();
        let mut s = sess(None, None, 0);
        s.pending.insert("1".into(), "thread".into());
        plugin.sessions.insert("s0".into(), s);

        plugin
            .command(
                "s0",
                Command::Send {
                    content: vec![Value::parse(r#"{"type":"text","text":"hi"}"#).unwrap()],
                },
            )
            .unwrap();
        assert_eq!(state::stats().0, 1);

        let mut reloaded = Codex::default();
        reloaded.load_sessions();
        assert_eq!(reloaded.sessions["s0"].queued.len(), 1);
    }
}
