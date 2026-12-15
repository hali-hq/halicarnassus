//! A draft's file on disk: its stamp, to see changes made by others, and
//! saving.

use std::{
    fs::{self, Metadata},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;

use ropey::Rope;
use serde::{Deserialize, Serialize};

/// What a file was when last looked at, links followed: a save or any other
/// write changes it, even one that keeps the size. All zeros: no file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    /// Modified, seconds and nanoseconds.
    mtime: (i64, i64),
}

impl Stamp {
    pub const MISSING: Stamp = Stamp { dev: 0, ino: 0, len: 0, mtime: (0, 0) };

    pub fn missing(self) -> bool {
        self == Stamp::MISSING
    }

    #[cfg(unix)]
    pub fn of(meta: &Metadata) -> Stamp {
        Stamp {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
        }
    }

    #[cfg(not(unix))]
    pub fn of(meta: &Metadata) -> Stamp {
        let since = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
        let mtime = since.map_or((0, 0), |d| {
            (i64::try_from(d.as_secs()).unwrap_or(i64::MAX), i64::from(d.subsec_nanos()))
        });
        Stamp { dev: 0, ino: 0, len: meta.len(), mtime }
    }
}

/// `path`'s stamp now; [`Stamp::MISSING`] when there's no file.
pub fn stamp(path: &Path) -> io::Result<Stamp> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Stamp::of(&meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Stamp::MISSING),
        Err(err) => Err(err),
    }
}

/// How a save went.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    /// Written; the file's new stamp.
    Written(Stamp),
    /// Not written: the file changed on disk (to this) and the user hasn't
    /// seen it.
    Changed(Stamp),
}

/// Save `text` to `path` (through links), unless the file changed since
/// `disk` (and isn't the change `seen`). Written beside the file with its
/// permissions, then renamed over it. Meant for a background thread.
pub fn save(path: &Path, text: &Rope, disk: Stamp, seen: Option<Stamp>) -> Result<Saved, String> {
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(path).is_ok() {
                return Err("the link points to a missing file".into());
            }
            // Deleted: written again, if its folder is still there.
            path.to_owned()
        }
        Err(err) => return Err(err.to_string()),
    };
    let folder =
        target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if !fs::metadata(folder).is_ok_and(|m| m.is_dir()) {
        return Err("its folder no longer exists".into());
    }
    let permissions = match fs::metadata(&target) {
        Ok(meta) if meta.permissions().readonly() => return Err("read-only file".into()),
        Ok(meta) => Some(meta.permissions()),
        Err(_) => None,
    };
    let now = stamp(&target).map_err(|err| err.to_string())?;
    if now != disk && Some(now) != seen {
        return Ok(Saved::Changed(now));
    }
    let name = target.file_name().map_or_else(Default::default, |n| n.to_string_lossy());
    let temp = folder.join(format!(".{name}.hal-save-{}", std::process::id()));
    let written = write(&temp, text, permissions).and_then(|()| {
        // Changed while we wrote: don't replace it.
        let again = stamp(&target)?;
        if again != now {
            return Ok(Some(again));
        }
        fault("rename")?;
        fs::rename(&temp, &target).map(|()| None)
    });
    match written {
        Ok(None) => stamp(&target).map(Saved::Written).map_err(|err| err.to_string()),
        Ok(Some(changed)) => {
            fs::remove_file(&temp).ok();
            Ok(Saved::Changed(changed))
        }
        Err(err) => {
            fs::remove_file(&temp).ok();
            Err(err.to_string())
        }
    }
}

fn write(temp: &Path, text: &Rope, permissions: Option<fs::Permissions>) -> io::Result<()> {
    fault("write")?;
    let file = fs::File::create(temp)?;
    let mut out = io::BufWriter::new(&file);
    for chunk in text.chunks() {
        out.write_all(chunk.as_bytes())?;
    }
    out.flush()?;
    drop(out);
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()
}

/// Where a recovered draft goes: `folder/name`, or `name (2)`… if taken.
pub fn free_name(folder: &Path, name: &str) -> PathBuf {
    let first = folder.join(name);
    if !first.exists() {
        return first;
    }
    (2..10_000).map(|n| folder.join(format!("{name} ({n})"))).find(|p| !p.exists()).unwrap_or(first)
}

