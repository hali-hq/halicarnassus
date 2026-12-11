//! Keeping a provider's agent CLI up to date with its own `update` command.
//!
//! The CLIs update themselves only from their own terminal UI, which the
//! app never runs, so the provider runs `<cli> update` for them: once at
//! launch when a day has passed since the last run, then once a day, and
//! when the user clicks Update now in Settings. A session already running
//! keeps the binary it started with; new ones start on the update.
//!
//! The provider owns one [`CliUpdate`] and wires it up:
//!
//! - in `init`, call [`CliUpdate::init`];
//! - in `handle`, pass timers to [`CliUpdate::timer`] and the
//!   [`ACTION`] click to [`CliUpdate::run`];
//! - in `on_host_event`, pass [`PROCESS`]'s exit to [`CliUpdate::exited`]
//!   before any arm that forgets processes it doesn't know;
//! - in its Settings page, draw [`CliUpdate::section`] while it's on.

use crate::{
    El, NotificationLevel, NotificationSpec, Styled, button, div, host, icon,
    process::{self, Output, Spawn},
    settings_heading, spinner, text, timer_token,
};

/// The process an update runs as.
pub const PROCESS: &str = "cli-update";
/// The Settings button's action.
pub const ACTION: &str = "cli-update";
/// The Settings search key of the section ([`CliUpdate::section`]).
pub const SETTING: &str = "cli-update";

/// When the last automatic or manual run started, in Unix seconds.
const LAST_RUN_KEY: &str = "cli-update-at";
/// The version the last run found.
const VERSION_KEY: &str = "cli-version";
const DAY_SECS: u64 = 24 * 60 * 60;
/// The wait after launch before a due run, so it doesn't compete with startup.
const LAUNCH_DELAY_SECS: u64 = 60;
/// How long an update may run before it's stopped.
const LIMIT_MS: u32 = 10 * 60 * 1000;
/// Marks the script's version lines in its output.
const BEFORE: &str = "@@hal-cli-before ";
const AFTER: &str = "@@hal-cli-after ";

/// One provider's CLI updates.
#[derive(Debug, Default)]
pub struct CliUpdate {
    /// What to call it, e.g. `Codex`.
    name: &'static str,
    /// The command the user knows it by, e.g. `codex`.
    command: &'static str,
    /// A shell script that prints the CLI's path, or exits non-zero.
    locate: &'static str,
    /// The timer this instance armed: an earlier instance's fires too.
    timer: Option<String>,
    /// The timer that stops a running update that takes too long.
    deadline: Option<String>,
    /// An update is running.
    running: bool,
    /// The version the last run found.
    version: Option<String>,
    /// Why the last run failed.
    error: Option<String>,
}

impl CliUpdate {
    /// For the CLI called `name` that the user runs as `command`, found by
    /// the shell script `locate` (it prints the CLI's path).
    pub fn new(name: &'static str, command: &'static str, locate: &'static str) -> Self {
        Self { name, command, locate, ..Self::default() }
    }

    /// Arm the next run: a minute from now if a day has passed since the
    /// last one, else when it's a day old. Pick up an update an earlier
    /// instance started: still running, or finished while none was loaded.
    pub fn init(&mut self) {
        self.version = host::kv_get(VERSION_KEY).filter(|v| !v.is_empty());
        match process::info(PROCESS) {
            Some(info) if info.running => {
                self.running = true;
                self.arm_deadline();
            }
            Some(info) => self.exited(info.exit_code),
            None => {}
        }
        let last = host::kv_get(LAST_RUN_KEY).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let wait = last.saturating_add(DAY_SECS).saturating_sub(host::now()).max(LAUNCH_DELAY_SECS);
        self.arm(wait);
    }

    fn arm(&mut self, secs: u64) {
        let token = timer_token("cli-update");
        host::set_timer(u32::try_from(secs.saturating_mul(1000)).unwrap_or(u32::MAX), &token);
        self.timer = Some(token);
    }

    fn arm_deadline(&mut self) {
        let token = timer_token("cli-update");
        host::set_timer(LIMIT_MS, &token);
        self.deadline = Some(token);
    }

    /// A timer: whether it was this one's. The daily one updates now if
    /// `enabled` (the provider is on); the deadline stops an update that
    /// has run too long.
    pub fn timer(&mut self, token: &str, enabled: bool) -> bool {
        if self.deadline.as_deref() == Some(token) {
            if self.running {
                process::kill(PROCESS);
            }
            return true;
        }
        if self.timer.as_deref() != Some(token) {
            return token.starts_with("cli-update:");
        }
        if enabled && !self.running {
            self.run();
        } else {
            self.arm(DAY_SECS);
        }
        true
    }

