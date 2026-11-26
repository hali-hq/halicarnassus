//! Connecting pull requests and conversations.
//!
//! A thread links to a pull request in two ways:
//! - its git checkout is on the pull request's head branch (in that repo), or
//! - its transcript mentions the pull request's URL or ran `gh pr create` /
//!   `gh pr checkout` for it.
//!
//! Transcripts are scanned incrementally: each thread remembers the revision
//! of every item it has already read, so streaming threads don't re-read old
//! items.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use hal_sdk::{json::Value, *};

use crate::gh::{self, Key};

/// What a thread's transcript has mentioned so far.
#[derive(Default)]
pub struct TranscriptLinks {
    /// Item id → last revision scanned.
    seen: HashMap<u64, u64>,
    /// Pull requests mentioned explicitly by URL (`owner/repo#n`).
    keys: Vec<Key>,
    /// Pull request numbers passed to `gh pr checkout <n>` without a URL,
    /// paired with an explicit `--repo` if given.
    checkouts: Vec<(Option<String>, u64)>,
}

impl TranscriptLinks {
    /// Scan any new or updated items of `thread`.
    pub fn scan(&mut self, thread: &str) {
        for item_key in host::thread_items(thread) {
            if self.seen.get(&item_key.id) == Some(&item_key.rev) {
                continue;
            }
            self.seen.insert(item_key.id, item_key.rev);
            let Some(item) = host::thread_item(thread, item_key.id) else {
                continue;
            };
            match item {
                Item::User((text, _)) | Item::Assistant((text, _)) | Item::Notice((text, _)) => {
                    self.note_text(&text);
                }
                Item::Tool(tool) => {
                    self.note_text(&tool.input);
                    if tool.name == "Bash" {
                        self.note_bash_input(&tool.input);
                    }
                    if let Some(out) = &tool.output {
                        self.note_text(&out.content);
                    }
                }
                Item::Thinking(_) | Item::TurnEnd(_) => {}
            }
        }
    }

    fn note_text(&mut self, text: &str) {
        for key in extract_pr_urls(text) {
            if !self.keys.contains(&key) {
                self.keys.push(key);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn scan_text_for_test(&mut self, text: &str) {
        self.note_text(text);
    }

    fn note_bash_input(&mut self, input_json: &str) {
        let cmd = Value::parse(input_json)
            .and_then(|v| v.get("command").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        for item in extract_gh_checkouts(&cmd) {
            if !self.checkouts.contains(&item) {
                self.checkouts.push(item);
            }
        }
    }

    /// All pull request keys found in this thread's transcript, resolving bare
    /// `gh pr checkout <n>` numbers against `repo` (`owner/repo`) when known.
    pub fn resolved(&self, repo: Option<&str>) -> Vec<Key> {
        let mut out = self.keys.clone();
        for (explicit_repo, number) in &self.checkouts {
            let slug = explicit_repo.as_deref().or(repo);
            if let Some(slug) = slug
                && let Some(key) = Key::parse(&format!("{slug}#{number}"))
                && !out.contains(&key)
            {
                out.push(key);
            }
        }
        out
    }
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

/// Extract `(optional --repo, pr_number)` from `gh pr checkout ...` commands.
pub fn extract_gh_checkouts(cmd: &str) -> Vec<(Option<String>, u64)> {
    let mut out = Vec::new();
    // Split on shell command separators so chained commands each get checked.
    for segment in cmd.split(['\n', ';', '&', '|']) {
        let words: Vec<&str> = segment.split_whitespace().collect();
        let mut i = 0;
        while i + 2 < words.len() {
            if words[i] == "gh" && words[i + 1] == "pr" && words[i + 2] == "checkout" {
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
                break;
            }
            i += 1;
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
    repo_by_folder: &'a HashMap<String, String>,
) -> Option<&'a str> {
    if let Some(repo) = repo_by_folder.get(path) {
        return Some(repo.as_str());
    }
    let candidate = Path::new(path);
    repo_by_folder
        .iter()
        .filter(|(dir, _)| candidate.starts_with(Path::new(dir)))
        .max_by_key(|(dir, _)| dir.len())
        .map(|(_, repo)| repo.as_str())
}

/// Open projects whose own folder belongs to `slug` (ignoring non-repo parent
/// folders that merely happen to contain a checkout).
pub fn matching_projects<'a>(
    projects: &'a [Project],
    repo_by_folder: &HashMap<String, String>,
    slug: &str,
) -> Vec<&'a Project> {
    projects
        .iter()
        .filter(|p| {
            repo_for_path(&p.path, repo_by_folder).is_some_and(|r| r.eq_ignore_ascii_case(slug))
        })
        .collect()
}

/// The unique open project matching `slug`, or `None` when none or several match
/// (so callers show a project picker instead of guessing).
pub fn matching_project<'a>(
    projects: &'a [Project],
    repo_by_folder: &HashMap<String, String>,
    slug: &str,
) -> Option<&'a Project> {
    let matches = matching_projects(projects, repo_by_folder, slug);
    (matches.len() == 1).then(|| matches[0])
}

/// Deduplicated `repo` slug known for a thread's location or `cwd`.
pub fn repo_of_thread<'a>(
    cwd: &str,
    location: Option<&WorkLocation>,
    repo_by_folder: &'a HashMap<String, String>,
) -> Option<&'a str> {
    location
        .and_then(|loc| {
            loc.checkout
                .as_deref()
                .and_then(|c| repo_for_path(c, repo_by_folder))
                .or_else(|| repo_for_path(&loc.dir, repo_by_folder))
        })
        .or_else(|| repo_for_path(cwd, repo_by_folder))
}

