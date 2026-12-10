//! Operations: what an `issue-*` call started, and what GitHub confirmed.
//!
//! A plugin call can't wait for `gh`, so a call that talks to GitHub starts
//! an operation and answers at once with the first line
//! `hal-pending/1 issue-result <id>` ([`pending`]); `issue-result <id>`
//! answers with that same line while it runs, and normally once it's done,
//! failed or unknown. `hal call` polls `issue-result` when it sees the line,
//! so the agent gets the final answer in one call. [`Ops`] is the table,
//! kept apart from the methods.
//!
//! Every write names its own id (`--op <id>`), chosen by the caller before it
//! asks. The id is bound to the request: the repository, the calling thread,
//! the method and every argument ([`fingerprint`]). Asking again with the
//! same id and the same request returns that operation's state and never
//! writes again; the same id with anything different is refused. Reads may
//! name an id too; without one they get `read-<n>`.
//!
//! An operation is `running`, `done`, `failed`, or `unknown`: a write whose
//! outcome can't be told (`gh` died or was stopped mid-request, the app or
//! the plugin restarted while it ran). An unknown write is never retried;
//! `issue-result` settles it by reading GitHub (see [`super::settle`]).
//! Writes are saved to the plugin's store (`kv`) so they outlive hot swaps
//! and restarts; reads only live in memory. The newest [`MAX_OPS`] are kept.

use std::collections::{BTreeMap, VecDeque};

use hal_sdk::json::{Persist, Value};

/// Write operations kept for `issue-result` (and to recognise a request
/// sent again). Reads have their own, smaller queue, so they never push a
/// write out.
pub(crate) const MAX_OPS: usize = 200;
/// Read operations kept (in memory only).
pub(crate) const MAX_READS: usize = 100;
/// Where writes are saved (`kv`).
pub(crate) const KV_KEY: &str = "issue-ops";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Running,
    Done,
    Failed,
    Unknown,
}
hal_sdk::persist_enum!(Status { Running, Done, Failed, Unknown });

impl Status {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Done => "done",
            Status::Failed => "failed",
            Status::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Op {
    pub(crate) id: String,
    /// `issue-create`, …
    pub(crate) method: String,
    /// What it's about, in a few words (`#12 in o/r`).
    pub(crate) about: String,
    pub(crate) write: bool,
    /// `owner/repo`.
    pub(crate) repo: String,
    /// The issue (0: none yet, as for a create until it's confirmed).
    pub(crate) number: u64,
    pub(crate) thread: String,
    /// The request, hashed ([`fingerprint`]).
    pub(crate) fingerprint: String,
    pub(crate) started: u64,
    /// 0 while it runs.
    pub(crate) finished: u64,
    pub(crate) status: Status,
    /// The result, the error, or what's known of an unknown one.
    pub(crate) text: String,
    /// What GitHub confirmed was written, in words.
    pub(crate) wrote: Vec<String>,
    /// What a check of an unknown write found last, and when.
    pub(crate) checked: String,
    pub(crate) checked_at: u64,
}
hal_sdk::persist!(Op {
    id,
    method,
    about,
    write,
    repo,
    number,
    thread,
    fingerprint,
    started,
    finished,
    status,
    text,
    wrote,
    checked,
    checked_at
});

/// A request, hashed: FNV-1a over its words with separators, so the same
/// request gives the same value on every run of the app.
pub(crate) fn fingerprint<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        for b in word.bytes().chain([0xff]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// Whether `id` may name an operation: letters, digits, `.`, `_` and `-`,
/// 3 to 64 of them, starting with a letter or digit, and not `read-<n>`.
pub(crate) fn check_id(id: &str) -> Result<(), String> {
    let ok = (3..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !id.strip_prefix("read-").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "“{id}” can't be an operation id: use 3 to 64 letters, digits, dots, dashes or \
             underscores, unique to this request, such as fix-sidebar-k3f9."
        ))
    }
}

/// The first line of an answer about an operation still running
/// ([`hal_sdk::pending`]): `hal call` asks `issue-result <id>` until it goes.
/// Ids are checked ([`check_id`]) or made here (`read-<n>`), so they're
/// always words it accepts.
pub(crate) fn pending(id: &str) -> String {
    hal_sdk::pending::line("issue-result", id)
}

