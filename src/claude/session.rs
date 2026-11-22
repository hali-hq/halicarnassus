//! A long-lived `claude -p` child process speaking stream-json over stdio.
//!
//! One process per conversation thread. User turns, permission decisions and
//! control requests (interrupt, model/mode changes) are written to stdin as
//! NDJSON; stdout is parsed on a background OS thread and forwarded to the UI
//! over an unbounded channel.
//!
//! A session can outlive the app's code: on a restart in place (see
//! `crate::handoff`) the process keeps running, its pipes stay open across the
//! `exec`, and the new build adopts it with [`ClaudeSession::adopt`]. That's
//! why the child is tracked by pid rather than `std::process::Child`, and why
//! the stdout reader can be paused at a clean point ([`ClaudeSession::pause`]).
//!
//! It must not outlive the app itself, though: see `super::live` for how
//! quitting, and a launch after a crash, end sessions.

use std::{
    fs::File,
    io::{BufRead, BufReader, Read as _, Write},
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

use super::protocol::{self, ClaudeEvent, PermissionRequest};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PermissionMode {
    /// A classifier approves routine actions and blocks risky ones (Claude
    /// Code's "auto" mode). The default for new threads.
    Auto,
    /// Ask before anything that isn't read-only (Claude Code's "manual" mode).
    Ask,
    AcceptEdits,
    Plan,
    /// Bypass all permission prompts.
    FullAccess,
}

impl PermissionMode {
    pub fn cli_value(self) -> &'static str {
        match self {
            PermissionMode::Auto => "auto",
            PermissionMode::Ask => "manual",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::FullAccess => "bypassPermissions",
        }
    }

    pub fn from_cli(value: &str) -> Option<Self> {
        Some(match value {
            "auto" => PermissionMode::Auto,
            "manual" | "default" => PermissionMode::Ask,
            "acceptEdits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "bypassPermissions" => PermissionMode::FullAccess,
            _ => return None,
        })
    }

}

/// Request-id prefix of context-usage requests (to recognize their errors).
pub const CONTEXT_USAGE_REQUEST: &str = "get_context_usage";

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Effort level (`low`, `medium`, …); `None` means the CLI default.
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Resume an existing Claude Code session id (e.g. after the process died).
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's transcript (a fork).
    pub fork_session: bool,
    /// Appended to Claude Code's system prompt (`--append-system-prompt`).
    pub append_system_prompt: Option<String>,
    /// Session-only Claude Code plugins (`--plugin-dir`).
    pub plugin_dirs: Vec<PathBuf>,
    /// Extra settings as JSON (`--settings`), e.g. permission rules.
    pub settings: Option<String>,
    /// MCP servers as JSON (`--mcp-config`), on top of the user's own.
    pub mcp_config: Option<String>,
    /// Extra environment for the CLI (and so for its tools).
    pub env: Vec<(String, String)>,
}

pub struct ClaudeSession {
    stdin: Arc<Mutex<File>>,
    child: Arc<ChildHandle>,
    reader: Arc<ReaderCtl>,
    /// The pipes' descriptors, for a handoff (the reader threads own the files).
    fds: SessionFds,
    next_request: AtomicU64,
    /// Started with `--replay-user-messages` (sessions handed over by builds
    /// before it weren't).
    replays_user_messages: bool,
}

/// The CLI process, by pid. It may have been started by an earlier build of
/// the app (same process, before an `exec`), so there's no `Child` for it.
struct ChildHandle {
    pid: i32,
    /// Waited for: the pid may be reused, never signal it again.
    reaped: AtomicBool,
}

impl ChildHandle {
    /// Block until the process exits; its exit code (`None` if killed by a signal).
    fn wait(&self) -> Option<i32> {
        let mut status = 0;
        loop {
            // SAFETY: plain syscall; `status` is a valid out-pointer.
            let rc = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if rc == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            self.reaped.store(true, Ordering::Release);
            super::live::unregister(self.pid);
            if rc == -1 {
                return None;
            }
            return libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        }
    }

