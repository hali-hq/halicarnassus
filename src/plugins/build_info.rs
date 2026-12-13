//! Where each plugin's source is and what state it's in: the newest file
//! under it, and its git checkout (branch, commit, linked worktree,
//! uncommitted changes). `manager` probes this off the main thread every
//! few seconds; `registry::statuses` only copies the results.
//!
//! All git inspection runs in-process through `gix` (no `git` process, so it
//! works without Xcode Command Line Tools installed and never takes index
//! locks). The uncommitted status walk runs once per checkout, and only when
//! the checkout or a source changed.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use gix::bstr::ByteSlice as _;

/// One plugin's source: its crate folder, and the SDK it builds against.
pub struct Source {
    pub dir: PathBuf,
    pub sdk: Option<PathBuf>,
}

/// What a plugin's source looks like now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceInfo {
    /// The newest file in the crate and its SDK.
    pub modified: Option<SystemTime>,
    pub git: Option<GitInfo>,
}

/// See the WIT's `source-git`.
#[derive(Clone, Debug, PartialEq)]
pub struct GitInfo {
    pub root: PathBuf,
    pub main_checkout: Option<PathBuf>,
    pub branch: Option<String>,
    pub default_branch: bool,
    pub commit: String,
    pub uncommitted: Option<u32>,
}

impl GitInfo {
    /// Not the main checkout on its default branch.
    pub fn off_main(&self) -> bool {
        self.main_checkout.is_some() || !self.default_branch
    }
}

/// A git checkout, found by looking for `.git` (no git process).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Checkout {
    /// The top folder.
    root: PathBuf,
    /// Its own git dir: `.git`, or `.git/worktrees/<name>` for a linked
    /// worktree.
    git_dir: PathBuf,
    /// The git dir it shares with the rest of the repository (the main
    /// checkout's `.git`); the same as `git_dir` in the main checkout.
    common_dir: PathBuf,
}

impl Checkout {
    /// The checkout `dir` is in, if any.
    fn find(dir: &Path) -> Option<Checkout> {
        let root = dir.ancestors().find(|d| d.join(".git").exists())?;
        let dot_git = root.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else {
            // A linked worktree: `.git` is a file saying "gitdir: <path>".
            let text = std::fs::read_to_string(&dot_git).ok()?;
            normalize(&root.join(text.strip_prefix("gitdir:")?.trim()))
        };
        let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(rel) => normalize(&git_dir.join(rel.trim())),
            Err(_) => git_dir.clone(),
        };
        Some(Checkout { root: root.to_owned(), git_dir, common_dir })
    }

    /// The repository's main checkout, when this is a linked worktree.
    fn main_checkout(&self) -> Option<PathBuf> {
        if self.common_dir == self.git_dir {
            return None;
        }
        // `<main>/.git`; a bare repository has no checkout of its own, so name it.
        Some(match self.common_dir.file_name() {
            Some(name) if name == ".git" => {
                self.common_dir.parent().unwrap_or(&self.common_dir).to_owned()
            }
            _ => self.common_dir.clone(),
        })
    }

    /// Changes on every commit, checkout, reset and `git add`.
    fn fingerprint(&self) -> [Option<SystemTime>; 3] {
        ["HEAD", "index", "logs/HEAD"].map(|f| mtime(&self.git_dir.join(f)))
    }
}

/// Lexically resolve `.` and `..` (git writes `commondir` as `../..`).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The branch checked out (`None` if detached), and HEAD's full commit id
/// (empty before the first commit).
fn repo_head(repo: &gix::Repository) -> Option<(Option<String>, String)> {
    let head = repo.head().ok()?;
    let branch = head
        .referent_name()
        .and_then(|n| n.as_bstr().to_str().ok())
        .and_then(|n| n.strip_prefix("refs/heads/"))
        .map(str::to_owned);
    let commit = head.id().map(|id| id.to_string()).unwrap_or_default();
    Some((branch, commit))
}

