//! The thread's permission rules (Claude Code's syntax, as the app keeps
//! them: its own and those it inherits), applied to this provider's tools,
//! so a rule is never skipped because the tool isn't Claude Code's.
//!
//! - **`hal` rules** (`hal(thread send)`, `mcp__hal__hal(…)`, `Bash(hal …:*)`,
//!   bare `hal`) are read as the host reads them (`src/plugins/hal_rules.rs`,
//!   ported here: plugins can't call it) and matched against the command each
//!   tool amounts to: `read_thread` is `hal thread show <id>`,
//!   `send_to_thread` is `hal thread send <id> <text>`, `issues` and
//!   `create_issue` are `hal call github-pr issue-…`. A bare `Bash` rule covers those
//!   last two as well: they run the CLI as a process.
//! - **Path rules:** `Read(…)` covers `read_file` and `search`; `Grep(…)`
//!   covers `search`; a bare `Read` or `Grep` covers every path. Patterns
//!   are gitignore-like, as Claude Code's: `//abs`, `~/home`, `/` and `./`
//!   from the thread's folder (Claude Code reads `/` from the settings file's
//!   folder, which for a thread's rules is its folder), and a pattern without
//!   a `/` matches at any depth. A rule on a folder covers what's inside.
//!
//! A deny wins, then an ask, then an allow; no rule: no opinion.

use hal_sdk::agent::Rules;

/// What the rules say about a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Refused, and why (for the model).
    Deny(String),
    /// Ask the user first, and why (for the card).
    Ask(String),
    /// Run without asking.
    Allow(String),
}

/// The tool's name in `hal` rules other than `hal`.
const TOOL: &str = "mcp__hal__hal";

// ---- `hal` rules (as `src/plugins/hal_rules.rs`) -----------------------------------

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
    /// A `*` right after the last word (`thread se*`): that word may go on.
    Text,
}

impl HalRule {
    fn matches(&self, command: &[String]) -> bool {
        match (self.reach, self.words.split_last()) {
            (Reach::Exact, _) => command == self.words.as_slice(),
            (Reach::Words, _) | (Reach::Text, None) => command.starts_with(&self.words),
            (Reach::Text, Some((last, before))) => {
                command.starts_with(before)
                    && command.get(before.len()).is_some_and(|word| word.starts_with(last.as_str()))
            }
        }
    }
}

/// A rule's text without its trailing wildcard, and how far it reaches.
fn wildcard(inner: &str) -> (&str, Reach) {
    let inner = inner.trim();
    if let Some(prefix) = inner.strip_suffix(":*").or_else(|| inner.strip_suffix(" *")) {
        (prefix, Reach::Words)
    } else if let Some(prefix) = inner.strip_suffix('*') {
        (prefix, Reach::Text)
    } else {
        (inner, Reach::Exact)
    }
}

/// The rule's `hal` commands, if it's about them. `bash`: a bare `Bash`
/// counts as every command (for jobs that run the CLI).
fn parse_hal(rule: &str, bash: bool) -> Option<HalRule> {
    let rule = rule.trim();
    if rule == "hal" || rule == TOOL || (bash && rule == "Bash") {
        return Some(HalRule { words: Vec::new(), reach: Reach::Words });
    }
    if let Some(inner) = ["hal(", "mcp__hal__hal("]
        .iter()
        .find_map(|prefix| rule.strip_prefix(prefix))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let (inner, reach) = wildcard(inner);
        return Some(HalRule {
            words: words(inner),
            reach: if reach == Reach::Exact { Reach::Words } else { reach },
        });
    }
    let (inner, reach) = wildcard(rule.strip_prefix("Bash(")?.strip_suffix(')')?);
    let (program, rest) = first_word(inner);
    let hal = program == "hal" || program.ends_with("/hal");
    hal.then(|| HalRule { words: words(rest), reach })
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

/// The first word of a shell command, unquoted, and the rest.
fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    for quote in ['\'', '"'] {
        if let Some((word, rest)) = s.strip_prefix(quote).and_then(|s| s.split_once(quote)) {
            return (word, rest);
        }
    }
    s.split_once(char::is_whitespace).unwrap_or((s, ""))
}

/// A command as rules see it: `thread` aliases spelled out, the plugin in
/// `call` by its full id (`resolve`).
fn canonical(command: &[String], resolve: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut command = command.to_vec();
    if command.first().is_some_and(|s| s != "call" && s != "thread")
        && let Some(i) = command.iter().position(|s| s == "--")
    {
        command.remove(i);
    }
    match command.as_mut_slice() {
        [first, sub, ..] if first == "thread" => {
            let full = match sub.as_str() {
                "ls" => "list",
                "rm" => "delete",
                "mv" => "move",
                other => other,
            };
            *sub = full.to_owned();
        }
        [first, plugin, ..] if first == "call" => {
            if let Some(id) = resolve(plugin) {
                *plugin = id;
            }
        }
        _ => {}
    }
    command
}

