//! Where each plugin's source is and what state it's in: the newest file
//! under it, and its git checkout (branch, commit, linked worktree,
//! uncommitted changes). `manager` probes this off the main thread every
//! few seconds; `registry::statuses` only copies the results.
//!
//! The branch, commit and worktree are read straight from `.git`, so they
//! work without git installed. Only the uncommitted count runs `git status`,
//! once per checkout, and only when the checkout or the source changed (or
//! once a minute, for what file times miss, like a deleted file).

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime},
};

/// Run `git status` for a checkout at least this often, even when nothing
/// we watch changed.
const GIT_REFRESH: Duration = Duration::from_secs(60);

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

    /// The branch checked out (None if detached), and HEAD's commit.
    fn head(&self) -> Option<(Option<String>, String)> {
        let head = std::fs::read_to_string(self.git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        match head.strip_prefix("ref: ") {
            Some(reference) => {
                let branch = reference.strip_prefix("refs/heads/").map(str::to_owned);
                Some((branch, self.resolve(reference).unwrap_or_default()))
            }
            None => Some((None, head.to_owned())),
        }
    }

    /// A ref's commit: a loose ref file, else `packed-refs`.
    fn resolve(&self, reference: &str) -> Option<String> {
        // Per-worktree refs (HEAD's own) live in the git dir, branches in the common one.
        for dir in [&self.git_dir, &self.common_dir] {
            if let Ok(text) = std::fs::read_to_string(dir.join(reference)) {
                return Some(text.trim().to_owned());
            }
        }
        let packed = std::fs::read_to_string(self.common_dir.join("packed-refs")).ok()?;
        packed.lines().find_map(|line| {
            let (sha, name) = line.split_once(' ')?;
            (name == reference).then(|| sha.to_owned())
        })
    }

    /// origin's HEAD, else `main` (or `master` if that's all there is).
    fn default_branch(&self) -> String {
        if let Ok(text) = std::fs::read_to_string(self.common_dir.join("refs/remotes/origin/HEAD"))
            && let Some(branch) = text.trim().strip_prefix("ref: refs/remotes/origin/")
        {
            return branch.to_owned();
        }
        let has = |branch: &str| self.resolve(&format!("refs/heads/{branch}")).is_some();
        if !has("main") && has("master") { "master" } else { "main" }.to_owned()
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

/// A git that works. On a Mac without the developer tools, `/usr/bin/git`
/// is a stub that asks to install them, so it only counts when they're
/// there.
static GIT: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let shim = Path::new("/usr/bin/git");
    if let Some(git) = std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git != shim && git.is_file())
    {
        return Some(git);
    }
    let tools =
        Command::new("/usr/bin/xcode-select").arg("-p").stderr(Stdio::null()).output().ok()?;
    let developer = PathBuf::from(String::from_utf8_lossy(&tools.stdout).trim());
    (tools.status.success() && developer.join("usr/bin/git").is_file()).then(|| shim.to_owned())
});

/// Paths (absolute) with uncommitted changes under `paths`, by `git
/// status`. None if there's no git or it fails.
fn changed_files(root: &Path, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let git = GIT.as_ref()?;
    let output = Command::new(git)
        // Don't take the index lock: the user may be running git right now.
        .args([
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
        ])
        .args(paths)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(parse_status(&String::from_utf8_lossy(&output.stdout), root))
}

/// `git status --porcelain=v1 -z` → the paths it lists, made absolute.
fn parse_status(out: &str, root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut fields = out.split('\0');
    while let Some(field) = fields.next() {
        let (Some(code), Some(path)) = (field.get(..2), field.get(3..)) else { continue };
        files.push(root.join(path));
        // A rename or copy is followed by its old path.
        if code.contains(['R', 'C']) {
            fields.next();
        }
    }
    files
}

/// A checkout's `git status` from the last probe, and what it depended on.
struct GitStatus {
    /// The checkout's fingerprint, the newest source time and the paths asked about.
    key: ([Option<SystemTime>; 3], Option<SystemTime>, Vec<PathBuf>),
    at: Instant,
    changed: Option<Vec<PathBuf>>,
}

/// Probes sources, remembering what it found between calls so that git
/// runs only when something changed. Blocking: use off the main thread.
#[derive(Default)]
pub struct Prober {
    /// The checkout each source folder is in (found once).
    checkouts: HashMap<PathBuf, Option<Checkout>>,
    /// By checkout root.
    statuses: HashMap<PathBuf, GitStatus>,
}

impl Prober {
    /// Each source's info, in order. `newest` gives a folder's newest file
    /// time (the same walk that decides rebuilds).
    pub fn probe(
        &mut self,
        sources: &[Source],
        newest: impl Fn(&Path, Option<&Path>) -> Option<SystemTime>,
    ) -> Vec<SourceInfo> {
        let modified: Vec<Option<SystemTime>> =
            sources.iter().map(|s| newest(&s.dir, s.sdk.as_deref())).collect();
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
            modified.iter().map(|&modified| SourceInfo { modified, git: None }).collect();
        for (checkout, members) in by_root {
            let mut paths: Vec<PathBuf> = members
                .iter()
                .flat_map(|&i| std::iter::once(&sources[i].dir).chain(sources[i].sdk.as_ref()))
                .filter_map(|p| p.strip_prefix(&checkout.root).ok().map(Path::to_owned))
                .collect();
            paths.sort();
            paths.dedup();
            let newest = members.iter().filter_map(|&i| modified[i]).max();
            let key = (checkout.fingerprint(), newest, paths);
            let fresh = self
                .statuses
                .get(&checkout.root)
                .is_some_and(|s| s.key == key && s.at.elapsed() < GIT_REFRESH);
            if !fresh {
                let changed = changed_files(&checkout.root, &key.2);
                self.statuses
                    .insert(checkout.root.clone(), GitStatus { key, at: Instant::now(), changed });
            }
            let changed = self.statuses.get(&checkout.root).and_then(|s| s.changed.as_ref());
            let (branch, commit) = checkout.head().unwrap_or_default();
            let default_branch = branch.as_deref().is_some_and(|b| b == checkout.default_branch());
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
                    branch: branch.clone(),
                    default_branch,
                    commit: commit.get(..7).unwrap_or(&commit).to_owned(),
                    uncommitted,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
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

    fn newest(dir: &Path, _sdk: Option<&Path>) -> Option<SystemTime> {
        mtime(dir)
    }

    #[test]
    fn parses_porcelain_with_renames() {
        let root = Path::new("/r");
        let out = " M a/x.rs\0R  a/new.rs\0a/old.rs\0?? b/y.rs\0";
        assert_eq!(
            parse_status(out, root),
            [PathBuf::from("/r/a/x.rs"), PathBuf::from("/r/a/new.rs"), PathBuf::from("/r/b/y.rs")]
        );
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
        a.canonicalize().ok() == b.canonicalize().ok()
    }
}
