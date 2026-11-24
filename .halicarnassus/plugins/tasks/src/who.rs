//! Who wrote a comment: the person (git's `user.name`) and, when Claude
//! wrote it in a thread, that thread's title at the time. Both read the same
//! on any machine, unlike a thread id.
//!
//! Comments from before this said only `you` or `thread:<id>` in `by`; they
//! still show as they did.

use hal_sdk::host;

use crate::store::{Comment, Place};

/// `by` when git has no `user.name`: a person in the app, or Claude.
const YOU: &str = "you";
const CLAUDE: &str = "Claude";

/// A comment's `by` and `thread`, written now from `thread` (the caller's
/// thread, when Claude runs it) in the checkout at `place`.
pub fn sign(place: &Place, thread: Option<&str>) -> (String, Option<String>) {
    let person = git_user_name(place);
    match thread {
        Some(id) => {
            let title =
                host::thread(id).and_then(|t| t.title).unwrap_or_else(|| "New thread".to_owned());
            (person.unwrap_or_else(|| CLAUDE.to_owned()), Some(title))
        }
        None => (person.unwrap_or_else(|| YOU.to_owned()), None),
    }
}

/// How to show who wrote `c`: the person, and "Claude in “<thread>”" when
/// Claude did (alone when the person isn't known).
pub fn label(c: &Comment) -> (String, Option<String>) {
    let person = if c.by == YOU {
        "You".to_owned()
    } else if let Some(id) = c.by.strip_prefix("thread:") {
        // Old comments: the thread's title now, if it's still here.
        host::thread(id)
            .and_then(|t| t.title)
            .map_or_else(|| "A thread".to_owned(), |t| format!("“{t}”"))
    } else {
        c.by.clone()
    };
    match &c.thread {
        Some(t) if c.by == CLAUDE => (format!("Claude in “{t}”"), None),
        Some(t) => (person, Some(format!("Claude in “{t}”"))),
        None => (person, None),
    }
}

/// `user.name` as git would find it for the repository at `place`: its
/// config, else the global one (`~/.gitconfig`, `~/.config/git/config`).
fn git_user_name(place: &Place) -> Option<String> {
    let read = |path: &str| {
        host::read_file(path).ok().and_then(|b| user_name(&String::from_utf8_lossy(&b)))
    };
    // Worktrees share the main checkout's config.
    read(&format!("{}/.git/config", place.main)).or_else(|| {
        let home = home(&place.main)?;
        read(&format!("{home}/.gitconfig")).or_else(|| read(&format!("{home}/.config/git/config")))
    })
}

/// The home folder holding `path` (`/Users/<name>` or `/home/<name>`).
/// Plugins aren't told it, so it's inferred from the checkout's path, and
/// a repository outside it has no global config.
fn home(path: &str) -> Option<&str> {
    ["/Users/", "/home/"].iter().find_map(|prefix| {
        let rest = path.strip_prefix(prefix)?;
        let name = rest.split('/').next().filter(|n| !n.is_empty())?;
        Some(&path[..prefix.len() + name.len()])
    })
}

/// The last `name` in a `[user]` section of a git config file's `text`.
/// Includes aren't followed.
fn user_name(text: &str) -> Option<String> {
    let mut in_user = false;
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            let section = section.split(']').next().unwrap_or_default().trim();
            in_user = section.eq_ignore_ascii_case("user");
            continue;
        }
        if !in_user {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim().eq_ignore_ascii_case("name") {
            let value = unquote(value.trim());
            if !value.is_empty() {
                found = Some(value);
            }
        }
    }
    found
}

/// A config value without its quotes, escapes and trailing comment.
fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            },
            '#' | ';' if !quoted => break,
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_user_name() {
        let text = "[core]\n\tname = not this\n[user]\n\temail = a@b.c\n\tname = Ada Lovelace\n";
        assert_eq!(user_name(text).as_deref(), Some("Ada Lovelace"));
        // Quotes, comments, case, and the last one winning.
        let text = "[User]\n  Name = first\n  name = \"Grace \\\"Amazing\\\" Hopper\" # me\n[user \"x\"]\nname = no";
        assert_eq!(user_name(text).as_deref(), Some("Grace \"Amazing\" Hopper"));
        assert_eq!(user_name("[user]\nemail = a@b.c\n"), None);
        assert_eq!(user_name("name = outside\n"), None);
    }

    #[test]
    fn home_comes_from_the_path() {
        assert_eq!(home("/Users/ada/git/repo"), Some("/Users/ada"));
        assert_eq!(home("/home/ada"), Some("/home/ada"));
        assert_eq!(home("/Users/"), None);
        assert_eq!(home("/tmp/repo"), None);
    }

    fn comment(by: &str, thread: Option<&str>) -> Comment {
        Comment { by: by.into(), thread: thread.map(str::to_owned), ..Comment::default() }
    }

    #[test]
    fn labels() {
        assert_eq!(label(&comment("you", None)), ("You".into(), None));
        assert_eq!(label(&comment("Ada", None)), ("Ada".into(), None));
        assert_eq!(
            label(&comment("Ada", Some("Fix it"))),
            ("Ada".into(), Some("Claude in “Fix it”".into()))
        );
        assert_eq!(label(&comment("Claude", Some("Fix it"))), ("Claude in “Fix it”".into(), None));
    }
}
