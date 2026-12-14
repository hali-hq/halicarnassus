//! Notifications for threads on other computers (stage 4 of
//! `docs/design/desktop-remote-client.md`): pure decisions, so they can be
//! tested; `actions.rs` posts them to the app's notification list.
//!
//! - **One producer.** The notifications plugin makes toasts from local
//!   threads' `thread-input` and `turn-finished` events, which remote
//!   threads never send. Remote ones come only from here, from the server's
//!   own `Notify` (this app asks for every one, `Feature::AllAlerts`, so
//!   the server's "someone's at this Mac" filter for phones doesn't apply).
//! - **One key per thread**, as the server keeps one notification per
//!   thread: a new one replaces it, `WithdrawNotify` takes it away.
//! - **Snapshots settle, never post.** After a reconnect the server sends
//!   its lists again, not old alerts: a summary only takes back what it
//!   shows settled elsewhere (the prompt answered, the result seen on
//!   another device, the thread gone). Unseen dots come from the summaries
//!   themselves.
//! - **Focus.** The app's notification list marks one quiet when the user
//!   is looking at its thread (`notifications::notify`); the caller also
//!   tells the server the thread was seen then.

use std::collections::HashMap;

use hal_remote_proto as proto;

use super::ids::qualify;

/// What the user is told: post or take back the notification keyed `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alert {
    Post {
        key: String,
        /// The thread it opens, qualified.
        thread: String,
        kind: &'static str,
        level: Level,
        title: String,
        body: Option<String>,
        /// Stays until handled (a prompt waits on the user).
        sticky: bool,
    },
    Withdraw {
        key: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Success,
    Warning,
    Error,
    Info,
}

/// What was posted for a thread, to know what a summary settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Posted {
    NeedsInput,
    Finished,
}

/// The notifications posted for remote threads, by qualified thread.
#[derive(Debug, Default)]
pub struct Alerts {
    posted: HashMap<String, Posted>,
}

/// The key of qualified thread `thread`'s notification.
pub fn key(thread: &str) -> String {
    format!("thread:{thread}")
}

impl Alerts {
    /// Server `server` (named `name`) said to tell the user `n`.
    pub fn notified(&mut self, server: &str, name: &str, n: &proto::Notification) -> Alert {
        let thread = qualify(server, &n.thread);
        let title = if n.title.trim().is_empty() { "A thread" } else { n.title.trim() };
        let (kind, level, title, posted, sticky) = match n.kind {
            proto::NotificationKind::NeedsInput => (
                "thread.needs-input",
                Level::Warning,
                format!("{title} needs you on {name}"),
                Posted::NeedsInput,
                true,
            ),
            proto::NotificationKind::Finished => (
                "thread.finished",
                Level::Success,
                format!("{title} finished on {name}"),
                Posted::Finished,
                false,
            ),
            proto::NotificationKind::Asked => (
                "thread.finished",
                Level::Info,
                format!("{title} asked you something on {name}"),
                Posted::Finished,
                false,
            ),
            proto::NotificationKind::Failed => (
                "thread.finished",
                Level::Error,
                format!("{title} stopped with an error on {name}"),
                Posted::Finished,
                false,
            ),
            proto::NotificationKind::Unknown => {
                ("thread.other", Level::Info, format!("{title} on {name}"), Posted::Finished, false)
            }
        };
        self.posted.insert(thread.clone(), posted);
        let body = Some(n.body.trim().to_owned()).filter(|b| !b.is_empty());
        Alert::Post { key: key(&thread), thread, kind, level, title, body, sticky }
    }

    /// Server `server` took back what it said of its thread `thread`. It
    /// does when a prompt is answered or settles (a restarted server says
    /// so of every thread as it loads them), so only a prompt's alert goes:
    /// a finished turn's is settled by the summaries (seen, working again,
    /// in the background, gone).
    pub fn withdrawn(&mut self, server: &str, thread: &str) -> Option<Alert> {
        let thread = qualify(server, thread);
        match self.posted.get(&thread)? {
            Posted::NeedsInput => self.take(&thread),
            Posted::Finished => None,
        }
    }

    /// A summary of a thread came (live, or a snapshot after a reconnect):
    /// take back what it shows settled.
    pub fn summary(&mut self, server: &str, s: &proto::ThreadSummary) -> Option<Alert> {
        let thread = qualify(server, &s.id);
        let settled = match self.posted.get(&thread)? {
            Posted::NeedsInput => !s.needs_input,
            // Seen on another device, working again, or muted.
            Posted::Finished => {
                !s.unseen || s.status == proto::ThreadStatus::Running || s.background
            }
        };
        if settled { self.take(&thread) } else { None }
    }

    /// Server `server`'s thread `thread` is gone.
    pub fn removed(&mut self, server: &str, thread: &str) -> Option<Alert> {
        self.take(&qualify(server, thread))
    }

    /// The user looked at qualified thread `thread` here.
    pub fn seen(&mut self, thread: &str) -> Option<Alert> {
        match self.posted.get(thread)? {
            Posted::Finished => self.take(thread),
            Posted::NeedsInput => None,
        }
    }

