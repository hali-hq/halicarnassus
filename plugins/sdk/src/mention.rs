//! `@`-mentions in message text, as the composer writes them: `@path`,
//! `@"path with spaces"` and `@thread:<slug>`. [`parse`] finds them, so the
//! composer can draw them as chips while you type and the conversation can
//! draw them in sent messages.

use std::ops::Range;

/// Prefix of a thread mention: `@thread:<slug>`.
pub const THREAD_PREFIX: &str = "@thread:";

/// What a [`Mention`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MentionKind<'a> {
    /// A path as written: relative to the thread's folder, or absolute.
    File(&'a str),
    /// A thread title's [`slug`].
    Thread(&'a str),
}

/// One `@`-mention found by [`parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention<'a> {
    /// Byte range of the whole mention, `@` and any quotes included.
    pub range: Range<usize>,
    pub kind: MentionKind<'a>,
}

/// Every mention in `text`, in order. An `@` only starts one at the start of
/// a word (so `a@b.com` isn't one), and punctuation right after it (`@a.rs,`)
/// isn't part of it.
pub fn parse(text: &str) -> Vec<Mention<'_>> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices('@') {
        if !text[..at].chars().next_back().is_none_or(char::is_whitespace) {
            continue;
        }
        let rest = &text[at + 1..];
        if let Some(quoted) = rest.strip_prefix('"') {
            let Some(close) = quoted.find(['"', '\n']).filter(|&i| quoted[i..].starts_with('"')) else {
                continue;
            };
            if close > 0 {
                let path = &quoted[..close];
                found.push(Mention { range: at..at + close + 3, kind: MentionKind::File(path) });
            }
            continue;
        }
        let raw = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
        let word = raw.trim_end_matches([',', '.', ';', ':', '!', '?', ')', '"', '\'']);
        let range = at..at + 1 + word.len();
        if raw.starts_with(&THREAD_PREFIX[1..]) {
            match word.strip_prefix(&THREAD_PREFIX[1..]) {
                Some(slug) if !slug.is_empty() => found.push(Mention { range, kind: MentionKind::Thread(slug) }),
                _ => {}
            }
        } else if !word.is_empty() {
            found.push(Mention { range, kind: MentionKind::File(word) });
        }
    }
    found
}

/// A title as a mention-safe slug: "Fix the build!" -> "fix-the-build".
/// `hal thread` resolves these too (`title_slug` in src/plugins/cli_thread.rs): keep them alike.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out: String = out.trim_end_matches('-').chars().take(48).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "untitled".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(&str, MentionKind<'_>)> {
        parse(text).into_iter().map(|m| (&text[m.range], m.kind)).collect()
    }

    #[test]
    fn finds_files_quoted_paths_and_threads() {
        assert_eq!(
            kinds("see @src/a.rs, @\"My Docs/b c.md\" and @thread:fix-it."),
            [
                ("@src/a.rs", MentionKind::File("src/a.rs")),
                ("@\"My Docs/b c.md\"", MentionKind::File("My Docs/b c.md")),
                ("@thread:fix-it", MentionKind::Thread("fix-it")),
            ]
        );
    }

    #[test]
    fn skips_what_isnt_a_mention() {
        assert_eq!(kinds("mail a@b.com, a lone @ or @, @\"unclosed\nquote\" @thread: @\"\""), []);
        assert_eq!(kinds("@a\n@b"), [("@a", MentionKind::File("a")), ("@b", MentionKind::File("b"))]);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Fix the build!"), "fix-the-build");
        assert_eq!(slug("  ...  "), "untitled");
    }
}
