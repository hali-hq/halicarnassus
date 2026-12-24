//! `hal call orchestrator …`: the roles, and the two methods `hal thread new
//! --role` uses (`resolve`, `record`).

use std::fmt::Write as _;

use hal_sdk::{
    Caller, host,
    json::{Persist, Value},
};

use crate::{
    Orchestrator, edit, notes,
    resolve::{self, Verdict},
    run,
    store::{self, Record},
};

pub const HELP: &str = "\
hal call orchestrator <method> [args…]: roles for coordinated work (Settings → Roles).
The role methods (roles to use-computer-roles) work on the roles of the calling thread's
project. A project with no roles of its own uses this computer's; its first change copies
them. --computer: this computer's roles. --project <folder>: that project's (`hal project`).
  roles                     every role: id, title and the model a thread would get now
  role <role>               one role whole: its models in order, how each stands, its prompt
  set-title <role> <name>   rename a role (its id stays)
  set-prompt <role> <text>  set a role's prompt to the text (the rest of the line)
  set-models <role> [<model> [--effort <level>] [--account <id>]]…
                            set a role's models, in order (`hal models` lists them); each
                            option is about the model before it. None: the role takes the
                            model the thread is started with
  add-role <name>           add a role; its id is made from the name
  remove-role <role>        remove a role (not the coordinator)
  set-floor <0-100>         skip a model at or under this share left (this computer's,
                            for every project)
  set-warn <0-100>          warn the coordinator under this share left (this computer's)
  use-computer-roles        the project drops its own roles and uses this computer's again
  resolve <role> [--prompt-only] [--project <folder>]
                            the model, effort and account a new thread with the role
                            gets now, its prompt and why, as JSON (what `hal thread new
                            --role` uses). --prompt-only skips choosing: only the prompt.
                            Fails, with each model's reason, when none can be used
  record <thread> <json>    note that a thread was started with a role (the host does this)
  status [--done] <text>    the calling thread's one-line status in its coordinator's run
                            pane; --done says its work is done. Its next turn clears both
  note-propose <text>       propose a note for the calling thread's project; once the user
                            approves it (the project's Notes panel), every new session there
                            gets it. The same text twice is one note
  help                      this text
<role> is a role's id (`roles` lists them). Start a worker with `hal thread new --background --role <id>`.
The role methods take --on <computer> (`hal computers`): they run on that computer, with its
roles and models; there they use that computer's roles, or --project <a folder there>.";

pub fn call(
    p: &mut Orchestrator,
    method: &str,
    args: &[String],
    caller: &Caller,
) -> Result<String, String> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    match method {
        "help" | "--help" | "-h" => Ok(HELP.to_owned()),
        "resolve" => {
            let (key, prompt_only, project) = parse_resolve(args)?;
            // The host's spelling of a folder, as `host::projects` keys it.
            let projects: Vec<String> = host::projects().into_iter().map(|p| p.path).collect();
            let project =
                project.map(|f| find_project(f, &projects).unwrap_or_else(|| folder_key(f)));
            let world = p.world(project.as_deref());
            resolve_role(p, key, prompt_only, project.as_deref(), &world)
        }
        "record" => match (arg(0), arg(1)) {
            (Some(thread), Some(json)) => record(thread, json),
            _ => Err("Usage: record <thread> <json>".to_owned()),
        },
        "status" => status(caller.thread.as_deref(), args),
        "note-propose" => {
            notes::propose(&mut p.notes, caller.thread.as_deref(), args, notes::project_of)
        }
        m if ROLE_METHODS.contains(&m) => {
            let scope = Scope::parse(args)?;
            let projects = || host::projects().into_iter().map(|p| p.path).collect();
            let project = scope.which(m, caller.thread.as_deref(), projects, notes::project_of)?;
            let world = p.world(project.as_deref());
            let (said, changed) = role_method(p, m, &scope.args, project.as_deref(), &world)?;
            if changed {
                // An open Roles page shows the change.
                p.refill_pages(project.as_deref(), None);
                host::request_render();
            }
            Ok(said)
        }
        other => Err(format!("Unknown method “{other}”.\n\n{HELP}")),
    }
}

/// The methods that read or change a list of roles.
const ROLE_METHODS: [&str; 11] = [
    "roles",
    "list",
    "role",
    "set-title",
    "set-prompt",
    "set-models",
    "add-role",
    "remove-role",
    "set-floor",
    "set-warn",
    "use-computer-roles",
];

/// Which list a role method is about, and its other arguments.
#[derive(Debug, Default, PartialEq)]
struct Scope {
    computer: bool,
    project: Option<String>,
    args: Vec<String>,
}

impl Scope {
    /// `--computer` and `--project <folder>` out of `args`, anywhere before
    /// `--`; what follows `--` is kept as it is.
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut scope = Scope::default();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--" => scope.args.extend(it.by_ref().cloned()),
                "--computer" => scope.computer = true,
                "--project" => {
                    let folder = it.next().ok_or("--project needs a project's folder.")?;
                    scope.project = Some(folder.clone());
                }
                _ => scope.args.push(arg.clone()),
            }
        }
        if scope.computer && scope.project.is_some() {
            return Err("Give --computer or --project, not both.".to_owned());
        }
        Ok(scope)
    }

    /// The project whose roles `method` is about (`None`: the
    /// computer's): the one named, which must be one of `projects`, else
    /// the calling `thread`'s. The two allowance levels are always the
    /// computer's.
    fn which(
        &self,
        method: &str,
        thread: Option<&str>,
        projects: impl FnOnce() -> Vec<String>,
        project_of: impl FnOnce(&str) -> Option<String>,
    ) -> Result<Option<String>, String> {
        if matches!(method, "set-floor" | "set-warn") {
            return match self.project {
                Some(_) => Err("The two allowance levels are this computer's, for every \
                                project: set-floor and set-warn take no --project."
                    .to_owned()),
                None => Ok(None),
            };
        }
        if self.computer {
            return Ok(None);
        }
        if let Some(folder) = &self.project {
            return match find_project(folder, &projects()) {
                Some(p) => Ok(Some(p)),
                None => Err(format!(
                    "{folder} isn't a project here (`hal project` lists them): nothing was read \
                     or changed."
                )),
            };
        }
        Ok(thread.filter(|t| !t.is_empty()).and_then(project_of))
    }
}

