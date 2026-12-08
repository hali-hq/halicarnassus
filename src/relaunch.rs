//! Restarting on Windows, which has no `exec` and so can't restart in place
//! (`handoff`): start the app's binary again, then quit. Turns in progress
//! and terminals end with this process (they run in its kill-on-close jobs);
//! threads carry on from their transcripts, as after any quit. So a restart
//! that would end any says which first ([`busy`]): `hal restart` refuses
//! without `--force`, and the menu's Restart asks ([`confirm_and_restart`]).
//!
//! The new process waits for this one to exit ([`wait_for_previous`]) before
//! it takes the profile lock and the `hal` socket, so two copies never share
//! a profile.

use std::{
    ffi::OsString,
    os::windows::{io::FromRawHandle as _, process::CommandExt as _},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use futures::channel::oneshot;
use gpui::{App, PromptButton};

use crate::{app_state, processes};

/// Set on the new process: the pid it waits for. Read (and unset) once, first
/// thing at its start.
const ENV: &str = "HAL_RESTART_AFTER_PID";
/// How long the new process waits for the old one to quit before giving up.
const WAIT_FOR_PREVIOUS: Duration = Duration::from_secs(30);
/// A new process that has already exited this soon couldn't start (it
/// should be waiting for us): the old app then keeps running.
const START_CHECK: Duration = Duration::from_millis(500);

/// Guards against two overlapping restarts.
static RESTARTING: AtomicBool = AtomicBool::new(false);

/// What quitting would end: a line per running turn and per open terminal.
pub fn busy(cx: &App) -> Vec<String> {
    let mut out: Vec<String> = app_state::get(cx)
        .read(cx)
        .all_threads()
        .map(|t| t.read(cx))
        .filter(|t| t.is_running())
        .map(|t| match &t.title {
            Some(title) => format!("a turn in “{title}”"),
            None => format!("a turn in thread {}", t.id.get(..8).unwrap_or(&t.id)),
        })
        .collect();
    out.extend(
        processes::global()
            .list_all()
            .into_iter()
            .filter(|p| p.info.pty && p.info.running)
            .map(|p| format!("a terminal ({})", p.info.command.join(" "))),
    );
    out
}

fn refusal(busy: &[String]) -> String {
    format!(
        "On Windows, restarting quits the app, which would end:\n{}\nNothing was ended. Run \
         `hal restart --force` to restart anyway; the threads carry on from their transcripts.",
        bullets(busy)
    )
}

fn bullets(lines: &[String]) -> String {
    lines.iter().map(|l| format!("  - {l}\n")).collect()
}

/// Start the app again on whatever binary is at its path now, then quit.
/// Unless `force`, refuses while a turn runs or a terminal is open. `Err`
/// means nothing happened; a new process that dies at once is reported in a
/// dialog, and this app keeps running.
pub fn restart(force: bool, cx: &mut App) -> Result<(), String> {
    restart_into(&crate::handoff::launched_from()?, &[], force, cx)
}

/// Like [`restart`], but start `exe` with `args` (the updater's swap helper).
pub fn restart_into(
    exe: &Path,
    args: &[OsString],
    force: bool,
    cx: &mut App,
) -> Result<(), String> {
    if !force {
        let busy = busy(cx);
        if !busy.is_empty() {
            return Err(refusal(&busy));
        }
    }
    if !exe.is_file() {
        return Err(format!("There's no binary at {} (is a build still running?).", exe.display()));
    }
    if RESTARTING.swap(true, Ordering::AcqRel) {
        return Err("A restart is already in progress.".to_owned());
    }
    let mut child = match spawn(exe, args) {
        Ok(child) => child,
        Err(err) => {
            RESTARTING.store(false, Ordering::Release);
            return Err(format!("Couldn't start {}: {err}", exe.display()));
        }
    };
    log!("[restart] started {} (pid {}); quitting", exe.display(), child.id());
    // Long enough for a CLI reply to reach its socket, and for a binary that
    // can't run to have exited.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(START_CHECK).await;
        let failed = match child.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(format!("The new app exited at once ({status}).")),
            Err(err) => Some(format!("Couldn't check on the new app: {err}")),
        };
        cx.update(|cx| match failed {
            None => cx.quit(),
            Some(err) => {
                RESTARTING.store(false, Ordering::Release);
                log!("[restart] {err} Not quitting.");
                tell(&format!("{err} This app keeps running."), cx);
            }
        });
    })
    .detach();
    Ok(())
}

/// The menu's Restart: ask first when a turn runs or a terminal is open.
pub fn confirm_and_restart(cx: &mut App) {
    let busy = busy(cx);
    if busy.is_empty() {
        if let Err(err) = restart(false, cx) {
            log!("[restart] {err}");
            tell(&err, cx);
        }
        return;
    }
    log!("[restart] asking first: {}", busy.join(", "));
    let message = format!(
        "Restarting quits the app and opens it again. That ends:\n{}\nThe threads carry on \
         from their transcripts. Restart now?",
        bullets(&busy)
    );
    // Cancel first, so it's the default.
    let buttons = [PromptButton::cancel("Cancel"), PromptButton::new("Restart")];
    const RESTART: usize = 1;
    let Some(answer) = ask(gpui::PromptLevel::Warning, "Restart the app?", &message, &buttons, cx)
    else {
        return;
    };
    cx.spawn(async move |cx| {
        if answer.await != Ok(RESTART) {
            return;
        }
        cx.update(|cx| {
            if let Err(err) = restart(true, cx) {
                log!("[restart] {err}");
                tell(&err, cx);
            }
        });
    })
    .detach();
}

