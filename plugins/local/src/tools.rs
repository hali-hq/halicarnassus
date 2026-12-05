//! The model's tools: few and typed, so a small model picks the right one.
//!
//! Each call is read ([`Call::parse`]), resolved against the app (projects,
//! thread ids: [`Job`]), shown in the transcript under the name the app
//! already draws well ([`Job::display`]: `Read`, `Grep`, the `hal` tool, a
//! `hal call tasks` command line), then run. Reads run at once; actions
//! (filing a task, messaging a thread) ask the user first, as permission
//! cards. There's no editing and no shell: those need Claude (`escalate`).

use hal_sdk::json::Value;

use crate::json::{count, object, string};

/// A tool call as the model made it.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Hal {
        args: Vec<String>,
    },
    ReadFile {
        path: String,
        offset: u64,
    },
    Search {
        query: String,
        path: Option<String>,
    },
    ReadThread {
        id: String,
        last: u32,
    },
    Tasks {
        project: Option<String>,
        id: Option<String>,
    },
    /// `files`: paths to attach to its first comment (`--file`).
    CreateTask {
        project: Option<String>,
        title: String,
        description: String,
        files: Vec<String>,
    },
    SendToThread {
        id: String,
        text: String,
    },
    Escalate {
        reason: String,
    },
}

pub const ESCALATE: &str = "escalate";

impl Call {
    /// Read a call; the error goes back to the model.
    pub fn parse(name: &str, arguments: &str) -> Result<Call, String> {
        let args = if arguments.trim().is_empty() {
            Value::Object(Default::default())
        } else {
            Value::parse(arguments)
                .ok_or_else(|| format!("The arguments to {name} weren't valid JSON."))?
        };
        let text = |key: &str| {
            args.get(key).and_then(|v| match v {
                Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
        };
        let need = |key: &str| text(key).ok_or_else(|| format!("{name} needs `{key}`."));
        // A list of strings, or one string (a small model may send either).
        let list = |key: &str| -> Vec<String> {
            match args.get(key) {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect(),
                _ => text(key).into_iter().collect(),
            }
        };
        let number = |key: &str| {
            args.get(key).and_then(|v| match v {
                Value::Number(n) => Some(*n),
                Value::String(s) => s.trim().parse().ok(),
                _ => None,
            })
        };
        Ok(match name {
            "hal" => {
                let words = args
                    .get("args")
                    .and_then(Value::as_array)
                    .ok_or("hal needs an args array of command words.")?;
                let args = words
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("hal needs string arguments.")?;
                if args.first().is_none_or(|s| s.trim().is_empty()) {
                    return Err("hal needs a command.".into());
                }
                Call::Hal { args }
            }
            "read_file" => {
                Call::ReadFile { path: need("path")?, offset: number("offset").map_or(0, count) }
            }
            "search" => Call::Search { query: need("query")?, path: text("path") },
            "read_thread" => Call::ReadThread {
                id: need("id")?,
                last: number("last")
                    .map_or(6, |n| u32::try_from(count(n.clamp(1., 40.))).unwrap_or(40)),
            },
            "tasks" => Call::Tasks { project: text("project"), id: text("id") },
            "create_task" => Call::CreateTask {
                project: text("project"),
                title: need("title")?,
                description: text("description").unwrap_or_default(),
                files: list("files"),
            },
            "send_to_thread" => Call::SendToThread { id: need("id")?, text: need("text")? },
            ESCALATE => Call::Escalate {
                reason: text("reason").unwrap_or_else(|| "It needs a bigger model.".into()),
            },
            _ => return Err(format!("There's no tool called {name}.")),
        })
    }
}

/// A call resolved against the app: what will run.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Hal {
        args: Vec<String>,
    },
    /// A file or folder (absolute), from line `offset`.
    Read {
        path: String,
        offset: u64,
    },
    /// Text in files under `dir`.
    Search {
        query: String,
        dir: String,
    },
    ReadThread {
        id: String,
        last: u32,
    },
    /// `hal call tasks list`, or `show <id>`, in `dir`.
    Tasks {
        dir: String,
        id: Option<String>,
    },
    CreateTask {
        dir: String,
        title: String,
        description: String,
        /// Absolute paths, attached with `--file`.
        files: Vec<String>,
    },
    Send {
        thread: String,
        text: String,
    },
    Escalate {
        reason: String,
    },
}

/// Plugin methods (`hal call <plugin> <method>`) that only read, by plugin
/// (its short and full id): the GitHub PR plugin's issue reads. Its issue
/// writes, and `open` (a pane), ask.
const READ_METHODS: &[(&[&str], &[&str])] = &[(
    &["github-pr", "hal.github-pr"],
    &["help", "issue-list", "issue-ready", "issue-show", "issue-result", "issue-check"],
)];