/// What `rules` say about `hal <command…>`. `cli`: it runs the CLI as a
/// process, so a bare `Bash` rule counts too.
pub fn hal(
    rules: &Rules,
    command: &[String],
    cli: bool,
    resolve: &dyn Fn(&str) -> Option<String>,
) -> Option<Verdict> {
    let command = canonical(command, resolve);
    let shown = format!("hal {}", command.iter().take(4).cloned().collect::<Vec<_>>().join(" "));
    let first = |list: &[String], _allow: bool| {
        list.iter()
            .find(|rule| {
                parse_hal(rule, cli).is_some_and(|mut parsed| {
                    parsed.words = canonical(&parsed.words, resolve);
                    parsed.matches(&command)
                })
            })
            .cloned()
    };
    verdict(rules, &shown, first)
}

/// Deny, then ask, then allow, each from the first rule `first` finds
/// (given whether it's for an allow).
fn verdict(
    rules: &Rules,
    shown: &str,
    first: impl Fn(&[String], bool) -> Option<String>,
) -> Option<Verdict> {
    if let Some(rule) = first(&rules.deny, false) {
        return Some(Verdict::Deny(format!(
            "This thread's rules don't allow `{shown}` ({rule}). Don't try it again another way; \
             tell the user."
        )));
    }
    if let Some(rule) = first(&rules.ask, false) {
        return Some(Verdict::Ask(format!("This thread's rules ask before `{shown}` ({rule}).")));
    }
    first(&rules.allow, true)
        .map(|rule| Verdict::Allow(format!("This thread's rules allow `{shown}` ({rule}).")))
}

// ---- Path rules --------------------------------------------------------------------

/// What `rules` for `tools` (`Read`, `Grep`) say about `path` (absolute).
///
/// Deny and ask rules are read the stricter way: without regard to case
/// (the Mac's disks ignore it, so `./.ENV` opens `.env`), and a `/x` pattern
/// both from the thread's folder (as Claude Code reads it) and from the root
/// (as people often mean it). Allow rules only as written.
///
/// `cwds`: the thread's folder as written first, then as resolved if it's a
/// link. Deny and ask rules are read from each (a folder-relative rule
/// covers the real folder too); allow rules from the first only.
pub fn path(
    rules: &Rules,
    tools: &[&str],
    path: &str,
    cwds: &[&str],
    home: &str,
) -> Option<Verdict> {
    let first = |list: &[String], allow: bool| {
        let cwds = if allow { &cwds[..cwds.len().min(1)] } else { cwds };
        let fold = |s: &str| if allow { s.to_owned() } else { s.to_lowercase() };
        // `/tmp`, `/var` and `/etc` are `/private/…` once resolved: a rule
        // written either way matches a path written either way.
        let targets: Vec<Vec<String>> =
            spellings(&fold(path)).iter().map(|p| segments(p)).collect();
        list.iter()
            .find(|rule| {
                tools.iter().any(|tool| match parse_path(rule, tool) {
                    Some(PathRule::Every) => true,
                    Some(PathRule::Pattern(pattern)) => {
                        let pattern = fold(&pattern);
                        let home = fold(home);
                        let rooted =
                            !allow && pattern.starts_with('/') && !pattern.starts_with("//");
                        targets.iter().any(|target| {
                            cwds.iter().any(|cwd| {
                                covers(&pattern_segments(&pattern, &fold(cwd), &home), target)
                            }) || (rooted && covers(&segments(&pattern), target))
                        })
                    }
                    None => false,
                })
            })
            .cloned()
    };
    verdict(rules, path, first)
}

/// `path`, and its other spelling if it has one: `/private/tmp/x` and
/// `/tmp/x` (likewise `/var` and `/etc`) are the same file on a Mac.
fn spellings(path: &str) -> Vec<String> {
    let mut out = vec![path.to_owned()];
    for root in ["/tmp", "/var", "/etc"] {
        let private = format!("/private{root}");
        if let Some(rest) =
            path.strip_prefix(&private).filter(|r| r.is_empty() || r.starts_with('/'))
        {
            out.push(format!("{root}{rest}"));
        } else if let Some(rest) =
            path.strip_prefix(root).filter(|r| r.is_empty() || r.starts_with('/'))
        {
            out.push(format!("{private}{rest}"));
        }
    }
    out
}

/// What a path rule for one tool covers.
enum PathRule {
    /// The bare tool (`Read`), or a pattern of everything (`Read(**)`).
    Every,
    /// `Read(pattern)`.
    Pattern(String),
}

