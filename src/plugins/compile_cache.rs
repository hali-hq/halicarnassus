//! The compiled-plugin cache: `<data dir>/plugin-cache/<hash>.cwasm`, one
//! native build per distinct `.wasm` (and engine). Every plugin build adds an
//! entry, so it's pruned once the plugins have loaded at launch: whatever
//! this run didn't use and nobody used lately goes.
//!
//! An entry this run is using, or is about to, is never deleted: [`claim`]
//! marks it before it's read or written, under the same lock [`prune`] holds
//! while it deletes. [`write`] goes through a temp file and a rename so a
//! concurrent load never reads a half-written file.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};

/// Entries unused for this long go, unless this run uses them. Keeps another
/// instance's on the same data dir (the installed app and a dev build, say)
/// from being recompiled every time the other one starts.
pub const KEEP_UNUSED: Duration = Duration::from_secs(24 * 60 * 60);

/// The cache entries this run has used or is about to.
static IN_USE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// The host-owned compiled-plugin cache directory inside `data_dir`.
pub fn dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("plugin-cache")
}

/// The host-owned compiled-plugin cache directory for this instance.
pub fn dir() -> PathBuf {
    dir_in(&crate::store::data_dir())
}

/// The entry for a hash of the wasm and the engine.
pub fn entry(dir: &Path, hash: u64) -> PathBuf {
    dir.join(format!("{hash:016x}.cwasm"))
}

/// Mark `path` as used by this run before reading or writing it: [`prune`]
/// leaves it alone from then on. Also refreshes its modification time, which
/// is when it was last used, as far as pruning in other runs is concerned.
pub fn claim(path: &Path) {
    IN_USE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .insert(path.to_owned());
    // Opening for writing doesn't truncate; only the metadata changes. Best
    // effort: missing (not built yet), or failing, it just looks older to a
    // later run's pruning, which at worst means compiling it again.
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Write an entry whole or not at all: beside it, then renamed over it, so
/// a concurrent load never reads half of one. Creates the cache directory with
/// mode `0700` on Unix so only this user can read or write precompiled code.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|err| format!("{}: {err}", dir.display()))?;
    }
    super::fs::write_atomic(path, bytes)
}

/// Delete the entries (and leftover temp files) in `dir` that this run hasn't
/// claimed and that weren't used in the last [`KEEP_UNUSED`]. Returns how
/// many files and bytes went. Blocking: call off the main thread.
pub fn prune(dir: &Path) -> (usize, u64) {
    let in_use = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
    let empty = HashSet::new();
    let cutoff = SystemTime::now().checked_sub(KEEP_UNUSED).unwrap_or(SystemTime::UNIX_EPOCH);
    // Held while deleting, so nothing claims an entry in between.
    prune_in(dir, in_use.as_ref().unwrap_or(&empty), cutoff)
}

/// [`prune`], given what's in use and the oldest last use to keep.
fn prune_in(dir: &Path, in_use: &HashSet<PathBuf>, cutoff: SystemTime) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return (0, 0) };
    let (mut files, mut bytes) = (0, 0);
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Ours: entries, and temp files `fs::write_atomic` left behind.
        if !(name.ends_with(".cwasm") || name.starts_with('.') && name.ends_with(".tmp")) {
            continue;
        }
        if in_use.contains(&path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.modified().is_ok_and(|m| m > cutoff) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            files += 1;
            bytes += meta.len();
        }
    }
    (files, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hal-cache-test-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn age(path: &Path, by: Duration) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - by).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn prune_keeps_what_is_in_use_or_recent_and_ours_only() {
        let dir = scratch("prune");
        let day = Duration::from_secs(24 * 60 * 60);
        let used = entry(&dir, 1);
        let recent = entry(&dir, 2);
        let old = entry(&dir, 3);
        let old_tmp = dir.join(".0000000000000004.cwasm.1.tmp");
        let other = dir.join("notes.txt");
        for path in [&used, &recent, &old, &old_tmp, &other] {
            std::fs::write(path, b"1234").unwrap();
        }
        for path in [&used, &old, &old_tmp, &other] {
            age(path, 3 * day);
        }
        let in_use = HashSet::from([used]);
        let cutoff = SystemTime::now() - day;
        assert_eq!(prune_in(&dir, &in_use, cutoff), (2, 8));
        assert_eq!(
            names(&dir),
            ["0000000000000001.cwasm", "0000000000000002.cwasm", "notes.txt"],
            "in use, used lately, and not ours stay"
        );
        assert_eq!(prune_in(&dir.join("missing"), &in_use, cutoff), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_refreshes_last_use_and_protects_from_prune() {
        let dir = scratch("claim");
        let path = entry(&dir, 7);
        write(&path, b"native").unwrap();
        age(&path, Duration::from_secs(10 * 24 * 60 * 60));
        claim(&path);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(modified > SystemTime::now() - Duration::from_secs(60), "touched");
        // Even long unused, a claimed entry stays.
        age(&path, Duration::from_secs(10 * 24 * 60 * 60));
        assert_eq!(prune(&dir), (0, 0));
        assert_eq!(std::fs::read(&path).unwrap(), b"native");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
