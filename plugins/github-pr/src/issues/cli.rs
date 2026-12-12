//! The `issue-*` methods' words: parsing their arguments, building the
//! steps each write takes, and putting results as text (or `--json`).
//! [`super`] checks the target, terms and claims and starts the runs.

use hal_sdk::json::Value;
use std::fmt::Write as _;

use super::claims::{Claim, Claims};
use super::model::{self, Issue, Repo};
use super::ops::{Cmd, EditPlan, For, Run, What, object, strings};
use super::{old_tasks, ready};

pub(crate) const SKILL_NAME: &str = "github-issues";

pub(crate) const SKILL_DESCRIPTION: &str = "Use to read, file, claim, comment on or close the \
repository's GitHub issues through the app (`hal call github-pr issue-…`), to find ready work \
in them, or to attach a screenshot to one.";

pub(crate) const SKILL: &str = r#"# GitHub issues through Hal

The GitHub PR plugin reads and writes a repository's GitHub issues for you: `hal call
github-pr issue-<method> …`. Use these, not `gh issue …`, for writes: every write is checked
(right repository, no private terms) before anything is sent, and it works where `gh` can't
run.

## Every call is an operation: read its result

A call that talks to GitHub starts an operation, and `hal call` waits for it (up to 45 s) and
prints its result in the same call. If it gives up first, or you reach the plugin another way,
the answer's first line is `hal-pending/1 issue-result <id>`: then read the result yourself
**before moving on**, after every write:

    hal call github-pr issue-result <id>

The answer's first line is `op <id> done`, `op <id> failed`, `op <id> unknown`, or the
`hal-pending/1` line again while it still runs (ask again). `done` is a success; `failed` and
`unknown` come back as errors (a non-zero exit from the CLI), so a script never takes an
unknown write for a done one. Refusals before anything is sent (a private term, the wrong
repository, a claim another thread holds, an op id used for another request) are errors at
once, with no operation. For a write it says plainly whether
it happened: `Written: yes.`, `Written: no. Nothing was changed on GitHub.`, `Written: partly`
(with what was done), or `Written: unknown`.

**Every write needs `--op <id>`**: an id you make up for that one request, 3 to 64 letters,
digits, dots, dashes or underscores, such as the issue's subject and a few random characters
(`fix-sidebar-k3f9`, `close-12-x7q2`). The id is bound to the exact request (the repository,
your thread, the method and every argument). Sending the same request with the same id again
never writes twice: it returns that operation's state. The same id with anything different is
refused. So:

- After a failure, or to make a different request, use a **new** id.
- `unknown` means the request may or may not have reached GitHub (`gh` was cut off, the app
  restarted). It's never retried. Ask for the result again: it checks GitHub (a created issue
  carries a hidden `<!-- hal-op: <id> -->` line in its body, so it can be found) and settles it
  as done or failed. Don't repeat an unknown write under a new id until a check says it wasn't
  written.

Results are kept for the last 200 operations; writes survive restarts. Reads take `--op` too,
but don't need it.

## Reading

- `issue-list [--state open|closed|all] [--label <l>]… [--ready] [--repo owner/repo] [--json]`:
  open issues by default, newest activity first: up to 1000 open ones, or the 300 most
  recently updated with `--state closed` or `all`. `--label` keeps issues with every label given.
- `issue-ready [--repo owner/repo] [--json]`: issues ready to pick up, in the order to take them.
- `issue-show <n> [--repo owner/repo] [--json]`: the issue with its body, labels, blockers,
  what it blocks, its claim and its latest 100 comments.

Reads go to the repository configured for this checkout, else its `origin`; `--repo` reads
any repository `gh` can see. `<n>` is a number, `#12`, or the issue's URL; in
hali-hq/halicarnassus, an id of its old `.tasks/` tracker (`T-k3f9`) reads the issue it became.

## Writing

Every write below also takes `--op <id>` (required).

- `issue-create "<title>" [--body "<markdown>"] [--priority urgent|high|medium|low]
  [--size xs|s|m|l|xl] [--label <l>]… [--status backlog|todo] [--blocked-by <n>]…`
- `issue-edit <n> [--title …] [--body …] [--priority …|none] [--size …|none] [--label <l>]…
  [--unlabel <l>]… [--status backlog|todo] [--blocked-by <n>]… [--unblock <n>]…`
- `issue-comment <n> "<text>" [--file <path>]…`: `--file` uploads an image or video with the
  comment (nothing is committed).
- `issue-claim <n>` / `issue-unclaim <n>`: say you're working on it, or stop.
- `issue-close <n> "<closing comment>" [--reason completed|not-planned]`: from the main
  checkout, `--no-comment` instead of the comment closes it without posting one.
