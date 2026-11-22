//! Just enough git to say where a thread works: which checkout a folder is
//! in, its branch, and whether it's a linked worktree. Read from the `.git`
//! files (no `git` process), so it's cheap enough to do after every tool call.
//! Making a worktree does run `git`.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// The git checkout a folder is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    /// Its top folder (the one holding `.git`).
    pub root: PathBuf,
    /// The branch checked out; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// The short commit id, when HEAD is detached.
    pub commit: Option<String>,
    /// The main checkout of the repository: `root` itself unless this is a
    /// linked worktree. `None` for a worktree of a bare repository.
    pub main: Option<PathBuf>,
}

impl Checkout {
    /// A linked worktree (`git worktree add`), not the main checkout.
    pub fn is_linked(&self) -> bool {
        self.main.as_deref() != Some(self.root.as_path())
    }
}

/// The checkout `dir` is in, if any.
pub fn checkout(dir: &Path) -> Option<Checkout> {
    let root = dir.ancestors().find(|d| d.join(".git").exists())?;
    let dot_git = root.join(".git");
    let (gitdir, main) = if dot_git.is_dir() {
        (dot_git, Some(root.to_path_buf()))
    } else {
        // A linked worktree's `.git` is a file naming
        // `<repo>/.git/worktrees/<name>`, whose `commondir` leads back to
        // `<repo>/.git`.
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = root.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
        let common = match std::fs::read_to_string(gitdir.join("commondir")) {
            Ok(rel) => gitdir.join(rel.trim()),
            // Older git: `<repo>/.git/worktrees/<name>`.
            Err(_) => gitdir.parent().and_then(Path::parent)?.to_path_buf(),
        };
        let common = common.canonicalize().unwrap_or(common);
        // A bare repository has no main checkout.
        let main = common
            .file_name()
            .is_some_and(|n| n == ".git")
            .then(|| common.parent().map(Path::to_path_buf))
            .flatten();
        (gitdir, main)
    };
    let head = std::fs::read_to_string(gitdir.join("HEAD")).unwrap_or_default();
    let head = head.trim();
    let (branch, commit) = match head.strip_prefix("ref:") {
        Some(name) => {
            let name = name.trim();
            (
                Some(name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()),
                None,
            )
        }
        None if !head.is_empty() => (None, Some(head.chars().take(7).collect())),
        None => (None, None),
    };
    Some(Checkout {
        root: root.to_path_buf(),
        branch,
        commit,
        main,
    })
}

/// Where a new worktree called `name` of the repository with main checkout
/// `main` goes: `<main>/.claude/worktrees/<name>`, where Claude Code keeps
/// its own.
pub fn worktree_path(main: &Path, name: &str) -> PathBuf {
    main.join(".claude").join("worktrees").join(name)
}

/// Whether `name` will do as a branch and a folder name: what
/// `git check-ref-format --branch` takes, kept to one path component.
pub fn check_worktree_name(name: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("“{name}” can't be a branch name: {why}."));
    if name.is_empty() {
        return Err("Give the worktree a name.".to_owned());
    }
    if name.contains('/') {
        return bad("no slashes");
    }
    if name.starts_with('.')
        || name.starts_with('-')
        || name.ends_with('.')
        || name.ends_with(".lock")
    {
        return bad("it can't start with “.” or “-”, or end with “.” or “.lock”");
    }
    if name.contains("..") || name.contains("@{") || name == "@" {
        return bad("no “..” or “@{”");
    }
    if let Some(c) = name.chars().find(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return bad(&if c.is_whitespace() || c.is_control() {
            "no spaces or control characters".to_owned()
        } else {
            format!("no “{c}”")
        });
    }
    Ok(())
}

