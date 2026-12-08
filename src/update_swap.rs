//! Windows: putting an update in place, or taking one back
//! (`updater::guard_boot`). Windows won't move a folder a running program is
//! in, so the app can't swap its own install as it does on Linux. A copy of
//! its binary beside the install (`.halicarnassus.swap.exe`, the helper),
//! started as the app quits, waits for it to exit (`relaunch`), swaps the
//! folders, starts the result and exits. If the swap fails, the install is
//! as it was and starts again; if the new build doesn't start, the old one
//! goes back and starts. Either way the update is noted as one that didn't
//! go in ([`updater::note_went_back`]), which the app says at its next start.
//! If nothing starts, a message box says what's where.
//!
//! "Doesn't start" here means it couldn't be run or exited at once. A new
//! build that dies later, before it has proved itself, is `guard_boot`'s to
//! catch at the next launch, which comes back here to put the old one back.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::App;

use crate::{
    relaunch,
    updater::{self, sibling},
};

/// What makes the app the helper: `<ARG> <root> <incoming> <outgoing>`.
const ARG: &str = "--swap-install";
/// How long the helper keeps trying to swap folders something holds.
const SWAP_FOR: Duration = Duration::from_secs(10);

/// Copy this binary beside `root` as the helper, and its path. On a
/// background thread.
pub fn helper(root: &Path) -> Result<PathBuf, String> {
    let exe = crate::handoff::launched_from()?;
    let helper = sibling(root, "swap.exe");
    std::fs::copy(&exe, &helper)
        .map_err(|err| format!("couldn't copy the app to {}: {err}", helper.display()))?;
    Ok(helper)
}

/// The helper's arguments, for [`run_if_helper`].
fn args(root: &Path, incoming: &Path, outgoing: &Path) -> Vec<OsString> {
    vec![ARG.into(), root.into(), incoming.into(), outgoing.into()]
}

/// Put the update staged beside `root` in place: start the helper (copied by
/// [`helper`]) and quit, through `relaunch`, which refuses while a turn or
/// a terminal runs.
pub fn restart(root: &Path, cx: &mut App) -> Result<(), String> {
    let args = args(root, &sibling(root, "new"), &sibling(root, "old"));
    relaunch::restart_into(&sibling(root, "swap.exe"), &args, false, cx)
}

/// Copy the helper and start it to swap `incoming` in for `root` (`root`
/// going to `outgoing`) once this process has exited. Before the app is up.
pub fn start_helper(root: &Path, incoming: &Path, outgoing: &Path) -> Result<(), String> {
    relaunch::start(&helper(root)?, &args(root, incoming, outgoing))
}

/// When this process is the helper: do its job, and the exit code. `main`
/// calls it once the app it replaces has exited, before anything else.
pub fn run_if_helper() -> Option<i32> {
    let mut args = std::env::args_os().skip_while(|arg| arg != ARG).skip(1);
    let (root, incoming, outgoing) = (args.next()?, args.next()?, args.next()?);
    let (root, incoming, outgoing) = (Path::new(&root), Path::new(&incoming), Path::new(&outgoing));
    let exe = updater::binary(root);
    updater::clear(outgoing);
    let problem = match updater::put_in_place_retrying(root, incoming, outgoing, SWAP_FOR) {
        Err(why) => {
            log!("[updater] couldn't put {} in place: {why}", incoming.display());
            updater::note_went_back(Some(format!("It couldn't go in: {why}")));
            why
        }
        Ok(()) => match relaunch::start(&exe, &[]) {
            Ok(()) => {
                log!("[updater] {} is in place and started", root.display());
                return Some(0);
            }
            // Back the way it came: the old build to `root`, the new one to
            // where it was staged.
            Err(why) => {
                log!("[updater] the new build didn't start ({why}): putting the old one back");
                updater::note_went_back(None);
                match updater::put_in_place_retrying(root, outgoing, incoming, SWAP_FOR) {
                    Ok(()) => why,
                    Err(err) => format!("{why}; couldn't put the old build back: {err}"),
                }
            }
        },
    };
    // Whatever is at `root` now, start it; if nothing starts, say what's where.
    if let Err(err) = relaunch::start(&exe, &[]) {
        log!("[updater] {err}");
        let place = |path: &Path| {
            let state = if path.exists() { "there" } else { "missing" };
            format!("{}: {state}", path.display())
        };
        crate::show_alert(
            "Halicarnassus couldn't update",
            &format!(
                "{problem}.\n\nThe app didn't start either ({err}).\n\nThe app's folder, \
                 {}\nThe previous version, {}\nThe new version, {}\n\nRename the previous \
                 version's folder to {} to go back to it.",
                place(root),
                place(outgoing),
                place(incoming),
                root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
            ),
        );
    }
    Some(1)
}
