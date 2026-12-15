//! Running the model's tool calls against the app: looking up what they
//! name ([`resolve`]) and doing them ([`run`]). Reads of files and threads
//! answer at once; searches and `hal call github-pr issue-…` run as processes, whose
//! output is the result ([`finish`]).

use hal_sdk::{
    SendOptions, ThreadParent, ThreadStatus, ThreadSummary, host,
    process::{self, Output, Spawn},
};

use crate::{
    prompt::{self, ThreadLine},
    tools::{Call, Job},
    transcript::{self, cut},
    turns::{Sess, Started},
};

/// Lines of a file one read returns.
const READ_LINES: usize = 200;
/// Bytes of a file looked at, at most.
const READ_BYTES: u32 = 512 * 1024;
/// Characters of a tool result, at most.
const RESULT_CHARS: usize = 6_000;
/// Folder entries listed, at most.
const FOLDER_ENTRIES: usize = 200;
/// Matching lines a search returns, at most.
const SEARCH_LINES: usize = 60;
/// A search that runs longer is stopped (a search of `~`, say).
pub const SEARCH_MS: u32 = 10_000;
/// The timer that stops a search: this, then its process id.
pub const DEADLINE: &str = "deadline:";
/// Folders a search skips.
const SKIP_DIRS: [&str; 7] = [".git", "target", "node_modules", ".build", "dist", "build", ".venv"];

/// A plugin's full id from a `hal call` name: the id itself, or its last
/// dot-separated part (`github-pr` for `hal.github-pr`), as the host
/// resolves it.
pub fn plugin_id(name: &str) -> Option<String> {
    let plugins = host::plugins();
    plugins
        .iter()
        .find(|p| p.id == name)
        .or_else(|| plugins.iter().find(|p| p.id.rsplit('.').next() == Some(name)))
        .map(|p| p.id.clone())
}

/// The app's projects, without the app's own data folder (the mini-agent's
/// home): (name, folder).
pub fn projects() -> Vec<(String, String)> {
    let own = host::app_info().data_dir;
    host::projects().into_iter().filter(|p| p.path != own).map(|p| (p.name, p.path)).collect()
}

/// The project folders that count as inside for reads: not the home folder
/// or `/`, even registered as projects (everything would count).
pub fn known_folders() -> Vec<String> {
    let home = host::home_dir();
    projects().into_iter().map(|(_, path)| path).filter(|p| !holds_home(p, &home)).collect()
}

/// Whether `folder` is `/`, the home folder, or a folder the home folder is
/// in (`/Users`): counting it as inside would let reads go anywhere there.
fn holds_home(folder: &str, home: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    let home = home.trim_end_matches('/');
    folder.is_empty() || folder == home || home.starts_with(&format!("{folder}/"))
}

/// The project folder `dir` is in, by name.
pub fn project_of(dir: &str, projects: &[(String, String)]) -> Option<String> {
    projects
        .iter()
        .filter(|(_, path)| dir == path || dir.starts_with(&format!("{path}/")))
        .max_by_key(|(_, path)| path.len())
        .map(|(name, _)| name.clone())
}

/// How the model sees a thread's status.
pub fn status(needs_input: bool, status: ThreadStatus) -> &'static str {
    if needs_input {
        "waiting"
    } else if status == ThreadStatus::Running {
        "working"
    } else {
        "idle"
    }
}

/// The threads to list for `sess`: all but its own (and its siblings, when
/// a plugin started it), most recent first.
pub fn thread_lines(sess: &Sess, projects: &[(String, String)]) -> Vec<ThreadLine> {
    let now = host::now();
    let mut threads: Vec<ThreadSummary> = host::threads()
        .into_iter()
        .filter(|t| t.id != sess.thread)
        .filter(|t| match (&t.parent, &sess.parent_plugin) {
            (Some(ThreadParent::Plugin(p)), Some(mine)) => p != mine,
            _ => true,
        })
        .collect();
    threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    threads.into_iter().take(prompt::MAX_THREADS).map(|t| line(&t, now, projects)).collect()
}

fn line(t: &ThreadSummary, now: u64, projects: &[(String, String)]) -> ThreadLine {
    ThreadLine {
        id: t.id.clone(),
        status: status(t.needs_input, t.status),
        age: now.saturating_sub(t.updated_at),
        project: project_of(&t.cwd, projects).unwrap_or_else(|| t.cwd.clone()),
        title: t.title.clone().unwrap_or_default(),
    }
}

