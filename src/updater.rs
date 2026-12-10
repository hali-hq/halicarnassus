//! Updates from GitHub releases.
//!
//! A release build (made by `.github/workflows/release.yml` from a `v*` tag,
//! see `build.rs`) looks for a newer release of `HAL_RELEASE_REPO` soon after
//! it starts and every few hours, unless the user turned that off
//! (`settings::UpdateChannel::Off`). Installing downloads its zip and stages
//! the app in it next to this one (`.<name>.app.new`), then puts it in place
//! and restarts in place (`handoff::restart`), so conversations and terminals
//! keep running. The swap waits for the restart, so the bundle on disk always
//! matches the host that's running (its plugins, its `hal`).
//!
//! How a newer release goes in (`settings::UpdateInstall`):
//!
//! - **Automatic** (the default): it downloads at once, and goes in at the
//!   first quiet moment ([`idle`]): no input for a while, nothing asking the
//!   user anything. While the first-run welcome is up, at once.
//! - **Ask**: a toast offers it, and nothing happens until Install.
//!
//! An update that doesn't start mustn't strand anyone, least of all one that
//! went in by itself. So the replaced app is kept (`.<name>.app.old`) and a
//! ledger in the data folder (`update.json`) notes the update as pending
//! until the new build has run for a little while ([`CONFIRM_AFTER`]). If the
//! app is launched again with it still pending, the last start failed:
//! [`guard_boot`], early in `main`, puts the old app back, runs it, and that
//! version is no longer installed by itself. That only helps when the new
//! build gets as far as `main`; one that can't even load stays broken.
//!
//! A copy built from a source tree never updates itself: that's what
//! `scripts/install.sh` is for.
//!
//! On Linux the same goes for a release unpacked from its tarball
//! (`scripts/package-linux.sh`): the `halicarnassus/` folder takes the
//! bundle's place (`.halicarnassus.new`, `.halicarnassus.old` beside it). Only
//! a folder laid out as the tarball has it, with a `VERSION` file naming the
//! running build, is replaced ([`verify_install`]); any other copy says why in
//! `hal update` and is left alone.
//!
//! On Windows the release's zip unpacks the same way (`ureq` downloads it,
//! the `zip` crate unpacks it), but the app can't move the folder it runs
//! from: a helper started as it quits does the swap (`update_swap`), and so
//! does a rollback. A restart there ends turns and terminals, so an update
//! goes in by itself only when there are none.
//!
//! Requests go through `curl` (always on macOS; `ureq` on Windows) without
//! authentication, since the releases repository is public. On macOS, a
//! download through our own client isn't quarantined, so the ad-hoc signed
//! build runs without Gatekeeper asking.
//!
//! Testing hook: `HAL_UPDATE_FEED=http://127.0.0.1:<port>` turns updates on in
//! any build and asks `<feed>/releases/latest` (GitHub's JSON) instead, a few
//! seconds after start.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Global, Task};
use serde::{Deserialize, Serialize};

use crate::{
    instance::VERSION,
    plugins::{manager, notifications, registry, runtime::t},
    settings::{self, UpdateChannel, UpdateInstall},
};

/// The repo whose releases this build follows.
pub(crate) const REPO: &str = env!("HAL_RELEASE_REPO");
/// The tag this copy was built from, without its "v"; empty when it wasn't
/// built for a release.
const RELEASE_VERSION: &str = env!("HAL_RELEASE_VERSION");
/// The key of the update toast.
const KEY: &str = "hal.update";
/// The key of the toast saying what the last update did.
const RESULT_KEY: &str = "hal.update.result";
/// How long after starting to look first: not while the app is still busy
/// starting, or restarting after an update.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(4 * 60 * 60);
/// How often a downloaded update looks for a quiet moment to go in.
const IDLE_POLL: Duration = Duration::from_secs(30);
/// Quiet enough to restart: no click or key for this long with the app in
/// front, or this long with it behind other apps.
const IDLE_IN_FRONT: Duration = Duration::from_secs(10 * 60);
const IDLE_BEHIND: Duration = Duration::from_secs(2 * 60);
/// How long a new build runs before its update counts as a good one.
const CONFIRM_AFTER: Duration = Duration::from_secs(15);
/// The first-run welcome's panels: restarting under it interrupts nothing.
const ONBOARDING: &str = "hal.onboarding/";
/// The ledger, in the data folder.
const LEDGER: &str = "update.json";
/// The app's binary in what an update replaces (`app`), with this system's
/// separators.
#[cfg(windows)]
pub(crate) fn binary(app: &Path) -> PathBuf {
    BINARY.split('/').fold(app.to_path_buf(), |path, part| path.join(part))
}

/// The folder a Linux release unpacks to, which an update replaces.
const INSTALL_DIR: &str = "halicarnassus";
/// The app's binary, inside what an update replaces.
const BINARY: &str = if cfg!(target_os = "macos") {
    "Contents/MacOS/halicarnassus"
} else if cfg!(windows) {
    "bin/halicarnassus.exe"
} else {
    "bin/halicarnassus"
};
/// macOS always has curl here; elsewhere it's wherever `PATH` has it.
const CURL: &str = if cfg!(target_os = "macos") { "/usr/bin/curl" } else { "curl" };

/// A release of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// "0.2.0", from the tag "v0.2.0".
    pub version: String,
    /// The release's page and its notes (Markdown).
    pub notes_url: String,
    pub notes: String,
    /// When it was published ("2026-11-24T10:00:00Z").
    pub published: String,
    /// Where its archive for this machine is (an API URL), if it has one:
    /// the macOS zip or the Linux tarball ([`asset_name`]).
    asset: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    /// The newer release is downloaded and staged next to this copy: it
    /// goes in when the app is idle, or on Install.
    Ready,
    /// Putting it in place of this copy.
    Applying,
    /// The newer release is in place of this copy; a restart runs it.
    Installed,
}

/// What `update-status` and `hal update` report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub supported: bool,
    pub channel: UpdateChannel,
    pub install: UpdateInstall,
    pub phase: Phase,
    /// The latest release, when it's newer than this copy.
    pub newer: Option<Release>,
    /// When it last asked (unix milliseconds).
    pub checked: Option<u64>,
    pub error: Option<String>,
}

#[derive(Default)]
struct Updates {
    phase: Phase,
    newer: Option<Release>,
    checked: Option<u64>,
    error: Option<String>,
    /// The version the toast was last sent for: once a run is enough.
    told: Option<(String, Offer)>,
    /// The user asked to install: restart as soon as the download is in,
    /// not when the app is idle.
    restart_now: bool,
    /// [`wait_until_idle`] is looking.
    waiting: bool,
    /// When [`start`] ran: how long the app has been quiet, before any input.
    started: Option<Instant>,
    /// Why this copy can't replace itself, when it can't ([`install_root`]).
    blocked: Option<String>,
}

impl Global for Updates {}

/// Whether this copy updates itself: a macOS, Linux or Windows release build, not
/// running from a source tree (or any copy, with the testing hook). Whether
/// its files can be replaced is [`install_root`]'s to say.
pub fn supported() -> bool {
    test_feed().is_some()
        || (cfg!(any(target_os = "macos", target_os = "linux", windows))
            && !RELEASE_VERSION.is_empty()
            && !manager::running_from_source())
}

pub(crate) fn test_feed() -> Option<String> {
    std::env::var("HAL_UPDATE_FEED").ok().filter(|f| !f.is_empty())
}

pub fn channel() -> UpdateChannel {
    settings::get(|s| s.update_channel.unwrap_or_default())
}

pub fn status(cx: &App) -> Status {
    let state = cx.try_global::<Updates>();
    Status {
        supported: supported(),
        channel: channel(),
        install: install_mode(),
        phase: state.map(|s| s.phase).unwrap_or_default(),
        newer: state.and_then(|s| s.newer.clone()),
        checked: state.and_then(|s| s.checked),
        error: state.and_then(|s| s.error.clone()),
    }
}

/// At startup: finish what the last update started (see [`guard_boot`]), then
/// look for updates now and then, while the channel says to.
pub fn start(cx: &mut App) {
    if !supported() {
        return;
    }
    cx.default_global::<Updates>().started = Some(Instant::now());
    cx.spawn(async move |cx| {
        let (ledger, blocked) =
            cx.background_spawn(async move { (Ledger::read(), install_root().err()) }).await;
        cx.update(|cx| {
            if let Some(why) = &blocked {
                log!("[updater] {why}");
            }
            change(cx, |u| u.blocked = blocked);
            after_boot(&ledger, cx);
        });
        if ledger.pending.is_none() {
            cx.background_spawn(async move { tidy() }).await;
            return;
        }
        // Started cleanly: a later launch mustn't take this one for a failed
        // start and go back. Nor when the user quits it before then.
        cx.update(|cx| {
            cx.on_app_quit(|_| async { confirm(false) }).detach();
        });
        cx.background_executor().timer(CONFIRM_AFTER).await;
        cx.background_spawn(async move { confirm(true) }).await;
    })
    .detach();
    let first = if test_feed().is_some() { Duration::from_secs(3) } else { FIRST_CHECK };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(first).await;
        loop {
            if channel() == UpdateChannel::Production {
                cx.update(check).await;
            }
            cx.background_executor().timer(CHECK_EVERY).await;
        }
    })
    .detach();
}

