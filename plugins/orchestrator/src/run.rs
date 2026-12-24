//! A run as the run pane shows it: a thread and every thread under it (by
//! `parent`), grouped by role in the order of the role list, with the
//! workers that wait for the user listed first. Built from plain data so
//! it can be tested without the host.

use std::collections::{BTreeSet, HashMap, HashSet};

use hal_sdk::ThreadParent;

use crate::store::{COORDINATOR, Record, Roles, Status};

/// What a thread is doing, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// A question or a permission prompt waits for the user.
    Waits,
    Working,
    /// Not working. Idle isn't done.
    Idle,
    /// Its worker said it's done (`status --done`), and it isn't working.
    /// A stage is done only when each of its live workers is.
    Done,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Waits => "waits for you",
            State::Working => "working",
            State::Done => "done",
            State::Idle => "idle",
        }
    }

    /// From what the host says it's doing, and whether its worker said it's
    /// done.
    pub fn of(running: bool, waits: bool, done: bool) -> State {
        match (waits, running, done) {
            (true, ..) => State::Waits,
            (_, true, _) => State::Working,
            (.., true) => State::Done,
            _ => State::Idle,
        }
    }
}

/// A thread of the run, as the host and the store know it.
#[derive(Clone, Debug, Default)]
pub struct Member {
    pub id: String,
    pub title: String,
    /// The thread it's under, when that's in the run too.
    pub parent: Option<String>,
    pub archived: bool,
    pub record: Option<Record>,
    pub status: Option<Status>,
    pub running: bool,
    pub waits: bool,
    /// Its current model, for a thread without a record.
    pub model: String,
}

/// One row of the pane.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub title: String,
    /// A nested worker's parent's title.
    pub under: Option<String>,
    pub role_title: Option<String>,
    /// The model it was started on (or runs on, without a record).
    pub model: String,
    /// Why it got that model, when it wasn't the role's first choice.
    pub reason: Option<String>,
    pub state: State,
    pub status: Option<String>,
    pub archived: bool,
}

/// A role's workers. `mark` is the most urgent state among them; `None`:
/// not started.
#[derive(Clone, Debug, PartialEq)]
pub struct Stage {
    pub title: String,
    pub mark: Option<State>,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    /// The workers that wait for the user (they're in their stage too).
    pub waiting: Vec<Row>,
    pub stages: Vec<Stage>,
    /// Threads under the root, and how many of them work or wait.
    pub workers: usize,
    pub busy: usize,
}

/// `root` and the threads under it, each once, parents before children:
/// (id, title, parent in the run, archived). `live` and `archived` are
/// (id, title, parent) of the app's threads and its archived ones.
pub fn family(
    root: &str,
    live: &[(String, String, Option<ThreadParent>)],
    archived: &[(String, String, Option<ThreadParent>)],
) -> Vec<(String, String, Option<String>, bool)> {
    let all: Vec<_> =
        live.iter().map(|t| (t, false)).chain(archived.iter().map(|t| (t, true))).collect();
    let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, ((_, _, parent), _)) in all.iter().enumerate() {
        if let Some(ThreadParent::Thread(p)) = parent {
            children.entry(p.as_str()).or_default().push(i);
        }
    }
    // A root that's gone (archived, for a list without archived threads)
    // has no run, even when threads under it live on.
    let Some(((id, title, _), archived)) = all.iter().find(|((id, ..), _)| id == root) else {
        return Vec::new();
    };
    let mut out = vec![(id.clone(), title.clone(), None, *archived)];
    let mut seen: HashSet<&str> = HashSet::from([root]);
    let mut queue = vec![root];
    while let Some(parent) = queue.pop() {
        for &i in children.get(parent).map_or(&[][..], Vec::as_slice) {
            let ((id, title, _), archived) = all[i];
            if seen.insert(id) {
                out.push((id.clone(), title.clone(), Some(parent.to_owned()), archived));
                queue.push(id);
            }
        }
    }
    out
}

/// Whether `reason` says the model was the role's first choice.
fn first_choice(reason: &str) -> bool {
    reason.contains("(1st choice")
}

