//! `@`-mentions in message text, as the composer writes them: `@path`,
//! `@"path with spaces"`, `@thread:<slug>` and `@<kind>:<token>` for what
//! plugins offer (the WIT's `mention-source`, e.g. `@task:T-k3f9`). [`parse`]
//! finds them, so the composer can draw them as chips while you type and the
//! conversation can draw them in sent messages.

use std::{fmt::Write as _, ops::Range};

use crate::ThreadSummary;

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
    /// What it mentions.
    pub kind: MentionKind<'a>,
}

/// Every mention in `text`, in order and never overlapping. An `@` only
/// starts one at the start of a word (so `a@b.com` isn't one), and not inside
/// a quoted mention (`@"a @b.md"` is one); punctuation right after it
/// (`@a.rs,`) isn't part of it.
pub fn parse(text: &str) -> Vec<Mention<'_>> {
    let mut found: Vec<Mention<'_>> = Vec::new();
    for (at, _) in text.match_indices('@') {
        if found.last().is_some_and(|m| at < m.range.end) {
            continue;
        }
        if !text[..at].chars().next_back().is_none_or(char::is_whitespace) {
            continue;
        }
        let rest = &text[at + 1..];
        if let Some(quoted) = rest.strip_prefix('"') {
            let Some(close) = quoted.find(['"', '\n']).filter(|&i| quoted[i..].starts_with('"'))
            else {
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
                Some(slug) if !slug.is_empty() => {
                    found.push(Mention { range, kind: MentionKind::Thread(slug) })
                }
                _ => {}
            }
        } else if !word.is_empty() {
            found.push(Mention { range, kind: MentionKind::File(word) });
        }
    }
    found
}

/// What a [`MentionKind::File`] path names if it reads `<kind>:<token>`
/// (`task:T-k3f9`): something a plugin may offer as a `mention-source` of
/// that kind (lowercase letters, digits and dashes, starting with a letter).
/// Whether one does is for the caller to look up (`host::mentionables`).
pub fn tagged(path: &str) -> Option<(&str, &str)> {
    let (kind, token) = path.split_once(':')?;
    let kind_ok = kind.starts_with(|c: char| c.is_ascii_lowercase())
        && kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (kind_ok && !token.is_empty()).then_some((kind, token))
}

/// What the composer writes after a message for each thing a plugin offers
/// that it mentions: a `<mention-context …>` block with what the mention
/// is, whose it is and how it looked, then what it tells Claude (a task's
/// description), if anything. The conversation reads them back
/// ([`sent_mentions`]) to draw the mentions as chips, even when the plugin
/// isn't loaded yet or no longer offers them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentMention {
    /// The mention's kind: `@<kind>:<token>`.
    pub kind: String,
    /// The mention's token: `@<kind>:<token>`.
    pub token: String,
    /// The plugin offering it, by id.
    pub plugin: String,
    /// The plugin's `open-method` when it was sent. Empty: none (or a block
    /// written before they carried it).
    pub open_method: String,
    /// The item's title then (`mentionable.title`).
    pub title: String,
    /// Its chip's text then (`mentionable.label`). Empty: the mention's text.
    pub label: String,
    /// Its chip's icon then (`mentionable.icon`, else the source's).
    pub icon: String,
}

const BLOCK_OPEN: &str = "<mention-context ";
const BLOCK_CLOSE: &str = "</mention-context>";

impl SentMention {
    /// Its `<mention-context …>` block, with `context` (trimmed) inside.
    pub fn block(&self, context: &str) -> String {
        let attrs = [
            ("mention", format!("@{}:{}", self.kind, self.token)),
            ("plugin", self.plugin.clone()),
            ("title", self.title.clone()),
            ("label", self.label.clone()),
            ("icon", self.icon.clone()),
            ("open", self.open_method.clone()),
        ];
        let mut out = BLOCK_OPEN.trim_end().to_owned();
        for (name, value) in attrs.iter().filter(|(_, v)| !v.is_empty()) {
            let _ = write!(out, " {name}=\"{}\"", escape_attr(value));
        }
        out.push('>');
        let context = context.trim();
        if !context.is_empty() {
            out.push('\n');
            out.push_str(context);
            out.push('\n');
        }
        out.push_str(BLOCK_CLOSE);
        out
    }
}