/// A folder as plugins see project folders: forward slashes, no slash at
/// the end (`C:\\work\\app\\` is `C:/work/app`).
fn folder_key(folder: &str) -> String {
    folder.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// The project of `projects` that `folder` names, however it's written.
fn find_project(folder: &str, projects: &[String]) -> Option<String> {
    let key = folder_key(folder);
    projects.iter().find(|p| folder_key(p) == key).cloned()
}

/// "the roles of project demo-app", or of this computer.
fn whose(project: Option<&str>) -> String {
    match project {
        Some(folder) => format!("the roles of project {}", project_name(folder)),
        None => "the roles of this computer".to_owned(),
    }
}

/// A project's name: its folder's last part.
pub fn project_name(folder: &str) -> &str {
    folder.trim_end_matches('/').rsplit('/').next().unwrap_or(folder)
}

/// Role method `method` on `project`'s roles (`None`: the computer's),
/// `world` being what the app knows now: what to say, and whether a list
/// changed.
fn role_method(
    p: &mut Orchestrator,
    method: &str,
    args: &[String],
    project: Option<&str>,
    world: &resolve::World,
) -> Result<(String, bool), String> {
    let whose = whose(project);
    let own = project.is_some_and(|f| p.has_own(f));
    match method {
        "roles" | "list" => {
            if !args.is_empty() {
                return Err(format!("Usage: {method} [--computer | --project <folder>]"));
            }
            let list = roles(p.list(project), world);
            Ok((format!("{}{}:\n{list}", upper(&whose), uses(project, own)), false))
        }
        "use-computer-roles" => {
            let Some(folder) = project.filter(|_| args.is_empty()) else {
                return Err("Usage: use-computer-roles, from a thread in the project, or with \
                            --project <folder>."
                    .to_owned());
            };
            if !p.drop_own(folder) {
                let said = format!(
                    "Project {} has no roles of its own: it uses the roles of this computer \
                     already. Nothing changed.",
                    project_name(folder)
                );
                return Ok((said, false));
            }
            Ok((format!("Removed {whose}: the project uses the roles of this computer now."), true))
        }
        _ => {
            let mut list = p.list(project).clone();
            let done =
                edit::run(method, args, &mut list, world).map_err(|e| format!("{e} ({whose})"))?;
            if method == "role" {
                return Ok((
                    format!("{}{}:\n{}", upper(&whose), uses(project, own), done.said),
                    false,
                ));
            }
            let mut said = format!("{} ({whose})", done.said);
            if done.changed {
                p.keep(project, list);
                if project.is_some() && !own {
                    said.push_str(
                        "\nThe project had no roles of its own: it has a copy of this \
                         computer's now, with this change.",
                    );
                }
            }
            Ok((said, done.changed))
        }
    }
}

/// Said of a project with no roles of its own.
fn uses(project: Option<&str>, own: bool) -> &'static str {
    if project.is_some() && !own {
        " (it has none of its own: the roles of this computer)"
    } else {
        ""
    }
}

