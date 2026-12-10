//! Stamps the binary with the git commit it was built from (`HAL_BUILD_COMMIT`,
//! with `-dirty` if tracked files had changes) and the build time
//! (`HAL_BUILD_TIME`), so a thread can tell which build of the app it's in.
//!
//! A release build (`.github/workflows/release.yml`) sets `HAL_RELEASE_VERSION`
//! to its tag without the "v": that becomes the app's version (`HAL_VERSION`,
//! otherwise Cargo.toml's) and turns on updates from the GitHub releases of
//! `HAL_RELEASE_REPO` (default: `GITHUB_REPOSITORY`, else hali-hq/halicarnassus;
//! see `src/updater.rs`). It also names the app (`HAL_APP_NAME`): Halicarnassus
//! for a release, Halicarnassium for a copy built from source.

use std::io::Write as _;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new().file("src/ui/wallpaper.m").flag("-fobjc-arc").compile("wallpaper");
        println!("cargo:rustc-link-lib=framework=CoreImage");
        println!("cargo:rustc-link-lib=framework=ImageIO");
    }
    // The icon Explorer, the taskbar and the installer's shortcuts show.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.ico");
        let rc = std::path::Path::new(&std::env::var("OUT_DIR").map_err(std::io::Error::other)?)
            .join("icon.rc");
        // rc reads backslashes in a string as escapes.
        let path = icon.display().to_string().replace('\\', "/");
        std::fs::write(&rc, format!("1 ICON \"{path}\"\n"))?;
        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_optional()
            .map_err(std::io::Error::other)?;
        println!("cargo:rerun-if-changed=assets/icon.ico");
    }
    // One lock for the directives below (after `cc`, which prints its own).
    let mut out = std::io::stdout().lock();
    let commit = git(&["rev-parse", "--short=10", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let commit = if dirty { format!("{commit}-dirty") } else { commit };
    let time = Command::new("date")
        .args(["-u", "+%Y-%m-%d %H:%M UTC"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    writeln!(out, "cargo:rustc-env=HAL_BUILD_COMMIT={commit}")?;
    writeln!(out, "cargo:rustc-env=HAL_BUILD_TIME={time}")?;

    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let release = env("HAL_RELEASE_VERSION").unwrap_or_default();
    let version = if release.is_empty() {
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    } else {
        release.clone()
    };
    let repo = env("HAL_RELEASE_REPO")
        .or_else(|| env("GITHUB_REPOSITORY"))
        .unwrap_or_else(|| "hali-hq/halicarnassus".into());
    // A copy built from source is Halicarnassium, with its own name, icon,
    // bundle id and data folder, so it can be installed beside a release
    // (Halicarnassus) and run at the same time.
    let name = if release.is_empty() { "Halicarnassium" } else { "Halicarnassus" };
    writeln!(out, "cargo:rustc-env=HAL_APP_NAME={name}")?;
    writeln!(out, "cargo:rustc-env=HAL_VERSION={version}")?;
    writeln!(out, "cargo:rustc-env=HAL_RELEASE_VERSION={release}")?;
    writeln!(out, "cargo:rustc-env=HAL_RELEASE_REPO={repo}")?;
    for name in ["HAL_RELEASE_VERSION", "HAL_RELEASE_REPO", "GITHUB_REPOSITORY"] {
        writeln!(out, "cargo:rerun-if-env-changed={name}")?;
    }

    // Re-stamp on a new commit, a branch switch, or a source change (for -dirty).
    for (flag, file) in [("--git-dir", "HEAD"), ("--git-common-dir", "packed-refs")] {
        if let Some(dir) = git(&["rev-parse", flag]) {
            writeln!(out, "cargo:rerun-if-changed={dir}/{file}")?;
        }
    }
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(dir) = git(&["rev-parse", "--git-common-dir"])
    {
        writeln!(out, "cargo:rerun-if-changed={dir}/{head}")?;
    }
    for dir in ["src", "plugins/sdk/wit", "Cargo.toml"] {
        writeln!(out, "cargo:rerun-if-changed={dir}")?;
    }
    Ok(())
}