/// Make the worktree `name` of the repository whose main checkout is `main`,
/// at [`worktree_path`], on branch `name`: a new branch from the main
/// checkout's HEAD, or the existing branch of that name. Runs `git`, so call
/// it off the main thread.
pub fn add_worktree(main: &Path, name: &str) -> Result<PathBuf, String> {
    check_worktree_name(name)?;
    let path = worktree_path(main, name);
    if path.exists() {
        return Err(format!("{} already exists.", path.display()));
    }
    let git = |args: &[&str]| Command::new("git").arg("-C").arg(main).args(args).output();
    let exists = git(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("refs/heads/{name}"),
    ])
    .map_err(|e| format!("Couldn't run git: {e}"))?
    .status
    .success();
    let path_arg = path.to_string_lossy();
    let args: Vec<&str> = if exists {
        vec!["worktree", "add", &path_arg, name]
    } else {
        vec!["worktree", "add", "-b", name, &path_arg]
    };
    let out = git(&args).map_err(|e| format!("Couldn't run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git worktree add failed: {}", err.trim()));
    }
    exclude_worktrees(main);
    Ok(path)
}

/// Keep `.claude/worktrees/` out of `git status` in the main checkout, through
/// the repository's own `info/exclude` (not the committed `.gitignore`), unless
/// it's already ignored.
fn exclude_worktrees(main: &Path) {
    let ignored = Command::new("git")
        .arg("-C")
        .arg(main)
        .args(["check-ignore", "-q", ".claude/worktrees/"])
        .status()
        .is_ok_and(|s| s.success());
    if ignored {
        return;
    }
    let exclude = main.join(".git").join("info").join("exclude");
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("/.claude/worktrees/\n");
    if let Some(dir) = exclude.parent()
        && let Err(err) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&exclude, text))
    {
        eprintln!("[git] couldn't update {}: {err}", exclude.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A temporary folder, removed when dropped.
    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp() -> Tmp {
        let dir = std::env::temp_dir().join(format!("hal-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir.canonicalize().unwrap())
    }

    fn repo() -> (Tmp, PathBuf) {
        let tmp = tmp();
        let main = tmp.0.join("repo");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        (tmp, main)
    }

    #[test]
    fn reads_branch_and_worktree() {
        let (_tmp, main) = repo();
        std::fs::create_dir_all(main.join("sub")).unwrap();
        let co = checkout(&main.join("sub")).unwrap();
        assert_eq!(co.root, main);
        assert_eq!(co.branch.as_deref(), Some("main"));
        assert!(!co.is_linked());

        let wt = add_worktree(&main, "feature").unwrap();
        assert_eq!(wt, main.join(".claude/worktrees/feature"));
        let co = checkout(&wt).unwrap();
        assert_eq!(co.branch.as_deref(), Some("feature"));
        assert_eq!(co.main.as_deref(), Some(main.as_path()));
        assert!(co.is_linked());
        // The worktree folder doesn't show up in the main checkout's status.
        let status = Command::new("git")
            .arg("-C")
            .arg(&main)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");

        // Taken: the folder exists.
        assert!(add_worktree(&main, "feature").is_err());
        // An existing branch is checked out rather than made.
        git(&main, &["branch", "other"]);
        let other = add_worktree(&main, "other").unwrap();
        assert_eq!(checkout(&other).unwrap().branch.as_deref(), Some("other"));

        git(&wt, &["checkout", "-q", "--detach"]);
        let co = checkout(&wt).unwrap();
        assert_eq!(co.branch, None);
        assert_eq!(co.commit.as_ref().map(String::len), Some(7));
    }

    #[test]
    fn outside_git() {
        let tmp = tmp();
        assert_eq!(checkout(&tmp.0), None);
    }

    #[test]
    fn worktree_names() {
        assert!(check_worktree_name("fix-the-thing").is_ok());
        assert!(check_worktree_name("T-h1jb").is_ok());
        for bad in ["", "a/b", "a b", ".x", "x.lock", "a..b", "-x", "a:b"] {
            assert!(check_worktree_name(bad).is_err(), "{bad}");
        }
    }
}
