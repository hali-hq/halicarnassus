//! `hal call tasks <method> [args…]`: what Claude uses (taught by the skill
//! in `SKILL`). Issue edits go to the caller's checkout, so they're committed
//! with its branch; claims go to the main checkout, so everyone sees them now.

use std::collections::BTreeMap;

use hal_sdk::{Caller, host, json::Value};

use crate::store::{self, Claim, Comment, Issue, Place, Sort, Status};
use crate::{deps, who};

pub const SKILL_DESCRIPTION: &str = "Use when the user mentions a task or issue id like T-k3f9, \
asks you to pick up, work on, file, comment on or finish a task, or to look at the project's task \
list (the .tasks/ folder), or to attach a screenshot to a task.";

pub const SKILL: &str = r#"# Tasks: the project's issue tracker

Issues live in the repo as `.tasks/T-xxxx.json`, one file per issue, committed with your
work. Always go through `hal call tasks …` rather than editing the files: it keeps the format,
records who did what, and handles claims and screenshots.

## Methods

- `hal call tasks list [--all] [--status <s>] [--label <l>] [--ready] [--sort <by>] [--json]`:
  open issues, grouped by status (add `--all` for done and canceled ones too). `--sort`:
  `priority` (the default: most urgent first), `size` (smallest first), `created` (newest
  first) or `updated` (most recently updated first). `--ready`: only issues ready to pick up
  (see below), most urgent first, then oldest, unless `--sort` says otherwise. `--json`: for
  programs, see below.
- `hal call tasks show <id>`: everything about one issue, comments included. Attached
  screenshots are listed as absolute paths: read them with the Read tool to see them.
- `hal call tasks claim <id>`: say you're working on it. Do this first when you pick one up.
- `hal call tasks unclaim <id>`: stop, leaving it for someone else.
- `hal call tasks comment <id> "<text>" [--screenshot] [--file <path>]…`: progress,
  decisions, blockers. `--screenshot` attaches a picture of the app window as it is now.
- `hal call tasks done <id> "<closing comment>" [--screenshot] [--file <path>]…`: finish it.
  Say what changed and where (branch, commit).
- `hal call tasks create "<title>" [--description "<markdown>"] [--priority urgent|high|medium|low]
  [--size xs|s|m|l|xl] [--label <l>]… [--status backlog|todo] [--blocked-by <id>]…
  [--screenshot] [--file <path>]…`: file a new issue. Prints its id. Files and screenshots go
  on its first comment.
- `hal call tasks edit <id> [--title …] [--description …] [--priority …] [--size …] [--label <l>]…
  [--unlabel <l>]… [--blocked-by <id>]… [--unblock <id>]…`: `--blocked-by` makes the issue
  wait for another one; `--unblock` stops it waiting. Both take several ids too
  (`--blocked-by T-aaaa,T-bbbb`).
- `hal call tasks status <id> backlog|todo|in-progress|done|canceled`
- `hal call tasks init`: start a tracker in this repo (makes `.tasks/`).

Every method works on the repo you're in. To use another project's tracker, add
`--project <folder>` to any of them: an absolute path, a `~/…` path, or a project's name (the
name of the folder a thread is open in, such as `--project halicarnassus`). Relative `--file`
paths are still read from where you are.

Statuses: backlog, todo, in-progress, done, canceled. Priorities follow Linear: urgent, high,
medium, low, or none.

Sizes say how much work an issue is: `xs` a trivial change (a line or two, a doc fix); `s` a
small, focused change in one place; `m` a feature or fix across a few files; `l` several
parts, likely its own worktree and more than one session; `xl` too big to start as is: split
it or design it first. `none` clears it. Give new issues a size when you can tell; when you
pick one up and it turns out bigger or smaller, `edit --size` it.

## Blockers and ready work

An issue can be blocked by others: it waits until each of them is done or canceled (canceled
counts, since that work won't happen; `show` still names it, so check the issue still makes
sense). A blocker that's missing from `.tasks/` (deleted, or only on another branch) keeps
blocking until it's back or removed with `--unblock`. `--blocked-by` refuses ids that don't
exist, the issue itself, and links that would make a loop. `show` lists what an issue is
blocked by and what it blocks; `list` marks issues still waiting.

