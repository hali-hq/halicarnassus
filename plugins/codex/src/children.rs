//! Codex reports children both through collaboration calls and as activity in
//! the parent thread. Both refer to the same child by its Codex thread id.
use std::collections::BTreeMap;

use hal_sdk::{
    agent::{ContentBlock, Event, TaskEvent, ToolResult},
    json::Value,
};

use crate::rpc::{self, object, str_field, string};

#[derive(Clone, Debug, Default)]
pub struct Children {
    /// Last reported state, retained across reloads so repeated observations
    /// and follow-up turns use the original drawer row.
    states: BTreeMap<String, String>,
    details: BTreeMap<String, ChildDetails>,
}
hal_sdk::persist!(Children { states, details });

#[derive(Clone, Debug, Default)]
struct ChildDetails {
    model: Option<String>,
    effort: Option<String>,
    path: Option<String>,
    prompt: Option<String>,
}
hal_sdk::persist!(ChildDetails { model, effort, path, prompt });

impl ChildDetails {
    fn merge(&mut self, item: &Value) -> bool {
        let mut changed = false;
        for (key, field) in [
            ("model", &mut self.model),
            ("reasoningEffort", &mut self.effort),
            ("agentPath", &mut self.path),
            ("prompt", &mut self.prompt),
        ] {
            if let Some(value) = item.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
                && field.as_deref() != Some(value)
            {
                *field = Some(value.to_owned());
                changed = true;
            }
        }
        changed
    }
}

impl Children {
    pub fn running(&self, child: &str) -> bool {
        self.states.get(child).is_some_and(|s| s == "running")
    }

    fn observe(
        &mut self,
        child: &str,
        status: &str,
        item: &Value,
        out: &mut Vec<Event>,
        report: Option<String>,
    ) {
        if child.is_empty() {
            return;
        }
        let call = format!("codex-agent-{child}");
        let previous = self.states.get(child);
        // Activity can precede the spawn result that supplies the prompt.
        let details = self.details.entry(child.into()).or_default();
        let mut changed = false;
        if item.get("type").and_then(Value::as_str) == Some("subAgentActivity")
            || item.get("tool").and_then(Value::as_str) == Some("spawnAgent")
        {
            changed = details.merge(item);
        }
        if previous.is_none() || changed {
            let prompt = details.prompt.as_deref().unwrap_or_default();
            let description = details
                .path
                .clone()
                .or_else(|| prompt.lines().next().map(str::to_owned))
                .unwrap_or_else(|| "Codex agent".into());
            let input = object([
                ("description", string(&description)),
                ("prompt", string(prompt)),
                ("model", string(details.model.as_deref().unwrap_or_default())),
                ("reasoning_effort", string(details.effort.as_deref().unwrap_or_default())),
                ("run_in_background", Value::Bool(true)),
            ]);
            out.push(Event::Assistant {
                message_id: call.clone(),
                parent_tool_use_id: None,
                cache: None,
                blocks: vec![ContentBlock::ToolUse {
                    id: call.clone(),
                    name: "Agent".into(),
                    input,
                }],
            });
            if previous.is_none() {
                out.push(Event::Task(TaskEvent::Started {
                    id: child.into(),
                    tool_use_id: Some(call.clone()),
                    description,
                    kind: "local_agent".into(),
                    background: true,
                }));
                out.push(Event::ToolResults {
                    parent_tool_use_id: None,
                    results: vec![ToolResult {
                        tool_use_id: call.clone(),
                        content: "Agent launched".into(),
                        is_error: false,
                    }],
                });
            }
        }
        if previous.is_some_and(|s| s == status) && report.is_none() {
            return;
        }
        if status != "running" {
            out.push(Event::Task(TaskEvent::Ended {
                id: child.into(),
                tool_use_id: Some(call),
                status: status.into(),
                output_file: None,
                // Task summaries travel with every drawer refresh.
                summary: report.map(|text| text.chars().take(1600).collect()),
            }));
        } else if previous.is_some() {
            out.push(Event::Task(TaskEvent::Status { id: child.into(), status: status.into() }));
        }
        self.states.insert(child.into(), status.into());
    }

