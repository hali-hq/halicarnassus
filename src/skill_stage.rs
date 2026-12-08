//! `hal skills stage`: copy skill packages a provider passes on into a
//! private package, checked with the resolver's own rules (`skill_front`).
//! The Antigravity plugin runs it as a child process: it can't open files
//! itself, and a shell can't open them without following links.
//!
//! ```text
//! hal skills stage <provider> <package> (<index> <skills folder> <folder> <name> <manual 0|1>)…
//! ```
//!
//! It writes only in the app's data folder (`HAL_DATA_DIR`, or the one the
//! app uses): the package is `imported-skills/<provider>/<package>`, which
//! must already be there (the provider's launcher makes it, with an empty
//! `.agents/skills`), and the copies are staged in a folder it makes anew,
//! `imported-skills/<provider>-staging/<package>`; if that's there
//! already, nothing is copied. Nothing else is created or removed.
//!
//! Candidates are tried in order; the first of each name whose copy passes
//! wins, at most [`MAX_PER_NAME`] of a name are tried. Each is copied from
//! `<skills folder>/<folder>` into `<staging>/<index>`:
//!
//! - The skills folder is opened by path and must be that path once open
//!   (its real path, from the open descriptor). Everything below it is
//!   opened relative to its parent's descriptor, never following a link,
//!   and checked once open to be what was listed (folder or regular file,
//!   same device and inode). Links, FIFOs, devices and odd names refuse
//!   the skill. Files are opened without blocking.
//! - Bounds hold while copying, whatever the files claim: [`MAX_ENTRIES`]
//!   entries, [`MAX_DEPTH`] levels, [`MAX_SKILL_BYTES`] bytes a skill (fewer
//!   if the package is nearly full: [`MAX_PACKAGE_BYTES`], counting only
//!   the copies that pass). A file is read up to what's left plus one byte.
//! - The copy is then read the resolver's way: SKILL.md's frontmatter must
//!   name it as chosen or not at all. Only the user's (the frontmatter, a
//!   Codex `agents/openai.yaml` that isn't plain `true` or can't be read
//!   whole within `skill_front::MAX_POLICY`, or the resolver's own verdict) passes
//!   only when the frontmatter says a plain `disable-model-invocation:
//!   true`, which the receiving CLI honours; otherwise it's refused. A copy
//!   never makes a skill looser than the resolver found it.
//!
//! The copies that pass are moved under `<staging>/skills/<name>`, which
//! replaces `<package>/.agents/skills` (made empty by the launcher) in one
//! rename. Then one JSON line per candidate, `{"i", "name", "passed",
//! "user_only", "description", "bytes"}` or `{"i", "passed": false, "why"}`
//! with a constant reason, and last `{"done": true}`. Output without that
//! last line (a crash, a kill, an older `hal` without this command) means
//! nothing may be used. Staging is removed at the end.
//!
//! Limits (the threat model): the checks above stop a skill folder from
//! reaching outside itself as it was found, and stop what a skill says
//! from loosening its policy. They don't defend against someone who can
//! already write to the user's trusted repository, home skills folders or
//! the app's data folder, and races there (a part swapped for a link
//! between listing and opening, a file growing as it's read) are caught
//! when they're seen, not ruled out.

// Records carry constant reasons only, by design (no OS error text or
// paths reach the plugin's log), so errors map to them on purpose.
#![expect(clippy::map_err_ignore, reason = "constant refusal reasons, by design")]

use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsFd as _, AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd},
        unix::ffi::OsStrExt as _,
    },
    path::Path,
};

use crate::skill_front::{self, frontmatter, valid_name};

/// Files and folders in one skill, at most.
pub const MAX_ENTRIES: usize = 256;
/// Folder levels in one skill (the skill's own folder is the first).
pub const MAX_DEPTH: usize = 4;
/// Bytes of file contents in one skill.
pub const MAX_SKILL_BYTES: u64 = 8 * 1024 * 1024;
/// Bytes of file contents in a package (the copies that pass).
pub const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
/// How much of SKILL.md is read: the resolver's.
const MAX_HEADER: u64 = 16 * 1024;
/// How much of `agents/openai.yaml` is read: one byte past what's taken.
const POLICY_READ: u64 = skill_front::MAX_POLICY as u64 + 1;
/// Candidates of one name tried, at most.
pub const MAX_PER_NAME: usize = 4;
/// Version of the output, in its first line.
const VERSION: u64 = 1;

/// One skill to try.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub index: u64,
    /// The skills folder (canonical, as the resolver found it).
    pub root: String,
    /// The skill's folder in it.
    pub folder: String,
    pub name: String,
    /// The resolver found it only the user's.
    pub manual_only: bool,
}

/// What became of a candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Passed {
        user_only: bool,
        description: String,
        bytes: u64,
    },
    /// Why not, as constant text.
    Refused(&'static str),
}