/// Ask for the latest release now. Done when the answer is in. A newer one
/// is downloaded at once when updates install automatically, else offered.
pub fn check(cx: &mut App) -> Task<()> {
    if !supported() || cx.default_global::<Updates>().phase != Phase::Idle {
        return Task::ready(());
    }
    change(cx, |u| u.phase = Phase::Checking);
    cx.spawn(async move |cx| {
        let (latest, skip) =
            cx.background_spawn(async move { (latest(), Ledger::read().skip) }).await;
        cx.update(|cx| {
            if let Err(err) = &latest {
                log!("[updater] couldn't check for updates: {err}");
            }
            // An install started while this asked: the state is its now.
            if cx.default_global::<Updates>().phase != Phase::Checking {
                return;
            }
            change(cx, |u| {
                u.phase = Phase::Idle;
                u.checked = Some(crate::log::now_ms());
                match latest {
                    Ok(latest) => {
                        u.newer = latest.filter(|r| is_newer(&r.version, VERSION));
                        u.error = None;
                    }
                    Err(err) => u.error = Some(err),
                }
            });
            let Some(newer) = cx.default_global::<Updates>().newer.clone() else { return };
            // One that failed to start here before waits for the user's say,
            // and a copy that can't be replaced doesn't download it at all.
            let automatic = install_mode() == UpdateInstall::Automatic
                && newer.asset.is_some()
                && skip.as_deref() != Some(newer.version.as_str())
                && cx.default_global::<Updates>().blocked.is_none();
            if automatic {
                download(newer, cx);
                return;
            }
            // Installing would only fail with the reason `hal update` gives.
            if cx.default_global::<Updates>().blocked.is_none() {
                offer(&newer, Offer::Out, cx);
            }
        })
    })
}

/// The toast offering `release`, once a run.
fn offer(release: &Release, offer: Offer, cx: &mut App) {
    let state = cx.default_global::<Updates>();
    let told = (release.version.clone(), offer);
    if state.told.as_ref() != Some(&told) {
        state.told = Some(told);
        tell(release, offer, cx);
    }
}

/// What the update toast says (one at a time: they share [`KEY`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Offer {
    /// A newer release is out; Install downloads it (`UpdateInstall::Ask`).
    Out,
    /// It's downloaded and goes in by itself when the app is idle; Install
    /// now doesn't wait (`UpdateInstall::Automatic`).
    Ready,
}

/// Install the newer release now: download it unless that's done, put it in
/// place of this copy and restart in place. Once it's in place, restart
/// (again).
pub fn install(cx: &mut App) -> Result<(), String> {
    install_inner(None, cx)
}

/// Like [`install`], but when the update is already in place
/// (`Phase::Installed`) waits for `reply_flushed` before restarting so a CLI
/// reply flushes first.
pub fn install_after(
    reply_flushed: futures::channel::oneshot::Receiver<()>,
    cx: &mut App,
) -> Result<(), String> {
    install_inner(Some(reply_flushed), cx)
}

fn install_inner(
    reply_flushed: Option<futures::channel::oneshot::Receiver<()>>,
    cx: &mut App,
) -> Result<(), String> {
    if !supported() {
        return Err("This copy was built from source: it doesn't update itself \
                    (`scripts/install.sh` installs a new build)."
            .to_owned());
    }
    let state = cx.default_global::<Updates>();
    match state.phase {
        Phase::Installed => return restart_into_update(reply_flushed, cx),
        Phase::Ready => {
            apply(cx);
            return Ok(());
        }
        Phase::Applying => return Err("The update is going in already.".to_owned()),
        // Downloading by itself: restart as soon as it's in.
        Phase::Downloading => {
            state.restart_now = true;
            return Ok(());
        }
        Phase::Idle | Phase::Checking => {}
    }
    let release = state.newer.clone().ok_or("There's no newer release to install.")?;
    if release.asset.is_none() {
        return Err(format!(
            "Release {} has no build for this device ({}).",
            release.version,
            asset_name()
        ));
    }
    install_path()?;
    if let Some(why) = &state.blocked {
        return Err(why.clone());
    }
    state.restart_now = true;
    download(release, cx);
    Ok(())
}

/// What an update replaces: this copy's app bundle on macOS, the folder its
/// `bin/` is in elsewhere. Only the path: [`verify_install`] looks at it.
fn install_path() -> Result<PathBuf, String> {
    if cfg!(target_os = "macos") {
        let app = crate::instance::app_path();
        if app.extension().is_none_or(|e| e != "app") {
            return Err(format!("{} isn't an app bundle: it can't be replaced.", app.display()));
        }
        return Ok(app);
    }
    let exe = crate::handoff::launched_from()?;
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{} isn't in a release's bin/ folder.", exe.display()))
}

/// That `root` holds this very release, as its download unpacks: the only
/// copy an update may replace, or tidy beside. Bundles are checked by their
/// path alone. Reads the disk.
fn verify_install(root: &Path) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        return Ok(());
    }
    let checked = if root.file_name().is_some_and(|n| n == INSTALL_DIR) {
        check_layout(root, VERSION)
    } else {
        Err(format!("it isn't a folder named {INSTALL_DIR}"))
    };
    checked.map_err(|why| {
        format!(
            "{} isn't a release install that can update itself ({why}): unpack a newer \
             release from https://github.com/{REPO}/releases over it.",
            root.display()
        )
    })
}

/// [`install_path`], once [`verify_install`] passes it. On a background thread.
fn install_root() -> Result<PathBuf, String> {
    let root = install_path()?;
    // Velopack's install (its `current` folder): Velopack replaces it.
    if windows_installed() {
        return Ok(root);
    }
    verify_install(&root)?;
    Ok(root)
}

/// Download `release` and stage it next to the app (`Phase::Ready`). Then
/// apply it at once if the user asked to install, else once the app is idle.
fn download(release: Release, cx: &mut App) {
    let Some(asset) = release.asset.clone() else {
        cx.default_global::<Updates>().restart_now = false;
        return;
    };
    let app = match install_path() {
        Ok(app) => app,
        Err(err) => {
            cx.default_global::<Updates>().restart_now = false;
            change(cx, |u| u.error = Some(err));
            return;
        }
    };
    change(cx, |u| {
        u.phase = Phase::Downloading;
        u.error = None;
    });
    notifications::withdraw(notifications::HAL, KEY, cx);
    let version = release.version.clone();
    cx.spawn(async move |cx| {
        let staged = cx.background_spawn(async move { stage(&asset, &version, &app) }).await;
        cx.update(|cx| match staged {
            Ok(()) => {
                log!("[updater] {} is ready to go in", release.version);
                change(cx, |u| u.phase = Phase::Ready);
                if cx.default_global::<Updates>().restart_now {
                    apply(cx);
                } else {
                    wait_until_idle(cx);
                }
            }
            Err(err) => {
                let asked = std::mem::take(&mut cx.default_global::<Updates>().restart_now);
                change(cx, |u| u.phase = Phase::Idle);
                if asked {
                    failed(&err, cx);
                } else {
                    // By itself: the next check tries again, About says why.
                    log!("[updater] couldn't download {}: {err}", release.version);
                    change(cx, |u| u.error = Some(err));
                }
            }
        })
    })
    .detach();
}

/// Put the staged release in place of this copy and restart in place.
fn apply(cx: &mut App) {
    let state = cx.default_global::<Updates>();
    let Some(release) = state.newer.clone().filter(|_| state.phase == Phase::Ready) else {
        return;
    };
    let Ok(app) = install_path() else { return };
    state.restart_now = false;
    // Putting it in place quits the app there: not while that ends anything.
    #[cfg(windows)]
    if let Some(why) = busy_refusal(cx) {
        failed(&why, cx);
        return;
    }
    change(cx, |u| u.phase = Phase::Applying);
    // Its "ready" toast: what it offered is happening.
    notifications::withdraw(notifications::HAL, KEY, cx);
    let version = release.version.clone();
    #[cfg(windows)]
    let app_for_restart = app.clone();
    cx.spawn(async move |cx| {
        let done = cx.background_spawn(async move { swap(&version, &app) }).await;
        cx.update(|cx| match done {
            #[cfg(not(windows))]
            Ok(()) => {
                log!("[updater] installed {}; restarting in place", release.version);
                change(cx, |u| u.phase = Phase::Installed);
                if let Err(err) = crate::handoff::restart(cx) {
                    failed(&format!("{} is installed, but {err}", release.version), cx);
                }
            }
            // The swap helper or Velopack's `Update.exe` puts it in place once
            // the app has quit; if the app can't quit now, it's as it was:
            // staged, waiting.
            #[cfg(windows)]
            Ok(()) => match restart_windows(&app_for_restart, cx) {
                // Velopack's: `Applying` until the app quits (`restart_windows`).
                Ok(()) if windows_installed() => {}
                Ok(()) => {
                    log!("[updater] {} goes in as the app quits", release.version);
                    change(cx, |u| u.phase = Phase::Installed);
                }
                // The pending note (a zip's) stays: the next launch of this
                // version sees it's for another one and clears it.
                Err(err) => {
                    change(cx, |u| u.phase = Phase::Ready);
                    failed(&err, cx);
                }
            },
            Err(err) => {
                change(cx, |u| u.phase = Phase::Idle);
                failed(&err, cx);
            }
        })
    })
    .detach();
}

/// Windows: why installing now would refuse (a turn running, a terminal
/// open), as the update says it.
#[cfg(windows)]
fn busy_refusal(cx: &App) -> Option<String> {
    let busy = crate::relaunch::busy(cx);
    (!busy.is_empty()).then(|| {
        format!(
            "Installing the update quits the app, which would end {}. Nothing was ended: \
             install it once they're done.",
            busy.join(", ")
        )
    })
}

/// The update is in place (Windows: staged, its helper ready): restart into
/// it. On Windows that's the swap helper or Velopack's `Update.exe`
/// ([`restart_windows`]), not a plain restart.
fn restart_into_update(
    reply_flushed: Option<futures::channel::oneshot::Receiver<()>>,
    cx: &mut App,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        drop(reply_flushed);
        restart_windows(&install_path()?, cx)
    }
    #[cfg(not(windows))]
    match reply_flushed {
        Some(ready) => crate::handoff::restart_after(ready, false, cx),
        None => crate::handoff::restart(cx),
    }
}

