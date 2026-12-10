//! Settings → About's data folder switch: Halicarnassus (a release) and
//! Halicarnassium (built from source) each keep their own data, and either
//! can use the other's instead, to carry on its threads.
//!
//! The choice is a file beside the folders (`locations::data_choice_path`),
//! read once at start, so switching relaunches the app for real: the live
//! sessions belong to the folder they started in, which rules out a restart
//! in place. Two copies never run on one folder: the one answering on its
//! socket has it. A switch to a folder in use is refused, and so is a launch
//! (`refuse_if_data_folder_in_use` in `main.rs`).

#[cfg(unix)]
use std::os::unix::{fs::MetadataExt as _, net::UnixStream, process::CommandExt as _};
use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gpui::{App, AppContext as _};

use crate::locations::{self, DataChoice, OTHER_APP_NAME};

#[cfg(windows)]
use uds_windows::UnixStream;

/// Whether a running app answers on `data_dir`'s socket: it has that folder.
pub fn in_use(data_dir: &Path) -> bool {
    UnixStream::connect(locations::socket_path(data_dir)).is_ok()
}

/// Which folder this copy uses: none while `HAL_DATA_DIR` sets it (a test
/// instance), which no switch overrides.
pub fn current() -> Option<DataChoice> {
    std::env::var_os("HAL_DATA_DIR").is_none().then(|| {
        if crate::store::data_dir() == DataChoice::Other.folder() {
            DataChoice::Other
        } else {
            DataChoice::Own
        }
    })
}

pub fn parse(name: &str) -> Result<DataChoice, String> {
    match name {
        "own" => Ok(DataChoice::Own),
        "other" => Ok(DataChoice::Other),
        other => Err(format!("No data folder {other:?}: own or other.")),
    }
}

pub fn name(choice: Option<DataChoice>) -> &'static str {
    match choice {
        Some(DataChoice::Own) => "own",
        Some(DataChoice::Other) => "other",
        None => "custom",
    }
}

/// Use `choice`'s folder from the next launch: check it's free and write
/// the choice down. Then `relaunch`. `Ok(false)`: it's the folder in use now.
pub fn choose(choice: DataChoice) -> Result<bool, String> {
    let Some(current) = current() else {
        return Err("HAL_DATA_DIR sets this copy's data folder; a switch can't.".to_owned());
    };
    if current == choice {
        return Ok(false);
    }
    let folder = choice.folder();
    if in_use(&folder) {
        return Err(format!(
            "{OTHER_APP_NAME} is using {}: quit it first, then switch.",
            folder.display()
        ));
    }
    let path = locations::data_choice_path();
    let written = match choice {
        DataChoice::Own => match std::fs::remove_file(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
        DataChoice::Other => std::fs::write(&path, format!("{OTHER_APP_NAME}\n")),
    };
    written.map_err(|err| format!("Couldn't save the choice in {}: {err}", path.display()))?;
    log!("[data-folder] from the next launch: {}", folder.display());
    Ok(true)
}

/// Quit, and open the app again once this process is gone: a helper waits
/// for it, in a process group of its own so it outlives us. A headless
/// server comes back with its own arguments (`--headless`, a project). One
/// run by systemd is restarted by systemd instead: quitting would stop the
/// service (`Restart=on-failure` ignores a clean exit) and take the helper
/// with it, its cgroup's. Its stop quits the way SIGTERM does, and its
/// start runs the unit's `ExecStart` again. A restart in place can't do
/// either: the live sessions belong to the folder they started in.
pub fn relaunch(cx: &mut App) {
    let headless = crate::headless();
    if !headless {
        relaunch_under(false, cx);
        return;
    }
    // Which unit runs it (a file read), and asking systemd: off this thread.
    cx.spawn(async move |cx| {
        let restarting =
            cx.background_spawn(async { systemd_unit().is_some_and(|u| restart_unit(&u)) }).await;
        if !restarting {
            cx.update(|cx| relaunch_under(true, cx));
        }
    })
    .detach();
}

/// Ask systemd to restart `unit` (the user's manager's, or the system's):
/// whether it took the request. `--no-block`: it queues the job and
/// returns, so it isn't waited for.
fn restart_unit((user, unit): &(bool, String)) -> bool {
    let mut systemctl = std::process::Command::new("systemctl");
    systemctl.args(user.then_some("--user")).args(["--no-block", "restart", unit]);
    match systemctl.stdin(std::process::Stdio::null()).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            log!("[data-folder] systemctl restart {unit}: {status}");
            false
        }
        Err(err) => {
            log!("[data-folder] couldn't run systemctl for {unit}: {err}");
            false
        }
    }
}

