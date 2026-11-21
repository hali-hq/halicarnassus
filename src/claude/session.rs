//! A long-lived `claude -p` child process speaking stream-json over stdio.
//!
//! One process per conversation thread. User turns, permission decisions and
//! control requests (interrupt, model/mode changes) are written to stdin as
//! NDJSON; stdout is parsed on a background OS thread and forwarded to the UI
//! over an unbounded channel.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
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
    /// Appended to Claude Code's system prompt (`--append-system-prompt`).
    pub append_system_prompt: Option<String>,
    /// Session-only Claude Code plugins (`--plugin-dir`).
    pub plugin_dirs: Vec<PathBuf>,
    /// Extra environment for the CLI (and so for its tools).
    pub env: Vec<(String, String)>,
}

pub struct ClaudeSession {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    next_request: AtomicU64,
}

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
        if let Some(model) = &config.model {
            cmd.args(["--model", model]);
        }
        if let Some(effort) = &config.effort {
            cmd.args(["--effort", effort]);
        }
        if let Some(session_id) = &config.resume {
            cmd.args(["--resume", session_id]);
        }
        if let Some(prompt) = &config.append_system_prompt {
            cmd.args(["--append-system-prompt", prompt]);
        }
        for dir in &config.plugin_dirs {
            cmd.arg("--plugin-dir").arg(dir);
        }
        super::config_dir::apply_env(&mut cmd);
        cmd.envs(config.env.iter().map(|(k, v)| (k, v)));
        cmd.current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to start {}", bin.display()))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let stderr = child.stderr.take().context("no stderr")?;

        let (tx, rx) = unbounded();
        let child = Arc::new(Mutex::new(child));

        spawn_stdout_reader(stdout, tx.clone(), child.clone());
        spawn_stderr_reader(stderr, tx);

        let session = ClaudeSession {
            stdin: Arc::new(Mutex::new(stdin)),
            child,
            next_request: AtomicU64::new(1),
        };
        session.control("initialize", json!({ "subtype": "initialize" }))?;
        Ok((session, rx))
    }

    /// Send a user turn made of content blocks (text and/or images).
    pub fn send_user_content(&self, content: Vec<Value>) -> Result<()> {
        self.write(&protocol::user_message(content))
    }

    pub fn interrupt(&self) -> Result<()> {
        self.control("interrupt", json!({ "subtype": "interrupt" }))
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
        // If the lock is held, the reader thread is already reaping the exited child.
        if let Ok(mut child) = self.child.try_lock() {
            let _ = child.kill();
        }
    }
}

fn spawn_stdout_reader(
    stdout: impl std::io::Read + Send + 'static,
    tx: UnboundedSender<ClaudeEvent>,
    child: Arc<Mutex<Child>>,
) {
    std::thread::Builder::new()
        .name("claude-stdout".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(event) = protocol::parse_line(&line)
                    && tx.unbounded_send(event).is_err()
                {
                    return; // UI side went away.
                }
            }
            let code = child
                .lock()
                .ok()
                .and_then(|mut c| c.wait().ok())
                .and_then(|status| status.code());
            let _ = tx.unbounded_send(ClaudeEvent::Exited { code });
        })
        .expect("spawn stdout reader");
}

fn spawn_stderr_reader(stderr: impl std::io::Read + Send + 'static, tx: UnboundedSender<ClaudeEvent>) {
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
}

/// Start the CLI in `cwd` just long enough to read its `initialize` response
/// (models, slash commands, version). No API request is made. Blocking.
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
    let request = protocol::control_request("probe", json!({ "subtype": "initialize" }));
    writeln!(stdin, "{}", serde_json::to_string(&request)?)?;
    stdin.flush()?;

    // Read on a helper thread so a wedged CLI can't hang us forever.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(ClaudeEvent::Initialized {
                models,
                commands,
                version,
            }) = protocol::parse_line(&line)
            {
                let _ = tx.send(InitInfo {
                    models,
                    commands,
                    version,
                });
                return;
            }
        }
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(20));
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result.map_err(|_| anyhow!("timed out waiting for the CLI to initialize"))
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
