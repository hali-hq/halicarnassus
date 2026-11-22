//! Calls of the `hal` tool (`mcp__hal__hal`), drawn as what they do rather
//! than as an MCP call with a JSON list: **Tasks · list**, **Thread · send
//! d7faea42**, **Build · hal.layouts**, with the rest of the words after it.
//! Any plugin method is "<Plugin> · <method>".

use hal_sdk::json::Value;

/// The tool's name as Claude Code reports it.
pub const TOOL: &str = "mcp__hal__hal";

/// How a call reads in its row.
#[derive(Debug, PartialEq)]
pub struct HalCall {
    pub icon: &'static str,
    /// "Thread · send d7faea42".
    pub title: String,
    /// The words the title doesn't show: options, a message's text.
    pub detail: String,
}

/// The command's words, from the tool's input (`{"args": [...]}`).
pub fn words(input: &Value) -> Option<Vec<String>> {
    let args = input.get("args")?.as_array()?;
    Some(
        args.iter()
            .map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned))
            .collect(),
    )
}

/// The command's words from the host's one-line summary (`hal call tasks
/// list`), for subagent steps, which carry no input. Quoted words come out
/// split, which only touches the detail.
pub fn words_from_summary(summary: &str) -> Vec<String> {
    let mut words = summary.split_whitespace();
    let first = words.next();
    first
        .filter(|w| *w != "hal")
        .into_iter()
        .chain(words)
        .map(str::to_owned)
        .collect()
}

/// The whole command, as the CLI would take it, for the expanded row.
pub fn command_line(words: &[String]) -> String {
    let quoted = words.iter().map(|w| {
        let plain = !w.is_empty()
            && w.chars()
                .all(|c| c.is_alphanumeric() || "-_./:=@,+%{}".contains(c));
        if plain {
            w.clone()
        } else {
            format!("'{}'", w.replace('\'', "'\\''"))
        }
    });
    std::iter::once("hal".to_owned())
        .chain(quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `thread` subcommands whose first word after them is a thread.
const TAKES_A_THREAD: &[&str] = &[
    "send",
    "show",
    "wait",
    "fork",
    "rename",
    "archive",
    "unarchive",
    "delete",
    "rm",
];

/// Describe `hal <words…>`. `plugin_name` gives a plugin's name from what
/// `call` was given (an id or its last part).
pub fn describe(words: &[String], plugin_name: &dyn Fn(&str) -> Option<String>) -> HalCall {
    let word = |i: usize| words.get(i).map(String::as_str);
    let rest = |i: usize| words.get(i..).unwrap_or_default().join(" ");
    match (word(0), word(1)) {
        (Some("call"), Some(plugin)) => {
            let name = plugin_name(plugin)
                .unwrap_or_else(|| capitalize(plugin.rsplit('.').next().unwrap_or(plugin)));
            let icon = if plugin.ends_with("tasks") {
                "list"
            } else {
                "puzzle"
            };
            match word(2) {
                Some(method) => call(icon, format!("{name} · {method}"), rest(3)),
                None => call(icon, name, String::new()),
            }
        }
        (Some("thread"), Some(sub)) => {
            let sub = match sub {
                "ls" => "list",
                "rm" => "delete",
                sub => sub,
            };
            let icon = match sub {
                "fork" => "fork",
                "archive" => "archive",
                "unarchive" => "unarchive",
                "delete" => "trash",
                _ => "message",
            };
            // The thread it's about, if any: its first word that isn't an option.
            let target = TAKES_A_THREAD
                .contains(&sub)
                .then(|| {
                    words[2..]
                        .iter()
                        .position(|w| !w.starts_with('-'))
                        .map(|i| i + 2)
                })
                .flatten();
            match target {
                Some(at) => {
                    let others: Vec<&str> = words[2..]
                        .iter()
                        .enumerate()
                        .filter(|&(i, w)| i + 2 != at && w != "--")
                        .map(|(_, w)| w.as_str())
                        .collect();
                    call(
                        icon,
                        format!("Thread · {sub} {}", short_id(&words[at])),
                        others.join(" "),
                    )
                }
                None => call(icon, format!("Thread · {sub}"), rest(2)),
            }
        }
        (Some(command), target) => {
            let (title, icon) = command_title(command);
            match target.filter(|t| !t.starts_with('-')) {
                Some(target) => call(icon, format!("{title} · {target}"), rest(2)),
                None => call(icon, title, rest(1)),
            }
        }
        (None, _) => call("tool", "Halicarnassus".to_owned(), String::new()),
    }
}

/// [`describe`], naming plugins as the app does (the first match, like
/// `hal call` itself picks one).
pub fn describe_in_app(words: &[String]) -> HalCall {
    describe(words, &|given| {
        hal_sdk::host::plugins()
            .into_iter()
            .find(|p| p.id == given || p.id.rsplit('.').next() == Some(given))
            .map(|p| p.name)
    })
}

fn call(icon: &'static str, title: String, detail: String) -> HalCall {
    HalCall {
        icon,
        title: one_line(&title, TITLE_MAX),
        detail: one_line(&detail, DETAIL_MAX),
    }
}

/// Characters a row shows of its title and of its detail: words are any text
/// (a whole message, for `thread send`), and the row has one line.
const TITLE_MAX: usize = 80;
const DETAIL_MAX: usize = 200;

/// `text` on one line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let mut line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if let Some((cut, _)) = line.char_indices().nth(max) {
        line.truncate(cut);
        line.push('…');
    }
    line
}