/// [`relaunch`] without systemd: a helper starts it again once it has quit.
fn relaunch_under(headless: bool, cx: &mut App) {
    match spawn_relaunch(&relaunch_args(headless, std::env::args_os().skip(1))) {
        Ok(()) => cx.quit(),
        Err(err) => log!("[data-folder] couldn't relaunch, so not quitting: {err}"),
    }
}

/// What a relaunch passes the new process: a headless server its own
/// arguments, so it comes back headless (and on its project); a windowed
/// app none, as when it's opened from the Dock.
fn relaunch_args(
    headless: bool,
    args: impl Iterator<Item = std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    if headless { args.collect() } else { Vec::new() }
}

/// The systemd unit running this process, if systemd started it
/// (`INVOCATION_ID`), and whether it's the user's manager's
/// (`/proc/self/cgroup`).
fn systemd_unit() -> Option<(bool, String)> {
    std::env::var_os("INVOCATION_ID")?;
    unit_of_cgroup(&std::fs::read_to_string("/proc/self/cgroup").ok()?)
}

/// [`systemd_unit`] from `/proc/self/cgroup`'s text: the `.service` the
/// (unified) cgroup path ends in, and whether it's under a user manager.
fn unit_of_cgroup(cgroup: &str) -> Option<(bool, String)> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let unit = path.rsplit('/').find(|s| s.ends_with(".service"))?;
    Some((path.contains("/user@"), unit.to_owned()))
}

#[cfg(windows)]
fn spawn_relaunch(_args: &[std::ffi::OsString]) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not supported on Windows yet"))
}

