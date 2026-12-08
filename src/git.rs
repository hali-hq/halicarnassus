//! Just enough git to say where a thread works: which checkout a folder is
//! in, its branch, and whether it's a linked worktree. Read from the `.git`
//! files (no `git` process), so it's cheap enough to do after every tool call.
//! Read-only checks ([`snapshot`], [`exclude_worktrees`], and shared `gix`
//! helpers) run in-process through `gix`; only making a worktree runs `git`.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use gix::bstr::ByteSlice as _;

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

/// Build read-only `gix` open options that ignore inherited `GIT_*`
/// environment variables while preserving user/system config.
fn open_options() -> gix::open::Options {
    let mut opts = gix::open::Options::default();
    opts.permissions.env.git_prefix = gix::sec::Permission::Deny;
    opts.permissions.env.objects = gix::sec::Permission::Deny;
    opts.permissions.config.env = false;
    opts
}

/// Open the git repository at `root` for read-only inspection, ignoring
/// `GIT_*` environment variables the app may have inherited while keeping
/// user/system config (`core.excludesFile`, `HOME`, `XDG_CONFIG_HOME`).
///
/// Note: `gix` captures the process's current working directory on open and
/// prepends `repo.prefix()` to relative pathspecs, so callers passing
/// non-empty pathspecs must anchor them with `:(top)` (or `:(top,literal)`).
pub(crate) fn open_repo_result(root: &Path) -> anyhow::Result<gix::Repository> {
    gix::open_opts(root, open_options()).map_err(Into::into)
}

/// Like [`open_repo_result`], discarding the error.
pub(crate) fn open_repo(root: &Path) -> Option<gix::Repository> {
    open_repo_result(root).ok()
}

/// Whether anything in `repo` differs from `HEAD`: staged changes (HEAD's tree
/// against the index), then unstaged and untracked ones and dirty submodules
/// (the index against the files). Stops at the first. Works before the first
/// commit too (against the empty tree).
pub(crate) fn is_dirty(repo: &gix::Repository) -> anyhow::Result<bool> {
    let head_tree = repo.head_tree_id_or_empty()?;
    let index = repo.index_or_empty()?;
    let mut staged = false;
    let mut pathspec = repo.pathspec(
        false,
        None::<&str>,
        false,
        &gix::index::State::new(repo.object_hash()),
        gix::worktree::stack::state::attributes::Source::IdMapping,
    )?;
    repo.tree_index_status(
        &head_tree,
        &index,
        Some(&mut pathspec),
        gix::status::tree_index::TrackRenames::Disabled,
        |_, _, _| {
            staged = true;
            Ok(std::ops::ControlFlow::Break(()))
        },
    )?;
    if staged {
        return Ok(true);
    }
    let mut changes = repo
        .status(gix::progress::Discard)?
        .untracked_files(gix::status::UntrackedFiles::Collapsed)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .into_index_worktree_iter(Vec::new())?;
    match changes.next() {
        None => Ok(false),
        Some(Ok(_)) => Ok(true),
        Some(Err(err)) => Err(err.into()),
    }
}

/// The branch `refs/remotes/origin/HEAD` points to, if any.
fn origin_head_branch(repo: &gix::Repository) -> Option<String> {
    let reference = repo.find_reference("refs/remotes/origin/HEAD").ok()?;
    match reference.target() {
        gix::refs::TargetRef::Symbolic(name) => name
            .as_bstr()
            .to_str()
            .ok()
            .and_then(|n| n.strip_prefix("refs/remotes/origin/"))
            .map(str::to_owned),
        gix::refs::TargetRef::Object(_) => None,
    }
}

/// The repository's default branch and its tip: the one `origin/HEAD` names,
/// if there's a local branch of that name, else a local `main`, else `master`.
/// Never whatever the main checkout happens to have checked out.
pub(crate) fn default_branch(repo: &gix::Repository) -> Option<(String, gix::ObjectId)> {
    origin_head_branch(repo).into_iter().chain(["main".to_owned(), "master".to_owned()]).find_map(
        |name| {
            let mut r = repo.find_reference(format!("refs/heads/{name}").as_str()).ok()?;
            let tip = r.peel_to_id().ok()?.detach();
            Some((name, tip))
        },
    )
}

/// The repository's default branch name, falling back to `origin/HEAD`'s
/// target or `"main"` when no local default branch exists yet (e.g. an unborn
/// repository).
pub(crate) fn default_branch_name(repo: &gix::Repository) -> String {
    if let Some((name, _)) = default_branch(repo) {
        return name;
    }
    origin_head_branch(repo).unwrap_or_else(|| "main".to_owned())
}

