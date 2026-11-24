//! Updates from GitHub releases.
//!
//! A release build (made by `.github/workflows/release.yml` from a `v*` tag,
//! see `build.rs`) looks for a newer release of `HAL_RELEASE_REPO` soon after
//! it starts and every few hours, unless the user turned that off
//! (`settings::UpdateChannel::Off`). A newer one gets a toast; Install
//! downloads its zip, puts the app in it in place of this one and restarts in
//! place (`handoff::restart`), so conversations and terminals keep running.
//!
//! A copy built from a source tree never updates itself: that's what
//! `scripts/install.sh` is for.
//!
//! The repo is private, so requests carry the user's GitHub token: `GH_TOKEN`
//! or `GITHUB_TOKEN`, else what `gh auth token` says. Requests go through
//! `curl` (always on macOS), with the token on its stdin, not its command line.
//! A download through our own client isn't quarantined, so the ad-hoc signed
//! build runs without Gatekeeper asking.
//!
//! Testing hook: `HAL_UPDATE_FEED=http://127.0.0.1:<port>` turns updates on in
//! any build and asks `<feed>/releases/latest` (GitHub's JSON) instead, with
//! no token, a few seconds after start.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use gpui::{App, AppContext as _, Global, Task};
use serde::Deserialize;

use crate::{
    instance::VERSION,
    plugins::{manager, notifications, registry, runtime::t},
    settings::{self, UpdateChannel},
};

/// The repo whose releases this build follows.
const REPO: &str = env!("HAL_RELEASE_REPO");
/// The tag this copy was built from, without its "v"; empty when it wasn't
/// built for a release.
const RELEASE_VERSION: &str = env!("HAL_RELEASE_VERSION");
/// The key of the update toast.
const KEY: &str = "hal.update";
/// How long after starting to look first: not while the app is still busy
/// starting, or restarting after an update.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(4 * 60 * 60);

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
    /// Where its zip for this Mac is (an API URL), if it has one.
    asset: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    /// The newer release is in place of this copy; a restart runs it.
    Installed,
}

/// What `update-status` and `hal update` report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub supported: bool,
    pub channel: UpdateChannel,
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
    told: Option<String>,
}

impl Global for Updates {}

/// Whether this copy updates itself: a release build, not running from a
/// source tree (or any copy, with the testing hook).
pub fn supported() -> bool {
    test_feed().is_some() || (!RELEASE_VERSION.is_empty() && !manager::running_from_source())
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
        phase: state.map(|s| s.phase).unwrap_or_default(),
        newer: state.and_then(|s| s.newer.clone()),
        checked: state.and_then(|s| s.checked),
        error: state.and_then(|s| s.error.clone()),
    }
}

/// At startup: look for updates now and then, while the channel says to.
pub fn start(cx: &mut App) {
    if !supported() {
        return;
    }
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

/// Ask for the latest release now. Done when the answer is in.
pub fn check(cx: &mut App) -> Task<()> {
    if !supported() || cx.default_global::<Updates>().phase != Phase::Idle {
        return Task::ready(());
    }
    change(cx, |u| u.phase = Phase::Checking);
    cx.spawn(async move |cx| {
        let latest = cx.background_spawn(async move { latest() }).await;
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
            let state = cx.default_global::<Updates>();
            if let Some(newer) = state.newer.clone()
                && state.told.as_ref() != Some(&newer.version)
            {
                state.told = Some(newer.version.clone());
                tell(&newer, cx);
            }
        })
    })
}

