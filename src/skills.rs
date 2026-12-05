//! Skills installed for a folder, whichever CLI's folder they're in, so a
//! provider that asks for them (`ProviderInfo::imports_skills`) can pass on
//! the ones its agent doesn't find itself.
//!
//! For a thread's folder, [`resolve`] finds skill packages
//! (`<skills folder>/<name>/SKILL.md`, one level only) in `.claude/skills`,
//! `.agents/skills` and `.codex/skills` of that folder and each one above it
//! up to its git repository's root (only the folder itself outside git), then
//! of the home folder. Nearest first; at one level, `.claude` before
//! `.agents` before `.codex`, then by folder name. A package reached twice
//! (a symlink) counts once. Packages with the same name all stay, in that
//! order: which one wins is picked only after what may not pass is left out
//! (a manual-only one mustn't hide one that may go), by the provider.
//!
//! Only packages that stay where they were found are taken: a repository's
//! inside the repository (or the folder, outside git), the home folder's
//! inside their skills folder, with no link in them leading out of the
//! package. Bad packages are skipped one by one, with a log line naming the
//! folder and entry but no full path. Everything is bounded: entries looked
//! at, packages, bytes of SKILL.md read, description length and the list's
//! total size.
//!
//! Repository and home skills are found and bounded separately, and both
//! lists go to the provider, repository first: a repository skill named
//! like a home one doesn't hide it, since the provider may not take the
//! repository's. Which repository skills reach an agent is the provider's
//! call: it passes them only for a checkout its CLI already trusts
//! ([`ImportedSkills::trust_paths`]). The home folder's skills are home
//! skills even when the thread works in it or in a repository it holds.
//!
//! Packages are checked when they're found, not when the agent reads them:
//! whoever can write to a trusted repository or the home skills folders (a
//! branch switch, an edit) can change a package after the check, and a CLI
//! re-listing its skills (`skills/changed`) reads them as they are then.
//! Those writers are trusted as the folders are; nothing copies packages
//! aside for Codex.
//!
//! The walk runs off the main thread: callers get a receiver. Requests for a
//! folder while one walk runs share the next walk (so each sees the folder
//! as it was when it asked, at least), and each result carries a generation
//! that changes only when the list does ([`Snapshot`]). It runs when a
//! thread's agent starts or resumes and when a provider is probed for `/`
//! completion; nothing watches the folders.

use std::{
    collections::{HashMap, HashSet},
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt as _, channel::oneshot};
use gpui::{App, AppContext as _, AsyncApp, Global};

use crate::agent::protocol::{IMPORTED_SKILLS_VERSION, ImportedSkill, ImportedSkills};

/// The skills folders looked in, in precedence order at one level, with the
/// CLI each belongs to.
const FOLDERS: [(&str, &str); 3] =
    [(".claude/skills", "claude"), (".agents/skills", "agents"), (".codex/skills", "codex")];
/// Entries of one skills folder read, at most.
const MAX_SCAN: usize = 1024;
/// Of those, packages looked at, at most (the first by name).
const MAX_PER_FOLDER: usize = 256;
/// Packages kept, at most.
const MAX_SKILLS: usize = 256;
/// The list's size (names, descriptions and paths), at most.
const MAX_BYTES: usize = 256 * 1024;
/// How much of a SKILL.md (or `agents/openai.yaml`) is read.
const MAX_HEADER: u64 = 16 * 1024;
/// Longest description kept.
const MAX_DESCRIPTION: usize = 1024;
/// Longest skill name taken.
const MAX_NAME: usize = 64;
/// Files and folders looked at in one package for links leading out of it.
const MAX_PACKAGE_ENTRIES: usize = 256;
/// How deep a package is looked through for links.
const MAX_PACKAGE_DEPTH: usize = 4;
/// Files and folders looked at in one walk, all packages together.
const MAX_EFFORT: usize = 20_000;
/// Log lines one walk writes about skipped packages.
const MAX_LOGS: usize = 20;
/// How long a start waits for the walk before going on without imports.
pub const START_DEADLINE: Duration = Duration::from_secs(3);

/// The skills found for one folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Larger is newer; the same list keeps its generation.
    pub generation: u64,
    pub skills: Vec<ImportedSkill>,
    /// Folders a provider checks its trust against for the repository skills
    /// (see [`ImportedSkills::trust_paths`]).
    pub trust_paths: Vec<String>,
    /// The app's own skills folder (`crate::plugins::skill::plugin_dir`), if
    /// it's there; looked at in the same walk, off the main thread.
    pub builtin: Option<PathBuf>,
    /// [`Self::imported`] as JSON, for probes: written off the main thread.
    pub json: String,
}

impl Snapshot {
    /// As providers get it.
    pub fn imported(&self) -> ImportedSkills {
        imported(self.generation, &self.skills, &self.trust_paths)
    }

    /// Only the home folder's, and of those only names no repository skill
    /// has: for an agent that makes its own worktree, whose skills aren't
    /// known until it's there (it may have the repository's skills, or
    /// newer ones, under the same names).
    pub fn home_only(&self) -> ImportedSkills {
        let repo: HashSet<String> = self
            .skills
            .iter()
            .filter(|s| s.scope != "home")
            .map(|s| s.name.to_lowercase())
            .collect();
        ImportedSkills {
            skills: self
                .skills
                .iter()
                .filter(|s| s.scope == "home" && !repo.contains(&s.name.to_lowercase()))
                .cloned()
                .collect(),
            trust_paths: Vec::new(),
            ..self.imported()
        }
    }

    fn same_list(&self, other: &Found) -> bool {
        self.skills == other.skills
            && self.trust_paths == other.trust_paths
            && self.builtin == other.builtin
    }
}

fn imported(generation: u64, skills: &[ImportedSkill], trust_paths: &[String]) -> ImportedSkills {
    ImportedSkills {
        version: IMPORTED_SKILLS_VERSION,
        generation,
        skills: skills.to_vec(),
        trust_paths: trust_paths.to_vec(),
    }
}

/// Per folder: the newest result, and the walk running for it.
#[derive(Default)]
struct Resolver {
    folders: HashMap<PathBuf, Folder>,
    /// The last generation handed out, for any folder.
    generation: u64,
}