/// A command's name in a row, and its icon.
fn command_title(command: &str) -> (String, &'static str) {
    let (title, icon) = match command {
        "thread" => ("Thread", "message"),
        "call" => ("Call", "puzzle"),
        "build" => ("Build", "code"),
        "status" => ("Status", "puzzle"),
        "panels" => ("Panels", "layout"),
        "layout" => ("Layout", "layout"),
        "open" => ("Open", "layout"),
        "views" => ("Views", "columns"),
        "new" => ("New plugin", "plus"),
        "customize" => ("Customize", "pencil"),
        "merge" => ("Merge", "fork"),
        "reset" => ("Reset", "refresh"),
        "restart" => ("Restart", "refresh"),
        "whoami" => ("Who am I", "help"),
        "help" | "--help" | "-h" => ("Help", "help"),
        "commands" => ("Commands", "command"),
        "run" => ("Run", "command"),
        "screenshot" => ("Screenshot", "file"),
        "ui" => ("UI", "search"),
        "click" | "keys" | "input" | "focus" | "mouse" | "modifiers" => ("", "command"),
        "grant" | "revoke" => ("", "shield"),
        "processes" => ("Processes", "terminal"),
        _ => ("", "tool"),
    };
    let title = if title.is_empty() {
        capitalize(command)
    } else {
        title.to_owned()
    };
    (title, icon)
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// A thread's full id cut to the 8 characters `thread list` shows.
fn short_id(id: &str) -> &str {
    let bare = id.strip_prefix("thread:").unwrap_or(id);
    let full = bare.len() == 36 && bare.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if full {
        bare.get(..8).unwrap_or(bare)
    } else {
        id
    }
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

    fn row(words: &str) -> (String, String, &'static str) {
        let call = describe(&w(words), &names);
        (call.title, call.detail, call.icon)
    }

    #[test]
    fn plugin_methods_read_as_plugin_and_method() {
        assert_eq!(
            row("call tasks list --sort size"),
            ("Tasks · list".into(), "--sort size".into(), "list")
        );
        assert_eq!(
            row("call halicarnassus.tasks show T-1"),
            ("Tasks · show".into(), "T-1".into(), "list")
        );
        assert_eq!(
            row("call me.clock now"),
            ("Clock · now".into(), String::new(), "puzzle")
        );
        assert_eq!(row("call tasks").0, "Tasks");
    }

    #[test]
    fn thread_commands_name_their_thread() {
        let full = "d7faea42-0000-4000-8000-000000000000";
        assert_eq!(
            row(&format!("thread send {full} --queue all done")),
            (
                "Thread · send d7faea42".into(),
                "--queue all done".into(),
                "message"
            )
        );
        assert_eq!(
            row("thread send --queue d7fa -- --x").0,
            "Thread · send d7fa"
        );
        assert_eq!(row("thread send --queue d7fa -- --x").1, "--queue --x");
        assert_eq!(row("thread rm ab12").0, "Thread · delete ab12");
        assert_eq!(
            row("thread ls"),
            ("Thread · list".into(), String::new(), "message")
        );
        assert_eq!(row("thread new --title W go").0, "Thread · new");
        assert_eq!(row("thread new --title W go").1, "--title W go");
        assert_eq!(row("thread fork ab12").2, "fork");
    }

    #[test]
    fn other_commands_read_as_command_and_target() {
        assert_eq!(
            row("build hal.layouts"),
            ("Build · hal.layouts".into(), String::new(), "code")
        );
        assert_eq!(
            row("open file:/a.rs --beside"),
            ("Open · file:/a.rs".into(), "--beside".into(), "layout")
        );
        assert_eq!(row("whoami").0, "Who am I");
        assert_eq!(row("ui --text").0, "UI");
        assert_eq!(row("ui --text").1, "--text");
        assert_eq!(
            row("mouse click 10 20"),
            ("Mouse · click".into(), "10 20".into(), "command")
        );
        assert_eq!(describe(&[], &names).title, "Halicarnassus");
    }

    #[test]
    fn rows_stay_on_one_short_line() {
        let long = "word ".repeat(100);
        let words = vec![
            "thread".into(),
            "send".into(),
            "ab".into(),
            format!("first\nsecond {long}"),
        ];
        let call = describe(&words, &names);
        assert!(call.detail.starts_with("first second word"));
        assert_eq!(call.detail.chars().count(), DETAIL_MAX + 1);
        assert!(call.detail.ends_with('…'));
        let call = describe(&["build".into(), "x".repeat(500)], &names);
        assert_eq!(call.title.chars().count(), TITLE_MAX + 1);
    }

    #[test]
    fn reads_the_input_and_the_summary() {
        let input = Value::parse(r#"{"args": ["call", "tasks", "list", 3]}"#).unwrap();
        assert_eq!(words(&input).unwrap(), w("call tasks list 3"));
        assert_eq!(words(&Value::parse(r#"{"args": "x"}"#).unwrap()), None);
        assert_eq!(words_from_summary("hal thread list"), w("thread list"));
        assert_eq!(command_line(&w("thread send ab")), "hal thread send ab");
        assert_eq!(
            command_line(&["keys".into(), "it's".into()]),
            "hal keys 'it'\\''s'"
        );
    }
}