/// The pane's run for `root` and its `members` (root first). `label`
/// names a record's model (and account).
pub fn build(
    root: &str,
    roles: &Roles,
    members: &[Member],
    label: impl Fn(&Record) -> String,
) -> Run {
    let titles: HashMap<&str, &str> =
        members.iter().map(|m| (m.id.as_str(), m.title.as_str())).collect();
    let row = |m: &Member| Row {
        id: m.id.clone(),
        title: m.title.clone(),
        under: m
            .parent
            .as_deref()
            .filter(|p| *p != root)
            .and_then(|p| titles.get(p))
            .map(|t| (*t).to_owned()),
        role_title: m.record.as_ref().map(|r| r.title.clone()),
        model: m.record.as_ref().map_or_else(|| m.model.clone(), &label),
        reason: m
            .record
            .as_ref()
            .map(|r| r.reason.clone())
            .filter(|r| !r.is_empty() && !first_choice(r)),
        state: State::of(m.running, m.waits, m.status.as_ref().is_some_and(|s| s.done)),
        status: m.status.as_ref().map(|s| s.text.clone()).filter(|t| !t.is_empty()),
        archived: m.archived,
    };
    let rows: Vec<(Option<&str>, Row)> =
        members.iter().map(|m| (m.record.as_ref().map(|r| r.role.as_str()), row(m))).collect();
    // The most urgent of its workers', not counting archived ones while
    // others are there.
    let stage = |title: String, rows: Vec<Row>| Stage {
        title,
        mark: rows
            .iter()
            .filter(|r| !r.archived)
            .map(|r| r.state)
            .min()
            .or_else(|| rows.iter().map(|r| r.state).min()),
        rows,
    };
    let of_role = |id: &str| -> Vec<Row> {
        rows.iter().filter(|(r, _)| *r == Some(id)).map(|(_, row)| row.clone()).collect()
    };
    let any_record = members.iter().any(|m| m.record.is_some());
    let mut stages: Vec<Stage> = Vec::new();
    if any_record {
        for role in &roles.roles {
            stages.push(stage(role.title.clone(), of_role(&role.id)));
        }
    }
    // Roles removed since: under the title the record kept.
    let mut gone: Vec<&str> = Vec::new();
    for (role, _) in &rows {
        if let Some(role) = role
            && roles.get(role).is_none()
            && !gone.contains(role)
        {
            gone.push(role);
        }
    }
    for role in gone {
        let rows = of_role(role);
        let title = rows.first().and_then(|r| r.role_title.clone()).unwrap_or_default();
        stages.push(stage(title, rows));
    }
    // Without a record: after the others.
    let none: Vec<Row> = rows.iter().filter(|(r, _)| r.is_none()).map(|(_, r)| r.clone()).collect();
    if !none.is_empty() {
        let title = if any_record { "No role" } else { "Threads" };
        stages.push(stage(title.to_owned(), none));
    }
    let workers: Vec<&Row> = rows.iter().filter(|(_, r)| r.id != root).map(|(_, r)| r).collect();
    Run {
        waiting: rows
            .iter()
            .filter(|(_, r)| r.state == State::Waits)
            .map(|(_, r)| r.clone())
            .collect(),
        stages,
        busy: workers.iter().filter(|r| matches!(r.state, State::Waits | State::Working)).count(),
        workers: workers.len(),
    }
}

/// The coordinators among `threads`, each once, in order.
pub fn coordinators(
    threads: impl Iterator<Item = String>,
    record: impl Fn(&str) -> Option<Record>,
) -> Vec<String> {
    let ids: BTreeSet<String> = threads.collect();
    ids.into_iter().filter(|id| is_coordinator(record(id).as_ref())).collect()
}

