//! Convert app-server CLI history into the host's importer format.
use crate::{
    ID,
    rpc::{self, str_field},
};
use hal_sdk::{
    import::{Conversation, Item, Offer, Tool, TurnEnd},
    json::Value,
};

use crate::rpc::u64_field;

pub fn offer(thread: &Value) -> Option<Offer> {
    let id = str_field(thread, "id")?;
    let preview = str_field(thread, "preview").unwrap_or_default();
    Some(Offer {
        source: "Codex".into(),
        title: str_field(thread, "name").filter(|v| !v.trim().is_empty()).unwrap_or_else(|| {
            preview.lines().next().filter(|v| !v.is_empty()).unwrap_or(&id).to_owned()
        }),
        preview,
        cwd: str_field(thread, "cwd")?,
        created: u64_field(thread, "createdAt").unwrap_or_default(),
        updated: u64_field(thread, "updatedAt").unwrap_or_default(),
        detail: str_field(thread, "model").unwrap_or_default(),
        session: Some(id.clone()),
        id,
    })
}

pub fn conversation(thread: &Value) -> Option<Conversation> {
    let offer = offer(thread)?;
    Some(Conversation {
        title: Some(offer.title),
        cwd: offer.cwd,
        created: Some(offer.created),
        updated: Some(offer.updated),
        provider: Some(ID.into()),
        session: offer.session,
        model: str_field(thread, "model"),
        effort: str_field(thread, "reasoningEffort"),
        ..Default::default()
    })
}

pub fn append(turn: &Value, items: &mut Vec<Item>) {
    for item in turn.get("items").and_then(Value::as_array).into_iter().flatten() {
        let row = match item.get("type").and_then(Value::as_str) {
            Some("userMessage") => Item::User(
                item.get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| {
                        str_field(v, "text")
                            .or_else(|| str_field(v, "name"))
                            .or_else(|| str_field(v, "type").map(|t| format!("[{t}]")))
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Some("agentMessage" | "plan") => {
                Item::Assistant(str_field(item, "text").unwrap_or_default())
            }
            Some("reasoning") => {
                let parts = |key| {
                    item.get(key)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                let summary = parts("summary");
                Item::Thinking(if summary.is_empty() { parts("content") } else { summary })
            }
            _ => {
                let Some((name, input)) = rpc::tool(item) else { continue };
                let result = rpc::tool_result(item);
                Item::Tool(Tool {
                    id: str_field(item, "id").unwrap_or_default(),
                    name,
                    input,
                    error: result.as_ref().is_some_and(|r| r.is_error),
                    output: result.map(|r| r.content),
                    ..Default::default()
                })
            }
        };
        items.push(row);
    }
    if let Some(status) = str_field(turn, "status").filter(|s| s != "inProgress") {
        items.push(Item::TurnEnd(TurnEnd {
            error: status != "completed",
            subtype: Some(status),
            duration_ms: u64_field(turn, "durationMs"),
            ..Default::default()
        }));
    }
}