/// The mentions `text` carries `<mention-context …>` blocks for (see
/// [`SentMention`]), in order. Blocks that don't name a plugin and a
/// `@<kind>:<token>` are skipped.
pub fn sent_mentions(text: &str) -> Vec<SentMention> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(BLOCK_OPEN) {
        let header = &rest[start + BLOCK_OPEN.len()..];
        // On to the next block, past this one's body: it may quote a
        // header itself (a task about these blocks, say).
        rest = header.find(BLOCK_CLOSE).map_or("", |close| &header[close + BLOCK_CLOSE.len()..]);
        let Some((attrs, _)) = header_attrs(header) else { continue };
        let attr = |name: &str| {
            attrs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()).unwrap_or_default()
        };
        let mention = attr("mention");
        let Some((kind, token)) = mention.strip_prefix('@').and_then(tagged) else { continue };
        let plugin = attr("plugin");
        if plugin.is_empty() {
            continue;
        }
        found.push(SentMention {
            kind: kind.to_owned(),
            token: token.to_owned(),
            plugin,
            open_method: attr("open"),
            title: attr("title"),
            label: attr("label"),
            icon: attr("icon"),
        });
    }
    found
}

/// A block header's `name="value"` attributes, up to its `>` (outside
/// quotes), and the offset just past it. None: it never closes.
fn header_attrs(header: &str) -> Option<(Vec<(&str, String)>, usize)> {
    let mut attrs = Vec::new();
    let mut rest = header;
    loop {
        rest = rest.trim_start_matches(' ');
        if let Some(after) = rest.strip_prefix('>') {
            return Some((attrs, header.len() - after.len()));
        }
        let (name, after) = rest.split_once("=\"")?;
        if name.is_empty() || name.contains([' ', '>', '\n']) {
            return None;
        }
        let (value, after) = after.split_once('"')?;
        attrs.push((name, unescape_attr(value)));
        rest = after;
    }
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(['\n', '\r'], " ")
}