impl Global for Resolver {}

#[derive(Default)]
struct Folder {
    latest: Option<Arc<Snapshot>>,
    running: bool,
    /// Waiting for the walk running now.
    current: Vec<oneshot::Sender<Arc<Snapshot>>>,
    /// Asked for while a walk ran: they get the next one.
    next: Vec<oneshot::Sender<Arc<Snapshot>>>,
}

/// The newest skills known for `cwd`, without looking again.
pub fn latest(cwd: &Path, cx: &App) -> Option<Arc<Snapshot>> {
    cx.try_global::<Resolver>()?.folders.get(cwd)?.latest.clone()
}

/// Make generation `generation` the newest for `cwd`.
#[cfg(test)]
pub fn set_latest_for_test(cwd: &Path, generation: u64, cx: &mut App) {
    let folder = cx.default_global::<Resolver>().folders.entry(cwd.to_owned()).or_default();
    folder.latest = Some(Arc::new(Snapshot { generation, ..Snapshot::default() }));
}

/// Look for `cwd`'s skills (off the main thread); the receiver gets them.
/// Should the walk go away unfinished, the receiver is cancelled: go on with
/// no imported skills.
pub fn resolve(cwd: &Path, cx: &mut App) -> oneshot::Receiver<Arc<Snapshot>> {
    let (tx, rx) = oneshot::channel();
    let folder = cx.default_global::<Resolver>().folders.entry(cwd.to_owned()).or_default();
    if folder.running {
        folder.next.push(tx);
    } else {
        folder.current.push(tx);
        start(cwd.to_owned(), cx);
    }
    rx
}

/// What [`resolve`]'s receiver gets within `deadline`: `None` if the walk
/// failed or takes longer (the walk goes on, for whoever asks next).
pub async fn within(
    found: oneshot::Receiver<Arc<Snapshot>>,
    deadline: Duration,
    cx: &AsyncApp,
) -> Option<Arc<Snapshot>> {
    let timer = cx.background_executor().timer(deadline);
    futures::select_biased! {
        snapshot = found.fuse() => snapshot.ok(),
        () = timer.fuse() => None,
    }
}

fn start(cwd: PathBuf, cx: &mut App) {
    let resolver = cx.default_global::<Resolver>();
    resolver.generation += 1;
    let generation = resolver.generation;
    if let Some(folder) = resolver.folders.get_mut(&cwd) {
        folder.running = true;
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let builtin = crate::plugins::skill::plugin_dir();
    let task = cx.background_spawn({
        let cwd = cwd.clone();
        async move {
            let mut found = collect(&cwd, home.as_deref());
            found.builtin = builtin.is_dir().then_some(builtin);
            let json = imported(generation, &found.skills, &found.trust_paths);
            found.json = serde_json::to_string(&json).unwrap_or_default();
            found
        }
    });
    cx.spawn(async move |cx| {
        let found = task.await;
        cx.update(|cx| finished(&cwd, generation, found, cx));
    })
    .detach();
}

fn finished(cwd: &Path, generation: u64, found: Found, cx: &mut App) {
    let Some(folder) = cx.default_global::<Resolver>().folders.get_mut(cwd) else { return };
    folder.running = false;
    // Only ever one walk at a time per folder, so they finish in order; an
    // older one is dropped all the same.
    let snapshot = match &folder.latest {
        Some(latest) if latest.generation > generation => latest.clone(),
        Some(latest) if latest.same_list(&found) => latest.clone(),
        _ => Arc::new(Snapshot {
            generation,
            skills: found.skills,
            trust_paths: found.trust_paths,
            builtin: found.builtin,
            json: found.json,
        }),
    };
    folder.latest = Some(snapshot.clone());
    for tx in std::mem::take(&mut folder.current) {
        // Its receiver may have given up (a deadline, a closed thread).
        let _ = tx.send(snapshot.clone());
    }
    if !folder.next.is_empty() {
        folder.current = std::mem::take(&mut folder.next);
        start(cwd.to_owned(), cx);
    }
}

/// The folders whose skills count for `cwd`, nearest first: `cwd` and each
/// folder above it up to its repository's root (the first with a `.git`),
/// or `cwd` alone outside git, stopping below the home folder (whose
/// skills are home skills, even when `cwd` is in or is the home folder).
/// `cwd` comes resolved ([`collect`] resolves it once, for this and the
/// trust keys). The last is the repository's boundary.
fn repo_levels(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let levels: Vec<PathBuf> = match cwd.ancestors().position(|d| d.join(".git").exists()) {
        Some(root) => cwd.ancestors().take(root + 1).map(Path::to_path_buf).collect(),
        None => vec![cwd.to_path_buf()],
    };
    match home.and_then(|h| levels.iter().position(|l| l == h)) {
        Some(at) => levels[..at].to_vec(),
        None => levels,
    }
}

/// The project entries a provider's trust is looked up under for `cwd`, in
/// the order Codex looks (`ConfigToml::get_active_project`, codex-cli
/// 0.172): `cwd` resolved, then as given, then its repository's root
/// resolved, then as given (for a linked worktree, its main checkout's
/// root, once verified). The first entry the provider has decides, even one
/// without a trust level; folders between `cwd` and the root never count.
/// `resolved` is `cwd` resolved, as the skills were found for it: the first
/// key is the folder they came from, whatever the path points to now.
fn trust_chain(cwd: &Path, resolved: Option<&Path>) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push = |path: &Path, resolved: Option<PathBuf>| {
        let given = path.display().to_string();
        if let Some(resolved) = resolved {
            let resolved = resolved.display().to_string();
            if resolved != given && !keys.contains(&resolved) {
                keys.push(resolved);
            }
        }
        if !keys.contains(&given) {
            keys.push(given);
        }
    };
    push(cwd, resolved.map(Path::to_path_buf));
    if let Some(root) = trust_root(cwd) {
        push(&root, root.canonicalize().ok());
    }
    keys
}

