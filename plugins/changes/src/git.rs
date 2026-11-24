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
git rev-parse --is-inside-work-tree >/dev/null 2>&1 || { echo NOGIT; exit 0; }
top=$(git rev-parse --show-toplevel) || exit 1
cd "$top" || exit 1
head=$(git rev-parse --abbrev-ref HEAD 2>/dev/null)
main=$(git worktree list --porcelain | sed -n 's#^branch refs/heads/##p' | head -n 1)
base=""
if [ -n "$main" ] && [ "$head" != "$main" ]; then
  base=$(git merge-base HEAD "$main" 2>/dev/null)
fi
echo "HEAD $head"
if [ -n "$base" ]; then
  echo "MODE branch"
  echo "BASE $base $main"
  set --
elif [ -n "$all" ]; then
  echo "MODE working"
  if git rev-parse --verify -q HEAD >/dev/null; then base=HEAD; else base=$(git hash-object -t tree /dev/null); fi
  echo "BASE $base HEAD"
else
  echo "MODE edited"
  if git rev-parse --verify -q HEAD >/dev/null; then base=HEAD; else base=$(git hash-object -t tree /dev/null); fi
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
  [ $# -eq 0 ] && { echo "TOP $top"; exit 0; }
fi
echo "TOP $top"
echo "@@NUMSTAT"
git -c core.quotePath=false diff --no-renames --numstat "$base" -- "$@"
echo "@@STATUS"
git -c core.quotePath=false diff --no-renames --name-status "$base" -- "$@"
echo "@@UNTRACKED"
git -c core.quotePath=false ls-files --others --exclude-standard -- "$@" | head -n 500 | while IFS= read -r f; do
  n=$(wc -l < "$f" 2>/dev/null | tr -d ' ')
  printf '%s\t%s\n' "${n:-0}" "$f"
done
echo "@@WORKTREES"
git worktree list --porcelain
"#;

/// One file's diff: `$1` the base, `$2` the path (from the top), `$3`
/// "new" for an untracked file.
pub const DIFF: &str = r#"
if [ "$3" = new ]; then
  git -c core.quotePath=false diff --no-index -- /dev/null "$2"
  exit 0
fi
git -c core.quotePath=false diff --no-renames "$1" -- "$2"
"#;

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

#[derive(Clone, Debug, PartialEq)]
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
    let mut statuses: Vec<(String, char)> = Vec::new();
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
                    statuses.push((path.to_owned(), c));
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
            let status = statuses.iter().find(|(p, _)| *p == path).map_or('M', |(_, c)| *c);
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
        // Nothing left inside: no files, not every change in the checkout.
        assert!(scan(&[&outside]).is_empty());
        // The pane's scan: every change not committed yet, new files too.
        assert_eq!(scan(&[std::path::Path::new("--all")]), ["a.txt", "b.txt", "c.txt", "é.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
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
