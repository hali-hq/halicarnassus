//! Subagent tracking for `agy acp` (`invoke_subagent` calls and child step updates).
//!
//! `agy acp` launches subagents asynchronously (`invoke_subagent` completes as
//! soon as the child starts) and forwards child tool calls on the parent stream
//! with `<childConversationId>:<toolCallId>` ids. We map `invoke_subagent` to an
//! `Agent` tool call + `local_agent` task, bind incoming child conversation ids
//! to their launching call, nest child tool calls under `parent_tool_use_id`,
//! and close running tasks when the turn ends.

use std::collections::BTreeMap;

use hal_sdk::{
    agent::{ContentBlock, Event, TaskEvent, ToolResult},
    json::Value,
    persist,
};

use crate::acp::{self, object, str_field, string};

/// One subagent task tracked during a turn (or across reloads).
#[derive(Clone, Debug, Default, PartialEq)]
struct ChildTask {
    /// The `Agent` tool call id (`call_...` or synthetic `antigravity-agent-...`).
    call_id: String,
    /// Bound Antigravity child conversation id, once observed.
    child_id: Option<String>,
    /// Short label shown in the Agents drawer and card header.
    description: String,
    /// Number of child tool calls observed so far.
    tool_uses: u64,
    /// Whether `TaskEvent::Ended` has already been emitted.
    ended: bool,
}
persist!(ChildTask { call_id, child_id, description, tool_uses, ended });

/// Subagents and child tool calls tracked for one ACP session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Children {
    /// Active and finished subagent tasks, keyed by `call_id`.
    tasks: BTreeMap<String, ChildTask>,
    /// Order in which `invoke_subagent` calls launched, for binding the next
    /// observed `child_id` when `invoke_subagent` itself doesn't carry one.
    launch_order: Vec<String>,
    /// Observed `child_id` → `call_id`.
    by_child: BTreeMap<String, String>,
    /// Child tool calls emitted: full `<child_id>:<inner_id>` → finished.
    tools: BTreeMap<String, bool>,
    /// Child tool call ids that prompted the user for permission (which creates
    /// a top-level permission card in the transcript needing its own result).
    prompted: Vec<String>,
}
persist!(Children { tasks, launch_order, by_child, tools, prompted });

impl Children {
    /// Record an `invoke_subagent` launch (`call_id` is its `toolCallId`).
    /// Emits `TaskEvent::Started` once per call.
    pub fn launched(&mut self, call_id: &str, description: String) -> Vec<Event> {
        if self.tasks.contains_key(call_id) {
            return Vec::new();
        }
        self.tasks.insert(
            call_id.to_owned(),
            ChildTask {
                call_id: call_id.to_owned(),
                child_id: None,
                description: description.clone(),
                tool_uses: 0,
                ended: false,
            },
        );
        self.launch_order.push(call_id.to_owned());
        vec![Event::Task(TaskEvent::Started {
            id: call_id.to_owned(),
            tool_use_id: Some(call_id.to_owned()),
            description,
            kind: "local_agent".into(),
            background: true,
        })]
    }

    /// Record the completion of an `invoke_subagent` launch call.
    /// A failed launch ends the task immediately; a successful launch leaves
    /// the task running while the subagent executes.
    pub fn launch_finished(
        &mut self,
        call_id: &str,
        failed: bool,
        summary: Option<String>,
    ) -> Vec<Event> {
        if !failed {
            return Vec::new();
        }
        let Some(task) = self.tasks.get_mut(call_id) else {
            return Vec::new();
        };
        if task.ended {
            return Vec::new();
        }
        task.ended = true;
        vec![Event::Task(TaskEvent::Ended {
            id: task.call_id.clone(),
            tool_use_id: Some(task.call_id.clone()),
            status: "failed".into(),
            output_file: None,
            summary,
        })]
    }

    /// Note that a child tool call requested permission from the user so its
    /// completion also resolves the top-level permission card.
    pub fn mark_prompted(&mut self, full_tool_id: &str) {
        if !self.prompted.iter().any(|id| id == full_tool_id) {
            self.prompted.push(full_tool_id.to_owned());
        }
    }

