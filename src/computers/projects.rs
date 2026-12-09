//! A paired computer's project folders, opened and closed from here
//! ([`Request::AddProject`], [`Request::RemoveProject`]): that
//! computer runs `hal project add|remove`'s own code, and its project list
//! comes back as it changes.

use gpui::App;
use hal_remote_proto::Request;

use super::{actions::tell, ids::Remote};

/// Open (`add`) or close folder `folder` on its computer as a project,
/// telling the user if it fails. [`super::routing::support`]'s
/// `projects` said it can.
pub fn change(folder: Remote, add: bool, cx: &mut App) {
    let path = folder.id.to_owned();
    let (request, what) = if add {
        (Request::AddProject { path }, "open the folder")
    } else {
        (Request::RemoveProject { path }, "close the project")
    };
    tell(folder.server, request, what, cx);
}
