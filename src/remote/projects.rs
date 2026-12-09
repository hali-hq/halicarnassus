//! A paired computer adds and removes project folders here
//! ([`proto::Request::AddProject`], [`proto::Request::RemoveProject`]),
//! through the code `hal project add|remove` runs.

use std::path::{Path, PathBuf};

use gpui::AsyncApp;
use hal_remote_proto::{self as proto, Response};

use super::{allowed, granted};
use crate::plugins::{Opened, open_project, remove_project};

/// [`proto::Request::AddProject`] or [`proto::Request::RemoveProject`]
/// from connection `conn` of device `device`.
pub(super) async fn request(
    conn: u64,
    device: &str,
    request: proto::Request,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    cx.update(|cx| {
        allowed(conn, device, cx)?;
        if granted(conn, cx).projects {
            Ok(())
        } else {
            Err("Update the app on this computer to do that.".to_owned())
        }
    })?;
    match request {
        proto::Request::AddProject { path } => {
            add(&path, Path::new(""), cx).await?;
            Ok(Response::Done)
        }
        proto::Request::RemoveProject { path } => {
            let given = host_path(&path, None)?;
            cx.update(|cx| remove_project(&path, &given, cx))?;
            Ok(Response::Done)
        }
        _ => Err("Not a project request.".to_owned()),
    }
}

/// Open folder `given` here as a project for another computer (its
/// request, or its forwarded `hal project add`): absolute, `~` and below
/// for this computer's home, or relative to `cwd` when there is one. A
/// folder that's a project already is fine, as for `hal project add` here.
pub(crate) async fn add(given: &str, cwd: &Path, cx: &mut AsyncApp) -> Result<String, String> {
    let trimmed = given.trim();
    let relative = !trimmed.starts_with('~') && !Path::new(trimmed).is_absolute();
    let path = if relative && !cwd.as_os_str().is_empty() {
        cwd.join(trimmed)
    } else {
        host_path(trimmed, home().as_deref())?
    };
    match open_project(path, cx).await? {
        Opened::New(said) | Opened::Already(said) => Ok(said),
    }
}

/// This computer's home folder, if it has one.
fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).filter(|h| h.is_absolute())
}

/// Folder `given` on this computer: absolute, or `~` and below in `home`.
pub(super) fn host_path(given: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let given = given.trim();
    let tilde =
        given.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\']));
    let path = match (tilde, home) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(given),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("“{given}” isn't a full path on this computer: start it with / or ~."))
    }
}
