//! Importing sessions started in Pi outside the app, as `hal.pi` threads.
//!
//! Pi keeps each session as a JSON-lines file under
//! `~/.pi/agent/sessions/--<folder>--/`: a header, then entries that form a
//! tree by `id`/`parentId`. Listing runs [`LIST_SCRIPT`], which prints each
//! file's header, first user message and last name; loading reads one file
//! whole with `cat`. Both only read: Pi's files are never changed or moved.
//! The thread's first message forks the session (`--fork`), as the app does
//! for every import, so Pi's copy stays as it was.
//!
//! An import shows the active branch (from the last entry back to the
//! root), as Pi would resume it. Compactions show as a notice, with the
//! messages before them; entries of other kinds are skipped.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    import::{Conversation, Item, Offer, Tool, TurnEnd},
    json::Value,
    util::parse_iso_secs,
};

use crate::{
    ID,
    session::{content_text, object, tool},
};

/// What the import window groups our offers under.
pub const SOURCE: &str = "Pi";

/// Prints, for each session file under `$1`, a line `F<tab><mtime><tab><path>`,
/// then its header (`H`), its first user message (`U`), its last name (`N`)
/// and its last model change (`M`), each after its letter and a tab.
pub const LIST_SCRIPT: &str = r#"
T=$(printf '\t')
for f in "$1"/*/*.jsonl; do
  [ -s "$f" ] || continue
  m=$(stat -f %m "$f" 2>/dev/null || stat -c %Y "$f" 2>/dev/null || echo 0)
  printf 'F\t%s\t%s\n' "$m" "$f"
  head -n 1 "$f" | sed "s/^/H$T/"
  grep -m 1 '"role":"user"' "$f" | sed "s/^/U$T/"
  grep '"type":"session_info"' "$f" | tail -n 1 | sed "s/^/N$T/"
  grep '"type":"model_change"' "$f" | tail -n 1 | sed "s/^/M$T/"
done
"#;

fn text_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// A user message's text, from its entry.
fn user_text(entry: &Value) -> String {
    content_text(entry.get("message").and_then(|m| m.get("content")))
}

/// A `model_change` entry's model, as our model values say it.
fn model_of(entry: &Value) -> Option<String> {
    Some(format!("{}/{}", text_of(entry, "provider")?, text_of(entry, "modelId")?))
}

/// The first line of `text`, at most `max` characters.
fn first_line(text: &str, max: usize) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(max)
        .collect()
}

/// The offers in [`LIST_SCRIPT`]'s output: sessions with a header and a
/// user message, newest first, but for the sessions our threads have used
/// (`ours`: a moved thread's old one, a copy made on the way). The offer id
/// is the file's path.
pub fn offers(output: &str, ours: &BTreeSet<String>) -> Vec<Offer> {
    #[derive(Default)]
    struct Found {
        updated: u64,
        path: String,
        header: Option<Value>,
        user: Option<Value>,
        name: Option<String>,
        model: Option<String>,
    }
    let mut found: Vec<Found> = Vec::new();
    for line in output.lines() {
        let Some((kind, rest)) = line.split_once('\t') else { continue };
        if kind == "F" {
            let (updated, path) = rest.split_once('\t').unwrap_or(("0", rest));
            found.push(Found {
                updated: updated.trim().parse().unwrap_or_default(),
                path: path.to_owned(),
                ..Found::default()
            });
            continue;
        }
        let Some(file) = found.last_mut() else { continue };
        let value = Value::parse(rest);
        match kind {
            "H" => file.header = value.filter(|h| text_of(h, "type") == Some("session")),
            "U" => file.user = value,
            "N" => file.name = value.as_ref().and_then(|n| text_of(n, "name")).map(str::to_owned),
            "M" => file.model = value.as_ref().and_then(model_of),
            _ => {}
        }
    }
    let mut offers: Vec<Offer> = found
        .into_iter()
        .filter_map(|f| {
            let header = f.header?;
            let preview = user_text(&f.user?);
            let id = text_of(&header, "id").filter(|id| !ours.contains(*id))?.to_owned();
            let title = f
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| first_line(&preview, 80))
                .trim()
                .to_owned();
            Some(Offer {
                source: SOURCE.into(),
                title: if title.is_empty() { id.clone() } else { title },
                preview: preview.chars().take(300).collect(),
                cwd: text_of(&header, "cwd").unwrap_or_default().to_owned(),
                created: text_of(&header, "timestamp").and_then(parse_iso_secs).unwrap_or_default(),
                updated: f.updated,
                session: Some(id),
                detail: f.model.unwrap_or_default(),
                id: f.path,
            })
        })
        .collect();
    offers.sort_by_key(|o| std::cmp::Reverse(o.updated));
    offers
}

/// The entries on the active branch, oldest first: from the last entry
/// back to the root by `parentId`. Entries without ids (version 1) are a
/// line already.
fn active_branch(entries: Vec<Value>) -> Vec<Value> {
    let ids: BTreeMap<&str, usize> =
        entries.iter().enumerate().filter_map(|(ix, e)| Some((text_of(e, "id")?, ix))).collect();
    let Some(mut at) = entries.iter().rposition(|e| text_of(e, "id").is_some()) else {
        return entries;
    };
    let mut path = vec![at];
    // At most every entry once: a loop in a broken file ends it.
    while path.len() < entries.len()
        && let Some(&parent) = text_of(&entries[at], "parentId").and_then(|p| ids.get(p))
    {
        path.push(parent);
        at = parent;
    }
    let mut entries: Vec<Option<Value>> = entries.into_iter().map(Some).collect();
    path.iter().rev().filter_map(|&ix| entries[ix].take()).collect()
}

/// End the turn the transcript is in, if one is.
fn end_turn(items: &mut Vec<Item>, error: bool) {
    if items.last().is_some_and(|i| !matches!(i, Item::TurnEnd(_))) {
        let subtype = if error { "error" } else { "success" };
        items.push(Item::TurnEnd(TurnEnd {
            error,
            subtype: Some(subtype.into()),
            ..TurnEnd::default()
        }));
    }
}

/// An assistant message's blocks, as items; its tool calls go in `tools`
/// by id, for their results.
fn assistant(message: &Value, items: &mut Vec<Item>, tools: &mut BTreeMap<String, usize>) {
    for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
        let text = |key| text_of(block, key).unwrap_or_default().to_owned();
        match text_of(block, "type").unwrap_or_default() {
            "text" => items.push(Item::Assistant(text("text"))),
            "thinking" => items.push(Item::Thinking(text("thinking"))),
            "toolCall" => {
                let call = text("id");
                let (name, input) =
                    tool(&text("name"), block.get("arguments").unwrap_or(&Value::Null));
                tools.insert(call.clone(), items.len());
                items.push(Item::Tool(Tool { id: call, name, input, ..Tool::default() }));
            }
            _ => {}
        }
    }
}

/// Read session file `path` (its text) as a thread to import.
pub fn conversation(path: &str, text: &str) -> Result<Conversation, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty()).map(Value::parse);
    let header = lines
        .next()
        .flatten()
        .filter(|h| text_of(h, "type") == Some("session"))
        .ok_or("This isn't a Pi session file (it has no session header).")?;
    let id = text_of(&header, "id").ok_or("This Pi session file names no session id.")?.to_owned();
    let cwd = text_of(&header, "cwd").ok_or("This Pi session file names no folder.")?.to_owned();
    let mut items = Vec::new();
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    let (mut model, mut effort, mut name) = (None, None, None);
    let mut error = false;
    let mut updated = None;
    for entry in active_branch(lines.flatten().collect()) {
        let at = text_of(&entry, "timestamp").and_then(parse_iso_secs);
        updated = updated.max(at);
        match text_of(&entry, "type").unwrap_or_default() {
            "model_change" => model = model_of(&entry).or(model),
            "thinking_level_change" => {
                effort = text_of(&entry, "thinkingLevel").map(str::to_owned);
            }
            "session_info" => name = text_of(&entry, "name").map(str::to_owned),
            "compaction" => items.push(Item::Notice { text: "Compacted".into(), error: false }),
            "message" => {
                let message = entry.get("message").unwrap_or(&Value::Null);
                match text_of(message, "role").unwrap_or_default() {
                    "user" => {
                        end_turn(&mut items, error);
                        error = false;
                        items.push(Item::User(user_text(&entry)));
                    }
                    "assistant" => {
                        let stop = text_of(message, "stopReason");
                        error = matches!(stop, Some("error" | "aborted"));
                        assistant(message, &mut items, &mut tools);
                    }
                    "toolResult" => {
                        let call = text_of(message, "toolCallId").unwrap_or_default();
                        if let Some(Item::Tool(t)) =
                            tools.get(call).and_then(|&ix| items.get_mut(ix))
                        {
                            t.output = Some(content_text(message.get("content")));
                            t.error = message.get("isError").and_then(Value::as_bool) == Some(true);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if !items.iter().any(|i| matches!(i, Item::User(_))) {
        return Err("There's nothing in this Pi session to import.".into());
    }
    end_turn(&mut items, error);
    let created = text_of(&header, "timestamp").and_then(parse_iso_secs);
    let title = name.filter(|n| !n.trim().is_empty()).or_else(|| {
        items
            .iter()
            .find_map(|i| if let Item::User(t) = i { Some(first_line(t, 80)) } else { None })
    });
    let state = object([
        ("cwd", Value::String(cwd.clone())),
        ("session_file", Value::String(path.to_owned())),
        ("session_id", Value::String(id.clone())),
    ]);
    Ok(Conversation {
        title,
        cwd,
        created,
        updated: updated.or(created),
        model,
        effort,
        provider: Some(ID.into()),
        session: Some(id),
        session_state: Some(state),
        items,
        ..Conversation::default()
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// A made-up Pi session: two branches from the first reply (the second,
    /// written last, is active), a tool call, a compaction, a name, and an
    /// entry of a kind we don't know.
    const TREE: &str = r#"{"type":"session","version":3,"id":"s-1","timestamp":"2026-11-27T15:00:37.000Z","cwd":"/work/example-app"}
{"type":"model_change","id":"m1","parentId":null,"provider":"example-backend","modelId":"example-small"}
{"type":"thinking_level_change","id":"t1","parentId":"m1","thinkingLevel":"high"}
{"type":"message","id":"sys","parentId":"t1","message":{"role":"system","content":""}}
{"type":"message","id":"u1","parentId":"sys","message":{"role":"user","content":[{"type":"text","text":"List the files"}]}}
{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Use ls."},{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}}],"stopReason":"toolUse"}}
{"type":"message","id":"r1","parentId":"a1","message":{"role":"toolResult","toolCallId":"c1","content":[{"type":"text","text":"a.rs"}],"isError":false}}
{"type":"message","id":"a2","parentId":"r1","message":{"role":"assistant","content":[{"type":"text","text":"One file."}],"stopReason":"stop"}}
{"type":"message","id":"u2","parentId":"a2","message":{"role":"user","content":"The old branch"}}
{"type":"message","id":"a3","parentId":"u2","message":{"role":"assistant","content":[{"type":"text","text":"Left behind."}],"stopReason":"stop"}}
{"type":"compaction","id":"k1","parentId":"a2","summary":"Listed files.","firstKeptEntryId":"a2","tokensBefore":900}
{"type":"future_kind","id":"x1","parentId":"k1","data":{}}
not json at all
{"type":"session_info","id":"n1","parentId":"x1","name":"Files"}
{"type":"message","id":"u3","parentId":"n1","message":{"role":"user","content":"Now delete it"}}
{"type":"message","id":"a4","parentId":"u3","timestamp":"2026-11-27T16:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Can't."}],"stopReason":"error"}}"#;

    #[test]
    fn the_active_branch_is_imported_with_tools_and_compactions() {
        let c = conversation("/s/t_s-1.jsonl", TREE).unwrap();
        assert_eq!(
            c.items,
            [
                Item::User("List the files".into()),
                Item::Thinking("Use ls.".into()),
                Item::Tool(Tool {
                    id: "c1".into(),
                    name: "Bash".into(),
                    input: Value::parse(r#"{"command":"ls"}"#).unwrap(),
                    output: Some("a.rs".into()),
                    ..Tool::default()
                }),
                Item::Assistant("One file.".into()),
                Item::Notice { text: "Compacted".into(), error: false },
                Item::TurnEnd(TurnEnd { subtype: Some("success".into()), ..TurnEnd::default() }),
                Item::User("Now delete it".into()),
                Item::Assistant("Can't.".into()),
                Item::TurnEnd(TurnEnd {
                    error: true,
                    subtype: Some("error".into()),
                    ..TurnEnd::default()
                }),
            ]
        );
        assert_eq!(c.title.as_deref(), Some("Files"));
        assert_eq!(c.cwd, "/work/example-app");
        assert_eq!(c.model.as_deref(), Some("example-backend/example-small"));
        assert_eq!(c.effort.as_deref(), Some("high"));
        assert_eq!((c.provider.as_deref(), c.session.as_deref()), (Some(ID), Some("s-1")));
        assert_eq!(c.created, Some(1_795_791_637));
        assert_eq!(c.updated, Some(1_795_795_200), "the branch's last entry");
        assert_eq!(
            c.session_state.unwrap().to_string(),
            r#"{"cwd":"/work/example-app","session_file":"/s/t_s-1.jsonl","session_id":"s-1"}"#
        );
    }

    #[test]
    fn a_line_without_ids_and_a_folder_that_is_gone_still_import() {
        let text = r#"{"type":"session","id":"s-0","cwd":"/gone/folder"}
{"type":"message","message":{"role":"user","content":"hi"}}
{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}"#;
        let c = conversation("/s/x.jsonl", text).unwrap();
        assert_eq!(c.cwd, "/gone/folder", "the app deals with a missing folder");
        assert_eq!(c.title.as_deref(), Some("hi"));
        assert_eq!(c.items.len(), 3);
    }

    #[test]
    fn empty_broken_and_wordless_files_say_why() {
        for (text, why) in [
            ("", "no session header"),
            ("garbage\n{}", "no session header"),
            (r#"{"type":"message","id":"u"}"#, "no session header"),
            (r#"{"type":"session","cwd":"/w"}"#, "no session id"),
            (r#"{"type":"session","id":"s"}"#, "no folder"),
            (r#"{"type":"session","id":"s","cwd":"/w"}"#, "nothing in this Pi session"),
        ] {
            let err = conversation("/s/x.jsonl", text).unwrap_err();
            assert!(err.contains(why), "{text:?}: {err}");
        }
    }

    /// The list script over made-up files: one offer per session with a user
    /// message, named or titled by its first message, newest first, each
    /// naming its session (so one already imported isn't listed again).
    #[test]
    fn the_list_offers_each_session_once() {
        let root = std::env::temp_dir().join(format!("hal-pi-import-{}", std::process::id()));
        let group = root.join("--work-example-app--");
        std::fs::create_dir_all(&group).unwrap();
        std::fs::write(group.join("1_s-1.jsonl"), TREE).unwrap();
        let other = r#"{"type":"session","id":"s-2","timestamp":"2026-11-28T10:00:00Z","cwd":"/work/other"}
{"type":"message","id":"u","parentId":null,"message":{"role":"user","content":"Fix the build\nplease"}}"#;
        std::fs::write(group.join("2_s-2.jsonl"), other).unwrap();
        std::fs::write(group.join("3_empty.jsonl"), "").unwrap();
        std::fs::write(group.join("4_broken.jsonl"), "nope\n").unwrap();
        let wordless = r#"{"type":"session","id":"s-5","cwd":"/w"}"#;
        std::fs::write(group.join("5_s-5.jsonl"), wordless).unwrap();
        Command::new("touch")
            .args(["-t", "202601010000"])
            .arg(group.join("1_s-1.jsonl"))
            .status()
            .unwrap();
        let out =
            Command::new("/bin/sh").args(["-c", LIST_SCRIPT, "sh"]).arg(&root).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let offers = offers(&text, &BTreeSet::new());
        let got: Vec<(&str, &str, Option<&str>)> = offers
            .iter()
            .map(|o| (o.title.as_str(), o.cwd.as_str(), o.session.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("Fix the build", "/work/other", Some("s-2")),
                ("Files", "/work/example-app", Some("s-1")),
            ]
        );
        assert_eq!(offers[0].id, group.join("2_s-2.jsonl").to_str().unwrap());
        assert_eq!(offers[0].preview, "Fix the build\nplease");
        assert_eq!(offers[1].preview, "List the files");
        assert_eq!(offers[0].created, 1_795_860_000);
        assert!(offers[0].updated > offers[1].updated);
        assert_eq!(
            (offers[0].detail.as_str(), offers[1].detail.as_str()),
            ("", "example-backend/example-small")
        );
        // Sessions our threads used (a moved one's old session) aren't offered.
        let ours: BTreeSet<String> = ["s-1".to_owned()].into();
        let left: Vec<String> = super::offers(&text, &ours).into_iter().map(|o| o.title).collect();
        assert_eq!(left, ["Fix the build"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