An issue is **ready** when it's todo, nobody has claimed it, and all its blockers are done or
canceled. `list --ready` lists those. When you're looking for something to do, take the first.

`list --json` prints one JSON object, `{"issues": [...], "errors": [...]}`, with the same
filters. Each issue has `id`, `title`, `status` (as in its file: an open issue with a claim is
still `todo` there), `priority` (0 none, 1 urgent … 4 low), `size` (`"xs"` … `"xl"`, or
`null`), `labels`, `blocked-by` (every
blocker), `open-blockers` (those still holding it up), `ready`, `claim` (`null`, or
`{"thread", "at", "finished"}`; `finished` means done on a branch that isn't merged yet),
`created` and `updated` (Unix seconds). `errors` lists issue files that couldn't be read.

## Working on an issue

1. `show` it, then `claim` it. If it's still blocked by open issues, ask the user before
   starting it.
2. Do the work. Use `comment` for anything worth keeping (decisions, a blocker, a screenshot
   of the result when the user asks for one or the change is visual).
3. `done` with a closing comment, then commit the `.tasks/` change with the work. In a worktree
   the issue shows as done for everyone once the branch is merged.

Claims are local to this machine and not committed. Don't claim an issue someone else has
claimed unless the user says so (`show` says who has it).
"#;

/// `--name value` options and `--flag` switches, after positional args.
struct Args {
    positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["all", "screenshot", "ready", "json"];

impl Args {
    fn parse(args: Vec<String>) -> Result<Args, String> {
        let mut positional = Vec::new();
        let mut options = Vec::new();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            // Text with spaces is never an option, even when it starts with
            // `--` (a comment about `--help`, say).
            if let Some(name) =
                arg.strip_prefix("--").filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
            {
                if SWITCHES.contains(&name) {
                    options.push((name.to_owned(), None));
                } else {
                    let value = it.next().ok_or_else(|| format!("--{name} needs a value."))?;
                    options.push((name.to_owned(), Some(value)));
                }
            } else {
                positional.push(arg);
            }
        }
        Ok(Args { positional, options })
    }
    /// Refuse options `method` doesn't take, rather than silently ignore
    /// them (as `create --file` once was).
    /// `--project` goes with every method, so it isn't listed for each.
    fn check(&self, method: &str) -> Result<(), String> {
        let allowed: &[&str] = match method {
            "list" | "ls" => &["all", "status", "label", "ready", "sort", "json"],
            "create" | "new" => &[
                "title",
                "description",
                "priority",
                "size",
                "label",
                "status",
                "blocked-by",
                "screenshot",
                "file",
            ],
            "edit" => &[
                "title",
                "description",
                "priority",
                "size",
                "label",
                "unlabel",
                "blocked-by",
                "unblock",
            ],
            "comment" | "done" => &["screenshot", "file"],
            "show" | "status" | "claim" | "unclaim" | "init" | "help" | "" => &[],
            other => {
                return Err(format!("Unknown method “{other}”. `hal call tasks help` lists them."));
            }
        };
        let unknown = self
            .options
            .iter()
            .find(|(name, _)| name != "project" && !allowed.contains(&name.as_str()));
        match unknown {
            Some((name, _)) if allowed.is_empty() => {
                Err(format!("`{method}` takes no options (got --{name})."))
            }
            Some((name, _)) => Err(format!(
                "`{method}` has no --{name} option. It takes: {}.",
                allowed.iter().map(|a| format!("--{a}")).collect::<Vec<_>>().join(", ")
            )),
            None => Ok(()),
        }
    }
    fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(n, _)| n == name)
    }
    fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(n, _)| n == name).and_then(|(_, v)| v.as_deref())
    }
    fn all(&self, name: &str) -> Vec<&str> {
        self.options.iter().filter(|(n, _)| n == name).filter_map(|(_, v)| v.as_deref()).collect()
    }
    fn arg(&self, i: usize, what: &str) -> Result<&str, String> {
        self.positional.get(i).map(String::as_str).ok_or_else(|| format!("Missing {what}."))
    }
    /// The issue id, the first argument, as stored (`t-K3F9` → `T-k3f9`).
    fn id(&self) -> Result<String, String> {
        self.arg(0, "the issue id").map(store::normalize_id)
    }
}