/// Whether `hal <args…>` only reads.
fn hal_reads(args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["help" | "status" | "whoami" | "panels" | "commands" | "views" | "processes", ..] => true,
        ["call", _plugin] | ["call", _plugin, "help", ..] => true,
        ["call", plugin, method, ..] => READ_METHODS
            .iter()
            .any(|(ids, methods)| ids.contains(plugin) && methods.contains(method)),
        _ => false,
    }
}

impl Job {
    /// Changes something: the user allows it first.
    pub fn acts(&self) -> bool {
        match self {
            Job::Hal { args } => !hal_reads(args),
            Job::CreateTask { .. } | Job::Send { .. } => true,
            _ => false,
        }
    }

    /// The command line of a `hal call tasks` job: `cli` and its arguments.
    pub fn tasks_args(&self) -> Option<Vec<String>> {
        let words: Vec<&str> = match self {
            Job::Tasks { id: None, .. } => vec!["call", "tasks", "list"],
            Job::Tasks { id: Some(id), .. } => vec!["call", "tasks", "show", id],
            Job::CreateTask { title, description, files, .. } => {
                let mut words = vec!["call", "tasks", "create", title];
                if !description.is_empty() {
                    words.extend(["--description", description]);
                }
                for file in files {
                    words.extend(["--file", file]);
                }
                words
            }
            _ => return None,
        };
        Some(words.into_iter().map(str::to_owned).collect())
    }

    /// How the transcript shows it: a tool name the app knows and its input.
    /// Tasks show as the shell command they amount to (`cd <dir> && hal call
    /// tasks …`), which the mini-agent's cards already describe.
    pub fn display(&self) -> (String, Value) {
        let hal = |args: Vec<String>| {
            let args = args.iter().map(|a| string(a)).collect();
            ("mcp__hal__hal".to_owned(), object([("args", Value::Array(args))]))
        };
        match self {
            Job::Hal { args } => hal(args.clone()),
            Job::Read { path, .. } => ("Read".into(), object([("file_path", string(path))])),
            Job::Search { query, dir } => {
                ("Grep".into(), object([("pattern", string(query)), ("path", string(dir))]))
            }
            Job::ReadThread { id, last } => hal(vec![
                "thread".into(),
                "show".into(),
                id.clone(),
                "--last".into(),
                last.to_string(),
            ]),
            Job::Tasks { dir, .. } | Job::CreateTask { dir, .. } => {
                let words = self.tasks_args().unwrap_or_default();
                let words: Vec<String> = words.iter().map(|w| shell_word(w)).collect();
                let command = format!("cd {} && hal {}", shell_word(dir), words.join(" "));
                ("Bash".into(), object([("command", string(&command))]))
            }
            Job::Send { thread, text } => {
                hal(vec!["thread".into(), "send".into(), thread.clone(), text.clone()])
            }
            Job::Escalate { reason } => (ESCALATE.into(), object([("reason", string(reason))])),
        }
    }
}

