//! `hal call orchestrator …` methods that change roles: what Settings →
//! Roles does, for a computer without a window and for agents. Each one
//! checks what the page checks (a known role, a model the catalog offers,
//! an effort the model takes, an account of its provider, a threshold
//! from 0 to 100), plus a floor no higher than the warn level, and changes
//! nothing when it refuses.

use std::fmt::Write as _;

use hal_sdk::models;

use crate::{
    cli,
    resolve::{self, World},
    store::{self, Candidate, Role, Roles},
};

/// The methods here: `--on <computer>` forwards only these.
pub const METHODS: [&str; 8] = [
    "role",
    "set-title",
    "set-prompt",
    "set-models",
    "add-role",
    "remove-role",
    "set-floor",
    "set-warn",
];

/// What a method did: the text to print, and whether it changed the roles.
pub struct Done {
    pub said: String,
    pub changed: bool,
}

fn changed(said: String) -> Done {
    Done { said, changed: true }
}

/// Run edit method `method` with `args` on `roles`, `world` being what
/// the app knows now. On an error `roles` is as it was.
pub fn run(
    method: &str,
    args: &[String],
    roles: &mut Roles,
    world: &World,
) -> Result<Done, String> {
    let rest = |from: usize| args.get(from..).unwrap_or_default().join(" ");
    let role_id = || args.first().map(String::as_str).ok_or_else(|| usage(method));
    match method {
        "role" => {
            let [id] = args else { return Err(usage(method)) };
            let role = find(roles, id)?;
            Ok(Done { said: show(role, roles, world), changed: false })
        }
        "set-title" => {
            let id = role_id()?;
            let title = rest(1).trim().to_owned();
            if title.is_empty() {
                return Err(usage(method));
            }
            find_mut(roles, id)?.title.clone_from(&title);
            Ok(changed(format!("Role {id} is named “{title}” now.")))
        }
        "set-prompt" => {
            // The text is needed: `""` clears the prompt.
            let id = role_id()?;
            if args.len() < 2 {
                return Err(usage(method));
            }
            let prompt = rest(1);
            find_mut(roles, id)?.prompt.clone_from(&prompt);
            Ok(changed(format!(
                "Role {id}'s prompt is set ({} characters).",
                prompt.chars().count()
            )))
        }
        "set-models" => {
            let id = role_id()?;
            find(roles, id)?;
            let list = parse_models(&args[1..], world)?;
            let count = list.len();
            find_mut(roles, id)?.candidates = list;
            Ok(changed(match count {
                0 => {
                    format!("Role {id} lists no models now: it takes the model it's started with.")
                }
                n => format!("Role {id} lists {n} model{} now.", if n == 1 { "" } else { "s" }),
            }))
        }
        "add-role" => {
            let title = rest(0);
            let id = roles
                .add(&title)
                .ok_or("Usage: add-role <name> (a name with a letter or a digit)")?;
            Ok(changed(format!("Added role {id} (“{}”). It lists no models yet.", title.trim())))
        }
        "remove-role" => {
            let [id] = args else { return Err(usage(method)) };
            let id = id.as_str();
            find(roles, id)?;
            if id == store::COORDINATOR {
                return Err("The coordinator role can't be removed.".to_owned());
            }
            roles.remove(id);
            Ok(changed(format!("Removed role {id}.")))
        }
        "set-floor" | "set-warn" => {
            let [value] = args else { return Err(usage(method)) };
            let n = percent(value)?;
            let floor = method == "set-floor";
            let (floor_n, warn_n) = if floor { (n, roles.warn) } else { (roles.floor, n) };
            roles.set_thresholds(floor_n, warn_n)?;
            Ok(changed(if floor {
                format!("Models at or under {n}% left are skipped now.")
            } else {
                format!("The coordinator is warned under {n}% left now.")
            }))
        }
        other => Err(format!("Unknown method “{other}”.")),
    }
}

fn usage(method: &str) -> String {
    let line = match method {
        "role" => "role <role>",
        "set-title" => "set-title <role> <name>",
        "set-prompt" => "set-prompt <role> <text> (\"\" clears it)",
        "set-models" => "set-models <role> [<model> [--effort <level>] [--account <id>]]…",
        "remove-role" => "remove-role <role>",
        "set-floor" => "set-floor <0-100>",
        "set-warn" => "set-warn <0-100>",
        _ => "add-role <name>",
    };
    format!("Usage: {line}")
}

