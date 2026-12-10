//! Read-only analytics over the same committed data the host writes.
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use turso::{Connection, Database};
use turso_ast::{Cmd, Stmt};
use turso_parser::parser::Parser;

// The project index includes archived threads and maps worktrees to their parent project.
// A conversation with no project (live or archived) has the project '' and a retained but
// unlisted thread a NULL one.
pub(super) const THREAD_STATS_VIEW: &str = "CREATE TEMP VIEW thread_stats AS
    WITH membership AS (
      SELECT json_extract(p.value,'$.path') AS project, t.value AS id, 0 AS archived
      FROM settings s, json_each(s.value,'$.projects') p, json_each(p.value,'$.threads') t
      WHERE s.key='index'
      UNION ALL
      SELECT '', t.value, 0
      FROM settings s, json_each(s.value,'$.projectless.threads') t WHERE s.key='index'
      UNION ALL
      SELECT json_extract(a.value,'$.project'), json_extract(a.value,'$.id'), 1
      FROM settings s, json_each(s.value,'$.archived') a WHERE s.key='index'
    )
    SELECT t.id, json_extract(metadata,'$.title') AS title,
      coalesce(json_extract(metadata,'$.provider'),'hal.claude') AS provider,
      json_extract(metadata,'$.cwd') AS cwd, m.project, coalesce(m.archived,0) AS archived,
      json_extract(metadata,'$.created_at') AS created_at,
      json_extract(metadata,'$.updated_at') AS updated_at
    FROM threads t LEFT JOIN membership m ON m.id=t.id";

// Reconciled per-turn usage, coverage, attribution, and observable queue/response latency.
pub(super) const TURN_USAGE_VIEW: &str = "CREATE TEMP VIEW turn_usage AS
    SELECT
      u.thread_id,
      s.title AS thread_title,
      s.cwd,
      s.project,
      s.archived,
      u.turn_index,
      u.turn_id,
      u.user_item_id,
      u.end_item_id,
      u.provider,
      u.requested_model,
      u.resolved_model,
      u.models,
      u.effort,
      u.status,
      u.submitted_at_ms,
      u.dispatched_at_ms,
      u.first_response_at_ms,
      u.ended_at_ms,
      u.activity_at,
      CASE
        WHEN u.submitted_at_ms IS NOT NULL
          AND u.dispatched_at_ms IS NOT NULL
          AND u.dispatched_at_ms >= u.submitted_at_ms
        THEN u.dispatched_at_ms - u.submitted_at_ms
        ELSE NULL
      END AS queue_ms,
      CASE
        WHEN u.dispatched_at_ms IS NOT NULL
          AND u.first_response_at_ms IS NOT NULL
          AND u.first_response_at_ms >= u.dispatched_at_ms
        THEN u.first_response_at_ms - u.dispatched_at_ms
        ELSE NULL
      END AS response_latency_ms,
      u.token_coverage,
      u.tokens_measured,
      u.usd_coverage,
      u.usd_measured,
      u.input_tokens,
      u.output_tokens,
      u.cache_read_tokens,
      u.cache_written_5m_tokens,
      u.cache_written_1h_tokens,
      u.total_tokens,
      u.main_input_tokens,
      u.main_output_tokens,
      u.main_cache_read_tokens,
      u.main_cache_written_5m_tokens,
      u.main_cache_written_1h_tokens,
      u.sub_input_tokens,
      u.sub_output_tokens,
      u.sub_cache_read_tokens,
      u.sub_cache_written_5m_tokens,
      u.sub_cache_written_1h_tokens,
      u.cost_usd,
      u.main_cost_usd,
      u.sub_cost_usd,
      u.saved_usd,
      u.request_count,
      u.main_request_count,
      u.sub_request_count,
      u.tool_call_count
    FROM turns u
    JOIN thread_stats s ON s.id=u.thread_id";

pub async fn run(args: &[String]) -> Result<String> {
    let (format, sql) = match args {
        [sql] => ("json", sql),
        [flag, format, sql] if flag == "--format" => (format.as_str(), sql),
        _ => bail!("Usage: hal query [--format json|csv] '<SELECT ...>'"),
    };
    ensure!(matches!(format, "json" | "csv"), "Choose --format json or csv");
    execute(&*shared_reader(&QUERY).await?, sql, format).await.map_err(with_schema)
}

/// Added to an error that names a missing table or column: guessed names are
/// the commonest `hal query` mistake.
const SCHEMA_HINT: &str = "The main tables and views:
  thread_stats: id, title, provider, cwd, project, archived, created_at, updated_at
  threads: id, metadata (JSON: $.title, $.cwd, $.work_dir, $.provider, $.model, $.parent.thread)
  items: thread_id, position, item_id, payload (JSON: $.at, $.kind.User.text,
    $.kind.Assistant.text, $.kind.Tool.name, .input, .output.content, .output.is_error)
  turn_usage: per-turn usage and cost (`hal query --help` lists its columns)
