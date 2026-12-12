//! Context blocks shared by the desktop and phone conversation views.

/// A thread whose conversation the composer sent along with a message.
pub struct SentThread {
    pub ranges: Vec<std::ops::Range<usize>>,
    pub title: String,
    /// None in blocks written before they carried it.
    pub id: Option<String>,
}

/// Split the `<thread-context id="…" title="…">…</thread-context>` blocks the
/// composer appends for `@thread:` mentions off a user message, and drop the
/// `<mention-context …>` blocks it appends for what plugins offer.
pub fn split_thread_contexts(text: &str) -> (String, Vec<SentThread>) {
    const OPEN: &str = "<thread-context";
    let text = &without_mention_contexts(text);
    let mut rest = text.as_str();
    let mut kept = String::new();
    let mut threads = Vec::new();
    while let Some(start) = rest.find(OPEN) {
        let (before, from) = rest.split_at(start);
        let Some(len) = thread_context_len(from) else { break };
        let (block, after) = from.split_at(len);
        let header = block.split_once('>').map_or(block, |(h, _)| h);
        let attr = |name: &str| {
            header
                .split_once(&format!(" {name}=\""))
                .and_then(|(_, t)| t.split_once('"'))
                .map(|(t, _)| t.to_owned())
        };
        threads.push(SentThread {
            title: attr("title").unwrap_or_else(|| "Thread".into()),
            id: attr("id"),
            ranges: ranges(header),
        });
        kept.push_str(before);
        rest = after;
    }
    kept.push_str(rest);
    (kept.trim_end().to_owned(), threads)
}

/// The length of the `<thread-context …>` block `text` starts with, through
/// its closing tag; None if it isn't closed. Blocks nest: a mentioned
/// thread's own messages can carry blocks of theirs (the composer no longer
/// sends those, but older messages have them). So tags are matched by depth,
/// and only count where they start a line, as the composer writes them, not
/// where a tool call's summary quotes one.
fn thread_context_len(text: &str) -> Option<usize> {
    const CLOSE: &str = "</thread-context>";
    let mut depth = 0usize;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with("<thread-context ") {
            depth += 1;
        } else if line.starts_with(CLOSE) {
            if depth <= 1 {
                return Some(at + CLOSE.len());
            }
            depth -= 1;
        }
        at += line.len();
    }
    None
}

/// `text` without the `<mention-context …>…</mention-context>` blocks the
/// composer appends for mentions of what plugins offer (a task's
/// description, say): Claude reads them, the bubble doesn't show them.
fn without_mention_contexts(text: &str) -> String {
    const OPEN: &str = "\n\n<mention-context ";
    const CLOSE: &str = "</mention-context>";
    let mut rest = text;
    let mut kept = String::with_capacity(text.len());
    while let Some(start) = rest.find(OPEN) {
        let (before, from) = rest.split_at(start);
        let Some((_, after)) = from.split_once(CLOSE) else { break };
        kept.push_str(before);
        rest = after;
    }
    kept.push_str(rest);
    kept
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

/// Selected occurrences, as byte ranges within the visible message.
pub fn ranges(header: &str) -> Vec<std::ops::Range<usize>> {
    let Some((_, rest)) = header.split_once("ranges=\"") else { return Vec::new() };
    let Some((value, _)) = rest.split_once('"') else { return Vec::new() };
    value
        .split(',')
        .filter_map(|pair| {
            let (a, b) = pair.split_once('-')?;
            Some(a.parse().ok()?..b.parse().ok()?)
        })
        .collect()
}

pub struct SentIssue<'a> {
    pub token: &'a str,
    pub repo: &'a str,
    pub number: u64,
    pub title: String,
    pub closed: bool,
    pub url: &'a str,
    pub ranges: Vec<std::ops::Range<usize>>,
}

/// Issue blocks from the GitHub plugin, including older desktop messages.
pub fn issues(text: &str) -> Vec<SentIssue<'_>> {
    let mut out = Vec::new();
    for block in text.split("\n\n<mention-context ").skip(1) {
        let Some((header, content)) = block.split_once('>') else { continue };
        let attr = |name: &str| {
            header.split_once(&format!("{name}=\""))?.1.split_once('"').map(|(s, _)| s)
        };
        let Some(token) = attr("mention") else { continue };
        let Some(number) = token.strip_prefix("@issue:").and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Some(content) = content.split_once("</mention-context>").map(|(s, _)| s) else {
            continue;
        };
        let url = content
            .lines()
            .find(|line| line.starts_with("https://github.com/"))
            .unwrap_or_default();
        let repo = url
            .strip_prefix("https://github.com/")
            .and_then(|s| s.split_once("/issues/"))
            .map_or("", |(r, _)| r);
        let title = attr("title")
            .unwrap_or_default()
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        if !repo.is_empty() {
            out.push(SentIssue {
                token,
                repo,
                number,
                title,
                closed: attr("closed") == Some("true"),
                url,
                ranges: ranges(header),
            });
        }
    }
    out
}