- `issue-reopen <n> ["<comment>"]`
- `issue-label-create "<name>" [--color <hex>] [--description "<text>"]`: a repository label
  (one that's already there is left as it is).

To check text before sending it, `issue-check [--title …] [--body …] [--label <l>]…
[--comment …] [--file-name …]… [--url …]…` runs the same private-terms check and sends
nothing (no `--op`): it answers `Passed` or names the field that failed.

Writes go only to the repository configured for this clone, and only from a checkout whose
`origin` is that repository. The user turns them on once per clone:

    git config hal.issues-repo <owner>/<repo>

Without it every write is refused. Before anything is sent, every title, body, comment, label,
file name and URL is checked against the clone's private-terms list
(`.git/hooks/private-terms.txt`); a match, or a missing or empty list, refuses the write and
names the field, never the term. Rewrite the text and try again.

## Fields

Priority, size and backlog are labels: `priority: high`, `size: m`, `backlog` (open, not wanted
yet). `in progress` is set while a thread holds a claim. Blockers are GitHub's issue
dependencies.

An issue is **ready** when it's open, not `backlog`, not claimed and every blocker is closed (a
blocker that can't be read counts as open). `issue-ready` lists them most urgent first, then
oldest. Take the first.

## Working on an issue

1. `issue-show` it, then `issue-claim` it, and read the claim's result. A claim held by another
   thread is refused and names it: ask the user before taking it over (`issue-unclaim` frees
   it).
2. Do the work. `issue-comment` what's worth keeping: decisions, blockers, a screenshot with
   `--file`.
3. `issue-close <n> "<what changed and where>" --op <id>`. From a worktree branch this only
   records it as finished on that branch: the issue stays open until the branch is merged, then
   it's closed from the main checkout with `issue-close <n> --op <new id>` (the recorded comment
   is posted then).

Claims are kept on this device, per thread; the `in progress` label shows them on GitHub.
"#;

/// How a read's issues are put for the caller.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shape {
    List { ready: bool, labels: Vec<String>, json: bool },
    Show { json: bool },
    Mentions { expand: bool },
}

/// `--name value` options and `--flag` switches, after positional args.
#[derive(Debug, Default)]
pub(crate) struct Args {
    pub(crate) positional: Vec<String>,
    pub(super) options: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["ready", "json", "no-comment"];

impl Args {
    pub(crate) fn parse(method: &str, args: Vec<String>) -> Result<Args, String> {
        let mut out = Args::default();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            // Text with spaces is never an option, even when it starts with `--`.
            if let Some(name) =
                arg.strip_prefix("--").filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
            {
                if SWITCHES.contains(&name) {
                    out.options.push((name.to_owned(), None));
                } else {
                    let value = it.next().ok_or_else(|| format!("--{name} needs a value."))?;
                    out.options.push((name.to_owned(), Some(value)));
                }
            } else {
                out.positional.push(arg);
            }
        }
        let allowed: &[&str] = match method {
            "issue-list" => &["state", "label", "ready", "repo", "json"],
            "issue-ready" => &["repo", "json"],
            "issue-show" => &["repo", "json"],
            "issue-create" => {
                &["body", "priority", "size", "label", "status", "blocked-by", "repo"]
            }
            "issue-edit" => &[
                "title",
                "body",
                "priority",
                "size",
                "label",
                "unlabel",
                "status",
                "blocked-by",
                "unblock",
                "repo",
            ],
            "issue-comment" => &["file", "repo"],
            "issue-close" => &["reason", "no-comment", "repo"],
            "issue-check" => &["title", "body", "label", "comment", "file-name", "url"],
            "issue-label-create" => &["color", "description", "repo"],
            _ => &["repo"],
        };
        // `issue-check` sends nothing, so it has no operation to name.
        let takes_op = method != "issue-check";
        if let Some((name, _)) = out
            .options
            .iter()
            .find(|(n, _)| (n != "op" || !takes_op) && !allowed.contains(&n.as_str()))
        {
            return Err(format!(
                "{method} doesn't take --{name}. `hal call github-pr help` lists what it takes."
            ));
        }
        Ok(out)
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(n, _)| n == name)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(n, _)| n == name).and_then(|(_, v)| v.as_deref())
    }

    pub(crate) fn all(&self, name: &str) -> Vec<&str> {
        self.options.iter().filter(|(n, _)| n == name).filter_map(|(_, v)| v.as_deref()).collect()
    }

    /// The request's words for its fingerprint: the positional words, then
    /// each option as given, `--op` left out.
    pub(crate) fn canonical(&self) -> Vec<String> {
        let mut out = self.positional.clone();
        for (name, value) in self.options.iter().filter(|(n, _)| n != "op") {
            out.push(format!("--{name}"));
            out.extend(value.iter().cloned());
        }
        out
    }

    /// The text after the issue number (a comment), joined.
    pub(crate) fn text_after(&self, skip: usize) -> String {
        self.positional
            .iter()
            .skip(skip)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned()
    }
}