/// Whether a thread's `location` is on `head_branch` in `slug`. Requires a
/// confirmed repository match when the repo isn't uniquely determined, so a
/// branch name like `fix-ci` can't match a thread in an unrelated repository.
pub fn branch_matches(
    cwd: &str,
    location: &WorkLocation,
    repo_by_folder: &HashMap<String, String>,
    slug: &str,
    head_branch: &str,
) -> bool {
    if head_branch.is_empty() || location.branch.as_deref() != Some(head_branch) {
        return false;
    }
    match repo_of_thread(cwd, Some(location), repo_by_folder) {
        Some(r) => r.eq_ignore_ascii_case(slug),
        None => false,
    }
}

/// Unique folders worth asking `gh repo view` for among `projects` and `threads`.
/// Skips folders already covered by a probed ancestor (such as worktrees under
/// `<main>/.claude/worktrees/<name>`).
pub fn unprobed_folders(
    projects: &[Project],
    threads: &[ThreadSummary],
    probed: &HashSet<String>,
) -> Vec<String> {
    let mut folders: Vec<String> = Vec::new();
    for p in projects {
        if !p.path.is_empty() && !probed.contains(&p.path) && !folders.contains(&p.path) {
            folders.push(p.path.clone());
        }
    }
    let covered = |path: &str, added: &[String]| {
        let candidate = Path::new(path);
        probed.iter().any(|dir| candidate.starts_with(Path::new(dir)))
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
        let text = "Opened `https://github.com/CremboC/halicarnassus/pull/42`.\n\
                    See [diff](https://github.com/CremboC/halicarnassus/pull/42/files) and \
                    https://github.com/cli/cli/pull/9000#issuecomment-1, \
                    ignoring https://github.com/cli/cli/issues/10.";
        let got: Vec<String> = extract_pr_urls(text).into_iter().map(|k| k.to_string()).collect();
        assert_eq!(got, ["CremboC/halicarnassus#42", "cli/cli#9000"]);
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
        repos.insert("/src/app".into(), "acme/app".into());
        repos.insert("/src/other".into(), "acme/other".into());

        // Claude Code worktree: thread.cwd is main checkout, location is inside .claude/worktrees.
        let wt_loc = WorkLocation {
            dir: "/src/app/.claude/worktrees/fix-ci".into(),
            checkout: Some("/src/app/.claude/worktrees/fix-ci".into()),
            branch: Some("fix-ci".into()),
            commit: None,
            worktree: true,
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
        };
        assert!(!branch_matches("/src/unprobed", &unknown_loc, &repos, "acme/app", "fix-ci"));

        let projects = vec![
            Project { path: "/src".into(), name: "src".into(), threads: vec![] },
            Project { path: "/src/other".into(), name: "other".into(), threads: vec![] },
            Project { path: "/src/app".into(), name: "app".into(), threads: vec![] },
        ];
        // Parent folder `/src` must not falsely match `/src/app`.
        assert_eq!(
            matching_project(&projects, &repos, "acme/app").map(|p| p.name.as_str()),
            Some("app")
        );
        assert!(matching_project(&projects, &repos, "acme/missing").is_none());

        // Multiple checkouts of the same repo return None so the picker is shown.
        repos.insert("/src/app-2".into(), "acme/app".into());
        let two = vec![
            Project { path: "/src/app".into(), name: "app".into(), threads: vec![] },
            Project { path: "/src/app-2".into(), name: "app-2".into(), threads: vec![] },
        ];
        assert!(matching_project(&two, &repos, "acme/app").is_none());
        assert_eq!(matching_projects(&two, &repos, "acme/app").len(), 2);

        // Worktree thread cwd under an already-probed main checkout is skipped.
        let probed: HashSet<String> = ["/src/app".into()].into_iter().collect();
        let threads = vec![ThreadSummary {
            id: "t1".into(),
            title: None,
            cwd: "/src/app/.claude/worktrees/pr-1".into(),
            status: ThreadStatus::Idle,
            updated_at: 0,
            needs_input: false,
            plugin_source: None,
            parent: None,
        }];
        assert!(unprobed_folders(&[], &threads, &probed).is_empty());
    }
}