/// Whether `thread`'s record makes it a coordinator.
pub fn is_coordinator(record: Option<&Record>) -> bool {
    record.is_some_and(|r| r.role == COORDINATOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(clippy::unnecessary_wraps, reason = "a member takes its record as an Option")]
    fn rec(role: &str, title: &str, reason: &str) -> Option<Record> {
        Some(Record {
            role: role.into(),
            title: title.into(),
            model: Some(format!("hal.claude:{role}-model")),
            account: None,
            reason: reason.into(),
        })
    }

    fn member(id: &str, parent: Option<&str>, record: Option<Record>) -> Member {
        Member {
            id: id.into(),
            title: format!("{id} title"),
            parent: parent.map(str::to_owned),
            record,
            model: "Sonnet 5.5".into(),
            ..Member::default()
        }
    }

    fn label(r: &Record) -> String {
        r.model.clone().unwrap_or_default()
    }

    fn titles(stage: &Stage) -> Vec<&str> {
        stage.rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn summary(t: (&str, &str, Option<&str>)) -> (String, String, Option<ThreadParent>) {
        (t.0.into(), t.1.into(), t.2.map(|p| ThreadParent::Thread(p.into())))
    }

    #[test]
    fn the_family_is_found_by_parent_once_with_archived_ones() {
        let live = [
            ("c", "Coordinator", None),
            ("b1", "Build", Some("c")),
            ("n", "Nested", Some("b1")),
            ("x", "Elsewhere", None),
            // A cycle back to the root doesn't loop.
            ("loop", "Loop", Some("n")),
        ]
        .map(summary);
        let archived = [("old", "Old review", Some("c"))].map(summary);
        let mut fam = family("c", &live, &archived);
        fam.sort();
        let ids: Vec<(&str, Option<&str>, bool)> =
            fam.iter().map(|(id, _, p, a)| (id.as_str(), p.as_deref(), *a)).collect();
        assert_eq!(
            ids,
            [
                ("b1", Some("c"), false),
                ("c", None, false),
                ("loop", Some("n"), false),
                ("n", Some("b1"), false),
                ("old", Some("c"), true),
            ]
        );
        assert!(family("gone", &live, &archived).is_empty());
        // An archived coordinator whose worker lives on: no run among the
        // live threads.
        let live = [("kid", "Worker", Some("ar"))].map(summary);
        let archived = [("ar", "Archived coordinator", None)].map(summary);
        assert!(family("ar", &live, &[]).is_empty());
        assert_eq!(family("ar", &live, &archived).len(), 2, "the pane still shows it");
    }

    /// Only a thread started as the coordinator has a run, with or without
    /// workers: not a plain thread, one that started workers, nor a worker.
    #[test]
    fn only_threads_started_as_the_coordinator_have_a_run() {
        let record = |id: &str| match id {
            "alone" | "leads" => rec(COORDINATOR, "Coordinator", ""),
            "worker" => rec("builder", "Builder", ""),
            _ => None,
        };
        let of = |ids: &[&str]| coordinators(ids.iter().map(|s| (*s).to_owned()), record);
        assert_eq!(of(&["plain", "leads", "worker", "alone", "leads"]), ["alone", "leads"]);
        assert!(of(&["plain", "worker"]).is_empty());
    }

    /// Rows keep the app's order of its threads: the same input draws the
    /// same order every time, and two workers of a role never swap.
    #[test]
    fn rows_keep_the_apps_order() {
        let live = [
            ("c", "Coordinator", None),
            ("zb", "Stage 2", Some("c")),
            ("ab", "Stage 1", Some("c")),
            ("n", "Nested", Some("zb")),
        ]
        .map(summary);
        let first = family("c", &live, &[]);
        let ids: Vec<&str> = first.iter().map(|(id, ..)| id.as_str()).collect();
        assert_eq!(ids, ["c", "zb", "ab", "n"]);
        let members: Vec<Member> = first
            .iter()
            .map(|(id, _, parent, _)| {
                let role = if id == "c" { COORDINATOR } else { "builder" };
                member(id, parent.as_deref(), rec(role, "Role", ""))
            })
            .collect();
        let builders = |run: &Run| titles(&run.stages[1]).join(",");
        let once = build("c", &Roles::default(), &members, label);
        for _ in 0..20 {
            assert_eq!(family("c", &live, &[]), first);
            assert_eq!(builders(&build("c", &Roles::default(), &members, label)), builders(&once));
        }
        assert_eq!(builders(&once), "zb,ab,n");
    }

    #[test]
    fn workers_are_grouped_by_role_in_the_role_list_order() {
        let roles = Roles::default();
        let mut reviewer = member(
            "r",
            Some("c"),
            rec("code-reviewer", "Code reviewer", "x (1st choice, 80% left)"),
        );
        reviewer.running = true;
        let mut b2 = member(
            "b2",
            Some("c"),
            rec("builder", "Builder", "Opus on Work (2nd choice, 50% left). Skipped: …"),
        );
        b2.waits = true;
        let members = [
            member(
                "c",
                None,
                rec(COORDINATOR, "Coordinator", "it lists no models: the composer's model"),
            ),
            reviewer,
            member("b1", Some("c"), rec("builder", "Builder", "Opus (1st choice, 90% left)")),
            b2,
            member("plain", Some("c"), None),
            member("gone", Some("c"), rec("tester", "Tester", "")),
        ];
        let run = build("c", &roles, &members, label);
        let stage_titles: Vec<&str> = run.stages.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            stage_titles,
            [
                "Coordinator",
                "Builder",
                "Code reviewer",
                "Visual reviewer",
                "Design challenger",
                "Tester",
                "No role"
            ]
        );
        let builders = &run.stages[1];
        assert_eq!(titles(builders), ["b1", "b2"], "two builders, one stage");
        assert_eq!(builders.mark, Some(State::Waits), "the most urgent");
        assert_eq!(run.stages[2].mark, Some(State::Working));
        assert_eq!(run.stages[3].mark, None, "not started");
        // A reason only when it wasn't the first choice.
        assert_eq!(builders.rows[0].reason, None);
        assert!(builders.rows[1].reason.as_deref().unwrap().contains("2nd choice"));
        assert!(run.stages[0].rows[0].reason.is_some(), "the composer's model is said");
        // Without a record: its current model, after the others.
        assert_eq!(run.stages[6].rows[0].model, "Sonnet 5.5");
        assert_eq!(run.stages[6].rows[0].role_title, None);
        // A removed role keeps the title its record saved.
        assert_eq!(titles(&run.stages[5]), ["gone"]);
        // What waits for the user is listed first, too.
        assert_eq!(run.waiting.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["b2"]);
        assert_eq!((run.workers, run.busy), (5, 2));
    }

    #[test]
    fn done_only_when_the_worker_said_so_and_idle_rows_stay() {
        let roles = Roles::default();
        let mut said = member("r1", Some("c"), rec("code-reviewer", "Code reviewer", ""));
        said.status = Some(Status { text: "Signed off at abc123".into(), done: true });
        let mut idle = member("r2", Some("c"), rec("code-reviewer", "Code reviewer", ""));
        idle.status = Some(Status { text: "Reviewing".into(), done: false });
        let mut archived = member("r3", Some("c"), rec("code-reviewer", "Code reviewer", ""));
        archived.archived = true;
        let members =
            [member("c", None, rec(COORDINATOR, "Coordinator", "")), said, idle, archived];
        let run = build("c", &roles, &members, label);
        let rows = &run.stages[2].rows;
        let states: Vec<State> = rows.iter().map(|r| r.state).collect();
        assert_eq!(states, [State::Done, State::Idle, State::Idle], "no row is hidden");
        assert_eq!(rows[0].status.as_deref(), Some("Signed off at abc123"));
        assert!(rows[2].archived);
        assert_eq!(run.stages[2].mark, Some(State::Idle), "one done and two idle is idle");
        // An archived worker that's done doesn't mark a stage of idle ones.
        let mut gone = members.clone();
        gone[1].archived = true;
        assert_eq!(build("c", &roles, &gone, label).stages[2].mark, Some(State::Idle));
        // With every row archived, the mark falls back to them.
        for m in &mut gone[2..] {
            m.archived = true;
        }
        assert_eq!(build("c", &roles, &gone, label).stages[2].mark, Some(State::Idle));
        // Done only when each live worker said so.
        let mut all_done = members.clone();
        for m in &mut all_done[2..] {
            m.status = Some(Status { text: "Signed off".into(), done: true });
        }
        assert_eq!(build("c", &roles, &all_done, label).stages[2].mark, Some(State::Done));
        // Done and working is working.
        all_done[2].running = true;
        assert_eq!(build("c", &roles, &all_done, label).stages[2].mark, Some(State::Working));
        // A reviewer that comes back for a second round works again.
        let mut back = members[1].clone();
        back.running = true;
        assert_eq!(State::of(back.running, back.waits, true), State::Working);
    }

    #[test]
    fn a_nested_worker_names_its_parent() {
        let roles = Roles::default();
        let members = [
            member("c", None, rec(COORDINATOR, "Coordinator", "")),
            member("b", Some("c"), rec("builder", "Builder", "")),
            member("v", Some("b"), rec("visual-reviewer", "Visual reviewer", "")),
        ];
        let run = build("c", &roles, &members, label);
        let v = &run.stages[3].rows[0];
        assert_eq!(v.under.as_deref(), Some("b title"));
        assert_eq!(run.stages[1].rows[0].under, None, "the root's own workers");
    }

    #[test]
    fn threads_without_any_role_are_one_plain_group() {
        let run = build(
            "t",
            &Roles::default(),
            &[member("t", None, None), member("s", Some("t"), None)],
            label,
        );
        assert_eq!(run.stages.len(), 1);
        assert_eq!(run.stages[0].title, "Threads");
        assert_eq!(run.workers, 1);
    }
}