/// Install the newer release: download it, put it in place of this copy and
/// restart in place. Once it's in place, restart (again).
pub fn install(cx: &mut App) -> Result<(), String> {
    if !supported() {
        return Err("This copy was built from source: it doesn't update itself \
                    (`scripts/install.sh` installs a new build)."
            .to_owned());
    }
    let state = cx.default_global::<Updates>();
    match state.phase {
        Phase::Installed => return crate::handoff::restart(cx),
        Phase::Downloading => return Err("The update is downloading already.".to_owned()),
        Phase::Idle | Phase::Checking => {}
    }
    let release = state.newer.clone().ok_or("There's no newer release to install.")?;
    let asset = release.asset.clone().ok_or_else(|| {
        format!("Release {} has no build for this Mac ({}).", release.version, asset_name())
    })?;
    let app = crate::instance::app_path();
    if app.extension().is_none_or(|e| e != "app") {
        return Err(format!("{} isn't an app bundle: it can't be replaced.", app.display()));
    }
    change(cx, |u| {
        u.phase = Phase::Downloading;
        u.error = None;
    });
    notifications::withdraw(notifications::HAL, KEY, cx);
    let version = release.version.clone();
    cx.spawn(async move |cx| {
        let done = cx.background_spawn(async move { put_in_place(&asset, &version, &app) }).await;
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
    Ok(())
}

/// `set-update-channel`, `hal update channel`.
pub fn set_channel(channel: UpdateChannel, cx: &mut App) -> Result<(), String> {
    settings::update(|s| s.update_channel = Some(channel))?;
    if channel == UpdateChannel::Off {
        notifications::withdraw(notifications::HAL, KEY, cx);
    }
    redraw(cx);
    if channel == UpdateChannel::Production {
        check(cx).detach();
    }
    Ok(())
}

/// What a plugin asked for (`check-for-updates`, `install-update`,
/// `set-update-channel`), done once its call is over.
#[derive(Clone, Copy, Debug)]
pub enum Request {
    Check,
    Install,
    Channel(UpdateChannel),
}

pub fn handle(request: Request, cx: &mut App) {
    let result = match request {
        Request::Check => {
            check(cx).detach();
            Ok(())
        }
        Request::Install => install(cx),
        Request::Channel(channel) => set_channel(channel, cx),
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
        Phase::Installed => "installed",
    }
}

/// `hal update`'s report.
pub fn describe(cx: &App) -> String {
    let status = status(cx);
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
        format!("phase: {}", phase_name(status.phase)),
    ];
    lines.push(match &status.newer {
        Some(r) => format!("newer: {} ({}, {})", r.version, r.published, r.notes_url),
        None if status.checked.is_some() => "newer: none, up to date".to_owned(),
        None => "newer: not checked yet".to_owned(),
    });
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

fn tell(release: &Release, cx: &mut App) {
    let action =
        |id: &str, label: &str| t::NotificationAction { id: id.into(), label: label.into() };
    let spec = t::NotificationSpec {
        key: KEY.into(),
        kind: "app.update".into(),
        level: t::NotificationLevel::Info,
        title: format!("Halicarnassus {} is out", release.version),
        body: Some(format!(
            "You have {VERSION}. Installing it restarts the app in place: conversations keep running."
        )),
        open: Some(release.notes_url.clone()),
        actions: vec![action("install", "Install"), action("notes", "Release notes")],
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

// ---- Releases ----------------------------------------------------------------

/// The zip a release carries for this Mac (`release.yml` names it).
fn asset_name() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    format!("Halicarnassus-macos-{arch}.zip")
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
    /// redirects to the file (and takes a token, unlike the browser's URL).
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

/// The token to ask GitHub with (none for the testing hook's feed). It may
/// run `gh`: not on the main thread.
fn token() -> Option<String> {
    if test_feed().is_some() { None } else { github_token() }
}

/// The latest published release (not drafts or pre-releases); none when the
/// repo has none yet. On a background thread.
fn latest() -> Result<Option<Release>, String> {
    let token = token();
    let url = format!("{}/releases/latest", feed());
    match curl(&url, "application/vnd.github+json", token.as_deref(), None) {
        Ok(json) => parse_release(&json).map(Some),
        // GitHub says 404 both for "no release yet" and for a private repo
        // the token can't see: the repo itself tells them apart.
        Err(err) if err.contains("404") => {
            match curl(&feed(), "application/vnd.github+json", token.as_deref(), None) {
                Ok(_) => Ok(None),
                Err(err) if err.contains("404") => Err(format!(
                    "this Mac can't see {REPO}: sign in with `gh auth login` (or set GH_TOKEN) \
                     as someone who can read it"
                )),
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

fn github_token() -> Option<String> {
    let from_env = ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|t| !t.trim().is_empty()));
    if from_env.is_some() {
        return from_env;
    }
    let out = Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !token.is_empty()).then_some(token)
}

/// GET `url` with curl: its body, or written to `output`. The headers go on
/// curl's stdin (`--config -`), so the token isn't on its command line.
fn curl(
    url: &str,
    accept: &str,
    token: Option<&str>,
    output: Option<&Path>,
) -> Result<Vec<u8>, String> {
    let quoted = |value: &str| -> Result<String, String> {
        if value.contains(['"', '\\', '\n', '\r']) {
            return Err(format!("can't pass {value:?} to curl"));
        }
        Ok(format!("\"{value}\""))
    };
    let mut config = format!(
        "url = {}\nheader = {}\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\nuser-agent = {}\n",
        quoted(url)?,
        quoted(&format!("Accept: {accept}"))?,
        quoted(&format!("Halicarnassus/{VERSION}"))?,
    );
    if let Some(token) = token {
        // curl drops it when the download redirects to another host.
        let header = quoted(&format!("Authorization: Bearer {token}"))?;
        config = format!("{config}header = {header}\n");
    }
    let mut cmd = Command::new("/usr/bin/curl");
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
        .map_err(|err| format!("couldn't run curl: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .map_err(|err| format!("couldn't talk to curl: {err}"))?;
    }
    let out = child.wait_with_output().map_err(|err| format!("curl failed: {err}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("couldn't download {url}: {why}"));
    }
    Ok(out.stdout)
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("couldn't run {program}: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

// ---- Installing ----------------------------------------------------------------

/// Download the zip at `asset`, check it holds `version` of the app, and put
/// that in place of the bundle at `app`. On a background thread.
fn put_in_place(asset: &str, version: &str, app: &Path) -> Result<(), String> {
    let dir = crate::store::data_dir().join("updates");
    // What an earlier, interrupted try left.
    clear(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("couldn't make {}: {err}", dir.display()))?;
    let result = download_and_swap(asset, version, app, &dir);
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

fn download_and_swap(asset: &str, version: &str, app: &Path, dir: &Path) -> Result<(), String> {
    let token = token();
    let zip = dir.join("update.zip");
    curl(asset, "application/octet-stream", token.as_deref(), Some(&zip))?;
    let unpacked = dir.join("unpacked");
    run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), zip.as_os_str(), unpacked.as_os_str()])?;
    let new_app = find_app(&unpacked)?;
    check_bundle(&new_app, version)?;

    // Next to the app, so the last steps are renames on one volume.
    let parent = app.parent().ok_or("the app has no folder")?;
    let name = app.file_name().ok_or("the app has no name")?.to_string_lossy();
    let incoming = parent.join(format!(".{name}.new"));
    let outgoing = parent.join(format!(".{name}.old"));
    clear(&incoming);
    clear(&outgoing);
    // `ditto` keeps modification times: the prebuilt plugins must stay newer
    // than their sources, or the app would take them for out of date.
    run("/usr/bin/ditto", &[new_app.as_os_str(), incoming.as_os_str()])
        .map_err(|err| format!("couldn't copy the new app next to {}: {err}", app.display()))?;
    // Ours, not a browser's download, so it shouldn't have one; in case.
    let quarantine = ["-dr".as_ref(), "com.apple.quarantine".as_ref(), incoming.as_os_str()];
    if let Err(err) = run("/usr/bin/xattr", &quarantine) {
        log!("[updater] {err}");
    }
    if let Err(err) = std::fs::rename(app, &outgoing) {
        clear(&incoming);
        return Err(format!("couldn't replace {}: {err}", app.display()));
    }
    if let Err(err) = std::fs::rename(&incoming, app) {
        // Put the old one back: a missing app is worse than an old one.
        if let Err(back) = std::fs::rename(&outgoing, app) {
            log!("[updater] couldn't put the old app back at {}: {back}", app.display());
        }
        clear(&incoming);
        return Err(format!("couldn't put the new app at {}: {err}", app.display()));
    }
    clear(&outgoing);
    // Tell Launch Services (and so Spotlight) about the new build.
    if let Err(err) = run(LSREGISTER, &["-f".as_ref(), app.as_os_str()]) {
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
}
