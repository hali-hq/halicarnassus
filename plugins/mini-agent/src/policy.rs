//! What the mini-agent may do without asking.
//!
//! Its threads run in Claude Code's ask mode, with an `ask` rule on every
//! `hal` command, so each tool call that isn't a plain file read stops at a
//! permission prompt. The plugin answers the ones that only read ([`reads`])
//! itself, and shows the rest to the user as an action card. Claude Code's
//! rules can't tell `hal thread list` from `hal thread send` (one tool), so
//! the line between reading and acting is drawn here. Anything not known to
//! read is treated as acting: a missing entry costs a card, not a surprise.

use hal_sdk::json::Value;

/// The `hal` tool, as Claude Code names it.
pub const HAL_TOOL: &str = "mcp__hal__hal";

/// Tools that never change anything. Not `Skill`: allowing one also allows
/// the tools its frontmatter lists, which is the user's call.
const READ_TOOLS: &[&str] =
    &["Read", "Grep", "Glob", "LS", "NotebookRead", "ToolSearch", "TodoWrite"];

/// `hal` commands that only read, by their first word.
const READ_COMMANDS: &[&str] = &["whoami", "status", "panels", "commands", "processes", "views"];

/// Plugin methods (`hal call <plugin> <method>`) known to only read, by
/// plugin (its short and full id). Any plugin's `help` reads too; other
/// methods ask, whatever their names say (`preview show` opens a window).
/// Not the tasks plugin's `status`: it sets an issue's. The GitHub PR
/// plugin's issue reads (`issue-result` only reads an operation, or GitHub
/// to settle one), not its writes or `open` (which opens a pane).
const READ_METHODS: &[(&[&str], &[&str])] = &[
    (&["tasks", "halicarnassus.tasks"], &["help", "list", "ls", "show"]),
    (
        &["github-pr", "hal.github-pr"],
        &["help", "issue-list", "issue-ready", "issue-show", "issue-result", "issue-check"],
    ),
];

/// Whether tool `name` with `input` (its JSON) only reads. `cli` is the
/// `hal` CLI's full path: in the shell, only it (or a bare `hal`) counts.
pub fn reads(name: &str, input: &str, cli: &str) -> bool {
    if READ_TOOLS.contains(&name) {
        return true;
    }
    let input = Value::parse(input);
    let field = |key: &str| input.as_ref().and_then(|v| v.get(key));
    match name {
        HAL_TOOL => hal_args(field("args")).is_some_and(|args| hal_reads(&args)),
        "Bash" => field("command").and_then(Value::as_str).is_some_and(|c| bash_reads(c, cli)),
        _ => false,
    }
}

/// The `hal` tool's arguments, if they're a list of strings.
pub fn hal_args(args: Option<&Value>) -> Option<Vec<String>> {
    args?.as_array()?.iter().map(|a| a.as_str().map(str::to_owned)).collect()
}

/// Whether `hal <args…>` only reads.
pub fn hal_reads(args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [first, ..] if READ_COMMANDS.contains(first) => true,
        // `--disk` writes logs to a file (and asks the user first anyway).
        ["log", rest @ ..] => !rest.contains(&"--disk"),
        // Clicking or dismissing one acts.
        ["notifications"] => true,
        ["thread", "list" | "ls" | "show", ..] => true,
        ["browser", "list" | "read", ..] => true,
        ["call", _plugin] | ["call", _plugin, "help", ..] => true,
        ["call", plugin, method, ..] => READ_METHODS
            .iter()
            .any(|(ids, methods)| ids.contains(plugin) && methods.contains(method)),
        _ => false,
    }
}

/// Whether a shell command only reads: `hal …` that [`hal_reads`] (the CLI
/// at `cli`, or a bare `hal`), maybe after `cd <folder> &&` (how the
/// mini-agent, which has no project, reads a project's tasks). Anything
/// with other shell syntax asks.
pub fn bash_reads(command: &str, cli: &str) -> bool {
    let command = command.trim();
    if command.contains([';', '|', '`', '$', '>', '<', '\n', '\\', '(', ')', '{', '}', '*', '?']) {
        return false;
    }
    // Only the one `&&` after `cd`: a lone `&` anywhere runs something else.
    let hal = match command.split_once(" && ") {
        Some((cd, rest)) => {
            let Some(dir) = cd.trim().strip_prefix("cd ") else { return false };
            if dir.contains('&') || words(dir).is_none_or(|w| w.len() != 1) {
                return false;
            }
            rest
        }
        None => command,
    };
    if hal.contains('&') {
        return false;
    }
    let Some(words) = words(hal) else { return false };
    match words.split_first() {
        Some((program, args)) if program == "hal" || program == cli => hal_reads(args),
        _ => false,
    }
}

/// Shell words, with '…' and "…" quoting (no escapes). None if a quote
/// isn't closed.
fn words(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        q if q == c => break,
                        other => word.push(other),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    Some(out)
}