/// What starting an operation found.
#[derive(Debug, PartialEq)]
pub(crate) enum Begin {
    /// A new operation: run it.
    New(String),
    /// This request was made before under this id: report it, don't run it.
    Again(String),
}

/// The request a new operation is for.
pub(crate) struct Request<'a> {
    pub(crate) id: Option<&'a str>,
    pub(crate) method: &'a str,
    pub(crate) about: String,
    pub(crate) write: bool,
    pub(crate) repo: String,
    pub(crate) number: u64,
    pub(crate) thread: &'a str,
    pub(crate) fingerprint: String,
}

#[derive(Debug, Default)]
pub(crate) struct Ops {
    /// Writes, oldest first (saved).
    ops: VecDeque<Op>,
    /// Reads, oldest first (memory only).
    read_ops: VecDeque<Op>,
    reads: u64,
}

impl Ops {
    pub(crate) fn begin(&mut self, req: Request<'_>, now: u64) -> Result<Begin, String> {
        let id = match req.id {
            Some(id) => {
                check_id(id)?;
                if let Some(op) = self.get(id) {
                    if op.fingerprint == req.fingerprint {
                        return Ok(Begin::Again(id.to_owned()));
                    }
                    return Err(format!(
                        "Refused: operation {id} was already used for a different request \
                         ({} {}{}). Nothing was sent. Pick a new --op id for a new request.",
                        op.method,
                        op.about,
                        if op.thread != req.thread { ", from another thread" } else { "" }
                    ));
                }
                id.to_owned()
            }
            None if req.write => {
                return Err(format!(
                    "{} needs --op <id>: an id you choose for this request (such as \
                     fix-sidebar-k3f9), so asking again never writes twice. Nothing was sent.",
                    req.method
                ));
            }
            None => {
                self.reads += 1;
                format!("read-{}", self.reads)
            }
        };
        let queue = if req.write { &mut self.ops } else { &mut self.read_ops };
        queue.push_back(Op {
            id: id.clone(),
            method: req.method.to_owned(),
            about: req.about,
            write: req.write,
            repo: req.repo,
            number: req.number,
            thread: req.thread.to_owned(),
            fingerprint: req.fingerprint,
            started: now,
            ..Op::default()
        });
        self.trim();
        Ok(Begin::New(id))
    }

    /// Keep the queues bounded. Running operations stay; of the writes, a
    /// done or failed one goes before an unknown one (whose id must keep
    /// refusing a repeat for as long as it can).
    fn trim(&mut self) {
        while self.read_ops.len() > MAX_READS {
            match self.read_ops.iter().position(|o| o.status != Status::Running) {
                Some(at) => drop(self.read_ops.remove(at)),
                None => break,
            }
        }
        while self.ops.len() > MAX_OPS {
            let settled =
                self.ops.iter().position(|o| matches!(o.status, Status::Done | Status::Failed));
            match settled.or_else(|| self.ops.iter().position(|o| o.status == Status::Unknown)) {
                Some(at) => drop(self.ops.remove(at)),
                None => break,
            }
        }
    }

    /// A running operation ended. Only a running one: a result never changes
    /// once given, except an unknown one that a check settles ([`Ops::settle`]).
    pub(crate) fn finish(
        &mut self,
        id: &str,
        status: Status,
        text: String,
        wrote: Vec<String>,
        now: u64,
    ) {
        if let Some(op) = self.get_mut(id).filter(|o| o.status == Status::Running) {
            op.finished = now.max(1);
            op.status = status;
            op.text = text;
            op.wrote = wrote;
        }
    }

    /// A check of an unknown write found its outcome (`Some`), or only what
    /// it saw (`None`: still unknown).
    pub(crate) fn settle(
        &mut self,
        id: &str,
        found: Option<(Status, u64)>,
        wrote: Vec<String>,
        what: String,
        now: u64,
    ) {
        let Some(op) = self.get_mut(id).filter(|o| o.status == Status::Unknown) else { return };
        for w in wrote {
            if !op.wrote.contains(&w) {
                op.wrote.push(w);
            }
        }
        op.checked = what;
        op.checked_at = now.max(1);
        if let Some((status, number)) = found {
            op.status = status;
            if number > 0 {
                op.number = number;
            }
        }
    }