fn unescape_attr(value: &str) -> String {
    value.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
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

/// The thread a `@thread:<token>` names when nobody picked one: the most
/// recently updated of `threads` (as `host::threads` lists them) whose title
/// [`slug`]s to `token`. Untitled threads never match.
pub fn thread_by_slug<'a>(threads: &'a [ThreadSummary], token: &str) -> Option<&'a ThreadSummary> {
    threads
        .iter()
        .filter(|t| t.title.as_deref().is_some_and(|title| slug(title) == token))
        .min_by_key(|t| std::cmp::Reverse(t.updated_at))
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
        assert_eq!(
            kinds("@a\n@b"),
            [("@a", MentionKind::File("a")), ("@b", MentionKind::File("b"))]
        );
    }

    #[test]
    fn an_at_inside_a_quoted_mention_is_part_of_it() {
        let text = "see @\"notes @home.md\" and @b.md";
        assert_eq!(
            kinds(text),
            [
                ("@\"notes @home.md\"", MentionKind::File("notes @home.md")),
                ("@b.md", MentionKind::File("b.md")),
            ]
        );
    }

    #[test]
    fn tagged_paths_name_a_kind_and_token() {
        assert_eq!(tagged("task:T-k3f9"), Some(("task", "T-k3f9")));
        assert_eq!(tagged("gh-issue:42"), Some(("gh-issue", "42")));
        for path in ["src/a.rs", "task:", "Task:x", ":x", "C:/x", "2fa:x"] {
            assert_eq!(tagged(path), None, "{path:?}");
        }
        // `parse` sees them as file mentions, minus trailing punctuation.
        assert_eq!(
            kinds("see @task:T-k3f9."),
            [("@task:T-k3f9", MentionKind::File("task:T-k3f9"))]
        );
    }

    #[test]
    fn mention_blocks_round_trip() {
        let task = SentMention {
            kind: "task".into(),
            token: "T-ab12".into(),
            plugin: "halicarnassus.tasks".into(),
            open_method: "open".into(),
            title: "Say \"hi\" & <go>\nnow".into(),
            label: "T-ab12 Say…".into(),
            icon: "circle".into(),
        };
        let with = task.block("  Why\n");
        assert_eq!(
            with,
            "<mention-context mention=\"@task:T-ab12\" plugin=\"halicarnassus.tasks\" \
             title=\"Say &quot;hi&quot; &amp; &lt;go&gt; now\" label=\"T-ab12 Say…\" icon=\"circle\" \
             open=\"open\">\nWhy\n</mention-context>"
        );
        let bare = SentMention {
            kind: "gh".into(),
            token: "42".into(),
            plugin: "p".into(),
            ..Default::default()
        };
        assert_eq!(
            bare.block(""),
            "<mention-context mention=\"@gh:42\" plugin=\"p\"></mention-context>"
        );
        let text = format!("Do @task:T-ab12 and @gh:42\n\n{with}\n\n{}", bare.block(""));
        let read = sent_mentions(&text);
        assert_eq!(read.len(), 2);
        assert_eq!(read[0], SentMention { title: "Say \"hi\" & <go> now".into(), ..task });
        assert_eq!(read[1], bare);
    }

    #[test]
    fn reads_older_mention_blocks() {
        // Before they carried `open`, `label` and `icon`; quotes became `'`.
        let text = "x\n\n<mention-context mention=\"@task:T-1\" plugin=\"p\" title=\"a > 'b'\">\nWhy\n</mention-context>";
        let read = sent_mentions(text);
        assert_eq!(read.len(), 1);
        assert_eq!((read[0].title.as_str(), read[0].open_method.as_str()), ("a > 'b'", ""));
        // Not a plugin's mention, or no plugin: skipped.
        assert!(
            sent_mentions("<mention-context mention=\"@src/a.rs\" plugin=\"p\"></mention-context>")
                .is_empty()
        );
        assert!(
            sent_mentions("<mention-context mention=\"@task:T-1\"></mention-context>").is_empty()
        );
        assert!(sent_mentions("<mention-context mention=\"@task:T-1").is_empty());
    }

    #[test]
    fn mention_blocks_may_quote_headers() {
        let block = |token: &str, body: &str| {
            SentMention {
                kind: "task".into(),
                token: token.into(),
                plugin: "p".into(),
                ..Default::default()
            }
            .block(body)
        };
        let quoting =
            block("T-1", "The composer appends `<mention-context mention=… plugin=…>` blocks.");
        let broken = "<mention-context mention=\"@task:T-2\" plugin=\"p\" title=\"a\nb\">\n</mention-context>";
        let text = format!("x\n\n{quoting}\n\n{broken}\n\n{}", block("T-3", ""));
        let tokens: Vec<String> = sent_mentions(&text).into_iter().map(|m| m.token).collect();
        assert_eq!(tokens, ["T-1", "T-2", "T-3"]);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Fix the build!"), "fix-the-build");
        assert_eq!(slug("  ...  "), "untitled");
    }

    #[test]
    fn threads_by_slug_pick_the_newest_titled_one() {
        let t = |id: &str, title: Option<&str>, updated_at| ThreadSummary {
            id: id.into(),
            title: title.map(Into::into),
            cwd: String::new(),
            status: crate::ThreadStatus::Idle,
            updated_at,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        };
        let threads = [
            t("old", Some("Fix the build"), 1),
            t("new", Some("Fix the build!"), 3),
            t("other", Some("Something else"), 5),
            t("untitled", None, 9),
        ];
        let found = |token| thread_by_slug(&threads, token).map(|t| t.id.as_str());
        assert_eq!(found("fix-the-build"), Some("new"));
        assert_eq!(found("untitled"), None);
        assert_eq!(found("fix-the-build."), None);
    }
}
