//! Just enough git to say where a thread works: which checkout a folder is
//! in, its branch, and whether it's a linked worktree. Read from the `.git`
//! files (no `git` process), so it's cheap enough to do after every tool call.
//! Making a worktree, and [`snapshot`], do run `git`.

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

/// A checkout's state at one moment: its commit, and whether files differed
/// from it. Enough to see later what a turn changed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    /// The checkout's top folder.
    pub root: PathBuf,
    /// HEAD's full commit id.
    pub commit: String,
    /// Files differed from it (untracked ones included).
    pub dirty: bool,
}

/// The state of the checkout `dir` is in; `None` outside one, or before its
/// first commit. Runs `git` twice, so not on the main thread. It takes no
/// locks, so it can't get in the way of git commands running meanwhile.
pub fn snapshot(dir: &Path) -> Option<Snapshot> {
    let root = checkout(dir)?.root;
    let run = |args: &[&str]| {
        let out = git_in(&root).arg("--no-optional-locks").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let commit = run(&["rev-parse", "--verify", "HEAD"])?;
    let dirty = !run(&["status", "--porcelain"])?.is_empty();
    Some(Snapshot { root, commit, dirty })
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
        // No `commondir`: a whole repository kept elsewhere (a submodule's
        // `<super>/.git/modules/<name>`, `git init --separate-git-dir`), so
        // this checkout is its main one.
        let main = match std::fs::read_to_string(gitdir.join("commondir")) {
            Ok(rel) => {
                let common = gitdir.join(rel.trim());
                let common = common.canonicalize().unwrap_or(common);
                // A bare repository has no main checkout.
                common
                    .file_name()
                    .is_some_and(|n| n == ".git")
                    .then(|| common.parent().map(Path::to_path_buf))
                    .flatten()
            }
            Err(_) => Some(root.to_path_buf()),
        };
        (gitdir, main)
    };
    let head = std::fs::read_to_string(gitdir.join("HEAD")).unwrap_or_default();
    let head = head.trim();
    let (branch, commit) = match head.strip_prefix("ref:") {
        Some(name) => {
            let name = name.trim();
            (Some(name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()), None)
        }
        None if !head.is_empty() => (None, Some(head.chars().take(7).collect())),
        None => (None, None),
    };
    Some(Checkout { root: root.to_path_buf(), branch, commit, main })
}

/// Where a new worktree called `name` of the repository with main checkout
/// `main` goes: `<main>/.hal/worktrees/<name>`.
pub fn worktree_path(main: &Path, name: &str) -> PathBuf {
    worktrees_folder(main).join(name)
}

/// The folder new worktrees of the repository with main checkout `main` go
/// in (see [`worktree_path`]).
pub fn worktrees_folder(main: &Path) -> PathBuf {
    main.join(".hal/worktrees")
}

/// A new worktree to make: checked, not made yet (see [`new_worktree`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWorktree {
    /// The main checkout of the repository it's a worktree of.
    pub main: PathBuf,
    /// Its name, for the branch and the folder.
    pub name: String,
}

/// The new worktree `name` (trimmed) of the repository `from` is in. Errors
/// if the name won't do, `from` isn't in a git repository with a main
/// checkout, or [`worktree_path`] is taken. Reads the disk, so not on the
/// main thread.
pub fn new_worktree(from: &Path, name: &str) -> Result<NewWorktree, String> {
    let name = name.trim();
    check_worktree_name(name)?;
    let main = checkout(from).and_then(|c| c.main).ok_or_else(|| {
        format!("{} isn't in a git repository with a main checkout.", from.display())
    })?;
    let path = worktree_path(&main, name);
    if path.exists() {
        return Err(format!("{} already exists.", path.display()));
    }
    Ok(NewWorktree { main, name: name.to_owned() })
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

/// A branch name made from the start of a message: its first few words,
/// lowercase, joined by dashes ("Fix the sidebar's scroll jump" →
/// "fix-the-sidebars-scroll-jump"). "thread" if nothing's left.
pub fn name_from(text: &str) -> String {
    slug(text, 5, 32).unwrap_or_else(|| "thread".to_owned())
}

/// A branch name made from a thread's title, all of it as far as it goes
/// ("Compact Thread Before Cache Expiry" →
/// "compact-thread-before-cache-expiry"). `None` if no word's left (a title
/// in another script, say).
pub fn name_from_title(title: &str) -> Option<String> {
    slug(title, 6, 48)
}

/// Up to `max_words` ASCII words of `text`, lowercase, joined by dashes,
/// within `max_len` bytes. Apostrophes join a word ("sidebar's" →
/// "sidebars"); anything else not a letter or digit splits words.
fn slug(text: &str, max_words: usize, max_len: usize) -> Option<String> {
    let mut name = String::new();
    let words = text
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '\'' | '’'))
        .map(|w| w.replace(['\'', '’'], ""))
        .filter(|w| !w.is_empty())
        .take(max_words);
    for word in words {
        if !name.is_empty() && name.len() + 1 + word.len() > max_len {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.extend(word.chars().take(max_len).map(|c| c.to_ascii_lowercase()));
    }
    (!name.is_empty()).then_some(name)
}