#[cfg(unix)]
fn spawn_relaunch(args: &[std::ffi::OsString]) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let app = crate::instance::app_path();
    let pid = std::process::id().to_string();
    let open = if app.extension().is_some_and(|e| e == "app") {
        r#"if [ "$#" -eq 0 ]; then exec /usr/bin/open "$app"; else exec /usr/bin/open "$app" --args "$@"; fi"#
    } else {
        r#"exec "$app" "$@""#
    };
    let script =
        format!(r#"app="$1"; shift; while kill -0 "$0" 2>/dev/null; do sleep 0.2; done; {open}"#);
    Command::new("/bin/sh")
        .args(["-c", &script, &pid])
        .arg(app)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// A native confirmation, outside plugin control. Cancel is the default.
pub fn confirm_reset(cx: &mut App) {
    let Some(window) = cx.active_window() else { return };
    let dir = crate::store::data_dir();
    let message = format!(
        "Everything in {} will be permanently erased, including conversations, attachments, settings, and custom plugins. Browser data for this profile will also be cleared. Running turns and terminals will stop. The app will reopen at first-time setup.",
        dir.display()
    );
    let Ok(answer) = window.update(cx, |_, window, cx| {
        window.prompt(
            gpui::PromptLevel::Critical,
            "Reset all app data?",
            Some(&message),
            &[gpui::PromptButton::cancel("Cancel"), gpui::PromptButton::new("Erase and Relaunch")],
            cx,
        )
    }) else {
        return;
    };
    cx.spawn(async move |cx| {
        if answer.await != Ok(1) {
            return;
        }
        let result = cx.background_executor().spawn(async move { prepare_reset(&dir) }).await;
        cx.update(|cx| match result {
            Ok(()) => cx.quit(),
            Err(err) => {
                log!("[data-folder] reset refused: {err:#}");
                if let Err(err) = window.update(cx, |_, window, cx| {
                    drop(window.prompt(
                        gpui::PromptLevel::Warning,
                        "Could not reset app data",
                        Some(&format!("{err:#}")),
                        &["OK"],
                        cx,
                    ));
                }) {
                    log!("[data-folder] could not show reset error: {err}");
                }
            }
        });
    })
    .detach();
}

pub const RESET_ARG: &str = "--finish-profile-reset";

/// Bind a single relaunch to the exact folder the dialog named. A normal
/// launch ignores the token, including after a failed relaunch.
fn prepare_reset(dir: &Path) -> anyhow::Result<()> {
    validate_reset_dir(dir)?;
    let token = uuid::Uuid::new_v4();
    let marker = dir.join(format!(".reset-{token}"));
    use std::io::Write as _;
    let id = profile_id(&metadata(dir)?);
    std::fs::File::create_new(&marker)
        .and_then(|mut file| file.write_all(id.as_bytes()))
        .with_context(|| format!("Writing {}", marker.display()))?;
    if let Err(err) = spawn_relaunch(&[RESET_ARG.into(), token.to_string().into()]) {
        std::fs::remove_file(&marker).with_context(|| format!("Removing {}", marker.display()))?;
        return Err(err.into());
    }
    Ok(())
}

fn validate_reset_dir(dir: &Path) -> anyhow::Result<()> {
    let own = |path: &Path| {
        path.symlink_metadata().with_context(|| format!("Reading {}", path.display()))
    };
    anyhow::ensure!(
        own(dir)?.is_dir() && own(&dir.join(crate::store::database::NAME))?.is_file(),
        "Expected an app data directory with its own conversation database."
    );
    if !managed_profile(dir) {
        let id = profile_id(&metadata(dir)?);
        anyhow::ensure!(
            std::fs::read_to_string(dir.join(DEDICATED)).is_ok_and(|saved| saved == id),
            "This custom folder wasn't created as an empty app profile. For reset testing, start with an empty data folder."
        );
    }
    Ok(())
}

const DEDICATED: &str = ".hal-profile";

fn managed_profile(dir: &Path) -> bool {
    dir == DataChoice::Own.folder() || dir == DataChoice::Other.folder()
}

#[cfg(unix)]
fn profile_id(meta: &std::fs::Metadata) -> String {
    format!("{}:{}", meta.dev(), meta.ino())
}

#[cfg(windows)]
fn profile_id(meta: &std::fs::Metadata) -> String {
    use std::os::windows::fs::MetadataExt as _;
    meta.creation_time().to_string()
}

/// What's locked for the folder on Windows, which can't lock a folder.
const PROFILE_LOCK: &str = "profile.lock";

/// What's locked for the folder: the folder itself, or on Windows a file in
/// it ([`PROFILE_LOCK`]).
fn open_lock(dir: &Path) -> std::io::Result<std::fs::File> {
    if cfg!(windows) {
        // Writable: Windows locks only what's open for reading or writing.
        std::fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(PROFILE_LOCK))
    } else {
        std::fs::File::open(dir)
    }
}

/// `path`'s metadata, through symlinks, saying which path failed.
fn metadata(path: &Path) -> anyhow::Result<std::fs::Metadata> {
    path.metadata().with_context(|| format!("Reading {}", path.display()))
}

const LOCK_RETRY_TIMEOUT: Duration = Duration::from_millis(500);
const LOCK_RETRY_BACKOFF: Duration = Duration::from_millis(5);

/// Lock the profile directory exclusively, retrying transient `WouldBlock` for
/// a bounded window after an in-place `exec` (e.g. XNU finishing close-on-exec
/// descriptor teardown or a just-forked child not yet exec'd).
pub fn lock_profile(dir: &Path) -> anyhow::Result<std::fs::File> {
    lock_profile_with_retry(dir, LOCK_RETRY_TIMEOUT)
}