    /// Handle a child `tool_call` or `tool_call_update` whose `toolCallId` is
    /// `<child_id>:<inner_id>`. `active_turn` is whether a parent turn is
    /// running now; ended tasks are never re-opened once a turn has finished.
    pub fn child_tool_call(
        &mut self,
        full_id: &str,
        child_id: &str,
        update: &Value,
        servers: &[String],
        denied: bool,
        active_turn: bool,
    ) -> Vec<Event> {
        // Ignore unknown terminal-only `tool_call_update`s that arrive after a
        // turn ends (they have no tool name/input and would fabricate empty rows).
        let is_new = !self.tools.contains_key(full_id);
        let nameless = str_field(update, "name").is_none_or(|n| n.is_empty())
            && str_field(update, "kind").is_none_or(|k| k.is_empty());
        if is_new && !active_turn && acp::finished(update) && nameless {
            return Vec::new();
        }
        let mut events = Vec::new();
        let parent_call_id = self.ensure_parent(child_id, active_turn, &mut events);

        if is_new {
            let (name, input) = acp::tool(update, servers);
            events.push(Event::Assistant {
                message_id: full_id.to_owned(),
                parent_tool_use_id: Some(parent_call_id.clone()),
                blocks: vec![acp::tool_use(full_id, name.clone(), input)],
                cache: None,
            });
            self.tools.insert(full_id.to_owned(), false);
            if let Some(task) = self.tasks.get_mut(&parent_call_id) {
                if task.ended && active_turn {
                    task.ended = false;
                    events.push(Event::Task(TaskEvent::Status {
                        id: task.call_id.clone(),
                        status: "running".into(),
                    }));
                }
                task.tool_uses += 1;
                events.push(Event::Task(TaskEvent::Progress {
                    id: task.call_id.clone(),
                    tool_use_id: Some(task.call_id.clone()),
                    tokens: None,
                    tool_uses: Some(task.tool_uses),
                    last_tool: Some(name),
                }));
            }
        }

        if acp::finished(update) && self.tools.get(full_id) == Some(&false) {
            self.tools.insert(full_id.to_owned(), true);
            if let Some(result) = acp::tool_result(update, denied) {
                events.push(Event::ToolResults {
                    parent_tool_use_id: Some(parent_call_id),
                    results: vec![result.clone()],
                });
                if let Some(ix) = self.prompted.iter().position(|id| id == full_id) {
                    self.prompted.remove(ix);
                    events.push(Event::ToolResults {
                        parent_tool_use_id: None,
                        results: vec![result],
                    });
                }
            }
        }

        events
    }

    /// Resolve `child_id` to its parent `Agent` tool call id, binding an
    /// unbound `invoke_subagent` launch or creating a synthetic `Agent` call.
    fn ensure_parent(&mut self, child_id: &str, active_turn: bool, out: &mut Vec<Event>) -> String {
        if let Some(call_id) = self.by_child.get(child_id) {
            return call_id.clone();
        }
        if let Some(call_id) = self
            .launch_order
            .iter()
            .find(|id| self.tasks.get(*id).is_some_and(|t| t.child_id.is_none() && !t.ended))
            .cloned()
        {
            if let Some(task) = self.tasks.get_mut(&call_id) {
                task.child_id = Some(child_id.to_owned());
            }
            self.by_child.insert(child_id.to_owned(), call_id.clone());
            return call_id;
        }
        let call_id = format!("antigravity-agent-{child_id}");
        let description = "Antigravity subagent".to_owned();
        let input = object([
            ("description", string(&description)),
            ("run_in_background", Value::Bool(true)),
        ]);
        out.push(Event::Assistant {
            message_id: call_id.clone(),
            parent_tool_use_id: None,
            blocks: vec![ContentBlock::ToolUse {
                id: call_id.clone(),
                name: "Agent".into(),
                input,
            }],
            cache: None,
        });
        out.push(Event::Task(TaskEvent::Started {
            id: call_id.clone(),
            tool_use_id: Some(call_id.clone()),
            description: description.clone(),
            kind: "local_agent".into(),
            background: true,
        }));
        out.push(Event::ToolResults {
            parent_tool_use_id: None,
            results: vec![ToolResult {
                tool_use_id: call_id.clone(),
                content: "Agent launched".into(),
                is_error: false,
            }],
        });
        if !active_turn {
            out.push(Event::Task(TaskEvent::Ended {
                id: call_id.clone(),
                tool_use_id: Some(call_id.clone()),
                status: "completed".into(),
                output_file: None,
                summary: None,
            }));
        }
        self.tasks.insert(
            call_id.clone(),
            ChildTask {
                call_id: call_id.clone(),
                child_id: Some(child_id.to_owned()),
                description,
                tool_uses: 0,
                ended: !active_turn,
            },
        );
        self.by_child.insert(child_id.to_owned(), call_id.clone());
        call_id
    }