/// Whether `rel` (a `/`-separated path inside `repo`) is ignored as a
/// directory, checking each parent directory first as `git check-ignore` does
/// (anything under an ignored directory is ignored).
fn is_dir_ignored(repo: &gix::Repository, rel: &str) -> Option<bool> {
    let index = repo.index_or_empty().ok()?;
    let mut cache = repo
        .excludes(
            &index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .ok()?;
    let mut cur = PathBuf::new();
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        cur.push(part);
        if cache.at_path(&cur, Some(gix::index::entry::Mode::DIR)).ok()?.is_excluded() {
            return Some(true);
        }
    }
    Some(false)
}

/// The state of the checkout `dir` is in; `None` outside one, or before its
/// first commit. Walks the worktree with `gix`, so not on the main thread.
/// Read-only: takes no locks and runs no `git` process.
pub fn snapshot(dir: &Path) -> Option<Snapshot> {
    let root = checkout(dir)?.root;
    let repo = open_repo(&root)?;
    let commit = repo.head_id().ok()?.to_string();
    let dirty = is_dirty(&repo).ok()?;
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
    let exists = open_repo(main).is_some_and(|repo| {
        repo.find_reference(format!("refs/heads/{name}").as_str())
            .ok()
            .and_then(|mut r| r.peel_to_id().ok())
            .is_some()
    });
    let path_arg = path.to_string_lossy();
    let args: Vec<&str> = if exists {
        vec!["worktree", "add", &path_arg, name]
    } else {
        vec!["worktree", "add", "-b", name, &path_arg]
    };
    let out = git_in(main).args(&args).output().map_err(|e| format!("Couldn't run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git worktree add failed: {}", err.trim()));
    }
    exclude_worktrees(main);
    let created_at = if exists {
        None
    } else {
        open_repo(&path).and_then(|r| r.head_id().ok().map(gix::Id::detach))
    };
    Ok(AddedWorktree { path, created_at })
}