    /// Server `server` was forgotten: everything of it goes.
    pub fn forget_server(&mut self, server: &str) -> Vec<Alert> {
        let prefix = qualify(server, "");
        let gone: Vec<String> =
            self.posted.keys().filter(|t| t.starts_with(&prefix)).cloned().collect();
        gone.iter().filter_map(|t| self.take(t)).collect()
    }

    fn take(&mut self, thread: &str) -> Option<Alert> {
        self.posted.remove(thread).map(|_| Alert::Withdraw { key: key(thread) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "0123456789abcdef";

    fn note(kind: proto::NotificationKind) -> proto::Notification {
        proto::Notification {
            thread: "t1".into(),
            kind,
            title: "Fix the bug".into(),
            body: "Done.".into(),
        }
    }

    fn summary(needs_input: bool, unseen: bool) -> proto::ThreadSummary {
        proto::ThreadSummary {
            id: "t1".into(),
            title: None,
            project: "/p".into(),
            cwd: "/p".into(),
            branch: None,
            worktree_status: None,
            status: proto::ThreadStatus::Idle,
            turn_started_at: None,
            needs_input,
            pending_question: false,
            bg_agents: 0,
            bg_commands: 0,
            unseen,
            asked: None,
            status_line: None,
            background: false,
            updated_at: 0,
            parent: None,
            reports_to: None,
            model: None,
            model_id: None,
            model_name: None,
            effort: None,
            effort_levels: Vec::new(),
            provider: None,
            started: false,
            account: None,
            provider_account: None,
            mode: None,
            context: None,
            outbox: Vec::new(),
            secret_requests: Vec::new(),
            archived_at: None,
            archive_gen: None,
            cache_expires_at: None,
            cache_ttl: None,
            env: Default::default(),
        }
    }

    #[test]
    fn a_notify_posts_one_keyed_alert_naming_the_server() {
        let mut alerts = Alerts::default();
        let Alert::Post { key: k, thread, kind, title, sticky, .. } =
            alerts.notified(S, "box", &note(proto::NotificationKind::NeedsInput))
        else {
            panic!()
        };
        assert_eq!(thread, qualify(S, "t1"));
        assert_eq!(k, key(&thread));
        assert_eq!(kind, "thread.needs-input");
        assert!(title.contains("box") && sticky);
        // The server takes it back: withdrawn by the same key, once.
        assert_eq!(alerts.withdrawn(S, "t1"), Some(Alert::Withdraw { key: k }));
        assert_eq!(alerts.withdrawn(S, "t1"), None);
        // A finished turn's stays through a withdrawal (a restarted server
        // sends them as it loads its threads): its summary settles it.
        alerts.notified(S, "box", &note(proto::NotificationKind::Finished));
        assert_eq!(alerts.withdrawn(S, "t1"), None);
        assert!(matches!(alerts.summary(S, &summary(false, false)), Some(Alert::Withdraw { .. })));
    }

    #[test]
    fn a_question_posts_a_finished_alert_with_the_question() {
        let mut alerts = Alerts::default();
        let mut n = note(proto::NotificationKind::Asked);
        n.body = "Should I merge it?".into();
        let Alert::Post { kind, title, body, sticky, .. } = alerts.notified(S, "box", &n) else {
            panic!()
        };
        assert_eq!(kind, "thread.finished");
        assert!(title.contains("asked") && !sticky);
        assert_eq!(body.as_deref(), Some("Should I merge it?"));
        // Settled like a finished turn: seeing the thread takes it back.
        assert!(alerts.seen(&qualify(S, "t1")).is_some());
    }

    #[test]
    fn snapshots_settle_but_never_post() {
        let mut alerts = Alerts::default();
        // A snapshot after a reconnect: unseen and needing input, but nothing
        // was posted on this run, so nothing is replayed.
        assert_eq!(alerts.summary(S, &summary(true, true)), None);
        // A prompt answered on the phone while this one was offline.
        alerts.notified(S, "box", &note(proto::NotificationKind::NeedsInput));
        assert_eq!(alerts.summary(S, &summary(true, false)), None);
        assert!(matches!(alerts.summary(S, &summary(false, false)), Some(Alert::Withdraw { .. })));
        // A result seen on another device.
        alerts.notified(S, "box", &note(proto::NotificationKind::Finished));
        assert_eq!(alerts.summary(S, &summary(false, true)), None);
        assert!(matches!(alerts.summary(S, &summary(false, false)), Some(Alert::Withdraw { .. })));
    }

    #[test]
    fn looking_or_forgetting_takes_them_back() {
        let mut alerts = Alerts::default();
        alerts.notified(S, "box", &note(proto::NotificationKind::Finished));
        assert!(alerts.seen(&qualify(S, "t1")).is_some());
        // A prompt stays until it's answered, looked at or not.
        alerts.notified(S, "box", &note(proto::NotificationKind::NeedsInput));
        assert_eq!(alerts.seen(&qualify(S, "t1")), None);
        assert_eq!(alerts.forget_server(S).len(), 1);
        assert!(alerts.forget_server(S).is_empty());
    }
}