/// A thread, with its last entries, for the state.
pub fn focused(id: &str, projects: &[(String, String)]) -> Option<(ThreadLine, String)> {
    let summary = host::threads().into_iter().find(|t| t.id == id)?;
    let entries = transcript::entries(&transcript::recent_items(id, 16), 2_500);
    Some((line(&summary, host::now(), projects), entries))
}

/// What a call amounts to: paths made absolute, projects and threads found.
pub fn resolve(sess: &Sess, call: &Call, no_project: bool) -> Result<Job, String> {
    let projects = projects();
    Ok(match call.clone() {
        Call::Hal { args } => Job::Hal { args },
        Call::ReadFile { path, offset } => Job::Read { path: absolute(&path, &sess.cwd), offset },
        Call::Search { query, path } => {
            let dir = match path {
                Some(path) => project_dir(&path, &sess.cwd, &projects)
                    .unwrap_or_else(|| absolute(&path, &sess.cwd)),
                None if no_project => return Err(which_project("search", &projects)),
                None => sess.cwd.clone(),
            };
            Job::Search { query, dir }
        }
        Call::ReadThread { id, last } => Job::ReadThread { id: thread_id(&id)?, last },
        Call::Issues { project, id } => {
            Job::Issues { dir: project_for(sess, project, no_project, &projects)?, id }
        }
        Call::CreateIssue { project, title, body } => Job::CreateIssue {
            dir: project_for(sess, project, no_project, &projects)?,
            op: op_id(&title, host::now()),
            title,
            body,
        },
        Call::SendToThread { id, text } => Job::Send { thread: thread_id(&id)?, text },
        Call::Escalate { reason } => Job::Escalate { reason },
    })
}

/// An operation id for filing `title` at `now`: the title's first words and
/// the time, so the same request made again in the same second is the same
/// operation (filed once). Another request with that title in that second
/// (a different body) is refused as a reuse of the id, not filed twice.
fn op_id(title: &str, now: u64) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(3)
        .map(str::to_ascii_lowercase)
        .collect();
    let slug: String = words.join("-").chars().take(32).collect();
    format!("local-{slug}-{now}")
}

fn which_project(what: &str, projects: &[(String, String)]) -> String {
    let names: Vec<&str> = projects.iter().map(|(n, _)| n.as_str()).collect();
    format!(
        "Which project should the {what} be in? Ask the user (projects: {}); don't guess.",
        names.join(", ")
    )
}

fn project_for(
    sess: &Sess,
    project: Option<String>,
    no_project: bool,
    projects: &[(String, String)],
) -> Result<String, String> {
    // Above every project, the user picks it: small models otherwise file
    // into the project most threads are in.
    if no_project
        && let Some(name) = &project
        && !named(&sess.said(), name, projects)
    {
        return Err(which_project("issue", projects));
    }
    match project {
        Some(name) => project_dir(&name, &sess.cwd, projects).ok_or_else(|| {
            let names: Vec<&str> = projects.iter().map(|(n, _)| n.as_str()).collect();
            format!("There's no project called {name}. Projects: {}.", names.join(", "))
        }),
        None if no_project => Err(which_project("issue", projects)),
        None => Ok(sess.cwd.clone()),
    }
}

/// Whether the user named project `name` (by name or folder) in `said`
/// (lower-cased).
fn named(said: &str, name: &str, projects: &[(String, String)]) -> bool {
    let name = name.trim().trim_end_matches('/').to_lowercase();
    let project =
        projects.iter().find(|(n, p)| n.to_lowercase() == name || p.to_lowercase() == name);
    let words = match project {
        Some((n, p)) => vec![n.to_lowercase(), p.to_lowercase()],
        None => vec![name],
    };
    words.iter().any(|w| !w.is_empty() && said.contains(w.as_str()))
}

/// A project's folder from its name (any case) or folder: `cwd` when it's
/// the project the thread works in (a worktree of it, say).
fn project_dir(name: &str, cwd: &str, projects: &[(String, String)]) -> Option<String> {
    let name = name.trim().trim_end_matches('/');
    let (found, path) =
        projects.iter().find(|(n, path)| n.eq_ignore_ascii_case(name) || path == name)?;
    if project_of(cwd, projects).as_ref() == Some(found) {
        return Some(cwd.to_owned());
    }
    Some(path.clone())
}

/// A thread's full id from its id or the start of it (as the state lists).
fn thread_id(id: &str) -> Result<String, String> {
    let id = id.trim();
    let threads = host::threads();
    let matching: Vec<&ThreadSummary> =
        threads.iter().filter(|t| !id.is_empty() && t.id.starts_with(id)).collect();
    match matching.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!("There's no thread {id}.")),
        _ => Err(format!("{id} could be {} threads: give more of its id.", matching.len())),
    }
}