    pub(crate) fn set_number(&mut self, id: &str, number: u64) {
        if let Some(op) = self.get_mut(id) {
            op.number = number;
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Op> {
        self.ops.iter().chain(&self.read_ops).find(|o| o.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Op> {
        self.ops.iter_mut().chain(&mut self.read_ops).find(|o| o.id == id)
    }

    /// The writes, for the store.
    pub(crate) fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        let writes = self.ops.iter().map(Persist::to_json).collect();
        map.insert("ops".to_owned(), Value::Array(writes));
        Value::Object(map)
    }

    /// Back from the store. Writes that were running when the plugin or the
    /// app stopped never report: their outcome is unknown. Returns `(ops,
    /// changed)` where `changed` is true iff any running write became unknown.
    pub(crate) fn from_json(value: &Value, now: u64) -> (Ops, bool) {
        let mut ops = Ops {
            ops: value
                .get("ops")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Op::from_json).filter(|o| o.write).collect())
                .unwrap_or_default(),
            read_ops: VecDeque::new(),
            reads: 0,
        };
        let mut changed = false;
        for op in ops.ops.iter_mut().filter(|o| o.status == Status::Running) {
            op.finished = now.max(1);
            op.status = Status::Unknown;
            op.text = "The app or the plugin restarted while this ran, so it never heard \
                       GitHub's answer."
                .into();
            changed = true;
        }
        (ops, changed)
    }

    /// What `issue-result` says about `id`: while it runs, [`pending`]'s
    /// first line; after, a first line `op <id> <done|failed|unknown>`.
    pub(crate) fn describe(&self, id: &str, now: u64) -> Result<String, String> {
        let op = self.get(id).ok_or_else(|| {
            format!(
                "There's no operation {id}: it's older than the last {MAX_OPS} writes (or \
                 {MAX_READS} reads), or it was a read from before the plugin reloaded. If it was a write, read the issue to see \
                 whether it happened."
            )
        })?;
        let head = format!("op {} {}\n{} ({})", op.id, op.status.word(), op.method, op.about);
        let done_so_far = || {
            if op.wrote.is_empty() {
                String::new()
            } else {
                format!(" Confirmed so far: {}.", op.wrote.join("; "))
            }
        };
        Ok(match op.status {
            Status::Running => format!(
                "{}\n{} ({}): still running ({} s).{} Ask again: hal call github-pr issue-result {}",
                pending(&op.id),
                op.method,
                op.about,
                now.saturating_sub(op.started),
                done_so_far(),
                op.id
            ),
            Status::Done if op.checked_at > 0 => {
                format!(
                    "{head}\nWritten: yes (found on GitHub after its outcome was unknown).\n\n{}",
                    op.checked
                )
            }
            Status::Done => {
                let written = match (op.write, op.wrote.is_empty()) {
                    (false, _) => "",
                    (true, false) => "\nWritten: yes.",
                    (true, true) => {
                        "\nWritten: nothing was sent to GitHub; it's recorded on this device."
                    }
                };
                format!("{head}{written}\n\n{}", op.text)
            }
            Status::Failed => {
                let checked = if op.checked_at > 0 {
                    format!(" (checked on GitHub: {})", op.checked)
                } else {
                    String::new()
                };
                let written = match (op.write, op.wrote.is_empty()) {
                    (false, _) => String::new(),
                    (true, true) if op.checked_at > 0 => format!("\nWritten: no{checked}."),
                    (true, true) => "\nWritten: no. Nothing was changed on GitHub.".to_owned(),
                    (true, false) => format!(
                        "\nWritten: partly. Done: {}. The rest wasn't{checked}.",
                        op.wrote.join("; ")
                    ),
                };
                let before = if op.checked_at > 0 { "Before the check: " } else { "" };
                return Err(format!("{head}{written}\n\n{before}{}", op.text));
            }
            Status::Unknown => {
                let checked = if op.checked_at > 0 {
                    format!(
                        "\n\nChecked GitHub {} s ago: {}",
                        now.saturating_sub(op.checked_at),
                        op.checked
                    )
                } else {
                    String::new()
                };
                return Err(format!(
                    "{head}\nWritten: unknown.{} It won't be retried.\n\n{}{checked}\n\n\
                     Asking again checks GitHub again. Don't repeat the write under a new --op \
                     until a check says it wasn't written.",
                    done_so_far(),
                    op.text
                ));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write<'a>(id: Option<&'a str>, fp: &str, thread: &'a str) -> Request<'a> {
        Request {
            id,
            method: "issue-create",
            about: "in o/r".into(),
            write: true,
            repo: "o/r".into(),
            number: 0,
            thread,
            fingerprint: fp.into(),
        }
    }

    #[test]
    fn writes_need_an_id_and_reads_get_one() {
        let mut ops = Ops::default();
        assert!(ops.begin(write(None, "a", "t"), 1).unwrap_err().contains("needs --op"));
        let read = Request { write: false, method: "issue-list", ..write(None, "a", "t") };
        assert_eq!(ops.begin(read, 1), Ok(Begin::New("read-1".into())));
        assert!(ops.begin(write(Some("read-7"), "a", "t"), 1).is_err());
        assert!(ops.begin(write(Some("no spaces"), "a", "t"), 1).is_err());
        assert!(ops.begin(write(Some("x"), "a", "t"), 1).is_err());
    }

    #[test]
    fn early_and_repeated_reads_of_a_result() {
        let mut ops = Ops::default();
        assert_eq!(
            ops.begin(write(Some("fix-k3f9"), "a", "t"), 10),
            Ok(Begin::New("fix-k3f9".into()))
        );
        let early = ops.describe("fix-k3f9", 12).unwrap();
        assert!(early.starts_with("hal-pending/1 issue-result fix-k3f9\n"), "{early}");
        ops.finish("fix-k3f9", Status::Done, "Created #3".into(), vec!["created #3".into()], 13);
        let first = ops.describe("fix-k3f9", 20).unwrap();
        assert!(first.starts_with("op fix-k3f9 done\n") && first.contains("Written: yes."));
        assert_eq!(ops.describe("fix-k3f9", 99).unwrap(), first);
        // A finished op never changes again.
        ops.begin(write(Some("close-wt"), "c", "t"), 1).unwrap();
        ops.finish("close-wt", Status::Done, "Recorded".into(), vec![], 2);
        assert!(ops.describe("close-wt", 3).unwrap().contains("nothing was sent to GitHub"));
        ops.finish("fix-k3f9", Status::Failed, "x".into(), vec![], 30);
        assert_eq!(ops.describe("fix-k3f9", 99).unwrap(), first);
    }

    #[test]
    fn the_same_id_and_request_returns_the_op_and_different_input_is_refused() {
        let mut ops = Ops::default();
        ops.begin(write(Some("fix-k3f9"), "a", "t"), 1).unwrap();
        assert_eq!(
            ops.begin(write(Some("fix-k3f9"), "a", "t"), 2),
            Ok(Begin::Again("fix-k3f9".into()))
        );
        let err = ops.begin(write(Some("fix-k3f9"), "b", "t"), 2).unwrap_err();
        assert!(err.contains("different request") && err.contains("Nothing was sent"));
        assert_eq!(fingerprint(["a", "b"]), fingerprint(["a", "b"]));
        assert_ne!(fingerprint(["ab", ""]), fingerprint(["a", "b"]));
    }

    #[test]
    fn a_restart_between_submit_and_result_makes_writes_unknown() {
        let mut ops = Ops::default();
        ops.begin(write(Some("fix-k3f9"), "a", "t"), 1).unwrap();
        let read = Request { write: false, method: "issue-list", ..write(None, "b", "t") };
        ops.begin(read, 1).unwrap();
        let (back, changed) = Ops::from_json(&Value::parse(&ops.to_json().to_string()).unwrap(), 5);
        assert!(changed);
        let err = back.describe("fix-k3f9", 6).unwrap_err();
        assert!(
            err.starts_with("op fix-k3f9 unknown\n") && err.contains("won't be retried"),
            "{err}"
        );
        assert!(back.describe("read-1", 6).is_err(), "reads aren't kept");
        // The same request again still doesn't run.
        let mut back = back;
        assert_eq!(
            back.begin(write(Some("fix-k3f9"), "a", "t"), 7),
            Ok(Begin::Again("fix-k3f9".into()))
        );
        // A check that finds it settles it.
        back.settle("fix-k3f9", Some((Status::Done, 12)), vec![], "Found #12 (open).".into(), 8);
        let done = back.describe("fix-k3f9", 9).unwrap();
        assert!(done.starts_with("op fix-k3f9 done\n") && done.contains("Found #12"), "{done}");
    }

    #[test]
    fn failures_say_plainly_whether_anything_was_written() {
        let mut ops = Ops::default();
        ops.begin(write(Some("one-1"), "a", "t"), 1).unwrap();
        ops.finish("one-1", Status::Failed, "GitHub said 404".into(), vec![], 2);
        assert!(ops.describe("one-1", 3).unwrap_err().contains("Written: no."));
        ops.begin(write(Some("two-2"), "b", "t"), 1).unwrap();
        ops.finish(
            "two-2",
            Status::Failed,
            "GitHub said 500".into(),
            vec!["commented on #1".into()],
            2,
        );
        let err = ops.describe("two-2", 3).unwrap_err();
        assert!(err.contains("Written: partly. Done: commented on #1."), "{err}");
    }

    #[test]
    fn the_table_is_bounded_and_keeps_running_ops() {
        let mut ops = Ops::default();
        ops.begin(write(Some("first"), "x", "t"), 0).unwrap();
        for i in 0..MAX_OPS + 5 {
            let id = format!("op-{i}");
            ops.begin(write(Some(&id), &id, "t"), 0).unwrap();
            ops.finish(&id, Status::Done, String::new(), vec![], 1);
        }
        assert_eq!(ops.ops.len(), MAX_OPS);
        assert!(ops.get("first").is_some(), "still running, so kept");
    }

    #[test]
    fn reads_never_push_a_write_out() {
        let mut ops = Ops::default();
        ops.begin(write(Some("fix-k3f9"), "a", "t"), 0).unwrap();
        ops.finish("fix-k3f9", Status::Unknown, "cut off".into(), vec![], 1);
        for _ in 0..300 {
            let read = Request { write: false, method: "issue-list", ..write(None, "r", "t") };
            let Begin::New(id) = ops.begin(read, 2).unwrap() else { panic!() };
            ops.finish(&id, Status::Done, String::new(), vec![], 3);
        }
        assert_eq!(ops.read_ops.len(), MAX_READS);
        let (back, changed) = Ops::from_json(&Value::parse(&ops.to_json().to_string()).unwrap(), 4);
        assert!(!changed);
        let mut back = back;
        assert_eq!(
            back.begin(write(Some("fix-k3f9"), "a", "t"), 5),
            Ok(Begin::Again("fix-k3f9".into()))
        );
    }

    #[test]
    fn unknown_writes_outlast_settled_ones() {
        let mut ops = Ops::default();
        ops.begin(write(Some("unknown-1"), "u", "t"), 0).unwrap();
        ops.finish("unknown-1", Status::Unknown, String::new(), vec![], 1);
        for i in 0..MAX_OPS {
            let id = format!("done-{i}");
            ops.begin(write(Some(&id), &id, "t"), 0).unwrap();
            ops.finish(&id, Status::Done, String::new(), vec![], 1);
        }
        assert!(ops.get("unknown-1").is_some());
        assert!(ops.get("done-0").is_none());
    }

    #[test]
    fn a_check_that_finds_part_of_a_write_says_partly() {
        let mut ops = Ops::default();
        ops.begin(write(Some("close-1"), "c", "t"), 0).unwrap();
        ops.finish("close-1", Status::Unknown, "cut off".into(), vec![], 1);
        let found = vec!["commented on #4".to_owned()];
        ops.settle("close-1", Some((Status::Failed, 4)), found, "#4 is open".into(), 2);
        let err = ops.describe("close-1", 3).unwrap_err();
        assert!(err.contains("Written: partly. Done: commented on #4."), "{err}");
    }
}
