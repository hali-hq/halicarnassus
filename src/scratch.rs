//! Folders the app makes for conversations with no project.
//!
//! A conversation started without a project works in a folder of its own,
//! `<data dir>/scratch/<scratch id>`, which the app makes before anything
//! runs in it. The scratch id is issued here and recorded on the thread
//! (and on its archive entry), shared by the forks and subthreads that work
//! in the same folder and kept when the thread moves into a project. The
//! folder goes only once the last thread recording its id is deleted for
//! good (see `AppState::release_scratch`), and only if it's a real folder
//! directly in this data dir's scratch root: ownership is never guessed from
//! a path, a title or an imported folder.
//!
//! The scratch root itself is never a working folder: no thread, terminal,
//! file pane or paired device works in it, and it's never a project.
//!
//! Known limits, by design: each needs write access to the user's own data
//! dir or folders (a symlink made there, or an index or thread file edited,
//! including a crafted backup restored into the data dir).
//! - A restored thread's `work_dir` that isn't below its scratch folder is
//!   kept as recorded (`Thread::rebase_scratch` moves only one below it).
//! - Reclaiming trusts the scratch ids a restored index and its threads
//!   record: nothing proves this data dir made a folder, only that it's a
//!   real folder directly in this data dir's scratch root.

use std::{
    io,
    path::{Component, Path, PathBuf},
};

/// The folder under the data dir that holds every conversation's own folder.
const ROOT: &str = "scratch";

/// The folder the scratch folders go in, in this data dir.
pub fn root() -> PathBuf {
    crate::locations::data_dir().join(ROOT)
}

/// A new scratch id: a fresh UUID, no words from a title.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A new scratch id and the folder it names in this data dir (not made
/// yet: [`ensure`]).
pub fn new_folder() -> (String, PathBuf) {
    let id = new_id();
    let folder = root().join(&id);
    (id, folder)
}

/// Whether `id` is one [`new_id`] could have made: a lowercase hyphenated
/// UUID, so it's one plain path component and nothing else.
pub fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id)
}

/// The folder of scratch id `id` in this data dir, or `None` for an id
/// [`new_id`] couldn't have made.
pub fn folder(id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| root().join(id))
}

/// Where a path is with respect to the scratch root (by its components
/// only: nothing is read from disk).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Not in it.
    Outside,
    /// The root itself, or something in it that isn't a scratch folder
    /// (a name [`new_id`] couldn't have made).
    Root,
    /// In the scratch folder of this id (the folder itself or below).
    Folder(String),
}

/// Where `path` is with respect to the scratch root, by its spelling only
/// (nothing is read from disk): names compare without regard to case (APFS
/// doesn't), `/tmp` and `/private/tmp` are the same, and a path that goes
/// through the root with `..` counts as in it. A symlink elsewhere that
/// points into the root isn't seen: [`resolve`] the path first where it
/// comes from outside the host.
pub fn place(path: &Path) -> Place {
    let mut roots = aliases(&root());
    if let Some(real) = CANONICAL_ROOT.get() {
        roots.extend(aliases(real));
    }
    place_in(path, &roots)
}

/// The scratch root with symlinks resolved, once it's been seen on disk.
static CANONICAL_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Note where the scratch root really is, if it's there, so [`place`]
/// knows that spelling too. Blocking: at startup, and wherever the root is
/// made or a path resolved.
pub fn learn_root() {
    if CANONICAL_ROOT.get().is_none()
        && let Ok(real) = std::fs::canonicalize(root())
    {
        let _ = CANONICAL_ROOT.set(real);
    }
}

/// `path` with symlinks, `.` and `..` resolved, as the file system sees it
/// (in the case it's stored in); where its end isn't there yet, its nearest
/// existing ancestor resolved, with the rest tidied after it. Blocking:
/// call it off the main thread.
pub fn resolve(path: &Path) -> PathBuf {
    learn_root();
    let mut base = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&base) {
            let mut out = real;
            for name in rest.iter().rev() {
                out.push(name);
            }
            return tidy(&out);
        }
        match (base.file_name().map(ToOwned::to_owned), base.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                base = parent.to_path_buf();
            }
            _ => return tidy(path),
        }
    }
}

