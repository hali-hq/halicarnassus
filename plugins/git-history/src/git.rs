//! Asking git for a repository's history, and reading its answers. Pure:
//! the plugin runs the commands (as the user) and hands the output here.

/// Separates commits in the log, and sections in a commit's details.
const RECORD: char = '\x1e';
/// Separates a commit's fields.
const FIELD: char = '\x1f';

/// Where to look for commits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// Every branch and tag (not the stash), not just HEAD's history.
    pub all: bool,
    /// Only commits whose message has this (`author:` for the author
    /// instead), ignoring case.
    pub search: String,
}

impl Query {
    pub fn searching(&self) -> bool {
        !self.search.trim().is_empty()
    }
}

/// `git log` for `count` commits after the first `skip`.
pub fn log_args(query: &Query, skip: usize, count: usize) -> Vec<String> {
    let mut args: Vec<String> = [
        "git",
        "-c",
        "core.quotepath=off",
        "log",
        "--topo-order",
        "--no-color",
        "--decorate=full",
        "--date=format-local:%Y-%m-%d",
        // Hash, parents, author, email, time, date, refs, subject.
        "--format=%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%ad%x1f%D%x1f%s",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    args.push(format!("--skip={skip}"));
    args.push(format!("-n{count}"));
    let search = query.search.trim();
    if !search.is_empty() {
        args.extend(["-i".to_owned(), "-F".to_owned()]);
        match search.strip_prefix("author:") {
            Some(author) => args.push(format!("--author={}", author.trim())),
            None => args.push(format!("--grep={search}")),
        }
    }
    if query.all {
        args.extend(["--exclude=refs/stash".to_owned(), "--all".to_owned()]);
    }
    args.push("--".to_owned());
    args
}

/// A name pointing at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefName {
    /// A local branch; `true` if HEAD is on it.
    Branch(String, bool),
    Remote(String),
    Tag(String),
    /// HEAD, detached.
    Head,
}

impl RefName {
    /// One entry of `%D` with `--decorate=full`.
    fn parse(entry: &str) -> Option<Self> {
        let entry = entry.trim();
        if entry.is_empty() {
            return None;
        }
        if entry == "HEAD" {
            return Some(Self::Head);
        }
        if let Some(branch) = entry.strip_prefix("HEAD -> ") {
            let name = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            return Some(Self::Branch(name.to_owned(), true));
        }
        let entry = entry.strip_prefix("tag: ").unwrap_or(entry);
        if let Some(tag) = entry.strip_prefix("refs/tags/") {
            return Some(Self::Tag(tag.to_owned()));
        }
        if let Some(remote) = entry.strip_prefix("refs/remotes/") {
            // origin/HEAD only says which branch the remote's default is.
            return (!remote.ends_with("/HEAD")).then(|| Self::Remote(remote.to_owned()));
        }
        let name = entry.strip_prefix("refs/heads/").unwrap_or(entry);
        Some(Self::Branch(name.to_owned(), false))
    }
}

fn parse_refs(decoration: &str) -> Vec<RefName> {
    decoration.split(", ").filter_map(RefName::parse).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Unix seconds.
    pub time: u64,
    /// The author date, in local time (`2026-11-23`).
    pub date: String,
    pub refs: Vec<RefName>,
    pub subject: String,
}

impl Commit {
    pub fn short(&self) -> &str {
        short(&self.hash)
    }
}