/// The repository root Codex looks trust up under (`codex_git_utils::
/// resolve_root_git_project_for_trust`): the nearest folder at or above
/// `cwd` (as given, not resolved) with a `.git` file, or a `.git` folder
/// holding `HEAD`; for a linked worktree, its main checkout once git's
/// records agree (see [`main_checkout`]), else none at all.
fn trust_root(cwd: &Path) -> Option<PathBuf> {
    let base = if cwd.is_dir() { cwd } else { cwd.parent()? };
    let root = base.ancestors().find(|d| {
        let dot_git = d.join(".git");
        match std::fs::metadata(&dot_git) {
            Ok(meta) => !meta.is_dir() || dot_git.join("HEAD").exists(),
            Err(_) => false,
        }
    })?;
    if std::fs::metadata(root.join(".git")).ok()?.is_dir() {
        return Some(root.to_path_buf());
    }
    main_checkout(root)
}

/// The main checkout of the linked worktree at `root`, checked the way
/// Codex checks it: its `.git` is a small regular file naming
/// `<common>/worktrees/<name>` (resolved), whose `gitdir` names this
/// checkout's `.git` back and whose `commondir` resolves to `<common>`;
/// the main checkout is the folder above `<common>` as the `.git` file
/// spells it, and its own `.git` (a folder, or a file pointing to one)
/// resolves to `<common>` too. `None` when anything doesn't add up, so it
/// can't grant trust. Small regular files only.
fn main_checkout(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if !meta.is_file() {
        return None;
    }
    let gitdir_of = |file: &Path| -> Option<PathBuf> {
        let text = read_small(file).ok()?;
        let target = text.trim().strip_prefix("gitdir:")?.trim();
        (!target.is_empty()).then(|| file.parent().map(|p| p.join(target)))?
    };
    let given = gitdir_of(&dot_git)?;
    if !std::fs::symlink_metadata(&given).ok()?.is_dir() {
        return None;
    }
    let gitdir = given.canonicalize().ok()?;
    let worktrees = gitdir.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    let common = worktrees.parent()?;
    let back = read_small(&gitdir.join("gitdir")).ok()?;
    let back = gitdir.join(back.trim());
    if back.file_name()? != ".git"
        || back.parent()?.canonicalize().ok()? != root.canonicalize().ok()?
    {
        return None;
    }
    let commondir = read_small(&gitdir.join("commondir")).ok()?;
    if gitdir.join(commondir.trim()).canonicalize().ok()? != common {
        return None;
    }
    let main = given.parent()?.parent()?.parent()?.to_path_buf();
    let main_git = main.join(".git");
    let main_git =
        if std::fs::metadata(&main_git).ok()?.is_dir() { main_git } else { gitdir_of(&main_git)? };
    (main_git.canonicalize().ok()? == common).then_some(main)
}

/// Every skill package for `cwd`, repository ones then home ones (see the
/// module docs).
fn collect(cwd: &Path, home: Option<&Path>) -> Found {
    let home = home.and_then(|h| h.canonicalize().ok());
    // Resolved once: the packages and the trust keys are for the same
    // folder, even if a link on the way changes meanwhile.
    let resolved = cwd.canonicalize().ok();
    let levels = resolved.as_deref().map(|r| repo_levels(r, home.as_deref())).unwrap_or_default();
    let trust_paths = trust_chain(cwd, resolved.as_deref());
    let mut found = Found { trust_paths, ..Found::default() };
    if let Some(boundary) = levels.last().cloned() {
        for level in &levels {
            for (folder, kind) in FOLDERS {
                found.repo.folder(level, folder, kind, Scope::Repo(&boundary), &mut found.skipped);
            }
        }
    }
    if let Some(home) = home {
        for (folder, kind) in FOLDERS {
            found.home.folder(&home, folder, kind, Scope::Home, &mut found.skipped);
        }
    }
    if found.skipped > MAX_LOGS {
        log!("[skills] {} more packages skipped for {}", found.skipped - MAX_LOGS, cwd.display());
    }
    found.skills = std::mem::take(&mut found.repo.skills);
    found.skills.append(&mut found.home.skills);
    found
}

/// Where a package may be: inside the repository (`Repo`), or inside the
/// home skills folder it was found in (`Home`).
#[derive(Clone, Copy)]
enum Scope<'a> {
    Repo(&'a Path),
    Home,
}

#[derive(Default)]
struct Found {
    /// Repository skills, then home ones.
    skills: Vec<ImportedSkill>,
    trust_paths: Vec<String>,
    builtin: Option<PathBuf>,
    json: String,
    /// Each scope is found and bounded on its own, so neither crowds out
    /// the other, and a name in one doesn't hide the other's: which wins is
    /// the provider's call, once it knows what it may take.
    repo: List,
    home: List,
    /// Packages skipped so far (only the first few are logged).
    skipped: usize,
}

/// One scope's skills, bounded.
#[derive(Default)]
struct List {
    skills: Vec<ImportedSkill>,
    /// Package folders taken, symlinks resolved.
    paths: HashSet<PathBuf>,
    /// The list's size so far.
    bytes: usize,
    /// Files and folders looked at so far.
    effort: usize,
    /// It stopped at a limit.
    full: bool,
}

impl List {
    fn folder(
        &mut self,
        level: &Path,
        folder: &str,
        kind: &str,
        scope: Scope<'_>,
        skipped: &mut usize,
    ) {
        if self.full {
            return;
        }
        let Ok(root) = level.join(folder).canonicalize() else { return };
        // The skills folder itself must be where it was found: a
        // repository's inside it, the home folder's anywhere (it's the
        // user's own), its packages inside it then.
        let boundary = match scope {
            Scope::Repo(repo) if !root.starts_with(repo) => {
                return skip(skipped, folder, "", "its skills folder links out of the repository");
            }
            Scope::Repo(repo) => repo,
            Scope::Home => root.as_path(),
        };
        let Ok(entries) = std::fs::read_dir(&root) else { return };
        let mut names: Vec<_> = entries
            .take(MAX_SCAN)
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .filter(|n| !n.as_encoded_bytes().starts_with(b"."))
            .collect();
        self.effort += names.len();
        names.sort();
        names.truncate(MAX_PER_FOLDER);
        for name in names {
            let Some(name) = name.to_str() else { continue };
            if self.skills.len() >= MAX_SKILLS || self.effort >= MAX_EFFORT {
                self.full = true;
                log!("[skills] stopped at a limit ({} skills found)", self.skills.len());
                return;
            }
            match package(&root, name, boundary, &mut self.effort) {
                Ok(Some(found)) => self.add(found, kind, scope),
                Ok(None) => {}
                Err(why) => skip(skipped, folder, name, &why),
            }
        }
    }

