//! Permission rules for `hal` commands, for the `hal` MCP tool every thread
//! has (`hal mcp`, `mcp__hal__hal`).
//!
//! Claude Code's rules are per tool, and this one tool runs every `hal`
//! command, so the app applies them by command: before each call the
//! session's `hal hook hal-tool` asks the app (`hal-tool-permission`), which
//! answers from the calling thread's allow/deny/ask rules and the commands
//! every thread may run unasked ([`PREAPPROVED`]). Anything else gets no
//! answer, which leaves it to Claude Code (the permission mode, auto mode's
//! check, the user's own rules for `mcp__hal__hal`). A command a thread's
//! rules deny is also refused by the app itself, in case the hook didn't run.
//!
//! A rule names commands by their first words, as any of:
//!
//! - `hal(thread send)` (or `mcp__hal__hal(thread send)`): commands that start
//!   with those words. The app writes it into the session's settings as a
//!   `Bash` rule for the CLI, so the CLI and the tool follow the same rule.
//! - `hal` (or `mcp__hal__hal`): every command.
//! - `Bash(hal thread send:*)`, with `hal` or the CLI's path: what such a rule
//!   always meant for the CLI now holds for the tool too. Without a
//!   wildcard (`:*`, ` *`) it's the exact command, as in Claude Code.
//!
//! A `*` right after a word lets that word go on: `hal(thread se*)` covers
//! `thread send`, as `Bash(hal thread se*)` does in Claude Code.
//!
//! `thread ls`/`rm` count as `thread list`/`delete`, and a plugin in `call`
//! counts by its full id, so a rule can't be dodged by another spelling.

use crate::thread::PermissionRules;

/// The tool's name as Claude Code knows it (server `hal`, tool `hal`).
pub const TOOL: &str = "mcp__hal__hal";

/// `hal` commands every session may run without asking: reading state (web pages'
/// text and pictures too, but not running JavaScript in them), building
/// plugins, driving the window (to test changes), `restart` (which keeps every
/// conversation running) and reading threads. Left out on purpose, so they still
/// need the user or auto mode's check: `grant`/`revoke` (process access is the
/// user's call), `reset`/`merge` (move or overwrite plugin copies),
/// `place`/`layout`/`new`/`customize` (change the user's window or plugins) and
/// `thread new`/`thread send` (start work that runs, and costs, on its own).
pub const PREAPPROVED: &[&str] = &[
    "whoami",
    "status",
    "panels",
    "commands",
    "processes",
    // Reading logs. `--disk` asks the user in the window itself.
    "log",
    // Toasts in the user's own window: telling them something, or reading
    // and closing what's there (as a test does), changes nothing else.
    "notify",
    "notifications",
    "ui",
    "build",
    "restart",
    "click",
    "keys",
    "input",
    "focus",
    "run",
    "screenshot",
    "thread list",
    "thread show",
    "thread wait",
    "views",
    "browser list",
    "browser read",
    "browser screenshot",
    "mouse",
    "modifiers",
    // Plugin methods: what a plugin's own skill tells Claude to run.
    "call",
];

/// What the app says about one call of the tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow(String),
    Ask(String),
    Deny(String),
}

impl Decision {
    /// Claude Code's name for it, in a hook's `permissionDecision`.
    pub fn name(&self) -> &'static str {
        match self {
            Decision::Allow(_) => "allow",
            Decision::Ask(_) => "ask",
            Decision::Deny(_) => "deny",
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Decision::Allow(why) | Decision::Ask(why) | Decision::Deny(why) => why,
        }
    }
}

/// A rule about `hal` commands: the words a command starts with (none: any
/// command), or is exactly.
#[derive(Debug, PartialEq, Eq)]
struct HalRule {
    words: Vec<String>,
    reach: Reach,
}

/// How far a rule's words reach, from the wildcard it ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// No wildcard (`Bash(hal whoami)`): that command, as it's written.
    Exact,
    /// `:*` or ` *`, or any `hal(…)` rule: commands starting with the words.
    Words,
    /// A `*` right after the last word (`thread se*`): that word may go on,
    /// as Claude Code reads it, so `send` is covered.
    Text,
}

impl HalRule {
    fn matches(&self, command: &[String]) -> bool {
        match (self.reach, self.words.split_last()) {
            (Reach::Exact, _) => command == self.words.as_slice(),
            (Reach::Words, _) | (Reach::Text, None) => command.starts_with(&self.words),
            (Reach::Text, Some((last, before))) => {
                command.starts_with(before)
                    && command
                        .get(before.len())
                        .is_some_and(|word| word.starts_with(last.as_str()))
            }
        }
    }
}

