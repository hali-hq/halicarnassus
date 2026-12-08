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
    fs::{File, FileType, Metadata, OpenOptions},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    rc::Rc,
};

use super::paths::PluginPath as _;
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
/// Never one of the app's protected folders ([`crate::remote::is_secret`]):
/// paired phones' tokens, the remote socket folder, and `plugin-cache`.
fn absolute(path: &str) -> Result<PathBuf, String> {
    absolute_with(path, crate::remote::is_secret)
}

fn absolute_with(path: &str, is_protected: impl Fn(&Path) -> bool) -> Result<PathBuf, String> {
    crate::computers::ids::refuse_path(path)?;
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(format!("{}: use an absolute path.", path.display()));
    }
    if is_protected(&path) {
        return Err(format!("{}: the app's own, not for plugins.", path.display()));
    }
    Ok(path)
}

/// Why a non-regular file was refused, in plain words.
fn describe_non_regular(file_type: FileType) -> &'static str {
    if file_type.is_dir() {
        return "not a regular file (it's a folder)";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        if file_type.is_fifo() {
            return "not a regular file (it's a FIFO)";
        }
        if file_type.is_socket() {
            return "not a regular file (it's a socket)";
        }
        if file_type.is_char_device() || file_type.is_block_device() {
            return "not a regular file (it's a device)";
        }
    }
    "not a regular file"
}

fn require_regular_file(meta: &Metadata) -> io::Result<()> {
    let file_type = meta.file_type();
    if file_type.is_file() {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, describe_non_regular(file_type)))
}

/// Check that `path` (following symlinks) is a regular file, without opening it.
pub(crate) fn check_regular_file(path: &Path) -> io::Result<Metadata> {
    let meta = std::fs::metadata(path)?;
    require_regular_file(&meta)?;
    Ok(meta)
}