    fn add(&mut self, found: Package, kind: &str, scope: Scope<'_>) {
        if !self.paths.insert(found.dir.clone()) {
            return;
        }
        let skill = ImportedSkill {
            path: found.dir.display().to_string(),
            name: found.name,
            description: found.description,
            kind: kind.to_owned(),
            scope: match scope {
                Scope::Repo(_) => "repo",
                Scope::Home => "home",
            }
            .to_owned(),
            manual_only: found.manual_only,
        };
        let size = skill.name.len() + skill.description.len() + skill.path.len();
        if self.bytes + size > MAX_BYTES {
            self.full = true;
            log!("[skills] stopped at {MAX_BYTES} bytes ({} skills found)", self.skills.len());
            return;
        }
        self.bytes += size;
        self.skills.push(skill);
    }
}

/// Log a skipped package: the folder kind and entry name (shortened), not
/// its full path. Only the first [`MAX_LOGS`] are logged.
fn skip(skipped: &mut usize, folder: &str, entry: &str, why: &str) {
    *skipped += 1;
    if *skipped <= MAX_LOGS {
        let entry: String = entry.chars().take(48).collect();
        log!("[skills] skipped {folder}/{}: {why}", entry.escape_debug());
    }
}

/// A package [`package`] took.
struct Package {
    /// Its folder, symlinks resolved.
    dir: PathBuf,
    name: String,
    description: String,
    manual_only: bool,
}

/// The package `root/name`, if it's inside `boundary` with no link in it
/// leading out of it. `None`: not a skill package (no SKILL.md, not a
/// folder). `effort` counts the files and folders looked at.
fn package(
    root: &Path,
    name: &str,
    boundary: &Path,
    effort: &mut usize,
) -> Result<Option<Package>, String> {
    // Follows links; a loop fails here.
    let dir = root.join(name).canonicalize().map_err(|e| e.to_string())?;
    if !dir.is_dir() {
        return Ok(None);
    }
    // A link to the skills folder itself, or above it, would take in all of it.
    if root.starts_with(&dir) {
        return Err("it links to a folder that holds its own skills folder".into());
    }
    if !dir.starts_with(boundary) || dir == boundary {
        return Err("it links out of where it was found".into());
    }
    let file = dir.join("SKILL.md");
    let Ok(canonical_file) = file.canonicalize() else { return Ok(None) };
    if canonical_file.parent() != Some(dir.as_path()) {
        return Err("its SKILL.md links out of the package".into());
    }
    if !canonical_file.is_file() {
        return Ok(None);
    }
    contained(&dir, effort)?;
    let text = read_head(&canonical_file).map_err(|e| format!("couldn't read SKILL.md: {e}"))?;
    let front = frontmatter(&text)?;
    let name = front.name.unwrap_or_else(|| name.to_owned());
    if !valid_name(&name) {
        return Err("its name isn't usable as a skill name".into());
    }
    let manual_only = front.manual_only || codex_manual_only(&dir);
    Ok(Some(Package { dir, name, description: front.description, manual_only }))
}

/// Up to [`MAX_HEADER`] bytes of a file, as text.
fn read_head(file: &Path) -> std::io::Result<String> {
    read_regular(file, MAX_HEADER)
}

/// Up to 4 KiB of a small file (git's own records), as text.
fn read_small(file: &Path) -> std::io::Result<String> {
    read_regular(file, 4096)
}

/// Up to `max` bytes of `file`, if it's a regular file: opened without
/// waiting (a FIFO or device would block the walk) and checked once open.
fn read_regular(file: &Path, max: u64) -> std::io::Result<String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let opened =
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(file)?;
    if !opened.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    opened.take(max).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Check that no link in package `dir` leads out of it, looking
/// [`MAX_PACKAGE_DEPTH`] deep and at [`MAX_PACKAGE_ENTRIES`] entries at
/// most; a package too big to check isn't taken.
fn contained(dir: &Path, effort: &mut usize) -> Result<(), String> {
    let mut stack = vec![(dir.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((folder, depth)) = stack.pop() {
        let entries = std::fs::read_dir(&folder).map_err(|e| e.to_string())?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            seen += 1;
            *effort += 1;
            if seen > MAX_PACKAGE_ENTRIES {
                return Err("it has too many files to check".into());
            }
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                let target =
                    path.canonicalize().map_err(|e| format!("it has a broken link ({e})"))?;
                if !target.starts_with(dir) {
                    return Err("it has a link leading out of it".into());
                }
            } else if kind.is_dir() {
                if depth + 1 >= MAX_PACKAGE_DEPTH {
                    return Err("it's nested too deep to check".into());
                }
                stack.push((path, depth + 1));
            }
        }
    }
    Ok(())
}

/// Codex's own switch for a skill only the user may invoke:
/// `agents/openai.yaml` with `allow_implicit_invocation: false`.
/// Anything but `true` there, or a file that can't be read, counts as
/// manual-only.
fn codex_manual_only(dir: &Path) -> bool {
    let file = dir.join("agents/openai.yaml");
    if std::fs::symlink_metadata(&file).is_err() {
        return false;
    }
    let Ok(canonical) = file.canonicalize() else { return true };
    if !canonical.starts_with(dir) {
        return true;
    }
    let Ok(text) = read_head(&canonical) else { return true };
    text.lines().any(|line| {
        let line = line.split(" #").next().unwrap_or(line);
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().trim_matches(['"', '\'']) == "allow_implicit_invocation" && v.trim() != "true"
        })
    })
}

/// Letters, digits, `-`, `_` and `.`, starting with a letter or digit: safe
/// as a file name, a command-line argument and in every CLI's skill syntax.
pub fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// What SKILL.md's frontmatter says.
#[derive(Debug, Default, PartialEq)]
struct Front {
    name: Option<String>,
    description: String,
    /// `disable-model-invocation: true`: only the user invokes it.
    manual_only: bool,
}

