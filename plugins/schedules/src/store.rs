//! What's kept on disk (`host::kv_*`): the schedules, their runs, and
//! whether everything is paused.

use hal_sdk::{json::Persist, *};

const SCHEDULES_KEY: &str = "schedules";
const RUNS_KEY: &str = "runs";
const PAUSED_KEY: &str = "paused";
/// Runs remembered per schedule (the threads themselves are kept or archived
/// by `keep`).
pub const HISTORY: usize = 30;
/// Run threads kept in the sidebar per schedule unless it says otherwise.
pub const DEFAULT_KEEP: u32 = 10;

/// One schedule: a prompt, where and how it runs, and when.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    /// What the user typed: a short form or a cron expression (see
    /// [`crate::cron::parse_when`]).
    pub when: String,
    pub cwd: String,
    pub prompt: String,
    /// A model alias or id; `<provider>:<model>` runs on another provider.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Mode,
    /// Each run in a new git worktree of `cwd`'s repository.
    pub worktree: bool,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
    /// Run threads kept in the sidebar; older ones are archived.
    pub keep: u32,
    /// Runs left before it stops by itself; None: no limit.
    pub remaining: Option<u32>,
    /// It stops by itself after this (unix seconds); None: never.
    pub until: Option<u64>,
    /// A run missed by more than a day (the app closed, the Mac asleep) is
    /// logged and skipped rather than caught up.
    pub skip_late: bool,
    pub enabled: bool,
    /// Why it stopped by itself (ran its count, past its end date).
    pub ended: Option<String>,
    pub created: u64,
    /// The last time it was due and handled (or made, or resumed): the next
    /// run is the first time after this.
    pub anchor: u64,
    /// The thread its runs nest under in the sidebar (titled with its name).
    pub header: Option<String>,
}
persist!(Schedule {
    id,
    name,
    when,
    cwd,
    prompt,
    model,
    effort,
    mode,
    worktree,
    allow,
    deny,
    ask,
    keep,
    remaining,
    until,
    skip_late,
    enabled,
    ended,
    created,
    anchor,
    header,
});

impl Schedule {
    pub fn rules(&self) -> PermissionRules {
        PermissionRules {
            allow: self.allow.clone(),
            deny: self.deny.clone(),
            ask: self.ask.clone(),
        }
    }
}

/// The permission mode run threads start in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Auto,
    AcceptEdits,
    FullAccess,
    Plan,
    Ask,
}
persist_enum!(Mode { Auto, AcceptEdits, FullAccess, Plan, Ask });

impl Mode {
    pub const ALL: [Mode; 5] =
        [Mode::Auto, Mode::AcceptEdits, Mode::FullAccess, Mode::Plan, Mode::Ask];

    pub fn wit(self) -> PermissionMode {
        match self {
            Mode::Auto => PermissionMode::Auto,
            Mode::AcceptEdits => PermissionMode::AcceptEdits,
            Mode::FullAccess => PermissionMode::FullAccess,
            Mode::Plan => PermissionMode::Plan,
            Mode::Ask => PermissionMode::Ask,
        }
    }

    pub fn of(mode: PermissionMode) -> Mode {
        match mode {
            PermissionMode::Auto => Mode::Auto,
            PermissionMode::AcceptEdits => Mode::AcceptEdits,
            PermissionMode::FullAccess => Mode::FullAccess,
            PermissionMode::Plan => Mode::Plan,
            PermissionMode::Ask => Mode::Ask,
        }
    }

    /// How much a run may do without asking, for comparing modes: plan (read
    /// only) < ask < accept edits < auto < full access.
    pub fn looseness(self) -> u8 {
        match self {
            Mode::Plan => 0,
            Mode::Ask => 1,
            Mode::AcceptEdits => 2,
            Mode::Auto => 3,
            Mode::FullAccess => 4,
        }
    }

    /// As people (and `hal call`) name it.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::AcceptEdits => "edits",
            Mode::FullAccess => "full",
            Mode::Plan => "plan",
            Mode::Ask => "ask",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Mode::Auto => "Auto",
            Mode::AcceptEdits => "Accept edits",
            Mode::FullAccess => "Full access",
            Mode::Plan => "Plan",
            Mode::Ask => "Ask",
        }
    }

    pub fn parse(text: &str) -> Option<Mode> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Mode::Auto),
            "edits" | "accept-edits" | "acceptedits" => Some(Mode::AcceptEdits),
            "full" | "full-access" | "bypass" => Some(Mode::FullAccess),
            "plan" => Some(Mode::Plan),
            "ask" | "default" => Some(Mode::Ask),
            _ => None,
        }
    }

    /// The next one, for a button that cycles through them.
    pub fn next(self) -> Mode {
        let ix = Mode::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Mode::ALL[(ix + 1) % Mode::ALL.len()]
    }
}

