//! Calls of the `hal` tool (`mcp__hal__hal`), drawn as what they do rather
//! than as an MCP call with a JSON list: **Halicarnassus · Tasks · list**,
//! **Halicarnassus · Thread · send d7faea42**, **Halicarnassus · Build ·
//! hal.layouts**, with the rest of the words after it. Any plugin method is
//! "Halicarnassus · <Plugin> · <method>". Every row has the app icon and the
//! app's name first, so it reads as the app's own command, not a built-in tool.
//!
//! One implementation for every app that draws these rows: the Mac's
//! conversation plugin (as `hal_sdk::hal_call`) and the phone apps' core.
//! Each reads the words out of the tool's input with its own JSON parser and
//! says how to name a plugin; the rest is here.

/// The tool's name as Claude Code reports it.
pub const TOOL: &str = "mcp__hal__hal";

/// What every call's title starts with.
pub const APP: &str = "Halicarnassus";

/// How a call reads in its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HalCall {
    /// "Halicarnassus · Thread · send d7faea42".
    pub title: String,
    /// The words the title doesn't show: options, a message's text.
    pub detail: String,
}

/// The command's words from the host's one-line summary (`hal call tasks
/// list`), for calls whose input isn't there (subagent steps) or won't parse
/// (cut short). Quoted words come out split, which only touches the detail.
pub fn words_from_summary(summary: &str) -> Vec<String> {
    let mut words = summary.split_whitespace();
    let first = words.next();
    first.filter(|w| *w != "hal").into_iter().chain(words).map(str::to_owned).collect()
}

/// The whole command, as the CLI would take it, for the expanded row.
pub fn command_line(words: &[String]) -> String {
    let quoted = words.iter().map(|w| {
        let plain =
            !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "-_./:=@,+%{}".contains(c));
        if plain { w.clone() } else { format!("'{}'", w.replace('\'', "'\\''")) }
    });
    std::iter::once("hal".to_owned()).chain(quoted).collect::<Vec<_>>().join(" ")
}

/// `thread` subcommands whose first word after them is a thread.
const TAKES_A_THREAD: &[&str] =
    &["send", "show", "wait", "fork", "rename", "archive", "unarchive", "delete", "rm"];

/// Describe `hal <words…>`. `plugin_name` gives a plugin's name from what
/// `call` was given (an id or its last part); without one, the id's last
/// part, capitalized, stands in.
pub fn describe(words: &[String], plugin_name: &dyn Fn(&str) -> Option<String>) -> HalCall {
    let word = |i: usize| words.get(i).map(String::as_str);
    let rest = |i: usize| words.get(i..).unwrap_or_default().join(" ");
    match (word(0), word(1)) {
        (Some("call"), Some(plugin)) => {
            let name = plugin_name(plugin)
                .unwrap_or_else(|| capitalize(plugin.rsplit('.').next().unwrap_or(plugin)));
            match word(2) {
                Some(method) => call(&format!("{name} · {method}"), &rest(3)),
                None => call(&name, ""),
            }
        }
        (Some("thread"), Some(sub)) => {
            let sub = match sub {
                "ls" => "list",
                "rm" => "delete",
                sub => sub,
            };
            // The thread it's about, if any: its first word that isn't an option.
            let target = TAKES_A_THREAD
                .contains(&sub)
                .then(|| words[2..].iter().position(|w| !w.starts_with('-')).map(|i| i + 2))
                .flatten();
            match target {
                Some(at) => {
                    let others: Vec<&str> = words[2..]
                        .iter()
                        .enumerate()
                        .filter(|&(i, w)| i + 2 != at && w != "--")
                        .map(|(_, w)| w.as_str())
                        .collect();
                    call(&format!("Thread · {sub} {}", short_id(&words[at])), &others.join(" "))
                }
                None => call(&format!("Thread · {sub}"), &rest(2)),
            }
        }
        (Some(command), target) => {
            let title = command_title(command);
            match target.filter(|t| !t.starts_with('-')) {
                Some(target) => call(&format!("{title} · {target}"), &rest(2)),
                None => call(&title, &rest(1)),
            }
        }
        (None, _) => HalCall { title: APP.to_owned(), detail: String::new() },
    }
}

/// Whether `hal call <given>` means the plugin `id`: `given` is its id or
/// the id's last part ("tasks" for "halicarnassus.tasks"). `hal call` takes
/// the first plugin that matches; `describe`'s callers do the same.
pub fn plugin_matches(id: &str, given: &str) -> bool {
    id == given || id.rsplit('.').next() == Some(given)
}

/// A row titled "Halicarnassus · `title`".
fn call(title: &str, detail: &str) -> HalCall {
    HalCall {
        title: format!("{APP} · {}", one_line(title, TITLE_MAX)),
        detail: one_line(detail, DETAIL_MAX),
    }
}

/// Characters a row shows of its title: words are any text, and the row has
/// one line.
pub const TITLE_MAX: usize = 80;
/// Characters a row shows of its detail (a whole message, for `thread send`).
pub const DETAIL_MAX: usize = 200;