#[cfg(test)]
thread_local! {
    /// The step a test wants a save to fail at.
    pub static FAULT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Fails at `step` when a test asks ([`FAULT`]).
#[cfg_attr(not(test), expect(clippy::unnecessary_wraps, reason = "it fails only in tests"))]
fn fault(step: &str) -> io::Result<()> {
    #[cfg(test)]
    if FAULT.get() == Some(step) {
        return Err(io::Error::other(format!("{step} failed")));
    }
    let _ = step;
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-disk-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rope(text: &str) -> Rope {
        Rope::from_str(text)
    }

    /// Set `path`'s modified time `secs` from now, so a same-size write
    /// is told apart without waiting.
    fn touch(path: &Path, secs: u64) {
        let when = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    }

    #[test]
    fn the_stamp_sees_every_change() {
        let dir = dir("stamp");
        let path = dir.join("a.txt");
        fs::write(&path, "one").unwrap();
        let first = stamp(&path).unwrap();
        assert_eq!(stamp(&path).unwrap(), first, "nothing changed");
        // Same size, other bytes.
        fs::write(&path, "two").unwrap();
        touch(&path, 5);
        let same_size = stamp(&path).unwrap();
        assert_ne!(same_size, first);
        // Replaced by another file (a rename over it).
        let other = dir.join("b.txt");
        fs::write(&other, "two").unwrap();
        fs::rename(&other, &path).unwrap();
        assert_ne!(stamp(&path).unwrap(), same_size);
        // Deleted.
        fs::remove_file(&path).unwrap();
        assert!(stamp(&path).unwrap().missing());
    }

    #[test]
    fn saves_and_sees_its_own_save() {
        let dir = dir("own");
        let path = dir.join("a.txt");
        fs::write(&path, "old").unwrap();
        let disk = stamp(&path).unwrap();
        let Ok(Saved::Written(new)) = save(&path, &rope("new\r\n"), disk, None) else { panic!() };
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\r\n");
        assert_eq!(stamp(&path).unwrap(), new, "our own save is no change");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
    }

    #[test]
    fn does_not_overwrite_a_change_it_has_not_seen() {
        let dir = dir("unseen");
        let path = dir.join("a.txt");
        fs::write(&path, "old").unwrap();
        let disk = stamp(&path).unwrap();
        fs::write(&path, "agent's").unwrap();
        let theirs = stamp(&path).unwrap();
        assert_eq!(save(&path, &rope("mine"), disk, None), Ok(Saved::Changed(theirs)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "agent's");
        // Keep mine: that change is seen, and the save goes ahead…
        assert!(matches!(save(&path, &rope("mine"), disk, Some(theirs)), Ok(Saved::Written(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
        // …but not over another change after it.
        fs::write(&path, "again").unwrap();
        touch(&path, 5);
        let again = stamp(&path).unwrap();
        assert_eq!(save(&path, &rope("mine 2"), disk, Some(theirs)), Ok(Saved::Changed(again)));
        // Deleted: a change too, until seen; then written again.
        fs::remove_file(&path).unwrap();
        assert_eq!(save(&path, &rope("x"), disk, None), Ok(Saved::Changed(Stamp::MISSING)));
        assert!(matches!(
            save(&path, &rope("x"), disk, Some(Stamp::MISSING)),
            Ok(Saved::Written(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
    }

    #[test]
    fn refuses_what_it_cannot_save() {
        let dir = dir("refuse");
        let link = dir.join("dangling");
        std::os::unix::fs::symlink(dir.join("gone"), &link).unwrap();
        assert_eq!(
            save(&link, &rope("x"), Stamp::MISSING, None).unwrap_err(),
            "the link points to a missing file"
        );
        let lost = dir.join("no-folder").join("a.txt");
        assert_eq!(
            save(&lost, &rope("x"), Stamp::MISSING, None).unwrap_err(),
            "its folder no longer exists"
        );
        let locked = dir.join("locked.txt");
        fs::write(&locked, "old").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
        let disk = stamp(&locked).unwrap();
        assert_eq!(save(&locked, &rope("x"), disk, None).unwrap_err(), "read-only file");
        assert_eq!(fs::read_to_string(&locked).unwrap(), "old");
    }

    #[test]
    fn saves_through_a_link_and_keeps_the_mode() {
        let dir = dir("link");
        let target = dir.join("real.sh");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
        let link = dir.join("link.sh");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let disk = stamp(&link).unwrap();
        assert!(matches!(save(&link, &rope("new"), disk, None), Ok(Saved::Written(_))));
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "still a link");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o750);
    }

    #[test]
    fn a_failed_write_or_rename_leaves_the_file_alone() {
        let dir = dir("fail");
        let path = dir.join("a.txt");
        fs::write(&path, "old").unwrap();
        let disk = stamp(&path).unwrap();
        for step in ["write", "rename"] {
            FAULT.set(Some(step));
            let result = save(&path, &rope("new"), disk, None);
            FAULT.set(None);
            assert_eq!(result.unwrap_err(), format!("{step} failed"));
            assert_eq!(fs::read_to_string(&path).unwrap(), "old");
            assert_eq!(
                fs::read_dir(&dir).unwrap().count(),
                1,
                "no temporary file left after {step}"
            );
        }
        // A folder it can't write in.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let result = save(&path, &rope("new"), disk, None);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn recovered_names_dont_overwrite() {
        let dir = dir("names");
        assert_eq!(free_name(&dir, "a.txt"), dir.join("a.txt"));
        fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(free_name(&dir, "a.txt"), dir.join("a.txt (2)"));
    }
}
