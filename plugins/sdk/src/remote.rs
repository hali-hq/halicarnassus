//! Threads and folders on other computers (remote threads; see the WIT's
//! "Threads on other computers").
//!
//! A paired computer's threads have qualified ids, `remote:<server>:<id>`,
//! and its folders `remote:<server>:<path there>`: a remote thread's `cwd`
//! is one of those, never a local path. The host refuses them wherever a
//! local folder is meant (reading files, watching, searching, running
//! programs), so a panel that works on the active thread's folder should
//! check [`is_remote`] first and say it isn't available, rather than show
//! the host's refusal or fall back to another folder (the home folder, the
//! last local thread's).

use crate::host::{self, RemoteServer, RemoteServerState};

/// What qualified ids and folders start with.
pub const PREFIX: &str = "remote:";

/// Host channel announcing changes to paired computers: a server came or went,
/// its connection state or name changed, or its project list changed.
pub const SERVERS_CHANNEL: &str = "hal.remote/servers";

/// Panel id of Settings → Computers, for [`crate::open_settings`].
pub const COMPUTERS_SETTINGS: &str = "hal.remote/computers";

/// Whether `id` (a thread id, a project id or a folder) is another
/// computer's.
pub fn is_remote(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// Whether `id` is a new thread on another computer before (or just after)
/// its first message: a draft (`host::remote-draft`), `remote:<server>:new-…`.
pub fn is_draft(id: &str) -> bool {
    id.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(_, inner)| inner.starts_with("new-"))
}

/// The thread a draft's first message started (qualified), once it has.
pub fn draft_thread(id: &str) -> Option<String> {
    if !is_draft(id) {
        return None;
    }
    host::remote_draft(id)?.thread
}

/// Extract the `<server>` id from a qualified remote id or folder
/// (`remote:<server>:<rest>`). Returns `None` for local or malformed ids.
pub fn server_id(qualified: &str) -> Option<&str> {
    let rest = qualified.strip_prefix(PREFIX)?;
    let (server, tail) = rest.split_once(':')?;
    (!server.is_empty() && !tail.is_empty()).then_some(server)
}

/// Look up the paired [`RemoteServer`] that owns `qualified` (a remote thread
/// id, project id or folder), if that computer is paired.
pub fn server_of(qualified: &str) -> Option<RemoteServer> {
    let id = server_id(qualified)?;
    host::remote_servers().into_iter().find(|s| s.id == id)
}

/// Whether the paired computer `server_id` currently reports that it no longer
/// recognises this desktop (`RemoteComputer::unknown`).
///
/// Calls [`host::remote_computers`], which reads `Topic::Settings`: callers
/// inside `render` should include `Topic::Settings` in their interests.
pub fn is_unknown(server_id: &str) -> bool {
    host::remote_computers().into_iter().any(|c| c.id == server_id && c.unknown)
}

/// Short human-readable connection state label for `server`.
///
/// Pass `unknown = true` when the matching [`host::RemoteComputer`] has
/// `unknown: true` (the remote computer no longer recognises this desktop).
pub fn state_label(server: &RemoteServer, unknown: bool) -> &'static str {
    match server.state {
        RemoteServerState::Connected if server.synced => "Connected",
        RemoteServerState::Connected => "Syncing…",
        RemoteServerState::Connecting => "Connecting…",
        RemoteServerState::Offline if unknown => "Not recognised",
        RemoteServerState::Offline => "Offline",
        RemoteServerState::Unpaired => "Needs pairing",
    }
}

/// Theme colour token for `server`'s status indicator dot, shared across the
/// sidebar and conversation header so both use the same colour for every state.
pub fn state_dot(server: &RemoteServer, unknown: bool) -> &'static str {
    match server.state {
        RemoteServerState::Connected if server.synced => "success",
        RemoteServerState::Connected | RemoteServerState::Connecting => "info",
        RemoteServerState::Offline if unknown => "warning",
        RemoteServerState::Offline => "text-faint",
        RemoteServerState::Unpaired => "danger",
    }
}

/// What a panel that needs this computer's files says for a remote thread
/// or folder.
pub const NOT_HERE: &str = "This thread is on another computer: its files aren't on this one.";

/// Whether `operation` (see the WIT's `thread-support`) works on `thread`
/// as it would on a local thread: supported, not only kept here.
pub fn supports(thread: &str, operation: &str) -> bool {
    host::thread_support(thread, operation) == host::OperationSupport::Supported
}

/// The folder as its computer names it, for showing: a remote thread's
/// `remote-thread.path`, else `cwd` itself (a local folder).
pub fn display_folder(thread: &str, cwd: &str) -> String {
    if is_remote(thread)
        && let Some(info) = host::remote_thread_info(thread)
    {
        return info.path;
    }
    cwd.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .map_or_else(|| cwd.to_owned(), |(_, path)| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_ids_and_folders_are_told_apart() {
        assert!(is_remote("remote:0123456789abcdef:t1"));
        assert!(is_remote("remote:0123456789abcdef:/srv/p"));
        assert!(!is_remote("/Users/me/p"));
        assert!(!is_remote("5d2c0000-uuid"));
    }

    #[test]
    fn extracts_server_id_and_formats_state_labels() {
        assert_eq!(server_id("remote:0123456789abcdef:t1"), Some("0123456789abcdef"));
        assert_eq!(server_id("remote:0123456789abcdef:/srv/p"), Some("0123456789abcdef"));
        assert_eq!(server_id("remote::t1"), None);
        assert_eq!(server_id("remote:abc:"), None);
        assert_eq!(server_id("local-id"), None);

        let srv = |state, synced| RemoteServer {
            id: "0123456789abcdef".into(),
            name: "Box".into(),
            state,
            synced,
        };
        let connected = srv(RemoteServerState::Connected, true);
        let syncing = srv(RemoteServerState::Connected, false);
        let connecting = srv(RemoteServerState::Connecting, false);
        let offline = srv(RemoteServerState::Offline, false);
        let unpaired = srv(RemoteServerState::Unpaired, false);

        assert_eq!(state_label(&connected, false), "Connected");
        assert_eq!(state_dot(&connected, false), "success");
        assert_eq!(state_label(&syncing, false), "Syncing…");
        assert_eq!(state_dot(&syncing, false), "info");
        assert_eq!(state_label(&connecting, false), "Connecting…");
        assert_eq!(state_dot(&connecting, false), "info");
        assert_eq!(state_label(&offline, false), "Offline");
        assert_eq!(state_dot(&offline, false), "text-faint");
        assert_eq!(state_label(&offline, true), "Not recognised");
        assert_eq!(state_dot(&offline, true), "warning");
        assert_eq!(state_label(&unpaired, false), "Needs pairing");
        assert_eq!(state_dot(&unpaired, false), "danger");
    }
}