/// `text` on one line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let mut line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = line.char_indices().nth(max) {
        line.truncate(cut);
        line.push('…');
    }
    line
}

/// A command's name in a row: the command, capitalized, but for a few.
fn command_title(command: &str) -> String {
    let title = match command {
        "new" => "New plugin",
        "whoami" => "Who am I",
        "help" | "--help" | "-h" => "Help",
        "ui" => "UI",
        _ => return capitalize(command),
    };
    title.to_owned()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A thread's full id cut to the 8 characters `thread list` shows.
pub fn short_id(id: &str) -> &str {
    let bare = id.strip_prefix("thread:").unwrap_or(id);
    let full = bare.len() == 36 && bare.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if full { bare.get(..8).unwrap_or(bare) } else { id }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(words: &str) -> Vec<String> {
        words.split(' ').map(str::to_owned).collect()
    }

    fn names(plugin: &str) -> Option<String> {
        (plugin == "tasks" || plugin == "halicarnassus.tasks").then(|| "Tasks".to_owned())
    }

    /// The row's title after the app's name, which every one starts with,
    /// and its detail.
    fn row(words: &str) -> (String, String) {
        let call = describe(&w(words), &names);
        let title = call.title.strip_prefix("Halicarnassus · ").expect("the app's name first");
        (title.to_owned(), call.detail)
    }

    #[test]
    fn plugins_match_by_id_or_its_last_part() {
        assert!(plugin_matches("halicarnassus.tasks", "tasks"));
        assert!(plugin_matches("halicarnassus.tasks", "halicarnassus.tasks"));
        assert!(plugin_matches("tasks", "tasks"));
        assert!(!plugin_matches("halicarnassus.tasks", "halicarnassus"));
        assert!(!plugin_matches("halicarnassus.tasks", "task"));
    }

    #[test]
    fn every_row_names_the_app() {
        assert_eq!(describe(&w("help"), &names).title, "Halicarnassus · Help");
        assert_eq!(describe(&w("log -n 200"), &names).title, "Halicarnassus · Log");
        assert_eq!(describe(&w("call tasks list"), &names).title, "Halicarnassus · Tasks · list");
        assert_eq!(describe(&[], &names).title, "Halicarnassus");
    }

    #[test]
    fn plugin_methods_read_as_plugin_and_method() {
        assert_eq!(
            row("call tasks list --sort size"),
            ("Tasks · list".into(), "--sort size".into())
        );
        assert_eq!(row("call halicarnassus.tasks show T-1"), ("Tasks · show".into(), "T-1".into()));
        assert_eq!(row("call me.clock now"), ("Clock · now".into(), String::new()));
        assert_eq!(row("call tasks").0, "Tasks");
    }

    #[test]
    fn thread_commands_name_their_thread() {
        let full = "d7faea42-0000-4000-8000-000000000000";
        assert_eq!(
            row(&format!("thread send {full} --queue all done")),
            ("Thread · send d7faea42".into(), "--queue all done".into())
        );
        assert_eq!(row("thread send --queue d7fa -- --x").0, "Thread · send d7fa");
        assert_eq!(row("thread send --queue d7fa -- --x").1, "--queue --x");
        assert_eq!(row("thread rm ab12").0, "Thread · delete ab12");
        assert_eq!(row("thread ls"), ("Thread · list".into(), String::new()));
        assert_eq!(row("thread new --title W go").0, "Thread · new");
        assert_eq!(row("thread new --title W go").1, "--title W go");
    }

    #[test]
    fn other_commands_read_as_command_and_target() {
        assert_eq!(row("build hal.layouts"), ("Build · hal.layouts".into(), String::new()));
        assert_eq!(
            row("open file:/a.rs --beside"),
            ("Open · file:/a.rs".into(), "--beside".into())
        );
        assert_eq!(row("whoami").0, "Who am I");
        assert_eq!(row("new my-panel").0, "New plugin · my-panel");
        assert_eq!(row("ui --text"), ("UI".into(), "--text".into()));
        assert_eq!(row("log -n 200"), ("Log".into(), "-n 200".into()));
        assert_eq!(row("mouse click 10 20"), ("Mouse · click".into(), "10 20".into()));
    }

    #[test]
    fn rows_stay_on_one_short_line() {
        let long = "word ".repeat(100);
        let words =
            vec!["thread".into(), "send".into(), "ab".into(), format!("first\nsecond {long}")];
        let call = describe(&words, &names);
        assert!(call.detail.starts_with("first second word"));
        assert_eq!(call.detail.chars().count(), DETAIL_MAX + 1);
        assert!(call.detail.ends_with('…'));
        let call = describe(&["build".into(), "x".repeat(500)], &names);
        assert_eq!(call.title.chars().count(), "Halicarnassus · ".chars().count() + TITLE_MAX + 1);
    }

    #[test]
    fn reads_the_summary_and_writes_the_command_line() {
        assert_eq!(words_from_summary("hal thread list"), w("thread list"));
        assert_eq!(command_line(&w("thread send ab")), "hal thread send ab");
        assert_eq!(command_line(&["keys".into(), "it's".into()]), "hal keys 'it'\\''s'");
    }
}
