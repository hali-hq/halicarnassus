//! Read billing and saved child turns only while their details are requested.
//! A separate read-only app-server also works for conversations whose session
//! process has already been reaped. It exits after the replies.
use crate::{
    Codex,
    rpc::{self, object, str_field, string},
};
use hal_sdk::{
    json::{Persist, Value},
    process::{self, Lines, Spawn},
    subagent::{Cost, Details, Request, Tokens},
    *,
};
use std::collections::BTreeMap;

pub fn owns(process: &str) -> bool {
    process.starts_with("drawer-read-")
}

#[derive(Default)]
pub struct DrawerReads {
    views: BTreeMap<u64, Read>,
    next_id: u64,
}

struct Read {
    session: String,
    child: Option<Request>,
    pending: Option<(String, Lines)>,
    cost_label: Option<String>,
    details: Details,
    history_done: bool,
    metadata_done: bool,
    request: String,
}

impl DrawerReads {
    pub fn refresh(&mut self, view: &ViewInfo) {
        self.remove(view.id);
    }

    pub fn cancel(&mut self, token: &str) {
        if let Some((&id, _)) =
            self.views.iter().find(|(_, r)| r.child.as_ref().is_some_and(|c| c.token == token))
        {
            self.remove(id);
        }
    }

    fn remove(&mut self, id: u64) {
        if let Some(read) = self.views.remove(&id)
            && let Some((proc, _)) = read.pending
        {
            process::kill(&proc);
        }
    }

    pub fn forget_closed(&mut self) {
        if self.views.is_empty() {
            return;
        }
        let mounted = hal_sdk::panes::all_views();
        let closed: Vec<_> =
            self.views.keys().filter(|id| !mounted.iter().any(|v| v.id == **id)).copied().collect();
        for id in closed {
            self.remove(id);
        }
    }

    pub fn finished(&mut self, session: &str) {
        let views: Vec<_> = self
            .views
            .iter()
            .filter(|(_, r)| r.session == session && r.child.is_none())
            .map(|(&id, _)| id)
            .collect();
        if !views.is_empty() {
            for view in views {
                self.remove(view);
            }
            host::request_render();
        }
    }

    pub fn child(&mut self, mut request: Request, enabled: bool, can_stop: bool) {
        let details = Details {
            can_stop,
            launch_receipt: Some("Agent launched".into()),
            ..Details::default()
        };
        if request.report
            && let Some(Item::Tool(tool)) = host::thread_item(&request.thread, request.item)
            && tool.output.is_some_and(|o| {
                !o.content.is_empty() && Some(&o.content) != details.launch_receipt.as_ref()
            })
        {
            request.report = false;
        }
        if !enabled {
            request.publish(&details);
            return;
        }
        self.start_read(request.view, request.task.clone(), Some(request), details);
    }

    fn start_read(
        &mut self,
        view: u64,
        session: String,
        child: Option<Request>,
        mut details: Details,
    ) {
        self.remove(view);
        self.next_id += 1;
        let proc = format!("drawer-read-{view}-{}", self.next_id);
        details.reading_cost = true;
        let mut read = Read {
            history_done: !child.as_ref().is_some_and(|r| r.report || r.steps),
            child,
            session,
            details,
            metadata_done: false,
            pending: None,
            cost_label: None,
            request: proc.clone(),
        };
        match read.start(&proc) {
            Ok(()) => read.pending = Some((proc.clone(), Lines::from_offset(&proc, 0))),
            Err(e) => {
                process::kill(&proc);
                read.cost_label = Some(format!("Couldn’t read Codex usage: {e}"));
                read.details.reading_cost = false;
            }
        }
        if let Some(child) = &read.child {
            child.publish(&read.details);
        }
        self.views.insert(view, read);
    }

    pub fn render(&mut self, view: &ViewInfo, enabled: bool) -> El {
        let thread = prop(view, "thread").unwrap_or_default();
        interests::subscribe_view(
            view.id,
            &[interests::Interest::threads(interests::Topic::Threads, [thread.as_str()])],
        );
        // A paired computer's thread has no session here to read.
        let session = host::thread(&thread)
            .and_then(|t| t.session_id)
            .filter(|_| !hal_sdk::is_remote(&thread));
        let Some(session) = session else {
            return text("No session usage yet").text_color("text-muted");
        };
        if !enabled {
            return text("Codex usage unavailable while the provider is off")
                .text_color("text-muted");
        }
        if !self.views.get(&view.id).is_some_and(|r| r.session == session) {
            self.start_read(view.id, session, None, Details::default());
        }
        let read = &self.views[&view.id];
        let cost = read.cost_label.as_deref().unwrap_or("Reading Codex usage…");
        div()
            .flex_col()
            .gap(4.)
            .child(div().flex_row().items_center().gap(6.).child(sel_text(cost.to_owned())).when(
                read.pending.is_none(),
                |d| {
                    d.child(
                        icon_button("refresh")
                            .tooltip("Refresh Codex usage")
                            .on_click("refresh-drawer"),
                    )
                },
            ))
            .when_some(read.details.tokens.as_ref(), |d, t| {
                d.child(text(t.to_string()).text_color("text-muted"))
            })
    }

