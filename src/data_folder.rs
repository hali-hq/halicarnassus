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

use std::{
    os::unix::process::CommandExt as _,
    path::Path,
    process::{Command, Stdio},
};

use gpui::App;

use crate::locations::{self, DataChoice, OTHER_APP_NAME};

/// Whether a running app answers on `data_dir`'s socket: it has that folder.
pub fn in_use(data_dir: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(locations::socket_path(data_dir)).is_ok()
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
/// for it, in a process group of its own so it outlives us.
pub fn relaunch(cx: &mut App) {
    let app = crate::instance::app_path();
    let pid = std::process::id().to_string();
    // A bundle opens through Launch Services; a bare binary (`cargo run`) runs.
    let open = if app.extension().is_some_and(|e| e == "app") { "open \"$1\"" } else { "\"$1\" &" };
    let script = format!("while kill -0 \"$0\" 2>/dev/null; do sleep 0.2; done; {open}");
    let spawned = Command::new("/bin/sh")
        .args(["-c", &script, &pid])
        .arg(&app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    match spawned {
        Ok(_) => cx.quit(),
        Err(err) => log!("[data-folder] couldn't relaunch, so not quitting: {err}"),
    }
}
