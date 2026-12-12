//! Runs: the `gh` steps an operation ([`super::optable`]) or a view takes.
//!
//! A run is a [`Run`]: a queue of [`Step`]s, each one `gh` command,
//! run one after another. [`advance`] reads each answer and decides what
//! follows (more steps, the result, or the error), and keeps a list of what
//! GitHub confirmed so far, so a failure halfway says exactly what was
//! written and what wasn't. Writes are never retried on their own.

use std::collections::VecDeque;

use hal_sdk::json::Value;

use super::api::Answer;
use super::model::{self, IN_PROGRESS, Issue, Page, Repo};

/// Pages of open issues read at most (100 each).
pub(crate) const OPEN_PAGES: u32 = 10;
/// Pages of closed issues read at most, newest first.
pub(crate) const CLOSED_PAGES: u32 = 3;

// ---- Steps ---------------------------------------------------------------------------

/// One `gh` command.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cmd {
    /// `gh api --include -X <method> <path>`, with `body` on stdin.
    Api { method: &'static str, path: String, body: Option<Value> },
    /// `gh api --include graphql …` (its arguments, from [`model`]).
    Graphql(Vec<String>),
    /// Another `gh` command: its arguments, and what to write to its stdin.
    Gh { args: Vec<String>, stdin: Option<String> },
}

impl Cmd {
    /// The command line, and what goes to its stdin.
    pub(crate) fn args(&self) -> (Vec<String>, Option<String>) {
        match self {
            Cmd::Api { method, path, body } => {
                let mut args: Vec<String> =
                    ["gh", "api", "--include", "-X", method].map(str::to_owned).to_vec();
                args.push(path.clone());
                if body.is_some() {
                    args.extend(["--input".to_owned(), "-".to_owned()]);
                }
                (args, body.as_ref().map(Value::to_string))
            }
            Cmd::Graphql(args) => (args.clone(), None),
            Cmd::Gh { args, stdin } => (args.clone(), stdin.clone()),
        }
    }
}

/// What a step's answer means.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum What {
    /// A page of the issue list.
    ListPage,
    Show,
    Created,
    /// Read the issue an edit changes, to work out its labels.
    ReadForEdit(EditPlan),
    Patched(&'static str),
    Commented,
    /// `gh issue comment` with attachments (prints the comment's URL).
    Attached,
    /// Read a blocker's database id, then link (or unlink) it.
    BlockerId {
        issue: u64,
        blocker: u64,
        add: bool,
    },
    Linked {
        blocker: u64,
        add: bool,
    },
    /// Check the issue to be claimed exists and is open.
    ClaimCheck,
    LabelOn,
    LabelOff,
    /// Keep the answer's body as is (in `out`), for a check to read.
    Raw,
    /// A repository label made (its name); one that's already there is
    /// left as it is.
    LabelMade(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    pub(crate) cmd: Cmd,
    pub(crate) what: What,
}

/// What an edit changes, once the issue's labels are known.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct EditPlan {
    pub(crate) title: Option<String>,
    pub(crate) body: Option<String>,
    pub(crate) add: Vec<String>,
    pub(crate) remove: Vec<String>,
    /// `Some(None)`: clear it.
    pub(crate) priority: Option<Option<String>>,
    pub(crate) size: Option<Option<String>>,
    pub(crate) backlog: Option<bool>,
}

impl EditPlan {
    /// The labels after the edit, from `labels` before it; `None` if unchanged.
    pub(crate) fn labels(&self, labels: &[String]) -> Option<Vec<String>> {
        let mut out: Vec<String> = labels.to_vec();
        let drop_field = |out: &mut Vec<String>, field: &str| {
            out.retain(|l| {
                model::label_field(l).is_none_or(|(k, _)| !k.eq_ignore_ascii_case(field))
            });
        };
        if let Some(p) = &self.priority {
            drop_field(&mut out, "priority");
            out.extend(p.as_deref().map(model::priority_label));
        }
        if let Some(s) = &self.size {
            drop_field(&mut out, "size");
            out.extend(s.as_deref().map(model::size_label));
        }
        if let Some(b) = self.backlog {
            out.retain(|l| !l.eq_ignore_ascii_case(model::BACKLOG));
            if b {
                out.push(model::BACKLOG.to_owned());
            }
        }
        out.retain(|l| !self.remove.iter().any(|r| r.eq_ignore_ascii_case(l)));
        for l in &self.add {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                out.push(l.clone());
            }
        }
        (out != labels).then_some(out)
    }
}

