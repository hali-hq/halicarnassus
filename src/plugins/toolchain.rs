//! The Rust toolchain plugins are built with.
//!
//! Plugins only need `rustc`, `cargo` and the `wasm32-wasip2` target: the SDK
//! has no build scripts or proc macros, so nothing is compiled or linked for
//! the Mac and Xcode isn't needed. Halicarnassus uses, in order:
//!
//! 1. its own private toolchain in `<data dir>/toolchain` (installed with one
//!    click from the Plugins panel: rustup's minimal profile plus the wasm
//!    target, minus the Mac's standard library — about 425 MB on disk,
//!    touching nothing outside that folder), or
//! 2. the user's Rust, if it has the wasm target.

use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use gpui::{App, AppContext as _, BorrowAppContext as _, Global};

use super::registry;
use crate::store;

const WASM_TARGET: &str = "wasm32-wasip2";

#[derive(Clone, Debug)]
pub struct Toolchain {
    pub cargo: PathBuf,
    /// Extra environment for cargo (RUSTUP_HOME etc. for the private one).
    pub env: Vec<(String, OsString)>,
    pub managed: bool,
    pub version: String,
}

impl Toolchain {
    /// A `cargo` command set up to use this toolchain.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.cargo);
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }

    /// The same, as a shell line (for Claude threads working on plugins).
    pub fn shell_prefix(&self) -> String {
        let mut parts: Vec<String> = self
            .env
            .iter()
            .filter(|(k, _)| k != "PATH")
            .map(|(k, v)| format!("{k}={}", shell_quote(&v.to_string_lossy())))
            .collect();
        parts.push(shell_quote(&self.cargo.display().to_string()));
        parts.join(" ")
    }
}

/// `s` as one shell word: as it is when that's safe, else single-quoted.
pub(super) fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:".contains(c)) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[derive(Clone, Debug)]
pub enum State {
    /// Initial startup detection is still running off the main thread.
    Detecting,
    Ready(Toolchain),
    Missing(String),
    Installing(String),
    Failed(String),
}

pub struct ToolchainStatus {
    pub state: State,
    /// Waiters blocked on initial startup detection ([`wait`]).
    waiters: Vec<futures::channel::oneshot::Sender<Option<Toolchain>>>,
    /// Bumped whenever [`set`] changes state, so a late startup detection never
    /// overwrites an `install` or `uninstall` started before it finished.
    generation: u64,
}

impl Global for ToolchainStatus {}

pub fn current(cx: &App) -> Option<Toolchain> {
    match &cx.try_global::<ToolchainStatus>()?.state {
        State::Ready(t) => Some(t.clone()),
        _ => None,
    }
}

/// Wait for initial startup detection to finish if it is still running, then
/// return the current toolchain (if ready).
pub async fn wait(cx: &mut gpui::AsyncApp) -> Option<Toolchain> {
    let pending = cx.update(|cx| {
        if !cx.has_global::<ToolchainStatus>() {
            return Ok(None);
        }
        let status = cx.global_mut::<ToolchainStatus>();
        if matches!(status.state, State::Detecting) {
            let (tx, rx) = futures::channel::oneshot::channel();
            status.waiters.push(tx);
            Err(rx)
        } else {
            Ok(match &status.state {
                State::Ready(t) => Some(t.clone()),
                _ => None,
            })
        }
    });
    match pending {
        Ok(toolchain) => toolchain,
        Err(rx) => rx.await.ok().flatten(),
    }
}

pub fn managed_dir() -> PathBuf {
    store::data_dir().join("toolchain")
}

fn managed_env(dir: &Path) -> Vec<(String, OsString)> {
    let cargo_bin = dir.join("cargo/bin");
    let mut path = OsString::from(cargo_bin.as_os_str());
    if let Some(existing) = std::env::var_os("PATH") {
        path.push(":");
        path.push(existing);
    }
    vec![
        ("RUSTUP_HOME".into(), dir.join("rustup").into_os_string()),
        ("CARGO_HOME".into(), dir.join("cargo").into_os_string()),
        ("RUSTUP_TOOLCHAIN".into(), "stable".into()),
        ("PATH".into(), path),
    ]
}

