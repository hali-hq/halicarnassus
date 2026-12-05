//! Short-lived, read-only app-server connections for discovery outside a thread.
use hal_sdk::{
    agent::ImportedSkills,
    host, import as importer,
    json::Value,
    process::{self, Lines, Spawn},
    timer_token,
};
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    Codex, import,
    rpc::{self, object, str_field, string},
    skills,
};

pub(super) enum Query {
    /// A folder's skills, with the skills to import there (if any): set up
    /// as a thread's would be (`Codex::start`), then listed.
    Skills(String, Option<ImportedSkills>),
    List(Vec<importer::Offer>),
    Load(String, importer::Conversation),
    Account,
}

struct Job {
    query: Query,
    lines: Lines,
    next: u64,
    cursors: BTreeSet<String>,
    /// A `Skills` query's setup, and the step whose answer comes next.
    setup: Option<(skills::Setup, &'static str)>,
}

#[derive(Default)]
pub(super) struct Queries {
    jobs: BTreeMap<String, Job>,
    pub account: Option<String>,
    pub login: bool,
}

impl Queries {
    pub fn recover_imports() {
        let pending: Vec<String> = hal_sdk::session::load("catalog-imports").unwrap_or_default();
        for id in pending {
            let result = if id.is_empty() {
                importer::offer(&[], true)
            } else {
                importer::deliver(&id, Err("Codex reloaded during import. Try again.".into()))
            };
            if let Err(e) = result {
                host::log(&e);
            }
        }
        hal_sdk::session::remove("catalog-imports");
    }

    fn save_imports(&self) {
        let pending: Vec<String> = self
            .jobs
            .values()
            .filter_map(|j| match &j.query {
                Query::List(_) => Some(String::new()),
                Query::Load(id, _) => Some(id.clone()),
                _ => None,
            })
            .collect();
        hal_sdk::session::save("catalog-imports", &pending);
    }
    pub fn cancel_all(&mut self) {
        let ids: Vec<_> = self.jobs.keys().cloned().collect();
        for id in ids {
            self.finish(&id, Err("Codex was turned off.".into()));
        }
        self.account = None;
        self.login = false;
    }

