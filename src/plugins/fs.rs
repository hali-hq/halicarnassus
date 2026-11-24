//! Small files for plugins: reading and writing whole files, and watching
//! paths for changes. (Listing a folder is `read-folder`, in `host_api`.)
//!
//! Reading needs the "read-files" capability (the same one `file-open` uses,
//! see `crate::textfiles`), writing needs "write-files". Both are approved by
//! the user once per plugin (`crate::processes::grants`).
//!
//! Watching is on the app's file watcher ([`crate::watcher`], the OS's file
//! events): the owner gets `path-changed` once per burst of changes at the
//! path or under it. Nothing polls.

use std::{
    collections::HashMap,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{App, Global};

use super::{
    config::UiConfig,
    interests, registry,
    runtime::{Effect, HostState, t},
};
use crate::{
    processes::grants,
    watcher::{self, Change, Scope},
};

/// The capability writing needs.
pub const WRITE: &str = "write-files";
/// The biggest file `read-file` returns.
const MAX_READ: u64 = 16 << 20;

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

/// Each plugin's watches: (plugin id, path) → its watch.
#[derive(Default)]
struct Watches(HashMap<(String, PathBuf), Watching>);

impl Global for Watches {}

struct Watching {
    id: watcher::WatchId,
    /// It changed while the plugin was disabled: tell it once it's enabled.
    missed: bool,
}

pub fn watch(host: &mut HostState, path: &str, on: bool) -> Result<(), String> {
    let path = absolute(path)?;
    if on {
        gate_read(host)?;
    }
    host.effects.push(Effect::Watch(path, on));
    Ok(())
}

/// Start or stop `plugin`'s watch of `path` (its `watch` call, applied).
pub fn set_watch(plugin: &str, path: PathBuf, on: bool, cx: &mut App) {
    let key = (plugin.to_owned(), path);
    let watching = cx.try_global::<Watches>().and_then(|w| w.0.get(&key)).map(|w| w.id);
    match (on, watching) {
        (true, None) => {
            let (owner, watched) = key.clone();
            let handler: watcher::Handler =
                Rc::new(move |change, cx| changed(&owner, &watched, change, cx));
            match watcher::watch(&key.1, Scope::Path, handler, cx) {
                Ok(id) => {
                    cx.default_global::<Watches>().0.insert(key, Watching { id, missed: false });
                }
                Err(err) => {
                    plugin_log!(
                        plugin,
                        "[plugins] {plugin}: can't watch {}: {err}",
                        key.1.display()
                    );
                }
            }
        }
        (false, Some(id)) => {
            watcher::unwatch(id, cx);
            cx.global_mut::<Watches>().0.remove(&key);
        }
        _ => {}
    }
}

fn changed(plugin: &str, path: &Path, change: Result<Change, String>, cx: &mut App) {
    let key = (plugin.to_owned(), path.to_owned());
    if let Err(err) = change {
        plugin_log!(plugin, "[plugins] {plugin}: can't watch {}: {err}", path.display());
        if let Some(watches) = cx.try_global::<Watches>()
            && watches.0.contains_key(&key)
        {
            cx.global_mut::<Watches>().0.remove(&key);
        }
        return;
    }
    // A disabled plugin hears nothing. Its watches stay: enabling it again
    // doesn't run its `init` again, so it's told then ([`plugin_enabled`]).
    let disabled = cx.try_global::<UiConfig>().is_some_and(|c| c.disabled.contains(plugin));
    if disabled {
        if let Some(watching) = cx.default_global::<Watches>().0.get_mut(&key) {
            watching.missed = true;
        }
        return;
    }
    tell(plugin, path, cx);
}

fn tell(plugin: &str, path: &Path, cx: &mut App) {
    let event = t::HostEvent::PathChanged(path.to_string_lossy().into_owned());
    let _ = registry::deliver(plugin, &event, cx);
    // Only it may draw something else.
    interests::bump(interests::Change::plugin(plugin), cx);
}

/// `plugin` was enabled again: tell it what changed meanwhile.
pub fn plugin_enabled(plugin: &str, cx: &mut App) {
    let Some(watches) = cx.try_global::<Watches>() else { return };
    let missed: Vec<PathBuf> = watches
        .0
        .iter()
        .filter(|((p, _), w)| p == plugin && w.missed)
        .map(|((_, path), _)| path.clone())
        .collect();
    for path in missed {
        if let Some(watching) =
            cx.global_mut::<Watches>().0.get_mut(&(plugin.to_owned(), path.clone()))
        {
            watching.missed = false;
        }
        tell(plugin, &path, cx);
    }
}

/// Stop every watch of `plugin`: its read access was declined, or no plugin
/// has its id any more.
pub fn unwatch_plugin(plugin: &str, cx: &mut App) {
    let Some(watches) = cx.try_global::<Watches>() else { return };
    let ids: Vec<_> = watches
        .0
        .iter()
        .filter(|((p, _), _)| p == plugin)
        .map(|(key, w)| (key.clone(), w.id))
        .collect();
    for (key, id) in ids {
        watcher::unwatch(id, cx);
        cx.global_mut::<Watches>().0.remove(&key);
    }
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
}
