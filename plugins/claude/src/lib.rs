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

mod protocol;
mod provider;
mod settings;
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

const ID: &str = "hal.claude";

/// Session storage key for [`Claude::sessions`].
const SESSIONS: &str = "sessions";
/// Mounted inside Settings › Providers › Claude (`hal.claude/settings`).
const USAGE_PANEL: &str = "usage";
/// Short-lived usage checks: `usage-<n>`, a new number each, so output from
/// one that was stopped can't pass for a later one's.
const USAGE_PROC: &str = "usage-";
/// Re-check usage when Settings opens again after this many seconds.
const USAGE_STALE_SECS: u64 = 60;
/// Timer: `get_usage` took too long; ask `/usage` instead. Followed by the
/// check's process id.
const USAGE_TIMEOUT: &str = "usage-timeout:";
/// How long `get_usage` may take, in milliseconds.
const USAGE_TIMEOUT_MS: u32 = 30_000;
/// Timer: check the usage from Settings (it opened), outside `render`.
const USAGE_CHECK: &str = "usage-check";
/// `get_usage`'s control request id.
const GET_USAGE_REQUEST: &str = "get_usage_1";
/// The allowance source this plugin publishes (`hal_sdk::allowance`).
const SOURCE: &str = "claude";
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

/// One agent: the `claude` process whose id is the session id.
#[derive(Clone, Debug, Default)]
struct Sess {
    /// Where the line we haven't finished reading starts.
    offset: u64,
    /// The next control request's number (request ids are `<label>_<n>`).
    next_request: u64,
}
persist!(Sess { offset, next_request });

#[derive(Default)]
struct Claude {
    enabled: bool,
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
    /// The Settings view that last triggered an automatic usage check.
    usage_view: Option<u64>,
    /// Settings asked for a usage check from `render` (where nothing may be
    /// published), which [`USAGE_CHECK`] runs: `true` to check even if the
    /// last reading is recent.
    usage_check: Option<bool>,
    /// The `CLAUDE_CONFIG_DIR` the cached usage belongs to.
    usage_dir: String,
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
    cmd.push(protocol::mode_value(config.permission_mode).to_owned());
    let mut flag = |name: &str, value: &Option<String>| {
        if let Some(value) = value {
            cmd.extend([name.to_owned(), value.clone()]);
        }
    };
    flag("--model", &config.model);
    flag("--effort", &config.effort);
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
        let mut spawn = Spawn::new(provider::claude_command(command(config))).cwd(&config.cwd);
        for (k, v) in &config.env {
            spawn = spawn.env(k, v);
        }
        spawn.start(id)?;
        self.sessions.insert(id.to_owned(), Sess::default());
        self.lines.remove(id);
        self.control(id, "initialize", object([("subtype", Value::String("initialize".into()))]))?;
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
        self.sessions.remove(id);
        self.lines.remove(id);
        self.save();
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
        let events: Vec<Event> = read
            .iter()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| match protocol::parse_events(line) {
                // stderr shares the pipe: what isn't JSON is from there.
                events if events.is_empty() && !line.trim_start().starts_with('{') => {
                    vec![Event::Stderr { line: line.to_owned() }]
                }
                // Nothing, for a message a thread doesn't need.
                events => events,
            })
            .collect();
        for event in &events {
            if let Event::Initialized { models, version, .. } = event {
                self.remember_catalog(models.clone(), version.clone());
            }
        }
        emit(id, &events);
        self.save();
    }

    // ---- Usage allowance ----------------------------------------------------------

    fn usage_stale(&self) -> bool {
        self.usage_proc.is_none()
            && self
                .usage
                .as_ref()
                .is_none_or(|(_, at)| host::now().saturating_sub(*at) >= USAGE_STALE_SECS)
    }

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
        let id = self.next_usage_id();
        let cmd = provider::claude_command(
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
        let id = self.next_usage_id();
        let cmd = provider::claude_command(
            ["-p", "/usage", "--output-format", "json", "--no-session-persistence"]
                .map(str::to_owned)
                .into(),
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
                let folder = host::kv_get("config-dir").unwrap_or_default();
                let mut args = vec![LIMIT_RESET_TITLE.to_owned()];
                args.extend(limit_reset_args(&folder, &host::home_dir()));
                host::call_plugin("hal.terminal", "run", &args);
                Ok(())
            }
        }
    }

    fn render_usage(&self, highlighted: bool) -> El {
        let checking = self.usage_proc.is_some();
        let now = host::now();
        let updated = self.usage.as_ref().map(|(_, at)| util::ago(*at, now));
        let header = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(settings_heading("Usage allowance", highlighted))
            .child(div().flex_1())
            .when_some(updated, |d, ago| {
                d.child(text(format!("Updated {ago}")).text_xs().text_color("text-faint"))
            })
            .child(if checking {
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(spinner())
                    .child(text("Checking…").text_xs().text_color("text-muted"))
            } else {
                button("Refresh").on_click("refresh-usage")
            });
        let mut col = div().flex_col().gap(8.).child(header);
        if let Some(err) = &self.usage_error {
            col = col.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(icon("alert").size(14.).text_color("danger"))
                    .child(text(err.clone()).flex_1().min_w_0().text_xs().text_color("danger")),
            );
        }
        if let Some((report, _)) = &self.usage {
            if !report.buckets.is_empty() {
                col = col.child(
                    div()
                        .p(12.)
                        .rounded(8.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .flex_col()
                        .gap(10.)
                        .children(report.buckets.iter().map(usage_bucket))
                        .when_some(report.extra.clone(), |d, extra| {
                            d.child(text(extra).text_xs().text_color("text-muted"))
                        }),
                );
            }
            if report.non_subscription {
                let msg = if self.usage_dir.is_empty() {
                    "Usage allowance is only available for Claude.ai subscriptions (this config \
                     uses an API token or custom endpoint)."
                        .to_owned()
                } else {
                    format!(
                        "No subscription allowance for {} — it uses an API token or custom \
                         endpoint instead of a Claude.ai login.",
                        self.usage_dir
                    )
                };
                col = col.child(text(msg).text_xs().text_color("text-muted"));
            } else if let Some(note) = &report.note {
                col = col.child(text(note.clone()).text_xs().text_color("text-muted"));
            }
        } else if !checking && self.usage_error.is_none() {
            col = col.child(
                text("Click Refresh to check your remaining allowance.")
                    .text_xs()
                    .text_color("text-muted"),
            );
        }
        col
    }
}