/// What finishing a run changes here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Effect {
    /// The issue's `in progress` label is confirmed on or off.
    Label(String, bool),
    /// The claim was refused by GitHub (no such issue, closed): undo it.
    Unclaim(String),
    /// The issue is gone (404, 410): stop trying to label it.
    Forget(String),
}

/// Who a run is for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum For {
    /// An `issue-*` call's operation.
    Op(String),
    /// A view's list of a repository (`state`).
    ViewList(String),
    /// A view's issue.
    ViewShow(u64),
    /// Keeping the `in progress` label in step with a claim.
    Label,
    /// Checking GitHub for the outcome of an unknown write (its op id).
    Settle(String),
}

#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) for_: For,
    pub(crate) repo: Repo,
    pub(crate) number: u64,
    pub(crate) steps: VecDeque<Step>,
    /// What GitHub confirmed was written, in words.
    pub(crate) wrote: Vec<String>,
    /// Lines of the result, added as steps finish.
    pub(crate) out: Vec<String>,
    /// Issues read so far (lists, show).
    pub(crate) issues: Vec<Issue>,
    pub(crate) total: u64,
    pub(crate) complete: bool,
    pub(crate) pages: u32,
    pub(crate) max_pages: u32,
    pub(crate) states: String,
    pub(crate) effects: Vec<Effect>,
    /// How a read's answer is put for the caller.
    pub(crate) shape: Option<super::cli::Shape>,
    /// A claim run made the claim it checks (undo it if GitHub refuses).
    pub(crate) new_claim: bool,
    /// A claim run's check found the issue open.
    pub(crate) claim_checked: bool,
}

impl Run {
    pub(crate) fn new(for_: For, repo: Repo, number: u64) -> Run {
        Run {
            for_,
            repo,
            number,
            steps: VecDeque::new(),
            wrote: Vec::new(),
            out: Vec::new(),
            issues: Vec::new(),
            total: 0,
            complete: false,
            pages: 0,
            max_pages: 0,
            states: String::new(),
            effects: Vec::new(),
            shape: None,
            new_claim: false,
            claim_checked: false,
        }
    }

    pub(crate) fn then(mut self, cmd: Cmd, what: What) -> Run {
        self.steps.push_back(Step { cmd, what });
        self
    }

    pub(crate) fn issue_path(&self, rest: &str) -> String {
        format!("repos/{}/issues/{}{rest}", self.repo, self.number)
    }

    /// A list of `states` (`OPEN`, `CLOSED`, or both).
    pub(crate) fn list(for_: For, repo: Repo, states: &str) -> Run {
        let mut run = Run::new(for_, repo, 0);
        states.clone_into(&mut run.states);
        run.max_pages = if states == "OPEN" { OPEN_PAGES } else { CLOSED_PAGES };
        let args = model::list_args(&run.repo, states, None);
        run.then(Cmd::Graphql(args), What::ListPage)
    }

    pub(crate) fn show(for_: For, repo: Repo, number: u64) -> Run {
        let args = model::show_args(&repo, number);
        Run::new(for_, repo, number).then(Cmd::Graphql(args), What::Show)
    }

    pub(crate) fn label(repo: Repo, number: u64, on: bool) -> Run {
        let run = Run::new(For::Label, repo, number);
        let (cmd, what) = label_step(&run, on);
        run.then(cmd, what)
    }
}

pub(crate) fn label_step(run: &Run, on: bool) -> (Cmd, What) {
    if on {
        let body = Value::Object(
            [("labels".to_owned(), Value::Array(vec![Value::String(IN_PROGRESS.into())]))].into(),
        );
        (
            Cmd::Api { method: "POST", path: run.issue_path("/labels"), body: Some(body) },
            What::LabelOn,
        )
    } else {
        (
            Cmd::Api {
                method: "DELETE",
                path: run.issue_path("/labels/in%20progress"),
                body: None,
            },
            What::LabelOff,
        )
    }
}

