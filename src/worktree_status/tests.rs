use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{
    Integrations, Job, Need, Outcome, Statuses, WorktreeStatus,
    probe::{self, HeadState, Provenance},
};

/// A temporary folder, removed when dropped.
struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        // No background maintenance: it would come and go in `.git/objects` mid-test.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) {
    write(dir, file, text);
    git(dir, &["add", "-f", file]);
    git(dir, &["commit", "-q", "-m", message]);
}

/// A repository on `main` with a few files and `target/` ignored.
fn repo_on(branch: &str) -> (Tmp, PathBuf) {
    let dir = std::env::temp_dir().join(format!("hal-wts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = Tmp(dunce::canonicalize(&dir).unwrap());
    let main = tmp.0.join("repo");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", branch]);
    write(&main, ".gitignore", "target/\n");
    write(&main, "a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
    write(&main, "b.txt", "b\n");
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "start"]);
    (tmp, main)
}

fn repo() -> (Tmp, PathBuf) {
    repo_on("main")
}

/// A new worktree `name` (and branch), as Halicarnassus makes them.
fn worktree(main: &Path, name: &str) -> (PathBuf, Option<Provenance>) {
    let added = crate::git::add_worktree(main, name).unwrap();
    (added.path, added.created_at.map(|created_at| Provenance { created_at }))
}

fn job(root: &Path, branch: &str, need: Need, head: Option<HeadState>) -> Job {
    Job {
        root: root.to_owned(),
        branch: branch.to_owned(),
        need,
        head,
        provenance: None,
        integrations: Integrations::default(),
    }
}

/// A full probe, as for a new worktree.
fn status(root: &Path, branch: &str) -> Option<WorktreeStatus> {
    job(root, branch, Need::Files, None).run().status
}

fn status_with(
    root: &Path,
    branch: &str,
    provenance: Option<Provenance>,
) -> Option<WorktreeStatus> {
    let mut job = job(root, branch, Need::Files, None);
    job.provenance = provenance;
    job.run().status
}

/// Loose objects only (`objects/xx/<rest of the hash>`), so lock and temporary files git
/// leaves there for a moment don't count.
fn loose_objects(main: &Path) -> usize {
    let fanout = |name: &str| name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit());
    let Ok(entries) = std::fs::read_dir(main.join(".git/objects")) else { return 0 };
    entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(fanout))
        .filter_map(|e| std::fs::read_dir(e.path()).ok())
        .flat_map(|files| files.flatten())
        .filter(|f| {
            f.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .count()
}

#[test]
fn a_new_worktree_is_fresh() {
    let (_tmp, main) = repo();
    let (wt, provenance) = worktree(&main, "feature");
    assert!(provenance.is_some(), "a branch made for it");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Fresh));
    // Still fresh after the default branch moves on.
    commit(&main, "c.txt", "c\n", "more on main");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Fresh));
}

#[test]
fn uncommitted_changes_are_unmerged() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    // Untracked.
    write(&wt, "new.txt", "x");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
    // Staged.
    git(&wt, &["add", "new.txt"]);
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
    git(&wt, &["reset", "-q"]);
    std::fs::remove_file(wt.join("new.txt")).unwrap();
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Fresh));
    // Unstaged.
    write(&wt, "b.txt", "changed\n");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn ignored_files_dont_count_but_tracked_ones_under_ignored_folders_do() {
    let (_tmp, main) = repo();
    commit(&main, "target/tracked.txt", "tracked\n", "a tracked file in an ignored folder");
    let (wt, _) = worktree(&main, "feature");
    write(&wt, "target/build.o", "object code");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Fresh));
    write(&wt, "target/tracked.txt", "changed\n");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn fast_forwarded_and_merge_committed_branches_are_merged() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "ff");
    commit(&wt, "c.txt", "c\n", "work");
    assert_eq!(status(&wt, "ff"), Some(WorktreeStatus::Unmerged));
    git(&main, &["merge", "-q", "--ff-only", "ff"]);
    assert_eq!(status(&wt, "ff"), Some(WorktreeStatus::Merged));

    let (wt, _) = worktree(&main, "noff");
    commit(&wt, "d.txt", "d\n", "work");
    commit(&main, "e.txt", "e\n", "meanwhile on main");
    git(&main, &["merge", "-q", "--no-ff", "-m", "merge", "noff"]);
    assert_eq!(status(&wt, "noff"), Some(WorktreeStatus::Merged));
}