/// `word` as the shell would need it: as is when it's plain, else in single quotes.
fn shell_word(word: &str) -> String {
    let plain =
        !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || "-_./:=@,+%".contains(c));
    if plain { word.to_owned() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// The tools, as the request's `tools`.
pub fn definitions() -> Value {
    let s = || object([("type", string("string"))]);
    let strings = || object([("type", string("array")), ("items", s())]);
    let n = || object([("type", string("integer"))]);
    let tool = |name: &str, description: &str, props: Vec<(&str, Value)>, required: &[&str]| {
        let props = Value::Object(props.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
        let required = required.iter().map(|r| string(r)).collect();
        object([
            ("type", string("function")),
            (
                "function",
                object([
                    ("name", string(name)),
                    ("description", string(description)),
                    (
                        "parameters",
                        object([
                            ("type", string("object")),
                            ("properties", props),
                            ("required", Value::Array(required)),
                        ]),
                    ),
                ]),
            ),
        ])
    };
    Value::Array(vec![
        tool(
            "hal",
            "Run a Hal app command. Pass each argument as a separate word.",
            vec![("args", strings())],
            &["args"],
        ),
        tool(
            "read_file",
            "Read a file (numbered lines), or list a folder. Paths may be relative to your folder.",
            vec![("path", s()), ("offset", n())],
            &["path"],
        ),
        tool(
            "search",
            "Find text in files under a folder (default: your folder).",
            vec![("query", s()), ("path", s())],
            &["query"],
        ),
        tool(
            "read_thread",
            "Read a thread's latest transcript entries.",
            vec![("id", s()), ("last", n())],
            &["id"],
        ),
        tool(
            "tasks",
            "List a project's open tasks, or show one task by id.",
            vec![("project", s()), ("id", s())],
            &["project"],
        ),
        tool(
            "create_task",
            "File a task in a project's tracker (the user approves first). `files`: paths to \
             attach to it (screenshots, logs).",
            vec![("project", s()), ("title", s()), ("description", s()), ("files", strings())],
            &["project", "title"],
        ),
        tool(
            "send_to_thread",
            "Send a message to a thread (the user approves first).",
            vec![("id", s()), ("text", s())],
            &["id", "text"],
        ),
        tool(
            ESCALATE,
            "Hand the request to Claude, a bigger model, when it needs real work or you can't \
             answer confidently.",
            vec![("reason", s())],
            &["reason"],
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_reads_run_at_once_and_writes_ask() {
        let hal = |words: &str| Job::Hal { args: words.split(' ').map(str::to_owned).collect() };
        for read in [
            "call github-pr issue-list --ready",
            "call hal.github-pr issue-ready",
            "call github-pr issue-show 12",
            "call github-pr issue-result fix-k3f9",
            "call github-pr help",
            "call github-pr",
            "whoami",
        ] {
            assert!(!hal(read).acts(), "{read}");
        }
        for act in [
            "call github-pr issue-create Thing --op a-1",
            "call github-pr issue-claim 3 --op a-2",
            "call github-pr issue-close 3 done --op a-3",
            "call github-pr open 12",
            "call someone issue-list",
            "thread send x hi",
        ] {
            assert!(hal(act).acts(), "{act}");
        }
    }

    #[test]
    fn calls_read_their_arguments() {
        assert_eq!(
            Call::parse("read_file", r#"{"path":"README.md","offset":"20"}"#),
            Ok(Call::ReadFile { path: "README.md".into(), offset: 20 })
        );
        assert_eq!(
            Call::parse("read_thread", r#"{"id":"ab12","last":500}"#),
            Ok(Call::ReadThread { id: "ab12".into(), last: 40 })
        );
        assert_eq!(
            Call::parse("create_task", r#"{"project":" ","title":"T"}"#),
            Ok(Call::CreateTask {
                project: None,
                title: "T".into(),
                description: String::new(),
                files: Vec::new()
            })
        );
        assert_eq!(
            Call::parse("create_task", r#"{"project":"app","title":"T","files":["/a.png"," "]}"#),
            Ok(Call::CreateTask {
                project: Some("app".into()),
                title: "T".into(),
                description: String::new(),
                files: vec!["/a.png".into()]
            })
        );
        let one = Call::parse("create_task", r#"{"title":"T","files":"/a.png"}"#);
        assert!(matches!(one, Ok(Call::CreateTask { files, .. }) if files == ["/a.png"]));
        assert!(Call::parse("send_to_thread", r#"{"id":"x"}"#).unwrap_err().contains("`text`"));
        assert!(Call::parse("rm", "{}").is_err());
        assert!(Call::parse("read_file", "{nope").is_err());
    }

    #[test]
    fn jobs_show_as_tools_the_app_knows() {
        let job = Job::CreateTask {
            dir: "/p/my app".into(),
            title: "Fix it".into(),
            description: "It's broken".into(),
            files: Vec::new(),
        };
        let (name, input) = job.display();
        assert_eq!(name, "Bash");
        assert_eq!(
            input.get("command").and_then(Value::as_str),
            Some(
                "cd '/p/my app' && hal call tasks create 'Fix it' --description 'It'\\''s broken'"
            )
        );
        assert!(job.acts());
        let with_files = Job::CreateTask {
            dir: "/p".into(),
            title: "Shot".into(),
            description: String::new(),
            files: vec!["/tmp/Screen Shot.png".into()],
        };
        assert_eq!(
            with_files.display().1.get("command").and_then(Value::as_str),
            Some("cd /p && hal call tasks create Shot --file '/tmp/Screen Shot.png'")
        );
        let send = Job::Send { thread: "t1".into(), text: "hi".into() };
        assert_eq!(send.display().0, "mcp__hal__hal");
        assert!(!Job::Read { path: "/a".into(), offset: 0 }.acts());
    }

    #[test]
    fn every_tool_parses_from_its_definition() {
        let defs = definitions();
        let names: Vec<&str> = defs
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("function")?.get("name")?.as_str())
            .collect();
        assert_eq!(names.len(), 8);
        for name in names {
            // Unknown names fail; known ones fail only for missing fields.
            if let Err(err) = Call::parse(name, "{}") {
                assert!(err.contains("needs"), "{name}: {err}");
            }
        }
    }
}