/// An issue named as `12`, `#12`, `owner/repo#12`, its URL or the old
/// tracker's id (`T-k3f9`, see [`old_tasks`]): the repository when it names
/// one, and the number.
pub(crate) fn parse_issue(s: &str) -> Option<(Option<Repo>, u64)> {
    let s = s.trim();
    if old_tasks::is_task_id(s) {
        let (repo, n) = old_tasks::resolve(s)?;
        return Some((Some(repo), n));
    }
    if let Some(rest) = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("http://github.com/"))
        .or_else(|| s.strip_prefix("github.com/"))
    {
        let mut parts = rest.split('/');
        let (owner, name, kind, n) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if kind != "issues" {
            return None;
        }
        let n = n.split(['#', '?']).next()?.parse().ok().filter(|n| *n > 0)?;
        return Some((Some(Repo::parse(&format!("{owner}/{name}"))?), n));
    }
    if let Some((repo, n)) = s.split_once('#').filter(|(r, _)| !r.is_empty()) {
        return Some((Some(Repo::parse(repo)?), n.parse().ok().filter(|n| *n > 0)?));
    }
    s.trim_start_matches('#').parse().ok().filter(|n| *n > 0).map(|n| (None, n))
}

/// Blocker numbers from `--blocked-by`/`--unblock`: repeatable, and each may
/// list several (`3,4` or `#3 #4`).
pub(crate) fn parse_numbers(values: &[&str]) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for v in values.iter().flat_map(|v| v.split([',', ' '])).filter(|v| !v.trim().is_empty()) {
        match parse_issue(v) {
            Some((None, n)) => {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
            _ => return Err(format!("“{v}” isn't an issue number of this repository.")),
        }
    }
    Ok(out)
}

fn check_priority(p: &str) -> Result<Option<String>, String> {
    if p.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    model::priority_of(p)
        .map(|n| Some(model::priority_name(n).to_owned()))
        .ok_or_else(|| format!("Unknown priority {p}: use urgent, high, medium, low or none."))
}

fn check_size(s: &str) -> Result<Option<String>, String> {
    let lower = s.to_lowercase();
    if lower == "none" {
        return Ok(None);
    }
    model::SIZES
        .contains(&lower.as_str())
        .then_some(Some(lower))
        .ok_or_else(|| format!("Unknown size {s}: use xs, s, m, l, xl or none."))
}

fn check_status(s: &str) -> Result<bool, String> {
    match s {
        "backlog" => Ok(true),
        "todo" => Ok(false),
        _ => Err(format!(
            "Unknown status {s}: use backlog or todo (issue-close and issue-reopen do the rest)."
        )),
    }
}

/// What a write sends, by field, for the private-terms check.
pub(crate) type Fields = Vec<(&'static str, String)>;

/// `issue-create`: its run, and the fields it sends.
pub(crate) fn create(repo: &Repo, op: &str, args: &Args) -> Result<(Run, Fields), String> {
    let title = args.positional.join(" ").trim().to_owned();
    if title.is_empty() {
        return Err("Give it a title: hal call github-pr issue-create \"<title>\"".into());
    }
    let body = args.get("body").unwrap_or_default().trim().to_owned();
    let mut labels: Vec<String> = Vec::new();
    for l in args.all("label") {
        if !labels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
            labels.push(l.trim().to_owned());
        }
    }
    if let Some(p) = args.get("priority").map(check_priority).transpose()?.flatten() {
        labels.push(model::priority_label(&p));
    }
    if let Some(s) = args.get("size").map(check_size).transpose()?.flatten() {
        labels.push(model::size_label(&s));
    }
    if args.get("status").map(check_status).transpose()? == Some(true) {
        labels.push(model::BACKLOG.to_owned());
    }
    let blockers = parse_numbers(&args.all("blocked-by"))?;
    let mut fields: Fields = vec![("title", title.clone()), ("body", body.clone())];
    fields.extend(labels.iter().map(|l| ("label", l.clone())));
    fields.push(("operation id", op.to_owned()));
    let body = model::with_marker(&body, op);
    let mut payload = vec![("title", Value::String(title)), ("body", Value::String(body))];
    if !labels.is_empty() {
        payload.push(("labels", strings(&labels)));
    }
    let path = format!("repos/{repo}/issues");
    fields.push(("URL", path.clone()));
    let mut run = Run::new(For::Op(op.to_owned()), repo.clone(), 0)
        .then(Cmd::Api { method: "POST", path, body: Some(object(payload)) }, What::Created);
    for b in blockers {
        run = run.then(
            Cmd::Api { method: "GET", path: format!("repos/{repo}/issues/{b}"), body: None },
            What::BlockerId { issue: 0, blocker: b, add: true },
        );
    }
    Ok((run, fields))
}