/// Lock the directory itself, before either a new database or socket exists.
/// Mark an empty custom profile so a later reset can distinguish it from
/// an arbitrary existing directory supplied via HAL_DATA_DIR.
///
/// Retries only on `TryLockError::WouldBlock` up to `retry_timeout` to ride out
/// transient `WouldBlock` after an in-place `exec` (e.g. XNU finishing
/// close-on-exec descriptor teardown or a just-forked child not yet exec'd).
fn lock_profile_with_retry(dir: &Path, retry_timeout: Duration) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(dir).with_context(|| format!("Creating {}", dir.display()))?;
    let started = Instant::now();
    let deadline = started + retry_timeout;
    let mut attempts: u32 = 0;
    let file = loop {
        attempts += 1;
        let file = open_lock(dir).with_context(|| format!("Opening {}", dir.display()))?;
        match file.try_lock() {
            Ok(()) => break file,
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(std::fs::TryLockError::WouldBlock)
                        .with_context(|| format!("Could not lock {}", dir.display()));
                }
                std::thread::sleep(remaining.min(LOCK_RETRY_BACKOFF));
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(err).with_context(|| format!("Could not lock {}", dir.display()));
            }
        }
    };
    if attempts > 1 {
        log!(
            "[data-folder] profile lock acquired on retry after {} ms ({attempts} attempts)",
            started.elapsed().as_millis()
        );
    }
    let current = metadata(dir)?;
    #[cfg(unix)]
    {
        let opened = file.metadata().with_context(|| format!("Reading {}", dir.display()))?;
        anyhow::ensure!(
            (current.dev(), current.ino()) == (opened.dev(), opened.ino()),
            "Another launch replaced the data folder."
        );
    }
    // Empty but for the lock (Windows makes it before this).
    if !managed_profile(dir)
        && dir
            .read_dir()
            .with_context(|| format!("Reading {}", dir.display()))?
            .flatten()
            .all(|entry| entry.file_name() == PROFILE_LOCK)
    {
        let marker = dir.join(DEDICATED);
        std::fs::write(&marker, profile_id(&current))
            .with_context(|| format!("Writing {}", marker.display()))?;
    }
    Ok(file)
}

/// Called only at cold launch, with exclusive access and before opening the
/// store. Detach the whole old profile at once, including legacy imports.
pub fn finish_reset(dir: &Path, token: &str) -> anyhow::Result<std::fs::File> {
    validate_reset_dir(dir)?;
    let token = confirmed_token(dir, token)?;
    crate::live::stop_leftovers();
    #[cfg(target_os = "macos")]
    crate::ui::webview::clear_profile_data()?;
    if std::env::var_os("HAL_SUPPORT_DIR").is_none() && std::env::var_os("HAL_DATA_DIR").is_none() {
        let logs = crate::log::disk_path();
        for path in [logs.with_file_name("panic.log"), logs] {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                other => other.with_context(|| format!("Removing {}", path.display()))?,
            }
        }
    }
    replace_profile(dir, token)
}

fn confirmed_token(dir: &Path, token: &str) -> anyhow::Result<uuid::Uuid> {
    let token = uuid::Uuid::parse_str(token)?;
    let marker = dir.join(format!(".reset-{token}"));
    anyhow::ensure!(
        marker.symlink_metadata().is_ok_and(|m| m.is_file())
            && std::fs::read_to_string(&marker)
                .with_context(|| format!("Reading {}", marker.display()))?
                == profile_id(&metadata(dir)?),
        "This profile has no matching reset confirmation."
    );
    Ok(token)
}