/// Run `hal skills stage` with `args` (after `skills stage`): print the
/// record and exit 0, or print why not and exit 2 (no `done` line).
pub fn run(args: &[String]) -> std::process::ExitCode {
    let mut out = io::stdout().lock();
    let Some((provider, package, candidates)) = parse(args) else {
        drop(writeln!(out, "{}", serde_json::json!({ "stage": VERSION, "error": "usage" })));
        return std::process::ExitCode::from(2);
    };
    // SAFETY: `umask` only sets this process's file mode mask; it can't fail.
    unsafe { libc::umask(0o077) };
    let data_dir = crate::locations::data_dir();
    let staged = stage(&data_dir, provider, package, &candidates);
    let mut lines = vec![serde_json::json!({ "stage": VERSION })];
    for (c, outcome) in candidates.iter().zip(&staged) {
        lines.push(match outcome {
            Outcome::Passed { user_only, description, bytes } => serde_json::json!({
                "i": c.index, "name": c.name, "passed": true, "user_only": user_only,
                "description": description, "bytes": bytes,
            }),
            Outcome::Refused(why) => {
                serde_json::json!({ "i": c.index, "passed": false, "why": why })
            }
        });
    }
    lines.push(serde_json::json!({ "done": true }));
    for line in lines {
        if writeln!(out, "{line}").is_err() {
            return std::process::ExitCode::from(2);
        }
    }
    std::process::ExitCode::SUCCESS
}

