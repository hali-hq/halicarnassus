//! Importing Antigravity CLI conversations via ACP `session/list` and `session/load`.
//!
//! `session/load` replays a saved session's history as standard `session/update`
//! notifications (`user_message_chunk`, `agent_thought_chunk`,
//! `agent_message_chunk`, `tool_call`, `tool_call_update`, `plan`) before
//! answering with the session's metadata and `configOptions`. [`Replay`] folds
//! that stream into `hal_sdk::import::Item`s with native tool names and nested
//! subagent steps.

use std::collections::BTreeMap;

use hal_sdk::{
    import::{Conversation, Item, Offer, Step, Tool},
    json::Value,
};

use crate::acp::{self, str_field};

/// Source label shown in ⌘K *Import conversations…*.
pub const SOURCE: &str = "Antigravity";

/// Parse one page of `session/list`'s result into offers and an optional `nextCursor`.
pub fn list_page(result: &Value) -> (Vec<Offer>, Option<String>) {
    let offers = result
        .get("sessions")
        .and_then(Value::as_array)
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|s| {
                    let id = str_field(s, "sessionId").filter(|id| !id.is_empty())?;
                    let cwd = str_field(s, "cwd").unwrap_or_default();
                    let title = str_field(s, "title")
                        .map(|t| t.trim().to_owned())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| id.clone());
                    let updated = str_field(s, "updatedAt")
                        .as_deref()
                        .and_then(acp::parse_iso_secs)
                        .unwrap_or(0);
                    Some(Offer {
                        id: id.clone(),
                        source: SOURCE.into(),
                        title,
                        preview: String::new(),
                        cwd,
                        created: updated,
                        updated,
                        session: Some(id),
                        detail: String::new(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let next_cursor = str_field(result, "nextCursor").filter(|c| !c.is_empty());
    (offers, next_cursor)
}

/// Accumulates `session/update` notifications emitted during `session/load`.
#[derive(Default)]
pub struct Replay {
    items: Vec<Item>,
    /// Index of each emitted top-level tool call in `items`, by `toolCallId`.
    tool_index: BTreeMap<String, usize>,
    /// Launched `invoke_subagent` call ids, in order, for attaching child steps.
    subagents: Vec<String>,
    /// Child conversation id → parent `invoke_subagent` `toolCallId`.
    by_child: BTreeMap<String, String>,
    /// Child tool calls seen: full `<child>:<inner>` → (parent `tool_index`, step index).
    child_steps: BTreeMap<String, (usize, usize)>,
    /// Last session title seen in `session_info_update`.
    title: Option<String>,
}

impl Replay {
    /// Fold one `session/update` `update` object from `session/load`.
    pub fn push(&mut self, update: &Value) {
        let text = || update.get("content").and_then(|c| str_field(c, "text"));
        match str_field(update, "sessionUpdate").as_deref() {
            Some("user_message_chunk") => {
                if let Some(chunk) = text() {
                    self.push_text(ChunkKind::User, &chunk);
                }
            }
            Some("agent_thought_chunk") => {
                if let Some(chunk) = text() {
                    self.push_text(ChunkKind::Thinking, &chunk);
                }
            }
            Some("agent_message_chunk") => {
                if let Some(chunk) = text() {
                    self.push_text(ChunkKind::Assistant, &chunk);
                }
            }
            Some("tool_call" | "tool_call_update") => self.push_tool(update),
            Some("plan") => {
                let id = format!("import-plan-{}", self.items.len());
                self.items.push(Item::Tool(Tool {
                    id,
                    name: "TodoWrite".into(),
                    input: acp::plan(update),
                    output: Some("Updated the plan.".into()),
                    error: false,
                    subagent: Vec::new(),
                    answers: None,
                }));
            }
            Some("session_info_update") => {
                if let Some(title) = str_field(update, "title").filter(|t| !t.trim().is_empty()) {
                    self.title = Some(title);
                }
            }
            _ => {}
        }
    }

    fn push_text(&mut self, kind: ChunkKind, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        match (kind, self.items.last_mut()) {
            (ChunkKind::User, Some(Item::User(existing)))
            | (ChunkKind::Thinking, Some(Item::Thinking(existing)))
            | (ChunkKind::Assistant, Some(Item::Assistant(existing))) => {
                existing.push_str(chunk);
            }
            (ChunkKind::User, _) => self.items.push(Item::User(chunk.to_owned())),
            (ChunkKind::Thinking, _) => self.items.push(Item::Thinking(chunk.to_owned())),
            (ChunkKind::Assistant, _) => self.items.push(Item::Assistant(chunk.to_owned())),
        }
    }

    fn push_tool(&mut self, update: &Value) {
        let Some(id) = str_field(update, "toolCallId").filter(|id| !id.is_empty()) else {
            return;
        };
        let servers = ["hal".to_owned()];
        if let Some((child_id, _)) = acp::split_child_tool_id(&id) {
            self.push_child_tool(&id, child_id, update, &servers);
            return;
        }
        let raw_name = str_field(update, "name");
        let is_subagent = raw_name.as_deref() == Some("invoke_subagent")
            || self.subagents.iter().any(|s| s == &id);
        let (name, input) = if raw_name.as_deref() == Some("ask_question")
            && let Some(input) = acp::ask_question_input(update)
        {
            ("AskUserQuestion".to_owned(), input)
        } else {
            acp::tool(update, &servers)
        };
        let result = acp::finished(update).then(|| acp::tool_result(update, false)).flatten();
        if let Some(&ix) = self.tool_index.get(&id) {
            if let Some(Item::Tool(tool)) = self.items.get_mut(ix) {
                // Refresh edit input if a later update brings the diff.
                if acp::has_diff(update) {
                    tool.name = name;
                    tool.input = input;
                }
                if let Some(result) = result {
                    let content = if is_subagent && result.content.is_empty() && !result.is_error {
                        "Agent launched".into()
                    } else {
                        result.content
                    };
                    let replace = tool.output.as_deref().is_none_or(str::is_empty)
                        || !content.is_empty()
                        || result.is_error;
                    if replace {
                        tool.output = Some(content);
                        tool.error = result.is_error;
                    }
                }
            }
            return;
        }
        let output = result.as_ref().map(|r| {
            if is_subagent && r.content.is_empty() && !r.is_error {
                "Agent launched".into()
            } else {
                r.content.clone()
            }
        });
        let error = result.as_ref().is_some_and(|r| r.is_error);
        let ix = self.items.len();
        self.items.push(Item::Tool(Tool {
            id: id.clone(),
            name,
            input,
            output,
            error,
            subagent: Vec::new(),
            answers: None,
        }));
        self.tool_index.insert(id.clone(), ix);
        if is_subagent {
            self.subagents.push(id);
        }
    }

    fn push_child_tool(
        &mut self,
        full_id: &str,
        child_id: &str,
        update: &Value,
        servers: &[String],
    ) {
        let failed = str_field(update, "status").as_deref() == Some("failed");
        if let Some(&(parent_ix, step_ix)) = self.child_steps.get(full_id) {
            if let Some(Item::Tool(parent)) = self.items.get_mut(parent_ix)
                && let Some(Step::Tool { failed: f, .. }) = parent.subagent.get_mut(step_ix)
                && failed
            {
                *f = true;
            }
            return;
        }
        let parent_id = if let Some(existing) = self.by_child.get(child_id) {
            existing.clone()
        } else if let Some(unbound) = self
            .subagents
            .iter()
            .find(|id| !self.by_child.values().any(|bound| bound == *id))
            .cloned()
        {
            self.by_child.insert(child_id.to_owned(), unbound.clone());
            unbound
        } else {
            let synth = format!("antigravity-agent-{child_id}");
            let ix = self.items.len();
            self.items.push(Item::Tool(Tool {
                id: synth.clone(),
                name: "Agent".into(),
                input: acp::object([
                    ("description", acp::string("Antigravity subagent")),
                    ("run_in_background", Value::Bool(true)),
                ]),
                output: Some("Agent launched".into()),
                error: false,
                subagent: Vec::new(),
                answers: None,
            }));
            self.tool_index.insert(synth.clone(), ix);
            self.by_child.insert(child_id.to_owned(), synth.clone());
            synth
        };
        let Some(&parent_ix) = self.tool_index.get(&parent_id) else {
            return;
        };
        let (name, input) = acp::tool(update, servers);
        if let Some(Item::Tool(parent)) = self.items.get_mut(parent_ix) {
            let step_ix = parent.subagent.len();
            parent.subagent.push(Step::Tool { id: full_id.to_owned(), name, input, failed });
            self.child_steps.insert(full_id.to_owned(), (parent_ix, step_ix));
        }
    }

    /// Build the finished [`Conversation`] once `session/load` responds.
    pub fn finish(
        self,
        offer: &Offer,
        result: &Value,
        provider_id: &str,
    ) -> Result<Conversation, String> {
        let cwd = if !offer.cwd.is_empty() {
            offer.cwd.clone()
        } else {
            str_field(result, "cwd")
                .filter(|c| !c.is_empty())
                .ok_or("Antigravity didn't report which folder this session ran in.")?
        };
        if self.items.is_empty() {
            return Err("There's nothing in this Antigravity session to import.".into());
        }
        let title = self.title.or_else(|| (!offer.title.is_empty()).then(|| offer.title.clone()));
        let model = acp::option_value(result, "model");
        let effort = acp::option_value(result, "thought_level");
        let updated = (offer.updated > 0).then_some(offer.updated);
        Ok(Conversation {
            title,
            cwd,
            project: None,
            created: updated,
            updated,
            model,
            effort,
            provider: Some(provider_id.to_owned()),
            session: Some(offer.id.clone()),
            claude_config_dir: None,
            session_state: None,
            items: self.items,
        })
    }
}

enum ChunkKind {
    User,
    Thinking,
    Assistant,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn parses_session_list_page_and_cursor() {
        let result = parse(
            r#"{"sessions":[{"sessionId":"s1","cwd":"/repo","title":"Fix bug","updatedAt":"2026-11-27T15:00:37Z"},{"sessionId":"s2","cwd":"/tmp","title":"","updatedAt":"bad"}],"nextCursor":"cur-2"}"#,
        );
        let (offers, cursor) = list_page(&result);
        assert_eq!(cursor.as_deref(), Some("cur-2"));
        assert_eq!(offers.len(), 2);
        assert_eq!(offers[0].id, "s1");
        assert_eq!(offers[0].source, "Antigravity");
        assert_eq!(offers[0].title, "Fix bug");
        assert_eq!(offers[0].cwd, "/repo");
        assert_eq!(offers[0].updated, 1_795_791_637);
        assert_eq!(offers[1].title, "s2");
        assert_eq!(offers[1].updated, 0);
    }

    #[test]
    fn replays_chunks_tools_and_subagent_steps() {
        let mut replay = Replay::default();
        for line in [
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Check "}}"#,
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"this"}}"#,
            r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Thinking..."}}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"c1","name":"invoke_subagent","status":"completed","kind":"other","rawInput":{"Role":"Reader","TypeName":"research","Prompt":"Read it"}}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"sub-1:c2","name":"read_file","status":"completed","kind":"read","locations":[{"path":"/repo/a.rs"}]}"#,
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"All done."}}"#,
        ] {
            replay.push(&parse(line));
        }
        let offer = Offer {
            id: "sess-1".into(),
            source: SOURCE.into(),
            title: "Check this".into(),
            cwd: "/repo".into(),
            updated: 100,
            ..Offer::default()
        };
        let load_res = parse(
            r#"{"configOptions":[{"id":"model","currentValue":"gemini-4-neon"},{"id":"thought_level","currentValue":"high"}]}"#,
        );
        let conv = replay.finish(&offer, &load_res, "hal.antigravity").unwrap();
        assert_eq!(conv.provider.as_deref(), Some("hal.antigravity"));
        assert_eq!(conv.session.as_deref(), Some("sess-1"));
        assert_eq!(conv.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(conv.effort.as_deref(), Some("high"));
        assert_eq!(conv.items.len(), 4);
        assert_eq!(conv.items[0], Item::User("Check this".into()));
        assert_eq!(conv.items[1], Item::Thinking("Thinking...".into()));
        match &conv.items[2] {
            Item::Tool(t) => {
                assert_eq!(t.name, "Agent");
                assert_eq!(t.output.as_deref(), Some("Agent launched"));
                assert_eq!(t.subagent.len(), 1);
                assert!(
                    matches!(&t.subagent[0], Step::Tool { name, failed: false, .. } if name == "Read")
                );
            }
            other => panic!("expected Agent tool, got {other:?}"),
        }
        assert_eq!(conv.items[3], Item::Assistant("All done.".into()));
    }

    #[test]
    fn replay_handles_nameless_updates_diffs_plans_questions_and_cwd_fallback() {
        let mut replay = Replay::default();
        for line in [
            r#"{"sessionUpdate":"session_info_update","title":"Refined Title"}"#,
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Do it"}}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"sub1","name":"invoke_subagent","status":"in_progress","kind":"other","rawInput":{"Role":"Helper","Prompt":"Help"}}"#,
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"sub1","status":"completed"}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"e1","name":"edit_file","status":"in_progress","kind":"edit","locations":[{"path":"/repo/x.rs"}],"rawInput":{"Path":"/repo/x.rs"}}"#,
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"e1","status":"completed","kind":"edit","locations":[{"path":"/repo/x.rs"}],"content":[{"type":"diff","path":"/repo/x.rs","oldText":"old","newText":"new"}]}"#,
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"e1","status":"completed"}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"q1","name":"ask_question","status":"completed","kind":"other","rawInput":{"questions":[{"question":"Which?","options":["A","B"]}]}}"#,
            r#"{"sessionUpdate":"plan","entries":[{"content":"Ship it","status":"completed"}]}"#,
        ] {
            replay.push(&parse(line));
        }
        let offer = Offer { id: "s2".into(), source: SOURCE.into(), ..Offer::default() };
        let conv = replay.finish(&offer, &parse(r#"{"cwd":"/repo"}"#), "hal.antigravity").unwrap();
        assert_eq!(conv.title.as_deref(), Some("Refined Title"));
        assert_eq!(conv.cwd, "/repo");
        assert_eq!(conv.items.len(), 5);
        assert!(
            matches!(&conv.items[1], Item::Tool(t) if t.name == "Agent" && t.output.as_deref() == Some("Agent launched"))
        );
        assert!(
            matches!(&conv.items[2], Item::Tool(t) if t.name == "Edit" && t.output.as_deref() == Some("Applied") && str_field(&t.input, "new_string").as_deref() == Some("new"))
        );
        assert!(matches!(&conv.items[3], Item::Tool(t) if t.name == "AskUserQuestion"));
        assert!(matches!(&conv.items[4], Item::Tool(t) if t.name == "TodoWrite"));

        // Empty cwd in both offer and result fails cleanly.
        let empty = Replay::default();
        assert!(empty.finish(&offer, &parse("{}"), "hal.antigravity").is_err());
    }
}
