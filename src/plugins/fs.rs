//! Small files for plugins: reading and writing whole files, and watching
//! paths for changes. (Listing a folder is `read-folder`, in `host_api`.)
//!
//! Reading needs the "read-files" capability (the same one `file-open` uses,
//! see `crate::textfiles`), writing needs "write-files". Both are approved by
//! the user once per plugin (`crate::processes::grants`).
//!
//! Watching is polling: every [`WATCH_EVERY`], each watched path's signature
//! (size and modification time of the file, or of everything under a folder)
//! is recomputed off the main thread, and the owner gets `path-changed` when
//! it differs. That's plenty for the small folders plugins keep data in, and
//! it needs no native file-event API.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{App, AppContext as _};

use super::{
    config::UiConfig,
    interests, registry,
    runtime::{Effect, HostState, t},
};
use crate::processes::grants;

/// The capability writing needs.
pub const WRITE: &str = "write-files";
/// The biggest file `read-file` returns.
const MAX_READ: u64 = 16 << 20;
/// How often watched paths are checked.
const WATCH_EVERY: Duration = Duration::from_millis(500);
/// A watched folder stops being walked past this many entries.
const MAX_WALK: usize = 20_000;

fn gate_read(host: &mut HostState) -> Result<(), String> {
    grants::gate(host, crate::textfiles::CAPABILITY, "read files", true)
}

fn gate_write(host: &mut HostState) -> Result<(), String> {
    grants::gate(host, WRITE, "write files", true)
}

/// Plugins pass absolute paths; anything else would depend on the app's cwd.
fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{}: use an absolute path.", path.display()))
    }
}

pub fn read_file(host: &mut HostState, path: &str) -> Result<Vec<u8>, String> {
    gate_read(host)?;
    let path = absolute(path)?;
    let meta = std::fs::metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    if meta.len() > MAX_READ {
        return Err(format!(
            "{}: {} bytes is over read-file's 16 MB; use file-open.",
            path.display(),
            meta.len()
        ));
    }
    std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))
}

/// Up to `max_bytes` (capped at [`MAX_READ`]) of a file from byte `offset`:
/// fewer at its end, none past it.
pub fn read_file_range(
    host: &mut HostState,
    path: &str,
    offset: u64,
    max_bytes: u32,
) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    gate_read(host)?;
    let path = absolute(path)?;
    let fail = |err: std::io::Error| format!("{}: {err}", path.display());
    let mut file = std::fs::File::open(&path).map_err(fail)?;
    file.seek(SeekFrom::Start(offset)).map_err(fail)?;
    let mut data = Vec::new();
    file.take(u64::from(max_bytes).min(MAX_READ)).read_to_end(&mut data).map_err(fail)?;
    Ok(data)
}

pub fn write_file(host: &mut HostState, path: &str, data: &[u8]) -> Result<(), String> {
    gate_write(host)?;
    let path = absolute(path)?;
    write_atomic(&path, data)
}

/// Write beside `path`, then rename over it, so readers (and watchers) never
/// see half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let describe = |err: std::io::Error| format!("{}: {err}", path.display());
    let dir = path.parent().ok_or_else(|| format!("{}: no parent folder.", path.display()))?;
    std::fs::create_dir_all(dir).map_err(describe)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Unique per write: two threads may write the same file at once (the
    // compiled-plugin cache, see `compile_cache`).
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(data)?;
        file.sync_all()
    });
    if let Err(err) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(describe(err));
    }
    Ok(())
}

pub fn copy_file(host: &mut HostState, src: &str, dst: &str) -> Result<(), String> {
    gate_read(host)?;
    gate_write(host)?;
    let (src, dst) = (absolute(src)?, absolute(dst)?);
    let describe = |path: &Path, err: std::io::Error| format!("{}: {err}", path.display());
    let dir = dst.parent().ok_or_else(|| format!("{}: no parent folder.", dst.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| describe(dir, err))?;
    // Copied beside the destination, then renamed over it. `fs::copy` clones
    // the file on APFS, so even a big one is quick and never held in memory.
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(err) = std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(describe(&src, err));
    }
    Ok(())
}

pub fn remove_file(host: &mut HostState, path: &str) -> Result<(), String> {
    gate_write(host)?;
    let path = absolute(path)?;
    let meta =
        std::fs::symlink_metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let removed =
        if meta.is_dir() { std::fs::remove_dir(&path) } else { std::fs::remove_file(&path) };
    removed.map_err(|err| format!("{}: {err}", path.display()))
}

pub fn screenshot(host: &mut HostState, path: &str, max_width: u32) -> Result<(), String> {
    gate_write(host)?;
    let path = absolute(path)?;
    host.effects.push(Effect::Screenshot(path, max_width));
    Ok(())
}