/// Say why a restart didn't happen, in a dialog.
fn tell(text: &str, cx: &mut App) {
    drop(ask(gpui::PromptLevel::Warning, "Couldn't restart", text, &[PromptButton::ok("OK")], cx));
}

/// Ask in the app's window; the answer is the index of the button pressed.
/// Headless, or with no window, there's nobody to ask: `None`.
fn ask(
    level: gpui::PromptLevel,
    title: &str,
    text: &str,
    buttons: &[PromptButton],
    cx: &mut App,
) -> Option<oneshot::Receiver<usize>> {
    if crate::headless() {
        return None;
    }
    let window = cx.windows().into_iter().next()?;
    let answer =
        window.update(cx, |_, window, cx| window.prompt(level, title, Some(text), buttons, cx));
    if let Err(err) = &answer {
        log!("[restart] couldn't ask: {err}");
    }
    answer.ok()
}

/// Start `exe` with `args` and wait [`START_CHECK`]: `Err` if it couldn't
/// start or has exited already. For the updater's swap helper, which has no
/// app around it.
pub fn start(exe: &Path, args: &[OsString]) -> Result<(), String> {
    let mut child =
        spawn(exe, args).map_err(|err| format!("couldn't start {}: {err}", exe.display()))?;
    std::thread::sleep(START_CHECK);
    match child.try_wait() {
        Ok(None) => Ok(()),
        Ok(Some(status)) => Err(format!("{} exited at once ({status})", exe.display())),
        Err(err) => Err(format!("couldn't check on {}: {err}", exe.display())),
    }
}

/// Start `exe` with `args`, and what this run was started with that a fresh
/// start keeps (headless), telling it to wait for us. In the folder it's in
/// (not ours, which an update may need to move). Outside any job this
/// process is in, where that's allowed: it must outlive us.
fn spawn(exe: &Path, args: &[OsString]) -> std::io::Result<Child> {
    use windows_sys::Win32::{
        Foundation::ERROR_ACCESS_DENIED,
        System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP},
    };
    let mut command = Command::new(exe);
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    // Not an explicit project folder: that would open a new thread again.
    command
        .args(std::env::args_os().skip(1).filter(|arg| arg == crate::HEADLESS_ARG))
        .args(args)
        .env(ENV, std::process::id().to_string())
        .stdin(Stdio::null());
    for hook in crate::handoff::ONE_SHOT_HOOKS {
        command.env_remove(hook);
    }
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
    match command.spawn() {
        // A job we were started in forbids leaving it; the new process
        // stays in it, which is no worse than how we were started.
        Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed()) => {
            command.creation_flags(CREATE_NEW_PROCESS_GROUP).spawn()
        }
        other => other,
    }
}

/// When this process was started by a restart: wait for the old one to exit.
/// `Err` if it hasn't within [`WAIT_FOR_PREVIOUS`]: this one must not start
/// on a profile the old one still holds. Call first thing in `main`, while
/// there's one thread (it unsets an environment variable).
pub fn wait_for_previous() -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    let Some(pid) = std::env::var_os(ENV) else {
        return Ok(());
    };
    // SAFETY: `main` calls this before starting any other thread.
    unsafe { std::env::remove_var(ENV) };
    let Some(pid) = pid.to_str().and_then(|p| p.parse::<u32>().ok()) else {
        return Err(format!("{ENV} isn't a process id: {}", pid.display()));
    };
    // SAFETY: plain FFI call with no pointers.
    let handle: HANDLE = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        // Gone already.
        return Ok(());
    }
    // SAFETY: `handle` is a fresh process handle we own; `OwnedHandle`
    // closes it once.
    let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) };
    let millis = u32::try_from(WAIT_FOR_PREVIOUS.as_millis()).unwrap_or(u32::MAX);
    let raw = std::os::windows::io::AsRawHandle::as_raw_handle(&handle);
    // SAFETY: `raw` stays valid while `handle` lives, past this call.
    match unsafe { WaitForSingleObject(raw, millis) } {
        WAIT_OBJECT_0 => {
            log!("[restart] the previous app (pid {pid}) has quit; starting");
            Ok(())
        }
        WAIT_TIMEOUT => Err(format!(
            "The app that restarted (pid {pid}) didn't quit within {} s, so this copy won't \
             start on the same data folder. Quit it, then open the app again.",
            WAIT_FOR_PREVIOUS.as_secs()
        )),
        _ => Err(format!(
            "Couldn't wait for the app that restarted (pid {pid}): {}",
            std::io::Error::last_os_error()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_lists_what_would_end_and_how_to_force() {
        let text = refusal(&["a turn in “Fix it”".to_owned(), "a terminal (pwsh)".to_owned()]);
        assert!(text.contains("  - a turn in “Fix it”\n  - a terminal (pwsh)\n"), "{text}");
        assert!(text.contains("hal restart --force"), "{text}");
    }
}