/// `<provider> <package> (<index> <root> <folder> <name> <0|1>)…`.
fn parse(args: &[String]) -> Option<(&str, &str, Vec<Candidate>)> {
    let [provider, package, rest @ ..] = args else { return None };
    if rest.len() % 5 != 0 || !valid_provider(provider) || !valid_package(package) {
        return None;
    }
    let candidates = rest
        .chunks(5)
        .map(|c| {
            Some(Candidate {
                index: c[0].parse().ok()?,
                root: c[1].clone(),
                folder: c[2].clone(),
                name: c[3].clone(),
                manual_only: match c[4].as_str() {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((provider, package, candidates))
}

/// A provider's folder name: lowercase letters, as `antigravity`.
fn valid_provider(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase())
}

/// A package's folder name: letters, digits and `-`.
fn valid_package(name: &str) -> bool {
    (1..=128).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Stage, check and publish `candidates` into `provider`'s `package`
/// under `data_dir`: what became of each, in order. If publishing fails,
/// none passed.
pub fn stage(
    data_dir: &Path,
    provider: &str,
    package: &str,
    candidates: &[Candidate],
) -> Vec<Outcome> {
    let refuse_all = |why| candidates.iter().map(|_| Outcome::Refused(why)).collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    if !valid_provider(provider) || !valid_package(package) {
        return refuse_all("staging-failed");
    }
    // The real path of the app's folder, so opening below it can check
    // nothing was swapped for a link.
    let Ok(imported) = dunce::canonicalize(data_dir.join("imported-skills")) else {
        return refuse_all("staging-failed");
    };
    let package = imported.join(provider).join(package);
    let root = imported.join(format!("{provider}-staging"));
    if std::fs::create_dir_all(&root).is_err() || open_path(&root).is_err() {
        return refuse_all("staging-failed");
    }
    let staging = root.join(package.file_name().unwrap_or_default());
    // Made here, or nothing: one that's there already isn't ours to empty.
    let Ok(stage_dir) = make_dir(&staging) else { return refuse_all("staging-failed") };
    let outcomes = stage_in(&staging, stage_dir.as_fd(), &package, candidates);
    drop(std::fs::remove_dir_all(&staging));
    outcomes
}

/// [`stage`] in `staging` (made by it, open as `stage_dir`).
fn stage_in(
    staging: &Path,
    stage_dir: BorrowedFd<'_>,
    package: &Path,
    candidates: &[Candidate],
) -> Vec<Outcome> {
    let refuse_all = |why| candidates.iter().map(|_| Outcome::Refused(why)).collect();
    let Ok(skills_dir) = make_dir(&staging.join("skills")) else {
        return refuse_all("staging-failed");
    };
    let mut outcomes = Vec::with_capacity(candidates.len());
    let mut won: Vec<String> = Vec::new();
    let mut tried: Vec<(String, usize)> = Vec::new();
    let mut used = 0;
    for c in candidates {
        let key = c.name.to_lowercase();
        let outcome = if won.contains(&key) {
            Outcome::Refused("name-taken")
        } else if bump(&mut tried, &key) > MAX_PER_NAME {
            Outcome::Refused("too-many-of-a-name")
        } else {
            let limit = MAX_SKILL_BYTES.min(MAX_PACKAGE_BYTES.saturating_sub(used));
            let outcome = try_one(stage_dir, c, limit);
            let at = CString::new(c.index.to_string()).unwrap_or_default();
            match outcome {
                Outcome::Passed { bytes, .. }
                    if rename_at(stage_dir, &at, skills_dir.as_fd(), &c.name).is_ok() =>
                {
                    used += bytes;
                    won.push(key);
                    outcome
                }
                Outcome::Passed { .. } => Outcome::Refused("copy-failed"),
                Outcome::Refused(why) => {
                    drop(std::fs::remove_dir_all(staging.join(c.index.to_string())));
                    Outcome::Refused(why)
                }
            }
        };
        outcomes.push(outcome);
    }
    if !won.is_empty() && publish(staging, package).is_err() {
        outcomes = refuse_all("publish-failed");
    }
    drop(std::fs::remove_dir_all(staging));
    outcomes
}

/// Count one more try of `key`: how many so far.
fn bump(tried: &mut Vec<(String, usize)>, key: &str) -> usize {
    if let Some((_, n)) = tried.iter_mut().find(|(k, _)| k == key) {
        *n += 1;
        return *n;
    }
    tried.push((key.to_owned(), 1));
    1
}

/// Replace `<package>/.agents/skills` (empty) with `<staging>/skills`.
fn publish(staging: &Path, package: &Path) -> io::Result<()> {
    let agents = open_path(&package.join(".agents"))?;
    let stage = open_path(staging)?;
    rename_at(stage.as_fd(), c"skills", agents.as_fd(), "skills")
}

/// Copy candidate `c` into `<stage>/<index>` with at most `limit` bytes,
/// and check the copy.
fn try_one(stage: BorrowedFd<'_>, c: &Candidate, limit: u64) -> Outcome {
    if !valid_name(&c.name) {
        return Outcome::Refused("bad-name");
    }
    if c.folder.is_empty() || c.folder.contains('/') || c.folder == "." || c.folder == ".." {
        return Outcome::Refused("bad-folder");
    }
    let Ok(folder) = CString::new(c.folder.as_str()) else { return Outcome::Refused("bad-folder") };
    let Ok(at) = CString::new(c.index.to_string()) else { return Outcome::Refused("bad-folder") };
    let Ok(root) = open_path(Path::new(&c.root)) else { return Outcome::Refused("moved") };
    let src = match stat_at(root.as_fd(), &folder) {
        Ok(st) if kind(&st) == libc::S_IFDIR => {
            match open_dir_checked(root.as_fd(), &folder, &st) {
                Ok(dir) => dir,
                Err(why) => return Outcome::Refused(why),
            }
        }
        Ok(_) => return Outcome::Refused("not-a-folder"),
        Err(_) => return Outcome::Refused("moved"),
    };
    if mkdir_at(stage, &at).is_err() {
        return Outcome::Refused("copy-failed");
    }
    let Ok(dst) = open_at(stage, &at, libc::O_RDONLY | libc::O_DIRECTORY) else {
        return Outcome::Refused("copy-failed");
    };
    let mut copy = Copy { entries: 0, bytes: 0, limit };
    if let Err(why) = copy.dir(src.as_fd(), dst.as_fd(), 1) {
        return Outcome::Refused(why);
    }
    match check(dst.as_fd(), c) {
        Ok((user_only, description)) => {
            Outcome::Passed { user_only, description, bytes: copy.bytes }
        }
        Err(why) => Outcome::Refused(why),
    }
}

/// Read the staged copy in `dir` as the resolver would: whether it's only
/// the user's (kept so by the receiving CLI) and its description.
fn check(dir: BorrowedFd<'_>, c: &Candidate) -> Result<(bool, String), &'static str> {
    let skill = read_file(dir, c"SKILL.md", MAX_HEADER).map_err(|_| "no-skill-md")?;
    let front = frontmatter(&skill).map_err(|_| "frontmatter")?;
    if front.name.as_deref().is_some_and(|n| n != c.name) {
        return Err("named-otherwise");
    }
    let manual = c.manual_only || front.manual_only || policy_manual_only(dir);
    if manual && !front.plain_true {
        return Err("manual-only-unkept");
    }
    Ok((manual, front.description))
}

/// Whether the copy's `agents/openai.yaml` makes it only the user's: it
/// says so, or it's there but can't be read whole.
fn policy_manual_only(dir: BorrowedFd<'_>) -> bool {
    let agents = match open_at(dir, c"agents", libc::O_RDONLY | libc::O_DIRECTORY) {
        Ok(agents) => agents,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => return false,
        Err(_) => return true,
    };
    match stat_at(agents.as_fd(), c"openai.yaml") {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return false,
        Err(_) => return true,
        Ok(_) => {}
    }
    match read_file(agents.as_fd(), c"openai.yaml", POLICY_READ) {
        // A longer one reads as too long: manual-only.
        Ok(text) => skill_front::policy_manual_only(&text),
        Err(_) => true,
    }
}

/// A copy in progress: what's been taken so far.
struct Copy {
    entries: usize,
    bytes: u64,
    limit: u64,
}

impl Copy {
    /// Copy folder `src` (at `depth`, the skill's own being 1) into `dst`.
    fn dir(
        &mut self,
        src: BorrowedFd<'_>,
        dst: BorrowedFd<'_>,
        depth: usize,
    ) -> Result<(), &'static str> {
        for name in list(src, MAX_ENTRIES + 1 - self.entries).map_err(|_| "unreadable")? {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return Err("too-many-files");
            }
            if !plain_name(&name) {
                return Err("odd-names");
            }
            let st = stat_at(src, &name).map_err(|_| "moved")?;
            match kind(&st) {
                libc::S_IFDIR => {
                    if depth >= MAX_DEPTH {
                        return Err("too-deep");
                    }
                    let sub = open_dir_checked(src, &name, &st)?;
                    mkdir_at(dst, &name).map_err(|_| "copy-failed")?;
                    let out = open_at(dst, &name, libc::O_RDONLY | libc::O_DIRECTORY)
                        .map_err(|_| "copy-failed")?;
                    self.dir(sub.as_fd(), out.as_fd(), depth + 1)?;
                }
                libc::S_IFREG => self.file(src, dst, &name, &st)?,
                _ => return Err("links-or-special-files"),
            }
        }
        Ok(())
    }

    /// Copy regular file `name` (listed as `st`), within the byte budget.
    fn file(
        &mut self,
        src: BorrowedFd<'_>,
        dst: BorrowedFd<'_>,
        name: &CStr,
        st: &libc::stat,
    ) -> Result<(), &'static str> {
        let input =
            open_at(src, name, libc::O_RDONLY | libc::O_NONBLOCK).map_err(|e| refusal(&e))?;
        let opened = fstat(input.as_fd()).map_err(|_| "unreadable")?;
        if kind(&opened) != libc::S_IFREG {
            return Err("links-or-special-files");
        }
        if !same(&opened, st) {
            return Err("moved");
        }
        // Owner bits only (the mask is 077): an executable stays one.
        let mode = libc::mode_t::from(st.st_mode) & 0o700;
        let output = create_at(dst, name, mode).map_err(|_| "copy-failed")?;
        let left = self.limit.saturating_sub(self.bytes);
        let mut reader = File::from(input).take(left + 1);
        let mut writer = File::from(output);
        let n = io::copy(&mut reader, &mut writer).map_err(|_| "copy-failed")?;
        if n > left {
            return Err("too-big");
        }
        self.bytes += n;
        Ok(())
    }
}

/// What a file name may be: printable, no line breaks, valid UTF-8.
fn plain_name(name: &CStr) -> bool {
    name.to_str().is_ok_and(|n| !n.chars().any(char::is_control))
}

/// Why opening without following a link failed, as a refusal.
fn refusal(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(libc::ELOOP | libc::EMLINK) => "links-or-special-files",
        Some(libc::ENOENT | libc::ENOTDIR) => "moved",
        _ => "unreadable",
    }
}

/// Open folder `name` in `dir`, listed as `st`: it must still be that
/// folder once open.
fn open_dir_checked(
    dir: BorrowedFd<'_>,
    name: &CStr,
    st: &libc::stat,
) -> Result<OwnedFd, &'static str> {
    let sub = open_at(dir, name, libc::O_RDONLY | libc::O_DIRECTORY).map_err(|e| refusal(&e))?;
    let opened = fstat(sub.as_fd()).map_err(|_| "unreadable")?;
    if kind(&opened) != libc::S_IFDIR || !same(&opened, st) {
        return Err("moved");
    }
    Ok(sub)
}

/// Up to `max` bytes of regular file `name` in `dir`, as text.
fn read_file(dir: BorrowedFd<'_>, name: &CStr, max: u64) -> io::Result<String> {
    let fd = open_at(dir, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
    if kind(&fstat(fd.as_fd())?) != libc::S_IFREG {
        return Err(io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    File::from(fd).take(max).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn kind(st: &libc::stat) -> libc::mode_t {
    libc::mode_t::from(st.st_mode) & libc::S_IFMT
}

fn same(a: &libc::stat, b: &libc::stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

fn cvt(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(ret) }
}

/// Open `name` in `dir` with `flags`, never following a link.
fn open_at(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated
    // string, both live for the call.
    let fd = cvt(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) })?;
    // SAFETY: `openat` returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Create file `name` in `dir` (it mustn't exist), for writing.
fn create_at(dir: BorrowedFd<'_>, name: &CStr, mode: libc::mode_t) -> io::Result<OwnedFd> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: as in `open_at`; the mode is passed as the variadic argument
    // `openat` reads with `O_CREAT`, promoted to `c_uint` as C does.
    let fd = cvt(unsafe {
        libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, libc::c_uint::from(mode))
    })?;
    // SAFETY: `openat` returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn mkdir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated string.
    cvt(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) }).map(drop)
}

fn rename_at(from: BorrowedFd<'_>, name: &CStr, to: BorrowedFd<'_>, new: &str) -> io::Result<()> {
    let new = CString::new(new)?;
    // SAFETY: both descriptors are open and both names NUL-terminated.
    cvt(unsafe { libc::renameat(from.as_raw_fd(), name.as_ptr(), to.as_raw_fd(), new.as_ptr()) })
        .map(drop)
}

/// `lstat` of `name` in `dir`.
fn stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` has room for a `stat`, which `fstatat` fills on success.
    cvt(unsafe {
        libc::fstatat(dir.as_raw_fd(), name.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW)
    })?;
    // SAFETY: `fstatat` succeeded, so it wrote the whole `stat`.
    Ok(unsafe { st.assume_init() })
}

fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` has room for a `stat`, which `fstat` fills on success.
    cvt(unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) })?;
    // SAFETY: `fstat` succeeded, so it wrote the whole `stat`.
    Ok(unsafe { st.assume_init() })
}