/// `rule` as one for `tool`, if it is.
fn parse_path(rule: &str, tool: &str) -> Option<PathRule> {
    let rule = rule.trim();
    if rule == tool {
        return Some(PathRule::Every);
    }
    let inner = rule.strip_prefix(tool)?.strip_prefix('(')?.strip_suffix(')')?.trim();
    Some(match inner {
        "" | "*" | "**" => PathRule::Every,
        pattern => PathRule::Pattern(pattern.to_owned()),
    })
}

fn segments(path: &str) -> Vec<String> {
    path.split('/').filter(|s| !s.is_empty() && *s != ".").map(str::to_owned).collect()
}

/// A pattern as path segments to match from the root (`**` first when it
/// matches at any depth).
fn pattern_segments(pattern: &str, cwd: &str, home: &str) -> Vec<String> {
    let joined = if let Some(abs) = pattern.strip_prefix("//") {
        format!("/{abs}")
    } else if let Some(rest) = pattern.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else if let Some(rest) = pattern.strip_prefix("./").or_else(|| pattern.strip_prefix('/')) {
        format!("{cwd}/{rest}")
    } else if pattern.contains('/') {
        format!("{cwd}/{pattern}")
    } else {
        format!("**/{pattern}")
    };
    segments(&joined)
}

/// Whether `pattern` matches `path` or a folder it's in.
fn covers(pattern: &[String], path: &[String]) -> bool {
    (1..=path.len()).any(|len| glob(pattern, &path[..len]))
}

/// Segments against segments: `**` takes any number of them.
fn glob(pattern: &[String], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            (0..=path.len()).any(|skip| glob(rest, &path[skip..]))
        }
        Some((first, rest)) => {
            path.split_first().is_some_and(|(seg, tail)| segment(first, seg) && glob(rest, tail))
        }
    }
}