/// The keys read from the frontmatter.
const KEYS: [&str; 3] = ["name", "description", "disable-model-invocation"];

/// Read SKILL.md's YAML frontmatter, if it has any. Only a subset is
/// understood: plain and quoted scalars, and `>`/`|` blocks. Anything that
/// another YAML reader could read differently for the keys used here (a
/// quoted or complex key, a key given twice, an anchor, tag, alias or flow
/// value) makes the package unusable rather than guessed at, so the name
/// here is the one a CLI sees. An unclosed frontmatter is an error.
fn frontmatter(text: &str) -> Result<Front, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Ok(Front::default());
    }
    let mut fields: HashMap<&str, String> = HashMap::new();
    let mut block: Option<(&str, Vec<&str>)> = None;
    let mut seen = HashSet::new();
    let mut closed = false;
    // What an indented line can be: nested under the last key (it had no
    // value: `nested`), or the rest of its plain value (`plain`).
    let mut nested: Option<&str> = None;
    let mut plain: Option<&str> = None;
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            closed = true;
            break;
        }
        if let Some((_, parts)) = &mut block {
            if line.starts_with([' ', '\t']) || line.trim().is_empty() {
                parts.push(line.trim());
                continue;
            }
            if let Some((key, parts)) = block.take() {
                fields.insert(key, parts.join(" ").trim().to_owned());
            }
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            return Err("its frontmatter is indented with tabs".into());
        }
        if line.starts_with(' ') {
            if let Some(key) = nested {
                // `name:` with its value on the next line is YAML too, but
                // not what this reads: refused rather than misread.
                if KEYS.contains(&key) {
                    return Err(format!("its frontmatter's `{key}` goes on over lines"));
                }
                continue;
            }
            // A plain value going on over lines; anything else indented
            // (a whole indented mapping) isn't read here.
            let Some(key) = plain.filter(|_| !line.contains(": ")) else {
                return Err("its frontmatter's layout isn't one this app reads".into());
            };
            if let Some(value) = fields.get_mut(key) {
                value.push(' ');
                value.push_str(line.split(" #").next().unwrap_or(line).trim());
            }
            continue;
        }
        if line.starts_with(['"', '\'', '?', '{', '[', '&', '*', '!', '-', '<', '%', '|', '>']) {
            return Err("its frontmatter has keys this app doesn't read the same way".into());
        }
        nested = None;
        plain = None;
        let Some((key, value)) =
            line.split_once(": ").or_else(|| line.strip_suffix(':').map(|k| (k, "")))
        else {
            if KEYS.iter().any(|k| line.starts_with(k)) {
                return Err("its frontmatter has a key without `: `".into());
            }
            continue;
        };
        let (key, value) = (key.trim_end(), value.trim());
        if key == "<<" {
            return Err("its frontmatter merges in keys from elsewhere".into());
        }
        if value.is_empty() || value.starts_with('#') {
            nested = Some(key);
        } else if !value.starts_with(['>', '|', '"', '\'']) {
            plain = Some(key);
        }
        if !KEYS.contains(&key) {
            continue;
        }
        if !seen.insert(key) {
            return Err(format!("its frontmatter gives `{key}` twice"));
        }
        if value.starts_with(['&', '*', '!', '{', '[', '@', '`']) {
            return Err(format!("its frontmatter's `{key}` isn't a plain value"));
        }
        if value.starts_with(['>', '|']) {
            block = Some((key, Vec::new()));
        } else {
            fields.insert(key, scalar(value)?);
        }
    }
    if !closed {
        return Err("its frontmatter never ends".into());
    }
    if let Some((key, parts)) = block {
        fields.insert(key, parts.join(" ").trim().to_owned());
    }
    // `true`, or anything unclear: treat it as only the user's to invoke.
    let manual_only =
        !matches!(fields.get("disable-model-invocation").map(String::as_str), None | Some("false"));
    let description = fields.remove("description").unwrap_or_default();
    Ok(Front {
        name: fields.remove("name").filter(|v| !v.is_empty()),
        description: shorten(&description, MAX_DESCRIPTION),
        manual_only,
    })
}

/// A one-line scalar: quoted (its quotes off), or plain (a ` #` comment off).
fn scalar(value: &str) -> Result<String, String> {
    for q in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(q) {
            let Some((inner, after)) = rest.split_once(q) else {
                return Err("its frontmatter has an unclosed quote".into());
            };
            let after = after.trim();
            if !(after.is_empty() || after.starts_with('#')) || inner.contains('\\') {
                return Err("its frontmatter has a quoted value this app doesn't read".into());
            }
            return Ok(inner.to_owned());
        }
    }
    let plain = value.split(" #").next().unwrap_or(value).trim_end();
    Ok(plain.to_owned())
}

