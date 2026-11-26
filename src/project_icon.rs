//! Project icons: the image a project is drawn with in the sidebar and on
//! workspace tabs. The user can pick one ([`store`] copies it into the
//! app's storage, so it outlives the file it came from); otherwise a logo
//! found in the repository ([`detect`]); otherwise plugins draw the
//! project's initials. Both touch the disk, so they run off the main thread.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};

/// Image files an `image` node draws.
const EXTENSIONS: &[&str] = &["svg", "png", "jpg", "jpeg", "gif", "webp"];

/// Folders looked in for a logo, in order: the project's own setting first,
/// then where repositories usually keep one.
const FOLDERS: &[&str] = &[
    ".halicarnassus",
    "",
    "assets",
    "public",
    "static",
    "docs",
    ".github",
    "resources",
    "images",
    "img",
];

/// File names (before the extension) taken as a logo, best first.
const NAMES: &[&str] = &["icon", "logo", "app-icon", "appicon", "favicon"];

/// Where picked icons are kept.
fn dir() -> PathBuf {
    crate::store::data_dir().join("project-icons")
}

/// Whether `path` is a file type project icons can be.
fn is_icon_type(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// A logo in the repository at `root`: the first of [`NAMES`] (any case, any
/// of [`EXTENSIONS`], SVG before bitmaps) in the first of [`FOLDERS`] that
/// has one. One `read_dir` per folder.
pub fn detect(root: &Path) -> Option<PathBuf> {
    FOLDERS.iter().find_map(|folder| best_in(&root.join(folder)))
}

/// The best logo directly in `dir`, if any.
fn best_in(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
            let name_rank = NAMES.iter().position(|n| *n == stem)?;
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            let ext_rank = EXTENSIONS.iter().position(|e| *e == ext)?;
            entry.file_type().ok()?.is_file().then_some(((name_rank, ext_rank), path))
        })
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
}

/// Copy the image at `source` into the app's storage as a project icon,
/// returning where it went. Each copy gets a fresh name, so the window
/// doesn't draw an old picture it cached for the same path.
pub fn store(source: &Path) -> Result<PathBuf> {
    if !is_icon_type(source) {
        bail!("{} isn't an image (SVG, PNG, JPEG, GIF or WebP)", source.display());
    }
    crate::plugins::fs::check_regular_file(source)
        .with_context(|| format!("couldn't copy {}", source.display()))?;
    let ext = source.extension().and_then(OsStr::to_str).unwrap_or("png").to_ascii_lowercase();
    let dir = dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    let path = dir.join(format!("{}.{ext}", uuid::Uuid::new_v4()));
    std::fs::copy(source, &path).with_context(|| format!("couldn't copy {}", source.display()))?;
    Ok(path)
}

/// Delete a copy [`store`] made, once nothing uses it. Anything outside the
/// icons folder is left alone.
pub fn remove(path: &Path) {
    if path.parent() == Some(dir().as_path())
        && let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log!("[project-icon] couldn't remove {}: {err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh empty folder, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let dir = std::env::temp_dir().join(format!("hal-icon-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch(root: &Path, rel: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn detect_prefers_the_setting_then_names_then_svg() {
        let tmp = TempDir::new();
        let root = tmp.0.as_path();
        assert_eq!(detect(root), None);
        touch(root, "assets/favicon.png");
        assert_eq!(detect(root), Some(root.join("assets/favicon.png")));
        // The root comes before assets/.
        touch(root, "Logo.PNG");
        assert_eq!(detect(root), Some(root.join("Logo.PNG")));
        // `icon` beats `logo`; SVG beats PNG.
        touch(root, "icon.png");
        touch(root, "icon.svg");
        assert_eq!(detect(root), Some(root.join("icon.svg")));
        touch(root, ".halicarnassus/logo.jpg");
        assert_eq!(detect(root), Some(root.join(".halicarnassus/logo.jpg")));
    }

    #[test]
    fn detect_skips_other_files_and_folders() {
        let tmp = TempDir::new();
        let root = tmp.0.as_path();
        touch(root, "logo.txt");
        touch(root, "iconography.png");
        std::fs::create_dir_all(root.join("icon.png")).unwrap();
        assert_eq!(detect(root), None);
    }

    #[test]
    fn only_images_are_icons() {
        assert!(is_icon_type(Path::new("/a/Logo.SVG")));
        assert!(is_icon_type(Path::new("/a/b.webp")));
        assert!(!is_icon_type(Path::new("/a/b.ico")));
        assert!(!is_icon_type(Path::new("/a/b")));
    }
}