/// Windows: quit into the staged update. Velopack's install hands it to
/// `Update.exe`; a zip's has the swap helper put it in place.
#[cfg(windows)]
fn restart_windows(root: &Path, cx: &mut App) -> Result<(), String> {
    if !crate::update_velopack::installed() {
        return crate::update_swap::restart(root, cx);
    }
    if let Some(why) = busy_refusal(cx) {
        return Err(why);
    }
    // Until the app quits: nothing starts a second `Update.exe` (`wait_step`
    // and Install skip this phase).
    change(cx, |u| u.phase = Phase::Applying);
    cx.spawn(async move |cx| {
        match cx.background_spawn(async { crate::update_velopack::hand_over() }).await {
            Ok(()) => {
                log!("[updater] Velopack puts the update in as the app quits");
                // Long enough for a CLI reply to reach its socket.
                cx.background_executor().timer(Duration::from_millis(500)).await;
                cx.update(|cx| cx.quit());
            }
            // Idle, not Ready: the next check downloads it again if it's gone.
            Err(err) => cx.update(|cx| {
                change(cx, |u| u.phase = Phase::Idle);
                failed(&err, cx);
            }),
        }
    })
    .detach();
    Ok(())
}

/// With a release staged (or in place, when restarting didn't happen), apply
/// it at the first quiet moment, and say so in a toast that can do it now. A
/// bounded retry, while an update waits: it ends once the update is in, or
/// when the user turns automatic installs or updates off.
fn wait_until_idle(cx: &mut App) {
    if install_mode() == UpdateInstall::Automatic
        && channel() == UpdateChannel::Production
        && let Some(newer) = cx.default_global::<Updates>().newer.clone()
    {
        offer(&newer, Offer::Ready, cx);
    }
    let state = cx.default_global::<Updates>();
    if state.waiting {
        return;
    }
    state.waiting = true;
    cx.spawn(async move |cx| {
        while cx.update(wait_step) {
            cx.background_executor().timer(IDLE_POLL).await;
        }
        cx.update(|cx| cx.default_global::<Updates>().waiting = false);
    })
    .detach();
}

/// One look while an update waits for a quiet moment: whether to look again.
fn wait_step(cx: &mut App) -> bool {
    let phase = cx.default_global::<Updates>().phase;
    if !matches!(phase, Phase::Ready | Phase::Installed) {
        return false;
    }
    if channel() == UpdateChannel::Off {
        return false;
    }
    if install_mode() == UpdateInstall::Ask {
        // Downloaded, but the user says when now.
        if let Some(newer) = cx.default_global::<Updates>().newer.clone() {
            offer(&newer, Offer::Out, cx);
        }
        return false;
    }
    if !idle(cx) {
        return true;
    }
    if phase == Phase::Ready {
        apply(cx);
    } else if let Err(err) = restart_into_update(None, cx) {
        log!("[updater] couldn't restart into the update: {err}");
    }
    true
}

/// Whether restarting now interrupts nobody: the first-run welcome is up
/// (nothing runs yet), or nothing is asking the user anything and they
/// haven't clicked or typed for a while (a shorter while when the app isn't
/// in front). An ordinary modal left open (Settings) doesn't hold it up: the
/// restart closes it, which only a blocking one mustn't be.
fn idle(cx: &App) -> bool {
    use crate::{
        plugins::{quit, root, screen},
        processes::grants::PendingApprovals,
    };
    let blocking = root::blocking_modal(cx);
    if blocking.as_deref().is_some_and(|panel| panel.starts_with(ONBOARDING)) {
        return true;
    }
    let asking = blocking.is_some()
        || cx.try_global::<PendingApprovals>().is_some_and(|p| !p.0.is_empty())
        || quit::notice(cx).is_some();
    if asking {
        return false;
    }
    // Restarting there ends turns and terminals: only once there are none.
    #[cfg(windows)]
    if !crate::relaunch::busy(cx).is_empty() {
        return false;
    }
    let started = cx.try_global::<Updates>().and_then(|u| u.started);
    let Some(quiet) = screen::any_input_age(cx).or_else(|| started.map(|s| s.elapsed())) else {
        return false;
    };
    quiet >= if cx.active_window().is_some() { IDLE_IN_FRONT } else { IDLE_BEHIND }
}

pub fn install_mode() -> UpdateInstall {
    settings::get(|s| s.update_install.unwrap_or_default())
}

/// `set-update-install-mode`, `hal update install-mode`.
pub fn set_install_mode(mode: UpdateInstall, cx: &mut App) -> Result<(), String> {
    settings::update(|s| s.update_install = Some(mode))?;
    redraw(cx);
    let state = cx.default_global::<Updates>();
    match state.phase {
        // What was offered goes in by itself now (unless it failed here
        // before: `check` asks the ledger).
        Phase::Idle if mode == UpdateInstall::Automatic && state.newer.is_some() => {
            check(cx).detach();
        }
        Phase::Ready | Phase::Installed if mode == UpdateInstall::Automatic => {
            wait_until_idle(cx);
        }
        _ => {}
    }
    Ok(())
}

pub fn install_mode_name(mode: UpdateInstall) -> &'static str {
    match mode {
        UpdateInstall::Automatic => "automatic",
        UpdateInstall::Ask => "ask",
    }
}

pub fn parse_install_mode(name: &str) -> Result<UpdateInstall, String> {
    match name {
        "automatic" => Ok(UpdateInstall::Automatic),
        "ask" => Ok(UpdateInstall::Ask),
        other => Err(format!("No install mode {other:?}: automatic or ask.")),
    }
}

/// `set-update-channel`, `hal update channel`.
pub fn set_channel(channel: UpdateChannel, cx: &mut App) -> Result<(), String> {
    settings::update(|s| s.update_channel = Some(channel))?;
    if channel == UpdateChannel::Off {
        notifications::withdraw(notifications::HAL, KEY, cx);
    }
    redraw(cx);
    if channel == UpdateChannel::Production {
        match cx.default_global::<Updates>().phase {
            // Downloaded before updates were turned off: on with it.
            Phase::Ready | Phase::Installed => wait_until_idle(cx),
            _ => check(cx).detach(),
        }
    }
    Ok(())
}

/// What a plugin asked for (`check-for-updates`, `install-update`,
/// `set-update-channel`, `set-update-install-mode`), done once its call is
/// over.
#[derive(Clone, Copy, Debug)]
pub enum Request {
    Check,
    Install,
    Channel(UpdateChannel),
    InstallMode(UpdateInstall),
}

pub fn handle(request: Request, cx: &mut App) {
    let result = match request {
        Request::Check => {
            check(cx).detach();
            Ok(())
        }
        Request::Install => install(cx),
        Request::Channel(channel) => set_channel(channel, cx),
        Request::InstallMode(mode) => set_install_mode(mode, cx),
    };
    if let Err(err) = result {
        failed(&err, cx);
    }
}

pub fn channel_name(channel: UpdateChannel) -> &'static str {
    match channel {
        UpdateChannel::Production => "production",
        UpdateChannel::Off => "off",
    }
}

pub fn parse_channel(name: &str) -> Result<UpdateChannel, String> {
    match name {
        "production" => Ok(UpdateChannel::Production),
        "off" => Ok(UpdateChannel::Off),
        other => Err(format!("No update channel {other:?}: production or off.")),
    }
}

pub fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::Checking => "checking",
        Phase::Downloading => "downloading",
        Phase::Ready => "ready",
        Phase::Applying => "installing",
        Phase::Installed => "installed",
    }
}

/// `hal update`'s report.
pub fn describe(cx: &App) -> String {
    let status = status(cx);
    if !status.supported
        && !cfg!(any(target_os = "macos", target_os = "linux"))
        && !RELEASE_VERSION.is_empty()
    {
        return format!(
            "Halicarnassus {VERSION} doesn't update itself on this system: unpack a newer \
             release from https://github.com/{REPO}/releases over it."
        );
    }
    if !status.supported {
        return format!(
            "Halicarnassus {VERSION} wasn't built for a release: it doesn't update itself \
             (scripts/install.sh installs a new build)."
        );
    }
    let mut lines = vec![
        format!("version: {VERSION}"),
        format!("releases: https://github.com/{REPO}/releases"),
        format!("channel: {}", channel_name(status.channel)),
        format!("install: {}", install_mode_name(status.install)),
        format!("phase: {}", phase_name(status.phase)),
    ];
    lines.push(match &status.newer {
        Some(r) => format!("newer: {} ({}, {})", r.version, r.published, r.notes_url),
        None if status.checked.is_some() => "newer: none, up to date".to_owned(),
        None => "newer: not checked yet".to_owned(),
    });
    if let Some(why) = cx.try_global::<Updates>().and_then(|u| u.blocked.as_ref()) {
        lines.push(format!("can't install: {why}"));
    }
    if let Some(err) = &status.error {
        lines.push(format!("error: {err}"));
    }
    lines.join("\n")
}

/// The update toast was clicked (`action` none: its body, which opens the
/// release notes by itself).
pub fn activated(key: &str, action: Option<&str>, cx: &mut App) {
    if key != KEY {
        return;
    }
    match action {
        Some("install") => {
            if let Err(err) = install(cx) {
                failed(&err, cx);
            }
        }
        Some("notes") => {
            if let Some(release) = cx.default_global::<Updates>().newer.clone() {
                registry::open_link(&release.notes_url, cx);
            }
        }
        _ => {}
    }
}

/// Change the state, and draw plugins' views again if that changed anything.
fn change(cx: &mut App, f: impl FnOnce(&mut Updates)) {
    let before = status(cx);
    f(cx.default_global::<Updates>());
    if status(cx) != before {
        redraw(cx);
    }
}

