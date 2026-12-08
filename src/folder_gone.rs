//! A thread whose folder is gone: a worktree removed after its branch was
//! merged, say, or a folder deleted. Before a session starts there the
//! thread checks (off the main thread, see [`check`]); if it's gone, its
//! messages wait and a notice offers what can be done instead: make the
//! worktree again, or carry on in the repository's main checkout (or
//! wherever [`crate::app_state::live_folder`] would go).

use std::path::{Component, Path, PathBuf};

use crate::git;

/// What a thread whose folder is gone can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// It was a worktree of the app's (`<main>/.hal/worktrees/<name>`):
    /// the main checkout and the name, to make it again.
    pub recreate: Option<(PathBuf, String)>,
    /// A folder that's there to carry on in.
    pub elsewhere: Option<PathBuf>,
}

/// The `item-meta` keys of the notice that says a thread's folder is gone,
/// while it waits for a choice: the worktree's name, when it can be made
/// again, and the folder it can carry on in.
pub const RECREATE_META: &str = "hal.folder-gone.recreate";
pub const CONTINUE_META: &str = "hal.folder-gone.continue";

/// `None` while `cwd` is there; otherwise what can be done. Reads the disk:
/// not on the main thread.
pub fn check(cwd: &Path) -> Option<Options> {
    if cwd.is_dir() {
        return None;
    }
    let main = git::checkout(cwd).and_then(|c| c.main).filter(|main| main.is_dir());
    let recreate = main.and_then(|main| worktree_name(&main, cwd).map(|name| (main, name)));
    let elsewhere = crate::app_state::live_folder(cwd.to_path_buf(), None);
    let elsewhere = (elsewhere != cwd && elsewhere.is_dir()).then_some(elsewhere);
    Some(Options { recreate, elsewhere })
}

/// The name of the app's worktree `cwd` is, if it's one of `main`'s:
/// `<main>/.hal/worktrees/<name>` exactly (not a folder inside it).
fn worktree_name(main: &Path, cwd: &Path) -> Option<String> {
    let rest = cwd.strip_prefix(git::worktrees_folder(main)).ok()?;
    let mut parts = rest.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) => name.to_str().map(str::to_owned),
        _ => None,
    }
}

/// The notice's text.
pub fn notice(cwd: &Path, options: &Options) -> String {
    let what = match &options.recreate {
        Some((_, name)) => format!("The worktree {name} this thread worked in is gone"),
        None => format!("The folder this thread worked in, {}, is gone", cwd.display()),
    };
    format!("{what}. {}", choices(options))
}

/// The notice's text when making the worktree again failed with `err`:
/// git's last line says why (`fatal: …`); the lines before it are progress.
pub fn failed_notice(err: &str, options: &Options) -> String {
    let last = err.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or(err);
    let err = last.strip_prefix("fatal: ").unwrap_or(last).trim_end_matches('.');
    format!("Couldn't make the worktree again: {err}. {}", choices(options))
}

/// What the notice asks the user to do.
fn choices(options: &Options) -> &'static str {
    match (&options.recreate, &options.elsewhere) {
        (Some(_), Some(_)) => {
            "Make the worktree again, or carry on in the main checkout; your message waits \
             until then."
        }
        (Some(_), None) => "Make the worktree again; your message waits until then.",
        (None, Some(_)) => "Carry on in another folder; your message waits until then.",
        (None, None) => "Move the thread to another folder; your message waits until then.",
    }
}

/// Make the app's worktree `name` of `main` again, at the same path: from
/// its branch if it's still there, else a new branch off what the main
/// checkout has out. Git still lists a worktree whose folder was deleted,
/// so stale entries are pruned first. Runs git: not on the main thread.
pub fn recreate(main: &Path, name: &str) -> Result<git::AddedWorktree, String> {
    git::prune_worktrees(main);
    git::add_worktree(main, name)
}

