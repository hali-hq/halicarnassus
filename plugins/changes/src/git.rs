//! Asking git what a thread changed, and reading its answers. Pure: the
//! plugin runs the commands (`sh -c`, as the user) and hands the output here.
//!
//! What counts as the thread's changes:
//! - **On a branch of its own** (a worktree, or any branch that isn't the
//!   main checkout's): everything on it since it left that branch,
//!   committed or not, new files included (`git diff <merge-base>`).
//! - **Otherwise** (working on the main checkout's branch, where other
//!   threads work too): only the files it edited with its edit tools, as
//!   they differ from HEAD.
//!
//! The Changes pane asks about a checkout rather than a thread (`--all`):
//! on a branch of its own, the same as above; on the main checkout's
//! branch, everything not committed yet.

/// The scan: prints a header, then the changed files (paths as they are:
/// `core.quotePath` would print `é.txt` as `"\303\251.txt"`, which then names
/// no file), then the repository's worktrees. Positional args are the files
/// the thread edited (absolute), used only on the main checkout's branch;
/// `--all` instead takes every change not committed yet there.
pub const SCAN: &str = r#"
all=""
[ "$1" = --all ] && { all=1; shift; }
has_head=""
if info=$(git rev-parse --show-toplevel --abbrev-ref HEAD 2>/dev/null); then
  top=${info%
*}
  head=${info#*
}
  has_head=1
else
  [ -n "$info" ] || { echo NOGIT; exit 0; }
  top=$(git rev-parse --show-toplevel 2>/dev/null) || { echo NOGIT; exit 0; }
  head=""
fi
cd "$top" || exit 1
worktrees=$(git worktree list --porcelain)
main=""
bare=""
while IFS= read -r line; do
  case "$line" in
    bare) bare=1 ;;
    "branch refs/heads/"*) main=${line#branch refs/heads/}; break ;;
    "") [ -n "$bare" ] && { bare=""; continue; }; break ;;
  esac
done <<EOF
$worktrees
EOF
base=""
if [ -n "$main" ] && [ -n "$head" ] && [ "$head" != "$main" ]; then
  base=$(git merge-base HEAD "$main" 2>/dev/null)
fi
echo "HEAD $head"
if [ -n "$base" ]; then
  echo "MODE branch"
  echo "BASE $base $main"
  set --
elif [ -n "$all" ]; then
  echo "MODE working"
  if [ -n "$has_head" ]; then base=HEAD; else base=$(git hash-object -t tree /dev/null); fi
  echo "BASE $base HEAD"