/// [`place`] of `path` as the file system sees it ([`resolve`]), and the
/// resolved path. Blocking.
pub fn resolve_place(path: &Path) -> (PathBuf, Place) {
    let real = resolve(path);
    let at = match place(path) {
        // Spelled into the root: in it, whatever it resolves to.
        Place::Root => Place::Root,
        spelled => match place(&real) {
            Place::Outside => spelled,
            found => found,
        },
    };
    (real, at)
}

/// `path` with `.` and `..` taken out by their spelling.
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// [`place`] against the scratch root spelled as each of `roots`.
fn place_in(path: &Path, roots: &[PathBuf]) -> Place {
    let dotted = path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if !dotted {
        return classify(path, roots);
    }
    let found = classify(&tidy(path), roots);
    if found != Place::Outside {
        return found;
    }
    // Out of the root by `..` from inside it: where that leads through
    // symlinks isn't known from the spelling, so it's not trusted as out.
    let mut so_far = PathBuf::new();
    for c in path.components() {
        if c == Component::ParentDir && classify(&tidy(&so_far), roots) != Place::Outside {
            return Place::Root;
        }
        so_far.push(c);
    }
    Place::Outside
}

fn classify(path: &Path, roots: &[PathBuf]) -> Place {
    for root in roots {
        if let Some(rest) = strip_root(path, root) {
            return match rest.first() {
                Some(Component::Normal(name)) => {
                    let id = name.to_string_lossy().to_lowercase();
                    if valid_id(&id) { Place::Folder(id) } else { Place::Root }
                }
                _ => Place::Root,
            };
        }
    }
    Place::Outside
}

/// What follows `root` in `path`, comparing names without regard to case.
fn strip_root<'a>(path: &'a Path, root: &Path) -> Option<Vec<Component<'a>>> {
    let mut rest = path.components();
    for want in root.components() {
        let got = rest.next()?;
        let same = got.as_os_str() == want.as_os_str()
            || got.as_os_str().to_string_lossy().to_lowercase()
                == want.as_os_str().to_string_lossy().to_lowercase();
        if !same {
            return None;
        }
    }
    Some(rest.collect())
}

/// `root` and its other spelling through macOS's `/private` symlinks.
fn aliases(root: &Path) -> Vec<PathBuf> {
    let mut all = vec![root.to_path_buf()];
    if let Ok(rest) = root.strip_prefix("/private") {
        all.push(Path::new("/").join(rest));
    } else if ["/tmp", "/var", "/etc"].iter().any(|p| root.starts_with(p)) {
        all.push(Path::new("/private").join(root.strip_prefix("/").unwrap_or(root)));
    }
    all
}

/// Whether `path` is in the scratch root at all (the root, or a folder in
/// it): never a project.
pub fn is_inside(path: &Path) -> bool {
    place(path) != Place::Outside
}

/// `cwd`, as it was in scratch folder `id` (recorded under another data
/// dir's root, say, in a copied database), in this data dir's folder for
/// `id`: the same place below it, else the folder itself.
pub fn rebase(cwd: &Path, id: &str) -> Option<PathBuf> {
    below(cwd, id).or_else(|| folder(id))
}

/// Where `path` is below scratch folder `id` of any data dir (recorded as
/// `…/scratch/<id>/…`), in this data dir's: `None` if it isn't in one.
pub fn below(path: &Path, id: &str) -> Option<PathBuf> {
    let folder = folder(id)?;
    let names: Vec<_> = path.components().collect();
    let ix = (1..names.len())
        .find(|&ix| names[ix].as_os_str() == id && names[ix - 1].as_os_str() == ROOT)?;
    let rest: PathBuf = names[ix + 1..].iter().collect();
    if !rest.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(if rest.as_os_str().is_empty() { folder } else { folder.join(rest) })
}

/// Make scratch folder `id` (and the root) if they aren't there. Blocking:
/// call it off the main thread. Refuses a root or folder that's a symlink
/// or not a folder.
pub fn ensure(id: &str) -> io::Result<PathBuf> {
    ensure_in(&root(), id)
}

