//! Read billing and saved child turns only while their details are requested.
//! A separate read-only app-server also works for conversations whose session
//! process has already been reaped. It exits after the replies.
use crate::{
    Codex,
    rpc::{self, object, str_field, string},
};
use hal_sdk::{
    json::Value,
    process::{self, Lines, Spawn},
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Detail {
    Session,
    Child { report: bool, steps: bool },
}

impl Detail {
    fn history(self) -> bool {
        matches!(self, Self::Child { report: true, .. } | Self::Child { steps: true, .. })
    }
}

struct Read {
    session: String,
    detail: Detail,
    pending: Option<(String, Lines)>,
    cost: Option<String>,
    steps: Vec<Value>,
    thread: String,
    report: Option<String>,
    history_done: bool,
    metadata_done: bool,
    published: bool,
    request: String,
    profile: Option<String>,
    path: Option<String>,
    tokens: Option<String>,
}

impl DrawerReads {
    pub fn refresh(&mut self, view: &ViewInfo) {
        self.remove(view.id);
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
        let mounted = host::views();
        let closed: Vec<_> =
            self.views.keys().filter(|id| !mounted.iter().any(|v| v.id == **id)).copied().collect();
        for id in closed {
            self.remove(id);
        }
    }

    pub fn finished(&mut self, session: &str) {
        let views: Vec<_> =
            self.views.iter().filter(|(_, r)| r.session == session).map(|(&id, _)| id).collect();
        if !views.is_empty() {
            for view in views {
                self.remove(view);
            }
            host::request_render();
        }
    }

    pub fn render(&mut self, view: &ViewInfo, enabled: bool) -> El {
        let child = view.surface == "child-details";
        let thread = prop(view, "thread").unwrap_or_default();
        interests::subscribe_view(
            view.id,
            &[interests::Interest::threads(interests::Topic::Threads, [thread.as_str()])],
        );
        let session = if child {
            prop(view, "session").filter(|id| {
                host::thread_tasks(&thread).iter().any(|t| t.kind == "local_agent" && &t.id == id)
            })
        } else {
            host::thread(&thread).and_then(|t| t.session_id)
        };
        let Some(session) = session else {
            return text("No session usage yet").text_color("text-muted");
        };
        if !enabled {
            return text("Codex usage unavailable while the provider is off")
                .text_color("text-muted");
        }
        let report = child && prop(view, "report").as_deref() == Some("yes");
        let steps = child && prop(view, "steps").as_deref() == Some("yes");
        let detail = if child { Detail::Child { report, steps } } else { Detail::Session };
        if !self.views.get(&view.id).is_some_and(|r| r.session == session && r.detail == detail) {
            self.remove(view.id);
            self.next_id += 1;
            let proc = format!("drawer-read-{}-{}", view.id, self.next_id);
            let mut read = Read {
                thread,
                session,
                detail,
                pending: None,
                cost: None,
                steps: vec![],
                report: None,
                history_done: !detail.history(),
                metadata_done: false,
                published: false,
                request: proc.clone(),
                profile: None,
                path: None,
                tokens: None,
            };
            match read.start(&proc) {
                Ok(()) => read.pending = Some((proc.clone(), Lines::from_offset(&proc, 0))),
                Err(e) => {
                    process::kill(&proc);
                    read.cost = Some(format!("Couldn’t read Codex usage: {e}"));
                }
            }
            self.views.insert(view.id, read);
        }
        let read = &self.views[&view.id];
        let cost = read.cost.as_deref().unwrap_or("Reading Codex usage…");
        if child {
            let usage = read.tokens.iter().map(String::as_str).chain([cost]).collect::<Vec<_>>();
            return div().text_xs().text_color("text-faint").child(usage.join(" · "));
        }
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
            .when_some(read.tokens.as_deref(), |d, t| {
                d.child(text(t.to_owned()).text_color("text-muted"))
            })
    }

    pub fn recorded(&mut self, msg: &str) {
        let Some(data) = Value::parse(msg) else { return };
        let request = data.get("request").and_then(Value::as_str);
        if let Some(read) = self.views.values_mut().find(|r| Some(r.request.as_str()) == request) {
            read.tokens = str_field(&data, "tokens");
            host::request_render();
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
                    read.cost = Some(match result {
                        Some(r) => billing(r, &read.session),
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
                        read.report = turn
                            .get("items")
                            .and_then(Value::as_array)
                            .and_then(|items| items.iter().rev().find_map(rpc::final_answer))
                            .map(str::to_owned);
                        if matches!(read.detail, Detail::Child { steps: true, .. })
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
                        read.steps = entries
                            .iter()
                            .filter_map(|e| saved_step(e.get("item")?))
                            .take(8)
                            .collect();
                        read.steps.reverse();
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if read.cost.is_some() && read.history_done && read.metadata_done {
            read.pending = None;
            process::kill(proc);
        }
        if changed {
            read.publish_child();
            host::request_render();
        }
    }

    pub fn exited(&mut self, proc: &str) {
        self.output(proc);
        if let Some(read) =
            self.views.values_mut().find(|r| r.pending.as_ref().is_some_and(|(p, _)| p == proc))
        {
            read.pending = None;
            read.cost.get_or_insert_with(|| "Codex exited before reporting usage".into());
            host::request_render();
        }
        process::forget(proc);
    }
}

impl Read {
    // The Agents plugin owns the card and its keyboard actions. Supply the
    // missing transcript fields when the asynchronous read completes.
    fn publish_child(&mut self) {
        if matches!(self.detail, Detail::Child { .. })
            && self.history_done
            && self.metadata_done
            && !self.published
        {
            self.published = true;
            let opt = |s: &Option<String>| s.as_deref().map_or(Value::Null, string);
            let details = object([
                ("profile", opt(&self.profile)),
                ("path", opt(&self.path)),
                ("report", opt(&self.report)),
                ("steps", Value::Array(self.steps.clone())),
            ]);
            host::call_plugin(
                "hal.agents",
                "child-details",
                &[self.thread.clone(), self.session.clone(), details.to_string()],
            );
        }
    }

    fn metadata(&mut self, result: Option<&Value>) {
        self.metadata_done = true;
        if let Some(thread) = result
            .and_then(|r| r.get("thread"))
            .filter(|t| t.get("id").and_then(Value::as_str) == Some(&self.session))
        {
            self.profile = str_field(thread, "model").map(|model| {
                str_field(thread, "reasoningEffort")
                    .map_or(model.clone(), |effort| format!("{model} · {effort}"))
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
                self.path = Some(path);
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
        if self.detail.history() {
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

fn saved_step(item: &Value) -> Option<Value> {
    let (name, input) = rpc::tool(item)?;
    let summary = ["command", "file_path", "query", "duration", "description"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .unwrap_or_default();
    let status = match item.get("status").and_then(Value::as_str) {
        Some("inProgress") => "running",
        Some("failed" | "declined") => "failed",
        _ if item.get("exitCode").and_then(Value::as_f64).is_some_and(|c| c != 0.) => "failed",
        _ => "done",
    };
    Some(object([
        ("name", string(&name)),
        ("summary", string(&summary.chars().take(240).collect::<String>())),
        ("status", string(status)),
    ]))
}

fn billing(result: &Value, thread: &str) -> String {
    let usage = result
        .get("threadUsage")
        .filter(|u| u.get("threadId").and_then(Value::as_str) == Some(thread));
    let amount = |field| {
        usage?.get(field)?.as_f64().filter(|v| v.is_finite() && *v >= 0.).map(|v| v / 1_000_000.)
    };
    if let Some(usd) = amount("nativeUsageUsdMicros") {
        return format!("${usd:.4}");
    }
    if let Some(usd) = amount("estimatedUsageUsdMicros") {
        return format!("${usd:.4} estimated");
    }
    if let Some(credits) = amount("estimatedUsageCreditsMicros") {
        return format!("{credits:.4} credits estimated");
    }
    "Codex hasn’t reported a cost".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_command_keeps_its_description_and_exit_status() {
        let item = Value::parse(r#"{"type":"commandExecution","command":"cargo check","status":"completed","exitCode":1}"#).unwrap();
        let step = saved_step(&item).unwrap();
        assert_eq!(str_field(&step, "name").as_deref(), Some("Bash"));
        assert_eq!(str_field(&step, "summary").as_deref(), Some("cargo check"));
        assert_eq!(str_field(&step, "status").as_deref(), Some("failed"));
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
            (r#"{"threadId":"other","nativeUsageUsdMicros":10}"#, "Codex hasn’t reported a cost"),
            ("null", "Codex hasn’t reported a cost"),
        ] {
            assert_eq!(
                billing(&object([("threadUsage", Value::parse(data).unwrap())]), "t"),
                expected
            );
        }
    }
}