#[test]
fn squash_merges_are_merged() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "c.txt", "c\n", "one");
    commit(&wt, "b.txt", "b changed\n", "two");
    git(&wt, &["rm", "-q", "a.txt"]);
    git(&wt, &["commit", "-q", "-m", "three"]);
    commit(&main, "e.txt", "e\n", "unrelated on main");
    git(&main, &["merge", "-q", "--squash", "feature"]);
    git(&main, &["commit", "-q", "-m", "squashed"]);
    commit(&main, "f.txt", "f\n", "more unrelated on main");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Merged));

    // A follow-up commit isn't in main.
    commit(&wt, "g.txt", "g\n", "follow-up");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn a_squash_merge_with_main_editing_the_same_file_merges_in_memory() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n", "edit the top");
    git(&main, &["merge", "-q", "--squash", "feature"]);
    git(&main, &["commit", "-q", "-m", "squashed"]);
    commit(&main, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n", "edit the bottom");
    let before = loose_objects(&main);
    let outcome = job(&wt, "feature", Need::Files, None).run();
    assert_eq!(outcome.status, Some(WorktreeStatus::Merged));
    assert_eq!(loose_objects(&main), before, "the merge stays in memory");
    assert_eq!(git(&main, &["status", "--porcelain"]), "");
}

#[test]
fn a_branch_that_conflicts_with_main_is_unmerged() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "b.txt", "theirs\n", "edit b");
    commit(&main, "b.txt", "ours\n", "edit b differently");
    let before = loose_objects(&main);
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
    assert_eq!(loose_objects(&main), before);
}

#[test]
fn a_custom_merge_driver_is_never_trusted() {
    let (_tmp, main) = repo();
    // A driver that keeps main's side would make any merge "change nothing".
    git(&main, &["config", "merge.keep.driver", "true"]);
    write(&main, ".gitattributes", "* merge=keep\n");
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n", "edit the top");
    commit(&main, "a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n", "edit the bottom");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn empty_commits_are_never_merged() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    git(&wt, &["commit", "-q", "--allow-empty", "-m", "nothing"]);
    commit(&main, "c.txt", "c\n", "main moves on");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn a_reused_branch_says_what_its_reflog_says() {
    let (_tmp, main) = repo();
    // A branch with work of its own, fast-forwarded into main.
    git(&main, &["branch", "old"]);
    git(&main, &["checkout", "-q", "old"]);
    commit(&main, "c.txt", "c\n", "work");
    git(&main, &["checkout", "-q", "main"]);
    git(&main, &["merge", "-q", "--ff-only", "old"]);
    let (wt, provenance) = worktree(&main, "old");
    assert_eq!(provenance, None, "checked out, not made");
    assert_eq!(status(&wt, "old"), Some(WorktreeStatus::Merged));

    // No reflog: only a merge commit or how it was made can tell.
    std::fs::remove_file(main.join(".git/logs/refs/heads/old")).unwrap();
    assert_eq!(status(&wt, "old"), None);
    let tip = gix::ObjectId::from_hex(git(&wt, &["rev-parse", "HEAD"]).as_bytes()).unwrap();
    let made = Some(Provenance { created_at: tip });
    assert_eq!(status_with(&wt, "old", made), Some(WorktreeStatus::Fresh));

    // A newly made branch without a reflog, merged by a merge commit.
    let (wt, provenance) = worktree(&main, "new");
    commit(&wt, "d.txt", "d\n", "work");
    commit(&main, "e.txt", "e\n", "meanwhile");
    git(&main, &["merge", "-q", "--no-ff", "-m", "merge", "new"]);
    std::fs::remove_file(main.join(".git/logs/refs/heads/new")).unwrap();
    assert_eq!(status_with(&wt, "new", provenance), Some(WorktreeStatus::Merged));
}

#[test]
fn a_removed_worktree_folder_is_unknown_not_the_main_checkout() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    std::fs::remove_dir_all(&wt).unwrap();
    // `.hal/worktrees/` is still there, inside the main checkout.
    assert!(main.join(".hal/worktrees").is_dir());
    assert_eq!(job(&wt, "feature", Need::Files, None).run(), Outcome::default());
    // Nor is the main checkout itself a linked worktree.
    assert_eq!(status(&main, "main"), None);
}