/// `path` made absolute: `~` is the home folder, relative paths are in `cwd`.
pub(crate) fn absolute(path: &str, cwd: &str) -> String {
    absolute_in(path, cwd, &host::home_dir())
}

/// [`absolute`], with the home folder given, and `.` and `..` worked out, so
/// a path can't climb out of a folder it seems to be in.
pub(crate) fn absolute_in(path: &str, cwd: &str, home: &str) -> String {
    let path = path.trim();
    let joined = if path == "~" {
        home.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        hal_sdk::path::join(cwd, path)
    };
    hal_sdk::path::clean(&joined)
}

/// Whether `path` (absolute, normalised) is `folder` or inside it.
pub fn inside(path: &str, folder: &str) -> bool {
    hal_sdk::path::is_within(path, folder)
}

/// Do a job; `key` names its process, if it needs one.
pub fn run(sess: &Sess, key: &str, job: &Job) -> Started {
    let done = |result: Result<String, String>| match result {
        Ok(content) => Started::Done { content: cut(&content, RESULT_CHARS), is_error: false },
        Err(content) => Started::Done { content, is_error: true },
    };
    match job {
        // In a process, under a deadline: a model-chosen path may be a FIFO
        // or a file still in iCloud, which would block whoever opens it.
        // The resolved path comes first (links followed), for the rules to
        // see where a link inside a project really leads.
        // Then the thread's folder and the projects, resolved, for a project
        // that is itself a link. A `--` line ends the header ([`header`]).
        Job::Read { path, .. } => {
            let script = "r=$(/bin/realpath -- \"$1\") || exit 1; shift; \
                          if [ -d \"$r\" ]; then echo DIR; else echo FILE; fi; echo \"$r\"; \
                          echo $#; for p in \"$@\"; do /bin/realpath -- \"$p\" 2>/dev/null || echo; done; \
                          echo --; \
                          if [ -d \"$r\" ]; then ls -1Ap -- \"$r\"; else head -c 524288 -- \"$r\"; fi";
            let mut command = vec!["/bin/sh".to_owned(), "-c".into(), script.into(), "sh".into()];
            command.push(path.clone());
            command.extend(roots(sess));
            let started = spawn(key, &Spawn::new(command), done);
            if let Started::Process(id) = &started {
                host::set_timer(SEARCH_MS, &format!("{DEADLINE}{id}"));
            }
            started
        }
        Job::ReadThread { id, last } => done(read_thread(id, *last)),
        Job::Send { thread, text } => {
            let options = SendOptions { as_plugin: true, quiet: false, meta: Vec::new() };
            host::send_with(thread, text, &[], &options);
            done(Ok("Sent.".into()))
        }
        Job::Search { query, dir } => {
            // The resolved folder first, as for reads (grep -r doesn't follow
            // links below it). -s: files it can't read aren't worth a word
            // (they make grep exit 2 even when it found matches). -H: name the
            // file even when `dir` is one. --null: a NUL after the name, which
            // may hold a `:` (BSD's -Z would decompress). Given as a path, not
            // a folder to run in: the model may name a file.
            let skip: Vec<String> =
                SKIP_DIRS.iter().map(|d| format!("--exclude-dir={d}")).collect();
            let script = format!(
                "r=$(/bin/realpath -- \"$1\") || exit 3; q=$2; shift 2; echo \"$r\"; echo $#; \
                 for p in \"$@\"; do /bin/realpath -- \"$p\" 2>/dev/null || echo; done; echo --; \
                 exec /usr/bin/grep -rnIisH --null -F -m 5 {} -e \"$q\" -- \"$r\"",
                skip.join(" ")
            );
            let mut command = vec!["/bin/sh".to_owned(), "-c".into(), script, "sh".into()];
            command.extend([dir.clone(), query.clone()]);
            command.extend(roots(sess));
            let started = spawn(key, &Spawn::new(command).cwd("/"), done);
            if let Started::Process(id) = &started {
                host::set_timer(SEARCH_MS, &format!("{DEADLINE}{id}"));
            }
            started
        }
        Job::Hal { args } => run_hal(sess, key, &sess.cwd, args.clone(), done),
        Job::Issues { dir, .. } | Job::CreateIssue { dir, .. } => {
            run_hal(sess, key, dir, job.issue_args().unwrap_or_default(), done)
        }
        Job::Escalate { .. } => done(Err("Escalating isn't run as a job.".into())),
    }
}