/// Rare (a check every few hours): views read `update-status` as they draw.
fn redraw(cx: &mut App) {
    registry::bump_epoch(cx);
    cx.refresh_windows();
}

/// The update toast's title and body.
fn offer_text(version: &str, offer: Offer) -> (String, String) {
    match offer {
        Offer::Out => (
            format!("Halicarnassus {version} is out"),
            format!(
                "You have {VERSION}. Installing it restarts the app in place: conversations \
                 keep running."
            ),
        ),
        Offer::Ready => (
            format!("Halicarnassus {version} is ready"),
            format!(
                "It installs by itself once you've been away for {} minutes ({} with the app \
                 in the background), restarting in place: conversations keep running.",
                IDLE_IN_FRONT.as_secs() / 60,
                IDLE_BEHIND.as_secs() / 60
            ),
        ),
    }
}

fn tell(release: &Release, offer: Offer, cx: &mut App) {
    let action =
        |id: &str, label: &str| t::NotificationAction { id: id.into(), label: label.into() };
    let (title, body) = offer_text(&release.version, offer);
    let spec = t::NotificationSpec {
        key: KEY.into(),
        kind: "app.update".into(),
        level: t::NotificationLevel::Info,
        title,
        body: Some(body),
        open: Some(release.notes_url.clone()),
        actions: vec![action("install", "Install now"), action("notes", "Release notes")],
        sticky: true,
    };
    notifications::notify(
        notifications::next_id(),
        notifications::HAL,
        notifications::HAL,
        spec,
        cx,
    );
}

fn failed(err: &str, cx: &mut App) {
    log!("[updater] {err}");
    change(cx, |u| u.error = Some(err.to_owned()));
    let spec = t::NotificationSpec {
        key: KEY.into(),
        kind: "app.update".into(),
        level: t::NotificationLevel::Error,
        title: "Couldn't update Halicarnassus".into(),
        body: Some(err.to_owned()),
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    notifications::notify(
        notifications::next_id(),
        notifications::HAL,
        notifications::HAL,
        spec,
        cx,
    );
}

/// A toast about what the last update did, which needs nothing doing. Its own
/// key: an offer of the next release mustn't replace it.
fn announce(level: t::NotificationLevel, title: String, body: String, cx: &mut App) {
    let spec = t::NotificationSpec {
        key: RESULT_KEY.into(),
        kind: "app.update".into(),
        level,
        title,
        body: Some(body),
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    notifications::notify(
        notifications::next_id(),
        notifications::HAL,
        notifications::HAL,
        spec,
        cx,
    );
}

// ---- Starting after an update ------------------------------------------------

/// What the updater keeps across launches (`update.json` in the data folder).
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Ledger {
    /// An update in place that hasn't run for long enough to count yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    /// A version that failed to start here: it isn't installed by itself
    /// again (Install still does).
    #[serde(skip_serializing_if = "Option::is_none")]
    skip: Option<String>,
    /// The update the last launch took back, to tell the user about once.
    #[serde(skip_serializing_if = "Option::is_none")]
    rolled_back: Option<Pending>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    /// The version it replaced, and the one it put in.
    from: String,
    to: String,
    /// The app, and the replaced one kept beside it to go back to.
    app: PathBuf,
    previous: PathBuf,
    /// Launches of `to` so far (restarts in place of a running one aside).
    #[serde(default)]
    starts: u32,
    /// The "Updated" toast went up.
    #[serde(default)]
    announced: bool,
    /// Why it couldn't go in, when it didn't get as far as starting (Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

impl Ledger {
    fn path() -> PathBuf {
        crate::store::data_dir().join(LEDGER)
    }

    /// The ledger, or an empty one when there's none (or it doesn't read).
    fn read() -> Self {
        match std::fs::read(Self::path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                log!("[updater] {LEDGER} doesn't read, starting over: {err}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    fn write(&self) -> Result<(), String> {
        let path = Self::path();
        if *self == Self::default() {
            return match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    Err(format!("couldn't remove {}: {err}", path.display()))
                }
                _ => Ok(()),
            };
        }
        let json = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        crate::store::write_atomic(&path, &json)
            .map_err(|err| format!("couldn't write {}: {err}", path.display()))
    }
}

/// What to do at launch about a pending update (see [`guard_boot`]).
#[derive(Debug, PartialEq, Eq)]
enum Boot {
    /// Nothing pending for this version: carry on (and clear a stale entry).
    Clear,
    /// Carry on, counting this launch.
    Count,
    /// A restart in place of a build that was running: carry on.
    Carry,
    /// The last launch of this version didn't get far enough: go back.
    RollBack,
}

fn boot_decision(pending: Option<&Pending>, version: &str, restarted: bool) -> Boot {
    match pending {
        None => Boot::Carry,
        Some(p) if p.to != version => Boot::Clear,
        Some(p) if p.starts == 0 => Boot::Count,
        Some(_) if restarted => Boot::Carry,
        Some(_) => Boot::RollBack,
    }
}

/// At launch, once `main` holds the data folder (so this is the only copy
/// running on it) and before anything starts: if the last
/// update hasn't proved itself yet and this is its second fresh launch, the
/// first one died before [`CONFIRM_AFTER`]. Put the previous app back and
/// run that instead. Only returns when there's nothing to do (or going back
/// failed, which only the log hears about: the app starts as it is).
pub fn guard_boot() {
    if !supported() {
        return;
    }
    let mut ledger = Ledger::read();
    match boot_decision(ledger.pending.as_ref(), VERSION, crate::handoff::restarted()) {
        Boot::Carry => {}
        Boot::Clear => {
            ledger.pending = None;
            if let Err(err) = ledger.write() {
                log!("[updater] {err}");
            }
        }
        Boot::Count => {
            if let Some(p) = ledger.pending.as_mut() {
                p.starts += 1;
            }
            if let Err(err) = ledger.write() {
                log!("[updater] {err}");
            }
        }
        Boot::RollBack => {
            if let Some(pending) = ledger.pending.take()
                && let Err(err) = roll_back(ledger, pending)
            {
                log!("[updater] couldn't go back to the previous version: {err}");
            }
        }
    }
}

/// Put `pending.previous` back in place of the app and `exec` it. Returns
/// only on failure.
#[cfg(unix)]
fn roll_back(mut ledger: Ledger, pending: Pending) -> Result<(), String> {
    log!("[updater] {} didn't start last time: going back to {}", pending.to, pending.from);
    let exe = Path::new(BINARY);
    if !pending.previous.join(exe).is_file() {
        // Nothing to go back to: stop trying, and stay.
        ledger.write()?;
        return Err(format!("{} isn't there", pending.previous.display()));
    }
    let failed = sibling(&pending.app, "bad");
    clear(&failed);
    std::fs::rename(&pending.app, &failed)
        .map_err(|err| format!("couldn't move {} aside: {err}", pending.app.display()))?;
    if let Err(err) = std::fs::rename(&pending.previous, &pending.app) {
        if let Err(back) = std::fs::rename(&failed, &pending.app) {
            log!("[updater] couldn't put {} back: {back}", pending.app.display());
        }
        return Err(format!("couldn't put {} back: {err}", pending.previous.display()));
    }
    let app = pending.app.clone();
    ledger.skip = Some(pending.to.clone());
    ledger.rolled_back = Some(pending);
    ledger.write()?;
    let err = std::os::unix::process::CommandExt::exec(
        Command::new(app.join(exe)).args(std::env::args_os().skip(1)),
    );
    Err(format!("couldn't run {}: {err}", app.display()))
}

/// Windows: have the swap helper put `pending.previous` back once this has
/// exited, as an update goes in (`update_swap`), and exit. Returns only on
/// failure.
#[cfg(windows)]
fn roll_back(mut ledger: Ledger, pending: Pending) -> Result<(), String> {
    log!("[updater] {} didn't start last time: going back to {}", pending.to, pending.from);
    if !binary(&pending.previous).is_file() {
        // Nothing to go back to: stop trying, and stay.
        ledger.write()?;
        return Err(format!("{} isn't there", pending.previous.display()));
    }
    let (app, previous) = (pending.app.clone(), pending.previous.clone());
    // Noted first: once the helper runs, the next launch must know.
    let skip = ledger.skip.replace(pending.to.clone());
    ledger.rolled_back = Some(pending);
    ledger.write()?;
    let bad = sibling(&app, "bad");
    clear(&bad);
    if let Err(err) = crate::update_swap::start_helper(&app, &previous, &bad) {
        // As it was: still pending, so `tidy` keeps the previous build.
        ledger.pending = ledger.rolled_back.take();
        ledger.skip = skip;
        if let Err(write) = ledger.write() {
            log!("[updater] {write}");
        }
        return Err(err);
    }
    std::process::exit(0);
}

/// At startup, once the window is up: tidy what the last update left, and
/// say what it did.
fn after_boot(ledger: &Ledger, cx: &mut App) {
    #[cfg(windows)]
    if let Some(version) = crate::update_velopack::restarted_into() {
        announce(
            t::NotificationLevel::Info,
            format!("Updated to Halicarnassus {version}"),
            "Threads carry on from their transcripts.".to_owned(),
            cx,
        );
    }
    if let Some(back) = &ledger.rolled_back {
        let title = match &back.why {
            Some(_) => format!("Halicarnassus {} couldn't go in", back.to),
            None => format!("Halicarnassus {} didn't start", back.to),
        };
        let mut body = format!(
            "The app went back to {}. {} won't install by itself; Settings → About can still \
             install it.",
            back.from, back.to
        );
        if let Some(why) = &back.why {
            body = format!("{why}. {body}");
        }
        announce(t::NotificationLevel::Error, title, body, cx);
        cx.background_spawn(async move {
            let mut ledger = Ledger::read();
            ledger.rolled_back = None;
            if let Err(err) = ledger.write() {
                log!("[updater] {err}");
            }
        })
        .detach();
    }
    if let Some(p) = &ledger.pending
        && p.to == VERSION
        && !p.announced
    {
        announce(
            t::NotificationLevel::Info,
            format!("Updated to Halicarnassus {VERSION}"),
            format!("From {}. Conversations and terminals kept running.", p.from),
            cx,
        );
        cx.background_spawn(async move {
            let mut ledger = Ledger::read();
            if let Some(p) = ledger.pending.as_mut() {
                p.announced = true;
            }
            if let Err(err) = ledger.write() {
                log!("[updater] {err}");
            }
        })
        .detach();
    }
}

/// The update has run long enough, or was quit by the user: it's a good one.
/// Forget the old app (`remove`: now; else the next launch removes it, see
/// [`tidy`]).
fn confirm(remove: bool) {
    let mut ledger = Ledger::read();
    let Some(pending) = ledger.pending.take().filter(|p| p.to == VERSION) else { return };
    // Installed by hand after all, and it works.
    if ledger.skip.as_deref() == Some(VERSION) {
        ledger.skip = None;
    }
    if let Err(err) = ledger.write() {
        log!("[updater] {err}");
        return;
    }
    log!("[updater] {} works", pending.to);
    if remove {
        clear(&pending.previous);
    }
}

/// With no update pending, what an earlier one left beside the app: the app
/// it replaced, and one that failed to start. On a background thread.
fn tidy() {
    // Velopack tidies its own install.
    if windows_installed() {
        return;
    }
    let Ok(app) = install_root() else { return };
    for leftover in [sibling(&app, "old"), sibling(&app, "bad"), sibling(&app, "unpacking")] {
        clear(&leftover);
    }
    // Windows: the swap helper (`update_swap`), long gone by now.
    if cfg!(windows) {
        let helper = sibling(&app, "swap.exe");
        if let Err(err) = std::fs::remove_file(&helper)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log!("[updater] couldn't remove {}: {err}", helper.display());
        }
    }
}

/// `.<name>.<what>` next to `app` (`.Halicarnassus.app.new`,
/// `.halicarnassus.new`).
pub(crate) fn sibling(app: &Path, what: &str) -> PathBuf {
    let name = app.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    app.with_file_name(format!(".{name}.{what}"))
}

// ---- Releases ----------------------------------------------------------------

/// Whether `Setup.exe` installed this copy (Windows only).
fn windows_installed() -> bool {
    #[cfg(windows)]
    return crate::update_velopack::installed();
    #[cfg(not(windows))]
    false
}

/// The archive a release carries for this machine (`release.yml` names it).
fn asset_name() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    if cfg!(target_os = "macos") {
        format!("Halicarnassus-macos-{arch}.zip")
    } else if cfg!(windows) && windows_installed() {
        // Velopack's feed: the release has a build for this install.
        "releases.win.json".to_owned()
    } else if cfg!(windows) {
        format!("Halicarnassus-windows-{arch}.zip")
    } else {
        format!("Halicarnassus-linux-{arch}.tar.gz")
    }
}

/// A release as GitHub's API describes it.
#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    /// The API's URL for it: with `Accept: application/octet-stream`, it
    /// redirects to the file.
    url: String,
}

