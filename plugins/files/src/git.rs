//! Asking git about the folder shown: its repository's worktrees, and what
//! its branch changed. Pure: the plugin runs the commands (as the user, in
//! the folder shown) and hands the output here.
//!
//! What counts as changed is what the Changes panel shows for a branch of its
//! own: everything since the branch left the main checkout's branch,
//! committed or not, new files included (`git diff <merge-base>`). On the
//! main checkout's branch nothing is marked.

use std::collections::BTreeMap;

/// The repository's worktrees, the main checkout first.
pub const WORKTREES: [&str; 4] = ["git", "worktree", "list", "--porcelain"];

/// The branch's changes, relative to the folder it runs in. Optional `$1` is
/// the main checkout's branch (when already known from [`WORKTREES`]); when
/// empty, it asks git for the worktrees. Prints nothing outside git, or on
/// the main checkout's branch. stderr is dropped: the plugin's output merges
/// it in, where a warning would read as a path.
pub const CHANGES: &str = r#"
info=$(git rev-parse --is-inside-work-tree --abbrev-ref HEAD 2>/dev/null) || exit 0
case "$info" in
  "true
"*) head=${info#true
} ;;
  *) exit 0 ;;
esac
main=$1
if [ -z "$main" ]; then
  wt=$(git worktree list --porcelain 2>/dev/null) || exit 0
  bare=""
  while IFS= read -r line; do
    case "$line" in
      bare) bare=1 ;;
      "branch refs/heads/"*) main=${line#branch refs/heads/}; break ;;
      "") [ -n "$bare" ] && { bare=""; continue; }; break ;;
    esac
  done <<EOF
$wt
EOF
fi
[ -n "$main" ] && [ "$head" != "$main" ] || exit 0
base=$(git merge-base HEAD "$main" 2>/dev/null) || exit 0
echo "@@STATUS"
git -c core.quotepath=off diff --no-renames --name-status --relative "$base" -- . 2>/dev/null
echo "@@UNTRACKED"
git -c core.quotepath=off ls-files --others --exclude-standard -- . 2>/dev/null | head -n 5000
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// Absolute.
    pub path: String,
    /// `None` when detached.
    pub branch: Option<String>,
}

impl Worktree {
    /// What the menu calls it: the folder's name.
    pub fn name(&self) -> &str {
        let path = self.path.trim_end_matches('/');
        path.rsplit('/').next().unwrap_or(path)
    }
}

/// Read [`WORKTREES`]' output. Worktrees whose folder is gone (`prunable`)
/// and bare repositories are left out; anything else git said (an error,
/// outside a repository) gives none.
pub fn parse_worktrees(out: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    for block in out.split("\n\n") {
        let mut path = None;
        let mut branch = None;
        let mut skip = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_owned());
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
            } else if line == "bare" || line.starts_with("prunable") {
                skip = true;
            }
        }
        if let Some(path) = path.filter(|_| !skip) {
            list.push(Worktree { path, branch });
        }
    }
    list
}

/// How a row is marked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    #[default]
    None,
    /// New on the branch (added, or not tracked yet).
    Added,
    /// Changed on the branch. Outranks `Added` for a folder holding both.
    Modified,
}

/// Read [`CHANGES`]' output: relative path → mark, for the changed files and
/// every folder holding one (marked by the strongest inside). Deleted files
/// aren't there to mark, so they're left out.
pub fn parse_changes(out: &str) -> BTreeMap<String, Mark> {
    let mut marks = BTreeMap::new();
    let mut section = "";
    for line in out.lines() {
        if let Some(name) = line.strip_prefix("@@") {
            section = name;
            continue;
        }
        let (mark, path) = match section {
            "STATUS" => {
                let Some((status, path)) = line.split_once('\t') else {
                    continue;
                };
                match status.chars().next() {
                    Some('A') => (Mark::Added, path),
                    Some('M' | 'T') => (Mark::Modified, path),
                    _ => continue,
                }
            }
            "UNTRACKED" if !line.is_empty() => (Mark::Added, line),
            _ => continue,
        };
        mark_path(&mut marks, path, mark);
    }
    marks
}