    fn kill(&self) {
        if !self.reaped.load(Ordering::Acquire) {
            // SAFETY: plain syscall; the pid is ours and not yet reaped.
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
    }
}

/// Lets a handoff pause the stdout reader between reads, so no output is
/// half-read when the app's code is replaced.
#[derive(Default)]
struct ReaderCtl {
    pause: AtomicBool,
    /// The reader is idle at the top of its loop (or gone).
    parked: AtomicBool,
    /// Bytes read but not yet a complete line.
    partial: Mutex<Vec<u8>>,
    /// Events sent to the UI, and events the UI has handled: equal once the
    /// channel is drained.
    sent: AtomicU64,
    handled: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct SessionFds {
    pub stdin: RawFd,
    pub stdout: RawFd,
    pub stderr: RawFd,
}

/// A live session, as handed to the next build of the app.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct SessionHandoff {
    pub pid: i32,
    pub fds: SessionFds,
    /// Output read past the last complete line (base64).
    pub partial: String,
    pub next_request: u64,
    #[serde(default)]
    pub replays_user_messages: bool,
}

/// How often a paused-able reader checks in (the longest a pause waits).
const READER_TICK_MS: i32 = 50;

/// Makes the CLI write prompt cache entries that last an hour, not 5 minutes.
const PROMPT_CACHE_1H_ENV: &str = "ENABLE_PROMPT_CACHING_1H";

impl ClaudeSession {
    /// Spawn the CLI and return the session plus the stream of parsed events.
    pub fn spawn(config: &SessionConfig) -> Result<(Self, UnboundedReceiver<ClaudeEvent>)> {
        let bin = find_claude_binary().ok_or_else(|| {
            anyhow!("Couldn't find the `claude` CLI. Install Claude Code or set CLAUDE_BIN.")
        })?;

        let mut cmd = Command::new(&bin);
        cmd.args([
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
            // Lets the user switch into Full access mid-session; it does not
            // by itself bypass anything.
            "--allow-dangerously-skip-permissions",
            "--permission-mode",
            config.permission_mode.cli_value(),
        ]);
        // Echo each user message when the CLI reads it: a message sent mid-turn
        // is read at the next step, or starts the next turn. `HAL_NO_REPLAY`
        // (a test hook) starts sessions like builds before it did.
        let replays = std::env::var_os("HAL_NO_REPLAY").is_none();
        if replays {
            cmd.arg("--replay-user-messages");
        }
        if let Some(model) = &config.model {
            cmd.args(["--model", model]);
        }
        if let Some(effort) = &config.effort {
            cmd.args(["--effort", effort]);
        }
        if let Some(session_id) = &config.resume {
            cmd.args(["--resume", session_id]);
            if config.fork_session {
                cmd.arg("--fork-session");
            }
        }
        if let Some(prompt) = &config.append_system_prompt {
            cmd.args(["--append-system-prompt", prompt]);
        }
        for dir in &config.plugin_dirs {
            cmd.arg("--plugin-dir").arg(dir);
        }
        if let Some(settings) = &config.settings {
            cmd.args(["--settings", settings]);
        }
        if let Some(mcp) = &config.mcp_config {
            // It takes several values: `=` keeps it to this one.
            cmd.arg(format!("--mcp-config={mcp}"));
        }
        super::config_dir::apply_env(&mut cmd);
        // The setting decides either way, over whatever the app inherited.
        if crate::settings::get(|s| s.prompt_cache_1h) {
            cmd.env(PROMPT_CACHE_1H_ENV, "1");
        } else {
            cmd.env_remove(PROMPT_CACHE_1H_ENV);
        }
        cmd.envs(config.env.iter().map(|(k, v)| (k, v)));
        cmd.current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to start {}", bin.display()))?;
        let stdin = File::from(OwnedFd::from(child.stdin.take().context("no stdin")?));
        let stdout = File::from(OwnedFd::from(child.stdout.take().context("no stdout")?));
        let stderr = File::from(OwnedFd::from(child.stderr.take().context("no stderr")?));
        let pid = child.id() as i32;
        // Tracked by pid from here on (see `ChildHandle`); dropping a `Child`
        // neither kills nor waits.
        drop(child);
        let mut session = Self::start(pid, stdin, stdout, stderr, Vec::new(), 1);
        session.0.replays_user_messages = replays;
        session.0.control("initialize", json!({ "subtype": "initialize" }))?;
        Ok(session)
    }