    /// Run the update now, unless one is running. The next daily run is a
    /// day after this one.
    pub fn run(&mut self) {
        if self.running {
            return;
        }
        self.arm(DAY_SECS);
        host::kv_set(LAST_RUN_KEY, Some(&host::now().to_string()));
        process::forget(PROCESS);
        match Spawn::sh(&script(self.locate)).cwd(&process::temp_dir()).start(PROCESS) {
            Ok(()) => {
                self.running = true;
                self.error = None;
                self.arm_deadline();
            }
            Err(err) => self.error = Some(format!("Couldn't run {} update: {err}", self.command)),
        }
        host::request_render();
    }

    /// The update ([`PROCESS`]) exited: say what changed, if anything, or
    /// why it failed.
    pub fn exited(&mut self, code: Option<i32>) {
        self.running = false;
        let out = Output::new(PROCESS).read_string();
        process::forget(PROCESS);
        let found = Outcome::parse(&out, code);
        if let Some(after) = &found.after {
            host::kv_set(VERSION_KEY, Some(after));
            self.version = Some(after.clone());
        }
        match found.result {
            Verdict::Missing => {}
            Verdict::Failed(why) => {
                let why = format!("{} update failed: {why}", self.command);
                self.toast(
                    NotificationLevel::Error,
                    format!("Couldn't update the {} CLI", self.name),
                    Some(why.clone()),
                );
                self.error = Some(why);
            }
            Verdict::Done => {
                if let (Some(before), Some(after)) = (&found.before, &found.after)
                    && before != after
                {
                    self.toast(
                        NotificationLevel::Success,
                        format!("{} CLI updated to {after}", self.name),
                        Some(format!("It was {before}. New sessions use the new version.")),
                    );
                }
            }
        }
        host::request_render();
    }

    fn toast(&self, level: NotificationLevel, title: String, body: Option<String>) {
        let spec = NotificationSpec {
            key: format!("cli-update:{}", self.command),
            kind: "provider.cli-update".into(),
            level,
            title,
            body,
            ..Default::default()
        };
        if let Err(err) = host::notify(&spec) {
            host::log(&format!("[{}] couldn't notify about the update: {err}", self.command));
        }
    }

    /// The Settings section: the version, an Update now button and why the
    /// last run failed. `hl`: the setting Settings' search opened.
    pub fn section(&self, hl: Option<&str>) -> El {
        let said = match (self.running, &self.version) {
            (true, _) => format!("Updating the {} CLI…", self.name),
            (false, Some(v)) => format!("{} CLI {v}", self.name),
            (false, None) => format!("{} CLI: version not checked yet", self.name),
        };
        let row = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(if self.running {
                spinner()
            } else {
                icon("refresh").size(14.).text_color("text-muted")
            })
            .child(text(said).flex_1().min_w_0().text_sm())
            .when(!self.running, |d| d.child(button("Update now").on_click(ACTION)));
        div()
            .flex_col()
            .gap(10.)
            .child(settings_heading("CLI updates", hl == Some(SETTING)))
            .child(
                text(format!(
                    "The app runs `{} update` when it starts and once a day. Running sessions \
                     keep their version; new sessions use the update.",
                    self.command
                ))
                .text_xs()
                .text_color("text-muted"),
            )
            .child(row)
            .when_some(self.error.clone(), |d, why| {
                d.child(text(why).text_xs().text_color("warning"))
            })
    }
}

/// The update script: finds the CLI (exit 127 if it's not there), then
/// prints its version, runs its update and prints its version again.
fn script(locate: &str) -> String {
    format!(
        r#"bin=$({locate}) || exit 127
before=$("$bin" --version 2>/dev/null </dev/null)
"$bin" update </dev/null 2>&1
code=$?
printf '\n{BEFORE}%s\n{AFTER}%s\n' "$before" "$("$bin" --version 2>/dev/null </dev/null)"
exit $code"#
    )
}

/// What a run's output says.
#[derive(Debug, PartialEq)]
struct Outcome {
    before: Option<String>,
    after: Option<String>,
    result: Verdict,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    /// The CLI isn't installed: nothing to say.
    Missing,
    /// The update failed, for this reason.
    Failed(String),
    Done,
}