pub fn run(method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
    let args = Args::parse(args)?;
    args.check(method)?;
    let project = args.get("project");
    let place = match project {
        Some(project) => {
            store::locate(&resolve_project(project, &host::home_dir(), &projects(project))?)
        }
        None => store::locate(&caller.cwd),
    };
    if method == "init" {
        if store::exists(&place) {
            return Ok(format!("{} already has a tracker.", place.checkout));
        }
        store::init(&place)?;
        return Ok(format!("Started a tracker in {}.", place.tasks()));
    }
    if matches!(method, "help" | "") {
        return Ok(SKILL.to_owned());
    }
    if !store::exists(&place) {
        let data_dir = host::app_info().data_dir;
        let in_data_dir = project.is_none() && within(&caller.cwd, &data_dir);
        let hint = if in_data_dir {
            " That's the app's data folder, not a project: name one with `--project <folder or name>`."
        } else if place.is_worktree() && host::read_folder(&place.main_tasks()).is_ok() {
            " The main checkout has one: this worktree's branch was made before it; merge main in."
        } else {
            " Start one with `hal call tasks init`."
        };
        return Err(format!("There's no .tasks/ in {}.{hint}", place.checkout));
    }
    let dir = place.tasks();
    match method {
        "list" | "ls" => list(&place, &args),
        "show" => {
            let issue = store::load(&dir, &args.id()?)?;
            Ok(show(&place, &issue))
        }
        "create" | "new" => {
            let title = args.positional.join(" ");
            if title.trim().is_empty() {
                return Err("Give it a title: hal call tasks create \"<title>\"".into());
            }
            let mut issue = Issue::new(store::new_id(&dir), title.trim().to_owned());
            apply_edits(&mut issue, &args, &dir)?;
            if let Some(s) = args.get("status") {
                issue.status = Status::parse(s).ok_or_else(|| format!("Unknown status {s}."))?;
            }
            // Files go on a first comment, as comments are where attachments live.
            let files =
                attach(&place, &caller.cwd, &issue.id, args.has("screenshot"), &args.all("file"))?;
            if !files.is_empty() {
                let (by, thread) = who::sign(&place, caller.thread.as_deref());
                issue.comments.push(Comment {
                    at: issue.created,
                    by,
                    thread,
                    text: String::new(),
                    files: files.clone(),
                });
            }
            store::save(&dir, &issue)?;
            let mut out = format!("Created {}: {}", issue.id, issue.title);
            for f in files {
                out.push_str(&format!("\nAttached {}/{f}", place.tasks()));
            }
            Ok(out)
        }
        "edit" => {
            let mut issue = store::load(&dir, &args.id()?)?;
            apply_edits(&mut issue, &args, &dir)?;
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            Ok(format!("Updated {}.", issue.id))
        }
        "status" => {
            let mut issue = store::load(&dir, &args.id()?)?;
            let s = args.arg(1, "the status")?;
            issue.status = Status::parse(s).ok_or_else(|| format!("Unknown status {s}."))?;
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            if issue.status.closed() {
                release(&place, &issue.id)?;
            }
            Ok(format!("{} is {}.", issue.id, issue.status.title()))
        }
        "claim" => {
            let id = &args.id()?;
            let mut issue = store::load(&dir, id)?;
            let Some(thread) = caller.thread.clone() else {
                return Err("Only a thread in the app can claim an issue.".into());
            };
            claim(&place, &mut issue, &thread)?;
            Ok(format!("Claimed {}.\n\n{}", issue.id, show(&place, &issue)))
        }
        "unclaim" => {
            let id = &args.id()?;
            store::load(&dir, id)?;
            unclaim(&place, id)?;
            Ok(format!("Unclaimed {id}."))
        }
        "comment" | "done" => {
            let id = &args.id()?;
            let text = args.positional[1..].join(" ");
            let mut issue = store::load(&dir, id)?;
            if text.trim().is_empty() && !args.has("screenshot") && args.all("file").is_empty() {
                return Err(if method == "done" {
                    "Say what was done: hal call tasks done <id> \"<closing comment>\"".into()
                } else {
                    "Nothing to say: give the comment's text.".into()
                });
            }
            let files =
                attach(&place, &caller.cwd, &issue.id, args.has("screenshot"), &args.all("file"))?;
            let (by, thread) = who::sign(&place, caller.thread.as_deref());
            issue.comments.push(Comment {
                at: host::now(),
                by,
                thread,
                text: text.trim().to_owned(),
                files: files.clone(),
            });
            issue.updated = host::now();
            if method == "done" {
                issue.status = Status::Done;
            }
            store::save(&dir, &issue)?;
            if method == "done" {
                release(&place, &issue.id)?;
            }
            let mut out = if method == "done" {
                format!("{} is done. Commit .tasks/ with your work.", issue.id)
            } else {
                format!("Commented on {}.", issue.id)
            };
            for f in files {
                out.push_str(&format!("\nAttached {}/{f}", place.tasks()));
            }
            Ok(out)
        }
        other => Err(format!("Unknown method “{other}”. `hal call tasks help` lists them.")),
    }
}