#[test]
fn detached_unborn_and_no_default_branch() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    git(&wt, &["checkout", "-q", "--detach"]);
    assert_eq!(status(&wt, "feature"), None);

    // An unborn branch with work staged is unmerged; clean, it's unknown.
    let (wt, _) = worktree(&main, "other");
    git(&wt, &["checkout", "-q", "--orphan", "orphan"]);
    assert_eq!(status(&wt, "orphan"), Some(WorktreeStatus::Unmerged));
    git(&wt, &["rm", "-rq", "--cached", "."]);
    for entry in std::fs::read_dir(&wt).unwrap().flatten() {
        if entry.file_name() != ".git" {
            let path = entry.path();
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
    }
    assert_eq!(status(&wt, "orphan"), None);

    // No main or master: nothing to compare against, but dirty is dirty.
    let (_tmp, trunk) = repo_on("trunk");
    let (wt, _) = worktree(&trunk, "feature");
    commit(&wt, "c.txt", "c\n", "work");
    assert_eq!(status(&wt, "feature"), None);
    write(&wt, "d.txt", "d");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}

#[test]
fn origin_head_names_the_default_branch() {
    let (_tmp, main) = repo();
    git(&main, &["branch", "develop"]);
    git(&main, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    git(&main, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/develop"]);
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "c.txt", "c\n", "work");
    // Merged into main, but not into develop.
    git(&main, &["merge", "-q", "--ff-only", "feature"]);
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
    git(&main, &["checkout", "-q", "develop"]);
    git(&main, &["merge", "-q", "--ff-only", "feature"]);
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Merged));
    // The default branch's own worktree has nothing to merge into.
    git(&main, &["checkout", "-q", "main"]);
    let dev = crate::git::add_worktree(&main, "develop").unwrap().path;
    assert_eq!(status(&dev, "develop"), None);
}

#[test]
fn the_default_branch_moving_doesnt_walk_files_again() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "c.txt", "c\n", "work");
    write(&wt, "dirty.txt", "x");
    let integrations = Integrations::default();
    let first =
        Job { integrations: integrations.clone(), ..job(&wt, "feature", Need::Files, None) };
    let first = first.run();
    assert_eq!((first.status, first.scanned), (Some(WorktreeStatus::Unmerged), true));

    // Main moves: a dirty worktree stays unmerged without a walk.
    commit(&main, "e.txt", "e\n", "main moves");
    let refs =
        Job { integrations: integrations.clone(), ..job(&wt, "feature", Need::Refs, first.head) };
    let refs = refs.run();
    assert_eq!(refs.status, Some(WorktreeStatus::Unmerged));
    assert!(!refs.scanned && !refs.integrated, "{refs:?}");

    // Clean now: the walk finds it so, and works out the integration.
    std::fs::remove_file(wt.join("dirty.txt")).unwrap();
    let clean =
        Job { integrations: integrations.clone(), ..job(&wt, "feature", Need::Files, None) };
    let clean = clean.run();
    assert_eq!(clean.status, Some(WorktreeStatus::Unmerged));
    assert!(clean.scanned && clean.integrated);

    // Another branch moving: nothing walked, nothing worked out again.
    git(&main, &["branch", "unrelated"]);
    git(&main, &["tag", "v1"]);
    let other = Job {
        integrations: integrations.clone(),
        ..job(&wt, "feature", Need::Refs, clean.head.clone())
    };
    let other = other.run();
    assert_eq!(other.status, Some(WorktreeStatus::Unmerged));
    assert!(!other.scanned && !other.integrated, "{other:?}");

    // Main taking the branch in: worked out again, still without a walk.
    git(&main, &["merge", "-q", "--no-ff", "-m", "merge", "feature"]);
    let merged = Job { integrations, ..job(&wt, "feature", Need::Refs, clean.head) };
    let merged = merged.run();
    assert_eq!(merged.status, Some(WorktreeStatus::Merged));
    assert!(!merged.scanned && merged.integrated, "{merged:?}");

    // Staging in the worktree moves the index: walked again.
    write(&wt, "staged.txt", "x");
    git(&wt, &["add", "staged.txt"]);
    let staged = job(&wt, "feature", Need::Refs, merged.head).run();
    assert_eq!((staged.status, staged.scanned), (Some(WorktreeStatus::Unmerged), true));
}