fn find<'a>(roles: &'a Roles, id: &str) -> Result<&'a Role, String> {
    roles.get(id).ok_or_else(|| format!("No role “{id}”. The roles: {}.", roles.ids()))
}

fn find_mut<'a>(roles: &'a mut Roles, id: &str) -> Result<&'a mut Role, String> {
    let ids = roles.ids();
    roles.get_mut(id).ok_or_else(|| format!("No role “{id}”. The roles: {ids}."))
}

/// A threshold as the page takes it: a whole number from 0 to 100, with or
/// without `%`.
fn percent(text: &str) -> Result<u32, String> {
    text.trim()
        .trim_end_matches('%')
        .parse::<u32>()
        .ok()
        .filter(|n| *n <= 100)
        .ok_or_else(|| format!("“{text}” isn't a whole number from 0 to 100."))
}

/// `<model> [--effort <level>] [--account <id>]`, repeated: each option is
/// about the model before it. Every model must be in the catalog (stored by
/// its exact id), every effort one it takes, every account one of its
/// provider's.
fn parse_models(args: &[String], world: &World) -> Result<Vec<Candidate>, String> {
    let mut list: Vec<Candidate> = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            option @ ("--effort" | "--account") => {
                let value = it.next().ok_or_else(|| format!("{option} needs a value."))?;
                let last = list
                    .last_mut()
                    .ok_or_else(|| format!("{option} goes after the model it's for."))?;
                let model = world.model(&last.model).ok_or("unreachable: checked")?;
                if option == "--effort" {
                    if !model.effort_levels.contains(value) {
                        let levels = match model.effort_levels.as_slice() {
                            [] => "none".to_owned(),
                            levels => levels.join(", "),
                        };
                        return Err(format!(
                            "{} takes no effort “{value}”. Its levels: {levels}.",
                            model.display_name
                        ));
                    }
                    last.effort = Some(value.clone());
                } else {
                    let accounts = world.accounts_of(&last.model);
                    if !accounts.is_some_and(|a| a.list.iter().any(|a| a.id == *value)) {
                        let ids = accounts
                            .map(|a| a.list.iter().map(|a| a.id.as_str()).collect::<Vec<_>>())
                            .filter(|ids| !ids.is_empty())
                            .map_or_else(|| "none".to_owned(), |ids| ids.join(", "));
                        return Err(format!(
                            "{} has no account “{value}”. Its accounts: {ids}.",
                            model.display_name
                        ));
                    }
                    last.account = Some(value.clone());
                }
            }
            other if other.starts_with("--") => return Err(format!("Unknown option “{other}”.")),
            model => {
                let found = world.model(model).ok_or_else(|| {
                    format!("No model “{model}” in the catalog (`hal models` lists them).")
                })?;
                let model = models::model_id(found, &world.providers);
                list.push(Candidate { model, effort: None, account: None });
            }
        }
    }
    Ok(list)
}