They join on thread_stats.id = threads.id = items.thread_id.";

fn with_schema(error: anyhow::Error) -> anyhow::Error {
    let text = error.to_string();
    if text.contains("no such column") || text.contains("no such table") {
        anyhow::anyhow!("{text}\n\n{SCHEMA_HINT}")
    } else {
        error
    }
}

/// A read-only connection to `db` with the `thread_stats` and `turn_usage`
/// views. Turso takes the write lock to create a view, even a temporary one:
/// made while a save writes, they wait for it (up to `WRITE_LOCK_WAIT`), so
/// the store's reads share one connection that makes them once
/// (`shared_reader`).
pub(super) async fn reader(db: &Database) -> Result<Connection> {
    let c = db.connect()?;
    c.busy_timeout(super::database::WRITE_LOCK_WAIT)?;
    // Turso's busy timeout waits out a save holding the lock, but a lock
    // taken as the save commits can fail at once with "database is locked"
    // (an error, which its busy handler never sees): make the view again,
    // for as long as the busy timeout would have waited.
    let deadline = std::time::Instant::now() + super::database::WRITE_LOCK_WAIT;
    for view in [THREAD_STATS_VIEW, TURN_USAGE_VIEW] {
        loop {
            match c.execute(view, ()).await {
                Err(turso::Error::Busy(_)) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                made => {
                    made?;
                    break;
                }
            }
        }
    }
    c.execute("PRAGMA query_only=1", ()).await?;
    c.set_query_timeout(Duration::from_secs(10))?;
    Ok(c)
}

/// A kept read connection: `shared_reader` makes it on first use.
pub(super) type Reader = futures::lock::Mutex<Option<Connection>>;

/// `hal query`'s read connection.
static QUERY: Reader = futures::lock::Mutex::new(None);
/// The usage pane's read connection, so it never waits on a `hal query`.
pub(super) static USAGE: Reader = futures::lock::Mutex::new(None);

/// The store's read connection in `slot` (`reader`), made on first use:
/// reads on it never take the write lock, so they run while a save writes.
/// One read at a time on each. A failure to make it is tried again on the
/// next, and one left in a transaction (a failed `COMMIT` or a panic) is
/// replaced: dropping it rolls back, so it doesn't hold an old snapshot.
#[expect(clippy::expect_used, reason = "the slot is filled just above, under the same lock")]
pub(super) async fn shared_reader(
    slot: &'static Reader,
) -> Result<futures::lock::MappedMutexGuard<'static, Option<Connection>, Connection>> {
    let mut slot = slot.lock().await;
    if slot.as_ref().is_some_and(|c| !c.is_autocommit().unwrap_or(false)) {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(reader(super::database::database()?).await?);
    }
    Ok(futures::lock::MutexGuard::map(slot, |c| c.as_mut().expect("made above")))
}

