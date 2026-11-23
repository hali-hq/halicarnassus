//! A Claude Code transcript (`<config>/projects/<folder>/<session>.jsonl`) as
//! import items.
//!
//! The file is one JSON record per line, appended as the session goes. Each
//! record names its parent (`parentUuid`), so a rewound or edited
//! conversation leaves branches behind: the conversation is the chain that
//! ends at the last record, plus tool results run in parallel (each hangs off
//! the call it answers). A compaction starts a new chain whose first record
//! points back with `logicalParentUuid`.
//!
//! Most records are bookkeeping (API requests, file snapshots, hook output):
//! only `user`, `assistant` and a few `system` records are read whole; the
//! rest only for their place in the chain, found without parsing the line.
//! Feed the file in chunks with [`Reader::feed`]: it can be tens of MB.

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    import::{Item, Tool, TurnEnd},
    json::Value,
};

use crate::time;

/// The most of a tool's output kept.
const MAX_OUTPUT: usize = 64 * 1024;

#[derive(Default)]
pub struct Reader {
    records: Vec<Rec>,
    /// The line not finished yet.
    partial: Vec<u8>,
}

struct Rec {
    uuid: String,
    parent: Option<String>,
    /// A compaction's link back to what came before it.
    logical: Option<String>,
    /// Unix milliseconds.
    at: Option<u64>,
    body: Body,
}

enum Body {
    /// Only its place in the chain matters.
    Link,
    User {
        content: Value,
        meta: bool,
    },
    Assistant(Value),
    AutoCompacted,
}

impl Body {
    fn counts(&self) -> bool {
        !matches!(self, Body::Link)
    }

    /// For a reply: the API message it's (a block of).
    fn message_id(&self) -> Option<&str> {
        match self {
            Body::Assistant(message) => message.get("id").and_then(Value::as_str),
            _ => None,
        }
    }
}

/// What the transcript says, besides its items.
#[derive(Default, Debug, PartialEq)]
pub struct Read {
    pub items: Vec<Item>,
    /// The model of its last reply.
    pub model: Option<String>,
}

impl Reader {
    /// The next part of the file.
    pub fn feed(&mut self, chunk: &[u8]) {
        self.partial.extend_from_slice(chunk);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let rest = self.partial.split_off(end + 1);
        let lines = std::mem::replace(&mut self.partial, rest);
        for line in lines.split(|&b| b == b'\n') {
            if !line.is_empty() {
                self.line(&String::from_utf8_lossy(line));
            }
        }
    }

    fn line(&mut self, line: &str) {
        if line.contains("\"isSidechain\":true") {
            return;
        }
        let ty = top_type(line);
        let whole = matches!(ty, Some("user" | "assistant"))
            || (ty == Some("system") && line.contains("\"compact_boundary\""));
        if !whole {
            // Only its place in the chain.
            if let Some(uuid) = quick_field(line, "uuid") {
                self.records.push(Rec {
                    uuid,
                    parent: quick_field(line, "parentUuid"),
                    logical: quick_field(line, "logicalParentUuid"),
                    at: None,
                    body: Body::Link,
                });
            }
            return;
        }
        let Some(v) = Value::parse(line) else { return };
        let s = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| v.get(key).and_then(Value::as_bool).unwrap_or(false);
        let Some(uuid) = s("uuid") else { return };
        let body = match ty {
            Some("user") if flag("isCompactSummary") => Body::Link,
            Some("user") => Body::User {
                content: v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .cloned()
                    .unwrap_or_default(),
                meta: flag("isMeta") || flag("isVisibleInTranscriptOnly"),
            },
            Some("assistant") => v
                .get("message")
                .cloned()
                .map_or(Body::Link, Body::Assistant),
            _ => {
                let auto = v
                    .get("compactMetadata")
                    .and_then(|m| m.get("trigger"))
                    .and_then(Value::as_str)
                    == Some("auto");
                if auto {
                    Body::AutoCompacted
                } else {
                    Body::Link
                }
            }
        };
        self.records.push(Rec {
            uuid,
            parent: s("parentUuid"),
            logical: s("logicalParentUuid"),
            at: s("timestamp").as_deref().and_then(time::parse_iso_ms),
            body,
        });
    }