    /// Take over a session an earlier build of the app was running (after an
    /// `exec`; see `crate::handoff`).
    pub fn adopt(handoff: &SessionHandoff) -> (Self, UnboundedReceiver<ClaudeEvent>) {
        use base64::Engine as _;
        let own = |fd: RawFd| {
            // SAFETY: the handoff passed these descriptors to us, open, and
            // nothing else in this process uses them.
            let file = unsafe { File::from_raw_fd(fd) };
            set_cloexec(fd, true);
            file
        };
        let partial = base64::engine::general_purpose::STANDARD
            .decode(&handoff.partial)
            .unwrap_or_default();
        let mut session = Self::start(
            handoff.pid,
            own(handoff.fds.stdin),
            own(handoff.fds.stdout),
            own(handoff.fds.stderr),
            partial,
            handoff.next_request,
        );
        session.0.replays_user_messages = handoff.replays_user_messages;
        session
    }

    /// Whether the CLI echoes user messages as it reads them.
    pub fn replays_user_messages(&self) -> bool {
        self.replays_user_messages
    }

    fn start(
        pid: i32,
        stdin: File,
        stdout: File,
        stderr: File,
        partial: Vec<u8>,
        next_request: u64,
    ) -> (Self, UnboundedReceiver<ClaudeEvent>) {
        let fds = SessionFds {
            stdin: stdin.as_raw_fd(),
            stdout: stdout.as_raw_fd(),
            stderr: stderr.as_raw_fd(),
        };
        let (tx, rx) = unbounded();
        let child = Arc::new(ChildHandle { pid, reaped: AtomicBool::new(false) });
        // Listed so quitting ends it, and so a launch after a crash can.
        super::live::register(pid);
        let reader = Arc::new(ReaderCtl { partial: Mutex::new(partial), ..Default::default() });
        spawn_stdout_reader(stdout, tx.clone(), child.clone(), reader.clone());
        spawn_stderr_reader(stderr, tx);
        let session = ClaudeSession {
            stdin: Arc::new(Mutex::new(stdin)),
            child,
            reader,
            fds,
            next_request: AtomicU64::new(next_request),
            replays_user_messages: false,
        };
        (session, rx)
    }

    /// Count of events the UI has handled; bump it as events are processed, so
    /// a handoff can tell when the channel is drained.
    pub fn handled_counter(&self) -> Arc<AtomicU64> {
        self.reader.handled.clone()
    }

    /// Stop reading output (between reads). See [`ClaudeSession::is_quiet`].
    pub fn pause(&self) {
        self.reader.parked.store(false, Ordering::Release);
        self.reader.pause.store(true, Ordering::Release);
    }

    pub fn resume(&self) {
        self.reader.pause.store(false, Ordering::Release);
    }

    /// The CLI's process id. Claude Code names the session's cross-session
    /// socket after it (`uds:/tmp/cc-socks/<pid>.sock`).
    pub fn pid(&self) -> i32 {
        self.child.pid
    }

    /// Paused and every event sent has been handled.
    pub fn is_quiet(&self) -> bool {
        self.reader.parked.load(Ordering::Acquire)
            && self.reader.sent.load(Ordering::Acquire) == self.reader.handled.load(Ordering::Acquire)
    }

    /// Hand the session to the next build: keep its pipes open across `exec`
    /// and describe it. Call once paused and quiet. The session must not be
    /// dropped afterwards (that would kill the process): forget it.
    pub fn handoff(&self) -> SessionHandoff {
        use base64::Engine as _;
        for fd in [self.fds.stdin, self.fds.stdout, self.fds.stderr] {
            set_cloexec(fd, false);
        }
        let partial = self.reader.partial.lock().map(|p| p.clone()).unwrap_or_default();
        SessionHandoff {
            pid: self.child.pid,
            fds: self.fds,
            partial: base64::engine::general_purpose::STANDARD.encode(partial),
            next_request: self.next_request.load(Ordering::Relaxed),
            replays_user_messages: self.replays_user_messages,
        }
    }