/// One role whole: its id and name, its models in order with how each
/// stands now, and its prompt.
fn show(role: &Role, roles: &Roles, world: &World) -> String {
    let mut out = format!("{} ({})\nModels, in order:\n", role.title, role.id);
    if role.candidates.is_empty() {
        out.push_str("  none: a thread with this role takes the model it's started with\n");
    }
    for (i, c) in role.candidates.iter().enumerate() {
        let effort = c.effort.as_deref().unwrap_or("default");
        let account = c.account.as_deref().unwrap_or("default");
        let (standing, _) = cli::standing(&world.judge(c), roles.warn);
        writeln!(
            out,
            "  {}. {} ({}), effort {effort}, account {account}: {standing}",
            i + 1,
            c.model,
            world.model_name(&c.model, true)
        )
        .ok();
    }
    match resolve::resolve(role, roles, world) {
        Ok(choice) => writeln!(out, "Now: {}", choice.reason).ok(),
        Err(err) => writeln!(out, "Now: {err}").ok(),
    };
    write!(out, "Prompt:\n{}", role.prompt).ok();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::tests::{OPUS, test_world};

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn call(method: &str, a: &str, roles: &mut Roles) -> Result<String, String> {
        run(method, &args(a), roles, &test_world()).map(|d| d.said)
    }

    #[test]
    fn a_role_is_shown_whole() {
        let mut roles = Roles::default();
        let said = call("role", "builder", &mut roles).unwrap();
        assert!(said.starts_with("Builder (builder)\nModels, in order:\n  none"), "{said}");
        assert!(said.contains("Prompt:\nRole: "), "{said}");
        let err = call("role", "nope", &mut roles).unwrap_err();
        assert!(err.contains("No role “nope”. The roles: coordinator, builder"), "{err}");
    }

    #[test]
    fn titles_prompts_and_roles_change_by_id() {
        let mut roles = Roles::default();
        call("set-title", "builder Implementer", &mut roles).unwrap();
        assert_eq!(roles.get("builder").unwrap().title, "Implementer");
        call("set-prompt", "builder Build it, then stop.", &mut roles).unwrap();
        assert_eq!(roles.get("builder").unwrap().prompt, "Build it, then stop.");
        // An explicit empty text clears it.
        let cleared = ["builder".to_owned(), String::new()];
        run("set-prompt", &cleared, &mut roles, &test_world()).unwrap();
        assert_eq!(roles.get("builder").unwrap().prompt, "");
        let said = call("add-role", "Security reviewer", &mut roles).unwrap();
        assert!(said.contains("security-reviewer"), "{said}");
        call("remove-role", "security-reviewer", &mut roles).unwrap();
        assert!(roles.get("security-reviewer").is_none());
    }

    /// Bad input is refused with the reason, and nothing changes.
    #[test]
    fn bad_input_changes_nothing() {
        let mut roles = Roles::default();
        let before = roles.clone();
        for (method, a, says) in [
            ("set-title", "nope Name", "No role “nope”"),
            ("set-title", "builder", "Usage: set-title"),
            ("set-prompt", "builder", "Usage: set-prompt"),
            ("role", "builder extra", "Usage: role"),
            ("remove-role", "builder extra", "Usage: remove-role"),
            ("remove-role", "", "Usage: remove-role"),
            ("remove-role", "coordinator", "can't be removed"),
            ("remove-role", "nope", "No role"),
            ("add-role", "  !! ", "Usage: add-role"),
            ("set-models", "builder hal.claude:nope", "No model “hal.claude:nope”"),
            ("set-models", "builder --effort high", "goes after the model"),
            ("set-models", &format!("builder {OPUS} --effort ludicrous"), "no effort “ludicrous”"),
            ("set-models", &format!("builder {OPUS} --account nobody"), "no account “nobody”"),
            ("set-models", &format!("builder {OPUS} --fast"), "Unknown option"),
            ("set-floor", "101", "from 0 to 100"),
            ("set-floor", "30", "can't be above the warn level (20%)"),
            ("set-warn", "5", "floor (10%) can't be above"),
            ("set-warn", "", "Usage: set-warn"),
            ("rename", "builder", "Unknown method"),
        ] {
            let err = call(method, a, &mut roles).unwrap_err();
            assert!(err.contains(says), "{method} {a}: {err}");
            assert_eq!(roles, before, "{method} {a} changed something");
        }
    }

    #[test]
    fn models_are_checked_and_stored_by_their_exact_id() {
        let mut roles = Roles::default();
        let a = format!("builder {OPUS} --effort high --account personal hal.codex:gpt-6.3-astra");
        call("set-models", &a, &mut roles).unwrap();
        let list = &roles.get("builder").unwrap().candidates;
        assert_eq!(list.len(), 2);
        assert_eq!(
            (list[0].model.as_str(), list[0].effort.as_deref(), list[0].account.as_deref()),
            (OPUS, Some("high"), Some("personal"))
        );
        assert_eq!((list[1].effort.as_deref(), list[1].account.as_deref()), (None, None));
        let said = call("set-models", "builder", &mut roles).unwrap();
        assert!(said.contains("no models"), "{said}");
        assert!(roles.get("builder").unwrap().candidates.is_empty());
    }

    #[test]
    fn thresholds_take_whole_percents() {
        let mut roles = Roles::default();
        call("set-warn", "40%", &mut roles).unwrap();
        call("set-floor", "15", &mut roles).unwrap();
        assert_eq!((roles.floor, roles.warn), (15, 40));
    }
}
