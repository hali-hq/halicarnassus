//! Running the model's tool calls against the app: looking up what they
//! name ([`resolve`]) and doing them ([`run`]). Reads of files and threads
//! answer at once; searches and `hal call tasks` run as processes, whose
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
/// Folders a search skips.
const SKIP_DIRS: [&str; 7] = [".git", "target", "node_modules", ".build", "dist", "build", ".venv"];

/// The app's projects, without the app's own data folder (the mini-agent's
/// home): (name, folder).
pub fn projects() -> Vec<(String, String)> {
    let own = host::app_info().data_dir;
    host::projects().into_iter().filter(|p| p.path != own).map(|p| (p.name, p.path)).collect()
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
    threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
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
        Call::Tasks { project, id } => {
            Job::Tasks { dir: project_for(sess, project, no_project, &projects)?, id }
        }
        Call::CreateTask { project, title, description } => Job::CreateTask {
            dir: project_for(sess, project, no_project, &projects)?,
            title,
            description,
        },
        Call::SendToThread { id, text } => Job::Send { thread: thread_id(&id)?, text },
        Call::Escalate { reason } => Job::Escalate { reason },
    })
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
        return Err(which_project("task", projects));
    }
    match project {
        Some(name) => project_dir(&name, &sess.cwd, projects).ok_or_else(|| {
            let names: Vec<&str> = projects.iter().map(|(n, _)| n.as_str()).collect();
            format!("There's no project called {name}. Projects: {}.", names.join(", "))
        }),
        None if no_project => Err(which_project("task", projects)),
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
fn absolute(path: &str, cwd: &str) -> String {
    let path = path.trim();
    if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{rest}", host::home_dir())
    } else if path.starts_with('/') {
        path.to_owned()
    } else {
        let rest = path.trim_start_matches("./");
        if rest.is_empty() || rest == "." { cwd.to_owned() } else { format!("{cwd}/{rest}") }
    }
}

/// Do a job; `key` names its process, if it needs one.
pub fn run(sess: &Sess, key: &str, job: &Job) -> Started {
    let done = |result: Result<String, String>| match result {
        Ok(content) => Started::Done { content: cut(&content, RESULT_CHARS), is_error: false },
        Err(content) => Started::Done { content, is_error: true },
    };
    match job {
        Job::Read { path, offset } => done(read(path, *offset)),
        Job::ReadThread { id, last } => done(read_thread(id, *last)),
        Job::Send { thread, text } => {
            let options = SendOptions { as_plugin: true, quiet: false, meta: Vec::new() };
            host::send_with(thread, text, &[], &options);
            done(Ok("Sent.".into()))
        }
        Job::Search { query, dir } => {
            let mut command: Vec<String> =
                ["/usr/bin/grep", "-rnIi", "-F", "-m", "5"].map(str::to_owned).to_vec();
            command.extend(SKIP_DIRS.iter().map(|d| format!("--exclude-dir={d}")));
            command.extend(["-e".to_owned(), query.clone(), ".".to_owned()]);
            spawn(key, Spawn::new(command).cwd(dir), done)
        }
        Job::Tasks { dir, .. } | Job::CreateTask { dir, .. } => {
            let cli = sess.env.get("HAL_CLI").cloned().unwrap_or_else(|| "hal".into());
            let mut command = vec![cli];
            command.extend(job.tasks_args().unwrap_or_default());
            let spawn_ =
                sess.env.iter().fold(Spawn::new(command).cwd(dir), |s, (k, v)| s.env(k, v));
            spawn(key, spawn_, done)
        }
        Job::Escalate { .. } => done(Err("Escalating isn't run as a job.".into())),
    }
}

fn spawn(key: &str, spawn: Spawn, done: impl Fn(Result<String, String>) -> Started) -> Started {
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

/// A job's process ended: its result. `search` jobs say "No matches."
/// rather than fail when grep finds nothing (exit code 1).
pub fn finish(process: &str, code: Option<i32>, job: Option<&Job>) -> (String, bool) {
    let output = Output::new(process).read_string();
    process::forget(process);
    let (content, is_error) = match job {
        Some(Job::Search { query, dir }) => {
            let mut lines: Vec<String> = output
                .lines()
                .take(SEARCH_LINES)
                .map(|l| cut(l.strip_prefix("./").unwrap_or(l), 240))
                .collect();
            let files = host::search_files(dir, query, 8);
            if !files.is_empty() {
                lines.insert(0, format!("Files named like it: {}", files.join(", ")));
            }
            match code {
                Some(0 | 1) if lines.is_empty() => ("No matches.".to_owned(), false),
                Some(0 | 1) => (lines.join("\n"), false),
                _ => (format!("The search failed: {}", output.trim()), true),
            }
        }
        _ => {
            let text = output.trim();
            let text = if text.is_empty() { "Done." } else { text };
            (text.to_owned(), code != Some(0))
        }
    };
    (cut(&content, RESULT_CHARS), is_error)
}

/// A folder's entries, or a file's lines from `offset`, numbered.
fn read(path: &str, offset: u64) -> Result<String, String> {
    if let Ok(entries) = host::read_folder(path) {
        let mut out: Vec<String> = entries
            .iter()
            .take(FOLDER_ENTRIES)
            .map(|e| {
                let slash = if e.is_dir { "/" } else { "" };
                let ignored = if e.ignored { " (ignored)" } else { "" };
                format!("{}{slash}{ignored}", e.name)
            })
            .collect();
        if entries.len() > FOLDER_ENTRIES {
            out.push(format!("… and {} more", entries.len() - FOLDER_ENTRIES));
        }
        return Ok(if out.is_empty() { "(empty folder)".into() } else { out.join("\n") });
    }
    let bytes = host::read_file_range(path, 0, READ_BYTES)
        .map_err(|err| format!("Couldn't read {path}: {err}"))?;
    if bytes.contains(&0) {
        return Ok(format!("{path} is a binary file."));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(number_lines(&text, offset, bytes.len() == READ_BYTES as usize))
}

/// Lines from `offset` (0-based), numbered from 1, [`READ_LINES`] of them.
fn number_lines(text: &str, offset: u64, truncated: bool) -> String {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let lines: Vec<&str> = text.lines().collect();
    if start >= lines.len() && !lines.is_empty() {
        return format!("The file has {} lines.", lines.len());
    }
    let end = (start + READ_LINES).min(lines.len());
    let mut out: Vec<String> =
        (start..end).map(|ix| format!("{:>4}  {}", ix + 1, cut(lines[ix], 300))).collect();
    if end < lines.len() || truncated {
        out.push(format!("(more: read again with offset {end})"));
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
        assert!(first.ends_with("(more: read again with offset 200)"));
        assert_eq!(number_lines("a\nb", 9, false), "The file has 2 lines.");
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
        assert_eq!(absolute("src/a.rs", "/p"), "/p/src/a.rs");
        assert_eq!(absolute("./a", "/p"), "/p/a");
        assert_eq!(absolute(".", "/p"), "/p");
        assert_eq!(absolute("/etc/hosts", "/p"), "/etc/hosts");
    }
}
