//! `hal call tasks <method> [args…]`: what Claude uses (taught by the skill
//! in `SKILL`). Issue edits go to the caller's checkout, so they're committed
//! with its branch; claims go to the main checkout, so everyone sees them now.

use hal_sdk::{Caller, host};

use crate::store::{self, Claim, Comment, Issue, Place, Status};

pub const SKILL_DESCRIPTION: &str = "Use when the user mentions a task or issue id like T-k3f9, \
asks you to pick up, work on, file, comment on or finish a task, or to look at the project's task \
list (the .tasks/ folder), or to attach a screenshot to a task.";

pub const SKILL: &str = r#"# Tasks: the project's issue tracker

Issues live in the repo as `.tasks/T-xxxx.json`, one file per issue, committed with your
work. Always go through `hal call tasks …` rather than editing the files: it keeps the format,
records who did what, and handles claims and screenshots.

## Methods

- `hal call tasks list [--all] [--status <s>] [--label <l>]`: open issues (add `--all` for
  done and canceled ones too).
- `hal call tasks show <id>`: everything about one issue, comments included. Attached
  screenshots are listed as absolute paths: read them with the Read tool to see them.
- `hal call tasks claim <id>`: say you're working on it. Do this first when you pick one up.
- `hal call tasks unclaim <id>`: stop, leaving it for someone else.
- `hal call tasks comment <id> "<text>" [--screenshot] [--file <path>]…`: progress,
  decisions, blockers. `--screenshot` attaches a picture of the app window as it is now.
- `hal call tasks done <id> "<closing comment>" [--screenshot] [--file <path>]…`: finish it.
  Say what changed and where (branch, commit).
- `hal call tasks create "<title>" [--description "<markdown>"] [--priority urgent|high|medium|low]
  [--label <l>]… [--status backlog|todo]`: file a new issue. Prints its id.
- `hal call tasks edit <id> [--title …] [--description …] [--priority …] [--label <l>]…
  [--unlabel <l>]…`
- `hal call tasks status <id> backlog|todo|in-progress|done|canceled`
- `hal call tasks init`: start a tracker in this repo (makes `.tasks/`).

Statuses: backlog, todo, in-progress, done, canceled. Priorities follow Linear: urgent, high,
medium, low, or none.

## Working on an issue

1. `show` it, then `claim` it.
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

const SWITCHES: &[&str] = &["all", "screenshot"];

