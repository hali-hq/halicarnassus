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
    store::{self, Record},
};

pub const HELP: &str = "\
hal call orchestrator <method> [args…]: roles for coordinated work (Settings → Roles).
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
  set-floor <0-100>         skip a model at or under this share left (every role)
  set-warn <0-100>          warn the coordinator under this share left (every role)
  resolve <role> [--prompt-only]  the model, effort and account a new thread with the role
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
roles and the role methods (role to set-warn) take --on <computer> (`hal computers`): they run on that
computer, with its roles and models.";

pub fn call(
    p: &mut Orchestrator,
    method: &str,
    args: &[String],
    caller: &Caller,
) -> Result<String, String> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    match method {
        "help" | "--help" | "-h" => Ok(HELP.to_owned()),
        "roles" | "list" => Ok(roles(p)),
        "resolve" => {
            resolve_role(p, arg(0).ok_or("Usage: resolve <role> [--prompt-only]")?, arg(1))
        }
        "record" => match (arg(0), arg(1)) {
            (Some(thread), Some(json)) => record(thread, json),
            _ => Err("Usage: record <thread> <json>".to_owned()),
        },
        "status" => status(caller.thread.as_deref(), args),
        "note-propose" => {
            notes::propose(&mut p.notes, caller.thread.as_deref(), args, notes::project_of)
        }
        m if edit::METHODS.contains(&m) => {
            let world = p.world();
            let done = edit::run(m, args, &mut p.roles, &world)?;
            if done.changed {
                store::save(&p.roles);
                // An open Roles page shows the change.
                p.ui.refill();
                host::request_render();
            }
            Ok(done.said)
        }
        other => Err(format!("Unknown method “{other}”.\n\n{HELP}")),
    }
}

fn find<'a>(p: &'a Orchestrator, key: &str) -> Result<&'a store::Role, String> {
    p.roles.get(key).ok_or_else(|| format!("No role “{key}”. The roles: {}.", p.roles.ids()))
}

fn roles(p: &mut Orchestrator) -> String {
    let world = p.world();
    let mut out = String::new();
    for r in &p.roles.roles {
        let now = match resolve::resolve(r, &p.roles, &world) {
            Ok(choice) => choice.reason,
            Err(_) => "no model can be used now".to_owned(),
        };
        writeln!(out, "{:<20} {:<20} {now}", r.id, r.title).ok();
    }
    write!(out, "Skip a model at or under {}% left; warn under {}%.", p.roles.floor, p.roles.warn)
        .ok();
    out
}

fn resolve_role(p: &mut Orchestrator, key: &str, flag: Option<&str>) -> Result<String, String> {
    let prompt_only = match flag {
        None => false,
        Some("--prompt-only") => true,
        Some(other) => return Err(format!("Unknown option “{other}”.")),
    };
    let world = p.world();
    let r = find(p, key)?;
    let choice = if prompt_only {
        resolve::Choice { candidate: None, reason: "the model was given".to_owned() }
    } else {
        resolve::resolve(r, &p.roles, &world)?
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
