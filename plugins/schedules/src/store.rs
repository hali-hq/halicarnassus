//! What's kept on disk (`host::kv_*`): the schedules, their runs, and
//! whether everything is paused.

use hal_sdk::{json::Persist, *};

const SCHEDULES_KEY: &str = "schedules";
const RUNS_KEY: &str = "runs";
const PAUSED_KEY: &str = "paused";
/// How a schedule whose runs are chats with no project shows its folder.
pub const NO_PROJECT: &str = "No project (a new folder each run)";
/// Runs remembered per schedule (the threads themselves are kept or archived
/// by `keep`).
pub const HISTORY: usize = 30;
/// Run threads kept in the sidebar per schedule unless it says otherwise.
pub const DEFAULT_KEEP: u32 = 10;

/// One schedule: a prompt, where and how it runs, and when.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent stored options (on, worktree, projectless, …), not one state"
)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    /// What the user typed: a short form or a cron expression (see
    /// [`crate::cron::parse_when`]).
    pub when: String,
    /// Where its runs start; empty when it's `projectless`.
    pub cwd: String,
    /// Each run a chat with no project, in a new folder the app makes for
    /// it (made from such a chat). Saved schedules without it are false.
    pub projectless: bool,
    pub prompt: String,
    /// A model alias or id; `<provider>:<model>` runs on another provider.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The account its runs use, by id, as its model's provider lists it;
    /// None: the default.
    pub account: Option<String>,
    // No mode: runs always start in auto. A `mode` saved by older
    // versions is ignored on load and dropped on the next save.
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
    projectless,
    prompt,
    model,
    effort,
    account,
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
    /// Where its runs start, as shown.
    pub fn folder(&self) -> &str {
        if self.projectless { NO_PROJECT } else { &self.cwd }
    }

    pub fn rules(&self) -> PermissionRules {
        PermissionRules {
            allow: self.allow.clone(),
            deny: self.deny.clone(),
            ask: self.ask.clone(),
        }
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
            account: Some("work".into()),
            deny: vec!["Bash(git push:*)".into()],
            remaining: Some(3),
            enabled: true,
            ..Default::default()
        };
        let back = Schedule::from_json(&json::Value::parse(&s.to_json().to_string()).unwrap());
        assert_eq!(back, Some(s));
    }

    #[test]
    fn projectless_round_trips_and_old_saves_have_a_folder() {
        let s = Schedule { id: "s1".into(), projectless: true, ..Default::default() };
        let back = Schedule::from_json(&json::Value::parse(&s.to_json().to_string()).unwrap());
        assert_eq!(back.as_ref(), Some(&s));
        assert_eq!(s.folder(), NO_PROJECT);
        // Saved before schedules could have no project: an ordinary folder.
        let old = r#"{"id":"s1","name":"CI","cwd":"/Users/me/app","enabled":true}"#;
        let s = Schedule::from_json(&json::Value::parse(old).unwrap()).unwrap();
        assert!(!s.projectless);
        assert_eq!(s.folder(), "/Users/me/app");
        // And from before accounts: the default one.
        assert_eq!(s.account, None);
    }

    #[test]
    fn a_saved_mode_is_dropped() {
        // Older versions saved a mode; runs are always auto now.
        let old = r#"{"id":"s1","name":"CI","mode":"Plan","enabled":true}"#;
        let s = Schedule::from_json(&json::Value::parse(old).unwrap()).unwrap();
        assert_eq!((s.id.as_str(), s.enabled), ("s1", true));
        assert!(s.to_json().as_object().is_some_and(|m| !m.contains_key("mode")));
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
}