/// Forget worktrees of the repository with main checkout `main` whose
/// folders were deleted (`git worktree prune`), so one can be added at the
/// same path again. Best effort: `add_worktree` says what's wrong if it
/// still can't. Runs git: not on the main thread.
pub fn prune_worktrees(main: &Path) {
    match git_in(main).args(["worktree", "prune"]).output() {
        Ok(out) if !out.status.success() => {
            log!("[git] worktree prune: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(_) => {}
        Err(err) => log!("[git] couldn't run git worktree prune: {err}"),
    }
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
/// it's already ignored. Reads the disk with `gix`, so call it off the main
/// thread.
pub fn exclude_worktrees(main: &Path) {
    let repo = open_repo(main);
    if repo.as_ref().and_then(|r| is_dir_ignored(r, ".hal/worktrees")) == Some(true) {
        return;
    }
    let exclude = repo
        .as_ref()
        .map_or_else(|| main.join(".git"), |r| r.common_dir().to_owned())
        .join("info")
        .join("exclude");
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
pub(crate) mod tests {
    use super::*;

    /// Run git in `dir` as a test author, which must succeed.
    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A temporary folder, removed when dropped.
    pub(crate) struct Tmp(pub(crate) PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    pub(crate) fn tmp() -> Tmp {
        let dir = std::env::temp_dir().join(format!("hal-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dunce::canonicalize(&dir).unwrap())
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
    #[cfg_attr(windows, ignore = "std canonicalize gives verbatim paths on Windows (#533)")]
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
    #[cfg_attr(windows, ignore = "std canonicalize gives verbatim paths on Windows (#533)")]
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

    #[test]
    fn open_options_deny_git_env_overrides() {
        let opts = open_options();
        assert_eq!(opts.permissions.env.git_prefix, gix::sec::Permission::Deny);
        assert_eq!(opts.permissions.env.objects, gix::sec::Permission::Deny);
        assert!(!opts.permissions.config.env);
        assert_eq!(opts.permissions.env.home, gix::sec::Permission::Allow);
        assert!(opts.permissions.config.user);
    }

    #[test]
    fn snapshot_matches_git_cli_across_states() {
        let (_tmp, main) = repo();
        let cli_snapshot = |dir: &Path| -> Option<(String, bool)> {
            let head = git_in(dir).args(["rev-parse", "--verify", "HEAD"]).output().ok()?;
            if !head.status.success() {
                return None;
            }
            let status = git_in(dir).args(["status", "--porcelain"]).output().ok()?;
            assert!(status.status.success());
            Some((
                String::from_utf8_lossy(&head.stdout).trim().to_owned(),
                !status.stdout.is_empty(),
            ))
        };
        let check = |dir: &Path, label: &str| {
            let got = snapshot(dir).map(|s| (s.commit, s.dirty));
            assert_eq!(got, cli_snapshot(dir), "{label}");
        };

        // Initial clean commit.
        std::fs::write(main.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(main.join("tracked.txt"), "one\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "files"]);
        check(&main, "clean");

        // Ignored file leaves checkout clean.
        std::fs::write(main.join("ignored.log"), "noise\n").unwrap();
        check(&main, "ignored file");
        assert!(!snapshot(&main).unwrap().dirty);

        // Unstaged modification.
        std::fs::write(main.join("tracked.txt"), "two\n").unwrap();
        check(&main, "unstaged edit");
        assert!(snapshot(&main).unwrap().dirty);

        // Staged-only change (index differs from HEAD, matches worktree).
        git(&main, &["add", "tracked.txt"]);
        check(&main, "staged edit");
        assert!(snapshot(&main).unwrap().dirty);

        // Reset back to clean, then delete a tracked file.
        git(&main, &["reset", "-q", "--hard"]);
        check(&main, "clean after reset");
        std::fs::remove_file(main.join("tracked.txt")).unwrap();
        check(&main, "deleted tracked file");
        assert!(snapshot(&main).unwrap().dirty);
        git(&main, &["checkout", "-q", "--", "tracked.txt"]);

        // Detached HEAD.
        git(&main, &["checkout", "-q", "--detach"]);
        check(&main, "detached clean");
        std::fs::write(main.join("untracked.txt"), "hi\n").unwrap();
        check(&main, "detached untracked");
        std::fs::remove_file(main.join("untracked.txt")).unwrap();
        git(&main, &["checkout", "-q", "main"]);

        // Linked worktree (clean then dirty).
        let wt = add_worktree(&main, "snap-wt").unwrap().path;
        check(&wt, "worktree clean");
        assert!(!snapshot(&wt).unwrap().dirty);
        std::fs::write(wt.join("tracked.txt"), "wt\n").unwrap();
        check(&wt, "worktree dirty");
        assert!(snapshot(&wt).unwrap().dirty);
    }

    #[test]
    fn exclude_worktrees_respects_existing_ignores_and_is_idempotent() {
        // 1. Unignored repo: appends once and is idempotent on repeat.
        let (_tmp1, main1) = repo();
        let exclude1 = main1.join(".git/info/exclude");
        exclude_worktrees(&main1);
        let first = std::fs::read_to_string(&exclude1).unwrap();
        assert!(first.contains("/.hal/worktrees/\n"), "{first}");
        exclude_worktrees(&main1);
        assert_eq!(std::fs::read_to_string(&exclude1).unwrap(), first);

        // 2. Parent `.hal/` ignored in `.gitignore`: leaves `info/exclude` untouched.
        let (_tmp2, main2) = repo();
        std::fs::write(main2.join(".gitignore"), ".hal/\n").unwrap();
        let exclude2 = main2.join(".git/info/exclude");
        let before2 = std::fs::read_to_string(&exclude2).unwrap_or_default();
        exclude_worktrees(&main2);
        assert_eq!(std::fs::read_to_string(&exclude2).unwrap_or_default(), before2);

        // 3. `.hal/worktrees/` directly ignored in `.gitignore`: leaves `info/exclude` untouched.
        let (_tmp3, main3) = repo();
        std::fs::write(main3.join(".gitignore"), ".hal/worktrees/\n").unwrap();
        let exclude3 = main3.join(".git/info/exclude");
        let before3 = std::fs::read_to_string(&exclude3).unwrap_or_default();
        exclude_worktrees(&main3);
        assert_eq!(std::fs::read_to_string(&exclude3).unwrap_or_default(), before3);

        // 4. Negated rule (`!.hal/worktrees/`): NOT ignored, so `info/exclude` is updated.
        let (_tmp4, main4) = repo();
        std::fs::write(main4.join(".gitignore"), ".hal/*\n!.hal/worktrees/\n").unwrap();
        let exclude4 = main4.join(".git/info/exclude");
        exclude_worktrees(&main4);
        assert!(
            std::fs::read_to_string(&exclude4).unwrap().contains("/.hal/worktrees/\n"),
            "negated rule should not skip exclude"
        );
    }
}