    /// Send a user turn made of content blocks (text and/or images).
    pub fn send_user_content(&self, content: Vec<Value>) -> Result<()> {
        self.write(&protocol::user_message(content))
    }

    pub fn interrupt(&self) -> Result<()> {
        self.control("interrupt", json!({ "subtype": "interrupt" }))
    }

    /// Stop one of the session's tasks (a background command, a monitor, a
    /// subagent): the CLI's own `stop_task`, as its task list does.
    pub fn stop_task(&self, task_id: &str) -> Result<()> {
        self.control("stop_task", json!({ "subtype": "stop_task", "task_id": task_id }))
    }

    pub fn set_model(&self, model: &str) -> Result<()> {
        self.control("set_model", json!({ "subtype": "set_model", "model": model }))
    }

    /// Change the effort level mid-session; `None` reverts to the CLI default.
    pub fn set_effort(&self, effort: Option<&str>) -> Result<()> {
        self.control(
            "apply_flag_settings",
            json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } }),
        )
    }

    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        self.control(
            "set_permission_mode",
            json!({ "subtype": "set_permission_mode", "mode": mode.cli_value() }),
        )
    }

    /// Ask for a `/context`-style breakdown; answered with
    /// [`ClaudeEvent::ContextUsage`]. Local only — no API request.
    pub fn request_context_usage(&self) -> Result<()> {
        self.control(
            CONTEXT_USAGE_REQUEST,
            json!({ "subtype": "get_context_usage", "detail": "summary" }),
        )
    }

    pub fn allow(&self, request: &PermissionRequest, remember: bool) -> Result<()> {
        let perms = remember.then_some(request.suggestions.as_slice());
        self.write(&protocol::permission_allow(
            &request.request_id,
            &request.input,
            perms,
        ))
    }

    /// Allow with a modified input (e.g. AskUserQuestion with `answers` filled in).
    pub fn allow_with_input(&self, request: &PermissionRequest, input: &Value) -> Result<()> {
        self.write(&protocol::permission_allow(&request.request_id, input, None))
    }

    pub fn deny(&self, request: &PermissionRequest) -> Result<()> {
        self.write(&protocol::permission_deny(
            &request.request_id,
            "The user denied this action.",
        ))
    }

    fn control(&self, label: &str, request: Value) -> Result<()> {
        let n = self.next_request.fetch_add(1, Ordering::Relaxed);
        self.write(&protocol::control_request(&format!("{label}_{n}"), request))
    }

    fn write(&self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().map_err(|_| anyhow!("stdin poisoned"))?;
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;
        Ok(())
    }
}

impl Drop for ClaudeSession {
    fn drop(&mut self) {
        self.child.kill();
    }
}

/// Set or clear close-on-exec on a descriptor.
pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: plain fcntl calls on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let flags = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
            libc::fcntl(fd, libc::F_SETFD, flags);
        }
    }
}

/// Whether `fd` has something to read (or hit EOF/error) within `timeout_ms`.
pub fn readable(fd: RawFd, timeout_ms: i32) -> std::io::Result<bool> {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    match unsafe { libc::poll(&mut pfd, 1, timeout_ms) } {
        -1 => Err(std::io::Error::last_os_error()),
        0 => Ok(false),
        _ => Ok(true),
    }
}

fn spawn_stdout_reader(
    stdout: File,
    tx: UnboundedSender<ClaudeEvent>,
    child: Arc<ChildHandle>,
    ctl: Arc<ReaderCtl>,
) {
    std::thread::Builder::new()
        .name("claude-stdout".into())
        .spawn(move || {
            if read_lines(stdout, &tx, &ctl).is_err() {
                // The UI side went away (the session was dropped, which kills
                // the process): reap it.
                child.wait();
                ctl.parked.store(true, Ordering::Release);
                return;
            }
            // Anything after the last newline is still a line.
            let rest = std::mem::take(&mut *ctl.partial.lock().unwrap_or_else(|e| e.into_inner()));
            if let Some(event) = protocol::parse_line(&String::from_utf8_lossy(&rest)) {
                ctl.sent.fetch_add(1, Ordering::AcqRel);
                let _ = tx.unbounded_send(event);
            }
            let code = child.wait();
            ctl.sent.fetch_add(1, Ordering::AcqRel);
            let _ = tx.unbounded_send(ClaudeEvent::Exited { code });
            ctl.parked.store(true, Ordering::Release);
        })
        .expect("spawn stdout reader");
}