/// `issue-edit`.
pub(crate) fn edit(repo: &Repo, n: u64, op: &str, args: &Args) -> Result<(Run, Fields), String> {
    let plan = EditPlan {
        title: args.get("title").map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()),
        body: args.get("body").map(|b| b.trim().to_owned()),
        add: args.all("label").into_iter().map(|l| l.trim().to_owned()).collect(),
        remove: args.all("unlabel").into_iter().map(|l| l.trim().to_owned()).collect(),
        priority: args.get("priority").map(check_priority).transpose()?,
        size: args.get("size").map(check_size).transpose()?,
        backlog: args.get("status").map(check_status).transpose()?,
    };
    let block = parse_numbers(&args.all("blocked-by"))?;
    let unblock = parse_numbers(&args.all("unblock"))?;
    if block.contains(&n) {
        return Err(format!("#{n} can't be blocked by itself."));
    }
    if plan == EditPlan::default() && block.is_empty() && unblock.is_empty() {
        return Err("Nothing to change: give --title, --body, --label, --priority… ".into());
    }
    let mut fields: Fields = Vec::new();
    fields.extend(plan.title.iter().map(|t| ("title", t.clone())));
    fields.extend(plan.body.iter().map(|b| ("body", b.clone())));
    fields.extend(plan.add.iter().map(|l| ("label", l.clone())));
    let mut run = Run::new(For::Op(op.to_owned()), repo.clone(), n);
    fields.push(("URL", run.issue_path("")));
    let changes_issue = plan != EditPlan::default();
    if changes_issue {
        let path = run.issue_path("");
        run = run.then(Cmd::Api { method: "GET", path, body: None }, What::ReadForEdit(plan));
    }
    for (list, add) in [(block, true), (unblock, false)] {
        for b in list {
            run = run.then(
                Cmd::Api { method: "GET", path: format!("repos/{repo}/issues/{b}"), body: None },
                What::BlockerId { issue: n, blocker: b, add },
            );
        }
    }
    Ok((run, fields))
}

/// `issue-comment`: plain text goes through the REST API; with files,
/// `gh issue comment --attach` uploads them.
pub(crate) fn comment(
    repo: &Repo,
    n: u64,
    op: &str,
    text: &str,
    files: &[&str],
) -> Result<(Run, Fields), String> {
    if text.is_empty() && files.is_empty() {
        return Err("Nothing to say: give the comment's text.".into());
    }
    let mut fields: Fields = vec![("comment", text.to_owned()), ("operation id", op.to_owned())];
    let text = &model::with_marker(text, op);
    for f in files {
        let name = hal_sdk::path::file_name(f);
        fields.push(("file name", name.to_owned()));
        if !hal_sdk::path::is_absolute(f) {
            return Err(format!("--file takes an absolute path: {f}"));
        }
    }
    let run = Run::new(For::Op(op.to_owned()), repo.clone(), n);
    fields.push(("URL", run.issue_path("/comments")));
    if files.is_empty() {
        let path = run.issue_path("/comments");
        let body = object([("body", Value::String(text.to_owned()))]);
        return Ok((
            run.then(Cmd::Api { method: "POST", path, body: Some(body) }, What::Commented),
            fields,
        ));
    }
    let mut args: Vec<String> = ["gh", "issue", "comment"].map(str::to_owned).to_vec();
    args.extend([n.to_string(), "-R".into(), repo.to_string(), "--body-file".into(), "-".into()]);
    for f in files {
        args.extend(["--attach".into(), (*f).to_owned()]);
    }
    Ok((run.then(Cmd::Gh { args, stdin: Some(text.to_owned()) }, What::Attached), fields))
}

/// `issue-label-create`: a repository label with a colour (six hex digits)
/// and a description. One that's already there is done, and left as it is.
pub(crate) fn label_create(repo: &Repo, op: &str, args: &Args) -> Result<(Run, Fields), String> {
    let name = args.positional.join(" ").trim().to_owned();
    if name.is_empty() {
        return Err("Name the label: hal call github-pr issue-label-create \"<name>\"".into());
    }
    let color = args.get("color").unwrap_or("ededed").trim().trim_start_matches('#').to_lowercase();
    if color.len() != 6 || !color.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("--color takes six hex digits (like d73a4a), not “{color}”."));
    }
    let description = args.get("description").unwrap_or_default().trim().to_owned();
    let path = format!("repos/{repo}/labels");
    let fields: Fields = vec![
        ("label", name.clone()),
        ("label description", description.clone()),
        ("operation id", op.to_owned()),
        ("URL", path.clone()),
    ];
    let mut body = vec![("name", Value::String(name.clone())), ("color", Value::String(color))];
    if !description.is_empty() {
        body.push(("description", Value::String(description)));
    }
    let run = Run::new(For::Op(op.to_owned()), repo.clone(), 0)
        .then(Cmd::Api { method: "POST", path, body: Some(object(body)) }, What::LabelMade(name));
    Ok((run, fields))
}