impl Outcome {
    fn parse(out: &str, code: Option<i32>) -> Self {
        let marked =
            |mark: &str| out.lines().rev().find_map(|l| l.strip_prefix(mark)).and_then(version);
        let (before, after) = (marked(BEFORE), marked(AFTER));
        let result = match code {
            Some(0) => Verdict::Done,
            Some(127) => Verdict::Missing,
            _ => {
                let last = out
                    .lines()
                    .map(str::trim)
                    .rfind(|l| !l.is_empty() && !l.starts_with("@@hal-cli-"));
                Verdict::Failed(match (last, code) {
                    (Some(line), _) => line.to_owned(),
                    (None, Some(code)) => format!("it exited with code {code}"),
                    (None, None) => "it was stopped".to_owned(),
                })
            }
        };
        Self { before, after, result }
    }
}

/// The version in a `--version` line: its first word that starts with a
/// digit (`codex-cli 0.177.1` → `0.177.1`, `2.1.3 (Claude Code)` → `2.1.3`),
/// else the whole line.
fn version(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let word = line.split_whitespace().find(|w| w.starts_with(|c: char| c.is_ascii_digit()));
    Some(word.unwrap_or(line).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(before: &str, body: &str, after: &str) -> String {
        format!("{body}\n{BEFORE}{before}\n{AFTER}{after}\n")
    }

    /// Runs [`script`] on a fake CLI whose `update` does `update` (shell).
    fn run_fake(name: &str, update: &str) -> Outcome {
        let dir =
            std::env::temp_dir().join(format!("hal-cli-update-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake");
        let version = dir.join("version");
        std::fs::write(&version, "fake-cli 1.0.0").unwrap();
        let body = format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) cat '{v}';;\nupdate) {update};;\nesac\n",
            v = version.display()
        );
        std::fs::write(&bin, body).unwrap();
        let locate = format!("printf %s '{}'", bin.display());
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("chmod +x '{}' && {}", bin.display(), script(&locate))])
            .current_dir(&dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        Outcome::parse(&String::from_utf8_lossy(&out.stdout), out.status.code())
    }

    #[test]
    fn the_script_reports_a_new_version() {
        let found = run_fake("new", "echo Updating; printf 'fake-cli 1.1.0' > version");
        assert_eq!(found.before.as_deref(), Some("1.0.0"));
        assert_eq!(found.after.as_deref(), Some("1.1.0"));
        assert_eq!(found.result, Verdict::Done);
    }

    #[test]
    fn the_script_reports_a_failed_update() {
        let found = run_fake("fail", "echo 'no network' >&2; exit 2");
        assert_eq!(found.result, Verdict::Failed("no network".into()));
        assert_eq!(found.after.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn the_script_says_a_cli_that_isnt_there_is_missing() {
        let out =
            std::process::Command::new("/bin/sh").args(["-c", &script("exit 1")]).output().unwrap();
        assert_eq!(out.status.code(), Some(127));
        assert_eq!(
            Outcome::parse(&String::from_utf8_lossy(&out.stdout), out.status.code()).result,
            Verdict::Missing
        );
    }

    #[test]
    fn reads_versions_from_each_cli() {
        assert_eq!(version("codex-cli 0.177.1").as_deref(), Some("0.177.1"));
        assert_eq!(version("2.1.3 (Claude Code)").as_deref(), Some("2.1.3"));
        assert_eq!(version("1.5.29").as_deref(), Some("1.5.29"));
        assert_eq!(version("nightly").as_deref(), Some("nightly"));
        assert_eq!(version("  "), None);
    }

    #[test]
    fn a_new_version_is_done_with_both_versions() {
        let found = Outcome::parse(&out("codex-cli 0.1.0", "Updated.", "codex-cli 0.2.0"), Some(0));
        assert_eq!(found.before.as_deref(), Some("0.1.0"));
        assert_eq!(found.after.as_deref(), Some("0.2.0"));
        assert_eq!(found.result, Verdict::Done);
    }

    #[test]
    fn a_missing_cli_says_nothing() {
        assert_eq!(Outcome::parse("", Some(127)).result, Verdict::Missing);
    }

    #[test]
    fn a_failure_gives_the_last_line_it_printed() {
        let found = Outcome::parse(&out("1.0", "Checking…\nnetwork unreachable\n", "1.0"), Some(1));
        assert_eq!(found.result, Verdict::Failed("network unreachable".into()));
        assert_eq!(found.after.as_deref(), Some("1.0"));
    }

    #[test]
    fn a_silent_failure_gives_its_exit_code() {
        assert_eq!(
            Outcome::parse(&out("", "", ""), Some(3)).result,
            Verdict::Failed("it exited with code 3".into())
        );
        assert_eq!(Outcome::parse("", None).result, Verdict::Failed("it was stopped".into()));
    }
}