/// One line saying what a tool call would do, for its card: the `hal`
/// command or the shell command, else the tool's own summary.
pub fn describe(name: &str, input: &str, summary: &str) -> String {
    let input = Value::parse(input);
    let field = |key: &str| input.as_ref().and_then(|v| v.get(key));
    match name {
        HAL_TOOL => match hal_args(field("args")) {
            Some(args) => {
                let quoted: Vec<String> = args
                    .iter()
                    .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
                    .collect();
                format!("hal {}", quoted.join(" "))
            }
            None => summary.to_owned(),
        },
        "Bash" => field("command")
            .and_then(Value::as_str)
            .map_or_else(|| summary.to_owned(), str::to_owned),
        _ if summary.is_empty() => name.to_owned(),
        _ => format!("{name}: {summary}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLI: &str = "/Applications/Halicarnassus.app/Contents/MacOS/hal";

    fn hal(args: &str) -> String {
        let list: Vec<String> = args.split(' ').map(|a| format!("\"{a}\"")).collect();
        format!("{{\"args\": [{}]}}", list.join(", "))
    }

    #[test]
    fn hal_reads_pass_and_actions_ask() {
        for read in [
            "whoami",
            "thread list",
            "thread show abc --last 5",
            "views",
            "log hal.sidebar -n 20",
            "notifications",
            "call tasks list --ready",
            "call tasks show T-1",
            "call tasks",
            "call halicarnassus.tasks ls",
            "call preview help",
            "call github-pr issue-list --ready",
            "call github-pr issue-ready",
            "call hal.github-pr issue-show 12",
            "call github-pr issue-result fix-k3f9",
            "call github-pr help",
        ] {
            assert!(reads(HAL_TOOL, &hal(read), CLI), "{read}");
        }
        for act in [
            "thread send abc hello",
            "thread new do it",
            "call tasks create Thing",
            "call tasks status T-1 done",
            "call github-pr issue-create Thing --op a-1",
            "call github-pr issue-edit 3 --title X --op a-2",
            "call github-pr issue-comment 3 hi --op a-3",
            "call github-pr issue-claim 3 --op a-4",
            "call github-pr issue-unclaim 3 --op a-5",
            "call github-pr issue-close 3 done --op a-6",
            "call hal.github-pr issue-reopen 3 --op a-7",
            "call github-pr open 12",
            "notifications dismiss 3",
            "log --disk 10",
            "click new-thread",
            "restart",
            "build hal.sidebar",
            "open thread:abc",
            // Read-sounding methods of other plugins act (this opens a window).
            "call preview show /x.png",
            "call someone get thing",
        ] {
            assert!(!reads(HAL_TOOL, &hal(act), CLI), "{act}");
        }
        assert!(!reads(HAL_TOOL, "{\"args\": \"thread list\"}", CLI));
        assert!(!reads(HAL_TOOL, "not json", CLI));
    }

    #[test]
    fn file_reads_pass_and_edits_ask() {
        assert!(reads("Read", "{\"file_path\": \"/x\"}", CLI));
        assert!(reads("Grep", "{}", CLI));
        for act in ["Edit", "Write", "WebFetch", "Agent", "Skill"] {
            assert!(!reads(act, "{}", CLI), "{act}");
        }
    }

    #[test]
    fn only_plain_hal_reads_pass_in_the_shell() {
        let hal = CLI;
        for read in [
            format!("cd /Users/me/proj && {hal} call tasks list"),
            format!("cd '/Users/me/My Proj' && '{hal}' call tasks show T-1"),
            "hal thread list".to_owned(),
        ] {
            assert!(bash_reads(&read, CLI), "{read}");
        }
        for act in [
            // A lone `&` in the `cd` part backgrounds it and runs the rest.
            "cd /tmp&evil && hal thread list".to_owned(),
            "cd /tmp&'/Users/me/My Scripts/x.sh' && hal thread list".to_owned(),
            // Only the app's CLI, not any program called hal.
            "cd /Users/me/repo && ./hal whoami".to_owned(),
            "/tmp/x/hal whoami".to_owned(),
            format!("cd /x && {hal} call tasks create \"New thing\""),
            format!("cd /x && {hal} call tasks list; rm -rf /x"),
            format!("cd /x && {hal} call tasks list && rm -rf /x"),
            format!("cd /x && {hal} call tasks list | sh"),
            format!("cd /x && {hal} call tasks list > /x/out"),
            format!("cd $(evil) && {hal} call tasks list"),
            format!("cd /x /y && {hal} call tasks list"),
            format!("{hal} call tasks list &"),
            "git log".to_owned(),
            "cd /x && 'hal call tasks list".to_owned(),
        ] {
            assert!(!bash_reads(&act, CLI), "{act}");
        }
    }

    #[test]
    fn cards_say_what_would_run() {
        assert_eq!(
            describe(HAL_TOOL, &hal("thread send abc"), "s"),
            "hal thread send abc".to_owned()
        );
        assert_eq!(
            describe(HAL_TOOL, "{\"args\": [\"thread\", \"send\", \"abc\", \"hi there\"]}", ""),
            "hal thread send abc \"hi there\""
        );
        assert_eq!(describe("Bash", "{\"command\": \"ls -la\"}", ""), "ls -la");
        assert_eq!(describe("WebFetch", "{}", "example.com"), "WebFetch: example.com");
    }
}