    /// The conversation, once the whole file is fed.
    pub fn finish(mut self) -> Read {
        if !self.partial.is_empty() {
            let last = std::mem::take(&mut self.partial);
            self.line(&String::from_utf8_lossy(&last));
        }
        let included = self.chain();
        let mut out = Builder::default();
        for (ix, rec) in self.records.iter().enumerate() {
            if included.contains(&ix) {
                out.record(rec);
            }
        }
        out.finish()
    }

    /// Which records make up the conversation: the chain ending at the
    /// last one that counts, and what parallel tool calls left beside it.
    /// One reply's blocks are records in a row, and each call's result hangs
    /// off its call, so the chain goes through only the result the
    /// conversation went on from: the reply's other blocks, and their
    /// results, are beside it.
    fn chain(&self) -> HashSet<usize> {
        let by_uuid: HashMap<&str, usize> = self
            .records
            .iter()
            .enumerate()
            .map(|(ix, r)| (r.uuid.as_str(), ix))
            .collect();
        let mut chain = HashSet::new();
        let mut at = self.records.iter().rposition(|r| r.body.counts());
        while let Some(ix) = at {
            if !chain.insert(ix) {
                break;
            }
            let rec = &self.records[ix];
            at = rec
                .parent
                .as_deref()
                .or(rec.logical.as_deref())
                .and_then(|p| by_uuid.get(p).copied());
        }
        let replies: HashSet<&str> = chain
            .iter()
            .filter_map(|&ix| self.records[ix].body.message_id())
            .collect();
        // In file order, so a call is in before its result is looked at.
        for (ix, rec) in self.records.iter().enumerate() {
            if chain.contains(&ix) {
                continue;
            }
            let beside = match &rec.body {
                Body::Assistant(_) => rec.body.message_id().is_some_and(|id| replies.contains(id)),
                Body::User { content, .. } => {
                    has_tool_result(content)
                        && rec
                            .parent
                            .as_deref()
                            .and_then(|p| by_uuid.get(p))
                            .is_some_and(|p| chain.contains(p))
                }
                _ => false,
            };
            if beside {
                chain.insert(ix);
            }
        }
        chain
    }
}

/// The record's own `type`. Nested objects have types too (`message`,
/// content blocks), so only the top level counts.
fn top_type(line: &str) -> Option<&str> {
    top_raw(line, "type")
}

/// A string field of the record itself (not of an object inside it, which
/// may have its own `uuid` or `cwd`), unescaped, found without parsing the
/// line: for records not worth parsing, and for a listing.
pub fn quick_field(line: &str, key: &str) -> Option<String> {
    let raw = top_raw(line, key)?;
    if raw.contains('\\') {
        Value::parse(&format!("\"{raw}\"")).and_then(|v| v.as_str().map(str::to_owned))
    } else {
        Some(raw.to_owned())
    }
}

/// A top-level string field as written (still escaped).
fn top_raw<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let bytes = line.as_bytes();
    let key = format!("\"{key}\":\"");
    let key = key.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let at_key = depth == 1 && bytes[i..].starts_with(key);
                // Skip to this string's end: the value's when it's the key.
                let from = if at_key { i + key.len() } else { i + 1 };
                let end = string_end(bytes, from)?;
                if at_key {
                    return line.get(from..end);
                }
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Where the string whose text starts at `from` ends (its closing quote).
fn string_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(from) {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return Some(i),
            _ => {}
        }
    }
    None
}

fn has_tool_result(content: &Value) -> bool {
    content
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| block_type(b) == Some("tool_result")))
}

fn block_type(block: &Value) -> Option<&str> {
    block.get("type").and_then(Value::as_str)
}

