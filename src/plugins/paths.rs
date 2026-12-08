//! Local paths as plugins get them. On the Mac and Linux they're as they
//! are; on Windows they have forward slashes and no `\\?\` prefix
//! (`C:/Users/me/code/app`), so plugins' string path work splits on `/`
//! everywhere. Windows takes those back as they are, so nothing converts
//! them back. Only paths: never commands, arguments, JSON or URLs.

use std::path::Path;

/// A path as plugins get it (see the module docs).
pub trait PluginPath {
    fn plugin_path(&self) -> String;
}

impl PluginPath for Path {
    fn plugin_path(&self) -> String {
        let path = self.to_string_lossy();
        if cfg!(windows) { forward_slashes(&path) } else { path.into_owned() }
    }
}

/// `path` written the Windows way, with forward slashes: `C:\a\b` is
/// `C:/a/b`, `\\?\C:\a` is `C:/a`, `\\?\UNC\host\share` is `//host/share`.
fn forward_slashes(path: &str) -> String {
    let path = match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_owned(),
        },
        None => path.to_owned(),
    };
    path.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_get_forward_slashes() {
        assert_eq!(forward_slashes(r"C:\Users\me\code\app"), "C:/Users/me/code/app");
        assert_eq!(forward_slashes("C:/Users/me"), "C:/Users/me");
        assert_eq!(forward_slashes(r"\\?\C:\Users\me"), "C:/Users/me");
        assert_eq!(forward_slashes(r"\\?\UNC\nas\share\x"), "//nas/share/x");
        assert_eq!(forward_slashes(r"\\nas\share"), "//nas/share");
    }

    #[test]
    #[cfg(unix)]
    fn unix_paths_stay_as_they_are() {
        // A backslash is an ordinary character in a Unix file name.
        assert_eq!(Path::new(r"/tmp/a\b").plugin_path(), r"/tmp/a\b");
        assert_eq!(Path::new("/Users/me/code").plugin_path(), "/Users/me/code");
    }
}