/// Read stdout until EOF, sending each complete line's event. Between reads
/// it honours `ctl.pause`. `Err` if the UI side went away.
fn read_lines(mut stdout: File, tx: &UnboundedSender<ClaudeEvent>, ctl: &ReaderCtl) -> Result<(), ()> {
    let fd = stdout.as_raw_fd();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if ctl.pause.load(Ordering::Acquire) {
            ctl.parked.store(true, Ordering::Release);
            while ctl.pause.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            ctl.parked.store(false, Ordering::Release);
        }
        match readable(fd, READER_TICK_MS) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Ok(()),
        }
        // Checked again so a pause that came in while polling reads nothing more.
        if ctl.pause.load(Ordering::Acquire) {
            continue;
        }
        let n = match stdout.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Ok(()),
        };
        let mut partial = ctl.partial.lock().unwrap_or_else(|e| e.into_inner());
        let scan_from = partial.len();
        partial.extend_from_slice(&buf[..n]);
        let Some(last_newline) = partial[scan_from..].iter().rposition(|&b| b == b'\n') else {
            continue;
        };
        let complete: Vec<u8> = partial.drain(..=scan_from + last_newline).collect();
        drop(partial);
        for line in complete.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            if let Some(event) = protocol::parse_line(&String::from_utf8_lossy(line)) {
                ctl.sent.fetch_add(1, Ordering::AcqRel);
                tx.unbounded_send(event).map_err(|_| ())?;
            }
        }
    }
}

fn spawn_stderr_reader(stderr: File, tx: UnboundedSender<ClaudeEvent>) {
    std::thread::Builder::new()
        .name("claude-stderr".into())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() && tx.unbounded_send(ClaudeEvent::Stderr(line)).is_err() {
                    return;
                }
            }
        })
        .expect("spawn stderr reader");
}

/// What the CLI reports during the `initialize` handshake.
pub struct InitInfo {
    pub models: Vec<protocol::ModelInfo>,
    pub commands: Vec<protocol::CommandInfo>,
    pub version: Option<String>,
    /// The commands that are skills. Read with `reload_skills`, since only a
    /// turn's `system/init` lists them otherwise; empty if the CLI didn't say.
    pub skills: Vec<String>,
}

/// Start the CLI in `cwd` just long enough to read its `initialize` and
/// `reload_skills` responses (models, slash commands, skills, version). No
/// API request is made. Blocking.
pub fn probe(cwd: &Path) -> Result<InitInfo> {
    let bin = find_claude_binary().context("claude CLI not found")?;
    let mut command = Command::new(bin);
    super::config_dir::apply_env(&mut command);
    let mut child = command
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    for (id, subtype) in [("probe", "initialize"), ("probe-skills", "reload_skills")] {
        let request = protocol::control_request(id, json!({ "subtype": subtype }));
        writeln!(stdin, "{}", serde_json::to_string(&request)?)?;
    }
    stdin.flush()?;

    // Read on a helper thread so a wedged CLI can't hang us forever.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let event = match protocol::parse_line(&line) {
                Some(event @ (ClaudeEvent::Initialized { .. } | ClaudeEvent::Skills(_))) => event,
                // A CLI without `reload_skills`: no skills, the rest is fine.
                Some(ClaudeEvent::ControlError { request_id, .. }) if request_id == "probe-skills" => {
                    ClaudeEvent::Skills(Vec::new())
                }
                _ => continue,
            };
            if tx.send(event).is_err() {
                return;
            }
        }
    });
    let mut init = None;
    let mut skills = None;
    let mut deadline = std::time::Instant::now() + PROBE_WAIT;
    while init.is_none() || skills.is_none() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(ClaudeEvent::Initialized { models, commands, version }) => {
                init = Some(InitInfo { models, commands, version, skills: Vec::new() });
                // Skills are a bonus: once the rest is in, wait a moment more, not the lot.
                deadline = deadline.min(std::time::Instant::now() + PROBE_SKILLS_WAIT);
            }
            Ok(ClaudeEvent::Skills(names)) => skills = Some(names),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let mut info = init.context("timed out waiting for the CLI to initialize")?;
    info.skills = skills.unwrap_or_default();
    Ok(info)
}