    /// End any still-running subagent tasks when the turn finishes (`status` is
    /// `"completed"`, `"stopped"`, or `"failed"`). Keeps `self.tools` so late
    /// duplicate updates for finished child calls are ignored.
    pub fn end_turn(&mut self, status: &str) -> Vec<Event> {
        let mut events = Vec::new();
        for task in self.tasks.values_mut() {
            if !task.ended {
                task.ended = true;
                events.push(Event::Task(TaskEvent::Ended {
                    id: task.call_id.clone(),
                    tool_use_id: Some(task.call_id.clone()),
                    status: status.to_owned(),
                    output_file: None,
                    summary: None,
                }));
            }
        }
        self.prompted.clear();
        events
    }

    /// Whether `call_id` is a tracked `invoke_subagent` call.
    pub fn is_subagent_call(&self, call_id: &str) -> bool {
        self.tasks.contains_key(call_id)
    }

    /// Try to extract a child conversation id if a tool call carries one.
    pub fn bind_from_output(&mut self, call_id: &str, update: &Value) {
        let child_id = update.get("rawOutput").and_then(|o| {
            str_field(o, "conversationId").or_else(|| str_field(o, "conversation_id"))
        });
        let Some(child_id) = child_id.filter(|s| !s.is_empty()) else {
            return;
        };
        if let Some(task) = self.tasks.get_mut(call_id) {
            if let Some(prev) = task.child_id.replace(child_id.clone())
                && prev != child_id
            {
                self.by_child.remove(&prev);
            }
            self.by_child.insert(child_id, call_id.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn subagent_launch_child_steps_and_turn_end() {
        let mut children = Children::default();
        let started = children.launched("call_sub", "Shell Runner".into());
        assert_eq!(
            started,
            [Event::Task(TaskEvent::Started {
                id: "call_sub".into(),
                tool_use_id: Some("call_sub".into()),
                description: "Shell Runner".into(),
                kind: "local_agent".into(),
                background: true,
            })]
        );
        // Duplicate launch is ignored.
        assert!(children.launched("call_sub", "Shell Runner".into()).is_empty());

        let child_start = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"conv-1:call_cmd","name":"run_command","kind":"execute","status":"pending","rawInput":{"CommandLine":"echo hi"}}"#,
        );
        let events =
            children.child_tool_call("conv-1:call_cmd", "conv-1", &child_start, &[], false, true);
        assert!(matches!(
            &events[0],
            Event::Assistant { parent_tool_use_id: Some(parent), blocks, .. }
                if parent == "call_sub"
                    && matches!(&blocks[0], ContentBlock::ToolUse { id, name, .. } if id == "conv-1:call_cmd" && name == "Bash")
        ));
        assert!(matches!(
            &events[1],
            Event::Task(TaskEvent::Progress {
                id,
                tool_use_id: Some(t),
                tool_uses: Some(1),
                last_tool: Some(last),
                ..
            }) if id == "call_sub" && t == "call_sub" && last == "Bash"
        ));

        children.mark_prompted("conv-1:call_cmd");
        let child_done = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"conv-1:call_cmd","status":"completed","rawOutput":{"output":"hi"}}"#,
        );
        let done_events =
            children.child_tool_call("conv-1:call_cmd", "conv-1", &child_done, &[], false, true);
        // Both nested subagent result and top-level permission card result are emitted.
        assert_eq!(done_events.len(), 2);
        assert!(matches!(
            &done_events[0],
            Event::ToolResults { parent_tool_use_id: Some(p), .. } if p == "call_sub"
        ));
        assert!(matches!(&done_events[1], Event::ToolResults { parent_tool_use_id: None, .. }));

