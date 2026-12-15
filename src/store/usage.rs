//! Cross-thread usage overview queries over the saved `turns` table.
//!
//! Runs read-only SQLite queries inside a single read transaction off the
//! main thread (see [`crate::plugins::usage_cache`]), on the store's read
//! connection with the `thread_stats` and `turn_usage` views that power
//! `hal query` (`query::shared_reader`).

use anyhow::{Context as _, Result};
use futures::executor::block_on;
use turso::{Connection, Row, Value};

use super::database;

const MAX_MODELS: usize = 50;
const MAX_PROJECTS: usize = 30;
const MAX_THREADS: usize = 30;

/// Bucket granularity for the overview time series.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bucket {
    Hour,
    Day,
}

impl Bucket {
    fn step_secs(self) -> i64 {
        match self {
            Bucket::Hour => 3600,
            Bucket::Day => 86_400,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadOrder {
    Cost,
    Tokens,
}

/// Parameters for a cross-thread usage overview query.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Query {
    pub from_at: Option<u64>,
    pub to_at: Option<u64>,
    pub bucket: Bucket,
    pub utc_offset: i32,
    pub project: Option<String>,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub turns: u64,
    pub threads: u64,
    pub tokens_measured_turns: u64,
    pub usd_measured_turns: u64,
    pub estimated_usd_turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_written_5m_tokens: u64,
    pub cache_written_1h_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub main_cost_usd: f64,
    pub sub_cost_usd: f64,
    pub saved_usd: f64,
    pub request_count: u64,
    pub tool_call_count: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BucketRow {
    pub bucket_start: u64,
    pub provider: String,
    pub turns: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub saved_usd: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRow {
    pub provider: String,
    pub model: String,
    pub turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_written_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub saved_usd: f64,
    pub estimated_usd: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectRow {
    pub project: String,
    pub threads: u64,
    pub turns: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub saved_usd: f64,
    pub estimated_usd: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadRow {
    pub thread_id: String,
    pub title: String,
    pub project: String,
    pub provider: String,
    pub archived: bool,
    pub turns: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub saved_usd: f64,
    pub estimated_usd: bool,
    pub last_activity: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Overview {
    pub revision: u64,
    pub totals: Totals,
    pub buckets: Vec<BucketRow>,
    pub models: Vec<ModelRow>,
    pub projects: Vec<ProjectRow>,
    pub threads_by_cost: Vec<ThreadRow>,
    pub threads_by_tokens: Vec<ThreadRow>,
}

/// Run the overview queries against the open conversation store. Call off the
/// main thread.
pub fn overview(query: &Query) -> Result<Overview> {
    // Capture revision before reading: if a write commits concurrently after
    // this read starts, `turns_revision()` will be greater and the cache will
    // schedule one follow-up refresh.
    let revision = database::turns_revision();
    block_on(async {
        query_in(&*super::query::shared_reader(&super::query::USAGE).await?, query, revision).await
    })
}

const FILTER_WHERE: &str = "(?1 IS NULL OR activity_at >= ?1)
  AND (?2 IS NULL OR activity_at < ?2)
  AND (?3 IS NULL OR coalesce(project, '') = ?3)
  AND (?4 IS NULL OR provider = ?4)";

fn filter_params(query: &Query) -> Result<Vec<Value>> {
    let opt_u64 = |v: Option<u64>| -> Result<Value> {
        Ok(match v {
            Some(n) => Value::Integer(i64::try_from(n).context("timestamp out of range")?),
            None => Value::Null,
        })
    };
    let opt_str = |v: Option<&str>| -> Value {
        match v {
            Some(s) => Value::Text(s.to_owned()),
            None => Value::Null,
        }
    };
    Ok(vec![
        opt_u64(query.from_at)?,
        opt_u64(query.to_at)?,
        opt_str(query.project.as_deref()),
        opt_str(query.provider.as_deref()),
    ])
}

/// The overview, read on `c` (a `query::reader`).
pub(crate) async fn query_in(c: &Connection, query: &Query, revision: u64) -> Result<Overview> {
    let base_params = filter_params(query)?;

    // Run all six aggregate reads inside one read transaction so concurrent
    // commits cannot produce a torn snapshot across totals, buckets and lists.
    c.execute("BEGIN", ()).await?;
    let result = async {
        let totals = query_totals(c, &base_params).await?;
        let buckets = query_buckets(c, query, &base_params).await?;
        let models = query_models(c, &base_params).await?;
        let projects = query_projects(c, &base_params).await?;
        let threads_by_cost = query_threads(c, &base_params, ThreadOrder::Cost).await?;
        let threads_by_tokens = query_threads(c, &base_params, ThreadOrder::Tokens).await?;
        Ok(Overview {
            revision,
            totals,
            buckets,
            models,
            projects,
            threads_by_cost,
            threads_by_tokens,
        })
    }
    .await;
    match result {
        Ok(overview) => {
            c.execute("COMMIT", ()).await?;
            Ok(overview)
        }
        Err(err) => {
            drop(c.execute("ROLLBACK", ()).await);
            Err(err)
        }
    }
}

async fn query_totals(c: &Connection, params: &[Value]) -> Result<Totals> {
    let sql = format!(
        "SELECT
           count(*),
           count(DISTINCT thread_id),
           coalesce(sum(tokens_measured), 0),
           coalesce(sum(usd_measured), 0),
           coalesce(sum(CASE WHEN usd_coverage = 'estimated' THEN 1 ELSE 0 END), 0),
           coalesce(sum(input_tokens), 0),
           coalesce(sum(output_tokens), 0),
           coalesce(sum(cache_read_tokens), 0),
           coalesce(sum(cache_written_5m_tokens), 0),
           coalesce(sum(cache_written_1h_tokens), 0),
           coalesce(sum(total_tokens), 0),
           coalesce(sum(cost_usd), 0.0),
           coalesce(sum(main_cost_usd), 0.0),
           coalesce(sum(sub_cost_usd), 0.0),
           coalesce(sum(saved_usd), 0.0),
           coalesce(sum(request_count), 0),
           coalesce(sum(tool_call_count), 0)
         FROM turn_usage
         WHERE {FILTER_WHERE}"
    );
    let mut rows = c.query(&sql, params.to_vec()).await?;
    let Some(row) = rows.next().await? else {
        return Ok(Totals::default());
    };
    Ok(Totals {
        turns: cell_u64(&row, 0)?,
        threads: cell_u64(&row, 1)?,
        tokens_measured_turns: cell_u64(&row, 2)?,
        usd_measured_turns: cell_u64(&row, 3)?,
        estimated_usd_turns: cell_u64(&row, 4)?,
        input_tokens: cell_u64(&row, 5)?,
        output_tokens: cell_u64(&row, 6)?,
        cache_read_tokens: cell_u64(&row, 7)?,
        cache_written_5m_tokens: cell_u64(&row, 8)?,
        cache_written_1h_tokens: cell_u64(&row, 9)?,
        total_tokens: cell_u64(&row, 10)?,
        cost_usd: cell_f64(&row, 11)?,
        main_cost_usd: cell_f64(&row, 12)?,
        sub_cost_usd: cell_f64(&row, 13)?,
        saved_usd: cell_f64(&row, 14)?,
        request_count: cell_u64(&row, 15)?,
        tool_call_count: cell_u64(&row, 16)?,
    })
}

async fn query_buckets(
    c: &Connection,
    query: &Query,
    base_params: &[Value],
) -> Result<Vec<BucketRow>> {
    let mut params = base_params.to_vec();
    params.push(Value::Integer(i64::from(query.utc_offset)));
    params.push(Value::Integer(query.bucket.step_secs()));
    let sql = format!(
        "SELECT
           ((activity_at + ?5) / ?6) * ?6 - ?5 AS bucket_start,
           provider,
           count(*),
           coalesce(sum(total_tokens), 0),
           coalesce(sum(cost_usd), 0.0),
           coalesce(sum(saved_usd), 0.0)
         FROM turn_usage
         WHERE {FILTER_WHERE}
           AND activity_at IS NOT NULL
           AND (activity_at + ?5) >= 0
         GROUP BY bucket_start, provider
         ORDER BY bucket_start ASC, provider ASC"
    );
    let mut rows = c.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(BucketRow {
            bucket_start: cell_u64(&row, 0)?,
            provider: cell_str(&row, 1)?,
            turns: cell_u64(&row, 2)?,
            total_tokens: cell_u64(&row, 3)?,
            cost_usd: cell_f64(&row, 4)?,
            saved_usd: cell_f64(&row, 5)?,
        });
    }
    Ok(out)
}

async fn query_models(c: &Connection, params: &[Value]) -> Result<Vec<ModelRow>> {
    let sql = format!(
        "SELECT
           provider,
           -- An unresolved turn falls back to the model it asked for, without
           -- its `<provider>:` qualifier, so it groups with resolved turns.
           coalesce(
             resolved_model,
             CASE WHEN substr(requested_model, 1, length(provider) + 1) = provider || ':'
               THEN substr(requested_model, length(provider) + 2)
               ELSE requested_model END,
             '') AS model,
           count(*),
           coalesce(sum(input_tokens), 0),
           coalesce(sum(output_tokens), 0),
           coalesce(sum(cache_read_tokens), 0),
           coalesce(sum(coalesce(cache_written_5m_tokens, 0) + coalesce(cache_written_1h_tokens, 0)), 0),
           coalesce(sum(total_tokens), 0),
           coalesce(sum(cost_usd), 0.0),
           coalesce(sum(saved_usd), 0.0),
           max(CASE WHEN usd_coverage = 'estimated' THEN 1 ELSE 0 END)
         FROM turn_usage
         WHERE {FILTER_WHERE}
         GROUP BY provider, model
         ORDER BY coalesce(sum(cost_usd), 0.0) DESC, coalesce(sum(total_tokens), 0) DESC, count(*) DESC
         LIMIT {MAX_MODELS}"
    );
    let mut rows = c.query(&sql, params.to_vec()).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(ModelRow {
            provider: cell_str(&row, 0)?,
            model: cell_str(&row, 1)?,
            turns: cell_u64(&row, 2)?,
            input_tokens: cell_u64(&row, 3)?,
            output_tokens: cell_u64(&row, 4)?,
            cache_read_tokens: cell_u64(&row, 5)?,
            cache_written_tokens: cell_u64(&row, 6)?,
            total_tokens: cell_u64(&row, 7)?,
            cost_usd: cell_f64(&row, 8)?,
            saved_usd: cell_f64(&row, 9)?,
            estimated_usd: cell_u64(&row, 10)? != 0,
        });
    }
    Ok(out)
}

async fn query_projects(c: &Connection, params: &[Value]) -> Result<Vec<ProjectRow>> {
    let sql = format!(
        "SELECT
           coalesce(project, '') AS proj,
           count(DISTINCT thread_id),
           count(*),
           coalesce(sum(total_tokens), 0),
           coalesce(sum(cost_usd), 0.0),
           coalesce(sum(saved_usd), 0.0),
           max(CASE WHEN usd_coverage = 'estimated' THEN 1 ELSE 0 END)
         FROM turn_usage
         WHERE {FILTER_WHERE}
         GROUP BY proj
         ORDER BY coalesce(sum(cost_usd), 0.0) DESC, coalesce(sum(total_tokens), 0) DESC, count(*) DESC
         LIMIT {MAX_PROJECTS}"
    );
    let mut rows = c.query(&sql, params.to_vec()).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(ProjectRow {
            project: cell_str(&row, 0)?,
            threads: cell_u64(&row, 1)?,
            turns: cell_u64(&row, 2)?,
            total_tokens: cell_u64(&row, 3)?,
            cost_usd: cell_f64(&row, 4)?,
            saved_usd: cell_f64(&row, 5)?,
            estimated_usd: cell_u64(&row, 6)? != 0,
        });
    }
    Ok(out)
}

async fn query_threads(
    c: &Connection,
    params: &[Value],
    order: ThreadOrder,
) -> Result<Vec<ThreadRow>> {
    let order_sql = match order {
        ThreadOrder::Cost => {
            "coalesce(sum(cost_usd), 0.0) DESC, coalesce(sum(total_tokens), 0) DESC"
        }
        ThreadOrder::Tokens => {
            "coalesce(sum(total_tokens), 0) DESC, coalesce(sum(cost_usd), 0.0) DESC"
        }
    };
    let sql = format!(
        "SELECT
           thread_id,
           coalesce(max(thread_title), ''),
           coalesce(max(project), ''),
           coalesce(max(provider), ''),
           coalesce(max(archived), 0),
           count(*),
           coalesce(sum(total_tokens), 0),
           coalesce(sum(cost_usd), 0.0),
           coalesce(sum(saved_usd), 0.0),
           max(CASE WHEN usd_coverage = 'estimated' THEN 1 ELSE 0 END),
           coalesce(max(activity_at), 0)
         FROM turn_usage
         WHERE {FILTER_WHERE}
         GROUP BY thread_id
         ORDER BY {order_sql}, coalesce(max(activity_at), 0) DESC
         LIMIT {MAX_THREADS}"
    );
    let mut rows = c.query(&sql, params.to_vec()).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(ThreadRow {
            thread_id: cell_str(&row, 0)?,
            title: cell_str(&row, 1)?,
            project: cell_str(&row, 2)?,
            provider: cell_str(&row, 3)?,
            archived: cell_u64(&row, 4)? != 0,
            turns: cell_u64(&row, 5)?,
            total_tokens: cell_u64(&row, 6)?,
            cost_usd: cell_f64(&row, 7)?,
            saved_usd: cell_f64(&row, 8)?,
            estimated_usd: cell_u64(&row, 9)? != 0,
            last_activity: cell_u64(&row, 10)?,
        });
    }
    Ok(out)
}

fn cell_u64(row: &Row, idx: usize) -> Result<u64> {
    Ok(match row.get_value(idx)? {
        Value::Integer(n) => u64::try_from(n.max(0)).unwrap_or(0),
        Value::Real(f) if f.is_finite() && f >= 0. => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "f is verified finite and non-negative above"
            )]
            {
                f as u64
            }
        }
        Value::Null | Value::Real(_) | Value::Text(_) | Value::Blob(_) => 0,
    })
}