fn parse_release(json: &[u8]) -> Result<Release, String> {
    let release: GhRelease = serde_json::from_slice(json)
        .map_err(|err| format!("GitHub's answer didn't read as a release: {err}"))?;
    let name = asset_name();
    Ok(Release {
        version: release.tag_name.trim_start_matches('v').to_owned(),
        notes_url: release.html_url,
        notes: release.body.unwrap_or_default(),
        published: release.published_at.unwrap_or_default(),
        asset: release.assets.into_iter().find(|a| a.name == name).map(|a| a.url),
    })
}

/// Whether version `candidate` comes after `current` ("0.10.0" after "0.9.1").
/// Anything that isn't numbers and dots (after a "v", before a "-" or "+")
/// doesn't count as newer.
fn is_newer(candidate: &str, current: &str) -> bool {
    fn parts(version: &str) -> Option<[u64; 3]> {
        let core = version.trim().trim_start_matches('v').split(['-', '+']).next()?;
        let mut parts = [0; 3];
        let mut numbers = core.split('.');
        for part in &mut parts {
            if let Some(n) = numbers.next() {
                *part = n.parse().ok()?;
            }
        }
        numbers.next().is_none().then_some(parts)
    }
    matches!((parts(candidate), parts(current)), (Some(a), Some(b)) if a > b)
}

/// The repo's API URL, or the testing hook's feed.
fn feed() -> String {
    test_feed().unwrap_or_else(|| format!("https://api.github.com/repos/{REPO}"))
}

#[derive(Debug)]
enum FetchError {
    NotFound(String),
    Other(String),
}

impl FetchError {
    fn into_message(self) -> String {
        match self {
            Self::NotFound(msg) | Self::Other(msg) => msg,
        }
    }
}

/// The latest published release (not drafts or pre-releases); none when the
/// repo has none yet. On a background thread.
fn latest() -> Result<Option<Release>, String> {
    latest_from(&feed(), |url| get(url, "application/vnd.github+json", None))
}

fn latest_from(
    feed: &str,
    fetch: impl Fn(&str) -> Result<Vec<u8>, FetchError>,
) -> Result<Option<Release>, String> {
    let url = format!("{feed}/releases/latest");
    match fetch(&url) {
        Ok(json) => parse_release(&json).map(Some),
        // GitHub returns 404 both when the repo has no published release yet
        // and when the repo itself is gone: probing the repo tells them apart.
        Err(FetchError::NotFound(_)) => match fetch(feed) {
            Ok(_) => Ok(None),
            Err(FetchError::NotFound(_)) => Err(format!(
                "couldn't find release repository {REPO}: it may have moved or been removed"
            )),
            Err(err) => Err(err.into_message()),
        },
        Err(err) => Err(err.into_message()),
    }
}

/// GET `url`: its body, or written to `output`. Through curl, except on
/// Windows.
fn get(url: &str, accept: &str, output: Option<&Path>) -> Result<Vec<u8>, FetchError> {
    #[cfg(windows)]
    return ureq_get(url, accept, output);
    #[cfg(not(windows))]
    curl(url, accept, output)
}

/// GET `url` with `ureq`, as [`curl`] does: following redirects, with
/// GitHub's API headers and no authentication.
#[cfg(any(windows, test))]
fn ureq_get(url: &str, accept: &str, output: Option<&Path>) -> Result<Vec<u8>, FetchError> {
    use std::io::Read as _;
    use ureq::{
        Agent,
        config::Config,
        tls::{RootCerts, TlsConfig},
    };
    let agent = Agent::new_with_config(
        Config::builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(if output.is_some() { 900 } else { 30 })))
            .http_status_as_error(false)
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build(),
    );
    let failed = |why: String| FetchError::Other(format!("couldn't download {url}: {why}"));
    let mut resp = agent
        .get(url)
        .header("Accept", accept)
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", format!("Halicarnassus/{VERSION}"))
        .call()
        .map_err(|err| failed(err.to_string()))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Err(FetchError::NotFound(format!("couldn't download {url}: HTTP 404")));
    }
    if !(200..300).contains(&status) {
        return Err(failed(format!("HTTP {status}")));
    }
    let mut body = resp.body_mut().as_reader();
    let Some(path) = output else {
        let mut bytes = Vec::new();
        body.take(16 << 20).read_to_end(&mut bytes).map_err(|err| failed(err.to_string()))?;
        return Ok(bytes);
    };
    // A body cut off before its length is an error here, not a short file.
    let mut file = std::fs::File::create(path)
        .map_err(|err| failed(format!("couldn't write {}: {err}", path.display())))?;
    std::io::copy(&mut body, &mut file)
        .and_then(|_| file.sync_all())
        .map_err(|err| failed(err.to_string()))?;
    Ok(Vec::new())
}

/// GET `url` with curl: its body, or written to `output`.
fn curl(url: &str, accept: &str, output: Option<&Path>) -> Result<Vec<u8>, FetchError> {
    let quoted = |value: &str| -> Result<String, FetchError> {
        if value.contains(['"', '\\', '\n', '\r']) {
            return Err(FetchError::Other(format!("can't pass {value:?} to curl")));
        }
        Ok(format!("\"{value}\""))
    };
    let config = format!(
        "url = {}\nheader = {}\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\nuser-agent = {}\n",
        quoted(url)?,
        quoted(&format!("Accept: {accept}"))?,
        quoted(&format!("Halicarnassus/{VERSION}"))?,
    );
    let mut cmd = Command::new(CURL);
    cmd.args(["--silent", "--show-error", "--fail", "--location", "--max-time"])
        .arg(if output.is_some() { "900" } else { "30" })
        .args(["--config", "-"]);
    if let Some(path) = output {
        cmd.arg("--output").arg(path);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| FetchError::Other(couldnt_run("curl", &err)))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .map_err(|err| FetchError::Other(format!("couldn't talk to curl: {err}")))?;
    }
    let out =
        child.wait_with_output().map_err(|err| FetchError::Other(format!("curl failed: {err}")))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let msg = format!("couldn't download {url}: {why}");
        if out.status.code() == Some(22) && why.contains("404") {
            return Err(FetchError::NotFound(msg));
        }
        return Err(FetchError::Other(msg));
    }
    Ok(out.stdout)
}

/// Why `program` didn't start: most likely, it isn't installed.
fn couldnt_run(program: &str, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        format!("{program} isn't installed: updates need it")
    } else {
        format!("couldn't run {program}: {err}")
    }
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| couldnt_run(program, &err))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