/// Paths (absolute) with uncommitted changes under `paths`, read-only through
/// `gix` (staged, unstaged, untracked files individually, and dirty
/// submodules). `None` if `gix` fails.
fn changed_files(repo: &gix::Repository, root: &Path, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    // `gix` captures the process's cwd and prepends `repo.prefix()` to
    // relative pathspecs; `:(top,literal)` anchors each path to the checkout
    // root and treats pathspec metacharacters in folder names literally.
    let patterns: Vec<gix::bstr::BString> = if paths.iter().any(|p| p.as_os_str().is_empty()) {
        Vec::new()
    } else {
        paths
            .iter()
            .map(|p| {
                let raw = gix::path::into_bstr(p.as_path()).ok()?;
                let unix = gix::path::to_unix_separators(raw);
                let mut pattern = gix::bstr::BString::from(":(top,literal)");
                pattern.extend_from_slice(unix.as_ref());
                Some(pattern)
            })
            .collect::<Option<Vec<_>>>()?
    };
    let iter = repo
        .status(gix::progress::Discard)
        .ok()?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .into_iter(patterns)
        .ok()?;
    let mut files = HashSet::new();
    for item in iter {
        let item = item.ok()?;
        let rel = gix::path::from_bstr(item.location()).ok()?;
        files.insert(root.join(rel));
    }
    Some(files.into_iter().collect())
}

/// A checkout's `git status` and HEAD info from the last probe, and what it
/// depended on.
struct GitStatus {
    /// The checkout's fingerprint, the newest source time and the paths asked about.
    key: ([Option<SystemTime>; 3], Option<SystemTime>, Vec<PathBuf>),
    changed: Option<Vec<PathBuf>>,
    branch: Option<String>,
    commit: String,
    default_branch: bool,
}

/// Probes sources, remembering what it found between calls so that git
/// runs only when something changed. Blocking: use off the main thread.
#[derive(Default)]
pub struct Prober {
    /// The checkout each source folder is in (found once).
    checkouts: HashMap<PathBuf, Option<Checkout>>,
    /// By checkout root.
    statuses: HashMap<PathBuf, GitStatus>,
    #[cfg(test)]
    status_scans: usize,
}

