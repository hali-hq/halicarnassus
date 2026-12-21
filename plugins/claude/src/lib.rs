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
mod hal_settings;
mod imports;
mod prices;
mod protocol;
mod provider;
mod session_copy;
mod settings;
mod setup;
mod transcript;
mod usage;

use std::collections::{BTreeMap, BTreeSet};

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
/// Claude Code's icon: in the manifest, Settings and what it announces.
const ICON: &str = "claude";

/// Session storage key for [`Claude::sessions`].
const SESSIONS: &str = "sessions";
/// Per-session stream byte offset key prefix (`offset:<id>`).
const OFFSET_PREFIX: &str = "offset:";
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
/// The allowance sources this plugin publishes (`hal_sdk::allowance`):
/// `claude:<account id>`, one per account.
const SOURCE: &str = "claude";
/// The CLI's auto-compact window, in tokens (`settings::AUTO_COMPACT`).
const AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The title of the terminal tab `/limit-reset` opens in.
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
    /// The account it runs on (its models are that account's).
    account: String,
    /// The config folder it runs in (absolute): its transcript is there.
    config_dir: String,
    /// Claude Code's id for it, and the folder it started in
    /// (`Event::SessionInfo`): what its transcript is found by.
    claude_session: String,
    started_in: String,
    /// Its transcript, once found, and its size at the last read (see
    /// `transcript`).
    transcript: Option<String>,
    transcript_size: u64,
    /// The folder last reported with `Event::WorkDir`.
    work_dir: Option<String>,
}
persist!(Sess {
    offset,
    next_request,
    prep,
    held,
    deferred,
    relaunch,
    restarting,
    account,
    config_dir,
    claude_session,
    started_in,
    transcript,
    transcript_size,
    work_dir
});

/// One account's usage: the check running now, the last report and when it
/// was read (Unix seconds), and why the last check failed.
#[derive(Default)]
struct AccountUsage {
    run: Option<UsageRun>,
    report: Option<(usage::Report, u64)>,
    error: Option<String>,
}

/// Each account's id and folder: models are probed again when they change.
fn account_dirs() -> Vec<(String, String)> {
    accounts::Accounts::load().list.into_iter().map(|a| (a.id, a.dir)).collect()
}

/// The allowance source id for account `id`.
fn source_id(id: &str) -> String {
    format!("{SOURCE}:{id}")
}

/// `account`'s allowance as readers should see it: `base` (what's
/// published now) with its reading, labelled with the account's name.
fn account_source(
    account: &accounts::Account,
    base: Option<&Source>,
    usage: Option<&AccountUsage>,
) -> Source {
    let id = source_id(&account.id);
    let base = base.cloned().unwrap_or_else(|| Source::new(&id, "claude", "direct"));
    let mut source = match usage.and_then(|u| u.report.as_ref()) {
        Some((report, at)) => report.source(base, *at),
        None => base,
    };
    source.account = Some(account.name.clone());
    source.account_id = Some(account.id.clone());
    // A reading cached before buckets named their models gets them now.
    usage::scope(&mut source);
    if usage.is_some_and(|u| u.run.is_some()) {
        source.state = allowance::State::Refreshing;
    } else if let Some(err) = usage.and_then(|u| u.error.as_ref()) {
        source.state = allowance::State::Error(err.clone());
    }
    // A sign-out, live or in a reading cached before this check, needs the
    // user: not an error to try again.
    if let allowance::State::Error(err) = &source.state
        && usage::signed_out(err)
    {
        source.state = allowance::State::NeedsSetup(format!("Log in to {}: {err}", account.name));
    }
    source
}