/// The edits `create` and `edit` share. On an error the caller saves nothing.
fn apply_edits(issue: &mut Issue, args: &Args, dir: &str) -> Result<(), String> {
    let block = deps::parse_ids(&args.all("blocked-by"));
    if !block.is_empty() {
        let (issues, _) = store::load_all(dir);
        for id in &block {
            deps::add(issue, id, &issues)?;
        }
    }
    for id in deps::parse_ids(&args.all("unblock")) {
        deps::remove(issue, &id)?;
    }
    if let Some(t) = args.get("title") {
        issue.title = t.trim().to_owned();
    }
    if let Some(d) = args.get("description") {
        issue.description = d.trim().to_owned();
    }
    if let Some(p) = args.get("priority") {
        issue.priority =
            store::parse_priority(p).ok_or_else(|| format!("Unknown priority {p}."))?;
    }
    if let Some(z) = args.get("size") {
        issue.size = store::parse_size(z)
            .ok_or_else(|| format!("Unknown size {z}: use xs, s, m, l, xl or none."))?;
    }
    for l in args.all("label") {
        if !issue.labels.iter().any(|x| x == l) {
            issue.labels.push(l.to_owned());
        }
    }
    for l in args.all("unlabel") {
        issue.labels.retain(|x| x != l);
    }
    Ok(())
}

pub fn claim(place: &Place, issue: &mut Issue, thread: &str) -> Result<(), String> {
    let mut claims = store::load_claims(place);
    if let Some(c) = claims.get(&issue.id)
        && c.thread != thread
    {
        return Err(format!(
            "{} is claimed by thread:{} (since {}). Ask the user before taking it over; \
             `hal call tasks unclaim {}` frees it.",
            issue.id,
            c.thread,
            date_time(c.at),
            issue.id
        ));
    }
    claims.insert(
        issue.id.clone(),
        Claim { thread: thread.to_owned(), at: host::now(), finished: false },
    );
    store::save_claims(place, &claims)
}

/// An issue was closed in `place`. In the main checkout that's final: drop
/// the claim. In a worktree it lands when the branch merges, so the claim
/// stays (marked finished) and the main checkout keeps showing it in progress.
pub fn release(place: &Place, id: &str) -> Result<(), String> {
    if !place.is_worktree() {
        return unclaim(place, id);
    }
    let mut claims = store::load_claims(place);
    if let Some(c) = claims.get_mut(id) {
        c.finished = true;
        store::save_claims(place, &claims)?;
    }
    Ok(())
}