/// `text` cut to at most `max` bytes, at a character boundary.
fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    text.get(..end).unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("hal-skills-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn skill(&self, at: &str, body: &str) -> PathBuf {
            let dir = self.0.join(at);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
            dir
        }

        fn mkdir(&self, at: &str) -> PathBuf {
            let dir = self.0.join(at);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn md(name: &str) -> String {
        format!("---\nname: {name}\ndescription: Does {name}\n---\nBody\n")
    }

    fn found(cwd: &Path, home: Option<&Path>) -> Vec<ImportedSkill> {
        collect(cwd, home).skills
    }

    fn names(skills: &[ImportedSkill]) -> Vec<(&str, &str, &str)> {
        skills.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.scope.as_str())).collect()
    }

    #[test]
    fn nearest_folder_first_then_home_and_first_name_wins() {
        let t = Dir::new();
        t.mkdir("repo/.git");
        t.skill("repo/.agents/skills/deploy", &md("deploy"));
        t.skill("repo/.codex/skills/lint", &md("lint"));
        t.skill("repo/app/.claude/skills/deploy-app", &md("deploy"));
        t.skill("repo/app/.agents/skills/b", &md("bravo"));
        t.skill("repo/app/.agents/skills/a", &md("alpha"));
        t.skill("home/.claude/skills/lint", &md("lint"));
        t.skill("home/.codex/skills/notes", &md("notes"));
        let home = t.0.join("home");
        let skills = found(&t.0.join("repo/app"), Some(&home));
        assert_eq!(
            names(&skills),
            [
                ("deploy", "claude", "repo"),
                ("alpha", "agents", "repo"),
                ("bravo", "agents", "repo"),
                ("deploy", "agents", "repo"),
                ("lint", "codex", "repo"),
                ("lint", "claude", "home"),
                ("notes", "codex", "home"),
            ]
        );
        assert_eq!(
            skills[0].path,
            t.0.join("repo/app/.claude/skills/deploy-app").display().to_string()
        );
        assert_eq!(skills[0].description, "Does deploy");
        // From the repository's root, the subfolder's skills aren't there.
        let skills = found(&t.0.join("repo"), Some(&home));
        assert_eq!(
            names(&skills),
            [
                ("deploy", "agents", "repo"),
                ("lint", "codex", "repo"),
                ("lint", "claude", "home"),
                ("notes", "codex", "home")
            ]
        );
    }

    #[test]
    fn outside_git_only_the_folder_itself_counts() {
        let t = Dir::new();
        t.skill("outer/.agents/skills/up", &md("up"));
        t.skill("outer/inner/.agents/skills/here", &md("here"));
        let skills = found(&t.0.join("outer/inner"), None);
        assert_eq!(names(&skills), [("here", "agents", "repo")]);
    }

    #[test]
    fn a_linked_worktree_stops_at_its_own_root() {
        let t = Dir::new();
        t.mkdir("repo/.git");
        t.skill("repo/.agents/skills/base", &md("base"));
        // A worktree inside the repository has a `.git` file.
        t.mkdir("repo/wt");
        std::fs::write(t.0.join("repo/wt/.git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
        t.skill("repo/wt/.agents/skills/mine", &md("mine"));
        let skills = found(&t.0.join("repo/wt"), None);
        assert_eq!(names(&skills), [("mine", "agents", "repo")]);
    }

    #[test]
    fn names_come_from_frontmatter_else_the_folder() {
        let t = Dir::new();
        t.skill("p/.agents/skills/plain", "No frontmatter here.\n");
        t.skill(
            "p/.agents/skills/quoted",
            "---\nname: \"real-name\"\ndescription: >\n  Folded\n  text\n---\n",
        );
        t.skill("p/.agents/skills/nameless", "---\ndescription: 'Only this'\n---\n");
        let skills = found(&t.0.join("p"), None);
        let got: Vec<_> =
            skills.iter().map(|s| (s.name.as_str(), s.description.as_str())).collect();
        assert_eq!(got, [("nameless", "Only this"), ("plain", ""), ("real-name", "Folded text")]);
    }

    #[test]
    fn bad_packages_are_skipped_one_by_one() {
        let t = Dir::new();
        t.skill("p/.agents/skills/unclosed", "---\nname: unclosed\n");
        t.skill("p/.agents/skills/badname", "---\nname: ../escape\n---\n");
        t.skill("p/.agents/skills/.hidden", &md("hidden"));
        t.mkdir("p/.agents/skills/empty");
        std::fs::write(t.0.join("p/.agents/skills/file.md"), "not a folder").unwrap();
        t.skill("p/.agents/skills/good", &md("good"));
        let skills = found(&t.0.join("p"), None);
        assert_eq!(names(&skills), [("good", "agents", "repo")]);
    }

    #[test]
    fn links_count_once_and_loops_are_safe() {
        use std::os::unix::fs::symlink;
        let t = Dir::new();
        t.mkdir("p/.git");
        let real = t.skill("p/lib/tool", &md("tool"));
        t.mkdir("p/.claude/skills");
        t.mkdir("p/.agents/skills");
        symlink(&real, t.0.join("p/.claude/skills/tool")).unwrap();
        symlink(&real, t.0.join("p/.agents/skills/tool-again")).unwrap();
        // A link to the folder above (would hold the skills folder itself).
        symlink(t.0.join("p"), t.0.join("p/.agents/skills/up")).unwrap();
        // A link loop.
        symlink(t.0.join("p/.agents/skills/loop"), t.0.join("p/.agents/skills/loop")).unwrap();
        // A SKILL.md linking out of its package.
        t.mkdir("p/.agents/skills/sneaky");
        symlink(real.join("SKILL.md"), t.0.join("p/.agents/skills/sneaky/SKILL.md")).unwrap();
        let skills = found(&t.0.join("p"), None);
        assert_eq!(names(&skills), [("tool", "claude", "repo")]);
        assert_eq!(skills[0].path, real.display().to_string());
    }

    #[test]
    fn same_names_all_stay_for_the_provider_to_pick_after_eligibility() {
        let t = Dir::new();
        t.mkdir("p/.git");
        t.skill("p/.claude/skills/one", &md("Review"));
        t.skill("p/.agents/skills/two", &md("review"));
        let skills = found(&t.0.join("p"), None);
        assert_eq!(names(&skills), [("Review", "claude", "repo"), ("review", "agents", "repo")]);
        // A manual-only home skill doesn't hide an eligible one of its name.
        let by_hand = "---\nname: x\ndescription: d\ndisable-model-invocation: true\n---\n";
        t.skill("home/.claude/skills/x", by_hand);
        t.skill("home/.codex/skills/x", &md("x"));
        let skills = found(&t.0.join("p"), Some(&t.0.join("home")));
        let home: Vec<_> = skills.iter().filter(|s| s.scope == "home").collect();
        assert_eq!(home.len(), 2);
        assert!(home[0].manual_only && !home[1].manual_only);
        // What a provider would take (the SDK's `passable` then `select`).
        assert_eq!(home.iter().find(|s| !s.manual_only).map(|s| s.kind.as_str()), Some("codex"));
    }

    #[test]
    fn home_inside_the_repo_walk_counts_once_as_repo() {
        let t = Dir::new();
        t.mkdir("h/.git");
        t.skill("h/.agents/skills/x", &md("x"));
        let skills = found(&t.0.join("h"), Some(&t.0.join("h")));
        assert_eq!(names(&skills), [("x", "agents", "home")]);
    }

    #[test]
    fn working_in_the_home_folder_gives_home_skills() {
        let t = Dir::new();
        t.skill("h/.claude/skills/mine", &md("mine"));
        t.skill("h/proj/.agents/skills/here", &md("here"));
        let home = t.0.join("h");
        assert_eq!(names(&found(&home, Some(&home))), [("mine", "claude", "home")]);
        // Below it, outside git: the folder's own, then home's.
        assert_eq!(
            names(&found(&home.join("proj"), Some(&home))),
            [("here", "agents", "repo"), ("mine", "claude", "home")]
        );
    }

    #[test]
    fn a_repository_skill_doesnt_hide_a_home_one_of_the_same_name() {
        let t = Dir::new();
        t.mkdir("p/.git");
        t.skill("p/.claude/skills/deploy", &md("deploy"));
        t.skill("h/.claude/skills/deploy", &md("deploy"));
        let skills = found(&t.0.join("p"), Some(&t.0.join("h")));
        assert_eq!(names(&skills), [("deploy", "claude", "repo"), ("deploy", "claude", "home")]);
        // A full repository list doesn't crowd home skills out.
        let t = Dir::new();
        for i in 0..MAX_PER_FOLDER + 2 {
            t.skill(&format!("q/.agents/skills/s{i:04}"), &md(&format!("s{i:04}")));
        }
        t.skill("h/.agents/skills/home-one", &md("home-one"));
        let skills = found(&t.0.join("q"), Some(&t.0.join("h")));
        assert!(skills.iter().any(|s| s.name == "home-one" && s.scope == "home"));
    }

    #[test]
    fn a_worktree_main_checkout_counts_only_when_git_agrees() {
        let t = Dir::new();
        t.mkdir("main/.git/worktrees/wt");
        t.mkdir("wt");
        let wt = t.0.join("wt");
        let gitdir = t.0.join("main/.git/worktrees/wt");
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        // Not pointing back yet: the main checkout isn't trusted by it.
        std::fs::write(gitdir.join("gitdir"), "/tmp/elsewhere/.git\n").unwrap();
        assert_eq!(trust_chain(&wt, Some(&wt)), [wt.display().to_string()]);
        std::fs::write(gitdir.join("gitdir"), format!("{}\n", wt.join(".git").display())).unwrap();
        assert_eq!(
            trust_chain(&wt, Some(&wt)),
            [wt.display().to_string(), t.0.join("main").display().to_string()]
        );
    }

    #[test]
    fn packages_stay_where_they_were_found() {
        use std::os::unix::fs::symlink;
        let t = Dir::new();
        t.mkdir("p/.git");
        // Another project's package, linked into this repository.
        let other = t.skill("other/.agents/skills/theirs", &md("theirs"));
        t.mkdir("p/.agents/skills");
        symlink(&other, t.0.join("p/.agents/skills/theirs")).unwrap();
        // A repository skills folder that is a link out of the repository.
        let outside = t.mkdir("elsewhere/skills");
        t.skill("elsewhere/skills/far", &md("far"));
        t.mkdir("p/.claude");
        symlink(&outside, t.0.join("p/.claude/skills")).unwrap();
        // A package with a companion file linking out of it.
        let leaky = t.skill("p/.codex/skills/leaky", &md("leaky"));
        symlink(t.0.join("other"), leaky.join("data")).unwrap();
        // One linking inside itself is fine.
        let tidy = t.skill("p/.codex/skills/tidy", &md("tidy"));
        std::fs::write(tidy.join("notes.md"), "x").unwrap();
        symlink(tidy.join("notes.md"), tidy.join("alias.md")).unwrap();
        // A home package linking out of the home skills folder.
        t.mkdir("home/.agents/skills");
        symlink(&other, t.0.join("home/.agents/skills/borrowed")).unwrap();
        t.skill("home/.agents/skills/mine", &md("mine"));
        let skills = found(&t.0.join("p"), Some(&t.0.join("home")));
        assert_eq!(names(&skills), [("tidy", "codex", "repo"), ("mine", "agents", "home")]);
    }

    #[test]
    fn manual_only_skills_say_so() {
        let t = Dir::new();
        t.skill(
            "p/.claude/skills/by-hand",
            "---\nname: by-hand\ndisable-model-invocation: true\n---\n",
        );
        let codex = t.skill("p/.agents/skills/codex-hand", &md("codex-hand"));
        std::fs::create_dir_all(codex.join("agents")).unwrap();
        std::fs::write(
            codex.join("agents/openai.yaml"),
            "policy:\n  allow_implicit_invocation: false\n",
        )
        .unwrap();
        t.skill("p/.agents/skills/free", &md("free"));
        let skills = found(&t.0.join("p"), None);
        let got: Vec<_> = skills.iter().map(|s| (s.name.as_str(), s.manual_only)).collect();
        assert_eq!(got, [("by-hand", true), ("codex-hand", true), ("free", false)]);
    }

    #[test]
    fn frontmatter_another_reader_could_read_differently_is_refused() {
        let ok = |text: &str| frontmatter(text).map(|f| f.name);
        assert_eq!(ok("---\nname: tool # a note\n---\n"), Ok(Some("tool".into())));
        assert_eq!(ok("---\nname: 'tool' # a note\n---\n"), Ok(Some("tool".into())));
        assert_eq!(
            ok("---\nmetadata:\n  name: inner\nname: outer\n---\n"),
            Ok(Some("outer".into()))
        );
        // `disable-model-invocation` that only a full YAML reader would see.
        for hidden in [
            "---\n  name: tool\n  disable-model-invocation: true\n---\n",
            "---\nname: tool\n<<: *policy\n---\n",
            "---\nname: tool\n\tdisable-model-invocation: true\n---\n",
            "---\nname: tool\ndescription: x\n  disable-model-invocation: true\n---\n",
        ] {
            assert!(frontmatter(hidden).is_err(), "{hidden:?}");
        }
        // Nested values and plain values over lines are fine.
        let front = frontmatter(
            "---\nname: tool\nmetadata:\n  disable-model-invocation: true\ndescription: one\n  two\n---\n",
        )
        .unwrap();
        assert_eq!((front.description.as_str(), front.manual_only), ("one two", false));
        for bad in [
            "---\n\"name\": other\nname: tool\n---\n",
            "---\nname: one\nname: two\n---\n",
            "---\nname: &a tool\n---\n",
            "---\nname: !!str tool\n---\n",
            "---\nname: [tool]\n---\n",
            "---\nname:tool\n---\n",
            "---\n? name\n: tool\n---\n",
            "---\nname: \"to\\u006fl\"\n---\n",
            // A key's value on the next, indented line.
            "---\nname:\n  deploy-tool\n---\n",
            "---\ndescription:\n  text\n---\n",
            "---\nname: tool\ndisable-model-invocation:\n  true\n---\n",
        ] {
            assert!(frontmatter(bad).is_err(), "{bad:?}");
        }
        assert!(!valid_name("-flag") && !valid_name(".hidden") && valid_name("a-b.c_d"));
    }

    #[test]
    fn sizes_are_bounded() {
        let t = Dir::new();
        let long = "word ".repeat(1000);
        t.skill("p/.agents/skills/long", &format!("---\nname: long\ndescription: {long}\n---\n"));
        let skills = found(&t.0.join("p"), None);
        assert!(skills[0].description.len() <= MAX_DESCRIPTION);
        assert_eq!(shorten("aé", 2), "a");
        // A package with more files than can be checked isn't taken.
        let big = t.skill("q/.agents/skills/big", &md("big"));
        for i in 0..=MAX_PACKAGE_ENTRIES {
            std::fs::write(big.join(format!("f{i}")), "").unwrap();
        }
        t.skill("q/.agents/skills/small", &md("small"));
        assert_eq!(names(&found(&t.0.join("q"), None)), [("small", "agents", "repo")]);
        // More packages than kept: it stops at the limit.
        for i in 0..MAX_SKILLS + 3 {
            t.skill(&format!("r/.agents/skills/s{i:04}"), &md(&format!("s{i:04}")));
        }
        assert_eq!(found(&t.0.join("r"), None).len(), MAX_SKILLS.min(MAX_PER_FOLDER));
    }

    #[test]
    fn trust_paths_name_the_checkout() {
        let t = Dir::new();
        t.mkdir("repo/pkg/app");
        let app = t.0.join("repo/pkg/app");
        let at = |p: &str| t.0.join(p).display().to_string();
        // A `.git` folder without `HEAD` isn't a repository to Codex.
        t.mkdir("repo/.git");
        assert_eq!(collect(&app, None).trust_paths, [at("repo/pkg/app")]);
        // The folder itself, then the root: never `pkg` in between.
        std::fs::write(t.0.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(collect(&app, None).trust_paths, [at("repo/pkg/app"), at("repo")]);
        // Reached through a link: resolved first, then as given.
        std::os::unix::fs::symlink(t.0.join("repo"), t.0.join("alias")).unwrap();
        let alias = t.0.join("alias/pkg/app");
        assert_eq!(
            trust_chain(&alias, alias.canonicalize().ok().as_deref()),
            [at("repo/pkg/app"), at("alias/pkg/app"), at("repo"), at("alias")]
        );
        // The first key is the folder the skills were found in, as resolved
        // then, not wherever the link points by the time keys are made.
        t.mkdir("other/pkg/app");
        assert_eq!(trust_chain(&alias, Some(&t.0.join("other/pkg/app")))[0], at("other/pkg/app"));
    }

    #[test]
    fn worktree_threads_get_home_skills_without_repo_names() {
        let skill = |name: &str, scope: &str| ImportedSkill {
            name: name.into(),
            scope: scope.into(),
            ..Default::default()
        };
        let snapshot = Snapshot {
            generation: 4,
            skills: vec![skill("deploy", "repo"), skill("Deploy", "home"), skill("notes", "home")],
            trust_paths: vec!["/tmp/example-app".into()],
            ..Snapshot::default()
        };
        let home = snapshot.home_only();
        assert_eq!(home.generation, 4);
        assert_eq!(home.skills, [skill("notes", "home")]);
        assert!(home.trust_paths.is_empty());
        assert_eq!(snapshot.imported().skills.len(), 3);
    }

    #[test]
    fn requests_while_walking_share_the_next_walk_and_unchanged_lists_keep_their_generation() {
        let t = Dir::new();
        t.skill("p/.agents/skills/a", &md("a"));
        let cwd = t.0.join("p");
        gpui::TestAppContext::single().update(|cx| {
            let first = resolve(&cwd, cx);
            let second = resolve(&cwd, cx);
            let third = resolve(&cwd, cx);
            let folder = &cx.global::<Resolver>().folders[&cwd];
            assert!(folder.running);
            assert_eq!((folder.current.len(), folder.next.len()), (1, 2));
            drop((first, second, third));
        });
    }

    #[test]
    fn finished_walks_keep_or_bump_the_generation() {
        gpui::TestAppContext::single().update(|cx| {
            let cwd = PathBuf::from("/tmp/example-app");
            let skill = ImportedSkill { name: "a".into(), ..Default::default() };
            let mut rx = {
                let folder =
                    cx.default_global::<Resolver>().folders.entry(cwd.clone()).or_default();
                folder.running = true;
                let (tx, rx) = oneshot::channel();
                folder.current.push(tx);
                rx
            };
            let found = |skills: Vec<ImportedSkill>| Found { skills, ..Found::default() };
            finished(&cwd, 5, found(vec![skill.clone()]), cx);
            let got = rx.try_recv().unwrap().unwrap();
            assert_eq!(got.generation, 5);
            // The same list again: same generation, same snapshot.
            finished(&cwd, 6, found(vec![skill.clone()]), cx);
            assert_eq!(latest(&cwd, cx).unwrap().generation, 5);
            // An older walk's list is dropped.
            finished(&cwd, 4, found(Vec::new()), cx);
            assert_eq!(latest(&cwd, cx).unwrap().skills, [skill]);
            finished(&cwd, 7, found(Vec::new()), cx);
            assert_eq!(latest(&cwd, cx).unwrap().generation, 7);
        });
    }
}