/// Pass the session identity and each literal word to the installed app's CLI.
fn run_hal(
    sess: &Sess,
    key: &str,
    dir: &str,
    args: Vec<String>,
    done: impl Fn(Result<String, String>) -> Started,
) -> Started {
    let cli = sess.env.get("HAL_CLI").cloned().unwrap_or_else(|| "hal".into());
    let command = std::iter::once(cli).chain(args).collect::<Vec<_>>();
    let spec = sess.env.iter().fold(Spawn::new(command).cwd(dir), |s, (k, v)| s.env(k, v));
    spawn(key, &spec, done)
}

/// The folders reads count as inside: the thread's and the projects'.
/// The folders a read or search resolves after its path, in this order:
/// the home folder, the thread's folder, the projects (see [`Found`]).
/// A folder whose name holds a newline goes as "" (it doesn't resolve, so
/// its line stays empty): its realpath would print two lines.
fn roots(sess: &Sess) -> Vec<String> {
    let mut roots = vec![host::home_dir(), sess.cwd.clone()];
    roots.extend(known_folders());
    roots.extend(sess.dirs.iter().cloned());
    roots.into_iter().map(|r| if r.contains('\n') { String::new() } else { r }).collect()
}

/// The folders a read or search resolved, from its header: the thread's
/// folder (for its path rules), and the folders that count as inside (it and
/// the projects, without the home folder or `/`, which would make
/// everything inside). `lines`: home, thread folder, projects; an empty line
/// for one that didn't resolve.
pub struct Found<'a> {
    pub cwd: Option<&'a str>,
    pub roots: Vec<String>,
}

impl<'a> Found<'a> {
    fn new(lines: &[&'a str]) -> Self {
        let home = lines.first().copied().unwrap_or_default();
        let cwd = lines.get(1).copied().filter(|c| !c.is_empty());
        let roots = lines
            .iter()
            .skip(1)
            .filter(|r| !r.is_empty() && !holds_home(r, home))
            .map(|r| (*r).to_owned())
            .collect();
        Found { cwd, roots }
    }
}

/// The folders' lines of a header: after `fixed` lines comes their count,
/// then them. `None` unless there are exactly that many (a name with a
/// newline in it would shift them).
fn folders<'a>(head: &[&'a str], fixed: usize) -> Option<Found<'a>> {
    let count: usize = head.get(fixed)?.parse().ok()?;
    let lines = head.get(fixed + 1..)?;
    (lines.len() == count).then(|| Found::new(lines))
}

/// What a read or search printed before its `--` line (one entry a line),
/// and the rest; `None` if it got no further.
fn header(output: &str) -> Option<(Vec<&str>, &str)> {
    let (head, rest) = if let Some(head) = output.strip_suffix("\n--\n") {
        (head, "")
    } else {
        output.split_once("\n--\n")?
    };
    Some((head.lines().collect(), rest))
}

fn spawn(key: &str, spawn: &Spawn, done: impl Fn(Result<String, String>) -> Started) -> Started {
    let id = process_id(key);
    // An earlier run under this id, finished but not yet forgotten.
    process::forget(&id);
    match spawn.start(&id) {
        Ok(()) => Started::Process(id),
        Err(err) => done(Err(format!("Couldn't run it: {err}"))),
    }
}

/// The process id for job `key`.
pub fn process_id(key: &str) -> String {
    format!("job-{key}")
}