fn replace_profile(dir: &Path, token: uuid::Uuid) -> anyhow::Result<std::fs::File> {
    let old = dir.with_file_name(format!(".erased-profile-{token}"));
    let taken = old.try_exists().with_context(|| format!("Checking {}", old.display()))?;
    anyhow::ensure!(!taken, "Reset folder {} already exists.", old.display());
    std::fs::rename(dir, &old).context("Moving the old profile aside")?;
    // Even if another launch acquires the new folder first, the retired
    // profile is ours alone. Never delete from the active path.
    let lock = lock_profile(dir);
    std::fs::remove_dir_all(&old).with_context(|| {
        format!("The profile was reset, but some retired data remains in {}", old.display())
    })?;
    lock
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn a_headless_relaunch_keeps_its_arguments() {
        let args = || ["--headless", "/srv/app"].map(std::ffi::OsString::from).into_iter();
        assert_eq!(relaunch_args(true, args()), ["--headless", "/srv/app"]);
        assert!(relaunch_args(false, args()).is_empty(), "a window opens as from the Dock");
    }

    #[test]
    fn the_systemd_unit_comes_from_the_unified_cgroup() {
        let user =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/halicarnassus.service\n";
        assert_eq!(unit_of_cgroup(user), Some((true, "halicarnassus.service".into())));
        let system = "12:pids:/x\n0::/system.slice/hal.service\n";
        assert_eq!(unit_of_cgroup(system), Some((false, "hal.service".into())));
        // Run from a login shell, not a service: none.
        assert_eq!(unit_of_cgroup("0::/user.slice/user-1000.slice/session-3.scope\n"), None);
    }

    #[test]
    fn reset_replaces_only_the_confirmed_dedicated_profile() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("profile");
        let lock = lock_profile(&dir).unwrap();
        assert!(lock_profile(&dir).is_err());
        fs::write(dir.join(crate::store::database::NAME), "old").unwrap();
        validate_reset_dir(&dir).unwrap();
        let sibling = root.join("project");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("keep"), "source").unwrap();
        symlink(&sibling, dir.join("project-link")).unwrap();
        let token = uuid::Uuid::new_v4();
        let marker = format!(".reset-{token}");
        assert!(confirmed_token(&dir, &token.to_string()).is_err());
        fs::write(dir.join(&marker), profile_id(&dir.metadata().unwrap())).unwrap();
        fs::copy(dir.join(&marker), sibling.join(&marker)).unwrap();
        assert!(confirmed_token(&sibling, &token.to_string()).is_err());
        let confirmed = confirmed_token(&dir, &token.to_string()).unwrap();
        let new_lock = replace_profile(&dir, confirmed).unwrap();
        assert!(confirmed_token(&dir, &token.to_string()).is_err());
        assert!(lock_profile(&dir).is_err());
        assert!(!dir.join(crate::store::database::NAME).exists());
        assert!(sibling.join("keep").exists());
        drop((new_lock, lock));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_mixed_use_custom_directory_cannot_be_erased() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("work.txt"), "user file").unwrap();
        let _lock = lock_profile(&dir).unwrap();
        fs::write(dir.join(crate::store::database::NAME), "db").unwrap();
        assert!(validate_reset_dir(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_profile_zero_timeout_fails_immediately_when_contended() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let held = lock_profile(&dir).unwrap();
        let started = Instant::now();
        let err = lock_profile_with_retry(&dir, Duration::ZERO).unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            matches!(
                err.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ),
            "expected WouldBlock, got {err:#}"
        );
        // Well short of the retry window a plain `lock_profile` waits out.
        assert!(elapsed < LOCK_RETRY_TIMEOUT / 2, "expected immediate failure, took {elapsed:?}");
        drop(held);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_profile_retry_succeeds_after_transient_contention() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let held = lock_profile(&dir).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(held);
        });
        // A window far longer than the 20 ms the lock is held, even when the
        // releasing thread runs late.
        let acquired = lock_profile_with_retry(&dir, Duration::from_secs(10)).unwrap();
        releaser.join().unwrap();
        drop(acquired);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_profile_retry_fails_when_contended_past_deadline() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let held = lock_profile(&dir).unwrap();
        let started = Instant::now();
        let err = lock_profile_with_retry(&dir, Duration::from_millis(30)).unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            matches!(
                err.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ),
            "expected WouldBlock, got {err:#}"
        );
        assert!(
            elapsed >= Duration::from_millis(30),
            "expected retry to wait until deadline, took {elapsed:?}"
        );
        drop(held);
        fs::remove_dir_all(dir).unwrap();
    }
}