/// A JSON object from pairs.
pub(crate) fn object(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub(crate) fn strings(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

/// What happens after a step's answer.
#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    /// Run the next step (if none is left, the run is done).
    Go,
    /// The run failed.
    Fail(String),
    /// A write step ended without an answer: whether it reached GitHub
    /// can't be told.
    Unknown(String),
}

impl Cmd {
    /// Whether running it changes something on GitHub.
    pub(crate) fn writes(&self) -> bool {
        match self {
            Cmd::Api { method, .. } => *method != "GET",
            Cmd::Graphql(_) => false,
            Cmd::Gh { .. } => true,
        }
    }
}

/// Whether a failed `gh` run never reached GitHub: it couldn't start, isn't
/// signed in, or couldn't connect.
fn never_sent(answer: &Answer) -> bool {
    let text = format!("{} {}", answer.body, answer.gh_error.as_deref().unwrap_or_default())
        .to_lowercase();
    crate::gh::setup_failure(&text)
        || [
            // Couldn't connect.
            "error connecting to",
            "no such host",
            "could not resolve host",
            "connection refused",
            // `gh` refused its arguments before asking anything.
            "unknown flag",
            "unknown shorthand flag",
            "no such file or directory",
            // gh's own wording, not a socket error's ("write tcp …: invalid argument").
            "invalid argument \"",
            "required flag",
            "accepts at most",
            "usage:",
        ]
        .iter()
        .any(|hint| text.contains(hint))
}

fn json(answer: &Answer) -> Option<Value> {
    Value::parse(&answer.body)
}

fn num(v: &Value, field: &str) -> u64 {
    v.get(field).and_then(Value::as_f64).map_or(0, |n| n as u64)
}

fn state_words(v: &Value) -> String {
    match (v.get("state").and_then(Value::as_str), v.get("state_reason").and_then(Value::as_str)) {
        (Some("closed"), Some("not_planned")) => "closed as not planned".into(),
        (Some("closed"), _) => "closed".into(),
        (Some(s), _) => s.to_owned(),
        _ => "state unknown".into(),
    }
}

/// Read a step's answer into the run. `ok`: `gh` exited 0. `writes`: the
/// step changes something ([`Cmd::writes`]).
pub(crate) fn advance(run: &mut Run, what: What, answer: &Answer, ok: bool, writes: bool) -> Next {
    // A write that got no HTTP answer may or may not have landed. The
    // `in progress` label is set again by the next call either way.
    let label = matches!(what, What::LabelOn | What::LabelOff);
    if writes && !ok && answer.status == 0 && !never_sent(answer) && !label {
        return Next::Unknown(format!(
            "gh ended without GitHub's answer ({}), so whether it was written can't be told.",
            answer.error()
        ));
    }
    // GitHub's 5xx on a write can come after the write landed (a create that
    // timed out on its way back, say).
    if writes && answer.status >= 500 && !label {
        return Next::Unknown(format!(
            "GitHub answered {} to it, which doesn't say whether it was written.",
            answer.status
        ));
    }
    let ok = ok && (answer.status == 0 || answer.ok());
    // A write GitHub accepted whose answer can't be read landed all the same.
    let unread = |what: &str| {
        Next::Unknown(format!(
            "GitHub accepted the {what}, but its answer couldn't be read, so what it made isn't known."
        ))
    };
    match what {
        What::ListPage => {
            if !ok {
                return Next::Fail(answer.error());
            }
            let page: Page = match model::parse_page(&answer.body) {
                Ok(p) => p,
                Err(e) => return Next::Fail(e),
            };
            run.pages += 1;
            run.total = page.total;
            run.issues.extend(page.issues);
            match page.next {
                Some(after) if run.pages < run.max_pages => {
                    let args = model::list_args(&run.repo, &run.states, Some(&after));
                    run.steps.push_front(Step { cmd: Cmd::Graphql(args), what: What::ListPage });
                }
                Some(_) => run.complete = false,
                None => run.complete = true,
            }
            Next::Go
        }
        What::Show => {
            // GraphQL can return 200 with a NOT_FOUND error and gh exits
            // nonzero. Only a missing issue in an accessible repository
            // is an empty search. A selected issue must still fail the send.
            if matches!(run.shape, Some(super::cli::Shape::Mentions { expand: false }))
                && answer.ok()
                && let Some(body) = json(answer)
                && body
                    .get("data")
                    .and_then(|d| d.get("repository"))
                    .and_then(|r| r.get("issue"))
                    .is_some_and(Value::is_null)
                && body.get("errors").and_then(Value::as_array).is_none_or(|errors| {
                    errors
                        .iter()
                        .all(|e| e.get("type").and_then(Value::as_str) == Some("NOT_FOUND"))
                })
            {
                return Next::Go;
            }
            if !ok {
                return Next::Fail(answer.error());
            }
            match model::parse_show(&answer.body) {
                Ok(issue) => {
                    run.issues = vec![issue];
                    Next::Go
                }
                Err(e) => Next::Fail(e),
            }
        }
        What::Created => {
            if !ok {
                return Next::Fail(answer.error());
            }
            let Some(v) = json(answer) else { return unread("create") };
            run.number = num(&v, "number");
            let url = v.get("html_url").and_then(Value::as_str).unwrap_or_default();
            run.wrote.push(format!("created #{}", run.number));
            run.out.push(format!(
                "Created #{} in {} ({}): {url}",
                run.number,
                run.repo,
                state_words(&v)
            ));
            // The blockers' steps were queued against issue 0.
            let number = run.number;
            for step in &mut run.steps {
                if let What::BlockerId { issue, .. } = &mut step.what {
                    *issue = number;
                }
            }
            Next::Go
        }
        What::ReadForEdit(plan) => {
            let Some(v) = json(answer).filter(|_| ok) else { return Next::Fail(answer.error()) };
            if v.get("pull_request").is_some() {
                return Next::Fail(format!("#{} is a pull request, not an issue.", run.number));
            }
            let labels: Vec<String> = v
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut body = Vec::new();
            if let Some(t) = &plan.title {
                body.push(("title", Value::String(t.clone())));
            }
            if let Some(b) = &plan.body {
                body.push(("body", Value::String(b.clone())));
            }
            if let Some(labels) = plan.labels(&labels) {
                body.push(("labels", strings(&labels)));
            }
            if !body.is_empty() {
                let path = run.issue_path("");
                run.steps.push_front(Step {
                    cmd: Cmd::Api { method: "PATCH", path, body: Some(object(body)) },
                    what: What::Patched("edited"),
                });
            }
            Next::Go
        }
        What::Patched(verb) => {
            if !ok {
                return Next::Fail(answer.error());
            }
            let Some(v) = json(answer) else { return unread("change") };
            run.wrote.push(format!("{verb} #{}", run.number));
            // Closing takes `in progress` off next: don't list it as staying.
            let labels: Vec<String> = v
                .get("labels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|l| l.get("name")?.as_str())
                .filter(|l| verb != "closed" || !l.eq_ignore_ascii_case(IN_PROGRESS))
                .map(str::to_owned)
                .collect();
            run.out.push(format!(
                "#{} is {} now{}: {}",
                run.number,
                state_words(&v),
                if labels.is_empty() {
                    String::new()
                } else {
                    format!(", labels {}", labels.join(", "))
                },
                v.get("html_url").and_then(Value::as_str).unwrap_or_default()
            ));
            Next::Go
        }
        What::Commented => {
            if !ok {
                return Next::Fail(answer.error());
            }
            let Some(v) = json(answer) else { return unread("comment") };
            run.wrote.push(format!("commented on #{}", run.number));
            run.out.push(format!(
                "Commented on #{}: {}",
                run.number,
                v.get("html_url").and_then(Value::as_str).unwrap_or_default()
            ));
            Next::Go
        }
        What::Attached => {
            if !ok {
                let lower = answer.body.to_ascii_lowercase();
                if lower.contains("unknown flag") && lower.contains("attach") {
                    return Next::Fail(format!(
                        "This gh can't upload attachments (it has no --attach). Nothing was \
                         sent. Update gh, or attach by hand: open \
                         https://github.com/{}/issues/{} and drag the file into a comment.",
                        run.repo, run.number
                    ));
                }
                return Next::Fail(answer.error());
            }
            let url = answer
                .body
                .lines()
                .find(|l| l.trim().starts_with("https://"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            run.wrote.push(format!("commented on #{} with attachments", run.number));
            run.out.push(format!("Commented on #{} with attachments: {url}", run.number));
            Next::Go
        }
        What::BlockerId { issue, blocker, add } => {
            let Some(v) = json(answer).filter(|_| ok) else {
                return Next::Fail(format!("Couldn't read blocker #{blocker}: {}", answer.error()));
            };
            let id = num(&v, "id");
            let base = format!("repos/{}/issues/{issue}/dependencies/blocked_by", run.repo);
            let cmd = if add {
                Cmd::Api {
                    method: "POST",
                    path: base,
                    body: Some(object([("issue_id", Value::Number(id as f64))])),
                }
            } else {
                Cmd::Api { method: "DELETE", path: format!("{base}/{id}"), body: None }
            };
            run.steps.push_front(Step { cmd, what: What::Linked { blocker, add } });
            Next::Go
        }
        What::Linked { blocker, add } => {
            if !ok {
                let verb = if add { "mark" } else { "unmark" };
                return Next::Fail(format!(
                    "Couldn't {verb} #{} as blocked by #{blocker}: {}",
                    run.number,
                    answer.error()
                ));
            }
            let words = if add { "blocked by" } else { "no longer blocked by" };
            run.wrote.push(format!("#{} {words} #{blocker}", run.number));
            run.out.push(format!("#{} is {words} #{blocker}.", run.number));
            Next::Go
        }
        What::ClaimCheck => {
            // Only a claim this call made is undone: a thread claiming again
            // keeps the claim it had, whatever GitHub says now.
            let key = run.repo.issue_key(run.number);
            let Some(v) = json(answer).filter(|_| ok) else {
                if run.new_claim {
                    run.effects.push(Effect::Unclaim(key));
                }
                return Next::Fail(format!("Not claimed: {}", answer.error()));
            };
            if v.get("pull_request").is_some()
                || v.get("state").and_then(Value::as_str) != Some("open")
            {
                if run.new_claim {
                    run.effects.push(Effect::Unclaim(key));
                }
                return Next::Fail(format!(
                    "Not claimed: #{} is {}.",
                    run.number,
                    if v.get("pull_request").is_some() {
                        "a pull request".into()
                    } else {
                        state_words(&v)
                    }
                ));
            }
            run.claim_checked = true;
            Next::Go
        }
        What::LabelMade(name) => {
            let exists = answer.status == 422 && answer.body.contains("already_exists");
            if exists {
                // Sent, and GitHub answered: say so, not "nothing was sent".
                run.wrote.push(format!("found label “{name}” already there, unchanged"));
                run.out.push(format!("Label “{name}” is already in {}; left as it is.", run.repo));
                return Next::Go;
            }
            if !ok {
                return Next::Fail(answer.error());
            }
            run.wrote.push(format!("created label “{name}”"));
            run.out.push(format!("Created label “{name}” in {}.", run.repo));
            Next::Go
        }
        What::Raw => {
            if !ok {
                return Next::Fail(answer.error());
            }
            run.out.push(answer.body.clone());
            Next::Go
        }
        What::LabelOn | What::LabelOff => {
            let on = what == What::LabelOn;
            // Removing a label that isn't there is done too.
            let key = run.repo.issue_key(run.number);
            let done = ok || (!on && answer.status == 404);
            if !done {
                if on && matches!(answer.status, 404 | 410) {
                    // The issue is gone: trying again would fail forever.
                    run.effects.push(Effect::Forget(key));
                }
                return Next::Fail(answer.error());
            }
            run.effects.push(Effect::Label(key, on));
            let n = run.number;
            if ok && on {
                run.wrote.push(format!("labelled #{n} `in progress`"));
            } else if ok {
                run.wrote.push(format!("took `in progress` off #{n}"));
                run.out.push(format!("Took `in progress` off #{n}."));
            }
            Next::Go
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> Repo {
        Repo::parse("o/r").unwrap()
    }

    fn answer(status: u16, body: &str) -> Answer {
        Answer { status, body: body.to_owned(), ..Answer::default() }
    }

    /// Run every step against canned answers, as the plugin would.
    fn drive(run: &mut Run, answers: &[(u16, &str)]) -> Result<(), String> {
        let mut answers = answers.iter();
        while let Some(step) = run.steps.pop_front() {
            let (status, body) = answers.next().expect("an answer for every step");
            let writes = step.cmd.writes();
            match advance(run, step.what, &answer(*status, body), *status < 300, writes) {
                Next::Fail(e) | Next::Unknown(e) => return Err(e),
                Next::Go => {}
            }
        }
        assert!(answers.next().is_none(), "unused answers");
        Ok(())
    }

    #[test]
    fn mention_search_reads_short_queries_and_distinguishes_missing_from_offline() {
        let query = |q: &str| {
            let (mut run, expand) = super::super::mentions::query(&repo(), &[q.into()]).unwrap();
            run.shape = Some(super::super::cli::Shape::Mentions { expand });
            run
        };
        let issue = r#"{"number":7,"state":"CLOSED","title":"Old","url":"https://github.com/o/r/issues/7"}"#;
        for (q, body) in [
            ("Old", format!(r#"{{"data":{{"search":{{"nodes":[{issue}]}}}}}}"#)),
            ("7", format!(r#"{{"data":{{"repository":{{"issue":{issue}}}}}}}"#)),
            (
                "",
                format!(r#"{{"data":{{"repository":{{"issues":{{"nodes":[{issue}]}}}}}}}}"#)
                    .replace("CLOSED", "OPEN"),
            ),
        ] {
            let mut run = query(q);
            drive(&mut run, &[(200, &body)]).unwrap();
            assert_eq!(run.issues[0].number, 7);
            assert_eq!(run.issues[0].open, q.is_empty());
        }
        let missing = r#"{"data":{"repository":{"issue":null}},"errors":[{"type":"NOT_FOUND"}]}"#;
        let mut run = query("404");
        let step = run.steps.pop_front().unwrap();
        assert!(matches!(
            advance(&mut run, step.what, &answer(200, missing), false, false),
            Next::Go
        ));
        assert!(run.issues.is_empty());
        assert!(drive(&mut query("404"), &[(503, "offline")]).is_err());
        let mut picked = query("404");
        picked.shape = Some(super::super::cli::Shape::Mentions { expand: true });
        assert!(drive(&mut picked, &[(200, missing)]).is_err());
    }

    #[test]
    fn a_label_already_there_is_done_and_other_refusals_fail() {
        let made = || {
            let cmd = Cmd::Api { method: "POST", path: "repos/o/r/labels".into(), body: None };
            Run::new(For::Op("l".into()), repo(), 0).then(cmd, What::LabelMade("backlog".into()))
        };
        let mut run = made();
        drive(&mut run, &[(201, r#"{"name":"backlog"}"#)]).unwrap();
        assert_eq!(run.wrote, ["created label “backlog”"]);
        let mut run = made();
        let exists = r#"{"message":"Validation Failed","errors":[{"resource":"Label","code":"already_exists","field":"name"}]}"#;
        drive(&mut run, &[(422, exists)]).unwrap();
        assert_eq!(run.wrote, ["found label “backlog” already there, unchanged"]);
        assert!(run.out[0].contains("already"));
        let mut run = made();
        assert!(drive(&mut run, &[(403, r#"{"message":"Must have admin rights"}"#)]).is_err());
    }

    #[test]
    fn create_then_link_blockers() {
        let mut run = Run::new(For::Op("op-1".into()), repo(), 0)
            .then(
                Cmd::Api { method: "POST", path: "repos/o/r/issues".into(), body: None },
                What::Created,
            )
            .then(
                Cmd::Api { method: "GET", path: "repos/o/r/issues/4".into(), body: None },
                What::BlockerId { issue: 0, blocker: 4, add: true },
            );
        drive(
            &mut run,
            &[
                (
                    201,
                    r#"{"number":12,"state":"open","html_url":"https://github.com/o/r/issues/12"}"#,
                ),
                (200, r#"{"id":987654,"number":4}"#),
                (201, "{}"),
            ],
        )
        .unwrap();
        assert_eq!(run.wrote, ["created #12", "#12 blocked by #4"]);
        assert!(run.out[0].starts_with("Created #12 in o/r (open)"));
    }

    #[test]
    fn a_failed_link_after_a_create_reports_the_create() {
        let mut run = Run::new(For::Op("op-1".into()), repo(), 0)
            .then(Cmd::Api { method: "POST", path: String::new(), body: None }, What::Created)
            .then(
                Cmd::Api { method: "GET", path: String::new(), body: None },
                What::BlockerId { issue: 0, blocker: 4, add: true },
            );
        let err = drive(
            &mut run,
            &[(201, r#"{"number":12,"state":"open"}"#), (404, r#"{"message":"Not Found"}"#)],
        )
        .unwrap_err();
        assert!(err.contains("blocker #4"));
        assert_eq!(run.wrote, ["created #12"]);
    }

    #[test]
    fn edits_compute_labels_from_the_issue() {
        let plan = EditPlan {
            title: Some("New".into()),
            priority: Some(Some("high".into())),
            size: Some(None),
            backlog: Some(false),
            add: vec!["ui".into()],
            remove: vec!["bug".into()],
            ..EditPlan::default()
        };
        let mut run = Run::new(For::Op("op-1".into()), repo(), 3).then(
            Cmd::Api { method: "GET", path: String::new(), body: None },
            What::ReadForEdit(plan),
        );
        let before = r#"{"number":3,"labels":[{"name":"priority: low"},{"name":"size: m"},{"name":"backlog"},{"name":"bug"},{"name":"docs"}]}"#;
        let step = run.steps.pop_front().unwrap();
        assert_eq!(advance(&mut run, step.what, &answer(200, before), true, false), Next::Go);
        let Cmd::Api { method, body: Some(body), .. } = &run.steps[0].cmd else { panic!() };
        assert_eq!(*method, "PATCH");
        assert_eq!(body.to_string(), r#"{"labels":["docs","priority: high","ui"],"title":"New"}"#);
    }

    #[test]
    fn edits_refuse_pull_requests() {
        let mut run = Run::new(For::Op("op-1".into()), repo(), 3).then(
            Cmd::Api { method: "GET", path: String::new(), body: None },
            What::ReadForEdit(EditPlan::default()),
        );
        let err = drive(&mut run, &[(200, r#"{"number":3,"pull_request":{}}"#)]).unwrap_err();
        assert!(err.contains("pull request"));
    }

    #[test]
    fn claims_on_closed_or_missing_issues_are_undone() {
        for (status, body) in [(200, r#"{"state":"closed"}"#), (404, r#"{"message":"Not Found"}"#)]
        {
            let mut run = Run::new(For::Op("op-1".into()), repo(), 3);
            run.new_claim = true;
            let mut run = run.then(
                Cmd::Api { method: "GET", path: String::new(), body: None },
                What::ClaimCheck,
            );
            assert!(drive(&mut run, &[(status, body)]).unwrap_err().starts_with("Not claimed"));
            assert_eq!(run.effects, [Effect::Unclaim("o/r#3".into())]);
        }
    }

    #[test]
    fn a_failed_reclaim_keeps_the_claim_it_had() {
        let mut run = Run::new(For::Op("op-1".into()), repo(), 3)
            .then(Cmd::Api { method: "GET", path: String::new(), body: None }, What::ClaimCheck);
        assert!(drive(&mut run, &[(502, r#"{"message":"Bad Gateway"}"#)]).is_err());
        assert!(run.effects.is_empty());
        assert!(!run.claim_checked);
    }

    fn one_step(cmd: Cmd, what: What, answer: &Answer, ok: bool) -> (Run, Next) {
        let mut run = Run::new(For::Op("op-1".into()), repo(), 3).then(cmd, what);
        let step = run.steps.pop_front().unwrap();
        let writes = step.cmd.writes();
        let next = advance(&mut run, step.what, answer, ok, writes);
        (run, next)
    }

    #[test]
    fn a_5xx_or_an_unreadable_2xx_on_a_write_is_unknown() {
        let post = || Cmd::Api { method: "POST", path: String::new(), body: None };
        let (_, next) = one_step(post(), What::Created, &answer(502, "<html>"), false);
        assert!(matches!(next, Next::Unknown(_)), "{next:?}");
        let (_, next) = one_step(post(), What::Created, &answer(201, "not json"), true);
        assert!(matches!(next, Next::Unknown(_)), "{next:?}");
        let (_, next) =
            one_step(post(), What::Commented, &answer(422, r#"{"message":"x"}"#), false);
        assert!(matches!(next, Next::Fail(_)), "a 4xx was refused: {next:?}");
        // A read's 5xx is just a failure.
        let get = Cmd::Api { method: "GET", path: String::new(), body: None };
        let (_, next) = one_step(get, What::ClaimCheck, &answer(502, "{}"), false);
        assert!(matches!(next, Next::Fail(_)));
    }

    #[test]
    fn gh_refusing_its_arguments_never_sent_anything() {
        let gh = || Cmd::Gh { args: vec![], stdin: None };
        let flag = Answer { body: "unknown flag: --attach".into(), ..Answer::default() };
        let (_, next) = one_step(gh(), What::Attached, &flag, false);
        let Next::Fail(err) = next else { panic!("{next:?}") };
        assert!(err.contains("can't upload attachments"), "{err}");
        let missing = Answer {
            body: "open /tmp/x.png: no such file or directory".into(),
            ..Answer::default()
        };
        let (_, next) = one_step(gh(), What::Attached, &missing, false);
        assert!(matches!(next, Next::Fail(_)), "{next:?}");
    }

    #[test]
    fn labelling_a_gone_issue_stops_trying() {
        let mut run = Run::label(repo(), 3, true);
        assert!(drive(&mut run, &[(410, r#"{"message":"Gone"}"#)]).is_err());
        assert_eq!(run.effects, [Effect::Forget("o/r#3".into())]);
    }

    #[test]
    fn removing_a_missing_label_counts_as_done() {
        let mut run = Run::label(repo(), 3, false);
        drive(&mut run, &[(404, r#"{"message":"Label does not exist"}"#)]).unwrap();
        assert_eq!(run.effects, [Effect::Label("o/r#3".into(), false)]);
        let mut run = Run::label(repo(), 3, true);
        assert!(drive(&mut run, &[(500, "{}")]).is_err());
        assert!(run.effects.is_empty());
    }

    #[test]
    fn a_write_without_an_answer_is_unknown_but_one_never_sent_failed() {
        let post = || {
            Run::new(For::Op("op-1".into()), repo(), 0)
                .then(Cmd::Api { method: "POST", path: String::new(), body: None }, What::Created)
        };
        let gone =
            Answer { gh_error: Some("stream error: connection reset".into()), ..Answer::default() };
        let mut run = post();
        let step = run.steps.pop_front().unwrap();
        assert!(matches!(advance(&mut run, step.what, &gone, false, true), Next::Unknown(_)));
        let offline = Answer {
            gh_error: Some("error connecting to api.github.com".into()),
            ..Answer::default()
        };
        let mut run = post();
        let step = run.steps.pop_front().unwrap();
        assert!(matches!(advance(&mut run, step.what, &offline, false, true), Next::Fail(_)));
        // A read without an answer just failed.
        let mut run = Run::show(For::Op("op-1".into()), repo(), 3);
        let step = run.steps.pop_front().unwrap();
        assert!(matches!(advance(&mut run, step.what, &gone, false, false), Next::Fail(_)));
    }

    #[test]
    fn lists_follow_pages_up_to_the_cap() {
        let page = |more: bool| {
            format!(
                r#"{{"data":{{"repository":{{"issues":{{"totalCount":500,"pageInfo":{{"hasNextPage":{more},"endCursor":"C"}},"nodes":[{{"number":1,"title":"a","state":"OPEN"}}]}}}}}}}}"#
            )
        };
        let mut run = Run::list(For::ViewList("OPEN".into()), repo(), "CLOSED");
        let (p1, p2, p3) = (page(true), page(true), page(true));
        drive(&mut run, &[(200, &p1), (200, &p2), (200, &p3)]).unwrap();
        assert_eq!(run.pages, CLOSED_PAGES);
        assert!(!run.complete);
        assert_eq!(run.issues.len(), 3);
        let mut run = Run::list(For::ViewList("OPEN".into()), repo(), "OPEN");
        let last = page(false);
        drive(&mut run, &[(200, &last)]).unwrap();
        assert!(run.complete);
    }
}
