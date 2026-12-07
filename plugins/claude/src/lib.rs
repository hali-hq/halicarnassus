//! Claude Code as an agent provider (`hal.claude`): each thread's agent is a
//! long-lived `claude -p` process speaking stream-json, which this plugin
//! starts, writes to and reads (see `sdk::agent`).
//!
//! This plugin discovers the CLI, publishes its models and runs project probes.
//!
//! Each session's process is ours (the host keeps it through crashes, hot
//! reloads and restarts in place), and what we know about it is in session
//! storage: where in its output the next unread line starts, and the next
//! control request's number. A fresh instance carries on from there.

mod accounts;
mod accounts_ui;
mod imports;
mod protocol;
mod provider;
mod settings;
mod setup;
mod usage;

use std::collections::BTreeMap;

use hal_sdk::{
    agent::{self, Command, Event, ProviderInfo, Request, StartRequest},
    allowance::{
        self, OfferKind, Source,
        emit::{self as allowance_emit, Emitter},
    },
    json::{Persist, Value},
    process::{self, Output, Spawn},
    *,
};
use protocol::{CONTEXT_USAGE_REQUEST, object};
use setup::{Op, Owner, SKILLS_DIR};

const ID: &str = "hal.claude";

/// Session storage key for [`Claude::sessions`].
const SESSIONS: &str = "sessions";
/// Short-lived usage checks: `usage-<n>`, a new number each, so output from
/// one that was stopped can't pass for a later one's.
const USAGE_PROC: &str = "usage-";
/// Timer: `get_usage` took too long; ask `/usage` instead. Followed by the
/// check's process id.
const USAGE_TIMEOUT: &str = "usage-timeout:";
/// How long `get_usage` may take, in milliseconds.
const USAGE_TIMEOUT_MS: u32 = 30_000;
/// `get_usage`'s control request id.
const GET_USAGE_REQUEST: &str = "get_usage_1";
/// The allowance source this plugin publishes (`hal_sdk::allowance`).
const SOURCE: &str = "claude";
/// The CLI's auto-compact window, in tokens (`settings::AUTO_COMPACT`).
const AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The terminal tab `/limit-reset` opens in (`hal.terminal` allows only it).
const LIMIT_RESET_TITLE: &str = "Claude limit reset";

/// A usage check under way.
enum UsageRun {
    /// The SDK's `get_usage` control request, over stream-json.
    Structured { id: String, lines: process::Lines },
    /// `claude -p /usage`, as text: its output so far.
    Text { id: String, out: Output, buf: String },
}

impl UsageRun {
    fn id(&self) -> &str {
        match self {
            UsageRun::Structured { id, .. } | UsageRun::Text { id, .. } => id,
        }
    }
}

/// Whether a session with record `sess` (none, or one from before sessions
/// kept their account, names none) may take a turn on `accounts` as they
/// are now: fail closed once accounts were used.
fn session_may_run(sess: Option<&Sess>, accounts: &accounts::Registry) -> bool {
    match sess.and_then(|s| s.account.as_deref()) {
        Some(account) => accounts.is_live(account),
        None => !accounts.used() && accounts.is_live(accounts::MAIN),
    }
}

/// One agent: the `claude` process whose id is the session id.
#[derive(Clone, Debug, Default)]
struct Sess {
    /// Where the line we haven't finished reading starts.
    offset: u64,
    /// The next control request's number (request ids are `<label>_<n>`).
    next_request: u64,
    /// Setting up its imported skills, if it was given any.
    prep: Option<imports::Prep>,
    /// Messages sent before the prep was done, to write once it is.
    held: Vec<Value>,
    /// Its `initialize` answer, while the prep isn't done (raw lines).
    deferred: Vec<String>,
    /// How to start it again without imports, with its settings as they
    /// are now (with a prep, until it's released).
    relaunch: Option<setup::Relaunch>,
    /// Its process is being replaced by one without imports.
    restarting: bool,
    /// The account it was started on (`None`: before accounts).
    account: Option<String>,
}
persist!(Sess { offset, next_request, prep, held, deferred, relaunch, restarting, account });

#[derive(Default)]
struct Claude {
    enabled: bool,
    /// The accounts, and what the host has acked of them.
    accounts: accounts::Registry,
    discovery: provider::Discovery,
    settings: settings::Settings,
    sessions: BTreeMap<String, Sess>,
    /// Readers of each session's output (a fresh instance starts them at
    /// [`Sess::offset`]).
    lines: BTreeMap<String, process::Lines>,
    /// The usage check running now.
    usage_proc: Option<UsageRun>,
    /// The number of the last usage check's process.
    usage_seq: u64,
    /// The config folder the usage was read from, as the app writes it.
    usage_account: Option<String>,
    /// The allowance published from `usage`, and the reset attempts.
    allowance: Emitter,
    /// The last usage report read, and when (Unix seconds).
    usage: Option<(usage::Report, u64)>,
    /// Why the last usage check failed.
    usage_error: Option<String>,
    /// The `CLAUDE_CONFIG_DIR` the cached usage belongs to.
    usage_dir: String,
    /// Where generated plugins for imported skills go
    /// (`<data>/claude-imports`).
    imports_base: Option<String>,