pub fn short(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

/// Read [`log_args`]' output.
pub fn parse_log(out: &str) -> Vec<Commit> {
    out.split(RECORD)
        .filter_map(|record| {
            let mut f = record.trim_end_matches('\n').split(FIELD);
            let hash = f.next()?.trim();
            if hash.is_empty() {
                return None;
            }
            Some(Commit {
                hash: hash.to_owned(),
                parents: f.next()?.split_whitespace().map(str::to_owned).collect(),
                author: f.next()?.to_owned(),
                email: f.next()?.to_owned(),
                time: f.next()?.parse().unwrap_or(0),
                date: f.next()?.to_owned(),
                refs: parse_refs(f.next()?),
                subject: f.next()?.to_owned(),
            })
        })
        .collect()
}

/// What git said when it failed, for the user: its `fatal:` line, if any.
pub fn failure(out: &str) -> String {
    let line = out
        .lines()
        .find(|l| l.starts_with("fatal:"))
        .or_else(|| out.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("git failed without saying why.");
    line.strip_prefix("fatal: ").unwrap_or(line).to_owned()
}

/// One commit in full: `$1` the commit. Prints its fields, then the files
/// it changed against its first parent (or nothing, for a root commit) as
/// `--raw` and `--numstat`, NUL-separated. What git says on stderr (warnings
/// such as "exhaustive rename detection was skipped") would land in the
/// fields, so it shows only when `git show` fails (its `fatal:` is read).
pub const DETAIL: &str = r#"
c="$1"
git show -s --no-color --decorate=full --date=format-local:'%Y-%m-%d %H:%M' \
  --format='%H%x1f%P%x1f%an%x1f%ae%x1f%ad%x1f%cn%x1f%ce%x1f%cd%x1f%D%x1f%B' "$c" -- 2>/dev/null \
  || { git show -s --format=%H "$c" -- >/dev/null; exit 1; }
p=$(git rev-parse --verify -q "$c^1") || p=$(git hash-object -t tree /dev/null)
printf '\036BASE %s\n' "$p"
printf '\036RAW\n'
git -c core.quotepath=off diff --no-color --raw -z -M "$p" "$c" -- 2>/dev/null
printf '\036NUMSTAT\n'
git -c core.quotepath=off diff --no-color --numstat -z -M "$p" "$c" -- 2>/dev/null
"#;

/// One file's diff in a commit: `$1` the base, `$2` the commit, `$3` the
/// path, `$4` the path it was renamed from (if it was), `$5` the most bytes
/// to read ([`DIFF_BYTES`]).
pub const DIFF: &str = r#"
git -c core.quotepath=off diff --no-color -M "$1" "$2" -- "$3" ${4:+"$4"} | head -c "$5"
"#;

/// The most of one diff read: the host keeps only a process's last 4 MB.
pub const DIFF_BYTES: usize = 3_500_000;

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// Where it was before a rename or copy.
    pub from: Option<String>,
    /// `A`dded, `M`odified, `D`eleted, `R`enamed, `C`opied, `T`ype changed.
    pub status: char,
    /// Lines; `None` for a binary file.
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Detail {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub date: String,
    pub committer: String,
    pub committer_email: String,
    pub commit_date: String,
    pub refs: Vec<RefName>,
    pub subject: String,
    /// The message after its subject line.
    pub body: String,
    /// What the files are compared with: the first parent, or the empty tree.
    pub base: String,
    pub files: Vec<FileChange>,
}

impl Detail {
    pub fn added(&self) -> u32 {
        self.files.iter().filter_map(|f| f.added).sum()
    }

    pub fn removed(&self) -> u32 {
        self.files.iter().filter_map(|f| f.removed).sum()
    }
}

/// Read [`DETAIL`]'s output.
pub fn parse_detail(out: &str) -> Option<Detail> {
    let mut sections = out.split(RECORD);
    let head = sections.next()?;
    let mut f = head.splitn(10, FIELD);
    let hash = f.next()?.trim().to_owned();
    let parents = f.next()?.split_whitespace().map(str::to_owned).collect();
    let author = f.next()?.to_owned();
    let email = f.next()?.to_owned();
    let date = f.next()?.to_owned();
    let committer = f.next()?.to_owned();
    let committer_email = f.next()?.to_owned();
    let commit_date = f.next()?.to_owned();
    let refs = parse_refs(f.next()?);
    let message = f.next()?.trim();
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    let mut base = String::new();
    let mut raw = "";
    let mut numstat = "";
    for section in sections {
        if let Some(b) = section.strip_prefix("BASE ") {
            b.trim().clone_into(&mut base);
        } else if let Some(r) = section.strip_prefix("RAW\n") {
            raw = r;
        } else if let Some(n) = section.strip_prefix("NUMSTAT\n") {
            numstat = n;
        }
    }
    if hash.is_empty() || base.is_empty() {
        return None;
    }
    let mut files = parse_raw(raw);
    for (path, added, removed) in parse_numstat(numstat) {
        if let Some(file) = files.iter_mut().find(|f| f.path == path) {
            file.added = added;
            file.removed = removed;
        }
    }
    Some(Detail {
        hash,
        parents,
        author,
        email,
        date,
        committer,
        committer_email,
        commit_date,
        refs,
        subject: subject.trim().to_owned(),
        body: body.trim().to_owned(),
        base,
        files,
    })
}

/// `--raw -z`: `:<modes> <hashes> <status>\0<path>\0`, with two paths for
/// a rename or copy.
fn parse_raw(raw: &str) -> Vec<FileChange> {
    let mut files = Vec::new();
    let mut parts = raw.split('\0');
    while let Some(meta) = parts.next() {
        let meta = meta.trim_start_matches('\n');
        if !meta.starts_with(':') {
            continue;
        }
        let Some(status) = meta.rsplit(' ').next().and_then(|s| s.chars().next()) else { continue };
        let (from, path) = if matches!(status, 'R' | 'C') {
            (parts.next().map(str::to_owned), parts.next())
        } else {
            (None, parts.next())
        };
        let Some(path) = path else { break };
        files.push(FileChange { path: path.to_owned(), from, status, added: None, removed: None });
    }
    files
}

/// `--numstat -z`: `<added>\t<removed>\t<path>\0`, or for a rename
/// `<added>\t<removed>\t\0<from>\0<path>\0`. Binary files count `-`.
fn parse_numstat(numstat: &str) -> Vec<(String, Option<u32>, Option<u32>)> {
    let mut out = Vec::new();
    let mut parts = numstat.split('\0');
    while let Some(entry) = parts.next() {
        let mut fields = entry.trim_start_matches('\n').splitn(3, '\t');
        let (Some(a), Some(r), Some(path)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            parts.next();
            match parts.next() {
                Some(path) => path,
                None => break,
            }
        } else {
            path
        };
        out.push((path.to_owned(), a.parse().ok(), r.parse().ok()));
    }
    out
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
            (old, new) = hunk_starts(rest).unwrap_or((1, 1));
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

    /// Run `sh -c script` in `dir` with `args`, as the plugin does; stdout
    /// and stderr together, as the host keeps them.
    fn sh(dir: &std::path::Path, script: &str, args: &[&str]) -> String {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("exec 2>&1\n{script}"))
            .arg("sh")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("sh runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn details_leave_out_what_git_warns() {
        let dir = std::env::temp_dir().join(format!("git-history-detail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Two renames with a rename limit of 1: git warns that it skipped
        // exhaustive rename detection, on stderr.
        sh(
            &dir,
            "git init -q . && git config user.name t && git config user.email t@t \
             && git config diff.renameLimit 1 \
             && printf 'one\\ntwo\\nthree\\n' > a && printf 'four\\nfive\\nsix\\n' > b \
             && git add . && git commit -qm first \
             && git mv a c && git mv b d && printf 'x\\n' >> c && printf 'y\\n' >> d && git commit -aqm second",
            &[],
        );
        let out = sh(&dir, DETAIL, &["HEAD"]);
        // A commit that isn't there still says why.
        let missing = sh(&dir, DETAIL, &["nope"]);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failure(&missing).contains("nope"), "{missing}");
        let detail = parse_detail(&out).expect("details read");
        assert_eq!((detail.subject.as_str(), detail.body.as_str()), ("second", ""));
        let mut paths: Vec<&str> = detail.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["a", "b", "c", "d"]);
    }

    #[test]
    fn reads_the_log() {
        let out = "\x1eaaa\x1fbbb ccc\x1fAda\x1fada@x\x1f1700000000\x1f2023-11-14\x1fHEAD -> refs/heads/main, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1\x1fMerge it\n\x1ebbb\x1f\x1fBo\x1fbo@x\x1f1600000000\x1f2020-09-13\x1f\x1fFirst\n";
        let log = parse_log(out);
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].parents, ["bbb", "ccc"]);
        assert_eq!(
            log[0].refs,
            [
                RefName::Branch("main".into(), true),
                RefName::Remote("origin/main".into()),
                RefName::Tag("v1".into())
            ]
        );
        assert_eq!(
            (log[0].time, log[0].date.as_str(), log[0].subject.as_str()),
            (1_700_000_000, "2023-11-14", "Merge it")
        );
        assert!(log[1].parents.is_empty() && log[1].refs.is_empty());
        assert_eq!(log[1].subject, "First");
    }

    #[test]
    fn searches_the_message_or_the_author() {
        let q = |s: &str| Query { all: false, search: s.into() };
        assert!(log_args(&q("fix it"), 0, 10).contains(&"--grep=fix it".to_owned()));
        assert!(log_args(&q("author: ada"), 0, 10).contains(&"--author=ada".to_owned()));
        let all = log_args(&Query { all: true, search: String::new() }, 5, 10);
        assert!(all.iter().any(|a| a == "--all") && all.iter().any(|a| a == "--skip=5"));
        assert!(!all.iter().any(|a| a.starts_with("--grep")));
    }

    #[test]
    fn reads_a_commit_in_full() {
        let out = "aaa\x1fbbb\x1fAda\x1fada@x\x1f2023-11-14 10:00\x1fBo\x1fbo@x\x1f2023-11-15 09:00\x1frefs/heads/x\x1fSubject line\n\nThe body.\nMore.\n\n\x1eBASE bbb\n\x1eRAW\n:100644 100644 1 2 M\0src/a.rs\0:000000 100644 0 3 A\0img.png\0:100644 100644 4 5 R090\0old.rs\0new.rs\0\x1eNUMSTAT\n3\t1\tsrc/a.rs\0-\t-\timg.png\x002\t2\t\0old.rs\0new.rs\0";
        let d = parse_detail(out).unwrap();
        assert_eq!(
            (d.subject.as_str(), d.body.as_str(), d.base.as_str()),
            ("Subject line", "The body.\nMore.", "bbb")
        );
        assert_eq!(d.refs, [RefName::Branch("x".into(), false)]);
        let files: Vec<_> = d
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.from.as_deref(), f.status, f.added, f.removed))
            .collect();
        assert_eq!(
            files,
            [
                ("src/a.rs", None, 'M', Some(3), Some(1)),
                ("img.png", None, 'A', None, None),
                ("new.rs", Some("old.rs"), 'R', Some(2), Some(2)),
            ]
        );
        assert_eq!((d.added(), d.removed()), (5, 3));
    }

    #[test]
    fn a_root_commit_has_no_parents() {
        let out = "aaa\x1f\x1fAda\x1fa@x\x1fd\x1fAda\x1fa@x\x1fd\x1f\x1fFirst\n\x1eBASE 4b825dc\n\x1eRAW\n\x1eNUMSTAT\n";
        let d = parse_detail(out).unwrap();
        assert!(d.parents.is_empty() && d.files.is_empty());
        assert_eq!(d.body, "");
    }

    #[test]
    fn says_why_git_failed() {
        assert_eq!(
            failure("fatal: not a git repository (or any of the parent directories): .git\n"),
            "not a git repository (or any of the parent directories): .git"
        );
        assert_eq!(failure(""), "git failed without saying why.");
    }

    #[test]
    fn numbers_diff_lines() {
        let out = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -10,3 +10,4 @@ fn x()\n a\n-b\n+c\n+d\n e\n\\ No newline at end of file\n";
        let got: Vec<_> = parse_diff(out).into_iter().map(|l| (l.kind, l.old, l.new)).collect();
        assert_eq!(
            got,
            [
                (LineKind::Hunk, None, None),
                (LineKind::Context, Some(10), Some(10)),
                (LineKind::Removed, Some(11), None),
                (LineKind::Added, None, Some(11)),
                (LineKind::Added, None, Some(12)),
                (LineKind::Context, Some(12), Some(13)),
                (LineKind::Note, None, None),
            ]
        );
    }
}
