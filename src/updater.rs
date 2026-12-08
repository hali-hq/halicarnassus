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
//! Requests go through `curl` (always on macOS) without authentication, since
//! the releases repository is public. A download through our own client isn't
//! quarantined, so the ad-hoc signed build runs without Gatekeeper asking.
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
const REPO: &str = env!("HAL_RELEASE_REPO");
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
/// The folder a Linux release unpacks to, which an update replaces.
const INSTALL_DIR: &str = "halicarnassus";
/// The app's binary, inside what an update replaces.
const BINARY: &str =
    if cfg!(target_os = "macos") { "Contents/MacOS/halicarnassus" } else { "bin/halicarnassus" };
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

/// Whether this copy updates itself: a macOS or Linux release build, not
/// running from a source tree (or any copy, with the testing hook). Whether
/// its files can be replaced is [`install_root`]'s to say.
pub fn supported() -> bool {
    test_feed().is_some()
        || (cfg!(any(target_os = "macos", target_os = "linux"))
            && !RELEASE_VERSION.is_empty()
            && !manager::running_from_source())
}

fn test_feed() -> Option<String> {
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
        Phase::Installed => {
            return match reply_flushed {
                Some(ready) => crate::handoff::restart_after(ready, false, cx),
                None => crate::handoff::restart(cx),
            };
        }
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
    change(cx, |u| u.phase = Phase::Applying);
    // Its "ready" toast: what it offered is happening.
    notifications::withdraw(notifications::HAL, KEY, cx);
    let version = release.version.clone();
    cx.spawn(async move |cx| {
        let done = cx.background_spawn(async move { swap(&version, &app) }).await;
        cx.update(|cx| match done {
            Ok(()) => {
                log!("[updater] installed {}; restarting in place", release.version);
                change(cx, |u| u.phase = Phase::Installed);
                if let Err(err) = crate::handoff::restart(cx) {
                    failed(&format!("{} is installed, but {err}", release.version), cx);
                }
            }
            Err(err) => {
                change(cx, |u| u.phase = Phase::Idle);
                failed(&err, cx);
            }
        })
    })
    .detach();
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
    } else if let Err(err) = crate::handoff::restart(cx) {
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
    #[cfg(unix)]
    let err = std::os::unix::process::CommandExt::exec(
        Command::new(app.join(exe)).args(std::env::args_os().skip(1)),
    );
    #[cfg(windows)]
    let err = crate::processes::sys::unsupported();
    Err(format!("couldn't run {}: {err}", app.display()))
}

/// At startup, once the window is up: tidy what the last update left, and
/// say what it did.
fn after_boot(ledger: &Ledger, cx: &mut App) {
    if let Some(back) = &ledger.rolled_back {
        announce(
            t::NotificationLevel::Error,
            format!("Halicarnassus {} didn't start", back.to),
            format!(
                "The app went back to {}. {} won't install by itself; Settings → About can \
                 still install it.",
                back.from, back.to
            ),
            cx,
        );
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
    let Ok(app) = install_root() else { return };
    for leftover in [sibling(&app, "old"), sibling(&app, "bad"), sibling(&app, "unpacking")] {
        clear(&leftover);
    }
}

/// `.<name>.<what>` next to `app` (`.Halicarnassus.app.new`,
/// `.halicarnassus.new`).
fn sibling(app: &Path, what: &str) -> PathBuf {
    let name = app.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    app.with_file_name(format!(".{name}.{what}"))
}

// ---- Releases ----------------------------------------------------------------

/// The archive a release carries for this machine (`release.yml` names it).
fn asset_name() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    if cfg!(target_os = "macos") {
        format!("Halicarnassus-macos-{arch}.zip")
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
    latest_from(&feed(), |url| curl(url, "application/vnd.github+json", None))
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
fn clear(path: &Path) {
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
    });
    ledger.write()?;
    let undo_note = |ledger: &mut Ledger| {
        ledger.pending = None;
        if let Err(err) = ledger.write() {
            log!("[updater] {err}");
        }
    };
    if let Err(err) = std::fs::rename(app, &outgoing) {
        undo_note(&mut ledger);
        return Err(format!("couldn't replace {}: {err}", app.display()));
    }
    if let Err(err) = std::fs::rename(&incoming, app) {
        // Put the old one back: a missing app is worse than an old one.
        if let Err(back) = std::fs::rename(&outgoing, app) {
            log!("[updater] couldn't put the old app back at {}: {back}", app.display());
        }
        undo_note(&mut ledger);
        return Err(format!("couldn't put the new app at {}: {err}", app.display()));
    }
    // Tell Launch Services (and so Spotlight) about the new build.
    if cfg!(target_os = "macos")
        && let Err(err) = run(LSREGISTER, &["-f".as_ref(), app.as_os_str()])
    {
        log!("[updater] {err}");
    }
    Ok(())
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

/// Linux: download the tarball at `asset` into `dir` and unpack it beside
/// the install at `root` (so its modes and modification times stay, and the
/// swap is renames on one volume), then stage its `halicarnassus/` as
/// `.halicarnassus.new` once it checks out.
fn download_and_unpack(asset: &str, version: &str, root: &Path, dir: &Path) -> Result<(), String> {
    let tarball = dir.join("update.tar.gz");
    curl(asset, "application/octet-stream", Some(&tarball)).map_err(FetchError::into_message)?;
    let unpacking = sibling(root, "unpacking");
    clear(&unpacking);
    std::fs::create_dir(&unpacking).map_err(|err| {
        let parent = root.parent().unwrap_or(root);
        format!("can't write next to the install in {}: {err}", parent.display())
    })?;
    let result =
        run("tar", &["-xzf".as_ref(), tarball.as_os_str(), "-C".as_ref(), unpacking.as_os_str()])
            .and_then(|()| {
                let new = unpacking.join(INSTALL_DIR);
                check_layout(&new, version)
                    .map_err(|why| format!("the download isn't whole: {why}"))?;
                let incoming = sibling(root, "new");
                clear(&incoming);
                std::fs::rename(&new, &incoming)
                    .map_err(|err| format!("couldn't stage it at {}: {err}", incoming.display()))
            });
    clear(&unpacking);
    result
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
        if !root.join(file).is_file() {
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
        std::fs::write(dir.join("bin/halicarnassus"), "").unwrap();
        assert!(check_layout(&dir, "0.2.0").unwrap_err().contains("bin/hal "), "hal missing");
        std::fs::write(dir.join("bin/hal"), "").unwrap();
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
}