/// One segment against a pattern with `*` (any run) and `?` (one character).
fn segment(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|skip| go(rest, &t[skip..])),
            Some(('?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_owned).collect()
    }

    fn rules(allow: &[&str], deny: &[&str], ask: &[&str]) -> Rules {
        let own = |list: &[&str]| list.iter().map(|r| (*r).to_owned()).collect();
        Rules { allow: own(allow), deny: own(deny), ask: own(ask) }
    }

    fn tasks(name: &str) -> Option<String> {
        (name == "tasks" || name == "halicarnassus.tasks").then(|| "halicarnassus.tasks".to_owned())
    }

    fn hal_for(rules: &Rules, command: &str) -> Option<Verdict> {
        hal(rules, &s(command), false, &tasks)
    }

    #[test]
    fn every_spelling_of_a_send_rule_blocks_sending() {
        for rule in [
            "hal(thread send)",
            "mcp__hal__hal(thread send)",
            "Bash(hal thread send:*)",
            "Bash(/Applications/H.app/Contents/MacOS/hal thread send *)",
            "hal(thread se*)",
            "hal",
            "mcp__hal__hal",
        ] {
            let r = rules(&[], &[rule], &[]);
            assert!(matches!(hal_for(&r, "thread send ab hi"), Some(Verdict::Deny(_))), "{rule}");
        }
        let r = rules(&[], &["hal(thread send)"], &[]);
        assert_eq!(hal_for(&r, "thread show ab"), None);
    }

    #[test]
    fn tasks_rules_name_the_plugin_any_way() {
        let r = rules(&[], &["hal(call tasks create)"], &[]);
        assert!(matches!(hal_for(&r, "call tasks create T"), Some(Verdict::Deny(_))));
        assert!(matches!(hal_for(&r, "call halicarnassus.tasks create T"), Some(Verdict::Deny(_))));
        assert_eq!(hal_for(&r, "call tasks list"), None);
        let all = rules(&[], &["hal(call halicarnassus.tasks)"], &[]);
        assert!(matches!(hal_for(&all, "call tasks list"), Some(Verdict::Deny(_))));
    }

    #[test]
    fn a_deny_beats_an_ask_beats_an_allow() {
        let r = rules(&["hal"], &["hal(thread send)"], &["hal(call)"]);
        assert!(matches!(hal_for(&r, "thread send ab hi"), Some(Verdict::Deny(_))));
        assert!(matches!(hal_for(&r, "call tasks list"), Some(Verdict::Ask(_))));
        assert!(matches!(hal_for(&r, "thread show ab"), Some(Verdict::Allow(_))));
    }

    #[test]
    fn thread_aliases_dont_dodge_a_rule() {
        let r = rules(&[], &["hal(thread ls)"], &[]);
        assert!(matches!(hal_for(&r, "thread list"), Some(Verdict::Deny(_))));
    }

    #[test]
    fn a_bare_bash_rule_covers_the_cli_only_when_it_runs() {
        let r = rules(&[], &["Bash"], &[]);
        assert!(matches!(hal(&r, &s("call tasks list"), true, &tasks), Some(Verdict::Deny(_))));
        assert_eq!(hal(&r, &s("thread show ab"), false, &tasks), None);
        assert_eq!(hal_for(&rules(&[], &["Bash(git push:*)"], &[]), "call tasks list"), None);
    }

    #[test]
    fn path_rules_read_like_claude_codes() {
        let deny = |rule: &str, path: &str| {
            let r = rules(&[], &[rule], &[]);
            matches!(
                super::path(&r, &["Read"], path, &["/p/app"], "/Users/me"),
                Some(Verdict::Deny(_))
            )
        };
        assert!(deny("Read(./.env)", "/p/app/.env"));
        assert!(!deny("Read(./.env)", "/p/app/src/.env"));
        assert!(deny("Read(.env)", "/p/app/src/.env"), "no slash: any depth");
        assert!(deny("Read(*.pem)", "/p/app/keys/a.pem"));
        assert!(deny("Read(./secrets)", "/p/app/secrets/a/b.txt"), "a folder covers its files");
        assert!(deny("Read(./secrets/**)", "/p/app/secrets/a/b.txt"));
        assert!(deny("Read(//etc/**)", "/etc/hosts"));
        assert!(deny("Read(~/.ssh/**)", "/Users/me/.ssh/id_ed25519"));
        assert!(deny("Read(/config/*.json)", "/p/app/config/a.json"));
        assert!(!deny("Read(/config/*.json)", "/p/app/config/sub/a.json"));
        assert!(deny("Read", "/anything"));
        assert!(!deny("Read(src/**)", "/p/app/docs/a.md"));
        assert!(!deny("Edit(./.env)", "/p/app/.env"), "other tools' rules don't count");
    }

    #[test]
    fn deny_and_ask_rules_ignore_case_and_read_a_slash_both_ways() {
        let r = rules(&["Read(./Docs/**)"], &["Read(./.env)", "Read(/etc/**)"], &[]);
        let read = |p| super::path(&r, &["Read"], p, &["/p/app"], "/h");
        assert!(matches!(read("/p/app/.ENV"), Some(Verdict::Deny(_))));
        assert!(matches!(read("/P/App/.env"), Some(Verdict::Deny(_))));
        assert!(matches!(read("/etc/hosts"), Some(Verdict::Deny(_))), "from the root");
        assert!(matches!(read("/p/app/etc/x"), Some(Verdict::Deny(_))), "from the folder");
        // Allow rules stay as written.
        assert!(matches!(read("/p/app/Docs/a"), Some(Verdict::Allow(_))));
        assert_eq!(read("/p/app/docs/a"), None);
    }

    #[test]
    fn rules_match_either_spelling_of_private_folders() {
        let r = rules(&[], &["Read(//etc/**)", "Read(//private/var/log/**)"], &[]);
        let read = |p| super::path(&r, &["Read"], p, &["/p"], "/h");
        assert!(matches!(read("/private/etc/hosts"), Some(Verdict::Deny(_))));
        assert!(matches!(read("/var/log/system.log"), Some(Verdict::Deny(_))));
        assert_eq!(read("/private/tmp/x"), None);
        assert_eq!(spellings("/etcetera"), ["/etcetera"]);
    }

    #[test]
    fn folder_relative_denies_cover_the_folder_a_link_leads_to() {
        let r = rules(&["Read(./docs/**)"], &["Read(./.env)"], &[]);
        let cwds = ["/Users/me/code", "/Volumes/Dev/code"];
        let read = |p| super::path(&r, &["Read"], p, &cwds, "/Users/me");
        assert!(matches!(read("/Volumes/Dev/code/.env"), Some(Verdict::Deny(_))));
        assert!(matches!(read("/Users/me/code/.env"), Some(Verdict::Deny(_))));
        // Allows only as written.
        assert!(matches!(read("/Users/me/code/docs/a"), Some(Verdict::Allow(_))));
        assert_eq!(read("/Volumes/Dev/code/docs/a"), None);
    }

    #[test]
    fn grep_rules_cover_searches_and_read_rules_too() {
        let r = rules(&[], &["Grep(./vendor)"], &["Read(./private)"]);
        let search = |path| super::path(&r, &["Grep", "Read"], path, &["/p"], "/h");
        assert!(matches!(search("/p/vendor"), Some(Verdict::Deny(_))));
        assert!(matches!(search("/p/private/x"), Some(Verdict::Ask(_))));
        assert_eq!(search("/p/src"), None);
        // Reading a file isn't a search.
        assert_eq!(super::path(&r, &["Read"], "/p/vendor/a", &["/p"], "/h"), None);
    }
}