// ---- Installing ----------------------------------------------------------------

/// Download the archive at `asset` (the macOS zip or the Linux tarball),
/// check it holds `version` of the app, and stage that next to what it
/// replaces at `app` (`.<name>.app.new`, `.halicarnassus.new`), for [`swap`].
/// One staged by an earlier run is kept. On a background thread.
fn stage(asset: &str, version: &str, app: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if crate::update_velopack::installed() {
        return crate::update_velopack::download(version);
    }
    verify_install(app)?;
    let incoming = sibling(app, "new");
    if check_build(&incoming, version).is_ok() {
        return Ok(());
    }
    let dir = crate::store::data_dir().join("updates");
    // What an earlier, interrupted try left.
    clear(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("couldn't make {}: {err}", dir.display()))?;
    let result = download_and_stage(asset, version, app, &dir);
    clear(&dir);
    result
}

/// Remove `path` if it's there. Tidying: a failure only goes to the log.
pub(crate) fn clear(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            log!("[updater] couldn't remove {}: {err}", path.display());
        }
        _ => {}
    }
}

const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
                          LaunchServices.framework/Support/lsregister";

fn download_and_stage(asset: &str, version: &str, app: &Path, dir: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return download_and_unpack(asset, version, app, dir);
    }
    let zip = dir.join("update.zip");
    curl(asset, "application/octet-stream", Some(&zip)).map_err(FetchError::into_message)?;
    let unpacked = dir.join("unpacked");
    run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), zip.as_os_str(), unpacked.as_os_str()])?;
    let new_app = find_app(&unpacked)?;
    check_bundle(&new_app, version)?;

    // Next to the app, so the swap is renames on one volume.
    let incoming = sibling(app, "new");
    clear(&incoming);
    // `ditto` keeps modification times: the prebuilt plugins must stay newer
    // than their sources, or the app would take them for out of date.
    run("/usr/bin/ditto", &[new_app.as_os_str(), incoming.as_os_str()])
        .map_err(|err| format!("couldn't copy the new app next to {}: {err}", app.display()))?;
    // Ours, not a browser's download, so it shouldn't have one; in case.
    let quarantine = ["-dr".as_ref(), "com.apple.quarantine".as_ref(), incoming.as_os_str()];
    if let Err(err) = run("/usr/bin/xattr", &quarantine) {
        log!("[updater] {err}");
    }
    Ok(())
}

/// Put the staged `version` in place of the bundle at `app`, keeping the
/// replaced one beside it (`.<name>.app.old`) until the new one has proved
/// itself (see [`guard_boot`]). On a background thread.
fn swap(version: &str, app: &Path) -> Result<(), String> {
    // Velopack's `Update.exe` puts it in, once the app quits.
    if windows_installed() {
        return Ok(());
    }
    let incoming = sibling(app, "new");
    check_build(&incoming, version)
        .map_err(|err| format!("the downloaded update isn't whole any more ({err})"))?;
    let outgoing = sibling(app, "old");
    clear(&outgoing);
    // Noted first: once the swap is done, the next launch must know to check.
    let mut ledger = Ledger::read();
    ledger.pending = Some(Pending {
        from: VERSION.to_owned(),
        to: version.to_owned(),
        app: app.to_path_buf(),
        previous: outgoing.clone(),
        starts: 0,
        announced: false,
        why: None,
    });
    ledger.write()?;
    let undo_note = |ledger: &mut Ledger| {
        ledger.pending = None;
        if let Err(err) = ledger.write() {
            log!("[updater] {err}");
        }
    };
    // Windows won't move a folder the app runs from: the swap helper does
    // it once the app has quit (`update_swap`).
    #[cfg(windows)]
    let swapped = crate::update_swap::helper(app).map(drop);
    #[cfg(not(windows))]
    let swapped = put_in_place(app, &incoming, &outgoing);
    if let Err(err) = swapped {
        undo_note(&mut ledger);
        return Err(err);
    }
    // Tell Launch Services (and so Spotlight) about the new build.
    if cfg!(target_os = "macos")
        && let Err(err) = run(LSREGISTER, &["-f".as_ref(), app.as_os_str()])
    {
        log!("[updater] {err}");
    }
    Ok(())
}

/// Move `app` to `outgoing` and `incoming` to `app`; on failure, as it was.
/// The caller clears `outgoing` first: this never removes anything.
#[cfg(any(not(windows), test))]
fn put_in_place(app: &Path, incoming: &Path, outgoing: &Path) -> Result<(), String> {
    put_in_place_with(app, incoming, outgoing, &|from, to| std::fs::rename(from, to))
}

/// A rename, or a stand-in for one in tests.
type Rename<'a> = dyn Fn(&Path, &Path) -> std::io::Result<()> + 'a;

fn put_in_place_with(
    app: &Path,
    incoming: &Path,
    outgoing: &Path,
    rename: &Rename<'_>,
) -> Result<(), String> {
    rename(app, outgoing).map_err(|err| format!("couldn't replace {}: {err}", app.display()))?;
    if let Err(err) = rename(incoming, app) {
        // Put the old one back: a missing app is worse than an old one.
        if let Err(back) = rename(outgoing, app) {
            log!("[updater] couldn't put the old app back at {}: {back}", app.display());
        }
        return Err(format!("couldn't put the new app at {}: {err}", app.display()));
    }
    Ok(())
}

/// Windows: [`put_in_place`], tried again for up to `retry_for` while the
/// app is still at `app` (a `hal` run from the install, or a virus scan of
/// the new files, holds a folder for a moment). If a failed try left `app`
/// missing, one more try puts `outgoing` back, and it stops: `outgoing` is
/// then the only copy of the old build. The caller clears `outgoing` once,
/// before.
#[cfg(windows)]
pub(crate) fn put_in_place_retrying(
    app: &Path,
    incoming: &Path,
    outgoing: &Path,
    retry_for: Duration,
) -> Result<(), String> {
    retrying_with(app, incoming, outgoing, retry_for, &|from, to| std::fs::rename(from, to))
}

#[cfg(any(windows, test))]
fn retrying_with(
    app: &Path,
    incoming: &Path,
    outgoing: &Path,
    retry_for: Duration,
    rename: &Rename<'_>,
) -> Result<(), String> {
    let deadline = Instant::now() + retry_for;
    loop {
        let Err(why) = put_in_place_with(app, incoming, outgoing, rename) else { return Ok(()) };
        if !app.exists() {
            return match rename(outgoing, app) {
                Ok(()) => Err(why),
                Err(err) => {
                    Err(format!("{why}; the old app is still at {} ({err})", outgoing.display()))
                }
            };
        }
        if Instant::now() >= deadline {
            return Err(why);
        }
        log!("[updater] {why}; trying again");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// An update didn't start, or couldn't go in (`why`): don't install it by
/// itself again, and say so at the next launch ([`after_boot`]). Nothing
/// pending, nothing to note.
#[cfg(windows)]
pub(crate) fn note_went_back(why: Option<String>) {
    let mut ledger = Ledger::read();
    let Some(mut pending) = ledger.pending.take() else { return };
    ledger.skip = Some(pending.to.clone());
    pending.why = why;
    ledger.rolled_back = Some(pending);
    if let Err(err) = ledger.write() {
        log!("[updater] {err}");
    }
}

/// The one `.app` in `dir`.
fn find_app(dir: &Path) -> Result<PathBuf, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|err| format!("couldn't read the download: {err}"))?;
    let mut apps = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "app"));
    match (apps.next(), apps.next()) {
        (Some(app), None) => Ok(app),
        _ => Err("the download doesn't hold exactly one app".to_owned()),
    }
}

/// Linux and Windows: download the tarball (zip) at `asset` into `dir` and
/// unpack it beside the install at `root` (so its modes and modification
/// times stay, and the swap is renames on one volume), then stage its
/// `halicarnassus/` as `.halicarnassus.new` once it checks out.
fn download_and_unpack(asset: &str, version: &str, root: &Path, dir: &Path) -> Result<(), String> {
    let archive = dir.join(if cfg!(windows) { "update.zip" } else { "update.tar.gz" });
    get(asset, "application/octet-stream", Some(&archive)).map_err(FetchError::into_message)?;
    let unpacking = sibling(root, "unpacking");
    clear(&unpacking);
    std::fs::create_dir(&unpacking).map_err(|err| {
        let parent = root.parent().unwrap_or(root);
        format!("can't write next to the install in {}: {err}", parent.display())
    })?;
    #[cfg(windows)]
    let unpacked =
        unzip(&archive, &unpacking).map_err(|why| format!("the download isn't whole: {why}"));
    #[cfg(not(windows))]
    let unpacked =
        run("tar", &["-xzf".as_ref(), archive.as_os_str(), "-C".as_ref(), unpacking.as_os_str()]);
    let result = unpacked.and_then(|()| {
        let new = unpacking.join(INSTALL_DIR);
        check_layout(&new, version).map_err(|why| format!("the download isn't whole: {why}"))?;
        let incoming = sibling(root, "new");
        clear(&incoming);
        std::fs::rename(&new, &incoming)
            .map_err(|err| format!("couldn't stage it at {}: {err}", incoming.display()))
    });
    clear(&unpacking);
    result
}

/// Unpack the zip at `archive` into `into`, keeping each file's modification
/// time (the prebuilt plugins must stay newer than their sources). Refuses
/// a path that would land outside `into`.
#[cfg(any(windows, test))]
fn unzip(archive: &Path, into: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|err| format!("it doesn't open: {err}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|err| format!("it isn't a zip: {err}"))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|err| format!("entry {i} doesn't read: {err}"))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(format!("{:?} would land outside the folder", entry.name()));
        };
        let path = into.join(name);
        let failed = |err: std::io::Error| format!("couldn't write {}: {err}", path.display());
        if entry.is_dir() {
            std::fs::create_dir_all(&path).map_err(failed)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut out = std::fs::File::create(&path).map_err(failed)?;
        std::io::copy(&mut entry, &mut out).map_err(failed)?;
        if let Some(time) = entry.last_modified().and_then(dos_time) {
            out.set_modified(time).map_err(failed)?;
        }
    }
    Ok(())
}

