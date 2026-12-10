//! Where Halicarnassus keeps its data, and where the running app listens for
//! the `hal` command. Shared with `src/bin/hal/main.rs` (by `#[path]`), so it must
//! stay free of dependencies.
//!
//! Each copy has its own data folder: `~/Library/Application Support/<APP_NAME>`
//! on macOS, `%LOCALAPPDATA%\<APP_NAME>` on Windows, `$XDG_DATA_HOME/<APP_NAME>`
//! (`~/.local/share/<APP_NAME>`) elsewhere.
//! It can use the other copy's instead (Halicarnassium a release's, or the
//! reverse), to carry on its threads: a small file beside the folders says
//! so (`data_choice_path`), written by Settings → About. Two copies never
//! run on one folder at once; the one answering on its socket has it.

use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// The app's name: Halicarnassus for a release build, Halicarnassium for a
/// copy built from source (see `build.rs`). Each keeps its own data and logs,
/// so both can be installed and run at once.
pub const APP_NAME: &str = env!("HAL_APP_NAME");

/// The other copy's name: the one whose data folder this copy can use instead.
pub const OTHER_APP_NAME: &str =
    if env!("HAL_RELEASE_VERSION").is_empty() { "Halicarnassus" } else { "Halicarnassium" };

/// Whose data folder a copy uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataChoice {
    Own,
    Other,
}

impl DataChoice {
    /// The folder it names (whatever `HAL_DATA_DIR` says).
    pub fn folder(self) -> PathBuf {
        support_dir().join(match self {
            DataChoice::Own => APP_NAME,
            DataChoice::Other => OTHER_APP_NAME,
        })
    }
}

/// `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` (or
/// `~/.local/share`) elsewhere; or `$HAL_SUPPORT_DIR` (a testing hook, for
/// trying the switch without the real folders).
fn support_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("HAL_SUPPORT_DIR") {
        return PathBuf::from(dir);
    }
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    }
    let home = home().unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        xdg_dir("XDG_DATA_HOME", &home, ".local/share")
    }
}

/// The user's home folder: `$HOME`, or `%USERPROFILE%` on Windows. `None`
/// when it isn't set (or is empty).
pub fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// `$<var>` when it's an absolute path (the XDG spec ignores relative ones),
/// else `<home>/<fallback>`.
pub fn xdg_dir(var: &str, home: &Path, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

/// The file that says this copy uses the other copy's folder:
/// `<APP_NAME>.data-folder` beside the folders, holding the other's name.
/// No file (or anything else in it): its own.
pub fn data_choice_path() -> PathBuf {
    support_dir().join(format!("{APP_NAME}.data-folder"))
}

/// Whose folder this copy uses, as the file says now.
pub fn data_choice() -> DataChoice {
    match std::fs::read_to_string(data_choice_path()) {
        Ok(name) if name.trim() == OTHER_APP_NAME => DataChoice::Other,
        _ => DataChoice::Own,
    }
}

/// `$HAL_DATA_DIR`, else the folder `data_choice` names. Decided once per
/// run: a switch relaunches the app for real.
pub fn data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| match std::env::var_os("HAL_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        // Unit tests never touch the user's data: a test that saved the UI
        // config once replaced the running app's grants and trust.
        None if cfg!(test) => {
            let dir =
                std::env::temp_dir().join(format!("halicarnassus-test-{}", std::process::id()));
            // Left by an earlier run that had the same pid: tests expect an
            // empty folder (a file left where one wants a folder failed it).
            std::fs::remove_dir_all(&dir).ok();
            dir
        }
        None => data_choice().folder(),
    })
    .clone()
}

/// The app's socket for a data dir: `hal.sock` inside it, unless that path is
/// too long for a Unix socket (about 104 bytes on macOS); then a name in /tmp
/// (Windows: the temp folder) derived from the data dir.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    let preferred = data_dir.join("hal.sock");
    if preferred.as_os_str().len() <= 100 {
        return preferred;
    }
    // FNV-1a: stable across builds (unlike std's hasher).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data_dir.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let tmp = if cfg!(windows) { std::env::temp_dir() } else { PathBuf::from("/tmp") };
    tmp.join(format!("halicarnassus-{hash:016x}.sock"))
}
