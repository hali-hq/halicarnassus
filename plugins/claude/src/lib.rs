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
mod usage;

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
/// Mounted inside Settings › Providers › Claude (`hal.settings/claude`).
const USAGE_PANEL: &str = "usage";
/// Short-lived `claude -p /usage --output-format json --no-session-persistence`.
const USAGE_PROC: &str = "usage";
/// Re-check usage when Settings opens again after this many seconds.
const USAGE_STALE_SECS: u64 = 60;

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
    sessions: BTreeMap<String, Sess>,
    /// Readers of each session's output (a fresh instance starts them at
    /// [`Sess::offset`]).
    lines: BTreeMap<String, process::Lines>,
    /// The usage check running now: its output reader and buffered stdout/stderr.
    usage_proc: Option<(Output, String)>,
    /// The last usage report read, and when (Unix seconds).
    usage: Option<(usage::Report, u64)>,
    /// Why the last usage check failed.
    usage_error: Option<String>,
    /// The Settings view that last triggered an automatic usage check.
    usage_view: Option<u64>,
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

/// `claude -p` with the flags a thread's session needs, run through `env` so
/// variables the app wants gone (`HAL_UNSET`) are.
fn command(config: &StartRequest) -> Result<Vec<String>, String> {
    let bin = config
        .env
        .get("CLAUDE_BIN")
        .cloned()
        .ok_or("Couldn't find the `claude` CLI. Install Claude Code or set CLAUDE_BIN.")?;
    let mut cmd = vec!["/usr/bin/env".to_owned()];
    let unset = config.env.get("HAL_UNSET").map(String::as_str).unwrap_or_default();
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
    Ok(cmd)
}

impl Claude {
    fn save(&self) {
        session::save(SESSIONS, &self.sessions);
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        Spawn::new(command(config)?).cwd(&config.cwd).start(id)?;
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
        self.usage_proc = None;
        process::kill(USAGE_PROC);
        process::forget(USAGE_PROC);
    }

    /// Run `claude -p /usage --output-format json --no-session-persistence`
    /// against `self.usage_dir` (expanding `~/` and unsetting `CLAUDE_CONFIG_DIR`
    /// for `~/.claude`, as `src/claude/config_dir.rs` does).
    fn fetch_usage(&mut self) {
        self.stop_usage();
        self.usage_error = None;
        let cmd = vec![
            "/usr/bin/env".to_owned(),
            "-u".to_owned(),
            "CLAUDECODE".to_owned(),
            "-u".to_owned(),
            "CLAUDE_CODE_ENTRYPOINT".to_owned(),
            format!("HAL_CLAUDE_DIR={}", self.usage_dir),
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            r#"case "$HAL_CLAUDE_DIR" in
  "") ;;
  "~/.claude"|"$HOME/.claude") unset CLAUDE_CONFIG_DIR ;;
  "~/"*) export CLAUDE_CONFIG_DIR="$HOME/${HAL_CLAUDE_DIR#"~/"}" ;;
  *) export CLAUDE_CONFIG_DIR="$HAL_CLAUDE_DIR" ;;
esac
exec "${CLAUDE_BIN:-claude}" -p /usage --output-format json --no-session-persistence"#
                .to_owned(),
        ];
        let start = Spawn::new(cmd).cwd("/tmp").start(USAGE_PROC);
        if let Err(err) = start {
            self.usage_error = Some(format!("Couldn't run Claude Code: {err}"));
            return;
        }
        process::close_stdin(USAGE_PROC);
        self.usage_proc = Some((Output::new(USAGE_PROC), String::new()));
    }

    fn usage_output(&mut self) {
        let Some((out, buf)) = &mut self.usage_proc else {
            return;
        };
        buf.push_str(&out.read_string());
    }

    fn usage_exited(&mut self, code: Option<i32>) {
        if let Some((mut out, mut buf)) = self.usage_proc.take() {
            buf.push_str(&out.read_string());
            match usage::parse(&buf) {
                Some(Ok(report)) => {
                    self.usage = Some((report, host::now()));
                    self.usage_error = None;
                }
                Some(Err(err)) => self.usage_error = Some(err),
                None => self.usage_error = Some(usage::failure(&buf, code)),
            }
        }
        process::forget(USAGE_PROC);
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
                .when_some(bucket.reset.clone(), |d, r| {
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
        manifest(ID, "Claude Code")
            .description("Runs threads on Claude Code")
            .capability("agent-provider")
            .capability("process")
            .panel(USAGE_PANEL, "Usage allowance")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Nothing of the app's: it draws only what it knows, and hears about
        // its own processes whatever it lists.
        interests::subscribe(&[]);
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        self.stop_usage();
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
            if info.id == USAGE_PROC {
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
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            USAGE_PANEL => {
                let dir = prop(view, "config_dir").unwrap_or_default();
                if self.usage_dir != dir {
                    self.usage_dir = dir;
                    self.usage_view = Some(view.id);
                    self.usage = None;
                    self.usage_error = None;
                    self.fetch_usage();
                } else if self.usage_view != Some(view.id) {
                    self.usage_view = Some(view.id);
                    if self.usage_stale() {
                        self.fetch_usage();
                    }
                }
                self.render_usage(highlighted_setting(view).as_deref() == Some("usage"))
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Action(a) = event
            && a == "refresh-usage"
        {
            self.fetch_usage();
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessOutput((id, _)) if id == USAGE_PROC => self.usage_output(),
            HostEvent::ProcessExited((id, code)) if id == USAGE_PROC => self.usage_exited(code),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_session_starts_in_its_worktree() {
        let mut config = StartRequest {
            env: BTreeMap::from([("CLAUDE_BIN".to_owned(), "claude".to_owned())]),
            worktree: Some("fix-it".to_owned()),
            ..StartRequest::default()
        };
        let cmd = command(&config).unwrap();
        assert!(cmd.windows(2).any(|w| w == ["--worktree", "fix-it"]));
        // A resumed session goes back into its own.
        config.resume = Some("s".to_owned());
        assert!(!command(&config).unwrap().iter().any(|a| a == "--worktree"));
    }
}