/// A zip entry's time, read as UTC: off by the zone it was made in, but the
/// same for every file, so which is newer stays right.
#[cfg(any(windows, test))]
fn dos_time(time: zip::DateTime) -> Option<std::time::SystemTime> {
    // Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's).
    let (y, m, d) = (i64::from(time.year()), i64::from(time.month()), i64::from(time.day()));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400
        + i64::from(time.hour()) * 3600
        + i64::from(time.minute()) * 60
        + i64::from(time.second());
    let secs = u64::try_from(secs).ok()?;
    Some(std::time::UNIX_EPOCH + Duration::from_secs(secs))
}

/// That `dir` holds a whole build of `version`: the bundle on macOS, the
/// release's folder elsewhere.
fn check_build(dir: &Path, version: &str) -> Result<(), String> {
    if cfg!(target_os = "macos") { check_bundle(dir, version) } else { check_layout(dir, version) }
}

/// That `root` is laid out as a Linux release's `halicarnassus/` folder
/// (`scripts/package-linux.sh`) of `version`.
fn check_layout(root: &Path, version: &str) -> Result<(), String> {
    for file in ["bin/halicarnassus", "bin/hal"] {
        let file = format!("{file}{}", std::env::consts::EXE_SUFFIX);
        if !root.join(&file).is_file() {
            return Err(format!("{file} is missing"));
        }
    }
    if !root.join("share/halicarnassus/plugins").is_dir() {
        return Err("share/halicarnassus/plugins is missing".to_owned());
    }
    let found = std::fs::read_to_string(root.join("VERSION"))
        .map_err(|err| format!("its VERSION doesn't read: {err}"))?;
    if found.trim() != version {
        return Err(format!("its VERSION says {:?}, not {version}", found.trim()));
    }
    Ok(())
}

