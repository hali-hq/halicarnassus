//! Qualified ids: how the app names what another computer shares, so it
//! never mistakes it for its own (stage 3 of
//! `docs/design/desktop-remote-client.md`).
//!
//! A thread on another computer is `remote:<server>:<thread id>`, a project
//! (or any folder there) `remote:<server>:<path on that computer>`: the
//! server's id is its 16 hex digits, which never change. Local thread ids
//! are UUIDs and local paths start with `/`, so nothing local looks like
//! one; two servers with the same thread ids or paths don't clash either.
//!
//! What starts with [`PREFIX`] is never local: an id that has the prefix
//! but not the rest is refused ([`target`]), not looked up among this
//! app's threads, and a path with it never reaches the disk
//! ([`refuse_path`]).

use hal_remote_proto as proto;

/// What every qualified id and path starts with.
pub const PREFIX: &str = "remote:";

/// The longest thread id or path a qualified id carries (bytes): what the
/// client takes from a server ([`hal_remote_client::limits`]).
const MAX_INNER: usize = hal_remote_client::limits::MAX_ID_BYTES;

/// Where an id points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// This app's own thread (or folder), as given.
    Local(&'a str),
    /// Another computer's.
    Remote(Remote<'a>),
}

/// A thread (or folder) on another computer: its server's id and the id
/// (or path) that server uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Remote<'a> {
    pub server: &'a str,
    pub id: &'a str,
}

impl Remote<'_> {
    pub fn qualified(&self) -> String {
        qualify(self.server, self.id)
    }
}

/// Where `id` points. An id with [`PREFIX`] whose server or rest is wrong
/// is refused: it's never taken for a local one.
pub fn target(id: &str) -> Result<Target<'_>, String> {
    let Some(rest) = id.strip_prefix(PREFIX) else { return Ok(Target::Local(id)) };
    let bad = || format!("“{}” isn't a thread or folder on another computer.", shorten(id));
    let (server, inner) = rest.split_once(':').ok_or_else(bad)?;
    if !proto::mac_id_ok(server) || inner.is_empty() || inner.len() > MAX_INNER {
        return Err(bad());
    }
    Ok(Target::Remote(Remote { server, id: inner }))
}

/// The remote thread or folder `id` names, if it names one (well formed).
pub fn remote(id: &str) -> Option<Remote<'_>> {
    match target(id) {
        Ok(Target::Remote(remote)) => Some(remote),
        _ => None,
    }
}

/// The server id of a bare computer place (`remote:<server>`, no project
/// or thread), if well formed. Never accepted by [`target`], which expects
/// a thread or folder.
pub fn server_only(id: &str) -> Option<&str> {
    let server = id.strip_prefix(PREFIX)?;
    (!server.contains(':') && proto::mac_id_ok(server)).then_some(server)
}

/// Whether `id` (or a path) is another computer's, well formed or not.
pub fn is_remote(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// `remote:<server>:<id>`.
pub fn qualify(server: &str, id: &str) -> String {
    format!("{PREFIX}{server}:{id}")
}

/// `Err` for a path on another computer: it names nothing on this Mac's
/// disk, so nothing may read, watch, search or run there.
pub fn refuse_path(path: &str) -> Result<(), String> {
    if is_remote(path) {
        return Err(format!(
            "{} is on another computer: it isn't available on this one.",
            shorten(path)
        ));
    }
    Ok(())
}

/// What a message quotes of an id: the start of a long one.
fn shorten(id: &str) -> String {
    const MAX: usize = 80;
    if id.len() <= MAX {
        return id.to_owned();
    }
    let mut end = MAX;
    while !id.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &id[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "0123456789abcdef";

    #[test]
    fn local_ids_and_paths_stay_local() {
        assert_eq!(target("5d2c-uuid"), Ok(Target::Local("5d2c-uuid")));
        assert_eq!(target("/Users/me/project"), Ok(Target::Local("/Users/me/project")));
        assert!(!is_remote("/Users/me/project"));
        assert!(refuse_path("/Users/me/project").is_ok());
    }

    #[test]
    fn qualified_ids_name_a_server_and_its_id() {
        let id = qualify(SERVER, "t1");
        assert_eq!(id, "remote:0123456789abcdef:t1");
        assert_eq!(target(&id), Ok(Target::Remote(Remote { server: SERVER, id: "t1" })));
        // A path keeps its own colons and slashes.
        let path = qualify(SERVER, "/srv/a:b");
        assert_eq!(remote(&path), Some(Remote { server: SERVER, id: "/srv/a:b" }));
        assert_eq!(remote(&path).map(|r| r.qualified()), Some(path));
    }

    #[test]
    fn a_malformed_remote_id_is_refused_never_local() {
        for id in [
            "remote:",
            "remote:t1",
            "remote:0123456789abcdef",
            "remote:0123456789abcdef:",
            "remote:not-hex-at-all!!:t1",
            "remote:0123:t1",
        ] {
            assert!(target(id).is_err(), "{id}");
            assert!(remote(id).is_none(), "{id}");
            assert!(is_remote(id), "{id}");
        }
        let long = qualify(SERVER, &"x".repeat(MAX_INNER + 1));
        assert!(target(&long).is_err());
    }

    #[test]
    fn server_only_accepts_a_bare_computer_place_only() {
        assert_eq!(server_only("remote:0123456789abcdef"), Some(SERVER));
        for not_bare in [
            "remote:",
            "remote:0123",
            "remote:not-hex-at-all!!",
            "remote:0123456789abcdef:",
            "remote:0123456789abcdef:t1",
            "remote:0123456789abcdef:/srv/app",
            "0123456789abcdef",
            "/Users/me/project",
        ] {
            assert_eq!(server_only(not_bare), None, "{not_bare}");
        }
    }

    #[test]
    fn remote_paths_never_reach_the_disk() {
        let path = qualify(SERVER, "/Users/me/project");
        let err = refuse_path(&path).unwrap_err();
        assert!(err.contains("another computer"), "{err}");
        // Malformed ones too.
        assert!(refuse_path("remote:whatever").is_err());
    }
}