/// Open folder `path` by path (its last part not a link) and check that
/// the folder opened is at `path`: nothing above it was swapped for a link
/// leading elsewhere.
fn open_path(path: &Path) -> io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c` is a NUL-terminated string that lives for the call.
    let fd = cvt(unsafe { libc::open(c.as_ptr(), flags) })?;
    // SAFETY: `open` returned a new descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if real_path(fd.as_fd())?.as_os_str() != path.as_os_str() {
        return Err(io::Error::other("not where it was found"));
    }
    Ok(fd)
}

/// The path of what `fd` is open on.
#[cfg(target_os = "macos")]
fn real_path(fd: BorrowedFd<'_>) -> io::Result<std::path::PathBuf> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: `F_GETPATH` writes a NUL-terminated path of at most
    // `PATH_MAX` bytes into `buf`, which has that room.
    cvt(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) })?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(std::ffi::OsStr::from_bytes(&buf[..end]).into())
}

#[cfg(not(target_os = "macos"))]
fn real_path(fd: BorrowedFd<'_>) -> io::Result<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// Up to `max` names in folder `dir` (`.` and `..` aside).
fn list(dir: BorrowedFd<'_>, max: usize) -> io::Result<Vec<CString>> {
    // `fdopendir` takes the descriptor over: give it a copy.
    let copy = dir.try_clone_to_owned()?;
    let raw = std::os::fd::IntoRawFd::into_raw_fd(copy);
    // SAFETY: `raw` is an open folder descriptor; on success `fdopendir`
    // owns it (closed by `closedir`).
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `raw` is still ours to close.
        unsafe { libc::close(raw) };
        return Err(error);
    }
    let mut names = Vec::new();
    let mut failed = None;
    while names.len() < max {
        set_errno(0);
        // SAFETY: `stream` is a live directory stream.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            // The end, or an error: only errno tells them apart.
            let error = io::Error::last_os_error();
            if error.raw_os_error().is_some_and(|e| e != 0) {
                failed = Some(error);
            }
            break;
        }
        // SAFETY: `readdir` returned a live entry (not null, checked), valid
        // until the next `readdir`. Entries are only as long as their name,
        // so this takes `d_name`'s address without making a reference to
        // the whole declared array (as std does).
        let name: *const libc::c_char = unsafe { std::ptr::addr_of!((*entry).d_name).cast() };
        // SAFETY: as above: a NUL-terminated string, read before the next
        // `readdir`.
        let name = unsafe { CStr::from_ptr(name) };
        if name != c"." && name != c".." {
            names.push(name.to_owned());
        }
    }
    // SAFETY: `stream` came from `fdopendir` and is closed once.
    unsafe { libc::closedir(stream) };
    failed.map_or(Ok(names), Err)
}

/// Set this thread's `errno`.
fn set_errno(value: libc::c_int) {
    // SAFETY: the platform's errno accessor has no preconditions.
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    let errno = unsafe { libc::__error() };
    // SAFETY: as above.
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    // SAFETY: as above.
    #[cfg(target_os = "android")]
    let errno = unsafe { libc::__errno() };
    // SAFETY: it points at this thread's `errno`, valid for the thread's
    // life.
    unsafe { *errno = value };
}

/// Make folder `path` (its parent must exist) and open it.
fn make_dir(path: &Path) -> io::Result<OwnedFd> {
    std::fs::create_dir(path)?;
    open_path(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("hal-stage-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dunce::canonicalize(dir).unwrap())
        }

        fn skill(&self, root: &str, folder: &str, front: &str) -> Candidate {
            let dir = self.0.join(root).join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\n{front}description: d\n---\nBody\n"),
            )
            .unwrap();
            Candidate {
                index: 0,
                root: self.0.join(root).to_string_lossy().into_owned(),
                folder: folder.into(),
                name: folder.into(),
                manual_only: false,
            }
        }

        fn package(&self) -> std::path::PathBuf {
            let package = self.0.join("imported-skills/antigravity/pkg");
            std::fs::create_dir_all(package.join(".agents/skills")).unwrap();
            package
        }

        fn run(&self, candidates: &[Candidate]) -> Vec<Outcome> {
            let mut candidates = candidates.to_vec();
            for (i, c) in candidates.iter_mut().enumerate() {
                c.index = i as u64;
            }
            self.package();
            stage(&self.0, "antigravity", "pkg", &candidates)
        }

        fn published(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.package().join(".agents/skills"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    fn refused(outcome: &Outcome) -> Option<&'static str> {
        match outcome {
            Outcome::Refused(why) => Some(why),
            Outcome::Passed { .. } => None,
        }
    }

    #[test]
    fn copies_files_and_exec_bits_and_publishes_once() {
        let d = Dir::new();
        let c = d.skill("skills", "notes", "name: notes\n");
        let dir = d.0.join("skills/notes");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/run.sh"), "#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(
            dir.join("scripts/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let out = d.run(&[c]);
        assert!(
            matches!(&out[0], Outcome::Passed { user_only: false, description, .. } if description == "d")
        );
        let copied = d.package().join(".agents/skills/notes/scripts/run.sh");
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "#!/bin/sh\necho ok\n");
        assert_eq!(std::fs::metadata(&copied).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!d.0.join("imported-skills/antigravity-staging/pkg").exists(), "staging goes");
    }

    #[test]
    fn the_apps_folders_may_be_named_through_a_link() {
        // `/tmp` is `/private/tmp` on macOS: the app's data folder may be
        // named either way.
        let d = Dir::new();
        let c = d.skill("skills", "notes", "");
        d.package();
        let alias = std::env::temp_dir().join(format!("hal-stage-alias-{}", uuid::Uuid::new_v4()));
        std::os::unix::fs::symlink(&d.0, &alias).unwrap();
        let out = stage(&alias, "antigravity", "pkg", &[c]);
        drop(std::fs::remove_file(&alias));
        assert!(refused(&out[0]).is_none(), "{out:?}");
        assert_eq!(d.published(), ["notes"]);
    }

    #[test]
    fn links_fifos_and_odd_names_refuse_a_skill() {
        let d = Dir::new();
        let link = d.skill("skills", "link", "");
        std::os::unix::fs::symlink("/etc/hosts", d.0.join("skills/link/hosts")).unwrap();
        let fifo = d.skill("skills", "fifo", "");
        let path = CString::new(d.0.join("skills/fifo/pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let odd = d.skill("skills", "odd", "");
        std::fs::write(d.0.join("skills/odd/a\nb"), "x").unwrap();
        let out = d.run(&[link, fifo, odd]);
        let why: Vec<_> = out.iter().map(refused).collect();
        assert_eq!(
            why,
            [Some("links-or-special-files"), Some("links-or-special-files"), Some("odd-names")]
        );
        assert!(d.published().is_empty());
    }

    #[test]
    fn a_component_swapped_for_a_link_or_fifo_is_refused_once_open() {
        let d = Dir::new();
        let dir = d.0.join("skill");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("file"), "x").unwrap();
        let src = open_path(&dir).unwrap();
        // Listed as a folder, then swapped for a link before it's opened.
        let listed = stat_at(src.as_fd(), c"sub").unwrap();
        // Its replacement, made while it exists so it can't reuse its inode
        // (Linux hands a freed one straight back out).
        std::fs::create_dir(d.0.join("other")).unwrap();
        std::fs::remove_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("sub")).unwrap();
        // (macOS says ENOTDIR for a link opened as a folder without
        // following it.)
        assert!(open_dir_checked(src.as_fd(), c"sub", &listed).is_err());
        // Swapped for another folder: not what was listed.
        std::fs::remove_file(dir.join("sub")).unwrap();
        std::fs::rename(d.0.join("other"), dir.join("sub")).unwrap();
        assert_eq!(open_dir_checked(src.as_fd(), c"sub", &listed).err(), Some("moved"));
        // A file swapped for a FIFO: opened without blocking, then refused.
        let listed = stat_at(src.as_fd(), c"file").unwrap();
        std::fs::remove_file(dir.join("file")).unwrap();
        let path = CString::new(dir.join("file").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let out = Dir::new();
        let dst = open_path(&out.0).unwrap();
        let mut copy = Copy { entries: 0, bytes: 0, limit: 100 };
        assert_eq!(
            copy.file(src.as_fd(), dst.as_fd(), c"file", &listed),
            Err("links-or-special-files")
        );
    }

    #[test]
    fn a_skills_folder_reached_through_a_link_is_refused() {
        let d = Dir::new();
        let mut c = d.skill("real", "notes", "");
        std::os::unix::fs::symlink(d.0.join("real"), d.0.join("alias")).unwrap();
        c.root = d.0.join("alias").to_string_lossy().into_owned();
        assert_eq!(refused(&d.run(&[c])[0]), Some("moved"));
        // A folder above it swapped for a link: its real path differs.
        let mut c = d.skill("up/skills", "notes", "");
        std::fs::rename(d.0.join("up"), d.0.join("up2")).unwrap();
        std::os::unix::fs::symlink(d.0.join("up2"), d.0.join("up")).unwrap();
        c.root = d.0.join("up/skills").to_string_lossy().into_owned();
        assert_eq!(refused(&d.run(&[c])[0]), Some("moved"));
    }

    #[test]
    fn bytes_are_bounded_while_copying_whatever_the_file_says() {
        let d = Dir::new();
        let dir = d.0.join("skill");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("big"), vec![b'x'; 100]).unwrap();
        let src = open_path(&dir).unwrap();
        let listed = stat_at(src.as_fd(), c"big").unwrap();
        // It grows after it was listed: the limit holds on what's read.
        std::fs::write(dir.join("big"), vec![b'x'; 300]).unwrap();
        let out = Dir::new();
        let dst = open_path(&out.0).unwrap();
        let mut copy = Copy { entries: 0, bytes: 0, limit: 200 };
        assert_eq!(copy.file(src.as_fd(), dst.as_fd(), c"big", &listed), Err("too-big"));
        let mut copy = Copy { entries: 0, bytes: 0, limit: 300 };
        std::fs::remove_file(out.0.join("big")).unwrap();
        assert_eq!(copy.file(src.as_fd(), dst.as_fd(), c"big", &listed), Ok(()));
        assert_eq!(copy.bytes, 300);
        // A sparse file counts in full.
        let d = Dir::new();
        let c = d.skill("skills", "sparse", "");
        let f = File::create(d.0.join("skills/sparse/hole")).unwrap();
        f.set_len(MAX_SKILL_BYTES + 1).unwrap();
        assert_eq!(refused(&d.run(&[c])[0]), Some("too-big"));
    }

    #[test]
    fn entries_and_depth_are_bounded() {
        let d = Dir::new();
        let many = d.skill("skills", "many", "");
        for i in 0..MAX_ENTRIES {
            std::fs::write(d.0.join(format!("skills/many/f{i}")), "").unwrap();
        }
        let deep = d.skill("skills", "deep", "");
        std::fs::create_dir_all(d.0.join("skills/deep/a/b/c/d")).unwrap();
        let fine = d.skill("skills", "fine", "");
        std::fs::create_dir_all(d.0.join("skills/fine/a/b/c")).unwrap();
        let out = d.run(&[many, deep, fine]);
        assert_eq!(
            out.iter().map(refused).collect::<Vec<_>>(),
            [Some("too-many-files"), Some("too-deep"), None]
        );
    }

    #[test]
    fn only_published_bytes_count_against_the_package() {
        let d = Dir::new();
        // Too big: refused, and its bytes don't count against the next.
        let big = d.skill("skills", "big", "");
        File::create(d.0.join("skills/big/blob")).unwrap().set_len(MAX_SKILL_BYTES).unwrap();
        let small = d.skill("skills", "small", "");
        let out = d.run(&[big, small]);
        assert_eq!(refused(&out[0]), Some("too-big"));
        assert!(refused(&out[1]).is_none());
        assert_eq!(d.published(), ["small"]);
    }

    #[test]
    fn the_copy_is_read_the_resolvers_way_and_never_made_looser() {
        let d = Dir::new();
        let renamed = d.skill("a", "notes", "name: plan\n");
        let quoted = d.skill("b", "notes", "\"name\": plan\n");
        // `true` going on over lines is the string "true more" to YAML.
        let continued = d.skill("c", "notes", "disable-model-invocation: true\n  more\n");
        let out = d.run(&[renamed, quoted, continued]);
        assert_eq!(
            out.iter().map(refused).collect::<Vec<_>>(),
            [Some("named-otherwise"), Some("frontmatter"), Some("manual-only-unkept")]
        );
        // The resolver found it only the user's: plain `true` keeps it so,
        // anything else leaves it out.
        let d = Dir::new();
        let mut flagged = d.skill("a", "x", "");
        flagged.manual_only = true;
        let mut kept = d.skill("b", "y", "disable-model-invocation: true\n");
        kept.manual_only = true;
        let out = d.run(&[flagged, kept]);
        assert_eq!(refused(&out[0]), Some("manual-only-unkept"));
        assert!(matches!(out[1], Outcome::Passed { user_only: true, .. }));
    }

    #[test]
    fn a_policy_that_cant_be_read_whole_makes_it_the_users_only() {
        let d = Dir::new();
        let mut cases = Vec::new();
        for (folder, setup) in [("folder", 0), ("big", 1), ("restricted", 2), ("fine", 3)] {
            let c = d.skill("skills", folder, "");
            let agents = d.0.join(format!("skills/{folder}/agents"));
            std::fs::create_dir_all(&agents).unwrap();
            match setup {
                0 => std::fs::create_dir(agents.join("openai.yaml")).unwrap(),
                1 => {
                    let tail = "\nallow_implicit_invocation: false\n";
                    let text = format!("{}{tail}", "#".repeat(skill_front::MAX_POLICY));
                    std::fs::write(agents.join("openai.yaml"), text).unwrap();
                }
                2 => std::fs::write(
                    agents.join("openai.yaml"),
                    "policy:\n  allow_implicit_invocation: false\n",
                )
                .unwrap(),
                _ => std::fs::write(
                    agents.join("openai.yaml"),
                    "policy:\n  allow_implicit_invocation: true\n",
                )
                .unwrap(),
            }
            cases.push(c);
        }
        let out = d.run(&cases);
        assert_eq!(
            out.iter().map(refused).collect::<Vec<_>>(),
            [
                Some("manual-only-unkept"),
                Some("manual-only-unkept"),
                Some("manual-only-unkept"),
                None
            ]
        );
    }

    #[test]
    fn the_first_passing_candidate_of_a_name_wins_and_a_name_is_tried_a_few_times() {
        let d = Dir::new();
        let bad = d.skill("repo", "notes", "name: plan\n");
        let good = d.skill("home", "notes", "");
        let late = d.skill("other", "notes", "");
        let out = d.run(&[bad, good, late]);
        assert_eq!(
            out.iter().map(refused).collect::<Vec<_>>(),
            [Some("named-otherwise"), None, Some("name-taken")]
        );
        assert_eq!(d.published(), ["notes"]);
        let d = Dir::new();
        let tries: Vec<Candidate> =
            (0..=MAX_PER_NAME).map(|i| d.skill(&format!("r{i}"), "x", "name: y\n")).collect();
        let out = d.run(&tries);
        assert_eq!(refused(&out[MAX_PER_NAME]), Some("too-many-of-a-name"));
    }

    #[test]
    fn a_package_that_isnt_empty_publishes_nothing() {
        let d = Dir::new();
        let c = d.skill("skills", "notes", "");
        std::fs::create_dir_all(d.package().join(".agents/skills/planted")).unwrap();
        let out = d.run(&[c]);
        assert_eq!(refused(&out[0]), Some("publish-failed"));
        assert_eq!(d.published(), ["planted"]);
    }

    #[test]
    fn it_writes_only_its_own_new_folders_in_the_apps_data() {
        let d = Dir::new();
        let c = d.skill("skills", "notes", "");
        // A staging folder that's there already isn't emptied: nothing is
        // copied.
        let staging = d.0.join("imported-skills/antigravity-staging/pkg");
        std::fs::create_dir_all(staging.join("keep")).unwrap();
        assert_eq!(refused(&d.run(std::slice::from_ref(&c))[0]), Some("staging-failed"));
        assert!(staging.join("keep").exists());
        std::fs::remove_dir_all(&staging).unwrap();
        // No package made for it: nothing.
        assert_eq!(
            refused(&stage(&d.0, "antigravity", "other", std::slice::from_ref(&c))[0]),
            Some("publish-failed")
        );
        // Names that would lead elsewhere, and nothing to do: untouched.
        for (provider, package) in [("antigravity", ".."), ("../x", "pkg"), ("antigravity", "a/b")]
        {
            assert_eq!(
                refused(&stage(&d.0, provider, package, std::slice::from_ref(&c))[0]),
                Some("staging-failed")
            );
        }
        let empty = Dir::new();
        assert!(stage(&empty.0, "antigravity", "pkg", &[]).is_empty());
        assert!(!empty.0.join("imported-skills").exists());
    }

    #[test]
    fn arguments_are_checked() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(parse(&args(&["antigravity", "p-1", "0", "/r", "f", "n", "0"])).is_some());
        assert!(parse(&args(&["antigravity", "p-1", "0", "/r", "f", "n"])).is_none());
        assert!(parse(&args(&["/tmp/x", "p-1"])).is_none());
        assert!(parse(&args(&["antigravity", "/tmp/project"])).is_none());
        assert!(parse(&args(&["antigravity", "p-1", "x", "/r", "f", "n", "0"])).is_none());
        assert!(parse(&args(&["antigravity", "p-1", "0", "/r", "f", "n", "2"])).is_none());
    }
}