impl Prober {
    /// Each source's info, in order. `newest` gives a folder's newest
    /// `(file, file_or_dir)` modification times (the same walk that decides
    /// rebuilds). `SourceInfo.modified` uses the newest file time, while
    /// `GitStatus` keys on `file_or_dir` so deleted files invalidate it.
    /// Shared SDK folders are walked once per probe.
    pub fn probe(
        &mut self,
        sources: &[Source],
        newest: impl Fn(&Path) -> (Option<SystemTime>, Option<SystemTime>),
    ) -> Vec<SourceInfo> {
        let mut sdk_mtimes: HashMap<&Path, (Option<SystemTime>, Option<SystemTime>)> =
            HashMap::new();
        let mtimes: Vec<(Option<SystemTime>, Option<SystemTime>)> = sources
            .iter()
            .map(|s| {
                let (dir_file, dir_any) = newest(&s.dir);
                let (sdk_file, sdk_any) = s
                    .sdk
                    .as_deref()
                    .map(|p| *sdk_mtimes.entry(p).or_insert_with(|| newest(p)))
                    .unwrap_or((None, None));
                (dir_file.max(sdk_file), dir_any.max(sdk_any))
            })
            .collect();
        let checkouts: Vec<Option<Checkout>> = sources
            .iter()
            .map(|s| {
                self.checkouts
                    .entry(s.dir.clone())
                    .or_insert_with(|| Checkout::find(&s.dir))
                    .clone()
            })
            .collect();
        // One `git status` per checkout, over every plugin in it.
        let mut by_root: Vec<(&Checkout, Vec<usize>)> = Vec::new();
        for (i, checkout) in checkouts.iter().enumerate() {
            let Some(checkout) = checkout else { continue };
            match by_root.iter_mut().find(|(c, _)| c.root == checkout.root) {
                Some((_, members)) => members.push(i),
                None => by_root.push((checkout, vec![i])),
            }
        }
        let mut out: Vec<SourceInfo> =
            mtimes.iter().map(|&(modified, _)| SourceInfo { modified, git: None }).collect();
        for (checkout, members) in by_root {
            let mut paths: Vec<PathBuf> = members
                .iter()
                .flat_map(|&i| std::iter::once(&sources[i].dir).chain(sources[i].sdk.as_ref()))
                .filter_map(|p| p.strip_prefix(&checkout.root).ok().map(Path::to_owned))
                .collect();
            paths.sort();
            paths.dedup();
            let newest = members.iter().filter_map(|&i| mtimes[i].1).max();
            let key = (checkout.fingerprint(), newest, paths);
            let fresh = self.statuses.get(&checkout.root).is_some_and(|s| s.key == key);
            if !fresh {
                #[cfg(test)]
                {
                    self.status_scans += 1;
                }
                let repo = crate::git::open_repo(&checkout.root);
                let changed = repo.as_ref().and_then(|r| changed_files(r, &checkout.root, &key.2));
                let (branch, commit) = repo.as_ref().and_then(repo_head).unwrap_or_default();
                let default_branch = repo.as_ref().is_some_and(|r| {
                    branch.as_deref().is_some_and(|b| b == crate::git::default_branch_name(r))
                });
                self.statuses.insert(
                    checkout.root.clone(),
                    GitStatus { key, changed, branch, commit, default_branch },
                );
            }
            let Some(status) = self.statuses.get(&checkout.root) else { continue };
            let changed = status.changed.as_ref();
            let main_checkout = checkout.main_checkout();
            for &i in &members {
                let source = &sources[i];
                let uncommitted = changed.map(|files| {
                    let mine = files.iter().filter(|f| {
                        f.starts_with(&source.dir)
                            || source.sdk.as_ref().is_some_and(|s| f.starts_with(s))
                    });
                    u32::try_from(mine.count()).unwrap_or(u32::MAX)
                });
                out[i].git = Some(GitInfo {
                    root: checkout.root.clone(),
                    main_checkout: main_checkout.clone(),
                    branch: status.branch.clone(),
                    default_branch: status.default_branch,
                    commit: status.commit.get(..7).unwrap_or(&status.commit).to_owned(),
                    uncommitted,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    fn sources(dirs: &[&Path]) -> Vec<Source> {
        dirs.iter().map(|d| Source { dir: d.to_path_buf(), sdk: None }).collect()
    }

    fn newest(dir: &Path) -> (Option<SystemTime>, Option<SystemTime>) {
        super::super::manager::walk_newest_mtime(dir)
    }

    #[test]
    fn normalizes_commondir() {
        assert_eq!(normalize(Path::new("/r/.git/worktrees/x/../..")), PathBuf::from("/r/.git"));
    }

    #[test]
    fn main_checkout_worktree_and_changes() {
        let tmp = std::env::temp_dir().join(format!("hal-build-info-{}", uuid::Uuid::new_v4()));
        let main = tmp.join("repo");
        let plugin = main.join("plugins/a");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("lib.rs"), "1").unwrap();
        std::fs::write(main.join("README"), "x").unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "one"]);

        let mut prober = Prober::default();
        let info = prober.probe(&sources(&[&plugin]), newest);
        let g = info[0].git.as_ref().expect("in a checkout");
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(g.default_branch && g.main_checkout.is_none() && !g.off_main());
        assert_eq!(g.commit.len(), 7);
        assert_eq!(g.uncommitted, Some(0));

        // Changes outside the plugin's folder don't count; inside, they do.
        std::fs::write(main.join("README"), "y").unwrap();
        std::fs::write(plugin.join("lib.rs"), "2").unwrap();
        std::fs::write(plugin.join("new.rs"), "").unwrap();
        let info = prober.probe(&sources(&[&plugin]), newest);
        assert_eq!(info[0].git.as_ref().unwrap().uncommitted, Some(2));

        // Committing changes no source file: the checkout's fingerprint tells.
        let before = info[0].git.as_ref().unwrap().commit.clone();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "two"]);
        let info = prober.probe(&sources(&[&plugin]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.uncommitted, Some(0));
        assert_ne!(g.commit, before);

        // A linked worktree on another branch.
        let worktree = tmp.join("wt");
        git(&main, &["worktree", "add", "-q", "-b", "feature", worktree.to_str().unwrap()]);
        let wt_plugin = worktree.join("plugins/a");
        let info = Prober::default().probe(&sources(&[&wt_plugin]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("feature"));
        assert_eq!(g.root, worktree);
        assert!(g.main_checkout.as_ref().is_some_and(|m| same(m, &main)));
        assert!(!g.default_branch && g.off_main());

        // Not in a checkout at all.
        let loose = tmp.join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        assert!(Prober::default().probe(&sources(&[&loose]), newest)[0].git.is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn same(a: &Path, b: &Path) -> bool {
        dunce::canonicalize(a).ok() == dunce::canonicalize(b).ok()
    }

    /// Count uncommitted paths under `rel` using real `git status --porcelain=v1 -z --untracked-files=all`.
    fn cli_uncommitted_count(root: &Path, rel: &str) -> u32 {
        let mut cmd = Command::new("git");
        cmd.args(["status", "--porcelain=v1", "-z", "--untracked-files=all", "--"]);
        if !rel.is_empty() {
            cmd.arg(rel);
        }
        let out = cmd.current_dir(root).output().expect("git status runs");
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        let mut count = 0u32;
        let mut fields = text.split('\0');
        while let Some(field) = fields.next() {
            let Some(code) = field.get(..2) else { continue };
            if field.get(3..).is_none() {
                continue;
            }
            count += 1;
            if code.contains(['R', 'C']) {
                fields.next();
            }
        }
        count
    }

    #[test]
    fn uncommitted_matches_git_status_across_edge_cases() {
        let tmp = crate::git::tests::tmp();
        let main = tmp.0.join("repo");
        let plugin = main.join("plugins/a[1]");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(main.join(".gitignore"), "ignored.tmp\n").unwrap();
        std::fs::write(plugin.join("keep.rs"), "1\n").unwrap();
        std::fs::write(plugin.join("old.rs"), "rename me please\nwith content\n").unwrap();
        std::fs::write(plugin.join("del.rs"), "bye\n").unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "one"]);

        // Ignored file + empty untracked directory should both count as 0.
        std::fs::write(plugin.join("ignored.tmp"), "x").unwrap();
        std::fs::create_dir_all(plugin.join("empty_dir")).unwrap();
        let probe_count = |dir: &Path| {
            Prober::default().probe(&sources(&[dir]), newest)[0].git.as_ref().unwrap().uncommitted
        };
        assert_eq!(
            probe_count(&plugin),
            Some(cli_uncommitted_count(&main, ":(literal)plugins/a[1]"))
        );
        assert_eq!(probe_count(&plugin), Some(0));

        // MM (staged AND modified in worktree) counts once, staged rename counts once,
        // nested untracked files count individually, deleted tracked file counts once.
        std::fs::write(plugin.join("keep.rs"), "2\n").unwrap();
        git(&main, &["add", ":(literal)plugins/a[1]/keep.rs"]);
        std::fs::write(plugin.join("keep.rs"), "3\n").unwrap();
        git(&main, &["mv", "plugins/a[1]/old.rs", "plugins/a[1]/new.rs"]);
        std::fs::remove_file(plugin.join("del.rs")).unwrap();
        std::fs::create_dir_all(plugin.join("nested")).unwrap();
        std::fs::write(plugin.join("nested/x.rs"), "x").unwrap();
        std::fs::write(plugin.join("nested/y.rs"), "y").unwrap();

        let expected = cli_uncommitted_count(&main, ":(literal)plugins/a[1]");
        assert_eq!(expected, 5);
        assert_eq!(probe_count(&plugin), Some(expected));

        // Plugin located directly at the repository root (empty relative pathspec).
        assert_eq!(probe_count(&main), Some(cli_uncommitted_count(&main, "")));
    }

    #[test]
    fn default_branch_handles_packed_origin_head_master_and_unborn() {
        let tmp = crate::git::tests::tmp();

        // 1. Unborn repo on `main`.
        let unborn = tmp.0.join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        git(&unborn, &["init", "-q", "-b", "main"]);
        std::fs::write(unborn.join("lib.rs"), "x").unwrap();
        let info = Prober::default().probe(&sources(&[&unborn]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(g.default_branch);
        assert_eq!(g.commit, "");
        assert_eq!(g.uncommitted, Some(1));

        // 2. `master`-only repo.
        let master = tmp.0.join("master");
        std::fs::create_dir_all(&master).unwrap();
        git(&master, &["init", "-q", "-b", "master"]);
        std::fs::write(master.join("lib.rs"), "x").unwrap();
        git(&master, &["add", "."]);
        git(&master, &["commit", "-q", "-m", "one"]);
        let info = Prober::default().probe(&sources(&[&master]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("master"));
        assert!(g.default_branch);

        // 3. `origin/HEAD` pointing to `trunk` (packed refs).
        let trunk = tmp.0.join("trunk");
        std::fs::create_dir_all(&trunk).unwrap();
        git(&trunk, &["init", "-q", "-b", "trunk"]);
        std::fs::write(trunk.join("lib.rs"), "x").unwrap();
        git(&trunk, &["add", "."]);
        git(&trunk, &["commit", "-q", "-m", "one"]);
        git(&trunk, &["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        git(&trunk, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"]);
        git(&trunk, &["branch", "main"]);
        git(&trunk, &["pack-refs", "--all"]);
        let info = Prober::default().probe(&sources(&[&trunk]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("trunk"));
        assert!(g.default_branch);
        git(&trunk, &["checkout", "-q", "main"]);
        let info = Prober::default().probe(&sources(&[&trunk]), newest);
        let g = info[0].git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(!g.default_branch);
    }

    #[test]
    fn caches_shared_sdk_walk_and_skips_idle_gix_scans() {
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };

        let tmp = crate::git::tests::tmp();
        let main = tmp.0.join("repo");
        let sdk_root = main.join("plugins/sdk");
        std::fs::create_dir_all(sdk_root.join("src")).unwrap();
        std::fs::write(sdk_root.join("src/lib.rs"), "pub const V: u32 = 1;\n").unwrap();

        let mut srcs = Vec::with_capacity(37);
        for p in 0..37 {
            let pdir = main.join(format!("plugins/p{p:02}"));
            std::fs::create_dir_all(pdir.join("src")).unwrap();
            std::fs::write(pdir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
            srcs.push(Source { dir: pdir, sdk: Some(sdk_root.clone()) });
        }
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "init"]);

        let sdk_walks = AtomicUsize::new(0);
        let newest_fn = |dir: &Path| {
            if dir == sdk_root {
                sdk_walks.fetch_add(1, Ordering::Relaxed);
            }
            newest(dir)
        };

        let mut prober = Prober::default();
        let info = prober.probe(&srcs, newest_fn);
        assert_eq!(sdk_walks.swap(0, Ordering::Relaxed), 1, "shared SDK walked once per probe");
        assert_eq!(prober.status_scans, 1);
        assert_eq!(info[0].git.as_ref().unwrap().uncommitted, Some(0));

        // Repeated idle probes walk the shared SDK once each and skip gix completely.
        for _ in 0..5 {
            let idle = prober.probe(&srcs, newest_fn);
            assert_eq!(idle[0].git.as_ref().unwrap().uncommitted, Some(0));
        }
        assert_eq!(sdk_walks.swap(0, Ordering::Relaxed), 5);
        assert_eq!(prober.status_scans, 1, "idle re-probes must skip gix");

        // Editing a plugin source invalidates GitStatus and reports uncommitted work.
        let p00_lib = main.join("plugins/p00/src/lib.rs");
        std::fs::write(&p00_lib, "pub fn f() { /* edited */ }\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&p00_lib)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        let edited = prober.probe(&srcs, newest_fn);
        assert_eq!(prober.status_scans, 2);
        assert_eq!(edited[0].git.as_ref().unwrap().uncommitted, Some(1));
        assert_eq!(edited[1].git.as_ref().unwrap().uncommitted, Some(0));

        // Committing updates via checkout.fingerprint() even without touching source mtimes.
        let prev_commit = edited[0].git.as_ref().unwrap().commit.clone();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "edit p00"]);
        let committed = prober.probe(&srcs, newest_fn);
        assert_eq!(prober.status_scans, 3);
        let g = committed[0].git.as_ref().unwrap();
        assert_eq!(g.uncommitted, Some(0));
        assert_ne!(g.commit, prev_commit);
    }

    /// Sets a folder's mtime. Windows opens a folder only with
    /// `FILE_FLAG_BACKUP_SEMANTICS`, and `set_modified` needs
    /// `FILE_WRITE_ATTRIBUTES`; a plain `File::open` is refused there.
    fn set_dir_modified(dir: &Path, time: SystemTime) {
        let mut options = std::fs::File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(dir).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn deleting_older_tracked_file_invalidates_git_status() {
        use std::time::Duration;

        let tmp = crate::git::tests::tmp();
        let main = tmp.0.join("repo");
        let plugin = main.join("plugins/a");
        std::fs::create_dir_all(&plugin).unwrap();
        let older = plugin.join("older.rs");
        let newer = plugin.join("newer.rs");
        std::fs::write(&older, "1\n").unwrap();
        std::fs::write(&newer, "2\n").unwrap();

        let now = SystemTime::now();
        let older_time = now - Duration::from_secs(60);
        let newer_time = now - Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(older_time)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(newer_time)
            .unwrap();
        set_dir_modified(&plugin, newer_time);

        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "init"]);

        let mut prober = Prober::default();
        let first = prober.probe(&sources(&[&plugin]), newest);
        assert_eq!(first[0].git.as_ref().unwrap().uncommitted, Some(0));
        assert_eq!(prober.status_scans, 1);

        // Deleting the older file leaves newest_file unchanged, but bumps the folder mtime.
        std::fs::remove_file(&older).unwrap();
        let second = prober.probe(&sources(&[&plugin]), newest);
        assert_eq!(second[0].modified, first[0].modified, "newest file mtime did not move");
        assert_eq!(prober.status_scans, 2);
        assert_eq!(second[0].git.as_ref().unwrap().uncommitted, Some(1));
    }

    #[test]
    fn deleting_untracked_file_invalidates_git_status() {
        use std::time::Duration;

        let tmp = crate::git::tests::tmp();
        let main = tmp.0.join("repo");
        let plugin = main.join("plugins/a");
        std::fs::create_dir_all(&plugin).unwrap();
        let keep = plugin.join("keep.rs");
        std::fs::write(&keep, "1\n").unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "init"]);

        let scratch = plugin.join("scratch.rs");
        std::fs::write(&scratch, "tmp\n").unwrap();
        let past = SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options().write(true).open(&keep).unwrap().set_modified(past).unwrap();
        std::fs::File::options().write(true).open(&scratch).unwrap().set_modified(past).unwrap();
        set_dir_modified(&plugin, past);

        let mut prober = Prober::default();
        let with_untracked = prober.probe(&sources(&[&plugin]), newest);
        assert_eq!(with_untracked[0].git.as_ref().unwrap().uncommitted, Some(1));
        assert_eq!(prober.status_scans, 1);

        std::fs::remove_file(&scratch).unwrap();
        let after_delete = prober.probe(&sources(&[&plugin]), newest);
        assert_eq!(prober.status_scans, 2);
        assert_eq!(after_delete[0].git.as_ref().unwrap().uncommitted, Some(0));
    }
}