    /// Helper processes for imported skills, and whose they are.
    helpers: BTreeMap<String, (Option<Owner>, Op)>,
    /// The last helper's number.
    helper_seq: u64,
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

/// Flags for a Claude stream-json session.
fn command(config: &StartRequest) -> Vec<String> {
    live(config).args(rest(config))
}

/// The settings a session changes as it runs, as it starts.
fn live(config: &StartRequest) -> setup::Live {
    setup::Live {
        mode: protocol::mode_value(config.permission_mode).to_owned(),
        model: config.model.clone(),
        effort: config.effort.clone(),
    }
}

/// The flags before [`rest`]: the fixed ones, then [`setup::Live`]'s.
fn head(live: &setup::Live) -> Vec<String> {
    let mut cmd = Vec::new();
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
    cmd.push(live.mode.clone());
    for (name, value) in [("--model", &live.model), ("--effort", &live.effort)] {
        if let Some(value) = value {
            cmd.extend([name.to_owned(), value.clone()]);
        }
    }
    cmd
}

/// The flags after [`head`]: what a session keeps from its start.
fn rest(config: &StartRequest) -> Vec<String> {
    let mut cmd = Vec::new();
    let mut flag = |name: &str, value: &Option<String>| {
        if let Some(value) = value {
            cmd.extend([name.to_owned(), value.clone()]);
        }
    };
    flag("--resume", &config.resume);
    // Cut there: what came after it stays in the original only.
    if config.resume.is_some() {
        flag("--resume-session-at", &config.resume_at);
    }
    flag("--append-system-prompt", &config.append_system_prompt);
    // The app's skills, as a session-only Claude Code plugin.
    flag("--plugin-dir", &config.hal.skills_dir);
    // The app's own `hal` commands that are safe to run unasked, and hooks.
    flag("--settings", &config.hal.claude_settings);
    if config.resume.is_some() && config.fork_session {
        cmd.push("--fork-session".into());
    }
    if config.resume.is_none()
        && let Some(name) = &config.worktree
    {
        cmd.extend(["--worktree".to_owned(), name.clone()]);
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
    cmd.push(format!("--mcp-config={}", object([("mcpServers", servers)])));
    cmd
}

fn utility_text(output: &str) -> Option<String> {
    output.lines().rev().filter_map(Value::parse).find(|v| v.get("result").is_some()).and_then(
        |v| {
            if v.get("is_error").and_then(Value::as_bool) != Some(true) {
                v.get("result")?.as_str().map(str::to_owned)
            } else {
                None
            }
        },
    )
}

impl Claude {
    fn save(&self) {
        session::save(SESSIONS, &self.sessions);
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        if !self.enabled {
            return Err("Claude Code is disabled.".into());
        }
        if let Some(dir) = &config.hal.skills_dir
            && host::kv_get(SKILLS_DIR).as_ref() != Some(dir)
        {
            host::kv_set(SKILLS_DIR, Some(dir));
        }
        // Another account doesn't get main's home skills (`~/.claude`'s).
        let other_account = config.account.as_deref().is_some_and(|a| a != accounts::MAIN);
        let imported = config
            .hal
            .imported_skills
            .clone()
            .map(|i| if other_account { i.for_other_account() } else { i });
        let prep = imported.filter(|i| !i.skills.is_empty()).and_then(|imports| {
            let (dir, token) = self.imports_dir('s')?;
            let (mut prep, ask) = imports::Prep::new(dir, imports);
            prep.token = token;
            Some((prep, ask))
        });
        // The thread's account, from this plugin's own list: never a folder
        // from the request, and never another account in its place.
        let launch = self.accounts.session(config.account.as_deref(), config.revision)?;
        let args = command(config);
        // Kept for a replacement: a setting changed meanwhile applies to new sessions.
        let prefs = provider::Prefs::of(&launch);
        // The account decides the folder: the thread's environment doesn't.
        let mut env: Vec<(String, String)> =
            config.env.clone().into_iter().filter(|(k, _)| k != "CLAUDE_CONFIG_DIR").collect();
        // A size in the thread's own environment wins over the setting.
        if let Some(window) = self.settings.compact.value()
            && !config.env.iter().any(|(k, _)| k == AUTO_COMPACT_WINDOW_ENV)
        {
            env.push((AUTO_COMPACT_WINDOW_ENV.to_owned(), window.to_string()));
        }
        // The generated plugin's folder goes to the launch script as an
        // argument: it makes the folder, and passes it on only if it did.
        let mut spawn = Spawn::new(provider::claude_command_with(
            &prefs,
            args,
            prep.as_ref().map(|(prep, _)| prep),
        ))
        .cwd(&config.cwd);
        for (k, v) in &env {
            spawn = spawn.env(k, v);
        }
        spawn.start(id)?;
        let ask = prep.as_ref().is_some_and(|(_, ask)| *ask);
        let preparing = prep.is_some();
        let relaunch = preparing.then(|| setup::Relaunch {
            live: live(config),
            prefs: prefs.clone(),
            rest: rest(config),
            cwd: config.cwd.clone(),
            env: env.clone(),
        });
        let sess = Sess {
            prep: prep.map(|(prep, _)| prep),
            relaunch,
            account: config.account.clone(),
            ..Sess::default()
        };
        let old = self.sessions.insert(id.to_owned(), sess);
        if old.is_some_and(|s| s.prep.is_some()) {
            self.sweep_imports();
        }
        self.lines.remove(id);
        // Armed first: whatever fails next, held messages don't wait forever.
        if preparing {
            host::set_timer(setup::PREP_TIMEOUT_MS, &format!("{}{id}", setup::PREP_TIMEOUT));
        }
        self.control(id, "initialize", object([("subtype", Value::String("initialize".into()))]))?;
        if preparing {
            self.start_prep(id, &prefs, &env, ask);
        }
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.save();
        Ok(())
    }

    fn control(&mut self, id: &str, label: &str, request: Value) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let n = sess.next_request;
        sess.next_request += 1;
        self.save();
        write(id, &protocol::control_request(&format!("{label}_{n}"), request))
    }

    /// Whether session `id` may take a turn: its account is in the list
    /// now. One that says none (an older build's, or none known) only while
    /// there's never been a second account, when it can only be main's.
    fn session_on_live_account(&self, id: &str) -> bool {
        session_may_run(self.sessions.get(id), &self.accounts)
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let s = |text: &str| Value::String(text.to_owned());
        match command {
            Command::Send { content } => {
                // A process on an account removed since takes no more turns,
                // nor one whose account isn't known (started by an older
                // build) once there's been more than one: the host holds
                // the thread's messages, or starts it again on its account.
                // While the list is being saved nothing runs: the host puts
                // the message back in its queue, quietly, and sends it again
                // once the list is settled. Nothing is kept here.
                if self.accounts.staging() {
                    return Err(agent::ACCOUNTS_SAVING.into());
                }
                let message = protocol::user_message(content);
                if !self.session_on_live_account(id) {
                    return Err(accounts::NOT_LIVE.into());
                }
                // The first messages wait for the imported skills.
                let Some(sess) = self.sessions.get_mut(id) else { return write(id, &message) };
                match sess.hold(message) {
                    Ok(()) => {
                        self.save();
                        Ok(())
                    }
                    Err(message) => write(id, &message),
                }
            }
            Command::Interrupt => {
                // Messages still waiting for the imported skills never
                // start their turn.
                if self.sessions.get_mut(id).is_some_and(Sess::drop_held) {
                    self.save();
                    emit(id, &[setup::interrupted()]);
                    return Ok(());
                }
                self.control(id, "interrupt", object([("subtype", s("interrupt"))]))
            }
            // The CLI's own `stop_task`, as its task list does.
            Command::StopTask { task_id } => self.control(
                id,
                "stop_task",
                object([("subtype", s("stop_task")), ("task_id", s(&task_id))]),
            ),
            // A process about to be replaced gets these at its start.
            Command::SetModel { model } => {
                if self.change(id, |l| l.model = Some(model.clone())) {
                    return Ok(());
                }
                self.control(
                    id,
                    "set_model",
                    object([("subtype", s("set_model")), ("model", s(&model))]),
                )
            }
            Command::SetEffort { effort } => {
                if self.change(id, |l| l.effort.clone_from(&effort)) {
                    return Ok(());
                }
                self.control(
                    id,
                    "apply_flag_settings",
                    object([
                        ("subtype", s("apply_flag_settings")),
                        ("settings", object([("effortLevel", effort.to_json())])),
                    ]),
                )
            }
            Command::SetMode { mode } => {
                let mode = protocol::mode_value(mode);
                if self.change(id, |l| mode.clone_into(&mut l.mode)) {
                    return Ok(());
                }
                self.control(
                    id,
                    "set_permission_mode",
                    object([("subtype", s("set_permission_mode")), ("mode", s(mode))]),
                )
            }
            // Local only: no API request.
            Command::ContextUsage => self.control(
                id,
                CONTEXT_USAGE_REQUEST,
                object([("subtype", s("get_context_usage")), ("detail", s("summary"))]),
            ),
            Command::Allow { request, input, remember } => {
                let perms = remember.then_some(request.suggestions.as_slice());
                let input = input.unwrap_or_else(|| request.input.clone());
                write(id, &protocol::permission_allow(&request.request_id, input, perms))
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
        let prep = self.sessions.remove(id).and_then(|s| s.prep);
        self.lines.remove(id);
        self.save();
        if prep.is_some() {
            self.sweep_imports();
        }
    }

    /// Read what the session's process wrote since last time, and report it.
    fn read(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else {
            return;
        };
        let lines = self
            .lines
            .entry(id.to_owned())
            .or_insert_with(|| process::Lines::from_offset(id, sess.offset));
        let read = lines.read();
        sess.offset = lines.start();
        if read.is_empty() {
            return;
        }
        let preparing = sess.prep.as_ref().is_some_and(|p| !p.done);
        let mut answers = Vec::new();
        let mut events = Vec::new();
        for line in read.iter().filter(|line| !line.trim().is_empty()) {
            if sess.prep.is_some()
                && let Some(answer) = setup::imports_answer(line)
            {
                answers.push(answer);
                continue;
            }
            // Its commands come with the imported skills.
            if preparing && setup::is_initialize_answer(line) {
                sess.deferred.push(line.clone());
                continue;
            }
            match protocol::parse_events(line) {
                // stderr shares the pipe: what isn't JSON is from there.
                found if found.is_empty() && !line.trim_start().starts_with('{') => {
                    events.push(Event::Stderr { line: line.to_owned() });
                }
                // Nothing, for a message a thread doesn't need.
                found => events.extend(found),
            }
        }
        // An imported skill Claude didn't list as chosen is never offered.
        if let Some(prep) = &sess.prep {
            setup::filter_events(&mut events, prep);
        }
        // Its final commands were needed only for this answer.
        if events.iter().any(|e| matches!(e, Event::Initialized { .. }))
            && !sess.waiting()
            && let Some(prep) = &mut sess.prep
        {
            prep.trim(true);
        }
        for event in &events {
            if let Event::Initialized { models, version, .. } = event {
                self.remember_catalog(models.clone(), version.clone());
            }
        }
        emit(id, &events);
        self.save();
        let owner = Owner::Session(id.to_owned());
        for (label, response) in answers {
            self.prep_answer(&owner, label, &response);
        }
    }

    // ---- Usage allowance ----------------------------------------------------------

    fn stop_usage(&mut self) {
        if let Some(run) = self.usage_proc.take() {
            process::kill(run.id());
            process::forget(run.id());
        }
    }

    /// A fresh id for a usage check's process.
    fn next_usage_id(&mut self) -> String {
        self.usage_seq += 1;
        format!("{USAGE_PROC}{}", self.usage_seq)
    }

    /// Read the allowance again, unless a read is under way already: Settings,
    /// the Usage pane and the phone share it.
    fn refresh_usage(&mut self) {
        if self.usage_proc.is_none() {
            self.fetch_usage();
        }
    }

    /// Ask a short-lived `claude` for `get_usage` (falling back to `/usage`)
    /// in the chosen config folder (`provider::claude_command` sets
    /// `CLAUDE_CONFIG_DIR`).
    fn fetch_usage(&mut self) {
        self.stop_usage();
        self.usage_error = None;
        if self.enabled {
            self.usage_account = Some(host::claude_config().current);
            self.start_get_usage();
        }
        self.publish_allowance();
    }

    fn start_get_usage(&mut self) {
        let launch = match self.accounts.background() {
            Ok(launch) => launch,
            Err(err) => {
                self.usage_error = Some(err);
                return;
            }
        };
        let id = self.next_usage_id();
        let cmd = provider::claude_command_with(
            &provider::Prefs::of(&launch),
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
            ]
            .map(str::to_owned)
            .into(),
            None,
        );
        if let Err(err) = Spawn::new(cmd).cwd("/tmp").start(&id) {
            self.usage_error = Some(format!("Couldn't run Claude Code: {err}"));
            return;
        }
        let s = |text: &str| Value::String(text.to_owned());
        let requests = [
            protocol::control_request("initialize_0", object([("subtype", s("initialize"))])),
            protocol::control_request(
                GET_USAGE_REQUEST,
                object([("subtype", s("get_usage")), ("skip_behaviors", Value::Bool(true))]),
            ),
        ];
        if let Some(err) = requests.iter().find_map(|r| write(&id, r).err()) {
            host::log(&format!("[claude] get_usage: {err}"));
            process::kill(&id);
            process::forget(&id);
            return self.start_usage_text();
        }
        host::set_timer(USAGE_TIMEOUT_MS, &format!("{USAGE_TIMEOUT}{id}"));
        self.usage_proc =
            Some(UsageRun::Structured { lines: process::Lines::from_offset(&id, 0), id });
    }

    /// The fallback: `claude -p /usage --output-format json
    /// --no-session-persistence`, parsed as text.
    fn start_usage_text(&mut self) {
        self.stop_usage();
        let launch = match self.accounts.background() {
            Ok(launch) => launch,
            Err(err) => {
                self.usage_error = Some(err);
                return;
            }
        };
        let id = self.next_usage_id();
        let cmd = provider::claude_command_with(
            &provider::Prefs::of(&launch),
            ["-p", "/usage", "--output-format", "json", "--no-session-persistence"]
                .map(str::to_owned)
                .into(),
            None,
        );
        if let Err(err) = Spawn::new(cmd).cwd("/tmp").start(&id) {
            self.usage_error = Some(format!("Couldn't run Claude Code: {err}"));
            return;
        }
        process::close_stdin(&id);
        self.usage_proc = Some(UsageRun::Text { out: Output::new(&id), id, buf: String::new() });
    }

    /// A usage check's process wrote something.
    fn usage_output(&mut self, id: &str) {
        let answer = match &mut self.usage_proc {
            Some(UsageRun::Structured { id: current, lines }) if current == id => {
                lines.read().iter().filter_map(|l| Value::parse(l.trim())).find_map(|v| {
                    let response = v.get("response")?;
                    (v.get("type")?.as_str()? == "control_response"
                        && response.get("request_id")?.as_str()? == GET_USAGE_REQUEST)
                        .then(|| {
                            (response.get("subtype")?.as_str()? == "success")
                                .then(|| usage::parse_get_usage(response.get("response")?))
                                .flatten()
                        })
                })
            }
            Some(UsageRun::Text { id: current, out, buf }) if current == id => {
                buf.push_str(&out.read_string());
                return;
            }
            _ => return,
        };
        match answer {
            Some(Some(report)) => self.usage_read(report),
            // Refused (an older CLI) or not understood: ask `/usage`.
            Some(None) => self.start_usage_text(),
            None => return,
        }
        self.publish_allowance();
    }

    fn usage_exited(&mut self, id: &str, code: Option<i32>) {
        self.usage_output(id);
        match self.usage_proc.take() {
            Some(UsageRun::Structured { id: current, .. }) if current == id => {
                self.start_usage_text();
                self.publish_allowance();
            }
            Some(UsageRun::Text { id: current, mut out, mut buf }) if current == id => {
                buf.push_str(&out.read_string());
                match usage::parse(&buf) {
                    Some(Ok(report)) => self.usage_read(report),
                    Some(Err(err)) => self.usage_error = Some(err),
                    None => self.usage_error = Some(usage::failure(&buf, code)),
                }
                self.publish_allowance();
            }
            other => self.usage_proc = other,
        }
        process::forget(id);
    }

    /// `get_usage` didn't answer in time: ask `/usage`.
    fn usage_timed_out(&mut self, id: &str) {
        if matches!(&self.usage_proc, Some(UsageRun::Structured { id: current, .. }) if current == id)
        {
            self.start_usage_text();
            self.publish_allowance();
        }
    }

    fn usage_read(&mut self, report: usage::Report) {
        self.stop_usage();
        self.usage = Some((report, host::now()));
        self.usage_error = None;
    }

    // ---- The published allowance ----------------------------------------------------

    /// The allowance as readers should see it now; `None` while Claude Code
    /// is off. Its account is the config folder it was read from.
    fn allowance_source(&self) -> Option<Source> {
        if !self.enabled {
            return None;
        }
        let account = self.usage_account.clone();
        // Another folder's reading isn't this one's.
        let base = self
            .allowance
            .current(SOURCE)
            .filter(|s| account.is_none() || s.account == account)
            .cloned()
            .unwrap_or_else(|| Source::new(SOURCE, "claude", "direct"));
        let mut source = match &self.usage {
            Some((report, at)) => report.source(base, *at),
            None => base,
        };
        if account.is_some() {
            source.account = account;
        }
        if self.usage_proc.is_some() {
            source.state = allowance::State::Refreshing;
        } else if let Some(err) = &self.usage_error {
            source.state = allowance::State::Error(err.clone());
        }
        Some(source)
    }

    /// Publish the allowance (or withdraw it while Claude Code is off).
    fn publish_allowance(&mut self) {
        let account = self.allowance.current(SOURCE).and_then(|s| s.account.clone());
        match self.allowance_source() {
            Some(source) => {
                let account = source.account.clone().or(account);
                // Claude tracks no attempts (its offer is external): nothing
                // for a reading to settle.
                self.allowance.publish(source, account.as_deref(), None);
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
                if self.enabled && source.is_none_or(|s| s == SOURCE) {
                    self.refresh_usage();
                }
                Ok(())
            }
            // An external offer: open Claude Code's own `/limit-reset`
            // screen in a terminal, which asks the user before it spends a
            // grant. Nothing is spent here and no attempt is tracked, so
            // the attempt id and revision don't matter.
            allowance::Request::Reset { source, offer, .. } => {
                allowance_emit::authorize_reset(caller)?;
                if source != SOURCE {
                    return Err(format!("There's no allowance {source} here."));
                }
                if !self.enabled {
                    return Err("Claude Code is off.".to_owned());
                }
                let offered = self.allowance.current(SOURCE).and_then(|s| s.resets.as_ref());
                let offered = offered.and_then(|r| r.offers.iter().find(|o| o.id == offer));
                if !offered.is_some_and(|o| o.kind == OfferKind::External && o.usable_now) {
                    return Err("There's no such offer now.".to_owned());
                }
                // The allowance read is `main`'s ([`accounts::Registry::background`]).
                let launch = self.accounts.background()?;
                let mut args = vec![LIMIT_RESET_TITLE.to_owned()];
                args.extend(limit_reset_args(&launch, &host::home_dir()));
                host::call_plugin("hal.terminal", "run", &args);
                Ok(())
            }
        }
    }
}

/// `/usr/bin/env` and its arguments to run `claude /limit-reset` as
/// `launch` says, as `provider::claude_command_with` reads it: the folder
/// empty is the app's own environment, any other is passed as
/// `CLAUDE_CONFIG_DIR` with `~/` as the home folder `home`; an account
/// without `env_auth` loses the auth variables (by name only).
fn limit_reset_args(launch: &accounts::Launch, home: &str) -> Vec<String> {
    let mut args = vec!["/usr/bin/env".to_owned()];
    if !launch.env_auth {
        for var in accounts::AUTH_VARS {
            args.extend(["-u".to_owned(), var.to_owned()]);
        }
    }
    match launch.dir.as_str() {
        "" => {}
        dir => {
            let dir =
                dir.strip_prefix("~/").map_or_else(|| dir.to_owned(), |r| format!("{home}/{r}"));
            args.push(format!("CLAUDE_CONFIG_DIR={dir}"));
        }
    }
    args.extend(["claude".to_owned(), "/limit-reset".to_owned()]);
    args
}

impl Plugin for Claude {
    fn manifest(&self) -> Manifest {
        settings::manifest(
            manifest(ID, "Claude Code")
                .description("Runs threads on Claude Code")
                .capability("agent-provider")
                .capability("process"),
        )
        .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Settings draws the current configuration and embeds other plugins’ panels.
        interests::subscribe(&[
            interests::Interest::all(interests::Topic::Settings),
            interests::Interest::all(interests::Topic::Models),
            interests::Interest::all(interests::Topic::Plugins),
        ]);
        host::extend(&[settings_subsection(
            SETTINGS_PROVIDERS,
            "settings",
            "Claude Code",
            models::provider_icon(ID),
            0,
        )]);
        host::sliders(&[self.settings.compact.slider()]);
        self.settings.compact.load();
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        self.allowance = Emitter::load();
        self.usage_dir = host::claude_config().current;
        self.imports_base = Some(format!("{}/claude-imports", host::app_info().data_dir))
            .filter(|base| base.starts_with('/') && !base.contains("/../"));
        self.init_provider();
        self.forget_helpers();
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
            // An earlier instance's usage check (`usage` before they were
            // numbered): its answer is too late.
            if info.id.starts_with("usage") {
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
            if !info.running && !self.relaunch(&info.id) {
                emit(&info.id, &[Event::Exited { code: info.exit_code }]);
            }
        }
        self.resume_preps();
        // The last reading (or a stub), so readers list it before it's read.
        self.publish_allowance();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "settings" => {
                self.settings.compact.seen(view.id);
                self.settings.render(
                    highlighted_setting(view).as_deref(),
                    self.enabled,
                    &self.accounts,
                    view.id,
                )
            }
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Timer(token) = &event {
            if token.starts_with("provider-probe-") {
                return self.finish_probe(token);
            }
            if let Some(id) = token.strip_prefix(USAGE_TIMEOUT) {
                return self.usage_timed_out(id);
            }
            if let Some(id) = token.strip_prefix(setup::PREP_TIMEOUT) {
                return self.prep_timed_out(id);
            }
        }
        if let UiEvent::Action(action) = &event
            && let Some(value) = action.strip_prefix("claude-enabled:")
        {
            self.settings.claude_off_error = self.set_enabled(value == "on").err();
            return;
        }
        // A list handed over whole is on disk, or couldn't be kept
        // (`accounts::Registry::replaced`): its storage commit's answer,
        // which comes with no view.
        if let UiEvent::Action(action) = &event
            && view.is_none()
            && action.starts_with(accounts::REPLACED)
        {
            let main_before = self.accounts.main_identity();
            if let Some(result) = self.accounts.replaced(action) {
                if result.is_ok() && self.accounts.main_identity() != main_before {
                    self.main_moved();
                }
                // Taken or not, the host hears the list as it is now: it
                // was held while the list waited.
                self.accounts.store();
                self.accounts.publish_view();
                self.publish();
                self.settings.accounts.replaced(&result);
            }
            return;
        }
        if self.settings.handle(&event, view.map(|v| v.id)) {
            let current = host::claude_config().current;
            if self.usage_dir != current {
                self.usage_dir = current;
                self.usage = None;
                self.usage_error = None;
                self.fetch_usage();
            }
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if self.discovery_event(&event) {
            return;
        }
        match event {
            HostEvent::ProcessExited((id, code)) if self.helper_exited(&id, code) => {}
            HostEvent::ProcessExited((id, code)) if id.starts_with("utility-") => {
                hal_sdk::utility::exited(&id, code, utility_text);
            }
            HostEvent::ProcessOutput((id, _)) if id.starts_with(USAGE_PROC) => {
                self.usage_output(&id);
            }
            HostEvent::ProcessExited((id, code)) if id.starts_with(USAGE_PROC) => {
                self.usage_exited(&id, code);
            }
            HostEvent::ProcessOutput((id, _)) if self.sessions.contains_key(&id) => self.read(&id),
            HostEvent::ProcessExited((id, code)) if self.sessions.contains_key(&id) => {
                self.read(&id);
                // One replaced by a process without imports goes on.
                if !self.relaunch(&id) {
                    emit(&id, &[Event::Exited { code }]);
                }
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
        if method == hal_sdk::subagent::CANCEL {
            return Ok(String::new());
        }
        if method == hal_sdk::subagent::DETAILS {
            let request = hal_sdk::subagent::Request::parse(ID, &args)?;
            request.publish(&hal_sdk::subagent::Details {
                can_stop: request.running,
                ..Default::default()
            });
            return Ok(String::new());
        }
        if method == "agent.utility" {
            if !self.enabled {
                return Err("Claude Code is off.".into());
            }
            let request = hal_sdk::utility::Request::parse(&args)?;
            // On the thread's account, as its session runs.
            let launch = self.accounts.helper(request.account, request.revision)?;
            let mut args = vec![
                "-p",
                "--output-format",
                "json",
                "--tools",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--disable-slash-commands",
                "--system-prompt",
                request.instructions,
            ];
            if request.model != "default" {
                args.extend(["--model", request.model]);
            }
            request.spawn(
                provider::claude_command_with(
                    &provider::Prefs::of(&launch),
                    args.into_iter().map(str::to_owned).collect(),
                    None,
                ),
                &caller.cwd,
                request.input,
            )?;
            return Ok(String::new());
        }
        if method == agent::ACCOUNTS_CHANGE {
            // Only the host's own call, which it makes for the user's click
            // or key in Settings: never a plugin's, a thread's or `hal`'s.
            let event = accounts::UserEvent::from_host(caller)?;
            let answer = self.accounts.change(&event, &args)?;
            self.accounts.publish_view();
            self.publish();
            return Ok(answer);
        }
        if method == agent::ACCOUNTS_DONE {
            // How a change asked for in Settings went: the host's word only.
            accounts::UserEvent::from_host(caller)?;
            self.settings.accounts.done(&args);
            return Ok(String::new());
        }
        if method == agent::ACCOUNTS_ACK {
            // The host reserves the method; the challenge and the caller
            // are checked here too, for a host that doesn't.
            self.accounts.ack(&args, caller)?;
            // A list rebuilt from lost storage is the list once taken.
            self.accounts.store();
            self.accounts.publish_view();
            // What waited for the ack (`accounts::Registry::background`).
            if self.enabled
                && self.discovery.installed == Some(true)
                && !self.discovery.probed
                && let Err(err) = self.probe(None, None)
            {
                host::log(&err);
            }
            if self.enabled && self.usage.is_none() && self.usage_proc.is_none() {
                self.fetch_usage();
            }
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
                _ => return Err("Expected on or off.".into()),
            },
            None if method == "provider.probe-project" => self.probe_for(
                Some(args.first().ok_or("Missing cwd")?.clone()),
                agent::ImportedSkills::from_probe(&args),
                agent::ProbeAccount::from_probe(&args).as_ref(),
            )?,
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Claude);

#[cfg(test)]
mod tests {
    use super::*;

    /// A message to a live session while the list is being saved is
    /// refused as saving, which the host requeues quietly: nothing is kept
    /// here to write later, so nothing stopped meanwhile runs after the save.
    #[test]
    fn a_message_while_the_list_saves_is_handed_back() {
        let mut claude =
            Claude { accounts: accounts::Registry::saving_for_test(), ..Claude::default() };
        claude
            .sessions
            .insert("s1".into(), Sess { account: Some("main".into()), ..Sess::default() });
        let content = vec![Value::parse(r#"{"type":"text","text":"hi"}"#).unwrap()];
        let refused = claude.command("s1", Command::Send { content });
        assert_eq!(refused, Err(agent::ACCOUNTS_SAVING.to_owned()));
        assert!(claude.sessions["s1"].held.is_empty(), "nothing kept to write later");
    }

    /// A session saved before sessions kept their account (an older build's
    /// process, carried over a reload) takes no turn once accounts were
    /// used: whose login it's on isn't known. One that says its account
    /// takes turns while that account is listed.
    #[test]
    fn a_session_with_no_known_account_fails_closed_once_accounts_are_used() {
        let old = Value::parse(r#"{"offset":10,"next_request":2,"held":[],"deferred":[]}"#)
            .and_then(|v| Sess::from_json(&v))
            .unwrap();
        assert_eq!(old.account, None, "the previous format");
        let used = accounts::Registry::listed_for_test(true);
        let alone = accounts::Registry::listed_for_test(false);
        assert!(!session_may_run(Some(&old), &used));
        assert!(!session_may_run(None, &used), "no record at all");
        assert!(session_may_run(Some(&old), &alone), "main's, before accounts");
        let on = |account: &str| Sess { account: Some(account.into()), ..Sess::default() };
        assert!(session_may_run(Some(&on("work")), &used));
        assert!(!session_may_run(Some(&on("gone")), &used), "removed");
    }

    #[test]
    fn utility_completion_reads_only_successful_cli_results() {
        assert_eq!(
            utility_text(
                r#"diagnostic
{"type":"result","is_error":false,"result":"Sidebar layout"}"#
            )
            .as_deref(),
            Some("Sidebar layout")
        );
        assert_eq!(
            utility_text(r#"{"type":"result","is_error":true,"result":"Login failed"}"#),
            None
        );
    }

    #[test]
    fn limit_reset_runs_in_the_chosen_config_folder() {
        let args = |chosen: &str| {
            let launch = accounts::Launch { dir: chosen.to_owned(), env_auth: true };
            limit_reset_args(&launch, "/Users/me").join(" ")
        };
        let work = accounts::Launch { dir: "/Users/me/.claude-work".into(), env_auth: false };
        assert_eq!(
            limit_reset_args(&work, "/Users/me").join(" "),
            "/usr/bin/env -u ANTHROPIC_AUTH_TOKEN -u ANTHROPIC_API_KEY -u ANTHROPIC_BASE_URL \
             -u CLAUDE_CODE_OAUTH_TOKEN CLAUDE_CONFIG_DIR=/Users/me/.claude-work claude /limit-reset"
        );
        assert_eq!(args(""), "/usr/bin/env claude /limit-reset");
        // The account's folder is always passed, ~/.claude included: the CLI
        // keeps a separate login per CLAUDE_CONFIG_DIR, and the one the user
        // signed in with names the folder.
        assert_eq!(
            args("~/.claude"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude claude /limit-reset"
        );
        assert_eq!(
            args("/Users/me/.claude"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude claude /limit-reset"
        );
        assert_eq!(
            args("~/.claude work"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude work claude /limit-reset"
        );
        assert_eq!(
            limit_reset_args(
                &accounts::Launch { dir: "~/.claude work".into(), env_auth: true },
                "/Users/me"
            )
            .len(),
            4,
            "one argument"
        );
    }

    #[test]
    fn a_new_session_starts_in_its_worktree() {
        let mut config = StartRequest {
            env: BTreeMap::from([("CLAUDE_BIN".to_owned(), "claude".to_owned())]),
            worktree: Some("fix-it".to_owned()),
            ..StartRequest::default()
        };
        let cmd = command(&config);
        assert!(cmd.windows(2).any(|w| w == ["--worktree", "fix-it"]));
        // A resumed session goes back into its own.
        config.resume = Some("s".to_owned());
        assert!(!command(&config).iter().any(|a| a == "--worktree"));
    }
}
