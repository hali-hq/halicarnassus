//! What a thread's session runs beside the conversation: background shell
//! commands and monitors, subagents, workflows. The CLI reports them in the
//! stream (see [`TaskEvent`]); [`Tasks`] keeps the list, saved with the
//! thread so it survives restarts in place. [`Scheduled`] keeps what the
//! session has set to run later.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{agent::TaskEvent, store};

/// Ended tasks kept per thread, newest last; older ones are dropped.
const KEEP_ENDED: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Running,
    Completed,
    Failed,
    /// Stopped by someone (TaskStop, the user), or its session ended.
    Stopped,
}

impl TaskStatus {
    /// The CLI's word for it (`task_updated`, `task_notification`).
    fn from_cli(status: &str) -> Self {
        match status {
            "running" | "pending" => TaskStatus::Running,
            "failed" | "error" => TaskStatus::Failed,
            "stopped" | "killed" => TaskStatus::Stopped,
            _ => TaskStatus::Completed,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Running => "running",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Stopped => "stopped",
        }
    }
}

/// How far a subagent has got (`task_progress`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskProgress {
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    pub last_tool: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackgroundTask {
    /// The CLI's task id (what `TaskStop` and `stop_task` take).
    pub id: String,
    /// The CLI's `task_type`: `local_bash` (commands and monitors),
    /// `local_agent`, ….
    pub kind: String,
    pub description: String,
    /// The tool call that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// That call's transcript item and tool name, once found (see
    /// [`Tasks::unresolved`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<(u64, String)>,
    /// It runs in the background; otherwise the turn is waiting for it.
    pub background: bool,
    pub status: TaskStatus,
    /// Unix seconds.
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// Where its output goes, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<PathBuf>,
    /// The CLI's line about how it ended, e.g. "… completed (exit code 0)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TaskProgress>,
    /// A subagent's report, as it handed it back (background ones; a
    /// foreground one's is its tool call's result).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

impl BackgroundTask {
    fn new(id: String, kind: String, description: String) -> Self {
        BackgroundTask {
            id,
            kind,
            description,
            tool_use_id: None,
            call: None,
            background: false,
            status: TaskStatus::Running,
            started_at: store::now_unix(),
            ended_at: None,
            output_file: None,
            summary: None,
            progress: None,
            report: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.status == TaskStatus::Running
    }

    /// Whether this task is a subagent (rather than a shell command or monitor).
    pub fn is_agent(&self) -> bool {
        self.kind == "local_agent"
            || matches!(self.call.as_ref().map(|(_, tool)| tool.as_str()), Some("Agent" | "Task"))
    }

    fn end(&mut self, status: TaskStatus) {
        self.status = status;
        self.ended_at.get_or_insert_with(store::now_unix);
    }
}

/// A thread's tasks, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Tasks(Vec<BackgroundTask>);

impl Tasks {
    pub fn all(&self) -> &[BackgroundTask] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Background tasks still running.
    pub fn running_in_background(&self) -> usize {
        self.0.iter().filter(|t| t.background && t.is_running()).count()
    }

    /// Background subagents still running.
    pub fn running_background_agents(&self) -> usize {
        self.0.iter().filter(|t| t.background && t.is_running() && t.is_agent()).count()
    }

    /// Background shell commands / monitors still running (non-subagent tasks).
    pub fn running_background_commands(&self) -> usize {
        self.0.iter().filter(|t| t.background && t.is_running() && !t.is_agent()).count()
    }

    pub fn get(&self, id: &str) -> Option<&BackgroundTask> {
        self.0.iter().find(|t| t.id == id)
    }

    /// Tasks whose tool call hasn't been found in the transcript yet: set
    /// [`BackgroundTask::call`] once it is, so readers never search for it.
    pub fn unresolved(&mut self) -> impl Iterator<Item = &mut BackgroundTask> {
        self.0.iter_mut().filter(|t| t.call.is_none() && t.tool_use_id.is_some())
    }

    /// Change task `id` (made with `kind` and `description` if it's new).
    /// Whether that changed anything.
    fn update(
        &mut self,
        id: &str,
        kind: &str,
        description: &str,
        f: impl FnOnce(&mut BackgroundTask),
    ) -> bool {
        match self.0.iter_mut().find(|t| t.id == id) {
            Some(task) => {
                let before = task.clone();
                f(task);
                *task != before
            }
            None => {
                let mut task =
                    BackgroundTask::new(id.to_owned(), kind.to_owned(), description.to_owned());
                f(&mut task);
                self.0.push(task);
                true
            }
        }
    }

    /// Take in what the CLI reported. Returns whether anything changed.
    pub fn apply(&mut self, event: TaskEvent) -> bool {
        let changed = match event {
            TaskEvent::Started { id, tool_use_id, description, kind, background } => {
                self.update(&id, &kind, &description, |task| {
                    if tool_use_id.is_some() {
                        task.tool_use_id = tool_use_id;
                    }
                    task.background |= background;
                })
            }
            TaskEvent::Background { tasks: running } => {
                let mut changed = false;
                for brief in &running {
                    changed |= self.update(&brief.id, &brief.kind, &brief.description, |task| {
                        task.background = true;
                        if !brief.description.is_empty() {
                            task.description.clone_from(&brief.description);
                        }
                    });
                }
                // The list is the truth: one missing from it has ended, even
                // if its notification hasn't come (it says how, when it does).
                for task in &mut self.0 {
                    if task.background
                        && task.is_running()
                        && !running.iter().any(|b| b.id == task.id)
                    {
                        task.end(TaskStatus::Completed);
                        changed = true;
                    }
                }
                changed
            }
            TaskEvent::Status { id, status } => {
                let known = self.get(&id).is_some();
                known
                    && self.update(&id, "", "", |task| match TaskStatus::from_cli(&status) {
                        TaskStatus::Running => task.status = TaskStatus::Running,
                        ended => task.end(ended),
                    })
            }
            TaskEvent::Ended { id, tool_use_id, status, output_file, summary } => {
                self.update(&id, "", "", |task| {
                    if task.tool_use_id.is_none() {
                        task.tool_use_id = tool_use_id;
                    }
                    task.end(TaskStatus::from_cli(&status));
                    if let Some(file) = output_file {
                        task.output_file = Some(file.into());
                    }
                    if summary.is_some() {
                        task.summary = summary;
                    }
                })
            }
            TaskEvent::Progress { id, tool_use_id, tokens, tool_uses, last_tool } => {
                self.update(&id, "local_agent", "", |task| {
                    if task.tool_use_id.is_none() {
                        task.tool_use_id = tool_use_id;
                    }
                    task.progress = Some(TaskProgress { tokens, tool_uses, last_tool });
                })
            }
        };
        self.trim();
        changed
    }

    /// A subagent handed its report back. Whether it was one of ours.
    pub fn handback(&mut self, task: &str, report: &str) -> bool {
        let Some(task) = self.0.iter_mut().find(|t| t.id == task) else { return false };
        task.report = Some(report.to_owned());
        true
    }

    /// A tool call's result came in: a task it started says there where its
    /// output goes ("… Output is being written to: <path>. …").
    pub fn tool_result(&mut self, tool_use_id: &str, content: &str) -> bool {
        let Some(task) = self
            .0
            .iter_mut()
            .find(|t| t.output_file.is_none() && t.tool_use_id.as_deref() == Some(tool_use_id))
        else {
            return false;
        };
        let name = format!("{}.output", task.id);
        let path = content
            .split_whitespace()
            .map(|word| word.trim_end_matches(['.', ',', ')']))
            .find(|word| word.starts_with('/') && word.ends_with(&name));
        let Some(path) = path else { return false };
        task.output_file = Some(path.into());
        true
    }

    /// The session's process is gone, and whatever it ran with it. Returns
    /// whether any task was still running.
    pub fn session_ended(&mut self) -> bool {
        let mut changed = false;
        for task in self.0.iter_mut().filter(|t| t.is_running()) {
            task.end(TaskStatus::Stopped);
            changed = true;
        }
        changed
    }

    fn trim(&mut self) {
        let ended = self.0.iter().filter(|t| !t.is_running()).count();
        let mut drop = ended.saturating_sub(KEEP_ENDED);
        self.0.retain(|t| {
            let gone = drop > 0 && !t.is_running();
            drop -= usize::from(gone);
            !gone
        });
    }
}

/// A wakeup still counts this long after it was due: the turn it starts
/// may take a moment to begin.
const WAKEUP_GRACE_SECS: u64 = 60;

/// What a session has scheduled for later, which lives only in its process:
/// cron jobs (`CronCreate`) and `/loop` wakeups (`ScheduleWakeup`). Ending
/// the process drops them, so a session holding any isn't idle (see
/// `Thread::end_if_idle`). Kept per process, not saved with the thread.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scheduled {
    /// Cron jobs created and not deleted since. One that ran once and
    /// removed itself still counts: the stream doesn't say when it does.
    crons: u32,
    /// When the latest wakeup is due (unix seconds).
    wakeup_at: Option<u64>,
}

impl Scheduled {
    /// A tool call finished at `now`: note what it scheduled or cancelled.
    pub fn tool_done(&mut self, name: &str, input: &Value, failed: bool, now: u64) {
        if failed {
            return;
        }
        match name {
            "CronCreate" => self.crons = self.crons.saturating_add(1),
            "CronDelete" => self.crons = self.crons.saturating_sub(1),
            "ScheduleWakeup" if input["stop"].as_bool() == Some(true) => self.wakeup_at = None,
            // The CLI clamps the delay to a minute .. an hour; a fractional
            // one counts as the longest.
            "ScheduleWakeup" => {
                let delay = input["delaySeconds"].as_u64().unwrap_or(3600).clamp(60, 3600);
                self.wakeup_at = Some(now + delay);
            }
            _ => {}
        }
    }

    /// Whether anything is still to run at `now`.
    pub fn pending(&self, now: u64) -> bool {
        self.crons > 0 || self.wakeup_at.is_some_and(|at| at + WAKEUP_GRACE_SECS > now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::protocol::TaskBrief;
    use serde_json::json;

    #[test]
    fn crons_and_wakeups_hold_the_session() {
        let mut s = Scheduled::default();
        assert!(!s.pending(0));
        s.tool_done("Bash", &json!({}), false, 0);
        assert!(!s.pending(0));
        // A failed call scheduled nothing.
        s.tool_done("CronCreate", &json!({"cron": "*/5 * * * *"}), true, 0);
        assert!(!s.pending(0));
        s.tool_done("CronCreate", &json!({"cron": "*/5 * * * *"}), false, 0);
        s.tool_done("CronCreate", &json!({"cron": "0 9 * * *"}), false, 0);
        s.tool_done("CronDelete", &json!({"id": "a"}), false, 0);
        assert!(s.pending(1_000_000));
        s.tool_done("CronDelete", &json!({"id": "b"}), false, 0);
        s.tool_done("CronDelete", &json!({"id": "b"}), false, 0);
        assert!(!s.pending(0));

        s.tool_done("ScheduleWakeup", &json!({"delaySeconds": 1200, "prompt": "go"}), false, 100);
        assert!(s.pending(1300));
        assert!(s.pending(1300 + WAKEUP_GRACE_SECS - 1));
        assert!(!s.pending(1300 + WAKEUP_GRACE_SECS));
        // Clamped like the CLI does.
        s.tool_done("ScheduleWakeup", &json!({"delaySeconds": 5}), false, 0);
        assert_eq!(s.wakeup_at, Some(60));
        s.tool_done("ScheduleWakeup", &json!({"delaySeconds": 270.5}), false, 0);
        assert_eq!(s.wakeup_at, Some(3600));
        s.tool_done("ScheduleWakeup", &json!({"stop": true}), false, 10);
        assert!(!s.pending(10));
    }

    fn started(id: &str) -> TaskEvent {
        TaskEvent::Started {
            id: id.into(),
            tool_use_id: Some(format!("toolu_{id}")),
            description: "Sleep then echo".into(),
            kind: "local_bash".into(),
            background: true,
        }
    }

    fn brief(id: &str) -> TaskBrief {
        TaskBrief {
            id: id.into(),
            kind: "local_bash".into(),
            description: "Sleep then echo".into(),
        }
    }

    #[test]
    fn follows_a_background_command_to_its_end() {
        let mut tasks = Tasks::default();
        assert!(tasks.apply(TaskEvent::Background { tasks: vec![brief("b1")] }));
        assert!(tasks.apply(started("b1")));
        assert_eq!(tasks.running_in_background(), 1);
        let task = tasks.get("b1").unwrap();
        assert_eq!(task.tool_use_id.as_deref(), Some("toolu_b1"));

        let result = "Command running in background with ID: b1. Output is being written to: /tmp/x/tasks/b1.output. You will be notified when it completes.";
        assert!(tasks.tool_result("toolu_b1", result));
        assert_eq!(
            tasks.get("b1").unwrap().output_file.as_deref(),
            Some(std::path::Path::new("/tmp/x/tasks/b1.output"))
        );

        assert!(tasks.apply(TaskEvent::Status { id: "b1".into(), status: "killed".into() }));
        tasks.apply(TaskEvent::Ended {
            id: "b1".into(),
            tool_use_id: None,
            status: "stopped".into(),
            output_file: None,
            summary: Some("Sleep then echo".into()),
        });
        assert!(!tasks.apply(TaskEvent::Background { tasks: Vec::new() }));
        let task = tasks.get("b1").unwrap();
        assert_eq!(task.status, TaskStatus::Stopped);
        assert!(task.ended_at.is_some());
        assert_eq!(tasks.running_in_background(), 0);
    }

    #[test]
    fn tool_calls_are_looked_up_until_found() {
        let mut tasks = Tasks::default();
        tasks.apply(started("b1"));
        assert_eq!(tasks.unresolved().count(), 1);
        for task in tasks.unresolved() {
            task.call = Some((7, "Bash".into()));
        }
        assert_eq!(tasks.unresolved().count(), 0);
        // Hearing about it again changes nothing.
        assert!(!tasks.apply(started("b1")));
    }

    #[test]
    fn missing_from_the_running_list_means_ended() {
        let mut tasks = Tasks::default();
        tasks.apply(started("b1"));
        tasks.apply(started("b2"));
        tasks.apply(TaskEvent::Background { tasks: vec![brief("b2")] });
        assert_eq!(tasks.get("b1").unwrap().status, TaskStatus::Completed);
        assert!(tasks.get("b2").unwrap().is_running());
        // Its notification comes after and says how it ended.
        tasks.apply(TaskEvent::Ended {
            id: "b1".into(),
            tool_use_id: None,
            status: "failed".into(),
            output_file: None,
            summary: None,
        });
        assert_eq!(tasks.get("b1").unwrap().status, TaskStatus::Failed);
    }

    #[test]
    fn foreground_tasks_aren_t_background_work() {
        let mut tasks = Tasks::default();
        tasks.apply(TaskEvent::Started {
            id: "a1".into(),
            tool_use_id: None,
            description: "Explore".into(),
            kind: "local_agent".into(),
            background: false,
        });
        assert_eq!(tasks.running_in_background(), 0);
        // ctrl-b, or `background_tasks`: it moves to the background.
        tasks.apply(TaskEvent::Background { tasks: vec![brief("a1")] });
        assert_eq!(tasks.running_in_background(), 1);
    }

    #[test]
    fn background_agents_and_commands_are_counted_separately() {
        let mut tasks = Tasks::default();
        tasks.apply(TaskEvent::Started {
            id: "a1".into(),
            tool_use_id: None,
            description: "Explore".into(),
            kind: "local_agent".into(),
            background: true,
        });
        tasks.apply(TaskEvent::Started {
            id: "c1".into(),
            tool_use_id: None,
            description: "Vite dev".into(),
            kind: "local_bash".into(),
            background: true,
        });
        assert_eq!(tasks.running_background_agents(), 1);
        assert_eq!(tasks.running_background_commands(), 1);
        assert_eq!(tasks.running_in_background(), 2);
    }

    #[test]
    fn a_session_ending_stops_what_it_ran_and_old_ones_are_dropped() {
        let mut tasks = Tasks::default();
        for n in 0..KEEP_ENDED + 5 {
            tasks.apply(started(&format!("b{n}")));
        }
        assert!(tasks.session_ended());
        assert!(!tasks.session_ended());
        assert!(tasks.all().iter().all(|t| t.status == TaskStatus::Stopped));
        tasks.apply(started("new"));
        assert_eq!(tasks.all().len(), KEEP_ENDED + 1);
        assert_eq!(tasks.all().first().unwrap().id, "b5");
        // Saved as a plain list.
        let json = serde_json::to_string(&tasks).unwrap();
        assert!(json.starts_with('['));
        assert_eq!(serde_json::from_str::<Tasks>(&json).unwrap(), tasks);
    }
}
