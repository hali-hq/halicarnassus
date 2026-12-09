//! Rich items and their details ([`proto::Feature::RichItems`],
//! [`proto::Feature::ItemDetail`]), as the Mac serves them: items carry a
//! revision, a tool output past [`proto::TEXT_LIMIT`] comes cut short, and
//! the whole of it is fetched in chunks.
//!
//! "Read the build logs" (`t-logs`, `seed`) has a 40 KB output, a 9 MB one
//! (past [`proto::MAX_DETAIL`]: it ends there) and a flaky one whose every
//! other fetch fails, for the retry, and a Write whose 33 KB input comes cut
//! short too.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash as _, Hasher as _};
use std::sync::atomic::{AtomicBool, Ordering};

use hal_remote_proto::{
    self as proto, DetailChunk, DetailPart, DetailRequest, Item, ItemKind, ItemMeta, Tool, ToolMeta,
};

/// The file the seeded Write writes.
const REPORT: &str = "notes/build-report.md";

/// The whole input of the seeded Write, as JSON (`None` for another tool).
fn whole_input(tool: &Tool) -> Option<String> {
    (tool.summary == REPORT).then(|| {
        let content = "## Step ok\nCache warm, 12 ms, nothing to rebuild.\n".repeat(700);
        serde_json::json!({ "file_path": REPORT, "content": content }).to_string()
    })
}

/// The seeded commands and how much they print.
const LOGS: [(&str, usize); 3] =
    [("cat build.log", 40 * 1024), ("cat huge.log", 9 * 1024 * 1024), ("cat flaky.log", 24 * 1024)];

/// Whether the next fetch of the flaky log fails.
static FLAKY: AtomicBool = AtomicBool::new(true);

/// The whole output of a seeded command (`None` for another tool).
fn whole_output(tool: &Tool) -> Option<String> {
    let (command, size) = LOGS.iter().find(|(command, _)| tool.summary == *command)?;
    let mut text = String::with_capacity(size + 64);
    let mut line = 0;
    while text.len() < *size {
        line += 1;
        let _ = writeln!(text, "{command}: line {line:>6} · step ok, cache warm, 12 ms");
    }
    text.truncate(*size);
    Some(text)
}

/// The seeded tool calls, their outputs cut short as the Mac sends them.
pub fn seeded_tools() -> Vec<Tool> {
    LOGS.iter()
        .map(|(command, _)| {
            let mut tool =
                crate::tool("Bash", command, &format!(r#"{{"command":"{command}"}}"#), "");
            let mut text = whole_output(&tool).unwrap_or_default();
            let truncated = proto::truncate(&mut text);
            tool.output = Some(proto::ToolOutput { text, error: false, truncated });
            tool
        })
        .chain(std::iter::once({
            let mut write = crate::tool("Write", REPORT, "", "Wrote notes/build-report.md");
            let mut input = whole_input(&write).unwrap_or_default();
            proto::truncate(&mut input);
            write.input = input;
            write
        }))
        .collect()
}

/// `items` as a connection granted rich items gets them: each with its
/// revision (here a hash of what it holds, so it changes when it does).
pub fn with_meta(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .map(|item| {
            let mut item = item.clone();
            let tool = match &item.kind {
                ItemKind::Tool(tool) => Some(ToolMeta {
                    input_bytes: whole_input(tool).map_or(tool.input.len(), |w| w.len()) as u64,
                    ..ToolMeta::default()
                }),
                _ => None,
            };
            let meta = ItemMeta { rev: rev(&item.kind), tool, ..ItemMeta::default() };
            item.meta = Some(Box::new(meta));
            item
        })
        .collect()
}

fn rev(kind: &ItemKind) -> u64 {
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(kind).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

/// A chunk of an item's detail, or why not.
pub fn chunk(items: &[Item], request: &DetailRequest) -> Result<DetailChunk, String> {
    let item = items.iter().find(|i| i.id == request.item).ok_or("No such item")?;
    if rev(&item.kind) != request.rev {
        return Err("That item changed: ask again".into());
    }
    let ItemKind::Tool(tool) = &item.kind else { return Err("Not a tool".into()) };
    let whole = match request.part {
        DetailPart::ToolInput => whole_input(tool).unwrap_or_else(|| tool.input.clone()),
        DetailPart::ToolOutput => {
            if tool.summary == "cat flaky.log"
                && request.offset == 0
                && FLAKY.fetch_xor(true, Ordering::Relaxed)
            {
                return Err("The log couldn't be read just now".into());
            }
            whole_output(tool)
                .or_else(|| tool.output.as_ref().map(|o| o.text.clone()))
                .unwrap_or_default()
        }
        DetailPart::SubSteps | DetailPart::Unknown => return Err("No such detail".into()),
    };
    let total = whole.len().min(proto::MAX_DETAIL);
    let start = usize::try_from(request.offset).map_err(|_| "Out of range")?;
    if start > total || !whole.is_char_boundary(start) {
        return Err("Out of range".into());
    }
    let mut end = (start + proto::DETAIL_CHUNK).min(total);
    while !whole.is_char_boundary(end) {
        end -= 1;
    }
    Ok(DetailChunk {
        item: item.id,
        rev: request.rev,
        part: request.part,
        offset: request.offset,
        text: whole[start..end].to_owned(),
        total: total as u64,
        truncated: whole.len() > proto::MAX_DETAIL,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seeded calls as items, with their revisions.
    fn items() -> Vec<Item> {
        let tools = seeded_tools().into_iter().enumerate();
        let items: Vec<Item> = tools
            .map(|(i, tool)| Item {
                id: i as u64 + 1,
                ix: i as u64,
                at: None,
                kind: ItemKind::Tool(tool),
                meta: None,
            })
            .collect();
        with_meta(&items)
    }

    /// Fetch item `id`'s whole output, chunk by chunk.
    fn fetch(items: &[Item], id: u64) -> Result<(String, bool), String> {
        let item = items.iter().find(|item| item.id == id).unwrap();
        let rev = item.meta.as_ref().unwrap().rev;
        let mut text = String::new();
        loop {
            let request = DetailRequest {
                thread: "t-logs".into(),
                item: id,
                rev,
                part: DetailPart::ToolOutput,
                offset: text.len() as u64,
            };
            let chunk = chunk(items, &request)?;
            text.push_str(&chunk.text);
            if chunk.done() {
                return Ok((text, chunk.truncated));
            }
        }
    }

    #[test]
    fn cut_outputs_come_whole_in_chunks_up_to_the_cap() {
        let items = items();
        let ItemKind::Tool(tool) = &items[0].kind else { panic!() };
        let inline = tool.output.as_ref().unwrap();
        assert!(inline.truncated && inline.text.len() <= proto::TEXT_LIMIT);
        let (whole, truncated) = fetch(&items, 1).unwrap();
        assert_eq!((whole.len(), truncated), (40 * 1024, false));
        assert!(whole.starts_with(&inline.text));
        let (huge, truncated) = fetch(&items, 2).unwrap();
        assert_eq!((huge.len(), truncated), (proto::MAX_DETAIL, true));
        // The flaky one fails, then loads.
        assert!(fetch(&items, 3).is_err());
        assert_eq!(fetch(&items, 3).unwrap().0.len(), 24 * 1024);
    }

    #[test]
    fn an_old_revision_is_refused() {
        let items = items();
        let request = DetailRequest {
            thread: "t-logs".into(),
            item: 1,
            rev: 1,
            part: DetailPart::ToolOutput,
            offset: 0,
        };
        assert!(chunk(&items, &request).is_err());
    }
}