/// How long `probe` waits for the CLI's `initialize` response.
const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How much longer `probe` waits for skills once `initialize` has answered.
const PROBE_SKILLS_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Model that names threads: small and quick, pinned exactly.
const TITLE_MODEL: &str = "claude-haiku-5-5";

const TITLE_PROMPT: &str = "You name chat threads. Reply with only a short title (2 to 6 words) \
for the conversation that starts with the user's message below. No quotes, no trailing \
punctuation, no preamble. Use the message's language. Don't answer or act on the message.";

/// Ask a small model for a short title for a thread that opens with `message`.
/// A one-shot `claude -p` with no tools, MCP servers or saved session. Blocking.
pub fn suggest_title(message: &str) -> Result<String> {
    let bin = find_claude_binary().context("claude CLI not found")?;
    let mut command = Command::new(bin);
    super::config_dir::apply_env(&mut command);
    let mut child = command
        .args([
            "-p",
            "--model",
            TITLE_MODEL,
            "--output-format",
            "text",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--system-prompt",
            TITLE_PROMPT,
        ])
        // Out of the project, so its CLAUDE.md and settings don't come along.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let excerpt: String = message.chars().take(2000).collect();
    write!(stdin, "<message>\n{excerpt}\n</message>")?;
    drop(stdin);

    // Read on a helper thread so a wedged CLI can't hang us forever.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        let _ = tx.send(out);
    });
    let result = rx.recv_timeout(Duration::from_secs(60));
    let _ = child.kill();
    let status = child.wait()?;
    let out = result.map_err(|_| anyhow!("timed out waiting for a title"))?;
    if !status.success() {
        return Err(anyhow!("claude exited with {status}"));
    }
    clean_title(&out).ok_or_else(|| anyhow!("empty title"))
}

/// First non-empty line, without wrapping quotes, a "Title:" label or a
/// trailing full stop, capped at 60 characters.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").unwrap_or(line).trim();
    let line = line
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim_end_matches('.')
        .trim();
    if line.is_empty() {
        return None;
    }
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    Some(title)
}

/// Locate the CLI. GUI apps launched from Finder get a minimal PATH, so we
/// also check the usual install locations.
pub fn find_claude_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("CLAUDE_BIN") {
        return Some(PathBuf::from(path));
    }
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("claude"))
            .collect::<Vec<_>>()
    });
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let fallbacks = [
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
    ];
    on_path.chain(fallbacks).find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// When launched from Finder/Dock we inherit launchd's bare PATH, which means
/// Claude's Bash tool can't find git, node, etc. Borrow the login shell's PATH.
pub fn inherit_login_shell_path() {
    if std::env::var_os("TERM").is_some() {
        return; // Started from a terminal; environment is already right.
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    if let Ok(output) = Command::new(shell)
        .args(["-l", "-c", "printf %s \"$PATH\""])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
        && let Ok(path) = String::from_utf8(output.stdout)
        && !path.trim().is_empty()
    {
        // SAFETY: called once at startup before any other threads exist.
        unsafe { std::env::set_var("PATH", path.trim()) };
    }
}

#[cfg(test)]
mod title_tests {
    use super::clean_title;

    #[test]
    fn cleans_model_output() {
        assert_eq!(clean_title("\n\"Fix the sidebar.\"\n").as_deref(), Some("Fix the sidebar"));
        assert_eq!(clean_title("Title: Haiku thread names").as_deref(), Some("Haiku thread names"));
        assert_eq!(clean_title("  \n \n"), None);
        assert_eq!(clean_title(&"a".repeat(70)).map(|t| t.chars().count()), Some(61));
    }
}