/// A rule's text without its trailing wildcard, and how far it reaches.
fn wildcard(inner: &str) -> (&str, Reach) {
    let inner = inner.trim();
    if let Some(prefix) = inner
        .strip_suffix(":*")
        .or_else(|| inner.strip_suffix(" *"))
    {
        (prefix, Reach::Words)
    } else if let Some(prefix) = inner.strip_suffix('*') {
        (prefix, Reach::Text)
    } else {
        (inner, Reach::Exact)
    }
}

/// The rule's `hal` commands, if it's about them (see the module docs).
fn parse(rule: &str) -> Option<HalRule> {
    let rule = rule.trim();
    if rule == "hal" || rule == TOOL {
        return Some(HalRule {
            words: Vec::new(),
            reach: Reach::Words,
        });
    }
    if let Some(inner) = ["hal(", "mcp__hal__hal("]
        .iter()
        .find_map(|prefix| rule.strip_prefix(prefix))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let (inner, reach) = wildcard(inner);
        return Some(HalRule {
            words: words(inner),
            reach: if reach == Reach::Exact {
                Reach::Words
            } else {
                reach
            },
        });
    }
    let (inner, reach) = wildcard(rule.strip_prefix("Bash(")?.strip_suffix(')')?);
    let (program, rest) = first_word(inner);
    let hal = program == "hal" || program.ends_with("/hal");
    hal.then(|| HalRule {
        words: words(rest),
        reach,
    })
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

/// The first word of a shell command, unquoted, and the rest. Enough for a
/// program path in a rule (`'/Applications/My Apps/…/hal' thread send`).
fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    for quote in ['\'', '"'] {
        if let Some((word, rest)) = s.strip_prefix(quote).and_then(|s| s.split_once(quote)) {
            return (word, rest);
        }
    }
    s.split_once(char::is_whitespace).unwrap_or((s, ""))
}

/// The words `hal` runs once its options are checked: the first `--` has done
/// its job and goes, except in `thread` and `call`, which read their own. The
/// CLI runs exactly this, so rules see the command that runs: `-- thread send`
/// is `thread send`.
pub fn without_options_end(args: &[String]) -> Vec<String> {
    match args.iter().position(|a| a == "--") {
        Some(ix) if !matches!(args[0].as_str(), "call" | "thread") => args
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != ix)
            .map(|(_, a)| a.clone())
            .collect(),
        _ => args.to_vec(),
    }
}

/// A command as rules see it: as the CLI runs it ([`without_options_end`]),
/// aliases spelled out, and the plugin in `call` as `resolve` names it (its
/// full id).
fn canonical(command: &[String], resolve: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut command = without_options_end(command);
    match command.as_mut_slice() {
        [first, sub, ..] if first == "thread" => match sub.as_str() {
            "ls" => *sub = "list".to_owned(),
            "rm" => *sub = "delete".to_owned(),
            _ => {}
        },
        [first, plugin, ..] if first == "call" => {
            if let Some(id) = resolve(plugin) {
                *plugin = id;
            }
        }
        _ => {}
    }
    command
}

/// What to do about `hal <command…>` from a thread with `rules`: a deny wins,
/// then an ask, then an allow (the thread's own, else [`PREAPPROVED`]).
/// `None`: no opinion. `resolve` gives a plugin's full id from what `call`
/// was given.
pub fn decide(
    rules: &PermissionRules,
    command: &[String],
    resolve: &dyn Fn(&str) -> Option<String>,
) -> Option<Decision> {
    let command = canonical(command, resolve);
    let shown = format!("hal {}", command.join(" "));
    let first = |list: &'_ [String]| -> Option<String> {
        list.iter()
            .find(|rule| {
                parse(rule).is_some_and(|mut parsed| {
                    parsed.words = canonical(&parsed.words, resolve);
                    parsed.matches(&command)
                })
            })
            .cloned()
    };
    if let Some(rule) = first(&rules.deny) {
        return Some(Decision::Deny(format!(
            "This thread's rules deny `{shown}` ({rule})."
        )));
    }
    if let Some(rule) = first(&rules.ask) {
        return Some(Decision::Ask(format!(
            "This thread's rules ask before `{shown}` ({rule})."
        )));
    }
    if let Some(rule) = first(&rules.allow) {
        return Some(Decision::Allow(format!(
            "This thread's rules allow `{shown}` ({rule})."
        )));
    }
    PREAPPROVED
        .iter()
        .any(|pre| command.starts_with(&words(pre)))
        .then(|| {
            Decision::Allow(format!(
                "`{shown}` is one of the commands every thread may run."
            ))
        })
}

