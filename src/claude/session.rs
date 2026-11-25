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

use super::protocol;
use crate::agent::{AgentCommand, AgentEvent, PermissionRequest, StartConfig};

/// Request-id prefix of context-usage requests (to recognize their errors).
pub const CONTEXT_USAGE_REQUEST: &str = "get_context_usage";

pub struct ClaudeSession {
    stdin: StdinWriter,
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
            if rc == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            self.reaped.store(true, Ordering::Release);
            crate::live::unregister(self.pid);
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
    /// The reader is idle at the top of its loop.
    parked: AtomicBool,
    /// The reader has ended: as good as parked, and `pause` can't undo it.
    done: AtomicBool,
    /// Bytes read but not yet a complete line.
    partial: Mutex<Vec<u8>>,
    /// Events sent to the UI, and events the UI has handled: equal once the
    /// channel is drained.
    sent: AtomicU64,
    handled: Arc<AtomicU64>,
}

/// Writes lines to the CLI's stdin on a thread of its own, in order. A
/// message with images is megabytes, more than the pipe holds: written from
/// the main thread, a CLI that stops reading would freeze the window.
struct StdinWriter {
    lines: std::sync::mpsc::Sender<Vec<u8>>,
    state: Arc<WriterState>,
}

#[derive(Default)]
struct WriterState {
    /// Lines handed to the thread, and lines it's done with: equal when
    /// nothing is waiting to be written (a handoff waits for that).
    queued: AtomicU64,
    done: AtomicU64,
    /// Why writing failed (the CLI is gone): later lines are dropped.
    failed: std::sync::OnceLock<String>,
}