/// That `app` is a whole bundle of `version`.
fn check_bundle(app: &Path, version: &str) -> Result<(), String> {
    for file in ["Contents/MacOS/halicarnassus", "Contents/MacOS/hal", "Contents/Info.plist"] {
        if !app.join(file).is_file() {
            return Err(format!("the download is missing {file}"));
        }
    }
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .map_err(|err| format!("couldn't run plutil: {err}"))?;
    let found = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if found != version {
        return Err(format!("the download is version {found:?}, not {version}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions_compare_by_number() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1", "0.9.9"));
        assert!(is_newer("0.1.1", "0.1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("next", "0.1.0"), "not a version");
        assert!(!is_newer("0.2.0.1", "0.1.0"), "too many parts");
        assert!(is_newer("0.2.0-rc1", "0.1.0"), "the part before - counts");
    }

    fn pending(to: &str, starts: u32) -> Pending {
        Pending {
            from: "0.1.0".into(),
            to: to.into(),
            app: "/Applications/Halicarnassus.app".into(),
            previous: "/Applications/.Halicarnassus.app.old".into(),
            starts,
            announced: false,
            why: None,
        }
    }

    #[test]
    fn a_second_fresh_launch_of_an_unproven_update_goes_back() {
        let decide = |p: Option<Pending>, restarted| boot_decision(p.as_ref(), "0.2.0", restarted);
        assert_eq!(decide(None, false), Boot::Carry, "nothing pending");
        assert_eq!(decide(Some(pending("0.3.0", 0)), false), Boot::Clear, "another version's");
        // The old build `exec`s the new one: its first start.
        assert_eq!(decide(Some(pending("0.2.0", 0)), true), Boot::Count);
        assert_eq!(decide(Some(pending("0.2.0", 0)), false), Boot::Count);
        // `hal restart` of a new build that was running: it started fine.
        assert_eq!(decide(Some(pending("0.2.0", 1)), true), Boot::Carry);
        // Launched again before it proved itself: the first start died.
        assert_eq!(decide(Some(pending("0.2.0", 1)), false), Boot::RollBack);
    }

    #[test]
    fn the_ledger_round_trips_and_reads_old_entries() {
        let ledger = Ledger {
            pending: Some(pending("0.2.0", 1)),
            skip: Some("0.1.5".into()),
            rolled_back: None,
        };
        let json = serde_json::to_vec(&ledger).unwrap();
        assert_eq!(serde_json::from_slice::<Ledger>(&json).unwrap(), ledger);
        // Fields a newer build adds default when an older one wrote it.
        let bare = br#"{"pending":{"from":"0.1.0","to":"0.2.0","app":"/a.app","previous":"/b"}}"#;
        let read: Ledger = serde_json::from_slice(bare).unwrap();
        assert_eq!(read.pending.map(|p| (p.starts, p.announced)), Some((0, false)));
        assert_eq!(serde_json::from_slice::<Ledger>(b"{}").unwrap(), Ledger::default());
    }

    #[test]
    fn staged_and_kept_apps_sit_hidden_beside_the_app() {
        let app = Path::new("/Applications/Halicarnassus.app");
        assert_eq!(sibling(app, "new"), Path::new("/Applications/.Halicarnassus.app.new"));
        assert_eq!(sibling(app, "old"), Path::new("/Applications/.Halicarnassus.app.old"));
    }

    #[test]
    fn a_linux_install_and_its_leftovers_sit_beside_each_other() {
        let root = Path::new("/home/me/.local/opt/halicarnassus");
        assert_eq!(sibling(root, "new"), Path::new("/home/me/.local/opt/.halicarnassus.new"));
        assert_eq!(sibling(root, "old"), Path::new("/home/me/.local/opt/.halicarnassus.old"));
        assert_eq!(
            sibling(root, "unpacking"),
            Path::new("/home/me/.local/opt/.halicarnassus.unpacking")
        );
    }

    #[test]
    fn the_asset_is_this_systems_archive() {
        let name = asset_name();
        if cfg!(target_os = "macos") {
            assert!(name.starts_with("Halicarnassus-macos-") && name.ends_with(".zip"), "{name}");
        } else if cfg!(windows) {
            assert_eq!(name, "Halicarnassus-windows-x86_64.zip", "release.yml's name");
        } else {
            assert!(
                name.starts_with("Halicarnassus-linux-") && name.ends_with(".tar.gz"),
                "{name}"
            );
        }
        assert!(!name.contains("aarch64"), "release.yml calls it arm64: {name}");
    }

    #[test]
    fn only_a_whole_release_folder_of_the_version_passes() {
        let dir = std::env::temp_dir()
            .join(format!("hal-updater-test-{}", std::process::id()))
            .join(INSTALL_DIR);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("share/halicarnassus/plugins")).unwrap();
        let exe = std::env::consts::EXE_SUFFIX;
        std::fs::write(dir.join(format!("bin/halicarnassus{exe}")), "").unwrap();
        let err = check_layout(&dir, "0.2.0").unwrap_err();
        assert!(err.contains(&format!("bin/hal{exe} ")), "hal missing: {err}");
        std::fs::write(dir.join(format!("bin/hal{exe}")), "").unwrap();
        assert!(check_layout(&dir, "0.2.0").unwrap_err().contains("VERSION"), "no VERSION");
        std::fs::write(dir.join("VERSION"), "0.1.0\n").unwrap();
        assert!(check_layout(&dir, "0.2.0").unwrap_err().contains("0.1.0"), "another version");
        std::fs::write(dir.join("VERSION"), "0.2.0\n").unwrap();
        assert_eq!(check_layout(&dir, "0.2.0"), Ok(()));
        std::fs::remove_dir_all(dir.join("share")).unwrap();
        assert!(check_layout(&dir, "0.2.0").unwrap_err().contains("plugins"));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_outside_a_release_folder_is_left_alone() {
        let err = verify_install(Path::new("/usr/local")).unwrap_err();
        assert!(err.contains("isn't a folder named halicarnassus"), "{err}");
        assert!(err.contains("/usr/local"), "{err}");
    }

    #[test]
    fn the_toast_says_when_the_update_goes_in() {
        let (title, body) = offer_text("0.2.0", Offer::Ready);
        assert_eq!(title, "Halicarnassus 0.2.0 is ready");
        assert!(body.contains("away for 10 minutes (2 with the app in the background)"), "{body}");
        let (title, body) = offer_text("0.2.0", Offer::Out);
        assert_eq!(title, "Halicarnassus 0.2.0 is out");
        assert!(body.starts_with(&format!("You have {VERSION}.")), "{body}");
    }

    #[test]
    fn install_modes_have_names() {
        for mode in [UpdateInstall::Automatic, UpdateInstall::Ask] {
            assert_eq!(parse_install_mode(install_mode_name(mode)), Ok(mode));
        }
        assert!(parse_install_mode("sometimes").is_err());
    }

    #[test]
    fn a_release_reads_from_githubs_json() {
        let json = format!(
            r#"{{"tag_name":"v0.2.0","html_url":"https://github.com/o/r/releases/tag/v0.2.0",
               "body":"Notes","published_at":"2026-11-24T10:00:00Z","draft":false,
               "assets":[{{"name":"other.zip","url":"https://api/1"}},
                         {{"name":"{}","url":"https://api/2"}}]}}"#,
            asset_name()
        );
        let release = parse_release(json.as_bytes()).unwrap();
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.notes, "Notes");
        assert_eq!(release.asset.as_deref(), Some("https://api/2"));
        let bare = parse_release(br#"{"tag_name":"v1","html_url":"u","body":null}"#).unwrap();
        assert_eq!((bare.notes.as_str(), bare.asset), ("", None));
        assert!(parse_release(b"{}").is_err());
    }

    #[test]
    fn latest_distinguishes_no_release_from_missing_repo() {
        let feed = "https://api.github.com/repos/hali-hq/halicarnassus";
        let release_json = br#"{"tag_name":"v0.2.0","html_url":"https://example.test/v0.2.0"}"#;

        // 200 on /releases/latest returns the release without probing the repo.
        let got = latest_from(feed, |url| {
            assert_eq!(url, format!("{feed}/releases/latest"));
            Ok(release_json.to_vec())
        })
        .unwrap();
        assert_eq!(got.map(|r| r.version), Some("0.2.0".to_owned()));

        // 404 on /releases/latest + 200 on repo means no release has been published yet.
        let none = latest_from(feed, |url| {
            if url.ends_with("/releases/latest") {
                Err(FetchError::NotFound("404".into()))
            } else {
                assert_eq!(url, feed);
                Ok(b"{}".to_vec())
            }
        });
        assert_eq!(none, Ok(None));

        // 404 on both means the repo moved or was removed (no auth prompt).
        let missing = latest_from(feed, |_| Err(FetchError::NotFound("404".into()))).unwrap_err();
        assert!(missing.contains(REPO), "{missing}");
        assert!(missing.contains("moved") || missing.contains("removed"), "{missing}");
        assert!(!missing.contains("gh auth"), "{missing}");
        assert!(!missing.contains("GH_TOKEN"), "{missing}");

        // Non-404 errors propagate directly without probing the repo.
        let err = latest_from(feed, |url| {
            assert_eq!(url, format!("{feed}/releases/latest"));
            Err(FetchError::Other("HTTP 500".into()))
        })
        .unwrap_err();
        assert_eq!(err, "HTTP 500");
    }

    #[test]
    fn curl_sends_no_auth_header_and_classifies_404() {
        use std::{
            io::{BufRead as _, BufReader, Write as _},
            net::TcpListener,
        };

        if Command::new(CURL).arg("--version").output().is_err() {
            return;
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // Serve 5 requests:
        // 1. /releases/latest -> 200 JSON
        // 2. /no-release/releases/latest -> 404, 3. /no-release -> 200
        // 4. /gone/releases/latest -> 404, 5. /gone -> 404
        let server = std::thread::spawn(move || {
            let mut seen_headers = Vec::new();
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    seen_headers.push(line.trim().to_ascii_lowercase());
                }

                let (status, body) = match path {
                    "/releases/latest" => (
                        "200 OK",
                        r#"{"tag_name":"v0.9.0","html_url":"https://example.test/v0.9.0"}"#,
                    ),
                    "/no-release" => ("200 OK", "{}"),
                    _ => ("404 Not Found", r#"{"message":"Not Found"}"#),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
            seen_headers
        });

        let fetch = |url: &str| curl(url, "application/vnd.github+json", None);
        let release = latest_from(&format!("http://{addr}"), fetch).unwrap().unwrap();
        assert_eq!(release.version, "0.9.0");
        assert_eq!(latest_from(&format!("http://{addr}/no-release"), fetch), Ok(None));
        let err = latest_from(&format!("http://{addr}/gone"), fetch).unwrap_err();
        assert!(err.contains(REPO), "{err}");

        let headers = server.join().unwrap();
        assert!(!headers.is_empty());
        assert!(
            headers.iter().all(|h| !h.starts_with("authorization:")),
            "unexpected Authorization header: {headers:?}"
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-updater-{name}-{}", std::process::id()));
        clear(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A zip of `files` (name, text, seconds past 10:00 on 2026-12-08), as
    /// `scripts/package-windows.sh` makes one.
    fn zip_of(path: &Path, files: &[(&str, &str, u8)]) {
        use zip::{DateTime, write::SimpleFileOptions};
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, text, second) in files {
            let time = DateTime::from_date_and_time(2026, 12, 8, 10, 0, *second).unwrap();
            zip.start_file(*name, SimpleFileOptions::default().last_modified_time(time)).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn a_zip_unpacks_with_its_files_times() {
        let dir = scratch("unzip");
        let archive = dir.join("update.zip");
        zip_of(
            &archive,
            &[
                ("halicarnassus/share/plugin/src/lib.rs", "source", 0),
                ("halicarnassus/share/plugin/plugin.wasm", "built", 2),
            ],
        );
        let into = dir.join("out");
        assert_eq!(unzip(&archive, &into), Ok(()));
        let root = into.join("halicarnassus/share/plugin");
        assert_eq!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap(), "source");
        let modified = |p: &str| std::fs::metadata(root.join(p)).unwrap().modified().unwrap();
        // The prebuilt plugin stays newer than its source.
        assert!(modified("plugin.wasm") > modified("src/lib.rs"));
        clear(&dir);
    }

    #[test]
    fn a_broken_or_escaping_zip_is_refused() {
        let dir = scratch("badzip");
        let archive = dir.join("update.zip");
        std::fs::write(&archive, b"PK\x03\x04 not really a zip").unwrap();
        assert!(unzip(&archive, &dir.join("out")).unwrap_err().contains("isn't a zip"));
        zip_of(&archive, &[("../escaped", "x", 0)]);
        let err = unzip(&archive, &dir.join("out")).unwrap_err();
        assert!(err.contains("outside"), "{err}");
        assert!(!dir.join("escaped").exists());
        // Cut off halfway: not a whole zip any more.
        zip_of(&archive, &[("halicarnassus/VERSION", "0.2.0", 0)]);
        let bytes = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();
        assert!(unzip(&archive, &dir.join("cut")).is_err());
        clear(&dir);
    }

    #[test]
    fn a_zip_time_reads_as_utc() {
        let time = zip::DateTime::from_date_and_time(2026, 12, 8, 12, 34, 56).unwrap();
        let secs = dos_time(time).unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(secs.as_secs(), 1_796_733_296);
        let leap = zip::DateTime::from_date_and_time(2024, 2, 29, 0, 0, 0).unwrap();
        let secs = dos_time(leap).unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(secs.as_secs(), 1_709_164_800);
    }

    #[test]
    fn a_swap_that_fails_halfway_leaves_the_app_as_it_was() {
        let dir = scratch("swap");
        let (app, new, old) = (dir.join("halicarnassus"), dir.join(".new"), dir.join(".old"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("VERSION"), "0.1.0").unwrap();
        // Nothing staged: the app stays where it is.
        assert!(put_in_place(&app, &new, &old).unwrap_err().contains("new app"));
        assert_eq!(std::fs::read_to_string(app.join("VERSION")).unwrap(), "0.1.0");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("VERSION"), "0.2.0").unwrap();
        assert_eq!(put_in_place(&app, &new, &old), Ok(()));
        assert_eq!(std::fs::read_to_string(app.join("VERSION")).unwrap(), "0.2.0");
        // And back, as the helper does when the new build doesn't start.
        assert_eq!(put_in_place(&app, &old, &new), Ok(()));
        assert_eq!(std::fs::read_to_string(app.join("VERSION")).unwrap(), "0.1.0");
        assert_eq!(std::fs::read_to_string(new.join("VERSION")).unwrap(), "0.2.0");
        clear(&dir);
    }

    #[test]
    fn ureq_downloads_whole_bodies_and_classifies_404() {
        use std::{
            io::{BufRead as _, BufReader, Write as _},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let reply = match path.as_str() {
                    "/whole" => "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_owned(),
                    // Says 100 bytes, sends 5, hangs up.
                    "/cut" => "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello".to_owned(),
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
                };
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let dir = scratch("ureq");
        let file = dir.join("download");
        let get = |path: &str| ureq_get(&format!("http://{addr}{path}"), "*/*", Some(&file));
        assert!(get("/whole").is_ok());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
        assert!(matches!(get("/cut"), Err(FetchError::Other(_))), "a cut-off body fails");
        assert!(matches!(get("/gone"), Err(FetchError::NotFound(_))));
        server.join().unwrap();
        clear(&dir);
    }

    #[test]
    fn a_swap_that_cant_put_the_old_app_back_keeps_it_aside() {
        use std::cell::Cell;
        let dir = scratch("keep");
        let (app, new, old) = (dir.join("halicarnassus"), dir.join(".new"), dir.join(".old"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("VERSION"), "0.1.0").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        // The first rename (app aside) works, every later one fails: the new
        // app can't go in, and the old one can't come back.
        let calls = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                std::fs::rename(from, to)
            } else {
                Err(std::io::Error::other("held"))
            }
        };
        let err = retrying_with(&app, &new, &old, Duration::from_secs(5), &rename).unwrap_err();
        assert!(err.contains("still at"), "{err}");
        // Kept, and not tried again: aside, then in, back, back once more.
        assert_eq!(std::fs::read_to_string(old.join("VERSION")).unwrap(), "0.1.0");
        assert_eq!(calls.get(), 4);
        clear(&dir);
    }

    #[test]
    fn a_held_install_is_tried_again_and_swaps() {
        use std::cell::Cell;
        let dir = scratch("held");
        let (app, new, old) = (dir.join("halicarnassus"), dir.join(".new"), dir.join(".old"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("VERSION"), "0.2.0").unwrap();
        // Held for the first two tries.
        let calls = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() <= 2 {
                Err(std::io::Error::other("held"))
            } else {
                std::fs::rename(from, to)
            }
        };
        assert_eq!(retrying_with(&app, &new, &old, Duration::from_secs(5), &rename), Ok(()));
        assert_eq!(std::fs::read_to_string(app.join("VERSION")).unwrap(), "0.2.0");
        assert!(old.is_dir());
        clear(&dir);
    }
}