/// Does this cargo's rustc have the wasm target installed?
fn check(cargo: &Path, env: &[(String, OsString)]) -> Result<String, String> {
    let rustc = cargo.with_file_name("rustc");
    let run = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new(&rustc);
        command.args(args);
        for (k, v) in env {
            command.env(k, v);
        }
        let output = command.output().map_err(|e| format!("couldn't run rustc: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let sysroot = run(&["--print", "sysroot"])?;
    if !Path::new(&sysroot).join("lib/rustlib").join(WASM_TARGET).exists() {
        return Err(format!("Rust is installed but lacks the {WASM_TARGET} target"));
    }
    let version = run(&["--version"])?;
    Ok(version.split_whitespace().nth(1).unwrap_or(&version).to_owned())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain([home.join(".cargo/bin")])
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Find a usable toolchain (private first, then the user's). Blocking.
pub fn detect() -> State {
    let dir = managed_dir();
    let managed_cargo = dir.join("cargo/bin/cargo");
    if managed_cargo.exists() {
        let env = managed_env(&dir);
        match check(&managed_cargo, &env) {
            Ok(version) => {
                return State::Ready(Toolchain {
                    cargo: managed_cargo,
                    env,
                    managed: true,
                    version,
                });
            }
            Err(err) => log!("[toolchain] private toolchain unusable: {err}"),
        }
    }
    // Testing hook: behave as if the user had no Rust of their own.
    if std::env::var_os("HAL_NO_SYSTEM_RUST").is_some() {
        return State::Missing("No Rust toolchain found".into());
    }
    match find_on_path("cargo") {
        Some(cargo) => match check(&cargo, &[]) {
            Ok(version) => {
                State::Ready(Toolchain { cargo, env: Vec::new(), managed: false, version })
            }
            Err(reason) => State::Missing(reason),
        },
        None => State::Missing("No Rust toolchain found".into()),
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(ToolchainStatus { state: State::Detecting, waiters: Vec::new(), generation: 0 });
    cx.spawn(async move |cx| {
        let state = cx
            .background_spawn(async {
                std::panic::catch_unwind(detect).unwrap_or_else(|_| {
                    State::Failed("Checking for a Rust toolchain failed unexpectedly.".into())
                })
            })
            .await;
        cx.update(|cx| finish_detect(state, cx));
    })
    .detach();
}

fn notify_waiters(status: &mut ToolchainStatus) {
    let current = match &status.state {
        State::Ready(t) => Some(t.clone()),
        _ => None,
    };
    for waiter in status.waiters.drain(..) {
        // The waiter may have been cancelled; ignore a closed receiver.
        drop(waiter.send(current.clone()));
    }
}

fn finish_detect(state: State, cx: &mut App) {
    let applied = cx.update_global::<ToolchainStatus, _>(|status, _| {
        if status.generation != 0 {
            notify_waiters(status);
            return false;
        }
        if let State::Ready(t) = &state {
            log!(
                "[toolchain] Rust {} ({})",
                t.version,
                if t.managed { "private" } else { "yours" }
            );
        }
        status.state = state;
        status.generation += 1;
        notify_waiters(status);
        true
    });
    if applied {
        if cx.has_global::<registry::PluginRegistry>() {
            super::skill::write(cx);
        }
        registry::bump_epoch(cx);
    }
}

fn set(state: State, cx: &mut App) {
    if cx.has_global::<ToolchainStatus>() {
        let status = cx.global_mut::<ToolchainStatus>();
        status.state = state;
        status.generation += 1;
        if !matches!(status.state, State::Detecting) {
            notify_waiters(status);
        }
    } else {
        cx.set_global(ToolchainStatus { state, waiters: Vec::new(), generation: 1 });
    }
    // The skill quotes the build command, which depends on the toolchain.
    if cx.has_global::<registry::PluginRegistry>() {
        super::skill::write(cx);
    }
    registry::bump_epoch(cx);
}

/// Install the private toolchain: rustup-init with the minimal profile and
/// the wasm target, into `<data dir>/toolchain`. Progress shows in the status.
pub fn install(cx: &mut App) {
    if matches!(cx.global::<ToolchainStatus>().state, State::Installing(_)) {
        return;
    }
    set(State::Installing("Downloading rustup…".into()), cx);
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let result = run_install(&tx);
        let _ = tx.send(match result {
            Ok(()) => Ok(String::new()),
            Err(err) => Err(err),
        });
    });
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let mut finished = None;
            let mut last = None;
            while let Ok(message) = rx.try_recv() {
                match message {
                    Ok(line) if !line.is_empty() => last = Some(line),
                    Ok(_) => finished = Some(Ok(())),
                    Err(err) => finished = Some(Err(err)),
                }
            }
            if let Some(line) = last {
                cx.update(|cx| set(State::Installing(line), cx));
            }
            match finished {
                None => {}
                Some(Ok(())) => {
                    // It runs the new rustc: not on the main thread.
                    let state = cx.background_spawn(async { detect() }).await;
                    cx.update(|cx| {
                        let ready = matches!(state, State::Ready(_));
                        set(state, cx);
                        if ready {
                            // Build whatever was waiting for a compiler, and
                            // verify merges that were waiting for one.
                            super::manager::reload_all(cx);
                            super::manager::recheck_updates(cx);
                        }
                    });
                    break;
                }
                Some(Err(err)) => {
                    cx.update(|cx| set(State::Failed(err), cx));
                    break;
                }
            }
        }
    })
    .detach();
}