/// Open `path` only if it (following symlinks) is a regular file.
///
/// Checks `metadata()` before calling `open` so FIFOs can't block the caller
/// and devices aren't touched. On Unix, opens with `O_NONBLOCK` and re-checks
/// `fstat` on the open descriptor so a swap between `stat` and `open` can't
/// block either.
pub(crate) fn open_regular_file(path: &Path) -> io::Result<(File, Metadata)> {
    check_regular_file(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    require_regular_file(&meta)?;
    Ok((file, meta))
}

pub fn read_file(host: &mut HostState, path: &str) -> Result<Vec<u8>, String> {
    gate_read(host)?;
    let path = absolute(path)?;
    read_file_at(&path)
}

fn read_file_at(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |err: io::Error| format!("{}: {err}", path.display());
    let (file, meta) = open_regular_file(path).map_err(fail)?;
    if meta.len() > MAX_READ {
        return Err(format!(
            "{}: {} bytes is over read-file's 16 MB; use file-open.",
            path.display(),
            meta.len()
        ));
    }
    let mut data = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(MAX_READ + 1).read_to_end(&mut data).map_err(fail)?;
    if data.len() as u64 > MAX_READ {
        return Err(format!("{}: over read-file's 16 MB; use file-open.", path.display()));
    }
    Ok(data)
}

/// Up to `max_bytes` (capped at [`MAX_READ`]) of a file from byte `offset`:
/// fewer at its end, none past it.
pub fn read_file_range(
    host: &mut HostState,
    path: &str,
    offset: u64,
    max_bytes: u32,
) -> Result<Vec<u8>, String> {
    gate_read(host)?;
    let path = absolute(path)?;
    read_file_range_at(&path, offset, max_bytes)
}

fn read_file_range_at(path: &Path, offset: u64, max_bytes: u32) -> Result<Vec<u8>, String> {
    let fail = |err: io::Error| format!("{}: {err}", path.display());
    let (mut file, _) = open_regular_file(path).map_err(fail)?;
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
    copy_file_at(&src, &dst)
}

fn copy_file_at(src: &Path, dst: &Path) -> Result<(), String> {
    let describe = |path: &Path, err: io::Error| format!("{}: {err}", path.display());
    check_regular_file(src).map_err(|err| describe(src, err))?;
    let dir = dst.parent().ok_or_else(|| format!("{}: no parent folder.", dst.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| describe(dir, err))?;
    // Copied beside the destination, then renamed over it. `fs::copy` clones
    // the file on APFS, so even a big one is quick and never held in memory.
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(err) = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, dst)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(describe(src, err));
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
    // Checked again when it's taken (see `registry`): one may go on offer
    // in between.
    if crate::remote::pairing_secret_live(host.app()) {
        return Err(crate::remote::PAIRING_ON_SCREEN.into());
    }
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
    let event = t::HostEvent::PathChanged(path.plugin_path());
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

    /// A scratch folder removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("hal-fs-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo").arg(path).status().unwrap();
        assert!(status.success(), "mkfifo failed for {}", path.display());
    }

    #[test]
    fn write_atomic_makes_folders_replaces_and_leaves_no_temp_file() {
        let dir = TempDir::new("write");
        let path = dir.path().join("a/b/c.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = std::fs::read_dir(dir.path().join("a/b"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, ["c.json"]);
    }

    #[test]
    fn reads_and_copies_regular_files_and_symlinks() {
        let dir = TempDir::new("regular");
        let file = dir.path().join("hello.txt");
        std::fs::write(&file, b"hello world").unwrap();

        assert_eq!(read_file_at(&file).unwrap(), b"hello world");
        assert_eq!(read_file_range_at(&file, 6, 5).unwrap(), b"world");
        assert_eq!(read_file_range_at(&file, 100, 5).unwrap(), b"");

        let copied = dir.path().join("sub/copied.txt");
        copy_file_at(&file, &copied).unwrap();
        assert_eq!(std::fs::read(&copied).unwrap(), b"hello world");

        #[cfg(unix)]
        {
            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(read_file_at(&link).unwrap(), b"hello world");
            assert_eq!(read_file_range_at(&link, 0, 5).unwrap(), b"hello");

            let copied_link = dir.path().join("copied-link.txt");
            copy_file_at(&link, &copied_link).unwrap();
            assert_eq!(std::fs::read(&copied_link).unwrap(), b"hello world");

            let dangling = dir.path().join("dangling.txt");
            std::os::unix::fs::symlink(dir.path().join("missing.txt"), &dangling).unwrap();
            assert!(read_file_at(&dangling).is_err());
            assert!(read_file_range_at(&dangling, 0, 10).is_err());
            assert!(copy_file_at(&dangling, &dir.path().join("nope.txt")).is_err());
        }
    }

    #[test]
    fn refuses_directories_and_symlinks_to_directories() {
        let dir = TempDir::new("dir");
        let sub = dir.path().join("folder");
        std::fs::create_dir(&sub).unwrap();

        let err = read_file_at(&sub).unwrap_err();
        assert!(err.contains("not a regular file") && err.contains("folder"), "{err}");
        let err = read_file_range_at(&sub, 0, 16).unwrap_err();
        assert!(err.contains("not a regular file") && err.contains("folder"), "{err}");
        let dst = dir.path().join("should-not-exist/out.txt");
        let err = copy_file_at(&sub, &dst).unwrap_err();
        assert!(err.contains("not a regular file") && err.contains("folder"), "{err}");
        assert!(
            !dst.parent().unwrap().exists(),
            "refused copy must not create destination folders"
        );

        #[cfg(unix)]
        {
            let link = dir.path().join("folder-link");
            std::os::unix::fs::symlink(&sub, &link).unwrap();
            let err = read_file_at(&link).unwrap_err();
            assert!(err.contains("folder"), "{err}");
            let err = read_file_range_at(&link, 0, 16).unwrap_err();
            assert!(err.contains("folder"), "{err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_fifo_socket_and_device_without_blocking() {
        let dir = TempDir::new("special");

        // A FIFO with no writer would block File::open forever if not checked first.
        let fifo = dir.path().join("pipe");
        make_fifo(&fifo);
        let fifo_link = dir.path().join("pipe-link");
        std::os::unix::fs::symlink(&fifo, &fifo_link).unwrap();
        for path in [&fifo, &fifo_link] {
            let err = read_file_at(path).unwrap_err();
            assert!(err.contains("FIFO"), "{err}");
            let err = read_file_range_at(path, 0, 16).unwrap_err();
            assert!(err.contains("FIFO"), "{err}");
            let err = copy_file_at(path, &dir.path().join("out")).unwrap_err();
            assert!(err.contains("FIFO"), "{err}");
        }

        // Unix domain socket (keep the path short for sun_path limits).
        let sock = dir.path().join("s");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let err = read_file_at(&sock).unwrap_err();
        assert!(err.contains("socket"), "{err}");
        let err = read_file_range_at(&sock, 0, 16).unwrap_err();
        assert!(err.contains("socket"), "{err}");

        // Character device.
        let dev = Path::new("/dev/null");
        let err = read_file_at(dev).unwrap_err();
        assert!(err.contains("device"), "{err}");
        let err = read_file_range_at(dev, 0, 16).unwrap_err();
        assert!(err.contains("device"), "{err}");
        let err = copy_file_at(dev, &dir.path().join("dev-out")).unwrap_err();
        assert!(err.contains("device"), "{err}");
    }

    #[test]
    fn refuses_files_over_max_read() {
        let dir = TempDir::new("oversize");
        let big = dir.path().join("big.bin");
        let file = File::create(&big).unwrap();
        file.set_len(MAX_READ + 1).unwrap();
        let err = read_file_at(&big).unwrap_err();
        assert!(err.contains("16 MB"), "{err}");
    }

    #[test]
    fn absolute_refuses_protected_app_folders() {
        let dir = TempDir::new("protected");
        let cache = super::super::compile_cache::dir_in(dir.path());
        let entry = cache.join("0123456789abcdef.cwasm");
        let err = absolute_with(entry.to_str().unwrap(), |p| p.starts_with(&cache)).unwrap_err();
        assert!(err.contains("not for plugins"), "{err}");

        let ok = dir.path().join("notes.txt");
        assert_eq!(absolute_with(ok.to_str().unwrap(), |p| p.starts_with(&cache)).unwrap(), ok);
    }
}
