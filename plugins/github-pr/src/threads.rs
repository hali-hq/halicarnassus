//! Connecting pull requests and conversations.
//!
//! A thread links to a pull request in two tiers (both scoped strictly to the
//! thread's own git repository so examples from other repos never cross-link):
//! - **Strong links:** its git checkout is on the pull request's head branch,
//!   the plugin created the thread for that PR, or a shell tool ran
//!   `gh pr create` / `gh pr checkout` for it.
//! - **User mentions:** the user directly pasted a same-repo PR URL in prose
//!   (ignoring `<thread-context>` blocks, fenced code blocks, assistant/notice
//!   text, non-`gh` tool output, and multi-PR list dumps).
//!
//! Transcripts are scanned incrementally: each thread remembers the revision
//! of every item it has already read, so streaming threads don't re-read old
//! items.

use std::collections::{HashMap, hash_map::Entry};
use std::path::Path;

use hal_sdk::{json::Value, *};

use crate::gh::{self, Key};
use crate::list::RepoProbe;

/// Shell tool names across supported agent providers (Claude Code, Codex,
/// Antigravity). Only shell calls that run `gh pr create` or `gh pr checkout`
/// create transcript links.
const SHELL_TOOLS: [&str; 3] = ["Bash", "run_command", "shell"];

/// If a single user message pastes more than this many distinct PR URLs, treat
/// it as a list/triage dump rather than linking every PR in it.
const MAX_USER_URLS_PER_MSG: usize = 2;

/// How far [`TranscriptLinks::scan`] got.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scan {
    /// Every item is read.
    Done,
    /// It stopped at its budget: more items wait.
    More,
    /// The history is still loading: nothing was read, and
    /// `thread-items-changed` follows once it's in.
    Loading,
}

/// What a thread's transcript has produced or mentioned so far.
#[derive(Default)]
pub struct TranscriptLinks {
    /// Item id → last revision scanned.
    seen: HashMap<u64, u64>,
    /// Pull requests created by `gh pr create` in a shell tool call.
    created: Vec<Key>,
    /// Pull request numbers passed to `gh pr checkout <n>` in a shell tool
    /// call, paired with an explicit `--repo` if given.
    checkouts: Vec<(Option<String>, u64)>,
    /// Pull requests mentioned directly by URL in user prose (lower confidence
    /// than branch / `gh pr create` / `gh pr checkout`).
    mentioned: Vec<Key>,
}

impl TranscriptLinks {
    /// Scan the new or updated items of `thread`, at most `budget` of them.
    pub fn scan(&mut self, thread: &str, budget: usize) -> Scan {
        let shells = SHELL_TOOLS.map(str::to_owned);
        let Some(keys) = host::thread_items_of(thread, &[ItemKind::User], &shells) else {
            return Scan::Loading;
        };
        let mut fetched = 0;
        for item_key in keys {
            let slot = self.seen.entry(item_key.id);
            if matches!(&slot, Entry::Occupied(seen) if *seen.get() == item_key.rev) {
                continue;
            }
            if fetched == budget {
                return Scan::More;
            }
            fetched += 1;
            slot.insert_entry(item_key.rev);
            let Some(item) = host::thread_item(thread, item_key.id) else {
                continue;
            };
            match item {
                Item::User((text, _)) => self.note_user_text(&text),
                Item::Tool(tool) if SHELL_TOOLS.contains(&tool.name.as_str()) => {
                    self.note_shell_tool(&tool.input, tool.output.as_ref());
                }
                Item::Assistant(_)
                | Item::Notice(_)
                | Item::Tool(_)
                | Item::Thinking(_)
                | Item::TurnEnd(_) => {}
            }
        }
        Scan::Done
    }

    fn note_user_text(&mut self, text: &str) {
        let trimmed = text.trim_start();
        if trimmed.starts_with("[Subagent hand-back]") || trimmed.starts_with("<task-notification>")
        {
            return;
        }
        let cleaned = strip_non_prose(text);
        let urls = extract_pr_urls(&cleaned);
        if urls.len() > MAX_USER_URLS_PER_MSG {
            return;
        }
        for key in urls {
            if !self.mentioned.contains(&key) {
                self.mentioned.push(key);
            }
        }
    }