#[derive(Default)]
struct Claude {
    /// Runs `claude update` at launch, daily and on request.
    cli: hal_sdk::cli_update::CliUpdate,
    enabled: bool,
    discovery: provider::Discovery,
    settings: settings::Settings,
    sessions: BTreeMap<String, Sess>,
    /// Readers of each session's output (a fresh instance starts them at
    /// [`Sess::offset`]).
    lines: BTreeMap<String, process::Lines>,
    /// The number of the last usage check's process.
    usage_seq: u64,
    /// The allowance published from `usage`, and the reset attempts.
    allowance: Emitter,
    /// Each account's usage, by account id.
    usage: BTreeMap<String, AccountUsage>,
    /// Each account's folder, as models were last probed for.
    account_dirs: Vec<(String, String)>,
    /// Where generated plugins for imported skills go
    /// (`<data>/claude-imports`).
    imports_base: Option<String>,
    /// Helper processes for imported skills, and whose they are.
    helpers: BTreeMap<String, (Option<Owner>, Op)>,
    /// The last helper's number.
    helper_seq: u64,
    /// Sessions whose transcript the worker is reading, and those to read
    /// again once it's done (see `transcript`).
    reading: BTreeSet<String>,
    read_again: BTreeSet<String>,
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

/// The config folder a session runs in, absolute: its account's (`dir`),
/// else the one its state records, else the CLI's default (the thread's
/// `CLAUDE_CONFIG_DIR`, else `~/.claude`).
fn config_dir(dir: &str, config: &StartRequest, home: &str) -> String {
    let recorded = config
        .session_state
        .as_ref()
        .and_then(|s| s.get(session_copy::STATE_KEY))
        .and_then(Value::as_str);
    let dir = Some(dir)
        .filter(|d| !d.is_empty())
        .or(recorded)
        .or_else(|| config.env.get("CLAUDE_CONFIG_DIR").map(String::as_str))
        .unwrap_or("~/.claude");
    let windows = hal_sdk::path::is_windows(home);
    let dir = if windows { session_copy::normalize_windows(dir) } else { dir.to_owned() };
    let home = if windows { session_copy::normalize_windows(home) } else { home.to_owned() };
    let home = home.trim_end_matches('/');
    let expanded = match dir.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => dir,
    };
    expanded.trim_end_matches('/').to_owned()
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

/// The session's `--settings` JSON with the thread's Claude Code variables
/// (`CLAUDE_CODE_*`) in its `env` block too. `claude -p` reads some only from
/// there, such as `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`; the process
/// environment alone leaves that mode off. Other variables stay in the process
/// environment only, off the command line that `ps` shows other accounts.
fn settings_with_env(settings: Option<&str>, env: &BTreeMap<String, String>) -> Option<String> {
    let env: Vec<_> = env.iter().filter(|(key, _)| key.starts_with("CLAUDE_CODE_")).collect();
    if env.is_empty() {
        return settings.map(str::to_owned);
    }
    let mut root = match settings.and_then(Value::parse) {
        Some(Value::Object(root)) => root,
        _ => BTreeMap::new(),
    };
    let block = root.entry("env".to_owned()).or_insert_with(|| Value::Object(BTreeMap::new()));
    if let Value::Object(block) = block {
        for (key, value) in env {
            block.insert(key.clone(), Value::String(value.clone()));
        }
    }
    Some(Value::Object(root).to_string())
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
    // The app's own `hal` commands that are safe to run unasked, hooks, and the
    // thread's `CLAUDE_CODE_*` variables (see `settings_with_env`).
    let settings = hal_settings::session_settings(&config.hal);
    flag("--settings", &settings_with_env(settings.as_deref(), &config.env));
    // Its project's extra folders.
    for dir in &config.dirs {
        cmd.extend(["--add-dir".to_owned(), dir.clone()]);
    }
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

impl Claude {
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

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        if !self.enabled {
            return Err("Claude Code is disabled.".into());
        }
        if let Some(dir) = &config.hal.skills_dir
            && host::kv_get(SKILLS_DIR).as_ref() != Some(dir)
        {
            host::kv_set(SKILLS_DIR, Some(dir));
        }
        let prep = config.hal.imported_skills.clone().filter(|i| !i.skills.is_empty()).and_then(
            |imports| {
                let (dir, token) = self.imports_dir('s')?;
                let (mut prep, ask) = imports::Prep::new(dir, imports);
                prep.token = token;
                Some((prep, ask))
            },
        );
        let args = command(config);
        // Kept for a replacement: a setting changed meanwhile applies to new sessions.
        let prefs = provider::Prefs::for_account(config.account.as_deref());
        let mut env: Vec<(String, String)> = config.env.clone().into_iter().collect();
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
            config.hal.skills_dir.as_deref(),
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
        let account = accounts::Accounts::load()
            .resolve(config.account.as_deref())
            .map(|a| a.id.clone())
            .unwrap_or_default();
        let config_dir = config_dir(&prefs.config_dir, config, &host::home_dir());
        // The host keeps where it runs with the session, for the next
        // resume or move (`agent.prepare`).
        let state = session_copy::state_in(config.session_state.as_ref(), &config_dir);
        let sess = Sess {
            prep: prep.map(|(prep, _)| prep),
            relaunch,
            account,
            config_dir,
            ..Sess::default()
        };
        let old = self.sessions.insert(id.to_owned(), sess);
        if old.is_some_and(|s| s.prep.is_some()) {
            self.sweep_imports();
        }
        self.lines.remove(id);
        state::clear_offset(id);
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
        emit(id, &[Event::SessionState { state }]);
        self.save();
        Ok(())
    }

    /// Keep up with where session `id` works: note Claude's session id as
    /// it reports it, and read the transcript's end after tool results and
    /// at the end of a turn (see `transcript`).
    fn follow_folder(&mut self, id: &str, events: &[Event]) {
        let Some(sess) = self.sessions.get_mut(id) else { return };
        let mut read = false;
        let mut dirty = false;
        for event in events {
            match event {
                Event::SessionInfo { session_id, cwd, .. }
                    if *session_id != sess.claude_session =>
                {
                    // A new session (`/clear`, a fork): a new transcript.
                    sess.claude_session.clone_from(session_id);
                    sess.started_in = cwd.clone().unwrap_or_default();
                    sess.transcript = None;
                    sess.transcript_size = 0;
                    sess.work_dir = None;
                    dirty = true;
                }
                Event::ToolResults { .. } | Event::Result(_) => read = true,
                _ => {}
            }
        }
        if dirty {
            self.save();
        }
        if read {
            self.read_transcript(id);
        }
    }

    /// Have the worker read session `id`'s transcript, or once more after
    /// the read under way.
    fn read_transcript(&mut self, id: &str) {
        if self.reading.contains(id) {
            self.read_again.insert(id.to_owned());
            return;
        }
        let Some(sess) = self.sessions.get(id).filter(|s| !s.claude_session.is_empty()) else {
            return;
        };
        let ask = transcript::Ask {
            session: id.to_owned(),
            config_dir: sess.config_dir.clone(),
            claude_session: sess.claude_session.clone(),
            cwd: sess.started_in.clone(),
            path: sess.transcript.clone(),
            size: sess.transcript_size,
        };
        match transcript::post(&ask) {
            Ok(()) => {
                self.reading.insert(id.to_owned());
            }
            Err(err) => host::log(&format!("[claude] couldn't read {id}'s transcript: {err}")),
        }
    }

    /// The worker read a transcript: keep its path, report a moved folder,
    /// and read again if asked meanwhile.
    fn transcript_read(&mut self, found: transcript::Found) {
        let id = found.session.clone();
        if let Some(moved) = self.take_found(found) {
            emit(&id, &[moved]);
        }
        if self.read_again.remove(&id) {
            self.read_transcript(&id);
        }
    }

    /// Keep what the worker found for a session: its transcript's path and
    /// size, and its folder, which is an `Event::WorkDir` to report when it
    /// changed. An answer about an earlier Claude session (a read under way
    /// across `/clear`) is dropped.
    fn take_found(&mut self, found: transcript::Found) -> Option<Event> {
        self.reading.remove(&found.session);
        let sess = self
            .sessions
            .get_mut(&found.session)
            .filter(|s| s.claude_session == found.claude_session)?;
        let mut dirty = sess.transcript != found.path;
        sess.transcript = found.path;
        // The size changes with every read: kept in memory, saved with the rest.
        sess.transcript_size = found.size;
        let moved = found.cwd.filter(|c| sess.work_dir.as_ref() != Some(c));
        if let Some(cwd) = &moved {
            sess.work_dir = Some(cwd.clone());
            dirty = true;
        }
        if dirty {
            self.save();
        }
        moved.map(|path| Event::WorkDir { path })
    }

    fn control(&mut self, id: &str, label: &str, request: Value) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let n = sess.next_request;
        sess.next_request += 1;
        self.save();
        write(id, &protocol::control_request(&format!("{label}_{n}"), request))
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let s = |text: &str| Value::String(text.to_owned());
        match command {
            Command::Send { content } => {
                let message = protocol::user_message(content);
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
        state::clear_offset(id);
        self.save();
        if prep.is_some() {
            self.sweep_imports();
        }
    }

    /// Read what the session's process wrote since last time, and report it.
    fn read(&mut self, id: &str) {
        let Some(sess) = self.sessions.get(id) else {
            return;
        };
        let offset = sess.offset;
        let lines = self
            .lines
            .entry(id.to_owned())
            .or_insert_with(|| process::Lines::from_offset(id, offset));
        let read = lines.read();
        if read.is_empty() {
            return;
        }
        let start = lines.start();
        let (events, answers) = self.process_lines(id, &read, start);
        if let Some(account) = self.sessions.get(id).map(|s| s.account.clone()) {
            for event in &events {
                if let Event::Initialized { models, version, .. } = event {
                    self.remember_catalog(&account, models.clone(), version.clone());
                }
            }
        }
        self.follow_folder(id, &events);
        emit(id, &events);
        if !answers.is_empty() {
            let owner = Owner::Session(id.to_owned());
            for (label, response) in answers {
                self.prep_answer(&owner, label, &response);
            }
            self.save();
        }
    }

    fn process_lines(
        &mut self,
        id: &str,
        read: &[String],
        start: u64,
    ) -> (Vec<Event>, Vec<(&'static str, Value)>) {
        if read.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let Some(sess) = self.sessions.get_mut(id) else {
            return (Vec::new(), Vec::new());
        };
        let mut dirty = false;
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
                dirty = true;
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
            dirty = true;
        }
        if start != sess.offset {
            sess.offset = start;
            state::save_offset(id, start);
        }
        if dirty {
            self.save();
        }
        (events, answers)
    }

    // ---- Usage allowance ----------------------------------------------------------

    /// Stop account `id`'s usage check, if one is running.
    fn stop_usage(&mut self, id: &str) {
        if let Some(run) = self.usage.get_mut(id).and_then(|u| u.run.take()) {
            process::kill(run.id());
            process::forget(run.id());
        }
    }

    /// A fresh id for a usage check's process.
    fn next_usage_id(&mut self) -> String {
        self.usage_seq += 1;
        format!("{USAGE_PROC}{}", self.usage_seq)
    }

    /// The account whose usage check runs as process `proc`.
    fn usage_owner(&self, proc: &str) -> Option<String> {
        self.usage
            .iter()
            .find(|(_, u)| u.run.as_ref().is_some_and(|r| r.id() == proc))
            .map(|(id, _)| id.clone())
    }

    /// Read the allowance again for every account (or the one whose source
    /// is `source`), skipping those with a read under way already: Settings,
    /// the Usage pane and the phone share them.
    fn refresh_usage(&mut self, source: Option<&str>) {
        if !self.enabled {
            return;
        }
        for account in accounts::Accounts::load().list {
            if source.is_some_and(|s| s != source_id(&account.id)) {
                continue;
            }
            if self.usage.get(&account.id).is_none_or(|u| u.run.is_none()) {
                self.usage.entry(account.id.clone()).or_default().error = None;
                self.start_get_usage(&account.id);
            }
        }
        self.publish_allowance();
    }

    /// Ask a short-lived `claude` for `get_usage` (falling back to `/usage`)
    /// in account `account`'s folder (`provider::claude_command_with` sets
    /// `CLAUDE_CONFIG_DIR`).
    fn start_get_usage(&mut self, account: &str) {
        let id = self.next_usage_id();
        let cmd = provider::claude_command_with(
            &provider::Prefs::for_account(Some(account)),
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
            None,
        );
        let usage = self.usage.entry(account.to_owned()).or_default();
        if let Err(err) = Spawn::new(cmd).cwd(&hal_sdk::process::temp_dir()).start(&id) {
            usage.error = Some(format!("Couldn't run Claude Code: {err}"));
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
            return self.start_usage_text(account);
        }
        host::set_timer(USAGE_TIMEOUT_MS, &format!("{USAGE_TIMEOUT}{id}"));
        usage.run = Some(UsageRun::Structured { lines: process::Lines::from_offset(&id, 0), id });
    }

    /// The fallback: `claude -p /usage --output-format json
    /// --no-session-persistence`, parsed as text.
    fn start_usage_text(&mut self, account: &str) {
        self.stop_usage(account);
        let id = self.next_usage_id();
        let cmd = provider::claude_command_with(
            &provider::Prefs::for_account(Some(account)),
            ["-p", "/usage", "--output-format", "json", "--no-session-persistence"]
                .map(str::to_owned)
                .into(),
            None,
            None,
        );
        let usage = self.usage.entry(account.to_owned()).or_default();
        if let Err(err) = Spawn::new(cmd).cwd(&hal_sdk::process::temp_dir()).start(&id) {
            usage.error = Some(format!("Couldn't run Claude Code: {err}"));
            return;
        }
        process::close_stdin(&id);
        usage.run = Some(UsageRun::Text { out: Output::new(&id), id, buf: String::new() });
    }

    /// A usage check's process wrote something.
    fn usage_output(&mut self, id: &str) {
        let Some(account) = self.usage_owner(id) else { return };
        let answer = match self.usage.get_mut(&account).and_then(|u| u.run.as_mut()) {
            Some(UsageRun::Structured { lines, .. }) => {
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
            Some(UsageRun::Text { out, buf, .. }) => {
                buf.push_str(&out.read_string());
                return;
            }
            None => return,
        };
        match answer {
            Some(Some(report)) => self.usage_read(&account, report),
            // Refused (an older CLI) or not understood: ask `/usage`.
            Some(None) => self.start_usage_text(&account),
            None => return,
        }
        self.publish_allowance();
    }

    fn usage_exited(&mut self, id: &str, code: Option<i32>) {
        self.usage_output(id);
        if let Some(account) = self.usage_owner(id) {
            let usage = self.usage.entry(account.clone()).or_default();
            match usage.run.take() {
                Some(UsageRun::Structured { .. }) => self.start_usage_text(&account),
                Some(UsageRun::Text { mut out, mut buf, .. }) => {
                    buf.push_str(&out.read_string());
                    match usage::parse(&buf) {
                        Some(Ok(report)) => self.usage_read(&account, report),
                        Some(Err(err)) => usage.error = Some(err),
                        None => usage.error = Some(usage::failure(&buf, code)),
                    }
                }
                None => {}
            }
            self.publish_allowance();
        }
        process::forget(id);
    }

    /// `get_usage` didn't answer in time: ask `/usage`.
    fn usage_timed_out(&mut self, id: &str) {
        if let Some(account) = self.usage_owner(id)
            && matches!(self.usage[&account].run, Some(UsageRun::Structured { .. }))
        {
            self.start_usage_text(&account);
            self.publish_allowance();
        }
    }

    fn usage_read(&mut self, account: &str, report: usage::Report) {
        self.stop_usage(account);
        let usage = self.usage.entry(account.to_owned()).or_default();
        usage.report = Some((report, host::now()));
        usage.error = None;
    }

    /// After Settings or `hal call` changed the accounts.
    fn accounts_changed(&mut self) {
        // Accounts added or removed, or on another folder: their models.
        let current = account_dirs();
        if self.account_dirs != current {
            self.account_dirs = current;
            self.config_changed();
        }
        // Accounts added, renamed or removed: their sources.
        self.publish_allowance();
    }

    // ---- The published allowance ----------------------------------------------------

    /// Publish one source per account (withdrawing those of accounts that
    /// are gone), or withdraw them all while Claude Code is off.
    fn publish_allowance(&mut self) {
        let list = if self.enabled { accounts::Accounts::load().list } else { Vec::new() };
        let ids: Vec<String> = list.iter().map(|a| a.id.clone()).collect();
        let gone: Vec<String> = self.usage.keys().filter(|id| !ids.contains(id)).cloned().collect();
        for id in gone {
            self.stop_usage(&id);
            self.usage.remove(&id);
        }
        let wanted: Vec<String> = ids.iter().map(|id| source_id(id)).collect();
        let stale: Vec<String> = self
            .allowance
            .sources()
            .map(|s| s.id.clone())
            .filter(|id| !wanted.contains(id))
            .collect();
        for id in stale {
            self.allowance.withdraw(&id);
        }
        for account in &list {
            let source = account_source(
                account,
                self.allowance.current(&source_id(&account.id)),
                self.usage.get(&account.id),
            );
            // Claude tracks no attempts (its offer is external): nothing
            // for a reading to settle.
            self.allowance.publish(source, Some(&account.id), None);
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
                self.refresh_usage(source.as_deref());
                Ok(())
            }
            // An external offer: open Claude Code's own `/limit-reset`
            // screen in a terminal, which asks the user before it spends a
            // grant. Nothing is spent here and no attempt is tracked, so
            // the attempt id and revision don't matter.
            allowance::Request::Reset { source, offer, .. } => {
                allowance_emit::authorize_reset(caller)?;
                let accounts = accounts::Accounts::load();
                let Some(account) = accounts.list.iter().find(|a| source_id(&a.id) == source)
                else {
                    return Err(format!("There's no allowance {source} here."));
                };
                if !self.enabled {
                    return Err("Claude Code is off.".to_owned());
                }
                let offered = self.allowance.current(&source).and_then(|s| s.resets.as_ref());
                let offered = offered.and_then(|r| r.offers.iter().find(|o| o.id == offer));
                if !offered.is_some_and(|o| o.kind == OfferKind::External && o.usable_now) {
                    return Err("There's no such offer now.".to_owned());
                }
                let mut args = vec![LIMIT_RESET_TITLE.to_owned()];
                args.extend(limit_reset_args(&account.dir, &host::home_dir()));
                host::call_plugin("hal.terminal", "run", &args);
                Ok(())
            }
        }
    }
}

/// The command that runs `claude /limit-reset` in the config folder
/// `chosen`, as `provider::claude_command` reads it: empty is the app's own
/// environment, `~/` the home folder `home`. Only another folder goes through
/// `/usr/bin/env`, to set it; the default runs `claude` by name (Windows has
/// no `env`).
fn limit_reset_args(chosen: &str, home: &str) -> Vec<String> {
    let mut args = Vec::new();
    if !chosen.is_empty() {
        let dir =
            chosen.strip_prefix("~/").map_or_else(|| chosen.to_owned(), |r| format!("{home}/{r}"));
        args.extend(["/usr/bin/env".to_owned(), format!("CLAUDE_CONFIG_DIR={dir}")]);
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
                .capability("process")
                .capability("read-files"),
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
            ICON,
            0,
        )]);
        host::sliders(&[self.settings.compact.slider()]);
        self.settings.compact.load();
        self.load_sessions();
        self.allowance = Emitter::load();
        self.account_dirs = account_dirs();
        accounts::Accounts::load().publish();
        self.imports_base = Some(format!("{}/claude-imports", host::app_info().data_dir))
            .filter(|base| base.starts_with('/') && !base.contains("/../"));
        self.init_provider();
        self.cli = hal_sdk::cli_update::CliUpdate::new("Claude Code", "claude", provider::LOCATE);
        self.cli.init();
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
            // A copy that finished while no instance ran: answer it (its
            // exit comes later otherwise).
            if info.id.starts_with(session_copy::PREFIX) {
                if !info.running {
                    session_copy::finish(&info.id, info.exit_code);
                }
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
                let models = settings::ModelList {
                    listing: self.listing_models(),
                    failed: self.list_failed(),
                    version: self.cli_version(),
                };
                let hl = highlighted_setting(view);
                self.settings.render(hl.as_deref(), self.enabled, &models, &self.cli)
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Timer(token) = &event {
            if self.cli.timer(token, self.enabled) {
                return;
            }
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
            && action == hal_sdk::cli_update::ACTION
        {
            if self.enabled {
                self.cli.run();
            }
            return;
        }
        if let UiEvent::Action(action) = &event
            && action == settings::REFRESH_MODELS
        {
            if self.enabled {
                self.refresh_models();
            }
            return;
        }
        if let UiEvent::Action(action) = &event
            && let Some(value) = action.strip_prefix("claude-enabled:")
        {
            self.settings.claude_off_error = self.set_enabled(value == "on").err();
            return;
        }
        if self.settings.handle(&event) {
            self.accounts_changed();
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if self.discovery_event(&event) {
            return;
        }
        match event {
            HostEvent::ProcessExited((id, code)) if self.helper_exited(&id, code) => {}
            HostEvent::ProcessExited((id, code)) if id == hal_sdk::cli_update::PROCESS => {
                self.cli.exited(code);
            }
            HostEvent::ProcessExited((id, code)) if id.starts_with(session_copy::PREFIX) => {
                session_copy::finish(&id, code);
            }
            HostEvent::WorkerMessage((name, message)) if name == transcript::WORKER => {
                if let Some(found) = transcript::parse(&message) {
                    self.transcript_read(found);
                }
            }
            HostEvent::WorkerError((name, error)) if name == transcript::WORKER => {
                host::log(&format!("[claude] transcript reader: {error}"));
                self.reading.clear();
                self.read_again.clear();
            }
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
        // The account commands (`accounts::HELP`): Settings' account list,
        // for a headless run.
        if method == "help" {
            return Ok(accounts::HELP.to_owned());
        }
        if method == "accounts" || method.starts_with("account-") {
            let mut accounts = accounts::Accounts::load();
            let result = accounts.cli(method, &args);
            let read_only = method == "accounts" || (method == "account-env" && args.len() == 1);
            if result.is_ok() && !read_only {
                accounts.save();
                self.accounts_changed();
            }
            return result;
        }
        if method == "agent.utility" {
            if !self.enabled {
                return Err("Claude Code is off.".into());
            }
            let request = hal_sdk::utility::Request::parse(&args)?;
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
                provider::claude_command(args.into_iter().map(str::to_owned).collect(), None),
                &caller.cwd,
                request.input,
            )?;
            return Ok(String::new());
        }
        if let Some(prepare) = agent::PrepareRequest::parse(method, &args) {
            let (request, prepare) = prepare?;
            // Copy into the account's folder in the background, then answer.
            let target = accounts::Accounts::load().dir(prepare.account.as_deref());
            session_copy::start(&request, &prepare, &target)?;
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            // Not a session: an `agent.prepare` request the host is done with.
            Some(Ok(Request::Stop { session })) if !self.sessions.contains_key(&session) => {
                session_copy::stop(&session);
                self.stop(&session);
            }
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            None if method == agent::DETECT => self.detect(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Expected on or off.".into()),
            },
            None if method == "provider.probe-project" => self.probe(
                Some(args.first().ok_or("Missing cwd")?.clone()),
                agent::ImportedSkills::from_probe(&args),
                None,
            )?,
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Claude, worker: transcript::Reader);

#[cfg(test)]
mod tests {
    use super::*;

    /// A sign-out, live or cached from before the check, is published as
    /// needing setup; a timeout stays an error. The account id goes along.
    #[test]
    fn a_signed_out_account_needs_setup() {
        let account = accounts::Account {
            id: "work".into(),
            name: "Work".into(),
            ..accounts::Account::default()
        };
        let live = |err: &str| AccountUsage { error: Some(err.into()), ..AccountUsage::default() };
        let s = account_source(&account, None, Some(&live("Not logged in")));
        assert!(
            matches!(&s.state, allowance::State::NeedsSetup(m) if m.starts_with("Log in to Work"))
        );
        assert_eq!(s.account_id.as_deref(), Some("work"));
        let cached = Source {
            state: allowance::State::Error("Not logged in · Please run /login".into()),
            ..Source::new(source_id("work"), "claude", "direct")
        };
        let s = account_source(&account, Some(&cached), None);
        assert!(matches!(s.state, allowance::State::NeedsSetup(_)), "{:?}", s.state);
        let s = account_source(&account, None, Some(&live("timed out")));
        assert_eq!(s.state, allowance::State::Error("timed out".into()));
    }

    #[test]
    fn thread_env_goes_into_the_settings_env_block() {
        let env = BTreeMap::from([("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE".into(), "1".into())]);
        let merged = settings_with_env(Some(r#"{"permissions":{"allow":[]}}"#), &env);
        let merged = Value::parse(&merged.unwrap()).unwrap();
        assert!(merged.get("permissions").is_some());
        let block = merged.get("env").unwrap();
        assert_eq!(block.get("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE").unwrap().as_str(), Some("1"));
        // No settings of the app's own: the env block alone.
        let alone = settings_with_env(None, &env).unwrap();
        assert!(Value::parse(&alone).unwrap().get("env").is_some());
        // No Claude Code variables: the settings pass through untouched.
        assert_eq!(settings_with_env(Some("{}"), &BTreeMap::new()).as_deref(), Some("{}"));
        let other = BTreeMap::from([("API_TOKEN".into(), "secret".into())]);
        assert_eq!(settings_with_env(Some("{}"), &other).as_deref(), Some("{}"));
        // A mix: only the Claude Code variable reaches the env block.
        let mut mixed = env;
        mixed.extend(other);
        let merged = Value::parse(&settings_with_env(None, &mixed).unwrap()).unwrap();
        let block = merged.get("env").unwrap();
        assert!(block.get("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE").is_some());
        assert!(block.get("API_TOKEN").is_none());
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
    fn each_account_has_its_own_source_named_after_it() {
        let account = |id: &str, name: &str| accounts::Account {
            id: id.into(),
            name: name.into(),
            ..accounts::Account::default()
        };
        let (main, work) = (account("main", "Main"), account("work", "Work"));
        let stub = account_source(&main, None, None);
        assert_eq!((stub.id.as_str(), stub.provider.as_str()), ("claude:main", "claude"));
        assert_eq!(stub.account.as_deref(), Some("Main"));
        assert_eq!(stub.state, allowance::State::Idle);

        let text = r#"{"type":"result","result":"Current session: 63% used\nCurrent week (all models): 10% used"}"#;
        let report = match usage::parse(text) {
            Some(Ok(report)) => report,
            other => panic!("the usage text didn't parse: {other:?}"),
        };
        let read = AccountUsage { report: Some((report, 100)), ..AccountUsage::default() };
        let source = account_source(&work, None, Some(&read));
        assert_eq!(source.id, "claude:work");
        assert_eq!(source.account.as_deref(), Some("Work"));
        assert_eq!(source.fetched_at, Some(100));
        assert_eq!(source.state, allowance::State::Ok);
        assert!(source.tightest().is_some());

        // A failed check keeps the reading it had and says why.
        let failed = AccountUsage { error: Some("no".into()), ..AccountUsage::default() };
        let source = account_source(&work, Some(&source), Some(&failed));
        assert_eq!(source.state, allowance::State::Error("no".into()));
        assert_eq!(source.fetched_at, Some(100));
    }

    #[test]
    fn limit_reset_runs_in_the_chosen_config_folder() {
        let args = |chosen: &str| limit_reset_args(chosen, "/Users/me").join(" ");
        assert_eq!(args(""), "claude /limit-reset");
        assert_eq!(
            args("~/.claude"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude claude /limit-reset"
        );
        assert_eq!(
            args("~/.claude work"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude work claude /limit-reset"
        );
        assert_eq!(limit_reset_args("~/.claude work", "/Users/me").len(), 4, "one argument");
    }

    #[test]
    fn each_extra_folder_is_added() {
        let config = StartRequest {
            env: BTreeMap::from([("CLAUDE_BIN".to_owned(), "claude".to_owned())]),
            dirs: vec!["/q/one".to_owned(), "/q/two".to_owned()],
            ..StartRequest::default()
        };
        let cmd = command(&config);
        let added: Vec<&[String]> = cmd.windows(2).filter(|w| w[0] == "--add-dir").collect();
        assert_eq!(added, [["--add-dir", "/q/one"], ["--add-dir", "/q/two"]]);
        // None: no flag.
        assert!(!command(&StartRequest::default()).iter().any(|a| a == "--add-dir"));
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

    #[test]
    fn a_session_runs_in_its_accounts_folder_else_the_recorded_one() {
        let mut config = StartRequest::default();
        assert_eq!(config_dir("~/.claude-work/", &config, "/Users/me"), "/Users/me/.claude-work");
        assert_eq!(config_dir("", &config, "/Users/me"), "/Users/me/.claude");
        config.env.insert("CLAUDE_CONFIG_DIR".into(), "/Volumes/c".into());
        assert_eq!(config_dir("", &config, "/Users/me"), "/Volumes/c");
        config.session_state = Value::parse(r#"{"config_dir":"/Users/me/.claude-a"}"#);
        assert_eq!(config_dir("", &config, "/Users/me"), "/Users/me/.claude-a");
        assert_eq!(config_dir("/b", &config, "/Users/me"), "/b");

        // Windows: backslashes, lowercase drives and MSYS2 `/c/…` paths
        // recorded by an earlier build normalize to `C:/…`.
        let mut win = StartRequest::default();
        assert_eq!(config_dir("", &win, "C:/Users/Ada"), "C:/Users/Ada/.claude");
        assert_eq!(
            config_dir(r"~\.claude-work\", &win, "C:/Users/Ada"),
            "C:/Users/Ada/.claude-work"
        );
        win.session_state = Value::parse(r#"{"config_dir":"/c/Users/Ada/.claude"}"#);
        assert_eq!(config_dir("", &win, "C:/Users/Ada"), "C:/Users/Ada/.claude");
        win.session_state = Value::parse(r#"{"config_dir":"C:\\Users\\Ada\\.claude-old\\"}"#);
        assert_eq!(config_dir("", &win, "C:/Users/Ada"), "C:/Users/Ada/.claude-old");
    }

    /// Tool results while a read is under way ask for one more; a new
    /// Claude session forgets the old transcript; a folder is reported once.
    #[test]
    fn the_folder_is_followed_one_read_at_a_time() {
        state::reset();
        let mut plugin = Claude::default();
        plugin.sessions.insert(
            "s0".into(),
            Sess {
                claude_session: "c1".into(),
                transcript: Some("/c/projects/-p/c1.jsonl".into()),
                ..Sess::default()
            },
        );
        plugin.reading.insert("s0".into());
        let results = Event::ToolResults { parent_tool_use_id: None, results: Vec::new() };
        plugin.follow_folder("s0", std::slice::from_ref(&results));
        assert!(plugin.read_again.contains("s0"));

        let found = |cwd: &str| transcript::Found {
            session: "s0".into(),
            claude_session: "c1".into(),
            path: Some("/c/projects/-p/c1.jsonl".into()),
            size: 10,
            cwd: Some(cwd.into()),
        };
        assert_eq!(
            plugin.take_found(found("/p/sub")),
            Some(Event::WorkDir { path: "/p/sub".into() })
        );
        assert!(!plugin.reading.contains("s0"));
        assert_eq!(plugin.take_found(found("/p/sub")), None, "only when it moves");

        let info = Event::SessionInfo {
            session_id: "c2".into(),
            cwd: Some("/p".into()),
            model: None,
            permission_mode: None,
            skills: Vec::new(),
        };
        plugin.reading.insert("s0".into());
        plugin.follow_folder("s0", &[info, results]);
        assert!(plugin.read_again.contains("s0"), "the new session's read follows");
        let sess = &plugin.sessions["s0"];
        assert_eq!((sess.claude_session.as_str(), sess.started_in.as_str()), ("c2", "/p"));
        assert_eq!((sess.transcript.as_ref(), sess.work_dir.as_ref()), (None, None));
        // The read under way was about the old session: its answer is dropped.
        assert_eq!(plugin.take_found(found("/p/old")), None);
        let sess = &plugin.sessions["s0"];
        assert_eq!((sess.transcript.as_ref(), sess.transcript_size), (None, 0));
    }

    #[test]
    fn streaming_avoids_full_session_saves_and_persists_offset() {
        state::reset();
        let mut plugin = Claude::default();
        for i in 0..5 {
            plugin.sessions.insert(
                format!("s{i}"),
                Sess { next_request: 3, account: "default".into(), ..Sess::default() },
            );
        }
        plugin.save();

        // Empty read does zero session writes.
        let stats_before_empty = state::stats();
        let (events, answers) = plugin.process_lines("s0", &[], 0);
        assert!(events.is_empty() && answers.is_empty());
        assert_eq!(state::stats(), stats_before_empty);

        let chunk_text = "x".repeat(80);
        let lines: Vec<String> = (0..500)
            .map(|i| {
                let (delta_type, field) =
                    if i < 250 { ("thinking_delta", "thinking") } else { ("text_delta", "text") };
                format!(
                    r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"{delta_type}","{field}":"{chunk_text}"}}}}}}"#
                )
            })
            .collect();

        let (saves_0, offsets_0, bytes_0) = state::stats();
        let mut offset = 0u64;
        for line in &lines {
            offset += line.len() as u64 + 1;
            let (events, _) = plugin.process_lines("s0", std::slice::from_ref(line), offset);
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
        let mut reloaded = Claude::default();
        reloaded.load_sessions();
        assert_eq!(reloaded.sessions["s0"].offset, offset);

        // Structural change (deferred initialize during prep) persists to `sessions`.
        let mut prep = imports::Prep::new(
            "/tmp/imports".into(),
            agent::ImportedSkills {
                skills: vec![agent::ImportedSkill {
                    name: "notes".into(),
                    path: "/tmp/notes".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .0;
        prep.done = false;
        reloaded.sessions.get_mut("s0").unwrap().prep = Some(prep);
        let saves_before_defer = state::stats().0;
        let init_line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"initialize_0","response":{}}}"#.to_owned();
        reloaded.process_lines("s0", &[init_line], offset + 100);
        assert_eq!(state::stats().0, saves_before_defer + 1);
        let mut reloaded2 = Claude::default();
        reloaded2.load_sessions();
        assert_eq!(reloaded2.sessions["s0"].deferred.len(), 1);

        // Clearing offset removes `offset:<id>`.
        state::clear_offset("s0");
        assert_eq!(state::load_offset("s0"), None);
    }

    #[test]
    fn load_sessions_falls_back_to_legacy_offset() {
        state::reset();
        state::set_raw(SESSIONS, r#"{"legacy":{"offset":1337,"next_request":2,"account":"main"}}"#);
        let mut plugin = Claude::default();
        plugin.load_sessions();
        assert_eq!(plugin.sessions["legacy"].offset, 1337);
        assert_eq!(plugin.sessions["legacy"].next_request, 2);
    }
}