/// [`ensure`], then check that `cwd`, where a thread works in it (the
/// folder or one below), really is in it once symlinks are followed.
/// Returns where the thread works: `cwd`, or the folder itself if `cwd`
/// isn't there (yet). Blocking.
pub fn ensure_cwd(id: &str, cwd: &Path) -> io::Result<PathBuf> {
    let dir = ensure(id)?;
    if cwd == dir {
        return Ok(dir);
    }
    match std::fs::canonicalize(cwd) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(dir),
        Err(err) => Err(err),
        Ok(real) => match resolve_place(&real).1 {
            Place::Folder(found) if found == id => Ok(cwd.to_path_buf()),
            _ => Err(io::Error::other(format!(
                "{} leads out of this conversation's folder",
                cwd.display()
            ))),
        },
    }
}

fn ensure_in(root: &Path, id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("not a scratch id: {id}")));
    }
    std::fs::create_dir_all(root)?;
    real_dir(root)?;
    learn_root();
    let dir = root.join(id);
    match std::fs::create_dir(&dir) {
        Ok(()) => Ok(dir),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            real_dir(&dir)?;
            Ok(dir)
        }
        Err(err) => Err(err),
    }
}

/// Fails unless `path` is a folder, not a symlink to one.
fn real_dir(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::other(format!("{} isn't a folder", path.display())));
    }
    Ok(())
}

/// How much of a scratch folder [`remove`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// Everything in it: the last conversation working there is deleted.
    Whole,
    /// Only if nothing is in it: a conversation that never started was
    /// dropped (a terminal may have put files there).
    IfEmpty,
}

/// Remove scratch folder `id` from this data dir, if it's a real folder
/// directly in the scratch root. Blocking: call it off the main thread.
/// `Ok(true)`: removed; `Ok(false)`: nothing to remove (not there, or not
/// empty with [`Removal::IfEmpty`]).
pub fn remove(id: &str, how: Removal) -> io::Result<bool> {
    remove_in(&root(), id, how)
}

fn remove_in(root: &Path, id: &str, how: Removal) -> io::Result<bool> {
    if !valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("not a scratch id: {id}")));
    }
    match std::fs::symlink_metadata(root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
        Ok(_) => real_dir(root)?,
    }
    let dir = root.join(id);
    match std::fs::symlink_metadata(&dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
        Ok(_) => real_dir(&dir)?,
    }
    // Directly in the root, wherever the root really is.
    let (real, real_root) = (std::fs::canonicalize(&dir)?, std::fs::canonicalize(root)?);
    if real.parent() != Some(real_root.as_path()) {
        return Err(io::Error::other(format!("{} isn't in {}", dir.display(), root.display())));
    }
    match how {
        // Doesn't follow symlinks inside it.
        Removal::Whole => std::fs::remove_dir_all(&real).map(|()| true),
        Removal::IfEmpty => match std::fs::remove_dir(&real) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
            Err(err) => Err(err),
        },
    }
}