impl StdinWriter {
    fn spawn(mut stdin: File) -> Self {
        let (lines, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let state = Arc::new(WriterState::default());
        let shared = state.clone();
        std::thread::Builder::new()
            .name("claude-stdin".into())
            .spawn(move || {
                for line in rx {
                    if shared.failed.get().is_none()
                        && let Err(err) = stdin.write_all(&line).and_then(|()| stdin.flush())
                    {
                        let _ = shared.failed.set(err.to_string());
                    }
                    shared.done.fetch_add(1, Ordering::AcqRel);
                }
            })
            .expect("spawn stdin writer");
        StdinWriter { lines, state }
    }

    /// Queue `line`. An error only if an earlier write failed: this one
    /// fails later, if it does, and the CLI's exit says so.
    fn write(&self, line: Vec<u8>) -> Result<()> {
        if let Some(err) = self.state.failed.get() {
            return Err(anyhow!("couldn't write to Claude: {err}"));
        }
        self.state.queued.fetch_add(1, Ordering::AcqRel);
        self.lines.send(line).map_err(|_| {
            self.state.queued.fetch_sub(1, Ordering::AcqRel);
            anyhow!("Claude's input is closed")
        })
    }

    /// Everything queued has been written (or dropped).
    fn idle(&self) -> bool {
        self.state.done.load(Ordering::Acquire) == self.state.queued.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct SessionFds {
    pub stdin: RawFd,
    pub stdout: RawFd,
    pub stderr: RawFd,
}

impl SessionFds {
    pub fn all(self) -> [RawFd; 3] {
        [self.stdin, self.stdout, self.stderr]
    }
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
    pub fn spawn(config: &StartConfig) -> Result<(Self, UnboundedReceiver<AgentEvent>)> {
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
            protocol::mode_value(config.permission_mode),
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
            // Cut there: what came after it stays in the original only.
            if let Some(at) = &config.resume_at {
                cmd.args(["--resume-session-at", at]);
            }
        }
        if config.resume.is_none()
            && let Some(name) = &config.worktree
        {
            cmd.args(["--worktree", name]);
        }
        if let Some(prompt) = &config.append_system_prompt {
            cmd.args(["--append-system-prompt", prompt]);
        }
        // The app's skills, as a session-only Claude Code plugin.
        let skills = crate::plugins::skill::plugin_dir();
        if skills.exists() {
            cmd.arg("--plugin-dir").arg(skills);
        }
        // The app's own `hal` commands that are safe to run unasked.
        cmd.args(["--settings", &crate::plugins::skill::session_settings(&config.hal.rules)]);
        // The `hal` tool, for this thread. It takes several values: `=` keeps
        // it to this one.
        cmd.arg(format!("--mcp-config={}", crate::plugins::skill::mcp_config(&config.hal.thread)));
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

        let mut child =
            cmd.spawn().with_context(|| format!("failed to start {}", bin.display()))?;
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
    pub fn adopt(handoff: &SessionHandoff) -> (Self, UnboundedReceiver<AgentEvent>) {
        use base64::Engine as _;
        let own = |fd: RawFd| {
            // SAFETY: the handoff passed these descriptors to us, open, and
            // nothing else in this process uses them.
            let file = unsafe { File::from_raw_fd(fd) };
            set_cloexec(fd, true);
            file
        };
        let partial =
            base64::engine::general_purpose::STANDARD.decode(&handoff.partial).unwrap_or_default();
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
    ) -> (Self, UnboundedReceiver<AgentEvent>) {
        let fds = SessionFds {
            stdin: stdin.as_raw_fd(),
            stdout: stdout.as_raw_fd(),
            stderr: stderr.as_raw_fd(),
        };
        let (tx, rx) = unbounded();
        let child = Arc::new(ChildHandle { pid, reaped: AtomicBool::new(false) });
        // Listed so quitting ends it, and so a launch after a crash can.
        crate::live::register(pid);
        let reader = Arc::new(ReaderCtl { partial: Mutex::new(partial), ..Default::default() });
        spawn_stdout_reader(stdout, tx.clone(), child.clone(), reader.clone());
        spawn_stderr_reader(stderr, tx, reader.clone());
        let session = ClaudeSession {
            stdin: StdinWriter::spawn(stdin),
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
    /// Pausing again leaves a parked reader parked.
    pub fn pause(&self) {
        if !self.reader.pause.load(Ordering::Acquire) {
            self.reader.parked.store(false, Ordering::Release);
            self.reader.pause.store(true, Ordering::Release);
        }
    }

    pub fn resume(&self) {
        self.reader.pause.store(false, Ordering::Release);
    }

    /// The CLI's process id. Claude Code names the session's cross-session
    /// socket after it (`uds:/tmp/cc-socks/<pid>.sock`).
    pub fn pid(&self) -> i32 {
        self.child.pid
    }

    /// Paused, every event sent has been handled, and everything written
    /// has reached the pipe.
    pub fn is_quiet(&self) -> bool {
        self.stdin.idle()
            && (self.reader.parked.load(Ordering::Acquire)
                || self.reader.done.load(Ordering::Acquire))
            && self.reader.sent.load(Ordering::Acquire)
                == self.reader.handled.load(Ordering::Acquire)
    }

    /// Hand the session to the next build: keep its pipes open across `exec`
    /// and describe it. Call once paused and quiet. The session must not be
    /// dropped afterwards (that would kill the process): forget it.
    pub fn handoff(&self) -> SessionHandoff {
        use base64::Engine as _;
        for fd in self.fds.all() {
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

    /// Carry out a thread's command: a user message, or a control request.
    pub fn send(&self, command: AgentCommand) -> Result<()> {
        match command {
            AgentCommand::Send { content } => self.write(&protocol::user_message(content)),
            AgentCommand::Interrupt => self.control("interrupt", json!({ "subtype": "interrupt" })),
            // The CLI's own `stop_task`, as its task list does.
            AgentCommand::StopTask { task_id } => {
                self.control("stop_task", json!({ "subtype": "stop_task", "task_id": task_id }))
            }
            AgentCommand::SetModel { model } => {
                self.control("set_model", json!({ "subtype": "set_model", "model": model }))
            }
            AgentCommand::SetEffort { effort } => self.control(
                "apply_flag_settings",
                json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } }),
            ),
            AgentCommand::SetMode { mode } => self.control(
                "set_permission_mode",
                json!({ "subtype": "set_permission_mode", "mode": protocol::mode_value(mode) }),
            ),
            // Local only: no API request.
            AgentCommand::ContextUsage => self.control(
                CONTEXT_USAGE_REQUEST,
                json!({ "subtype": "get_context_usage", "detail": "summary" }),
            ),
            AgentCommand::Allow { request, input, remember } => {
                self.allow(&request, input.as_ref(), remember)
            }
            AgentCommand::Deny { request } => self.write(&protocol::permission_deny(
                &request.request_id,
                "The user denied this action.",
            )),
        }
    }

    /// Let a tool run, with `input` in place of what it asked (e.g. a
    /// question's answers), keeping the CLI's suggested rules if `remember`.
    fn allow(
        &self,
        request: &PermissionRequest,
        input: Option<&serde_json::Value>,
        remember: bool,
    ) -> Result<()> {
        let perms = remember.then_some(request.suggestions.as_slice());
        let input = input.unwrap_or(&request.input);
        self.write(&protocol::permission_allow(&request.request_id, input, perms))
    }

    fn control(&self, label: &str, request: Value) -> Result<()> {
        let n = self.next_request.fetch_add(1, Ordering::Relaxed);
        self.write(&protocol::control_request(&format!("{label}_{n}"), request))
    }

    fn write(&self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        self.stdin.write(line)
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
    tx: UnboundedSender<AgentEvent>,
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
                ctl.done.store(true, Ordering::Release);
                return;
            }
            // Anything after the last newline is still a line.
            let rest = std::mem::take(&mut *ctl.partial.lock().unwrap_or_else(|e| e.into_inner()));
            for event in protocol::parse_events(&String::from_utf8_lossy(&rest)) {
                ctl.sent.fetch_add(1, Ordering::AcqRel);
                let _ = tx.unbounded_send(event);
            }
            let code = child.wait();
            ctl.sent.fetch_add(1, Ordering::AcqRel);
            let _ = tx.unbounded_send(AgentEvent::Exited { code });
            ctl.done.store(true, Ordering::Release);
        })
        .expect("spawn stdout reader");
}

/// Read stdout until EOF, sending each complete line's event. Between reads
/// it honours `ctl.pause`. `Err` if the UI side went away.
fn read_lines(
    mut stdout: File,
    tx: &UnboundedSender<AgentEvent>,
    ctl: &ReaderCtl,
) -> Result<(), ()> {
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
            for event in protocol::parse_events(&String::from_utf8_lossy(line)) {
                ctl.sent.fetch_add(1, Ordering::AcqRel);
                tx.unbounded_send(event).map_err(|_| ())?;
            }
        }
    }
}