/// A thread's rules as Claude Code should see them: `hal(…)` rules become
/// `Bash` rules for the CLI at `hal` (its path, quoted for the shell), and
/// `Bash(hal …)` rules get a twin with that path, so they hold for the CLI
/// however it's run. Other rules pass through.
pub fn for_claude(rules: &[String], hal: &str) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        let trimmed = rule.trim();
        let is_tool_rule = trimmed == "hal"
            || trimmed == TOOL
            || trimmed.starts_with("hal(")
            || trimmed.starts_with("mcp__hal__hal(");
        match parse(trimmed) {
            Some(parsed) if is_tool_rule && parsed.words.is_empty() => {
                out.push(TOOL.to_owned());
                out.push(format!("Bash({hal}:*)"));
            }
            Some(parsed) if is_tool_rule => {
                let wildcard = if parsed.reach == Reach::Text {
                    "*"
                } else {
                    ":*"
                };
                out.push(format!("Bash({hal} {}{wildcard})", parsed.words.join(" ")));
            }
            _ => {
                out.push(rule.clone());
                if let Some(rest) = trimmed.strip_prefix("Bash(hal ")
                    && hal != "hal"
                {
                    out.push(format!("Bash({hal} {rest}"));
                }
            }
        }
    }
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_owned).collect()
    }

    fn rules(allow: &[&str], deny: &[&str], ask: &[&str]) -> PermissionRules {
        let own = |list: &[&str]| list.iter().map(|r| (*r).to_owned()).collect();
        PermissionRules {
            allow: own(allow),
            deny: own(deny),
            ask: own(ask),
        }
    }

    fn tasks(name: &str) -> Option<String> {
        (name == "tasks" || name == "hal.tasks").then(|| "hal.tasks".to_owned())
    }

    fn decide_for(rules: &PermissionRules, command: &str) -> Option<Decision> {
        decide(rules, &s(command), &tasks)
    }

    #[test]
    fn reads_every_spelling_of_a_hal_rule() {
        let prefix = |w: &str| {
            Some(HalRule {
                words: s(w),
                reach: Reach::Words,
            })
        };
        assert_eq!(parse("hal(thread send)"), prefix("thread send"));
        assert_eq!(parse("hal(thread send:*)"), prefix("thread send"));
        assert_eq!(parse("mcp__hal__hal(merge)"), prefix("merge"));
        assert_eq!(parse("hal"), prefix(""));
        assert_eq!(parse("mcp__hal__hal"), prefix(""));
        assert_eq!(parse("Bash(hal thread send:*)"), prefix("thread send"));
        assert_eq!(
            parse("Bash(/Applications/H.app/Contents/MacOS/hal thread send *)"),
            prefix("thread send")
        );
        assert_eq!(
            parse("Bash('/My Apps/H.app/Contents/MacOS/hal' grant:*)"),
            prefix("grant")
        );
        assert_eq!(
            parse("Bash(hal whoami)"),
            Some(HalRule {
                words: s("whoami"),
                reach: Reach::Exact,
            })
        );
        assert_eq!(parse("Bash(git push:*)"), None);
        assert_eq!(parse("Bash(halt:*)"), None);
        assert_eq!(parse("Edit"), None);
    }

    #[test]
    fn a_deny_beats_an_ask_beats_an_allow() {
        let r = rules(
            &["hal(thread)"],
            &["hal(thread send)"],
            &["hal(thread new)"],
        );
        assert!(matches!(
            decide_for(&r, "thread send ab hi"),
            Some(Decision::Deny(_))
        ));
        assert!(matches!(
            decide_for(&r, "thread new go"),
            Some(Decision::Ask(_))
        ));
        assert!(matches!(
            decide_for(&r, "thread fork ab"),
            Some(Decision::Allow(_))
        ));
    }

    #[test]
    fn preapproved_commands_are_allowed_and_others_left_to_claude_code() {
        let none = PermissionRules::default();
        assert!(matches!(
            decide_for(&none, "thread list"),
            Some(Decision::Allow(_))
        ));
        assert!(matches!(
            decide_for(&none, "call tasks list --sort size"),
            Some(Decision::Allow(_))
        ));
        assert_eq!(decide_for(&none, "thread send ab hi"), None);
        assert_eq!(decide_for(&none, "grant hal.files"), None);
        // Words, not characters: `uiX` isn't `ui`.
        assert_eq!(decide_for(&none, "uiX"), None);
    }

    #[test]
    fn a_deny_holds_against_a_preapproved_command() {
        let r = rules(&[], &["hal(call tasks done)"], &[]);
        assert!(matches!(
            decide_for(&r, "call tasks done T-1 ok"),
            Some(Decision::Deny(_))
        ));
        assert!(matches!(
            decide_for(&r, "call tasks list"),
            Some(Decision::Allow(_))
        ));
    }

    #[test]
    fn other_spellings_dont_dodge_a_rule() {
        let r = rules(
            &[],
            &["hal(thread delete)", "Bash(hal call hal.tasks done:*)"],
            &[],
        );
        assert!(matches!(
            decide_for(&r, "thread rm ab"),
            Some(Decision::Deny(_))
        ));
        assert!(matches!(
            decide_for(&r, "call tasks done T-1"),
            Some(Decision::Deny(_))
        ));
        let r = rules(&[], &["hal(call tasks)"], &[]);
        assert!(matches!(
            decide_for(&r, "call hal.tasks list"),
            Some(Decision::Deny(_))
        ));
    }

    #[test]
    fn a_leading_options_end_doesnt_dodge_a_rule() {
        // The CLI drops the first `--` outside `thread` and `call`, so
        // `-- thread send` runs `thread send`.
        let r = rules(&[], &["hal(thread send)", "hal(merge)"], &[]);
        for command in ["-- thread send ab hi", "-- merge x", "merge -- x"] {
            assert!(
                matches!(decide_for(&r, command), Some(Decision::Deny(_))),
                "{command}"
            );
        }
        // `thread` and `call` keep theirs: what follows is their text.
        assert_eq!(
            without_options_end(&s("thread send ab -- --x")),
            s("thread send ab -- --x")
        );
    }

    #[test]
    fn an_exact_bash_rule_matches_only_that_command() {
        let r = rules(&[], &["Bash(hal thread new)"], &[]);
        assert!(matches!(
            decide_for(&r, "thread new"),
            Some(Decision::Deny(_))
        ));
        assert_eq!(decide_for(&r, "thread new go"), None);
    }

    #[test]
    fn a_star_after_a_word_lets_it_go_on() {
        let text = |w: &str| {
            Some(HalRule {
                words: s(w),
                reach: Reach::Text,
            })
        };
        assert_eq!(parse("Bash(hal thread se*)"), text("thread se"));
        assert_eq!(parse("hal(thread send*)"), text("thread send"));
        assert_eq!(parse("Bash(hal*)"), text(""));
        let r = rules(&[], &["Bash(hal thread se*)"], &[]);
        assert!(matches!(
            decide_for(&r, "thread send ab hi"),
            Some(Decision::Deny(_))
        ));
        assert!(matches!(
            decide_for(&r, "thread show ab"),
            Some(Decision::Allow(_))
        ));
        let r = rules(&[], &["Bash(hal thread send*)"], &[]);
        assert!(matches!(
            decide_for(&r, "thread send"),
            Some(Decision::Deny(_))
        ));
    }

    #[test]
    fn a_bare_hal_rule_covers_every_command() {
        let r = rules(&[], &["hal"], &[]);
        assert!(matches!(decide_for(&r, "whoami"), Some(Decision::Deny(_))));
    }

    #[test]
    fn rules_for_claude_cover_the_cli() {
        let hal = "/A/hal";
        let given: Vec<String> = [
            "hal(thread send)",
            "hal",
            "Bash(hal merge:*)",
            "Bash(git push:*)",
            "mcp__hal__hal(grant)",
            "mcp__hal__hal",
            "hal(thread se*)",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            for_claude(&given, hal),
            [
                "Bash(/A/hal thread send:*)",
                "mcp__hal__hal",
                "Bash(/A/hal:*)",
                "Bash(hal merge:*)",
                "Bash(/A/hal merge:*)",
                "Bash(git push:*)",
                "Bash(/A/hal grant:*)",
                "mcp__hal__hal",
                "Bash(/A/hal:*)",
                "Bash(/A/hal thread se*)",
            ]
        );
        // On PATH as plain `hal`: nothing to add.
        assert_eq!(
            for_claude(&["Bash(hal merge:*)".to_owned()], "hal"),
            ["Bash(hal merge:*)"]
        );
    }
}