    fn note_shell_tool(&mut self, input_json: &str, output: Option<&ToolOutput>) {
        let cmd = Value::parse(input_json)
            .and_then(|v| {
                v.get("command")
                    .or_else(|| v.get("CommandLine"))
                    .or_else(|| v.get("cmd"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if cmd.is_empty() {
            return;
        }
        for item in extract_gh_checkouts(&cmd) {
            if !self.checkouts.contains(&item) {
                self.checkouts.push(item);
            }
        }
        if is_gh_pr_create(&cmd)
            && let Some(out) = output
            && !out.is_error
        {
            for key in extract_pr_urls(&out.content) {
                if !self.created.contains(&key) {
                    self.created.push(key);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn scan_user_text_for_test(&mut self, text: &str) {
        self.note_user_text(text);
    }

    #[cfg(test)]
    pub(crate) fn scan_shell_for_test(&mut self, cmd: &str, stdout: Option<&str>) {
        let input = serde_json_cmd(cmd);
        let out = stdout.map(|s| ToolOutput { content: s.to_owned(), is_error: false });
        self.note_shell_tool(&input, out.as_ref());
    }

    /// Strong transcript links (`gh pr create` / `gh pr checkout`) that match
    /// the thread's confirmed repository `repo` (`owner/repo`). Returns empty
    /// until `repo` is known so cross-repo examples can never leak. Returned
    /// keys use `repo`'s canonical casing.
    pub fn strong_resolved(&self, repo: Option<&str>) -> Vec<Key> {
        let Some(repo) = repo else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for key in &self.created {
            if key.slug().eq_ignore_ascii_case(repo)
                && let Some(canonical) = Key::parse(&format!("{repo}#{}", key.number))
                && !out.contains(&canonical)
            {
                out.push(canonical);
            }
        }
        for (explicit_repo, number) in &self.checkouts {
            let slug = explicit_repo.as_deref().unwrap_or(repo);
            if !slug.eq_ignore_ascii_case(repo) {
                continue;
            }
            if let Some(key) = Key::parse(&format!("{repo}#{number}"))
                && !out.contains(&key)
            {
                out.push(key);
            }
        }
        out
    }

    /// Lower-confidence PR URL mentions from user prose that belong to `repo`,
    /// normalized to `repo`'s canonical casing.
    pub fn mentioned_resolved(&self, repo: Option<&str>) -> Vec<Key> {
        let Some(repo) = repo else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for key in &self.mentioned {
            if key.slug().eq_ignore_ascii_case(repo)
                && let Some(canonical) = Key::parse(&format!("{repo}#{}", key.number))
                && !out.contains(&canonical)
            {
                out.push(canonical);
            }
        }
        out
    }
}

/// Remove injected `<thread-context>` / `<mention-context>` blocks (matched at
/// line starts with nesting depth, so inline prose mentioning those tags is
/// preserved) and fenced code blocks (` ``` ` / `~~~`) from a user message.
pub fn strip_non_prose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<&str> = None;
    let mut thread_depth: usize = 0;
    let mut mention_depth: usize = 0;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if thread_depth > 0 {
            if trimmed.starts_with("<thread-context ") || trimmed.starts_with("<thread-context>") {
                thread_depth += 1;
            } else if trimmed.starts_with("</thread-context>") {
                thread_depth -= 1;
            }
            continue;
        }
        if mention_depth > 0 {
            if trimmed.starts_with("<mention-context ") || trimmed.starts_with("<mention-context>")
            {
                mention_depth += 1;
            } else if trimmed.starts_with("</mention-context>") {
                mention_depth -= 1;
            }
            continue;
        }
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("<thread-context ") || trimmed.starts_with("<thread-context>") {
            if !trimmed.contains("</thread-context>") {
                thread_depth = 1;
            }
            continue;
        }
        if trimmed.starts_with("<mention-context ") || trimmed.starts_with("<mention-context>") {
            if !trimmed.contains("</mention-context>") {
                mention_depth = 1;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Index of the command word in a shell segment, skipping leading `VAR=val`
/// environment assignments.
fn command_start(words: &[&str]) -> usize {
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if let Some((name, _)) = w.split_once('=')
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            i += 1;
            continue;
        }
        break;
    }
    i
}

/// Whether a shell command invokes `gh pr create` in command position.
pub fn is_gh_pr_create(cmd: &str) -> bool {
    cmd.split(['\n', ';', '&', '|']).any(|segment| {
        let words: Vec<&str> = segment.split_whitespace().collect();
        let i = command_start(&words);
        words.get(i..i + 3) == Some(&["gh", "pr", "create"])
    })
}

#[cfg(test)]
fn serde_json_cmd(cmd: &str) -> String {
    let mut map = std::collections::BTreeMap::new();
    map.insert("command".to_owned(), Value::String(cmd.to_owned()));
    Value::Object(map).to_string()
}

/// Extract GitHub pull request keys from `https://github.com/owner/repo/pull/123`
/// URLs in arbitrary text, deduplicated in order of appearance.
pub fn extract_pr_urls(text: &str) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("github.com/") {
        let slice = &rest[at..];
        let end = slice
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '`' | ',' | ';')
            })
            .unwrap_or(slice.len());
        let token = slice[..end].trim_end_matches('.');
        if let Some(key) = Key::parse(token)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        rest = &slice[end.max("github.com/".len())..];
    }
    keys
}

/// Extract `(optional --repo, pr_number)` from `gh pr checkout ...` commands
/// appearing in command position (after optional `VAR=val` assignments).
pub fn extract_gh_checkouts(cmd: &str) -> Vec<(Option<String>, u64)> {
    let mut out = Vec::new();
    // Split on shell command separators so chained commands each get checked.
    for segment in cmd.split(['\n', ';', '&', '|']) {
        let words: Vec<&str> = segment.split_whitespace().collect();
        let i = command_start(&words);
        if words.get(i..i + 3) != Some(&["gh", "pr", "checkout"]) {
            continue;
        }
        let mut repo: Option<String> = None;
        let mut number: Option<u64> = None;
        let mut j = i + 3;
        while j < words.len() {
            let w = words[j].trim_matches(['"', '\'']);
            if (w == "-R" || w == "--repo") && j + 1 < words.len() {
                let r = words[j + 1].trim_matches(['"', '\'']);
                if gh::is_repo(r) {
                    repo = Some(r.to_owned());
                }
                j += 2;
                continue;
            }
            if let Some(r) = w.strip_prefix("--repo=") {
                let r = r.trim_matches(['"', '\'']);
                if gh::is_repo(r) {
                    repo = Some(r.to_owned());
                }
                j += 1;
                continue;
            }
            if !w.starts_with('-') && number.is_none() {
                if let Ok(n) = w.trim_start_matches('#').parse::<u64>()
                    && n > 0
                {
                    number = Some(n);
                } else if let Some(key) = Key::parse(w) {
                    repo = Some(key.slug());
                    number = Some(key.number);
                }
            }
            j += 1;
        }
        if let Some(n) = number {
            let pair = (repo, n);
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

/// A git-safe worktree name for a pull request, e.g. `pr-123` or `pr-123-conflicts`.
pub fn worktree_name(key: &Key, suffix: Option<&str>, attempt: usize) -> String {
    let base = match suffix {
        Some(s) if !s.is_empty() => format!("pr-{}-{s}", key.number),
        _ => format!("pr-{}", key.number),
    };
    if attempt == 0 { base } else { format!("{base}-{}", attempt + 1) }
}

/// Start a worktree thread for `key` in `cwd`, trying a few numbered suffixes
/// if a worktree with that name already exists.
pub fn start_worktree_thread(
    cwd: &str,
    key: &Key,
    suffix: Option<&str>,
    prompt: &str,
) -> Result<String, String> {
    let mut last_err = String::new();
    for attempt in 0..5 {
        let name = worktree_name(key, suffix, attempt);
        match host::new_worktree_thread(cwd, &name, prompt) {
            Ok(id) => return Ok(id),
            Err(err) => {
                let exists = err.to_lowercase().contains("exist");
                last_err = err;
                if !exists {
                    break;
                }
            }
        }
    }
    Err(last_err)
}

/// A display label for a thread (its title, else a short fallback).
pub fn thread_label(t: &ThreadSummary) -> String {
    t.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map_or_else(
        || {
            let short: String = t.id.chars().take(6).collect();
            format!("Thread {short}")
        },
        str::to_owned,
    )
}

/// Find the known `owner/repo` for `path`, checking exact matches and ancestor
/// folders (so a worktree under `<main>/.claude/worktrees/<name>` inherits its
/// main checkout's repository).
pub fn repo_for_path<'a>(
    path: &str,
    repo_probes: &'a HashMap<String, RepoProbe>,
) -> Option<&'a str> {
    if let Some(repo) = repo_probes.get(path).and_then(RepoProbe::repo) {
        return Some(repo);
    }
    let candidate = Path::new(path);
    repo_probes
        .iter()
        .filter_map(|(dir, probe)| {
            let repo = probe.repo()?;
            candidate.starts_with(Path::new(dir)).then_some((dir.len(), repo))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, repo)| repo)
}

/// Open projects whose own folder belongs to `slug` (ignoring non-repo parent
/// folders that merely happen to contain a checkout).
pub fn matching_projects<'a>(
    projects: &'a [Project],
    repo_probes: &HashMap<String, RepoProbe>,
    slug: &str,
) -> Vec<&'a Project> {
    projects
        .iter()
        .filter(|p| {
            repo_for_path(&p.path, repo_probes).is_some_and(|r| r.eq_ignore_ascii_case(slug))
        })
        .collect()
}

/// The unique open project matching `slug`, or `None` when none or several match
/// (so callers show a project picker instead of guessing).
pub fn matching_project<'a>(
    projects: &'a [Project],
    repo_probes: &HashMap<String, RepoProbe>,
    slug: &str,
) -> Option<&'a Project> {
    let matches = matching_projects(projects, repo_probes, slug);
    (matches.len() == 1).then(|| matches[0])
}

/// Deduplicated `repo` slug known for a thread's location or `cwd`.
pub fn repo_of_thread<'a>(
    cwd: &str,
    location: Option<&WorkLocation>,
    repo_probes: &'a HashMap<String, RepoProbe>,
) -> Option<&'a str> {
    location
        .and_then(|loc| {
            loc.checkout
                .as_deref()
                .and_then(|c| repo_for_path(c, repo_probes))
                .or_else(|| repo_for_path(&loc.dir, repo_probes))
        })
        .or_else(|| repo_for_path(cwd, repo_probes))
}