/// `/usr/bin/env` and its arguments to run `claude /limit-reset` in the
/// config folder `chosen`, as `provider::claude_command` reads it: empty is
/// the app's own environment, `~/.claude` the default folder, `~/` the
/// home folder `home`.
fn limit_reset_args(chosen: &str, home: &str) -> Vec<String> {
    let mut args = vec!["/usr/bin/env".to_owned()];
    let default = format!("{home}/.claude");
    match chosen {
        "" => {}
        "~/.claude" => args.extend(["-u".to_owned(), "CLAUDE_CONFIG_DIR".to_owned()]),
        dir if dir == default => {
            args.extend(["-u".to_owned(), "CLAUDE_CONFIG_DIR".to_owned()]);
        }
        dir => {
            let dir =
                dir.strip_prefix("~/").map_or_else(|| dir.to_owned(), |r| format!("{home}/{r}"));
            args.push(format!("CLAUDE_CONFIG_DIR={dir}"));
        }
    }
    args.extend(["claude".to_owned(), "/limit-reset".to_owned()]);
    args
}

/// When a window refills, as `/usage` wrote it or counted down from
/// `get_usage`'s time.
fn reset_label(bucket: &usage::Bucket) -> Option<String> {
    bucket.reset.clone().or_else(|| {
        let at = bucket.resets_at?;
        Some(allowance::countdown(at, host::now()).map_or_else(
            || "Window passed: refresh".to_owned(),
            |left| format!("Resets in {left}"),
        ))
    })
}