    pub fn owns(id: &str) -> bool {
        id.starts_with("catalog:")
    }
    pub fn start(&mut self, query: Query) -> Result<(), String> {
        // A folder's probe with other skills replaces the one running: only
        // the newest reports (the app drops reports given older skills).
        if let Query::Skills(cwd, imports) = &query {
            let older: Vec<String> = self
                .jobs
                .iter()
                .filter(|(_, job)| {
                    matches!(&job.query, Query::Skills(c, i) if c == cwd && i != imports)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in older {
                self.finish(&id, Err("replaced by a probe with newer skills".into()));
            }
        }
        if self.jobs.values().any(|job| match (&job.query, &query) {
            (Query::Skills(a, x), Query::Skills(b, y)) => a == b && x == y,
            (Query::Load(a, _), Query::Load(b, _)) => a == b,
            (Query::List(_), Query::List(_)) | (Query::Account, Query::Account) => true,
            _ => false,
        }) {
            return Ok(());
        }
        let id = timer_token("catalog");
        let mut proc = Spawn::new(["/usr/bin/env", "codex", "app-server"]);
        if let Query::Skills(cwd, _) = &query {
            proc = proc.cwd(cwd);
        }
        proc.start(&id)?;
        let init = rpc::request(
            1,
            "initialize",
            object([
                (
                    "clientInfo",
                    object([
                        ("name", string("halicarnassus")),
                        ("version", string(env!("CARGO_PKG_VERSION"))),
                    ]),
                ),
                ("capabilities", object([("experimentalApi", Value::Bool(true))])),
            ]),
        );
        let importing = matches!(query, Query::Load(..) | Query::List(_));
        self.jobs.insert(
            id.clone(),
            Job {
                query,
                lines: Lines::from_offset(&id, 0),
                next: 1,
                cursors: BTreeSet::new(),
                setup: None,
            },
        );
        if importing {
            self.save_imports();
        }
        host::set_timer(60_000, &id);
        if let Err(err) = Codex::write(&id, &init) {
            self.finish(&id, Err(err.clone()));
            return Err(err);
        }
        Ok(())
    }
    pub fn finish(&mut self, id: &str, result: Result<(), String>) {
        let Some(job) = self.jobs.remove(id) else { return };
        process::kill(id);
        if let Err(ref e) = result {
            host::log(&format!("[codex] catalog: {e}"));
        }
        if matches!(job.query, Query::Load(..) | Query::List(_)) {
            self.save_imports();
        }
        let delivered = match job.query {
            Query::List(offers) => importer::offer(&offers, true),
            Query::Load(thread, data) => importer::deliver(&thread, result.map(|()| &data)),
            _ => Ok(()),
        };
        if let Err(err) = delivered {
            host::log(&err);
        }
    }
    pub fn output(&mut self, id: &str) {
        let Some(job) = self.jobs.get_mut(id) else { return };
        for line in job.lines.read() {
            let Some(msg) = Value::parse(&line) else { continue };
            if msg.get("id").and_then(Value::as_f64) != Some(job.next as f64) {
                continue;
            }
            let result = msg.get("result");
            // A skill setup's step handles its own failures.
            let setup_answer = job.next > 1 && matches!(job.query, Query::Skills(..));
            if result.is_none() && !setup_answer {
                let err = msg
                    .get("error")
                    .and_then(|e| str_field(e, "message"))
                    .unwrap_or_else(|| "Missing response".into());
                self.finish(id, Err(err));
                return;
            }
            let result = result.unwrap_or(&Value::Null);
            if job.next == 1
                && let Err(err) = Codex::write(id, &rpc::notification("initialized"))
            {
                self.finish(id, Err(err));
                return;
            }
            let mut cursor = None;
            let next = match &mut job.query {
                // Set up as a thread's would be (`skills::Setup`), then list.
                Query::Skills(cwd, imports) => {
                    let next = match &mut job.setup {
                        None => {
                            let setup =
                                skills::Setup::new(cwd, Some(builtin_skills()), imports.clone());
                            let next = setup.start();
                            job.setup = Some((setup, ""));
                            next
                        }
                        Some((setup, step)) => setup.answer(step, &msg),
                    };
                    match next {
                        skills::Next::Request(purpose, method, params) => {
                            if let Some((_, step)) = &mut job.setup {
                                *step = purpose;
                            }
                            Some((method, params))
                        }
                        skills::Next::Done => {
                            if msg.get("result").is_some()
                                && let Some((setup, _)) = &job.setup
                            {
                                skills::publish(cwd, result, setup);
                            }
                            None
                        }
                        // Its list can't be trusted: tell nothing.
                        skills::Next::Failed | skills::Next::Kept => {
                            self.finish(id, Err("Codex couldn't set its skills up".into()));
                            return;
                        }
                    }
                }
                Query::Account if job.next == 1 => {
                    Some(("account/read", object([("refreshToken", Value::Bool(false))])))
                }
                Query::Account => {
                    let account = result.get("account");
                    self.login = account == Some(&Value::Null)
                        && result.get("requiresOpenaiAuth") == Some(&Value::Bool(true));
                    self.account = account
                        .and_then(|a| str_field(a, "email").or_else(|| str_field(a, "type")));
                    None
                }
                Query::List(offers) => {
                    if job.next > 1 {
                        offers.extend(
                            result
                                .get("data")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(import::offer),
                        );
                        cursor = str_field(result, "nextCursor");
                    }
                    (job.next == 1 || cursor.is_some()).then(|| {
                        (
                            "thread/list",
                            object([
                                ("currentAccountOnly", Value::Bool(true)),
                                ("sourceKinds", Value::Array(vec![string("cli")])),
                                ("cursor", cursor.as_deref().map_or(Value::Null, string)),
                                ("limit", Value::Number(100.)),
                            ]),
                        )
                    })
                }
                Query::Load(thread, _) if job.next == 1 => {
                    Some(("thread/read", object([("threadId", string(thread))])))
                }
                Query::Load(thread, data) => {
                    match history_page(thread, data, job.next, result, &mut cursor) {
                        Ok(next) => next,
                        Err(err) => {
                            self.finish(id, Err(err));
                            return;
                        }
                    }
                }
            };
            let Some((method, params)) = next else {
                self.finish(id, Ok(()));
                return;
            };
            if let Some(cursor) = cursor
                && !job.cursors.insert(cursor)
            {
                self.finish(id, Err("Repeated history cursor".into()));
                return;
            }
            job.next += 1;
            if let Err(err) = Codex::write(id, &rpc::request(job.next, method, params)) {
                self.finish(id, Err(err));
                return;
            }
        }
    }
}

/// The app's skills folder (as `skills_dir` names it at thread start).
fn builtin_skills() -> String {
    format!("{}/agent-skills", host::app_info().data_dir)
}

fn history_page(
    thread: &str,
    data: &mut importer::Conversation,
    next: u64,
    result: &Value,
    cursor: &mut Option<String>,
) -> Result<Option<(&'static str, Value)>, String> {
    if next == 2 {
        let Some(meta) = result
            .get("thread")
            .and_then(import::conversation)
            .filter(|v| v.session.as_deref() == Some(thread))
        else {
            return Err("Invalid Codex thread metadata".into());
        };
        *data = meta;
    } else {
        let Some(turns) = result.get("data").and_then(Value::as_array) else {
            return Err("Invalid Codex history page".into());
        };
        for turn in turns {
            import::append(turn, &mut data.items);
        }
        *cursor = str_field(result, "nextCursor");
    }
    Ok((next == 2 || cursor.is_some()).then(|| {
        (
            "thread/turns/list",
            object([
                ("threadId", string(thread)),
                ("itemsView", string("full")),
                ("sortDirection", string("asc")),
                ("limit", Value::Number(10.)),
                ("cursor", cursor.as_deref().map_or(Value::Null, string)),
            ]),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_reads_oldest_first_and_follows_cursor_until_complete() {
        let mut data = importer::Conversation::default();
        let mut cursor = None;
        let meta = Value::parse(
            r#"{"thread":{"id":"session","cwd":"/project","name":"Example","model":"model"}}"#,
        )
        .unwrap();
        let (_, params) =
            history_page("session", &mut data, 2, &meta, &mut cursor).unwrap().unwrap();
        assert_eq!(str_field(&params, "sortDirection").as_deref(), Some("asc"));
        let page=Value::parse(r#"{"nextCursor":"next","data":[{"status":"completed","items":[{"type":"userMessage","content":[{"type":"text","text":"hello"}]},{"type":"agentMessage","text":"answer"}]}]}"#).unwrap();
        let (_, params) =
            history_page("session", &mut data, 3, &page, &mut cursor).unwrap().unwrap();
        assert_eq!(str_field(&params, "cursor").as_deref(), Some("next"));
        assert_eq!(data.session.as_deref(), Some("session"));
        assert_eq!(data.provider.as_deref(), Some("hal.codex"));
        assert!(
            matches!(&data.items[..],[importer::Item::User(q),importer::Item::Assistant(a),importer::Item::TurnEnd(_)] if q=="hello" && a=="answer")
        );
        let end = Value::parse(r#"{"data":[],"nextCursor":null}"#).unwrap();
        assert!(history_page("session", &mut data, 4, &end, &mut cursor).unwrap().is_none());
        assert!(history_page("different", &mut data, 2, &meta, &mut cursor).is_err());
    }
}
