//! String path work that holds on Windows too.
//!
//! The host gives plugins local paths with forward slashes: `/Users/me/app`
//! on the Mac and Linux, `C:/Users/me/app` on Windows. A path that starts
//! with a drive letter is itself the sign it's a Windows one: those are
//! absolute, compare case-insensitively, and may come with backslashes
//! from an agent's tool call (`C:\Users\me\app\src\main.rs`), which
//! [`normalize`] turns to `/`. Other paths are left exactly as they are:
//! on Unix a backslash is an ordinary character in a file name.

use std::borrow::Cow;

/// Whether `path` is a Windows one: drive-rooted (`C:/…`, `C:\…`) or a
/// network share (`\\server\share`, or `//server/share` as the host gives
/// it). On Unix `//x` is `/x`, so taking it for a share there is harmless.
pub fn is_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    drive || path.starts_with(r"\\") || path.starts_with("//")
}

/// Whether `path` is absolute: `/…`, or a Windows one ([`is_windows`]).
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || is_windows(path)
}

/// `path` with forward slashes when it's a Windows one; any other path as
/// it is.
pub fn normalize(path: &str) -> Cow<'_, str> {
    if is_windows(path) && path.contains('\\') {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    }
}

/// `path` resolved against the folder `base`: as it is (normalized) when
/// it's absolute or `base` is empty, else `base/path`. Under a Windows
/// `base`, `path`'s backslashes are separators too.
pub fn join(base: &str, path: &str) -> String {
    if is_absolute(path) || base.is_empty() {
        return normalize(path).into_owned();
    }
    let path = if is_windows(base) { path.replace('\\', "/") } else { path.to_owned() };
    let path = path.trim_start_matches("./");
    let base = normalize(base);
    format!("{}/{path}", base.trim_end_matches('/'))
}

/// What's left of `path` past the folder `dir` (`""` for `dir` itself),
/// if it's `dir` or inside it. Windows paths compare case-insensitively.
pub fn strip_dir<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let dir = dir.trim_end_matches('/');
    let (head, rest) = path.split_at_checked(dir.len())?;
    // `C:/` trims to `C:`, so the path says it's Windows too.
    let windows = is_windows(dir) || is_windows(path);
    let same = if windows { head.eq_ignore_ascii_case(dir) } else { head == dir };
    // `/` alone stays `/`, so everything is inside it.
    if !same || !(rest.is_empty() || rest.starts_with('/') || dir.is_empty()) {
        return None;
    }
    Some(rest.trim_start_matches('/'))
}

/// Whether `path` is the folder `dir` or inside it ([`strip_dir`]).
pub fn is_within(path: &str, dir: &str) -> bool {
    strip_dir(path, dir).is_some()
}

/// Absolute `path` with `.` and `..` worked out (never above its root:
/// `/`, a drive `C:`, or a share's `//`) and no empty parts.
pub fn clean(path: &str) -> String {
    let path = normalize(path);
    let root = if path.starts_with("//") {
        "//"
    } else if is_windows(&path) {
        ""
    } else {
        "/"
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            // A drive is the root: `..` doesn't pop it.
            ".." if root.is_empty() && parts.len() <= 1 => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("{root}{}", parts.join("/"))
}

/// The last part of `path`, past its last separator (`\` too in a Windows
/// path); `path` itself if there's none.
pub fn file_name(path: &str) -> &str {
    let seps: &[char] = if is_windows(path) { &['/', '\\'] } else { &['/'] };
    let trimmed = path.trim_end_matches(seps);
    trimmed.rsplit(seps).next().filter(|name| !name.is_empty()).unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_are_absolute() {
        assert!(is_absolute("/Users/me"));
        assert!(is_absolute("C:/Users/me"));
        assert!(is_absolute(r"c:\Users\me"));
        assert!(is_absolute(r"\\nas\share"));
        assert!(!is_absolute("src/main.rs"));
        assert!(!is_absolute(r"src\main.rs"));
        assert!(!is_absolute("C:"));
        assert!(!is_absolute("remote:abc:/x"));
    }

    #[test]
    fn only_windows_paths_lose_their_backslashes() {
        assert_eq!(normalize(r"C:\Users\me\a.rs"), "C:/Users/me/a.rs");
        assert_eq!(normalize("C:/Users/me"), "C:/Users/me");
        assert_eq!(normalize(r"/tmp/a\b"), r"/tmp/a\b");
    }

    #[test]
    fn joins_onto_a_folder() {
        assert_eq!(join("/Users/me/app", "src/main.rs"), "/Users/me/app/src/main.rs");
        assert_eq!(join("/Users/me/app/", "./src/a.rs"), "/Users/me/app/src/a.rs");
        assert_eq!(join("/Users/me/app", "/etc/hosts"), "/etc/hosts");
        assert_eq!(join("/Users/me/app", r"a\b"), r"/Users/me/app/a\b");
        assert_eq!(join("C:/Users/me/app", r"src\main.rs"), "C:/Users/me/app/src/main.rs");
        assert_eq!(join("C:/Users/me/app", r"D:\x\y.png"), "D:/x/y.png");
        assert_eq!(join("", r"src\a.rs"), r"src\a.rs");
    }

    #[test]
    fn containment() {
        assert_eq!(strip_dir("/Users/me/app/src/a.rs", "/Users/me/app"), Some("src/a.rs"));
        assert_eq!(strip_dir("/Users/me/app", "/Users/me/app/"), Some(""));
        assert_eq!(strip_dir("/Users/me/apple", "/Users/me/app"), None);
        assert_eq!(strip_dir("/Users/Me/app/a", "/Users/me/app"), None);
        assert_eq!(strip_dir("/etc/hosts", "/"), Some("etc/hosts"));
        assert_eq!(strip_dir("c:/users/me/app/a.rs", "C:/Users/me/app"), Some("a.rs"));
        assert_eq!(strip_dir("C:/Users/me/apple", "C:/Users/me/app"), None);
        assert!(is_within("C:/Users/me/app", "c:/users/me/app"));
        assert!(!is_within("D:/Users/me/app", "C:/Users/me/app"));
        // Multi-byte text where the folder ends doesn't panic.
        assert!(!is_within("/é", "/a"));
    }

    #[test]
    fn cleaning() {
        assert_eq!(clean("/a/./b/../c//d/"), "/a/c/d");
        assert_eq!(clean("/../a"), "/a");
        assert_eq!(clean(r"C:\a\..\..\b"), "C:/b");
        assert_eq!(clean("c:/a/./b"), "c:/a/b");
        assert_eq!(clean("//nas/share/../x"), "//nas/x");
        assert!(is_within("C:/Users/me", "C:/") && is_within("c:/users", "C:/"));
        assert!(is_absolute("//nas/share"));
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name("/Users/me/app/src/a.rs"), "a.rs");
        assert_eq!(file_name("/Users/me/app/"), "app");
        assert_eq!(file_name("a.rs"), "a.rs");
        assert_eq!(file_name(r"C:\Users\me\a.rs"), "a.rs");
        assert_eq!(file_name("C:/Users/me/"), "me");
        assert_eq!(file_name(r"/tmp/a\b"), r"a\b");
    }
}
