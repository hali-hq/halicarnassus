//! `hal secret ask|get`: an agent asks the user for a secret, then reads it
//! in its shell (see [`crate::secrets`]).

use std::path::Path;

use gpui::AsyncApp;

use super::cli::{HELP, Reply, fail, ok, usage};

/// What the `hal` tool says to `hal secret get`: its result would go
/// straight to the model.
pub const TOOL_REFUSAL: &str = "`hal secret get` works only in a shell, inside $(…) or with a \
                                redirect: the hal tool's result goes into the conversation.";

/// Whether `args` are `secret get …`.
pub fn is_get(args: &[String]) -> bool {
    matches!(args, [secret, get, ..] if secret == "secret" && get == "get")
}

/// `hal secret ask`'s words after `ask`.
#[derive(Debug, PartialEq, Eq)]
struct Ask {
    name: String,
    why: String,
    replace: bool,
}

fn parse_ask(args: &[String]) -> Result<Ask, String> {
    let (mut name, mut why, mut replace, mut in_why) = (None, Vec::new(), false, false);
    for arg in args {
        match arg.as_str() {
            "--replace" => (replace, in_why) = (true, false),
            "--why" => in_why = true,
            _ if in_why => why.push(arg.as_str()),
            _ if name.is_none() => name = Some(arg.clone()),
            _ => return Err(format!("Unexpected `{arg}`: put the reason after --why.")),
        }
    }
    let name = name.ok_or("Name the secret: `hal secret ask NAME --why …`.")?;
    if !crate::secrets::valid_name(&name) {
        return Err(format!(
            "`{name}` isn't a secret name: letters, digits, `_`, `-` and `.` only."
        ));
    }
    let why = why.join(" ").trim().to_owned();
    if why.is_empty() {
        return Err("Say why you need it: `--why <reason>`.".to_owned());
    }
    Ok(Ask { name, why, replace })
}

pub(super) async fn run(
    args: &[String],
    cwd: &Path,
    thread: Option<&str>,
    cx: &mut AsyncApp,
) -> Reply {
    let help = || usage(HELP, "hal secret").unwrap_or_default();
    match args.split_first() {
        Some((ask, rest)) if ask == "ask" => {
            let ask = match parse_ask(rest) {
                Ok(ask) => ask,
                Err(why) => return fail(format!("{why}\n\n{}", help())),
            };
            let Some(thread) = thread else {
                return fail("Only a thread's agent can ask: no calling thread (HAL_THREAD).");
            };
            match crate::secrets::ask(thread, &ask.name, &ask.why, ask.replace, cwd, cx).await {
                Ok(said) => ok(said),
                Err(why) => fail(why),
            }
        }
        Some((get, [name])) if get == "get" => {
            // Exactly the value: no newline after it (`hal` prints it as is).
            match crate::secrets::get(thread, name, cwd, cx).await {
                Ok(value) => ok(value),
                Err(why) => fail(why),
            }
        }
        _ => fail(help()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|&w| w.to_owned()).collect()
    }

    #[test]
    fn ask_takes_a_name_a_reason_and_replace() {
        assert_eq!(
            parse_ask(&words(&["API_TOKEN", "--why", "the", "deploy", "needs", "it"])),
            Ok(Ask { name: "API_TOKEN".into(), why: "the deploy needs it".into(), replace: false })
        );
        let ask = parse_ask(&words(&["--replace", "K", "--why", "rotated"])).unwrap();
        assert!(ask.replace);
        assert_eq!(ask.name, "K");
        assert!(parse_ask(&words(&["K"])).is_err(), "a reason is needed");
        assert!(parse_ask(&words(&["--why", "x"])).is_err(), "a name is needed");
        assert!(parse_ask(&words(&["A", "B", "--why", "x"])).is_err());
        assert!(parse_ask(&words(&["a b", "--why", "x"])).is_err(), "names are words");
    }

    #[test]
    fn only_get_is_refused_to_the_tool() {
        assert!(is_get(&words(&["secret", "get", "K"])));
        assert!(!is_get(&words(&["secret", "ask", "K"])));
        assert!(!is_get(&words(&["thread", "get"])));
    }
}