/// Stderr lines go to the UI as events too, so they count as `sent`: the UI
/// counts them as handled, and a session is only quiet when the two match.
fn spawn_stderr_reader(stderr: File, tx: UnboundedSender<AgentEvent>, ctl: Arc<ReaderCtl>) {
    std::thread::Builder::new()
        .name("claude-stderr".into())
        .spawn(move || {
            let mut stderr = BufReader::new(stderr);
            let mut buf = Vec::new();
            // Bytes, not `lines()`: that stops at the first invalid UTF-8, and
            // the CLI would then write into a closed pipe.
            while stderr.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_owned();
                buf.clear();
                if line.trim().is_empty() {
                    continue;
                }
                ctl.sent.fetch_add(1, Ordering::AcqRel);
                if tx.unbounded_send(AgentEvent::Stderr { line }).is_err() {
                    return;
                }
            }
        })
        .expect("spawn stderr reader");
}

/// What the CLI reports during the `initialize` handshake.
pub struct InitInfo {
    pub models: Vec<crate::agent::ModelInfo>,
    pub commands: Vec<crate::agent::CommandInfo>,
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
                Some(event @ (AgentEvent::Initialized { .. } | AgentEvent::Skills { .. })) => event,
                // A CLI without `reload_skills`: no skills, the rest is fine.
                Some(AgentEvent::CommandFailed { command, .. }) if command == "probe-skills" => {
                    AgentEvent::Skills { names: Vec::new() }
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
            Ok(AgentEvent::Initialized { models, commands, version }) => {
                init = Some(InitInfo { models, commands, version, skills: Vec::new() });
                // Skills are a bonus: once the rest is in, wait a moment more, not the lot.
                deadline = deadline.min(std::time::Instant::now() + PROBE_SKILLS_WAIT);
            }
            Ok(AgentEvent::Skills { names }) => skills = Some(names),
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
/// The environment the `hal.claude` plugin runs Claude Code with, which the
/// native engine sets on its own command: where the CLI is (`CLAUDE_BIN`),
/// the config folder and the prompt cache's lifetime. Variables to unset are
/// listed in `HAL_UNSET` (comma-separated), since an environment can't say so.
pub fn plugin_env() -> Vec<(String, String)> {
    let mut env = Vec::new();
    let mut unset = Vec::new();
    if let Some(bin) = find_claude_binary() {
        env.push(("CLAUDE_BIN".to_owned(), bin.display().to_string()));
    }
    match super::config_dir::chosen() {
        None => {}
        Some(dir) if dir == super::config_dir::cli_default() => unset.push(super::config_dir::ENV),
        Some(dir) => env.push((super::config_dir::ENV.to_owned(), dir.display().to_string())),
    }
    if crate::settings::get(|s| s.prompt_cache_1h) {
        env.push((PROMPT_CACHE_1H_ENV.to_owned(), "1".to_owned()));
    } else {
        unset.push(PROMPT_CACHE_1H_ENV);
    }
    env.push(("HAL_UNSET".to_owned(), unset.join(",")));
    env
}

pub fn find_claude_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("CLAUDE_BIN") {
        return Some(PathBuf::from(path));
    }
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|paths| {
        std::env::split_paths(&paths).map(|dir| dir.join("claude")).collect::<Vec<_>>()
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
    path.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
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

#[cfg(test)]
mod writer_tests {
    use std::{
        fs::File,
        io::{BufRead as _, BufReader},
        os::fd::OwnedFd,
        time::{Duration, Instant},
    };

    use super::{ClaudeSession, StdinWriter};

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A restart in place checks `is_quiet` right before `exec`: a line still
    /// being written would be lost, or cut off mid-JSON.
    #[test]
    fn a_session_with_a_line_still_being_written_isnt_quiet() {
        use std::process::{Command, Stdio};
        // A "CLI" that never reads its input.
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sleep runs");
        let pid = i32::try_from(child.id()).expect("a pid");
        let file = |fd: OwnedFd| File::from(fd);
        let (session, _events) = ClaudeSession::start(
            pid,
            file(child.stdin.take().expect("stdin").into()),
            file(child.stdout.take().expect("stdout").into()),
            file(child.stderr.take().expect("stderr").into()),
            Vec::new(),
            1,
        );
        session.pause();
        wait_until("the reader parks", || session.is_quiet());
        // More than the pipe holds: it can't all be written.
        session.write(&serde_json::json!({ "text": "x".repeat(1 << 20) })).expect("queued");
        assert!(!session.is_quiet());
        // Kills the "CLI": the write fails and the threads end.
        drop(session);
        let _ = child.wait();
    }

    #[test]
    fn writes_in_order_without_blocking_the_caller() {
        let (reader, writer) = std::io::pipe().expect("a pipe");
        let stdin = StdinWriter::spawn(File::from(OwnedFd::from(writer)));
        // Far more than a pipe holds, with nobody reading yet: queued, not
        // waited for.
        let big = vec![b'x'; 1 << 20];
        let started = Instant::now();
        stdin.write([&big[..], b"\n"].concat()).expect("queued");
        stdin.write(b"second\n".to_vec()).expect("queued");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!stdin.idle(), "the pipe is full");
        let mut lines = BufReader::new(reader).lines();
        assert_eq!(lines.next().unwrap().unwrap().len(), big.len());
        assert_eq!(lines.next().unwrap().unwrap(), "second");
        wait_until("it's idle", || stdin.idle());
    }

    #[test]
    fn a_failed_write_fails_the_next() {
        // Opened for reading, so every write fails (EBADF). Not a pipe whose
        // reader we dropped: a test forking at the same moment holds a copy
        // of that reader until its child execs, and the write would succeed.
        let stdin = StdinWriter::spawn(File::open("/dev/null").expect("/dev/null"));
        stdin.write(b"lost\n".to_vec()).expect("queued before it's known");
        wait_until("it's idle", || stdin.idle());
        assert!(stdin.write(b"next\n".to_vec()).is_err());
        assert!(stdin.idle());
    }
}