fn mark_path(marks: &mut BTreeMap<String, Mark>, path: &str, mark: Mark) {
    let slot = marks.entry(path.to_owned()).or_default();
    *slot = (*slot).max(mark);
    let mut folder = path;
    while let Some((parent, _)) = folder.rsplit_once('/') {
        let slot = marks.entry(parent.to_owned()).or_default();
        *slot = (*slot).max(mark);
        folder = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_worktrees() {
        let out = "worktree /r/main\nHEAD 1111\nbranch refs/heads/main\n\n\
                   worktree /r/.claude/worktrees/text-blocks\nHEAD 2222\nbranch refs/heads/worktree-text-blocks\nlocked\n\n\
                   worktree /r/wt/detached\nHEAD 3333\ndetached\n\n\
                   worktree /r/wt/gone\nHEAD 4444\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n\n";
        let list = parse_worktrees(out);
        assert_eq!(
            list,
            [
                Worktree { path: "/r/main".into(), branch: Some("main".into()) },
                Worktree {
                    path: "/r/.claude/worktrees/text-blocks".into(),
                    branch: Some("worktree-text-blocks".into())
                },
                Worktree { path: "/r/wt/detached".into(), branch: None },
            ]
        );
        assert_eq!(list[1].name(), "text-blocks");
        assert!(
            parse_worktrees(
                "fatal: not a git repository (or any of the parent directories): .git\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn reads_changes_and_marks_folders() {
        let out = "@@STATUS\nM\tsrc/lib.rs\nA\tsrc/new/a.rs\nD\tsrc/old.rs\nT\tlink\n@@UNTRACKED\nsrc/new/b.rs\ndocs/x.md\n";
        let marks = parse_changes(out);
        let get = |p: &str| marks.get(p).copied().unwrap_or_default();
        assert_eq!(get("src/lib.rs"), Mark::Modified);
        assert_eq!(get("src/new/a.rs"), Mark::Added);
        assert_eq!(get("src/new/b.rs"), Mark::Added);
        assert_eq!(get("src/new"), Mark::Added);
        assert_eq!(get("src"), Mark::Modified);
        assert_eq!(get("docs"), Mark::Added);
        assert_eq!(get("link"), Mark::Modified);
        assert_eq!(get("src/old.rs"), Mark::None);
        assert!(parse_changes("").is_empty());
    }

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn run_changes(dir: &std::path::Path, main: Option<&str>) -> BTreeMap<String, Mark> {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", CHANGES]);
        if let Some(main) = main {
            cmd.args(["sh", main]);
        }
        let out = cmd
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success());
        parse_changes(&String::from_utf8_lossy(&out.stdout))
    }

    #[test]
    fn changes_script_matches_with_and_without_cached_main_branch() {
        let root = std::env::temp_dir().join(format!("hal-files-changes-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();

        // Non-git folder.
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(run_changes(&plain, None).is_empty());
        assert!(run_changes(&plain, Some("main")).is_empty());

        // Unborn repo.
        let unborn = root.join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        run_git(&unborn, &["init", "-q"]);
        std::fs::write(unborn.join("a.txt"), "hi\n").unwrap();
        assert!(run_changes(&unborn, None).is_empty());
        assert!(run_changes(&unborn, Some("main")).is_empty());

        // Main checkout + linked worktree.
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        run_git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("src/lib.rs"), "one\n").unwrap();
        std::fs::write(repo.join("old.txt"), "old\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-qm", "init"]);

        // Bare repo.
        let bare = root.join("bare.git");
        run_git(&root, &["clone", "--bare", "-q", repo.to_str().unwrap(), bare.to_str().unwrap()]);
        assert!(run_changes(&bare, None).is_empty());
        assert!(run_changes(&bare, Some("main")).is_empty());

        // Main checkout: never marks anything.
        std::fs::write(repo.join("src/lib.rs"), "dirty\n").unwrap();
        assert!(run_changes(&repo, None).is_empty());
        assert!(run_changes(&repo, Some("main")).is_empty());

        // Linked worktree on topic branch.
        let wt = root.join("wt-topic");
        run_git(&repo, &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()]);
        std::fs::write(wt.join("src/lib.rs"), "changed\n").unwrap();
        std::fs::write(wt.join("src/new file.rs"), "added\n").unwrap();
        std::fs::remove_file(wt.join("old.txt")).unwrap();
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-qm", "topic"]);
        std::fs::write(wt.join("src/é.txt"), "untracked\n").unwrap();

        let without_arg = run_changes(&wt, None);
        let with_arg = run_changes(&wt, Some("main"));
        assert_eq!(without_arg, with_arg);
        assert_eq!(with_arg.get("src/lib.rs"), Some(&Mark::Modified));
        assert_eq!(with_arg.get("src/new file.rs"), Some(&Mark::Added));
        assert_eq!(with_arg.get("src/é.txt"), Some(&Mark::Added));
        assert_eq!(with_arg.get("src"), Some(&Mark::Modified));
        assert_eq!(with_arg.get("old.txt"), None);

        // Subdirectory inside linked worktree: paths are relative to it.
        let sub_without = run_changes(&wt.join("src"), None);
        let sub_with = run_changes(&wt.join("src"), Some("main"));
        assert_eq!(sub_without, sub_with);
        assert_eq!(sub_with.get("lib.rs"), Some(&Mark::Modified));
        assert_eq!(sub_with.get("é.txt"), Some(&Mark::Added));

        // Detached HEAD in linked worktree still diffs against `main`.
        run_git(&wt, &["checkout", "-q", "--detach"]);
        assert_eq!(run_changes(&wt, None), run_changes(&wt, Some("main")));
        assert_eq!(run_changes(&wt, Some("main")).get("src/lib.rs"), Some(&Mark::Modified));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