#[gpui::test]
fn threads_sharing_a_worktree_share_its_status(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let root = PathBuf::from("/nowhere/.hal/worktrees/shared");
        let key = Some((root.clone(), "shared".to_owned()));
        super::track("a".into(), key.clone(), false, cx);
        super::track("b".into(), key, false, cx);
        let statuses = cx.global::<Statuses>();
        assert_eq!(statuses.roots.len(), 1);
        assert_eq!(statuses.roots[&root].threads.len(), 2);

        cx.global_mut::<Statuses>().roots.get_mut(&root).unwrap().status =
            Some(WorktreeStatus::Merged);
        // One leaves the worktree: the other keeps what's known.
        super::track("a".into(), None, false, cx);
        let statuses = cx.global::<Statuses>();
        assert_eq!(statuses.roots[&root].status, Some(WorktreeStatus::Merged));
        assert!(!statuses.threads.contains_key("a"));
        // The other's archived: nothing left to watch.
        super::leave("b", cx);
        assert!(cx.global::<Statuses>().roots.is_empty());
    });
}

#[test]
fn wire_conversions_round_trip() {
    for status in [WorktreeStatus::Fresh, WorktreeStatus::Unmerged, WorktreeStatus::Merged] {
        assert_eq!(WorktreeStatus::from_proto(status.to_proto()), Some(status));
    }
    assert_eq!(WorktreeStatus::from_proto(hal_remote_proto::WorktreeStatus::Unknown), None);
}

#[test]
fn opening_checks_the_branch() {
    let (_tmp, main) = repo();
    let (wt, _) = worktree(&main, "feature");
    assert!(probe::open(&wt, "feature").is_some());
    assert!(probe::open(&wt, "other").is_none());
    assert!(probe::open(&wt.join("sub"), "feature").is_none());
}

#[test]
fn branches_at_one_commit_dont_share_fresh_or_merged() {
    let (_tmp, main) = repo();
    let (merged, _) = worktree(&main, "merged");
    commit(&merged, "c.txt", "c\n", "work");
    git(&main, &["merge", "-q", "--ff-only", "merged"]);
    // Made from main after the fast-forward: the same tip, nothing done.
    let (fresh, _) = worktree(&main, "fresh");
    let probe = |root: &Path, branch: &str, integrations: &Integrations| {
        Job { integrations: integrations.clone(), ..job(root, branch, Need::Files, None) }
            .run()
            .status
    };
    // Either way round, with what the first worked out kept for the second.
    let integrations = Integrations::default();
    assert_eq!(probe(&merged, "merged", &integrations), Some(WorktreeStatus::Merged));
    assert_eq!(probe(&fresh, "fresh", &integrations), Some(WorktreeStatus::Fresh));
    let integrations = Integrations::default();
    assert_eq!(probe(&fresh, "fresh", &integrations), Some(WorktreeStatus::Fresh));
    assert_eq!(probe(&merged, "merged", &integrations), Some(WorktreeStatus::Merged));
}

#[test]
fn renormalizing_merges_are_never_trusted() {
    let (_tmp, main) = repo();
    // Renormalizing would run the repository's filters as programs.
    git(&main, &["config", "merge.renormalize", "true"]);
    let (wt, _) = worktree(&main, "feature");
    commit(&wt, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n", "edit the top");
    git(&main, &["merge", "-q", "--squash", "feature"]);
    git(&main, &["commit", "-q", "-m", "squashed"]);
    commit(&main, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n", "edit the bottom");
    assert_eq!(status(&wt, "feature"), Some(WorktreeStatus::Unmerged));
}
