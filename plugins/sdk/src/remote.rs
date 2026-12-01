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

use crate::host;

/// What qualified ids and folders start with.
pub const PREFIX: &str = "remote:";

/// Whether `id` (a thread id, a project id or a folder) is another
/// computer's.
pub fn is_remote(id: &str) -> bool {
    id.starts_with(PREFIX)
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
}