else
  echo "MODE edited"
  if [ -n "$has_head" ]; then base=HEAD; else base=$(git hash-object -t tree /dev/null); fi
  echo "BASE $base HEAD"
  # Only edits inside this checkout: git rejects the whole list over one
  # outside it (a script in /tmp). `top` is a physical path, so try a path's
  # folder resolved too, for checkouts reached through a symlink.
  n=$#
  for f do
    case "$f" in
      "$top"/*) set -- "$@" "$f" ;;
      *) d=$(cd "${f%/*}" 2>/dev/null && pwd -P) && case "$d/" in
           "$top"/*) set -- "$@" "$d/${f##*/}" ;;
         esac ;;
    esac
  done
  shift "$n"
  if [ $# -eq 0 ]; then
    echo "TOP $top"
    echo "@@WORKTREES"
    [ -n "$worktrees" ] && printf '%s\n' "$worktrees"
    exit 0
  fi
fi
echo "TOP $top"
git -c core.quotePath=false diff --no-renames --raw --numstat "$base" -- "$@" | awk '
  BEGIN { mode = 0 }
  /^:/ {
    if (mode != 1) { print "@@STATUS"; mode = 1 }
    t = index($0, "\t")
    if (t > 0) {
      n = split(substr($0, 1, t - 1), a, " ")
      print a[n] "\t" substr($0, t + 1)
    }
    next
  }
  {
    if (mode != 2) { print "@@NUMSTAT"; mode = 2 }
    print
  }
'
echo "@@UNTRACKED"
untracked=$(git -c core.quotePath=false ls-files --others --exclude-standard -- "$@" | head -n 500)
if [ -n "$untracked" ]; then
  {
    printf '%s\n\n' "$untracked"
    printf '%s\n' "$untracked" | while IFS= read -r f; do [ -f "$f" ] && printf '%s\n' "$f"; done \
      | tr '\n' '\0' | LC_ALL=C.UTF-8 xargs -0 wc -l -- /dev/null 2>/dev/null
  } | awk '
    !wc {
      if ($0 == "") { wc = 1; next }
      files[++n] = $0
      next
    }
    {
      line = $0
      sub(/^[[:space:]]*/, "", line)
      sp = index(line, " ")
      if (sp <= 0) next
      cnt = substr(line, 1, sp - 1)
      name = substr(line, sp + 1)
      if (name == "/dev/null") { has_prev = 0; next }
      if (has_prev) seen[prev_name] = prev_cnt
      prev_cnt = cnt; prev_name = name; has_prev = 1
    }
    END {
      for (i = 1; i <= n; i++) {
        f = files[i]
        printf "%s\t%s\n", (f in seen ? seen[f] : 0), f
      }
    }
  '
fi
echo "@@WORKTREES"
[ -n "$worktrees" ] && printf '%s\n' "$worktrees"
"#;

/// One file's diff: `$1` the base, `$2` the path (from the top), `$3`
/// "new" for an untracked file, `$4` the most bytes to read ([`DIFF_BYTES`]).
pub const DIFF: &str = r#"
{
  if [ "$3" = new ]; then
    git -c core.quotePath=false diff --no-index -- /dev/null "$2"
  else
    git -c core.quotePath=false diff --no-renames "$1" -- "$2"
  fi
} | head -c "$4"
"#;

/// The most of one diff read: the host keeps only a process's last 4 MB, so
/// past that the start (with the first `@@`) would be gone.
pub const DIFF_BYTES: usize = 3_500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The branch's changes since it left the main checkout's branch.
    Branch,
    /// The thread's edits, against HEAD.
    Edited,
    /// Everything not committed yet, against HEAD (the pane, on the main
    /// checkout's branch).
    Working,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileChange {
    /// From the top of the checkout.
    pub path: String,
    /// `A`dded, `M`odified, `D`eleted, `N`ew (untracked), `T`ype changed.
    pub status: char,
    /// Lines; `None` for a binary file.
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

impl FileChange {
    pub fn untracked(&self) -> bool {
        self.status == 'N'
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scan {
    pub mode: Mode,
    /// What the changes are against: a commit, or `HEAD`.
    pub base: String,
    /// Its name: the main checkout's branch, or `HEAD`.
    pub base_name: String,
    /// The checkout's top folder.
    pub top: String,
    /// Its branch (`HEAD` when detached).
    pub branch: String,
    pub files: Vec<FileChange>,
    /// The repository's worktrees, the main checkout first.
    pub worktrees: Vec<Worktree>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// Its top folder, absolute.
    pub path: String,
    /// `None` when detached.
    pub branch: Option<String>,
}

impl Worktree {
    /// Its folder's name.
    pub fn name(&self) -> &str {
        let path = self.path.trim_end_matches('/');
        path.rsplit('/').next().unwrap_or(path)
    }
}

impl Scan {
    pub fn added(&self) -> u32 {
        self.files.iter().filter_map(|f| f.added).sum()
    }

    pub fn removed(&self) -> u32 {
        self.files.iter().filter_map(|f| f.removed).sum()
    }
}

/// Read [`SCAN`]'s output. `None`: not a git checkout. `Err`: output it
/// didn't expect (git failed).
pub fn parse_scan(out: &str) -> Result<Option<Scan>, String> {
    if out.trim() == "NOGIT" {
        return Ok(None);
    }
    let mut mode = None;
    let mut base = None;
    let mut top = None;
    let mut branch = String::new();
    let mut worktrees: Vec<Worktree> = Vec::new();
    let mut section = "";
    let mut numstat: Vec<(String, Option<u32>, Option<u32>)> = Vec::new();
    let mut statuses: std::collections::HashMap<String, char> = std::collections::HashMap::new();
    let mut files = Vec::new();
    for line in out.lines() {
        if let Some(name) = line.strip_prefix("@@") {
            section = match name {
                "NUMSTAT" => "numstat",
                "STATUS" => "status",
                "UNTRACKED" => "untracked",
                "WORKTREES" => "worktrees",
                _ => "",
            };
            continue;
        }
        match section {
            "" => {
                if let Some(m) = line.strip_prefix("MODE ") {
                    mode = Some(match m {
                        "branch" => Mode::Branch,
                        "working" => Mode::Working,
                        _ => Mode::Edited,
                    });
                } else if let Some(rest) = line.strip_prefix("BASE ") {
                    let (commit, name) = rest.split_once(' ').unwrap_or((rest, rest));
                    base = Some((commit.to_owned(), name.to_owned()));
                } else if let Some(t) = line.strip_prefix("TOP ") {
                    top = Some(t.to_owned());
                } else if let Some(h) = line.strip_prefix("HEAD ") {
                    h.clone_into(&mut branch);
                }
            }
            "numstat" => {
                let mut parts = line.splitn(3, '\t');
                if let (Some(a), Some(r), Some(path)) = (parts.next(), parts.next(), parts.next()) {
                    numstat.push((path.to_owned(), a.parse().ok(), r.parse().ok()));
                }
            }
            "status" => {
                if let Some((s, path)) = line.split_once('\t')
                    && let Some(c) = s.chars().next()
                {
                    statuses.entry(path.to_owned()).or_insert(c);
                }
            }
            "untracked" => {
                if let Some((n, path)) = line.split_once('\t') {
                    files.push(FileChange {
                        path: path.to_owned(),
                        status: 'N',
                        added: n.parse().ok(),
                        removed: Some(0),
                    });
                }
            }
            // Porcelain: a block per worktree. Ones whose folder is gone
            // (`prunable`) and bare repositories are dropped.
            "worktrees" => {
                if let Some(path) = line.strip_prefix("worktree ") {
                    worktrees.push(Worktree { path: path.to_owned(), branch: None });
                } else if let Some(b) = line.strip_prefix("branch ") {
                    if let Some(last) = worktrees.last_mut() {
                        last.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
                    }
                } else if line == "bare" || line.starts_with("prunable") {
                    worktrees.pop();
                }
            }
            _ => {}
        }
    }
    let (Some(mode), Some((base, base_name)), Some(top)) = (mode, base, top) else {
        return Err(format!("git said: {}", out.trim()));
    };
    let mut tracked: Vec<FileChange> = numstat
        .into_iter()
        .map(|(path, added, removed)| {
            let status = statuses.get(&path).copied().unwrap_or('M');
            FileChange { path, status, added, removed }
        })
        .collect();
    tracked.append(&mut files);
    tracked.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Some(Scan { mode, base, base_name, top, branch, files: tracked, worktrees }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// `@@ -a,b +c,d @@`: where a hunk starts.
    Hunk,
    Context,
    Added,
    Removed,
    /// "Binary files differ", "\ No newline at end of file", ….
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

/// Read a unified diff for one file into lines with their numbers. The
/// file header (`diff --git`, `index`, `---`, `+++`, modes) is left out.
pub fn parse_diff(out: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("@@") {
            in_hunk = true;
            let (o, n) = hunk_starts(rest).unwrap_or((1, 1));
            (old, new) = (o, n);
            lines.push(DiffLine {
                kind: LineKind::Hunk,
                old: None,
                new: None,
                text: line.to_owned(),
            });
            continue;
        }
        if !in_hunk {
            if line.starts_with("Binary files") {
                lines.push(DiffLine {
                    kind: LineKind::Note,
                    old: None,
                    new: None,
                    text: "Binary file".into(),
                });
            }
            continue;
        }
        let text = line.get(1..).unwrap_or_default().replace('\t', "    ");
        match line.chars().next() {
            Some('+') => {
                lines.push(DiffLine { kind: LineKind::Added, old: None, new: Some(new), text });
                new += 1;
            }
            Some('-') => {
                lines.push(DiffLine { kind: LineKind::Removed, old: Some(old), new: None, text });
                old += 1;
            }
            Some('\\') => lines.push(DiffLine {
                kind: LineKind::Note,
                old: None,
                new: None,
                text: line.to_owned(),
            }),
            Some('d') if line.starts_with("diff --git") => in_hunk = false,
            _ => {
                lines.push(DiffLine {
                    kind: LineKind::Context,
                    old: Some(old),
                    new: Some(new),
                    text,
                });
                old += 1;
                new += 1;
            }
        }
    }
    lines
}

/// `-12,3 +14,5 @@ fn x` → (12, 14).
fn hunk_starts(rest: &str) -> Option<(u32, u32)> {
    let mut words = rest.split_whitespace();
    let old = words.next()?.strip_prefix('-')?;
    let new = words.next()?.strip_prefix('+')?;
    let start = |s: &str| s.split(',').next()?.parse().ok();
    Some((start(old)?, start(new)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_branch_scan() {
        let out = "HEAD topic\nMODE branch\nBASE abc123 main\nTOP /repo\n@@NUMSTAT\n3\t1\tsrc/a.rs\n-\t-\timg.png\n@@STATUS\nM\tsrc/a.rs\nA\timg.png\n@@UNTRACKED\n12\tnotes.md\n";
        let scan = parse_scan(out).unwrap().unwrap();
        assert_eq!((scan.mode, scan.branch.as_str()), (Mode::Branch, "topic"));
        assert_eq!(
            (scan.base.as_str(), scan.base_name.as_str(), scan.top.as_str()),
            ("abc123", "main", "/repo")
        );
        let paths: Vec<_> = scan.files.iter().map(|f| (f.path.as_str(), f.status)).collect();
        assert_eq!(paths, [("img.png", 'A'), ("notes.md", 'N'), ("src/a.rs", 'M')]);
        assert_eq!(scan.files[0].added, None);
        assert_eq!((scan.added(), scan.removed()), (15, 1));
    }

    #[test]
    fn an_edited_scan_with_nothing_edited_has_no_files() {
        let scan = parse_scan("MODE edited\nBASE HEAD HEAD\nTOP /repo\n").unwrap().unwrap();
        assert_eq!(scan.mode, Mode::Edited);
        assert!(scan.files.is_empty());
        assert_eq!(parse_scan("NOGIT\n"), Ok(None));
        assert!(parse_scan("fatal: something\n").is_err());
    }

    #[test]
    fn reads_the_worktrees() {
        let out = "HEAD main\nMODE working\nBASE HEAD HEAD\nTOP /r\n@@WORKTREES\n\
            worktree /r\nHEAD 1\nbranch refs/heads/main\n\n\
            worktree /r/wt/a\nHEAD 2\nbranch refs/heads/topic\n\n\
            worktree /r/wt/gone\nHEAD 3\ndetached\nprunable gitdir file points to non-existent location\n\n\
            worktree /r/wt/b\nHEAD 4\ndetached\n";
        let scan = parse_scan(out).unwrap().unwrap();
        assert_eq!((scan.mode, scan.branch.as_str()), (Mode::Working, "main"));
        let got: Vec<_> = scan.worktrees.iter().map(|w| (w.name(), w.branch.as_deref())).collect();
        assert_eq!(got, [("r", Some("main")), ("a", Some("topic")), ("b", None)]);
    }

    /// Runs [`SCAN`] for real, in a fresh repo on its main branch (so
    /// "edited" mode, or "working" with `--all`).
    #[test]
    fn edits_outside_the_checkout_are_left_out() {
        use std::process::Command;
        let dir = std::env::temp_dir().join(format!("hal-changes-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = dir.canonicalize().unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("b.txt"), "one\n").unwrap();
        std::fs::write(repo.join("é.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        std::fs::write(repo.join("b.txt"), "two\n").unwrap();
        std::fs::write(repo.join("é.txt"), "two\n").unwrap();
        let outside = std::env::temp_dir().join("hal-changes-outside.txt");
        std::fs::write(repo.join("c.txt"), "new\n").unwrap();
        std::fs::write(repo.join("with space.txt"), "line1\nline2\n").unwrap();
        let scan = |edited: &[&std::path::Path]| {
            let out = Command::new("sh")
                .args(["-c", SCAN, "sh"])
                .args(edited)
                .current_dir(&repo)
                // `core.quotePath` as git has it by default.
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            let scan = parse_scan(&String::from_utf8_lossy(&out.stdout)).unwrap().unwrap();
            scan.files.into_iter().map(|f| f.path).collect::<Vec<_>>()
        };
        assert_eq!(scan(&[&repo.join("a.txt"), &outside]), ["a.txt"]);
        // Not quoted (`"\303\251.txt"`).
        assert_eq!(scan(&[&repo.join("é.txt")]), ["é.txt"]);
        // Untracked files and filenames with spaces in edited mode.
        assert_eq!(
            scan(&[&repo.join("c.txt"), &repo.join("with space.txt")]),
            ["c.txt", "with space.txt"]
        );
        // Nothing left inside: no files, not every change in the checkout,
        // and worktrees are still reported.
        let out = Command::new("sh")
            .args(["-c", SCAN, "sh"])
            .arg(&outside)
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let early = parse_scan(&String::from_utf8_lossy(&out.stdout)).unwrap().unwrap();
        assert!(early.files.is_empty());
        assert_eq!(early.worktrees.len(), 1);
        assert_eq!(early.worktrees[0].branch.as_deref(), Some("main"));
        // The pane's scan: every change not committed yet, new files too.
        assert_eq!(
            scan(&[std::path::Path::new("--all")]),
            ["a.txt", "b.txt", "c.txt", "with space.txt", "é.txt"]
        );
        let _ = std::fs::remove_dir_all(&dir);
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

    fn run_scan_with_env(
        dir: &std::path::Path,
        args: &[&std::ffi::OsStr],
        c_locale: bool,
    ) -> Result<Option<Scan>, String> {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", SCAN, "sh"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if c_locale {
            cmd.env_remove("LANG").env_remove("LC_CTYPE").env("LC_ALL", "C");
        }
        let out = cmd.output().unwrap();
        parse_scan(&String::from_utf8_lossy(&out.stdout))
    }

    fn run_scan(dir: &std::path::Path, args: &[&std::ffi::OsStr]) -> Result<Option<Scan>, String> {
        run_scan_with_env(dir, args, false)
    }

    #[test]
    fn scan_handles_non_git_unborn_and_bare_repos() {
        let root = std::env::temp_dir().join(format!("hal-changes-edge-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();

        // Non-git folder.
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(run_scan(&plain, &[std::ffi::OsStr::new("--all")]), Ok(None));

        // Unborn repo (no commits yet): working mode with staged + untracked.
        let unborn = root.join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        run_git(&unborn, &["init", "-q"]);
        std::fs::write(unborn.join("staged.txt"), "one\ntwo\n").unwrap();
        run_git(&unborn, &["add", "staged.txt"]);
        std::fs::write(unborn.join("fresh.txt"), "hello\n").unwrap();
        let scan = run_scan(&unborn, &[std::ffi::OsStr::new("--all")]).unwrap().unwrap();
        assert_eq!(scan.mode, Mode::Working);
        assert_eq!(scan.branch, "");
        assert_eq!(
            scan.files
                .iter()
                .map(|f| (f.path.as_str(), f.status, f.added, f.removed))
                .collect::<Vec<_>>(),
            [("fresh.txt", 'N', Some(1), Some(0)), ("staged.txt", 'A', Some(2), Some(0)),]
        );

        // Bare repo: treated as not a work tree.
        let bare = root.join("bare.git");
        std::fs::create_dir_all(&bare).unwrap();
        run_git(&bare, &["init", "--bare", "-q"]);
        assert_eq!(run_scan(&bare, &[std::ffi::OsStr::new("--all")]), Ok(None));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scan_handles_branch_and_tricky_untracked_files() {
        let root = std::env::temp_dir().join(format!("hal-changes-wt-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();

        let main_dir = root.join("main");
        std::fs::create_dir_all(&main_dir).unwrap();
        run_git(&main_dir, &["init", "-q"]);
        std::fs::write(main_dir.join("keep.txt"), "a\nb\n").unwrap();
        std::fs::write(main_dir.join("drop.txt"), "bye\n").unwrap();
        run_git(&main_dir, &["add", "."]);
        run_git(&main_dir, &["commit", "-qm", "init"]);

        // Linked worktree on its own branch.
        let wt = root.join("wt-topic");
        run_git(&main_dir, &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()]);
        std::fs::write(wt.join("keep.txt"), "a\nb\nc\n").unwrap();
        std::fs::remove_file(wt.join("drop.txt")).unwrap();
        std::fs::write(wt.join("img.bin"), b"\x00\x01\x02").unwrap();
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-qm", "topic commit"]);

        // Tricky untracked files in the worktree (tested under default and C locales).
        let untracked = [
            ("my file.txt", "1\n2\n3\n", 3),
            ("é.txt", "cafe\n", 1),
            ("你好.txt", "a\nb\n", 2),
            ("-dash.txt", "x\ny\n", 2),
            ("total", "a\nb\nc\nd\n", 4),
            ("  lead.txt", "z\n", 1),
            ("no-nl.txt", "abc", 0),
        ];
        for (name, content, _) in untracked {
            std::fs::write(wt.join(name), content).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::symlink("missing-target", wt.join("broken-link")).unwrap();
            let secret = wt.join("secret.txt");
            std::fs::write(&secret, "hidden\n").unwrap();
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        }

        for c_locale in [false, true] {
            let scan = run_scan_with_env(&wt, &[std::ffi::OsStr::new("--all")], c_locale)
                .unwrap()
                .unwrap();
            assert_eq!(scan.mode, Mode::Branch);
            assert_eq!(scan.branch, "topic");
            assert_eq!(scan.base_name, "main");
            assert_eq!(scan.worktrees.len(), 2);
            assert_eq!(scan.worktrees[0].branch.as_deref(), Some("main"));
            assert_eq!(scan.worktrees[1].branch.as_deref(), Some("topic"));

            let by_path = |p: &str| scan.files.iter().find(|f| f.path == p).cloned().unwrap();
            assert_eq!(
                by_path("keep.txt"),
                FileChange {
                    path: "keep.txt".into(),
                    status: 'M',
                    added: Some(1),
                    removed: Some(0)
                }
            );
            assert_eq!(
                by_path("drop.txt"),
                FileChange {
                    path: "drop.txt".into(),
                    status: 'D',
                    added: Some(0),
                    removed: Some(1)
                }
            );
            assert_eq!(
                by_path("img.bin"),
                FileChange { path: "img.bin".into(), status: 'A', added: None, removed: None }
            );
            for (path, _, lines) in untracked {
                assert_eq!(by_path(path).added, Some(lines), "{path} (c_locale={c_locale})");
            }
            #[cfg(unix)]
            {
                assert_eq!(by_path("broken-link").added, Some(0));
                assert_eq!(by_path("secret.txt").added, Some(0));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(wt.join("secret.txt"), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_big_diff_is_cut_to_what_the_app_can_read() {
        let root = std::env::temp_dir().join(format!("hal-changes-big-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        run_git(&root, &["init", "-q"]);
        std::fs::write(root.join("gen.txt"), "old\n").unwrap();
        run_git(&root, &["add", "."]);
        run_git(&root, &["commit", "-qm", "init"]);
        // About 5 MB of new lines, tracked and untracked: more than the host keeps.
        let big = "generated line of text\n".repeat(220_000);
        std::fs::write(root.join("gen.txt"), &big).unwrap();
        std::fs::write(root.join("new.txt"), &big).unwrap();
        for (path, new) in [("gen.txt", ""), ("new.txt", "new")] {
            let out = std::process::Command::new("sh")
                .args(["-c", DIFF, "sh", "HEAD", path, new, &DIFF_BYTES.to_string()])
                .current_dir(&root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert_eq!(out.stdout.len(), DIFF_BYTES, "{path}");
            let lines = parse_diff(&String::from_utf8_lossy(&out.stdout));
            assert!(lines.len() > 1000, "{path}: {} lines", lines.len());
            assert_eq!(lines[0].kind, LineKind::Hunk, "{path}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scan_handles_detached_head() {
        let root = std::env::temp_dir().join(format!("hal-changes-detach-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();

        let main_dir = root.join("main");
        std::fs::create_dir_all(&main_dir).unwrap();
        run_git(&main_dir, &["init", "-q"]);
        std::fs::write(main_dir.join("keep.txt"), "a\nb\n").unwrap();
        run_git(&main_dir, &["add", "."]);
        run_git(&main_dir, &["commit", "-qm", "init"]);

        let wt = root.join("wt-topic");
        run_git(&main_dir, &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()]);
        std::fs::write(wt.join("keep.txt"), "a\nb\nc\n").unwrap();
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-qm", "topic commit"]);

        // Detached HEAD in the linked worktree still diffs against `main`.
        run_git(&wt, &["checkout", "-q", "--detach"]);
        let detached_wt = run_scan(&wt, &[std::ffi::OsStr::new("--all")]).unwrap().unwrap();
        assert_eq!(detached_wt.mode, Mode::Branch);
        assert_eq!(detached_wt.branch, "HEAD");
        assert_eq!(detached_wt.base_name, "main");

        // Detached HEAD in the main checkout: `main` is empty (does not borrow
        // another worktree's branch), so `--all` uses working mode against HEAD.
        run_git(&main_dir, &["checkout", "-q", "--detach"]);
        std::fs::write(main_dir.join("keep.txt"), "changed\n").unwrap();
        let detached_main = run_scan(&main_dir, &[std::ffi::OsStr::new("--all")]).unwrap().unwrap();
        assert_eq!(detached_main.mode, Mode::Working);
        assert_eq!(detached_main.branch, "HEAD");
        assert_eq!(detached_main.base_name, "HEAD");
        assert_eq!(detached_main.files.len(), 1);
        assert_eq!(detached_main.files[0].path, "keep.txt");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_hang_on_fifo_symlink() {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().join(format!("hal-changes-fifo-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();

        let fifo = root.join("pipe");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success(), "mkfifo failed");

        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("init.txt"), "ok\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-qm", "init"]);

        std::os::unix::fs::symlink(&fifo, repo.join("fifo-link")).unwrap();
        std::fs::write(repo.join("regular.txt"), "one\ntwo\n").unwrap();

        let mut child = Command::new("sh")
            .args(["-c", SCAN, "sh", "--all"])
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        // A hang never ends. The scan takes about 0.2 s, but under load its
        // dozen processes took more than 5 s, so the deadline is generous.
        let deadline = Instant::now() + Duration::from_secs(60);
        let exited = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(exited.is_some(), "SCAN hung on untracked symlink to FIFO");

        let mut stdout = String::new();
        child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
        let scan = parse_scan(&stdout).unwrap().unwrap();
        assert_eq!(
            scan.files,
            [
                FileChange {
                    path: "fifo-link".into(),
                    status: 'N',
                    added: Some(0),
                    removed: Some(0),
                },
                FileChange {
                    path: "regular.txt".into(),
                    status: 'N',
                    added: Some(2),
                    removed: Some(0),
                },
            ]
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn numbers_diff_lines() {
        let out = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -10,3 +10,4 @@ fn x()\n a\n-b\n+c\n+d\n e\n\\ No newline at end of file\n";
        let lines = parse_diff(out);
        let got: Vec<_> = lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(
            got,
            [
                (LineKind::Hunk, None, None, "@@ -10,3 +10,4 @@ fn x()"),
                (LineKind::Context, Some(10), Some(10), "a"),
                (LineKind::Removed, Some(11), None, "b"),
                (LineKind::Added, None, Some(11), "c"),
                (LineKind::Added, None, Some(12), "d"),
                (LineKind::Context, Some(12), Some(13), "e"),
                (LineKind::Note, None, None, "\\ No newline at end of file"),
            ]
        );
        assert_eq!(parse_diff("Binary files /dev/null and b/x differ\n")[0].kind, LineKind::Note);
    }
}