    /// Parent-thread items. The call's completion and the child's completion
    /// are independent. Waiting can report several children's states at once.
    pub fn item(&mut self, item: &Value, root: Option<&str>) -> Vec<Event> {
        let mut out = Vec::new();
        match item.get("type").and_then(Value::as_str) {
            Some("subAgentActivity") => {
                let Some(child) = item.get("agentThreadId").and_then(Value::as_str) else {
                    return out;
                };
                if Some(child) == root {
                    return out;
                }
                let status = match item.get("kind").and_then(Value::as_str) {
                    Some("started") => "running",
                    Some("interrupted") => "stopped",
                    Some("completed")
                        if self
                            .states
                            .get(child)
                            .is_some_and(|s| s == "failed" || s == "stopped") =>
                    {
                        return out;
                    }
                    Some("completed") => "completed",
                    _ => return out,
                };
                self.observe(child, status, item, &mut out, None);
            }
            Some("collabAgentToolCall") => {
                let states = item.get("agentsStates").and_then(Value::as_object);
                if item.get("tool").and_then(Value::as_str) == Some("spawnAgent")
                    && item.get("status").and_then(Value::as_str) == Some("completed")
                    && let Some(children) = item.get("receiverThreadIds").and_then(Value::as_array)
                {
                    for child in children.iter().filter_map(Value::as_str) {
                        if Some(child) != root && !states.is_some_and(|s| s.contains_key(child)) {
                            let status =
                                self.states.get(child).cloned().unwrap_or_else(|| "running".into());
                            self.observe(child, &status, item, &mut out, None);
                        }
                    }
                }
                if let Some(states) = states {
                    for (child, state) in states {
                        if Some(child.as_str()) == root {
                            continue;
                        }
                        let status = match state.get("status").and_then(Value::as_str) {
                            Some("running" | "pendingInit") => "running",
                            Some("interrupted" | "shutdown") => "stopped",
                            Some("errored" | "notFound") => "failed",
                            Some("completed") => "completed",
                            _ => continue,
                        };
                        self.observe(child, status, item, &mut out, str_field(state, "message"));
                    }
                }
            }
            _ => {}
        }
        out
    }

    pub fn child_notification(&mut self, child: &str, method: &str, params: &Value) -> Vec<Event> {
        let mut out = Vec::new();
        if !self.states.contains_key(child) {
            return out;
        }
        if method == "thread/tokenUsage/updated" {
            let model = self.details.get(child).and_then(|d| d.model.clone());
            if let Some((usage, total)) = rpc::request_usage(params, model, Some(child)) {
                out.push(usage);
                out.push(Event::Task(TaskEvent::Progress {
                    id: child.into(),
                    tool_use_id: Some(format!("codex-agent-{child}")),
                    tokens: Some(total),
                    tool_uses: None,
                    last_tool: None,
                }));
            }
            return out;
        }
        if method == "item/completed"
            && let Some(item) = params.get("item")
            && let Some(report) = rpc::final_answer(item)
        {
            out.push(Event::ToolResults {
                parent_tool_use_id: None,
                results: vec![ToolResult {
                    tool_use_id: format!("codex-agent-{child}"),
                    content: report.into(),
                    is_error: false,
                }],
            });
        }
        if matches!(method, "item/started" | "item/completed") {
            for mut event in rpc::events(method, params) {
                match &mut event {
                    Event::Assistant { parent_tool_use_id, .. }
                    | Event::ToolResults { parent_tool_use_id, .. } => {
                        *parent_tool_use_id = Some(format!("codex-agent-{child}"));
                        out.push(event);
                    }
                    _ => {}
                }
            }
            return out;
        }
        let Some(turn) = params.get("turn") else { return out };
        let status = match (method, turn.get("status").and_then(Value::as_str)) {
            ("turn/started", _) => "running",
            ("turn/completed", Some("completed")) => "completed",
            ("turn/completed", Some("interrupted")) => "stopped",
            ("turn/completed", Some("failed")) => "failed",
            _ => return out,
        };
        self.observe(
            child,
            status,
            turn,
            &mut out,
            turn.get("error").and_then(|e| str_field(e, "message")),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_model_tokens_tools_and_final_answer_stay_with_the_child() {
        let mut children = Children::default();
        let activity = Value::parse(r#"{"type":"subAgentActivity","agentThreadId":"c","agentPath":"/root/test","kind":"started","model":"model-x","reasoningEffort":"medium"}"#).unwrap();
        let launch = children.item(&activity, Some("p"));
        assert!(
            matches!(&launch[0], Event::Assistant { blocks,.. } if matches!(&blocks[..], [ContentBlock::ToolUse{input,..}] if str_field(input,"model").as_deref()==Some("model-x") && str_field(input,"reasoning_effort").as_deref()==Some("medium")))
        );
        let usage = Value::parse(r#"{"threadId":"c","turnId":"turn","tokenUsage":{"total":{"totalTokens":108},"last":{"inputTokens":100,"cachedInputTokens":80,"outputTokens":8,"reasoningOutputTokens":3}}}"#).unwrap();
        let events = children.child_notification("c", "thread/tokenUsage/updated", &usage);
        assert!(
            matches!(&events[..],[Event::Usage(u),Event::Task(TaskEvent::Progress{tokens:Some(108),..})] if u.tokens.input==20 && u.tokens.output==8 && u.tokens.cache_read==80 && u.parent_tool_use_id.as_deref()==Some("codex-agent-c"))
        );
        let sleep =
            Value::parse(r#"{"item":{"type":"sleep","id":"s","durationMs":60000}}"#).unwrap();
        assert!(
            matches!(&children.child_notification("c","item/started",&sleep)[..],[Event::Assistant{parent_tool_use_id: Some(parent),..}] if parent=="codex-agent-c")
        );
        let answer = Value::parse(
            r#"{"item":{"type":"agentMessage","id":"msg","phase":"final_answer","text":"Done."}}"#,
        )
        .unwrap();
        let events = children.child_notification("c", "item/completed", &answer);
        assert!(events.iter().any(|e| matches!(e,Event::ToolResults{parent_tool_use_id:None,results} if results[0].tool_use_id=="codex-agent-c" && results[0].content=="Done.")));
    }
}