/// `issue-check`'s fields: every option given, by the name of the field it
/// stands for. Nothing is sent; the caller checks them against the terms.
pub(crate) fn check_fields(args: &Args) -> Result<Fields, String> {
    if let Some(word) = args.positional.first() {
        return Err(format!("issue-check takes only options; “{word}” isn't one."));
    }
    let mut fields: Fields = Vec::new();
    for (option, field) in [
        ("title", "title"),
        ("body", "body"),
        ("label", "label"),
        ("comment", "comment"),
        ("file-name", "file name"),
        ("url", "URL"),
    ] {
        fields.extend(args.all(option).into_iter().map(|v| (field, v.to_owned())));
    }
    if fields.is_empty() {
        return Err("Nothing to check: give --title, --body, --label, --comment, --file-name or \
                    --url."
            .into());
    }
    Ok(fields)
}

/// Closing (from the main checkout) or reopening, with a comment first.
pub(crate) fn set_state(repo: &Repo, n: u64, op: &str, close: Option<&str>, comment: &str) -> Run {
    let mut run = Run::new(For::Op(op.to_owned()), repo.clone(), n);
    if !comment.is_empty() {
        let path = run.issue_path("/comments");
        // Marked like every comment, so a check can find it ([`super::settle`]).
        let body = object([("body", Value::String(model::with_marker(comment, op)))]);
        run = run.then(Cmd::Api { method: "POST", path, body: Some(body) }, What::Commented);
    }
    let path = run.issue_path("");
    let (body, verb) = match close {
        Some(reason) => (
            object([
                ("state", Value::String("closed".into())),
                ("state_reason", Value::String(reason.into())),
            ]),
            "closed",
        ),
        None => (object([("state", Value::String("open".into()))]), "reopened"),
    };
    run = run.then(Cmd::Api { method: "PATCH", path, body: Some(body) }, What::Patched(verb));
    if close.is_some() {
        let (cmd, what) = super::ops::label_step(&run, false);
        run = run.then(cmd, what);
    }
    run
}

pub(crate) fn close_reason(args: &Args) -> Result<&'static str, String> {
    match args.get("reason").unwrap_or("completed") {
        "completed" | "done" => Ok("completed"),
        "not-planned" | "not_planned" | "canceled" | "cancelled" => Ok("not_planned"),
        other => Err(format!("Unknown reason {other}: use completed or not-planned.")),
    }
}

/// `issue-claim`: check the issue is open, then set the label.
pub(crate) fn claim(repo: &Repo, n: u64, op: &str) -> Run {
    let run = Run::new(For::Op(op.to_owned()), repo.clone(), n);
    let path = run.issue_path("");
    let run = run.then(Cmd::Api { method: "GET", path, body: None }, What::ClaimCheck);
    let (cmd, what) = super::ops::label_step(&run, true);
    run.then(cmd, what)
}

// ---- Putting results -----------------------------------------------------------------

/// `secs` as GitHub's timestamps put it (`2026-12-04T16:40:00Z`).
pub(crate) fn iso(secs: u64) -> String {
    let t = secs % 86_400;
    format!("{}T{:02}:{:02}:{:02}Z", when(secs), t / 3600, t % 3600 / 60, t % 60)
}

pub(crate) fn when(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02}")
}

fn claim_words(claim: &Claim) -> String {
    match &claim.finished {
        Some(f) => format!("finished on branch {} by thread:{}", f.branch, claim.thread),
        None => format!("claimed by thread:{} since {}", claim.thread, when(claim.at)),
    }
}

/// One line for an issue in a list.
pub(crate) fn line(issue: &Issue, repo: &Repo, claims: &Claims) -> String {
    let mut parts = vec![format!("#{} {}", issue.number, issue.title)];
    if !issue.open {
        parts.push(if issue.reason == "NOT_PLANNED" {
            "closed (not planned)".into()
        } else {
            "closed".into()
        });
    }
    let mut tags: Vec<String> = Vec::new();
    if issue.priority() > 0 {
        tags.push(model::priority_name(issue.priority()).to_owned());
    }
    tags.extend(issue.size());
    if issue.backlog() {
        tags.push("backlog".into());
    }
    tags.extend(issue.plain_labels().map(str::to_owned));
    if !tags.is_empty() {
        parts.push(format!("[{}]", tags.join(", ")));
    }
    match claims.get(&repo.issue_key(issue.number)) {
        Some(c) => parts.push(claim_words(c)),
        None if issue.has_label(model::IN_PROGRESS) => {
            parts.push("in progress (claimed elsewhere)".into())
        }
        None => {}
    }
    if issue.open_blockers() > 0 {
        let open: Vec<String> =
            issue.blocked_by.iter().filter(|b| b.open).map(|b| format!("#{}", b.number)).collect();
        let hidden = if issue.unread_blockers > 0 {
            format!(" (+{} unreadable)", issue.unread_blockers)
        } else {
            String::new()
        };
        parts.push(format!("blocked by {}{hidden}", open.join(", ")));
    }
    parts.join(" · ")
}