fn cell_f64(row: &Row, idx: usize) -> Result<f64> {
    Ok(match row.get_value(idx)? {
        Value::Real(f) if f.is_finite() => f,
        Value::Integer(n) => n as f64,
        Value::Null | Value::Real(_) | Value::Text(_) | Value::Blob(_) => 0.0,
    })
}

fn cell_str(row: &Row, idx: usize) -> Result<String> {
    Ok(match row.get_value(idx)? {
        Value::Text(s) => s,
        Value::Integer(n) => n.to_string(),
        Value::Real(f) => f.to_string(),
        Value::Null | Value::Blob(_) => String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ThreadWrite, database};
    use serde_json::json;
    use turso::Database;

    // Anchor at 2026-11-27 00:00:00 UTC-6 = 1795759200.
    const BASE_S: u64 = 1_795_759_200;

    fn sample_docs() -> Vec<serde_json::Value> {
        vec![
            // t1: Claude, 2 turns at +1h and +2h, project /p/app
            json!({
                "id": "t1", "title": "Build charts", "cwd": "/p/app", "provider": "hal.claude",
                "mode": "Ask", "total_cost": 3.0, "created_at": BASE_S, "updated_at": BASE_S + 7200,
                "turns": [
                    {"id": "u1", "user_item": 1, "end_item": 2, "provider": "hal.claude",
                     "resolved_model": "claude-opus-5-5", "status": "completed",
                     "ended_at_ms": (BASE_S + 3600) * 1000, "turn_usage_reported": true},
                    {"id": "u2", "user_item": 3, "end_item": 4, "provider": "hal.claude",
                     "resolved_model": "claude-opus-5-5", "status": "completed",
                     "ended_at_ms": (BASE_S + 7200) * 1000, "turn_usage_reported": true}
                ],
                "tokens": {
                    "requests": [
                        {"turn": "u1", "item": 2, "at_ms": (BASE_S + 3600) * 1000, "model": "claude-opus-5-5",
                         "in": 1000, "out": 500, "read": 50000, "w1h": 2000},
                        {"turn": "u2", "item": 4, "at_ms": (BASE_S + 7200) * 1000, "model": "claude-opus-5-5",
                         "in": 2000, "out": 1000, "read": 80000, "w1h": 0}
                    ],
                    "turns": [
                        {"turn": "u1", "item": 2, "at_ms": (BASE_S + 3600) * 1000,
                         "models": [{"model": "claude-opus-5-5", "in": 1000, "out": 500, "read": 50000, "w1h": 2000, "cost": 1.25}]},
                        {"turn": "u2", "item": 4, "at_ms": (BASE_S + 7200) * 1000,
                         "models": [{"model": "claude-opus-5-5", "in": 2000, "out": 1000, "read": 80000, "w1h": 0, "cost": 1.75}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": BASE_S + 3500, "turn_id": "u1", "kind": {"User": {"text": "hi"}}},
                    {"id": 2, "at": BASE_S + 3600, "turn_id": "u1", "kind": {"TurnEnd": {"turn_cost": 1.25, "result": {"output_tokens": 500}}}},
                    {"id": 3, "at": BASE_S + 7100, "turn_id": "u2", "kind": {"User": {"text": "more"}}},
                    {"id": 4, "at": BASE_S + 7200, "turn_id": "u2", "kind": {"TurnEnd": {"turn_cost": 1.75, "result": {"output_tokens": 1000}}}}
                ]
            }),
            // t2: Antigravity, 1 turn at +2h, project /p/app, estimated pricing snapshot
            json!({
                "id": "t2", "title": "Quick review", "cwd": "/p/app", "provider": "hal.antigravity",
                "mode": "Ask", "total_cost": 0.0, "created_at": BASE_S, "updated_at": BASE_S + 7260,
                "turns": [
                    {"id": "a1", "user_item": 1, "end_item": 2, "provider": "hal.antigravity",
                     "resolved_model": "gemini-4-neon", "status": "completed",
                     "ended_at_ms": (BASE_S + 7260) * 1000, "turn_usage_reported": true,
                     "model_prices": {"gemini-4-neon": {"in": 2.0, "out": 12.0, "read": 0.2}}}
                ],
                "tokens": {
                    "requests": [
                        {"turn": "a1", "item": 2, "at_ms": (BASE_S + 7260) * 1000, "model": "gemini-4-neon",
                         "in": 100000, "out": 50000, "read": 200000}
                    ],
                    "turns": [
                        {"turn": "a1", "item": 2, "at_ms": (BASE_S + 7260) * 1000,
                         "models": [{"model": "gemini-4-neon", "in": 100000, "out": 50000, "read": 200000}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": BASE_S + 7200, "turn_id": "a1", "kind": {"User": {"text": "review"}}},
                    {"id": 2, "at": BASE_S + 7260, "turn_id": "a1", "kind": {"TurnEnd": {"result": {"output_tokens": 50000}}}}
                ]
            }),
            // t3: Claude, 1 turn yesterday (-20h), project /p/lib
            json!({
                "id": "t3", "title": "Yesterday work", "cwd": "/p/lib", "provider": "hal.claude",
                "mode": "Ask", "total_cost": 5.0, "created_at": BASE_S - 72000, "updated_at": BASE_S - 72000,
                "turns": [
                    {"id": "y1", "user_item": 1, "end_item": 2, "provider": "hal.claude",
                     "resolved_model": "claude-opus-5-5", "status": "completed",
                     "ended_at_ms": (BASE_S - 72000) * 1000, "turn_usage_reported": true}
                ],
                "tokens": {
                    "turns": [
                        {"turn": "y1", "item": 2, "at_ms": (BASE_S - 72000) * 1000,
                         "models": [{"model": "claude-opus-5-5", "in": 5000, "out": 2000, "read": 10000, "cost": 5.0}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": BASE_S - 72100, "turn_id": "y1", "kind": {"User": {"text": "old"}}},
                    {"id": 2, "at": BASE_S - 72000, "turn_id": "y1", "kind": {"TurnEnd": {"turn_cost": 5.0, "result": {"output_tokens": 2000}}}}
                ]
            }),
            // t4: Archived thread today (+1h), project /p/app
            json!({
                "id": "t4", "title": "Archived chat", "cwd": "/p/app", "provider": "hal.codex",
                "mode": "Ask", "total_cost": 0.5, "created_at": BASE_S, "updated_at": BASE_S + 3700,
                "turns": [
                    {"id": "c1", "user_item": 1, "end_item": 2, "provider": "hal.codex",
                     "resolved_model": "gpt-6.2-astra", "status": "completed",
                     "ended_at_ms": (BASE_S + 3700) * 1000, "turn_usage_reported": true,
                     "model_prices": {"gpt-6.2-astra": {"in": 1.0, "out": 4.0, "read": 0.1}}}
                ],
                "tokens": {
                    "turns": [
                        {"turn": "c1", "item": 2, "at_ms": (BASE_S + 3700) * 1000,
                         "models": [{"model": "gpt-6.2-astra", "in": 10000, "out": 5000, "read": 0}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": BASE_S + 3650, "turn_id": "c1", "kind": {"User": {"text": "codex"}}},
                    {"id": 2, "at": BASE_S + 3700, "turn_id": "c1", "kind": {"TurnEnd": {"result": {"output_tokens": 5000}}}}
                ]
            }),
            // t5: Unlisted thread (no project) today (+1h)
            json!({
                "id": "t5", "title": "Scratch chat", "cwd": "/tmp", "provider": "hal.claude",
                "mode": "Ask", "total_cost": 0.5, "created_at": BASE_S, "updated_at": BASE_S + 3800,
                "turns": [
                    {"id": "s1", "user_item": 1, "end_item": 2, "provider": "hal.claude",
                     "resolved_model": "claude-opus-5-5", "status": "completed",
                     "ended_at_ms": (BASE_S + 3800) * 1000, "turn_usage_reported": true}
                ],
                "tokens": {
                    "turns": [
                        {"turn": "s1", "item": 2, "at_ms": (BASE_S + 3800) * 1000,
                         "models": [{"model": "claude-opus-5-5", "in": 1000, "out": 200, "read": 0, "cost": 0.5}]}
                    ]
                },
                "items": [
                    {"id": 1, "at": BASE_S + 3750, "turn_id": "s1", "kind": {"User": {"text": "scratch"}}},
                    {"id": 2, "at": BASE_S + 3800, "turn_id": "s1", "kind": {"TurnEnd": {"turn_cost": 0.5, "result": {"output_tokens": 200}}}}
                ]
            }),
        ]
    }

    async fn setup_db() -> Database {
        setup_db_with(&sample_docs()).await
    }

    async fn setup_db_with(docs: &[serde_json::Value]) -> Database {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        {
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
            c.execute(
                "INSERT INTO settings VALUES ('index', ?1)",
                [r#"{"projects":[{"path":"/p/app","threads":["t1","t2"]},{"path":"/p/lib","threads":["t3"]}],"archived":[{"id":"t4","project":"/p/app"}]}"#],
            )
            .await
            .unwrap();
        }

        let writes: Vec<ThreadWrite> = docs
            .iter()
            .map(|d| {
                ThreadWrite::new(d["id"].as_str().unwrap().into(), serde_json::to_vec(d).unwrap())
            })
            .collect();
        let refs: Vec<&ThreadWrite> = writes.iter().collect();
        database::commit(&db, &refs, &[], None).await.unwrap();
        db
    }

    #[test]
    fn aggregates_today_buckets_models_projects_and_threads() {
        block_on(async {
            let db = setup_db().await;
            let utc_offset = -21_600; // -06:00

            // Today (hourly): includes t1, t2, t4, t5; excludes t3 (yesterday).
            let q = Query {
                from_at: Some(BASE_S),
                to_at: Some(BASE_S + 86_400),
                bucket: Bucket::Hour,
                utc_offset,
                project: None,
                provider: None,
            };
            let ov =
                query_in(&crate::store::query::reader(&db).await.unwrap(), &q, 7).await.unwrap();
            assert_eq!(ov.revision, 7);
            assert_eq!(ov.totals.turns, 5);
            assert_eq!(ov.totals.threads, 4);
            assert_eq!(ov.totals.estimated_usd_turns, 2); // t2 + t4
            // Costs: t1 = 3.00, t2 = 0.84, t4 = 0.03, t5 = 0.50 -> 4.37
            assert!((ov.totals.cost_usd - 4.37).abs() < 1e-6, "cost={}", ov.totals.cost_usd);

            // Hourly buckets: +1h has claude (t1 u1 + t5 s1) & codex (t4); +2h has claude (t1 u2) & antigravity (t2).
            assert_eq!(ov.buckets.len(), 4);
            assert_eq!(ov.buckets[0].bucket_start, BASE_S + 3600);
            assert_eq!(ov.buckets[0].provider, "hal.claude");
            assert_eq!(ov.buckets[0].turns, 2);
            assert_eq!(ov.buckets[1].bucket_start, BASE_S + 3600);
            assert_eq!(ov.buckets[1].provider, "hal.codex");
            assert_eq!(ov.buckets[2].bucket_start, BASE_S + 7200);
            assert_eq!(ov.buckets[2].provider, "hal.antigravity");
            assert_eq!(ov.buckets[3].bucket_start, BASE_S + 7200);
            assert_eq!(ov.buckets[3].provider, "hal.claude");

            // Models ordered by cost desc: claude-opus-5-5 (3.50), gemini-4-neon (0.84), gpt-6.2-astra (0.03)
            assert_eq!(ov.models.len(), 3);
            assert_eq!(ov.models[0].model, "claude-opus-5-5");
            assert!(!ov.models[0].estimated_usd);
            assert_eq!(ov.models[1].model, "gemini-4-neon");
            assert!(ov.models[1].estimated_usd);

            // Projects: /p/app (has estimated turns from t2/t4) and "" (no project, exact cost)
            assert_eq!(ov.projects.len(), 2);
            assert_eq!(ov.projects[0].project, "/p/app");
            assert!(ov.projects[0].estimated_usd);
            assert_eq!(ov.projects[1].project, "");
            assert!(!ov.projects[1].estimated_usd);

            // Threads by cost vs by tokens: t1 ($3.00, 136.5k) vs t2 ($0.84, 350k)
            assert_eq!(ov.threads_by_cost[0].thread_id, "t1");
            assert_eq!(ov.threads_by_cost[1].thread_id, "t2");
            assert_eq!(ov.threads_by_cost[2].thread_id, "t5");
            assert_eq!(ov.threads_by_cost[3].thread_id, "t4");
            assert!(ov.threads_by_cost[3].archived);
            assert_eq!(ov.threads_by_tokens[0].thread_id, "t2");
            assert_eq!(ov.threads_by_tokens[1].thread_id, "t1");
        });
    }

    #[test]
    fn filters_by_project_empty_project_provider_positive_offset_and_rejects_overflow() {
        block_on(async {
            let db = setup_db().await;

            // Empty-string project filter matches unlisted thread t5 only.
            let q_no_proj = Query {
                from_at: None,
                to_at: None,
                bucket: Bucket::Day,
                utc_offset: 9 * 3600, // +09:00 positive timezone offset
                project: Some(String::new()),
                provider: None,
            };
            let ov = query_in(&crate::store::query::reader(&db).await.unwrap(), &q_no_proj, 1)
                .await
                .unwrap();
            assert_eq!(ov.totals.turns, 1);
            assert_eq!(ov.threads_by_cost[0].thread_id, "t5");
            assert_eq!(ov.buckets.len(), 1);
            // Verify positive-offset day boundary alignment:
            let expected_day =
                (((BASE_S as i64 + 3800 + 9 * 3600) / 86_400) * 86_400 - 9 * 3600) as u64;
            assert_eq!(ov.buckets[0].bucket_start, expected_day);

            // Provider filter matches only Antigravity (t2).
            let q_prov = Query {
                from_at: None,
                to_at: None,
                bucket: Bucket::Day,
                utc_offset: 0,
                project: None,
                provider: Some("hal.antigravity".into()),
            };
            let ov_prov = query_in(&crate::store::query::reader(&db).await.unwrap(), &q_prov, 2)
                .await
                .unwrap();
            assert_eq!(ov_prov.totals.turns, 1);
            assert_eq!(ov_prov.threads_by_cost[0].thread_id, "t2");

            // Empty window returns clean zeroed totals and empty lists.
            let q_empty = Query {
                from_at: Some(BASE_S + 10 * 86_400),
                to_at: Some(BASE_S + 11 * 86_400),
                bucket: Bucket::Hour,
                utc_offset: 0,
                project: None,
                provider: None,
            };
            let ov_empty = query_in(&crate::store::query::reader(&db).await.unwrap(), &q_empty, 3)
                .await
                .unwrap();
            assert_eq!(ov_empty.totals.turns, 0);
            assert!(ov_empty.buckets.is_empty());
            assert!(ov_empty.models.is_empty());
            assert!(ov_empty.projects.is_empty());
            assert!(ov_empty.threads_by_cost.is_empty());

            // Timestamp exceeding i64::MAX returns an error rather than wrapping.
            let q_bad = Query {
                from_at: Some(u64::MAX),
                to_at: None,
                bucket: Bucket::Day,
                utc_offset: 0,
                project: None,
                provider: None,
            };
            assert!(
                query_in(&crate::store::query::reader(&db).await.unwrap(), &q_bad, 4)
                    .await
                    .is_err()
            );
        });
    }

    /// A turn with no resolved model (it failed before the provider named
    /// one) groups with the turns that did, under the bare model, not the
    /// qualified id it asked for. A bare id may hold a colon itself.
    #[test]
    fn an_unresolved_turn_groups_under_the_bare_requested_model() {
        let turn =
            |id: &str, item: u64, provider: &str, requested: &str, resolved: Option<&str>| {
                let mut t = json!({"id": id, "user_item": item, "end_item": item + 1,
                "provider": provider, "requested_model": requested, "status": "completed",
                "ended_at_ms": (BASE_S + 3600 + item) * 1000});
                if let Some(r) = resolved {
                    t["resolved_model"] = json!(r);
                }
                t
            };
        let doc = json!({
            "id": "t1", "title": "Models", "cwd": "/p/app", "provider": "hal.pi",
            "mode": "Ask", "created_at": BASE_S, "updated_at": BASE_S + 3700,
            "turns": [
                turn("p1", 1, "hal.pi", "hal.pi:pi-model", Some("pi-model")),
                turn("p2", 3, "hal.pi", "hal.pi:pi-model", None),
                turn("l1", 5, "hal.local", "hal.local:qwen3:8b", Some("qwen3:8b")),
                turn("l2", 7, "hal.local", "hal.local:qwen3:8b", None),
            ],
            "items": (1..=8).map(|i| json!({"id": i, "at": BASE_S + 3600 + i, "kind":
                if i % 2 == 1 { json!({"User": {"text": "hi"}}) } else { json!({"TurnEnd": {}}) }}))
                .collect::<Vec<_>>()
        });
        block_on(async {
            let q = Query {
                from_at: None,
                to_at: None,
                bucket: Bucket::Day,
                utc_offset: 0,
                project: None,
                provider: None,
            };
            let db = setup_db_with(&[doc]).await;
            let ov =
                query_in(&crate::store::query::reader(&db).await.unwrap(), &q, 1).await.unwrap();
            drop(db);
            let mut models: Vec<(String, String, u64)> =
                ov.models.into_iter().map(|m| (m.provider, m.model, m.turns)).collect();
            models.sort();
            assert_eq!(
                models,
                [
                    ("hal.local".to_owned(), "qwen3:8b".to_owned(), 2),
                    ("hal.pi".to_owned(), "pi-model".to_owned(), 2),
                ]
            );
        });
    }
}