        let ended = children.end_turn("completed");
        assert!(matches!(
            &ended[..],
            [Event::Task(TaskEvent::Ended { id, status, .. })] if id == "call_sub" && status == "completed"
        ));
        assert!(children.end_turn("completed").is_empty());

        // Duplicate or late updates after `end_turn` never re-open the ended task.
        assert!(
            children
                .child_tool_call("conv-1:call_cmd", "conv-1", &child_done, &[], false, false)
                .is_empty()
        );
        let late_nameless = parse(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"conv-1:call_late","status":"completed"}"#,
        );
        assert!(
            children
                .child_tool_call("conv-1:call_late", "conv-1", &late_nameless, &[], false, false)
                .is_empty()
        );
        let late_tool = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"conv-1:call_late2","name":"read_file","kind":"read","status":"completed","locations":[{"path":"/p/x.rs"}]}"#,
        );
        let late_events =
            children.child_tool_call("conv-1:call_late2", "conv-1", &late_tool, &[], false, false);
        assert!(
            !late_events.iter().any(|e| matches!(e, Event::Task(TaskEvent::Status { .. }))),
            "ended task must not flip back to running when no turn is active"
        );
    }

    #[test]
    fn failed_launch_and_output_binding() {
        let mut children = Children::default();
        children.launched("call_fail", "Runner".into());
        let failed = children.launch_finished("call_fail", true, Some("Denied".into()));
        assert!(matches!(
            &failed[..],
            [Event::Task(TaskEvent::Ended { id, status, summary: Some(s), .. })]
                if id == "call_fail" && status == "failed" && s == "Denied"
        ));
        assert!(children.launch_finished("call_fail", true, None).is_empty());

        children.launched("call_bound", "Inspector".into());
        children.bind_from_output(
            "call_bound",
            &parse(r#"{"rawOutput":{"conversationId":"conv-exact"}}"#),
        );
        let step = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"conv-exact:c1","name":"read_file","kind":"read","status":"in_progress","locations":[{"path":"/p/a.rs"}]}"#,
        );
        let events =
            children.child_tool_call("conv-exact:c1", "conv-exact", &step, &[], false, true);
        assert!(matches!(
            &events[0],
            Event::Assistant { parent_tool_use_id: Some(p), .. } if p == "call_bound"
        ));
    }

    #[test]
    fn orphan_child_step_creates_synthetic_agent_card() {
        let mut children = Children::default();
        let child_start = parse(
            r#"{"sessionUpdate":"tool_call","toolCallId":"conv-9:call_r","name":"read_file","kind":"read","status":"in_progress","locations":[{"path":"/p/a.rs"}]}"#,
        );
        let events =
            children.child_tool_call("conv-9:call_r", "conv-9", &child_start, &[], false, true);
        assert!(matches!(
            &events[0],
            Event::Assistant { message_id, parent_tool_use_id: None, blocks, .. }
                if message_id == "antigravity-agent-conv-9"
                    && matches!(&blocks[0], ContentBlock::ToolUse { name, .. } if name == "Agent")
        ));
        assert!(matches!(
            &events[1],
            Event::Task(TaskEvent::Started { id, .. }) if id == "antigravity-agent-conv-9"
        ));
        assert!(matches!(
            &events[3],
            Event::Assistant { parent_tool_use_id: Some(p), .. } if p == "antigravity-agent-conv-9"
        ));
    }

    #[test]
    fn children_round_trip() {
        let mut c = Children::default();
        c.launched("call_1", "Explorer".into());
        c.mark_prompted("child-a:call_2");
        let back =
            <Children as hal_sdk::json::Persist>::from_json(&hal_sdk::json::Persist::to_json(&c))
                .unwrap();
        assert_eq!(back, c);
    }
}