fn issue_json(issue: &Issue, repo: &Repo, claims: &Claims, full: bool) -> Value {
    let claim = claims.get(&repo.issue_key(issue.number)).map_or(Value::Null, |c| {
        object([
            ("thread", Value::String(c.thread.clone())),
            ("at", Value::Number(c.at as f64)),
            (
                "finished-on",
                c.finished.as_ref().map_or(Value::Null, |f| Value::String(f.branch.clone())),
            ),
        ])
    });
    let links = |links: &[model::Link]| {
        Value::Array(
            links
                .iter()
                .map(|l| {
                    object([
                        ("number", Value::Number(l.number as f64)),
                        ("open", Value::Bool(l.open)),
                    ])
                })
                .collect(),
        )
    };
    let mut pairs = vec![
        ("number", Value::Number(issue.number as f64)),
        ("title", Value::String(issue.title.clone())),
        ("url", Value::String(issue.url.clone())),
        ("state", Value::String(if issue.open { "open" } else { "closed" }.into())),
        ("labels", strings(&issue.labels)),
        ("priority", Value::Number(f64::from(issue.priority()))),
        ("size", issue.size().map_or(Value::Null, Value::String)),
        ("backlog", Value::Bool(issue.backlog())),
        ("blocked-by", links(&issue.blocked_by)),
        ("open-blockers", Value::Number(issue.open_blockers() as f64)),
        ("blocking", links(&issue.blocking)),
        ("claim", claim),
        ("ready", Value::Bool(ready::is_ready(issue, repo, claims))),
        ("created", Value::Number(issue.created as f64)),
        ("updated", Value::Number(issue.updated as f64)),
    ];
    if full {
        pairs.push(("body", Value::String(issue.body.clone().unwrap_or_default())));
        pairs.push((
            "comments",
            Value::Array(
                issue
                    .comments
                    .iter()
                    .map(|c| {
                        object([
                            ("author", Value::String(c.author.clone())),
                            ("at", Value::Number(c.at as f64)),
                            ("body", Value::String(c.body.clone())),
                        ])
                    })
                    .collect(),
            ),
        ));
    }
    object(pairs)
}

/// A finished read, put as `shape` says.
pub(crate) fn put(run: &Run, shape: &Shape, claims: &Claims) -> String {
    let repo = &run.repo;
    match shape {
        Shape::Mentions { expand } => super::mentions::result(repo, &run.issues, *expand),
        Shape::Show { json } => {
            let Some(issue) = run.issues.first() else { return "No issue.".into() };
            if *json {
                return issue_json(issue, repo, claims, true).pretty();
            }
            show(issue, repo, claims)
        }
        Shape::List { ready: only_ready, labels, json } => {
            let keep = |i: &&Issue| labels.iter().all(|l| i.has_label(l));
            let issues: Vec<&Issue> = if *only_ready {
                ready::ready(&run.issues, repo, claims).into_iter().filter(keep).collect()
            } else {
                run.issues.iter().filter(keep).collect()
            };
            let more = (!run.complete).then(|| run.total.saturating_sub(run.issues.len() as u64));
            if *json {
                return object([
                    ("repo", Value::String(repo.to_string())),
                    (
                        "issues",
                        Value::Array(
                            issues.iter().map(|i| issue_json(i, repo, claims, false)).collect(),
                        ),
                    ),
                    ("unread", Value::Number(more.unwrap_or(0) as f64)),
                ])
                .pretty();
            }
            let what = match (*only_ready, issues.len()) {
                (true, 1) => "ready issue",
                (true, _) => "ready issues",
                (false, 1) => "issue",
                (false, _) => "issues",
            };
            let mut out = format!("{repo}: {} {what}", issues.len());
            if let Some(more) = more.filter(|m| *m > 0) {
                write!(out, " (read {} of {}; {more} not read)", run.issues.len(), run.total).ok();
            }
            out.push('\n');
            for i in issues {
                out.push('\n');
                out.push_str(&line(i, repo, claims));
            }
            out
        }
    }
}