// ---- Watching ------------------------------------------------------------------------

/// (plugin id, path) → the signature it had when last checked; `None` until
/// the first check (which never counts as a change).
type Watches = HashMap<(String, PathBuf), Option<u64>>;

fn watches() -> &'static Mutex<Watches> {
    static WATCHES: OnceLock<Mutex<Watches>> = OnceLock::new();
    WATCHES.get_or_init(Mutex::default)
}

pub fn watch(host: &mut HostState, path: &str, on: bool) -> Result<(), String> {
    let path = absolute(path)?;
    let key = (host.plugin_id.clone(), path);
    if !on {
        watches().lock().unwrap().remove(&key);
        return Ok(());
    }
    gate_read(host)?;
    // The first signature is taken by the watch loop, off the main thread: a
    // big folder takes a while to walk.
    watches().lock().unwrap().entry(key).or_insert(None);
    Ok(())
}

/// Stop every watch of `plugin`: its read access was declined, or no plugin
/// has its id any more.
pub fn unwatch_plugin(plugin: &str) {
    watches().lock().unwrap().retain(|(p, _), _| p != plugin);
}

/// Start checking watched paths.
pub fn init(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            // A disabled plugin gets no events, so its paths aren't walked.
            // Its watches stay: enabling it again doesn't run its `init`
            // again, and the first check after that reports what changed.
            let disabled = cx.update(|cx| {
                cx.try_global::<UiConfig>().map(|c| c.disabled.clone()).unwrap_or_default()
            });
            let paths: Vec<(String, PathBuf)> = watches()
                .lock()
                .unwrap()
                .keys()
                .filter(|(plugin, _)| !disabled.contains(plugin))
                .cloned()
                .collect();
            if paths.is_empty() {
                continue;
            }
            let changed: Vec<(String, PathBuf)> = cx
                .background_spawn(async move {
                    let now: Vec<_> = paths
                        .into_iter()
                        .map(|key| {
                            let sig = signature(&key.1);
                            (key, sig)
                        })
                        .collect();
                    let mut watches = watches().lock().unwrap();
                    now.into_iter()
                        .filter_map(|(key, sig)| {
                            // Unwatched meanwhile: drop it.
                            let old = watches.get_mut(&key)?;
                            let changed = old.is_some_and(|old| old != sig);
                            *old = Some(sig);
                            changed.then_some(key)
                        })
                        .collect()
                })
                .await;
            if changed.is_empty() {
                continue;
            }
            cx.update(|cx| {
                let mut told = std::collections::BTreeSet::new();
                for (plugin, path) in changed {
                    let event = t::HostEvent::PathChanged(path.to_string_lossy().into_owned());
                    let _ = registry::deliver(&plugin, &event, cx);
                    told.insert(plugin);
                }
                // Only those told may draw something else.
                for plugin in told {
                    interests::bump(interests::Change::plugin(plugin), cx);
                }
            });
        }
    })
    .detach();
}

/// A hash of what's at `path`: the file's size and modification time, or
/// those of everything under a folder (names included, so renames count).
fn signature(path: &Path) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut seen = 0;
    walk(path, Path::new(""), &mut hasher, &mut seen);
    hasher.finish()
}

fn walk(path: &Path, rel: &Path, hasher: &mut impl Hasher, seen: &mut usize) {
    *seen += 1;
    if *seen > MAX_WALK {
        return;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        rel.hash(hasher);
        "missing".hash(hasher);
        return;
    };
    rel.hash(hasher);
    meta.len().hash(hasher);
    meta.modified().ok().map(millis).hash(hasher);
    if !meta.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else { return };
    let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
    names.sort();
    for name in names {
        walk(&path.join(&name), &rel.join(&name), hasher, seen);
    }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-fs-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_atomic_makes_folders_replaces_and_leaves_no_temp_file() {
        let dir = scratch("write");
        let path = dir.join("a/b/c.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> =
            std::fs::read_dir(dir.join("a/b")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["c.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_changes_with_contents_and_names_only() {
        let dir = scratch("sig");
        std::fs::write(dir.join("x"), "1").unwrap();
        let first = signature(&dir);
        assert_eq!(signature(&dir), first, "nothing changed");
        std::fs::write(dir.join("x"), "22").unwrap();
        let resized = signature(&dir);
        assert_ne!(resized, first, "a file changed size");
        std::fs::rename(dir.join("x"), dir.join("y")).unwrap();
        assert_ne!(signature(&dir), resized, "a file was renamed");
        let missing = dir.join("nope");
        assert_eq!(signature(&missing), signature(&missing), "a missing path is stable");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
