//! Where Halicarnassus keeps its data, and where the running app listens for
//! the `hal` command. Shared with `src/bin/hal/main.rs` (by `#[path]`), so it must
//! stay free of dependencies.

use std::path::{Path, PathBuf};

/// The app's name: Halicarnassus for a release build, Halicarnassium for a
/// copy built from source (see `build.rs`). Each keeps its own data and logs,
/// so both can be installed and run at once.
pub const APP_NAME: &str = env!("HAL_APP_NAME");

/// `~/Library/Application Support/<APP_NAME>`, or `$HAL_DATA_DIR`.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("HAL_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support").join(APP_NAME)
}

/// The app's socket for a data dir: `hal.sock` inside it, unless that path is
/// too long for a Unix socket (about 104 bytes on macOS); then a name in /tmp
/// derived from the data dir.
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
    PathBuf::from(format!("/tmp/halicarnassus-{hash:016x}.sock"))
}
