//! A command gets a process id even when it runs in the foreground. Codex's
//! background-terminal list identifies the commands that actually yielded.
use crate::rpc::str_field;
use hal_sdk::{
    agent::{Event, TaskEvent},
    json::Value,
};
use std::collections::BTreeMap;

#[derive(Default, Debug, Clone)]
pub struct Terminals {
    commands: BTreeMap<String, Command>,
}
hal_sdk::persist!(Terminals { commands });

#[derive(Clone, Default, Debug)]
struct Command {
    description: String,
    shown: bool,
    process: Option<String>,
}
hal_sdk::persist!(Command { description, shown, process });

const PREFIX: &str = "codex-terminal-";

impl Terminals {
    pub fn undiscovered(&self) -> bool {
        self.commands.values().any(|cmd| !cmd.shown)
    }

    pub fn process_for(&self, task: &str) -> Option<&str> {
        let item = task.strip_prefix(PREFIX)?;
        self.commands.get(item)?.process.as_deref()
    }

    /// Older connections cannot negotiate the terminal-list API after initialization.
    /// A command still open when its turn finishes is known to have backgrounded.
    pub fn after_turn(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        for (id, cmd) in &mut self.commands {
            if !cmd.shown {
                cmd.shown = true;
                events.push(started(id, cmd.description.clone(), "codex_terminal_readonly"));
            }
        }
        events
    }

    pub fn item(&mut self, method: &str, item: &Value) -> Vec<Event> {
        if item.get("type").and_then(Value::as_str) != Some("commandExecution") {
            return vec![];
        }
        let Some(id) = item.get("id").and_then(Value::as_str) else { return vec![] };
        if method == "item/started" {
            if item.get("source").and_then(Value::as_str) == Some("unifiedExecStartup")
                || item.get("processId").and_then(Value::as_str).is_some()
            {
                self.commands.entry(id.into()).or_insert_with(|| Command {
                    description: str_field(item, "command").unwrap_or_default(),
                    ..Default::default()
                });
            }
        } else if method == "item/completed" {
            if !self.commands.remove(id).is_some_and(|cmd| cmd.shown) {
                return vec![];
            }
            let code = item.get("exitCode").and_then(Value::as_f64);
            let failed = item.get("status").and_then(Value::as_str) == Some("failed")
                || code.is_some_and(|n| n != 0.);
            return vec![ended(
                id,
                if failed { "failed" } else { "completed" },
                code.map(|n| format!("exit code {n}")),
            )];
        }
        vec![]
    }

    pub fn page(&mut self, result: &Value) -> Vec<Event> {
        let mut events = Vec::new();
        for terminal in result.get("data").and_then(Value::as_array).into_iter().flatten() {
            let Some(item) = terminal.get("itemId").and_then(Value::as_str) else { continue };
            let Some(process) =
                terminal.get("processId").and_then(Value::as_str).filter(|s| !s.is_empty())
            else {
                continue;
            };
            // Its completion might already have arrived while this request was in flight.
            let Some(known) = self.commands.get_mut(item).filter(|cmd| !cmd.shown) else {
                continue;
            };
            known.process = Some(process.into());
            known.shown = true;
            events.push(started(
                item,
                str_field(terminal, "command").unwrap_or_default(),
                "local_bash",
            ));
        }
        events
    }

    pub fn stopped(&mut self, task: &str) -> Vec<Event> {
        let Some(item) = task.strip_prefix(PREFIX) else { return vec![] };
        self.commands.remove(item);
        vec![ended(item, "stopped", None)]
    }
}

fn started(item: &str, description: String, kind: &str) -> Event {
    Event::Task(TaskEvent::Started {
        id: format!("{PREFIX}{item}"),
        tool_use_id: Some(item.into()),
        description,
        kind: kind.into(),
        background: true,
    })
}

fn ended(item: &str, status: &str, summary: Option<String>) -> Event {
    Event::Task(TaskEvent::Ended {
        id: format!("{PREFIX}{item}"),
        tool_use_id: Some(item.into()),
        status: status.into(),
        output_file: None,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command() -> Value {
        Value::parse(r#"{"type":"commandExecution","id":"call","source":"unifiedExecStartup","command":"sleep 9","processId":"17","exitCode":0}"#).unwrap()
    }
    fn listed() -> Value {
        Value::parse(r#"{"data":[{"itemId":"call","processId":"17","command":"sleep 9"}]}"#)
            .unwrap()
    }

    #[test]
    fn foreground_commands_and_stale_list_replies_stay_out_of_the_drawer() {
        let mut terms = Terminals::default();
        assert!(terms.item("item/started", &command()).is_empty());
        assert!(terms.item("item/completed", &command()).is_empty());
        assert!(terms.page(&listed()).is_empty());
    }

    #[test]
    fn confirmed_terminals_can_be_stopped_individually() {
        let mut terms = Terminals::default();
        terms.item("item/started", &command());
        let events = terms.page(&listed());
        let [
            Event::Task(TaskEvent::Started {
                id, background: true, tool_use_id: Some(call), ..
            }),
        ] = &events[..]
        else {
            panic!("{events:?}")
        };
        assert_eq!(call, "call");
        assert_eq!(terms.process_for(id), Some("17"));
        assert!(terms.page(&listed()).is_empty());
        assert!(
            matches!(&terms.stopped(id)[..], [Event::Task(TaskEvent::Ended {status,..})] if status=="stopped")
        );
        assert!(terms.item("item/completed", &command()).is_empty());
    }

    #[test]
    fn older_sessions_track_commands_that_outlive_the_turn() {
        let mut terms = Terminals::default();
        terms.item("item/started", &command());
        assert!(
            matches!(&terms.after_turn()[..], [Event::Task(TaskEvent::Started {kind,..})] if kind=="codex_terminal_readonly")
        );
        assert!(terms.after_turn().is_empty());
        assert_eq!(terms.process_for("codex-terminal-call"), None);
        assert!(
            matches!(&terms.item("item/completed",&command())[..],[Event::Task(TaskEvent::Ended {status,..})] if status=="completed")
        );
    }
}