/// Repositories for tests here and in the thread's.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A commit in `dir`, by a made-up author.
    pub(crate) fn commit(dir: &Path, message: &str) {
        let who = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        let args: Vec<&str> =
            who.into_iter().chain(["commit", "-q", "--allow-empty", "-m", message]).collect();
        git(dir, &args);
    }

    /// A temporary folder, removed when dropped.
    pub(crate) struct Temp(pub(crate) PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A repository with one commit at `<temp>/repo`, canonical (`/tmp` is
    /// `/private/tmp`).
    pub(crate) fn repo() -> (Temp, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("hal-folder-gone-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = Temp(dunce::canonicalize(&tmp).unwrap());
        let main = dir.0.join("repo");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        commit(&main, "a");
        (dir, main)
    }

    /// `<main>/.hal/worktrees/<name>` made on branch `name`, then deleted
    /// by hand: git still lists it, and the branch stays.
    pub(crate) fn removed_worktree(main: &Path, name: &str) -> PathBuf {
        crate::git::add_worktree(main, name).unwrap();
        let path = crate::git::worktree_path(main, name);
        std::fs::remove_dir_all(&path).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use std::process::Command;

    #[test]
    fn worktree_names() {
        let main = Path::new("/r");
        assert_eq!(worktree_name(main, Path::new("/r/.hal/worktrees/fix")), Some("fix".into()));
        assert_eq!(worktree_name(main, Path::new("/r/.hal/worktrees/fix/src")), None);
        assert_eq!(worktree_name(main, Path::new("/r/src")), None);
        assert_eq!(worktree_name(main, Path::new("/r/.hal/worktrees")), None);
    }

    #[test]
    fn there_is_not_gone() {
        let (_dir, main) = repo();
        assert_eq!(check(&main), None);
    }

    #[test]
    fn gone_worktree_offers_both() {
        let (_dir, main) = repo();
        let gone = git::worktree_path(&main, "fix");
        let options = check(&gone).unwrap();
        assert_eq!(options.recreate, Some((main.clone(), "fix".to_owned())));
        assert_eq!(options.elsewhere, Some(main));
    }

    #[test]
    fn gone_plain_folder_offers_where_it_would_go() {
        let (_dir, main) = repo();
        let options = check(&main.join("deleted")).unwrap();
        assert_eq!(options.recreate, None);
        assert_eq!(options.elsewhere, Some(main));
    }

    #[test]
    fn recreate_from_the_branch_left_behind() {
        let (_dir, main) = repo();
        git::add_worktree(&main, "fix").unwrap();
        let path = git::worktree_path(&main, "fix");
        commit(&path, "on fix");
        // Removed by hand: git still lists it.
        std::fs::remove_dir_all(&path).unwrap();
        recreate(&main, "fix").unwrap();
        assert_eq!(git::checkout(&path).and_then(|c| c.branch), Some("fix".into()));
        let log = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "on fix");
    }

    #[test]
    fn recreate_with_a_new_branch_once_it_was_deleted() {
        let (_dir, main) = repo();
        git::add_worktree(&main, "fix").unwrap();
        let path = git::worktree_path(&main, "fix");
        git(&main, &["worktree", "remove", path.to_str().unwrap()]);
        git(&main, &["branch", "-D", "fix"]);
        recreate(&main, "fix").unwrap();
        assert_eq!(git::checkout(&path).and_then(|c| c.branch), Some("fix".into()));
    }
}

#[cfg(test)]
mod failing {
    use super::testing::*;
    use super::*;

    #[test]
    fn recreate_fails_while_the_branch_is_out_elsewhere() {
        let (dir, main) = repo();
        let gone = removed_worktree(&main, "fix");
        // The branch is checked out in another worktree now.
        crate::git::prune_worktrees(&main);
        let other = dir.0.join("other");
        git(&main, &["worktree", "add", other.to_str().unwrap(), "fix"]);
        let err = recreate(&main, "fix").unwrap_err();
        assert!(err.contains("fix"), "{err}");
        assert!(!gone.exists());
        let text = failed_notice(&err, &check(&gone).unwrap());
        assert!(text.starts_with("Couldn't make the worktree again: 'fix' is"), "{text}");
        assert!(text.ends_with("your message waits until then."), "{text}");
    }

    #[test]
    fn no_recreate_once_the_main_checkout_is_gone() {
        let (dir, main) = repo();
        let gone = removed_worktree(&main, "fix");
        std::fs::remove_dir_all(&main).unwrap();
        let options = check(&gone).unwrap();
        assert_eq!(options.recreate, None);
        // The nearest folder left.
        assert_eq!(options.elsewhere, Some(dir.0.clone()));
    }

    #[test]
    fn no_recreate_for_a_folder_the_app_didnt_make() {
        let (_dir, main) = repo();
        for gone in [main.join("deleted"), main.join(".claude/worktrees/fix")] {
            let options = check(&gone).unwrap();
            assert_eq!(options.recreate, None, "{}", gone.display());
            assert_eq!(options.elsewhere, Some(main.clone()));
        }
        // Inside an app worktree, not the worktree itself.
        let options = check(&main.join(".hal/worktrees/fix/src")).unwrap();
        assert_eq!(options.recreate, None);
    }
}