fn show(issue: &Issue, repo: &Repo, claims: &Claims) -> String {
    let mut out = format!("# {repo}#{}: {}\n\n", issue.number, issue.title);
    let state = match (issue.open, issue.reason.as_str()) {
        (true, _) => "Open".to_owned(),
        (false, "NOT_PLANNED") => "Closed (not planned)".to_owned(),
        (false, _) => "Closed".to_owned(),
    };
    write!(
        out,
        "{state} · by {} · created {} · updated {}\n{}\n",
        issue.author,
        when(issue.created),
        when(issue.updated),
        issue.url
    )
    .ok();
    write!(out, "Priority: {}", model::priority_name(issue.priority())).ok();
    if let Some(s) = issue.size() {
        write!(out, " · Size: {s}").ok();
    }
    if issue.backlog() {
        out.push_str(" · Backlog");
    }
    let plain: Vec<&str> = issue.plain_labels().collect();
    if !plain.is_empty() {
        write!(out, " · Labels: {}", plain.join(", ")).ok();
    }
    out.push('\n');
    match claims.get(&repo.issue_key(issue.number)) {
        Some(c) => {
            writeln!(out, "Claim: {}", claim_words(c)).ok();
        }
        None if issue.has_label(model::IN_PROGRESS) => {
            out.push_str("Claim: in progress, but not by a thread on this device\n");
        }
        None => {}
    }
    if ready::is_ready(issue, repo, claims) {
        out.push_str("Ready to pick up.\n");
    }
    let link = |l: &model::Link| {
        let repo = if l.repo.is_empty() || l.repo == repo.to_string() {
            String::new()
        } else {
            l.repo.clone()
        };
        format!("- {repo}#{} {} ({})", l.number, l.title, if l.open { "open" } else { "closed" })
    };
    if !issue.blocked_by.is_empty() || issue.unread_blockers > 0 {
        out.push_str("\nBlocked by:\n");
        for l in &issue.blocked_by {
            out.push_str(&link(l));
            out.push('\n');
        }
        if issue.unread_blockers > 0 {
            writeln!(
                out,
                "- {} more that can't be read (they count as open)",
                issue.unread_blockers
            )
            .ok();
        }
    }
    if !issue.blocking.is_empty() {
        out.push_str("\nBlocks:\n");
        for l in &issue.blocking {
            out.push_str(&link(l));
            out.push('\n');
        }
    }
    let body = model::strip_markers(issue.body.as_deref().unwrap_or_default());
    let body = body.trim();
    write!(out, "\n{}\n", if body.is_empty() { "(No description.)" } else { body }).ok();
    if issue.earlier_comments > 0 {
        write!(out, "\n({} earlier comments not shown: see the URL.)\n", issue.earlier_comments)
            .ok();
    }
    for c in &issue.comments {
        write!(
            out,
            "\n## {} on {}\n\n{}\n",
            c.author,
            when(c.at),
            model::strip_markers(&c.body).trim()
        )
        .ok();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(method: &str, words: &[&str]) -> Result<Args, String> {
        Args::parse(method, words.iter().map(|w| (*w).to_owned()).collect())
    }

    fn repo() -> Repo {
        Repo::parse("example-org/example-app").unwrap()
    }

    #[test]
    fn issues_by_number_hash_slug_or_url() {
        assert_eq!(parse_issue("12"), Some((None, 12)));
        assert_eq!(parse_issue("#12"), Some((None, 12)));
        let hal = Repo::parse(old_tasks::REPO);
        assert_eq!(parse_issue("T-058q"), Some((hal, 5)));
        assert_eq!(parse_issue("T-zz00"), None);
        assert_eq!(parse_issue("o/r#3"), Some((Repo::parse("o/r"), 3)));
        assert_eq!(
            parse_issue("https://github.com/o/r/issues/9#issuecomment-1"),
            Some((Repo::parse("o/r"), 9))
        );
        assert_eq!(parse_issue("https://github.com/o/r/pull/9"), None);
        assert_eq!(parse_issue("0"), None);
        assert_eq!(parse_issue("abc"), None);
        assert_eq!(parse_numbers(&["3,#4", "4 5"]), Ok(vec![3, 4, 5]));
        assert!(parse_numbers(&["o/r#3"]).is_err());
    }

    #[test]
    fn methods_refuse_options_they_dont_take() {
        assert!(args("issue-claim", &["3", "--body", "x"]).unwrap_err().contains("--body"));
        assert!(args("issue-list", &["--ready", "--label", "ui"]).is_ok());
        assert!(args("issue-create", &["--body"]).unwrap_err().contains("needs a value"));
        let a = args("issue-comment", &["3", "--not an option", "really"]).unwrap();
        assert_eq!(a.text_after(1), "--not an option really");
    }

    #[test]
    fn create_sends_fields_as_labels_and_lists_every_field_for_the_check() {
        let a = args(
            "issue-create",
            &[
                "Fix",
                "it",
                "--body",
                "Why",
                "--priority",
                "High",
                "--size",
                "S",
                "--label",
                "ui",
                "--status",
                "backlog",
            ],
        )
        .unwrap();
        let (run, fields) = create(&repo(), "op-1", &a).unwrap();
        let Cmd::Api { body: Some(body), .. } = &run.steps[0].cmd else { panic!() };
        assert_eq!(
            body.to_string(),
            r#"{"body":"Why\n\n<!-- hal-op: op-1 -->","labels":["ui","priority: high","size: s","backlog"],"title":"Fix it"}"#
        );
        let names: Vec<&str> = fields.iter().map(|(f, _)| *f).collect();
        assert_eq!(
            names,
            ["title", "body", "label", "label", "label", "label", "operation id", "URL"]
        );
        assert!(create(&repo(), "op-1", &args("issue-create", &[]).unwrap()).is_err());
        let bad = args("issue-create", &["x", "--priority", "soon"]).unwrap();
        assert!(create(&repo(), "op-1", &bad).unwrap_err().contains("Unknown priority"));
    }

    #[test]
    fn comments_check_file_names_and_need_text_or_files() {
        let (run, fields) =
            comment(&repo(), 4, "op-1", "Looks right", &["/tmp/shot one.png"]).unwrap();
        assert!(fields.contains(&("file name", "shot one.png".to_owned())));
        let (args, stdin) = run.steps[0].cmd.args();
        assert_eq!(stdin.as_deref(), Some("Looks right\n\n<!-- hal-op: op-1 -->"));
        assert!(args.windows(2).any(|w| w == ["--attach", "/tmp/shot one.png"]));
        assert!(comment(&repo(), 4, "op-1", "", &[]).is_err());
        assert!(comment(&repo(), 4, "op-1", "", &["rel.png"]).is_err());
    }

    #[test]
    fn closing_comments_first_then_closes_and_drops_the_label() {
        let run = set_state(&repo(), 4, "op-1", Some("not_planned"), "Won't do");
        let whats: Vec<&What> = run.steps.iter().map(|s| &s.what).collect();
        assert_eq!(whats, [&What::Commented, &What::Patched("closed"), &What::LabelOff]);
        let reopen = set_state(&repo(), 4, "op-1", None, "");
        assert_eq!(reopen.steps.len(), 1);
    }

    #[test]
    fn edit_needs_something_and_never_blocks_itself() {
        assert!(edit(&repo(), 4, "op-1", &args("issue-edit", &["4"]).unwrap()).is_err());
        let a = args("issue-edit", &["4", "--blocked-by", "4"]).unwrap();
        assert!(edit(&repo(), 4, "op-1", &a).unwrap_err().contains("itself"));
        let a = args("issue-edit", &["4", "--unblock", "2"]).unwrap();
        let (run, _) = edit(&repo(), 4, "op-1", &a).unwrap();
        assert_eq!(run.steps.len(), 1, "no read when only links change");
    }

    #[test]
    fn label_create_checks_its_colour_and_lists_its_fields() {
        let a = args("issue-label-create", &["priority: high", "--color", "#D93F0B"]).unwrap();
        let (run, fields) = label_create(&repo(), "lbl-1", &a).unwrap();
        let Cmd::Api { method, path, body: Some(body) } = &run.steps[0].cmd else { panic!() };
        assert_eq!((*method, path.as_str()), ("POST", "repos/example-org/example-app/labels"));
        assert_eq!(body.to_string(), r#"{"color":"d93f0b","name":"priority: high"}"#);
        let names: Vec<&str> = fields.iter().map(|(f, _)| *f).collect();
        assert_eq!(names, ["label", "label description", "operation id", "URL"]);
        let bad = args("issue-label-create", &["x", "--color", "red"]).unwrap();
        assert!(label_create(&repo(), "lbl-1", &bad).unwrap_err().contains("six hex"));
        let none = args("issue-label-create", &[]).unwrap();
        assert!(label_create(&repo(), "lbl-1", &none).is_err());
    }

    #[test]
    fn check_fields_name_each_option_and_need_one() {
        let a = args(
            "issue-check",
            &["--title", "T", "--label", "a", "--label", "b", "--url", "https://x", "--body", "B"],
        )
        .unwrap();
        let names: Vec<&str> = check_fields(&a).unwrap().iter().map(|(f, _)| *f).collect();
        assert_eq!(names, ["title", "body", "label", "label", "URL"]);
        assert!(check_fields(&args("issue-check", &[]).unwrap()).is_err());
        assert!(check_fields(&args("issue-check", &["loose"]).unwrap()).is_err());
        assert!(args("issue-check", &["--op", "x1y", "--title", "t"]).is_err());
        assert!(args("issue-check", &["--repo", "o/r"]).is_err());
        assert!(args("issue-close", &["3", "--no-comment"]).unwrap().has("no-comment"));
    }

    #[test]
    fn dates() {
        assert_eq!(iso(1_714_055_635), "2024-04-25T14:33:55Z");
        assert_eq!(when(0), "1970-01-01");
        assert_eq!(when(1_714_055_635), "2024-04-25");
    }
}