    pub fn recorded(&mut self, msg: &str) {
        let Some(data) = Value::parse(msg) else { return };
        let request = data.get("request").and_then(Value::as_str);
        if let Some(read) = self.views.values_mut().find(|r| Some(r.request.as_str()) == request) {
            read.details.tokens = data.get("tokens").and_then(Tokens::from_json);
            read.changed();
        }
    }

    pub fn output(&mut self, proc: &str) {
        let Some(read) =
            self.views.values_mut().find(|r| r.pending.as_ref().is_some_and(|(p, _)| p == proc))
        else {
            return;
        };
        let Some((_, lines)) = &mut read.pending else { return };
        let mut changed = false;
        for line in lines.read() {
            let Some(msg) = Value::parse(&line) else { continue };
            let result = msg.get("result");
            match msg.get("id").and_then(Value::as_f64) {
                Some(2.) => {
                    read.details.reading_cost = false;
                    read.details.cost = result.and_then(|r| billing(r, &read.session));
                    read.cost_label = Some(match result {
                        Some(_) => read.details.cost.as_ref().map_or_else(
                            || "Codex hasn’t reported a cost".into(),
                            ToString::to_string,
                        ),
                        None => format!(
                            "Usage unavailable: {}",
                            msg.get("error")
                                .and_then(|e| str_field(e, "message"))
                                .unwrap_or_else(|| "Codex rejected the request".into())
                        ),
                    });
                }
                Some(4.) => {
                    read.metadata(result);
                }
                Some(3.) => {
                    read.history_done = true;
                    if let Some(turn) = result
                        .and_then(|r| r.get("data"))
                        .and_then(Value::as_array)
                        .and_then(|turns| turns.first())
                    {
                        if read.child.as_ref().is_some_and(|r| r.report) {
                            read.details.report = turn
                                .get("items")
                                .and_then(Value::as_array)
                                .and_then(|items| items.iter().rev().find_map(rpc::final_answer))
                                .map(str::to_owned);
                        }
                        if read.child.as_ref().is_some_and(|r| r.steps)
                            && let Some(turn_id) = turn.get("id").and_then(Value::as_str)
                        {
                            let params = object([
                                ("threadId", string(&read.session)),
                                ("turnId", string(turn_id)),
                                ("limit", Value::Number(16.)),
                                ("sortDirection", string("desc")),
                                (
                                    "deferOutput",
                                    object([
                                        ("commandExecution", Value::Bool(true)),
                                        ("mcpToolCall", Value::Bool(true)),
                                    ]),
                                ),
                            ]);
                            match Codex::write(proc, &rpc::request(5, "thread/items/list", params))
                            {
                                Ok(()) => read.history_done = false,
                                Err(error) => host::log(&error),
                            }
                        }
                    }
                }
                Some(5.) => {
                    read.history_done = true;
                    if let Some(entries) =
                        result.and_then(|r| r.get("data")).and_then(Value::as_array)
                    {
                        read.details.steps = entries
                            .iter()
                            .filter_map(|e| saved_step(e.get("item")?))
                            .take(8)
                            .collect();
                        read.details.steps.reverse();
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if read.cost_label.is_some() && read.history_done && read.metadata_done {
            read.pending = None;
            process::kill(proc);
        }
        if changed {
            read.changed();
        }
    }

    pub fn exited(&mut self, proc: &str) {
        self.output(proc);
        if let Some(read) =
            self.views.values_mut().find(|r| r.pending.as_ref().is_some_and(|(p, _)| p == proc))
        {
            read.pending = None;
            read.cost_label.get_or_insert_with(|| "Codex exited before reporting usage".into());
            read.details.reading_cost = false;
            read.changed();
        }
        process::forget(proc);
    }
}

impl Read {
    fn changed(&self) {
        if let Some(request) = &self.child {
            request.publish(&self.details);
        } else {
            host::request_render();
        }
    }

    fn metadata(&mut self, result: Option<&Value>) {
        self.metadata_done = true;
        if let Some(thread) = result
            .and_then(|r| r.get("thread"))
            .filter(|t| t.get("id").and_then(Value::as_str) == Some(&self.session))
        {
            self.details.profile = str_field(thread, "model").map(|model| {
                str_field(thread, "reasoningEffort")
                    .map_or_else(|| model.clone(), |effort| format!("{model} · {effort}"))
            });
            if let Some(path) = str_field(thread, "path") {
                let request = object([
                    ("session", string(&self.session)),
                    ("path", string(&path)),
                    ("request", string(&self.request)),
                ]);
                if let Err(error) = worker::post("recorded-usage", &request.to_string()) {
                    host::log(&error);
                }
                self.details.path = Some(path);
            }
        }
    }

    fn start(&self, proc: &str) -> Result<(), String> {
        Spawn::new(["/usr/bin/env", "codex", "app-server"]).start(proc)?;
        let client = object([
            ("name", string("halicarnassus")),
            ("version", string(env!("CARGO_PKG_VERSION"))),
        ]);
        let params = object([("threadId", string(&self.session))]);
        for msg in [
            rpc::request(
                1,
                "initialize",
                object([
                    ("clientInfo", client),
                    ("capabilities", object([("experimentalApi", Value::Bool(true))])),
                ]),
            ),
            rpc::notification("initialized"),
            rpc::request(2, "account/usage/read", params),
        ] {
            Codex::write(proc, &msg)?;
        }
        Codex::write(
            proc,
            &rpc::request(
                4,
                "thread/read",
                object([("threadId", string(&self.session)), ("includeTurns", Value::Bool(false))]),
            ),
        )?;
        if !self.history_done {
            Codex::write(
                proc,
                &rpc::request(
                    3,
                    "thread/turns/list",
                    object([
                        ("threadId", string(&self.session)),
                        ("itemsView", string("summary")),
                        ("limit", Value::Number(1.)),
                    ]),
                ),
            )?;
        }
        Ok(())
    }
}

fn saved_step(item: &Value) -> Option<SubTool> {
    let (name, input) = rpc::tool(item)?;
    let summary = ["command", "file_path", "query", "duration", "description"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .unwrap_or_default();
    let status = match item.get("status").and_then(Value::as_str) {
        Some("inProgress") => SubStatus::Running,
        Some("failed" | "declined") => SubStatus::Failed,
        _ if item.get("exitCode").and_then(Value::as_f64).is_some_and(|c| c != 0.) => {
            SubStatus::Failed
        }
        _ => SubStatus::Done,
    };
    Some(SubTool { id: String::new(), name, summary: summary.chars().take(240).collect(), status })
}

fn billing(result: &Value, thread: &str) -> Option<Cost> {
    let usage = result
        .get("threadUsage")
        .filter(|u| u.get("threadId").and_then(Value::as_str) == Some(thread));
    let amount = |field| {
        usage?.get(field)?.as_f64().filter(|v| v.is_finite() && *v >= 0.).map(|v| v / 1_000_000.)
    };
    if let Some(usd) = amount("nativeUsageUsdMicros") {
        return Some(Cost { amount: usd, credits: false, estimated: false });
    }
    if let Some(usd) = amount("estimatedUsageUsdMicros") {
        return Some(Cost { amount: usd, credits: false, estimated: true });
    }
    if let Some(credits) = amount("estimatedUsageCreditsMicros") {
        return Some(Cost { amount: credits, credits: true, estimated: true });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_command_keeps_its_description_and_exit_status() {
        let item = Value::parse(r#"{"type":"commandExecution","command":"cargo check","status":"completed","exitCode":1}"#).unwrap();
        let step = saved_step(&item).unwrap();
        assert_eq!(step.name, "Bash");
        assert_eq!(step.summary, "cargo check");
        assert!(matches!(step.status, SubStatus::Failed));
    }

    #[test]
    fn cost_keeps_the_units_source_and_missing_values() {
        for (data, expected) in [
            (
                r#"{"threadId":"t","nativeUsageUsdMicros":0,"estimatedUsageUsdMicros":200000}"#,
                "$0.0000",
            ),
            (
                r#"{"threadId":"t","nativeUsageUsdMicros":null,"estimatedUsageUsdMicros":123400}"#,
                "$0.1234 estimated",
            ),
            (
                r#"{"threadId":"t","estimatedUsageCreditsMicros":1500000}"#,
                "1.5000 credits estimated",
            ),
            (r#"{"threadId":"other","nativeUsageUsdMicros":10}"#, ""),
            ("null", ""),
        ] {
            assert_eq!(
                billing(&object([("threadUsage", Value::parse(data).unwrap())]), "t")
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
                expected
            );
        }
    }
}