/// What a conversation's agent is told about a folder the app made for it.
pub fn agent_note(folder: &Path) -> String {
    format!(
        "This conversation has no project: the app made the folder {} for it, and it works \
         there. It can work on files elsewhere by absolute path.",
        folder.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b8f6f2c-58c4-4a39-9a8c-1d9a1e3f5a10";

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("hal-scratch-test-{name}-{}", std::process::id()))
            .join(ROOT);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        dir
    }

    #[test]
    fn ids_are_plain_uuids() {
        assert!(valid_id(&new_id()));
        assert!(valid_id(ID));
        for bad in ["", "..", ".", "a/b", "x", &ID.to_uppercase(), &format!("{ID}/x")] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(folder("..").is_none());
    }

    /// `place` against the root `root` (and its `/private` spelling).
    fn at(path: &Path, root: &str) -> Place {
        place_in(path, &aliases(Path::new(root)))
    }

    #[test]
    fn places_paths_by_components() {
        let root = Path::new("/data/scratch");
        let r = "/data/scratch";
        assert_eq!(at(Path::new("/data"), r), Place::Outside);
        assert_eq!(at(Path::new("/data/scratchy"), r), Place::Outside);
        assert_eq!(at(root, r), Place::Root);
        assert_eq!(at(&root.join("notes"), r), Place::Root);
        assert_eq!(at(&root.join(ID), r), Place::Folder(ID.into()));
        assert_eq!(at(&root.join(ID).join("src"), r), Place::Folder(ID.into()));
        assert_eq!(at(&root.join(ID).join(".."), r), Place::Root);
        assert_eq!(
            at(&Path::new("/private/tmp/d/scratch").join(ID), "/tmp/d/scratch"),
            Place::Folder(ID.into())
        );
        assert_eq!(at(Path::new("/var/d/scratch"), "/private/var/d/scratch"), Place::Root);
    }

    /// APFS doesn't tell case apart, nor `..` from where it leads.
    #[test]
    fn spellings_of_the_root_are_the_root() {
        let r = "/Users/me/Data/scratch";
        assert_eq!(at(Path::new("/users/ME/data/SCRATCH"), r), Place::Root);
        assert_eq!(
            at(&Path::new("/USERS/me/data/scratch").join(ID.to_uppercase()).join("x"), r),
            Place::Folder(ID.into())
        );
        // `..` into the root, and out of it again.
        assert_eq!(at(Path::new("/Users/me/Data/other/../scratch"), r), Place::Root);
        assert_eq!(at(Path::new("/Users/me/Data/./scratch/."), r), Place::Root);
        assert_eq!(at(Path::new("/Users/me/Data/scratch/x/../../../etc"), r), Place::Root);
        assert_eq!(at(Path::new("/Users/me/Data/x/../y"), r), Place::Outside);
    }

    /// What resolving finds: a symlink into the root, a case variant and
    /// a `..` lead where they really go.
    #[cfg(unix)]
    #[test]
    fn resolving_follows_symlinks_and_case() {
        let dir = ensure(ID).unwrap();
        let link = std::env::temp_dir().join(format!("hal-scratch-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(root(), &link).unwrap();
        assert_eq!(resolve_place(&link).1, Place::Root);
        assert_eq!(resolve_place(&link.join(ID).join("sub")).1, Place::Folder(ID.into()));
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
        assert_eq!(resolve_place(&upper).1, Place::Folder(ID.into()));
        assert_eq!(resolve_place(&dir.join("..")).1, Place::Root);
        std::fs::remove_file(&link).unwrap();
        // A working folder below it that leads out is refused.
        let out = std::env::temp_dir().join(format!("hal-scratch-out-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let _ = std::fs::remove_file(dir.join("away"));
        std::os::unix::fs::symlink(&out, dir.join("away")).unwrap();
        assert!(ensure_cwd(ID, &dir.join("away")).is_err());
        assert_eq!(ensure_cwd(ID, &dir.join("missing")).unwrap(), dir);
        std::fs::create_dir_all(dir.join("in")).unwrap();
        assert_eq!(ensure_cwd(ID, &dir.join("in")).unwrap(), dir.join("in"));
        remove(ID, Removal::Whole).unwrap();
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn rebases_onto_this_data_dir() {
        let here = root().join(ID);
        assert_eq!(rebase(&Path::new("/elsewhere/scratch").join(ID), ID), Some(here.clone()));
        assert_eq!(
            rebase(&Path::new("/elsewhere/scratch").join(ID).join("app"), ID),
            Some(here.join("app"))
        );
        // Not recorded as a scratch folder: its own folder.
        assert_eq!(rebase(Path::new("/somewhere/else"), ID), Some(here));
        assert_eq!(rebase(Path::new("/x"), "nope"), None);
    }

    #[test]
    fn ensures_and_removes_only_real_folders_in_the_root() {
        let root = tmp("remove");
        let dir = ensure_in(&root, ID).unwrap();
        assert!(dir.is_dir());
        // Making it again is fine.
        ensure_in(&root, ID).unwrap();
        std::fs::write(dir.join("notes.md"), "kept").unwrap();
        assert!(!remove_in(&root, ID, Removal::IfEmpty).unwrap());
        assert!(dir.join("notes.md").exists());
        assert!(remove_in(&root, ID, Removal::Whole).unwrap());
        assert!(!dir.exists());
        // Gone already.
        assert!(!remove_in(&root, ID, Removal::Whole).unwrap());
        assert!(remove_in(&root, "../x", Removal::Whole).is_err());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_a_symlink() {
        let root = tmp("symlink");
        std::fs::create_dir_all(&root).unwrap();
        let outside = root.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join(ID)).unwrap();
        assert!(remove_in(&root, ID, Removal::Whole).is_err());
        assert!(ensure_in(&root, ID).is_err());
        assert!(outside.join("precious").exists());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn a_missing_root_has_nothing_to_remove() {
        let root = tmp("missing");
        assert!(!remove_in(&root, ID, Removal::Whole).unwrap());
    }
}