fn run_install(progress: &std::sync::mpsc::Sender<Result<String, String>>) -> Result<(), String> {
    let dir = managed_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
    let triple = match std::env::consts::ARCH {
        "aarch64" => "aarch64-apple-darwin",
        "x86_64" => "x86_64-apple-darwin",
        other => return Err(format!("unsupported architecture {other}")),
    };
    let init = dir.join("rustup-init");
    let url = format!("https://static.rust-lang.org/rustup/dist/{triple}/rustup-init");
    let status = Command::new("/usr/bin/curl")
        .args(["--proto", "=https", "--tlsv1.2", "-fsSL", "-o"])
        .arg(&init)
        .arg(&url)
        .status()
        .map_err(|e| format!("couldn't run curl: {e}"))?;
    if !status.success() {
        return Err(format!("downloading {url} failed ({status})"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&init, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("couldn't make rustup-init executable: {e}"))?;
    }
    let _ = progress.send(Ok("Installing Rust (minimal) and the WebAssembly target…".into()));
    let mut command = Command::new(&init);
    command
        .args(["-y", "--no-modify-path", "--profile", "minimal", "--default-toolchain", "stable"])
        .args(["--target", WASM_TARGET])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in managed_env(&dir) {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| format!("couldn't run rustup-init: {e}"))?;
    // The last lines of rustup's output, for the error if it fails.
    const TAIL_LINES: usize = 12;
    let mut tail = VecDeque::with_capacity(TAIL_LINES + 1);
    if let Some(stderr) = child.stderr.take() {
        // rustup redraws progress with carriage returns; report whole steps.
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            let line = line.rsplit('\r').next().unwrap_or("").trim().to_owned();
            if line.is_empty() {
                continue;
            }
            let _ = progress.send(Ok(line.trim_start_matches("info: ").to_owned()));
            tail.push_back(line);
            if tail.len() > TAIL_LINES {
                tail.pop_front();
            }
        }
    }
    let status = child.wait().map_err(|e| format!("rustup-init: {e}"))?;
    let _ = std::fs::remove_file(&init);
    if !status.success() {
        return Err(format!(
            "rustup-init failed ({status}):\n{}",
            tail.make_contiguous().join("\n")
        ));
    }
    // The Mac's own standard library (~160 MB) is only needed to compile code
    // for the Mac, which plugin builds never do.
    let _ = progress.send(Ok("Trimming what plugins don't need…".into()));
    let mut trim = Command::new(dir.join("cargo/bin/rustup"));
    trim.args(["component", "remove", &format!("rust-std-{triple}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in managed_env(&dir) {
        trim.env(key, value);
    }
    let _ = trim.status();
    Ok(())
}

/// Remove the private toolchain.
pub fn uninstall(cx: &mut App) {
    let dir = managed_dir();
    set(State::Installing("Removing the private toolchain…".into()), cx);
    cx.spawn(async move |cx| {
        // Finding the Rust that's left runs it: also off the main thread.
        let state = cx
            .background_spawn(async move {
                match std::fs::remove_dir_all(dir) {
                    Ok(()) => detect(),
                    Err(err) => State::Failed(format!("Couldn't remove it: {err}")),
                }
            })
            .await;
        cx.update(|cx| set(state, cx));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_toolchain(version: &str) -> Toolchain {
        Toolchain {
            cargo: PathBuf::from("/usr/bin/cargo"),
            env: Vec::new(),
            managed: false,
            version: version.into(),
        }
    }

    #[gpui::test]
    async fn wait_resolves_after_startup_detect_finishes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(ToolchainStatus {
                state: State::Detecting,
                waiters: Vec::new(),
                generation: 0,
            });
        });

        let waiter = cx.spawn(async |mut cx| wait(&mut cx).await);
        cx.run_until_parked();

        cx.update(|cx| {
            finish_detect(State::Ready(fake_toolchain("1.99.0")), cx);
        });

        let found = waiter.await.expect("waiter should receive detected toolchain");
        assert_eq!(found.version, "1.99.0");

        let immediate = cx.spawn(async |mut cx| wait(&mut cx).await).await;
        assert_eq!(immediate.expect("already ready").version, "1.99.0");
    }

    #[gpui::test]
    async fn late_detect_does_not_overwrite_newer_state(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(ToolchainStatus {
                state: State::Detecting,
                waiters: Vec::new(),
                generation: 0,
            });
            // User clicked Install before startup detection finished.
            set(State::Installing("Downloading…".into()), cx);
            // Late startup detection finishes afterward and must not clobber Installing.
            finish_detect(State::Missing("No Rust".into()), cx);
            assert!(matches!(cx.global::<ToolchainStatus>().state, State::Installing(_)));
        });
    }
}