pub fn unclaim(place: &Place, id: &str) -> Result<(), String> {
    let mut claims = store::load_claims(place);
    if claims.remove(id).is_some() {
        store::save_claims(place, &claims)?;
    }
    Ok(())
}

/// Whether `path` is `folder` or inside it.
fn within(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    !folder.is_empty()
        && path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The projects threads are open in that could be called `name`: each
/// one's main checkout, so a worktree thread counts as its repo. Only
/// folders with `name` in their path are looked up, as each lookup reads
/// files on the main thread.
fn projects(name: &str) -> Vec<String> {
    let mut cwds: Vec<String> = host::threads()
        .into_iter()
        .map(|t| t.cwd)
        .filter(|cwd| cwd.split('/').any(|part| part == name))
        .collect();
    cwds.sort();
    cwds.dedup();
    let mut out: Vec<String> = cwds.iter().map(|cwd| store::locate(cwd).main).collect();
    out.sort();
    out.dedup();
    out
}

/// The folder `--project` names: an absolute path, a `~/` path, or the
/// name of exactly one of `projects` (the last part of its path).
fn resolve_project(project: &str, home: &str, projects: &[String]) -> Result<String, String> {
    let project = project.trim();
    if project.starts_with('/') {
        let trimmed = project.trim_end_matches('/');
        return Ok(if trimmed.is_empty() { "/".to_owned() } else { trimmed.to_owned() });
    }
    if project == "~" {
        return Ok(home.to_owned());
    }
    if let Some(rest) = project.strip_prefix("~/") {
        return Ok(format!("{}/{rest}", home.trim_end_matches('/')));
    }
    if project.is_empty() || project.contains('/') {
        return Err(format!(
            "--project takes an absolute path, a ~/ path or a project's name, not “{project}”."
        ));
    }
    let matches: Vec<&String> = projects
        .iter()
        .filter(|p| p.trim_end_matches('/').rsplit('/').next() == Some(project))
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "No thread is open in a project called “{project}”. Give its folder instead: --project /path/to/{project}."
        )),
        many => Err(format!(
            "Several projects are called “{project}”: {}. Give the folder instead.",
            many.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Attach files and/or a screenshot to an issue; returns their paths
/// relative to `.tasks/`. A relative file path is taken from `cwd`.
pub fn attach(
    place: &Place,
    cwd: &str,
    id: &str,
    screenshot: bool,
    files: &[&str],
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for src in files {
        let src = if src.starts_with('/') {
            (*src).to_owned()
        } else {
            format!("{}/{src}", cwd.trim_end_matches('/'))
        };
        let name = src.rsplit('/').next().unwrap_or("file");
        let rel = format!("files/{id}/{}-{name}", store::file_stamp());
        host::copy_file(&src, &format!("{}/{rel}", place.tasks()))?;
        out.push(rel);
    }
    // Last: the screenshot is taken even if the call then fails, so a
    // file that can't be copied mustn't leave one behind for nothing.
    if screenshot {
        let rel = format!("files/{id}/{}.png", store::file_stamp());
        host::screenshot(&format!("{}/{rel}", place.tasks()), 1600)?;
        out.push(rel);
    }
    Ok(out)
}

/// The status to show: open issues someone has claimed are in progress.
pub fn shown_status(issue: &Issue, claim: Option<&Claim>) -> Status {
    if claim.is_some() && !issue.status.closed() { Status::InProgress } else { issue.status }
}

fn list(place: &Place, args: &Args) -> Result<String, String> {
    let (issues, errors) = store::load_all(&place.tasks());
    let claims = store::load_claims(place);
    let want_status = args
        .get("status")
        .map(|s| Status::parse(s).ok_or_else(|| format!("Unknown status {s}.")))
        .transpose()?;
    let label = args.get("label");
    let only_ready = args.has("ready");
    let sort = args
        .get("sort")
        .map(|s| {
            Sort::parse(s)
                .ok_or_else(|| format!("Unknown sort {s}: use priority, size, created or updated."))
        })
        .transpose()?;
    let mut rows: Vec<(Status, &Issue)> = issues
        .iter()
        .map(|i| (shown_status(i, claims.get(&i.id)), i))
        .filter(|(s, _)| want_status.map_or(args.has("all") || !s.closed(), |w| *s == w))
        .filter(|(_, i)| label.is_none_or(|l| i.labels.iter().any(|x| x == l)))
        .filter(|(_, i)| !only_ready || deps::ready(i, &issues, claims.contains_key(&i.id)))
        .collect();
    match sort {
        // Ready issues are all todo: no groups.
        Some(sort) if only_ready => rows.sort_by(|(_, a), (_, b)| sort.compare(a, b)),
        // The order work is handed out in: most urgent first, then oldest.
        None if only_ready => {
            rows.sort_by_key(|(_, i)| (store::priority_rank(i.priority), i.created))
        }
        sort => {
            let sort = sort.unwrap_or_default();
            rows.sort_by(|(sa, a), (sb, b)| sa.cmp(sb).then_with(|| sort.compare(a, b)));
        }
    }
    if args.has("json") {
        return Ok(list_json(&rows, &issues, &claims, &errors));
    }
    let mut out = String::new();
    for (status, issue) in &rows {
        out.push_str(&format!(
            "{}  {:<11}  {:<11}  {:<7}  {}",
            issue.id,
            status.title(),
            store::priority_title(issue.priority),
            store::size_title(issue.size),
            issue.title
        ));
        if !issue.labels.is_empty() {
            out.push_str(&format!("  [{}]", issue.labels.join(", ")));
        }
        let waiting = deps::open_blockers(issue, &issues);
        if !waiting.is_empty() && !issue.status.closed() {
            out.push_str(&format!("  (blocked by {})", waiting.join(", ")));
        }
        if let Some(c) = claims.get(&issue.id).filter(|_| !issue.status.closed()) {
            let what = if c.finished { "done on its branch by" } else { "claimed by" };
            out.push_str(&format!("  ({what} thread:{})", c.thread));
        }
        out.push('\n');
    }
    if rows.is_empty() {
        out.push_str(if only_ready {
            "Nothing is ready: every todo issue is claimed or still waiting for a blocker.\n"
        } else {
            "No issues match.\n"
        });
    }
    for e in errors {
        out.push_str(&format!("! {e}\n"));
    }
    Ok(out.trim_end().to_owned())
}

/// `list --json`: `{"issues": [...], "errors": [...]}`, described in `SKILL`.
fn list_json(
    rows: &[(Status, &Issue)],
    issues: &[Issue],
    claims: &BTreeMap<String, Claim>,
    errors: &[String],
) -> String {
    let s = |v: &str| Value::String(v.to_owned());
    let n = |v: u64| Value::Number(v as f64);
    let strings = |v: &[String]| Value::Array(v.iter().map(|x| s(x)).collect());
    let rows = rows
        .iter()
        .map(|(_, issue)| {
            let claim = claims.get(&issue.id);
            let claim_json = claim.map_or(Value::Null, |c| {
                Value::Object(BTreeMap::from([
                    ("thread".to_owned(), s(&c.thread)),
                    ("at".to_owned(), n(c.at)),
                    ("finished".to_owned(), Value::Bool(c.finished)),
                ]))
            });
            let open: Vec<String> =
                deps::open_blockers(issue, issues).into_iter().map(str::to_owned).collect();
            Value::Object(BTreeMap::from([
                ("id".to_owned(), s(&issue.id)),
                ("title".to_owned(), s(&issue.title)),
                ("status".to_owned(), s(issue.status.key())),
                ("priority".to_owned(), n(u64::from(issue.priority))),
                (
                    "size".to_owned(),
                    if issue.size == 0 { Value::Null } else { s(store::size_key(issue.size)) },
                ),
                ("labels".to_owned(), strings(&issue.labels)),
                ("blocked-by".to_owned(), strings(&issue.blocked_by)),
                ("open-blockers".to_owned(), strings(&open)),
                ("ready".to_owned(), Value::Bool(deps::ready(issue, issues, claim.is_some()))),
                ("claim".to_owned(), claim_json),
                ("created".to_owned(), n(issue.created)),
                ("updated".to_owned(), n(issue.updated)),
            ]))
        })
        .collect();
    Value::Object(BTreeMap::from([
        ("issues".to_owned(), Value::Array(rows)),
        ("errors".to_owned(), strings(errors)),
    ]))
    .to_string()
}

pub fn show(place: &Place, issue: &Issue) -> String {
    let claims = store::load_claims(place);
    let claim = claims.get(&issue.id);
    let mut out = format!("# {}: {}\n\n", issue.id, issue.title);
    out.push_str(&format!(
        "Status: {} · Priority: {}",
        shown_status(issue, claim).title(),
        store::priority_title(issue.priority)
    ));
    if issue.size != 0 {
        out.push_str(&format!(" · Size: {}", store::size_title(issue.size)));
    }
    if !issue.labels.is_empty() {
        out.push_str(&format!(" · Labels: {}", issue.labels.join(", ")));
    }
    out.push_str(&format!(
        "\nCreated {} · updated {}\n",
        date_time(issue.created),
        date_time(issue.updated)
    ));
    if let Some(c) = claim.filter(|_| !issue.status.closed()) {
        if c.finished {
            out.push_str(&format!(
                "Done on its branch by thread:{}: shows as done once merged\n",
                c.thread
            ));
        } else {
            out.push_str(&format!("Claimed by thread:{} since {}\n", c.thread, date_time(c.at)));
        }
    }
    out.push_str(&format!("File: {}/{}.json\n", place.tasks(), issue.id));
    out.push_str(&dependencies(place, issue, &claims));
    if !issue.description.trim().is_empty() {
        out.push_str(&format!("\n{}\n", issue.description.trim()));
    }
    if !issue.comments.is_empty() {
        out.push_str("\n## Comments\n");
        for c in &issue.comments {
            let (who, via) = who::label(c);
            let via = via.map(|v| format!(" ({v})")).unwrap_or_default();
            out.push_str(&format!("\n**{who}**{via}, {}:\n", date_time(c.at)));
            if !c.text.is_empty() {
                out.push_str(&format!("{}\n", c.text));
            }
            for f in &c.files {
                out.push_str(&format!("Attached: {}/{f}\n", place.tasks()));
            }
        }
    }
    out.trim_end().to_owned()
}

/// `show`'s blocker lines: what the issue waits for, what waits for it, and
/// whether it's ready. Empty when it has neither.
fn dependencies(place: &Place, issue: &Issue, claims: &BTreeMap<String, Claim>) -> String {
    let (issues, _) = store::load_all(&place.tasks());
    let blocks = deps::blocks(&issues, &issue.id);
    if issue.blocked_by.is_empty() && blocks.is_empty() {
        return String::new();
    }
    let line = |other: &Issue| {
        format!(
            "- {}: {} ({})\n",
            other.id,
            other.title,
            shown_status(other, claims.get(&other.id)).title()
        )
    };
    let mut out = String::new();
    if !issue.blocked_by.is_empty() {
        out.push_str("\nBlocked by:\n");
        for id in &issue.blocked_by {
            match issues.iter().find(|i| i.id == *id) {
                Some(blocker) => out.push_str(&line(blocker)),
                None => out.push_str(&format!(
                    "- {id}: not in .tasks/ here (deleted, or on another branch); blocks until it's back \
                     or removed with --unblock\n"
                )),
            }
        }
    }
    if !blocks.is_empty() {
        out.push_str("\nBlocks:\n");
        for other in blocks {
            out.push_str(&line(other));
        }
    }
    let waiting = deps::open_blockers(issue, &issues);
    if !issue.status.closed() {
        if !waiting.is_empty() {
            out.push_str(&format!("\nWaiting for {}.\n", waiting.join(", ")));
        } else if deps::ready(issue, &issues, claims.contains_key(&issue.id)) {
            out.push_str(
                "\nReady to pick up: todo, unclaimed, and every blocker done or canceled.\n",
            );
        }
    }
    if let Some(chain) = deps::cycle(issue, &issues) {
        out.push_str(&format!(
            "Its blockers loop back to it ({}): remove one of those links with --unblock.\n",
            chain.join(" → ")
        ));
    }
    out
}

/// "2026-11-21 14:03", local time.
pub fn date_time(secs: u64) -> String {
    let local = secs as i64 + i64::from(host::utc_offset());
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

/// "2026-11-21", local time.
pub fn date(secs: u64) -> String {
    date_time(secs)[..10].to_owned()
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::{Args, resolve_project, within};

    fn parse(args: &[&str]) -> Result<Args, String> {
        Args::parse(args.iter().map(|&a| a.to_owned()).collect())
    }

    #[test]
    fn text_with_spaces_or_bare_dashes_stays_positional() {
        let args = parse(&["T-ab12", "--help is broken", "--", "-x"]).unwrap();
        assert_eq!(args.positional, ["T-ab12", "--help is broken", "--", "-x"]);
        assert!(args.options.is_empty());
    }

    #[test]
    fn a_valued_option_takes_the_next_argument_even_with_dashes() {
        let args = parse(&["--title", "-1 for this", "--all"]).unwrap();
        assert_eq!(args.get("title"), Some("-1 for this"));
        assert!(args.has("all"));
        assert_eq!(parse(&["x", "--status"]).err().as_deref(), Some("--status needs a value."));
    }

    #[test]
    fn get_takes_the_last_and_all_takes_every_one() {
        let args = parse(&["--label", "a", "--label", "b"]).unwrap();
        assert_eq!(args.get("label"), Some("b"));
        assert_eq!(args.all("label"), ["a", "b"]);
    }

    #[test]
    fn check_refuses_what_a_method_doesnt_take() {
        assert!(parse(&["--status", "todo", "--sort", "size"]).unwrap().check("list").is_ok());
        assert!(parse(&["T-ab12", "--file", "/a.png"]).unwrap().check("done").is_ok());
        let err = parse(&["--file", "/a.png"]).unwrap().check("edit").unwrap_err();
        assert!(err.starts_with("`edit` has no --file option."), "{err}");
        let err = parse(&["T-ab12", "--all"]).unwrap().check("show").unwrap_err();
        assert_eq!(err, "`show` takes no options (got --all).");
        assert!(parse(&[]).unwrap().check("init").is_ok());
    }

    #[test]
    fn every_method_takes_project() {
        for method in ["list", "show", "create", "edit", "status", "claim", "init", "help"] {
            assert!(parse(&["--project", "x"]).unwrap().check(method).is_ok(), "{method}");
        }
        let err = parse(&["--project", "x", "--all"]).unwrap().check("show").unwrap_err();
        assert_eq!(err, "`show` takes no options (got --all).");
    }

    #[test]
    fn project_is_a_path_or_the_name_of_one_open_project() {
        let projects = ["/u/git/hal".to_owned(), "/u/git/web".to_owned(), "/v/web".to_owned()];
        let r = |p| resolve_project(p, "/u", &projects);
        assert_eq!(r("/a/b/").unwrap(), "/a/b");
        assert_eq!(r("/").unwrap(), "/");
        assert_eq!(r("~/git/x").unwrap(), "/u/git/x");
        assert_eq!(r("~").unwrap(), "/u");
        assert_eq!(r("hal").unwrap(), "/u/git/hal");
        assert!(r("web").unwrap_err().starts_with("Several projects are called “web”"));
        assert!(r("nope").unwrap_err().starts_with("No thread is open in a project called"));
        assert!(r("git/hal").unwrap_err().starts_with("--project takes"));
    }

    #[test]
    fn within_means_the_folder_or_below_it() {
        assert!(within("/data", "/data/"));
        assert!(within("/data/x", "/data"));
        assert!(!within("/database", "/data"));
        assert!(!within("/x", ""));
    }

    #[test]
    fn an_unknown_method_is_named_before_its_options() {
        let err = parse(&["--all"]).unwrap().check("lsit").unwrap_err();
        assert!(err.starts_with("Unknown method “lsit”"), "{err}");
    }
}