impl Args {
    fn parse(args: Vec<String>) -> Result<Args, String> {
        let mut positional = Vec::new();
        let mut options = Vec::new();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            if let Some(name) = arg.strip_prefix("--") {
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
}

pub fn author(caller: &Caller) -> String {
    caller.thread.as_ref().map_or_else(|| "you".to_owned(), |t| format!("thread:{t}"))
}

pub fn run(method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
    let args = Args::parse(args)?;
    let place = store::locate(&caller.cwd);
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
        let hint = if place.is_worktree() && host::read_folder(&place.main_tasks()).is_ok() {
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
            let issue = store::load(&dir, args.arg(0, "the issue id")?)?;
            Ok(show(&place, &issue))
        }
        "create" | "new" => {
            let title = args.positional.join(" ");
            if title.trim().is_empty() {
                return Err("Give it a title: hal call tasks create \"<title>\"".into());
            }
            let mut issue = Issue::new(store::new_id(&dir), title.trim().to_owned());
            apply_edits(&mut issue, &args)?;
            if let Some(s) = args.get("status") {
                issue.status = Status::parse(s).ok_or_else(|| format!("Unknown status {s}."))?;
            }
            store::save(&dir, &issue)?;
            Ok(format!("Created {}: {}", issue.id, issue.title))
        }
        "edit" => {
            let mut issue = store::load(&dir, args.arg(0, "the issue id")?)?;
            apply_edits(&mut issue, &args)?;
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            Ok(format!("Updated {}.", issue.id))
        }
        "status" => {
            let mut issue = store::load(&dir, args.arg(0, "the issue id")?)?;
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
            let id = args.arg(0, "the issue id")?;
            let mut issue = store::load(&dir, id)?;
            let Some(thread) = caller.thread.clone() else {
                return Err("Only a thread in the app can claim an issue.".into());
            };
            claim(&place, &mut issue, &thread)?;
            Ok(format!("Claimed {}.\n\n{}", issue.id, show(&place, &issue)))
        }
        "unclaim" => {
            let id = args.arg(0, "the issue id")?;
            store::load(&dir, id)?;
            unclaim(&place, id)?;
            Ok(format!("Unclaimed {id}."))
        }
        "comment" | "done" => {
            let id = args.arg(0, "the issue id")?;
            let text = args.positional[1..].join(" ");
            let mut issue = store::load(&dir, id)?;
            if text.trim().is_empty() && !args.has("screenshot") && args.all("file").is_empty() {
                return Err(if method == "done" {
                    "Say what was done: hal call tasks done <id> \"<closing comment>\"".into()
                } else {
                    "Nothing to say: give the comment's text.".into()
                });
            }
            let files = attach(&place, &issue.id, args.has("screenshot"), &args.all("file"))?;
            issue.comments.push(Comment {
                at: host::now(),
                by: author(caller),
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

fn apply_edits(issue: &mut Issue, args: &Args) -> Result<(), String> {
    if let Some(t) = args.get("title") {
        issue.title = t.trim().to_owned();
    }
    if let Some(d) = args.get("description") {
        issue.description = d.trim().to_owned();
    }
    if let Some(p) = args.get("priority") {
        issue.priority = store::parse_priority(p).ok_or_else(|| format!("Unknown priority {p}."))?;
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
    claims.insert(issue.id.clone(), Claim { thread: thread.to_owned(), at: host::now(), finished: false });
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

/// Attach a screenshot and/or files to an issue; returns their paths
/// relative to `.tasks/`.
pub fn attach(place: &Place, id: &str, screenshot: bool, files: &[&str]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    if screenshot {
        let rel = format!("files/{id}/{}.png", store::file_stamp());
        host::screenshot(&format!("{}/{rel}", place.tasks()), 1600)?;
        out.push(rel);
    }
    for src in files {
        let name = src.rsplit('/').next().unwrap_or("file");
        let rel = format!("files/{id}/{}-{name}", store::file_stamp());
        host::copy_file(src, &format!("{}/{rel}", place.tasks()))?;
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
    let want_status = args.get("status").map(|s| Status::parse(s).ok_or_else(|| format!("Unknown status {s}."))).transpose()?;
    let label = args.get("label");
    let mut rows: Vec<(Status, &Issue)> = issues
        .iter()
        .map(|i| (shown_status(i, claims.get(&i.id)), i))
        .filter(|(s, _)| want_status.map_or(args.has("all") || !s.closed(), |w| *s == w))
        .filter(|(_, i)| label.is_none_or(|l| i.labels.iter().any(|x| x == l)))
        .collect();
    rows.sort_by_key(|(s, i)| (*s, if i.priority == 0 { 5 } else { i.priority }));
    let mut out = String::new();
    for (status, issue) in &rows {
        out.push_str(&format!(
            "{}  {:<11}  {:<11}  {}",
            issue.id,
            status.title(),
            store::priority_title(issue.priority),
            issue.title
        ));
        if !issue.labels.is_empty() {
            out.push_str(&format!("  [{}]", issue.labels.join(", ")));
        }
        if let Some(c) = claims.get(&issue.id).filter(|_| !issue.status.closed()) {
            let what = if c.finished { "done on its branch by" } else { "claimed by" };
            out.push_str(&format!("  ({what} thread:{})", c.thread));
        }
        out.push('\n');
    }
    if rows.is_empty() {
        out.push_str("No issues match.\n");
    }
    for e in errors {
        out.push_str(&format!("! {e}\n"));
    }
    Ok(out.trim_end().to_owned())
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
    if !issue.labels.is_empty() {
        out.push_str(&format!(" · Labels: {}", issue.labels.join(", ")));
    }
    out.push_str(&format!("\nCreated {} · updated {}\n", date_time(issue.created), date_time(issue.updated)));
    if let Some(c) = claim.filter(|_| !issue.status.closed()) {
        if c.finished {
            out.push_str(&format!("Done on its branch by thread:{}: shows as done once merged\n", c.thread));
        } else {
            out.push_str(&format!("Claimed by thread:{} since {}\n", c.thread, date_time(c.at)));
        }
    }
    out.push_str(&format!("File: {}/{}.json\n", place.tasks(), issue.id));
    if !issue.description.trim().is_empty() {
        out.push_str(&format!("\n{}\n", issue.description.trim()));
    }
    if !issue.comments.is_empty() {
        out.push_str("\n## Comments\n");
        for c in &issue.comments {
            out.push_str(&format!("\n**{}**, {}:\n", c.by, date_time(c.at)));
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