async fn execute(c: &Connection, sql: &str, format: &str) -> Result<String> {
    ensure!(sql.len() <= 64 * 1024, "SQL exceeds 64 KiB");
    let mut parser = Parser::new(sql.as_bytes());
    ensure!(
        matches!(parser.next_cmd()?, Some(Cmd::Stmt(Stmt::Select(_))))
            && parser.next_cmd()?.is_none(),
        "hal query accepts one read-only SELECT (including WITH)"
    );
    check_plan(c, sql).await?;
    let mut rows = c.query(sql, ()).await?;
    let columns = rows.column_names();
    let mut output = if format == "csv" {
        csv_record(&columns)
    } else {
        format!("{{\"columns\":{},\"rows\":[", serde_json::to_string(&columns)?)
    };
    let mut count = 0;
    while let Some(row) = rows.next().await? {
        ensure!(count < 10_000, "More than 10,000 rows; aggregate or add LIMIT");
        let values =
            (0..columns.len()).map(|i| cell(row.get_value(i)?)).collect::<Result<Vec<_>>>()?;
        if format == "csv" {
            output.push_str(&csv_record(
                &values
                    .into_iter()
                    .map(|value| match value {
                        Value::Null => String::new(),
                        Value::String(s) => s,
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>(),
            ));
        } else {
            if count > 0 {
                output.push(',');
            }
            output.push_str(&serde_json::to_string(&values)?);
        }
        ensure!(
            output.len() <= 4 * 1024 * 1024,
            "Result exceeds 4 MiB; select fewer or smaller values"
        );
        count += 1;
    }
    if format == "json" {
        output.push_str("]}");
    }
    Ok(output)
}

// Even a SELECT can invoke a function with external effects. Check resolved functions in
// the engine's program so names in quotes, nested queries and views receive the same check.
async fn check_plan(c: &Connection, sql: &str) -> Result<()> {
    let mut plan = c.query(format!("EXPLAIN {sql}"), ()).await?;
    while let Some(instruction) = plan.next().await? {
        match instruction.get::<String>(1)?.as_str() {
            "VOpen" => {
                // Turso's EXPLAIN comment gives the resolved table name, even through an alias.
                // PRAGMA virtual tables can execute engine operations when read.
                let table = instruction.get::<String>(7)?;
                ensure!(
                    matches!(
                        table.trim(),
                        "table json_each" | "table json_tree" | "json_each" | "json_tree"
                    ),
                    "Virtual table {table} is unavailable in read-only analytics"
                );
                continue;
            }
            "Function" => {}
            _ => continue,
        }
        let function = instruction.get::<String>(5)?;
        let name = function.split('(').next().unwrap_or(&function);
        ensure!(
            matches!(
                name,
                "abs"
                    | "round"
                    | "ceil"
                    | "floor"
                    | "sign"
                    | "mod"
                    | "sqrt"
                    | "lower"
                    | "upper"
                    | "length"
                    | "octet_length"
                    | "substr"
                    | "substring"
                    | "trim"
                    | "ltrim"
                    | "rtrim"
                    | "replace"
                    | "instr"
                    | "like"
                    | "glob"
                    | "typeof"
                    | "unicode"
                    | "hex"
                    | "quote"
                    | "date"
                    | "time"
                    | "datetime"
                    | "strftime"
                    | "unixepoch"
                    | "julianday"
                    | "timediff"
                    | "min"
                    | "max"
                    | "coalesce"
                    | "ifnull"
                    | "nullif"
                    | "iif"
                    | "json"
                    | "json_type"
                    | "json_array"
                    | "json_object"
                    | "json_array_length"
                    | "json_extract"
                    | "json_valid"
                    | "->"
                    | "->>"
            ),
            "Function {function} is unavailable in read-only analytics"
        );
    }
    Ok(())
}

fn cell(value: turso::Value) -> Result<Value> {
    Ok(match value {
        turso::Value::Null => Value::Null,
        turso::Value::Text(s) => Value::String(s),
        turso::Value::Integer(i) => json!(i),
        turso::Value::Real(f) if f.is_finite() => json!(f),
        turso::Value::Real(_) => bail!("Non-finite number; cast it to TEXT"),
        turso::Value::Blob(_) => bail!("Binary result; use hex(column) to return text"),
    })
}

fn csv_record(fields: &[String]) -> String {
    let mut out = String::new();
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if field.contains([',', '"', '\r', '\n']) {
            out.push('"');
            out.push_str(&field.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(field);
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ThreadWrite, database};

    #[test]
    fn a_missing_column_or_table_shows_what_can_be_read() {
        for missing in ["no such column: s.thread_id", "no such table: kv"] {
            let text = with_schema(anyhow::anyhow!("{missing}")).to_string();
            assert!(text.starts_with(missing), "{text}");
            assert!(text.contains("thread_stats: id, title"), "{text}");
        }
        let other = with_schema(anyhow::anyhow!("database is locked")).to_string();
        assert_eq!(other, "database is locked");
    }

    /// A save holding the write lock: a query on a reader made before it reads
    /// what was committed; a reader made during it waits for the save.
    /// (Making the views takes the write lock: per query, that failed with
    /// "database is locked".)
    #[test]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the database stays open for its connections to the end"
    )]
    fn queries_run_while_a_save_writes() {
        futures::executor::block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let db = turso::Builder::new_local(dir.join("q.db").to_str().unwrap())
                .build()
                .await
                .unwrap();
            let w = db.connect().unwrap();
            w.execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY,metadata TEXT);
                 CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);
                 PRAGMA journal_mode=WAL;",
            )
            .await
            .unwrap();
            w.execute_batch(database::TURNS_SCHEMA).await.unwrap();
            w.execute("INSERT INTO threads VALUES ('a','{}')", ()).await.unwrap();
            let c = reader(&db).await.unwrap();
            w.execute("BEGIN IMMEDIATE", ()).await.unwrap();
            w.execute("INSERT INTO threads VALUES ('b','{}')", ()).await.unwrap();
            let rows = execute(&c, "SELECT count(*) FROM thread_stats", "json").await.unwrap();
            assert_eq!(rows, r#"{"columns":["count(*)"],"rows":[[1]]}"#);
            let save = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                futures::executor::block_on(w.execute("COMMIT", ())).unwrap();
            });
            let late = reader(&db).await.unwrap();
            save.join().unwrap();
            for c in [&late, &c] {
                let rows = execute(c, "SELECT count(*) FROM thread_stats", "json").await.unwrap();
                assert_eq!(rows, r#"{"columns":["count(*)"],"rows":[[2]]}"#, "sees the commit");
            }
            drop((c, late));
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn reads_saved_threads_and_rejects_changes() {
        futures::executor::block_on(async {
            let db = turso::Builder::new_local(":memory:").build().await.unwrap();
            let writer = db.connect().unwrap();
            writer
                .execute_batch(
                    r#"CREATE TABLE threads(id TEXT PRIMARY KEY,metadata TEXT);
                CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);"#,
                )
                .await
                .unwrap();
            writer.execute_batch(database::TURNS_SCHEMA).await.unwrap();
            writer.execute_batch(r#"INSERT INTO settings VALUES ('index','{"projects":[{"path":"/p","threads":["a"]}],"projectless":{"threads":["d"]},"archived":[{"id":"b","project":"/q"}]}');
                INSERT INTO threads VALUES ('a','{"created_at":1609459200}'),('b','{"provider":"hal.codex"}'),('c','{}'),('d','{}');"#).await.unwrap();
            drop(writer);
            let c = reader(&db).await.unwrap();
            let query = |sql| execute(&c, sql, "json");
            let stats = query("WITH all_threads AS (SELECT * FROM thread_stats) SELECT id,project,archived,provider FROM all_threads ORDER BY id").await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&stats).unwrap()["rows"],
                json!([
                    ["a", "/p", 0, "hal.claude"],
                    ["b", "/q", 1, "hal.codex"],
                    ["c", null, 0, "hal.claude"],
                    ["d", "", 0, "hal.claude"]
                ])
            );
            let grouped = query("SELECT date(created_at,'unixepoch','localtime') AS day, provider, count(*) FROM thread_stats GROUP BY day,provider").await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&grouped).unwrap()["rows"].as_array().unwrap().len(),
                3
            );
            assert_eq!(
                execute(&c, "SELECT 'a,b' AS title, 'x\"y' AS note, NULL AS empty", "csv")
                    .await
                    .unwrap(),
                "title,note,empty\n\"a,b\",\"x\"\"y\",\n"
            );
            let empty = query("SELECT id FROM thread_stats WHERE 0").await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&empty).unwrap(),
                json!({"columns":["id"],"rows":[]})
            );
            assert_eq!(csv_record(&["line 1\nline 2".into()]), "\"line 1\nline 2\"\n");
            for sql in [
                "DELETE FROM threads",
                "WITH x AS (SELECT 1) DELETE FROM threads",
                "SELECT 1; DROP TABLE threads",
                "PRAGMA query_only=off",
                "ATTACH ':memory:' AS other",
                "SELECT load_extension('unavailable')",
                "SELECT randomblob(8)",
                "SELECT * FROM pragma_table_info('threads') AS json_each",
                "WITH x AS (SELECT 'ignored') SELECT (SELECT \"randomblob\"(8)) FROM x",
                "WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x WHERE n<10001) SELECT n FROM x",
            ] {
                assert!(query(sql).await.is_err(), "{sql}");
            }
            assert_eq!(
                serde_json::from_str::<Value>(
                    &query("SELECT count(*) FROM threads").await.unwrap()
                )
                .unwrap()["rows"],
                json!([[4]])
            );
        });
    }

    fn claude_and_codex_docs(day1_s: u64) -> Vec<Value> {
        let day1_ms = day1_s * 1000;
        vec![
            // 1. Claude modern: overlapping main+subagent requests + TurnUsage (no double count),
            //    genuine zero turn, and an interrupted turn with partial observed requests.
            json!({
            "id": "t-claude",
                "title": "Claude thread",
                "cwd": "/repo",
                "provider": "hal.claude",
                "model": "hal.claude:opus",
                "effort": "high",
                "mode": "Auto",
                "total_cost": 1.0,
                "created_at": day1_s,
                "updated_at": day1_s + 120,
                "turns": [
                    {
                        "id": "turn-c1",
                        "user_item": 1,
                        "end_item": 5,
                        "provider": "hal.claude",
                        "requested_model": "hal.claude:opus",
                        "resolved_model": "claude-opus-4-6",
                        "effort": "high",
                        "submitted_at_ms": day1_ms + 1_000,
                        "dispatched_at_ms": day1_ms + 1_400,
                        "first_response_at_ms": day1_ms + 2_250,
                        "ended_at_ms": day1_ms + 10_000,
                        "status": "completed",
                        "turn_usage_reported": true
                    },
                    {
                        "id": "turn-c2",
                        "user_item": 6,
                        "end_item": 7,
                        "provider": "hal.claude",
                        "requested_model": "hal.claude:opus",
                        "resolved_model": "claude-opus-4-6",
                        "effort": "high",
                        "submitted_at_ms": day1_ms + 20_000,
                        "dispatched_at_ms": day1_ms + 20_050,
                        "ended_at_ms": day1_ms + 20_100,
                        "status": "completed",
                        "turn_usage_reported": true
                    },
                    {
                        "id": "turn-c3",
                        "user_item": 8,
                        "end_item": 10,
                        "provider": "hal.claude",
                        "requested_model": "hal.claude:opus",
                        "resolved_model": "claude-opus-4-6",
                        "effort": "high",
                        "submitted_at_ms": day1_ms + 30_000,
                        "dispatched_at_ms": day1_ms + 30_200,
                        "first_response_at_ms": day1_ms + 31_000,
                        "ended_at_ms": day1_ms + 35_000,
                        "status": "interrupted",
                        "interrupted": true
                    }
                ],
                "tokens": {
                    "requests": [
                        {"turn": "turn-c1", "item": 2, "at_ms": day1_ms + 2_250, "model": "claude-opus-4-6", "in": 100, "out": 50, "read": 1000, "w5m": 200},
                        {"turn": "turn-c1", "at_ms": day1_ms + 5_000, "model": "claude-opus-4-6", "sub": "toolu_1", "in": 200, "out": 10, "read": 500, "w1h": 100},
                        {"turn": "turn-c3", "item": 9, "at_ms": day1_ms + 31_000, "model": "claude-opus-4-6", "in": 20, "out": 15, "read": 400}
                    ],
                    "turns": [
                        {"turn": "turn-c1", "item": 5, "at_ms": day1_ms + 10_000, "models": [{"model": "claude-opus-4-6", "in": 300, "out": 350, "read": 1500, "w5m": 200, "w1h": 100, "cost": 0.75}]},
                        {"turn": "turn-c2", "item": 7, "at_ms": day1_ms + 20_100, "models": []}
                    ]
                },
                "items": [
                    {"id": 1, "turn_id": "turn-c1", "at": day1_s + 1, "kind": {"User": {"text": "do work", "attachments": []}}},
                    {"id": 2, "turn_id": "turn-c1", "at": day1_s + 2, "kind": {"Assistant": {"text": "on it", "streaming": false}}},
                    {"id": 3, "turn_id": "turn-c1", "at": day1_s + 3, "kind": {"Tool": {"id": "toolu_1", "name": "Agent", "input": {}}}},
                    {"id": 4, "turn_id": "turn-c1", "at": day1_s + 4, "kind": {"Tool": {"id": "toolu_2", "name": "Read", "input": {}}}},
                    {"id": 5, "turn_id": "turn-c1", "at": day1_s + 10, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 350}, "turn_cost": 0.75}}},
                    {"id": 6, "turn_id": "turn-c2", "at": day1_s + 20, "kind": {"User": {"text": "/status", "attachments": []}}},
                    {"id": 7, "turn_id": "turn-c2", "at": day1_s + 20, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 0}, "turn_cost": 0.0}}},
                    {"id": 8, "turn_id": "turn-c3", "at": day1_s + 30, "kind": {"User": {"text": "stop me", "attachments": []}}},
                    {"id": 9, "turn_id": "turn-c3", "at": day1_s + 31, "kind": {"Assistant": {"text": "partial", "streaming": false}}},
                    {"id": 10, "turn_id": "turn-c3", "at": day1_s + 35, "kind": {"TurnEnd": {"result": {"is_error": true, "subtype": "error_during_execution", "output_tokens": 15}, "turn_cost": 0.05}}}
                ]
            }),
            // 2. Codex: request-level fallback (main + subagent + cache read), no TurnUsage, no USD.
            json!({
                "id": "t-codex",
                "title": "Codex thread",
                "cwd": "/repo",
                "provider": "hal.codex",
                "model": "hal.codex:gpt-6",
                "mode": "Auto",
                "total_cost": 0.0,
                "created_at": day1_s,
                "updated_at": day1_s + 60,
                "turns": [
                    {
                        "id": "turn-x1",
                        "user_item": 1,
                        "end_item": 3,
                        "provider": "hal.codex",
                        "requested_model": "hal.codex:gpt-6",
                        "resolved_model": "gpt-6.2-astra",
                        "effort": "medium",
                        "submitted_at_ms": day1_ms + 50_000,
                        "dispatched_at_ms": day1_ms + 50_100,
                        "first_response_at_ms": day1_ms + 51_000,
                        "ended_at_ms": day1_ms + 55_000,
                        "status": "completed"
                    }
                ],
                "tokens": {
                    "requests": [
                        {"turn": "turn-x1", "at_ms": day1_ms + 51_000, "model": "gpt-6.2-astra", "in": 200, "out": 80, "read": 5000},
                        {"turn": "turn-x1", "at_ms": day1_ms + 52_000, "model": "gpt-6.2-astra", "sub": "codex-agent-c1", "in": 100, "out": 40, "read": 2000}
                    ],
                    "turns": []
                },
                "items": [
                    {"id": 1, "turn_id": "turn-x1", "at": day1_s + 50, "kind": {"User": {"text": "fix bug", "attachments": []}}},
                    {"id": 2, "turn_id": "turn-x1", "at": day1_s + 51, "kind": {"Tool": {"id": "codex-agent-c1", "name": "Agent", "input": {}}}},
                    {"id": 3, "turn_id": "turn-x1", "at": day1_s + 55, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}}
                ]
            }),
        ]
    }

    fn other_provider_docs(day1_s: u64) -> Vec<Value> {
        let day1_ms = day1_s * 1000;
        vec![
            // 3. Antigravity: TurnUsage only, no requests, no USD.
            json!({
                "id": "t-ag",
                "title": "AG thread",
                "cwd": "/repo",
                "provider": "hal.antigravity",
                "model": "hal.antigravity:gemini-4-neon",
                "mode": "Auto",
                "total_cost": 0.0,
                "created_at": day1_s,
                "updated_at": day1_s + 70,
                "tokens": {
                    "requests": [],
                    "turns": [
                        {"item": 2, "at_ms": day1_ms + 65_000, "models": [{"model": "gemini-4-neon", "in": 500, "out": 150, "read": 3000, "w5m": 400}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": day1_s + 60, "kind": {"User": {"text": "analyze", "attachments": []}}},
                    {"id": 2, "at": day1_s + 65, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 150}, "turn_cost": null}}}
                ]
            }),
            // 4. Local: instrumented turn with no usage reported (unreported) + turn with usage and no USD.
            json!({
                "id": "t-local",
                "title": "Local thread",
                "cwd": "/repo",
                "provider": "hal.local",
                "model": "hal.local:qwen",
                "mode": "Auto",
                "total_cost": 0.0,
                "created_at": day1_s,
                "updated_at": day1_s + 90,
                "turns": [
                    {"id": "turn-l1", "user_item": 1, "end_item": 2, "provider": "hal.local", "requested_model": "hal.local:qwen", "ended_at_ms": day1_ms + 75_000, "status": "completed"},
                    {"id": "turn-l2", "user_item": 3, "end_item": 4, "provider": "hal.local", "requested_model": "hal.local:qwen", "resolved_model": "qwen", "ended_at_ms": day1_ms + 85_000, "status": "completed", "turn_usage_reported": true}
                ],
                "tokens": {
                    "requests": [],
                    "turns": [
                        {"turn": "turn-l2", "item": 4, "at_ms": day1_ms + 85_000, "models": [{"model": "qwen", "in": 300, "out": 60}]}
                    ]
                },
                "items": [
                    {"id": 1, "turn_id": "turn-l1", "at": day1_s + 70, "kind": {"User": {"text": "hi", "attachments": []}}},
                    {"id": 2, "turn_id": "turn-l1", "at": day1_s + 75, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}},
                    {"id": 3, "turn_id": "turn-l2", "at": day1_s + 80, "kind": {"User": {"text": "again", "attachments": []}}},
                    {"id": 4, "turn_id": "turn-l2", "at": day1_s + 85, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 60}, "turn_cost": null}}}
                ]
            }),
            // 5. Historical Claude: cost-only timestamped, timeless cost-only, genuine zero, and unmeasured resumed.
            json!({
                "id": "t-hist",
                "title": "Old Claude",
                "cwd": "/repo",
                "mode": "Auto",
                "total_cost": 0.75,
                "created_at": day1_s,
                "updated_at": day1_s + 100,
                "items": [
                    {"id": 1, "at": day1_s + 90, "kind": {"User": {"text": "old 1", "attachments": []}}},
                    {"id": 2, "at": day1_s + 95, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 120}, "turn_cost": 0.25}}},
                    {"id": 3, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 200}, "turn_cost": 0.50}}},
                    {"id": 4, "at": day1_s + 96, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 0}, "turn_cost": 0.0}}},
                    {"id": 5, "at": day1_s + 97, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": null}}}
                ]
            }),
            // 6. Forked thread with inherited parent items: must contribute 0 turns.
            json!({
                "id": "t-fork",
                "title": "Forked Claude",
                "cwd": "/repo",
                "provider": "hal.claude",
                "mode": "Auto",
                "total_cost": 0.0,
                "forked_from_item": 5,
                "created_at": day1_s + 110,
                "updated_at": day1_s + 110,
                "items": [
                    {"id": 1, "at": day1_s + 90, "kind": {"User": {"text": "parent", "attachments": []}}},
                    {"id": 2, "at": day1_s + 95, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success", "output_tokens": 120}, "turn_cost": 0.25}}},
                    {"id": 5, "at": day1_s + 97, "kind": {"TurnEnd": {"result": {"is_error": false, "subtype": "success"}, "turn_cost": 0.10}}}
                ]
            }),
        ]
    }

    async fn assert_sql_matches_panel(db: &turso::Database, docs: &[Value]) {
        for doc in docs {
            let id = doc["id"].as_str().unwrap();
            let items = doc["items"].as_array().unwrap();
            let mut meta = doc.clone();
            meta["items"] = json!([]);
            let input = database::reconcile_input(id, &meta, items);
            let panel = crate::turn_usage::reconcile(&input);
            let mut panel_tokens = panel.main.tokens;
            panel_tokens.add(&panel.sub.tokens);

            let sql = format!(
                "SELECT count(*), coalesce(sum(input_tokens),0), coalesce(sum(output_tokens),0),
                    coalesce(sum(cache_read_tokens),0), coalesce(sum(cache_written_5m_tokens),0),
                    coalesce(sum(cache_written_1h_tokens),0), coalesce(sum(total_tokens),0),
                    sum(cost_usd), sum(main_cost_usd), sum(sub_cost_usd), sum(saved_usd)
                 FROM turn_usage WHERE thread_id='{id}'"
            );
            let res: Value = serde_json::from_str(
                &execute(&reader(db).await.unwrap(), &sql, "json").await.unwrap(),
            )
            .unwrap();
            let row = res["rows"][0].as_array().unwrap();
            assert_eq!(row[0].as_u64().unwrap(), u64::try_from(panel.turns.len()).unwrap(), "{id}");
            assert_eq!(row[1].as_u64().unwrap(), panel_tokens.input, "{id}");
            assert_eq!(row[2].as_u64().unwrap(), panel_tokens.output, "{id}");
            assert_eq!(row[3].as_u64().unwrap(), panel_tokens.read, "{id}");
            assert_eq!(row[4].as_u64().unwrap(), panel_tokens.w5m, "{id}");
            assert_eq!(row[5].as_u64().unwrap(), panel_tokens.w1h, "{id}");
            assert_eq!(row[6].as_u64().unwrap(), panel_tokens.total(), "{id}");
            let assert_opt_f64 = |sql_val: &Value, expected: Option<f64>, label: &str| match (
                sql_val.as_f64(),
                expected,
            ) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    assert!((a - b).abs() < 1e-9, "{id} {label}: sql={a} panel={b}")
                }
                (a, b) => panic!("{id} {label}: sql={a:?} panel={b:?}"),
            };
            assert_opt_f64(&row[7], panel.cost(), "cost_usd");
            assert_opt_f64(&row[8], panel.main.cost, "main_cost_usd");
            assert_opt_f64(&row[9], panel.sub.cost, "sub_cost_usd");
            assert_opt_f64(&row[10], panel.saved(), "saved_usd");
        }
    }

    #[test]
    fn turn_usage_view_reconciles_mixed_providers_coverage_latency_and_matches_panel_totals() {
        futures::executor::block_on(async {
            let db = turso::Builder::new_local(":memory:").build().await.unwrap();
            let c = db.connect().unwrap();
            c.execute_batch(
                "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE threads(id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
                 CREATE TABLE items(thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                   position INTEGER NOT NULL, item_id INTEGER NOT NULL, payload TEXT NOT NULL,
                   PRIMARY KEY(thread_id,position), UNIQUE(thread_id,item_id));",
            )
            .await
            .unwrap();
            c.execute_batch(database::TURNS_SCHEMA).await.unwrap();
            let idx = json!({
                "projects": [{"path": "/repo", "threads": ["t-claude", "t-codex", "t-ag", "t-local", "t-hist", "t-fork"]}],
                "archived": []
            });
            c.execute("INSERT INTO settings VALUES ('index', ?)", [idx.to_string()]).await.unwrap();
            drop(c);

            // Day 1: 2026-11-25 18:00:00 UTC (same calendar date across major offsets).
            let day1_s: u64 = 1_795_629_600;
            let mut docs = claude_and_codex_docs(day1_s);
            docs.extend(other_provider_docs(day1_s));

            let writes: Vec<ThreadWrite> = docs
                .iter()
                .map(|doc| {
                    ThreadWrite::new(
                        doc["id"].as_str().unwrap().to_owned(),
                        serde_json::to_vec(doc).unwrap(),
                    )
                })
                .collect();
            let refs: Vec<&ThreadWrite> = writes.iter().collect();
            database::commit(&db, &refs, &[], None).await.unwrap();

            // 1. Daily provider summary with coverage (measured turns out of eligible turns).
            let daily_sql = "SELECT
                provider,
                count(*) AS eligible_turns,
                sum(tokens_measured) AS measured_token_turns,
                sum(usd_measured) AS measured_usd_turns,
                sum(total_tokens) AS total_tokens,
                sum(cache_read_tokens) AS cache_read_tokens,
                sum(cache_written_5m_tokens + cache_written_1h_tokens) AS cache_written_tokens,
                round(sum(cost_usd), 4) AS cost_usd
              FROM turn_usage
              WHERE activity_at IS NOT NULL
              GROUP BY date(activity_at,'unixepoch','localtime'), provider
              ORDER BY provider";
            let daily: Value = serde_json::from_str(
                &execute(&reader(&db).await.unwrap(), daily_sql, "json").await.unwrap(),
            )
            .unwrap();
            assert_eq!(
                daily["rows"],
                json!([
                    // Antigravity: 1/1 tokens measured, 0/1 USD measured, 4050 tokens, NULL usd
                    ["hal.antigravity", 1, 1, 0, 4050, 3000, 400, null],
                    // Claude (dated): 6 eligible (3 modern + 3 dated historical),
                    //   measured tokens: turn-c1 (provider_reported) + turn-c2 (reported_zero) + hist-4 (reported_zero) = 3
                    //   measured USD: turn-c1 + turn-c2 + hist-2 (derived 0.25) + hist-4 (reported_zero 0.0) = 4
                    //   total tokens: turn-c1 (2450) + turn-c2 (0) + turn-c3 (435 observed) + hist-4 (0) = 2885
                    //   cost_usd: 0.75 + 0.0 + 0.05 + 0.25 + 0.0 = 1.05
                    ["hal.claude", 6, 3, 4, 2885, 1900, 300, 1.05],
                    // Codex: 1/1 tokens measured (derived), 0/1 USD measured, 7420 tokens, NULL usd
                    ["hal.codex", 1, 1, 0, 7420, 7000, 0, null],
                    // Local: 2 eligible (1 unreported + 1 provider_reported), 1/2 tokens, 0/2 USD
                    ["hal.local", 2, 1, 0, 360, 0, 0, null]
                ])
            );

            // 2. Verify queue_ms, response_latency_ms, tool_call_count, and attribution.
            let timing_sql = "SELECT turn_id, provider, requested_model, resolved_model, effort,
                queue_ms, response_latency_ms, tool_call_count, token_coverage, usd_coverage
              FROM turn_usage
              WHERE turn_id IN ('turn-c1', 'turn-l1', 'turn-l2', 'turn-x1')
              ORDER BY turn_id";
            let timing: Value = serde_json::from_str(
                &execute(&reader(&db).await.unwrap(), timing_sql, "json").await.unwrap(),
            )
            .unwrap();
            assert_eq!(
                timing["rows"],
                json!([
                    [
                        "turn-c1",
                        "hal.claude",
                        "hal.claude:opus",
                        "claude-opus-4-6",
                        "high",
                        400,
                        850,
                        2,
                        "provider_reported",
                        "provider_reported"
                    ],
                    [
                        "turn-l1",
                        "hal.local",
                        "hal.local:qwen",
                        null,
                        null,
                        null,
                        null,
                        0,
                        "unreported",
                        "unreported"
                    ],
                    [
                        "turn-l2",
                        "hal.local",
                        "hal.local:qwen",
                        "qwen",
                        null,
                        null,
                        null,
                        0,
                        "provider_reported",
                        "missing_price"
                    ],
                    [
                        "turn-x1",
                        "hal.codex",
                        "hal.codex:gpt-6",
                        "gpt-6.2-astra",
                        "medium",
                        100,
                        900,
                        1,
                        "derived",
                        "missing_price"
                    ]
                ])
            );

            // 3. Verify SQL aggregates match the shared reconciler (used by Usage panel) for every thread,
            //    including the timeless historical turn in t-hist and 0 rows for t-fork!
            assert_sql_matches_panel(&db, &docs).await;
        });
    }
}
