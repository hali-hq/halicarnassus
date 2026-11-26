//! Read-only analytics over the same committed data the host writes.
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use turso::{Connection, Database};
use turso_parser::{
    ast::{Cmd, Stmt},
    parser::Parser,
};

// The project index includes archived threads and maps worktrees to their parent project.
// A retained but unlisted thread has a NULL project.
const VIEW: &str = "CREATE TEMP VIEW thread_stats AS
    WITH membership AS (
      SELECT json_extract(p.value,'$.path') AS project, t.value AS id, 0 AS archived
      FROM settings s, json_each(s.value,'$.projects') p, json_each(p.value,'$.threads') t
      WHERE s.key='index'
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

pub async fn run(args: &[String]) -> Result<String> {
    let (format, sql) = match args {
        [sql] => ("json", sql),
        [flag, format, sql] if flag == "--format" => (format.as_str(), sql),
        _ => bail!("Usage: hal query [--format json|csv] '<SELECT ...>'"),
    };
    ensure!(matches!(format, "json" | "csv"), "Choose --format json or csv");
    execute(super::database::database()?, sql, format).await
}

async fn execute(db: &Database, sql: &str, format: &str) -> Result<String> {
    ensure!(sql.len() <= 64 * 1024, "SQL exceeds 64 KiB");
    let mut parser = Parser::new(sql.as_bytes());
    ensure!(
        matches!(parser.next_cmd()?, Some(Cmd::Stmt(Stmt::Select(_))))
            && parser.next_cmd()?.is_none(),
        "hal query accepts one read-only SELECT (including WITH)"
    );
    let c = db.connect()?;
    c.execute(VIEW, ()).await?;
    c.execute("PRAGMA query_only=1", ()).await?;
    c.set_query_timeout(Duration::from_secs(10))?;
    check_plan(&c, sql).await?;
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

    #[test]
    fn reads_saved_threads_and_rejects_changes() {
        futures::executor::block_on(async {
            let db = turso::Builder::new_local(":memory:").build().await.unwrap();
            let writer = db.connect().unwrap();
            writer.execute_batch(r#"CREATE TABLE threads(id TEXT PRIMARY KEY,metadata TEXT);
                CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);
                INSERT INTO settings VALUES ('index','{"projects":[{"path":"/p","threads":["a"]}],"archived":[{"id":"b","project":"/q"}]}');
                INSERT INTO threads VALUES ('a','{"created_at":1609459200}'),('b','{"provider":"hal.codex"}'),('c','{}');"#).await.unwrap();
            drop(writer);
            let query = |sql| execute(&db, sql, "json");
            let stats = query("WITH all_threads AS (SELECT * FROM thread_stats) SELECT id,project,archived,provider FROM all_threads ORDER BY id").await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&stats).unwrap()["rows"],
                json!([
                    ["a", "/p", 0, "hal.claude"],
                    ["b", "/q", 1, "hal.codex"],
                    ["c", null, 0, "hal.claude"]
                ])
            );
            let grouped = query("SELECT date(created_at,'unixepoch','localtime') AS day, provider, count(*) FROM thread_stats GROUP BY day,provider").await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&grouped).unwrap()["rows"].as_array().unwrap().len(),
                3
            );
            assert_eq!(
                execute(&db, "SELECT 'a,b' AS title, 'x\"y' AS note, NULL AS empty", "csv")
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
                json!([[3]])
            );
        });
    }
}
