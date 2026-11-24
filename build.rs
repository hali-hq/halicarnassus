//! Stamps the binary with the git commit it was built from (`HAL_BUILD_COMMIT`,
//! with `-dirty` if tracked files had changes) and the build time
//! (`HAL_BUILD_TIME`), so a thread can tell which build of the app it's in.
//!
//! A release build (`.github/workflows/release.yml`) sets `HAL_RELEASE_VERSION`
//! to its tag without the "v": that becomes the app's version (`HAL_VERSION`,
//! otherwise Cargo.toml's) and turns on updates from the GitHub releases of
//! `HAL_RELEASE_REPO` (default: `GITHUB_REPOSITORY`, else CremboC/halicarnassus;
//! see `src/updater.rs`).

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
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
    println!("cargo:rustc-env=HAL_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=HAL_BUILD_TIME={time}");

    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let release = env("HAL_RELEASE_VERSION").unwrap_or_default();
    let version = if release.is_empty() {
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    } else {
        release.clone()
    };
    let repo = env("HAL_RELEASE_REPO")
        .or_else(|| env("GITHUB_REPOSITORY"))
        .unwrap_or_else(|| "CremboC/halicarnassus".into());
    println!("cargo:rustc-env=HAL_VERSION={version}");
    println!("cargo:rustc-env=HAL_RELEASE_VERSION={release}");
    println!("cargo:rustc-env=HAL_RELEASE_REPO={repo}");
    for name in ["HAL_RELEASE_VERSION", "HAL_RELEASE_REPO", "GITHUB_REPOSITORY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }

    // Re-stamp on a new commit, a branch switch, or a source change (for -dirty).
    for (flag, file) in [("--git-dir", "HEAD"), ("--git-common-dir", "packed-refs")] {
        if let Some(dir) = git(&["rev-parse", flag]) {
            println!("cargo:rerun-if-changed={dir}/{file}");
        }
    }
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(dir) = git(&["rev-parse", "--git-common-dir"])
    {
        println!("cargo:rerun-if-changed={dir}/{head}");
    }
    for dir in ["src", "plugins/sdk/wit", "Cargo.toml"] {
        println!("cargo:rerun-if-changed={dir}");
    }
}