/// One time a schedule came due (or was run by hand).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub schedule: String,
    /// When it started, or was skipped (unix seconds).
    pub at: u64,
    pub status: Status,
    pub thread: Option<String>,
    /// One line on how it went: the reply's first line, why it was
    /// skipped, the error.
    pub note: String,
    pub ended: Option<u64>,
    /// Run with Run now, not by the schedule.
    pub by_hand: bool,
}
persist!(Run { schedule, at, status, thread, note, ended, by_hand });

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Its thread is working.
    #[default]
    Running,
    /// Its thread waits on a permission prompt or a question.
    NeedsInput,
    /// Finished.
    Ok,
    /// Finished, and its reply starts with `ALERT:`.
    Flagged,
    /// The turn ended in an error, or the thread went away while it ran.
    Failed,
    /// Not started: the previous run was still going.
    Skipped,
    /// Came due while the app was closed or the Mac asleep (the run after
    /// it caught up).
    Missed,
    /// Couldn't start (the folder's gone, …).
    Error,
}
persist_enum!(Status { Running, NeedsInput, Ok, Flagged, Failed, Skipped, Missed, Error });

impl Status {
    pub fn active(self) -> bool {
        matches!(self, Status::Running | Status::NeedsInput)
    }

    pub fn title(self) -> &'static str {
        match self {
            Status::Running => "Running",
            Status::NeedsInput => "Needs you",
            Status::Ok => "Done",
            Status::Flagged => "Flagged",
            Status::Failed => "Failed",
            Status::Skipped => "Skipped",
            Status::Missed => "Missed",
            Status::Error => "Couldn't start",
        }
    }

    /// A theme color for its dot.
    pub fn color(self) -> &'static str {
        match self {
            Status::Running => "accent",
            Status::NeedsInput | Status::Flagged => "warning",
            Status::Ok => "success",
            Status::Failed | Status::Error => "danger",
            Status::Skipped | Status::Missed => "text-faint",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::NeedsInput => "needs-input",
            Status::Ok => "ok",
            Status::Flagged => "flagged",
            Status::Failed => "failed",
            Status::Skipped => "skipped",
            Status::Missed => "missed",
            Status::Error => "error",
        }
    }
}

pub fn load_schedules() -> Vec<Schedule> {
    load(SCHEDULES_KEY).unwrap_or_default()
}

pub fn save_schedules(list: &[Schedule]) {
    host::kv_set(SCHEDULES_KEY, Some(&list.to_vec().to_json().to_string()));
}

pub fn load_runs() -> Vec<Run> {
    load(RUNS_KEY).unwrap_or_default()
}

pub fn save_runs(runs: &[Run]) {
    host::kv_set(RUNS_KEY, Some(&runs.to_vec().to_json().to_string()));
}

pub fn load_paused() -> bool {
    host::kv_get(PAUSED_KEY).is_some_and(|v| v == "true")
}

pub fn save_paused(paused: bool) {
    host::kv_set(PAUSED_KEY, paused.then_some("true"));
}

fn load<T: Persist>(key: &str) -> Option<T> {
    T::from_json(&json::Value::parse(&host::kv_get(key)?)?)
}

/// Keep the newest [`HISTORY`] runs of each schedule (runs are oldest first).
pub fn trim_history(runs: &mut Vec<Run>) {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut keep = vec![false; runs.len()];
    for (ix, run) in runs.iter().enumerate().rev() {
        let n = seen.entry(run.schedule.clone()).or_default();
        *n += 1;
        keep[ix] = *n <= HISTORY || run.status.active();
    }
    let mut keep = keep.into_iter();
    runs.retain(|_| keep.next().unwrap_or(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_round_trip() {
        let s = Schedule {
            id: "s1".into(),
            name: "CI".into(),
            when: "weekdays 9:00".into(),
            model: Some("haiku".into()),
            mode: Mode::AcceptEdits,
            deny: vec!["Bash(git push:*)".into()],
            remaining: Some(3),
            enabled: true,
            ..Default::default()
        };
        let back = Schedule::from_json(&json::Value::parse(&s.to_json().to_string()).unwrap());
        assert_eq!(back, Some(s));
    }

    #[test]
    fn history_keeps_the_newest_per_schedule() {
        let mut runs: Vec<Run> = (0..40)
            .map(|i| Run {
                schedule: if i % 2 == 0 { "a" } else { "b" }.into(),
                at: i,
                status: if i == 1 { Status::Running } else { Status::Ok },
                ..Default::default()
            })
            .collect();
        trim_history(&mut runs);
        // 20 of each fit; all kept, as is the running one.
        assert_eq!(runs.len(), 40);
        runs.extend((40..80).map(|i| Run { schedule: "a".into(), at: i, ..Default::default() }));
        for r in &mut runs {
            if r.at >= 40 {
                r.status = Status::Ok;
            }
        }
        trim_history(&mut runs);
        assert_eq!(runs.iter().filter(|r| r.schedule == "a").count(), HISTORY);
        assert!(runs.iter().filter(|r| r.schedule == "a").all(|r| r.at >= 50));
        // The old running one stays.
        assert!(runs.iter().any(|r| r.at == 1));
    }

    #[test]
    fn modes_parse() {
        for m in Mode::ALL {
            assert_eq!(Mode::parse(m.name()), Some(m));
        }
        assert_eq!(Mode::parse("Full-Access"), Some(Mode::FullAccess));
        assert_eq!(Mode::parse("yolo"), None);
    }
}
