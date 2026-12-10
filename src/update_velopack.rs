//! Windows, installed with `Setup.exe`: Velopack (<https://velopack.io>)
//! puts updates in place. `vpk pack` (`scripts/package-windows.sh`) makes
//! the installer, which puts the app in `%LOCALAPPDATA%\HalicarnassusApp`:
//! `Update.exe`, and `current\` laid out as the zip has it. Not
//! `%LOCALAPPDATA%\Halicarnassus`: that's the data folder, and uninstalling
//! removes the install's whole folder.
//!
//! `updater` still looks for releases, offers them and picks the moment. This
//! downloads one through Velopack (`releases.win.json` and its package, from
//! the GitHub release) and hands it to `Update.exe`, which waits for the app
//! to quit, puts the new build in and starts it. There's no going back to the
//! old build if the new one won't start, as `updater::guard_boot` does for
//! the other installs.
//!
//! A copy unpacked from the zip isn't an install: `updater` swaps its folder
//! itself (`update_swap`).

use std::sync::OnceLock;

use velopack::{UpdateCheck, UpdateManager, VelopackApp, sources};

use crate::updater;

/// The version Velopack restarted this run into, after an update.
static RESTARTED_INTO: OnceLock<String> = OnceLock::new();
/// Whether `Setup.exe` installed this copy.
static INSTALLED: OnceLock<bool> = OnceLock::new();

/// Early in `main`, before any thread starts: it unsets Velopack's
/// environment variables (`VELOPACK_FIRSTRUN`, `VELOPACK_RESTART`), which
/// needs a single thread. On Velopack's install and uninstall hooks it exits;
/// otherwise it notes an update it restarted into and removes old packages.
/// It doesn't put a downloaded update in by itself: a second launch (refused,
/// as the app is already open) mustn't quit the running one.
pub fn run_hooks() {
    VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .on_restarted(|version| {
            // Set once, at start: it can't already hold a value.
            let _ = RESTARTED_INTO.set(version.to_string());
        })
        .run();
}

/// The version an update just restarted this run into, if it did.
pub fn restarted_into() -> Option<&'static str> {
    RESTARTED_INTO.get().map(String::as_str)
}

/// Whether `Setup.exe` installed this copy. Reads the disk the first time:
/// first called on a background thread (`updater::start`).
pub fn installed() -> bool {
    *INSTALLED.get_or_init(|| manager().is_ok())
}

/// Velopack's updater, reading GitHub's releases (or the testing feed's
/// `velopack/` folder). Fails when this copy isn't installed.
fn manager() -> Result<UpdateManager, String> {
    let made = if let Some(feed) = updater::test_feed() {
        UpdateManager::new(sources::HttpSource::new(format!("{feed}/velopack")), None, None)
    } else {
        let repo = format!("https://github.com/{}", updater::REPO);
        UpdateManager::new(sources::GithubSource::new(&repo, None, false), None, None)
    };
    made.map_err(|err| format!("Velopack: {err}"))
}

/// Download the newest release into the install's packages, unless it's
/// there already. On a background thread.
pub fn download(version: &str) -> Result<(), String> {
    let manager = manager()?;
    if manager.get_update_pending_restart().is_some_and(|a| a.Version == version) {
        return Ok(());
    }
    match manager
        .check_for_updates()
        .map_err(|err| format!("couldn't read the release feed: {err}"))?
    {
        UpdateCheck::UpdateAvailable(update) => {
            if update.TargetFullRelease.Version != version {
                log!(
                    "[updater] the feed has {} rather than {version}",
                    update.TargetFullRelease.Version
                );
            }
            manager.download_updates(&update, None).map_err(|err| {
                format!("couldn't download {}: {err}", update.TargetFullRelease.Version)
            })
        }
        UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => {
            Err(format!("the release feed has no build of {version} for Windows"))
        }
    }
}

/// What the updated app starts with: `--headless` stays, as on a restart
/// (`relaunch`).
fn restart_args() -> impl Iterator<Item = std::ffi::OsString> {
    std::env::args_os().skip(1).filter(|arg| arg == crate::HEADLESS_ARG)
}

/// Start `Update.exe` on the downloaded release: it waits for this process
/// to exit, puts the release in place and starts it. The caller quits. On a
/// background thread.
pub fn hand_over() -> Result<(), String> {
    let manager = manager()?;
    let update =
        manager.get_update_pending_restart().ok_or("the downloaded update isn't there any more")?;
    manager
        .wait_exit_then_apply_updates(&update, false, true, restart_args())
        .map_err(|err| format!("couldn't start Velopack's Update.exe: {err}"))
}