/// Whether the repository with main checkout `main` has a branch `name`
/// (loose or packed), or branches under `name/`, which would stop git
/// making one called `name`. Reads files only.
fn branch_exists(main: &Path, name: &str) -> bool {
    let git = main.join(".git");
    let full = format!("refs/heads/{name}");
    git.join(&full).exists()
        || std::fs::read_to_string(git.join("packed-refs")).is_ok_and(|refs| {
            refs.lines().filter_map(|l| l.split_once(' ')).any(|(_, r)| {
                r.strip_prefix(full.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        })
}

/// Find a free name for both the worktree folder and its branch, adding a
/// numeric suffix when necessary.
pub fn free_worktree_name(main: &Path, base: &str) -> String {
    (1..)
        .map(|n| if n == 1 { base.to_owned() } else { format!("{base}-{n}") })
        .find(|name| !worktree_path(main, name).exists() && !branch_exists(main, name))
        .unwrap_or_else(|| base.to_owned())
}

/// A worktree [`add_worktree`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedWorktree {
    /// Its folder.
    pub path: PathBuf,
    /// The commit its branch started at, when the branch was made for it
    /// (`None` when an existing branch was checked out). Tells a fresh
    /// worktree from a merged one ([`crate::worktree_status`]).
    pub created_at: Option<gix::ObjectId>,
}

/// Make the worktree `name` of the repository whose main checkout is `main`,
/// at [`worktree_path`], on branch `name`: a new branch from the main
/// checkout's HEAD, or the existing branch of that name. Runs `git`, so call
/// it off the main thread.
pub fn add_worktree(main: &Path, name: &str) -> Result<AddedWorktree, String> {
    check_worktree_name(name)?;
    let path = worktree_path(main, name);
    if path.exists() {
        return Err(format!("{} already exists.", path.display()));
    }
    let git = |args: &[&str]| git_in(main).args(args).output();
    let exists = git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")])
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
    let created_at = if exists {
        None
    } else {
        git_in(&path)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                gix::ObjectId::from_hex(String::from_utf8_lossy(&out.stdout).trim().as_bytes()).ok()
            })
    };
    Ok(AddedWorktree { path, created_at })
}

/// `git -C dir`, free of `GIT_*` variables the app may have been started
/// with, which would point it at another repository.
fn git_in(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(std::process::Stdio::null());
    cmd
}