/// Whether a thread's `location` is on `head_branch` in `slug`. Requires a
/// confirmed repository match when the repo isn't uniquely determined, so a
/// branch name like `fix-ci` can't match a thread in an unrelated repository.
pub fn branch_matches(
    cwd: &str,
    location: &WorkLocation,
    repo_probes: &HashMap<String, RepoProbe>,
    slug: &str,
    head_branch: &str,
) -> bool {
    if head_branch.is_empty() || location.branch.as_deref() != Some(head_branch) {
        return false;
    }
    match repo_of_thread(cwd, Some(location), repo_probes) {
        Some(r) => r.eq_ignore_ascii_case(slug),
        None => false,
    }
}

/// Unique folders worth asking `gh repo view` for among `projects` and `threads`.
/// Skips folders already tracked in `probes` and thread folders covered by a
/// confirmed repository ancestor (such as worktrees under
/// `<main>/.claude/worktrees/<name>`).
pub fn unprobed_folders(
    projects: &[Project],
    threads: &[ThreadSummary],
    probes: &HashMap<String, RepoProbe>,
) -> Vec<String> {
    let mut folders: Vec<String> = Vec::new();
    for p in projects {
        if !p.path.is_empty() && !probes.contains_key(&p.path) && !folders.contains(&p.path) {
            folders.push(p.path.clone());
        }
    }
    let covered = |path: &str, added: &[String]| {
        if probes.contains_key(path) {
            return true;
        }
        let candidate = Path::new(path);
        probes
            .iter()
            .any(|(dir, probe)| probe.repo().is_some() && candidate.starts_with(Path::new(dir)))
            || added.iter().any(|dir| candidate.starts_with(Path::new(dir)))
    };
    for t in threads {
        if !t.cwd.is_empty() && !covered(&t.cwd, &folders) {
            folders.push(t.cwd.clone());
        }
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_urls_from_prose_and_markdown() {
        let text = "Opened `https://github.com/hali-hq/halicarnassus/pull/42`.\n\
                    See [diff](https://github.com/hali-hq/halicarnassus/pull/42/files) and \
                    https://github.com/cli/cli/pull/9000#issuecomment-1, \
                    ignoring https://github.com/cli/cli/issues/10.";
        let got: Vec<String> = extract_pr_urls(text).into_iter().map(|k| k.to_string()).collect();
        assert_eq!(got, ["hali-hq/halicarnassus#42", "cli/cli#9000"]);
    }

    #[test]
    fn extracts_gh_pr_checkout_commands() {
        assert_eq!(extract_gh_checkouts("gh pr checkout 123 && git status"), vec![(None, 123)]);
        assert_eq!(
            extract_gh_checkouts("gh pr checkout 45 --repo o/r"),
            vec![(Some("o/r".into()), 45)]
        );
        assert_eq!(
            extract_gh_checkouts("gh pr checkout --repo=o/r #7"),
            vec![(Some("o/r".into()), 7)]
        );
        assert_eq!(
            extract_gh_checkouts("gh pr checkout https://github.com/a/b/pull/99"),
            vec![(Some("a/b".into()), 99)]
        );
        assert_eq!(extract_gh_checkouts("git checkout main"), vec![]);
    }

    #[test]
    fn worktree_names() {
        let key = Key::parse("o/r#42").unwrap();
        assert_eq!(worktree_name(&key, None, 0), "pr-42");
        assert_eq!(worktree_name(&key, None, 1), "pr-42-2");
        assert_eq!(worktree_name(&key, Some("conflicts"), 0), "pr-42-conflicts");
    }

    #[test]
    fn matches_worktree_branches_and_rejects_other_repos() {
        let mut repos = HashMap::new();
        repos.insert("/src/app".into(), RepoProbe::Found("acme/app".into()));
        repos.insert("/src/other".into(), RepoProbe::Found("acme/other".into()));

        // Claude Code worktree: thread.cwd is main checkout, location is inside .claude/worktrees.
        let wt_loc = WorkLocation {
            dir: "/src/app/.claude/worktrees/fix-ci".into(),
            checkout: Some("/src/app/.claude/worktrees/fix-ci".into()),
            branch: Some("fix-ci".into()),
            commit: None,
            worktree: true,
            worktree_status: None,
        };
        assert!(branch_matches("/src/app", &wt_loc, &repos, "ACME/App", "fix-ci"));
        assert!(!branch_matches("/src/app", &wt_loc, &repos, "acme/other", "fix-ci"));

        // Unprobed repo: never falsely matches by branch name alone.
        let unknown_loc = WorkLocation {
            dir: "/src/unprobed".into(),
            checkout: Some("/src/unprobed".into()),
            branch: Some("fix-ci".into()),
            commit: None,
            worktree: false,
            worktree_status: None,
        };
        assert!(!branch_matches("/src/unprobed", &unknown_loc, &repos, "acme/app", "fix-ci"));

        let projects = vec![
            Project {
                path: "/src".into(),
                name: "src".into(),
                threads: vec![],
                pinned: vec![],
                icon: None,
                icon_picked: false,
            },
            Project {
                path: "/src/other".into(),
                name: "other".into(),
                threads: vec![],
                pinned: vec![],
                icon: None,
                icon_picked: false,
            },
            Project {
                path: "/src/app".into(),
                name: "app".into(),
                threads: vec![],
                pinned: vec![],
                icon: None,
                icon_picked: false,
            },
        ];
        // Parent folder `/src` must not falsely match `/src/app`.
        assert_eq!(
            matching_project(&projects, &repos, "acme/app").map(|p| p.name.as_str()),
            Some("app")
        );
        assert!(matching_project(&projects, &repos, "acme/missing").is_none());

        // Multiple checkouts of the same repo return None so the picker is shown.
        repos.insert("/src/app-2".into(), RepoProbe::Found("acme/app".into()));
        let two = vec![
            Project {
                path: "/src/app".into(),
                name: "app".into(),
                threads: vec![],
                pinned: vec![],
                icon: None,
                icon_picked: false,
            },
            Project {
                path: "/src/app-2".into(),
                name: "app-2".into(),
                threads: vec![],
                pinned: vec![],
                icon: None,
                icon_picked: false,
            },
        ];
        assert!(matching_project(&two, &repos, "acme/app").is_none());
        assert_eq!(matching_projects(&two, &repos, "acme/app").len(), 2);

        // Worktree thread cwd under an already-probed main checkout is skipped.
        let mut probed: HashMap<String, RepoProbe> = HashMap::new();
        probed.insert("/src/app".into(), RepoProbe::Found("acme/app".into()));
        let threads = vec![ThreadSummary {
            id: "t1".into(),
            title: None,
            cwd: "/src/app/.claude/worktrees/pr-1".into(),
            status: ThreadStatus::Idle,
            updated_at: 0,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        }];
        assert!(unprobed_folders(&[], &threads, &probed).is_empty());
    }

    #[test]
    fn transcript_links_scope_to_repo_and_ignore_non_prose() {
        let mut links = TranscriptLinks::default();
        // Embedded @thread context, @mention context, nested blocks, subagent
        // hand-backs, and fenced code blocks are ignored; inline prose mentioning
        // `<thread-context>` still preserves URLs on that line.
        links.scan_user_text_for_test(
            "Fix `<thread-context>` for https://github.com/Acme/App/pull/10\n\
             <thread-context id=\"x\">\n\
             <thread-context id=\"nested\">\n\
             https://github.com/acme/app/pull/98\n\
             </thread-context>\n\
             https://github.com/acme/app/pull/99\n\
             </thread-context>\n\
             <mention-context kind=\"task\">\n\
             https://github.com/acme/app/pull/97\n\
             </mention-context>\n\
             ```\nhttps://github.com/acme/app/pull/88\n```\n\
             Also unrelated https://github.com/other/repo/pull/4321",
        );
        links.scan_user_text_for_test(
            "[Subagent hand-back] Reviewed https://github.com/acme/app/pull/96",
        );
        links.scan_user_text_for_test(
            "<task-notification>Done https://github.com/acme/app/pull/95</task-notification>",
        );
        // Multi-PR triage dump (> 2 URLs) is ignored.
        links.scan_user_text_for_test(
            "https://github.com/acme/app/pull/1 https://github.com/acme/app/pull/2 \
             https://github.com/acme/app/pull/3",
        );
        // Shell: command-position gh pr create/checkout link strongly; commit
        // messages, echo, and gh pr list are ignored.
        links.scan_shell_for_test("gh pr list", Some("https://github.com/acme/app/pull/77"));
        links.scan_shell_for_test("git commit -m \"Fix gh pr checkout 76\"", None);
        links.scan_shell_for_test(
            "echo \"gh pr create\"",
            Some("https://github.com/acme/app/pull/75\n"),
        );
        links.scan_shell_for_test(
            "GH_PAGER=cat gh pr create --fill",
            Some("https://github.com/ACME/APP/pull/55\n"),
        );
        links.scan_shell_for_test("cd /repo && gh pr checkout 66", None);
        links.scan_shell_for_test("gh pr checkout 4321 --repo other/repo", None);

        // Unprobed repo resolves nothing.
        assert!(links.strong_resolved(None).is_empty());
        assert!(links.mentioned_resolved(None).is_empty());

        // Matching repo gets canonical-cased strong (55, 66) and mention (10).
        let strong: Vec<String> =
            links.strong_resolved(Some("acme/app")).into_iter().map(|k| k.to_string()).collect();
        let mentioned: Vec<String> =
            links.mentioned_resolved(Some("acme/app")).into_iter().map(|k| k.to_string()).collect();
        assert_eq!(strong, ["acme/app#55", "acme/app#66"]);
        assert_eq!(mentioned, ["acme/app#10"]);

        // Different repo never cross-links explicit URLs or --repo checkouts.
        let mut cross = TranscriptLinks::default();
        cross.scan_user_text_for_test(
            "Example: https://github.com/example-org/example-app/pull/4321",
        );
        cross.scan_shell_for_test(
            "gh pr create --fill",
            Some("https://github.com/example-org/example-app/pull/4321\n"),
        );
        cross.scan_shell_for_test("gh pr checkout 4321 --repo example-org/example-app", None);
        assert!(cross.strong_resolved(Some("hali-hq/halicarnassus")).is_empty());
        assert!(cross.mentioned_resolved(Some("hali-hq/halicarnassus")).is_empty());
    }
}