fn usage_bucket(bucket: &usage::Bucket) -> El {
    let color = usage::level_color(bucket.remaining);
    let pct_color = if bucket.remaining < 0.25 { color } else { "text" };
    #[allow(clippy::cast_possible_truncation, reason = "0..=1 progress bar fraction")]
    let frac = bucket.remaining as f32;
    div()
        .flex_col()
        .gap(5.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(bucket.label.clone()).text_xs().medium().text_color("text-muted"))
                .child(div().flex_1())
                .when_some(reset_label(bucket), |d, r| {
                    d.child(text(r).text_xs().text_color("text-faint"))
                })
                .child(
                    text(usage::left(bucket.remaining)).text_xs().medium().text_color(pct_color),
                ),
        )
        .child(
            div()
                .w_full()
                .h(6.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .child(div().h_full().w_frac(frac).rounded_full().bg(color)),
        )
}

impl Plugin for Claude {
    fn manifest(&self) -> Manifest {
        settings::manifest(
            manifest(ID, "Claude Code")
                .description("Runs threads on Claude Code")
                .capability("agent-provider")
                .capability("process")
                .panel(USAGE_PANEL, "Usage allowance"),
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
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        self.allowance = Emitter::load();
        self.init_provider();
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
            if !info.running {
                emit(&info.id, &[Event::Exited { code: info.exit_code }]);
            }
        }
        // The last reading (or a stub), so readers list it before it's read.
        self.publish_allowance();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            "settings" => self.settings.render(highlighted_setting(view).as_deref(), self.enabled),
            USAGE_PANEL => {
                let dir = prop(view, "config_dir").unwrap_or_default();
                let check = if self.usage_dir != dir {
                    self.usage_dir = dir;
                    self.usage_view = Some(view.id);
                    self.usage = None;
                    self.usage_error = None;
                    Some(true)
                } else if self.usage_view != Some(view.id) {
                    self.usage_view = Some(view.id);
                    Some(false)
                } else {
                    None
                };
                if let Some(force) = check {
                    if self.usage_check.is_none() {
                        host::set_timer(0, USAGE_CHECK);
                    }
                    self.usage_check = Some(force || self.usage_check == Some(true));
                }
                self.render_usage(highlighted_setting(view).as_deref() == Some("usage"))
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Timer(token) = &event {
            if token.starts_with("provider-probe-") {
                return self.finish_probe(token);
            }
            if let Some(id) = token.strip_prefix(USAGE_TIMEOUT) {
                return self.usage_timed_out(id);
            }
            if token == USAGE_CHECK {
                match self.usage_check.take() {
                    Some(true) => self.fetch_usage(),
                    Some(false) if self.usage_stale() => self.fetch_usage(),
                    _ => {}
                }
                return;
            }
        }
        if let UiEvent::Action(action) = &event
            && let Some(value) = action.strip_prefix("claude-enabled:")
        {
            self.settings.claude_off_error = self.set_enabled(value == "on").err();
            return;
        }
        if self.settings.handle(&event) {
            return;
        }
        if let UiEvent::Action(a) = event
            && a == "refresh-usage"
        {
            self.refresh_usage();
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if self.discovery_event(&event) {
            return;
        }
        match event {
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
                provider::claude_command(args.into_iter().map(str::to_owned).collect()),
                &caller.cwd,
                request.input,
            )?;
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            None if method == "provider.config-changed" => {
                self.config_changed();
            }
            None if method == agent::DETECT => self.detect(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Expected on or off.".into()),
            },
            None if method == "provider.probe-project" => {
                self.probe(Some(args.first().ok_or("Missing cwd")?.clone()))?
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Claude);

#[cfg(test)]
mod tests {
    use super::*;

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
        let args = |chosen: &str| limit_reset_args(chosen, "/Users/me").join(" ");
        assert_eq!(args(""), "/usr/bin/env claude /limit-reset");
        assert_eq!(args("~/.claude"), "/usr/bin/env -u CLAUDE_CONFIG_DIR claude /limit-reset");
        assert_eq!(
            args("/Users/me/.claude"),
            "/usr/bin/env -u CLAUDE_CONFIG_DIR claude /limit-reset"
        );
        assert_eq!(
            args("~/.claude work"),
            "/usr/bin/env CLAUDE_CONFIG_DIR=/Users/me/.claude work claude /limit-reset"
        );
        assert_eq!(limit_reset_args("~/.claude work", "/Users/me").len(), 4, "one argument");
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