/// A job's process ended: its result. A search says "No matches." rather
/// than fail when grep finds nothing (exit code 1), counts what it found
/// when some files couldn't be read (2), and says so when it was stopped
/// at [`SEARCH_MS`] (no code).
///
/// `hidden` says which files (absolute paths) the thread's rules keep a
/// search from showing: they're left out, and the result says how many.
/// `check` says why a read or search may not go where a link led it (the
/// resolved path, when it isn't the one asked for, and the thread's folder
/// and projects, resolved); nothing of it is shown then.
pub fn finish(
    process: &str,
    code: Option<i32>,
    job: Option<&Job>,
    hidden: &impl Fn(&str, Option<&str>) -> bool,
    check: &dyn Fn(&str, &Found<'_>) -> Option<String>,
) -> (String, bool) {
    let output = Output::new(process).read_string();
    process::forget(process);
    let (content, is_error) = match job {
        Some(Job::Search { query, dir }) => {
            let files = host::search_files(dir, query, 8);
            search_result(dir, &output, code, &files, hidden, check)
        }
        Some(Job::Read { path, offset }) => read_result(path, *offset, &output, code, check),
        _ => {
            let text = output.trim();
            let text = if text.is_empty() { "Done." } else { text };
            (text.to_owned(), code != Some(0))
        }
    };
    (cut(&content, RESULT_CHARS), is_error)
}

/// What a search of `dir` came to, from grep's `output` and exit `code`
/// (none: stopped at its deadline) and the `files` named like the query;
/// what the rules keep `hidden` (absolute paths) is left out, and counted.
fn search_result(
    dir: &str,
    output: &str,
    code: Option<i32>,
    files: &[String],
    hidden: &impl Fn(&str, Option<&str>) -> bool,
    check: &dyn Fn(&str, &Found<'_>) -> Option<String>,
) -> (String, bool) {
    // The folder grep searched (links followed) and the folders resolved
    // ([`Found`]), then a line per match: the file's full path, a NUL, then
    // `line:text`.
    let (resolved, real_cwd, output) = match (code, header(output)) {
        (Some(0..=2) | None, Some((head, rest))) => {
            let resolved = head.first().copied().unwrap_or_default();
            let Some(found) = folders(&head, 1) else {
                return (format!("Couldn't tell where {dir} leads, so nothing is shown."), true);
            };
            // Always: the real folder's rules may say more than the folder
            // as written did before the search.
            if let Some(why) = check(resolved, &found) {
                return (leads(dir, resolved, &why), true);
            }
            (resolved, found.cwd, rest)
        }
        (Some(0..=2) | None, None) => ("", None, ""),
        _ => ("", None, output),
    };
    // search_files names files from `dir`.
    let in_dir = |rel: &str| {
        if hal_sdk::path::is_absolute(rel) { rel.to_owned() } else { format!("{dir}/{rel}") }
    };
    let shown = |file: &str| {
        let prefix = format!("{}/", resolved.trim_end_matches('/'));
        file.strip_prefix(&prefix).unwrap_or(file).to_owned()
    };
    let mut left_out = 0;
    let mut lines: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some((file, rest)) = line.split_once('\0') else { continue };
        if hidden(file, real_cwd) {
            left_out += 1;
        } else if lines.len() < SEARCH_LINES {
            lines.push(cut(&format!("{}:{rest}", shown(file)), 240));
        }
    }
    let files: Vec<&str> =
        files.iter().map(String::as_str).filter(|f| !hidden(&in_dir(f), real_cwd)).collect();
    if !files.is_empty() {
        lines.insert(0, format!("Files named like it: {}", files.join(", ")));
    }
    if left_out > 0 {
        lines.push(format!("(Left out, by this thread's rules: {left_out}.)"));
    }
    match code {
        // 1: nothing found; 2: some files couldn't be read (with -s, quietly).
        Some(0..=2) if !lines.is_empty() => (lines.join("\n"), false),
        Some(2) => ("No matches (some files couldn't be read).".to_owned(), false),
        Some(0 | 1) => ("No matches.".to_owned(), false),
        None if lines.is_empty() => {
            ("The search took too long: search a narrower folder.".to_owned(), true)
        }
        None => {
            lines.push("(Stopped: it took too long. Search a narrower folder.)".into());
            (lines.join("\n"), false)
        }
        _ => (format!("The search failed: {}", output.trim()), true),
    }
}

/// Why a read or search of `asked` (which resolved to `resolved`) shows
/// nothing.
fn leads(asked: &str, resolved: &str, why: &str) -> String {
    if asked == resolved {
        format!("{asked}: {why}")
    } else {
        format!("{asked} leads to {resolved}: {why}")
    }
}

/// What reading `path` came to: a folder's entries (`DIR`, then the
/// resolved path, first), or a file's lines from `offset` (`FILE`, then the
/// resolved path), numbered; why not, if the process failed or was stopped
/// at its deadline (no code), or `check` refuses where a link led.
fn read_result(
    path: &str,
    offset: u64,
    output: &str,
    code: Option<i32>,
    check: &dyn Fn(&str, &Found<'_>) -> Option<String>,
) -> (String, bool) {
    if code.is_none() {
        return (format!("Reading {path} took too long, so it was stopped."), true);
    }
    // DIR or FILE, the resolved path, the folders resolved ([`Found`]); `--`;
    // what's in it.
    let header = header(output).filter(|_| code == Some(0));
    let (kind, resolved, rest) = match &header {
        Some((head, rest)) => (head.first().copied(), head.get(1).copied(), *rest),
        None => (None, None, ""),
    };
    if let Some((head, _)) = &header
        && let Some(resolved) = resolved
    {
        let Some(found) = folders(head, 2) else {
            return (format!("Couldn't tell where {path} leads, so nothing is shown."), true);
        };
        // Always, as for searches: the path may be the real one of a folder
        // that's a link, whose rules weren't known before the read.
        if let Some(why) = check(resolved, &found) {
            return (leads(path, resolved, &why), true);
        }
    }
    match (kind, resolved.map(|_| rest)) {
        (Some("DIR"), Some(entries)) if code == Some(0) => {
            let entries: Vec<&str> = entries.lines().filter(|e| !e.is_empty()).collect();
            let mut out: Vec<String> =
                entries.iter().take(FOLDER_ENTRIES).map(|e| (*e).to_owned()).collect();
            if entries.len() > FOLDER_ENTRIES {
                out.push(format!("… and {} more", entries.len() - FOLDER_ENTRIES));
            }
            (if out.is_empty() { "(empty folder)".into() } else { out.join("\n") }, false)
        }
        (Some("FILE"), Some(text)) if code == Some(0) => {
            if text.contains('\0') {
                return (format!("{path} is a binary file."), false);
            }
            (number_lines(text, offset, text.len() >= READ_BYTES as usize), false)
        }
        _ => (format!("Couldn't read {path}: {}", output.trim()), true),
    }
}

/// Lines from `offset` (0-based), numbered from 1: [`READ_LINES`] of them,
/// or fewer to stay within the result's size, and then where to read on
/// (which the result's cut would otherwise take off, leaving the model to
/// guess the file's length).
fn number_lines(text: &str, offset: u64, truncated: bool) -> String {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return "(an empty file)".into();
    }
    if start >= lines.len() {
        return format!("The file has {} lines.", lines.len());
    }
    let last = start.saturating_add(READ_LINES).min(lines.len());
    let mut out: Vec<String> = Vec::new();
    let mut size = 0;
    let mut end = start;
    while end < last {
        let line = format!("{:>4}  {}", end + 1, cut(lines[end], 300));
        size += line.len() + 1;
        if size > RESULT_CHARS - 200 {
            break;
        }
        out.push(line);
        end += 1;
    }
    if end < lines.len() || truncated {
        let total = if truncated { String::new() } else { format!(" of {}", lines.len()) };
        out.push(format!("(lines {}–{end}{total}; more: read again with offset {end})", start + 1));
    }
    out.join("\n")
}

fn read_thread(id: &str, last: u32) -> Result<String, String> {
    let summary = host::threads()
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| format!("There's no thread {id}."))?;
    let projects = projects();
    let head = line(&summary, host::now(), &projects);
    let items = transcript::recent_items(id, last as usize * 3);
    Ok(format!(
        "Thread {} · {} · {} · {}\n{}",
        head.id,
        head.status,
        head.project,
        head.title,
        transcript::entries(&items, 4_000)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_numbered_from_the_offset() {
        let text = (1..=300).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let out = number_lines(&text, 250, false);
        assert!(out.starts_with(" 251  line 251"), "{out}");
        assert!(!out.contains("more:"));
        let first = number_lines(&text, 0, false);
        assert!(
            first.ends_with("(lines 1–200 of 300; more: read again with offset 200)"),
            "{first}"
        );
        // Long lines: fewer of them, and still where to read on.
        let wide = (1..=300).map(|_| "x".repeat(250)).collect::<Vec<_>>().join("\n");
        let out = number_lines(&wide, 0, false);
        assert!(out.len() <= RESULT_CHARS, "{}", out.len());
        assert!(out.ends_with("of 300; more: read again with offset 22)"), "{out}");
        assert_eq!(number_lines("a\nb", 9, false), "The file has 2 lines.");
        assert_eq!(number_lines("", u64::MAX, false), "(an empty file)");
        assert_eq!(number_lines("a", u64::MAX, false), "The file has 1 lines.");
    }

    #[test]
    fn projects_are_found_by_folder() {
        let projects =
            vec![("app".to_owned(), "/p/app".to_owned()), ("web".into(), "/p/app-web".into())];
        assert_eq!(project_of("/p/app/src", &projects).as_deref(), Some("app"));
        assert_eq!(project_of("/p/app-web", &projects).as_deref(), Some("web"));
        assert_eq!(project_of("/q", &projects), None);
        assert_eq!(project_dir("APP", "/q", &projects).as_deref(), Some("/p/app"));
        // The thread's own project: where it works (a worktree, say).
        let tree = "/p/app/.claude/worktrees/x";
        assert_eq!(project_dir("app", tree, &projects).as_deref(), Some(tree));
        assert_eq!(project_dir("web", tree, &projects).as_deref(), Some("/p/app-web"));
    }

    #[test]
    fn a_project_counts_as_named_when_the_user_said_it() {
        let projects = vec![("app".to_owned(), "/p/app".to_owned())];
        assert!(named("file it in app please\n", "app", &projects));
        assert!(named("in /p/app\n", "APP", &projects));
        assert!(!named("file a task about docs\n", "app", &projects));
    }

    #[test]
    fn relative_paths_are_in_the_folder() {
        let abs = |p: &str| absolute_in(p, "/p/app", "/Users/me");
        assert_eq!(abs("src/a.rs"), "/p/app/src/a.rs");
        assert_eq!(abs("./a"), "/p/app/a");
        assert_eq!(abs("."), "/p/app");
        assert_eq!(abs("/etc/hosts"), "/etc/hosts");
        assert_eq!(abs("~/.ssh/id"), "/Users/me/.ssh/id");
        assert_eq!(abs("../../../Users/me/.aws/credentials"), "/Users/me/.aws/credentials");
        assert_eq!(abs("src/../../app2"), "/p/app2");
        assert!(inside(&abs("src/x"), "/p/app"));
        assert!(!inside(&abs("../app2/x"), "/p/app"));
        assert!(!inside("/p/apple", "/p/app"));
        // Windows: drive-rooted, an agent's backslashes, never above the drive.
        let abs = |p: &str| absolute_in(p, "C:/p/app", "C:/Users/me");
        assert_eq!(abs(r"src\a.rs"), "C:/p/app/src/a.rs");
        assert_eq!(abs(r"D:\x"), "D:/x");
        assert_eq!(abs("../../../../x"), "C:/x");
        assert!(inside(&abs("src/x"), "c:/p/app"));
    }

    fn fine(_: &str, _: &Found<'_>) -> Option<String> {
        None
    }

    #[test]
    fn searches_read_greps_exit_codes() {
        let none = |_: &str, _: Option<&str>| false;
        let search = |out: &str, code| search_result("/p", out, code, &[], &none, &fine);
        assert_eq!(
            search("/p\n2\n/h\n/p\n--\n/p/src/a.rs\x003:x\n", Some(0)),
            ("src/a.rs:3:x".into(), false)
        );
        assert_eq!(search("/p\n0\n--\n", Some(1)), ("No matches.".into(), false));
        assert_eq!(search("/p\n0\n--\n/p/a\x001:x\n", Some(2)), ("a:1:x".into(), false));
        assert_eq!(search("/p\n0\n--\n", Some(2)).0, "No matches (some files couldn't be read).");
        assert!(search("/p\n0\n--\n", None).1);
        assert!(search("/p\n0\n--\n/p/a\x001:x\n", None).0.ends_with("Search a narrower folder.)"));
        // A file searched on its own keeps its full name.
        let one = search_result(
            "/p/a.rs",
            "/p/a.rs\n0\n--\n/p/a.rs\x002:x\n",
            Some(0),
            &[],
            &none,
            &fine,
        );
        assert_eq!(one.0, "/p/a.rs:2:x");
        assert!(search("realpath: /p: No such file\n", Some(3)).1);
        let files = ["src/x.rs".to_owned()];
        assert_eq!(
            search_result("/p", "/p\n0\n--\n", Some(1), &files, &none, &fine).0,
            "Files named like it: src/x.rs"
        );
    }

    #[test]
    fn a_link_out_of_the_folders_is_refused() {
        let check = |resolved: &str, _: &Found<'_>| {
            resolved
                .starts_with("/Users/me/.ssh")
                .then(|| "it's outside this thread's folder.".to_owned())
        };
        let read = read_result(
            "/p/notes/id",
            0,
            "FILE\n/Users/me/.ssh/id\n2\n/h\n/p\n--\nSECRET",
            Some(0),
            &check,
        );
        assert!(read.1);
        assert!(!read.0.contains("SECRET"));
        assert!(read.0.starts_with("/p/notes/id leads to /Users/me/.ssh/id"), "{}", read.0);
        // Where it leads is fine: read as usual.
        let ok = read_result("/p/a", 0, "FILE\n/p/b\n2\n/h\n/p\n--\nhello", Some(0), &check);
        assert_eq!(ok, ("   1  hello".into(), false));
        let none = |_: &str, _: Option<&str>| false;
        let search = search_result(
            "/p/notes",
            "/Users/me/.ssh\n2\n/h\n/p\n--\n/Users/me/.ssh/id\x001:SECRET\n",
            Some(0),
            &[],
            &none,
            &check,
        );
        assert!(search.1 && !search.0.contains("SECRET"));
    }

    #[test]
    fn the_check_gets_the_folders_resolved() {
        let seen = std::cell::RefCell::new(None);
        let check = |_: &str, found: &Found<'_>| {
            *seen.borrow_mut() = Some((found.cwd.map(str::to_owned), found.roots.clone()));
            None
        };
        // Home, the thread's folder (a link), a project that didn't resolve,
        // a project that's a link to home, and one to `/`.
        let out = "FILE\n/Volumes/Dev/code/a\n7\n/Users/me\n/Volumes/Dev/code\n\n/Users/me\n/\n/Users\n/q\n--\nhi";
        let read = read_result("/Users/me/code/a", 0, out, Some(0), &check);
        assert_eq!(read, ("   1  hi".into(), false));
        let (cwd, roots) = seen.borrow().clone().unwrap();
        assert_eq!(cwd.as_deref(), Some("/Volumes/Dev/code"));
        assert_eq!(roots, ["/Volumes/Dev/code", "/q"]);
    }

    #[test]
    fn a_search_in_a_linked_folder_hides_by_the_real_folder() {
        let real = std::cell::RefCell::new(Vec::new());
        let hidden = |path: &str, cwd: Option<&str>| {
            real.borrow_mut().push(cwd.map(str::to_owned));
            cwd.is_some_and(|c| path == format!("{c}/.env"))
        };
        let out = "/Volumes/Dev/code\n2\n/Users/me\n/Volumes/Dev/code\n--\n/Volumes/Dev/code/.env\x001:KEY=1\n";
        let (text, _) = search_result("/Users/me/code", out, Some(0), &[], &hidden, &fine);
        assert!(!text.contains("KEY"), "{text}");
        assert_eq!(real.borrow()[0].as_deref(), Some("/Volumes/Dev/code"));
    }

    #[test]
    fn a_header_with_a_folder_too_many_shows_nothing() {
        // A project folder named "a\n/x" would print two lines.
        let out = "FILE\n/p/a\n2\n/h\n/p\n/x\n--\nSECRET";
        let read = read_result("/p/a", 0, out, Some(0), &fine);
        assert!(read.1 && !read.0.contains("SECRET"), "{read:?}");
        let none = |_: &str, _: Option<&str>| false;
        let search = search_result(
            "/p",
            "/p\n1\n/h\n/x\n--\n/p/a\x001:SECRET\n",
            Some(0),
            &[],
            &none,
            &fine,
        );
        assert!(search.1 && !search.0.contains("SECRET"));
    }

    #[test]
    fn folders_holding_home_dont_count() {
        assert!(holds_home("/Users", "/Users/me"));
        assert!(holds_home("/", "/Users/me"));
        assert!(holds_home("/Users/me/", "/Users/me"));
        assert!(!holds_home("/Users/me/code", "/Users/me"));
        assert!(!holds_home("/Users/meg", "/Users/me"));
    }

    #[test]
    fn searches_leave_out_what_the_rules_hide() {
        let hidden = |path: &str, _: Option<&str>| path.starts_with("/p/secret");
        let out = "/p\n2\n/h\n/p\n--\n/p/secret/k:x\x001:x\n/p/src/a\x002:x\n";
        let files = ["secret/k:x".to_owned(), "src/a".to_owned()];
        let (text, _) = search_result("/p", out, Some(0), &files, &hidden, &fine);
        assert_eq!(
            text,
            "Files named like it: src/a\nsrc/a:2:x\n(Left out, by this thread's rules: 1.)"
        );
    }

    #[test]
    fn reads_come_back_as_files_or_folders() {
        let read = |out: &str, code| read_result("/p/a", 0, out, code, &fine);
        assert_eq!(
            read("DIR\n/p/a\n2\n/h\n/p\n--\nsrc/\nREADME.md\n", Some(0)),
            ("src/\nREADME.md".into(), false)
        );
        assert_eq!(read("DIR\n/p/a\n0\n--\n", Some(0)), ("(empty folder)".into(), false));
        assert_eq!(read("FILE\n/p/a\n0\n--\nhello\n", Some(0)), ("   1  hello".into(), false));
        assert_eq!(read("FILE\n/p/a\n0\n--\n", Some(0)), ("(an empty file)".into(), false));
        assert_eq!(read("FILE\n/p/a\n0\n--\nab\0c", Some(0)).0, "/p/a is a binary file.");
        let missing = read("realpath: /p/a: No such file or directory\n", Some(1));
        assert!(missing.1 && missing.0.contains("No such file"), "{missing:?}");
        assert!(read("FILE\n/p/a\n0\n--\n", None).0.contains("took too long"));
    }
}