fn upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn find<'a>(roles: &'a store::Roles, key: &str, whose: &str) -> Result<&'a store::Role, String> {
    roles.get(key).ok_or_else(|| format!("No role “{key}” in {whose}. The roles: {}.", roles.ids()))
}

fn roles(list: &store::Roles, world: &resolve::World) -> String {
    let mut out = String::new();
    for r in &list.roles {
        let now = match resolve::resolve(r, list, world) {
            Ok(choice) => choice.reason,
            Err(_) => "no model can be used now".to_owned(),
        };
        writeln!(out, "{:<20} {:<20} {now}", r.id, r.title).ok();
    }
    write!(out, "Skip a model at or under {}% left; warn under {}%.", list.floor, list.warn).ok();
    out
}

/// `resolve <role> [--prompt-only] [--project <folder>]`: the role, whether
/// only its prompt is wanted, and the project the host files the new
/// thread under (it may not be added yet).
fn parse_resolve(args: &[String]) -> Result<(&str, bool, Option<&str>), String> {
    const USAGE: &str = "Usage: resolve <role> [--prompt-only] [--project <folder>]";
    let (mut key, mut prompt_only, mut project) = (None, false, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--prompt-only" => prompt_only = true,
            "--project" => project = Some(it.next().ok_or(USAGE)?.as_str()),
            other if other.starts_with("--") => return Err(format!("Unknown option “{other}”.")),
            role if key.is_none() => key = Some(role),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok((key.ok_or(USAGE)?, prompt_only, project))
}

fn resolve_role(
    p: &mut Orchestrator,
    key: &str,
    prompt_only: bool,
    project: Option<&str>,
    world: &resolve::World,
) -> Result<String, String> {
    // A project with none of its own: the computer's roles, said so.
    let whose = match project {
        Some(f) if !p.has_own(f) => {
            format!("the roles of this computer (project {} has none of its own)", project_name(f))
        }
        _ => whose(project),
    };
    let roles = p.list(project);
    let r = find(roles, key, &whose)?;
    let choice = if prompt_only {
        resolve::Choice { candidate: None, reason: "the model was given".to_owned() }
    } else {
        resolve::resolve(r, roles, world).map_err(|err| format!("{err} (from {whose})"))?
    };
    let c = choice.candidate.unwrap_or_default();
    let some = |s: String| Some(s).filter(|s| !s.is_empty());
    let answer = Value::Object(
        [
            ("role", r.id.to_json()),
            ("title", r.title.to_json()),
            ("prompt", r.prompt.to_json()),
            ("model", some(c.model).to_json()),
            ("effort", c.effort.to_json()),
            ("account", c.account.to_json()),
            ("reason", choice.reason.to_json()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect(),
    );
    Ok(answer.to_string())
}

fn record(thread: &str, json: &str) -> Result<String, String> {
    let record = Value::parse(json)
        .and_then(|v| Record::from_json(&v))
        .filter(|r| !thread.is_empty() && !r.role.is_empty())
        .ok_or("record takes a thread id and {\"role\", \"title\", \"model\", \"account\", \"reason\"}.")?;
    store::save_record(thread, &record);
    if run::is_coordinator(Some(&record)) {
        Orchestrator::limit_run(Some(thread));
    }
    host::request_render();
    Ok(String::new())
}

/// `status [--done] <text>` from `thread`, the thread that ran it.
fn status(thread: Option<&str>, args: &[String]) -> Result<String, String> {
    let (text, done) = parse_status(thread, args)?;
    let thread = thread.unwrap_or_default();
    store::set_status(thread, Some(&store::Status { text, done }));
    host::request_render();
    Ok(if done { "Status set, marked done." } else { "Status set." }.to_owned())
}

/// The status's text and done mark, or why the call is refused.
fn parse_status(thread: Option<&str>, args: &[String]) -> Result<(String, bool), String> {
    if thread.is_none_or(str::is_empty) {
        return Err("`status` sets the status of the thread that runs it: run it from a \
                    thread of the app."
            .to_owned());
    }
    let done = args.first().is_some_and(|a| a == "--done");
    let text = args[usize::from(done)..].join(" ").trim().to_owned();
    if text.is_empty() {
        return Err("Usage: status [--done] <text>".to_owned());
    }
    Ok((text, done))
}

/// How a candidate stands, for Settings: (text, theme color).
pub fn standing(v: &Verdict, warn: u32) -> (String, &'static str) {
    match v {
        Verdict::Unusable(why) => (why.clone(), "danger"),
        Verdict::Left(share, _) if *share * 100. < f64::from(warn) => (resolve::says(v), "warning"),
        Verdict::Left(..) => (resolve::says(v), "text-muted"),
        Verdict::Unknown(_) => ("allowance unknown".to_owned(), "text-faint"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    use crate::resolve::tests::{OPUS, test_world};

    fn method(
        p: &mut Orchestrator,
        m: &str,
        a: &str,
        project: Option<&str>,
    ) -> Result<(String, bool), String> {
        role_method(p, m, &args(a), project, &test_world())
    }

    fn prompt(p: &mut Orchestrator, project: Option<&str>, role: &str) -> String {
        p.list(project).get(role).unwrap().prompt.clone()
    }

    #[test]
    fn scope_options_come_out_of_the_arguments() {
        let s = Scope::parse(&args("set-prompt --project /a builder Be brief.")).unwrap();
        assert_eq!(s.project.as_deref(), Some("/a"));
        assert_eq!(s.args, args("set-prompt builder Be brief."));
        let s = Scope::parse(&args("builder -- --project /a --computer")).unwrap();
        assert_eq!((s.project, s.computer), (None, false), "after --: text");
        assert_eq!(s.args, args("builder --project /a --computer"));
        assert!(Scope::parse(&args("--computer --project /a")).unwrap_err().contains("not both"));
        assert!(Scope::parse(&args("roles --project")).unwrap_err().contains("needs a project"));
    }

    /// The calling thread's project by default; a named folder must be a
    /// project; the two levels are always the computer's.
    #[test]
    fn a_call_is_about_the_calling_threads_project() {
        let projects = || vec!["/work/a".to_owned(), "/work/b".to_owned()];
        let in_a = |_: &str| Some("/work/a".to_owned());
        let which = |a: &str, m: &str, thread: Option<&str>| {
            Scope::parse(&args(a)).unwrap().which(m, thread, projects, in_a)
        };
        assert_eq!(which("", "set-models", Some("t")), Ok(Some("/work/a".into())));
        assert_eq!(which("", "roles", None), Ok(None), "no thread: the computer's");
        assert_eq!(which("", "roles", Some("")), Ok(None));
        let nowhere = Scope::default().which("roles", Some("t"), projects, |_| None);
        assert_eq!(nowhere, Ok(None), "a thread in no project");
        assert_eq!(which("--computer", "set-models", Some("t")), Ok(None));
        assert_eq!(which("--project /work/b/", "role", Some("t")), Ok(Some("/work/b".into())));
        // A native Windows path names the same project as the plugin's.
        let windows = || vec!["C:/work/app".to_owned()];
        let scope = Scope { project: Some("C:\\work\\app\\".into()), ..Scope::default() };
        assert_eq!(scope.which("role", None, windows, in_a), Ok(Some("C:/work/app".into())));
        assert_eq!(find_project("C:\\work\\app", &windows()).as_deref(), Some("C:/work/app"));
        assert_eq!(folder_key("C:\\work\\new\\"), "C:/work/new");
        let err = which("--project /work/c", "set-models", Some("t")).unwrap_err();
        assert!(err.contains("/work/c isn't a project here"), "{err}");
        // The levels: the computer's from a thread in a project, refused
        // with --project.
        assert_eq!(which("", "set-floor", Some("t")), Ok(None));
        let err = which("--project /work/a", "set-warn", None).unwrap_err();
        assert!(err.contains("take no --project"), "{err}");
    }

    /// The first change for a project copies the computer's roles; the
    /// computer's and other projects' stay as they were, and a later change
    /// to the computer's doesn't reach the copy.
    #[test]
    fn a_projects_first_change_copies_the_computers_roles() {
        let mut p = Orchestrator::default();
        let computer = p.roles.clone();
        let (said, changed) =
            method(&mut p, "set-prompt", "builder Build small.", Some("/work/a")).unwrap();
        assert!(changed);
        assert!(said.contains("(the roles of project a)"), "{said}");
        assert!(said.contains("it has a copy of this computer's now"), "{said}");
        assert_eq!(prompt(&mut p, Some("/work/a"), "builder"), "Build small.");
        assert_eq!(p.roles, computer, "the computer's are as they were");
        assert_eq!(
            prompt(&mut p, Some("/work/b"), "builder"),
            computer.get("builder").unwrap().prompt
        );
        assert!(store::kv_get("roles:/work/a").is_some());
        assert!(store::kv_get("roles:/work/b").is_none());

        // The second change says nothing of a copy.
        let (said, _) = method(&mut p, "set-title", "builder Maker", Some("/work/a")).unwrap();
        assert!(!said.contains("copy"), "{said}");
        // A change to the computer's: not in the project's copy.
        method(&mut p, "set-prompt", "builder Computer.", None).unwrap();
        assert_eq!(prompt(&mut p, Some("/work/a"), "builder"), "Build small.");
        assert_eq!(prompt(&mut p, Some("/work/b"), "builder"), "Computer.");

        // Read back from the kv, as after a restart.
        let mut again = Orchestrator::default();
        assert_eq!(prompt(&mut again, Some("/work/a"), "builder"), "Build small.");
        assert_eq!(again.list(Some("/work/a")).get("builder").unwrap().title, "Maker");
    }

    /// A refused change keeps no copy; a read makes none either.
    #[test]
    fn a_refused_first_change_keeps_no_copy() {
        let mut p = Orchestrator::default();
        let err =
            method(&mut p, "set-models", "builder hal.claude:nope", Some("/work/a")).unwrap_err();
        assert!(err.contains("No model"), "{err}");
        let (said, changed) = method(&mut p, "role", "builder", Some("/work/a")).unwrap();
        assert!(!changed);
        assert!(said.starts_with("The roles of project a (it has none of its own"), "{said}");
        let (said, _) = method(&mut p, "roles", "", Some("/work/a")).unwrap();
        assert!(said.starts_with("The roles of project a (it has none"), "{said}");
        assert!(!p.has_own("/work/a"));
        assert!(store::kv_get("roles:/work/a").is_none());
        let (said, _) = method(&mut p, "roles", "", None).unwrap();
        assert!(said.starts_with("The roles of this computer:\n"), "{said}");
    }

    #[test]
    fn use_computer_roles_drops_the_projects_own() {
        let mut p = Orchestrator::default();
        let (said, changed) = method(&mut p, "use-computer-roles", "", Some("/work/a")).unwrap();
        assert!(!changed);
        assert!(
            said.contains("has no roles of its own") && said.contains("Nothing changed"),
            "{said}"
        );
        method(&mut p, "add-role", "Auditor", Some("/work/a")).unwrap();
        assert!(p.list(Some("/work/a")).get("auditor").is_some());
        let (said, changed) = method(&mut p, "use-computer-roles", "", Some("/work/a")).unwrap();
        assert!(changed, "{said}");
        assert!(p.list(Some("/work/a")).get("auditor").is_none());
        assert!(store::kv_get("roles:/work/a").is_none());
        assert!(method(&mut p, "use-computer-roles", "", None).unwrap_err().contains("Usage"));
        assert!(method(&mut p, "use-computer-roles", "x", Some("/work/a")).is_err());
    }

    /// The levels are the computer's: every list reads them, and a
    /// project's copy keeps none of its own.
    #[test]
    fn the_levels_are_the_computers_for_every_list() {
        let mut p = Orchestrator::default();
        method(&mut p, "add-role", "Auditor", Some("/work/a")).unwrap();
        method(&mut p, "set-warn", "40", None).unwrap();
        method(&mut p, "set-floor", "30", None).unwrap();
        assert_eq!((p.list(Some("/work/a")).floor, p.list(Some("/work/a")).warn), (30, 40));
        assert!(!store::kv_get("roles:/work/a").unwrap().contains("floor"));
        let (said, _) = method(&mut p, "roles", "", Some("/work/a")).unwrap();
        assert!(said.ends_with("Skip a model at or under 30% left; warn under 40%."), "{said}");
    }

    /// A project value that isn't a list of roles is kept, and the
    /// computer's roles stand in.
    #[test]
    fn a_malformed_project_value_uses_the_computers_roles() {
        store::kv_set("roles:/work/a", Some(r#"{"roles":false}"#));
        let mut p = Orchestrator::default();
        assert!(!p.has_own("/work/a"));
        assert_eq!(p.list(Some("/work/a")).roles, store::Roles::default().roles);
        assert_eq!(
            store::kv_get("roles-unreadable:/work/a").as_deref(),
            Some(r#"{"roles":false}"#)
        );
    }

    #[test]
    fn resolve_uses_the_projects_roles_and_says_which() {
        assert_eq!(parse_resolve(&args("builder")), Ok(("builder", false, None)));
        assert_eq!(
            parse_resolve(&args("builder --project /work/a --prompt-only")),
            Ok(("builder", true, Some("/work/a")))
        );
        assert!(parse_resolve(&args("builder --project")).is_err());
        assert!(parse_resolve(&args("builder other")).is_err());
        assert!(parse_resolve(&args("builder --fast")).unwrap_err().contains("Unknown option"));
        assert!(parse_resolve(&[]).is_err());

        let mut p = Orchestrator::default();
        let w = test_world();
        method(&mut p, "set-models", &format!("builder {OPUS}"), Some("/work/a")).unwrap();
        method(&mut p, "remove-role", "design-challenger", Some("/work/a")).unwrap();
        let a = resolve_role(&mut p, "builder", false, Some("/work/a"), &w).unwrap();
        assert!(a.contains(OPUS), "{a}");
        let computer = resolve_role(&mut p, "builder", false, None, &w).unwrap();
        assert!(!computer.contains(OPUS), "{computer}");
        // A project not added yet, or with no list: the computer's.
        let new = resolve_role(&mut p, "builder", true, Some("/work/new"), &w).unwrap();
        assert!(new.contains("\"model\":null"), "{new}");
        let err =
            resolve_role(&mut p, "design-challenger", false, Some("/work/a"), &w).unwrap_err();
        assert!(err.contains("No role “design-challenger” in the roles of project a"), "{err}");
        assert!(resolve_role(&mut p, "design-challenger", true, None, &w).is_ok());
        // A project with none of its own: the computer's roles, said so.
        let err = resolve_role(&mut p, "nope", true, Some("/work/new"), &w).unwrap_err();
        assert!(err.contains("in the roles of this computer (project new has none"), "{err}");
        // An edit refused names the list too.
        let err = method(&mut p, "set-title", "design-challenger X", Some("/work/a")).unwrap_err();
        assert!(err.ends_with("(the roles of project a)"), "{err}");
    }

    #[test]
    fn status_needs_a_calling_thread_and_text() {
        assert!(parse_status(None, &args("Building")).unwrap_err().contains("thread of the app"));
        assert!(parse_status(Some(""), &args("Building")).is_err());
        assert_eq!(
            parse_status(Some("t"), &args("--done")).unwrap_err(),
            "Usage: status [--done] <text>"
        );
        assert_eq!(
            parse_status(Some("t"), &args("Fixes 2 findings")).unwrap(),
            ("Fixes 2 findings".into(), false)
        );
        assert_eq!(
            parse_status(Some("t"), &args("--done Signed off")).unwrap(),
            ("Signed off".into(), true)
        );
    }
}