/// Keep `.hal/worktrees/` out of `git status` in the main checkout, through
/// the repository's own `info/exclude` (not the committed `.gitignore`), unless
/// it's already ignored. Runs `git`, so call it off the main thread.
pub fn exclude_worktrees(main: &Path) {
    let ignored = git_in(main)
        .args(["check-ignore", "-q", ".hal/worktrees/"])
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
    text.push_str("/.hal/worktrees/\n");
    if let Some(dir) = exclude.parent()
        && let Err(err) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&exclude, text))
    {
        log!("[git] couldn't update {}: {err}", exclude.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success();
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
    fn a_snapshot_has_the_commit_and_whether_files_changed() {
        let (tmp, main) = repo();
        std::fs::create_dir_all(main.join("sub")).unwrap();
        let clean = snapshot(&main.join("sub")).unwrap();
        assert_eq!((clean.root.as_path(), clean.dirty), (main.as_path(), false));
        assert_eq!(clean.commit.len(), 40, "{}", clean.commit);
        // A new file counts, untracked as it is.
        std::fs::write(main.join("new.txt"), "x").unwrap();
        let dirty = snapshot(&main).unwrap();
        assert_eq!((dirty.commit, dirty.dirty), (clean.commit, true));
        // Outside a checkout, or before its first commit: nothing.
        assert_eq!(snapshot(&tmp.0), None);
        let empty = tmp.0.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        git(&empty, &["init", "-q"]);
        assert_eq!(snapshot(&empty), None);
    }

    #[test]
    fn reads_branch_and_worktree() {
        let (_tmp, main) = repo();
        std::fs::create_dir_all(main.join("sub")).unwrap();
        let co = checkout(&main.join("sub")).unwrap();
        assert_eq!(co.root, main);
        assert_eq!(co.branch.as_deref(), Some("main"));
        assert!(!co.is_linked());

        let wt = add_worktree(&main, "feature").unwrap().path;
        assert_eq!(wt, main.join(".hal/worktrees/feature"));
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
        let other = add_worktree(&main, "other").unwrap().path;
        assert_eq!(checkout(&other).unwrap().branch.as_deref(), Some("other"));

        git(&wt, &["checkout", "-q", "--detach"]);
        let co = checkout(&wt).unwrap();
        assert_eq!(co.branch, None);
        assert_eq!(co.commit.as_ref().map(String::len), Some(7));
    }

    #[test]
    fn a_new_worktree_is_checked_before_it_is_made() {
        let (tmp, main) = repo();
        std::fs::create_dir_all(main.join("sub")).unwrap();
        // From anywhere in the repository, with the name trimmed.
        assert_eq!(
            new_worktree(&main.join("sub"), " feature "),
            Ok(NewWorktree { main: main.clone(), name: "feature".to_owned() })
        );
        // From a worktree: the main checkout's.
        let wt = add_worktree(&main, "feature").unwrap().path;
        assert_eq!(new_worktree(&wt, "other").map(|n| n.main), Ok(main.clone()));
        // Taken, a bad name, or not in a repository.
        assert_eq!(
            new_worktree(&main, "feature"),
            Err(format!("{} already exists.", wt.display()))
        );
        assert!(new_worktree(&main, "a/b").is_err());
        assert_eq!(
            new_worktree(&tmp.0, "x"),
            Err(format!("{} isn't in a git repository with a main checkout.", tmp.0.display()))
        );
    }

    #[test]
    fn submodule_is_its_own_main_checkout() {
        let (_tmp, main) = repo();
        // A submodule's `.git` file points into the superproject's
        // `.git/modules`, which has no `commondir`.
        let modules = main.join(".git/modules/sub");
        std::fs::create_dir_all(&modules).unwrap();
        std::fs::write(modules.join("HEAD"), "ref: refs/heads/dev\n").unwrap();
        let sub = main.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        let co = checkout(&sub).unwrap();
        assert_eq!(co.main.as_deref(), Some(sub.as_path()));
        assert_eq!(co.branch.as_deref(), Some("dev"));
        assert!(!co.is_linked());
    }

    #[test]
    fn outside_git() {
        let tmp = tmp();
        assert_eq!(checkout(&tmp.0), None);
    }

    #[test]
    fn names_from_messages() {
        assert_eq!(
            name_from("Fix the sidebar's scroll jump, please"),
            "fix-the-sidebars-scroll-jump"
        );
        assert_eq!(name_from("Let’s go"), "lets-go");
        assert_eq!(name_from("' ' '"), "thread");
        assert_eq!(name_from("  ✨ "), "thread");
        assert_eq!(
            name_from("Supercalifragilisticexpialidocious-and-more words"),
            "supercalifragilisticexpialidocio"
        );
        assert!(check_worktree_name(&name_from("a/b: c?")).is_ok());
        assert_eq!(
            name_from_title("Compact Thread Before Cache Expiry").as_deref(),
            Some("compact-thread-before-cache-expiry")
        );
        assert_eq!(
            name_from_title("Name new worktrees from the generated thread title").as_deref(),
            Some("name-new-worktrees-from-the-generated")
        );
        assert_eq!(
            name_from_title("Fix T-llbb: don't wait").as_deref(),
            Some("fix-t-llbb-dont-wait")
        );
        assert_eq!(name_from_title("Тема"), None);

        let (_tmp, main) = repo();
        assert_eq!(free_worktree_name(&main, "main"), "main-2");
        assert_eq!(free_worktree_name(&main, "fresh"), "fresh");
        add_worktree(&main, "fresh").unwrap();
        assert_eq!(free_worktree_name(&main, "fresh"), "fresh-2");
        git(&main, &["branch", "packed"]);
        git(&main, &["branch", "nested/one"]);
        assert_eq!(free_worktree_name(&main, "nested"), "nested-2");
        git(&main, &["pack-refs", "--all"]);
        assert_eq!(free_worktree_name(&main, "packed"), "packed-2");
        assert_eq!(free_worktree_name(&main, "nested"), "nested-2");
        assert_eq!(free_worktree_name(&main, "pack"), "pack");
        // Left by Claude Code's own worktree (`worktree-<name>`), folder gone.
        git(&main, &["branch", "worktree-claude"]);
        assert_eq!(free_worktree_name(&main, "claude"), "claude");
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