/// Turns the chain's records into items.
#[derive(Default)]
struct Builder {
    items: Vec<Item>,
    /// Tool calls by id: where they are in `items`.
    tools: HashMap<String, usize>,
    model: Option<String>,
    /// The turn under way: when its prompt came, when it last did anything,
    /// whether it did anything, and whether it was interrupted.
    turn_start: Option<u64>,
    turn_last: Option<u64>,
    turn_busy: bool,
    interrupted: bool,
    /// The message id of the last assistant text, to join its blocks.
    last_text_message: Option<String>,
}

impl Builder {
    fn record(&mut self, rec: &Rec) {
        match &rec.body {
            Body::Link => {}
            Body::AutoCompacted => self.items.push(Item::Notice {
                text: "Context compacted automatically.".into(),
                error: false,
            }),
            Body::User { content, meta } => self.user(content, *meta, rec.at),
            Body::Assistant(message) => self.assistant(message, rec.at),
        }
    }

    fn user(&mut self, content: &Value, meta: bool, at: Option<u64>) {
        let mut texts = Vec::new();
        match content {
            Value::String(text) => texts.push(text.clone()),
            Value::Array(blocks) => {
                for block in blocks {
                    match block_type(block) {
                        Some("tool_result") => self.tool_result(block, at),
                        Some("text") => texts
                            .extend(block.get("text").and_then(Value::as_str).map(str::to_owned)),
                        Some("image") => texts.push("[image]".into()),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if meta || texts.is_empty() {
            return;
        }
        let text = texts.join("\n\n");
        match classify(&text) {
            Said::Prompt(prompt) => {
                self.end_turn();
                self.turn_start = at;
                self.turn_last = at;
                self.items.push(Item::User(prompt));
            }
            Said::Output(output) => self.items.push(Item::Notice {
                text: output,
                error: false,
            }),
            Said::Interrupted => {
                self.interrupted = true;
                self.turn_last = at.or(self.turn_last);
            }
            Said::Nothing => {}
        }
    }

    fn tool_result(&mut self, block: &Value, at: Option<u64>) {
        let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
            return;
        };
        let Some(&ix) = self.tools.get(id) else {
            return;
        };
        if let Item::Tool(tool) = &mut self.items[ix] {
            tool.output = Some(clip(flatten(block.get("content"))));
            tool.error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        }
        self.turn_last = at.or(self.turn_last);
    }

    fn assistant(&mut self, message: &Value, at: Option<u64>) {
        let id = message.get("id").and_then(Value::as_str).map(str::to_owned);
        if let Some(model) = message.get("model").and_then(Value::as_str)
            && !model.starts_with('<')
        {
            self.model = Some(model.to_owned());
        }
        let blocks = message
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in &blocks {
            match block_type(block) {
                Some("text") => {
                    let text = block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if text.trim().is_empty() {
                        continue;
                    }
                    // One message's text blocks read as one reply.
                    if id.is_some()
                        && self.last_text_message == id
                        && let Some(Item::Assistant(last)) = self.items.last_mut()
                    {
                        last.push_str("\n\n");
                        last.push_str(text);
                    } else {
                        self.items.push(Item::Assistant(text.to_owned()));
                    }
                    self.last_text_message.clone_from(&id);
                }
                Some("thinking") => {
                    let text = block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !text.trim().is_empty() {
                        self.items.push(Item::Thinking(text.to_owned()));
                        self.last_text_message = None;
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Tool")
                        .to_owned();
                    self.tools.insert(id.clone(), self.items.len());
                    self.items.push(Item::Tool(Tool {
                        id,
                        name,
                        input: block.get("input").cloned().unwrap_or_default(),
                        ..Tool::default()
                    }));
                    self.last_text_message = None;
                }
                _ => {}
            }
        }
        self.turn_busy = true;
        self.turn_last = at.or(self.turn_last);
    }

    /// Close the turn under way, if it did anything.
    fn end_turn(&mut self) {
        if self.turn_busy || self.interrupted {
            let duration_ms = self
                .turn_start
                .zip(self.turn_last)
                .map(|(a, b)| b.saturating_sub(a));
            self.items.push(Item::TurnEnd(TurnEnd {
                error: self.interrupted,
                subtype: self
                    .interrupted
                    .then(|| "error_during_execution".to_owned()),
                duration_ms,
                ..TurnEnd::default()
            }));
        }
        self.turn_busy = false;
        self.interrupted = false;
        self.last_text_message = None;
    }

    fn finish(mut self) -> Read {
        self.end_turn();
        Read {
            items: self.items,
            model: self.model,
        }
    }
}

/// What a user record's text is.
#[derive(Debug, PartialEq)]
enum Said {
    /// Something the user said or ran (`/compact`).
    Prompt(String),
    /// A command's output, shown as a notice.
    Output(String),
    Interrupted,
    /// Context the CLI added (reminders, caveats).
    Nothing,
}

fn classify(text: &str) -> Said {
    let trimmed = text.trim();
    if trimmed.starts_with("[Request interrupted by user") {
        return Said::Interrupted;
    }
    if let Some(name) = between(trimmed, "<command-name>", "</command-name>") {
        let args = between(trimmed, "<command-args>", "</command-args>").unwrap_or_default();
        let name = if name.starts_with('/') {
            name.to_owned()
        } else {
            format!("/{name}")
        };
        return Said::Prompt(if args.trim().is_empty() {
            name
        } else {
            format!("{name} {}", args.trim())
        });
    }
    if let Some(command) = between(trimmed, "<bash-input>", "</bash-input>") {
        return Said::Prompt(format!("!{command}"));
    }
    for tag in ["local-command-stdout", "bash-stdout", "bash-stderr"] {
        if let Some(output) = between(trimmed, &format!("<{tag}>"), &format!("</{tag}>")) {
            let output = output.trim();
            return if output.is_empty() {
                Said::Nothing
            } else {
                Said::Output(output.to_owned())
            };
        }
    }
    if trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<system-reminder>")
        || trimmed.starts_with("<task-notification>")
        || trimmed.is_empty()
    {
        return Said::Nothing;
    }
    Said::Prompt(text.to_owned())
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let end = start + text[start..].find(close)?;
    Some(&text[start..end])
}

/// A tool result's content: a string, or blocks of text and images.
fn flatten(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| match block_type(b) {
                Some("text") => b.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image") => Some("[image]".to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn clip(mut text: String) -> String {
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (cut short on import)");
    }
    text
}

/// The first thing the user said, from the start of a transcript: for a
/// listing, before the whole file is read.
pub fn first_prompt(line: &str) -> Option<String> {
    if top_type(line) != Some("user")
        || line.contains("\"isMeta\":true")
        || line.contains("\"isSidechain\":true")
    {
        return None;
    }
    let v = Value::parse(line)?;
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .find(|b| block_type(b) == Some("text"))?
            .get("text")?
            .as_str()?
            .to_owned(),
        _ => return None,
    };
    match classify(&text) {
        Said::Prompt(p) => Some(p),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[&str]) -> Read {
        let mut reader = Reader::default();
        let text = lines.join("\n");
        // Feed in odd pieces, as files arrive in chunks.
        for chunk in text.as_bytes().chunks(7) {
            reader.feed(chunk);
        }
        reader.finish()
    }

    const PROMPT: &str = r#"{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"Fix the bug"},"uuid":"u1","timestamp":"2026-11-02T16:54:41.000Z","cwd":"/p"}"#;
    const THINK: &str = r#"{"parentUuid":"u1","type":"assistant","message":{"id":"m1","model":"claude-opus-5-5","content":[{"type":"thinking","thinking":"hmm"}]},"uuid":"a1","timestamp":"2026-11-02T16:54:42.000Z"}"#;
    const CALL1: &str = r#"{"parentUuid":"a1","type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/p/a"}}]},"uuid":"a2","timestamp":"2026-11-02T16:54:43.000Z"}"#;
    const CALL2: &str = r#"{"parentUuid":"a2","type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}}]},"uuid":"a3","timestamp":"2026-11-02T16:54:43.000Z"}"#;
    // Parallel results: the second hangs off the first call, off the chain.
    const RESULT2: &str = r#"{"parentUuid":"a3","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"x\ny","is_error":true}]},"uuid":"r2","timestamp":"2026-11-02T16:54:44.000Z"}"#;
    const RESULT1: &str = r#"{"parentUuid":"a2","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"contents"}]}]},"uuid":"r1","timestamp":"2026-11-02T16:54:44.000Z"}"#;
    const HOOK: &str = r#"{"parentUuid":"r1","type":"attachment","attachment":{"type":"hook","uuid":"nested"},"uuid":"h1"}"#;
    const REPLY: &str = r#"{"parentUuid":"h1","type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"Fixed."},{"type":"text","text":"Anything else?"}]},"uuid":"a4","timestamp":"2026-11-02T16:54:50.000Z"}"#;

    #[test]
    fn reads_a_turn_with_parallel_tools() {
        let read = read(&[PROMPT, THINK, CALL1, CALL2, RESULT2, RESULT1, HOOK, REPLY]);
        assert_eq!(read.model.as_deref(), Some("claude-opus-5-5"));
        let items = read.items;
        assert_eq!(items[0], Item::User("Fix the bug".into()));
        assert_eq!(items[1], Item::Thinking("hmm".into()));
        let Item::Tool(read_tool) = &items[2] else {
            panic!()
        };
        assert_eq!(read_tool.output.as_deref(), Some("contents"));
        let Item::Tool(bash) = &items[3] else {
            panic!()
        };
        assert!(bash.error && bash.output.as_deref() == Some("x\ny"));
        assert_eq!(items[4], Item::Assistant("Fixed.\n\nAnything else?".into()));
        assert!(
            matches!(&items[5], Item::TurnEnd(end) if end.duration_ms == Some(9000) && !end.error)
        );
        assert_eq!(items.len(), 6);
    }

    #[test]
    fn leaves_rewound_branches_out() {
        let abandoned = r#"{"parentUuid":"a4","type":"user","message":{"role":"user","content":"Old idea"},"uuid":"u2","timestamp":"2026-11-02T16:55:00.000Z"}"#;
        let old_reply = r#"{"parentUuid":"u2","type":"assistant","message":{"id":"m3","content":[{"type":"text","text":"Old answer"}]},"uuid":"a5"}"#;
        let retyped = r#"{"parentUuid":"a4","type":"user","message":{"role":"user","content":"New idea"},"uuid":"u3","timestamp":"2026-11-02T16:56:00.000Z"}"#;
        let new_reply = r#"{"parentUuid":"u3","type":"assistant","message":{"id":"m4","content":[{"type":"text","text":"New answer"}]},"uuid":"a6"}"#;
        let read = read(&[
            PROMPT,
            REPLY.replace("\"h1\"", "\"u1\"").as_str(),
            abandoned,
            old_reply,
            retyped,
            new_reply,
        ]);
        let said: Vec<&Item> = read
            .items
            .iter()
            .filter(|i| !matches!(i, Item::TurnEnd(_)))
            .collect();
        assert_eq!(
            said,
            vec![
                &Item::User("Fix the bug".into()),
                &Item::Assistant("Fixed.\n\nAnything else?".into()),
                &Item::User("New idea".into()),
                &Item::Assistant("New answer".into()),
            ]
        );
    }

    #[test]
    fn follows_compaction_back() {
        let boundary = r#"{"parentUuid":null,"logicalParentUuid":"a4","type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"auto"},"uuid":"c1"}"#;
        let summary = r#"{"parentUuid":"c1","type":"user","isCompactSummary":true,"message":{"role":"user","content":"Summary of before"},"uuid":"s1"}"#;
        let next = r#"{"parentUuid":"s1","type":"user","message":{"role":"user","content":"Go on"},"uuid":"u4"}"#;
        let read = read(&[
            PROMPT,
            REPLY.replace("\"h1\"", "\"u1\"").as_str(),
            boundary,
            summary,
            next,
        ]);
        let texts: Vec<String> = read
            .items
            .iter()
            .filter_map(|i| match i {
                Item::User(t) | Item::Assistant(t) => Some(t.clone()),
                Item::Notice { text, .. } => Some(format!("notice: {text}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                "Fix the bug",
                "Fixed.\n\nAnything else?",
                "notice: Context compacted automatically.",
                "Go on"
            ]
        );
    }

    #[test]
    fn commands_and_interruptions() {
        assert_eq!(
            classify(
                "<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args>keep the plan</command-args>"
            ),
            Said::Prompt("/compact keep the plan".into())
        );
        assert_eq!(
            classify("<local-command-stdout>Done</local-command-stdout>"),
            Said::Output("Done".into())
        );
        assert_eq!(
            classify("<local-command-stdout></local-command-stdout>"),
            Said::Nothing
        );
        assert_eq!(
            classify("<system-reminder>x</system-reminder>"),
            Said::Nothing
        );
        assert_eq!(
            classify("[Request interrupted by user for tool use]"),
            Said::Interrupted
        );
        assert_eq!(
            classify("<bash-input>ls</bash-input>"),
            Said::Prompt("!ls".into())
        );
        let interrupted = r#"{"parentUuid":"a1","type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]},"uuid":"i1"}"#;
        let read = read(&[PROMPT, THINK, interrupted]);
        assert!(matches!(read.items.last(), Some(Item::TurnEnd(end)) if end.error));
    }

    /// Reads real transcripts: `HAL_IMPORT_SAMPLES="a.jsonl b.jsonl" cargo
    /// test -p import real -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs transcripts on disk"]
    fn real_transcripts() {
        let paths = std::env::var("HAL_IMPORT_SAMPLES").unwrap_or_default();
        for path in paths.split_whitespace() {
            let bytes = std::fs::read(path).unwrap();
            let mut reader = Reader::default();
            for chunk in bytes.chunks(4 << 20) {
                reader.feed(chunk);
            }
            let read = reader.finish();
            let count = |f: fn(&Item) -> bool| read.items.iter().filter(|i| f(i)).count();
            let unanswered = read
                .items
                .iter()
                .filter(|i| matches!(i, Item::Tool(t) if t.output.is_none()))
                .count();
            println!(
                "{path}: {} items: {} user, {} assistant, {} tools ({unanswered} without output), {} turns, model {:?}",
                read.items.len(),
                count(|i| matches!(i, Item::User(_))),
                count(|i| matches!(i, Item::Assistant(_))),
                count(|i| matches!(i, Item::Tool(_))),
                count(|i| matches!(i, Item::TurnEnd(_))),
                read.model,
            );
            for item in read
                .items
                .iter()
                .filter(|i| matches!(i, Item::User(_)))
                .take(4)
            {
                if let Item::User(text) = item {
                    println!(
                        "    user: {}",
                        text.chars()
                            .take(100)
                            .collect::<String>()
                            .replace('\n', " ")
                    );
                }
            }
        }
    }

    #[test]
    fn finds_the_records_own_type() {
        assert_eq!(
            top_type(
                r#"{"message":{"type":"message","content":[{"type":"text"}]},"type":"assistant"}"#
            ),
            Some("assistant")
        );
        assert_eq!(
            top_type(r#"{"note":"\"type\":\"user\"","type":"attachment"}"#),
            Some("attachment")
        );
        assert_eq!(first_prompt(PROMPT).as_deref(), Some("Fix the bug"));
        // Nested keys don't count, and escaped quotes don't end a value.
        let line = r#"{"attachment":{"uuid":"nested","cwd":"/x"},"title":"Say \"hi\"","uuid":"top","cwd":"/p"}"#;
        assert_eq!(quick_field(line, "uuid").as_deref(), Some("top"));
        assert_eq!(quick_field(line, "cwd").as_deref(), Some("/p"));
        assert_eq!(quick_field(line, "title").as_deref(), Some("Say \"hi\""));
        assert_eq!(quick_field(line, "missing"), None);
        assert_eq!(first_prompt(THINK), None);
    }
}
